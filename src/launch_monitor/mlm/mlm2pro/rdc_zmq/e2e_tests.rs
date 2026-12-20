//! Offline end-to-end tests for the FW 4.x RDC channel.
//!
//! These tests drive the **real** [`RdcZmqClient`] worker task (sentinel
//! handling, chain state machine, outbox pump, shot merge window, post-shot auto
//! re-arm, GAP-05 ordered teardown) against a scripted loopback "device" that
//! speaks the genuine CurveZMQ DEALER handshake plus FW 4.x RDC JSON wire
//! protocol over `127.0.0.1`. **No live MLM2PRO hardware is touched**; the
//! ephemeral port is injected through the test-only
//! [`RdcZmqClient::connect_on_port`] seam so the fixed `:32501` channel is
//! never bound.
//!
//! Traceability: GAP-01 (shot/club forwarding), GAP-02 (CoAP /dh repair),
//! GAP-03 (static vs demo partner ids), GAP-04 (auto re-arm), GAP-05 (ordered
//! teardown), GAP-06/07 (9034 handling + handshake repair ladder), GAP-18
//! (power-off halt semantics).

use crate::launch_monitor::mlm2pro::{Mlm2ProContext, Mlm2ProView};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crypto_box::SecretKey;
use rand::rngs::OsRng;
use serde_json::{json, Value};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::launch_monitor::mlm2pro::curvezmq::tests::{
    accept_curve_handshake, unseal_server_message, read_frame_raw, send_message,
};
use crate::launch_monitor::mlm2pro::curvezmq::zmtp::ZMTP_FLAG_COMMAND;
use crate::launch_monitor::mlm2pro::curvezmq::{z85_encode, BOX_PREFIX_MSG_CLIENT};
use crate::launch_monitor::mlm2pro::bootstrap::{self, LinkProfile};
use crate::measurement::{round1, MS_TO_MPH};
use crate::state::{BackendCommand, SharedContext};

use super::protocol::{RDC_SENTINEL_CONNECT, RDC_SENTINEL_DISCONNECT};
use super::RdcZmqClient;

/// Deterministic 32-byte test comm key, Base64-encoded (44 chars).
fn e2e_comm_seed_b64() -> String {
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = (i as u8).wrapping_mul(11).wrapping_add(5);
    }
    crate::launch_monitor::mlm2pro::native_format::base64_encode(&key)
}

fn e2e_creds() -> LinkProfile {
    LinkProfile {
        comm_seed: e2e_comm_seed_b64(),
        exchange_blob: "e2e-exchange".to_string(),
        session_seed_a: "e2e-seed-a".to_string(),
        session_seed_b: "e2e-seed-b".to_string(),
        coap_sent: false,
        last_known_ip: String::new(),
    }
}

/// Everything the scripted device records for later assertions.
#[derive(Default, Clone)]
struct DeviceLog {
    /// `(CommandID, parsed envelope)` for every non-sentinel command frame.
    commands: Vec<(u64, Value)>,
    sentinels: usize,
    popopo: usize,
    /// `CommandNumber`s observed on the current connection.
    command_numbers: Vec<u64>,
    /// Sealed ZMTP heartbeats received from the client.
    heartbeats: usize,
}

impl DeviceLog {
    fn ids(&self) -> Vec<u64> {
        self.commands.iter().map(|(id, _)| *id).collect()
    }

    fn count(&self, id: u64) -> usize {
        self.commands.iter().filter(|(cid, _)| *cid == id).count()
    }

    fn first_with(&self, id: u64) -> Option<&Value> {
        self.commands
            .iter()
            .find(|(cid, _)| *cid == id)
            .map(|(_, v)| v)
    }
}

/// How the scripted device answers one `10004 ArmDevice`.
#[derive(Clone, Copy)]
enum ArmReply {
    /// Never answers.
    Ignore,
    /// Correlated reply with `Status 8 SystemBusy`.
    Busy,
    /// `9034 MLMCommandFailed` naming `10004`.
    Reject,
}

#[derive(Default)]
struct ScriptOpts {
    /// Answers to the first ARMs; later ones are acked with `2007`.
    arm_replies: Vec<ArmReply>,
    /// First `10001` is answered with `9034 MLMCommandFailed` (handshake repair).
    fail_first_handshake: bool,
    /// Send `2024 PowerOff` right after `9041` (halt_disconnect path).
    power_off_at_ready: bool,
    /// After `POPOPO`, accept one more handshake on the same listener.
    expect_reconnect: bool,
    /// Leave `AlignmentGateEnabled` off, so the session arms itself. By default
    /// the harness turns the gate on and each test sends its own ARMs.
    gate_off: bool,
    /// Run the client as `--headless`.
    headless: bool,
}

