//! Native Wi-Fi BLE provisioning and LAN data-plane lifecycle manager
//! (`NativeWifiManager`).
//!
//! Coordinates BLE GATT bring-up ([`handshake`], [`gatt`]), Wi-Fi network
//! scanning and provisioning ([`provisioning`]), mDNS IP recovery ([`mdns`]),
//! and FW 4.x CurveZMQ / FW 3.x RHost handover ([`handover`]).

mod direct_ap;
mod direct_wifi;
mod gatt;
mod handover;
mod handshake;
mod mdns;
mod provisioning;
mod usb_link;

use crate::launch_monitor::mlm2pro::native_format::{DeviceFeatures, WifiScanAssembler};
use crate::launch_monitor::mlm2pro::rhost::RHostClient;
use crate::launch_monitor::mlm2pro::ConnectionMode;
use crate::launch_monitor::mlm2pro::{Mlm2ProContext, WifiMode};
use crate::measurement::map_gspro_handed_to_mlm;
use crate::state::SharedContext;
use btleplug::platform::Peripheral;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::AbortHandle;
use tokio::time::{sleep, Duration};

use self::gatt::{gatt_is_connected, NativeDeviceChars, SearchingGuard};

#[allow(unused_imports)]
pub(crate) use self::gatt::NATIVE_SUBSCRIBE_UUIDS;
#[allow(unused_imports)]
pub use self::gatt::{
    NATIVE_ACTIVATION_UUID, NATIVE_AP_MODE_UUID, NATIVE_AVAILABLE_NETS_UUID,
    NATIVE_CHANGE_DEV_CONN_UUID, NATIVE_CLIENT_IP_UUID, NATIVE_CONNECT_NETWORK_UUID,
    NATIVE_DEV_CONN_UUID, NATIVE_INFO_ALERTS_UUID, NATIVE_SERIAL_UUID, NATIVE_SERVICE_UUID,
    NATIVE_SESSION_UUID, NATIVE_SIGNAL_STRENGTH_UUID, NATIVE_VERSION_BATTERY_UUID,
};
#[allow(unused_imports)]
pub(crate) use self::handshake::resolve_connect_ip;
#[allow(unused_imports)]
pub use self::handshake::{choose_reconnect_route, ReconnectRoute};

/// Deadline for the activation handshake (`"rapsodo\0"` activation write +
/// one-shot VersionAndBattery read).
pub const BLE_ACTIVATION_TIMEOUT: Duration = Duration::from_secs(15);

/// Deadline for the 33 B session-seed exchange (`0x0020` write).
pub const BLE_SESSION_TIMEOUT: Duration = Duration::from_secs(15);

/// Hard deadline for a single LAN data-plane handover attempt (`:53560` probe,
/// bootstrap exchanges, and RDC/RHost connect).
pub const RECONNECT_HANDOVER_TIMEOUT: Duration = Duration::from_secs(60);

/// Deadline for the mDNS IP recovery fallback (OS resolver + RFC 6762 query).
pub const MDNS_RECOVERY_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a disconnect waits for a cancelled search to notice it.
const SEARCH_CANCEL_TIMEOUT: Duration = Duration::from_secs(20);

/// Pure decision for the background reconnect loop: auto-reconnect only in a
/// data-plane mode (Native Wi-Fi or USB) with auto-start enabled and no
/// explicit user disconnect.
pub(crate) fn auto_reconnect_allowed(
    mode: ConnectionMode,
    auto_start: bool,
    user_disconnected: bool,
) -> bool {
    matches!(mode, ConnectionMode::NativeWifi | ConnectionMode::Usb)
        && auto_start
        && !user_disconnected
}

/// Which transport's data-plane bring-up is running. Controls the failure
/// status text, the log label, and whether the legacy FW 3.x RHost port is a
/// valid fallback: RHost scrambles with the BLE session seed, which a USB
/// connect (no BLE) can never provide, so USB is FW 4.x RDC only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DataPlaneFlavor {
    NativeWifi,
    Usb,
}

impl DataPlaneFlavor {
    /// Status text shown when the data plane failed to come up.
    pub(super) fn failed_status(self) -> &'static str {
        match self {
            Self::NativeWifi => "WI-FI CONNECTION FAILED",
            Self::Usb => "USB CONNECTION FAILED",
        }
    }

    /// Whether the FW 3.x `:6024` RHost port may be tried after the FW 4.x
    /// `:53560` seed probe fails.
    pub(super) fn allow_rhost_fallback(self) -> bool {
        matches!(self, Self::NativeWifi)
    }

    /// How long a session whose login failed stays open before it is closed, so
    /// that the background loop can try again. Over Wi-Fi the Bluetooth link
    /// stays up, and the loop would not connect again anyway.
    pub(super) fn failed_session_linger(self) -> Option<Duration> {
        match self {
            Self::NativeWifi => None,
            Self::Usb => Some(Duration::from_secs(20)),
        }
    }

    /// How long the unit may stay silent before the connection counts as lost.
    /// It sends its state every 2 s; a pulled cable is not noticed otherwise.
    pub(super) fn silence_limit(self) -> Option<Duration> {
        match self {
            Self::NativeWifi => None,
            Self::Usb => Some(Duration::from_secs(15)),
        }
    }

    /// Log prefix for handover messages.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::NativeWifi => "Native BLE",
            Self::Usb => "USB",
        }
    }
}

