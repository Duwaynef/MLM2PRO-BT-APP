//! The task that owns an open connection.

use super::framing::{self, Deframer};
use super::monitor::Shared;
use super::protocol;
use super::session::{Output, Session};
use crate::ble::{
    bond_policy, close_link, is_connected, is_link_closed, pair_ble_device, requires_encryption,
    write_characteristic_with_fallback, PairOutcome, WriteOutcome, PAIR_HINT,
};
use crate::logger::{AppLogger, LogLevel};
use anyhow::Context;
use btleplug::api::{CharPropFlags, Characteristic, Peripheral as _, ValueNotification, WriteType};
use btleplug::platform::Peripheral;
use futures::{Stream, StreamExt};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{interval, sleep, timeout, Duration, MissedTickBehavior};

const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
const SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(8);
const TICK: Duration = Duration::from_millis(50);
/// Between packets (written without response on BlueZ).
const PACKET_GAP: Duration = Duration::from_millis(10);
const LINK_CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// Failed writes in a row after which the link counts as broken.
const MAX_FAILED_WRITES: u32 = 4;

pub type Notifications = Pin<Box<dyn Stream<Item = ValueNotification> + Send>>;

pub enum LinkCommand {
    /// What the unit should do may have changed.
    Update,
    Resubscribe,
    /// End the session, disarm and disconnect, then answer.
    Stop(oneshot::Sender<()>),
    /// Round end, simulator gone or user Disconnect: withdraw a retried ARM
    /// so the unit stays disarmed until the next arm request.
    CancelPendingArm,
    /// Start (`10009`) or stop (`10010`) one camera's RTSP stream. Only the
    /// LAN modes carry the streams; over Bluetooth it is dropped.
    Camera {
        start: bool,
        camera_id: u8,
    },
    /// The ball position video's impact camera: may start while armed.
    BallViewCamera {
        start: bool,
    },
}

pub struct Characteristics {
    pub command: Characteristic,
    pub event: Characteristic,
    pub heartbeat: Characteristic,
}

pub struct Link {
    pub peripheral: Peripheral,
    pub characteristics: Characteristics,
    pub commands: mpsc::UnboundedReceiver<LinkCommand>,
    pub session: Session,
    pub shared: Arc<Shared>,
}

/// Why [`Link::run`] ended.
enum End {
    Stopped(Option<oneshot::Sender<()>>),
    Lost(String),
}

impl Link {
    fn logger(&self) -> &AppLogger {
        &self.shared.ctx.logger
    }

    /// The engine's lines are written for the MLM2XPRO; for an MLM2PRO on the
    /// V3 firmware they name the MLM2PRO (the XPRO's text is unchanged).
    fn brand(&self, text: &str) -> String {
        self.shared.identity().brand(text)
    }

    /// One diagnostic line through the attempt's trace — scrubbed like every
    /// other line — or the plain logger when no attempt owns the link. What
    /// goes in is UUIDs, lengths and at most four payload bytes that are not
    /// key material; never a Wi-Fi password, a partner id or a secret.
    fn trace_line(&self, text: &str) {
        match self.shared.trace() {
            Some(trace) => trace.log(LogLevel::Trace, text),
            None => self.logger().trace(text),
        }
    }

    pub async fn run(mut self, notifications: Notifications) {
        let end = self.talk(notifications).await;
        let ack = match end {
            End::Stopped(ack) => {
                for message in self.session.final_messages() {
                    self.write(&message).await;
                    sleep(Duration::from_millis(200)).await;
                }
                self.unsubscribe().await;
                self.logger().info(self.brand("MLM2XPRO: disconnected"));
                ack
            }
            End::Lost(reason) => {
                self.logger()
                    .warn(self.brand(&format!("MLM2XPRO: connection lost - {reason}")));
                None
            }
        };
        // A link left open would hide the unit from every later scan.
        close_link(&self.peripheral).await;
        self.shared.link_closed();
        if let Some(ack) = ack {
            let _ = ack.send(());
        }
    }

