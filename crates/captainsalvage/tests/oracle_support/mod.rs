use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub fn in_guest() -> bool {
    std::env::var("FLTH_GUEST").as_deref() == Ok("1")
}

/// The host needs the harness share to reach the oracle. Inside the guest the
/// tests and the oracle can use the same disk files in the harness run's /var/tmp.
pub fn exchange_dir(repo: &Path, label: &str) -> PathBuf {
    if !in_guest() {
        return repo.join(".vm-share").join(label);
    }
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let filesystem = Command::new("stat")
            .args(["-f", "-c", "%T", "/var/tmp"])
            .output()
            .expect("check the oracle's guest scratch filesystem");
        let kind = String::from_utf8_lossy(&filesystem.stdout);
        assert!(
            filesystem.status.success() && matches!(kind.trim(), "ext2/ext3" | "xfs" | "btrfs"),
            "oracle scratch at /var/tmp must be disk-backed: {kind}"
        );
        let output = Command::new("mktemp")
            .args(["-d", "/var/tmp/captainsalvage-oracle.XXXXXX"])
            .output()
            .expect("create the oracle's guest scratch directory");
        assert!(
            output.status.success(),
            "cannot create oracle scratch: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        PathBuf::from(String::from_utf8(output.stdout).unwrap().trim_end())
    })
    .join(label)
}
