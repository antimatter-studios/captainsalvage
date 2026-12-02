use super::{SnapshotFiles, REGIONS_V1};
use crate::changes::{EntryState, RootChange, StructureChanges, StructureCopy};
use anyhow::{ensure, Context, Result};
use fs_fat32::directory::{scan_directory, DirectoryRecord};
use fs_fat32::primitives::{classify_fat_value, decode_fat_entry, FatValue};
use fs_fat32::{BootSector, FatKind};
use serde::Serialize;

const FAT_ENTRIES_PER_PAGE: u32 = 128 * 1024;
const ROOT_PAGE_BYTES: u64 = 64 * 1024;
const FAT_NAME_BYTES: u64 = 20 * 32;

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SnapshotChange {
    Written { cluster: u32 },
    Root { change: RootChange },
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotComparison {
    pub baseline_hash: String,
    pub current_hash: String,
    pub boot_main_bytes: u64,
    pub boot_backup_bytes: u64,
    pub fat_entries: u64,
    pub written_clusters: u64,
    pub freed_clusters: u64,
    pub root_entries: u64,
}

impl SnapshotFiles {
    /// Compare FAT snapshots in bounded pages, delivering changed clusters
    /// and root entries in order. Discard emitted entries if comparison fails.
    pub fn compare(
        &self,
        current: &Self,
        mut emit: impl FnMut(SnapshotChange) -> Result<()>,
    ) -> Result<SnapshotComparison> {
        compare(Input::Files(self), Input::Files(current), &mut emit)
    }

    pub(crate) fn compare_copy(&self, current: &StructureCopy) -> Result<Option<StructureChanges>> {
        collect_if_compatible(Input::Files(self), Input::Copy(current))
    }
}

pub(crate) fn compare_copies(
    baseline: &StructureCopy,
    current: &StructureCopy,
) -> Result<Option<StructureChanges>> {
    collect_if_compatible(Input::Copy(baseline), Input::Copy(current))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Fat,
    Exfat,
    Ntfs,
}

fn known_format(input: Input<'_>) -> Result<Option<Format>> {
    if input.len(0) < 512 {
        return Ok(None);
    }
    let mut bytes = [0; 512];
    input.read(0, 0, &mut bytes)?;
    Ok(match &bytes[3..11] {
        b"EXFAT   " => Some(Format::Exfat),
        b"NTFS    " => Some(Format::Ntfs),
        _ => BootSector::parse(&bytes).ok().map(|_| Format::Fat),
    })
}

fn collect_if_compatible(
    baseline: Input<'_>,
    current: Input<'_>,
) -> Result<Option<StructureChanges>> {
    let before = known_format(baseline)?;
    if before.is_none() || before != known_format(current)? {
        return Ok(None);
    }
    collect(baseline, current).map(Some)
}

fn collect(baseline: Input<'_>, current: Input<'_>) -> Result<StructureChanges> {
    let mut report = StructureChanges::default();
    let summary = compare(baseline, current, &mut |change| {
        match change {
            SnapshotChange::Written { cluster } => report.written_clusters.push(cluster),
            SnapshotChange::Root { change } => report.root_entries.push(change),
        }
        Ok(())
    })?;
    report.current_hash = summary.current_hash;
    report.boot_main_bytes = summary.boot_main_bytes;
    report.boot_backup_bytes = summary.boot_backup_bytes;
    report.fat_entries = summary.fat_entries;
    report.freed_clusters = summary.freed_clusters;
    Ok(report)
}

#[derive(Clone, Copy)]
enum Input<'a> {
    Files(&'a SnapshotFiles),
    Copy(&'a StructureCopy),
}

impl Input<'_> {
    fn hash(self) -> String {
        match self {
            Self::Files(files) => files.hash().to_owned(),
            Self::Copy(copy) => copy.hash(),
        }
    }

    fn len(self, index: usize) -> u64 {
        match self {
            Self::Files(files) => files.files[index].original.len(),
            Self::Copy(copy) => copy.parts()[index].len() as u64,
        }
    }

    fn read(self, index: usize, offset: u64, buffer: &mut [u8]) -> Result<()> {
        match self {
            Self::Files(files) => files.files[index].read_exact_at(offset, buffer),
            Self::Copy(copy) => {
                let start = usize::try_from(offset)?;
                let end = start
                    .checked_add(buffer.len())
                    .context("snapshot range overflow")?;
                let bytes = copy.parts()[index]
                    .get(start..end)
                    .context("snapshot range exceeds its region")?;
                buffer.copy_from_slice(bytes);
                Ok(())
            }
        }
    }

    fn is_unread(self, name: &str) -> bool {
        match self {
            Self::Files(files) => files.unread().iter().any(|entry| entry.region == name),
            Self::Copy(copy) => copy.is_unread(name),
        }
    }

    fn unchanged(self) -> Result<()> {
        if let Self::Files(files) = self {
            for ((name, _), source) in REGIONS_V1.iter().zip(&files.files) {
                source
                    .unchanged()
                    .with_context(|| format!("checking snapshot region {name}"))?;
            }
        }
        Ok(())
    }
}

fn compare(
    before: Input<'_>,
    after: Input<'_>,
    emit: &mut impl FnMut(SnapshotChange) -> Result<()>,
) -> Result<SnapshotComparison> {
    let mut before_header = [0; 512];
    let mut after_header = [0; 512];
    before.read(0, 0, &mut before_header)?;
    after.read(0, 0, &mut after_header)?;
    let mut summary = SnapshotComparison {
        baseline_hash: before.hash(),
        current_hash: after.hash(),
        boot_main_bytes: differing_bytes(before, after, 0)?,
        boot_backup_bytes: differing_bytes(before, after, 1)?,
        ..Default::default()
    };
    match (&before_header[3..11], &after_header[3..11]) {
        (b"EXFAT   ", b"EXFAT   ") => snapshot_bitmap::compare_exfat(
            before,
            after,
            &before_header,
            &after_header,
            &mut summary,
            emit,
        )?,
        (b"NTFS    ", b"NTFS    ") => snapshot_bitmap::compare_ntfs(
            before,
            after,
            &before_header,
            &after_header,
            &mut summary,
            emit,
        )?,
        _ => {
            let baseline = FatSnapshot::new(before)?;
            let current = FatSnapshot::new(after)?;
            compare_tables(&baseline, &current, &mut summary, emit)?;
            compare_roots(&baseline, &current, &mut summary, emit)?;
        }
    }
    before.unchanged()?;
    after.unchanged()?;
    Ok(summary)
}

fn differing_bytes(before: Input<'_>, after: Input<'_>, index: usize) -> Result<u64> {
    let common = before.len(index).min(after.len(index));
    let mut count = before.len(index).abs_diff(after.len(index));
    let mut left = vec![0; ROOT_PAGE_BYTES as usize];
    let mut right = vec![0; ROOT_PAGE_BYTES as usize];
    let mut offset = 0;
    while offset < common {
        let size = (common - offset).min(ROOT_PAGE_BYTES) as usize;
        before.read(index, offset, &mut left[..size])?;
        after.read(index, offset, &mut right[..size])?;
        count += left[..size]
            .iter()
            .zip(&right[..size])
            .filter(|(a, b)| a != b)
            .count() as u64;
        offset += size as u64;
    }
    Ok(count)
}

struct FatSnapshot<'a> {
    files: Input<'a>,
    boot: BootSector,
}

