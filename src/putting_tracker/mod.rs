//! Clean-room native Rust webcam putting tracker.
//!
//! Pure-Rust HSV blob detection + putt state machine over a `nokhwa` camera
//! stream. Runs on its own background thread; the egui putting window polls
//! [`NativePuttingTracker::snapshot`] each frame. Detected putts are delivered
//! through a callback to [`crate::putting::PuttingManager::submit_native_putt`].

pub mod ball_match;
mod balls;
pub mod calib;
mod camera;
mod capture;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod controls;
mod dshow;
pub mod eval;
pub mod record;
mod replay;
pub mod replay_frames;
#[cfg(test)]
mod simulated_putts;
mod state_machine;
mod vision;

pub use balls::suggested_radius;
#[allow(unused_imports)]
pub use camera::{
    NativePuttingTracker, PuttClip, PuttShot, ReplayCallback, ShotCallback, TrackerSnapshot,
};
pub(crate) use capture::shrink_rgba_to;
pub use capture::{choose_mode, CameraMode};
#[cfg(test)]
pub(crate) use controls::kiyo_controls;
pub use controls::{
    CameraControl, CameraControls, ControlKind, ControlState, ControlValues, AUTO_EXPOSURE,
    EXPOSURE_MANUAL,
};
#[allow(unused_imports)]
pub use state_machine::{PuttResult, PuttTrackerState, TrackerState};
#[allow(unused_imports)]
pub use vision::{detect_ball, rgb_to_hsv_opencv, DetectedBall, IgnoredBall};

use serde::{Deserialize, Serialize};

/// OpenCV-compatible HSV ranges (H: 0..180, S: 0..255, V: 0..255) as (min, max).
pub type HsvRange = ([u8; 3], [u8; 3]);

/// The built-in ball colors.
pub fn preset_names() -> &'static [&'static str] {
    &[
        "yellow", "yellow2", "orange", "orange2", "orange3", "orange4", "green", "green2", "red",
        "white", "white2",
    ]
}

/// Maps a preset name to an OpenCV HSV (min, max) pair. Unknown names fall
/// back to the `yellow` preset.
pub fn preset_hsv_range(name: &str) -> HsvRange {
    match name.to_lowercase().as_str() {
        "yellow" => ([22, 120, 120], [38, 255, 255]),
        "yellow2" => ([18, 80, 80], [45, 255, 255]),
        "orange" => ([5, 120, 120], [22, 255, 255]),
        "orange2" => ([3, 100, 100], [25, 255, 255]),
        "orange3" => ([0, 140, 140], [18, 255, 255]),
        "orange4" => ([8, 90, 90], [30, 255, 255]),
        "green" => ([40, 80, 60], [90, 255, 255]),
        "green2" => ([35, 60, 40], [100, 255, 255]),
        // Red wraps around 0/180 in OpenCV hue space (min_h > max_h).
        "red" => ([170, 110, 70], [10, 255, 255]),
        "white" => ([0, 0, 150], [180, 70, 255]),
        "white2" => ([0, 0, 110], [180, 90, 255]),
        _ => ([22, 120, 120], [38, 255, 255]),
    }
}

/// How much the video of a putt is compressed. Its size and frame rate are the
/// camera's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PuttingReplayQuality {
    Low,
    Medium,
    #[default]
    High,
    VeryHigh,
    Max,
}

impl PuttingReplayQuality {
    pub const ALL: [Self; 5] = [
        Self::Low,
        Self::Medium,
        Self::High,
        Self::VeryHigh,
        Self::Max,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::VeryHigh => "Very High",
            Self::Max => "Max",
        }
    }

    /// x264 constant rate factor (lower is better).
    pub fn crf(self) -> u32 {
        match self {
            Self::Low => 26,
            Self::Medium => 22,
            Self::High => 18,
            Self::VeryHigh => 14,
            Self::Max => 10,
        }
    }

    /// Roughly how many megabytes one putt takes in `mode`, from and to. Depends
    /// a lot on the picture: grainy carpets need the most.
    pub fn estimated_megabytes(self, mode: CameraMode) -> (f64, f64) {
        const CLIP_SECS: f64 = 2.6;
        // Measured at 640x480, 25 fps and CRF 18 over carpet. Six steps of CRF
        // halve the size, and larger or faster pictures compress better.
        const BITS_PER_PIXEL: f64 = 0.94;
        let pixels = mode.width as f64 * mode.height as f64;
        let quality = ((18.0 - self.crf() as f64) / 6.0).exp2();
        let denser = (pixels / (640.0 * 480.0)).max(1.0).powf(-0.25);
        let faster = (mode.fps as f64 / 25.0).max(1.0).powf(-0.25);
        let bits = BITS_PER_PIXEL * quality * denser * faster * pixels * mode.fps as f64;
        let megabytes = bits * CLIP_SECS / 8e6;
        (megabytes * 0.3, megabytes * 1.2)
    }
}

