//! Offline end-to-end tests for the experimental MLM2XPRO Wi-Fi and USB modes.
//!
//! A scripted "unit" speaks the genuine CurveZMQ DEALER handshake plus the V3
//! wire protocol over `127.0.0.1`: sentinels, command results, events, shots
//! with late club data, `FileReady` and the chunked file download. The **real**
//! [`lan::connect`] and [`lan::LanConnection::run`] drive it through the real
//! [`Shared`](super::monitor::Shared), exactly as the driver does. The ports
//! are ephemeral, injected through [`lan::LanPorts`], so no fixed port is
//! ever bound and **no live unit or cloud service is touched**.
//!
//! The Bluetooth side of Wi-Fi mode is covered by the join-answer tests at the
//! bottom: in-memory V3 packets, the provisioning reply with its IP, a wrong
//! password, a missing address, truncated frames and unknown events.

use super::ball::BallType;
use super::framing;
use super::lan::{self, LanPorts, RunEnd};
use super::mode::ConnectionMode;
use super::monitor::Shared;
use super::protocol::{self, fixtures};
use super::session::{Desired, SessionInfo};
use super::trace::{AttemptOutcome, TraceLog, TAG_LAN};
use super::wifi::{self, JoinOutcome};
use crate::launch_monitor::mlm::bootstrap::{self, LinkProfile};
use crate::launch_monitor::mlm::curvezmq::tests::{
    accept_curve_handshake, read_client_message, read_frame_raw_opt, send_message,
    unseal_server_message, AcceptedCurve,
};
use crate::launch_monitor::mlm::curvezmq::zmtp::ZMTP_FLAG_COMMAND;
use crate::launch_monitor::mlm::curvezmq::{z85_encode, BOX_PREFIX_MSG_CLIENT};
use crate::launch_monitor::mlm::file_transfer::crc32;
use crate::launch_monitor::mlm::ids;
use crate::launch_monitor::mlm::test_helpers::{event_plain, run_coap_mock, CoapMockConfig};
use crate::launch_monitor::MonitorEvent;
use crate::logger::LogLevel;
use crate::open_connect::{OpenConnectApiMessage, Provenance};
use crate::state::{BackendCommand, SharedContext};
use crate::video::ShotClipDownload;
use btleplug::api::ValueNotification;
use crypto_box::SecretKey;
use rand::rngs::OsRng;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

/// The test unit's serial. Looks real, means nothing.
const SERIAL: &str = "M2X00E2ETEST01";
/// The unit's name, as a real one is: it contains the serial, so every log
/// line carrying the name must mask it.
const UNIT_NAME: &str = "MLM2-M2X00E2ETEST01";
/// A home address that must never reach the log in full. The value is in the
/// documentation range (RFC 5737): never a real LAN address.
const HOME_IP: &str = "192.0.2.77";
/// A MAC that must never reach the log at all.
const FAKE_MAC: &str = "84:2F:57:AB:CD:EF";

/// The unit's file paths carry its name, as the real ones do.
fn swing_path() -> String {
    format!("/userdata/videos/{UNIT_NAME}_swing.mp4")
}

/// The download queue is one process-wide worker: two tests announcing files
/// at once would have their downloads wait behind each other's retries (a
/// missing file alone takes four attempts with backoff). The tests that
/// announce files take this lock for their whole run, so their downloads
/// never contend.
static DOWNLOAD_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn lock_downloads() -> tokio::sync::MutexGuard<'static, ()> {
    DOWNLOAD_TESTS.lock().await
}

fn impact_path() -> String {
    format!("/userdata/videos/{UNIT_NAME}_impact.mp4")
}
/// The Wi-Fi secrets of the simulated session.
const WIFI_SSID: &str = "TestNetSecret";
const WIFI_PHRASE: &str = "Sup3rSecretWifiPhrase!";

/// The test link profile: complete, so no cloud fetch happens.
fn test_profile() -> LinkProfile {
    LinkProfile {
        comm_seed: base64_of(&[9u8; 32]),
        exchange_blob: "e2e-xpro-dh-blob".into(),
        session_seed_a: "e2e-xpro-session-key-a".into(),
        session_seed_b: "e2e-xpro-session-secret-b".into(),
        coap_sent: false,
        last_known_ip: String::new(),
    }
}

