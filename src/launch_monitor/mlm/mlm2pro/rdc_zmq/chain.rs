//! FW 4.x session chain state machine, ARM gating, post-shot auto re-arm,
//! event handlers, and the GAP-07/GAP-09 handshake repair ladder.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde_json::{json, Value};

use crate::launch_monitor::mlm2pro::bootstrap::LinkProfile;
use crate::launch_monitor::mlm2pro::native_format::base64_encode;
use crate::launch_monitor::mlm2pro::{Mlm2ProContext, LM_STATUS_ALIGN_UNIT};
use crate::measurement::{map_gspro_club_to_mlm, map_gspro_handed_to_mlm};

use super::camera::CameraState;
use super::envelope::{rdc_static_comm_seed, select_chain_seed};
use super::protocol::{
    build_api_authenticate_packet, build_club_info_packet, build_command_packet,
    build_session_info_packet, cmd_api_authenticate, cmd_arm_device, cmd_disarm_device,
    cmd_session_info, comm_seed_of, comm_seed_partner_body, diag_command_name, non_empty,
    rejected_command_is_arm, wire_scramble_enabled, SessionInfoParams, ARM_MAX_ATTEMPTS,
    ARM_QUEUE_GRACE, ARM_RETRY_PAUSE, CMD_GET_COMM_KEY, CMD_NAME_API_AUTHENTICATE,
    CMD_NAME_ARM_DEVICE, CMD_NAME_DISARM_DEVICE, CMD_NAME_GET_COMM_KEY, CMD_NAME_SESSION_INFO,
    CMD_NAME_START_SESSION, CMD_NAME_WAKEUP_DEVICE, CMD_SET_GOLF_CLUB_TYPE, CMD_START_SESSION,
    CMD_WAKEUP_DEVICE, DEFAULT_BAROMETER_HPA, DEFAULT_TEMPERATURE_C, HANDSHAKE_SETTLE_DELAY,
    STEP_MAX_RETRIES,
};
use super::RdcZmqClient;

/// Session chain stages; declaration order is the progression order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ChainStage {
    Idle,
    /// `GetCommunicationKey` (`4029`) in flight, awaiting event `9040`.
    CommSeed,
    /// `APIAuthenticate` (`10001`) in flight, awaiting event `9039`.
    Handshake,
    /// `StartSession` (`10002`) in flight, awaiting event `9041`.
    Start,
    /// Session established; ARM and session/club syncs are allowed.
    Ready,
}

/// GAP-06: per-stage reply windows (`01-constants-and-schemas.md` §5.3).
pub(super) fn stage_timeout(stage: ChainStage) -> Duration {
    match stage {
        ChainStage::CommSeed => Duration::from_secs(5),
        ChainStage::Handshake => Duration::from_secs(15),
        ChainStage::Idle | ChainStage::Start | ChainStage::Ready => Duration::from_secs(10),
    }
}

/// GAP-07/GAP-09: the handshake repair ladder. `APIAuthenticate` (`10001`) never
/// advances past [`ChainStage::Handshake`] on timeout or rejection; instead it
/// walks: `Cached` -> `CachedAfterCoapRepair` -> `FreshBootstrapAfterCoap` ->
/// `Exhausted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandshakePhase {
    Cached,
    CachedAfterCoapRepair,
    FreshBootstrapAfterCoap,
    Exhausted,
}

/// Result of one handshake repair rung, applied by
/// [`RdcZmqClient::finish_handshake_repair`].
pub(super) struct HandshakeRepairOutcome {
    /// Ladder phase to enter when `result` is `Ok`.
    target: HandshakePhase,
    /// Link data fetched by this rung; kept even if the CoAP upload failed.
    fresh_creds: Option<LinkProfile>,
    result: Result<(), String>,
}

pub(super) type HandshakeRepairFuture =
    Pin<Box<dyn Future<Output = HandshakeRepairOutcome> + Send>>;

