//! `ffmpeg` subprocess frame pump, bounded frame queue, and live-pump registry.

use std::collections::VecDeque;
use std::io::Read;
use std::process::{Child, Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::ffmpeg::{
    file_args, find_ffmpeg_for_host, hwaccel_failed, hwaccel_name, live_args, mark_hwaccel_failed,
    RtspTransport,
};
use super::{stall_timeout, start_timeout, FRAME_QUEUE_CAP};
#[cfg(test)]
use super::{STALL_TIMEOUT, START_TIMEOUT};

/// Maximum trailing stderr bytes retained per `ffmpeg` subprocess.
const STDERR_RING_CAP: usize = 1024;

/// One decoded frame, owned by the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// The frame's pixels: packed `rgb24` (`width * height * 3` bytes), or a
    /// `yuv420p`/`yuvj420p` buffer (`width * height * 3 / 2` bytes) when
    /// [`Self::yuv`] says so. When [`Self::compressed`], these bytes are the
    /// lossless compression of that buffer instead, and
    /// [`Frame::decompress_into`] gives the pixels back.
    pub rgb: Vec<u8>,
    /// How colour is read out of the pixels when they are not plain RGB:
    /// the range and matrix the file's own `rgb24` decode would use, so the
    /// compact store and the sharp decode cannot jump in colour.
    pub yuv: Option<YuvColor>,
    /// Whether [`Self::rgb`] holds the lossless compression of the frame's
    /// pixels rather than the pixels themselves (the "Lossless compression"
    /// choice in the replay player).
    pub compressed: bool,
    /// Monotonic production counter (used to spot a stalled decoder).
    pub seq: u64,
}

/// The colour a stored YUV frame carries: full or studio range, and the
/// BT.601 or BT.709 matrix — exactly what the clip's `rgb24` decode uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YuvColor {
    /// `true` for full range (`yuvj420p`, `color_range=pc`).
    pub full: bool,
    /// `true` for the BT.709 matrix, `false` for BT.601.
    pub bt709: bool,
}

impl Frame {
    /// Checked byte length for an `rgb24` frame of this geometry (`None` on
    /// arithmetic overflow).
    pub(crate) fn checked_byte_len(width: u32, height: u32) -> Option<usize> {
        (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(3))
    }

    /// Bytes one frame of this geometry occupies in the given packing
    /// (`0` on overflow): `yuv420p` holds one and a half bytes per pixel,
    /// RGB all three.
    pub(crate) fn store_byte_len(width: u32, height: u32, yuv: bool) -> Option<usize> {
        if width == 0 || height == 0 {
            return None;
        }
        Self::checked_byte_len(width, height).map(|len| if yuv { len / 2 } else { len })
    }

    /// Bytes a single frame of this geometry occupies (`0` on overflow).
    #[cfg(test)]
    pub fn byte_len(width: u32, height: u32) -> usize {
        Self::checked_byte_len(width, height).unwrap_or(0)
    }

    /// `true` when the pixel buffer matches the declared geometry exactly,
    /// in whichever packing [`Self::yuv`] names. A compressed frame's buffer
    /// is only checked to be there: its exact size is verified when it is
    /// decompressed. Guards every `egui::ColorImage::from_rgb` call — a short
    /// buffer would panic deep inside egui instead of here.
    pub fn geometry_ok(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        if self.compressed {
            return !self.rgb.is_empty();
        }
        Self::store_byte_len(self.width, self.height, self.yuv.is_some())
            .is_some_and(|len| self.rgb.len() == len)
    }

    /// Bytes the frame's pixels occupy unpacked.
    pub fn raw_len(&self) -> usize {
        Self::store_byte_len(self.width, self.height, self.yuv.is_some()).unwrap_or(0)
    }

    /// The frame's unpacked pixels into `out`: the stored bytes when they are
    /// the pixels, the lossless decompression when they are not. `false` on a
    /// corrupted compressed buffer, which the caller skips instead of showing.
    /// The decompress time of every shown frame is counted, and the average
    /// logged now and then, so the cost of the choice is visible in the log.
    pub fn decompress_into(&self, out: &mut Vec<u8>) -> bool {
        out.clear();
        if !self.compressed {
            out.extend_from_slice(&self.rgb);
            return true;
        }
        let started = std::time::Instant::now();
        let raw_len = self.raw_len();
        if raw_len == 0 {
            return false;
        }
        out.resize(raw_len, 0);
        let result = match lz4_flex::decompress_into(&self.rgb, out) {
            // Only a buffer that came out whole is the frame.
            Ok(n) if n == raw_len => {
                delta_decode_pixels(out, self.width, self.height, self.yuv.is_some());
                true
            }
            _ => false,
        };
        if result {
            let millis = started.elapsed().as_nanos() as u64;
            DECOMP_NANOS.fetch_add(millis, Ordering::SeqCst);
            let shown = DECOMP_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
            if shown.is_multiple_of(25) {
                let total = DECOMP_NANOS.load(Ordering::SeqCst);
                crate::crash::log_debug(&format!(
                    "Video mem: preload decompress: average {:.1} ms per shown frame over {} frames",
                    total as f64 / shown as f64 / 1_000_000.0,
                    shown
                ));
            }
        }
        result
    }
}

/// How many frames were shown from the stores, and how long their
/// decompressions took in total (nanoseconds), for the average the log gives.
static DECOMP_COUNT: AtomicU64 = AtomicU64::new(0);
static DECOMP_NANOS: AtomicU64 = AtomicU64::new(0);

/// The delta filter the compression runs first: every byte becomes its
/// difference from the byte before it in the same row, the row's first byte
/// unchanged. Exactly reversible by the prefix sum, and it keeps the runs
/// lz4 looks for short and many — video rows are nearly flat between
/// details, so the filter clearly earns its keep. Rows follow the pixel
/// packing: interleaved RGB rows of `width * 3` bytes, or, for a YUV frame,
/// each plane's own rows (the luma plane at full width, the chroma planes at
/// half).
pub fn delta_encode_pixels(pixels: &mut [u8], width: u32, height: u32, yuv: bool) {
    if yuv {
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w / 2, h / 2);
        delta_encode(&mut pixels[0..w * h], w);
        delta_encode(&mut pixels[w * h..w * h + cw * ch], cw);
        delta_encode(&mut pixels[w * h + cw * ch..], cw);
    } else {
        delta_encode(pixels, width as usize * 3);
    }
}

/// [`delta_encode_pixels`] backwards, byte for byte.
pub fn delta_decode_pixels(pixels: &mut [u8], width: u32, height: u32, yuv: bool) {
    if yuv {
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w / 2, h / 2);
        delta_decode(&mut pixels[0..w * h], w);
        delta_decode(&mut pixels[w * h..w * h + cw * ch], cw);
        delta_decode(&mut pixels[w * h + cw * ch..], cw);
    } else {
        delta_decode(pixels, width as usize * 3);
    }
}

fn delta_encode(pixels: &mut [u8], row_len: usize) {
    for row in pixels.chunks_mut(row_len.max(1)) {
        for i in (1..row.len()).rev() {
            row[i] = row[i].wrapping_sub(row[i - 1]);
        }
    }
}

fn delta_decode(pixels: &mut [u8], row_len: usize) {
    for row in pixels.chunks_mut(row_len.max(1)) {
        for i in 1..row.len() {
            row[i] = row[i].wrapping_add(row[i - 1]);
        }
    }
}

/// One frame's pixels, losslessly compressed for the store: the delta filter
/// first, then lz4 (pure Rust, no C). The same resolution and packing the
/// mode chose — compression only changes how the bytes sit in memory.
pub fn compress_pixels(pixels: &[u8], width: u32, height: u32, yuv: bool) -> Vec<u8> {
    let mut delta = pixels.to_vec();
    delta_encode_pixels(&mut delta, width, height, yuv);
    // A plain block, not the size-prefixed frame: the geometry already says
    // how big the pixels are, and `decompress_into` fills exactly that.
    lz4_flex::compress(&delta)
}

/// Convert a `yuv420p`/`yuvj420p` buffer to packed `rgb24`, the way the
/// file's own `rgb24` decode does: studio range scales luma by 255/219 and
/// chroma by 255/224 after the offsets, full range is linear; the BT.601 or
/// BT.709 matrix picks the coefficients. Chroma is upsampled bilinearly
/// between its 2x2 samples, the cheap display-time conversion.
pub fn yuv420_to_rgb(yuv: &[u8], width: u32, height: u32, color: YuvColor, out: &mut Vec<u8>) {
    let w = width as usize;
    let h = height as usize;
    out.clear();
    // The chroma planes need at least one sample each: a 1-pixel side has none.
    if w < 2 || h < 2 {
        return;
    }
    let cw = w / 2;
    let ch = h / 2;
    let Some(px) = w.checked_mul(h) else {
        return;
    };
    let Some(rgb_len) = px.checked_mul(3) else {
        return;
    };
    let needed = cw
        .checked_mul(ch)
        .and_then(|c| c.checked_mul(2))
        .and_then(|c| px.checked_add(c));
    match needed {
        Some(needed) if yuv.len() >= needed => {}
        _ => return,
    }
    out.reserve(rgb_len);
    let (u_at, v_at) = (px, px + cw * ch);
    // Range scaling: studio keeps 16..235 luma and 16..240 chroma.
    let (yl, cl) = if color.full {
        (1.0_f32, 1.0_f32)
    } else {
        (255.0 / 219.0, 255.0 / 224.0)
    };
    let yo = if color.full { 0.0 } else { 16.0 };
    // Matrix coefficients on the scaled, offset chroma.
    let (ru, gv, gu, bv) = if color.bt709 {
        (1.5748_f32, 0.4681_f32, 0.1873_f32, 1.8556_f32)
    } else {
        (1.402_f32, 0.714136_f32, 0.344136_f32, 1.772_f32)
    };
    out.resize(rgb_len, 0);
    for y in 0..h {
        // Bilinear chroma rows: sample (i, j) sits over pixel (2i, 2j).
        let cy = (y as f32) * 0.5;
        let j0 = (cy.floor() as usize).min(ch.saturating_sub(1));
        let j1 = (j0 + 1).min(ch.saturating_sub(1));
        let fy = cy - j0 as f32;
        let row_u = y * w;
        for x in 0..w {
            let cx = (x as f32) * 0.5;
            let i0 = (cx.floor() as usize).min(cw.saturating_sub(1));
            let i1 = (i0 + 1).min(cw.saturating_sub(1));
            let fx = cx - i0 as f32;
            let u00 = yuv[u_at + j0 * cw + i0] as f32;
            let u10 = yuv[u_at + j0 * cw + i1] as f32;
            let u01 = yuv[u_at + j1 * cw + i0] as f32;
            let u11 = yuv[u_at + j1 * cw + i1] as f32;
            let v00 = yuv[v_at + j0 * cw + i0] as f32;
            let v10 = yuv[v_at + j0 * cw + i1] as f32;
            let v01 = yuv[v_at + j1 * cw + i0] as f32;
            let v11 = yuv[v_at + j1 * cw + i1] as f32;
            let du =
                (u00 * (1.0 - fx) + u10 * fx) * (1.0 - fy) + (u01 * (1.0 - fx) + u11 * fx) * fy;
            let dv =
                (v00 * (1.0 - fx) + v10 * fx) * (1.0 - fy) + (v01 * (1.0 - fx) + v11 * fx) * fy;
            let yy = ((yuv[row_u + x] as f32) - yo) * yl;
            let uu = (du - 128.0) * cl;
            let vv = (dv - 128.0) * cl;
            let at = (y * w + x) * 3;
            out[at] = (yy + ru * vv).clamp(0.0, 255.0) as u8;
            out[at + 1] = (yy - gu * uu - gv * vv).clamp(0.0, 255.0) as u8;
            out[at + 2] = (yy + bv * uu).clamp(0.0, 255.0) as u8;
        }
    }
}