/// Poll `predicate` until it yields `Some(T)` or the deadline passes.
async fn wait_until<T, F>(deadline: Instant, mut predicate: F) -> T
where
    F: FnMut() -> Option<T>,
{
    loop {
        if let Some(value) = predicate() {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "wait_until: condition never met within the deadline"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Wrap an event envelope into the MESSAGE plain the client `recv()`
/// expects: `[inner flags octet = 0 (final frame)][payload]`.
fn event_plain(event: &Value) -> Vec<u8> {
    let mut plain = vec![0u8];
    plain.extend_from_slice(event.to_string().as_bytes());
    plain
}

/// Scripted FW 4.x device: CurveZMQ handshake, then reactive RDC command
/// handling plus an injection channel for device-side events (shots,
/// disarms, ...). Runs until `POPOPO` (and optionally one reconnect).
async fn run_fake_device(
    listener: tokio::net::TcpListener,
    server_private: SecretKey,
    comm_seed_b64: String,
    opts: ScriptOpts,
    log: Arc<Mutex<DeviceLog>>,
    mut event_rx: mpsc::UnboundedReceiver<Value>,
) {
    let crate::launch_monitor::mlm2pro::curvezmq::tests::AcceptedCurve {
        mut stream,
        mut curve_box,
        ..
    } = accept_curve_handshake(&listener, &server_private).await;
    log.lock().expect("device log lock").command_numbers.clear();
    let mut nonce: u64 = 0;
    let mut handshake_attempts: u32 = 0;
    let mut arm_replies = opts.arm_replies.into_iter();
    let mut reconnects_left = if opts.expect_reconnect { 1 } else { 0 };

    loop {
        let mut out_events: Vec<Value> = Vec::new();

        let frame = tokio::select! {
            frame = read_frame_raw(&mut stream) => Some(frame),
            event = event_rx.recv() => match event {
                Some(event) => {
                    out_events.push(event);
                    None
                }
                None => return,
            },
        };

        if let Some((flags, body)) = frame {
            if flags & ZMTP_FLAG_COMMAND == 0 {
                let plain = unseal_server_message(&curve_box, &body, BOX_PREFIX_MSG_CLIENT);
                if plain.first().is_some_and(|f| f & ZMTP_FLAG_COMMAND != 0) {
                    log.lock().expect("device log lock").heartbeats += 1;
                } else if !plain.is_empty() {
                    let text = String::from_utf8_lossy(&plain[1..]).to_string();

                    if text.as_bytes() == RDC_SENTINEL_CONNECT {
                        log.lock().expect("device log lock").sentinels += 1;
                        out_events.push(json!({ "EventID": 0 }));
                    } else if text.as_bytes() == RDC_SENTINEL_DISCONNECT {
                        log.lock().expect("device log lock").popopo += 1;
                        if reconnects_left > 0 {
                            reconnects_left -= 1;
                            // Fresh socket for the reconnect phase.
                            drop(stream);
                            let crate::launch_monitor::mlm2pro::curvezmq::tests::AcceptedCurve {
                                stream: next_stream,
                                curve_box: next_box,
                                ..
                            } = accept_curve_handshake(&listener, &server_private).await;
                            stream = next_stream;
                            curve_box = next_box;
                            log.lock().expect("device log lock").command_numbers.clear();
                        } else {
                            return;
                        }
                    } else if let Ok(envelope) = serde_json::from_str::<Value>(&text) {
                        if let Some(id) = envelope.get("CommandID").and_then(Value::as_u64) {
                            let number = envelope.get("CommandNumber").cloned();
                            if let Some(num) = envelope.get("CommandNumber").and_then(Value::as_u64)
                            {
                                log.lock()
                                    .expect("device log lock")
                                    .command_numbers
                                    .push(num);
                            }
                            log.lock()
                                .expect("device log lock")
                                .commands
                                .push((id, envelope));

                            // Reactive device answers, keyed by wire command id.
                            match id {
                                6000 => {} // SyncSystemTime: fire-and-forget.
                                4029 => out_events.push(json!({
                                    "EventID": 9040,
                                    "IsEncrypted": false,
                                    "Data": { "CommKey": comm_seed_b64 }
                                })),
                                10001 => {
                                    handshake_attempts += 1;
                                    if opts.fail_first_handshake && handshake_attempts == 1 {
                                        out_events.push(json!({
                                            "EventID": 9034,
                                            "EventName": "APIEvent::MLMCommandFailed",
                                            "IsEncrypted": false,
                                            "Data": {}
                                        }));
                                    } else {
                                        out_events.push(json!({
                                            "EventID": 9039,
                                            "EventName": "APIEvent::APIAuthenticationResult",
                                            "IsEncrypted": false,
                                            "Data": { "Status": 0 }
                                        }));
                                    }
                                }
                                10008 => {} // SetSessionInfo: fire-and-forget (GAP-06).
                                10002 => {
                                    out_events.push(json!({
                                        "EventID": 9041,
                                        "EventName": "APIEvent::SessionStarted",
                                        "IsEncrypted": false,
                                        "Data": {}
                                    }));
                                    if opts.power_off_at_ready {
                                        out_events.push(json!({
                                            "EventID": 2024,
                                            "EventName": "APIEvent::PowerOff",
                                            "IsEncrypted": false,
                                            "Data": {}
                                        }));
                                    }
                                }
                                10004 => match arm_replies.next() {
                                    Some(ArmReply::Ignore) => {}
                                    Some(ArmReply::Busy) => out_events.push(json!({
                                        "CommandNumber": number,
                                        "Status": 8,
                                        "Message": "SystemBusy"
                                    })),
                                    Some(ArmReply::Reject) => out_events.push(json!({
                                        "EventID": 9034,
                                        "EventName": "APIEvent::MLMCommandFailed",
                                        "IsEncrypted": false,
                                        "Data": { "CommandID": 10004 }
                                    })),
                                    None => out_events.push(json!({
                                        "EventID": 2007,
                                        "EventName": "APIEvent::DeviceArmed",
                                        "IsEncrypted": false,
                                        "Data": {}
                                    })),
                                },
                                10005 => out_events.push(json!({
                                    "EventID": 2008,
                                    "EventName": "APIEvent::DeviceDisarmed",
                                    "IsEncrypted": false,
                                    "Data": {}
                                })),
                                10003 => out_events.push(json!({
                                    "EventID": 9042,
                                    "EventName": "APIEvent::SessionEnded",
                                    "IsEncrypted": false,
                                    "Data": {}
                                })),
                                _ => {}
                            }
                        }
                    }
                }
            }
            // Client ZMTP control frames (heartbeat PINGs) and malformed
            // payloads are ignored, matching a tolerant router peer.
        }

        for event in out_events {
            nonce += 1;
            send_message(&mut stream, &curve_box, nonce, &event_plain(&event)).await;
        }
    }
}

/// Minimal mock CoAP server (RFC 7252 subset): answers every CON POST with
/// `2.05 Content` + `"ok"`, recording request payloads for assertions.
async fn run_coap_mock(socket: UdpSocket, log: Arc<Mutex<Vec<String>>>) {
    let mut buf = [0u8; 2048];
    loop {
        let Ok((n, peer)) = socket.recv_from(&mut buf).await else {
            return;
        };
        let req = &buf[..n];
        if req.len() < 4 {
            continue;
        }
        let tkl = (req[0] & 0x0F) as usize;
        // Scan for the 0xFF payload marker after the fixed header + token.
        let mut i = 4 + tkl;
        while i < req.len() && req[i] != 0xFF {
            i += 1;
        }
        let payload = if i < req.len() {
            String::from_utf8_lossy(&req[i + 1..]).to_string()
        } else {
            String::new()
        };
        log.lock().expect("coap log lock").push(payload);

        // 2.05 Content response echoing msg id + token.
        let token_end = (4 + tkl).min(req.len());
        let mut resp = vec![0x40, 0x45, req[2], req[3]];
        resp.extend_from_slice(&req[4..token_end]);
        resp.push(0xFF);
        resp.extend_from_slice(b"ok");
        if socket.send_to(&resp, peer).await.is_err() {
            return;
        }
    }
}

/// The guard and the path together: the guard removes the folder when the
/// test drops it, panics included.
fn temp_dir(tag: &str) -> (crate::testdirs::TempDirGuard, std::path::PathBuf) {
    let temp_guard =
        crate::testdirs::TempDirGuard::new(&format!("rdc-e2e-{tag}"));
    let dir = temp_guard.path().to_path_buf();
    std::fs::create_dir_all(&dir).expect("create temp dir");
    (temp_guard, dir)
}

struct Harness {
    client: RdcZmqClient,
    cmd_rx: mpsc::UnboundedReceiver<BackendCommand>,
    event_tx: mpsc::UnboundedSender<Value>,
    device_log: Arc<Mutex<DeviceLog>>,
    server_task: tokio::task::JoinHandle<()>,
    dir: std::path::PathBuf,
    port: u16,
    server_seed_z85: String,
    /// Keeps the temp folder alive — and removes it when the harness drops.
    #[allow(dead_code)]
    temp_keep: crate::testdirs::TempDirGuard,
}

impl Harness {
    async fn new(tag: &str, opts: ScriptOpts) -> Harness {
        let (temp_keep, dir) = temp_dir(tag);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), cmd_tx).with_headless(opts.headless);
        ctx.update_settings(|s| s.video.alignment_gate_enabled = !opts.gate_off);
        // The tests talk to a GSPro-shaped session, and split packets follow
        // the simulator that is connected, not the port: stand in for it.
        ctx.update_ui(|ui| {
            ui.simulator = Some(crate::open_connect::SimulatorTarget {
                simulator: crate::open_connect::FoundSimulator::GsPro,
                label: "GSPro".to_string(),
                addr: "127.0.0.1".to_string(),
                port: 921,
                owner_pid: 0,
            })
        });
        let client = RdcZmqClient::new(ctx);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let port = listener.local_addr().expect("local_addr").port();
        let mut rng = OsRng;
        let server_private = SecretKey::generate(&mut rng);
        let server_seed_z85 = z85_encode(server_private.public_key().as_bytes());

        let device_log: Arc<Mutex<DeviceLog>> = Arc::default();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let server_task = tokio::spawn(run_fake_device(
            listener,
            server_private,
            e2e_comm_seed_b64(),
            opts,
            device_log.clone(),
            event_rx,
        ));

        Harness {
            client,
            cmd_rx,
            event_tx,
            device_log,
            server_task,
            dir,
            port,
            server_seed_z85,
            temp_keep,
        }
    }

    /// Send the client's CoAP traffic to a loopback mock.
    fn use_coap(&mut self, socket: &UdpSocket) {
        let port = socket.local_addr().expect("coap addr").port();
        self.client.coap_port = port;
    }

    async fn wait_ready(&self) {
        wait_until(Instant::now() + Duration::from_secs(15), || {
            (self.log().count(10002) >= 1 && self.client.ctx.awaiting_alignment()).then_some(())
        })
        .await;
    }

    async fn wait_arm_count(&self, n: usize) {
        wait_until(Instant::now() + Duration::from_secs(15), || {
            (self.log().count(10004) >= n).then_some(())
        })
        .await;
    }

    fn log(&self) -> DeviceLog {
        self.device_log.lock().expect("device log lock").clone()
    }

    async fn connect(&self) {
        self.client
            .connect_on_port(
                "127.0.0.1".to_string(),
                self.port,
                self.server_seed_z85.clone(),
                None,
                Some(e2e_creds()),
                [0u8; 32],
            )
            .await
            .expect("RDC connect on loopback must succeed");
    }

    /// Inject a device-side event frame.
    fn push_event(&self, event: Value) {
        self.event_tx
            .send(event)
            .expect("device event channel live");
    }

    /// Wait for the next `BackendCommand::SendShot` (draining other commands).
    async fn wait_shot(&mut self, deadline: Instant) -> Value {
        wait_until(deadline, || loop {
            match self.cmd_rx.try_recv() {
                Ok(BackendCommand::SendShot(msg)) => {
                    return Some(serde_json::to_value(&msg).expect("shot serializes"));
                }
                Ok(_) => continue,
                Err(_) => return None,
            }
        })
        .await
    }

    fn cleanup(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// TC-E2E01: full FW 4.x session lifecycle over loopback CurveZMQ.
///
/// Verifies through the real worker task: `PIPIPI_DR` sentinel -> `EventID=0`
/// -> `6000` -> (1.5 s settle) -> `4029` with the **static** partner id ->
/// `9040` -> `10001` with the **demo** peer id + bootstrap session seeds ->
/// `9039` -> `10008`/`10002` -> `9041` READY -> `10004`/`2007` arm ->
/// `9043`/`9044`/`9046` shot with m/s->mph conversion + club merge ->
/// `2008` auto re-arm -> GAP-05 ordered teardown `10005` -> `10003` ->
/// `1003` -> `POPOPO` -> reconnect resets `CommandNumber` to 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e01_full_fw4_session_lifecycle_over_loopback_curvezmq() {
    let mut h = Harness::new(
        "lifecycle",
        ScriptOpts {
            expect_reconnect: true,
            ..Default::default()
        },
    )
    .await;
    h.connect().await;

    let deadline = Instant::now() + Duration::from_secs(25);

    // Sentinel + chain bootstrap: 6000 -> 4029 -> 10001 -> 10002 ordered.
    let ids = wait_until(deadline, || {
        let snap = h.log();
        (snap.sentinels >= 1
            && snap.count(6000) >= 1
            && snap.count(4029) >= 1
            && snap.count(10001) >= 1
            && snap.count(10002) >= 1)
            .then(|| snap.ids())
    })
    .await;
    let pos = |ids: &[u64], id: u64| ids.iter().position(|&x| x == id).expect("command seen");
    assert!(
        pos(&ids, 6000) < pos(&ids, 4029),
        "6000 before 4029: {ids:?}"
    );
    assert!(
        pos(&ids, 4029) < pos(&ids, 10001),
        "4029 before 10001: {ids:?}"
    );
    assert!(
        pos(&ids, 10001) < pos(&ids, 10002),
        "10001 before 10002: {ids:?}"
    );

    // GAP-03: 4029 carries the STATIC partner id; 10001 carries the DEMO id.
    let snap = h.log();
    let comm_seed_body = snap
        .first_with(4029)
        .and_then(|v| v.get("Data").cloned())
        .expect("4029 Data");
    assert_eq!(
        comm_seed_body.get("PartnerId").and_then(Value::as_str),
        Some(
            bootstrap::static_peer_id()
                .expect("static partner id")
                .as_str()
        ),
        "4029 must use STATIC_PARTNER_ID (GAP-03)"
    );
    let handshake = snap.first_with(10001).expect("10001 seen");
    assert_eq!(
        handshake.get("CommandName").and_then(Value::as_str),
        Some("APICommand::APIAuthenticate")
    );
    assert_eq!(
        handshake.get("IsEncrypted").and_then(Value::as_bool),
        Some(false),
        "plain is the live-verified default (GAP-22)"
    );
    let handshake_data = handshake.get("Data").expect("10001 Data object");
    assert_eq!(
        handshake_data.get("PartnerId").and_then(Value::as_str),
        Some(bootstrap::peer_id().expect("demo partner id").as_str()),
        "10001 must use DEMO_PARTNER_ID (GAP-03)"
    );
    assert_eq!(
        handshake_data.get("ApiKey").and_then(Value::as_str),
        Some("e2e-seed-a")
    );
    assert_eq!(
        handshake_data.get("SecretKey").and_then(Value::as_str),
        Some("e2e-seed-b")
    );
    // CommandNumber is monotonic from 1 within one socket connection.
    assert_eq!(snap.command_numbers.first(), Some(&1));
    assert!(
        snap.command_numbers.windows(2).all(|w| w[1] > w[0]),
        "CommandNumber must increase per socket: {:?}",
        snap.command_numbers
    );

    // Arm at READY: 10004 -> 2007.
    h.client.arm();
    wait_until(Instant::now() + Duration::from_secs(10), || {
        h.client.is_armed().then_some(())
    })
    .await;
    assert!(
        h.log().count(10004) >= 1,
        "ArmDevice 10004 must be sent at READY (GAP-06)"
    );

    // GAP-01: shot pipeline. 9043 -> 9044 (ball packet) -> 9046 (club packet).
    h.push_event(json!({
        "EventID": 9043,
        "EventName": "APIEvent::ShotTriggered",
        "IsEncrypted": false,
        "Data": {}
    }));
    h.push_event(json!({
        "EventID": 9044,
        "EventName": "APIEvent::ShotParameters",
        "IsEncrypted": false,
        "Data": {
            "BallSpeed": 65.0,
            "ClubSpeed": 44.0,
            "LaunchAngle": 13.8,
            "LaunchDirection": -1.4,
            "SpinRate": 2800.0,
            "SpinAxis": 3.5,
            "BackSpin": 0.0,
            "SideSpin": 0.0,
            "AttackAngle": 0.0,
            "ClubPath": 0.0,
            "ValidShotParams": true
        }
    }));
    // The simulator is GSPro, which gets the ball data right away.
    let shot = h.wait_shot(Instant::now() + Duration::from_secs(10)).await;
    h.push_event(json!({
        "EventID": 9046,
        "EventName": "APIEvent::ClubDataParameters",
        "IsEncrypted": false,
        "Data": { "AttackAngle": -2.4, "ClubPath": 1.7, "ClubDataEstType": 1 }
    }));

    let club_packet = h.wait_shot(Instant::now() + Duration::from_secs(10)).await;
    assert_eq!(club_packet["ShotNumber"], shot["ShotNumber"]);
    assert_eq!(club_packet["ShotDataOptions"]["ContainsBallData"], false);
    let ball = shot
        .get("BallData")
        .or_else(|| shot.get("ballData"))
        .and_then(Value::as_object)
        .expect("ball data present");
    let speed = ball
        .get("Speed")
        .or_else(|| ball.get("speed"))
        .and_then(Value::as_f64);
    assert_eq!(
        speed,
        Some(round1(65.0 * MS_TO_MPH)),
        "BallSpeed 65 m/s must convert to mph: {shot}"
    );
    let club = club_packet
        .get("ClubData")
        .and_then(Value::as_object)
        .expect("club data present");
    let aoa = club
        .get("AngleOfAttack")
        .or_else(|| club.get("angleOfAttack"))
        .and_then(Value::as_f64);
    assert_eq!(aoa, Some(-2.4), "9046 club merge must win: {club:?}");
    let path = club
        .get("Path")
        .or_else(|| club.get("path"))
        .and_then(Value::as_f64);
    assert_eq!(path, Some(1.7), "9046 club path merge: {club:?}");

    // GAP-04: 2008 after a shot auto re-arms (10004 again -> 2007).
    let before = h.log().count(10004);
    h.push_event(json!({
        "EventID": 2008,
        "EventName": "APIEvent::DeviceDisarmed",
        "IsEncrypted": false,
        "Data": {}
    }));
    wait_until(Instant::now() + Duration::from_secs(10), || {
        (h.log().count(10004) > before).then_some(())
    })
    .await;
    wait_until(Instant::now() + Duration::from_secs(10), || {
        h.client.is_armed().then_some(())
    })
    .await;

    // GAP-05: ordered teardown. armed -> 10005 -> 10003 -> 1003 -> POPOPO.
    h.client.disconnect_and_wait(Duration::from_secs(30)).await;
    assert!(
        !h.client.is_connected(),
        "client must report disconnected after teardown"
    );
    let snap = wait_until(Instant::now() + Duration::from_secs(10), || {
        let snap = h.log();
        (snap.popopo >= 1).then_some(snap)
    })
    .await;
    let ids = snap.ids();
    let pos = |id: u64| {
        ids.iter()
            .position(|&x| x == id)
            .expect("teardown command seen")
    };
    assert!(pos(10005) < pos(10003), "Disarm before EndSession: {ids:?}");
    assert!(
        pos(10003) < pos(1003),
        "EndSession before DisconnectDevice: {ids:?}"
    );
    assert_eq!(snap.count(10005), 1, "exactly one teardown Disarm");
    assert_eq!(snap.count(10003), 1, "EndSession acked on first attempt");

    // Reconnect on a fresh socket: CommandNumber restarts at 1, then exit.
    h.connect().await;
    wait_until(Instant::now() + Duration::from_secs(15), || {
        let snap = h.log();
        (snap.sentinels >= 2 && snap.count(6000) >= 2).then_some(())
    })
    .await;
    let snap = h.log();
    assert_eq!(
        snap.command_numbers.first(),
        Some(&1),
        "CommandNumber must reset per socket: {:?}",
        snap.command_numbers
    );
    h.client.disconnect_and_wait(Duration::from_secs(30)).await;
    h.server_task.abort();
    h.cleanup();
}

/// TC-E2E02: `9034 MLMCommandFailed` during auth schedules the GAP-07 CoAP
/// repair ladder; the mock CoAP server receives `/cert` then `/dh` carrying the
/// cached comm key, and the resent `10001` completes the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e02_handshake_failure_triggers_coap_repair_then_success() {
    let mut h = Harness::new(
        "handshake-repair",
        ScriptOpts {
            fail_first_handshake: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(h.client.coap_port(), 5683, "production CoAP port");
    let coap_socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind coap");
    h.use_coap(&coap_socket);
    let coap_log: Arc<Mutex<Vec<String>>> = Arc::default();
    let coap_task = tokio::spawn(run_coap_mock(coap_socket, coap_log.clone()));
    h.connect().await;

    // First 10001 -> 9034 -> CoAP repair -> resent 10001 -> 9039 -> 10002.
    wait_until(Instant::now() + Duration::from_secs(40), || {
        let snap = h.log();
        (snap.count(10001) >= 2 && snap.count(10002) >= 1).then_some(())
    })
    .await;

    // CoAP /cert then /dh arrived; /dh payload = commKey;dhData;partnerId.
    let payloads = wait_until(Instant::now() + Duration::from_secs(15), || {
        let guard = coap_log.lock().expect("coap log lock");
        (guard.len() >= 2).then(|| guard.clone())
    })
    .await;
    assert!(
        payloads[0].starts_with("partner;"),
        "first CoAP POST must be /cert with partner;<pid>: {:?}",
        payloads[0]
    );
    let dh_fields: Vec<&str> = payloads[1].split(';').collect();
    assert_eq!(dh_fields.len(), 3, "/dh payload layout: {}", payloads[1]);
    assert_eq!(
        dh_fields[0],
        e2e_comm_seed_b64(),
        "/dh field 1 must be the KMS commKey, not the Z85 pubkey (GAP-02)"
    );
    assert_eq!(dh_fields[1], "e2e-exchange");
    assert_eq!(
        dh_fields[2],
        bootstrap::peer_id().expect("demo partner id"),
        "/dh must carry the DEMO partner id"
    );

    // Session completes after repair; arm + clean teardown.
    h.client.arm();
    wait_until(Instant::now() + Duration::from_secs(10), || {
        h.client.is_armed().then_some(())
    })
    .await;
    h.client.disconnect_and_wait(Duration::from_secs(30)).await;
    wait_until(Instant::now() + Duration::from_secs(10), || {
        (h.log().popopo >= 1).then_some(())
    })
    .await;
    coap_task.abort();
    h.cleanup();
}

/// TC-E2E03: `2024 PowerOff` sets `halt_disconnect`; teardown then sends
/// ONLY `POPOPO` (no Disarm/EndSession/DisconnectDevice) — GAP-05/GAP-18.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e03_power_off_halts_chain_and_teardown_sends_only_popopo() {
    let h = Harness::new(
        "power-off",
        ScriptOpts {
            power_off_at_ready: true,
            ..Default::default()
        },
    )
    .await;
    h.connect().await;

    // The device powers off right after session start; the worker closes and
    // runs the halted teardown automatically.
    wait_until(Instant::now() + Duration::from_secs(25), || {
        let snap = h.log();
        (snap.popopo >= 1).then_some(())
    })
    .await;

    // Give any (incorrect) extra teardown traffic a chance to show up.
    tokio::time::sleep(Duration::from_millis(750)).await;
    let snap = h.log();
    assert_eq!(
        snap.count(10005),
        0,
        "halted teardown must not Disarm: {:?}",
        snap.ids()
    );
    assert_eq!(
        snap.count(10003),
        0,
        "halted teardown must not EndSession: {:?}",
        snap.ids()
    );
    assert_eq!(
        snap.count(1003),
        0,
        "halted teardown must not DisconnectDevice: {:?}",
        snap.ids()
    );
    assert_eq!(snap.popopo, 1);
    assert!(
        !h.client.is_connected(),
        "worker must mark the client disconnected after halt"
    );
    h.server_task.abort();
    h.cleanup();
}

/// Connect with a rejected auth and a CoAP peer that never answers, and wait
/// until the repair upload is in flight.
async fn harness_stuck_in_handshake_repair(tag: &str) -> (Harness, UdpSocket) {
    let mut h = Harness::new(
        tag,
        ScriptOpts {
            fail_first_handshake: true,
            ..Default::default()
        },
    )
    .await;
    let silent = UdpSocket::bind("127.0.0.1:0").await.expect("bind coap");
    h.use_coap(&silent);
    h.connect().await;
    let mut buf = [0u8; 512];
    tokio::time::timeout(Duration::from_secs(10), silent.recv_from(&mut buf))
        .await
        .expect("handshake repair must upload over CoAP")
        .expect("recv");
    (h, silent)
}

/// TC-E2E04 (M3): while a repair upload waits on a silent CoAP peer, the worker
/// keeps the ZMTP heartbeat going and `Disconnect` runs the ordered teardown at
/// once. Awaited inline, the repair blocked both for minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e04_disconnect_and_heartbeats_work_during_handshake_repair() {
    let (h, _silent) = harness_stuck_in_handshake_repair("repair-disconnect").await;

    let before = h.log().heartbeats;
    wait_until(Instant::now() + Duration::from_secs(5), || {
        (h.log().heartbeats >= before + 2).then_some(())
    })
    .await;

    // No session was started, so the teardown is 1003, a 1 s flush, POPOPO.
    let start = Instant::now();
    h.client.disconnect_and_wait(Duration::from_secs(10)).await;
    let elapsed = start.elapsed();
    assert!(elapsed < Duration::from_secs(4), "took {elapsed:?}");
    let snap = wait_until(Instant::now() + Duration::from_secs(2), || {
        let snap = h.log();
        (snap.popopo == 1).then_some(snap)
    })
    .await;
    assert_eq!(snap.count(1003), 1, "{:?}", snap.ids());
    assert_eq!(
        snap.count(10001),
        1,
        "cancelled repair must not resend handshake"
    );
    h.cleanup();
}

/// TC-E2E05 (M3): a `9039` that arrives while the repair is still running
/// advances the session right away and cancels the repair.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e05_late_handshake_success_cancels_the_repair() {
    let (h, _silent) = harness_stuck_in_handshake_repair("repair-late-handshake").await;
    h.push_event(json!({
        "EventID": 9039,
        "EventName": "APIEvent::APIAuthenticationResult",
        "IsEncrypted": false,
        "Data": { "Status": 0 }
    }));
    h.wait_ready().await;
    assert_eq!(h.log().count(10001), 1);
    h.client.disconnect_and_wait(Duration::from_secs(10)).await;
    h.cleanup();
}

