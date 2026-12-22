//! USB (RNDIS) connect entry points ([`NativeWifiManager::connect_usb`] for the
//! user, [`NativeWifiManager::auto_connect_usb`] for the background loop).
//!
//! No BLE and no Wi-Fi join: [`crate::launch_monitor::mlm2pro::usb`] detects
//! the unit's own `192.168.36.0/24` link and the same FW 4.x data-plane
//! handover runs against `192.168.36.1` ([`super::handover`]), with a zero
//! session seed (the chain scrambles with the pinned static seed and the
//! device-provided/KMS candidates; see `rdc_zmq/envelope.rs`) and no BLE
//! cleanup. FW 3.x is not reachable this way (the RHost handshake needs the
//! BLE session seed), so [`super::DataPlaneFlavor::Usb`] skips that fallback.
//!
//! An MLM2PRO on the V3 firmware (FW 6.0.9+) never announces a V2 session
//! on the channel but sends V3 link telemetry: the attempt closes its
//! connection and raises the driver's V3 takeover
//! ([`crate::launch_monitor::mlm::v3::adopt_v3_usb_unit`]), whose engine
//! runs the unit over its own USB transport.
//!
//! Both entry points hold `lifecycle_lock` for the whole attempt, so an attempt
//! never overlaps the teardown of the previous session.

use super::gatt::SearchingGuard;
use super::{DataPlaneFlavor, NativeWifiManager};
use crate::launch_monitor::mlm::v3;
use crate::launch_monitor::mlm2pro::usb;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// How long the unit may take to announce itself on a new connection. It
/// normally does so at once.
const CHAIN_START_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections opened per attempt while the unit does not announce itself.
const CONNECT_ATTEMPTS: u8 = 2;

impl NativeWifiManager {
    /// Connect on user request. Waits for a disconnect or a background attempt
    /// that is still running, and leaves a working session alone.
    pub async fn connect_usb(&self) {
        if self.is_retired() {
            return;
        }
        let my_gen = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.cleaning_up.store(false, Ordering::SeqCst);
        self.user_disconnected.store(false, Ordering::SeqCst);

        let _lifecycle = self.lifecycle_lock.lock().await;
        if self.session_gen.load(Ordering::SeqCst) != my_gen {
            return; // Superseded by a later Connect or Disconnect.
        }
        // A session whose login failed is still connected, but of no use.
        if self.any_transport_connected() && !self.rdc.session_failed() {
            self.ctx.logger.debug("USB: already connected");
            return;
        }
        self.attempt_usb().await;
    }

    /// One attempt of the background loop. Never overrides a disconnect.
    pub(super) async fn auto_connect_usb(&self) {
        let Ok(_lifecycle) = self.lifecycle_lock.try_lock() else {
            return; // A connect or disconnect is running.
        };
        if self.is_cancelled() || self.any_transport_connected() {
            return;
        }
        self.attempt_usb().await;
    }

    /// Detect the unit's `192.168.36.x` link, then hand over to its FW 4.x data
    /// plane. A missing cable simply leaves the status for the next retry.
    async fn attempt_usb(&self) {
        let Some(_search_guard) = SearchingGuard::try_acquire(&self.searching) else {
            return;
        };
        self.ctx.set_lm_status("LOOKING FOR USB DEVICE");
        self.ctx.logger.debug("USB: looking for the MLM2PRO's USB link...");

        let Some(ip) = usb::detect_usb_device_ip() else {
            let bridge = self
                .ctx
                .get_settings()
                .monitors
                .mlm2pro
                .usb
                .usb_bridge;
            self.ctx.logger.info(format!(
                "USB: no 192.168.36.x network - {}",
                usb::missing_link_advice(std::env::consts::OS == "macos", bridge)
            ));
            self.ctx.set_lm_status("USB NOT DETECTED");
            return;
        };

        self.ctx.logger.info(format!(
            "USB: link up, device at {ip}; starting the FW 4.x handover"
        ));
        // Zero session seed: USB has no BLE exchange, and the RDC chain does
        // not need it (static + device + KMS seed candidates). No BLE link to
        // clean up on failure.
        for attempt in 1..=CONNECT_ATTEMPTS {
            if !self
                .handover_with_timeout_inner(ip.to_string(), [0u8; 32], false, DataPlaneFlavor::Usb)
                .await
            {
                return; // The handover already set the USB failure status.
            }
            // The RDC worker has published the connection and "CONNECTED".
            if self.chain_starts_within(CHAIN_START_TIMEOUT).await {
                return;
            }
            // No V2 session announcement, but V3 link telemetry: an MLM2PRO
            // on the V3 firmware. The driver's V3 engine takes the unit over
            // on its own USB transport; this connection closes first so the
            // engine finds the data channel free.
            let (announced, v3_telemetry) =
                (self.rdc.chain_started(), self.rdc.v3_telemetry_seen());
            if self.rdc.is_connected() && v3::takeover::is_v3_usb_unit(announced, v3_telemetry) {
                self.rdc.disconnect_and_wait(Duration::from_secs(5)).await;
                if !self.is_cancelled() {
                    v3::adopt_v3_usb_unit(&self.ctx, announced, v3_telemetry, &self.v3_takeover);
                }
                return;
            }
            self.ctx.logger.warn(format!(
                "USB: connected, but the unit starts no session (attempt {attempt}/{CONNECT_ATTEMPTS}) - it may still hold an old one; closing the connection"
            ));
            // Also ends the session the unit still holds.
            self.rdc.disconnect_and_wait(Duration::from_secs(5)).await;
            if self.is_cancelled() {
                return;
            }
        }
        self.ctx.set_lm_status(DataPlaneFlavor::Usb.failed_status());
    }