/// Which Windows camera API opens the camera. Other systems have one API, and
/// the choice does nothing there.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CameraBackend {
    /// Media Foundation, or DirectShow when the camera needs it for the rate.
    #[default]
    Auto,
    MediaFoundation,
    DirectShow,
}

impl CameraBackend {
    pub const ALL: [Self; 3] = [Self::Auto, Self::MediaFoundation, Self::DirectShow];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::MediaFoundation => "Media Foundation",
            Self::DirectShow => "DirectShow",
        }
    }
}

/// The kind of video format the camera sends.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CameraFormat {
    /// MJPEG when the camera offers it (as before).
    #[default]
    Auto,
    Mjpeg,
    Uncompressed,
}

impl CameraFormat {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Mjpeg, Self::Uncompressed];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::Mjpeg => "MJPEG",
            Self::Uncompressed => "Uncompressed",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct NativePuttingConfig {
    pub camera_index: u32,
    /// Resolution of the camera and the replays, 0 for automatic.
    pub camera_width: u32,
    pub camera_height: u32,
    /// Frame rate of the camera and the replays: 0 for automatic,
    /// [`UNLIMITED_FPS`] for the highest rate the camera offers, else exactly
    /// that rate.
    pub camera_fps: u32,
    /// The camera API (Windows) and the video format to ask for.
    pub camera_backend: CameraBackend,
    pub camera_format: CameraFormat,
    /// Process at most [`Self::processing_fps_limit`] frames a second, however
    /// fast the camera runs. Does not change the camera.
    pub limit_processing_fps: bool,
    /// The limit, kept while the switch is off. Read through
    /// [`Self::processing_limit`].
    pub processing_fps_limit: u32,
    /// Keep the camera from slowing down in low light.
    pub keep_frame_rate: bool,
    /// Picture settings of each camera, by its [`ControlState::identity`].
    pub camera_profiles: std::collections::BTreeMap<String, ControlValues>,
    /// Name of the ball that was chosen last. The values below may have been
    /// changed since, see [`Self::is_custom_ball`].
    pub color_preset: String,
    /// The user's own balls.
    pub my_balls: Vec<balls::Ball>,
    pub hsv_min: [u8; 3],
    pub hsv_max: [u8; 3],
    pub min_radius_px: f32,
    pub max_radius_px: f32,
    /// Start zone x bounds as fractions of frame width (where the ball rests).
    pub start_zone_x_min: f32,
    pub start_zone_x_max: f32,
    /// Track zone x bounds as fractions of frame width (where the putt travels).
    pub track_zone_x_min: f32,
    pub track_zone_x_max: f32,
    /// Vertical band of interest as fractions of frame height.
    pub roi_y_min: f32,
    pub roi_y_max: f32,
    pub direction_right_to_left: bool,
    pub flip_hla: bool,
    /// `0.0` = auto-calibrate from detected ball radius (golf ball diameter),
    /// `> 0.0` = manual pixels-per-meter.
    pub pixels_per_meter: f32,
    pub speed_multiplier: f32,
    pub show_mask: bool,
    pub send_without_pt_club: bool,
    /// Save a video clip of every putt with the shot.
    pub save_replays: bool,
    pub replay_quality: PuttingReplayQuality,
}

