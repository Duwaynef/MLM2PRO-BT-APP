//! Where video comes from: interfaces a launch monitor driver implements so the
//! shared pumps and the shot store need no device protocol knowledge.

use futures::future::BoxFuture;
use std::path::PathBuf;

/// Owned future returned by the object-safe video interfaces.
pub type VideoFuture<T> = BoxFuture<'static, T>;

/// One camera a device offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraSpec {
    pub id: u8,
    pub label: &'static str,
}

/// A live stream the device is currently serving; `url` is ready to hand to
/// [`FramePump::start_live_with`](super::FramePump::start_live_with).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveStreamInfo {
    pub camera_id: u8,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub url: String,
}

/// A clip the device recorded for a shot and offers for download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShotClipAnnouncement {
    /// Device-side file name. Untrusted: sanitise before using it locally.
    pub file_name: String,
    pub fps: u32,
    /// Index of the frame showing impact.
    pub shot_frame: u32,
}

/// A clip that was completely downloaded.
#[derive(Clone, Debug, PartialEq)]
pub struct ShotClipDownload {
    pub path: PathBuf,
    pub bytes: u64,
    pub fps: u32,
    /// Which angle slot of the shot this clip belongs to (`1` = first angle,
    /// `2` = second angle, e.g. the MLM2PRO's Impact Vision clip). `None`
    /// lets the shot store fill the first free slot.
    pub angle: Option<u8>,
    /// Id of the stored shot the clip was announced for. `None` means the newest
    /// one, which may be another by the time a download is finished.
    pub shot_id: Option<String>,
    /// The swing video's impact frame, as the unit announced it with the clip
    /// (`9012` ShotFrame): a 0-based index into the stored clip's own frames
    /// — the stored clip is the announced file, copied verbatim. The compare
    /// view lines two shots up at it instead of guessing the middle frame.
    /// `None` when the announcement carried none, or the clip is not the
    /// swing video, or the source cannot say which frame is the impact.
    pub impact_frame: Option<u32>,
    /// The shot's Impact Vision extras read from the same RIFF zip (the
    /// quality flags, and once stored, the per-frame detections): written
    /// beside the shot's clips, never into the mp4. `None` when the zip
    /// carried no readable data.
    pub overlay: Option<crate::impact_overlay::ImpactOverlay>,
    /// The shot's compact record from the same RIFF zip (the exit velocity
    /// components, the unit's impact frame on the burst, the capture times,
    /// the detections and the quality flags): stored in the shot's own JSON.
    /// `None` when the zip carried nothing readable. Boxed: the record is
    /// hundreds of bytes and this struct rides in three enums.
    pub details: Option<Box<crate::shot_details::ShotDetails>>,
}

/// Live video control. Starting and stopping are requests: the outcome shows up
/// in [`active_stream`](Self::active_stream).
#[allow(dead_code)] // The alignment window still reads `Mlm2ProState::camera_streams` itself.
pub trait LiveVideoSource: Send + Sync {
    fn cameras(&self) -> &'static [CameraSpec];
    fn active_stream(&self, camera_id: u8) -> Option<LiveStreamInfo>;
    fn start_stream(&self, camera_id: u8);
    fn stop_stream(&self, camera_id: u8);
    fn stop_all_streams(&self);
}

/// Post-shot clip download.
pub trait ShotClipSource: Send + Sync {
    /// Download `clip` to `dest`. `dest` must only appear once complete.
    fn fetch_clip(
        &self,
        clip: ShotClipAnnouncement,
        dest: PathBuf,
    ) -> VideoFuture<anyhow::Result<ShotClipDownload>>;
}
