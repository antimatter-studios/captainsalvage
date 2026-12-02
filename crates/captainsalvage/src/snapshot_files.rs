use super::{
    hex_digest, StructureManifest, Unread, MANIFEST_FILE, MANIFEST_VERSION, REGIONS_V1,
    SNAPSHOT_IO_BYTES,
};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "snapshot_capture.rs"]
mod snapshot_capture;

#[path = "snapshot_compare.rs"]
mod snapshot_compare;
pub(crate) use snapshot_compare::compare_copies;
pub use snapshot_compare::{SnapshotChange, SnapshotComparison};

const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// A verified legacy or manifest snapshot. Its immutable region handles stay
/// open while callers read ranges, so the snapshot's files cannot be exchanged
/// out from under an operation.
pub struct SnapshotFiles {
    files: [RegionFile; REGIONS_V1.len()],
    manifest: Option<(StructureManifest, Vec<u8>)>,
    hash: String,
}

struct RegionFile {
    file: File,
    original: Metadata,
}

impl RegionFile {
    fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let original = file.metadata()?;
        if !original.is_file() {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "snapshot path is not a regular file",
            ));
        }
        Ok(Self { file, original })
    }

    fn unchanged(&self) -> Result<()> {
        let now = self.file.metadata()?;
        let original = &self.original;
        ensure!(
            now.len() == original.len()
                && now.mtime() == original.mtime()
                && now.mtime_nsec() == original.mtime_nsec()
                && now.ctime() == original.ctime()
                && now.ctime_nsec() == original.ctime_nsec(),
            "snapshot file changed after it was opened"
        );
        Ok(())
    }

    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        ensure!(
            offset
                .checked_add(buffer.len() as u64)
                .is_some_and(|end| end <= self.original.len()),
            "snapshot read exceeds the region length"
        );
        self.file.read_exact_at(buffer, offset)?;
        Ok(())
    }
}

