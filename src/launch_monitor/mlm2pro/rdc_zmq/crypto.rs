//! Thin RDC AES-256-CBC envelope crypto wrapper delegating Base64 and
//! AES-256-CBC/PKCS7 to [`crate::launch_monitor::mlm2pro::native_crypto`].

use serde_json::{json, Value};

use crate::launch_monitor::mlm2pro::kms::CachedKmsCredentials;
use crate::launch_monitor::mlm2pro::native_crypto::{
    base64_decode, base64_encode, native_decrypt_bytes, native_encrypt_bytes,
};

use super::protocol::non_empty;

/// Fixed 16-byte IV used by FW 4.x RDC AES-256-CBC payloads (`native_iv`).
#[allow(unused_imports)]
pub use crate::launch_monitor::mlm2pro::native_crypto::native_iv as rdc_aes_iv;

/// `%d-%m-%Y-%H-%M-%S` timestamp injected into encrypted command payloads.
pub const RDC_TS_FORMAT: &str = "%d-%m-%Y-%H-%M-%S";

/// Static Base64-encoded 32-byte AES-256 communication key used to wrap the
/// payload of encrypted RDC commands.
pub use crate::launch_monitor::mlm2pro::native_crypto::v2_static_comm_key_b64 as rdc_static_comm_key;

/// Length of an `EncDec` comm key in bytes (Base64 decoded).
pub(super) const RDC_COMM_KEY_LEN: usize = 32;

/// Decode a Base64 comm key and enforce the 32-byte `EncDec` key length.
pub(super) fn comm_key_from_b64(comm_key_b64: &str) -> Result<[u8; RDC_COMM_KEY_LEN], String> {
    let trimmed = comm_key_b64.trim();
    if trimmed.is_empty() {
        return Err("RDC: comm key is empty".to_string());
    }

    let bytes = base64_decode(trimmed).map_err(|e| format!("RDC: {e}"))?;
    if bytes.len() != RDC_COMM_KEY_LEN {
        return Err(format!(
            "RDC: comm key must decode to {RDC_COMM_KEY_LEN} bytes (got {})",
            bytes.len()
        ));
    }

    let mut key = [0u8; RDC_COMM_KEY_LEN];
    key.copy_from_slice(&bytes);
    Ok(key)
}

/// `EncDec::Encrypt`: serialise `payload` (injecting `TS` only when `use_ts`
/// is true, avoiding a clone otherwise), encrypt with AES-256-CBC/PKCS7 under
/// `comm_key_b64` + [`rdc_aes_iv`], and return Base64 ciphertext.
pub(crate) fn encrypt_rdc_data(
    comm_key_b64: &str,
    payload: &Value,
    use_ts: bool,
) -> Result<String, String> {
    let key = comm_key_from_b64(comm_key_b64)?;

    let pt = if use_ts {
        let mut body = payload.clone();
        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "TS".to_string(),
                Value::String(chrono::Local::now().format(RDC_TS_FORMAT).to_string()),
            );
        }
        serde_json::to_vec(&body)
    } else {
        serde_json::to_vec(payload)
    }
    .map_err(|e| format!("RDC: payload serialisation failed: {e}"))?;

    let ct = native_encrypt_bytes(&pt, &key).map_err(|e| format!("RDC: {e}"))?;
    Ok(base64_encode(&ct))
}

/// `EncDec::Decrypt`: Base64-decode `ct_b64`, decrypt with AES-256-CBC/PKCS7
/// under `comm_key_b64` + [`rdc_aes_iv`], and return UTF-8 plaintext.
pub(crate) fn decrypt_rdc_data(comm_key_b64: &str, ct_b64: &str) -> Result<String, String> {
    let key = comm_key_from_b64(comm_key_b64)?;

    let ct = base64_decode(ct_b64.trim()).map_err(|e| format!("RDC: {e}"))?;
    if ct.is_empty() {
        return Err("RDC: ciphertext is empty".to_string());
    }

    let pt = native_decrypt_bytes(&ct, &key).map_err(|e| format!("RDC: {e}"))?;
    String::from_utf8(pt).map_err(|e| format!("RDC: decrypted payload is not UTF-8: {e}"))
}

/// GAP-10: decrypt an inbound `IsEncrypted` envelope in place, taking
/// ownership of `envelope` to avoid cloning on both passthrough and decrypt.
///
/// Candidate key priority order:
/// 1. [`rdc_static_comm_key`] (native-pinned),
/// 2. fresh `9040` chain `CommKey` (`chain_comm_key`),
/// 3. cached KMS `comm_key` (`creds`),
/// 4. BLE handoff session key.
pub(crate) fn decrypt_inbound_envelope(
    mut envelope: Value,
    chain_comm_key: Option<&str>,
    creds: Option<&CachedKmsCredentials>,
    ble_session_key: &[u8; 32],
) -> Result<Value, String> {
    if envelope.get("IsEncrypted").and_then(Value::as_bool) != Some(true) {
        return Ok(envelope);
    }

    let blob = envelope
        .get("Data")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "RDC RX: IsEncrypted frame carries no Base64 Data string".to_string())?;

    let ble_key_b64 = base64_encode(ble_session_key);
    let candidates: [Option<&str>; 4] = [
        Some(rdc_static_comm_key()),
        chain_comm_key.and_then(non_empty),
        creds.and_then(|c| non_empty(&c.comm_key)),
        Some(ble_key_b64.as_str()),
    ];

    let plain = candidates
        .into_iter()
        .flatten()
        .find_map(|key| decrypt_rdc_data(key, blob).ok())
        .ok_or_else(|| {
            "RDC RX: encrypted frame decrypt failed with all candidate keys".to_string()
        })?;

    envelope["Data"] = serde_json::from_str::<Value>(&plain).unwrap_or(Value::String(plain));
    envelope["IsEncrypted"] = json!(false);
    Ok(envelope)
}

/// Pure key selection for `RdcZmqClient::chain_comm_key`. Default and
/// `static` resolve to the native-pinned [`rdc_static_comm_key`];
/// `ble`/`device`/`kms` probe alternatives.
pub(super) fn select_chain_key(
    mode: Option<&str>,
    static_key: &str,
    ble_key: impl FnOnce() -> String,
    device_key: Option<&str>,
    kms_key: Option<&str>,
) -> Option<String> {
    match mode {
        Some("device") => device_key.map(str::to_string),
        Some("kms") => kms_key.map(str::to_string),
        Some("ble") => Some(ble_key()),
        _ => Some(static_key.to_string()),
    }
}
