//! A damaged image of a driver's filesystem opens, says what is wrong, and lists what is still there, instead of failing (#290).
//! The SquashFS images are the fixture with one structure damaged each, the damage the driver's own conformance tests make.
//! The ext2/3/4 and EROFS images are made by each driver's own formatter or builder, and damaged the same way.
use captainsalvage::filesystem::FilesystemKind;
use captainsalvage::scan::{run_scan, ScanOptions};
use captainsalvage::session::Session;
use captainsalvage::source::MemorySource;
use captainsalvage::workspace::Workspace;
use fs_erofs::mkfs::{build_image, Node, NodeMeta};
use fs_ext4::block_io::BlockDevice;
use fs_ext4::checksum::linux_crc32c;
use fs_ext4::features::FsFlavor;
use fs_ext4::mkfs::format_filesystem_with_flavor;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

fn fixture() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/squashfs-basic.sqfs"))
        .unwrap()
}

fn word(image: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(image[at..at + 8].try_into().unwrap())
}

/// Opens, scans and browses an image, as a person does, and returns what the volume says is wrong and the names it lists.
fn opened(label: &str, image: Vec<u8>) -> (Vec<String>, Vec<String>) {
    opened_as(label, image, FilesystemKind::Squashfs)
}

/// [`opened`] for an image of any driver's filesystem: `kind` is what the app must take it for.
fn opened_as(label: &str, image: Vec<u8>, kind: FilesystemKind) -> (Vec<String>, Vec<String>) {
    let path = std::env::temp_dir().join(format!(
        "captainsalvage-driver-damaged-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    let session = Session::with_source(
        &Path::new("/test").join(label),
        Arc::new(MemorySource::new(image)),
        Workspace::at(&path).unwrap(),
    )
    .unwrap_or_else(|error| panic!("{label}: a damaged image did not open: {error:#}"));
    assert_eq!(session.volume.kind, kind, "{label}");
    run_scan(
        &session.volume,
        &session.workspace,
        ScanOptions { chunk_clusters: 16 },
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap_or_else(|error| panic!("{label}: the scan failed: {error:#}"));
    let mut names = Vec::new();
    let mut queue = vec![session.volume.geometry.root_cluster];
    while let Some(node) = queue.pop() {
        let page = session
            .with_database(|database| database.children(node, 0, 1000, true, 0.0))
            .unwrap();
        for row in page.rows {
            if row.kind == "file" {
                names.push(row.name);
            } else if let Some(head) = row.head {
                queue.push(head);
            }
        }
    }
    names.sort();
    (session.volume.damage.clone(), names)
}

#[test]
fn an_image_that_claims_more_bytes_than_it_has_opens_says_so_and_still_lists_its_files() {
    let mut image = fixture();
    let claimed = image.len() as u64 + 4096;
    image[0x28..0x30].copy_from_slice(&claimed.to_le_bytes());
    let (damage, names) = opened("bytes-used", image);
    assert!(!damage.is_empty(), "the volume says nothing is wrong");
    assert_eq!(
        names,
        ["big.bin", "empty.txt", "hello.txt", "link", "note.md"],
        "{damage:?}"
    );
}

#[test]
fn an_image_whose_inode_table_header_is_zeroed_opens_and_reports_without_failing() {
    let mut image = fixture();
    let inode_table = word(&image, 0x40) as usize;
    image[inode_table..inode_table + 2].fill(0);
    let (damage, names) = opened("inode-table", image);
    assert!(
        !damage.is_empty(),
        "the volume says nothing is wrong: {names:?}"
    );
    // What can still be read is listed; what cannot is not invented.
    assert!(names.len() <= 5, "{names:?}");
}

#[test]
fn an_image_whose_directory_table_header_is_zeroed_opens_and_reports_without_failing() {
    let mut image = fixture();
    let directory_table = word(&image, 0x48) as usize;
    image[directory_table..directory_table + 2].fill(0);
    let (damage, names) = opened("directory-table", image);
    assert!(
        !damage.is_empty(),
        "the volume says nothing is wrong: {names:?}"
    );
    assert!(names.len() <= 5, "{names:?}");
}

/// What the volume says when its source ends before it does.
const SHORT_SOURCE: &str = "The source ends before the volume does";

fn says(damage: &[String], words: &str) -> bool {
    damage.iter().any(|line| line.contains(words))
}

struct Memory(Mutex<Vec<u8>>);

impl BlockDevice for Memory {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> fs_ext4::Result<()> {
        let bytes = self.0.lock().unwrap();
        let start = offset as usize;
        buf.copy_from_slice(&bytes[start..start + buf.len()]);
        Ok(())
    }
    fn size_bytes(&self) -> u64 {
        self.0.lock().unwrap().len() as u64
    }
    fn is_writable(&self) -> bool {
        true
    }
    fn write_at(&self, offset: u64, buf: &[u8]) -> fs_ext4::Result<()> {
        let mut bytes = self.0.lock().unwrap();
        let start = offset as usize;
        bytes[start..start + buf.len()].copy_from_slice(buf);
        Ok(())
    }
}

/// An empty volume of 8 MiB in 4096-byte blocks, as the driver's formatter makes it.
fn ext_image(flavor: FsFlavor) -> Vec<u8> {
    let size = 8 << 20;
    let device = Memory(Mutex::new(vec![0; size]));
    format_filesystem_with_flavor(
        &device,
        Some("Salvage"),
        Some([7; 16]),
        size as u64,
        4096,
        flavor,
    )
    .unwrap();
    device.0.into_inner().unwrap()
}

#[test]
fn a_truncated_ext_image_of_each_flavour_opens_and_says_the_source_is_short() {
    for (flavor, label) in [
        (FsFlavor::Ext2, "ext2-truncated"),
        (FsFlavor::Ext3, "ext3-truncated"),
        (FsFlavor::Ext4, "ext4-truncated"),
    ] {
        let mut image = ext_image(flavor);
        image.truncate(image.len() - 65_536);
        let (damage, _) = opened_as(label, image, FilesystemKind::Ext4);
        assert!(says(&damage, SHORT_SOURCE), "{label}: {damage:?}");
    }
}

#[test]
fn an_ext4_image_whose_root_inode_fails_its_checksum_opens_and_names_the_inode() {
    let mut image = ext_image(FsFlavor::Ext4);
    // The first group descriptor is in block 1, and its `bg_inode_table_lo` is at byte 8 of it. `s_inode_size` is at byte
    // 0x58 of the superblock. The root directory is inode 2, the second record of that table.
    let table = u32::from_le_bytes(image[4096 + 8..4096 + 12].try_into().unwrap()) as usize;
    let inode_size = u16::from_le_bytes(image[1024 + 0x58..1024 + 0x5A].try_into().unwrap());
    let root = table * 4096 + usize::from(inode_size);
    // One byte of `i_mtime`: the inode still parses, and its checksum no longer matches.
    image[root + 0x10] ^= 0xFF;
    let (damage, _) = opened_as("ext4-root-inode", image, FilesystemKind::Ext4);
    assert!(
        says(&damage, "inode 2 checksum does not match"),
        "{damage:?}"
    );
}

/// An EROFS image in 4096-byte blocks with two files, a folder with a third, and a symbolic link.
fn erofs_image() -> Vec<u8> {
    let file = |data: &[u8]| Node::File {
        mode: 0o100644,
        data: data.to_vec(),
        meta: NodeMeta::default(),
        xattrs: Vec::new(),
    };
    let folder = |entries: Vec<(&str, Node<'static>)>| Node::Dir {
        mode: 0o040755,
        entries: entries
            .into_iter()
            .map(|(name, node)| (name.to_string(), node))
            .collect::<BTreeMap<_, _>>(),
        meta: NodeMeta::default(),
        xattrs: Vec::new(),
    };
    let root = folder(vec![
        ("hello.txt", file(b"hello")),
        ("big.bin", file(&vec![7u8; 20_000])),
        ("docs", folder(vec![("guide.txt", file(b"a guide"))])),
        (
            "link-to-file",
            Node::Symlink {
                mode: 0o120777,
                target: "hello.txt".to_string(),
                meta: NodeMeta::default(),
                xattrs: Vec::new(),
            },
        ),
    ]);
    build_image(root, 12).expect("the builder makes an image")
}

const EROFS_NAMES: [&str; 4] = ["big.bin", "guide.txt", "hello.txt", "link-to-file"];

#[test]
fn an_erofs_image_that_claims_more_blocks_than_it_has_opens_says_so_and_still_lists_its_files() {
    let mut image = erofs_image();
    // The superblock is at byte 1024, and its block count is at byte 0x24 of it.
    let superblock = &mut image[1024..4096];
    let at = 0x24;
    let claimed = u32::from_le_bytes(superblock[at..at + 4].try_into().unwrap()) + 4;
    superblock[at..at + 4].copy_from_slice(&claimed.to_le_bytes());
    // Keep the checksum valid so only the block count is inconsistent.
    superblock[4..8].fill(0);
    let checksum = linux_crc32c(u32::MAX, superblock);
    superblock[4..8].copy_from_slice(&checksum.to_le_bytes());
    let (damage, names) = opened_as("erofs-blocks", image, FilesystemKind::Erofs);
    assert!(says(&damage, SHORT_SOURCE), "{damage:?}");
    assert!(!says(&damage, "checksum"), "{damage:?}");
    assert_eq!(names, EROFS_NAMES, "{damage:?}");
}

#[test]
fn an_erofs_image_whose_superblock_fails_its_checksum_opens_says_so_and_still_lists_its_files() {
    let mut image = erofs_image();
    // The volume name, at byte 0x40 of the superblock, is covered by the checksum and locates nothing.
    image[1024 + 0x40] ^= 0xFF;
    let (damage, names) = opened_as("erofs-checksum", image, FilesystemKind::Erofs);
    assert!(says(&damage, "does not match"), "{damage:?}");
    assert_eq!(names, EROFS_NAMES, "{damage:?}");
}

#[test]
fn fat_volumes_with_a_different_second_table_open_and_still_list_files() {
    use crate::fat_support::Fixture;

    for kind in [
        FilesystemKind::Fat12,
        FilesystemKind::Fat16,
        FilesystemKind::Fat32,
    ] {
        let mut fixture = Fixture::new(kind);
        // Change one entry only in the secondary FAT. The first copy still describes the files.
        let secondary = (fixture.fat_sector + fixture.fat_sectors) * 512;
        fixture.image[secondary + 16] ^= 1;
        let (damage, files) = opened_as(&format!("{kind}-different-fat"), fixture.image, kind);
        assert!(
            says(
                &damage,
                "FAT 2: this part of the FAT copy differs from the active FAT"
            ),
            "{kind}: {damage:?}"
        );
        assert!(
            files.iter().any(|name| name == "Captain log.txt"),
            "{kind}: {files:?}"
        );
    }
}
