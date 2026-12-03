//! Copies recovered files off the volume, to a destination the user chose.
//!
//! This is the only code in the crate that writes user-visible files, and it
//! writes only under the destination. It refuses any destination on the disk
//! being examined, checks free space first, and never overwrites a file. Each copy
//! is hashed while it is read and hashed again after it is written. Files are pushed
//! to the destination one by one, and its cache is committed about once a minute, so a
//! power cut can only touch the newest copies, which the next run checks again. Reading stays
//! best-effort: unreadable clusters become zeros and are recorded, so one bad spot
//! never costs the rest of a file. A manifest says exactly what was recovered.

use crate::browse::{push_range, ByteRange};
use crate::map::{Row, VERDICT_EMPTY, VERDICT_LIVE};
use crate::session::{list_disks, whole_disk_path, Session};
use crate::verify::verify_stream;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MANIFEST_NAME: &str = "captain-salvage-manifest.jsonl";
/// The manifest's name from before the app had its real name. A destination that already has
/// one keeps using it, so a copy started then still resumes where it stopped.
const OLD_MANIFEST_NAME: &str = "exfat-lens-manifest.jsonl";
const MAX_RUN_BYTES: u64 = 8 * 1024 * 1024;
const HASH_BUFFER_BYTES: usize = 1024 * 1024;
/// Files larger than this are copied and hashed, but not walked by format.
const MAX_FORMAT_CHECK_BYTES: u64 = 256 * 1024 * 1024;
const MAX_NAME_BYTES: usize = 240;
/// A dot and what follows it is kept as an extension when a name is cut, up to this many bytes.
const MAX_EXTENSION_BYTES: usize = 16;
/// "2024-05-01": an offset sign can only come after the date.
const DATE_LENGTH: usize = 10;
/// How often a copy asks the destination to commit its cache. Doing it after every file
/// cost a real SD card 94% of its speed: 0.83 MB/s against 13.5 MB/s with plain `fsync`.
const COMMIT_INTERVAL: Duration = Duration::from_secs(60);
/// Copies this close to the newest one may not have survived a power cut. Every copy
/// older than the last commit is safe, and that is never more than `COMMIT_INTERVAL` back.
const RECHECK_WINDOW_MILLIS: u64 = 2 * 60 * 1000;
const LARGEST_SHOWN: usize = 10;
const STATE_SALVAGE_DRIVE: &str = "salvage_destination";
const STATE_COPY_STATUS: &str = "copy_status";
const STATE_COPY_STOP: &str = "copy_stop_requested";
const COPY_REPORT_INTERVAL: Duration = Duration::from_secs(1);
/// A copy that has said nothing for this long is no longer running. A single
/// read on a busy disk can take seconds, so this allows plenty of room.
const COPY_STALE_MILLIS: u64 = 5 * 60 * 1000;

/// Lets the driver's sequential writer use the copy's cancellation, hashing and progress updates.
struct PlanCopySink<F>(F);