/// TC-E2E10: over USB the serial only arrives with `2006`. The saved profile of
/// that serial then logs in, without any profile fetch or CoAP upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e10_saved_profile_is_used_once_the_serial_is_known() {
    let h = Harness::new("cached-profile", ScriptOpts::default()).await;
    h.client.ctx.update_settings(|s| {
        s.monitors
            .mlm2pro
            .native_wifi
            .link_cache
            .insert("TESTSERIAL01".to_string(), e2e_creds());
    });
    h.client
        .connect_on_port(
            "127.0.0.1".to_string(),
            h.port,
            h.server_seed_z85.clone(),
            None,
            None,
            [0u8; 32],
        )
        .await
        .expect("connect");
    wait_until(Instant::now() + Duration::from_secs(10), || {
        (h.log().count(4029) >= 1).then_some(())
    })
    .await;
    assert_eq!(h.log().count(10001), 0, "no login without a serial");
    h.push_event(json!({
        "EventID": 2006,
        "IsEncrypted": false,
        "Data": { "Serial": "TESTSERIAL01", "State": 2 }
    }));
    h.wait_ready().await;
    let log = h.log();
    assert_eq!(log.count(10001), 1);
    assert_eq!(
        log.first_with(10001).expect("10001")["Data"]["ApiKey"],
        "e2e-seed-a"
    );
    assert!(!h.client.session_failed() && h.client.chain_started());
    h.client.disconnect_and_wait(Duration::from_secs(10)).await;
    h.cleanup();
}

