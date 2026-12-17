//! The MLM2XPRO, which speaks the "V3" API.
//!
//! Apart from the identifiers in [`super::ids`] it shares nothing with the
//! MLM2PRO driver: commands, events and Bluetooth framing all differ. From the
//! wire up:
//!
//! * [`framing`] - splitting messages into Bluetooth packets and back;
//! * [`protocol`] - ids, envelopes and payloads;
//! * [`session`] - one connection's conversation, without I/O;
//! * [`link`] - the task running a [`session`] over an open connection;
//! * [`monitor`] - finding the unit, reconnecting, and the driver itself;
//! * [`shot`] - unit numbers to what simulators expect.
//!
//! The protocol comes from static analysis of the vendor's 2.1.3 app and
//! has **not been verified against a unit**.
//!
//! Not implemented: Wi-Fi/LAN, cloud activation, video and file downloads,
//! alignment windows, pause/resume and firmware updates.

mod filter;
mod framing;
mod link;
mod monitor;
mod protocol;
mod session;
pub mod settings;
mod shot;
mod state;
mod ui;

pub use monitor::DESCRIPTOR;