/// Lifecycle state surfaced in the UI so a missing `ffmpeg` or a dead stream
/// is explained instead of showing a black rectangle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PumpStatus {
    /// No `ffmpeg` on `PATH`; decoding is impossible.
    FfmpegMissing,
    /// The child was spawned but has not produced a frame yet.
    Starting,
    /// Frames are flowing.
    Running,
    /// The child exited or could not be spawned.
    Failed(String),
    /// Nothing new for [`STALL_TIMEOUT`].
    Stalled,
    /// A file clip decoded to its end.
    Finished,
    /// Stopped by the user / disconnect.
    Stopped,
}

impl PumpStatus {
    /// Short human label for the status line.
    pub fn label(&self) -> String {
        match self {
            PumpStatus::FfmpegMissing => "Video needs FFmpeg, which is not installed".to_string(),
            PumpStatus::Starting => "Starting video…".to_string(),
            PumpStatus::Running => "Live".to_string(),
            // The reason is technical and goes to the log, see `log_problem`.
            PumpStatus::Failed(_) => "The video could not be shown".to_string(),
            PumpStatus::Stalled => "No picture right now".to_string(),
            PumpStatus::Finished => "End of clip".to_string(),
            PumpStatus::Stopped => "Stopped".to_string(),
        }
    }

    /// `true` when the pump can still produce frames.
    pub fn is_live(&self) -> bool {
        matches!(self, PumpStatus::Running | PumpStatus::Starting)
    }
}

/// Test hook: what a pump run's reader thread reports to a watching test
/// ([`FramePump::report_progress_for_tests`]), so the test can wait for the
/// run's progress on a channel instead of racing the wall clock.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PumpEvent {
    /// The reader started the run's child and parked it in the run's slot;
    /// `spawned_at` is recorded (when the run is still the active one). Sent
    /// after the record, so a test that receives it sees the recorded state.
    Spawned,
    /// The reader is done with the run's child: reaped — killed and waited
    /// for — or the spawn itself failed. Nothing of the child outlives it.
    ChildSettled,
}

/// Reap a child that ended on its own, for its exit status: `try_wait` first,
/// then a short poll so a child that is somehow still alive at EOF is killed
/// instead of hanging the reader. `None` when it had to be killed.
pub(crate) fn reap_child(child: &mut Child) -> Option<std::process::ExitStatus> {
    // The peak is read while the process still exists: a short-lived child's
    // high-water mark is not lost with it.
    crate::video::memtrace::track_reaping(child.id());
    let status = reap_child_inner(child);
    crate::video::memtrace::track_done(child.id());
    status
}

fn reap_child_inner(child: &mut Child) -> Option<std::process::ExitStatus> {
    if let Ok(Some(status)) = child.try_wait() {
        return Some(status);
    }
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
    }
    crate::video::memtrace::track_reaping(child.id());
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// Bounded queue of decoded frames shared between the decoder thread and the UI.
#[derive(Default)]
pub struct FrameQueue {
    frames: VecDeque<Frame>,
    /// Recycled RGB buffers from evicted/superseded frames to avoid redundant
    /// heap allocations in the reader loop.
    recycle: Vec<Vec<u8>>,
    cap: usize,
    dropped: u64,
}

impl FrameQueue {
    pub fn new(cap: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            recycle: Vec::new(),
            cap: cap.max(1),
            dropped: 0,
        }
    }

    fn recycle_buf(&mut self, buf: Vec<u8>) {
        if !buf.is_empty() && self.recycle.len() < self.cap {
            self.recycle.push(buf);
        }
    }

    /// Take a recycled RGB buffer of `expected_len` bytes, if one is available.
    pub(crate) fn take_recycled(&mut self, expected_len: usize) -> Option<Vec<u8>> {
        while let Some(buf) = self.recycle.pop() {
            if buf.len() == expected_len {
                return Some(buf);
            }
        }
        None
    }

    /// Push a frame, evicting the oldest when the queue is full.
    pub fn push(&mut self, frame: Frame) {
        if self.frames.len() >= self.cap {
            if let Some(evicted) = self.frames.pop_front() {
                self.recycle_buf(evicted.rgb);
                self.dropped += 1;
            }
        }
        self.frames.push_back(frame);
    }

    /// Take the newest buffered frame and discard any older buffered frames so
    /// live feeds never step backwards in time.
    pub fn pop_latest(&mut self) -> Option<Frame> {
        let latest = self.frames.pop_back()?;
        while let Some(stale) = self.frames.pop_front() {
            self.recycle_buf(stale.rgb);
            self.dropped += 1;
        }
        Some(latest)
    }

    /// Take the oldest buffered frame (FIFO), preserving frame order for
    /// paced file replay.
    pub fn pop_front(&mut self) -> Option<Frame> {
        self.frames.pop_front()
    }

    /// Frames currently buffered.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// `true` when no decoded frames are currently buffered.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Frames discarded because the UI could not keep up.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.recycle.clear();
    }
}

/// Continuously drain an `ffmpeg` stderr pipe into a bounded ring buffer so
/// verbose RTSP/HEVC warnings can never fill the OS pipe buffer and deadlock
/// the child process.
fn drain_stderr_ring(reader: &mut impl Read, cap: usize) -> String {
    let cap = cap.max(1);
    let mut ring: VecDeque<u8> = VecDeque::with_capacity(cap);
    let mut chunk = [0u8; 512];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let slice = if n >= cap {
                    ring.clear();
                    &chunk[n - cap..n]
                } else {
                    let overflow = (ring.len() + n).saturating_sub(cap);
                    if overflow > 0 {
                        ring.drain(..overflow);
                    }
                    &chunk[..n]
                };
                ring.extend(slice.iter().copied());
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let bytes: Vec<u8> = ring.into_iter().collect();
    String::from_utf8_lossy(&bytes)
        .replace(['\r', '\n'], " ")
        .trim()
        .to_string()
}

/// Shared, lock-protected pump state.
struct PumpInner {
    queue: FrameQueue,
    status: PumpStatus,
    last_frame: Instant,
    /// When the current child was running (bounds silent starts). `None` while
    /// the system is still starting it.
    spawned_at: Option<Instant>,
    produced: u64,
    /// Monotonic generation tag for the active run; prevents a stopping reader
    /// thread from mutating state belonging to a restarted run.
    run_id: u64,
    /// `true` for live RTSP pumps (uses `pop_latest` and registers in
    /// `LIVE_RUNS`); `false` for local file replay pumps (FIFO `pop_front`).
    is_live: bool,
    /// Seconds between emitted frames while pacing a file (`None` = live).
    frame_interval: Option<Duration>,
    /// Effective clip frame rate for replay pacing (`set_speed` rescales
    /// [`Self::frame_interval`] from it).
    pace_fps: f64,
    paused: bool,
    /// Synchronized stop flag for the active run (paired with `Condvar`
    /// notifications so stop/restart wakes immediately).
    stop: bool,
}

/// A running (or stoppable) `ffmpeg` frame pump.
///
/// Deliberately **not** `Clone`: the reader thread that owns the child
/// process must be stoppable from exactly one place. The pump is pure `std`
/// (threads + blocking pipes, no Tokio): the egui UI thread has no Tokio
/// reactor, and spawning `tokio::process` children from it panics with
/// "there is no reactor running".
pub struct FramePump {
    inner: Arc<Mutex<PumpInner>>,
    cvar: Arc<Condvar>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The current run's child, kept so [`FramePump::stop_inner`] can kill
    /// it and unblock a reader that is waiting on a stalled pipe.
    child_slot: Arc<Mutex<Option<Child>>>,
    /// `(url, width, height, fps)` of the last live start, kept so a failed
    /// live pump can be restarted on the fallback RTSP transport.
    last_live: Option<(String, u32, u32, u32)>,
    transport: RtspTransport,
    /// Test hook: the `ffmpeg` the pump runs instead of the one on the host.
    #[cfg(test)]
    test_ffmpeg: Option<std::path::PathBuf>,
    /// Test hook: the reader thread reports the run's progress on this
    /// channel (see [`PumpEvent`]), set per run with
    /// [`Self::report_progress_for_tests`]. `None` for every production pump.
    #[cfg(test)]
    progress: Option<std::sync::mpsc::Sender<PumpEvent>>,
}

/// What a file pump retries with: the file and the frame rate to turn the
/// frames already shown into a seek offset.
struct RetryFile {
    path: String,
    start_secs: f64,
    fps: u32,
}

impl Default for FramePump {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            inner: Arc::new(Mutex::new(PumpInner {
                queue: FrameQueue::new(FRAME_QUEUE_CAP),
                status: PumpStatus::Stopped,
                last_frame: now,
                spawned_at: None,
                produced: 0,
                run_id: 0,
                is_live: true,
                frame_interval: None,
                pace_fps: 0.0,
                paused: false,
                stop: false,
            })),
            cvar: Arc::new(Condvar::new()),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            child_slot: Arc::new(Mutex::new(None)),
            last_live: None,
            transport: RtspTransport::Tcp,
            #[cfg(test)]
            test_ffmpeg: None,
            #[cfg(test)]
            progress: None,
        }
    }
}

