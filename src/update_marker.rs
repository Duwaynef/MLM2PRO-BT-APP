//! The one-time marker a phone-triggered update leaves for the next run.
//!
//! The phone asks the computer to update; the computer installs, writes this
//! marker next to the tablet page's device file and closes so the new
//! version takes over. The next run reads the marker, deletes it first (a
//! crash loop can therefore only ever serve the override once) and serves the
//! tablet page on the port and connection the page ran on, even when the
//! saved `Web.Enabled` is off. The saved settings are never touched.
//!
//! A marker is ignored and deleted when it is older than half an hour, does
//! not parse, names another version than the one now running (the update did
//! not take, or the old version was started by hand) or carries a schema this
//! build does not know.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::settings::WebTlsMode;

/// The file name, next to the tablet page's `web-tablet.json`.
pub const MARKER_FILE: &str = "web-update.json";

/// How long after it was written the marker still takes effect.
pub const MAX_AGE_SECS: i64 = 30 * 60;

/// Schema stamp: a marker of another shape is foreign and gets deleted.
const SCHEMA: u8 = 1;

#[derive(Serialize, Deserialize)]
struct MarkerFile {
    schema: u8,
    /// Unix seconds when the phone trigger installed the update.
    created_unix: i64,
    port: u16,
    tls: WebTlsMode,
    /// The version the phone asked for; the run that reads the marker must
    /// be running exactly this version, or the marker is not ours to honour.
    version: String,
}

/// What a valid marker hands to this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidMarker {
    pub port: u16,
    pub tls: WebTlsMode,
}

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(MARKER_FILE)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Write the marker just before a phone-triggered update closes the app.
pub fn write(data_dir: &Path, port: u16, tls: WebTlsMode, version: &str) -> std::io::Result<()> {
    let file = MarkerFile {
        schema: SCHEMA,
        created_unix: now_unix(),
        port,
        tls,
        version: version.to_string(),
    };
    std::fs::write(path(data_dir), serde_json::to_vec_pretty(&file)?)
}

/// The release tag and the running version display differ by a leading `v`;
/// the marker names the tag, the run reports the display.
fn norm(version: &str) -> String {
    version.trim().trim_start_matches(['v', 'V']).to_lowercase()
}

/// Read the marker and delete it in the same breath, valid or not: one trigger
/// serves one run, and a half-written or foreign file never sits around to
/// surprise a later run. Returns `None` when there was no usable marker.
pub fn take_valid(data_dir: &Path, current_version: &str) -> Option<ValidMarker> {
    let path = path(data_dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => return None,
    };
    let Ok(file) = serde_json::from_slice::<MarkerFile>(&bytes) else {
        let _ = std::fs::remove_file(&path);
        return None;
    };
    let _ = std::fs::remove_file(&path);
    if file.schema != SCHEMA {
        return None;
    }
    if norm(&file.version) != norm(current_version) {
        // The update did not take, or the old version was started by hand:
        // the page keeps the saved settings instead.
        return None;
    }
    let age = now_unix().saturating_sub(file.created_unix);
    if !(0..MAX_AGE_SECS).contains(&age) {
        return None;
    }
    if file.port == 0 {
        return None;
    }
    Some(ValidMarker {
        port: file.port,
        tls: file.tls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guard and the path together: the guard removes the folder when
    /// the test drops it, panics included.
    fn temp_dir(name: &str) -> (crate::testdirs::TempDirGuard, PathBuf) {
        let temp_guard = crate::testdirs::TempDirGuard::new(&format!("update-marker-{name}"));
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        (temp_guard, dir)
    }

    #[test]
    fn a_fresh_marker_is_taken_once_and_then_gone() {
        let (_keep, dir) = temp_dir("fresh");
        write(&dir, 8451, WebTlsMode::HttpsOnly, "v9.9.9").unwrap();
        assert!(path(&dir).exists());
        let taken = take_valid(&dir, "v9.9.9");
        assert_eq!(
            taken,
            Some(ValidMarker {
                port: 8451,
                tls: WebTlsMode::HttpsOnly
            })
        );
        assert!(!path(&dir).exists(), "the marker serves one run only");
        assert_eq!(take_valid(&dir, "v9.9.9"), None, "used once");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_broken_and_foreign_markers_are_deleted_and_ignored() {
        let (_keep, dir) = temp_dir("stale");
        // Stale: written more than half an hour ago.
        write(&dir, 8451, WebTlsMode::HttpsOnly, "v9.9.9").unwrap();
        let stale = MarkerFile {
            schema: SCHEMA,
            created_unix: now_unix() - MAX_AGE_SECS - 1,
            port: 8451,
            tls: WebTlsMode::HttpsOnly,
            version: "v9.9.9".into(),
        };
        std::fs::write(path(&dir), serde_json::to_vec(&stale).unwrap()).unwrap();
        assert_eq!(take_valid(&dir, "v9.9.9"), None);
        assert!(!path(&dir).exists(), "stale deleted");

        // Broken: not the marker's shape at all.
        std::fs::write(path(&dir), b"{ not json").unwrap();
        assert_eq!(take_valid(&dir, "v9.9.9"), None);
        assert!(!path(&dir).exists(), "broken deleted");

        // Foreign: a schema this build does not know.
        let foreign = MarkerFile {
            schema: SCHEMA + 1,
            created_unix: now_unix(),
            port: 8451,
            tls: WebTlsMode::HttpsOnly,
            version: "v9.9.9".into(),
        };
        std::fs::write(path(&dir), serde_json::to_vec(&foreign).unwrap()).unwrap();
        assert_eq!(take_valid(&dir, "v9.9.9"), None);
        assert!(!path(&dir).exists(), "foreign deleted");

        // Another version's marker (the update did not take): ignored, gone.
        write(&dir, 8451, WebTlsMode::HttpsOnly, "v9.9.9").unwrap();
        assert_eq!(take_valid(&dir, "v9.9.8"), None);
        assert!(!path(&dir).exists(), "other version deleted");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_marker_at_all_is_quiet() {
        let (_keep, dir) = temp_dir("none");
        assert_eq!(take_valid(&dir, "v9.9.9"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
