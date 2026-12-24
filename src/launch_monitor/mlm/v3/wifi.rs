//! Wi-Fi provisioning for the experimental [`super::mode::ConnectionMode::Wifi`].
//!
//! The unit joins Wi-Fi over its V3 Bluetooth link: a `ConnectNetwork` command
//! carrying `{SSID, Password, Timeout}`, where the password is encrypted with
//! the same static key the V3 commands use and four random letters are
//! appended. The unit
//! answers with the network it joined and its own IP address.
//!
//! The wire id of `ConnectNetwork` (1008) is a discovery command, and the
//! unit confirmed it on 2026-12-20: it answered
//! the join with its own result code (14, key material unusable) rather than
//! silence. The protocol runs a pre-join handshake before 1008
//! (time, partner id, device info), which [`provision`] now runs too, then
//! authenticates with the factory null licence — the encrypted V3 form
//! first, the plaintext form on a real refusal — and never retries the join
//! in clear after a refusal. An authenticated session is the standing test
//! of whether that clears the join's error 14, so neither the
//! authentication nor its failure is fatal: the join goes on either way,
//! and the log says what happened.
//!
//! Learning the unit's address, in order: the join reply; then the vendor's
//! own join verification, `GetNetworkStatus` (1055), when the reply carried
//! no address or the join went unanswered; then an mDNS service browse for
//! `_rapsodo._tcp`; then the address saved from an earlier session.

use super::link::{characteristic, subscribe_characteristic, unsubscribe_characteristics};
use super::protocol::{self, event, Command};
use super::trace::TraceLog;
use super::wifi_dns;
use crate::ble::{write_characteristic_with_fallback, WriteOutcome};
use crate::launch_monitor::mlm::ids;
use crate::logger::{AppLogger, LogLevel};
use anyhow::{anyhow, bail, Context, Result};
use btleplug::api::Peripheral as _;
use btleplug::platform::Peripheral;
use futures::StreamExt;
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::time::Duration;

/// The join request waits this long for the unit, as the vendor app does.
const JOIN_TIMEOUT_SECS: u64 = 30;
/// How long the whole provisioning may take: the join timeout plus the
/// vendor's own slack - the native wait is `Timeout*1000 + 5000` = 35 s for
/// a ConnectNetwork with Timeout 30.0.
const PROVISION_TIMEOUT: Duration = Duration::from_secs(JOIN_TIMEOUT_SECS + 5);
/// mDNS browse window per attempt, and how many attempts.
const MDNS_WINDOW: Duration = Duration::from_secs(2);
const MDNS_ATTEMPTS: u32 = 2;
/// The V3 service type (the MLM2PRO's is `_RapsodoDevice._tcp`).
pub const MDNS_SERVICE: &str = "_rapsodo._tcp.local";

/// What a join attempt ended with.
#[derive(Debug, Clone, PartialEq)]
pub enum JoinOutcome {
    /// The unit joined and told us its address.
    Joined { ip: String },
    /// The unit joined but reported no address; the caller falls back to mDNS
    /// and the saved address.
    JoinedNoIp,
    /// The unit refused, with its code.
    Refused(i32),
}

impl JoinOutcome {
    /// The advice shown for the join error codes.
    pub fn advice(code: i32) -> &'static str {
        match code {
            14 => {
                "The unit rejected the encryption key it was sent. It may have been re-keyed \
                   or may need activation by Rapsodo; power-cycle it and try again."
            }
            18 => "The Wi-Fi password is wrong.",
            19 => {
                "That Wi-Fi network name was not found. Check the spelling and that the \
                   unit is in range of the router."
            }
            20 => {
                "The unit could not associate with the network. Check the signal and the \
                   router's band (2.4 GHz only)."
            }
            _ => "The unit could not join the Wi-Fi network.",
        }
    }
}

/// The password as it goes on the wire: four random letters appended, then
/// AES-256-CBC under the static V3 key with the vendor's fixed IV, base64.
/// An empty password stays empty. `salt` is injectable for tests.
pub fn encrypt_wifi_password(phrase: &str, salt: &str) -> Result<String> {
    encrypt_wifi_password_with(phrase, salt, &static_comm_key()?)
}

/// [`encrypt_wifi_password`] under another key: the factory-null `COMM_KEY`
/// a unit that was re-keyed (the CoAP upload) answers with.
pub fn encrypt_wifi_password_with(phrase: &str, salt: &str, key: &[u8; 32]) -> Result<String> {
    if phrase.is_empty() {
        return Ok(String::new());
    }
    let plain = [phrase, salt].concat();
    let coded =
        crate::transform::scramble_with_offset(plain.as_bytes(), key, &protocol::COMM_OFFSET)
            .context("encrypting the Wi-Fi password")?;
    use base64::Engine as _;
    Ok(base64::engine::general_purpose::STANDARD.encode(coded))
}

/// The random letters the vendor app appends to the password.
pub fn random_salt() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..4)
        .map(|_| char::from(rng.gen_range(b'A'..=b'Z')))
        .collect()
}

/// The factory-null licence's `COMM_KEY` (what a re-keyed unit expects).
pub(crate) fn factory_comm_key() -> Option<[u8; 32]> {
    protocol::decode_comm_key(&ids::factory_null_licence().ok()?.comm_key).ok()
}

