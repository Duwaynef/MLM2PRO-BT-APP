//! Putt tracking state machine and ball speed / HLA physics.

use super::vision::DetectedBall;
use super::NativePuttingConfig;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Standard regulation golf ball diameter in meters (used for auto calibration).
pub(crate) const GOLF_BALL_DIAMETER_M: f32 = 0.04267;
/// m/s -> mph
const MPS_TO_MPH: f32 = 2.23694;
/// How long a ball may be out of sight where it should be seen.
const UNSEEN_GRACE: Duration = Duration::from_millis(160);
/// Slower movement is a nudged or jittering ball, not a putt.
const MIN_RAW_SPEED_MPH: f32 = 0.25;
/// Nobody putts faster or further off line than this: something else moved.
const MAX_SPEED_MPH: f32 = 35.0;
const MAX_HLA_DEG: f32 = 40.0;
/// Simulators want the speed off the putter, but the mat slows the ball down. So
/// only the start of the putt counts, as long as in cam-putting-py.
const SPEED_TIME_SECS: f32 = 0.5;
/// While armed, a ball this close to where it came to rest still counts as
/// resting for its size; detection noise on a still ball stays well below it.
const REST_RADIUS_MOVE_PX: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerState {
    Idle,
    WaitingForBall,
    Armed,
    Tracking,
    Cooldown,
}

impl std::fmt::Display for TrackerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            TrackerState::Idle => "IDLE",
            TrackerState::WaitingForBall => "WAITING",
            TrackerState::Armed => "ARMED",
            TrackerState::Tracking => "TRACKING",
            TrackerState::Cooldown => "COOLDOWN",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone)]
pub struct PuttResult {
    /// The speed that goes out: the measured one times the user's
    /// multiplier, never raised.
    pub ball_speed: f32,
    pub hla_deg: f32,
    /// The measured speed before the multiplier.
    pub raw_speed_mph: f32,
    pub speed_multiplier: f32,
    /// The resting ball's average radius, in pixels.
    pub ball_radius_px: f32,
    /// The configured camera rate; the caller overlays the camera's own
    /// measured rate before the putt is logged or sent (see
    /// `camera::logged_camera_fps`).
    pub camera_fps: u32,
    /// The speed is the tracker's own measurement: no speed multiplier is
    /// set. A Pureplay recorded round requires that.
    pub speed_measured: bool,
    #[allow(dead_code)]
    pub pixels_per_meter: f32,
    #[allow(dead_code)]
    pub samples: usize,
    /// Tracked ball positions in pixels, in order of travel.
    pub trail: Vec<(f32, f32)>,
    /// Fitted trajectory across the tracking zone, from start to end of travel.
    pub detection_line: Option<((f32, f32), (f32, f32))>,
}

struct ShotSample {
    x: f32,
    y: f32,
    t_secs: f32,
}

/// Least-squares fit through (x, y) samples -> (x0, y0, slope = dy/dx).
fn fit_line(samples: &[ShotSample]) -> (f32, f32, f32) {
    let n = samples.len().max(1) as f32;
    let sx: f32 = samples.iter().map(|s| s.x).sum();
    let sy: f32 = samples.iter().map(|s| s.y).sum();
    let sxx: f32 = samples.iter().map(|s| s.x * s.x).sum();
    let sxy: f32 = samples.iter().map(|s| s.x * s.y).sum();
    let denom = n * sxx - sx * sx;
    let slope = if denom.abs() > 1e-6 {
        (n * sxy - sx * sy) / denom
    } else {
        0.0
    };
    let intercept = (sy - slope * sx) / n;
    let x0 = sx / n;
    (x0, slope * x0 + intercept, slope)
}

/// End points of the fitted line over the tracking zone and all samples, in
/// order of travel and cut off at the frame's edges.
fn trajectory_line(
    samples: &[ShotSample],
    track_x: (f32, f32),
    frame: (f32, f32),
    dir_sign: f32,
) -> Option<((f32, f32), (f32, f32))> {
    let (cx, cy, slope) = fit_line(samples);
    let (max_x, max_y) = (frame.0 - 1.0, frame.1 - 1.0);
    if max_x <= 0.0 || max_y <= 0.0 || ![cx, cy, slope].iter().all(|v| v.is_finite()) {
        return None;
    }
    let point_at = |x: f32| {
        let x = x.clamp(0.0, max_x);
        let y = cy + slope * (x - cx);
        let edge = y.clamp(0.0, max_y);
        if y == edge {
            (x, y)
        } else {
            // Leaves through the top or bottom: cut there, keeping the angle.
            ((cx + (edge - cy) / slope).clamp(0.0, max_x), edge)
        }
    };
    let min_x = samples.iter().map(|s| s.x).fold(track_x.0, f32::min);
    let max_sample_x = samples.iter().map(|s| s.x).fold(track_x.1, f32::max);
    let (left, right) = (point_at(min_x), point_at(max_sample_x));
    Some(if dir_sign < 0.0 {
        (right, left)
    } else {
        (left, right)
    })
}

/// Computes final putt speed (mph) from total path distance.
/// Returns `0.0` if calibration, distance, delta time, or multiplier is invalid.
/// Fewer samples than this give the slowing-down fit too little to go on.
const LAUNCH_FIT_MIN_SAMPLES: usize = 5;
/// No mat slows a ball harder than this (m/s² as px/s² once scaled); a fit
/// that claims more is noise, and the plain average is used.
const LAUNCH_FIT_MAX_DECEL_MPS2: f32 = 3.0;

