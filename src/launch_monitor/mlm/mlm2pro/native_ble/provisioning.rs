//! Native BLE Wi-Fi network scanning, join provisioning, and
//! `ClientIpAddress` polling with generation-guarded background timers.

use crate::launch_monitor::mlm2pro::native_format::{
    build_join_blob, build_join_blob_v2, encode_connection_mode, native_scramble_bytes,
    native_unscramble_bytes, parse_ble_alert, parse_client_ip_address, parse_dev_conn, BleAlert,
    ConnectionType,
};
use crate::launch_monitor::mlm2pro::Mlm2ProContext;
use btleplug::platform::Peripheral;
use std::sync::atomic::Ordering;
use tokio::time::{sleep, Duration};

use super::gatt::{gatt_read, NativeDeviceChars};
use super::NativeWifiManager;

pub(super) fn is_valid_device_serial(serial: &str) -> bool {
    if serial.len() < 6 {
        return false;
    }
    if !serial.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return false;
    }
    !serial.chars().all(|c| c == 'Z')
}

pub(super) fn is_mlm2_uninit_sentinel(raw: &[u8]) -> bool {
    raw == b"MLM2_MLM2_MLM2" || (raw.len() == 14 && raw.starts_with(b"MLM2_"))
}

impl NativeWifiManager {
    pub(super) async fn read_client_ip(
        &self,
        p: &Peripheral,
        chars: &NativeDeviceChars,
        session_seed: &[u8; 32],
    ) -> Option<String> {
        let Some(ip_c) = chars.client_ip.as_ref() else {
            self.diag_log(|| "Native BLE [diag]: ClientIpAddress characteristic missing.");
            return None;
        };
        let enc = match gatt_read(p, ip_c).await {
            Ok(b) => b,
            Err(e) => {
                self.diag_log(|| format!("Native BLE [diag]: ClientIpAddress read error: {e}"));
                return None;
            }
        };
        if is_mlm2_uninit_sentinel(&enc) {
            self.diag_log(|| "Native BLE [diag]: ClientIpAddress not yet assigned (MLM2 sentinel)");
            return None;
        }
        let pt = match native_unscramble_bytes(&enc, session_seed) {
            Ok(b) => b,
            Err(e) => {
                self.diag_log(|| {
                    format!(
                        "Native BLE [diag]: ClientIpAddress unscramble error ({}B): {e}",
                        enc.len()
                    )
                });
                return None;
            }
        };
        match parse_client_ip_address(&pt) {
            Some(ip) => {
                self.ctx.set_native_wifi_ip(&ip);
                if let Some(serial) = self.connected_serial_snapshot() {
                    self.cache_last_known_ip(&serial, &ip);
                }
                Some(ip)
            }
            None => {
                self.diag_log(|| {
                    let preview: Vec<u8> = pt.iter().take(6).copied().collect();
                    format!("Native BLE [diag]: ClientIpAddress not ready (pt={preview:?})")
                });
                None
            }
        }
    }