impl<F: FnMut(&[u8]) -> std::io::Result<()>> Write for PlanCopySink<F> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        (self.0)(bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CopyRequest {
    pub destination: String,
    pub entry_ids: Vec<i64>,
    pub folders: Vec<u32>,
    pub min_confidence: f64,
    /// Also copy files with missing clusters, or clusters reused by current files.
    pub include_partial: bool,
    /// Copy this Disk Rebuild's tree, each file at its rebuilt path.
    pub disk_rebuild: Option<i64>,
    /// An export: each file goes directly under the destination by its own name, and each
    /// folder as a folder of its own with what it holds, not at its full path on the disk.
    pub direct: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyPlan {
    pub files: u64,
    pub bytes: u64,
    /// The part of `bytes` a previous run already put on the destination.
    pub already_copied_bytes: u64,
    pub destination: String,
    pub destination_device: Option<String>,
    pub free_bytes: u64,
    pub fits: bool,
    /// Why this destination must not be used. Starting a copy is refused if set.
    pub refused: Option<String>,
    pub below_floor: u64,
    pub skipped_partial: u64,
    pub skipped_partial_bytes: u64,
    pub largest: Vec<Value>,
    pub by_verdict: HashMap<String, u64>,
    /// Files in the plan with bytes in a bad sector of the source, and how many bytes. The copy writes
    /// zeros for them and names them in the manifest. Left out when none, never a reason to refuse.
    #[serde(skip_serializing_if = "is_zero")]
    pub bad_sector_files: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub bad_sector_bytes: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CopyStatus {
    pub state: String,
    pub destination: String,
    pub manifest: String,
    pub files_total: u64,
    pub files_done: u64,
    pub files_skipped: u64,
    pub files_partial: u64,
    /// Files copied from a guess: their chain was cleared, so the driver's one-run claim was followed. Left out when none.
    #[serde(skip_serializing_if = "is_zero")]
    pub files_guessed: u64,
    pub files_failed: u64,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub current: String,
    pub error: Option<String>,
    pub bad_clusters: u64,
    pub started_at_millis: u64,
    pub updated_at_millis: u64,
}

#[derive(Default)]
pub struct CopyControl {
    status: Mutex<CopyStatus>,
    stop: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
    last_saved: Mutex<Option<Instant>>,
    last_stop_check: Mutex<Option<Instant>>,
    #[cfg(feature = "test-support")]
    activity: std::sync::atomic::AtomicU64,
    #[cfg(feature = "test-support")]
    in_sync: AtomicBool,
}

/// Waiting for a copy, for tests. `test-support` is off in every build that ships, so none of this is in one.
#[cfg(feature = "test-support")]
struct CopyProgress {
    seen: Option<[u64; 5]>,
    since: Instant,
}

#[cfg(feature = "test-support")]
#[derive(Clone, Copy)]
struct CopyLimits {
    idle: Duration,
    /// One sync reports nothing until it ends, so it gets longer.
    sync: Duration,
}

#[cfg(feature = "test-support")]
const COPY_LIMITS: CopyLimits = CopyLimits {
    idle: Duration::from_secs(120),
    sync: Duration::from_secs(600),
};

#[cfg(feature = "test-support")]
impl CopyProgress {
    fn new(now: Instant) -> Self {
        Self {
            seen: None,
            since: now,
        }
    }

    fn observe(
        &mut self,
        status: &CopyStatus,
        activity: u64,
        syncing: bool,
        now: Instant,
        limits: CopyLimits,
    ) -> Result<()> {
        let seen = [
            status.bytes_done,
            status.files_done,
            status.files_skipped,
            status.files_failed,
            activity,
        ];
        if self.seen != Some(seen) {
            self.seen = Some(seen);
            self.since = now;
        }
        let (what, limit) = if syncing {
            ("did not finish a sync", limits.sync)
        } else {
            ("made no progress", limits.idle)
        };
        if now.duration_since(self.since) >= limit {
            bail!("copy worker {what} for {limit:?}: {status:?}");
        }
        Ok(())
    }
}

impl CopyControl {
    /// Work that moves none of the status counters, such as hashing what was written.
    fn progressed(&self) {
        #[cfg(feature = "test-support")]
        self.activity.fetch_add(1, Ordering::Relaxed);
    }

    /// Runs one sync of the destination.
    fn syncing<T>(&self, sync: impl FnOnce() -> T) -> T {
        self.progressed();
        #[cfg(feature = "test-support")]
        self.in_sync.store(true, Ordering::Release);
        let result = sync();
        self.progressed();
        #[cfg(feature = "test-support")]
        self.in_sync.store(false, Ordering::Release);
        result
    }

    #[cfg(feature = "test-support")]
    fn wait_for_worker(&self, limits: CopyLimits) -> Result<()> {
        let mut progress = CopyProgress::new(Instant::now());
        loop {
            {
                let mut slot = self
                    .thread
                    .lock()
                    .map_err(|_| anyhow!("copy lock poisoned"))?;
                let worker = slot.as_ref().context("no local copy worker to wait for")?;
                if worker.is_finished() {
                    return slot
                        .take()
                        .expect("copy slot is locked")
                        .join()
                        .map_err(|_| anyhow!("copy worker panicked"));
                }
            }
            {
                // Look at the worker's own progress. A status read through the map
                // would compete with the copy for the SQLite connection.
                let status = self
                    .status
                    .lock()
                    .map_err(|_| anyhow!("copy lock poisoned"))?;
                // The flag is cleared after the activity moves, so a sync that just ended is seen as progress.
                let syncing = self.in_sync.load(Ordering::Acquire);
                let activity = self.activity.load(Ordering::Acquire);
                progress.observe(&status, activity, syncing, Instant::now(), limits)?;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// One manifest line: what happened to one file.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestRow {
    pub id: i64,
    pub name: String,
    pub source_path: String,
    pub target: String,
    pub length: u64,
    pub bytes_written: u64,
    pub sha256: String,
    pub status: String,
    pub verdict: String,
    pub confidence: f64,
    pub reason: String,
    pub first_cluster: u32,
    pub clusters_found: u64,
    pub clusters_needed: u64,
    pub unreadable_clusters: u64,
    /// The stretches of the file, in bytes from its start, that could not be read and are zeros in
    /// the copy. Empty for a file with none, and for a manifest line from before this was kept.
    #[serde(default)]
    pub unreadable_ranges: Vec<ByteRange>,
    /// The part of `unreadable_ranges` that lies in a bad sector: a range the health map of the source
    /// marks, which was not read at all (see `crate::health`). The rest were tried and failed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bad_sector_ranges: Vec<ByteRange>,
    pub format: Option<String>,
    pub format_valid_fraction: Option<f64>,
    pub format_breaks: Option<u64>,
    pub copied_at_millis: u64,
    /// The file's clusters were guessed: its FAT chain was cleared when it was deleted, so the driver followed its claim as one run
    /// from its first cluster, and the bytes after the first cluster are where that guess put them. Left out for every other file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub extents_guessed: bool,
}

/// The manifest in a destination: the old name's, when only that one is there.
pub fn manifest_path(destination: &Path) -> PathBuf {
    let current = destination.join(MANIFEST_NAME);
    let old = destination.join(OLD_MANIFEST_NAME);
    if !current.exists() && old.exists() {
        old
    } else {
        current
    }
}

/// What earlier runs recorded, by entry id. A missing manifest means nothing is done.
fn read_manifest(path: &Path) -> HashMap<i64, ManifestRow> {
    let mut done = HashMap::new();
    if let Ok(file) = File::open(path) {
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if let Ok(row) = serde_json::from_str::<ManifestRow>(&line) {
                done.insert(row.id, row);
            }
        }
    }
    done
}

fn still_on_destination(previous: &ManifestRow) -> bool {
    fs::metadata(&previous.target).is_ok_and(|metadata| metadata.len() == previous.bytes_written)
}

/// Hands a file's bytes to the destination without waiting for its cache to commit.
/// `File::sync_all` is the full commit on macOS, which is far slower.
fn push_to_destination(file: &File) -> Result<()> {
    // SAFETY: the descriptor belongs to `file`, which outlives this call.
    if unsafe { libc::fsync(file.as_raw_fd()) } != 0 {
        bail!("{}", std::io::Error::last_os_error());
    }
    Ok(())
}

/// After a power cut, a recent copy can have the right length and the wrong bytes.
/// Any that fail their hash are renamed, never deleted, so this run copies them again.
/// Returns how many failed.
fn recheck_recent_copies(manifest_path: &Path, progressed: &dyn Fn()) -> usize {
    let done = read_manifest(manifest_path);
    let newest = done
        .values()
        .map(|row| row.copied_at_millis)
        .max()
        .unwrap_or(0);
    let mut failed = 0;
    for row in done.values() {
        if row.copied_at_millis + RECHECK_WINDOW_MILLIS < newest || !still_on_destination(row) {
            continue;
        }
        let target = Path::new(&row.target);
        if hash_file(target, progressed).is_ok_and(|hash| hash == row.sha256) {
            continue;
        }
        let aside = unused_path(Path::new(&format!("{}.failed-check", row.target)), row.id);
        if fs::rename(target, aside).is_ok() {
            failed += 1;
        }
    }
    failed
}

struct Filesystem {
    device: String,
    free_bytes: u64,
    read_only: bool,
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn nearest_existing(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    while !current.exists() {
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => break,
        }
    }
    current
}

#[cfg(target_os = "macos")]
fn filesystem_of(path: &Path) -> Result<Filesystem> {
    let existing = nearest_existing(path);
    let text = CString::new(existing.as_os_str().as_bytes()).context("path holds a NUL byte")?;
    // SAFETY: `info` is plain data the call fills in, and `text` outlives the call.
    let info = unsafe {
        let mut info: libc::statfs = std::mem::zeroed();
        if libc::statfs(text.as_ptr(), &mut info) != 0 {
            bail!("cannot read filesystem details for {}", existing.display());
        }
        info
    };
    // SAFETY: statfs returns a NUL-terminated device name in a fixed buffer.
    let device = unsafe { std::ffi::CStr::from_ptr(info.f_mntfromname.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    Ok(Filesystem {
        device,
        free_bytes: u64::from(info.f_bavail as u32).max(info.f_bavail) * u64::from(info.f_bsize),
        read_only: info.f_flags & libc::MNT_RDONLY as u32 != 0,
    })
}

/// Elsewhere, such as the Linux machines CI runs the engine's tests on, the device comes from
/// the mount table: the longest mount point the path is under.
#[cfg(not(target_os = "macos"))]
fn filesystem_of(path: &Path) -> Result<Filesystem> {
    let existing = nearest_existing(path);
    let text = CString::new(existing.as_os_str().as_bytes()).context("path holds a NUL byte")?;
    // SAFETY: `info` is plain data the call fills in, and `text` outlives the call.
    let info = unsafe {
        let mut info: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(text.as_ptr(), &mut info) != 0 {
            bail!("cannot read filesystem details for {}", existing.display());
        }
        info
    };
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let device = mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?, fields.next()?))
        })
        .filter(|(_, point)| existing.starts_with(point))
        .max_by_key(|(_, point)| point.len())
        .map(|(device, _)| device.to_string())
        .unwrap_or_default();
    Ok(Filesystem {
        device,
        free_bytes: info.f_bavail as u64 * info.f_frsize as u64,
        read_only: info.f_flag & libc::ST_RDONLY != 0,
    })
}

/// `disk5s1` becomes `disk5`.
fn whole_of(device: &str) -> Option<String> {
    let bare = device.strip_prefix("/dev/").unwrap_or(device);
    let number = bare
        .strip_prefix("rdisk")
        .or_else(|| bare.strip_prefix("disk"))?;
    let digits: String = number.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then(|| format!("disk{digits}"))
}

/// Physical disks behind a device, read from `diskutil info` text. An APFS volume
/// lives on a synthesized disk, so its physical store has to be named as well.
pub fn parse_physical_disks(device: &str, info: &str) -> Vec<String> {
    let mut disks: Vec<String> = whole_of(device).into_iter().collect();
    for line in info.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if matches!(key.trim(), "Part of Whole" | "APFS Physical Store") {
            if let Some(whole) = whole_of(value.trim()) {
                if !disks.contains(&whole) {
                    disks.push(whole);
                }
            }
        }
    }
    disks
}

/// Returns why a destination must not be used, if there is a reason. Anything
/// that cannot be established counts as a reason: this check fails closed.
pub fn destination_problem(
    source_whole_disk: Option<&str>,
    device: &str,
    info: Option<&str>,
) -> Option<String> {
    let source = source_whole_disk?;
    if !device.starts_with("/dev/") {
        return None;
    }
    let Some(info) = info else {
        return Some(format!(
            "Cannot tell which physical disk {device} is on, so it is refused."
        ));
    };
    parse_physical_disks(device, info).iter().any(|disk| disk == source).then(|| {
        format!(
            "This destination is on {source}, the disk being recovered. Writing there could destroy the data you are \
             trying to save. Choose a different disk."
        )
    })
}

fn sanitize_segment(segment: &str) -> String {
    let clean: String = segment
        .chars()
        .map(|c| {
            if c == '/' || c == ':' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut trimmed = clean.trim().to_string();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        trimmed = format!("_{trimmed}");
    }
    if trimmed.len() > MAX_NAME_BYTES {
        // Cut the name, not its extension: a file that loses ".jpg" is no longer a picture.
        let extension = match trimmed.rfind('.') {
            Some(dot) if dot > 0 && trimmed.len() - dot <= MAX_EXTENSION_BYTES => {
                trimmed.split_off(dot)
            }
            _ => String::new(),
        };
        while trimmed.len() + extension.len() > MAX_NAME_BYTES {
            trimmed.pop();
        }
        trimmed.push_str(&extension);
    }
    trimmed
}

/// Turns a Disk Rebuild's folder names into a safe relative path under the destination.
pub fn disk_rebuild_target(folders: &[String], name: &str) -> PathBuf {
    let mut target = PathBuf::new();
    for folder in folders {
        target.push(sanitize_segment(folder));
    }
    target.push(sanitize_segment(name));
    target
}

/// Turns a map path into a safe relative path under the destination. Nothing a
/// damaged entry says can move a file outside it.
pub fn relative_target(path: &str, name: &str) -> PathBuf {
    let mut target = PathBuf::new();
    for (index, segment) in path.split('/').enumerate() {
        if segment.is_empty() {
            if index == 0 {
                target.push("Volume root");
            }
            continue;
        }
        match segment
            .strip_prefix("[orphan @")
            .and_then(|rest| rest.strip_suffix(']'))
        {
            Some(cluster) => target.push(format!("Lost folder {cluster}")),
            None => target.push(sanitize_segment(segment)),
        }
    }
    target.push(sanitize_segment(name));
    target
}

fn is_partial(row: &Row) -> bool {
    row.clusters_found < row.clusters_needed
        || (row.clusters_allocated > 0 && row.verdict != VERDICT_LIVE)
}

/// A live file with no bytes: its entry is in use, its checksum holds, and it is zero length.
/// A deleted or damaged entry that happens to be empty is not this, because it shows only that
/// a record was once here, so no file is made from it.
pub(crate) fn is_live_empty(row: &Row) -> bool {
    row.length == 0 && row.in_use && row.checksum_ok && row.verdict == VERDICT_EMPTY
}

/// Whether a copy makes a file for this row: one that has bytes, or a live file that has none.
fn is_copyable_file(row: &Row) -> bool {
    row.kind == "file" && (row.length > 0 || is_live_empty(row))
}

/// Parses an entry's stored date. exFAT dates are local, so this is approximate
/// by up to the time zone difference, and is used only as the copy's date.
pub(crate) fn modified_time(text: &str) -> Option<SystemTime> {
    let (clock, offset) = split_offset(text);
    let digits: Vec<i64> = clock
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse().ok())
        .collect();
    let [year, month, day, hour, minute, second] = digits[..] else {
        return None;
    };
    let seconds = match offset {
        // The entry said which zone it was written in.
        Some(offset) => seconds_as_utc(year, month, day, hour, minute, second) - offset,
        // exFAT then keeps the local time of an unknown zone. The zone of this Mac is the
        // best guess, which is what macOS itself assumes.
        None => local_seconds(year, month, day, hour, minute, second)?,
    };
    u64::try_from(seconds)
        .ok()
        .map(|value| UNIX_EPOCH + Duration::from_secs(value))
}

/// Splits "2024-05-01T12:00:00+02:00" into the clock time and the offset in seconds.
fn split_offset(text: &str) -> (&str, Option<i64>) {
    let Some(position) = text
        .rfind(['+', '-'])
        .filter(|&position| position > DATE_LENGTH)
    else {
        return (text, None);
    };
    let (clock, offset) = text.split_at(position);
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let mut parts = offset[1..].split(':').map(|part| part.parse::<i64>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(hours), Some(minutes)) => (clock, Some(sign * (hours * 3600 + minutes * 60))),
        _ => (text, None),
    }
}

fn seconds_as_utc(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted.rem_euclid(400);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    days * 86_400 + hour * 3600 + minute * 60 + second
}

/// A clock time in this Mac's zone, with its summer time rules, as seconds since 1970.
fn local_seconds(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
) -> Option<i64> {
    // SAFETY: a zeroed `tm` is a valid starting value, and mktime only reads and fills it.
    let mut fields: libc::tm = unsafe { std::mem::zeroed() };
    fields.tm_year = i32::try_from(year - 1900).ok()?;
    fields.tm_mon = i32::try_from(month - 1).ok()?;
    fields.tm_mday = i32::try_from(day).ok()?;
    fields.tm_hour = i32::try_from(hour).ok()?;
    fields.tm_min = i32::try_from(minute).ok()?;
    fields.tm_sec = i32::try_from(second).ok()?;
    // Let the zone's own rules decide whether summer time applied.
    fields.tm_isdst = -1;
    // SAFETY: `fields` is a valid, initialised `tm`.
    let seconds = unsafe { libc::mktime(&mut fields) };
    (seconds != -1).then_some(seconds)
}

/// Calls `progressed` for every block it has hashed.
fn hash_file(path: &Path, progressed: &dyn Fn()) -> Result<String> {
    hash_reader(File::open(path)?, progressed)
}

fn hash_reader(mut file: impl Read, progressed: &dyn Fn()) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; HASH_BUFFER_BYTES];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        progressed();
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Picks a path that does not exist yet, so nothing is ever overwritten.
pub(crate) fn unused_path(path: &Path, id: i64) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let renamed = match path.extension() {
        Some(extension) => format!("{stem} (entry {id}).{}", extension.to_string_lossy()),
        None => format!("{stem} (entry {id})"),
    };
    path.with_file_name(renamed)
}