    async fn talk(&mut self, mut notifications: Notifications) -> End {
        let mut ticker = interval(TICK);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut next_link_check = Instant::now() + LINK_CHECK_INTERVAL;
        let mut failed_writes = 0;
        let mut events = Deframer::default();
        let mut beats = Deframer::default();
        // The heartbeat write type that last worked, and whether the last
        // heartbeat failed (for the log only).
        let mut heartbeat_ok: Option<WriteType> = None;
        let mut heartbeat_failing = false;
        let mut pairing_tried = false;
        self.shared.session_changed(&self.session);
        loop {
            let outputs = tokio::select! {
                notification = notifications.next() => {
                    let Some(notification) = notification else {
                        return End::Lost("the notification stream ended".into());
                    };
                    let value = &notification.value;
                    self.trace_line(&self.brand(&format!(
                        "MLM2XPRO RX {}: {} bytes, first 4: {}",
                        notification.uuid,
                        value.len(),
                        hex::encode(&value[..value.len().min(4)])
                    )));
                    if self.shared.ctx.verbose_diagnostics() {
                        self.logger().trace(self.brand(&format!(
                            "MLM2XPRO RX {}: {}",
                            notification.uuid,
                            hex::encode(value)
                        )));
                    }
                    let now = Instant::now();
                    if notification.uuid == protocol::EVENT {
                        match events.push(value, now) {
                            Some(message) => self.session.on_message(&message, now),
                            None => Vec::new(),
                        }
                    } else if notification.uuid == protocol::HEARTBEAT {
                        // Whether the answer comes framed is not known.
                        self.session.on_heartbeat();
                        match beats.push(value, now).filter(|m| m.starts_with(b"{")) {
                            Some(message) => self.session.on_message(&message, now),
                            None => Vec::new(),
                        }
                    } else {
                        continue;
                    }
                }
                command = self.commands.recv() => {
                    match command {
                        Some(LinkCommand::Update) => {
                            self.session.set_desired(self.shared.desired());
                        }
                        Some(LinkCommand::CancelPendingArm) => {
                            self.session.cancel_pending_arm();
                        }
                        Some(LinkCommand::Resubscribe) => self.resubscribe().await,
                        // No camera streams over Bluetooth.
                        Some(LinkCommand::Camera { .. } | LinkCommand::BallViewCamera { .. }) => {
                            self.trace_line(&self.brand(
                                "MLM2XPRO: camera stream request dropped - Bluetooth carries no video",
                            ));
                        }
                        Some(LinkCommand::Stop(ack)) => return End::Stopped(Some(ack)),
                        None => return End::Stopped(None),
                    }
                    Vec::new()
                }
                _ = ticker.tick() => {
                    let now = Instant::now();
                    if now >= next_link_check {
                        next_link_check = now + LINK_CHECK_INTERVAL;
                        if !is_connected(&self.peripheral).await {
                            return End::Lost("the unit is out of range or switched off".into());
                        }
                    }
                    if self.session.heartbeat_due(now) {
                        let heartbeat = &self.characteristics.heartbeat;
                        let result = write_heartbeat_ping(
                            &self.peripheral,
                            heartbeat,
                            heartbeat_ok,
                            WRITE_TIMEOUT,
                            !pairing_tried,
                        )
                        .await;
                        // Pair at most once per connection attempt.
                        let paired_now = result.pairing.is_some();
                        pairing_tried |= paired_now;
                        // Every 2 s: log the first failure, a recovery and a
                        // change of write type, not every beat.
                        let worked = result.ok();
                        let log = if worked {
                            heartbeat_failing || result.written != heartbeat_ok
                        } else {
                            !heartbeat_failing
                        };
                        if paired_now || (log && !worked) {
                            if let Some((warn, line)) = encryption_log_line(&result) {
                                let line = self.brand(&format!("MLM2XPRO: {line}"));
                                if warn {
                                    self.logger().warn(line);
                                } else {
                                    self.logger().info(line);
                                }
                            }
                        }
                        if log {
                            let line = self.brand(&format!(
                                "MLM2XPRO: heartbeat {} {}",
                                heartbeat.uuid,
                                result.describe(heartbeat.properties)
                            ));
                            if worked {
                                self.trace_line(&line);
                            } else {
                                self.logger().warn(line);
                            }
                        }
                        heartbeat_failing = !worked;
                        if worked {
                            heartbeat_ok = result.written;
                        }
                        if result.link_closed {
                            return End::Lost("the connection is closed".into());
                        }
                    }
                    if self.session.is_silent() {
                        return End::Lost("the unit stopped answering".into());
                    }
                    self.session.tick(now)
                }
            };
            for output in outputs {
                match output {
                    Output::Lost(reason) => return End::Lost(reason.into()),
                    Output::Unusable(reason) => {
                        self.shared.give_up(&reason);
                        return End::Lost(reason);
                    }
                    output => self.shared.handle(output),
                }
            }
            if let Some(message) = self.session.next_message(Instant::now()) {
                if self.write(&message).await {
                    failed_writes = 0;
                    // The unit answers only once it holds the whole
                    // message: the wait starts after the last packet of a
                    // multi-packet write, not when it began.
                    self.session.note_message_written(Instant::now());
                } else {
                    failed_writes += 1;
                    if failed_writes >= MAX_FAILED_WRITES {
                        return End::Lost("commands cannot be written".into());
                    }
                }
            }
            self.shared.session_changed(&self.session);
        }
    }

