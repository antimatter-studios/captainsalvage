use super::{
    distinct_chain_length, emit_root_changes, EntryState, Input, RootEntry, SnapshotChange,
    SnapshotComparison, ROOT_PAGE_BYTES,
};
use crate::filesystem::{ntfs_salvage, SalvageEntry, VolumeGeometry};
use anyhow::{ensure, Context, Result};
use fs_exfat::primitives::{checked_fat_entry, parse_set, BootSector, Limits, FAT_END};

const BOOT: usize = 0;
const FAT: usize = 2;
const BITMAP: usize = 3;
const ROOT: usize = 4;
const SLOT_SIZE: usize = 32;
// A primary slot followed by the maximum count encodable in a single byte.
const SET_LOOKAHEAD: usize = 256 * SLOT_SIZE;

pub(super) fn compare_exfat(
    before: Input<'_>,
    after: Input<'_>,
    before_header: &[u8],
    after_header: &[u8],
    summary: &mut SnapshotComparison,
    emit: &mut impl FnMut(SnapshotChange) -> Result<()>,
) -> Result<()> {
    let old = BootSector::parse(before_header)?;
    let new = BootSector::parse(after_header)?;
    for (snapshot, boot) in [(before, &old), (after, &new)] {
        check_exfat_geometry(snapshot, boot)?;
    }
    let bit_count = u64::from(old.cluster_count);
    compare_bits(before, after, 0, bit_count, bit_count, summary, emit)?;
    summary.fat_entries = compare_exfat_words(before, after)?;
    let limits = Limits {
        cluster_count: old.cluster_count,
        cluster_size: old.cluster_size(),
    };
    let root_end = before.len(ROOT).max(after.len(ROOT));
    let mut old = ExfatRoot::new(before, limits);
    let mut new = ExfatRoot::new(after, limits);
    let mut offset = 0;
    while offset < root_end {
        let baseline = old.page(offset)?;
        let current = new.page(offset)?;
        emit_root_changes(baseline, current, summary, emit)?;
        offset += ROOT_PAGE_BYTES;
    }
    Ok(())
}

fn check_exfat_geometry(input: Input<'_>, boot: &BootSector) -> Result<()> {
    ensure!(
        (9..=12).contains(&boot.bytes_per_sector_shift),
        "invalid exFAT sector size"
    );
    boot.cluster_count
        .checked_add(2)
        .context("invalid exFAT cluster count")?;
    let sector = boot.bytes_per_sector();
    let cluster = 1u64
        .checked_shl(u32::from(boot.sectors_per_cluster_shift))
        .and_then(|sectors| sectors.checked_mul(sector))
        .context("invalid exFAT cluster size")?;
    // Legacy copies can contain a partial checksum sector.
    let checksum_length = sector * 11 + 4;
    ensure!(
        input.len(BOOT) >= checksum_length && input.len(1) >= checksum_length,
        "saved exFAT boot regions end before the checksum"
    );
    let mut backup = [0; 512];
    input.read(1, 0, &mut backup)?;
    BootSector::parse(&backup)?;
    let valid_cluster = |number| (2..boot.cluster_count + 2).contains(&number) && number != FAT_END;
    let length = if valid_cluster(boot.root_cluster) {
        let mut page = vec![0; ROOT_PAGE_BYTES as usize];
        let mut page_start = None;
        let mut length = 0;
        distinct_chain_length(boot.root_cluster, |number| {
            let at = u64::from(number) * 4;
            let start = at / ROOT_PAGE_BYTES * ROOT_PAGE_BYTES;
            if page_start != Some(start) {
                length = read_up_to(input, FAT, start, &mut page)?;
                page_start = Some(start);
            }
            let slot = (at - start) as usize / 4;
            Ok(checked_fat_entry(&page[..length], slot).filter(|&next| valid_cluster(next)))
        })?
    } else {
        0
    };
    ensure!(
        length.checked_mul(cluster) == Some(input.len(ROOT)),
        "saved exFAT root does not match its chain"
    );
    Ok(())
}

pub(super) fn compare_ntfs(
    before: Input<'_>,
    after: Input<'_>,
    before_header: &[u8],
    after_header: &[u8],
    summary: &mut SnapshotComparison,
    emit: &mut impl FnMut(SnapshotChange) -> Result<()>,
) -> Result<()> {
    let geometry = |input: Input<'_>, header: &[u8]| {
        let lengths = std::array::from_fn(|index| input.len(index));
        ntfs_salvage::file_snapshot_geometry(header, lengths, input.is_unread("bitmap"))
    };
    let old = geometry(before, before_header)?;
    let new = geometry(after, after_header)?;
    compare_bits(
        before,
        after,
        2,
        u64::from(old.cluster_count) + 2,
        u64::from(new.cluster_count) + 2,
        summary,
        emit,
    )?;
    emit_root_changes(
        ntfs_roots(before, &old)?,
        ntfs_roots(after, &new)?,
        summary,
        emit,
    )
}