impl Session {
    /// The files a request names, and where a Disk Rebuild puts each of them, by entry id.
    fn copy_rows(&self, request: &CopyRequest) -> Result<(Vec<Row>, HashMap<i64, PathBuf>)> {
        self.with_database(|database| {
            let mut rows = Vec::new();
            let mut targets = HashMap::new();
            if let Some(disk_rebuild) = request.disk_rebuild {
                for file in database.disk_rebuild_files(disk_rebuild)? {
                    let Some(id) = file.row.id else { continue };
                    if is_copyable_file(&file.row) {
                        targets.insert(id, disk_rebuild_target(&file.folders, &file.row.name));
                        rows.push(file.row);
                    }
                }
            }
            for &id in &request.entry_ids {
                if let Some(row) = database.entry(id)? {
                    if is_copyable_file(&row) {
                        if request.direct {
                            targets.insert(id, PathBuf::from(sanitize_segment(&row.name)));
                        }
                        rows.push(row);
                    }
                }
            }
            for &folder in &request.folders {
                let under = database.files_to_copy_under(folder)?;
                if request.direct {
                    let base = database
                        .node(folder)?
                        .and_then(|node| node.path)
                        .unwrap_or_default();
                    let leaf = base
                        .rsplit('/')
                        .find(|segment| !segment.is_empty())
                        .unwrap_or("Volume root");
                    for row in &under {
                        let Some(id) = row.id else { continue };
                        let rest = row.path.as_deref().unwrap_or_default();
                        let rest = rest.strip_prefix(&base).unwrap_or(rest);
                        targets.entry(id).or_insert_with(|| {
                            relative_target(&format!("{leaf}{rest}"), &row.name)
                        });
                    }
                }
                rows.extend(under);
            }
            rows.sort_by_key(|row| row.id);
            rows.dedup_by_key(|row| row.id);
            Ok((rows, targets))
        })
    }

    fn source_whole_disk(&self) -> Option<String> {
        whole_disk_path(&self.path).and_then(|path| whole_of(&path.display().to_string()))
    }

    /// The folder copies go to when a request names none.
    /// The filesystem a destination is on, and why it must not be used, if it must not: on the
    /// disk being recovered, or read-only.
    fn destination_check(&self, destination: &Path) -> Result<(Filesystem, Option<String>)> {
        let filesystem = filesystem_of(destination)?;
        let bare = filesystem
            .device
            .strip_prefix("/dev/")
            .unwrap_or(&filesystem.device)
            .to_string();
        let info = list_disks(Some(&bare))
            .ok()
            .filter(|text| !text.trim().is_empty());
        let problem = destination_problem(
            self.source_whole_disk().as_deref(),
            &filesystem.device,
            info.as_deref(),
        )
        .or_else(|| {
            filesystem
                .read_only
                .then(|| "This destination is read-only.".to_string())
        });
        #[cfg(feature = "test-hooks")]
        let problem = problem.or_else(|| test_copy_problem(destination));
        Ok((filesystem, problem))
    }