fn base64_of(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The static V3 comm key, as the unit would have it.
fn static_key() -> [u8; 32] {
    let text =
        String::from_utf8(ids::unscramble_embedded(ids::STATIC_COMM_SEED_HEX).unwrap()).unwrap();
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap()
        .try_into()
        .unwrap()
}

/// How the scripted unit answers `APIAuthenticate`.
#[derive(Clone, Copy, PartialEq, Default)]
enum AuthScript {
    /// Accept whatever comes.
    #[default]
    Accept,
    /// Refuse the first attempt with `code`, accept later ones.
    RefuseOnce(i32),
    /// Refuse every attempt with `code`.
    Refuse(i32),
    /// Refuse the first `n` attempts with `code`, accept later ones.
    RefuseFirst(usize, i32),
    /// Answer "unknown command", as a unit without this step would.
    Unsupported,
}

#[derive(Default)]
struct XproOpts {
    auth: AuthScript,
    /// Answer `PIPIPI_DR` with an `EventID 0` announcement.
    announce: bool,
    /// The serial of `GetDeviceInfo`; `None` keeps it out of the answer.
    serial: Option<String>,
    /// Hang up right after the shot-completed event.
    close_after_shot: bool,
    /// Files the chunk server serves, by device path.
    files: Vec<(String, Vec<u8>)>,
    /// `(CommandID, code)` the unit refuses with, instead of answering.
    refuse: Vec<(u64, i32)>,
    /// Answer no application frame at all - no announcement, no results, no
    /// events - while the ZMTP handshake still runs. The 2026-12-20 tester's
    /// unit did exactly this.
    silent: bool,
    /// Answer every client ZMTP PING with a sealed PONG (the real unit's
    /// keep-alive answer); off, the client's PINGs go unanswered.
    answer_pings: bool,
    /// Never answer `1003 DisconnectDevice` (the unit usually does not).
    no_disconnect_answer: bool,
    /// Answer `1003` the way FW 6 does: error 16 "Unsupported command on
    /// this device", `CommandNumber` 0 (2026-12-27 log).
    unsupported_disconnect: bool,
    /// Serve a loopback CoAP `/cert` + `/dh` mock and let the client
    /// re-provision; the unit then accepts a new DEALER after `POPOPO`.
    coap: bool,
    /// Arm itself again (`2007`, no `10004`) right after every disarm, the
    /// way the FW 6.0.9 unit did in the 2026-12-24 live loop.
    rearm_after_disarm: bool,
    /// Toggle itself at session start, the way the FW 6.0.9 unit did in the
    /// 2026-12-26 live Wi-Fi run: 2008, 2008, 2007, 2008, 2008, 2008 right
    /// after `StartSession`, with no Arm/Disarm sent.
    self_arm_at_start: bool,
}

/// What the scripted unit records.
#[derive(Default, Clone)]
struct DeviceLog {
    /// `(CommandID, envelope)` of every command, in order.
    commands: Vec<(u64, Value)>,
    sentinels: usize,
    popopo: usize,
    /// Which key encrypted each `APIAuthenticate`, and whether its session
    /// keys were empty.
    auth_attempts: Vec<AuthSeen>,
    heartbeats: usize,
    /// Every non-JSON text the device read, for debugging.
    texts: Vec<String>,
    /// What the unit saw, in order across its DEALER connections and the
    /// CoAP mock: `connect`, `POPOPO`, `closed`, `coap /cert`, `coap /dh`
    /// and the command ids as text.
    order: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct AuthSeen {
    /// The body opened under the profile's comm key.
    profile_key: bool,
    /// The body opened under the static V3 key.
    static_key: bool,
    /// The body opened under the factory null licence's comm key.
    factory_key: bool,
    /// The plaintext fallback: the body was the JSON itself.
    plaintext: bool,
    api_key_empty: bool,
}

impl DeviceLog {
    fn ids(&self) -> Vec<u64> {
        self.commands.iter().map(|(id, _)| *id).collect()
    }

    fn count(&self, id: u64) -> usize {
        self.commands.iter().filter(|(cid, _)| *cid == id).count()
    }
}

/// A V3 command result envelope carrying the unit's CommandID. The real unit
/// answered the successful SetDeviceTime with CommandNumber 0 and CommandID
/// 6000 (2026-12-20 log); a join answer can carry the same zero shape.
fn result_with_id(number: u64, id: u64, code: i32, data: Value) -> Value {
    json!({
        "EventID": 10100, "EventName": "APIEvent::CommandResult",
        "EventNumber": 1, "DeviceID": 0, "IsEncrypted": false,
        "Data": {
            "CommandNumber": number, "CommandID": id, "ErrorCode": code,
            "Message": "", "Data": data, "IsEncrypted": false,
        },
    })
}

/// A V3 command result envelope.
fn result(number: u64, code: i32, data: Value) -> Value {
    result_with_id(number, 0, code, data)
}

fn event(id: u16, name: &str, data: Value) -> Value {
    json!({
        "EventID": id, "EventName": name, "EventNumber": 1,
        "DeviceID": 0, "IsEncrypted": false, "Data": data,
    })
}

/// Open which key the auth body was encrypted under, if any. The plaintext
/// fallback needs no key: its body is the JSON itself.
fn auth_seen(envelope: &Value, profile: &LinkProfile) -> Option<AuthSeen> {
    use base64::Engine as _;
    let data = envelope.get("Data")?;
    let empty_api = |body: &serde_json::Map<String, Value>| {
        body.get("ApiKey")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
    };
    if let Some(body) = data.as_object() {
        return Some(AuthSeen {
            profile_key: false,
            static_key: false,
            factory_key: true,
            plaintext: true,
            api_key_empty: empty_api(body),
        });
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_str()?)
        .ok()?;
    let opens = |key: &[u8; 32]| {
        crate::transform::unscramble_with_offset(&bytes, key, &protocol::COMM_OFFSET)
            .ok()
            .and_then(|plain| serde_json::from_slice::<Value>(&plain).ok())
    };
    let profile_key: [u8; 32] = base64::engine::general_purpose::STANDARD
        .decode(profile.comm_seed.trim())
        .ok()?
        .try_into()
        .ok()?;
    let factory_key: [u8; 32] = base64::engine::general_purpose::STANDARD
        .decode(ids::factory_null_licence().ok()?.comm_key.trim())
        .ok()?
        .try_into()
        .ok()?;
    let (under_profile, under_static, body) = match (
        opens(&profile_key),
        opens(&static_key()),
        opens(&factory_key),
    ) {
        (Some(body), _, _) => (true, false, body),
        (None, Some(body), _) => (false, true, body),
        (None, None, Some(body)) => (false, false, body),
        _ => return None,
    };
    let empty = serde_json::Map::new();
    Some(AuthSeen {
        profile_key: under_profile,
        static_key: under_static,
        factory_key: !under_profile && !under_static,
        plaintext: false,
        api_key_empty: empty_api(body.as_object().unwrap_or(&empty)),
    })
}

/// The scripted V3 unit: CurveZMQ handshake, then reactive command handling
/// plus an injection channel for unit-side events. Runs until `POPOPO`.
async fn run_xpro_device(
    listener: TcpListener,
    server_private: SecretKey,
    profile: LinkProfile,
    opts: XproOpts,
    log: Arc<Mutex<DeviceLog>>,
    mut event_rx: mpsc::UnboundedReceiver<Value>,
) {
    let mut auth_attempts = 0;
    // One pass per DEALER connection. Without `opts.coap` the script ends
    // with the first connection, as a single-session unit does.
    'connections: loop {
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;
        log.lock().unwrap().order.push("connect".into());
        let mut nonce: u64 = 0;
        let mut closed = false;
        loop {
            let mut out_events: Vec<Value> = Vec::new();
            let frame = tokio::select! {
                // A closed connection ends the script: the client is gone.
                frame = read_frame_raw_opt(&mut stream) => match frame {
                    Some(frame) => Some(frame),
                    None => {
                        log.lock().unwrap().order.push("closed".into());
                        if opts.coap {
                            continue 'connections;
                        }
                        return;
                    }
                },
                event = event_rx.recv() => match event {
                    Some(event) => {
                        if opts.close_after_shot
                            && event.get("EventID").and_then(Value::as_u64) == Some(2039)
                        {
                            closed = true;
                        }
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
                        log.lock().unwrap().heartbeats += 1;
                        if opts.answer_pings
                            && plain[1..]
                                .starts_with(crate::launch_monitor::mlm::curvezmq::zmtp::PING_NAME)
                        {
                            nonce += 1;
                            let pong =
                                crate::launch_monitor::mlm::curvezmq::zmtp::command_plaintext(
                                    &crate::launch_monitor::mlm::curvezmq::zmtp::build_pong(b""),
                                );
                            send_message(&mut stream, &curve_box, nonce, &pong).await;
                        }
                    } else if !plain.is_empty() {
                        let text = String::from_utf8_lossy(&plain[1..]).to_string();
                        if !text.is_empty() && !text.starts_with('{') {
                            log.lock().unwrap().texts.push(text.clone());
                        }
                        if text.as_bytes() == b"PIPIPI_DR" {
                            log.lock().unwrap().sentinels += 1;
                            if opts.announce {
                                out_events.push(event(0, "APIEvent::Announce", Value::Null));
                            }
                        } else if text.as_bytes() == b"POPOPO" {
                            {
                                let mut log = log.lock().unwrap();
                                log.popopo += 1;
                                log.order.push("POPOPO".into());
                            }
                            if opts.coap {
                                continue 'connections;
                            }
                            return;
                        } else if let Ok(envelope) = serde_json::from_str::<Value>(&text) {
                            if let Some(id) = envelope.get("CommandID").and_then(Value::as_u64) {
                                let number = envelope
                                    .get("CommandNumber")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                                {
                                    let mut log = log.lock().unwrap();
                                    log.commands.push((id, envelope.clone()));
                                    log.order.push(id.to_string());
                                }
                                if let Some((_, code)) =
                                    opts.refuse.iter().find(|(rid, _)| *rid == id)
                                {
                                    // The scripted refusal: the unit's code, no event.
                                    out_events.push(result(number, *code, Value::Null));
                                } else {
                                    match id {
                                // Time and session info: answered, no event.
                                6000 | 10008 | 10021 => {
                                    out_events.push(result(number, 0, Value::Null));
                                }
                                4029 => {
                                    out_events.push(result(number, 0, Value::Null));
                                    out_events.push(event(
                                        9040,
                                        "APIEvent::SetPartnerIdResult",
                                        Value::Null,
                                    ));
                                }
                                10001 => {
                                    auth_attempts += 1;
                                    if let Some(seen) = auth_seen(&envelope, &profile) {
                                        log.lock().unwrap().auth_attempts.push(seen);
                                    }
                                    let code = match opts.auth {
                                        AuthScript::Accept => 0,
                                        AuthScript::RefuseOnce(code) if auth_attempts == 1 => code,
                                        AuthScript::RefuseOnce(_) => 0,
                                        AuthScript::Refuse(code) => code,
                                        AuthScript::RefuseFirst(n, code) if auth_attempts <= n => code,
                                        AuthScript::RefuseFirst(..) => 0,
                                        AuthScript::Unsupported => 103,
                                    };
                                    out_events.push(result(number, code, Value::Null));
                                }
                                10026 => {
                                    let mut info = json!({
                                        "ApiVersion": "3.1.0", "FwVersion": "1.2.3",
                                        "Name": UNIT_NAME, "Product": "MLM2XPRO",
                                    });
                                    if let Some(serial) = &opts.serial {
                                        info["SerialNo"] = json!(serial);
                                    }
                                    out_events.push(result(number, 0, info));
                                }
                                10007 => out_events.push(result(
                                    number,
                                    0,
                                    json!({"BatteryStatus": {"Percentage": 80, "IsCharging": false}}),
                                )),
                                10002 | 10003 => {
                                    out_events.push(result(number, 0, Value::Null));
                                    if id == 10002 && opts.self_arm_at_start {
                                        for (code, name) in [
                                            (2008, "APIEvent::DeviceDisarmed"),
                                            (2008, "APIEvent::DeviceDisarmed"),
                                            (2007, "APIEvent::DeviceArmed"),
                                        ] {
                                            out_events.push(event(code, name, Value::Null));
                                        }
                                    }
                                }
                                1003 if opts.unsupported_disconnect => {
                                    out_events.push(event(
                                        10100,
                                        "APIEvent::CommandResult",
                                        json!({"CommandID": 1003, "CommandNumber": 0,
                                            "Data": {}, "ErrorCode": 16, "IsEncrypted": false,
                                            "Message": "Unsupported command on this device"}),
                                    ));
                                }
                                1003 => {
                                    if !opts.no_disconnect_answer {
                                        out_events.push(result(number, 0, Value::Null));
                                    }
                                }
                                10004 => {
                                    out_events.push(result(number, 0, Value::Null));
                                    out_events.push(event(2007, "APIEvent::DeviceArmed", Value::Null));
                                }
                                10005 => {
                                    out_events.push(result(number, 0, Value::Null));
                                    out_events.push(event(2008, "APIEvent::DeviceDisarmed", Value::Null));
                                    if opts.rearm_after_disarm {
                                        out_events.push(event(2007, "APIEvent::DeviceArmed", Value::Null));
                                    }
                                }
                                10009 => {
                                    let camera = envelope["Data"]["CameraId"].as_u64().unwrap_or(0);
                                    let url = if camera == 1 {
                                        "rtsp://0.0.0.0:1554/rapsodo/impact"
                                    } else {
                                        "rtsp://0.0.0.0:554/rapsodo/live"
                                    };
                                    out_events.push(result(number, 0, Value::Null));
                                    out_events.push(event(
                                        9000,
                                        "APIEvent::MLMRTSPStreamStarted",
                                        json!({"CameraId": camera, "Url": url, "Width": 768, "Height": 720, "Fps": 20}),
                                    ));
                                }
                                10010 => {
                                    let camera = envelope["Data"]["CameraId"].as_u64().unwrap_or(0);
                                    out_events.push(result(number, 0, Value::Null));
                                    out_events.push(event(
                                        9001,
                                        "APIEvent::MLMRTSPStreamStopped",
                                        json!({"CameraId": camera}),
                                    ));
                                }
                                _ => {
                                    // Unknown commands get the unit's "unknown command".
                                    out_events.push(result(number, 103, Value::Null));
                                }
                                }
                                }
                            }
                        }
                    }
                }
                // Client ZMTP control frames (keep-alive PINGs) are answered by
                // the transport itself; nothing to do here.
            }
            if opts.silent {
                // The silent unit: it read and counted everything above and
                // answers none of it.
                out_events.clear();
            }
            for event in out_events {
                nonce += 1;
                send_message(&mut stream, &curve_box, nonce, &event_plain(&event)).await;
            }
            if closed {
                return;
            }
        }
    }
}

/// The chunked file server, as the real unit serves one client at a time.
async fn run_file_server(
    listener: TcpListener,
    server_private: SecretKey,
    files: HashMap<String, Vec<u8>>,
    requests: Arc<Mutex<Vec<String>>>,
) {
    loop {
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;
        let mut nonce = 2;
        let mut file: Option<(Vec<u8>, usize)> = None;
        let mut open = [0u8; 1];
        while stream.peek(&mut open).await.is_ok_and(|n| n > 0) {
            let plain = read_client_message(&mut stream, &curve_box).await;
            let Ok(message) = serde_json::from_slice::<Value>(&plain[1..]) else {
                continue;
            };
            if let Some(name) = message["filename"].as_str() {
                let size = message["chunk_size"].as_u64().unwrap_or(65536) as usize;
                if let Some(data) = files.get(name) {
                    file = Some((data.clone(), size));
                    requests.lock().unwrap().push(name.to_string());
                }
                continue;
            }
            let Some((data, size)) = file.clone() else {
                continue;
            };
            let index = (message["chunk_index"].as_u64().unwrap_or(0) as usize).min(data.len() - 1);
            let chunks: Vec<&[u8]> = data.chunks(size).collect();
            let Some(chunk) = chunks.get(index) else {
                continue;
            };
            let info = json!({
                "chunk_index": index,
                "crc32_checksum": crc32(chunk),
                "last_chunk": index + 1 == chunks.len(),
            })
            .to_string();
            for (more, part) in [(1u8, info.as_bytes()), (0, *chunk)] {
                let plain = [&[more], part].concat();
                send_message(&mut stream, &curve_box, nonce, &plain).await;
                nonce += 1;
            }
            if index + 1 == chunks.len() {
                // The transfer is complete; the next client connects fresh.
                break;
            }
        }
    }
}

struct Harness {
    ctx: SharedContext,
    cmd_rx: mpsc::UnboundedReceiver<BackendCommand>,
    event_rx: mpsc::UnboundedReceiver<MonitorEvent>,
    shared: Arc<Shared>,
    trace: TraceLog,
    device_log: Arc<Mutex<DeviceLog>>,
    unit_events: mpsc::UnboundedSender<Value>,
    file_requests: Arc<Mutex<Vec<String>>>,
    ports: LanPorts,
    dir: std::path::PathBuf,
    /// The folder removes itself with this guard; [`Harness::take_dir_guard`]
    /// hands it to a caller that keeps writing settings through the context
    /// it got back.
    guard: Option<crate::testdirs::TempDirGuard>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    run: Option<tokio::task::JoinHandle<RunEnd>>,
    commands: Option<mpsc::UnboundedSender<super::link::LinkCommand>>,
}

impl Harness {
    /// Start every mock: the RDC channel with its seed bootstrap, and - when
    /// `opts.files` is not empty - the chunked file server with its own seed.
    /// The CoAP exchange is mocked only with `opts.coap`, on an ephemeral
    /// loopback UDP port; otherwise the re-provisioning is off. The harness
    /// connects with `probe_ports: false` (the connect step traces the skip),
    /// so no fixed port is ever touched.
    async fn start(tag: &str, opts: XproOpts) -> Harness {
        let guard = crate::testdirs::TempDirGuard::new(&format!("e2e-{tag}"));
        let dir = guard.path().to_path_buf();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), cmd_tx);
        // The level lives in the settings: `update_settings` re-applies it.
        ctx.update_settings(|s| {
            s.application_settings.log_level = LogLevel::Trace;
            s.video.auto_download_shot_videos = true;
            s.monitors.mlm2pro.native_wifi.wifi_ssid = WIFI_SSID.into();
            s.monitors.mlm2pro.native_wifi.wifi_phrase = WIFI_PHRASE.into();
            // These tests were written against the waiting behaviour (club
            // data merges into the shot packet); the no-wait mode has its
            // own tests.
            s.open_connect.wait_for_club_data = true;
        });

        // The RDC channel and its seed bootstrap.
        let rdc = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let rdc_port = rdc.local_addr().unwrap().port();
        let seed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let seed_port = seed_listener.local_addr().unwrap().port();
        let mut rng = OsRng;
        let server_private = SecretKey::generate(&mut rng);
        let server_z85 = z85_encode(server_private.public_key().as_bytes());

        // The file channel and its seed, when files are served.
        let files = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let files_port = files.local_addr().unwrap().port();
        let files_seed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let files_seed_port = files_seed.local_addr().unwrap().port();
        let files_private = SecretKey::generate(&mut rng);
        let files_z85 = z85_encode(files_private.public_key().as_bytes());

        let device_log: Arc<Mutex<DeviceLog>> = Arc::default();
        let (unit_tx, unit_rx) = mpsc::unbounded_channel();
        let file_requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let profile = test_profile();
        // The files the chunk server serves; the device task ignores them.
        let files_map: HashMap<String, Vec<u8>> = opts
            .files
            .iter()
            .map(|(name, data)| (name.clone(), data.clone()))
            .collect();
        let serve_files = !files_map.is_empty();
        // The CoAP mock, only when the test asks for the re-provisioning.
        let serve_coap = opts.coap;
        let coap_sock = if serve_coap {
            Some(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap())
        } else {
            None
        };
        let coap_port = coap_sock
            .as_ref()
            .map(|s| s.local_addr().unwrap().port())
            .unwrap_or(0);

        let mut tasks = vec![tokio::spawn(run_xpro_device(
            rdc,
            server_private,
            profile.clone(),
            opts,
            Arc::clone(&device_log),
            unit_rx,
        ))];
        tasks.push(tokio::spawn(async move {
            loop {
                bootstrap::serve_server_seed(&seed_listener, &server_z85).await;
            }
        }));
        if let Some(sock) = coap_sock {
            let coap_log = Arc::clone(&device_log);
            let cfg = CoapMockConfig {
                header_byte: 0x60, // ACK
                empty_204_for_cert: true,
                echo_token: false,
            };
            tasks.push(tokio::spawn(run_coap_mock(sock, cfg, move |packet| {
                // The client sends no token, so the Uri-Path option follows the
                // 4-byte header: `0xB4 "cert"` or `0xB2 "dh"`.
                let is_cert = packet.get(4..9) == Some(&b"\xB4cert"[..]);
                coap_log
                    .lock()
                    .unwrap()
                    .order
                    .push(if is_cert { "coap /cert" } else { "coap /dh" }.into());
            })));
        }
        if serve_files {
            tasks.push(tokio::spawn(run_file_server(
                files,
                files_private,
                files_map,
                Arc::clone(&file_requests),
            )));
            tasks.push(tokio::spawn(async move {
                loop {
                    bootstrap::serve_server_seed(&files_seed, &files_z85).await;
                }
            }));
        } else {
            drop(files);
            drop(files_seed);
        }

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let shared = Shared::new(ctx.clone(), event_tx);
        let trace = TraceLog::new(ctx.logger.clone(), TAG_LAN, 1, "experimental test mode");
        trace.add_link_secrets(WIFI_SSID, WIFI_PHRASE, Some(&profile));
        trace.add_secret(SERIAL, "serial");
        shared.set_trace(Some(Arc::new(trace.clone())));

        let ports = LanPorts {
            rdc: rdc_port,
            seed: seed_port,
            files_data: files_port,
            files_seed: files_seed_port,
            probe_ports: false,
            // The re-provisioning only runs against the loopback CoAP mock.
            provision: serve_coap,
            coap: coap_port,
            reopen_settle: Duration::from_millis(50),
            ..LanPorts::default()
        };
        Harness {
            ctx,
            cmd_rx,
            event_rx,
            shared,
            trace,
            device_log,
            unit_events: unit_tx,
            file_requests,
            ports,
            dir,
            guard: Some(guard),
            tasks,
            run: None,
            commands: None,
        }
    }
    /// Connect the real LAN client and start the conversation task.
    async fn connect(&mut self, serial: Option<&str>, cached: Option<LinkProfile>) {
        self.connect_with(serial, cached, |_| {}).await;
    }

    /// [`Harness::connect`], with `tweak` applied to the connection before it
    /// runs (the re-provision mode and the fake cloud).
    async fn connect_with(
        &mut self,
        serial: Option<&str>,
        cached: Option<LinkProfile>,
        tweak: impl FnOnce(&mut lan::LanConnection),
    ) {
        let mut connection = lan::connect(
            "127.0.0.1",
            serial,
            move |_| cached,
            self.ports,
            test_desired(),
            &Arc::new(self.trace.clone()),
        )
        .await
        .expect("the loopback unit must accept the connection");
        tweak(&mut connection);
        if let Some(serial) = serial {
            self.shared.set_serial(Some(serial.to_string()));
        }
        let (tx, rx) = mpsc::unbounded_channel();
        self.commands = Some(tx.clone());
        self.shared.set_commands(Some(tx));
        let shared = Arc::clone(&self.shared);
        let trace_for_task = Arc::new(self.trace.clone());
        let handle = tokio::spawn(async move {
            let end = connection.run(rx, &shared, &trace_for_task).await;
            let outcome = match &end {
                RunEnd::Stopped => AttemptOutcome::Ended("disconnected".into()),
                RunEnd::Lost(reason) => AttemptOutcome::Lost(reason.clone()),
                RunEnd::Unusable(reason) => AttemptOutcome::Unusable(reason.clone()),
            };
            shared.link_closed();
            shared.set_trace(None);
            trace_for_task.summary(&outcome);
            end
        });
        self.run = Some(handle);
    }

    fn log(&self) -> DeviceLog {
        self.device_log.lock().unwrap().clone()
    }

    /// Inject a unit-side event.
    fn push_event(&self, event: Value) {
        self.unit_events.send(event).expect("unit event channel");
    }

    /// Ask the conversation to stop, and wait for the teardown.
    async fn stop(&mut self) -> RunEnd {
        let (tx, ack) = tokio::sync::oneshot::channel();
        self.commands
            .as_ref()
            .expect("a running connection")
            .send(super::link::LinkCommand::Stop(tx))
            .expect("connection task");
        let _ = tokio::time::timeout(Duration::from_secs(10), ack).await;
        self.run
            .take()
            .expect("run task")
            .await
            .expect("run task panics")
    }

    /// Wait for the next `MonitorEvent::Shot`, skipping the status updates
    /// the channel also carries.
    async fn next_shot(&mut self) -> MonitorEvent {
        loop {
            let event = wait_for(self.event_rx.recv(), Duration::from_secs(15))
                .await
                .expect("a monitor event arrives");
            if matches!(event, MonitorEvent::Shot(_)) {
                return event;
            }
        }
    }

    /// Wait for the next `BackendCommand::ShotClipReady`.
    async fn next_clip(&mut self) -> ShotClipDownload {
        loop {
            let command = wait_for(self.cmd_rx.recv(), Duration::from_secs(30)).await;
            if let Some(BackendCommand::ShotClipReady(clip)) = command {
                return clip;
            }
        }
    }

    /// Wait for the next `BackendCommand::ShotImpactZipReady`: the shot id
    /// the driver resolved and the temporary zip's path.
    async fn next_zip(&mut self) -> (Option<String>, std::path::PathBuf) {
        loop {
            let command = wait_for(self.cmd_rx.recv(), Duration::from_secs(30)).await;
            if let Some(BackendCommand::ShotImpactZipReady { shot_id, path }) = command {
                return (shot_id, path);
            }
        }
    }

    fn log_text(&self) -> String {
        // The file thread writes asynchronously: flush before reading.
        self.ctx.logger.flush_now();
        std::fs::read_to_string(self.dir.join("appLog.log")).unwrap_or_default()
    }

    fn cleanup(&self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Some(run) = &self.run {
            run.abort();
        }
        // The folder removes itself with its guard, unless a caller took
        // it to keep writing settings through the context it got back.
        if self.guard.is_some() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Hands the folder guard to a caller that keeps using the context:
    /// the folder lives until the caller's test ends.
    fn take_dir_guard(&mut self) -> crate::testdirs::TempDirGuard {
        self.guard.take().expect("the guard is here")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Poll a future with a deadline; panics when it never yields.
async fn wait_for<T>(future: impl std::future::Future<Output = T>, timeout: Duration) -> T {
    match tokio::time::timeout(timeout, future).await {
        Ok(value) => value,
        Err(_) => panic!("timed out after {timeout:?}"),
    }
}

fn test_desired() -> Desired {
    Desired {
        armed: false,
        arm_requests: 0,
        club: Some("DR".into()),
        info: SessionInfo {
            ball_type: 1,
            session_type: 3,
            barometer: 1013.0,
            temperature: 20.0,
            handedness: 1,
        },
        sleep: None,
        wait_for_club: true,
    }
}

/// Arm and disarm through the shared state, the way the driver does.
async fn arm_and_disarm(h: &mut Harness) {
    h.shared.set_armed(true);
    wait_until_command(h, 10004, 15).await;
    h.shared.set_armed(false);
    wait_until_command(h, 10005, 15).await;
}

async fn wait_until_command(h: &Harness, command: u64, secs: u64) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if h.log().count(command) > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!(
        "command {command} never reached the unit; the unit saw {:?}",
        h.log().ids()
    );
}

async fn wait_until_text(h: &Harness, needle: &str, secs: u64) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if h.log_text().contains(needle) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{needle:?} never reached the log");
}