/// TC-E2E11: a connection whose chain halted stays open by default, but closes
/// itself with a linger set (USB), so that the reconnect loop can try again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e11_failed_session_closes_after_its_linger() {
    for linger in [None, Some(Duration::from_millis(200))] {
        let mut h = Harness::new("failed-session", ScriptOpts::default()).await;
        h.client = h.client.with_failed_session_linger(linger);
        h.connect().await;
        wait_until(Instant::now() + Duration::from_secs(5), || {
            (h.log().count(6000) >= 1).then_some(())
        })
        .await;
        // Rejected before the login: the chain halts.
        h.push_event(json!({ "EventID": 9034, "IsEncrypted": false, "Data": {} }));
        wait_until(Instant::now() + Duration::from_secs(5), || {
            h.client.session_failed().then_some(())
        })
        .await;
        if linger.is_some() {
            wait_until(Instant::now() + Duration::from_secs(10), || {
                (!h.client.is_connected()).then_some(())
            })
            .await;
            wait_until(Instant::now() + Duration::from_secs(2), || {
                h.client
                    .ctx
                    .snapshot()
                    .lm_status
                    .starts_with("CONNECTION FAILED")
                    .then_some(())
            })
            .await;
            assert_eq!(h.log().popopo, 1);
        } else {
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(h.client.is_connected());
            h.client.disconnect_and_wait(Duration::from_secs(10)).await;
        }
        h.cleanup();
    }
}

