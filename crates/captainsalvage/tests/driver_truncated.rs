use captainsalvage::filesystem::FilesystemKind;
use captainsalvage::source::FileSource;
use captainsalvage::volume::Volume;
use fs_core::FileDevice;
use std::sync::Arc;

fn assert_truncated_image(
    kind: FilesystemKind,
    format: &str,
    bytes: u64,
    mkfs: impl FnOnce(&FileDevice),
) {
    let path = std::env::temp_dir().join(format!(
        "captainsalvage-{format}-{}.img",
        std::process::id()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(bytes).unwrap();
    mkfs(&FileDevice::open_rw(&path).unwrap());
    file.set_len(bytes - 512).unwrap();

    let volume = Volume::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
    assert_eq!(volume.kind, kind);
    assert_eq!(volume.driver().unwrap().format(), format);
    assert!(
        volume
            .damage
            .iter()
            .any(|finding| finding.contains("source ends before the volume")),
        "{:?}",
        volume.damage
    );
}

#[test]
fn a_short_xfs_source_opens_through_the_registry_and_reports_the_missing_tail() {
    assert_truncated_image(
        FilesystemKind::Xfs,
        "xfs",
        fs_xfs::mkfs::MIN_DEVICE_BYTES,
        |device| {
            fs_xfs::mkfs::format(device, &fs_xfs::mkfs::Options::default()).unwrap();
        },
    );
}

#[test]
fn a_short_btrfs_source_opens_through_the_registry_and_reports_the_missing_tail() {
    assert_truncated_image(
        FilesystemKind::Btrfs,
        "btrfs",
        fs_btrfs::mkfs::MIN_DEVICE_BYTES,
        |device| {
            fs_btrfs::mkfs::format(device, &fs_btrfs::mkfs::Options::default()).unwrap();
        },
    );
}

#[test]
fn bcachefs_is_identified_from_its_primary_superblock_sector() {
    use captainsalvage::filesystem::read_head;
    use captainsalvage::source::{BlockSource, MemorySource};

    let mut image = vec![0; 9 * 512];
    let at = 8 * 512 + 0x18;
    image[at..at + 16].copy_from_slice(&fs_bcachefs::superblock::BCACHEFS_MAGIC);
    let source = MemorySource::new(image);
    let head = read_head(|offset, output| source.read_exact_at(offset, output)).unwrap();
    assert_eq!(head.len(), 9 * 512);
    assert_eq!(
        FilesystemKind::detect_boot_sector(&head).unwrap(),
        FilesystemKind::Bcachefs
    );
}