fn open_regions(dir: &Path) -> Result<[RegionFile; REGIONS_V1.len()]> {
    let files = REGIONS_V1
        .iter()
        .map(|(name, _)| {
            RegionFile::open(&dir.join(name))
                .with_context(|| format!("opening snapshot region {name}"))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(files
        .try_into()
        .unwrap_or_else(|_| unreachable!("one handle per region")))
}

fn read_manifest(dir: &Path) -> Result<Option<(StructureManifest, Vec<u8>)>> {
    let source = match RegionFile::open(&dir.join(MANIFEST_FILE)) {
        Ok(source) => source,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("opening snapshot manifest"),
    };
    ensure!(
        source.original.len() <= MAX_MANIFEST_BYTES,
        "snapshot manifest exceeds 64 KiB"
    );
    let mut bytes = Vec::new();
    (&source.file)
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    source.unchanged()?;
    ensure!(
        bytes.len() as u64 <= MAX_MANIFEST_BYTES,
        "snapshot manifest exceeds 64 KiB"
    );
    let manifest: StructureManifest =
        serde_json::from_slice(&bytes).context("reading snapshot manifest")?;
    ensure!(
        manifest.version <= MANIFEST_VERSION
            && manifest
                .regions
                .iter()
                .map(|region| region.file.as_str())
                .eq(REGIONS_V1.iter().map(|(file, _)| *file)),
        "unsupported snapshot manifest or region list"
    );
    let mut unread = [false; REGIONS_V1.len()];
    for entry in &manifest.unread {
        let index = REGIONS_V1
            .iter()
            .position(|(file, _)| file.strip_suffix(".bin") == Some(entry.region.as_str()))
            .context("unknown unread snapshot region")?;
        ensure!(
            !unread[index] && manifest.regions[index].length == 0,
            "invalid unread snapshot region {}",
            entry.region
        );
        unread[index] = true;
    }
    Ok(Some((manifest, bytes)))
}

impl SnapshotFiles {
    /// Opens and hashes the snapshot using one buffer, regardless of region size.
    pub fn open(dir: &Path) -> Result<Self> {
        let manifest = read_manifest(dir)?;
        let files = open_regions(dir)?;
        let mut snapshot = Self {
            files,
            manifest,
            hash: String::new(),
        };
        snapshot.hash = snapshot.scan(|_, _, _| Ok(()))?;
        Ok(snapshot)
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn unread(&self) -> &[Unread] {
        self.manifest
            .as_ref()
            .map_or(&[], |(manifest, _)| manifest.unread.as_slice())
    }

    fn scan(&self, mut consume: impl FnMut(usize, u64, &[u8]) -> Result<()>) -> Result<String> {
        let mut snapshot = Sha256::new();
        let mut buffer = vec![0; SNAPSHOT_IO_BYTES];
        for (index, ((name, _), source)) in REGIONS_V1.iter().zip(&self.files).enumerate() {
            let expected = self
                .manifest
                .as_ref()
                .map(|(manifest, _)| &manifest.regions[index]);
            let length = source.original.len();
            ensure!(
                expected.is_none_or(|record| record.length == length),
                "wrong snapshot region length for {name}"
            );
            let mut digest = expected.map(|_| Sha256::new());
            let mut offset = 0;
            while offset < length {
                let count = (length - offset).min(buffer.len() as u64) as usize;
                let chunk = &mut buffer[..count];
                source
                    .read_exact_at(offset, chunk)
                    .with_context(|| format!("reading snapshot region {name} at {offset}"))?;
                snapshot.update(&*chunk);
                if let Some(digest) = &mut digest {
                    digest.update(&*chunk);
                }
                consume(index, offset, chunk)?;
                offset += count as u64;
            }
            if let Some((expected, digest)) = expected.zip(digest) {
                ensure!(
                    hex_digest(&digest.finalize()) == expected.sha256,
                    "wrong snapshot digest for {name}"
                );
            }
            source
                .unchanged()
                .with_context(|| format!("checking snapshot region {name}"))?;
        }
        Ok(hex_digest(&snapshot.finalize()))
    }

    /// Exports the original region order and manifest format to a new directory.
    /// The destination is published only after the copied bytes verify.
    pub fn export(&self, destination: &Path) -> Result<()> {
        let parent = export_parent(destination)?;
        let mut stage = Stage::create(parent)?;
        let files = REGIONS_V1
            .iter()
            .map(|(name, _)| {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(stage.path.join(name))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let hash = self.scan(|index, offset, bytes| {
            if bytes.iter().any(|&byte| byte != 0) {
                files[index].write_all_at(bytes, offset)?;
            }
            Ok(())
        })?;
        ensure!(hash == self.hash, "snapshot digest changed during export");
        for (target, source) in files.iter().zip(&self.files) {
            target.set_len(source.original.len())?;
            target.sync_all()?;
        }
        if let Some((_, manifest)) = &self.manifest {
            let mut target = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(stage.path.join(MANIFEST_FILE))?;
            target.write_all(manifest)?;
            target.sync_all()?;
        }
        File::open(&stage.path)?.sync_all()?;
        publish_new_path(&stage.path, destination).context("publishing snapshot export")?;
        stage.owns_path = false;
        File::open(parent)?.sync_all()?;
        Ok(())
    }
}

impl SnapshotFiles {
    /// Compare and export the ordered snapshot change records and summary as JSON
    /// lines. Publish only after both source snapshots have been checked.
    pub fn export_comparison(&self, current: &Self, destination: &Path) -> Result<()> {
        let parent = export_parent(destination)?;
        let stage = Stage::create(parent)?;
        let report = stage.path.join("comparison.jsonl");
        let mut writer = std::io::BufWriter::new(File::create(&report)?);
        let summary = self.compare(current, |change| {
            serde_json::to_writer(&mut writer, &change)?;
            writer.write_all(b"\n")?;
            Ok(())
        })?;
        #[derive(serde::Serialize)]
        struct Summary {
            kind: &'static str,
            #[serde(flatten)]
            summary: SnapshotComparison,
        }
        serde_json::to_writer(
            &mut writer,
            &Summary {
                kind: "summary",
                summary,
            },
        )?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        publish_new_path(&report, destination).context("publishing snapshot comparison")?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }
}

fn export_parent(destination: &Path) -> Result<&Path> {
    ensure!(
        destination.file_name().is_some(),
        "snapshot destination needs a name"
    );
    Ok(destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new(".")))
}

struct Stage {
    path: PathBuf,
    owns_path: bool,
}

impl Stage {
    fn create(parent: &Path) -> io::Result<Self> {
        loop {
            let path = parent.join(format!(
                ".snapshot-export-{}-{}",
                std::process::id(),
                NEXT_STAGE.fetch_add(1, Ordering::Relaxed),
            ));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        owns_path: true,
                    })
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if self.owns_path {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn publish_new_path(stage: &Path, destination: &Path) -> io::Result<()> {
    let stage = CString::new(stage.as_os_str().as_bytes())?;
    let destination = CString::new(destination.as_os_str().as_bytes())?;
    // SAFETY: both paths are live, NUL-terminated strings. Neither platform
    // replaces an existing destination when its exclusive-rename flag is set.
    let result = unsafe {
        #[cfg(target_os = "linux")]
        {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                stage.as_ptr(),
                libc::AT_FDCWD,
                destination.as_ptr(),
                libc::RENAME_NOREPLACE,
            ) as libc::c_int
        }
        #[cfg(target_os = "macos")]
        {
            libc::renamex_np(stage.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL)
        }
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