    pub async fn scan_wifi_networks(&self) {
        if self.is_cancelled() {
            self.ctx.set_wifi_scanning(false);
            return;
        }

        let (p, chars, key, paging) = {
            let mut state = self.lock_session();
            let (Some(p), Some(chars), Some(key)) = (
                state.peripheral.clone(),
                state.chars.clone(),
                state.session_seed,
            ) else {
                drop(state);
                self.ctx.set_wifi_scanning(false);
                self.ctx.show_snackbar("Connect to the MLM2PRO first.", 4);
                self.ctx
                    .logger
                    .warn("Native BLE: Cannot scan Wi-Fi — BLE not connected.");
                return;
            };
            state.scan_assembler.reset();
            (p, chars, key, state.features.paging_wifi_search_support)
        };

        let Some(nets_c) = &chars.available_nets else {
            self.ctx.set_wifi_scanning(false);
            self.ctx
                .logger
                .warn("Native BLE: AvailableNetworks characteristic not present.");
            return;
        };

        let my_scan_gen = self.scan_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.ctx.set_wifi_scanning(true);
        let cmd: &[u8] = if paging { b"scan1\0" } else { b"scan\0" };

        match native_scramble_bytes(cmd, &key) {
            Ok(enc) => {
                if self.write_char(&p, nets_c, &enc).await {
                    self.ctx.logger.info("Native BLE: Wi-Fi scan started.");
                    let scan_gen = self.scan_gen.clone();
                    let ctx_t = self.ctx.clone();
                    tokio::spawn(async move {
                        sleep(Duration::from_secs(15)).await;
                        if scan_gen.load(Ordering::SeqCst) == my_scan_gen {
                            ctx_t.set_wifi_scanning(false);
                        }
                    });
                } else {
                    if self.scan_gen.load(Ordering::SeqCst) == my_scan_gen {
                        self.ctx.set_wifi_scanning(false);
                    }
                    self.ctx
                        .logger
                        .error("Native BLE: Failed to send Wi-Fi scan command.");
                }
            }
            Err(e) => {
                if self.scan_gen.load(Ordering::SeqCst) == my_scan_gen {
                    self.ctx.set_wifi_scanning(false);
                }
                self.ctx
                    .logger
                    .error(format!("Native BLE: Scan scramble error: {e}"));
            }
        }
    }