impl<'a> FatSnapshot<'a> {
    fn new(files: Input<'a>) -> Result<Self> {
        let mut main = [0; 512];
        files.read(0, 0, &mut main)?;
        let boot = BootSector::parse(&main).context("parsing saved FAT boot sector")?;
        let sector = u64::from(boot.bytes_per_sector);
        let table_bytes = u64::from(boot.sectors_per_fat) * sector;
        ensure!(
            files.len(0) == sector
                && files.len(1) == (u64::from(boot.reserved_sectors) - 1) * sector
                && files.len(2) == table_bytes * u64::from(boot.fat_count),
            "saved FAT structures do not match BPB region lengths"
        );
        let snapshot = Self { files, boot };
        let root_bytes = if snapshot.boot.kind == FatKind::Fat32 {
            FatLookup::new(&snapshot).chain_length(snapshot.boot.root_cluster)?
                * snapshot.boot.cluster_size()
        } else {
            u64::from(snapshot.boot.root_dir_sectors) * sector
        };
        ensure!(
            files.len(4) == root_bytes,
            "saved FAT root does not match its geometry and chain"
        );
        Ok(snapshot)
    }

    fn entries(&self) -> u32 {
        self.boot.cluster_count + 2
    }

    fn read_page(&self, table: u8, first: u32, buffer: &mut Vec<u8>) -> Result<u32> {
        let count = self
            .entries()
            .saturating_sub(first)
            .min(FAT_ENTRIES_PER_PAGE);
        if count == 0 || table >= self.boot.fat_count {
            buffer.clear();
            return Ok(0);
        }
        // FAT12 pages start at an even cluster, so entries within the page
        // have exactly the packing that decode_fat_entry expects.
        let (offset, size) = match self.boot.kind {
            FatKind::Fat12 => (u64::from(first) * 3 / 2, (u64::from(count) * 3).div_ceil(2)),
            FatKind::Fat16 => (u64::from(first) * 2, u64::from(count) * 2),
            FatKind::Fat32 => (u64::from(first) * 4, u64::from(count) * 4),
        };
        buffer.resize(size as usize, 0);
        let table_offset = u64::from(table)
            * u64::from(self.boot.sectors_per_fat)
            * u64::from(self.boot.bytes_per_sector);
        self.files.read(2, table_offset + offset, buffer)?;
        Ok(count)
    }

