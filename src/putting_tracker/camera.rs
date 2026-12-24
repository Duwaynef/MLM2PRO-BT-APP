//! Background camera capture thread, format negotiation, and lock-minimal
//! preview snapshot management.

use super::capture::{decode_at_least, shrink_rgb, CameraMode, OpenCamera};
// The Windows camera list initialises the backend inside the merged list.
#[cfg(not(target_os = "windows"))]
use super::capture::init_backend;
use super::replay::{
    effective_fps, encode_putt_replay_mp4, BufferedFrame, FrameRingBuffer, PuttReplayMeta,
};
use super::state_machine::{PuttResult, PuttTrackerState, TrackerState};
use super::vision::{
    detect_ball_with_scratch, DetectedBall, IgnoredBall, VisionScratch, ZoneColumns,
};
use super::{NativePuttingConfig, PuttingReplayQuality};
use crate::logger::AppLogger;
use nokhwa::Buffer;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// DEF-24: per-session stop token. [`NativePuttingTracker::start`] mints a
/// monotonically increasing generation and every stop path (`stop`,
/// `stop_nonblocking`, `stop_with_timeout`, `Drop`) bumps it, so a capture
/// thread from a stopped/replaced session fails [`SessionGate::active`] and
/// can never overwrite the post-stop idle snapshot — or a newer session's
/// state — with stale `running=true` frames. This closes the race where a
/// thread DETACHED after `stop_with_timeout` timed out (busy camera I/O)
/// woke up after the deadline and clobbered the idle snapshot.
#[derive(Clone)]
struct SessionGate {
    gen: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
    my_gen: u64,
    /// Counts the requests to restart the camera's stream
    /// ([`NativePuttingTracker::restart_camera`]).
    restarts: Arc<AtomicU64>,
}

impl SessionGate {
    /// True only while this gate's session is still current AND running.
    /// Capture threads must re-check this under the snapshot mutex immediately
    /// before every snapshot publish.
    fn active(&self) -> bool {
        self.gen.load(Ordering::SeqCst) == self.my_gen && self.running.load(Ordering::SeqCst)
    }
}

#[derive(Clone)]
pub struct TrackerSnapshot {
    pub rgba: Arc<Vec<u8>>,
    #[allow(dead_code)]
    pub frame_seq: u64,
    /// Size of the preview in `rgba`.
    pub width: u32,
    pub height: u32,
    /// Size of the picture that `detected_ball` and `trail` are measured in.
    pub tracking_size: (f32, f32),
    pub state: TrackerState,
    /// Frames the camera delivered in the last second.
    pub fps: f32,
    /// How many of them were tracked. Fewer if the computer is too slow.
    pub tracked_fps: f32,
    /// Counts how often a camera was opened, once its first frame arrived:
    /// settings are not read or sent while it starts.
    pub opened: u64,
    /// The camera `modes` is about.
    pub camera_index: u32,
    /// Everything that camera offers, largest and fastest first.
    pub modes: Arc<Vec<CameraMode>>,
    /// The mode it was asked for.
    pub mode: Option<CameraMode>,
    pub detected_ball: Option<DetectedBall>,
    pub ignored_ball: Option<IgnoredBall>,
    pub trail: Vec<(f32, f32)>,
    pub last_putt: Option<(f32, f32)>,
    pub error: Option<String>,
    pub running: bool,
}

impl Default for TrackerSnapshot {
    fn default() -> Self {
        Self {
            rgba: Arc::new(Vec::new()),
            frame_seq: 0,
            width: 0,
            height: 0,
            tracking_size: (0.0, 0.0),
            state: TrackerState::Idle,
            fps: 0.0,
            tracked_fps: 0.0,
            opened: 0,
            camera_index: 0,
            modes: Arc::default(),
            mode: None,
            detected_ball: None,
            ignored_ball: None,
            trail: Vec::new(),
            last_putt: None,
            error: None,
            running: false,
        }
    }
}

/// One detected putt, as the on-shot callback receives it.
#[derive(Debug, Clone, Copy)]
pub struct PuttShot {
    /// The speed that goes out: the measured one times the user's
    /// multiplier, never raised.
    pub speed_mph: f32,
    pub hla_deg: f32,
    /// The measured speed before the multiplier.
    pub raw_speed_mph: f32,
    pub speed_multiplier: f32,
    /// The resting ball's average radius, in pixels.
    pub ball_radius_px: f32,
    pub camera_fps: u32,
    /// The speed is the tracker's own measurement: no multiplier is set.
    pub speed_measured: bool,
}

/// On-shot callback: one [`PuttShot`].
pub type ShotCallback = Arc<dyn Fn(PuttShot) + Send + Sync>;

/// The finished video of a putt.
#[derive(Debug, Clone, PartialEq)]
pub struct PuttClip {
    /// Temporary MP4. The receiver deletes it.
    pub path: PathBuf,
    pub fps: u32,
    /// What the [`ShotCallback`] was called with. Encoding takes a while, so this
    /// may not be the latest putt any more.
    pub ball_speed: f32,
    pub hla_deg: f32,
}

/// Putt replay callback. Called from a background thread some time after the
/// [`ShotCallback`].
pub type ReplayCallback = Arc<dyn Fn(PuttClip) + Send + Sync>;

/// How long a replay goes on after the putt was measured.
const REPLAY_POST_ROLL: Duration = Duration::from_millis(600);

/// The clip of a measured putt while its post-roll is still being captured.
struct PendingReplay {
    frames: Vec<BufferedFrame>,
    until: Instant,
    quality: PuttingReplayQuality,
    putt: (f32, f32),
    meta: PuttReplayMeta,
}

impl PendingReplay {
    /// `scale` is the size of `frames` relative to what `putt` was measured in.
    fn new(
        frames: Vec<BufferedFrame>,
        putt: PuttResult,
        cfg: &NativePuttingConfig,
        scale: f32,
        now: Instant,
    ) -> Self {
        let up = |(x, y): (f32, f32)| (x * scale, y * scale);
        Self {
            frames,
            until: now + REPLAY_POST_ROLL,
            quality: cfg.replay_quality,
            putt: (putt.ball_speed, putt.hla_deg),
            meta: PuttReplayMeta {
                ball_speed_mph: putt.ball_speed as f64,
                hla_deg: putt.hla_deg as f64,
                vla_deg: 0.0,
                trail: putt.trail.into_iter().map(up).collect(),
                detection_line: putt.detection_line.map(|(a, b)| (up(a), up(b))),
                start_zone_x: (cfg.start_zone_x_min, cfg.start_zone_x_max),
                track_zone_x: (cfg.track_zone_x_min, cfg.track_zone_x_max),
                roi_y: (cfg.roi_y_min, cfg.roi_y_max),
            },
        }
    }

    /// Adds a post-roll frame. One of another size (the camera was switched)
    /// ends the clip instead.
    fn push(&mut self, frame: BufferedFrame) {
        if self.frames.last().is_some_and(|l| l.size() != frame.size()) {
            self.until = frame.captured_at;
        } else {
            self.frames.push(frame);
        }
    }