/// The keys a code-14 join is retried with, in order, each with its log
/// label: the cached cloud profile's comm key, then the factory-null key.
/// Duplicates of an earlier key are dropped.
pub(crate) fn retry_keys(
    profile: Option<[u8; 32]>,
    factory: Option<[u8; 32]>,
) -> Vec<(&'static str, [u8; 32])> {
    let mut keys: Vec<(&'static str, [u8; 32])> = Vec::new();
    for (label, key) in [("profile", profile), ("factory-null", factory)] {
        if let Some(key) = key {
            if !keys.iter().any(|(_, k)| *k == key) {
                keys.push((label, key));
            }
        }
    }
    keys
}

fn static_comm_key() -> Result<[u8; 32]> {
    let text = String::from_utf8(ids::unscramble_embedded(ids::STATIC_COMM_SEED_HEX)?)?;
    use base64::Engine as _;
    let key = base64::engine::general_purpose::STANDARD.decode(text)?;
    key.try_into()
        .map_err(|_| anyhow!("the static comm key has the wrong size"))
}

/// The `ConnectNetwork` request body.
pub fn connect_network_request(ssid: &str, encrypted_password: &str) -> Value {
    json!({
        "SSID": ssid,
        "Password": encrypted_password,
        "Timeout": JOIN_TIMEOUT_SECS as f64,
    })
}

/// The join reply's data (`V3ApResult`): the network joined and the unit's
/// address, if it reported one.
pub fn join_reply_ip(data: &Value) -> Option<String> {
    let ip = data.get("IpAddress")?.as_str()?.trim();
    (!ip.is_empty() && ip.parse::<Ipv4Addr>().is_ok()).then(|| ip.to_string())
}

/// The join path's command numbering. The pre-join handshake spends the
/// first numbers, then every command that goes out takes the next one —
/// each authentication attempt, the join itself, the `GetNetworkStatus`
/// verification — monotonic and never reused, so no answer can ever be
/// mistaken for another command's.
pub(crate) struct JoinNumbering {
    next: u32,
}

impl JoinNumbering {
    /// Start after the pre-join handshake's steps: they hold 1..=steps.
    pub fn after_prejoin(steps: usize) -> Self {
        Self {
            next: steps as u32 + 1,
        }
    }

    /// The number the next command takes.
    pub fn take(&mut self) -> u32 {
        let number = self.next;
        self.next += 1;
        number
    }
}

/// The `GetNetworkStatus` request body: the empty string, exactly as the
/// protocol defines it (`CommandID: 1055`, `CommandName: "GetNetworkStatus"`,
/// `IsEncrypted: false`, `Data: ""`). The envelope's flag and name come
/// from [`Command`]; the empty string is all the request carries.
pub fn network_status_request() -> Value {
    Value::String(String::new())
}

/// The verification reply as it may be logged (`V3NetworkStatusResult`:
/// `SSID`, `Mode`, `IpAddress`): the network name hidden behind its length,
/// the mode as it is, and the address through [`trace_loggable`]. The
/// request carries no secret, but the reply is the unit's, and its network
/// name is the user's.
fn status_reply_line(data: &Value) -> String {
    let ssid_chars = data["SSID"].as_str().map_or(0, str::len);
    let mode = match data.get("Mode") {
        Some(Value::String(mode)) => mode.clone(),
        Some(other) => other.to_string(),
        None => "<none>".to_string(),
    };
    let ip = join_reply_ip(data)
        .as_deref()
        .map(trace_loggable)
        .unwrap_or_else(|| "<none>".to_string());
    format!("the unit is on \"<wifi name hidden, {ssid_chars} chars>\" (mode {mode}), address {ip}")
}

/// Run the vendor's pre-join handshake over an open V3 Bluetooth link,
/// authenticate with the factory null licence, then send `ConnectNetwork`
/// once and wait for the answer. The link must be open and the event
/// characteristic subscribed; the caller is done here.
///
/// Before the join, the same three commands the session path builds run
/// (`session::prejoin_handshake`): the unit's time, the partner id (it
/// completes on event 9040), the device info. A step that fails or times out
/// is logged plainly and the join is attempted anyway - the log must show
/// what happened. No authentication (`10001`) goes out before the join.
/// The join itself goes out once, encrypted: it is never retried in clear
/// after a refusal, code 14 included.
pub async fn provision(
    peripheral: &Peripheral,
    ssid: &str,
    phrase: &str,
    peer_id: Option<String>,
    profile_key: Option<[u8; 32]>,
    trace: &TraceLog,
    logger: &AppLogger,
) -> Result<JoinOutcome> {
    let step = trace.step("Wi-Fi join over Bluetooth");
    let command = characteristic(peripheral, protocol::COMMAND)?;
    let event = characteristic(peripheral, protocol::EVENT)?;
    subscribe_characteristic(peripheral, &event, Duration::from_secs(8))
        .await
        .map_err(|e| anyhow!("{e}"))
        .context("could not subscribe to the unit's events")?;
    let mut notifications =
        tokio::time::timeout(Duration::from_secs(8), peripheral.notifications())
            .await
            .context("timed out opening the notification stream")?
            .context("could not open the notification stream")?;

    // Subscribe to the heartbeat (0004) and write 0x01 to it before the first
    // command: the unit answers no V3 command until that write succeeds. The
    // write type follows the characteristic's properties, with the other type
    // as the fallback (the Windows stack refuses a type it does not list).
    let heartbeat = characteristic(peripheral, protocol::HEARTBEAT).ok();
    let mut heartbeat_write_failed = false;
    if let Some(hb) = &heartbeat {
        let sub = subscribe_characteristic(peripheral, hb, Duration::from_secs(4)).await;
        let sub_text = match &sub {
            Ok(()) => "true".to_string(),
            Err(e) => format!("false ({e})"),
        };
        // A refusal for want of encryption pairs the unit once (Windows) and
        // repeats the write; the join then goes on in this same attempt.
        let wrote =
            super::link::write_heartbeat_ping(peripheral, hb, None, Duration::from_secs(4), true)
                .await;
        if let Some((warn, line)) = super::link::encryption_log_line(&wrote) {
            trace.log(
                if warn {
                    LogLevel::Warning
                } else {
                    LogLevel::Info
                },
                &format!("heartbeat: {line}"),
            );
        }
        trace.log(
            if wrote.ok() || !wrote.encryption_required {
                LogLevel::Info
            } else {
                LogLevel::Warning
            },
            &format!(
                "heartbeat: subscribed {sub_text}, wrote 0x01 {}, {}",
                wrote.ok(),
                wrote.describe(hb.properties)
            ),
        );
        heartbeat_write_failed = !wrote.ok() && !wrote.encryption_required;
    } else {
        trace.log(
            LogLevel::Warning,
            "heartbeat: the unit offers no heartbeat characteristic - 0x01 not written",
        );
    }

    let steps = super::session::prejoin_handshake(peer_id);
    if steps.len() < 3 {
        trace.log(
            LogLevel::Info,
            "pre-join: no partner id available - SetPartnerId skipped",
        );
    }
    // Everything after the pre-join takes the numbers that follow its
    // steps: the authentication attempts, the join, the verification — so
    // no answer can be mistaken for another command's.
    let step_count = steps.len();
    let mut deframer = super::framing::Deframer::default();
    let notifications_cell = tokio::sync::Mutex::new(&mut notifications);
    let deframer_cell = tokio::sync::Mutex::new(&mut deframer);
    let outcome = prejoin_until_key(
        || async {
            let Some(hb) = &heartbeat else { return true };
            let wrote = super::link::write_heartbeat_ping(
                peripheral,
                hb,
                None,
                Duration::from_secs(4),
                true,
            )
            .await;
            trace.log(
                LogLevel::Info,
                &format!("pre-join retry: heartbeat 0x01 written {}", wrote.ok()),
            );
            wrote.ok()
        },
        |round| {
            let steps = steps.clone();
            let notifications_cell = &notifications_cell;
            let deframer_cell = &deframer_cell;
            let command = &command;
            async move {
                run_prejoin(
                    peripheral,
                    &mut **notifications_cell.lock().await,
                    &mut **deframer_cell.lock().await,
                    command,
                    steps,
                    1 + round * step_count as u32,
                    trace,
                    logger,
                )
                .await
            }
        },
        RETRY_WINDOW,
        RETRY_SPACING,
        trace,
    )
    .await;
    let prejoin_answered = outcome.any_reply;
    if heartbeat_write_failed {
        let (level, line) = heartbeat_failure_log(prejoin_answered);
        trace.log(level, line);
    }
    if !outcome.key {
        let line = if step_count < 3 {
            "no partner id (4029) was available, so the unit's communication key was not requested; the Wi-Fi join needs it"
        } else {
            "the unit did not hand over its communication key (4029); the Wi-Fi join needs it"
        };
        trace.log(LogLevel::Error, line);
        step.fail(line.to_string());
        bail!("{line}");
    }
    // The second pass, when there was one, took the numbers after the first.
    let mut numbering = JoinNumbering::after_prejoin(step_count * outcome.passes as usize);

    // The client-mode switch never sends 10001 before 1008: 6000 -> 4029 (9040) -> 10026 -> 1008.
    let password = encrypt_wifi_password(phrase, &random_salt())?;
    let request = connect_network_request(ssid, &password);
    let join_number = numbering.take();
    let message = protocol::encode(Command::ConnectNetwork, join_number, &request);
    // The password never reaches the log; the shape does.
    let shape = redacted_request(&request);
    trace.message(&super::trace::Message {
        direction: "TX",
        id: Command::ConnectNetwork.id(),
        name: Command::ConnectNetwork.name(),
        seq: join_number,
        payload: &message,
        decoded: Some(&shape),
        reply_ms: None,
    });
    write_framed(
        peripheral,
        &command,
        &message,
        trace,
        logger,
        "join request",
    )
    .await?;

    let join_answer = wait_for_join_result(
        &mut notifications,
        &mut deframer,
        join_number,
        PROVISION_TIMEOUT,
        trace,
    )
    .await;
    // Code 14 under the static key: the unit was re-keyed to the factory-null
    // COMM_KEY (the CoAP upload). One retry encrypted with that key.
    // After a CoAP /dh upload of a cloud profile's comm key the unit decrypts
    // under that key, so the cached profile key is tried first, then the
    // factory-null key. Only the label is logged, never key bytes.
    let mut join_answer = join_answer;
    if matches!(join_answer, Ok(JoinOutcome::Refused(14))) {
        for (label, key) in retry_keys(profile_key, factory_comm_key()) {
            trace.log(
                LogLevel::Warning,
                &format!(
                    "the join was refused with code 14 - retrying once with the {label} comm key"
                ),
            );
            let password = encrypt_wifi_password_with(phrase, &random_salt(), &key)?;
            let request = connect_network_request(ssid, &password);
            let retry_number = numbering.take();
            let message = protocol::encode(Command::ConnectNetwork, retry_number, &request);
            let shape = redacted_request(&request);
            trace.message(&super::trace::Message {
                direction: "TX",
                id: Command::ConnectNetwork.id(),
                name: Command::ConnectNetwork.name(),
                seq: retry_number,
                payload: &message,
                decoded: Some(&shape),
                reply_ms: None,
            });
            write_framed(peripheral, &command, &message, trace, logger, "join retry").await?;
            join_answer = wait_for_join_result(
                &mut notifications,
                &mut deframer,
                retry_number,
                PROVISION_TIMEOUT,
                trace,
            )
            .await;
            if !matches!(join_answer, Ok(JoinOutcome::Refused(14))) {
                break;
            }
        }
    }
    // The join went unanswered: the unit may still be on the network. The
    // vendor's recovery verifies with GetNetworkStatus before any
    // conclusion; with no address from it either, the caller falls back to
    // mDNS and the saved address.
    let join_answered = join_answer.is_ok();
    let mut outcome = match join_answer {
        Ok(outcome) => outcome,
        Err(e) => {
            trace.log(
                LogLevel::Warning,
                &format!(
                    "the unit did not answer the join request ({e:#}) - the join verification \
                     runs before any conclusion"
                ),
            );
            JoinOutcome::JoinedNoIp
        }
    };
    // Where the vendor's BleWifi recovery verifies the join:
    // GetNetworkStatus (1055) over the same link, when the join reply
    // carried no address.
    if matches!(outcome, JoinOutcome::JoinedNoIp) {
        if let Some(ip) = verify_join(
            peripheral,
            &mut notifications,
            &mut deframer,
            &command,
            numbering.take(),
            trace,
            logger,
        )
        .await
        {
            outcome = JoinOutcome::Joined { ip };
        }
    }
    // After a successful 1008 the iOS app unsubscribes from 0003 and 0004.
    if matches!(
        outcome,
        JoinOutcome::Joined { .. } | JoinOutcome::JoinedNoIp
    ) && join_answered
    {
        let mut subscribed = vec![&event];
        subscribed.extend(heartbeat.as_ref());
        unsubscribe_characteristics(peripheral, &subscribed, Duration::from_secs(3)).await;
    }
    Ok(match outcome {
        JoinOutcome::Joined { ref ip } => {
            step.ok_with(format!(
                "the unit reports its address as {}",
                trace_loggable(ip)
            ));
            JoinOutcome::Joined { ip: ip.clone() }
        }
        JoinOutcome::JoinedNoIp => {
            if join_answered {
                step.ok_with("the unit joined but reported no address");
            } else {
                step.ok_with(
                    "the join went unanswered and the verification found no address either",
                );
            }
            JoinOutcome::JoinedNoIp
        }
        refused => {
            let code = match refused {
                JoinOutcome::Refused(code) => code,
                _ => 0,
            };
            step.fail(format!("the unit refused with code {code}"));
            refused
        }
    })
}

/// The vendor's pre-join handshake, step by step, over the notification
/// stream the join uses. Every step is logged with its result code and the
/// unit's own message text; a failure or a timeout never aborts - the join
/// goes on, and the log says what happened. The waits are the vendor's:
/// 3000 ms for the time step, [`Command::SetPartnerId::timeout`] (8 s, the
/// vendor's 8000 ms) for the partner id, the command's own timeout for the
/// rest.
/// Log level and line for a heartbeat `0x01` write that failed with both
/// write types (outside the encryption-required case), decided once the
/// pre-join commands ran.
fn heartbeat_failure_log(any_reply: bool) -> (LogLevel, &'static str) {
    if any_reply {
        (
            LogLevel::Info,
            "heartbeat write not accepted; the link is answering, continuing",
        )
    } else {
        (
            LogLevel::Warning,
            "heartbeat: the 0x01 write failed with both write types and no pre-join reply arrived",
        )
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_prejoin(
    peripheral: &Peripheral,
    notifications: &mut super::link::Notifications,
    deframer: &mut super::framing::Deframer,
    command: &btleplug::api::Characteristic,
    steps: Vec<(Command, Value)>,
    first_number: u32,
    trace: &TraceLog,
    logger: &AppLogger,
) -> PrejoinReport {
    let mut report = PrejoinReport::default();
    for (index, (cmd, data)) in steps.into_iter().enumerate() {
        let number = first_number + index as u32;
        let wait = match cmd {
            Command::SetDeviceTime => Duration::from_secs(3),
            other => other.timeout(),
        };
        let message = protocol::encode(cmd, number, &data);
        trace.log(
            LogLevel::Trace,
            &format!(
                "pre-join {} (id {}) seq {number}, {} bytes to {}",
                cmd.name(),
                cmd.id(),
                message.len(),
                command.uuid
            ),
        );
        if let Err(e) = write_framed(
            peripheral,
            command,
            &message,
            trace,
            logger,
            "pre-join request",
        )
        .await
        {
            trace.log(
                LogLevel::Error,
                &format!(
                    "pre-join {}: the write failed ({e:#}) - the join goes on anyway",
                    cmd.name()
                ),
            );
            continue;
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                trace.log(
                    LogLevel::Info,
                    &format!(
                        "pre-join {}: no answer within {wait:?} - the join goes on",
                        cmd.name()
                    ),
                );
                break;
            }
            let notification = match tokio::time::timeout(left, notifications.next()).await {
                Ok(Some(notification)) => notification,
                Ok(None) => {
                    trace.log(
                        LogLevel::Error,
                        "pre-join: the notification stream ended - the join goes on",
                    );
                    break;
                }
                Err(_) => continue,
            };
            if notification.uuid != protocol::EVENT {
                continue;
            }
            let Some(full) = deframer.push(&notification.value, std::time::Instant::now()) else {
                continue;
            };
            let envelope = match protocol::decode(&full) {
                Ok(envelope) => envelope,
                Err(e) => {
                    trace.note(&format!("pre-join: unreadable answer: {e:#}"));
                    continue;
                }
            };
            if cmd == Command::SetPartnerId {
                // SetPartnerId completes on event 9040 (the vendor's
                // expectedEvents=[9040]), not on a command result.
                if envelope.event_id == event::SET_PARTNER_ID_RESULT {
                    report.any_reply = true;
                    report.comm_key = true;
                    trace.log(
                        LogLevel::Info,
                        "pre-join SetPartnerId: completed (event 9040)",
                    );
                    break;
                }
                continue;
            }
            if envelope.event_id != event::COMMAND_RESULT {
                continue;
            }
            let result: protocol::CommandResult =
                match serde_json::from_value(envelope.data.clone()) {
                    Ok(result) => result,
                    Err(_) => continue,
                };
            if !protocol::result_matches(&result, number, cmd) {
                continue;
            }
            report.any_reply = true;
            trace.log(
                LogLevel::Info,
                &result_line(&format!("pre-join {}", cmd.name()), number, &result),
            );
            break;
        }
    }
    report
}

/// What one pass of the pre-join got from the unit.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PrejoinReport {
    /// Any step was answered: the link is talking.
    pub any_reply: bool,
    /// `4029` completed on event `9040`: the unit handed over its
    /// communication key. `1008` cannot be decrypted without it.
    pub comm_key: bool,
}

/// How the pre-join ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PrejoinEnd {
    /// The unit handed over its communication key.
    pub key: bool,
    /// Any step of any pass was answered.
    pub any_reply: bool,
    /// How many passes ran (1 or 2).
    pub passes: u32,
}

