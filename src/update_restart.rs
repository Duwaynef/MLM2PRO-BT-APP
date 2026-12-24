//! Evidence for the automatic restart after an update on this computer.
//!
//! A user reported that the update closed the app and it never came back. To
//! find out why, the old version writes `update-restart.json` (what it did and
//! whether the new process could be started) and the new version, when it was
//! started by the update (`--after-update <from version>`), writes
//! `update-start.txt` before anything else can fail. The new version also
//! keeps the old run's log as `appLog.prev.log`, which a normal startup would
//! wipe. When the restarted app is up, the three files are deleted; when the
//! app had to be started by hand they stay (14 days at most) and the log says
//! so. The files are in the support export.
//!
//! This is separate from `update_marker`, the phone's one-run marker.
//! Nothing here changes how the new version is started.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The command line flag the update puts on the new process.
pub const AFTER_UPDATE_ARG: &str = "--after-update";
/// What the old version recorded, next to the log.
pub const MARKER_FILE: &str = "update-restart.json";
/// What the new version wrote as early as it could.
pub const START_FILE: &str = "update-start.txt";
/// The old run's log, kept for the new version.
pub const PREV_LOG_FILE: &str = "appLog.prev.log";
const LOG_FILE: &str = "appLog.log";
/// How long the files of a failed restart are kept.
pub const KEEP_SECS: i64 = 14 * 24 * 60 * 60;
const SCHEMA: u8 = 1;

/// The files of one restart, as the export and the clean-up see them.
pub const FILES: [&str; 3] = [PREV_LOG_FILE, START_FILE, MARKER_FILE];

static AFTER_UPDATE_FROM: OnceLock<String> = OnceLock::new();

/// `main` records `--after-update <version>` once, before the log opens.
pub fn set_after_update(from_version: &str) {
    let _ = AFTER_UPDATE_FROM.set(from_version.to_string());
}

/// The version that started this process through an update, if one did.
pub fn after_update_from() -> Option<&'static str> {
    AFTER_UPDATE_FROM.get().map(String::as_str)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartMarker {
    pub schema: u8,
    pub from_version: String,
    pub to_version: String,
    pub created_unix: i64,
    pub old_pid: u32,
    /// The new process, once it was spawned.
    pub child_pid: Option<u32>,
    /// Why it could not be spawned.
    pub spawn_error: Option<String>,
}

impl RestartMarker {
    pub fn new(from_version: &str, to_version: &str, old_pid: u32) -> Self {
        Self {
            schema: SCHEMA,
            from_version: from_version.to_string(),
            to_version: to_version.to_string(),
            created_unix: now_unix(),
            old_pid,
            child_pid: None,
            spawn_error: None,
        }
    }

    /// What the marker recorded, for one log line.
    pub fn summary(&self) -> String {
        let spawned = match (&self.spawn_error, self.child_pid) {
            (Some(e), _) => format!("the new version could not be started: {e}"),
            (None, Some(pid)) => format!("the new version was started as process {pid}"),
            (None, None) => "the new version's start was not recorded".to_string(),
        };
        format!(
            "update restart: {} -> {}, old process {}, {spawned}",
            self.from_version, self.to_version, self.old_pid
        )
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn local_time(unix: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(unix, 0)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| format!("unix {unix}"))
}

/// Only the file name: log lines never carry a full path.
pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "?".to_string())
}

