//! Everything specific to the MLM2PRO.
//!
//! [`Mlm2ProMonitor`] is the driver the rest of the app uses. It
//! picks between its transports according to [`ConnectionMode`]:
//!
//! * [`bluetooth`] - 3rd-party BLE, with [`packets`] and [`web_api`] for the
//!   handshake;
//! * [`native_ble`] - provisioning over BLE, then a Wi-Fi session through
//!   [`rdc_zmq`] (FW 4.x, on top of [`curvezmq`] and [`bootstrap`]) or [`rhost`]
//!   (FW 3.x);
//! * USB mode - no BLE and no Wi-Fi join: [`usb`] detects the unit's RNDIS
//!   link and [`native_ble`] runs the same FW 4.x handover against
//!   `192.168.36.1` (`native_ble/usb_link.rs`).
//!
//! An MLM2PRO on the V3 firmware (FW 6.0.9+) stays with this driver, which
//! runs the shared V3 engine for it ([`crate::launch_monitor::mlm::v3`]).
//!
//! [`alignment`] holds the camera stream and tilt protocol, [`file_transfer`]
//! the shot clip downloads, [`riff`] the `9002 MLMRiffReady` Impact Vision
//! archives, [`state`] what the MLM2PRO windows display.

pub mod alignment;
pub mod bluetooth;
pub mod filter;
mod mode;
mod monitor;
pub mod native_ble;
pub mod packets;
pub mod rdc_zmq;
pub mod riff;
pub mod rhost;
pub mod settings;
pub mod state;
pub mod ui;
pub mod usb;

pub mod web_api;

// Shared with the other MLM drivers, under the names this one uses.
pub use super::{curvezmq, bootstrap, native_format};
pub(crate) use super::file_transfer;

pub use mode::{ConnectionMode, WifiMode};
pub use monitor::{Mlm2ProCommand, DESCRIPTOR};
pub use state::{Mlm2ProContext, Mlm2ProView, LM_STATUS_ALIGN_UNIT, LM_STATUS_CONNECTED};