    /// Free bytes at a destination that may be used, or why it may not.
    pub(crate) fn usable_destination(&self, destination: &Path) -> Result<u64> {
        if !destination.is_absolute() {
            bail!("The destination must be a full path.");
        }
        if !destination.is_dir() {
            bail!("{} is not a folder.", destination.display());
        }
        let (filesystem, problem) = self.destination_check(destination)?;
        if let Some(problem) = problem {
            bail!("{problem}");
        }
        Ok(filesystem.free_bytes)
    }

    pub fn salvage_drive(&self) -> Result<Option<String>> {
        self.with_database(|database| database.state(STATE_SALVAGE_DRIVE))
            .map(|value| value.filter(|path| !path.is_empty()))
    }

    /// Remembers a salvage drive for this volume. An unsafe destination is refused
    /// here, so the problem shows when it is chosen and not at copy time.
    pub fn set_salvage_drive(&self, destination: &str) -> Result<CopyPlan> {
        let request = CopyRequest {
            destination: destination.to_string(),
            ..CopyRequest::default()
        };
        let plan = self.copy_plan(&request)?;
        if let Some(reason) = &plan.refused {
            bail!("{reason}");
        }
        self.with_database(|database| database.set_state(STATE_SALVAGE_DRIVE, destination))?;
        Ok(plan)
    }

    pub fn clear_salvage_drive(&self) -> Result<()> {
        self.with_database(|database| database.set_state(STATE_SALVAGE_DRIVE, ""))
    }

    /// Fills in the salvage drive when a request names no destination.
    fn with_destination(&self, request: &CopyRequest) -> Result<CopyRequest> {
        let mut filled = request.clone();
        if filled.destination.trim().is_empty() {
            filled.destination = self.salvage_drive()?.unwrap_or_default();
        }
        Ok(filled)
    }

    /// Works out what a copy would do, without writing anything.
    pub fn copy_plan(&self, request: &CopyRequest) -> Result<CopyPlan> {
        let request = &self.with_destination(request)?;
        let (selected, below_floor, skipped_partial, skipped_partial_bytes) = {
            let mut selected = Vec::new();
            let (mut below, mut partial, mut partial_bytes) = (0, 0, 0);
            for row in self.copy_rows(request)?.0 {
                if row.confidence < request.min_confidence {
                    below += 1;
                } else if is_partial(&row) && !request.include_partial {
                    partial += 1;
                    partial_bytes += row.length;
                } else {
                    selected.push(row);
                }
            }
            (selected, below, partial, partial_bytes)
        };
        let bytes: u64 = selected.iter().map(|row| row.length).sum();
        let mut by_verdict: HashMap<String, u64> = HashMap::new();
        for row in &selected {
            *by_verdict.entry(row.verdict.clone()).or_insert(0) += 1;
        }
        let mut biggest: Vec<&Row> = selected.iter().collect();
        biggest.sort_by_key(|row| std::cmp::Reverse(row.length));
        let largest = biggest
            .iter()
            .take(LARGEST_SHOWN)
            .map(|row| serde_json::json!({"name": row.name, "bytes": row.length, "confidence": row.confidence}))
            .collect();

        let destination = PathBuf::from(&request.destination);
        let (device, free_bytes, refused) = if request.destination.trim().is_empty() {
            (
                None,
                0,
                Some("Choose a destination, or set a salvage drive, first.".to_string()),
            )
        } else if !destination.is_absolute() {
            (
                None,
                0,
                Some("The destination must be a full path.".to_string()),
            )
        } else {
            let (filesystem, problem) = self.destination_check(&destination)?;
            (Some(filesystem.device), filesystem.free_bytes, problem)
        };
        // A resumed copy skips these, and they already count against the free space.
        let already_copied_bytes = if destination.is_absolute() {
            let done = read_manifest(&manifest_path(&destination));
            selected
                .iter()
                .filter(|row| {
                    row.id
                        .and_then(|id| done.get(&id))
                        .is_some_and(still_on_destination)
                })
                .map(|row| row.length)
                .sum()
        } else {
            0
        };

        let zones = self.volume.bad_sectors();
        let (mut bad_sector_files, mut bad_sector_bytes) = (0u64, 0u64);
        if !zones.is_empty() {
            for row in &selected {
                let bad = self.bad_sector_bytes_of(row, &zones);
                if bad > 0 {
                    bad_sector_files += 1;
                    bad_sector_bytes += bad;
                }
            }
        }
        Ok(CopyPlan {
            bad_sector_files,
            bad_sector_bytes,
            files: selected.len() as u64,
            bytes,
            already_copied_bytes,
            destination: request.destination.clone(),
            destination_device: device,
            free_bytes,
            fits: bytes.saturating_sub(already_copied_bytes) <= free_bytes,
            refused,
            below_floor,
            skipped_partial,
            skipped_partial_bytes,
            largest,
            by_verdict,
        })
    }

    /// How many bytes of a file lie in a bad sector of the source (`zones`, in volume bytes): the clusters it
    /// is read from, after any rebuild or reassembly changed them, that fall in a zone. Whole clusters
    /// count as far as the file's length goes. A stream this cannot place counts none.
    pub fn bad_sector_bytes_of(&self, row: &Row, zones: &[(u64, u64)]) -> u64 {
        if zones.is_empty() {
            return 0;
        }
        let size = self.volume.geometry.cluster_size();
        let in_zone = |from: u64, to: u64| {
            zones
                .iter()
                .any(|(start, stop)| *start < to && *stop > from)
        };
        match self.with_database(|database| database.entry_source(&self.volume, row)) {
            Ok(crate::map::EntrySource::Clusters(clusters)) => {
                let mut claimed = 0u64;
                let mut bad = 0u64;
                for cluster in clusters {
                    if claimed >= row.length {
                        break;
                    }
                    let bytes = size.min(row.length - claimed);
                    let place = self.volume.cluster_offset(cluster);
                    if crate::allocation::valid_cluster(&self.volume.geometry, cluster)
                        && in_zone(place, place + size)
                    {
                        bad += bytes;
                    }
                    claimed += bytes;
                }
                bad
            }
            Ok(crate::map::EntrySource::Ntfs(stream)) => self
                .volume
                .ntfs
                .as_ref()
                .and_then(|access| access.source_ranges(&stream, 0, stream.length))
                .map_or(0, |places| {
                    places
                        .iter()
                        .filter(|(from, to)| in_zone(*from, *to))
                        .map(|(from, to)| to - from)
                        .sum()
                }),
            Ok(crate::map::EntrySource::Driver(_)) => 0,
            Err(_) => 0,
        }
    }

    /// Marks the files and folders of a Disk Rebuild listing that have bytes in a bad sector of the
    /// source: the files on this page by their chosen copy, and each folder by everything below it.
    /// Nothing is refused or changed: it is a flag and a count. A source without bad sectors costs nothing.
    pub fn flag_bad_sectors(
        &self,
        rebuild: i64,
        path: &[String],
        listing: &mut crate::disk_rebuild::Listing,
    ) -> Result<()> {
        let zones = self.volume.bad_sectors();
        if zones.is_empty() {
            return Ok(());
        }
        for file in &mut listing.files {
            file.bad_sector_bytes = self.bad_sector_bytes_of(&file.chosen, &zones);
        }
        if listing.folders.is_empty() {
            return Ok(());
        }
        // Everything below each folder: walk the tree once, then measure outside the database's lock.
        let mut below: Vec<(String, Row)> = Vec::new();
        self.with_database(|database| {
            database.walk_disk_rebuild(rebuild, |names, _shown, file| {
                if names.len() > path.len() && names.starts_with(path) {
                    below.push((names[path.len()].clone(), file.chosen));
                }
            })
        })?;
        let mut totals: HashMap<String, (u64, u64)> = HashMap::new();
        for (folder, row) in below {
            let bad = self.bad_sector_bytes_of(&row, &zones);
            if bad > 0 {
                let total = totals.entry(folder).or_insert((0, 0));
                total.0 += 1;
                total.1 += bad;
            }
        }
        for folder in &mut listing.folders {
            if let Some((files, bytes)) = totals.get(&folder.path_name) {
                folder.bad_sector_files = *files;
                folder.bad_sector_bytes = *bytes;
            }
        }
        Ok(())
    }