    fn read_root_page(
        &self,
        offset: u64,
        lookup: &mut FatLookup<'_>,
    ) -> Result<Vec<(u64, String, EntryState)>> {
        let length = self.files.len(4);
        if offset >= length {
            return Ok(Vec::new());
        }
        let start = offset.saturating_sub(FAT_NAME_BYTES);
        let end = (offset + ROOT_PAGE_BYTES).min(length);
        let mut bytes = vec![0; (end - start) as usize];
        self.files.read(4, start, &mut bytes)?;
        scan_directory(&bytes, self.boot.kind)?
            .into_iter()
            .filter_map(|record| {
                let position = start + record.offset as u64;
                (position >= offset).then(|| {
                    self.entry_state(record, lookup)
                        .map(|state| state.map(|(name, state)| (position, name, state)))
                })
            })
            .filter_map(Result::transpose)
            .collect()
    }

    fn entry_state(
        &self,
        record: DirectoryRecord,
        lookup: &mut FatLookup<'_>,
    ) -> Result<Option<(String, EntryState)>> {
        let entry = record.entry;
        let is_dir = entry.attributes & 0x10 != 0;
        let length = u64::from(entry.size);
        let valid_cluster = (2..self.entries()).contains(&entry.first_cluster);
        let volume_bytes =
            u64::from(self.boot.total_sectors) * u64::from(self.boot.bytes_per_sector);
        if matches!(entry.name.as_str(), "." | "..")
            || (!valid_cluster && (is_dir || length != 0 || entry.first_cluster != 0))
            || length > volume_bytes
        {
            return Ok(None);
        }
        let length = if is_dir {
            lookup.chain_length(entry.first_cluster)? * self.boot.cluster_size()
        } else {
            length
        };
        let stamp = |date: usize, time: usize| {
            let word = |at| u32::from(u16::from_le_bytes([record.raw[at], record.raw[at + 1]]));
            fs_exfat::primitives::decode_timestamp((word(date) << 16) | word(time))
        };
        Ok(Some((
            entry.name,
            EntryState {
                in_use: !entry.deleted,
                is_dir,
                first_cluster: entry.first_cluster,
                length,
                created: stamp(16, 14),
                modified: stamp(24, 22),
            },
        )))
    }
}

