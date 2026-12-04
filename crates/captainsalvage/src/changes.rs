//! What changed on a volume since its baseline.
//!
//! The first time a volume is opened, its boot regions, FAT, allocation bitmap and root
//! directory are hashed, and a copy of them is kept on the Mac beside the hash. When the hash
//! later differs, comparing that copy with the disk says what was written: which clusters were
//! free then and are in use now, which FAT entries and root entries changed, and so which found
//! files lost data. Nothing here reads or writes anything but the Mac's own copy.

use crate::filesystem::{salvage, SalvageEntry as EntrySet};
use crate::volume::Volume;
use anyhow::{Context, Result};
use fs_exfat::primitives;
use fs_exfat::primitives::{
    checked_bitmap_bit as bit, checked_fat_entry as fat_entry, find_sets, Limits, FIRST_CLUSTER,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::path::Path;

#[path = "snapshot_files.rs"]
mod snapshot_files;
pub use snapshot_files::{SnapshotChange, SnapshotComparison, SnapshotFiles};

/// The manifest's file name, beside the copied bytes.
const MANIFEST_FILE: &str = "manifest.json";

/// What a copy's manifest says now. Version 1 is a copy with no manifest: the five files below,
/// which every copy made before manifests was.
const MANIFEST_VERSION: u32 = 2;

const SNAPSHOT_IO_BYTES: usize = 1024 * 1024;

/// The regions of a version 1 copy, in the order the structure hash covers them: file name and
/// what the bytes are.
const REGIONS_V1: [(&str, &str); 5] = [
    ("boot_main.bin", "the main boot region"),
    ("boot_backup.bin", "the backup boot region"),
    ("fat.bin", "the allocation table"),
    ("bitmap.bin", "the allocation bitmap"),
    ("root.bin", "the root directory"),
];

/// One named region of a copy: where its bytes are kept, how long they are, their hash and what
/// they are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    pub name: String,
    pub file: String,
    /// Where on the volume the region's first byte was read from, in bytes, when the copy can say: the boot region at 0, the
    /// backup where the format keeps it, the table where its geometry puts it. A region made of several places (the NTFS records
    /// of the root, a FAT32 root directory in clusters) says where its first piece was. `None` for a region that has no place on
    /// the volume (an empty one), or that cannot be told from the copy (an exFAT allocation bitmap).
    pub offset: Option<u64>,
    pub length: u64,
    pub sha256: String,
    pub what: String,
}

impl Region {
    fn new(file: &str, what: &str, offset: Option<u64>, length: usize, sha256: String) -> Self {
        Self {
            name: file.trim_end_matches(".bin").to_string(),
            file: file.to_string(),
            offset,
            length: length as u64,
            sha256,
            what: what.to_string(),
        }
    }
}

/// What a copy holds, stored beside its bytes as `manifest.json`. The structure hash covers the
/// regions in this order, so a filesystem with other metadata regions adds regions here and not
/// fixed fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureManifest {
    pub version: u32,
    pub regions: Vec<Region>,
    /// The regions that could not be read when the copy was made, and why. Such a region is empty here.
    /// Left out when every region was read, so a copy of a volume read whole is as it always was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Unread>,
}

/// A region of a volume's structures that could not be read, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Unread {
    /// The region's name, as in the manifest: `bitmap`.
    pub region: String,
    pub why: String,
}

fn hex(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}

fn hex_digest(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The volume's structures, byte for byte, as the structure hash covers them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructureCopy {
    pub main: Vec<u8>,
    pub backup: Vec<u8>,
    pub fat: Vec<u8>,
    pub bitmap: Vec<u8>,
    pub root: Vec<u8>,
    /// What could not be read, empty for every volume but one whose allocation bitmap is unreadable.
    pub unread: Vec<Unread>,
}

impl From<primitives::StructureCopy> for StructureCopy {
    fn from(copy: primitives::StructureCopy) -> Self {
        Self {
            main: copy.main,
            backup: copy.backup,
            fat: copy.fat,
            bitmap: copy.bitmap,
            root: copy.root,
            unread: Vec::new(),
        }
    }
}

impl From<StructureCopy> for primitives::StructureCopy {
    fn from(copy: StructureCopy) -> Self {
        Self {
            main: copy.main,
            backup: copy.backup,
            fat: copy.fat,
            bitmap: copy.bitmap,
            root: copy.root,
        }
    }
}

impl StructureCopy {
    /// Whether this region could not be read when the copy was made.
    pub fn is_unread(&self, region: &str) -> bool {
        self.unread.iter().any(|unread| unread.region == region)
    }

    fn parts(&self) -> [&[u8]; 5] {
        [
            &self.main,
            &self.backup,
            &self.fat,
            &self.bitmap,
            &self.root,
        ]
    }

    /// What this copy holds, region by region, with where on the volume each was read from where that is known.
    pub fn manifest(&self) -> StructureManifest {
        let offsets = salvage::region_offsets(self);
        StructureManifest {
            version: MANIFEST_VERSION,
            regions: REGIONS_V1
                .into_iter()
                .zip(self.parts())
                .zip(offsets)
                .map(|(((file, what), part), offset)| {
                    Region::new(file, what, offset, part.len(), hex(part))
                })
                .collect(),
            unread: self.unread.clone(),
        }
    }

