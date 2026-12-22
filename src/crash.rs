//! Panics: written to the app log, and caught where a library uses them for
//! something that is no reason to end the app.

use crate::logger::{AppLogger, LogLevel};
use std::any::Any;
use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{mpsc, OnceLock};
use std::time::Duration;

static LOGGER: OnceLock<AppLogger> = OnceLock::new();

/// Test hook's switch for [`debug_enabled`]: the unit-test binary installs no
/// app logger, so code that only measures with Debug on would never run its
/// measuring path under a test.
#[cfg(test)]
static DEBUG_FOR_TESTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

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
        // Debug, so the Bluetooth backend's records reach
        // [`LibraryLog::enabled`], where the target and the app's own level
        // decide what is kept.
        log::set_max_level(log::LevelFilter::Debug);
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

/// Test hook: the lines [`log_info`] and [`log_warning`] write while a
/// capture is active. The app logger is a process-wide once-lock and unit
/// tests run beside each other, so a test that wants to see these lines
/// collects them here instead of reading the app log. One test captures at
/// a time; the assertions match on the shot's id, which no other test uses.
#[cfg(test)]
mod capture {
    use std::sync::Mutex;

    static LINES: Mutex<Option<Vec<String>>> = Mutex::new(None);

    /// Start collecting; the guard stops it on drop.
    pub(crate) fn start() -> Guard {
        *LINES.lock().unwrap() = Some(Vec::new());
        Guard
    }

    /// The lines collected so far.
    pub(crate) fn lines() -> Vec<String> {
        LINES.lock().unwrap().clone().unwrap_or_default()
    }

    /// Record one line, while a capture is active.
    pub(crate) fn record(text: &str) {
        if let Some(lines) = &mut *LINES.lock().unwrap() {
            lines.push(text.to_string());
        }
    }

    /// Stops the collection on drop.
    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            *LINES.lock().unwrap() = None;
        }
    }
}

#[cfg(test)]
pub(crate) use capture::{lines as captured_lines, start as capture_logs_for_tests};

/// Log from code that has no logger at hand.
pub fn log_warning(text: &str) {
    #[cfg(test)]
    capture::record(text);
    if let Some(logger) = LOGGER.get() {
        logger.warn(text);
    }
}

/// [`log_warning`] for what is no problem.
pub fn log_info(text: &str) {
    #[cfg(test)]
    capture::record(text);
    if let Some(logger) = LOGGER.get() {
        logger.info(text);
    }
}

/// [`log_info`] for the finest detail, only ever written when the log level
/// is Debug or finer — the expensive measurements guard on
/// [`debug_enabled`] first. Trace is left for the connection chatter: the
/// memory figures stay readable at Debug.
pub fn log_debug(text: &str) {
    #[cfg(test)]
    capture::record(text);
    if let Some(logger) = LOGGER.get() {
        logger.debug(text);
    }
}

/// Whether Debug lines are written, so a measurement that costs something
/// (reading process memory, for instance) is only made when someone will see
/// the result.
pub fn debug_enabled() -> bool {
    #[cfg(test)]
    if DEBUG_FOR_TESTS.load(std::sync::atomic::Ordering::SeqCst) {
        return true;
    }
    LOGGER
        .get()
        .map(|logger| logger.is_enabled(crate::logger::LogLevel::Debug))
        .unwrap_or(false)
}

/// Test hook: [`debug_enabled`] on for exactly the tests that ask, so the
/// measuring paths (the video memory accounting) run under a test too.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn set_debug_for_tests(on: bool) {
    DEBUG_FOR_TESTS.store(on, std::sync::atomic::Ordering::SeqCst);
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

/// Passes on what the window libraries and the Bluetooth backend log. Without
/// it nobody learns why a window could not be created, or why a connect did
/// not.
struct LibraryLog;

impl log::Log for LibraryLog {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        const LIBRARIES: [&str; 5] = ["eframe", "egui", "winit", "glutin", "arboard"];
        let target = metadata.target();
        if LIBRARIES.iter().any(|l| target.starts_with(l)) {
            return metadata.level() <= log::Level::Warn;
        }
        if target.starts_with("btleplug") {
            // The Bluetooth backend's own view of connects and GATT calls,
            // but only while the app runs at Trace, and not below Debug: its
            // scan and advertisement path logs nothing, and its per-frame
            // noise is all `trace!`, so this cannot flood.
            return metadata.level() <= log::Level::Debug
                && LOGGER
                    .get()
                    .is_some_and(|logger| logger.level() == LogLevel::Trace);
        }
        false
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let Some(logger) = LOGGER.get() else { return };
        let text = format!("{}: {}", record.target(), record.args());
        if record.target().starts_with("btleplug") {
            match record.level() {
                log::Level::Error => logger.error(text),
                log::Level::Warn => logger.warn(text),
                log::Level::Info => logger.info(text),
                _ => logger.debug(text),
            }
        } else if record.level() == log::Level::Error {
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
