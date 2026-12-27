use super::format::{scramble_with_offset, unscramble_with_offset};
use super::ids::{unscramble_embedded, STATIC_COMM_SEED_HEX};
use anyhow::{anyhow, Result};
use rand::Rng;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

/// Fixed 16-byte offset for the Native BLE and RHost TCP/UDP transforms,
/// stored scrambled (see [`native_offset`]).
const NATIVE_OFFSET_HEX: &str = "FF8F280538D9530F09688C9A00CB89C434CCBED76ACFFFA901EC58E45CDCE672";

/// XOR mask that keeps the native key suffix below from appearing verbatim in
/// source (same `const fn` pattern as [`crate::transform`]). Obfuscation only,
/// not protection.
const MASK: u8 = 0x5A;

const fn unmask<const N: usize>(mut bytes: [u8; N]) -> [u8; N] {
    let mut i = 0;
    while i < N {
        bytes[i] ^= MASK;
        i += 1;
    }
    bytes
}

/// Obfuscated (XOR `0x5A`) form of [`NATIVE_SEED_SUFFIX`].
const NATIVE_SEED_SUFFIX_ENC: [u8; 8] = [0x3F, 0x23, 0x35, 0x3C, 0x74, 0x4E, 0x4D, 0x79];

/// Fixed 8-byte trailer appended to the 32-byte native session key.
pub const NATIVE_SEED_SUFFIX: [u8; 8] = unmask(NATIVE_SEED_SUFFIX_ENC);

/// [`unscramble_embedded`] for the constants built into this file and [`super::ids`].
fn unscramble_hex_blob(hex_str: &str) -> Vec<u8> {
    unscramble_embedded(hex_str).expect("embedded constant unscrambles")
}

/// The 16-byte native IV, unscrambled once and cached.
pub fn native_offset() -> &'static [u8; 16] {
    static CACHE: OnceLock<[u8; 16]> = OnceLock::new();
    CACHE.get_or_init(|| {
        unscramble_hex_blob(NATIVE_OFFSET_HEX)
            .try_into()
            .expect("native IV is 16 bytes")
    })
}

/// The Base64 static comm key, unscrambled once and cached.
pub fn v2_static_comm_seed_b64() -> &'static str {
    static CACHE: OnceLock<String> = OnceLock::new();
    CACHE.get_or_init(|| {
        String::from_utf8(unscramble_hex_blob(STATIC_COMM_SEED_HEX))
            .expect("static comm key is UTF-8")
    })
}

const ALPHANUM: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Deterministic key derivation helper (also used for unit testing).
///
/// Builds the 32-byte session key (`device_name_last_4 + middle20 + NATIVE_SEED_SUFFIX`)
/// and the 33-byte plain key-exchange payload for characteristic `0x0020`.
pub fn derive_native_session_seed_with_random(
    device_name: &str,
    middle20: &[u8; 20],
    prefix6: &[u8; 6],
    suffix6: &[u8; 6],
) -> Result<([u8; 32], [u8; 33])> {
    let name_bytes = device_name.as_bytes();
    if name_bytes.len() < 4 {
        return Err(anyhow!(
            "device name '{device_name}' must be at least 4 bytes to derive session key"
        ));
    }

    let mut key = [0u8; 32];
    key[0..4].copy_from_slice(&name_bytes[name_bytes.len() - 4..]);
    key[4..24].copy_from_slice(middle20);
    key[24..32].copy_from_slice(&NATIVE_SEED_SUFFIX);

    let mut exchange_packet = [0u8; 33];
    exchange_packet[0] = 0x01;
    exchange_packet[1..7].copy_from_slice(prefix6);
    exchange_packet[7..27].copy_from_slice(middle20);
    exchange_packet[27..33].copy_from_slice(suffix6);

    Ok((key, exchange_packet))
}

/// Generates a fresh 32-byte dynamic session key and the 33-byte key exchange packet
/// for native BLE characteristic `0x0020`.
pub fn derive_native_session_seed(device_name: &str) -> Result<([u8; 32], [u8; 33])> {
    let mut rng = rand::thread_rng();
    let mut middle20 = [0u8; 20];
    for b in &mut middle20 {
        *b = ALPHANUM[rng.gen_range(0..ALPHANUM.len())];
    }
    let mut prefix6 = [0u8; 6];
    let mut suffix6 = [0u8; 6];
    rng.fill(&mut prefix6);
    rng.fill(&mut suffix6);

    derive_native_session_seed_with_random(device_name, &middle20, &prefix6, &suffix6)
}

/// Scrambling with the native offset and session seed.
pub fn native_scramble_bytes(plain: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    scramble_with_offset(plain, key, native_offset())
}

/// Unscrambling with the native offset and session seed.
pub fn native_unscramble_bytes(scrambled: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    unscramble_with_offset(scrambled, key, native_offset())
}

