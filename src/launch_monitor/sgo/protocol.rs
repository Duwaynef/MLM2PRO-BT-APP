//! The SGO wire protocol: plain GATT messages, no I/O.
//!
//! Byte offsets and scales are documented in
//! `.agents/skills/ble-launch-monitor-8660/references/messages.md`.

use super::clubs::{ClubCode, Handed};
use crate::launch_monitor::ChargeState;
use uuid::Uuid;

const fn square_uuid(short: u32) -> Uuid {
    Uuid::from_u128(((short as u128) << 96) | 0x6b7e_439a_bdd1_489a_3213_e9bb)
}

pub const SERVICE: Uuid = square_uuid(0x8660_1001);
/// JSON text, see [`Firmware::parse`].
pub const FIRMWARE: Uuid = square_uuid(0x8660_2003);
pub const COMMAND: Uuid = square_uuid(0x8660_2101);
pub const EVENT: Uuid = square_uuid(0x8660_2102);

pub const FRAME_LEN: usize = 9;

/// `major.minor.patch`; missing parts are zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Version(pub u16, pub u16, pub u16);

impl Version {
    /// Reads the part before the first space. `None` if it is not a version.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = [0u16; 3];
        let number = text.trim().split(' ').next()?;
        for (slot, part) in parts.iter_mut().zip(number.split('.')) {
            *slot = part.parse().ok()?;
        }
        Some(Self(parts[0], parts[1], parts[2]))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Where the spin numbers come from. The unit reports spin either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpinMode {
    Calculated,
    Measured,
}

impl SpinMode {
    fn code(self) -> u8 {
        match self {
            Self::Calculated => 0x10,
            Self::Measured => 0x11,
        }
    }
}

/// Selected like a club to make the Home look for the alignment stick.
pub const ALIGNMENT_STICK: ClubCode = ClubCode {
    number: 0,
    category: 8,
};

/// Host to device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Arm (`on`) or disarm shot detection.
    Detect {
        on: bool,
        spin: SpinMode,
    },
    SelectClub(ClubCode, Handed),
    /// Look for the alignment stick instead of a ball. Home only, after
    /// selecting [`ALIGNMENT_STICK`].
    Align(SpinMode),
    /// Leave alignment without storing anything in the unit.
    EndAlign,
    /// Answered by [`Message::Status`].
    GetStatus,
    /// Answered by [`Message::Usable`].
    GetUsable,
    /// Answered by [`Message::Club`].
    GetClubData,
    /// Answered by [`Message::OsVersion`], by firmware 1.8 and later only.
    GetOsVersion,
}

impl Command {
    pub fn opcode(self) -> u8 {
        match self {
            Self::Detect { .. } | Self::Align(_) => 0x81,
            Self::SelectClub(..) => 0x82,
            Self::GetStatus => 0x83,
            Self::EndAlign => 0x85,
            Self::GetUsable => 0x86,
            Self::GetClubData => 0x87,
            Self::GetOsVersion => 0x92,
        }
    }

