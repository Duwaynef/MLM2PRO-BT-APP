//! Picking the mode a DirectShow camera runs in.
//!
//! Platform-neutral on purpose: the modes are plain numbers, so the choice is
//! unit-tested on every OS. [`super::graph`] (Windows only) fills them in from
//! `IAMStreamConfig` and sets the winner on the capture pin.

use super::convert::Subtype;

/// A frame period in 100 ns units — what `VIDEOINFOHEADER::AvgTimePerFrame`
/// and `VIDEO_STREAM_CONFIG_CAPS` use.
pub type Interval = i64;

/// The 100 ns units of one second.
const HUNDRED_NS_PER_SECOND: i64 = 10_000_000;

/// One mode the camera's capture pin offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub subtype: Subtype,
    /// The frame period the mode asks for.
    pub frame_interval: Interval,
}

/// What the user asked for. `0` means automatic.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Request {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Which kind of format to prefer; see [`ranked`].
    pub format: crate::putting_tracker::CameraFormat,
}

/// The frame rate above which a putting camera is quick: the choice prefers
/// it when the camera offers it (the SV305 Pro's 120 fps, for one).
const FAST_FPS: u32 = 120;

/// The frame rate of a frame period, rounded to the nearest; `0` when the
/// period is not usable.
#[must_use]
pub fn interval_to_fps(interval: Interval) -> u32 {
    if interval <= 0 {
        0
    } else {
        // Rounded, so 83333 (120 fps to the nearest 100 ns) reads as 120 and
        // 166833 (the 59.94 fps of NTSC) reads as 60.
        let period = interval as u64;
        ((2 * HUNDRED_NS_PER_SECOND as u64 + period) / (2 * period)) as u32
    }
}

/// The frame period for a frame rate; `0` when the rate is not usable.
///
/// The other half of the interval <-> rate conversion; the range expansion
/// ([`expand_range`]) turns the ladder rates into periods with it.
#[must_use]
pub fn fps_to_interval(fps: u32) -> Interval {
    if fps == 0 {
        0
    } else {
        HUNDRED_NS_PER_SECOND / fps as i64
    }
}

/// Which of `modes` to run, as an index, or `None` when there is nothing
/// usable.
///
/// The requested size counts only when the camera offers it, and the requested
/// rate only when the camera offers it exactly — as in
/// [`super::super::capture::choose_mode`]. Among what is left the quick modes
/// (at least [`FAST_FPS`] frames per second) come first and the highest rate
/// within them wins; at an equal rate the uncompressed formats come before
/// MJPG, colour before greyscale; at an equal rate and format the larger
/// picture.
// The graph path uses `ranked` (it tries the next best mode on a refusal); `pick`
// is its first entry, kept for the tests and as the one-line answer.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn pick(modes: &[Mode], request: Request) -> Option<usize> {
    ranked(modes, request).first().copied()
}

/// Every usable mode of `modes` as an index, best first: [`pick`]'s order
/// (its winner is the first entry). The graph tries them in this order when
/// the camera refuses the best one.
#[must_use]
pub fn ranked(modes: &[Mode], request: Request) -> Vec<usize> {
    let usable = |m: &Mode| m.width > 0 && m.height > 0 && m.frame_interval > 0;
    let mut candidates: Vec<usize> = (0..modes.len()).filter(|i| usable(&modes[*i])).collect();
    if candidates.is_empty() {
        return candidates;
    }
    if request.width > 0 && request.height > 0 {
        let sized: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|i| modes[*i].width == request.width && modes[*i].height == request.height)
            .collect();
        if !sized.is_empty() {
            candidates = sized;
        }
    }
    // The chosen kind of format, when the camera has any; else nothing is lost.
    {
        use crate::putting_tracker::CameraFormat;
        let wanted = |i: &usize| match request.format {
            CameraFormat::Auto => true,
            CameraFormat::Mjpeg => modes[*i].subtype == Subtype::Mjpg,
            CameraFormat::Uncompressed => modes[*i].subtype != Subtype::Mjpg,
        };
        if candidates.iter().any(wanted) {
            candidates.retain(wanted);
        }
    }
    if request.fps == crate::putting_tracker::UNLIMITED_FPS {
        // The highest rate this size has, whatever the rate classes below say.
        let top = candidates
            .iter()
            .map(|i| interval_to_fps(modes[*i].frame_interval))
            .max();
        candidates.retain(|i| Some(interval_to_fps(modes[*i].frame_interval)) == top);
    } else if request.fps > 0 {
        let rated: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|i| interval_to_fps(modes[*i].frame_interval) == request.fps)
            .collect();
        if !rated.is_empty() {
            candidates = rated;
        }
    }
    let rank = |i: &usize| {
        let mode = modes[*i];
        let fps = interval_to_fps(mode.frame_interval);
        // The last key: at an equal rate and format the larger picture wins.
        let area = u64::from(mode.width) * u64::from(mode.height);
        (fps >= FAST_FPS, fps, subtype_rank(mode.subtype), area)
    };
    // Best first; at a fully equal rank the later entry in the list wins, as
    // `max_by_key` always chose it (reversed, then a stable sort).
    candidates.reverse();
    candidates.sort_by_key(|i| std::cmp::Reverse(rank(i)));
    candidates
}