/// Per-session chain state, owned exclusively by the worker task.
#[derive(Debug)]
pub(super) struct RdcChain {
    pub(super) stage: ChainStage,
    pub(super) retries: u8,
    /// Deadline for the current stage's reply; fires retry/advance.
    pub(super) step_due: Option<tokio::time::Instant>,
    /// ARM requested while the chain was mid-flight.
    pub(super) pending_arm: bool,
    /// Latest deadline for a queued ARM (grace timeout once in `Start`).
    pub(super) arm_due: Option<tokio::time::Instant>,
    /// `(CommandID, CommandName, CommandNumber)` of the last chain command
    /// sent, used to correlate replies. Never overwritten by `send_arm`.
    pub(super) last_cmd: Option<(u32, &'static str, u32)>,
    /// CommKey handed out by the device in `9040 GetCommunicationKeyResult`.
    pub(super) comm_seed: Option<String>,
    /// `Status` of the most recent correlated chain reply.
    pub(super) last_status: Option<i64>,
    /// Set when the device explicitly rejects a non-handshake chain command.
    pub(super) halted: bool,
    /// Set on fatal device shutdown (`2024 PowerOff` / `2001 DeviceDisconnected`).
    pub(super) halt_disconnect: bool,
    /// GAP-07: handshake repair ladder rung.
    pub(super) handshake_phase: HandshakePhase,
    /// GAP-07: scheduled when `Handshake` needs the repair ladder.
    pub(super) handshake_repair_needed: bool,
    /// GAP-09: device serial harvested from `2006 DeviceParams` (`Data.Serial`).
    pub(super) device_serial: Option<String>,
    /// GAP-04: a `StartSession` has been confirmed for this session.
    pub(super) in_session: bool,
    /// GAP-04: shot trigger/params/dry-swing seen since the last arm.
    pub(super) triggered: bool,
    /// GAP-04: user explicitly disarmed; suppresses post-shot auto re-arm.
    pub(super) user_disarmed: bool,
    /// GAP-04: the user or the simulator asked for an ARM during this
    /// connection. The device itself is never armed on connect (the .NET app
    /// connects DISARMED); a post-shot `2008` only re-arms when this is set.
    pub(super) arm_requested: bool,
    /// GAP-18: device announced `2025 Sleep`; next `ArmDevice` sends `10006` first.
    pub(super) sleeping: bool,
    /// `10004 ArmDevice` attempts in the current arm sequence; `0` when no ARM
    /// is in flight. Cleared only through [`cancel_arm_retry`].
    pub(super) arm_attempts: u8,
    /// Deadline for the next ARM ack-timeout / retry (armed when an ARM is
    /// sent — `ARM_ACK_WINDOW` — or rescheduled `ARM_RETRY_PAUSE` after a
    /// busy reply or a `9034` rejection).
    pub(super) arm_ack_due: Option<tokio::time::Instant>,
    /// `CommandNumber` of the in-flight `10004`, used to correlate a
    /// `Status`-bearing reply (`8 SystemBusy`) with the ARM.
    pub(super) arm_cmd_number: Option<u32>,
    /// The in-flight `10004` got any reply at all (even `8 SystemBusy`).
    /// A `2007` ack window that expires without one means the unit did
    /// not answer the ARM; a window that expires after a reply is only
    /// the retry pause.
    pub(super) arm_reply_seen: bool,
    /// GAP-11: `SetSessionInfo` params stashed before `Ready`.
    pub(super) pending_session_info: Option<SessionInfoParams>,
    /// GAP-11: `SetGolfClubType` club code stashed before `Ready`.
    pub(super) pending_club: Option<String>,
    /// Events of an earlier session the unit replayed into this connection and
    /// this chain ignored while it was not `Ready`; summarised once at `Ready`.
    pub(super) ignored_replay: u32,
}

impl RdcChain {
    pub(super) fn new() -> Self {
        Self {
            stage: ChainStage::Idle,
            retries: 0,
            step_due: None,
            pending_arm: false,
            arm_due: None,
            last_cmd: None,
            comm_seed: None,
            last_status: None,
            halted: false,
            halt_disconnect: false,
            handshake_phase: HandshakePhase::Cached,
            handshake_repair_needed: false,
            device_serial: None,
            in_session: false,
            triggered: false,
            user_disarmed: false,
            arm_requested: false,
            sleeping: false,
            arm_attempts: 0,
            arm_ack_due: None,
            arm_cmd_number: None,
            arm_reply_seen: false,
            pending_session_info: None,
            pending_club: None,
            ignored_replay: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure chain-state transitions
// ---------------------------------------------------------------------------

/// What `MLMCommandFailed` (`9034`) means for the chain state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommandFailedEffect {
    None,
    Halt,
    HandshakeRepair,
}

pub(super) fn command_failed_effect(stage: ChainStage, halted: bool) -> CommandFailedEffect {
    if halted {
        return CommandFailedEffect::None;
    }
    match stage {
        ChainStage::Handshake => CommandFailedEffect::HandshakeRepair,
        ChainStage::CommSeed | ChainStage::Start => CommandFailedEffect::Halt,
        ChainStage::Idle | ChainStage::Ready => CommandFailedEffect::None,
    }
}

pub(super) fn apply_mlm_command_failed(chain: &mut RdcChain) -> CommandFailedEffect {
    match command_failed_effect(chain.stage, chain.halted) {
        CommandFailedEffect::HandshakeRepair => {
            chain.handshake_repair_needed = true;
            chain.step_due = None;
            CommandFailedEffect::HandshakeRepair
        }
        CommandFailedEffect::Halt => {
            chain.halted = true;
            chain.step_due = None;
            CommandFailedEffect::Halt
        }
        CommandFailedEffect::None => CommandFailedEffect::None,
    }
}

/// Pure `Start -> Ready` transition; returns `true` when the chain advanced.
pub(super) fn apply_session_started(chain: &mut RdcChain) -> bool {
    if chain.halted || chain.stage != ChainStage::Start {
        return false;
    }
    chain.retries = 0;
    chain.step_due = None;
    chain.stage = ChainStage::Ready;
    true
}

/// Forget the in-flight `10004 ArmDevice` sequence (attempt budget, retry
/// timer, correlation number) so no retry can fire behind a state change that
/// supersedes it. A queued-but-unsent ARM (`pending_arm`) is left alone; see
/// [`cancel_arm_request`] for that.
pub(super) fn cancel_arm_retry(chain: &mut RdcChain) {
    chain.arm_attempts = 0;
    chain.arm_ack_due = None;
    chain.arm_cmd_number = None;
    chain.arm_reply_seen = false;
}

/// Withdraw the ARM intent entirely: the in-flight sequence *and* any ARM still
/// queued for `Ready`. Used where the device must not end up armed (user
/// disarm, GS camera start, sleep, power-off).
pub(super) fn cancel_arm_request(chain: &mut RdcChain) {
    cancel_arm_retry(chain);
    chain.pending_arm = false;
    chain.arm_due = None;
}

/// GAP-18: `2025 Sleep` marks the device asleep. Any outstanding ARM is
/// dropped: `send_arm` prepends `10006 WakeupDevice`, so a surviving retry
/// timer would wake the device the moment it went to sleep.
pub(super) fn apply_sleep_event(chain: &mut RdcChain) {
    chain.sleeping = true;
    cancel_arm_request(chain);
}

/// GAP-18: `2024 PowerOff` / `2001 DeviceDisconnected` ends the session.
pub(super) fn apply_power_off_event(chain: &mut RdcChain) {
    chain.in_session = false;
    chain.halt_disconnect = true;
    cancel_arm_request(chain);
}

/// GAP-04: reconcile `2006 DeviceParams` `Data.State` (`4`=armed, `5`=triggered,
/// `0..=3`=disarmed). `4` and `5` both prove the ARM took effect, so they end
/// the in-flight ARM sequence even if the `2007` ack was lost.
pub(super) fn apply_device_state(chain: &mut RdcChain, state: i64) -> Option<bool> {
    match state {
        4 => {
            chain.triggered = false;
            cancel_arm_retry(chain);
            Some(true)
        }
        5 => {
            chain.triggered = true;
            cancel_arm_retry(chain);
            Some(false)
        }
        0..=3 => Some(false),
        _ => None,
    }
}

/// GAP-04: pure post-shot auto re-arm decision on `2008 DeviceDisarmed`.
///
/// Only re-arms when the user or the simulator asked for the ARM during this
/// connection (`arm_requested`): like the .NET app, the device is never armed
/// on its own — a shot that was never asked for leaves it disarmed.
pub(super) fn rf1d_auto_rearm(was_triggered: bool, chain: &RdcChain) -> bool {
    was_triggered
        && chain.in_session
        && chain.arm_requested
        && !chain.user_disarmed
        && chain.stage == ChainStage::Ready
        && !chain.halted
}

/// [`RdcOutbound::CancelRearm`]: round end, simulator gone or user Disconnect
/// withdraw the ARM intent entirely — a queued ARM, a retried one and the
/// post-shot re-arm on `2008` all stop. The unit stays disarmed until the
/// next arm request sets [`RdcChain::arm_requested`] again.
pub(super) fn apply_cancel_rearm(chain: &mut RdcChain) {
    chain.arm_requested = false;
    chain.user_disarmed = true;
    cancel_arm_request(chain);
}

/// Pure ARM retry decision. Retry `10004 ArmDevice` only while the attempt
/// budget ([`ARM_MAX_ATTEMPTS`]) remains AND the user has not disarmed AND the
/// chain is not halted AND the session is `Ready` (a blind retry pre-Ready
/// would fight the session chain).
pub(super) fn arm_retry_decision(
    attempts: u8,
    user_disarmed: bool,
    halted: bool,
    stage: ChainStage,
) -> bool {
    attempts < ARM_MAX_ATTEMPTS && !user_disarmed && !halted && stage == ChainStage::Ready
}

/// GAP-11: session/club syncs send immediately only at [`ChainStage::Ready`].
pub(super) fn session_sync_ready(stage: ChainStage) -> bool {
    stage == ChainStage::Ready
}

/// GAP-18: prepend plain `10006 WakeupDevice` (`Data: {}`) when asleep.
pub(super) fn push_wakeup_if_asleep(
    chain: &mut RdcChain,
    outbox: &mut Vec<String>,
    command_number: u32,
) -> bool {
    if !chain.sleeping {
        return false;
    }
    let packet = build_command_packet(
        CMD_WAKEUP_DEVICE,
        CMD_NAME_WAKEUP_DEVICE,
        command_number,
        false,
        json!({}),
    );
    outbox.push(packet);
    chain.sleeping = false;
    true
}

/// GAP-06: ARM gating decision at a given chain stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArmDisposition {
    Send,
    Queue,
    Refuse,
}

pub(super) fn arm_disposition(stage: ChainStage, halted: bool) -> ArmDisposition {
    if halted {
        ArmDisposition::Refuse
    } else if stage == ChainStage::Ready {
        ArmDisposition::Send
    } else {
        ArmDisposition::Queue
    }
}

/// Queued ARM grace timer may only fire once `StartSession` has been sent
/// (`Start` or `Ready`), NEVER pre-handshake (`Idle`/`CommSeed`/`Handshake`).
pub(super) fn can_fire_queued_arm(stage: ChainStage, halted: bool) -> bool {
    !halted && stage >= ChainStage::Start
}

/// GAP-07/GAP-09: next rung on the handshake repair ladder.
pub(super) fn handshake_repair_target(
    phase: HandshakePhase,
    creds: Option<&LinkProfile>,
    serial_known: bool,
) -> HandshakePhase {
    match phase {
        HandshakePhase::Cached => match creds {
            Some(c)
                if non_empty(&c.comm_seed).is_some() && non_empty(&c.exchange_blob).is_some() =>
            {
                HandshakePhase::CachedAfterCoapRepair
            }
            _ => {
                if serial_known {
                    HandshakePhase::FreshBootstrapAfterCoap
                } else {
                    HandshakePhase::Exhausted
                }
            }
        },
        HandshakePhase::CachedAfterCoapRepair => HandshakePhase::FreshBootstrapAfterCoap,
        HandshakePhase::FreshBootstrapAfterCoap | HandshakePhase::Exhausted => {
            HandshakePhase::Exhausted
        }
    }
}

// ---------------------------------------------------------------------------
// `RdcZmqClient` chain & handshake repair methods
// ---------------------------------------------------------------------------

impl RdcZmqClient {
    /// Seed for scrambled chain commands; defaults to
    /// [`rdc_static_comm_seed`], overridable via `RDC_SEED_SOURCE`.
    pub(super) fn chain_comm_seed(
        &self,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        device_seed: Option<&str>,
    ) -> Option<String> {
        let mode = std::env::var("RDC_SEED_SOURCE").ok();
        let selected = select_chain_seed(
            mode.as_deref(),
            rdc_static_comm_seed(),
            || base64_encode(ble_session_seed),
            device_seed,
            creds.and_then(|c| non_empty(&c.comm_seed)),
        );
        if selected.is_none() && mode.as_deref() == Some("device") {
            self.ctx
                .logger
                .warn("RDC: RDC_SEED_SOURCE=device but no 9040 CommKey arrived - cannot scramble");
        }
        selected
    }

