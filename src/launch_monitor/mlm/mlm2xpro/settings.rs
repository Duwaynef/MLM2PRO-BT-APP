//! MLM2XPRO settings, stored as `Monitors.Mlm2xPro` in `Settings.json`.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// The V3 codes, which differ from the MLM2PRO's. Stored by name, so renaming
/// a variant breaks saved settings.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum BallType {
    #[default]
    Premium,
    Range,
    TitleistProV1,
    TitleistProV1X,
    CallawayChromeSoftX,
    CallawayChromeTour,
}

impl BallType {
    pub const ALL: [Self; 6] = [
        Self::Premium,
        Self::Range,
        Self::TitleistProV1,
        Self::TitleistProV1X,
        Self::CallawayChromeSoftX,
        Self::CallawayChromeTour,
    ];

    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Premium => "Premium",
            Self::Range => "Range",
            Self::TitleistProV1 => "Titleist Pro V1",
            Self::TitleistProV1X => "Titleist Pro V1x",
            Self::CallawayChromeSoftX => "Callaway Chrome Soft X",
            Self::CallawayChromeTour => "Callaway Chrome Tour",
        }
    }
}

/// What the unit is told the session is for. Stored by name.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum SessionType {
    Default,
    DrivingRange,
    TargetRange,
    #[default]
    Courses,
}

impl SessionType {
    pub const ALL: [Self; 4] = [
        Self::Default,
        Self::DrivingRange,
        Self::TargetRange,
        Self::Courses,
    ];

    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::DrivingRange => "Driving Range",
            Self::TargetRange => "Target Range",
            Self::Courses => "Courses",
        }
    }
}

/// A name only a newer version knows gets the default instead of resetting the
/// whole settings file.
fn known_or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + serde::de::DeserializeOwned,
{
    let raw = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_default())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Mlm2xProSettings {
    /// Also connect to devices whose name contains this.
    pub device_name_filter: String,
    #[serde(deserialize_with = "known_or_default")]
    pub ball_type: BallType,
    #[serde(deserialize_with = "known_or_default")]
    pub session_type: SessionType,
    /// Air pressure in hPa and temperature in °C.
    pub barometer: f64,
    pub temperature: f64,
    /// Tell the unit which club the simulator has selected.
    pub send_club_selection: bool,
    /// Seconds until the unit sleeps and switches off. Zero for either leaves
    /// the unit's own times.
    pub sleep_seconds: u32,
    pub turn_off_seconds: u32,
}

impl Default for Mlm2xProSettings {
    fn default() -> Self {
        Self {
            device_name_filter: String::new(),
            ball_type: BallType::default(),
            session_type: SessionType::default(),
            barometer: 1013.25,
            temperature: 21.0,
            send_club_selection: true,
            sleep_seconds: 0,
            turn_off_seconds: 0,
        }
    }
}

impl Mlm2xProSettings {
    /// Take over what the user can edit on the Settings page.
    pub fn merge_draft(&mut self, draft: &Self) {
        self.clone_from(draft);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_pascal_case_and_bad_names_reset_only_themselves() {
        let json = serde_json::to_value(Mlm2xProSettings::default()).unwrap();
        for key in [
            "DeviceNameFilter",
            "BallType",
            "SessionType",
            "Barometer",
            "Temperature",
            "SendClubSelection",
            "SleepSeconds",
            "TurnOffSeconds",
        ] {
            assert!(json.get(key).is_some(), "{key}");
        }
        let json = serde_json::json!({
            "BallType": "Square", "SessionType": null, "Temperature": 5.0, "Later": 1
        });
        let settings: Mlm2xProSettings = serde_json::from_value(json).unwrap();
        assert_eq!(settings.ball_type, BallType::Premium);
        assert_eq!(settings.session_type, SessionType::Courses);
        assert_eq!(settings.temperature, 5.0);
    }
}
