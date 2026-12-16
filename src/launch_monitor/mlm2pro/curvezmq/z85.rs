//! Z85 (RFC 32) codec used by ZeroMQ for `ZMQ_CURVE_SERVERKEY` and client keys.

use super::{CurveError, CURVE_KEY_LEN};

/// RFC 32 / ZeroMQ base 85 alphabet.
const Z85_ALPHABET: &[u8; 85] =
    b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-:+=^!/*?&<>()[]{}@%$#";

fn z85_value(byte: u8) -> Option<u32> {
    Z85_ALPHABET
        .iter()
        .position(|&c| c == byte)
        .map(|p| p as u32)
}

/// Encode `data` with the RFC 32 alphabet (4 octets -> 5 characters).
///
/// A trailing partial group is zero padded; callers that need a lossless
/// round trip must pass a multiple of 4 octets.
pub fn z85_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(4) * 5);
    for chunk in data.chunks(4) {
        let mut buf = [0u8; 4];
        buf[..chunk.len()].copy_from_slice(chunk);
        let mut value = u32::from_be_bytes(buf);
        let mut digits = [b'0'; 5];
        for slot in digits.iter_mut().rev() {
            *slot = Z85_ALPHABET[(value % 85) as usize];
            value /= 85;
        }
        out.push_str(std::str::from_utf8(&digits).unwrap_or("?????"));
    }
    out
}

/// Decode an arbitrary number of RFC 32 groups (5 characters -> 4 octets).
fn z85_decode_chunks(input: &str) -> Result<Vec<u8>, CurveError> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(5) {
        return Err(CurveError::Crypto(format!(
            "z85 input length {} is not a non-zero multiple of 5",
            bytes.len()
        )));
    }

    let mut out = Vec::with_capacity(bytes.len() / 5 * 4);
    for group in bytes.chunks(5) {
        let mut value: u32 = 0;
        for &c in group {
            let digit = z85_value(c).ok_or_else(|| {
                CurveError::Crypto(format!("invalid z85 character {:?}", c as char))
            })?;
            value = value
                .checked_mul(85)
                .and_then(|v| v.checked_add(digit))
                .ok_or_else(|| CurveError::Crypto("z85 group overflows 32 bits".to_string()))?;
        }
        out.extend_from_slice(&value.to_be_bytes());
    }
    Ok(out)
}

/// Decode a 40 character Z85 encoded Curve25519 public key.
pub fn z85_decode(s: &str) -> Result<[u8; CURVE_KEY_LEN], CurveError> {
    let bytes = s.as_bytes();
    if bytes.len() != 40 {
        return Err(CurveError::Crypto(format!(
            "z85 curve key must be 40 characters, got {}",
            bytes.len()
        )));
    }
    let raw = z85_decode_chunks(s)?;
    let mut out = [0u8; CURVE_KEY_LEN];
    out.copy_from_slice(&raw);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn z85_rfc32_test_vector() {
        let bytes: [u8; 8] = [0x86, 0x4F, 0xD2, 0x6F, 0xB5, 0x59, 0xF7, 0x5B];
        assert_eq!(z85_encode(&bytes), "HelloWorld");
        assert_eq!(
            z85_decode_chunks("HelloWorld").expect("decode"),
            bytes.to_vec()
        );
    }

    #[test]
    fn z85_roundtrip_and_validation() {
        let raw: Vec<u8> = (0..32u8).collect();
        let encoded = z85_encode(&raw);
        assert_eq!(encoded.len(), 40);
        let expected: [u8; CURVE_KEY_LEN] = raw.as_slice().try_into().expect("32 bytes");
        assert_eq!(z85_decode(&encoded).expect("decode"), expected);

        // Wrong length, unknown character and 32 bit overflow are all errors.
        assert!(z85_decode("tooshort").is_err());
        assert!(z85_decode(" ").is_err());
        assert!(z85_decode(&"#".repeat(40)).is_err());
    }
}