    /// The hash of the regions, in the manifest's order. It is the same for a version 1 copy and
    /// for the version 2 copy of the same bytes, so a baseline hash recorded before manifests
    /// still matches.
    pub fn hash(&self) -> String {
        let mut hasher = Sha256::new();
        for part in self.parts() {
            hasher.update(part);
        }
        hex_digest(&hasher.finalize())
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        self.save_hashed(dir).map(|_| ())
    }

    /// Writes and hashes the snapshot in manifest order without copying the region bytes.
    pub(crate) fn save_hashed(&self, dir: &Path) -> Result<String> {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let offsets = salvage::region_offsets(self);
        let mut snapshot = Sha256::new();
        let mut regions = Vec::with_capacity(REGIONS_V1.len());
        for (((file, what), part), offset) in REGIONS_V1.into_iter().zip(self.parts()).zip(offsets)
        {
            let mut out =
                fs::File::create(dir.join(file)).with_context(|| format!("creating {file}"))?;
            let mut region = Sha256::new();
            for chunk in part.chunks(SNAPSHOT_IO_BYTES) {
                out.write_all(chunk)
                    .with_context(|| format!("writing {file}"))?;
                region.update(chunk);
                snapshot.update(chunk);
            }
            regions.push(Region::new(
                file,
                what,
                offset,
                part.len(),
                hex_digest(&region.finalize()),
            ));
        }
        let manifest = StructureManifest {
            version: MANIFEST_VERSION,
            regions,
            unread: self.unread.clone(),
        };
        // The manifest goes last: a copy that stopped part way has none, so it reads as a
        // version 1 copy, and is then kept only if its bytes still hash to the baseline.
        let file = fs::File::create(dir.join(MANIFEST_FILE))
            .with_context(|| format!("creating {MANIFEST_FILE}"))?;
        let mut out = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut out, &manifest)
            .with_context(|| format!("writing {MANIFEST_FILE}"))?;
        out.flush()
            .with_context(|| format!("flushing {MANIFEST_FILE}"))?;
        Ok(hex_digest(&snapshot.finalize()))
    }

    /// The copy in `dir`, if every region is there. A copy with no manifest is version 1 and is
    /// read as it is, never rewritten. One with a manifest must hold exactly the regions it
    /// names, each with the length and hash it records.
    pub fn load(dir: &Path) -> Option<Self> {
        Self::load_with_hash(dir).map(|(copy, _)| copy)
    }

    pub(crate) fn load_with_hash(dir: &Path) -> Option<(Self, String)> {
        let mut parts = Default::default();
        let (hash, unread) = Self::scan(dir, Some(&mut parts))?;
        let [main, backup, fat, bitmap, root] = parts;
        Some((
            Self {
                main,
                backup,
                fat,
                bitmap,
                root,
                unread,
            },
            hash,
        ))
    }

    pub(crate) fn verifies_hash(dir: &Path, expected: &str) -> bool {
        Self::scan(dir, None).is_some_and(|(hash, _)| hash == expected)
    }

    /// Validate and hash the same stream whether the caller needs the raw
    /// regions or just their hash. Legacy snapshots have no per-region digest.
    fn scan(
        dir: &Path,
        mut parts: Option<&mut [Vec<u8>; REGIONS_V1.len()]>,
    ) -> Option<(String, Vec<Unread>)> {
        let manifest: Option<StructureManifest> = match fs::File::open(dir.join(MANIFEST_FILE)) {
            Ok(file) => Some(serde_json::from_reader(BufReader::new(file)).ok()?),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(_) => return None,
        };
        if manifest.as_ref().is_some_and(|manifest| {
            manifest.version > MANIFEST_VERSION
                || !manifest
                    .regions
                    .iter()
                    .map(|region| region.file.as_str())
                    .eq(REGIONS_V1.iter().map(|(file, _)| *file))
        }) {
            return None;
        }

        let mut snapshot = Sha256::new();
        let mut buffer = vec![0; SNAPSHOT_IO_BYTES];
        for (index, (file, _)) in REGIONS_V1.into_iter().enumerate() {
            let expected = manifest.as_ref().map(|manifest| &manifest.regions[index]);
            let mut reader = fs::File::open(dir.join(file)).ok()?;
            let length = reader.metadata().ok()?.len();
            if expected.is_some_and(|region| region.length != length) {
                return None;
            }
            let mut output = parts.as_deref_mut().map(|parts| &mut parts[index]);
            if let Some(output) = &mut output {
                output
                    .try_reserve_exact(usize::try_from(length).ok()?)
                    .ok()?;
            }
            let mut region = expected.map(|_| Sha256::new());
            let mut remaining = length;
            while remaining != 0 {
                let count = remaining.min(buffer.len() as u64) as usize;
                let chunk = &mut buffer[..count];
                reader.read_exact(chunk).ok()?;
                snapshot.update(&*chunk);
                if let Some(region) = &mut region {
                    region.update(&*chunk);
                }
                if let Some(output) = &mut output {
                    output.extend_from_slice(chunk);
                }
                remaining -= count as u64;
            }
            // A shorter file fails read_exact above. A longer one must not
            // silently pass verification with only its original prefix.
            if !matches!(reader.read_exact(&mut buffer[..1]), Err(error) if error.kind() == ErrorKind::UnexpectedEof)
            {
                return None;
            }
            if let Some((expected, region)) = expected.zip(region) {
                if hex_digest(&region.finalize()) != expected.sha256 {
                    return None;
                }
            }
        }
        let unread = manifest.map_or_else(Vec::new, |manifest| manifest.unread);
        Some((hex_digest(&snapshot.finalize()), unread))
    }
}

