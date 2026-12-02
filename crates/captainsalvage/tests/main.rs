//! Integration tests that can share a process.

mod fat_support;
#[cfg(target_os = "linux")]
mod no_sync;
mod ntfs_support;
#[path = "parity/support.rs"]
mod parity_support;

mod archives;
mod background_operations;
mod capabilities_readme;
mod driver_bounded;
mod driver_damaged;
mod driver_disk_rebuild;
mod driver_erofs;
mod driver_ext4;
mod driver_registry;
mod driver_scan;
mod driver_truncated;
mod exfat_folder_clusters;
mod exfat_valid_length;
mod fat;
mod generic_squashfs;
mod no_old_names;
mod ntfs;
mod ntfs_adapter;
mod ntfs_journal;
mod range_analysis;
mod ranges;
mod status_poll;
mod structure_offsets;
mod synthetic;
