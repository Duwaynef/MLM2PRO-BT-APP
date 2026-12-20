//! FW 4.x RDC wire protocol constants, packet builders, unified event
//! classification, and value masking.

use std::time::Duration;

use chrono::{Datelike, Timelike};
use serde_json::{json, Value};

use super::envelope::scramble_rdc_payload;

/// TCP port of the FW 4.x RDC (`ZMQDealerRouterConnection`) channel.
pub const RDC_ZMQ_PORT: u16 = 32501;

/// First application frame sent right after the CURVE handshake.
pub const RDC_SENTINEL_CONNECT: &[u8] = b"PIPIPI_DR";

/// Last frame sent before the socket goes away.
pub const RDC_SENTINEL_DISCONNECT: &[u8] = b"POPOPO";

/// Budget for one TCP connect + CURVE handshake, matching the DEALER socket's
/// `ZMQ_HANDSHAKE_IVL = 10000` (`01-constants-and-schemas.md` §7.2).
pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// ZMTP `HEARTBEAT_IVL`; keeps an idle channel from being reaped.
pub(super) const HEARTBEAT_IVL: Duration = Duration::from_secs(1);

/// Log preview limit, in characters.
pub(super) const LOG_PREVIEW: usize = 512;

/// First value handed out for `CommandNumber` per socket.
pub(super) const COMMAND_NUMBER_START: u32 = 1;

// ---------------------------------------------------------------------------
// `APICommand` wire identifiers
// ---------------------------------------------------------------------------

