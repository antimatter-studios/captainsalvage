use super::*;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const CHILD: &str = "CAPTAINSALVAGE_FILE_SNAPSHOT_TEST";
const SCALE: &str = "CAPTAINSALVAGE_FILE_SNAPSHOT_BYTES";
const FORMAT: &str = "CAPTAINSALVAGE_FILE_SNAPSHOT_FORMAT";
const EXPORT: &str =
    "changes::snapshot_file_tests::exporting_sparse_snapshot_preserves_bytes_with_bounded_memory";

const COMPARE: &str =
    "changes::snapshot_file_tests::comparing_sparse_fat_snapshots_uses_bounded_memory";
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "captainsalvage-file-snapshot-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn peak_rss_kib() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage initialises the record on success.
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
        0
    );
    let rss = u64::try_from(unsafe { usage.assume_init() }.ru_maxrss).unwrap();
    if cfg!(target_os = "macos") {
        rss / 1024
    } else {
        rss
    }
}

/// A valid sparse FAT32 volume and its legacy snapshot. The final FAT entry is
/// written explicitly so the fixture exercises reads beyond its first page.
fn sparse_fixture(root: &Path, volume_bytes: u64) -> Result<()> {
    let reserved_sectors = 32u32;
    let total_sectors = u32::try_from(volume_bytes / 512)?;
    let fat_sectors = (total_sectors / 8 + 2).div_ceil(128);
    let mut main = [0; 512];
    main[0..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
    main[3..11].copy_from_slice(b"MSWIN4.1");
    main[11..13].copy_from_slice(&512u16.to_le_bytes());
    main[13] = 8;
    main[14..16].copy_from_slice(&(reserved_sectors as u16).to_le_bytes());
    main[16] = 2;
    main[21] = 0xf8;
    main[32..36].copy_from_slice(&total_sectors.to_le_bytes());
    main[36..40].copy_from_slice(&fat_sectors.to_le_bytes());
    main[44..48].copy_from_slice(&2u32.to_le_bytes());
    main[510..512].copy_from_slice(&[0x55, 0xaa]);
    let boot = fs_fat32::BootSector::parse(&main)?;
    let snapshot = root.join("baseline");
    fs::create_dir(&snapshot)?;
    let image = fs::File::create(root.join("volume.img"))?;
    image.set_len(volume_bytes)?;
    image.write_all_at(&main, 0)?;

    fs::write(snapshot.join("boot_main.bin"), main)?;
    fs::File::create(snapshot.join("boot_backup.bin"))?
        .set_len(u64::from(reserved_sectors - 1) * 512)?;
    let fat = fs::File::create(snapshot.join("fat.bin"))?;
    let fat_offset = u64::from(reserved_sectors) * 512;
    let fat_bytes = u64::from(fat_sectors) * 512;
    fat.set_len(2 * fat_bytes)?;
    let root_clusters: u32 = if volume_bytes >= 1_000_000_000_000 {
        16_385
    } else {
        33
    };
    let mut seed = Vec::new();
    for word in [0x0fff_fff8u32, 0x0fff_ffff]
        .into_iter()
        .chain(3..root_clusters + 2)
        .chain([0x0fff_ffff])
    {
        seed.extend_from_slice(&word.to_le_bytes());
    }
    let final_entry = u64::from(boot.cluster_count + 1) * 4;
    for table in [0, fat_bytes] {
        fat.write_all_at(&seed, table)?;
        image.write_all_at(&seed, fat_offset + table)?;
        let end = 0x0fff_ffffu32.to_le_bytes();
        fat.write_all_at(&end, table + final_entry)?;
        image.write_all_at(&end, fat_offset + table + final_entry)?;
    }
    fs::File::create(snapshot.join("bitmap.bin"))?;
    fs::File::create(snapshot.join("root.bin"))?.set_len(u64::from(root_clusters) * 4096)?;
    assert!(image.metadata()?.blocks() * 512 < 2 * 1024 * 1024);
    if std::env::var(FORMAT).as_deref() == Ok("manifest") {
        write_manifest(&snapshot)?;
    }
    Ok(())
}

fn write_manifest(snapshot: &Path) -> Result<()> {
    let mut regions = Vec::new();
    let mut buffer = vec![0; SNAPSHOT_IO_BYTES];
    for (name, what) in REGIONS_V1 {
        let mut file = fs::File::open(snapshot.join(name))?;
        let mut hasher = Sha256::new();
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
        }
        let length = usize::try_from(file.metadata()?.len())?;
        regions.push(Region::new(
            name,
            what,
            None,
            length,
            hex_digest(&hasher.finalize()),
        ));
    }
    let manifest = StructureManifest {
        version: MANIFEST_VERSION,
        regions,
        unread: Vec::new(),
    };
    fs::write(
        snapshot.join(MANIFEST_FILE),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(())
}

#[test]
fn exporting_sparse_snapshot_preserves_bytes_with_bounded_memory() {
    if let Some(directory) = std::env::var_os(CHILD) {
        let root = Path::new(&directory);
        let source = root.join("baseline");
        let target = root.join("exported");
        let before = peak_rss_kib();
        let disk = crate::source::FileSource::open(root.join("volume.img")).unwrap();
        let captured = root.join("captured");
        let captured_hash =
            SnapshotFiles::capture_fat(&disk, &captured).expect("capture sparse FAT image");
        let copy = SnapshotFiles::open(&source).expect("open fixture snapshot");
        let hash = copy.hash();
        assert_eq!(captured_hash, hash);
        assert!(StructureCopy::verifies_hash(&captured, hash));
        copy.export(&target).expect("export the snapshot");
        assert!(fs::metadata(target.join("fat.bin")).unwrap().blocks() * 512 < 6 * 1024 * 1024);
        if source.join(MANIFEST_FILE).exists() {
            assert_eq!(
                fs::read(source.join(MANIFEST_FILE)).unwrap(),
                fs::read(target.join(MANIFEST_FILE)).unwrap()
            );
        }
        let after = peak_rss_kib();
        let growth = after.saturating_sub(before);
        println!("snapshot_rss_kib before={before} after={after} growth={growth}");
        assert!(
            growth < 24 * 1024,
            "snapshot open added {growth} KiB to RSS"
        );
        assert!(StructureCopy::verifies_hash(&target, hash));
        return;
    }
    let scratch = Scratch::new();
    let volume_bytes =
        std::env::var(SCALE).map_or(48 * 1024 * 1024 * 1024, |value| value.parse().unwrap());
    sparse_fixture(&scratch.0, volume_bytes).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", EXPORT, "--nocapture"])
        .env(CHILD, &scratch.0)
        .output()
        .unwrap();
    print!("{}", String::from_utf8_lossy(&child.stdout));
    assert!(
        child.status.success(),
        "snapshot export failed: {}",
        String::from_utf8_lossy(&child.stderr)
    );
}

#[test]
fn comparing_sparse_fat_snapshots_uses_bounded_memory() {
    const CHANGED: u32 = 262_144;
    const DENSE: u32 = 16_384;
    if let Some(directory) = std::env::var_os(CHILD) {
        let root = Path::new(&directory);
        let before = peak_rss_kib();
        let baseline = SnapshotFiles::open(&root.join("old/baseline")).unwrap();
        let current = SnapshotFiles::open(&root.join("new/baseline")).unwrap();
        let mut written = 0;
        let mut roots = Vec::new();
        let report = baseline
            .compare(&current, |change| {
                match change {
                    SnapshotChange::Written { cluster } => {
                        assert_eq!(cluster, CHANGED + written);
                        written += 1;
                    }
                    SnapshotChange::Root { change } => roots.push(change),
                }
                Ok(())
            })
            .unwrap();
        let output = root.join("changes.jsonl");
        baseline.export_comparison(&current, &output).unwrap();
        let after = peak_rss_kib();
        let growth = after.saturating_sub(before);
        println!("snapshot_comparison_rss_kib before={before} after={after} growth={growth}");
        assert!(
            growth < 24 * 1024,
            "snapshot comparison added {growth} KiB to RSS"
        );
        assert_eq!(report.fat_entries, u64::from(DENSE) + 1);
        assert_eq!(report.written_clusters, u64::from(DENSE));
        assert_eq!(written, DENSE);
        assert_eq!(report.freed_clusters, 0);
        assert_eq!(report.root_entries, 1);
        assert_eq!(roots.len(), 1);
        assert!(roots[0].name.eq_ignore_ascii_case("Long Name"));
        return;
    }
    let scratch = Scratch::new();
    let volume_bytes =
        std::env::var(SCALE).map_or(48 * 1024 * 1024 * 1024, |value| value.parse().unwrap());
    for name in ["old", "new"] {
        let root = scratch.0.join(name);
        fs::create_dir(&root).unwrap();
        sparse_fixture(&root, volume_bytes).unwrap();
    }
    let root = scratch.0.join("new");
    let snapshot = root.join("baseline");
    let main = fs::read(snapshot.join("boot_main.bin")).unwrap();
    let boot = fs_fat32::BootSector::parse(&main).unwrap();
    let image = fs::OpenOptions::new()
        .write(true)
        .open(root.join("volume.img"))
        .unwrap();
    let fat = fs::OpenOptions::new()
        .write(true)
        .open(snapshot.join("fat.bin"))
        .unwrap();
    let entry = fs::OpenOptions::new()
        .write(true)
        .open(snapshot.join("root.bin"))
        .unwrap();
    let end = 0x0fff_ffffu32.to_le_bytes();
    let offset = u64::from(CHANGED) * 4;
    let dense = end.repeat(DENSE as usize);
    fat.write_all_at(&dense, offset).unwrap();
    image
        .write_all_at(&dense, u64::from(boot.reserved_sectors) * 512 + offset)
        .unwrap();
    let inactive = u64::from(boot.sectors_per_fat) * 512 + offset + u64::from(DENSE) * 4;
    fat.write_all_at(&end, inactive).unwrap();
    image
        .write_all_at(&end, u64::from(boot.reserved_sectors) * 512 + inactive)
        .unwrap();

    let mut slot = [0; 32];
    slot[..11].copy_from_slice(b"FILE    BIN");
    slot[11] = 0x20;
    slot[20..22].copy_from_slice(&((CHANGED >> 16) as u16).to_le_bytes());
    slot[26..28].copy_from_slice(&(CHANGED as u16).to_le_bytes());
    slot[28..32].copy_from_slice(&1024u32.to_le_bytes());
    let mut long = [0xff; 32];
    long[0] = 0x41;
    long[11] = 0x0f;
    long[12] = 0;
    long[13] = slot[..11]
        .iter()
        .fold(0u8, |sum, byte| sum.rotate_right(1).wrapping_add(*byte));
    long[26..28].fill(0);
    for (offset, unit) in [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30]
        .into_iter()
        .zip("Long Name".encode_utf16().chain([0]))
    {
        long[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
    }
    let root_page = 64 * 1024;
    let root_on_disk = u64::from(boot.first_data_sector) * 512;
    entry.write_all_at(&long, root_page - 32).unwrap();
    entry.write_all_at(&slot, root_page).unwrap();
    image
        .write_all_at(&long, root_on_disk + root_page - 32)
        .unwrap();
    image.write_all_at(&slot, root_on_disk + root_page).unwrap();
    if std::env::var(FORMAT).as_deref() == Ok("manifest") {
        write_manifest(&snapshot).unwrap();
    }
    assert!(image.metadata().unwrap().blocks() * 512 < 2 * 1024 * 1024);
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", COMPARE, "--nocapture"])
        .env(CHILD, &scratch.0)
        .output()
        .unwrap();
    print!("{}", String::from_utf8_lossy(&child.stdout));
    assert!(
        child.status.success(),
        "snapshot comparison failed: {}",
        String::from_utf8_lossy(&child.stderr)
    );
}

#[test]
fn a_truncated_snapshot_does_not_replace_an_export() {
    let scratch = Scratch::new();
    let source = scratch.0.join("source");
    let copy = StructureCopy {
        main: vec![1; 512],
        backup: Vec::new(),
        fat: vec![3; 4096],
        bitmap: Vec::new(),
        root: Vec::new(),
        unread: Vec::new(),
    };
    copy.save(&source).unwrap();
    let opened = SnapshotFiles::open(&source).unwrap();
    let destination = scratch.0.join("export");
    opened.export(&destination).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(source.join("fat.bin"))
        .unwrap()
        .set_len(4095)
        .unwrap();
    assert!(SnapshotFiles::open(&source).is_err());
    let missing = scratch.0.join("missing");
    assert!(opened.export(&missing).is_err());
    assert!(!missing.exists());
    assert!(opened.export(&destination).is_err());
    assert_eq!(
        SnapshotFiles::open(&destination).unwrap().hash(),
        copy.hash()
    );
}

#[test]
fn a_failed_source_read_leaves_no_capture_and_preserves_a_published_snapshot() {
    use crate::source::{BlockSource, FileSource, ReadStats};
    use std::io;

    struct TruncatedRead {
        file: FileSource,
        cutoff: u64,
    }

    impl BlockSource for TruncatedRead {
        fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            let readable = self.cutoff.saturating_sub(offset).min(buffer.len() as u64) as usize;
            self.file.read_exact_at(offset, &mut buffer[..readable])?;
            if readable < buffer.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "test short read",
                ));
            }
            Ok(())
        }

        fn read_stats(&self) -> ReadStats {
            self.file.read_stats()
        }
    }

    let scratch = Scratch::new();
    let volume_bytes =
        std::env::var(SCALE).map_or(512 * 1024 * 1024, |value| value.parse().unwrap());
    sparse_fixture(&scratch.0, volume_bytes).unwrap();
    let disk = scratch.0.join("volume.img");
    let captured = scratch.0.join("captured");
    let source = FileSource::open(&disk).unwrap();
    let hash = SnapshotFiles::capture_fat(&source, &captured).unwrap();
    let fat_length = fs::metadata(scratch.0.join("baseline/fat.bin"))
        .unwrap()
        .len();
    for cutoff in [0, 32 * 512 + fat_length / 2 + 347] {
        let source = TruncatedRead {
            file: FileSource::open(&disk).unwrap(),
            cutoff,
        };
        let missing = scratch.0.join("missing");
        let error = SnapshotFiles::capture_fat(&source, &missing).unwrap_err();
        assert!(format!("{error:#}").contains("test short read"));
        assert!(!missing.exists());
        assert!(SnapshotFiles::capture_fat(&source, &captured).is_err());
        assert_eq!(SnapshotFiles::open(&captured).unwrap().hash(), hash);
    }
    assert_eq!(
        SnapshotFiles::capture_fat(&source, &scratch.0.join("reopened")).unwrap(),
        hash
    );
    assert!(!fs::read_dir(&scratch.0).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".snapshot-export-")
    }));
}

