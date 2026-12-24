//! Settings only the Razer Kiyo Pro Ultra (USB 1532:0e08) has: 8-byte commands
//! for its UVC extension unit. Razer does not document them. They were captured
//! by owners, see <https://github.com/soyersoyer/cameractrls/issues/19> and
//! <https://github.com/f0ns/kiyo-control>; HDR, its room, the picture quality,
//! focus lighting, lens correction and Save come from Synapse captures of
//! 2026-12-23. Never send guessed ones.
//!
//! The camera cannot tell the current values.

use super::{CameraControl, ControlKind, ControlValues, AUTO_EXPOSURE, EXPOSURE_MANUAL};

pub const USB_ID: &str = "1532:0e08";
pub const NAME: &str = "Razer Kiyo Pro Ultra";
/// Extension unit 23e49ed0-1178-4f31-ae52-d2fb8a8d3b48 as in the USB descriptor.
pub const UNIT_GUID: [u8; 16] = [
    0xD0, 0x9E, 0xE4, 0x23, 0x78, 0x11, 0x31, 0x4F, 0xAE, 0x52, 0xD2, 0xFB, 0x8A, 0x8D, 0x3B, 0x48,
];
pub const COMMAND_SELECTOR: u8 = 1;

pub type Command = [u8; 8];

/// What Synapse sends for its Save button, its only command. A replug test
/// (2026-12-23) showed the saved settings come back with nothing sent.
pub const SAVE: Command = [0xC0, 0x03, 0xA8, 0, 0, 0, 0, 0];

/// Standard controls this camera must not be asked about: the exposure time made
/// it hang until it was replugged. Razer's shutter and ISO replace both.
pub const UNSAFE_STANDARD: [&str; 2] = ["exposure_time_absolute", "gain"];

const HDR: &str = "kiyo_ultra_hdr";
const HDR_ROOM: &str = "kiyo_ultra_hdr_room";
const QUALITY_MODE: &str = "kiyo_ultra_quality_mode";
const QUALITY: &str = "kiyo_ultra_quality";
/// [`QUALITY_MODE`] values: the mode byte of Synapse's command, 0 for manual.
const QUALITY_MANUAL: i64 = 0;
const QUALITY_PERFORMANCE: i64 = 5;
const QUALITY_BEST: i64 = 7;
/// Synapse's manual quality range, its lowest and highest.
const QUALITY_MIN: i64 = 10;
const QUALITY_MAX: i64 = 90;
/// Settings the camera only uses from the next start of its stream (measured
/// 2026-12-23: sent while it streams, they change nothing until then; HDR also
/// froze the automatic exposure once), so the stream is restarted after them.
pub const RESTARTS_STREAM: [&str; 5] = [HDR, HDR_ROOM, QUALITY_MODE, QUALITY, LENS_CORRECTION];
/// Switches that decide whether [`HDR_ROOM`] and [`QUALITY`] apply. They are in
/// `MODE_SWITCHES`, so that saved values are applied after them.
#[cfg(test)]
const SWITCHES: [&str; 2] = [HDR, QUALITY_MODE];

const SHUTTER: &str = "kiyo_ultra_shutter";
const ISO: &str = "kiyo_ultra_iso";
const METERING: &str = "kiyo_ultra_metering";
const COMPENSATION: &str = "kiyo_ultra_compensation";
const NOISE_3D: &str = "kiyo_ultra_noise_3d";
const NOISE_2D: &str = "kiyo_ultra_noise_2d";
const MIRROR: &str = "kiyo_ultra_mirror";
const FOCUS_MODE: &str = "kiyo_ultra_focus_mode";
const FOCUS_LIGHTING: &str = "kiyo_ultra_focus_lighting";
const TRACKING: &str = "kiyo_ultra_focus_tracking";
const LENS_CORRECTION: &str = "kiyo_ultra_lens_correction";

const METERING_FACE: i64 = 5;
/// Shutter speeds Synapse offers that suit video, as fractions of a second.
const SHUTTER_SPEEDS: [i64; 12] = [30, 60, 100, 120, 160, 200, 250, 320, 500, 800, 1000, 2000];

/// Sent only with manual exposure, again whenever that is switched on.
pub const MANUAL_ONLY: [&str; 2] = [ISO, SHUTTER];

