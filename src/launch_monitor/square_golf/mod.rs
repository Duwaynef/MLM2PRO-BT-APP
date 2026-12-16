//! Everything specific to Square Golf launch monitors: the Home and the Omni.
//!
//! Both speak the same plaintext Bluetooth protocol, with the differences
//! collected in [`clubs::Model`]. From the wire up:
//!
//! * [`protocol`] - encoding and decoding of single messages;
//! * [`clubs`] - simulator club names to the unit's codes;
//! * [`session`] - one connection's conversation, without I/O;
//! * [`link`] - the task running a [`session`] over an open connection;
//! * [`monitor`] - finding the unit, reconnecting, and the driver itself;
//! * [`shot`] - unit numbers to what simulators expect;
//! * [`ball_view`] - the window that shows where the ball lies;
//! * [`align_view`] - the window that measures the alignment stick.
//!
//! The protocol reference is `.agents/skills/ble-launch-monitor-8660/SKILL.md`.
//! Not implemented: firmware updates, the IR remote and the
//! Omni's display settings.

mod align_view;
mod ball_view;
pub mod clubs;
mod filter;
mod link;
mod monitor;
mod protocol;
mod session;
pub mod settings;
mod shot;
mod state;
mod ui;

pub use monitor::DESCRIPTOR;
