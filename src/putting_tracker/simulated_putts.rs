//! Putts drawn like a webcam sees them, through detection and speed measurement.

use super::state_machine::PuttTrackerState;
use super::vision::detect_ball;
use super::{preset_hsv_range, NativePuttingConfig};
use std::time::{Duration, Instant};

const W: usize = 853;
/// Only the strip around the ball, which is faster.
const H: usize = 120;
const RADIUS: f32 = 20.0;
const PX_PER_M: f32 = RADIUS * 2.0 / 0.04267;
const MPH: f32 = 2.23694;

struct Putt {
    /// Speed off the putter in mph.
    speed: f32,
    /// What the mat takes off it, in m/s².
    friction: f32,
    /// Share of the time between two frames that the shutter is open.
    exposure: f32,
    /// Radius of the white reflection on the ball.
    glare: f32,
    fps: f32,
}

impl Default for Putt {
    fn default() -> Self {
        Self {
            speed: 4.0,
            friction: 0.0,
            exposure: 0.0,
            glare: 0.0,
            fps: 30.0,
        }
    }
}

impl Putt {
    /// Column of the ball `t` seconds after the stroke.
    fn x_at(&self, t: f32) -> f32 {
        let v = self.speed / MPH;
        let t = t.max(0.0).min(v / self.friction.max(1e-6));
        128.0 + (v * t - self.friction * t * t / 2.0) * PX_PER_M
    }

    fn config() -> NativePuttingConfig {
        let (hsv_min, hsv_max) = preset_hsv_range("orange");
        NativePuttingConfig {
            hsv_min,
            hsv_max,
            start_zone_x_min: 0.06,
            start_zone_x_max: 0.25,
            track_zone_x_min: 0.25,
            track_zone_x_max: 0.97,
            direction_right_to_left: false,
            ..NativePuttingConfig::default()
        }
    }

    /// An orange ball on a green mat that moves while the shutter is open.
    fn draw(&self, from: f32, to: f32) -> Vec<u8> {
        const MAT: [f32; 3] = [50.0, 95.0, 60.0];
        const BALL: [f32; 3] = [245.0, 125.0, 30.0];
        const WHITE: [f32; 3] = [255.0, 250.0, 245.0];
        let covered = |x: f32, dy: f32, r: f32| {
            let half = r * r - dy * dy;
            if half <= 0.0 {
                return 0.0;
            }
            let half = half.sqrt();
            let overlap = (x + half).min(to.max(from + 0.01)) - (x - half).max(from);
            (overlap / (to - from).max(0.01)).clamp(0.0, 1.0)
        };
        let mut rgb = Vec::with_capacity(W * H * 3);
        for y in 0..H {
            let dy = y as f32 - 60.0;
            for x in 0..W {
                let ball = covered(x as f32, dy, RADIUS);
                let glare = covered(x as f32, dy, self.glare);
                for c in 0..3 {
                    let v = MAT[c] * (1.0 - ball) + BALL[c] * (ball - glare) + WHITE[c] * glare;
                    rgb.push(v as u8);
                }
            }
        }
        rgb
    }

    /// The measured speed in mph.
    fn measure(&self) -> Option<f32> {
        let cfg = Self::config();
        let mut machine = PuttTrackerState::new();
        let start = Instant::now();
        for frame in 0..100 {
            let t = frame as f32 / self.fps;
            let rolling = t - 0.61;
            let (from, to) = (
                self.x_at(rolling),
                self.x_at(rolling + self.exposure / self.fps),
            );
            let ball = detect_ball(&self.draw(from, to), W, H, &cfg);
            let at = start + Duration::from_secs_f32(t);
            if let Some(putt) = machine.update_at(at, ball, W as f32, H as f32, &cfg) {
                return Some(putt.ball_speed);
            }
        }
        None
    }
}

fn assert_speed(putt: &Putt, off: f32) {
    let speed = putt.speed;
    let measured = putt.measure();
    let close = measured.is_some_and(|m| (m - speed).abs() <= off * speed);
    assert!(close, "{speed} mph, measured {measured:?}");
}

/// The shutter is open for half the time between two frames, which makes a
/// streak of a fast ball.
#[test]
fn fast_blurred_balls_are_measured() {
    for speed in [2.0, 6.0, 12.0] {
        let putt = Putt {
            speed,
            exposure: 0.5,
            ..Putt::default()
        };
        assert_speed(&putt, 0.05);
    }
}

/// The speed off the putter counts, not the average until the ball is out of
/// sight. That used to make a half of 2 mph.
#[test]
fn slow_putts_are_not_measured_too_slow() {
    for (speed, off) in [(2.0, 0.17), (4.0, 0.06)] {
        let putt = Putt {
            speed,
            friction: 0.55,
            ..Putt::default()
        };
        assert_speed(&putt, off);
    }
}

#[test]
fn a_reflection_on_the_ball_does_not_change_the_speed() {
    let putt = Putt {
        glare: 10.0,
        ..Putt::default()
    };
    assert_speed(&putt, 0.04);
}

/// A ball that rolls through slowly did not come to rest, however little it moves
/// between two frames of a fast camera.
#[test]
fn a_rolling_ball_does_not_arm_the_tracker() {
    let mut machine = PuttTrackerState::new();
    let start = Instant::now();
    for frame in 0..60 {
        let ball = super::DetectedBall {
            cx: 60.0 + frame as f32 * 2.0,
            cy: 60.0,
            radius_px: RADIUS,
            area: 1256,
            blurred: false,
        };
        let at = start + Duration::from_millis(frame * 8);
        machine.update_at(at, Some(ball), W as f32, H as f32, &Putt::config());
        assert_eq!(machine.state(), super::TrackerState::WaitingForBall);
    }
}