// ---------------------------------------------------------------------------
// The Wi-Fi mode session
// ---------------------------------------------------------------------------

/// A full session over the loopback unit, the way Wi-Fi mode runs it: the
/// serial is known from the Bluetooth name, the profile is cached, the unit
/// announces itself, and everything from authentication to teardown is traced.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_session_runs_over_the_loopback_unit() {
    let mut h = Harness::start(
        "full",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    let profile = test_profile();
    h.connect(Some(SERIAL), Some(profile.clone())).await;

    // The handshake, in the unit's required order: the prejoin three
    // (time, partner id, device info), the battery check, then the
    // authentication — its encrypted payload embeds the UTC TS, so the
    // clock sync always runs first — and the session setup after it.
    wait_until_command(&h, 6000, 15).await;
    wait_until_command(&h, 4029, 15).await;
    wait_until_command(&h, 10026, 15).await;
    wait_until_command(&h, 10007, 15).await;
    wait_until_command(&h, 10001, 15).await;

    let log = h.log();
    // This is also the proof of the post-join re-handshake: the Wi-Fi join
    // ends at start_lan -> lan::connect -> Session::new, and that session
    // re-runs the time and partner id on the new leg - time FIRST, then the
    // partner id (FINDINGS 4.2). The order above is the one the protocol
    // requires after a transport change, with the authentication behind it:
    // the encrypted auth body needs the synced clock.
    let ids = log.ids();
    assert_eq!(
        ids.first(),
        Some(&6000),
        "the clock sync is the first command: {ids:?}"
    );
    let pos = |id: u64| ids.iter().position(|x| *x == id).expect("the command ran");
    assert!(
        pos(6000) < pos(4029),
        "the vendor syncs time before the partner id"
    );
    assert!(
        pos(4029) < pos(10026) && pos(10026) < pos(10007) && pos(10007) < pos(10001),
        "the auth runs after the whole vendor handshake: {ids:?}"
    );
    // And it ran under the profile's keys, encrypted under the static key
    // first (the form FW 6.0.9 takes in one round trip).
    assert!(!log.auth_attempts.is_empty(), "the auth body opened");
    assert!(
        log.auth_attempts[0].static_key && !log.auth_attempts[0].api_key_empty,
        "{:?}",
        log.auth_attempts[0]
    );

    // Arm, shoot, and the shot reaches the backend with its late club data.
    arm_and_disarm(&mut h).await;
    h.push_event(event(9043, "APIEvent::ShotTrigger", Value::Null));
    h.push_event(event(2006, "APIEvent::ShotParameters", fixtures::shot()));
    h.push_event(event(
        2021,
        "APIEvent::ClubDataParameters",
        json!({"AttackAngle": -2.0, "ClubPath": 1.0, "ValidClubParams": true}),
    ));
    h.push_event(event(2039, "APIEvent::ShotCompleted", Value::Null));
    match h.next_shot().await {
        MonitorEvent::Shot(message) => {
            assert_eq!(message.ball_data.unwrap().speed, 134.2);
            let club = message.club_data.expect("the late club data was merged");
            assert_eq!(club.path, Some(1.0));
        }
        other => panic!("expected a shot, got {other:?}"),
    }

    // An event carrying a home address and a MAC must not leak them.
    h.push_event(event(
        2034,
        "APIEvent::HittingArea",
        json!({"Note": format!("peer {HOME_IP} at {FAKE_MAC}")}),
    ));
    wait_until_text(&h, "HittingArea", 10).await;

    // Teardown: the session's last commands, then the sentinel. POPOPO gets
    // no reply, so the device may still be reading it when the task ends.
    let end = h.stop().await;
    assert!(matches!(end, RunEnd::Stopped), "{end:?}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.log().popopo == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let log = h.log();
    assert_eq!(
        log.popopo,
        1,
        "POPOPO closed the channel; the unit saw {:?}; texts {:?}; teardown line: {}",
        log.ids(),
        log.texts,
        h.log_text()
            .lines()
            .filter(|l| l.contains("teardown") || l.contains("summary"))
            .collect::<Vec<_>>()
            .join(" || ")
    );
    assert!(log.sentinels >= 1);
    assert!(
        log.count(10003) + log.count(10005) >= 1,
        "the session ended properly"
    );

    // The trace says what happened, step by step, and leaks nothing.
    let text = h.log_text();
    assert!(text.contains("XPRO-LAN"), "the LAN tag is in the log");
    assert!(text.contains("summary:"), "the attempt ends with a summary");
    assert!(text.contains("CurveZMQ handshake"), "the steps are named");
    // Authentication is planned and traced before the session setup, and the
    // session setup is only OK once the unit is armed. The CoAP exchange is
    // planned seventh (the offline tests skip it).
    let auth_at = text
        .find("step 8/10: authentication")
        .expect("the authentication step is planned eighth");
    let setup_at = text
        .find("step 9/10: session setup")
        .expect("the session setup step is planned ninth");
    assert!(auth_at < setup_at, "auth comes before session setup");
    assert!(
        text.contains("CoAP exchange"),
        "the CoAP exchange is a planned step: {text}"
    );
    assert!(
        text.contains("armed and ready"),
        "the session setup is OK once the unit is armed: {text}"
    );
    assert_no_secrets(&text);
    // The home address is masked, its last number kept.
    assert!(
        text.contains("*.*.*.77"),
        "the home address is masked: {text}"
    );
    // Every step is fine and the user stopped the attempt: the summary is
    // Trace, not Info.
    let summary_line = text
        .lines()
        .find(|l| l.contains("summary:"))
        .expect("a summary");
    assert!(summary_line.contains("[TRACE]"), "{summary_line}");
    if std::env::var("XPRO_E2E_DUMP_LOG").is_ok() {}
}

/// No ARM was requested and the unit stayed idle: the session-setup step
/// ends as an Info note, not an ERROR, and the summary carries no last
/// error. The 2026-12-22 log called that clean idle connection a failure
/// ("step 9/10: FAILED: the unit never became armed") although no ARM had
/// been requested.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_arm_requested_ends_the_session_setup_step_as_a_note() {
    let mut h = Harness::start(
        "no-arm",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    // `test_desired()` never arms: the session runs to the authentication
    // and no further, and the unit stays idle.
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10001, 15).await;
    let end = h.stop().await;
    assert!(matches!(end, RunEnd::Stopped), "{end:?}");
    let text = h.log_text();
    assert!(
        text.contains("not armed: no ARM requested"),
        "the step ends as a note: {text}"
    );
    assert!(
        !text.contains("the unit never became armed"),
        "no failure line for an idle unit: {text}"
    );
    assert!(
        text.contains("no error"),
        "the summary carries no last error: {text}"
    );
}