    /// The newest copy this volume knows about, whichever process is running it. A
    /// copy recorded as running that has stopped reporting is shown as stopped.
    pub fn copy_status(&self) -> Result<CopyStatus> {
        let own = self
            .copy
            .status
            .lock()
            .map_err(|_| anyhow!("copy lock poisoned"))?
            .clone();
        let mut stored: CopyStatus = self
            .with_database(|database| database.state(STATE_COPY_STATUS))?
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        if stored.state == "running"
            && now_millis().saturating_sub(stored.updated_at_millis) > COPY_STALE_MILLIS
        {
            stored.state = "stopped".into();
        }
        Ok(if own.updated_at_millis >= stored.updated_at_millis {
            own
        } else {
            stored
        })
    }

    /// Joins the local copy worker for tests, with a bound on inactivity.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn wait_for_copy(&self) -> Result<CopyStatus> {
        self.copy.wait_for_worker(COPY_LIMITS)?;
        self.copy_status()
    }

    /// Asks the running copy to stop, including one in another process.
    pub fn copy_stop(&self) {
        self.copy.stop.store(true, Ordering::Relaxed);
        let _ = self.with_database(|database| database.set_state(STATE_COPY_STOP, "1"));
    }

    fn should_stop(&self) -> bool {
        if self.copy.stop.load(Ordering::Relaxed) {
            return true;
        }
        let Ok(mut checked) = self.copy.last_stop_check.lock() else {
            return false;
        };
        if checked.is_some_and(|at| at.elapsed() < COPY_REPORT_INTERVAL) {
            return false;
        }
        *checked = Some(Instant::now());
        drop(checked);
        let requested = self
            .with_database(|database| database.state(STATE_COPY_STOP))
            .ok()
            .flatten()
            .is_some_and(|value| value == "1");
        if requested {
            self.copy.stop.store(true, Ordering::Relaxed);
        }
        requested
    }

    fn update_copy(&self, change: impl FnOnce(&mut CopyStatus)) {
        let Ok(mut status) = self.copy.status.lock() else {
            return;
        };
        change(&mut status);
        status.updated_at_millis = now_millis();
        let snapshot = status.clone();
        drop(status);
        self.save_copy_status(&snapshot);
    }

    /// Records progress where the app's window can read it, at most once a second
    /// while running, so it adds almost nothing to the copy's own work.
    fn save_copy_status(&self, status: &CopyStatus) {
        let Ok(mut saved) = self.copy.last_saved.lock() else {
            return;
        };
        let running = status.state == "running";
        if running && saved.is_some_and(|at| at.elapsed() < COPY_REPORT_INTERVAL) {
            return;
        }
        *saved = Some(Instant::now());
        drop(saved);
        if let Ok(text) = serde_json::to_string(status) {
            let _ = self.with_database(|database| database.set_state(STATE_COPY_STATUS, &text));
        }
    }

    /// Starts copying on a background thread.
    pub fn copy_start(self: &Arc<Self>, request: CopyRequest) -> Result<CopyPlan> {
        self.copy_start_groups(vec![request])
    }

    /// Starts copying several selections, one after another. Within each one,
    /// files are read in disk order. A file in more than one is copied once.
    pub fn copy_start_groups(self: &Arc<Self>, groups: Vec<CopyRequest>) -> Result<CopyPlan> {
        self.require_disk()?;
        let first = groups.first().context("nothing to copy")?;
        let mut request = self.with_destination(first)?;
        let groups: Vec<CopyRequest> = groups
            .iter()
            .map(|group| CopyRequest {
                destination: request.destination.clone(),
                ..group.clone()
            })
            .collect();
        request.entry_ids = groups
            .iter()
            .flat_map(|group| group.entry_ids.clone())
            .collect();
        request.folders = groups
            .iter()
            .flat_map(|group| group.folders.clone())
            .collect();
        request.disk_rebuild = groups.iter().find_map(|group| group.disk_rebuild);
        let plan = self.copy_plan(&request)?;
        if let Some(reason) = &plan.refused {
            bail!("{reason}");
        }
        if !plan.fits {
            bail!(
                "{} bytes selected, but the destination has only {} bytes free.",
                plan.bytes,
                plan.free_bytes
            );
        }
        if plan.files == 0 {
            bail!("Nothing to copy: no files match this selection.");
        }
        let mut slot = self
            .copy
            .thread
            .lock()
            .map_err(|_| anyhow!("copy lock poisoned"))?;
        if slot.as_ref().is_some_and(|handle| !handle.is_finished()) {
            bail!("A copy is already running.");
        }
        self.copy.stop.store(false, Ordering::Relaxed);
        self.with_database(|database| database.set_state(STATE_COPY_STOP, "0"))?;
        let destination = PathBuf::from(&request.destination);
        fs::create_dir_all(&destination)
            .with_context(|| format!("creating {}", destination.display()))?;
        let manifest = manifest_path(&destination);
        *self
            .copy
            .status
            .lock()
            .map_err(|_| anyhow!("copy lock poisoned"))? = CopyStatus {
            state: "running".into(),
            destination: request.destination.clone(),
            manifest: manifest.display().to_string(),
            files_total: plan.files,
            bytes_total: plan.bytes,
            started_at_millis: now_millis(),
            updated_at_millis: now_millis(),
            ..CopyStatus::default()
        };
        let session = Arc::clone(self);
        *slot = Some(std::thread::spawn(move || {
            let failed = recheck_recent_copies(&manifest, &|| session.copy.progressed());
            if failed > 0 {
                session.update_copy(|status| {
                    status.error = Some(format!(
                        "{failed} recent copies failed their hash after an interrupted run. They were renamed with .failed-check and are being copied again."
                    ));
                });
            }
            let mut seen = HashSet::new();
            let mut outcome = Ok(true);
            for group in &groups {
                outcome = session.run_copy(group, &destination, &manifest, &mut seen);
                if !matches!(outcome, Ok(true)) {
                    break;
                }
            }
            session.update_copy(|status| {
                status.current.clear();
                match outcome {
                    Ok(true) => status.state = "finished".into(),
                    Ok(false) => status.state = "stopped".into(),
                    Err(error) => {
                        status.state = "failed".into();
                        status.error = Some(format!("{error:#}"));
                    }
                }
            });
        }));
        Ok(plan)
    }

    /// Returns false if stopped early.
    fn run_copy(
        &self,
        request: &CopyRequest,
        destination: &Path,
        manifest_path: &Path,
        seen: &mut HashSet<i64>,
    ) -> Result<bool> {
        let (mut rows, targets) = self.copy_rows(request)?;
        rows.retain(|row| {
            row.confidence >= request.min_confidence
                && (request.include_partial || !is_partial(row))
                && row.id.is_some_and(|id| seen.insert(id))
        });
        // Disk order keeps the head moving forward, which is far faster on a spinning disk.
        rows.sort_by_key(|row| row.first_cluster);

        let done = read_manifest(manifest_path);
        let mut manifest = OpenOptions::new()
            .create(true)
            .append(true)
            .open(manifest_path)?;
        let mut last_commit = Instant::now();

        for row in rows {
            if self.should_stop() {
                let _ = self.copy.syncing(|| manifest.sync_all());
                return Ok(false);
            }
            let id = row.id.context("entry has no id")?;
            if done.get(&id).is_some_and(still_on_destination) {
                self.update_copy(|status| {
                    status.files_skipped += 1;
                    status.bytes_done += row.length;
                });
                continue;
            }
            self.update_copy(|status| status.current = row.name.clone());
            match self.copy_one(&row, id, destination, targets.get(&id)) {
                Ok(Some(result)) => {
                    writeln!(manifest, "{}", serde_json::to_string(&result)?)?;
                    manifest.flush()?;
                    if last_commit.elapsed() >= COMMIT_INTERVAL {
                        self.copy.syncing(|| manifest.sync_all())?;
                        last_commit = Instant::now();
                    }
                    self.update_copy(|status| {
                        status.files_done += 1;
                        // The rest of a file whose chain ended early, so the total still adds up.
                        status.bytes_done += row.length.saturating_sub(result.bytes_written);
                        status.bad_clusters += result.unreadable_clusters;
                        if result.status != "complete" {
                            status.files_partial += 1;
                        }
                        if result.extents_guessed {
                            status.files_guessed += 1;
                        }
                    });
                }
                Ok(None) => {
                    let _ = self.copy.syncing(|| manifest.sync_all());
                    return Ok(false);
                }
                // Every file after this one would fail the same way.
                Err(error) if self.volume.source().is_gone() => return Err(error),
                Err(error) => {
                    // One bad file must not end the copy, unless the destination is the problem.
                    let free = filesystem_of(destination)
                        .map(|filesystem| filesystem.free_bytes)
                        .unwrap_or(0);
                    if free < row.length {
                        bail!("The destination is out of space: {error:#}");
                    }
                    self.update_copy(|status| {
                        status.files_failed += 1;
                        status.bytes_done += row.length;
                        status.error = Some(format!("{}: {error:#}", row.name));
                    });
                }
            }
        }
        self.copy.syncing(|| manifest.sync_all())?;
        Ok(true)
    }

    /// Copies one file. Returns `None` if asked to stop partway.
    fn copy_one(
        &self,
        row: &Row,
        id: i64,
        destination: &Path,
        rebuilt: Option<&PathBuf>,
    ) -> Result<Option<ManifestRow>> {
        let source = self.with_database(|database| database.entry_source(&self.volume, row))?;
        let (clusters, ntfs, driver) = match source {
            crate::map::EntrySource::Clusters(clusters) => (clusters, None, None),
            crate::map::EntrySource::Ntfs(stream) => (Vec::new(), Some(stream), None),
            crate::map::EntrySource::Driver(stream) => (Vec::new(), None, Some(stream)),
        };
        let source_path = row.path.clone().unwrap_or_default();
        let relative = rebuilt
            .cloned()
            .unwrap_or_else(|| relative_target(&source_path, &row.name));
        let wanted = unused_path(&destination.join(relative), id);
        let parent = wanted.parent().context("target has no parent")?;
        fs::create_dir_all(parent)?;
        let temporary = parent.join(format!(".captain-salvage-partial-{id}"));
        let _ = fs::remove_file(&temporary);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;

        let cluster_size = self.volume.geometry.cluster_size();
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut unreadable = 0u64;
        let mut unreadable_ranges: Vec<ByteRange> = Vec::new();
        let mut bad_sector_ranges: Vec<ByteRange> = Vec::new();
        let bad_zones = self.volume.bad_sectors();
        let valid = row.valid_length.min(row.length);
        // An NTFS stream is read through the driver in pieces. A stretch of a stream held in runs
        // that cannot be read is zeros in the copy and a range in the manifest, as on FAT and exFAT.
        // A stream that cannot be read at all (compressed, encrypted, in other records, incomplete,
        // or a record that changed) ends the copy there: it is reported partial, and nothing is
        // filled in for it.
        let mut stream_error: Option<String> = None;
        if let Some(stream) = &ntfs {
            while written < row.length {
                if self.should_stop() {
                    drop(file);
                    let _ = fs::remove_file(&temporary);
                    return Ok(None);
                }
                let wanted = (row.length - written).min(MAX_RUN_BYTES);
                let mut chunk = match self.read_ntfs_stream_marked_bad(stream, written, wanted) {
                    Ok((chunk, missing, bad)) if !chunk.is_empty() => {
                        for range in bad {
                            let (from, to) =
                                (written + range.start, (written + range.end).min(valid));
                            push_range(&mut bad_sector_ranges, from, to);
                        }
                        for range in missing {
                            // Only what the file has written: zeros past its valid length are
                            // NTFS's own.
                            let (from, to) =
                                (written + range.start, (written + range.end).min(valid));
                            if from < to {
                                unreadable += (to - from).div_ceil(cluster_size);
                                push_range(&mut unreadable_ranges, from, to);
                            }
                        }
                        chunk
                    }
                    Ok(_) => {
                        stream_error = Some("the stream ended early".into());
                        break;
                    }
                    Err(error) => {
                        stream_error = Some(format!("{error:#}"));
                        break;
                    }
                };
                if let Err(error) = self.require_disk() {
                    drop(file);
                    let _ = fs::remove_file(&temporary);
                    return Err(error);
                }
                // Bytes past the valid length are defined as zeros on NTFS too.
                if written + chunk.len() as u64 > valid {
                    let keep = valid.saturating_sub(written) as usize;
                    chunk[keep..].fill(0);
                }
                file.write_all(&chunk)?;
                hasher.update(&chunk);
                written += chunk.len() as u64;
                self.update_copy(|status| status.bytes_done += chunk.len() as u64);
            }
        }
        // The rebuild changes where a file is placed. Its source is still the plan from the driver's walk.
        let rebuild_plan = driver
            .as_ref()
            .filter(|stream| rebuilt.is_some() && stream.node.is_none() && stream.length != 0)
            .map(|stream| stream.walk.plan())
            // An old map or a damaged record can disagree with its walk. Keep its copy bounded by the recorded size.
            .filter(|plan| plan.length().is_some_and(|length| length <= row.length));
        if let (Some(plan), Some(layer)) = (rebuild_plan, self.volume.driver()) {
            if self.should_stop() {
                drop(file);
                let _ = fs::remove_file(&temporary);
                return Ok(None);
            }
            let mut stopped = false;
            let result = layer.materialize(
                &plan,
                &mut PlanCopySink(|bytes: &[u8]| {
                    if self.should_stop() {
                        stopped = true;
                        return Err(std::io::Error::other("the copy was stopped"));
                    }
                    self.require_disk().map_err(std::io::Error::other)?;
                    file.write_all(bytes)?;
                    hasher.update(bytes);
                    written += bytes.len() as u64;
                    self.update_copy(|status| status.bytes_done += bytes.len() as u64);
                    Ok(())
                }),
            );
            if stopped {
                drop(file);
                let _ = fs::remove_file(&temporary);
                return Ok(None);
            }
            match result {
                Ok(report) => {
                    for range in report.unreadable() {
                        let from = range.offset;
                        let to = (from + range.length).min(valid);
                        if from < to {
                            unreadable += (to - from).div_ceil(cluster_size);
                            push_range(&mut unreadable_ranges, from, to);
                        }
                    }
                    if written < row.length {
                        stream_error = Some("the stream ended early".into());
                    }
                }
                Err(error)
                    if matches!(
                        error.downcast_ref::<fs_core::layers::SalvageError>(),
                        Some(fs_core::layers::SalvageError::Sink(_))
                    ) =>
                {
                    drop(file);
                    let _ = fs::remove_file(&temporary);
                    return Err(error);
                }
                Err(error) => stream_error = Some(format!("{error:#}")),
            }
        } else if let Some(stream) = &driver {
            while written < stream.length {
                if self.should_stop() {
                    drop(file);
                    let _ = fs::remove_file(&temporary);
                    return Ok(None);
                }
                let wanted = (stream.length - written).min(MAX_RUN_BYTES);
                let read = match self.volume.read_driver(stream, written, wanted) {
                    Ok(read) if !read.data.is_empty() => read,
                    Ok(_) => {
                        stream_error = Some("the stream ended early".into());
                        break;
                    }
                    Err(error) => {
                        stream_error = Some(format!("{error:#}"));
                        break;
                    }
                };
                for range in &read.unreadable {
                    let from = written + range.offset;
                    let to = (from + range.length).min(valid);
                    if from < to {
                        unreadable += (to - from).div_ceil(cluster_size);
                        push_range(&mut unreadable_ranges, from, to);
                    }
                }
                if let Err(error) = self.require_disk() {
                    drop(file);
                    let _ = fs::remove_file(&temporary);
                    return Err(error);
                }
                file.write_all(&read.data)?;
                hasher.update(&read.data);
                written += read.data.len() as u64;
                self.update_copy(|status| status.bytes_done += read.data.len() as u64);
            }
        }
        if let (Some(error), 0) = (&stream_error, written) {
            drop(file);
            let _ = fs::remove_file(&temporary);
            bail!("nothing of this stream could be read, so no file was made: {error}");
        }
        // A FAT or exFAT stream is read from its typed ranges, as the preview reads it: readable bytes from the disk (a cluster
        // that cannot be read is zeros in the copy and a range in the manifest, so one bad cluster never costs the rest of the
        // file), and bytes past the valid length are zeros by definition. The stream ends where its clusters do.
        if ntfs.is_none() && driver.is_none() {
            let total = row.length.min(clusters.len() as u64 * cluster_size);
            let ranges = crate::ranges::RangeList::from_clusters(
                &self.volume.geometry,
                &clusters,
                total,
                valid,
            );
            while written < total {
                if self.should_stop() {
                    drop(file);
                    let _ = fs::remove_file(&temporary);
                    return Ok(None);
                }
                let end = (written + MAX_RUN_BYTES).min(total);
                let (chunk, missing) =
                    ranges.read(written, end, cluster_size, &mut |offset, length| {
                        self.volume.read_bytes(offset, length as usize).ok()
                    });
                for (from, to) in missing {
                    unreadable += (to - from).div_ceil(cluster_size);
                    push_range(&mut unreadable_ranges, from, to);
                    // A cluster that could not be read and lies in a bad sector of the source is named as one.
                    for place in (from / cluster_size)..=((to - 1) / cluster_size) {
                        let disk = self.volume.cluster_offset(clusters[place as usize]);
                        if bad_zones
                            .iter()
                            .any(|(first, last)| *first < disk + cluster_size && *last > disk)
                        {
                            push_range(
                                &mut bad_sector_ranges,
                                place * cluster_size,
                                ((place + 1) * cluster_size).min(row.length),
                            );
                        }
                    }
                }
                if let Err(error) = self.require_disk() {
                    drop(file);
                    let _ = fs::remove_file(&temporary);
                    return Err(error);
                }
                file.write_all(&chunk)?;
                hasher.update(&chunk);
                written += chunk.len() as u64;
                self.update_copy(|status| status.bytes_done += chunk.len() as u64);
            }
        }
        self.copy.syncing(|| push_to_destination(&file))?;
        drop(file);

        let sha256: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if hash_file(&temporary, &|| self.copy.progressed())? != sha256 {
            let _ = fs::remove_file(&temporary);
            bail!("the copy on the destination does not match what was read, so it was discarded");
        }
        let target = unused_path(&wanted, id);
        fs::rename(&temporary, &target)?;
        if let Some(time) = row.modified.as_deref().and_then(modified_time) {
            if let Ok(handle) = File::options().write(true).open(&target) {
                let _ = handle.set_modified(time);
            }
        }

        let (format, valid_fraction, breaks) = if written <= MAX_FORMAT_CHECK_BYTES {
            let report = verify_stream(&row.name, &fs::read(&target)?);
            if report.format == "unknown" {
                (None, None, None)
            } else {
                (
                    Some(report.format.clone()),
                    Some(report.valid_fraction),
                    Some(report.breaks.len() as u64),
                )
            }
        } else {
            (None, None, None)
        };
        let status = if let Some(error) = &stream_error {
            format!("partial: could not read the stream ({error})")
        } else if written < row.length {
            "partial: chain ended early".to_string()
        } else if unreadable > 0 && (ntfs.is_some() || driver.is_some()) {
            "partial: unreadable parts of the stream filled with zeros".to_string()
        } else if unreadable > 0 {
            "partial: unreadable clusters filled with zeros".to_string()
        } else if row.clusters_allocated > 0 && row.verdict != VERDICT_LIVE {
            "partial: some clusters are in use by current files".to_string()
        } else {
            "complete".to_string()
        };
        Ok(Some(ManifestRow {
            id,
            name: row.name.clone(),
            source_path,
            target: target.display().to_string(),
            length: row.length,
            bytes_written: written,
            sha256,
            status,
            verdict: row.verdict.clone(),
            confidence: row.confidence,
            reason: row.reason.clone(),
            first_cluster: row.first_cluster,
            clusters_found: if ntfs.is_some() || driver.is_some() {
                row.clusters_found
            } else {
                clusters.len() as u64
            },
            clusters_needed: row.length.div_ceil(cluster_size),
            unreadable_clusters: unreadable,
            unreadable_ranges,
            bad_sector_ranges,
            format,
            format_valid_fraction: valid_fraction,
            format_breaks: breaks,
            copied_at_millis: now_millis(),
            extents_guessed: row.guessed,
        }))
    }
}