/// Path length the ball would have covered in `measured`'s time span at its
/// speed off the putter, in pixels.
///
/// The mat slows the ball down while it is measured, so the average over the
/// window is below the speed off the putter (~7% for a 4 mph putt on a mat
/// that takes 0.55 m/s² off it). A least-squares fit of the travelled path
/// `s(t) = s0 + v0·t + q·t²` gives `v0` at the first sample. The fit is used
/// only when the ball slows down by a plausible amount; otherwise (a ball
/// that does not slow, too few samples, noise) the plain path length counts.
fn launch_distance_px(measured: &[ShotSample], pixels_per_meter: f32) -> f32 {
    let distance: f32 = measured
        .windows(2)
        .map(|s| (s[1].x - s[0].x).hypot(s[1].y - s[0].y))
        .sum();
    let (Some(first), Some(last)) = (measured.first(), measured.last()) else {
        return distance;
    };
    let dt = (last.t_secs - first.t_secs) as f64;
    if measured.len() < LAUNCH_FIT_MIN_SAMPLES || dt <= 1e-4 {
        return distance;
    }
    // Normal equations of s = c + v t + q t², t from the first sample.
    let (mut s_acc, mut t_acc) = (0.0f64, [0.0f64; 5]);
    let mut st = [0.0f64; 3];
    let mut prev = first;
    for sample in measured {
        s_acc += ((sample.x - prev.x) as f64).hypot((sample.y - prev.y) as f64);
        prev = sample;
        let t = (sample.t_secs - first.t_secs) as f64;
        let mut tp = 1.0;
        for (k, acc) in t_acc.iter_mut().enumerate() {
            *acc += tp;
            if let Some(sum) = st.get_mut(k) {
                *sum += s_acc * tp;
            }
            tp *= t;
        }
    }
    let m = [
        [t_acc[0], t_acc[1], t_acc[2]],
        [t_acc[1], t_acc[2], t_acc[3]],
        [t_acc[2], t_acc[3], t_acc[4]],
    ];
    let det3 = |m: &[[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let det = det3(&m);
    if !det.is_finite() || det.abs() < 1e-12 {
        return distance;
    }
    let with_column = |col: usize| {
        let mut r = m;
        for (row, value) in r.iter_mut().zip(st) {
            row[col] = value;
        }
        det3(&r) / det
    };
    let (v0, q) = (with_column(1), with_column(2));
    let mean = distance as f64 / dt;
    let decel = -2.0 * q;
    let max_decel = if pixels_per_meter > 0.0 {
        (LAUNCH_FIT_MAX_DECEL_MPS2 * pixels_per_meter) as f64
    } else {
        f64::INFINITY
    };
    // Slows down, by a plausible amount, and starts no slower than its average.
    let plausible = v0.is_finite() && decel > 0.0 && decel <= max_decel && v0 >= mean;
    if plausible {
        (v0 * dt) as f32
    } else {
        distance
    }
}

fn compute_ball_speed(
    total_dist_px: f32,
    dt_secs: f32,
    pixels_per_meter: f32,
    speed_multiplier: f32,
) -> f32 {
    if !total_dist_px.is_finite()
        || total_dist_px <= 0.0
        || !pixels_per_meter.is_finite()
        || pixels_per_meter <= 0.0
        || !dt_secs.is_finite()
        || dt_secs <= 1e-6
        || !speed_multiplier.is_finite()
        || speed_multiplier <= 0.0
    {
        return 0.0;
    }
    let mph = (total_dist_px / pixels_per_meter) / dt_secs * MPS_TO_MPH * speed_multiplier;
    if !mph.is_finite() || mph <= 0.0 {
        return 0.0;
    }
    mph
}

/// Computes HLA (degrees) from the fitted image-space line slope `dy/dx`.
///
/// Golf / OpenConnect sign convention:
/// - Positive HLA (`+deg`) = ball pushed **right** of the target line.
/// - Negative HLA (`-deg`) = ball pulled **left** of the target line.
///
/// For an overhead camera (`+x` right, `+y` down):
/// - Left-to-right putts (`dx > 0`): right-of-target is `+y` (down), so a push
///   has `dy > 0` and `slope = dy/dx > 0`.
/// - Right-to-left putts (`dx < 0`): rotating 180° around the camera axis makes
///   right-of-target `-y` (up), so a push has `dy < 0` and `slope = (-)/(-) > 0`.
///
/// Thus `atan(slope)` has the identical golf HLA sign in both directions; use
/// `flip_hla` when the camera image is mirrored.
fn compute_hla(slope: f32, flip_hla: bool) -> f32 {
    let mut hla = slope.atan2(1.0).to_degrees();
    if flip_hla {
        hla = -hla;
    }
    hla
}

pub struct PuttTrackerState {
    state: TrackerState,
    stable_frames: u32,
    /// Where a ball was when it seemed to come to rest.
    still_at: Option<(f32, f32)>,
    last_seen_at: Option<Instant>,
    missed_frames: u32,
    // Armed
    rest_pos: (f32, f32),
    radius_sum: f32,
    radius_count: u32,
    // Tracking
    samples: Vec<ShotSample>,
    tracking_started: Instant,
    last_pos: Option<(f32, f32)>,
    entered_track_zone: bool,
    // Cooldown
    cooldown_until: Option<Instant>,
    last_putt: Option<(f32, f32)>, // (speed mph, hla deg)
    trail: VecDeque<(f32, f32)>,
    /// Why the last tracked putt was dropped, until taken for logging.
    rejection: Option<String>,
    /// Whether a Pureplay simulator is active right now: the speed
    /// multiplier is locked to 1.0 while it is (see
    /// [`NativePuttingConfig::effective_speed_multiplier`]). The camera
    /// thread keeps this in step with the app state, so a connect or a
    /// disconnect changes the next putt's speed without a restart.
    pureplay_active: bool,
}

impl Default for PuttTrackerState {
    fn default() -> Self {
        Self::new()
    }
}

impl PuttTrackerState {
    pub fn new() -> Self {
        Self {
            state: TrackerState::Idle,
            stable_frames: 0,
            still_at: None,
            last_seen_at: None,
            missed_frames: 0,
            rest_pos: (0.0, 0.0),
            radius_sum: 0.0,
            radius_count: 0,
            samples: Vec::new(),
            tracking_started: Instant::now(),
            last_pos: None,
            entered_track_zone: false,
            cooldown_until: None,
            last_putt: None,
            trail: VecDeque::new(),
            rejection: None,
            pureplay_active: false,
        }
    }

    /// Sets whether a Pureplay simulator is active: while it is, the speed
    /// multiplier the tracker uses is 1.0 whatever the saved value is, so
    /// the speed counts as measured and the putt is sent. Callers keep this
    /// in step with the app state (the putting window does, every frame).
    pub fn set_pureplay_active(&mut self, active: bool) {
        self.pureplay_active = active;
    }

    pub fn state(&self) -> TrackerState {
        self.state
    }

    pub fn last_putt(&self) -> Option<(f32, f32)> {
        self.last_putt
    }

    pub fn trail(&self) -> Vec<(f32, f32)> {
        self.trail.iter().copied().collect()
    }

    /// Returns and clears the reason the last tracked putt was dropped.
    pub fn take_rejection(&mut self) -> Option<String> {
        self.rejection.take()
    }

    fn reject(&mut self, reason: String) -> Option<PuttResult> {
        self.rejection = Some(reason);
        self.trail.clear();
        self.reset_tracking();
        self.enter(TrackerState::WaitingForBall);
        None
    }

    fn enter(&mut self, s: TrackerState) {
        self.state = s;
    }

    fn reset_tracking(&mut self) {
        self.samples.clear();
        self.missed_frames = 0;
        self.last_pos = None;
        self.entered_track_zone = false;
    }

    /// Where a ball that is out of sight should be by now, going on as between
    /// its last two positions. Balls are not looked for outside of the zones, so
    /// this tells that one has rolled out of them.
    fn expected_x(&self, now: Instant) -> Option<f32> {
        let [.., before, last] = self.samples.as_slice() else {
            return None;
        };
        let step = last.t_secs - before.t_secs;
        let unseen = now.saturating_duration_since(self.tracking_started);
        let unseen = unseen.as_secs_f32() - last.t_secs;
        (step > 1e-4).then(|| last.x + (last.x - before.x) / step * unseen)
    }

    /// [`Self::update_at`] for a frame captured just now.
    #[cfg(test)]
    pub fn update(
        &mut self,
        ball: Option<DetectedBall>,
        w: f32,
        h: f32,
        cfg: &NativePuttingConfig,
    ) -> Option<PuttResult> {
        self.update_at(Instant::now(), ball, w, h, cfg)
    }

    /// Feed the detection result of a frame captured at `now`; returns a
    /// completed putt if one finished.
    pub fn update_at(
        &mut self,
        now: Instant,
        ball: Option<DetectedBall>,
        w: f32,
        h: f32,
        cfg: &NativePuttingConfig,
    ) -> Option<PuttResult> {
        let dir_sign = if cfg.direction_right_to_left {
            -1.0
        } else {
            1.0
        };
        let start_x_min = cfg.start_zone_x_min * w;
        let start_x_max = cfg.start_zone_x_max * w;
        let track_x_min = cfg.track_zone_x_min * w;
        let track_x_max = cfg.track_zone_x_max * w;

        if self.state == TrackerState::Cooldown {
            if let Some(until) = self.cooldown_until {
                if now >= until {
                    self.cooldown_until = None;
                    self.reset_tracking();
                    self.trail.clear();
                    self.enter(TrackerState::WaitingForBall);
                }
            }
        }

        let Some(ball) = ball else {
            // Ball missing this frame.
            if self.state == TrackerState::Tracking {
                self.missed_frames += 1;
                let enough = self.samples.len() >= 2;
                let gone_long_enough = self
                    .last_seen_at
                    .is_some_and(|t| now.saturating_duration_since(t) > UNSEEN_GRACE);
                let timed_out =
                    now.duration_since(self.tracking_started) > Duration::from_millis(1500);
                let (track_start, track_end) = if cfg.direction_right_to_left {
                    (track_x_max, track_x_min)
                } else {
                    (track_x_min, track_x_max)
                };
                let left = self
                    .expected_x(now)
                    .is_some_and(|x| (x - track_end) * dir_sign > 0.0);
                // Between the zones nobody looks for it, so wait until it should
                // have been back in sight for a while.
                let in_gap = !self.entered_track_zone
                    && now
                        .checked_sub(UNSEEN_GRACE)
                        .and_then(|earlier| self.expected_x(earlier))
                        .is_some_and(|x| (x - track_start) * dir_sign < 0.0);
                let lost = self.missed_frames >= 4 && enough && gone_long_enough && !in_gap;
                if left || lost || timed_out {
                    return self.finish_shot(dir_sign, (w, h), cfg);
                }
            } else if self.state == TrackerState::Armed
                && self
                    .last_seen_at
                    .is_none_or(|t| now.saturating_duration_since(t) > UNSEEN_GRACE)
            {
                // Ball vanished while resting: back to waiting.
                self.stable_frames = 0;
                self.enter(TrackerState::WaitingForBall);
            }
            return None;
        };

        let (x, y) = (ball.cx, ball.cy);
        let in_start_zone = x >= start_x_min && x <= start_x_max;
        let in_track_zone = x >= track_x_min && x <= track_x_max;

        // Update trail
        self.trail.push_back((x, y));
        if self.trail.len() > 240 {
            self.trail.pop_front();
        }

        match self.state {
            TrackerState::Idle | TrackerState::Cooldown => {
                // Idle does not watch; cooldown handled above.
            }
            TrackerState::WaitingForBall => {
                if in_start_zone && !ball.blurred {
                    // From where it stopped, not from the last frame: a slow ball
                    // moves little between two frames of a fast camera.
                    let moved = match self.still_at {
                        Some((lx, ly)) => ((x - lx).powi(2) + (y - ly).powi(2)).sqrt(),
                        None => f32::MAX,
                    };
                    if moved < 4.0 {
                        self.stable_frames += 1;
                    } else {
                        self.stable_frames = 0;
                        self.still_at = Some((x, y));
                    }
                    if self.stable_frames >= 8 {
                        self.rest_pos = (x, y);
                        self.radius_sum = ball.radius_px;
                        self.radius_count = 1;
                        self.reset_tracking();
                        self.trail.clear();
                        self.last_seen_at = Some(now);
                        self.enter(TrackerState::Armed);
                    }
                } else {
                    self.stable_frames = 0;
                }
            }
            TrackerState::Armed => {
                self.last_seen_at = Some(now);
                // Only a ball still at rest tells its size: the frame it starts
                // to move in is a short streak whose fitted radius is half the
                // streak, not the ball, and the speed scales with this radius.
                let at_rest = (x - self.rest_pos.0).hypot(y - self.rest_pos.1) < REST_RADIUS_MOVE_PX;
                if !ball.blurred && at_rest {
                    self.radius_sum += ball.radius_px;
                    self.radius_count += 1;
                }
                let radius = self.radius_sum / self.radius_count.max(1) as f32;
                let exit_boundary = if cfg.direction_right_to_left {
                    start_x_min
                } else {
                    start_x_max
                };
                let crossed = if cfg.direction_right_to_left {
                    x < exit_boundary
                } else {
                    x > exit_boundary
                };
                let displaced = (x - self.rest_pos.0) * dir_sign;
                let threshold = 12.0f32.max(radius * 0.8);
                if crossed || displaced > threshold {
                    self.samples.push(ShotSample { x, y, t_secs: 0.0 });
                    self.last_pos = Some((x, y));
                    self.last_seen_at = Some(now);
                    self.tracking_started = now;
                    self.entered_track_zone = in_track_zone;
                    self.enter(TrackerState::Tracking);
                }
            }
            TrackerState::Tracking => {
                let t_secs = now.duration_since(self.tracking_started).as_secs_f32();
                self.last_pos = Some((x, y));
                self.samples.push(ShotSample { x, y, t_secs });
                self.missed_frames = 0;
                self.last_seen_at = Some(now);

                if in_track_zone {
                    self.entered_track_zone = true;
                }

                let exited = self.samples.len() >= 2
                    && if cfg.direction_right_to_left {
                        x < track_x_min
                    } else {
                        x > track_x_max
                    };
                let timed_out =
                    now.duration_since(self.tracking_started) > Duration::from_millis(1500);
                let left_track_zone =
                    self.entered_track_zone && !in_track_zone && self.samples.len() >= 2;
                if exited || left_track_zone || timed_out {
                    return self.finish_shot(dir_sign, (w, h), cfg);
                }
            }
        }

        if self.state == TrackerState::Idle {
            self.last_seen_at = Some(now);
            self.enter(TrackerState::WaitingForBall);
        }
        None
    }

    fn finish_shot(
        &mut self,
        dir_sign: f32,
        frame: (f32, f32),
        cfg: &NativePuttingConfig,
    ) -> Option<PuttResult> {
        let sample_count = self.samples.len();
        let (Some(first), Some(last)) = (self.samples.first(), self.samples.last()) else {
            return self.reject("no samples".to_string());
        };
        if sample_count < 2 {
            return self.reject(format!("only {sample_count} sample(s)"));
        }
        // Sample timestamps only: the wait for a lost ball or a timeout is not
        // travel time.
        let total_dt = last.t_secs - first.t_secs;
        let travel = (last.x - first.x) * dir_sign;
        if total_dt <= 1e-4 {
            return self.reject(format!("sample time span too short ({total_dt:.5} s)"));
        }
        let until = first.t_secs + SPEED_TIME_SECS;
        let measured = self.samples.iter().filter(|s| s.t_secs <= until).count();
        let measured = &self.samples[..measured.max(2)];
        let dt = measured[measured.len() - 1].t_secs - first.t_secs;
        let (_, _, slope) = fit_line(&self.samples);

        let radius = if self.radius_count > 0 {
            self.radius_sum / self.radius_count as f32
        } else {
            0.0
        };
        let ppm = if cfg.pixels_per_meter > 0.0 {
            cfg.pixels_per_meter
        } else if radius > 0.0 {
            radius * 2.0 / GOLF_BALL_DIAMETER_M
        } else {
            0.0
        };
        // The speed off the putter, not the average while the mat slows it.
        let distance = launch_distance_px(measured, ppm);

        let min_travel = 12.0f32.max(radius * 0.8);
        if travel < min_travel {
            return self.reject(format!(
                "forward travel {travel:.1} px below {min_travel:.1} px"
            ));
        }
        // The multiplier in force: 1.0 while a Pureplay simulator is active
        // (the lock), the user's saved value otherwise. The measured speed
        // before it; the one that goes out is this times the multiplier,
        // never raised.
        let multiplier = cfg.effective_speed_multiplier(self.pureplay_active);
        let raw_mph = distance / ppm / dt * MPS_TO_MPH;
        if ppm > 0.0 && raw_mph < MIN_RAW_SPEED_MPH {
            return self.reject(format!("speed {raw_mph:.2} mph too slow"));
        }

        let speed = compute_ball_speed(distance, dt, ppm, multiplier);
        let hla = compute_hla(slope, cfg.flip_hla);

        // Reject invalid / zero-speed ghost putts.
        if speed <= 0.0 || !speed.is_finite() || !hla.is_finite() {
            return self.reject(format!("invalid speed {speed} or HLA {hla}"));
        }
        if speed > MAX_SPEED_MPH || hla.abs() > MAX_HLA_DEG {
            return self.reject(format!("impossible: {speed:.1} mph, HLA {hla:.1}"));
        }

        self.last_putt = Some((speed, hla));
        self.cooldown_until = Some(Instant::now() + Duration::from_millis(1500));
        self.entered_track_zone = false;
        self.enter(TrackerState::Cooldown);

        // The speed is the tracker's own measurement when the multiplier in
        // force is 1.0 — whether that is the saved value or the Pureplay
        // lock; a Pureplay recorded round requires that.
        let speed_measured = (multiplier - 1.0).abs() < 1e-6;

        Some(PuttResult {
            ball_speed: speed,
            hla_deg: hla,
            raw_speed_mph: raw_mph,
            speed_multiplier: multiplier,
            ball_radius_px: radius,
            camera_fps: cfg.camera_fps,
            speed_measured,
            pixels_per_meter: ppm,
            samples: sample_count,
            trail: self.samples.iter().map(|s| (s.x, s.y)).collect(),
            detection_line: trajectory_line(
                &self.samples,
                (
                    cfg.track_zone_x_min * frame.0,
                    cfg.track_zone_x_max * frame.0,
                ),
                frame,
                dir_sign,
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(v0: f32, decel: f32, fps: f32, n: usize, noise: &[f32]) -> Vec<ShotSample> {
        (0..n)
            .map(|i| {
                let t = i as f32 / fps;
                let wobble = noise.get(i % noise.len().max(1)).copied().unwrap_or(0.0);
                ShotSample {
                    x: 100.0 + v0 * t - decel * t * t / 2.0 + wobble,
                    y: 50.0,
                    t_secs: t,
                }
            })
            .collect()
    }

    #[test]
    fn a_slowing_ball_is_measured_at_its_speed_off_the_putter() {
        // 4 mph on a mat taking 0.55 m/s² off it, 20 px ball, 30 fps, 0.5 s.
        let ppm = 40.0 / GOLF_BALL_DIAMETER_M;
        let v0 = 4.0 / MPS_TO_MPH * ppm;
        let samples = path(v0, 0.55 * ppm, 30.0, 16, &[]);
        let dt = samples.last().unwrap().t_secs;
        let speed = launch_distance_px(&samples, ppm) / dt;
        assert!((speed - v0).abs() / v0 < 0.005, "{speed} vs {v0}");
    }

    #[test]
    fn a_ball_that_does_not_slow_keeps_the_plain_average() {
        let ppm = 900.0;
        let samples = path(600.0, 0.0, 60.0, 30, &[0.0, 0.3, -0.2, 0.1]);
        let plain: f32 = samples
            .windows(2)
            .map(|s| (s[1].x - s[0].x).hypot(s[1].y - s[0].y))
            .sum();
        let fitted = launch_distance_px(&samples, ppm);
        // Either the plain path or a fit within the noise of it.
        assert!((fitted - plain).abs() / plain < 0.02, "{fitted} vs {plain}");
    }

    #[test]
    fn too_few_samples_or_an_implausible_fit_keep_the_plain_average() {
        let ppm = 900.0;
        let few = path(600.0, 400.0, 30.0, 4, &[]);
        let plain = |s: &[ShotSample]| -> f32 {
            s.windows(2).map(|w| (w[1].x - w[0].x).abs()).sum()
        };
        assert_eq!(launch_distance_px(&few, ppm), plain(&few));
        // Slowing harder than any mat (10 m/s²): noise, not a putt.
        let hard = path(1200.0, 10.0 * ppm, 60.0, 20, &[]);
        assert_eq!(launch_distance_px(&hard, ppm), plain(&hard));
        // Speeding up: the putter still pushing, not a slowing ball.
        let faster = path(600.0, -300.0, 60.0, 20, &[]);
        assert_eq!(launch_distance_px(&faster, ppm), plain(&faster));
    }

    fn arm_ball(
        machine: &mut PuttTrackerState,
        cx: f32,
        cy: f32,
        radius_px: f32,
        cfg: &NativePuttingConfig,
    ) {
        let (w, h) = (640f32, 480f32);
        for _ in 0..12 {
            let ball = DetectedBall {
                cx,
                cy,
                radius_px,
                area: 314,
                blurred: false,
            };
            assert!(machine.update(Some(ball), w, h, cfg).is_none());
        }
        assert_eq!(machine.state(), TrackerState::Armed);
    }

    #[test]
    fn synthetic_putt_speed_and_hla() {
        // Manual calibration: 100 px == 1 m
        let mut cfg = NativePuttingConfig {
            pixels_per_meter: 100.0,
            ..NativePuttingConfig::default()
        };

        let (w, h) = (640f32, 480f32);
        let mut machine = PuttTrackerState::new();
        arm_ball(&mut machine, 500.0, 240.0, 10.0, &cfg);

        // Roll right-to-left (dx = -20) with upward drift (dy = -2 => push right
        // of target line for an overhead camera, slope = +0.1 => +5.71 deg).
        // A synthetic 30 ms clock: real sleeps stretch under load, and the
        // 1500 ms tracking timeout would then end the putt before the ball
        // leaves the track zone.
        let mut now = Instant::now();
        let mut result = None;
        for i in 1..=30 {
            let x = 500.0 - i as f32 * 20.0;
            let y = 240.0 - i as f32 * 2.0;
            let ball = DetectedBall {
                cx: x,
                cy: y,
                radius_px: 10.0,
                area: 314,
                blurred: false,
            };
            now += Duration::from_millis(30);
            result = machine.update_at(now, Some(ball), w, h, &cfg);
            if result.is_some() {
                break;
            }
        }
        let result = result.expect("putt never completed");

        assert_eq!(result.trail.len(), result.samples);
        // From the first sample (the start zone ends at 448) to the far end of
        // the putt, with the same slope as the roll.
        let (from, to) = result.detection_line.expect("trajectory line");
        assert!((from.0 - 480.0).abs() < 0.5 && (from.1 - 238.0).abs() < 0.5);
        assert!((to.0 - 40.0).abs() < 0.5 && (to.1 - 194.0).abs() < 0.5);

        assert!((0.5..=35.0).contains(&result.ball_speed));
        // Push right of target line => positive HLA (~+5.71 deg).
        assert!(
            (result.hla_deg - 5.7106).abs() < 0.25,
            "unexpected hla_deg={}",
            result.hla_deg
        );

        // Flip HLA sign check.
        cfg.flip_hla = true;
        let slope = fit_line(&[
            ShotSample {
                x: 100.0,
                y: 100.0,
                t_secs: 0.0,
            },
            ShotSample {
                x: 80.0,
                y: 96.0,
                t_secs: 0.03,
            },
            ShotSample {
                x: 60.0,
                y: 92.0,
                t_secs: 0.06,
            },
        ])
        .2;
        let hla_normal = compute_hla(slope, false);
        let hla_flipped = compute_hla(slope, cfg.flip_hla);
        assert!(hla_normal > 0.0);
        assert!((hla_flipped + hla_normal).abs() < 1e-5);
    }

    #[test]
    fn trajectory_line_is_cut_at_the_frame_edge() {
        let sample = |x: f32, y: f32| ShotSample { x, y, t_secs: 0.0 };
        // Slope 1 through (300, 400): reaches the bottom (479) at x = 379.
        let samples = [sample(250.0, 350.0), sample(350.0, 450.0)];
        let (from, to) =
            trajectory_line(&samples, (100.0, 600.0), (640.0, 480.0), 1.0).expect("line");
        assert!((from.0 - 100.0).abs() < 0.1 && (from.1 - 200.0).abs() < 0.1);
        assert!((to.0 - 379.0).abs() < 0.1 && (to.1 - 479.0).abs() < 0.1);
        assert!(trajectory_line(&samples, (0.0, 1.0), (0.0, 0.0), 1.0).is_none());
    }

    #[test]
    fn hla_sign_consistent_for_both_directions() {
        // Right-to-left push right (up on screen: dx < 0, dy < 0 => slope > 0 => +HLA)
        let r2l_push = fit_line(&[
            ShotSample {
                x: 400.0,
                y: 200.0,
                t_secs: 0.0,
            },
            ShotSample {
                x: 300.0,
                y: 190.0,
                t_secs: 0.1,
            },
            ShotSample {
                x: 200.0,
                y: 180.0,
                t_secs: 0.2,
            },
        ])
        .2;
        assert!(compute_hla(r2l_push, false) > 0.0);

        // Left-to-right push right (down on screen: dx > 0, dy > 0 => slope > 0 => +HLA)
        let l2r_push = fit_line(&[
            ShotSample {
                x: 200.0,
                y: 200.0,
                t_secs: 0.0,
            },
            ShotSample {
                x: 300.0,
                y: 210.0,
                t_secs: 0.1,
            },
            ShotSample {
                x: 400.0,
                y: 220.0,
                t_secs: 0.2,
            },
        ])
        .2;
        assert!(compute_hla(l2r_push, false) > 0.0);

        // Pull left in either direction => negative HLA
        let r2l_pull = fit_line(&[
            ShotSample {
                x: 400.0,
                y: 200.0,
                t_secs: 0.0,
            },
            ShotSample {
                x: 300.0,
                y: 210.0,
                t_secs: 0.1,
            },
            ShotSample {
                x: 200.0,
                y: 220.0,
                t_secs: 0.2,
            },
        ])
        .2;
        assert!(compute_hla(r2l_pull, false) < 0.0);
    }

    #[test]
    fn does_not_finish_prematurely_inside_start_zone() {
        let cfg = NativePuttingConfig {
            pixels_per_meter: 1000.0,
            ..NativePuttingConfig::default()
        };
        let (w, h) = (640f32, 480f32);
        let mut machine = PuttTrackerState::new();
        // Start well inside start zone [448.0, 588.8]
        arm_ball(&mut machine, 560.0, 240.0, 10.0, &cfg);

        // Move in 15px steps while still inside start zone (> 448.0): 545, 530, 515, 500, 485, 470, 455
        for step in 1..=7 {
            let x = 560.0 - step as f32 * 15.0;
            assert!(x > 448.0);
            let ball = DetectedBall {
                cx: x,
                cy: 240.0,
                radius_px: 10.0,
                area: 314,
                blurred: false,
            };
            let res = machine.update(Some(ball), w, h, &cfg);
            assert!(res.is_none(), "shot terminated prematurely at x={x}");
        }
        assert_eq!(machine.state(), TrackerState::Tracking);

        // Now cross through the track zone [51.2, 448.0] and exit.
        let mut completed = None;
        for step in 8..=36 {
            let x = 560.0 - step as f32 * 15.0;
            let ball = DetectedBall {
                cx: x,
                cy: 240.0,
                radius_px: 10.0,
                area: 314,
                blurred: false,
            };
            std::thread::sleep(Duration::from_millis(5));
            completed = machine.update(Some(ball), w, h, &cfg);
            if completed.is_some() {
                break;
            }
        }
        let res = completed.expect("putt should finish after exiting track zone");
        assert!(res.ball_speed >= 0.5);
        assert!(res.samples > 10);
    }

    #[test]
    fn rejects_zero_speed_ghost_putt() {
        // speed_multiplier = 0.0 produces 0 mph -> must not emit PuttResult.
        let cfg = NativePuttingConfig {
            pixels_per_meter: 100.0,
            speed_multiplier: 0.0,
            ..NativePuttingConfig::default()
        };
        let (w, h) = (640f32, 480f32);
        let mut machine = PuttTrackerState::new();
        arm_ball(&mut machine, 500.0, 240.0, 10.0, &cfg);

        for i in 1..=30 {
            let ball = DetectedBall {
                cx: 500.0 - i as f32 * 20.0,
                cy: 240.0,
                radius_px: 10.0,
                area: 314,
                blurred: false,
            };
            assert!(machine.update(Some(ball), w, h, &cfg).is_none());
        }
        assert!(machine.last_putt().is_none());
    }

    fn ball_at(cx: f32) -> Option<DetectedBall> {
        Some(DetectedBall {
            cx,
            cy: 240.0,
            radius_px: 10.0,
            area: 314,
            blurred: false,
        })
    }

    fn manual_cfg() -> NativePuttingConfig {
        NativePuttingConfig {
            pixels_per_meter: 100.0,
            ..NativePuttingConfig::default()
        }
    }

    #[test]
    fn two_sample_fast_putt_succeeds_in_both_directions() {
        for right_to_left in [true, false] {
            let mut cfg = manual_cfg();
            cfg.pixels_per_meter = 1000.0;
            cfg.set_direction_right_to_left(right_to_left);
            let (rest, first, second) = if right_to_left {
                (500.0, 350.0, 20.0)
            } else {
                (140.0, 290.0, 620.0)
            };
            let mut machine = PuttTrackerState::new();
            arm_ball(&mut machine, rest, 240.0, 10.0, &cfg);
            // A synthetic 33 ms frame: the speed bound below assumes the two
            // samples are one frame apart, and real sleeps stretch under load.
            let mut now = Instant::now();
            assert!(machine
                .update_at(now, ball_at(first), 640.0, 480.0, &cfg)
                .is_none());
            now += Duration::from_millis(33);
            let res = machine
                .update_at(now, ball_at(second), 640.0, 480.0, &cfg)
                .expect("2-sample putt should complete");
            assert_eq!(res.samples, 2);
            assert!(res.ball_speed > 10.0);
            assert!(res.hla_deg.abs() < 0.01);
        }
    }

    #[test]
    fn effective_multiplier_helper_locks_only_while_pureplay_is_active() {
        let cfg = NativePuttingConfig {
            speed_multiplier: 1.5,
            ..NativePuttingConfig::default()
        };
        assert!((cfg.effective_speed_multiplier(true) - 1.0).abs() < f32::EPSILON);
        assert!((cfg.effective_speed_multiplier(false) - 1.5).abs() < f32::EPSILON);
        assert!(
            (cfg.speed_multiplier - 1.5).abs() < f32::EPSILON,
            "the lock never touches the saved value"
        );
    }

    #[test]
    fn pureplay_lock_uses_effective_multiplier_one() {
        // The saved multiplier is 1.5. While a Pureplay simulator is active
        // the tracker uses the effective 1.0: the speed is the measured one,
        // it counts as measured (a Pureplay recorded round takes it), and the
        // saved value comes back untouched for other simulators.
        let mut cfg = manual_cfg();
        cfg.pixels_per_meter = 1000.0;
        cfg.speed_multiplier = 1.5;
        let (w, h) = (640.0, 480.0);

        let run = |pureplay: bool| {
            let mut machine = PuttTrackerState::new();
            machine.set_pureplay_active(pureplay);
            arm_ball(&mut machine, 500.0, 240.0, 10.0, &cfg);
            // A synthetic 33 ms frame, as the two-sample test above uses.
            let mut now = Instant::now();
            assert!(machine
                .update_at(now, ball_at(350.0), w, h, &cfg)
                .is_none());
            now += Duration::from_millis(33);
            machine
                .update_at(now, ball_at(20.0), w, h, &cfg)
                .expect("2-sample putt should complete")
        };

        let unlocked = run(false);
        assert!((unlocked.speed_multiplier - 1.5).abs() < 1e-6);
        assert!(!unlocked.speed_measured);
        let locked = run(true);
        assert!(
            (locked.speed_multiplier - 1.0).abs() < 1e-6,
            "the lock uses the effective 1.0"
        );
        assert!(locked.speed_measured, "at 1.0 the speed counts as measured");
        // Same frames, same geometry: the locked speed is the measured one —
        // the unlocked speed divided by the saved multiplier, never raised.
        assert!((locked.ball_speed - unlocked.ball_speed / 1.5).abs() < 1e-3);
        // The saved value is untouched by the lock.
        assert!((cfg.speed_multiplier - 1.5).abs() < 1e-6);
    }

    #[test]
    fn impossible_putts_are_not_sent() {
        let mut cfg = manual_cfg();
        cfg.set_direction_right_to_left(false);
        // 20 px per frame of 1/60 s.
        cfg.pixels_per_meter = 400.0;
        assert!(roll(&cfg, 140.0, 20.0).is_some());
        cfg.pixels_per_meter = 40.0;
        assert!(roll(&cfg, 140.0, 20.0).is_none(), "67 mph");
    }

    #[test]
    fn lost_ball_speed_excludes_missed_frame_wait() {
        // 400 px == 1 m keeps the speed below the 35 mph clamp.
        let cfg = NativePuttingConfig {
            pixels_per_meter: 400.0,
            ..NativePuttingConfig::default()
        };
        let mut machine = PuttTrackerState::new();
        arm_ball(&mut machine, 500.0, 240.0, 10.0, &cfg);
        let started = Instant::now();
        assert!(machine.update(ball_at(400.0), 640.0, 480.0, &cfg).is_none());
        std::thread::sleep(Duration::from_millis(50));
        assert!(machine.update(ball_at(300.0), 640.0, 480.0, &cfg).is_none());
        let max_dt = started.elapsed().as_secs_f32();

        std::thread::sleep(Duration::from_millis(200));
        let res = (0..4)
            .find_map(|_| machine.update(None, 640.0, 480.0, &cfg))
            .expect("lost ball should finish the putt");
        // 100 px = 0.25 m; including the 200 ms wait would give about 2 mph.
        let slowest = 0.25 * MPS_TO_MPH / max_dt;
        assert!(res.ball_speed >= slowest * 0.99, "speed={}", res.ball_speed);
    }

    /// Rolls a ball at `speed` px per frame of 1/60 s, seen only inside the zones
    /// like the detector does. Returns the putt and the frames after the last
    /// sight of the ball it took.
    fn roll(cfg: &NativePuttingConfig, rest: f32, speed: f32) -> Option<(PuttResult, u32)> {
        let zones = crate::putting_tracker::vision::ZoneColumns::new(cfg, 640);
        let mut machine = PuttTrackerState::new();
        let mut now = Instant::now();
        let mut frame = |machine: &mut PuttTrackerState, x: f32| {
            now += Duration::from_micros(16_667);
            let ball = ball_at(x).filter(|_| zones.contain(x, 0.0));
            let seen = ball.is_some();
            (machine.update_at(now, ball, 640.0, 480.0, cfg), seen)
        };
        for _ in 0..12 {
            frame(&mut machine, rest);
        }
        assert_eq!(machine.state(), TrackerState::Armed);
        let (mut x, mut unseen) = (rest, 0);
        for _ in 0..200 {
            x += speed;
            let (putt, seen) = frame(&mut machine, x);
            unseen = if seen { 0 } else { unseen + 1 };
            if let Some(putt) = putt {
                return Some((putt, unseen));
            }
        }
        None
    }

    #[test]
    fn putt_ends_as_soon_as_the_ball_rolled_out_of_the_zones() {
        for right_to_left in [true, false] {
            let mut cfg = manual_cfg();
            cfg.pixels_per_meter = 400.0;
            cfg.set_direction_right_to_left(right_to_left);
            let (rest, sign) = if right_to_left {
                (500.0, -1.0)
            } else {
                (140.0, 1.0)
            };
            for speed in [4.0, 15.0, 40.0] {
                let (putt, unseen) = roll(&cfg, rest, speed * sign).expect("a putt");
                assert!(unseen <= 2, "{unseen} frames late at {speed}");
                let mph = speed * 60.0 / 400.0 * MPS_TO_MPH;
                assert!((putt.ball_speed - mph).abs() / mph < 0.03, "{speed}");
            }
        }
    }

    #[test]
    fn fast_putt_survives_a_gap_between_the_zones() {
        let mut cfg = manual_cfg();
        cfg.set_direction_right_to_left(false);
        cfg.pixels_per_meter = 400.0;
        // 51 to 192, then 320 to 589: the ball is unseen for about 130 px.
        cfg.track_zone_x_min = 0.5;
        for speed in [5.0, 30.0, 60.0] {
            let putt = roll(&cfg, 170.0, speed);
            assert!(putt.is_some(), "lost at {speed} px per frame");
        }
    }

    #[test]
    fn a_ball_that_is_picked_up_is_forgotten() {
        let cfg = manual_cfg();
        let mut machine = PuttTrackerState::new();
        arm_ball(&mut machine, 500.0, 240.0, 10.0, &cfg);
        let start = Instant::now();
        let gone = |machine: &mut PuttTrackerState, ms| {
            let now = start + Duration::from_millis(ms);
            assert!(machine.update_at(now, None, 640.0, 480.0, &cfg).is_none());
            machine.state()
        };
        assert_eq!(gone(&mut machine, 30), TrackerState::Armed, "one bad frame");
        assert_eq!(gone(&mut machine, 400), TrackerState::WaitingForBall);
    }

    #[test]
    fn stalled_ball_timing_out_emits_no_putt() {
        let cfg = manual_cfg();
        let mut machine = PuttTrackerState::new();
        arm_ball(&mut machine, 560.0, 240.0, 10.0, &cfg);
        // Nudged just past the movement threshold, then stops.
        assert!(machine.update(ball_at(545.0), 640.0, 480.0, &cfg).is_none());
        std::thread::sleep(Duration::from_millis(30));
        assert!(machine.update(ball_at(545.0), 640.0, 480.0, &cfg).is_none());
        std::thread::sleep(Duration::from_millis(1550));
        assert!(machine.update(ball_at(545.0), 640.0, 480.0, &cfg).is_none());

        assert!(machine.last_putt().is_none());
        assert!(machine.trail().is_empty());
        assert_eq!(machine.state(), TrackerState::WaitingForBall);
        assert!(machine.take_rejection().is_some());
    }
}
