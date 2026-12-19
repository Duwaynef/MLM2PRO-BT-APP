//! Pure replay timeline state machine for local shot video scrubbing and
//! variable-speed playback.

use super::DEFAULT_FPS;

/// Playback speeds offered by the replay window (slow motion through 1x).
pub const REPLAY_SPEEDS: [f64; 4] = [0.1, 0.25, 0.5, 1.0];

/// Pure scrub/play state for one replay clip: position, speed, frame steps.
///
/// The UI drives [`ReplayTimeline::advance`] from real repaint deltas and
/// maps positions back to `ffmpeg -ss` offsets when the user scrubs.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayTimeline {
    /// Current position in seconds.
    pub position: f64,
    /// Nominal clip length in seconds (slider upper bound).
    pub duration: f64,
    /// Clip frame rate (frame-step granularity).
    pub fps: f64,
    /// Playback speed multiplier.
    pub speed: f64,
    /// Whether playback is advancing.
    pub playing: bool,
}

impl ReplayTimeline {
    pub fn new(duration: f64, fps: f64) -> Self {
        Self {
            position: 0.0,
            duration: if duration.is_finite() {
                duration.max(0.0)
            } else {
                0.0
            },
            fps: if fps.is_finite() && fps > 0.0 {
                fps
            } else {
                DEFAULT_FPS as f64
            },
            speed: 1.0,
            playing: false,
        }
    }

    /// Clamp into the offered speed set's range (0.05x … 8x). Ignores
    /// non-finite values.
    pub fn set_speed(&mut self, speed: f64) {
        if !speed.is_finite() {
            return;
        }
        self.speed = speed.clamp(0.05, 8.0);
    }

    /// Jump to an absolute position, clamped into `[0, duration]`. Ignores
    /// non-finite values.
    pub fn seek(&mut self, secs: f64) {
        if !secs.is_finite() {
            return;
        }
        self.position = secs.clamp(0.0, self.duration);
    }

    /// Step `-1` / `+1` frames (frame-accurate scrubbing through impact).
    pub fn step_frames(&mut self, frames: i64) {
        let step = frames as f64 / self.fps;
        self.seek(self.position + step);
    }

    /// Advance by `dt` real seconds while playing; auto-stop at the end.
    /// Returns `true` when playback reached the end on this tick.
    pub fn advance(&mut self, dt: f64) -> bool {
        if !self.playing || !dt.is_finite() || dt <= 0.0 {
            return false;
        }
        let next = self.position + dt * self.speed;
        if !next.is_finite() || next >= self.duration {
            self.position = self.duration;
            self.playing = false;
            return true;
        }
        self.position = next;
        false
    }

    #[cfg(test)]
    pub fn toggle_play(&mut self) {
        self.playing = !self.playing;
        // Pressing play at the very end restarts from the top.
        if self.playing && self.position >= self.duration {
            self.position = 0.0;
        }
    }

    /// Zero-based frame index of the current position.
    pub fn frame_index(&self) -> i64 {
        (self.position * self.fps).round() as i64
    }

    /// Total frame count of the nominal clip.
    pub fn frame_count(&self) -> i64 {
        (self.duration * self.fps).round() as i64
    }

    /// `m:ss.t / m:ss.t` current / total readout.
    pub fn label(&self) -> String {
        format!("{} / {}", fmt_secs(self.position), fmt_secs(self.duration))
    }

    /// `frame N/M` readout for frame stepping.
    pub fn frame_label(&self) -> String {
        format!(
            "frame {}/{}",
            self.frame_index().clamp(0, self.frame_count()),
            self.frame_count()
        )
    }

    /// `m:ss.t` — the current time alone, for rows too narrow for the full
    /// `current / total` label (the replay transport's last resort).
    pub fn compact_label(&self) -> String {
        fmt_secs(self.position)
    }
}