impl Drop for FramePump {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

impl FramePump {
    /// Start decoding `url` (RTSP) on the given transport into the shared
    /// queue (TCP is the default; [`RtspTransport::Udp`] is the fallback).
    pub fn start_live_with(
        &mut self,
        url: &str,
        width: u32,
        height: u32,
        fps: u32,
        transport: RtspTransport,
    ) -> Result<(), String> {
        self.transport = transport;
        self.last_live = Some((url.to_string(), width, height, fps));
        {
            let mut guard = lock(&self.inner);
            guard.frame_interval = None;
            guard.pace_fps = 0.0;
            guard.is_live = true;
        }
        let args = live_args(url, width, height, fps, transport);
        self.spawn(
            args,
            width,
            height,
            true,
            None,
            crate::video::memtrace::Job::Playback,
        )
    }

    /// Restart the last live pump on the other RTSP transport (TCP ↔ UDP).
    /// Returns `false` when there is no live pump to retry (e.g. a file
    /// replay) — callers only invoke this after a failed live start.
    pub fn switch_to_fallback_transport(&mut self) -> bool {
        let Some((url, width, height, fps)) = self.last_live.clone() else {
            return false;
        };
        self.transport = self.transport.fallback();
        self.start_live_with(&url, width, height, fps, self.transport)
            .is_ok()
    }

    /// Start decoding a local file from `start_secs`, paced at `fps`.
    ///
    /// Hardware decoding is left out once it has failed in this run of the
    /// app; a file whose decoder starts and then fails is retried once without
    /// it, from where the frames stopped.
    pub fn start_file(
        &mut self,
        path: &str,
        start_secs: f64,
        width: u32,
        height: u32,
        fps: u32,
        job: crate::video::memtrace::Job,
    ) -> Result<(), String> {
        let args = file_args(
            path,
            start_secs,
            width,
            height,
            fps,
            !hwaccel_failed(),
            "rgb24",
        );
        self.last_live = None;
        {
            let mut guard = lock(&self.inner);
            guard.frame_interval = (fps > 0).then(|| Duration::from_secs_f64(1.0 / fps as f64));
            guard.pace_fps = fps as f64;
            guard.paused = false;
            guard.is_live = false;
        }
        self.spawn(
            args,
            width,
            height,
            false,
            Some(RetryFile {
                path: path.to_string(),
                start_secs,
                fps,
            }),
            job,
        )
    }

    /// Test hook: run this `ffmpeg` instead of the one on the host.
    #[cfg(all(test, unix))]
    pub(crate) fn set_ffmpeg_for_tests(&mut self, exe: std::path::PathBuf) {
        self.test_ffmpeg = Some(exe);
    }

    /// Test hook: the reader thread reports the next run's progress on `tx`
    /// — [`PumpEvent::Spawned`] once the child is parked and `spawned_at`
    /// recorded, [`PumpEvent::ChildSettled`] once the child is reaped or the
    /// spawn failed — so a test waits on the channel instead of the wall
    /// clock. Replaces any sender set before; unset runs report nothing.
    #[cfg(test)]
    pub(crate) fn report_progress_for_tests(&mut self, tx: std::sync::mpsc::Sender<PumpEvent>) {
        self.progress = Some(tx);
    }

    /// Set the replay speed (0.1x … 1.0x and beyond). Takes effect on the
    /// next frame; no restart needed. Ignores non-finite values.
    pub fn set_speed(&self, speed: f64) {
        if !speed.is_finite() {
            return;
        }
        let speed = speed.clamp(0.05, 8.0);
        let mut guard = lock(&self.inner);
        if guard.pace_fps.is_finite() && guard.pace_fps > 0.0 {
            guard.frame_interval = Some(Duration::from_secs_f64(1.0 / (guard.pace_fps * speed)));
            self.cvar.notify_all();
        }
    }

    /// Pause / resume the reader. While paused no frames are read, so the
    /// child back-pressures on the full pipe and the replay position freezes.
    pub fn set_paused(&self, paused: bool) {
        let mut guard = lock(&self.inner);
        guard.paused = paused;
        if !paused {
            // Avoid a false stall flash immediately after resuming a long pause.
            guard.last_frame = Instant::now();
        }
        self.cvar.notify_all();
    }

    /// `true` while the reader is gated by [`FramePump::set_paused`].
    pub fn is_paused(&self) -> bool {
        lock(&self.inner).paused
    }

    fn spawn(
        &mut self,
        args: Vec<String>,
        width: u32,
        height: u32,
        is_live: bool,
        retry: Option<RetryFile>,
        job: crate::video::memtrace::Job,
    ) -> Result<(), String> {
        if width == 0 || height == 0 {
            let msg = "invalid frame dimensions (width and height must be non-zero)".to_string();
            log_problem(&msg);
            lock(&self.inner).status = PumpStatus::Failed(msg.clone());
            return Err(msg);
        }
        let Some(frame_len) = Frame::checked_byte_len(width, height) else {
            let msg = "invalid frame dimensions (byte length overflow)".to_string();
            log_problem(&msg);
            lock(&self.inner).status = PumpStatus::Failed(msg.clone());
            return Err(msg);
        };

        #[cfg(test)]
        let test_exe = self.test_ffmpeg.clone();
        #[cfg(not(test))]
        let test_exe: Option<std::path::PathBuf> = None;
        let exe = test_exe.or_else(find_ffmpeg_for_host);
        let Some(exe) = exe else {
            // Surface the missing tool in the UI instead of failing silently.
            let mut guard = lock(&self.inner);
            guard.status = PumpStatus::FfmpegMissing;
            return Err(
                "ffmpeg not found (checked app folder, PATH, and standard install locations)"
                    .to_string(),
            );
        };
        // Whether the first attempt asks for hardware decoding, so a failed
        // one knows it is worth retrying without it. A platform that names no
        // decoder has nothing to retry from.
        let hwaccel_used =
            !is_live && retry.is_some() && !hwaccel_failed() && hwaccel_name().is_some();
        let retry_at = retry.as_ref().map(|file| (file.start_secs, file.fps));

        // The reader thread starts the child: once for the given arguments,
        // and once more without `-hwaccel` when a file's hardware decode
        // failed, at the offset below. The clip's name comes from the args'
        // own `-i`, so the memory log names the file the child reads.
        let job_name = args
            .iter()
            .position(|arg| arg == "-i")
            .and_then(|pos| args.get(pos + 1))
            .map(|path| {
                std::path::Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.clone())
            })
            .unwrap_or_default();
        // The file pump is replay work: below-normal priority, so audio and
        // the UI take the CPU first. The live pump (the alignment and preview
        // cameras) is real-time and keeps the normal priority.
        let low_priority = !is_live;
        let launch = move |offset: Option<f64>| -> std::io::Result<Child> {
            let args: Vec<String> = match (&retry, offset) {
                (Some(file), Some(offset)) => {
                    file_args(&file.path, offset, width, height, file.fps, false, "rgb24")
                }
                _ => args.clone(),
            };
            let mut cmd = StdCommand::new(&exe);
            cmd.args(&args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let child = if low_priority {
                crate::video::ffmpeg::spawn_replay_child(&mut cmd)?
            } else {
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    cmd.creation_flags(CREATE_NO_WINDOW);
                }
                cmd.spawn()?
            };
            crate::video::memtrace::track_spawn(child.id(), job, &job_name);
            Ok(child)
        };

        self.run(
            launch,
            frame_len,
            (width, height),
            is_live,
            retry_at,
            hwaccel_used,
        )
    }

