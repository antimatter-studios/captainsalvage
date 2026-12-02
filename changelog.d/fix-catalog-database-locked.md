### Fixed

- **Saving a raw scan no longer fails with "database is locked" when the disk is busy.** It now waits up to 30 seconds for other work on the same database to finish, as the rest of the app does, instead of 5.
