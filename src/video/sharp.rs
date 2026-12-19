//! The one-shot sharp decode: the single full-resolution frame a window
//! shows while it is paused, stopped, stepped or scrubbed, when its clip is
//! too large for the store ([`super::ClipFrames`]) to hold at full
//! resolution.
//!
//! The reading of a file is the one decode playback walks through; this is
//! not a second reading of the file, it is the one frame the paused picture
//! is made of. Windows paused on the same frame at the same size share the
//! one decode; it ends with the frame it delivered, and the last handle to
//! let go kills the child that is still running.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use super::ffmpeg::{
    file_args, find_ffmpeg_for_host, hwaccel_failed, hwaccel_name, mark_hwaccel_failed,
};
use super::pump::{reap_child, Frame};

/// One holder's wake callback, with the id to give it up by.
type Waker = (usize, Box<dyn Fn() + Send>);

/// What the shared decode ended with.
#[derive(Default)]
struct SharpState {
    /// The frame, once it was read.
    frame: Option<Arc<Frame>>,
    /// Set when the decode ended, with or without a frame.
    done: bool,
}

/// The state behind every handle of one sharp decode.
#[derive(Default)]
struct Shared {
    state: Mutex<SharpState>,
    /// Set when the last handle let go: the child is killed.
    stop: AtomicBool,
    /// The `ffmpeg` this decode is running now, while it is running.
    child: Mutex<Option<std::process::Child>>,
    /// How many handles hold this decode open.
    holders: AtomicUsize,
    /// The wake callbacks of every holder, called when the frame is there
    /// or the decode ended without one.
    wakers: Mutex<Vec<Waker>>,
    next_waker: AtomicUsize,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, SharpState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn child(&self) -> MutexGuard<'_, Option<std::process::Child>> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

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

/// What one sharp decode stands for: the file, the frame's index in it, and
/// the size it is decoded at. Windows paused on the same frame at the same
/// size share the one decode.
type SharpKey = (PathBuf, usize, u32, u32);

/// The decodes running now, by key.
static SHARP: OnceLock<Mutex<HashMap<SharpKey, Arc<Shared>>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<SharpKey, Arc<Shared>>> {
    SHARP.get_or_init(Default::default)
}

/// A handle on the one sharp decode of one frame. Handles for the same file,
/// frame and size share the one decode; the last handle to be dropped stops
/// it.
pub struct SharpFrame {
    shared: Arc<Shared>,
    /// The file this handle stands for in the registry; `None` for the test
    /// hook's own decode.
    key: Option<SharpKey>,
    /// This handle's wake callback in the shared decode, while it has one.
    waker: Option<usize>,
}

impl Drop for SharpFrame {
    fn drop(&mut self) {
        if let Some(id) = self.waker.take() {
            self.shared.remove_waker(id);
        }
        let last = match self.key.take() {
            Some(key) => {
                let mut registry = registry().lock().unwrap_or_else(|e| e.into_inner());
                let holders = self.shared.holders.fetch_sub(1, Ordering::SeqCst);
                if holders == 1 {
                    // The entry may already belong to a fresh decode of the
                    // same frame: only this decode's own entry goes.
                    if registry
                        .get(&key)
                        .is_some_and(|shared| Arc::ptr_eq(shared, &self.shared))
                    {
                        registry.remove(&key);
                    }
                    true
                } else {
                    false
                }
            }
            // The test hook's decode has this handle alone.
            None => true,
        };
        if !last {
            // Another window still shows the frame: its decode goes on.
            return;
        }
        self.shared.stop.store(true, Ordering::SeqCst);
        // A decoder hung on a pipe must not outlive the last handle: killing
        // the child unblocks its read, and the decode ends without a frame.
        if let Some(c) = self.shared.child().as_mut() {
            let _ = c.kill();
        }
    }
}

impl SharpFrame {
    /// Open — or join, when another window already decodes the same frame at
    /// the same size — the sharp decode of frame `index` of `path`, at
    /// `width`x`height` and the clip's own `fps`. `wake` is called when the
    /// frame is there or the decode ended without one. `None` when no
    /// `ffmpeg` is installed.
    pub fn open(
        path: &Path,
        index: usize,
        width: u32,
        height: u32,
        fps: u32,
        wake: impl Fn() + Send + 'static,
    ) -> Option<Self> {
        Self::open_inner(path, index, width, height, fps, wake, None)
    }

    /// Test hook: run this `ffmpeg` instead of the one on the host.
    #[cfg(test)]
    pub(crate) fn open_shared_with_ffmpeg(
        path: &Path,
        index: usize,
        width: u32,
        height: u32,
        fps: u32,
        wake: impl Fn() + Send + 'static,
        exe: &Path,
    ) -> Option<Self> {
        Self::open_inner(path, index, width, height, fps, wake, Some(exe))
    }