/// TC-E2E12: a peer that goes silent with the socket still open (pulled USB
/// cable) is given up, without a teardown nobody would answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e12_silent_peer_is_given_up() {
    let mut h = Harness::new("silent-peer", ScriptOpts::default()).await;
    h.client = h.client.with_silence_limit(Some(Duration::from_secs(4)));
    h.connect().await;
    h.wait_ready().await;
    // Any event counts as a sign of life.
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        h.push_event(json!({ "EventID": 2006, "IsEncrypted": false, "Data": { "State": 2 } }));
    }
    assert!(h.client.is_connected(), "kept while events arrive");
    wait_until(Instant::now() + Duration::from_secs(10), || {
        (!h.client.is_connected()).then_some(())
    })
    .await;
    let log = h.log();
    assert_eq!((log.count(10003), log.count(1003), log.popopo), (0, 0, 0));
    h.server_task.abort();
    h.cleanup();
}

/// TC-E2E06 (H2): busy reply, then `9034`, then ack: three sends, armed, and
/// nothing further once armed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e06_arm_retries_after_busy_and_rejection() {
    let h = Harness::new(
        "arm-busy",
        ScriptOpts {
            arm_replies: vec![ArmReply::Busy, ArmReply::Reject],
            ..Default::default()
        },
    )
    .await;
    h.connect().await;
    h.wait_ready().await;

    let start = Instant::now();
    h.client.arm();
    h.wait_arm_count(3).await;
    assert!(
        start.elapsed() >= Duration::from_millis(1900),
        "each retry waits the 1 s busy pause"
    );
    wait_until(Instant::now() + Duration::from_secs(5), || {
        h.client.is_armed().then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(h.log().count(10004), 3);
    h.client.disconnect_and_wait(Duration::from_secs(10)).await;
    h.cleanup();
}

/// TC-E2E07 (H2): a device that never acks gets exactly three ARMs; a disarm
/// stops the retries; a later ARM starts over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e07_missing_arm_ack_is_bounded_and_disarm_stops_retries() {
    const WINDOW: Duration = Duration::from_millis(250);
    let mut h = Harness::new(
        "arm-silent",
        ScriptOpts {
            arm_replies: vec![ArmReply::Ignore; 4],
            ..Default::default()
        },
    )
    .await;
    h.client.arm_ack_window = WINDOW;
    h.connect().await;
    h.wait_ready().await;

    h.client.arm();
    h.wait_arm_count(3).await;
    tokio::time::sleep(WINDOW * 4).await;
    assert_eq!(h.log().count(10004), 3, "attempt budget");
    assert!(!h.client.is_armed());

    // Fourth ARM is ignored too, and disarmed before its window expires.
    h.client.arm();
    h.client.disarm();
    h.wait_arm_count(4).await;
    tokio::time::sleep(WINDOW * 4).await;
    assert_eq!(h.log().count(10004), 4, "disarm ends the retries");

    h.client.arm();
    wait_until(Instant::now() + Duration::from_secs(5), || {
        h.client.is_armed().then_some(())
    })
    .await;
    h.client.disconnect_and_wait(Duration::from_secs(10)).await;
    h.cleanup();
}