/// Resolve a numeric RDC `CommandID`: an env override first, then the FW 4.x
/// default. All defaults are the device's `APICommand` wire values
/// (`01-constants-and-schemas.md` §5.3); the env overrides (`RDC_CMD_HANDSHAKE`,
/// `RDC_CMD_ARM`, `RDC_CMD_DISARM`, `RDC_CMD_SESSION_INFO`) remain for live
/// A/B probing without rebuilds.
fn cmd_id(env_key: &str, default: u32) -> u32 {
    std::env::var(env_key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

/// `APICommand::APIAuthenticate` — wire ID 10001 (`0x2711`).
pub fn cmd_api_authenticate() -> u32 {
    cmd_id("RDC_CMD_HANDSHAKE", 10001)
}

/// `APICommand::StartSession` — wire ID 10002 (`0x2712`).
pub const CMD_START_SESSION: u32 = 10002;

/// `APICommand::EndSession` — wire ID 10003 (`0x2713`).
pub const CMD_END_SESSION: u32 = 10003;

/// `APICommand::ArmDevice` — wire ID 10004 (`0x2714`); env-overridable.
pub fn cmd_arm_device() -> u32 {
    cmd_id("RDC_CMD_ARM", 10004)
}

/// `APICommand::DisarmDevice` — wire ID 10005 (`0x2715`); env-overridable.
pub fn cmd_disarm_device() -> u32 {
    cmd_id("RDC_CMD_DISARM", 10005)
}

/// `APICommand::SetSessionInfo` — wire ID 10008 (`0x2718`); env-overridable.
pub const CMD_NAME_SESSION_INFO: &str = "APICommand::SetSessionInfo";

pub(super) fn cmd_session_info() -> u32 {
    cmd_id("RDC_CMD_SESSION_INFO", 10008)
}

/// `APICommand::SetGolfClubType` — wire ID 10021 (`0x2725`).
pub const CMD_SET_GOLF_CLUB_TYPE: u32 = 10021;
/// `CommandName` string carried alongside [`CMD_SET_GOLF_CLUB_TYPE`].
pub const CMD_NAME_SET_GOLF_CLUB_TYPE: &str = "APICommand::SetGolfClubType";

/// `APICommand::WakeupDevice` — wire ID 10006 (`0x2716`).
pub const CMD_WAKEUP_DEVICE: u32 = 10006;
/// `CommandName` string carried alongside [`CMD_WAKEUP_DEVICE`].
pub const CMD_NAME_WAKEUP_DEVICE: &str = "APICommand::WakeupDevice";

/// Barometric pressure (hPa) default for `SetSessionInfo` (1013.25 hPa sea level).
pub const DEFAULT_BAROMETER_HPA: f64 = 1013.25;
/// Ambient temperature (°C) default for `SetSessionInfo` (21.0 °C).
pub const DEFAULT_TEMPERATURE_C: f64 = 21.0;

/// `APICommand::GetCommunicationKey` — wire ID 4029 (`0xfbd`).
pub const CMD_GET_COMM_KEY: u32 = 4029;
/// `CommandName` string carried alongside [`CMD_GET_COMM_KEY`].
pub const CMD_NAME_GET_COMM_KEY: &str = "APICommand::GetCommunicationKey";

/// `APICommand::SyncSystemTime` — wire ID 6000 (`0x1770`).
pub const CMD_SYNC_SYSTEM_TIME: u32 = 6000;
/// `CommandName` string carried alongside [`CMD_SYNC_SYSTEM_TIME`].
pub const CMD_NAME_SYNC_SYSTEM_TIME: &str = "APICommand::SyncSystemTime";

/// `CommandName` string carried alongside [`cmd_api_authenticate`].
pub const CMD_NAME_API_AUTHENTICATE: &str = "APICommand::APIAuthenticate";
/// `CommandName` string carried alongside [`CMD_START_SESSION`].
pub const CMD_NAME_START_SESSION: &str = "APICommand::StartSession";
/// `CommandName` string carried alongside [`CMD_END_SESSION`].
pub const CMD_NAME_END_SESSION: &str = "APICommand::EndSession";
/// `CommandName` string carried alongside [`cmd_arm_device`].
pub const CMD_NAME_ARM_DEVICE: &str = "APICommand::ArmDevice";
/// `CommandName` string carried alongside [`cmd_disarm_device`].
pub const CMD_NAME_DISARM_DEVICE: &str = "APICommand::DisarmDevice";

/// `APICommand::DisconnectDevice` — wire ID 1003 (`0x3EB`).
pub const CMD_DISCONNECT_DEVICE: u32 = 1003;
/// `CommandName` string carried alongside [`CMD_DISCONNECT_DEVICE`].
pub const CMD_NAME_DISCONNECT_DEVICE: &str = "APICommand::DisconnectDevice";

/// Wire-command scramble gate for the FW 4.x RDC channel.
///
/// **Default: PLAINTEXT** — live-verified on FW 4.1.19 (2026-12-13).
/// `RDC_SCRAMBLE=1` enables the scrambled path.
pub(super) fn wire_scramble_enabled() -> bool {
    std::env::var("RDC_SCRAMBLE")
        .map(|v| v == "1")
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Timings & retry budgets
// ---------------------------------------------------------------------------

/// GAP-05: EndSession retry budget during ordered teardown — up to three
/// plain `10003` attempts, each with its own [`END_SESSION_WAIT_PER_ATTEMPT`]
/// window for the `9042 SessionEnded` ack.
pub const END_SESSION_MAX_ATTEMPTS: usize = 3;
/// GAP-05: per-attempt reply window while pumping during EndSession teardown.
pub const END_SESSION_WAIT_PER_ATTEMPT: Duration = Duration::from_secs(3);
/// Settle pause between EndSession attempts.
pub const END_SESSION_RETRY_PAUSE: Duration = Duration::from_secs(1);
/// GAP-05: max wait for the `2008 DeviceDisarmed` (or `9042 SessionEnded`)
/// ack after a teardown Disarm.
pub const DISARM_TEARDOWN_WAIT: Duration = Duration::from_secs(3);
/// GAP-05: settle pause between `1003 DisconnectDevice` and `POPOPO`.
pub const DISCONNECT_FLUSH_DELAY: Duration = Duration::from_millis(1000);
/// How many non-ack frames the teardown pump logs per phase.
pub const TEARDOWN_PUMP_LOG_CAP: usize = 6;

/// Settle pause after `EventID == 0` before firing `GetCommunicationKey`.
pub(super) const HANDSHAKE_SETTLE_DELAY: Duration = Duration::from_millis(1500);
/// Retries per chain command after the first attempt.
pub(super) const STEP_MAX_RETRIES: u8 = 2;
/// A queued ARM fires once it has waited this long in `Start` (never pre-handshake).
pub(super) const ARM_QUEUE_GRACE: Duration = Duration::from_secs(8);

/// ARM attempts per arm sequence: `ArmDevice` (`10004`) is sent at most three
/// times. The protocol's baseline rule retries only on a busy status; which
/// failures this app retries is documented at `handle_arm_ack_timeout`.
pub(super) const ARM_MAX_ATTEMPTS: u8 = 3;
/// Pause before an ARM retry (the 1 s busy back-off).
pub(super) const ARM_RETRY_PAUSE: Duration = Duration::from_secs(1);
/// Per-attempt ack window for `2007 DeviceArmed` after `10004 ArmDevice` —
/// the `10004` command's 10 s reply window
/// (`01-constants-and-schemas.md` §5.3/§8, `04` §1.3 wire timeouts).
pub(super) const ARM_ACK_WINDOW: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// `APIEvent` wire identifiers
// ---------------------------------------------------------------------------

/// Device is up and ready for commands.
pub(super) const EVT_READY: i64 = 0;
/// `APIEvent::GetCommunicationKeyResult` (9040).
pub(super) const EVT_GET_COMM_KEY_RESULT: i64 = 9040;
/// `APIEvent::DeviceParams` (2006).
pub(super) const EVT_DEVICE_PARAMS: i64 = 2006;
/// Telemetry (2020).
pub(super) const EVT_TELEMETRY: i64 = 2020;
/// `APIEvent::DeviceArmed` (2007).
pub(super) const EVT_DEVICE_ARMED: i64 = 2007;
/// `APIEvent::DeviceDisarmed` (2008).
pub(super) const EVT_DEVICE_DISARMED: i64 = 2008;
/// `APIEvent::MLMCommandFailed` (9034).
pub(super) const EVT_MLM_COMMAND_FAILED: i64 = 9034;
/// `APIEvent::APIAuthenticationResult` (9039).
pub(super) const EVT_API_AUTH_RESULT: i64 = 9039;
/// `APIEvent::SessionEnded` (9042).
pub(super) const EVT_SESSION_ENDED: i64 = 9042;
/// `APIEvent::MLMFileReady` (9012).
pub(super) const EVT_MLM_FILE_READY: i64 = 9012;
/// `APIEvent::MLMRiffReady` (9002): the Impact Vision high-speed frame zip
/// of the same shot as the `9012` swing video (shared `RIFF_<ts>` stem).
pub(super) const EVT_MLM_RIFF_READY: i64 = 9002;
/// `APIEvent::SessionStarted` (9041).
pub const EVT_SESSION_STARTED: i64 = 9041;

// GAP-01: FW 4.x shot / club / trigger / dry-swing events.
/// `APIEvent::MLMProcessAlgoBegin` (9004).
pub const EVT_MLM_PROCESS_ALGO_BEGIN: i64 = 9004;
/// `APIEvent::ShotTriggered` (9043).
pub const EVT_SHOT_TRIGGERED: i64 = 9043;
/// `APIEvent::MLMProcessAlgoEnd` (9005).
pub const EVT_MLM_PROCESS_ALGO_END: i64 = 9005;
/// `APIEvent::ShotParameters` (9044).
pub const EVT_SHOT_PARAMETERS: i64 = 9044;
/// `APIEvent::ProcessAlgoEnd` (10004).
pub const EVT_PROCESS_ALGO_END_ALT: i64 = 10004;
/// `APIEvent::MLMClubDataAlgoEnd` (9036).
pub const EVT_MLM_CLUB_DATA_ALGO_END: i64 = 9036;
/// `APIEvent::ClubDataParameters` (9046).
pub const EVT_CLUB_DATA_PARAMETERS: i64 = 9046;
/// `APIEvent::DrySwingParameters` (9047).
pub const EVT_DRY_SWING_PARAMETERS: i64 = 9047;

// GAP-18: power / alert / connection events.
/// `APIEvent::DeviceDisconnected` (2001).
pub const EVT_DEVICE_DISCONNECTED: i64 = 2001;
/// `APIEvent::LowBattery` (2021).
pub const EVT_LOW_BATTERY: i64 = 2021;
/// `APIEvent::CriticalBattery` (2022).
pub const EVT_CRITICAL_BATTERY: i64 = 2022;
/// `APIEvent::HeatWarning` (2023).
pub const EVT_HEAT_WARNING: i64 = 2023;
/// `APIEvent::PowerOff` (2024).
pub const EVT_POWER_OFF: i64 = 2024;
/// `APIEvent::Sleep` (2025).
pub const EVT_SLEEP: i64 = 2025;

// ---------------------------------------------------------------------------
// Wire data types & unified event classification
// ---------------------------------------------------------------------------

/// Parameters carried in `APICommand::SetSessionInfo` (`10008`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionInfoParams {
    pub ball_type: i32,
    pub session_type: i32,
    pub barometer: f64,
    pub temperature: f64,
    pub handedness: i32,
}

/// Which well known `APIEvent` name an inbound frame represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiEventKind {
    DeviceArmed,
    DeviceDisarmed,
    SessionStarted,
    MlmCommandFailed,
    ShotTriggered,
    ShotParameters,
    ClubDataParameters,
    DrySwingParameters,
    LowBattery,
    CriticalBattery,
    HeatWarning,
    PowerOff,
    Sleep,
    DeviceDisconnected,
    Other,
}

/// Unified single-lane event classification merging `EventName` and numeric
/// `EventID` / `evtID` / `EventNumber` spellings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RdcEvent {
    Ready,
    GetCommKeyResult,
    DeviceParams(i64),
    DeviceArmed,
    DeviceDisarmed,
    SessionStarted,
    SessionEnded,
    ApiAuthResult,
    MlmCommandFailed,
    ShotTriggered,
    ShotParameters,
    ClubDataParameters,
    DrySwingParameters,
    LowBattery,
    CriticalBattery,
    HeatWarning,
    PowerOff,
    DeviceDisconnected,
    Sleep,
    HittingArea,
    RtspStreamStarted,
    RtspStreamStopped,
    BallAlignment,
    FileReady,
    RiffReady,
    Unknown(i64),
}

