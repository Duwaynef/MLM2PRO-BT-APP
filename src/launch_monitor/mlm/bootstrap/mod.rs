//! # MLM FW 4.x bootstrap client
//!
//! This module owns everything the application needs in order to talk to a
//! MLM2PRO running firmware 4.x:
//!
//! * Fetching per-serial link profiles from the partner service over HTTPS
//!   ([`fetch_link_profile`]).
//! * The device-side CoAP (`udp/5683`) bootstrap exchanges on `/cert` and
//!   `/dh` ([`upload_exchange_blob`]).
//! * The CurveZMQ server-seed bootstrap over ZMTP 3.0 (`tcp/53560` / `:64660`),
//!   pure Rust on top of `crate::launch_monitor::mlm::curvezmq::zmtp` ([`fetch_server_seed`],
//!   [`fetch_server_seed_on_port`]).
//!
//! ## Embedded values
//!
//! No plain partner identifier, code or phrase exists anywhere in this source
//! tree. All embedded constants below are stored scrambled (hex encoded) and
//! are only materialised in memory at call time through
//! `crate::transform::unscramble`. Nothing in this module ever logs a raw
//! value.

mod cloud;
mod coap;
mod zmtp_seed;

use super::ids::STATIC_PEER_ID_HEX;

/// The one and only link-profile cache entry type, shared with the settings
/// persistence layer.
pub use super::profile::LinkProfile;
pub use cloud::fetch_link_profile;
pub use coap::{upload_exchange_blob, upload_exchange_blob_xpro, COAP_PORT, XPRO_COAP_LADDER_MAX};
#[cfg(test)]
pub(crate) use zmtp_seed::tests::serve_server_seed;
pub use zmtp_seed::{
    fetch_server_seed_on_port, fetch_server_seed_v3, probe_peer_greeting, ZMTP_PORT,
};

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Module-local result alias so callers do not have to spell out [`BootstrapError`].
pub type Result<T> = std::result::Result<T, BootstrapError>;

/// Errors produced by the bootstrap / CoAP / ZMTP paths.
///
/// Deliberately *never* embeds response bodies that could contain raw values, so it
/// is safe to display these to the user or to a log file.
#[derive(Debug)]
pub enum BootstrapError {
    /// The caller passed an unusable argument (e.g. empty serial).
    InvalidArgument(String),
    /// A value stored in the binary could not be unscrambled.
    Scramble(String),
    /// `hex::decode` failed on one of the obfuscated constants.
    Hex(String),
    /// The unscrambled bytes were not valid UTF-8.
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

impl std::fmt::Display for BootstrapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BootstrapError::InvalidArgument(m) => write!(f, "invalid argument: {m}"),
            BootstrapError::Scramble(m) => write!(f, "stored value could not be unscrambled: {m}"),
            BootstrapError::Hex(m) => write!(f, "hex decoding failed: {m}"),
            BootstrapError::Utf8(m) => write!(f, "invalid utf-8: {m}"),
            BootstrapError::Http(m) => write!(f, "bootstrap request failed: {m}"),
            BootstrapError::Serialization(m) => write!(f, "response parsing failed: {m}"),
            BootstrapError::Io(m) => write!(f, "i/o error: {m}"),
            BootstrapError::Timeout => write!(f, "operation timed out"),
            BootstrapError::UnexpectedResponse(m) => write!(f, "unexpected response: {m}"),
        }
    }
}

impl std::error::Error for BootstrapError {}

impl From<reqwest::Error> for BootstrapError {
    fn from(e: reqwest::Error) -> Self {
        BootstrapError::Http(e.to_string())
    }
}

impl From<serde_json::Error> for BootstrapError {
    fn from(e: serde_json::Error) -> Self {
        BootstrapError::Serialization(e.to_string())
    }
}

impl From<std::io::Error> for BootstrapError {
    fn from(e: std::io::Error) -> Self {
        BootstrapError::Io(e.to_string())
    }
}

