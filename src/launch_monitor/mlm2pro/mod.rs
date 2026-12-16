//! Everything specific to the Rapsodo MLM2PRO.
//!
//! [`Mlm2ProMonitor`] is the driver the rest of the app uses. It
//! picks between two transports according to [`ConnectionMode`]:
//!
//! * [`bluetooth`] - 3rd-party BLE, with [`crypto`] and [`web_api`] for the
//!   authorization;
//! * [`native_ble`] - provisioning over BLE, then a Wi-Fi session through
//!   [`rdc_zmq`] (FW 4.x, on top of [`curvezmq`] and [`kms`]) or [`rhost`]
//!   (FW 3.x).
//!
//! [`alignment`] holds the camera stream and tilt protocol, [`file_transfer`]
//! the shot clip downloads, [`riff`] the `9002 MLMRiffReady` Impact Vision
//! archives, [`state`] what the MLM2PRO windows display.

pub mod alignment;
pub mod bluetooth;
pub mod crypto;
pub mod curvezmq;
pub mod file_transfer;
pub mod filter;
pub mod kms;
mod mode;
mod monitor;
pub mod native_ble;
pub mod native_crypto;
pub mod rdc_zmq;
pub mod riff;
pub mod rhost;
pub mod settings;
pub mod state;
pub mod ui;
pub mod web_api;

pub use mode::{ConnectionMode, WifiMode};
pub use monitor::{Mlm2ProCommand, DESCRIPTOR};
pub use state::{Mlm2ProContext, Mlm2ProView, LM_STATUS_ALIGN_UNIT, LM_STATUS_CONNECTED};
