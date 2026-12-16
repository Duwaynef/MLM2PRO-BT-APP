//! Settings only the Razer Kiyo Pro Ultra (USB 1532:0e08) has: 8-byte commands
//! for its UVC extension unit. Razer does not document them. They were captured
//! by owners, see <https://github.com/soyersoyer/cameractrls/issues/19> and
//! <https://github.com/f0ns/kiyo-control>. Never send guessed ones.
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

/// What Synapse sends for its Save button.
pub const SAVE: [Command; 2] = [
    [0xC0, 0x09, 0x0A, 0, 0, 0, 0, 0],
    [0xC0, 0x03, 0xA8, 0, 0, 0, 0, 0],
];

/// Standard controls this camera must not be asked about: the exposure time made
/// it hang until it was replugged. Razer's shutter and ISO replace both.
pub const UNSAFE_STANDARD: [&str; 2] = ["exposure_time_absolute", "gain"];

/// Standard control that owners found to be its HDR. No Razer command for it is
/// known. It does not change the frame rate.
pub const HDR: &str = "backlight_compensation";
pub const HDR_LABEL: &str = "HDR";
pub const HDR_HOVER: &str = "Brightens shadows and keeps bright areas (backlight compensation)";

const SHUTTER: &str = "kiyo_ultra_shutter";
const ISO: &str = "kiyo_ultra_iso";
const METERING: &str = "kiyo_ultra_metering";
const COMPENSATION: &str = "kiyo_ultra_compensation";
const NOISE_3D: &str = "kiyo_ultra_noise_3d";
const NOISE_2D: &str = "kiyo_ultra_noise_2d";
const MIRROR: &str = "kiyo_ultra_mirror";
const FOCUS_MODE: &str = "kiyo_ultra_focus_mode";
const TRACKING: &str = "kiyo_ultra_focus_tracking";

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
    vec![
        control(
            SHUTTER,
            "Shutter Speed",
            ControlKind::Menu(speeds.to_vec()),
            None,
            manual_exposure,
            "Needs manual exposure. Faster blurs a rolling ball less, but needs more light.",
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
            FOCUS_MODE,
            "Focus On",
            menu(&[(0, "Anything"), (1, "Faces")]),
            Some(0),
            true,
            "For automatic focus",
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

/// The command that sets `key`, if it is one of this camera's own.
pub fn command(key: &str, value: i64) -> Option<Command> {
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
        FOCUS_MODE => [0xC0, 0x0A, 0x01, on, 0, 0, 0, 0],
        TRACKING => [0xFF, 0x06, on, 0, 0, 0, 0, 0],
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
            (FOCUS_MODE, 1, "c00a010100000000"),
            (TRACKING, 1, "ff06010000000000"),
            (TRACKING, 0, "ff06000000000000"),
        ] {
            assert_eq!(hex(key, value), capture, "{key} {value}");
        }
        assert_eq!(command("brightness", 1), None);
        assert_eq!(SAVE[1][..3], [0xC0, 0x03, 0xA8]);
    }

    #[test]
    fn every_offered_value_has_a_command_of_its_own() {
        for control in controls(&ControlValues::new(), true) {
            assert!(control.value.is_none() && control.model_only);
            let values: Vec<i64> = match &control.kind {
                ControlKind::Menu(items) => items.iter().map(|(value, _)| *value).collect(),
                ControlKind::Slider { min, max, .. } => vec![*min, *max],
                ControlKind::Toggle => vec![0, 1],
            };
            let mut commands: Vec<Command> = values
                .iter()
                .map(|value| command(&control.key, *value).expect("a command"))
                .collect();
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
