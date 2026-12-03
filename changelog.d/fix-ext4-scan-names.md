### Fixed

- **Scanning an ext2, ext3 or ext4 volume reads its directories once.** The scan read every inode and directory of the volume again for each block it scanned, so it took longer the more blocks and files there were.
