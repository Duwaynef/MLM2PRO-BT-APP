//! What the Square Golf settings panel shows, kept in the generic
//! `UiState::monitor_state` slot.

use super::clubs::{BallPosition, Model};
use super::protocol::{BallStatus, SpinMode};
use super::session::Stick;

/// The connected unit; the default while there is none.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SquareGolfState {
    pub unit: Option<ConnectedUnit>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConnectedUnit {
    pub model: Model,
    /// Display strings; empty when unknown.
    pub firmware: String,
    pub os_version: String,
    /// The mode in use, which is not always the one selected.
    pub spin: SpinMode,
    /// Armed and waiting for a ball or a shot.
    pub waiting: bool,
    pub ball: BallStatus,
    pub ball_position: Option<BallPosition>,
    /// The unit looks for the alignment stick.
    pub aligning: bool,
    pub stick: Option<Stick>,
}
