//! The per-shot extras read out of the unit's RIFF zip: the numbers around
//! the headline stats — the exit velocity components, the unit's own impact
//! frame on the Impact Vision burst, the per-frame capture times, the ball
//! and clubhead detections, and the quality flags that explain a shot.
//!
//! Stored in the shot JSON as [`StoredShot::details`](crate::shot_store::
//! StoredShot::details): optional everywhere, so older files and shots
//! whose zip never arrived load as `None`.
//!
//! **Nothing identifying enters this struct** — no device id, no serial, no
//! path — and neither the factory calibration files nor the raw radar and
//! trace bulk arrays: the overlay side car ([`crate::impact_overlay`])
//! carries the video-space detections the replay overlays draw; this is the
//! compact record the Shot Details window and the impact alignment read.
//! A fixture hygiene test pins that no `deviceId`/`deviceSerial` ever
//! reaches a stored shot.
//!
//! **Units are the unit's own** (the zip's): speeds m/s, distances m,
//! angles degrees, spin rpm, frame counts on each camera's own scale,
//! timestamps microseconds. A view converts for display (mph / yd) exactly
//! like it does for the headline stats.

use serde::{Deserialize, Serialize};

/// The ball at exit and where it started: the zip-only half of the result
/// (the headline numbers ride 9044 and live in the shot record).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DetailsBall {
    /// m/s. Device coordinates: z downrange, y up, x lateral; the vector's
    /// length is the ball speed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vx: Option<f32>,
    /// m/s, y up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vy: Option<f32>,
    /// m/s, downrange.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vz: Option<f32>,
    /// The device's own chip-shot classification (varies independently of
    /// the club).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_chip_shot: Option<bool>,
    /// m. Device-to-ball distance at address; matches the ball's apparent
    /// radius within a few percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub golf_init_dist: Option<f32>,
    /// px, the GS camera's mirrored logical space (= the frame-0 ball
    /// detection; `image_x = 639 − x` against the PNG).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_ball_x: Option<f32>,
    /// px, mirrored logical space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_ball_y: Option<f32>,
    /// m: roll-start x, roll-start z, roll-end x, roll-end z — the landing
    /// point and the roll the shot ends with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roll_start_xz_end_xz: Option<[f32; 4]>,
    /// deg. The shot's small yaw reference offset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zero_launch_direction_angle: Option<f32>,
}

/// When the shot happened, on both cameras' scales: the anchor for lining
/// the Impact Vision clip up at the unit's own impact instant.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DetailsTiming {
    /// The sub-frame impact instant on the GS camera's burst — a frame
    /// index on the 240 fps scale the 30 Impact Vision frames come from
    /// (the clip plays them at [`IMPACT_VIDEO_FPS`](crate::
    /// launch_monitor::mlm2pro::riff::IMPACT_VIDEO_FPS), so the impact sits
    /// at `gs_impact_frame / IMPACT_VIDEO_FPS` seconds into the clip).
    /// Observed 4.00–11.03 over the 33-shot dataset; the app's fixed
    /// assumption for shots without one is 9.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gs_impact_frame: Option<f32>,
    /// fps. The GS camera's capture rate (240).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gs_fps: Option<f32>,
    /// fps. The RS (swing) camera's rate (40).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rs_fps: Option<f32>,
    /// Per-GS-frame capture times, microseconds from frame 0's own ts
    /// (nominal spacing 4.167 ms at 240 fps; the real jitter is the unit's).
    /// Empty when the zip's image data was unreadable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gs_frame_ts_us: Vec<i32>,
    /// The trace time origin: RS-video frame 120 in every checked shot
    /// (the impact is the next frame, which is what 9012 announces).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_starting_frame: Option<u32>,
    /// The last valid trace sample (25 ms steps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_last_index: Option<u32>,
    /// The frame the ball was last seen: 30 = the burst end, −1 = the
    /// detections stopped earlier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ball_lost_frame: Option<i32>,
    /// Microseconds from GS frame 0's ts: when the ball was lost on the
    /// burst's clock. `None` when the unit reported none (0 or absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ball_lost_ts_us: Option<i64>,
    /// The shot's pipeline, on the burst's clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<DetailsPipeline>,
}

/// The capture-to-save pipeline, microseconds from GS frame 0's ts
/// (negative = before the burst started). The same instants the wire and
/// the logs carry, on the zip's own clock.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DetailsPipeline {
    /// The GS camera started recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_gs_cam: Option<i64>,
    /// The capture began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_capture: Option<i64>,
    /// The capture ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_capture: Option<i64>,
    /// Radar processing began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radar_proc_start: Option<i64>,
    /// Radar processing ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radar_proc_done: Option<i64>,
    /// The shot was done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_time: Option<i64>,
    /// The results were fetched off the unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_fetch: Option<i64>,
}