    /// The `4029 GetCommunicationKey` `Data` body.
    fn comm_seed_data(&self) -> Value {
        if let Ok(raw) = std::env::var("RDC_LINK_DATA") {
            return serde_json::from_str(&raw).unwrap_or(Value::String(raw));
        }
        match comm_seed_partner_body() {
            Ok(body) => body,
            Err(e) => {
                self.ctx.logger.error(format!(
                    "RDC: partner id unavailable for GetCommunicationKey: {e}"
                ));
                json!({})
            }
        }
    }

    /// GAP-11: build and queue `SetSessionInfo` (`10008`).
    pub(super) fn push_session_info_packet(
        &self,
        chain: &RdcChain,
        outbox: &mut Vec<String>,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        params: SessionInfoParams,
    ) {
        let scramble = wire_scramble_enabled();
        let key = self.chain_comm_seed(creds, ble_session_seed, chain.comm_seed.as_deref());
        if scramble && key.is_none() {
            self.ctx
                .logger
                .warn("RDC: no comm seed available for SetSessionInfo sync");
            return;
        }
        let number = self.next_command_number();
        match build_session_info_packet(key.as_deref().unwrap_or(""), number, params, scramble) {
            Ok(packet) => {
                self.ctx.logger.debug(format!(
                    "RDC TX [{}] SetSessionInfo sync #{}{}",
                    cmd_session_info(),
                    number,
                    if scramble { " (scrambled)" } else { "" }
                ));
                outbox.push(packet);
            }
            Err(e) => self
                .ctx
                .logger
                .error(format!("RDC: SetSessionInfo sync build failed: {e}")),
        }
    }

    /// GAP-11: build and queue `SetGolfClubType` (`10021`) for an already-mapped club code.
    pub(super) fn push_club_info_packet(
        &self,
        chain: &RdcChain,
        outbox: &mut Vec<String>,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        club: &str,
    ) {
        let scramble = wire_scramble_enabled();
        let key = self.chain_comm_seed(creds, ble_session_seed, chain.comm_seed.as_deref());
        if scramble && key.is_none() {
            self.ctx
                .logger
                .warn("RDC: no comm seed available for SetGolfClubType sync");
            return;
        }
        let number = self.next_command_number();
        match build_club_info_packet(key.as_deref().unwrap_or(""), number, club, scramble) {
            Ok(packet) => {
                self.ctx.logger.debug(format!(
                    "RDC TX [{}] SetGolfClubType sync #{} (club={club}){}",
                    CMD_SET_GOLF_CLUB_TYPE,
                    number,
                    if scramble { " (scrambled)" } else { "" }
                ));
                outbox.push(packet);
            }
            Err(e) => self
                .ctx
                .logger
                .error(format!("RDC: SetGolfClubType sync build failed: {e}")),
        }
    }

    /// Mark `chain.user_disarmed = true`, withdraw any outstanding ARM, and
    /// push a plain `10005 DisarmDevice`.
    pub(super) fn push_disarm_packet(&self, chain: &mut RdcChain, outbox: &mut Vec<String>) {
        chain.user_disarmed = true;
        cancel_arm_request(chain);
        let id = cmd_disarm_device();
        let number = self.next_command_number();
        let packet = build_command_packet(id, CMD_NAME_DISARM_DEVICE, number, false, json!({}));
        self.ctx
            .logger
            .debug(format!("RDC: DISARM packet -> {packet}"));
        outbox.push(packet);
    }

    /// Build the fire-and-forget `SetSessionInfo` (`10008`) packet sent right
    /// after `APIAuthenticate` succeeds and before `StartSession`.
    fn default_session_info_packet(
        &self,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        device_seed: Option<&str>,
    ) -> Option<(String, u32, &'static str, u32)> {
        let scramble = wire_scramble_enabled();
        let key = self.chain_comm_seed(creds, ble_session_seed, device_seed);
        if scramble && key.is_none() {
            return None;
        }
        let number = self.next_command_number();
        let handedness = map_gspro_handed_to_mlm(&self.ctx.current_handed());
        let params = SessionInfoParams {
            ball_type: self.ball_type(),
            session_type: 0,
            barometer: DEFAULT_BAROMETER_HPA,
            temperature: DEFAULT_TEMPERATURE_C,
            handedness,
        };
        let packet =
            build_session_info_packet(key.as_deref().unwrap_or(""), number, params, scramble)
                .map_err(|e| {
                    self.ctx
                        .logger
                        .error(format!("RDC: SetSessionInfo build failed: {e}"))
                })
                .ok()?;
        Some((packet, cmd_session_info(), CMD_NAME_SESSION_INFO, number))
    }