/// Queue item handed to the task that owns the CurveZMQ dealer.
#[derive(Debug)]
pub enum RdcOutbound {
    /// One raw application frame.
    #[allow(dead_code)]
    Text(String),
    /// ARM request; the worker task gates the packet on the session chain.
    ArmRequest,
    /// ARM from the simulator; held back by the alignment gate.
    AutoArmRequest,
    /// ARM that restarts the tilt stream during an alignment.
    AlignmentArmRequest,
    /// `SetSessionInfo` (10008) sync with user/session values (§8.9).
    SessionInfo(SessionInfoParams),
    /// `SetGolfClubType` (10021) sync — `{"ClubType": club}` (§8.10).
    ClubInfo { club: String },
    /// GAP-04: user `DisarmDevice` (10005) — marks `chain.user_disarmed`.
    Disarm,
    /// Round end, simulator gone or user Disconnect: withdraw queued, retried
    /// and post-shot re-arm intents without sending a packet.
    CancelRearm,
    /// `StartCameraStream` (10009) — worker owns camera state + arm/disarm plan.
    StartCameraStream(u8),
    /// `StopCameraStream` (10010) for one camera id.
    StopCameraStream(u8),
    /// Stop both camera streams and clear any pending camera handshakes.
    StopAllCameraStreams,
    /// Ordered teardown + `POPOPO` and close the session.
    Disconnect(Option<tokio::sync::oneshot::Sender<()>>),
}