    /// Frame a message and write its packets.
    async fn write(&self, message: &[u8]) -> bool {
        // Key material never reaches a log line in any form: the partner id
        // and the Wi-Fi password included.
        let text = String::from_utf8_lossy(message);
        let key_material = text.contains("\"PartnerId\"") || text.contains("\"Password\"");
        if self.shared.ctx.verbose_diagnostics() {
            let text = if text.contains("\"PartnerId\"") {
                "SetPartnerId (data not logged)".into()
            } else {
                text
            };
            self.logger()
                .trace(self.brand(&format!("MLM2XPRO TX: {text}")));
        }
        let plan = framing::platform_write_plan(self.characteristics.command.properties);
        let packets = match framing::frame(message, plan.frame_size) {
            Ok(packets) => packets,
            Err(e) => {
                self.logger().error(self.brand(&format!("MLM2XPRO: {e:#}")));
                return false;
            }
        };
        for (index, packet) in packets.iter().enumerate() {
            if index > 0 {
                sleep(PACKET_GAP).await;
            }
            if !self
                .write_packet(&self.characteristics.command, packet, !key_material)
                .await
            {
                return false;
            }
        }
        true
    }

    async fn write_packet(
        &self,
        characteristic: &Characteristic,
        packet: &[u8],
        log_content: bool,
    ) -> bool {
        self.trace_line(&self.brand(&format!(
            "MLM2XPRO TX {}: {} bytes{}",
            characteristic.uuid,
            packet.len(),
            if log_content {
                format!(", first 4: {}", hex::encode(&packet[..packet.len().min(4)]))
            } else {
                " (key material, content not logged)".to_string()
            }
        )));
        let plan = framing::platform_write_plan(characteristic.properties);
        let outcome = write_characteristic_with_fallback(
            &self.peripheral,
            characteristic,
            packet,
            plan.without_response,
            WRITE_TIMEOUT,
            self.logger(),
            &self.brand("MLM2XPRO"),
        )
        .await;
        matches!(outcome, WriteOutcome::Written)
    }

    async fn unsubscribe(&self) {
        let characteristics = &self.characteristics;
        unsubscribe_characteristics(
            &self.peripheral,
            &[&characteristics.event, &characteristics.heartbeat],
            SUBSCRIBE_TIMEOUT,
        )
        .await;
    }

    async fn resubscribe(&self) {
        self.unsubscribe().await;
        match subscribe(&self.peripheral, &self.characteristics).await {
            Ok(()) => self
                .logger()
                .info(self.brand("MLM2XPRO: notifications renewed")),
            Err(e) => self.logger().error(self.brand(&format!("MLM2XPRO: {e:#}"))),
        }
    }
}

/// The order in which to try the two write types for the heartbeat ping.
///
/// The unit only starts answering V3 commands after a `0x01` write to the
/// heartbeat characteristic succeeds. BlueZ sends a write request whatever
/// the characteristic advertises, but the Windows stack refuses a write type
/// the characteristic does not list. So: the type that last worked first,
/// then the type the characteristic advertises (with response when it lists
/// both or neither), and the other type always as the fallback.
pub fn heartbeat_write_order(
    properties: CharPropFlags,
    last_ok: Option<WriteType>,
) -> [WriteType; 2] {
    let first = last_ok.unwrap_or_else(|| {
        let with = properties.contains(CharPropFlags::WRITE);
        let without = properties.contains(CharPropFlags::WRITE_WITHOUT_RESPONSE);
        if without && !with {
            WriteType::WithoutResponse
        } else {
            WriteType::WithResponse
        }
    });
    match first {
        WriteType::WithResponse => [WriteType::WithResponse, WriteType::WithoutResponse],
        WriteType::WithoutResponse => [WriteType::WithoutResponse, WriteType::WithResponse],
    }
}

