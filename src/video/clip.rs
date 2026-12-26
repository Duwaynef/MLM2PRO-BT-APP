//! A local clip's properties and all its frames, so that scrubbing can show any
//! of them at once instead of waiting for a decoder to seek.

use super::ffmpeg::{
    file_args, find_ffmpeg_for_host, hwaccel_failed, hwaccel_name, lower_current_thread,
    mark_hwaccel_failed, spawn_replay_child,
};
use super::pump::YuvColor;
use super::Frame;
use crate::settings::PreloadMode;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Memory one clip's frames may take. Longer or larger clips are kept in a
/// lower resolution, and only a decoder shows them sharp.
const MAX_CLIP_BYTES: f64 = 512.0 * 1024.0 * 1024.0;
/// Frame rates beyond this are slowed-down recordings, if anything.
const MAX_FPS: f64 = 240.0;

/// Properties of a clip's video stream.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipInfo {
    /// Size as displayed.
    pub width: u32,
    pub height: u32,
    /// Rate it is decoded at.
    pub fps: u32,
    pub duration: f64,
}

/// Read the properties from what `ffmpeg -i` prints. `ffprobe` would be easier
/// to read, but users often have only `ffmpeg`.
fn parse_clip_info(text: &str) -> Option<ClipInfo> {
    let duration = text.split("Duration: ").nth(1)?.split(',').next()?;
    let duration = duration.split(':').try_fold(0.0, |secs, part| {
        Some(secs * 60.0 + part.parse::<f64>().ok()?)
    })?;
    let stream = text.lines().find(|line| line.contains("Video: "))?;
    let (mut width, mut height) = stream
        .split([' ', ','])
        .filter_map(|word| word.split_once('x'))
        .filter_map(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
        .find(|(w, h)| *w > 0 && *h > 0)?;
    let fps = stream.split(" fps").next()?.rsplit(' ').next()?;
    let fps = fps.parse::<f64>().ok().filter(|fps| *fps > 0.0)?;
    let rotation = text.split("rotation of ").nth(1).and_then(|rest| {
        let degrees = rest.split(' ').next()?;
        degrees.parse::<f64>().ok()
    });
    if rotation.is_some_and(|degrees| (degrees.abs() - 90.0).abs() < 1.0) {
        (width, height) = (height, width);
    }
    (duration > 0.0).then(|| ClipInfo {
        width,
        height,
        fps: fps.min(MAX_FPS).round().max(1.0) as u32,
        duration,
    })
}

/// Size to keep the frames in: the clip's own if they fit.
fn cache_size(info: &ClipInfo) -> (u32, u32) {
    let frames = (info.duration * info.fps as f64).ceil() + 1.0;
    let bytes = info.width as f64 * info.height as f64 * 3.0 * frames;
    if bytes <= MAX_CLIP_BYTES {
        return (info.width, info.height);
    }
    let scale = (MAX_CLIP_BYTES / bytes).sqrt();
    let scaled = |side: u32| ((side as f64 * scale) as u32).max(2);
    (scaled(info.width), scaled(info.height))
}

/// A clip whose full-size frames would fit in this is "short": short clips
/// are held at their full size in every preload mode that holds anything
/// (the Impact Vision camera's 480x640 clip, a few tens of MB).
const SMALL_CLIP_BYTES: f64 = 256.0 * 1024.0 * 1024.0;

/// What the clip's own `rgb24` decode would use for colour, as read from
/// the probe: the range (`pc`/`yuvj420p` full, else studio), the matrix
/// (`bt709`/`bt601`, else the resolution's default) and the clip's native
/// YUV packing, which the compact store asks ffmpeg for by name so the
/// stored values are the ones the conversion was read from.
#[derive(Clone, Copy)]
struct ColorMeta {
    full: bool,
    bt709: bool,
    native_j: bool,
}

fn parse_color_meta(text: &str, info: &ClipInfo) -> ColorMeta {
    let line = text.lines().find(|l| l.contains("Video: ")).unwrap_or("");
    let native_j = line.contains("yuvj420p");
    // The range and the matrix sit in the pixel format's parentheses, as
    // in "yuv420p(tv, bt709, progressive)"; an untagged stream keeps the
    // defaults: studio range, and BT.601 below HD, BT.709 at or above it.
    let full = native_j || line.contains("(pc") || line.contains(", pc");
    let bt709 = if line.contains("bt709") {
        true
    } else if line.contains("bt601") {
        false
    } else {
        info.height >= 720
    };
    ColorMeta {
        full,
        bt709,
        native_j,
    }
}

/// How one clip's frames are held under a preload mode: `None` holds
/// nothing, the rest give the size, the pixel format and the colour of
/// every stored frame. `compress` is the "Lossless compression" choice: the
/// same resolution and packing, held compressed in memory and decompressed
/// for the frame shown — the mode's size in memory is what the choice caps,
/// compression only changes how the bytes sit.
struct StorePlan {
    width: u32,
    height: u32,
    pix: &'static str,
    yuv: Option<YuvColor>,
    compress: bool,
}

fn store_plan(
    info: &ClipInfo,
    mode: PreloadMode,
    color: &ColorMeta,
    lossless: bool,
) -> Option<StorePlan> {
    if info.width == 0 || info.height == 0 {
        return None;
    }
    let frames = (info.duration * info.fps as f64).ceil() + 1.0;
    let full_bytes = info.width as f64 * info.height as f64 * 3.0 * frames;
    let short = full_bytes <= SMALL_CLIP_BYTES;
    let even = |side: u32| ((side / 2) * 2).max(2);
    match mode {
        PreloadMode::NoPreload => None,
        PreloadMode::FullFrame => Some(StorePlan {
            width: info.width,
            height: info.height,
            pix: "rgb24",
            yuv: None,
            compress: lossless,
        }),
        PreloadMode::Preload512 => {
            let (width, height) = cache_size(info);
            Some(StorePlan {
                width,
                height,
                pix: "rgb24",
                yuv: None,
                compress: lossless,
            })
        }
        PreloadMode::QuarterFull => {
            if short {
                return Some(StorePlan {
                    width: info.width,
                    height: info.height,
                    pix: "rgb24",
                    yuv: None,
                    compress: lossless,
                });
            }
            Some(StorePlan {
                width: (info.width / 4).max(4),
                height: (info.height / 4).max(4),
                pix: "rgb24",
                yuv: None,
                compress: lossless,
            })
        }
        PreloadMode::SmallCompact => {
            // The size today's preload uses, held in the clip's own YUV
            // packing; YUV 4:2:0 needs even sides.
            let (width, height) = if short {
                (even(info.width), even(info.height))
            } else {
                let (width, height) = cache_size(info);
                (even(width), even(height))
            };
            Some(StorePlan {
                width,
                height,
                pix: if color.native_j {
                    "yuvj420p"
                } else {
                    "yuv420p"
                },
                yuv: Some(YuvColor {
                    full: color.full,
                    bt709: color.bt709,
                }),
                compress: lossless,
            })
        }
    }
}

/// What every clip store holds right now, in bytes: the registry's one entry
/// per file and mode, each its stored frames as they sit in memory.
pub(crate) fn stores_total_bytes() -> usize {
    let registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    registry.values().map(|shared| shared.stored_bytes()).sum()
}

/// The sizes the clips of each angle slot measured in this run of the app.
/// A window that opens for a shot takes its shape before the first frame is
/// decoded, from what the slot's earlier clips measured; the real sizes are
/// remembered here when they are read, so they differ from the defaults the
/// first clip of a slot is shown with.
static SLOT_DIMS: Mutex<[Option<(u32, u32)>; 2]> = Mutex::new([None, None]);

/// Remember what a clip of this angle slot (1 or 2) measured.
pub fn remember_dims(slot: u8, width: u32, height: u32) {
    // A window-drawing test freezes the sizes for its whole run; a
    // recording landing inside it would compare two different shapes.
    #[cfg(test)]
    if DIMS_FROZEN.load(Ordering::SeqCst) {
        return;
    }
    if slot == 0 || slot > 2 || width == 0 || height == 0 {
        return;
    }
    let mut dims = SLOT_DIMS.lock().unwrap_or_else(|e| e.into_inner());
    dims[slot as usize - 1] = Some((width, height));
}

/// What a clip of this angle slot (1 or 2) measured this run, if any.
pub fn known_dims(slot: u8) -> Option<(u32, u32)> {
    if slot == 0 || slot > 2 {
        return None;
    }
    SLOT_DIMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(slot as usize - 1)
        .copied()
        .flatten()
}

/// The sizes the two cameras are built to record: the Shot Vision camera
/// (slot 1, the swing) 1536x1440, the Impact Vision camera (slot 2) 480x640.
pub const DEFAULT_SLOT_DIMS: [(u32, u32); 2] = [(1536, 1440), (480, 640)];

/// The size to lay a slot's (1 or 2) video out with before its clip is read:
/// what the slot's earlier clips measured this run, else the built-in
/// [`DEFAULT_SLOT_DIMS`]. Always a usable size, so every video layout has its
/// final rectangles and orientation from the first frame it is drawn — a clip
/// that arrives later lands in the space already reserved for it.
pub fn preset_dims(slot: u8) -> (u32, u32) {
    let idx = (slot.saturating_sub(1) as usize).min(1);
    known_dims(slot).unwrap_or(DEFAULT_SLOT_DIMS[idx])
}

/// Test hook: whether the players' automatic remembering is paused, so a
/// test of the cache itself is not written under by a playback running at
/// the same time.
#[cfg(test)]
static DIMS_RECORDER_PAUSED: AtomicBool = AtomicBool::new(false);

/// Test hook: whether [`pause_dims_recording_for_tests`] is in effect.
#[cfg(test)]
pub fn dims_recording_paused_for_tests() -> bool {
    DIMS_RECORDER_PAUSED.load(Ordering::SeqCst)
}

/// Test hook: pause the players' automatic remembering of clip sizes for as
/// long as the returned guard lives, and read or write the cache directly.
#[cfg(test)]
pub fn pause_dims_recording_for_tests() -> DimsRecordingGuard {
    DIMS_RECORDER_PAUSED.store(true, Ordering::SeqCst);
    DimsRecordingGuard
}

/// See [`pause_dims_recording_for_tests`].
#[cfg(test)]
pub struct DimsRecordingGuard;

#[cfg(test)]
impl Drop for DimsRecordingGuard {
    fn drop(&mut self) {
        DIMS_RECORDER_PAUSED.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
static DIMS_FROZEN: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
static DIMS_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Test hook: the lock every test that writes the remembered clip sizes
/// holds. A window-drawing test pins the sizes for its whole run; the
/// writing tests wait instead of landing a write inside those draws —
/// which is how the resize test once compared two different shapes.
#[cfg(test)]
pub fn dims_test_lock_for_tests() -> std::sync::MutexGuard<'static, ()> {
    DIMS_TEST.lock().unwrap_or_else(|e| e.into_inner())
}

/// Test hook: pin both slots' remembered sizes and make every
/// [`remember_dims`] a no-op until the guard drops, so a test that compares
/// two drawn windows cannot be separated from them by another test's
/// recording. The guard restores the previous sizes.
#[cfg(test)]
pub fn freeze_dims_for_tests(dims: [(u32, u32); 2]) -> DimsFreezeGuard {
    let prev = {
        let slots = SLOT_DIMS.lock().unwrap_or_else(|e| e.into_inner());
        [slots[0], slots[1]]
    };
    DIMS_FROZEN.store(true, Ordering::SeqCst);
    let mut slots = SLOT_DIMS.lock().unwrap_or_else(|e| e.into_inner());
    slots[0] = Some(dims[0]);
    slots[1] = Some(dims[1]);
    DimsFreezeGuard { prev }
}

/// See [`freeze_dims_for_tests`].
#[cfg(test)]
pub struct DimsFreezeGuard {
    prev: [Option<(u32, u32)>; 2],
}

#[cfg(test)]
impl Drop for DimsFreezeGuard {
    fn drop(&mut self) {
        DIMS_FROZEN.store(false, Ordering::SeqCst);
        let mut slots = SLOT_DIMS.lock().unwrap_or_else(|e| e.into_inner());
        slots[0] = self.prev[0];
        slots[1] = self.prev[1];
    }
}

/// Test hook: put both slots into a first run's state — nothing remembered,
/// and nothing can be remembered until the guard drops — so a test can pin
/// the layout of an app that has just started. The guard restores the
/// previous sizes and recording.
#[cfg(test)]
pub fn first_run_dims_for_tests() -> DimsFirstRunGuard {
    let prev = {
        let slots = SLOT_DIMS.lock().unwrap_or_else(|e| e.into_inner());
        [slots[0], slots[1]]
    };
    DIMS_FROZEN.store(true, Ordering::SeqCst);
    let mut slots = SLOT_DIMS.lock().unwrap_or_else(|e| e.into_inner());
    slots[0] = None;
    slots[1] = None;
    DimsFirstRunGuard { prev }
}

/// See [`first_run_dims_for_tests`].
#[cfg(test)]
pub struct DimsFirstRunGuard {
    prev: [Option<(u32, u32)>; 2],
}

#[cfg(test)]
impl Drop for DimsFirstRunGuard {
    fn drop(&mut self) {
        DIMS_FROZEN.store(false, Ordering::SeqCst);
        let mut slots = SLOT_DIMS.lock().unwrap_or_else(|e| e.into_inner());
        slots[0] = self.prev[0];
        slots[1] = self.prev[1];
    }
}

#[derive(Default)]
struct State {
    info: Option<ClipInfo>,
    /// Width the frames are kept in.
    width: u32,
    frames: Vec<Arc<Frame>>,
    /// The properties are known, or never will be.
    probed: bool,
    done: bool,
}

/// The clips being read now, by file, preload mode and the lossless choice.
/// Every window that shows a shot clip shares the one reading of it: one
/// `ffmpeg` per file feeds every player's cache, so the popup, the Last Shot
/// window and the replay window on the same shot cost one decode between
/// them, not one each. A mode or lossless change asks for another reading:
/// the old one is dropped with its handles and the new size takes its place.
type RegistryKey = (PathBuf, PreloadMode, bool);

static REGISTRY: std::sync::LazyLock<Mutex<HashMap<RegistryKey, Arc<Shared>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// One holder's wake callback, with the id to give it up by.
type Waker = (usize, Box<dyn Fn() + Send>);

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    probed: Condvar,
    /// Woken when the display pumps take or release the file, or the clip is
    /// stopped.
    decoded: Condvar,
    stop: AtomicBool,
    /// The `ffmpeg` this clip's reading is running now, while it is running:
    /// dropping the clip kills it, so a hung decoder cannot outlive its
    /// readers. A reading held by the pumps lets it go (killed and reaped)
    /// and takes it back when they are done, so the file costs no process
    /// while nothing shows it.
    child: Mutex<Option<std::process::Child>>,
    /// How many [`ClipFrames`] handles hold this reading open. The last one
    /// to let go stops it.
    holders: AtomicUsize,
    /// How many of those handles have a display pump showing the file: the
    /// reading is held while this is above zero, so the file is not decoded
    /// twice at once.
    pumpers: AtomicUsize,
    /// The wake callbacks of every holder, called when there is something
    /// new to show.
    wakers: Mutex<Vec<Waker>>,
    next_waker: AtomicUsize,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The bytes every stored frame occupies right now, compressed or not.
    fn stored_bytes(&self) -> usize {
        self.lock().frames.iter().map(|f| f.rgb.len()).sum()
    }

    fn child(&self) -> MutexGuard<'_, Option<std::process::Child>> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Register a holder's wake callback; the handle id comes back, to give
    /// the callback up with when the handle is dropped.
    fn add_waker(&self, wake: impl Fn() + Send + 'static) -> usize {
        let id = self.next_waker.fetch_add(1, Ordering::SeqCst);
        self.wakers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, Box::new(wake)));
        id
    }

    fn remove_waker(&self, id: usize) {
        self.wakers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(waker, _)| *waker != id);
    }

    /// Call every holder's wake callback. Held under no other lock: a
    /// callback only asks its window to repaint.
    fn notify_wakers(&self) {
        let wakers = self.wakers.lock().unwrap_or_else(|e| e.into_inner());
        for (_, wake) in wakers.iter() {
            wake();
        }
    }
}

