//! A local clip's properties and all its frames, so that scrubbing can show any
//! of them at once instead of waiting for a decoder to seek.

use super::ffmpeg::{file_args, find_ffmpeg_for_host};
use super::Frame;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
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

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    probed: Condvar,
    stop: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A clip that is being read, or was read, into memory in the background.
pub struct ClipFrames {
    shared: Arc<Shared>,
}

impl Drop for ClipFrames {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
    }
}

impl ClipFrames {
    /// `wake` is called whenever there is something new to show.
    pub fn open(path: &Path, wake: impl Fn() + Send + 'static) -> Self {
        let shared = Arc::new(Shared::default());
        let (path, thread_shared) = (path.to_path_buf(), shared.clone());
        let spawned = std::thread::Builder::new()
            .name("clip-frames".into())
            .spawn(move || {
                load(&path, &thread_shared, &wake);
                let mut state = thread_shared.lock();
                (state.probed, state.done) = (true, true);
                drop(state);
                thread_shared.probed.notify_all();
                wake();
            });
        if spawned.is_err() {
            let mut state = shared.lock();
            (state.probed, state.done) = (true, true);
        }
        Self { shared }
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
}

fn load(path: &Path, shared: &Shared, wake: &impl Fn()) {
    let Some(exe) = find_ffmpeg_for_host() else {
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
    let probe = command()
        .args(["-hide_banner", "-i"])
        .arg(path)
        .stdin(Stdio::null())
        .output();
    let Some(info) = probe
        .ok()
        .and_then(|out| parse_clip_info(&String::from_utf8_lossy(&out.stderr)))
    else {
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
    wake();

    let child = command()
        .args(file_args(
            &path.to_string_lossy(),
            0.0,
            width,
            height,
            info.fps,
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return };
    if let Some(mut stdout) = child.stdout.take() {
        let mut seq = 0;
        while !shared.stop.load(Ordering::SeqCst) {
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
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;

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
    pub(crate) fn sample_clip(tag: &str, size: &str, frames: u32, fps: u32) -> Option<PathBuf> {
        let path =
            std::env::temp_dir().join(format!("mlm2pro-clip-{tag}-{}.mp4", std::process::id()));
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
        let Some(path) = sample_clip("cache", "320x240", 20, 25) else {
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
}
