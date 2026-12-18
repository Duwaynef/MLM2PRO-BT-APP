//! Identifiers and built-in constants both MLM drivers use.

use crate::transform::{unscramble, APP_SEED};
use anyhow::Result;
use uuid::Uuid;

/// The primary GATT service of both the MLM2PRO and the MLM2XPRO.
pub const SERVICE_UUID: Uuid = Uuid::from_u128(0xDAF9B2A4_E4DB_4BE4_816D_298A050F25CD);

/// Static Base64-encoded 32-byte comm seed, stored scrambled (hex encoded).
pub const STATIC_COMM_SEED_HEX: &str = "4378809CEA3F022607EA0553772440B97ED4EB10CD134C8CD5BE4B4C993850E98BC4FE8D1DA577668A9CCFD2FA58E994";

/// *Static* peer id, stored scrambled (hex encoded).
pub const STATIC_PEER_ID_HEX: &str = "1465c38d9ad6526bfdbb9e968e003e4e70fce1e2e64911513b2c89a4cf2b160869bd3ba5408f3a326e3bd6ad02300d1f";

/// Decode a hex string and unscramble it with the app-wide seed.
pub fn unscramble_embedded(hex_str: &str) -> Result<Vec<u8>> {
    let bytes = hex::decode(hex_str.trim())?;
    unscramble(&bytes, &APP_SEED)
}