/// One GS frame's ball detection, in the camera's mirrored logical space —
/// the raw record; the overlay side car carries the video-mapped copy the
/// replay draws. `r` is the detector's own: it shrinks as the ball recedes
/// (radius encodes distance).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DetailsBallDetection {
    /// The GS frame index (0-based, the burst's own order).
    pub frame: u32,
    /// px, mirrored logical space.
    pub x: f32,
    /// px, mirrored logical space.
    pub y: f32,
    /// px, the apparent radius.
    pub r: f32,
}

/// One GS frame's clubhead pose, compact: the frame, the time relative to
/// impact (negative = before), and the three keypoints in mirrored logical
/// space (`None` = the detector did not see that keypoint). The 50-point
/// contour stays out — it is bulk, and the overlay side car carries it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DetailsClubDetection {
    /// The GS frame index.
    pub frame: u32,
    /// s relative to impact.
    pub time_s: f32,
    /// px, head centre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_x: Option<f32>,
    /// px, head centre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_y: Option<f32>,
    /// px, toe keypoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toe_x: Option<f32>,
    /// px, toe keypoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toe_y: Option<f32>,
    /// px, shaft-head joint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joint_x: Option<f32>,
    /// px, shaft-head joint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joint_y: Option<f32>,
}

/// The cameras' exposure at the shot: the GS pair are the manual registers
/// (the PNG names repeat them), the RS pair the swing video's own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DetailsExposure {
    /// The GS camera's manual exposure register.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gs_exposure_manual: Option<u32>,
    /// The GS camera's manual gain register.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gs_gain_manual: Option<u32>,
    /// s. The RS camera's exposure time (1.5 ms typical).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rs_exposure_s: Option<f32>,
    /// The RS camera's gain (1.0 typical).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rs_gain: Option<f32>,
}

/// What the unit itself says about the shot's quality: the detections it
/// saw, the club fit's provenance, and the device's own state at the shot.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DetailsQuality {
    /// The ball detections, frame order, mirrored logical space.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gs_detections: Vec<DetailsBallDetection>,
    /// The clubhead poses, frame order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub club_detections: Vec<DetailsClubDetection>,
    /// The cameras' exposure at the shot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure: Option<DetailsExposure>,
    /// The GS club observations the club fit used (9046's own field; the
    /// app discards it on the wire, the zip keeps it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub club_data_num_gs_obs: Option<f32>,
    /// The club fit's projection error (9046's own field, likewise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub club_data_proj_error: Option<f32>,
    /// °C. The device's temperatures at the shot (the 2006 telemetry the
    /// app discards on the wire).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_temp_c: Option<f32>,
    /// °C.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_temp_c: Option<f32>,
    /// °C.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npu_temp_c: Option<f32>,
}

/// The shot's compact record from its RIFF zip — see the module docs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ShotDetails {
    /// The ball at exit and where it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ball: Option<DetailsBall>,
    /// When it happened, on both cameras' scales.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<DetailsTiming>,
    /// What the unit says about its own quality.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<DetailsQuality>,
}

impl ShotDetails {
    /// Whether nothing at all could be read out of the zip. An all-empty
    /// record is not stored: the shot reads as "no extra data" either way,
    /// and an empty object in the shot JSON would be noise.
    pub fn is_empty(&self) -> bool {
        let ball = self.ball.as_ref().is_none_or(|b| {
            b.vx.is_none()
                && b.vy.is_none()
                && b.vz.is_none()
                && b.is_chip_shot.is_none()
                && b.golf_init_dist.is_none()
                && b.init_ball_x.is_none()
                && b.init_ball_y.is_none()
                && b.roll_start_xz_end_xz.is_none()
                && b.zero_launch_direction_angle.is_none()
        });
        let timing = self.timing.as_ref().is_none_or(|t| {
            t.gs_impact_frame.is_none()
                && t.gs_fps.is_none()
                && t.rs_fps.is_none()
                && t.gs_frame_ts_us.is_empty()
                && t.trace_starting_frame.is_none()
                && t.trace_last_index.is_none()
                && t.ball_lost_frame.is_none()
                && t.ball_lost_ts_us.is_none()
                && t.pipeline.is_none()
        });
        let quality = self.quality.as_ref().is_none_or(|q| {
            q.gs_detections.is_empty()
                && q.club_detections.is_empty()
                && q.exposure.is_none()
                && q.club_data_num_gs_obs.is_none()
                && q.club_data_proj_error.is_none()
                && q.battery_temp_c.is_none()
                && q.cpu_temp_c.is_none()
                && q.npu_temp_c.is_none()
        });
        ball && timing && quality
    }
}