/// Written whole, then moved into place: the new process never reads half.
pub fn write_marker(dir: &Path, marker: &RestartMarker) -> std::io::Result<()> {
    let tmp = dir.join(format!("{MARKER_FILE}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(marker)?)?;
    std::fs::rename(&tmp, dir.join(MARKER_FILE)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

pub fn read_marker(dir: &Path) -> Option<RestartMarker> {
    let bytes = std::fs::read(dir.join(MARKER_FILE)).ok()?;
    serde_json::from_slice::<RestartMarker>(&bytes)
        .ok()
        .filter(|m| m.schema == SCHEMA)
}

/// Update the marker with how the spawn went, unless the new version already
/// started and removed it (then a rewrite would leave a stale one).
pub fn record_spawn(dir: &Path, marker: &mut RestartMarker, child: Result<u32, String>) {
    match child {
        Ok(pid) => marker.child_pid = Some(pid),
        Err(e) => marker.spawn_error = Some(e),
    }
    if dir.join(MARKER_FILE).exists() {
        let _ = write_marker(dir, marker);
    }
}

/// The old version, before it spawns: a fresh update replaces the files of an
/// earlier failed one, then the marker goes down (without the pid yet: the
/// new process may read it before the spawn call returns).
pub fn begin_update(dir: &Path, marker: &RestartMarker) -> std::io::Result<()> {
    remove_files(dir);
    write_marker(dir, marker)
}

pub fn remove_files(dir: &Path) {
    for name in FILES {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

fn append_start_note(dir: &Path, text: &str) {
    let line = format!("{} {text}\n", local_time(now_unix()));
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(START_FILE))
    {
        let _ = file.write_all(line.as_bytes());
    }
}

/// The new process, as early as possible. Only when started by an update.
pub fn note_start(dir: &Path, from_version: &str, version: &str) {
    append_start_note(
        dir,
        &format!(
            "process {} version {version} started by the update from {from_version}: reached startup",
            std::process::id()
        ),
    );
}

/// The instance lock was busy: the process ends right after this line.
pub fn note_busy(dir: &Path) {
    append_start_note(dir, "another instance holds the lock; this process exits");
}

/// A panic before the logger and `crash::install` exist. `crash::install`
/// replaces this hook.
pub fn install_early_panic_hook(dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        append_start_note(&dir, &format!("panic during startup: {info}"));
        previous(info);
    }));
}

/// What the startup found.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Startup {
    /// `--after-update <from>`: this process was started by an update.
    pub after_update_from: Option<String>,
    /// The old version's marker, when there is a valid one.
    pub marker: Option<RestartMarker>,
}

/// Before the log opens: drop the files of a restart older than the keeping
/// time, and keep the old run's log when a marker says an update happened.
pub fn begin_startup(dir: &Path, after_update_from: Option<&str>, now: i64) -> Startup {
    let mut marker = read_marker(dir);
    if marker
        .as_ref()
        .is_some_and(|m| now - m.created_unix > KEEP_SECS)
    {
        remove_files(dir);
        marker = None;
    }
    if marker.is_some() {
        let log = dir.join(LOG_FILE);
        let prev = dir.join(PREV_LOG_FILE);
        // Started by the update: the previous log is the old run's. Started by
        // hand: keep what an earlier start already kept.
        if (after_update_from.is_some() || !prev.exists()) && log.is_file() {
            let _ = std::fs::remove_file(&prev);
            let _ = std::fs::rename(&log, &prev);
        }
    }
    Startup {
        after_update_from: after_update_from.map(str::to_string),
        marker,
    }
}

impl Startup {
    pub fn started_by_update(&self) -> bool {
        self.after_update_from.is_some()
    }

    /// The first lines of the new log (called right after it opens).
    pub fn announce(&self, log: &crate::logger::AppLogger) {
        match (&self.after_update_from, &self.marker) {
            (Some(from), marker) => {
                let to = marker.as_ref().map(|m| m.to_version.as_str());
                let from = marker
                    .as_ref()
                    .map_or(from.as_str(), |m| m.from_version.as_str());
                log.info(match to {
                    Some(to) => format!("Application Started (after update from {from} to {to})"),
                    None => format!("Application Started (after update from {from})"),
                });
                match marker {
                    Some(m) => log.info(m.summary()),
                    None => log.warn("started by an update, but no update-restart.json was found"),
                }
            }
            (None, Some(m)) => {
                log.warn(format!(
                    "the last update's automatic restart did not bring the app back ({} \u{2192} {}, {}); previous log kept as {PREV_LOG_FILE}; {}",
                    m.from_version,
                    m.to_version,
                    local_time(m.created_unix),
                    m.summary()
                ));
            }
            (None, None) => {}
        }
    }
}

/// The restarted app is up: the evidence is no longer needed. Returns whether
/// this was an update restart.
pub fn finish_startup(dir: &Path, startup: &Startup, log: &crate::logger::AppLogger) -> bool {
    if !startup.started_by_update() {
        return false;
    }
    remove_files(dir);
    log.info("update finished; restart logs removed");
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logger::AppLogger;

    fn temp(name: &str) -> (crate::testdirs::TempDirGuard, PathBuf) {
        let guard = crate::testdirs::TempDirGuard::new(&format!("update-restart-{name}"));
        let dir = guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        (guard, dir)
    }

    fn marker() -> RestartMarker {
        RestartMarker::new("v1.0.0", "v1.1.0", 4242)
    }

    fn log_text(dir: &Path, log: &AppLogger) -> String {
        log.flush_now();
        std::fs::read_to_string(dir.join(LOG_FILE)).unwrap_or_default()
    }

    fn seed(dir: &Path) {
        std::fs::write(dir.join(LOG_FILE), "old run line\n").unwrap();
        write_marker(dir, &marker()).unwrap();
    }

    #[test]
    fn the_marker_round_trips_and_records_the_spawn() {
        let (_g, dir) = temp("marker");
        let mut m = marker();
        begin_update(&dir, &m).unwrap();
        assert_eq!(read_marker(&dir), Some(m.clone()));
        record_spawn(&dir, &mut m, Ok(777));
        assert_eq!(read_marker(&dir).unwrap().child_pid, Some(777));
        assert!(m.summary().contains("process 777"));
        let mut failed = marker();
        record_spawn(&dir, &mut failed, Err("access denied".into()));
        assert!(read_marker(&dir)
            .unwrap()
            .spawn_error
            .unwrap()
            .contains("access denied"));
        // The new version already cleaned up: no stale marker comes back.
        remove_files(&dir);
        record_spawn(&dir, &mut m, Ok(1));
        assert!(!dir.join(MARKER_FILE).exists());
    }

    #[test]
    fn a_new_update_replaces_the_files_of_an_older_failed_one() {
        let (_g, dir) = temp("replace");
        std::fs::write(dir.join(PREV_LOG_FILE), "x").unwrap();
        std::fs::write(dir.join(START_FILE), "x").unwrap();
        begin_update(&dir, &marker()).unwrap();
        assert!(!dir.join(PREV_LOG_FILE).exists() && !dir.join(START_FILE).exists());
        assert!(dir.join(MARKER_FILE).exists());
    }

    #[test]
    fn rotation_keeps_the_previous_log_only_when_a_marker_exists() {
        let (_g, dir) = temp("rotation");
        std::fs::write(dir.join(LOG_FILE), "old run line\n").unwrap();
        let none = begin_startup(&dir, None, now_unix());
        assert!(none.marker.is_none());
        assert!(dir.join(LOG_FILE).exists() && !dir.join(PREV_LOG_FILE).exists());

        write_marker(&dir, &marker()).unwrap();
        let some = begin_startup(&dir, Some("v1.0.0"), now_unix());
        assert!(some.marker.is_some());
        assert!(!dir.join(LOG_FILE).exists());
        assert_eq!(
            std::fs::read_to_string(dir.join(PREV_LOG_FILE)).unwrap(),
            "old run line\n"
        );
    }

    #[test]
    fn a_second_manual_start_does_not_overwrite_the_kept_log() {
        let (_g, dir) = temp("second");
        seed(&dir);
        begin_startup(&dir, None, now_unix());
        std::fs::write(dir.join(LOG_FILE), "second run\n").unwrap();
        begin_startup(&dir, None, now_unix());
        assert_eq!(
            std::fs::read_to_string(dir.join(PREV_LOG_FILE)).unwrap(),
            "old run line\n"
        );
    }

    #[test]
    fn an_update_start_logs_the_header_and_the_marker_and_cleans_up() {
        let (_g, dir) = temp("success");
        seed(&dir);
        std::fs::write(dir.join(START_FILE), "reached startup\n").unwrap();
        let startup = begin_startup(&dir, Some("v1.0.0"), now_unix());
        let log = AppLogger::new_with_rotation(dir.join(LOG_FILE), true, false);
        startup.announce(&log);
        let text = log_text(&dir, &log);
        let first = text.lines().next().unwrap();
        assert!(
            first.ends_with("Application Started (after update from v1.0.0 to v1.1.0)"),
            "{first}"
        );
        assert!(text.contains("update restart: v1.0.0 -> v1.1.0, old process 4242"));
        assert!(finish_startup(&dir, &startup, &log));
        for name in FILES {
            assert!(!dir.join(name).exists(), "{name} should be gone");
        }
        assert!(log_text(&dir, &log).contains("update finished; restart logs removed"));
    }

    #[test]
    fn a_manual_start_with_a_marker_keeps_the_files_and_warns() {
        let (_g, dir) = temp("manual");
        seed(&dir);
        std::fs::write(dir.join(START_FILE), "reached startup\n").unwrap();
        let mut m = marker();
        m.spawn_error = Some("access denied".into());
        write_marker(&dir, &m).unwrap();
        let startup = begin_startup(&dir, None, now_unix());
        let log = AppLogger::new_with_rotation(dir.join(LOG_FILE), true, false);
        startup.announce(&log);
        assert!(!finish_startup(&dir, &startup, &log));
        let text = log_text(&dir, &log);
        assert!(text.contains("WARN"), "{text}");
        assert!(text.contains(
            "the last update's automatic restart did not bring the app back (v1.0.0 \u{2192} v1.1.0,"
        ));
        assert!(text.contains("previous log kept as appLog.prev.log"));
        assert!(text.contains("access denied"));
        for name in FILES {
            assert!(dir.join(name).exists(), "{name} must stay");
        }
    }

    #[test]
    fn the_files_expire_after_fourteen_days_and_not_before() {
        let (_g, dir) = temp("expiry");
        seed(&dir);
        std::fs::write(dir.join(START_FILE), "x").unwrap();
        std::fs::write(dir.join(PREV_LOG_FILE), "x").unwrap();
        let created = read_marker(&dir).unwrap().created_unix;
        let early = begin_startup(&dir, None, created + KEEP_SECS - 1);
        assert!(early.marker.is_some());
        for name in FILES {
            assert!(dir.join(name).exists(), "{name} kept inside 14 days");
        }
        let late = begin_startup(&dir, None, created + KEEP_SECS + 1);
        assert!(late.marker.is_none());
        for name in FILES {
            assert!(!dir.join(name).exists(), "{name} expired");
        }
    }

    #[test]
    fn the_start_note_and_the_busy_note_are_appended() {
        let (_g, dir) = temp("start");
        note_start(&dir, "v1.0.0", "v1.1.0");
        note_busy(&dir);
        let text = std::fs::read_to_string(dir.join(START_FILE)).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("reached startup") && text.contains("v1.1.0"));
        assert!(text.contains("another instance holds the lock"));
    }

    #[test]
    fn log_lines_carry_no_full_path() {
        let (_g, dir) = temp("paths");
        seed(&dir);
        let startup = begin_startup(&dir, None, now_unix());
        let log = AppLogger::new_with_rotation(dir.join(LOG_FILE), true, false);
        startup.announce(&log);
        let text = log_text(&dir, &log);
        let dir_text = dir.to_string_lossy().into_owned();
        assert!(!text.contains(&dir_text), "{text}");
        assert_eq!(
            file_name(&dir.join("MLM2PRO-BT-APP.exe")),
            "MLM2PRO-BT-APP.exe"
        );
    }
}
