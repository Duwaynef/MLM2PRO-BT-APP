//! A local clip's properties and all its frames, so that scrubbing can show any
//! of them at once instead of waiting for a decoder to seek.

use super::ffmpeg::{file_args, find_ffmpeg_for_host, hwaccel_failed, hwaccel_name, mark_hwaccel_failed};
use super::Frame;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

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

/// The clips being read now, by file. Every window that shows a shot clip
/// shares the one reading of it: one `ffmpeg` per file feeds every player's
/// cache, so the popup, the Last Shot window and the replay window on the
/// same shot cost one decode between them, not one each.
static REGISTRY: std::sync::LazyLock<Mutex<HashMap<PathBuf, Arc<Shared>>>> =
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
    /// The file this handle stands for in the registry, for handles opened
    /// through [`ClipFrames::open`]; `None` for the test hook's own reading.
    key: Option<PathBuf>,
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
            self.shared.decoded.notify_all();
        }
        let last = match self.key.take() {
            Some(key) => {
                let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
                let holders = self.shared.holders.fetch_sub(1, Ordering::SeqCst);
                if holders == 1 {
                    registry.remove(&key);
                    true
                } else {
                    false
                }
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
            let _ = c.kill();
            true
        } else {
            false
        };
        if killed {
            crate::crash::log_info("Video: stopped a clip reader that was still reading");
        }
        self.shared.decoded.notify_all();
    }
}

impl ClipFrames {
    /// `wake` is called whenever there is something new to show. Handles for
    /// the same file share the one reading: the file is decoded once, for
    /// every window that shows it, and the reading ends with the last handle.
    pub fn open(path: &Path, wake: impl Fn() + Send + 'static) -> Self {
        Self::open_inner(path, wake, None)
    }

    /// Test hook: read the clip with this `ffmpeg` instead of the host's.
    /// The reading is this hook's alone — never the registry's, so tests with
    /// the same stand-in path stay apart.
    #[cfg(test)]
    pub(crate) fn open_with_ffmpeg(
        path: &Path,
        wake: impl Fn() + Send + 'static,
        exe: &Path,
    ) -> Self {
        Self::open_with(path, wake, Some(exe))
    }

    /// Test hook: a registered reading — shared with every other handle of
    /// the same file — that reads with this `ffmpeg` instead of the host's.
    #[cfg(test)]
    pub(crate) fn open_shared_with_ffmpeg(
        path: &Path,
        wake: impl Fn() + Send + 'static,
        exe: &Path,
    ) -> Self {
        Self::open_inner(path, wake, Some(exe))
    }