impl Default for NativePuttingConfig {
    fn default() -> Self {
        let (hsv_min, hsv_max) = preset_hsv_range("yellow");
        Self {
            camera_index: 0,
            camera_width: 0,
            camera_height: 0,
            camera_fps: 0,
            camera_backend: CameraBackend::Auto,
            camera_format: CameraFormat::Auto,
            limit_processing_fps: false,
            processing_fps_limit: DEFAULT_PROCESSING_FPS,
            keep_frame_rate: false,
            camera_profiles: Default::default(),
            color_preset: "yellow".to_string(),
            my_balls: Vec::new(),
            hsv_min,
            hsv_max,
            min_radius_px: 8.0,
            max_radius_px: 60.0,
            start_zone_x_min: 0.70,
            start_zone_x_max: 0.92,
            track_zone_x_min: 0.08,
            track_zone_x_max: 0.70,
            roi_y_min: 0.15,
            roi_y_max: 0.85,
            direction_right_to_left: true,
            flip_hla: false,
            pixels_per_meter: 0.0,
            speed_multiplier: 1.0,
            show_mask: false,
            send_without_pt_club: false,
            save_replays: true,
            replay_quality: PuttingReplayQuality::High,
        }
    }
}

/// The `camera_fps` value for "Unlimited": the highest rate the camera offers
/// at the chosen size. Old settings files never hold it.
pub const UNLIMITED_FPS: u32 = u32::MAX;
/// Range of the processing limit, in frames per second.
pub const PROCESSING_FPS_RANGE: std::ops::RangeInclusive<u32> = 30..=240;
pub const DEFAULT_PROCESSING_FPS: u32 = 60;

impl NativePuttingConfig {
    /// The most frames a second to process, `None` when not limited. A stored
    /// value outside [`PROCESSING_FPS_RANGE`] counts as the nearest end.
    pub fn processing_limit(&self) -> Option<u32> {
        self.limit_processing_fps.then(|| {
            self.processing_fps_limit
                .clamp(*PROCESSING_FPS_RANGE.start(), *PROCESSING_FPS_RANGE.end())
        })
    }

    /// The speed multiplier the built-in tracker actually uses: **1.0 while a
    /// Pureplay simulator is active** — there the measured speed is the one
    /// that goes out and the putt counts as measured — and the user's saved
    /// value otherwise. The saved value is never overwritten by the lock; it
    /// comes back for every other simulator. One helper for both the tracker
    /// (state_machine.rs) and the settings UI.
    pub fn effective_speed_multiplier(&self, pureplay_active: bool) -> f32 {
        if pureplay_active {
            1.0
        } else {
            self.speed_multiplier
        }
    }

    /// Everything the camera has to be reopened for.
    fn camera_settings(&self) -> (u32, u32, u32, u32, bool, CameraBackend, CameraFormat) {
        (
            self.camera_index,
            self.camera_width,
            self.camera_height,
            self.camera_fps,
            self.keep_frame_rate,
            self.camera_backend,
            self.camera_format,
        )
    }

