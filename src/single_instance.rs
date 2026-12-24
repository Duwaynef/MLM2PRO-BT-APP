//! One GUI at a time per data folder.
//!
//! Two GUI instances sharing a data folder would write the same
//! `appLog.log` and `Settings.json` and fight over the Bluetooth adapter.
//! The GUI takes an exclusive OS file lock on a small lock file in the data
//! folder before anything else opens those files. The OS drops the lock when
//! the process ends — also after a crash or a kill — so a stale lock file
//! never blocks a later start; the file itself is left in place.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The lock file's name inside the data folder.
pub const LOCK_FILE_NAME: &str = ".mlm2pro-bt-app.lock";

/// How long a new start waits for the lock: an update or a restart starts the
/// new process while the old one is still finishing.
pub const STARTUP_WAIT: Duration = Duration::from_secs(5);

const POLL: Duration = Duration::from_millis(100);

/// Held for the whole run; dropping it releases the lock.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// The outcome of trying to become the only GUI for `dir`.
#[derive(Debug)]
pub enum Acquire {
    /// This process is the only one; keep the lock until exit.
    Acquired(InstanceLock),
    /// Another instance holds the lock (waited `wait` for it).
    Busy(PathBuf),
    /// The lock could not be checked (read-only folder, no locking support):
    /// the app runs without the guard rather than not at all.
    Unavailable(io::Error),
}

/// Try to take the lock in `dir`, waiting up to `wait` for another instance
/// to let go of it.
pub fn acquire_in(dir: &Path, wait: Duration) -> Acquire {
    let path = dir.join(LOCK_FILE_NAME);
    let file = match OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) => return Acquire::Unavailable(e),
    };
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Acquire::Acquired(InstanceLock { _file: file }),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Acquire::Busy(path);
                }
                std::thread::sleep(POLL);
            }
            Err(TryLockError::Error(e)) => return Acquire::Unavailable(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_instance_finds_the_lock_taken_until_the_first_lets_go() {
        let guard = crate::testdirs::TempDirGuard::new("single-instance");
        let dir = guard.path();

        let first = match acquire_in(dir, Duration::ZERO) {
            Acquire::Acquired(lock) => lock,
            other => panic!("the first instance takes the lock: {other:?}"),
        };
        assert!(
            dir.join(LOCK_FILE_NAME).is_file(),
            "the lock file is in the data folder"
        );

        match acquire_in(dir, Duration::from_millis(150)) {
            Acquire::Busy(path) => assert_eq!(path, dir.join(LOCK_FILE_NAME)),
            other => panic!("a second instance is refused: {other:?}"),
        }

        drop(first);
        assert!(
            matches!(acquire_in(dir, Duration::ZERO), Acquire::Acquired(_)),
            "the lock is free once the first instance ends"
        );
    }

    #[test]
    fn separate_data_folders_do_not_block_each_other() {
        let a = crate::testdirs::TempDirGuard::new("single-instance-a");
        let b = crate::testdirs::TempDirGuard::new("single-instance-b");
        let _first = match acquire_in(a.path(), Duration::ZERO) {
            Acquire::Acquired(lock) => lock,
            other => panic!("{other:?}"),
        };
        assert!(matches!(
            acquire_in(b.path(), Duration::ZERO),
            Acquire::Acquired(_)
        ));
    }

    #[test]
    fn a_missing_folder_runs_without_the_guard() {
        let guard = crate::testdirs::TempDirGuard::new("single-instance-missing");
        let missing = guard.path().join("does-not-exist");
        match acquire_in(&missing, Duration::ZERO) {
            Acquire::Unavailable(e) => assert_eq!(e.kind(), io::ErrorKind::NotFound),
            other => panic!("no folder, no guard: {other:?}"),
        }
    }

    /// A restart (an update, a quick relaunch) starts the new process while
    /// the old one is still closing: the wait covers that, but stays short.
    #[test]
    fn the_startup_wait_covers_a_restart() {
        assert!(STARTUP_WAIT >= Duration::from_secs(2));
        assert!(STARTUP_WAIT <= Duration::from_secs(10));
    }
}