// ---------------------------------------------------------------------------
// Packet builders
// ---------------------------------------------------------------------------

/// GAP-17: the FW 4.x `SetSessionInfo` wire enum rejects `BallType` 6;
/// remap it to 2.
pub fn normalize_ball_type(ball_type: i32) -> i32 {
    if ball_type == 6 {
        2
    } else {
        ball_type
    }
}

/// Shared packet builder for commands that can go out either plain
/// (`Data` = JSON object) or scrambled (`Data` = Base64 string).
fn build_maybe_scrambled_packet(
    cmd_id: u32,
    cmd_name: &str,
    command_number: u32,
    inner: Value,
    comm_seed_b64: &str,
    scramble: bool,
    use_ts: bool,
) -> Result<String, String> {
    if !scramble {
        return Ok(build_command_packet(
            cmd_id,
            cmd_name,
            command_number,
            false,
            inner,
        ));
    }

    let scrambled = scramble_rdc_payload(comm_seed_b64, &inner, use_ts)?;
    Ok(build_command_packet(
        cmd_id,
        cmd_name,
        command_number,
        true,
        Value::String(scrambled),
    ))
}

/// Build the `APICommand::APIAuthenticate` (`10001`) packet.
pub fn build_api_authenticate_packet(
    comm_seed_b64: &str,
    peer_id: &str,
    session_seed_a: &str,
    session_seed_b: &str,
    command_number: u32,
    scramble: bool,
) -> Result<String, String> {
    let casing = std::env::var("RDC_HANDSHAKE_CASING").unwrap_or_default();
    let inner = if casing == "camel" {
        json!({
            "partnerId": peer_id,
            "apiKey": session_seed_a,
            "secretKey": session_seed_b,
        })
    } else {
        json!({
            "PartnerId": peer_id,
            "ApiKey": session_seed_a,
            "SecretKey": session_seed_b,
        })
    };

    let no_ts = std::env::var("RDC_HANDSHAKE_NO_TS")
        .map(|v| v == "1")
        .unwrap_or(false);
    build_maybe_scrambled_packet(
        cmd_api_authenticate(),
        CMD_NAME_API_AUTHENTICATE,
        command_number,
        inner,
        comm_seed_b64,
        scramble,
        !no_ts,
    )
}

