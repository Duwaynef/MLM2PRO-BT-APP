//! Video decoding shared by all launch monitors — **no C-library FFI**.
//!
//! Every frame the app shows (live RTSP alignment feed, post-shot replay) is
//! produced by an `ffmpeg` **subprocess** that pipes raw `rgb24` frames to our
//! stdout. The parent process only ever moves bytes; there is no `libav*`
//! linkage, so nothing can break the build when a system codec library moves.
//!
//! Where the video comes from is up to the launch monitor driver, through
//! [`LiveVideoSource`] (RTSP) and [`ShotClipSource`] (post-shot downloads).
//!
//! Two pump flavours share one frame queue:
//!
//! * [`FramePump::start_live_with`] — RTSP from the URL the driver
//!   reports in [`LiveStreamInfo`]. TCP interleaved RTP first, with a UDP fallback transport when the device's
//!   RTSP server refuses or stalls TCP, plus a start timeout so a dead stream
//!   surfaces as an error instead of a black rectangle forever.
//! * [`FramePump::start_file`] — a downloaded shot video. Decoding is
//!   **pump-paced**: the reader loop waits on a condition variable between
//!   frames ([`FramePump::set_speed`] scales the interval), which makes
//!   0.1x…1.0x playback speeds and pause exact without `libav` timestamps.
//!   Seeking kills the child and restarts it at the new offset (`-ss`).
//!
//! [`ClipFrames`] holds all frames of a downloaded clip, for scrubbing.

mod clip;
mod ffmpeg;
pub mod hardware;
pub mod memtrace;
mod pump;
mod source;
mod timeline;

// Replay children start at below-normal priority (see `ffmpeg.rs`); the
// impact re-encode outside this module reaches the helper through here.
pub(crate) use ffmpeg::spawn_replay_child;

use std::time::Duration;

/// Default decode frame rate for both live and replay pumps.
pub const DEFAULT_FPS: u32 = 15;
/// Decode width of clips whose own size is unknown.
pub const DEFAULT_WIDTH: u32 = 640;
/// Decode height of clips whose own size is unknown.
pub const DEFAULT_HEIGHT: u32 = 360;
/// Frames buffered between the decoder and the UI. Overflow drops the oldest
/// so a slow UI can never make the displayed video fall further behind.
pub const FRAME_QUEUE_CAP: usize = 4;
/// How long a pump may produce nothing before the UI reports it as stalled.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(6);
/// A decoder that connects but delivers no frame within this window is
/// reported as failed instead of hanging in "Starting decoder…" forever
/// (ffmpeg 9.x has no usable CLI socket timeout for the RTSP demuxer, so the
/// bound lives here instead of in the child's argv).
pub const START_TIMEOUT: Duration = Duration::from_secs(8);

/// Test hook: the stall and silent-start bounds a test shortened, so the
/// watchdogs run inside a test instead of taking minutes.
#[cfg(test)]
static TIMEOUT_OVERRIDE: std::sync::Mutex<Option<(Duration, Duration)>> =
    std::sync::Mutex::new(None);

/// The stall bound: [`STALL_TIMEOUT`], or what a test shortened it to.
pub(crate) fn stall_timeout() -> Duration {
    #[cfg(test)]
    if let Some((stall, _)) = *TIMEOUT_OVERRIDE.lock().unwrap() {
        return stall;
    }
    STALL_TIMEOUT
}

/// The silent-start bound: [`START_TIMEOUT`], or what a test shortened it to.
pub(crate) fn start_timeout() -> Duration {
    #[cfg(test)]
    if let Some((_, start)) = *TIMEOUT_OVERRIDE.lock().unwrap() {
        return start;
    }
    START_TIMEOUT
}

/// Test hook: shortens both bounds for as long as the guard lives.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn shorten_timeouts_for_tests(stall: Duration, start: Duration) -> TimeoutsGuard {
    *TIMEOUT_OVERRIDE.lock().unwrap() = Some((stall, start));
    TimeoutsGuard
}