    /// Read frames from the child that `launch` starts. It is called on the
    /// reader thread: Windows scans a new program when it is first started, which
    /// held up the UI for 12 s after an update.
    fn run(
        &mut self,
        launch: impl Fn(Option<f64>) -> std::io::Result<Child> + Send + 'static,
        frame_len: usize,
        (width, height): (u32, u32),
        is_live: bool,
        retry_at: Option<(f64, u32)>,
        hwaccel_used: bool,
    ) -> Result<(), String> {
        self.stop_inner();

        // A fresh stop flag + child slot per run so an aborted predecessor
        // can never stop (or kill the child of) the next pump.
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        self.child_slot = child_slot.clone();

        let inner = self.inner.clone();
        let cvar = self.cvar.clone();

        let my_run_id = {
            let mut guard = lock(&self.inner);
            guard.run_id = guard.run_id.wrapping_add(1);
            let id = guard.run_id;
            guard.stop = false;
            guard.is_live = is_live;
            guard.queue.clear();
            guard.status = PumpStatus::Starting;
            guard.produced = 0;
            guard.last_frame = Instant::now();
            guard.spawned_at = None;
            guard.paused = false;
            id
        };

        // Only register live RTSP pumps in the global kill registry so a
        // device disconnect kills active RTSP sessions immediately without
        // disturbing local file replay windows.
        if is_live {
            register_pump_run(PumpRun {
                run_id: my_run_id,
                stop: stop.clone(),
                child: child_slot.clone(),
                inner: inner.clone(),
                cvar: cvar.clone(),
            });
        }

        let slot_for_err = child_slot.clone();
        #[cfg(test)]
        let progress_tx = self.progress.clone();
        let handle = std::thread::Builder::new()
            .name("mlm2pro-frame-pump".to_string())
            .spawn(move || {
                let mut seq: u64 = 0;
                // The last attempt's end: read once the retries are settled.
                let eof: bool;
                let read_err: Option<std::io::Error>;
                let mut err_tail = String::new();
                // The offset a retry starts at; `None` until one is wanted.
                let mut attempt_offset: Option<f64> = None;
                let mut retried = false;
                // The attempt running now is the retry without -hwaccel.
                let mut attempt_is_retry = false;
                loop {
                    let launched =
                        launch(attempt_offset).and_then(|mut child| match child.stdout.take() {
                            Some(stdout) => Ok((child, stdout)),
                            None => {
                                crate::video::memtrace::track_reaping(child.id());
                                let _ = child.kill();
                                let _ = child.wait();
                                crate::video::memtrace::track_done(child.id());
                                Err(std::io::Error::other("no stdout pipe"))
                            }
                        });
                    let (mut child, stdout) = match launched {
                        Ok(launched) => launched,
                        Err(e) => {
                            if is_live {
                                unregister_pump_run(&child_slot);
                            }
                            let status = PumpStatus::Failed(format!("failed to spawn ffmpeg: {e}"));
                            set_status_for_run(&inner, my_run_id, status);
                            #[cfg(test)]
                            if let Some(tx) = &progress_tx {
                                let _ = tx.send(PumpEvent::ChildSettled);
                            }
                            return;
                        }
                    };
                    let stderr = child.stderr.take();
                    // Park the child in the run's slot: `stop_inner` kills it through
                    // here when the reader is blocked on a stalled pipe. If it was
                    // called before, the loop below ends at once and kills the child.
                    *child_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
                    {
                        let mut guard = lock(&inner);
                        if guard.run_id == my_run_id {
                            guard.spawned_at = Some(Instant::now());
                        }
                    }
                    // Test hook: report the launch, after `spawned_at` is
                    // recorded so a waiting test sees the recorded state.
                    #[cfg(test)]
                    if let Some(tx) = &progress_tx {
                        let _ = tx.send(PumpEvent::Spawned);
                    }

                    // Drain stderr concurrently for the entire lifetime of the
                    // child so noisy RTSP/HEVC logs can never fill the pipe buffer
                    // and deadlock `ffmpeg`.
                    let stderr_handle = stderr.and_then(|mut err| {
                        std::thread::Builder::new()
                            .name("mlm2pro-ffmpeg-stderr".to_string())
                            .spawn(move || drain_stderr_ring(&mut err, STDERR_RING_CAP))
                            .ok()
                    });

                    let mut reader = std::io::BufReader::new(stdout);
                    let mut buf = vec![0u8; frame_len];
                    let mut attempt_eof = false;
                    let mut next_deadline: Option<Instant> = None;
                    let mut attempt_read_err: Option<std::io::Error> = None;

                    loop {
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        // Pause gate: wait on the condition variable instead of
                        // polling so resume and stop wake immediately.
                        {
                            let mut guard = lock(&inner);
                            let mut was_paused = false;
                            while guard.run_id == my_run_id
                                && !guard.stop
                                && !stop.load(Ordering::SeqCst)
                                && guard.paused
                            {
                                was_paused = true;
                                guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                            }
                            if guard.run_id != my_run_id
                                || guard.stop
                                || stop.load(Ordering::SeqCst)
                            {
                                break;
                            }
                            if was_paused {
                                next_deadline = None;
                            }
                        }

                        // Allocate only when no recycled buffer was available from
                        // the previous iteration (single allocation, no clone).
                        if buf.len() != frame_len {
                            buf = vec![0u8; frame_len];
                        }

                        match reader.read_exact(&mut buf) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                                attempt_eof = true;
                                break;
                            }
                            Err(e) => {
                                // Decided at the end of the attempt: a file may
                                // still be retried without hardware decoding.
                                attempt_read_err = Some(e);
                                break;
                            }
                        }

                        seq += 1;

                        {
                            let mut guard = lock(&inner);
                            if guard.run_id != my_run_id
                                || guard.stop
                                || stop.load(Ordering::SeqCst)
                            {
                                break;
                            }
                            // Move `buf` into the frame without cloning, swapping
                            // in a recycled buffer if the queue has one.
                            let recycled = guard.queue.take_recycled(frame_len).unwrap_or_default();
                            let frame_rgb = std::mem::replace(&mut buf, recycled);
                            let frame = Frame {
                                width,
                                height,
                                rgb: frame_rgb,
                                yuv: None,
                                compressed: false,
                                seq,
                            };
                            guard.queue.push(frame);
                            guard.produced = seq;
                            guard.last_frame = Instant::now();
                            if !matches!(guard.status, PumpStatus::Running) {
                                guard.status = PumpStatus::Running;
                            }

                            // Pace file replay using monotonic deadlines on the
                            // condition variable so stop, pause, and speed changes
                            // take effect immediately.
                            if let Some(iv) = guard.frame_interval {
                                let now = Instant::now();
                                let base = next_deadline
                                    .filter(|&d| d > now.checked_sub(iv).unwrap_or(now))
                                    .unwrap_or(now);
                                loop {
                                    if guard.run_id != my_run_id
                                        || guard.stop
                                        || stop.load(Ordering::SeqCst)
                                    {
                                        break;
                                    }
                                    if guard.paused {
                                        next_deadline = None;
                                        break;
                                    }
                                    let Some(cur_iv) = guard.frame_interval else {
                                        next_deadline = None;
                                        break;
                                    };
                                    let deadline = base + cur_iv;
                                    let now = Instant::now();
                                    let Some(remaining) = deadline.checked_duration_since(now)
                                    else {
                                        next_deadline = Some(deadline);
                                        break;
                                    };
                                    if remaining.is_zero() {
                                        next_deadline = Some(deadline);
                                        break;
                                    }
                                    let (g, wait_res) = cvar
                                        .wait_timeout(guard, remaining)
                                        .unwrap_or_else(|e| e.into_inner());
                                    guard = g;
                                    if wait_res.timed_out() {
                                        next_deadline = Some(deadline);
                                        break;
                                    }
                                }
                                if guard.run_id != my_run_id
                                    || guard.stop
                                    || stop.load(Ordering::SeqCst)
                                {
                                    break;
                                }
                            } else {
                                next_deadline = None;
                            }
                        }
                    }

                    // Close stdout before terminating the child.
                    drop(reader);

                    // Reap the child BEFORE joining the stderr drainer thread so
                    // its stderr write end is guaranteed to close. Not while
                    // holding the slot: `stop_inner` locks it on the UI thread,
                    // which must not wait for a child that is slow to die.
                    //
                    // A child that ended by itself (EOF or a broken pipe) is
                    // waited for, not killed: its exit status says whether the
                    // file is worth a retry. A child that is somehow still alive
                    // gets a short wait and then the kill, so this never hangs.
                    let child = child_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                    let exit = match child {
                        Some(mut c) => {
                            if stop.load(Ordering::SeqCst) {
                                crate::video::memtrace::track_reaping(c.id());
                                let _ = c.kill();
                                c.wait().ok();
                                crate::video::memtrace::track_done(c.id());
                                None
                            } else {
                                reap_child(&mut c)
                            }
                        }
                        None => None,
                    };
                    // Test hook: the child is reaped (or was already gone) —
                    // report the attempt's end once nothing of it is left.
                    #[cfg(test)]
                    if let Some(tx) = &progress_tx {
                        let _ = tx.send(PumpEvent::ChildSettled);
                    }

                    let tail = stderr_handle
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    if !tail.is_empty() {
                        err_tail = tail;
                    }

                    // A file whose hardware decode started and then failed is
                    // retried once without `-hwaccel`, from where the frames
                    // stopped.
                    if !stop.load(Ordering::SeqCst)
                        && !is_live
                        && !retried
                        && hwaccel_used
                        && exit.is_some_and(|status| !status.success())
                    {
                        retried = true;
                        attempt_is_retry = true;
                        let resume = retry_at
                            .map(|(start, fps)| start + seq as f64 / fps as f64)
                            .unwrap_or(0.0);
                        log_problem(&format!(
                            "ffmpeg hardware decode failed ({exit:?}); \
                             retrying the file without -hwaccel from {resume:.3}s"
                        ));
                        attempt_offset = Some(resume);
                        continue;
                    }

                    // The failure is remembered for the rest of the run only once
                    // the retry ended well: a broken file stays broken and must
                    // not switch hardware decoding off for every other file.
                    if attempt_is_retry && exit.is_some_and(|status| status.success()) {
                        mark_hwaccel_failed();
                        crate::video::hardware::note_runtime_failure(
                            crate::video::hardware::Job::Decode,
                        );
                    }

                    eof = attempt_eof;
                    read_err = attempt_read_err;

                    if is_live {
                        unregister_pump_run(&child_slot);
                    }

                    // Only update shared pump status if this run is still active.
                    if !stop.load(Ordering::SeqCst) {
                        let ffmpeg_errors = err_tail.trim().to_string();
                        let mut problem = (!ffmpeg_errors.is_empty()).then_some(ffmpeg_errors);
                        let mut guard = lock(&inner);
                        if guard.run_id == my_run_id && !guard.stop {
                            if let Some(e) = read_err {
                                // The child died mid-stream: an error, not an end.
                                let msg = e.to_string();
                                guard.status = PumpStatus::Failed(msg.clone());
                                problem = Some(msg);
                            } else if seq > 0 && eof {
                                // A file clip decoded to its end — not an error.
                                guard.status = PumpStatus::Finished;
                            } else if matches!(guard.status, PumpStatus::Starting) {
                                // The child died before producing a single frame.
                                let msg = if err_tail.is_empty() {
                                    let msg = "ffmpeg exited without producing frames".to_string();
                                    problem = Some(msg.clone());
                                    msg
                                } else {
                                    err_tail
                                };
                                guard.status = PumpStatus::Failed(msg);
                            }
                        }
                        drop(guard);
                        if let Some(problem) = problem {
                            log_problem(&problem);
                        }
                    }
                    break;
                }
            })
            .map_err(|e| {
                // The reader thread never ran, so there is no child either.
                if is_live {
                    unregister_pump_run(&slot_for_err);
                }
                let msg = format!("failed to start the frame pump thread: {e}");
                set_status_for_run(&self.inner, my_run_id, PumpStatus::Failed(msg.clone()));
                msg
            })?;

        self.thread = Some(handle);
        Ok(())
    }

    /// Stop the child and mark the pump stopped.
    pub fn stop(&mut self) {
        self.stop_inner();
        let mut guard = lock(&self.inner);
        guard.queue.clear();
        guard.paused = false;
        guard.produced = 0;
        guard.status = PumpStatus::Stopped;
    }

    /// Signal + kill the child without touching the user-visible status.
    /// Killing unblocks a reader that is waiting on a stalled pipe, and
    /// notifying the condition variable wakes any paused/paced reader
    /// immediately so it exits and reaps the child. Called on the UI thread, also
    /// by `Drop`: never waits for the child or the reader, and nobody may hold
    /// the locks it takes while waiting for something.
    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        {
            let mut guard = lock(&self.inner);
            guard.stop = true;
            guard.produced = 0;
            guard.run_id = guard.run_id.wrapping_add(1);
        }
        self.cvar.notify_all();
        if let Ok(mut slot) = self.child_slot.lock() {
            if let Some(c) = slot.as_mut() {
                crate::video::memtrace::track_reaping(c.id());
                let _ = c.kill();
            }
        }
        // The reader thread reaps the child itself; dropping the join handle
        // detaches it (it wakes immediately from the condvar / killed pipe).
        let _ = self.thread.take();
    }

    /// Bound a silent start: a child that connected (or tried) but delivered
    /// no frame within [`START_TIMEOUT`] is killed and reported as failed, so
    /// the UI never hangs in "Starting video…" forever. Callers run this
    /// once per UI frame; a non-`Starting` pump is untouched.
    pub fn fail_if_silent_start(&mut self, now: Instant) {
        let silent = {
            let guard = lock(&self.inner);
            matches!(guard.status, PumpStatus::Starting)
                && guard.produced == 0
                && guard
                    .spawned_at
                    .is_some_and(|at| now.saturating_duration_since(at) > start_timeout())
        };
        if !silent {
            return;
        }
        // Kill the silent child so it cannot wake up later into a stale pipe.
        self.stop_inner();
        let mut guard = lock(&self.inner);
        let msg = format!(
            "no frames within {}s — stream silent",
            start_timeout().as_secs()
        );
        guard.status = PumpStatus::Failed(msg.clone());
        drop(guard);
        log_problem(&msg);
    }

    /// End the pump as failed right now: the child is killed, the buffered
    /// frames dropped and the reason reported. Used once a retry is spent and
    /// the picture is not coming back, so playback ends cleanly instead of
    /// freezing on a silent decoder.
    pub fn fail_now(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.stop_inner();
        let mut guard = lock(&self.inner);
        guard.queue.clear();
        guard.status = PumpStatus::Failed(msg.clone());
        drop(guard);
        log_problem(&msg);
    }

    /// Current status, downgraded to [`PumpStatus::Stalled`] when an unpaused
    /// decoder has gone quiet past the stall threshold (at least
    /// [`STALL_TIMEOUT`] or 3× the active replay frame interval).
    pub fn status(&self) -> PumpStatus {
        let guard = lock(&self.inner);
        if matches!(guard.status, PumpStatus::Running) && !guard.paused {
            let threshold =
                stall_timeout().max(guard.frame_interval.unwrap_or_default().saturating_mul(3));
            if guard.last_frame.elapsed() > threshold {
                return PumpStatus::Stalled;
            }
        }
        guard.status.clone()
    }

    /// Next frame to display: newest buffered frame (dropping older ones) for
    /// live RTSP pumps, or oldest buffered frame (FIFO) for paced file replay.
    pub fn next_frame(&self) -> Option<Frame> {
        let mut guard = lock(&self.inner);
        if guard.is_live {
            guard.queue.pop_latest()
        } else {
            guard.queue.pop_front()
        }
    }

    /// Next frame in FIFO order for paced local file replay.
    #[allow(dead_code)]
    pub fn next_replay_frame(&self) -> Option<Frame> {
        let mut guard = lock(&self.inner);
        guard.queue.pop_front()
    }

    /// Frames produced since the pump started.
    pub fn produced(&self) -> u64 {
        lock(&self.inner).produced
    }

    /// `(buffered, dropped)` — surfaced in the window's status line so a
    /// starved decoder is visible instead of looking like a freeze.
    pub fn buffered(&self) -> (usize, u64) {
        let guard = lock(&self.inner);
        (guard.queue.len(), guard.queue.dropped())
    }

    pub fn is_running(&self) -> bool {
        self.status().is_live()
    }

    /// The transport the last live start used (for UI diagnostics).
    pub fn transport(&self) -> RtspTransport {
        self.transport
    }
}