    /// Build the packet for one chain stage: `(packet, CommandID, CommandName, CommandNumber)`.
    fn chain_packet(
        &self,
        stage: ChainStage,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        device_seed: Option<&str>,
    ) -> Option<(String, u32, &'static str, u32)> {
        match stage {
            ChainStage::CommSeed => {
                let number = self.next_command_number();
                let packet = build_command_packet(
                    CMD_GET_COMM_KEY,
                    CMD_NAME_GET_COMM_KEY,
                    number,
                    false,
                    self.comm_seed_data(),
                );
                Some((packet, CMD_GET_COMM_KEY, CMD_NAME_GET_COMM_KEY, number))
            }
            ChainStage::Handshake => {
                let cred = creds?;
                let scramble = wire_scramble_enabled();
                let comm_seed = self.chain_comm_seed(creds, ble_session_seed, device_seed);
                if scramble && comm_seed.is_none() {
                    return None;
                }
                let peer_code = non_empty(&cred.session_seed_a)?;
                let peer_phrase = non_empty(&cred.session_seed_b)?;

                let partner = match crate::launch_monitor::mlm2pro::bootstrap::peer_id() {
                    Ok(pid) => pid,
                    Err(e) => {
                        self.ctx.logger.error(format!(
                            "RDC: partner id unavailable for APIAuthenticate: {e}"
                        ));
                        String::new()
                    }
                };

                let number = self.next_command_number();
                let packet = build_api_authenticate_packet(
                    comm_seed.as_deref().unwrap_or(""),
                    &partner,
                    peer_code,
                    peer_phrase,
                    number,
                    scramble,
                )
                .map_err(|e| {
                    self.ctx
                        .logger
                        .error(format!("RDC: APIAuthenticate build failed: {e}"))
                })
                .ok()?;
                Some((
                    packet,
                    cmd_api_authenticate(),
                    CMD_NAME_API_AUTHENTICATE,
                    number,
                ))
            }
            ChainStage::Start => {
                let number = self.next_command_number();
                let packet = build_command_packet(
                    CMD_START_SESSION,
                    CMD_NAME_START_SESSION,
                    number,
                    false,
                    json!({}),
                );
                Some((packet, CMD_START_SESSION, CMD_NAME_START_SESSION, number))
            }
            ChainStage::Idle | ChainStage::Ready => None,
        }
    }

    /// `EventID == 0` seen while idle: arm `CommSeed` after `HANDSHAKE_SETTLE_DELAY`.
    pub(super) fn start_chain(&self, chain: &mut RdcChain) {
        chain.stage = ChainStage::CommSeed;
        chain.retries = 0;
        chain.ignored_replay = 0;
        chain.step_due = Some(tokio::time::Instant::now() + HANDSHAKE_SETTLE_DELAY);
        self.ctx.logger.info(
            "RDC: device ready - session chain starting (GetCommunicationKey -> APIAuthenticate -> SetSessionInfo -> StartSession)",
        );
    }

    /// Build and queue the packet for `stage`.
    ///
    /// At [`ChainStage::Handshake`] with no cached link profile and no
    /// `device_serial` yet, arms `step_due` (`15s`) and waits for
    /// `2006 DeviceParams` to deliver the serial instead of exhausting
    /// immediately.
    pub(super) fn send_stage_packet(
        &self,
        chain: &mut RdcChain,
        stage: ChainStage,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        outbox: &mut Vec<String>,
    ) -> bool {
        match self.chain_packet(stage, creds, ble_session_seed, chain.comm_seed.as_deref()) {
            Some((packet, id, name, number)) => {
                chain.last_cmd = Some((id, name, number));
                chain.last_status = None;
                let scrambled = wire_scramble_enabled() && stage == ChainStage::Handshake;
                self.ctx.logger.info(format!(
                    "RDC TX [{id}] {name} #{number}{}",
                    if scrambled { " (scrambled)" } else { "" }
                ));
                outbox.push(packet);
                chain.step_due = Some(tokio::time::Instant::now() + stage_timeout(stage));
                true
            }
            None => {
                if stage == ChainStage::Handshake {
                    if creds.is_none() && chain.device_serial.is_none() {
                        // Deferred-profile path: wait up to the Handshake stage budget for
                        // `2006 DeviceParams` to deliver `Data.Serial`.
                        chain.step_due = Some(
                            tokio::time::Instant::now() + stage_timeout(ChainStage::Handshake),
                        );
                        self.ctx.logger.warn(format!(
                            "RDC: chain at APIAuthenticate - no cached link profile; waiting up to {}s for 2006 DeviceParams serial",
                            stage_timeout(ChainStage::Handshake).as_secs()
                        ));
                    } else {
                        chain.handshake_repair_needed = true;
                        chain.step_due = None;
                        self.ctx.logger.warn(
                            "RDC: chain at APIAuthenticate - no usable cached KMS credentials - handshake repair scheduled",
                        );
                    }
                } else {
                    self.ctx.logger.error(format!(
                        "RDC: chain halted at stage {stage:?} - packet unavailable"
                    ));
                    chain.stage = ChainStage::Idle;
                    chain.step_due = None;
                }
                false
            }
        }
    }

    /// Advance the chain to its next stage after the current one succeeded
    /// (or timed out for non-handshake stages).
    pub(super) fn advance_chain(
        &self,
        chain: &mut RdcChain,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        outbox: &mut Vec<String>,
        via: &str,
    ) {
        if chain.halted {
            return;
        }
        match chain.stage {
            ChainStage::CommSeed => {
                self.ctx.logger.debug(format!(
                    "RDC: GetCommunicationKey {via} -> APIAuthenticate [{cmd}]",
                    cmd = cmd_api_authenticate()
                ));
                chain.stage = ChainStage::Handshake;
                chain.retries = 0;
                self.send_stage_packet(
                    chain,
                    ChainStage::Handshake,
                    creds,
                    ble_session_seed,
                    outbox,
                );
            }
            ChainStage::Handshake => {
                self.ctx.logger.debug(format!(
                    "RDC: APIAuthenticate {via} -> SetSessionInfo [{cmd}] (fire-and-forget) -> StartSession [{CMD_START_SESSION}]",
                    cmd = cmd_session_info()
                ));
                if let Some((packet, id, name, number)) = self.default_session_info_packet(
                    creds,
                    ble_session_seed,
                    chain.comm_seed.as_deref(),
                ) {
                    self.ctx
                        .logger
                        .debug(format!("RDC TX [{id}] {name} #{number} (fire-and-forget)"));
                    outbox.push(packet);
                } else {
                    self.ctx.logger.warn(
                        "RDC WARNING: SetSessionInfo (10008) could not be built - sync skipped (fire-and-forget)",
                    );
                }
                chain.stage = ChainStage::Start;
                chain.retries = 0;
                if chain.pending_arm {
                    // Give `StartSession` a full grace window to settle before
                    // a queued ARM fallback can fire.
                    chain.arm_due = Some(tokio::time::Instant::now() + ARM_QUEUE_GRACE);
                }
                self.send_stage_packet(chain, ChainStage::Start, creds, ble_session_seed, outbox);
            }
            ChainStage::Start => {
                self.complete_session_ready(chain, creds, ble_session_seed, outbox, via);
            }
            ChainStage::Idle | ChainStage::Ready => {}
        }
    }