/// Consolidated BLE link state guarded by a single synchronous [`Mutex`].
///
/// Using `std::sync::Mutex` makes holding the lock across an `.await` a
/// compile-time error in `Send` futures and ensures teardown clears all
/// link-scoped fields atomically.
#[derive(Default)]
pub(super) struct BleSessionState {
    pub(super) peripheral: Option<Peripheral>,
    chars: Option<NativeDeviceChars>,
    pub(super) session_seed: Option<[u8; 32]>,
    pub(super) connected_serial: Option<String>,
    pub(super) features: DeviceFeatures,
    pub(super) scan_assembler: WifiScanAssembler,
}

#[derive(Clone)]
pub struct NativeWifiManager {
    pub(super) ctx: SharedContext,
    pub(super) rhost: RHostClient,
    pub(super) rdc: crate::launch_monitor::mlm2pro::rdc_zmq::RdcZmqClient,
    pub(super) session: Arc<Mutex<BleSessionState>>,
    pub(super) notif_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    /// The adapter cache this driver shares with the other BLE transports.
    pub(super) central: Arc<crate::ble::BleCentral>,
    pub(super) lifecycle_lock: Arc<AsyncMutex<()>>,
    pub(super) session_gen: Arc<AtomicU64>,
    pub(super) handover_abort: Arc<Mutex<Option<AbortHandle>>>,
    pub(super) connect_flight: Arc<AsyncMutex<()>>,
    pub(super) scan_gen: Arc<AtomicU64>,
    pub(super) provision_gen: Arc<AtomicU64>,
    pub(super) searching: Arc<AtomicBool>,
    pub(super) cleaning_up: Arc<AtomicBool>,
    /// Set by [`Self::retire`], never cleared.
    retired: Arc<AtomicBool>,
    pub(super) provisioning_in_flight: Arc<AtomicBool>,
    /// Set by an explicit user disconnect and cleared only by the next connect.
    pub(super) user_disconnected: Arc<AtomicBool>,
    /// The Bluetooth link only serves the user's choice of a Wi-Fi network: it
    /// stays up for scans, and nothing goes on to the LAN until the next
    /// [`Self::manual_connect`]. See [`Self::scan_wifi_for_setup`].
    setup_link: Arc<AtomicBool>,
    /// Bound on the pre-connect CoAP upload; shortened by loopback tests.
    pub(super) pre_connect_coap_timeout: Duration,
    /// The connection mode the driver is currently driving. The background
    /// loop stays idle while it differs from the saved settings, so a mode
    /// switch tears the previous session (e.g. an in-flight 3rd-party BLE
    /// one) down before Native BLE starts.
    driver_mode: Arc<Mutex<ConnectionMode>>,
    /// What Direct Connect changed in this computer's Wi-Fi, until it is undone.
    /// Locked for as long as a join runs, so that the previous network is only
    /// restored once the join cannot change anything any more.
    hotspot_undo: Arc<AsyncMutex<Option<direct_wifi::HotspotUndo>>>,
    /// Address of the device whose GATT service discovery just timed out;
    /// taken by [`Self::discover_and_connect`] for the one-shot BlueZ cache
    /// recovery.
    pub(super) discovery_timeout_mac: Arc<Mutex<Option<String>>>,
    /// Tracks one-shot stale-BlueZ-cache recovery across discovery retries.
    pub(super) stale_bond: Arc<Mutex<crate::ble::StaleBondRetry>>,
    /// Raised for an MLM2PRO on the V3 firmware: the driver runs its V3
    /// engine for it ([`mlm::v3::takeover`](crate::launch_monitor::mlm::v3::takeover)).
    pub(super) v3_takeover: Arc<crate::launch_monitor::mlm::v3::V3Takeover>,
}

/// Whether a failed connect attempt leaves the banner on a transient text
/// (`LOOKING FOR ...` / `CONNECTING...`) that must be replaced by a
/// disconnected status: nothing is connected and nobody cancelled.
pub(crate) fn failed_connect_needs_disconnected(
    status: &str,
    transport_connected: bool,
    ble_connected: bool,
    cancelled: bool,
) -> bool {
    !transport_connected
        && !ble_connected
        && !cancelled
        && (status.starts_with("CONNECTING") || status.starts_with("LOOKING FOR"))
}