/// Restores [`STALL_TIMEOUT`] and [`START_TIMEOUT`] on drop.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) struct TimeoutsGuard;

#[cfg(test)]
impl Drop for TimeoutsGuard {
    fn drop(&mut self) {
        *TIMEOUT_OVERRIDE.lock().unwrap() = None;
    }
}

#[cfg(test)]
pub(crate) use clip::tests as clip_tests;
#[cfg(test)]
pub(crate) use clip::{
    dims_recording_paused_for_tests, dims_test_lock_for_tests, first_run_dims_for_tests,
    freeze_dims_for_tests, pause_dims_recording_for_tests,
};
/// Test hooks of the private `ffmpeg` module, for tests outside `video/`.
/// The failure-flag lock is platform-neutral and some tests on every surface
/// need it, so it is re-exported everywhere; the reset and the stub script
/// serve only the Unix-only pump tests and stay Unix-only.
#[cfg(test)]
pub(crate) use ffmpeg::lock_for_tests;
#[cfg(all(test, unix))]
pub(crate) use ffmpeg::{reset_hwaccel_failed_for_tests, stub_ffmpeg_script};
pub use clip::{preset_dims, remember_dims, ClipFrames, ClipInfo};
pub(crate) use ffmpeg::{find_ffmpeg_for_host, warm_up};
#[allow(unused_imports)]
pub use ffmpeg::{
    default_ffmpeg_fallback_dirs, file_args, live_args, resolve_ffmpeg, RtspTransport,
};
#[allow(unused_imports)]
pub use pump::{
    kill_all_live_pumps, yuv420_to_rgb, Frame, FramePump, FrameQueue, PumpStatus, YuvColor,
};
pub use source::{
    CameraSpec, LiveStreamInfo, LiveVideoSource, ShotClipAnnouncement, ShotClipDownload,
    ShotClipSource, VideoFuture,
};
#[allow(unused_imports)]
pub use timeline::{ReplayTimeline, REPLAY_SPEEDS};

#[cfg(test)]
mod tests {
    /// The re-exports of the `ffmpeg` test hooks must match their callers:
    /// `lock_for_tests` is used by tests that are not Unix-gated outside
    /// `video/` (the hardware-detection tests and the alignment window's
    /// tests), so a Unix gate on its re-export breaks the Windows test build
    /// — which is exactly what happened once. The stub script is a shell
    /// script and its re-export stays Unix.
    #[test]
    fn the_test_hook_re_exports_match_their_callers() {
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/video/mod.rs"),
        )
        .unwrap();
        let mut last_cfg = String::new();
        let mut lock_gated_unix = None;
        let mut stub_gated_unix = None;
        for line in src.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("#[cfg") {
                last_cfg = trimmed.to_string();
                continue;
            }
            if trimmed.starts_with("pub(crate) use ffmpeg::") {
                let unix = last_cfg.contains("unix");
                let names = trimmed
                    .trim_start_matches("pub(crate) use ffmpeg::")
                    .trim_end_matches(';')
                    .trim_start_matches('{')
                    .trim_end_matches('}');
                for name in names.split(',').map(str::trim) {
                    match name {
                        "lock_for_tests" => lock_gated_unix = Some(unix),
                        "stub_ffmpeg_script" => stub_gated_unix = Some(unix),
                        _ => {}
                    }
                }
                last_cfg.clear();
                continue;
            }
            if !trimmed.is_empty() && !trimmed.starts_with("//") {
                // Any other item: a cfg above it no longer applies.
                last_cfg.clear();
            }
        }
        assert_eq!(
            lock_gated_unix,
            Some(false),
            "lock_for_tests must be re-exported without a Unix gate: \
             tests that are not Unix-gated outside video/ use it, and a \
             Unix gate breaks the Windows test build"
        );
        assert_eq!(
            stub_gated_unix,
            Some(true),
            "stub_ffmpeg_script writes a shell script; its re-export stays Unix"
        );
    }
}
