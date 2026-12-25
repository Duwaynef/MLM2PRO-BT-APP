//! Thread-safe in-memory ring buffer and file logger (`appLog.log`).
//!
//! The ring buffer and the repaint are updated on the calling thread, so the
//! Debug Console shows every line at once. The file writes — and the splits
//! they cause — happen on one dedicated logger thread fed by a bounded
//! queue: a hot task never waits for a disk, and a full queue drops and
//! counts lines instead of blocking. The count reaches the file as a line of
//! its own; a clean exit and the crash path flush first, so errors and crash
//! lines are on disk before the process goes.
//!
//! Lines below the runtime `LogLevel` are dropped entirely. When the live file
//! would exceed its size limit it is split: `appLog.log` -> `appLog.log.1`,
//! with older splits shifting up (`.1` is always the most recent split).

use chrono::Local;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const MAX_LOG_LINES: usize = 5000;
const EST_BYTES_PER_LINE: usize = 64;
const DEFAULT_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const BACKUP_DIR_NAME: &str = "logs";
/// Lines the file thread may have queued up before new ones are dropped.
const LOG_QUEUE_LINES: usize = 4096;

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
    /// The bounded queue to the file thread. `None` in a logger whose thread
    /// has ended (it ends when every logger is dropped).
    file_tx: Option<SyncSender<FileMsg>>,
    /// Lines dropped because the queue was full, for the file thread's note.
    dropped: Arc<AtomicU64>,
    /// Test knob: while set, the file thread waits before writing. Only the
    /// tests read it; the worker holds the same Arc.
    #[allow(dead_code)]
    stall: Arc<AtomicBool>,
}

/// What callers send to the file thread.
enum FileMsg {
    Line(String),
    /// Reply when everything sent before it is on disk.
    Flush(Sender<()>),
}

struct LoggerInner {
    lines: VecDeque<String>,
    repaint_ctx: Option<egui::Context>,
    revision: u64,
    cached_snapshot: Option<(u64, Arc<String>)>,
}

/// The file thread's own state: nothing else touches the file.
struct FileWorker {
    log_path: PathBuf,
    writer: Option<BufWriter<File>>,
    file_bytes: u64,
    max_file_bytes: u64,
    reported_drops: u64,
}

impl FileWorker {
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

    /// The drops the callers counted since the last note, as a line of their
    /// own: a silent logger would quietly lose the evidence of a flood.
    fn note_dropped_lines(&mut self, dropped: &AtomicU64) {
        let now = dropped.load(Ordering::Relaxed);
        if now <= self.reported_drops {
            return;
        }
        let count = now - self.reported_drops;
        self.reported_drops = now;
        let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        self.write_line(&format!(
            "{timestamp}: [WARN] {count} log line(s) dropped - the log queue was full"
        ));
    }

    fn flush(&mut self) {
        if let Some(writer) = self.writer.as_mut() {
            let _ = writer.flush();
        }
    }
}

