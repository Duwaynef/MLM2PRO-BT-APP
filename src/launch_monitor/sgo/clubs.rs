//! Club selection: simulator club names to the codes each model expects.
//!
//! The Omni's codes are published by the independent `allsquare` project,
//! which verified most of them on a real unit. The Home uses the same club
//! number and the category plus four, as recorded from a real unit.

use super::protocol::RawPosition;

/// Where the ball lies, in millimetres from the middle of the hitting zone,
/// seen from behind the ball.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BallPosition {
    /// Towards the target.
    pub forward: f64,
    pub right: f64,
}

/// Product family. They share the protocol apart from a few details.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Model {
    #[default]
    Home,
    Omni,
}

impl Model {
    pub fn name(self) -> &'static str {
        match self {
            Self::Home => "Square Golf Home",
            Self::Omni => "Square Golf Omni",
        }
    }

    /// Half the side of the square in which the ball has to lie, in millimetres.
    pub fn hitting_area_half(self) -> f64 {
        match self {
            Self::Home => 75.0,
            Self::Omni => 125.0,
        }
    }

    /// The Home's axes are confirmed on a unit, the Omni's are not.
    pub fn ball_position(self, raw: RawPosition) -> BallPosition {
        let (forward, right) = match self {
            Self::Home => (-raw.x, raw.y),
            Self::Omni => (raw.x, -raw.y),
        };
        BallPosition { forward, right }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Handed {
    #[default]
    Right,
    Left,
}

impl Handed {
    /// `None` if the simulator did not say.
    pub fn from_simulator(handed: &str) -> Option<Self> {
        match handed.trim().to_ascii_uppercase().as_str() {
            "RIGHT" | "RH" => Some(Self::Right),
            "LEFT" | "LH" => Some(Self::Left),
            _ => None,
        }
    }
}

/// `number` and `category` of the club command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClubCode {
    pub number: u8,
    pub category: u8,
}

/// A club the device has a code for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Club {
    Driver,
    /// 2 to 7.
    Wood(u8),
    /// 2 to 7.
    Hybrid(u8),
    /// 3 to 9.
    Iron(u8),
    PitchingWedge,
    GapWedge,
    SandWedge,
    LobWedge,
    Putter,
}

impl Club {
    /// Understands `DR`, `3W`, `7I`, `I7`, `PW`, `PT`, or a wedge's loft. A
    /// club the device does not have becomes the nearest one of its kind.
    pub fn from_simulator(code: &str) -> Option<Self> {
        let code = code.trim().to_ascii_uppercase();
        match code.as_str() {
            "DR" | "D" | "1W" | "W1" | "MD" => return Some(Self::Driver),
            "PW" => return Some(Self::PitchingWedge),
            "GW" | "AW" | "UW" => return Some(Self::GapWedge),
            "SW" => return Some(Self::SandWedge),
            "LW" => return Some(Self::LobWedge),
            "PT" | "P" => return Some(Self::Putter),
            _ => {}
        }
        let number: u8 = code
            .trim_matches(|c: char| c.is_ascii_alphabetic())
            .parse()
            .ok()?;
        let kind = code.trim_matches(|c: char| c.is_ascii_digit());
        match (kind, number) {
            ("W", 2..) => Some(Self::Wood(number.min(7))),
            ("H", 1..) => Some(Self::Hybrid(number.clamp(2, 7))),
            ("I", 1..) => Some(Self::Iron(number.clamp(3, 9))),
            ("", 40..=48) => Some(Self::PitchingWedge),
            ("", 49..=53) => Some(Self::GapWedge),
            ("", 54..=57) => Some(Self::SandWedge),
            ("", 58..=70) => Some(Self::LobWedge),
            _ => None,
        }
    }

    pub fn code(self, model: Model) -> ClubCode {
        let (number, omni_category) = match self {
            Self::Driver => (1, 0),
            Self::Wood(n) => (n, 1),
            Self::Hybrid(n) => (n + 10, 1),
            Self::Iron(n) => (n, 2),
            Self::PitchingWedge => (10, 2),
            Self::GapWedge => (11, 2),
            Self::SandWedge => (12, 2),
            Self::LobWedge => (13, 2),
            Self::Putter => (1, 3),
        };
        let category = match model {
            Model::Home => omni_category + 4,
            Model::Omni => omni_category,
        };
        ClubCode { number, category }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulator_clubs_map_to_the_published_omni_codes() {
        for (name, number, category) in [
            ("DR", 1, 0),
            ("3W", 3, 1),
            ("3H", 13, 1),
            ("5H", 15, 1),
            ("4I", 4, 2),
            ("9I", 9, 2),
            ("PW", 10, 2),
            ("GW", 11, 2),
            ("SW", 12, 2),
            ("LW", 13, 2),
            ("PT", 1, 3),
        ] {
            let club = Club::from_simulator(name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(club.code(Model::Omni), ClubCode { number, category });
            let home = ClubCode {
                number,
                category: category + 4,
            };
            assert_eq!(club.code(Model::Home), home, "{name}");
        }
    }

    #[test]
    fn other_spellings_and_missing_clubs() {
        assert_eq!(Club::from_simulator(" i7 "), Some(Club::Iron(7)));
        assert_eq!(Club::from_simulator("1I"), Some(Club::Iron(3)));
        assert_eq!(Club::from_simulator("9W"), Some(Club::Wood(7)));
        assert_eq!(Club::from_simulator("56"), Some(Club::SandWedge));
        for unknown in ["", "XX", "0I", "999I", "12", "W"] {
            assert_eq!(Club::from_simulator(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn handedness() {
        assert_eq!(Handed::from_simulator("LEFT"), Some(Handed::Left));
        assert_eq!(Handed::from_simulator("RH"), Some(Handed::Right));
        assert_eq!(Handed::from_simulator(""), None);
    }

    /// The order in which the clubs were selected during the recording.
    #[test]
    fn home_codes_match_the_recorded_session() {
        for (club, number, category) in [
            ("PT", 0x01, 7),
            ("DR", 0x01, 4),
            ("3W", 0x03, 5),
            ("3H", 0x0d, 5),
            ("5H", 0x0f, 5),
            ("4I", 0x04, 6),
            ("5I", 0x05, 6),
            ("6I", 0x06, 6),
            ("7I", 0x07, 6),
            ("8I", 0x08, 6),
            ("9I", 0x09, 6),
            ("PW", 0x0a, 6),
            ("GW", 0x0b, 6),
            ("SW", 0x0c, 6),
        ] {
            let code = Club::from_simulator(club).unwrap().code(Model::Home);
            assert_eq!(code, ClubCode { number, category }, "{club}");
        }
    }

    /// A putt hit 10.6 degrees left was next seen further on and to the left.
    #[test]
    fn a_home_ball_rolls_towards_the_target() {
        let at = |x, y| Model::Home.ball_position(RawPosition { x, y });
        let (before, after) = (at(-23.89, -3.67), at(-471.82, -95.36));
        let angle = (after.right - before.right).atan2(after.forward - before.forward);
        assert!((angle.to_degrees() + 10.6).abs() < 2.0, "{angle}");
    }
}
