//! GAP-05: Ordered FW 4.x session teardown (`Disarm` -> `EndSession` ->
//! `DisconnectDevice` -> `POPOPO`) and ack pumping.

use std::time::Duration;

use serde_json::{json, Value};

use crate::launch_monitor::mlm2pro::curvezmq::CurveDealer;

use super::chain::{ChainStage, RdcChain};
use super::protocol::{
    build_command_packet, build_disconnect_device_packet, cmd_disarm_device, event_id_of,
    event_name_of, CMD_END_SESSION, CMD_NAME_DISARM_DEVICE, CMD_NAME_END_SESSION,
    DISARM_TEARDOWN_WAIT, DISCONNECT_FLUSH_DELAY, END_SESSION_MAX_ATTEMPTS,
    END_SESSION_RETRY_PAUSE, END_SESSION_WAIT_PER_ATTEMPT, EVT_DEVICE_DISARMED, EVT_SESSION_ENDED,
    RDC_SENTINEL_DISCONNECT, TEARDOWN_PUMP_LOG_CAP,
};
use super::RdcZmqClient;

/// GAP-05: one step of the ordered session teardown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TeardownStep {
    /// `10005 DisarmDevice` (only when the device is armed).
    Disarm,
    /// `10003 EndSession` (only when a session was live).
    EndSession,
    /// `1003 DisconnectDevice` (always, on a normal exit).
    DisconnectDevice,
    /// The `POPOPO` sentinel — always last.
    Popopo,
}

/// GAP-05: pure ordered-teardown plan. `halt_disconnect` (`2024 PowerOff`,
/// `2001 DeviceDisconnected`) skips every session command and sends ONLY
/// `POPOPO`; a normal exit orders `Disarm` -> `EndSession` ->
/// `DisconnectDevice` -> `POPOPO`.
pub(super) fn compute_teardown_steps(
    armed: bool,
    in_session: bool,
    halt_disconnect: bool,
) -> Vec<TeardownStep> {
    if halt_disconnect {
        return vec![TeardownStep::Popopo];
    }
    let mut steps = Vec::new();
    if armed {
        steps.push(TeardownStep::Disarm);
    }
    if in_session {
        steps.push(TeardownStep::EndSession);
    }
    steps.push(TeardownStep::DisconnectDevice);
    steps.push(TeardownStep::Popopo);
    steps
}

/// What the EndSession teardown step does after its attempt budget runs out
/// without a `9042 SessionEnded` ack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndSessionFollowup {
    /// The device acked `9042 SessionEnded` — proceed straight to `DisconnectDevice`.
    Done,
    /// No `9042` ack — force `Disarm` + one last `EndSession` first.
    ForceDisarmThenEndSession,
}

/// Pure decision for `RdcZmqClient::run_graceful_teardown`.
pub(crate) fn end_session_followup(end_session_acked: bool) -> EndSessionFollowup {
    if end_session_acked {
        EndSessionFollowup::Done
    } else {
        EndSessionFollowup::ForceDisarmThenEndSession
    }
}

/// Teardown-pump predicate that never matches — used for the
/// `1003 DisconnectDevice` diagnostic settle pump.
fn never_ack(_message: &Value) -> Option<i64> {
    None
}

/// Recognize the Disarm teardown ack — `2008 DeviceDisarmed` (or
/// `9042 SessionEnded`, which also settles a disarm) — by numeric event id
/// or `EventName`.
pub(super) fn is_teardown_ack_event(message: &Value) -> Option<i64> {
    let numeric = event_id_of(message);
    if numeric == Some(EVT_SESSION_ENDED) || numeric == Some(EVT_DEVICE_DISARMED) {
        return numeric;
    }
    if let Some(name) = event_name_of(message) {
        let tail = name.rsplit("::").next().unwrap_or(name);
        match tail.to_ascii_lowercase().as_str() {
            "sessionended" => return Some(EVT_SESSION_ENDED),
            "devicedisarmed" => return Some(EVT_DEVICE_DISARMED),
            _ => {}
        }
    }
    None
}

/// Issue 1 (disconnect LED stays solid blue): the `10003 EndSession` ack is
/// **`9042 SessionEnded` ONLY** — never a bare `2008 DeviceDisarmed`.
pub(super) fn is_session_end_ack_event(message: &Value) -> Option<i64> {
    let numeric = event_id_of(message);
    if numeric == Some(EVT_SESSION_ENDED) {
        return numeric;
    }
    if let Some(name) = event_name_of(message) {
        let tail = name.rsplit("::").next().unwrap_or(name);
        if tail.eq_ignore_ascii_case("sessionended") {
            return Some(EVT_SESSION_ENDED);
        }
    }
    None
}

