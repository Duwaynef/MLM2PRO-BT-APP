//! Putt replay clips: frame buffering, the burned-in overlay, and MP4 encoding
//! through an `ffmpeg` subprocess.

use super::capture::decode_full;
use super::PuttingReplayQuality;
use crate::video::find_ffmpeg_for_host;
use nokhwa::Buffer;
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How much video before the end of the putt goes into the clip.
const RING_SPAN: Duration = Duration::from_millis(2000);
/// Memory cap of the ring buffer. Only raw formats get there: two seconds of 4K
/// MJPEG at 60 fps take about half of it.
const RING_MAX_BYTES: usize = 512 * 1024 * 1024;

const MPH_TO_KPH: f64 = 1.609_344;

/// A frame as the camera sent it, which is usually compressed. Unpacked, the
/// buffer would take 3 GB for 4K at 60 fps.
pub struct BufferedFrame {
    pub image: Buffer,
    pub captured_at: Instant,
    /// Detected ball as (center x, center y, radius) in pixels.
    pub ball: Option<(f32, f32, f32)>,
}

impl BufferedFrame {
    pub fn size(&self) -> (u32, u32) {
        let resolution = self.image.resolution();
        (resolution.width(), resolution.height())
    }
}

/// The most recent camera frames, bounded by age and memory. All frames in it
/// have the same size.
#[derive(Default)]
pub struct FrameRingBuffer {
    frames: VecDeque<BufferedFrame>,
    bytes: usize,
}

impl FrameRingBuffer {
    pub fn push(&mut self, frame: BufferedFrame) {
        if self
            .frames
            .front()
            .is_some_and(|f| f.size() != frame.size())
        {
            self.clear();
        }
        self.bytes += frame.image.buffer().len();
        while self.frames.front().is_some_and(|f| {
            self.bytes > RING_MAX_BYTES
                || frame.captured_at.saturating_duration_since(f.captured_at) > RING_SPAN
        }) {
            if let Some(old) = self.frames.pop_front() {
                self.bytes -= old.image.buffer().len();
            }
        }
        self.frames.push_back(frame);
    }

    /// Drops all frames.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Takes all frames out, oldest first.
    pub fn take(&mut self) -> Vec<BufferedFrame> {
        std::mem::take(self).frames.into()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.frames.len()
    }
}

/// What the overlay shows. Positions are in pixels of the camera frame, zones
/// are fractions of its width or height.
#[derive(Debug, Clone)]
pub struct PuttReplayMeta {
    pub ball_speed_mph: f64,
    pub hla_deg: f64,
    pub vla_deg: f64,
    pub trail: Vec<(f32, f32)>,
    pub detection_line: Option<((f32, f32), (f32, f32))>,
    pub start_zone_x: (f32, f32),
    pub track_zone_x: (f32, f32),
    pub roi_y: (f32, f32),
}

/// Playback rate that matches the capture times.
pub fn effective_fps(frames: &[BufferedFrame]) -> u32 {
    const FALLBACK: u32 = 30;
    let (Some(first), Some(last)) = (frames.first(), frames.last()) else {
        return FALLBACK;
    };
    let span = last
        .captured_at
        .saturating_duration_since(first.captured_at)
        .as_secs_f64();
    if frames.len() < 2 || span <= 1e-3 {
        return FALLBACK;
    }
    (((frames.len() - 1) as f64 / span).round() as u32).clamp(5, 240)
}

// ---------------------------------------------------------------------------
// Overlay
// ---------------------------------------------------------------------------

type Rgb = [u8; 3];

const GREEN: Rgb = [60, 220, 60];
const CYAN: Rgb = [0, 190, 220];
const YELLOW: Rgb = [255, 235, 0];
const MAGENTA: Rgb = [255, 40, 200];
const WHITE: Rgb = [255, 255, 255];
const BLACK: Rgb = [0, 0, 0];

const GLYPH_W: i32 = 5;
const GLYPH_H: i32 = 7;
/// Glyph width plus the gap to the next one.
const GLYPH_ADVANCE: i32 = GLYPH_W + 1;

/// 5x7 glyph rows, bit 4 is the leftmost pixel. Characters the overlay does not
/// use come out blank.
fn glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '/' => [0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x00],
        _ => [0; 7],
    }
}

/// RGB24 drawing surface; everything outside the frame is clipped.
struct Canvas<'a> {
    rgb: &'a mut [u8],
    w: i32,
    h: i32,
}

