use crate::ble::{
    format_bytes_dec, open_link_with, peripheral_name, write_characteristic_with_fallback,
    BleCentral, LinkSpec, Needed, ScanOptions, WriteOutcome,
};
use crate::launch_monitor::mlm::auto;
use crate::launch_monitor::mlm::gatt_table::THIRD_PARTY_OR_V3;
use crate::launch_monitor::mlm::self_arm::{SelfArmAction, SelfArmGuard, GIVE_UP_WARNING};
use crate::launch_monitor::mlm2pro::filter::{third_party_ble_filter, MLM2_SERVICE_UUID};
use crate::launch_monitor::mlm2pro::packets::{
    build_handshake_request, build_initial_parameters, bytes_to_upper_hex, scramble, unscramble,
    APP_SEED,
};
use crate::launch_monitor::mlm2pro::settings::BallType;
use crate::launch_monitor::mlm2pro::web_api::fetch_user_code;
use crate::launch_monitor::mlm2pro::ConnectionMode;
use crate::logger::{redact_value, LogLevel};
use crate::measurement::{parse_measurement_bytes, ParsedMeasurement};
use crate::open_connect::{
    unit_angle_provenance, unit_spin_provenance, BallData, ClubData, OpenConnectApiMessage,
    Provenance, ShotProvenance,
};
use crate::settings::RapsodoModel;
use crate::state::{BackendCommand, SharedContext};
use btleplug::api::{Characteristic, Peripheral as _};
use btleplug::platform::Peripheral;
use chrono::{DateTime, Local, Utc};
use futures::StreamExt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, Mutex as AsyncMutex};
use tokio::task::AbortHandle;
use tokio::time::{sleep, Duration};
use uuid::Uuid;

#[allow(dead_code)]
pub const SERVICE_UUID: Uuid = MLM2_SERVICE_UUID;
// The 3rd-party characteristics live in the shared MLM table.
pub use crate::launch_monitor::mlm::gatt_table::third_party::{
    COMMAND_UUID, CONFIGURE_UUID, EVENTS_UUID, HANDSHAKE_REQUEST_UUID, HEARTBEAT_UUID,
    MEASUREMENT_UUID, WRITE_RESPONSE_UUID,
};

const CMD_ARM: [u8; 7] = [0x01, 0x0D, 0x00, 0x01, 0x00, 0x00, 0x00];
const CMD_DISARM: [u8; 7] = [0x01, 0x0D, 0x00, 0x00, 0x00, 0x00, 0x00];

const BLE_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const BLE_DISCOVER_TIMEOUT: Duration = Duration::from_secs(15);
const BLE_GATT_TIMEOUT: Duration = Duration::from_secs(8);
/// Outer bound on one `open_link_with` call so a stalled manual connect fails
/// fast with a clear error instead of hanging past the caller's timeout.
const OPEN_LINK_TIMEOUT: Duration =
    Duration::from_secs(BLE_CONNECT_TIMEOUT.as_secs() + BLE_DISCOVER_TIMEOUT.as_secs());
/// How long one scan looks for a unit.
const SCAN_WINDOW: Duration = Duration::from_secs(12);

/// Whether a ThirdPartyBle connect error should trigger the one-shot BlueZ
/// cache clear and retry (service discovery timeout or failure).
fn should_recover_discovery_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    crate::ble::is_service_discovery_timeout(error)
        || lower.contains("service discovery failed")
        || lower.contains("connect/discovery timed out")
}

/// Connect and discover: done once the 3rd-party handshake pair is known,
/// or a V3 set (an MLM2PRO on the V3 firmware, handed to the V3 engine).
const LINK_SPEC: LinkSpec<'static> = LinkSpec {
    needed: Needed::AnyOf(&THIRD_PARTY_OR_V3),
    connect_timeout: BLE_CONNECT_TIMEOUT,
    discover_timeout: BLE_DISCOVER_TIMEOUT,
};
const HEARTBEAT_WATCHDOG_SECS: u64 = 120;

/// Bound on queued WRITE_RESPONSE notifications awaiting the sequential
/// handler worker.
///
/// Parity rationale (DEF-05): the baseline spawned an unbounded task per
/// WRITE_RESPONSE (never dropped, but floodable); the BLE stack itself delivers
/// every response per characteristic with no app-level queue. A 64-deep sequential queue (matching the OpenConnect writer bound)
/// plus a non-blocking handshake branch (detached below) keeps bursts intact while
/// preserving the hardening goal: the notification loop never blocks and
/// memory stays bounded. Overflow is always logged, never silent.
const WRITE_RESPONSE_QUEUE_CAPACITY: usize = 64;

/// Sentinel value of [`BluetoothManager::handshake_inflight_gen`] meaning "no handshake
/// task in flight". Connection generations are small monotonic counters
/// (`fetch_add(1) + 1`), so `u64::MAX` can never collide with a real one.
const HANDSHAKE_SLOT_IDLE: u64 = u64::MAX;

/// Status line and log entry for a refused handshake. The unit gives one reason
/// for all: an expired authorization, and, as seen on FW 4.1.19, a USB cable to a
/// computer, with which it accepted nobody until it was unplugged.
fn refusal_text(usb_connected: bool) -> (&'static str, &'static str) {
    if usb_connected {
        (
            "UNPLUG THE USB CABLE TO USE BLUETOOTH",
            "The MLM2PRO refused the connection. It is connected by USB, which can block \
             Bluetooth: unplug the cable and connect again",
        )
    } else {
        (
            "3RD PARTY TOKEN EXPIRED, REFRESH IN RAPSODO APP",
            "The MLM2PRO refused the connection. Refresh the 3rd party authorization in the \
             Rapsodo app, and unplug its USB cable if there is one, then connect again",
        )
    }
}

struct FlagGuard(Arc<AtomicBool>);

impl FlagGuard {
    fn new(flag: &Arc<AtomicBool>) -> Self {
        Self(Arc::clone(flag))
    }
}

impl Drop for FlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct CounterGuard(Arc<AtomicUsize>);

impl CounterGuard {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(counter))
    }
}

impl Drop for CounterGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// DEF-05: RAII guard releasing the per-generation handshake slot on drop. The
/// detached handshake task holds one, so an abort or panic mid-task can never leave
/// that generation's slot permanently claimed — the slot is released on the
/// unwind path exactly like on normal exit (via
/// [`BluetoothManager::release_handshake_slot`], whose CAS still protects a newer
/// generation's takeover from being clobbered).
struct HandshakeSlotGuard {
    mgr: BluetoothManager,
    conn_gen: u64,
}

impl HandshakeSlotGuard {
    fn new(mgr: &BluetoothManager, conn_gen: u64) -> Self {
        Self {
            mgr: mgr.clone(),
            conn_gen,
        }
    }
}

impl Drop for HandshakeSlotGuard {
    fn drop(&mut self) {
        self.mgr.release_handshake_slot(self.conn_gen);
    }
}

#[derive(Clone)]
struct DeviceChars {
    handshake_request: Option<Characteristic>,
    command: Option<Characteristic>,
    configure: Option<Characteristic>,
    events: Option<Characteristic>,
    heartbeat: Option<Characteristic>,
    measurement: Option<Characteristic>,
    write_response: Option<Characteristic>,
}

#[derive(Clone)]
pub struct BluetoothManager {
    ctx: SharedContext,
    /// The adapter cache this driver shares with the other BLE transports.
    central: Arc<BleCentral>,
    peripheral: Arc<AsyncMutex<Option<Peripheral>>>,
    chars: Arc<AsyncMutex<Option<DeviceChars>>>,
    lifecycle_lock: Arc<AsyncMutex<()>>,
    arm_lock: Arc<AsyncMutex<()>>,
    connection_gen: Arc<AtomicU64>,
    /// DEF-05: connection generation whose detached handshake task is currently in
    /// flight (`HANDSHAKE_SLOT_IDLE` when none). Deduplicates repeated type-2
    /// WRITE_RESPONSEs so they cannot race concurrent `fetch_user_code`
    /// calls / interleaved CONFIG writes on the same generation.
    handshake_inflight_gen: Arc<AtomicU64>,
    notif_abort: Arc<std::sync::Mutex<Option<AbortHandle>>>,
    heartbeat_abort: Arc<std::sync::Mutex<Option<AbortHandle>>>,
    searching: Arc<AtomicBool>,
    /// Set by a disconnect the user asked for and cleared only by the next
    /// explicit connect: until then nothing connects by itself.
    user_disconnected: Arc<AtomicBool>,
    /// Raised by every [`Self::disconnect`]. A search started before it
    /// ([`Self::search_gen`]) is cancelled, even if the user has clicked
    /// Connect again by the time it notices.
    cancel_gen: Arc<AtomicU64>,
    /// [`Self::cancel_gen`] when the running search started.
    search_gen: Arc<AtomicU64>,
    cleaning_up: Arc<AtomicUsize>,
    /// Set by [`Self::retire`], never cleared.
    retired: Arc<AtomicBool>,
    setting_up: Arc<AtomicBool>,
    is_armed: Arc<AtomicBool>,
    /// A shot is processing: EVENT 0 (shot happened) or 1 (processing) has
    /// arrived and the unit has not answered EVENT 2 (ready for the next
    /// shot) yet. The FW 4.x BLE unit tells nothing about the ball.
    shot_processing: Arc<AtomicBool>,
    /// The handshake and CONFIG were accepted on this link: the session is
    /// usable. The bare "CONNECTED" status also shows before that, so the
    /// status text cannot tell.
    session_ready: Arc<AtomicBool>,
    /// An ARM/DISARM was written and the unit has not answered it yet. The
    /// unit also sends EVENT 5/0 on its own about every 10 s (a periodic
    /// state report seen with no ARM sent), so only an event that arrives
    /// while this is set counts as the unit's confirmation.
    arm_ack_pending: Arc<AtomicBool>,
    /// The unit on this link runs FW 6 (the V3 characteristics and no V2
    /// native pair, `auto::is_v3_only`): it arms itself at the CONFIG accept
    /// and its 5/0 is a real arm. FW 4.x sends a periodic 5/0 unarmed, so
    /// nothing below applies to it.
    fw6_unit: Arc<AtomicBool>,
    /// A user/simulator ARM was written on this link and not disarmed since:
    /// armed is wanted, so a unit that is armed is left alone.
    arm_wanted: Arc<AtomicBool>,
    /// Rate limit for disarming a FW 6 unit that arms itself.
    self_arm: Arc<std::sync::Mutex<SelfArmGuard>>,
    /// Disarms sent because the unit armed itself (tests read it).
    self_disarms: Arc<AtomicUsize>,
    connection_attempts: Arc<AtomicU8>,
    epoch: Instant,
    last_heartbeat_ms: Arc<AtomicU64>,
    heartbeat_running: Arc<AtomicBool>,
    /// The mode the driver is in. Differs from the settings while a switch tears
    /// the Native Wi-Fi session down; the background loop waits for that.
    driver_mode: Arc<std::sync::Mutex<ConnectionMode>>,
    /// Raised for an MLM2PRO on the V3 firmware: the driver runs its V3
    /// engine for it ([`mlm::v3::takeover`](crate::launch_monitor::mlm::v3::takeover)).
    v3_takeover: Arc<crate::launch_monitor::mlm::v3::V3Takeover>,
    /// MAC of the unit whose last connect failed with a service discovery
    /// timeout or failure, cleared at the start of each [`Self::discover_and_connect`].
    discovery_timeout_mac: Arc<std::sync::Mutex<Option<String>>>,
    /// Tracks one-shot stale-BlueZ-cache recovery across discovery retries.
    stale_bond: Arc<std::sync::Mutex<crate::ble::StaleBondRetry>>,
}

