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
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The sidecar's file name in a shot's own folder (the ungrouped layout).
pub const SIDE_CAR_FILE: &str = "impact.json";
/// The sidecar's format version. A file of a newer version than this app
/// writes is not read: its meaning may have moved on.
pub const VERSION: u32 = 1;

/// The GS camera's frame size the detections and the contour live in.
pub const GS_WIDTH: f32 = 640.0;
pub const GS_HEIGHT: f32 = 480.0;
/// The Impact Vision video's own size: the GS frames after the generation
/// command's `transpose=3`, which maps a source pixel `(x, y)` to
/// `(479 − y, 639 − x)` — the anti-transpose, verified against generated
/// clips and the unit's detections on real frames (the bright ball sits at
/// the mapped position within a few pixels in every frame checked).
pub const VIDEO_WIDTH: f32 = 480.0;
pub const VIDEO_HEIGHT: f32 = 640.0;

/// A GS detection in the camera's mirrored logical space, mapped into the
/// Impact Vision video's pixel space.
///
/// The unit's ball and club detections are mirrored against the PNG
/// (`image_x = 639 − x`, the y unchanged); the video then turns the frame
/// with `transpose=3`. The two steps together leave `v = x` and
/// `u = 479 − y` — verified on real frames, not assumed.
pub fn logical_to_video(x: f64, y: f64) -> [f32; 2] {
    [GS_HEIGHT - 1.0 - y as f32, x as f32]
}

/// A point in the GS camera's true image space — the clubhead contour —
/// mapped into the Impact Vision video's pixel space. The contour is **not**
/// mirrored; mixing the two spaces is the main coordinate trap.
pub fn image_to_video(x: f64, y: f64) -> [f32; 2] {
    [GS_HEIGHT - 1.0 - y as f32, GS_WIDTH - 1.0 - x as f32]
}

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

/// One Impact Vision frame's detections, in the video's own pixel space.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OverlayFrame {
    /// The video frame index: the position of the shot's zip frame in the
    /// sorted frame list the Impact Vision video was assembled from — the
    /// very order [`crate::launch_monitor::mlm2pro::riff`] renamed them to.
    pub frame: u32,
    /// The ball detection, when the unit saw the ball in this frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ball: Option<BallDot>,
    /// The clubhead pose, when the unit saw the club in this frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub club: Option<ClubPose>,
}

/// The ball in one frame: centre and apparent radius, video pixels. The
/// radius is the detector's own: it shrinks as the ball recedes (radius
/// encodes distance — the research record has the formula; nothing here
/// needs it).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BallDot {
    pub u: f32,
    pub v: f32,
    pub r: f32,
}

/// The clubhead pose in one frame: the three keypoints and the contour,
/// all in the video's pixel space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClubPose {
    /// The head centre; `None` when the detector did not see it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<[f32; 2]>,
    /// The toe keypoint; `None` when the detector did not see it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toe: Option<[f32; 2]>,
    /// The shaft-head joint keypoint; `None` when the detector did not see
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joint: Option<[f32; 2]>,
    /// The head contour: the unit's fifty points in order, closed. It is
    /// the one detection in true image space, mapped as such.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contour: Vec<[f32; 2]>,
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
    /// The per-frame ball detections, in video frame order. Empty for a
    /// sidecar written before the tracer existed, or a zip whose detections
    /// could not be read: the shot then shows no trail.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<OverlayFrame>,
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
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let json = serde_json::to_vec_pretty(overlay).map_err(|e| format!("cannot serialize: {e}"))?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| SIDE_CAR_FILE.to_string());
    let temp = path.with_file_name(format!("{file_name}.part"));
    std::fs::write(&temp, &json).map_err(|e| format!("cannot write {}: {e}", temp.display()))?;
    std::fs::rename(&temp, &path)
        .map_err(|e| format!("cannot rename into {}: {e}", path.display()))?;
    Ok(())
}

// -- painting -----------------------------------------------------------------

