//! Compare a regular-file tree written and read by Linux with the engine's layered scan and copy.
#![cfg(feature = "oracle")]

#[cfg(target_os = "linux")]
mod no_sync;

use captainsalvage::export::CopyRequest;
use captainsalvage::filesystem::FilesystemKind;
use captainsalvage::scan::{run_scan, ScanOptions};
use captainsalvage::session::Session;
use captainsalvage::source::FileSource;
use captainsalvage::workspace::Workspace;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn oracle_matches(format: &str, kind: FilesystemKind) {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let guest = std::env::var("FLTH_GUEST").as_deref() == Ok("1");
    let label = format!("{format}-format-oracle");
    let share = if guest {
        Path::new("/share").join(&label)
    } else {
        repo.join(".vm-share").join(&label)
    };
    if share.exists() {
        std::fs::remove_dir_all(&share).unwrap();
    }
    std::fs::create_dir_all(&share).unwrap();
    let status = if guest {
        Command::new("bash")
            .arg(repo.join("validation/driver-format-oracle.sh"))
            .arg(format)
            .arg(&share)
            .status()
    } else {
        let vm = std::env::var_os("FLTH_VM")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| repo.join("../fs-linux-test-harness/scripts/vm.sh"));
        let up = Command::new(&vm).current_dir(&repo).arg("up").status();
        assert!(
            matches!(up, Ok(status) if status.success()),
            "run chore test:oracle to start the oracle VM: {up:?}"
        );
        Command::new(vm)
            .current_dir(&repo)
            .args([
                "exec",
                &format!("bash /repo/validation/driver-format-oracle.sh {format} /share/{label}"),
            ])
            .status()
    };
    assert!(
        matches!(status, Ok(status) if status.success()),
        "the {format} kernel oracle failed: {status:?}"
    );

    let mut expected = BTreeMap::new();
    for line in std::fs::read_to_string(share.join("kernel.tsv"))
        .unwrap()
        .lines()
    {
        let fields: Vec<_> = line.split('\t').collect();
        match fields.as_slice() {
            ["d", path] => {
                expected.insert(path.to_string(), None);
            }
            ["f", length, hash, path] => {
                expected.insert(
                    path.to_string(),
                    Some((length.parse::<u64>().unwrap(), hash.to_string())),
                );
            }
            _ => panic!("bad oracle line: {line}"),
        }
    }
    assert_eq!(expected.values().flatten().count(), 3);
    assert_eq!(expected.get("manual"), Some(&None));
    let image = share.join("volume.img");
    let workspace = Workspace::at(share.join("workspace")).unwrap();
    let session = Session::with_source(
        &image,
        Arc::new(FileSource::open(&image).unwrap()),
        workspace,
    )
    .unwrap();
    assert_eq!(session.volume.kind, kind);
    run_scan(
        &session.volume,
        &session.workspace,
        ScanOptions {
            chunk_clusters: 128,
        },
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();

    let mut actual = BTreeMap::new();
    let mut ids = Vec::new();
    let mut pending = vec![(session.volume.geometry.root_cluster, String::new())];
    while let Some((head, prefix)) = pending.pop() {
        let page = session
            .with_database(|db| db.children(head, 0, 100, true, 0.0))
            .unwrap();
        for row in page.rows {
            let path = format!("{prefix}{}", row.name);
            if row.kind == "file" {
                if !row.in_use {
                    continue;
                }
                let id = row.id.unwrap();
                let preview = session.read_entry_range(id, 0, row.length + 1).unwrap();
                assert!(preview.unreadable.is_empty(), "{path}");
                assert_eq!(preview.data.len() as u64, row.length, "{path}");
                actual.insert(path, Some((row.length, sha(&preview.data))));
                ids.push(id);
            } else {
                if let Some(head) = row.head {
                    pending.push((head, format!("{path}/")));
                }
                actual.insert(path, None);
            }
        }
    }
    assert_eq!(actual, expected);

    let destination = share.join("copy");
    session
        .copy_start(CopyRequest {
            destination: destination.to_string_lossy().into_owned(),
            entry_ids: ids,
            ..CopyRequest::default()
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let status = session.copy_status().unwrap();
        if status.state == "finished" {
            assert_eq!(
                (status.files_done, status.files_failed, status.files_partial),
                (3, 0, 0),
                "{status:?}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline && !matches!(status.state.as_str(), "failed" | "stopped"),
            "{status:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    for (path, file) in expected {
        if let Some((length, hash)) = file {
            let bytes = std::fs::read(destination.join("Volume root").join(&path)).unwrap();
            assert_eq!(bytes.len() as u64, length, "{path}");
            assert_eq!(sha(&bytes), hash, "{path}");
        }
    }
    assert!(session.verify_unchanged().unwrap().unchanged);
    let declared_size = session.volume.geometry.volume_size;
    drop(session);
    if kind == FilesystemKind::Bcachefs {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&image)
            .unwrap()
            .set_len(declared_size - 512)
            .unwrap();
        let short =
            captainsalvage::volume::Volume::open(Arc::new(FileSource::open(&image).unwrap()))
                .unwrap();
        assert_eq!(short.kind, kind);
        assert!(
            short
                .damage
                .iter()
                .any(|finding| finding.contains("source ends before the volume")),
            "{:?}",
            short.damage
        );
    }
    std::fs::remove_dir_all(share).unwrap();
}

#[test]
fn xfs_scan_and_copy_match_the_linux_kernel() {
    oracle_matches("xfs", FilesystemKind::Xfs);
}

#[test]
fn btrfs_scan_and_copy_match_the_linux_kernel() {
    oracle_matches("btrfs", FilesystemKind::Btrfs);
}

#[test]
fn bcachefs_scan_and_copy_match_the_reference_reader() {
    oracle_matches("bcachefs", FilesystemKind::Bcachefs);
}
