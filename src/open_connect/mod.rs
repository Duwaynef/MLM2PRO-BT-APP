//! OpenConnect TCP simulator bridge (GSPro / Infinite Tees) and optional API relay.
//!
//! Split into three focused submodules:
//! - `protocol`: Wire schemas, SquareGolf payload formatting, normalization helpers,
//!   and the bounded byte-level streaming [`JsonObjectFramer`].
//! - `client`: [`OpenConnectManager`] TCP client lifecycle, SquareGolf spoof keepalive,
//!   shot transmission, and incoming GSPro status/club/arming handling.
//! - `relay`: [`OpenConnectRelay`] TCP fan-out/fan-in server for secondary OpenConnect
//!   tools sharing the active GSPro session.
//! - `tester`: stand-in simulator for trying the app without one.

mod client;
mod protocol;
mod relay;
pub mod tester;

pub use client::*;
pub use protocol::*;