impl Canvas<'_> {
    fn blend(&mut self, x: i32, y: i32, color: Rgb, alpha: u8) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let i = (y as usize * self.w as usize + x as usize) * 3;
        let a = alpha as u32;
        for (dst, src) in self.rgb[i..i + 3].iter_mut().zip(color) {
            *dst = ((*dst as u32 * (255 - a) + src as u32 * a) / 255) as u8;
        }
    }

    /// Fills `x0..x1` by `y0..y1`.
    fn fill_rect(&mut self, (x0, y0): (i32, i32), (x1, y1): (i32, i32), color: Rgb, alpha: u8) {
        for y in y0.max(0)..y1.min(self.h) {
            for x in x0.max(0)..x1.min(self.w) {
                self.blend(x, y, color, alpha);
            }
        }
    }

    /// Outlines `x0..x1` by `y0..y1` on the inside.
    fn stroke_rect(
        &mut self,
        (x0, y0): (i32, i32),
        (x1, y1): (i32, i32),
        t: i32,
        color: Rgb,
        alpha: u8,
    ) {
        self.fill_rect((x0, y0), (x1, y0 + t), color, alpha);
        self.fill_rect((x0, y1 - t), (x1, y1), color, alpha);
        self.fill_rect((x0, y0 + t), (x0 + t, y1 - t), color, alpha);
        self.fill_rect((x1 - t, y0 + t), (x1, y1 - t), color, alpha);
    }

    fn line(&mut self, from: (f32, f32), to: (f32, f32), t: i32, color: Rgb) {
        if ![from.0, from.1, to.0, to.1].iter().all(|v| v.is_finite()) {
            return;
        }
        // Bounds the number of steps for points far outside the frame.
        let limit = |v: f32, size: i32| v.clamp(-(size as f32), 2.0 * size as f32);
        let (x0, y0) = (limit(from.0, self.w), limit(from.1, self.h));
        let (x1, y1) = (limit(to.0, self.w), limit(to.1, self.h));
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).ceil().max(1.0) as i32;
        for i in 0..=steps {
            let f = i as f32 / steps as f32;
            let x = (x0 + (x1 - x0) * f).round() as i32 - t / 2;
            let y = (y0 + (y1 - y0) * f).round() as i32 - t / 2;
            self.fill_rect((x, y), (x + t, y + t), color, 255);
        }
    }

    fn circle(&mut self, center: (f32, f32), radius: f32, t: i32, color: Rgb) {
        if !(center.0.is_finite() && center.1.is_finite() && radius.is_finite()) {
            return;
        }
        let outer = radius.clamp(1.0, self.w.max(self.h) as f32) + t as f32;
        let inner = outer - t as f32;
        let x_range = (center.0 - outer).floor() as i32..=(center.0 + outer).ceil() as i32;
        let y_range = (center.1 - outer).floor() as i32..=(center.1 + outer).ceil() as i32;
        for y in (*y_range.start()).max(0)..=(*y_range.end()).min(self.h - 1) {
            for x in (*x_range.start()).max(0)..=(*x_range.end()).min(self.w - 1) {
                let d = (x as f32 - center.0).hypot(y as f32 - center.1);
                if d >= inner && d <= outer {
                    self.blend(x, y, color, 255);
                }
            }
        }
    }

    fn text(&mut self, (x, y): (i32, i32), scale: i32, text: &str, color: Rgb) {
        for (n, c) in text.chars().enumerate() {
            let gx = x + n as i32 * GLYPH_ADVANCE * scale;
            for (row, bits) in glyph(c).into_iter().enumerate() {
                for col in 0..GLYPH_W {
                    if bits & (0x10 >> col) != 0 {
                        let (px, py) = (gx + col * scale, y + row as i32 * scale);
                        self.fill_rect((px, py), (px + scale, py + scale), color, 255);
                    }
                }
            }
        }
    }
}

fn text_width(text: &str, scale: i32) -> i32 {
    text.chars().count() as i32 * GLYPH_ADVANCE * scale
}

fn speed_text(mph: f64) -> String {
    format!("{mph:.1} MPH / {:.1} KPH", mph * MPH_TO_KPH)
}

fn angles_text(hla: f64, vla: f64) -> String {
    // Rounded first, so that a tiny negative angle does not show as "-0.0".
    let round = |v: f64| (v * 10.0).round() / 10.0 + 0.0;
    let (hla, vla) = (round(hla), round(vla));
    let hla = if hla == 0.0 {
        "0.0".to_string()
    } else {
        format!("{hla:+.1}")
    };
    format!("HLA {hla} DEG  VLA {vla:.1} DEG")
}

