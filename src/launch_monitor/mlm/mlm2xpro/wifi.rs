//! Wi-Fi provisioning for the experimental [`super::mode::ConnectionMode::Wifi`].
//!
//! The unit joins Wi-Fi over its V3 Bluetooth link: a `ConnectNetwork` command
//! carrying `{SSID, Password, Timeout}`, where the password is encrypted with
//! the same static key the V3 commands use and four random letters are
//! appended (the vendor app's `encryptWifiPassword` + `addSalt`). The unit
//! answers with the network it joined and its own IP address.
//!
//! The wire id of `ConnectNetwork` (1008) comes from the vendor library's
//! discovery dispatch; nothing here has been tried on a unit, so every step is
//! traced and the first constant to check is that id.
//!
//! Learning the unit's address, in order: the join reply, then an mDNS service
//! browse for `_rapsodo._tcp`, then the address saved from an earlier session.

use super::protocol::{self, event, Command};
use super::trace::TraceLog;
use super::wifi_dns;
use crate::ble::{write_characteristic_with_fallback, WriteOutcome};
use crate::launch_monitor::mlm::ids;
use crate::logger::{AppLogger, LogLevel};
use anyhow::{anyhow, Context, Result};
use btleplug::api::Peripheral as _;
use btleplug::platform::Peripheral;
use futures::StreamExt;
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::time::Duration;

/// The join request waits this long for the unit, as the vendor app does.
const JOIN_TIMEOUT_SECS: u64 = 30;
/// How long the whole provisioning may take: the join timeout plus slack for
/// the Bluetooth round trips.
const PROVISION_TIMEOUT: Duration = Duration::from_secs(JOIN_TIMEOUT_SECS + 10);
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
    /// The vendor app's names for the join error codes.
    pub fn advice(code: i32) -> &'static str {
        match code {
            14 => "The unit could not use its join key material. Charge it and try again; \
                   if it persists the unit may need service.",
            18 => "The Wi-Fi password is wrong.",
            19 => "That Wi-Fi network name was not found. Check the spelling and that the \
                   unit is in range of the router.",
            20 => "The unit could not associate with the network. Check the signal and the \
                   router's band (2.4 GHz only).",
            _ => "The unit could not join the Wi-Fi network.",
        }
    }
}