impl NativeWifiManager {
    pub fn new(ctx: SharedContext) -> Self {
        let rhost = RHostClient::new(ctx.clone());
        let rdc = crate::launch_monitor::mlm2pro::rdc_zmq::RdcZmqClient::new(ctx.clone());
        let driver_mode = ctx.get_settings().monitors.mlm2pro.connection_mode;
        Self {
            ctx,
            rhost,
            rdc,
            session: Arc::new(Mutex::new(BleSessionState::default())),
            notif_task: Arc::new(Mutex::new(None)),
            central: crate::ble::BleCentral::shared(),
            lifecycle_lock: Arc::new(AsyncMutex::new(())),
            session_gen: Arc::new(AtomicU64::new(0)),
            handover_abort: Arc::new(Mutex::new(None)),
            connect_flight: Arc::new(AsyncMutex::new(())),
            scan_gen: Arc::new(AtomicU64::new(0)),
            provision_gen: Arc::new(AtomicU64::new(0)),
            searching: Arc::new(AtomicBool::new(false)),
            cleaning_up: Arc::new(AtomicBool::new(false)),
            retired: Arc::new(AtomicBool::new(false)),
            provisioning_in_flight: Arc::new(AtomicBool::new(false)),
            user_disconnected: Arc::new(AtomicBool::new(false)),
            setup_link: Arc::new(AtomicBool::new(false)),
            pre_connect_coap_timeout: handover::PRE_CONNECT_COAP_TIMEOUT,
            driver_mode: Arc::new(Mutex::new(driver_mode)),
            hotspot_undo: Arc::new(AsyncMutex::new(None)),
            discovery_timeout_mac: Arc::new(Mutex::new(None)),
            stale_bond: Arc::new(Mutex::new(crate::ble::StaleBondRetry::new())),
            v3_takeover: Arc::default(),
        }
    }

    /// A search (scan, connect, setup) is running.
    pub fn is_searching(&self) -> bool {
        self.searching.load(Ordering::SeqCst)
    }

    /// Share the driver's V3 takeover request ([`mlm::v3::takeover`](crate::launch_monitor::mlm::v3::takeover)).
    pub fn with_v3_takeover(
        mut self,
        takeover: Arc<crate::launch_monitor::mlm::v3::V3Takeover>,
    ) -> Self {
        self.v3_takeover = takeover;
        self
    }

    /// The mode [`Self::start_background_tasks`] acts on; updated by the
    /// driver when the settings switch to the other transport.
    pub fn driver_mode(&self) -> ConnectionMode {
        *self.driver_mode.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Follow the driver's mode switch: until it matches the saved settings
    /// again, the background loop leaves both transports alone.
    pub fn set_driver_mode(&self, mode: ConnectionMode) {
        *self.driver_mode.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    }

    /// Direct Connect is selected: the LAN address the unit reports belongs to
    /// the home network, or is not reachable yet.
    pub(super) fn direct_ap_selected(&self) -> bool {
        self.ctx
            .read_ui(|ui| ui.settings.monitors.mlm2pro.native_wifi.wifi_mode)
            == WifiMode::DirectAp
    }

    /// The user is choosing a Wi-Fi network, see [`Self::scan_wifi_for_setup`].
    pub fn is_choosing_wifi(&self) -> bool {
        self.setup_link.load(Ordering::SeqCst)
    }

    /// Whether a LAN address the unit reports may be connected to right away.
    pub(super) fn may_dial_reported_ip(&self) -> bool {
        !self.any_transport_connected() && !self.direct_ap_selected() && !self.is_choosing_wifi()
    }

    /// Whether the background loop has to leave the device alone. The driver
    /// carries this over when it switches the mode.
    pub fn set_user_disconnected(&self, disconnected: bool) {
        self.user_disconnected.store(disconnected, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub fn is_user_disconnected(&self) -> bool {
        self.user_disconnected.load(Ordering::SeqCst)
    }

    pub(super) fn lock_session(&self) -> MutexGuard<'_, BleSessionState> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn connected_serial_snapshot(&self) -> Option<String> {
        self.lock_session().connected_serial.clone()
    }

    fn ble_link_snapshot(&self) -> Option<(Peripheral, NativeDeviceChars, [u8; 32])> {
        let state = self.lock_session();
        Some((
            state.peripheral.clone()?,
            state.chars.clone()?,
            state.session_seed?,
        ))
    }

    /// Lazy diagnostic logger: skips closure evaluation and string allocation
    /// when `verbose_diagnostics` is disabled.
    pub(super) fn diag_log<F, S>(&self, msg: F)
    where
        F: FnOnce() -> S,
        S: AsRef<str>,
    {
        if self.ctx.verbose_diagnostics() {
            self.ctx.logger.debug(msg());
        }
    }

    /// Either data-plane transport counts as connected: legacy FW 3.x RHost
    /// (`:6024`) or FW 4.x CurveZMQ RDC (`:32501`).
    pub(super) fn any_transport_connected(&self) -> bool {
        self.rhost.is_connected() || self.rdc.is_connected()
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cleaning_up.load(Ordering::SeqCst)
            || self.user_disconnected.load(Ordering::SeqCst)
            || self.is_retired()
    }

    fn is_retired(&self) -> bool {
        self.retired.load(Ordering::SeqCst)
    }

    /// Never connect again: cancels a running attempt and ends the reconnect
    /// loop.
    pub fn retire(&self) {
        self.retired.store(true, Ordering::SeqCst);
    }

    /// Disconnect after [`Self::retire`] and wait for a running scan to stop.
    pub async fn shutdown(&self) {
        self.disconnect().await;
        while self.searching.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(50)).await;
        }
    }