/// How a heartbeat ping write ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatWrite {
    /// The write type that succeeded, if any.
    pub written: Option<WriteType>,
    /// Each failed attempt, in order: its write type and error.
    pub errors: Vec<(WriteType, String)>,
    /// The connection is gone; the other write type was not tried.
    pub link_closed: bool,
    /// The acknowledged write was refused because the link is not encrypted
    /// (not paired). The unencrypted write type was then not tried: it may be
    /// accepted locally, but the unit ignores every command on such a link.
    pub encryption_required: bool,
    /// The outcome of the pairing request made after that refusal, if one
    /// was made.
    pub pairing: Option<Result<PairOutcome, String>>,
}

/// Whether to ask the system to pair the unit after `result`: only when the
/// acknowledged write was refused for want of encryption, nothing else
/// worked, the link is still open, and pairing is allowed for this write
/// (Windows, and not tried before in this connection attempt).
pub fn should_pair(result: &HeartbeatWrite, pairing_allowed: bool) -> bool {
    pairing_allowed && result.encryption_required && !result.ok() && !result.link_closed
}

impl HeartbeatWrite {
    pub fn ok(&self) -> bool {
        self.written.is_some()
    }

    /// One log line: the outcome, every error and the characteristic's
    /// properties. UUIDs, write types and stack errors only.
    pub fn describe(&self, properties: CharPropFlags) -> String {
        let errors = self
            .errors
            .iter()
            .map(|(kind, e)| format!("{kind:?} -> {e}"))
            .collect::<Vec<_>>()
            .join("; ");
        let errors = match &self.pairing {
            None => errors,
            Some(Ok(outcome)) => format!("{errors}; pairing -> {outcome:?}"),
            Some(Err(e)) => format!("{errors}; pairing -> failed: {e}"),
        };
        match self.written {
            Some(kind) if errors.is_empty() => format!("written {kind:?} (props={properties:?})"),
            Some(kind) => format!("written {kind:?} after {errors} (props={properties:?})"),
            None if self.link_closed => {
                format!("failed, the connection is closed: {errors} (props={properties:?})")
            }
            None if self.encryption_required => format!(
                "failed, the unit needs a paired (encrypted) link: {errors} (props={properties:?})"
            ),
            None => format!("failed: {errors} (props={properties:?})"),
        }
    }
}

/// Try `order` until one write succeeds. `attempt` performs one write and
/// returns its error text and whether that error means the link is closed.
pub async fn try_heartbeat_writes<F, Fut>(order: [WriteType; 2], mut attempt: F) -> HeartbeatWrite
where
    F: FnMut(WriteType) -> Fut,
    Fut: std::future::Future<Output = Result<(), (String, bool)>>,
{
    let mut result = HeartbeatWrite {
        written: None,
        errors: Vec::new(),
        link_closed: false,
        encryption_required: false,
        pairing: None,
    };
    for kind in order {
        match attempt(kind).await {
            Ok(()) => {
                result.written = Some(kind);
                break;
            }
            Err((error, closed)) => {
                let encryption = kind == WriteType::WithResponse && requires_encryption(&error);
                result.errors.push((kind, error));
                if closed {
                    result.link_closed = true;
                    break;
                }
                if encryption {
                    // An unencrypted write would only look like success.
                    result.encryption_required = true;
                    break;
                }
            }
        }
    }
    result
}

/// [`try_heartbeat_writes`], then, when [`should_pair`] says so, `pair` once
/// and, if it worked, the acknowledged write once more on the paired link.
pub async fn try_heartbeat_writes_with_pairing<F, Fut, P, PFut>(
    order: [WriteType; 2],
    pairing_allowed: bool,
    mut attempt: F,
    pair: P,
) -> HeartbeatWrite
where
    F: FnMut(WriteType) -> Fut,
    Fut: std::future::Future<Output = Result<(), (String, bool)>>,
    P: FnOnce() -> PFut,
    PFut: std::future::Future<Output = Result<PairOutcome, String>>,
{
    let mut result = try_heartbeat_writes(order, &mut attempt).await;
    if !should_pair(&result, pairing_allowed) {
        return result;
    }
    let paired = pair().await;
    let retry = paired.is_ok();
    result.pairing = Some(paired);
    if retry {
        match attempt(WriteType::WithResponse).await {
            Ok(()) => result.written = Some(WriteType::WithResponse),
            Err((error, closed)) => {
                result.errors.push((WriteType::WithResponse, error));
                result.link_closed |= closed;
            }
        }
    }
    result
}