fn read_up_to(input: Input<'_>, index: usize, offset: u64, buffer: &mut [u8]) -> Result<usize> {
    let count = input
        .len(index)
        .saturating_sub(offset)
        .min(buffer.len() as u64) as usize;
    if count > 0 {
        input.read(index, offset, &mut buffer[..count])?;
    }
    Ok(count)
}

fn compare_exfat_words(before: Input<'_>, after: Input<'_>) -> Result<u64> {
    let length = before.len(FAT).max(after.len(FAT));
    let mut left = vec![0; ROOT_PAGE_BYTES as usize];
    let mut right = vec![0; ROOT_PAGE_BYTES as usize];
    let mut differences = 0;
    let mut offset = 0;
    while offset < length {
        let a = read_up_to(before, FAT, offset, &mut left)?;
        let b = read_up_to(after, FAT, offset, &mut right)?;
        if left[..a] != right[..b] {
            for index in 0..a.max(b) / 4 {
                if checked_fat_entry(&left[..a], index) != checked_fat_entry(&right[..b], index) {
                    differences += 1;
                }
            }
        }
        offset += ROOT_PAGE_BYTES;
    }
    Ok(differences)
}

fn compare_bits(
    before: Input<'_>,
    after: Input<'_>,
    first_bit: u64,
    old_end: u64,
    new_end: u64,
    summary: &mut SnapshotComparison,
    emit: &mut impl FnMut(SnapshotChange) -> Result<()>,
) -> Result<()> {
    if before.is_unread("bitmap") || after.is_unread("bitmap") {
        return Ok(());
    }
    let mut left = vec![0; ROOT_PAGE_BYTES as usize];
    let mut right = vec![0; ROOT_PAGE_BYTES as usize];
    let byte_end = old_end.div_ceil(8);
    let mut offset = 0;
    while offset < byte_end {
        let count = (byte_end - offset).min(ROOT_PAGE_BYTES) as usize;
        let a = read_up_to(before, BITMAP, offset, &mut left[..count])?;
        let b = read_up_to(after, BITMAP, offset, &mut right[..count])?;
        left[a..count].fill(0);
        right[b..count].fill(0);
        for index in 0..count {
            let bit_offset = (offset + index as u64) * 8;
            let old = left[index];
            let new_mask = u8::MAX
                .checked_shr((8 - new_end.saturating_sub(bit_offset).min(8)) as u32)
                .unwrap_or(0);
            let new = right[index] & new_mask;
            let mut changed = old ^ new;
            while changed != 0 {
                let bit = changed.trailing_zeros();
                changed &= changed - 1;
                let absolute = bit_offset + u64::from(bit);
                if (first_bit..old_end).contains(&absolute) {
                    if new & (1 << bit) != 0 {
                        summary.written_clusters += 1;
                        let cluster = u32::try_from(absolute - first_bit + 2)?;
                        emit(SnapshotChange::Written { cluster })?;
                    } else {
                        summary.freed_clusters += 1;
                    }
                }
            }
        }
        offset += count as u64;
    }
    Ok(())
}

struct ExfatRoot<'a> {
    input: Input<'a>,
    limits: Limits,
    next: u64,
}

impl<'a> ExfatRoot<'a> {
    fn new(input: Input<'a>, limits: Limits) -> Self {
        Self {
            input,
            limits,
            next: 0,
        }
    }

    fn page(&mut self, offset: u64) -> Result<Vec<RootEntry>> {
        let end = (offset + ROOT_PAGE_BYTES).min(self.input.len(ROOT));
        if self.next >= end {
            return Ok(Vec::new());
        }
        let length =
            ((end - offset) + SET_LOOKAHEAD as u64).min(self.input.len(ROOT) - offset) as usize;
        let mut buffer = vec![0; length];
        self.input.read(ROOT, offset, &mut buffer)?;
        let mut found = Vec::new();
        while self.next < end {
            let relative = (self.next - offset) as usize;
            if let Some(set) =
                parse_set(&buffer, relative, self.limits).filter(|set| set.checksum_ok)
            {
                let at = self.next;
                self.next += (set.slots * SLOT_SIZE) as u64;
                let entry = SalvageEntry::from(set);
                let state = EntryState::from(&entry);
                found.push((at, entry.name, state));
            } else {
                self.next += SLOT_SIZE as u64;
            }
        }
        Ok(found)
    }
}

fn ntfs_roots(input: Input<'_>, geometry: &VolumeGeometry) -> Result<Vec<RootEntry>> {
    // The saved view holds three specific MFT records, never the MFT itself.
    let mut root = vec![0; usize::try_from(input.len(ROOT))?];
    input.read(ROOT, 0, &mut root)?;
    let mut entries: Vec<_> = ntfs_salvage::find_entries(geometry, &root, root.len())
        .into_iter()
        .filter(|entry| entry.checksum_ok)
        .map(|entry| {
            let state = EntryState::from(&entry);
            (entry.offset as u64, entry.name, state)
        })
        .collect();
    entries.sort_by_key(|entry| entry.0);
    entries.dedup_by_key(|entry| entry.0);
    Ok(entries)
}