impl BluetoothManager {
    pub fn new(ctx: SharedContext) -> Self {
        let driver_mode = ctx.get_settings().monitors.mlm2pro.connection_mode;
        Self {
            ctx,
            central: BleCentral::shared(),
            peripheral: Arc::new(AsyncMutex::new(None)),
            chars: Arc::new(AsyncMutex::new(None)),
            lifecycle_lock: Arc::new(AsyncMutex::new(())),
            arm_lock: Arc::new(AsyncMutex::new(())),
            connection_gen: Arc::new(AtomicU64::new(0)),
            handshake_inflight_gen: Arc::new(AtomicU64::new(HANDSHAKE_SLOT_IDLE)),
            notif_abort: Arc::new(std::sync::Mutex::new(None)),
            heartbeat_abort: Arc::new(std::sync::Mutex::new(None)),
            searching: Arc::new(AtomicBool::new(false)),
            user_disconnected: Arc::new(AtomicBool::new(false)),
            cancel_gen: Arc::new(AtomicU64::new(0)),
            search_gen: Arc::new(AtomicU64::new(0)),
            cleaning_up: Arc::new(AtomicUsize::new(0)),
            retired: Arc::new(AtomicBool::new(false)),
            setting_up: Arc::new(AtomicBool::new(false)),
            is_armed: Arc::new(AtomicBool::new(false)),
            shot_processing: Arc::new(AtomicBool::new(false)),
            session_ready: Arc::new(AtomicBool::new(false)),
            arm_ack_pending: Arc::new(AtomicBool::new(false)),
            fw6_unit: Arc::new(AtomicBool::new(false)),
            arm_wanted: Arc::new(AtomicBool::new(false)),
            self_arm: Arc::new(std::sync::Mutex::new(SelfArmGuard::default())),
            self_disarms: Arc::new(AtomicUsize::new(0)),
            connection_attempts: Arc::new(AtomicU8::new(0)),
            epoch: Instant::now(),
            last_heartbeat_ms: Arc::new(AtomicU64::new(0)),
            heartbeat_running: Arc::new(AtomicBool::new(false)),
            driver_mode: Arc::new(std::sync::Mutex::new(driver_mode)),
            v3_takeover: Arc::default(),
            discovery_timeout_mac: Arc::new(std::sync::Mutex::new(None)),
            stale_bond: Arc::new(std::sync::Mutex::new(crate::ble::StaleBondRetry::new())),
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

    /// Follow the driver's mode switch, see [`Self::driver_mode`].
    pub fn set_driver_mode(&self, mode: ConnectionMode) {
        *self.driver_mode.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    }

    /// This manager's turn, according to the settings and the driver.
    fn is_selected(&self, saved: ConnectionMode) -> bool {
        let driven = *self.driver_mode.lock().unwrap_or_else(|e| e.into_inner());
        saved == ConnectionMode::ThirdPartyBle && driven == saved
    }

    fn is_cleaning_up(&self) -> bool {
        self.cleaning_up.load(Ordering::SeqCst) > 0 || self.is_retired()
    }

    fn is_retired(&self) -> bool {
        self.retired.load(Ordering::SeqCst)
    }

    /// Whether the running search has to stop.
    fn search_cancelled(&self) -> bool {
        self.is_cleaning_up()
            || self.user_disconnected.load(Ordering::SeqCst)
            || self.search_gen.load(Ordering::SeqCst) != self.cancel_gen.load(Ordering::SeqCst)
    }

    /// Completes once [`Self::search_cancelled`].
    async fn until_search_cancelled(&self) {
        while !self.search_cancelled() {
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// Whether the background loop has to leave the device alone. The driver
    /// carries this over when it switches the mode.
    pub fn set_user_disconnected(&self, disconnected: bool) {
        self.user_disconnected.store(disconnected, Ordering::SeqCst);
    }

    /// Whether the background loop may connect.
    pub(super) fn may_auto_connect(&self, auto_start: bool) -> bool {
        auto_start
            && !self.user_disconnected.load(Ordering::SeqCst)
            && !self.searching.load(Ordering::SeqCst)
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

    /// DEF-05: true while `conn_gen` is still the manager's current connection
    /// generation. Every state/status/settings/snackbar/GATT-write mutation in
    /// [`Self::handle_handshake_write_response`] is gated on this, so a stale
    /// detached handshake task can never clobber a newer connection's state.
    fn is_current_gen(&self, conn_gen: u64) -> bool {
        self.connection_gen.load(Ordering::SeqCst) == conn_gen
    }

    /// DEF-05: atomically claim the per-generation handshake slot for `conn_gen`.
    ///
    /// Returns `false` (caller skips the duplicate cleanly) when an handshake task
    /// is already in flight for the SAME generation, or when a NEWER generation
    /// owns the slot (this response is stale and must not run). A newer
    /// generation may take the slot over from an older stale task.
    fn claim_handshake_slot(&self, conn_gen: u64) -> bool {
        loop {
            let current = self.handshake_inflight_gen.load(Ordering::SeqCst);
            if current == conn_gen {
                return false;
            }
            if current != HANDSHAKE_SLOT_IDLE && current > conn_gen {
                return false;
            }
            if self
                .handshake_inflight_gen
                .compare_exchange(current, conn_gen, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return true;
            }
        }
    }

    /// DEF-05: release the handshake slot, but only if it still belongs to
    /// `conn_gen` (a newer generation may have taken it over meanwhile).
    /// Called by [`HandshakeSlotGuard::drop`] when the detached handshake task exits —
    /// normally, by abort, or by panic unwind.
    fn release_handshake_slot(&self, conn_gen: u64) {
        let _ = self.handshake_inflight_gen.compare_exchange(
            conn_gen,
            HANDSHAKE_SLOT_IDLE,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }

    fn now_mono_ms(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn abort_connection_tasks(&self) {
        if let Some(h) = self
            .notif_abort
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            h.abort();
        }
        if let Some(h) = self
            .heartbeat_abort
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            h.abort();
        }
        self.heartbeat_running.store(false, Ordering::SeqCst);
    }

    pub fn start_background_tasks(&self) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let settings = mgr.ctx.get_settings();
            if mgr.is_selected(settings.monitors.mlm2pro.connection_mode)
                && mgr.may_auto_connect(settings.launch_monitor.auto_start_launch_monitor)
            {
                mgr.discover_and_connect().await;
            }

            // Periodic reconnect / RSSI watcher
            loop {
                let interval = mgr
                    .ctx
                    .get_settings()
                    .launch_monitor
                    .reconnect_interval
                    .max(3);
                sleep(Duration::from_secs(interval)).await;
                if mgr.is_retired() {
                    break;
                }

                let current = mgr.ctx.get_settings();
                if !mgr.is_selected(current.monitors.mlm2pro.connection_mode) {
                    continue;
                }
                if mgr.is_cleaning_up() {
                    continue;
                }
                let auto_start = current.launch_monitor.auto_start_launch_monitor;
                let connected = mgr.is_connected().await;
                if connected {
                    mgr.refresh_rssi().await;
                } else if mgr.may_auto_connect(auto_start) {
                    mgr.discover_and_connect().await;
                }
            }
        });
    }

    pub async fn is_connected(&self) -> bool {
        let p_opt = self.peripheral.lock().await.clone();
        if let Some(p) = p_opt {
            tokio::time::timeout(BLE_GATT_TIMEOUT, p.is_connected())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or(false)
        } else {
            false
        }
    }

    async fn refresh_rssi(&self) {
        let p_opt = self.peripheral.lock().await.clone();
        if let Some(p) = p_opt {
            if let Ok(Ok(Some(props))) =
                tokio::time::timeout(BLE_GATT_TIMEOUT, p.properties()).await
            {
                if let Some(rssi) = props.rssi {
                    self.ctx.set_lm_rssi(rssi);
                }
            }
        }
    }

    pub async fn manual_connect(&self) {
        // Before the first wait, so that a later disconnect wins.
        self.user_disconnected.store(false, Ordering::SeqCst);
        let my_gen = self.cancel_gen.load(Ordering::SeqCst);
        let superseded = || self.is_retired() || self.cancel_gen.load(Ordering::SeqCst) != my_gen;
        // Wait for any in-flight disconnect to finish before starting discovery.
        {
            let _lifecycle = self.lifecycle_lock.lock().await;
        }
        // The search it cancelled may need a moment to end. One that is still
        // wanted goes on, and serves this request as well.
        while self.searching.load(Ordering::SeqCst)
            && self.search_gen.load(Ordering::SeqCst) != my_gen
            && !superseded()
        {
            sleep(Duration::from_millis(50)).await;
        }
        if superseded() {
            return;
        }
        self.connection_attempts.store(0, Ordering::SeqCst);
        *self.stale_bond.lock().unwrap_or_else(|e| e.into_inner()) =
            crate::ble::StaleBondRetry::new();
        self.ctx.set_lm_status("LOOKING FOR DEVICE");
        self.discover_and_connect().await;
    }

    pub async fn discover_and_connect(&self) {
        if self.searching.swap(true, Ordering::SeqCst) {
            return;
        }
        let _searching_guard = FlagGuard::new(&self.searching);
        let cancel_gen = self.cancel_gen.load(Ordering::SeqCst);
        self.search_gen.store(cancel_gen, Ordering::SeqCst);
        if self.search_cancelled() {
            return;
        }

        self.ctx.set_lm_status("LOOKING FOR DEVICES");
        self.ctx.logger.info("Bluetooth: Looking for devices");

        *self
            .discovery_timeout_mac
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        if let Err(e) = self.discover_inner().await {
            self.ctx
                .logger
                .error(format!("Error during device discovery: {e}"));
        }

        // One-shot stale-BlueZ-cache recovery after a discovery timeout or
        // failure (Linux only; clear_bluez_cache is a no-op elsewhere).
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
            if should_clear && !self.search_cancelled() && !self.is_connected().await {
                crate::ble::clear_bluez_cache(&mac, &self.ctx.logger).await;
                if !self.search_cancelled() {
                    self.ctx.set_lm_status("LOOKING FOR DEVICES");
                    if let Err(e) = self.discover_inner().await {
                        self.ctx
                            .logger
                            .error(format!("Error during device discovery: {e}"));
                    }
                    let failed_again = self
                        .discovery_timeout_mac
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .is_some();
                    if failed_again {
                        self.ctx.logger.warn(crate::ble::STALE_BOND_HINT);
                        self.ctx.set_lm_status("NOT CONNECTED");
                    }
                }
            }
        }
    }

    async fn discover_inner(&self) -> anyhow::Result<()> {
        let filter = third_party_ble_filter(&self.ctx.get_settings().monitors.mlm2pro);
        // MLM Auto: the other model is detected and remembered, never
        // handshaked. The sightings track what the scan saw, by name.
        let auto_scan = self.ctx.get_settings().monitors.rapsodo_model == RapsodoModel::Auto;
        let mut sightings = auto::Sightings::default();

        // 1. Check already-known/paired peripherals first
        // (a `BlueZ*` GAP name alone never short-circuits the scan; see `MatchStrength`).
        let Some(known) = self.central.known_devices(&filter).await? else {
            self.ctx
                .logger
                .error("Bluetooth adapter not found on this machine.");
            self.ctx.set_lm_status("NO BLUETOOTH ADAPTER");
            return Ok(());
        };
        for (strength, p) in known {
            if self.search_cancelled() {
                return Ok(());
            }
            if !strength.is_confident() {
                continue;
            }
            let name = peripheral_name(&p).await;
            self.ctx.logger.info(format!(
                "Bluetooth: Found known device: {}",
                crate::launch_monitor::mlm::v3::trace::mask_serial_names(&name)
            ));
            if auto_scan && auto::screen_known(&self.ctx, &p, &name, RapsodoModel::Mlm2Pro).await {
                continue;
            }
            if self.connect_and_setup(p).await {
                return Ok(());
            }
            if self
                .discovery_timeout_mac
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
            {
                return Ok(());
            }
        }

        // 2. Scan with unfiltered ScanFilter for max cross-platform compatibility
        self.ctx.logger.debug("Bluetooth: Scanning for devices...");
        // Every advertisement, not only the ones this driver's filter
        // accepts: the other family's name may not match it ("M2X..." has
        // no "MLM2" prefix), and Auto decides on both families' sightings.
        // Only MLM names are recorded. Listed devices without a signal count
        // too, as they always have for this driver.
        let mut observe_any = |props: &btleplug::api::PeripheralProperties| {
            if auto_scan {
                sightings.offer(props.local_name.as_deref().unwrap_or(""), props.rssi);
            }
        };
        let mut options = ScanOptions {
            observe_any: Some(&mut observe_any),
            require_in_range: false,
            ..ScanOptions::default()
        };
        let best = self
            .central
            .find_device_with(
                &filter,
                SCAN_WINDOW,
                || self.search_cancelled(),
                &mut options,
            )
            .await?;

        if self.search_cancelled() {
            return Ok(());
        }

        if let Some(found) = best {
            let p = found.peripheral;
            let strength = found.strength;
            let name = peripheral_name(&p).await;
            if let Some(rssi) = found.properties.rssi {
                self.ctx.set_lm_rssi(rssi);
            }
            self.ctx.logger.info(format!(
                "Bluetooth: Found device: {} ({strength:?})",
                crate::launch_monitor::mlm::v3::trace::mask_serial_names(&name)
            ));
            if auto_scan
                && auto::screen_best(&self.ctx, &p, &name, &sightings, RapsodoModel::Mlm2Pro).await
            {
                return Ok(());
            }
            let _ = self.connect_and_setup(p).await;
        } else {
            self.ctx
                .logger
                .info("Bluetooth: No matching MLM2PRO device found.");
        }

        Ok(())
    }

    async fn connect_and_setup(&self, p: Peripheral) -> bool {
        let attempts = self.connection_attempts.fetch_add(1, Ordering::SeqCst) + 1;
        if attempts > 5 {
            self.ctx
                .logger
                .error("Bluetooth Manager: Failed to connect after 5 attempts.");
            self.ctx.set_lm_status("NOT CONNECTED");
            self.tear_down_link().await;
            self.connection_attempts.store(0, Ordering::SeqCst);
            return false;
        }

        let _lifecycle = self.lifecycle_lock.lock().await;
        if self.search_cancelled() {
            return false;
        }

        self.setting_up.store(true, Ordering::SeqCst);
        let _setting_up_guard = FlagGuard::new(&self.setting_up);

        // Invalidate any prior connection generation and stop old tasks before connecting.
        let conn_gen = self.connection_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.abort_connection_tasks();
        let prev_p = self.peripheral.lock().await.take();
        *self.chars.lock().await = None;
        self.is_armed.store(false, Ordering::SeqCst);
        self.clear_session_flags();
        if let Some(old_p) = prev_p {
            crate::ble::close_link_within(&old_p, BLE_GATT_TIMEOUT).await;
        }

        let name = peripheral_name(&p).await;
        self.ctx.set_lm_status(format!(
            "CONNECTING: {}",
            crate::launch_monitor::mlm::v3::trace::mask_serial_names(&name)
        ));
        self.ctx.logger.info(format!(
            "Attempting to connect to {}",
            crate::launch_monitor::mlm::v3::trace::mask_serial_names(&name)
        ));

        let code_expire = self
            .ctx
            .get_settings()
            .monitors
            .mlm2pro
            .web_api
            .web_api_expire_date;
        if code_expire > 0 && code_expire < Utc::now().timestamp() {
            self.ctx
                .set_lm_status("SEARCHING, 3RD PARTY TOKEN MAY HAVE EXPIRED");
            self.ctx.logger.warn(
                "The saved 3rd party token has expired. If connecting fails, refresh it in the Rapsodo app.",
            );
        }

        // The shared connect-and-discover; a failure closes the link. Bounded
        // so a stalled manual connect fails fast instead of hanging silently.
        let opened = tokio::select! {
            result = tokio::time::timeout(
                OPEN_LINK_TIMEOUT,
                open_link_with(&p, &LINK_SPEC, &self.ctx.logger),
            ) => match result {
                Ok(inner) => inner,
                Err(_) => {
                    crate::ble::close_link(&p).await;
                    Err(anyhow::anyhow!(
                        "BLE connect/discovery timed out after {}s",
                        OPEN_LINK_TIMEOUT.as_secs()
                    ))
                }
            },
            () = self.until_search_cancelled() => {
                self.drop_cancelled_link(&p).await;
                return false;
            }
        };
        if let Err(e) = opened {
            let e = format!("{e:#}");
            self.ctx.logger.error(format!(
                "Error connecting to device {}: {e}",
                crate::launch_monitor::mlm::v3::trace::mask_serial_names(&name)
            ));
            if should_recover_discovery_error(&e) {
                *self
                    .discovery_timeout_mac
                    .lock()
                    .unwrap_or_else(|x| x.into_inner()) = Some(p.address().to_string());
            }
            self.ctx.set_lm_status("NOT CONNECTED");
            return false;
        }
        *self.stale_bond.lock().unwrap_or_else(|e| e.into_inner()) =
            crate::ble::StaleBondRetry::new();
        self.ctx.set_lm_status("SETTING UP CONNECTION");

        if self.search_cancelled() {
            self.drop_cancelled_link(&p).await;
            return false;
        }

        let chars = extract_characteristics(&p);
        let missing = third_party_ble_filter(&self.ctx.get_settings().monitors.mlm2pro)
            .missing_characteristics(p.characteristics().into_iter().map(|c| c.uuid));
        if !missing.is_empty() {
            self.ctx.logger.debug(format!(
                "Bluetooth: characteristics not offered by the device: {missing:?}"
            ));
        }
        if chars.write_response.is_none() || chars.handshake_request.is_none() {
            // An MLM2PRO on the V3 firmware: nothing was written; this
            // driver runs its V3 engine for it.
            let discovered: Vec<_> = p.characteristics().into_iter().map(|c| c.uuid).collect();
            if crate::launch_monitor::mlm::v3::adopt_v3_unit(
                &self.ctx,
                &discovered,
                &self.v3_takeover,
            ) {
                crate::ble::close_link_within(&p, BLE_GATT_TIMEOUT).await;
                return true;
            }
            self.ctx
                .logger
                .error("Required MLM2PRO GATT characteristics not found on device.");
            crate::ble::close_link_within(&p, BLE_GATT_TIMEOUT).await;
            self.ctx.set_lm_status("NOT CONNECTED");
            return false;
        }

        // FW 6 identity on this link: V3 characteristics next to the 3rd-party
        // ones, no V2 native pair (the same test as the V3 takeover above).
        let fw6 = crate::launch_monitor::mlm::auto::is_v3_only(
            &p.characteristics()
                .into_iter()
                .map(|c| c.uuid)
                .collect::<Vec<_>>(),
        );
        self.fw6_unit.store(fw6, Ordering::SeqCst);
        if fw6 {
            self.ctx.logger.info(
                "BluetoothManager: FW 6 unit (V3 characteristics): it arms itself; disarmed stays wanted until ARM",
            );
        }

        *self.peripheral.lock().await = Some(p.clone());
        *self.chars.lock().await = Some(chars.clone());

        if !self.subscribe_all(&p, &chars).await {
            self.ctx.set_lm_status("NOT CONNECTED");
            self.ctx
                .logger
                .error("Failed to setup device subscriptions.");
            crate::ble::close_link_within(&p, BLE_GATT_TIMEOUT).await;
            *self.peripheral.lock().await = None;
            *self.chars.lock().await = None;
            return false;
        }

        self.ctx.set_lm_status("CONNECTED");
        self.ctx
            .logger
            .info("CONNECTED to device. sending handshake");
        self.connection_attempts.store(0, Ordering::SeqCst);

        self.last_heartbeat_ms
            .store(self.now_mono_ms(), Ordering::SeqCst);
        self.spawn_notification_loop(p.clone(), conn_gen);

        let handshake_bytes = build_handshake_request(&APP_SEED);
        self.ctx.logger.debug(format!(
            "### DEVICE: HANDSHAKE Request ({}B, redacted)",
            handshake_bytes.len()
        ));
        *self.stale_bond.lock().unwrap_or_else(|e| e.into_inner()) =
            crate::ble::StaleBondRetry::new();
        self.ctx.set_lm_status("SETTING UP CONNECTION");

        let handshake_ok = if let Some(handshake_char) = &chars.handshake_request {
            self.write_characteristic(&p, handshake_char, &handshake_bytes)
                .await
                .is_ok()
        } else {
            false
        };

        if !handshake_ok {
            self.ctx.logger.error("Failed to send handshake request.");
            self.connection_gen.fetch_add(1, Ordering::SeqCst);
            self.abort_connection_tasks();
            *self.peripheral.lock().await = None;
            *self.chars.lock().await = None;
            crate::ble::close_link_within(&p, BLE_GATT_TIMEOUT).await;
            self.ctx.set_lm_status("NOT CONNECTED");
            return false;
        }

        self.ctx.logger.debug("Handshake request sent.");
        self.start_heartbeat(conn_gen);
        true
    }

    /// The user disconnected while `p` was still being connected.
    async fn drop_cancelled_link(&self, p: &Peripheral) {
        self.ctx
            .logger
            .info("Bluetooth: connection attempt cancelled by a disconnect");
        crate::ble::close_link_within(p, BLE_GATT_TIMEOUT).await;
    }

    async fn subscribe_all(&self, p: &Peripheral, chars: &DeviceChars) -> bool {
        let notify_list = [
            ("Events", &chars.events),
            ("Heartbeat", &chars.heartbeat),
            ("Measurement", &chars.measurement),
            ("WriteResponse", &chars.write_response),
        ];

        for (label, c_opt) in notify_list {
            let Some(c) = c_opt else {
                self.ctx
                    .logger
                    .error(format!("Characteristic missing for {label}"));
                return false;
            };
            match tokio::time::timeout(BLE_GATT_TIMEOUT, p.subscribe(c)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    self.ctx
                        .logger
                        .error(format!("Failed to subscribe to {label} ({}): {e}", c.uuid));
                    return false;
                }
                Err(_) => {
                    self.ctx
                        .logger
                        .error(format!("Timed out subscribing to {label} ({})", c.uuid));
                    return false;
                }
            }
            self.ctx.logger.debug(format!(
                "Subscribed to notifications for characteristic {}",
                c.uuid
            ));
        }
        true
    }