    pub async fn provision_wifi(&self, ssid: String, phrase: String) {
        if self.is_cancelled() {
            return;
        }
        let my_session_gen = self.session_gen.load(Ordering::SeqCst);

        let (p, chars, key, use_v2) = {
            let state = self.lock_session();
            let (Some(p), Some(chars), Some(key)) = (
                state.peripheral.clone(),
                state.chars.clone(),
                state.session_seed,
            ) else {
                drop(state);
                self.ctx.show_snackbar("Connect to the MLM2PRO first.", 4);
                self.ctx
                    .logger
                    .warn("Native BLE: Cannot provision Wi-Fi — BLE not connected.");
                return;
            };
            (p, chars, key, state.features.v2_join_blob)
        };

        let creds_pt: Vec<u8> = if use_v2 {
            match build_join_blob_v2(ssid.trim(), &phrase) {
                Ok(c) => c.to_vec(),
                Err(e) => {
                    self.ctx.show_snackbar(
                        "Check the Wi-Fi name and password: one is missing or too long.",
                        5,
                    );
                    self.ctx.logger.error(format!("Native BLE: {e}"));
                    return;
                }
            }
        } else {
            match build_join_blob(ssid.trim(), &phrase) {
                Ok(c) => c.to_vec(),
                Err(e) => {
                    self.ctx.show_snackbar(
                        "Check the Wi-Fi name and password: one is missing or too long.",
                        5,
                    );
                    self.ctx.logger.error(format!("Native BLE: {e}"));
                    return;
                }
            }
        };

        let Some(conn_net_c) = &chars.connect_network else {
            self.ctx
                .logger
                .error("Native BLE: ConnectNetwork characteristic missing.");
            return;
        };
        let Some(change_c) = &chars.change_dev_conn else {
            self.ctx
                .logger
                .error("Native BLE: ChangeDevConnection characteristic missing.");
            return;
        };

        let my_prov_gen = self.provision_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.ctx.logger.info(format!(
            "Native BLE: Provisioning Wi-Fi SSID '{}' ({})...",
            ssid.trim(),
            if use_v2 { "v2 113B" } else { "legacy 96B" }
        ));
        self.ctx.set_lm_status("SENDING WI-FI DETAILS...");
        self.provisioning_in_flight.store(true, Ordering::SeqCst);

        match native_scramble_bytes(&creds_pt, &key) {
            Ok(enc_creds) => {
                self.diag_log(|| {
                    format!(
                        "Native BLE [diag]: Writing ConnectNetwork (0x0024): {}B PT -> {}B CT",
                        creds_pt.len(),
                        enc_creds.len()
                    )
                });
                if !self.write_char(&p, conn_net_c, &enc_creds).await {
                    self.ctx
                        .logger
                        .error("Native BLE: ConnectNetwork (0x0024) write failed.");
                    if self.provision_gen.load(Ordering::SeqCst) == my_prov_gen {
                        self.provisioning_in_flight.store(false, Ordering::SeqCst);
                        self.ctx.set_lm_status("WI-FI SETUP FAILED, TRY AGAIN");
                    }
                    return;
                }
                self.diag_log(|| "Native BLE [diag]: ConnectNetwork (0x0024) write succeeded.");
            }
            Err(e) => {
                if self.provision_gen.load(Ordering::SeqCst) == my_prov_gen {
                    self.provisioning_in_flight.store(false, Ordering::SeqCst);
                }
                self.ctx
                    .logger
                    .error(format!("Native BLE: Creds scramble error: {e}"));
                return;
            }
        }

        sleep(Duration::from_millis(200)).await;
        if self.is_cancelled_for(my_session_gen)
            || self.provision_gen.load(Ordering::SeqCst) != my_prov_gen
        {
            return;
        }

        let mode_pt = encode_connection_mode(ConnectionType::Client);
        match native_scramble_bytes(&mode_pt, &key) {
            Ok(enc_mode) => {
                self.diag_log(|| {
                    format!(
                        "Native BLE [diag]: Writing ChangeDevConnection (0x0026): {}B PT -> {}B CT",
                        mode_pt.len(),
                        enc_mode.len()
                    )
                });
                if !self.write_char(&p, change_c, &enc_mode).await {
                    self.ctx.logger.warn(
                        "Native BLE: ChangeDevConnection (0x0026) returned an error/timeout (expected while MLM2PRO runs Wi-Fi join); waiting for Wi-Fi result...",
                    );
                } else {
                    self.diag_log(|| {
                        "Native BLE [diag]: ChangeDevConnection (0x0026) write succeeded."
                    });
                }
                if !self.is_cancelled_for(my_session_gen)
                    && self.provision_gen.load(Ordering::SeqCst) == my_prov_gen
                {
                    self.ctx.set_lm_status("JOINING WI-FI...");
                }
            }
            Err(e) => {
                if self.provision_gen.load(Ordering::SeqCst) == my_prov_gen {
                    self.provisioning_in_flight.store(false, Ordering::SeqCst);
                }
                self.ctx
                    .logger
                    .error(format!("Native BLE: Mode scramble error: {e}"));
                return;
            }
        }

        if self.is_cancelled_for(my_session_gen)
            || self.provision_gen.load(Ordering::SeqCst) != my_prov_gen
        {
            return;
        }

        // Fallback reads for up to 75s wall-clock (MLM2PRO blocks GATT during Wi-Fi join).
        let mgr = self.clone();
        tokio::spawn(async move {
            let start = tokio::time::Instant::now();
            let deadline = start + Duration::from_secs(75);
            while tokio::time::Instant::now() < deadline {
                sleep(Duration::from_secs(5)).await;
                if mgr.any_transport_connected()
                    || mgr.is_cancelled_for(my_session_gen)
                    || mgr.provision_gen.load(Ordering::SeqCst) != my_prov_gen
                    || !mgr.provisioning_in_flight.load(Ordering::SeqCst)
                {
                    return;
                }
                let elapsed = start.elapsed().as_secs();
                mgr.diag_log(|| {
                    format!("Native BLE [diag]: Fallback ClientIpAddress poll (+{elapsed}s)")
                });
                if let Some(ip) = mgr.read_client_ip(&p, &chars, &key).await {
                    if mgr.provision_gen.load(Ordering::SeqCst) != my_prov_gen
                        || mgr.is_cancelled_for(my_session_gen)
                        || mgr.any_transport_connected()
                    {
                        return;
                    }
                    mgr.provisioning_in_flight.store(false, Ordering::SeqCst);
                    let _ = mgr.handover_with_timeout(ip, key).await;
                    return;
                }
                if let Some(alert_c) = &chars.info_alerts {
                    if let Ok(raw) = gatt_read(&p, alert_c).await {
                        if matches!(parse_ble_alert(&raw), Some(BleAlert::ChangeWifiFail)) {
                            if mgr.provision_gen.load(Ordering::SeqCst) != my_prov_gen
                                || mgr.is_cancelled_for(my_session_gen)
                            {
                                return;
                            }
                            mgr.ctx
                                .logger
                                .error("Native BLE: Poll detected EN_CHANGE_WIFI_FAIL");
                            mgr.provisioning_in_flight.store(false, Ordering::SeqCst);
                            mgr.ctx
                                .set_lm_status("WI-FI FAILED, CHECK NAME AND PASSWORD");
                            mgr.ctx
                                .show_snackbar("The MLM2PRO could not join your Wi-Fi. Check the network name and password.", 5);
                            return;
                        }
                    }
                }
                if mgr.ctx.verbose_diagnostics() {
                    if let Some(dev_conn_c) = &chars.dev_conn {
                        if let Ok(enc_dc) = gatt_read(&p, dev_conn_c).await {
                            if let Ok(pt) = native_unscramble_bytes(&enc_dc, &key) {
                                if let Ok(dc) = parse_dev_conn(&pt) {
                                    mgr.diag_log(|| {
                                        format!(
                                            "Native BLE [diag]: Poll DevConn (+{elapsed}s): mode={:?}, rhost={:?}, cmd={:?}",
                                            dc.conn_type, dc.rhost_status, dc.cmd_iface
                                        )
                                    });
                                }
                            }
                        }
                    }
                }
            }
            if mgr.provision_gen.load(Ordering::SeqCst) == my_prov_gen
                && !mgr.is_cancelled_for(my_session_gen)
                && !mgr.any_transport_connected()
                && mgr.provisioning_in_flight.swap(false, Ordering::SeqCst)
            {
                mgr.ctx
                    .logger
                    .error("Native BLE: Wi-Fi provisioning timed out after 75s without IP.");
                mgr.ctx.set_lm_status("WI-FI FAILED, MLM2PRO DID NOT JOIN");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_validation_rejects_placeholders_and_garbage() {
        // Well-formed alphanumeric serials pass.
        assert!(is_valid_device_serial("MLM2A1B2C3D4"));
        assert!(is_valid_device_serial("ABC123"));
        // Too short (< 6 chars).
        assert!(!is_valid_device_serial(""));
        assert!(!is_valid_device_serial("short"));
        // Non-alphanumeric characters (the FW placeholder is Z*43 + '=').
        assert!(!is_valid_device_serial(&"=".repeat(44)));
        assert!(!is_valid_device_serial(&format!("{}=", "Z".repeat(43))));
        assert!(!is_valid_device_serial("has space"));
        assert!(!is_valid_device_serial("has-dash"));
        assert!(!is_valid_device_serial("has.dot"));
        // All-Z strings are the uninitialized sentinel family.
        assert!(!is_valid_device_serial(&"Z".repeat(43)));
        assert!(!is_valid_device_serial("ZZZZZZ"));
    }

    #[test]
    fn uninit_sentinel_matches_mlm2_patterns() {
        assert!(is_mlm2_uninit_sentinel(b"MLM2_MLM2_MLM2"));
        // Exactly 14 bytes starting with the MLM2_ prefix.
        assert!(is_mlm2_uninit_sentinel(b"MLM2_ABCDEFGHI"));
        assert_eq!(b"MLM2_ABCDEFGHI".len(), 14);
        // Wrong length or prefix.
        assert!(!is_mlm2_uninit_sentinel(b"MLM2_SHORT"));
        assert!(!is_mlm2_uninit_sentinel(b"MLM2_TOOLONGSERIAL"));
        assert!(!is_mlm2_uninit_sentinel(b"XXM2_MLM2_MLM2"));
        assert!(!is_mlm2_uninit_sentinel(b""));
    }
}
