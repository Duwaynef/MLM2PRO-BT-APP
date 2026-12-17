//! The app-wide byte transform behind every coded `enc:<hex>` value in
//! `Settings.json`.
//!
//! `APP_SEED` and `APP_OFFSET` must never change: existing settings files could
//! no longer be read back.

use aes::Aes256;
use anyhow::{anyhow, Result};
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};

type Scrambler = cbc::Encryptor<Aes256>;
type Unscrambler = cbc::Decryptor<Aes256>;

/// XOR mask that keeps the bytes below from appearing verbatim in source.
/// Obfuscation only, not protection.
const MASK: u8 = 0x5A;

const fn unmask<const N: usize>(mut bytes: [u8; N]) -> [u8; N] {
    let mut i = 0;
    while i < N {
        bytes[i] ^= MASK;
        i += 1;
    }
    bytes
}

pub const APP_OFFSET: [u8; 16] = unmask([
    0x37, 0x74, 0x08, 0x49, 0x7b, 0x68, 0x5e, 0x1f, 0x35, 0x76, 0x23, 0x12, 0x4a, 0x3f, 0x37, 0x18,
]);

pub const APP_SEED: [u8; 32] = unmask([
    0x40, 0x42, 0x5b, 0x7c, 0xa3, 0xc0, 0x66, 0x65, 0xcf, 0xe3, 0x97, 0xcc, 0x24, 0xfa, 0x7c, 0x67,
    0x03, 0x9d, 0x1e, 0xd6, 0xa5, 0x4f, 0xa0, 0xd9, 0x6d, 0xff, 0x23, 0xa0, 0x6b, 0x23, 0xb3, 0x4f,
]);

pub fn scramble_with_offset(input: &[u8], key: &[u8; 32], iv: &[u8; 16]) -> Result<Vec<u8>> {
    let enc = Scrambler::new_from_slices(key, iv)
        .map_err(|e| anyhow!("invalid seed/offset for scramble: {e}"))?;
    Ok(enc.encrypt_padded_vec_mut::<Pkcs7>(input))
}

pub fn unscramble_with_offset(input: &[u8], key: &[u8; 32], iv: &[u8; 16]) -> Result<Vec<u8>> {
    if input.is_empty() {
        return Err(anyhow!("empty scrambled data"));
    }
    if !input.len().is_multiple_of(16) {
        return Err(anyhow!(
            "scrambled data length {} is not a multiple of 16 bytes",
            input.len()
        ));
    }
    let dec = Unscrambler::new_from_slices(key, iv)
        .map_err(|e| anyhow!("invalid seed/offset for unscramble: {e}"))?;
    dec.decrypt_padded_vec_mut::<Pkcs7>(input)
        .map_err(|e| anyhow!("unscramble failed: {e}"))
}

pub fn scramble(input: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    scramble_with_offset(input, key, &APP_OFFSET)
}

pub fn unscramble(input: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    unscramble_with_offset(input, key, &APP_OFFSET)
}

pub fn scramble_slice(input: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    let key_arr: &[u8; 32] = key
        .try_into()
        .map_err(|_| anyhow!("seed must be 32 bytes (got {})", key.len()))?;
    scramble(input, key_arr)
}

pub fn unscramble_slice(input: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    let key_arr: &[u8; 32] = key
        .try_into()
        .map_err(|_| anyhow!("seed must be 32 bytes (got {})", key.len()))?;
    unscramble(input, key_arr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scramble_roundtrip() {
        let scrambled = scramble(b"hello mlm2pro", &APP_SEED).unwrap();
        let unscrambled = unscramble(&scrambled, &APP_SEED).unwrap();
        assert_eq!(unscrambled, b"hello mlm2pro");
    }

    /// Known-answer vector pinning the exact unmasked seed and offset bytes.
    #[test]
    fn app_seed_known_answer() {
        let coded = scramble(b"mlm2pro-kat", &APP_SEED).unwrap();
        assert_eq!(hex::encode(coded), "dccf02b3ce099fbc250ed3d9d2f11d56");
    }
}