/// The logger thread: one queue, one file, in the order the lines arrived.
/// It ends when every logger is dropped, after the last lines and the drop
/// note are on disk.
fn run_file_worker(
    mut worker: FileWorker,
    rx: Receiver<FileMsg>,
    dropped: Arc<AtomicU64>,
    mirror: Arc<AtomicBool>,
    stall: Arc<AtomicBool>,
) {
    while let Ok(msg) = rx.recv() {
        while stall.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(5));
        }
        match msg {
            FileMsg::Line(line) => {
                worker.note_dropped_lines(&dropped);
                worker.write_line(&line);
                if mirror.load(Ordering::Relaxed) {
                    println!("{line}");
                    let _ = std::io::stdout().flush();
                }
            }
            FileMsg::Flush(ack) => {
                worker.note_dropped_lines(&dropped);
                worker.flush();
                let _ = ack.send(());
            }
        }
    }
    worker.note_dropped_lines(&dropped);
    worker.flush();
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
        Self::spawn_file_worker(log_path, max_file_bytes, LOG_QUEUE_LINES)
    }

    /// Test knob: a tiny queue, so a flood really does drop lines.
    #[cfg(test)]
    fn with_queue(log_path: PathBuf, max_file_bytes: u64, queue_lines: usize) -> Self {
        Self::spawn_file_worker(log_path, max_file_bytes, queue_lines)
    }

    /// The ring buffer lives here; the file gets one dedicated thread fed by
    /// a bounded queue, so no caller ever waits for a disk write.
    fn spawn_file_worker(log_path: PathBuf, max_file_bytes: u64, queue_lines: usize) -> Self {
        // Bounded: a flood of lines drops and counts instead of growing the
        // queue or blocking the callers.
        let (file_tx, file_rx) = mpsc::sync_channel(queue_lines);
        let mirror_stdout = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let stall = Arc::new(AtomicBool::new(false));
        // The file is opened right away, as before: an exported log folder
        // holds `appLog.log` from the moment the app starts.
        let (writer, file_bytes) = open_log_writer(&log_path);
        let worker = FileWorker {
            log_path: log_path.clone(),
            writer,
            file_bytes,
            max_file_bytes,
            reported_drops: 0,
        };
        // A thread that cannot start only costs the file log; the ring
        // buffer and the callers keep working.
        let dropped_for_logger = Arc::clone(&dropped);
        let stall_for_logger = Arc::clone(&stall);
        let mirror_for_worker = Arc::clone(&mirror_stdout);
        let stall_for_worker = Arc::clone(&stall);
        let _ = thread::Builder::new()
            .name("logger".to_string())
            .spawn(move || {
                run_file_worker(
                    worker,
                    file_rx,
                    dropped,
                    mirror_for_worker,
                    stall_for_worker,
                )
            });
        Self {
            inner: Arc::new(Mutex::new(LoggerInner {
                lines: VecDeque::with_capacity(MAX_LOG_LINES),
                repaint_ctx: None,
                revision: 0,
                cached_snapshot: None,
            })),
            mirror_stdout,
            level: Arc::new(AtomicU8::new(LogLevel::default() as u8)),
            file_tx: Some(file_tx),
            dropped: dropped_for_logger,
            stall: stall_for_logger,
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

    /// Whether a line at this level would be recorded. Callers use it to
    /// skip building expensive payloads for lines that would be dropped —
    /// the shot path must not serialize for a silent log.
    pub fn is_enabled(&self, level: LogLevel) -> bool {
        level <= self.level()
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
        let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let line = format!("{}: {} {}", timestamp, level.tag(), message.as_ref());

        // The ring buffer and the repaint happen here, at once; the file
        // write follows on the logger thread. A full queue drops the line
        // and counts it — the count reaches the file as a line of its own.
        let ctx_opt = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.lines.len() >= MAX_LOG_LINES {
                guard.lines.pop_front();
            }
            guard.lines.push_back(line.clone());
            guard.revision = guard.revision.wrapping_add(1);
            guard.cached_snapshot = None;
            guard.repaint_ctx.clone()
        };
        let queued = match &self.file_tx {
            // A full queue drops the line and counts it — never blocks the
            // caller: the hot path must not wait for the file.
            Some(tx) => tx.try_send(FileMsg::Line(line)).is_ok(),
            None => false,
        };
        if !queued {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }

        if let Some(ctx) = ctx_opt {
            ctx.request_repaint();
        }
    }

    /// Wait until every line logged so far is on disk, with the drop note
    /// that may belong to it. The clean exit and the crash path use it; a
    /// stuck file thread must not hold the process, so the queue is retried
    /// briefly while the worker drains it, and the wait is capped.
    pub fn flush_now(&self) {
        let Some(tx) = &self.file_tx else {
            return;
        };
        for _ in 0..50 {
            let (ack_tx, ack_rx) = mpsc::channel();
            match tx.try_send(FileMsg::Flush(ack_tx)) {
                Ok(()) => {
                    let _ = ack_rx.recv_timeout(Duration::from_secs(2));
                    return;
                }
                // The file thread is gone: nothing more can be flushed.
                Err(mpsc::TrySendError::Disconnected(_)) => return,
                Err(mpsc::TrySendError::Full(_)) => {
                    thread::sleep(Duration::from_millis(10));
                }
            }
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

/// Mask a sensitive value so its content never reaches the log.
pub fn redact_value(value: &str) -> String {
    let trimmed = value.trim();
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
    prune_backups(&backup_dir, &stem, MAX_BACKUP_BYTES);
}

/// The total size the backup folder may hold before the oldest backups are
/// removed. A Trace run keeps its previous log so a crash or a restart does
/// not lose the evidence; this bound keeps a long-running app from filling
/// the disk with them.
const MAX_BACKUP_BYTES: u64 = 64 * 1024 * 1024;

/// Removes the oldest `stem-*` backups in `backup_dir` until the rest is
/// within [`MAX_BACKUP_BYTES`]. The newest backup always stays.
fn prune_backups(backup_dir: &Path, stem: &str, max_bytes: u64) {
    let Ok(entries) = fs::read_dir(backup_dir) else {
        return;
    };
    let prefix = format!("{stem}-");
    let mut backups: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file() && e.file_name().to_string_lossy().starts_with(&prefix))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    if backups.is_empty() {
        return;
    }
    // Newest first.
    backups.sort_by_key(|b| std::cmp::Reverse(b.0));
    let mut total: u64 = 0;
    let mut kept = 0;
    for (_modified, len, path) in backups {
        if kept > 0 && total + len > max_bytes {
            let _ = fs::remove_file(&path);
            continue;
        }
        total += len;
        kept += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guard and the path together: the guard removes the folder when
    /// the test drops it, panics included.
    fn temp_log_path(tag: &str) -> (crate::testdirs::TempDirGuard, PathBuf) {
        let temp_guard = crate::testdirs::TempDirGuard::new(&format!("logger-test-{tag}"));
        let dir = temp_guard.path().to_path_buf();
        fs::create_dir_all(&dir).expect("failed to create temp logger dir");
        (temp_guard, dir.join("appLog.log"))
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
        let (_log_keep, path) = temp_log_path("level");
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
        let (_log_keep, path) = temp_log_path("filter");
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
        logger.flush_now();
        drop(logger);
        let on_disk = fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk.lines().count(), 1 + 2 + 3 + 4 + 5);
        cleanup(&path);
    }

    /// A full queue drops lines instead of blocking the caller, and the
    /// count reaches the file as a line of its own.
    #[test]
    fn a_full_queue_counts_and_reports_dropped_lines() {
        let (_log_keep, path) = temp_log_path("overflow");
        let logger = AppLogger::with_queue(path.clone(), 1024 * 1024, 2);
        // The file thread waits; a flood fills the tiny queue for real.
        logger.stall.store(true, Ordering::Relaxed);
        for i in 0..5 {
            logger.info(format!("msg-{i}"));
        }
        logger.stall.store(false, Ordering::Relaxed);
        logger.info("after");
        logger.flush_now();
        // The final count: nothing is queued after the flush.
        let dropped = logger.dropped.load(Ordering::Relaxed);
        assert!(dropped >= 1, "the flood dropped nothing");

        let on_disk = fs::read_to_string(&path).unwrap();
        // The worker reports drops in deltas as it processes; once the
        // flush has landed the reported deltas add up to the final count.
        let reported: u64 = on_disk
            .lines()
            .filter_map(|line| {
                line.split_once(" log line(s) dropped")
                    .and_then(|(before, _)| before.rsplit_once(' '))
                    .map(|(_, count)| count)
                    .and_then(|count| count.parse::<u64>().ok())
            })
            .sum();
        assert!(reported >= 1, "the file reported nothing: {on_disk}");
        assert_eq!(reported, dropped, "every drop was reported: {on_disk}");
        // The ring buffer kept every line: only the file path drops.
        assert_eq!(logger.snapshot_arc().lines().count(), 6);
        drop(logger);
        cleanup(&path);
    }

    /// flush_now puts everything on disk before it returns.
    #[test]
    fn flush_now_puts_every_line_on_disk() {
        let (_log_keep, path) = temp_log_path("flush");
        let logger = AppLogger::new_with_rotation(path.clone(), true, false);
        logger.info("one");
        logger.warn("two");
        logger.flush_now();
        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains(": [INFO] one") && on_disk.contains(": [WARN] two"));
        drop(logger);
        cleanup(&path);
    }

    #[test]
    fn lines_are_tagged_with_their_level() {
        let (_log_keep, path) = temp_log_path("format");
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
        // Strip the fixed-width `YYYY-MM-DD HH:MM:SS.mmm` timestamp.
        let bodies: Vec<&str> = snapshot.lines().map(|l| &l[23..]).collect();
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
        logger.flush_now();
        drop(logger);
        assert_eq!(fs::read_to_string(&path).unwrap().trim_end(), *snapshot);
        cleanup(&path);
    }

    #[test]
    fn every_line_has_a_millisecond_timestamp() {
        let (_log_keep, path) = temp_log_path("millis");
        let logger = AppLogger::new_with_rotation(path.clone(), true, false);
        logger.info("x");
        let snapshot = logger.snapshot_arc();
        let line = snapshot.lines().next().unwrap();
        // `YYYY-MM-DD HH:MM:SS.mmm: [INFO] x`
        let b = line.as_bytes();
        assert_eq!(b[19], b'.', "{line}");
        assert!(b[20..23].iter().all(u8::is_ascii_digit), "{line}");
        assert_eq!(&line[23..], ": [INFO] x");
        drop(logger);
        cleanup(&path);
    }

    #[test]
    fn default_split_size_is_10_mb() {
        // The constructor's default split size; the worker applies it.
        assert_eq!(super::DEFAULT_MAX_FILE_BYTES, 10 * 1024 * 1024);
    }

    #[test]
    fn live_log_rolls_into_numbered_splits_newest_first() {
        let (_log_keep, path) = temp_log_path("roll");
        // Each line is 23 + ": [INFO] ".len() + 5 + newline = 38 bytes.
        let logger = AppLogger::with_max_file_bytes(path.clone(), true, false, 76);
        for i in 0..7 {
            logger.info(format!("msg-{i}"));
        }
        logger.flush_now();
        drop(logger);

        assert_eq!(
            file_names(path.parent().unwrap()),
            ["appLog.log", "appLog.log.1", "appLog.log.2", "appLog.log.3"]
        );
        let messages = |p: &Path| -> Vec<String> {
            assert!(fs::metadata(p).unwrap().len() <= 76);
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
        let (_log_keep, path) = temp_log_path("roll-append");
        fs::write(&path, "x".repeat(60)).unwrap();
        fs::write(split_path(&path, 1), "older").unwrap();

        let logger = AppLogger::with_max_file_bytes(path.clone(), false, false, 76);
        logger.info("new");
        logger.flush_now();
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
        let (_log_keep, path) = temp_log_path("split-cleanup");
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
        let (_log_keep, path) = temp_log_path("split-backup");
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
        let (_log_keep, path) = temp_log_path("backup-empty");
        drop(AppLogger::new_with_rotation(path.clone(), true, true));
        drop(AppLogger::new_with_rotation(path.clone(), true, true));
        assert_eq!(file_names(path.parent().unwrap()), ["appLog.log"]);
        cleanup(&path);
    }

    #[test]
    fn rotate_without_backup_overwrites_and_leaves_no_archive() {
        let (_log_keep, path) = temp_log_path("rotate-no-backup");
        fs::write(&path, "old line 1\nold line 2\n").unwrap();

        let logger = AppLogger::new_with_rotation(path.clone(), true, false);
        logger.info("fresh line");
        logger.flush_now();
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
    fn backups_are_pruned_oldest_first_under_the_bound() {
        let (_log_keep, dir) = temp_log_path("prune");
        let backup_dir = dir.parent().unwrap().join(BACKUP_DIR_NAME);
        fs::create_dir_all(&backup_dir).unwrap();
        let stem = "appLog";
        let write = |name: &str, size: usize| {
            let path = backup_dir.join(name);
            fs::write(&path, vec![b'x'; size]).unwrap();
            // Oldest modification time first, so the sort sees the order.
            std::thread::sleep(std::time::Duration::from_millis(15));
            path
        };
        let oldest = write("appLog-1.log", 10);
        let middle = write("appLog-2.log", 10);
        let newest = write("appLog-3.log", 10);
        write("other.log", 10);
        prune_backups(&backup_dir, stem, 25);
        assert!(!oldest.exists(), "the oldest backup goes first");
        assert!(middle.exists());
        assert!(newest.exists());
        assert!(backup_dir.join("other.log").exists(), "other files stay");
        // The newest backup always stays, even over the bound.
        prune_backups(&backup_dir, stem, 1);
        assert!(newest.exists());
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn rotate_with_backup_archives_existing_non_empty_log() {
        let (_log_keep, path) = temp_log_path("rotate-on");
        fs::write(&path, "old line 1\nold line 2\n").unwrap();

        let logger = AppLogger::new_with_rotation(path.clone(), true, true);
        logger.info("fresh line");
        logger.flush_now();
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
        let (_log_keep, path) = temp_log_path("rotate-off");
        fs::write(&path, "old line\n").unwrap();

        let logger = AppLogger::new_with_rotation(path.clone(), false, false);
        logger.info("appended line");
        logger.flush_now();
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
        let (_log_keep, path) = temp_log_path("cache");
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
    fn redact_value_masks_non_empty_values() {
        assert_eq!(redact_value(""), "<empty>");
        assert_eq!(redact_value("   "), "<empty>");
        assert_eq!(redact_value("12345678"), "<redacted len=8>");
    }
}