impl RdcZmqClient {
    /// Pump `dealer.recv()` for up to `wait`, returning the first frame `ack`
    /// accepts and logging up to [`TEARDOWN_PUMP_LOG_CAP`] non-ack frames.
    async fn pump_for_ack(
        &self,
        dealer: &mut CurveDealer,
        wait: Duration,
        phase: &str,
        ack: fn(&Value) -> Option<i64>,
    ) -> Option<i64> {
        let mut logged = 0usize;
        tokio::time::timeout(wait, async {
            loop {
                match dealer.recv().await {
                    Ok(frames) => {
                        let mut hit = None;
                        for frame in &frames {
                            let parsed = serde_json::from_slice::<Value>(frame).ok();
                            let Some(value) = parsed.as_ref() else {
                                continue;
                            };
                            if let Some(evt) = ack(value) {
                                hit = Some(evt);
                                break;
                            }
                            if logged < TEARDOWN_PUMP_LOG_CAP {
                                logged += 1;
                                let id = event_id_of(value);
                                let name = event_name_of(value).unwrap_or("<no EventName>");
                                self.ctx.logger.debug(format!(
                                    "RDC: teardown {phase} pump: evt {} {name} (not an ack)",
                                    id.map(|i| i.to_string()).unwrap_or_else(|| "?".into())
                                ));
                            }
                        }
                        if hit.is_some() {
                            return hit;
                        }
                    }
                    Err(_) => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()
    }

    /// GAP-05: ordered session teardown driven by [`compute_teardown_steps`].
    ///
    /// * Bails out early on any `dealer.send` error (never sleeps/pumps on a
    ///   dead TCP pipe).
    /// * Guards shared state mutations (`set_armed`, `pending_shot`) by `sid`
    ///   and does NOT call `mark_disconnected()` directly — the worker exit
    ///   path owns `mark_disconnected()` under the `is_current_session(sid)`
    ///   guard so a slow teardown can never nuke a newer session.
    pub(super) async fn run_graceful_teardown(
        &self,
        dealer: &mut CurveDealer,
        chain: &mut RdcChain,
        sid: u64,
    ) {
        let armed = self.is_armed();
        let in_session = chain.in_session || chain.stage == ChainStage::Ready;
        let halt_disconnect = chain.halt_disconnect;

        'teardown: for step in compute_teardown_steps(armed, in_session, halt_disconnect) {
            match step {
                TeardownStep::Disarm => {
                    let number = self.next_command_number();
                    let packet = build_command_packet(
                        cmd_disarm_device(),
                        CMD_NAME_DISARM_DEVICE,
                        number,
                        false,
                        json!({}),
                    );
                    self.ctx
                        .logger
                        .info(format!("RDC: teardown DISARM packet -> {packet}"));
                    if let Err(e) = dealer.send(&[packet.as_bytes()]).await {
                        self.ctx
                            .logger
                            .error(format!("RDC: teardown DISARM send failed: {e}"));
                        break 'teardown;
                    }
                    let acked = self
                        .pump_for_ack(
                            dealer,
                            DISARM_TEARDOWN_WAIT,
                            "DISARM",
                            is_teardown_ack_event,
                        )
                        .await;
                    match acked {
                        Some(evt) => self.ctx.logger.info(format!(
                            "RDC: teardown DISARM acked by evt {evt} within {DISARM_TEARDOWN_WAIT:?}"
                        )),
                        None => self.ctx.logger.warn(format!(
                            "RDC WARNING: teardown DISARM got no 2008/9042 ack within {DISARM_TEARDOWN_WAIT:?}"
                        )),
                    }
                    self.set_armed_if_current(sid, false);
                }
                TeardownStep::EndSession => {
                    let mut acked: Option<i64> = None;
                    for attempt in 1..=END_SESSION_MAX_ATTEMPTS {
                        let number = self.next_command_number();
                        let packet = build_command_packet(
                            CMD_END_SESSION,
                            CMD_NAME_END_SESSION,
                            number,
                            false,
                            json!({}),
                        );
                        self.ctx
                            .logger
                            .info(format!("RDC: teardown EndSession packet -> {packet}"));
                        if let Err(e) = dealer.send(&[packet.as_bytes()]).await {
                            self.ctx
                                .logger
                                .error(format!("RDC: teardown EndSession send failed: {e}"));
                            break 'teardown;
                        }
                        acked = self
                            .pump_for_ack(
                                dealer,
                                END_SESSION_WAIT_PER_ATTEMPT,
                                "EndSession",
                                is_session_end_ack_event,
                            )
                            .await;
                        if let Some(evt) = acked {
                            self.ctx.logger.info(format!(
                                "RDC: teardown EndSession acked by evt {evt} SessionEnded (attempt {attempt}/{END_SESSION_MAX_ATTEMPTS})"
                            ));
                            chain.in_session = false;
                            break;
                        }
                        self.ctx.logger.warn(format!(
                            "RDC WARNING: teardown EndSession attempt {attempt}/{END_SESSION_MAX_ATTEMPTS} got no 9042 SessionEnded ack within {END_SESSION_WAIT_PER_ATTEMPT:?}"
                        ));
                        if attempt < END_SESSION_MAX_ATTEMPTS {
                            tokio::time::sleep(END_SESSION_RETRY_PAUSE).await;
                        }
                    }

                    if let EndSessionFollowup::ForceDisarmThenEndSession =
                        end_session_followup(acked.is_some())
                    {
                        self.ctx.logger.warn(
                            "RDC: EndSession unacked - forcing teardown Disarm (10005) + final EndSession",
                        );
                        let number = self.next_command_number();
                        let packet = build_command_packet(
                            cmd_disarm_device(),
                            CMD_NAME_DISARM_DEVICE,
                            number,
                            false,
                            json!({}),
                        );
                        if let Err(e) = dealer.send(&[packet.as_bytes()]).await {
                            self.ctx
                                .logger
                                .error(format!("RDC: teardown force-DISARM send failed: {e}"));
                            break 'teardown;
                        }
                        let _ = self
                            .pump_for_ack(
                                dealer,
                                DISARM_TEARDOWN_WAIT,
                                "force-DISARM",
                                is_teardown_ack_event,
                            )
                            .await;
                        self.set_armed_if_current(sid, false);

                        let number = self.next_command_number();
                        let packet = build_command_packet(
                            CMD_END_SESSION,
                            CMD_NAME_END_SESSION,
                            number,
                            false,
                            json!({}),
                        );
                        if let Err(e) = dealer.send(&[packet.as_bytes()]).await {
                            self.ctx
                                .logger
                                .error(format!("RDC: teardown final EndSession send failed: {e}"));
                            break 'teardown;
                        }
                        acked = self
                            .pump_for_ack(
                                dealer,
                                END_SESSION_WAIT_PER_ATTEMPT,
                                "final EndSession",
                                is_session_end_ack_event,
                            )
                            .await;
                        if let Some(evt) = acked {
                            self.ctx
                                .logger
                                .info(format!("RDC: teardown final EndSession acked by evt {evt}"));
                        }
                        chain.in_session = false;
                    }
                }
                TeardownStep::DisconnectDevice => {
                    let number = self.next_command_number();
                    let packet = build_disconnect_device_packet(number);
                    self.ctx
                        .logger
                        .info(format!("RDC: teardown DisconnectDevice packet -> {packet}"));
                    if let Err(e) = dealer.send(&[packet.as_bytes()]).await {
                        self.ctx
                            .logger
                            .error(format!("RDC: teardown DisconnectDevice send failed: {e}"));
                        break 'teardown;
                    }
                    let _ = self
                        .pump_for_ack(
                            dealer,
                            DISCONNECT_FLUSH_DELAY,
                            "DisconnectDevice",
                            never_ack,
                        )
                        .await;
                }
                TeardownStep::Popopo => {
                    if let Err(e) = dealer.send(&[RDC_SENTINEL_DISCONNECT]).await {
                        self.ctx
                            .logger
                            .error(format!("RDC: POPOPO teardown failed: {e}"));
                        break 'teardown;
                    }
                    self.ctx
                        .logger
                        .info("RDC: POPOPO sent - CurveZMQ session closed by the device");
                    // Grace period so the device finishes its disconnect
                    // handler before the TCP FIN arrives.
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }

        // Reset per-session worker chain bookkeeping; guard shared shot state by sid.
        chain.in_session = false;
        chain.triggered = false;
        chain.sleeping = false;
        chain.pending_arm = false;
        chain.pending_session_info = None;
        chain.pending_club = None;
        if self.is_current_session(sid) {
            if let Ok(mut guard) = self.pending_shot.lock() {
                guard.clear_session();
            }
        }
    }
}
