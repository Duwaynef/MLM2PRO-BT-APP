//! The task that owns an open connection.

use super::framing::{self, Deframer};
use super::monitor::Shared;
use super::protocol;
use super::session::{Output, Session};
use crate::ble::{close_link, is_connected, write_characteristic_with_fallback, WriteOutcome};
use crate::logger::{AppLogger, LogLevel};
use anyhow::Context;
use btleplug::api::{Characteristic, Peripheral as _, ValueNotification};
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
/// Between packets, which are written without response.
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
                self.logger().info("MLM2XPRO: disconnected");
                ack
            }
            End::Lost(reason) => {
                self.logger()
                    .warn(format!("MLM2XPRO: connection lost - {reason}"));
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
        self.shared.session_changed(&self.session);
        loop {
            let outputs = tokio::select! {
                notification = notifications.next() => {
                    let Some(notification) = notification else {
                        return End::Lost("the notification stream ended".into());
                    };
                    let value = &notification.value;
                    self.trace_line(&format!(
                        "MLM2XPRO RX {}: {} bytes, first 4: {}",
                        notification.uuid,
                        value.len(),
                        hex::encode(&value[..value.len().min(4)])
                    ));
                    if self.shared.ctx.verbose_diagnostics() {
                        self.logger().trace(format!(
                            "MLM2XPRO RX {}: {}",
                            notification.uuid,
                            hex::encode(value)
                        ));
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
                        self.write_packet(heartbeat, &protocol::HEARTBEAT_PING, true)
                            .await;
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
            self.logger().trace(format!("MLM2XPRO TX: {text}"));
        }
        let packets = match framing::frame(message, framing::FRAME_SIZE) {
            Ok(packets) => packets,
            Err(e) => {
                self.logger().error(format!("MLM2XPRO: {e:#}"));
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
        self.trace_line(&format!(
            "MLM2XPRO TX {}: {} bytes{}",
            characteristic.uuid,
            packet.len(),
            if log_content {
                format!(", first 4: {}", hex::encode(&packet[..packet.len().min(4)]))
            } else {
                " (key material, content not logged)".to_string()
            }
        ));
        let outcome = write_characteristic_with_fallback(
            &self.peripheral,
            characteristic,
            packet,
            true,
            WRITE_TIMEOUT,
            self.logger(),
            "MLM2XPRO",
        )
        .await;
        matches!(outcome, WriteOutcome::Written)
    }

    async fn unsubscribe(&self) {
        let characteristics = &self.characteristics;
        for characteristic in [&characteristics.event, &characteristics.heartbeat] {
            let _ = timeout(
                SUBSCRIBE_TIMEOUT,
                self.peripheral.unsubscribe(characteristic),
            )
            .await;
        }
    }

    async fn resubscribe(&self) {
        self.unsubscribe().await;
        match subscribe(&self.peripheral, &self.characteristics).await {
            Ok(()) => self.logger().info("MLM2XPRO: notifications renewed"),
            Err(e) => self.logger().error(format!("MLM2XPRO: {e:#}")),
        }
    }
}

pub async fn subscribe(p: &Peripheral, characteristics: &Characteristics) -> anyhow::Result<()> {
    for characteristic in [&characteristics.event, &characteristics.heartbeat] {
        timeout(SUBSCRIBE_TIMEOUT, p.subscribe(characteristic))
            .await
            .context("timed out subscribing to the unit's messages")?
            .context("could not subscribe to the unit's messages")?;
    }
    Ok(())
}
