//! Offline cross-component integration tests.
//!
//! These tests wire real production components together — settings,
//! [`SharedContext`], shot persistence, the OpenConnect simulator bridge and
//! the putting HTTP receiver — over loopback sockets and temporary data
//! directories. No live MLM2PRO hardware, no external network, and no user
//! config/data is touched (`SharedContext::new_in_dir` isolates every run).

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::launch_monitor::mlm2pro::web_api::fetch_user_code;
use crate::launch_monitor::{ArmIntent, MonitorCommand};
use crate::measurement::ShotRecord;
use crate::open_connect::{BallData, ClubData, OpenConnectApiMessage, OpenConnectManager};
use crate::putting::PuttingManager;
use crate::state::{BackendCommand, SharedContext};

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

/// The guard and the path together: the guard removes the folder when the
/// test drops it, panics included.
fn temp_dir(tag: &str) -> (crate::testdirs::TempDirGuard, std::path::PathBuf) {
    let temp_guard = crate::testdirs::TempDirGuard::new(&format!("integration-{tag}"));
    let dir = temp_guard.path().to_path_buf();
    std::fs::create_dir_all(&dir).expect("create temp dir");
    (temp_guard, dir)
}

fn ctx_with_channel(
    dir: std::path::PathBuf,
) -> (SharedContext, mpsc::UnboundedReceiver<BackendCommand>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (SharedContext::new_in_dir(dir, tx), rx)
}

fn shot_record(number: i32) -> ShotRecord {
    ShotRecord {
        shot_number: number,
        result: "Good".to_string(),
        club: "7I".to_string(),
        smash_factor: 1.38,
        club_speed: 85.0,
        ball_speed: 117.3 + number as f64,
        spin_axis: 0.5,
        spin_rate: 2600.0,
        hla: 0.4,
        vla: 14.0,
        back_spin: 2500.0,
        side_spin: 100.0,
        attack_angle: None,
        club_path: None,
        ..Default::default()
    }
}

