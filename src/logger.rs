//! Thread-safe in-memory ring buffer and file logger (`appLog.log`).
//!
//! Keeps an open buffered file handle under the logger mutex so concurrent
//! threads write lines to disk in exact ring-buffer order without reopening
//! `appLog.log` on every call. Tracks a monotonic `revision` and caches the
//! joined snapshot string so the Debug Console UI only rebuilds when new log
//! lines actually arrive.
//!
//! Lines below the runtime `LogLevel` are dropped entirely. When the live file
//! would exceed its size limit it is split: `appLog.log` -> `appLog.log.1`,
//! with older splits shifting up (`.1` is always the most recent split).

use chrono::Local;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

const MAX_LOG_LINES: usize = 5000;
const EST_BYTES_PER_LINE: usize = 64;
const DEFAULT_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const BACKUP_DIR_NAME: &str = "logs";

/// Log severity, ordered from least to most verbose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum LogLevel {
    Error = 0,
    Warning = 1,
    #[default]
    Info = 2,
    Debug = 3,
    Trace = 4,
}

impl LogLevel {
    fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Error,
            1 => Self::Warning,
            2 => Self::Info,
            3 => Self::Debug,
            _ => Self::Trace,
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Error => "[ERROR]",
            Self::Warning => "[WARN]",
            Self::Info => "[INFO]",
            Self::Debug => "[DEBUG]",
            Self::Trace => "[TRACE]",
        }
    }
}

#[derive(Clone)]
pub struct AppLogger {
    inner: Arc<Mutex<LoggerInner>>,
    mirror_stdout: Arc<AtomicBool>,
    level: Arc<AtomicU8>,
}

struct LoggerInner {
    lines: VecDeque<String>,
    log_path: PathBuf,
    writer: Option<BufWriter<File>>,
    file_bytes: u64,
    max_file_bytes: u64,
    repaint_ctx: Option<egui::Context>,
    revision: u64,
    cached_snapshot: Option<(u64, Arc<String>)>,
}

impl LoggerInner {
    fn open_writer(&mut self) {
        (self.writer, self.file_bytes) = open_log_writer(&self.log_path);
    }

    fn write_line(&mut self, line: &str) {
        if self.writer.is_none() {
            self.open_writer();
        }
        let line_bytes = line.len() as u64 + 1;
        if self.file_bytes > 0 && self.file_bytes + line_bytes > self.max_file_bytes {
            // Close the handle first: Windows cannot rename an open file.
            self.writer = None;
            roll_split_files(&self.log_path);
            self.open_writer();
        }
        if let Some(writer) = self.writer.as_mut() {
            if writeln!(writer, "{line}").is_err() || writer.flush().is_err() {
                self.writer = None;
            } else {
                self.file_bytes += line_bytes;
            }
        }
    }
}

// Keeps the full level API available even if some methods have no callers.
#[allow(dead_code)]
impl AppLogger {
    /// Creates a logger, handling an existing log file on startup:
    /// - `rotate_on_startup == true` and `backup_on_rotate == true`:
    ///   moves the existing non-empty log to
    ///   `logs/<stem>-<YYYYMMDD-HHMMSS>.<ext>`, along with its split files
    ///   (`.1`, `.2`, ...), and starts fresh.
    /// - `rotate_on_startup == true` and `backup_on_rotate == false`
    ///   (default): removes the existing log and its split files so the new run
    ///   starts a fresh `appLog.log` without leaving backup files behind.
    /// - `rotate_on_startup == false`: appends to the existing log.
    pub fn new_with_rotation(
        log_path: PathBuf,
        rotate_on_startup: bool,
        backup_on_rotate: bool,
    ) -> Self {
        Self::with_max_file_bytes(
            log_path,
            rotate_on_startup,
            backup_on_rotate,
            DEFAULT_MAX_FILE_BYTES,
        )
    }

    /// Same as [`Self::new_with_rotation`] with a custom split size.
    fn with_max_file_bytes(
        log_path: PathBuf,
        rotate_on_startup: bool,
        backup_on_rotate: bool,
        max_file_bytes: u64,
    ) -> Self {
        if let Some(parent) = log_path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        if rotate_on_startup {
            if backup_on_rotate {
                rotate_existing_log(&log_path);
            } else {
                let _ = fs::remove_file(&log_path);
                for n in split_file_numbers(&log_path) {
                    let _ = fs::remove_file(split_path(&log_path, n));
                }
            }
        }
        let (writer, file_bytes) = open_log_writer(&log_path);
        Self {
            inner: Arc::new(Mutex::new(LoggerInner {
                lines: VecDeque::with_capacity(MAX_LOG_LINES),
                log_path,
                writer,
                file_bytes,
                max_file_bytes,
                repaint_ctx: None,
                revision: 0,
                cached_snapshot: None,
            })),
            mirror_stdout: Arc::new(AtomicBool::new(false)),
            level: Arc::new(AtomicU8::new(LogLevel::default() as u8)),
        }
    }