/// A clip that is being read, or was read, into memory in the background.
/// Handles for the same file share the one reading; the last handle to be
/// dropped stops it.
pub struct ClipFrames {
    shared: Arc<Shared>,
    /// The registry entry this handle holds: file, preload mode and the
    /// lossless choice, so a change of either opens a reading of its own and
    /// the last handle of the old reading gives its entry up. `None` for the
    /// test hook's own reading.
    registry_key: Option<RegistryKey>,
    /// This handle's wake callback in the shared reading, while it has one.
    waker: Option<usize>,
    /// Whether this handle has a display pump showing the file, which holds
    /// the reading. Tracked per handle so every handle can set the state
    /// without undoing another's.
    pumping: AtomicBool,
}

impl Drop for ClipFrames {
    fn drop(&mut self) {
        if let Some(id) = self.waker.take() {
            self.shared.remove_waker(id);
        }
        if self.pumping.swap(false, Ordering::SeqCst) {
            self.shared.pumpers.fetch_sub(1, Ordering::SeqCst);
            // Under the state lock: the reader checks its predicate under it,
            // so a release made outside it cannot be missed.
            let _state = self.shared.lock();
            self.shared.decoded.notify_all();
        }
        let last = match self.registry_key.take() {
            Some(key) => {
                let released = {
                    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
                    let holders = self.shared.holders.fetch_sub(1, Ordering::SeqCst);
                    if holders == 1 {
                        registry.remove(&key);
                        true
                    } else {
                        false
                    }
                };
                // The registry lock is released before this log: logging the
                // released store measures every store, and measuring takes
                // the registry lock again. Logging from under the lock froze
                // the window for good — the thread waited on a mutex it
                // already held — which is how closing a replay window with
                // Debug logging on froze the whole app.
                if released {
                    // The store is released: the last window let go, a new
                    // shot replaced it, or the mode changed under it. The
                    // figure after this is what the choice gave back.
                    super::memtrace::log_store(
                        "store released",
                        self.shared.stored_bytes(),
                        &format!(
                            "{}, mode \"{}\", lossless {}",
                            key.0
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default(),
                            key.1.label(),
                            if key.2 { "on" } else { "off" }
                        ),
                    );
                }
                released
            }
            // The test hook's reading has this handle alone.
            None => true,
        };
        if !last {
            // Another window still shows the file: its reading goes on.
            return;
        }
        self.shared.stop.store(true, Ordering::SeqCst);
        // A reader hung on a silent pipe or a hold must not outlive the last
        // clip holder: killing the child unblocks its pipe, and the notify
        // wakes it from the hold so it ends and reaps the child.
        let killed = if let Some(c) = self.shared.child().as_mut() {
            super::memtrace::track_reaping(c.id());
            let _ = c.kill();
            true
        } else {
            false
        };
        if killed {
            crate::crash::log_info("Video: stopped a clip reader that was still reading");
        }
        // Under the state lock: the reader checks its predicate (the pumpers
        // and the stop flag) under it, so a stop made outside it cannot be
        // missed between the reader's last check and its wait.
        let _state = self.shared.lock();
        self.shared.decoded.notify_all();
    }
}