/// The unit refuses the first authentication (the profile's keys under the
/// static key): the client tries the same keys under the profile's comm key
/// next (before any CoAP reset), and that works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_authentication_is_tried_once_more_with_the_factory_keys() {
    let mut h = Harness::start(
        "auth-retry",
        XproOpts {
            auth: AuthScript::RefuseOnce(2),
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    // The handshake runs first; the first authentication's refusal is
    // followed by the profile-key form, which the trace names once it works.
    wait_until_text(&h, "worked with the cloud profile's keys", 30).await;

    let log = h.log();
    assert_eq!(log.count(10001), 2, "two authentication attempts");
    assert_eq!(log.auth_attempts.len(), 2);
    assert!(
        log.auth_attempts[0].static_key && !log.auth_attempts[0].api_key_empty,
        "the first carries the profile's keys under the static key: {:?}",
        log.auth_attempts[0]
    );
    assert!(
        log.auth_attempts[1].profile_key && !log.auth_attempts[1].api_key_empty,
        "the second carries the profile's keys under its own comm key: {:?}",
        log.auth_attempts[1]
    );
    // The trace names both forms and which worked.
    let text = h.log_text();
    assert!(
        text.contains("worked with the cloud profile's keys")
            && !text.contains("worked with the cloud profile's keys under the static key"),
        "{text}"
    );
    assert!(matches!(h.stop().await, RunEnd::Stopped));
}

/// The unit refuses authentication every time: the attempt ends, and the
/// summary says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_authentication_ends_the_attempt() {
    let mut h = Harness::start(
        "auth-refused",
        XproOpts {
            auth: AuthScript::Refuse(2),
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    let end = h.run.take().expect("run").await.expect("no panic");
    match end {
        RunEnd::Lost(reason) => assert!(reason.contains("authentication"), "{reason}"),
        other => panic!("expected the attempt to end, got {other:?}"),
    }
    // The lost attempt still releases the unit's host session: POPOPO goes
    // out before the socket is dropped, so the next Wi-Fi join is not
    // refused with code 11 ("A host is connected").
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.log().popopo == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let log = h.log();
    assert_eq!(
        log.popopo,
        1,
        "the teardown ran on the lost attempt: {:?}",
        log.ids()
    );
    assert_eq!(log.count(10001), 5, "exactly five bounded attempts");
    let text = h.log_text();
    assert!(
        text.contains("summary:") && text.contains("refused"),
        "{text}"
    );
    assert!(
        text.contains("POPOPO sent"),
        "the teardown step is traced: {text}"
    );
    // The summary carries the plan numbers: authentication failed at its
    // place, and the session setup never started.
    assert!(text.contains("8. authentication"), "{text}");
    assert!(text.contains("9. session setup"), "{text}");
    assert!(
        text.contains("9. session setup") && text.contains("NOT REACHED"),
        "the session setup was never started: {text}"
    );
    if std::env::var("XPRO_E2E_DUMP_LOG").is_ok() {}
}

/// The re-provisioning releases the old host session first: after every
/// profile form was refused, `POPOPO` reaches the unit on the old DEALER
/// before any CoAP `/cert` or `/dh`, and only then does a fresh DEALER open
/// and carry `6000`, `4029` and `10001` again, which the unit takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_reprovisioning_sends_popopo_before_the_coap_exchange_and_the_fresh_dealer() {
    let mut h = Harness::start(
        "reprovision-order",
        XproOpts {
            // Every profile form (static key, profile key, plaintext) is
            // refused: the provisioning replay runs.
            auth: AuthScript::RefuseFirst(3, 2),
            announce: true,
            serial: Some(SERIAL.into()),
            coap: true,
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_text(&h, "a fresh DEALER was opened", 60).await;
    // The re-authentication on the fresh DEALER goes through.
    let deadline = Instant::now() + Duration::from_secs(30);
    while h.log().count(10001) < 4 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    wait_until_text(&h, "worked with", 30).await;

    let log = h.log();
    let order = log.order.clone();
    let first = |what: &str| {
        order
            .iter()
            .position(|o| o == what)
            .unwrap_or_else(|| panic!("{what:?} never happened: {order:?}"))
    };
    let popopo = first("POPOPO");
    let cert = first("coap /cert");
    let dh = first("coap /dh");
    let reconnect = order
        .iter()
        .enumerate()
        .filter(|(_, o)| *o == "connect")
        .nth(1)
        .map(|(i, _)| i)
        .unwrap_or_else(|| panic!("no fresh DEALER: {order:?}"));
    assert!(popopo < cert, "POPOPO before CoAP /cert: {order:?}");
    assert!(cert < dh, "/cert before /dh: {order:?}");
    assert!(
        dh < reconnect,
        "the fresh DEALER after the CoAP exchange: {order:?}"
    );
    assert_eq!(
        order[..popopo].iter().filter(|o| *o == "10001").count(),
        3,
        "every profile form went out on the old DEALER: {order:?}"
    );
    // On the fresh DEALER: the clock, the partner id, then the authentication.
    let after: Vec<&str> = order[reconnect + 1..]
        .iter()
        .map(String::as_str)
        .filter(|o| matches!(*o, "6000" | "4029" | "10001"))
        .take(3)
        .collect();
    assert_eq!(after, ["6000", "4029", "10001"], "{order:?}");
    assert_eq!(log.popopo, 1, "one release so far: {order:?}");
    assert_eq!(log.sentinels, 2, "PIPIPI_DR on both DEALERs: {order:?}");
    let text = h.log_text();
    assert!(
        text.contains("POPOPO sent before the CoAP exchange; the old DEALER was closed"),
        "{text}"
    );
    assert!(
        text.contains("the exchange went through again; a fresh DEALER was opened"),
        "{text}"
    );
    assert_no_secrets(&text);
    assert!(matches!(h.stop().await, RunEnd::Stopped));
    // The fresh session is released on stop as well.
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.log().popopo < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(h.log().popopo, 2);
}

/// The unit refuses the commands that start the session: the session never
/// becomes armed, and the summary says so with the refused command and the
/// unit's code. The refused `StartSession` itself is in the trace.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_session_start_ends_the_session_setup_as_failed() {
    let mut h = Harness::start(
        "refuse-start",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            refuse: vec![(10002, 8), (10004, 8)],
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    // Arm: on the way, the unit refuses the start commands.
    h.shared.set_armed(true);
    wait_until_command(&h, 10004, 15).await;
    let end = h.stop().await;
    assert!(matches!(end, RunEnd::Stopped), "{end:?}");
    let text = h.log_text();
    // The refused StartSession is in the trace, with the unit's code.
    assert!(text.contains("APICommand::StartSession"), "{text}");
    assert!(text.contains("\"ErrorCode\":8"), "{text}");
    // The session setup failed: the unit never became armed, and the
    // summary names the last refused command and its code.
    assert!(text.contains("never became armed"), "{text}");
    assert!(text.contains("code 8"), "{text}");
    assert!(!text.contains("armed and ready"), "{text}");
    // A failed planned step makes the summary visible at Info, even though
    // the attempt ended with a stop.
    let summary_line = text
        .lines()
        .find(|l| l.contains("summary:"))
        .expect("a summary");
    assert!(summary_line.contains("[INFO]"), "{summary_line}");
    if std::env::var("XPRO_E2E_DUMP_LOG").is_ok() {}
}

/// A unit that does not use `APIAuthenticate` at all: the session carries on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_unit_without_authentication_carries_on() {
    let mut h = Harness::start(
        "no-auth",
        XproOpts {
            auth: AuthScript::Unsupported,
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    // The authentication runs after the handshake; wait for its verdict in
    // the trace before stopping, so the check is not a race.
    wait_until_text(&h, "continuing without it", 30).await;
    h.stop().await;
}

/// The link-health accumulator over the real LAN loop: the unit answers the
/// client's keep-alive PINGs, so the run ends with PING round trips, frames
/// and no missed PING in the totals it leaves for the end-of-session line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lan_run_leaves_link_health_totals_with_ping_round_trips() {
    let mut h = Harness::start(
        "link-health",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            answer_pings: true,
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while h.log().heartbeats < 3 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(h.log().heartbeats >= 3, "the client keeps pinging");
    // Let the last PONG come back before the run ends.
    tokio::time::sleep(Duration::from_millis(300)).await;
    h.stop().await;
    let summary = h
        .shared
        .take_health_summary()
        .expect("the run left its totals");
    assert!(summary.pings >= 3, "{summary:?}");
    assert!(summary.rtt_median_us.is_some(), "{summary:?}");
    assert!(summary.rtt_max_us.unwrap() < 5_000_000, "{summary:?}");
    assert!(
        summary.missed <= 1,
        "at most the ping cut off by the stop: {summary:?}"
    );
    assert!(summary.frames > 0, "{summary:?}");
    assert!(summary.line(0, 0).starts_with("Link health summary ("));
}

/// The multi-shot freeze over the LAN: the unit confirms the arm with
/// `2007`, disarms itself with `2008` after Shot #1, and the app arms again
/// at once with a second `10004`, so Shot #2 reaches the backend too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_the_post_shot_2008_the_lan_session_arms_again_for_shot_2() {
    let mut h = Harness::start(
        "multi-shot",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;
    h.shared.set_armed(true);
    wait_until_command(&h, 10004, 15).await;
    for shot in 1..=2 {
        h.push_event(event(9043, "APIEvent::ShotTrigger", Value::Null));
        h.push_event(event(9005, "APIEvent::ShotParameters", fixtures::shot()));
        h.push_event(event(9057, "APIEvent::ShotCompleted", Value::Null));
        match h.next_shot().await {
            MonitorEvent::Shot(message) => assert!(message.ball_data.is_some(), "shot #{shot}"),
            other => panic!("expected shot #{shot}, got {other:?}"),
        }
        // The unit's own post-shot disarm.
        h.push_event(event(2008, "APIEvent::DeviceDisarmed", Value::Null));
        let deadline = Instant::now() + Duration::from_secs(5);
        while h.log().count(10004) < shot + 1 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            h.log().count(10004),
            shot + 1,
            "shot #{shot}: the post-shot 2008 re-arms at once: {:?}",
            h.log().ids()
        );
    }
    assert!(
        !h.log_text().contains("No shot data arrived"),
        "an arm (2007) never counts as a shot"
    );
    h.stop().await;
}

/// The 2026-12-24 live loop, with the 2026-12-26 FW 6 self-arm rule: a unit
/// that arms itself again after every disarm gets a rate-limited Disarm
/// (one per 5 s, five in a row at most), never one per event. (Before, the
/// session sent exactly one and only logged; the app state was wrong.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_unit_that_rearms_itself_gets_a_rate_limited_disarm_never_a_loop() {
    let mut h = Harness::start(
        "rearm-loop",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            rearm_after_disarm: true,
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;
    h.shared.set_armed(true);
    wait_until_command(&h, 10004, 15).await;
    h.shared.set_armed(false);
    wait_until_command(&h, 10005, 15).await;
    wait_until_text(&h, "armed itself (not requested); disarming", 15).await;
    // Long enough for the old loop to have disarmed several times: the
    // gap allows one more within 8 s, never a storm.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let disarms = h.log().count(10005);
    assert!((1..=3).contains(&disarms), "{disarms} {:?}", h.log().ids());
    assert_eq!(h.log().count(10004), 1, "{:?}", h.log().ids());
    h.stop().await;
}

/// The 2026-12-26 live Wi-Fi run (FW 6.0.9): the unit toggles itself at
/// session start (2008, 2008, 2007, 2008 ...), no ARM was sent and disarmed
/// is wanted: exactly one Disarm.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_unit_that_arms_itself_at_session_start_gets_one_disarm() {
    let mut h = Harness::start(
        "self-arm-start",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            self_arm_at_start: true,
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;
    // The alignment window's camera opens the session (StartSession), with
    // no ARM: that is where the unit toggles itself.
    let commands = h.commands.clone().expect("a running connection");
    commands
        .send(super::link::LinkCommand::Camera {
            start: true,
            camera_id: 0,
        })
        .unwrap();
    wait_until_command(&h, 10002, 15).await;
    wait_until_command(&h, 10005, 15).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(h.log().count(10005), 1, "{:?}", h.log().ids());
    assert_eq!(h.log().count(10004), 0, "{:?}", h.log().ids());
    h.stop().await;
}

/// The camera streams over the LAN: `10009` and `10010` reach the unit and
/// its `9000`/`9001` are read, never ignored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn camera_streams_start_and_stop_over_the_lan() {
    let mut h = Harness::start(
        "camera",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;
    let commands = h.commands.clone().expect("a running connection");
    // Disarmed: Impact Vision starts at once.
    commands
        .send(super::link::LinkCommand::Camera {
            start: true,
            camera_id: 1,
        })
        .unwrap();
    wait_until_command(&h, 10009, 15).await;
    commands
        .send(super::link::LinkCommand::Camera {
            start: false,
            camera_id: 1,
        })
        .unwrap();
    wait_until_command(&h, 10010, 15).await;
    wait_until_text(&h, "MLMRTSPStreamStopped", 10).await;
    let text = h.log_text();
    assert!(!text.contains("ignored event 9000"), "9000 is read");
    assert!(!text.contains("ignored event 9001"), "9001 is read");
    let start = h
        .log()
        .commands
        .iter()
        .find(|(id, _)| *id == 10009)
        .map(|(_, envelope)| envelope.clone())
        .unwrap();
    assert_eq!(start["Data"]["CameraId"], 1);
    assert_eq!(start["CommandName"], "APICommand::StartCameraStream");
    h.stop().await;
}

/// The unit hangs up after the shot: the attempt ends as lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_link_ends_the_attempt() {
    let mut h = Harness::start(
        "lost",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            close_after_shot: true,
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;
    h.push_event(event(9043, "APIEvent::ShotTrigger", Value::Null));
    h.push_event(event(2006, "APIEvent::ShotParameters", fixtures::shot()));
    h.push_event(event(2039, "APIEvent::ShotCompleted", Value::Null));
    let end = h.run.take().expect("run").await.expect("no panic");
    assert!(matches!(end, RunEnd::Lost(_)), "{end:?}");
    assert!(h.log_text().contains("summary:"));
}

/// A unit that takes the handshake and answers nothing at all - the
/// 2026-12-20 tester's MLM2XPRO: no announcement, no serial, no answer to
/// authentication or to any command. The first-answer gate ends the attempt
/// with a conclusive reason instead of letting it run on, and the log shows
/// the unit did receive the commands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_unit_that_answers_nothing_ends_the_attempt() {
    let mut h = Harness::start(
        "silent-unit",
        XproOpts {
            silent: true,
            ..Default::default()
        },
    )
    .await;
    // The first command times out after 10 s, so the gate must outlast that
    // for the one-shot silence line to be logged before the gate ends it.
    h.ports.first_answer_limit = Duration::from_secs(12);
    h.connect(None, None).await;
    let end = wait_for(h.run.take().expect("a run"), Duration::from_secs(40))
        .await
        .expect("the run task must not panic");
    match end {
        RunEnd::Lost(reason) => {
            assert!(reason.contains("answered nothing"), "{reason}");
            assert!(reason.contains("no frame received"), "{reason}");
        }
        other => panic!("the gate must end a silent unit's attempt, got {other:?}"),
    }
    // The unit saw the sentinel and the commands of the reordered
    // handshake the gate's window reached: the connect's device query,
    // then the session's clock sync and the partner id — in the protocol's
    // order, time first. The authentication follows them in the queue
    // (after the device info and the battery check, whose timeouts alone
    // outlast this shortened window); the gate ends the attempt before
    // they go out.
    let log = h.log();
    assert!(log.sentinels >= 1, "the sentinel reached the unit");
    let ids = log.ids();
    // A silent 6000 on the LAN never skips 4029: the partner id is
    // registered before 10001.
    // The gate's shortened window ends the attempt while 4029 is still
    // waiting, so 10001 may not have gone out yet; it must never precede 4029.
    for id in [10026, 6000, 4029] {
        assert!(ids.contains(&id), "command {id} reached the unit: {ids:?}");
    }
    let time = ids
        .iter()
        .position(|id| *id == 6000)
        .expect("time sync ran");
    let partner = ids
        .iter()
        .position(|id| *id == 4029)
        .expect("partner id ran");
    assert!(
        time < partner,
        "the clock is synced before the partner id: {ids:?}"
    );
    if let Some(auth) = ids.iter().position(|id| *id == 10001) {
        assert!(partner < auth, "4029 before 10001: {ids:?}");
    }
    // The log carries the conclusive lines: the one-shot silence count and
    // the gate's summary.
    let text = h.log_text();
    assert!(text.contains("answered none of the commands"), "{text}");
    assert!(text.contains("answered nothing"), "{text}");
    assert!(text.contains("summary:"), "{text}");
}

/// An unknown event neither breaks the session nor floods the log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_event_is_ignored() {
    let mut h = Harness::start(
        "unknown-event",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;
    h.push_event(event(2099, "APIEvent::SomethingNew", json!({"x": 1})));
    h.push_event(event(9043, "APIEvent::ShotTrigger", Value::Null));
    h.push_event(event(2006, "APIEvent::ShotParameters", fixtures::shot()));
    h.push_event(event(2039, "APIEvent::ShotCompleted", Value::Null));
    let _ = h.next_shot().await;
    assert!(h.log_text().contains("ignored event 2099"));
    h.stop().await;
}

/// A failed attempt — refused authentication, events carrying every kind of
/// secret — must leave a clean log, including the Info-level summary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_attempt_leaks_nothing() {
    let mut h = Harness::start(
        "leaks",
        XproOpts {
            auth: AuthScript::Refuse(2),
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    // The events are queued before the connection, so they arrive during the
    // handshake and are traced like any inbound frame: a file whose path
    // carries the unit's name, an event carrying a home address and a MAC,
    // and a secret inside a long value.
    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({"FileType": 1, "DeviceFilePath": swing_path(), "Data": {}}),
    ));
    h.push_event(event(
        2034,
        "APIEvent::HittingArea",
        json!({"Note": format!("peer {HOME_IP} at {FAKE_MAC}")}),
    ));
    let long_value = format!("{}{}", "x".repeat(540), WIFI_PHRASE);
    h.push_event(event(
        2025,
        "APIEvent::BallAlignment",
        json!({"Note": long_value}),
    ));
    // A cached profile: the link profile comes from the cache, never the
    // partner service, and both authentication forms are prepared.
    h.connect(None, Some(test_profile())).await;
    // The authentication is refused; the attempt ends.
    let end = h.run.take().expect("run").await.expect("no panic");
    assert!(matches!(end, RunEnd::Lost(_)), "{end:?}");

    let text = h.log_text();
    // The failure is visible at Info, with the summary.
    assert!(
        text.contains("[INFO]") && text.contains("summary:"),
        "{text}"
    );
    // And nothing secret is in it, in any form or any line.
    assert_no_secrets(&text);
    assert!(
        !text.contains("00E2ETEST01"),
        "the log leaks the name: {text}"
    );
    assert!(!text.contains(SERIAL), "the log leaks the serial: {text}");
    // The home address is masked, its last number kept.
    assert!(text.contains("*.*.*.77"), "{text}");
    // The steps are all listed, failed ones included.
    assert!(text.contains("FAILED"), "{text}");
    if std::env::var("XPRO_E2E_DUMP_LOG").is_ok() {}
}

// ---------------------------------------------------------------------------
// Shot videos
// ---------------------------------------------------------------------------

/// `FileReady` 2038 becomes a shot clip: both videos, through the chunk code,
/// with the trace carrying name and checksum - and the files complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_ready_downloads_both_shot_videos() {
    let _downloads = lock_downloads().await;
    let swing: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
    let impact: Vec<u8> = (0..80_000u32).map(|i| (i % 199) as u8).collect();
    let mut h = Harness::start(
        "files",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            files: vec![
                (swing_path(), swing.clone()),
                (impact_path(), impact.clone()),
            ],
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;

    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({
            "FileType": 2, "DeviceFilePath": swing_path(),
            "ShotNumber": 1, "Data": {"Fps": 30, "ShotFrame": 12},
        }),
    ));
    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({
            "FileType": 3, "DeviceFilePath": impact_path(),
            "ShotNumber": 1, "Data": {"Fps": 30, "ShotFrame": 12},
        }),
    ));

    let mut angles = Vec::new();
    for _ in 0..2 {
        let clip = h.next_clip().await;
        let expected = if clip.angle == Some(1) {
            &swing
        } else {
            &impact
        };
        assert_eq!(std::fs::read(&clip.path).unwrap(), *expected);
        // The temporary file is the download's; the backend moves it.
        std::fs::remove_file(&clip.path).ok();
        angles.push(clip.angle);
    }
    assert_eq!(
        angles,
        vec![Some(1), Some(2)],
        "Shot Vision first, Impact Vision second"
    );

    let text = h.log_text();
    assert!(text.contains("XPRO-FILE"), "the file tag is in the log");
    assert!(text.contains("swing video (Shot Vision)"), "{text}");
    assert!(text.contains("checksum verified"), "{text}");
    // Every announced file carries its own number in the trace, and the
    // numbers differ per file.
    let numbers = file_step_numbers(&text);
    assert!(numbers.len() >= 2, "the files are numbered: {text}");
    let distinct: std::collections::HashSet<u32> = numbers.iter().copied().collect();
    assert!(
        distinct.len() >= 2,
        "each file has its own number: {numbers:?}"
    );
    let requests = h.file_requests.lock().unwrap().clone();
    assert_eq!(
        requests,
        vec![swing_path(), impact_path()],
        "both files were fetched from the unit"
    );
    if std::env::var("XPRO_E2E_DUMP_LOG").is_ok() {
        eprintln!("{}", h.log_text());
    }
    // Every line this driver writes is scrubbed: the file steps carry the
    // path with the unit's name masked. The shared chunk code logs the
    // device path and address itself - the enumerated residual in
    // `files::download`.
    for line in h.log_text().lines() {
        if line.contains("XPRO-") {
            assert_no_secrets(line);
        }
    }
    h.stop().await;
}