/// How long the paired link may settle before the write is repeated.
const PAIR_SETTLE: Duration = Duration::from_millis(500);

/// Write the heartbeat ping (`0x01`) to `heartbeat`, trying both write types
/// in [`heartbeat_write_order`], each with `limit`.
///
/// When the acknowledged write is refused because the link is not encrypted
/// and `pairing_allowed` is set, the unit is paired through the system
/// (Windows only, at most 20 s) and the write is
/// repeated; the outcome is in [`HeartbeatWrite::pairing`]. The unencrypted
/// write type is never used as a stand-in for that refusal.
pub async fn write_heartbeat_ping(
    peripheral: &Peripheral,
    heartbeat: &Characteristic,
    last_ok: Option<WriteType>,
    limit: Duration,
    pairing_allowed: bool,
) -> HeartbeatWrite {
    let order = heartbeat_write_order(heartbeat.properties, last_ok);
    let mac = peripheral.address().into_inner();
    let address = peripheral.address().to_string();
    let result = try_heartbeat_writes_with_pairing(
        order,
        pairing_allowed && PAIRING_SUPPORTED && bond_policy::policy().allows_pairing(),
        |kind| async move {
            match timeout(
                limit,
                peripheral.write(heartbeat, &protocol::HEARTBEAT_PING, kind),
            )
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err((e.to_string(), is_link_closed(&e))),
                Err(_) => Err((format!("timed out after {}ms", limit.as_millis()), false)),
            }
        },
        || async move {
            let outcome = pair_ble_device(mac).await;
            if outcome.is_ok() {
                sleep(PAIR_SETTLE).await;
            }
            outcome
        },
    )
    .await;
    // An acknowledged write that went through: the link is encrypted, and the
    // pairing agent of this link session may go after its margin.
    if result.written == Some(WriteType::WithResponse) {
        bond_policy::note_link_encrypted(&address);
    }
    result
}

/// Whether this system pairs a unit on request ([`pair_ble_device`]).
pub const PAIRING_SUPPORTED: bool = cfg!(target_os = "windows");

/// The user-facing line about a link that needs encryption, and whether it
/// is a warning: the pairing request's outcome, or the hint to pair by hand
/// when no request was made. `None` when encryption played no part.
pub fn encryption_log_line(result: &HeartbeatWrite) -> Option<(bool, String)> {
    encryption_log_line_under(bond_policy::policy(), result)
}

/// [`encryption_log_line`] under an explicit bond policy: `NoBond` gives its
/// one clear line instead of the hint to pair by hand.
pub fn encryption_log_line_under(
    policy: bond_policy::BondPolicy,
    result: &HeartbeatWrite,
) -> Option<(bool, String)> {
    if result.encryption_required && result.pairing.is_none() {
        if let Some(line) = bond_policy::pairing_refusal(policy, "the heartbeat write") {
            return Some((true, line));
        }
    }
    let Some(pairing) = result.pairing.as_ref() else {
        return result.encryption_required.then(|| {
            (
                true,
                format!("the unit needs a paired (encrypted) Bluetooth link - {PAIR_HINT}"),
            )
        });
    };
    match pairing {
        Ok(outcome) if result.ok() => Some((
            false,
            format!(
                "Bluetooth pairing: the unit needed an encrypted link and is now paired \
                 ({outcome:?}); continuing"
            ),
        )),
        Ok(outcome) => Some((
            true,
            format!(
                "Bluetooth pairing: Windows reported {outcome:?}, but the unit still refuses \
                 the write - {PAIR_HINT}"
            ),
        )),
        Err(e) => Some((
            true,
            format!("Bluetooth pairing failed ({e}) - {PAIR_HINT}"),
        )),
    }
}

