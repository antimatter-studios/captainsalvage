### Added

- **The macOS app builds on Linux inside a container.** A Linux machine needs only Docker and git: `chore macos:build`, the signing commands and the commit hook run in an image built from `docker/macos-cross/Dockerfile`, which CI uses too. The macOS SDK is fetched and checked at run time, never put in the image. The old tools in `~/.cache/captainsalvage/macos-cross` are no longer used and can be deleted.
