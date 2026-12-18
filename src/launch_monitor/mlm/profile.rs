//! Per-unit link data: what the bootstrap service issues for one unit and
//! `Settings.json` keeps between sessions.

use crate::settings::deserialize_null_default;
use serde::{Deserialize, Serialize};

/// Cached per-unit values needed to resume a link to one unit.
///
/// The on-disk key names are part of the settings format and stay as they
/// have always been; only the Rust field names are internal.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase", default)]
pub struct LinkProfile {
    #[serde(rename = "CommKey", deserialize_with = "deserialize_null_default")]
    pub comm_seed: String,
    #[serde(rename = "DhData", deserialize_with = "deserialize_null_default")]
    pub exchange_blob: String,
    #[serde(rename = "SessionKey", deserialize_with = "deserialize_null_default")]
    pub session_seed_a: String,
    #[serde(rename = "SessionSecret", deserialize_with = "deserialize_null_default")]
    pub session_seed_b: String,
    pub coap_sent: bool,
    /// Internal-only: last LAN IP that unscrambled cleanly for this serial.
    /// Used for reconnect IP recovery when `ClientIpAddress` (0x0034) fails
    /// with a stale-material Unpad Error on FW 4.1.19 (Client mode).
    /// Deliberately has no UI field — it is never user-editable.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub last_known_ip: String,
}

impl LinkProfile {
    pub fn is_complete(&self) -> bool {
        !self.comm_seed.is_empty()
            && !self.exchange_blob.is_empty()
            && !self.session_seed_a.is_empty()
            && !self.session_seed_b.is_empty()
    }
}