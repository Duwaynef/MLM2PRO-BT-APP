//! 3rd-party BLE handshake packet builders.
//!
//! The transform and hex helpers of [`crate::launch_monitor::mlm::format`]
//! are re-exported here for the MLM2PRO protocol code.

pub use crate::launch_monitor::mlm::format::*;
use crate::launch_monitor::mlm2pro::settings::BallType;
use anyhow::{anyhow, Result};

pub const HANDSHAKE_TYPE_BYTES: [u8; 2] = [0, 1];

pub fn build_handshake_request(key: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 2 + 32);
    out.extend_from_slice(&1_i32.to_le_bytes());
    out.extend_from_slice(&HANDSHAKE_TYPE_BYTES);
    out.extend_from_slice(key);
    out
}

pub fn extract_seed_from_handshake_request(input: &[u8]) -> Option<Vec<u8>> {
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

/// What the unit is configured with: version, ball, flight (0 = limited, 1 =
/// outdoors), air pressure, temperature and the user's code. See "Write
/// Configuration" in `mlm2pro.md`.
pub fn build_initial_parameters(code: &str, ball: BallType) -> Result<Vec<u8>> {
    let trimmed = code.trim();
    let code_val: i64 = trimmed
        .parse()
        .map_err(|e| anyhow!("invalid numeric code (len={}): {e}", trimmed.len()))?;
    let mut out = Vec::with_capacity(18);
    out.extend_from_slice(&[1, ball.wire_id() as u8, 0, 0]);
    out.extend_from_slice(&air_pressure_bytes(0.0));
    out.extend_from_slice(&temperature_bytes(15.0));
    out.extend_from_slice(&code_val.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_packet_layout_and_seed_extraction() {
        let req = build_handshake_request(&APP_SEED);
        assert_eq!(req.len(), 38);
        assert_eq!(&req[0..6], &[1, 0, 0, 0, 0, 1]);
        let extracted = extract_seed_from_handshake_request(&req).unwrap();
        assert_eq!(extracted.as_slice(), &APP_SEED);
        assert!(extract_seed_from_handshake_request(&[0u8; 38]).is_none());
        assert!(extract_seed_from_handshake_request(&[1, 0, 0, 0, 0, 1, 9]).is_none());
    }

    #[test]
    fn initial_parameters_bytes_match_csharp() {
        let p = air_pressure_bytes(0.0);
        // 1013.25 * 0.1 = 101.325; (101.325 - 50.0) * 1000 = 51325 -> signed i16 truncates 51325 -> -14211 (0xC87D) -> [0x7D, 0xC8]
        assert_eq!(p, (51325_i32 as i16).to_le_bytes());

        let t = temperature_bytes(15.0);
        assert_eq!(t, 1500_i16.to_le_bytes());

        for (ball, id) in [
            (BallType::Premium, 0),
            (BallType::Range, 1),
            (BallType::ProV1, 3),
        ] {
            let params = build_initial_parameters("12345678", ball).unwrap();
            assert_eq!(params[..4], [1, id, 0, 0], "{ball:?}");
        }
        // The default is what the C# app always sent.
        let params = build_initial_parameters("12345678", BallType::default()).unwrap();
        assert_eq!(params.len(), 18);
        assert_eq!(&params[0..4], &[1, 2, 0, 0]);
        assert_eq!(&params[4..6], &p);
        assert_eq!(&params[6..8], &t);
        assert_eq!(&params[8..16], &12345678_i64.to_le_bytes());
        assert_eq!(&params[16..18], &[0, 0]);
    }

    #[test]
    fn invalid_code_error_never_leaks_input() {
        let bad = "super-bad-code-xxxxxxx";
        let err = build_initial_parameters(bad, BallType::default()).unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("super-bad-code-xxxxxxx"), "leaked: {msg}");
        assert!(msg.contains("len=22"), "missing len: {msg}");
    }

    #[test]
    fn extract_key_rejects_padded_and_wrong_header_requests() {
        let req = build_handshake_request(&APP_SEED);
        assert_eq!(req.len(), 38);

        // 39 bytes with a valid header (padded/extended variant) must be
        // rejected rather than silently truncated.
        let mut padded = req.clone();
        padded.push(0xAA);
        assert!(extract_seed_from_handshake_request(&padded).is_none());

        // 37 bytes with a valid header must be rejected.
        let mut short = req.clone();
        short.truncate(37);
        assert!(extract_seed_from_handshake_request(&short).is_none());

        // Correct length but corrupted header byte must be rejected.
        let mut bad_header = req.clone();
        bad_header[0] = 2;
        assert!(extract_seed_from_handshake_request(&bad_header).is_none());
        let mut bad_header = req;
        bad_header[5] = 0;
        assert!(extract_seed_from_handshake_request(&bad_header).is_none());
    }
}
