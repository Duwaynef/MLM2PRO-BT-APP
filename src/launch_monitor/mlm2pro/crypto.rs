//! 3rd-party BLE authentication packet builders.
//!
//! The AES helpers live in [`crate::secrets`] and are re-exported here for the
//! MLM2PRO protocol code.

pub use crate::secrets::{
    decrypt_aes256_cbc, decrypt_aes256_cbc_with_iv, decrypt_with_key_slice, encrypt_aes256_cbc,
    encrypt_aes256_cbc_with_iv, encrypt_with_key_slice, DEFAULT_KEY,
};
use anyhow::{anyhow, Result};

pub const ENCRYPTION_TYPE_BYTES: [u8; 2] = [0, 1];

pub fn build_auth_request(key: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 2 + 32);
    out.extend_from_slice(&1_i32.to_le_bytes());
    out.extend_from_slice(&ENCRYPTION_TYPE_BYTES);
    out.extend_from_slice(key);
    out
}

pub fn extract_key_from_auth_request(input: &[u8]) -> Option<Vec<u8>> {
    const HEADER: [u8; 6] = [1, 0, 0, 0, 0, 1];
    if input.len() != HEADER.len() + 32 || input[..HEADER.len()] != HEADER {
        return None;
    }
    Some(input[HEADER.len()..].to_vec())
}

pub fn air_pressure_bytes(altitude_m: f64) -> [u8; 2] {
    let clamped_alt = if altitude_m.is_finite() {
        altitude_m.clamp(-1000.0, 20_000.0)
    } else {
        0.0
    };
    let d2 = clamped_alt * 0.0065;
    let val =
        ((((1.0 - (d2 / ((15.0 + d2) + 273.15))).powf(5.257) * 1013.25) * 0.1) - 50.0) * 1000.0;
    (val as i32 as i16).to_le_bytes()
}

pub fn temperature_bytes(temp_c: f64) -> [u8; 2] {
    let clamped = if temp_c.is_finite() {
        temp_c.clamp(-100.0, 100.0)
    } else {
        15.0
    };
    ((clamped * 100.0) as i32 as i16).to_le_bytes()
}

pub fn build_initial_parameters(token: &str) -> Result<Vec<u8>> {
    let trimmed = token.trim();
    let token_val: i64 = trimmed
        .parse()
        .map_err(|e| anyhow!("invalid numeric UserToken (len={}): {e}", trimmed.len()))?;
    let mut out = Vec::with_capacity(18);
    out.extend_from_slice(&[1, 2, 0, 0]);
    out.extend_from_slice(&air_pressure_bytes(0.0));
    out.extend_from_slice(&temperature_bytes(15.0));
    out.extend_from_slice(&token_val.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    Ok(out)
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_packet_layout_and_key_extraction() {
        let auth = build_auth_request(&DEFAULT_KEY);
        assert_eq!(auth.len(), 38);
        assert_eq!(&auth[0..6], &[1, 0, 0, 0, 0, 1]);
        let extracted = extract_key_from_auth_request(&auth).unwrap();
        assert_eq!(extracted.as_slice(), &DEFAULT_KEY);
        assert!(extract_key_from_auth_request(&[0u8; 38]).is_none());
        assert!(extract_key_from_auth_request(&[1, 0, 0, 0, 0, 1, 9]).is_none());
    }

    #[test]
    fn initial_parameters_bytes_match_csharp() {
        let p = air_pressure_bytes(0.0);
        // 1013.25 * 0.1 = 101.325; (101.325 - 50.0) * 1000 = 51325 -> signed i16 truncates 51325 -> -14211 (0xC87D) -> [0x7D, 0xC8]
        assert_eq!(p, (51325_i32 as i16).to_le_bytes());

        let t = temperature_bytes(15.0);
        assert_eq!(t, 1500_i16.to_le_bytes());

        let params = build_initial_parameters("12345678").unwrap();
        assert_eq!(params.len(), 18);
        assert_eq!(&params[0..4], &[1, 2, 0, 0]);
        assert_eq!(&params[4..6], &p);
        assert_eq!(&params[6..8], &t);
        assert_eq!(&params[8..16], &12345678_i64.to_le_bytes());
        assert_eq!(&params[16..18], &[0, 0]);
    }

    #[test]
    fn invalid_user_token_error_never_leaks_secret_text() {
        let err = build_initial_parameters("super-secret-bad-token").unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("super-secret-bad-token"), "leaked: {msg}");
        assert!(msg.contains("len=22"), "missing len: {msg}");
    }

    #[test]
    fn extract_key_rejects_padded_and_wrong_header_requests() {
        let auth = build_auth_request(&DEFAULT_KEY);
        assert_eq!(auth.len(), 38);

        // 39 bytes with a valid header (padded/extended variant) must be
        // rejected rather than silently truncated.
        let mut padded = auth.clone();
        padded.push(0xAA);
        assert!(extract_key_from_auth_request(&padded).is_none());

        // 37 bytes with a valid header must be rejected.
        let mut short = auth.clone();
        short.truncate(37);
        assert!(extract_key_from_auth_request(&short).is_none());

        // Correct length but corrupted header byte must be rejected.
        let mut bad_header = auth.clone();
        bad_header[0] = 2;
        assert!(extract_key_from_auth_request(&bad_header).is_none());
        let mut bad_header = auth;
        bad_header[5] = 0;
        assert!(extract_key_from_auth_request(&bad_header).is_none());
    }
}