    /// Sets the putt direction, mirroring the start and track zones across the
    /// frame when it changes.
    pub fn set_direction_right_to_left(&mut self, right_to_left: bool) {
        if self.direction_right_to_left == right_to_left {
            return;
        }
        self.direction_right_to_left = right_to_left;
        let mirror =
            |min: f32, max: f32| ((1.0 - max).clamp(0.0, 1.0), (1.0 - min).clamp(0.0, 1.0));
        (self.start_zone_x_min, self.start_zone_x_max) =
            mirror(self.start_zone_x_min, self.start_zone_x_max);
        (self.track_zone_x_min, self.track_zone_x_max) =
            mirror(self.track_zone_x_min, self.track_zone_x_max);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_processing_limit_loads_leniently_and_round_trips() {
        let old: NativePuttingConfig = serde_json::from_str(r#"{"camera_fps": 60}"#).unwrap();
        assert_eq!(old.camera_fps, 60);
        assert!(!old.limit_processing_fps);
        assert_eq!(old.processing_fps_limit, DEFAULT_PROCESSING_FPS);
        assert_eq!(old.processing_limit(), None);

        let mut cfg = NativePuttingConfig {
            camera_fps: UNLIMITED_FPS,
            limit_processing_fps: true,
            processing_fps_limit: 90,
            ..Default::default()
        };
        let back: NativePuttingConfig =
            serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
        assert_eq!(back.processing_limit(), Some(90));
        cfg.processing_fps_limit = 5;
        assert_eq!(cfg.processing_limit(), Some(30));
        cfg.processing_fps_limit = 9000;
        assert_eq!(cfg.processing_limit(), Some(240));
        // Switched off, the value stays and nothing is limited.
        cfg.limit_processing_fps = false;
        assert_eq!(cfg.processing_fps_limit, 9000);
        assert_eq!(cfg.processing_limit(), None);
        // The limit never reopens the camera.
        let before = cfg.camera_settings();
        cfg.limit_processing_fps = true;
        cfg.processing_fps_limit = 45;
        assert_eq!(cfg.camera_settings(), before);
    }

    #[test]
    fn backend_and_format_default_to_automatic_and_round_trip() {
        let old: NativePuttingConfig = serde_json::from_str(r#"{"camera_fps": 60}"#).unwrap();
        assert_eq!(old.camera_backend, CameraBackend::Auto);
        assert_eq!(old.camera_format, CameraFormat::Auto);
        for backend in CameraBackend::ALL {
            for format in CameraFormat::ALL {
                let cfg = NativePuttingConfig {
                    camera_backend: backend,
                    camera_format: format,
                    ..Default::default()
                };
                let back: NativePuttingConfig =
                    serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
                assert_eq!(back, cfg);
            }
        }
        assert_eq!(CameraBackend::MediaFoundation.label(), "Media Foundation");
        assert_eq!(CameraFormat::Uncompressed.label(), "Uncompressed");
    }

    #[test]
    fn changing_backend_or_format_reopens_the_camera() {
        let base = NativePuttingConfig::default();
        let backend = NativePuttingConfig {
            camera_backend: CameraBackend::DirectShow,
            ..base.clone()
        };
        let format = NativePuttingConfig {
            camera_format: CameraFormat::Mjpeg,
            ..base.clone()
        };
        assert_ne!(base.camera_settings(), backend.camera_settings());
        assert_ne!(base.camera_settings(), format.camera_settings());
    }

    #[test]
    fn preset_ranges_resolve() {
        for name in preset_names() {
            let (min, max) = preset_hsv_range(name);
            assert!(min[0] <= 180 && max[0] <= 180, "bad hue for {name}");
        }
        assert_eq!(preset_hsv_range("yellow"), ([22, 120, 120], [38, 255, 255]));
        assert_eq!(preset_hsv_range("red"), ([170, 110, 70], [10, 255, 255]));
        // Unknown falls back to yellow.
        assert_eq!(preset_hsv_range("nope"), ([22, 120, 120], [38, 255, 255]));
    }

    #[test]
    fn config_serializes_with_defaults() {
        let json = serde_json::to_string(&NativePuttingConfig::default()).unwrap();
        let back: NativePuttingConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.camera_index, 0);
        // Missing fields fall back to defaults.
        let partial: NativePuttingConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(partial.color_preset, "yellow");
        assert!((partial.min_radius_px - 8.0).abs() < 1e-6);
        assert!(partial.direction_right_to_left);
    }

    fn assert_zones(cfg: &NativePuttingConfig, start: (f32, f32), track: (f32, f32)) {
        for (got, want) in [
            (cfg.start_zone_x_min, start.0),
            (cfg.start_zone_x_max, start.1),
            (cfg.track_zone_x_min, track.0),
            (cfg.track_zone_x_max, track.1),
        ] {
            assert!((got - want).abs() < 1e-6, "got {got}, want {want}");
        }
    }

    #[test]
    fn direction_change_mirrors_default_zones_round_trip() {
        let mut cfg = NativePuttingConfig::default();
        cfg.set_direction_right_to_left(true);
        assert_zones(&cfg, (0.70, 0.92), (0.08, 0.70));
        cfg.set_direction_right_to_left(false);
        assert!(!cfg.direction_right_to_left);
        assert_zones(&cfg, (0.08, 0.30), (0.30, 0.92));
        cfg.set_direction_right_to_left(true);
        assert_zones(&cfg, (0.70, 0.92), (0.08, 0.70));
    }

    #[test]
    fn direction_change_mirrors_custom_zones() {
        let mut cfg = NativePuttingConfig {
            start_zone_x_min: 0.55,
            start_zone_x_max: 1.0,
            track_zone_x_min: 0.0,
            track_zone_x_max: 0.6,
            ..NativePuttingConfig::default()
        };
        cfg.set_direction_right_to_left(false);
        assert_zones(&cfg, (0.0, 0.45), (0.4, 1.0));
    }
}
