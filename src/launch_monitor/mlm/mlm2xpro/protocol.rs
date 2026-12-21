//! V3 ids, envelopes and payloads. No I/O and no state.

use crate::launch_monitor::mlm::ids::{
    unscramble_embedded, STATIC_COMM_SEED_HEX, STATIC_PEER_ID_HEX,
};
use crate::transform::{scramble_with_offset, unscramble_with_offset};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::time::Duration;
use uuid::Uuid;

/// Only marks the unit as a V3 one.
pub const MARKER: Uuid = Uuid::from_u128(0xA1B2C3D4_0001_4000_8000_00805F9B34FB);
pub const COMMAND: Uuid = Uuid::from_u128(0xA1B2C3D4_0002_4000_8000_00805F9B34FB);
pub const EVENT: Uuid = Uuid::from_u128(0xA1B2C3D4_0003_4000_8000_00805F9B34FB);
pub const HEARTBEAT: Uuid = Uuid::from_u128(0xA1B2C3D4_0004_4000_8000_00805F9B34FB);
/// Resets the unit's Bluetooth bond.
#[allow(dead_code)] // Never written: nothing here asks to unpair.
pub const UNPAIR: Uuid = Uuid::from_u128(0xA1B2C3D4_0005_4000_8000_00805F9B34FB);

/// Written as is, without a frame, to [`HEARTBEAT`].
pub const HEARTBEAT_PING: [u8; 1] = [0x01];

/// Commands, under the ids that go over the wire. These differ from the ids the
/// vendor app uses above its native library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Activation, pause and resume are not supported yet.
pub enum Command {
    ApiAuthenticate,
    StartSession,
    EndSession,
    Arm,
    Disarm,
    CheckBattery,
    SetSessionInfo,
    ConfigureSleep,
    SetClub,
    GetDeviceInfo,
    Pause,
    Resume,
    SetPartnerId,
    SetDeviceTime,
    /// Join a Wi-Fi network over Bluetooth. BLE only; the experimental Wi-Fi
    /// mode sends it while provisioning. The wire id is the one the vendor
    /// library's `ConnectNetworkHandler` sends (`sendAndWaitRaw`, id 1008).
    ConnectNetwork,
    /// Ask the unit which network it is on. BLE or LAN; the join path runs
    /// it as the vendor's recovery does, to verify a join whose reply
    /// carried no address. The wire id is the one the vendor library's
    /// `GetNetworkStatusHandler` sends (id 1055), and the layout is proven
    /// from that handler (libV3Lib.so @0x1b5370): `Data` is the empty
    /// string, `IsEncrypted` false. The vendor's own wait is 5 s
    /// (@0x1b53c0), and the native code verifies joins with it
    /// (`BleWifi` recovery, @0x15c47c).
    GetNetworkStatus,
}

impl Command {
    pub fn id(self) -> u16 {
        match self {
            Self::ApiAuthenticate => 10001,
            Self::StartSession => 10002,
            Self::EndSession => 10003,
            Self::Arm => 10004,
            Self::Disarm => 10005,
            Self::CheckBattery => 10007,
            Self::SetSessionInfo => 10008,
            Self::ConfigureSleep => 10011,
            Self::SetClub => 10021,
            Self::GetDeviceInfo => 10026,
            Self::Pause => 10032,
            Self::Resume => 10033,
            Self::SetPartnerId => 4029,
            Self::SetDeviceTime => 6000,
            // From the vendor library: `ConnectNetworkHandler` sends 1008 and
            // `GetNetworkStatusHandler` sends 1055 through `sendAndWaitRaw`;
            // the same library's `toAPICommand`/`sendRawCommand` map every
            // other id above, and all of them match the ids in this enum.
            Self::ConnectNetwork => 1008,
            Self::GetNetworkStatus => 1055,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ApiAuthenticate => "APICommand::APIAuthenticate",
            Self::StartSession => "APICommand::StartSession",
            Self::EndSession => "APICommand::EndSession",
            Self::Arm => "APICommand::ArmDevice",
            Self::Disarm => "APICommand::DisarmDevice",
            Self::CheckBattery => "APICommand::CheckBattery",
            Self::SetSessionInfo => "APICommand::SetSessionInfo",
            Self::ConfigureSleep => "APICommand::ConfigureSleep",
            Self::SetClub => "APICommand::SetGolfClubType",
            Self::GetDeviceInfo => "APICommand::GetDeviceInfo",
            // What the vendor's library sends for 10032.
            Self::Pause => "APICommand::ManuTestRun",
            Self::Resume => "APICommand::Resume",
            Self::SetPartnerId => "APICommand::SetPartnerId",
            Self::SetDeviceTime => "APICommand::SetDeviceTime",
            // The discovery commands are not under the APICommand name; these
            // are the names the vendor library's handlers send with.
            Self::ConnectNetwork => "ConnectNetwork",
            Self::GetNetworkStatus => "GetNetworkStatus",
        }
    }

    /// The command's usual encryption. `ApiAuthenticate` is the exception:
    /// it has both the encrypted form (the flag is what [`encode`] writes
    /// for it) and a plaintext fallback, and the body's shape tells them
    /// apart there. Only `Resume` else really carries scrambled data.
    pub fn is_scrambled(self) -> bool {
        matches!(
            self,
            Self::ApiAuthenticate
                | Self::SetSessionInfo
                | Self::ConfigureSleep
                | Self::SetClub
                | Self::Resume
        )
    }