    pub fn encode(self, seq: u8) -> [u8; FRAME_LEN] {
        let mut frame = [0; FRAME_LEN];
        frame[1] = self.opcode();
        frame[2] = seq;
        match self {
            Self::Detect { on, spin } => {
                frame[3] = u8::from(on);
                frame[4] = spin.code();
            }
            Self::Align(spin) => {
                frame[3] = 2;
                frame[4] = spin.code();
            }
            Self::SelectClub(club, handed) => {
                frame[3] = club.number;
                frame[4] = club.category;
                frame[5] = match handed {
                    Handed::Right => 0,
                    Handed::Left => 1,
                };
            }
            Self::EndAlign
            | Self::GetStatus
            | Self::GetUsable
            | Self::GetClubData
            | Self::GetOsVersion => {}
        }
        frame
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeviceState {
    #[default]
    None,
    Idle,
    Initializing,
    Detecting,
    Ready,
    Shot,
    Done,
    Unknown(u8),
}

impl DeviceState {
    fn from_byte(byte: u8) -> Self {
        match byte {
            0 => Self::None,
            1 => Self::Idle,
            2 => Self::Initializing,
            3 => Self::Detecting,
            4 => Self::Ready,
            5 => Self::Shot,
            6 => Self::Done,
            other => Self::Unknown(other),
        }
    }

    /// Not looking for a ball, although it may have been told to.
    pub fn is_idle(self) -> bool {
        matches!(self, Self::None | Self::Idle)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BallStatus {
    #[default]
    Missing,
    Found,
    Ready,
}

/// Where the unit sees the ball, in millimetres and in its own axes, which
/// differ between the models (see `Model::ball_position`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawPosition {
    pub x: f64,
    pub y: f64,
}

/// Shot numbers in the device's own signs and units: m/s, degrees and rpm;
/// `direction` is positive to the right, `spin_axis` and `side_spin` to the
/// left. `None` was not measured.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BallMetrics {
    pub speed: Option<f64>,
    pub launch_angle: Option<f64>,
    pub direction: Option<f64>,
    pub total_spin: Option<f64>,
    pub spin_axis: Option<f64>,
    /// Negative for topspin.
    pub back_spin: Option<f64>,
    pub side_spin: Option<f64>,
}

/// m/s and degrees. `club_speed` is never sent by the Home model.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ClubMetrics {
    pub path: Option<f64>,
    pub face_angle: Option<f64>,
    pub attack_angle: Option<f64>,
    pub dynamic_loft: Option<f64>,
    /// Impact position, horizontal and vertical, probably mm (the protocol
    /// skill says so, unconfirmed on hardware). Only the Omni reports them;
    /// `H` never sends impact position. The app shows inches (`shot.rs`).
    pub impact_horizontal: Option<f64>,
    pub impact_vertical: Option<f64>,
    pub club_speed: Option<f64>,
}

impl ClubMetrics {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Device to host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Message {
    /// The position is there while a ball is found.
    Ball(BallStatus, Option<RawPosition>),
    Shot(BallMetrics),
    Status(DeviceState),
    /// Where the alignment stick points, in degrees, right positive. `None`
    /// while it is not lying still.
    Stick(Option<f64>),
    Usable(bool),
    Club(ClubMetrics),
    OsVersion(Version),
    /// Percent, plus the charging state the unit reported with it.
    Battery(u8, ChargeState),
}

/// Little-endian `i16` at `at`; `None` if it is cut off or the "no value"
/// marker.
fn i16_at(data: &[u8], at: usize) -> Option<f64> {
    let raw = i16::from_le_bytes([*data.get(at)?, *data.get(at + 1)?]);
    (raw != i16::MIN).then(|| f64::from(raw))
}

fn i32_at(data: &[u8], at: usize) -> Option<f64> {
    let bytes = data.get(at..at + 4)?;
    Some(f64::from(i32::from_le_bytes(bytes.try_into().ok()?)))
}

/// Decode a notification, or `None` if it is none of those in [`Message`].
///
/// `has_masks` is false for old Home firmware, which sends no validity bits.
pub fn parse(data: &[u8], has_masks: bool) -> Option<Message> {
    match (*data.first()?, data.get(1).copied()) {
        (0x11, Some(kind)) => parse_event(kind, data, has_masks),
        // Level with the charging state from byte [2]. A missing byte means
        // unknown; a state above 3 (5 = no battery) is not a reading.
        (0x91, Some(level)) if data.get(2).is_none_or(|state| *state <= 3) => {
            Some(Message::Battery(
                level.min(100),
                data.get(2)
                    .map_or(ChargeState::Unknown, |b| charge_state(*b)),
            ))
        }
        _ => None,
    }
}

/// The charging state of a `0x91` byte [2]: 0 not charging, 1 discharging,
/// 2 charging, 3 full. Anything else is unknown.
fn charge_state(byte: u8) -> ChargeState {
    match byte {
        0 | 1 => ChargeState::NotCharging,
        2 => ChargeState::Charging,
        3 => ChargeState::Full,
        _ => ChargeState::Unknown,
    }
}

fn parse_event(kind: u8, data: &[u8], has_masks: bool) -> Option<Message> {
    let byte = |at: usize| data.get(at).copied();
    Some(match kind {
        0x01 => {
            let (ready, found) = (byte(3)?, byte(4)? == 1);
            let status = match ready {
                // "Ignore this message".
                100 => return None,
                0 if found => BallStatus::Found,
                0 => BallStatus::Missing,
                _ => BallStatus::Ready,
            };
            let position = i32_at(data, 5).zip(i32_at(data, 9));
            Message::Ball(
                status,
                position
                    .filter(|_| status != BallStatus::Missing)
                    .map(|(x, y)| RawPosition {
                        x: x / 100.0,
                        y: y / 100.0,
                    }),
            )
        }
        0x02 => {
            if data.len() < 17 {
                return None;
            }
            let mask = if has_masks { byte(2)? } else { 0xFF };
            let field = |bit: u8, at: usize, scale: f64| {
                let value = i16_at(data, at).map(|v| v / scale);
                value.filter(|_| mask & (1 << bit) != 0)
            };
            Message::Shot(BallMetrics {
                speed: field(0, 3, 100.0),
                launch_angle: field(0, 5, 100.0),
                direction: field(0, 7, 100.0),
                total_spin: field(1, 9, 1.0),
                spin_axis: field(2, 11, 100.0),
                back_spin: field(4, 13, 1.0),
                side_spin: field(5, 15, 1.0),
            })
        }
        0x03 => Message::Status(DeviceState::from_byte(byte(3)?)),
        0x04 => {
            let (status, angle) = (byte(3)?, i32_at(data, 5)? / 100.0);
            Message::Stick((status != 0 && angle.abs() <= 90.0).then_some(angle))
        }
        0x06 => Message::Usable(byte(3)? == 1),
        0x07 => {
            let mask = if has_masks { byte(2)? } else { 0xFF };
            // Unmeasured fields can also read -1 (that is -0.01).
            let field = |index: usize| {
                let value = i16_at(data, 3 + 2 * index).filter(|v| *v != -1.0);
                value
                    .map(|v| v / 100.0)
                    .filter(|_| mask & (1 << index) != 0)
            };
            Message::Club(ClubMetrics {
                path: field(0),
                face_angle: field(1),
                attack_angle: field(2),
                dynamic_loft: field(3),
                // Offsets 11 and 13: the Omni's impact position; an `H`
                // frame is 11 bytes, so these read as absent there.
                impact_horizontal: field(4),
                impact_vertical: field(5),
                club_speed: field(6),
            })
        }
        0x10 => Message::OsVersion(Version(u16::from(byte(3)?), u16::from(byte(4)?), 0)),
        _ => return None,
    })
}

/// Versions from the [`FIRMWARE`] characteristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Firmware {
    /// The launch monitor part, which decides how the protocol behaves.
    pub launch_monitor: Option<Version>,
}

impl Firmware {
    pub fn parse(json: &[u8]) -> Self {
        let text = String::from_utf8_lossy(json);
        let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        let value: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
        Self {
            launch_monitor: value["lm"].as_str().and_then(Version::parse),
        }
    }
}

#[cfg(test)]
pub mod fixtures {
    //! Notifications as the device sends them.