/// Set when the app runs under the window tests (`tests/window/harness.py`). Like everything
/// here that reads a test variable, it exists only in a build with the `test-hooks` feature.
#[cfg(feature = "test-hooks")]
const TEST_UI: &str = "SALVAGE_TEST_UI";
/// A folder a test copy of the app may also write recovered files to, besides its HOME and the
/// temp folder.
#[cfg(feature = "test-hooks")]
const TEST_COPY_ROOT: &str = "SALVAGE_TEST_COPY_ROOT";

/// Why a test copy of the app may not write to this folder, if it may not. Under the window
/// tests, copies stay inside HOME (a throwaway one), the temp folder, or `SALVAGE_TEST_COPY_ROOT`,
/// so a test that starts a copy can never write to a real drive.
#[cfg(feature = "test-hooks")]
pub(crate) fn test_copy_problem(destination: &Path) -> Option<String> {
    std::env::var_os(TEST_UI)?;
    let refused = || {
        Some(format!(
            "Window tests may only copy into their own home or a temporary folder, not {}.",
            destination.display()
        ))
    };
    let mut roots: Vec<PathBuf> = [TEST_COPY_ROOT, "HOME"]
        .iter()
        .filter_map(|name| std::env::var_os(name).map(PathBuf::from))
        .collect();
    roots.push(std::env::temp_dir());
    roots.push(PathBuf::from("/tmp"));
    if inside_any(destination, &roots) {
        None
    } else {
        refused()
    }
}