/// Standard RFC 4648 Base64 encoder.
pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;

        out.push(BASE64_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64_ALPHABET[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Standard RFC 4648 Base64 decoder (single-pass, ignores ASCII whitespace,
/// strictly rejects invalid lengths and trailing data after `=` padding).
pub fn base64_decode(input: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    let mut quartet = [0u8; 4];
    let mut qlen = 0usize;
    let mut saw_pad = false;

    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if saw_pad {
            return Err(anyhow!("invalid base64 character after padding"));
        }

        quartet[qlen] = b;
        qlen += 1;

        if qlen == 4 {
            if quartet[0] == b'=' || quartet[1] == b'=' {
                return Err(anyhow!("invalid base64 '=' padding"));
            }

            let v0 = decode_b64_byte(quartet[0])?;
            let v1 = decode_b64_byte(quartet[1])?;

            if quartet[2] == b'=' {
                if quartet[3] != b'=' {
                    return Err(anyhow!("invalid base64 '=' padding"));
                }
                saw_pad = true;
                let n = ((v0 as u32) << 18) | ((v1 as u32) << 12);
                out.push(((n >> 16) & 0xFF) as u8);
            } else if quartet[3] == b'=' {
                saw_pad = true;
                let v2 = decode_b64_byte(quartet[2])?;
                let n = ((v0 as u32) << 18) | ((v1 as u32) << 12) | ((v2 as u32) << 6);
                out.push(((n >> 16) & 0xFF) as u8);
                out.push(((n >> 8) & 0xFF) as u8);
            } else {
                let v2 = decode_b64_byte(quartet[2])?;
                let v3 = decode_b64_byte(quartet[3])?;
                let n =
                    ((v0 as u32) << 18) | ((v1 as u32) << 12) | ((v2 as u32) << 6) | (v3 as u32);
                out.push(((n >> 16) & 0xFF) as u8);
                out.push(((n >> 8) & 0xFF) as u8);
                out.push((n & 0xFF) as u8);
            }

            qlen = 0;
        }
    }

    if qlen != 0 {
        return Err(anyhow!(
            "invalid base64 length (trailing {qlen} non-whitespace bytes; must be multiple of 4)"
        ));
    }

    Ok(out)
}

fn decode_b64_byte(ch: u8) -> Result<u8> {
    match ch {
        b'A'..=b'Z' => Ok(ch - b'A'),
        b'a'..=b'z' => Ok(ch - b'a' + 26),
        b'0'..=b'9' => Ok(ch - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(anyhow!("invalid base64 byte: 0x{ch:02x}")),
    }
}

/// Wraps plain JSON inside `{"rapsodokey": "<Base64(scrambled)>"}` for RHost commands.
pub fn native_scramble_rhost_data(plaintext_json: &str, key: &[u8; 32]) -> Result<Value> {
    let ct = native_scramble_bytes(plaintext_json.as_bytes(), key)?;
    Ok(json!({ "rapsodokey": base64_encode(&ct) }))
}

/// Unscrambles an RHost `Data` value containing `{"rapsodokey": "..."}`.
///
/// Returns `Ok(None)` for `Null` or empty `{}` objects, and passes through plain JSON
/// objects/strings that do not carry a `rapsodokey` field.
pub fn native_unscramble_rhost_data(data_value: &Value, key: &[u8; 32]) -> Result<Option<String>> {
    match data_value {
        Value::Null => Ok(None),
        Value::Object(map) => {
            if map.is_empty() {
                return Ok(None);
            }
            match map.get("rapsodokey") {
                Some(Value::Null) => Ok(None),
                Some(Value::String(b64)) => {
                    if b64.trim().is_empty() {
                        return Ok(None);
                    }
                    let ct = base64_decode(b64)?;
                    let pt = native_unscramble_bytes(&ct, key)?;
                    let s = String::from_utf8(pt)
                        .map_err(|e| anyhow!("unscrambled rhost payload is not UTF-8: {e}"))?;
                    Ok(Some(s))
                }
                _ => Ok(Some(data_value.to_string())),
            }
        }
        other => Ok(Some(other.to_string())),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeviceFeatures {
    pub scramble_capable: bool,
    pub is_dynamic: bool,
    pub quick_connection: bool,
    pub device_full_log_support: bool,
    pub paging_wifi_search_support: bool,
    pub v2_join_blob: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionAndBatteryInfo {
    pub hw_version: String,
    pub fw_version: String,
    pub fw_major: u8,
    pub fw_minor: u8,
    pub fw_patch: u8,
    pub battery_pct: u8,
    pub is_bp_device: bool,
    pub is_uninitialized: bool,
    pub features: DeviceFeatures,
}

fn fw_at_least(maj: u8, min: u8, target_min: u8) -> bool {
    maj > 2 || (maj == 2 && min >= target_min)
}

/// Parses `VersionAndBattery` (`0x0037`): `[hw_maj, hw_min, fw_maj, fw_min, fw_patch, battery_pct]`.
pub fn parse_version_and_battery(bytes: &[u8]) -> Result<VersionAndBatteryInfo> {
    if bytes.len() < 6 {
        return Err(anyhow!(
            "VersionAndBattery payload too short ({} bytes)",
            bytes.len()
        ));
    }
    let hw_version = format!("{}.{}", bytes[0], bytes[1]);
    let fw_major = bytes[2];
    let fw_minor = bytes[3];
    let fw_patch = bytes[4];
    let fw_version = format!("{fw_major}.{fw_minor}.{fw_patch}");
    let battery_pct = bytes[5];
    let is_bp_device = bytes.get(6).copied() == Some(1);
    let is_uninitialized = fw_version == "77.50.95";

    let features = if is_uninitialized {
        DeviceFeatures::default()
    } else {
        DeviceFeatures {
            scramble_capable: fw_at_least(fw_major, fw_minor, 31),
            is_dynamic: fw_at_least(fw_major, fw_minor, 36),
            quick_connection: fw_at_least(fw_major, fw_minor, 39),
            device_full_log_support: fw_at_least(fw_major, fw_minor, 44),
            paging_wifi_search_support: fw_at_least(fw_major, fw_minor, 56),
            // Single uniform FW-4 gate for both FW-4-only wire formats: the
            // probe ref documents the `serial2_` code as FW 4.0+ and the
            // 113 B join blob as FW 4.0.19+; the [4.0.0, 4.0.19) band is
            // undocumented (and 2.25.6 itself only connects to gen-B FW 4.x
            // devices — required-six, §0.5), so the code does not split it.
            v2_join_blob: fw_major >= 4,
        }
    };

    Ok(VersionAndBatteryInfo {
        hw_version,
        fw_version,
        fw_major,
        fw_minor,
        fw_patch,
        battery_pct,
        is_bp_device,
        is_uninitialized,
        features,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionType {
    Ap,
    Client,
    Transitioning(u8),
}

impl From<u8> for ConnectionType {
    fn from(v: u8) -> Self {
        match v {
            0 => Self::Ap,
            1 => Self::Client,
            other => Self::Transitioning(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RhostConnectionStatus {
    Connected,
    Discovered,
    Disconnected,
    Unknown(u8),
}

impl From<u8> for RhostConnectionStatus {
    fn from(v: u8) -> Self {
        match v {
            0 => Self::Connected,
            1 => Self::Discovered,
            2 => Self::Disconnected,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamStatus {
    Off,
    On,
    Unknown(u8),
}

impl From<u8> for StreamStatus {
    fn from(v: u8) -> Self {
        match v {
            0 => Self::Off,
            1 => Self::On,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandInterface {
    Ble,
    Wifi,
    Unknown(u8),
}

impl From<u8> for CommandInterface {
    fn from(v: u8) -> Self {
        match v {
            0 => Self::Ble,
            1 => Self::Wifi,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DevConnState {
    pub conn_type: ConnectionType,
    pub rhost_status: RhostConnectionStatus,
    pub stream_status: StreamStatus,
    pub cmd_iface: CommandInterface,
}

/// Parses unscrambled `DevConn` (`0x0040`) bytes: `[conn_type, rhost_status, stream_status, cmd_iface]`.
pub fn parse_dev_conn(bytes: &[u8]) -> Result<DevConnState> {
    if bytes.len() < 4 {
        return Err(anyhow!("DevConn payload too short ({} bytes)", bytes.len()));
    }
    Ok(DevConnState {
        conn_type: ConnectionType::from(bytes[0]),
        rhost_status: RhostConnectionStatus::from(bytes[1]),
        stream_status: StreamStatus::from(bytes[2]),
        cmd_iface: CommandInterface::from(bytes[3]),
    })
}

/// Encodes the 96-byte plain Wi-Fi join blob for characteristic `0x0024` (legacy FW < 4.0):
/// `[0..32]` zero-padded UTF-8 SSID + `[32..96]` zero-padded UTF-8 phrase.
pub fn build_join_blob(ssid: &str, phrase: &str) -> Result<[u8; 96]> {
    let ssid_bytes = ssid.as_bytes();
    let pass_bytes = phrase.as_bytes();
    if ssid_bytes.is_empty() || ssid_bytes.len() > 32 {
        return Err(anyhow!(
            "Wi-Fi SSID must be 1..=32 UTF-8 bytes (got {})",
            ssid_bytes.len()
        ));
    }
    if pass_bytes.len() > 64 {
        return Err(anyhow!(
            "Wi-Fi phrase must be <= 64 UTF-8 bytes (got {})",
            pass_bytes.len()
        ));
    }
    let mut out = [0u8; 96];
    out[..ssid_bytes.len()].copy_from_slice(ssid_bytes);
    out[32..32 + pass_bytes.len()].copy_from_slice(pass_bytes);
    Ok(out)
}

static V2_STATIC_COMM_SEED: OnceLock<[u8; 32]> = OnceLock::new();

/// Decodes and caches the 32-byte comm seed from [`v2_static_comm_seed_b64`].
fn v2_static_comm_seed() -> Result<&'static [u8; 32]> {
    if let Some(key) = V2_STATIC_COMM_SEED.get() {
        return Ok(key);
    }
    let key_vec = base64_decode(v2_static_comm_seed_b64())?;
    let key: [u8; 32] = key_vec
        .try_into()
        .map_err(|_| anyhow!("V2 static comm key did not decode to 32 bytes"))?;
    let _ = V2_STATIC_COMM_SEED.set(key);
    Ok(V2_STATIC_COMM_SEED
        .get()
        .expect("v2 static comm key initialized"))
}

/// Appends `salt4` to `phrase` and scrambles using
/// [`v2_static_comm_seed_b64`] and [`native_offset`].
pub fn scramble_phrase_with_salt(phrase: &str, salt4: &[u8; 4]) -> Result<Vec<u8>> {
    let key = v2_static_comm_seed()?;
    let mut salted = Vec::with_capacity(phrase.len() + 4);
    salted.extend_from_slice(phrase.as_bytes());
    salted.extend_from_slice(salt4);

    let ct = scramble_with_offset(&salted, key, native_offset())?;
    if ct.len() > 80 {
        return Err(anyhow!(
            "scrambled Wi-Fi phrase exceeds 80-byte slot (got {} bytes)",
            ct.len()
        ));
    }
    Ok(ct)
}

/// Deterministic 113-byte `ConnectNetwork` (`0x0024`) encoder for FW `4.0+`:
/// `[0..32]` zero-padded UTF-8 SSID + `[32..112]` zero-padded scrambled salted phrase + `[112]` length.
pub fn build_join_blob_v2_with_salt(
    ssid: &str,
    phrase: &str,
    salt4: &[u8; 4],
) -> Result<[u8; 113]> {
    let ssid_bytes = ssid.as_bytes();
    let pass_bytes = phrase.as_bytes();
    if ssid_bytes.is_empty() || ssid_bytes.len() > 32 {
        return Err(anyhow!(
            "Wi-Fi SSID must be 1..=32 UTF-8 bytes (got {})",
            ssid_bytes.len()
        ));
    }
    if pass_bytes.len() > 64 {
        return Err(anyhow!(
            "Wi-Fi phrase must be <= 64 UTF-8 bytes (got {})",
            pass_bytes.len()
        ));
    }
    let ct = scramble_phrase_with_salt(phrase, salt4)?;
    let mut out = [0u8; 113];
    out[..ssid_bytes.len()].copy_from_slice(ssid_bytes);
    out[32..32 + ct.len()].copy_from_slice(&ct);
    out[112] = ct.len() as u8;
    Ok(out)
}

/// Encodes the 113-byte plain Wi-Fi join blob for characteristic `0x0024` on FW `4.0+`,
/// appending 4 random uppercase ASCII salt letters (`'A'..='Z'`) before `EncDec::Encrypt`.
pub fn build_join_blob_v2(ssid: &str, phrase: &str) -> Result<[u8; 113]> {
    let mut rng = rand::thread_rng();
    let mut salt4 = [0u8; 4];
    for b in &mut salt4 {
        *b = b'A' + rng.gen_range(0..26);
    }
    build_join_blob_v2_with_salt(ssid, phrase, &salt4)
}

/// Encodes the 2-byte plain mode switch payload for `ChangeDevConnection` (`0x0026`).
pub fn encode_connection_mode(mode: ConnectionType) -> [u8; 2] {
    let val = match mode {
        ConnectionType::Ap => 0x00,
        ConnectionType::Client => 0x01,
        ConnectionType::Transitioning(v) => v,
    };
    [val, 0x00]
}

/// Offset where the phrase starts in the `AP_MODE` (`0x003d`) plain.
pub const AP_MODE_PHRASE_OFFSET: usize = 32;

/// Unscrambled `AP_MODE` (`0x003d`): the hotspot the unit itself runs in
/// [`ConnectionType::Ap`], `[0..32]` SSID and `[32..96]` phrase, each trimmed
/// at its first NUL byte.
///
/// The phrase is sensitive: never log it, only the SSID.
#[derive(Clone, PartialEq, Eq)]
pub struct ApModeInfo {
    pub ssid: String,
    pub phrase: String,
}

impl std::fmt::Debug for ApModeInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApModeInfo")
            .field("ssid", &self.ssid)
            .finish_non_exhaustive()
    }
}

/// Parses the unscrambled `AP_MODE` (`0x003d`) plain.
///
/// FW `4.1.19` sends 96 bytes (`[0..32]` SSID + `[32..96]` phrase, NUL
/// padded). Shorter replies are accepted as long as they carry the SSID slot
/// plus at least one phrase byte, because a truncated GATT read is still
/// usable for the SSID.
pub fn parse_ap_mode(bytes: &[u8]) -> Result<ApModeInfo> {
    if bytes.len() < AP_MODE_PHRASE_OFFSET + 1 {
        return Err(anyhow!(
            "AP_MODE payload too short ({} bytes, need at least {})",
            bytes.len(),
            AP_MODE_PHRASE_OFFSET + 1
        ));
    }
    let ssid_slot = &bytes[..AP_MODE_PHRASE_OFFSET];
    let pass_slot = &bytes[AP_MODE_PHRASE_OFFSET..];
    let ssid = parse_nul_terminated_ascii(ssid_slot);
    if ssid.is_empty() {
        return Err(anyhow!("AP_MODE payload carries an empty SSID"));
    }
    Ok(ApModeInfo {
        ssid,
        phrase: parse_nul_terminated_ascii(pass_slot),
    })
}

/// Parses unscrambled `ClientIpAddress` (`0x0034`) bytes.
///
/// Legacy firmware sends `[ip0, ip1, ip2, ip3, status_flag, ...]`, where a valid IPv4 address is
/// present iff `status_flag == 0` and the address is non-zero. FW `4.1.19` may instead return a
/// bare 4-byte binary IPv4 address without the trailing status byte, and some builds echo the
/// ASCII `MLM2` sentinel instead of an address, so both cases are rejected here.
pub fn parse_client_ip_address(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 4 || bytes.starts_with(b"MLM2") {
        return None;
    }
    if bytes.len() >= 5 && bytes[4] != 0 {
        return None;
    }
    if bytes[0] == 0 && bytes[1] == 0 && bytes[2] == 0 && bytes[3] == 0 {
        return None;
    }
    if bytes[0] == 0xFF && bytes[1] == 0xFF && bytes[2] == 0xFF && bytes[3] == 0xFF {
        return None;
    }
    Some(format!(
        "{}.{}.{}.{}",
        bytes[0], bytes[1], bytes[2], bytes[3]
    ))
}

/// Parses a NUL-terminated ASCII/UTF-8 string (such as `SerialNumber` `0x003a`).
pub fn parse_nul_terminated_ascii(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

/// Parses `SignalStrength` (`0x002b`): 1-byte signed dBm (`0x01` means disconnected).
pub fn parse_signal_strength(bytes: &[u8]) -> Option<i8> {
    let &first = bytes.first()?;
    if first == 0x01 {
        None
    } else {
        Some(first as i8)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleAlert {
    ScrambleFail,
    ChangeWifiFail,
    HandshakeFail,
    BatteryLow,
    BatteryCritical,
    TemperatureWarning,
    ChangeWifiOk,
    SleepMode,
    PoweroffMode,
    Other(u8, u8, u8),
}

/// Parses `Info` / `Alerts` (`0x0031`): `[info_type, code0, code1, ...]`.
pub fn parse_ble_alert(bytes: &[u8]) -> Option<BleAlert> {
    if bytes.len() < 3 {
        return None;
    }
    Some(match (bytes[0], bytes[1], bytes[2]) {
        (1, 0, 0) => BleAlert::ScrambleFail,
        (1, 1, 0) => BleAlert::ChangeWifiFail,
        (1, 2, 0) => BleAlert::HandshakeFail,
        (2, 0, 0) => BleAlert::BatteryLow,
        (2, 1, 0) => BleAlert::BatteryCritical,
        (2, 2, 0) => BleAlert::TemperatureWarning,
        (3, 0, 0) => BleAlert::ChangeWifiOk,
        (3, 1, 0) => BleAlert::SleepMode,
        (3, 2, 0) => BleAlert::PoweroffMode,
        (t, c0, c1) => BleAlert::Other(t, c0, c1),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetworkEntry {
    pub ssid: String,
    pub rssi: i32,
}

/// Stateful reassembler for `AvailableNetworks` (`0x0028`) paging notifications (`"scan1\0"`).
#[derive(Debug, Default)]
pub struct WifiScanAssembler {
    lines: Vec<String>,
    active: bool,
}

impl WifiScanAssembler {
    pub fn reset(&mut self) {
        self.lines.clear();
        self.active = false;
    }

    /// Feeds one unscrambled chunk string from `0x0028` (`"scan1\0"` mode).
    /// Returns `Some(networks)` once the final chunk arrives, sorted by RSSI descending.
    pub fn push_chunk(&mut self, chunk_bytes: &[u8]) -> Option<Vec<WifiNetworkEntry>> {
        let raw = String::from_utf8_lossy(chunk_bytes);
        let cleaned = raw.trim_end_matches('\0');
        let starts_nl = cleaned.starts_with('\n');
        let ends_nl = cleaned.ends_with('\n');

        let is_continuation = self.active && starts_nl;
        if !is_continuation {
            // First chunk of a new scan (either `!self.active` — including a
            // scan whose very first entry is a hidden SSID `\n-65\n...` — or a
            // fresh non-continuation chunk resetting an incomplete prior scan).
            self.lines.clear();
            self.active = true;
        }

        // GAP-16: a hidden Wi-Fi network emits an empty SSID line followed by
        // its RSSI line (`"\n-65\n"`), so preserve every line of the chunk
        // body (including `""`) and trim only the framing boundary: the
        // leading `\n` that marks a continuation chunk (only when `self.active`
        // was already true) and a single trailing `\n` that marks "more chunks
        // to come". Dropping empty lines here would shift every subsequent
        // (SSID, RSSI) pair by one.
        let mut body = cleaned;
        if is_continuation && body.len() > 1 {
            body = &body[1..];
        }

        if !body.is_empty() {
            let trimmed = if ends_nl {
                &body[..body.len() - 1]
            } else {
                body
            };
            for line in trimmed.split('\n') {
                self.lines.push(line.trim_end_matches('\r').to_string());
            }
        }

        if !ends_nl {
            // Final chunk (either `starts_with('\n') && !ends_with('\n')` or neither)
            let entries = dedup_and_sort_pairs(&self.lines);
            self.reset();
            Some(entries)
        } else {
            None
        }
    }
}

/// Parses legacy (`"scan\0"`, FW < 2.56) comma-delimited `SSID,RSSI,...` ISO-8859-1 scan list.
pub fn parse_legacy_wifi_scan(raw: &[u8]) -> Vec<WifiNetworkEntry> {
    let text: String = raw
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .collect();
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut tokens: Vec<String> = text.split(',').map(|s| s.trim().to_string()).collect();
    if tokens.last().is_some_and(String::is_empty) {
        tokens.pop();
    }
    dedup_and_sort_pairs(&tokens)
}

fn dedup_and_sort_pairs(tokens: &[String]) -> Vec<WifiNetworkEntry> {
    let mut best: HashMap<String, i32> = HashMap::new();
    for pair in tokens.as_chunks::<2>().0 {
        // GAP-16: parse the RSSI first and skip only pairs whose RSSI is
        // invalid; an empty SSID is a hidden network, not a misalignment, so
        // label it instead of dropping it (which would shift later pairs).
        let Ok(rssi) = pair[1].trim().parse::<i32>() else {
            continue;
        };
        let ssid_raw = unescape_wifi_ssid(&pair[0]);
        let ssid = ssid_raw.trim();
        let ssid = if ssid.is_empty() {
            "(Hidden)".to_string()
        } else {
            ssid.to_string()
        };
        best.entry(ssid)
            .and_modify(|existing| {
                if rssi > *existing {
                    *existing = rssi;
                }
            })
            .or_insert(rssi);
    }
    let mut out: Vec<WifiNetworkEntry> = best
        .into_iter()
        .map(|(ssid, rssi)| WifiNetworkEntry { ssid, rssi })
        .collect();
    out.sort_by(|a, b| b.rssi.cmp(&a.rssi).then_with(|| a.ssid.cmp(&b.ssid)));
    out
}

/// Unescapes `\xNN` hex sequences emitted by `wpa_supplicant` in scanned SSIDs.
pub fn unescape_wifi_ssid(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 3 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'x' {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 2..i + 4]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_seed_derivation_matches_wire_layout() {
        let mid = *b"AbCdEf0123456789GhIj";
        let pre = [1, 2, 3, 4, 5, 6];
        let suf = [10, 20, 30, 40, 50, 60];
        let (key, pkt) = derive_native_session_seed_with_random("MLM2-9A7B", &mid, &pre, &suf)
            .expect("valid key derivation");

        assert_eq!(&key[0..4], b"9A7B");
        assert_eq!(&key[4..24], &mid);
        assert_eq!(&key[24..32], &NATIVE_SEED_SUFFIX);

        assert_eq!(pkt[0], 0x01);
        assert_eq!(&pkt[1..7], &pre);
        assert_eq!(&pkt[7..27], &mid);
        assert_eq!(&pkt[27..33], &suf);
        assert_eq!(pkt.len(), 33);

        assert!(derive_native_session_seed("MLM").is_err());
    }

    /// Known-answer vector pinning the exact decoded [`NATIVE_SEED_SUFFIX`] bytes
    /// without embedding the plain literal: the suffix occupies `key[24..32]`
    /// of the deterministic 32-byte session seed, so scrambling a
    /// fixed plain with that key yields a fixed scrambled data.
    #[test]
    fn native_key_suffix_known_answer() {
        // Decoded bytes must equal the XOR-0x5A unmask of the obfuscated
        // constant, and re-masking them must round-trip back to it.
        assert_eq!(NATIVE_SEED_SUFFIX, unmask(NATIVE_SEED_SUFFIX_ENC));
        assert_eq!(unmask(NATIVE_SEED_SUFFIX), NATIVE_SEED_SUFFIX_ENC);

        let mid = *b"AbCdEf0123456789GhIj";
        let (key, _) = derive_native_session_seed_with_random(
            "MLM2-KAT9",
            &mid,
            &[1, 2, 3, 4, 5, 6],
            &[7, 8, 9, 10, 11, 12],
        )
        .expect("valid key derivation");
        let ct = native_scramble_bytes(b"native-key-suffix-kat", &key).unwrap();
        assert_eq!(
            hex::encode(ct),
            "51f17c1d49b9e376b42dc39971b0f38647ee0a7f401852eedf489b7a9240bcbd"
        );
    }

    /// Known-answer vector pinning the exact static comm key and IV bytes.
    #[test]
    fn static_comm_seed_and_iv_known_answer() {
        let key = v2_static_comm_seed().unwrap();
        let ct = native_scramble_bytes(b"mlm2pro-key-kat", key).unwrap();
        assert_eq!(hex::encode(ct), "7482f77831dfce7d02ac74ac094eb2bf");
    }

    #[test]
    fn native_scramble_roundtrip_works() {
        let (key, _) = derive_native_session_seed("MLM2-1234").unwrap();
        let plain = b"serial\0";
        let ct = native_scramble_bytes(plain, &key).unwrap();
        assert_eq!(ct.len(), 16);
        let pt = native_unscramble_bytes(&ct, &key).unwrap();
        assert_eq!(pt, plain);
    }

    #[test]
    fn base64_rfc4648_vectors() {
        let cases: &[(&[u8], &str)] = &[
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ];
        for (raw, expected) in cases {
            assert_eq!(base64_encode(raw), *expected);
            assert_eq!(base64_decode(expected).unwrap(), *raw);
        }
        assert!(base64_decode("Zm9").is_err());
        assert!(base64_decode("Zm9!").is_err());
        assert!(base64_decode("Zg==AAAA").is_err());
        assert!(base64_decode("Zg==!").is_err());
        assert!(base64_decode("Zg=A").is_err());
        assert!(base64_decode("=AAA").is_err());
        assert!(base64_decode("A=AA").is_err());
        assert_eq!(base64_decode("  Zg== \r\n").unwrap(), b"f");
        assert_eq!(base64_decode("Zm9v\nYmFy").unwrap(), b"foobar");
        assert_eq!(base64_decode("   \t\n ").unwrap(), b"");
    }

    #[test]
    fn rhost_rapsodokey_roundtrip() {
        let (key, _) = derive_native_session_seed("MLM2-ABCD").unwrap();
        let inner = r#"{"Club":"7I"}"#;
        let wrapped = native_scramble_rhost_data(inner, &key).unwrap();
        assert!(wrapped.get("rapsodokey").is_some());
        let unwrapped = native_unscramble_rhost_data(&wrapped, &key).unwrap();
        assert_eq!(unwrapped.as_deref(), Some(inner));
        assert_eq!(
            native_unscramble_rhost_data(&json!({}), &key).unwrap(),
            None
        );
        assert_eq!(
            native_unscramble_rhost_data(&json!({ "rapsodokey": null }), &key).unwrap(),
            None
        );
    }

    #[test]
    fn join_blob_96_bytes_and_validation() {
        let blob = build_join_blob("HomeWifi", "phrase123").unwrap();
        assert_eq!(&blob[..8], b"HomeWifi");
        assert!(blob[8..32].iter().all(|&b| b == 0));
        assert_eq!(&blob[32..41], b"phrase123");
        assert!(blob[41..96].iter().all(|&b| b == 0));

        let long_ssid = "a".repeat(33);
        assert!(build_join_blob(&long_ssid, "pass").is_err());
        let long_pass = "p".repeat(65);
        assert!(build_join_blob("ssid", &long_pass).is_err());
    }

    #[test]
    fn join_blob_v2_113_bytes_round_trip() {
        let salt = *b"WXYZ";
        let blob = build_join_blob_v2_with_salt("HomeWifi", "phrase123", &salt).unwrap();
        assert_eq!(&blob[..8], b"HomeWifi");
        assert!(blob[8..32].iter().all(|&b| b == 0));

        let ct_len = blob[112] as usize;
        assert!(ct_len > 0 && ct_len <= 80);
        assert_eq!(ct_len % 16, 0);
        assert!(blob[32 + ct_len..112].iter().all(|&b| b == 0));

        let key = v2_static_comm_seed().unwrap();
        let pt = unscramble_with_offset(&blob[32..32 + ct_len], key, native_offset()).unwrap();
        assert_eq!(pt, b"phrase123WXYZ");

        let long_ssid = "a".repeat(33);
        assert!(build_join_blob_v2(&long_ssid, "pass").is_err());
        let long_pass = "p".repeat(65);
        assert!(build_join_blob_v2("ssid", &long_pass).is_err());
    }

    #[test]
    fn version_and_battery_feature_thresholds_and_sentinel() {
        let v3861 = parse_version_and_battery(&[1, 2, 3, 8, 61, 88]).unwrap();
        assert_eq!(v3861.hw_version, "1.2");
        assert_eq!(v3861.fw_version, "3.8.61");
        assert_eq!(v3861.battery_pct, 88);
        assert!(!v3861.is_bp_device);
        assert!(!v3861.is_uninitialized);
        assert!(v3861.features.scramble_capable);
        assert!(v3861.features.is_dynamic);
        assert!(v3861.features.quick_connection);
        assert!(v3861.features.device_full_log_support);
        assert!(v3861.features.paging_wifi_search_support);
        assert!(!v3861.features.v2_join_blob);

        let v4019 = parse_version_and_battery(&[1, 2, 4, 0, 19, 95, 1]).unwrap();
        assert_eq!(v4019.fw_version, "4.0.19");
        assert!(v4019.is_bp_device);
        assert!(v4019.features.v2_join_blob);

        let sentinel = parse_version_and_battery(&[0, 0, 77, 50, 95, 0]).unwrap();
        assert!(sentinel.is_uninitialized);
        assert!(!sentinel.features.scramble_capable);
        assert!(!sentinel.features.paging_wifi_search_support);

        let v240 = parse_version_and_battery(&[1, 0, 2, 40, 1, 50]).unwrap();
        assert!(v240.features.quick_connection);
        assert!(!v240.features.device_full_log_support);
    }

    #[test]
    fn client_ip_dev_conn_and_alerts_decode() {
        assert_eq!(
            parse_client_ip_address(&[192, 0, 2, 42, 0, 0]),
            Some("192.0.2.42".to_string())
        );
        assert_eq!(parse_client_ip_address(&[192, 0, 2, 42, 1]), None);
        assert_eq!(parse_client_ip_address(&[0, 0, 0, 0, 0]), None);

        let dc = parse_dev_conn(&[1, 0, 0, 1]).unwrap();
        assert_eq!(dc.conn_type, ConnectionType::Client);
        assert_eq!(dc.rhost_status, RhostConnectionStatus::Connected);
        assert_eq!(dc.stream_status, StreamStatus::Off);
        assert_eq!(dc.cmd_iface, CommandInterface::Wifi);

        assert_eq!(parse_ble_alert(&[3, 0, 0]), Some(BleAlert::ChangeWifiOk));
        assert_eq!(parse_ble_alert(&[1, 1, 0]), Some(BleAlert::ChangeWifiFail));
        assert_eq!(parse_signal_strength(&[0x01]), None);
        assert_eq!(parse_signal_strength(&[(-58i8) as u8]), Some(-58));
    }

    #[test]
    fn ap_mode_ninety_six_byte_plaintext_splits_ssid_and_phrase() {
        let mut pt = [0u8; 96];
        pt[..12].copy_from_slice(b"MLM2PRO-AP_1");
        pt[32..45].copy_from_slice(b"hotspot-pass1");

        let creds = parse_ap_mode(&pt).expect("96B AP_MODE must parse");
        assert_eq!(creds.ssid, "MLM2PRO-AP_1");
        assert_eq!(creds.phrase, "hotspot-pass1");
        assert!(!format!("{creds:?}").contains("hotspot-pass1"));

        // Full 32/64-byte slots with no NUL padding at all.
        let mut full = [0u8; 96];
        full[..32].copy_from_slice(b"0123456789abcdefghijAAAAAAAAAAAA");
        full[32..96]
            .copy_from_slice(b"0123456789abcdefghij0123456789abcdefghij0123456789ABCDEFGHIJKLMN");
        let full = parse_ap_mode(&full).expect("fully packed AP_MODE must parse");
        assert_eq!(full.ssid.len(), 32);
        assert_eq!(full.phrase.len(), 64);

        // A NUL inside a slot ends the string, the rest is ignored.
        let mut mid = [0u8; 96];
        mid[..5].copy_from_slice(b"AP_12");
        mid[5] = 0;
        mid[6..10].copy_from_slice(b"junk");
        mid[32..36].copy_from_slice(b"pw12");
        let mid = parse_ap_mode(&mid).expect("NUL-terminated AP_MODE must parse");
        assert_eq!(mid.ssid, "AP_12");
        assert_eq!(mid.phrase, "pw12");
    }

    #[test]
    fn ap_mode_rejects_short_and_empty_payloads() {
        assert!(parse_ap_mode(&[]).is_err());
        assert!(parse_ap_mode(&[0u8; 32]).is_err(), "no phrase byte at all");
        // SSID slot present but empty, one phrase byte.
        let mut empty_ssid = [0u8; 33];
        empty_ssid[32] = b'x';
        assert!(parse_ap_mode(&empty_ssid).is_err());
        // Truncated GATT read that still carries the SSID is accepted.
        let mut short = b"AP_9".to_vec();
        short.extend_from_slice(&[0u8; 28]);
        short.extend_from_slice(b"pw");
        assert_eq!(short.len(), 34);
        let short = parse_ap_mode(&short).expect("SSID + phrase must parse");
        assert_eq!(short.ssid, "AP_9");
        assert_eq!(short.phrase, "pw");
    }

    #[test]
    fn client_ip_accepts_fw_4_1_19_four_byte_binary_payload() {
        assert_eq!(
            parse_client_ip_address(&[192, 0, 2, 10]),
            Some("192.0.2.10".to_string())
        );
        assert_eq!(parse_client_ip_address(b"MLM2_MLM2_MLM2"), None);
        assert_eq!(parse_client_ip_address(&[192, 0]), None);
        assert_eq!(parse_client_ip_address(&[0, 0, 0, 0]), None);
        assert_eq!(parse_client_ip_address(&[255, 255, 255, 255]), None);
        assert_eq!(
            parse_client_ip_address(&[192, 0, 2, 10, 1]),
            None,
            "legacy status byte must still gate the address"
        );
    }

    #[test]
    fn paging_wifi_scan_reassembly_and_unescape() {
        let mut asm = WifiScanAssembler::default();
        assert!(asm.push_chunk(b"Shop\\x20Wifi\n-55\n").is_none());
        assert!(asm.push_chunk(b"\nWeakNet\n-82\n").is_none());
        let done = asm
            .push_chunk(b"\nShop\\x20Wifi\n-49\nOffice\n-63")
            .expect("final chunk completes scan");

        assert_eq!(
            done,
            vec![
                WifiNetworkEntry {
                    ssid: "Shop Wifi".to_string(),
                    rssi: -49
                },
                WifiNetworkEntry {
                    ssid: "Office".to_string(),
                    rssi: -63
                },
                WifiNetworkEntry {
                    ssid: "WeakNet".to_string(),
                    rssi: -82
                },
            ]
        );
    }

    #[test]
    fn wifi_scan_hidden_ssid_preserves_pair_alignment() {
        let mut asm = WifiScanAssembler::default();
        // First chunk (start): a visible network.
        assert!(asm.push_chunk(b"NetA\n-50\n").is_none());
        // Continuation chunk: hidden network — empty SSID line then its RSSI.
        assert!(asm.push_chunk(b"\n\n-65\n").is_none());
        // Final chunk: no trailing `\n` completes the scan.
        let done = asm
            .push_chunk(b"\nShop Wifi\n-49")
            .expect("final chunk completes scan");

        // The empty SSID line must NOT shift the pairs: "(Hidden)" keeps -65
        // and "Shop Wifi" keeps -49.
        assert_eq!(
            done,
            vec![
                WifiNetworkEntry {
                    ssid: "Shop Wifi".to_string(),
                    rssi: -49
                },
                WifiNetworkEntry {
                    ssid: "NetA".to_string(),
                    rssi: -50
                },
                WifiNetworkEntry {
                    ssid: "(Hidden)".to_string(),
                    rssi: -65
                },
            ]
        );
    }

    #[test]
    fn wifi_scan_first_chunk_hidden_ssid_and_legacy_hidden_ssid() {
        // Multi-chunk scan starting with a hidden SSID (`\n-65\n`).
        let mut asm = WifiScanAssembler::default();
        assert!(asm.push_chunk(b"\n-65\n").is_none());
        let done = asm
            .push_chunk(b"\nNetA\n-50")
            .expect("final chunk completes scan");
        assert_eq!(
            done,
            vec![
                WifiNetworkEntry {
                    ssid: "NetA".to_string(),
                    rssi: -50
                },
                WifiNetworkEntry {
                    ssid: "(Hidden)".to_string(),
                    rssi: -65
                },
            ]
        );

        // Single-chunk scan starting with a hidden SSID.
        let single = asm
            .push_chunk(b"\n-72\nOffice\n-40")
            .expect("single chunk completes scan");
        assert_eq!(
            single,
            vec![
                WifiNetworkEntry {
                    ssid: "Office".to_string(),
                    rssi: -40
                },
                WifiNetworkEntry {
                    ssid: "(Hidden)".to_string(),
                    rssi: -72
                },
            ]
        );

        // Legacy comma-delimited scan preserving empty SSIDs while dropping a
        // single trailing comma empty entry.
        let legacy = parse_legacy_wifi_scan(b"NetA,-50,,-65,NetB,-70,\0");
        assert_eq!(
            legacy,
            vec![
                WifiNetworkEntry {
                    ssid: "NetA".to_string(),
                    rssi: -50
                },
                WifiNetworkEntry {
                    ssid: "(Hidden)".to_string(),
                    rssi: -65
                },
                WifiNetworkEntry {
                    ssid: "NetB".to_string(),
                    rssi: -70
                },
            ]
        );

        let legacy_first_hidden = parse_legacy_wifi_scan(b",-65,NetA,-50");
        assert_eq!(
            legacy_first_hidden,
            vec![
                WifiNetworkEntry {
                    ssid: "NetA".to_string(),
                    rssi: -50
                },
                WifiNetworkEntry {
                    ssid: "(Hidden)".to_string(),
                    rssi: -65
                },
            ]
        );
    }
}