/// Draws zones, trajectory, ball and the stats bar onto one RGB24 frame. A
/// buffer too short for the given size is left alone.
pub fn render_overlay(
    rgb: &mut [u8],
    width: u32,
    height: u32,
    ball: Option<(f32, f32, f32)>,
    meta: &PuttReplayMeta,
) {
    let needed = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3));
    let max_side = i16::MAX as u32;
    if width == 0
        || height == 0
        || width > max_side
        || height > max_side
        || needed.is_none_or(|n| rgb.len() < n)
    {
        return;
    }
    let (w, h) = (width as i32, height as i32);
    let mut canvas = Canvas { rgb, w, h };
    let stroke = (w / 320).max(1);

    let px = |fraction: f32, size: i32| (fraction.clamp(0.0, 1.0) * size as f32).round() as i32;
    let (y0, y1) = (px(meta.roi_y.0, h), px(meta.roi_y.1, h));
    for (zone, color) in [(meta.track_zone_x, CYAN), (meta.start_zone_x, GREEN)] {
        let (from, to) = ((px(zone.0, w), y0), (px(zone.1, w), y1));
        canvas.fill_rect(from, to, color, 16);
        canvas.stroke_rect(from, to, stroke, color, 130);
    }

    if let Some((from, to)) = meta.detection_line {
        // Wider than the trail, which is drawn on top and mostly covers it.
        canvas.line(from, to, 3 * stroke + 2, BLACK);
        canvas.line(from, to, 3 * stroke, MAGENTA);
    }

    for pair in meta.trail.windows(2) {
        canvas.line(pair[0], pair[1], stroke, YELLOW);
    }
    for &(x, y) in &meta.trail {
        canvas.circle((x, y), stroke as f32, stroke, YELLOW);
    }
    if let Some((x, y, r)) = ball {
        canvas.circle((x, y), r, stroke + 1, GREEN);
    }

    let scale = (w / 320).max(1);
    let pad = 4 * scale;
    let speed = speed_text(meta.ball_speed_mph);
    let angles = angles_text(meta.hla_deg, meta.vla_deg);
    let angles_w = text_width(&angles, scale);
    let one_line = 3 * pad + text_width(&speed, scale) + angles_w <= w;
    let line_h = GLYPH_H * scale + pad;
    let bar_h = pad + if one_line { line_h } else { 2 * line_h };
    canvas.fill_rect((0, 0), (w, bar_h), BLACK, 165);
    canvas.text((pad, pad), scale, &speed, WHITE);
    let angles_at = if one_line {
        (w - pad - angles_w, pad)
    } else {
        (pad, pad + line_h)
    };
    canvas.text(angles_at, scale, &angles, WHITE);
}

// ---------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------

/// H.264 encoders of ffmpeg this app knows how to drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoder {
    /// `libopenh264` — the LGPL-compatible CPU software encoder, tried first
    /// so the bundled LGPL ffmpeg (and distro builds without `libx264`) work.
    OpenH264,
    /// `libx264` (GPL) — only when OpenH264 is unavailable.
    Cpu,
    Nvidia,
    Amd,
    Intel,
    Apple,
}

impl Encoder {
    /// On the GPU, in the order they are tried.
    const HARDWARE: [Self; 4] = [Self::Nvidia, Self::Amd, Self::Intel, Self::Apple];

    /// The CPU software encoders, in the order they are tried: the
    /// LGPL-compatible OpenH264 first, `libx264` only as a last resort.
    const CPU: [Self; 2] = [Self::OpenH264, Self::Cpu];