    /// A struck iron shot: 50.00 m/s, 18.00 deg up, 2.50 deg right, 6000 rpm,
    /// axis 5.00 deg left, so a draw starting right.
    pub fn shot(counter: u8) -> Vec<u8> {
        let mut frame = vec![0x11, 0x02, 0x37];
        for value in [5000i16, 1800, 250, 6000, 500, 5977, 523] {
            frame.extend(value.to_le_bytes());
        }
        // The counter makes otherwise equal shots distinct, as a real one is.
        frame[3] = frame[3].wrapping_add(counter);
        frame
    }

    /// A putt recorded from a Home: 0.85 m/s, 2.09 deg left, no spin.
    pub fn home_putt() -> Vec<u8> {
        hex::decode("110213550012002fff0000000000000000").unwrap()
    }

    /// The alignment stick pointing straight, left and right of the target, as
    /// recorded from a Home: -0.98, -5.76 and 9.38 degrees.
    pub const STICK: [&str; 3] = [
        "110414010 09effffffde03000028b900000eddffff",
        "110418010 0c0fdffff200200007bbc00003dddffff",
        "11041e010 0aa030000e50300000dba000051ddffff",
    ];

    pub fn stick(index: usize) -> Vec<u8> {
        hex::decode(STICK[index].replace(' ', "")).unwrap()
    }

