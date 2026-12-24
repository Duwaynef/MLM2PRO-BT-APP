//! A temporary folder that removes itself: the shared test guard.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Distinguishes two guards created in the same process and nanosecond.
static SEQ: AtomicU64 = AtomicU64::new(0);

/// A temp folder that removes itself on `Drop` — **also when the test
/// panics**, because Rust runs `Drop` while unwinding. A test creates one
/// for its whole duration, passes [`TempDirGuard::path`] to the code under
/// test, and holds the guard in a binding declared *before* the things that
/// use the folder (values drop in reverse declaration order, so the folder
/// outlives them and is removed last). However the test ends — pass or
/// panic — nothing is left behind in `TMPDIR`.
pub struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    /// Creates and returns the guard for `<TMPDIR>/mlm2pro-<tag>-<pid>-<seq>-<nanos>`.
    pub fn new(tag: &str) -> Self {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "mlm2pro-{tag}-{}-{seq}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("failed to create the test temp folder");
        Self { path }
    }

    /// The folder itself.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        // Best effort: a background worker (the shot store, the logger) can
        // write one last file while the folder is being removed, or a moment
        // after the removal succeeded, so the folder is retried until it is
        // really gone — the writes finish in milliseconds. On Windows a
        // still-open file can keep the folder alive until the process exits;
        // there is nothing left to clean when the folder is already gone.
        for _ in 0..100 {
            let removed = fs::remove_dir_all(&self.path);
            match removed {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Gone — but a background worker can recreate the folder
                    // a moment later (a queued write landing after an
                    // explicit removal), so give it a short quiet window
                    // before declaring the job done.
                    for _ in 0..3 {
                        std::thread::sleep(Duration::from_millis(15));
                        if !self.path.exists() {
                            return;
                        }
                    }
                    continue;
                }
                Err(_) => {
                    // Files appeared while it was being removed: try again.
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
            }
            // The removal succeeded; give a pending write a moment and make
            // sure the folder has not reappeared.
            std::thread::sleep(Duration::from_millis(10));
            if !self.path.exists() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TempDirGuard;

    /// The folder exists while the guard lives and is gone afterwards.
    #[test]
    fn the_folder_is_removed_when_the_guard_is_dropped() {
        let path = {
            let guard = TempDirGuard::new("guard-self");
            assert!(guard.path().is_dir());
            std::fs::write(guard.path().join("a-file"), b"x").unwrap();
            guard.path().to_path_buf()
        };
        assert!(!path.exists(), "the guard removed the folder");
    }

    /// A panicking test still removes its folder: `Drop` runs while the
    /// panic unwinds through the test's frame.
    #[test]
    fn the_folder_is_removed_when_the_test_panics() {
        let mut path = None;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let guard = TempDirGuard::new("guard-panic");
            path = Some(guard.path().to_path_buf());
            panic!("guard panics on purpose");
        }));
        assert!(result.is_err(), "the test panicked");
        let path = path.expect("the path was recorded before the panic");
        assert!(
            !path.exists(),
            "the panicked test left {} behind",
            path.display()
        );
    }
}