/// How long the retry waits for the link to become usable (the user may
/// still be answering the pairing request), and how often it tries.
const RETRY_WINDOW: Duration = Duration::from_secs(30);
const RETRY_SPACING: Duration = Duration::from_secs(5);

/// Run the pre-join until the unit has handed over its communication key,
/// at most twice: a pass, and - when the key did not come - one more after a
/// heartbeat write goes through (the link was not encrypted yet; the unit
/// answers nothing before). Never more: the join must not be sent without
/// the key. `heartbeat` tries one `0x01` write (`true` = it went through),
/// `pass` runs one pre-join pass (its argument is the pass number, 0 or 1).
pub(crate) async fn prejoin_until_key<H, HF, P, PF>(
    mut heartbeat: H,
    mut pass: P,
    window: Duration,
    spacing: Duration,
    trace: &TraceLog,
) -> PrejoinEnd
where
    H: FnMut() -> HF,
    HF: std::future::Future<Output = bool>,
    P: FnMut(u32) -> PF,
    PF: std::future::Future<Output = PrejoinReport>,
{
    let first = pass(0).await;
    if first.comm_key {
        return PrejoinEnd {
            key: true,
            any_reply: true,
            passes: 1,
        };
    }
    trace.log(
        LogLevel::Warning,
        "pre-join: the unit did not hand over its communication key; waiting for a usable link and trying once more",
    );
    let deadline = tokio::time::Instant::now() + window;
    loop {
        if heartbeat().await {
            break;
        }
        if tokio::time::Instant::now() + spacing >= deadline {
            break;
        }
        tokio::time::sleep(spacing).await;
    }
    let second = pass(1).await;
    PrejoinEnd {
        key: second.comm_key,
        any_reply: first.any_reply || second.any_reply,
        passes: 2,
    }
}