    pub fn timeout(self) -> Duration {
        Duration::from_secs(match self {
            Self::ConfigureSleep => 5,
            // The vendor's own wait for the network status
            // (`GetNetworkStatusHandler`, libV3Lib.so @0x1b53c0).
            Self::GetNetworkStatus => 5,
            Self::SetPartnerId => 8,
            // The APK's wait for the sign-in (`APIAuthenticate`).
            Self::ApiAuthenticate => 15,
            // The vendor's own wait for a 30 s request: Timeout*1000 + 5000.
            Self::ConnectNetwork => 35,
            _ => 10,
        })
    }
}

/// The wire ids the vendor library maps the app-level ids to, taken from
/// `libV3Lib.so` (`toAPICommand` + `sendRawCommand`: `CommandID = enum & 0xFFFF`).
/// Every one matches [`Command::id`]; kept here as the documented cross-check.
#[cfg(test)]
mod vendor_wire_ids {
    use super::Command;

    #[test]
    fn the_wire_ids_match_the_vendor_library() {
        let expected = [
            (Command::ApiAuthenticate, 10001u16),
            (Command::StartSession, 10002),
            (Command::EndSession, 10003),
            (Command::Arm, 10004),
            (Command::Disarm, 10005),
            (Command::CheckBattery, 10007),
            (Command::SetSessionInfo, 10008),
            (Command::ConfigureSleep, 10011),
            (Command::SetClub, 10021),
            (Command::GetDeviceInfo, 10026),
            (Command::Pause, 10032),
            (Command::Resume, 10033),
            (Command::ConnectNetwork, 1008),
            (Command::GetNetworkStatus, 1055),
        ];
        for (command, id) in expected {
            assert_eq!(command.id(), id, "{}", command.name());
        }
    }
}

/// Fields in the order the vendor's library writes them.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Outbound<'a> {
    #[serde(rename = "CommandID")]
    command_id: u16,
    command_name: &'a str,
    command_number: u32,
    data: &'a Value,
    #[serde(rename = "IsEncrypted")]
    is_scrambled: bool,
}

/// The JSON of one command; `Value::Null` for no data.
///
/// `ApiAuthenticate` has two wire forms and the envelope says which: the
/// encrypted one carries a base64 string body ([`auth_body_encrypted`]), the
/// plaintext fallback a JSON object. Every other command keeps its fixed
/// flag.
///
/// `SetSessionInfo`, `ConfigureSleep` and `SetClub` carry `IsEncrypted:
/// true` and are encrypted under the static Bluetooth key here; a session on
/// another key uses [`encode_with_key`].
pub fn encode(command: Command, number: u32, data: &Value) -> Vec<u8> {
    match comm_seed() {
        Ok(key) => encode_with_key(command, number, data, &key),
        Err(_) => encode_with_key(command, number, data, &[0u8; 32]),
    }
}

/// Whether the command's `Data` goes out encrypted under the session key
/// (`V3ApiManager.runExecuteCommand`, `isEncrypted=true`): 10008, 10011,
/// 10021. `ApiAuthenticate` builds its own body ([`auth_body_encrypted`]).
pub fn encrypts_data(command: Command) -> bool {
    matches!(
        command,
        Command::SetSessionInfo | Command::ConfigureSleep | Command::SetClub
    )
}

/// [`encode`] with the active session comm `key`: the encrypting commands'
/// data gets the UTC `TS` added and is scrambled under `key` with
/// [`COMM_OFFSET`], base64 on the wire - the vendor's `encrypt()`.
pub fn encode_with_key(command: Command, number: u32, data: &Value, key: &[u8; 32]) -> Vec<u8> {
    let sealed;
    let data = if encrypts_data(command) && !data.is_string() {
        sealed = seal_data(data, key).unwrap_or_else(|_| data.clone());
        &sealed
    } else {
        data
    };
    let is_scrambled = match command {
        Command::ApiAuthenticate => data.is_string(),
        other => other.is_scrambled(),
    };
    let message = Outbound {
        command_id: command.id(),
        command_name: command.name(),
        command_number: number,
        data,
        is_scrambled,
    };
    serde_json::to_vec(&message).expect("plain values always serialize")
}

/// `data` plus the vendor's UTC `TS`, scrambled under `key` and base64'd.
pub fn seal_data(data: &Value, key: &[u8; 32]) -> Result<Value> {
    let mut body = match data {
        Value::Object(map) => map.clone(),
        Value::Null => Map::new(),
        other => {
            let mut map = Map::new();
            map.insert("Data".into(), other.clone());
            map
        }
    };
    body.insert("TS".into(), Value::String(auth_timestamp()));
    let plain = serde_json::to_vec(&Value::Object(body)).context("the body does not serialize")?;
    let scrambled = scramble_with_offset(&plain, key, &COMM_OFFSET)
        .context("the body could not be scrambled")?;
    Ok(Value::String(
        base64::engine::general_purpose::STANDARD.encode(scrambled),
    ))
}

/// The UTC timestamp of an `ApiAuthenticate` payload, in the vendor's
/// `dd-MM-yyyy-HH-mm-ss` shape: its `encrypt()` adds a `TS` to the body
/// before encrypting it (Rapsodo Golf 2.1.3, `V3ApiManager.encrypt`).
pub fn auth_timestamp() -> String {
    chrono::Utc::now().format("%d-%m-%Y-%H-%M-%S").to_string()
}

