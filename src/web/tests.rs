//! Integration tests for the tablet page: auth, limits, routes, video ranges,
//! live settings in both directions and server lifecycle.

use super::runtime::WebRuntime;
use super::{server, video, WebManager};
use crate::launch_monitor::{MonitorCommand, MonitorLinkState};
use crate::measurement::ShotRecord;
use crate::open_connect::{FoundSimulator, SimulatorTarget};
use crate::settings::Simulator;
use crate::shot_store::{self, StoredShot};
use crate::state::{BackendCommand, SharedContext, SimulatorLink, SimulatorPhase, Tournament};
use crate::web::actions::Action;
use hyper::header::{COOKIE, HOST, ORIGIN, SET_COOKIE};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc::UnboundedReceiver;

/// Poll a video URL until the background worker has it ready (not 503).
async fn wait_video_ready(client: &reqwest::Client, cookie: &str, url: &str) -> reqwest::Response {
    for _ in 0..400 {
        let response = client
            .get(url)
            .header(COOKIE, cookie)
            .send()
            .await
            .unwrap();
        if response.status() != reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return response;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the video never became ready");
}

/// Read SSE frames from a live stream until one contains `needle`, so the
/// first frame is not assumed to carry the whole event.
async fn read_sse_until(response: &mut reqwest::Response, needle: &str) -> String {
    let mut text = String::new();
    loop {
        let item = tokio::time::timeout(Duration::from_secs(3), response.chunk())
            .await
            .expect("SSE timed out")
            .expect("SSE read error");
        match item {
            Some(bytes) => {
                text.push_str(&String::from_utf8_lossy(&bytes));
                if text.contains(needle) {
                    return text;
                }
            }
            None => panic!("SSE stream ended before {needle}"),
        }
    }
}

struct Harness {
    dir: std::path::PathBuf,
    /// Held only for its drop: it removes the test folder.
    _guard: crate::testdirs::TempDirGuard,
    ctx: SharedContext,
    rx: UnboundedReceiver<BackendCommand>,
    runtime: std::sync::Arc<WebRuntime>,
    videos: std::sync::Arc<video::VideoService>,
    server: server::RunningServer,
    base: String,
}

impl Harness {
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.server.shutdown.send(true);
        self.server.task.abort();
        // The data dir is this test's own temp folder: the guard field removes
        // it on drop, gone even on a panic.
    }
}

/// The test folder's guard: the shared [`crate::testdirs::TempDirGuard`],
/// which removes the folder on drop — pass or fail, and waits out a pending
/// background write.
fn context(
    tag: &str,
) -> (
    SharedContext,
    UnboundedReceiver<BackendCommand>,
    crate::testdirs::TempDirGuard,
) {
    let guard = crate::testdirs::TempDirGuard::new(&format!("web-test-{tag}"));
    let dir = guard.path().to_path_buf();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(dir.clone(), tx);
    // These tests write shots and then reload the store; the fresh-start
    // default (off) would keep the list empty.
    ctx.update_settings(|s| s.video.auto_load_shot_history = true);
    // Drop the SettingsUpdated that line sent, so tests start with a
    // clean channel.
    let _ = rx.try_recv();
    (ctx, rx, guard)
}