/// A download's whole log - the shared chunk code's lines included - holds
/// no secret: the unit's name rides in the file path, a home address and a
/// MAC ride in an event, one download succeeds and one fails. The whole log
/// file and the export are checked, not only the driver's own lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_download_log_holds_no_secret() {
    let _downloads = lock_downloads().await;
    let swing: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
    let mut h = Harness::start(
        "dl-leak",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            files: vec![(swing_path(), swing.clone())],
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;
    // A home address and a MAC ride in an event, as a real session sees them.
    h.push_event(event(
        2034,
        "APIEvent::HittingArea",
        json!({"Note": format!("peer {HOME_IP} at {FAKE_MAC}")}),
    ));
    // The good download.
    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({
            "FileType": 2, "DeviceFilePath": swing_path(),
            "ShotNumber": 1, "Data": {"Fps": 30, "ShotFrame": 12},
        }),
    ));
    let clip = h.next_clip().await;
    std::fs::remove_file(&clip.path).ok();
    // The failing one: the unit does not serve this path.
    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({
            "FileType": 2,
            "DeviceFilePath": format!("/userdata/videos/{UNIT_NAME}_missing.mp4"),
            "ShotNumber": 2, "Data": {"Fps": 30, "ShotFrame": 1},
        }),
    ));
    // Two bounded attempts with a backoff, then the download step fails.
    wait_until_text(&h, "FAILED", 40).await;
    h.stop().await;

    // The WHOLE log file holds no secret: the chunk code's lines go through
    // the attempt's trace now, name and address masked.
    let text = h.log_text();
    assert!(text.contains("FileTransfer:"), "the chunk code ran: {text}");
    assert_no_secrets(&text);
    assert!(
        !text.contains("00E2ETEST01"),
        "the log leaks the name: {text}"
    );
    // The export a tester sends holds no secret either.
    let settings = h.ctx.get_settings();
    crate::settings::save_settings(&h.dir.join("Settings.json"), &settings).unwrap();
    let dest = h.dir.join("export.zip");
    let count = crate::log_export::export_logs(&h.dir, &dest, true).unwrap();
    assert!(count >= 2, "the log and the settings are in the zip");
    let file = std::fs::File::open(&dest).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    let mut logs = String::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).unwrap();
        if entry.name().starts_with("appLog") {
            std::io::Read::read_to_string(&mut entry, &mut logs).unwrap();
        }
    }
    assert_no_secrets(&logs);
    if std::env::var("XPRO_E2E_DUMP_LOG").is_ok() {}
}

/// With `SaveImpactZip` off (the default), a RIF file is announced and left
/// alone, and the trace says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rif_file_is_left_alone_when_save_impact_zip_is_off() {
    let mut h = Harness::start(
        "rif-off",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;
    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({"FileType": 1, "DeviceFilePath": "/userdata/riff/RIFF_1.zip", "Data": {}}),
    ));
    wait_until_text(&h, "Keep the unit's shot zip files\" is off", 10).await;
    h.stop().await;
}

/// With `SaveImpactZip` on, a RIF file is downloaded through the same
/// machinery and handed to the backend via `ShotImpactZipReady` — after the
/// videos queued with it. (The queue law itself — videos ahead of a pending
/// zip, and the zip's bounded wait — is pinned by the `QueueState` unit
/// tests; here an idle worker may start a zip announced on its own before
/// any video job exists, which is why the zip is announced while the swing
/// video is already in flight.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rif_file_is_downloaded_after_both_videos_when_on() {
    let _downloads = lock_downloads().await;
    let swing: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
    let impact: Vec<u8> = (0..8_000u32).map(|i| ((i * 3) % 251) as u8).collect();
    let rif: Vec<u8> = (0..6_000u32).map(|i| ((i * 7) % 251) as u8).collect();
    let rif_path = format!("/userdata/riff/{UNIT_NAME}_RIFF_1.zip");
    let mut h = Harness::start(
        "rif-on",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            files: vec![
                (swing_path(), swing.clone()),
                (impact_path(), impact.clone()),
                (rif_path.clone(), rif.clone()),
            ],
            ..Default::default()
        },
    )
    .await;
    h.ctx.update_settings(|s| s.video.save_impact_zip = true);
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;

    // The swing video goes first; its clip proves the worker ran it.
    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({"FileType": 2, "DeviceFilePath": swing_path(), "ShotNumber": 1, "Data": {"Fps": 30, "ShotFrame": 12}}),
    ));
    let first = h.next_clip().await;
    std::fs::remove_file(&first.path).ok();

    // The impact video and the zip are announced together: the zip waits
    // behind the impact video no matter which lane it lands in first.
    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({"FileType": 3, "DeviceFilePath": impact_path(), "ShotNumber": 1, "Data": {"Fps": 30, "ShotFrame": 0}}),
    ));
    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({"FileType": 1, "DeviceFilePath": rif_path, "ShotNumber": 1, "Data": {}}),
    ));

    let second = h.next_clip().await;
    assert_eq!(second.angle, Some(2), "Impact Vision second");
    std::fs::remove_file(&second.path).ok();
    let (_shot_id, zip_path) = h.next_zip().await;
    assert!(zip_path.is_file(), "the zip was downloaded");
    assert_eq!(std::fs::read(&zip_path).unwrap(), rif, "the zip's bytes");
    std::fs::remove_file(&zip_path).ok();
    wait_until_text(&h, "KB/s), checksum verified", 20).await;
    h.stop().await;
}

/// With `SaveImpactZip` on, a failing RIF zip download logs failure without
/// marking the shot's videos failed or losing its clips.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_rif_file_leaves_shot_videos_intact() {
    let _downloads = lock_downloads().await;
    let swing: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
    let mut h = Harness::start(
        "rif-fail",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            files: vec![(swing_path(), swing.clone())],
            ..Default::default()
        },
    )
    .await;
    h.ctx.update_settings(|s| s.video.save_impact_zip = true);
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;

    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({"FileType": 2, "DeviceFilePath": swing_path(), "ShotNumber": 1, "Data": {"Fps": 30, "ShotFrame": 12}}),
    ));
    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({"FileType": 1, "DeviceFilePath": format!("/userdata/riff/{UNIT_NAME}_missing.zip"), "ShotNumber": 1, "Data": {}}),
    ));

    let clip = h.next_clip().await;
    assert_eq!(clip.angle, Some(1));
    std::fs::remove_file(&clip.path).ok();
    wait_until_text(&h, "FAILED", 40).await;
    h.stop().await;
}

/// A minimal recorded shot, for the zip attachment test.
fn zip_shot_record(number: i32) -> crate::measurement::ShotRecord {
    crate::measurement::ShotRecord {
        shot_number: number,
        result: "Good".into(),
        club: "7I".into(),
        ball_speed: 117.3,
        ..Default::default()
    }
}

/// A shot's zip lands on the shot its own name marks, even when a later shot
/// is recorded before the zip downloads: the name ties the file to the shot,
/// never the newest one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rif_zip_lands_on_the_shot_its_name_marks() {
    let _downloads = lock_downloads().await;
    let rif: Vec<u8> = (0..6_000u32).map(|i| ((i * 7) % 251) as u8).collect();
    // The unit names a shot's files `<model>_<yymmdd>_<hhmmss>`; the file is
    // served under that name, as the real unit serves it.
    let at = std::time::SystemTime::now();
    let name = format!(
        "M2X_{}",
        chrono::DateTime::<chrono::Local>::from(at).format("%y%m%d_%H%M%S")
    );
    let rif_path = format!("/userdata/riff/{name}.zip");
    let mut h = Harness::start(
        "rif-name",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            files: vec![(rif_path.clone(), rif)],
            ..Default::default()
        },
    )
    .await;
    h.ctx.update_settings(|s| s.video.save_impact_zip = true);
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_command(&h, 10007, 15).await;

    // Shot A is recorded, then shot B: B is the newest shot when the zip
    // downloads, so a newest-shot guess would attach A's zip to B.
    h.ctx.record_shot(zip_shot_record(1));
    tokio::time::sleep(Duration::from_secs(2)).await;
    h.ctx.record_shot(zip_shot_record(2));
    let recorded = h.ctx.read_ui(|ui| {
        ui.shot_store
            .iter()
            .map(|s| (s.shot.shot_number, s.id.clone()))
            .collect::<Vec<_>>()
    });
    let id_of = |number: i32| {
        recorded
            .iter()
            .find(|(n, _)| *n == number)
            .map(|(_, id)| id.clone())
            .unwrap_or_else(|| panic!("shot {number} was recorded"))
    };
    let (id_a, id_b) = (id_of(1), id_of(2));
    assert_ne!(id_a, id_b);

    // The zip of shot A is announced — after B was recorded.
    h.push_event(event(
        2038,
        "APIEvent::FileReady",
        json!({"FileType": 1, "DeviceFilePath": rif_path, "ShotNumber": 1, "Data": {}}),
    ));
    let (shot_id, zip_path) = h.next_zip().await;
    assert_eq!(
        shot_id.as_deref(),
        Some(id_a.as_str()),
        "the zip resolves to the shot its name marks, not the newest one"
    );

    // The backend attaches it: A carries the zip beside its clips, B does
    // not, and the temporary file is deleted either way.
    h.ctx
        .attach_shot_impact_zip(shot_id.as_deref(), &zip_path)
        .expect("the zip attached");
    h.ctx.drain_shot_store();
    let stored = crate::shot_store::load_shots(&h.ctx.shots_dir());
    let a = stored.iter().find(|s| s.id == id_a).expect("shot A stored");
    let b = stored.iter().find(|s| s.id == id_b).expect("shot B stored");
    let zip_name = format!("{id_a}_impact.zip");
    assert_eq!(
        a.impact_zip.as_deref(),
        Some(zip_name.as_str()),
        "the zip is named after the shot it belongs to"
    );
    assert!(a.dir(&h.ctx.shots_dir()).join(&zip_name).is_file());
    assert!(b.impact_zip.is_none(), "B keeps no zip");
    assert!(!zip_path.exists(), "the temporary zip is deleted");
    h.stop().await;
}

// ---------------------------------------------------------------------------
// The USB mode session (no serial known up front)
// ---------------------------------------------------------------------------

/// USB mode: no serial, so the client asks the unit first and authenticates
/// with the factory null licence's keys, because there is nothing to fetch
/// with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usb_mode_connects_without_a_known_serial() {
    let mut h = Harness::start(
        "usb",
        XproOpts {
            auth: AuthScript::Accept,
            // No announcement: the client must carry on without one.
            announce: false,
            serial: None,
            ..Default::default()
        },
    )
    .await;
    h.connect(None, None).await;
    wait_until_command(&h, 10007, 25).await;
    // The authentication runs after the handshake, so wait for it before
    // counting: it must have gone exactly once, with the factory keys.
    wait_until_command(&h, 10001, 25).await;
    let log = h.log();
    assert_eq!(log.count(10001), 1, "one authentication attempt");
    assert!(
        log.auth_attempts[0].factory_key && !log.auth_attempts[0].api_key_empty,
        "with the factory null licence's keys: {:?}",
        log.auth_attempts[0]
    );
    let text = h.log_text();
    assert!(text.contains("no serial arrived"), "{text}");
    assert!(text.contains("nothing arrived; continuing"), "{text}");
    // The unit's name carries its serial; even the USB lines mask it.
    assert_no_secrets(&text);
    h.stop().await;
}

// ---------------------------------------------------------------------------
// The Bluetooth side of Wi-Fi mode
// ---------------------------------------------------------------------------

fn notification(value: Vec<u8>) -> ValueNotification {
    ValueNotification {
        uuid: protocol::EVENT,
        value,
    }
}

fn notifications(items: Vec<Vec<u8>>) -> super::link::Notifications {
    Box::pin(futures::stream::iter(items.into_iter().map(notification)))
}

/// The packets the unit would send for one message, as its Bluetooth
/// notifications carry them.
fn framed(value: &Value) -> Vec<Vec<u8>> {
    let bytes = serde_json::to_vec(value).unwrap();
    framing::frame(&bytes, framing::FRAME_SIZE).unwrap()
}

/// The packets of several messages, in order.
fn framed_all(values: &[Value]) -> Vec<Vec<u8>> {
    values.iter().flat_map(framed).collect()
}