fn menu(items: &[(i64, &str)]) -> ControlKind {
    let item = |(value, label): &(i64, &str)| (*value, label.to_string());
    ControlKind::Menu(items.iter().map(item).collect())
}

/// The controls, with what was sent so far as their values.
pub fn controls(sent: &ControlValues, manual_exposure: bool) -> Vec<CameraControl> {
    let off_on = || menu(&[(0, "Off"), (1, "On")]);
    let control = |key: &str, label: &str, kind, default, active, hover| CameraControl {
        key: key.to_string(),
        label: label.to_string(),
        hover,
        kind,
        default,
        value: sent.get(key).copied(),
        active,
        model_only: true,
    };
    let speeds = SHUTTER_SPEEDS.map(|s| (1_000_000 / s, format!("1/{s} s")));
    let isos = (1..=7).map(|i| (i, format!("ISO {}", 50 << i)));
    let hdr_on = sent.get(HDR) == Some(&1);
    let quality_manual = sent.get(QUALITY_MODE) == Some(&QUALITY_MANUAL);
    vec![
        control(
            HDR,
            "HDR",
            off_on(),
            None,
            true,
            "Razer's HDR: brightens shadows and keeps bright areas. Limits the camera to \
             30 fps. The picture restarts to apply it.",
        ),
        control(
            HDR_ROOM,
            "HDR Lighting",
            menu(&[(0, "Dark Room"), (1, "Light Room")]),
            Some(0),
            hdr_on,
            "Needs HDR on. The kind of room the camera is in. The picture restarts to \
             apply it.",
        ),
        control(
            QUALITY_MODE,
            "Picture Quality",
            menu(&[
                (QUALITY_PERFORMANCE, "Automatic: Performance"),
                (QUALITY_BEST, "Automatic: Quality"),
                (QUALITY_MANUAL, "Manual"),
            ]),
            None,
            true,
            "How much the camera compresses each frame. The automatic modes differ only at \
             4K, where Quality compresses less; at 1080p both settle near manual 80 a few \
             seconds after the picture starts. The picture restarts to apply it.",
        ),
        control(
            QUALITY,
            "Quality Level",
            ControlKind::Slider {
                min: QUALITY_MIN,
                max: QUALITY_MAX,
                step: 1,
            },
            Some(QUALITY_MAX),
            quality_manual,
            "Needs manual picture quality. Higher keeps the ball's edges sharper. The \
             picture restarts to apply it.",
        ),
        control(
            SHUTTER,
            "Shutter Speed",
            ControlKind::Menu(speeds.to_vec()),
            None,
            manual_exposure,
            "Needs manual exposure. Faster blurs a rolling ball less, but needs more light. \
             A speed slower than one frame does nothing: at 60 fps, 1/30 s acts like 1/60 s.",
        ),
        control(
            ISO,
            "ISO",
            ControlKind::Menu(isos.collect()),
            None,
            manual_exposure,
            "Needs manual exposure. Higher is brighter and grainier.",
        ),
        control(
            METERING,
            "Metering",
            menu(&[(0, "Average"), (1, "Center"), (METERING_FACE, "Face")]),
            Some(0),
            !manual_exposure,
            "Part of the picture that automatic exposure looks at",
        ),
        control(
            COMPENSATION,
            "Compensation",
            ControlKind::Slider {
                min: if sent.get(METERING) == Some(&METERING_FACE) {
                    -10
                } else {
                    -30
                },
                max: 30,
                step: 2,
            },
            Some(0),
            !manual_exposure,
            "Makes automatic exposure brighter or darker",
        ),
        control(
            NOISE_3D,
            "3D Noise Reduction",
            off_on(),
            None,
            true,
            "Less grain, but fast motion may smear",
        ),
        control(NOISE_2D, "2D Noise Reduction", off_on(), None, true, ""),
        control(
            MIRROR,
            "Mirror Picture",
            off_on(),
            Some(0),
            true,
            "Swaps left and right. Check the direction and the zones afterwards.",
        ),
        control(
            LENS_CORRECTION,
            "Lens Correction",
            off_on(),
            None,
            true,
            "Lens distortion correction: straightens the bent edges of the picture, 72.5° \
             wide when on, 82° when off. \
             It changes the picture's geometry, so check the zones and the calibration \
             afterwards. Zoom does not work at 1440p and 4K while it is on. The picture \
             restarts to apply it.",
        ),
        control(
            FOCUS_MODE,
            "Focus On",
            menu(&[(0, "Anything"), (1, "Faces")]),
            Some(0),
            true,
            "For automatic focus",
        ),
        control(
            FOCUS_LIGHTING,
            "Focus Lighting",
            menu(&[(0, "Standard"), (1, "Stylized")]),
            Some(0),
            true,
            "For automatic focus. Stylized suits rooms lit by colored lights.",
        ),
        control(
            TRACKING,
            "Focus Tracking",
            menu(&[(1, "Passive"), (0, "Responsive")]),
            None,
            true,
            "How quickly automatic focus follows",
        ),
    ]
}

