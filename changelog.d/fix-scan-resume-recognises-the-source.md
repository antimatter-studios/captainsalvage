### Fixed

- **Resuming a scan on the same damaged drive now continues from where it stopped.** It no longer goes back to the first block that cannot be read.
- **A drive you opened before is recognised as the same drive, so its scan resumes at once.** This holds even when its blocks read differently now or the drive was opened carefully after a reset.
- **When a saved scan cannot be matched to the drive, you are asked.** You can choose Resume anyway or open the drive as a new source. A scan is never started again silently.