    pub async fn resubscribe(&self) {
        let _lifecycle = self.lifecycle_lock.lock().await;
        let p_opt = self.peripheral.lock().await.clone();
        let c_opt = self.chars.lock().await.clone();
        let (Some(p), Some(chars)) = (p_opt, c_opt) else {
            return;
        };
        let was_ready = self.session_ready.swap(false, Ordering::SeqCst);
        self.ctx.set_lm_status("CONNECTED, NOT READY");
        self.unsubscribe_all(&p, &chars).await;
        if self.subscribe_all(&p, &chars).await {
            self.session_ready.store(was_ready, Ordering::SeqCst);
            self.ctx.set_lm_status("CONNECTED");
        }
    }

    async fn unsubscribe_all(&self, p: &Peripheral, chars: &DeviceChars) {
        for c in [
            &chars.events,
            &chars.heartbeat,
            &chars.measurement,
            &chars.write_response,
        ]
        .into_iter()
        .flatten()
        {
            let _ = tokio::time::timeout(BLE_GATT_TIMEOUT, p.unsubscribe(c)).await;
        }
        self.ctx
            .logger
            .debug("Successfully unsubscribed from all notifications.");
    }

    fn spawn_notification_loop(&self, p: Peripheral, conn_gen: u64) {
        if let Some(prev) = self
            .notif_abort
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            prev.abort();
        }
        let mgr = self.clone();
        let handle = tokio::spawn(async move {
            let mut stream = match tokio::time::timeout(BLE_GATT_TIMEOUT, p.notifications()).await {
                Ok(Ok(stream)) => stream,
                Ok(Err(e)) => {
                    mgr.ctx
                        .logger
                        .error(format!("Failed to open BLE notification stream: {e}"));
                    return;
                }
                Err(_) => {
                    mgr.ctx
                        .logger
                        .error("Timed out opening BLE notification stream.");
                    return;
                }
            };

            let (wr_tx, mut wr_rx) = mpsc::channel::<Vec<u8>>(WRITE_RESPONSE_QUEUE_CAPACITY);
            let wr_mgr = mgr.clone();
            tokio::spawn(async move {
                while let Some(data) = wr_rx.recv().await {
                    if wr_mgr.connection_gen.load(Ordering::SeqCst) != conn_gen {
                        break;
                    }
                    wr_mgr.handle_write_response(&data, conn_gen).await;
                }
            });

            while let Some(notif) = stream.next().await {
                if mgr.connection_gen.load(Ordering::SeqCst) != conn_gen {
                    break;
                }
                mgr.last_heartbeat_ms
                    .store(mgr.now_mono_ms(), Ordering::SeqCst);
                let uuid = notif.uuid;
                let value = notif.value;

                if uuid == HEARTBEAT_UUID {
                    continue;
                }

                mgr.ctx.logger.trace(format!(
                    "Notification received for {uuid}: {}",
                    bytes_to_upper_hex(&value)
                ));

                if uuid == WRITE_RESPONSE_UUID {
                    // Never block the notification loop on slow WebAPI fetches or
                    // reconnects, and process responses sequentially via a single worker.
                    if wr_tx.try_send(value).is_err() {
                        mgr.ctx.logger.warn(
                            "Bluetooth: Dropping WRITE_RESPONSE (handler queue full or closed)",
                        );
                    }
                } else if uuid == EVENTS_UUID || uuid == MEASUREMENT_UUID {
                    let is_event = uuid == EVENTS_UUID;
                    if mgr.setting_up.load(Ordering::SeqCst) {
                        mgr.ctx.logger.debug(format!(
                            "Bluetooth: Dropping {} notification ({}B); connection setup in progress",
                            if is_event { "EVENT" } else { "MEASUREMENT" },
                            value.len()
                        ));
                    } else if is_event {
                        mgr.handle_event_notification(&value).await;
                    } else {
                        mgr.handle_measurement_notification(&value).await;
                    }
                }
            }

            if !mgr.is_cleaning_up() && mgr.connection_gen.load(Ordering::SeqCst) == conn_gen {
                let _lifecycle = mgr.lifecycle_lock.lock().await;
                if !mgr.is_cleaning_up() && mgr.connection_gen.load(Ordering::SeqCst) == conn_gen {
                    mgr.ctx
                        .logger
                        .info("BLE notification stream ended; device disconnected.");
                    mgr.ctx.set_lm_status("DISCONNECTED");
                    mgr.connection_gen.fetch_add(1, Ordering::SeqCst);
                    if let Some(h) = mgr
                        .heartbeat_abort
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        h.abort();
                    }
                    mgr.heartbeat_running.store(false, Ordering::SeqCst);
                    *mgr.peripheral.lock().await = None;
                    *mgr.chars.lock().await = None;
                    mgr.is_armed.store(false, Ordering::SeqCst);
                    mgr.clear_session_flags();
                }
            }
        });
        *self.notif_abort.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.abort_handle());
    }

    async fn handle_write_response(&self, value: &[u8], conn_gen: u64) {
        self.ctx
            .logger
            .debug(format!("### WRITE RESPONSE = {}", format_bytes_dec(value)));

        if value.len() < 2 {
            return;
        }

        let byte2 = value[0];

        if value.len() > 2 && byte2 == 2 {
            // A non-zero status (`[2, 1, ..]` = app code expired) needs no
            // fetch, so it must not lose to an handshake task holding the slot.
            if value[1] != 0 {
                self.handle_handshake_rejection(value[1], conn_gen).await;
                return;
            }

            // DEF-05: the handshake branch runs a slow WebAPI code fetch (up to
            // 15 s) plus two CONFIG writes. Detach it so the sequential worker
            // is not head-of-line blocked behind it and queued
            // WRITE_RESPONSEs keep draining. The baseline spawned a task per
            // response anyway.
            //
            // Dedup: at most ONE handshake task per connection generation. A
            // repeated type-2 response while this generation's handshake is still
            // in flight is skipped cleanly instead of racing a second
            // `fetch_user_code` / interleaving double CONFIG writes. The slot
            // is released when the owning task exits — via an RAII guard, so
            // even an abort or panic cannot leave it permanently claimed (and
            // a newer generation can take it over in the meantime).
            if !self.claim_handshake_slot(conn_gen) {
                self.ctx.logger.warn(format!(
                    "Bluetooth: duplicate handshake WRITE_RESPONSE for connection generation {conn_gen}; handshake already in flight - skipping"
                ));
                return;
            }
            let owned = value.to_vec();
            let mgr = self.clone();
            // Created before the spawn: a task dropped before its first poll
            // never runs its body, but does drop what it captured.
            let slot_guard = HandshakeSlotGuard::new(&mgr, conn_gen);
            tokio::spawn(async move {
                let _slot_guard = slot_guard;
                mgr.handle_handshake_write_response(&owned, conn_gen).await;
            });
            return;
        }

        if value.len() > 2 && byte2 != 1 {
            if byte2 == 0 {
                self.ctx
                    .logger
                    .debug("Device returned 0 (Configuration Accepted).");
            } else {
                self.ctx
                    .logger
                    .warn(format!("### Unknown WRITE RESPONSE type: {byte2}"));
                if self.connection_gen.load(Ordering::SeqCst) == conn_gen {
                    self.tear_down_link().await;
                    self.discover_and_connect().await;
                }
                return;
            }
        }

        self.session_ready.store(true, Ordering::SeqCst);
        self.ctx.set_lm_status("CONNECTED");
        self.ctx
            .logger
            .debug("Connected, did not run InitialParameters");
    }

    /// Handshake WRITE_RESPONSE with a non-zero status byte: the device refused
    /// us. Let go of it, so that the companion app can connect, and do not try
    /// again until the user asks for it.
    async fn handle_handshake_rejection(&self, status: u8, conn_gen: u64) {
        if !self.is_current_gen(conn_gen) {
            self.ctx.logger.debug(format!(
                "Bluetooth: Ignoring handshake rejection for stale connection generation {conn_gen}."
            ));
            return;
        }
        self.ctx
            .logger
            .error(format!("Handshake failed (status {status}), returning"));
        if status != 1 {
            return;
        }
        let usb = crate::launch_monitor::mlm2pro::usb::detect_usb_device_ip().is_some();
        let (text, hint) = refusal_text(usb);
        self.ctx.logger.error(hint);
        self.user_disconnected.store(true, Ordering::SeqCst);
        // On its own task: it ends the one this runs on.
        let mgr = self.clone();
        tokio::spawn(async move {
            mgr.tear_down_link().await;
            // Unless the user is connecting again already.
            if mgr.user_disconnected.load(Ordering::SeqCst) {
                mgr.ctx.set_lm_status(text);
            }
        });
        self.ctx.set_lm_status(text);
    }

    /// Slow handshake WRITE_RESPONSE branch (type byte `2`, status `0`), detached from the
    /// sequential response worker (see DEF-05 in [`Self::handle_write_response`]).
    ///
    /// DEF-05: EVERY state/status/settings/snackbar/GATT-write mutation below
    /// is generation-guarded via [`Self::is_current_gen`] so a stale detached
    /// handshake task (superseded by a newer connection generation) can never
    /// overwrite the newer connection's `lm_status`, WebAPI settings,
    /// snackbars, or CONFIG writes. Callers must dedup via
    /// [`Self::claim_handshake_slot`] so only one handshake task runs per generation.
    async fn handle_handshake_write_response(&self, value: &[u8], conn_gen: u64) {
        // Entry guard: a response that arrives after the generation moved on
        // must not touch shared state at all (not even the user-id write).
        if !self.is_current_gen(conn_gen) {
            self.ctx.logger.debug(format!(
                "Bluetooth: Ignoring handshake WRITE_RESPONSE for stale connection generation {conn_gen}."
            ));
            return;
        }

        self.ctx
            .logger
            .debug("Handshake requested: Running InitialParameters");
        if value.len() < 6 {
            self.ctx.logger.error(format!(
                "Handshake response payload too short ({}B, expected >= 6B); returning",
                value.len()
            ));
            return;
        }

        let user_id = i32::from_le_bytes([value[2], value[3], value[4], value[5]]);
        if !self.is_current_gen(conn_gen) {
            self.ctx.logger.debug(format!(
                "Bluetooth: Ignoring handshake WRITE_RESPONSE for stale connection generation {conn_gen}."
            ));
            return;
        }
        self.ctx.update_settings(|s| {
            s.monitors.mlm2pro.web_api.web_api_user_id = user_id;
        });
        self.ctx
            .logger
            .debug(format!("UserId Generated from device: {user_id}"));

        let base_url = self.ctx.get_settings().monitors.mlm2pro.web_api.web_api_url;
        let resp = fetch_user_code(&base_url, user_id, &self.ctx.logger).await;

        if !self.is_current_gen(conn_gen) {
            self.ctx.logger.debug(
                "Bluetooth: Ignoring WebAPI handshake response for stale connection generation.",
            );
            return;
        }

        if let Some(r) = resp {
            if r.success {
                if let Some(user) = r.user {
                    if let Some(code) = user
                        .code
                        .as_deref()
                        .filter(|t| !t.trim().is_empty())
                        .map(str::to_string)
                    {
                        // Guard before the settings/snackbar/CONFIG-write block:
                        // the generation may have moved on during the fetch.
                        if !self.is_current_gen(conn_gen) {
                            self.ctx.logger.debug(
                                "Bluetooth: Ignoring WebAPI handshake response for stale connection generation.",
                            );
                            return;
                        }
                        self.ctx.update_settings(|s| {
                            s.monitors.mlm2pro.web_api.web_api_device_id = user.id;
                            s.monitors.mlm2pro.web_api.web_api_code = code.clone();
                            s.monitors.mlm2pro.web_api.web_api_expire_date = user.expire_date;
                        });

                        let now = Utc::now().timestamp();
                        if let Some(dt) = DateTime::from_timestamp(user.expire_date, 0) {
                            let local_str = dt
                                .with_timezone(&Local)
                                .format("%Y-%m-%d %I:%M:%S %p")
                                .to_string();
                            // DEF-05: snackbar emits are generation-guarded.
                            let close_to_expiry =
                                user.expire_date > now && user.expire_date < now + 10800;
                            let expired = user.expire_date < now;
                            if (close_to_expiry || expired) && self.is_current_gen(conn_gen) {
                                let msg = if close_to_expiry {
                                    format!("Your 3rd party token expires soon: {local_str}. Refresh it in the Rapsodo app.")
                                } else {
                                    format!("Your 3rd party token expired: {local_str}. Refresh it in the Rapsodo app.")
                                };
                                self.ctx.show_snackbar(msg, 10);
                            }
                        }

                        self.ctx.logger.info(format!(
                            "User ID: {}, Code: {}, Expire Date: {}",
                            user.id,
                            redact_value(&code),
                            user.expire_date
                        ));

                        let ball = self.ctx.get_settings().monitors.mlm2pro.ball_type;
                        match build_initial_parameters(&code, ball) {
                            Ok(bytes) => {
                                self.ctx.logger.debug(format!(
                                    "InitialParameters returned ByteArray ({}B, redacted)",
                                    bytes.len()
                                ));
                                // Guard the FIRST CONFIG write too: without it a
                                // stale task could interleave writes on the new
                                // connection's characteristic.
                                let first_ok = if self.is_current_gen(conn_gen) {
                                    self.write_config(&bytes).await
                                } else {
                                    false
                                };
                                sleep(Duration::from_millis(200)).await;
                                let second_ok = if self.is_current_gen(conn_gen) {
                                    self.write_config(&bytes).await
                                } else {
                                    false
                                };
                                if !first_ok && !second_ok && self.is_current_gen(conn_gen) {
                                    self.ctx.logger.error(
                                        "Bluetooth: Both InitialParameters CONFIG writes failed.",
                                    );
                                    self.ctx.set_lm_status(
                                        "SETUP FAILED, DISCONNECT AND CONNECT AGAIN",
                                    );
                                } else if self.is_current_gen(conn_gen) {
                                    sleep(Duration::from_millis(500)).await;
                                }
                            }
                            Err(e) => {
                                self.ctx
                                    .logger
                                    .error(format!("Failed to build initial parameters: {e}"));
                                if self.is_current_gen(conn_gen) {
                                    self.ctx.set_lm_status(
                                        "3RD PARTY TOKEN ERROR, REFRESH IN RAPSODO APP",
                                    );
                                }
                            }
                        }
                        return;
                    }
                }
            }
        }

        if self.is_current_gen(conn_gen) {
            self.ctx.logger.error("Failed to get a valid api response.");
            self.ctx
                .set_lm_status("3RD PARTY TOKEN CHECK FAILED, CHECK INTERNET");
        }
    }

    async fn handle_event_notification(&self, value: &[u8]) {
        let Ok(unscrambled) = unscramble(value, &APP_SEED) else {
            self.ctx.logger.error("Unscramble failed for EVENT");
            return;
        };
        if unscrambled.is_empty() {
            self.ctx.logger.warn("Unscrambled EVENT is empty; ignoring");
            return;
        }
        self.ctx
            .logger
            .debug(format!("### EVENT = {}", format_bytes_dec(&unscrambled)));

        match unscrambled[0] {
            0 => {
                self.shot_processing.store(true, Ordering::SeqCst);
                self.ctx.set_lm_status("CONNECTED, SHOT DETECTED");
                self.ctx.logger.info("BluetoothManager: Shot happened!");
            }
            1 => {
                self.shot_processing.store(true, Ordering::SeqCst);
                self.ctx.set_lm_status("CONNECTED, PROCESSING SHOT");
                self.ctx
                    .logger
                    .info("BluetoothManager: Device is processing shot!");
            }
            2 => {
                self.shot_processing.store(false, Ordering::SeqCst);
                self.ctx.set_lm_status("CONNECTED, READY");
                self.ctx
                    .logger
                    .info("BluetoothManager: Device is ready for next shot!");
            }
            3 if unscrambled.len() > 1 => {
                let battery = unscrambled[1];
                self.ctx.set_lm_battery(battery);
                self.ctx.logger.debug(format!("Battery Level: {battery}"));
            }
            5 if unscrambled.len() > 1 && unscrambled[1] == 1 => {
                self.ctx.set_lm_status("CONNECTED, DISARMED");
                self.ctx.logger.info("BluetoothManager: device disarmed");
                self.self_arm_guard().unit_disarmed(Instant::now());
                // FW 6: the unit's own state, also when 5/0 came meanwhile.
                if self.fw6_unit.load(Ordering::SeqCst) && !self.arm_wanted.load(Ordering::SeqCst) {
                    self.is_armed.store(false, Ordering::SeqCst);
                }
                if self.confirm_arm_state(false) {
                    self.ctx
                        .logger
                        .debug("BluetoothManager: the unit confirmed DISARM");
                }
            }
            // Answer to ARM. `2` (ready) follows and sets the status.
            5 if unscrambled.len() > 1 && unscrambled[1] == 0 => {
                // The unit also sends this on its own about every 10 s, so it
                // confirms an ARM only while one is awaited.
                if self.confirm_arm_state(true) {
                    self.ctx
                        .logger
                        .debug("BluetoothManager: the unit confirmed ARM (event 5/0)");
                } else if self.fw6_unit.load(Ordering::SeqCst) {
                    self.fw6_unit_armed_itself().await;
                } else {
                    self.ctx.logger.debug(
                        "BluetoothManager: device armed (no longer disarmed); no ARM awaited, not a confirmation",
                    );
                }
            }
            code => {
                self.ctx.logger.warn(format!(
                    "Unknown or unhandled EVENT code {code}: {}",
                    format_bytes_dec(&unscrambled)
                ));
            }
        }
    }

    async fn handle_measurement_notification(&self, value: &[u8]) {
        let Ok(unscrambled) = unscramble(value, &APP_SEED) else {
            self.ctx.logger.error("Unscramble failed for MEASUREMENT");
            return;
        };
        let hex_str = bytes_to_upper_hex(&unscrambled);
        self.ctx
            .logger
            .debug(format!("### MEASUREMENT = {hex_str}"));
        self.ctx.logger.debug(format!(
            "### MEASUREMENT = {}",
            format_bytes_dec(&unscrambled)
        ));

        match parse_measurement_bytes(&unscrambled) {
            Ok(parsed) => {
                let settings = self.ctx.get_settings();
                let shot_num = self.ctx.next_shot_number();
                let msg = bluetooth_shot_message(
                    shot_num,
                    settings.open_connect.pretend_sgo,
                    &parsed,
                    settings.monitors.mlm2pro.ball_type,
                );
                // The wire serialization happens in the backend; this one
                // is only the debug line, and building it for a dropped
                // line is waste on the hot path.
                if self.ctx.logger.is_enabled(LogLevel::Debug) {
                    match serde_json::to_string(&msg) {
                        Ok(json) => self.ctx.logger.debug(format!("Measurement: {json}")),
                        Err(e) => self
                            .ctx
                            .logger
                            .error(format!("Failed to serialize measurement: {e}")),
                    }
                }
                self.ctx.send(BackendCommand::SendShot(Box::new(msg)));
                self.ctx
                    .logger
                    .info(format!("Shot #{shot_num} forwarded (SendShot)"));
            }
            Err(e) => {
                self.ctx
                    .logger
                    .error(format!("Measurement parse error: {e}"));
            }
        }
    }

    fn start_heartbeat(&self, conn_gen: u64) {
        if let Some(prev) = self
            .heartbeat_abort
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            prev.abort();
        }
        self.heartbeat_running.store(true, Ordering::SeqCst);
        self.last_heartbeat_ms
            .store(self.now_mono_ms(), Ordering::SeqCst);

        let mgr = self.clone();
        let handle = tokio::spawn(async move {
            sleep(Duration::from_secs(5)).await;
            while mgr.heartbeat_running.load(Ordering::SeqCst)
                && mgr.connection_gen.load(Ordering::SeqCst) == conn_gen
            {
                let p_opt = mgr.peripheral.lock().await.clone();
                let c_opt = mgr.chars.lock().await.clone();
                let (Some(p), Some(chars)) = (p_opt, c_opt) else {
                    break;
                };

                let connected = tokio::time::timeout(BLE_GATT_TIMEOUT, p.is_connected())
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or(false);
                if !connected || mgr.connection_gen.load(Ordering::SeqCst) != conn_gen {
                    break;
                }

                let now_ms = mgr.now_mono_ms();
                let last_ms = mgr.last_heartbeat_ms.load(Ordering::SeqCst);
                if now_ms.saturating_sub(last_ms) >= HEARTBEAT_WATCHDOG_SECS * 1000 {
                    mgr.last_heartbeat_ms.store(now_ms, Ordering::SeqCst);
                    let _ = mgr.subscribe_all(&p, &chars).await;
                }

                if let Some(hb) = &chars.heartbeat {
                    let sent = mgr.write_characteristic(&p, hb, &[0x01]).await;
                    if sent == WriteOutcome::LinkClosed {
                        break;
                    }
                }
                sleep(Duration::from_secs(2)).await;
            }
            if mgr.connection_gen.load(Ordering::SeqCst) == conn_gen {
                mgr.heartbeat_running.store(false, Ordering::SeqCst);
            }
        });
        *self
            .heartbeat_abort
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(handle.abort_handle());
    }

    /// The session is over or starting again: nothing is ready or awaited.
    fn clear_session_flags(&self) {
        self.session_ready.store(false, Ordering::SeqCst);
        self.arm_ack_pending.store(false, Ordering::SeqCst);
        self.shot_processing.store(false, Ordering::SeqCst);
        self.arm_wanted.store(false, Ordering::SeqCst);
        self.self_arm_guard().reset();
    }

    fn self_arm_guard(&self) -> std::sync::MutexGuard<'_, SelfArmGuard> {
        self.self_arm.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The handshake and CONFIG were accepted on the current link.
    pub fn session_ready(&self) -> bool {
        self.session_ready.load(Ordering::SeqCst)
    }

    /// The last ARM/DISARM was written, and the unit has not confirmed it.
    pub fn arm_unconfirmed(&self) -> bool {
        self.arm_ack_pending.load(Ordering::SeqCst)
    }

    /// An ARM/DISARM event from the unit: it confirms the command only while
    /// one is awaited. Returns whether it did.
    fn confirm_arm_state(&self, armed: bool) -> bool {
        self.is_armed.load(Ordering::SeqCst) == armed
            && self.arm_ack_pending.swap(false, Ordering::SeqCst)
    }

    /// A FW 6 unit reported 5/0 with no ARM awaited: it is armed for real,
    /// so the state says so. While disarmed is wanted it gets one Disarm,
    /// rate-limited ([`SelfArmGuard`]); while armed is wanted it is left.
    async fn fw6_unit_armed_itself(&self) {
        self.is_armed.store(true, Ordering::SeqCst);
        if self.arm_wanted.load(Ordering::SeqCst) {
            self.ctx
                .logger
                .debug("BluetoothManager: unit armed (armed is wanted)");
            return;
        }
        let action = self.self_arm_guard().unit_armed_itself(Instant::now());
        match action {
            SelfArmAction::Disarm => {
                self.self_arm_guard().note_sent(Instant::now());
                let n = self.self_disarms.fetch_add(1, Ordering::SeqCst) + 1;
                self.ctx.logger.info(format!(
                    "BluetoothManager: unit armed itself (not requested); disarming (#{n})"
                ));
                self.disarm_inner().await;
            }
            SelfArmAction::GiveUp => {
                self.ctx.logger.warn(GIVE_UP_WARNING);
            }
            SelfArmAction::Wait | SelfArmAction::Quiet => {}
        }
    }

    pub fn is_armed(&self) -> bool {
        self.is_armed.load(Ordering::SeqCst)
    }

    /// A shot is processing (EVENT 0/1 seen, EVENT 2 not yet).
    pub fn is_shot_processing(&self) -> bool {
        self.shot_processing.load(Ordering::SeqCst)
    }

    /// Test-only: the arm and shot state a live link's events would carry.
    #[cfg(test)]
    pub fn set_link_state_for_test(&self, armed: bool, shot_processing: bool) {
        self.is_armed.store(armed, Ordering::SeqCst);
        self.shot_processing
            .store(shot_processing, Ordering::SeqCst);
    }

    pub async fn arm_device(&self) {
        let _arm_guard = self.arm_lock.lock().await;
        let conn_gen = self.connection_gen.load(Ordering::SeqCst);
        // Set expected state before writing so a fast EVENT 5/0 is not ignored
        // and arm_ack_pending cannot stick; roll back if the write fails while
        // this connection generation is still active.
        let prev_shot_processing = self.shot_processing.swap(false, Ordering::SeqCst);
        self.arm_wanted.store(true, Ordering::SeqCst);
        self.self_arm_guard().reset();
        let was_armed = self.is_armed.swap(true, Ordering::SeqCst);
        let prev_ack_pending = if !was_armed {
            self.arm_ack_pending.swap(true, Ordering::SeqCst)
        } else {
            false
        };
        if !self.write_command(&CMD_ARM).await && self.is_current_gen(conn_gen) {
            self.is_armed.store(was_armed, Ordering::SeqCst);
            self.shot_processing
                .store(prev_shot_processing, Ordering::SeqCst);
            if !was_armed {
                self.arm_ack_pending
                    .store(prev_ack_pending, Ordering::SeqCst);
            }
        }
    }

    /// A user/simulator DISARM (or the teardown one): disarmed is wanted.
    pub async fn disarm_device(&self) {
        self.arm_wanted.store(false, Ordering::SeqCst);
        self.self_arm_guard().reset();
        self.disarm_inner().await;
    }

    /// The DISARM write; also the rate-limited one for a unit that armed itself.
    async fn disarm_inner(&self) {
        let _arm_guard = self.arm_lock.lock().await;
        let conn_gen = self.connection_gen.load(Ordering::SeqCst);
        // Set expected state before writing so a fast EVENT 5/1 is not ignored
        // and arm_ack_pending cannot stick; roll back if the write fails while
        // this connection generation is still active.
        let was_armed = self.is_armed.swap(false, Ordering::SeqCst);
        let (prev_shot_processing, prev_ack_pending) = if was_armed {
            (
                self.shot_processing.swap(false, Ordering::SeqCst),
                self.arm_ack_pending.swap(true, Ordering::SeqCst),
            )
        } else {
            (false, false)
        };
        if !self.write_command(&CMD_DISARM).await && was_armed && self.is_current_gen(conn_gen) {
            self.is_armed.store(true, Ordering::SeqCst);
            self.shot_processing
                .store(prev_shot_processing, Ordering::SeqCst);
            self.arm_ack_pending
                .store(prev_ack_pending, Ordering::SeqCst);
        }
    }

    /// Disconnect and stay disconnected until [`Self::manual_connect`]: cancels
    /// a running search and keeps the reconnect loop from starting another.
    pub async fn disconnect(&self) {
        self.user_disconnected.store(true, Ordering::SeqCst);
        self.cancel_gen.fetch_add(1, Ordering::SeqCst);
        self.ctx.set_lm_status("DISCONNECTING...");
        self.tear_down_link().await;
    }

    /// Drop the current link. The reconnect loop may open a new one.
    async fn tear_down_link(&self) {
        let _cleaning_guard = CounterGuard::new(&self.cleaning_up);
        let _lifecycle = self.lifecycle_lock.lock().await;
        self.connection_gen.fetch_add(1, Ordering::SeqCst);
        self.abort_connection_tasks();
        self.ctx.set_lm_status("DISCONNECTING...");
        sleep(Duration::from_millis(250)).await;

        if self.is_armed.load(Ordering::SeqCst) {
            self.disarm_device().await;
        }

        let p_opt = self.peripheral.lock().await.take();
        let c_opt = self.chars.lock().await.take();
        self.is_armed.store(false, Ordering::SeqCst);
        self.clear_session_flags();

        if let (Some(p), Some(chars)) = (p_opt, c_opt) {
            let data = [0u8; 7];
            if let Ok(enc) = scramble(&data, &APP_SEED) {
                if let Some(cmd) = &chars.command {
                    let _ = self.write_characteristic(&p, cmd, &enc).await;
                }
            }
            self.unsubscribe_all(&p, &chars).await;
            crate::ble::close_link_within(&p, BLE_GATT_TIMEOUT).await;
        }

        self.ctx.set_lm_status("DISCONNECTED");
        self.ctx
            .logger
            .info("Disconnected and cleaned up resources.");
    }

    async fn write_command(&self, data: &[u8]) -> bool {
        self.ctx.logger.debug(format!(
            "### BluetoothManager: Writing COMMAND = {}",
            format_bytes_dec(data)
        ));
        let p_opt = self.peripheral.lock().await.clone();
        let c_opt = self.chars.lock().await.clone();
        if let (Some(p), Some(chars)) = (p_opt, c_opt) {
            if let Some(cmd) = &chars.command {
                if let Ok(enc) = scramble(data, &APP_SEED) {
                    return self.write_characteristic(&p, cmd, &enc).await.is_ok();
                }
            }
        }
        false
    }

    async fn write_config(&self, data: &[u8]) -> bool {
        self.ctx.logger.debug(format!(
            "### BluetoothManager: Writing CONFIG ({}B, redacted)",
            data.len()
        ));
        let p_opt = self.peripheral.lock().await.clone();
        let c_opt = self.chars.lock().await.clone();
        if let (Some(p), Some(chars)) = (p_opt, c_opt) {
            if let Some(cfg) = &chars.configure {
                if let Ok(enc) = scramble(data, &APP_SEED) {
                    return self.write_characteristic(&p, cfg, &enc).await.is_ok();
                }
            }
        }
        false
    }

    async fn write_characteristic(
        &self,
        p: &Peripheral,
        char_: &Characteristic,
        data: &[u8],
    ) -> WriteOutcome {
        let conn_gen = self.connection_gen.load(Ordering::SeqCst);
        // Without response, like the official Android app, where the device
        // offers it.
        let outcome = write_characteristic_with_fallback(
            p,
            char_,
            data,
            true,
            BLE_GATT_TIMEOUT,
            &self.ctx.logger,
            "Bluetooth",
        )
        .await;
        if outcome == WriteOutcome::LinkClosed {
            // Not from here: the caller may hold the lifecycle lock, or be one of
            // the tasks that end with the link.
            let mgr = self.clone();
            tokio::spawn(async move { mgr.drop_lost_link(conn_gen).await });
        }
        outcome
    }

    /// The device closed the connection `conn_gen`: clean up without writing to
    /// it any more. This is no disconnect by the user, so the reconnect loop may
    /// open a new one. Does nothing if the link was dropped already.
    async fn drop_lost_link(&self, conn_gen: u64) {
        let _lifecycle = self.lifecycle_lock.lock().await;
        if !self.is_current_gen(conn_gen) {
            return;
        }
        let peripheral = self.peripheral.lock().await.take();
        let chars = self.chars.lock().await.take();
        if peripheral.is_none() && chars.is_none() {
            return;
        }
        self.connection_gen.fetch_add(1, Ordering::SeqCst);
        self.abort_connection_tasks();
        self.is_armed.store(false, Ordering::SeqCst);
        self.clear_session_flags();
        self.ctx
            .logger
            .warn("Bluetooth: connection to the device lost; cleaning up");
        self.ctx.set_lm_status("DISCONNECTED");
        if let Some(p) = peripheral {
            crate::ble::close_link_within(&p, BLE_GATT_TIMEOUT).await;
        }
    }

    pub async fn test_web_api(&self) {
        // The result goes to a toast and the log: the connection status
        // banner is the link's, and a token check must never overwrite it.
        let settings = self.ctx.get_settings();
        let user_id = settings.monitors.mlm2pro.web_api.web_api_user_id;
        if user_id == 0 {
            self.ctx.show_snackbar(
                "Token check: connect to your MLM2PRO over Bluetooth once first.",
                6,
            );
            return;
        }

        self.ctx.logger.debug(format!(
            "WebApiTest_Click: user code: {}",
            redact_value(&settings.monitors.mlm2pro.web_api.web_api_code)
        ));
        self.ctx
            .logger
            .debug(format!("WebApiTest_Click: UserId: {user_id}"));

        if let Some(resp) = fetch_user_code(
            &settings.monitors.mlm2pro.web_api.web_api_url,
            user_id,
            &self.ctx.logger,
        )
        .await
        {
            if resp.success {
                if let Some(user) = resp.user {
                    let code = user.code.unwrap_or_default();
                    if !code.trim().is_empty() {
                        self.ctx.update_settings(|s| {
                            s.monitors.mlm2pro.web_api.web_api_device_id = user.id;
                            s.monitors.mlm2pro.web_api.web_api_code = code.clone();
                            s.monitors.mlm2pro.web_api.web_api_expire_date = user.expire_date;
                        });
                    } else {
                        self.ctx.logger.warn(
                            "WebApiTest: API returned empty code; keeping existing cached code.",
                        );
                    }
                    self.ctx.logger.info(format!(
                        "User ID: {}, Code: {}, Expire Date: {}",
                        user.id,
                        redact_value(&code),
                        user.expire_date
                    ));
                }
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                let expire = self
                    .ctx
                    .get_settings()
                    .monitors
                    .mlm2pro
                    .web_api
                    .web_api_expire_date;
                self.ctx
                    .show_snackbar(super::web_api::token_time_left(expire, now), 8);
                return;
            }
        }
        self.ctx
            .show_snackbar("Token check failed \u{2014} see the log for the reason.", 8);
        self.ctx.logger.error("Failed to get a valid response.");
    }
}