/// The V3 `ApiAuthenticate` body: the keys plus the UTC timestamp, in the
/// vendor's field order.
pub fn auth_body(partner_id: &str, api_key: &str, secret_key: &str) -> Value {
    json!({
        "PartnerId": partner_id,
        "ApiKey": api_key,
        "SecretKey": secret_key,
        "TS": auth_timestamp(),
    })
}

/// The encrypted `ApiAuthenticate` wire data: [`auth_body`] scrambled under
/// `key` with [`COMM_OFFSET`] and base64-encoded — the form the vendor's
/// `encrypt()` produces for `IsEncrypted: true`.
pub fn auth_body_encrypted(
    partner_id: &str,
    api_key: &str,
    secret_key: &str,
    key: &[u8; 32],
) -> Result<Value> {
    let plain = serde_json::to_vec(&auth_body(partner_id, api_key, secret_key))
        .context("the auth body does not serialize")?;
    let scrambled = scramble_with_offset(&plain, key, &COMM_OFFSET)
        .context("the auth body could not be scrambled")?;
    Ok(Value::String(
        base64::engine::general_purpose::STANDARD.encode(scrambled),
    ))
}

/// Decode a base64 comm key into its 32 bytes.
pub fn decode_comm_key(text: &str) -> Result<[u8; 32]> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .context("the comm key is not base64")?;
    bytes
        .try_into()
        .map_err(|_| anyhow!("the comm key is not 32 bytes"))
}

/// Events. 9040 and 10100 answer commands.
pub mod event {
    pub const DEVICE_DISCONNECTED: u16 = 2000;
    pub const DEVICE_PARAMS: u16 = 2001;
    pub const DEVICE_INFO: u16 = 2002;
    pub const SHOT_PARAMETERS: u16 = 2006;
    pub const SHOT_TRIGGER: u16 = 2007;
    pub const GOLF_CLUB_DETECTED: u16 = 2008;
    pub const SLEEP_MODE: u16 = 2010;
    pub const POWER_OFF_MODE: u16 = 2011;
    pub const LOW_BATTERY: u16 = 2012;
    pub const CRITICAL_BATTERY: u16 = 2013;
    pub const HEAT_WARNING: u16 = 2014;
    pub const CLUB_DATA: u16 = 2021;
    pub const DEVICE_ARMED: u16 = 2023;
    pub const DEVICE_DISARMED: u16 = 2024;
    pub const BALL_ALIGNMENT: u16 = 2025;
    /// The ball position within the hitting area.
    pub const HITTING_AREA: u16 = 2034;
    /// A file the unit holds is ready to download.
    pub const FILE_READY: u16 = 2038;
    pub const SHOT_COMPLETED: u16 = 2039;
    pub const HEARTBEAT_SIGNAL: u16 = 8005;
    pub const SET_PARTNER_ID_RESULT: u16 = 9040;
    pub const COMMAND_RESULT: u16 = 10100;
}

/// One message from the unit. The first four fields are required.
#[derive(Debug, Clone, Deserialize)]
pub struct Envelope {
    #[serde(rename = "EventID")]
    pub event_id: u16,
    #[serde(rename = "EventName")]
    pub event_name: String,
    #[allow(dead_code)]
    #[serde(rename = "EventNumber")]
    pub event_number: u32,
    #[allow(dead_code)]
    #[serde(rename = "DeviceID")]
    pub device_id: u64,
    #[serde(rename = "IsEncrypted", default)]
    pub is_scrambled: bool,
    #[serde(rename = "Data", default)]
    pub data: Value,
}

impl Envelope {
    /// The event id to route by. The unit pushes `DeviceParams` under
    /// `EventID 2006` (`EventName: "APIEvent::DeviceParams"`), the id shot
    /// parameters use too, so a name that says `DeviceParams` wins.
    pub fn routed_event_id(&self) -> u16 {
        if self.event_name.contains("DeviceParams") {
            event::DEVICE_PARAMS
        } else {
            self.event_id
        }
    }
}

/// The vendor's fixed offset for Bluetooth. The seed is [`STATIC_COMM_SEED_HEX`].
pub(crate) const COMM_OFFSET: [u8; 16] = *b"rpsdmBdM\x01bR\x02cks!";

fn built_in(hex_text: &str) -> Result<String> {
    Ok(String::from_utf8(unscramble_embedded(hex_text)?)?)
}

/// What `SetPartnerId` announces.
pub fn peer_id() -> Result<String> {
    built_in(STATIC_PEER_ID_HEX)
}

/// The static Bluetooth communication key (`BLUETOOTH_COMMUNICATION_KEY`).
pub(crate) fn comm_seed() -> Result<[u8; 32]> {
    let text = built_in(STATIC_COMM_SEED_HEX)?;
    let key = base64::engine::general_purpose::STANDARD.decode(text)?;
    key.try_into().map_err(|_| anyhow!("key of the wrong size"))
}

/// `data`, unscrambled if it says so: base64 of the scrambled JSON.
pub fn open_data(data: Value, is_scrambled: bool) -> Result<Value> {
    open_data_with(data, is_scrambled, &comm_seed()?)
}

