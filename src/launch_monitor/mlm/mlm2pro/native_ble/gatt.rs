//! Native Wi-Fi BLE GATT constants, characteristic extraction and
//! timeout-bounded `btleplug` operations. The adapter cache and the
//! connect/discover sequence are the shared ones in `crate::ble`.

use crate::ble::write_characteristic_with_fallback;
use crate::launch_monitor::mlm2pro::filter::MLM2_SERVICE_UUID;
use crate::logger::AppLogger;
use btleplug::api::{Characteristic, Peripheral as _};
use btleplug::platform::Peripheral;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::time::Duration;
use uuid::Uuid;

use super::NativeWifiManager;

#[allow(dead_code)]
pub const NATIVE_SERVICE_UUID: Uuid = MLM2_SERVICE_UUID;
// The native characteristics live in the shared MLM table.
pub use crate::launch_monitor::mlm::gatt_table::native::{
    NATIVE_ACTIVATION_UUID, NATIVE_AP_MODE_UUID, NATIVE_AVAILABLE_NETS_UUID,
    NATIVE_CHANGE_DEV_CONN_UUID, NATIVE_CLIENT_IP_UUID, NATIVE_CONNECT_NETWORK_UUID,
    NATIVE_DEV_CONN_UUID, NATIVE_INFO_ALERTS_UUID, NATIVE_SERIAL_UUID, NATIVE_SESSION_UUID,
    NATIVE_SIGNAL_STRENGTH_UUID, NATIVE_VERSION_BATTERY_UUID,
};

/// The four CCCs enabled before the activation/seed writes: DevConn, AvailableNetworks,
/// ClientIpAddress, and InfoAlerts. `VersionAndBattery` (0x0037) and
/// `SignalStrength` (0x002b) are read once / polled rather than subscribed.
pub(crate) const NATIVE_SUBSCRIBE_UUIDS: [Uuid; 4] = [
    NATIVE_DEV_CONN_UUID,
    NATIVE_AVAILABLE_NETS_UUID,
    NATIVE_CLIENT_IP_UUID,
    NATIVE_INFO_ALERTS_UUID,
];

/// GATT link-up timeout. The protocol allows 20 s for the connect request
/// itself; 30 s is only an outer guard around it. Waiting the full 30 s here
/// would add nothing but a longer
/// freeze, because a connect in progress holds the lifecycle lock that
/// disconnect and shutdown need, and the reconnect loop retries anyway.
pub(super) const GATT_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
pub(super) const GATT_DISCOVER_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const GATT_OP_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const GATT_SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(8);
pub(super) const GATT_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(8);
pub(super) const GATT_PROPS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub(super) struct NativeDeviceChars {
    pub(super) session: Option<Characteristic>,
    pub(super) activation: Option<Characteristic>,
    pub(super) connect_network: Option<Characteristic>,
    pub(super) change_dev_conn: Option<Characteristic>,
    pub(super) available_nets: Option<Characteristic>,
    pub(super) signal_strength: Option<Characteristic>,
    pub(super) info_alerts: Option<Characteristic>,
    pub(super) client_ip: Option<Characteristic>,
    pub(super) version_battery: Option<Characteristic>,
    pub(super) serial: Option<Characteristic>,
    pub(super) dev_conn: Option<Characteristic>,
    /// `AP_MODE` (`0x003d`): the hotspot the unit runs in AP mode.
    pub(super) ap_mode: Option<Characteristic>,
}

/// RAII guard for [`NativeWifiManager::searching`] so panics, early returns,
/// and cancellations always clear the discovery flag.
pub(super) struct SearchingGuard(Arc<AtomicBool>);

impl SearchingGuard {
    pub(super) fn try_acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        if flag.swap(true, Ordering::SeqCst) {
            None
        } else {
            Some(Self(Arc::clone(flag)))
        }
    }
}

impl Drop for SearchingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

