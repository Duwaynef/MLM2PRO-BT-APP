//! Device-agnostic BLE transport helpers shared by every launch monitor driver.
//!
//! Nothing here knows about a specific product: a driver describes its device
//! with a [`DeviceFilter`] and gets discovery ranking ([`scan`]), scanning and
//! connecting ([`connect`]) and GATT write helpers ([`gatt`]) in return.

mod connect;
pub mod filter;
mod gatt;
mod scan;

pub use connect::{close_link, is_connected, open_link, BleCentral, FoundDevice};
pub use filter::{DeviceFilter, ManufacturerDataMatch, MatchStrength};
pub use gatt::{format_bytes_dec, write_characteristic_with_fallback, WriteOutcome};
#[cfg(test)]
pub(crate) use scan::NAME_MATCH_GRACE;
pub use scan::{peripheral_local_name, peripheral_name, rank_known_peripherals, ScanCandidates};