pub(super) fn visit_fat32_root(
    files: &SnapshotFiles,
    boot: BootSector,
    mut visit: impl FnMut(u64, u64) -> Result<()>,
) -> Result<()> {
    let source = FatSnapshot {
        files: Input::Files(files),
        boot,
    };
    let mut lookup = FatLookup::new(&source);
    let mut current = source.boot.root_cluster;
    let length = lookup.chain_length(current)?;
    let size = source.boot.cluster_size();
    let data_offset =
        u64::from(source.boot.first_data_sector) * u64::from(source.boot.bytes_per_sector);
    for position in 0..length {
        let offset = data_offset + u64::from(current - 2) * size;
        visit(offset, size)?;
        if position + 1 < length {
            current = lookup
                .next(current)?
                .context("saved FAT root chain ended early")?;
        }
    }
    Ok(())
}

struct FatLookup<'a> {
    snapshot: &'a FatSnapshot<'a>,
    first: Option<u32>,
    bytes: Vec<u8>,
}

impl<'a> FatLookup<'a> {
    fn new(snapshot: &'a FatSnapshot<'a>) -> Self {
        Self {
            snapshot,
            first: None,
            bytes: Vec::new(),
        }
    }

    fn next(&mut self, cluster: u32) -> Result<Option<u32>> {
        let boot = &self.snapshot.boot;
        let first = cluster / FAT_ENTRIES_PER_PAGE * FAT_ENTRIES_PER_PAGE;
        if self.first != Some(first) {
            self.snapshot
                .read_page(boot.active_fat, first, &mut self.bytes)?;
            self.first = Some(first);
        }
        let raw = decode_fat_entry(boot.kind, &self.bytes, cluster - first)?;
        Ok(
            match classify_fat_value(boot.kind, raw, boot.cluster_count + 1) {
                FatValue::Next(next) => Some(next),
                _ => None,
            },
        )
    }

    fn chain_length(&mut self, first: u32) -> Result<u64> {
        distinct_chain_length(first, |cluster| self.next(cluster))
    }
}

/// The distinct chain length, with constant state even for cycles.
fn distinct_chain_length(
    first: u32,
    mut next: impl FnMut(u32) -> Result<Option<u32>>,
) -> Result<u64> {
    let mut slow = first;
    let mut fast = Some(first);
    let mut length = 1;
    while let Some(step) = next(slow)? {
        slow = step;
        length += 1;
        fast = match fast {
            Some(at) => match next(at)? {
                Some(at) => next(at)?,
                None => None,
            },
            None => None,
        };
        if fast == Some(slow) {
            let mut entry = first;
            let mut prefix = 0;
            while entry != slow {
                entry = next(entry)?.context("missing FAT cycle prefix")?;
                slow = next(slow)?.context("missing FAT cycle entry")?;
                prefix += 1;
            }
            let mut cycle = 1;
            let mut at = next(entry)?.context("missing FAT cycle link")?;
            while at != entry {
                at = next(at)?.context("missing FAT cycle link")?;
                cycle += 1;
            }
            return Ok(prefix + cycle);
        }
    }
    Ok(length)
}