/// The join reply carries the unit's address.
#[tokio::test]
async fn the_join_reply_carries_the_address() {
    let answer = result(
        1,
        0,
        json!({"SSID": WIFI_SSID, "Password": "", "IpAddress": "192.168.35.9"}),
    );
    let mut stream = notifications(framed(&answer));
    let mut deframer = framing::Deframer::default();
    let (trace, _guard) = test_trace();
    let outcome = wifi::wait_for_join_result(
        &mut stream,
        &mut deframer,
        1,
        Duration::from_secs(5),
        &trace,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        JoinOutcome::Joined {
            ip: "192.168.35.9".into()
        }
    );
}

/// A wrong password comes back as the unit's code, with the app's advice.
#[tokio::test]
async fn a_wrong_password_is_reported() {
    let answer = result(1, 18, Value::Null);
    let mut stream = notifications(framed(&answer));
    let mut deframer = framing::Deframer::default();
    let (trace, _guard) = test_trace();
    let outcome = wifi::wait_for_join_result(
        &mut stream,
        &mut deframer,
        1,
        Duration::from_secs(5),
        &trace,
    )
    .await
    .unwrap();
    assert_eq!(outcome, JoinOutcome::Refused(18));
    assert!(JoinOutcome::advice(18).contains("password"));
}

/// The unit may answer the join with CommandNumber 0, as it answered the
/// successful SetDeviceTime; the CommandID 1008 must still match, or the
/// join is abandoned to a timeout.
#[tokio::test]
async fn a_zero_numbered_join_answer_is_matched_by_its_command_id() {
    let answer = result_with_id(0, 1008, 14, Value::Null);
    let mut stream = notifications(framed(&answer));
    let mut deframer = framing::Deframer::default();
    let (trace, _guard) = test_trace();
    let outcome = wifi::wait_for_join_result(
        &mut stream,
        &mut deframer,
        4,
        Duration::from_secs(5),
        &trace,
    )
    .await
    .unwrap();
    assert_eq!(outcome, JoinOutcome::Refused(14));
}

/// The unit joined but reported no address.
#[tokio::test]
async fn no_address_in_the_reply_is_a_distinct_outcome() {
    let answer = result(1, 0, json!({"SSID": WIFI_SSID}));
    let mut stream = notifications(framed(&answer));
    let mut deframer = framing::Deframer::default();
    let (trace, _guard) = test_trace();
    let outcome = wifi::wait_for_join_result(
        &mut stream,
        &mut deframer,
        1,
        Duration::from_secs(5),
        &trace,
    )
    .await
    .unwrap();
    assert_eq!(outcome, JoinOutcome::JoinedNoIp);
}

/// The join path's authentication walk, offline: the encrypted form is
/// refused with a real code, the plaintext form is accepted, and the
/// numbering carries on — the join takes the next number, and the 1055
/// verification the one after. The unit's answers match the commands that
/// asked for them, and nothing in the walk is fatal.
#[tokio::test]
async fn the_join_auth_walk_ends_with_the_join_and_the_verification() {
    let (trace, _guard) = test_trace();
    let mut deframer = framing::Deframer::default();
    // The numbering the provision path spends: three pre-join steps, then
    // the two authentication attempts, the join and the verification.
    let mut numbering = wifi::JoinNumbering::after_prejoin(3);
    let encrypted_auth = numbering.take();
    let plaintext_auth = numbering.take();
    let join = numbering.take();
    let status = numbering.take();
    assert_eq!(
        (encrypted_auth, plaintext_auth, join, status),
        (4, 5, 6, 7),
        "one number per command, in order"
    );
    let mut stream = notifications(framed_all(&[
        result(encrypted_auth as u64, 4, Value::Null),
        result(plaintext_auth as u64, 0, Value::Null),
        result(join as u64, 0, json!({"SSID": WIFI_SSID})),
        result(
            status as u64,
            0,
            json!({"SSID": WIFI_SSID, "Mode": "CLIENT", "IpAddress": "192.168.35.9"}),
        ),
    ]));
    // The encrypted form's refusal, with a code that earns the retry.
    let first = wifi::wait_for_result(
        &mut stream,
        &mut deframer,
        encrypted_auth,
        protocol::Command::ApiAuthenticate,
        Duration::from_secs(5),
        &trace,
        "pre-join auth",
    )
    .await
    .expect("the unit answers the first form");
    assert_eq!(first.error_code, 4);
    assert!(protocol::auth_refusal_wants_plaintext(first.error_code));
    // The plaintext form, accepted.
    let second = wifi::wait_for_result(
        &mut stream,
        &mut deframer,
        plaintext_auth,
        protocol::Command::ApiAuthenticate,
        Duration::from_secs(5),
        &trace,
        "pre-join auth",
    )
    .await
    .expect("the unit answers the second form");
    assert_eq!(second.error_code, protocol::SUCCESS);
    // The join: success, but no address in the reply.
    let outcome = wifi::wait_for_join_result(
        &mut stream,
        &mut deframer,
        join,
        Duration::from_secs(5),
        &trace,
    )
    .await
    .unwrap();
    assert_eq!(outcome, JoinOutcome::JoinedNoIp);
    // The verification carries the address.
    let reply = wifi::wait_for_result(
        &mut stream,
        &mut deframer,
        status,
        protocol::Command::GetNetworkStatus,
        Duration::from_secs(5),
        &trace,
        "join verification",
    )
    .await
    .expect("the unit answers the verification");
    assert_eq!(reply.error_code, protocol::SUCCESS);
    let data = protocol::open_data(reply.data, reply.is_scrambled).unwrap();
    assert_eq!(
        wifi::join_reply_ip(&data),
        Some("192.168.35.9".to_string()),
        "the verification's address"
    );
}

/// A unit that does not use the command at all (103) gets no plaintext
/// retry: the walk stops, and the join takes the next number with no
/// attempt in between.
#[tokio::test]
async fn an_unsupported_join_auth_gets_no_retry_and_the_join_goes_on() {
    let (trace, _guard) = test_trace();
    let mut deframer = framing::Deframer::default();
    let mut numbering = wifi::JoinNumbering::after_prejoin(3);
    let encrypted_auth = numbering.take();
    // No plaintext attempt: the join takes the number right after.
    let join = numbering.take();
    assert_eq!((encrypted_auth, join), (4, 5));
    let mut stream = notifications(framed_all(&[
        result(encrypted_auth as u64, 103, Value::Null),
        result(join as u64, 0, json!({"IpAddress": "192.168.35.9"})),
    ]));
    let first = wifi::wait_for_result(
        &mut stream,
        &mut deframer,
        encrypted_auth,
        protocol::Command::ApiAuthenticate,
        Duration::from_secs(5),
        &trace,
        "pre-join auth",
    )
    .await
    .expect("the unit answers");
    assert_eq!(first.error_code, 103);
    assert!(
        !protocol::auth_refusal_wants_plaintext(first.error_code),
        "103 means the unit does not use the command at all"
    );
    // The join goes on, with its own number, and answers with an address.
    let outcome = wifi::wait_for_join_result(
        &mut stream,
        &mut deframer,
        join,
        Duration::from_secs(5),
        &trace,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        JoinOutcome::Joined {
            ip: "192.168.35.9".into()
        }
    );
}

/// The join went unanswered: `wait_for_join_result` ends with an error, and
/// the provision path runs the verification anyway — here on a stream of
/// its own, because on a live unit the verification's answer arrives after
/// the join's timeout.
#[tokio::test]
async fn an_unanswered_join_still_runs_the_verification() {
    let (trace, _guard) = test_trace();
    let mut numbering = wifi::JoinNumbering::after_prejoin(3);
    let _encrypted_auth = numbering.take();
    let join = numbering.take();
    let status = numbering.take();
    // The join goes out and nothing answers.
    let mut join_stream = notifications(Vec::new());
    let mut deframer = framing::Deframer::default();
    let err = wifi::wait_for_join_result(
        &mut join_stream,
        &mut deframer,
        join,
        Duration::from_millis(300),
        &trace,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("stream ended"),
        "the unanswered join ends the wait: {err}"
    );
    // The verification, on the unit's answer that comes after.
    let mut status_stream = notifications(framed(&result(
        status as u64,
        0,
        json!({"SSID": WIFI_SSID, "Mode": "CLIENT", "IpAddress": "192.168.35.9"}),
    )));
    let reply = wifi::wait_for_result(
        &mut status_stream,
        &mut deframer,
        status,
        protocol::Command::GetNetworkStatus,
        Duration::from_secs(5),
        &trace,
        "join verification",
    )
    .await
    .expect("the unit answers the verification");
    assert_eq!(reply.error_code, protocol::SUCCESS);
    let data = protocol::open_data(reply.data, reply.is_scrambled).unwrap();
    assert_eq!(
        wifi::join_reply_ip(&data),
        Some("192.168.35.9".to_string()),
        "the verification still carries the address"
    );
}

/// A truncated packet is dropped, and the answer that follows still arrives.
#[tokio::test]
async fn truncated_frames_are_dropped() {
    let answer = serde_json::to_vec(&result(1, 0, json!({"IpAddress": "10.1.2.3"}))).unwrap();
    let packets = framing::frame(&answer, 24).unwrap();
    assert!(packets.len() > 2, "the answer is split");
    // The first packet, then nothing: no answer yet.
    let mut stream = notifications(vec![packets[0].clone()]);
    let (trace, _guard) = test_trace();
    let mut deframer = framing::Deframer::default();
    let err = wifi::wait_for_join_result(
        &mut stream,
        &mut deframer,
        1,
        Duration::from_millis(300),
        &trace,
    )
    .await
    .unwrap_err();
    // In the test the stream ends; on a live unit this is the timeout.
    let err = err.to_string();
    assert!(
        err.contains("did not answer") || err.contains("stream ended"),
        "{err}"
    );
    // The whole answer, after some garbage: it arrives.
    let mut packets = vec![vec![9, 9, 9]];
    packets.extend(framed(&result(1, 0, json!({"IpAddress": "10.1.2.3"}))));
    let mut stream = notifications(packets);
    let mut deframer = framing::Deframer::default();
    let (trace2, _guard2) = test_trace();
    let outcome = wifi::wait_for_join_result(
        &mut stream,
        &mut deframer,
        1,
        Duration::from_secs(5),
        &trace2,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        JoinOutcome::Joined {
            ip: "10.1.2.3".into()
        }
    );
}

/// An unknown event on the way to the answer is skipped.
#[tokio::test]
async fn unknown_events_on_the_way_are_skipped() {
    let mut stream = notifications(framed_all(&[
        event(2099, "APIEvent::Whatever", Value::Null),
        result(1, 0, json!({"IpAddress": "10.9.8.7"})),
    ]));
    let mut deframer = framing::Deframer::default();
    let (trace, _guard) = test_trace();
    let outcome = wifi::wait_for_join_result(
        &mut stream,
        &mut deframer,
        1,
        Duration::from_secs(5),
        &trace,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        JoinOutcome::Joined {
            ip: "10.9.8.7".into()
        }
    );
}

/// A join answer the client cannot decode: the error quotes the field's
/// value, and here that value is the Wi-Fi name. The line goes through the
/// trace's scrubber, and the whole log file is checked like every mode's.
#[tokio::test]
async fn an_unreadable_join_answer_leaks_nothing() {
    let guard = crate::testdirs::TempDirGuard::new("e2e-join-leak");
    let dir = guard.path().to_path_buf();
    let (tx, _rx) = mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(dir.clone(), tx);
    ctx.logger.set_level(LogLevel::Trace);
    let trace = TraceLog::new(ctx.logger.clone(), super::trace::TAG_WIFI, 1, "test");
    trace.add_secret(WIFI_SSID, "wifi name");
    trace.add_secret(WIFI_PHRASE, "wifi password");
    // The EventID field is a number; here it carries the Wi-Fi name.
    let bad = json!({"EventID": WIFI_SSID, "EventName": "x", "EventNumber": 1, "Data": {}});
    let mut packets = framed(&bad);
    packets.extend(framed(&result(1, 0, json!({"IpAddress": "192.168.35.9"}))));
    let mut stream = notifications(packets);
    let mut deframer = framing::Deframer::default();
    let outcome = wifi::wait_for_join_result(
        &mut stream,
        &mut deframer,
        1,
        Duration::from_secs(5),
        &trace,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        JoinOutcome::Joined {
            ip: "192.168.35.9".into()
        }
    );
    // The file thread writes asynchronously: flush before reading.
    ctx.logger.flush_now();
    let text = std::fs::read_to_string(dir.join("appLog.log")).unwrap_or_default();
    assert!(text.contains("unreadable join answer"), "{text}");
    assert!(!text.contains(WIFI_SSID), "the log leaks the name: {text}");
    assert!(
        !text.contains(WIFI_PHRASE),
        "the log leaks the phrase: {text}"
    );
}

/// The request the unit receives: the vendor's shape, with the password
/// encrypted under the static key and four random letters appended.
#[test]
fn the_join_request_matches_the_vendor_shape() {
    let salt = "QWER";
    let coded = wifi::encrypt_wifi_password(WIFI_PHRASE, salt).unwrap();
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&coded)
        .unwrap();
    let plain =
        crate::transform::unscramble_with_offset(&bytes, &static_key(), &protocol::COMM_OFFSET)
            .unwrap();
    assert_eq!(
        String::from_utf8(plain).unwrap(),
        format!("{WIFI_PHRASE}{salt}")
    );
    let request = wifi::connect_network_request(WIFI_SSID, &coded);
    assert_eq!(request["SSID"], WIFI_SSID);
    assert_eq!(request["Timeout"], 30.0);
    // The wire id the unit dispatches the join on.
    assert_eq!(protocol::Command::ConnectNetwork.id(), 1008);
}

/// The address learning: the reply wins, then the saved address; mDNS finds
/// nothing in the sandbox and must not break the order.
#[tokio::test]
async fn the_address_learning_order_is_reply_then_mdns_then_saved() {
    let (trace, _guard) = test_trace();
    let reply = wifi::learn_ip(Some("192.168.1.5"), SERIAL, Some("192.168.1.9"), &trace)
        .await
        .unwrap();
    assert_eq!(reply, "192.168.1.5");
    // No reply: mDNS (nothing here), then the saved address.
    let saved = wifi::learn_ip(None, SERIAL, Some("192.168.1.9"), &trace)
        .await
        .unwrap();
    assert_eq!(saved, "192.168.1.9");
    // Nothing at all.
    assert!(wifi::learn_ip(None, "", None, &trace).await.is_none());
}

fn test_logger() -> (crate::logger::AppLogger, crate::testdirs::TempDirGuard) {
    let guard = crate::testdirs::TempDirGuard::new("e2e-logger");
    let (tx, _rx) = mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), tx);
    ctx.logger.set_level(LogLevel::Trace);
    (ctx.logger, guard)
}

/// A trace log for the tests that drive a Wi-Fi join path directly, with
/// the guard that keeps its folder until the test ends.
fn test_trace() -> (TraceLog, crate::testdirs::TempDirGuard) {
    let (logger, guard) = test_logger();
    (
        TraceLog::new(logger, super::trace::TAG_WIFI, 1, "test"),
        guard,
    )
}