/// The unit's command result as one log line: its own code and message
/// text, never request data.
fn result_line(what: &str, number: u32, result: &protocol::CommandResult) -> String {
    format!(
        "{what}: command result for command {number}: error code {} ({}), unit says: {}, scrambled: {}",
        result.error_code,
        protocol::error_text(result.error_code),
        result.message.as_deref().unwrap_or("<no message>"),
        result.is_scrambled
    ) + &format!(", data: {}", data_summary(&result.data))
}

/// A compact, secret-free shape of a reply's `Data`: keys with numbers,
/// booleans and status words; addresses reduced to their last number;
/// every other text only by its length.
fn data_summary(data: &Value) -> String {
    match data {
        Value::Null => "<none>".to_string(),
        Value::String(text) => format!("<text, {} chars>", text.len()),
        Value::Object(map) if map.is_empty() => "{}".to_string(),
        Value::Object(map) => {
            let fields: Vec<String> = map
                .iter()
                .map(|(key, value)| {
                    let lower = key.to_ascii_lowercase();
                    let shown = match value {
                        Value::Bool(_) | Value::Number(_) | Value::Null => value.to_string(),
                        Value::String(text) if lower.contains("ip") || lower.contains("addr") => {
                            trace_loggable(text)
                        }
                        Value::String(text)
                            if lower.contains("status") || lower.contains("state") =>
                        {
                            format!("{:?}", text.chars().take(32).collect::<String>())
                        }
                        Value::String(text) => format!("<{} chars>", text.len()),
                        Value::Array(items) => format!("[{} items]", items.len()),
                        Value::Object(inner) => format!("{{{} keys}}", inner.len()),
                    };
                    format!("{key}={shown}")
                })
                .collect();
            format!("{{{}}}", fields.join(", "))
        }
        Value::Array(items) => format!("[{} items]", items.len()),
        other => other.to_string(),
    }
}

