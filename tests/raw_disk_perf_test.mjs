import assert from "node:assert/strict";
import { test } from "node:test";
import { countWork } from "./raw_disk_work.mjs";
const { sourceMap } = await import("../src/rawDisk.ts");
const { crowdedDisk, naiveSourceMap } = await import("./raw_disk_naive.mjs");

for (const layer of ["bytes", "partitions", "evidence"]) {
  test(`the sweep paints the same ${layer} map as the straightforward rasteriser`, () => {
    const disk = crowdedDisk(1500);
    for (const [start, end, buckets] of [[0, disk.length, 4096], [0, disk.length / 8, 1000], [disk.length / 3, disk.length / 3 + 2 ** 22, 640]]) {
      assert.deepEqual(sourceMap(disk, layer, start, end, buckets), naiveSourceMap(disk, layer, start, end, buckets));
    }
  });
}

// The sweep does about 60 thousand steps here and the straightforward rasteriser 12 million.
const MOST_WORK = 250_000;

test("a full evidence list of 2000 findings rasterises with little work at the widest strip", async () => {
  const disk = crowdedDisk(2000);
  const work = await countWork("/src/rawDisk.ts", () => sourceMap(disk, "evidence", 0, disk.length, 4096));
  assert.ok(work < MOST_WORK, `${work} steps for one rasterisation`);
});

test("the count sees a rasteriser that scans every finding for every bucket", async () => {
  const disk = crowdedDisk(2000);
  const work = await countWork("/raw_disk_naive.mjs", () => naiveSourceMap(disk, "evidence", 0, disk.length, 4096));
  assert.ok(work > 10 * MOST_WORK, `${work} steps counted`);
});
