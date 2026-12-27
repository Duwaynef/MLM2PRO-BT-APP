//! Phase A BLE discovery, GATT handshake, reconnect route selection, and
//! notification loop dispatch.

use crate::ble::{
    open_link_with, peripheral_local_name, peripheral_name, read_gap_name, FreshNameWait, LinkSpec,
    Needed, ScanOptions,
};
use crate::launch_monitor::mlm::auto;
use crate::launch_monitor::mlm::gatt_table::NATIVE_OR_V3;
use crate::launch_monitor::mlm2pro::filter::native_wifi_filter;
use crate::launch_monitor::mlm2pro::native_format::{
    derive_native_session_seed, native_scramble_bytes, native_unscramble_bytes, parse_ble_alert,
    parse_client_ip_address, parse_dev_conn, parse_legacy_wifi_scan, parse_nul_terminated_ascii,
    parse_signal_strength, parse_version_and_battery, BleAlert, ConnectionType,
};
use crate::launch_monitor::mlm2pro::Mlm2ProContext;
use crate::settings::RapsodoModel;
use btleplug::api::Peripheral as _;
use btleplug::platform::Peripheral;
use futures::StreamExt;
use std::sync::atomic::Ordering;
use tokio::time::{sleep, Duration};

use super::direct_ap::{direct_ap_action, DirectApAction};
use super::gatt::{
    extract_native_characteristics, gatt_disconnect, gatt_read, NativeDeviceChars,
    GATT_CONNECT_TIMEOUT, GATT_DISCOVER_TIMEOUT, GATT_SUBSCRIBE_TIMEOUT,
    NATIVE_AVAILABLE_NETS_UUID, NATIVE_CLIENT_IP_UUID, NATIVE_DEV_CONN_UUID,
    NATIVE_INFO_ALERTS_UUID, NATIVE_SIGNAL_STRENGTH_UUID, NATIVE_VERSION_BATTERY_UUID,
};
use super::mdns::resolve_mdns_device_ip;
use super::provisioning::{is_mlm2_uninit_sentinel, is_valid_device_serial};
use super::{
    NativeWifiManager, BLE_ACTIVATION_TIMEOUT, BLE_SESSION_TIMEOUT, MDNS_RECOVERY_TIMEOUT,
};

/// Build the FW 4.x `serial2_<partnerId>` handshake payload.
///
/// The static partner ID is unscrambled at call time from [`crate::launch_monitor::mlm2pro::bootstrap::static_peer_id`]
/// and is never logged. Result is 44 bytes (`serial2_` + 36-char UUID), no NUL terminator.
pub(super) fn build_v2_serial_cmd() -> Result<Vec<u8>, String> {
    let pid =
        crate::launch_monitor::mlm2pro::bootstrap::static_peer_id().map_err(|e| e.to_string())?;
    Ok(format!("serial2_{pid}").into_bytes())
}

/// The LAN IP to dial: trimmed, and neither empty nor `0.0.0.0`.
///
/// There is no fallback to the unit's hotspot address `192.168.35.1`: in
/// [`WifiMode::LocalNetwork`](crate::launch_monitor::mlm2pro::WifiMode) this
/// computer is not on that network.
pub(crate) fn resolve_connect_ip(raw_ip: Option<&str>) -> Option<String> {
    raw_ip
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0.0.0.0")
        .map(str::to_string)
}

/// How long the scan keeps running for a fresh advertisement of the best
/// candidate's name.
const FRESH_ADVERT_TIMEOUT: Duration = Duration::from_secs(4);

/// A local name must be at least this long to seed the session key.
const MIN_SESSION_KEY_NAME_LEN: usize = 4;

/// How long one scan looks for a unit.
const SCAN_WINDOW: Duration = Duration::from_secs(12);

/// The session key needs the advertised name, and only a running scan can
/// deliver it: the name is in the scan response, which on Windows arrives
/// after the advertisement that the unit is recognized by, and a connected
/// unit does not advertise at all.
const FRESH_NAME: FreshNameWait = FreshNameWait {
    timeout: FRESH_ADVERT_TIMEOUT,
    min_len: MIN_SESSION_KEY_NAME_LEN,
};

/// Connect and discover: done once the activation/session pair is known, or
/// a V3 set (an MLM2PRO on the V3 firmware, handed to the V3 engine).
const LINK_SPEC: LinkSpec<'static> = LinkSpec {
    needed: Needed::AnyOf(&NATIVE_OR_V3),
    connect_timeout: GATT_CONNECT_TIMEOUT,
    discover_timeout: GATT_DISCOVER_TIMEOUT,
};

/// The advertised name, if the session key can be derived from it.
async fn usable_local_name(p: &Peripheral) -> Option<String> {
    peripheral_local_name(p)
        .await
        .filter(|n| n.len() >= MIN_SESSION_KEY_NAME_LEN)
}

/// Read the GATT GAP Device Name (`0x2A00`) as the session-key fallback when
/// neither the pre-connect nor a fresh advertisement carries a usable
/// `local_name`. The device names itself the same way in both.
async fn read_gap_device_name(p: &Peripheral) -> Option<String> {
    read_gap_name(p)
        .await
        .filter(|name| name.len() >= MIN_SESSION_KEY_NAME_LEN)
}

/// In AP mode with auto-provisioning enabled and a non-empty SSID, provision
/// Wi-Fi instead of dialing the direct-AP address.
pub(super) fn should_auto_provision_from_ap(
    mode: Option<ConnectionType>,
    auto_provision_wifi: bool,
    ssid: &str,
) -> bool {
    matches!(mode, Some(ConnectionType::Ap)) && auto_provision_wifi && !ssid.trim().is_empty()
}