/// The join answer line, for the tests that pin it.
fn join_answer_line(number: u32, result: &protocol::CommandResult) -> String {
    result_line("join answer", number, result)
}

/// The request as it may be logged: the shape and the password's length,
/// never its text.
fn redacted_request(request: &Value) -> Value {
    json!({
        "SSID": format!("<wifi name hidden, {} chars>", request["SSID"].as_str().map_or(0, str::len)),
        "Password": format!("<encrypted, {} bytes>", request["Password"].as_str().map_or(0, str::len)),
        "Timeout": request["Timeout"],
    })
}

/// A unit address for the log. The join reply usually carries a home address,
/// which keeps its last number only.
fn trace_loggable(ip: &str) -> String {
    ip.parse::<Ipv4Addr>()
        .map(|v4| super::trace::loggable_ip(&v4.into()))
        .unwrap_or_else(|_| "<not an address>".to_string())
}

/// Writes one message to the unit's command characteristic, in packets.
///
/// The packet writes go through the shared `write_characteristic_with_fallback`
/// (MLM2PRO code, unchanged); on a problem it can only print the
/// characteristic UUID, its tag and the write error or timeout - no message
/// content, no secrets. Every packet is traced by UUID, count and length:
/// the join request carries the Wi-Fi credentials and the authentication
/// carries the licence's keys, so their bytes never do. `what` names the
/// message in the trace line.
async fn write_framed(
    peripheral: &Peripheral,
    command: &btleplug::api::Characteristic,
    message: &[u8],
    trace: &TraceLog,
    logger: &AppLogger,
    what: &str,
) -> Result<()> {
    let plan = super::framing::platform_write_plan(command.properties);
    let packets = super::framing::frame(message, plan.frame_size)?;
    for (index, packet) in packets.iter().enumerate() {
        if index > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        trace.log(
            LogLevel::Trace,
            &format!(
                "{what} packet {}/{}, {} bytes to {}, {} (content not logged)",
                index + 1,
                packets.len(),
                packet.len(),
                command.uuid,
                if plan.without_response {
                    "without response"
                } else {
                    "with response"
                }
            ),
        );
        let outcome = write_characteristic_with_fallback(
            peripheral,
            command,
            packet,
            plan.without_response,
            Duration::from_secs(3),
            logger,
            "XPRO-WIFI",
        )
        .await;
        if !matches!(outcome, WriteOutcome::Written) {
            anyhow::bail!("the unit did not accept the join request");
        }
    }
    Ok(())
}

