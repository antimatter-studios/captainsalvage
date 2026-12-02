//! Keeps a Linux test program from waiting for the disk.
//!
//! Most of the engine tests' time was SQLite and the copy manifest waiting for `fsync`. A test cannot see whether
//! bytes reached the disk: that takes a power cut, and no test makes one. A killed process loses nothing either,
//! because the kernel keeps what was written. So inside a test program these replace libc's two calls, for our code
//! and for the bundled SQLite alike. The shipped library and programs never contain them, SQLite's settings are the
//! product's, and a program a test starts still waits for the disk.

use std::{cell::Cell, ffi::c_int};

thread_local! {
    static ASKED: Cell<u64> = const { Cell::new(0) };
}

/// How often this thread has asked to wait for the disk: for a test of what must not.
#[allow(dead_code)]
pub fn disk_waits() -> u64 {
    ASKED.get()
}

/// Still refuses a descriptor that is not open, as the real call does.
fn accept(fd: c_int) -> c_int {
    ASKED.set(ASKED.get() + 1);
    // SAFETY: F_GETFD only reads the descriptor's flags, and fails on one that is not open.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
        -1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn fsync(fd: c_int) -> c_int {
    accept(fd)
}

#[unsafe(no_mangle)]
pub extern "C" fn fdatasync(fd: c_int) -> c_int {
    accept(fd)
}

/// The kernel refuses to sync a pipe, so success shows that these replacements are the ones called.
#[test]
fn a_test_program_does_not_wait_for_the_disk() {
    let (reader, _writer) = std::io::pipe().unwrap();
    let file = std::fs::File::from(std::os::fd::OwnedFd::from(reader));
    let before = disk_waits();
    file.sync_all().unwrap();
    file.sync_data().unwrap();
    assert_eq!(disk_waits() - before, 2);
    // SAFETY: -1 is never an open descriptor.
    assert_eq!(unsafe { libc::fsync(-1) }, -1);
}