async fn start_harness(
    tag: &str,
    header_timeout: Duration,
) -> Harness {
    let (ctx, rx, guard) = context(tag);
    let dir = guard.path().to_path_buf();
    let runtime = WebRuntime::new(&dir);
    runtime.set_section_open(true);
    let videos = video::VideoService::new(ctx.clone());
    let mut app = server::App::new(ctx.clone(), runtime.clone(), videos.clone());
    app.bind_ip = Some(IpAddr::from([127, 0, 0, 1]));
    app.header_timeout = header_timeout;
    let server = server::start(std::sync::Arc::new(app), 0).expect("test server starts");
    let base = format!("http://127.0.0.1:{}", server.port);
    Harness {
        dir,
        _guard: guard,
        ctx,
        rx,
        runtime,
        videos,
        server,
        base,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn pair(harness: &Harness) -> String {
    let code = harness
        .runtime
        .pairing_code_for_section()
        .expect("pairing code");
    let response = client()
        .post(harness.url("/api/pair"))
        .header(ORIGIN, &harness.base)
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let cookie = response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .find_map(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("session cookie")
        .to_string();
    cookie
}

fn authed(client: &reqwest::Client, harness: &Harness, cookie: &str) -> reqwest::RequestBuilder {
    client.get(harness.url("/api/state")).header(COOKIE, cookie)
}

fn shot_record(number: i32) -> ShotRecord {
    ShotRecord {
        shot_number: number,
        result: "Good".into(),
        club: "Driver".into(),
        smash_factor: 1.48,
        club_speed: 110.5,
        ball_speed: 163.2,
        spin_axis: -4.5,
        spin_rate: 2650.0,
        hla: 1.2,
        vla: 13.5,
        back_spin: 2640.0,
        side_spin: 208.0,
        attack_angle: None,
        club_path: None,
        ..Default::default()
    }
}

#[tokio::test]
async fn pairing_is_required_and_code_is_single_use() {
    let harness = start_harness("auth", Duration::from_secs(5)).await;
    let client = client();
    let state = client.get(harness.url("/api/state")).send().await.unwrap();
    assert_eq!(state.status(), reqwest::StatusCode::UNAUTHORIZED);
    let video = client
        .get(harness.url("/api/video/shot-1/1"))
        .send()
        .await
        .unwrap();
    assert_eq!(video.status(), reqwest::StatusCode::UNAUTHORIZED);
    let events = client.get(harness.url("/events")).send().await.unwrap();
    assert_eq!(events.status(), reqwest::StatusCode::UNAUTHORIZED);

    let code = harness.runtime.pairing_code_for_section().unwrap();
    let wrong = client
        .post(harness.url("/api/pair"))
        .header(ORIGIN, &harness.base)
        .json(&serde_json::json!({ "code": if code == "00000000" { "11111111" } else { "00000000" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), reqwest::StatusCode::UNAUTHORIZED);

    let cookie = pair(&harness).await;
    let state = authed(&client, &harness, &cookie).send().await.unwrap();
    assert_eq!(state.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = state.json().await.unwrap();
    assert!(body.get("simulator").is_some());

    let reused = client
        .post(harness.url("/api/pair"))
        .header(ORIGIN, &harness.base)
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(reused.status(), reqwest::StatusCode::UNAUTHORIZED);
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn wrong_codes_are_rate_limited() {
    let harness = start_harness("rate", Duration::from_secs(5)).await;
    let client = client();
    let code = harness.runtime.pairing_code_for_section().unwrap();
    let wrong = if code == "00000000" { "11111111" } else { "00000000" };
    for _ in 0..5 {
        let response = client
            .post(harness.url("/api/pair"))
            .header(ORIGIN, &harness.base)
            .json(&serde_json::json!({ "code": wrong }))
            .send()
            .await
            .unwrap();
        assert!(response.status().as_u16() == 401 || response.status().as_u16() == 429);
    }
    let limited = client
        .post(harness.url("/api/pair"))
        .header(ORIGIN, &harness.base)
        .json(&serde_json::json!({ "code": wrong }))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    assert!(limited.headers().contains_key("retry-after"));
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn host_and_origin_are_checked() {
    let harness = start_harness("host", Duration::from_secs(5)).await;
    let client = client();
    let bad_host = client
        .get(harness.url("/api/state"))
        .header(HOST, "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_host.status(), reqwest::StatusCode::FORBIDDEN);

    let cookie = pair(&harness).await;
    let bad_origin = client
        .post(harness.url("/api/action"))
        .header(COOKIE, &cookie)
        .header(ORIGIN, "http://evil.example")
        .json(&serde_json::json!({ "action": "monitorConnect" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), reqwest::StatusCode::FORBIDDEN);

    let no_origin = client
        .post(harness.url("/api/action"))
        .header(COOKIE, &cookie)
        .json(&serde_json::json!({ "action": "monitorConnect" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_origin.status(), reqwest::StatusCode::FORBIDDEN);

    let wrong_type = client
        .post(harness.url("/api/action"))
        .header(COOKIE, &cookie)
        .header(ORIGIN, &harness.base)
        .header(hyper::header::CONTENT_TYPE, "text/plain")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_type.status(), reqwest::StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn every_action_and_refusal_follows_desktop_state() {
    let mut harness = start_harness("actions", Duration::from_secs(5)).await;
    let client = client();
    let cookie = pair(&harness).await;
    let base = harness.base.clone();
    let post = move |payload: serde_json::Value| {
        client
            .post(format!("{base}/api/action"))
            .header(COOKIE, &cookie)
            .header(ORIGIN, &base)
            .json(&payload)
    };

    // Simulator: idle can connect; the other buttons wait for their phase.
    assert_eq!(post(serde_json::json!({ "action": "simulatorConnect" })).send().await.unwrap().status(), 200);
    assert!(matches!(harness.rx.try_recv(), Ok(BackendCommand::ConnectGsPro)));
    assert_eq!(post(serde_json::json!({ "action": "simulatorCancel" })).send().await.unwrap().status(), 409);
    assert_eq!(post(serde_json::json!({ "action": "simulatorDisconnect" })).send().await.unwrap().status(), 409);

    harness.ctx.update_ui(|ui| {
        ui.simulator_link = SimulatorLink {
            phase: SimulatorPhase::Choosing,
            label: String::new(),
        };
        ui.simulator_choices = vec![SimulatorTarget {
            simulator: FoundSimulator::GsPro,
            label: "GSPro".into(),
            addr: "127.0.0.1".into(),
            port: 921,
        }];
    });
    assert_eq!(post(serde_json::json!({ "action": "simulatorChoose", "index": 9 })).send().await.unwrap().status(), 409);
    assert_eq!(post(serde_json::json!({ "action": "simulatorChoose", "index": 0 })).send().await.unwrap().status(), 200);
    assert!(matches!(harness.rx.try_recv(), Ok(BackendCommand::CancelSimulatorChoice | BackendCommand::ChooseSimulator(_))));

    harness.ctx.update_ui(|ui| {
        ui.simulator_link.phase = SimulatorPhase::Connected;
    });
    assert_eq!(post(serde_json::json!({ "action": "simulatorDisconnect" })).send().await.unwrap().status(), 200);
    assert!(matches!(harness.rx.try_recv(), Ok(BackendCommand::DisconnectGsPro)));

    // Launch monitor: the generic buttons go through the backend command path.
    for (action, expected) in [
        ("monitorConnect", MonitorCommand::Connect),
        ("monitorDisconnect", MonitorCommand::Disconnect),
        ("monitorArm", MonitorCommand::Arm(crate::launch_monitor::ArmIntent::User)),
        ("monitorDisarm", MonitorCommand::Disarm),
    ] {
        assert_eq!(post(serde_json::json!({ "action": action })).send().await.unwrap().status(), 200);
        let command = harness.rx.try_recv().unwrap();
        assert!(
            matches!(command, BackendCommand::Monitor(ref cmd) if format!("{cmd:?}") == format!("{expected:?}")),
            "{command:?}"
        );
    }

    // Settings: named simulators work, Custom and unknown names are refused.
    assert_eq!(post(serde_json::json!({ "action": "setSimulator", "value": "Custom" })).send().await.unwrap().status(), 400);
    assert_eq!(post(serde_json::json!({ "action": "setSimulator", "value": "Neon" })).send().await.unwrap().status(), 400);
    assert_eq!(post(serde_json::json!({ "action": "setSimulator", "value": "GsPro" })).send().await.unwrap().status(), 200);
    assert_eq!(harness.ctx.get_settings().open_connect.simulator, Simulator::GsPro);
    assert_eq!(post(serde_json::json!({ "action": "setAutoConnect", "value": false })).send().await.unwrap().status(), 200);
    assert!(!harness.ctx.get_settings().open_connect.auto_connect);
    assert_eq!(post(serde_json::json!({ "action": "setTournamentMode", "value": false })).send().await.unwrap().status(), 200);
    assert!(!harness.ctx.get_settings().open_connect.tournament_mode);

    // Monitor fields are checked against the active driver and its mode.
    assert_eq!(post(serde_json::json!({ "action": "setMonitorField", "key": "mlm2pro_ball", "value": { "text": "Nope" } })).send().await.unwrap().status(), 400);
    assert_eq!(post(serde_json::json!({ "action": "setMonitorField", "key": "mlm2pro_ball", "value": { "text": "ProV1" } })).send().await.unwrap().status(), 200);
    assert_eq!(post(serde_json::json!({ "action": "setMonitorField", "key": "sgo_spin", "value": { "text": "Measured" } })).send().await.unwrap().status(), 400);
    assert_eq!(post(serde_json::json!({ "action": "setMonitorField", "key": "mlm2pro_tracking", "value": { "text": "Outdoor" } })).send().await.unwrap().status(), 409);
    harness.ctx.update_settings(|s| {
        s.monitors.mlm2pro.connection_mode = crate::launch_monitor::mlm2pro::ConnectionMode::NativeWifi;
    });
    assert_eq!(post(serde_json::json!({ "action": "setMonitorField", "key": "mlm2pro_tracking", "value": { "text": "Outdoor" } })).send().await.unwrap().status(), 200);
    assert_eq!(harness.ctx.get_settings().monitors.mlm2pro.native_wifi.algo_mode, 1);
    // The Rapsodo Model row: the app's own list, stored under its own name.
    assert_eq!(post(serde_json::json!({ "action": "setMonitorField", "key": "rapsodo_model", "value": { "text": "Nope" } })).send().await.unwrap().status(), 400);
    assert_eq!(post(serde_json::json!({ "action": "setMonitorField", "key": "rapsodo_model", "value": { "text": "Mlm2xPro" } })).send().await.unwrap().status(), 200);
    assert_eq!(harness.ctx.get_settings().monitors.rapsodo_model, crate::settings::RapsodoModel::Mlm2xPro);
    assert_eq!(post(serde_json::json!({ "action": "notAnAction" })).send().await.unwrap().status(), 400);
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn tablet_settings_reach_the_desktop_draft_and_back() {
    let harness = start_harness("draft", Duration::from_secs(5)).await;
    let client = client();
    let cookie = pair(&harness).await;
    let before = harness.ctx.snapshot().settings;
    client
        .post(harness.url("/api/action"))
        .header(COOKIE, &cookie)
        .header(ORIGIN, &harness.base)
        .json(&serde_json::json!({ "action": "setAutoConnect", "value": false }))
        .send()
        .await
        .unwrap();

    // The write replaces the settings Arc, which is what makes the desktop
    // shell see it, and the document diff names exactly the changed pointer
    // with its new value (the swapped order the dirty-draft merge uses).
    let after = harness.ctx.snapshot().settings;
    assert!(!std::sync::Arc::ptr_eq(&before, &after));
    let old = crate::settings::settings_document(&before);
    let new = crate::settings::settings_document(&after);
    let diff = crate::settings::undo_diff(&new, &old);
    assert_eq!(
        diff,
        vec![("/OpenConnect/AutoConnect".to_string(), serde_json::json!(false))]
    );

    // A dirty desktop draft takes the outside change without losing its own.
    let mut draft = (*after).clone();
    draft.putting.webcam_index = 7;
    for (path, value) in diff {
        if let Some(updated) = crate::settings::write_path(&draft, &path, &value) {
            draft = updated;
        }
    }
    assert!(!draft.open_connect.auto_connect);
    assert_eq!(draft.putting.webcam_index, 7);

    // And the desktop's own save reaches the tablet page as a new snapshot.
    harness.ctx.update_settings(|s| {
        s.monitors.mlm2pro.ball_type = crate::launch_monitor::mlm2pro::settings::BallType::Range
    });
    let snapshot = super::dto::snapshot(&harness.ctx);
    let ball = snapshot
        .settings
        .monitor
        .fields
        .iter()
        .find(|field| field.key == "mlm2pro_ball")
        .expect("ball field");
    assert_eq!(ball.value, super::dto::FieldValue::Text("Range".into()));
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// The launch monitor's own values reach the page as they are stored; a
/// value the unit did not measure stays null, never a 0. The charging state
/// and the Rapsodo Model row come with them.
#[tokio::test]
async fn shot_metrics_carry_the_units_own_values() {
    let (ctx, _rx, _guard) = context("metrics");
    let dir = _guard.path().to_path_buf();
    ctx.record_shot(crate::measurement::ShotRecord {
        ball_speed: 148.0,
        club_speed: 110.0,
        smash_factor: 1.35,
        carry: Some(240.6),
        impact_horizontal: Some(0.0),
        ..Default::default()
    });
    ctx.set_lm_charging(crate::launch_monitor::ChargeState::Charging);
    let snapshot = super::dto::snapshot(&ctx);
    let metrics = snapshot.last_shot.expect("last shot").metrics;
    assert_eq!(metrics.carry, Some(240.6));
    assert_eq!(metrics.smash, Some(1.35));
    assert_eq!(
        metrics.impact_horizontal,
        Some(0.0),
        "dead centre is a measured 0"
    );
    assert_eq!(metrics.total, None, "not measured stays null");
    assert_eq!(metrics.face_angle, None);
    assert_eq!(snapshot.monitor.charging, "charging");
    // The Model row comes from the app's own list.
    let model = snapshot
        .settings
        .monitor
        .fields
        .iter()
        .find(|field| field.key == "rapsodo_model")
        .expect("model field");
    let labels: Vec<&str> = model.options.iter().map(|o| o.label.as_str()).collect();
    assert!(labels.contains(&"Auto"), "{labels:?}");
    assert!(labels.contains(&"MLM2XPRO (experimental)"), "{labels:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The desktop tiles show a negative side spin (a hook or fade) as a
/// measured value; the page must not turn it into null. The gates are the
/// desktop's: a club speed opens smash, a spin rate opens back and side
/// spin.
#[tokio::test]
async fn a_negative_side_spin_is_a_measurement() {
    let (ctx, _rx, _guard) = context("side-spin");
    let dir = _guard.path().to_path_buf();
    ctx.record_shot(crate::measurement::ShotRecord {
        ball_speed: 148.0,
        club_speed: 110.0,
        smash_factor: 1.35,
        spin_rate: 2700.0,
        back_spin: 2695.0,
        side_spin: -165.0,
        ..Default::default()
    });
    let metrics = super::dto::snapshot(&ctx)
        .last_shot
        .expect("last shot")
        .metrics;
    assert_eq!(metrics.side_spin, Some(-165.0), "a hook is measured");
    assert_eq!(metrics.back_spin, Some(2695.0));
    assert_eq!(metrics.smash, Some(1.35));

    // No spin measurement: no spin values; no club speed: no smash.
    ctx.record_shot(crate::measurement::ShotRecord {
        ball_speed: 148.0,
        club_speed: 0.0,
        spin_rate: 0.0,
        side_spin: -165.0,
        ..Default::default()
    });
    let metrics = super::dto::snapshot(&ctx)
        .last_shot
        .expect("last shot")
        .metrics;
    assert_eq!(metrics.spin_rate, None);
    assert_eq!(metrics.back_spin, None);
    assert_eq!(metrics.side_spin, None);
    assert_eq!(metrics.smash, None, "no club speed, no smash");
    // The shot-store worker finishes its writes before the folder goes:
    // removing it first would let a queued write recreate it afterwards.
    ctx.drain_shot_store();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Recent shots stay unique by id through every list-changing path: a
/// reload from disk, a session switch and back, late club data. The same
/// shot number twice is two records (the relay case), never one shot
/// listed twice.
#[tokio::test]
async fn recent_shots_stay_unique_by_id() {
    let (ctx, _rx, _guard) = context("unique-shots");
    let dir = _guard.path().to_path_buf();
    let ids = || -> Vec<String> {
        super::dto::snapshot(&ctx)
            .shots
            .iter()
            .map(|shot| shot.id.clone())
            .collect()
    };
    for n in 1..=3 {
        ctx.record_shot(shot_record(n));
    }
    let before = ids();
    assert_eq!(before.len(), 3);
    let unique: std::collections::HashSet<&String> = before.iter().collect();
    assert_eq!(unique.len(), 3, "every id listed once: {before:?}");

    // A reload from disk lists each shot once.
    ctx.load_shot_store();
    assert_eq!(ids(), before);

    // The live session, then back: each shot still once.
    ctx.refresh_sessions();
    let sessions = ctx.snapshot().sessions;
    if let Some(session) = sessions.first() {
        ctx.show_session(Some(session.id.clone()));
        ctx.show_session(None);
    }
    let back = ids();
    let unique: std::collections::HashSet<&String> = back.iter().collect();
    assert_eq!(
        unique.len(),
        back.len(),
        "the session switch lists each once: {back:?}"
    );

    // Late club data updates the shot in place, it is not a new entry.
    let data = crate::open_connect::ClubData::from_speed(90.0);
    ctx.attach_club_data(2, &data).expect("stored");
    assert_eq!(ids(), before, "an update is not a new entry");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn dto_never_carries_made_up_secrets() {
    let (ctx, _rx, _guard) = context("secrets");
    let dir = _guard.path().to_path_buf();
    ctx.update_settings(|s| {
        s.monitors.mlm2pro.native_wifi.wifi_ssid = "WIFI-SSID-SECRET".into();
        s.monitors.mlm2pro.native_wifi.wifi_phrase = "WIFI-PASS-SECRET".into();
        s.monitors.mlm2pro.web_api.web_api_code = "TOKEN-SECRET".into();
        s.monitors.mlm2pro.native_wifi.link_cache.insert(
            "SERIAL-SECRET".into(),
            crate::launch_monitor::mlm2pro::settings::LinkProfile {
                comm_seed: "COMM-SECRET".into(),
                exchange_blob: "EXCHANGE-SECRET".into(),
                session_seed_a: "SESSION-A-SECRET".into(),
                session_seed_b: "SESSION-B-SECRET".into(),
                coap_sent: false,
                last_known_ip: "192.0.2.55".into(),
            },
        );
    });
    ctx.update_ui(|ui| {
        ui.lm_status = "ATTEMPTING TO CONNECT: SERIAL-SECRET".into();
        ui.simulator_link = SimulatorLink {
            phase: SimulatorPhase::Connected,
            label: "GSPro".into(),
        };
        ui.simulator_choices = vec![SimulatorTarget {
            simulator: FoundSimulator::GsPro,
            label: "GSPro".into(),
            addr: "192.0.2.55".into(),
            port: 921,
        }];
        ui.tournament = Tournament::On;
        ui.relay_unverified = true;
    });
    let json = serde_json::to_value(super::dto::snapshot(&ctx)).unwrap();
    let text = json.to_string();
    for secret in [
        "WIFI-SSID-SECRET",
        "WIFI-PASS-SECRET",
        "TOKEN-SECRET",
        "SERIAL-SECRET",
        "COMM-SECRET",
        "EXCHANGE-SECRET",
        "SESSION-A-SECRET",
        "SESSION-B-SECRET",
        "192.0.2.55",
        "/tmp",
    ] {
        assert!(!text.contains(secret), "DTO leaked {secret}: {text}");
    }
    assert!(text.contains("CONNECTING"));
    assert!(text.contains("MLM2PRO"));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn video_ranges_and_traversal_are_safe() {
    let harness = start_harness("video", Duration::from_secs(5)).await;
    let Some(clip) =
        crate::video::clip_tests::sample_clip(&harness.dir, "web-range", "64x64", 5, 10)
    else {
        eprintln!("skipped: no ffmpeg for the sample clip");
        return;
    };
    let mut stored = StoredShot::new(
        "shot-web-range".into(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        shot_record(1),
    );
    shot_store::attach_shot_video(&harness.ctx.shots_dir(), &mut stored, 10, &clip, Some(1))
        .unwrap()
        .expect("clip attached");
    harness.ctx.load_shot_store();
    let client = client();
    let cookie = pair(&harness).await;
    let url = harness.url("/api/video/shot-web-range/1");
    // The full file first: whatever the tablet cache ends up serving, the
    // range total must be its real length. The worker converts in the
    // background, so poll until it is ready.
    let full = wait_video_ready(&client, &cookie, &url).await;
    assert_eq!(full.status(), reqwest::StatusCode::OK);
    let total = full.bytes().await.unwrap().len();
    assert!(total > 1, "the sample clip is empty");
    let partial = client
        .get(&url)
        .header(COOKIE, &cookie)
        .header(hyper::header::RANGE, "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(partial.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        partial.headers().get("content-range").unwrap(),
        format!("bytes 0-0/{total}").as_str()
    );
    assert_eq!(partial.bytes().await.unwrap().len(), 1);
    let invalid = client
        .get(&url)
        .header(COOKIE, &cookie)
        .header(hyper::header::RANGE, "bytes=999999-")
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), reqwest::StatusCode::RANGE_NOT_SATISFIABLE);
    let traversal = client
        .get(harness.url("/api/video/%2e%2e%2f%2e%2e/1"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(traversal.status(), reqwest::StatusCode::BAD_REQUEST);
    let service = video::VideoService::new(harness.ctx.clone());
    assert!(matches!(service.prepare("..", 1).await, video::Clip::Failed(_)));
    let _ = std::fs::remove_file(&clip);
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// Item 4: a clip that is not complete on disk is never offered as Ready. The
/// store copies to a `.part` temp name and renames it into place, so a
/// zero-length, missing, or still-growing/corrupt file yields Failed or
/// Preparing, never Ready.
#[tokio::test]
async fn incomplete_clip_is_never_ready() {
    let harness = start_harness("incomplete", Duration::from_secs(5)).await;
    let mut stored = StoredShot::new(
        "shot-incomplete".into(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        shot_record(1),
    );
    // A zero-length "clip" (as a still-being-written file would be).
    let empty = harness.dir.join("empty.mp4");
    std::fs::write(&empty, []).unwrap();
    shot_store::attach_shot_video(&harness.ctx.shots_dir(), &mut stored, 10, &empty, Some(1))
        .unwrap()
        .expect("attached");
    harness.ctx.load_shot_store();
    assert!(
        matches!(
            harness.videos.prepare("shot-incomplete", 1).await,
            video::Clip::Failed(_)
        ),
        "an empty clip must not be Ready"
    );
    // A missing file is not Ready either.
    let mut gone = StoredShot::new(
        "shot-gone".into(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        shot_record(2),
    );
    gone.angle1 = Some("missing.mp4".into());
    shot_store::save_shot(&harness.ctx.shots_dir(), &gone).unwrap();
    harness.ctx.load_shot_store();
    assert!(
        matches!(
            harness.videos.prepare("shot-gone", 1).await,
            video::Clip::Preparing
        ),
        "a missing clip must not be Ready"
    );
    // A NON-ZERO file that is still growing / corrupt is never Ready either.
    // The store copies to a `.part` temp name and renames (shot_store.rs
    // attach_shot_video), so a mid-write file never carries the final name;
    // even if one is referenced directly, conversion fails instead of caching.
    let junk = harness.dir.join("junk.mp4");
    std::fs::write(&junk, vec![0u8; 4096]).unwrap();
    let mut partial = StoredShot::new(
        "shot-partial".into(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        shot_record(3),
    );
    shot_store::attach_shot_video(&harness.ctx.shots_dir(), &mut partial, 10, &junk, Some(1))
        .unwrap()
        .expect("attached");
    harness.ctx.load_shot_store();
    let mut saw_preparing = false;
    for _ in 0..200 {
        match harness.videos.prepare("shot-partial", 1).await {
            video::Clip::Ready(_) => panic!("a corrupt non-zero clip must never be Ready"),
            video::Clip::Failed(_) => break,
            video::Clip::Preparing => {
                saw_preparing = true;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }
    assert!(saw_preparing, "the corrupt clip should have gone through Preparing");
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// Item 2: a conversion that runs out of time fails with the retryable
/// message, and the page is offered exactly one manual "Try again".
#[tokio::test]
async fn timeout_failure_offers_one_manual_retry() {
    let harness = start_harness("retry", Duration::from_secs(5)).await;
    let Some(clip) =
        crate::video::clip_tests::sample_clip(&harness.dir, "web-retry", "160x120", 20, 15)
    else {
        eprintln!("skipped: no ffmpeg for the sample clip");
        return;
    };
    let mut stored = StoredShot::new(
        "shot-retry".into(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        shot_record(1),
    );
    shot_store::attach_shot_video(&harness.ctx.shots_dir(), &mut stored, 15, &clip, Some(1))
        .unwrap()
        .expect("clip attached");
    harness.ctx.load_shot_store();
    // Force every conversion to run out of time.
    harness.videos.set_convert_timeout(Duration::from_millis(1));

    // First attempt: queued, then the worker times out.
    let _ = harness.videos.prepare("shot-retry", 1).await;
    let mut timed_out = false;
    for _ in 0..200 {
        if let video::Clip::Failed(message) = harness.videos.prepare("shot-retry", 1).await {
            assert!(
                message.contains("took too long"),
                "expected the retryable timeout message, got {message:?}"
            );
            timed_out = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(timed_out, "the conversion should have timed out");

    // One manual "Try again": the failed memo is cleared and a fresh
    // conversion is queued.
    assert!(
        matches!(
            harness.videos.retry("shot-retry", 1).await,
            video::Clip::Preparing
        ),
        "the first retry must re-queue the conversion"
    );
    // Let that conversion time out again so the second retry is refused.
    for _ in 0..200 {
        if matches!(
            harness.videos.prepare("shot-retry", 1).await,
            video::Clip::Failed(_)
        ) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // A second "Try again" is refused: it returns the current failure and
    // does not queue another conversion.
    assert!(
        matches!(
            harness.videos.retry("shot-retry", 1).await,
            video::Clip::Failed(_)
        ),
        "the second retry must be refused"
    );
    // Let the last conversion's worker thread finish for good: it is
    // bounded by the timeout that already fired, and it is the only
    // thing that can still recreate the cache folder after the cleanup.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let _ = std::fs::remove_file(&clip);
    // The guard removes the harness folder when the test ends.
}

/// Item 9: the shared snapshot is built once per state change, not per client
/// per tick, even with 500 stored shots. Prints the measured numbers.
#[tokio::test]
async fn shared_snapshot_is_built_once_per_change_with_500_shots() {
    let (ctx, _rx, _guard) = context("perf");
    let dir = _guard.path().to_path_buf();
    for i in 0..500 {
        let stored = StoredShot::new(
            format!("shot-perf-{i}"),
            std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i),
            shot_record(i as i32),
        );
        shot_store::save_shot(&ctx.shots_dir(), &stored).unwrap();
    }
    ctx.load_shot_store();
    let runtime = WebRuntime::new(&dir);
    let app = server::App::new(ctx.clone(), runtime, video::VideoService::new(ctx.clone()));

    // Many reads with no state change: one build, then served from the cache.
    let start = Instant::now();
    for _ in 0..200 {
        let _ = app.current_snapshot();
    }
    let idle = start.elapsed();
    assert_eq!(app.snapshots_built(), 1, "no rebuild while state is unchanged");

    // A state change rebuilds exactly once more.
    ctx.update_settings(|s| s.open_connect.gs_pro_port = 1235);
    let start = Instant::now();
    for _ in 0..200 {
        let _ = app.current_snapshot();
    }
    let after = start.elapsed();
    assert_eq!(app.snapshots_built(), 2, "one rebuild after a change");

    // A single uncached build for comparison.
    let start = Instant::now();
    for _ in 0..20 {
        let _ = super::dto::snapshot(&ctx);
    }
    let uncached = start.elapsed();
    eprintln!(
        "500 shots: idle(200 shared)={idle:?} after-change(200 shared)={after:?} uncached(20)={uncached:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Item 12: a status that names the unit or an address is reduced to a safe
/// state word; none of the sensitive text reaches the page.
#[test]
fn monitor_status_never_leaks_serial_or_address() {
    let (ctx, _rx, _guard) = context("status");
    let dir = _guard.path().to_path_buf();
    ctx.update_ui(|ui| {
        ui.lm_status = "CONNECTED: MLM2-ABC123 at 192.0.2.55".into();
    });
    let json = serde_json::to_value(super::dto::snapshot(&ctx)).unwrap();
    let text = json.to_string();
    assert!(!text.contains("MLM2-ABC123"), "serial leaked: {text}");
    assert!(!text.contains("192.0.2.55"), "address leaked: {text}");
    assert!(text.contains("CONNECTED"), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Item 13: the state JSON is never cached.
#[tokio::test]
async fn state_response_is_no_store() {
    let harness = start_harness("nostore", Duration::from_secs(5)).await;
    let cookie = pair(&harness).await;
    let response = client()
        .get(harness.url("/api/state"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers().get("cache-control").unwrap(),
        "no-store"
    );
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// Item 1: once a clip is cached, many simultaneous Range requests are all
/// served at once from the memo - one probe in total, no 503, no lock.
#[tokio::test]
async fn parallel_range_requests_probe_once_and_serve_all_206() {
    let harness = start_harness("video-par", Duration::from_secs(5)).await;
    let Some(clip) =
        crate::video::clip_tests::sample_clip(&harness.dir, "web-par", "64x64", 5, 10)
    else {
        eprintln!("skipped: no ffmpeg for the sample clip");
        return;
    };
    let mut stored = StoredShot::new(
        "shot-web-par".into(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        shot_record(1),
    );
    shot_store::attach_shot_video(&harness.ctx.shots_dir(), &mut stored, 10, &clip, Some(1))
        .unwrap()
        .expect("clip attached");
    harness.ctx.load_shot_store();
    let client = client();
    let cookie = pair(&harness).await;
    let url = harness.url("/api/video/shot-web-par/1");

    // Warm the cache so exactly one probe/conversion happens.
    let full = wait_video_ready(&client, &cookie, &url).await;
    full.bytes().await.unwrap();
    assert_eq!(harness.videos.conversions(), 1, "one probe for the source");

    // 50 simultaneous range requests: all 206, no extra probe.
    let mut handles = Vec::new();
    for i in 0..50u32 {
        let client = client.clone();
        let cookie = cookie.clone();
        let url = url.clone();
        handles.push(tokio::spawn(async move {
            client
                .get(&url)
                .header(COOKIE, &cookie)
                .header(hyper::header::RANGE, &format!("bytes=0-{}", i % 4))
                .send()
                .await
                .unwrap()
                .status()
        }));
    }
    for handle in handles {
        let status = handle.await.unwrap();
        assert_eq!(status, reqwest::StatusCode::PARTIAL_CONTENT);
    }
    assert_eq!(harness.videos.conversions(), 1, "no second probe");
    let _ = std::fs::remove_file(&clip);
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn two_tablets_get_events_and_forgetting_closes_them() {
    let harness = start_harness("events", Duration::from_secs(5)).await;
    let client = client();
    let first = pair(&harness).await;
    let second = pair(&harness).await;
    assert_ne!(first, second);
    let mut first_stream = client
        .get(harness.url("/events"))
        .header(COOKIE, &first)
        .send()
        .await
        .unwrap();
    let mut second_stream = client
        .get(harness.url("/events"))
        .header(COOKIE, &second)
        .send()
        .await
        .unwrap();
    let first_text = read_sse_until(&mut first_stream, "event: snapshot").await;
    let second_text = read_sse_until(&mut second_stream, "event: snapshot").await;
    assert!(first_text.contains("event: snapshot"));
    assert!(second_text.contains("event: snapshot"));

    harness.ctx.set_lm_status("CONNECTED, READY");
    let patch = read_sse_until(&mut first_stream, "event: patch").await;
    assert!(patch.contains("event: patch"), "{patch}");
    assert!(patch.contains("monitor"));

    assert_eq!(harness.runtime.forget_all(), 2);
    for stream in [&mut first_stream, &mut second_stream] {
        let closed = tokio::time::timeout(
            Duration::from_secs(3),
            async {
                loop {
                    match stream.chunk().await {
                        Ok(Some(_)) => continue,
                        _ => return,
                    }
                }
            },
        )
        .await;
        assert!(closed.is_ok(), "SSE stream did not close after Forget All");
    }
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// The event-stream cap, and a reloaded page (a dropped stream) freeing its
/// slot at once so two devices each keep a live stream.
#[tokio::test]
async fn event_streams_are_capped_and_a_reloaded_page_frees_its_slot() {
    let harness = start_harness("cap", Duration::from_secs(5)).await;
    let client = client();
    let cookie = pair(&harness).await;
    let cap = super::server::MAX_EVENT_STREAMS;
    // Open `cap` streams; every one is accepted.
    let mut streams = Vec::new();
    for _ in 0..cap {
        let s = client
            .get(harness.url("/events"))
            .header(COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(s.status(), reqwest::StatusCode::OK, "stream should open while under the cap");
        streams.push(s);
    }
    // The next one is refused with 503.
    let fifth = client
        .get(harness.url("/events"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(fifth.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    // Drop one stream the way a page reload does, then nudge the state so the
    // server writes to the dead connection, sees it gone, and frees the slot.
    streams.pop();
    harness.ctx.set_lm_status("CONNECTED, READY");
    let mut accepted = false;
    for _ in 0..120 {
        let s = client
            .get(harness.url("/events"))
            .header(COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        if s.status() == reqwest::StatusCode::OK {
            accepted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(accepted, "a reloaded page did not free its event slot");
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn server_lifecycle_follows_settings_and_reports_taken_ports() {
    let (ctx, _rx, _guard) = context("lifecycle");
    let dir = _guard.path().to_path_buf();
    let free = || {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        port
    };
    let client = client();
    // The old listener closes when its task is aborted, which takes a scheduling
    // round, so poll briefly with a raw socket rather than assume it is instant.
    let closed = |port: u16| {
        async move {
            for _ in 0..100 {
                let probe = tokio::time::timeout(
                    Duration::from_millis(200),
                    tokio::net::TcpStream::connect(("127.0.0.1", port)),
                )
                .await;
                if !matches!(probe, Ok(Ok(_))) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            false
        }
    };
    let mut manager = WebManager::with_bind_ip(ctx.clone(), Some(IpAddr::from([127, 0, 0, 1])));
    let first_port = free();
    ctx.update_settings(|s| {
        s.web.enabled = true;
        s.web.port = first_port;
    });
    assert!(manager.sync().is_none());
    assert_eq!(manager.bound_port(), Some(first_port));
    assert_eq!(
        client.get(format!("http://127.0.0.1:{first_port}/")).send().await.unwrap().status(),
        reqwest::StatusCode::OK
    );

    let second_port = free();
    ctx.update_settings(|s| s.web.port = second_port);
    assert!(manager.sync().is_none());
    assert_eq!(manager.bound_port(), Some(second_port));
    assert!(closed(first_port).await, "the old port stayed open");
    assert_eq!(
        client.get(format!("http://127.0.0.1:{second_port}/")).send().await.unwrap().status(),
        reqwest::StatusCode::OK
    );

    let taken = free();
    let blocker = TcpListener::bind(("127.0.0.1", taken)).unwrap();
    ctx.update_settings(|s| s.web.port = taken);
    let message = manager.sync().expect("taken port is reported");
    assert!(message.contains("already in use"), "{message}");
    assert!(super::server_error().is_some());
    drop(blocker);

    ctx.update_settings(|s| s.web.enabled = false);
    assert!(manager.sync().is_none());
    assert_eq!(manager.bound_port(), None);
    assert!(closed(second_port).await, "disabling left the port open");
    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// Stopping the page closes the connections it already serves: an
/// authenticated event stream must not survive the stop, or it would
/// carry on receiving updates — and renewing its session — with the
/// page off.
#[tokio::test]
async fn stopping_closes_authenticated_streams() {
    let (ctx, _rx, _guard) = context("stop-streams");
    let dir = _guard.path().to_path_buf();
    let mut manager =
        WebManager::with_bind_ip(ctx.clone(), Some(IpAddr::from([127, 0, 0, 1])));
    ctx.update_settings(|s| {
        s.web.enabled = true;
        s.web.port = 0;
    });
    assert!(manager.sync().is_none());
    let port = manager.bound_port().expect("the page listens");
    let client = client();

    let mut response = paired_event_stream(&manager, &client, port).await;
    // Stop the page the way the settings page does.
    ctx.update_settings(|s| s.web.enabled = false);
    assert!(manager.sync().is_none());
    assert_eq!(manager.bound_port(), None);
    assert!(
        event_stream_ends(&mut response).await,
        "the authenticated stream survived the stop"
    );
    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// Forget All closes every paired device's event stream at once: the
/// producer wakes on the generation and ends, and the token stops
/// authenticating.
#[tokio::test]
async fn forget_all_closes_every_devices_stream() {
    let (ctx, _rx, _guard) = context("forget-streams");
    let dir = _guard.path().to_path_buf();
    let mut manager =
        WebManager::with_bind_ip(ctx.clone(), Some(IpAddr::from([127, 0, 0, 1])));
    ctx.update_settings(|s| {
        s.web.enabled = true;
        s.web.port = 0;
    });
    assert!(manager.sync().is_none());
    let port = manager.bound_port().expect("the page listens");
    let client = client();

    let mut response = paired_event_stream(&manager, &client, port).await;
    assert_eq!(manager.runtime().forget_all(), 1);
    assert!(
        event_stream_ends(&mut response).await,
        "the stream survived Forget All"
    );
    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// Pairs a tablet through the manager's page and opens an authenticated
/// event stream, reading its first (snapshot) chunk: the stream is alive.
async fn paired_event_stream(
    manager: &WebManager,
    client: &reqwest::Client,
    port: u16,
) -> reqwest::Response {
    let base = format!("http://127.0.0.1:{port}");
    manager.runtime().set_section_open(true);
    let code = manager
        .runtime()
        .pairing_code_for_section()
        .expect("a pairing code");
    let paired = client
        .post(format!("{base}/api/pair"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(paired.status(), reqwest::StatusCode::OK);
    let cookie = paired
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .find_map(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("session cookie")
        .to_string();
    let mut response = client
        .get(format!("{base}/events"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let first = tokio::time::timeout(Duration::from_secs(5), response.chunk())
        .await
        .expect("the snapshot arrives")
        .expect("the stream is alive")
        .expect("the snapshot is valid");
    assert!(!first.is_empty());
    response
}

/// Waits until the event stream ends (EOF or a close error), allowing
/// chunks already on their way. `false` = the stream kept going: it
/// survived whatever should have closed it.
async fn event_stream_ends(response: &mut reqwest::Response) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), response.chunk()).await {
            Ok(Ok(None)) => return true,
            Ok(Err(_)) => return true,
            Ok(Ok(Some(_))) => continue,
            Err(_) => continue, // quiet for now; the deadline decides
        }
    }
    false
}

/// The heartbeat must be an event the page can see. A quiet page — no state
/// changes for minutes — gets pings, so its silence clock never fires on a
/// healthy connection; an invisible SSE comment would let the page reconnect
/// every 35 seconds and grey its buttons out in between.
#[tokio::test]
async fn the_heartbeat_is_an_event_the_page_can_see() {
    let (ctx, _rx, _guard) = context("heartbeat");
    let dir = _guard.path().to_path_buf();
    let runtime = WebRuntime::new(&dir);
    runtime.set_section_open(true);
    let videos = video::VideoService::new(ctx.clone());
    let mut app = server::App::new(ctx.clone(), runtime.clone(), videos);
    app.bind_ip = Some(IpAddr::from([127, 0, 0, 1]));
    // Short enough for the test, the same knob production uses at 15 s.
    app.heart_interval = Duration::from_millis(200);
    let server = server::start(std::sync::Arc::new(app), 0).expect("server starts");
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = client();
    let code = runtime.pairing_code_for_section().expect("pairing code");
    let paired = client
        .post(format!("{base}/api/pair"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(paired.status(), reqwest::StatusCode::OK);
    let cookie = paired
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .find_map(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("session cookie")
        .to_string();
    let mut response = client
        .get(format!("{base}/events"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    // The snapshot first, then a ping every 200 ms: read for a moment and
    // look for the visible event.
    let mut seen_ping = false;
    let deadline = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < deadline && !seen_ping {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(300), response.chunk()).await
        {
            let text = String::from_utf8_lossy(&chunk);
            if text.contains("event: ping") {
                seen_ping = true;
            }
        }
    }
    assert!(
        seen_ping,
        "the heartbeat must arrive as an event the page can listen for"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn slow_and_broken_clients_cannot_stall_the_server() {
    let harness = start_harness("slow", Duration::from_millis(200)).await;
    let address: SocketAddr = harness
        .base
        .trim_start_matches("http://")
        .parse()
        .unwrap();
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(b"GET /api/state HTTP/1.1\r\n").await.unwrap();
    let started = Instant::now();
    let mut response = String::new();
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut response)).await;
    assert!(read.is_ok(), "slow header client was not closed");
    assert!(response.is_empty());
    assert!(started.elapsed() < Duration::from_secs(2));

    let mut broken = TcpStream::connect(address).await.unwrap();
    broken.write_all(b"not-http\r\n\r\n").await.unwrap();
    drop(broken);
    let client = client();
    let state = client.get(harness.url("/api/state")).send().await.unwrap();
    assert_eq!(state.status(), reqwest::StatusCode::UNAUTHORIZED);
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn oversized_bodies_are_refused() {
    let harness = start_harness("body", Duration::from_secs(5)).await;
    let client = client();
    let cookie = pair(&harness).await;
    let big = "x".repeat(9 * 1024);
    let response = client
        .post(harness.url("/api/action"))
        .header(COOKIE, &cookie)
        .header(ORIGIN, &harness.base)
        .body(big)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[test]
fn action_enum_is_the_fixed_list() {
    // Serde rejects unknown tags; this also pins the wire names used by the page.
    let cases = [
        r#"{"action":"simulatorConnect"}"#,
        r#"{"action":"simulatorCancel"}"#,
        r#"{"action":"simulatorDisconnect"}"#,
        r#"{"action":"simulatorChoose","index":0}"#,
        r#"{"action":"monitorConnect"}"#,
        r#"{"action":"monitorDisconnect"}"#,
        r#"{"action":"monitorArm"}"#,
        r#"{"action":"monitorDisarm"}"#,
        r#"{"action":"setSimulator","value":"GsPro"}"#,
        r#"{"action":"setAutoConnect","value":true}"#,
        r#"{"action":"setTournamentMode","value":true}"#,
        r#"{"action":"setMonitorField","key":"sgo_spin","value":{"text":"Measured"}}"#,
    ];
    for case in cases {
        assert!(serde_json::from_str::<Action>(case).is_ok(), "{case}");
    }
    assert!(serde_json::from_str::<Action>(r#"{"action":"shutdown"}"#).is_err());
}

#[test]
fn session_survives_a_runtime_restart() {
    let guard = crate::testdirs::TempDirGuard::new("web-test-restart");
    let dir = guard.path().to_path_buf();
    let runtime = super::runtime::WebRuntime::new(&dir);
    runtime.set_section_open(true);
    let code = runtime.pairing_code_for_section().unwrap();
    let token = match runtime.pair(&code, std::net::IpAddr::from([10, 0, 0, 9]), Some("iphone")) {
        super::runtime::PairOutcome::Paired(token) => token,
        other => panic!("pair failed: {other:?}"),
    };
    drop(runtime);
    // A restarted runtime reads the same device file: the session is still
    // valid, and the type and name survive too.
    let again = super::runtime::WebRuntime::new(&dir);
    again.set_section_open(true);
    assert!(again.authenticate(&token));
    let devices = again.paired_devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].kind, "iphone");
    let _ = guard;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn usable_addresses_drop_loopback_and_pick_one_family() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let raw = vec![
        ("lo".to_string(), IpAddr::V4(Ipv4Addr::LOCALHOST)),
        ("eth0".to_string(), IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))),
        ("eth0".to_string(), IpAddr::V6(Ipv6Addr::LOCALHOST)),
        ("eth0".to_string(), IpAddr::V6("fd00::5".parse().unwrap())),
        ("wlan0".to_string(), IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))),
    ];
    let out = super::net::usable_addresses(&raw);
    assert!(!out.iter().any(|(_, ip)| ip.is_loopback()), "{out:?}");
    assert!(out.iter().all(|(_, ip)| ip.is_ipv4()), "IPv6 goes while IPv4 exists: {out:?}");
    let mut ips: Vec<_> = out.iter().map(|(_, ip)| *ip).collect();
    ips.sort();
    assert_eq!(
        ips,
        vec![
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))
        ]
    );
    // With no IPv4 around, private IPv6 is still a usable address.
    let v6only = vec![
        ("lo".to_string(), IpAddr::V6(Ipv6Addr::LOCALHOST)),
        ("eth0".to_string(), IpAddr::V6("fd00::5".parse().unwrap())),
    ];
    let out = super::net::usable_addresses(&v6only);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].0, "eth0");
}

#[test]
fn paired_devices_carry_kind_name_and_forget_one_by_one() {
    let guard = crate::testdirs::TempDirGuard::new("web-test-devices");
    let dir = guard.path().to_path_buf();
    let runtime = super::runtime::WebRuntime::new(&dir);
    runtime.set_section_open(true);

    let code = runtime.pairing_code_for_section().unwrap();
    let outcome = runtime.pair(&code, std::net::IpAddr::from([10, 0, 0, 2]), Some("ipad"));
    let token = match outcome {
        super::runtime::PairOutcome::Paired(token) => token,
        other => panic!("pair failed: {other:?}"),
    };
    let devices = runtime.paired_devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].kind, "ipad");
    assert!(devices[0].last_seen > 0, "last seen is kept");

    // An unknown type falls back to computer.
    let code = runtime.pairing_code_for_section().unwrap();
    let second = match runtime.pair(&code, std::net::IpAddr::from([10, 0, 0, 3]), Some("tablet")) {
        super::runtime::PairOutcome::Paired(token) => token,
        other => panic!("pair failed: {other:?}"),
    };
    let devices = runtime.paired_devices();
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0].kind, "ipad");
    assert_eq!(devices[1].kind, "computer");

    // Names are cleaned: control characters and overlong input.
    let id = devices[0].id.clone();
    runtime.set_device_name(&id, "iPad\u{7}\n  ");
    let long = "x".repeat(100);
    runtime.set_device_name(&devices[1].id, &long);
    let devices = runtime.paired_devices();
    assert_eq!(devices[0].name, "iPad");
    assert_eq!(devices[1].name.len(), 40);

    // Forgetting one device closes it only: the other session stays valid.
    assert!(runtime.forget_device(&id));
    assert!(!runtime.authenticate(&token));
    assert!(runtime.authenticate(&second));
    let devices = runtime.paired_devices();
    assert_eq!(devices.len(), 1);
    // The device file on disk carries the kind and the cleaned name.
    let file = std::fs::read_to_string(dir.join("web-tablet.json")).unwrap_or_default();
    assert!(file.contains("computer"), "{file}");
    assert!(file.contains("xxxxx"), "{file}");
    let _ = guard;
    let _ = std::fs::remove_dir_all(&dir);
}

// ── End-to-end harness (manual; excluded from the normal suite) ────────────
//
// Starts the REAL tablet web server on loopback, seeds it with sample shots
// that carry real clips, writes the bound port and pairing code to a JSON file,
// then applies commands from a control file until a stop file appears. A
// headless-browser driver uses it to verify the page logic against a real
// server. Run with, for example:
//
//   WEB_E2E_DIR=/tmp/… WEB_E2E_INFO=/tmp/…info.json \
//   WEB_E2E_CONTROL=/tmp/…control.json WEB_E2E_STOP=/tmp/…stop \
//   cargo test --lib e2e_web_server_harness -- --ignored --nocapture
//
// Control commands (one JSON object per file, consumed on read):
//   {"cmd":"forget"}                         forget every paired device
//   {"cmd":"status","lm_status":"…"}         push a monitor-status patch
//   {"cmd":"battery","pct":N}                push a battery patch
//   {"cmd":"sim","phase":"…","choices":[…]}  drive the simulator card state
//   {"cmd":"ui","tournament":"on|off|locked","relay":bool}
//                                          set tournament state / relay warning
//   {"cmd":"code"}                        re-issue the pairing code (codes are
//                                         one-time) and refresh the info file
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn e2e_web_server_harness() {
    let dir = std::env::var("WEB_E2E_DIR").expect("WEB_E2E_DIR");
    let info = std::env::var("WEB_E2E_INFO").expect("WEB_E2E_INFO");
    let control = std::env::var("WEB_E2E_CONTROL").expect("WEB_E2E_CONTROL");
    let stop = std::env::var("WEB_E2E_STOP").expect("WEB_E2E_STOP");
    let clips = std::env::var("WEB_E2E_CLIPS").ok();
    let timeout_secs: u64 = std::env::var("WEB_E2E_TIMEOUT")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(600);
    std::fs::create_dir_all(&dir).unwrap();
    // The harness data dir is this test's own temp folder: remove it when the
    // test ends, success or failure alike.
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let _ = std::fs::remove_file(&stop);

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(std::path::PathBuf::from(&dir), tx).with_headless(true);
    // The harness seeds shots and reloads the store; the fresh-start default
    // (off) would keep the list empty.
    ctx.update_settings(|s| s.video.auto_load_shot_history = true);
    let runtime = WebRuntime::new(std::path::Path::new(&dir));
    runtime.set_section_open(true);
    let videos = video::VideoService::new(ctx.clone());
    let mut app = server::App::new(ctx.clone(), runtime.clone(), videos.clone());
    app.bind_ip = Some(IpAddr::from([127, 0, 0, 1]));
    app.header_timeout = Duration::from_secs(5);
    let server = server::start(std::sync::Arc::new(app), 0).expect("e2e server starts");
    let port = server.port;

    // Seed sample shots carrying real clips.
    let shots_dir = ctx.shots_dir();
    let mut sources: Vec<std::path::PathBuf> = Vec::new();
    if let Some(clips_dir) = &clips {
        let mut entries: Vec<_> = std::fs::read_dir(clips_dir)
            .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).collect())
            .unwrap_or_default();
        entries.sort();
        sources = entries
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "mp4"))
            .collect();
    }
    if sources.is_empty() {
        for i in 0..2 {
            if let Some(clip) = crate::video::clip_tests::sample_clip(
                std::path::Path::new(&dir),
                &format!("e2e-{i}"),
                "320x240",
                30,
                15,
            ) {
                sources.push(clip);
            }
        }
    }
    let mut shot_ids = Vec::new();
    for (i, source) in sources.iter().enumerate() {
        let mut stored = StoredShot::new(
            format!("shot-e2e-{}", i + 1),
            std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i as u64),
            shot_record(i as i32 + 1),
        );
        let _ = shot_store::attach_shot_video(&shots_dir, &mut stored, 15, source, Some(1));
        // The first shot gets both angles for the quick-angle-change test;
        // with a second source in the clips dir the two angles differ.
        if i == 0 {
            let second = sources.get(1).unwrap_or(source);
            let _ = shot_store::attach_shot_video(&shots_dir, &mut stored, 15, second, Some(2));
        }
        shot_store::save_shot(&shots_dir, &stored).unwrap();
        shot_ids.push(stored.id.clone());
    }
    ctx.load_shot_store();

    // Write the connection info; the code is a secret, so the file is 0600.
    let code = runtime.pairing_code_for_section().expect("pairing code");
    let json = serde_json::json!({ "port": port, "code": code, "dir": dir, "shots": shot_ids });
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&info).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        file.write_all(json.to_string().as_bytes()).unwrap();
    }
    eprintln!("E2E ready: port {port} code {code} shots {}", shot_ids.len());

    // Command loop.
    let start = Instant::now();
    while start.elapsed().as_secs() < timeout_secs {
        if std::path::Path::new(&stop).exists() {
            break;
        }
        if let Ok(text) = std::fs::read_to_string(&control) {
            if !text.trim().is_empty() {
                let _ = std::fs::remove_file(&control);
                if let Ok(cmd) = serde_json::from_str::<serde_json::Value>(&text) {
                    match cmd.get("cmd").and_then(|c| c.as_str()) {
                        Some("forget") => {
                            let n = runtime.forget_all();
                            eprintln!("E2E forget_all ({n})");
                        }
                        Some("status") => {
                            let s = cmd
                                .get("lm_status")
                                .and_then(|s| s.as_str())
                                .unwrap_or("");
                            ctx.set_lm_status(s);
                        }
                        Some("battery") => {
                            let b = cmd.get("pct").and_then(|b| b.as_u64()).unwrap_or(0) as u8;
                            ctx.set_lm_battery(b);
                        }
                        Some("link") => {
                            // The page's Connect/Disconnect rules read the
                            // link state; the harness plays all three.
                            let state = match cmd
                                .get("state")
                                .and_then(|s| s.as_str())
                                .unwrap_or("disconnected")
                            {
                                "connecting" => MonitorLinkState::Connecting,
                                "connected" => MonitorLinkState::Connected,
                                _ => MonitorLinkState::Disconnected,
                            };
                            ctx.update_ui(|ui| ui.monitor_link = Some(state));
                            eprintln!("E2E link {state:?}");
                        }
                        Some("sim") => {
                            let phase = cmd.get("phase").and_then(|p| p.as_str()).unwrap_or("idle");
                            let labels: Vec<String> = cmd
                                .get("choices")
                                .and_then(|c| c.as_array())
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|v| v.as_str())
                                        .map(String::from)
                                        .collect()
                                })
                                .unwrap_or_default();
                            ctx.update_ui(|ui| {
                                ui.simulator_link.phase = match phase {
                                    "choosing" => SimulatorPhase::Choosing,
                                    "connected" => SimulatorPhase::Connected,
                                    "looking" => SimulatorPhase::Looking,
                                    "connecting" => SimulatorPhase::Connecting,
                                    _ => SimulatorPhase::Idle,
                                };
                                ui.simulator_choices = labels
                                    .iter()
                                    .map(|label| SimulatorTarget {
                                        simulator: FoundSimulator::GsPro,
                                        label: label.clone(),
                                        addr: "127.0.0.1".into(),
                                        port: 921,
                                    })
                                    .collect();
                            });
                        }
                        Some("code") => {
                            // Codes are one-time; a fresh browser needs a new one.
                            if let Some(code) = runtime.pairing_code_for_section() {
                                if let Ok(text) = std::fs::read_to_string(&info) {
                                    if let Ok(mut value) =
                                        serde_json::from_str::<serde_json::Value>(&text)
                                    {
                                        value["code"] = serde_json::Value::String(code.clone());
                                        let _ = std::fs::write(&info, value.to_string());
                                        eprintln!("E2E new code {code}");
                                    }
                                }
                            }
                        }
                        Some("lastshot") => {
                            // A new shot that keeps the previous one's video
                            // states: the page must re-bind its buttons.
                            // "source" picks which stored shot to copy (the
                            // default is the newest), so a run can also seed a
                            // last shot whose videos are all present.
                            let id = cmd
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("shot-new-9")
                                .to_string();
                            let source = cmd
                                .get("source")
                                .and_then(|v| v.as_str())
                                .map(str::to_string);
                            let zero = cmd
                                .get("zero_metrics")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            ctx.update_ui(|ui| {
                                let copy = match &source {
                                    Some(want) => ui
                                        .shot_store
                                        .iter()
                                        .find(|shot| shot.id == *want)
                                        .cloned(),
                                    None => ui.shot_store.first().cloned(),
                                };
                                // An emptied store (a clearshots run): a fresh
                                // sample shot without videos, so the page's
                                // first shot arrives after the empty state.
                                let mut copy = match copy {
                                    Some(copy) => copy,
                                    None => StoredShot::new(
                                        id.clone(),
                                        std::time::SystemTime::now(),
                                        shot_record(1),
                                    ),
                                };
                                copy.id = id.clone();
                                if zero {
                                    copy.shot.club_speed = 0.0;
                                    copy.shot.spin_rate = 0.0;
                                    copy.shot.back_spin = 0.0;
                                    copy.shot.side_spin = 0.0;
                                }
                                let mut list = (*ui.shot_store).clone();
                                list.insert(0, copy);
                                ui.shot_store = std::sync::Arc::new(list);
                            });
                            eprintln!("E2E lastshot {id}");
                        }
                        Some("clearshots") => {
                            // Empty the lists so the page can show its empty
                            // state; the next lastshot then arrives as the
                            // first shot (the empty paragraph's test).
                            ctx.update_ui(|ui| {
                                std::sync::Arc::make_mut(&mut ui.shot_store).clear();
                                ui.live_store = None;
                            });
                            eprintln!("E2E clearshots");
                        }
                        Some("refuse") => {
                            let n = cmd.get("n").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                            runtime.refuse_next(n);
                        }
                        Some("ui") => {
                            if let Some(relay) = cmd.get("relay").and_then(|v| v.as_bool()) {
                                ctx.update_ui(|ui| ui.relay_unverified = relay);
                            }
                            match cmd.get("tournament").and_then(|v| v.as_str()) {
                                Some("on") => ctx.update_ui(|ui| ui.tournament = Tournament::On),
                                Some("locked") => ctx.update_ui(|ui| ui.tournament = Tournament::Locked),
                                Some("off") => ctx.update_ui(|ui| ui.tournament = Tournament::Off),
                                _ => {}
                            }
                        }
                        other => eprintln!("E2E unknown cmd {other:?}"),
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    server.shutdown.send(true).ok();
    server.task.abort();
    videos.shutdown();
    let _ = std::fs::remove_file(&info);
    eprintln!("E2E stopped");
}