    fn open_inner(
        path: &Path,
        index: usize,
        width: u32,
        height: u32,
        fps: u32,
        wake: impl Fn() + Send + 'static,
        exe: Option<&Path>,
    ) -> Option<Self> {
        let exe = exe.map(Path::to_path_buf).or_else(find_ffmpeg_for_host)?;
        let key = (path.to_path_buf(), index, width, height);
        let shared = {
            let mut registry = registry().lock().unwrap_or_else(|e| e.into_inner());
            match registry.get(&key) {
                Some(shared) => shared.clone(),
                None => {
                    let shared = Arc::new(Shared::default());
                    let (thread_shared, thread_exe) = (shared.clone(), exe.clone());
                    let (thread_path, thread_key) = (path.to_path_buf(), key.clone());
                    let spawned = std::thread::Builder::new()
                        .name("clip-sharp".into())
                        .spawn(move || {
                            let (_, index, width, height) = thread_key;
                            read_sharp(
                                thread_exe,
                                thread_path,
                                index,
                                width,
                                height,
                                fps,
                                thread_shared,
                            )
                        });
                    if spawned.is_err() {
                        shared.lock().done = true;
                    }
                    registry.insert(key.clone(), shared.clone());
                    shared
                }
            }
        };
        shared.holders.fetch_add(1, Ordering::SeqCst);
        let waker = shared.add_waker(wake);
        Some(Self {
            shared,
            key: Some(key),
            waker: Some(waker),
        })
    }

    /// The sharp frame, once the decode has it.
    pub fn frame(&self) -> Option<Arc<Frame>> {
        self.shared.lock().frame.clone()
    }

