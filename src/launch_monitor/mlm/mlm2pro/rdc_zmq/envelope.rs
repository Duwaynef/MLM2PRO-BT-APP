//! Thin RDC envelope wrapper delegating Base64 and the CBC transform to
//! [`crate::launch_monitor::mlm2pro::native_format`].

use serde_json::{json, Value};

use crate::launch_monitor::mlm2pro::bootstrap::LinkProfile;
use crate::launch_monitor::mlm2pro::native_format::{
    base64_decode, base64_encode, native_scramble_bytes, native_unscramble_bytes,
};

use super::protocol::non_empty;

/// Fixed 16-byte offset used by FW 4.x RDC scrambled payloads (`native_offset`).
#[allow(unused_imports)]
pub use crate::launch_monitor::mlm2pro::native_format::native_offset as rdc_offset;

/// `%d-%m-%Y-%H-%M-%S` timestamp injected into scrambled command payloads.
pub const RDC_TS_FORMAT: &str = "%d-%m-%Y-%H-%M-%S";

/// Static Base64-encoded 32-byte comm seed used to wrap the
/// payload of scrambled RDC commands.
pub use crate::launch_monitor::mlm2pro::native_format::v2_static_comm_seed_b64 as rdc_static_comm_seed;

/// Length of an `EncDec` comm key in bytes (Base64 decoded).
pub(super) const RDC_COMM_SEED_LEN: usize = 32;

/// Decode a Base64 comm key and enforce the 32-byte `EncDec` key length.
pub(super) fn comm_seed_from_b64(comm_seed_b64: &str) -> Result<[u8; RDC_COMM_SEED_LEN], String> {
    let trimmed = comm_seed_b64.trim();
    if trimmed.is_empty() {
        return Err("RDC: comm key is empty".to_string());
    }

    let bytes = base64_decode(trimmed).map_err(|e| format!("RDC: {e}"))?;
    if bytes.len() != RDC_COMM_SEED_LEN {
        return Err(format!(
            "RDC: comm key must decode to {RDC_COMM_SEED_LEN} bytes (got {})",
            bytes.len()
        ));
    }

    let mut key = [0u8; RDC_COMM_SEED_LEN];
    key.copy_from_slice(&bytes);
    Ok(key)
}

/// `EncDec::Encrypt`: serialise `payload` (injecting `TS` only when `use_ts`
/// is true, avoiding a clone otherwise), scramble under
/// `comm_seed_b64` + [`rdc_offset`], and return Base64 scrambled data.
pub(crate) fn scramble_rdc_payload(
    comm_seed_b64: &str,
    payload: &Value,
    use_ts: bool,
) -> Result<String, String> {
    let seed = comm_seed_from_b64(comm_seed_b64)?;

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

    let scrambled = native_scramble_bytes(&pt, &seed).map_err(|e| format!("RDC: {e}"))?;
    Ok(base64_encode(&scrambled))
}

/// `EncDec::Decrypt`: Base64-decode `scrambled_b64`, unscramble
/// under `comm_seed_b64` + [`rdc_offset`], and return UTF-8 plain.
pub(crate) fn unscramble_rdc_payload(
    comm_seed_b64: &str,
    scrambled_b64: &str,
) -> Result<String, String> {
    let seed = comm_seed_from_b64(comm_seed_b64)?;

    let scrambled_bytes = base64_decode(scrambled_b64.trim()).map_err(|e| format!("RDC: {e}"))?;
    if scrambled_bytes.is_empty() {
        return Err("RDC: scrambled data is empty".to_string());
    }

    let pt = native_unscramble_bytes(&scrambled_bytes, &seed).map_err(|e| format!("RDC: {e}"))?;
    String::from_utf8(pt).map_err(|e| format!("RDC: unscrambled payload is not UTF-8: {e}"))
}

/// GAP-10: unscramble an inbound `IsEncrypted` envelope in place, taking
/// ownership of `envelope` to avoid cloning on both passthrough and unscramble.
///
/// Candidate key priority order:
/// 1. [`rdc_static_comm_seed`] (native-pinned),
/// 2. fresh `9040` chain `CommSeed` (`chain_comm_seed`),
/// 3. cached `comm_seed` (`creds`),
/// 4. BLE handoff session key.
pub(crate) fn open_inbound_envelope(
    mut envelope: Value,
    chain_comm_seed: Option<&str>,
    creds: Option<&LinkProfile>,
    ble_session_seed: &[u8; 32],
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

    let ble_key_b64 = base64_encode(ble_session_seed);
    let candidates: [Option<&str>; 4] = [
        Some(rdc_static_comm_seed()),
        chain_comm_seed.and_then(non_empty),
        creds.and_then(|c| non_empty(&c.comm_seed)),
        Some(ble_key_b64.as_str()),
    ];

    let plain = candidates
        .into_iter()
        .flatten()
        .find_map(|key| unscramble_rdc_payload(key, blob).ok())
        .ok_or_else(|| {
            "RDC RX: scrambled frame could not be unscrambled with any candidate seed".to_string()
        })?;

    envelope["Data"] = serde_json::from_str::<Value>(&plain).unwrap_or(Value::String(plain));
    envelope["IsEncrypted"] = json!(false);
    Ok(envelope)
}

/// Pure key selection for `RdcZmqClient::chain_comm_seed`. Default and
/// `static` resolve to the native-pinned [`rdc_static_comm_seed`];
/// `ble`/`device`/`bootstrap` probe alternatives.
pub(super) fn select_chain_seed(
    mode: Option<&str>,
    static_seed: &str,
    ble_seed: impl FnOnce() -> String,
    device_seed: Option<&str>,
    bootstrap_seed: Option<&str>,
) -> Option<String> {
    match mode {
        Some("device") => device_seed.map(str::to_string),
        Some("bootstrap") => bootstrap_seed.map(str::to_string),
        Some("ble") => Some(ble_seed()),
        _ => Some(static_seed.to_string()),
    }
}
