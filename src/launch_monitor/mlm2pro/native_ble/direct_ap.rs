//! Direct Connect: the MLM2PRO runs its own Wi-Fi access point and this
//! computer joins it, instead of the unit joining the user's router.
//!
//! Over BLE the unit is switched with `ChangeDevConnection` (`0x0026`)
//! `[0x00, 0x00]` and reports its hotspot through `AP_MODE` (`0x003d`); on the
//! computer [`direct_wifi`] joins that network and the app only dials
//! [`DIRECT_AP_GATEWAY`](direct_wifi::DIRECT_AP_GATEWAY) once a local
//! `192.168.35.x` address proves the join worked.
//!
//! The hotspot password is a secret: it is published to the UI so it can be
//! copied, and never written to the log or to `Settings.json`.

use crate::launch_monitor::mlm2pro::native_crypto::{
    encode_connection_mode, native_decrypt_bytes, native_encrypt_bytes, parse_ap_mode,
    parse_dev_conn, ApModeCredentials, ConnectionType,
};
use crate::launch_monitor::mlm2pro::{Mlm2ProContext, WifiMode};
use btleplug::platform::Peripheral;
use tokio::time::{sleep, Duration};

use super::direct_wifi::{self, DIRECT_AP_GATEWAY};
use super::gatt::{gatt_read, NativeDeviceChars};
use super::NativeWifiManager;

/// Budget for `DevConnStatus` (`0x0040`) to report AP after the mode switch.
/// The unit needs a few seconds to bring its access point up.
const AP_MODE_SWITCH_TIMEOUT: Duration = Duration::from_secs(30);

/// How often `DevConnStatus` is re-read while waiting for AP mode.
const AP_MODE_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How often `AP_MODE` is read before giving up: right after the switch the unit
/// may not have filled it in yet.
const AP_CREDENTIAL_ATTEMPTS: usize = 5;

/// Bound on fetching the unit's keys from the internet before leaving it.
const KMS_PREFETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// How often the app looks whether the user has joined the hotspot by hand.
const MANUAL_JOIN_POLL_INTERVAL: Duration = Duration::from_secs(3);

/// What [`NativeWifiManager::connect_and_setup`] does about Direct Connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectApAction {
    /// Home Wi-Fi: the existing provisioning and client flow runs unchanged.
    LocalNetwork,
    /// Direct Connect and the unit already runs its access point: read the
    /// hotspot credentials and join it.
    ReadHotspot,
    /// Direct Connect but the unit is still a client (or unknown): switch it to
    /// AP mode first, then read the credentials.
    SwitchToAp,
}

/// Pure decision for the step-7 branch of the connect flow.
///
/// [`WifiMode::LocalNetwork`] keeps the legacy behaviour byte for byte; only an
/// explicit `DirectAp` setting changes anything. An unreadable `DevConnStatus`
/// counts as "not yet AP", because writing `[0x00, 0x00]` to a unit that is
/// already in AP mode is harmless.
pub(crate) fn direct_ap_action(mode: WifiMode, dev_conn: Option<ConnectionType>) -> DirectApAction {
    match mode {
        WifiMode::LocalNetwork => DirectApAction::LocalNetwork,
        WifiMode::DirectAp if matches!(dev_conn, Some(ConnectionType::Ap)) => {
            DirectApAction::ReadHotspot
        }
        WifiMode::DirectAp => DirectApAction::SwitchToAp,
    }
}

impl NativeWifiManager {
    /// Decrypted `DevConnStatus` (`0x0040`) connection type, if it could be read.
    pub(super) async fn read_dev_conn(
        &self,
        p: &Peripheral,
        chars: &NativeDeviceChars,
        session_key: &[u8; 32],
    ) -> Option<ConnectionType> {
        let dev_conn_c = chars.dev_conn.as_ref()?;
        let enc = gatt_read(p, dev_conn_c).await.ok()?;
        let pt = native_decrypt_bytes(&enc, session_key).ok()?;
        parse_dev_conn(&pt).ok().map(|state| state.conn_type)
    }