/// Build the `APICommand::SetSessionInfo` (`10008`) packet.
pub fn build_session_info_packet(
    comm_seed_b64: &str,
    command_number: u32,
    params: SessionInfoParams,
    scramble: bool,
) -> Result<String, String> {
    let ball_type = normalize_ball_type(params.ball_type);
    let inner = json!({
        "BallType": ball_type,
        "SessionType": params.session_type,
        "Barometer": params.barometer,
        "Temperature": params.temperature,
        "Handedness": params.handedness,
    });

    build_maybe_scrambled_packet(
        cmd_session_info(),
        CMD_NAME_SESSION_INFO,
        command_number,
        inner,
        comm_seed_b64,
        scramble,
        true,
    )
}

/// Build the `APICommand::SetGolfClubType` (`10021`) packet.
pub fn build_club_info_packet(
    comm_seed_b64: &str,
    command_number: u32,
    club: &str,
    scramble: bool,
) -> Result<String, String> {
    let inner = json!({ "ClubType": club });
    build_maybe_scrambled_packet(
        CMD_SET_GOLF_CLUB_TYPE,
        CMD_NAME_SET_GOLF_CLUB_TYPE,
        command_number,
        inner,
        comm_seed_b64,
        scramble,
        true,
    )
}

/// Build the `1003 DisconnectDevice` teardown packet (`{"DeviceId": 0}`).
pub(crate) fn build_disconnect_device_packet(command_number: u32) -> String {
    build_command_packet(
        CMD_DISCONNECT_DEVICE,
        CMD_NAME_DISCONNECT_DEVICE,
        command_number,
        false,
        json!({ "DeviceId": 0 }),
    )
}

/// Build one outbound command packet JSON object.
///
/// ```json
/// {"CommandName": cmd_name, "CommandID": cmd_id, "CommandNumber": cmd_number,
///  "IsEncrypted": is_scrambled, "Data": data}
/// ```
pub fn build_command_packet(
    cmd_id: u32,
    cmd_name: &str,
    cmd_number: u32,
    is_scrambled: bool,
    data: Value,
) -> String {
    json!({
        "CommandName": cmd_name,
        "CommandID": cmd_id,
        "CommandNumber": cmd_number,
        "IsEncrypted": is_scrambled,
        "Data": data,
    })
    .to_string()
}

/// Local-time payload for `SyncSystemTime` (`6000`).
pub(super) fn build_time_payload() -> Value {
    let now = chrono::Local::now();
    json!({
        "year": now.year(),
        "month": now.month(),
        "day": now.day(),
        "hour": now.hour(),
        "minute": now.minute(),
        "second": now.second(),
    })
}

/// GAP-03: the `4029 GetCommunicationKey` `Data` body, built from the
/// *static* partner id (`crate::launch_monitor::mlm2pro::bootstrap::static_peer_id`).
pub(super) fn comm_seed_partner_body() -> Result<Value, String> {
    crate::launch_monitor::mlm2pro::bootstrap::static_peer_id()
        .map(|pid| json!({ "PartnerId": pid }))
        .map_err(|e| e.to_string())
}