/// None of the session's secrets may appear in a log text, in any form.
/// The numbers of the "file N" steps in a log, in order. The counter is
/// process-wide, so the numbers only have to differ, not start at one.
fn file_step_numbers(text: &str) -> Vec<u32> {
    let mut nums = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("file ") {
        let after = &rest[at + "file ".len()..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse() {
            nums.push(n);
        }
        rest = &rest[at + "file ".len()..];
    }
    nums
}

fn assert_no_secrets(text: &str) {
    let profile = test_profile();
    // The factory null licence's values are secrets like any other; the
    // assertion never prints one, only which kind leaked.
    let licence = ids::factory_null_licence().expect("the licence unscrambles");
    let licence_secrets = [
        licence.partner_id.clone(),
        licence.api_key.clone(),
        licence.secret_key.clone(),
        licence.comm_key.clone(),
        licence.dh_data.clone(),
    ];
    for (kind, secret) in ["partner id", "api key", "secret key", "comm key", "dh data"]
        .iter()
        .zip(&licence_secrets)
    {
        assert!(
            !text.contains(secret),
            "the log leaks the factory null licence's {kind}"
        );
    }
    for secret in [
        WIFI_PHRASE,
        WIFI_SSID,
        SERIAL,
        FAKE_MAC,
        HOME_IP,
        &profile.session_seed_a,
        &profile.session_seed_b,
        &profile.exchange_blob,
        &profile.comm_seed,
    ] {
        assert!(!text.contains(secret), "the log leaks {secret:?}");
    }
    // The hex and base64 forms of the secrets too.
    use base64::Engine as _;
    let hexed = hex::encode(WIFI_PHRASE.as_bytes());
    let b64 = base64::engine::general_purpose::STANDARD.encode(WIFI_PHRASE.as_bytes());
    assert!(!text.contains(&hexed), "the log leaks the hex form");
    assert!(!text.contains(&b64), "the log leaks the base64 form");
}

/// The export a tester sends: the log zip holds no secret, and the settings
/// it adds hold only coded values.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_export_holds_no_secret() {
    let mut h = Harness::start(
        "export",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    // A profile in the settings, as a real session would leave it.
    let profile = test_profile();
    h.ctx.update_settings(|s| {
        s.monitors
            .mlm2xpro
            .link_cache
            .insert(SERIAL.into(), profile.clone());
    });
    h.connect(Some(SERIAL), Some(profile.clone())).await;
    wait_until_command(&h, 10007, 15).await;
    h.push_event(event(9043, "APIEvent::ShotTrigger", Value::Null));
    h.push_event(event(2006, "APIEvent::ShotParameters", fixtures::shot()));
    h.push_event(event(2039, "APIEvent::ShotCompleted", Value::Null));
    let _ = h.next_shot().await;
    h.push_event(event(
        2034,
        "APIEvent::HittingArea",
        json!({"Note": format!("peer {HOME_IP} at {FAKE_MAC}")}),
    ));
    wait_until_text(&h, "HittingArea", 10).await;
    h.stop().await;

    // Save the settings the way the app does, then export both.
    let settings = h.ctx.get_settings();
    crate::settings::save_settings(&h.dir.join("Settings.json"), &settings).unwrap();
    let dest = h.dir.join("export.zip");
    let count = crate::log_export::export_logs(&h.dir, &dest, true).unwrap();
    assert!(count >= 2, "the log and the settings are in the zip");

    let file = std::fs::File::open(&dest).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    let mut everything = String::new();
    let mut logs = String::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).unwrap();
        let name = entry.name().to_string();
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut entry, &mut text);
        if name.starts_with("appLog") {
            logs.push_str(&text);
        }
        everything.push_str(&text);
    }
    // The log itself holds no secret in any form.
    assert_no_secrets(&logs);
    // The settings may hold the network name (they must, to work) and the
    // serial as the link cache's key (as on the MLM2PRO), but the password
    // and the link data are coded, never plain.
    for secret in [
        WIFI_PHRASE,
        &profile.session_seed_a,
        &profile.session_seed_b,
        &profile.exchange_blob,
        &profile.comm_seed,
    ] {
        assert!(!everything.contains(secret), "the export leaks {secret:?}");
    }
    assert!(
        everything.contains("enc:"),
        "the settings hold coded values"
    );
}

/// One shot over the loopback unit with the monitor configured for
/// `mode`: the session, the shot events and the message the backend
/// receives. The dispatch path must not care which transport the unit
/// came in on, so the per-mode tests below share it.
async fn shot_over_link(
    mode: ConnectionMode,
    ball: BallType,
    valid_spin: bool,
) -> (
    OpenConnectApiMessage,
    SharedContext,
    crate::testdirs::TempDirGuard,
) {
    let mut h = Harness::start(
        &format!("mode-{:?}", mode),
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    h.ctx.update_settings(|s| {
        s.monitors.mlm2xpro.connection_mode = mode;
        s.monitors.mlm2xpro.ball_type = ball;
        // The made-up format is on; Tournament Mode must keep it off.
        s.open_connect.tournament_mode = true;
        s.open_connect.pretend_sgo = true;
    });
    h.ctx.refresh_tournament();
    let profile = test_profile();
    h.connect(Some(SERIAL), Some(profile)).await;
    // The handshake runs to the authentication (the clock first, the
    // auth body's TS after it) before the shot events follow.
    wait_until_command(&h, 6000, 15).await;
    wait_until_command(&h, 4029, 15).await;
    wait_until_command(&h, 10026, 15).await;
    wait_until_command(&h, 10007, 15).await;
    wait_until_command(&h, 10001, 15).await;

    let mut shot = fixtures::shot();
    if valid_spin {
        shot["ValidSpinParams"] = json!(true);
    }
    h.push_event(event(2006, "APIEvent::ShotParameters", shot));
    h.push_event(event(2039, "APIEvent::ShotCompleted", Value::Null));
    let message = match h.next_shot().await {
        MonitorEvent::Shot(message) => *message,
        other => panic!("expected a shot, got {other:?}"),
    };
    let ctx = h.ctx.clone();
    let end = h.stop().await;
    assert!(matches!(end, RunEnd::Stopped), "{end:?}");
    // The caller still writes the settings through this context, which
    // would recreate the folder the harness just cleaned: the guard
    // keeps it alive until the caller's test ends.
    (message, ctx, h.take_dir_guard())
}

/// The send layer's gate, the way `send_shot_data` applies it: with a
/// recorded round running nothing the app makes up is sent, and the gate
/// opens again once the round ends.
fn tournament_gate(ctx: &SharedContext, message: &OpenConnectApiMessage) {
    let pretend = ctx.get_settings().open_connect.pretend_sgo;
    assert!(pretend, "the fixture turns the made-up format on");
    assert!(
        ctx.tournament_active(),
        "and Tournament Mode is on for the shot"
    );
    let effective = pretend && !ctx.tournament_active();
    assert!(
        !effective,
        "with the round running the made-up format stays off"
    );
    // The payload that leaves under the gate is the measured one.
    assert!(message.build_payload(false).is_ok());
    // Outside the round the same settings make-up the format again.
    ctx.update_settings(|s| s.open_connect.tournament_mode = false);
    ctx.refresh_tournament();
    assert!(ctx.get_settings().open_connect.pretend_sgo && !ctx.tournament_active());
}

/// Wi-Fi mode: the shot carries its provenance — an RPT ball with valid
/// spin params measured — and Tournament Mode holds the made-up format
/// off, exactly as over Bluetooth.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shot_over_wifi_carries_provenance_and_respects_tournament() {
    let (message, ctx, _guard) =
        shot_over_link(ConnectionMode::Wifi, BallType::TitleistProV1, true).await;
    assert_eq!(message.provenance.total_spin, Provenance::Measured);
    assert_eq!(message.provenance.back_spin, Provenance::Measured);
    assert_eq!(message.provenance.side_spin, Provenance::Measured);
    assert_eq!(message.provenance.spin_axis, Provenance::Measured);
    // The unit reports metres per second; the message carries mph.
    assert_eq!(message.ball_data.as_ref().unwrap().speed, 134.2);
    tournament_gate(&ctx, &message);
}

/// USB mode: same gate, and without an RPT ball the spin the unit reports
/// is an estimate, never a measurement.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shot_over_usb_carries_provenance_and_respects_tournament() {
    let (message, ctx, _guard) =
        shot_over_link(ConnectionMode::Usb, BallType::Premium, false).await;
    assert_eq!(message.provenance.total_spin, Provenance::Estimated);
    assert_eq!(message.provenance.back_spin, Provenance::Estimated);
    assert_eq!(message.provenance.ball_speed, Provenance::Measured);
    // The unit reports metres per second; the message carries mph.
    assert_eq!(message.ball_data.as_ref().unwrap().speed, 134.2);
    tournament_gate(&ctx, &message);
}

/// Reconnect hardening: when CoAP re-provisioning is suppressed right
/// after a link loss, a code 14 auth refusal ends the attempt without
/// touching CoAP `/cert` or `/dh`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suppressed_reprovision_skips_coap_on_code_14() {
    let h = Harness::start(
        "suppress-coap",
        XproOpts {
            auth: AuthScript::Refuse(14),
            announce: true,
            serial: Some(SERIAL.into()),
            coap: true,
            ..Default::default()
        },
    )
    .await;
    let profile = test_profile();
    let desired = Desired {
        armed: true,
        ..test_desired()
    };
    let mut connection = lan::connect(
        "127.0.0.1",
        Some(SERIAL),
        move |_| Some(profile),
        h.ports,
        desired,
        &Arc::new(h.trace.clone()),
    )
    .await
    .expect("the loopback unit must accept the connection");
    connection.set_reconnect_context(true, false);
    let (_tx, rx) = mpsc::unbounded_channel();
    let end = connection
        .run(rx, &h.shared, &Arc::new(h.trace.clone()))
        .await;
    let log = h.log();
    assert!(
        !log.order.iter().any(|s| s.starts_with("coap ")),
        "CoAP must not run when suppressed: {:?}",
        log.order
    );
    match end {
        RunEnd::Lost(reason) => assert!(
            reason.contains("skipping CoAP re-provision"),
            "unexpected reason: {reason}"
        ),
        other => panic!("expected RunEnd::Lost, got {other:?}"),
    }
    h.cleanup();
}

/// A fake cloud: counts its calls and answers with `profile`.
fn fake_cloud(
    calls: &Arc<std::sync::atomic::AtomicUsize>,
    profile: Option<LinkProfile>,
) -> lan::FetchOverride {
    let calls = Arc::clone(calls);
    Arc::new(move |_| {
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        profile
            .clone()
            .ok_or_else(|| "no cloud in this test".to_string())
    })
}

async fn refused_unit(tag: &str, auth: AuthScript) -> Harness {
    Harness::start(
        tag,
        XproOpts {
            auth,
            announce: true,
            serial: Some(SERIAL.into()),
            coap: true,
            ..Default::default()
        },
    )
    .await
}

/// Wait for the run to end by itself and return how.
async fn run_end(h: &mut Harness) -> RunEnd {
    h.run.take().expect("a run").await.expect("the run task")
}

/// `--reprovision never`: a code 14 refusal makes no cloud fetch and no
/// CoAP, and ends the attempt cleanly, even with no link loss.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reprovision_never_makes_no_fetch_and_no_coap() {
    use super::reprovision::ReprovisionMode;
    let mut h = refused_unit("reprovision-never", AuthScript::Refuse(14)).await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cloud = fake_cloud(&calls, Some(test_profile()));
    h.connect_with(Some(SERIAL), Some(test_profile()), |c| {
        c.set_reprovision_for_test(ReprovisionMode::Never, Some(cloud))
    })
    .await;
    match run_end(&mut h).await {
        RunEnd::Lost(reason) => assert!(
            reason.contains("re-provision skipped (never)"),
            "unexpected reason: {reason}"
        ),
        other => panic!("expected RunEnd::Lost, got {other:?}"),
    }
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no cloud fetch"
    );
    assert!(
        !h.log().order.iter().any(|s| s.starts_with("coap ")),
        "no CoAP"
    );
    assert!(h.log_text().contains("re-provision skipped (never)"));
    h.cleanup();
}

/// `--reprovision fetch-only`, the cloud's keys accepted: one fetch, no
/// CoAP, the same/different line per field, and the login line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reprovision_fetch_only_logs_in_with_the_cloud_keys() {
    use super::reprovision::ReprovisionMode;
    // Every cached form is refused (the static-key form twice, once more
    // under the factory-null key), then the cloud's keys are accepted.
    let mut h = refused_unit("reprovision-fetch-ok", AuthScript::RefuseFirst(6, 14)).await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fresh = LinkProfile {
        session_seed_a: "rotated-session-key".into(),
        ..test_profile()
    };
    let cloud = fake_cloud(&calls, Some(fresh));
    h.connect_with(Some(SERIAL), Some(test_profile()), |c| {
        c.set_reprovision_for_test(ReprovisionMode::FetchOnly, Some(cloud))
    })
    .await;
    wait_until_text(&h, "the unit was not re-keyed", 30).await;
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one cloud fetch"
    );
    assert!(
        !h.log().order.iter().any(|s| s.starts_with("coap ")),
        "never CoAP"
    );
    let text = h.log_text();
    assert!(
        text.contains("commKey same, dhData same, session key different, session secret same"),
        "{text}"
    );
    assert!(
        text.contains("logged in with the cloud's current keys; the unit was not re-keyed"),
        "{text}"
    );
    assert!(!text.contains("rotated-session-key"), "no value in the log");
    assert!(matches!(h.stop().await, RunEnd::Stopped));
}

/// `--reprovision fetch-only`, the cloud's keys refused: the fetch runs,
/// CoAP never does, and the attempt ends cleanly with the named line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reprovision_fetch_only_ends_cleanly_when_the_cloud_keys_are_refused() {
    use super::reprovision::ReprovisionMode;
    let mut h = refused_unit("reprovision-fetch-refused", AuthScript::Refuse(14)).await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cloud = fake_cloud(&calls, Some(test_profile()));
    h.connect_with(Some(SERIAL), Some(test_profile()), |c| {
        c.set_reprovision_for_test(ReprovisionMode::FetchOnly, Some(cloud))
    })
    .await;
    assert!(matches!(run_end(&mut h).await, RunEnd::Lost(_)));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        !h.log().order.iter().any(|s| s.starts_with("coap ")),
        "never CoAP"
    );
    let text = h.log_text();
    assert!(
        text.contains("commKey same, dhData same, session key same, session secret same"),
        "{text}"
    );
    assert!(
        text.contains("the cloud's keys were refused; /dh skipped (fetch-only)"),
        "{text}"
    );
    h.cleanup();
}