/// Reorders `order` (from [`ranked`]) so that, among entries describing the
/// very same [`Mode`], one whose media type uses the plain `FORMAT_VideoInfo`
/// header comes before its `FORMAT_VideoInfo2` twin: [`ranked`] puts the later
/// list entry first and drivers list `VideoInfo2` after `VideoInfo`, but
/// `VideoInfo` is the header every graph filter accepts. `plain[i]` says whether
/// mode `i` is a `VideoInfo` one. Nothing else moves.
#[must_use]
pub fn prefer_plain_header(order: &[usize], modes: &[Mode], plain: &[bool]) -> Vec<usize> {
    let mut out = Vec::with_capacity(order.len());
    let mut placed = vec![false; order.len()];
    for pos in 0..order.len() {
        if placed[pos] {
            continue;
        }
        let i = order[pos];
        if !plain[i] {
            let twin = (pos + 1..order.len())
                .find(|&q| !placed[q] && plain[order[q]] && modes[order[q]] == modes[i]);
            if let Some(q) = twin {
                placed[q] = true;
                out.push(order[q]);
            }
        }
        placed[pos] = true;
        out.push(i);
    }
    out
}

/// Why a capability the camera reported did not become a usable mode.
/// There is no reason for the frame period: a period the driver does not
/// really report is accepted at the assumed 30 fps ([`effective_interval`]),
/// so no skip names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapSkip {
    /// The major type is not `MEDIATYPE_Video`.
    NotVideo,
    /// The FourCC is not a format the tracker decodes.
    UnknownFourCc,
    /// The media type carries no format block at all.
    NoFormat,
    /// The format block is not a readable `VIDEOINFOHEADER`/`2`.
    BadHeader,
    /// The size is zero or negative.
    ZeroSize,
}

impl CapSkip {
    /// The reason the log lines and the "no usable mode" error name it by.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::NotVideo => "not a video type",
            Self::UnknownFourCc => "unsupported format",
            Self::NoFormat => "no format block",
            Self::BadHeader => "unreadable header",
            Self::ZeroSize => "zero size",
        }
    }
}

/// One `GetStreamCaps` entry as plain numbers — platform-neutral, so the
/// formatting below is unit-tested on every OS. [`super::graph`] fills these
/// in from the driver's `AM_MEDIA_TYPE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfferedCap {
    /// The media type's subtype `data1`: the FourCC.
    pub fourcc: u32,
    /// `biWidth`; `0` when the header is not readable.
    pub width: i32,
    /// `biHeight`; `0` when the header is not readable.
    pub height: i32,
    /// `AvgTimePerFrame`; `None` when the header is not readable.
    pub interval: Option<i64>,
    /// Why the entry is not a usable mode; `None` when it was accepted.
    pub skip: Option<CapSkip>,
}

/// The size and frame-period limits of one `VIDEO_STREAM_CONFIG_CAPS` — the
/// range a driver offers when its media type carries no concrete size (the
/// SVBony camera's `VTCamera Video!` pin, whose RGB24 entries read `0x0`).
/// Plain numbers, so the expansion below is unit-tested on every OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeCaps {
    pub min_width: i32,
    pub min_height: i32,
    pub max_width: i32,
    pub max_height: i32,
    /// `OutputGranularityX/Y`: the steps between the minimum and the
    /// maximum size; `0` or `1` means any.
    pub granularity_x: i32,
    pub granularity_y: i32,
    /// The shortest period the driver supports: its highest frame rate.
    pub min_interval: Interval,
    /// The longest period: its lowest frame rate.
    pub max_interval: Interval,
}

/// The frame periods a driver's `[min_interval, max_interval]` range offers as
/// modes, longest period (lowest rate) first: the ladder rates 30, 60, 90 and
/// 120 that lie inside it, plus the stated maximum rate itself (80000 is
/// 125 fps) — never above it, never below the minimum. A range that states
/// nothing usable gives the assumed 30 fps alone.
#[must_use]
pub fn range_intervals(min_interval: Interval, max_interval: Interval) -> Vec<Interval> {
    let mut intervals: Vec<Interval> = Vec::new();
    if min_interval > 0 && max_interval >= min_interval {
        for fps in RATE_LADDER {
            let interval = fps_to_interval(fps);
            if interval >= min_interval && interval <= max_interval {
                intervals.push(interval);
            }
        }
        // The stated maximum itself, unless a ladder rate already is it.
        let top = interval_to_fps(min_interval);
        if !intervals.iter().any(|i| interval_to_fps(*i) == top) {
            intervals.push(min_interval);
        }
    } else {
        intervals.push(ASSUMED_INTERVAL);
    }
    intervals.sort_unstable_by(|a, b| b.cmp(a));
    intervals
}

