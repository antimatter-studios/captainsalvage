//! Captain Salvage command-line entry point.

use anyhow::{bail, Result};
use captainsalvage::changes::SnapshotFiles;
use captainsalvage::source::FileSource;
use std::path::Path;

#[path = "salvage-agent.rs"]
mod agent;
#[path = "salvage-scan.rs"]
mod scan;

#[path = "disk.rs"]
mod disk;
#[path = "filesystem.rs"]
mod filesystem;
#[path = "hypothesis.rs"]
mod hypothesis;
#[path = "range.rs"]
mod range;
#[path = "source.rs"]
mod source;

const USAGE: &str = "Captain Salvage command line\n\
\n\
Usage: captainsalvage <command> [arguments]\n\
\n\
Commands:\n\
  filesystem <list|cat|capabilities|ntfs-record|ntfs-stream> <device-or-image> [options]\n\
      Read FAT/exFAT/NTFS files, stream a file from ext2/3/4 or EROFS, or see what a filesystem supports.\n\
      Inspect and recover surviving NTFS records.\n\
  disk <device-or-image> [--scan | --list-scans [--show-all] | --resume ID --accept-sampled-match [--accept-changed-markers]]\n\
      Open raw bytes and save or resume evidence discovery without mounting.\n\
      New scans accept --offset BYTES and --length BYTES. Resume uses its saved range.\n\
  hypothesis <list|save|update|delete|raise|read-layout> <device-or-image> [options]\n\
      Keep competing guesses about what a byte range holds, as toggleable layers, and read the overlay\n\
      they make. Records stay on this Mac; the source is never written.\n\
  source <list|identify|scans|open|switch|label|migrate> [device-or-image] [options]\n\
      Sources, and the scans stored for each: which drive this is, what was scanned under which\n\
      format, and what each scan stores. A scan is a source, an interpretation, its options and its\n\
      range; changing any of them makes a new scan and keeps the old one. Nothing is scanned by\n\
      opening one, and the source is never written.\n\
  range analyze <device-or-image> [--offset BYTES] [--length BYTES] [--step BYTES] [--no-signatures]\n\
      Slide every filesystem driver over a byte range and report what decodes, and how sure it is.\n\
  scan <device-or-image> [--verify-only | --resolve-only]\n\
      Scan a volume or disk image.\n\
  scan stale-regions --scan ID\n\
  scan rescan-changed <device-or-image> --scan ID [--radius-bytes BYTES] [--head-bytes BYTES]\n\
      After a scan was reopened on a probable match (some markers changed), list the areas of its\n\
      results that may be out of date, and scan them again. Nothing is scanned again unasked.\n\
  snapshot capture-fat <device-or-image> <new-dir>\n\
      Capture FAT metadata to a snapshot directory using bounded reads.\n\
  snapshot export <snapshot-dir> <new-dir>\n\
      Export the verified snapshot regions and manifest.\n\
  snapshot compare <baseline-dir> <current-dir> <new-jsonl>\n\
      Compare saved FAT, exFAT, or NTFS snapshots and export the changes as JSON lines.\n\
  agent <list|models|ask> ...\n\
      Ask an installed AI agent about the open volume.\n\
\n\
Run 'captainsalvage agent' for agent command details.";

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some("-h" | "--help" | "help") | None => {
            println!("{USAGE}");
            Ok(())
        }
        Some("--version" | "-V") => {
            println!("captainsalvage {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("scan") => scan::run(&arguments[1..]),
        Some("snapshot") => match &arguments[1..] {
            [command, source, destination] if command == "capture-fat" => {
                let source = FileSource::open(Path::new(source))?;
                let hash = SnapshotFiles::capture_fat(&source, Path::new(destination))?;
                println!("{hash}");
                Ok(())
            }
            [command, source, destination] if command == "export" => {
                SnapshotFiles::open(Path::new(source))?.export(Path::new(destination))
            }
            [command, baseline, current, destination] if command == "compare" => {
                SnapshotFiles::open(Path::new(baseline))?.export_comparison(
                    &SnapshotFiles::open(Path::new(current))?,
                    Path::new(destination),
                )
            }
            _ => bail!("usage: captainsalvage snapshot capture-fat <device-or-image> <new-dir>\n       captainsalvage snapshot export <snapshot-dir> <new-dir>\n       captainsalvage snapshot compare <baseline-dir> <current-dir> <new-jsonl>"),
        },
        Some("disk") => disk::run(&arguments[1..]),
        Some("filesystem") => filesystem::run(&arguments[1..]),
        Some("range") => range::run(&arguments[1..]),
        Some("source") => source::run(&arguments[1..]),
        Some("hypothesis") => hypothesis::run(&arguments[1..]),
        Some("agent") => agent::run(&arguments[1..]),
        Some(command) => bail!("unknown command '{command}'\n\n{USAGE}"),
    }
}