/// Subscribe to the event and heartbeat characteristics, the two the unit
/// talks on.
pub async fn subscribe(p: &Peripheral, characteristics: &Characteristics) -> anyhow::Result<()> {
    for characteristic in [&characteristics.event, &characteristics.heartbeat] {
        subscribe_characteristic(p, characteristic, SUBSCRIBE_TIMEOUT)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
            .context("could not subscribe to the unit's messages")?;
    }
    Ok(())
}

/// The characteristic `uuid` the unit offers (discovery must have run).
pub fn characteristic(p: &Peripheral, uuid: uuid::Uuid) -> anyhow::Result<Characteristic> {
    p.characteristics()
        .into_iter()
        .find(|c| c.uuid == uuid)
        .ok_or_else(|| anyhow::anyhow!("the unit has no characteristic {uuid}"))
}

/// Subscribe to one characteristic within `limit`. The error is the stack's
/// own text, or "timed out after Nms".
pub async fn subscribe_characteristic(
    p: &Peripheral,
    characteristic: &Characteristic,
    limit: Duration,
) -> Result<(), String> {
    match timeout(limit, p.subscribe(characteristic)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("timed out after {}ms", limit.as_millis())),
    }
}

/// Unsubscribe from each of `characteristics`, waiting at most `limit` for
/// each. Best effort: there is nothing left to do about an error.
pub async fn unsubscribe_characteristics(
    p: &Peripheral,
    characteristics: &[&Characteristic],
    limit: Duration,
) {
    for characteristic in characteristics {
        let _ = timeout(limit, p.unsubscribe(characteristic)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const WITH: WriteType = WriteType::WithResponse;
    const WITHOUT: WriteType = WriteType::WithoutResponse;

    #[test]
    fn the_heartbeat_tries_the_advertised_write_type_first_and_always_the_other() {
        let with = CharPropFlags::WRITE | CharPropFlags::NOTIFY;
        let without = CharPropFlags::WRITE_WITHOUT_RESPONSE | CharPropFlags::NOTIFY;
        let both = CharPropFlags::WRITE | CharPropFlags::WRITE_WITHOUT_RESPONSE;
        assert_eq!(heartbeat_write_order(with, None), [WITH, WITHOUT]);
        // The Windows failure: a without-response-only characteristic
        // written with response.
        assert_eq!(heartbeat_write_order(without, None), [WITHOUT, WITH]);
        // Both or neither: acknowledged first, as on Linux where it works.
        assert_eq!(heartbeat_write_order(both, None), [WITH, WITHOUT]);
        assert_eq!(
            heartbeat_write_order(CharPropFlags::NOTIFY, None),
            [WITH, WITHOUT]
        );
        assert_eq!(
            heartbeat_write_order(CharPropFlags::empty(), None),
            [WITH, WITHOUT]
        );
        // The type that last worked goes first, whatever is advertised.
        assert_eq!(heartbeat_write_order(with, Some(WITHOUT)), [WITHOUT, WITH]);
        assert_eq!(heartbeat_write_order(without, Some(WITH)), [WITH, WITHOUT]);
    }

    /// A scripted answer: a write type and its error text and link-closed
    /// flag, or success.
    type Answer<'a> = (WriteType, Result<(), (&'a str, bool)>);

    fn run(order: [WriteType; 2], answers: &[Answer]) -> (HeartbeatWrite, Vec<WriteType>) {
        let tried = RefCell::new(Vec::new());
        let result = futures::executor::block_on(try_heartbeat_writes(order, |kind| {
            tried.borrow_mut().push(kind);
            let answer = answers
                .iter()
                .find(|(k, _)| *k == kind)
                .map(|(_, a)| a.map_err(|(e, closed)| (e.to_string(), closed)))
                .unwrap_or(Ok(()));
            async move { answer }
        }));
        (result, tried.into_inner())
    }

    #[test]
    fn a_heartbeat_write_that_works_first_tries_nothing_else() {
        let (result, tried) = run([WITH, WITHOUT], &[]);
        assert_eq!(tried, [WITH]);
        assert_eq!(result.written, Some(WITH));
        assert!(result.errors.is_empty() && !result.link_closed);
        let props = CharPropFlags::WRITE;
        assert_eq!(
            result.describe(props),
            "written WithResponse (props=CharPropFlags(WRITE))"
        );
    }

    #[test]
    fn a_refused_heartbeat_write_falls_back_to_the_other_type() {
        let (result, tried) = run(
            [WITH, WITHOUT],
            &[(WITH, Err(("Write Not Permitted", false)))],
        );
        assert_eq!(tried, [WITH, WITHOUT]);
        assert!(result.ok());
        assert_eq!(result.written, Some(WITHOUT));
        assert_eq!(result.errors, [(WITH, "Write Not Permitted".to_string())]);
        let text = result.describe(CharPropFlags::WRITE_WITHOUT_RESPONSE | CharPropFlags::NOTIFY);
        assert!(text.contains("written WithoutResponse after WithResponse -> Write Not Permitted"));
        assert!(text.contains("WRITE_WITHOUT_RESPONSE"), "{text}");
    }

    #[test]
    fn a_heartbeat_write_failing_both_ways_reports_both_errors_and_the_properties() {
        let (result, tried) = run(
            [WITHOUT, WITH],
            &[
                (WITHOUT, Err(("unreachable", false))),
                (WITH, Err(("timed out after 4000ms", false))),
            ],
        );
        assert_eq!(tried, [WITHOUT, WITH]);
        assert!(!result.ok() && !result.link_closed);
        let text = result.describe(CharPropFlags::NOTIFY);
        assert!(
            text.starts_with("failed: WithoutResponse -> unreachable; "),
            "{text}"
        );
        assert!(
            text.contains("WithResponse -> timed out after 4000ms"),
            "{text}"
        );
        assert!(text.contains("props=CharPropFlags(NOTIFY)"), "{text}");
    }

    #[test]
    fn a_closed_link_stops_the_heartbeat_fallback() {
        let (result, tried) = run(
            [WITH, WITHOUT],
            &[(WITH, Err(("object has been closed", true)))],
        );
        assert_eq!(tried, [WITH]);
        assert!(!result.ok() && result.link_closed);
        assert!(result
            .describe(CharPropFlags::WRITE)
            .starts_with("failed, the connection is closed: "));
    }

    const ENCRYPTION: &str = "Error { code: HRESULT(0x8065000F), message: \"The attribute \
                              requires encryption before it can be read or written.\" }";

    /// Like [`run`], with pairing: `answers` are consumed in order per write
    /// type (the last one repeats), `pair` is the pairing answer.
    fn run_paired(
        allowed: bool,
        answers: &[Answer],
        pair: Result<PairOutcome, &str>,
    ) -> (HeartbeatWrite, Vec<WriteType>, u32) {
        let tried = RefCell::new(Vec::new());
        let pairs = RefCell::new(0u32);
        let result = futures::executor::block_on(try_heartbeat_writes_with_pairing(
            [WITH, WITHOUT],
            allowed,
            |kind| {
                let seen = tried.borrow().iter().filter(|k| **k == kind).count();
                tried.borrow_mut().push(kind);
                let mine: Vec<_> = answers.iter().filter(|(k, _)| *k == kind).collect();
                let answer = mine
                    .get(seen)
                    .or(mine.last())
                    .map(|(_, a)| a.map_err(|(e, closed)| (e.to_string(), closed)))
                    .unwrap_or(Ok(()));
                async move { answer }
            },
            || {
                *pairs.borrow_mut() += 1;
                let answer = pair.map_err(str::to_string);
                async move { answer }
            },
        ));
        (result, tried.into_inner(), pairs.into_inner())
    }

    #[test]
    fn an_encryption_refusal_never_falls_back_to_the_unencrypted_write() {
        let (result, tried) = run([WITH, WITHOUT], &[(WITH, Err((ENCRYPTION, false)))]);
        assert_eq!(tried, [WITH]);
        assert!(!result.ok() && result.encryption_required && !result.link_closed);
        let text = result.describe(CharPropFlags::WRITE | CharPropFlags::WRITE_WITHOUT_RESPONSE);
        assert!(
            text.starts_with("failed, the unit needs a paired"),
            "{text}"
        );
        // Other refusals still fall back.
        let (result, _) = run(
            [WITH, WITHOUT],
            &[(WITH, Err(("Write Not Permitted", false)))],
        );
        assert!(!result.encryption_required && result.written == Some(WITHOUT));
    }

    #[test]
    fn pairing_is_only_asked_for_an_encryption_refusal_on_an_open_link() {
        let base = HeartbeatWrite {
            written: None,
            errors: vec![(WITH, ENCRYPTION.to_string())],
            link_closed: false,
            encryption_required: true,
            pairing: None,
        };
        assert!(should_pair(&base, true));
        assert!(!should_pair(&base, false), "already tried or unsupported");
        let closed = HeartbeatWrite {
            link_closed: true,
            ..base.clone()
        };
        assert!(!should_pair(&closed, true));
        let written = HeartbeatWrite {
            written: Some(WITH),
            ..base.clone()
        };
        assert!(!should_pair(&written, true));
        let other = HeartbeatWrite {
            encryption_required: false,
            ..base
        };
        assert!(!should_pair(&other, true));
    }

    #[test]
    fn no_bond_gives_its_one_line_for_an_encryption_refusal() {
        let (result, tried, pairs) = run_paired(
            // The call site passes `pairing_allowed` false under NoBond.
            false,
            &[(WITH, Err((ENCRYPTION, false)))],
            Ok(PairOutcome::Paired),
        );
        assert_eq!(pairs, 0, "no pairing is started");
        assert_eq!(tried, [WITH], "no unencrypted stand-in, no hang");
        assert!(!result.ok() && result.encryption_required);
        let (warn, line) =
            encryption_log_line_under(bond_policy::BondPolicy::NoBond, &result).expect("a line");
        assert!(warn);
        assert_eq!(
            line,
            "the unit requires pairing for the heartbeat write; bond policy NoBond forbids it"
        );
        // Any other policy keeps the hint to pair by hand.
        let (_, hint) =
            encryption_log_line_under(bond_policy::BondPolicy::Current, &result).expect("a line");
        assert!(hint.contains("paired (encrypted)"), "{hint}");
    }

    #[test]
    fn a_successful_pairing_repeats_the_acknowledged_write() {
        let (result, tried, pairs) = run_paired(
            true,
            &[(WITH, Err((ENCRYPTION, false))), (WITH, Ok(()))],
            Ok(PairOutcome::Paired),
        );
        assert_eq!(pairs, 1);
        assert_eq!(tried, [WITH, WITH], "never the unencrypted write");
        assert_eq!(result.written, Some(WITH));
        assert_eq!(result.pairing, Some(Ok(PairOutcome::Paired)));
        let (warn, line) = encryption_log_line(&result).expect("a line");
        assert!(!warn && line.contains("now paired"), "{line}");
        assert!(result
            .describe(CharPropFlags::WRITE)
            .contains("pairing -> Paired"));
    }

    #[test]
    fn a_failed_pairing_gives_the_manual_pairing_hint_and_no_retry() {
        let (result, tried, pairs) = run_paired(
            true,
            &[(WITH, Err((ENCRYPTION, false)))],
            Err("pairing: timed out"),
        );
        assert_eq!(pairs, 1);
        assert_eq!(tried, [WITH]);
        assert!(!result.ok() && matches!(result.pairing, Some(Err(_))));
        let (warn, line) = encryption_log_line(&result).expect("a line");
        assert!(warn && line.contains("timed out"), "{line}");
        assert!(
            line.contains("pair this unit in Windows Bluetooth settings"),
            "{line}"
        );
    }

    #[test]
    fn a_paired_unit_that_still_refuses_is_reported() {
        let (result, tried, pairs) = run_paired(
            true,
            &[(WITH, Err((ENCRYPTION, false)))],
            Ok(PairOutcome::AlreadyPaired),
        );
        assert_eq!((pairs, tried.len()), (1, 2));
        assert!(!result.ok());
        let (warn, line) = encryption_log_line(&result).expect("a line");
        assert!(warn && line.contains("still refuses"), "{line}");
    }

    #[test]
    fn no_pairing_when_not_allowed_or_not_needed() {
        let (result, tried, pairs) = run_paired(
            false,
            &[(WITH, Err((ENCRYPTION, false)))],
            Ok(PairOutcome::Paired),
        );
        assert_eq!((pairs, tried), (0, vec![WITH]));
        assert!(result.pairing.is_none());
        let (warn, line) = encryption_log_line(&result).expect("the hint");
        assert!(warn && line.contains("pair this unit"), "{line}");

        let (result, _, pairs) = run_paired(true, &[], Ok(PairOutcome::Paired));
        assert_eq!(pairs, 0);
        assert!(result.ok() && encryption_log_line(&result).is_none());
    }
}