/// [`open_data`] under the active session comm `key`: the licence's on TCP,
/// the static Bluetooth one over BLE. When `key` is not the static key and
/// does not open the data, the static key gets one try.
pub fn open_data_with(data: Value, is_scrambled: bool, key: &[u8; 32]) -> Result<Value> {
    if !is_scrambled {
        return Ok(data);
    }
    let text = data.as_str().context("scrambled data is not text")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(text)?;
    // The vendor's app strips an IV some messages start with.
    let bytes = bytes.strip_prefix(&COMM_OFFSET).unwrap_or(&bytes);
    let open = |key: &[u8; 32]| -> Result<Value> {
        let plain = unscramble_with_offset(bytes, key, &COMM_OFFSET)?;
        serde_json::from_slice(&plain).context("unscrambled data is not JSON")
    };
    match open(key) {
        Ok(value) => Ok(value),
        Err(first) => match comm_seed() {
            Ok(static_key) if &static_key != key => open(&static_key).map_err(|_| first),
            _ => Err(first),
        },
    }
}

pub fn decode(message: &[u8]) -> Result<Envelope> {
    decode_with(message, &comm_seed()?)
}

/// [`decode`] under the active session comm `key` ([`open_data_with`]).
pub fn decode_with(message: &[u8], key: &[u8; 32]) -> Result<Envelope> {
    let mut envelope: Envelope = serde_json::from_slice(message)?;
    envelope.data = open_data_with(std::mem::take(&mut envelope.data), envelope.is_scrambled, key)
        .with_context(|| format!("event {}", envelope.event_id))?;
    Ok(envelope)
}

/// Data of event 10100.
#[derive(Debug, Clone, Deserialize)]
pub struct CommandResult {
    #[serde(rename = "CommandNumber", default)]
    pub command_number: u32,
    #[serde(rename = "CommandID", default)]
    pub command_id: u16,
    #[serde(rename = "ErrorCode", default)]
    pub error_code: i32,
    #[serde(rename = "Message", default)]
    pub message: Option<String>,
    #[serde(rename = "Data", default)]
    pub data: Value,
    #[serde(rename = "IsEncrypted", default)]
    pub is_scrambled: bool,
}

/// Whether `result` answers the `command` the app sent with `number`.
///
/// The unit echoes the command number for most answers, but it answered the
/// successful SetDeviceTime with `CommandNumber: 0` and its CommandID (the
/// 2026-12-20 log, FW 1.12.7). A zero number is therefore matched by the
/// command ID; a zero number with a foreign ID, or a non-zero number that
/// does not match, is a stale or foreign answer and stays rejected.
pub fn result_matches(result: &CommandResult, number: u32, command: Command) -> bool {
    result.command_number == number
        || (result.command_number == 0 && result.command_id == command.id())
}

pub const SUCCESS: i32 = 0;
pub const BUSY: i32 = 8;
pub const IN_SESSION: i32 = 11;

pub fn error_text(code: i32) -> &'static str {
    match code {
        SUCCESS => "success",
        1 => "invalid argument",
        2 => "not signed in",
        3 => "licence limitation",
        4 => "sign-in failed",
        5 => "unauthorized device",
        BUSY => "the unit is busy",
        9 => "battery too low",
        10 => "not enough space on the unit",
        IN_SESSION => "already in a session",
        14 => "invalid seed",
        16 => "not supported",
        100 => "transport timeout",
        101 => "not connected",
        103 => "unknown command",
        104 => "internal error",
        105 => "aborted",
        106 => "the unit must be unpaired by hand",
        _ => "failed",
    }
}

/// What to tell the user when the unit refuses to arm.
pub fn arm_advice(code: i32) -> &'static str {
    match code {
        BUSY => "The launch monitor is busy. Wait a moment, then click ARM.",
        9 => "The launch monitor's battery is too low. Charge it first.",
        10 => "The launch monitor's storage is full.",
        _ => "The launch monitor could not get ready. Click ARM to try again.",
    }
}

/// Whether the code means the unit wants the vendor's activation first.
pub fn needs_activation(code: i32) -> bool {
    matches!(code, 2..=5)
}

/// Whether an `ApiAuthenticate` refusal with this code deserves the
/// plaintext retry: 103 ("unknown command") and 16 ("not supported") mean
/// the unit does not use 10001 at all, in either form; every other refusal
/// is the unit's verdict on the key material, and the unencrypted form is
/// worth one try. The LAN key walk and the join path's authentication both
/// follow this rule.
pub fn auth_refusal_wants_plaintext(code: i32) -> bool {
    !matches!(code, 103 | 16)
}

fn number(data: &Value, key: &str) -> Option<f64> {
    let value = data.get(key)?;
    let number = value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok());
    number.filter(|n| n.is_finite())
}

fn flag(data: &Value, key: &str) -> Option<bool> {
    let value = data.get(key)?;
    value.as_bool().or_else(|| value.as_f64().map(|n| n != 0.0))
}

