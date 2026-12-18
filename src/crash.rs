//! Panics: written to the app log, and caught where a library uses them for
//! something that is no reason to end the app.

use crate::logger::AppLogger;
use std::any::Any;
use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{mpsc, OnceLock};
use std::time::Duration;

static LOGGER: OnceLock<AppLogger> = OnceLock::new();

thread_local! {
    /// Inside [`guard`], outside of [`unguarded`].
    static GUARDED: Cell<bool> = const { Cell::new(false) };
}

/// Log crashes, and what the window system's libraries complain about.
pub fn install(logger: &AppLogger) {
    if LOGGER.set(logger.clone()).is_err() {
        return;
    }
    if log::set_logger(&LibraryLog).is_ok() {
        log::set_max_level(log::LevelFilter::Warn);
    }
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if GUARDED.get() {
            return;
        }
        print(info);
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed").to_string();
        log_before_exit(format!("The app crashed in thread {name}: {info}"));
        // A half-dead app would be worse: shots could get lost unnoticed.
        if !cfg!(debug_assertions) {
            std::process::abort();
        }
    }));
}

/// The crashed thread may hold the log's lock, so another one writes.
fn log_before_exit(text: String) {
    let (done, wait) = mpsc::channel();
    std::thread::spawn(move || {
        if let Some(logger) = LOGGER.get() {
            logger.error(text);
            // The crash line must be on disk before the process aborts.
            logger.flush_now();
        }
        let _ = done.send(());
    });
    // Longer than the flush's own wait: the abort must not cut it short.
    let _ = wait.recv_timeout(Duration::from_secs(3));
}

/// Log from code that has no logger at hand.
pub fn log_warning(text: &str) {
    if let Some(logger) = LOGGER.get() {
        logger.warn(text);
    }
}

/// [`log_warning`] for what is no problem.
pub fn log_info(text: &str) {
    if let Some(logger) = LOGGER.get() {
        logger.info(text);
    }
}

/// Run `f` and return its panic instead of crashing. Only for library code that
/// leaves nothing half-done behind.
pub fn guard<T>(f: impl FnOnce() -> T) -> Result<T, Box<dyn Any + Send>> {
    with_guarded(true, || catch_unwind(AssertUnwindSafe(f)))
}

/// Code of this app that is called from within [`guard`]: its panics are bugs
/// and crash as usual.
pub fn unguarded<T>(f: impl FnOnce() -> T) -> T {
    with_guarded(false, f)
}

fn with_guarded<T>(guarded: bool, f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            GUARDED.set(self.0);
        }
    }
    let _restore = Restore(GUARDED.replace(guarded));
    f()
}

/// Passes on what the window libraries log. Without it nobody learns why a
/// window could not be created.
struct LibraryLog;

impl log::Log for LibraryLog {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        const LIBRARIES: [&str; 5] = ["eframe", "egui", "winit", "glutin", "arboard"];
        let target = metadata.target();
        metadata.level() <= log::Level::Warn && LIBRARIES.iter().any(|l| target.starts_with(l))
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let Some(logger) = LOGGER.get() else { return };
        let text = format!("{}: {}", record.target(), record.args());
        if record.level() == log::Level::Error {
            logger.error(text);
        } else {
            logger.warn(text);
        }
    }

    fn flush(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_returns_panics_and_knows_whose_code_runs() {
        assert!(matches!(guard(|| 5), Ok(5)));
        let seen = guard(|| {
            assert!(GUARDED.get());
            unguarded(|| assert!(!GUARDED.get()));
            assert!(GUARDED.get());
            panic!("library");
        });
        let panic = seen.unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"library"));
        assert!(!GUARDED.get(), "restored after a panic as well");
    }
}
