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

/// The preference of a subtype at an equal frame rate: the uncompressed
/// formats first (colour before greyscale), MJPG last.
fn subtype_rank(subtype: Subtype) -> u8 {
    match subtype {
        Subtype::Rgb24 => 3,
        Subtype::Yuy2 => 2,
        Subtype::Grey => 1,
        Subtype::Mjpg => 0,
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
}
