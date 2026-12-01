use captainsalvage::filesystem::FilesystemKind;
use captainsalvage::source::FileSource;
use captainsalvage::volume::Volume;
use fs_core::FileDevice;
use std::sync::Arc;

#[test]
fn a_short_xfs_source_opens_through_the_registry_and_reports_the_missing_tail() {
    let path = std::env::temp_dir().join(format!("captainsalvage-xfs-{}.img", std::process::id()));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    let file = std::fs::File::create(&path).unwrap();
    let bytes = fs_xfs::mkfs::MIN_DEVICE_BYTES;
    file.set_len(bytes).unwrap();
    fs_xfs::mkfs::format(
        &FileDevice::open_rw(&path).unwrap(),
        &fs_xfs::mkfs::Options::default(),
    )
    .unwrap();
    file.set_len(bytes - 512).unwrap();

    let volume = Volume::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
    assert_eq!(volume.kind, FilesystemKind::Xfs);
    assert_eq!(volume.driver().unwrap().format(), "xfs");
    assert!(
        volume
            .damage
            .iter()
            .any(|finding| finding.contains("source ends before the volume")),
        "{:?}",
        volume.damage
    );
}