/// The ball trail's colours: bright green over the dark GS frames, the hue
/// the research record's verified example drawings use.
const BALL_COLOR: egui::Color32 = egui::Color32::from_rgb(0x45, 0xE0, 0x7A);
/// The trail line: the same green, see-through enough to read as a path.
fn trail_color() -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(0x45, 0xE0, 0x7A, 150)
}
/// The clubhead contour: magenta, as in the verified example drawings.
const CONTOUR_COLOR: egui::Color32 = egui::Color32::from_rgb(0xE8, 0x6C, 0xE8);
/// The head centre: red.
const HEAD_COLOR: egui::Color32 = egui::Color32::from_rgb(0xFF, 0x5A, 0x5A);
/// The toe keypoint: the app's GS ring amber.
const TOE_COLOR: egui::Color32 = egui::Color32::from_rgb(0xFC, 0xD3, 0x4D);
/// The shaft-head joint: cyan.
const JOINT_COLOR: egui::Color32 = egui::Color32::from_rgb(0x67, 0xE8, 0xF0);

/// Paint one tile's overlays at the frame the tile shows: the ball's
/// detected positions up to the playhead as circles with a crosshair, joined
/// by a thin trail that grows with playback, scrubbing and stepping; and the
/// clubhead's contour and keypoints at the playhead's very frame.
///
/// `rect` is the tile's picture rect (the video letterboxed inside it),
/// `overlay` the shot's sidecar data — its coordinates are already in the
/// video's pixel space — and `frame` the clip frame index at the playhead.
/// Draws nothing when a toggle is off or the shot carries no data.
pub fn draw_tile(
    painter: &egui::Painter,
    rect: egui::Rect,
    overlay: &ImpactOverlay,
    frame: usize,
    toggles: Toggles,
) {
    // The two switches are independent: draw nothing only when both are off, so
    // the clubhead still shows with the ball tracer off (and vice versa).
    if !toggles.ball_tracer && !toggles.clubhead {
        return;
    }
    // The video's aspect is held by the letterbox, so both axes give the
    // same scale; the smaller of the two is the guard against a degenerate
    // rect. A rect with no picture has no overlay to draw.
    let scale = (rect.width() / VIDEO_WIDTH).min(rect.height() / VIDEO_HEIGHT);
    if !(scale.is_finite() && scale > 0.0) || rect.height() <= 0.0 {
        return;
    }
    let at = |u: f32, v: f32| egui::pos2(rect.min.x + u * scale, rect.min.y + v * scale);
    if toggles.ball_tracer {
        // The detections up to the playhead: the trail grows with it. The frames
        // are stored in order, so this is a prefix.
        let visible: Vec<&OverlayFrame> = overlay
            .frames
            .iter()
            .filter(|f| (f.frame as usize) <= frame)
            .collect();
        let pts: Vec<egui::Pos2> = visible
            .iter()
            .filter_map(|f| f.ball)
            .map(|b| at(b.u, b.v))
            .collect();
        if pts.len() > 1 {
            painter.add(egui::Shape::line(
                pts,
                egui::Stroke::new((1.5 * scale).clamp(1.0, 2.5), trail_color()),
            ));
        }
        let stroke = egui::Stroke::new((2.0 * scale).clamp(1.0, 3.0), BALL_COLOR);
        for f in &visible {
            let Some(b) = f.ball else { continue };
            let c = at(b.u, b.v);
            let r = (b.r * scale).max(2.0);
            painter.circle_stroke(c, r, stroke);
            // The crosshair arms mark the exact centre inside the circle.
            let arm = (r * 0.5).max(2.0);
            painter.line_segment(
                [c + egui::vec2(-arm, 0.0), c + egui::vec2(arm, 0.0)],
                stroke,
            );
            painter.line_segment(
                [c + egui::vec2(0.0, -arm), c + egui::vec2(0.0, arm)],
                stroke,
            );
        }
    }
    if toggles.clubhead {
        // The clubhead pose of the frame at the playhead: the contour and
        // the keypoints of that very frame — a pose, not a trail.
        if let Some(f) = overlay.frames.iter().find(|f| (f.frame as usize) == frame) {
            if let Some(club) = &f.club {
                let at_p = |p: [f32; 2]| at(p[0], p[1]);
                if club.contour.len() > 2 {
                    let mut pts: Vec<egui::Pos2> = club.contour.iter().map(|p| at_p(*p)).collect();
                    pts.push(pts[0]); // closed
                    painter.add(egui::Shape::line(
                        pts,
                        egui::Stroke::new((2.0 * scale).clamp(1.0, 3.0), CONTOUR_COLOR),
                    ));
                }
                // The head reaches the toe and the joint, as the unit sees
                // the club's geometry.
                let line = |a: [f32; 2], b: [f32; 2], color: egui::Color32| {
                    painter.line_segment(
                        [at_p(a), at_p(b)],
                        egui::Stroke::new((1.5 * scale).clamp(1.0, 2.5), color),
                    );
                };
                if let (Some(h), Some(t)) = (club.head, club.toe) {
                    line(h, t, TOE_COLOR);
                }
                if let (Some(h), Some(j)) = (club.head, club.joint) {
                    line(h, j, JOINT_COLOR);
                }
                let dot_r = (3.0 * scale).clamp(2.0, 5.0);
                for (p, color) in [
                    (club.head, HEAD_COLOR),
                    (club.toe, TOE_COLOR),
                    (club.joint, JOINT_COLOR),
                ]
                .into_iter()
                .filter_map(|(p, color)| p.map(|p| (p, color)))
                {
                    painter.circle_filled(at_p(p), dot_r, color);
                }
            }
        }
    }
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
            frames: Vec::new(),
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
        assert!(loaded.frames.is_empty());
    }

    /// The two mappings, pinned to the values measured on the real clips:
    /// the frame-0 ball of RIFF_18_12_2026_23_10_31 sits at logical
    /// (494.5, 236.5) and its bright blob was found at video (242, 495);
    /// the marker test put image (10, 20) at video (459, 629).
    #[test]
    fn the_mappings_match_the_pixels() {
        // Mirrored logical -> video: u = 479 - y, v = x.
        let [u, v] = logical_to_video(494.5, 236.5);
        assert!(
            (u - 242.5).abs() < 0.01 && (v - 494.5).abs() < 0.01,
            "{u}, {v}"
        );
        // True image -> video: u = 479 - y, v = 639 - x.
        let [u, v] = image_to_video(10.0, 20.0);
        assert!(
            (u - 459.0).abs() < 0.01 && (v - 629.0).abs() < 0.01,
            "{u}, {v}"
        );
        // Every mapped corner of a full GS frame stays inside the video.
        for (x, y) in [(0.0, 0.0), (639.0, 0.0), (0.0, 479.0), (639.0, 479.0)] {
            for [u, v] in [logical_to_video(x, y), image_to_video(x, y)] {
                assert!(
                    (0.0..=VIDEO_WIDTH).contains(&u) && (0.0..=VIDEO_HEIGHT).contains(&v),
                    "({x}, {y}) -> ({u}, {v})"
                );
            }
        }
    }

    #[test]
    fn the_frames_ride_the_side_car_and_an_old_file_reads_without_them() {
        let guard = TempDirGuard::new("overlay-frames");
        let shots = guard.path().join("shots");
        let stored = sample(false);
        let overlay = ImpactOverlay {
            version: VERSION,
            radar_interfered: None,
            spin_confident: None,
            frames: vec![
                OverlayFrame {
                    frame: 0,
                    ball: Some(BallDot {
                        u: 242.5,
                        v: 494.5,
                        r: 25.0,
                    }),
                    club: None,
                },
                OverlayFrame {
                    frame: 11,
                    ball: Some(BallDot {
                        u: 240.0,
                        v: 435.0,
                        r: 25.0,
                    }),
                    club: None,
                },
            ],
        };
        save(&shots, &stored, &overlay).unwrap();
        let loaded = load(&shots, &stored).expect("loaded");
        assert_eq!(loaded.frames, overlay.frames);
        // The frames are stored in the video's space: no mirror, no turn
        // left for a view to do.
        assert!(loaded
            .frames
            .iter()
            .all(|f| f.ball.is_none_or(|b| b.u.is_finite() && b.v.is_finite())));
    }

    #[test]
    fn the_club_pose_rides_the_side_car() {
        let guard = TempDirGuard::new("overlay-club");
        let shots = guard.path().join("shots");
        let stored = sample(false);
        let overlay = ImpactOverlay {
            version: VERSION,
            radar_interfered: None,
            spin_confident: None,
            frames: vec![OverlayFrame {
                frame: 9,
                ball: None,
                club: Some(ClubPose {
                    head: Some([159.8, 224.4]),
                    toe: Some([203.5, 260.1]),
                    joint: None,
                    contour: vec![[117.0, 224.0], [118.0, 225.0], [119.0, 224.0]],
                }),
            }],
        };
        save(&shots, &stored, &overlay).unwrap();
        let loaded = load(&shots, &stored).expect("loaded");
        assert_eq!(loaded.frames, overlay.frames);
        let club = loaded.frames[0].club.as_ref().expect("club");
        assert_eq!(club.head, Some([159.8, 224.4]));
        assert_eq!(club.joint, None);
        assert_eq!(club.contour.len(), 3);
    }

    /// Drawing survives every toggle and data combination — no panics on a
    /// missing side car, a playhead past the last detection, a degenerate
    /// rect — and draws nothing at all when the toggle is off.
    #[test]
    fn draw_tile_survives_every_toggle_and_data_combination() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let with_dots = ImpactOverlay {
            version: VERSION,
            radar_interfered: None,
            spin_confident: None,
            frames: vec![
                OverlayFrame {
                    frame: 0,
                    ball: Some(BallDot {
                        u: 242.5,
                        v: 494.5,
                        r: 25.0,
                    }),
                    club: None,
                },
                OverlayFrame {
                    frame: 11,
                    ball: Some(BallDot {
                        u: 240.0,
                        v: 435.0,
                        r: 25.0,
                    }),
                    club: Some(ClubPose {
                        head: Some([159.8, 224.4]),
                        toe: Some([203.5, 260.1]),
                        joint: Some([170.0, 230.0]),
                        contour: vec![
                            [117.0, 224.0],
                            [160.0, 260.0],
                            [210.0, 224.0],
                            [160.0, 190.0],
                        ],
                    }),
                },
            ],
        };
        let empty = ImpactOverlay::default();
        let rect = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(240.0, 320.0));
        let degenerate = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(0.0, 0.0));
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let painter = ui.painter();
                for toggles in [
                    Toggles::default(),
                    Toggles {
                        badge: true,
                        ball_tracer: true,
                        clubhead: false,
                    },
                    Toggles {
                        badge: false,
                        ball_tracer: false,
                        clubhead: true,
                    },
                    Toggles {
                        badge: true,
                        ball_tracer: true,
                        clubhead: true,
                    },
                ] {
                    for overlay in [&empty, &with_dots] {
                        for frame in [0usize, 5, 11, 30] {
                            draw_tile(painter, rect, overlay, frame, toggles);
                            draw_tile(painter, degenerate, overlay, frame, toggles);
                        }
                    }
                }
            });
        });
    }

    /// C2-4: the two switches are independent, so the clubhead must draw with the
    /// ball tracer off. The old code returned early on the tracer being off and
    /// the clubhead block sat inside that return, so nothing drew at all.
    #[test]
    fn the_clubhead_draws_with_the_ball_tracer_off() {
        let overlay = ImpactOverlay {
            version: VERSION,
            radar_interfered: None,
            spin_confident: None,
            frames: vec![OverlayFrame {
                frame: 11,
                ball: Some(BallDot {
                    u: 240.0,
                    v: 435.0,
                    r: 25.0,
                }),
                club: Some(ClubPose {
                    head: Some([159.8, 224.4]),
                    toe: Some([203.5, 260.1]),
                    joint: Some([170.0, 230.0]),
                    contour: vec![
                        [117.0, 224.0],
                        [160.0, 260.0],
                        [210.0, 224.0],
                        [160.0, 190.0],
                    ],
                }),
            }],
        };
        let rect = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(240.0, 320.0));
        // The shapes a run paints, baseline included: the comparison is what
        // matters, not the panel's own background.
        let shape_count = |toggles: Toggles| -> usize {
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    draw_tile(ui.painter(), rect, &overlay, 11, toggles);
                });
            })
            .shapes
            .len()
        };
        let both_off = shape_count(Toggles {
            badge: false,
            ball_tracer: false,
            clubhead: false,
        });
        let tracer_only = shape_count(Toggles {
            badge: false,
            ball_tracer: true,
            clubhead: false,
        });
        let clubhead_only = shape_count(Toggles {
            badge: false,
            ball_tracer: false,
            clubhead: true,
        });
        assert!(tracer_only > both_off, "the ball tracer draws");
        assert!(
            clubhead_only > both_off,
            "the clubhead draws with the ball tracer off"
        );
    }
}