    fn open_inner(
        path: &Path,
        wake: impl Fn() + Send + 'static,
        exe: Option<&Path>,
    ) -> Self {
        let key = path.to_path_buf();
        let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let shared = match registry.get(&key) {
            Some(shared) => shared.clone(),
            None => {
                let shared = Arc::new(Shared::default());
                let (thread_shared, thread_path) = (shared.clone(), key.clone());
                let exe = exe.map(|p| p.to_path_buf());
                let spawned = std::thread::Builder::new()
                    .name("clip-frames".into())
                    .spawn(move || {
                        load(&thread_path, &thread_shared, exe.as_deref());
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
            key: Some(key),
            waker: Some(waker),
            pumping: AtomicBool::new(false),
        }
    }

    /// The unregistered reading the test hook's stubs get: this handle
    /// alone, so tests on the same stand-in path stay apart.
    #[cfg(test)]
    fn open_with(path: &Path, wake: impl Fn() + Send + 'static, exe: Option<&Path>) -> Self {
        let shared = Arc::new(Shared::default());
        let waker = shared.add_waker(wake);
        let (thread_shared, thread_path) = (shared.clone(), path.to_path_buf());
        let exe = exe.map(|p| p.to_path_buf());
        let spawned = std::thread::Builder::new()
            .name("clip-frames".into())
            .spawn(move || {
                load(&thread_path, &thread_shared, exe.as_deref());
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
            key: None,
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
        self.shared.decoded.notify_all();
    }
}

fn load(path: &Path, shared: &Shared, exe_override: Option<&Path>) {
    let Some(exe) = exe_override.map(Path::to_path_buf).or_else(find_ffmpeg_for_host) else {
        return;
    };
    let command = || {
        #[allow(unused_mut)]
        let mut cmd = Command::new(&exe);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    };
    // The probe runs as a child of its own, registered so dropping the clip
    // kills a probe that hangs instead of leaking the child and the thread.
    let probe = command()
        .args(["-hide_banner", "-i"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut probe) = probe else { return };
    let Some(mut stderr) = probe.stderr.take() else {
        return;
    };
    *shared.child() = Some(probe);
    let mut text = String::new();
    let _ = stderr.read_to_string(&mut text);
    let mut probe = shared.child().take().expect("the probe is registered");
    let _ = probe.wait();
    let Some(info) = parse_clip_info(&text) else {
        return;
    };
    let (width, height) = cache_size(&info);
    let Some(frame_len) = Frame::checked_byte_len(width, height) else {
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
    'attempt: loop {
        // Wait until no display pump shows the file: the same file is not
        // decoded twice at once, and a clip opened while its shot plays costs
        // no process until the playback is done.
        while shared.pumpers.load(Ordering::SeqCst) > 0 && !shared.stop.load(Ordering::SeqCst) {
            let mut state = shared.lock();
            state = shared.decoded.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        let child = command()
            .args(file_args(
                &path.to_string_lossy(),
                offset,
                width,
                height,
                info.fps,
                hwaccel,
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else { return };
        // Registered while it reads, so dropping the clip kills a child hung
        // on a pipe; the reading goes on from here when it is released.
        let stdout = child.stdout.take();
        *shared.child() = Some(child);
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
                        let _ = child.kill();
                        let _ = child.wait();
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
                shared.lock().frames.push(Arc::new(Frame {
                    width,
                    height,
                    rgb,
                    seq,
                }));
            }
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
                    let _ = child.kill();
                    child.wait().ok();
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
        if shared.stop.load(Ordering::SeqCst) || !failed || !hwaccel {
            break;
        }
        hwaccel = false;
        was_retry = true;
        // Continue where the frames stopped: no frame twice, none missing.
        offset = seq as f64 / info.fps as f64;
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
        let clip = ClipFrames::open(&path, || {});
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
        let clip = ClipFrames::open(Path::new("/definitely/not/a/clip.mp4"), || {});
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
        let clip = ClipFrames::open_with_ffmpeg(Path::new("/fake.mp4"), || {}, &stub);
        // Held from the start, as a playing shot holds it.
        clip.set_decoding(false);
        std::thread::sleep(Duration::from_millis(300));
        assert!(clip.is_probed(), "the probe runs while held");
        assert_eq!(clip.frames_read(), 0, "no frame is read while held");
        clip.set_decoding(true);
        wait_done(&clip);
        assert_eq!(clip.frames_read(), 150, "released: every frame is read");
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
        let clip = ClipFrames::open_with_ffmpeg(Path::new("/fake.mp4"), || {}, &stub);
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
        let a = ClipFrames::open_shared_with_ffmpeg(&path, || {}, &stub);
        let b = ClipFrames::open_shared_with_ffmpeg(&path, || {}, &stub);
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
        let a = ClipFrames::open_shared_with_ffmpeg(&path, || {}, &stub);
        let b = ClipFrames::open_shared_with_ffmpeg(&path, || {}, &stub);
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
        let a = ClipFrames::open_shared_with_ffmpeg(&path, || {}, &stub);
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
        let b = ClipFrames::open_shared_with_ffmpeg(&path, || {}, &stub);
        let until = Instant::now() + Duration::from_secs(5);
        while stub_pids(&dir).len() < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let pids = stub_pids(&dir);
        assert_eq!(pids.len(), 2, "the new window did not start a fresh reading");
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
        let clip = ClipFrames::open_with_ffmpeg(Path::new("/fake.mp4"), || {}, &stub);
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
        let clip = ClipFrames::open_with_ffmpeg(Path::new("/fake.mp4"), || {}, &stub);
        clip.wait_info().expect("probed");
        wait_done(&clip);
        assert!(
            !crate::video::ffmpeg::hwaccel_failed(),
            "a broken file must not switch hardware decoding off"
        );
        // The guard removes the folder, pass or fail.
    }
}