/// One root directory entry that differs between the baseline and now.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootChange {
    pub name: String,
    pub before: Option<EntryState>,
    pub after: Option<EntryState>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryState {
    pub in_use: bool,
    pub is_dir: bool,
    pub first_cluster: u32,
    pub length: u64,
    pub created: Option<String>,
    pub modified: Option<String>,
}

impl From<&EntrySet> for EntryState {
    fn from(set: &EntrySet) -> Self {
        Self {
            in_use: set.in_use,
            is_dir: set.is_dir,
            first_cluster: set.first_cluster,
            length: set.length,
            created: set.created.clone(),
            modified: set.modified.clone(),
        }
    }
}

/// A found file or folder that claimed a cluster written since the baseline.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AffectedEntry {
    pub id: i64,
    pub name: String,
    pub path: Option<String>,
    pub length: u64,
    pub is_dir: bool,
    pub clusters_written: u64,
}

/// What differs between the baseline copy and the disk now.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureChanges {
    pub baseline_recorded_at_millis: u64,
    /// When this difference was first seen. A later, different change resets it.
    pub detected_at_millis: u64,
    pub current_hash: String,
    pub boot_main_bytes: u64,
    pub boot_backup_bytes: u64,
    pub fat_entries: u64,
    /// Clusters free at the baseline and in use now, so written since.
    pub written_clusters: Vec<u32>,
    /// Clusters in use at the baseline and free now.
    pub freed_clusters: u64,
    pub root_entries: Vec<RootChange>,
    pub affected: Vec<AffectedEntry>,
}

/// A short account of the changes, for the status every screen polls.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeSummary {
    pub detected_at_millis: u64,
    pub written_clusters: u64,
    pub fat_entries: u64,
    pub root_entries: Vec<String>,
    pub boot_changed: bool,
    pub affected_files: u64,
    pub affected_bytes: u64,
}

impl StructureChanges {
    pub fn summary(&self) -> ChangeSummary {
        let files = self.affected.iter().filter(|entry| !entry.is_dir);
        ChangeSummary {
            detected_at_millis: self.detected_at_millis,
            written_clusters: self.written_clusters.len() as u64,
            fat_entries: self.fat_entries,
            root_entries: self
                .root_entries
                .iter()
                .map(|entry| entry.name.clone())
                .collect(),
            boot_changed: self.boot_main_bytes + self.boot_backup_bytes > 0,
            affected_files: files.clone().count() as u64,
            affected_bytes: files.map(|entry| entry.length).sum(),
        }
    }
}

fn differing_bytes(before: &[u8], after: &[u8]) -> u64 {
    let common = before
        .iter()
        .zip(after)
        .filter(|(left, right)| left != right)
        .count();
    (common + before.len().abs_diff(after.len())) as u64
}

fn root_changes(before: &[u8], after: &[u8], limits: Limits) -> Vec<RootChange> {
    entry_changes(
        find_sets(before, before.len(), limits)
            .into_iter()
            .map(EntrySet::from)
            .collect(),
        find_sets(after, after.len(), limits)
            .into_iter()
            .map(EntrySet::from)
            .collect(),
    )
}

fn entry_changes(before: Vec<EntrySet>, after: Vec<EntrySet>) -> Vec<RootChange> {
    let sets = |entries: Vec<EntrySet>| -> Vec<(usize, EntrySet)> {
        entries
            .into_iter()
            .filter(|set| set.checksum_ok)
            .map(|set| (set.offset, set))
            .collect()
    };
    let old = sets(before);
    let new = sets(after);
    let mut offsets: Vec<usize> = old.iter().chain(&new).map(|(offset, _)| *offset).collect();
    offsets.sort_unstable();
    offsets.dedup();
    let find = |list: &[(usize, EntrySet)], offset: usize| {
        list.iter()
            .find(|(at, _)| *at == offset)
            .map(|(_, set)| set.clone())
    };
    offsets
        .into_iter()
        .filter_map(|offset| {
            let was = find(&old, offset);
            let now = find(&new, offset);
            let before = was.as_ref().map(EntryState::from);
            let after = now.as_ref().map(EntryState::from);
            if before == after
                && was.as_ref().map(|set| &set.name) == now.as_ref().map(|set| &set.name)
            {
                return None;
            }
            let name = now.or(was).map(|set| set.name).unwrap_or_default();
            Some(RootChange {
                name,
                before,
                after,
            })
        })
        .collect()
}