impl From<std::string::FromUtf8Error> for BootstrapError {
    fn from(e: std::string::FromUtf8Error) -> Self {
        BootstrapError::Utf8(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// Embedded partner values
// ---------------------------------------------------------------------------

/// Scrambled, hex encoded peer id.
const PEER_ID_HEX: &str = "7bac71b1295e479f8782bd8db5e3de9f1ebab35116dbebaa02ae2b778bea9709533a6d2f228b2487c618258cc7a82e84";

/// Scrambled, hex encoded peer code.
const PEER_CODE_HEX: &str = "b5875e751d78eaae8b7a22e6d15dcfa77c611e488bcf2f54ea38f973caf85295186d05bd7591af454c99d3d53c15b7dc";

/// Scrambled, hex encoded peer phrase.
const PEER_PHRASE_HEX: &str = "f67c450d4a48ba851a271fd5f5c63abe55b84f1ed1ca10639d3173519134ef682a492807104a44af549f5abe243f7eba";

/// Decode a hex string and unscramble it with the app-wide seed.
fn unscramble_hex_blob(hex_str: &str) -> Result<String> {
    let bytes = hex::decode(hex_str.trim()).map_err(|e| BootstrapError::Hex(e.to_string()))?;
    let plain = crate::transform::unscramble(&bytes, &crate::transform::APP_SEED)
        .map_err(|e| BootstrapError::Scramble(e.to_string()))?;
    String::from_utf8(plain).map_err(|e| BootstrapError::Utf8(e.to_string()))
}

/// Peer identifier.
pub fn peer_id() -> Result<String> {
    unscramble_hex_blob(PEER_ID_HEX)
}

/// Unscrambled *static* peer identifier.
///
/// Used for the local `4029 GetCommunicationKey` exchange and the BLE
/// `serial2_<pid>` handshake. Kept separate from [`peer_id`] (which stays
/// the DEMO identity for the partner service / CoAP / `10001`).
pub fn static_peer_id() -> Result<String> {
    unscramble_hex_blob(STATIC_PEER_ID_HEX)
}

/// Peer code (module private on purpose: never leak it).
fn peer_code() -> Result<String> {
    unscramble_hex_blob(PEER_CODE_HEX)
}

/// Peer phrase (module private on purpose: never leak it).
fn peer_phrase() -> Result<String> {
    unscramble_hex_blob(PEER_PHRASE_HEX)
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

    /// The obfuscated constants must unscramble to UUID-shaped strings.
    /// Values are never printed.
    #[test]
    fn peer_codes_decode_to_uuids() {
        for blob in [PEER_ID_HEX, PEER_CODE_HEX, PEER_PHRASE_HEX] {
            let value = unscramble_hex_blob(blob).expect("embedded value must unscramble");
            assert!(
                value.chars().count() == 36,
                "unscrambled value has unexpected length"
            );
            assert!(
                value.matches('-').count() == 4,
                "unscrambled value is not uuid shaped"
            );
            assert!(
                !value.is_empty() && value.chars().all(|c| !c.is_whitespace()),
                "unscrambled value contains whitespace"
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
    fn static_peer_id_decodes_to_distinct_uuid() {
        let pid = peer_id().expect("peer id must unscramble");
        let spid = static_peer_id().expect("static peer id must unscramble");

        assert_eq!(spid.chars().count(), 36, "static peer id length");
        assert_eq!(spid.matches('-').count(), 4, "static peer id dashes");
        assert_ne!(spid, pid, "static peer id must differ from demo id");
    }

    /// Exercises the *shared* `LinkProfile` type that lives in
    /// `mlm::profile` and is re-exported by this module.
    #[test]
    fn cached_link_profile_completeness() {
        let mut c = LinkProfile::default();
        assert!(!c.is_complete());
        assert!(!c.coap_sent);

        c.comm_seed = "k".into();
        c.session_seed_a = "s".into();
        assert!(!c.is_complete());

        c.exchange_blob = "d".into();
        c.session_seed_b = "t".into();
        assert!(c.is_complete());
    }
}