impl ClipFrames {
    /// `wake` is called whenever there is something new to show. Handles for
    /// the same file, mode and lossless choice share the one reading: the
    /// file is decoded once, for every window that shows it, and the reading
    /// ends with the last handle. Changing the preload mode or the lossless
    /// choice opens a reading of its own.
    pub fn open(
        path: &Path,
        mode: PreloadMode,
        lossless: bool,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        Self::open_inner(path, mode, lossless, wake, None)
    }

    /// Test hook: read the clip with this `ffmpeg` instead of the host's.
    /// The reading is this hook's alone — never the registry's, so tests with
    /// the same stand-in path stay apart.
    #[cfg(all(test, unix))]
    pub(crate) fn open_with_ffmpeg(
        path: &Path,
        mode: PreloadMode,
        lossless: bool,
        wake: impl Fn() + Send + 'static,
        exe: &Path,
    ) -> Self {
        Self::open_with(path, mode, lossless, wake, Some(exe))
    }

    /// Test hook: a registered reading — shared with every other handle of
    /// the same file — that reads with this `ffmpeg` instead of the host's.
    #[cfg(all(test, unix))]
    pub(crate) fn open_shared_with_ffmpeg(
        path: &Path,
        mode: PreloadMode,
        lossless: bool,
        wake: impl Fn() + Send + 'static,
        exe: &Path,
    ) -> Self {
        Self::open_inner(path, mode, lossless, wake, Some(exe))
    }

    fn open_inner(
        path: &Path,
        mode: PreloadMode,
        lossless: bool,
        wake: impl Fn() + Send + 'static,
        exe: Option<&Path>,
    ) -> Self {
        let key = (path.to_path_buf(), mode, lossless);
        let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let shared = match registry.get(&key) {
            Some(shared) => shared.clone(),
            None => {
                let shared = Arc::new(Shared::default());
                let (thread_shared, thread_path) = (shared.clone(), key.0.clone());
                let exe = exe.map(|p| p.to_path_buf());
                let spawned = std::thread::Builder::new()
                    .name("clip-frames".into())
                    .spawn(move || {
                        load(&thread_path, &thread_shared, exe.as_deref(), mode, lossless);
                        let mut state = thread_shared.lock();
                        (state.probed, state.done) = (true, true);
                        drop(state);
                        thread_shared.probed.notify_all();
                        thread_shared.notify_wakers();
                    });
                if spawned.is_err() {
                    let mut state = shared.lock();
                    (state.probed, state.done) = (true, true);
                }
                registry.insert(key.clone(), shared.clone());
                shared
            }
        };
        shared.holders.fetch_add(1, Ordering::SeqCst);
        drop(registry);
        let waker = shared.add_waker(wake);
        Self {
            shared,
            registry_key: Some(key),
            waker: Some(waker),
            pumping: AtomicBool::new(false),
        }
    }

    /// The unregistered reading the test hook's stubs get: this handle
    /// alone, so tests on the same stand-in path stay apart.
    #[cfg(all(test, unix))]
    fn open_with(
        path: &Path,
        mode: PreloadMode,
        lossless: bool,
        wake: impl Fn() + Send + 'static,
        exe: Option<&Path>,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        let waker = shared.add_waker(wake);
        let (thread_shared, thread_path) = (shared.clone(), path.to_path_buf());
        let exe = exe.map(|p| p.to_path_buf());
        let spawned = std::thread::Builder::new()
            .name("clip-frames".into())
            .spawn(move || {
                load(&thread_path, &thread_shared, exe.as_deref(), mode, lossless);
                let mut state = thread_shared.lock();
                (state.probed, state.done) = (true, true);
                drop(state);
                thread_shared.probed.notify_all();
                thread_shared.notify_wakers();
            });
        if spawned.is_err() {
            let mut state = shared.lock();
            (state.probed, state.done) = (true, true);
        }
        Self {
            shared,
            registry_key: None,
            waker: Some(waker),
            pumping: AtomicBool::new(false),
        }
    }

    /// Properties of the clip, once known.
    pub fn info(&self) -> Option<ClipInfo> {
        self.shared.lock().info
    }

    /// Whether [`Self::info`] is final, also if the clip cannot be read.
    pub fn is_probed(&self) -> bool {
        self.shared.lock().probed
    }

    /// [`Self::info`], waiting for it for a moment.
    pub fn wait_info(&self) -> Option<ClipInfo> {
        let waited = self.shared.probed.wait_timeout_while(
            self.shared.lock(),
            Duration::from_secs(1),
            |state| !state.probed,
        );
        waited.map_or_else(|e| e.into_inner().0.info, |(state, _)| state.info)
    }

    /// Exact length as soon as every frame was read, before that what the file
    /// says.
    pub fn duration(&self) -> Option<f64> {
        let state = self.shared.lock();
        let info = state.info?;
        Some(if state.done && !state.frames.is_empty() {
            state.frames.len() as f64 / info.fps as f64
        } else {
            info.duration
        })
    }

    /// The frame at `index`, the last one if the clip is shorter. `None` while it
    /// is not read yet, and if the clip cannot be read.
    pub fn frame(&self, index: usize) -> Option<Arc<Frame>> {
        let state = self.shared.lock();
        let last = state.frames.last().filter(|_| state.done);
        state.frames.get(index).or(last).cloned()
    }

    /// Whether [`Self::frame`] gives, now or soon, frames that a decoder could not
    /// improve when they are shown `width` pixels wide.
    pub fn is_sharp(&self, width: u32) -> bool {
        let state = self.shared.lock();
        let enough = state
            .info
            .is_some_and(|info| state.width >= width.min(info.width));
        enough && !(state.done && state.frames.is_empty())
    }

    /// Whether this reading holds frames at all: a preload mode that holds
    /// nothing reads the probe only, and the players then take every picture
    /// from the file's decoder instead of waiting for a cache that never fills.
    pub fn has_store(&self) -> bool {
        self.shared.lock().width > 0
    }

    /// Test hook: whether every frame was read.
    #[cfg(test)]
    pub fn done(&self) -> bool {
        self.shared.lock().done
    }

    /// Test hook: what the store costs — the frames' unpacked bytes and the
    /// bytes they actually take, compressed or not.
    #[cfg(test)]
    pub fn store_stats(&self) -> (usize, usize) {
        let state = self.shared.lock();
        let raw: usize = state.frames.iter().map(|f| f.raw_len()).sum();
        (raw, state.frames.iter().map(|f| f.rgb.len()).sum())
    }