/// `m:ss.d` formatting for the timeline label.
fn fmt_secs(secs: f64) -> String {
    let total = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
    let mins = (total / 60.0) as u32;
    let rest = total - mins as f64 * 60.0;
    format!("{mins}:{rest:04.1}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_seek_clamps_into_the_clip() {
        let mut t = ReplayTimeline::new(8.0, 15.0);
        t.seek(-3.0);
        assert_eq!(t.position, 0.0);
        t.seek(99.0);
        assert_eq!(t.position, 8.0);
        t.seek(2.5);
        assert_eq!(t.position, 2.5);
    }

    #[test]
    fn timeline_ignores_non_finite_inputs() {
        let mut t = ReplayTimeline::new(8.0, 15.0);
        t.seek(2.5);
        t.seek(f64::NAN);
        t.seek(f64::INFINITY);
        t.seek(f64::NEG_INFINITY);
        assert_eq!(t.position, 2.5);

        t.set_speed(0.5);
        t.set_speed(f64::NAN);
        t.set_speed(f64::INFINITY);
        t.set_speed(f64::NEG_INFINITY);
        assert_eq!(t.speed, 0.5);

        t.playing = true;
        assert!(!t.advance(f64::NAN));
        assert!(!t.advance(f64::INFINITY));
        assert!(!t.advance(f64::NEG_INFINITY));
        assert_eq!(t.position, 2.5);
        assert!(t.playing);

        let sanitized = ReplayTimeline::new(f64::NAN, f64::INFINITY);
        assert_eq!(sanitized.duration, 0.0);
        assert_eq!(sanitized.fps, DEFAULT_FPS as f64);
    }

    #[test]
    fn timeline_frame_steps_are_frame_accurate() {
        let mut t = ReplayTimeline::new(8.0, 30.0);
        t.step_frames(1);
        assert!((t.position - 1.0 / 30.0).abs() < 1e-12);
        assert_eq!(t.frame_index(), 1);
        t.step_frames(-1);
        assert_eq!(t.position, 0.0);
        assert_eq!(t.frame_index(), 0);
        // Stepping below zero clamps instead of going negative.
        t.step_frames(-5);
        assert_eq!(t.position, 0.0);
        // … and above the end clamps to the last frame.
        t.seek(7.9);
        t.step_frames(100);
        assert_eq!(t.position, 8.0);
        assert_eq!(t.frame_index(), t.frame_count());
    }

    #[test]
    fn timeline_speed_scales_advancement_and_clamps() {
        let mut t = ReplayTimeline::new(10.0, 10.0);
        t.set_speed(0.5);
        t.playing = true;
        assert!(!t.advance(1.0), "0.5x over 1 s moves 0.5 s");
        assert!((t.position - 0.5).abs() < 1e-12);

        t.set_speed(0.1);
        t.advance(2.0);
        assert!((t.position - 0.7).abs() < 1e-12);

        // Out-of-range speeds clamp into the safe band.
        t.set_speed(0.0);
        assert_eq!(t.speed, 0.05);
        t.set_speed(100.0);
        assert_eq!(t.speed, 8.0);

        // Paused timelines never advance.
        t.playing = false;
        let before = t.position;
        t.advance(5.0);
        assert_eq!(t.position, before);
    }

    #[test]
    fn timeline_stops_at_the_end_and_restart_plays_from_zero() {
        let mut t = ReplayTimeline::new(2.0, 10.0);
        t.set_speed(1.0);
        t.playing = true;
        assert!(!t.advance(1.5));
        assert!(t.advance(1.0), "reaching the end reports finished");
        assert_eq!(t.position, 2.0);
        assert!(!t.playing, "playback auto-stops at the end");

        // Pressing play again restarts from the top.
        t.toggle_play();
        assert!(t.playing);
        assert_eq!(t.position, 0.0);
    }

    #[test]
    fn timeline_labels_show_current_total_and_frame() {
        let mut t = ReplayTimeline::new(8.0, 15.0);
        t.seek(3.0);
        t.set_speed(0.25);
        assert_eq!(t.label(), "0:03.0 / 0:08.0");
        assert_eq!(t.frame_label(), "frame 45/120");
        // The compact form is the current time alone.
        assert_eq!(t.compact_label(), "0:03.0");
    }

    #[test]
    fn offered_speeds_cover_the_required_set() {
        assert_eq!(REPLAY_SPEEDS, [0.1, 0.25, 0.5, 1.0]);
    }
}
