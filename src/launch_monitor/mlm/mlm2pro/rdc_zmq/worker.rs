//! CurveZMQ DEALER connection lifecycle, worker loop, unified single-lane
//! inbound event dispatch, power/alert handlers, and redacted logging helpers.

use crate::launch_monitor::mlm2pro::Mlm2ProContext;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;

use crate::launch_monitor::mlm2pro::bootstrap::LinkProfile;
use crate::launch_monitor::mlm2pro::curvezmq::{CurveClientPair, CurveDealer};
use crate::logger::LogLevel;
use crate::measurement::map_gspro_club_to_mlm;

use super::camera::CameraState;
use super::chain::{
    apply_cancel_rearm, apply_power_off_event, apply_sleep_event, cancel_arm_retry,
    session_sync_ready, ChainStage, HandshakeRepairFuture, RdcChain,
};
use super::envelope::open_inbound_envelope;
use super::protocol::{
    build_command_packet, build_time_payload, classify_rdc_event, preview, redact_value_to_string,
    replayed_event, response_status_of, RdcEvent, RdcOutbound, CMD_NAME_SYNC_SYSTEM_TIME,
    CMD_SYNC_SYSTEM_TIME, COMMAND_NUMBER_START, HANDSHAKE_TIMEOUT, HEARTBEAT_IVL, LOG_PREVIEW,
    RDC_SENTINEL_CONNECT,
};
use super::RdcZmqClient;