    /// Whether the decode ended, with or without a frame.
    pub fn done(&self) -> bool {
        self.shared.lock().done
    }
}

/// Read the one frame. The child ends by itself (`-frames:v 1`), and a
/// hardware decode that starts and then fails is tried once more without it,
/// from the same frame, as the reading's was.
fn read_sharp(
    exe: PathBuf,
    path: PathBuf,
    index: usize,
    width: u32,
    height: u32,
    fps: u32,
    shared: Arc<Shared>,
) {
    let Some(frame_len) = Frame::checked_byte_len(width, height) else {
        shared.lock().done = true;
        shared.notify_wakers();
        return;
    };
    // A little early, so that rounding cannot skip the frame.
    let start = ((index as f64 - 0.25) / fps.max(1) as f64).max(0.0);
    let mut hwaccel = hwaccel_name().is_some() && !hwaccel_failed();
    let mut was_retry = false;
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
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let mut args = file_args(&path.to_string_lossy(), start, width, height, fps, hwaccel);
        // One frame, then the child is done with the file.
        args.insert(args.len() - 1, "-frames:v".to_string());
        args.insert(args.len() - 1, "1".to_string());
        let child = command()
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            break;
        };
        let stdout = child.stdout.take();
        *shared.child() = Some(child);
        let mut frame = None;
        if let Some(mut out) = stdout {
            let mut rgb = vec![0; frame_len];
            if out.read_exact(&mut rgb).is_ok() && !shared.stop.load(Ordering::SeqCst) {
                frame = Some(Arc::new(Frame {
                    width,
                    height,
                    rgb,
                    seq: index as u64,
                }));
            }
        }
        // The child ended by itself or was killed: reap it for its status
        // instead of leaking it.
        let exit = match shared.child().take() {
            Some(mut c) => {
                if shared.stop.load(Ordering::SeqCst) {
                    let _ = c.kill();
                    c.wait().ok();
                    None
                } else {
                    reap_child(&mut c)
                }
            }
            None => None,
        };
        if let Some(frame) = frame {
            let mut state = shared.lock();
            state.frame = Some(frame);
            state.done = true;
            drop(state);
            shared.notify_wakers();
            return;
        }
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let failed = exit.is_some_and(|status| !status.success());
        // The failure is remembered for the rest of the run only once the
        // retry ended well: a broken file stays broken and must not switch
        // hardware decoding off for every other file.
        if was_retry && exit.is_some_and(|status| status.success()) {
            mark_hwaccel_failed();
            crate::video::hardware::note_runtime_failure(crate::video::hardware::Job::Decode);
        }
        if !failed || !hwaccel {
            break;
        }
        // The hardware decoder failed on this frame: the file is tried once
        // more in software, from the same frame.
        hwaccel = false;
        was_retry = true;
    }
    shared.lock().done = true;
    shared.notify_wakers();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A stub `ffmpeg`: the decode branch appends its pid to `<name>-pids`,
    /// prints `frames` frames of 2x2, and then sleeps a minute or exits
    /// `exit`; the probe branch answers as a real one would.
    fn stub(dir: &Path, name: &str, frames: u32, sleep: bool, exit: i32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let stub = dir.join(name);
        let pid_file = dir.join(format!("{name}-pids"));
        let mut script = String::from(
            "#!/bin/sh\n\
             case \" $* \" in\n\
             *\" pipe:1 \"*)\n\
             echo $$ >> ",
        );
        script.push_str(&pid_file.display().to_string());
        script.push('\n');
        for _ in 0..frames {
            script.push_str("printf 'AAAAAAAAAAAA'\n");
        }
        if sleep {
            script.push_str("exec sleep 60\n");
        } else {
            script.push_str(&format!("exit {exit}\n"));
        }
        script.push_str(";;\n*)\n");
        script.push_str("echo \"  Duration: 00:00:09.00, start: 0.000000\" >&2\n");
        script.push_str("echo \"  Stream #0:0: Video: h264, yuv420p, 2x2, 10 fps\" >&2\n");
        script.push_str(";;\nesac\n");
        std::fs::write(&stub, script).unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        stub
    }

    /// The pids a stub has spawned so far, oldest first.
    fn stub_pids(dir: &Path, name: &str) -> Vec<u32> {
        std::fs::read_to_string(dir.join(format!("{name}-pids")))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }

    /// Whether a process with this pid is running.
    fn pid_alive(pid: u32) -> bool {
        std::process::Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Waits for `cond`, failing after `secs`.
    fn until(secs: u64, what: &str, cond: impl Fn() -> bool) {
        let limit = Instant::now() + Duration::from_secs(secs);
        while !cond() {
            assert!(Instant::now() < limit, "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn clip_file(dir: &Path) -> PathBuf {
        let path = dir.join("clip.mp4");
        std::fs::write(&path, b"clip").unwrap();
        path
    }

    /// The one shot brings the frame and ends with it: the child decodes the
    /// one frame and is done, the handle keeps the frame.
    #[test]
    fn the_one_shot_brings_the_frame_and_ends() {
        let _hw = crate::video::ffmpeg::lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("sharp-frame");
        let dir = guard.path().to_path_buf();
        let exe = stub(&dir, "frame", 1, false, 0);
        let path = clip_file(&dir);
        let frame = SharpFrame::open_shared_with_ffmpeg(&path, 3, 2, 2, 10, || {}, &exe)
            .expect("the decode starts");
        until(10, "the one shot never ended", || frame.done());
        let got = frame.frame().expect("the frame is there");
        assert_eq!((got.width, got.height), (2, 2));
        assert_eq!(got.rgb[0], b'A');
        assert_eq!(got.seq, 3, "the frame is the one asked for");
        // The child ended by itself: nothing is left of it.
        let pids = stub_pids(&dir, "frame");
        assert_eq!(pids.len(), 1);
        until(5, "the child outlived the frame", || !pid_alive(pids[0]));
    }

    /// Windows paused on the same frame at the same size share the one
    /// decode: one child between them, and it ends with the last handle.
    #[test]
    fn windows_on_the_same_frame_share_the_one_decode() {
        let _hw = crate::video::ffmpeg::lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("sharp-share");
        let dir = guard.path().to_path_buf();
        let exe = stub(&dir, "stall", 0, true, 0);
        let path = clip_file(&dir);
        let a = SharpFrame::open_shared_with_ffmpeg(&path, 7, 2, 2, 10, || {}, &exe)
            .expect("the decode starts");
        until(
            10,
            "the decode never began",
            || !stub_pids(&dir, "stall").is_empty(),
        );
        let pids = stub_pids(&dir, "stall");
        assert_eq!(pids.len(), 1);
        let b = SharpFrame::open_shared_with_ffmpeg(&path, 7, 2, 2, 10, || {}, &exe)
            .expect("the join works");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            stub_pids(&dir, "stall").len(),
            1,
            "the same frame is decoded once for both windows"
        );
        drop(a);
        assert!(pid_alive(pids[0]), "the other window still shows it");
        drop(b);
        until(
            5,
            "the shared decode outlived its last handle",
            || !pid_alive(pids[0]),
        );
    }

    /// A window that moves on cancels its sharp decode: the child dies with
    /// the last handle, even one that never delivers.
    #[test]
    fn a_cancelled_one_shot_kills_its_decoder() {
        let _hw = crate::video::ffmpeg::lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("sharp-cancel");
        let dir = guard.path().to_path_buf();
        let exe = stub(&dir, "stall", 0, true, 0);
        let path = clip_file(&dir);
        let frame = SharpFrame::open_shared_with_ffmpeg(&path, 1, 2, 2, 10, || {}, &exe)
            .expect("the decode starts");
        until(
            10,
            "the decode never began",
            || !stub_pids(&dir, "stall").is_empty(),
        );
        let pids = stub_pids(&dir, "stall");
        assert_eq!(pids.len(), 1);
        drop(frame);
        until(
            5,
            "the cancelled decode outlived its handle",
            || !pid_alive(pids[0]),
        );
    }

    /// A decode that fails ends without a frame: the store's still stands.
    #[test]
    fn a_failed_decode_ends_without_a_frame() {
        let _hw = crate::video::ffmpeg::lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("sharp-fail");
        let dir = guard.path().to_path_buf();
        let exe = stub(&dir, "fail", 0, false, 1);
        let path = clip_file(&dir);
        let frame = SharpFrame::open_shared_with_ffmpeg(&path, 0, 2, 2, 10, || {}, &exe)
            .expect("the decode starts");
        until(10, "the failed decode never ended", || frame.done());
        assert!(frame.frame().is_none(), "no frame comes of a failed decode");
    }
}