#[test]
fn truncated_regions_are_refused_and_unread_regions_reported_in_both_formats() {
    let scratch = Scratch::new();
    let copy = StructureCopy {
        main: vec![1; 512],
        backup: Vec::new(),
        fat: vec![3; 4096],
        bitmap: Vec::new(),
        root: vec![5; 1024],
        unread: vec![Unread {
            region: "bitmap".into(),
            why: "read error".into(),
        }],
    };
    for format in ["manifest", "legacy"] {
        let dir = scratch.0.join(format);
        copy.save(&dir).unwrap();
        if format == "legacy" {
            fs::remove_file(dir.join(MANIFEST_FILE)).unwrap();
        }
        let opened = SnapshotFiles::open(&dir).unwrap();
        assert_eq!(opened.hash(), copy.hash(), "{format}");
        if format == "manifest" {
            assert_eq!(opened.unread().len(), 1);
            assert_eq!(opened.unread()[0].region, "bitmap");
        }
        for region in ["fat.bin", "root.bin"] {
            let file = fs::OpenOptions::new()
                .write(true)
                .open(dir.join(region))
                .unwrap();
            let length = file.metadata().unwrap().len();
            file.set_len(length - 1).unwrap();
            // A legacy snapshot has no manifest, so its only check is the hash the
            // session recorded; a manifest snapshot is refused when opened as well.
            assert!(
                !StructureCopy::verifies_hash(&dir, &copy.hash()),
                "{format} snapshot with a partial {region} verified as clean"
            );
            match SnapshotFiles::open(&dir) {
                Ok(opened) => {
                    assert_eq!(format, "legacy");
                    assert_ne!(opened.hash(), copy.hash());
                }
                Err(_) => assert_eq!(format, "manifest"),
            }
            file.set_len(length).unwrap();
        }
    }
}