/// The commands that set `key`, if it is one of this camera's own, in the order
/// Synapse sends them. `sent` is what was set so far. None of them for a value
/// that only applies after its switch ([`SWITCHES`]): that one is kept and sent
/// with the switch.
pub fn commands(key: &str, value: i64, sent: &ControlValues) -> Option<Vec<Command>> {
    let room = |value: i64| [0xFF, 0x07, u8::from(value != 0), 0, 0, 0, 0, 0];
    let manual_quality = |value: i64| {
        [
            [0xC0, 0x0E, 0x09, 0, 0, 0, 0, 0],
            [
                0xC0,
                0x0E,
                0x0B,
                value.clamp(QUALITY_MIN, QUALITY_MAX) as u8,
                0,
                0,
                0,
                0,
            ],
        ]
    };
    let hdr_on = [0xFF, 0x02, 0x01, 0, 0, 0, 0, 0];
    // Focus mode and lighting are one command, c00a01 <mode> 000000 <lighting>,
    // so the other one's value is kept.
    let focus_byte = |k: &str| {
        let value = if k == key {
            Some(value)
        } else {
            sent.get(k).copied()
        };
        u8::from(value.unwrap_or(0) != 0)
    };
    Some(match key {
        HDR if value != 0 => vec![hdr_on, room(sent.get(HDR_ROOM).copied().unwrap_or(0))],
        HDR => vec![[0xFF, 0x02, 0x00, 0, 0, 0, 0, 0]],
        HDR_ROOM if sent.get(HDR) == Some(&1) => vec![hdr_on, room(value)],
        HDR_ROOM => Vec::new(),
        QUALITY_MODE if value == QUALITY_MANUAL => {
            manual_quality(sent.get(QUALITY).copied().unwrap_or(QUALITY_MAX)).to_vec()
        }
        QUALITY_MODE => {
            let mode = if value == QUALITY_BEST {
                QUALITY_BEST
            } else {
                QUALITY_PERFORMANCE
            };
            vec![[0xC0, 0x0E, 0x09, 0x01, 0, 0, mode as u8, 0]]
        }
        QUALITY if sent.get(QUALITY_MODE) == Some(&QUALITY_MANUAL) => {
            manual_quality(value).to_vec()
        }
        QUALITY => Vec::new(),
        FOCUS_MODE | FOCUS_LIGHTING => vec![[
            0xC0,
            0x0A,
            0x01,
            focus_byte(FOCUS_MODE),
            0,
            0,
            0,
            focus_byte(FOCUS_LIGHTING),
        ]],
        _ => vec![command(key, value)?],
    })
}

/// The one command that sets `key`, for the settings that need no other.
fn command(key: &str, value: i64) -> Option<Command> {
    let on = u8::from(value != 0);
    Some(match key {
        SHUTTER => {
            let [_, high, mid, low] = (value.clamp(500, 100_000) as u32).to_be_bytes();
            [0xC0, 0x09, 0x05, 0, high, mid, low, 0]
        }
        ISO => [0xC0, 0x09, 0x01, value.clamp(1, 7) as u8, 0, 0, 0, 0],
        METERING => [0xC0, 0x0E, 0x04, value.clamp(0, 5) as u8, 0, 0, 0, 0],
        COMPENSATION => {
            let tenths = (value.clamp(-30, 30) + 30) as u8;
            [0xC0, 0x0E, 0x05, tenths, 0, 0, 0, 0]
        }
        NOISE_3D => [0xC0, 0x0E, 0x01, on, 0, 0, 0, 0],
        NOISE_2D => [0xC0, 0x0E, 0x02, on, 0, 0, 0, 0],
        MIRROR => [0xC0, 0x0E, 0x03, on, 0, 0, 0, 0],
        TRACKING => [0xFF, 0x06, on, 0, 0, 0, 0, 0],
        LENS_CORRECTION => [0xFF, 0x01, on, 0x03, 0, 0, 0, 0],
        _ => return None,
    })
}