/// `--reprovision full` is today's behaviour: the CoAP exchange runs and
/// the cloud is not asked (the cached profile is not stale-coded).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reprovision_full_still_runs_coap() {
    use super::reprovision::ReprovisionMode;
    let mut h = refused_unit("reprovision-full", AuthScript::Refuse(14)).await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cloud = fake_cloud(&calls, Some(test_profile()));
    h.connect_with(Some(SERIAL), Some(test_profile()), |c| {
        c.set_reprovision_for_test(ReprovisionMode::Full, Some(cloud))
    })
    .await;
    let _ = run_end(&mut h).await;
    assert!(
        h.log().order.iter().any(|s| s.starts_with("coap ")),
        "CoAP ran"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    h.cleanup();
}

/// The cached link profile of `SERIAL`, as the settings hold it.
fn cached_profile_json(h: &Harness) -> String {
    let cache = h.shared.identity().link_cache(&h.ctx.get_settings());
    serde_json::to_string(&cache.get(SERIAL)).unwrap()
}

fn seed_cache(h: &Harness, profile: LinkProfile) {
    let identity = h.shared.identity();
    h.ctx
        .update_settings(|s| identity.save_profile(s, SERIAL, profile.clone()));
}

/// A refused attempt leaves the saved profile byte for byte as it was,
/// whatever the attempt fetched or uploaded on the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_attempt_leaves_the_saved_profile_untouched() {
    let mut h = refused_unit("save-refused", AuthScript::Refuse(14)).await;
    seed_cache(&h, test_profile());
    let before = cached_profile_json(&h);
    h.connect(Some(SERIAL), Some(test_profile())).await;
    assert!(matches!(run_end(&mut h).await, RunEnd::Lost(_)));
    assert_eq!(cached_profile_json(&h), before);
    h.cleanup();
}

/// `--reprovision fetch-only`, the cloud's keys refused: they never
/// overwrite the working cached ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fetch_only_refusal_does_not_overwrite_the_saved_profile() {
    use super::reprovision::ReprovisionMode;
    let mut h = refused_unit("save-fetch-refused", AuthScript::Refuse(14)).await;
    seed_cache(&h, test_profile());
    let before = cached_profile_json(&h);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rotated = LinkProfile {
        session_seed_a: "rotated-session-key".into(),
        ..test_profile()
    };
    let cloud = fake_cloud(&calls, Some(rotated));
    h.connect_with(Some(SERIAL), Some(test_profile()), |c| {
        c.set_reprovision_for_test(ReprovisionMode::FetchOnly, Some(cloud))
    })
    .await;
    assert!(matches!(run_end(&mut h).await, RunEnd::Lost(_)));
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the cloud was asked"
    );
    assert_eq!(cached_profile_json(&h), before);
    h.cleanup();
}

/// An accepted login saves the profile that logged in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accepted_login_saves_the_profile() {
    let mut h = refused_unit("save-accepted", AuthScript::Accept).await;
    assert_eq!(cached_profile_json(&h), "null");
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_text(&h, "profile that logged in was saved", 30).await;
    let cache = h.shared.identity().link_cache(&h.ctx.get_settings());
    assert!(cache.get(SERIAL).expect("saved").same_keys(&test_profile()));
    assert!(matches!(h.stop().await, RunEnd::Stopped));
}

/// A successful CoAP re-provision followed by an accepted login saves
/// the new profile, marked as sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reprovision_then_an_accepted_login_saves_the_new_profile() {
    use super::reprovision::ReprovisionMode;
    let mut h = refused_unit("save-reprovisioned", AuthScript::RefuseFirst(3, 4)).await;
    seed_cache(&h, test_profile());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fresh = LinkProfile {
        session_seed_a: "fresh-session-key".into(),
        ..test_profile()
    };
    let cloud = fake_cloud(&calls, Some(fresh.clone()));
    h.connect_with(Some(SERIAL), Some(test_profile()), |c| {
        c.set_reprovision_for_test(ReprovisionMode::Full, Some(cloud))
    })
    .await;
    wait_until_text(&h, "profile that logged in was saved", 30).await;
    assert!(
        h.log().order.iter().any(|s| s.starts_with("coap ")),
        "CoAP ran"
    );
    let cache = h.shared.identity().link_cache(&h.ctx.get_settings());
    let saved = cache.get(SERIAL).expect("saved");
    assert!(saved.same_keys(&fresh), "the new keys are saved");
    assert!(saved.coap_sent, "marked as sent");
    assert!(matches!(h.stop().await, RunEnd::Stopped));
}

/// The teardown order the protocol documents: Disarm (10005) ->
/// EndSession (10003) -> DisconnectDevice (1003) -> POPOPO.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_teardown_sends_disconnect_device_between_end_session_and_popopo() {
    let mut h = Harness::start(
        "teardown-1003",
        XproOpts {
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_text(&h, "worked with", 30).await;
    arm_and_disarm(&mut h).await;
    assert!(matches!(h.stop().await, RunEnd::Stopped));
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.log().popopo == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let order = h.log().order;
    let at = |what: &str| {
        order
            .iter()
            .rposition(|o| o == what)
            .unwrap_or_else(|| panic!("{what:?} never happened: {order:?}"))
    };
    let first_disarm = order.iter().position(|o| o == "10005").expect("a disarm");
    assert!(
        first_disarm < at("10003") && at("10003") < at("1003") && at("1003") < at("POPOPO"),
        "{order:?}"
    );
    assert_eq!(
        order.iter().filter(|o| *o == "10005").count(),
        1,
        "never a second Disarm: {order:?}"
    );
    assert_eq!(
        order.iter().filter(|o| *o == "10003").count(),
        1,
        "{order:?}"
    );
    let text = h.log_text();
    assert!(
        text.contains("DisconnectDevice"),
        "TX 1003 is traced: {text}"
    );
    assert!(
        text.contains("teardown: DisconnectDevice (1003) answered"),
        "{text}"
    );
    h.cleanup();
}

/// Stopped while armed: the teardown disarms once, then ends the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_teardown_disarms_once_when_armed_and_not_at_all_when_not() {
    for armed in [true, false] {
        let mut h = Harness::start(
            "teardown-armed",
            XproOpts {
                announce: true,
                serial: Some(SERIAL.into()),
                ..Default::default()
            },
        )
        .await;
        h.connect(Some(SERIAL), Some(test_profile())).await;
        wait_until_text(&h, "worked with", 30).await;
        if armed {
            h.shared.set_armed(true);
            wait_until_command(&h, 10004, 15).await;
            // The unit's 2007 confirms the arm before the stop.
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert!(matches!(h.stop().await, RunEnd::Stopped));
        let deadline = Instant::now() + Duration::from_secs(5);
        while h.log().popopo == 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let order = h.log().order;
        let count = |what: &str| order.iter().filter(|o| *o == what).count();
        let at = |what: &str| order.iter().rposition(|o| o == what).unwrap_or(usize::MAX);
        assert_eq!(count("10005"), usize::from(armed), "{order:?}");
        // No session was ever started when nothing was armed: nothing to end.
        assert_eq!(count("10003"), usize::from(armed), "{order:?}");
        if armed {
            assert!(at("10005") < at("10003"), "{order:?}");
            assert!(at("10003") < at("1003"), "{order:?}");
        }
        assert!(at("1003") < at("POPOPO"), "{order:?}");
        h.cleanup();
    }
}

/// FW 6 answers 1003 with error 16 "Unsupported command" and CommandNumber 0:
/// that is an answer, so the teardown does not wait out its second.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unsupported_disconnect_device_is_an_answer_not_a_wait() {
    let mut h = Harness::start(
        "teardown-1003-unsupported",
        XproOpts {
            announce: true,
            serial: Some(SERIAL.into()),
            unsupported_disconnect: true,
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_text(&h, "worked with", 30).await;
    assert!(matches!(h.stop().await, RunEnd::Stopped));
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.log().popopo == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let order = h.log().order;
    let at = |what: &str| order.iter().rposition(|o| o == what).unwrap_or(usize::MAX);
    assert!(
        at("1003") < at("POPOPO") && at("POPOPO") != usize::MAX,
        "the documented order stays: {order:?}"
    );
    let text = h.log_text();
    assert!(
        text.contains("unit does not support DisconnectDevice (1003)"),
        "{text}"
    );
    assert!(!text.contains("no answer to DisconnectDevice"), "{text}");
    h.cleanup();
}

/// A unit that never answers 1003 does not hold the teardown up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_answer_to_disconnect_device_is_bounded() {
    let mut h = Harness::start(
        "teardown-1003-silent",
        XproOpts {
            announce: true,
            serial: Some(SERIAL.into()),
            no_disconnect_answer: true,
            ..Default::default()
        },
    )
    .await;
    h.connect(Some(SERIAL), Some(test_profile())).await;
    wait_until_text(&h, "worked with", 30).await;
    let started = Instant::now();
    assert!(matches!(h.stop().await, RunEnd::Stopped));
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.log().popopo == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let order = h.log().order;
    let at = |what: &str| order.iter().rposition(|o| o == what).unwrap_or(usize::MAX);
    assert!(
        at("1003") < at("POPOPO") && at("POPOPO") != usize::MAX,
        "{order:?}"
    );
    assert!(
        h.log_text()
            .contains("no answer to DisconnectDevice (1003) within 1 s"),
        "{}",
        h.log_text()
    );
    h.cleanup();
}

/// Reconnect hardening: after a connection lost in session, the next
/// connection sends `EndSession` (10003) once after auth and before 10008.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_session_sends_end_session_after_auth_before_10008() {
    let mut h = Harness::start(
        "stale-end-session",
        XproOpts {
            auth: AuthScript::Accept,
            announce: true,
            serial: Some(SERIAL.into()),
            ..Default::default()
        },
    )
    .await;
    let profile = test_profile();
    let desired = Desired {
        armed: true,
        ..test_desired()
    };
    let mut connection = lan::connect(
        "127.0.0.1",
        Some(SERIAL),
        move |_| Some(profile),
        h.ports,
        desired,
        &Arc::new(h.trace.clone()),
    )
    .await
    .expect("the loopback unit must accept the connection");
    connection.set_reconnect_context(false, true);
    let (tx, rx) = mpsc::unbounded_channel();
    h.commands = Some(tx.clone());
    h.shared.set_commands(Some(tx));
    let shared = Arc::clone(&h.shared);
    let trace_for_task = Arc::new(h.trace.clone());
    h.run = Some(tokio::spawn(async move {
        connection.run(rx, &shared, &trace_for_task).await
    }));
    wait_until_command(&h, 10004, 15).await;
    let ids = h.log().ids();
    let pos_10001 = ids.iter().position(|&id| id == 10001).expect("10001 sent");
    let pos_10003 = ids.iter().position(|&id| id == 10003).expect("10003 sent");
    let pos_10008 = ids.iter().position(|&id| id == 10008).expect("10008 sent");
    assert!(
        pos_10001 < pos_10003 && pos_10003 < pos_10008,
        "expected 10001 < 10003 < 10008, got {ids:?}"
    );
    assert_eq!(ids.iter().filter(|&&id| id == 10003).count(), 1);
    let _ = h.stop().await;
    h.cleanup();
}

// ---------------------------------------------------------------------------
// The V3 Bluetooth pre-join before encryption: the join never goes out without
// the unit's communication key (4029 -> 9040), and the pre-join is retried once.
// ---------------------------------------------------------------------------

mod prejoin_retry {
    use super::super::wifi::{prejoin_until_key, PrejoinReport};
    use super::test_trace;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    const NOTHING: PrejoinReport = PrejoinReport {
        any_reply: false,
        comm_key: false,
    };
    const KEY: PrejoinReport = PrejoinReport {
        any_reply: true,
        comm_key: true,
    };

    /// The normal path: one pass, the key arrives, no heartbeat retry.
    #[tokio::test]
    async fn a_pass_that_gets_the_key_is_the_only_pass() {
        let (trace, _guard) = test_trace();
        let passes = AtomicU32::new(0);
        let beats = AtomicU32::new(0);
        let end = prejoin_until_key(
            || async {
                beats.fetch_add(1, Ordering::SeqCst);
                true
            },
            |_| async {
                passes.fetch_add(1, Ordering::SeqCst);
                KEY
            },
            Duration::from_millis(50),
            Duration::from_millis(5),
            &trace,
        )
        .await;
        assert!(end.key && end.passes == 1);
        assert_eq!(passes.load(Ordering::SeqCst), 1);
        assert_eq!(beats.load(Ordering::SeqCst), 0);
    }

    /// Unanswered before the link was encrypted, answered after: the second
    /// pass (once a heartbeat write goes through) gets the key.
    #[tokio::test]
    async fn an_unanswered_pass_is_retried_once_the_link_works() {
        let (trace, _guard) = test_trace();
        let beats = AtomicU32::new(0);
        let end = prejoin_until_key(
            || async {
                // The write fails twice (pairing pending), then goes through.
                beats.fetch_add(1, Ordering::SeqCst) >= 2
            },
            |round| async move {
                if round == 0 {
                    NOTHING
                } else {
                    KEY
                }
            },
            Duration::from_secs(5),
            Duration::from_millis(5),
            &trace,
        )
        .await;
        assert!(end.key && end.passes == 2 && end.any_reply);
        assert_eq!(beats.load(Ordering::SeqCst), 3);
    }

    /// 4029 never answered: exactly two passes, then no key - the caller
    /// sends no 1008 and fails with the clear line.
    #[tokio::test]
    async fn a_key_that_never_comes_is_tried_twice_and_reported() {
        let (trace, _guard) = test_trace();
        let passes = AtomicU32::new(0);
        let end = prejoin_until_key(
            || async { true },
            |_| async {
                passes.fetch_add(1, Ordering::SeqCst);
                // The link talks (6000 is answered), but 4029 never is.
                PrejoinReport {
                    any_reply: true,
                    comm_key: false,
                }
            },
            Duration::from_millis(50),
            Duration::from_millis(5),
            &trace,
        )
        .await;
        assert!(!end.key && end.passes == 2);
        assert_eq!(passes.load(Ordering::SeqCst), 2, "never a third pass");
    }

    /// The wait for a usable link is bounded, and the retry runs anyway.
    #[tokio::test]
    async fn the_wait_for_a_working_heartbeat_is_bounded() {
        let (trace, _guard) = test_trace();
        let end = prejoin_until_key(
            || async { false },
            |_| async { NOTHING },
            Duration::from_millis(30),
            Duration::from_millis(10),
            &trace,
        )
        .await;
        assert!(!end.key && !end.any_reply && end.passes == 2);
    }
}