    /// Mirror every subsequent log line to stdout in real time
    /// (used by `--headless` CLI mode; the GUI never enables it).
    pub fn enable_stdout_mirror(&self) {
        self.mirror_stdout.store(true, Ordering::Relaxed);
    }

    pub fn set_repaint_ctx(&self, ctx: egui::Context) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.repaint_ctx = Some(ctx);
    }

    /// Sets the most verbose level that is recorded, for all clones.
    pub fn set_level(&self, level: LogLevel) {
        self.level.store(level as u8, Ordering::Relaxed);
    }

    pub fn level(&self) -> LogLevel {
        LogLevel::from_u8(self.level.load(Ordering::Relaxed))
    }

    pub fn error(&self, message: impl AsRef<str>) {
        self.log_at(LogLevel::Error, message);
    }

    pub fn warn(&self, message: impl AsRef<str>) {
        self.log_at(LogLevel::Warning, message);
    }

    pub fn info(&self, message: impl AsRef<str>) {
        self.log_at(LogLevel::Info, message);
    }

    pub fn debug(&self, message: impl AsRef<str>) {
        self.log_at(LogLevel::Debug, message);
    }

    pub fn trace(&self, message: impl AsRef<str>) {
        self.log_at(LogLevel::Trace, message);
    }

    pub fn log_at(&self, level: LogLevel, message: impl AsRef<str>) {
        if level > self.level() {
            return;
        }
        let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S");
        let line = format!("{}: {} {}", timestamp, level.tag(), message.as_ref());

        let ctx_opt = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.lines.len() >= MAX_LOG_LINES {
                guard.lines.pop_front();
            }
            guard.lines.push_back(line.clone());
            guard.revision = guard.revision.wrapping_add(1);
            guard.cached_snapshot = None;

            guard.write_line(&line);
            guard.repaint_ctx.clone()
        };

        if self.mirror_stdout.load(Ordering::Relaxed) {
            println!("{line}");
            let _ = std::io::stdout().flush();
        }

        if let Some(ctx) = ctx_opt {
            ctx.request_repaint();
        }
    }

    /// Monotonic counter incremented on every recorded line and `clear()`.
    pub fn revision(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .revision
    }

    /// Returns a cached `Arc<String>` of the ring buffer, rebuilding only when
    /// the revision has advanced since the last snapshot.
    pub fn snapshot_arc(&self) -> Arc<String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((rev, ref cached)) = guard.cached_snapshot {
            if rev == guard.revision {
                return Arc::clone(cached);
            }
        }
        let mut out = String::with_capacity(guard.lines.len() * EST_BYTES_PER_LINE);
        for (i, line) in guard.lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(line);
        }
        let arc = Arc::new(out);
        guard.cached_snapshot = Some((guard.revision, Arc::clone(&arc)));
        arc
    }

    pub fn clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.lines.clear();
        guard.revision = guard.revision.wrapping_add(1);
        guard.cached_snapshot = None;
    }
}

/// Redact a secret string (token, key, password) for safe inclusion in logs.
pub fn redact_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        "<empty>".to_string()
    } else {
        format!("<redacted len={}>", trimmed.len())
    }
}

/// Opens `path` for appending, returning the writer and the current file size.
fn open_log_writer(path: &Path) -> (Option<BufWriter<File>>, u64) {
    match OpenOptions::new().create(true).append(true).open(path) {
        Ok(file) => {
            let len = file.metadata().map(|m| m.len()).unwrap_or(0);
            (Some(BufWriter::new(file)), len)
        }
        Err(_) => (None, 0),
    }
}

/// `appLog.log` -> `appLog.log.<n>`
fn split_path(log_path: &Path, n: u32) -> PathBuf {
    let mut name = log_path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

fn parent_dir(log_path: &Path) -> PathBuf {
    log_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Sorted numbers of the existing `<log_path>.<n>` files. Other suffixes
/// (e.g. `appLog.log.bak`) are ignored.
fn split_file_numbers(log_path: &Path) -> Vec<u32> {
    let Some(file_name) = log_path.file_name() else {
        return Vec::new();
    };
    let prefix = format!("{}.", file_name.to_string_lossy());
    let Ok(entries) = fs::read_dir(parent_dir(log_path)) else {
        return Vec::new();
    };
    let mut numbers: Vec<u32> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let suffix = name.strip_prefix(&prefix)?;
            let n: u32 = suffix.parse().ok()?;
            // Rejects forms such as `.01` or `.+1` that we never create.
            (n > 0 && n.to_string() == suffix).then_some(n)
        })
        .collect();
    numbers.sort_unstable();
    numbers
}

