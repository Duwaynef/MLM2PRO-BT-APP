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
/// The other half of the interval <-> rate conversion the camera settings
/// speak in: the graph path only ever converts the camera's periods into
/// rates, never the other way, so production code does not call it yet.
#[cfg_attr(not(test), allow(dead_code))]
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
/// MJPG, colour before greyscale.
#[must_use]
pub fn pick(modes: &[Mode], request: Request) -> Option<usize> {
    let usable = |m: &Mode| m.width > 0 && m.height > 0 && m.frame_interval > 0;
    let mut candidates: Vec<usize> = (0..modes.len()).filter(|i| usable(&modes[*i])).collect();
    if candidates.is_empty() {
        return None;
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
        (fps >= FAST_FPS, fps, subtype_rank(mode.subtype))
    };
    candidates.into_iter().max_by_key(rank)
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
        };
        assert_eq!(pick(&modes, request), Some(3));
        // The requested rate counts when it is offered.
        let request = Request {
            width: 800,
            height: 600,
            fps: 30,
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
}