fn bitmap_changes(
    before: &[u8],
    after: &[u8],
    last_cluster_exclusive: u32,
    readable: bool,
) -> (Vec<u32>, u64) {
    // With either bitmap unreadable nothing can be said of which clusters were written.
    if !readable {
        return (Vec::new(), 0);
    }
    let mut written = Vec::new();
    let mut freed = 0;
    for cluster in FIRST_CLUSTER..last_cluster_exclusive {
        match (bit(before, cluster), bit(after, cluster)) {
            (false, true) => written.push(cluster),
            (true, false) => freed += 1,
            _ => {}
        }
    }
    (written, freed)
}

/// Compares the baseline copy with the structures on disk now.
pub fn compare(
    baseline: &StructureCopy,
    current: &StructureCopy,
    limits: Limits,
    last_cluster_exclusive: u32,
) -> StructureChanges {
    let (written_clusters, freed_clusters) = bitmap_changes(
        &baseline.bitmap,
        &current.bitmap,
        last_cluster_exclusive,
        !baseline.is_unread("bitmap") && !current.is_unread("bitmap"),
    );
    let fat_entries = (0..)
        .map(|cluster| {
            (
                fat_entry(&baseline.fat, cluster),
                fat_entry(&current.fat, cluster),
            )
        })
        .take_while(|(before, after)| before.is_some() || after.is_some())
        .filter(|(before, after)| before != after)
        .count() as u64;
    StructureChanges {
        current_hash: current.hash(),
        boot_main_bytes: differing_bytes(&baseline.main, &current.main),
        boot_backup_bytes: differing_bytes(&baseline.backup, &current.backup),
        fat_entries,
        written_clusters,
        freed_clusters,
        root_entries: root_changes(&baseline.root, &current.root, limits),
        ..StructureChanges::default()
    }
}

pub fn compare_volume(
    baseline: &StructureCopy,
    current: &StructureCopy,
    limits: Limits,
    last: u32,
) -> Result<StructureChanges> {
    compare_with_baseline(baseline, current, limits, last, None)
}

/// Compares against the already verified snapshot that was used to open this volume.
pub(crate) fn compare_opened_baseline(
    baseline: &Volume,
    current: &StructureCopy,
) -> Result<StructureChanges> {
    if let Some(report) = snapshot_files::compare_copies(&baseline.structures, current)? {
        return Ok(report);
    }
    compare_with_baseline(
        &baseline.structures,
        current,
        baseline.limits(),
        baseline.geometry.last_cluster_exclusive(),
        Some(baseline),
    )
}