    /// Encodes the clip on its own thread and hands it to `on_replay`.
    fn finish(self, on_replay: ReplayCallback, logger: Option<AppLogger>) {
        let thread_logger = logger.clone();
        let spawned = std::thread::Builder::new()
            .name("putt-replay-encode".into())
            .spawn(move || {
                let fps = effective_fps(&self.frames);
                match encode_putt_replay_mp4(&self.frames, fps, self.quality, &self.meta) {
                    Ok(path) => on_replay(PuttClip {
                        path,
                        fps,
                        ball_speed: self.putt.0,
                        hla_deg: self.putt.1,
                    }),
                    Err(e) => {
                        if let Some(logger) = thread_logger {
                            logger.error(format!("Putt replay not saved: {e}"));
                        }
                    }
                }
            });
        if let (Err(e), Some(logger)) = (spawned, logger) {
            logger.error(format!("Putt replay not saved: cannot start encoder: {e}"));
        }
    }
}

/// Maximum number of recent raw camera frames kept for auto-calibration.
const RECENT_FRAME_CAP: usize = 30;

/// Keeps the newest compressed frames for auto-calibration. The gate is
/// checked under the same lock as the push: once a stop is requested the
/// gate goes stale and nothing more is kept, and a push that slipped in
/// before the stop is wiped by the stop path's clear — so a stopped or
/// replaced session can never leave frames behind.
fn push_recent_frame(buf: &Mutex<VecDeque<Buffer>>, image: Buffer, gate: &SessionGate) {
    let mut recent = lock_unpoisoned(buf);
    if !gate.active() {
        return;
    }
    if recent
        .front()
        .is_some_and(|f| f.resolution() != image.resolution())
    {
        recent.clear();
    }
    while recent.len() >= RECENT_FRAME_CAP {
        recent.pop_front();
    }
    recent.push_back(image);
}

pub struct NativePuttingTracker {
    running: Arc<AtomicBool>,
    /// DEF-24: session generation counter (see [`SessionGate`]).
    session_gen: Arc<AtomicU64>,
    shared_cfg: Arc<Mutex<NativePuttingConfig>>,
    snapshot: Arc<Mutex<TrackerSnapshot>>,
    /// Most recent compressed frames, regardless of whether replay saving is on,
    /// so auto-calibration can decode them on its own worker thread.
    recent_frames: Arc<Mutex<VecDeque<Buffer>>>,
    handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    logger: Option<AppLogger>,
    on_replay: Option<ReplayCallback>,
    /// Whether a Pureplay simulator is active right now; the camera thread
    /// reads it every frame and the tracker locks the speed multiplier to
    /// 1.0 while it is set (the putting window keeps it in step with the
    /// app state, so a connect or disconnect takes effect at once).
    pureplay_active: Arc<AtomicBool>,
    /// See [`SessionGate::restarts`].
    restarts: Arc<AtomicU64>,
}

impl Default for NativePuttingTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for NativePuttingTracker {
    fn drop(&mut self) {
        self.stop_nonblocking();
    }
}

impl NativePuttingTracker {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            session_gen: Arc::new(AtomicU64::new(0)),
            shared_cfg: Arc::new(Mutex::new(NativePuttingConfig::default())),
            snapshot: Arc::new(Mutex::new(TrackerSnapshot::default())),
            recent_frames: Arc::new(Mutex::new(VecDeque::new())),
            handle: Arc::new(Mutex::new(None)),
            logger: None,
            on_replay: None,
            pureplay_active: Arc::new(AtomicBool::new(false)),
            restarts: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Records dropped putts in the app log at debug level.
    pub fn with_logger(mut self, logger: AppLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    /// Receives a video clip of every putt while `save_replays` is on. Without a
    /// callback no frames are kept.
    pub fn with_replay_callback(mut self, on_replay: ReplayCallback) -> Self {
        self.on_replay = Some(on_replay);
        self
    }

    /// Enumerates cameras with a safe empty fallback on error. On Windows the
    /// list is the merged one: the Media Foundation cameras plus the ones only
    /// DirectShow sees (an SV305 Pro astro camera, for one), so the indices
    /// match what [`super::capture::OpenCamera::open`] opens.
    pub fn list_cameras() -> Vec<(u32, String)> {
        #[cfg(target_os = "windows")]
        {
            super::capture::merged_camera_list()
                .iter()
                .enumerate()
                .map(|(i, camera)| (i as u32, camera.name.clone()))
                .collect()
        }
        #[cfg(not(target_os = "windows"))]
        {
            use nokhwa::utils::ApiBackend;
            init_backend();
            match nokhwa::query(ApiBackend::Auto) {
                Ok(list) => list
                    .iter()
                    .enumerate()
                    .map(|(i, info)| (i as u32, info.human_name()))
                    .collect(),
                Err(_) => Vec::new(),
            }
        }
    }

    pub fn start(&self, config: NativePuttingConfig, on_shot: ShotCallback) {
        self.stop();

        {
            let mut cfg = lock_unpoisoned(&self.shared_cfg);
            *cfg = config;
        }
        // DEF-24: mint a fresh session generation. Every stop path bumps the
        // counter, so this thread's [`SessionGate`] goes stale the moment a
        // stop is requested — its snapshot publishes are then rejected.
        let my_gen = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.running.store(true, Ordering::SeqCst);

        let gate = SessionGate {
            gen: self.session_gen.clone(),
            running: self.running.clone(),
            my_gen,
            restarts: self.restarts.clone(),
        };
        let shared_cfg = self.shared_cfg.clone();
        let snapshot = self.snapshot.clone();
        let recent_frames = self.recent_frames.clone();
        let logger = self.logger.clone();
        let on_replay = self.on_replay.clone();
        let pureplay = self.pureplay_active.clone();

        let handle = std::thread::Builder::new()
            .name("putting-tracker".into())
            .spawn(move || {
                capture_loop(
                    gate,
                    shared_cfg,
                    snapshot,
                    recent_frames,
                    on_shot,
                    on_replay,
                    logger,
                    pureplay,
                );
            });
        match handle {
            Ok(h) => *lock_unpoisoned(&self.handle) = Some(h),
            Err(e) => {
                self.running.store(false, Ordering::SeqCst);
                let mut snap = lock_unpoisoned(&self.snapshot);
                snap.error = Some(format!("failed to spawn capture thread: {e}"));
                snap.running = false;
            }
        }
    }

    /// Live-updates the config; the capture thread restarts the camera only
    /// when the camera or its mode changed.
    pub fn update_config(&self, config: NativePuttingConfig) {
        let mut cfg = lock_unpoisoned(&self.shared_cfg);
        if cfg.camera_settings() != config.camera_settings() {
            // The capture thread reopens the camera on a settings change: the
            // old stream's frames must not mix with the new one's.
            lock_unpoisoned(&self.recent_frames).clear();
        }
        *cfg = config;
    }

    /// Sets whether a Pureplay simulator is active. The running camera
    /// thread reads this every frame, so the speed multiplier the tracker
    /// uses follows the app state live: 1.0 while set (the speed then
    /// counts as measured), the saved value otherwise. The saved value is
    /// never touched.
    pub fn set_pureplay_active(&self, active: bool) {
        self.pureplay_active.store(active, Ordering::SeqCst);
    }

    /// Closes and reopens the camera's stream, for settings the camera only
    /// uses from the start of a stream. The new stream is a different picture,
    /// so the recent frames (old camera) are dropped with it.
    pub fn restart_camera(&self) {
        self.restarts.fetch_add(1, Ordering::SeqCst);
        lock_unpoisoned(&self.recent_frames).clear();
    }

    /// (session generation, restart count): the generation changes on every
    /// stop/start and the restart count on every camera restart, so a running
    /// ball job can tell whether its frames still come from the session and
    /// camera it started on before its result is applied.
    pub fn session_stamp(&self) -> (u64, u64) {
        (
            self.session_gen.load(Ordering::SeqCst),
            self.restarts.load(Ordering::SeqCst),
        )
    }

    #[allow(dead_code)]
    pub fn current_config(&self) -> NativePuttingConfig {
        lock_unpoisoned(&self.shared_cfg).clone()
    }

    #[allow(dead_code)]
    pub fn bypass_club_check(&self) -> bool {
        lock_unpoisoned(&self.shared_cfg).send_without_pt_club
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// A live handle on the running flag. The app shares it with the shared
    /// context at startup, so a stop is visible to the drop rule at once —
    /// no UI frame has to pass in between.
    pub fn running_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.running)
    }