    /// Write `ChangeDevConnection` (`0x0026`) `[0x00, 0x00]` and poll
    /// `DevConnStatus` until the unit reports AP.
    ///
    /// The write is expected to come back as an ATT error (`0x0e`) a few
    /// seconds in while the radio reconfigures, so a failed write is only a
    /// warning and the poll decides.
    async fn switch_to_ap_mode(
        &self,
        p: &Peripheral,
        chars: &NativeDeviceChars,
        session_key: &[u8; 32],
        session_gen: u64,
    ) -> Option<ConnectionType> {
        let Some(change_c) = chars.change_dev_conn.as_ref() else {
            self.ctx.logger.warn(
                "Native BLE: Direct Connect needs ChangeDevConnection (0x0026), which the device does not offer.",
            );
            return None;
        };
        let mode_pt = encode_connection_mode(ConnectionType::Ap);
        let Ok(mode_ct) = native_encrypt_bytes(&mode_pt, session_key) else {
            self.ctx
                .logger
                .error("Native BLE: Direct Connect mode switch could not be encrypted.");
            return None;
        };
        if !self.write_char(p, change_c, &mode_ct).await {
            self.ctx.logger.warn(
                "Native BLE: ChangeDevConnection (0x0026) returned an error while switching to AP mode (expected); waiting for DevConnStatus...",
            );
        }

        let deadline = tokio::time::Instant::now() + AP_MODE_SWITCH_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            sleep(AP_MODE_POLL_INTERVAL).await;
            if self.is_cancelled_for(session_gen) {
                return None;
            }
            if let Some(conn) = self.read_dev_conn(p, chars, session_key).await {
                if conn == ConnectionType::Ap {
                    self.ctx.logger.info(
                        "Native BLE: Direct Connect - the MLM2PRO is running its access point.",
                    );
                    return Some(conn);
                }
            }
        }
        None
    }

    /// Read and decrypt `AP_MODE` (`0x003d`): the hotspot name and password.
    ///
    /// Logs the SSID only.
    pub(super) async fn read_ap_credentials(
        &self,
        p: &Peripheral,
        chars: &NativeDeviceChars,
        session_key: &[u8; 32],
    ) -> Option<ApModeCredentials> {
        let Some(ap_mode_c) = chars.ap_mode.as_ref() else {
            self.ctx.logger.warn(
                "Native BLE: Direct Connect needs AP_MODE (0x003d), which the device does not offer.",
            );
            return None;
        };
        let enc = match gatt_read(p, ap_mode_c).await {
            Ok(enc) => enc,
            Err(e) => {
                self.ctx.logger.warn(format!(
                    "Native BLE: AP_MODE (0x003d) read failed: {e}"
                ));
                return None;
            }
        };
        let pt = match native_decrypt_bytes(&enc, session_key) {
            Ok(pt) => pt,
            Err(e) => {
                self.ctx.logger.warn(format!(
                    "Native BLE: AP_MODE (0x003d) decrypt failed ({}B): {e}",
                    enc.len()
                ));
                return None;
            }
        };
        match parse_ap_mode(&pt) {
            Ok(creds) => Some(creds),
            Err(e) => {
                self.ctx.logger.warn(format!(
                    "Native BLE: AP_MODE (0x003d) parse failed: {e}"
                ));
                None
            }
        }
    }

    /// [`Self::read_ap_credentials`], repeated while the unit is still starting
    /// its access point.
    async fn wait_for_ap_credentials(
        &self,
        p: &Peripheral,
        chars: &NativeDeviceChars,
        session_key: &[u8; 32],
        session_gen: u64,
    ) -> Option<ApModeCredentials> {
        for attempt in 0..AP_CREDENTIAL_ATTEMPTS {
            if attempt > 0 {
                sleep(Duration::from_secs(1)).await;
            }
            if self.is_cancelled_for(session_gen) || chars.ap_mode.is_none() {
                break;
            }
            let creds = self.read_ap_credentials(p, chars, session_key).await;
            if creds.is_some() {
                return creds;
            }
        }
        None
    }

    /// Fetch the keys of the unit while the computer still has internet access:
    /// on the hotspot it usually has none, and without them the session cannot
    /// be authenticated.
    async fn prefetch_kms_credentials(&self) {
        let Some(serial) = self.connected_serial_snapshot() else {
            return;
        };
        let settings = self.ctx.get_settings();
        let cached = settings.monitors.mlm2pro.native_wifi.kms_cache.get(&serial);
        if cached.is_some_and(|c| c.is_complete()) {
            return;
        }
        let fetch = crate::launch_monitor::mlm2pro::kms::fetch_kms_credentials(&serial);
        match tokio::time::timeout(KMS_PREFETCH_TIMEOUT, fetch).await {
            Ok(Ok(mut creds)) => {
                if let Some(cached) = cached {
                    creds.last_known_ip = cached.last_known_ip.clone();
                }
                self.persist_kms_cache_entry(serial, creds).await;
            }
            Ok(Err(e)) => self.ctx.logger.warn(format!(
                "Native BLE: Direct Connect could not fetch the device keys before joining the hotspot: {e}"
            )),
            Err(_) => self.ctx.logger.warn(
                "Native BLE: Direct Connect timed out fetching the device keys before joining the hotspot",
            ),
        }
    }

    /// Completes when the connect attempt `session_gen` was cancelled.
    async fn cancelled(&self, session_gen: u64) {
        while !self.is_cancelled_for(session_gen) {
            sleep(Duration::from_millis(200)).await;
        }
    }

    /// Put this computer back on the network it was on before the app joined
    /// the hotspot. Does nothing if it did not.
    pub(super) async fn restore_previous_wifi(&self) {
        let undo = self.hotspot_undo.lock().await.take();
        if let Some(undo) = undo {
            self.ctx
                .logger
                .info("Native BLE: Direct Connect - leaving the hotspot, restoring the previous Wi-Fi network");
            direct_wifi::leave_hotspot(undo).await;
        }
    }

    /// Connect as soon as the user has joined the hotspot by hand. Ends with the
    /// Bluetooth link it belongs to.
    fn connect_after_manual_join(&self, session_key: [u8; 32], session_gen: u64) {
        let mgr = self.clone();
        tokio::spawn(async move {
            loop {
                sleep(MANUAL_JOIN_POLL_INTERVAL).await;
                // The key is random per link, so it tells this link from a later one.
                let same_link = mgr.lock_session().session_key == Some(session_key);
                if !same_link
                    || mgr.is_cancelled_for(session_gen)
                    || mgr.any_transport_connected()
                    || !mgr.is_ble_connected().await
                {
                    return;
                }
                if let Some(local) = direct_wifi::local_direct_ap_address().await {
                    mgr.dial_direct_ap(&local, session_key).await;
                    return;
                }
            }
        });
    }

    /// Connect to the unit, now that this computer has the address `local` on
    /// its hotspot.
    async fn dial_direct_ap(&self, local: &str, session_key: [u8; 32]) -> bool {
        self.ctx
            .set_direct_ap_status(format!("Joined, this computer is {local}."));
        self.ctx.logger.info(format!(
            "Native BLE: Direct Connect - this computer has {local}; connecting to {DIRECT_AP_GATEWAY}..."
        ));
        self.handover_with_timeout(DIRECT_AP_GATEWAY.to_string(), session_key)
            .await
    }

    /// The whole Direct Connect branch of the connect flow.
    ///
    /// Returns `true` once the data plane is connected, or once the situation is
    /// reported to the user and the Bluetooth link is kept for it; it never
    /// dials `192.168.35.1` without a local `192.168.35.x` address.
    pub(super) async fn run_direct_ap(
        &self,
        p: &Peripheral,
        chars: &NativeDeviceChars,
        session_key: [u8; 32],
        session_gen: u64,
        action: DirectApAction,
    ) -> bool {
        if action == DirectApAction::SwitchToAp {
            self.ctx
                .set_lm_status("DIRECT CONNECT: SWITCHING TO HOTSPOT...");
            self.ctx
                .set_direct_ap_status("Asking the MLM2PRO to start its hotspot...");
            self.ctx.logger.info(
                "Native BLE: Direct Connect - asking the MLM2PRO to run its access point.",
            );
            let conn = self
                .switch_to_ap_mode(p, chars, &session_key, session_gen)
                .await;
            if self.is_cancelled_for(session_gen) {
                self.cleanup_ble_only().await;
                return false;
            }
            if conn.is_none() {
                self.ctx
                    .set_lm_status("DIRECT CONNECT: UNIT DID NOT SWITCH TO AP MODE");
                self.ctx
                    .set_direct_ap_status("The MLM2PRO did not switch to its access point.");
                self.ctx.show_snackbar(
                    "The MLM2PRO did not switch to its hotspot. Restart it and try again.",
                    8,
                );
                return true;
            }
        }

        let creds = self
            .wait_for_ap_credentials(p, chars, &session_key, session_gen)
            .await;
        if self.is_cancelled_for(session_gen) {
            self.cleanup_ble_only().await;
            return false;
        }
        let Some(creds) = creds else {
            self.ctx
                .set_lm_status("DIRECT CONNECT: HOTSPOT DETAILS UNAVAILABLE");
            self.ctx
                .set_direct_ap_status("The hotspot name and password could not be read.");
            self.ctx.show_snackbar(
                "Could not read the MLM2PRO hotspot name and password over Bluetooth.",
                8,
            );
            return true;
        };
        // SSID only: the password stays out of the log.
        self.ctx.logger.info(format!(
            "Native BLE: Direct Connect hotspot '{}' is up.",
            creds.ssid
        ));
        self.ctx
            .set_direct_ap_credentials(creds.ssid.clone(), creds.password.clone());
        self.ctx.set_lm_status("DIRECT CONNECT: JOINING HOTSPOT...");
        self.ctx
            .set_direct_ap_status(format!("Joining '{}'...", creds.ssid));

        let join = async {
            self.prefetch_kms_credentials().await;
            let mut undo = self.hotspot_undo.lock().await;
            direct_wifi::join_hotspot(&creds.ssid, &creds.password, &mut undo).await
        };
        let joined = tokio::select! {
            joined = join => joined,
            // `disconnect` restores the network; a newer attempt goes on with it.
            () = self.cancelled(session_gen) => {
                self.cleanup_ble_only().await;
                return false;
            }
        };
        match joined {
            Ok(local) => self.dial_direct_ap(&local, session_key).await,
            Err(e) => {
                self.ctx.logger.warn(format!(
                    "Native BLE: Direct Connect auto-join failed: {e}"
                ));
                self.restore_previous_wifi().await;
                if self.is_cancelled_for(session_gen) {
                    self.cleanup_ble_only().await;
                    return false;
                }
                self.ctx
                    .set_lm_status("DIRECT CONNECT: NOT ON THE MLM2PRO NETWORK");
                self.ctx.set_direct_ap_status(format!(
                    "Could not join by itself ({e}). Join the hotspot by hand, then the app connects."
                ));
                self.ctx.show_snackbar(
                    format!(
                        "Could not join '{}' automatically. Join it by hand - the name \
                         and password are shown in Settings > Wi-Fi Setup.",
                        creds.ssid
                    ),
                    12,
                );
                self.connect_after_manual_join(session_key, session_gen);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_network_never_enters_the_direct_ap_branch() {
        // The saved default keeps the legacy flow, whatever the unit reports.
        assert_eq!(
            direct_ap_action(WifiMode::LocalNetwork, Some(ConnectionType::Ap)),
            DirectApAction::LocalNetwork
        );
        assert_eq!(
            direct_ap_action(WifiMode::LocalNetwork, Some(ConnectionType::Client)),
            DirectApAction::LocalNetwork
        );
        assert_eq!(
            direct_ap_action(WifiMode::LocalNetwork, None),
            DirectApAction::LocalNetwork
        );
    }

    #[test]
    fn direct_ap_switches_the_unit_before_reading_its_hotspot() {
        // Already an access point: read the credentials straight away.
        assert_eq!(
            direct_ap_action(WifiMode::DirectAp, Some(ConnectionType::Ap)),
            DirectApAction::ReadHotspot
        );
        // Still a client, or unreadable: switch first.
        assert_eq!(
            direct_ap_action(WifiMode::DirectAp, Some(ConnectionType::Client)),
            DirectApAction::SwitchToAp
        );
        assert_eq!(
            direct_ap_action(WifiMode::DirectAp, None),
            DirectApAction::SwitchToAp
        );
        assert_eq!(
            direct_ap_action(
                WifiMode::DirectAp,
                Some(ConnectionType::Transitioning(2))
            ),
            DirectApAction::SwitchToAp
        );
    }

    #[test]
    fn ap_mode_switch_payload_is_the_two_zero_bytes() {
        assert_eq!(encode_connection_mode(ConnectionType::Ap), [0x00, 0x00]);
        assert_eq!(encode_connection_mode(ConnectionType::Client), [0x01, 0x00]);
    }

    #[test]
    fn direct_connect_timeouts_stay_bounded() {
        assert!(AP_MODE_SWITCH_TIMEOUT <= Duration::from_secs(60));
        assert!(AP_MODE_POLL_INTERVAL < AP_MODE_SWITCH_TIMEOUT);
    }
}