fn compare_tables(
    baseline: &FatSnapshot<'_>,
    current: &FatSnapshot<'_>,
    summary: &mut SnapshotComparison,
    emit: &mut impl FnMut(SnapshotChange) -> Result<()>,
) -> Result<()> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut changed = vec![false; FAT_ENTRIES_PER_PAGE as usize];
    let max = baseline.entries().max(current.entries());
    let entries = |fat: &FatSnapshot<'_>, bytes: &[u8], count, index| {
        if index < count {
            decode_fat_entry(fat.boot.kind, bytes, index).map(Some)
        } else {
            Ok(None)
        }
    };
    for first in (0..max).step_by(FAT_ENTRIES_PER_PAGE as usize) {
        let count = (max - first).min(FAT_ENTRIES_PER_PAGE);
        changed[..count as usize].fill(false);
        for table in 0..baseline.boot.fat_count.max(current.boot.fat_count) {
            let old = baseline.read_page(table, first, &mut before)?;
            let new = current.read_page(table, first, &mut after)?;
            if old == new && baseline.boot.kind == current.boot.kind && before == after {
                continue;
            }
            for index in 0..old.max(new) {
                if entries(baseline, &before, old, index)? != entries(current, &after, new, index)?
                {
                    changed[index as usize] = true;
                }
            }
        }
        summary.fat_entries += changed[..count as usize]
            .iter()
            .filter(|&&value| value)
            .count() as u64;
        let old = baseline.read_page(baseline.boot.active_fat, first, &mut before)?;
        let new = current.read_page(current.boot.active_fat, first, &mut after)?;
        if old == new && baseline.boot.kind == current.boot.kind && before == after {
            continue;
        }
        for index in 0..old {
            let cluster = first + index;
            if cluster < 2 {
                continue;
            }
            let was_in_use =
                entries(baseline, &before, old, index)?.is_some_and(|entry| entry != 0);
            let in_use = entries(current, &after, new, index)?.is_some_and(|entry| entry != 0);
            match (was_in_use, in_use) {
                (false, true) => {
                    summary.written_clusters += 1;
                    emit(SnapshotChange::Written { cluster })?;
                }
                (true, false) => summary.freed_clusters += 1,
                _ => {}
            }
        }
    }
    Ok(())
}

fn compare_roots(
    baseline: &FatSnapshot<'_>,
    current: &FatSnapshot<'_>,
    summary: &mut SnapshotComparison,
    emit: &mut impl FnMut(SnapshotChange) -> Result<()>,
) -> Result<()> {
    let root_end = baseline.files.len(4).max(current.files.len(4));
    let mut old_fat = FatLookup::new(baseline);
    let mut new_fat = FatLookup::new(current);
    let mut offset = 0;
    while offset < root_end {
        let old = baseline.read_root_page(offset, &mut old_fat)?;
        let new = current.read_root_page(offset, &mut new_fat)?;
        emit_root_changes(old, new, summary, emit)?;
        offset += ROOT_PAGE_BYTES;
    }
    Ok(())
}

#[path = "snapshot_bitmap.rs"]
mod snapshot_bitmap;

type RootEntry = (u64, String, EntryState);

fn emit_root_changes(
    before: Vec<RootEntry>,
    after: Vec<RootEntry>,
    summary: &mut SnapshotComparison,
    emit: &mut impl FnMut(SnapshotChange) -> Result<()>,
) -> Result<()> {
    let mut old = before.into_iter().peekable();
    let mut new = after.into_iter().peekable();
    while old.peek().is_some() || new.peek().is_some() {
        let old_at = old.peek().map_or(u64::MAX, |entry| entry.0);
        let new_at = new.peek().map_or(u64::MAX, |entry| entry.0);
        let before = (old_at <= new_at).then(|| old.next().unwrap());
        let after = (new_at <= old_at).then(|| new.next().unwrap());
        if before == after {
            continue;
        }
        let name = after.as_ref().or(before.as_ref()).unwrap().1.clone();
        summary.root_entries += 1;
        emit(SnapshotChange::Root {
            change: RootChange {
                name,
                before: before.map(|(_, _, state)| state),
                after: after.map(|(_, _, state)| state),
            },
        })?;
    }

    Ok(())
}