/// The modes one capability becomes. A capability with a size and a real
/// frame period (`interval_known`) is that one mode, as the driver offers it.
/// One with a size but no period — the driver's header says 0 while its caps
/// state the range, as the SVBony camera does — becomes one mode per rate of
/// [`range_intervals`]. Without a usable range it stays the one assumed mode.
#[must_use]
pub fn modes_for_cap(base: Mode, interval_known: bool, caps: &RangeCaps) -> Vec<Mode> {
    if interval_known || !(caps.min_interval > 0 && caps.max_interval >= caps.min_interval) {
        return vec![base];
    }
    range_intervals(caps.min_interval, caps.max_interval)
        .into_iter()
        .map(|frame_interval| Mode {
            frame_interval,
            ..base
        })
        .collect()
}

/// The sizes a range is expanded into, smallest first (the stated maximum is
/// added when it is not on the ladder).
const SIZE_LADDER: [(u32, u32); 4] = [(320, 240), (640, 480), (1280, 720), (1920, 1080)];

/// The frame rates a range is expanded into besides its stated maximum.
const RATE_LADDER: [u32; 4] = [30, 60, 90, 120];

/// Concrete modes for a capability of `subtype` whose media type carries no
/// size: the ladder sizes inside `[min, max]` output size (honouring the
/// granularity) plus the stated maximum size, each at the ladder rates that lie
/// inside the driver's frame-period range plus the stated maximum rate itself —
/// never above it, never below the minimum. Empty when the range states no
/// maximum size. Smallest size first, then the lowest rate.
#[must_use]
pub fn expand_range(subtype: Subtype, caps: &RangeCaps) -> Vec<Mode> {
    if caps.max_width <= 0 || caps.max_height <= 0 {
        return Vec::new();
    }
    let (max_w, max_h) = (caps.max_width as u32, caps.max_height as u32);
    let (min_w, min_h) = (caps.min_width.max(0) as u32, caps.min_height.max(0) as u32);
    let on_grid = |value: u32, min: u32, step: i32| {
        step <= 1 || value >= min && (value - min).is_multiple_of(step as u32)
    };
    let mut sizes: Vec<(u32, u32)> = SIZE_LADDER
        .iter()
        .copied()
        .filter(|&(w, h)| {
            w >= min_w
                && h >= min_h
                && w <= max_w
                && h <= max_h
                && on_grid(w, min_w, caps.granularity_x)
                && on_grid(h, min_h, caps.granularity_y)
        })
        .collect();
    if !sizes.contains(&(max_w, max_h)) {
        sizes.push((max_w, max_h));
    }
    sizes.sort_by_key(|&(w, h)| u64::from(w) * u64::from(h));

    let intervals = range_intervals(caps.min_interval, caps.max_interval);

    sizes
        .iter()
        .flat_map(|&(width, height)| {
            intervals.iter().map(move |&frame_interval| Mode {
                width,
                height,
                subtype,
                frame_interval,
            })
        })
        .collect()
}

/// Puts expanded modes in the order the choice should see them: smallest size
/// first, so that at an equal rate and format the largest picture — the
/// later entry — wins. Stable, so the rate order within a size stays.
pub fn order_expanded<T>(items: &mut [(Mode, T)]) {
    items.sort_by_key(|(mode, _)| u64::from(mode.width) * u64::from(mode.height));
}

/// The size in bytes of one frame of `subtype` at `width` x `height`, for the
/// `biSizeImage` of an expanded mode's header; `0` for compressed formats.
#[must_use]
pub fn image_size(subtype: Subtype, width: u32, height: u32) -> u32 {
    let (w, h) = (u64::from(width), u64::from(height));
    let bytes = match subtype {
        // Rows are padded up to 4 bytes.
        Subtype::Rgb24 => ((w * 3 + 3) & !3) * h,
        Subtype::Rgb32 => w * 4 * h,
        Subtype::Yuy2 | Subtype::Uyvy | Subtype::Y16 => w * 2 * h,
        Subtype::Grey => w * h,
        Subtype::Nv12 | Subtype::I420 | Subtype::Yv12 => w * h * 3 / 2,
        Subtype::Mjpg => 0,
    };
    u32::try_from(bytes).unwrap_or(0)
}

/// A FourCC as text: its four bytes when they are printable ASCII (the
/// `MJPG`, `I420` form), else its hex.
#[must_use]
pub fn fourcc_text(fourcc: u32) -> String {
    let bytes = fourcc.to_le_bytes();
    if bytes.iter().all(u8::is_ascii_graphic) {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        format!("0x{fourcc:08X}")
    }
}

/// One entry of the offered list, short: the format, the size when known,
/// the frame period when known, and why the entry is not usable.
#[must_use]
pub fn cap_entry_text(cap: &OfferedCap) -> String {
    let mut text = fourcc_text(cap.fourcc);
    if cap.width > 0 && cap.height > 0 {
        text.push_str(&format!(" {}x{}", cap.width, cap.height));
    }
    if let Some(interval) = cap.interval {
        text.push_str(&format!(" @interval {interval}"));
    }
    if let Some(skip) = cap.skip {
        text.push_str(&format!(" [{}]", skip.label()));
    }
    text
}

/// The offered list in the "no usable mode" error: at most
/// [`MAX_LISTED_ENTRIES`] entries, so the message stays short enough for the
/// tester's screenshot and the log.
const MAX_LISTED_ENTRIES: usize = 8;