/// Wait for the `ConnectNetwork` answer: command result 10100 with the
/// request's number. Other events are ignored but counted in the trace.
/// `pub(crate)` for the offline tests, which drive it with a fake stream.
///
/// Everything this waits on is traced through the attempt's [`TraceLog`],
/// the one scrubbing funnel: a decode error can quote a fragment of the
/// unit's answer, and the answer is the unit's, not ours.
pub(crate) async fn wait_for_join_result(
    notifications: &mut super::link::Notifications,
    deframer: &mut super::framing::Deframer,
    number: u32,
    timeout: Duration,
    trace: &TraceLog,
) -> Result<JoinOutcome> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            anyhow::bail!("the unit did not answer the join request within {timeout:?}");
        }
        let notification = tokio::time::timeout(left, notifications.next())
            .await
            .context("the unit did not answer the join request")?
            .context("the notification stream ended")?;
        if notification.uuid != protocol::EVENT {
            continue;
        }
        let Some(message) = deframer.push(&notification.value, std::time::Instant::now()) else {
            continue;
        };
        let envelope = match protocol::decode(&message) {
            Ok(envelope) => envelope,
            Err(e) => {
                trace.note(&format!("XPRO-WIFI: unreadable join answer: {e:#}"));
                continue;
            }
        };
        if envelope.event_id != event::COMMAND_RESULT {
            continue;
        }
        let result: protocol::CommandResult = serde_json::from_value(envelope.data.clone())
            .context("the join answer is not a command result")?;
        if !protocol::result_matches(&result, number, Command::ConnectNetwork) {
            continue;
        }
        // The conclusive fact about the join: the unit's own result code and
        // message text.
        trace.log(LogLevel::Info, &join_answer_line(number, &result));
        let data = protocol::open_data(result.data, result.is_scrambled)?;
        trace.log(
            LogLevel::Info,
            &format!("join answer: opened data: {}", data_summary(&data)),
        );
        return Ok(if result.error_code == protocol::SUCCESS {
            match join_reply_ip(&data) {
                Some(ip) => JoinOutcome::Joined { ip },
                None => JoinOutcome::JoinedNoIp,
            }
        } else {
            JoinOutcome::Refused(result.error_code)
        });
    }
}

/// The join verification:
/// `GetNetworkStatus` (1055) over the same Bluetooth link, when the join
/// reply carried no address or the join went unanswered. The request is the
/// empty string, unencrypted, and the wait is 5 s. Non-fatal: a refusal, a timeout or an
/// unreadable answer changes nothing the join already settled — the caller
/// falls back to mDNS and the saved address. The reply's network name and
/// address are redacted like every other unit value.
async fn verify_join(
    peripheral: &Peripheral,
    notifications: &mut super::link::Notifications,
    deframer: &mut super::framing::Deframer,
    command: &btleplug::api::Characteristic,
    number: u32,
    trace: &TraceLog,
    logger: &AppLogger,
) -> Option<String> {
    let request = network_status_request();
    let message = protocol::encode(Command::GetNetworkStatus, number, &request);
    trace.log(
        LogLevel::Trace,
        &format!(
            "join verification: {} (id 1055) seq {number}, {} bytes to {} (content not logged)",
            Command::GetNetworkStatus.name(),
            message.len(),
            command.uuid
        ),
    );
    if let Err(e) = write_framed(
        peripheral,
        command,
        &message,
        trace,
        logger,
        "join verification request",
    )
    .await
    {
        trace.log(
            LogLevel::Warning,
            &format!("join verification: the write failed ({e:#})"),
        );
        return None;
    }
    let result = wait_for_result(
        notifications,
        deframer,
        number,
        Command::GetNetworkStatus,
        Command::GetNetworkStatus.timeout(),
        trace,
        "join verification",
    )
    .await?;
    trace.log(
        LogLevel::Info,
        &result_line("join verification", number, &result),
    );
    if result.error_code != protocol::SUCCESS {
        return None;
    }
    let data = match protocol::open_data(result.data, result.is_scrambled) {
        Ok(data) => data,
        Err(e) => {
            trace.note(&format!("join verification: unreadable status: {e:#}"));
            return None;
        }
    };
    trace.log(LogLevel::Info, &status_reply_line(&data));
    join_reply_ip(&data)
}

