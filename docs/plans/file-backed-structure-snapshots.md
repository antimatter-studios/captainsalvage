# File-backed structure snapshots

Design for [#451](https://github.com/antimatter-studios/captainsalvage/issues/451).

A recovery session should be able to keep, reopen and compare the metadata it
captured from a large volume without keeping a second copy of that metadata in
RAM. Keep the current snapshot directory and hashes. Change how the engine reads,
produces and compares its contents.

## Current behavior

[`StructureCopy`](../../crates/captainsalvage/src/changes.rs) owns five byte
vectors. The manifest loader reads each region into a vector and holds every
vector until the copy is dropped. A legacy load reads each file once to derive
its length and digest, then reads it again into the returned copy.
[`Workspace`](../../crates/captainsalvage/src/workspace.rs) checks the concatenated
hash against `baseline.json`. A changed-volume reopen can hold the baseline and a
clone of the current structures at the same time. The comparison can also
materialize normalized copies, decoded allocation tables, directory entries and
change lists. [Session assembly](../../crates/captainsalvage/src/session.rs) and
[volume inspection](../../crates/captainsalvage/src/volume.rs) are part of the
migration because both consume snapshots.

The FAT capture path currently refuses individual reads over 256 MiB and limits
the accumulated FAT32 root separately. A decimal 1 TB volume using 4 KiB clusters
can need about 977 MB per FAT copy. The limit prevents that native capture today.
The saved-snapshot loader has no equivalent size bound. Both paths need work
before the session can claim support at that size.

## Snapshot format and access

- Keep `boot_main.bin`, `boot_backup.bin`, `fat.bin`, `bitmap.bin`, and `root.bin`
  in their current hash order. A legacy directory has just these region files.
  A v2 directory also has `manifest.json` with the same lengths, SHA-256 digests,
  optional first source offsets and `unread` entries. Continue writing v2. The
  structure hash remains SHA-256 of the concatenation of the region bytes in that
  order. Per-region digests validate those bytes independently.
- Introduce a read-only snapshot view over open region handles with a `u64`
  region length, exact checked range reads and a sequential scan interface. Use
  positioned reads or a synchronized reader where necessary. Validate the manifest
  before opening its five fixed filenames. Allow at most one descriptor and one
  unread record per region, cap manifest input at 64 KiB, and accept regular files
  in the snapshot directory. Reject symlinks, unknown filenames and out-of-range
  reads. Enforce checked arithmetic, source geometry and scratch-space limits.
- Validate once per open in one pass using one reusable 1 MiB buffer. Feed both
  the per-region and aggregate hashers from that buffer. Check the actual length,
  per-region digests when present, and the workspace baseline hash when available.
  Keep the validated handles for later reads. Snapshot files are immutable after
  publication. Treat short reads or a changed file identity, length or timestamps
  during an operation as snapshot read errors. Discard affected derived work.
- A manifest offset describes only the first source piece. Keep the captured
  bytes in their original logical order, including fragmented directories and
  NTFS records. Any overlay still needs the format's existing range mapping.
  Stream raw bytes to an export in the same order, or copy each region and the
  manifest for a directory export. Recheck hashes while streaming to the staging
  destination, and publish the destination only after validation and completion.
- Preserve the difference between a genuinely empty region and an unread region.
  For v2 an incomplete optional region is discarded and recorded as empty with
  `unread` and an explanation. A failed required capture aborts publication.
  A missing, short or corrupt saved file makes the snapshot invalid even if the
  region was declared unread. With either bitmap unread, suppress the same
  written/freed classification that the existing comparison suppresses. Report
  unavailable data separately from a verified comparison with zero changes.

## Publication and recovery

Serialize publishers across processes for a workspace. Create an exclusive,
private staging directory beside `baseline/` on the same filesystem. Stream to
new files, validate lengths while writing, then sync the completed files and the
v2 manifest. Sync the staging directory, rename it to `baseline/`, and sync the
parent. Write and sync `baseline.json` through a sibling temporary file and atomic
rename, then sync the parent again. Handle flush, rename and directory-sync
failures explicitly using the platform's supported durability operations.

A valid existing baseline is immutable. A workspace already holding the baseline
hash may backfill missing files only from a current capture matching that hash.
When repairing an invalid directory with a matching capture, preserve it under a
quarantine name before publishing the replacement. Readers ignore staging
names. An interrupted first publication can leave region files without
`baseline.json`. Revalidate those files before reusing them and only finish the
first recording if their hash matches the current capture. If it differs,
preserve the files and report an uncommitted baseline. When no manifest exists,
try the legacy reader for an established directory. A present but invalid or
unreadable manifest is an error. On read failure, keep the saved hash and leave
comparison results unavailable. The live source remains read-only throughout.

## Migration and comparison

1. Add the file-backed reader first. Open valid legacy and v2 directories in place
   without writing to them. Keep a slice-backed implementation of the same view
   for tests and callers still handing over small buffers. Compare digests and
   classifications between the two backends before switching workspace readers.
2. Switch hashing, comparison and export to use the view. Compare boot and bitmap
   spans in fixed windows. Decode FAT entries with bounded lookahead across page
   boundaries, including FAT12 entries and multiple FAT copies. Stream the root
   parser in logical offset order with format-bounded carry between pages. Match
   entries using the existing offsets, checksums and ordering, preserving how
   names and metadata map to change classifications.
3. Keep any comparison state that scales with the input on disk. Use ordered
   cursors for already sorted input. Where a random lookup or sort is required,
   use a disposable workspace SQLite index with an explicit page-cache budget,
   file-backed temporary storage and bounded batches. Bind derived data to the
   baseline and current hashes plus parser and schema versions. Keep changed
   cluster IDs, directory changes and affected entries behind paged reads or
   streaming export. Resolve affected files using indexed membership lookups
   and populate status views with counts and pages. Preserve the full legacy
   result on export and the current 20,000-cluster limit for computing affected
   entries. Use a new result version if needed and stream any legacy
   `changes.json` into it on demand.
4. Capture current structures directly into staged files. Move FAT and allocation
   lookups, root-chain traversal, and driver overlays to paged reads before
   lifting their capture limits. Bound the total number of concurrent operations
   per session. A comparison should need two 1 MiB region buffers plus bounded
   parser state and any index cache. Verify a proposed 8 MiB SQLite page-cache
   budget separately. The snapshot work is only one part of the engine's working
   set, so measure scan maps, allocation indexes and UI result pages separately.

## Host measurement

Measured the engine at `26ac7af` with Rust 1.95.0 on Linux x86-64. The
fixtures are sparse saved-region directories. The smaller payload is 144.0 MiB
(128 MiB FAT and 16 MiB root). The large one is 995.3 MiB (976,563,200 FAT
bytes and a 64 MiB root), approximating one FAT from a decimal 1 TB volume
plus a large directory. Both include a 512-byte boot region, 15,872 reserved
bytes and an empty bitmap. Each nonempty file has a marker at each end. Two
independently marked copies model a baseline and a changed snapshot.

The probe calls the actual `StructureCopy::load` and `hash`, then keeps
each returned copy alive through sampling. The comparison probe reads each
region once into a reusable 1 MiB buffer and computes the manifest and
concatenated digests as it reads. An independently generated manifest and an
independent concatenated SHA-256 agree with both probes in every run.

Each row is the median of three fresh Docker cgroup v2 runs with a 3 GiB
memory limit and zero swap. The runner requests file-cache eviction for the
fixture files before each run. RSS is the probe process high-water mark from
`/usr/bin/time`. Anon + shmem is the sampled cgroup peak. The total cgroup
peak also includes file-cache charges, which vary with host cache state.

| Snapshot | Path | Copies retained | RSS (MiB) | Anon + shmem (MiB) | Cgroup peak (MiB) |
|---|---|---:|---:|---:|---:|
| Smaller | Legacy loader | 1 | 145.0 | 145.4 | 293.2 |
| Smaller | Manifest loader | 1 | 145.4 | 145.4 | 292.3 |
| Smaller | Legacy streaming probe | 0 | 2.8 | 1.4 | 148.3 |
| Smaller | Manifest streaming probe | 0 | 2.9 | 1.4 | 148.5 |
| Large | Legacy loader | 1 | 995.6 | 996.7 | 1,996.6 |
| Large | Manifest loader | 1 | 995.4 | 996.7 | 1,638.4 |
| Large | Legacy loader | 2 | 1,989.5 | 1,992.1 | 3,072.0 |
| Large | Manifest loader | 2 | 1,990.8 | 1,992.1 | 2,610.4 |
| Large | Legacy streaming probe | 0 | 2.9 | 2.4 | 923.0 |
| Large | Manifest streaming probe | 0 | 2.9 | 2.4 | 942.0 |

Retained reader memory rose with the payload and doubled when two copies
were held. Linux `/proc/self/io` confirmed two file passes for the legacy
loader and one for the manifest loader and each streaming probe. The large
legacy pair reached the container cap and triggered reclaim. All runs
completed without OOM. Streaming held process RSS near 3 MiB at both sizes,
while file-cache charges still rose with the input. This measures saved
snapshot load and validation. Native capture, the comparison itself, the
proposed index and the full session working set still need separate
measurements on a valid filesystem.

## Implementation acceptance

- Use two valid sparse 1 TB filesystem images with deterministic metadata
  changes. Record the same baseline once as a legacy directory and once as v2.
  Compare both with an independently expected current layout and run the existing
  slice comparator at a size it supports. Match hashes, boot and FAT counts,
  written/freed clusters, root changes, ordering and exported bytes. Exercise
  changes spanning a page boundary and differences across FAT copies.
- Inject read failures before and within a region, short reads, a truncated saved
  file, a present malformed manifest, and an unread versus an empty bitmap.
  Assert the resulting error or classification and verify the source and any
  earlier committed snapshot are byte-for-byte unchanged.
- Interrupt publication after each file, manifest, directory and metadata
  publication boundary. Reopen with the same and changed source hashes, and race
  two publishers. Reopen must use a complete verified snapshot or report that
  none is available. Exercise the supported platforms' file and directory flushes.
- Measure capture, open, compare and export separately in no-swap containers or
  an equivalent OS process monitor. Compare identical operations on small and
  large sparse fixtures and assert an anonymous/RSS allowance independent of
  region size. Record total cgroup peak separately so file-cache charges are
  visible. Include a large root and a dense change set to exercise the parser,
  bounded comparison index and result paging.