    /// Test hook: how many frames are read so far.
    #[cfg(test)]
    pub fn frames_read(&self) -> usize {
        self.shared.lock().frames.len()
    }

    /// Hold or release the reading of frames; the probe runs either way.
    /// While a display pump shows the clip, its cache is held so the same
    /// file is not decoded twice at once; releasing reads on from where the
    /// frames stopped. Every handle tracks what it asked for, so one window
    /// letting go never releases another window's hold.
    pub fn set_decoding(&self, decoding: bool) {
        let pumping = !decoding;
        if self.pumping.swap(pumping, Ordering::SeqCst) == pumping {
            return;
        }
        if pumping {
            self.shared.pumpers.fetch_add(1, Ordering::SeqCst);
        } else {
            self.shared.pumpers.fetch_sub(1, Ordering::SeqCst);
        }
        // Under the state lock: the reader checks its predicate (the pumpers
        // and the stop flag) under that lock, so a change made outside it can
        // be missed between the reader's last check and its wait.
        let _state = self.shared.lock();
        self.shared.decoded.notify_all();
    }
}

fn load(
    path: &Path,
    shared: &Arc<Shared>,
    exe_override: Option<&Path>,
    mode: PreloadMode,
    lossless: bool,
) {
    let started = Instant::now();
    let clip_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let Some(exe) = exe_override
        .map(Path::to_path_buf)
        .or_else(find_ffmpeg_for_host)
    else {
        return;
    };
    // Replay work yields to audio, the UI and the shot path: this thread
    // (probe wait, read, pixel compression) and its ffmpeg children run at
    // below-normal priority on Linux and Windows; on macOS the thread keeps
    // the normal priority — there is no thread-scoped nice there and
    // lowering the whole app is worse — while the children still get their
    // own. The children get their flags from the helper.
    lower_current_thread();
    let command = || Command::new(&exe);
    if shared.stop.load(Ordering::SeqCst) {
        return;
    }
    // The probe runs as a child of its own, registered so dropping the clip
    // kills a probe that hangs instead of leaking the child and the thread.
    let probe = {
        let mut cmd = command();
        cmd.args(["-hide_banner", "-i"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        spawn_replay_child(&mut cmd)
    };
    let Ok(mut probe) = probe else { return };
    let Some(mut stderr) = probe.stderr.take() else {
        return;
    };
    let probe_pid = probe.id();
    {
        // Registered under the child lock and checked for a stop right after:
        // a clip dropped while the probe was starting killed nothing (the
        // child was not there yet), so the probe ends here instead of
        // blocking its pipe forever.
        let mut slot = shared.child();
        if shared.stop.load(Ordering::SeqCst) {
            let _ = probe.kill();
            let _ = probe.wait();
            return;
        }
        *slot = Some(probe);
    }
    super::memtrace::track_spawn(probe_pid, super::memtrace::Job::Probe, &clip_name);
    let mut text = String::new();
    let _ = stderr.read_to_string(&mut text);
    let Some(mut probe) = shared.child().take() else {
        return;
    };
    super::memtrace::track_reaping(probe.id());
    let _ = probe.wait();
    super::memtrace::track_done(probe.id());
    let Some(info) = parse_clip_info(&text) else {
        return;
    };
    let color = parse_color_meta(&text, &info);
    let Some(plan) = store_plan(&info, mode, &color, lossless) else {
        // No preload: the probe ran and nothing is held; every picture comes
        // from the file's decoder when it is wanted. The properties are
        // stored all the same: the replay timeline, the compare impacts and
        // start_pumps' wait_info all read them, and without them a No-preload
        // run kept the nominal length and burned the full wait timeout per
        // clip. Nothing is held, so `width` stays 0 and has_store stays false.
        crate::crash::log_info(&format!(
            "Video: mode \"{}\": nothing held for {}, {} ms",
            mode.label(),
            clip_name,
            started.elapsed().as_millis()
        ));
        super::memtrace::log_store(
            "load start",
            0,
            &format!("{clip_name}, mode \"{}\", lossless off", mode.label()),
        );
        {
            let mut state = shared.lock();
            state.info = Some(info);
            state.probed = true;
        }
        shared.probed.notify_all();
        shared.notify_wakers();
        return;
    };
    super::memtrace::log_store(
        "load start",
        0,
        &format!(
            "{clip_name}, mode \"{}\", lossless {}, {}x{} planned",
            mode.label(),
            if plan.compress { "on" } else { "off" },
            plan.width,
            plan.height
        ),
    );
    let (width, height) = (plan.width, plan.height);
    let Some(frame_len) = Frame::store_byte_len(width, height, plan.yuv.is_some()) else {
        return;
    };
    {
        let mut state = shared.lock();
        state.info = Some(info);
        state.width = width;
        state.probed = true;
    }
    shared.probed.notify_all();
    shared.notify_wakers();

    // The first attempt asks for hardware decoding unless the platform has
    // no decoder to name, or it already failed in this run of the app; a file
    // whose decoder starts and then fails is read once more without it, from
    // where the frames stopped.
    let mut offset = 0.0;
    let mut hwaccel = hwaccel_name().is_some() && !hwaccel_failed();
    // The attempt running now is the retry without -hwaccel.
    let mut was_retry = false;
    let mut seq = 0u64;
    // What the frames cost unpacked and as they sit in memory, for the log.
    let mut raw_bytes = 0usize;
    let mut stored_bytes = 0usize;
    // Restarts after a decoder went quiet mid-read: twice, then the reading
    // ends with the frames it has.
    let mut stall_restarts = 0u8;
    'attempt: loop {
        // Wait until no display pump shows the file: the same file is not
        // decoded twice at once, and a clip opened while its shot plays costs
        // no process until the playback is done. The predicate is checked
        // under the state lock and every notifier takes that lock before it
        // wakes: a release between the check and the wait used to be missed,
        // and with no further activity the clip never decoded.
        let state = shared
            .decoded
            .wait_while(shared.lock(), |_state| {
                shared.pumpers.load(Ordering::SeqCst) > 0 && !shared.stop.load(Ordering::SeqCst)
            })
            .unwrap_or_else(|e| e.into_inner());
        drop(state);
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        let child = {
            let mut cmd = command();
            cmd.args(file_args(
                &path.to_string_lossy(),
                offset,
                width,
                height,
                info.fps,
                hwaccel,
                plan.pix,
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
            spawn_replay_child(&mut cmd)
        };
        let Ok(mut child) = child else { return };
        // Registered while it reads, so dropping the clip kills a child hung
        // on a pipe; the reading goes on from here when it is released.
        let stdout = child.stdout.take();
        let reader_pid = child.id();
        {
            // A stop that came while it was starting found no child to kill.
            let mut slot = shared.child();
            if shared.stop.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            *slot = Some(child);
        }
        // The read below blocks on the pipe: a decoder that starts silent or
        // goes quiet mid-read is watched from a thread of its own, which
        // kills the child so the read ends.
        let progress: Arc<(Mutex<AttemptProgress>, Condvar)> = Arc::new((
            Mutex::new(AttemptProgress {
                last_frame: Instant::now(),
                got_frame: false,
                over: false,
                stalled: false,
            }),
            Condvar::new(),
        ));
        let (watch_shared, watch_progress) = (shared.clone(), progress.clone());
        let watchdog = std::thread::Builder::new()
            .name("clip-watchdog".into())
            .spawn(move || watch_for_silence(watch_shared, watch_progress, reader_pid));
        super::memtrace::track_spawn(reader_pid, super::memtrace::Job::StoreRead, &clip_name);
        // Set when a pump took the file mid-read: the child was let go, so
        // there is no status to reap and no retry to decide — the reading
        // simply starts again from where the frames stopped.
        let mut released = false;
        if let Some(mut stdout) = stdout {
            while !shared.stop.load(Ordering::SeqCst) {
                if shared.pumpers.load(Ordering::SeqCst) > 0 {
                    // A display pump took the file. Let this child go —
                    // killed and reaped, so the file costs no process while
                    // it is not being read — and remember where the frames
                    // stopped: the reading goes on from there when the pump
                    // is done, and the frames already read stay in the cache.
                    if let Some(mut child) = shared.child().take() {
                        super::memtrace::track_reaping(child.id());
                        let _ = child.kill();
                        let _ = child.wait();
                        super::memtrace::track_done(child.id());
                    }
                    offset = seq as f64 / info.fps as f64;
                    released = true;
                    break;
                }
                let mut rgb = vec![0; frame_len];
                if stdout.read_exact(&mut rgb).is_err() {
                    break;
                }
                seq += 1;
                raw_bytes += frame_len;
                // The lossless choice compresses what the mode chose: the
                // same resolution and packing, held compressed and decompressed
                // for the frame shown.
                let stored = if plan.compress {
                    super::pump::compress_pixels(&rgb, width, height, plan.yuv.is_some())
                } else {
                    rgb
                };
                stored_bytes += stored.len();
                shared.lock().frames.push(Arc::new(Frame {
                    width,
                    height,
                    rgb: stored,
                    yuv: plan.yuv,
                    compressed: plan.compress,
                    seq,
                }));
                {
                    let mut p = progress.0.lock().unwrap_or_else(|e| e.into_inner());
                    p.got_frame = true;
                    p.last_frame = Instant::now();
                }
                progress.1.notify_all();
            }
        }
        // The attempt ended: send the watchdog home and see whether it had to
        // kill the child to end the read.
        let (stalled, silent) = {
            let mut p = progress.0.lock().unwrap_or_else(|e| e.into_inner());
            p.over = true;
            (p.stalled, !p.got_frame)
        };
        progress.1.notify_all();
        if let Ok(handle) = watchdog {
            let _ = handle.join();
        }
        if released {
            continue 'attempt;
        }
        // The child ended by itself: reap it for its status instead of
        // killing it. A stopped clip kills it, as before — the kill may
        // already have come from the drop; killing twice is harmless. A
        // child let go above was killed and reaped there: nothing to take.
        let exit = match shared.child().take() {
            Some(mut child) => {
                if shared.stop.load(Ordering::SeqCst) {
                    super::memtrace::track_reaping(child.id());
                    let _ = child.kill();
                    child.wait().ok();
                    super::memtrace::track_done(child.id());
                    None
                } else {
                    super::pump::reap_child(&mut child)
                }
            }
            None => None,
        };
        let failed = exit.is_some_and(|status| !status.success());
        // The failure is remembered for the rest of the run only once the
        // retry ended well: a broken file stays broken and must not switch
        // hardware decoding off for every other file.
        if was_retry && exit.is_some_and(|status| status.success()) {
            mark_hwaccel_failed();
            crate::video::hardware::note_runtime_failure(crate::video::hardware::Job::Decode);
        }
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        if stalled {
            if silent {
                crate::crash::log_warning("Video: a clip decoder started silent and was ended");
                if hwaccel {
                    hwaccel = false;
                    was_retry = true;
                    offset = seq as f64 / info.fps as f64;
                    continue 'attempt;
                }
                break;
            }
            if stall_restarts < 2 {
                stall_restarts += 1;
                offset = seq as f64 / info.fps as f64;
                crate::crash::log_info(&format!(
                    "Video: a clip decoder went silent; restarted from {offset:.3}s (attempt {stall_restarts} of 2)"
                ));
                continue 'attempt;
            }
            if hwaccel {
                hwaccel = false;
                was_retry = true;
                offset = seq as f64 / info.fps as f64;
                continue 'attempt;
            }
            break;
        }
        if !failed || !hwaccel {
            break;
        }
        hwaccel = false;
        was_retry = true;
        // Continue where the frames stopped: no frame twice, none missing.
        offset = seq as f64 / info.fps as f64;
    }
    let held = shared.stored_bytes();
    let ratio = if stored_bytes > 0 {
        raw_bytes as f64 / stored_bytes as f64
    } else {
        1.0
    };
    crate::crash::log_info(&format!(
        "Video: mode \"{}\"{}: {}x{}, {:.0} MB raw, {:.0} MB held ({:.2}x) for {}, {} ms",
        mode.label(),
        if plan.compress { ", lossless" } else { "" },
        width,
        height,
        raw_bytes as f64 / (1024.0 * 1024.0),
        held as f64 / (1024.0 * 1024.0),
        ratio,
        clip_name,
        started.elapsed().as_millis()
    ));
    super::memtrace::log_store(
        "load finished",
        held,
        &format!(
            "{clip_name}, mode \"{}\", lossless {}, {:.0} MB raw",
            mode.label(),
            if plan.compress { "on" } else { "off" },
            raw_bytes as f64 / (1024.0 * 1024.0)
        ),
    );
}

/// What one decode attempt's watchdog tracks: when its last frame arrived,
/// whether any arrived, whether the attempt is over, and whether the watchdog
/// killed the child to end it.
struct AttemptProgress {
    last_frame: Instant,
    got_frame: bool,
    over: bool,
    stalled: bool,
}

/// Kills the child of an attempt whose decoder goes quiet: nothing new within
/// the start bound before the first frame, or the stall bound between frames.
/// Killing unblocks the reader's pipe read; the reader decides what it means.
fn watch_for_silence(
    shared: Arc<Shared>,
    progress: Arc<(Mutex<AttemptProgress>, Condvar)>,
    pid: u32,
) {
    let mut guard = progress.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if shared.stop.load(Ordering::SeqCst) || guard.over {
            return;
        }
        let bound = if guard.got_frame {
            super::stall_timeout()
        } else {
            super::start_timeout()
        };
        let deadline = guard.last_frame + bound;
        let now = Instant::now();
        if now >= deadline {
            guard.stalled = true;
            drop(guard);
            let mut slot = shared.child();
            // Only the child of this attempt.
            if let Some(child) = slot.as_mut().filter(|c| c.id() == pid) {
                let _ = child.kill();
            }
            return;
        }
        guard = progress
            .1
            .wait_timeout(guard, deadline - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;
    // Every test that reads the clock drives a Unix-only stub pump.
    #[cfg(unix)]
    use std::time::Instant;

    const PUTT: &str = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'angle_1.mp4':
  Duration: 00:00:02.64, start: 0.000000, bitrate: 7181 kb/s
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(progressive), 640x480, 7176 kb/s, 25 fps, 25 tbr, 12800 tbn (default)
At least one output file must be specified";

    #[test]
    fn clip_info_is_read_from_ffmpeg_output() {
        let putt = ClipInfo {
            width: 640,
            height: 480,
            fps: 25,
            duration: 2.64,
        };
        assert_eq!(parse_clip_info(PUTT), Some(putt));

        let text = "  Duration: 01:02:03.50, start: 0.0\n  Stream #0:0: Video: h264 (avc1 / \
            0x31637661), yuv420p, 1920x1080 [SAR 1:1 DAR 16:9], 29.97 fps, 30 tbr\n  \
            displaymatrix: rotation of -90.00 degrees";
        let info = parse_clip_info(&text.replace("\\\n", "\n")).unwrap();
        assert_eq!((info.width, info.height, info.fps), (1080, 1920, 30));
        assert!((info.duration - 3723.5).abs() < 1e-9);

        for bad in [
            "",
            "x.mp4: No such file or directory",
            "Duration: N/A, start",
        ] {
            assert_eq!(parse_clip_info(bad), None, "{bad}");
        }
    }

    #[test]
    fn large_clips_are_kept_smaller() {
        let info = |width, height, duration| ClipInfo {
            width,
            height,
            fps: 60,
            duration,
        };
        assert_eq!(cache_size(&info(640, 480, 2.6)), (640, 480));
        assert_eq!(cache_size(&info(1280, 720, 2.6)), (1280, 720));
        let (w, h) = cache_size(&info(1920, 1080, 8.0));
        assert!(w as f64 * h as f64 * 3.0 * 481.0 <= MAX_CLIP_BYTES);
        assert!((w as f64 / h as f64 - 16.0 / 9.0).abs() < 0.01);
    }

    /// A clip whose frames get brighter one by one, or `None` without `ffmpeg`.
    /// The clip is made inside `dir` (the test's own temp folder), so the
    /// folder's cleanup takes the clip with it — nothing lands loose in
    /// /tmp. Skipped where ffmpeg is missing.
    pub(crate) fn sample_clip(
        dir: &std::path::Path,
        tag: &str,
        size: &str,
        frames: u32,
        fps: u32,
    ) -> Option<PathBuf> {
        let path = dir.join(format!("mlm2pro-clip-{tag}.mp4"));
        std::fs::create_dir_all(dir).ok()?;
        let made = Command::new(find_ffmpeg_for_host()?)
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg(format!(
                "color=black:s={size}:r={fps},format=gray,geq=lum='16+N*6'"
            ))
            .args(["-frames:v", &frames.to_string(), "-pix_fmt", "yuv420p"])
            .arg(&path)
            .status();
        if !made.is_ok_and(|status| status.success()) {
            eprintln!("skipped: ffmpeg cannot make the clip");
            return None;
        }
        Some(path)
    }

    pub(crate) fn wait_done(clip: &ClipFrames) {
        for _ in 0..500 {
            if clip.shared.lock().done {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("clip never finished loading");
    }

    /// Runs the real ffmpeg; skipped where it is missing.
    #[test]
    fn every_frame_of_a_clip_is_available_in_its_own_size() {
        let _guard = crate::testdirs::TempDirGuard::new("clip-cache");
        let Some(path) = sample_clip(_guard.path(), "cache", "320x240", 20, 25) else {
            return;
        };
        let clip = ClipFrames::open(&path, PreloadMode::Preload512, false, || {});
        let info = clip.wait_info().expect("probed");
        assert_eq!((info.width, info.height, info.fps), (320, 240, 25));
        wait_done(&clip);
        assert!(clip.is_sharp(5000));
        assert!((clip.duration().unwrap() - 0.8).abs() < 1e-9);
        let brightness = |i| clip.frame(i).unwrap().rgb[0];
        for i in 1..20 {
            assert!(brightness(i) > brightness(i - 1), "frame {i}");
        }
        assert_eq!(brightness(99), brightness(19), "past the end");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unreadable_clips_report_nothing() {
        let clip = ClipFrames::open(
            Path::new("/definitely/not/a/clip.mp4"),
            PreloadMode::Preload512,
            false,
            || {},
        );
        assert_eq!(clip.wait_info(), None);
        wait_done(&clip);
        assert!(clip.frame(0).is_none() && !clip.is_sharp(1));
        assert_eq!(clip.duration(), None);
    }

    /// The size each slot's clip measured is remembered for the run, so a
    /// window can take its shape before the first frame is decoded. Only
    /// the two slots exist, and an unusable size is not remembered.
    #[test]
    fn clip_sizes_are_remembered_per_slot() {
        // A playback running at the same time must not write under this test,
        // and a window-drawing test's frozen run must not swallow this one's
        // writes — the dims test lock keeps the two apart.
        let _dims = dims_test_lock_for_tests();
        let _pause = pause_dims_recording_for_tests();
        remember_dims(0, 10, 10);
        remember_dims(3, 10, 10);
        assert_eq!(known_dims(0), None);
        assert_eq!(known_dims(3), None);
        remember_dims(1, 4321, 1234);
        remember_dims(2, 0, 7);
        assert_eq!(known_dims(1), Some((4321, 1234)));
        assert_ne!(known_dims(2), Some((0, 7)), "an unusable size is ignored");
    }

    /// The size a layout is built from before any clip is read: the built-in
    /// ones on a first run — the cameras' own — then what the slot's clips
    /// measured. The first-run state forgets and blocks recording until the
    /// guard drops.
    #[test]
    fn preset_dims_is_the_builtin_until_a_clip_measures() {
        let _dims = dims_test_lock_for_tests();
        assert_eq!(
            DEFAULT_SLOT_DIMS,
            [(1536, 1440), (480, 640)],
            "the built-in sizes are the two cameras' own"
        );
        let first_run = first_run_dims_for_tests();
        assert_eq!(preset_dims(1), DEFAULT_SLOT_DIMS[0]);
        assert_eq!(preset_dims(2), DEFAULT_SLOT_DIMS[1]);
        // Nothing can be remembered in a first run's state...
        remember_dims(1, 1920, 1080);
        assert_eq!(preset_dims(1), DEFAULT_SLOT_DIMS[0]);
        drop(first_run);
        // ...and once the run has measured a slot, layouts take what it
        // measured (the freeze pins the sizes and blocks other writes, as
        // every dims test holds the lock above).
        let frozen = freeze_dims_for_tests([(1920, 1080), (720, 480)]);
        assert_eq!(preset_dims(1), (1920, 1080));
        assert_eq!(preset_dims(2), (720, 480));
        drop(frozen);
    }

    /// While the clip is held, the probe still runs but no frame is read:
    /// the display pump shows the clip, so the cache does not decode the
    /// same file a second time at once. Releasing reads on to the end.
    #[test]
    #[cfg(unix)]
    fn the_cache_is_held_while_the_pump_shows_the_clip() {
        use crate::video::ffmpeg::{lock_for_tests, stub_ffmpeg_script};
        let _hw = lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("clip-hold");
        let dir = guard.path().to_path_buf();
        let stub = stub_ffmpeg_script(&dir, "stub", 0, 150, 0, 0, false, &dir.join("log.txt"));
        let clip = ClipFrames::open_with_ffmpeg(
            Path::new("/fake.mp4"),
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        // Held from the start, as a playing shot holds it.
        clip.set_decoding(false);
        std::thread::sleep(Duration::from_millis(300));
        assert!(clip.is_probed(), "the probe runs while held");
        assert_eq!(clip.frames_read(), 0, "no frame is read while held");
        clip.set_decoding(true);
        wait_done(&clip);
        assert_eq!(clip.frames_read(), 150, "released: every frame is read");
    }

    /// C4-1: the No-preload mode holds nothing, but the probe's result must
    /// still be stored — the replay timeline, the compare impacts and
    /// start_pumps' wait_info all read it. Before the fix the early return
    /// dropped it: a No-preload run kept the nominal length, compare impacts
    /// never synced, and the wait burned its full timeout per clip.
    #[test]
    #[cfg(unix)]
    fn a_no_preload_clip_still_reports_its_properties() {
        use crate::video::lock_for_tests;
        let _hw = lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("clip-nopreload");
        let dir = guard.path().to_path_buf();
        let stub = sharing_stub(&dir, false);
        let clip = ClipFrames::open_shared_with_ffmpeg(
            &dir.join("shot.mp4"),
            PreloadMode::NoPreload,
            false,
            || {},
            &stub,
        );
        // Before the fix this stayed None: the early return skipped the only
        // info store, so wait_info timed out on an empty result.
        let info = clip.wait_info().expect("the probe's properties are stored");
        assert_eq!((info.width, info.height, info.fps), (2, 2, 10));
        assert!((info.duration - 9.0).abs() < 1e-9);
        assert!(clip.is_probed());
        assert!(!clip.has_store(), "nothing is held in No-preload mode");
        assert_eq!(clip.duration(), Some(9.0));
    }

    /// C4-2 race guard: every release of a held reading must go on — the
    /// reader now checks its predicate under the state lock and every
    /// notifier takes that lock, so a release landing between the check and
    /// the wait can no longer be missed. The exact interleaving is a race
    /// this test can only hit by chance; it hammers hold/release cycles and
    /// demands the reading keeps making progress after each release.
    #[test]
    #[cfg(unix)]
    fn a_released_reading_always_goes_on() {
        use crate::video::lock_for_tests;
        let _hw = lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("clip-resume");
        let dir = guard.path().to_path_buf();
        let stub = sharing_stub(&dir, true);
        let clip = ClipFrames::open_shared_with_ffmpeg(
            &dir.join("shot.mp4"),
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        for round in 0..10 {
            clip.set_decoding(false);
            std::thread::sleep(Duration::from_millis(20));
            clip.set_decoding(true);
            let before = clip.frames_read();
            let until = Instant::now() + Duration::from_secs(5);
            while clip.frames_read() < before + 1 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                clip.frames_read() > before,
                "round {round}: a released reading stopped making progress"
            );
        }
    }

    /// A clip whose hardware decode fails mid-read is read once more without
    /// it, from where the frames stopped: no frame twice, none missing (C).
    #[test]
    #[cfg(unix)]
    fn dropping_the_clip_kills_a_reader_that_is_still_reading() {
        use crate::video::ffmpeg::lock_for_tests;
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;
        let _hw = lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("clip-kill");
        let dir = guard.path().to_path_buf();
        // A reader that starts, announces itself and then hangs: the pipe
        // branch never delivers a frame.
        let stub = dir.join("stub");
        let pid_file = dir.join("pid");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\n\
                 case \" $* \" in\n\
                 *\" pipe:1 \"*)\n\
                 echo $$ > {pid}\n\
                 exec sleep 60\n\
                 ;;\n\
                 *)\n\
                 echo \"  Duration: 00:00:09.00, start: 0.000000\" >&2\n\
                 echo \"  Stream #0:0: Video: h264, yuv420p, 2x2, 10 fps\" >&2\n\
                 ;;\n\
                 esac\n",
                pid = pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let clip = ClipFrames::open_with_ffmpeg(
            Path::new("/fake.mp4"),
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        let alive = |pid: u32| {
            std::process::Command::new("kill")
                .arg("-0")
                .arg(pid.to_string())
                .status()
                .is_ok_and(|status| status.success())
        };
        let until = Instant::now() + Duration::from_secs(5);
        let pid = loop {
            if let Ok(text) = std::fs::read_to_string(&pid_file) {
                if !text.trim().is_empty() {
                    break text.trim().parse::<u32>().unwrap();
                }
            }
            assert!(Instant::now() < until, "the reader never started");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(alive(pid), "the reader should be hanging");
        drop(clip);
        for _ in 0..100 {
            if !alive(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the hung child outlived the clip");
    }

    /// A stub `ffmpeg` whose decode branch appends its own pid to `pid_file`
    /// and then hangs: every decode child the reading spawns is counted.
    #[cfg(unix)]
    fn sharing_stub(dir: &std::path::Path, frames: bool) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let stub = dir.join("stub");
        let pid_file = dir.join("pid");
        let frame_branch = if frames {
            // Frames keep flowing, as a real decoder's do: the reader can
            // only let the child go between frames.
            "while true; do printf 'AAAAAAAAAAAA'; sleep 0.05; done\n                 "
        } else {
            ""
        };
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\n\
                 case \" $* \" in\n\
                 *\" pipe:1 \"*)\n\
                 echo $$ >> {pid}\n\
                 {frames}exec sleep 60\n\
                 ;;\n\
                 *)\n\
                 echo \"  Duration: 00:00:09.00, start: 0.000000\" >&2\n\
                 echo \"  Stream #0:0: Video: h264, yuv420p, 2x2, 10 fps\" >&2\n\
                 ;;\n\
                 esac\n",
                pid = pid_file.display(),
                frames = frame_branch,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        stub
    }

    /// The pids the stub has spawned so far, oldest first.
    #[cfg(unix)]
    fn stub_pids(dir: &std::path::Path) -> Vec<u32> {
        std::fs::read_to_string(dir.join("pid"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }

    /// Whether a process with this pid is running.
    #[cfg(unix)]
    fn pid_alive(pid: u32) -> bool {
        std::process::Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Dropping the last handle of a registered store must not freeze while
    /// DEBUG logging is on: logging the released store measures every store,
    /// and measuring takes the registry lock. The drop used to log from under
    /// that same lock — a thread locking a mutex it already holds waits for
    /// ever — which froze the whole app whenever a replay window was closed,
    /// re-angled or re-sized with Debug logging on. The drop runs here on its
    /// own thread, so a freeze fails this test instead of hanging the suite.
    #[test]
    #[cfg(unix)]
    fn dropping_the_last_store_handle_with_debug_logging_on_does_not_freeze() {
        use crate::video::lock_for_tests;
        let _hw = lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("clip-drop-debug");
        let dir = guard.path().to_path_buf();
        let stub = sharing_stub(&dir, false);
        let path = dir.join("shot.mp4");
        std::fs::write(&path, b"clip").unwrap();
        // The measuring only happens with Debug on, which is how the app ran
        // when the windows froze.
        crate::crash::set_debug_for_tests(true);
        let handle = ClipFrames::open_shared_with_ffmpeg(
            &path,
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        let (done, reply) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(handle);
            let _ = done.send(());
        });
        let finished = reply
            .recv_timeout(std::time::Duration::from_secs(10))
            .is_ok();
        crate::crash::set_debug_for_tests(false);
        assert!(
            finished,
            "dropping the last clip store froze: the registry lock was taken twice"
        );
    }

    /// Two windows on the same file share the one reading: one `ffmpeg`
    /// decode serves both handles, the reading goes on while either lives,
    /// and the last handle to let go stops it.
    #[test]
    #[cfg(unix)]
    fn two_handles_share_one_reading_of_the_file() {
        use crate::video::lock_for_tests;
        let _hw = lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("clip-shared");
        let dir = guard.path().to_path_buf();
        let stub = sharing_stub(&dir, false);
        let path = dir.join("shot.mp4");
        std::fs::write(&path, b"clip").unwrap();
        let a = ClipFrames::open_shared_with_ffmpeg(
            &path,
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        let b = ClipFrames::open_shared_with_ffmpeg(
            &path,
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        let until = Instant::now() + Duration::from_secs(5);
        let pids = loop {
            let pids = stub_pids(&dir);
            if !pids.is_empty() || Instant::now() > until {
                break pids;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            pids.len(),
            1,
            "the two handles spawned {} decodes",
            pids.len()
        );
        assert!(pid_alive(pids[0]), "the shared decode is running");
        assert!(a.is_probed() || b.is_probed(), "the clip is probed");
        // One handle lets go: the other still shows the file, the reading
        // goes on.
        drop(a);
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            pid_alive(pids[0]),
            "the reading ended with the first handle"
        );
        // The last one lets go: the reading ends and the child is killed.
        drop(b);
        for _ in 0..100 {
            if !pid_alive(pids[0]) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the shared decode outlived the last handle");
    }

    /// A reading held by a display pump costs no process: the child is let
    /// go while any window's pump shows the file, and the reading goes on
    /// from where the frames stopped when every pump is done. One window
    /// letting go never releases another window's hold.
    #[test]
    #[cfg(unix)]
    fn a_held_reading_costs_no_process_and_goes_on_from_where_it_stopped() {
        use crate::video::lock_for_tests;
        let _hw = lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("clip-held");
        let dir = guard.path().to_path_buf();
        let stub = sharing_stub(&dir, true);
        let path = dir.join("shot.mp4");
        std::fs::write(&path, b"clip").unwrap();
        let a = ClipFrames::open_shared_with_ffmpeg(
            &path,
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        let b = ClipFrames::open_shared_with_ffmpeg(
            &path,
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        let until = Instant::now() + Duration::from_secs(5);
        while a.frames_read() < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(a.frames_read() >= 2, "the first frames were read");
        let first = stub_pids(&dir);
        assert_eq!(first.len(), 1, "one decode so far");
        // A's pump takes the file: between frames the child is let go, and
        // the frames stop where it stopped.
        a.set_decoding(false);
        for _ in 0..100 {
            if !pid_alive(first[0]) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!pid_alive(first[0]), "the held reading kept its child");
        let held = a.frames_read();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(a.frames_read(), held, "the held reading went on anyway");
        // B's pump takes it too, then A lets go: B still holds, so the
        // reading stays released.
        b.set_decoding(false);
        a.set_decoding(true);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            stub_pids(&dir).len(),
            1,
            "the reading restarted under B's hold"
        );
        // B lets go: the reading goes on from where the frames stopped.
        b.set_decoding(true);
        let until = Instant::now() + Duration::from_secs(5);
        while a.frames_read() < held + 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            a.frames_read() >= held + 2,
            "the reading did not go on from where it stopped"
        );
        assert_eq!(
            stub_pids(&dir).len(),
            2,
            "a new child took the reading over"
        );
        drop(a);
        drop(b);
    }

    /// After the last handle has let go, the next window on the file gets a
    /// fresh reading: the old child is gone and a new one runs.
    #[test]
    #[cfg(unix)]
    fn a_new_window_on_the_file_gets_a_fresh_reading() {
        use crate::video::lock_for_tests;
        let _hw = lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("clip-fresh");
        let dir = guard.path().to_path_buf();
        let stub = sharing_stub(&dir, false);
        let path = dir.join("shot.mp4");
        std::fs::write(&path, b"clip").unwrap();
        let a = ClipFrames::open_shared_with_ffmpeg(
            &path,
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        let until = Instant::now() + Duration::from_secs(5);
        while stub_pids(&dir).is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let first = stub_pids(&dir);
        assert_eq!(first.len(), 1);
        drop(a);
        for _ in 0..100 {
            if !pid_alive(first[0]) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !pid_alive(first[0]),
            "the old reading outlived its last handle"
        );
        let b = ClipFrames::open_shared_with_ffmpeg(
            &path,
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        let until = Instant::now() + Duration::from_secs(5);
        while stub_pids(&dir).len() < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let pids = stub_pids(&dir);
        assert_eq!(
            pids.len(),
            2,
            "the new window did not start a fresh reading"
        );
        assert_ne!(pids[0], pids[1], "the fresh reading reused the old child");
        assert!(pid_alive(pids[1]), "the fresh reading is not running");
        drop(b);
    }

    /// A clip whose hardware decode fails mid-read is read once more without
    /// it, from where the frames stopped: no frame twice, none missing (C).
    #[test]
    #[cfg(unix)]
    fn clip_retries_without_hwaccel_from_where_frames_stopped() {
        use crate::video::ffmpeg::{
            force_hwaccel_platform_for_tests, lock_for_tests, reset_hwaccel_failed_for_tests,
            stub_ffmpeg_script,
        };
        let _hw = lock_for_tests();
        reset_hwaccel_failed_for_tests();
        // The retry mechanism is the platform's, whatever this one decodes:
        // force a hardware decoder so the mechanism runs here too.
        let _platform = force_hwaccel_platform_for_tests(Some("d3d11va"));
        let guard = crate::testdirs::TempDirGuard::new("clip-retry");
        let dir = guard.path().to_path_buf();
        let stub = stub_ffmpeg_script(&dir, "stub", 3, 6, 1, 0, false, &dir.join("log.txt"));
        let clip = ClipFrames::open_with_ffmpeg(
            Path::new("/fake.mp4"),
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        let info = clip.wait_info().expect("probed");
        assert_eq!((info.width, info.height, info.fps), (2, 2, 10));
        wait_done(&clip);
        let first: Vec<u8> = (0..9)
            .map(|i| clip.frame(i).expect("frame").rgb[0])
            .collect();
        assert_eq!(
            first,
            [b'A'; 3].into_iter().chain([b'B'; 6]).collect::<Vec<u8>>(),
            "the frames continue where they stopped"
        );
        assert_eq!(clip.frame(99).expect("past the end").rgb[0], b'B');
        assert!((clip.duration().unwrap() - 0.9).abs() < 1e-9);
        let text = std::fs::read_to_string(dir.join("log.txt")).unwrap();
        // The probe call is not a frame call.
        let calls: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("pipe:1"))
            .collect();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[1].contains("-ss 0.300"), "{calls:?}");
        // The retry ended well, so the failure is remembered.
        assert!(crate::video::ffmpeg::hwaccel_failed());
        // The guard removes the folder, pass or fail.
    }

    /// A broken file (the retry without -hwaccel fails too) is not remembered:
    /// the next clip still asks for hardware decoding.
    #[test]
    #[cfg(unix)]
    fn a_broken_clip_does_not_remember_the_hwaccel_failure() {
        use crate::video::ffmpeg::{
            force_hwaccel_platform_for_tests, lock_for_tests, reset_hwaccel_failed_for_tests,
            stub_ffmpeg_script,
        };
        let _hw = lock_for_tests();
        reset_hwaccel_failed_for_tests();
        let _platform = force_hwaccel_platform_for_tests(Some("d3d11va"));
        let guard = crate::testdirs::TempDirGuard::new("clip-broken");
        let dir = guard.path().to_path_buf();
        let stub = stub_ffmpeg_script(&dir, "stub", 0, 0, 1, 1, false, &dir.join("log.txt"));
        let clip = ClipFrames::open_with_ffmpeg(
            Path::new("/fake.mp4"),
            PreloadMode::Preload512,
            false,
            || {},
            &stub,
        );
        clip.wait_info().expect("probed");
        wait_done(&clip);
        assert!(
            !crate::video::ffmpeg::hwaccel_failed(),
            "a broken file must not switch hardware decoding off"
        );
        // The guard removes the folder, pass or fail.
    }

    #[test]
    fn store_plan_sizes_ignore_the_lossless_choice() {
        // The swing camera's clip: 8 s at 30 fps, the shape the mode sizes
        // are quoted for.
        let swing = ClipInfo {
            width: 1536,
            height: 1440,
            fps: 30,
            duration: 8.0,
        };
        // The Impact Vision camera's clip: short, and held full in every
        // mode that holds anything.
        let impact = ClipInfo {
            width: 480,
            height: 640,
            fps: 25,
            duration: 3.0,
        };
        let swing_color = ColorMeta {
            full: true,
            bt709: true,
            native_j: true,
        };
        let impact_color = ColorMeta {
            full: false,
            bt709: false,
            native_j: false,
        };
        let mb = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
        for mode in PreloadMode::ALL {
            let off = store_plan(&swing, mode, &swing_color, false);
            let on = store_plan(&swing, mode, &swing_color, true);
            match (off, on) {
                (None, None) => assert!(matches!(mode, PreloadMode::NoPreload)),
                (Some(a), Some(b)) => {
                    // Compression only changes how the bytes sit: the same
                    // resolution, the same packing, the same mode.
                    assert_eq!(
                        (a.width, a.height, a.pix),
                        (b.width, b.height, b.pix),
                        "{mode:?}: the lossless choice must not change the plan's size or format"
                    );
                    assert!(!a.compress && b.compress, "{mode:?}");
                }
                _ => panic!("{mode:?}: one plan exists, one does not"),
            }
        }
        // The sizes themselves, in the mode's own words.
        let quarter = store_plan(&swing, PreloadMode::QuarterFull, &swing_color, false).unwrap();
        assert_eq!(
            (quarter.width, quarter.height),
            (384, 360),
            "a quarter of each side"
        );
        let quarter_mb = mb(384 * 360 * 3 * 241);
        assert!(
            (90.0..110.0).contains(&quarter_mb),
            "quarter size is about 100 MB, got {quarter_mb:.0}"
        );
        let small = store_plan(&swing, PreloadMode::SmallCompact, &swing_color, false).unwrap();
        assert_eq!(small.pix, "yuvj420p", "the clip's own packing");
        assert_eq!(small.width % 2, 0, "YUV needs even sides");
        assert_eq!(small.height % 2, 0);
        let small_mb = mb(small.width as usize * small.height as usize * 3 / 2 * 241);
        assert!(
            (230.0..290.0).contains(&small_mb),
            "compact colour is about 260 MB, got {small_mb:.0}"
        );
        let capped = store_plan(&swing, PreloadMode::Preload512, &swing_color, false).unwrap();
        let capped_mb = mb(capped.width as usize * capped.height as usize * 3 * 241);
        assert!(
            capped_mb <= 512.0 * 1.02,
            "today's cap still caps: {capped_mb:.0}"
        );
        let full = store_plan(&swing, PreloadMode::FullFrame, &swing_color, false).unwrap();
        assert_eq!((full.width, full.height), (1536, 1440), "no cap at all");
        let full_mb = mb(1536 * 1440 * 3 * 241);
        assert!(
            full_mb > 1500.0,
            "full frame is about 1.6 GB, got {full_mb:.0}"
        );
        // Short clips stay at their full size in every holding mode.
        for mode in [
            PreloadMode::QuarterFull,
            PreloadMode::SmallCompact,
            PreloadMode::Preload512,
            PreloadMode::FullFrame,
        ] {
            let plan = store_plan(&impact, mode, &impact_color, false).unwrap();
            assert_eq!(
                (plan.width, plan.height),
                (480, 640),
                "{mode:?}: a short clip is held full"
            );
        }
        assert!(store_plan(&impact, PreloadMode::NoPreload, &impact_color, false).is_none());
    }

    /// The measured table: every mode with the lossless choice on and off on
    /// a real clip. Not part of the suite — run it with
    /// `MLM2PRO_BENCH_CLIP=<clip> cargo test --release -- --ignored bench_preload`.
    #[test]
    #[ignore]
    fn bench_preload_modes_on_a_real_clip() {
        let Ok(path) = std::env::var("MLM2PRO_BENCH_CLIP") else {
            eprintln!("MLM2PRO_BENCH_CLIP is not set: no clip to measure");
            return;
        };
        let path = std::path::PathBuf::from(path);
        assert!(path.is_file(), "{} is not a clip", path.display());
        for mode in PreloadMode::ALL {
            for lossless in [false, true] {
                let started = Instant::now();
                let clip = ClipFrames::open(&path, mode, lossless, || {});
                while !clip.done() && started.elapsed() < Duration::from_secs(300) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                let (raw, stored) = clip.store_stats();
                let load_ms = started.elapsed().as_millis();
                let frames = clip.frames_read();
                // The decompress cost of the frames shown: every stored frame
                // decompressed once, timed.
                let mut decomp_ns = 0_u128;
                let mut shown = 0_usize;
                let mut buf = Vec::new();
                for i in 0..frames {
                    if let Some(frame) = clip.frame(i) {
                        let t = Instant::now();
                        if frame.decompress_into(&mut buf) {
                            decomp_ns += t.elapsed().as_nanos();
                            shown += 1;
                        }
                    }
                }
                println!(
                    "BENCH {:?} lossless={lossless}: frames={frames} raw={:.1}MB stored={:.1}MB ratio={:.2} load={load_ms}ms decompress_avg={:.2}ms",
                    mode,
                    mb(raw),
                    mb(stored),
                    if stored > 0 { raw as f64 / stored as f64 } else { 1.0 },
                    if shown > 0 { decomp_ns as f64 / shown as f64 / 1e6 } else { 0.0 },
                );
            }
        }
        fn mb(bytes: usize) -> f64 {
            bytes as f64 / (1024.0 * 1024.0)
        }
    }
}