// ---------------------------------------------------------------------------
// Live-pump registry (Disconnect kills active RTSP decoders immediately)
// ---------------------------------------------------------------------------
//
// The `ffmpeg` children of live RTSP pumps hold open RTSP TCP sessions to the
// MLM2PRO (`:554`/`:1554`). The backend calls [`kill_all_live_pumps`] at the
// start of the disconnect/shutdown sequence from any thread so active RTSP
// sessions close before ordered device teardown begins. Local file replay
// pumps are intentionally excluded from this registry.

/// One running live pump episode: everything needed to stop its `ffmpeg` child
/// from outside the [`FramePump`] that spawned it.
#[derive(Clone)]
struct PumpRun {
    run_id: u64,
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    inner: Arc<Mutex<PumpInner>>,
    cvar: Arc<Condvar>,
}

static LIVE_RUNS: OnceLock<Mutex<Vec<PumpRun>>> = OnceLock::new();

fn live_runs() -> &'static Mutex<Vec<PumpRun>> {
    LIVE_RUNS.get_or_init(|| Mutex::new(Vec::new()))
}

fn register_pump_run(run: PumpRun) {
    if let Ok(mut runs) = live_runs().lock() {
        runs.push(run);
    }
}

/// Drop this run's registry entry (called by the reader thread on exit).
/// Entries are matched by the identity of the run's child slot, so two
/// pumps can never unregister each other.
fn unregister_pump_run(child: &Arc<Mutex<Option<Child>>>) {
    if let Ok(mut runs) = live_runs().lock() {
        runs.retain(|r| !Arc::ptr_eq(&r.child, child));
    }
}

/// Kill + stop-flag EVERY live RTSP `ffmpeg` pump episode, regardless of which
/// [`FramePump`] spawned it or which thread is rendering. Returns the number
/// of episodes that had a child to kill.
///
/// Called at the start of a driver's disconnect (and backend shutdown) so RTSP sessions die before the ordered teardown
/// chain goes out. Reader threads still own the `wait()` reap (killing in
/// place leaves the slot for them), so no zombies are created.
pub fn kill_all_live_pumps() -> usize {
    let Ok(runs) = live_runs().lock() else {
        return 0;
    };
    let mut killed = 0;
    for run in runs.iter() {
        run.stop.store(true, Ordering::SeqCst);
        let had_child = {
            let mut slot = run.child.lock().unwrap_or_else(|e| e.into_inner());
            match slot.as_mut() {
                Some(child) => {
                    crate::video::memtrace::track_reaping(child.id());
                    let _ = child.kill();
                    true
                }
                None => false,
            }
        };
        if had_child {
            killed += 1;
        }
        // Mirror `FramePump::stop()` so the tile header reads "Stopped"
        // immediately instead of waiting for the next UI frame.
        if let Ok(mut inner) = run.inner.lock() {
            if inner.run_id == run.run_id {
                inner.stop = true;
                inner.queue.clear();
                inner.produced = 0;
                inner.paused = false;
                inner.status = PumpStatus::Stopped;
            }
        }
        run.cvar.notify_all();
    }
    killed
}

fn lock(inner: &Arc<Mutex<PumpInner>>) -> std::sync::MutexGuard<'_, PumpInner> {
    inner.lock().unwrap_or_else(|e| e.into_inner())
}

fn set_status_for_run(inner: &Arc<Mutex<PumpInner>>, run_id: u64, status: PumpStatus) {
    let mut guard = lock(inner);
    if guard.run_id != run_id || guard.stop {
        return;
    }
    let problem = match &status {
        PumpStatus::Failed(reason) => Some(reason.clone()),
        _ => None,
    };
    guard.status = status;
    drop(guard);
    if let Some(problem) = problem {
        log_problem(&problem);
    }
}