fn text(data: &Value, key: &str) -> Option<String> {
    let value = data.get(key)?.as_str()?.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// A shot. Covers both known field sets: the 25 the vendor app reads and the
/// 29 of its native library. Speeds are in m/s, angles in degrees, spin in
/// RPM and distances in meters.
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // Some are only logged.
pub struct ShotParameters {
    pub ball_speed: Option<f64>,
    pub club_speed: Option<f64>,
    pub launch_angle: Option<f64>,
    pub launch_direction: Option<f64>,
    pub spin_rate: Option<f64>,
    pub spin_axis: Option<f64>,
    pub back_spin: Option<f64>,
    pub side_spin: Option<f64>,
    pub carry: Option<f64>,
    pub carry_total: Option<f64>,
    pub side_carry: Option<f64>,
    pub side_angle: Option<f64>,
    pub apex: Option<f64>,
    pub rolling: Option<f64>,
    pub decent_angle: Option<f64>,
    pub attack_angle: Option<f64>,
    pub club_path: Option<f64>,
    pub club_type: Option<String>,
    pub shot_type: Option<String>,
    pub valid_shot: Option<bool>,
    pub valid_club: Option<bool>,
    pub valid_spin: Option<bool>,
}

impl ShotParameters {
    pub fn parse(data: &Value) -> Self {
        let n = |key| number(data, key);
        Self {
            ball_speed: n("BallSpeed"),
            club_speed: n("ClubSpeed"),
            launch_angle: n("LaunchAngle"),
            launch_direction: n("LaunchDirection"),
            spin_rate: n("SpinRate"),
            spin_axis: n("SpinAxis"),
            back_spin: n("BackSpin"),
            side_spin: n("SideSpin"),
            carry: n("Carry"),
            carry_total: n("CarryTotal"),
            side_carry: n("SideCarry"),
            side_angle: n("SideAngle"),
            apex: n("Apex"),
            rolling: n("Rolling"),
            decent_angle: n("DecentAngle"),
            attack_angle: n("AttackAngle").or_else(|| n("ClubAoA")),
            club_path: n("ClubPath"),
            club_type: text(data, "ClubType"),
            shot_type: text(data, "strShotType"),
            valid_shot: flag(data, "ValidShotParams"),
            valid_club: flag(data, "ValidClubParams"),
            valid_spin: flag(data, "ValidSpinParams"),
        }
    }
}

/// Club data sent apart from the shot.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ClubParameters {
    pub attack_angle: Option<f64>,
    pub path: Option<f64>,
}