/// TC-INT01: `record_shot` -> disk persistence -> reload; `shots/` is never
/// auto-pruned.
///
/// Exercises the full shots pipeline through [`SharedContext`]: unique ids,
/// atomic meta writes, newest-first in-memory list and `load_shot_store`
/// reload. Files in `shots/` survive every settings change; only an explicit
/// delete removes them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc_int01_shot_persistence_never_prunes() {
    let (_temp_keep, dir) = temp_dir("shots");
    let (ctx, mut rx) = ctx_with_channel(dir.clone());
    ctx.update_settings(|s| s.video.group_shots_by_session = false);
    ctx.update_settings(|s| s.video.auto_load_shot_history = true);

    for n in 1..=3 {
        ctx.record_shot(shot_record(n));
    }
    while rx.try_recv().is_ok() {}
    // The shot-store worker writes the disk part; wait for it.
    ctx.drain_shot_store();

    let shots_dir = dir.join("shots");
    let dirs = || {
        std::fs::read_dir(&shots_dir)
            .expect("shots dir exists")
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .collect::<Vec<_>>()
    };
    assert_eq!(dirs().len(), 3, "three shot folders persisted");
    for entry in dirs() {
        assert!(
            entry.path().join("meta.json").is_file(),
            "missing meta.json in {}",
            entry.path().display()
        );
    }

    ctx.load_shot_store();
    let snap = ctx.snapshot();
    assert_eq!(snap.shot_store.len(), 3, "reload sees all three shots");
    assert_eq!(snap.shot_store[0].shot.shot_number, 3, "newest shot first");

    // Nothing is ever deleted automatically: recording more shots and
    // changing settings keeps every folder on disk.
    ctx.record_shot(shot_record(4));
    ctx.update_settings(|s| s.video.auto_open_shot_replay = false);
    while rx.try_recv().is_ok() {}
    ctx.drain_shot_store();
    assert_eq!(dirs().len(), 4, "shots/ survives every settings change");
    let snap = ctx.snapshot();
    assert_eq!(snap.shot_store.len(), 4);

    // Only an explicit user delete removes shots from disk.
    ctx.clear_shots(true);
    assert_eq!(dirs().len(), 0, "explicit delete empties shots/");

    // The logger and the shot-store worker write asynchronously: flush and
    // drain before the folder goes.
    ctx.drain_shot_store();
    ctx.logger.flush_now();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Extract the first complete top-level JSON object from `text` (brace
/// counting, string/escape aware). Returns `None` while incomplete.
fn first_json_object(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{')?;
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_string => escaped = true,
            b'"' => in_string = !in_string,
            b'{' if !in_string => depth += 1,
            b'}' if !in_string => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[start..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

/// TC-INT02: OpenConnect simulator bridge against a loopback mock GSPro.
///
/// Verifies the real `OpenConnectManager` TCP client end-to-end: connect to
/// the configured endpoint, `Code 201` player info driving
/// a simulator ARM, outgoing shot payload serialization +
/// delivery, invalid-speed rejection without wire traffic, and clean
/// disconnect (socket closed, state reset).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc_int02_openconnect_bridge_loopback_simulator() {
    let (_temp_keep, dir) = temp_dir("openconnect");
    let (ctx, mut rx) = ctx_with_channel(dir.clone());
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock GSPro");
    let port = listener.local_addr().expect("local_addr").port();
    ctx.update_settings(|s| {
        // The search follows the settings choice: a specific port, the one
        // the mock listens on.
        s.open_connect.simulator = crate::settings::Simulator::Custom;
        s.open_connect.gs_pro_ip = "127.0.0.1".to_string();
        s.open_connect.gs_pro_port = port;
        s.open_connect.enable_api_relay = false;
    });

    let mut mgr = OpenConnectManager::new(ctx.clone());
    mgr.connect();

    // The mock server accepts exactly one client connection.
    let mut server_stream = tokio::time::timeout(Duration::from_secs(10), listener.accept())
        .await
        .expect("client must connect within 10s")
        .expect("accept")
        .0;
    wait_until(Instant::now() + Duration::from_secs(10), || {
        mgr.is_connected().then_some(())
    })
    .await;

    // Server -> client: Code 201 with player info must queue a simulator ARM.
    server_stream
        .write_all(
            b"{\"Code\":201,\"Player\":{\"DistanceToTarget\":123.0,\"Club\":\"7I\",\"Handed\":\"RH\"}}",
        )
        .await
        .expect("write code 201");
    wait_until(Instant::now() + Duration::from_secs(10), || {
        match rx.try_recv() {
            Ok(BackendCommand::Monitor(MonitorCommand::Arm(ArmIntent::Simulator))) => Some(()),
            _ => None,
        }
    })
    .await;

    // Client -> server: a valid shot payload.
    let shot = OpenConnectApiMessage::new_shot(
        42,
        false,
        BallData {
            speed: 145.4,
            spin_axis: 3.5,
            total_spin: 2800.0,
            back_spin: 2790.0,
            side_spin: 170.0,
            hla: -1.4,
            vla: 13.8,
        },
        Some(ClubData {
            angle_of_attack: Some(-2.4),
            path: Some(1.7),
            ..ClubData::from_speed(98.5)
        }),
        true,
    );
    mgr.send_shot_data(shot).await;

    let mut acc = Vec::new();
    let mut buf = [0u8; 65536];
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut parsed: Option<Value> = None;
    while Instant::now() < deadline && parsed.is_none() {
        let read =
            tokio::time::timeout(Duration::from_millis(200), server_stream.read(&mut buf)).await;
        match read {
            Ok(Ok(n)) if n > 0 => {
                acc.extend_from_slice(&buf[..n]);
                if let Ok(text) = std::str::from_utf8(&acc) {
                    if let Some(obj) = first_json_object(text) {
                        parsed = serde_json::from_str::<Value>(obj).ok();
                    }
                }
            }
            Ok(Ok(_)) => break, // EOF
            _ => {}
        }
    }
    let parsed = parsed.expect("client must send the shot payload");
    // serde PascalCase renders `device_id` as "DeviceId" (the "DeviceID"
    // alias only applies when deserializing GSPro's own messages).
    assert!(
        parsed
            .get("DeviceId")
            .or_else(|| parsed.get("DeviceID"))
            .and_then(Value::as_str)
            == Some("GSPRO-MLM2PRO")
    );
    assert_eq!(parsed.get("ShotNumber").and_then(Value::as_u64), Some(42));
    let ball = parsed
        .get("BallData")
        .and_then(Value::as_object)
        .expect("BallData");
    assert_eq!(ball.get("Speed").and_then(Value::as_f64), Some(145.4));
    assert_eq!(ball.get("Vla").and_then(Value::as_f64), Some(13.8));
    assert_eq!(ball.get("Hla").and_then(Value::as_f64), Some(-1.4));
    let club = parsed
        .get("ClubData")
        .and_then(Value::as_object)
        .expect("ClubData");
    assert_eq!(
        club.get("AngleOfAttack").and_then(Value::as_f64),
        Some(-2.4)
    );
    assert_eq!(club.get("Path").and_then(Value::as_f64), Some(1.7));
    let opts = parsed
        .get("ShotDataOptions")
        .and_then(Value::as_object)
        .expect("ShotDataOptions");
    assert_eq!(opts.get("ContainsBallData"), Some(&json!(true)));
    assert_eq!(opts.get("ContainsClubData"), Some(&json!(true)));
    assert_eq!(opts.get("IsHeartBeat"), Some(&json!(false)));

    // Invalid speed: rejected locally, no new wire traffic. Drain the valid
    // shot first so whatever arrives afterwards can only be the bad one.
    while let Ok(Ok(n)) =
        tokio::time::timeout(Duration::from_millis(200), server_stream.read(&mut buf)).await
    {
        assert!(n > 0, "bridge closed the connection unexpectedly");
    }
    let bad = OpenConnectApiMessage::new_shot(
        43,
        false,
        BallData {
            speed: 0.0,
            spin_axis: 0.0,
            total_spin: 0.0,
            back_spin: 0.0,
            side_spin: 0.0,
            hla: 0.0,
            vla: 0.0,
        },
        None,
        false,
    );
    mgr.send_shot_data(bad).await;
    let stray =
        tokio::time::timeout(Duration::from_millis(400), server_stream.read(&mut buf)).await;
    assert!(
        stray.is_err(),
        "invalid ball speed must not reach the wire, got {stray:?}: {}",
        String::from_utf8_lossy(&buf[..stray.as_ref().map_or(0, |r| *r.as_ref().unwrap_or(&0))])
    );

    // Clean disconnect: state resets and the socket closes.
    mgr.disconnect();
    assert!(!mgr.is_connected());
    let eof = tokio::time::timeout(Duration::from_secs(5), server_stream.read(&mut buf))
        .await
        .expect("server must observe EOF promptly");
    assert_eq!(
        eof.expect("read after disconnect"),
        0,
        "socket closed by client"
    );

    // The logger and the shot-store worker write asynchronously: flush and
    // drain before the folder goes.
    ctx.drain_shot_store();
    ctx.logger.flush_now();
    let _ = std::fs::remove_dir_all(&dir);
}

/// TC-INT03: putting HTTP receiver against a loopback client.
///
/// Starts the real [`PuttingManager`] HTTP server (external-tracker mode with
/// a dummy executable), posts a valid putt and an invalid putt over
/// `127.0.0.1`, and asserts the OpenConnect dispatch, validation rejection
/// and clean shutdown (port released).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc_int03_putting_http_receiver_loopback() {
    let (_temp_keep, dir) = temp_dir("putting");
    let (ctx, mut rx) = ctx_with_channel(dir.clone());

    // Dummy "ball_tracking" executable: exists + executable, exits at once.
    let exe = dir.join("ball_tracking_dummy.sh");
    std::fs::write(&exe, "#!/bin/sh\nexit 0\n").expect("write dummy exe");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755))
            .expect("chmod dummy exe");
    }

    ctx.update_settings(|s| {
        s.putting.putting_enabled = true;
        s.putting.use_native_putting = false;
        s.putting.exe_path = exe.to_string_lossy().to_string();
        s.putting.putting_port = 0;
    });
    ctx.set_gspro_club("PT");

    let mgr = PuttingManager::new(ctx.clone());
    mgr.enable().await;
    assert!(
        ctx.snapshot().putting_enabled,
        "putting receiver must be enabled"
    );
    let port = mgr.bound_port().await.expect("receiver must be listening");

    // Valid putt (string-encoded numbers exercise the tolerant deserializer).
    // `enable()` also auto-fires `StartPutting` (tracker launch policy); drain
    // non-shot commands while waiting for the dispatch.
    let body = r#"{"ballData":{"BallSpeed":"52.5","TotalSpin":800,"LaunchDirection":"-2.5"}}"#;
    post_putt(port, body).await;
    let shot = wait_until(Instant::now() + Duration::from_secs(10), || {
        match rx.try_recv() {
            Ok(BackendCommand::SendShot(msg)) => Some(*msg),
            Ok(_) => None,
            Err(_) => None,
        }
    })
    .await;
    let ball = shot.ball_data.expect("ball data");
    assert_eq!(ball.speed, 52.5);
    assert_eq!(ball.hla, -2.5);
    assert_eq!(ball.total_spin, 800.0);
    let opts = shot.shot_data_options.expect("options");
    assert!(opts.contains_ball_data && !opts.contains_club_data);

    // Invalid putt (zero speed) is rejected: no SendShot may follow.
    let bad = r#"{"ballData":{"BallSpeed":0,"TotalSpin":0,"LaunchDirection":0}}"#;
    post_putt(port, bad).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut stray_shot = false;
    while let Ok(cmd) = rx.try_recv() {
        if matches!(cmd, BackendCommand::SendShot(_)) {
            stray_shot = true;
        }
    }
    assert!(
        !stray_shot,
        "zero-speed putt must not be forwarded as a shot"
    );

    mgr.shutdown().await;
    // After shutdown the port must be released (server task joined).
    let reborn = TcpListener::bind(("127.0.0.1", port)).await;
    assert!(
        reborn.is_ok(),
        "putting server must release the port on shutdown"
    );
    drop(reborn);

    // The logger and the shot-store worker write asynchronously: flush and
    // drain before the folder goes.
    ctx.drain_shot_store();
    ctx.logger.flush_now();
    let _ = std::fs::remove_dir_all(&dir);
}