    /// Single unified completion path for `Start -> Ready`: marks the session
    /// live (`in_session = true`), flushes `pending_session_info` and
    /// `pending_club`, then arms the device or holds it for alignment.
    ///
    /// FW 4.1.19 repeats `9041` after every disarm. Those repeats return early,
    /// so the ARM / alignment decision is made once per connection.
    pub(super) fn complete_session_ready(
        &self,
        chain: &mut RdcChain,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        outbox: &mut Vec<String>,
        reason: &str,
    ) -> bool {
        if !apply_session_started(chain) {
            return false;
        }
        chain.in_session = true;
        self.ctx.set_lm_status("CONNECTED");
        if chain.ignored_replay > 0 {
            self.ctx.logger.debug(format!(
                "RDC: ignored {} events from an earlier session",
                chain.ignored_replay
            ));
        }
        self.ctx.logger.info(format!(
            "RDC: session ready ({reason}) - session chain complete"
        ));

        if let Some(params) = chain.pending_session_info.take() {
            self.push_session_info_packet(chain, outbox, creds, ble_session_seed, params);
        }
        if let Some(club) = chain.pending_club.take() {
            let mapped = map_gspro_club_to_mlm(&club);
            self.push_club_info_packet(chain, outbox, creds, ble_session_seed, &mapped);
        }
        self.arm_or_hold_for_alignment(chain, outbox);
        true
    }

    /// Decide what follows `StartSession`: an ARM the user or the simulator
    /// asked for goes out regardless; otherwise the device stays DISARMED —
    /// like the .NET app it is never armed on connect — and the alignment
    /// gate (when on) holds it and prompts for the alignment first.
    ///
    /// FW 4.1.19 repeats `9041` after every disarm. Those repeats return
    /// early, so this decision is made once per connection.
    fn arm_or_hold_for_alignment(&self, chain: &mut RdcChain, outbox: &mut Vec<String>) {
        if std::mem::take(&mut chain.pending_arm) {
            chain.arm_due = None;
            self.send_arm(chain, outbox);
            return;
        }
        if chain.arm_attempts > 0 {
            return; // the queued ARM already went out on its grace timer
        }
        if self.ctx.alignment_gate_active() {
            self.ctx.logger.info(
                "RDC: session ready - ARM held until the unit is aligned (AlignmentGateEnabled)",
            );
            self.ctx.begin_alignment_hold();
        } else {
            self.ctx.logger.info(
                "RDC: session ready - left disarmed; only the user's ARM or a simulator 201 arms it",
            );
        }
    }

    /// `step_due` fired: retry current stage or handle timeout.
    pub(super) fn fire_chain_step(
        &self,
        chain: &mut RdcChain,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        outbox: &mut Vec<String>,
    ) {
        if !matches!(
            chain.stage,
            ChainStage::CommSeed | ChainStage::Handshake | ChainStage::Start
        ) || chain.halted
        {
            return;
        }
        // Deferred-profile timeout: waited full Handshake window for `2006 DeviceParams`
        // serial and none arrived -> exhaust handshake repair now.
        if chain.stage == ChainStage::Handshake && creds.is_none() && chain.device_serial.is_none()
        {
            self.exhaust_handshake_repair(
                chain,
                "no cached link profile and no 2006 DeviceParams serial arrived before timeout",
            );
            return;
        }
        if chain.last_cmd.is_none() {
            // Initial send after `HANDSHAKE_SETTLE_DELAY`.
            self.send_stage_packet(chain, chain.stage, creds, ble_session_seed, outbox);
            return;
        }
        let name = chain.last_cmd.map_or("?", |(_, name, _)| name);
        if chain.retries < STEP_MAX_RETRIES {
            chain.retries += 1;
            self.ctx.logger.warn(format!(
                "RDC: no reply to {name} within {:?} - retry {}/{}",
                stage_timeout(chain.stage),
                chain.retries,
                STEP_MAX_RETRIES + 1
            ));
            self.send_stage_packet(chain, chain.stage, creds, ble_session_seed, outbox);
            return;
        }
        if chain.last_status == Some(8) {
            chain.halted = true;
            chain.step_due = None;
            self.ctx.logger.error(format!(
                "RDC: {name} still SystemBusy after {} attempts - chain halted",
                chain.retries + 1
            ));
            return;
        }
        if chain.stage == ChainStage::Handshake {
            chain.handshake_repair_needed = true;
            chain.step_due = None;
            self.ctx.logger.warn(format!(
                "RDC: APIAuthenticate got no reply after {} attempts - handshake repair scheduled (stage stays Handshake)",
                chain.retries + 1
            ));
            return;
        }
        self.ctx.logger.warn(format!(
            "RDC: {name} got no reply after {} attempts - advancing anyway",
            chain.retries + 1
        ));
        chain.retries = 0;
        chain.last_status = None;
        self.advance_chain(chain, creds, ble_session_seed, outbox, "timed out");
    }

    /// Gate an ARM request on the session chain.
    ///
    /// An explicit request supersedes any earlier disarm and starts a fresh
    /// attempt budget, as each new arm intent does.
    pub(super) fn request_arm(&self, chain: &mut RdcChain, outbox: &mut Vec<String>) {
        self.request_arm_inner(chain, outbox, true);
    }

    /// `session_intent`: the request came from the user or the simulator, so
    /// a post-shot `2008` may re-arm it ([`rf1d_auto_rearm`]). An alignment
    /// preview ARM does not count.
    fn request_arm_inner(
        &self,
        chain: &mut RdcChain,
        outbox: &mut Vec<String>,
        session_intent: bool,
    ) {
        if session_intent {
            chain.arm_requested = true;
        }
        chain.user_disarmed = false;
        cancel_arm_retry(chain);
        match arm_disposition(chain.stage, chain.halted) {
            ArmDisposition::Send => self.send_arm(chain, outbox),
            ArmDisposition::Refuse => self
                .ctx
                .logger
                .warn("RDC: ARM refused - session chain halted after a device rejection"),
            ArmDisposition::Queue => {
                chain.pending_arm = true;
                if chain.stage >= ChainStage::Start {
                    chain.arm_due = Some(tokio::time::Instant::now() + ARM_QUEUE_GRACE);
                    self.ctx.logger.info(format!(
                        "RDC: ARM queued until StartSession confirms (grace {:?})",
                        ARM_QUEUE_GRACE
                    ));
                } else {
                    chain.arm_due = None;
                    self.ctx.logger.info(format!(
                        "RDC: ARM queued until handshake/session start completes (stage={:?})",
                        chain.stage
                    ));
                }
            }
        }
    }

    /// ARM asked for by the simulator (OpenConnect `201`), not by the user.
    ///
    /// Dropped while the alignment hold waits for the user. While the session
    /// is still starting it is kept as a queued ARM when nothing holds it
    /// (the session-ready handler then sends it); with the alignment gate on
    /// it is dropped, so a queued ARM cannot look like an explicit one and
    /// skip the alignment.
    pub(super) fn request_auto_arm(&self, chain: &mut RdcChain, outbox: &mut Vec<String>) {
        if self.ctx.awaiting_alignment() {
            // Remembered, not lost: Start Session arms for it while the
            // simulator link is still up.
            self.ctx.remember_simulator_ready_dropped();
            self.ctx.logger.info(
                "Alignment: a simulator ready arrived while the alignment hold waits \
                 - remembered for Start Session",
            );
        } else if chain.stage == ChainStage::Ready || !self.ctx.alignment_gate_active() {
            self.ctx.clear_user_disarmed();
            self.request_arm(chain, outbox);
        } else {
            self.ctx.logger.debug(format!(
                "RDC: simulator ARM ignored - session start decides (stage={:?})",
                chain.stage
            ));
        }
    }