impl RdcZmqClient {
    /// Handshake on `tcp://<ip>:32501`, fire the `PIPIPI_DR` sentinel and
    /// spawn the worker task that owns the peer until disconnect.
    ///
    /// Awaits any prior session's graceful teardown (up to 5 s) before opening
    /// a new socket and resets `command_seq` to `1`.
    ///
    /// Dials `rdc_port`, which is the fixed FW 4.x `:32501` outside tests.
    pub async fn connect(
        &self,
        ip: String,
        server_seed_z85: String,
        client_keys: Option<CurveClientPair>,
        creds: Option<LinkProfile>,
        ble_session_seed: [u8; 32],
    ) -> Result<(), String> {
        let port = self.rdc_port;
        self.disconnect_and_wait(Duration::from_secs(5)).await;
        self.session_failed.store(false, Ordering::SeqCst);
        self.chain_started.store(false, Ordering::SeqCst);
        self.v3_telemetry.store(false, Ordering::SeqCst);

        let ip_addr: IpAddr = ip
            .parse()
            .map_err(|_| "RDC: invalid IP address for the 32501 channel".to_string())?;
        let addr = SocketAddr::new(ip_addr, port);
        let sid = self.session_id.fetch_add(1, Ordering::SeqCst) + 1;
        self.command_seq
            .store(COMMAND_NUMBER_START, Ordering::SeqCst);

        self.ctx
            .logger
            .info(format!("RDC: CURVE handshake on {addr} ..."));
        let mut dealer = match client_keys {
            Some(keys) => {
                // Like the other key lines: the length only, never the key.
                self.ctx.logger.debug(format!(
                    "RDC: using pre-registered CurveZMQ client identity (pub len={} [REDACTED])",
                    keys.public_z85().len()
                ));
                CurveDealer::connect_with_keys(addr, &server_seed_z85, HANDSHAKE_TIMEOUT, keys)
                    .await
            }
            None => CurveDealer::connect(addr, &server_seed_z85, HANDSHAKE_TIMEOUT).await,
        }
        .map_err(|e| format!("RDC: CURVE handshake on {addr} failed: {e}"))?;

        self.ctx.logger.info(format!(
            "RDC: handshake OK (peer Socket-Type={})",
            dealer.server_socket_type().unwrap_or("unknown")
        ));

        dealer
            .send(&[RDC_SENTINEL_CONNECT])
            .await
            .map_err(|e| format!("RDC: sending the PIPIPI_DR sentinel failed: {e}"))?;

        self.connected.store(true, Ordering::SeqCst);
        self.set_armed(false);
        if let Ok(mut guard) = self.telemetry.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.hitting_area.lock() {
            *guard = None;
        }
        self.finish_pending_shot();
        self.ctx.set_native_rhost_connected(true);
        self.ctx.set_native_wifi_ip(&ip);
        self.ctx.set_lm_status("CONNECTED");
        self.ctx
            .logger
            .info(format!("RDC: connected to {ip}:{port} (PIPIPI_DR sent)"));

        let (tx, mut cmd_rx) = mpsc::unbounded_channel::<RdcOutbound>();
        if let Ok(mut guard) = self.tx.lock() {
            *guard = Some(tx);
        }

        let client = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(HEARTBEAT_IVL);
            tick.tick().await; // fresh interval fires immediately

            let mut creds = creds;
            let mut outbox: Vec<String> = Vec::new();
            let mut chain = RdcChain::new();
            let mut cameras = CameraState::default();
            let mut heartbeat_due = false;
            let mut requested_stop = false;
            let mut closed = false;
            let mut handshake_repair: Option<HandshakeRepairFuture> = None;
            let mut teardown_done: Option<tokio::sync::oneshot::Sender<()>> = None;
            let mut halted_at: Option<tokio::time::Instant> = None;
            let mut closed_after_failure = false;

            while !closed {
                let repairing = handshake_repair.is_some();
                let step_deadline = chain.step_due;
                let step_timer = async {
                    match step_deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending::<()>().await,
                    }
                };
                let arm_deadline = chain.arm_due;
                let arm_timer = async {
                    match arm_deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending::<()>().await,
                    }
                };
                // ARM ack-window / retry-pause timer (`2007` for `10004`).
                let arm_ack_deadline = chain.arm_ack_due;
                let arm_ack_timer = async {
                    match arm_ack_deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending::<()>().await,
                    }
                };

                let repair_rung = async {
                    match handshake_repair.as_mut() {
                        Some(rung) => rung.await,
                        None => std::future::pending().await,
                    }
                };

                // PAR-08: `biased;` polls branches in declaration order, so an
                // already-READY inbound frame (e.g. the `2007` ARM ack) is
                // always processed before an expired `ARM_ACK_WINDOW` timer
                // can fire a spurious retry. Shutdown/command/inbound stay
                // ahead of every timer; the handshake repair rung and the heartbeat
                // tick are polled last.
                tokio::select! {
                    biased;
                    received = dealer.recv() => match received {
                        Ok(frames) => {
                            outbox.extend(client.handle_inbound(
                                &frames,
                                &ip,
                                creds.as_ref(),
                                &ble_session_seed,
                                &mut chain,
                                &mut cameras,
                            ));
                            if chain.halt_disconnect {
                                requested_stop = true;
                                closed = true;
                            }
                        }
                        Err(e) => {
                            client.ctx.logger.error(format!("RDC: receive failed: {e}"));
                            closed = true;
                        }
                    },
                    command = cmd_rx.recv() => match command {
                        Some(RdcOutbound::Text(payload)) => outbox.push(payload),
                        Some(RdcOutbound::ArmRequest) => {
                            client.request_arm(&mut chain, &mut outbox);
                        }
                        Some(RdcOutbound::AutoArmRequest) => {
                            client.request_auto_arm(&mut chain, &mut outbox);
                        }
                        Some(RdcOutbound::AlignmentArmRequest) => {
                            client.request_preview_arm(&mut chain, &mut outbox);
                        }
                        Some(RdcOutbound::SessionInfo(params)) => {
                            if !session_sync_ready(chain.stage) {
                                chain.pending_session_info = Some(params);
                                client.ctx.logger.debug(
                                    "RDC: SetSessionInfo sync stashed - session not READY yet (GAP-11)",
                                );
                            } else {
                                client.push_session_info_packet(
                                    &chain,
                                    &mut outbox,
                                    creds.as_ref(),
                                    &ble_session_seed,
                                    params,
                                );
                            }
                        }
                        Some(RdcOutbound::ClubInfo { club }) => {
                            if !session_sync_ready(chain.stage) {
                                chain.pending_club = Some(club);
                                client.ctx.logger.debug(
                                    "RDC: SetGolfClubType sync stashed - session not READY yet (GAP-11)",
                                );
                            } else {
                                client.push_club_info_packet(
                                    &chain,
                                    &mut outbox,
                                    creds.as_ref(),
                                    &ble_session_seed,
                                    &map_gspro_club_to_mlm(&club),
                                );
                            }
                        }
                        Some(RdcOutbound::Disarm) => {
                            // An alignment preview arms the device again later;
                            // that must not bring the re-arm after shots back.
                            chain.arm_requested = false;
                            client.push_disarm_packet(&mut chain, &mut outbox);
                        }
                        Some(RdcOutbound::CancelRearm) => {
                            // Round end and the like: the unit stays disarmed
                            // until the next arm request — a post-shot `2008`
                            // must not bring it back, and no ARM is left queued
                            // or retried.
                            apply_cancel_rearm(&mut chain);
                        }
                        Some(RdcOutbound::StartCameraStream(camera_id)) => {
                            client.handle_start_camera_stream(
                                camera_id,
                                &mut chain,
                                &mut cameras,
                                &mut outbox,
                            );
                        }
                        Some(RdcOutbound::StopCameraStream(camera_id)) => {
                            client.handle_stop_camera_stream(
                                camera_id,
                                &mut cameras,
                                &mut outbox,
                            );
                        }
                        Some(RdcOutbound::StopAllCameraStreams) => {
                            client.handle_stop_all_camera_streams(&mut cameras, &mut outbox);
                        }
                        Some(RdcOutbound::Disconnect(done_tx)) => {
                            requested_stop = true;
                            closed = true;
                            teardown_done = done_tx;
                        }
                        None => closed = true,
                    },
                    // A running repair rung resends `10001` itself.
                    _ = step_timer, if !repairing => {
                        chain.step_due = None;
                        client.fire_chain_step(
                            &mut chain,
                            creds.as_ref(),
                            &ble_session_seed,
                            &mut outbox,
                        );
                    }
                    _ = arm_timer => {
                        chain.arm_due = None;
                        client.fire_queued_arm(&mut chain, &mut outbox);
                    }
                    _ = arm_ack_timer => {
                        chain.arm_ack_due = None;
                        client.handle_arm_ack_timeout(&mut chain, &mut outbox);
                    }
                    outcome = repair_rung => {
                        handshake_repair = None;
                        client.finish_handshake_repair(
                            &mut chain,
                            &mut creds,
                            outcome,
                            &ble_session_seed,
                            &mut outbox,
                        );
                    }
                    _ = tick.tick() => heartbeat_due = true,
                }

                if handshake_repair.is_some()
                    && (chain.halted || chain.stage != ChainStage::Handshake)
                {
                    // A late `9039` advanced the chain, or the device went away.
                    handshake_repair = None;
                    chain.handshake_repair_needed = false;
                    client
                        .ctx
                        .logger
                        .debug("RDC: handshake repair no longer needed - cancelled");
                }
                if chain.handshake_repair_needed && !chain.halted && handshake_repair.is_none() {
                    chain.handshake_repair_needed = false;
                    if !client.adopt_cached_profile(
                        &mut chain,
                        &mut creds,
                        &ble_session_seed,
                        &mut outbox,
                    ) {
                        handshake_repair =
                            client.begin_handshake_repair(&mut chain, creds.as_ref(), &ip);
                    }
                }

                for payload in outbox.drain(..) {
                    if let Err(e) = dealer.send(&[payload.as_bytes()]).await {
                        client.ctx.logger.error(format!("RDC: send failed: {e}"));
                        closed = true;
                        break;
                    }
                }

                if heartbeat_due && !closed {
                    heartbeat_due = false;
                    if let Err(e) = dealer.ping().await {
                        client
                            .ctx
                            .logger
                            .error(format!("RDC: heartbeat failed: {e}"));
                        closed = true;
                    }
                }

                // Both checked at least once per heartbeat.
                let silent = dealer.silent_for();
                if !closed && client.silence_limit.is_some_and(|limit| silent >= limit) {
                    // No teardown: nobody is there to answer it.
                    client.ctx.logger.error(format!(
                        "RDC: nothing received for {}s - connection lost",
                        silent.as_secs()
                    ));
                    closed = true;
                }
                if chain.halted && !closed {
                    client.session_failed.store(true, Ordering::SeqCst);
                    let since = *halted_at.get_or_insert_with(tokio::time::Instant::now);
                    if client
                        .failed_session_linger
                        .is_some_and(|linger| since.elapsed() >= linger)
                    {
                        client
                            .ctx
                            .logger
                            .info("RDC: closing the failed session so it can be retried");
                        closed_after_failure = true;
                        requested_stop = true;
                        closed = true;
                    }
                }
            }

            // Stop any bootstrap traffic before the device is told to end the session.
            drop(handshake_repair);

            if requested_stop {
                client
                    .run_graceful_teardown(&mut dealer, &mut chain, sid)
                    .await;
            }

            if let Some(done_tx) = teardown_done {
                let _ = done_tx.send(());
            }

            if client.is_current_session(sid) {
                client.mark_disconnected();
                if closed_after_failure {
                    // Says more than the "DISCONNECTED" just set.
                    client
                        .ctx
                        .set_lm_status("CONNECTION FAILED, CHECK INTERNET AND RETRY");
                }
            }
        });

        Ok(())
    }

    /// Loopback test seam: [`Self::connect`] against an ephemeral port.
    #[cfg(test)]
    pub(crate) async fn connect_on_port(
        &self,
        ip: String,
        port: u16,
        server_seed_z85: String,
        client_keys: Option<CurveClientPair>,
        creds: Option<LinkProfile>,
        ble_session_seed: [u8; 32],
    ) -> Result<(), String> {
        self.clone()
            .with_ports(port, self.coap_port)
            .connect(ip, server_seed_z85, client_keys, creds, ble_session_seed)
            .await
    }

    // -- Unified single-lane inbound dispatch --------------------------------

    pub(super) fn handle_inbound(
        &self,
        frames: &[Vec<u8>],
        ip: &str,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        chain: &mut RdcChain,
        cameras: &mut CameraState,
    ) -> Vec<String> {
        let mut outbox = Vec::new();
        let raw_dump = self.ctx.verbose_diagnostics();

        for frame in frames {
            let Ok(text) = std::str::from_utf8(frame) else {
                self.ctx
                    .logger
                    .warn(format!("RDC RX [binary] {} bytes", frame.len()));
                continue;
            };

            let Ok(envelope) = serde_json::from_str::<Value>(text) else {
                self.log_full_at(LogLevel::Warning, "raw", text);
                continue;
            };

            // Redact directly on the parsed `&Value` (no double JSON parse).
            if raw_dump {
                self.log_full_at(LogLevel::Trace, "wire", &redact_value_to_string(&envelope));
            }

            let was_scrambled = envelope.get("IsEncrypted").and_then(Value::as_bool) == Some(true);
            let message = match open_inbound_envelope(
                envelope,
                chain.comm_seed.as_deref(),
                creds,
                ble_session_seed,
            ) {
                Ok(message) => message,
                Err(e) => {
                    let ctx = chain.last_cmd.map_or_else(String::new, |(id, name, num)| {
                        format!(" (reply to {id} {name} #{num})")
                    });
                    self.ctx
                        .logger
                        .error(format!("RDC RX [scrambled] {e}{ctx} - frame dropped"));
                    continue;
                }
            };
            if was_scrambled {
                if let Some(data) = message.get("Data") {
                    self.log_unscrambled(data);
                }
            }

            // Events of an earlier session the unit replays into a new
            // connection: until our own chain is Ready they must not touch
            // status, armed state, shots or anything sent to the simulator.
            // A `2007` is the exception while one of our ARMs is in flight:
            // it is that ARM's ack, not a replay (the queued ARM behind a slow
            // StartSession must not have its ack discarded as stale).
            if chain.stage != ChainStage::Ready {
                if let Some(name) = replayed_event(&message, chain.stage, chain.arm_attempts > 0) {
                    chain.ignored_replay += 1;
                    self.ctx.logger.trace(format!(
                        "RDC: ignoring {name} from an earlier session (stage {:?})",
                        chain.stage
                    ));
                    continue;
                }
            }

            match classify_rdc_event(&message) {
                Some(RdcEvent::Ready) => {
                    if chain.stage == ChainStage::Idle {
                        self.ctx.logger.info("RDC ready (EventID=0)");
                        let number = self.next_command_number();
                        let packet = build_command_packet(
                            CMD_SYNC_SYSTEM_TIME,
                            CMD_NAME_SYNC_SYSTEM_TIME,
                            number,
                            false,
                            build_time_payload(),
                        );
                        self.ctx.logger.debug(format!(
                            "RDC TX [{CMD_SYNC_SYSTEM_TIME}] APICommand::SyncSystemTime #{number}"
                        ));
                        outbox.push(packet);
                        self.start_chain(chain);
                        self.chain_started.store(true, Ordering::SeqCst);
                    } else {
                        self.ctx.logger.debug(format!(
                            "RDC ready re-announced (stage {:?}), ignoring",
                            chain.stage
                        ));
                    }
                }
                Some(RdcEvent::GetCommKeyResult) => {
                    self.handle_comm_seed_result(
                        chain,
                        &message,
                        creds,
                        ble_session_seed,
                        &mut outbox,
                    );
                }
                Some(RdcEvent::DeviceParams(event_id)) => {
                    self.ingest_device_params(&message, event_id, chain, creds);
                    self.flush_cameras_if_armed(cameras, &mut outbox);
                }
                Some(RdcEvent::DeviceArmed) => {
                    chain.triggered = false;
                    chain.user_disarmed = false;
                    cancel_arm_retry(chain);
                    self.set_armed(true);
                    // The unit confirmed the ARM: the warning is over.
                    self.ctx.set_arm_unconfirmed(false);
                    self.ctx.set_lm_status("CONNECTED, READY");
                    self.log_event("DeviceArmed", &message);
                    self.flush_pending_cameras(cameras, &mut outbox);
                }
                Some(RdcEvent::DeviceDisarmed) => {
                    self.handle_device_disarmed(chain, cameras, &message, &mut outbox);
                }
                Some(RdcEvent::SessionStarted) => {
                    self.handle_session_started(
                        chain,
                        &mut outbox,
                        &message,
                        creds,
                        ble_session_seed,
                    );
                }
                Some(RdcEvent::MlmCommandFailed) => {
                    self.handle_mlm_command_failed(chain, cameras, &message);
                }
                Some(RdcEvent::ApiAuthResult) => {
                    self.log_event("APIAuthenticationResult", &message);
                    if chain.stage == ChainStage::Handshake && !chain.halted {
                        chain.retries = 0;
                        chain.step_due = None;
                        self.advance_chain(
                            chain,
                            creds,
                            ble_session_seed,
                            &mut outbox,
                            "APIAuthenticationResult (9039)",
                        );
                    }
                }
                Some(RdcEvent::SessionEnded) => {
                    chain.in_session = false;
                    chain.triggered = false;
                    cancel_arm_retry(chain);
                    self.log_event("SessionEnded", &message);
                }
                Some(RdcEvent::ShotTriggered) => {
                    self.handle_shot_triggered(chain, &message);
                }
                Some(RdcEvent::ShotParameters) => {
                    self.handle_shot_parameters(chain, &message);
                }
                Some(RdcEvent::ClubDataParameters) => {
                    self.handle_club_data(&message);
                }
                Some(RdcEvent::DrySwingParameters) => {
                    self.handle_dry_swing(chain, &message);
                }
                Some(RdcEvent::PowerOff) => {
                    self.handle_power_off(chain, "PowerOff", &message);
                }
                Some(RdcEvent::DeviceDisconnected) => {
                    self.handle_power_off(chain, "DeviceDisconnected", &message);
                }
                Some(RdcEvent::LowBattery) => {
                    self.handle_battery_warning(
                        "LowBattery",
                        "BATTERY LOW, CHARGE THE MLM2PRO",
                        &message,
                    );
                }
                Some(RdcEvent::CriticalBattery) => {
                    self.handle_battery_warning(
                        "CriticalBattery",
                        "BATTERY ALMOST EMPTY, CHARGE THE MLM2PRO",
                        &message,
                    );
                }
                Some(RdcEvent::HeatWarning) => {
                    self.handle_heat_warning(&message);
                }
                Some(RdcEvent::Sleep) => {
                    self.handle_sleep(chain, &message);
                }
                Some(RdcEvent::HittingArea) => {
                    self.ingest_hitting_area(&message);
                }
                Some(RdcEvent::RtspStreamStarted) => {
                    self.ingest_camera_started(&message, ip, cameras);
                }
                Some(RdcEvent::RtspStreamStopped) => {
                    self.ingest_camera_stopped(&message, cameras);
                }
                Some(RdcEvent::BallAlignment) => {
                    self.ingest_ball_alignment(&message);
                }
                Some(RdcEvent::FileReady) => {
                    self.handle_file_ready(&message, ip);
                }
                Some(RdcEvent::RiffReady) => {
                    self.handle_riff_ready(&message, ip);
                }
                Some(RdcEvent::Unknown(other)) => {
                    self.log_full(&format!("evt{other}"), &redact_value_to_string(&message));
                }
                None => {
                    self.handle_command_reply(
                        &message,
                        creds,
                        ble_session_seed,
                        chain,
                        &mut outbox,
                    );
                }
            }
        }

        outbox
    }

    /// Correlated command reply handler (frames without an event id/name).
    fn handle_command_reply(
        &self,
        message: &Value,
        creds: Option<&LinkProfile>,
        ble_session_seed: &[u8; 32],
        chain: &mut RdcChain,
        outbox: &mut Vec<String>,
    ) {
        let sent = chain.last_cmd;
        let tag = match sent {
            Some((id, name, num)) => format!("response -> {id} {name} #{num}"),
            None => "response (unsolicited)".to_string(),
        };
        self.log_full(&tag, &redact_value_to_string(message));

        let reply_num = message
            .get("CommandNumber")
            .and_then(Value::as_u64)
            .map(|n| n as u32);
        if reply_num.is_some() && reply_num == chain.arm_cmd_number {
            let status = response_status_of(message)
                .or_else(|| message.get("Data").and_then(response_status_of));
            self.handle_arm_reply(chain, status);
            return;
        }
        let correlated = match (reply_num, sent.map(|(_, _, num)| num)) {
            (Some(num), Some(sent_num)) => num == sent_num,
            _ => false,
        };
        if !correlated
            || !matches!(
                chain.stage,
                ChainStage::CommSeed | ChainStage::Handshake | ChainStage::Start
            )
            || chain.halted
        {
            return;
        }

        let status = response_status_of(message)
            .or_else(|| message.get("Data").and_then(response_status_of));
        chain.last_status = status;
        let stage_name = chain.last_cmd.map_or("?", |(_, name, _)| name);
        match status {
            Some(0) => {
                chain.retries = 0;
                chain.step_due = None;
                self.advance_chain(chain, creds, ble_session_seed, outbox, "reply Status=0");
            }
            Some(8) => {
                chain.step_due = Some(tokio::time::Instant::now() + Duration::from_secs(1));
                self.ctx.logger.warn(format!(
                    "RDC: {stage_name} replied SystemBusy - retrying in 1s"
                ));
            }
            Some(status) if chain.stage == ChainStage::Handshake => {
                // Consistent with `9034 MLMCommandFailed`: route handshake rejection
                // through the GAP-07/GAP-09 handshake repair ladder instead of
                // disconnecting immediately.
                chain.handshake_repair_needed = true;
                chain.step_due = None;
                self.ctx.logger.warn(format!(
                    "RDC: APIAuthenticate rejected (Status={status}) - handshake repair scheduled (stage stays Handshake)"
                ));
            }
            Some(status) => {
                chain.halted = true;
                chain.step_due = None;
                self.ctx.logger.error(format!(
                    "RDC: {stage_name} rejected (Status={status}) - chain halted, session not started"
                ));
            }
            None if chain.stage == ChainStage::Handshake => {
                // Never advance past `Handshake` on a reply without an explicit
                // `Status: 0` — wait for `9039 APIAuthenticationResult`.
                self.ctx.logger.debug(
                    "RDC: correlated reply to APIAuthenticate had no Status - waiting for 9039",
                );
            }
            None => {
                chain.retries = 0;
                chain.step_due = None;
                self.advance_chain(chain, creds, ble_session_seed, outbox, "reply received");
            }
        }
    }

    // -- GAP-18: power / battery / heat / sleep handlers ---------------------

    fn handle_battery_warning(&self, name: &str, status: &str, message: &Value) {
        self.ctx
            .logger
            .warn(format!("RDC WARNING: {name} (evt 2021/2022)"));
        self.ctx.set_lm_status(status);
        self.log_event(name, message);
    }

    fn handle_heat_warning(&self, message: &Value) {
        self.ctx
            .logger
            .warn("RDC WARNING: device heat warning (evt 2023)");
        self.ctx.set_lm_status("MLM2PRO TOO HOT, LET IT COOL DOWN");
        self.log_event("HeatWarning", message);
    }

    fn handle_power_off(&self, chain: &mut RdcChain, name: &str, message: &Value) {
        self.ctx.logger.warn(format!(
            "RDC WARNING: {name} (evt 2024/2001) - session ending"
        ));
        apply_power_off_event(chain);
        self.ctx.set_lm_status("DEVICE POWERED OFF");
        self.log_event(name, message);
    }

    fn handle_sleep(&self, chain: &mut RdcChain, message: &Value) {
        self.ctx
            .logger
            .warn("RDC WARNING: device sleep (evt 2025) - armed state cleared");
        apply_sleep_event(chain);
        self.set_armed(false);
        self.ctx.set_lm_status("DEVICE SLEEPING");
        self.log_event("Sleep", message);
    }

    // -- Logging helpers -----------------------------------------------------

    pub(super) fn log_full(&self, tag: &str, text: &str) {
        self.log_full_at(LogLevel::Debug, tag, text);
    }

    fn log_full_at(&self, level: LogLevel, tag: &str, text: &str) {
        let text = text.trim_end();
        self.ctx.logger.log_at(
            level,
            format!("RDC RX [{tag}] len={} {text}", text.chars().count()),
        );
    }

    pub(super) fn log_unscrambled(&self, data: &Value) {
        let scrubbed = redact_value_to_string(data);
        self.ctx.logger.debug(format!(
            "RDC RX [unscrambled] len={} {scrubbed}",
            scrubbed.chars().count()
        ));
    }

    pub(super) fn log_event(&self, name: &str, value: &Value) {
        let scrubbed = redact_value_to_string(value);
        self.ctx.logger.debug(format!(
            "RDC evt {name}: {}",
            preview(&scrubbed, LOG_PREVIEW)
        ));
    }

    pub(super) fn diag_evt(&self, tag: &str, value: &Value) {
        if self.ctx.verbose_diagnostics() {
            self.ctx.logger.debug(format!(
                "RDC {tag}: {}",
                preview(&redact_value_to_string(value), LOG_PREVIEW)
            ));
        }
    }
}
