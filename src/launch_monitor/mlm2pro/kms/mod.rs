//! # Rapsodo FW 4.x Key Management Service (KMS) client
//!
//! This module owns everything the application needs in order to talk to a
//! Rapsodo MLM2PRO running firmware 4.x:
//!
//! * Fetching per-serial KMS credentials from the partner KMS over HTTPS
//!   ([`fetch_kms_credentials`]).
//! * The device-side CoAP (`udp/5683`) bootstrap exchanges on `/cert` and
//!   `/dh` ([`upload_dh_data`]).
//! * The CurveZMQ server-key bootstrap over ZMTP 3.0 (`tcp/53560` / `:64660`),
//!   pure Rust on top of `crate::launch_monitor::mlm2pro::curvezmq::zmtp` ([`fetch_curve_server_key`],
//!   [`fetch_curve_server_key_on_port`]).
//!
//! ## Credential obfuscation
//!
//! No plaintext partner identifier, API key or secret key exists anywhere in
//! this source tree. All embedded constants below are stored AES-256-CBC
//! encrypted (hex encoded) and are only materialised in memory at call time
//! through `crate::secrets::decrypt_aes256_cbc`. Nothing in this module ever
//! logs a raw token, key or secret.

mod cloud;
mod coap;
mod zmtp_key;

/// The one and only KMS credential cache entry type.
///
/// Re-exported from `crate::settings` so this module and the settings
/// persistence layer share exactly the same type (no duplicated struct).
pub use crate::launch_monitor::mlm2pro::settings::CachedKmsCredentials;
pub use cloud::fetch_kms_credentials;
pub use coap::{upload_dh_data, COAP_PORT};
#[cfg(test)]
pub(crate) use zmtp_key::tests::serve_server_key;
pub use zmtp_key::{fetch_curve_server_key_on_port, ZMTP_PORT};

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Module-local result alias so callers do not have to spell out [`KmsError`].
pub type Result<T> = std::result::Result<T, KmsError>;

/// Errors produced by the KMS / CoAP / ZMTP bootstrap paths.
///
/// Deliberately *never* embeds response bodies that could contain keys, so it
/// is safe to display these to the user or to a log file.
#[derive(Debug)]
pub enum KmsError {
    /// The caller passed an unusable argument (e.g. empty serial).
    InvalidArgument(String),
    /// The partner credentials stored in the binary could not be decrypted.
    Crypto(String),
    /// `hex::decode` failed on one of the obfuscated constants.
    Hex(String),
    /// The decrypted bytes were not valid UTF-8.
    Utf8(String),
    /// Transport (HTTPS) failure.
    Http(String),
    /// A response could not be deserialised.
    Serialization(String),
    /// Socket / IO failure.
    Io(String),
    /// The peer did not answer within the configured timeout.
    Timeout,
    /// The peer answered, but with something we cannot use.
    UnexpectedResponse(String),
}

impl std::fmt::Display for KmsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KmsError::InvalidArgument(m) => write!(f, "invalid argument: {m}"),
            KmsError::Crypto(m) => write!(f, "credential decryption failed: {m}"),
            KmsError::Hex(m) => write!(f, "hex decoding failed: {m}"),
            KmsError::Utf8(m) => write!(f, "invalid utf-8: {m}"),
            KmsError::Http(m) => write!(f, "kms request failed: {m}"),
            KmsError::Serialization(m) => write!(f, "response parsing failed: {m}"),
            KmsError::Io(m) => write!(f, "i/o error: {m}"),
            KmsError::Timeout => write!(f, "operation timed out"),
            KmsError::UnexpectedResponse(m) => write!(f, "unexpected response: {m}"),
        }
    }
}

impl std::error::Error for KmsError {}

impl From<reqwest::Error> for KmsError {
    fn from(e: reqwest::Error) -> Self {
        KmsError::Http(e.to_string())
    }
}

impl From<serde_json::Error> for KmsError {
    fn from(e: serde_json::Error) -> Self {
        KmsError::Serialization(e.to_string())
    }
}

impl From<std::io::Error> for KmsError {
    fn from(e: std::io::Error) -> Self {
        KmsError::Io(e.to_string())
    }
}