/// Wait for one command result: the answer carrying `number` for `command`
/// (or a zero-numbered answer carrying the command's id, as the unit's real
/// answers sometimes do). Other events are skipped; `None` on timeout or
/// when the notification stream ends — every caller around it is non-fatal.
/// `pub(crate)` for the offline tests, which drive it with a fake stream.
/// Everything it traces goes through the attempt's [`TraceLog`], the one
/// scrubbing funnel.
pub(crate) async fn wait_for_result(
    notifications: &mut super::link::Notifications,
    deframer: &mut super::framing::Deframer,
    number: u32,
    command: Command,
    timeout: Duration,
    trace: &TraceLog,
    what: &str,
) -> Option<protocol::CommandResult> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        let notification = match tokio::time::timeout(left, notifications.next()).await {
            Ok(Some(notification)) => notification,
            Ok(None) => return None,
            Err(_) => continue,
        };
        if notification.uuid != protocol::EVENT {
            continue;
        }
        let Some(full) = deframer.push(&notification.value, std::time::Instant::now()) else {
            continue;
        };
        let envelope = match protocol::decode(&full) {
            Ok(envelope) => envelope,
            Err(e) => {
                trace.note(&format!("{what}: unreadable answer: {e:#}"));
                continue;
            }
        };
        if envelope.event_id != event::COMMAND_RESULT {
            continue;
        }
        let result: protocol::CommandResult = match serde_json::from_value(envelope.data.clone()) {
            Ok(result) => result,
            Err(_) => continue,
        };
        if !protocol::result_matches(&result, number, command) {
            continue;
        }
        return Some(result);
    }
}

