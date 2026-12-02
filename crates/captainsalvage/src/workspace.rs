//! Where analysis results live. Always on the Mac, never on the examined volume.

use crate::changes::{SnapshotFiles, StructureChanges, StructureCopy};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Where the app keeps everything it knows, under the user's Application Support folder.
const APP_FOLDER: &str = "Captain Salvage";
/// The working name's folder, from before the app had its real name.
const OLD_APP_FOLDER: &str = "exfat-lens";

/// The app's own folder: settings, and one workspace per volume with its map and Disk Rebuilds.
///
/// The first time, a folder kept under the working name is moved here whole. A move within one
/// disk changes no file, so a map and weeks of Disk Rebuild work arrive exactly as they were. The old
/// name is left as a link, so a copy of the app from before still finds the same files.
pub fn app_support() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    app_folder_in(&Path::new(&home).join("Library/Application Support"))
}

/// The app's folder inside one Application Support folder, moving the old one there first.
pub fn app_folder_in(support: &Path) -> Result<PathBuf> {
    let folder = support.join(APP_FOLDER);
    let old = support.join(OLD_APP_FOLDER);
    let old_is_folder = fs::symlink_metadata(&old).is_ok_and(|found| found.is_dir());
    if old_is_folder && !folder.exists() && fs::rename(&old, &folder).is_ok() {
        let _ = std::os::unix::fs::symlink(APP_FOLDER, &old);
    }
    fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    Ok(folder)
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The files of one scan, and the per-block caches it shares with other scans of its source.
///
/// A workspace made with [`Workspace::at`] keeps everything in one folder, as every workspace did
/// before scans had a catalog. One made with [`Workspace::split`] keeps what only this scan owns
/// (the map, the resolved maps, the baseline) in `dir`, and the caches that depend only on the
/// bytes of the source (entropy and text heads) in `shared`, where every scan of the source with
/// the same block grid finds them.
#[derive(Clone, Debug)]
pub struct Workspace {
    dir: PathBuf,
    shared: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Baseline {
    pub structure_hash: String,
    pub recorded_at_millis: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BaselineCheck {
    pub unchanged: bool,
    pub first_recording: bool,
    pub recorded_at_millis: u64,
    pub baseline_hash: String,
    pub current_hash: String,
}

impl Workspace {
    pub fn at(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        Ok(Self {
            shared: dir.clone(),
            dir,
        })
    }

    /// A scan's own folder, with the caches of its source kept in `shared`.
    pub fn split(dir: impl Into<PathBuf>, shared: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        let shared = shared.into();
        for folder in [&dir, &shared] {
            fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
        }
        Ok(Self { dir, shared })
    }

    /// The folder that holds one workspace per volume.
    pub fn root() -> Result<PathBuf> {
        app_support()
    }

    pub fn for_serial(serial: u32) -> Result<Self> {
        Self::at(Self::root()?.join(format!("vol-{serial:08x}")))
    }

    /// The workspace of a volume, named by the identity its filesystem gives it: a 32-bit serial
    /// for the FAT family and exFAT, the 64-bit serial for NTFS. The two never share a folder.
    pub fn for_volume(volume: &crate::volume::Volume) -> Result<Self> {
        Self::at(Self::root()?.join(volume.workspace_name()))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn database(&self) -> PathBuf {
        self.dir.join("map.sqlite")
    }

    /// What each block looks like, with directories marked. The mark depends on the filesystem
    /// the scan reads the block as, so this belongs to the scan, not to the source.
    pub fn classes(&self) -> PathBuf {
        self.dir.join("class.bin")
    }

    /// Entropy per block. It depends only on the bytes, so every scan of the source shares it.
    pub fn entropy(&self) -> PathBuf {
        self.shared.join("entropy.bin")
    }

    /// The start of each block's text, likewise shared.
    pub fn text_heads(&self) -> PathBuf {
        self.shared.join("texthead.bin")
    }

    /// The folder the shared caches are in.
    pub fn shared_dir(&self) -> &Path {
        &self.shared
    }

    pub fn confidence(&self) -> PathBuf {
        self.dir.join("confidence.bin")
    }

    pub fn ownership(&self) -> PathBuf {
        self.dir.join("ownership.bin")
    }

    pub fn lock(&self) -> PathBuf {
        self.dir.join("scan.lock")
    }

    fn baseline(&self) -> PathBuf {
        self.dir.join("baseline.json")
    }

    /// The copy of the structures the baseline hash was taken from.
    fn baseline_copy_dir(&self) -> PathBuf {
        self.dir.join("baseline")
    }

    fn changes(&self) -> PathBuf {
        self.dir.join("changes.json")
    }

    /// The baseline's copy of the structures, when it is there and still hashes to the
    /// baseline. A baseline recorded before copies were kept has none, unless one is put in
    /// `baseline/` by hand; the hash check is what makes that safe.
    pub fn baseline_copy(&self) -> Option<StructureCopy> {
        let text = fs::read_to_string(self.baseline()).ok()?;
        let baseline: Baseline = serde_json::from_str(&text).ok()?;
        let (copy, hash) = StructureCopy::load_with_hash(&self.baseline_copy_dir())?;
        (hash == baseline.structure_hash).then_some(copy)
    }

    pub(crate) fn baseline_files(&self, expected: &str) -> Option<SnapshotFiles> {
        let baseline = SnapshotFiles::open(&self.baseline_copy_dir()).ok()?;
        (baseline.hash() == expected).then_some(baseline)
    }

    pub fn read_changes(&self) -> Option<StructureChanges> {
        serde_json::from_str(&fs::read_to_string(self.changes()).ok()?).ok()
    }

    pub fn write_changes(&self, changes: &StructureChanges) -> Result<()> {
        fs::write(self.changes(), serde_json::to_string_pretty(changes)?)?;
        Ok(())
    }

    /// Compares the volume's structures with the hash first recorded here. A
    /// change means something wrote to the boot regions, FAT, bitmap or root.
    /// The first time, a copy of the structures is kept beside the hash.
    pub fn check_baseline(&self, current: &StructureCopy) -> Result<BaselineCheck> {
        if let Ok(text) = fs::read_to_string(self.baseline()) {
            let baseline: Baseline =
                serde_json::from_str(&text).context("parsing baseline.json")?;
            let current_hash = current.hash();
            let unchanged = baseline.structure_hash == current_hash;
            // A baseline from before copies were kept gets one now, while the disk still matches.
            if unchanged
                && !StructureCopy::verifies_hash(
                    &self.baseline_copy_dir(),
                    &baseline.structure_hash,
                )
            {
                current.save(&self.baseline_copy_dir())?;
            }
            return Ok(BaselineCheck {
                unchanged,
                first_recording: false,
                recorded_at_millis: baseline.recorded_at_millis,
                baseline_hash: baseline.structure_hash,
                current_hash,
            });
        }
        let recorded_at_millis = now_millis();
        let baseline = Baseline {
            structure_hash: current.save_hashed(&self.baseline_copy_dir())?,
            recorded_at_millis,
        };
        fs::write(self.baseline(), serde_json::to_string_pretty(&baseline)?)?;
        Ok(BaselineCheck {
            unchanged: true,
            first_recording: true,
            recorded_at_millis: baseline.recorded_at_millis,
            current_hash: baseline.structure_hash.clone(),
            baseline_hash: baseline.structure_hash,
        })
    }

    /// Reads a per-cluster map, or an all-zero one if the scan has not started.
    pub fn read_cluster_map(&self, path: &Path, cluster_count: u32) -> Vec<u8> {
        let mut data = fs::read(path).unwrap_or_default();
        data.resize(cluster_count as usize, 0);
        data
    }
}
