//! AES-256-CBC helpers and the app-wide key behind every `enc:<hex>` secret in
//! `Settings.json`.
//!
//! `DEFAULT_KEY` and `IV` must never change: existing settings files could no
//! longer be decrypted.

use aes::Aes256;
use anyhow::{anyhow, Result};
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};

type Aes256CbcEnc = cbc::Encryptor<Aes256>;
type Aes256CbcDec = cbc::Decryptor<Aes256>;

/// XOR mask that keeps the IV/key bytes below from appearing verbatim in source.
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

pub const IV: [u8; 16] = unmask([
    0x37, 0x74, 0x08, 0x49, 0x7b, 0x68, 0x5e, 0x1f, 0x35, 0x76, 0x23, 0x12, 0x4a, 0x3f, 0x37, 0x18,
]);

pub const DEFAULT_KEY: [u8; 32] = unmask([
    0x40, 0x42, 0x5b, 0x7c, 0xa3, 0xc0, 0x66, 0x65, 0xcf, 0xe3, 0x97, 0xcc, 0x24, 0xfa, 0x7c, 0x67,
    0x03, 0x9d, 0x1e, 0xd6, 0xa5, 0x4f, 0xa0, 0xd9, 0x6d, 0xff, 0x23, 0xa0, 0x6b, 0x23, 0xb3, 0x4f,
]);

pub fn encrypt_aes256_cbc_with_iv(input: &[u8], key: &[u8; 32], iv: &[u8; 16]) -> Result<Vec<u8>> {
    let enc = Aes256CbcEnc::new_from_slices(key, iv)
        .map_err(|e| anyhow!("invalid key/iv for AES-256-CBC encrypt: {e}"))?;
    Ok(enc.encrypt_padded_vec_mut::<Pkcs7>(input))
}

pub fn decrypt_aes256_cbc_with_iv(input: &[u8], key: &[u8; 32], iv: &[u8; 16]) -> Result<Vec<u8>> {
    if input.is_empty() {
        return Err(anyhow!("empty ciphertext"));
    }
    if !input.len().is_multiple_of(16) {
        return Err(anyhow!(
            "ciphertext length {} is not a multiple of 16 bytes",
            input.len()
        ));
    }
    let dec = Aes256CbcDec::new_from_slices(key, iv)
        .map_err(|e| anyhow!("invalid key/iv for AES-256-CBC decrypt: {e}"))?;
    dec.decrypt_padded_vec_mut::<Pkcs7>(input)
        .map_err(|e| anyhow!("AES-256-CBC decrypt failed: {e}"))
}

pub fn encrypt_aes256_cbc(input: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    encrypt_aes256_cbc_with_iv(input, key, &IV)
}

pub fn decrypt_aes256_cbc(input: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    decrypt_aes256_cbc_with_iv(input, key, &IV)
}

pub fn encrypt_with_key_slice(input: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    let key_arr: &[u8; 32] = key
        .try_into()
        .map_err(|_| anyhow!("AES-256 key must be 32 bytes (got {})", key.len()))?;
    encrypt_aes256_cbc(input, key_arr)
}

pub fn decrypt_with_key_slice(input: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    let key_arr: &[u8; 32] = key
        .try_into()
        .map_err(|_| anyhow!("AES-256 key must be 32 bytes (got {})", key.len()))?;
    decrypt_aes256_cbc(input, key_arr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_roundtrip() {
        let encrypted = encrypt_aes256_cbc(b"hello mlm2pro", &DEFAULT_KEY).unwrap();
        let decrypted = decrypt_aes256_cbc(&encrypted, &DEFAULT_KEY).unwrap();
        assert_eq!(decrypted, b"hello mlm2pro");
    }

    /// Known-answer vector pinning the exact unmasked key and IV bytes.
    #[test]
    fn default_key_and_iv_known_answer() {
        let ct = encrypt_aes256_cbc(b"mlm2pro-kat", &DEFAULT_KEY).unwrap();
        assert_eq!(hex::encode(ct), "dccf02b3ce099fbc250ed3d9d2f11d56");
    }
}