    /// The encoder with about the quality that `crf` means for x264.
    ///
    /// `size` is the `(width, height, fps)` of the video when known: OpenH264
    /// has no CRF, so it gets the target bitrate that quality implies for
    /// that picture.
    fn args(self, crf: u32, size: Option<(u32, u32, u32)>) -> Vec<String> {
        if self == Self::OpenH264 {
            // OpenH264 has no CRF: give it the target bitrate the quality
            // implies for the picture, when the size is known.
            let mut args: Vec<String> = vec!["-c:v".into(), "libopenh264".into()];
            if let Some((w, h, fps)) = size {
                args.extend(["-b:v".into(), openh264_bitrate(crf, w, h, fps)]);
            }
            args.extend(["-pix_fmt".into(), "yuv420p".into()]);
            return args;
        }
        // Leaves the CPU time for tracking the next putt.
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().div_ceil(2));
        let (threads, q, apple) = (
            threads.to_string(),
            crf.to_string(),
            100u32.saturating_sub(2 * crf).to_string(),
        );
        let args: &[&str] = match self {
            Self::OpenH264 => unreachable!("handled above"),
            Self::Cpu => &[
                "libx264",
                "-preset",
                "fast",
                "-crf",
                &q,
                "-threads",
                &threads,
                "-pix_fmt",
                "yuv420p",
            ],
            Self::Nvidia => &[
                "h264_nvenc",
                "-preset",
                "p5",
                "-rc",
                "vbr",
                "-cq",
                &q,
                "-b:v",
                "0",
                "-pix_fmt",
                "nv12",
            ],
            Self::Amd => &[
                "h264_amf",
                "-quality",
                "quality",
                "-rc",
                "cqp",
                "-qp_i",
                &q,
                "-qp_p",
                &q,
                "-pix_fmt",
                "nv12",
            ],
            Self::Intel => &[
                "h264_qsv",
                "-global_quality",
                &q,
                "-pix_fmt",
                "nv12",
            ],
            Self::Apple => &[
                "h264_videotoolbox",
                "-q:v",
                &apple,
                "-pix_fmt",
                "nv12",
            ],
        };
        std::iter::once("-c:v")
            .chain(args.iter().copied())
            .map(|arg| arg.to_string())
            .collect()
    }

    /// Whether this computer has it, found out by using it.
    fn works(self, exe: &Path) -> bool {
        let mut cmd = ffmpeg(exe);
        cmd.args(["-hide_banner", "-loglevel", "quiet", "-f", "lavfi", "-i"])
            .arg("color=s=1280x720:r=30:d=0.1")
            .args(self.args(20, None))
            .args(["-f", "null", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.status().is_ok_and(|status| status.success())
    }
}

/// Target bitrate (bits per second) for the OpenH264 encoder at a quality
/// that matches x264 `crf`: the same bits-per-pixel estimate
/// [`PuttingReplayQuality::estimated_megabytes`] is built on, without the
/// clip-length factor.
fn openh264_bitrate(crf: u32, w: u32, h: u32, fps: u32) -> String {
    const BITS_PER_PIXEL: f64 = 0.94;
    let pixels = (w as f64) * (h as f64);
    let quality = ((18.0 - crf as f64) / 6.0).exp2();
    let denser = (pixels / (640.0 * 480.0)).max(1.0).powf(-0.25);
    let faster = (fps as f64 / 25.0).max(1.0).powf(-0.25);
    let bits = BITS_PER_PIXEL * quality * denser * faster * pixels * fps as f64;
    (bits.clamp(300e3, 60e6) as u64).to_string()
}

/// The GPU's encoder, if there is one. Looked for once.
fn hardware_encoder(exe: &Path) -> Option<Encoder> {
    static FOUND: OnceLock<Option<Encoder>> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let mut encoders = Encoder::HARDWARE.into_iter();
        encoders.find(|encoder| encoder.works(exe))
    })
}

/// The CPU software encoder to use, if the machine has one: `libopenh264` first
/// (it is in the bundled LGPL ffmpeg), `libx264` only when that is unavailable.
/// Looked for until one was found, since ffmpeg may be installed meanwhile.
fn cpu_encoder(exe: &Path) -> Option<Encoder> {
    static FOUND: OnceLock<Encoder> = OnceLock::new();
    if let Some(found) = FOUND.get() {
        return Some(*found);
    }
    let mut encoders = Encoder::CPU.into_iter();
    let found = encoders.find(|encoder| encoder.works(exe))?;
    Some(*FOUND.get_or_init(|| found))
}

/// Whether a video is so heavy that encoding it should not be left to the CPU,
/// which has the next putt to track. x264 makes smaller files otherwise.
fn wants_hardware((w, h): (u32, u32), fps: u32) -> bool {
    w as u64 * h as u64 * fps as u64 > 1920 * 1080 * 60
}