/// `{name} offers no usable mode (...)`: what the camera reported and why
/// none of it is usable. `caps` holds every capability the driver described,
/// accepted or not.
#[must_use]
pub fn describe_no_mode(name: &str, caps: &[OfferedCap]) -> String {
    if caps.is_empty() {
        return format!("{name} offers no usable mode (no capability the app can describe)");
    }
    let listed: Vec<String> = caps
        .iter()
        .take(MAX_LISTED_ENTRIES)
        .map(cap_entry_text)
        .collect();
    let more = caps.len() - listed.len();
    let mut text = format!(
        "{name} offers no usable mode ({} capabilities: {}",
        caps.len(),
        listed.join(", ")
    );
    if more > 0 {
        text.push_str(&format!(", +{more} more"));
    }
    text.push(')');
    text
}

/// The preference of a subtype at an equal frame rate: the long-standing
/// order first (RGB24, YUY2, greyscale, MJPG, unchanged for cameras that only
/// offer those), then the formats added later, which only win when the camera
/// offers nothing else at that size and rate: UYVY, NV12, I420, YV12, RGB32,
/// Y16.
fn subtype_rank(subtype: Subtype) -> u8 {
    match subtype {
        Subtype::Rgb24 => 9,
        Subtype::Yuy2 => 8,
        Subtype::Grey => 7,
        Subtype::Mjpg => 6,
        Subtype::Uyvy => 5,
        Subtype::Nv12 => 4,
        Subtype::I420 => 3,
        Subtype::Yv12 => 2,
        Subtype::Rgb32 => 1,
        Subtype::Y16 => 0,
    }
}

/// The frame period assumed when a driver reports none (`AvgTimePerFrame`
/// `<= 0`) or an absurd one: 30 fps.
pub const ASSUMED_INTERVAL: Interval = HUNDRED_NS_PER_SECOND / 30;

/// The longest believable frame period: 10 s.
const MAX_INTERVAL: Interval = 10 * HUNDRED_NS_PER_SECOND;

/// Whether a driver's frame period is a real one.
#[must_use]
pub fn interval_is_known(interval: Interval) -> bool {
    interval > 0 && interval <= MAX_INTERVAL
}

/// The period to use for a mode: the driver's when real, else
/// [`ASSUMED_INTERVAL`] (30 fps), so the camera is still usable.
#[must_use]
pub fn effective_interval(interval: Interval) -> Interval {
    if interval_is_known(interval) {
        interval
    } else {
        ASSUMED_INTERVAL
    }
}

