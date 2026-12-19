//! The per-shot Impact Vision extras the quality badge and the video
//! overlays read: stored beside the shot's clips as one small sidecar file,
//! written when the shot's RIFF zip is processed.
//!
//! The sidecar never holds anything sensitive — no serial, no device id, no
//! path — only the unit's own quality flags and (once the tracers land) the
//! per-frame detections, already mapped into the Impact Vision video's own
//! pixel space so a view never has to know the coordinate traps again.
//!
//! The file is optional everywhere: a shot without one — every shot saved
//! before this existed, every shot whose zip never arrived — simply shows no
//! badge flags and no overlays. Toggling the settings applies to saved
//! shots at once, because the data is drawn at display time and never burned
//! into the mp4.

use crate::shot_store::StoredShot;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The sidecar's file name in a shot's own folder (the ungrouped layout).
pub const SIDE_CAR_FILE: &str = "impact.json";
/// The sidecar's format version. A file of a newer version than this app
/// writes is not read: its meaning may have moved on.
pub const VERSION: u32 = 1;

fn default_version() -> u32 {
    VERSION
}

/// The three display toggles, as the replay player takes them: every window
/// that shows a shot's videos folds the settings into this before drawing,
/// so the player never reads the settings itself. All off means exactly what
/// the app showed before the overlays existed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Toggles {
    /// The shot quality badge over the videos.
    pub badge: bool,
    /// The ball tracer over the Impact Vision video.
    pub ball_tracer: bool,
    /// The clubhead contour and keypoints over the Impact Vision video.
    pub clubhead: bool,
}

/// One shot's Impact Vision extras, as the sidecar stores them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImpactOverlay {
    /// The sidecar format version ([`VERSION`]).
    #[serde(default = "default_version")]
    pub version: u32,
    /// The unit's `IsRadarInterfered` flag from the shot's `algoResult.json`:
    /// `true` is a clear warning the radar was interfered with. `None` is no
    /// flag either way — nothing is shown for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radar_interfered: Option<bool>,
    /// The unit's `isSpinConfident` flag: `false` is a clear warning the spin
    /// was not confident. `None` is no flag either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spin_confident: Option<bool>,
}

/// The sidecar's path for `stored`: beside its clips, named after the shot
/// in the grouped layout (where several shots share one folder) and `impact`
/// in a shot's own folder.
pub fn side_car_path(shots: &Path, stored: &StoredShot) -> PathBuf {
    let dir = stored.dir(shots);
    if stored.grouped {
        dir.join(format!("{}_impact.json", stored.id))
    } else {
        dir.join(SIDE_CAR_FILE)
    }
}

/// Read a shot's sidecar, if it has a readable one. A missing, damaged or
/// too-new file is `None`: the shot then shows no extras, never an error.
pub fn load(shots: &Path, stored: &StoredShot) -> Option<Arc<ImpactOverlay>> {
    let path = side_car_path(shots, stored);
    let data = std::fs::read(&path).ok()?;
    let overlay: ImpactOverlay = serde_json::from_slice(&data).ok()?;
    if overlay.version > VERSION {
        return None;
    }
    Some(Arc::new(overlay))
}

/// Write a shot's sidecar (temp file, then rename, so a half-written file
/// never carries the final name).
pub fn save(shots: &Path, stored: &StoredShot, overlay: &ImpactOverlay) -> Result<(), String> {
    let path = side_car_path(shots, stored);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let json =
        serde_json::to_vec_pretty(overlay).map_err(|e| format!("cannot serialize: {e}"))?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| SIDE_CAR_FILE.to_string());
    let temp = path.with_file_name(format!("{file_name}.part"));
    std::fs::write(&temp, &json).map_err(|e| format!("cannot write {}: {e}", temp.display()))?;
    std::fs::rename(&temp, &path).map_err(|e| format!("cannot rename into {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measurement::ShotRecord;
    use crate::testdirs::TempDirGuard;
    use std::time::UNIX_EPOCH;

    fn sample(grouped: bool) -> StoredShot {
        let at = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let mut shot = StoredShot::new(
            "shot-20261219-000000-1".to_string(),
            at,
            ShotRecord {
                shot_number: 1,
                ..Default::default()
            },
        );
        shot.grouped = grouped;
        if grouped {
            shot.session = "session-20261219-000000".to_string();
        }
        shot
    }

    #[test]
    fn the_side_car_sits_beside_the_clips_either_layout() {
        let dir = std::env::temp_dir();
        let grouped = sample(true);
        let path = side_car_path(&dir, &grouped);
        assert_eq!(
            path,
            dir.join("session-20261219-000000")
                .join("shot-20261219-000000-1_impact.json")
        );
        let alone = sample(false);
        assert_eq!(
            side_car_path(&dir, &alone),
            dir.join("shot-20261219-000000-1").join("impact.json")
        );
    }

    #[test]
    fn a_shot_without_a_side_car_loads_nothing() {
        let guard = TempDirGuard::new("overlay-missing");
        let shots = guard.path().join("shots");
        std::fs::create_dir_all(shots.join("shot-20261219-000000-1")).unwrap();
        let stored = sample(false);
        assert!(load(&shots, &stored).is_none());
    }

    #[test]
    fn a_damaged_or_too_new_side_car_loads_nothing() {
        let guard = TempDirGuard::new("overlay-damaged");
        let shots = guard.path().join("shots");
        let stored = sample(false);
        let path = side_car_path(&shots, &stored);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"not json at all").unwrap();
        assert!(load(&shots, &stored).is_none());
        std::fs::write(&path, br#"{"version": 99}"#).unwrap();
        assert!(load(&shots, &stored).is_none());
    }

    #[test]
    fn save_and_load_round_trip() {
        let guard = TempDirGuard::new("overlay-roundtrip");
        let shots = guard.path().join("shots");
        let stored = sample(true);
        let overlay = ImpactOverlay {
            version: VERSION,
            radar_interfered: Some(true),
            spin_confident: Some(false),
        };
        save(&shots, &stored, &overlay).unwrap();
        let loaded = load(&shots, &stored).expect("loaded");
        assert_eq!(*loaded, overlay);
        // The temp file is gone: only the side car remains.
        let dir = stored.dir(&shots);
        let parts: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".part"))
            .collect();
        assert!(parts.is_empty(), "{parts:?}");
    }

    #[test]
    fn an_old_side_car_without_the_keys_reads_as_no_flags() {
        let guard = TempDirGuard::new("overlay-old");
        let shots = guard.path().join("shots");
        let stored = sample(false);
        let path = side_car_path(&shots, &stored);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, br#"{"version": 1}"#).unwrap();
        let loaded = load(&shots, &stored).expect("loaded");
        assert_eq!(loaded.radar_interfered, None);
        assert_eq!(loaded.spin_confident, None);
    }
}