    /// ARM that only feeds an alignment preview (Shot Vision camera, tilt
    /// stream). Never queued as the session's ARM, so it cannot skip the
    /// gate, and it does not count as a user/simulator ARM request.
    pub(super) fn request_preview_arm(&self, chain: &mut RdcChain, outbox: &mut Vec<String>) {
        if chain.stage == ChainStage::Ready || !self.ctx.alignment_gate_active() {
            self.request_arm_inner(chain, outbox, false);
        } else {
            self.ctx
                .logger
                .debug("RDC: alignment ARM ignored - session not ready yet");
        }
    }

    /// Queued-ARM grace elapsed: only sends `10004` once the chain has reached
    /// at least [`ChainStage::Start`] (never pre-handshake).
    pub(super) fn fire_queued_arm(&self, chain: &mut RdcChain, outbox: &mut Vec<String>) {
        if !chain.pending_arm {
            return;
        }
        if chain.halted {
            chain.pending_arm = false;
            self.ctx
                .logger
                .warn("RDC: dropping queued ARM - session chain halted after a device rejection");
            return;
        }
        if !can_fire_queued_arm(chain.stage, chain.halted) {
            self.ctx.logger.debug(format!(
                "RDC: deferring queued ARM - stage {:?} is pre-StartSession",
                chain.stage
            ));
            return;
        }
        chain.pending_arm = false;
        self.ctx
            .logger
            .info("RDC: ARM grace elapsed - sending ArmDevice anyway");
        self.send_arm(chain, outbox);
    }

    /// Queue `ArmDevice` (`10004`, plain). Allocates a wakeup `CommandNumber`
    /// only when asleep and never overwrites `chain.last_cmd`.
    ///
    /// Every ARM send consumes one attempt of the [`ARM_MAX_ATTEMPTS`] budget
    /// and opens the `2007` ack window (`ARM_ACK_WINDOW`); see
    /// [`Self::handle_arm_ack_timeout`] for what happens when it expires.
    pub(super) fn send_arm(&self, chain: &mut RdcChain, outbox: &mut Vec<String>) {
        if chain.sleeping {
            let wakeup_number = self.next_command_number();
            if push_wakeup_if_asleep(chain, outbox, wakeup_number) {
                self.ctx.logger.debug(format!(
                    "RDC TX [{CMD_WAKEUP_DEVICE}] {CMD_NAME_WAKEUP_DEVICE} #{wakeup_number} (device asleep - waking first)"
                ));
            }
        }
        let id = cmd_arm_device();
        let number = self.next_command_number();
        let packet = build_command_packet(id, CMD_NAME_ARM_DEVICE, number, false, json!({}));
        self.ctx
            .logger
            .debug(format!("RDC: ARM packet -> {packet}"));
        outbox.push(packet);
        chain.arm_attempts = chain.arm_attempts.saturating_add(1);
        chain.arm_cmd_number = Some(number);
        chain.arm_reply_seen = false;
        chain.arm_ack_due = Some(tokio::time::Instant::now() + self.arm_ack_window);
    }

    /// The ARM retry timer fired: resend within the budget, or give up (the
    /// next arm sequence starts fresh).
    ///
    /// Baseline protocol behaviour repeats `ArmDevice` only while the result is
    /// busy (`Status 8`) and stops on any other failure. The `10004` command waits
    /// 10 s for `{2007}` only, so a missing ack or a `9034` is a single-shot
    /// failure in that baseline. Retrying those two cases is an app-side
    /// extension: FW 4.x never puts a busy status on the wire.
    /// [`cancel_arm_retry`] ends the sequence on every state change that
    /// supersedes it, so the extension cannot re-arm a
    /// device that is armed, processing, disarmed, asleep or streaming GS.
    pub(super) fn handle_arm_ack_timeout(&self, chain: &mut RdcChain, outbox: &mut Vec<String>) {
        if chain.arm_attempts == 0 {
            return; // no arm in flight (already acked or never sent)
        }
        if !chain.arm_reply_seen {
            // The unit did not answer the ARM at all. Message only: the
            // retry ladder below is unchanged and nothing here sends a
            // command. The warning clears on any confirmation, on disarm,
            // on disconnect or on a new session.
            self.ctx.set_arm_unconfirmed(true);
            self.ctx
                .logger
                .warn("RDC: ARM not confirmed by the unit - telling the user to restart it");
        }
        if arm_retry_decision(
            chain.arm_attempts,
            chain.user_disarmed,
            chain.halted,
            chain.stage,
        ) {
            self.ctx.logger.warn(format!(
                "RDC: ArmDevice not confirmed by 2007 (attempt {}/{}) - retrying",
                chain.arm_attempts, ARM_MAX_ATTEMPTS
            ));
            self.send_arm(chain, outbox);
        } else {
            self.ctx.logger.warn(format!(
                "RDC: ArmDevice gave up after {} attempt(s) without 2007 DeviceArmed",
                chain.arm_attempts
            ));
            cancel_arm_retry(chain);
        }
    }

    /// Reply correlated to the in-flight `10004`. `Status 8 SystemBusy` takes
    /// the 1 s busy pause; any other failure ends the sequence.
    /// `Status 0` (or none) keeps waiting for
    /// `2007`, which is what confirms the ARM.
    pub(super) fn handle_arm_reply(&self, chain: &mut RdcChain, status: Option<i64>) {
        chain.arm_reply_seen = true;
        match status {
            None | Some(0) => {}
            Some(8) => {
                chain.arm_ack_due = Some(tokio::time::Instant::now() + ARM_RETRY_PAUSE);
                self.ctx.logger.warn(format!(
                    "RDC: ArmDevice replied SystemBusy (attempt {}/{ARM_MAX_ATTEMPTS}) - retrying in {ARM_RETRY_PAUSE:?}",
                    chain.arm_attempts
                ));
            }
            Some(status) => {
                cancel_arm_retry(chain);
                self.set_armed(false);
                self.ctx.logger.error(format!(
                    "RDC: ArmDevice rejected (Status={status}) - not retrying"
                ));
            }
        }
    }

    // -- Event handlers ------------------------------------------------------

    /// `9040 GetCommunicationKeyResult`: stash CommKey (redacted log) and advance.
    pub(super) fn handle_comm_seed_result(
        &self,
        chain: &mut RdcChain,
        message: &Value,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        outbox: &mut Vec<String>,
    ) {
        match comm_seed_of(message) {
            Some(key) => {
                let verdict = match creds.and_then(|c| non_empty(&c.comm_seed)) {
                    Some(cached) if cached == key => "matches cached comm seed",
                    Some(_) => "DIFFERS from cached comm seed",
                    None => "no cached comm seed to compare",
                };
                self.ctx.logger.info(format!(
                    "RDC: GetCommunicationKeyResult - CommKey len={} [REDACTED] ({verdict})",
                    key.len()
                ));
                chain.comm_seed = Some(key);
            }
            None => self.ctx.logger.warn(
                "RDC: GetCommunicationKeyResult arrived without a CommKey - advancing anyway",
            ),
        }
        if let Ok(raw) = std::env::var("RDC_DIAG_CMDS") {
            for id in raw.split(',').filter_map(|s| s.trim().parse::<u32>().ok()) {
                let name = diag_command_name(id);
                let number = self.next_command_number();
                let packet = build_command_packet(id, name, number, false, json!({}));
                self.ctx
                    .logger
                    .debug(format!("RDC DIAG TX [{id}] {name} #{number}"));
                outbox.push(packet);
            }
        }
        chain.retries = 0;
        chain.step_due = None;
        self.advance_chain(
            chain,
            creds,
            ble_session_seed,
            outbox,
            "GetCommunicationKeyResult",
        );
    }

