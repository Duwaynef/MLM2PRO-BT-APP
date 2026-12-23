//! OpenConnect TCP simulator bridge (GSPro / Infinite Tees / Pureplay) and
//! optional API relay.
//!
//! Split into focused submodules:
//! - `protocol`: Wire schemas, SGO payload formatting, normalization helpers,
//!   and the bounded byte-level streaming [`JsonObjectFramer`].
//! - `client`: [`OpenConnectManager`] TCP client lifecycle, SGO spoof keepalive,
//!   shot transmission, and incoming GSPro status/club/arming handling.
//! - `discovery`: which known simulators listen on this computer, without
//!   connecting to them.
//! - `relay`: [`OpenConnectRelay`] TCP fan-out/fan-in server for secondary OpenConnect
//!   tools sharing the active GSPro session.
//! - `network_search`: user-started search for simulators on the computer's own
//!   private networks; the connections it keeps can be handed to the client.
//! - `tester`: stand-in simulator for trying the app without one.

pub(crate) mod client;
pub mod discovery;
pub(crate) mod incoming;
pub mod network_search;
pub(crate) mod protocol;
pub(crate) mod relay;
pub(crate) mod scenario;
pub(crate) mod status;
pub mod tester;

pub use client::*;
pub use discovery::{FoundSimulator, SimulatorTarget};
pub use protocol::*;