/// TC-E2E08: with the alignment gate on, the ready session stays disarmed and
/// connected until the GUI finishes the alignment; a reconnect prompts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e08_alignment_gate_holds_arm_until_start_session() {
    let h = Harness::new(
        "align-gate",
        ScriptOpts {
            expect_reconnect: true,
            ..Default::default()
        },
    )
    .await;
    let ctx = h.client.ctx.clone();
    h.connect().await;
    h.wait_ready().await;
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(
        h.log().count(10004),
        0,
        "no automatic ARM: {:?}",
        h.log().ids()
    );
    let snap = ctx.snapshot();
    assert!(snap.mlm2pro().native_rhost_connected);
    assert_eq!(snap.alignment_prompt_seq, 1);

    // Page 1 runs the Impact camera without a disarm handshake.
    h.client.auto_arm();
    h.client
        .start_camera_stream(crate::launch_monitor::mlm2pro::alignment::CAMERA_GS);
    h.client.stop_all_camera_streams();
    assert!(ctx.take_awaiting_alignment(), "held until Start Session");
    h.client.arm();
    wait_until(Instant::now() + Duration::from_secs(5), || {
        h.client.is_armed().then_some(())
    })
    .await;
    assert!(!ctx.awaiting_alignment());
    let ids = h.log().ids();
    let tail = &ids[ids.len() - 4..];
    assert_eq!(tail, [10009, 10010, 10010, 10004], "{ids:?}");

    h.client.disconnect_and_wait(Duration::from_secs(30)).await;
    h.connect().await;
    wait_until(Instant::now() + Duration::from_secs(15), || {
        (ctx.snapshot().alignment_prompt_seq == 2).then_some(())
    })
    .await;
    h.client.disconnect_and_wait(Duration::from_secs(30)).await;
    assert!(!ctx.awaiting_alignment(), "a disconnect ends the hold");
    h.cleanup();
}

