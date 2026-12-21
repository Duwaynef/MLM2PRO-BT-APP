//! The MLM2XPRO, which speaks the "V3" API.
//!
//! Apart from the identifiers in [`super::ids`] it shares nothing with the
//! MLM2PRO driver: commands, events and Bluetooth framing all differ. From the
//! wire up:
//!
//! * [`framing`] - splitting messages into Bluetooth packets and back;
//! * [`protocol`] - ids, envelopes and payloads;
//! * [`session`] - one connection's conversation, without I/O;
//! * [`link`] - the task running a [`session`] over an open Bluetooth connection;
//! * [`monitor`] - finding the unit, reconnecting, and the driver itself;
//! * [`shot`] - unit numbers to what simulators expect.
//!
//! The experimental Wi-Fi and USB modes run the same [`session`] over the
//! MLM2PRO's LAN stack instead of Bluetooth:
//!
//! * [`mode`] - which transport is in use;
//! * [`wifi`] - joining Wi-Fi over V3 Bluetooth, and learning the unit's
//!   address ([`wifi_dns`] is its mDNS service browse);
//! * [`lan`] - the CurveZMQ data plane, authentication and teardown;
//! * [`usb`] - finding the link the unit serves over USB-C;
//! * [`files`] - event 2038 FileReady -> shot video downloads;
//! * [`trace`] - the trace log for remote debugging, with its redaction.
//!
//! The protocol comes from static analysis of the vendor's 2.1.3 app. Parts
//! of it are verified against a real unit (the 2026-12-20 log, FW 1.12.7:
//! the handshake commands, the epoch time, the zero-numbered answers) and
//! parts are still unconfirmed on hardware — the wire ids were cross-checked
//! against the vendor library's disassembly, but the authentication forms,
//! the CoAP exchange and the LAN seed probe have not been tried on a unit
//! yet.
//!
//! Not implemented: cloud activation, live cameras, the alignment wizard,
//! pause/resume and firmware updates.

mod files;
pub(crate) mod filter;
mod framing;
mod lan;
mod link;
pub mod mode;
mod monitor;
mod protocol;
mod session;
pub mod settings;
mod shot;
mod state;
mod trace;
mod ui;
mod usb;
mod wifi;
mod wifi_dns;

#[cfg(test)]
mod e2e_tests;

pub use monitor::DESCRIPTOR;