fn compare_with_baseline(
    baseline: &StructureCopy,
    current: &StructureCopy,
    limits: Limits,
    last: u32,
    opened: Option<&Volume>,
) -> Result<StructureChanges> {
    let inspection;
    let (kind, geometry, fat, bitmap) = if let Some(volume) = opened {
        (
            volume.kind,
            &volume.geometry,
            volume.fat.as_slice(),
            volume.bitmap.as_slice(),
        )
    } else {
        inspection = salvage::inspect(baseline)?;
        (
            inspection.kind,
            &inspection.geometry,
            inspection.fat.as_slice(),
            inspection.bitmap.as_slice(),
        )
    };
    if kind.keeps_legacy_report_shape() {
        return Ok(compare(baseline, current, limits, last));
    }
    let after = salvage::inspect(current)?;
    // Inspection already produced bitmaps in the map's cluster numbering.
    let (written_clusters, freed_clusters) = bitmap_changes(
        bitmap,
        &after.bitmap,
        last,
        !baseline.is_unread("bitmap") && !current.is_unread("bitmap"),
    );
    Ok(StructureChanges {
        current_hash: current.hash(),
        boot_main_bytes: differing_bytes(&baseline.main, &current.main),
        boot_backup_bytes: differing_bytes(&baseline.backup, &current.backup),
        fat_entries: salvage::changed_fat_entries(baseline, current)?,
        written_clusters,
        freed_clusters,
        root_entries: entry_changes(
            salvage::find_entries(kind, geometry, fat, &baseline.root, baseline.root.len()),
            salvage::find_entries(
                after.kind,
                &after.geometry,
                &after.fat,
                &current.root,
                current.root.len(),
            ),
        ),
        ..StructureChanges::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;
    use std::process::Command;

    fn peak_rss_kib() -> u64 {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: getrusage writes a rusage to this pointer on success.
        assert_eq!(
            unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
            0
        );
        let peak = u64::try_from(unsafe { usage.assume_init() }.ru_maxrss).unwrap();
        if cfg!(target_os = "macos") {
            peak / 1024
        } else {
            peak
        }
    }

    fn large_fat32_copy() -> StructureCopy {
        fat32_copy(128 * 1024 * 1024, 1)
    }

    fn fat32_copy(fat_bytes: usize, copies: u8) -> StructureCopy {
        const RESERVED_SECTORS: u32 = 32;
        let fat_sectors = fat_bytes as u32 / 512;
        let clusters = fat_bytes as u32 / 4 - 2;
        let total_sectors = RESERVED_SECTORS + fat_sectors * u32::from(copies) + clusters * 8;

        let mut main = vec![0; 512];
        main[3..11].copy_from_slice(b"MSWIN4.1");
        main[11..13].copy_from_slice(&512u16.to_le_bytes());
        main[13] = 8;
        main[14..16].copy_from_slice(&(RESERVED_SECTORS as u16).to_le_bytes());
        main[16] = copies;
        main[21] = 0xf8;
        main[32..36].copy_from_slice(&total_sectors.to_le_bytes());
        main[36..40].copy_from_slice(&fat_sectors.to_le_bytes());
        main[44..48].copy_from_slice(&2u32.to_le_bytes());
        main[510..512].copy_from_slice(&[0x55, 0xaa]);
        let mut fat = vec![0xa5; fat_bytes * usize::from(copies)];
        for table in fat.chunks_exact_mut(fat_bytes) {
            table[8..12].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
        }
        StructureCopy {
            main,
            backup: vec![0; (RESERVED_SECTORS as usize - 1) * 512],
            fat,
            bitmap: Vec::new(),
            root: vec![0x55; 4096],
            unread: Vec::new(),
        }
    }

    #[test]
    fn saving_large_structures_uses_bounded_extra_memory() {
        const CHILD_DIR: &str = "CAPTAINSALVAGE_SNAPSHOT_WRITER_TEST_DIR";
        const EXTRA_RSS_LIMIT_KIB: u64 = 32 * 1024;
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            let dir = Path::new(&dir);
            let copy = large_fat32_copy();
            let expected = copy.hash();
            let before = peak_rss_kib();
            copy.save(dir).expect("save the large FAT32 snapshot");
            let after = peak_rss_kib();
            let growth = after.saturating_sub(before);

            let mut hashes = Sha256::new();
            let mut buffer = [0; 16 * 1024];
            for (file, _) in REGIONS_V1 {
                let mut file = fs::File::open(dir.join(file)).unwrap();
                loop {
                    let read = file.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    hashes.update(&buffer[..read]);
                }
            }
            let saved: String = hashes
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            println!("writer_rss_kib before={before} after={after} growth={growth} sha256={saved}");
            assert_eq!(saved, expected);
            assert!(
                growth < EXTRA_RSS_LIMIT_KIB,
                "writer added {growth} KiB to peak RSS"
            );
            return;
        }

        // Isolate process peak RSS from other tests and their allocator state.
        let dir = folder("bounded-writer");
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "changes::tests::saving_large_structures_uses_bounded_extra_memory",
                "--nocapture",
            ])
            .env(CHILD_DIR, &dir)
            .output()
            .expect("run the isolated snapshot writer");
        fs::remove_dir_all(&dir).unwrap();
        print!("{}", String::from_utf8_lossy(&output.stdout));
        assert!(
            output.status.success(),
            "snapshot writer failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn verifying_large_structure_snapshots_uses_bounded_extra_memory() {
        const CHILD_DIR: &str = "CAPTAINSALVAGE_SNAPSHOT_READER_TEST_DIR";
        const CHILD_FORMAT: &str = "CAPTAINSALVAGE_SNAPSHOT_READER_TEST_FORMAT";
        const EXTRA_RSS_LIMIT_KIB: u64 = 32 * 1024;
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            let format = std::env::var(CHILD_FORMAT).unwrap();
            let workspace = crate::workspace::Workspace::at(dir).unwrap();
            let copy = large_fat32_copy();
            let initial = workspace.check_baseline(&copy).unwrap();
            assert!(initial.first_recording);
            let manifest = workspace.dir().join("baseline").join(MANIFEST_FILE);
            if format == "legacy" {
                fs::remove_file(&manifest).unwrap();
            }

            let before = peak_rss_kib();
            let verified = workspace
                .check_baseline(&copy)
                .expect("verify the saved snapshot");
            let after = peak_rss_kib();
            let growth = after.saturating_sub(before);
            println!(
                "reader_rss_kib format={format} before={before} after={after} growth={growth} sha256={}",
                verified.baseline_hash
            );
            assert!(verified.unchanged && !verified.first_recording);
            assert_eq!(verified.baseline_hash, initial.baseline_hash);
            assert_eq!(verified.current_hash, verified.baseline_hash);
            assert_eq!(manifest.exists(), format == "manifest");
            assert!(
                growth < EXTRA_RSS_LIMIT_KIB,
                "{format} verification added {growth} KiB to peak RSS"
            );
            return;
        }

        let mut failures = Vec::new();
        for format in ["legacy", "manifest"] {
            let dir = folder(format);
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "changes::tests::verifying_large_structure_snapshots_uses_bounded_extra_memory",
                    "--nocapture",
                ])
                .env(CHILD_DIR, &dir)
                .env(CHILD_FORMAT, format)
                .output()
                .expect("run the isolated snapshot verifier");
            fs::remove_dir_all(&dir).unwrap();
            print!("{}", String::from_utf8_lossy(&output.stdout));
            if !output.status.success() {
                failures.push(String::from_utf8_lossy(&output.stderr).into_owned());
            }
        }
        assert!(
            failures.is_empty(),
            "snapshot verification failed: {}",
            failures.join("\n")
        );
    }

    #[test]
    fn comparing_large_fat_snapshots_uses_bounded_extra_memory() {
        const CHILD_DIR: &str = "CAPTAINSALVAGE_SNAPSHOT_COMPARE_TEST_DIR";
        const FAT_BYTES: usize = 16 * 1024 * 1024;
        const EXTRA_RSS_LIMIT_KIB: u64 = 64 * 1024;
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            let dir = Path::new(&dir);
            let digest = {
                let mut copy = fat32_copy(FAT_BYTES, 2);
                copy.fat[12..16].fill(0);
                copy.root.fill(0);
                copy.save_hashed(dir).unwrap()
            };
            let (baseline, baseline_digest) = StructureCopy::load_with_hash(dir).unwrap();
            assert_eq!(baseline_digest, digest);
            let mut current = baseline.clone();
            current.main[100] = 1;
            current.fat[12..16].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
            // A change in the inactive table counts as a FAT change only.
            current.fat[FAT_BYTES + 16..FAT_BYTES + 20].fill(0);
            current.root[..11].copy_from_slice(b"FOUND   TXT");
            current.root[11] = 0x20;
            current.root[26] = 3;
            current.root[28] = 1;
            let limits = Limits {
                cluster_count: FAT_BYTES as u32 / 4 - 2,
                cluster_size: 4096,
            };

            let before = peak_rss_kib();
            let changes = compare_volume(&baseline, &current, limits, limits.cluster_count + 2)
                .expect("compare the two FAT32 snapshots");
            let after = peak_rss_kib();
            let growth = after.saturating_sub(before);
            println!("compare_rss_kib before={before} after={after} growth={growth}");
            assert_eq!(changes.current_hash, current.hash());
            assert_eq!((changes.boot_main_bytes, changes.boot_backup_bytes), (1, 0));
            assert_eq!(changes.fat_entries, 2);
            assert_eq!(changes.written_clusters, [3]);
            assert_eq!(changes.freed_clusters, 0);
            assert_eq!(changes.root_entries.len(), 1);
            assert!(changes.root_entries[0]
                .name
                .eq_ignore_ascii_case("FOUND.TXT"));
            assert!(
                growth < EXTRA_RSS_LIMIT_KIB,
                "comparison added {growth} KiB to peak RSS"
            );
            return;
        }

        let dir = folder("bounded-compare");
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "changes::tests::comparing_large_fat_snapshots_uses_bounded_extra_memory",
                "--nocapture",
            ])
            .env(CHILD_DIR, &dir)
            .output()
            .expect("run the isolated snapshot comparison");
        fs::remove_dir_all(&dir).unwrap();
        print!("{}", String::from_utf8_lossy(&output.stdout));
        assert!(
            output.status.success(),
            "snapshot comparison failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn opening_the_fat_overlay_uses_bounded_extra_memory() {
        use crate::filesystem::fat_generic::FatBackend;
        use crate::source::FileSource;
        use crate::volume::Volume;
        use std::sync::Arc;

        const CHILD_DIR: &str = "CAPTAINSALVAGE_SNAPSHOT_OVERLAY_TEST_DIR";
        const FAT_BYTES: usize = 16 * 1024 * 1024;
        const EXTRA_RSS_LIMIT_KIB: u64 = 40 * 1024;
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            let mut copy = fat32_copy(FAT_BYTES, 2);
            copy.fat.fill(0);
            for table in copy.fat.chunks_exact_mut(FAT_BYTES) {
                for (cluster, value) in [
                    (0, 0x0fff_fff8u32),
                    (1, 0x0fff_ffff),
                    (2, 0x0fff_ffff),
                    (3, 7),
                    (7, 0x0fff_ffff),
                ] {
                    table[cluster * 4..cluster * 4 + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
            copy.root.fill(0);
            copy.root[..11].copy_from_slice(b"SPLIT   BIN");
            copy.root[11] = 0x20;
            copy.root[26] = 3;
            copy.root[28..32].copy_from_slice(&8192u32.to_le_bytes());
            let boot = fs_fat32::BootSector::parse(&copy.main).unwrap();
            let path = Path::new(&dir).join("volume.img");
            let image = fs::File::create(&path).unwrap();
            image.set_len(u64::from(boot.total_sectors) * 512).unwrap();
            image
                .write_all_at(&copy.root, u64::from(boot.first_data_sector) * 512)
                .unwrap();
            drop(image);
            let source = Arc::new(FileSource::open(&path).unwrap());

            let before = peak_rss_kib();
            let volume = Volume::from_structures_with(source, copy, FatBackend::Generic)
                .expect("open with the snapshot's boot and FAT");
            let after = peak_rss_kib();
            let growth = after.saturating_sub(before);
            println!("overlay_rss_kib before={before} after={after} growth={growth}");
            assert_eq!(volume.fat_adapter(), FatBackend::Generic);
            // The generic driver reads the directory itself. An empty slice prevents the
            // legacy fallback from supplying the entry if the generic walk cannot read it.
            let entries = volume.sets_in_cluster(2, &[], 0);
            let entry = entries
                .iter()
                .find(|entry| entry.name.eq_ignore_ascii_case("SPLIT.BIN"))
                .expect("the generic driver found the fragmented file");
            let walk = entry
                .walk
                .as_ref()
                .expect("the driver followed the saved FAT");
            assert!(!walk.guessed);
            assert_eq!(walk.extents, [(3, 1), (7, 1)]);
            assert!(
                growth < EXTRA_RSS_LIMIT_KIB,
                "the FAT overlay added {growth} KiB to peak RSS"
            );
            return;
        }

        let dir = folder("bounded-overlay");
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "changes::tests::opening_the_fat_overlay_uses_bounded_extra_memory",
                "--nocapture",
            ])
            .env(CHILD_DIR, &dir)
            .output()
            .expect("run the isolated overlay open");
        fs::remove_dir_all(&dir).unwrap();
        print!("{}", String::from_utf8_lossy(&output.stdout));
        assert!(
            output.status.success(),
            "snapshot overlay failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn changed_fat_reload_reuses_the_open_baseline_allocation() {
        use crate::session::Session;
        use crate::source::FileSource;
        use crate::workspace::Workspace;
        use std::sync::Arc;

        const CHILD_DIR: &str = "CAPTAINSALVAGE_CHANGED_FAT_RELOAD_TEST_DIR";
        const FAT_BYTES: usize = 16 * 1024 * 1024;
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            let dir = Path::new(&dir);
            let workspace = Workspace::at(dir.join("workspace")).unwrap();
            let path = dir.join("volume.img");
            let (baseline_hash, current_hash) = {
                let mut copy = fat32_copy(FAT_BYTES, 2);
                copy.fat.fill(0);
                for table in copy.fat.chunks_exact_mut(FAT_BYTES) {
                    table[..4].copy_from_slice(&0x0fff_fff8u32.to_le_bytes());
                    table[4..12].copy_from_slice(&[0xff, 0xff, 0xff, 0x0f].repeat(2));
                }
                copy.root.fill(0);
                let baseline = workspace.check_baseline(&copy).unwrap();
                assert!(baseline.first_recording);
                copy.fat[12..16].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
                copy.root[..11].copy_from_slice(b"NEW     TXT");
                copy.root[11] = 0x20;
                copy.root[26] = 3;
                copy.root[28] = 1;

                let boot = fs_fat32::BootSector::parse(&copy.main).unwrap();
                let image = fs::File::create(&path).unwrap();
                image.set_len(u64::from(boot.total_sectors) * 512).unwrap();
                image.write_all_at(&copy.main, 0).unwrap();
                image.write_all_at(&copy.backup, 512).unwrap();
                image
                    .write_all_at(&copy.fat, u64::from(boot.reserved_sectors) * 512)
                    .unwrap();
                image
                    .write_all_at(&copy.root, u64::from(boot.first_data_sector) * 512)
                    .unwrap();
                (baseline.baseline_hash, copy.hash())
            };
            let source = Arc::new(FileSource::open(&path).unwrap());
            let decodes_before = salvage::fat_decode_calls();
            let before = peak_rss_kib();
            let session = Session::with_source(&path, source, workspace)
                .expect("reload the image through its saved baseline");
            let after = peak_rss_kib();
            let decodes = salvage::fat_decode_calls() - decodes_before;
            let growth = after.saturating_sub(before);
            println!("reload_rss_kib before={before} after={after} growth={growth}");
            assert_eq!(session.volume.structure_hash, baseline_hash);
            let changes = session.structure_changes().unwrap().expect("changed FAT");
            assert_eq!(changes.current_hash, current_hash);
            assert_eq!(changes.fat_entries, 1);
            assert_eq!(changes.written_clusters, [3]);
            assert_eq!(changes.root_entries.len(), 1);
            assert!(changes.root_entries[0].name.eq_ignore_ascii_case("NEW.TXT"));
            // The current capture, the two volume opens and the current comparison
            // each decode the FAT. The comparison can reuse the saved volume's decode.
            assert!(
                decodes <= 4,
                "changed FAT reload decoded the table {decodes} times"
            );
            return;
        }

        let dir = folder("bounded-fresh-reload");
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "changes::tests::changed_fat_reload_reuses_the_open_baseline_allocation",
                "--nocapture",
            ])
            .env(CHILD_DIR, &dir)
            .output()
            .expect("run the isolated changed FAT reload");
        fs::remove_dir_all(&dir).unwrap();
        print!("{}", String::from_utf8_lossy(&output.stdout));
        assert!(
            output.status.success(),
            "changed reload failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn decoding_fat_does_not_round_the_table_up_to_a_power_of_two() {
        let copy = fat32_copy(16 * 1024 * 1024 + 512, 1);
        let inspected = salvage::inspect(&copy).expect("inspect a valid FAT32 table");
        let entries = inspected.geometry.cluster_count as usize + 2;
        assert_eq!(inspected.fat.len(), entries);
        assert!(inspected.fat.capacity() <= entries + 1);
    }

    fn copy() -> StructureCopy {
        StructureCopy {
            main: vec![1; 512],
            backup: vec![2; 512],
            fat: vec![3; 1024],
            bitmap: vec![4; 64],
            root: vec![5; 96],
            unread: Vec::new(),
        }
    }

    fn folder(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "captainsalvage-manifest-{}-{label}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A copy as the code before manifests kept it: five files, in the order the hash covers.
    fn write_version_one(dir: &Path, copy: &StructureCopy) {
        for (file, part) in [
            "boot_main.bin",
            "boot_backup.bin",
            "fat.bin",
            "bitmap.bin",
            "root.bin",
        ]
        .iter()
        .zip(copy.parts())
        {
            fs::write(dir.join(file), part).unwrap();
        }
    }

    #[test]
    fn a_saved_copy_has_a_manifest_naming_every_region() {
        let dir = folder("saved");
        let copy = copy();
        assert_eq!(copy.save_hashed(&dir).unwrap(), copy.hash());
        let manifest: StructureManifest =
            serde_json::from_str(&fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest, copy.manifest());
        assert_eq!(manifest.version, 2);
        let names: Vec<&str> = manifest.regions.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["boot_main", "boot_backup", "fat", "bitmap", "root"]);
        assert_eq!(manifest.regions[2].length, 1024);
        assert_eq!(manifest.regions[2].sha256, hex(&copy.fat));
        assert_eq!(StructureCopy::load(&dir), Some(copy));
    }

    #[test]
    fn a_region_that_could_not_be_read_is_named_in_the_manifest_and_comes_back() {
        let dir = folder("unread");
        let mut copy = copy();
        copy.bitmap = Vec::new();
        copy.unread = vec![Unread {
            region: "bitmap".into(),
            why: "$Bitmap has no data stream".into(),
        }];
        copy.save(&dir).unwrap();
        let text = fs::read_to_string(dir.join("manifest.json")).unwrap();
        assert!(text.contains("\"unread\""), "{text}");
        let loaded = StructureCopy::load(&dir).expect("a copy with an empty region loads");
        assert_eq!(loaded, copy);
        assert!(loaded.is_unread("bitmap") && !loaded.is_unread("fat"));
        // A copy with every region read has no such field, so it is written as it always was.
        let whole = folder("read");
        self::copy().save(&whole).unwrap();
        assert!(!fs::read_to_string(whole.join("manifest.json"))
            .unwrap()
            .contains("unread"));
    }

    #[test]
    fn nothing_is_said_written_when_either_bitmap_was_not_read() {
        let limits = Limits {
            cluster_count: 8,
            cluster_size: 4096,
        };
        let mut baseline = copy();
        baseline.bitmap = vec![0b0000_1111];
        let mut current = copy();
        current.bitmap = vec![0b1111_1111];
        assert_eq!(
            compare(&baseline, &current, limits, 10)
                .written_clusters
                .len(),
            4
        );
        baseline.bitmap = Vec::new();
        baseline.unread = vec![Unread {
            region: "bitmap".into(),
            why: "unreadable".into(),
        }];
        let changes = compare(&baseline, &current, limits, 10);
        assert!(changes.written_clusters.is_empty() && changes.freed_clusters == 0);
        let changes = compare(&current, &baseline, limits, 10);
        assert!(changes.written_clusters.is_empty() && changes.freed_clusters == 0);
    }

    #[test]
    fn a_copy_made_before_manifests_is_version_one_and_is_not_rewritten() {
        let dir = folder("version-one");
        let copy = copy();
        write_version_one(&dir, &copy);
        let before: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(StructureCopy::load(&dir), Some(copy.clone()));
        // Reading it adds nothing and changes nothing.
        let mut after: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let mut before = before;
        before.sort();
        after.sort();
        assert_eq!(before, after);
        assert!(!dir.join("manifest.json").exists());
        assert!(StructureCopy::verifies_hash(&dir, &copy.hash()));
        // The hash is the one recorded for the same bytes before manifests existed.
        let mut hasher = Sha256::new();
        for part in copy.parts() {
            hasher.update(part);
        }
        assert_eq!(
            copy.hash(),
            hasher
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
    }

    #[test]
    fn a_copy_that_does_not_match_its_manifest_is_not_read() {
        let dir = folder("tampered");
        copy().save(&dir).unwrap();
        fs::write(dir.join("fat.bin"), vec![9; 1024]).unwrap();
        assert_eq!(StructureCopy::load(&dir), None);
        copy().save(&dir).unwrap();
        fs::remove_file(dir.join("root.bin")).unwrap();
        assert_eq!(StructureCopy::load(&dir), None);
        copy().save(&dir).unwrap();
        let mut manifest = copy().manifest();
        manifest.version = 3;
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
        assert_eq!(
            StructureCopy::load(&dir),
            None,
            "a manifest from a newer version is not guessed at"
        );
    }

    #[test]
    fn checking_an_unchanged_volume_repairs_a_tampered_snapshot_of_either_format() {
        for legacy in [true, false] {
            let dir = folder(if legacy {
                "repair-legacy"
            } else {
                "repair-manifest"
            });
            let workspace = crate::workspace::Workspace::at(&dir).unwrap();
            let copy = copy();
            workspace.check_baseline(&copy).unwrap();
            let baseline = dir.join("baseline");
            if legacy {
                fs::remove_file(baseline.join(MANIFEST_FILE)).unwrap();
            }

            fs::write(baseline.join("fat.bin"), vec![9; copy.fat.len()]).unwrap();
            assert!(workspace.baseline_copy().is_none());
            let repaired = workspace.check_baseline(&copy).unwrap();
            assert!(repaired.unchanged && !repaired.first_recording);
            assert_eq!(repaired.baseline_hash, copy.hash());
            assert_eq!(workspace.baseline_copy(), Some(copy));
            fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[cfg(test)]
#[path = "snapshot_file_tests.rs"]
mod snapshot_file_tests;
