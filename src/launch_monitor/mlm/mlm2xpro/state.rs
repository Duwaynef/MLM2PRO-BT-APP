//! What the MLM2XPRO settings section shows, kept in the generic
//! `UiState::monitor_state` slot.

use super::protocol::{BallAlignment, Tilt};

/// The connected unit; the default while there is none.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Mlm2xProState {
    pub unit: Option<ConnectedUnit>,
}

/// Empty and `None` while unknown.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ConnectedUnit {
    pub name: String,
    pub product: String,
    pub firmware: String,
    pub api_version: String,
    pub charging: bool,
    pub tilt: Option<Tilt>,
    pub ball: Option<BallAlignment>,
    pub last_carry_yards: Option<f64>,
}
