//! The task that owns an open connection.

use super::monitor::Shared;
use super::protocol;
use super::session::{Session, WRITE_INTERVAL};
use crate::ble::{close_link, is_connected, write_characteristic_with_fallback};
use crate::logger::AppLogger;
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
const LINK_CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// Failed writes in a row after which the link counts as broken.
const MAX_FAILED_WRITES: u32 = 4;

pub type Notifications = Pin<Box<dyn Stream<Item = ValueNotification> + Send>>;

pub enum LinkCommand {
    /// What the unit should do may have changed.
    Update,
    Resubscribe,
    /// Disarm and disconnect, then answer.
    Stop(oneshot::Sender<()>),
}

pub struct Link {
    pub peripheral: Peripheral,
    pub command: Characteristic,
    pub event: Characteristic,
    pub commands: mpsc::UnboundedReceiver<LinkCommand>,
    pub session: Session,
    pub shared: Arc<Shared>,
}

/// Why [`Link::run`] ended.
enum End {
    Stopped(Option<oneshot::Sender<()>>),
    Lost(&'static str),
}

impl Link {
    fn logger(&self) -> &AppLogger {
        &self.shared.ctx.logger
    }

    pub async fn run(mut self, notifications: Notifications) {
        let end = self.talk(notifications).await;
        let ack = match end {
            End::Stopped(ack) => {
                for (index, frame) in self.session.final_frames().iter().enumerate() {
                    if index > 0 {
                        sleep(WRITE_INTERVAL).await;
                    }
                    self.write(frame).await;
                }
                let _ = timeout(SUBSCRIBE_TIMEOUT, self.peripheral.unsubscribe(&self.event)).await;
                self.logger().info("Square Golf: disconnected");
                ack
            }
            End::Lost(reason) => {
                self.logger()
                    .warn(format!("Square Golf: connection lost - {reason}"));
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
        self.shared.session_changed(&self.session);
        loop {
            let outputs = tokio::select! {
                notification = notifications.next() => {
                    let Some(notification) = notification else {
                        return End::Lost("the notification stream ended");
                    };
                    if notification.uuid != protocol::EVENT {
                        continue;
                    }
                    if notification.value.is_empty() {
                        return End::Lost("the unit hung up");
                    }
                    if self.shared.ctx.verbose_diagnostics() {
                        self.logger()
                            .trace(format!("Square Golf RX: {}", hex::encode(&notification.value)));
                    }
                    self.session.on_notification(&notification.value, Instant::now())
                }
                command = self.commands.recv() => {
                    match command {
                        Some(LinkCommand::Update) => {
                            self.session.set_desired(self.shared.desired());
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
                            return End::Lost("the unit is out of range or switched off");
                        }
                    }
                    if self.session.is_silent(now) {
                        return End::Lost("the unit stopped answering");
                    }
                    self.session.tick(now)
                }
            };
            for output in outputs {
                self.shared.handle(output);
            }
            if let Some(frame) = self.session.next_frame(Instant::now()) {
                if self.write(&frame).await {
                    failed_writes = 0;
                } else {
                    failed_writes += 1;
                    if failed_writes >= MAX_FAILED_WRITES {
                        return End::Lost("commands cannot be written");
                    }
                }
            }
            self.shared.session_changed(&self.session);
        }
    }

    async fn write(&self, frame: &[u8]) -> bool {
        if self.shared.ctx.verbose_diagnostics() {
            self.logger()
                .trace(format!("Square Golf TX: {}", hex::encode(frame)));
        }
        // The Home only offers writes with response; other units may differ,
        // so the characteristic's own properties decide.
        write_characteristic_with_fallback(
            &self.peripheral,
            &self.command,
            frame,
            true,
            WRITE_TIMEOUT,
            self.logger(),
            "Square Golf",
        )
        .await
        .is_ok()
    }

    async fn resubscribe(&self) {
        let _ = timeout(SUBSCRIBE_TIMEOUT, self.peripheral.unsubscribe(&self.event)).await;
        match subscribe(&self.peripheral, &self.event).await {
            Ok(()) => self.logger().info("Square Golf: notifications renewed"),
            Err(e) => self.logger().error(format!("Square Golf: {e:#}")),
        }
    }
}

pub async fn subscribe(p: &Peripheral, event: &Characteristic) -> anyhow::Result<()> {
    use anyhow::Context;
    timeout(SUBSCRIBE_TIMEOUT, p.subscribe(event))
        .await
        .context("timed out subscribing to the unit's messages")?
        .context("could not subscribe to the unit's messages")
}