    /// Wait for the unit to announce itself. `false` only if the connection is
    /// still up without that; a lost or cancelled one is not retried here.
    /// V3 link telemetry before any announcement ends the wait at once.
    async fn chain_starts_within(&self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        while !self.rdc.chain_started() {
            if self.is_cancelled() || !self.rdc.is_connected() {
                return true;
            }
            if self.rdc.v3_telemetry_seen() {
                return false;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::SharedContext;

    #[tokio::test]
    async fn only_a_live_connection_without_a_session_counts_as_stale() {
        let mgr = manager();
        let wait = Duration::from_millis(100);
        assert!(mgr.chain_starts_within(wait).await, "connection lost");
        mgr.rdc.connected.store(true, Ordering::SeqCst);
        assert!(!mgr.chain_starts_within(wait).await, "stale session");
        mgr.set_user_disconnected(true);
        assert!(mgr.chain_starts_within(wait).await, "user disconnected");
    }

    /// V3 link telemetry before any V2 announcement ends the wait at once:
    /// the hand-off to the V3 engine does not sit out the full window.
    #[tokio::test]
    async fn v3_telemetry_ends_the_wait_at_once() {
        let mgr = manager();
        mgr.rdc.connected.store(true, Ordering::SeqCst);
        mgr.rdc.v3_telemetry.store(true, Ordering::SeqCst);
        let started = std::time::Instant::now();
        assert!(!mgr.chain_starts_within(Duration::from_secs(5)).await);
        assert!(started.elapsed() < Duration::from_secs(1), "no full wait");
        assert!(v3::takeover::is_v3_usb_unit(
            mgr.rdc.chain_started(),
            mgr.rdc.v3_telemetry_seen()
        ));
        // An announced V2 session wins over any telemetry.
        mgr.rdc.chain_started.store(true, Ordering::SeqCst);
        assert!(mgr.chain_starts_within(Duration::from_secs(5)).await);
    }

    fn manager() -> NativeWifiManager {
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        NativeWifiManager::new(SharedContext::new(cmd_tx))
    }

    #[tokio::test]
    async fn connect_leaves_a_working_session_alone() {
        let mgr = manager();
        mgr.rdc.connected.store(true, Ordering::SeqCst);
        mgr.ctx.set_lm_status("CONNECTED, READY");
        mgr.connect_usb().await;
        assert!(mgr.rdc.is_connected());
        assert_eq!(mgr.ctx.snapshot().lm_status, "CONNECTED, READY");
    }

    #[tokio::test]
    async fn connect_waits_for_a_running_teardown() {
        let mgr = manager();
        mgr.rdc.connected.store(true, Ordering::SeqCst);
        let teardown = mgr.lifecycle_lock.clone().lock_owned().await;
        let mut connect = Box::pin(mgr.connect_usb());
        tokio::time::timeout(Duration::from_millis(100), &mut connect)
            .await
            .expect_err("waits for the teardown");
        drop(teardown);
        tokio::time::timeout(Duration::from_secs(5), connect)
            .await
            .expect("goes on afterwards");
    }

    #[tokio::test]
    async fn the_background_loop_never_overrides_a_disconnect() {
        let mgr = manager();
        mgr.set_user_disconnected(true);
        mgr.ctx.set_lm_status("DISCONNECTED");
        mgr.auto_connect_usb().await;
        assert!(mgr.is_user_disconnected());
        assert_eq!(mgr.ctx.snapshot().lm_status, "DISCONNECTED");
    }
}