/// TC-E2E09: the session never arms itself (the .NET behaviour). With the gate
/// off or in `--headless` it connects DISARMED — no `10004` without a request
/// — and an explicit ARM, the user's or the simulator's `201`, arms it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e09_session_stays_disarmed_until_asked_to_arm() {
    for (gate_off, headless) in [(true, false), (false, true)] {
        let h = Harness::new(
            "disarmed-until-asked",
            ScriptOpts {
                gate_off,
                headless,
                ..Default::default()
            },
        )
        .await;
        h.connect().await;
        // Let the chain run to READY, plus time any blind ARM would show up.
        wait_until(Instant::now() + Duration::from_secs(15), || {
            (h.log().count(10002) >= 1).then_some(())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            h.log().count(10004),
            0,
            "no ARM without a request: {:?}",
            h.log().ids()
        );
        let snap = h.client.ctx.snapshot();
        assert_eq!(snap.alignment_prompt_seq, 0);
        assert!(!snap.awaiting_alignment());
        assert!(!h.client.is_armed());

        // The user's ARM (or a simulator 201) arms it.
        h.client.arm();
        wait_until(Instant::now() + Duration::from_secs(10), || {
            h.client.is_armed().then_some(())
        })
        .await;
        assert_eq!(h.log().count(10004), 1);
        h.client.disconnect_and_wait(Duration::from_secs(30)).await;
        h.cleanup();
    }

}