    pub(super) fn is_cancelled_for(&self, expected_gen: u64) -> bool {
        self.is_cancelled() || self.session_gen.load(Ordering::SeqCst) != expected_gen
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_rhost_connecting(&self) -> bool {
        self.connect_flight.try_lock().is_err()
    }

    pub fn start_background_tasks(&self) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let settings = mgr.ctx.get_settings();
            if mgr.driver_mode() == settings.monitors.mlm2pro.connection_mode
                && settings.launch_monitor.auto_start_launch_monitor
            {
                match settings.monitors.mlm2pro.connection_mode {
                    ConnectionMode::NativeWifi => mgr.discover_and_connect().await,
                    ConnectionMode::Usb => mgr.auto_connect_usb().await,
                    ConnectionMode::ThirdPartyBle => {}
                }
            }

            loop {
                let settings = mgr.ctx.get_settings();
                let interval = settings.launch_monitor.reconnect_interval.max(3);
                sleep(Duration::from_secs(interval)).await;
                if mgr.is_retired() {
                    break;
                }

                let settings = mgr.ctx.get_settings();
                if mgr.cleaning_up.load(Ordering::SeqCst) {
                    continue;
                }
                // A mode switch tears the previous session down before this
                // manager acts on the new settings; until the driver follows,
                // stay idle (see `Mlm2ProMonitor::set_mode`).
                if mgr.driver_mode() != settings.monitors.mlm2pro.connection_mode {
                    continue;
                }
                let mode = settings.monitors.mlm2pro.connection_mode;
                if !auto_reconnect_allowed(
                    mode,
                    settings.launch_monitor.auto_start_launch_monitor,
                    mgr.user_disconnected.load(Ordering::SeqCst),
                ) {
                    continue;
                }

                if mgr.any_transport_connected() {
                    continue;
                }

                match mode {
                    ConnectionMode::Usb => {
                        // No BLE in the loop: the link is the cable itself.
                        mgr.auto_connect_usb().await;
                    }
                    ConnectionMode::NativeWifi => {
                        let ble_connected = mgr.is_ble_connected().await;
                        if !ble_connected && !mgr.searching.load(Ordering::SeqCst) {
                            mgr.discover_and_connect().await;
                        }
                    }
                    ConnectionMode::ThirdPartyBle => {}
                }
            }
        });
    }

    async fn is_ble_connected(&self) -> bool {
        let p_opt = self.lock_session().peripheral.clone();
        if let Some(p) = p_opt {
            gatt_is_connected(&p).await
        } else {
            false
        }
    }

    pub async fn manual_connect(&self) {
        let setup_link = self.setup_link.swap(false, Ordering::SeqCst);
        self.connect_now(setup_link).await;
    }

    /// Scan for Wi-Fi networks before any is configured. Opens the Bluetooth
    /// link this needs, but goes no further: the next [`Self::manual_connect`]
    /// continues on it with the network the user chose.
    pub async fn scan_wifi_for_setup(&self) {
        if self.is_retired() || self.any_transport_connected() {
            return;
        }
        self.setup_link.store(true, Ordering::SeqCst);
        self.ctx.set_wifi_scanning(true);
        if !self.is_ble_connected().await {
            self.connect_now(false).await;
        }
        // No longer, if the user has cancelled or gone on meanwhile.
        if !self.is_choosing_wifi() {
            self.ctx.set_wifi_scanning(false);
            return;
        }
        if self.ble_link_snapshot().is_none() {
            self.ctx.set_wifi_scanning(false);
            self.ctx.show_snackbar(
                "Could not reach the MLM2PRO to scan. Turn it on and try again, or type the network name.",
                6,
            );
            return;
        }
        self.scan_wifi_networks().await;
    }

    /// Connect on user request. With `continue_link` an existing Bluetooth link
    /// is used instead of looking for the unit again.
    async fn connect_now(&self, continue_link: bool) {
        if self.is_retired() {
            return;
        }
        let my_gen = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.cleaning_up.store(false, Ordering::SeqCst);
        self.user_disconnected.store(false, Ordering::SeqCst);
        *self.stale_bond.lock().unwrap_or_else(|e| e.into_inner()) =
            crate::ble::StaleBondRetry::new();
        self.ctx.set_lm_status("LOOKING FOR DEVICE");

        let _lifecycle = self.lifecycle_lock.lock().await;
        // A search of the background loop is cancelled by the new generation.
        // Looking again before it has ended would do nothing at all.
        while self.searching.load(Ordering::SeqCst)
            && self.session_gen.load(Ordering::SeqCst) == my_gen
        {
            sleep(Duration::from_millis(50)).await;
            if !self.searching.load(Ordering::SeqCst) && self.any_transport_connected() {
                return; // It got through just before that.
            }
        }
        if self.session_gen.load(Ordering::SeqCst) != my_gen {
            return;
        }
        if continue_link && self.continue_setup_link(my_gen).await {
            return;
        }
        self.discover_and_connect().await;
    }

    /// Go on from the link of [`Self::scan_wifi_for_setup`]. Returns `false` if
    /// it is gone.
    async fn continue_setup_link(&self, session_gen: u64) -> bool {
        let Some(_search_guard) = SearchingGuard::try_acquire(&self.searching) else {
            return false;
        };
        let Some((p, chars, key)) = self.ble_link_snapshot() else {
            return false;
        };
        if !gatt_is_connected(&p).await {
            return false;
        }
        let dev_conn = self.read_dev_conn(&p, &chars, &key).await;
        self.open_data_plane(&p, &chars, key, dev_conn, session_gen)
            .await;
        true
    }

    pub async fn discover_and_connect(&self) {
        let Some(_search_guard) = SearchingGuard::try_acquire(&self.searching) else {
            return;
        };
        if self.is_cancelled() {
            return;
        }
        let my_gen = self.session_gen.load(Ordering::SeqCst);

        self.ctx.set_lm_status("LOOKING FOR DEVICES");
        self.ctx
            .logger
            .info("Native BLE: Looking for MLM2PRO devices...");

        *self
            .discovery_timeout_mac
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        if let Err(e) = self.discover_inner(my_gen).await {
            self.ctx
                .logger
                .error(format!("Native BLE: Discovery error: {e}"));
        }

        // One-shot stale-bond recovery: only after a discovery timeout.
        let timed_out_mac = self
            .discovery_timeout_mac
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mac) = timed_out_mac {
            let should_clear = self
                .stale_bond
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .should_clear("Service discovery timed out");
            if should_clear
                && !self.is_cancelled_for(my_gen)
                && !self.any_transport_connected()
            {
                crate::ble::clear_bluez_cache(&mac, &self.ctx.logger).await;
                if !self.is_cancelled_for(my_gen) {
                    self.ctx.set_lm_status("LOOKING FOR DEVICES");
                    if let Err(e) = self.discover_inner(my_gen).await {
                        self.ctx
                            .logger
                            .error(format!("Native BLE: Discovery error: {e}"));
                    }
                    let failed_again = self
                        .discovery_timeout_mac
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .is_some();
                    if failed_again {
                        self.ctx.logger.warn(crate::ble::STALE_BOND_HINT);
                    }
                }
            }
        }

        // A failed connect must not leave the banner on CONNECTING (the
        // background loop will not retry with auto-start off).
        let status = self.ctx.read_ui(|ui| ui.lm_status.clone());
        let ble_connected = self.is_ble_connected().await;
        // An MLM2PRO on the V3 firmware goes on with the driver's V3 engine:
        // still connecting, never a red NOT CONNECTED in between.
        if !self.v3_takeover.is_requested()
            && failed_connect_needs_disconnected(
                &status,
                self.any_transport_connected(),
                ble_connected,
                self.is_cancelled_for(my_gen),
            )
        {
            self.ctx.set_lm_status("NOT CONNECTED");
        }
    }

    /// `APICommand::StartCameraStream` (10009) — `{"CameraId": 0|RSCamera | 1|GSCamera}`.
    pub fn start_camera_stream(&self, camera_id: u8) {
        self.rdc.start_camera_stream(camera_id);
    }

    /// `APICommand::StopCameraStream` (10010) for one camera id.
    pub fn stop_camera_stream(&self, camera_id: u8) {
        self.rdc.stop_camera_stream(camera_id);
    }

    /// Stop both camera streams (window close / shutdown / disconnect).
    pub fn stop_all_camera_streams(&self) {
        self.rdc.stop_all_camera_streams();
    }

    pub fn arm_device(&self) {
        if self.rdc.is_connected() {
            self.rdc.arm();
        } else {
            self.rhost.arm();
        }
    }

    /// ARM asked for by the simulator; the RDC session decides whether the
    /// alignment gate allows it.
    pub fn auto_arm_device(&self) {
        if self.rdc.is_connected() {
            self.rdc.auto_arm();
        } else {
            self.ctx.clear_user_disarmed();
            self.rhost.arm();
        }
    }

    /// Restart the tilt stream of a session that is being aligned.
    pub fn arm_for_alignment(&self) {
        self.rdc.arm_for_alignment();
    }

    pub fn disarm_device(&self) {
        if self.rdc.is_connected() {
            self.rdc.disarm();
        } else {
            self.rhost.disarm();
        }
    }

    /// Round end, simulator gone or user Disconnect: withdraw queued, retried
    /// and post-shot re-arm intents. Only the FW 4.x RDC chain can re-arm by
    /// itself; the FW 3.x host and the third-party BLE path have no re-arm of
    /// their own, so there is nothing to withdraw there.
    pub fn cancel_pending_rearm(&self) {
        if self.rdc.is_connected() {
            self.rdc.cancel_pending_rearm();
        }
    }

    pub fn sync_player_info(&self, club: &str, handed: &str) {
        // FW 4.x RDC path: scrambled `SetSessionInfo` (10008) + `SetGolfClubType` (10021).
        if self.rdc.is_connected() {
            if !handed.is_empty() {
                let handedness = map_gspro_handed_to_mlm(handed);
                self.rdc.sync_session_info(
                    0, // SessionType: ST_Net
                    crate::launch_monitor::mlm2pro::rdc_zmq::DEFAULT_BAROMETER_HPA,
                    crate::launch_monitor::mlm2pro::rdc_zmq::DEFAULT_TEMPERATURE_C,
                    handedness,
                );
            }
            // The unit always hears a club: before any simulator said one it
            // is the driver (the map turns "" into "D"), and PT rides as the
            // driver too. Only the wire code changes; the app still treats PT
            // as the putter.
            self.rdc.sync_club_info(club);
            return;
        }
        // Legacy FW 3.x RHost path (4003 MLMSessionInfo / 4004 MLMClubInfo).
        if !self.rhost.is_connected() {
            return;
        }
        let settings = self.ctx.get_settings();
        if !handed.is_empty() {
            self.rhost
                .send_session_info(settings.monitors.mlm2pro.native_wifi.algo_mode, handed);
        }
        // Same rule as the RDC path above: an unknown club goes as the driver.
        self.rhost.send_club_info(club);
    }

    pub async fn resubscribe(&self) {
        let (p_opt, c_opt) = {
            let state = self.lock_session();
            (state.peripheral.clone(), state.chars.clone())
        };
        if let (Some(p), Some(chars)) = (p_opt, c_opt) {
            self.unsubscribe_native(&p, &chars).await;
            self.subscribe_native(&p, &chars).await;
            let session_seed = self.lock_session().session_seed;
            if let Some(key) = session_seed {
                if !self.any_transport_connected() && !self.direct_ap_selected() {
                    if let Some(ip) = self.read_client_ip(&p, &chars, &key).await {
                        let _ = self.handover_with_timeout(ip, key).await;
                    }
                }
            }
        }
    }

    pub async fn disconnect(&self) {
        let my_gen = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.cleaning_up.store(true, Ordering::SeqCst);
        self.provisioning_in_flight.store(false, Ordering::SeqCst);
        self.provision_gen.fetch_add(1, Ordering::SeqCst);
        self.scan_gen.fetch_add(1, Ordering::SeqCst);
        self.user_disconnected.store(true, Ordering::SeqCst);
        self.setup_link.store(false, Ordering::SeqCst);
        self.ctx.set_wifi_scanning(false);
        self.abort_inflight_handover();
        self.ctx.set_lm_status("DISCONNECTING...");

        // Kill every local ffmpeg RTSP decoder first so an active viewer on `:554`
        // cannot hold the MLM2PRO's Wi-Fi session LED solid blue during teardown.
        let killed = crate::video::kill_all_live_pumps();
        if killed > 0 {
            self.ctx.logger.info(format!(
                "Native BLE: disconnect - killed {killed} live RTSP decoder(s) first"
            ));
        }
        self.stop_all_camera_streams();
        self.rhost.disconnect();

        let _lifecycle = self.lifecycle_lock.lock().await;
        // Ordered RDC teardown budget (~21s worst case including Disarm + EndSession + POPOPO).
        self.rdc.disconnect_and_wait(Duration::from_secs(25)).await;

        if self.session_gen.load(Ordering::SeqCst) != my_gen {
            self.ctx
                .logger
                .warn("Native BLE: disconnect superseded by newer connect; preserving new session");
            return;
        }

        self.cleanup_ble_only().await;
        // A search in the middle of a connection attempt still writes its
        // status, and may have opened a link since.
        let deadline = tokio::time::Instant::now() + SEARCH_CANCEL_TIMEOUT;
        while self.searching.load(Ordering::SeqCst)
            && self.session_gen.load(Ordering::SeqCst) == my_gen
            && tokio::time::Instant::now() < deadline
        {
            sleep(Duration::from_millis(50)).await;
        }
        if self.session_gen.load(Ordering::SeqCst) == my_gen && self.ble_link_snapshot().is_some() {
            self.cleanup_ble_only().await;
        }

        if self.session_gen.load(Ordering::SeqCst) != my_gen {
            self.ctx.logger.warn(
                "Native BLE: disconnect superseded during BLE cleanup; preserving new session",
            );
            return;
        }

        self.restore_previous_wifi().await;
        if self.session_gen.load(Ordering::SeqCst) != my_gen {
            return;
        }

        self.ctx.set_direct_ap_status("");
        self.ctx.set_native_wifi_ip("");
        self.ctx.set_native_rhost_connected(false);
        self.ctx.set_lm_status("DISCONNECTED");
        self.cleaning_up.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_reconnect_respects_mode_autostart_and_user_disconnect() {
        use ConnectionMode::*;
        assert!(auto_reconnect_allowed(NativeWifi, true, false));
        assert!(!auto_reconnect_allowed(NativeWifi, true, true));
        assert!(!auto_reconnect_allowed(ThirdPartyBle, true, false));
        assert!(!auto_reconnect_allowed(NativeWifi, false, false));
        // USB is a data-plane mode like Native Wi-Fi: it auto-reconnects too.
        assert!(auto_reconnect_allowed(Usb, true, false));
        assert!(!auto_reconnect_allowed(Usb, true, true));
        assert!(!auto_reconnect_allowed(Usb, false, false));
    }

    #[test]
    fn failed_manual_connect_leaves_connecting_banner() {
        assert!(failed_connect_needs_disconnected(
            "CONNECTING: MLM2PRO",
            false,
            false,
            false
        ));
        assert!(failed_connect_needs_disconnected(
            "LOOKING FOR DEVICES",
            false,
            false,
            false
        ));
        // Connected, cancelled or a different failure text stay untouched.
        assert!(!failed_connect_needs_disconnected(
            "CONNECTING: X",
            false,
            true,
            false
        ));
        assert!(!failed_connect_needs_disconnected(
            "CONNECTING: X",
            true,
            false,
            false
        ));
        assert!(!failed_connect_needs_disconnected(
            "CONNECTING: X",
            false,
            false,
            true
        ));
        assert!(!failed_connect_needs_disconnected(
            "WI-FI CONNECTION FAILED",
            false,
            false,
            false
        ));
    }

    #[test]
    fn connected_serial_snapshot_releases_the_guard() {
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let mgr = NativeWifiManager::new(SharedContext::new(cmd_tx));
        mgr.lock_session().connected_serial = Some("M2P000000000".to_string());

        let serial = mgr.connected_serial_snapshot();
        assert_eq!(serial.as_deref(), Some("M2P000000000"));

        let guard = mgr.lock_session();
        assert_eq!(guard.connected_serial.as_deref(), Some("M2P000000000"));
    }

    #[tokio::test]
    async fn rhost_connecting_guard_deduplicates_concurrent_spawns() {
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let mgr = NativeWifiManager::new(SharedContext::new(cmd_tx));

        // Hold the single-flight mutex to simulate an in-flight connect.
        let held = mgr
            .connect_flight
            .clone()
            .try_lock_owned()
            .expect("initial single-flight lock must succeed");

        let mut tasks = Vec::new();
        for _ in 0..4 {
            let m = mgr.clone();
            tasks.push(tokio::spawn(async move {
                m.connect_rhost("127.0.0.1".to_string(), [0u8; 32]).await
            }));
        }
        for t in tasks {
            let connected = tokio::time::timeout(Duration::from_secs(5), t)
                .await
                .expect("deduplicated connect_rhost spawn must return immediately")
                .unwrap();
            assert!(!connected);
        }

        // Deduplicated spawns must not release the flight lock owned by the first connect.
        assert!(mgr.is_rhost_connecting());
        drop(held);
        assert!(!mgr.is_rhost_connecting());
    }

    #[tokio::test]
    async fn cancelled_rhost_connect_releases_the_single_flight_flag() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback listener");
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            if let Ok((_stream, _addr)) = listener.accept().await {
                // Hold the socket open without replying so ZMTP greeting read blocks.
                sleep(Duration::from_secs(30)).await;
            }
        });

        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let mgr = NativeWifiManager::new(SharedContext::new(cmd_tx));

        let mut fut = Box::pin(mgr.connect_rhost_on_port("127.0.0.1".to_string(), port, [0u8; 32]));
        let _ = tokio::time::timeout(Duration::from_millis(50), fut.as_mut()).await;
        assert!(
            mgr.is_rhost_connecting(),
            "the in-flight bring-up must own the single-flight lock"
        );

        drop(fut);
        assert!(
            !mgr.is_rhost_connecting(),
            "a cancelled connect_rhost must release the single-flight lock"
        );

        server.abort();
    }

    #[tokio::test]
    async fn superseded_disconnect_preserves_newer_session_status() {
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new(cmd_tx);
        let mgr = NativeWifiManager::new(ctx.clone());

        // Hold lifecycle_lock to simulate a disconnect waiting on teardown.
        let lifecycle = mgr.lifecycle_lock.clone().lock_owned().await;
        let mgr_disc = mgr.clone();
        let disc_task = tokio::spawn(async move {
            mgr_disc.disconnect().await;
        });

        // Wait until disconnect bumps session_gen and enters lifecycle wait.
        tokio::time::timeout(Duration::from_secs(2), async {
            while mgr.session_gen.load(Ordering::SeqCst) == 0 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("disconnect should advance session_gen");

        // Simulate a newer connect superseding the disconnect while it waits.
        mgr.session_gen.fetch_add(1, Ordering::SeqCst);
        mgr.cleaning_up.store(false, Ordering::SeqCst);
        mgr.user_disconnected.store(false, Ordering::SeqCst);
        ctx.set_lm_status("LOOKING FOR DEVICE");

        drop(lifecycle);
        tokio::time::timeout(Duration::from_secs(5), disc_task)
            .await
            .expect("disconnect task must finish")
            .unwrap();

        assert_eq!(ctx.snapshot().lm_status, "LOOKING FOR DEVICE");
        assert!(!mgr.user_disconnected.load(Ordering::SeqCst));
    }

    /// A cancelled search may still write its status: "DISCONNECTED" has to be
    /// the last word.
    #[tokio::test]
    async fn disconnect_settles_after_the_search_has_ended() {
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new(cmd_tx);
        let mgr = NativeWifiManager::new(ctx.clone());
        mgr.setup_link.store(true, Ordering::SeqCst);
        ctx.set_wifi_scanning(true);
        let search = SearchingGuard::try_acquire(&mgr.searching).unwrap();
        let mut disconnect = Box::pin(mgr.disconnect());
        tokio::time::timeout(Duration::from_millis(200), &mut disconnect)
            .await
            .expect_err("waits for the search");
        assert!(mgr.is_cancelled() && !mgr.is_choosing_wifi());
        ctx.set_lm_status("ATTEMPTING TO CONNECT: late");
        drop(search);
        tokio::time::timeout(Duration::from_secs(5), disconnect)
            .await
            .expect("finishes");
        let state = ctx.snapshot();
        assert_eq!(state.lm_status, "DISCONNECTED");
        use crate::launch_monitor::mlm2pro::Mlm2ProView;
        assert!(!state.mlm2pro().wifi_scanning);
        assert!(mgr.is_user_disconnected());
    }

    #[test]
    fn an_address_is_not_dialled_while_the_user_chooses_a_network() {
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let mgr = NativeWifiManager::new(SharedContext::new(cmd_tx));
        assert!(mgr.may_dial_reported_ip());
        mgr.setup_link.store(true, Ordering::SeqCst);
        assert!(!mgr.may_dial_reported_ip());
    }

    #[test]
    fn no_if_let_pins_a_mutex_guard_across_its_block() {
        let sources = [
            ("mod.rs", include_str!("mod.rs")),
            ("direct_ap.rs", include_str!("direct_ap.rs")),
            ("direct_wifi.rs", include_str!("direct_wifi.rs")),
            ("gatt.rs", include_str!("gatt.rs")),
            ("handshake.rs", include_str!("handshake.rs")),
            ("provisioning.rs", include_str!("provisioning.rs")),
            ("handover.rs", include_str!("handover.rs")),
            ("mdns.rs", include_str!("mdns.rs")),
            ("usb_link.rs", include_str!("usb_link.rs")),
        ];
        let mut offenders = Vec::new();
        for (file, content) in sources {
            for (idx, line) in content.lines().enumerate() {
                let trimmed = line.trim_start();
                if trimmed.starts_with("if let") && trimmed.contains(".lock().await") {
                    offenders.push(format!("  native_ble/{file}:{}: {trimmed}", idx + 1));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "`if let` holds a mutex guard across its block:\n{}",
            offenders.join("\n")
        );
    }
}