fn extract_characteristics(p: &Peripheral) -> DeviceChars {
    let mut chars = DeviceChars {
        handshake_request: None,
        command: None,
        configure: None,
        events: None,
        heartbeat: None,
        measurement: None,
        write_response: None,
    };

    for c in p.characteristics() {
        if c.uuid == HANDSHAKE_REQUEST_UUID {
            chars.handshake_request = Some(c);
        } else if c.uuid == COMMAND_UUID {
            chars.command = Some(c);
        } else if c.uuid == CONFIGURE_UUID {
            chars.configure = Some(c);
        } else if c.uuid == EVENTS_UUID {
            chars.events = Some(c);
        } else if c.uuid == HEARTBEAT_UUID {
            chars.heartbeat = Some(c);
        } else if c.uuid == MEASUREMENT_UUID {
            chars.measurement = Some(c);
        } else if c.uuid == WRITE_RESPONSE_UUID {
            chars.write_response = Some(c);
        }
    }
    chars
}

/// The provenance of one shot received over Bluetooth.
///
/// The unit sends the same shot data over Bluetooth as over Wi-Fi/USB, only
/// without the club path and the attack angle, so everything it does send is
/// marked like the Wi-Fi/USB driver: speeds are measured when present and
/// non-zero, the launch angles follow [`unit_angle_provenance`] (signed
/// values — any finite angle is measured), and spin follows
/// [`unit_spin_provenance`] (measured only with an RPT ball, missing when
/// zero). Over Bluetooth the unit never sends back and side spin: they are
/// always computed from total and axis, exact math, so Derived.
fn bluetooth_shot_provenance(parsed: &ParsedMeasurement, ball: BallType) -> ShotProvenance {
    // Speeds are magnitudes: present and non-zero is the unit's own
    // measurement of this shot; absent or zero is nothing.
    let speed = |value: f64| {
        if value.is_finite() && value > 0.0 {
            Provenance::Measured
        } else {
            Provenance::Missing
        }
    };
    let ball_speed = speed(parsed.ball_speed);
    let club_speed = speed(parsed.club_head_speed);
    // Angles are signed — HLA is negative to the left and 0 straight, VLA 0
    // or negative when topped — so none of those is "absent"; the shared
    // angle rule applies, with the ball speed above as its gate.
    let (vla, hla) = unit_angle_provenance(ball_speed, parsed.vla, parsed.hla);
    let (total_spin, spin_axis, back_spin, side_spin) = unit_spin_provenance(
        ball.is_rpt(),
        parsed.total_spin,
        parsed.spin_axis,
        parsed.back_spin,
        parsed.side_spin,
        false, // the unit never sends back/side spin over Bluetooth
    );
    ShotProvenance {
        ball_speed,
        vla,
        hla,
        club_speed,
        total_spin,
        spin_axis,
        back_spin,
        side_spin,
        // Not sent over Bluetooth.
        club_path: Provenance::Missing,
        attack_angle: Provenance::Missing,
        // No MLM2PRO path has them.
        face_angle: Provenance::Missing,
        loft: Provenance::Missing,
        made_up: false,
    }
}

