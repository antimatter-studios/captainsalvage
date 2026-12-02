use super::{
    export_parent, hex_digest, open_regions, publish_directory, snapshot_compare::visit_fat32_root,
    SnapshotFiles, Stage, StructureManifest, MANIFEST_FILE, MANIFEST_VERSION, REGIONS_V1,
    SNAPSHOT_IO_BYTES,
};
use crate::changes::Region;
use crate::source::BlockSource;
use anyhow::{ensure, Context, Result};
use fs_fat32::{BootSector, FatKind};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

impl SnapshotFiles {
    /// Capture FAT12, FAT16 or FAT32 metadata from a read-only source into a
    /// new manifest snapshot. A failed region read leaves no published copy.
    pub fn capture_fat(source: &dyn BlockSource, destination: &Path) -> Result<String> {
        let header =
            crate::filesystem::read_head(|offset, bytes| source.read_exact_at(offset, bytes))
                .context("reading FAT capture boot sector")?;
        let boot = BootSector::parse(&header)?;
        let sector = u64::from(boot.bytes_per_sector);
        let reserved = u64::from(boot.reserved_sectors) * sector;
        let fat_bytes = u64::from(boot.sectors_per_fat) * u64::from(boot.fat_count) * sector;
        let parent = export_parent(destination)?;
        let mut stage = Stage::create(parent)?;
        let mut files = REGIONS_V1
            .iter()
            .map(|(name, _)| {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(stage.path.join(name))
            })
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter();
        let mut buffer = vec![0; SNAPSHOT_IO_BYTES];
        let mut digest = Sha256::new();
        let mut regions = Vec::with_capacity(REGIONS_V1.len());
        for (index, (offset, length)) in [
            (0, sector),
            (sector, reserved - sector),
            (reserved, fat_bytes),
            (0, 0),
        ]
        .into_iter()
        .enumerate()
        {
            let mut region = CaptureRegion::new(files.next().expect("region file"));
            region
                .copy_from(source, offset, length, &mut buffer, &mut digest)
                .with_context(|| format!("capturing {}", REGIONS_V1[index].0))?;
            regions.push(region.finish(index)?);
        }

        let mut root = CaptureRegion::new(files.next().expect("root file"));
        if boot.kind == FatKind::Fat32 {
            let lookup = SnapshotFiles {
                files: open_regions(&stage.path)?,
                manifest: None,
                hash: String::new(),
            };
            visit_fat32_root(&lookup, boot, |offset, length| {
                root.copy_from(source, offset, length, &mut buffer, &mut digest)
            })
            .context("capturing FAT32 root")?;
        } else {
            root.copy_from(
                source,
                reserved + fat_bytes,
                u64::from(boot.root_dir_sectors) * sector,
                &mut buffer,
                &mut digest,
            )
            .context("capturing fixed FAT root")?;
        }
        regions.push(root.finish(4)?);
        let manifest = StructureManifest {
            version: MANIFEST_VERSION,
            regions,
            unread: Vec::new(),
        };
        let mut output = BufWriter::new(
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(stage.path.join(MANIFEST_FILE))?,
        );
        serde_json::to_writer_pretty(&mut output, &manifest)?;
        output.flush()?;
        output.get_ref().sync_all()?;
        File::open(&stage.path)?.sync_all()?;
        publish_directory(&stage.path, destination).context("publishing FAT snapshot")?;
        stage.owns_path = false;
        File::open(parent)?.sync_all()?;
        Ok(hex_digest(&digest.finalize()))
    }
}

struct CaptureRegion {
    file: File,
    digest: Sha256,
    length: u64,
    first_offset: Option<u64>,
}

impl CaptureRegion {
    fn new(file: File) -> Self {
        Self {
            file,
            digest: Sha256::new(),
            length: 0,
            first_offset: None,
        }
    }

    fn copy_from(
        &mut self,
        source: &dyn BlockSource,
        offset: u64,
        length: u64,
        buffer: &mut [u8],
        snapshot: &mut Sha256,
    ) -> Result<()> {
        ensure!(
            offset.checked_add(length).is_some(),
            "snapshot source offset overflow"
        );
        if length > 0 && self.first_offset.is_none() {
            self.first_offset = Some(offset);
        }
        let mut read = 0;
        while read < length {
            let count = (length - read).min(buffer.len() as u64) as usize;
            let bytes = &mut buffer[..count];
            source.read_exact_at(offset + read, bytes)?;
            if bytes.iter().any(|&byte| byte != 0) {
                self.file.write_all_at(bytes, self.length)?;
            }
            self.digest.update(&*bytes);
            snapshot.update(&*bytes);
            let count = count as u64;
            self.length = self
                .length
                .checked_add(count)
                .context("snapshot region length overflow")?;
            read += count;
        }
        Ok(())
    }

    fn finish(self, index: usize) -> Result<Region> {
        self.file.set_len(self.length)?;
        self.file.sync_all()?;
        let (file, what) = REGIONS_V1[index];
        Ok(Region::new(
            file,
            what,
            self.first_offset,
            usize::try_from(self.length)?,
            hex_digest(&self.digest.finalize()),
        ))
    }
}