    /// `9041 SessionStarted`: advance `Start -> Ready` via [`Self::complete_session_ready`].
    pub(super) fn handle_session_started(
        &self,
        chain: &mut RdcChain,
        outbox: &mut Vec<String>,
        message: &Value,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
    ) {
        self.ctx.set_lm_status("CONNECTED");
        // A new session: the unit is answering again, the ARM warning is
        // over whatever happened before it.
        self.ctx.set_arm_unconfirmed(false);
        self.log_event("SessionStarted", message);
        self.complete_session_ready(
            chain,
            creds,
            ble_session_seed,
            outbox,
            "StartSession confirmed (9041)",
        );
    }

    /// `9034 MLMCommandFailed`: only clears `armed` if `ArmDevice` was rejected
    /// (trusts `2007`/`2008`/`2006.State` otherwise), attributes camera-start
    /// failures with a camera-specific hint, applies chain halt/repair, and
    /// drops a stale ARM retry budget if the rejection lands while halted.
    pub(super) fn handle_mlm_command_failed(
        &self,
        chain: &mut RdcChain,
        cameras: &mut CameraState,
        message: &Value,
    ) {
        if rejected_command_is_arm(message) {
            self.set_armed(false);
            if chain.halted {
                cancel_arm_retry(chain);
            } else if chain.arm_attempts > 0 {
                // App-side extension (see `handle_arm_ack_timeout`): shorten
                // the remaining ack window to the busy retry pause.
                chain.arm_ack_due = Some(tokio::time::Instant::now() + ARM_RETRY_PAUSE);
            }
        }
        self.log_event("MLMCommandFailed", message);

        let pending = cameras.take_start_pending();
        if let Some(camera_id) =
            crate::launch_monitor::mlm2pro::alignment::attribute_camera_start_failure(
                pending,
                std::time::Instant::now(),
            )
        {
            let (name, hint) = if camera_id == crate::launch_monitor::mlm2pro::alignment::CAMERA_GS
            {
                (
                    "GS (impact)",
                    "GS starts only while DISARMED: check the 10005 -> 2008 -> 10009 handshake ran",
                )
            } else {
                (
                    "RS (radar)",
                    "RS starts only while ARMED: check the device is armed and no other stream is active",
                )
            };
            self.ctx.set_camera_stream_error(
                camera_id,
                "The MLM2PRO could not start this camera. Try again.",
            );
            self.ctx.logger.error(format!(
                "RDC: MLMCommandFailed (9034) attributed to StartCameraStream CameraId={camera_id} ({name}) - {hint}"
            ));
        }

        match apply_mlm_command_failed(chain) {
            CommandFailedEffect::HandshakeRepair => {
                // A repair is still to come: the steady setup text stays and
                // "REQUEST FAILED, TRY AGAIN" would be a lie until the last
                // attempt has failed.
                self.ctx.logger.warn(
                    "RDC: MLMCommandFailed during APIAuthenticate - handshake repair scheduled (stage stays Handshake)",
                );
            }
            CommandFailedEffect::Halt => {
                self.ctx
                    .logger
                    .error("RDC: MLMCommandFailed during chain - halting");
                self.ctx.set_lm_status("REQUEST FAILED, TRY AGAIN");
            }
            CommandFailedEffect::None => {
                self.ctx.set_lm_status("REQUEST FAILED, TRY AGAIN");
            }
        }
    }

    /// `2008 DeviceDisarmed`: ends any in-flight ARM sequence, then fires a
    /// pending GS alignment start (suppressing
    /// post-shot auto re-arm in the same outbox or while GS is active), otherwise
    /// performs post-shot auto re-arm when appropriate.
    pub(super) fn handle_device_disarmed(
        &self,
        chain: &mut RdcChain,
        cameras: &mut CameraState,
        message: &Value,
        outbox: &mut Vec<String>,
    ) {
        self.set_armed(false);
        let was_triggered = chain.triggered;
        chain.triggered = false;
        cancel_arm_retry(chain);
        // The unit answered a disarm: any ARM-unconfirmed warning is over.
        self.ctx.set_arm_unconfirmed(false);

        let gs_started = cameras.take_gs_start_pending();
        if gs_started {
            let packet = crate::launch_monitor::mlm2pro::alignment::build_camera_stream_packet(
                true,
                crate::launch_monitor::mlm2pro::alignment::CAMERA_GS,
                self.next_command_number(),
                false,
            );
            cameras.arm_start_pending(crate::launch_monitor::mlm2pro::alignment::CAMERA_GS);
            outbox.push(packet);
            self.ctx.logger.info(
                "RDC: DeviceDisarmed - firing GS alignment StartCameraStream \
                 (10009) CameraId=1 (rtsp :1554/rapsodo/impact)",
            );
        }

        let gs_active = gs_started
            || self
                .ctx
                .has_camera_stream(crate::launch_monitor::mlm2pro::alignment::CAMERA_GS);
        if !gs_active && rf1d_auto_rearm(was_triggered, chain) {
            self.ctx
                .logger
                .info("RDC: RF1.d post-shot disarm in session - auto re-arm (10004)");
            self.send_arm(chain, outbox);
        }
        self.ctx.set_lm_status(if self.ctx.awaiting_alignment() {
            LM_STATUS_ALIGN_UNIT
        } else {
            "CONNECTED, DISARMED"
        });
        self.log_event("DeviceDisarmed", message);
    }

    // -- GAP-07/GAP-09: handshake repair ladder -----------------------------------

    /// A connection without Bluetooth (USB) starts without a link profile: the
    /// unit's serial only arrives with `2006 DeviceParams`. Once it is known,
    /// use the saved profile instead of fetching one, which needs internet.
    ///
    /// Returns `false` if there is none. The ladder stays at
    /// [`HandshakePhase::Cached`], so a rejected profile is still repaired and
    /// then replaced.
    pub(super) fn adopt_cached_profile(
        &self,
        chain: &mut RdcChain,
        creds: &mut Option<LinkProfile>,
        ble_session_seed: &[u8; 32],
        outbox: &mut Vec<String>,
    ) -> bool {
        if creds.is_some() || chain.handshake_phase != HandshakePhase::Cached {
            return false;
        }
        let Some(serial) = chain.device_serial.as_ref() else {
            return false;
        };
        let cached = self
            .ctx
            .get_settings()
            .monitors
            .mlm2pro
            .native_wifi
            .link_cache
            .get(serial)
            .filter(|c| c.is_complete())
            .cloned();
        let Some(cached) = cached else {
            return false;
        };
        self.ctx
            .logger
            .info("RDC: using the saved link profile of this unit (no internet needed)");
        *creds = Some(cached);
        self.resend_authenticate(chain, creds.as_ref(), ble_session_seed, outbox)
    }

