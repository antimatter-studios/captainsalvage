import { Session } from "node:inspector/promises";
import { setFlagsFromString } from "node:v8";

// How much work the functions of one file do, counted by the JavaScript engine: how often each function and each
// block of it ran. A loop over every finding for every pixel shows as millions, however fast or busy the machine is,
// and the same work always counts the same.
//
// Import this before the file it counts. The counting starts once and stays on, because code that was first run
// without it is not counted by block. Code compiled to machine code is not counted either, so nothing is compiled.
// The test runner gives each test file its own process, so this slows only the file that counts.
for (const flag of ["--no-opt", "--no-maglev", "--no-sparkplug"]) setFlagsFromString(flag);
const session = new Session();
session.connect();
await session.post("Profiler.enable");
await session.post("Profiler.startPreciseCoverage", { callCount: true, detailed: true });

export async function countWork(file, run) {
  await session.post("Profiler.takePreciseCoverage"); // reading the counts sets them to zero
  run();
  const { result } = await session.post("Profiler.takePreciseCoverage");
  const script = result.find((item) => item.url.endsWith(file));
  if (!script) throw new Error(`nothing in ${file} ran`);
  return script.functions.flatMap((item) => item.ranges).reduce((sum, range) => sum + range.count, 0);
}