/// Whether exposure is manual, going by the standard controls.
pub fn is_manual(standard: &[CameraControl]) -> bool {
    let exposure = standard.iter().find(|c| c.key == AUTO_EXPOSURE);
    exposure.is_some_and(|c| c.value == Some(EXPOSURE_MANUAL))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_match_the_captures() {
        let hex = |key, value| {
            let command = command(key, value).unwrap();
            command.map(|b| format!("{b:02x}")).concat()
        };
        for (key, value, capture) in [
            (NOISE_3D, 0, "c00e010000000000"),
            (NOISE_3D, 1, "c00e010100000000"),
            (NOISE_2D, 1, "c00e020100000000"),
            (MIRROR, 1, "c00e030100000000"),
            (METERING, 5, "c00e040500000000"),
            (COMPENSATION, -30, "c00e050000000000"),
            (COMPENSATION, 0, "c00e051e00000000"),
            (COMPENSATION, 30, "c00e053c00000000"),
            (ISO, 1, "c009010100000000"),
            (ISO, 7, "c009010700000000"),
            (SHUTTER, 500, "c00905000001f400"),
            (SHUTTER, 1_000, "c00905000003e800"),
            (SHUTTER, 100_000, "c00905000186a000"),
            (TRACKING, 1, "ff06010000000000"),
            (TRACKING, 0, "ff06000000000000"),
            (LENS_CORRECTION, 1, "ff01010300000000"),
            (LENS_CORRECTION, 0, "ff01000300000000"),
        ] {
            assert_eq!(hex(key, value), capture, "{key} {value}");
        }
        assert_eq!(command("brightness", 1), None);
        assert_eq!(commands("brightness", 1, &ControlValues::new()), None);
        for switch in SWITCHES {
            assert!(super::super::MODE_SWITCHES.contains(&switch), "{switch}");
        }
        assert_eq!(SAVE, [0xC0, 0x03, 0xA8, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn focus_mode_and_lighting_keep_each_other() {
        let sent = |pairs: &[(&str, i64)]| -> ControlValues {
            pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
        };
        let send = |key, value, sent: &ControlValues| hex_all(commands(key, value, sent).unwrap());
        assert_eq!(send(FOCUS_MODE, 1, &sent(&[])), ["c00a010100000000"]);
        // Synapse's captures: Face + Stylized, then Standard keeps Stylized.
        let face = sent(&[(FOCUS_MODE, 1)]);
        assert_eq!(send(FOCUS_LIGHTING, 1, &face), ["c00a010100000001"]);
        let stylized = sent(&[(FOCUS_MODE, 1), (FOCUS_LIGHTING, 1)]);
        assert_eq!(send(FOCUS_MODE, 0, &stylized), ["c00a010000000001"]);
    }

    #[test]
    fn settings_for_the_next_stream_restart_it() {
        for key in [HDR, HDR_ROOM, QUALITY_MODE, QUALITY, LENS_CORRECTION] {
            assert!(RESTARTS_STREAM.contains(&key), "{key}");
        }
        for key in [ISO, SHUTTER, MIRROR, FOCUS_MODE, FOCUS_LIGHTING, NOISE_3D] {
            assert!(!RESTARTS_STREAM.contains(&key), "{key}");
        }
    }

    fn hex_all(commands: Vec<Command>) -> Vec<String> {
        let hex = |command: Command| command.map(|b| format!("{b:02x}")).concat();
        commands.into_iter().map(hex).collect()
    }

    #[test]
    fn hdr_and_quality_match_the_synapse_captures() {
        let sent = |pairs: &[(&str, i64)]| -> ControlValues {
            pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
        };
        let none = ControlValues::new();
        let send = |key, value, sent: &ControlValues| hex_all(commands(key, value, sent).unwrap());
        // HDR on in a dark room, then a light room, then off.
        assert_eq!(
            send(HDR, 1, &none),
            ["ff02010000000000", "ff07000000000000"]
        );
        let hdr = sent(&[(HDR, 1)]);
        assert_eq!(
            send(HDR_ROOM, 1, &hdr),
            ["ff02010000000000", "ff07010000000000"]
        );
        assert_eq!(send(HDR, 0, &hdr), ["ff02000000000000"]);
        // HDR again remembers the room.
        let light = sent(&[(HDR, 0), (HDR_ROOM, 1)]);
        assert_eq!(send(HDR, 1, &light)[1], "ff07010000000000");
        // The room alone never turns HDR on.
        assert!(send(HDR_ROOM, 1, &none).is_empty());

        // Automatic picture quality: performance, then quality.
        assert_eq!(send(QUALITY_MODE, 5, &none), ["c00e090100000500"]);
        assert_eq!(send(QUALITY_MODE, 7, &none), ["c00e090100000700"]);
        // Manual at 80, 90 (highest) and 10 (lowest).
        let manual = sent(&[(QUALITY_MODE, QUALITY_MANUAL)]);
        for (value, capture) in [
            (80, "c00e0b5000000000"),
            (90, "c00e0b5a00000000"),
            (10, "c00e0b0a00000000"),
        ] {
            assert_eq!(send(QUALITY, value, &manual), ["c00e090000000000", capture]);
        }
        // Switching to manual sends the kept level, the highest if none was set.
        assert_eq!(send(QUALITY_MODE, 0, &none)[1], "c00e0b5a00000000");
        let kept = sent(&[(QUALITY, 80)]);
        assert_eq!(send(QUALITY_MODE, 0, &kept)[1], "c00e0b5000000000");
        // A level in automatic mode is only kept.
        assert!(send(QUALITY, 50, &none).is_empty());
        assert!(send(QUALITY, 50, &sent(&[(QUALITY_MODE, 7)])).is_empty());
    }

    #[test]
    fn the_dependent_settings_follow_their_switches() {
        let active = |pairs: &[(&str, i64)], key: &str| {
            let sent: ControlValues = pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect();
            let controls = controls(&sent, false);
            controls.iter().find(|c| c.key == key).unwrap().active
        };
        assert!(!active(&[], HDR_ROOM) && active(&[(HDR, 1)], HDR_ROOM));
        assert!(!active(&[(HDR, 0)], HDR_ROOM));
        assert!(!active(&[], QUALITY) && !active(&[(QUALITY_MODE, 5)], QUALITY));
        assert!(active(&[(QUALITY_MODE, QUALITY_MANUAL)], QUALITY));
    }

    #[test]
    fn every_offered_value_has_a_command_of_its_own() {
        // With the switches on, so that every setting is sent.
        let on: ControlValues = [(HDR, 1), (QUALITY_MODE, QUALITY_MANUAL)]
            .iter()
            .map(|(k, v)| (k.to_string(), *v))
            .collect();
        for control in controls(&ControlValues::new(), true) {
            assert!(control.value.is_none() && control.model_only);
            let values: Vec<i64> = match &control.kind {
                ControlKind::Menu(items) => items.iter().map(|(value, _)| *value).collect(),
                ControlKind::Slider { min, max, .. } => vec![*min, *max],
                ControlKind::Toggle => vec![0, 1],
            };
            let mut commands: Vec<Vec<Command>> = values
                .iter()
                .map(|value| commands(&control.key, *value, &on).expect("a command"))
                .collect();
            assert!(commands.iter().all(|c| !c.is_empty()), "{}", control.key);
            commands.dedup();
            assert_eq!(commands.len(), values.len(), "{}", control.key);
        }
    }

    #[test]
    fn exposure_settings_follow_the_mode() {
        let active = |manual: bool| -> Vec<String> {
            let controls = controls(&ControlValues::new(), manual);
            let active = controls.into_iter().filter(|c| c.active);
            active.map(|c| c.key).collect()
        };
        assert!(active(true).contains(&SHUTTER.to_string()));
        assert!(!active(true).contains(&METERING.to_string()));
        assert!(!active(false).contains(&ISO.to_string()));
        // Metering on faces has a smaller range.
        let face = ControlValues::from([(METERING.to_string(), METERING_FACE)]);
        let controls = controls(&face, false);
        let compensation = controls.iter().find(|c| c.key == COMPENSATION).unwrap();
        assert_eq!(compensation.kind.accept(-30), Some(-10));
    }
}
