//! The V3 ball codes and the session type, shared by every unit on V3.

use serde::{Deserialize, Serialize};

/// The V3 codes, which differ from the MLM2PRO's. Stored by name, so renaming
/// a variant breaks saved settings.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum BallType {
    Premium,
    Range,
    TitleistProV1,
    TitleistProV1X,
    CallawayChromeSoftX,
    /// The default, from the maker's store page: the MLM2XPRO comes with the
    /// buyer's choice of Titleist Pro V1 or Callaway Chrome Tour RPT balls,
    /// and the Chrome Tour is the one new files start on. Stored files keep
    /// whatever they saved.
    #[default]
    CallawayChromeTour,
}

/// The session type the driver always sends: Courses. The setting is gone
/// from the page and the unit is simply told Courses; the wire value stays.
pub const SESSION_TYPE_COURSES: u8 = 3;

impl BallType {
    /// The menu order: the two balls the unit ships with first (the store
    /// offers the buyer a choice of one of them), then the rest. Display
    /// order only — the wire codes are the declaration's ordinals and never
    /// change with this list.
    pub const MENU_ORDER: [Self; 6] = [
        Self::TitleistProV1,
        Self::CallawayChromeTour,
        Self::TitleistProV1X,
        Self::CallawayChromeSoftX,
        Self::Range,
        Self::Premium,
    ];

    /// The wire code. The declaration order above is the protocol's; it is
    /// fixed and must never follow the menu order.
    pub fn code(self) -> u8 {
        self as u8
    }

    /// The marked balls: the makers' app names the Callaway and Titleist
    /// RPT balls as the ones that give spin (the same four this list has).
    pub fn is_rpt(self) -> bool {
        matches!(
            self,
            Self::CallawayChromeSoftX
                | Self::CallawayChromeTour
                | Self::TitleistProV1
                | Self::TitleistProV1X
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            // The makers' app names these as RPT balls (the dotted ones the
            // MLM2PRO reads); the stored enum names and wire codes stay as
            // they are.
            Self::Premium => "Premium (no markings)",
            Self::Range => "Range Ball",
            Self::TitleistProV1 => "Titleist Pro V1 (RPT)",
            Self::TitleistProV1X => "Titleist Pro V1x (RPT)",
            Self::CallawayChromeSoftX => "Callaway Chrome Soft X (RPT)",
            Self::CallawayChromeTour => "Callaway Chrome Tour (RPT)",
        }
    }
}
