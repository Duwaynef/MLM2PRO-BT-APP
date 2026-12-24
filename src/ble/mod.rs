//! Device-agnostic BLE transport helpers shared by every launch monitor driver.
//!
//! Nothing here knows about a specific product: a driver describes its device
//! with a [`DeviceFilter`] and gets discovery ranking ([`scan`]), scanning and
//! connecting ([`connect`]) and GATT write helpers ([`gatt`]) in return.

mod bond;
pub mod bond_policy;
mod connect;
pub mod filter;
mod gatt;
mod pair_agent;
mod scan;
#[cfg_attr(not(windows), allow(dead_code))]
mod win_diag;

#[allow(unused_imports)]
pub use bond::{
    is_mlm_pairing_name, pair_ble_device, requires_encryption, spawn_unpair_all_mlm,
    unpair_all_mlm_blocking, PairOutcome, UnpairBatchResult, UnpairEntry, MLM_PAIRING_PREFIX,
    PAIR_HINT,
};
#[allow(unused_imports)]
pub use connect::{
    clear_bluez_cache, close_link, close_link_within, is_connected, is_service_discovery_timeout,
    open_link, open_link_with, BleCentral, FoundDevice, FreshNameWait, LinkSpec, Needed,
    ScanOptions, StaleBondRetry, STALE_BOND_HINT,
};
pub use filter::{DeviceFilter, ManufacturerDataMatch, MatchStrength};
pub use gatt::{
    format_bytes_dec, is_link_closed, write_characteristic_with_fallback, WriteOutcome,
};
#[cfg(test)]
pub(crate) use scan::NAME_MATCH_GRACE;
pub use scan::{
    peripheral_local_name, peripheral_name, rank_known_peripherals, read_gap_name, ScanCandidates,
};
