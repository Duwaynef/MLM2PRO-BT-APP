//! LAN data-plane handover: `:53560` CurveZMQ server-seed probe, link cache
//! lookup/fetch, CoAP `/cert` + `/dh` upload, FW 4.x `RdcZmqClient` connect,
//! and legacy FW 3.x `RHostClient` fallback.

use crate::launch_monitor::mlm2pro::Mlm2ProContext;
use crate::logger::redact_value;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::AbortHandle;

use super::{DataPlaneFlavor, NativeWifiManager, RECONNECT_HANDOVER_TIMEOUT};

/// Cap on the pre-connect profile fetch. The HTTP client's own 30 s / 60 s phase
/// timeouts would otherwise let a stalled cloud server outlive the handover.
const PRE_CONNECT_BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(20);

/// Cap on the opportunistic pre-connect CoAP upload. The protocol only needs
/// the upload after the CURVE connect, as an handshake repair step
/// (`03-lan-curvezmq-and-auth.md`
/// §2.4 and §3 item 10); trying it first is kept because it is unsettled
/// whether a freshly booted FW 4.1.19 accepts CURVE without it. It must never
/// prevent the connect: the RDC handshake repair ladder runs the full upload if the
/// device turns out to need it.
pub(super) const PRE_CONNECT_COAP_TIMEOUT: Duration = Duration::from_secs(20);

/// Share of [`RECONNECT_HANDOVER_TIMEOUT`] held back for `rdc.connect`: up to
/// 5 s retiring a prior session, the 10 s CURVE handshake, and a 5 s bound on
/// the first write.
const RDC_CONNECT_RESERVE: Duration = Duration::from_secs(20);

/// How long an optional pre-connect step may run, `elapsed` into the handover,
/// without eating into [`RDC_CONNECT_RESERVE`].
fn pre_connect_allowance(elapsed: Duration, cap: Duration) -> Duration {
    RECONNECT_HANDOVER_TIMEOUT
        .saturating_sub(RDC_CONNECT_RESERVE)
        .saturating_sub(elapsed)
        .min(cap)
}

/// Run an optional pre-connect step for at most `allowance`; running out of
/// time is reported as [`crate::launch_monitor::mlm2pro::bootstrap::BootstrapError::Timeout`].
async fn bounded_step<T>(
    allowance: Duration,
    step: impl Future<Output = crate::launch_monitor::mlm2pro::bootstrap::Result<T>>,
) -> crate::launch_monitor::mlm2pro::bootstrap::Result<T> {
    tokio::time::timeout(allowance, step).await.unwrap_or(Err(
        crate::launch_monitor::mlm2pro::bootstrap::BootstrapError::Timeout,
    ))
}

/// Clears the tracked handover [`AbortHandle`] when the spawned handover task
/// finishes or is aborted. Must be declared *after* the single-flight
/// `OwnedMutexGuard` so it drops before the next handover can acquire the lock.
struct HandoverAbortClearGuard(Arc<Mutex<Option<AbortHandle>>>);

impl Drop for HandoverAbortClearGuard {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl NativeWifiManager {
    /// Abort any in-flight spawned LAN handover task (called on disconnect).
    pub(super) fn abort_inflight_handover(&self) {
        if let Some(handle) = self
            .handover_abort
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            handle.abort();
        }
    }