fn ffmpeg(exe: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn encode_args(
    (w, h): (u32, u32),
    fps: u32,
    encoder: Encoder,
    quality: PuttingReplayQuality,
    out: &Path,
) -> Vec<String> {
    let (size, fps_arg) = (format!("{w}x{h}"), fps.to_string());
    // Key frames twice a second keep seeking in large videos quick.
    let key_frames = (fps / 2).max(1).to_string();
    let mut args: Vec<String> = [
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        &size,
        "-r",
        &fps_arg,
        "-i",
        "pipe:0",
        "-vf",
        // Rounded down: yuv420p does not allow odd sizes.
        "scale=trunc(iw/2)*2:trunc(ih/2)*2:flags=lanczos:out_color_matrix=bt709",
    ]
    .map(str::to_string)
    .to_vec();
    args.extend(encoder.args(quality.crf(), Some((w, h, fps))));
    let rest = [
        "-g",
        &key_frames,
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-movflags",
        "+faststart",
        &out.to_string_lossy(),
    ];
    args.extend(rest.map(str::to_string));
    args
}

/// Draws the overlay onto `frames` and encodes them into a temporary MP4, which
/// the caller has to delete. Returns its path.
pub fn encode_putt_replay_mp4(
    frames: &[BufferedFrame],
    fps: u32,
    quality: PuttingReplayQuality,
    meta: &PuttReplayMeta,
) -> Result<PathBuf, String> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    let size = frames.first().ok_or("no frames captured")?.size();
    if size.0 < 2 || size.1 < 2 {
        return Err(format!("frame size {}x{} is too small", size.0, size.1));
    }
    if frames.iter().any(|f| f.size() != size) {
        return Err("captured frames differ in size".to_string());
    }
    let exe = find_ffmpeg_for_host().ok_or("ffmpeg not found")?;
    let out = std::env::temp_dir().join(format!(
        "mlm2pro-putt-{}-{}-{}.mp4",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis()),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));

    let encode = |encoder| {
        let args = encode_args(size, fps, encoder, quality, &out);
        run_ffmpeg(&exe, &args, frames, meta)
    };
    let hardware = wants_hardware(size, fps)
        .then(|| hardware_encoder(&exe))
        .flatten();
    let on_gpu = hardware.map(encode);
    // The GPU may be busy with the simulator, or not support the size. The
    // CPU fallback is the LGPL-compatible OpenH264 first, `libx264` last.
    let result = match on_gpu {
        Some(Ok(())) => Ok(()),
        _ => match cpu_encoder(&exe) {
            Some(encoder) => encode(encoder),
            None => Err("no ffmpeg H.264 encoder (libopenh264 or libx264)".to_string()),
        },
    };
    match result {
        Ok(()) => Ok(out),
        Err(e) => {
            let _ = std::fs::remove_file(&out);
            Err(e)
        }
    }
}

