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

/// Wire values of `SetSessionInfo` (10008) `SessionType`, from the decompiled
/// official FW6 app (Rapsodo+ Golf, `defpackage/ad.java:22-26`). The official
/// app sends Indoor (0) or Outdoor (1) in normal play, never Putting (3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum AlgoMode {
    #[default]
    Indoor = 0,
    Outdoor = 1,
    // The two codes the unit's protocol has that this app never sends: they
    // pin the wire table the docs quote, and old FW 4 files can still hold
    // them as the stored `AlgoMode` — [`AlgoMode::from_setting`] folds both
    // to Indoor, so nothing else may construct them.
    #[allow(dead_code)]
    DrySwing = 2,
    #[allow(dead_code)]
    Putting = 3,
}

impl AlgoMode {
    /// The wire code sent in `SetSessionInfo` `SessionType`.
    pub fn code(self) -> u8 {
        self as u8
    }

    /// Map a stored setting value to the two modes the app offers and sends:
    /// Outdoor (1) stays Outdoor; everything else (DrySwing, Putting, legacy
    /// or unknown values) maps to Indoor (0).
    pub fn from_setting(value: i32) -> Self {
        if value == 1 {
            Self::Outdoor
        } else {
            Self::Indoor
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Indoor => "Indoor",
            Self::Outdoor => "Outdoor",
            Self::DrySwing => "Dry Swing",
            Self::Putting => "Putting",
        }
    }
}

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