/// The ball the user plays rides in every `SetSessionInfo` (`10008`), and
/// only the ball or the hand put a new one on the wire: the monitor's
/// [`SessionSyncGate`](crate::launch_monitor::mlm2pro::monitor::SessionSyncGate)
/// decides that, in `settings_changed` -> `sync_player_info` ->
/// `sync_session_info`, which is what this drives against the real worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e13_session_info_carries_the_ball() {
    use crate::launch_monitor::mlm2pro::monitor::SessionSyncGate;
    use crate::launch_monitor::mlm2pro::settings::BallType;
    use crate::launch_monitor::mlm2pro::rdc_zmq::{DEFAULT_BAROMETER_HPA, DEFAULT_TEMPERATURE_C};

    let h = Harness::new("ball", ScriptOpts::default()).await;
    h.connect().await;
    wait_until(Instant::now() + Duration::from_secs(15), || {
        (h.log().count(10002) >= 1).then_some(())
    })
    .await;
    let first = h
        .log()
        .first_with(10008)
        .expect("SetSessionInfo at session start")
        .clone();
    assert_eq!(
        first["Data"]["BallType"].as_i64(),
        Some(BallType::default().wire_id() as i64),
        "session start carries the default ball: {first}"
    );

    // The session's first sync always goes, whatever the settings say.
    let mut gate = SessionSyncGate::default();
    assert!(gate.should_sync(BallType::default(), "RH"));
    h.client
        .sync_session_info(0, DEFAULT_BAROMETER_HPA, DEFAULT_TEMPERATURE_C, 1);
    wait_until(Instant::now() + Duration::from_secs(10), || {
        (h.log().count(10008) >= 2).then_some(())
    })
    .await;

    // A settings change unrelated to the ball or the hand sends nothing.
    h.client.ctx.update_settings(|s| s.putting.putting_port = 1234);
    assert!(!gate.should_sync(BallType::default(), "RH"));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        h.log().count(10008),
        2,
        "an unrelated change put no SetSessionInfo on the wire"
    );

    // A ball change reaches the unit through exactly one SetSessionInfo.
    h.client.ctx.update_settings(|s| {
        s.monitors.mlm2pro.ball_type = BallType::Premium
    });
    assert!(gate.should_sync(BallType::Premium, "RH"));
    h.client
        .sync_session_info(0, DEFAULT_BAROMETER_HPA, DEFAULT_TEMPERATURE_C, 1);
    wait_until(Instant::now() + Duration::from_secs(10), || {
        (h.log().count(10008) >= 3).then_some(())
    })
    .await;
    let second = h
        .log()
        .commands
        .iter()
        .rev()
        .find(|(id, _)| *id == 10008)
        .map(|(_, v)| v)
        .expect("second SetSessionInfo")
        .clone();
    assert_eq!(
        second["Data"]["BallType"].as_i64(),
        Some(BallType::Premium.wire_id() as i64),
        "a ball saved during the session reaches the unit: {second}"
    );
    h.client.disconnect_and_wait(Duration::from_secs(30)).await;
    h.cleanup();
}

/// A ball change made while the session is still being set up — the worker
/// not [`ChainStage::Ready`](crate::launch_monitor::mlm2pro::rdc_zmq::ChainStage::Ready)
/// yet — is not marked sent and lost: the sync is stashed and goes out,
/// newest, when the session completes, so the unit ends up with the ball the
/// user picked (A.17).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_e2e14_ball_change_during_setup_reaches_the_unit() {
    use crate::launch_monitor::mlm2pro::monitor::SessionSyncGate;
    use crate::launch_monitor::mlm2pro::settings::BallType;
    use crate::launch_monitor::mlm2pro::rdc_zmq::{
        DEFAULT_BAROMETER_HPA, DEFAULT_TEMPERATURE_C,
    };

    let h = Harness::new("ball-setup", ScriptOpts::default()).await;
    h.connect().await;
    // The change lands while the chain is still starting, not Ready yet.
    h.client.ctx.update_settings(|s| {
        s.monitors.mlm2pro.ball_type = BallType::Premium
    });
    let mut gate = SessionSyncGate::default();
    assert!(gate.should_sync(BallType::Premium, "RH"));
    h.client
        .sync_session_info(0, DEFAULT_BAROMETER_HPA, DEFAULT_TEMPERATURE_C, 1);
    // The session completes and the stashed sync goes out with the new ball.
    wait_until(Instant::now() + Duration::from_secs(15), || {
        (h.log().count(10008) >= 2).then_some(())
    })
    .await;
    let last = h
        .log()
        .commands
        .iter()
        .rev()
        .find(|(id, _)| *id == 10008)
        .map(|(_, v)| v.clone())
        .expect("SetSessionInfo");
    assert_eq!(
        last["Data"]["BallType"].as_i64(),
        Some(BallType::Premium.wire_id() as i64),
        "the unit ends up with the newest ball: {last}"
    );
    h.client.disconnect_and_wait(Duration::from_secs(30)).await;
    h.cleanup();
}