fn run_ffmpeg(
    exe: &Path,
    args: &[String],
    frames: &[BufferedFrame],
    meta: &PuttReplayMeta,
) -> Result<(), String> {
    let mut child = ffmpeg(exe)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn ffmpeg: {e}"))?;

    let written = match child.stdin.take() {
        Some(stdin) => write_frames(stdin, frames, meta),
        None => Ok(()),
    };
    // Stdin is closed here, so ffmpeg finishes the file. Its own message says
    // more than the broken pipe it leaves behind.
    let output = child
        .wait_with_output()
        .map_err(|e| format!("waiting for ffmpeg failed: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    written
}

/// Unpacks the frames, draws on them and writes them in order. Several at once,
/// since unpacking takes longest by far. A damaged frame repeats the one before.
fn write_frames(
    mut stdin: impl Write,
    frames: &[BufferedFrame],
    meta: &PuttReplayMeta,
) -> Result<(), String> {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let at_once = (cores / 3).clamp(1, 6);
    let draw = |frame: &BufferedFrame| {
        let mut rgb = Vec::new();
        decode_full(&frame.image, &mut rgb)?;
        let (width, height) = frame.size();
        render_overlay(&mut rgb, width, height, frame.ball, meta);
        Ok::<_, String>(rgb)
    };
    let mut last: Option<Vec<u8>> = None;
    let mut damaged = None;
    for batch in frames.chunks(at_once) {
        let drawn: Vec<Result<Vec<u8>, String>> = std::thread::scope(|scope| {
            let threads: Vec<_> = batch
                .iter()
                .map(|frame| scope.spawn(move || draw(frame)))
                .collect();
            let joined = threads.into_iter().map(|thread| thread.join());
            joined
                .map(|done| done.unwrap_or_else(|_| Err("drawing failed".to_string())))
                .collect()
        });
        for rgb in drawn {
            match rgb {
                Ok(rgb) => last = Some(rgb),
                Err(e) => damaged = Some(e),
            }
            if let Some(rgb) = &last {
                stdin
                    .write_all(rgb)
                    .map_err(|e| format!("writing frames to ffmpeg failed: {e}"))?;
            }
        }
    }
    match (last, damaged) {
        (None, Some(e)) => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::putting_tracker::NativePuttingConfig;

    fn meta(w: f32, h: f32) -> PuttReplayMeta {
        PuttReplayMeta {
            ball_speed_mph: 8.4,
            hla_deg: 1.2,
            vla_deg: 0.0,
            trail: vec![(w * 0.7, h * 0.5), (w * 0.4, h * 0.49), (w * 0.1, h * 0.48)],
            detection_line: Some(((w * 0.7, h * 0.6), (w * 0.08, h * 0.6))),
            start_zone_x: (0.70, 0.92),
            track_zone_x: (0.08, 0.70),
            roi_y: (0.15, 0.85),
        }
    }

    fn pixel(rgb: &[u8], w: usize, x: usize, y: usize) -> Rgb {
        let i = (y * w + x) * 3;
        [rgb[i], rgb[i + 1], rgb[i + 2]]
    }

    fn frame(size: (u32, u32), rgb: &[u8], at: Instant) -> BufferedFrame {
        let resolution = nokhwa::utils::Resolution::new(size.0, size.1);
        BufferedFrame {
            image: Buffer::new(resolution, rgb, nokhwa::utils::FrameFormat::RAWRGB),
            captured_at: at,
            ball: None,
        }
    }

    #[test]
    fn ring_buffer_is_bounded_by_age_and_memory() {
        let mut ring = FrameRingBuffer::default();
        let t0 = Instant::now();
        // All of two seconds at 120 fps.
        for i in 0..600u64 {
            let at = t0 + Duration::from_micros(i * 8_333);
            ring.push(frame((2, 2), &[i as u8; 12], at));
        }
        assert_eq!(ring.len(), 241);
        let frames = ring.take();
        assert_eq!(frames.last().unwrap().image.buffer()[0], (599 % 256) as u8);
        let mut pairs = frames.windows(2);
        assert!(pairs.all(|p| p[0].captured_at < p[1].captured_at));
        assert_eq!((ring.len(), ring.bytes), (0, 0));

        // Raw 4K frames, all at once.
        let raw = vec![0; 3840 * 2160 * 3];
        for _ in 0..25 {
            ring.push(frame((3840, 2160), &raw, t0));
        }
        assert!(ring.bytes <= RING_MAX_BYTES && ring.len() >= 20);
    }

    #[test]
    fn ring_buffer_restarts_when_the_size_changes() {
        let mut ring = FrameRingBuffer::default();
        let now = Instant::now();
        ring.push(frame((2, 2), &[0; 12], now));
        ring.push(frame((2, 2), &[0; 12], now));
        ring.push(frame((4, 2), &[0; 24], now));
        assert_eq!((ring.len(), ring.bytes), (1, 24));
        ring.clear();
        assert_eq!((ring.len(), ring.bytes), (0, 0));
    }

    #[test]
    fn fps_follows_capture_times_within_limits() {
        let t0 = Instant::now();
        let clip = |count: u64, step_ms: u64| -> Vec<BufferedFrame> {
            (0..count)
                .map(|i| frame((0, 0), &[], t0 + Duration::from_millis(i * step_ms)))
                .collect()
        };
        assert_eq!(effective_fps(&clip(30, 40)), 25);
        assert_eq!(effective_fps(&clip(30, 8)), 125);
        assert_eq!(effective_fps(&clip(30, 1)), 240);
        assert_eq!(effective_fps(&clip(30, 500)), 5);
        assert_eq!(effective_fps(&clip(1, 40)), 30);
        assert_eq!(effective_fps(&clip(5, 0)), 30);
        assert_eq!(effective_fps(&[]), 30);
    }

    #[test]
    fn overlay_draws_bar_line_and_ball() {
        let (w, h) = (640usize, 480usize);
        let mut rgb = vec![100u8; w * h * 3];
        let ball = Some((300.0, 150.0, 10.0));
        render_overlay(&mut rgb, w as u32, h as u32, ball, &meta(640.0, 480.0));

        // Bar background is darkened, with white text on it.
        assert!(pixel(&rgb, w, 1, 1)[0] < 60);
        assert!((0..30).any(|y| (0..w).any(|x| pixel(&rgb, w, x, y) == WHITE)));
        // Detection line, ball circle, trail.
        assert_eq!(pixel(&rgb, w, 200, 288), MAGENTA);
        assert_eq!(pixel(&rgb, w, 311, 150), GREEN);
        assert_eq!(pixel(&rgb, w, 256, 235), YELLOW);
        // The picture itself stays outside of the zones.
        assert_eq!(pixel(&rgb, w, 620, 470), [100; 3]);

        // No ball, no circle.
        let mut rgb = vec![100u8; w * h * 3];
        render_overlay(&mut rgb, w as u32, h as u32, None, &meta(640.0, 480.0));
        assert_ne!(pixel(&rgb, w, 311, 150), GREEN);
    }

    #[test]
    fn overlay_survives_any_frame_size_and_bad_positions() {
        for (w, h) in [
            (1u32, 1u32),
            (2, 3),
            (7, 5),
            (33, 1),
            (1, 33),
            (161, 121),
            (321, 241),
            (640, 480),
            (1920, 1080),
        ] {
            let mut rgb = vec![0u8; (w * h * 3) as usize];
            let mut m = meta(w as f32, h as f32);
            render_overlay(&mut rgb, w, h, Some((0.0, 0.0, 10.0)), &m);

            m.trail = vec![(-1e9, 5.0), (1e9, f32::NAN), (f32::INFINITY, 0.0)];
            m.detection_line = Some(((-1e30, -1e30), (1e30, 1e30)));
            m.start_zone_x = (2.0, -1.0);
            m.roi_y = (f32::NAN, 5.0);
            render_overlay(&mut rgb, w, h, Some((1e9, -1e9, 1e9)), &m);
            render_overlay(&mut rgb, w, h, Some((f32::NAN, 0.0, 1.0)), &m);
        }
        // Too short for its size.
        render_overlay(&mut [0; 5], 640, 480, None, &meta(640.0, 480.0));
        render_overlay(&mut [], 0, 0, None, &meta(1.0, 1.0));
    }

    #[test]
    fn stats_text_formats_and_has_glyphs() {
        assert_eq!(speed_text(8.4), "8.4 MPH / 13.5 KPH");
        assert_eq!(angles_text(1.2, 0.0), "HLA +1.2 DEG  VLA 0.0 DEG");
        assert_eq!(angles_text(-2.34, 0.0), "HLA -2.3 DEG  VLA 0.0 DEG");
        assert_eq!(angles_text(-0.01, -0.01), "HLA 0.0 DEG  VLA 0.0 DEG");
        let all = speed_text(1234567890.0) + &angles_text(-1.0, 0.0) + &angles_text(1.0, 0.0);
        for c in all.chars().filter(|c| *c != ' ') {
            assert_ne!(glyph(c), [0; 7], "no glyph for {c}");
        }
    }

    #[test]
    fn quality_is_only_about_compression() {
        use crate::putting_tracker::CameraMode;
        use PuttingReplayQuality::{High, Low, Max, VeryHigh};
        let cfg: NativePuttingConfig = serde_json::from_str("{}").unwrap();
        assert!(cfg.save_replays);
        assert_eq!(cfg.replay_quality, High);
        assert_eq!((cfg.camera_width, cfg.camera_fps), (0, 0), "automatic");
        for (quality, name) in [
            (Low, "\"low\""),
            (VeryHigh, "\"very_high\""),
            (Max, "\"max\""),
        ] {
            assert_eq!(serde_json::to_string(&quality).unwrap(), name);
        }
        let mode = |width, height, fps| CameraMode { width, height, fps };
        // What it was measured with: 2.4 MB.
        let (from, to) = High.estimated_megabytes(mode(640, 480, 25));
        assert!(from < 2.4 && to > 2.4, "{from} to {to}");
        let most = |q: PuttingReplayQuality, m| q.estimated_megabytes(m).1;
        for pair in PuttingReplayQuality::ALL.windows(2) {
            assert!(most(pair[1], mode(1920, 1080, 60)) > most(pair[0], mode(1920, 1080, 60)));
        }
        assert!(most(High, mode(3840, 2160, 30)) > most(High, mode(1920, 1080, 30)));
        assert!(most(High, mode(1920, 1080, 120)) > most(High, mode(1920, 1080, 60)));
    }

    #[test]
    fn only_heavy_videos_go_to_the_gpu() {
        assert!(!wants_hardware((1920, 1080), 60));
        assert!(wants_hardware((1920, 1080), 120));
        assert!(wants_hardware((3840, 2160), 30));
        for encoder in Encoder::HARDWARE {
            let args = encode_args(
                (64, 64),
                120,
                encoder,
                PuttingReplayQuality::High,
                Path::new("x"),
            );
            assert!(args.contains(&"18".to_string()) || encoder == Encoder::Apple);
            assert!(args.windows(2).any(|a| a == ["-g", "60"]));
        }
    }

    /// OpenH264 is the primary CPU fallback and `libx264` only the last
    /// resort; OpenH264 gets a target bitrate because it has no CRF.
    #[test]
    fn cpu_fallback_order_and_openh264_bitrate() {
        assert_eq!(Encoder::CPU, [Encoder::OpenH264, Encoder::Cpu]);

        let openh264 = Encoder::OpenH264.args(18, Some((1920, 1080, 30)));
        assert_eq!(&openh264[..2], ["-c:v", "libopenh264"]);
        let bitrate_at = openh264
            .iter()
            .position(|a| a == "-b:v")
            .expect("a target bitrate");
        let bitrate: u64 = openh264[bitrate_at + 1].parse().expect("a number");
        assert!((300_000..=60_000_000).contains(&bitrate), "{bitrate}");
        assert!(openh264.windows(2).any(|a| a == ["-pix_fmt", "yuv420p"]));

        // The probe (no size) still drives the encoder without a bitrate.
        let probe = Encoder::OpenH264.args(20, None);
        assert_eq!(&probe[..2], ["-c:v", "libopenh264"]);
        assert!(!probe.contains(&"-b:v".to_string()));

        // Better quality and bigger pictures ask for more bitrate, capped.
        let low = openh264_bitrate(26, 1920, 1080, 30).parse::<u64>().unwrap();
        let high = openh264_bitrate(18, 1920, 1080, 30).parse::<u64>().unwrap();
        let max = openh264_bitrate(10, 3840, 2160, 120).parse::<u64>().unwrap();
        assert!(low < high && high < max && max <= 60_000_000);

        // libx264 keeps its CRF workflow.
        let x264 = Encoder::Cpu.args(18, Some((1920, 1080, 30)));
        assert_eq!(&x264[..2], ["-c:v", "libx264"]);
        assert!(x264.windows(2).any(|a| a == ["-crf", "18"]));
    }

    #[test]
    fn encode_rejects_unusable_frames() {
        let m = meta(2.0, 2.0);
        let encode = |frames: &[BufferedFrame]| {
            encode_putt_replay_mp4(frames, 30, PuttingReplayQuality::Low, &m)
        };
        let now = Instant::now();
        assert!(encode(&[]).is_err());
        assert!(encode(&[frame((1, 1), &[0; 3], now)]).is_err());
        assert!(encode(&[frame((2, 2), &[0; 12], now), frame((4, 2), &[0; 24], now)]).is_err());
        assert!(encode(&[frame((2, 2), &[0; 11], now)]).is_err());
    }

    /// Runs the real ffmpeg; skipped where it or any CPU H.264 encoder
    /// (OpenH264, libx264) is missing. The second size is one for the GPU, if
    /// there is any.
    #[test]
    fn encodes_camera_frames_to_mp4() {
        let Some(exe) = find_ffmpeg_for_host().and_then(|exe| cpu_encoder(&exe).map(|_| exe))
        else {
            eprintln!("skipped: no ffmpeg with libopenh264 or libx264");
            return;
        };
        for (w, h, fps) in [(641u32, 481u32, 30), (3840, 2160, 60)] {
            let picture = vec![90; (w * h * 3) as usize];
            let mut frames: Vec<BufferedFrame> = (0..8)
                .map(|_| frame((w, h), &picture, Instant::now()))
                .collect();
            // One that cannot be unpacked is bridged.
            frames[3] = frame((w, h), &[0; 5], Instant::now());
            let m = meta(w as f32, h as f32);
            let path = encode_putt_replay_mp4(&frames, fps, PuttingReplayQuality::High, &m);
            let path = path.expect("encode");
            let probe = ffmpeg(&exe).arg("-i").arg(&path).output().unwrap();
            let text = String::from_utf8_lossy(&probe.stderr).into_owned();
            let _ = std::fs::remove_file(&path);
            assert!(text.contains(&format!("{}x{}", w & !1, h & !1)), "{text}");
            assert!(text.contains(&format!("{fps} fps")), "{text}");
        }
    }
}