pub(super) fn extract_native_characteristics(p: &Peripheral) -> NativeDeviceChars {
    let mut chars = NativeDeviceChars::default();
    for c in p.characteristics() {
        if c.uuid == NATIVE_SESSION_UUID {
            chars.session = Some(c);
        } else if c.uuid == NATIVE_ACTIVATION_UUID {
            chars.activation = Some(c);
        } else if c.uuid == NATIVE_CONNECT_NETWORK_UUID {
            chars.connect_network = Some(c);
        } else if c.uuid == NATIVE_CHANGE_DEV_CONN_UUID {
            chars.change_dev_conn = Some(c);
        } else if c.uuid == NATIVE_AVAILABLE_NETS_UUID {
            chars.available_nets = Some(c);
        } else if c.uuid == NATIVE_SIGNAL_STRENGTH_UUID {
            chars.signal_strength = Some(c);
        } else if c.uuid == NATIVE_INFO_ALERTS_UUID {
            chars.info_alerts = Some(c);
        } else if c.uuid == NATIVE_CLIENT_IP_UUID {
            chars.client_ip = Some(c);
        } else if c.uuid == NATIVE_VERSION_BATTERY_UUID {
            chars.version_battery = Some(c);
        } else if c.uuid == NATIVE_SERIAL_UUID {
            chars.serial = Some(c);
        } else if c.uuid == NATIVE_DEV_CONN_UUID {
            chars.dev_conn = Some(c);
        } else if c.uuid == NATIVE_AP_MODE_UUID {
            chars.ap_mode = Some(c);
        }
    }
    chars
}

/// Map one of [`NATIVE_SUBSCRIBE_UUIDS`] to its `(label, characteristic)` pair.
pub(super) fn subscribe_target(
    uuid: Uuid,
    chars: &NativeDeviceChars,
) -> Option<(&'static str, &Characteristic)> {
    if uuid == NATIVE_DEV_CONN_UUID {
        chars.dev_conn.as_ref().map(|c| ("DevConn", c))
    } else if uuid == NATIVE_AVAILABLE_NETS_UUID {
        chars
            .available_nets
            .as_ref()
            .map(|c| ("AvailableNetworks", c))
    } else if uuid == NATIVE_CLIENT_IP_UUID {
        chars.client_ip.as_ref().map(|c| ("ClientIpAddress", c))
    } else if uuid == NATIVE_INFO_ALERTS_UUID {
        chars.info_alerts.as_ref().map(|c| ("InfoAlerts", c))
    } else {
        None
    }
}

pub(super) async fn gatt_read(p: &Peripheral, ch: &Characteristic) -> Result<Vec<u8>, String> {
    match tokio::time::timeout(GATT_OP_TIMEOUT, p.read(ch)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!(
            "read {} timed out after {}s",
            ch.uuid,
            GATT_OP_TIMEOUT.as_secs()
        )),
    }
}

pub(super) async fn gatt_write(
    p: &Peripheral,
    ch: &Characteristic,
    data: &[u8],
    logger: &AppLogger,
) -> bool {
    write_characteristic_with_fallback(p, ch, data, false, GATT_OP_TIMEOUT, logger, "Native BLE")
        .await
        .is_ok()
}

pub(super) async fn gatt_subscribe(p: &Peripheral, ch: &Characteristic) -> Result<(), String> {
    match tokio::time::timeout(GATT_SUBSCRIBE_TIMEOUT, p.subscribe(ch)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!(
            "subscribe {} timed out after {}s",
            ch.uuid,
            GATT_SUBSCRIBE_TIMEOUT.as_secs()
        )),
    }
}

pub(super) async fn gatt_unsubscribe(p: &Peripheral, ch: &Characteristic) -> Result<(), String> {
    match tokio::time::timeout(GATT_SUBSCRIBE_TIMEOUT, p.unsubscribe(ch)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!(
            "unsubscribe {} timed out after {}s",
            ch.uuid,
            GATT_SUBSCRIBE_TIMEOUT.as_secs()
        )),
    }
}

pub(super) async fn gatt_disconnect(p: &Peripheral) -> Result<(), String> {
    let result = match tokio::time::timeout(GATT_DISCONNECT_TIMEOUT, p.disconnect()).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!(
            "disconnect timed out after {}s",
            GATT_DISCONNECT_TIMEOUT.as_secs()
        )),
    };
    // The bond policy may undo trust and bond once the link is down.
    crate::ble::bond_policy::on_disconnect(p.address().to_string(), None).await;
    result
}

pub(super) async fn gatt_is_connected(p: &Peripheral) -> bool {
    tokio::time::timeout(GATT_PROPS_TIMEOUT, p.is_connected())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false)
}