impl ClubParameters {
    /// `None` if the unit says the values are not valid.
    pub fn parse(data: &Value) -> Option<Self> {
        (flag(data, "ValidClubParams") != Some(false)).then(|| Self {
            attack_angle: number(data, "AttackAngle"),
            path: number(data, "ClubPath"),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tilt {
    Level,
    TooFarForward,
    TooFarBack,
}

/// The unit's score from which it counts as tilted.
const TILT_LIMIT: f64 = 0.3;

/// The hitting area as the unit sees it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BallPosition {
    /// The corner and limit values, in the MLM2PRO's full resolution.
    pub coords: Vec<(String, f64)>,
    pub tilt: Option<Tilt>,
}

impl BallPosition {
    pub fn parse(data: &Value) -> Self {
        let empty = Map::new();
        let coords = data.as_object().unwrap_or(&empty).iter();
        let coords = coords.filter_map(|(key, value)| {
            // V3 sends the unit's own rectangles at half size. The `gs` ones
            // are for the other camera and already full size.
            let half = ["rx", "ry", "narrowr"].iter().any(|p| key.starts_with(p));
            let value = value.as_f64()?;
            Some((key.clone(), if half { value * 2.0 } else { value }))
        });
        let tilt = match text(data, "tiltAngleStatus").as_deref() {
            Some("OK") => Some(Tilt::Level),
            Some("tiltedTooFront") => Some(Tilt::TooFarForward),
            Some("tiltedTooBackwards") => Some(Tilt::TooFarBack),
            _ => number(data, "tiltAngleStatusScore").map(|score| {
                if score <= -TILT_LIMIT {
                    Tilt::TooFarForward
                } else if score >= TILT_LIMIT {
                    Tilt::TooFarBack
                } else {
                    Tilt::Level
                }
            }),
        };
        Self {
            coords: coords.collect(),
            tilt,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BallAlignment {
    pub active_balls: u32,
    pub locked_on_ball: bool,
}

impl BallAlignment {
    pub fn parse(data: &Value) -> Self {
        Self {
            active_balls: number(data, "numActiveBalls").unwrap_or(0.0) as u32,
            locked_on_ball: flag(data, "isLockedOnBallOfInterest").unwrap_or(false),
        }
    }
}

/// What `GetDeviceInfo` tells.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceInfo {
    pub api_version: Option<String>,
    pub firmware: Option<String>,
    pub name: Option<String>,
    pub product: Option<String>,
}

impl DeviceInfo {
    pub fn parse(data: &Value) -> Self {
        Self {
            api_version: text(data, "ApiVersion"),
            firmware: text(data, "FwVersion"),
            name: text(data, "Name"),
            product: text(data, "Product"),
        }
    }

    /// Whether the unit is older than the V3 API. An unknown version is not.
    pub fn is_older_than_v3(&self) -> bool {
        let version = self.api_version.as_deref().unwrap_or_default();
        let major = version.trim_start_matches('v').split('.').next();
        major
            .and_then(|m| m.parse::<u32>().ok())
            .is_some_and(|m| m < 3)
    }
}

/// The unit's regular status report, also the answer to `CheckBattery`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceParams {
    pub battery: Option<u8>,
    pub charging: Option<bool>,
    pub firmware: Option<String>,
}

impl DeviceParams {
    pub fn parse(data: &Value) -> Self {
        let battery = data.get("BatteryStatus").unwrap_or(data);
        Self {
            battery: number(battery, "Percentage").map(|p| p.clamp(0.0, 100.0) as u8),
            charging: flag(battery, "IsCharging"),
            firmware: text(data, "FwVersion"),
        }
    }
}

#[cfg(test)]
pub mod fixtures {
    use serde_json::{json, Value};

    pub fn event(id: u16, data: Value) -> Vec<u8> {
        let message = json!({
            "EventID": id, "EventName": format!("APIEvent::Test{id}"),
            "EventNumber": 1, "DeviceID": 0, "IsEncrypted": false, "Data": data,
        });
        serde_json::to_vec(&message).unwrap()
    }

    pub fn result(number: u32, error: i32, data: Value) -> Vec<u8> {
        result_with_id(number, 0, error, data)
    }

    /// A command result carrying the unit's CommandID. The real unit
    /// answered the successful SetDeviceTime with CommandNumber 0 and
    /// CommandID 6000 (2026-12-20 log, FW 1.12.7), so the id is what a
    /// zero-numbered answer has to be matched on.
    pub fn result_with_id(number: u32, id: u16, error: i32, data: Value) -> Vec<u8> {
        event(
            super::event::COMMAND_RESULT,
            json!({"CommandNumber": number, "CommandID": id, "ErrorCode": error,
                   "Message": "", "Data": data, "IsEncrypted": false}),
        )
    }

    /// Made up from the field tables, not recorded.
    pub fn shot() -> Value {
        json!({
            "BallSpeed": 60.0, "ClubSpeed": 42.0, "LaunchAngle": 14.256,
            "LaunchDirection": -1.5, "SpinRate": 3000.4, "SpinAxis": 6.0,
            "BackSpin": 2983.6, "SideSpin": 313.6, "Carry": 150.0,
            "ValidShotParams": true, "ValidClubParams": true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transform::scramble_with_offset;
    use serde_json::json;

    #[test]
    fn a_zero_numbered_result_matches_only_its_own_command() {
        let result = |number: u32, id: u16| CommandResult {
            command_number: number,
            command_id: id,
            error_code: 0,
            message: None,
            data: Value::Null,
            is_scrambled: false,
        };
        // The unit's real shape: a successful 6000 answered with number 0.
        assert!(result_matches(&result(0, 6000), 1, Command::SetDeviceTime));
        // A zero number with a foreign id is not this command's answer.
        assert!(!result_matches(&result(0, 10026), 1, Command::SetDeviceTime));
        // A non-zero number that does not match is rejected.
        assert!(!result_matches(&result(7, 6000), 1, Command::SetDeviceTime));
        // An echoed number is accepted even without an id.
        assert!(result_matches(&result(3, 0), 3, Command::GetDeviceInfo));
    }

    #[test]
    fn a_result_without_a_command_number_falls_back_to_its_id() {
        let value = json!({"CommandID": 6000, "ErrorCode": 0});
        let result: CommandResult = serde_json::from_value(value).unwrap();
        assert_eq!(result.command_number, 0);
        assert!(result_matches(&result, 1, Command::SetDeviceTime));
    }

    #[test]
    fn a_command_is_written_exactly_as_the_app_writes_it() {
        let json = encode(Command::Arm, 7, &Value::Null);
        assert_eq!(
            String::from_utf8(json).unwrap(),
            r#"{"CommandID":10004,"CommandName":"APICommand::ArmDevice","CommandNumber":7,"Data":null,"IsEncrypted":false}"#
        );
        // 10021's data is encrypted: envelope fields as written, Data a
        // base64 string that opens to the club and a UTC TS.
        let json = encode(Command::SetClub, 8, &json!({"ClubType": "PT"}));
        let value: Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(value["CommandID"], 10021);
        assert_eq!(value["CommandName"], "APICommand::SetGolfClubType");
        assert_eq!(value["CommandNumber"], 8);
        assert_eq!(value["IsEncrypted"], true);
        let body = open_data(value["Data"].clone(), true).unwrap();
        assert_eq!(body["ClubType"], "PT");
        assert!(body["TS"].is_string());
    }

    #[test]
    fn set_session_info_sleep_and_club_encrypt_under_the_given_key() {
        let key = [9u8; 32];
        for (command, data) in [
            (Command::SetSessionInfo, json!({"BallType": 1})),
            (Command::ConfigureSleep, json!({"SleepSec": 5, "TurnOffSec": 9})),
            (Command::SetClub, json!({"ClubType": "DR"})),
        ] {
            assert!(encrypts_data(command));
            let value: Value =
                serde_json::from_slice(&encode_with_key(command, 1, &data, &key)).unwrap();
            assert_eq!(value["IsEncrypted"], true);
            let sealed = value["Data"].clone();
            assert!(sealed.is_string(), "{command:?}");
            let body = open_data_with(sealed, true, &key).unwrap();
            for (k, v) in data.as_object().unwrap() {
                assert_eq!(&body[k], v);
            }
            let ts = body["TS"].as_str().unwrap();
            assert!(chrono::NaiveDateTime::parse_from_str(ts, "%d-%m-%Y-%H-%M-%S").is_ok());
        }
        // Everything else stays as it was: no sealing, no change.
        assert!(!encrypts_data(Command::Arm));
        assert!(!encrypts_data(Command::ApiAuthenticate));
    }

    /// The vendor's wait for the sign-in is 15 s; the rest keep their own.
    #[test]
    fn the_auth_timeout_is_15_seconds() {
        assert_eq!(Command::ApiAuthenticate.timeout(), Duration::from_secs(15));
        assert_eq!(Command::Arm.timeout(), Duration::from_secs(10));
    }

    /// Incoming encrypted data opens under the active session key (the
    /// licence's on TCP), with the static key as the one fallback.
    #[test]
    fn incoming_data_opens_under_the_active_session_key() {
        let tcp_key = [3u8; 32];
        let sealed = seal_data(&json!({"A": 1}), &tcp_key).unwrap();
        let body = open_data_with(sealed.clone(), true, &tcp_key).unwrap();
        assert_eq!(body["A"], 1);
        // The static key alone cannot open it.
        let static_key = comm_seed().unwrap();
        assert!(open_data(sealed.clone(), true).is_err());
        // An envelope decodes under the key it is given.
        let envelope = serde_json::to_vec(&json!({
            "EventID": 2001, "EventName": "x", "EventNumber": 1, "DeviceID": 0,
            "IsEncrypted": true, "Data": sealed,
        }))
        .unwrap();
        assert_eq!(decode_with(&envelope, &tcp_key).unwrap().data["A"], 1);
        assert!(decode(&envelope).is_err());
        // Data sealed under the static key still opens when the session key
        // differs (BLE data on a LAN session key).
        let ble = seal_data(&json!({"B": 2}), &static_key).unwrap();
        assert_eq!(open_data_with(ble, true, &tcp_key).unwrap()["B"], 2);
    }

    #[test]
    fn commands_use_the_wire_ids() {
        use Command::*;
        let ids = [
            SetDeviceTime,
            SetPartnerId,
            GetDeviceInfo,
            StartSession,
            EndSession,
            Arm,
            Disarm,
            CheckBattery,
            SetSessionInfo,
            ConfigureSleep,
            SetClub,
            Pause,
            Resume,
            ApiAuthenticate,
        ]
        .map(Command::id);
        assert_eq!(
            ids,
            [
                6000, 4029, 10026, 10002, 10003, 10004, 10005, 10007, 10008, 10011, 10021, 10032,
                10033, 10001
            ]
        );
    }

    #[test]
    fn events_need_their_four_required_fields() {
        let full = r#"{"EventID":2007,"EventName":"x","EventNumber":1,"DeviceID":2,"Extra":0}"#;
        let envelope = decode(full.as_bytes()).unwrap();
        assert!(!envelope.is_scrambled && envelope.data.is_null());
        for key in ["EventID", "EventName", "EventNumber", "DeviceID"] {
            let mut value: Value = serde_json::from_str(full).unwrap();
            value.as_object_mut().unwrap().remove(key);
            assert!(decode(value.to_string().as_bytes()).is_err(), "{key}");
        }
    }

    /// The V3 auth body carries the UTC timestamp in the vendor's shape,
    /// and the encrypted form opens back under the comm key.
    #[test]
    fn the_auth_body_carries_the_utc_timestamp_and_opens_under_the_key() {
        let body = auth_body("partner-id", "api-key", "secret-key");
        assert_eq!(body["PartnerId"], "partner-id");
        assert_eq!(body["ApiKey"], "api-key");
        assert_eq!(body["SecretKey"], "secret-key");
        // The vendor's `dd-MM-yyyy-HH-mm-ss` UTC shape.
        let ts = body["TS"].as_str().expect("a timestamp string");
        let parts: Vec<&str> = ts.split('-').collect();
        assert_eq!(parts.len(), 6, "the TS has the vendor's shape: {ts}");
        assert!(parts[0].len() == 2 && parts[0].parse::<u32>().is_ok_and(|d| (1..=31).contains(&d)));
        assert!(parts[2].len() == 4 && parts[2].parse::<u32>().is_ok());

        let key = [3u8; 32];
        let data = auth_body_encrypted("partner-id", "api-key", "secret-key", &key).unwrap();
        let text = data.as_str().expect("the encrypted form is a string");
        let bytes = base64::engine::general_purpose::STANDARD.decode(text).unwrap();
        let plain = unscramble_with_offset(&bytes, &key, &COMM_OFFSET).unwrap();
        let opened: Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(opened["ApiKey"], "api-key");
        assert_eq!(opened["SecretKey"], "secret-key");
        assert!(opened["TS"].as_str().is_some_and(|ts| !ts.is_empty()));
    }

    /// The two `ApiAuthenticate` forms: the envelope's `IsEncrypted` follows
    /// the body's shape — a base64 string is the encrypted form, a JSON
    /// object the plaintext fallback.
    #[test]
    fn api_authenticate_encryption_follows_the_body_shape() {
        // The encrypted form is a base64 string; the shape is what counts.
        let encrypted = Value::String("cGxhaW4=".into());
        let json = encode(Command::ApiAuthenticate, 1, &encrypted);
        assert!(
            String::from_utf8(json).unwrap().contains(r#""IsEncrypted":true"#),
            "the encrypted form says so"
        );
        let plain = json!({"PartnerId": "p", "ApiKey": "a", "SecretKey": "s"});
        let json = encode(Command::ApiAuthenticate, 2, &plain);
        assert!(
            String::from_utf8(json).unwrap().contains(r#""IsEncrypted":false"#),
            "the plaintext fallback does not"
        );
        // Every other command keeps its fixed flag.
        let json = encode(Command::SetClub, 3, &json!({"ClubType": "PT"}));
        assert!(String::from_utf8(json).unwrap().contains(r#""IsEncrypted":true"#));
    }

    /// The `GetNetworkStatus` request exactly as the vendor library's
    /// `GetNetworkStatusHandler` sends it (libV3Lib.so @0x1b5370): id 1055,
    /// the plain handler name, `IsEncrypted: false` and the empty string as
    /// `Data` — not null, not an object. The wait is the vendor's 5 s
    /// (@0x1b53c0).
    #[test]
    fn the_network_status_request_is_the_empty_string_unencrypted() {
        let json = encode(Command::GetNetworkStatus, 7, &Value::String(String::new()));
        assert_eq!(
            String::from_utf8(json).unwrap(),
            r#"{"CommandID":1055,"CommandName":"GetNetworkStatus","CommandNumber":7,"Data":"","IsEncrypted":false}"#
        );
        assert!(!Command::GetNetworkStatus.is_scrambled());
        assert_eq!(Command::GetNetworkStatus.timeout(), Duration::from_secs(5));
    }

    /// The plaintext-retry rule: 103 and 16 mean the unit does not use the
    /// command at all; every other refusal is a verdict on the keys and
    /// earns the unencrypted form one try.
    #[test]
    fn the_plaintext_retry_rule_follows_the_unit_codes() {
        assert!(!auth_refusal_wants_plaintext(103), "unknown command");
        assert!(!auth_refusal_wants_plaintext(16), "not supported");
        assert!(auth_refusal_wants_plaintext(4), "sign-in failed");
        assert!(auth_refusal_wants_plaintext(5), "unauthorized device");
        assert!(auth_refusal_wants_plaintext(14), "invalid seed");
    }

    #[test]
    fn comm_keys_decode_to_32_bytes() {
        use base64::Engine as _;
        let engine = base64::engine::general_purpose::STANDARD;
        let key = [5u8; 32];
        let text = engine.encode(key);
        assert_eq!(decode_comm_key(&text).unwrap(), key);
        assert_eq!(decode_comm_key(&format!(" {text} ")).unwrap(), key);
        assert!(decode_comm_key(&engine.encode([1u8; 31])).is_err());
        assert!(decode_comm_key("not base64!").is_err());
    }

    #[test]
    fn scrambled_data_is_opened() {
        let scrambled =
            scramble_with_offset(br#"{"ClubType":"DR"}"#, &comm_seed().unwrap(), &COMM_OFFSET)
                .unwrap();
        let engine = base64::engine::general_purpose::STANDARD;
        for bytes in [scrambled.clone(), [&COMM_OFFSET[..], &scrambled].concat()] {
            let data = Value::String(engine.encode(bytes));
            assert_eq!(open_data(data, true).unwrap(), json!({"ClubType": "DR"}));
        }
        assert!(open_data(json!("not base64!"), true).is_err());
        assert_eq!(open_data(json!("as is"), false).unwrap(), "as is");
        assert_eq!(peer_id().unwrap().len(), 36);
    }

    #[test]
    fn shots_decode_from_both_field_sets() {
        let shot = ShotParameters::parse(&fixtures::shot());
        assert_eq!((shot.ball_speed, shot.valid_shot), (Some(60.0), Some(true)));
        assert_eq!((shot.attack_angle, shot.club_path), (None, None));
        let native = ShotParameters::parse(&json!({
            "ClubAoA": -3.0, "ClubPath": 2.0, "SideAngle": 1.0, "ClubType": "DR",
            "ValidShotParams": 1, "BallSpeed": "55.5", "Finished": true,
        }));
        assert_eq!(
            (native.attack_angle, native.club_path),
            (Some(-3.0), Some(2.0))
        );
        assert_eq!(native.valid_shot, Some(true));
        assert_eq!(native.ball_speed, Some(55.5));
        assert_eq!(
            ShotParameters::parse(&Value::Null),
            ShotParameters::default()
        );
    }

    #[test]
    fn the_hitting_area_comes_at_half_size() {
        let area = BallPosition::parse(&json!({
            "rx1": 10, "ry4": 20, "narrowrx2": 5, "gsrx1": 7, "gsNarrowry1": 3,
            "xMin": 1, "tiltAngleStatusScore": -0.31,
        }));
        let value = |key: &str| area.coords.iter().find(|(k, _)| k == key).unwrap().1;
        assert_eq!(
            (value("rx1"), value("ry4"), value("narrowrx2")),
            (20.0, 40.0, 10.0)
        );
        assert_eq!(
            (value("gsrx1"), value("gsNarrowry1"), value("xMin")),
            (7.0, 3.0, 1.0)
        );
        assert_eq!(area.tilt, Some(Tilt::TooFarForward));
        let named = BallPosition::parse(&json!({"tiltAngleStatus": "OK"}));
        assert_eq!(named.tilt, Some(Tilt::Level));
    }

    #[test]
    fn status_events_decode() {
        let params = DeviceParams::parse(&json!({
            "BatteryStatus": {"Percentage": 80, "IsCharging": 1, "Level": 2},
            "FwVersion": "3.1.0", "State": 1,
        }));
        assert_eq!((params.battery, params.charging), (Some(80), Some(true)));
        assert_eq!(params.firmware.as_deref(), Some("3.1.0"));
        let alignment = BallAlignment::parse(&json!({
            "numActiveBalls": 2, "isLockedOnBallOfInterest": true,
        }));
        assert_eq!(
            (alignment.active_balls, alignment.locked_on_ball),
            (2, true)
        );
        let info = |v: &str| DeviceInfo::parse(&json!({ "ApiVersion": v })).is_older_than_v3();
        assert!(info("2.9.1") && !info("3.0.0") && !info("v3.9") && !info(""));
    }
}