/// The password as it goes on the wire: four random letters appended, then
/// AES-256-CBC under the static V3 key with the vendor's fixed IV, base64.
/// An empty password stays empty. `salt` is injectable for tests.
pub fn encrypt_wifi_password(phrase: &str, salt: &str) -> Result<String> {
    if phrase.is_empty() {
        return Ok(String::new());
    }
    let plain = [phrase, salt].concat();
    let key = static_comm_key()?;
    let coded = crate::transform::scramble_with_offset(plain.as_bytes(), &key, &protocol::COMM_OFFSET)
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

fn static_comm_key() -> Result<[u8; 32]> {
    let text = String::from_utf8(ids::unscramble_embedded(ids::STATIC_COMM_SEED_HEX)?)?;
    use base64::Engine as _;
    let key = base64::engine::general_purpose::STANDARD.decode(text)?;
    key.try_into().map_err(|_| anyhow!("the static comm key has the wrong size"))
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

/// Send `ConnectNetwork` over an open V3 Bluetooth link and wait for the
/// answer. The link must be open and the event characteristic subscribed by
/// the caller is done here.
///
/// On the unit's "key material unusable" refusal (code 14) the encrypted form
/// is tried once more with the password in clear, and the trace says which
/// form worked. Nothing else is retried.
pub async fn provision(
    peripheral: &Peripheral,
    ssid: &str,
    phrase: &str,
    trace: &TraceLog,
    logger: &AppLogger,
) -> Result<JoinOutcome> {
    let step = trace.step("Wi-Fi join over Bluetooth");
    let command = characteristic(peripheral, protocol::COMMAND)?;
    let event = characteristic(peripheral, protocol::EVENT)?;
    tokio::time::timeout(Duration::from_secs(8), peripheral.subscribe(&event))
        .await
        .context("timed out subscribing to the unit's events")?
        .context("could not subscribe to the unit's events")?;
    let mut notifications = tokio::time::timeout(Duration::from_secs(8), peripheral.notifications())
        .await
        .context("timed out opening the notification stream")?
        .context("could not open the notification stream")?;

    for (attempt, plain) in [(1, false), (2, true)].into_iter() {
        let password = if plain {
            phrase.to_string()
        } else {
            encrypt_wifi_password(phrase, &random_salt())?
        };
        let request = connect_network_request(ssid, &password);
        let message = protocol::encode(Command::ConnectNetwork, attempt, &request);
        // The password never reaches the log; the shape does.
        let shape = redacted_request(&request);
        trace.message(&super::trace::Message {
            direction: "TX",
            id: Command::ConnectNetwork.id(),
            name: Command::ConnectNetwork.name(),
            seq: attempt,
            payload: &message,
            decoded: Some(&shape),
            reply_ms: None,
        });
        write_framed(peripheral, &command, &message, trace, logger).await?;

        let outcome =
            wait_for_join_result(&mut notifications, attempt, PROVISION_TIMEOUT, trace).await?;
        match outcome {
            JoinOutcome::Refused(14) if !plain => {
                trace.error(
                    "Wi-Fi join",
                    "the unit refused with code 14 (key material unusable)",
                    Some(14),
                    "trying the password once more without encryption",
                );
                continue;
            }
            JoinOutcome::Joined { ref ip } => {
                step.ok_with(format!(
                    "the unit reports its address as {}",
                    trace_loggable(ip)
                ));
                return Ok(JoinOutcome::Joined { ip: ip.clone() });
            }
            JoinOutcome::JoinedNoIp => {
                step.ok_with("the unit joined but reported no address");
                return Ok(JoinOutcome::JoinedNoIp);
            }
            refused => {
                let code = match refused {
                    JoinOutcome::Refused(code) => code,
                    _ => 0,
                };
                step.fail(format!("the unit refused with code {code}"));
                return Ok(refused);
            }
        }
    }
    // Only reachable if the unit refused the clear password with 14 as well.
    step.fail("the unit refused both the encrypted and the clear password");
    Ok(JoinOutcome::Refused(14))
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
/// the join request carries the Wi-Fi credentials, so its bytes never do.
async fn write_framed(
    peripheral: &Peripheral,
    command: &btleplug::api::Characteristic,
    message: &[u8],
    trace: &TraceLog,
    logger: &AppLogger,
) -> Result<()> {
    let packets = super::framing::frame(message, super::framing::FRAME_SIZE)?;
    for (index, packet) in packets.iter().enumerate() {
        if index > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        trace.log(
            LogLevel::Trace,
            &format!(
                "join request packet {}/{}, {} bytes to {} (content not logged)",
                index + 1,
                packets.len(),
                packet.len(),
                command.uuid
            ),
        );
        let outcome = write_characteristic_with_fallback(
            peripheral,
            command,
            packet,
            true,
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
    number: u32,
    timeout: Duration,
    trace: &TraceLog,
) -> Result<JoinOutcome> {
    let mut deframer = super::framing::Deframer::default();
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
        if result.command_number != number {
            continue;
        }
        // The conclusive fact about the join: the unit's own result code.
        trace.log(
            LogLevel::Trace,
            &format!(
                "join answer: command result for command {number}: error code {} ({}), \
                 scrambled: {}",
                result.error_code,
                protocol::error_text(result.error_code),
                result.is_scrambled
            ),
        );
        let data = protocol::open_data(result.data, result.is_scrambled)?;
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

fn characteristic(
    p: &Peripheral,
    uuid: uuid::Uuid,
) -> Result<btleplug::api::Characteristic> {
    p.characteristics()
        .into_iter()
        .find(|c| c.uuid == uuid)
        .ok_or_else(|| anyhow!("the unit has no characteristic {uuid}"))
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
                step.ok_with(format!("found {} after {attempt} attempt(s)", trace_loggable(&ip.to_string())));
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
    fn the_password_round_trips_under_the_static_key() {
        let coded = encrypt_wifi_password("hunter2phrase", "SALT").unwrap();
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD.decode(&coded).unwrap();
        let key = static_comm_key().unwrap();
        let plain = crate::transform::unscramble_with_offset(
            &bytes,
            &key,
            &protocol::COMM_OFFSET,
        )
        .unwrap();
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
        assert!(JoinOutcome::advice(14).contains("key material"));
        assert!(!JoinOutcome::advice(999).is_empty());
    }
}