    /// Driver shots recorded from a Home, hit straight, left and right.
    pub fn home_driver_shots() -> [Vec<u8>; 3] {
        [
            "1102372c07640829009c0c59fa360cdafc",
            "1102376805330760fb200b21fd090b94fe",
            "110237db0386094c07dc0548ffdc05d0ff",
        ]
        .map(|frame| hex::decode(frame).unwrap())
    }

    /// Club data of an iron with a club sticker, recorded from a Home.
    pub fn home_sticker_club() -> Vec<u8> {
        hex::decode("11070fcf0427ffd500ac09").unwrap()
    }

    /// Four fields, as the Home sends them.
    pub fn home_club() -> Vec<u8> {
        let mut frame = vec![0x11, 0x07, 0x0F];
        for value in [310i16, -120, -450, 2210] {
            frame.extend(value.to_le_bytes());
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::super::clubs::{Club, Model};
    use super::*;

    #[test]
    fn uuids_match_the_device() {
        assert_eq!(SERVICE.to_string(), "86601001-6b7e-439a-bdd1-489a3213e9bb");
        assert_eq!(EVENT.to_string(), "86602102-6b7e-439a-bdd1-489a3213e9bb");
    }

    #[test]
    fn commands_are_nine_bytes_with_opcode_and_sequence() {
        let arm = |on, spin| Command::Detect { on, spin }.encode(7);
        assert_eq!(
            arm(true, SpinMode::Measured),
            [0, 0x81, 7, 1, 0x11, 0, 0, 0, 0]
        );
        assert_eq!(
            arm(true, SpinMode::Calculated),
            [0, 0x81, 7, 1, 0x10, 0, 0, 0, 0]
        );
        assert_eq!(
            arm(false, SpinMode::Measured),
            [0, 0x81, 7, 0, 0x11, 0, 0, 0, 0]
        );
        let seven_iron = Club::from_simulator("7I").unwrap().code(Model::Home);
        assert_eq!(
            Command::SelectClub(seven_iron, Handed::Left).encode(255),
            [0, 0x82, 255, 7, 6, 1, 0, 0, 0]
        );
        assert_eq!(
            Command::Align(SpinMode::Measured).encode(10),
            [0, 0x81, 10, 2, 0x11, 0, 0, 0, 0]
        );
        assert_eq!(Command::EndAlign.encode(1), [0, 0x85, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            Command::GetClubData.encode(0),
            [0, 0x87, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn spin_is_raw_rpm_and_everything_else_is_hundredths() {
        let Some(Message::Shot(shot)) = parse(&fixtures::shot(0), true) else {
            panic!("a shot");
        };
        assert_eq!(
            shot,
            BallMetrics {
                speed: Some(50.0),
                launch_angle: Some(18.0),
                direction: Some(2.5),
                total_spin: Some(6000.0),
                spin_axis: Some(5.0),
                back_spin: Some(5977.0),
                side_spin: Some(523.0),
            }
        );
    }

    #[test]
    fn recorded_shots_and_stick_angles_decode() {
        let directions = fixtures::home_driver_shots().map(|frame| {
            let Some(Message::Shot(shot)) = parse(&frame, true) else {
                panic!("a shot");
            };
            let (total, axis) = (shot.total_spin.unwrap(), shot.spin_axis.unwrap());
            let (side, back) = axis.to_radians().sin_cos();
            assert!((shot.side_spin.unwrap() - total * side).abs() < 2.0);
            assert!((shot.back_spin.unwrap() - total * back).abs() < 2.0);
            shot.direction.unwrap()
        });
        assert_eq!(directions, [0.41, -11.84, 18.68]);

        assert_eq!(
            parse(&fixtures::home_sticker_club(), true),
            Some(Message::Club(ClubMetrics {
                path: Some(12.31),
                face_angle: Some(-2.17),
                attack_angle: Some(2.13),
                dynamic_loft: Some(24.76),
                club_speed: None,
                ..Default::default()
            }))
        );

        for (index, angle) in [-0.98, -5.76, 9.38].into_iter().enumerate() {
            let mut frame = fixtures::stick(index);
            assert_eq!(parse(&frame, true), Some(Message::Stick(Some(angle))));
            // Cut off by a small MTU.
            frame.pop();
            assert_eq!(parse(&frame, true), Some(Message::Stick(Some(angle))));
            frame[3] = 0;
            assert_eq!(parse(&frame, true), Some(Message::Stick(None)));
        }
    }

    #[test]
    fn unset_mask_bits_and_markers_are_not_values() {
        let mut frame = fixtures::shot(0);
        frame[2] = 0x01;
        let Some(Message::Shot(shot)) = parse(&frame, true) else {
            panic!("a shot");
        };
        assert_eq!((shot.speed, shot.total_spin), (Some(50.0), None));
        // Old firmware sends something else in that byte.
        let Some(Message::Shot(shot)) = parse(&frame, false) else {
            panic!("a shot");
        };
        assert_eq!(shot.total_spin, Some(6000.0));

        frame = fixtures::shot(0);
        frame[3..5].copy_from_slice(&i16::MIN.to_le_bytes());
        let Some(Message::Shot(shot)) = parse(&frame, true) else {
            panic!("a shot");
        };
        assert_eq!(shot.speed, None);
    }

    #[test]
    fn home_and_omni_club_data() {
        let home = ClubMetrics {
            path: Some(3.1),
            face_angle: Some(-1.2),
            attack_angle: Some(-4.5),
            dynamic_loft: Some(22.1),
            club_speed: None,
            ..Default::default()
        };
        assert_eq!(
            parse(&fixtures::home_club(), true),
            Some(Message::Club(home))
        );

        let mut omni = fixtures::home_club();
        omni[2] = 0xFF;
        for value in [320i16, -150, 3600, 139] {
            omni.extend(value.to_le_bytes());
        }
        let expected = ClubMetrics {
            impact_horizontal: Some(3.2),
            impact_vertical: Some(-1.5),
            club_speed: Some(36.0),
            ..home
        };
        assert_eq!(parse(&omni, true), Some(Message::Club(expected)));

        let mut untracked = vec![0x11, 0x07, 0x00];
        untracked.extend([0xFF; 16]);
        for has_masks in [true, false] {
            let Some(Message::Club(club)) = parse(&untracked, has_masks) else {
                panic!("club data");
            };
            assert!(club.is_empty());
        }
    }

    #[test]
    fn status_messages() {
        let ball = |ready, found| parse(&[0x11, 1, 9, ready, found, 0, 0], true);
        assert_eq!(ball(0, 0), Some(Message::Ball(BallStatus::Missing, None)));
        assert_eq!(ball(0, 1), Some(Message::Ball(BallStatus::Found, None)));
        assert_eq!(ball(1, 1), Some(Message::Ball(BallStatus::Ready, None)));
        assert_eq!(ball(100, 1), None);
        assert_eq!(
            parse(&[0x11, 3, 0, 4, 0, 0, 0, 0, 0], true),
            Some(Message::Status(DeviceState::Ready))
        );
        assert_eq!(parse(&[0x11, 6, 0, 1], true), Some(Message::Usable(true)));
        assert_eq!(
            parse(&[0x11, 0x10, 0, 1, 1], true),
            Some(Message::OsVersion(Version(1, 1, 0)))
        );
        assert_eq!(
            parse(&[0x91, 80, 2], true),
            Some(Message::Battery(80, ChargeState::Charging))
        );
        assert_eq!(
            parse(&[0x91, 80], true),
            Some(Message::Battery(80, ChargeState::Unknown))
        );
        // 0 not charging, 1 discharging, 3 full.
        assert_eq!(
            parse(&[0x91, 80, 0], true),
            Some(Message::Battery(80, ChargeState::NotCharging))
        );
        assert_eq!(
            parse(&[0x91, 80, 1], true),
            Some(Message::Battery(80, ChargeState::NotCharging))
        );
        assert_eq!(
            parse(&[0x91, 80, 3], true),
            Some(Message::Battery(80, ChargeState::Full))
        );
        // On external power (5) the level is no reading; so is an unknown 4.
        assert_eq!(parse(&[0x91, 0, 5], true), None);
        assert_eq!(parse(&[0x91, 80, 4], true), None);
    }

    #[test]
    fn omni_club_data_carries_impact_position() {
        // Event 0x07 on an Omni: 19 bytes, every field i16/100; the impact
        // offsets 11 and 13 are probably mm (unconfirmed on hardware).
        let mut frame = vec![0x11, 0x07, 0xFF];
        for value in [100_i16, -200, 200, 2476, 250, -100, 145, 145] {
            frame.extend(value.to_le_bytes());
        }
        let Some(Message::Club(club)) = parse(&frame, true) else {
            panic!("club data");
        };
        assert_eq!(club.path, Some(1.0));
        assert_eq!(club.face_angle, Some(-2.0));
        assert_eq!(club.attack_angle, Some(2.0));
        assert_eq!(club.dynamic_loft, Some(24.76));
        assert_eq!(club.impact_horizontal, Some(2.5));
        assert_eq!(club.impact_vertical, Some(-1.0));
        assert_eq!(club.club_speed, Some(1.45));

        // An `H` frame is 11 bytes: no impact position, and the club speed
        // `H` never sends stays absent.
        let home = vec![0x11, 0x07, 0xFF];
        let mut frame = home.clone();
        for value in [1231_i16, -217, 213, 2476] {
            frame.extend(value.to_le_bytes());
        }
        let Some(Message::Club(club)) = parse(&frame, true) else {
            panic!("club data");
        };
        assert_eq!(club.impact_horizontal, None, "H never sends impact");
        assert_eq!(club.impact_vertical, None);
        assert_eq!(club.club_speed, None, "H never sends club speed");
        let _ = home;
    }

    #[test]
    fn messages_recorded_from_a_home() {
        let parse = |text: &str| parse(&hex::decode(text).unwrap(), true);
        let mut ball = vec![0x11, 1, 0x9b, 0, 1];
        for value in [-11304i32, 2611, -10676] {
            ball.extend(value.to_le_bytes());
        }
        let position = RawPosition {
            x: -113.04,
            y: 26.11,
        };
        assert_eq!(
            parse(&hex::encode(&ball)),
            Some(Message::Ball(BallStatus::Found, Some(position)))
        );
        assert_eq!(
            parse("1103cd000007010001"),
            Some(Message::Status(DeviceState::None))
        );
        assert_eq!(
            parse("911b02"),
            Some(Message::Battery(27, ChargeState::Charging))
        );
        assert_eq!(parse("71000000000000025c"), None, "the unit's clock");
        let untracked = Message::Club(ClubMetrics::default());
        assert_eq!(parse("110700ffffffffffffffff"), Some(untracked));
        let Some(Message::Shot(putt)) = parse(&hex::encode(fixtures::home_putt())) else {
            panic!("a putt");
        };
        assert_eq!((putt.speed, putt.direction), (Some(0.85), Some(-2.09)));
        assert_eq!((putt.total_spin, putt.spin_axis), (Some(0.0), None));
    }

    #[test]
    fn malformed_frames_are_ignored() {
        let full = [fixtures::shot(0), fixtures::home_club()];
        for frame in &full {
            for len in 0..frame.len() {
                let _ = parse(&frame[..len], true);
                let _ = parse(&frame[..len], false);
            }
        }
        assert_eq!(parse(&fixtures::shot(0)[..16], true), None);
        for frame in [&[][..], &[0x11], &[0x12, 1, 2, 3, 4], &[0x71; 9]] {
            assert_eq!(parse(frame, true), None);
        }
    }

    #[test]
    fn firmware_json() {
        let parsed = Firmware::parse(b"{\"mmi\": \"1.4.0\", \"lm\": \"1.8.23 (r5)\"}\0");
        assert_eq!(parsed.launch_monitor, Some(Version(1, 8, 23)));
        for bad in [&b""[..], b"1.8.23", b"{\"lm\": 5}", b"{\"lm\": \"x\"}"] {
            assert_eq!(Firmware::parse(bad).launch_monitor, None);
        }
        assert!(Version(1, 10, 0) > Version(1, 9, 9));
    }
}