async fn post_putt(port: u16, body: &str) {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect putting receiver");
    let request = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");
    stream.flush().await.expect("flush");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");
    let text = String::from_utf8_lossy(&response);
    assert!(
        text.starts_with("HTTP/1.1 200"),
        "expected 200 OK, got: {text}"
    );
}

/// TC-INT04: WebAPI code fetch guards (offline, no external network).
///
/// The production client must refuse cleartext schemes before any socket is
/// opened, and must fail cleanly (None + logged reason) when the endpoint is
/// unreachable — the exact behaviour a local proxy or typo'd URL would hit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc_int04_web_api_refuses_cleartext_and_unreachable() {
    let (_temp_keep, dir) = temp_dir("webapi");
    let (ctx, _rx) = ctx_with_channel(dir.clone());

    // Cleartext scheme: refused before connecting.
    let res = fetch_user_code("http://127.0.0.1:9/", 7, &ctx.logger).await;
    assert!(res.is_none(), "http:// must be refused");
    let log = ctx.logger.snapshot_arc().to_string();
    assert!(
        log.contains("must use https"),
        "refusal must be logged: {log}"
    );

    // https to a closed local port: clean failure, no panic, logged.
    let res = fetch_user_code("https://127.0.0.1:1/", 7, &ctx.logger).await;
    assert!(res.is_none(), "unreachable endpoint must yield None");
    let log = ctx.logger.snapshot_arc().to_string();
    assert!(
        log.contains("Error calling Web API") || log.contains("Web API request failed"),
        "failure must be logged: {log}"
    );

    // The logger and the shot-store worker write asynchronously: flush and
    // drain before the folder goes.
    ctx.drain_shot_store();
    ctx.logger.flush_now();
    let _ = std::fs::remove_dir_all(&dir);
}