    /// Spawn a timeout-bounded LAN handover off the BLE notification loop so
    /// incoming GATT notifications continue draining without blocking.
    pub(super) fn spawn_handover(&self, ip: String, session_seed: [u8; 32]) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let _ = mgr.handover_with_timeout(ip, session_seed).await;
        });
    }

    /// Run a data-plane handover under [`RECONNECT_HANDOVER_TIMEOUT`], dropping
    /// the BLE GATT link if the handover fails or times out so the reconnect
    /// loop can retry cleanly. Returns `true` if a data-plane transport connected.
    pub(super) async fn handover_with_timeout(&self, ip: String, session_seed: [u8; 32]) -> bool {
        self.handover_with_timeout_inner(ip, session_seed, true, DataPlaneFlavor::NativeWifi)
            .await
    }

    /// Same as [`Self::handover_with_timeout`], but preserves the BLE link on
    /// failure so the caller can fall through (e.g. from a stale cached IP to
    /// mDNS or Wi-Fi provisioning).
    pub(super) async fn handover_with_timeout_keep_ble(
        &self,
        ip: String,
        session_seed: [u8; 32],
    ) -> bool {
        self.handover_with_timeout_inner(ip, session_seed, false, DataPlaneFlavor::NativeWifi)
            .await
    }

    pub(super) async fn handover_with_timeout_inner(
        &self,
        ip: String,
        session_seed: [u8; 32],
        cleanup_ble_on_fail: bool,
        flavor: DataPlaneFlavor,
    ) -> bool {
        if self.is_cancelled() {
            self.diag_log(|| {
                format!(
                    "{} [diag]: disconnect in progress; skipping handover to {ip}",
                    flavor.label()
                )
            });
            return false;
        }

        let Ok(flight) = self.connect_flight.clone().try_lock_owned() else {
            self.diag_log(|| {
                format!(
                    "{} [diag]: data-plane connect already in progress; skipping {ip}",
                    flavor.label()
                )
            });
            return false;
        };

        let mgr = self.clone();
        let ip_for_task = ip.clone();
        let handle = tokio::spawn(async move {
            // `_clear_abort` drops BEFORE `_flight` (reverse declaration order),
            // guaranteeing `handover_abort` is cleared before another handover
            // can acquire `connect_flight`.
            let _flight = flight;
            let _clear_abort = HandoverAbortClearGuard(mgr.handover_abort.clone());
            mgr.connect_rhost_with_flight(
                ip_for_task,
                crate::launch_monitor::mlm2pro::bootstrap::ZMTP_PORT,
                session_seed,
                cleanup_ble_on_fail,
                flavor,
            )
            .await
        });

        let abort_handle = handle.abort_handle();
        {
            let mut slot = self
                .handover_abort
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *slot = Some(abort_handle.clone());
        }

        if self.is_cancelled() {
            abort_handle.abort();
            let _ = handle.await;
            return false;
        }

        let connected = match tokio::time::timeout(RECONNECT_HANDOVER_TIMEOUT, handle).await {
            Ok(Ok(ok)) => ok,
            Ok(Err(_)) => false,
            Err(_) => {
                abort_handle.abort();
                self.ctx.logger.error(format!(
                    "{}: data-plane hand-over to {ip} timed out after {}s; the reconnect loop will retry",
                    flavor.label(),
                    RECONNECT_HANDOVER_TIMEOUT.as_secs()
                ));
                self.ctx.set_lm_status("CONNECTION FAILED, RETRYING");
                if cleanup_ble_on_fail && !self.any_transport_connected() {
                    self.cleanup_ble_only().await;
                }
                false
            }
        };

        *self
            .handover_abort
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        connected
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) async fn connect_rhost(&self, ip: String, session_seed: [u8; 32]) -> bool {
        self.connect_rhost_on_port(
            ip,
            crate::launch_monitor::mlm2pro::bootstrap::ZMTP_PORT,
            session_seed,
        )
        .await
    }

    /// Connect the data-plane transport using an explicit ZMTP key-bootstrap
    /// port (defaults to `:53560` in production; parameterized for offline
    /// loopback tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) async fn connect_rhost_on_port(
        &self,
        ip: String,
        zmtp_port: u16,
        session_seed: [u8; 32],
    ) -> bool {
        if self.is_cancelled() {
            self.diag_log(|| {
                format!("Native BLE [diag]: disconnect in progress; skipping RHost connect to {ip}")
            });
            return false;
        }
        let Ok(_flight) = self.connect_flight.clone().try_lock_owned() else {
            self.diag_log(|| {
                format!("Native BLE [diag]: RHost connect already in progress; skipping {ip}")
            });
            return false;
        };
        self.connect_rhost_with_flight(
            ip,
            zmtp_port,
            session_seed,
            true,
            DataPlaneFlavor::NativeWifi,
        )
        .await
    }

    async fn connect_rhost_with_flight(
        &self,
        ip: String,
        zmtp_port: u16,
        session_seed: [u8; 32],
        cleanup_ble_on_fail: bool,
        flavor: DataPlaneFlavor,
    ) -> bool {
        let started = tokio::time::Instant::now();
        let serial = self.connected_serial_snapshot();
        let mut cached_creds: Option<crate::launch_monitor::mlm2pro::bootstrap::LinkProfile> = None;

        // Probe the CurveZMQ ZMTP key-bootstrap port first (requires only IP,
        // no serial or profile). Success identifies a FW 4.x device.
        match crate::launch_monitor::mlm2pro::bootstrap::fetch_server_seed_on_port(&ip, zmtp_port)
            .await
        {
            Ok(server_seed_z85) => {
                self.ctx.logger.debug(format!(
                    "FW 4.x: CurveZMQ :53560 server key obtained ({})",
                    redact_value(&server_seed_z85)
                ));

                if let Some(serial) = serial.as_ref() {
                    let cached = self
                        .ctx
                        .get_settings()
                        .monitors
                        .mlm2pro
                        .native_wifi
                        .link_cache
                        .get(serial)
                        .cloned();
                    match cached {
                        Some(c) if c.is_complete() => {
                            self.ctx.logger.debug(format!(
                                "Bootstrap: using cached link data for {} (offline-ready)",
                                crate::launch_monitor::mlm::v3::trace::pseudonym(&serial)
                            ));
                            cached_creds = Some(c);
                        }
                        _ => match bounded_step(
                            pre_connect_allowance(started.elapsed(), PRE_CONNECT_BOOTSTRAP_TIMEOUT),
                            crate::launch_monitor::mlm2pro::bootstrap::fetch_link_profile(serial),
                        )
                        .await
                        {
                            Ok(mut creds) => {
                                if let Some(prev) = self
                                    .ctx
                                    .get_settings()
                                    .monitors
                                    .mlm2pro
                                    .native_wifi
                                    .link_cache
                                    .get(serial)
                                {
                                    creds.last_known_ip = prev.last_known_ip.clone();
                                }
                                self.persist_link_cache_entry(serial.clone(), creds.clone())
                                    .await;
                                self.ctx.logger.debug(format!(
                                    "Bootstrap: fetched and cached link data for {} (comm_seed={}B, exchange_blob={}B)",
                                    crate::launch_monitor::mlm::v3::trace::pseudonym(&serial),
                                    creds.comm_seed.len(),
                                    creds.exchange_blob.len()
                                ));
                                cached_creds = Some(creds);
                            }
                            Err(e) => {
                                self.ctx
                                    .logger
                                    .warn(format!(
                                        "Bootstrap: link profile fetch failed for {}: {e} - connecting anyway, the RDC session retries it",
                                        crate::launch_monitor::mlm::v3::trace::pseudonym(&serial)
                                    ));
                            }
                        },
                    }
                } else {
                    self.ctx.logger.debug(
                        "FW 4.x: serial not yet known; deferring the profile fetch/CoAP until 2006 DeviceParams reports Data.Serial",
                    );
                }

                // Generate an ephemeral CurveZMQ client keypair for the :32501
                // DEALER transport (separate from the bootstrap Base64 comm seed used
                // by CoAP /dh below).
                let client_keys =
                    match crate::launch_monitor::mlm2pro::curvezmq::generate_curve_client_pair() {
                        Ok(keys) => {
                            self.ctx.logger.debug(format!(
                                "FW 4.x: CurveZMQ client keypair generated (pub={})",
                                redact_value(keys.public_z85())
                            ));
                            Some(keys)
                        }
                        Err(e) => {
                            self.ctx.logger.error(format!(
                                "FW 4.x: CurveZMQ client keypair generation failed: {e}"
                            ));
                            None
                        }
                    };

                // Opportunistic CoAP /cert + /dh upload using the 44-char Base64
                // bootstrap `commKey` (not the CurveZMQ Z85 pubkey).
                if let Some(creds) = cached_creds.as_mut() {
                    if !creds.comm_seed.is_empty()
                        && !creds.exchange_blob.is_empty()
                        && !creds.coap_sent
                    {
                        match crate::launch_monitor::mlm2pro::bootstrap::peer_id() {
                            Ok(pid) => {
                                match bounded_step(
                                    pre_connect_allowance(
                                        started.elapsed(),
                                        self.pre_connect_coap_timeout,
                                    ),
                                    crate::launch_monitor::mlm2pro::bootstrap::upload_exchange_blob(
                                        &ip,
                                        self.rdc.coap_port(),
                                        &creds.comm_seed,
                                        &creds.exchange_blob,
                                        &pid,
                                    ),
                                )
                                .await
                                {
                                    Ok(true) => {
                                        creds.coap_sent = true;
                                        if let Some(serial) = serial.as_deref() {
                                            self.persist_link_cache_entry(
                                                serial.to_string(),
                                                creds.clone(),
                                            )
                                            .await;
                                        }
                                        self.ctx.logger.debug(
                                            "FW 4.x: CoAP /cert+/dh upload: ok (client key registered)",
                                        );
                                    }
                                    Ok(false) => self.ctx.logger.warn(
                                        "FW 4.x: CoAP /cert+/dh upload exhausted retries (no \"ok\" reply)",
                                    ),
                                    Err(e) => self.ctx.logger.warn(format!(
                                        "FW 4.x: CoAP /cert+/dh upload not completed: {e} - connecting anyway, handshake repair retries it if needed"
                                    )),
                                }
                            }
                            Err(e) => self
                                .ctx
                                .logger
                                .warn(format!("FW 4.x: partner id unavailable for CoAP /dh: {e}")),
                        }
                    } else {
                        self.diag_log(|| {
                            "Native BLE [diag]: skipping CoAP /dh upload (missing comm_seed/exchange_blob or already sent)"
                        });
                    }
                }

                if self.is_cancelled() {
                    return false;
                }

                self.ctx.logger.info(format!(
                    "FW 4.x: connecting RDC CurveZMQ on {}:{} ...",
                    ip,
                    self.rdc.rdc_port()
                ));
                return match self
                    .rdc
                    .with_failed_session_linger(flavor.failed_session_linger())
                    .with_silence_limit(flavor.silence_limit())
                    .connect(
                        ip.clone(),
                        server_seed_z85,
                        client_keys,
                        cached_creds,
                        session_seed,
                    )
                    .await
                {
                    Ok(()) => {
                        self.ctx.logger.info(format!(
                            "FW 4.x: RDC CurveZMQ connected to {ip}:{} (transport selected)",
                            self.rdc.rdc_port()
                        ));
                        self.ctx.set_native_wifi_ip(&ip);
                        true
                    }
                    Err(e) => {
                        self.ctx
                            .logger
                            .error(format!("FW 4.x: RDC CurveZMQ connect failed: {e}"));
                        self.ctx.set_lm_status(flavor.failed_status());
                        if cleanup_ble_on_fail {
                            self.cleanup_ble_only().await;
                        }
                        false
                    }
                };
            }
            Err(e) => {
                if !flavor.allow_rhost_fallback() {
                    self.ctx.logger.warn(format!(
                        "{}: FW 4.x :53560 bootstrap failed on {ip} ({e}). The unit may be \
                         FW 3.x, which USB cannot drive: the legacy RHost handshake needs the \
                         BLE session seed.",
                        flavor.label()
                    ));
                    self.ctx.set_lm_status(flavor.failed_status());
                    return false;
                }
                self.diag_log(|| {
                    format!("FW 4.x :53560 probe skipped/failed (may be FW 3.x): {e}")
                });
            }
        }

        if self.is_cancelled() {
            return false;
        }

        match self.rhost.connect(ip, session_seed).await {
            Ok(()) => true,
            Err(e) => {
                self.ctx
                    .logger
                    .error(format!("{}: RHost connect failed: {e}", flavor.label()));
                self.ctx.set_lm_status(flavor.failed_status());
                if cleanup_ble_on_fail {
                    self.cleanup_ble_only().await;
                }
                false
            }
        }
    }

    /// Persist a successfully unscrambled LAN IP into the internal
    /// `KmsCache.<serial>.last_known_ip` field off the async worker pool.
    ///
    /// The unit's address on its own hotspot is no LAN address.
    pub(super) fn cache_last_known_ip(&self, serial: &str, ip: &str) {
        if ip == super::direct_wifi::DIRECT_AP_GATEWAY {
            return;
        }
        let current = self
            .ctx
            .get_settings()
            .monitors
            .mlm2pro
            .native_wifi
            .link_cache
            .get(serial)
            .map(|c| c.last_known_ip.clone())
            .unwrap_or_default();
        if current == ip {
            return;
        }
        let serial = serial.to_string();
        let ip = ip.to_string();
        let ctx = self.ctx.clone();
        tokio::task::spawn_blocking(move || {
            ctx.update_settings(move |s| {
                s.monitors
                    .mlm2pro
                    .native_wifi
                    .link_cache
                    .entry(serial)
                    .or_default()
                    .last_known_ip = ip;
            });
        });
    }

    pub(super) async fn persist_link_cache_entry(
        &self,
        serial: String,
        creds: crate::launch_monitor::mlm2pro::bootstrap::LinkProfile,
    ) {
        let ctx = self.ctx.clone();
        let _ = tokio::task::spawn_blocking(move || {
            ctx.update_settings(move |s| {
                s.monitors
                    .mlm2pro
                    .native_wifi
                    .link_cache
                    .insert(serial, creds);
            });
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2pro::bootstrap::LinkProfile;
    use crate::launch_monitor::mlm2pro::curvezmq::zmtp::{self, ZmtpStream};
    use crate::state::SharedContext;
    use crypto_box::SecretKey;
    use tokio::net::{TcpListener, UdpSocket};

    #[test]
    fn pre_connect_steps_always_leave_room_for_rdc_connect() {
        // Worst case: a stalled profile fetch followed by a silent CoAP peer.
        let bootstrap = pre_connect_allowance(Duration::ZERO, PRE_CONNECT_BOOTSTRAP_TIMEOUT);
        let coap = pre_connect_allowance(bootstrap, PRE_CONNECT_COAP_TIMEOUT);
        assert_eq!(bootstrap, PRE_CONNECT_BOOTSTRAP_TIMEOUT);
        assert_eq!(coap, PRE_CONNECT_COAP_TIMEOUT);
        assert!(bootstrap + coap + RDC_CONNECT_RESERVE <= RECONNECT_HANDOVER_TIMEOUT);

        // A slow :53560 probe shrinks the optional steps, not the reserve.
        assert_eq!(
            pre_connect_allowance(Duration::from_secs(35), PRE_CONNECT_COAP_TIMEOUT),
            Duration::from_secs(5)
        );
        assert_eq!(
            pre_connect_allowance(Duration::from_secs(50), PRE_CONNECT_COAP_TIMEOUT),
            Duration::ZERO
        );
    }

    #[tokio::test]
    async fn stalled_link_profile_fetch_gives_up_at_its_cap() {
        let step = bounded_step::<LinkProfile>(Duration::from_millis(30), std::future::pending());
        let res = tokio::time::timeout(Duration::from_secs(2), step)
            .await
            .expect("a stalled fetch must be abandoned at its cap");
        assert!(matches!(
            res,
            Err(crate::launch_monitor::mlm2pro::bootstrap::BootstrapError::Timeout)
        ));
    }

    /// Minimal `:53560` peer: hands out the seed XORed with the client's mask.
    async fn serve_curve_seed(listener: TcpListener, seed: String) {
        let (sock, _) = listener.accept().await.expect("accept seed client");
        let mut peer = ZmtpStream::new(sock);
        peer.read_greeting().await.expect("greeting");
        peer.write_all(&zmtp::build_greeting_for(b"NULL"))
            .await
            .expect("send greeting");
        peer.read_frame().await.expect("client READY");
        let mut ready = zmtp::READY_NAME.to_vec();
        ready.extend_from_slice(&zmtp::zmtp_property(b"Socket-Type", b"REP"));
        peer.write_frame(zmtp::ZMTP_FLAG_COMMAND, &ready)
            .await
            .expect("send READY");
        peer.read_frame().await.expect("delimiter");
        let mask = peer.read_frame().await.expect("mask").body;
        let mut reply = mask.clone();
        for (out, byte) in reply.iter_mut().zip(seed.bytes()) {
            *out ^= byte;
        }
        reply[seed.len()] = mask[seed.len()];
        peer.write_frame(zmtp::ZMTP_FLAG_MORE, &[])
            .await
            .expect("delimiter");
        peer.write_frame(0, &reply).await.expect("masked seed");
        // Hold the socket until the client is done with it.
        let _ = peer.read_frame().await;
    }

    /// H1: a device whose CoAP endpoint never answers must still reach the
    /// CURVE connect. Unbounded, the upload ladder alone takes ~160 s and the
    /// 60 s handover abort fired first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn silent_coap_peer_still_reaches_rdc_connect() {
        let temp_guard = crate::testdirs::TempDirGuard::new("h1");
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).expect("temp dir");
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), cmd_tx);
        let serial = "TESTSERIAL01";
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.native_wifi.link_cache.insert(
                serial.to_string(),
                LinkProfile {
                    comm_seed: "comm".into(),
                    exchange_blob: "dh".into(),
                    session_seed_a: "key".into(),
                    session_seed_b: "s2".into(),
                    coap_sent: false,
                    last_known_ip: String::new(),
                },
            );
        });

        let seed_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind seed");
        let rdc_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind rdc");
        let silent_coap = UdpSocket::bind("127.0.0.1:0").await.expect("bind coap");
        let seed_port = seed_listener.local_addr().expect("addr").port();
        let rdc_port = rdc_listener.local_addr().expect("addr").port();
        let coap_port = silent_coap.local_addr().expect("addr").port();

        let private = SecretKey::generate(&mut rand::rngs::OsRng);
        let seed_z85 =
            crate::launch_monitor::mlm2pro::curvezmq::z85_encode(private.public_key().as_bytes());
        let seed_server = tokio::spawn(serve_curve_seed(seed_listener, seed_z85));
        let rdc_server = tokio::spawn(async move {
            crate::launch_monitor::mlm2pro::curvezmq::tests::accept_curve_handshake(
                &rdc_listener,
                &private,
            )
            .await
        });

        let mut mgr = NativeWifiManager::new(ctx);
        mgr.rdc = mgr.rdc.clone().with_ports(rdc_port, coap_port);
        mgr.pre_connect_coap_timeout = Duration::from_millis(300);
        mgr.lock_session().connected_serial = Some(serial.to_string());

        let connected = tokio::time::timeout(
            Duration::from_secs(10),
            mgr.connect_rhost_on_port("127.0.0.1".to_string(), seed_port, [0u8; 32]),
        )
        .await
        .expect("handover must not hang on the silent CoAP peer");
        assert!(connected, "RDC connect must be reached and succeed");
        assert!(mgr.rdc.is_connected());

        let mut buf = [0u8; 512];
        let n = silent_coap.try_recv(&mut buf).expect("CoAP was attempted");
        assert!(n > 0);
        assert!(
            !mgr.ctx
                .get_settings()
                .monitors
                .mlm2pro
                .native_wifi
                .link_cache[serial]
                .coap_sent,
            "an unanswered upload must not be recorded as done"
        );

        let _device = rdc_server.await.expect("device side handshake");
        seed_server.abort();
        drop(_device);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