/// Whether a unit in AP mode has to wait for the user to send it the home Wi-Fi
/// settings. It reports no LAN address then, and dialing its hotspot address
/// instead only loops on `RHOST CONNECT FAILED`.
pub(super) fn ap_mode_needs_wifi_setup(mode: Option<ConnectionType>, lan_ip: Option<&str>) -> bool {
    matches!(mode, Some(ConnectionType::Ap)) && lan_ip.is_none()
}

/// Recovery route chosen in [`NativeWifiManager::connect_and_setup`] when the
/// scrambled `ClientIpAddress` (0x0034) cannot be unscrambled in Client mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconnectRoute {
    /// Dial the remembered LAN address straight away (no Wi-Fi re-join).
    CachedLan(String),
    /// Nothing usable is cached; auto-provisioning is configured as fallback.
    ProvisionWifi,
    /// A valid serial is known, but neither a cached IP nor auto-provisioning is configured.
    ManualSetup,
    /// No serial resolved, so no remembered device can be targeted.
    NoSerial,
}

/// Pure decision function for Client-mode reconnect recovery.
///
/// `serial` comes from the scrambled `0x003a` handshake or the advertised BLE
/// name; `cached_ip` from `KmsCache.<serial>.last_known_ip`.
pub fn choose_reconnect_route(
    serial: Option<&str>,
    cached_ip: &str,
    auto_provision_wifi: bool,
    wifi_ssid: &str,
) -> ReconnectRoute {
    let serial = serial.map(str::trim).filter(|s| !s.is_empty());
    let ip = cached_ip.trim();
    let usable_ip = !ip.is_empty() && ip != "0.0.0.0";

    match serial {
        Some(_) if usable_ip => ReconnectRoute::CachedLan(ip.to_string()),
        Some(_) if auto_provision_wifi && !wifi_ssid.trim().is_empty() => {
            ReconnectRoute::ProvisionWifi
        }
        Some(_) => ReconnectRoute::ManualSetup,
        None => ReconnectRoute::NoSerial,
    }
}

impl NativeWifiManager {
    pub(super) async fn discover_inner(&self, session_gen: u64) -> anyhow::Result<()> {
        let filter = native_wifi_filter(&self.ctx.get_settings().monitors.mlm2pro);
        // MLM Auto: the other model is detected and remembered, never
        // handshaked. The sightings track what the scan saw, by name.
        let auto_scan = self.ctx.get_settings().monitors.rapsodo_model == RapsodoModel::Auto;
        let mut sightings = auto::Sightings::default();

        // A `BlueZ*` GAP name alone never short-circuits the scan; see `MatchStrength`.
        let Some(known) = self.central.known_devices(&filter).await? else {
            self.ctx
                .logger
                .warn("Native BLE: Bluetooth adapter not found.");
            self.ctx.set_lm_status("NO BLUETOOTH ADAPTER");
            return Ok(());
        };
        for (strength, p) in known {
            if self.is_cancelled_for(session_gen) {
                return Ok(());
            }
            if !strength.is_confident() {
                continue;
            }
            let name = peripheral_name(&p).await;
            self.ctx.logger.info(format!(
                "Native BLE: Found known device: {}",
                crate::launch_monitor::mlm::v3::trace::mask_serial_names(&name)
            ));
            if auto_scan && auto::screen_known(&self.ctx, &p, &name, RapsodoModel::Mlm2Pro).await {
                continue;
            }
            if self.connect_and_setup(p, session_gen).await {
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

        if self.is_cancelled_for(session_gen) {
            return Ok(());
        }

        self.ctx.logger.info("Native BLE: Scanning for devices...");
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
            fresh_name: Some(FRESH_NAME),
            ..ScanOptions::default()
        };
        let best = self
            .central
            .find_device_with(
                &filter,
                SCAN_WINDOW,
                || self.is_cancelled_for(session_gen),
                &mut options,
            )
            .await?;

        if self.is_cancelled_for(session_gen) {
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
                "Native BLE: Found device: {} ({strength:?})",
                crate::launch_monitor::mlm::v3::trace::mask_serial_names(&name)
            ));
            if auto_scan
                && auto::screen_best(&self.ctx, &p, &name, &sightings, RapsodoModel::Mlm2Pro).await
            {
                return Ok(());
            }
            let _ = self.connect_and_setup(p, session_gen).await;
        } else {
            self.ctx
                .logger
                .warn("Native BLE: No matching MLM2PRO device found.");
            if !self.any_transport_connected() {
                self.ctx.set_lm_status("NOT CONNECTED");
            }
        }