/// One Bluetooth shot as the OpenConnect message the backend forwards. The
/// provenance comes from [`bluetooth_shot_provenance`]; split out of
/// `handle_measurement_notification` so the tests build the exact message
/// the handler sends.
fn bluetooth_shot_message(
    shot_num: i32,
    pretend_sgo: bool,
    parsed: &ParsedMeasurement,
    ball: BallType,
) -> OpenConnectApiMessage {
    OpenConnectApiMessage::new_shot(
        shot_num,
        pretend_sgo,
        BallData {
            speed: parsed.ball_speed,
            spin_axis: parsed.spin_axis,
            total_spin: parsed.total_spin,
            back_spin: parsed.back_spin,
            side_spin: parsed.side_spin,
            hla: parsed.hla,
            vla: parsed.vla,
        },
        Some(ClubData::from_speed(parsed.club_head_speed)),
        true,
    )
    // No LM distances from this driver: the payload's bytes [12..16] have
    // no documented unit (see `measurement::ParsedMeasurement`), and a wrong
    // distance is worse than none.
    .with_provenance(bluetooth_shot_provenance(parsed, ball))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_value_masks_sensitive_values() {
        assert_eq!(redact_value(""), "<empty>");
        let redacted = redact_value("live-value-12345");
        assert_eq!(redacted, "<redacted len=16>");
        assert!(!redacted.contains("tok_live"));
    }

    #[test]
    fn arm_and_disarm_command_bytes_match_protocol() {
        assert_eq!(CMD_ARM, [0x01, 0x0D, 0x00, 0x01, 0x00, 0x00, 0x00]);
        assert_eq!(CMD_DISARM, [0x01, 0x0D, 0x00, 0x00, 0x00, 0x00, 0x00]);
    }

    fn test_manager(
        tag: &str,
    ) -> (
        crate::testdirs::TempDirGuard,
        BluetoothManager,
        std::path::PathBuf,
    ) {
        // The guard comes first so callers bind it first: it drops last,
        // after everything that uses the folder.
        let guard = crate::testdirs::TempDirGuard::new(&format!("bluetooth-{tag}"));
        let dir = guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        (guard, BluetoothManager::new(ctx), dir)
    }

    /// The reconnect loop used to search again right after a disconnect.
    #[tokio::test]
    async fn nothing_connects_by_itself_after_a_user_disconnect() {
        let (_guard, mgr, _dir) = test_manager("stay");
        assert!(mgr.may_auto_connect(true));
        assert!(!mgr.may_auto_connect(false));

        mgr.disconnect().await;
        assert!(!mgr.may_auto_connect(true));
        mgr.discover_and_connect().await;
        assert_eq!(mgr.ctx.snapshot().lm_status, "DISCONNECTED");
        assert!(!mgr.searching.load(Ordering::SeqCst));

        // A link that was dropped for other reasons may come back.
        mgr.set_user_disconnected(false);
        mgr.tear_down_link().await;
        assert!(mgr.may_auto_connect(true));
    }

    /// A write found the connection closed while the status still said CONNECTED.
    #[tokio::test]
    async fn a_lost_link_is_dropped_once_and_may_come_back() {
        let (_guard, mgr, _dir) = test_manager("lost");
        let link_up = || async {
            *mgr.chars.lock().await = Some(DeviceChars {
                handshake_request: None,
                command: None,
                configure: None,
                events: None,
                heartbeat: None,
                measurement: None,
                write_response: None,
            });
            mgr.is_armed.store(true, Ordering::SeqCst);
            mgr.heartbeat_running.store(true, Ordering::SeqCst);
            mgr.ctx.set_lm_status("CONNECTED, READY");
            mgr.connection_gen.fetch_add(1, Ordering::SeqCst) + 1
        };
        let lost = link_up().await;
        mgr.drop_lost_link(lost).await;
        assert_eq!(mgr.ctx.snapshot().lm_status, "DISCONNECTED");
        assert!(mgr.chars.lock().await.is_none());
        assert!(!mgr.is_armed() && !mgr.heartbeat_running.load(Ordering::SeqCst));
        assert!(!mgr.is_current_gen(lost));
        assert!(mgr.may_auto_connect(true), "the user did not disconnect");

        // A late report about the old link leaves the new one alone.
        let new = link_up().await;
        mgr.drop_lost_link(lost).await;
        assert_eq!(mgr.ctx.snapshot().lm_status, "CONNECTED, READY");
        assert!(mgr.is_current_gen(new) && mgr.is_armed());

        // The user's disconnect still counts when its own writes fail.
        mgr.disconnect().await;
        mgr.ctx.set_lm_status("as it was");
        mgr.drop_lost_link(mgr.connection_gen.load(Ordering::SeqCst))
            .await;
        assert_eq!(mgr.ctx.snapshot().lm_status, "as it was");
        assert!(!mgr.may_auto_connect(true));
    }

    /// The unit's periodic `5, 0` (seen about every 10 s with no ARM sent)
    /// never confirms an ARM; the answer to a written ARM does. A DISARM is
    /// confirmed by `5, 1` the same way.
    #[tokio::test]
    async fn only_the_answer_to_a_written_arm_or_disarm_confirms_it() {
        let (_guard, mgr, _dir) = test_manager("arm-confirm");
        let event = |code: u8, value: u8| {
            let mut plain = [0u8; 20];
            (plain[0], plain[1]) = (code, value);
            scramble(&plain, &APP_SEED).unwrap()
        };
        // Periodic 5/0 with nothing awaited: not armed, nothing awaited.
        mgr.handle_event_notification(&event(5, 0)).await;
        assert!(!mgr.arm_unconfirmed() && !mgr.is_armed());

        // An ARM was written (the write itself is what sets these two).
        mgr.is_armed.store(true, Ordering::SeqCst);
        mgr.arm_ack_pending.store(true, Ordering::SeqCst);
        assert!(mgr.arm_unconfirmed(), "written, not yet confirmed");
        mgr.handle_event_notification(&event(5, 0)).await;
        assert!(!mgr.arm_unconfirmed(), "the unit's answer confirms it");

        // A later periodic 5/0 changes nothing; a DISARM awaits 5/1.
        mgr.handle_event_notification(&event(5, 0)).await;
        assert!(!mgr.arm_unconfirmed());
        mgr.is_armed.store(false, Ordering::SeqCst);
        mgr.arm_ack_pending.store(true, Ordering::SeqCst);
        mgr.handle_event_notification(&event(5, 0)).await;
        assert!(mgr.arm_unconfirmed(), "5/0 is not the answer to a DISARM");
        mgr.handle_event_notification(&event(5, 1)).await;
        assert!(!mgr.arm_unconfirmed());
    }

    fn scrambled_event(code: u8, value: u8) -> Vec<u8> {
        let mut plain = [0u8; 20];
        (plain[0], plain[1]) = (code, value);
        scramble(&plain, &APP_SEED).unwrap()
    }

    /// FW 6 over 3rd-party BLE (live 2026-12-26, runs J/K): the unit arms
    /// itself at the CONFIG accept (5/0 twice at +49..98 ms). Disarmed is
    /// wanted, so exactly one Disarm goes out (the second 5/0 is inside the
    /// gap), the state follows the unit, and its 5/1 settles it.
    #[tokio::test]
    async fn a_fw6_unit_that_arms_itself_at_session_start_gets_one_disarm() {
        let (_guard, mgr, _dir) = test_manager("fw6-self-arm");
        mgr.fw6_unit.store(true, Ordering::SeqCst);
        mgr.handle_event_notification(&scrambled_event(5, 0)).await;
        mgr.handle_event_notification(&scrambled_event(5, 0)).await;
        assert_eq!(mgr.self_disarms.load(Ordering::SeqCst), 1);
        assert!(mgr.is_armed(), "the state follows the unit until 5/1");
        mgr.handle_event_notification(&scrambled_event(5, 1)).await;
        assert!(!mgr.is_armed());
        assert_eq!(mgr.ctx.snapshot().lm_status, "CONNECTED, DISARMED");
    }

    /// A unit that keeps arming itself: after the cap one WARN, no more
    /// Disarms, until a user intent resets it.
    #[tokio::test]
    async fn a_fw6_unit_that_keeps_arming_stops_at_the_cap_with_one_warning() {
        let (_guard, mgr, dir) = test_manager("fw6-cap");
        mgr.fw6_unit.store(true, Ordering::SeqCst);
        {
            let mut guard = mgr.self_arm_guard();
            for _ in 0..crate::launch_monitor::mlm::self_arm::MAX_IN_A_ROW {
                guard.note_sent(Instant::now() - Duration::from_secs(60));
            }
        }
        for _ in 0..4 {
            mgr.handle_event_notification(&scrambled_event(5, 0)).await;
        }
        assert_eq!(mgr.self_disarms.load(Ordering::SeqCst), 0);
        mgr.ctx.logger.flush_now();
        let log = std::fs::read_to_string(dir.join("appLog.log")).unwrap();
        assert_eq!(log.matches(GIVE_UP_WARNING).count(), 1, "{log}");
        // A user ARM wins and starts the count again.
        mgr.arm_device().await;
        mgr.handle_event_notification(&scrambled_event(5, 0)).await;
        assert_eq!(
            mgr.self_disarms.load(Ordering::SeqCst),
            0,
            "armed is wanted"
        );
        mgr.disarm_device().await;
        mgr.handle_event_notification(&scrambled_event(5, 0)).await;
        assert_eq!(mgr.self_disarms.load(Ordering::SeqCst), 1);
    }

    /// FW 4.x pin: its periodic 5/0 (no ARM sent) is not an arm: no Disarm,
    /// state unchanged, however often it comes.
    #[tokio::test]
    async fn a_fw4_units_periodic_5_0_never_gets_a_disarm() {
        let (_guard, mgr, _dir) = test_manager("fw4-periodic");
        for _ in 0..10 {
            mgr.handle_event_notification(&scrambled_event(5, 0)).await;
        }
        assert_eq!(mgr.self_disarms.load(Ordering::SeqCst), 0);
        assert!(!mgr.is_armed());
    }

    /// The 3rd-party BLE events recorded 2026-12-16 20:20:14-20:21:30
    /// (garage run, `TESTS/test-dec-16-26-7_36_pm/appLog.log` lines
    /// 5063-5144), in order: the unit's battery reports (3, 83/82/81 %),
    /// the ARM confirmation (5, 0) and two shot cycles (0 shot happened,
    /// 1 processing, 2 ready for the next) - and nothing else: the FW 4.x
    /// BLE unit sends no ball event at all, so the ball key stays out. The
    /// app's own ARM write (0x81) is what sets `is_armed`; the unit's 5/0
    /// confirms it. No disarm or disconnect is in the recording: the app
    /// shut down.
    #[tokio::test]
    async fn the_recorded_ble_events_drive_the_readiness_reports() {
        use crate::launch_monitor::mlm2pro::fw4_ball_wait;
        use crate::launch_monitor::{simulator_fields, StatusFields};
        let (_guard, mgr, _dir) = test_manager("readiness-replay");
        let ev = |code: u8, value: u8| {
            let mut plain = [0u8; 20];
            (plain[0], plain[1]) = (code, value);
            scramble(&plain, &APP_SEED).unwrap()
        };
        let fields = |mode| {
            simulator_fields(
                &fw4_ball_wait(mgr.is_armed(), mgr.is_shot_processing()),
                mode,
            )
        };
        // 20:20:14 + 20:20:30: battery only; not armed, not ready.
        mgr.handle_event_notification(&ev(3, 83)).await;
        mgr.handle_event_notification(&ev(3, 83)).await;
        assert_eq!(mgr.ctx.snapshot().lm_battery, "83%");
        assert_eq!(fields(StatusFields::ReadyAndBall), (false, None));

        // The ARM was written; 20:20:38 the unit confirms it (5, 0) and
        // reports ready for the next shot (2).
        mgr.is_armed.store(true, Ordering::SeqCst);
        mgr.handle_event_notification(&ev(5, 0)).await;
        mgr.handle_event_notification(&ev(2, 0)).await;
        assert_eq!(fields(StatusFields::ReadyAndBall), (true, None));
        assert_eq!(fields(StatusFields::ReadyOnly), (true, None));

        // 20:20:48-51: shot (0), processing (1), ready again (2).
        mgr.handle_event_notification(&ev(0, 0)).await;
        assert_eq!(fields(StatusFields::ReadyAndBall), (false, None));
        mgr.handle_event_notification(&ev(1, 0)).await;
        assert_eq!(fields(StatusFields::ReadyAndBall), (false, None));
        mgr.handle_event_notification(&ev(2, 0)).await;
        assert_eq!(fields(StatusFields::ReadyAndBall), (true, None));

        // 20:21:00: battery 82 %; nothing else changes.
        mgr.handle_event_notification(&ev(3, 82)).await;
        assert_eq!(fields(StatusFields::ReadyAndBall), (true, None));

        // 20:21:22-25: the second shot cycle, the same shape.
        mgr.handle_event_notification(&ev(0, 0)).await;
        assert_eq!(fields(StatusFields::ReadyAndBall), (false, None));
        mgr.handle_event_notification(&ev(1, 0)).await;
        assert_eq!(fields(StatusFields::ReadyAndBall), (false, None));
        mgr.handle_event_notification(&ev(2, 0)).await;
        assert_eq!(fields(StatusFields::ReadyAndBall), (true, None));

        // 20:21:30: battery 81 %; the recording ends here.
        mgr.handle_event_notification(&ev(3, 81)).await;
        assert_eq!(mgr.ctx.snapshot().lm_battery, "81%");
        assert_eq!(fields(StatusFields::ReadyAndBall), (true, None));
        assert_eq!(fields(StatusFields::ReadyOnly), (true, None));
    }

    /// Ready only after the handshake and CONFIG were accepted, and not any
    /// more once the session is over.
    #[tokio::test]
    async fn the_session_is_ready_only_after_the_config_was_accepted() {
        let (_guard, mgr, _dir) = test_manager("ready");
        // The GATT link is up and "CONNECTED" is shown, but no handshake yet.
        mgr.ctx.set_lm_status("CONNECTED");
        assert!(!mgr.session_ready());
        // The CONFIG answer `[0, 0, ..]`: accepted.
        mgr.handle_write_response(&[0, 0, 0], mgr.connection_gen.load(Ordering::SeqCst))
            .await;
        assert!(mgr.session_ready());
        assert_eq!(mgr.ctx.snapshot().lm_status, "CONNECTED");
        mgr.clear_session_flags();
        assert!(!mgr.session_ready());
    }

    /// `5, 0` answers ARM and is followed by `2`.
    #[tokio::test]
    async fn event_5_tells_disarmed_from_armed() {
        let (_guard, mgr, dir) = test_manager("event5");
        mgr.ctx.logger.set_level(crate::logger::LogLevel::Debug);
        let event = |code: u8, value: u8| {
            let mut plain = [0u8; 20];
            (plain[0], plain[1]) = (code, value);
            scramble(&plain, &APP_SEED).unwrap()
        };
        let status = || mgr.ctx.snapshot().lm_status;
        mgr.handle_event_notification(&event(5, 1)).await;
        assert_eq!(status(), "CONNECTED, DISARMED");
        mgr.handle_event_notification(&event(5, 0)).await;
        assert_eq!(status(), "CONNECTED, DISARMED", "ready comes with 2");
        mgr.handle_event_notification(&event(2, 0)).await;
        assert_eq!(status(), "CONNECTED, READY");
        let log = || {
            // The file thread writes asynchronously: flush before reading.
            mgr.ctx.logger.flush_now();
            std::fs::read_to_string(dir.join("appLog.log")).unwrap()
        };
        assert!(log().contains("device armed"), "{}", log());
        assert!(!log().contains("unhandled EVENT"), "{}", log());
        mgr.handle_event_notification(&event(5, 9)).await;
        assert!(log().contains("unhandled EVENT code 5"));
    }

    /// Disconnect, then Connect before the old search has noticed.
    #[tokio::test]
    async fn a_disconnect_cancels_the_running_search_for_good() {
        let (_guard, mgr, _dir) = test_manager("cancel");
        let begin_search = || {
            let cancel_gen = mgr.cancel_gen.load(Ordering::SeqCst);
            mgr.search_gen.store(cancel_gen, Ordering::SeqCst);
        };
        begin_search();
        assert!(!mgr.search_cancelled());
        mgr.disconnect().await;
        tokio::time::timeout(Duration::from_secs(1), mgr.until_search_cancelled())
            .await
            .expect("cancelled");
        mgr.set_user_disconnected(false);
        assert!(mgr.search_cancelled(), "only a new search may go on");
        begin_search();
        assert!(!mgr.search_cancelled());

        // Connect waits for the old search, and a later Disconnect wins.
        mgr.searching.store(true, Ordering::SeqCst);
        mgr.cancel_gen.fetch_add(1, Ordering::SeqCst);
        let mut connect = Box::pin(mgr.manual_connect());
        tokio::time::timeout(Duration::from_millis(150), &mut connect)
            .await
            .expect_err("waits");
        mgr.disconnect().await;
        tokio::time::timeout(Duration::from_secs(1), connect)
            .await
            .expect("given up");
        assert_eq!(mgr.ctx.snapshot().lm_status, "DISCONNECTED");
        assert!(!mgr.may_auto_connect(true));
    }

    /// DEF-05 regression: the WRITE_RESPONSE queue must stay bounded at 64
    /// (matching the OpenConnect writer bound), not the drop-prone 16.
    #[test]
    fn write_response_queue_capacity_is_64() {
        assert_eq!(WRITE_RESPONSE_QUEUE_CAPACITY, 64);
    }

    /// DEF-05 regression: an handshake WRITE_RESPONSE (type byte `2`) runs its slow
    /// WebAPI code fetch on a *detached* task, so the sequential response
    /// worker is not head-of-line blocked behind it. With the old inline
    /// `await`, this call would block for the full fetch window and the 200 ms
    /// guard below would fire.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handshake_write_response_does_not_block_worker() {
        // Isolated data dir — never touches user config; the guard removes
        // it when the test ends, also when it panics.
        let guard = crate::testdirs::TempDirGuard::new("def05-block-worker");
        let dir = guard.path().to_path_buf();

        // Local endpoint that accepts the TLS connection but never responds,
        // stalling `fetch_user_code` well past the assertion window.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let mock = tokio::spawn(async move {
            if let Ok((held, _peer)) = listener.accept().await {
                // Hold the connection ~700 ms without completing a handshake.
                tokio::time::sleep(Duration::from_millis(700)).await;
                drop(held);
            }
        });

        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.web_api.web_api_url = format!("https://127.0.0.1:{port}/");
        });
        let mgr = BluetoothManager::new(ctx.clone());
        let conn_gen = mgr.connection_gen.load(Ordering::SeqCst);

        // Handshake response: type=2, status=0, then a 4-byte LE user id (42).
        let payload: Vec<u8> = vec![2, 0, 0x2a, 0x00, 0x00, 0x00];

        // Dispatch must return immediately (detached fetch), not block.
        let res = tokio::time::timeout(Duration::from_millis(200), async {
            mgr.handle_write_response(&payload, conn_gen).await;
        })
        .await;
        assert!(
            res.is_ok(),
            "handshake WRITE_RESPONSE must not block the worker on the WebAPI fetch"
        );

        // Let the detached fetch finish (mock closes at ~700 ms) so the runtime
        // does not tear down a task mid-I/O, then clean up.
        let _ = tokio::time::timeout(Duration::from_millis(1500), mock).await;
    }

    /// Isolated temp data dir for manager tests (never touches user config);
    /// the guard removes it when the test ends — also when it panics.
    fn temp_test_dir(tag: &str) -> (crate::testdirs::TempDirGuard, std::path::PathBuf) {
        let guard = crate::testdirs::TempDirGuard::new(&format!("bluetooth-{tag}"));
        let dir = guard.path().to_path_buf();
        (guard, dir)
    }

    /// DEF-05 regression: a stale-generation `handle_handshake_write_response` that
    /// starts AFTER the connection generation moved on must not touch shared
    /// state at all — no `lm_status`, no `web_api_user_id` settings write, no
    /// snackbar, and not even a WebAPI fetch attempt.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_handshake_entry_does_not_touch_state_or_fetch() {
        let (_guard, dir) = temp_test_dir("def05-stale-entry");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);

        // Mock that would stall a fetch if one were attempted (holds any
        // accepted connection 400 ms and counts accepts).
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_mock = accepts.clone();
        let mock = tokio::spawn(async move {
            while let Ok((held, _)) = listener.accept().await {
                accepts_mock.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(400)).await;
                drop(held);
            }
        });

        ctx.update_settings(|s| {
            s.monitors.mlm2pro.web_api.web_api_url = format!("https://127.0.0.1:{port}/");
        });
        let mgr = BluetoothManager::new(ctx.clone());
        let stale_gen = mgr.connection_gen.load(Ordering::SeqCst);

        // A newer connection generation takes over and writes its own markers.
        mgr.connection_gen.fetch_add(1, Ordering::SeqCst);
        ctx.set_lm_status("NEWER-GEN-STATUS");
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.web_api.web_api_user_id = 999;
        });
        ctx.show_snackbar("NEWER-GEN-SNACKBAR", 5);

        // Handshake response for the STALE generation (type=2, status=0, user 42).
        let payload: Vec<u8> = vec![2, 0, 0x2a, 0x00, 0x00, 0x00];
        mgr.handle_handshake_write_response(&payload, stale_gen)
            .await;

        // Give a (wrongly) unguarded task time to attempt the fetch.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            0,
            "stale handshake must not even attempt the WebAPI fetch"
        );
        assert_eq!(ctx.snapshot().lm_status, "NEWER-GEN-STATUS");
        assert_eq!(
            ctx.get_settings().monitors.mlm2pro.web_api.web_api_user_id,
            999
        );
        assert_eq!(
            ctx.snapshot().snackbar.as_ref().map(|s| s.0.as_str()),
            Some("NEWER-GEN-SNACKBAR")
        );

        mock.abort();
    }

    /// DEF-05 regression: a stale-generation handshake task already in flight (slow
    /// WebAPI fetch) must not overwrite `lm_status`, WebAPI settings, or
    /// snackbars belonging to a newer connection generation when it completes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_handshake_completion_after_gen_bump_does_not_clobber_newer_state() {
        let (_guard, dir) = temp_test_dir("def05-stale-complete");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);

        // Mock: accepts one connection, signals readiness, holds ~600 ms, then
        // drops it so the in-flight TLS fetch errors out deterministically.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let (ready_tx, mut ready_rx) = tokio::sync::watch::channel(false);
        let mock = tokio::spawn(async move {
            if let Ok((held, _)) = listener.accept().await {
                let _ = ready_tx.send(true);
                tokio::time::sleep(Duration::from_millis(600)).await;
                drop(held);
            }
        });

        ctx.update_settings(|s| {
            s.monitors.mlm2pro.web_api.web_api_url = format!("https://127.0.0.1:{port}/");
        });
        let mgr = BluetoothManager::new(ctx.clone());
        let conn_gen = mgr.connection_gen.load(Ordering::SeqCst);

        let payload: Vec<u8> = vec![2, 0, 0x2a, 0x00, 0x00, 0x00];
        let task = {
            let mgr = mgr.clone();
            let payload = payload.clone();
            tokio::spawn(async move {
                mgr.handle_handshake_write_response(&payload, conn_gen)
                    .await;
            })
        };

        // Wait until the fetch is actually in flight (mock accepted).
        tokio::time::timeout(Duration::from_secs(2), async {
            while !*ready_rx.borrow_and_update() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fetch must reach the mock");

        // Newer connection generation takes over and writes its own markers.
        mgr.connection_gen.fetch_add(1, Ordering::SeqCst);
        ctx.set_lm_status("NEWER-GEN-STATUS");
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.web_api.web_api_code = "NEWER-GEN-CODE".to_string();
        });
        ctx.show_snackbar("NEWER-GEN-SNACKBAR", 5);

        // Let the stale task finish (mock drops at ~600 ms; fetch errors out).
        tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("stale handshake task must finish")
            .unwrap();

        let snap = ctx.snapshot();
        assert_eq!(
            snap.lm_status, "NEWER-GEN-STATUS",
            "stale handshake completion must not overwrite lm_status"
        );
        assert_eq!(
            ctx.get_settings().monitors.mlm2pro.web_api.web_api_code,
            "NEWER-GEN-CODE"
        );
        assert_eq!(
            snap.snackbar.as_ref().map(|s| s.0.as_str()),
            Some("NEWER-GEN-SNACKBAR")
        );

        let _ = mock.await;
    }

    /// DEF-05 regression: repeated type-2 WRITE_RESPONSEs on the SAME
    /// connection generation must not launch concurrent handshake tasks (racing
    /// `fetch_user_code` / interleaved CONFIG writes). The second response is
    /// skipped while the first handshake is in flight; the slot is released when
    /// the owning task exits so a later response can fetch again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn duplicate_type2_responses_do_not_launch_concurrent_handshake() {
        let (_guard, dir) = temp_test_dir("def05-dedup");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);

        // Mock counts accepted connections; holds each ~500 ms so the fetch
        // stays in flight across both dispatches.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_mock = accepts.clone();
        let mock = tokio::spawn(async move {
            while let Ok((held, _)) = listener.accept().await {
                accepts_mock.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(500)).await;
                drop(held);
            }
        });

        ctx.update_settings(|s| {
            s.monitors.mlm2pro.web_api.web_api_url = format!("https://127.0.0.1:{port}/");
        });
        let mgr = BluetoothManager::new(ctx.clone());
        let conn_gen = mgr.connection_gen.load(Ordering::SeqCst);
        let payload: Vec<u8> = vec![2, 0, 0x2a, 0x00, 0x00, 0x00];

        // Two type-2 responses on the SAME generation, back to back.
        mgr.handle_write_response(&payload, conn_gen).await;
        mgr.handle_write_response(&payload, conn_gen).await;

        // Poll for the first fetch (a loaded CI runner can be slower than
        // the mock's clock), then give any duplicate a chance to show.
        tokio::time::timeout(Duration::from_secs(3), async {
            while accepts.load(Ordering::SeqCst) < 1 {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("the first type-2 response starts the fetch");
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            1,
            "duplicate type-2 response must not launch a concurrent handshake fetch"
        );

        // A NEW response must be able to fetch once the first handshake
        // task is gone and the slot is released. Fire it repeatedly — a
        // response while the slot is still claimed is ignored, which is the
        // dedup working — so the task's lifetime on a slow runner cannot
        // wedge the test.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while accepts.load(Ordering::SeqCst) < 2 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "handshake slot must be released when the owning task exits"
            );
            mgr.handle_write_response(&payload, conn_gen).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(accepts.load(Ordering::SeqCst), 2, "no third fetch either");

        mock.abort();
    }

    /// DEF-05 polish: the RAII slot guard held by the detached handshake task
    /// releases the per-generation handshake slot on drop — normal exit, abort, and
    /// panic unwind all run `Drop` — so a generation's slot can never stay
    /// permanently claimed. A stale generation's guard must not release a slot
    /// a newer generation has taken over.
    #[test]
    fn handshake_slot_guard_releases_slot_on_drop() {
        let (_guard, dir) = temp_test_dir("def05-slot-guard");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let mgr = BluetoothManager::new(ctx);

        let gen = mgr.connection_gen.load(Ordering::SeqCst);
        assert!(mgr.claim_handshake_slot(gen), "first claim must succeed");

        // Guard drop (what abort/panic unwind does to the task) releases it.
        {
            let _slot_guard = HandshakeSlotGuard::new(&mgr, gen);
        }
        assert_eq!(
            mgr.handshake_inflight_gen.load(Ordering::SeqCst),
            HANDSHAKE_SLOT_IDLE,
            "guard drop must release the handshake slot"
        );
        assert!(
            mgr.claim_handshake_slot(gen),
            "slot must be claimable again after guard drop"
        );

        // A newer generation takes the slot over; dropping the STALE
        // generation's guard must not release the newer owner's slot.
        let newer_gen = gen + 1;
        assert!(mgr.claim_handshake_slot(newer_gen), "newer gen takes over");
        {
            let _stale_guard = HandshakeSlotGuard::new(&mgr, gen);
        }
        assert_eq!(
            mgr.handshake_inflight_gen.load(Ordering::SeqCst),
            newer_gen,
            "stale guard must not release a newer generation's slot"
        );
        mgr.release_handshake_slot(newer_gen);
        assert_eq!(
            mgr.handshake_inflight_gen.load(Ordering::SeqCst),
            HANDSHAKE_SLOT_IDLE
        );
    }

    /// M1: `[2, 1, ..]` must surface "3RD PARTY TOKEN EXPIRED" even while a handshake task
    /// of the same connection holds the slot, and must leave that slot alone.
    #[tokio::test]
    async fn code_expired_is_reported_while_handshake_is_in_flight() {
        let (_guard, dir) = temp_test_dir("m1-expired");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let mgr = BluetoothManager::new(ctx.clone());
        let gen = mgr.connection_gen.load(Ordering::SeqCst);
        assert!(mgr.claim_handshake_slot(gen));

        mgr.handle_write_response(&[2, 1, 0, 0, 0, 0], gen).await;
        // A unit may be plugged into the computer that runs the tests.
        let usb = crate::launch_monitor::mlm2pro::usb::detect_usb_device_ip().is_some();
        assert_eq!(ctx.snapshot().lm_status, refusal_text(usb).0);
        assert_eq!(mgr.handshake_inflight_gen.load(Ordering::SeqCst), gen);
        assert!(!mgr.may_auto_connect(true), "only when the user asks");
        // The link is let go of, and the reason stays.
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(ctx.snapshot().lm_status, refusal_text(usb).0);
        let gen = mgr.connection_gen.load(Ordering::SeqCst);

        // A rejection from a superseded connection says nothing about this one.
        mgr.connection_gen.fetch_add(1, Ordering::SeqCst);
        ctx.set_lm_status("NEWER-GEN-STATUS");
        mgr.handle_write_response(&[2, 1, 0, 0, 0, 0], gen).await;
        assert_eq!(ctx.snapshot().lm_status, "NEWER-GEN-STATUS");
    }

    /// I1: an handshake task dropped before its first poll still frees the slot. On a
    /// current-thread runtime the spawned task cannot run until we yield, so
    /// shutting the runtime down drops it unpolled.
    #[test]
    fn handshake_slot_is_released_when_the_task_is_never_polled() {
        let (_guard, dir) = temp_test_dir("i1-unpolled");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let mgr = BluetoothManager::new(ctx);
        let gen = mgr.connection_gen.load(Ordering::SeqCst);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(mgr.handle_write_response(&[2, 0, 0x2a, 0, 0, 0], gen));
        assert_eq!(mgr.handshake_inflight_gen.load(Ordering::SeqCst), gen);
        drop(rt);
        assert_eq!(
            mgr.handshake_inflight_gen.load(Ordering::SeqCst),
            HANDSHAKE_SLOT_IDLE
        );
    }

    /// A parsed measurement with every value present and non-zero, like the
    /// one a real shot over Bluetooth carries.
    fn parsed_shot() -> ParsedMeasurement {
        ParsedMeasurement {
            club_head_speed: 100.0,
            ball_speed: 143.0,
            hla: 1.0,
            vla: 12.0,
            spin_axis: 2.0,
            total_spin: 3000.0,
            back_spin: 2998.0,
            side_spin: 105.0,
        }
    }

    #[test]
    fn bluetooth_shot_with_rpt_ball_is_measured() {
        let p = bluetooth_shot_provenance(&parsed_shot(), BallType::ChromeSoftX);
        assert_eq!(p.ball_speed, Provenance::Measured);
        assert_eq!(p.vla, Provenance::Measured);
        assert_eq!(p.hla, Provenance::Measured);
        assert_eq!(p.club_speed, Provenance::Measured);
        assert_eq!(p.total_spin, Provenance::Measured);
        assert_eq!(p.spin_axis, Provenance::Measured);
        // Back and side spin are computed from total and axis over
        // Bluetooth: exact math, so derived.
        assert_eq!(p.back_spin, Provenance::Derived);
        assert_eq!(p.side_spin, Provenance::Derived);
        // Not sent over Bluetooth; no MLM2PRO path has face or loft.
        assert_eq!(p.club_path, Provenance::Missing);
        assert_eq!(p.attack_angle, Provenance::Missing);
        assert_eq!(p.face_angle, Provenance::Missing);
        assert_eq!(p.loft, Provenance::Missing);
    }

    #[test]
    fn bluetooth_shot_with_premium_ball_marks_spin_estimated() {
        let p = bluetooth_shot_provenance(&parsed_shot(), BallType::Premium);
        // Everything the unit sends is still its measurement.
        assert_eq!(p.ball_speed, Provenance::Measured);
        assert_eq!(p.vla, Provenance::Measured);
        assert_eq!(p.hla, Provenance::Measured);
        assert_eq!(p.club_speed, Provenance::Measured);
        // Only the spin loses its measurement without the RPT ball.
        assert_eq!(p.total_spin, Provenance::Estimated);
        assert_eq!(p.spin_axis, Provenance::Estimated);
        assert_eq!(p.back_spin, Provenance::Derived);
        assert_eq!(p.side_spin, Provenance::Derived);
    }

    #[test]
    fn bluetooth_shot_zero_spin_is_missing() {
        let mut parsed = parsed_shot();
        parsed.total_spin = 0.0;
        parsed.back_spin = 0.0;
        parsed.side_spin = 0.0;
        let p = bluetooth_shot_provenance(&parsed, BallType::ChromeSoftX);
        // Zero total spin: nothing was measured for any spin field.
        assert_eq!(p.total_spin, Provenance::Missing);
        assert_eq!(p.spin_axis, Provenance::Missing);
        assert_eq!(p.back_spin, Provenance::Missing);
        assert_eq!(p.side_spin, Provenance::Missing);
        // The rest of the shot is untouched.
        assert_eq!(p.ball_speed, Provenance::Measured);
        assert_eq!(p.club_speed, Provenance::Measured);
    }

    #[test]
    fn bluetooth_shot_angles_keep_their_sign() {
        // HLA is negative for every shot to the left and 0 straight, and
        // VLA can be 0 or negative (a topped shot): none of those is
        // "absent", so they stay the unit's measurement.
        let mut parsed = parsed_shot();
        parsed.hla = -3.2;
        let p = bluetooth_shot_provenance(&parsed, BallType::ChromeSoftX);
        assert_eq!(p.hla, Provenance::Measured);

        let mut parsed = parsed_shot();
        parsed.hla = 0.0;
        let p = bluetooth_shot_provenance(&parsed, BallType::ChromeSoftX);
        assert_eq!(p.hla, Provenance::Measured);

        let mut parsed = parsed_shot();
        parsed.vla = -1.0;
        let p = bluetooth_shot_provenance(&parsed, BallType::ChromeSoftX);
        assert_eq!(p.vla, Provenance::Measured);
    }

    #[test]
    fn bluetooth_shot_without_ball_speed_has_no_angles() {
        // No ball speed: there was no shot, so the angles go with it.
        let mut parsed = parsed_shot();
        parsed.ball_speed = 0.0;
        let p = bluetooth_shot_provenance(&parsed, BallType::ChromeSoftX);
        assert_eq!(p.ball_speed, Provenance::Missing);
        assert_eq!(p.vla, Provenance::Missing);
        assert_eq!(p.hla, Provenance::Missing);
    }

    #[test]
    fn pureplay_recorded_round_accepts_a_left_shot_over_bluetooth() {
        use crate::pureplay::session::encode_shot;
        use crate::pureplay::wire::{self, Decoded, FrameDecoder, Message};

        // Every shot to the left carries a negative HLA; the recorded
        // round needs the measured HLA and must not refuse it.
        let mut parsed = parsed_shot();
        parsed.hla = -3.2;
        let msg = bluetooth_shot_message(1, false, &parsed, BallType::ChromeSoftX);
        let frames = encode_shot(&msg, 1, true).expect("a left shot is still measured");

        let mut out = Vec::new();
        FrameDecoder::new().push(&frames.ball, &mut out);
        let Decoded::Frame(wire::BALL_DATA, payload) = &out[0] else {
            panic!("not a ball frame")
        };
        let Message::BallData(ball) = wire::decode(wire::BALL_DATA, payload).unwrap() else {
            panic!("not ball data")
        };
        // The negative HLA is in the frame.
        assert_ne!(ball.valid & wire::BALL_HLA, 0);
        assert_eq!(
            ball.valid,
            wire::BALL_SPEED
                | wire::BALL_VLA
                | wire::BALL_HLA
                | wire::BALL_TOTAL_SPIN
                | wire::BALL_SPIN_AXIS
        );
    }

    #[test]
    fn pureplay_recorded_round_accepts_a_bluetooth_shot() {
        use crate::pureplay::session::encode_shot;
        use crate::pureplay::wire::{self, Decoded, FrameDecoder, Message};

        let msg = bluetooth_shot_message(1, false, &parsed_shot(), BallType::ChromeSoftX);
        // The recorded round accepts the shot: ball speed and HLA are the
        // unit's measurement, so the strict filter has what it needs.
        let frames = encode_shot(&msg, 1, true).expect("a measured shot goes out");

        let mut out = Vec::new();
        FrameDecoder::new().push(&frames.ball, &mut out);
        let Decoded::Frame(wire::BALL_DATA, payload) = &out[0] else {
            panic!("not a ball frame")
        };
        let Message::BallData(ball) = wire::decode(wire::BALL_DATA, payload).unwrap() else {
            panic!("not ball data")
        };
        // Every measured value is in; the derived back and side spin are
        // left out in favour of the measured total and axis pair.
        assert_eq!(
            ball.valid,
            wire::BALL_SPEED
                | wire::BALL_VLA
                | wire::BALL_HLA
                | wire::BALL_TOTAL_SPIN
                | wire::BALL_SPIN_AXIS
        );
        assert_eq!(ball.estimated, None);

        // The club frame carries only the measured club speed: Bluetooth
        // sends no path, attack angle, face or loft.
        let club = frames.club.expect("a club frame with the measured speed");
        let mut out = Vec::new();
        FrameDecoder::new().push(&club, &mut out);
        let Decoded::Frame(wire::CLUB_DATA, payload) = &out[0] else {
            panic!("not a club frame")
        };
        let Message::ClubData(club) = wire::decode(wire::CLUB_DATA, payload).unwrap() else {
            panic!("not club data")
        };
        assert_eq!(club.valid, wire::CLUB_SPEED);
        assert_eq!(club.estimated, None);
    }

    #[test]
    fn pureplay_open_connect_gets_the_measured_bluetooth_shot() {
        // A Bluetooth shot over OpenConnect to Pureplay: the JSON cannot
        // mark estimates, so the derived back and side spin are left out
        // and the club carries only its measured speed — Bluetooth sends
        // no club path or attack angle, and that is fine.
        let msg = bluetooth_shot_message(1, false, &parsed_shot(), BallType::ChromeSoftX);
        let json = msg
            .pureplay_oc_json()
            .expect("the shot goes out")
            .expect("it serializes");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["BallData"]["Speed"], 143.0);
        assert_eq!(v["BallData"]["TotalSpin"], 3000.0);
        assert_eq!(v["BallData"]["SpinAxis"], 2.0);
        assert!(v["BallData"].get("BackSpin").is_none());
        assert!(v["BallData"].get("SideSpin").is_none());
        assert_eq!(v["ClubData"]["Speed"], 100.0);
        assert!(v["ClubData"].get("Path").is_none());
        assert!(v["ClubData"].get("AngleOfAttack").is_none());
    }

    #[test]
    fn discovery_recovery_matches_timeout_and_failure() {
        assert!(should_recover_discovery_error(
            "service discovery timed out after 15s"
        ));
        assert!(should_recover_discovery_error(
            "service discovery failed: not connected"
        ));
        assert!(should_recover_discovery_error(
            "BLE connect/discovery timed out after 30s"
        ));
        assert!(!should_recover_discovery_error(
            "the device dropped the link"
        ));
        assert!(!should_recover_discovery_error("could not connect"));
    }
}