fn rename_or_warn(from: &Path, to: &Path) -> bool {
    match fs::rename(from, to) {
        Ok(()) => true,
        Err(e) => {
            eprintln!(
                "warning: failed to rotate log {} -> {}: {e}",
                from.display(),
                to.display()
            );
            false
        }
    }
}

/// Shifts `.1` -> `.2` (and so on), then moves the live log to `.1`.
/// Stops at the first failed rename so no split is ever overwritten.
fn roll_split_files(log_path: &Path) {
    let mut free = 1u32;
    while split_path(log_path, free).exists() {
        free += 1;
    }
    for n in (1..free).rev() {
        if !rename_or_warn(&split_path(log_path, n), &split_path(log_path, n + 1)) {
            return;
        }
    }
    rename_or_warn(log_path, &split_path(log_path, 1));
}

/// Moves an existing non-empty `log_path` to `logs/<stem>-<YYYYMMDD-HHMMSS>.<ext>`
/// and its split files to the same name plus `.<n>`, appending `-1`, `-2`, ...
/// to the timestamp if the archive name is taken.
fn rotate_existing_log(log_path: &Path) {
    let has_live_log = fs::metadata(log_path).is_ok_and(|m| m.len() > 0);
    let splits = split_file_numbers(log_path);
    if !has_live_log && splits.is_empty() {
        return;
    }

    let stem = log_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "appLog".to_string());
    let extension = log_path
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_else(|| "log".to_string());
    let backup_dir = parent_dir(log_path).join(BACKUP_DIR_NAME);
    if let Err(e) = fs::create_dir_all(&backup_dir) {
        eprintln!(
            "warning: failed to create log backup folder {}: {e}",
            backup_dir.display()
        );
        return;
    }

    let is_taken =
        |path: &Path| path.exists() || splits.iter().any(|&n| split_path(path, n).exists());
    let timestamp = Local::now().format("%Y%m%d-%H%M%S");
    let mut archive_path = backup_dir.join(format!("{stem}-{timestamp}.{extension}"));
    let mut counter = 1u32;
    while is_taken(&archive_path) && counter < 10_000 {
        archive_path = backup_dir.join(format!("{stem}-{timestamp}-{counter}.{extension}"));
        counter += 1;
    }

    if has_live_log {
        rename_or_warn(log_path, &archive_path);
    }
    for &n in &splits {
        rename_or_warn(&split_path(log_path, n), &split_path(&archive_path, n));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_log_path(tag: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-logger-test-{}-{}-{}",
            tag,
            std::process::id(),
            seq
        ));
        fs::create_dir_all(&dir).expect("failed to create temp logger dir");
        dir.join("appLog.log")
    }

    fn cleanup(path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn level_defaults_to_info_and_is_shared_between_clones() {
        assert_eq!(LogLevel::default(), LogLevel::Info);
        let path = temp_log_path("level");
        let logger = AppLogger::new_with_rotation(path.clone(), true, false);
        assert_eq!(logger.level(), LogLevel::Info);
        let clone = logger.clone();
        for level in [
            LogLevel::Error,
            LogLevel::Warning,
            LogLevel::Info,
            LogLevel::Debug,
            LogLevel::Trace,
        ] {
            logger.set_level(level);
            assert_eq!(clone.level(), level);
        }
        cleanup(&path);
    }

    #[test]
    fn each_level_filters_more_verbose_messages() {
        let path = temp_log_path("filter");
        let logger = AppLogger::new_with_rotation(path.clone(), true, false);
        let levels = [
            LogLevel::Error,
            LogLevel::Warning,
            LogLevel::Info,
            LogLevel::Debug,
            LogLevel::Trace,
        ];
        for (i, level) in levels.into_iter().enumerate() {
            logger.clear();
            logger.set_level(level);
            let before = logger.revision();
            logger.error("m");
            logger.warn("m");
            logger.info("m");
            logger.debug("m");
            logger.trace("m");
            assert_eq!(logger.snapshot_arc().lines().count(), i + 1, "{level:?}");
            assert_eq!(logger.revision() - before, i as u64 + 1);
        }
        drop(logger);
        let on_disk = fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk.lines().count(), 1 + 2 + 3 + 4 + 5);
        cleanup(&path);
    }

    #[test]
    fn lines_are_tagged_with_their_level() {
        let path = temp_log_path("format");
        let logger = AppLogger::new_with_rotation(path.clone(), true, false);
        logger.set_level(LogLevel::Trace);
        logger.error("a");
        logger.warn("b");
        logger.info("c");
        logger.debug("d");
        logger.trace("e");
        logger.info("f");
        logger.log_at(LogLevel::Warning, "g");

        let snapshot = logger.snapshot_arc();
        // Strip the fixed-width `YYYY-MM-DD HH:MM:SS` timestamp.
        let bodies: Vec<&str> = snapshot.lines().map(|l| &l[19..]).collect();
        assert_eq!(
            bodies,
            [
                ": [ERROR] a",
                ": [WARN] b",
                ": [INFO] c",
                ": [DEBUG] d",
                ": [TRACE] e",
                ": [INFO] f",
                ": [WARN] g",
            ]
        );
        drop(logger);
        assert_eq!(fs::read_to_string(&path).unwrap().trim_end(), *snapshot);
        cleanup(&path);
    }

    #[test]
    fn default_split_size_is_10_mb() {
        let path = temp_log_path("default-size");
        let logger = AppLogger::new_with_rotation(path.clone(), true, false);
        assert_eq!(
            logger.inner.lock().unwrap().max_file_bytes,
            10 * 1024 * 1024
        );
        cleanup(&path);
    }

    #[test]
    fn live_log_rolls_into_numbered_splits_newest_first() {
        let path = temp_log_path("roll");
        // Each line is 19 + ": [INFO] ".len() + 5 + newline = 34 bytes.
        let logger = AppLogger::with_max_file_bytes(path.clone(), true, false, 68);
        for i in 0..7 {
            logger.info(format!("msg-{i}"));
        }
        drop(logger);

        assert_eq!(
            file_names(path.parent().unwrap()),
            ["appLog.log", "appLog.log.1", "appLog.log.2", "appLog.log.3"]
        );
        let messages = |p: &Path| -> Vec<String> {
            assert!(fs::metadata(p).unwrap().len() <= 68);
            fs::read_to_string(p)
                .unwrap()
                .lines()
                .map(|l| l[l.len() - 5..].to_string())
                .collect()
        };
        assert_eq!(messages(&path), ["msg-6"]);
        assert_eq!(messages(&split_path(&path, 1)), ["msg-4", "msg-5"]);
        assert_eq!(messages(&split_path(&path, 2)), ["msg-2", "msg-3"]);
        assert_eq!(messages(&split_path(&path, 3)), ["msg-0", "msg-1"]);
        cleanup(&path);
    }

    #[test]
    fn appended_log_counts_existing_bytes_and_keeps_splits() {
        let path = temp_log_path("roll-append");
        fs::write(&path, "x".repeat(60)).unwrap();
        fs::write(split_path(&path, 1), "older").unwrap();

        let logger = AppLogger::with_max_file_bytes(path.clone(), false, false, 68);
        logger.info("new");
        drop(logger);

        assert!(fs::read_to_string(&path).unwrap().ends_with("new\n"));
        assert_eq!(
            fs::read_to_string(split_path(&path, 1)).unwrap(),
            "x".repeat(60)
        );
        assert_eq!(fs::read_to_string(split_path(&path, 2)).unwrap(), "older");
        cleanup(&path);
    }

    #[test]
    fn rotate_without_backup_removes_only_split_files() {
        let path = temp_log_path("split-cleanup");
        let dir = path.parent().unwrap().to_path_buf();
        for name in [
            "appLog.log",
            "appLog.log.1",
            "appLog.log.12",
            "appLog.log.bak",
            "other.log.1",
        ] {
            fs::write(dir.join(name), "old").unwrap();
        }

        drop(AppLogger::new_with_rotation(path.clone(), true, false));

        assert_eq!(
            file_names(&dir),
            ["appLog.log", "appLog.log.bak", "other.log.1"]
        );
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        cleanup(&path);
    }

    #[test]
    fn rotate_with_backup_moves_split_files_and_avoids_collisions() {
        let path = temp_log_path("split-backup");
        let dir = path.parent().unwrap().to_path_buf();
        let backups = dir.join("logs");
        for run in 1..=2 {
            fs::write(&path, "live").unwrap();
            fs::write(split_path(&path, 1), "split one").unwrap();
            fs::write(split_path(&path, 2), "split two").unwrap();
            drop(AppLogger::new_with_rotation(path.clone(), true, true));

            assert_eq!(file_names(&dir), ["appLog.log", "logs"]);
            assert_eq!(file_names(&backups).len(), run * 3);
        }
        let bases: Vec<String> = file_names(&backups)
            .into_iter()
            .filter(|n| n.ends_with(".log"))
            .collect();
        assert_eq!(bases.len(), 2);
        for base in bases {
            let base = backups.join(base);
            assert_eq!(fs::read_to_string(&base).unwrap(), "live");
            assert_eq!(
                fs::read_to_string(split_path(&base, 1)).unwrap(),
                "split one"
            );
            assert_eq!(
                fs::read_to_string(split_path(&base, 2)).unwrap(),
                "split two"
            );
        }
        cleanup(&path);
    }

    #[test]
    fn rotate_with_backup_ignores_missing_or_empty_log() {
        let path = temp_log_path("backup-empty");
        drop(AppLogger::new_with_rotation(path.clone(), true, true));
        drop(AppLogger::new_with_rotation(path.clone(), true, true));
        assert_eq!(file_names(path.parent().unwrap()), ["appLog.log"]);
        cleanup(&path);
    }

    #[test]
    fn rotate_without_backup_overwrites_and_leaves_no_archive() {
        let path = temp_log_path("rotate-no-backup");
        fs::write(&path, "old line 1\nold line 2\n").unwrap();

        let logger = AppLogger::new_with_rotation(path.clone(), true, false);
        logger.info("fresh line");
        drop(logger);

        let fresh = fs::read_to_string(&path).unwrap();
        assert!(fresh.contains("fresh line"));
        assert!(!fresh.contains("old line 1"));
        assert!(!fresh.contains("old line 2"));

        let dir = path.parent().unwrap();
        let archives: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with("appLog-") && name.ends_with(".log"))
            .collect();
        assert!(archives.is_empty(), "unexpected archives: {archives:?}");

        cleanup(&path);
    }

    #[test]
    fn rotate_with_backup_archives_existing_non_empty_log() {
        let path = temp_log_path("rotate-on");
        fs::write(&path, "old line 1\nold line 2\n").unwrap();

        let logger = AppLogger::new_with_rotation(path.clone(), true, true);
        logger.info("fresh line");
        drop(logger);

        let fresh = fs::read_to_string(&path).unwrap();
        assert!(fresh.contains("fresh line"));
        assert!(!fresh.contains("old line 1"));

        let dir = path.parent().unwrap().join("logs");
        let archives: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with("appLog-") && name.ends_with(".log"))
            .collect();
        assert_eq!(
            archives.len(),
            1,
            "expected exactly one archive, got {archives:?}"
        );
        // appLog-YYYYMMDD-HHMMSS.log
        assert_eq!(archives[0].len(), 26);
        let archive_contents = fs::read_to_string(dir.join(&archives[0])).unwrap();
        assert!(archive_contents.contains("old line 1"));
        assert!(archive_contents.contains("old line 2"));

        cleanup(&path);
    }

    #[test]
    fn no_rotation_appends_to_existing_log() {
        let path = temp_log_path("rotate-off");
        fs::write(&path, "old line\n").unwrap();

        let logger = AppLogger::new_with_rotation(path.clone(), false, false);
        logger.info("appended line");
        drop(logger);

        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.contains("old line"));
        assert!(contents.contains("appended line"));

        let dir = path.parent().unwrap();
        let archives: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with("appLog-"))
            .collect();
        assert!(archives.is_empty(), "unexpected archives: {archives:?}");

        cleanup(&path);
    }

    #[test]
    fn snapshot_arc_caches_by_revision_and_invalidates_on_log_or_clear() {
        let path = temp_log_path("cache");
        let logger = AppLogger::new_with_rotation(path.clone(), true, false);
        assert_eq!(logger.revision(), 0);
        logger.info("first");
        let r1 = logger.revision();
        let a = logger.snapshot_arc();
        let b = logger.snapshot_arc();
        assert!(Arc::ptr_eq(&a, &b));
        assert!(a.contains("first"));

        logger.info("second");
        assert!(logger.revision() > r1);
        let c = logger.snapshot_arc();
        assert!(!Arc::ptr_eq(&a, &c));
        assert!(c.contains("second"));

        logger.clear();
        assert!(logger.snapshot_arc().is_empty());
        cleanup(&path);
    }

    #[test]
    fn redact_secret_masks_non_empty_values() {
        assert_eq!(redact_secret(""), "<empty>");
        assert_eq!(redact_secret("   "), "<empty>");
        assert_eq!(redact_secret("12345678"), "<redacted len=8>");
    }
}