/// The frame-period part of a capability's log line: the driver's own number,
/// or — when the driver's is not a real one — what was assumed instead, so the
/// log says why an unknown-interval mode was accepted rather than skipped.
#[must_use]
pub fn interval_log_text(interval: Option<Interval>) -> String {
    match interval {
        None => "interval unknown".to_string(),
        Some(i) if !interval_is_known(i) => {
            format!("interval {i} unknown, assumed 30 fps")
        }
        Some(i) => format!("interval {i}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32, subtype: Subtype, fps: u32) -> Mode {
        Mode {
            width,
            height,
            subtype,
            frame_interval: fps_to_interval(fps),
        }
    }

    #[test]
    fn intervals_and_rates_convert() {
        assert_eq!(interval_to_fps(fps_to_interval(120)), 120);
        assert_eq!(interval_to_fps(fps_to_interval(30)), 30);
        assert_eq!(interval_to_fps(fps_to_interval(240)), 240);
        // The drivers report 120 fps as 83333 (10 Me6 / 120, truncated) and
        // 59.94 as 166833; both must read back as whole rates.
        assert_eq!(interval_to_fps(83_333), 120);
        assert_eq!(interval_to_fps(166_833), 60);
        assert_eq!(fps_to_interval(120), 83_333);
        // Unusable periods and rates.
        assert_eq!(interval_to_fps(0), 0);
        assert_eq!(interval_to_fps(-5), 0);
        assert_eq!(fps_to_interval(0), 0);
    }

    #[test]
    fn unlimited_picks_the_highest_rate_at_the_size() {
        let modes = [
            mode(1920, 1080, Subtype::Mjpg, 60),
            mode(1920, 1080, Subtype::Mjpg, 30),
            mode(1920, 1080, Subtype::Yuy2, 5),
            mode(640, 480, Subtype::Mjpg, 240),
        ];
        let request = Request {
            width: 1920,
            height: 1080,
            fps: crate::putting_tracker::UNLIMITED_FPS,
            ..Request::default()
        };
        assert_eq!(pick(&modes, request), Some(0));
        let any = Request {
            width: 0,
            height: 0,
            ..request
        };
        assert_eq!(pick(&modes, any), Some(3));
    }

    /// The SV305 Pro's case: 800x600 offered at several rates — the quick
    /// mode wins, and at an equal rate the uncompressed one beats MJPG.
    #[test]
    fn the_quick_mode_at_the_requested_size_wins() {
        let modes = [
            mode(800, 600, Subtype::Yuy2, 10),
            mode(800, 600, Subtype::Mjpg, 30),
            mode(800, 600, Subtype::Mjpg, 120),
            mode(800, 600, Subtype::Yuy2, 120),
            mode(1920, 1080, Subtype::Mjpg, 60),
        ];
        // Automatic: the 800x600 pair at 120 is the quick ones; YUY2 beats
        // MJPG at the equal rate, and 120 beats 60.
        assert_eq!(pick(&modes, Request::default()), Some(3));
        // The requested size keeps the choice inside 800x600.
        let request = Request {
            width: 800,
            height: 600,
            fps: 0,
            ..Request::default()
        };
        assert_eq!(pick(&modes, request), Some(3));
        // The requested rate counts when it is offered.
        let request = Request {
            width: 800,
            height: 600,
            fps: 30,
            ..Request::default()
        };
        assert_eq!(pick(&modes, request), Some(1));
    }

    #[test]
    fn quick_modes_come_before_slow_ones() {
        // Nothing reaches 120: the highest rate wins, size aside.
        let modes = [
            mode(640, 480, Subtype::Mjpg, 60),
            mode(1280, 720, Subtype::Yuy2, 30),
            mode(800, 600, Subtype::Mjpg, 119),
        ];
        assert_eq!(pick(&modes, Request::default()), Some(2));
        // With a 120 mode present, it wins over the 60 even at a smaller size.
        let modes = [
            mode(640, 480, Subtype::Mjpg, 60),
            mode(640, 480, Subtype::Yuy2, 120),
            mode(1920, 1080, Subtype::Mjpg, 30),
        ];
        assert_eq!(pick(&modes, Request::default()), Some(1));
    }

    #[test]
    fn uncompressed_beats_mjpg_only_at_an_equal_rate() {
        let modes = [
            mode(800, 600, Subtype::Mjpg, 120),
            mode(800, 600, Subtype::Yuy2, 60),
        ];
        // 120 MJPG beats 60 YUY2: the rate comes first.
        assert_eq!(pick(&modes, Request::default()), Some(0));
        let modes = [
            mode(800, 600, Subtype::Mjpg, 60),
            mode(800, 600, Subtype::Grey, 60),
            mode(800, 600, Subtype::Rgb24, 60),
        ];
        // All at 60: RGB24 > YUY2 > greyscale > MJPG.
        assert_eq!(pick(&modes, Request::default()), Some(2));
    }

    #[test]
    fn a_requested_size_or_rate_the_camera_lacks_counts_as_automatic() {
        let modes = [mode(640, 480, Subtype::Mjpg, 30)];
        // Neither 800x600 nor 120 fps is offered: the 640x480@30 still goes.
        let request = Request {
            width: 800,
            height: 600,
            fps: 120,
            ..Request::default()
        };
        assert_eq!(pick(&modes, request), Some(0));
    }

    #[test]
    fn unknown_frame_periods_assume_30_fps() {
        assert_eq!(interval_to_fps(effective_interval(0)), 30);
        assert_eq!(interval_to_fps(effective_interval(-5)), 30);
        assert_eq!(interval_to_fps(effective_interval(i64::MAX)), 30);
        assert_eq!(effective_interval(83_333), 83_333);
        // The log line says what was assumed, so an unknown-interval mode
        // reads as accepted at 30 fps instead of a skip.
        assert_eq!(interval_log_text(None), "interval unknown");
        assert_eq!(interval_log_text(Some(83_333)), "interval 83333");
        assert_eq!(
            interval_log_text(Some(0)),
            "interval 0 unknown, assumed 30 fps"
        );
        assert_eq!(
            interval_log_text(Some(i64::MAX)),
            format!("interval {} unknown, assumed 30 fps", i64::MAX)
        );
        assert!(!interval_is_known(0));
        assert!(interval_is_known(333_333));
    }

    #[test]
    fn older_formats_keep_their_order_and_new_ones_come_after() {
        let modes = [
            mode(640, 480, Subtype::Nv12, 30),
            mode(640, 480, Subtype::Uyvy, 30),
            mode(640, 480, Subtype::Mjpg, 30),
        ];
        assert_eq!(pick(&modes, Request::default()), Some(2));
        assert_eq!(pick(&modes[..2], Request::default()), Some(1));
        let modes = [
            mode(640, 480, Subtype::I420, 30),
            mode(640, 480, Subtype::Yuy2, 30),
        ];
        assert_eq!(pick(&modes, Request::default()), Some(1));
    }

    #[test]
    fn unusable_modes_are_skipped() {
        let modes = [
            Mode {
                width: 0,
                height: 0,
                subtype: Subtype::Mjpg,
                frame_interval: 0,
            },
            Mode {
                width: 640,
                height: 480,
                subtype: Subtype::Mjpg,
                frame_interval: 0, // no rate: unusable
            },
            mode(640, 480, Subtype::Mjpg, 30),
        ];
        assert_eq!(pick(&modes, Request::default()), Some(2));
        assert_eq!(pick(&modes[..2], Request::default()), None);
        assert_eq!(pick(&[], Request::default()), None);
    }

    fn cap(
        fourcc: u32,
        width: i32,
        height: i32,
        interval: Option<i64>,
        skip: Option<CapSkip>,
    ) -> OfferedCap {
        OfferedCap {
            fourcc,
            width,
            height,
            interval,
            skip,
        }
    }

    /// `MJPG` = 0x47504a4d, `I420` = 0x30323449, `UYVY` = 0x59565955, all
    /// printable FourCCs.
    #[test]
    fn fourcc_text_reads_printable_ones_and_falls_back_to_hex() {
        assert_eq!(fourcc_text(0x4750_4a4d), "MJPG");
        assert_eq!(fourcc_text(0x3032_3449), "I420");
        assert_eq!(fourcc_text(0x5956_5955), "UYVY");
        // RGB24's data1 is not printable ASCII.
        assert_eq!(fourcc_text(0xe436_eb7d), "0xE436EB7D");
    }

    #[test]
    fn the_entry_text_names_format_size_period_and_reason() {
        // A FourCC the tracker does not decode, with a readable header.
        assert_eq!(
            cap_entry_text(&cap(
                0x3032_3449,
                640,
                480,
                Some(333_333),
                Some(CapSkip::UnknownFourCc)
            )),
            "I420 640x480 @interval 333333 [unsupported format]"
        );
        // No format block at all: no size, no period.
        assert_eq!(
            cap_entry_text(&cap(0x0011_2233, 0, 0, None, Some(CapSkip::NoFormat))),
            "0x00112233 [no format block]"
        );
        // Accepted: no reason.
        assert_eq!(
            cap_entry_text(&cap(0x4750_4a4d, 1280, 720, Some(166_833), None)),
            "MJPG 1280x720 @interval 166833"
        );
    }

    #[test]
    fn the_no_mode_error_lists_what_the_camera_offered() {
        let caps = [
            cap(
                0x3032_3449,
                640,
                480,
                Some(333_333),
                Some(CapSkip::UnknownFourCc),
            ),
            cap(
                0x5956_5955,
                1280,
                720,
                Some(333_333),
                Some(CapSkip::UnknownFourCc),
            ),
            cap(0x4750_4a4d, 800, 600, Some(0), Some(CapSkip::ZeroSize)),
        ];
        assert_eq!(
            describe_no_mode("CK00000001", &caps),
            "CK00000001 offers no usable mode (3 capabilities: \
             I420 640x480 @interval 333333 [unsupported format], \
             UYVY 1280x720 @interval 333333 [unsupported format], \
             MJPG 800x600 @interval 0 [zero size])"
        );
    }

    #[test]
    fn the_no_mode_error_caps_the_list() {
        let caps: Vec<OfferedCap> = (0..10)
            .map(|_| {
                cap(
                    0x4750_4a4d,
                    640,
                    480,
                    Some(333_333),
                    Some(CapSkip::ZeroSize),
                )
            })
            .collect();
        let text = describe_no_mode("Cam", &caps);
        assert!(text.starts_with("Cam offers no usable mode (10 capabilities: "));
        assert!(text.ends_with(", +2 more)"));
        assert_eq!(text.matches("MJPG 640x480").count(), 8);
    }

    #[test]
    fn the_no_mode_error_without_describable_capabilities() {
        assert_eq!(
            describe_no_mode("Cam", &[]),
            "Cam offers no usable mode (no capability the app can describe)"
        );
    }

    /// The SVBony camera's offer: two RGB24 ranges with no size in the media
    /// type, periods from 1 fps (10^7) to 125 fps (80000).
    const RGB24: Subtype = Subtype::Rgb24;

    fn svbony_ranges() -> Vec<Mode> {
        let range = |max_width, max_height| RangeCaps {
            min_width: 0,
            min_height: 0,
            max_width,
            max_height,
            granularity_x: 0,
            granularity_y: 0,
            min_interval: 80_000,
            max_interval: 10_000_000,
        };
        let mut items: Vec<(Mode, ())> = [range(1920, 1080), range(320, 240)]
            .iter()
            .flat_map(|caps| expand_range(RGB24, caps))
            .map(|m| (m, ()))
            .collect();
        order_expanded(&mut items);
        items.into_iter().map(|(m, ())| m).collect()
    }

    #[test]
    fn a_size_less_range_expands_and_the_biggest_fastest_mode_wins() {
        let modes = svbony_ranges();
        assert!(!modes.is_empty());
        let index = pick(&modes, Request::default()).expect("a mode is usable");
        let winner = modes[index];
        assert_eq!((winner.width, winner.height), (1920, 1080));
        assert_eq!(interval_to_fps(winner.frame_interval), 125);
        assert_eq!(winner.subtype, RGB24);
        assert_eq!(winner.frame_interval, 80_000);
        // The ranked list starts with that winner.
        assert_eq!(ranked(&modes, Request::default())[0], index);
    }

    #[test]
    fn a_requested_size_and_rate_narrow_the_expanded_modes() {
        let modes = svbony_ranges();
        let asked = Request {
            width: 640,
            height: 480,
            fps: 60,
            ..Request::default()
        };
        let m = modes[pick(&modes, asked).unwrap()];
        assert_eq!((m.width, m.height), (640, 480));
        assert_eq!(interval_to_fps(m.frame_interval), 60);
        // A size the range does not offer narrows nothing (never empties).
        let odd = Request {
            width: 1000,
            height: 700,
            fps: 0,
            ..Request::default()
        };
        let m = modes[pick(&modes, odd).unwrap()];
        assert_eq!((m.width, m.height), (1920, 1080));
    }

    #[test]
    fn a_camera_with_concrete_sizes_is_unchanged() {
        let modes = [
            mode(640, 480, Subtype::Yuy2, 30),
            mode(1280, 720, Subtype::Yuy2, 60),
            mode(1280, 720, Subtype::Mjpg, 60),
        ];
        let index = pick(&modes, Request::default()).unwrap();
        assert_eq!(index, 1, "YUY2 beats MJPG at an equal rate, as before");
        assert_eq!(ranked(&modes, Request::default()), vec![1, 2, 0]);
        // The ranked list keeps the tie rule of `max_by_key`: the later entry.
        let tie = [
            mode(640, 480, Subtype::Yuy2, 30),
            mode(1280, 720, Subtype::Yuy2, 30),
        ];
        assert_eq!(pick(&tie, Request::default()), Some(1));
    }

    #[test]
    fn expanded_rates_stay_inside_the_stated_range() {
        let caps = RangeCaps {
            min_width: 0,
            min_height: 0,
            max_width: 1920,
            max_height: 1080,
            granularity_x: 0,
            granularity_y: 0,
            // 40 fps down to 20 fps.
            min_interval: 250_000,
            max_interval: 500_000,
        };
        let modes = expand_range(RGB24, &caps);
        assert!(!modes.is_empty());
        for m in &modes {
            assert!(m.frame_interval >= 250_000 && m.frame_interval <= 500_000);
            let fps = interval_to_fps(m.frame_interval);
            assert!((20..=40).contains(&fps), "{fps}");
        }
        // The ladder's 30 and the stated maximum 40, never 60.
        let fps: Vec<u32> = modes
            .iter()
            .filter(|m| (m.width, m.height) == (320, 240))
            .map(|m| interval_to_fps(m.frame_interval))
            .collect();
        assert_eq!(fps, vec![30, 40]);
        // The 125 fps range: ladder rates plus 125, nothing above it.
        let fast = svbony_ranges();
        let rates: Vec<u32> = fast
            .iter()
            .filter(|m| (m.width, m.height) == (1920, 1080))
            .map(|m| interval_to_fps(m.frame_interval))
            .collect();
        assert_eq!(rates, vec![30, 60, 90, 120, 125]);
    }

    #[test]
    fn sizes_honour_the_minimum_the_maximum_and_the_granularity() {
        let caps = RangeCaps {
            min_width: 640,
            min_height: 480,
            max_width: 1600,
            max_height: 900,
            granularity_x: 160,
            granularity_y: 0,
            min_interval: 333_333,
            max_interval: 333_333,
        };
        let sizes: Vec<(u32, u32)> = expand_range(Subtype::Yuy2, &caps)
            .iter()
            .map(|m| (m.width, m.height))
            .collect();
        // 640x480 is the minimum (on the 160 grid); 1280x720 lies on it;
        // 1600x900 is the stated maximum, off the ladder, added as it is.
        assert_eq!(sizes, vec![(640, 480), (1280, 720), (1600, 900)]);
        // No stated maximum size: nothing to expand.
        let none = RangeCaps {
            max_width: 0,
            ..caps
        };
        assert!(expand_range(RGB24, &none).is_empty());
    }

    #[test]
    fn expanded_frames_have_their_image_size() {
        assert_eq!(image_size(Subtype::Rgb24, 321, 2), 964 * 2);
        assert_eq!(image_size(Subtype::Yuy2, 640, 480), 640 * 480 * 2);
        assert_eq!(image_size(Subtype::Nv12, 640, 480), 640 * 480 * 3 / 2);
        assert_eq!(image_size(Subtype::Mjpg, 640, 480), 0);
    }

    /// The tester's exact offer (preview 16 log): two RGB24 capabilities, 1920x1080
    /// and 320x240, each with a frame period of 0 in the header and the caps
    /// stating periods 80000..10000000 (125..1 fps).
    fn svbony_modes() -> Vec<Mode> {
        let caps = RangeCaps {
            min_width: 0,
            min_height: 0,
            max_width: 1920,
            max_height: 1080,
            granularity_x: 0,
            granularity_y: 0,
            min_interval: 80_000,
            max_interval: 10_000_000,
        };
        [(1920, 1080), (320, 240)]
            .iter()
            .flat_map(|&(width, height)| {
                let base = Mode {
                    width,
                    height,
                    subtype: RGB24,
                    frame_interval: effective_interval(0),
                };
                modes_for_cap(base, false, &caps)
            })
            .collect()
    }

    #[test]
    fn an_unknown_period_takes_its_rates_from_the_caps_range() {
        let modes = svbony_modes();
        let index = pick(&modes, Request::default()).expect("usable");
        let winner = modes[index];
        assert_eq!((winner.width, winner.height), (1920, 1080));
        assert_eq!(interval_to_fps(winner.frame_interval), 125);
        assert_eq!(winner.frame_interval, 80_000);
        assert_eq!(winner.subtype, RGB24);
        // The small mode is still offered, at every rate of the range.
        let small: Vec<u32> = modes
            .iter()
            .filter(|m| (m.width, m.height) == (320, 240))
            .map(|m| interval_to_fps(m.frame_interval))
            .collect();
        assert_eq!(small, vec![30, 60, 90, 120, 125]);
        // Never above the stated maximum.
        assert!(modes.iter().all(|m| m.frame_interval >= 80_000));
    }

    #[test]
    fn requests_narrow_the_rate_modes_on_exact_matches_only() {
        let modes = svbony_modes();
        let by = |request| modes[pick(&modes, request).unwrap()];
        let sixty = by(Request {
            fps: 60,
            ..Request::default()
        });
        assert_eq!(interval_to_fps(sixty.frame_interval), 60);
        assert_eq!(
            (sixty.width, sixty.height),
            (1920, 1080),
            "the larger on a tie"
        );
        let small = by(Request {
            width: 320,
            height: 240,
            fps: 0,
            ..Request::default()
        });
        assert_eq!((small.width, small.height), (320, 240));
        assert_eq!(interval_to_fps(small.frame_interval), 125);
        // 640x480 is not offered: no narrowing, the best mode stays.
        let other = by(Request {
            width: 640,
            height: 480,
            fps: 0,
            ..Request::default()
        });
        assert_eq!((other.width, other.height), (1920, 1080));
        // A rate that is not offered narrows nothing either.
        let odd = by(Request {
            fps: 77,
            ..Request::default()
        });
        assert_eq!(interval_to_fps(odd.frame_interval), 125);
    }

    #[test]
    fn a_known_period_or_a_useless_range_leaves_the_mode_alone() {
        let caps = RangeCaps {
            min_width: 0,
            min_height: 0,
            max_width: 0,
            max_height: 0,
            granularity_x: 0,
            granularity_y: 0,
            min_interval: 80_000,
            max_interval: 10_000_000,
        };
        let known = mode(1280, 720, Subtype::Yuy2, 60);
        assert_eq!(modes_for_cap(known, true, &caps), vec![known]);
        let unknown = Mode {
            frame_interval: ASSUMED_INTERVAL,
            ..known
        };
        let empty = RangeCaps {
            min_interval: 0,
            max_interval: 0,
            ..caps
        };
        assert_eq!(modes_for_cap(unknown, false, &empty), vec![unknown]);
    }

    #[test]
    fn at_an_equal_rate_and_format_the_larger_picture_wins() {
        // The old rule took the last of an equal rank, which was the smaller
        // picture when the driver listed the large one first.
        let modes = [
            mode(1920, 1080, Subtype::Rgb24, 30),
            mode(320, 240, Subtype::Rgb24, 30),
        ];
        assert_eq!(pick(&modes, Request::default()), Some(0));
        // Listed the other way round the winner is the same.
        let flipped = [modes[1], modes[0]];
        assert_eq!(pick(&flipped, Request::default()), Some(1));
        // A faster or better-format mode still beats a larger one.
        let faster = [
            mode(1920, 1080, Subtype::Rgb24, 30),
            mode(640, 480, Subtype::Rgb24, 60),
        ];
        assert_eq!(pick(&faster, Request::default()), Some(1));
    }

    #[test]
    fn a_plain_header_twin_goes_before_its_videoinfo2_entry() {
        let m = |interval| Mode {
            width: 1280,
            height: 720,
            subtype: Subtype::of_fourcc(u32::from_le_bytes(*b"MJPG")).unwrap(),
            frame_interval: interval,
        };
        // Entries 0 (VideoInfo) and 1 (VideoInfo2) are the same mode; 2 differs.
        let modes = [m(83_333), m(83_333), m(166_666)];
        let plain = [true, false, true];
        let order = ranked(&modes, Request::default());
        assert_eq!(order[0], 1, "the later entry wins the plain tie-break");
        let fixed = prefer_plain_header(&order, &modes, &plain);
        assert_eq!(fixed, [0, 1, 2]);
        // Already plain first: unchanged.
        assert_eq!(prefer_plain_header(&[0, 1, 2], &modes, &plain), [0, 1, 2]);
    }

    #[test]
    fn the_chosen_format_kind_filters_and_falls_back() {
        use crate::putting_tracker::CameraFormat;
        let modes = [
            mode(1280, 720, Subtype::Mjpg, 120),
            mode(1280, 720, Subtype::Yuy2, 30),
        ];
        let by = |format| {
            pick(
                &modes,
                Request {
                    format,
                    ..Request::default()
                },
            )
        };
        assert_eq!(by(CameraFormat::Auto), Some(0));
        assert_eq!(by(CameraFormat::Mjpeg), Some(0));
        assert_eq!(by(CameraFormat::Uncompressed), Some(1));
        // Nothing of the kind: the other kind still runs.
        let only_raw = [mode(640, 480, Subtype::Yuy2, 30)];
        let only_mjpg = [mode(640, 480, Subtype::Mjpg, 30)];
        let ask = |modes: &[Mode], format| {
            pick(
                modes,
                Request {
                    format,
                    ..Request::default()
                },
            )
        };
        assert_eq!(ask(&only_raw, CameraFormat::Mjpeg), Some(0));
        assert_eq!(ask(&only_mjpg, CameraFormat::Uncompressed), Some(0));
    }
}