/// What went wrong, for support. Users only see [`PumpStatus::label`].
/// Never call it with a pump's lock held.
fn log_problem(reason: &str) {
    crate::crash::log_warning(&format!("Video: ffmpeg problem: {reason}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::video::ffmpeg::stub_ffmpeg_script;

    #[test]
    fn frame_byte_len_matches_rgb24_and_handles_overflow() {
        assert_eq!(Frame::byte_len(2, 2), 12);
        assert_eq!(Frame::byte_len(640, 360), 640 * 360 * 3);
        assert_eq!(Frame::byte_len(0, 10), 0);
        assert_eq!(Frame::byte_len(u32::MAX, u32::MAX), 0);
        assert_eq!(Frame::checked_byte_len(u32::MAX, u32::MAX), None);
    }

    #[test]
    fn frame_geometry_guard_rejects_short_buffers_and_overflow() {
        let ok = Frame {
            width: 2,
            height: 2,
            rgb: vec![0; 12],
            yuv: None,
            compressed: false,
            seq: 1,
        };
        assert!(ok.geometry_ok());

        let short = Frame {
            rgb: vec![0; 11],
            ..ok.clone()
        };
        assert!(!short.geometry_ok(), "short buffer must not reach egui");

        let long = Frame {
            rgb: vec![0; 13],
            ..ok.clone()
        };
        assert!(!long.geometry_ok());

        let zero = Frame {
            width: 0,
            height: 2,
            rgb: Vec::new(),
            yuv: None,
            compressed: false,
            seq: 1,
        };
        assert!(!zero.geometry_ok());

        let overflow = Frame {
            width: u32::MAX,
            height: u32::MAX,
            rgb: Vec::new(),
            yuv: None,
            compressed: false,
            seq: 1,
        };
        assert!(!overflow.geometry_ok());
    }

    #[test]
    fn queue_drops_the_oldest_frame_on_overflow_and_pop_latest_discards_stale() {
        let mut q = FrameQueue::new(2);
        let mk = |seq: u64| Frame {
            width: 1,
            height: 1,
            rgb: vec![seq as u8, 0, 0],
            yuv: None,
            compressed: false,
            seq,
        };
        q.push(mk(1));
        q.push(mk(2));
        q.push(mk(3));
        assert_eq!(q.len(), 2);
        assert_eq!(q.dropped(), 1);
        // pop_latest returns the newest frame and discards older buffered
        // frames so live feeds never step backwards in time.
        assert_eq!(q.pop_latest().map(|f| f.seq), Some(3));
        assert_eq!(q.len(), 0);
        assert_eq!(q.dropped(), 2);
        assert_eq!(q.pop_latest(), None);
    }

    #[test]
    fn queue_pop_front_returns_frames_in_fifo_order() {
        let mut q = FrameQueue::new(3);
        let mk = |seq: u64| Frame {
            width: 1,
            height: 1,
            rgb: vec![seq as u8, 0, 0],
            yuv: None,
            compressed: false,
            seq,
        };
        q.push(mk(1));
        q.push(mk(2));
        q.push(mk(3));
        assert_eq!(q.pop_front().map(|f| f.seq), Some(1));
        assert_eq!(q.pop_front().map(|f| f.seq), Some(2));
        assert_eq!(q.pop_front().map(|f| f.seq), Some(3));
        assert_eq!(q.pop_front(), None);
        assert_eq!(q.dropped(), 0);
    }

    #[test]
    fn lossless_round_trip_is_byte_exact_for_rgb_and_yuv() {
        let (w, h) = (64_u32, 48_u32);
        let mut rng = 0x1234_5678_u32;
        let mut next = move || {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (rng >> 8) as u8
        };
        // RGB: interleaved rows, the filter's own row length.
        let rgb: Vec<u8> = (0..w as usize * h as usize * 3).map(|_| next()).collect();
        let mut delta = rgb.clone();
        delta_encode_pixels(&mut delta, w, h, false);
        delta_decode_pixels(&mut delta, w, h, false);
        assert_eq!(
            delta, rgb,
            "the delta filter alone must be exactly reversible"
        );
        let compressed = compress_pixels(&rgb, w, h, false);
        let frame = Frame {
            width: w,
            height: h,
            rgb: compressed,
            yuv: None,
            compressed: true,
            seq: 1,
        };
        let mut back = Vec::new();
        assert!(
            frame.decompress_into(&mut back),
            "the frame must decompress"
        );
        assert_eq!(back, rgb, "RGB round trip must be byte exact");

        // YUV: the planes' own rows, one and a half bytes per pixel.
        let yuv: Vec<u8> = (0..w as usize * h as usize * 3 / 2)
            .map(|_| next())
            .collect();
        let compressed = compress_pixels(&yuv, w, h, true);
        let frame = Frame {
            width: w,
            height: h,
            rgb: compressed,
            yuv: Some(YuvColor {
                full: true,
                bt709: false,
            }),
            compressed: true,
            seq: 2,
        };
        let mut back = Vec::new();
        assert!(
            frame.decompress_into(&mut back),
            "the frame must decompress"
        );
        assert_eq!(back, yuv, "YUV round trip must be byte exact");

        // A truncated buffer is refused, never shown as wrong pixels.
        let intact = compress_pixels(&rgb, w, h, false);
        let truncated = intact[..intact.len() / 2].to_vec();
        let frame = Frame {
            rgb: truncated,
            compressed: true,
            ..frame
        };
        let mut back = Vec::new();
        assert!(
            !frame.decompress_into(&mut back),
            "truncation must be caught"
        );
    }

    #[test]
    fn queue_cap_is_at_least_one() {
        let mut q = FrameQueue::new(0);
        q.push(Frame {
            width: 1,
            height: 1,
            rgb: vec![0, 0, 0],
            yuv: None,
            compressed: false,
            seq: 7,
        });
        assert_eq!(q.len(), 1);
        assert_eq!(q.pop_latest().map(|f| f.seq), Some(7));
    }

    #[test]
    fn stderr_ring_buffer_retains_bounded_tail() {
        let mut data = Vec::new();
        for i in 0..500u32 {
            data.extend_from_slice(format!("warning line {i:04}\n").as_bytes());
        }
        let mut cursor = std::io::Cursor::new(data);
        let tail = drain_stderr_ring(&mut cursor, STDERR_RING_CAP);
        assert!(tail.len() <= STDERR_RING_CAP);
        assert!(tail.contains("warning line 0499"), "{tail}");
        assert!(!tail.contains("warning line 0000"), "{tail}");
        assert!(!tail.contains('\n'), "newlines must be flattened");
    }

    #[test]
    fn spawn_rejects_zero_dimensions() {
        let mut pump = FramePump::default();
        let err = pump
            .start_live_with("rtsp://127.0.0.1:1/live", 0, 16, 5, RtspTransport::Tcp)
            .expect_err("zero width must be rejected");
        assert!(err.contains("non-zero"), "{err}");
        assert!(matches!(pump.status(), PumpStatus::Failed(_)));

        let err2 = pump
            .start_file(
                "/tmp/clip.mp4",
                0.0,
                16,
                0,
                10,
                crate::video::memtrace::Job::Playback,
            )
            .expect_err("zero height must be rejected");
        assert!(err2.contains("non-zero"), "{err2}");
        assert!(matches!(pump.status(), PumpStatus::Failed(_)));
    }

    #[test]
    fn pump_fails_silent_starts_after_the_start_timeout() {
        let mut pump = FramePump::default();
        // Spawn against a dead address: the child either dies or stays
        // silent; either way `fail_if_silent_start` must bound the wait.
        let res = pump.start_live_with("rtsp://127.0.0.1:1/live", 16, 16, 5, RtspTransport::Tcp);
        if res.is_ok() {
            while pump.status() == PumpStatus::Starting && lock(&pump.inner).spawned_at.is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
            let now = Instant::now();
            // Still within the window: not failed by the timeout yet.
            pump.fail_if_silent_start(now);
            // Past the window: the silent start is reported as failed.
            let later = now + START_TIMEOUT + Duration::from_secs(1);
            pump.fail_if_silent_start(later);
            let status = pump.status();
            assert!(
                matches!(status, PumpStatus::Failed(_)) || matches!(status, PumpStatus::Stopped),
                "silent start must not stay 'Starting' forever: {status:?}"
            );
        }
        pump.stop();
    }

    /// Starting a program for the first time can take Windows many seconds.
    ///
    /// The child must stay quiet for its whole life: a child that writes to
    /// its stdout hands the reader bytes it can call frames, and a pump that
    /// has produced a frame is not a silent start, so the assert below would
    /// race it. Plain `ping` did exactly that — its first line reaches the
    /// reader within a millisecond and under CI load the pump had already
    /// produced when the silent-start check ran (one failed run, preview-10,
    /// the same commit green elsewhere; three failed runs, 50690833272, on a
    /// branch without the quiet child). The Windows child is a 31 s
    /// `Start-Sleep` in powershell — quiet on stdout, piped like before;
    /// `cmd` is forbidden by the external-open scan and `sleep` is quiet by
    /// itself. The Windows-native check is a Windows test machine's `cargo test`;
    /// this test passed there and in repeated local runs after the change.
    ///
    /// Nothing is waited for on the wall clock: the launch is gated by the
    /// test, and every step waits on the reader thread's progress report
    /// ([`PumpEvent`]). A loaded runner — a cold powershell start can take
    /// many seconds — changes how long the test takes, never its outcome.
    #[test]
    fn a_slow_launch_neither_blocks_nor_counts_as_silent() {
        let slow = |gate: std::sync::mpsc::Receiver<()>| {
            move |_offset: Option<f64>| {
                let _ = gate.recv();
                let mut cmd = if cfg!(windows) {
                    let mut c = StdCommand::new("powershell");
                    c.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 31"]);
                    c
                } else {
                    let mut c = StdCommand::new("sleep");
                    c.args(["30"]);
                    c
                };
                cmd.stdout(Stdio::piped()).spawn()
            }
        };
        // Waits for one of the run's reported events; the others on the way
        // are skipped, and a reader that ends without reporting fails the
        // test at once instead of timing out.
        let expect = |rx: &std::sync::mpsc::Receiver<PumpEvent>, want: PumpEvent| loop {
            match rx.recv() {
                Ok(ev) if ev == want => return,
                Ok(PumpEvent::ChildSettled) if want == PumpEvent::Spawned => {
                    panic!("the child failed to spawn: no launch was reported")
                }
                Ok(_) => continue,
                Err(e) => panic!("the reader thread ended without reporting {want:?}: {e}"),
            }
        };
        let later = || Instant::now() + START_TIMEOUT * 2;

        // Returns although the launch has not.
        let mut pump = FramePump::default();
        let (open, gate) = std::sync::mpsc::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        pump.report_progress_for_tests(tx);
        pump.run(slow(gate), 12, (2, 2), false, None, false)
            .unwrap();
        // The launch is gated, so there is nothing to fail yet: a pump still
        // launching is not a silent start, however far in the future `now` is.
        pump.fail_if_silent_start(later());
        assert_eq!(pump.status(), PumpStatus::Starting, "still launching");
        open.send(()).unwrap();
        // The reader reports the launch once `spawned_at` is recorded — no
        // clock wait, however slow the child's start is.
        expect(&rx, PumpEvent::Spawned);
        // Launched and silent past the window: now it counts as silent.
        pump.fail_if_silent_start(later());
        assert!(
            matches!(pump.status(), PumpStatus::Failed(_)),
            "now it is silent"
        );

        // Stopped meanwhile: the child must not outlive its launch.
        let (open, gate) = std::sync::mpsc::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        pump.report_progress_for_tests(tx);
        pump.run(slow(gate), 12, (2, 2), false, None, false)
            .unwrap();
        pump.stop();
        open.send(()).unwrap();
        // The launch still happens — and the reader reaps the child (killed
        // and waited for) before reporting the attempt's end, so nothing of
        // it outlives the stop.
        expect(&rx, PumpEvent::ChildSettled);
        assert!(pump.child_slot.lock().unwrap().is_none());
        assert_eq!(pump.status(), PumpStatus::Stopped);
    }

    #[test]
    fn status_labels_are_human_readable() {
        assert!(PumpStatus::FfmpegMissing.label().contains("FFmpeg"));
        let failed = PumpStatus::Failed("boom".into()).label();
        assert!(!failed.contains("boom"), "only for the log: {failed}");
        assert!(PumpStatus::Finished.label().contains("clip"));
        assert!(PumpStatus::Running.is_live());
        assert!(PumpStatus::Starting.is_live());
        assert!(!PumpStatus::Stopped.is_live());
        assert!(!PumpStatus::Finished.is_live());
        assert!(!PumpStatus::FfmpegMissing.is_live());
    }

    #[test]
    fn status_respects_pause_and_slow_replay_interval() {
        let pump = FramePump::default();
        {
            let mut guard = lock(&pump.inner);
            guard.status = PumpStatus::Running;
            guard.last_frame = Instant::now() - STALL_TIMEOUT - Duration::from_secs(1);
            guard.paused = true;
            guard.frame_interval = None;
        }
        // Paused pumps must never report Stalled.
        assert_eq!(pump.status(), PumpStatus::Running);

        // Unpaused slow replay: 3x frame interval (9s) exceeds elapsed (7s).
        {
            let mut guard = lock(&pump.inner);
            guard.paused = false;
            guard.frame_interval = Some(Duration::from_secs(3));
        }
        assert_eq!(pump.status(), PumpStatus::Running);

        // Unpaused live pump past STALL_TIMEOUT reports Stalled.
        {
            let mut guard = lock(&pump.inner);
            guard.frame_interval = None;
        }
        assert_eq!(pump.status(), PumpStatus::Stalled);
    }

    /// A failed pump is ended now: the queue is emptied and it is not running,
    /// so a spent retry lets the playback finish cleanly.
    #[test]
    fn fail_now_ends_the_pump_and_empties_its_queue() {
        let mut pump = FramePump::default();
        pump.fail_now("gone");
        assert!(
            matches!(pump.status(), PumpStatus::Failed(msg) if msg.contains("gone")),
            "{:?}",
            pump.status()
        );
        assert_eq!(pump.buffered().0, 0, "the queue is emptied");
        assert!(!pump.is_running(), "the pump is not running any more");
    }

    #[test]
    fn set_speed_ignores_non_finite_values() {
        let pump = FramePump::default();
        {
            let mut guard = lock(&pump.inner);
            guard.pace_fps = 15.0;
            guard.frame_interval = Some(Duration::from_secs_f64(1.0 / 15.0));
        }
        let before = lock(&pump.inner).frame_interval;
        pump.set_speed(f64::NAN);
        pump.set_speed(f64::INFINITY);
        pump.set_speed(f64::NEG_INFINITY);
        assert_eq!(lock(&pump.inner).frame_interval, before);
    }

    #[test]
    fn stale_run_id_cannot_overwrite_restarted_status() {
        let pump = FramePump::default();
        {
            let mut guard = lock(&pump.inner);
            guard.run_id = 5;
            guard.status = PumpStatus::Running;
        }
        set_status_for_run(&pump.inner, 4, PumpStatus::Failed("stale".into()));
        assert_eq!(pump.status(), PumpStatus::Running);
        set_status_for_run(&pump.inner, 5, PumpStatus::Finished);
        assert_eq!(pump.status(), PumpStatus::Finished);
    }

    #[test]
    fn pump_without_ffmpeg_reports_missing_instead_of_panicking() {
        let mut pump = FramePump::default();
        let res = pump.start_live_with("rtsp://192.0.2.99/live", 16, 16, 5, RtspTransport::Tcp);
        // Only fails where ffmpeg is missing, as on the CI runners.
        if res.is_err() {
            assert_eq!(pump.status(), PumpStatus::FfmpegMissing);
        }
        pump.stop();
        assert!(!pump.is_running());
    }

    #[test]
    fn pump_reports_stopped_after_stop() {
        let mut pump = FramePump::default();
        let _ = pump.start_file(
            "/definitely/not/a/real/clip.mp4",
            0.0,
            16,
            16,
            5,
            crate::video::memtrace::Job::Playback,
        );
        pump.stop();
        assert_eq!(pump.status(), PumpStatus::Stopped);
        assert_eq!(pump.produced(), 0);
        assert!(pump.next_frame().is_none());
    }

    #[test]
    fn pump_spawns_from_a_thread_without_a_tokio_runtime() {
        // The egui UI thread has no Tokio reactor, so the std-based pump must
        // work from any bare thread.
        let handle = std::thread::spawn(|| {
            let mut pump = FramePump::default();
            let _ = pump.start_file(
                "/definitely/not/a/real/clip.mp4",
                0.0,
                16,
                16,
                10,
                crate::video::memtrace::Job::Playback,
            );
            pump.stop();
            assert_eq!(pump.status(), PumpStatus::Stopped);
        });
        handle.join().expect("pump thread must not panic");
    }

    #[test]
    fn pump_speed_and_pause_state_round_trip() {
        let mut pump = FramePump::default();
        let _ = pump.start_file(
            "/definitely/not/a/real/clip.mp4",
            2.0,
            16,
            16,
            20,
            crate::video::memtrace::Job::Playback,
        );
        // Speed + pause bookkeeping survives a (here failing) spawn.
        assert!(!pump.is_paused());
        pump.set_speed(0.5);
        pump.set_paused(true);
        assert!(pump.is_paused());
        pump.set_paused(false);
        assert!(!pump.is_paused());
        pump.stop();
        assert_eq!(pump.status(), PumpStatus::Stopped);
        // stop() also clears the pause gate.
        assert!(!pump.is_paused());
    }

    #[test]
    fn start_live_clears_previous_file_pacing() {
        let mut pump = FramePump::default();
        let _ = pump.start_file(
            "/definitely/not/a/real/clip.mp4",
            0.0,
            16,
            16,
            30,
            crate::video::memtrace::Job::Playback,
        );
        assert!(lock(&pump.inner).frame_interval.is_some());
        let _ = pump.start_live_with("rtsp://127.0.0.1:1/live", 16, 16, 15, RtspTransport::Tcp);
        {
            let guard = lock(&pump.inner);
            assert!(guard.frame_interval.is_none());
            assert_eq!(guard.pace_fps, 0.0);
            assert!(guard.is_live);
        }
        pump.stop();
    }

    // -- Live-pump registry --------------------------------------------------
    //
    // The registry is process-global and other tests spawn real pumps, so
    // every assertion here matches entries by Arc identity (never by "the
    // registry is empty") and the registry tests serialize on this lock.

    static REGISTRY_TEST_LOCK: Mutex<()> = Mutex::new(());

    /// `(stop flag, child slot, pump state)` of one registered test episode.
    type SleepRun = (
        Arc<AtomicBool>,
        Arc<Mutex<Option<Child>>>,
        Arc<Mutex<PumpInner>>,
    );

    fn spawn_long_lived_child() -> Child {
        #[cfg(unix)]
        {
            StdCommand::new("sleep")
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn sleep")
        }
        #[cfg(windows)]
        {
            StdCommand::new("ping")
                .args(["-n", "31", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn ping")
        }
    }

    fn test_pump_inner() -> Arc<Mutex<PumpInner>> {
        let now = Instant::now();
        Arc::new(Mutex::new(PumpInner {
            queue: FrameQueue::new(FRAME_QUEUE_CAP),
            status: PumpStatus::Running,
            last_frame: now,
            spawned_at: Some(now),
            produced: 3,
            run_id: 1,
            is_live: true,
            frame_interval: None,
            pace_fps: 0.0,
            paused: false,
            stop: false,
        }))
    }

    fn sleep_run() -> SleepRun {
        let child = spawn_long_lived_child();
        let stop = Arc::new(AtomicBool::new(false));
        let slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(Some(child)));
        let inner = test_pump_inner();
        let cvar = Arc::new(Condvar::new());
        register_pump_run(PumpRun {
            run_id: 1,
            stop: stop.clone(),
            child: slot.clone(),
            inner: inner.clone(),
            cvar,
        });
        (stop, slot, inner)
    }

    #[test]
    fn kill_all_live_pumps_stops_and_kills_every_registered_episode() {
        let _guard = REGISTRY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (stop, child_slot, inner) = sleep_run();

        let killed = kill_all_live_pumps();
        assert!(killed >= 1, "the registered episode must be killed");
        assert!(stop.load(Ordering::SeqCst), "stop flag must be raised");

        let status = {
            let mut slot = child_slot.lock().unwrap_or_else(|e| e.into_inner());
            slot.as_mut()
                .expect("child still in slot")
                .wait()
                .expect("wait killed child")
        };
        #[cfg(unix)]
        assert!(
            !status.success(),
            "child must have been killed by a signal, not exited cleanly"
        );
        #[cfg(not(unix))]
        let _ = status;

        // The tile status flips to Stopped immediately (no UI frame needed).
        assert_eq!(
            lock(&inner).status,
            PumpStatus::Stopped,
            "kill_all must mirror FramePump::stop() status"
        );
        assert_eq!(lock(&inner).produced, 0);

        unregister_pump_run(&child_slot);
        let gone = live_runs()
            .lock()
            .map(|r| !r.iter().any(|e| Arc::ptr_eq(&e.child, &child_slot)))
            .unwrap_or(true);
        assert!(gone, "unregister must drop this entry");
    }

    #[test]
    fn unregister_pump_run_only_drops_its_own_entry() {
        let _guard = REGISTRY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (stop_a, slot_a, _inner_a) = sleep_run();
        let (stop_b, slot_b, _inner_b) = sleep_run();

        unregister_pump_run(&slot_a);
        {
            let runs = live_runs().lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                runs.iter().any(|r| Arc::ptr_eq(&r.child, &slot_b)),
                "run B must survive run A's unregister"
            );
            assert!(
                !runs.iter().any(|r| Arc::ptr_eq(&r.child, &slot_a)),
                "run A must be gone"
            );
        }
        let _ = kill_all_live_pumps();
        assert!(!stop_a.load(Ordering::SeqCst), "run A was unregistered");
        assert!(stop_b.load(Ordering::SeqCst), "run B was killed");

        for slot in [slot_a, slot_b] {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(c) = guard.as_mut() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    #[test]
    fn kill_all_live_pumps_is_idempotent() {
        let _guard = REGISTRY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (stop, child_slot, _inner) = sleep_run();
        let first = kill_all_live_pumps();
        let _second = kill_all_live_pumps();
        assert!(first >= 1, "the registered episode must be killed");
        assert!(stop.load(Ordering::SeqCst));
        let mut guard = child_slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = guard.as_mut() {
            let _ = c.wait();
        }
        drop(guard);
        unregister_pump_run(&child_slot);
    }

    #[test]
    fn file_pump_does_not_register_in_live_runs() {
        let _guard = REGISTRY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut pump = FramePump::default();
        let _ = pump.start_file(
            "/definitely/not/a/real/clip.mp4",
            0.0,
            16,
            16,
            10,
            crate::video::memtrace::Job::Playback,
        );
        let registered = live_runs()
            .lock()
            .map(|r| r.iter().any(|e| Arc::ptr_eq(&e.child, &pump.child_slot)))
            .unwrap_or(false);
        assert!(
            !registered,
            "local file replay pump must not register in LIVE_RUNS"
        );
        pump.stop();
    }

    /// Frames as they come out, in order, until the pump ends and the queue
    /// is empty.
    #[cfg(unix)]
    fn drain_patterns(pump: &FramePump, deadline: Instant) -> Vec<u8> {
        let mut patterns = Vec::new();
        let mut done = false;
        while Instant::now() < deadline && !done {
            while let Some(frame) = pump.next_frame() {
                patterns.push(frame.rgb[0]);
            }
            done = matches!(pump.status(), PumpStatus::Finished | PumpStatus::Failed(_));
            if !done {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        while let Some(frame) = pump.next_frame() {
            patterns.push(frame.rgb[0]);
        }
        patterns
    }

    /// A file whose hardware decode starts and fails is retried once without
    /// `-hwaccel` from where the frames stopped; the failure is remembered
    /// only once the retry ended well, a broken file is not remembered, and a
    /// stop during the retry window kills the child (C).
    #[test]
    #[cfg(unix)]
    fn file_pump_retries_without_hwaccel_and_remembers() {
        let _hw = crate::video::ffmpeg::lock_for_tests();
        // The retry mechanism is the platform's, whatever this one decodes:
        // force a hardware decoder so the mechanism runs here too.
        let _platform = crate::video::ffmpeg::force_hwaccel_platform_for_tests(Some("d3d11va"));
        let guard = crate::testdirs::TempDirGuard::new("pump-retry");
        let dir = guard.path().to_path_buf();

        // A hardware decode that fails before any frame: the retry starts over.
        crate::video::ffmpeg::reset_hwaccel_failed_for_tests();
        let log = dir.join("log1.txt");
        let mut pump = FramePump::default();
        pump.set_ffmpeg_for_tests(stub_ffmpeg_script(&dir, "stub1", 0, 6, 1, 0, false, &log));
        pump.start_file(
            "/fake.mp4",
            0.0,
            2,
            2,
            10,
            crate::video::memtrace::Job::Playback,
        )
        .unwrap();
        let patterns = drain_patterns(&pump, Instant::now() + Duration::from_secs(10));
        assert_eq!(patterns, vec![b'B'; 6], "the retry's frames, in order");
        let text = std::fs::read_to_string(&log).unwrap();
        let calls: Vec<&str> = text.lines().collect();
        assert_eq!(calls.len(), 2, "one retry: {calls:?}");
        assert!(calls[0].contains("-hwaccel"), "{calls:?}");
        assert!(!calls[1].contains("-hwaccel"), "{calls:?}");
        // The retry ended well: the failure is remembered from now on.
        assert!(crate::video::ffmpeg::hwaccel_failed());

        // A hardware decode that fails after some frames: the retry continues
        // at start + frames / fps, with no frame twice and none missing.
        crate::video::ffmpeg::reset_hwaccel_failed_for_tests();
        let log = dir.join("log2.txt");
        let mut pump = FramePump::default();
        pump.set_ffmpeg_for_tests(stub_ffmpeg_script(&dir, "stub2", 3, 6, 1, 0, false, &log));
        pump.start_file(
            "/fake.mp4",
            0.0,
            2,
            2,
            10,
            crate::video::memtrace::Job::Playback,
        )
        .unwrap();
        let patterns = drain_patterns(&pump, Instant::now() + Duration::from_secs(10));
        assert_eq!(
            patterns,
            [b'A'; 3].into_iter().chain([b'B'; 6]).collect::<Vec<u8>>(),
            "the frames continue where they stopped"
        );
        let text = std::fs::read_to_string(&log).unwrap();
        let calls: Vec<&str> = text.lines().collect();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(
            calls[1].contains("-ss 0.300"),
            "the retry continues at 3 frames / 10 fps: {calls:?}"
        );

        // A really broken file still ends failed, after exactly one retry,
        // and its failure is NOT remembered: the next file asks for hardware
        // decoding again.
        crate::video::ffmpeg::reset_hwaccel_failed_for_tests();
        let log = dir.join("log3.txt");
        let mut pump = FramePump::default();
        pump.set_ffmpeg_for_tests(stub_ffmpeg_script(&dir, "stub3", 0, 0, 1, 1, false, &log));
        pump.start_file(
            "/fake.mp4",
            0.0,
            2,
            2,
            10,
            crate::video::memtrace::Job::Playback,
        )
        .unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        let status = loop {
            let status = pump.status();
            if matches!(status, PumpStatus::Failed(_)) {
                break status;
            }
            assert!(Instant::now() < until, "never fails: {status:?}");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(matches!(status, PumpStatus::Failed(_)), "{status:?}");
        let text = std::fs::read_to_string(&log).unwrap();
        let calls: Vec<&str> = text.lines().collect();
        assert_eq!(calls.len(), 2, "one retry, then the old status: {calls:?}");
        assert!(
            !crate::video::ffmpeg::hwaccel_failed(),
            "a broken file must not switch hardware decoding off"
        );
        let log = dir.join("log4.txt");
        let mut pump = FramePump::default();
        pump.set_ffmpeg_for_tests(stub_ffmpeg_script(&dir, "stub4", 0, 9, 1, 0, false, &log));
        pump.start_file(
            "/fake.mp4",
            0.0,
            2,
            2,
            10,
            crate::video::memtrace::Job::Playback,
        )
        .unwrap();
        let patterns = drain_patterns(&pump, Instant::now() + Duration::from_secs(10));
        assert_eq!(patterns, vec![b'B'; 9]);
        let text = std::fs::read_to_string(&log).unwrap();
        let calls: Vec<&str> = text.lines().collect();
        assert_eq!(
            calls.len(),
            2,
            "the next file tries hardware again: {calls:?}"
        );
        assert!(calls[0].contains("-hwaccel"), "{calls:?}");

        // A stop during the retry window kills the child and stops the pump.
        crate::video::ffmpeg::reset_hwaccel_failed_for_tests();
        let log = dir.join("log5.txt");
        let mut pump = FramePump::default();
        pump.set_ffmpeg_for_tests(stub_ffmpeg_script(&dir, "stub5", 3, 6, 1, 0, true, &log));
        pump.start_file(
            "/fake.mp4",
            0.0,
            2,
            2,
            10,
            crate::video::memtrace::Job::Playback,
        )
        .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while pump.produced() < 3 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(pump.produced() >= 3, "the first frames arrive");
        pump.stop();
        assert!(
            matches!(pump.status(), PumpStatus::Stopped),
            "{:?}",
            pump.status()
        );
        std::thread::sleep(Duration::from_millis(300));
        let text = std::fs::read_to_string(&log).unwrap();
        let calls: Vec<&str> = text.lines().collect();
        assert_eq!(calls.len(), 1, "the retry never started: {calls:?}");
        // The guard removes the folder, pass or fail.
    }

    /// Decodes a clip's raw planes (`rgb24` or the YUV packing) through ffmpeg.
    fn raw_planes(ffmpeg: &std::path::Path, clip: &std::path::Path, pix_fmt: &str) -> Vec<u8> {
        let out = std::process::Command::new(ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(clip)
            .args(["-f", "rawvideo", "-pix_fmt", pix_fmt, "-"])
            .output()
            .unwrap();
        assert!(out.status.success(), "decode to {pix_fmt} failed");
        out.stdout
    }

    /// Mean and largest per-channel difference between two raw buffers.
    fn channel_diff(a: &[u8], b: &[u8]) -> (f64, u8) {
        let mut sum = 0_u64;
        let mut max = 0_u8;
        for (x, y) in a.iter().zip(b) {
            let d = x.abs_diff(*y);
            sum += d as u64;
            max = max.max(d);
        }
        (sum as f64 / a.len().max(1) as f64, max)
    }

    /// The YUV→RGB conversion must land on the pixels ffmpeg's own swscale
    /// produces for the same clip: a gentle colour-ramp field is encoded with
    /// explicit colour metadata, decoded once to `rgb24` (ffmpeg's answer) and
    /// once to the raw YUV planes the store holds, the planes are converted
    /// with [`yuv420_to_rgb`], and the two are compared. The ramp keeps the
    /// chroma gentle, so the bilinear chroma rows and swscale's nearest-chroma
    /// rows agree to a level or two (on real footage the measured mean is
    /// 0.77); a conversion that ignored the clip's range or matrix would land
    /// several levels away on at least one of the three cases below, which is
    /// what this test pins down. Skipped without ffmpeg.
    #[test]
    fn the_yuv_conversion_matches_ffmpegs_own_rgb_decode() {
        let Some(ffmpeg) = crate::video::ffmpeg::find_ffmpeg_for_host() else {
            eprintln!("no ffmpeg on this host: the pixel match is not measured");
            return;
        };
        let guard = crate::testdirs::TempDirGuard::new("yuv-match");
        let dir = guard.path().to_path_buf();
        for (name, encode, packing, right) in [
            (
                "pc-bt709",
                vec![
                    "-pix_fmt",
                    "yuvj420p",
                    "-color_range",
                    "pc",
                    "-colorspace",
                    "bt709",
                ],
                "yuvj420p",
                YuvColor {
                    full: true,
                    bt709: true,
                },
            ),
            // x264 spells BT.601 as `smpte170m`; the app's rules resolve it
            // to the same limited-range, BT.601 matrix swscale then uses.
            (
                "tv-601",
                vec![
                    "-pix_fmt",
                    "yuv420p",
                    "-color_range",
                    "tv",
                    "-colorspace",
                    "smpte170m",
                ],
                "yuv420p",
                YuvColor {
                    full: false,
                    bt709: false,
                },
            ),
            // An untagged SD clip keeps the resolution default: limited range,
            // BT.601 — the same answer ffmpeg's swscale gives for it.
            (
                "untagged",
                vec!["-pix_fmt", "yuv420p"],
                "yuv420p",
                YuvColor {
                    full: false,
                    bt709: false,
                },
            ),
        ] {
            let clip = dir.join(format!("{name}.mp4"));
            let status = std::process::Command::new(&ffmpeg)
                .args([
                    "-y",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=black:s=64x48:r=10,geq=r='128+X':g='128+Y':b='128+(X+Y)/2'",
                ])
                .args(["-frames:v", "2"])
                .args(&encode)
                .arg(&clip)
                .status()
                .unwrap();
            assert!(status.success(), "{name}: the encode failed");
            let rgb = raw_planes(&ffmpeg, &clip, "rgb24");
            let yuv = raw_planes(&ffmpeg, &clip, packing);
            let rgb_frame = 64 * 48 * 3;
            let yuv_frame = rgb_frame / 2;
            assert_eq!(rgb.len() % rgb_frame, 0, "{name}: geometry");
            assert_eq!(yuv.len() % yuv_frame, 0, "{name}: geometry");
            let frames = rgb.len() / rgb_frame;
            let mut right_sum = 0_f64;
            let mut right_max = 0_u8;
            let mut mine = Vec::new();
            for i in 0..frames {
                yuv420_to_rgb(
                    &yuv[i * yuv_frame..(i + 1) * yuv_frame],
                    64,
                    48,
                    right,
                    &mut mine,
                );
                let (m, x) = channel_diff(&rgb[i * rgb_frame..(i + 1) * rgb_frame], &mine);
                right_sum += m;
                right_max = right_max.max(x);
            }
            let right_mean = right_sum / frames as f64;
            eprintln!("{name}: mean {right_mean:.2}, max {right_max}");
            assert!(
                right_mean <= 1.0,
                "{name}: mean channel diff {right_mean:.2} against ffmpeg's rgb24"
            );
            assert!(right_max <= 4, "{name}: max channel diff {right_max}");
        }
    }

    #[test]
    fn zero_dims_and_tiny_frames_are_refused_not_looped_or_panicked() {
        assert_eq!(Frame::store_byte_len(0, 4, false), None);
        assert_eq!(Frame::store_byte_len(4, 0, true), None);
        assert_eq!(Frame::store_byte_len(2, 2, true), Some(6));
        let color = YuvColor {
            full: true,
            bt709: false,
        };
        let mut out = vec![1, 2, 3];
        yuv420_to_rgb(&[128, 128, 128], 1, 1, color, &mut out);
        assert!(out.is_empty());
        yuv420_to_rgb(&[0; 6], 2, 2, color, &mut out);
        assert_eq!(out.len(), 12);
        let zero = Frame {
            width: 0,
            height: 4,
            rgb: vec![1, 2, 3],
            yuv: None,
            compressed: true,
            seq: 0,
        };
        let mut buf = Vec::new();
        assert!(!zero.decompress_into(&mut buf));
        // A short decompression is no frame either.
        let short = Frame {
            width: 2,
            height: 2,
            rgb: lz4_flex::compress(&[0u8; 6]),
            yuv: None,
            compressed: true,
            seq: 0,
        };
        assert!(!short.decompress_into(&mut buf));
    }
}