impl From<std::string::FromUtf8Error> for KmsError {
    fn from(e: std::string::FromUtf8Error) -> Self {
        KmsError::Utf8(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// Obfuscated partner credentials
// ---------------------------------------------------------------------------

/// AES-256-CBC encrypted, hex encoded partner id.
const PARTNER_ID_ENC_HEX: &str = "7bac71b1295e479f8782bd8db5e3de9f1ebab35116dbebaa02ae2b778bea9709533a6d2f228b2487c618258cc7a82e84";

/// AES-256-CBC encrypted, hex encoded partner api key.
const API_KEY_ENC_HEX: &str = "b5875e751d78eaae8b7a22e6d15dcfa77c611e488bcf2f54ea38f973caf85295186d05bd7591af454c99d3d53c15b7dc";

/// AES-256-CBC encrypted, hex encoded partner secret key.
const SECRET_KEY_ENC_HEX: &str = "f67c450d4a48ba851a271fd5f5c63abe55b84f1ed1ca10639d3173519134ef682a492807104a44af549f5abe243f7eba";

/// AES-256-CBC encrypted, hex encoded *static* partner id.
///
/// Distinct from [`PARTNER_ID_ENC_HEX`]: this identity is used for the local
/// `4029 GetCommunicationKey` exchange and the BLE `serial2_<pid>` handshake,
/// while the KMS / CoAP / `10001` paths keep using [`partner_id`].
const STATIC_PARTNER_ID_ENC_HEX: &str = "1465c38d9ad6526bfdbb9e968e003e4e70fce1e2e64911513b2c89a4cf2b160869bd3ba5408f3a326e3bd6ad02300d1f";

/// Decode a hex string and decrypt it with the app-wide AES-256-CBC key.
fn decrypt_enc_hex(hex_str: &str) -> Result<String> {
    let bytes = hex::decode(hex_str.trim()).map_err(|e| KmsError::Hex(e.to_string()))?;
    let plain = crate::secrets::decrypt_aes256_cbc(&bytes, &crate::secrets::DEFAULT_KEY)
        .map_err(|e| KmsError::Crypto(e.to_string()))?;
    String::from_utf8(plain).map_err(|e| KmsError::Utf8(e.to_string()))
}

/// Decrypted partner identifier.
pub fn partner_id() -> Result<String> {
    decrypt_enc_hex(PARTNER_ID_ENC_HEX)
}

/// Decrypted *static* partner identifier.
///
/// Used for the local `4029 GetCommunicationKey` exchange and the BLE
/// `serial2_<pid>` handshake. Kept separate from [`partner_id`] (which stays
/// the DEMO identity for KMS / CoAP / `10001`).
pub fn static_partner_id() -> Result<String> {
    decrypt_enc_hex(STATIC_PARTNER_ID_ENC_HEX)
}

/// Decrypted partner api key (module private on purpose: never leak it).
fn api_key() -> Result<String> {
    decrypt_enc_hex(API_KEY_ENC_HEX)
}

/// Decrypted partner secret key (module private on purpose: never leak it).
fn secret_key() -> Result<String> {
    decrypt_enc_hex(SECRET_KEY_ENC_HEX)
}

// ---------------------------------------------------------------------------
// Device naming helpers
// ---------------------------------------------------------------------------

/// Extract the bare serial number from a broadcast/advertised device name.
///
/// `"MLM2-M2P00000001"` -> `Some("M2P00000001")`,
/// `"mlm2_abc12345"`     -> `Some("ABC12345")`,
/// `"OtherDevice"`       -> `None`.
pub fn extract_serial_from_device_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();

    // Both "MLM2-" and "MLM2_" are exactly five characters wide, so the
    // serial always starts at byte offset 5 of the trimmed name.
    let rest = if lower.starts_with("mlm2-") || lower.starts_with("mlm2_") {
        &trimmed[5..]
    } else {
        return None;
    };

    let serial = rest.trim().to_uppercase();
    if serial.len() >= 6 && serial.chars().all(|c| c.is_ascii_alphanumeric()) {
        Some(serial)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The obfuscated constants must decrypt to UUID-shaped strings.
    /// Values are never printed.
    #[test]
    fn partner_credentials_decrypt_to_uuids() {
        for blob in [PARTNER_ID_ENC_HEX, API_KEY_ENC_HEX, SECRET_KEY_ENC_HEX] {
            let value = decrypt_enc_hex(blob).expect("embedded credential must decrypt");
            assert!(
                value.chars().count() == 36,
                "decrypted credential has unexpected length"
            );
            assert!(
                value.matches('-').count() == 4,
                "decrypted credential is not uuid shaped"
            );
            assert!(
                !value.is_empty() && value.chars().all(|c| !c.is_whitespace()),
                "decrypted credential contains whitespace"
            );
        }
    }

    #[test]
    fn extract_serial_from_name_cases() {
        assert_eq!(
            extract_serial_from_device_name("MLM2-M2P00000001"),
            Some("M2P00000001".to_string())
        );
        assert_eq!(
            extract_serial_from_device_name("mlm2-abc12345"),
            Some("ABC12345".to_string())
        );
        assert_eq!(
            extract_serial_from_device_name("MLM2_ABC123"),
            Some("ABC123".to_string())
        );
        assert_eq!(
            extract_serial_from_device_name("  MLM2-M2P00000001  "),
            Some("M2P00000001".to_string())
        );
        assert_eq!(extract_serial_from_device_name("OtherDevice"), None);
        assert_eq!(extract_serial_from_device_name("MLM2-12"), None);
        assert_eq!(extract_serial_from_device_name("MLM2-bad-serial"), None);
        assert_eq!(extract_serial_from_device_name(""), None);
    }

    #[test]
    fn static_partner_id_decrypts_to_distinct_uuid() {
        let pid = partner_id().expect("partner id must decrypt");
        let spid = static_partner_id().expect("static partner id must decrypt");

        assert_eq!(spid.chars().count(), 36, "static partner id length");
        assert_eq!(spid.matches('-').count(), 4, "static partner id dashes");
        assert_ne!(spid, pid, "static partner id must differ from demo id");
    }

    /// Exercises the *shared* `CachedKmsCredentials` type that lives in
    /// `mlm2pro::settings` and is re-exported by this module.
    #[test]
    fn cached_credentials_completeness() {
        let mut c = CachedKmsCredentials::default();
        assert!(!c.is_complete());
        assert!(!c.coap_sent);

        c.comm_key = "k".into();
        c.session_key = "s".into();
        assert!(!c.is_complete());

        c.dh_data = "d".into();
        c.session_secret = "t".into();
        assert!(c.is_complete());
    }
}