/// Whether a path is inside one of these absolute folders, as written or after resolving the
/// folder's links (`/tmp` is `/private/tmp`). A path that climbs with `..` is never inside.
#[cfg(feature = "test-hooks")]
fn inside_any(path: &Path, roots: &[PathBuf]) -> bool {
    if path
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        return false;
    }
    roots.iter().filter(|root| root.is_absolute()).any(|root| {
        path.starts_with(root)
            || root
                .canonicalize()
                .is_ok_and(|real| path.starts_with(&real))
    })
}

/// Mounted volumes that could receive a copy, with how much room each has. Under the window
/// tests only HOME is listed, so no real drive is ever offered as the default.
pub fn list_volumes(source: Option<&Path>) -> Result<Vec<Value>> {
    let source_whole = source
        .and_then(whole_disk_path)
        .and_then(|path| whole_of(&path.display().to_string()));
    let mut volumes = Vec::new();
    let mut candidates = vec![std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")?];
    #[cfg(feature = "test-hooks")]
    let list_real_drives = std::env::var_os(TEST_UI).is_none();
    #[cfg(not(feature = "test-hooks"))]
    let list_real_drives = true;
    if list_real_drives {
        for item in fs::read_dir("/Volumes")?.flatten() {
            candidates.push(item.path());
        }
    }
    for path in candidates {
        let Ok(filesystem) = filesystem_of(&path) else {
            continue;
        };
        let bare = filesystem
            .device
            .strip_prefix("/dev/")
            .unwrap_or(&filesystem.device)
            .to_string();
        let info = list_disks(Some(&bare))
            .ok()
            .filter(|text| !text.trim().is_empty());
        let refused =
            destination_problem(source_whole.as_deref(), &filesystem.device, info.as_deref())
                .or_else(|| {
                    filesystem
                        .read_only
                        .then(|| "This destination is read-only.".to_string())
                });
        volumes.push(serde_json::json!({
            "path": path,
            "device": filesystem.device,
            "freeBytes": filesystem.free_bytes,
            "refused": refused,
        }));
    }
    Ok(volumes)
}

#[cfg(test)]
mod tests {
    use super::{hash_reader, CopyControl, CopyLimits, CopyProgress, CopyStatus, COPY_LIMITS};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// A reader that takes a moment over each of its blocks, as a busy disk does.
    struct Slow {
        blocks: usize,
        each: Duration,
    }

    impl std::io::Read for Slow {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.blocks == 0 {
                return Ok(0);
            }
            self.blocks -= 1;
            std::thread::sleep(self.each);
            buffer[0] = 1;
            Ok(1)
        }
    }

    fn waited(
        limits: CopyLimits,
        work: impl FnOnce(&CopyControl) + Send + 'static,
    ) -> anyhow::Result<()> {
        let copy = Arc::new(CopyControl::default());
        let worker = copy.clone();
        *copy.thread.lock().unwrap() = Some(std::thread::spawn(move || work(&worker)));
        copy.wait_for_worker(limits)
    }

    const SHORT: CopyLimits = CopyLimits {
        idle: Duration::from_millis(400),
        sync: Duration::from_secs(4),
    };

    #[test]
    fn hashing_what_was_written_counts_as_progress() {
        let hash = |blocks, each| {
            move |copy: &CopyControl| {
                hash_reader(Slow { blocks, each }, &|| copy.progressed()).unwrap();
            }
        };
        // Four times the bound in all, and never near it between two blocks.
        waited(SHORT, hash(32, Duration::from_millis(50))).unwrap();
        let error = waited(SHORT, hash(1, Duration::from_millis(1500))).unwrap_err();
        assert!(error.to_string().contains("made no progress"), "{error}");
    }

    #[test]
    fn a_sync_has_a_longer_bound_of_its_own() {
        let sync = |time| {
            move |copy: &CopyControl| {
                copy.syncing(|| std::thread::sleep(time));
            }
        };
        waited(SHORT, sync(Duration::from_millis(1200))).unwrap();
        let stuck = CopyLimits {
            sync: Duration::from_millis(600),
            ..SHORT
        };
        let error = waited(stuck, sync(Duration::from_millis(2500))).unwrap_err();
        assert!(
            error.to_string().contains("did not finish a sync"),
            "{error}"
        );
    }

    #[test]
    fn a_copy_worker_that_panics_fails_the_wait() {
        let error = waited(SHORT, |_| panic!("on purpose")).unwrap_err();
        assert!(error.to_string().contains("panicked"), "{error}");
    }

    #[test]
    fn slow_copy_progress_resets_the_inactivity_bound() {
        let start = Instant::now();
        let mut progress = CopyProgress::new(start);
        let mut status = CopyStatus {
            state: "running".into(),
            ..Default::default()
        };
        let mut at = |status: &CopyStatus, seconds| {
            progress.observe(
                status,
                0,
                false,
                start + Duration::from_secs(seconds),
                COPY_LIMITS,
            )
        };
        for seconds in [0, 80, 160, 240] {
            status.bytes_done += 512;
            at(&status, seconds).unwrap();
            // A wait between chunks is fine, even after the old total deadline.
            at(&status, seconds + 79).unwrap();
        }
        let error = at(&status, 360).unwrap_err();
        assert!(error.to_string().contains("made no progress"), "{error}");
    }

    #[test]
    fn an_idle_copy_worker_fails_the_wait_without_consuming_the_handle() {
        let copy = CopyControl::default();
        let (release, blocked) = std::sync::mpsc::channel();
        *copy.thread.lock().unwrap() = Some(std::thread::spawn(move || {
            let _ = blocked.recv();
        }));
        let none = CopyLimits {
            idle: Duration::ZERO,
            ..COPY_LIMITS
        };
        let error = copy.wait_for_worker(none).unwrap_err();
        assert!(error.to_string().contains("made no progress"), "{error}");
        release.send(()).unwrap();
        copy.wait_for_worker(COPY_LIMITS).unwrap();
    }

    #[test]
    fn live_files_own_their_allocation_while_lost_files_may_be_reused() {
        let mut row = crate::map::Row {
            clusters_needed: 2,
            clusters_found: 2,
            clusters_allocated: 2,
            verdict: crate::map::VERDICT_LIVE.into(),
            ..Default::default()
        };
        assert!(!super::is_partial(&row));
        row.clusters_found = 1;
        assert!(super::is_partial(&row));
        row.clusters_found = 2;
        row.verdict = crate::map::VERDICT_PARTIAL.into();
        assert!(super::is_partial(&row));
        row.clusters_allocated = 0;
        assert!(!super::is_partial(&row));
    }
    #[cfg(feature = "test-hooks")]
    #[test]
    fn only_a_live_entry_with_no_bytes_is_copied_empty() {
        let live = crate::map::Row {
            kind: "file".into(),
            in_use: true,
            checksum_ok: true,
            verdict: crate::map::VERDICT_EMPTY.into(),
            ..Default::default()
        };
        assert!(super::is_copyable_file(&live));
        let deleted = crate::map::Row {
            in_use: false,
            ..live.clone()
        };
        assert!(!super::is_copyable_file(&deleted));
        let damaged = crate::map::Row {
            checksum_ok: false,
            ..live.clone()
        };
        assert!(!super::is_copyable_file(&damaged));
        let folder = crate::map::Row {
            kind: "missing-folder".into(),
            ..live.clone()
        };
        assert!(!super::is_copyable_file(&folder));
        let with_bytes = crate::map::Row {
            length: 3,
            in_use: false,
            verdict: crate::map::VERDICT_PLAUSIBLE.into(),
            ..live
        };
        assert!(super::is_copyable_file(&with_bytes));
    }
    #[cfg(feature = "test-hooks")]
    #[test]
    fn test_copies_stay_inside_their_folders() {
        let roots = [PathBuf::from("/tmp/fakehome"), PathBuf::from("relative")];
        assert!(inside_any(Path::new("/tmp/fakehome/recovered"), &roots));
        assert!(!inside_any(
            Path::new("/Volumes/Drive/captain-salvage-recovered"),
            &roots
        ));
        assert!(!inside_any(
            Path::new("/tmp/fakehome/../../Volumes/Drive"),
            &roots
        ));
        assert!(!inside_any(Path::new("relative/folder"), &roots));
    }

    use super::*;

    #[test]
    fn a_name_too_long_for_the_destination_is_cut_before_its_extension() {
        // NTFS and exFAT allow 255 UTF-16 units, and the destination only so many bytes.
        let long = format!("{}.txt", "L".repeat(251));
        let cut = sanitize_segment(&long);
        assert!(cut.len() <= MAX_NAME_BYTES, "{} bytes", cut.len());
        assert!(cut.starts_with("LLLL") && cut.ends_with(".txt"), "{cut}");
        // Cut by character, so a name of four-byte characters stays valid text.
        let emoji = format!("{}.jpeg", "\u{1F600}".repeat(100));
        let cut = sanitize_segment(&emoji);
        assert!(
            cut.len() <= MAX_NAME_BYTES && cut.ends_with(".jpeg"),
            "{cut}"
        );
        assert!(cut.starts_with('\u{1F600}'));
        // A name that fits, a name with no extension, and a dot that begins the name are not changed
        // more than before.
        assert_eq!(sanitize_segment("report.pdf"), "report.pdf");
        assert_eq!(
            sanitize_segment(&"d".repeat(300)),
            "d".repeat(MAX_NAME_BYTES)
        );
        let hidden = format!(".{}", "h".repeat(300));
        assert_eq!(sanitize_segment(&hidden).len(), MAX_NAME_BYTES);
        // An "extension" too long to be one is cut with the rest.
        let odd = format!("a.{}", "x".repeat(300));
        assert_eq!(sanitize_segment(&odd).len(), MAX_NAME_BYTES);
    }

    #[test]
    fn a_copy_date_uses_the_recorded_zone_or_else_this_macs() {
        let seconds = |text: &str| {
            modified_time(text)
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|since| since.as_secs() as i64)
        };
        // 12:00 at UTC+2 is 10:00 UTC.
        assert_eq!(seconds("2024-05-01T12:00:00+02:00"), Some(1_714_557_600));
        assert_eq!(seconds("2024-05-01T05:00:00-05:00"), Some(1_714_557_600));
        // With no zone recorded, the clock time is read in this Mac's zone, so turning the
        // result back into local time gives the same clock time.
        let local = seconds("2024-05-01T12:00:00").expect("local time");
        // SAFETY: a zeroed `tm` is valid, and localtime_r fills it from a valid time.
        let mut fields: libc::tm = unsafe { std::mem::zeroed() };
        let at: libc::time_t = local;
        unsafe { libc::localtime_r(&at, &mut fields) };
        assert_eq!(
            (
                fields.tm_year + 1900,
                fields.tm_mon + 1,
                fields.tm_mday,
                fields.tm_hour,
                fields.tm_min
            ),
            (2024, 5, 1, 12, 0)
        );
        assert_eq!(seconds("not a date"), None);
    }
}