impl NativeWifiManager {
    pub(super) async fn subscribe_native(&self, p: &Peripheral, chars: &NativeDeviceChars) {
        for uuid in NATIVE_SUBSCRIBE_UUIDS {
            match subscribe_target(uuid, chars) {
                Some((label, c)) => {
                    if let Err(e) = gatt_subscribe(p, c).await {
                        self.ctx
                            .logger
                            .error(format!("Native BLE: Subscribe {label} failed: {e}"));
                    }
                }
                None => self.diag_log(|| {
                    format!("Native BLE [diag]: CCC {uuid} not present; skipping subscribe")
                }),
            }
        }
    }

    pub(super) async fn unsubscribe_native(&self, p: &Peripheral, chars: &NativeDeviceChars) {
        for uuid in NATIVE_SUBSCRIBE_UUIDS {
            if let Some((_, c)) = subscribe_target(uuid, chars) {
                let _ = gatt_unsubscribe(p, c).await;
            }
        }
    }

    pub(super) async fn write_char(
        &self,
        p: &Peripheral,
        ch: &Characteristic,
        data: &[u8],
    ) -> bool {
        let ok = gatt_write(p, ch, data, &self.ctx.logger).await;
        if ok {
            self.diag_log(|| format!("Native BLE [diag]: Wrote {} ({}B)", ch.uuid, data.len()));
        }
        ok
    }

    pub(super) async fn cleanup_ble_only(&self) {
        let previous = self
            .notif_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = previous {
            h.abort();
        }

        let (p_opt, c_opt) = {
            let mut state = self.lock_session();
            let p = state.peripheral.take();
            let c = state.chars.take();
            state.session_seed = None;
            state.connected_serial = None;
            state.features = Default::default();
            state.scan_assembler.reset();
            (p, c)
        };

        if let Some(p) = p_opt {
            if let Some(chars) = c_opt {
                self.unsubscribe_native(&p, &chars).await;
            }
            // The device keeps its solid-blue connected indication until the
            // GATT link actually drops, so retry once on error.
            match gatt_disconnect(&p).await {
                Ok(()) => self
                    .ctx
                    .logger
                    .info("Native BLE: GATT peripheral disconnected"),
                Err(e) => {
                    self.ctx.logger.warn(format!(
                        "Native BLE WARNING: GATT disconnect failed ({e}) - retrying once"
                    ));
                    match gatt_disconnect(&p).await {
                        Ok(()) => self
                            .ctx
                            .logger
                            .info("Native BLE: GATT peripheral disconnected on retry"),
                        Err(e2) => self.ctx.logger.warn(format!(
                            "Native BLE WARNING: GATT disconnect failed again ({e2}) - \
                             the device may keep its connected indication until the \
                             link times out"
                        )),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_subscribe_uuids_matches_four_verified_cccs() {
        let verified = [
            NATIVE_DEV_CONN_UUID,
            NATIVE_AVAILABLE_NETS_UUID,
            NATIVE_CLIENT_IP_UUID,
            NATIVE_INFO_ALERTS_UUID,
        ];
        assert_eq!(NATIVE_SUBSCRIBE_UUIDS, verified);
        assert_eq!(NATIVE_SUBSCRIBE_UUIDS.len(), 4);
        assert!(
            !NATIVE_SUBSCRIBE_UUIDS.contains(&NATIVE_VERSION_BATTERY_UUID),
            "VersionAndBattery (0x0037) must not be subscribed"
        );
        assert!(
            !NATIVE_SUBSCRIBE_UUIDS.contains(&NATIVE_SIGNAL_STRENGTH_UUID),
            "SignalStrength (0x002b) must not be subscribed"
        );
    }

    #[test]
    fn searching_guard_prevents_reentry_and_resets_on_drop() {
        let flag = Arc::new(AtomicBool::new(false));
        let guard = SearchingGuard::try_acquire(&flag).expect("first acquire succeeds");
        assert!(flag.load(Ordering::SeqCst));
        assert!(SearchingGuard::try_acquire(&flag).is_none());
        drop(guard);
        assert!(!flag.load(Ordering::SeqCst));
        assert!(SearchingGuard::try_acquire(&flag).is_some());
    }
}