    /// Stops the thread and joins it (no-op when not running).
    pub fn stop(&self) {
        // DEF-24: bump the session generation FIRST so the capture thread's
        // next snapshot publish is rejected even if it is mid-frame.
        self.session_gen.fetch_add(1, Ordering::SeqCst);
        self.running.store(false, Ordering::SeqCst);
        if let Some(h) = lock_unpoisoned(&self.handle).take() {
            let _ = h.join();
        }
        lock_unpoisoned(&self.recent_frames).clear();
        let mut snap = lock_unpoisoned(&self.snapshot);
        snap.running = false;
        snap.state = TrackerState::Idle;
    }

    /// Signals the capture thread to stop without blocking the caller
    /// (detaches the join handle so UI teardown cannot stall on camera I/O).
    pub fn stop_nonblocking(&self) {
        // DEF-24: bump the session generation FIRST (see [`Self::stop`]).
        self.session_gen.fetch_add(1, Ordering::SeqCst);
        self.running.store(false, Ordering::SeqCst);
        let _ = lock_unpoisoned(&self.handle).take();
        lock_unpoisoned(&self.recent_frames).clear();
        let mut snap = lock_unpoisoned(&self.snapshot);
        snap.running = false;
        snap.state = TrackerState::Idle;
    }

    /// Signals the capture thread to stop and waits up to `timeout` for it to
    /// finish, then reaps it. Returns `true` if the thread had already stopped
    /// (or was not running), `false` if it was still busy at the deadline and
    /// had to be detached.
    ///
    /// DEF-24: app exit uses this *bounded* wait so the camera thread is reaped
    /// promptly (the baseline waited indefinitely) without risking an unbounded
    /// stall on camera I/O during teardown. The putting-window close path keeps
    /// using [`Self::stop_nonblocking`] so the UI never blocks.
    ///
    /// DEF-24: the session generation is bumped BEFORE the wait, so a thread
    /// detached at the deadline can never wake up afterwards and clobber the
    /// post-stop idle snapshot (its [`SessionGate`] is already stale).
    pub fn stop_with_timeout(&self, timeout: Duration) -> bool {
        self.session_gen.fetch_add(1, Ordering::SeqCst);
        self.running.store(false, Ordering::SeqCst);
        let handle = lock_unpoisoned(&self.handle).take();
        let mut finished = handle.is_none();
        if let Some(h) = handle {
            let deadline = Instant::now() + timeout;
            loop {
                if h.is_finished() {
                    let _ = h.join();
                    finished = true;
                    break;
                }
                if Instant::now() >= deadline {
                    break; // deadline hit: drop the handle to detach the thread
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        lock_unpoisoned(&self.recent_frames).clear();
        let mut snap = lock_unpoisoned(&self.snapshot);
        snap.running = false;
        snap.state = TrackerState::Idle;
        finished
    }

    pub fn snapshot(&self) -> TrackerSnapshot {
        lock_unpoisoned(&self.snapshot).clone()
    }

    /// Returns up to `max_frames` of the most recent camera frames decoded and
    /// shrunk to tracking size as RGBA8 (`w * h * 4` bytes each). All returned
    /// frames share `(width, height)`. Frames that fail to decode or differ in
    /// size from the first decoded frame are skipped.
    pub fn recent_tracking_frames(&self, max_frames: usize) -> (Vec<Vec<u8>>, usize, usize) {
        if max_frames == 0 {
            return (Vec::new(), 0, 0);
        }
        let buffers: Vec<Buffer> = {
            let recent = lock_unpoisoned(&self.recent_frames);
            let skip = recent.len().saturating_sub(max_frames);
            recent.iter().skip(skip).cloned().collect()
        };
        if buffers.is_empty() {
            return (Vec::new(), 0, 0);
        }
        let limit = TRACKING_HEIGHT as usize;
        let mut rgb = Vec::new();
        let mut small = Vec::new();
        let mut frames = Vec::with_capacity(buffers.len());
        let mut size = (0usize, 0usize);
        for image in buffers {
            let Ok(full) = decode_at_least(&image, TRACKING_HEIGHT, &mut rgb) else {
                continue;
            };
            let (src, (w, h)) = if full.1 > limit {
                let s = shrink_rgb(&rgb, full, limit, &mut small);
                (&*small, s)
            } else {
                (&*rgb, full)
            };
            if w == 0 || h == 0 {
                continue;
            }
            if size == (0, 0) {
                size = (w, h);
            } else if size != (w, h) {
                continue;
            }
            let mut rgba = Vec::with_capacity(w * h * 4);
            for px in src.as_chunks::<3>().0.iter().take(w * h) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            frames.push(rgba);
        }
        (frames, size.0, size.1)
    }

    /// Pushes one frame under a gate that is active right now; tests outside
    /// this module use it when the session is not stopped or restarted.
    #[cfg(test)]
    pub fn push_recent_frame_for_test(&self, image: Buffer) {
        let gate = self.active_gate_for_test();
        push_recent_frame(&self.recent_frames, image, &gate);
    }

    /// A gate for this tracker's current session, still active while nothing
    /// stops or restarts it.
    #[cfg(test)]
    fn active_gate_for_test(&self) -> SessionGate {
        SessionGate {
            gen: self.session_gen.clone(),
            running: self.running.clone(),
            my_gen: self.session_gen.load(Ordering::SeqCst),
            restarts: self.restarts.clone(),
        }
    }

    #[cfg(test)]
    pub fn set_running_for_test(&self, running: bool) {
        self.running.store(running, Ordering::SeqCst);
    }
}

/// What one tracked frame changes in the snapshot.
struct FrameUpdate {
    /// RGBA picture with its size. Not every frame has one.
    preview: Option<(Vec<u8>, u32, u32)>,
    tracking_size: (f32, f32),
    state: TrackerState,
    fps: f32,
    tracked_fps: f32,
    detected: Option<DetectedBall>,
    ignored: Option<IgnoredBall>,
    trail: Vec<(f32, f32)>,
    last_putt: Option<(f32, f32)>,
}

/// DEF-24: publishes one captured frame to the shared snapshot, but ONLY
/// while `gate` is still the current session. The gate is re-checked under
/// the snapshot lock, so a detached (timed-out) capture thread can never
/// overwrite the post-stop idle snapshot — or a newer session's state — with
/// a stale `running=true` frame. Returns whether it was published.
fn publish_frame_snapshot(
    snapshot: &Mutex<TrackerSnapshot>,
    gate: &SessionGate,
    update: FrameUpdate,
) -> bool {
    let mut snap = lock_unpoisoned(snapshot);
    if !gate.active() {
        return false;
    }
    if let Some((rgba, width, height)) = update.preview {
        snap.rgba = Arc::new(rgba);
        (snap.width, snap.height) = (width, height);
        snap.frame_seq = snap.frame_seq.wrapping_add(1);
    }
    snap.tracking_size = update.tracking_size;
    snap.state = update.state;
    snap.fps = update.fps;
    snap.tracked_fps = update.tracked_fps;
    snap.detected_ball = update.detected;
    snap.ignored_ball = update.ignored;
    snap.trail = update.trail;
    snap.last_putt = update.last_putt;
    snap.running = true;
    snap.error = None;
    true
}

/// DEF-24: gated error publish (replaces the old ungated `set_err!` macro):
/// never touches the snapshot once the session has been stopped/replaced.
fn publish_tracker_error(snapshot: &Mutex<TrackerSnapshot>, gate: &SessionGate, msg: String) {
    let mut snap = lock_unpoisoned(snapshot);
    if !gate.active() {
        return;
    }
    snap.error = Some(msg);
    snap.running = true;
}

/// Deliver a detected putt unless the session was stopped while its frame was
/// being captured or processed. Returns whether it was delivered.
fn emit_shot(gate: &SessionGate, on_shot: &ShotCallback, putt: PuttShot) -> bool {
    let active = gate.active();
    if active {
        on_shot(putt);
    }
    active
}

/// Height that frames are tracked in, whatever the camera's resolution. The
/// radius limits and the manual scale are set for it.
pub(super) const TRACKING_HEIGHT: u32 = 480;
/// Least height of the preview, if the camera has that much.
pub(super) const PREVIEW_HEIGHT: u32 = 720;
/// The preview needs no more frames than a screen shows.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(15);

/// A frame on its way from the camera.
struct Captured {
    image: Buffer,
    at: Instant,
    /// Its analysis, once done. `None` if all workers were busy: then it is only
    /// part of the replay.
    analysis: Option<Receiver<Result<Analysis, String>>>,
}

struct Job {
    image: Buffer,
    cfg: Arc<NativePuttingConfig>,
    preview: bool,
    reply: SyncSender<Result<Analysis, String>>,
}

struct Analysis {
    width: usize,
    height: usize,
    ball: Option<DetectedBall>,
    ignored: Option<IgnoredBall>,
    preview: Option<(Vec<u8>, u32, u32)>,
}

/// Events within the last second.
#[derive(Default)]
struct Rate(VecDeque<Instant>);

impl Rate {
    fn count(&mut self, at: Instant) {
        self.0.push_back(at);
        let old = |t: &Instant| at.saturating_duration_since(*t) > Duration::from_secs(1);
        while self.0.front().is_some_and(old) {
            self.0.pop_front();
        }
    }

    fn per_second(&self) -> f32 {
        self.0.len() as f32
    }
}

/// Decides which camera frames get processed when the user limits the
/// processing rate. Works on the frames' capture times, so it is right at any
/// camera rate: a slow camera loses nothing, a fast one is thinned out evenly.
#[derive(Default)]
pub(super) struct FrameLimiter {
    /// When the next kept frame is due.
    due: Option<Instant>,
}

impl FrameLimiter {
    /// Whether the frame captured at `at` is processed. `limit` is the most
    /// frames a second, `None` for no limit.
    pub(super) fn keep(&mut self, at: Instant, limit: Option<u32>) -> bool {
        let Some(limit) = limit.filter(|l| *l > 0) else {
            self.due = None;
            return true;
        };
        let period = Duration::from_secs_f64(1.0 / limit as f64);
        // A frame a little early still counts: camera timing jitters, and a
        // camera running at the limit must not lose every other frame.
        let slack = period / 8;
        let due = *self.due.get_or_insert(at);
        if at + slack < due {
            return false;
        }
        // Keeps the rhythm; after a gap (slower camera, pause) starts over.
        self.due = Some(if at.saturating_duration_since(due) >= period {
            at + period
        } else {
            due + period
        });
        true
    }
}

/// The frame rate a putt reports: the camera's own measured rate (the frames
/// it delivered in the last second, rounded) when the counter has samples,
/// else the configured one. The setting is 0 for automatic, so reporting the
/// configured value alone would log 0 forever.
fn logged_camera_fps(measured_per_second: f32, configured: u32) -> u32 {
    let measured = measured_per_second.round();
    if measured >= 1.0 {
        measured as u32
    } else if configured == super::UNLIMITED_FPS {
        0
    } else {
        configured
    }
}

/// Runs a tracking session: one thread reads the camera, so that no frame is
/// missed, several unpack and search the frames, and this one puts the results
/// in order. Unpacking one 4K frame takes about as long as a frame lasts at
/// 60 fps, so a single thread could not keep up.
#[allow(clippy::too_many_arguments)]
fn capture_loop(
    gate: SessionGate,
    shared_cfg: Arc<Mutex<NativePuttingConfig>>,
    snapshot: Arc<Mutex<TrackerSnapshot>>,
    recent_frames: Arc<Mutex<VecDeque<Buffer>>>,
    on_shot: ShotCallback,
    on_replay: Option<ReplayCallback>,
    logger: Option<AppLogger>,
    pureplay: Arc<AtomicBool>,
) {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let workers = (cores / 2).clamp(2, 6);
    let (jobs_tx, jobs_rx) = mpsc::sync_channel(workers);
    let jobs_rx = Mutex::new(jobs_rx);
    let (frames_tx, frames_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| analyze_frames(&jobs_rx));
        }
        let (gate_ref, cfg, snap) = (&gate, &shared_cfg, &snapshot);
        let read_logger = logger.clone();
        scope.spawn(move || read_camera(gate_ref, cfg, snap, jobs_tx, frames_tx, read_logger));
        track_frames(
            &gate,
            &shared_cfg,
            &snapshot,
            &recent_frames,
            frames_rx,
            on_shot,
            on_replay,
            logger,
            &pureplay,
        );
    });