/// Diagnostic command names for the `RDC_DIAG_CMDS` live-probe knob.
pub(super) fn diag_command_name(id: u32) -> &'static str {
    match id {
        10002 => "APICommand::StartSession",
        10003 => "APICommand::EndSession",
        10006 => "APICommand::WakeupDevice",
        10007 => "APICommand::CheckBattery",
        10012 => "APICommand::GetSleepConfiguration",
        10028 => "APICommand::CaptureRadarData",
        _ => "APICommand::Unknown",
    }
}

// ---------------------------------------------------------------------------
// Inbound frame field extractors & classifiers
// ---------------------------------------------------------------------------

/// Parse an integer from a JSON value, tolerating float-encoded integers.
pub(super) fn json_as_i64(value: Option<&Value>) -> Option<i64> {
    value.and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
}

/// Unified numeric event ID lookup across `EventID` / `evtID` / `eventID` /
/// `EventId` / `EventNumber` / `eventNumber`.
pub(super) fn event_id_of(value: &Value) -> Option<i64> {
    [
        "EventID",
        "evtID",
        "eventID",
        "EventId",
        "EventNumber",
        "eventNumber",
    ]
    .iter()
    .find_map(|key| json_as_i64(value.get(*key)))
}

/// `EventName` / `Event` — labels on `APIEvent` frames. `CommandName` is
/// deliberately NOT consulted so command replies never masquerade as events.
pub(super) fn event_name_of(value: &Value) -> Option<&str> {
    ["EventName", "Event"]
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// Read the PascalCase `Status` of a command reply (`ErrorCodes`).
pub(super) fn response_status_of(value: &Value) -> Option<i64> {
    json_as_i64(value.get("Status"))
}

/// Pull the CommKey out of a `GetCommunicationKeyResult` (`9040`) frame.
pub(super) fn comm_seed_of(message: &Value) -> Option<String> {
    ["CommKey", "commKey", "comm_key"]
        .iter()
        .find_map(|key| message.get(*key).and_then(Value::as_str))
        .or_else(|| {
            message
                .get("Data")
                .and_then(Value::as_object)
                .and_then(|data| data.get("CommKey"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// True when a `9034 MLMCommandFailed` frame explicitly names `ArmDevice`
/// (`CMD_ARM_DEVICE` / `"ArmDevice"`).
pub(super) fn rejected_command_is_arm(message: &Value) -> bool {
    let arm_id = i64::from(cmd_arm_device());
    let data = message.get("Data").unwrap_or(message);
    if let Some(id) =
        json_as_i64(data.get("CommandID")).or_else(|| json_as_i64(message.get("CommandID")))
    {
        return id == arm_id;
    }
    if let Some(name) = data
        .get("CommandName")
        .or_else(|| message.get("CommandName"))
        .and_then(Value::as_str)
    {
        return name
            .rsplit("::")
            .next()
            .unwrap_or(name)
            .eq_ignore_ascii_case("armdevice");
    }
    false
}

/// Map an `APIEvent` name onto the states this client tracks explicitly.
pub(super) fn classify_event_name(name: &str) -> ApiEventKind {
    let tail = name.rsplit("::").next().unwrap_or(name);
    let lowered = tail.to_ascii_lowercase();

    match lowered.as_str() {
        "devicearmed" => ApiEventKind::DeviceArmed,
        "devicedisarmed" => ApiEventKind::DeviceDisarmed,
        "sessionstarted" => ApiEventKind::SessionStarted,
        "mlmcommandfailed" => ApiEventKind::MlmCommandFailed,
        "shottriggered" | "mlmprocessalgobegin" => ApiEventKind::ShotTriggered,
        "shotparameters" | "mlmprocessalgoend" | "processalgoend" => ApiEventKind::ShotParameters,
        "clubdataparameters" | "mlmclubdataalgoend" => ApiEventKind::ClubDataParameters,
        "dryswingparameters" => ApiEventKind::DrySwingParameters,
        "lowbattery" => ApiEventKind::LowBattery,
        "criticalbattery" => ApiEventKind::CriticalBattery,
        "heatwarning" => ApiEventKind::HeatWarning,
        "poweroff" => ApiEventKind::PowerOff,
        "sleep" => ApiEventKind::Sleep,
        "devicedisconnected" => ApiEventKind::DeviceDisconnected,
        _ => {
            if lowered.contains("commandfailed") {
                ApiEventKind::MlmCommandFailed
            } else if lowered.contains("fail") || lowered.contains("error") {
                // Never match failure/error events (e.g. `SessionStartFailed`)
                // as positive transitions like `SessionStarted` or `DeviceArmed`.
                ApiEventKind::Other
            } else if lowered.contains("disarmed") {
                ApiEventKind::DeviceDisarmed
            } else if lowered.contains("armed") {
                ApiEventKind::DeviceArmed
            } else if lowered.contains("session") && lowered.contains("started") {
                ApiEventKind::SessionStarted
            } else {
                ApiEventKind::Other
            }
        }
    }
}

/// Events an earlier session leaves queued in the unit: replayed into a new
/// connection they are stale and must not touch live state before this chain
/// is `Ready`. Returns the name for the trace line. A `9041 SessionStarted`
/// only counts as stale while our `StartSession` has not gone out yet — at
/// `Start` the live one is what confirms it.
///
/// `arm_in_flight` says one of our `10004 ArmDevice` commands is out and its
/// `2007` ack window is open. A `2007 DeviceArmed` is then the ack for that
/// ARM — not a replay — so it is never stale, even before the chain is `Ready`
/// (the queued ARM behind a slow `StartSession` is exactly this case). With no
/// ARM in flight it stays a replay like the rest.
pub(super) fn replayed_event(
    message: &Value,
    stage: super::chain::ChainStage,
    arm_in_flight: bool,
) -> Option<&'static str> {
    match classify_rdc_event(message) {
        Some(RdcEvent::DeviceArmed) if !arm_in_flight => Some("2007 DeviceArmed"),
        Some(RdcEvent::DeviceDisarmed) => Some("2008 DeviceDisarmed"),
        Some(RdcEvent::SessionStarted) if stage != super::chain::ChainStage::Start => {
            Some("9041 SessionStarted")
        }
        Some(RdcEvent::SessionEnded) => Some("9042 SessionEnded"),
        Some(RdcEvent::ShotTriggered) => Some("9043 ShotTriggered"),
        Some(RdcEvent::ShotParameters) => Some("9044 shot frame"),
        Some(RdcEvent::RtspStreamStopped) => Some("9001 RTSP stop"),
        _ => None,
    }
}

/// Unified single-lane classifier merging `EventName` and numeric `EventID`
/// spellings into one [`RdcEvent`]; returns `None` for non-event frames
/// (such as correlated command replies).
pub(super) fn classify_rdc_event(message: &Value) -> Option<RdcEvent> {
    if let Some(kind) = event_name_of(message).map(classify_event_name) {
        let mapped = match kind {
            ApiEventKind::DeviceArmed => Some(RdcEvent::DeviceArmed),
            ApiEventKind::DeviceDisarmed => Some(RdcEvent::DeviceDisarmed),
            ApiEventKind::SessionStarted => Some(RdcEvent::SessionStarted),
            ApiEventKind::MlmCommandFailed => Some(RdcEvent::MlmCommandFailed),
            ApiEventKind::ShotTriggered => Some(RdcEvent::ShotTriggered),
            ApiEventKind::ShotParameters => Some(RdcEvent::ShotParameters),
            ApiEventKind::ClubDataParameters => Some(RdcEvent::ClubDataParameters),
            ApiEventKind::DrySwingParameters => Some(RdcEvent::DrySwingParameters),
            ApiEventKind::LowBattery => Some(RdcEvent::LowBattery),
            ApiEventKind::CriticalBattery => Some(RdcEvent::CriticalBattery),
            ApiEventKind::HeatWarning => Some(RdcEvent::HeatWarning),
            ApiEventKind::PowerOff => Some(RdcEvent::PowerOff),
            ApiEventKind::Sleep => Some(RdcEvent::Sleep),
            ApiEventKind::DeviceDisconnected => Some(RdcEvent::DeviceDisconnected),
            ApiEventKind::Other => None,
        };
        if let Some(evt) = mapped {
            return Some(evt);
        }
    }

    let event_id = event_id_of(message)?;
    Some(match event_id {
        EVT_READY => RdcEvent::Ready,
        EVT_GET_COMM_KEY_RESULT => RdcEvent::GetCommKeyResult,
        EVT_DEVICE_PARAMS | EVT_TELEMETRY => RdcEvent::DeviceParams(event_id),
        EVT_DEVICE_ARMED => RdcEvent::DeviceArmed,
        EVT_DEVICE_DISARMED => RdcEvent::DeviceDisarmed,
        EVT_MLM_COMMAND_FAILED => RdcEvent::MlmCommandFailed,
        EVT_SESSION_STARTED => RdcEvent::SessionStarted,
        EVT_API_AUTH_RESULT => RdcEvent::ApiAuthResult,
        EVT_SESSION_ENDED => RdcEvent::SessionEnded,
        EVT_SHOT_TRIGGERED | EVT_MLM_PROCESS_ALGO_BEGIN => RdcEvent::ShotTriggered,
        EVT_SHOT_PARAMETERS | EVT_MLM_PROCESS_ALGO_END | EVT_PROCESS_ALGO_END_ALT => {
            RdcEvent::ShotParameters
        }
        EVT_MLM_CLUB_DATA_ALGO_END | EVT_CLUB_DATA_PARAMETERS => RdcEvent::ClubDataParameters,
        EVT_DRY_SWING_PARAMETERS => RdcEvent::DrySwingParameters,
        EVT_POWER_OFF => RdcEvent::PowerOff,
        EVT_DEVICE_DISCONNECTED => RdcEvent::DeviceDisconnected,
        EVT_LOW_BATTERY => RdcEvent::LowBattery,
        EVT_CRITICAL_BATTERY => RdcEvent::CriticalBattery,
        EVT_HEAT_WARNING => RdcEvent::HeatWarning,
        EVT_SLEEP => RdcEvent::Sleep,
        crate::launch_monitor::mlm2pro::alignment::EVT_HITTING_AREA => RdcEvent::HittingArea,
        crate::launch_monitor::mlm2pro::alignment::EVT_RTSP_STREAM_STARTED => {
            RdcEvent::RtspStreamStarted
        }
        crate::launch_monitor::mlm2pro::alignment::EVT_RTSP_STREAM_STOPPED => {
            RdcEvent::RtspStreamStopped
        }
        crate::launch_monitor::mlm2pro::alignment::EVT_BALL_ALIGNMENT => RdcEvent::BallAlignment,
        EVT_MLM_FILE_READY => RdcEvent::FileReady,
        EVT_MLM_RIFF_READY => RdcEvent::RiffReady,
        other => RdcEvent::Unknown(other),
    })
}

// ---------------------------------------------------------------------------
// Value masking & string helpers
// ---------------------------------------------------------------------------

/// True when a JSON key names something sensitive that must never be logged.
fn is_sensitive_key(key: &str) -> bool {
    let lowered = key.to_ascii_lowercase();
    lowered.contains("secret")
        || lowered.contains("password")
        || lowered.contains("token")
        || lowered.contains("key")
        || lowered.contains("partner")
}

/// Deep copy of `value` with every sensitive field masked out.
pub(super) fn redact_sensitive(value: &Value) -> Value {
    fn scrub(v: &Value) -> Value {
        match v {
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, val)| {
                        if is_sensitive_key(key) {
                            (key.clone(), json!("***"))
                        } else {
                            (key.clone(), scrub(val))
                        }
                    })
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(scrub).collect()),
            other => other.clone(),
        }
    }
    scrub(value)
}

/// Redact a parsed JSON [`Value`] directly to a compact string (no
/// serialize-and-reparse round-trip).
pub(super) fn redact_value_to_string(value: &Value) -> String {
    redact_sensitive(value).to_string()
}

/// Redact a raw JSON string to a compact string; non-JSON passes through trimmed.
#[cfg(test)]
pub(super) fn redact_sensitive_str(text: &str) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(value) => redact_value_to_string(&value),
        Err(_) => text.trim().to_string(),
    }
}

pub(super) fn non_empty(value: &str) -> Option<&str> {
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// Truncate `text` to at most `max` characters for the log.
pub(super) fn preview(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}