    /// Start the next rung of the handshake repair ladder as a self-contained
    /// future, or exhaust the ladder and return `None`.
    ///
    /// The worker polls the future next to the socket, so the CoAP ladder
    /// (up to ~5 min against a silent peer) and the profile fetch never hold up
    /// heartbeats, inbound frames or `Disconnect`. The future owns all its
    /// inputs and touches no chain state; [`Self::finish_handshake_repair`] applies
    /// the outcome, and dropping the future cancels the rung.
    pub(super) fn begin_handshake_repair(
        &self,
        chain: &mut RdcChain,
        creds: Option<&LinkProfile>,
        ip: &str,
    ) -> Option<HandshakeRepairFuture> {
        let phase = chain.handshake_phase;
        let target = handshake_repair_target(phase, creds, chain.device_serial.is_some());
        self.ctx.logger.info(format!(
            "RDC: handshake repair ladder {phase:?} -> {target:?}"
        ));

        let client = self.clone();
        let ip = ip.to_string();
        let cached = creds
            .filter(|c| non_empty(&c.comm_seed).is_some() && non_empty(&c.exchange_blob).is_some())
            .cloned();

        match (phase, cached) {
            (HandshakePhase::FreshBootstrapAfterCoap | HandshakePhase::Exhausted, _) => {
                self.exhaust_handshake_repair(chain, "handshake repair ladder exhausted");
                None
            }
            (HandshakePhase::Cached, Some(cached)) => Some(Box::pin(async move {
                HandshakeRepairOutcome {
                    target,
                    fresh_creds: None,
                    result: client.upload_dh(&ip, &cached).await,
                }
            })),
            _ => {
                let serial = chain.device_serial.clone().or_else(|| {
                    creds
                        .and_then(|c| non_empty(&c.comm_seed))
                        .and_then(|comm_seed| self.serial_for_cached_comm_seed(comm_seed))
                });
                let Some(serial) = serial else {
                    self.exhaust_handshake_repair(
                        chain,
                        "no device serial known (2006 DeviceParams) for a fresh profile fetch",
                    );
                    return None;
                };
                Some(Box::pin(async move {
                    client.fresh_bootstrap_repair(serial, &ip, target).await
                }))
            }
        }
    }

    /// Apply a finished repair rung: adopt fresh link data, then resend
    /// `APIAuthenticate` or exhaust the ladder.
    pub(super) fn finish_handshake_repair(
        &self,
        chain: &mut RdcChain,
        creds: &mut Option<LinkProfile>,
        outcome: HandshakeRepairOutcome,
        ble_session_seed: &[u8; 32],
        outbox: &mut Vec<String>,
    ) {
        // Rejections that arrived while the rung ran refer to the old attempt.
        chain.handshake_repair_needed = false;
        if let Some(fresh) = outcome.fresh_creds {
            *creds = Some(fresh);
        }
        match outcome.result {
            Ok(()) => {
                chain.handshake_phase = outcome.target;
                if !self.resend_authenticate(chain, creds.as_ref(), ble_session_seed, outbox) {
                    self.exhaust_handshake_repair(
                        chain,
                        "still no usable link profile after repair",
                    );
                }
            }
            Err(e) => self.exhaust_handshake_repair(chain, &e),
        }
    }

    /// CoAP `/cert` + `/dh` upload with the full retry ladder.
    async fn upload_dh(&self, ip: &str, creds: &LinkProfile) -> Result<(), String> {
        let pid = crate::launch_monitor::mlm2pro::bootstrap::peer_id()
            .map_err(|e| format!("partner id unavailable for CoAP /dh: {e}"))?;
        match crate::launch_monitor::mlm2pro::bootstrap::upload_exchange_blob(
            ip,
            self.coap_port,
            &creds.comm_seed,
            &creds.exchange_blob,
            &pid,
        )
        .await
        {
            Ok(true) => Ok(()),
            Ok(false) => Err("CoAP /dh upload budget exhausted".to_string()),
            Err(e) => Err(format!("CoAP /dh upload failed: {e}")),
        }
    }

    async fn fresh_bootstrap_repair(
        &self,
        serial: String,
        ip: &str,
        target: HandshakePhase,
    ) -> HandshakeRepairOutcome {
        let mut fresh =
            match crate::launch_monitor::mlm2pro::bootstrap::fetch_link_profile(&serial).await {
                Ok(fresh) => fresh,
                Err(e) => {
                    return HandshakeRepairOutcome {
                        target,
                        fresh_creds: None,
                        result: Err(format!("profile fetch for the device serial failed: {e}")),
                    }
                }
            };
        if let Some(prev) = self
            .ctx
            .get_settings()
            .monitors
            .mlm2pro
            .native_wifi
            .link_cache
            .get(&serial)
        {
            fresh.last_known_ip = prev.last_known_ip.clone();
        }
        // Settings writes hit the disk; keep them off the socket-driving task.
        let ctx = self.ctx.clone();
        let entry = fresh.clone();
        let _ = tokio::task::spawn_blocking(move || {
            ctx.update_settings(|s| {
                s.monitors
                    .mlm2pro
                    .native_wifi
                    .link_cache
                    .insert(serial, entry);
            });
        })
        .await;

        let result = self.upload_dh(ip, &fresh).await;
        HandshakeRepairOutcome {
            target,
            fresh_creds: Some(fresh),
            result,
        }
    }

    fn serial_for_cached_comm_seed(&self, comm_seed: &str) -> Option<String> {
        let settings = self.ctx.get_settings();
        settings
            .monitors
            .mlm2pro
            .native_wifi
            .link_cache
            .iter()
            .find(|(_, creds)| creds.comm_seed == comm_seed)
            .map(|(serial, _)| serial.clone())
    }

    fn resend_authenticate(
        &self,
        chain: &mut RdcChain,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        outbox: &mut Vec<String>,
    ) -> bool {
        chain.stage = ChainStage::Handshake;
        chain.retries = 0;
        chain.last_status = None;
        match self.chain_packet(
            ChainStage::Handshake,
            creds,
            ble_session_seed,
            chain.comm_seed.as_deref(),
        ) {
            Some((packet, id, name, number)) => {
                chain.last_cmd = Some((id, name, number));
                chain.step_due =
                    Some(tokio::time::Instant::now() + stage_timeout(ChainStage::Handshake));
                self.ctx.logger.info(format!(
                    "RDC TX [{id}] {name} #{number} (handshake repair resend, {}s window)",
                    stage_timeout(ChainStage::Handshake).as_secs()
                ));
                outbox.push(packet);
                true
            }
            None => {
                self.ctx
                    .logger
                    .error("RDC: handshake repair resend blocked - still no usable link profile");
                false
            }
        }
    }

    pub(super) fn exhaust_handshake_repair(&self, chain: &mut RdcChain, reason: &str) {
        chain.handshake_phase = HandshakePhase::Exhausted;
        chain.halted = true;
        chain.step_due = None;
        self.ctx
            .logger
            .error(format!("RDC: HANDSHAKE FAILED - {reason}"));
        self.ctx
            .set_lm_status("CONNECTION FAILED, CHECK INTERNET AND RETRY");
    }
}