    // DEF-24: only reset the snapshot while this session is still current —
    // a detached stale thread must not clobber a newer session's state (and
    // the stop paths already reset it for the normal case).
    let mut snap = lock_unpoisoned(&snapshot);
    if gate.active() {
        snap.running = false;
        snap.state = TrackerState::Idle;
    }
}

/// Reads the camera until the session ends, (re)opening it as needed.
fn read_camera(
    gate: &SessionGate,
    shared_cfg: &Mutex<NativePuttingConfig>,
    snapshot: &Mutex<TrackerSnapshot>,
    jobs: SyncSender<Job>,
    frames: Sender<Captured>,
    logger: Option<AppLogger>,
) {
    let mut camera: Option<OpenCamera> = None;
    let mut opened_for = None;
    let mut last_preview: Option<Instant> = None;
    let mut limiter = FrameLimiter::default();
    // The camera was opened and its first frame has not arrived yet.
    let mut starting = false;
    // The last open failure the app log saw: the loop retries every 300 ms,
    // and the same failure must not be logged over and over.
    let mut last_error: Option<String> = None;
    while gate.active() {
        let cfg = Arc::new(lock_unpoisoned(shared_cfg).clone());
        let wanted = Some((cfg.camera_settings(), gate.restarts.load(Ordering::SeqCst)));
        if camera.is_none() || opened_for != wanted {
            // Closed first, so that the OS releases the device.
            drop(camera.take());
            match OpenCamera::open(&cfg, logger.as_ref()) {
                Ok(open) => {
                    // DEF-24: gated publish — a stopped/replaced session
                    // must never mark the snapshot running.
                    let mut snap = lock_unpoisoned(snapshot);
                    if gate.active() {
                        snap.camera_index = cfg.camera_index;
                        snap.modes = Arc::new(open.modes.clone());
                        snap.mode = open.mode;
                        snap.frame_seq = 0;
                        snap.error = None;
                        snap.running = true;
                    }
                    drop(snap);
                    camera = Some(open);
                    opened_for = wanted;
                    starting = true;
                    last_error = None;
                }
                Err(e) => {
                    let text = format!("failed to open camera {}: {e}", cfg.camera_index);
                    if last_error.as_deref() != Some(text.as_str()) {
                        last_error = Some(text.clone());
                        if let Some(logger) = &logger {
                            logger.info(format!(
                                "Putting: {text} [{}]",
                                super::capture::camera_where(cfg.camera_index)
                            ));
                        }
                    }
                    publish_tracker_error(snapshot, gate, text);
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }
        let Some(open) = camera.as_mut() else {
            continue;
        };
        let image = match open.frame() {
            Ok(image) => image,
            Err(e) => {
                publish_tracker_error(snapshot, gate, format!("capture error: {e}"));
                // Try to recover by reopening.
                camera = None;
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
        };
        if std::mem::take(&mut starting) {
            let mut snap = lock_unpoisoned(snapshot);
            if gate.active() {
                snap.opened += 1;
            }
        }
        let at = Instant::now();
        // A frame over the processing limit is only kept for the replay: it is
        // never decoded, and the putt tracker never sees it.
        if !limiter.keep(at, cfg.processing_limit()) {
            if frames
                .send(Captured {
                    image,
                    at,
                    analysis: None,
                })
                .is_err()
            {
                break;
            }
            continue;
        }
        let preview = last_preview.is_none_or(|t| at.duration_since(t) >= PREVIEW_INTERVAL);
        let (reply, analysis) = mpsc::sync_channel(1);
        let job = Job {
            image: image.clone(),
            cfg,
            preview,
            reply,
        };
        let accepted = jobs.try_send(job).is_ok();
        if accepted && preview {
            last_preview = Some(at);
        }
        let analysis = accepted.then_some(analysis);
        if frames
            .send(Captured {
                image,
                at,
                analysis,
            })
            .is_err()
        {
            break;
        }
    }
}

/// Unpacks frames and looks for the ball in them, until there are no more jobs.
fn analyze_frames(jobs: &Mutex<Receiver<Job>>) {
    let mut rgb = Vec::new();
    let mut small = Vec::new();
    let mut scratch = VisionScratch::default();
    loop {
        let job = lock_unpoisoned(jobs).recv();
        let Ok(job) = job else { return };
        let result = analyze(&job, &mut rgb, &mut small, &mut scratch);
        // Nobody waits for it once the session ended.
        let _ = job.reply.send(result);
    }
}

fn analyze(
    job: &Job,
    rgb: &mut Vec<u8>,
    small: &mut Vec<u8>,
    scratch: &mut VisionScratch,
) -> Result<Analysis, String> {
    let cfg = &*job.cfg;
    let full = decode_at_least(&job.image, PREVIEW_HEIGHT, rgb)?;
    let limit = TRACKING_HEIGHT as usize;
    let (tracked, (width, height)) = if full.1 > limit {
        let size = shrink_rgb(rgb, full, limit, small);
        (&*small, size)
    } else {
        (&*rgb, full)
    };
    let ball = detect_ball_with_scratch(tracked, width, height, cfg, scratch);
    let preview = job.preview.then(|| {
        // The detection view only exists in the size that is tracked.
        let (source, (w, h)) = if cfg.show_mask {
            (tracked, (width, height))
        } else {
            (&*rgb, full)
        };
        let mut rgba = Vec::new();
        fill_preview_rgba(source, w, h, cfg, scratch, &mut rgba);
        (rgba, w as u32, h as u32)
    });
    Ok(Analysis {
        width,
        height,
        ball,
        ignored: scratch.ignored.take(),
        preview,
    })
}

/// Takes the frames in the order of capture, follows the putt and keeps the
/// replay buffer.
#[allow(clippy::too_many_arguments)]
fn track_frames(
    gate: &SessionGate,
    shared_cfg: &Mutex<NativePuttingConfig>,
    snapshot: &Mutex<TrackerSnapshot>,
    recent_frames: &Mutex<VecDeque<Buffer>>,
    frames: Receiver<Captured>,
    on_shot: ShotCallback,
    on_replay: Option<ReplayCallback>,
    logger: Option<AppLogger>,
    pureplay: &Arc<AtomicBool>,
) {
    let mut machine = PuttTrackerState::new();
    let mut ring = FrameRingBuffer::default();
    let mut pending_replay: Option<PendingReplay> = None;
    let (mut captured_rate, mut tracked_rate) = (Rate::default(), Rate::default());

    while gate.active() {
        let cfg = lock_unpoisoned(shared_cfg).clone();
        // The Pureplay lock follows the app state live: every frame takes
        // the current answer, so the next putt uses the effective speed
        // multiplier — 1.0 while a Pureplay simulator is active, the saved
        // value otherwise — without a restart.
        machine.set_pureplay_active(pureplay.load(Ordering::Relaxed));
        let replay_callback = on_replay.as_ref().filter(|_| cfg.save_replays);
        match replay_callback {
            // Checked here so that a failing camera cannot hold a clip back.
            Some(callback) => {
                if let Some(done) = pending_replay.take_if(|p| Instant::now() >= p.until) {
                    done.finish(callback.clone(), logger.clone());
                }
            }
            None => {
                ring.clear();
                pending_replay = None;
            }
        }
        let Captured {
            image,
            at,
            analysis,
        } = match frames.recv_timeout(Duration::from_millis(20)) {
            Ok(captured) => captured,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        captured_rate.count(at);
        push_recent_frame(recent_frames, image.clone(), gate);
        let full_height = image.resolution().height() as f32;
        let analysis = match analysis.and_then(|reply| reply.recv().ok()) {
            Some(Ok(analysis)) => Some(analysis),
            Some(Err(e)) => {
                publish_tracker_error(snapshot, gate, format!("frame decode error: {e}"));
                continue;
            }
            None => None,
        };

        if replay_callback.is_some() {
            let ball = analysis.as_ref().and_then(|a| {
                let scale = full_height / a.height as f32;
                let up = |b: DetectedBall| (b.cx * scale, b.cy * scale, b.radius_px * scale);
                a.ball.map(up)
            });
            let frame = BufferedFrame {
                image,
                captured_at: at,
                ball,
            };
            match &mut pending_replay {
                Some(pending) => pending.push(frame),
                None => ring.push(frame),
            }
        }
        let Some(analysis) = analysis else { continue };
        tracked_rate.count(at);

        let (w, h) = (analysis.width as f32, analysis.height as f32);
        if let Some(r) = machine.update_at(at, analysis.ball, w, h, &cfg) {
            let putt = PuttShot {
                speed_mph: r.ball_speed,
                hla_deg: r.hla_deg,
                raw_speed_mph: r.raw_speed_mph,
                speed_multiplier: r.speed_multiplier,
                ball_radius_px: r.ball_radius_px,
                // The rate the camera actually delivered, not the configured
                // one: the setting is 0 for automatic, and the log line (and
                // anything reading it) wants the real number.
                camera_fps: logged_camera_fps(captured_rate.per_second(), r.camera_fps),
                speed_measured: r.speed_measured,
            };
            let delivered = emit_shot(gate, &on_shot, putt);
            if delivered && replay_callback.is_some() {
                let scale = full_height / h;
                pending_replay = Some(PendingReplay::new(ring.take(), r, &cfg, scale, at));
            }
        }
        if let (Some(reason), Some(logger)) = (machine.take_rejection(), &logger) {
            logger.debug(format!("Putt rejected: {reason}"));
        }
        // DEF-24: the gated publish rejects stale sessions under the snapshot
        // lock (a detached busy thread can never clobber post-stop idle state).
        let update = FrameUpdate {
            preview: analysis.preview,
            tracking_size: (w, h),
            state: machine.state(),
            fps: captured_rate.per_second(),
            tracked_fps: tracked_rate.per_second(),
            detected: analysis.ball,
            ignored: analysis.ignored,
            trail: machine.trail(),
            last_putt: machine.last_putt(),
        };
        publish_frame_snapshot(snapshot, gate, update);
    }

    // Stopped during the post-roll: the putt still gets its (shorter) clip.
    if let (Some(pending), Some(callback)) = (pending_replay, on_replay) {
        pending.finish(callback, logger);
    }
}

/// Builds a clean RGBA preview frame without raster overlays (`putting_window`
/// paints crisp vector overlays for zones, trail, and detected ball).
/// When `cfg.show_mask` is enabled, reuses the morphologically opened ROI mask
/// already computed in `scratch.mask`.
fn fill_preview_rgba(
    rgb: &[u8],
    w: usize,
    h: usize,
    cfg: &NativePuttingConfig,
    scratch: &VisionScratch,
    rgba: &mut Vec<u8>,
) {
    let pixel_count = w * h;
    rgba.resize(pixel_count * 4, 0);

    if cfg.show_mask {
        let y0 = scratch.roi_y0.min(h);
        let y1 = scratch.roi_y1.min(h).max(y0);
        let roi_pixels = (y1 - y0) * w;

        // Top band outside ROI -> opaque black.
        for dst in rgba[..y0 * w * 4].as_chunks_mut::<4>().0 {
            *dst = [0, 0, 0, 255];
        }
        // ROI band -> opened binary mask from VisionScratch.
        let mask_slice = &scratch.mask[..roi_pixels.min(scratch.mask.len())];
        // A little more than the zones is searched, which would only confuse.
        let zones = ZoneColumns::new(cfg, w);
        let shown: Vec<bool> = (0..w).map(|x| zones.contain(x as f32, 0.0)).collect();
        for ((&m, dst), &shown) in mask_slice
            .iter()
            .zip(rgba[y0 * w * 4..y1 * w * 4].as_chunks_mut::<4>().0)
            .zip(shown.iter().cycle())
        {
            let v = if m != 0 && shown { 255 } else { 0 };
            *dst = [v, v, v, 255];
        }
        // Bottom band outside ROI -> opaque black.
        for dst in rgba[y1 * w * 4..].as_chunks_mut::<4>().0 {
            *dst = [0, 0, 0, 255];
        }
    } else {
        for (src, dst) in rgb
            .as_chunks::<3>()
            .0
            .iter()
            .take(pixel_count)
            .zip(rgba.as_chunks_mut::<4>().0)
        {
            *dst = [src[0], src[1], src[2], 255];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nokhwa::utils::{FrameFormat, Resolution};

    /// The putt reports the camera's measured rate, not the configured one:
    /// automatic (0) must not log 0 forever, and a real 59.94 reads as 60.
    /// Kept frames per second of a camera at `camera_fps` for `seconds`.
    fn kept_per_second(camera_fps: u32, limit: Option<u32>, seconds: u32) -> f64 {
        let start = Instant::now();
        let mut limiter = FrameLimiter::default();
        let total = camera_fps * seconds;
        let kept = (0..total)
            .filter(|i| {
                let at = start + Duration::from_secs_f64(*i as f64 / camera_fps as f64);
                limiter.keep(at, limit)
            })
            .count();
        kept as f64 / seconds as f64
    }

    #[test]
    fn the_limiter_thins_fast_cameras_to_the_limit() {
        for (camera, limit) in [
            (60, 40),
            (120, 40),
            (240, 60),
            (120, 90),
            (60, 30),
            (240, 30),
        ] {
            let rate = kept_per_second(camera, Some(limit), 5);
            assert!(
                (rate - limit as f64).abs() <= 1.0,
                "{camera} fps limited to {limit} kept {rate}"
            );
        }
    }

    #[test]
    fn the_limiter_never_drops_from_a_slower_or_equal_camera() {
        assert_eq!(kept_per_second(30, Some(60), 4), 30.0);
        assert_eq!(kept_per_second(60, Some(60), 4), 60.0);
        assert_eq!(kept_per_second(30, Some(30), 4), 30.0);
        assert_eq!(kept_per_second(120, None, 2), 120.0);
    }

    #[test]
    fn the_limiter_survives_a_jittery_camera_at_the_limit() {
        let start = Instant::now();
        let mut limiter = FrameLimiter::default();
        let kept = (0..60u32)
            .filter(|i| {
                let jitter = if i % 2 == 0 { 1.0 } else { -1.0 };
                let ms = *i as f64 * 1000.0 / 60.0 + jitter;
                limiter.keep(
                    start + Duration::from_secs_f64(ms.max(0.0) / 1000.0),
                    Some(60),
                )
            })
            .count();
        assert_eq!(kept, 60);
    }

    #[test]
    fn an_unlimited_setting_logs_the_measured_rate_or_automatic() {
        assert_eq!(
            logged_camera_fps(0.0, crate::putting_tracker::UNLIMITED_FPS),
            0
        );
        assert_eq!(
            logged_camera_fps(120.0, crate::putting_tracker::UNLIMITED_FPS),
            120
        );
    }

    #[test]
    fn the_putt_reports_the_measured_camera_rate() {
        assert_eq!(logged_camera_fps(59.94, 0), 60);
        assert_eq!(logged_camera_fps(30.0, 0), 30);
        assert_eq!(logged_camera_fps(12.5, 30), 13);
        // No samples yet (or almost none): fall back to the configured rate.
        assert_eq!(logged_camera_fps(0.0, 30), 30);
        assert_eq!(logged_camera_fps(0.4, 60), 60);
        assert_eq!(logged_camera_fps(0.0, 0), 0);
    }

    /// DEF-24: a tracker that was never started reports "finished" (nothing to
    /// reap) and leaves the snapshot idle.
    #[test]
    fn stop_with_timeout_returns_true_when_not_running() {
        let tracker = NativePuttingTracker::new();
        let finished = tracker.stop_with_timeout(Duration::from_millis(50));
        assert!(finished, "no running thread => immediately finished");
        let snap = tracker.snapshot();
        assert!(!snap.running);
    }

    /// DEF-24: a capture thread that exits on its own is joined within the
    /// budget (returns `true`).
    #[test]
    fn stop_with_timeout_joins_thread_that_finishes() {
        let tracker = NativePuttingTracker::new();
        let h = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
        });
        *lock_unpoisoned(&tracker.handle) = Some(h);

        let finished = tracker.stop_with_timeout(Duration::from_secs(2));
        assert!(
            finished,
            "a thread that exits within the budget must be reaped"
        );
        // The join handle was consumed (thread reaped).
        assert!(lock_unpoisoned(&tracker.handle).is_none());
    }

    /// DEF-24: a still-busy capture thread is detached at the deadline
    /// (returns `false`) rather than blocking the caller indefinitely — the
    /// bounded-wait behavior app exit relies on.
    #[test]
    fn stop_with_timeout_detaches_busy_thread() {
        let tracker = NativePuttingTracker::new();
        // Thread stays busy 400 ms; the 60 ms budget expires first.
        let h = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(400));
        });
        *lock_unpoisoned(&tracker.handle) = Some(h);

        let start = Instant::now();
        let finished = tracker.stop_with_timeout(Duration::from_millis(60));
        let elapsed = start.elapsed();
        assert!(
            !finished,
            "a busy thread past the deadline must be detached"
        );
        assert!(
            elapsed < Duration::from_millis(350),
            "stop_with_timeout must not wait for the busy thread (took {elapsed:?})"
        );
        // The handle was taken (detached); the thread exits on its own at 400 ms.
        assert!(lock_unpoisoned(&tracker.handle).is_none());
    }

    /// DEF-24: a detached (timed-out) busy capture thread must NOT be able to
    /// clobber the post-stop idle snapshot back to `running=true`. The thread
    /// holds the OLD session generation; after the stop deadline expires it
    /// wakes up mid-"camera I/O" and attempts the exact frame publish
    /// `capture_loop` performs — through the same gated
    /// `publish_frame_snapshot` helper under the same snapshot lock.
    #[test]
    fn detached_busy_thread_cannot_clobber_post_stop_idle_state() {
        let tracker = NativePuttingTracker::new();

        // Simulate start(): mint a session generation and mark running.
        let my_gen = tracker.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        tracker.running.store(true, Ordering::SeqCst);
        let gate = SessionGate {
            gen: tracker.session_gen.clone(),
            running: tracker.running.clone(),
            my_gen,
            restarts: Arc::default(),
        };
        let snapshot = tracker.snapshot.clone();
        let published = Arc::new(AtomicBool::new(false));
        let published_flag = published.clone();

        // A "busy" detached capture thread: blocked ~150 ms (camera I/O past
        // the stop deadline), then attempts the gated frame publish.
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let update = FrameUpdate {
                preview: Some((vec![0; 4], 1, 1)),
                tracking_size: (1.0, 1.0),
                state: TrackerState::Tracking,
                fps: 0.0,
                tracked_fps: 0.0,
                detected: None,
                ignored: None,
                trail: Vec::new(),
                last_putt: None,
            };
            if publish_frame_snapshot(&snapshot, &gate, update) {
                published_flag.store(true, Ordering::SeqCst);
            }
        });
        *lock_unpoisoned(&tracker.handle) = Some(h);

        // Stop with a budget shorter than the thread's busy time -> detach.
        let finished = tracker.stop_with_timeout(Duration::from_millis(30));
        assert!(!finished, "busy thread past the deadline must be detached");

        // Let the detached thread wake up and attempt its stale publish.
        std::thread::sleep(Duration::from_millis(300));

        assert!(
            !published.load(Ordering::SeqCst),
            "the session gate must REJECT the detached thread's stale publish"
        );
        let snap = tracker.snapshot();
        assert!(
            !snap.running,
            "detached thread must not clobber post-stop running=false"
        );
        assert_eq!(snap.state, TrackerState::Idle);
    }

    /// DEF-24 positive control: while the session is current the SAME gated
    /// publish succeeds; once `stop_with_timeout` bumps the generation the
    /// identical publish is rejected.
    #[test]
    fn session_gate_accepts_publish_until_stop_bumps_generation() {
        let tracker = NativePuttingTracker::new();
        let my_gen = tracker.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        tracker.running.store(true, Ordering::SeqCst);
        let gate = SessionGate {
            gen: tracker.session_gen.clone(),
            running: tracker.running.clone(),
            my_gen,
            restarts: Arc::default(),
        };

        let published = publish_frame_snapshot(
            &tracker.snapshot,
            &gate,
            FrameUpdate {
                preview: Some((vec![1; 4], 1, 1)),
                tracking_size: (1.0, 1.0),
                state: TrackerState::Tracking,
                fps: 12.5,
                tracked_fps: 12.5,
                detected: None,
                ignored: None,
                trail: Vec::new(),
                last_putt: None,
            },
        );
        assert!(published, "current session must publish frames");
        let snap = tracker.snapshot();
        assert!(snap.running);
        assert_eq!(snap.frame_seq, 1);
        assert_eq!(snap.fps, 12.5);
        assert_eq!(snap.state, TrackerState::Tracking);

        // Stop bumps the generation; the identical publish is now rejected.
        tracker.stop_with_timeout(Duration::from_millis(10));
        let published = publish_frame_snapshot(
            &tracker.snapshot,
            &gate,
            FrameUpdate {
                preview: Some((vec![5; 4], 1, 1)),
                tracking_size: (1.0, 1.0),
                state: TrackerState::Tracking,
                fps: 12.5,
                tracked_fps: 12.5,
                detected: None,
                ignored: None,
                trail: Vec::new(),
                last_putt: None,
            },
        );
        assert!(!published, "stopped session must not publish");
        let snap = tracker.snapshot();
        assert!(!snap.running);
        assert_eq!(snap.state, TrackerState::Idle);
        assert_eq!(snap.frame_seq, 1, "rejected publish must not change state");
    }

    fn putt_shot(speed: f32, hla: f32) -> PuttShot {
        PuttShot {
            speed_mph: speed,
            hla_deg: hla,
            raw_speed_mph: speed,
            speed_multiplier: 1.0,
            ball_radius_px: 10.0,
            camera_fps: 60,
            speed_measured: true,
        }
    }

    #[test]
    fn pending_replay_collects_post_roll_until_the_frame_size_changes() {
        let now = Instant::now();
        let frame = |width: u32, at_ms: u64| BufferedFrame {
            image: Buffer::new(Resolution::new(width, 2), &[], FrameFormat::RAWRGB),
            captured_at: now + Duration::from_millis(at_ms),
            ball: None,
        };
        let putt = PuttResult {
            ball_speed: 5.0,
            hla_deg: -1.5,
            raw_speed_mph: 5.0,
            speed_multiplier: 1.0,
            ball_radius_px: 10.0,
            camera_fps: 60,
            speed_measured: true,
            pixels_per_meter: 100.0,
            samples: 2,
            trail: vec![(1.0, 1.0), (2.0, 1.0)],
            detection_line: None,
        };
        let cfg = NativePuttingConfig::default();
        let mut pending = PendingReplay::new(vec![frame(2, 0)], putt, &cfg, 1.5, now);
        assert_eq!(pending.meta.hla_deg, -1.5);
        // The putt was measured in smaller frames than the clip has.
        assert_eq!(pending.meta.trail, [(1.5, 1.5), (3.0, 1.5)]);
        pending.push(frame(2, 33));
        assert_eq!(pending.frames.len(), 2);
        assert_eq!(pending.until, now + REPLAY_POST_ROLL);
        pending.push(frame(4, 66));
        assert_eq!(pending.frames.len(), 2);
        assert_eq!(pending.until, now + Duration::from_millis(66));
    }

    #[test]
    fn large_frames_are_tracked_small_and_previewed_large() {
        use crate::putting_tracker::capture::tests::jpeg;
        // An orange ball-sized picture fills the frame; only sizes matter here.
        let data = jpeg(1920, 1080, [250, 120, 20]);
        let job = |preview, show_mask| {
            let cfg = NativePuttingConfig {
                show_mask,
                ..NativePuttingConfig::default()
            };
            Job {
                image: Buffer::new(Resolution::new(1920, 1080), &data, FrameFormat::MJPEG),
                cfg: Arc::new(cfg),
                preview,
                reply: mpsc::sync_channel(1).0,
            }
        };
        let (mut rgb, mut small) = (Vec::new(), Vec::new());
        let mut scratch = VisionScratch::default();
        let mut run = |job: Job| analyze(&job, &mut rgb, &mut small, &mut scratch).unwrap();
        let result = run(job(true, false));
        assert_eq!((result.width, result.height), (853, 480));
        let (rgba, w, h) = result.preview.unwrap();
        assert_eq!((w, h, rgba.len()), (1440, 810, 1440 * 810 * 4));
        let (_, w, h) = run(job(true, true)).preview.unwrap();
        assert_eq!((w, h), (853, 480));
        assert!(run(job(false, false)).preview.is_none());
    }

    /// L3: a capture thread that finishes its frame after the tracker was
    /// stopped must not send a putt to the simulator.
    #[test]
    fn stopped_session_does_not_emit_a_stale_putt() {
        let tracker = NativePuttingTracker::new();
        let my_gen = tracker.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        tracker.running.store(true, Ordering::SeqCst);
        let gate = SessionGate {
            gen: tracker.session_gen.clone(),
            running: tracker.running.clone(),
            my_gen,
            restarts: Arc::default(),
        };
        let putts = Arc::new(Mutex::new(Vec::new()));
        let sink = putts.clone();
        let on_shot: ShotCallback =
            Arc::new(move |putt| lock_unpoisoned(&sink).push(putt.speed_mph));

        emit_shot(&gate, &on_shot, putt_shot(5.0, 1.0));
        tracker.stop_with_timeout(Duration::from_millis(10));
        emit_shot(&gate, &on_shot, putt_shot(6.0, 2.0));

        // Even if a new session is running, the old thread stays muted.
        tracker.running.store(true, Ordering::SeqCst);
        emit_shot(&gate, &on_shot, putt_shot(7.0, 3.0));
        assert_eq!(*lock_unpoisoned(&putts), vec![5.0]);
    }

    fn solid_frame(value: u8) -> Buffer {
        Buffer::new(
            Resolution::new(640, 500),
            &vec![value; 640 * 500 * 3],
            FrameFormat::RAWRGB,
        )
    }

    #[test]
    fn recent_tracking_frames_decodes_shrinks_caps_and_clears() {
        let tracker = NativePuttingTracker::new();
        tracker.set_running_for_test(true);
        assert_eq!(tracker.recent_tracking_frames(30), (Vec::new(), 0, 0));

        // More frames than the cap: of pushes 1..=35 the 30 newest survive
        // (6..=35) and the oldest are dropped.
        for value in 1..=35u8 {
            tracker.push_recent_frame_for_test(solid_frame(value));
        }
        let (frames, w, h) = tracker.recent_tracking_frames(30);
        assert_eq!(frames.len(), RECENT_FRAME_CAP);
        assert_eq!((w, h), (614, 480));
        assert!(frames.iter().all(|f| f.len() == w * h * 4));
        // The cap kept the 30 newest: push #6 first, push #35 last.
        assert_eq!(frames[0][0], 6);
        assert_eq!(frames[RECENT_FRAME_CAP - 1][0], 35);

        tracker.stop_nonblocking();
        assert_eq!(tracker.recent_tracking_frames(30), (Vec::new(), 0, 0));
    }

    #[test]
    fn push_recent_frame_respects_the_session_gate() {
        let tracker = NativePuttingTracker::new();
        tracker.set_running_for_test(true);
        let gate = tracker.active_gate_for_test();
        push_recent_frame(&tracker.recent_frames, solid_frame(9), &gate);
        assert_eq!(tracker.recent_tracking_frames(30).0.len(), 1);

        // A stop request makes the gate stale: later frames are not kept, and
        // the frame already in the buffer is the only one there.
        tracker.session_gen.fetch_add(1, Ordering::SeqCst);
        push_recent_frame(&tracker.recent_frames, solid_frame(42), &gate);
        let (frames, _, _) = tracker.recent_tracking_frames(30);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0][0], 9);
    }

    #[test]
    fn recent_frames_clear_on_camera_restart_and_camera_config_change() {
        let tracker = NativePuttingTracker::new();
        tracker.set_running_for_test(true);
        tracker.push_recent_frame_for_test(solid_frame(9));
        assert_eq!(tracker.recent_tracking_frames(30).0.len(), 1);

        // Reopening the stream drops the old camera's frames.
        tracker.restart_camera();
        assert_eq!(tracker.recent_tracking_frames(30).0.len(), 0);

        // A config change that leaves the camera alone keeps the frames...
        tracker.push_recent_frame_for_test(solid_frame(9));
        tracker.update_config(NativePuttingConfig::default());
        assert_eq!(tracker.recent_tracking_frames(30).0.len(), 1);
        // ...while a camera/mode change drops them.
        let changed = NativePuttingConfig {
            camera_index: 3,
            ..NativePuttingConfig::default()
        };
        tracker.update_config(changed);
        assert_eq!(tracker.recent_tracking_frames(30).0.len(), 0);
    }
}