/// The unit's address, in order: what the join reply said, then an mDNS
/// browse for `_rapsodo._tcp`, then the address saved from an earlier
/// session. Every source is logged with its outcome.
pub async fn learn_ip(
    reply: Option<&str>,
    serial: &str,
    saved: Option<&str>,
    trace: &TraceLog,
) -> Option<String> {
    if let Some(ip) = reply.filter(|ip| !ip.trim().is_empty()) {
        trace.note(&format!(
            "the unit's address comes from the join reply: {}",
            trace_loggable(ip.trim())
        ));
        return Some(ip.trim().to_string());
    }
    let step = trace.step("mDNS browse for the unit's address");
    for attempt in 1..=MDNS_ATTEMPTS {
        match wifi_dns::browse_service_ip(MDNS_SERVICE, MDNS_WINDOW, serial).await {
            Ok(ip) => {
                step.ok_with(format!(
                    "found {} after {attempt} attempt(s)",
                    trace_loggable(&ip.to_string())
                ));
                return Some(ip.to_string());
            }
            Err(e) => {
                trace.error(
                    "mDNS browse",
                    &format!("{e:#}"),
                    None,
                    if attempt < MDNS_ATTEMPTS {
                        "browsing once more"
                    } else {
                        "falling back to the saved address"
                    },
                );
            }
        }
    }
    step.fail("no answer");
    if let Some(ip) = saved.filter(|ip| !ip.trim().is_empty()) {
        trace.note(&format!(
            "using the address saved from an earlier session: {}",
            trace_loggable(ip.trim())
        ));
        return Some(ip.trim().to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_join_answer_line_carries_the_units_own_words() {
        // The log must show the unit's Message text on the join result.
        // The answer carries no request data, so the password, keys and
        // salt cannot be in it.
        let result = protocol::CommandResult {
            command_number: 4,
            command_id: 1008,
            error_code: 14,
            message: Some("the join key material is unusable".into()),
            data: Value::Null,
            is_scrambled: false,
        };
        let line = join_answer_line(4, &result);
        assert!(line.contains("14"), "{line}");
        assert!(line.contains("the join key material is unusable"), "{line}");
        // A result without a message says so, not a blank.
        let silent = protocol::CommandResult {
            message: None,
            ..result
        };
        assert!(join_answer_line(4, &silent).contains("<no message>"));
        assert!(line.contains("data: <none>"), "{line}");
        let shaped =
            serde_json::json!({"IP": "192.168.1.77", "Status": "ok", "Key": "abcdef", "Code": 3});
        let summary = data_summary(&shaped);
        assert!(
            summary.contains("IP=") && !summary.contains("192.168.1.77"),
            "{summary}"
        );
        assert!(
            summary.contains("Status=\"ok\"") && summary.contains("Key=<6 chars>"),
            "{summary}"
        );
        assert!(!summary.contains("abcdef"), "{summary}");
    }

    #[test]
    fn the_join_waits_the_vendors_slack() {
        // The vendor's native wait is Timeout*1000 + 5000 = 35 s for a
        // ConnectNetwork with Timeout 30.0 (FINDINGS/PROTOCOL_REFERENCE);
        // the request keeps Timeout 30.0.
        assert_eq!(PROVISION_TIMEOUT, Duration::from_secs(35));
        assert_eq!(JOIN_TIMEOUT_SECS, 30);
        let request = connect_network_request("net", "coded");
        assert_eq!(request["Timeout"], 30.0);
    }

    #[test]
    fn the_password_round_trips_under_the_static_key() {
        let coded = encrypt_wifi_password("hunter2phrase", "SALT").unwrap();
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&coded)
            .unwrap();
        let key = static_comm_key().unwrap();
        let plain =
            crate::transform::unscramble_with_offset(&bytes, &key, &protocol::COMM_OFFSET).unwrap();
        assert_eq!(String::from_utf8(plain).unwrap(), "hunter2phraseSALT");
    }

    #[test]
    fn code_14_retry_tries_the_profile_key_then_the_factory_key() {
        let factory = [1u8; 32];
        let profile = [2u8; 32];
        let keys = retry_keys(Some(profile), Some(factory));
        assert_eq!(
            keys.iter().map(|(l, _)| *l).collect::<Vec<_>>(),
            ["profile", "factory-null"]
        );
        assert_eq!(retry_keys(None, Some(factory)).len(), 1);
        assert_eq!(retry_keys(Some(factory), Some(factory)).len(), 1);
        assert!(retry_keys(None, None).is_empty());
    }

    #[test]
    fn the_password_retry_encrypts_under_the_factory_null_comm_key() {
        let key = factory_comm_key().expect("the factory comm key");
        let coded = encrypt_wifi_password_with("hunter2phrase", "SALT", &key).unwrap();
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&coded)
            .unwrap();
        let plain =
            crate::transform::unscramble_with_offset(&bytes, &key, &protocol::COMM_OFFSET).unwrap();
        assert_eq!(String::from_utf8(plain).unwrap(), "hunter2phraseSALT");
    }

    #[test]
    fn an_empty_password_stays_empty_and_the_salt_is_letters() {
        assert_eq!(encrypt_wifi_password("", "XXXX").unwrap(), "");
        let salt = random_salt();
        assert_eq!(salt.len(), 4);
        assert!(salt.chars().all(|c| c.is_ascii_uppercase()));
        assert_ne!(random_salt(), random_salt(), "not always the same");
    }

    #[test]
    fn the_request_has_the_vendor_shape() {
        let request = connect_network_request("HomeNet", "coded");
        assert_eq!(request["SSID"], "HomeNet");
        assert_eq!(request["Password"], "coded");
        assert_eq!(request["Timeout"], 30.0);
    }

    #[test]
    fn only_a_real_address_counts_from_the_reply() {
        assert_eq!(
            join_reply_ip(&json!({"IpAddress": "192.168.1.20"})),
            Some("192.168.1.20".into())
        );
        assert_eq!(join_reply_ip(&json!({"IpAddress": ""})), None);
        assert_eq!(join_reply_ip(&json!({"IpAddress": "nope"})), None);
        assert_eq!(join_reply_ip(&json!({})), None);
    }

    #[test]
    fn the_advice_follows_the_unit_code() {
        assert!(JoinOutcome::advice(18).contains("password"));
        assert!(JoinOutcome::advice(19).contains("network name"));
        assert!(JoinOutcome::advice(20).contains("associate"));
        assert!(JoinOutcome::advice(14).contains("encryption key"));
        assert!(!JoinOutcome::advice(14).contains("Charge it"));
        assert!(!JoinOutcome::advice(999).is_empty());
    }

    /// The join path's numbering: the pre-join steps first, then one number
    /// per command that goes out — the authentication attempts, the join,
    /// the verification — monotonic and never reused, so every answer
    /// matches the command that asked for it.
    #[test]
    fn the_join_path_numbers_every_command_once() {
        // Three pre-join steps (6000, 4029, 10026), then the encrypted
        // authentication, its plaintext retry, the join and the
        // verification: four numbers, in order, none reused.
        let mut numbering = JoinNumbering::after_prejoin(3);
        let encrypted_auth = numbering.take();
        let plaintext_auth = numbering.take();
        let join = numbering.take();
        let status = numbering.take();
        assert_eq!((encrypted_auth, plaintext_auth, join, status), (4, 5, 6, 7));
        // Without the partner id the pre-join holds two steps, so the
        // first command after it is number 3.
        let mut numbering = JoinNumbering::after_prejoin(2);
        assert_eq!(numbering.take(), 3);
    }

    /// The `GetNetworkStatus` request the join verification sends: the
    /// empty string, unencrypted, with a 5 s wait.
    #[test]
    fn the_network_status_request_is_the_empty_string() {
        assert_eq!(network_status_request(), Value::String(String::new()));
        assert_eq!(
            Command::GetNetworkStatus.timeout(),
            Duration::from_secs(5),
            "the vendor's wait"
        );
        let message = protocol::encode(Command::GetNetworkStatus, 9, &network_status_request());
        let text = String::from_utf8(message).unwrap();
        assert!(text.contains(r#""Data":""#), "the empty string: {text}");
        assert!(
            text.contains(r#""IsEncrypted":false"#),
            "unencrypted: {text}"
        );
        assert!(text.contains(r#""CommandID":1055"#), "{text}");
    }

    /// The verification reply (`V3NetworkStatusResult`): the address comes
    /// out only when it is a real one, whatever else the reply carries.
    #[test]
    fn the_status_reply_gives_up_only_a_real_address() {
        let reply = json!({"SSID": "HomeNet", "Mode": "CLIENT", "IpAddress": "192.168.35.9"});
        assert_eq!(join_reply_ip(&reply), Some("192.168.35.9".into()));
        assert_eq!(
            join_reply_ip(&json!({"SSID": "HomeNet", "Mode": "CLIENT"})),
            None,
            "no address field"
        );
        assert_eq!(join_reply_ip(&json!({"IpAddress": ""})), None, "empty");
        assert_eq!(
            join_reply_ip(&json!({"IpAddress": "nope"})),
            None,
            "not an address"
        );
    }

    /// The reply as it may be logged: the network name hidden behind its
    /// length, and a home address keeping its last number only.
    #[test]
    fn the_status_reply_line_hides_the_network_name() {
        let line = status_reply_line(&json!({
            "SSID": "HomeNetSecret", "Mode": "CLIENT", "IpAddress": "192.168.1.50",
        }));
        assert!(!line.contains("HomeNetSecret"), "the name leaks: {line}");
        assert!(line.contains("13 chars"), "the length stands in: {line}");
        assert!(
            line.contains("*.*.*.50"),
            "the home address is masked: {line}"
        );
        // The unit's own documented address keeps its full form, and a
        // reply without one says so.
        let full = status_reply_line(&json!({"Mode": "CLIENT", "IpAddress": "192.168.35.9"}));
        assert!(full.contains("192.168.35.9"), "{full}");
        let none = status_reply_line(&json!({"SSID": "x"}));
        assert!(none.contains("<none>"), "{none}");
    }

    #[test]
    fn heartbeat_failure_warns_only_when_link_is_silent() {
        let (level_ok, line_ok) = heartbeat_failure_log(true);
        assert_eq!(level_ok, LogLevel::Info);
        assert!(line_ok.contains("heartbeat write not accepted; the link is answering, continuing"));

        let (level_silent, line_silent) = heartbeat_failure_log(false);
        assert_eq!(level_silent, LogLevel::Warning);
        assert!(line_silent.contains("no pre-join reply arrived"));
    }
}
