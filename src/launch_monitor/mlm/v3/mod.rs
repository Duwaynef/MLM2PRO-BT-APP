//! The shared V3 engine: the transports and session every unit that speaks
//! the "V3" API runs, whichever driver owns it.
//!
//! Two drivers run it, with [`identity::V3Identity`] telling it whose settings
//! and link cache to use: the MLM2XPRO driver, and the MLM2PRO driver for an
//! MLM2PRO on the V3 firmware (FW 6.0.9+).
//!
//! The V2 MLM2PRO protocol shares only the identifiers in [`super::ids`]. From the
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
//! An MLM2PRO on the V3 firmware (`MLM2-M2P...`, FW 6.0.9+) speaks the same
//! V3 API. It stays an MLM2PRO: the MLM2PRO driver runs this engine inside
//! itself with the MLM2PRO's settings ([`identity`]).
//!
//! Parts of the protocol are verified against a real unit (the 2026-12-20
//! log, FW 1.12.7: the handshake commands, the epoch time, the
//! zero-numbered answers) and parts are still unconfirmed on hardware — the
//! wire ids are cross-checked in the tests, but the authentication forms,
//! the CoAP exchange and the LAN seed probe have not been tried on a unit
//! yet.
//!
//! Not implemented: cloud activation, live cameras, the alignment wizard,
//! pause/resume and firmware updates.

pub mod ball;
pub mod files;
pub mod filter;
pub mod framing;
pub mod identity;
pub mod lan;
pub mod link;
pub mod link_health;
pub mod mode;
pub mod monitor;
pub mod protocol;
pub mod reprovision;
pub mod session;
pub mod shot;
pub mod state;
pub mod takeover;
pub mod trace;
pub mod usb;
pub mod wifi;
pub mod wifi_dns;

#[cfg(test)]
mod e2e_tests;

pub use identity::V3Identity;
pub use monitor::V3Monitor;
pub use takeover::{adopt_v3_unit, adopt_v3_usb_unit, choose_ble_engine, BleEngine, V3Takeover};
