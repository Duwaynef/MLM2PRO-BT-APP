//! Per-unit link data: what the bootstrap service issues for one unit and
//! `Settings.json` keeps between sessions.

use crate::settings::{deserialize_null_default, scramble_setting_value, unscramble_setting_value};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
    #[serde(
        rename = "SessionSecret",
        deserialize_with = "deserialize_null_default"
    )]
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

    /// The same licence: every key value equal (the CoAP state and the
    /// address aside).
    pub fn same_keys(&self, other: &Self) -> bool {
        self.comm_seed == other.comm_seed
            && self.exchange_blob == other.exchange_blob
            && self.session_seed_a == other.session_seed_a
            && self.session_seed_b == other.session_seed_b
    }

    /// The fields stored coded (`enc:<hex>`) on disk.
    pub fn coded_fields_mut(&mut self) -> [&mut String; 4] {
        [
            &mut self.comm_seed,
            &mut self.exchange_blob,
            &mut self.session_seed_a,
            &mut self.session_seed_b,
        ]
    }
}

/// Every coded field of every profile in a `KmsCache` map.
pub fn link_cache_coded_values_mut(
    cache: &mut BTreeMap<String, LinkProfile>,
) -> impl Iterator<Item = &mut String> {
    cache.values_mut().flat_map(LinkProfile::coded_fields_mut)
}

/// Turn every value into its on-disk `enc:<hex>` form.
pub fn scramble_values<'a>(values: impl Iterator<Item = &'a mut String>) -> Result<()> {
    for value in values {
        *value = scramble_setting_value(value)?;
    }
    Ok(())
}

/// Undo [`scramble_values`]. Returns whether any value was stored as plain,
/// so the file has to be saved again.
pub fn unscramble_values<'a>(values: impl Iterator<Item = &'a mut String>) -> bool {
    let mut had_plaintext = false;
    for value in values {
        let (plain, was_plaintext) = unscramble_setting_value(value);
        *value = plain;
        had_plaintext |= was_plaintext;
    }
    had_plaintext
}
