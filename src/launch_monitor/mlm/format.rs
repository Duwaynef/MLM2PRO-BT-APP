//! Transform and hex helpers of the MLM protocols. The transform code lives
//! in [`crate::transform`].

pub use crate::transform::{
    unscramble, unscramble_with_offset, unscramble_slice, scramble,
    scramble_with_offset, scramble_slice, APP_SEED,
};
use anyhow::{anyhow, Result};

pub fn bytes_to_upper_hex(bytes: &[u8]) -> String {
    hex::encode_upper(bytes)
}

pub fn hex_to_bytes_lenient(input: &str) -> Result<Vec<u8>> {
    let cleaned: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != ':')
        .collect();
    if !cleaned.len().is_multiple_of(2) {
        return Err(anyhow!(
            "hex string must have an even number of characters (got {})",
            cleaned.len()
        ));
    }
    hex::decode(&cleaned).map_err(|e| anyhow!("invalid hex string: {e}"))
}
