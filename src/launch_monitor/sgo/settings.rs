//! SGO settings, stored as `Monitors.SquareGolf` in `Settings.json`.

use super::clubs::{Handed, Model};
use super::protocol::SpinMode;
use crate::ui::window_place::{Corner, SavedPlace};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// A unit further off than this has to be turned, not corrected for.
pub const MAX_TARGET_ANGLE: f64 = 5.0;

/// Stored by name, so renaming a variant breaks saved settings.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum ModelSelection {
    /// Decided by what the unit advertises.
    #[default]
    Automatic,
    Home,
    Omni,
}

impl ModelSelection {
    pub const ALL: [Self; 3] = [Self::Automatic, Self::Home, Self::Omni];

    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic",
            Self::Home => "Home",
            Self::Omni => "Omni (Untested)",
        }
    }

    pub fn resolve(self, advertised: Model) -> Model {
        match self {
            Self::Automatic => advertised,
            Self::Home => Model::Home,
            Self::Omni => Model::Omni,
        }
    }
}

/// Stored by name, so renaming a variant breaks saved settings.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum SpinSource {
    #[default]
    Measured,
    Calculated,
}

impl SpinSource {
    pub const ALL: [Self; 2] = [Self::Measured, Self::Calculated];

    pub fn label(self) -> &'static str {
        match self {
            Self::Measured => "Measured",
            Self::Calculated => "Calculated",
        }
    }
}

impl From<SpinSource> for SpinMode {
    fn from(source: SpinSource) -> Self {
        match source {
            SpinSource::Measured => Self::Measured,
            SpinSource::Calculated => Self::Calculated,
        }
    }
}

/// Stored by name, so renaming a variant breaks saved settings.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum HandSelection {
    /// The hand the simulator reports.
    #[default]
    FollowSimulator,
    Right,
    Left,
}

impl HandSelection {
    pub const ALL: [Self; 3] = [Self::FollowSimulator, Self::Right, Self::Left];

    pub fn label(self) -> &'static str {
        match self {
            Self::FollowSimulator => "Follow simulator",
            Self::Right => "Right",
            Self::Left => "Left",
        }
    }

    /// The hand to send the unit: the pick, or what the simulator reports.
    pub fn resolve(self, reported: Handed) -> Handed {
        match self {
            Self::FollowSimulator => reported,
            Self::Right => Handed::Right,
            Self::Left => Handed::Left,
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
pub struct SgoSettings {
    #[serde(deserialize_with = "known_or_default")]
    pub model: ModelSelection,
    #[serde(deserialize_with = "known_or_default")]
    pub spin_source: SpinSource,
    /// The hand sent to the unit, or `FollowSimulator` for the one the
    /// simulator reports.
    #[serde(deserialize_with = "known_or_default")]
    pub hand: HandSelection,
    /// Tell the unit which club the simulator has selected.
    pub send_club_selection: bool,
    /// Drop full shots that come without any spin instead of sending them on.
    pub discard_shots_without_spin: bool,
    /// Keep the ball position window open while the unit waits for the ball to
    /// be placed.
    pub show_ball_position: bool,
    /// Where the user left that window. Not on the Settings page.
    pub ball_window: SavedPlace,
    /// The same for the Alignment window.
    pub alignment_window: SavedPlace,
    /// Where the target is, in degrees to the right of where the unit points.
    /// Set in the Alignment window, not on the Settings page.
    pub target_angle: f64,
}

impl Default for SgoSettings {
    fn default() -> Self {
        Self {
            model: ModelSelection::default(),
            spin_source: SpinSource::default(),
            hand: HandSelection::default(),
            send_club_selection: true,
            discard_shots_without_spin: false,
            show_ball_position: true,
            ball_window: SavedPlace::default(),
            alignment_window: SavedPlace {
                corner: Corner::Center,
                ..SavedPlace::default()
            },
            target_angle: 0.0,
        }
    }
}

impl SgoSettings {
    /// The target angle, whatever the settings file says.
    pub fn target_angle(&self) -> f64 {
        if self.target_angle.abs() <= MAX_TARGET_ANGLE {
            self.target_angle
        } else {
            0.0
        }
    }

    /// Take over what the user can edit on the Settings page.
    pub fn merge_draft(&mut self, draft: &Self) {
        self.model = draft.model;
        self.spin_source = draft.spin_source;
        self.hand = draft.hand;
        self.send_club_selection = draft.send_club_selection;
        self.discard_shots_without_spin = draft.discard_shots_without_spin;
        self.show_ball_position = draft.show_ball_position;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_names_and_keys_do_not_reset_the_rest() {
        let json = serde_json::json!({
            "Model": "Pro", "SpinSource": null, "Hand": "Southpaw", "SendClubSelection": false, "Later": 1
        });
        let settings: SgoSettings = serde_json::from_value(json).unwrap();
        assert_eq!(settings.model, ModelSelection::Automatic);
        assert_eq!(settings.spin_source, SpinSource::Measured);
        assert_eq!(settings.hand, HandSelection::FollowSimulator);
        assert!(!settings.send_club_selection);
        let angle = |target_angle| {
            SgoSettings {
                target_angle,
                ..settings.clone()
            }
            .target_angle()
        };
        assert_eq!(
            (angle(-4.2), angle(50.0), angle(f64::NAN)),
            (-4.2, 0.0, 0.0)
        );
    }

    #[test]
    fn hand_overrides_the_simulator_only_when_picked() {
        assert_eq!(HandSelection::default(), HandSelection::FollowSimulator);
        // Following sends through whatever the simulator says.
        assert_eq!(
            HandSelection::FollowSimulator.resolve(Handed::Left),
            Handed::Left
        );
        assert_eq!(
            HandSelection::FollowSimulator.resolve(Handed::Right),
            Handed::Right
        );
        // A pick wins over the simulator, whichever way it reported.
        for (pick, expected) in [
            (HandSelection::Right, Handed::Right),
            (HandSelection::Left, Handed::Left),
        ] {
            assert_eq!(pick.resolve(Handed::Left), expected, "{pick:?}");
            assert_eq!(pick.resolve(Handed::Right), expected, "{pick:?}");
        }
        // Stored by name, and a name this version knows comes back.
        let json = serde_json::json!({ "Hand": "Left" });
        let settings: SgoSettings = serde_json::from_value(json).unwrap();
        assert_eq!(settings.hand, HandSelection::Left);
    }
}