        Ok(())
    }

    pub(super) async fn connect_and_setup(&self, p: Peripheral, session_gen: u64) -> bool {
        if self.is_cancelled_for(session_gen) {
            return false;
        }

        let display_name = peripheral_name(&p).await;
        let local_name = usable_local_name(&p).await;
        // Short on purpose: the banner is one line, and the device name is
        // the part the ellipsis cuts when the line is too narrow.
        self.ctx.set_lm_status(format!(
            "CONNECTING: {}",
            crate::launch_monitor::mlm::v3::trace::mask_serial_names(&display_name)
        ));
        self.ctx.logger.info(format!(
            "Native BLE: Connecting to {}",
            crate::launch_monitor::mlm::v3::trace::mask_serial_names(&display_name)
        ));

        // The shared connect-and-discover; a failure closes the link. A
        // disconnect while it runs drops the new link at once.
        let cancelled = async {
            while !self.is_cancelled_for(session_gen) {
                sleep(Duration::from_millis(100)).await;
            }
        };
        let opened = tokio::select! {
            result = open_link_with(&p, &LINK_SPEC, &self.ctx.logger) => result,
            () = cancelled => {
                self.ctx.logger.debug(
                    "Native BLE: disconnect requested during connect - dropping the new GATT link",
                );
                let _ = gatt_disconnect(&p).await;
                return false;
            }
        };
        if let Err(e) = opened {
            let e = format!("{e:#}");
            self.ctx.logger.error(format!(
                "Native BLE: Connect failed for {}: {e}",
                crate::launch_monitor::mlm::v3::trace::mask_serial_names(&display_name)
            ));
            if crate::ble::is_service_discovery_timeout(&e) {
                *self
                    .discovery_timeout_mac
                    .lock()
                    .unwrap_or_else(|x| x.into_inner()) = Some(p.address().to_string());
            }
            return false;
        }

        *self.stale_bond.lock().unwrap_or_else(|e| e.into_inner()) =
            crate::ble::StaleBondRetry::new();
        if self.is_cancelled_for(session_gen) {
            let _ = gatt_disconnect(&p).await;
            return false;
        }

        let chars = extract_native_characteristics(&p);
        if chars.activation.is_none() || chars.session.is_none() {
            // An MLM2PRO on the V3 firmware: nothing was written; this
            // driver runs its V3 engine for it (`mlm::v3::takeover`).
            let discovered: Vec<_> = p.characteristics().into_iter().map(|c| c.uuid).collect();
            if crate::launch_monitor::mlm::v3::adopt_v3_unit(
                &self.ctx,
                &discovered,
                &self.v3_takeover,
            ) {
                let _ = gatt_disconnect(&p).await;
                return true;
            }
            self.ctx
                .logger
                .error("Native BLE: Required native activation/session characteristics missing.");
            let _ = gatt_disconnect(&p).await;
            return false;
        }
        self.diag_log(|| {
            let missing = native_wifi_filter(&self.ctx.get_settings().monitors.mlm2pro)
                .missing_characteristics(p.characteristics().into_iter().map(|c| c.uuid));
            format!("Native BLE [diag]: characteristics not offered by the device: {missing:?}")
        });
        self.diag_log(|| {
            format!(
                "Native BLE [diag]: chars activation={:?}, session={:?}, conn_net={:?}, change_conn={:?}, avail_nets={:?}, client_ip={:?}, alerts={:?}, dev_conn={:?}, serial={:?}",
                chars.activation.as_ref().map(|c| c.properties),
                chars.session.as_ref().map(|c| c.properties),
                chars.connect_network.as_ref().map(|c| c.properties),
                chars.change_dev_conn.as_ref().map(|c| c.properties),
                chars.available_nets.as_ref().map(|c| c.properties),
                chars.client_ip.as_ref().map(|c| c.properties),
                chars.info_alerts.as_ref().map(|c| c.properties),
                chars.dev_conn.as_ref().map(|c| c.properties),
                chars.serial.as_ref().map(|c| c.properties),
            )
        });

        {
            let mut state = self.lock_session();
            state.peripheral = Some(p.clone());
            state.chars = Some(chars.clone());
            state.session_seed = None;
            state.connected_serial = None;
            state.features = Default::default();
            state.scan_assembler.reset();
        }

        // 1. Subscribe the 4 verified CCCs and start the listener BEFORE the
        // activation/seed writes so failure alerts on 0x0031 are never missed.
        self.subscribe_native(&p, &chars).await;
        self.spawn_notification_loop(p.clone());

        if self.is_cancelled_for(session_gen) {
            self.cleanup_ble_only().await;
            return false;
        }

        // 2. Activation handshake: "rapsodo\0" plain to 0x0022 + one-shot
        // VersionAndBattery (0x0037) read, bounded by BLE_ACTIVATION_TIMEOUT.
        let activation_ok = match tokio::time::timeout(BLE_ACTIVATION_TIMEOUT, async {
            if let Some(activation_c) = &chars.activation {
                if !self.write_char(&p, activation_c, b"rapsodo\0").await {
                    self.ctx
                        .logger
                        .error("Native BLE: Failed to write vendor activation.");
                    return false;
                }
            }
            sleep(Duration::from_millis(200)).await;

            if let Some(vb_c) = &chars.version_battery {
                if let Ok(vb_bytes) = gatt_read(&p, vb_c).await {
                    match parse_version_and_battery(&vb_bytes) {
                        Ok(info) => {
                            self.ctx.logger.info(format!(
                                "Native BLE: HW {} FW {} Battery {}% (uninit={})",
                                info.hw_version,
                                info.fw_version,
                                info.battery_pct,
                                info.is_uninitialized
                            ));
                            self.ctx.set_lm_battery(info.battery_pct);
                            self.ctx.set_native_fw_version(&info.fw_version);
                            self.lock_session().features = info.features;
                            self.diag_log(|| {
                                format!(
                                    "Native BLE [diag]: features={:?}, bp_device={}",
                                    info.features, info.is_bp_device
                                )
                            });
                        }
                        Err(e) => self
                            .ctx
                            .logger
                            .warn(format!("Native BLE: VersionAndBattery parse warning: {e}")),
                    }
                }
            }
            true
        })
        .await
        {
            Ok(true) => true,
            Ok(false) => false,
            Err(_) => {
                self.ctx.logger.error(format!(
                    "Native BLE: Activation (handshake + version read) timed out after {}s",
                    BLE_ACTIVATION_TIMEOUT.as_secs()
                ));
                false
            }
        };
        if !activation_ok || self.is_cancelled_for(session_gen) {
            self.cleanup_ble_only().await;
            return false;
        }

        // 3. Generate dynamic session key from the advertised BLE local_name
        // (never from a D-Bus path or platform UUID fallback) and write it to 0x0020.
        // The scan waits for the name; if it never came, fall back to the GATT GAP
        // Device Name (0x2A00) before failing the session-key derivation.
        let mut advertised_name = local_name;
        if advertised_name.is_none() {
            advertised_name = usable_local_name(&p).await;
        }
        if advertised_name.is_none() {
            advertised_name = read_gap_device_name(&p).await;
            if advertised_name.is_some() {
                self.ctx
                    .logger
                    .info("Native BLE: session key derived from the GATT GAP Device Name (0x2A00)");
            }
        }
        let Some(advertised_name) = advertised_name else {
            self.ctx.logger.error(format!(
                "Native BLE: Cannot derive session key for {} — advertised local_name and GATT Device Name are both missing or shorter than 4 bytes",
                crate::launch_monitor::mlm::v3::trace::mask_serial_names(&display_name)
            ));
            self.cleanup_ble_only().await;
            return false;
        };

        let (session_seed, exchange_packet) = match derive_native_session_seed(&advertised_name) {
            Ok(pair) => pair,
            Err(e) => {
                self.ctx
                    .logger
                    .error(format!("Native BLE: Session key derivation failed: {e}"));
                self.cleanup_ble_only().await;
                return false;
            }
        };
        let seed_write_ok = match tokio::time::timeout(BLE_SESSION_TIMEOUT, async {
            match &chars.session {
                Some(enc_c) => self.write_char(&p, enc_c, &exchange_packet).await,
                None => true,
            }
        })
        .await
        {
            Ok(true) => true,
            Ok(false) => {
                self.ctx
                    .logger
                    .error("Native BLE: Failed to write key exchange packet.");
                false
            }
            Err(_) => {
                self.ctx.logger.error(format!(
                    "Native BLE: Key exchange write timed out after {}s",
                    BLE_SESSION_TIMEOUT.as_secs()
                ));
                false
            }
        };
        if !seed_write_ok || self.is_cancelled_for(session_gen) {
            self.cleanup_ble_only().await;
            return false;
        }
        self.lock_session().session_seed = Some(session_seed);
        sleep(Duration::from_millis(1000)).await;

        if self.is_cancelled_for(session_gen) {
            self.cleanup_ble_only().await;
            return false;
        }

        // 4. Scrambled Serial / Peer handshake (0x003a): FW 4.x+ expects
        // `serial2_<staticPartnerId>`; plain partner ID is never logged.
        let mut handshake_serial: Option<String> = None;
        if let Some(serial_c) = &chars.serial {
            let use_v2 = self.lock_session().features.v2_join_blob;
            let serial_cmd: Option<Vec<u8>> = if use_v2 {
                match build_v2_serial_cmd() {
                    Ok(cmd) => Some(cmd),
                    Err(e) => {
                        self.ctx.logger.warn(format!(
                            "Native BLE: serial2 handshake skipped (partner id unavailable: {e})"
                        ));
                        None
                    }
                }
            } else {
                Some(b"serial\0".to_vec())
            };
            if let Some(cmd) = serial_cmd {
                if let Ok(enc_req) = native_scramble_bytes(&cmd, &session_seed) {
                    if self.write_char(&p, serial_c, &enc_req).await {
                        sleep(Duration::from_millis(200)).await;
                        if let Ok(enc_resp) = gatt_read(&p, serial_c).await {
                            if let Ok(pt) = native_unscramble_bytes(&enc_resp, &session_seed) {
                                let serial = parse_nul_terminated_ascii(&pt);
                                if !serial.is_empty() {
                                    self.ctx.logger.debug(
                                        "Native BLE: Serial/partner handshake verified (scrambled link active)",
                                    );
                                    if is_valid_device_serial(&serial) {
                                        handshake_serial = Some(serial);
                                    } else {
                                        self.diag_log(|| {
                                            "Native BLE [diag]: 0x003a reply rejected (unusable serial payload)"
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if self.is_cancelled_for(session_gen) {
            self.cleanup_ble_only().await;
            return false;
        }

        // 5. Resolve device serial: prefer scrambled 0x003a reply, falling back
        // to the advertised BLE local name.
        let name_serial =
            crate::launch_monitor::mlm2pro::bootstrap::extract_serial_from_device_name(
                &advertised_name,
            );
        let resolved_serial = handshake_serial.or(name_serial);
        if let Some(s) = resolved_serial {
            self.lock_session().connected_serial = Some(s.clone());
            self.ctx.logger.debug(format!(
                "Native BLE: resolved device serial {}",
                crate::launch_monitor::mlm::v3::trace::pseudonym(&s)
            ));
        } else {
            self.diag_log(|| {
                "Native BLE [diag]: Could not resolve device serial (handshake and BLE name both unusable)"
            });
        }

        // 6. Read DevConn (0x0040)
        let mut dev_conn_mode = None;
        if let Some(dev_conn_c) = &chars.dev_conn {
            if let Ok(enc_dc) = gatt_read(&p, dev_conn_c).await {
                if let Ok(pt) = native_unscramble_bytes(&enc_dc, &session_seed) {
                    if let Ok(state) = parse_dev_conn(&pt) {
                        self.ctx.logger.debug(format!(
                            "Native BLE: DevConn mode={:?}, rhost={:?}, stream={:?}, cmd={:?}",
                            state.conn_type,
                            state.rhost_status,
                            state.stream_status,
                            state.cmd_iface
                        ));
                        dev_conn_mode = Some(state.conn_type);
                    }
                }
            }
        }

        if self.is_cancelled_for(session_gen) {
            self.cleanup_ble_only().await;
            return false;
        }

        if self.is_choosing_wifi() {
            self.ctx.set_lm_status("CHOOSE A WI-FI NETWORK");
            return true;
        }
        self.open_data_plane(&p, &chars, session_seed, dev_conn_mode, session_gen)
            .await
    }

    /// Steps 7 and 8 of the connect flow: from an scrambled Bluetooth link to
    /// the connection over Wi-Fi.
    pub(super) async fn open_data_plane(
        &self,
        p: &Peripheral,
        chars: &NativeDeviceChars,
        session_seed: [u8; 32],
        dev_conn_mode: Option<ConnectionType>,
        session_gen: u64,
    ) -> bool {
        // 7. Direct Connect (MLM2PRO hotspot) replaces the whole home-Wi-Fi
        // flow: switch the unit to AP mode, read its hotspot phrase, join
        // it from this computer, and only then dial `192.168.35.1`.
        let wifi_mode = self
            .ctx
            .get_settings()
            .monitors
            .mlm2pro
            .native_wifi
            .wifi_mode;
        let action = direct_ap_action(wifi_mode, dev_conn_mode);
        if action != DirectApAction::LocalNetwork {
            return self
                .run_direct_ap(p, chars, session_seed, session_gen, action)
                .await;
        }

        // 8. Handover to data-plane transport (AP auto-provision -> ClientIpAddress ->
        // cached IP / mDNS recovery -> Wi-Fi setup).
        let settings = self.ctx.get_settings();

        if should_auto_provision_from_ap(
            dev_conn_mode,
            settings.monitors.mlm2pro.native_wifi.auto_provision_wifi,
            &settings.monitors.mlm2pro.native_wifi.wifi_ssid,
        ) {
            self.ctx.logger.info(
                "Native BLE: device in AP mode; auto-provisioning Wi-Fi from configured settings.",
            );
            self.provision_wifi(
                settings.monitors.mlm2pro.native_wifi.wifi_ssid,
                settings.monitors.mlm2pro.native_wifi.wifi_phrase,
            )
            .await;
            return true;
        }

        let quick_conn = self.lock_session().features.quick_connection;
        let raw_ip = if matches!(dev_conn_mode, Some(ConnectionType::Client))
            || dev_conn_mode.is_none()
            || quick_conn
        {
            self.read_client_ip(p, chars, &session_seed).await
        } else {
            None
        };

        if self.is_cancelled_for(session_gen) {
            self.cleanup_ble_only().await;
            return false;
        }

        let resolved_ip = resolve_connect_ip(raw_ip.as_deref());

        // Pause cleanly: the BLE link stays up, so that Settings can scan for
        // networks and send the unit the Wi-Fi settings.
        if ap_mode_needs_wifi_setup(dev_conn_mode, resolved_ip.as_deref()) {
            let ssid = settings.monitors.mlm2pro.native_wifi.wifi_ssid.trim();
            let unsent = !ssid.is_empty();
            let saved = if unsent { "unsent" } else { "no" };
            self.ctx.logger.warn(format!(
                "Native BLE: device is in AP mode and there are {saved} saved Wi-Fi networks - not dialing the direct-AP address; configure Wi-Fi in Settings",
            ));
            crate::launch_monitor::mlm::wifi_prompt::notify_wifi_setup_needed(
                &self.ctx, "MLM2PRO", unsent,
            );
            return true;
        }

        if let Some(ip) = resolved_ip {
            self.ctx.logger.info(format!(
                "Native BLE: Resolved MLM2PRO LAN IP {ip}; connecting data plane..."
            ));
            return self.handover_with_timeout(ip, session_seed).await;
        }

        // Client-mode reconnect IP recovery when scrambled ClientIpAddress (0x0034)
        // cannot be unscrambled (e.g. stale session key on FW 4.x).
        if matches!(dev_conn_mode, Some(ConnectionType::Client)) && raw_ip.is_none() {
            if let Some(serial) = self.connected_serial_snapshot() {
                let cached_ip = self
                    .ctx
                    .get_settings()
                    .monitors
                    .mlm2pro
                    .native_wifi
                    .link_cache
                    .get(&serial)
                    .map(|c| c.last_known_ip.clone())
                    .unwrap_or_default();

                let mut failed_cached_ip: Option<String> = None;

                match choose_reconnect_route(
                    Some(&serial),
                    &cached_ip,
                    settings.monitors.mlm2pro.native_wifi.auto_provision_wifi,
                    &settings.monitors.mlm2pro.native_wifi.wifi_ssid,
                ) {
                    ReconnectRoute::CachedLan(ip) => {
                        // Avoid probing :53560 before handover — a bare TCP
                        // connect/drop can jam FW 4.x's CurveZMQ key server.
                        self.ctx.logger.info(format!(
                            "Native BLE: Reconnecting without reboot via cached LAN IP {ip} (serial {})",
                            crate::launch_monitor::mlm::v3::trace::pseudonym(&serial)
                        ));
                        if self
                            .handover_with_timeout_keep_ble(ip.clone(), session_seed)
                            .await
                        {
                            return true;
                        }
                        if self.is_cancelled_for(session_gen) {
                            self.cleanup_ble_only().await;
                            return false;
                        }
                        self.ctx.logger.warn(format!(
                            "Native BLE: Cached LAN IP {ip} unreachable; falling back to mDNS lookup..."
                        ));
                        failed_cached_ip = Some(ip);
                    }
                    ReconnectRoute::ProvisionWifi => {
                        self.ctx.logger.info(
                            "Native BLE: No cached LAN IP; trying mDNS before Wi-Fi provisioning",
                        );
                    }
                    ReconnectRoute::ManualSetup => {
                        self.diag_log(|| {
                            format!(
                                "Native BLE [diag]: No cached LAN IP for {} and auto-provisioning is disabled; trying mDNS",
                                crate::launch_monitor::mlm::v3::trace::pseudonym(&serial)
                            )
                        });
                    }
                    ReconnectRoute::NoSerial => {
                        self.diag_log(|| {
                            "Native BLE [diag]: No serial resolved; cannot target a remembered device"
                        });
                    }
                }

                if let Some(ip) =
                    tokio::time::timeout(MDNS_RECOVERY_TIMEOUT, resolve_mdns_device_ip(&serial))
                        .await
                        .unwrap_or(None)
                {
                    if self.is_cancelled_for(session_gen) {
                        self.cleanup_ble_only().await;
                        return false;
                    }
                    if failed_cached_ip.as_deref() == Some(ip.as_str()) {
                        self.diag_log(|| {
                            format!(
                                "Native BLE [diag]: mDNS returned the same unreachable IP ({ip}); skipping duplicate dial"
                            )
                        });
                    } else {
                        self.ctx
                            .logger
                            .info("Native BLE: Resolved device IP via mDNS");
                        self.cache_last_known_ip(&serial, &ip);
                        return self.handover_with_timeout(ip, session_seed).await;
                    }
                }
                self.diag_log(|| {
                    "Native BLE [diag]: mDNS and cached last_known_ip both failed; Wi-Fi fallback"
                });
            }
        }

        if self.is_cancelled_for(session_gen) {
            self.cleanup_ble_only().await;
            return false;
        }

        if settings.monitors.mlm2pro.native_wifi.auto_provision_wifi
            && !settings
                .monitors
                .mlm2pro
                .native_wifi
                .wifi_ssid
                .trim()
                .is_empty()
        {
            self.provision_wifi(
                settings.monitors.mlm2pro.native_wifi.wifi_ssid,
                settings.monitors.mlm2pro.native_wifi.wifi_phrase,
            )
            .await;
        } else {
            self.ctx.set_lm_status("WI-FI SETUP NEEDED, OPEN SETTINGS");
            self.ctx.show_snackbar(
                "The MLM2PRO is connected by Bluetooth. Choose your Wi-Fi network in Settings.",
                5,
            );
        }

        true
    }

    pub(super) fn spawn_notification_loop(&self, p: Peripheral) {
        let previous = self
            .notif_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = previous {
            h.abort();
        }

        let mgr = self.clone();
        let handle = tokio::spawn(async move {
            let mut stream =
                match tokio::time::timeout(GATT_SUBSCRIBE_TIMEOUT, p.notifications()).await {
                    Ok(Ok(stream)) => stream,
                    Ok(Err(e)) => {
                        mgr.ctx.logger.error(format!(
                            "Native BLE: Failed to open notification stream: {e}"
                        ));
                        return;
                    }
                    Err(_) => {
                        mgr.ctx
                            .logger
                            .error("Native BLE: Opening notification stream timed out.");
                        return;
                    }
                };

            while let Some(notif) = stream.next().await {
                if mgr.cleaning_up.load(Ordering::SeqCst) {
                    continue;
                }
                let uuid = notif.uuid;
                let value = notif.value;

                if uuid == NATIVE_VERSION_BATTERY_UUID {
                    if let Ok(info) = parse_version_and_battery(&value) {
                        mgr.ctx.set_lm_battery(info.battery_pct);
                        mgr.ctx.set_native_fw_version(&info.fw_version);
                        mgr.lock_session().features = info.features;
                    }
                } else if uuid == NATIVE_SIGNAL_STRENGTH_UUID {
                    if let Some(rssi) = parse_signal_strength(&value) {
                        mgr.ctx.set_lm_rssi(rssi as i16);
                    }
                } else if uuid == NATIVE_AVAILABLE_NETS_UUID {
                    mgr.handle_available_nets_notification(&value);
                } else if uuid == NATIVE_INFO_ALERTS_UUID {
                    mgr.handle_alert_notification(&value).await;
                } else if uuid == NATIVE_CLIENT_IP_UUID {
                    mgr.handle_client_ip_notification(&value);
                } else if uuid == NATIVE_DEV_CONN_UUID {
                    let session_seed = mgr.lock_session().session_seed;
                    if let Some(key) = session_seed {
                        if let Ok(pt) = native_unscramble_bytes(&value, &key) {
                            if let Ok(dc) = parse_dev_conn(&pt) {
                                mgr.ctx.logger.debug(format!(
                                    "Native BLE: DevConn update mode={:?}, rhost={:?}, cmd={:?}",
                                    dc.conn_type, dc.rhost_status, dc.cmd_iface
                                ));
                            }
                        }
                    }
                }
            }

            if !mgr.cleaning_up.load(Ordering::SeqCst) {
                mgr.ctx
                    .logger
                    .warn("Native BLE: Notification stream ended.");
                {
                    let mut state = mgr.lock_session();
                    let is_current = state
                        .peripheral
                        .as_ref()
                        .is_some_and(|stored| stored.id() == p.id());
                    if is_current {
                        state.peripheral = None;
                        state.chars = None;
                        state.session_seed = None;
                        state.connected_serial = None;
                        state.features = Default::default();
                        state.scan_assembler.reset();
                    }
                }
                if !mgr.any_transport_connected() {
                    mgr.ctx.set_lm_status("DISCONNECTED");
                }
            }
        });

        *self.notif_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }

    fn handle_available_nets_notification(&self, value: &[u8]) {
        let (key, paging) = {
            let state = self.lock_session();
            let Some(key) = state.session_seed else {
                return;
            };
            (key, state.features.paging_wifi_search_support)
        };

        let pt = match native_unscramble_bytes(value, &key) {
            Ok(pt) => pt,
            Err(e) => {
                self.diag_log(|| {
                    format!(
                        "Native BLE [diag]: AvailableNetworks unscramble error ({}B): {e}",
                        value.len()
                    )
                });
                return;
            }
        };

        self.diag_log(|| {
            let raw = String::from_utf8_lossy(&pt);
            let cleaned = raw.trim_end_matches('\0');
            format!(
                "Native BLE [diag]: AvailableNetworks chunk ({}B CT -> {}B PT, paging={}, starts_nl={}, ends_nl={})",
                value.len(),
                pt.len(),
                paging,
                cleaned.starts_with('\n'),
                cleaned.ends_with('\n')
            )
        });

        let finished = if paging {
            self.lock_session().scan_assembler.push_chunk(&pt)
        } else {
            Some(parse_legacy_wifi_scan(&pt))
        };

        if let Some(list) = finished {
            let ui_list: Vec<(String, i32)> = list.into_iter().map(|e| (e.ssid, e.rssi)).collect();
            self.ctx.logger.info(format!(
                "Native BLE: Wi-Fi scan found {} network(s)",
                ui_list.len()
            ));
            self.ctx.set_wifi_scan_results(ui_list);
            self.ctx.set_wifi_scanning(false);
        }
    }

    fn handle_client_ip_notification(&self, value: &[u8]) {
        let Some(key) = self.lock_session().session_seed else {
            return;
        };
        if is_mlm2_uninit_sentinel(value) {
            self.diag_log(|| {
                "Native BLE [diag]: ClientIpAddress notify not yet assigned (MLM2 sentinel)"
            });
            return;
        }
        let pt = match native_unscramble_bytes(value, &key) {
            Ok(pt) => pt,
            Err(e) => {
                self.diag_log(|| {
                    format!(
                        "Native BLE [diag]: ClientIpAddress notify unscramble error ({}B): {e}",
                        value.len()
                    )
                });
                return;
            }
        };
        if let Some(ip) = parse_client_ip_address(&pt) {
            self.ctx.set_native_wifi_ip(&ip);
            self.ctx
                .logger
                .info(format!("Native BLE: Client IP updated: {ip}"));
            if let Some(serial) = self.connected_serial_snapshot() {
                self.cache_last_known_ip(&serial, &ip);
            }
            self.provisioning_in_flight.store(false, Ordering::SeqCst);
            if self.may_dial_reported_ip() {
                self.spawn_handover(ip, key);
            }
        } else {
            self.diag_log(|| {
                let preview: Vec<u8> = pt.iter().take(6).copied().collect();
                format!("Native BLE [diag]: ClientIpAddress notify not ready (pt={preview:?})")
            });
        }
    }

    async fn handle_alert_notification(&self, value: &[u8]) {
        self.diag_log(|| {
            format!(
                "Native BLE [diag]: Info/Alert notify ({}B): {:02X?}",
                value.len(),
                value
            )
        });
        let Some(alert) = parse_ble_alert(value) else {
            return;
        };
        match alert {
            BleAlert::ChangeWifiOk => {
                self.ctx.logger.info("Native BLE Alert: EN_CHANGE_WIFI_OK");
                if let Some((p, chars, key)) = self.ble_link_snapshot() {
                    if let Some(ip) = self.read_client_ip(&p, &chars, &key).await {
                        self.provisioning_in_flight.store(false, Ordering::SeqCst);
                        if self.may_dial_reported_ip() {
                            self.spawn_handover(ip, key);
                        }
                    }
                }
            }
            BleAlert::ChangeWifiFail => {
                self.ctx
                    .logger
                    .error("Native BLE Alert: EN_CHANGE_WIFI_FAIL");
                self.provisioning_in_flight.store(false, Ordering::SeqCst);
                self.ctx
                    .set_lm_status("WI-FI FAILED, CHECK NAME AND PASSWORD");
                self.ctx.show_snackbar(
                    "The MLM2PRO could not join your Wi-Fi. Check the network name and password.",
                    5,
                );
            }
            BleAlert::ScrambleFail => {
                self.ctx
                    .set_lm_status("BLUETOOTH ERROR, RESTART THE MLM2PRO");
                self.ctx
                    .logger
                    .error("Native BLE Alert: EN_ENCRYPTION_FAIL");
            }
            BleAlert::HandshakeFail => {
                self.ctx
                    .set_lm_status("CONNECTION FAILED, RESTART THE MLM2PRO");
                self.ctx
                    .logger
                    .error("Native BLE Alert: EN_AUTHENTICATION_FAIL");
            }
            BleAlert::BatteryLow => {
                self.ctx.show_snackbar("The MLM2PRO battery is low.", 4);
            }
            BleAlert::BatteryCritical => {
                self.ctx
                    .show_snackbar("The MLM2PRO battery is almost empty. Charge it now.", 5);
            }
            BleAlert::TemperatureWarning => {
                self.ctx
                    .show_snackbar("The MLM2PRO is too hot. Let it cool down.", 5);
            }
            BleAlert::SleepMode => {
                self.ctx.set_lm_status("DEVICE SLEEPING");
            }
            BleAlert::PoweroffMode => {
                self.ctx.set_lm_status("DEVICE POWERED OFF");
            }
            BleAlert::Other(t, c0, c1) => {
                self.ctx
                    .logger
                    .debug(format!("Native BLE Alert: ({t}, {c0}, {c1})"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_v2_serial_cmd_uses_static_partner_id_not_demo() {
        let cmd = build_v2_serial_cmd().expect("static partner id must unscramble");
        assert_eq!(cmd.len(), 44);
        assert!(!cmd.ends_with(&[0u8]));

        let text = String::from_utf8(cmd).expect("serial2 command must be UTF-8");
        let embedded = text.strip_prefix("serial2_").expect("serial2_ prefix");

        let static_pid =
            crate::launch_monitor::mlm2pro::bootstrap::static_peer_id().expect("static partner id");
        let demo_pid =
            crate::launch_monitor::mlm2pro::bootstrap::peer_id().expect("demo partner id");
        assert_eq!(embedded, static_pid, "must embed STATIC_PARTNER_ID");
        assert_ne!(demo_pid, static_pid, "demo id must differ from static id");
        assert_ne!(embedded, demo_pid, "must not embed the DEMO partner id");
    }

    #[test]
    fn resolve_connect_ip_never_invents_an_address() {
        for unusable in [None, Some("0.0.0.0"), Some(""), Some("   ")] {
            assert_eq!(resolve_connect_ip(unusable), None);
        }
        assert_eq!(
            resolve_connect_ip(Some("  10.0.0.5  ")),
            Some("10.0.0.5".to_string())
        );
    }

    #[test]
    fn should_auto_provision_from_ap_gates_on_ap_mode_and_ssid() {
        assert!(should_auto_provision_from_ap(
            Some(ConnectionType::Ap),
            true,
            "HomeNet"
        ));
        assert!(!should_auto_provision_from_ap(
            Some(ConnectionType::Client),
            true,
            "HomeNet"
        ));
        assert!(!should_auto_provision_from_ap(None, true, "HomeNet"));
        assert!(!should_auto_provision_from_ap(
            Some(ConnectionType::Ap),
            false,
            "HomeNet"
        ));
        assert!(!should_auto_provision_from_ap(
            Some(ConnectionType::Ap),
            true,
            ""
        ));
        assert!(!should_auto_provision_from_ap(
            Some(ConnectionType::Ap),
            true,
            "   "
        ));
    }

    #[test]
    fn ap_mode_without_a_lan_address_waits_for_the_user() {
        // The dead-end of the old fallback, with or without saved join data.
        assert!(ap_mode_needs_wifi_setup(Some(ConnectionType::Ap), None));
        // It reports an address (quick connection), or is no access point.
        assert!(!ap_mode_needs_wifi_setup(
            Some(ConnectionType::Ap),
            Some("192.0.2.10")
        ));
        assert!(!ap_mode_needs_wifi_setup(
            Some(ConnectionType::Client),
            None
        ));
        assert!(!ap_mode_needs_wifi_setup(None, None));
        // Empty join data is never sent.
        assert!(!should_auto_provision_from_ap(
            Some(ConnectionType::Ap),
            true,
            ""
        ));
    }

    #[test]
    fn reconnect_route_prefers_the_cached_lan_ip() {
        assert_eq!(
            choose_reconnect_route(Some("M2P000000000"), " 192.0.2.25 ", true, "HomeNet"),
            ReconnectRoute::CachedLan("192.0.2.25".to_string())
        );
    }

    #[test]
    fn reconnect_route_distinguishes_provision_manual_and_no_serial() {
        assert_eq!(
            choose_reconnect_route(Some("M2P000000000"), "", true, "HomeNet"),
            ReconnectRoute::ProvisionWifi
        );
        assert_eq!(
            choose_reconnect_route(Some("M2P000000000"), "   ", true, "HomeNet"),
            ReconnectRoute::ProvisionWifi
        );
        assert_eq!(
            choose_reconnect_route(Some("M2P000000000"), "0.0.0.0", true, "HomeNet"),
            ReconnectRoute::ProvisionWifi
        );
        assert_eq!(
            choose_reconnect_route(Some("M2P000000000"), "", false, "HomeNet"),
            ReconnectRoute::ManualSetup
        );
        assert_eq!(
            choose_reconnect_route(Some("M2P000000000"), "", true, "   "),
            ReconnectRoute::ManualSetup
        );
        assert_eq!(
            choose_reconnect_route(None, "192.0.2.25", true, "HomeNet"),
            ReconnectRoute::NoSerial
        );
        assert_eq!(
            choose_reconnect_route(Some("   "), "192.0.2.25", true, "HomeNet"),
            ReconnectRoute::NoSerial
        );
    }
}
