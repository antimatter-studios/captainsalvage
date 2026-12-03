import assert from "node:assert/strict";
import { test } from "node:test";
import { countWork } from "./raw_disk_work.mjs";
const { applyScanBatch, BAND_ROWS, evidenceSummary, itemAt, laneMap } = await import("../src/rawDisk.ts");
const { crowdedDisk } = await import("./raw_disk_naive.mjs");

// What the window does with a crowded raw scan, without the window. tests/window/raw_disk_crowded_test.py runs the
// real thing on a built app, which CI cannot, so this is the check that fails in CI when the work behind the view
// grows again. It counts steps, not time, so a busy machine changes nothing. A paint takes about 130 thousand steps.
// A painter that scans every finding for every pixel needs millions (it took 34-63 ms a paint and 2.4 s a scan, see
// #181).
const SOURCE = "/src/rawDisk.ts";
const BUCKETS = 4096;
const PAINT_STEPS = 500_000;
const PICK_STEPS = 20_000;
const FINDINGS = 2000;
const BATCH = 10;

function median(values) {
  return [...values].sort((left, right) => left - right)[Math.floor(values.length / 2)];
}

function laneNames(findings) {
  return evidenceSummary(findings).map((item) => item.format);
}

test("one paint of the lanes and bands with 2000 findings takes little work", async () => {
  const disk = crowdedDisk(FINDINGS);
  const lanes = laneNames(disk.findings);
  const picture = laneMap(disk, lanes, 0, disk.length, BUCKETS);
  assert.equal(picture.length, (1 + BAND_ROWS + lanes.length) * BUCKETS);
  const work = await countWork(SOURCE, () => laneMap(disk, lanes, 0, disk.length, BUCKETS));
  assert.ok(work < PAINT_STEPS, `${work} steps for one paint of the lanes`);
});

test("a whole scan that finds 2000 filesystems keeps every batch to little work, both strips repainted", async () => {
  const source = crowdedDisk(FINDINGS);
  const batches = FINDINGS / BATCH;
  let disk = { ...crowdedDisk(0), findings: [], nextOffset: 0, scanStart: 0 };
  const each = [];
  for (let index = 0; index < batches; index++) {
    // Each batch finds its own findings inside the range it read, as a scan does.
    const first = Math.floor(source.length * index / batches);
    const last = Math.floor(source.length * (index + 1) / batches);
    const batch = {
      nextOffset: last,
      findings: source.findings.slice(index * BATCH, (index + 1) * BATCH).map((item, place) => ({
        ...item, offset: first + Math.floor((last - first) * place / BATCH / 512) * 512,
      })),
      errors: [],
      evidenceLimitReached: false,
    };
    each.push(await countWork(SOURCE, () => {
      disk = applyScanBatch(disk, batch);
      const lanes = laneNames(disk.findings);
      laneMap(disk, lanes, 0, disk.length, BUCKETS);
      laneMap(disk, lanes, 0, disk.length / 8, BUCKETS);
    }));
  }
  const total = each.reduce((sum, work) => sum + work, 0);
  assert.equal(disk.findings.length, FINDINGS);
  // Two paints and the merge. The whole scan adds up to about 40 million steps.
  assert.ok(median(each) < 2 * PAINT_STEPS, `${median(each)} steps for a typical batch`);
  assert.ok(total < 100_000_000, `${total} steps for the whole scan`);
});

test("picking what is under a click takes little work with 2000 findings", async () => {
  const disk = crowdedDisk(FINDINGS);
  const each = (await countWork(SOURCE, () => {
    for (let pass = 0; pass < 100; pass++) itemAt(disk, disk.length * (pass / 100), disk.length / 1200 * 3);
  })) / 100;
  assert.ok(each < PICK_STEPS, `${each} steps for one pick`);
});
