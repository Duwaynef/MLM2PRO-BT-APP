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
mod pump;
mod source;
mod timeline;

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

#[cfg(test)]
pub(crate) use clip::tests as clip_tests;
pub use clip::{ClipFrames, ClipInfo};
pub(crate) use ffmpeg::{find_ffmpeg_for_host, warm_up};
#[allow(unused_imports)]
pub use ffmpeg::{
    default_ffmpeg_fallback_dirs, file_args, live_args, resolve_ffmpeg, RtspTransport,
};
#[allow(unused_imports)]
pub use pump::{kill_all_live_pumps, Frame, FramePump, FrameQueue, PumpStatus};
pub use source::{
    CameraSpec, LiveStreamInfo, LiveVideoSource, ShotClipAnnouncement, ShotClipDownload,
    ShotClipSource, VideoFuture,
};
#[allow(unused_imports)]
pub use timeline::{ReplayTimeline, REPLAY_SPEEDS};
