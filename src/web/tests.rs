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
use serde_json::Value;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc::UnboundedReceiver;

/// Poll a video URL until the background worker has it ready (not 503).
async fn wait_video_ready(client: &reqwest::Client, cookie: &str, url: &str) -> reqwest::Response {
    for _ in 0..400 {
        let response = client.get(url).header(COOKIE, cookie).send().await.unwrap();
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

async fn start_harness(tag: &str, header_timeout: Duration) -> Harness {
    let (ctx, rx, guard) = context(tag);
    harness_from(ctx, rx, guard, header_timeout).await
}

/// The harness with the listener already started in a given connection
/// choice: the transitions a running listener must survive without a restart.
async fn start_harness_in_mode(tag: &str, tls: crate::settings::WebTlsMode) -> Harness {
    let (ctx, rx, guard) = context(tag);
    ctx.update_settings(|s| s.web.tls = tls);
    harness_from(ctx, rx, guard, Duration::from_secs(5)).await
}

async fn harness_from(
    ctx: SharedContext,
    rx: UnboundedReceiver<BackendCommand>,
    guard: crate::testdirs::TempDirGuard,
    header_timeout: Duration,
) -> Harness {
    harness_tuned(ctx, rx, guard, header_timeout, |_| {}).await
}

/// The harness with the app's test knobs set before the listener starts.
async fn harness_tuned(
    ctx: SharedContext,
    rx: UnboundedReceiver<BackendCommand>,
    guard: crate::testdirs::TempDirGuard,
    header_timeout: Duration,
    tune: impl FnOnce(&mut server::App),
) -> Harness {
    let dir = guard.path().to_path_buf();
    let runtime = WebRuntime::new(&dir);
    runtime.set_section_open(true);
    let videos = video::VideoService::new(ctx.clone());
    let mut app = server::App::new(ctx.clone(), runtime.clone(), videos.clone());
    app.bind_ip = Some(IpAddr::from([127, 0, 0, 1]));
    app.header_timeout = header_timeout;
    tune(&mut app);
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
    let wrong = if code == "00000000" {
        "11111111"
    } else {
        "00000000"
    };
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
    assert_eq!(
        wrong_type.status(),
        reqwest::StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// Whole-number writes land as integers (the document stores u32/i32), the
/// reset round trip returns to the default, the ball-color row goes through
/// the picker's own function, and the Last Shot areas refuse a second copy
/// of one area with the reason.
#[tokio::test]
async fn number_writes_land_and_side_effects_go_through_the_same_functions() {
    let harness = start_harness("num-write", Duration::from_secs(5)).await;
    let cookie = pair(&harness).await;
    let base = harness.base.clone();
    let post = move |payload: serde_json::Value| {
        client()
            .post(format!("{base}/api/action"))
            .header(COOKIE, &cookie)
            .header(ORIGIN, &base)
            .json(&payload)
    };
    let before = harness.ctx.get_settings().putting.native_putting.hsv_min;
    assert_eq!(
        post(serde_json::json!({
            "action": "setSetting", "id": "popupLinger", "value": { "number": 10.0 }
        }))
        .send()
        .await
        .unwrap()
        .status(),
        200
    );
    assert_eq!(harness.ctx.get_settings().video.popup_linger_secs, 10);
    assert_eq!(
        post(serde_json::json!({
            "action": "setSetting", "id": "popupLinger", "value": { "number": 3.0 }
        }))
        .send()
        .await
        .unwrap()
        .status(),
        200
    );
    assert_eq!(harness.ctx.get_settings().video.popup_linger_secs, 3);
    assert_eq!(
        post(serde_json::json!({
            "action": "setSetting", "id": "nativeColorPreset", "value": { "text": "red" }
        }))
        .send()
        .await
        .unwrap()
        .status(),
        200
    );
    let putting = &harness.ctx.get_settings().putting.native_putting;
    assert_eq!(putting.color_preset, "red");
    assert_ne!(putting.hsv_min, before, "the picker's values moved too");
    assert_eq!(
        post(serde_json::json!({
            "action": "setSetting", "id": "lastShotPlace1", "value": { "text": "Values" }
        }))
        .send()
        .await
        .unwrap()
        .status(),
        409
    );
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
    assert_eq!(
        post(serde_json::json!({ "action": "simulatorConnect" }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert!(matches!(
        harness.rx.try_recv(),
        Ok(BackendCommand::ConnectGsPro)
    ));
    assert_eq!(
        post(serde_json::json!({ "action": "simulatorCancel" }))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        post(serde_json::json!({ "action": "simulatorDisconnect" }))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );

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
            owner_pid: 0,
        }];
    });
    assert_eq!(
        post(serde_json::json!({ "action": "simulatorChoose", "index": 9 }))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        post(serde_json::json!({ "action": "simulatorChoose", "index": 0 }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert!(matches!(
        harness.rx.try_recv(),
        Ok(BackendCommand::CancelSimulatorChoice | BackendCommand::ChooseSimulator(_))
    ));

    harness.ctx.update_ui(|ui| {
        ui.simulator_link.phase = SimulatorPhase::Connected;
    });
    assert_eq!(
        post(serde_json::json!({ "action": "simulatorDisconnect" }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert!(matches!(
        harness.rx.try_recv(),
        Ok(BackendCommand::DisconnectGsPro)
    ));

    // Launch monitor: the generic buttons go through the backend command path.
    for (action, expected) in [
        ("monitorConnect", MonitorCommand::Connect),
        ("monitorDisconnect", MonitorCommand::Disconnect),
        (
            "monitorArm",
            MonitorCommand::Arm(crate::launch_monitor::ArmIntent::User),
        ),
        ("monitorDisarm", MonitorCommand::Disarm),
    ] {
        assert_eq!(
            post(serde_json::json!({ "action": action }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        let command = harness.rx.try_recv().unwrap();
        assert!(
            matches!(command, BackendCommand::Monitor(ref cmd) if format!("{cmd:?}") == format!("{expected:?}")),
            "{command:?}"
        );
    }

    // Settings go through the table: one write by id, validated by the row.
    assert_eq!(
        post(serde_json::json!({ "action": "setSetting", "id": "nope", "value": { "text": "x" } }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    // Custom is on the page now, with its address and port rows behind HTTPS.
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "simulator", "value": { "text": "Custom" } })).send().await.unwrap().status(), 200);
    assert_eq!(
        harness.ctx.get_settings().open_connect.simulator,
        Simulator::Custom
    );
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "simulator", "value": { "text": "Neon" } })).send().await.unwrap().status(), 400);
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "simulator", "value": { "text": "GsPro" } })).send().await.unwrap().status(), 200);
    assert_eq!(
        harness.ctx.get_settings().open_connect.simulator,
        Simulator::GsPro
    );
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "autoConnect", "value": { "bool": false } })).send().await.unwrap().status(), 200);
    assert!(!harness.ctx.get_settings().open_connect.auto_connect);
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "tournamentMode", "value": { "bool": false } })).send().await.unwrap().status(), 200);
    assert!(!harness.ctx.get_settings().open_connect.tournament_mode);
    // A switch is not a choice and a choice is not a number.
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "autoConnect", "value": { "text": "yes" } })).send().await.unwrap().status(), 400);

    // Rows follow their driver and their condition.
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "mlm2proBall", "value": { "text": "Nope" } })).send().await.unwrap().status(), 400);
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "mlm2proBall", "value": { "text": "ProV1" } })).send().await.unwrap().status(), 200);
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "sgoSpin", "value": { "text": "Measured" } })).send().await.unwrap().status(), 409);
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "mlm2proTracking", "value": { "text": "Outdoor" } })).send().await.unwrap().status(), 409);
    harness.ctx.update_settings(|s| {
        s.monitors.mlm2pro.connection_mode =
            crate::launch_monitor::mlm2pro::ConnectionMode::NativeWifi;
    });
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "mlm2proTracking", "value": { "text": "Outdoor" } })).send().await.unwrap().status(), 200);
    assert_eq!(
        harness
            .ctx
            .get_settings()
            .monitors
            .mlm2pro
            .native_wifi
            .algo_mode,
        1
    );
    // The Rapsodo Model row: the app's own list, stored under its own name.
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "rapsodoModel", "value": { "text": "Nope" } })).send().await.unwrap().status(), 400);
    assert_eq!(post(serde_json::json!({ "action": "setSetting", "id": "rapsodoModel", "value": { "text": "Mlm2xPro" } })).send().await.unwrap().status(), 200);
    assert_eq!(
        harness.ctx.get_settings().monitors.rapsodo_model,
        crate::settings::RapsodoModel::Mlm2xPro
    );
    assert_eq!(
        post(serde_json::json!({ "action": "notAnAction" }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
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
        .json(&serde_json::json!({ "action": "setSetting", "id": "autoConnect", "value": { "bool": false } }))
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
        vec![(
            "/OpenConnect/AutoConnect".to_string(),
            serde_json::json!(false)
        )]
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
    let settings = super::dto::settings_snapshot(&harness.ctx, false);
    let ball = settings
        .sections
        .iter()
        .flat_map(|section| &section.fields)
        .find(|field| field.id == "mlm2proBall")
        .expect("ball field");
    assert_eq!(
        ball.value,
        Some(super::dto::FieldValue::Text("Range".into()))
    );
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
    // The Model row comes from the app's own list — on the settings model,
    // which the page loads on its own.
    let model_settings = super::dto::settings_snapshot(&ctx, false);
    let model = model_settings
        .sections
        .iter()
        .flat_map(|section| &section.fields)
        .find(|field| field.id == "rapsodoModel")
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
        s.monitors.mlm2pro.bluetooth_device_name = "MLM2-SERIAL-SECRET".into();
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
        ui.monitor_link = Some(MonitorLinkState::Connecting);
        ui.simulator_link = SimulatorLink {
            phase: SimulatorPhase::Connected,
            label: "GSPro".into(),
        };
        ui.simulator_choices = vec![SimulatorTarget {
            simulator: FoundSimulator::GsPro,
            label: "GSPro".into(),
            addr: "192.0.2.55".into(),
            port: 921,
            owner_pid: 0,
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
    // The settings model on its own keeps the same promise: over plain HTTP
    // the HTTPS-only rows carry no value, and nothing excluded is a row.
    let settings_text = serde_json::to_string(&super::dto::settings_snapshot(&ctx, false)).unwrap();
    for secret in [
        "WIFI-SSID-SECRET",
        "WIFI-PASS-SECRET",
        "TOKEN-SECRET",
        "SERIAL-SECRET",
        "COMM-SECRET",
        "EXCHANGE-SECRET",
        "SESSION-A-SECRET",
        "SESSION-B-SECRET",
    ] {
        assert!(
            !settings_text.contains(secret),
            "settings model leaked {secret}: {settings_text}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn the_appearance_table_carries_every_theme_at_every_level() {
    let (ctx, _rx, _guard) = context("appearance");
    let settings = ctx.get_settings();
    let appearance = super::dto::appearance_dto(&settings);
    use crate::settings::AppTheme;
    use crate::ui::theme::{ContrastLevel, Palette};
    // The computer's own look, exactly as the settings carry it.
    let app = &settings.application_settings;
    assert_eq!(appearance.pc.theme, app.theme.name());
    assert_eq!(appearance.pc.dark, app.dark_theme);
    assert_eq!(appearance.pc.level, app.contrast_level.name());
    // The six levels, in the order every palette set carries them.
    let levels: Vec<&str> = appearance.levels.iter().map(|l| l.id).collect();
    assert_eq!(
        levels,
        ContrastLevel::ALL
            .iter()
            .map(|l| l.name())
            .collect::<Vec<_>>()
    );
    // Every built-in theme, dark and light, at every level: the very
    // palettes the desktop paints for the same choice.
    assert_eq!(appearance.builtin.len(), AppTheme::ALL.len());
    for (theme, entry) in AppTheme::ALL.iter().zip(&appearance.builtin) {
        assert_eq!(entry.id, theme.name());
        assert_eq!(entry.label, theme.name());
        assert_eq!(entry.dark.len(), ContrastLevel::ALL.len());
        assert_eq!(entry.light.len(), ContrastLevel::ALL.len());
        for (level, (dark, light)) in ContrastLevel::ALL
            .iter()
            .zip(entry.dark.iter().zip(&entry.light))
        {
            assert_eq!(
                *dark,
                super::dto::palette_dto(&Palette::new(*theme, true, *level)),
                "{:?} dark at {level:?}",
                theme
            );
            assert_eq!(
                *light,
                super::dto::palette_dto(&Palette::new(*theme, false, *level)),
                "{:?} light at {level:?}",
                theme
            );
        }
    }
    // Every custom slot, by its own name, at every level — and the lifted
    // state colours ride along: they differ from the raw ones at every
    // level but Standard.
    assert_eq!(appearance.custom.len(), 3);
    for (slot, entry) in appearance.custom.iter().enumerate() {
        let stored = app.custom_theme(slot).unwrap();
        let colors = stored.base_colors();
        let theme = [AppTheme::Custom1, AppTheme::Custom2, AppTheme::Custom3][slot];
        assert_eq!(entry.id, theme.name());
        assert_eq!(entry.label, app.theme_display_name(theme));
        assert_eq!(entry.dark, colors.dark());
        for (level, palette) in ContrastLevel::ALL.iter().zip(&entry.levels) {
            assert_eq!(
                *palette,
                super::dto::palette_dto(&Palette::from_custom(&colors, *level)),
                "custom {slot} at {level:?}"
            );
        }
    }
    let standard = appearance.custom[0].levels[2].clone();
    let strong = appearance.custom[0].levels[4].clone();
    assert!(
        strong.good_text != standard.good_text
            || strong.warning_text != standard.warning_text
            || strong.error_text != standard.error_text,
        "the Strong level never lifts a state colour"
    );
    assert_eq!(strong.good, standard.good, "the fills never move");
}

/// The page's resolution rule, mirrored here so the automated tests pin the
/// contract [`assets/app.js`] `resolveLook` implements (and the headless
/// browser run checks the page against the same outcomes):
/// - a stored theme the read model does not carry falls back to the
///   computer's own theme;
/// - a stored level the read model does not carry falls back to Auto;
/// - Auto is Enhanced when the device reports (prefers-contrast: more),
///   and otherwise the computer's own level; a picked level ignores both.
fn mirrored_resolve(
    appearance: &super::dto::AppearanceDto,
    theme: &str,
    dark: &str,
    level: &str,
    prefers_more: bool,
) -> Option<(super::dto::PaletteDto, bool, String)> {
    let pc = &appearance.pc;
    let mut builtin = appearance.builtin.iter().find(|t| t.id == theme);
    let mut custom = appearance.custom.iter().find(|t| t.id == theme);
    let picked = theme != "pc" && (builtin.is_some() || custom.is_some());
    if !picked {
        builtin = appearance.builtin.iter().find(|t| t.id == pc.theme);
        custom = appearance.custom.iter().find(|t| t.id == pc.theme);
    }
    let mut level = level;
    if level != "auto" && !appearance.levels.iter().any(|l| l.id == level) {
        level = "auto";
    }
    if level == "auto" {
        level = if prefers_more { "Enhanced" } else { pc.level };
    }
    let index = appearance.levels.iter().position(|l| l.id == level)?;
    let dark = if let Some(custom) = custom {
        custom.dark
    } else if picked {
        dark != "light"
    } else {
        pc.dark
    };
    let palette = if let Some(custom) = custom {
        custom.levels[index].clone()
    } else if dark {
        builtin?.dark[index].clone()
    } else {
        builtin?.light[index].clone()
    };
    Some((palette, dark, level.to_string()))
}

#[tokio::test]
async fn the_device_look_falls_back_and_auto_follows_the_device() {
    let (ctx, _rx, _guard) = context("device-look");
    let settings = ctx.get_settings();
    let appearance = super::dto::appearance_dto(&settings);
    use crate::settings::AppTheme;
    use crate::ui::theme::{ContrastLevel, Palette};
    // The fresh device: "Same as PC" at Auto paints the computer's look.
    let (palette, dark, level) =
        mirrored_resolve(&appearance, "pc", "dark", "auto", false).unwrap();
    assert_eq!(level, "Standard");
    assert!(dark);
    assert_eq!(
        palette,
        super::dto::palette_dto(&Palette::new(
            AppTheme::Default,
            true,
            ContrastLevel::Standard
        ))
    );
    // Auto on a device that reports prefers-contrast: more: Enhanced.
    let (_, _, level) = mirrored_resolve(&appearance, "pc", "dark", "auto", true).unwrap();
    assert_eq!(level, "Enhanced");
    // A picked level ignores the preference and the computer both.
    let (palette, dark, level) =
        mirrored_resolve(&appearance, "Fairway", "light", "High", true).unwrap();
    assert_eq!(level, "High");
    assert!(!dark);
    assert_eq!(
        palette,
        super::dto::palette_dto(&Palette::new(AppTheme::Fairway, false, ContrastLevel::High))
    );
    // The built-in theme's own dark or light choice.
    let (palette, dark, _) =
        mirrored_resolve(&appearance, "Fairway", "light", "Standard", false).unwrap();
    assert!(!dark);
    assert_eq!(
        palette,
        super::dto::palette_dto(&Palette::new(
            AppTheme::Fairway,
            false,
            ContrastLevel::Standard
        ))
    );
    // A stored choice that no longer exists falls back to Same as PC: the
    // computer's theme and the computer's dark mode, at the level the
    // device picked.
    let (palette, dark, level) =
        mirrored_resolve(&appearance, "Nordic", "light", "Strong", false).unwrap();
    assert_eq!(level, "Strong");
    assert!(dark);
    assert_eq!(
        palette,
        super::dto::palette_dto(&Palette::new(
            AppTheme::Default,
            true,
            ContrastLevel::Strong
        ))
    );
    // A level the read model no longer carries falls back to Auto.
    let (_, _, level) = mirrored_resolve(&appearance, "pc", "dark", "Ultra", false).unwrap();
    assert_eq!(level, "Standard");
    // A custom slot, by its name, at any level.
    let (palette, _, level) =
        mirrored_resolve(&appearance, "Custom1", "dark", "Softer", false).unwrap();
    assert_eq!(level, "Softer");
    let colors = settings
        .application_settings
        .custom_theme(0)
        .unwrap()
        .base_colors();
    assert_eq!(
        palette,
        super::dto::palette_dto(&Palette::from_custom(&colors, ContrastLevel::Softer))
    );
}

#[tokio::test]
async fn the_device_look_never_writes_the_computers_settings() {
    let (ctx, _rx, _guard) = context("device-look-write");
    let before = serde_json::to_value(ctx.get_settings()).unwrap();
    // Building the read model — the appearance table and the settings model
    // beside it — moves nothing: the device's look is a read, never a write.
    let _snapshot = super::dto::snapshot(&ctx);
    let model = super::dto::settings_snapshot(&ctx, true);
    let after = serde_json::to_value(ctx.get_settings()).unwrap();
    assert_eq!(after, before, "the read model changed the settings");
    // The settings model carries no appearance data: the device block is
    // not a row of it, so there is no path from the page to a PC theme
    // write through it.
    let text = serde_json::to_string(&model).unwrap();
    assert!(!text.contains("appearance"));
    assert!(!text.contains("\"ac\""));
}

/// The read model's test-shot flag: the page hides its test-shot button
/// altogether while Tournament Mode (on or locked) or a Pureplay simulator
/// refuses test shots, and offers it again the moment either lets go. The
/// server's own refusals stay whatever the page shows.
#[test]
fn the_test_shot_button_is_offered_only_when_test_shots_are_allowed() {
    let (ctx, _rx, _guard) = context("test-shot-flag");
    let allowed = || {
        serde_json::to_value(super::dto::snapshot(&ctx))
            .unwrap()
            .get("test_shot_allowed")
            .and_then(serde_json::Value::as_bool)
            .expect("the read model carries the flag")
    };
    // Tournament Mode is on by default (also after updating), so the button
    // starts hidden and comes back with the round.
    assert!(
        !allowed(),
        "on by default: Tournament Mode hides the button"
    );
    ctx.update_ui(|ui| ui.tournament = Tournament::Off);
    assert!(allowed(), "off: the button is offered");
    ctx.update_ui(|ui| ui.tournament = Tournament::On);
    assert!(!allowed(), "Tournament Mode on hides the button");
    ctx.update_ui(|ui| ui.tournament = Tournament::Locked);
    assert!(!allowed(), "a locked round hides it too");
    ctx.update_ui(|ui| ui.tournament = Tournament::Off);
    assert!(allowed(), "back when the round is over");
    // Pureplay refuses test shots whatever Tournament Mode says: the active
    // choice is the Pureplay simulator on port 921.
    ctx.update_ui(|ui| {
        let mut settings = (*ui.settings).clone();
        settings.open_connect.simulator = crate::settings::Simulator::PureplayOpenConnect;
        ui.settings = std::sync::Arc::new(settings);
    });
    assert!(!allowed(), "a Pureplay simulator hides it");
    ctx.update_ui(|ui| {
        let mut settings = (*ui.settings).clone();
        settings.open_connect.simulator = crate::settings::Simulator::Auto;
        ui.settings = std::sync::Arc::new(settings);
    });
    assert!(allowed(), "back when Pureplay is not the choice");
}

#[tokio::test]
async fn the_appearance_table_never_rides_a_shot_patch() {
    let (ctx, _rx, _guard) = context("appearance-patch");
    let base = super::dto::snapshot(&ctx);
    // A shot-like change: the patch carries it, and not the table.
    let mut next = base.clone();
    next.monitor.battery = "42%".into();
    let patch = super::server::json_patch(&base, &next);
    assert!(patch.get("monitor").is_some());
    assert!(
        patch.get("appearance").is_none(),
        "a shot patch must not carry the table: {patch}"
    );
    // A custom slot renamed or recoloured: the table really moves.
    let mut renamed = base.clone();
    renamed.appearance.custom[0].label = "Sunrise".into();
    let patch = super::server::json_patch(&base, &renamed);
    assert!(patch.get("appearance").is_some());
    // The size stays reasonable: the whole table is one snapshot's burden
    // when a device connects, never every patch's.
    let table = serde_json::to_string(&base.appearance).unwrap();
    eprintln!(
        "appearance table: {} bytes; snapshot: {} bytes",
        table.len(),
        serde_json::to_string(&base).unwrap().len()
    );
    assert!(
        table.len() < 56 * 1024,
        "the appearance table grew to {} bytes",
        table.len()
    );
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
    shot_store::attach_shot_video(
        &harness.ctx.shots_dir(),
        &mut stored,
        10,
        &clip,
        Some(1),
        None,
    )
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
    // Safari asks a small range first and then the whole file: both 206.
    let small = client
        .get(&url)
        .header(COOKIE, &cookie)
        .header(hyper::header::RANGE, "bytes=0-1")
        .send()
        .await
        .unwrap();
    assert_eq!(small.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(small.bytes().await.unwrap().len(), 2);
    let whole = client
        .get(&url)
        .header(COOKIE, &cookie)
        .header(hyper::header::RANGE, format!("bytes=0-{}", total - 1))
        .send()
        .await
        .unwrap();
    assert_eq!(whole.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(whole.bytes().await.unwrap().len(), total);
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
    assert!(matches!(
        service.prepare("..", 1, false).await,
        video::Clip::Failed(_)
    ));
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
    shot_store::attach_shot_video(
        &harness.ctx.shots_dir(),
        &mut stored,
        10,
        &empty,
        Some(1),
        None,
    )
    .unwrap()
    .expect("attached");
    harness.ctx.load_shot_store();
    assert!(
        matches!(
            harness.videos.prepare("shot-incomplete", 1, false).await,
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
            harness.videos.prepare("shot-gone", 1, false).await,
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
    shot_store::attach_shot_video(
        &harness.ctx.shots_dir(),
        &mut partial,
        10,
        &junk,
        Some(1),
        None,
    )
    .unwrap()
    .expect("attached");
    harness.ctx.load_shot_store();
    let mut saw_preparing = false;
    for _ in 0..200 {
        match harness.videos.prepare("shot-partial", 1, false).await {
            video::Clip::Ready(_, _) => panic!("a corrupt non-zero clip must never be Ready"),
            video::Clip::Failed(_) => break,
            video::Clip::Preparing => {
                saw_preparing = true;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }
    // A machine without ffmpeg fails the conversion at once — the clip is
    // never Ready either way; with one, the conversion runs and Preparing
    // shows before the failure.
    assert!(
        saw_preparing || crate::video::find_ffmpeg_for_host().is_none(),
        "the corrupt clip should have gone through Preparing"
    );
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
    shot_store::attach_shot_video(
        &harness.ctx.shots_dir(),
        &mut stored,
        15,
        &clip,
        Some(1),
        None,
    )
    .unwrap()
    .expect("clip attached");
    harness.ctx.load_shot_store();
    // Force every conversion to run out of time, and keep the first-request
    // wait shorter than anything: this test pins the queued-then-timed-out
    // shape, not the first-request answer.
    harness.videos.set_convert_timeout(Duration::from_millis(1));
    harness.videos.set_first_answer(Duration::from_millis(1));

    // First attempt: queued, then the worker times out.
    let _ = harness.videos.prepare("shot-retry", 1, false).await;
    let mut timed_out = false;
    for _ in 0..200 {
        if let video::Clip::Failed(message) = harness.videos.prepare("shot-retry", 1, false).await {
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
            harness.videos.retry("shot-retry", 1, false).await,
            video::Clip::Preparing
        ),
        "the first retry must re-queue the conversion"
    );
    // Let that conversion time out again so the second retry is refused.
    for _ in 0..200 {
        if matches!(
            harness.videos.prepare("shot-retry", 1, false).await,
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
            harness.videos.retry("shot-retry", 1, false).await,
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

/// The first request answers a clip that needs no re-encode: an hvc1 +
/// faststart recording is Ready at once — no 503 round trip — and a clip
/// that needs a real conversion answers Preparing as soon as the worker
/// announces it, never holding the device for the conversion.
#[tokio::test]
async fn the_first_request_answers_a_clip_that_needs_no_re_encode() {
    let harness = start_harness("first-answer", Duration::from_secs(10)).await;
    let Some(exe) = crate::video::find_ffmpeg_for_host() else {
        eprintln!("skipped: no ffmpeg");
        return;
    };
    // An hvc1 + faststart recording, the shape the app's own clips have.
    let swing = harness.dir.join("swing.mp4");
    let encoded = std::process::Command::new(&exe)
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=15:duration=1")
        .args([
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p",
            "-tag:v",
            "hvc1",
            "-movflags",
            "+faststart",
        ])
        .arg(&swing)
        .status();
    if !matches!(encoded, Ok(status) if status.success()) {
        eprintln!("skipped: no libx265");
        return;
    }
    let mut stored = StoredShot::new(
        "shot-first-answer".into(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        shot_record(1),
    );
    shot_store::attach_shot_video(
        &harness.ctx.shots_dir(),
        &mut stored,
        10,
        &swing,
        Some(1),
        None,
    )
    .unwrap()
    .expect("clip attached");
    harness.ctx.load_shot_store();

    // The first request, on a device that asked for HEVC: Ready at once.
    match harness.videos.prepare("shot-first-answer", 1, true).await {
        video::Clip::Ready(_, video::Codec::Hvc1) => {}
        video::Clip::Preparing => {
            panic!("an as-is clip must be answered on the first request")
        }
        other => panic!("unexpected: {other:?}"),
    }
    // A second request is served from the memo, still at once.
    assert!(matches!(
        harness.videos.prepare("shot-first-answer", 1, true).await,
        video::Clip::Ready(_, video::Codec::Hvc1)
    ));

    // A real conversion does not hold the request: with the bound lowered
    // below the probe's own duration, the first request answers Preparing.
    let mut convert = StoredShot::new(
        "shot-convert".into(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        shot_record(2),
    );
    shot_store::attach_shot_video(
        &harness.ctx.shots_dir(),
        &mut convert,
        10,
        &swing,
        Some(1),
        None,
    )
    .unwrap()
    .expect("clip attached");
    harness.ctx.load_shot_store();
    harness.videos.set_first_answer(Duration::from_millis(1));
    assert!(
        matches!(
            harness.videos.prepare("shot-convert", 1, false).await,
            video::Clip::Preparing
        ),
        "a conversion must not hold the first request"
    );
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
    assert_eq!(
        app.snapshots_built(),
        1,
        "no rebuild while state is unchanged"
    );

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

/// The three status bars say the one table's words and carry its colour on
/// the phone, exactly as the desktop banners do: the snapshot's words and
/// tones are the shared table's, never a re-guess from driver text.
#[test]
fn the_three_status_bars_carry_the_shared_table_s_words_and_tones() {
    let (ctx, _rx, _guard) = context("bars");
    let dir = _guard.path().to_path_buf();
    ctx.update_ui(|ui| {
        ui.monitor_link = Some(MonitorLinkState::Connecting);
        ui.simulator_link = SimulatorLink {
            phase: SimulatorPhase::Looking,
            label: String::new(),
        };
        ui.putting_bar = crate::status::PuttingBar::Ready;
    });
    // Enable Webcam Putting off: the bar says so, never an empty bar.
    let json = serde_json::to_value(super::dto::snapshot(&ctx)).unwrap();
    assert_eq!(json["putting"]["status"], "PUTTING OFF");
    assert_eq!(json["putting"]["tone"], "idle");
    ctx.update_settings(|s| s.putting.putting_enabled = true);
    let json = serde_json::to_value(super::dto::snapshot(&ctx)).unwrap();
    assert_eq!(json["monitor"]["status"], "CONNECTING");
    assert_eq!(json["monitor"]["tone"], "idle");
    assert_eq!(json["simulator"]["status"], "LOOKING");
    assert_eq!(json["simulator"]["tone"], "idle");
    assert_eq!(json["putting"]["status"], "CONNECTED, READY");
    assert_eq!(json["putting"]["tone"], "good");
    // The same words the desktop banners take from the same table.
    assert_eq!(
        json["monitor"]["status"],
        crate::status::MonitorBar::from(Some(MonitorLinkState::Connecting), false, false).phrase()
    );
    assert_eq!(
        json["simulator"]["status"],
        crate::status::SimulatorBar::from(SimulatorPhase::Looking).phrase()
    );
    assert_eq!(
        json["putting"]["status"],
        crate::status::PuttingBar::Ready.phrase()
    );
    // A link still connecting never reads as lost, and armed reads armed
    // only while it is armed.
    ctx.update_ui(|ui| ui.monitor_link = Some(MonitorLinkState::Connected));
    let json = serde_json::to_value(super::dto::snapshot(&ctx)).unwrap();
    assert_eq!(json["monitor"]["status"], "CONNECTED");
    assert_ne!(json["monitor"]["status"], "NOT CONNECTED");
    // An ARM the unit never confirmed reads as the restart warning on the
    // phone too — the same words and tone the desktop banner paints, from
    // the same table.
    ctx.update_ui(|ui| ui.arm_unconfirmed = true);
    let json = serde_json::to_value(super::dto::snapshot(&ctx)).unwrap();
    assert_eq!(
        json["monitor"]["status"],
        "ARM NOT CONFIRMED, RESTART THE MLM2PRO"
    );
    assert_eq!(json["monitor"]["tone"], "warning");
    let _ = std::fs::remove_dir_all(dir);
}

/// The putting card's status follows the one decision (status.rs): with
/// Enable Webcam Putting on the webcam's own state shows on every monitor;
/// with it off the MLM2PRO keeps the plain off state, and a monitor that
/// putts from its own unit reads as using that putting, in the good colour.
/// The saved switch is the only thing that overrides it.
#[test]
fn the_putting_card_status_follows_the_monitor_and_the_master_switch() {
    use crate::launch_monitor::LaunchMonitorKind;
    let (ctx, _rx, _guard) = context("putting-status");
    let dir = _guard.path().to_path_buf();
    ctx.update_ui(|ui| {
        ui.putting_bar = crate::status::PuttingBar::Ready;
    });
    // The master switch on: the webcam's own state, on every monitor.
    ctx.update_settings(|s| s.putting.putting_enabled = true);
    for kind in [
        LaunchMonitorKind::Mlm2Pro,
        LaunchMonitorKind::Mlm2xPro,
        LaunchMonitorKind::Sgo,
    ] {
        ctx.update_ui(|ui| ui.active_monitor = kind);
        let json = serde_json::to_value(super::dto::snapshot(&ctx)).unwrap();
        assert_eq!(json["putting"]["status"], "CONNECTED, READY");
        assert_eq!(json["putting"]["tone"], "good");
    }
    // The master switch off: the MLM2PRO, which never putts, keeps the
    // plain off state.
    ctx.update_settings(|s| s.putting.putting_enabled = false);
    ctx.update_ui(|ui| ui.active_monitor = LaunchMonitorKind::Mlm2Pro);
    let json = serde_json::to_value(super::dto::snapshot(&ctx)).unwrap();
    assert_eq!(json["putting"]["status"], "PUTTING OFF");
    assert_eq!(json["putting"]["tone"], "idle");
    // A monitor that putts from its own unit reads as using that putting,
    // whatever the webcam bar said before.
    for kind in [LaunchMonitorKind::Mlm2xPro, LaunchMonitorKind::Sgo] {
        ctx.update_ui(|ui| ui.active_monitor = kind);
        let json = serde_json::to_value(super::dto::snapshot(&ctx)).unwrap();
        assert_eq!(json["putting"]["status"], "Using launch monitor putting");
        assert_eq!(json["putting"]["tone"], "good");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The phone's dot and compact heading speak the snapshot's own words with
/// the master off, so the green "Using launch monitor putting" dot never
/// reads "Disabled"; with the master on they keep the pill's state.
#[test]
fn the_putting_dot_speaks_the_snapshots_own_words_when_the_master_is_off() {
    let js = include_str!("assets/app.js");
    assert!(
        js.contains("return p.status || \"Disabled\";"),
        "the dot and the heading follow the snapshot's status with the master off"
    );
    assert!(
        js.contains("if (p.master) return p.enabled ? \"Enabled\" : \"Disabled\";"),
        "with the master on the dot keeps the pill's state"
    );
    assert!(
        !js.contains("? (state.putting.enabled ? \"Enabled\" : \"Disabled\") : \"Disabled\""),
        "the old master-off constant that contradicted a green dot is gone"
    );
}

/// The phone greys ARM/DISARM on the desktop's own enablement: the desktop
/// keeps the four buttons live in every link state and the driver refuses
/// what makes no sense, so the page's conditions mirror the driver's
/// (linked and unarmed to ARM, linked and armed to DISARM) and never
/// re-guess from words or transports.
#[test]
fn the_phone_s_monitor_buttons_mirror_the_desktop_s_enablement() {
    let js = include_str!("assets/app.js");
    assert!(
        js.contains(r#"setButton("monitor-arm", !on || !mon.connected || mon.armed);"#),
        "ARM stays greyed exactly when the driver would refuse it"
    );
    assert!(
        js.contains(r#"setButton("monitor-disarm", !on || !mon.connected || !mon.armed);"#),
        "DISARM stays greyed exactly when the driver would refuse it"
    );
    assert!(
        js.contains(r#"setButton("monitor-connect", !on);"#)
            && js.contains(r#"setButton("monitor-disconnect", !on);"#),
        "Connect and Disconnect stay live in every link state, as on the desktop"
    );
    assert!(
        !js.contains("statusClass"),
        "the page never re-colours a banner from its words"
    );
}

/// The release fetch outlives the page: a backgrounded page whose event stream
/// survives must still get its release across, so the release request carries
/// `keepalive` and is not aborted with the page.
#[test]
fn the_release_fetch_survives_the_page_going_away() {
    let js = include_str!("assets/app.js");
    assert!(
        js.contains("function action(payload, quiet = false, keepalive = false)"),
        "the action fetch takes a keepalive flag"
    );
    assert!(
        js.contains("keepalive,"),
        "the action fetch passes keepalive through to fetch"
    );
    assert!(
        js.contains(
            r#"action({ action: "remoteRelease", card: held, slot: remoteSlotName() }, true, true)"#
        ),
        "the remote release is sent with keepalive"
    );
}

/// A second finger must not overwrite the first hold and strand it: holds are
/// tracked per pointer id and the release names that pointer. And an SSE patch
/// must not rebuild the sheet out from under a half-typed rename or a drag.
#[test]
fn holds_are_tracked_per_pointer_and_a_rename_survives_a_patch() {
    let js = include_str!("assets/app.js");
    assert!(
        js.contains("let remoteHolds = new Map();"),
        "holds are tracked per pointer id"
    );
    assert!(
        js.contains("remotePressStart(card, ev.pointerId);"),
        "a press records the pointer that made it"
    );
    assert!(
        js.contains(r#"btn.addEventListener("pointerup", (ev) => remotePressEnd(ev.pointerId));"#),
        "the release names the pointer that made it"
    );
    assert!(
        js.contains("if (remoteRenaming || remoteDrag) return;"),
        "a patch does not rebuild under a rename or a drag"
    );
}

/// The phone keeps its own display choices beside its look: which Last Shot
/// values show, in which order and how big, and which fields the shot rows
/// show — stored in that browser alone, with a Reset for each list. The
/// computer's lists keep editing the computer and say so in their notes.
#[test]
fn the_phone_keeps_its_own_display_choices_next_to_the_device_look() {
    let js = include_str!("assets/app.js");
    let html = include_str!("assets/index.html");
    let specs = include_str!("specs.rs");
    assert!(
        js.contains("mlm2pro-device-display"),
        "the device's display choices have their own key"
    );
    assert!(
        js.contains("deviceDisplayDefault"),
        "the choices have sensible defaults to fall back to"
    );
    // The renderers read the device's choices, not a fixed list.
    assert!(
        js.contains("deviceDisplay().lastShot"),
        "the Last Shot tiles follow the device's choices"
    );
    assert!(
        js.contains("deviceDisplay().table"),
        "the shot rows follow the device's choices"
    );
    // A Reset for each list, on the page.
    assert!(html.contains("device-display-lastshot-reset"));
    assert!(html.contains("device-display-table-reset"));
    // The computer's list rows say they are the computer's.
    assert!(
        specs.matches("On the computer.").count() >= 4,
        "the computer's value lists and size say they edit the computer"
    );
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
    assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// Item 1: once a clip is cached, many simultaneous Range requests are all
/// served at once from the memo - one probe in total, no 503, no lock.
#[tokio::test]
async fn parallel_range_requests_probe_once_and_serve_all_206() {
    let harness = start_harness("video-par", Duration::from_secs(5)).await;
    let Some(clip) = crate::video::clip_tests::sample_clip(&harness.dir, "web-par", "64x64", 5, 10)
    else {
        eprintln!("skipped: no ffmpeg for the sample clip");
        return;
    };
    let mut stored = StoredShot::new(
        "shot-web-par".into(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        shot_record(1),
    );
    shot_store::attach_shot_video(
        &harness.ctx.shots_dir(),
        &mut stored,
        10,
        &clip,
        Some(1),
        None,
    )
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

    // The banner's words come from the typed link now, so the state move
    // that makes a patch is the link's, not the driver's free text.
    harness
        .ctx
        .update_ui(|ui| ui.monitor_link = Some(MonitorLinkState::Connected));
    harness.ctx.set_lm_status("CONNECTED, READY");
    let patch = read_sse_until(&mut first_stream, "event: patch").await;
    assert!(patch.contains("event: patch"), "{patch}");
    assert!(patch.contains("monitor"));

    assert_eq!(harness.runtime.forget_all(), 2);
    for stream in [&mut first_stream, &mut second_stream] {
        let closed = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match stream.chunk().await {
                    Ok(Some(_)) => continue,
                    _ => return,
                }
            }
        })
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
        assert_eq!(
            s.status(),
            reqwest::StatusCode::OK,
            "stream should open while under the cap"
        );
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
    let closed = |port: u16| async move {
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
        client
            .get(format!("http://127.0.0.1:{first_port}/"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );

    let second_port = free();
    ctx.update_settings(|s| s.web.port = second_port);
    assert!(manager.sync().is_none());
    assert_eq!(manager.bound_port(), Some(second_port));
    assert!(closed(first_port).await, "the old port stayed open");
    assert_eq!(
        client
            .get(format!("http://127.0.0.1:{second_port}/"))
            .send()
            .await
            .unwrap()
            .status(),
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
    let mut manager = WebManager::with_bind_ip(ctx.clone(), Some(IpAddr::from([127, 0, 0, 1])));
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
    let mut manager = WebManager::with_bind_ip(ctx.clone(), Some(IpAddr::from([127, 0, 0, 1])));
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
    let address: SocketAddr = harness.base.trim_start_matches("http://").parse().unwrap();
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(b"GET /api/state HTTP/1.1\r\n")
        .await
        .unwrap();
    let started = Instant::now();
    let mut response = String::new();
    let read =
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut response)).await;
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
        r#"{"action":"setSetting","id":"sgoSpin","value":{"text":"Measured"}}"#,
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
    let token = match runtime.pair(
        &code,
        std::net::IpAddr::from([10, 0, 0, 9]),
        Some("iphone"),
        false,
    ) {
        super::runtime::PairOutcome::Paired(token) => token,
        other => panic!("pair failed: {other:?}"),
    };
    drop(runtime);
    // A restarted runtime reads the same device file: the session is still
    // valid, and the type and name survive too.
    let again = super::runtime::WebRuntime::new(&dir);
    again.set_section_open(true);
    assert!(again.authenticate(&token, false));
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
        (
            "eth0".to_string(),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
        ),
        ("eth0".to_string(), IpAddr::V6(Ipv6Addr::LOCALHOST)),
        ("eth0".to_string(), IpAddr::V6("fd00::5".parse().unwrap())),
        ("wlan0".to_string(), IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))),
    ];
    let out = super::net::usable_addresses(&raw);
    assert!(!out.iter().any(|(_, ip)| ip.is_loopback()), "{out:?}");
    assert!(
        out.iter().all(|(_, ip)| ip.is_ipv4()),
        "IPv6 goes while IPv4 exists: {out:?}"
    );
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
    let outcome = runtime.pair(
        &code,
        std::net::IpAddr::from([10, 0, 0, 2]),
        Some("ipad"),
        false,
    );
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
    let second = match runtime.pair(
        &code,
        std::net::IpAddr::from([10, 0, 0, 3]),
        Some("tablet"),
        false,
    ) {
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
    assert!(!runtime.authenticate(&token, false));
    assert!(runtime.authenticate(&second, false));
    let devices = runtime.paired_devices();
    assert_eq!(devices.len(), 1);
    // The device file on disk carries the kind and the cleaned name.
    let file = std::fs::read_to_string(dir.join("web-tablet.json")).unwrap_or_default();
    assert!(file.contains("computer"), "{file}");
    assert!(file.contains("xxxxx"), "{file}");
    let _ = guard;
    let _ = std::fs::remove_dir_all(&dir);
}

/// The page's own boot in a real browser: a headless Firefox opens the
/// deep link against a live server. The page must boot far enough to pair,
/// take the initial snapshot and ask for its settings model — the counter on
/// the context is that proof, and a boot throw (which `boot-error.js` shows
/// on the page) never asks. The screenshot is the visual half of the check.
/// Skips where no Firefox exists so the gate stays portable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headless_boot_check_shows_the_app_and_the_settings_rows() {
    if std::process::Command::new("firefox")
        .arg("--version")
        .output()
        .map(|out| !out.status.success())
        .unwrap_or(true)
    {
        eprintln!("no usable firefox here; the headless boot check skips");
        return;
    }
    let harness = start_harness("boot-check", Duration::from_secs(5)).await;
    let code = harness
        .runtime
        .pairing_code_for_section()
        .expect("pairing code");
    let profile = harness.dir.join("ff-profile");
    std::fs::create_dir_all(&profile).unwrap();
    let shot = harness.dir.join("boot.png");
    // Hold one resource so the browser stays on the page until the
    // asynchronous boot (pair, snapshot, settings fetch) has finished.
    harness.ctx.boot_hold_ms.store(3000, Ordering::SeqCst);
    let url = format!("{}#{}-settings", harness.url("/"), code);
    let out = std::process::Command::new("firefox")
        .args([
            "--headless",
            "--no-remote",
            "--profile",
            profile.to_str().expect("utf8 path"),
            "--window-size",
            "390,844",
            "--screenshot",
            shot.to_str().expect("utf8 path"),
            &url,
        ])
        .output()
        .expect("firefox runs");
    assert!(out.status.success(), "firefox failed: {:?}", out.status);
    // The page pairs from the hash, the initial snapshot arrives and the
    // settings model loads: the server sees the ask. Poll, because the
    // browser's last moments race the server's counter.
    for _ in 0..40 {
        if harness.ctx.settings_fetches.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(
        harness.ctx.settings_fetches.load(Ordering::SeqCst) > 0,
        "the page never asked for its settings model — it did not boot"
    );
    assert!(
        shot.exists() && std::fs::metadata(&shot).map(|m| m.len()).unwrap_or(0) > 10_000,
        "the boot screenshot is missing or empty"
    );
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
// WEB_E2E_WIDE_SHOT points at a ShotRecord JSON seeded as the newest shot —
// a layout test's widest values and longest labels.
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
        let _ = shot_store::attach_shot_video(&shots_dir, &mut stored, 15, source, Some(1), None);
        // The first shot gets both angles for the quick-angle-change test;
        // with a second source in the clips dir the two angles differ.
        if i == 0 {
            let second = sources.get(1).unwrap_or(source);
            let _ =
                shot_store::attach_shot_video(&shots_dir, &mut stored, 15, second, Some(2), None);
        }
        shot_store::save_shot(&shots_dir, &stored).unwrap();
        shot_ids.push(stored.id.clone());
    }
    // An optional wide shot: a ShotRecord JSON file seeded as the newest
    // shot, so a layout test can carry the widest values and longest labels
    // the page can draw ("3693 rpm", "-2.0°", "Carry (LM)") without touching
    // the fixed sample records above.
    if let Ok(path) = std::env::var("WEB_E2E_WIDE_SHOT") {
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path));
        let record: ShotRecord = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("the wide shot {path} is not a ShotRecord: {e}"));
        let stored = StoredShot::new(
            "shot-e2e-wide".to_string(),
            std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_100),
            record,
        );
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
    eprintln!(
        "E2E ready: port {port} code {code} shots {}",
        shot_ids.len()
    );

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
                            let s = cmd.get("lm_status").and_then(|s| s.as_str()).unwrap_or("");
                            ctx.set_lm_status(s);
                        }
                        Some("battery") => {
                            let b = cmd.get("pct").and_then(|b| b.as_u64()).unwrap_or(0) as u8;
                            ctx.set_lm_battery(b);
                        }
                        Some("pc") => {
                            // The computer's own look: the theme name, the
                            // dark mode and the contrast level. The device's
                            // "Same as PC" and its Auto rule follow these.
                            let theme = cmd
                                .get("theme")
                                .and_then(|t| t.as_str())
                                .unwrap_or("Default");
                            let dark = cmd.get("dark").and_then(|d| d.as_bool()).unwrap_or(true);
                            let level = cmd
                                .get("level")
                                .and_then(|l| l.as_str())
                                .unwrap_or("Standard");
                            ctx.update_settings(|s| {
                                s.application_settings.theme =
                                    serde_json::from_value(serde_json::json!(theme))
                                        .unwrap_or_default();
                                s.application_settings.dark_theme = dark;
                                s.application_settings.contrast_level =
                                    serde_json::from_value(serde_json::json!(level))
                                        .unwrap_or_default();
                            });
                            eprintln!("E2E pc theme={theme} dark={dark} level={level}");
                        }
                        Some("custom") => {
                            // A custom slot's name and colours (the eight
                            // PascalCase keys); the device picks the slot by
                            // its name.
                            let slot =
                                cmd.get("slot").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                            ctx.update_settings(|s| {
                                if let Some(slot_theme) =
                                    s.application_settings.custom_themes.get_mut(slot)
                                {
                                    if let Some(name) = cmd.get("name").and_then(|v| v.as_str()) {
                                        slot_theme.name = name.to_string();
                                    }
                                    if let Some(colors) =
                                        cmd.get("colors").and_then(|v| v.as_object())
                                    {
                                        if let Ok(parsed) =
                                            serde_json::from_value::<crate::settings::CustomColors>(
                                                serde_json::json!(colors),
                                            )
                                        {
                                            slot_theme.colors = parsed;
                                        }
                                    }
                                }
                            });
                            eprintln!("E2E custom slot {slot} updated");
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
                                        owner_pid: 0,
                                    })
                                    .collect();
                            });
                        }
                        Some("hold") => {
                            // The boot check's held resource, so a headless
                            // browser stays on the page until its async boot
                            // finishes: {"cmd":"hold","ms":N}.
                            let ms = cmd.get("ms").and_then(|v| v.as_u64()).unwrap_or(2500);
                            ctx.boot_hold_ms
                                .store(ms, std::sync::atomic::Ordering::SeqCst);
                            eprintln!("E2E hold {ms}ms");
                        }
                        Some("remote") => {
                            // The hotkey remote's own switch: the page shows
                            // its cards only while it runs.
                            let enabled =
                                cmd.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                            ctx.update_settings(|s| s.remote.enabled = enabled);
                            eprintln!("E2E remote enabled={enabled}");
                        }
                        Some("found") => {
                            // The simulator the Remote tab resolves its
                            // definition against (and the bring-to-front
                            // target): the connected one, by kind.
                            let kind = cmd
                                .get("simulator")
                                .and_then(|v| v.as_str())
                                .unwrap_or("GsPro");
                            let label = cmd
                                .get("label")
                                .and_then(|v| v.as_str())
                                .unwrap_or("GSPro")
                                .to_string();
                            let pid = cmd.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                            let found = match kind {
                                "PureplayConnect" => FoundSimulator::PureplayConnect,
                                "PureplayOpenConnect" => FoundSimulator::PureplayOpenConnect,
                                "MuniGolf" => FoundSimulator::MuniGolf,
                                "MaxBogey" => FoundSimulator::MaxBogey,
                                "InfiniteTees" => FoundSimulator::InfiniteTees,
                                "Generic" => FoundSimulator::Generic,
                                _ => FoundSimulator::GsPro,
                            };
                            ctx.set_simulator(Some(SimulatorTarget {
                                simulator: found,
                                label,
                                addr: "127.0.0.1".into(),
                                port: 921,
                                owner_pid: pid,
                            }));
                            ctx.update_ui(|ui| ui.simulator_link.phase = SimulatorPhase::Connected);
                            eprintln!("E2E found {kind:?}");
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
                                    Some(want) => {
                                        ui.shot_store.iter().find(|shot| shot.id == *want).cloned()
                                    }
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
                                Some("locked") => {
                                    ctx.update_ui(|ui| ui.tournament = Tournament::Locked)
                                }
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

// ── ITEM I: both schemes on one port ──────────────────────────────────────

fn tls_client(harness: &Harness) -> reqwest::Client {
    let pem = std::fs::read(harness.dir.join(crate::web::cert::CERT_FILE))
        .expect("the certificate is in the config folder");
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
        .build()
        .unwrap()
}

fn tls_base(harness: &Harness) -> String {
    harness.base.replacen("http://", "https://", 1)
}

async fn pair_on(client: &reqwest::Client, base: &str, origin: &str, harness: &Harness) -> String {
    let code = harness
        .runtime
        .pairing_code_for_section()
        .expect("pairing code");
    let response = client
        .post(format!("{base}/api/pair"))
        .header(ORIGIN, origin)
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

#[tokio::test]
async fn both_schemes_share_the_port_and_never_share_sessions() {
    let harness = start_harness("tls-both", Duration::from_secs(5)).await;
    let plain = client();
    let secure = tls_client(&harness);
    let tbase = tls_base(&harness);

    // Neither scheme answers without a session, and neither leaks data.
    assert_eq!(
        plain
            .get(harness.url("/api/state"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        secure
            .get(format!("{tbase}/api/state"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );

    // Pair over HTTPS: the cookie is the __Host- one, Secure.
    let secure_cookie = pair_on(
        &secure,
        &tbase,
        &format!("https://127.0.0.1:{}", harness.server.port),
        &harness,
    )
    .await;
    assert!(secure_cookie.starts_with(crate::web::runtime::COOKIE_NAME_SECURE));
    // And over plain HTTP, the ordinary name.
    let plain_cookie = pair_on(&plain, &harness.base, &harness.base, &harness).await;
    assert!(plain_cookie.starts_with(&format!("{}=", crate::web::runtime::COOKIE_NAME)));

    // Each scheme answers with its own cookie; neither answers with the other.
    assert_eq!(
        secure
            .get(format!("{tbase}/api/state"))
            .header(COOKIE, &secure_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );
    assert_eq!(
        plain
            .get(harness.url("/api/state"))
            .header(COOKIE, &plain_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );
    assert_eq!(
        plain
            .get(harness.url("/api/state"))
            .header(COOKIE, &secure_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        secure
            .get(format!("{tbase}/api/state"))
            .header(COOKIE, &plain_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn garbage_and_stalled_first_bytes_never_reach_the_page() {
    let harness = start_harness("tls-peek", Duration::from_secs(5)).await;
    let addr = harness.server.port;

    // Garbage where a TLS handshake should begin: the connection ends — with
    // a drop or with a bare refusal — and never with a byte of the page.
    let mut stream = TcpStream::connect(("127.0.0.1", addr)).await.unwrap();
    stream.write_all(b"GARBAGE\r\n\r\n").await.unwrap();
    let mut answered = Vec::new();
    let mut sink = [0u8; 64];
    loop {
        match tokio::time::timeout(Duration::from_secs(3), stream.read(&mut sink)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => answered.extend_from_slice(&sink[..n]),
            Err(_) => break,
            Ok(Err(_)) => break,
        }
        if answered.len() > 4096 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&answered).to_string();
    assert!(
        !text.contains("theme"),
        "the garbage connection got the page: {text}"
    );
    assert!(
        !text.contains("200"),
        "the garbage connection got a 200: {text}"
    );

    // A stalled first byte: the handshake budget ends it, again with nothing.
    let mut stalled = TcpStream::connect(("127.0.0.1", addr)).await.unwrap();
    let read = tokio::time::timeout(Duration::from_secs(8), stalled.read(&mut sink)).await;
    match read {
        Ok(Ok(0)) => {}
        other => panic!("the stalled connection was answered: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// The peek and the handshake run in the connection's own task, so a stalled
/// or idle peer holds only its own slot: several of them at once, while a
/// real client is still served within a second.
#[tokio::test]
async fn stalled_and_idle_connections_never_block_a_real_client() {
    let harness = start_harness("tls-stall", Duration::from_secs(5)).await;
    let addr = harness.server.port;

    // Three idle connections: no bytes ever arrive; each sits in the peek
    // budget inside its own task.
    let mut idle = Vec::new();
    for _ in 0..3 {
        let stream = TcpStream::connect(("127.0.0.1", addr)).await.unwrap();
        idle.push(stream);
    }
    // One stalled TLS handshake: the first byte says TLS and then nothing.
    let mut stalled = TcpStream::connect(("127.0.0.1", addr)).await.unwrap();
    stalled.write_all(&[0x16, 0x03, 0x01]).await.unwrap();

    // While all four hold their slot, a real client is served within a second.
    let started = Instant::now();
    let response = client()
        .get(harness.url("/api/state"))
        .send()
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert!(
        elapsed < Duration::from_secs(1),
        "a real client waited {elapsed:?} behind stalled peers"
    );

    for stream in idle {
        drop(stream);
    }
    drop(stalled);
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn the_connection_choice_switches_schemes_without_a_restart() {
    let harness = start_harness("tls-choice", Duration::from_secs(5)).await;
    let plain = client();
    let secure = tls_client(&harness);
    let tbase = tls_base(&harness);

    // HTTPS only: plain HTTP gets the hint page and no data of any kind.
    harness
        .ctx
        .update_settings(|s| s.web.tls = crate::settings::WebTlsMode::HttpsOnly);
    let hint = plain.get(harness.url("/")).send().await.unwrap();
    assert_eq!(hint.status(), reqwest::StatusCode::OK);
    let body = hint.text().await.unwrap();
    assert!(body.contains("HTTPS only"), "{body}");
    assert!(!body.contains("\"theme\""), "the hint page carries data");
    let state = plain.get(harness.url("/api/state")).send().await.unwrap();
    assert!(state.text().await.unwrap().contains("HTTPS only"));
    // TLS keeps working.
    assert_eq!(
        secure
            .get(format!("{tbase}/api/state"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );

    // HTTP only: the page answers plain and a TLS handshake is dropped.
    harness
        .ctx
        .update_settings(|s| s.web.tls = crate::settings::WebTlsMode::HttpOnly);
    let page = plain.get(harness.url("/")).send().await.unwrap();
    assert_eq!(page.status(), reqwest::StatusCode::OK);
    let mut stream = TcpStream::connect(("127.0.0.1", harness.server.port))
        .await
        .unwrap();
    stream.write_all(&[0x16, 0x03, 0x01]).await.unwrap();
    let mut answered = Vec::new();
    let mut sink = [0u8; 64];
    loop {
        match tokio::time::timeout(Duration::from_secs(3), stream.read(&mut sink)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => answered.extend_from_slice(&sink[..n]),
            Err(_) => break,
            Ok(Err(_)) => break,
        }
    }
    let text = String::from_utf8_lossy(&answered).to_string();
    assert!(
        !text.contains("theme"),
        "HTTP only served the page to TLS: {text}"
    );
    assert!(
        !text.contains(" 200 "),
        "HTTP only served a 200 to TLS: {text}"
    );
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// Switching to HTTPS only mid-session must not leave a plain-HTTP event
/// stream carrying PageDto in the clear, and must not answer a plain API call
/// with a 200 the phone would read as a successful action.
#[tokio::test]
async fn https_only_mid_session_closes_plain_streams_and_refuses_api_calls() {
    let harness = start_harness("tls-mid-session", Duration::from_secs(5)).await;
    let plain = client();
    let cookie = pair(&harness).await;

    // A plain event stream is live under the default HTTPS-fallback choice.
    let mut stream = plain
        .get(harness.url("/events"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    read_sse_until(&mut stream, "event: snapshot").await;

    // The choice moves to HTTPS only.
    harness
        .ctx
        .update_settings(|s| s.web.tls = crate::settings::WebTlsMode::HttpsOnly);

    // The plain stream closes instead of carrying on in the clear.
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match stream.chunk().await {
                Ok(Some(_)) => continue,
                _ => return,
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "the plain event stream stayed open after HTTPS only"
    );

    // A plain API call gets a refusal, never a 200 hint.
    let action = plain
        .post(harness.url("/api/action"))
        .header(COOKIE, &cookie)
        .header(ORIGIN, &harness.base)
        .json(&serde_json::json!({ "action": "monitorConnect" }))
        .send()
        .await
        .unwrap();
    assert_eq!(action.status(), reqwest::StatusCode::FORBIDDEN);

    // The page itself still gets the hint (200) for a browser.
    let page = plain.get(harness.url("/")).send().await.unwrap();
    assert_eq!(page.status(), reqwest::StatusCode::OK);
    assert!(page.text().await.unwrap().contains("HTTPS only"));
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// A listener meets the connection choice in force when it answers, not only
/// when it started: one started plain gains HTTPS the moment the choice moves
/// to it (the certificate is made on the spot), one started with a certificate
/// drops it the moment the choice moves away — same port, no restart. Nothing
/// restarts under a device either, so one that changes its own connection mode
/// still gets its reply; a device arriving on the new scheme pairs again over
/// it. The one-run marker's override speaks through the same live choice.
#[tokio::test]
async fn the_connection_choice_reaches_a_listener_started_in_either_scheme() {
    // Started plain: an old setting, or the one-run marker's own choice.
    let harness =
        start_harness_in_mode("tls-plain-start", crate::settings::WebTlsMode::HttpOnly).await;
    let plain = client();
    pair(&harness).await;
    assert_eq!(
        plain.get(harness.url("/")).send().await.unwrap().status(),
        reqwest::StatusCode::OK
    );
    // A plain listener holds no certificate: the handshake bytes get an HTTP
    // error, never a TLS hello.
    let mut tls = TcpStream::connect(("127.0.0.1", harness.server.port))
        .await
        .unwrap();
    tls.write_all(&[0x16, 0x03, 0x01]).await.unwrap();
    let mut sink = [0u8; 64];
    let refused = tokio::time::timeout(Duration::from_secs(2), tls.read(&mut sink)).await;
    if let Ok(Ok(n)) = refused {
        // The plain router answers the handshake bytes with an HTTP error,
        // like the existing scheme test expects; what must never come back
        // is a TLS ServerHello.
        assert!(
            n == 0 || sink[0] != 0x16,
            "a plain listener answered the handshake with TLS"
        );
    }

    // The choice moves to HTTPS: the certificate is made on the spot and the
    // same port answers TLS — the paired device keeps its session over it.
    // A fresh client, because a pooled connection never re-runs the scheme
    // check: new connections are what the choice reaches.
    harness
        .ctx
        .update_settings(|s| s.web.tls = crate::settings::WebTlsMode::HttpsFallback);
    let plain2 = client();
    assert_eq!(
        plain2.get(harness.url("/")).send().await.unwrap().status(),
        reqwest::StatusCode::OK
    );
    let secure = tls_client(&harness);
    let tbase = tls_base(&harness);
    // The cookie is scheme-bound, so a device arriving on the new scheme
    // pairs again over it — on the same port, with nothing restarted.
    let tcookie = pair_on(&secure, &tbase, &tbase, &harness).await;
    let state = secure
        .get(format!("{tbase}/api/state"))
        .header(COOKIE, &tcookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        state.status(),
        reqwest::StatusCode::OK,
        "the device works over the new scheme without a restart"
    );
    assert!(state.text().await.unwrap().contains("\"theme\""));
    // The fallback keeps plain working, bookmarks and all.
    assert_eq!(
        plain.get(harness.url("/")).send().await.unwrap().status(),
        reqwest::StatusCode::OK
    );

    // HTTPS only: plain gets the hint page, TLS the page.
    harness
        .ctx
        .update_settings(|s| s.web.tls = crate::settings::WebTlsMode::HttpsOnly);
    let hint = plain.get(harness.url("/")).send().await.unwrap();
    assert!(hint.text().await.unwrap().contains("HTTPS only"));

    // And back to plain: TLS is dropped again, plain answers, same port.
    harness
        .ctx
        .update_settings(|s| s.web.tls = crate::settings::WebTlsMode::HttpOnly);
    assert_eq!(
        plain.get(harness.url("/")).send().await.unwrap().status(),
        reqwest::StatusCode::OK
    );
    let mut tls = TcpStream::connect(("127.0.0.1", harness.server.port))
        .await
        .unwrap();
    tls.write_all(&[0x16, 0x03, 0x01]).await.unwrap();
    let mut answered = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(2), tls.read(&mut sink)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => answered.extend_from_slice(&sink[..n]),
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&answered).to_string();
    assert!(
        !text.contains("\"theme\""),
        "a plain listener served the page to TLS: {text}"
    );
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn secure_only_values_stay_behind_https() {
    let harness = start_harness("tls-secure", Duration::from_secs(5)).await;
    harness.ctx.update_settings(|s| {
        s.monitors.mlm2pro.native_wifi.wifi_ssid = "SECRET-SSID".into();
        s.monitors.mlm2pro.native_wifi.wifi_phrase = "SECRET-PHRASE".into();
    });
    let plain = client();
    let secure = tls_client(&harness);
    let tbase = tls_base(&harness);
    let secure_cookie = pair_on(
        &secure,
        &tbase,
        &format!("https://127.0.0.1:{}", harness.server.port),
        &harness,
    )
    .await;
    let plain_cookie = pair_on(&plain, &harness.base, &harness.base, &harness).await;

    // Over HTTPS the name shows; the password never does, only "Saved". The
    // settings model is its own endpoint now.
    let tls_state: serde_json::Value = secure
        .get(format!("{tbase}/api/settings"))
        .header(COOKIE, &secure_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tls_json = serde_json::to_string(&tls_state).unwrap();
    assert!(
        tls_json.contains("SECRET-SSID"),
        "the name is editable over HTTPS"
    );
    assert!(!tls_json.contains("SECRET-PHRASE"), "the password went out");

    // Over HTTP: values absent, rows present with the reason, writes refused.
    let http_state: serde_json::Value = plain
        .get(harness.url("/api/settings"))
        .header(COOKIE, &plain_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let http_json = serde_json::to_string(&http_state).unwrap();
    assert!(!http_json.contains("SECRET-SSID"));
    assert!(!http_json.contains("SECRET-PHRASE"));
    assert!(http_json.contains("Open this page over HTTPS to change this"));

    // The event stream's first snapshot says the same.
    let mut sse = plain
        .get(harness.url("/events"))
        .header(COOKIE, &plain_cookie)
        .send()
        .await
        .unwrap();
    let mut text = String::new();
    while !text.contains("event: snapshot") || text.matches("data: ").count() < 1 {
        let item = tokio::time::timeout(Duration::from_secs(5), sse.chunk())
            .await
            .expect("sse")
            .expect("read");
        match item {
            Some(bytes) => text.push_str(&String::from_utf8_lossy(&bytes)),
            None => break,
        }
        if text.contains("SECRET-SSID") {
            panic!("the plain event stream carries the name");
        }
    }

    // Writes: refused over HTTP with the reason, accepted over HTTPS.
    let refused = plain
        .post(harness.url("/api/action"))
        .header(COOKIE, &plain_cookie)
        .header(ORIGIN, &harness.base)
        .json(&serde_json::json!({
            "action": "setSetting",
            "id": "mlm2proWifiSsid",
            "value": { "text": "OTHER" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::FORBIDDEN);
    let accepted = secure
        .post(format!("{tbase}/api/action"))
        .header(COOKIE, &secure_cookie)
        .header(ORIGIN, &tbase)
        .json(&serde_json::json!({
            "action": "setSetting",
            "id": "mlm2proWifiSsid",
            "value": { "text": "OTHER" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), reqwest::StatusCode::OK);
    assert_eq!(
        harness
            .ctx
            .get_settings()
            .monitors
            .mlm2pro
            .native_wifi
            .wifi_ssid,
        "OTHER"
    );

    // The password is write-only: after a write over HTTPS it still never
    // comes back, and the row says "Saved".
    let wrote = secure
        .post(format!("{tbase}/api/action"))
        .header(COOKIE, &secure_cookie)
        .header(ORIGIN, &tbase)
        .json(&serde_json::json!({
            "action": "setSetting",
            "id": "mlm2proWifiPassword",
            "value": { "text": "TOPSECRET" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrote.status(), reqwest::StatusCode::OK);
    let tls_state: serde_json::Value = secure
        .get(format!("{tbase}/api/settings"))
        .header(COOKIE, &secure_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tls_json = serde_json::to_string(&tls_state).unwrap();
    assert!(!tls_json.contains("TOPSECRET"), "the password came back");
    assert!(tls_json.contains("\"Saved\""), "the row shows the status");
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn video_ranges_work_over_https_too() {
    let harness = start_harness("tls-video", Duration::from_secs(5)).await;
    let Some(clip) =
        crate::video::clip_tests::sample_clip(&harness.dir, "web-tls-range", "64x64", 5, 10)
    else {
        eprintln!("skipped: no ffmpeg for the sample clip");
        return;
    };
    let mut stored = StoredShot::new(
        "shot-tls-range".into(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        shot_record(1),
    );
    shot_store::attach_shot_video(
        &harness.ctx.shots_dir(),
        &mut stored,
        10,
        &clip,
        Some(1),
        None,
    )
    .unwrap()
    .expect("clip attached");
    harness.ctx.load_shot_store();
    let secure = tls_client(&harness);
    let tbase = tls_base(&harness);
    let cookie = pair_on(
        &secure,
        &tbase,
        &format!("https://127.0.0.1:{}", harness.server.port),
        &harness,
    )
    .await;
    let url = format!("{tbase}/api/video/shot-tls-range/1");
    let full = wait_video_ready(&secure, &cookie, &url).await;
    assert_eq!(full.status(), reqwest::StatusCode::OK);
    let total = full.bytes().await.unwrap().len();
    let partial = secure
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
    let _ = std::fs::remove_file(&clip);
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn forget_all_closes_both_kinds_of_streams() {
    let harness = start_harness("tls-forget", Duration::from_secs(5)).await;
    let plain = client();
    let secure = tls_client(&harness);
    let tbase = tls_base(&harness);
    let plain_cookie = pair_on(&plain, &harness.base, &harness.base, &harness).await;
    let secure_cookie = pair_on(
        &secure,
        &tbase,
        &format!("https://127.0.0.1:{}", harness.server.port),
        &harness,
    )
    .await;

    let plain_stream = plain
        .get(harness.url("/events"))
        .header(COOKIE, &plain_cookie)
        .send()
        .await
        .unwrap();
    let secure_stream = secure
        .get(format!("{tbase}/events"))
        .header(COOKIE, &secure_cookie)
        .send()
        .await
        .unwrap();

    harness.runtime.forget_all();

    for stream in [plain_stream, secure_stream] {
        let mut body = stream;
        loop {
            match tokio::time::timeout(Duration::from_secs(5), body.chunk()).await {
                Ok(Ok(None)) => break,
                Ok(Ok(Some(_))) => continue,
                other => panic!("a stream survived forget-all: {other:?}"),
            }
        }
    }
    let _ = std::fs::remove_dir_all(&harness.dir);
}

// ── Phone-triggered update (K) ──────────────────────────────────────────────

/// An offer the way the updater builds one: with or without the archive and
/// its sums, which is what decides whether this installation can replace
/// itself (K6).
fn update_offer(asset: Option<&str>) -> crate::updates::UpdateInfo {
    crate::updates::UpdateInfo {
        tag_name: "v9.9.9".into(),
        html_url: "https://example.invalid/release".into(),
        asset_name: asset.map(String::from),
        asset_url: asset.map(|name| format!("https://example.invalid/{name}")),
        sha256sums_url: asset.map(|_| "https://example.invalid/sha256sums.txt".into()),
        body: Some("Release notes body.".into()),
        is_prerelease: false,
    }
}

async fn post_update_action(
    secure: &reqwest::Client,
    tbase: &str,
    origin: &str,
    cookie: &str,
    payload: serde_json::Value,
) -> reqwest::Response {
    secure
        .post(format!("{tbase}/api/action"))
        .header(COOKIE, cookie)
        .header(ORIGIN, origin)
        .json(&payload)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn the_update_card_is_https_only_and_plain_http_gets_no_version() {
    let harness = start_harness("upd-https", Duration::from_secs(5)).await;
    let plain = client();
    let plain_cookie = pair(&harness).await;
    let body: serde_json::Value = plain
        .get(harness.url("/api/state"))
        .header(COOKIE, &plain_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["update"]["state"], "https-only");
    assert_eq!(body["update"]["installed"], "");
    assert!(body["update"]["available"].is_null());
    assert_eq!(
        body["update"]["can_install"],
        serde_json::Value::Bool(false)
    );

    // The actions themselves refuse the plain scheme, with the reason.
    let refusal = post_update_action(
        &plain,
        &harness.base,
        &harness.base,
        &plain_cookie,
        serde_json::json!({ "action": "updateCheck" }),
    )
    .await;
    assert_eq!(refusal.status(), reqwest::StatusCode::FORBIDDEN);

    // Over HTTPS the same page carries the installed version and no offer.
    let secure = tls_client(&harness);
    let tbase = tls_base(&harness);
    let origin = format!("https://127.0.0.1:{}", harness.server.port);
    let cookie = pair_on(&secure, &tbase, &origin, &harness).await;
    let body: serde_json::Value = secure
        .get(format!("{tbase}/api/state"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(body["update"]["installed"], "");
    assert_eq!(body["update"]["state"], "idle");
    assert!(body["update"]["available"].is_null());
    assert_eq!(
        body["update"]["can_install"],
        serde_json::Value::Bool(false)
    );
    // No check has run yet: no outcome, and nothing to say about one.
    assert!(body["update"]["outcome"].is_null());
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// The phone's update card says what an empty channel holds: the stable
/// channel before its first full release is "no-release" — the page's "No
/// stable release yet" — never up to date.
#[tokio::test]
async fn the_update_card_says_when_the_channel_is_empty() {
    let harness = start_harness("upd-empty", Duration::from_secs(5)).await;
    let secure = tls_client(&harness);
    let tbase = tls_base(&harness);
    let origin = format!("https://127.0.0.1:{}", harness.server.port);
    let cookie = pair_on(&secure, &tbase, &origin, &harness).await;
    async fn outcome(secure: &reqwest::Client, tbase: &str, cookie: &str) -> serde_json::Value {
        let body: serde_json::Value = secure
            .get(format!("{tbase}/api/state"))
            .header(COOKIE, cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        body["update"]["outcome"].clone()
    }
    // The stable channel with no full release: the page's "No stable
    // release yet" case, carried as "no-release".
    harness
        .ctx
        .update_ui(|ui| ui.update_outcome = Some(crate::state::UpdateOutcome::NoReleaseOnChannel));
    assert_eq!(
        outcome(&secure, &tbase, &cookie).await,
        serde_json::json!("no-release")
    );
    // Up to date on the channel: carried as "up-to-date".
    harness
        .ctx
        .update_ui(|ui| ui.update_outcome = Some(crate::state::UpdateOutcome::UpToDate));
    assert_eq!(
        outcome(&secure, &tbase, &cookie).await,
        serde_json::json!("up-to-date")
    );
    // An offer clears the outcome: the card shows the offer, not a note.
    harness.ctx.update_ui(|ui| {
        ui.available_update = Some(update_offer(Some("archive.tar.gz")));
        ui.update_outcome = None;
    });
    assert!(outcome(&secure, &tbase, &cookie).await.is_null());
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[tokio::test]
async fn update_install_refuses_with_a_reason_and_waits_for_busy_work() {
    let mut harness = start_harness("upd-refuse", Duration::from_secs(5)).await;
    let secure = tls_client(&harness);
    let tbase = tls_base(&harness);
    let origin = format!("https://127.0.0.1:{}", harness.server.port);
    let cookie = pair_on(&secure, &tbase, &origin, &harness).await;
    let install =
        |version: &str| serde_json::json!({ "action": "updateInstall", "version": version });

    // Nothing available yet: refused with the reason, not a silent no.
    let refusal = post_update_action(&secure, &tbase, &origin, &cookie, install("v9.9.9")).await;
    assert_eq!(refusal.status(), reqwest::StatusCode::CONFLICT);
    assert!(refusal.json::<serde_json::Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("No update is available"));

    // An offer, but the page names a version that is no longer the one.
    harness
        .ctx
        .update_ui(|ui| ui.available_update = Some(update_offer(Some("archive.tar.gz"))));
    let refusal = post_update_action(&secure, &tbase, &origin, &cookie, install("v9.9.8")).await;
    assert_eq!(refusal.status(), reqwest::StatusCode::CONFLICT);
    assert!(refusal.json::<serde_json::Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("changed since the page loaded"));

    // The right version, but this installation cannot replace itself (K6).
    harness
        .ctx
        .update_ui(|ui| ui.available_update = Some(update_offer(None)));
    let refusal = post_update_action(&secure, &tbase, &origin, &cookie, install("v9.9.9")).await;
    assert_eq!(refusal.status(), reqwest::StatusCode::CONFLICT);
    assert!(refusal.json::<serde_json::Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("cannot replace itself"));

    // A good offer, but the computer is busy three ways.
    harness.ctx.update_ui(|ui| {
        ui.available_update = Some(update_offer(Some("archive.tar.gz")));
        ui.update_install_state = crate::state::UpdateInstallState::Downloading {
            downloaded: 1,
            total: None,
        };
    });
    let refusal = post_update_action(&secure, &tbase, &origin, &cookie, install("v9.9.9")).await;
    assert_eq!(refusal.status(), reqwest::StatusCode::CONFLICT);
    assert!(refusal.json::<serde_json::Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("already running"));

    harness
        .ctx
        .update_ui(|ui| ui.update_install_state = Default::default());
    harness.ctx.shot_download_started();
    let refusal = post_update_action(&secure, &tbase, &origin, &cookie, install("v9.9.9")).await;
    assert_eq!(refusal.status(), reqwest::StatusCode::CONFLICT);
    assert!(refusal.json::<serde_json::Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("shot video"));
    harness.ctx.shot_download_finished();

    harness.ctx.set_putt_in_progress(true);
    let refusal = post_update_action(&secure, &tbase, &origin, &cookie, install("v9.9.9")).await;
    assert_eq!(refusal.status(), reqwest::StatusCode::CONFLICT);
    assert!(refusal.json::<serde_json::Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("putt"));
    harness.ctx.set_putt_in_progress(false);

    // The good one goes out as the phone command, and a second trigger while
    // the backend installs is refused: one update at a time (K1).
    let ok = post_update_action(&secure, &tbase, &origin, &cookie, install("v9.9.9")).await;
    assert_eq!(ok.status(), reqwest::StatusCode::OK);
    assert!(matches!(
        harness.rx.try_recv(),
        Ok(BackendCommand::PhoneInstallUpdate { version }) if version == "v9.9.9"
    ));
    harness
        .ctx
        .update_ui(|ui| ui.update_install_state = crate::state::UpdateInstallState::Installing);
    let refusal = post_update_action(&secure, &tbase, &origin, &cookie, install("v9.9.9")).await;
    assert_eq!(refusal.status(), reqwest::StatusCode::CONFLICT);
    let _ = std::fs::remove_dir_all(&harness.dir);
}

#[test]
fn the_phone_marker_sits_next_to_the_device_file_and_serves_one_run() {
    let temp_guard = crate::testdirs::TempDirGuard::new("web-tests-marker");
    let dir = temp_guard.path().to_path_buf();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The tablet page's device file: the marker must not disturb it, and the
    // two live side by side so the updater finds both in one place.
    std::fs::write(dir.join("web-tablet.json"), b"{}").unwrap();
    assert_eq!(
        crate::update_marker::path(&dir),
        dir.join("web-update.json")
    );

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(dir.clone(), tx);
    crate::backend::write_marker_for_phone(&ctx, "v9.9.9");
    let written = std::fs::read_to_string(crate::update_marker::path(&dir)).unwrap();
    assert!(written.contains("v9.9.9"));
    assert!(
        dir.join("web-tablet.json").exists(),
        "device file untouched"
    );

    // The run after the restart takes it once, and only for its own version.
    let taken = crate::update_marker::take_valid(&dir, "v9.9.8");
    assert_eq!(taken, None, "another version's marker is ignored");
    assert!(!crate::update_marker::path(&dir).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_port_someone_else_holds_refuses_with_a_reason() {
    // The holder takes the port the way the server binds it — a live
    // dual-stack listener — so the conflict is real on every platform: a
    // v4-only loopback holder does not block the server's [::] bind on
    // Windows, and there the test would pin nothing.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let holder = server::try_bind_ipv6(port).expect("the free port binds");
    let temp_guard = crate::testdirs::TempDirGuard::new("web-tests-port");
    let dir = temp_guard.path().to_path_buf();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(dir.clone(), tx);
    let runtime = WebRuntime::new(&dir);
    let videos = video::VideoService::new(ctx.clone());
    let app = std::sync::Arc::new(server::App::new(ctx, runtime, videos));
    let result = server::start(app, port);
    assert!(result.is_err(), "a held port must not silently fail open");
    drop(holder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The settings numbers come off the drivers as f32, and read back as f64
/// they carry noise (`0.7` as `0.699999988079071`). The page shows and sends
/// the number the desktop shows, and a write lands clean.
#[test]
fn noisy_numbers_round_to_the_value_the_desktop_shows() {
    assert_eq!(crate::web::specs::round_value(0.699999988079071), 0.7);
    assert_eq!(crate::web::specs::round_value(10.00000011920929), 10.0);
    assert_eq!(crate::web::specs::round_value(-2.500000059604645), -2.5);
    assert_eq!(crate::web::specs::round_value(2600.0), 2600.0);

    let specs = crate::web::specs::specs();
    let angle = specs
        .iter()
        .find(|spec| spec.id == "sgoTargetAngle")
        .unwrap();
    let noisy = crate::web::actions::ActionValue {
        text: None,
        bool: None,
        number: Some(2.500000059604645),
        list: None,
    };
    let landed = crate::web::specs::validate(angle, &noisy).unwrap();
    assert_eq!(landed, serde_json::json!(2.5));
}

/// Every literal `$("id")` the page script reaches for must exist in the
/// page: the read model and the write list are pinned by their own tests, but
/// a typo in an id would only show up on a device — this scan catches it here.
/// Template-literal ids (`$(`tab-${tab}`)`) build their names at run time and
/// are not scanned.
#[test]
fn every_id_the_page_script_uses_exists_in_the_page() {
    let js = include_str!("assets/app.js");
    let html = include_str!("assets/index.html");
    let mut missing = Vec::new();
    for (line_no, line) in js.lines().enumerate() {
        let bytes = line.as_bytes();
        for i in 0..bytes.len().saturating_sub(1) {
            if bytes[i] != b'$' || bytes[i + 1] != b'(' {
                continue;
            }
            // A call on its own, not the tail of a longer identifier.
            let prev = if i == 0 { ' ' } else { bytes[i - 1] as char };
            if prev.is_ascii_alphanumeric() || prev == '_' || prev == '$' {
                continue;
            }
            let Some(rest) = line.get(i + 2..) else {
                continue;
            };
            let Some(inner) = rest.strip_prefix('"') else {
                continue;
            };
            let Some(end) = inner.find('"') else { continue };
            let id = &inner[..end];
            if !html.contains(&format!("id=\"{id}\"")) {
                missing.push((line_no + 1, id.to_string()));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "app.js refers to ids the page does not have: {missing:?}"
    );
}

/// The page's strict rule: nothing is ever built as a string of markup. Every
/// name and value goes in through textContent, so a scan of the two scripts
/// keeps the rule true as the page grows.
#[test]
fn the_page_scripts_never_inject_markup() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for asset in ["src/web/assets/app.js", "src/web/assets/boot-error.js"] {
        let path = root.join(asset);
        let src =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        for forbidden in [
            ".innerHTML",
            ".outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "new Function(",
        ] {
            assert!(
                !src.contains(forbidden),
                "{asset} contains {forbidden:?}: the page is textContent only"
            );
        }
        // The script never fakes the insets: only the platform (or the
        // test's forced overrides) moves the --safe-* variables.
        assert!(
            !src.contains("--safe-"),
            "{asset} writes the safe-area variables itself"
        );
    }
}

/// The safe areas are one contract, testable from the data: the four
/// variables default to the platform insets, the page asks for them with
/// viewport-fit=cover (and the home-screen status style), every tab scrolls
/// inside the padded body so scrolled content never shows through the
/// status area, and the bottom bar, the modals and the video window keep
/// clear of all four edges.
#[test]
fn the_safe_areas_reach_every_edge_and_every_page() {
    let css = include_str!("assets/app.css").replace("\r\n", "\n");
    let css = css.as_str();
    let html = include_str!("assets/index.html");
    for side in ["top", "right", "bottom", "left"] {
        assert!(
            css.contains(&format!("--safe-{side}: env(safe-area-inset-{side}, 0px)")),
            "the {side} safe area is not a variable over the platform inset"
        );
    }
    assert!(
        html.contains("viewport-fit=cover"),
        "without viewport-fit=cover a notched phone reports no insets"
    );
    assert!(
        html.contains("apple-mobile-web-app-status-bar-style"),
        "the home-screen status style must stay for the standalone page"
    );
    // The body pads with all four and never scrolls itself.
    assert!(css.contains("padding-top: max(10px, var(--safe-top));"));
    assert!(css.contains("padding-left: max(10px, var(--safe-left));"));
    assert!(css.contains("padding-right: max(10px, var(--safe-right));"));
    assert!(css.contains("padding-bottom: calc(max(12px, var(--safe-bottom)) + var(--tabbar));"));
    assert!(css.contains("overflow: hidden;\n  display: flex;"));
    // Every tab scrolls inside itself, so nothing scrolls under the status
    // area; the settings panes do the same, and the Back bar sticks inside
    // the padded detail pane.
    assert!(css.contains(".page { flex: 1 1 auto; min-height: 0; overflow-y: auto; }"));
    assert!(css.contains(".settings-pane { min-width: 0; overflow-y: auto; min-height: 0; }"));
    let nav_at = css
        .find(".settings-nav {")
        .expect("the settings nav is styled");
    let nav = &css[nav_at..nav_at + 200];
    assert!(
        nav.contains("position: sticky;"),
        "the Back bar is not sticky"
    );
    // The fixed bottom bar and the full-viewport layers use all four.
    assert!(css.contains(
        "padding: 6px max(10px, var(--safe-right)) max(6px, var(--safe-bottom)) max(10px, var(--safe-left));"
    ));
    assert!(css.contains(
        "padding: max(10px, var(--safe-top)) max(10px, var(--safe-right)) max(10px, var(--safe-bottom)) max(10px, var(--safe-left));"
    ));
    assert!(css.contains("top: max(8px, var(--safe-top));"));
}

/// The bottom bar's own surface runs to the very bottom edge — the strip
/// under the buttons is the bar, never a strip of the page — the installed
/// home-screen app sizes its root with the fixed 100vh (iOS launches it one
/// status bar short on the dynamic unit), and the keyboard resizes the
/// content so the bar rides above it. A browser tab keeps the dynamic unit.
#[test]
fn the_bottom_bar_reaches_the_bottom_edge_and_the_installed_app_follows_100vh() {
    let css = include_str!("assets/app.css").replace("\r\n", "\n");
    let css = css.as_str();
    let html = include_str!("assets/index.html");
    // The bar: fixed on the bottom edge, its background and top border on
    // every pixel of it, the buttons inset above the home indicator as always.
    let bar_at = css.find(".tabbar {").expect("the bottom bar is styled");
    let bar = &css[bar_at..bar_at + 400];
    assert!(bar.contains("position: fixed;"), "the bar is fixed");
    assert!(
        bar.contains("bottom: 0;"),
        "the bar sits on the bottom edge"
    );
    assert!(
        bar.contains("background: var(--panel);"),
        "the bar's own background reaches the edge"
    );
    assert!(
        bar.contains("border-top: 1px solid var(--border);"),
        "the bar's top border"
    );
    assert!(
        bar.contains(
            "padding: 6px max(10px, var(--safe-right)) max(6px, var(--safe-bottom)) max(10px, var(--safe-left));"
        ),
        "the buttons stay inset above the home indicator, 6px floor and all"
    );
    // The installed app: standalone and fullscreen size the root with 100vh.
    let standalone_at = css
        .find("@media (display-mode: standalone), (display-mode: fullscreen) {")
        .expect("the installed app's media query");
    let standalone = &css[standalone_at..standalone_at + 300];
    assert!(
        standalone.contains("body { height: 100vh; }"),
        "the installed app sizes the root with the fixed 100vh"
    );
    // The browser tab keeps the dynamic unit: the base body rule still layers
    // 100dvh over 100vh, and the standalone rule only overrides it.
    assert!(
        css.contains("height: 100vh;\n  height: 100dvh;"),
        "a browser tab keeps the dynamic unit"
    );
    // The keyboard: the viewport resizes the content, so the bar rides above it.
    assert!(
        html.contains("interactive-widget=resizes-content"),
        "the viewport meta lets the keyboard resize the content"
    );
}

/// The Last Shot tiles: stacked while the tile is tall enough, one line
/// (label left, value right) when it is not — decided by measuring the tile
/// on screen, never by the phone model — with the value keeping its priority
/// and the label ellipsizing around it. The phone grid keeps a readable row
/// floor, so a squeezed page scrolls instead of crushing the tiles.
#[test]
fn the_short_tile_runs_one_line_and_the_value_keeps_priority() {
    let css = include_str!("assets/app.css");
    let js = include_str!("assets/app.js");
    // The one-line tile: a vertically centred flex row.
    let tight_at = css
        .find(".metric.tight {")
        .expect("the tight tile is styled");
    let tight = &css[tight_at..tight_at + 300];
    assert!(
        tight.contains("display: flex;"),
        "the tight tile is one line"
    );
    assert!(
        tight.contains("align-items: center;"),
        "the line is vertically centred"
    );
    // The label yields: it can shrink below its content and ellipsizes.
    let label_at = css
        .find(".metric.tight .metric-label {")
        .expect("the tight label is styled");
    let label = &css[label_at..label_at + 200];
    assert!(label.contains("flex: 0 1 auto;"), "the label yields");
    assert!(
        label.contains("min-width: 0;"),
        "the label shrinks below its content"
    );
    assert!(
        label.contains("text-overflow: ellipsis;"),
        "the long label ellipsizes"
    );
    // The value keeps its priority: it never shrinks by itself and sits at
    // the tile's right padding.
    let value_at = css
        .find(".metric.tight .metric-value {")
        .expect("the tight value is styled");
    let value = &css[value_at..value_at + 200];
    assert!(
        value.contains("flex: 0 0 auto;"),
        "the value never shrinks by itself"
    );
    assert!(
        value.contains("margin-left: auto;"),
        "the value sits at the tile's right padding"
    );
    // The decision is a measurement of the tile, and the value's font gives
    // way to the tile's box — never the reverse.
    assert!(
        js.contains("function fitMetricTiles()"),
        "app.js fits the tiles by measurement"
    );
    assert!(
        js.contains("classList.add(\"tight\")"),
        "the tight class is the one-line switch"
    );
    assert!(
        js.contains("getBoundingClientRect()"),
        "the fit measures the real boxes"
    );
    // It runs where the tiles' room moves: the render, the show, the resize
    // and the card level.
    assert!(
        js.matches("fitMetricTiles();").count() >= 4,
        "the fit runs from the render, the show, the resize and the card level"
    );
    // The phone grid's row floor and the scroll-instead-of-crush rule.
    assert!(
        css.contains("grid-auto-rows: minmax(30px, 1fr);"),
        "the phone tiles keep a readable row floor"
    );
    assert!(
        css.contains("#page-home > .grid, #page-home > .last-shot { flex-shrink: 0; }"),
        "the page scrolls for what does not fit instead of crushing"
    );
}

/// The video player is the page's own: no native controls attribute on any
/// video element, no full-screen or AirPlay affordance anywhere in the page,
/// and the icons stay inline SVG (strict CSP, no external assets).
#[test]
fn the_video_player_stays_a_page_player() {
    let html = include_str!("assets/index.html");
    let mut rest = html;
    let mut videos = 0;
    while let Some(at) = rest.find("<video") {
        rest = &rest[at + 1..];
        let Some(close) = rest.find('>') else { break };
        let tag = &rest[..close];
        videos += 1;
        assert!(
            !tag.to_ascii_lowercase().contains("controls"),
            "a video element must not use the native controls: {tag}"
        );
        assert!(
            !tag.to_ascii_lowercase().contains("fullscreen"),
            "a video element must not offer full screen: {tag}"
        );
    }
    assert!(videos >= 2, "the player carries one and a paired video");
    let js = include_str!("assets/app.js");
    for forbidden in ["Fullscreen", "fullscreen", "AirPlay", "airplay"] {
        assert!(
            !js.contains(forbidden),
            "app.js mentions {forbidden:?}: the player offers no full screen or AirPlay"
        );
    }
}

/// The page's frame numbers follow the clip being shown's own frame rate:
/// the Impact Vision clip is not the swing clip's, and counting it with
/// the shot's one rate showed the wrong frames and slider.
#[test]
fn the_pages_frame_rate_is_the_shown_clips_own() {
    let js = include_str!("assets/app.js");
    let Some(at) = js.find("function clipFps()") else {
        panic!("app.js has no clipFps()");
    };
    let body = js[at + "function clipFps()".len()..]
        .split("function ")
        .next()
        .unwrap_or("");
    assert!(
        body.contains("v.angle === videoAngle"),
        "clipFps must read the shown clip's entry: {body}"
    );
    assert!(
        body.contains("video.fps"),
        "clipFps must read the clip's own fps: {body}"
    );
}

/// Two regressions pinned together, both found on a real session:
/// the shot row's tap view is filled when the row is created, so a past
/// shot never opens empty (and a shot with no measured values says so), and
/// the short-landscape overlay only fills the single view, so the pair keeps
/// its two pictures side by side at 844x390.
#[test]
fn a_past_shot_tap_never_opens_empty_and_the_pair_keeps_two_pictures() {
    let js = include_str!("assets/app.js");
    assert!(
        js.contains("const details = element(\"div\", \"shot-details\");"),
        "the shot row's details node must exist from row creation, not on tap"
    );
    assert!(
        !js.contains("details: null,"),
        "a row with details null can never be filled before the first tap"
    );
    assert!(
        js.contains("No measured values for this shot."),
        "a shot with nothing measured must say so instead of opening empty"
    );
    assert!(
        js.contains("classList.add(\"paired\")") && js.contains("classList.remove(\"paired\")"),
        "the modal must carry .paired for the pair and lose it for the single view"
    );
    let css = include_str!("assets/app.css");
    assert!(
        css.contains(".video-modal:not(.paired) video {"),
        "the short-landscape overlay must not hit the pair's videos"
    );
    assert!(
        !css.contains(".video-modal video { position: absolute;"),
        "the unscoped overlay rule would stack the pair on top of itself"
    );
}

/// A page left open across a computer restart reconnects but keeps running
/// the script it loaded: the old behaviour would then never go away. The page
/// therefore compares the script the server serves with its own once per
/// successful state fetch (boot and reconnect) and reloads a single time per
/// change — the sessionStorage mark is what turns "a time" into "once".
#[test]
fn the_page_reloads_once_when_the_server_serves_a_new_script() {
    let js = include_str!("assets/app.js");
    assert!(
        js.contains("const RUNNING_SCRIPT"),
        "the running script must be captured at boot"
    );
    assert!(
        js.contains("reloadOnceForNewScript();"),
        "the check must run on every successful state fetch"
    );
    let start = js
        .find("async function fetchState()")
        .expect("fetchState exists");
    let end = start
        + js[start..]
            .find("function closeEvents")
            .expect("closeEvents");
    assert!(
        js[start..end].contains("reloadOnceForNewScript();"),
        "the reload check belongs inside fetchState, on boot and on reconnect"
    );
    assert!(
        js.contains("mlm2pro-script-reload"),
        "the once-mark is the sessionStorage key"
    );
    assert!(
        js.contains("location.reload()"),
        "a changed script reloads the page"
    );
}

/// The page's wait for a preparing clip: the first retry comes quickly (the
/// first request may have given up on a remux still running), then it backs
/// off to every 2 s. The pair probes and retries each clip on its own, so a
/// clip that needs a real conversion never holds back the other.
#[test]
fn a_preparing_clip_is_retried_quickly_then_slower_and_the_pair_never_waits() {
    let js = include_str!("assets/app.js");
    assert!(
        js.contains("prepAttempt === 0 ? 500 : 2000"),
        "the single view's first retry must be quick"
    );
    assert!(
        js.contains("attempt === 0 ? 500 : 2000"),
        "the pair's first retry must be quick"
    );
    let start = js
        .find("async function openVideoAuto(shot, want")
        .expect("openVideoAuto exists");
    let end = start
        + js[start..]
            .find("function render()")
            .expect("render exists");
    let pair_section = &js[start..end];
    assert!(
        pair_section.contains("const setClip = async (index, angle)"),
        "each clip of the pair must probe and retry on its own"
    );
    assert!(
        pair_section.contains("setClip(0, 1)") && pair_section.contains("setClip(1, 2)"),
        "both clips of the pair go through the per-clip path"
    );
    assert!(
        !pair_section.contains("const probes = await Promise.all"),
        "the pair must not gate both clips on one Promise of raw probes"
    );
}

/// The video window's own gestures: a swipe down closes it through the same
/// path as the ✕, a tap toggles play/pause through the same path as the round
/// button, and neither may drag the page behind or start Safari's
/// pull-to-refresh. The picture, its title and the black around them are the
/// touch surface; the scrub bar, its buttons and pills keep their own touch.
#[test]
fn the_video_window_swipes_closed_and_taps_toggle_play() {
    let js = include_str!("assets/app.js");
    let css = include_str!("assets/app.css");
    let html = include_str!("assets/index.html");

    // The swipe's release closes through closeVideo — the ✕'s own path — or
    // springs the picture home; nothing else may end the gesture.
    let up_start = js
        .find("$(\"video-modal\").addEventListener(\"pointerup\"")
        .expect("the swipe tracks pointerup on the modal");
    let up_end = up_start
        + js[up_start..]
            .find("$(\"video-modal\").addEventListener(\"pointercancel\"")
            .expect("the swipe tracks pointercancel too");
    let release = &js[up_start..up_end];
    assert!(
        release.contains("closeVideo();"),
        "a swipe past the threshold must close through closeVideo, the ✕'s path"
    );
    assert!(
        release.contains("springSwipeBack();"),
        "a swipe released short must spring the picture home"
    );

    // The close threshold sits in the requested 80-100 px band.
    assert!(
        js.contains("const SWIPE_CLOSE_PX = 90;"),
        "the swipe-close distance stays within 80-100 px"
    );

    // Vertical intent only, and one pointer at a time: a second finger is a
    // pinch and cancels the gesture instead of steering it.
    assert!(
        js.contains("dy > 0 && dy > Math.abs(dx)"),
        "only a clearly downward drag engages the swipe"
    );
    assert!(
        js.contains("cancelSwipeGesture();"),
        "a second finger (a pinch) must cancel the gesture"
    );

    // The controls keep their own touch: no gesture starts on the bar, its
    // buttons and pills, or the ✕.
    let guard_start = js
        .find("function swipeCanStart(target)")
        .expect("the swipe has a start-target guard");
    let guard_end = guard_start
        + js[guard_start..]
            .find("\n}")
            .expect("the guard function closes");
    let guard = &js[guard_start..guard_end];
    assert!(
        guard.contains("#video-bottom"),
        "no swipe may start on the control bar"
    );
    assert!(guard.contains("button"), "no swipe may start on a button");
    assert!(
        guard.contains("input"),
        "no swipe may start on the scrubber"
    );

    // The tap is the play button's path, and the pair stays in step.
    assert!(
        js.contains("function toggleVideoPlayback()"),
        "the tap and the round button share one play/pause path"
    );
    assert!(
        js.contains("videos.some((video) => video.paused)"),
        "the pair starts or pauses together, never splitting"
    );
    assert!(
        js.contains("$(\"video\").addEventListener(\"click\", videoTapped);")
            && js.contains("$(\"video-b\").addEventListener(\"click\", videoTapped);"),
        "a tap on either picture of the pair toggles playback"
    );
    assert!(
        js.contains("if (swipeMoved) return;"),
        "a movement past the slop must not read as a tap"
    );

    // The page behind stays put: no browser gesture under the picture, and
    // the scroll lock also stops overscroll and Safari's pull-to-refresh. The
    // touch-action none sits on the swipe surfaces (picture, pair, title) and
    // deliberately not on the control bar, so the scrubber still drags.
    assert!(
        css.contains(".video-modal video,")
            && css.contains(".video-pair,")
            && css.contains(".video-title {")
            && css.contains("touch-action: none;"),
        "the picture, pair and title must carry touch-action none"
    );
    assert!(
        css.contains("html.page-locked { overflow: hidden; overscroll-behavior: none; }"),
        "the scroll lock must also stop overscroll / pull-to-refresh"
    );

    // The flash node exists in the page and is drawn by the stylesheet —
    // nothing is ever injected (the page's textContent-only rule).
    assert!(
        html.contains("id=\"video-flash\""),
        "the play/pause flash node must exist in the page"
    );
    assert!(
        css.contains(".video-flash") && css.contains("@keyframes video-flash-pop"),
        "the flash must be styled and animated by the stylesheet"
    );
}

/// The card levels the script cycles through and the styles that draw them
/// are one contract: a level the CSS does not know would paint the Full page
/// under a Compact or Dots name, and a style for a level the script never
/// offers would be dead code.
#[test]
fn the_card_levels_match_the_styles_that_draw_them() {
    let js = include_str!("assets/app.js");
    let css = include_str!("assets/app.css");
    let start = js
        .find("const CARD_LEVELS = [")
        .expect("app.js declares the card levels");
    let end = js[start..].find(']').expect("the level list closes");
    let mut offered = Vec::new();
    let mut rest = &js[start..start + end];
    while let Some(at) = rest.find('"') {
        rest = &rest[at + 1..];
        let Some(close) = rest.find('"') else { break };
        offered.push(rest[..close].to_owned());
        rest = &rest[close + 1..];
    }
    assert_eq!(offered, vec!["full", "compact", "dots"]);

    let mut rest = css;
    let mut styled = Vec::new();
    while let Some(at) = rest.find("data-cards=\"") {
        rest = &rest[at + "data-cards=\"".len()..];
        let name: String = rest.chars().take_while(|c| *c != '"').collect();
        rest = &rest[name.len()..];
        if !styled.contains(&name) {
            styled.push(name);
        }
    }
    assert!(!styled.is_empty(), "app.css styles the card levels");
    for name in &styled {
        assert!(
            offered.contains(name),
            "app.css styles a card level the page never offers: {name}"
        );
    }
    for needed in ["compact", "dots"] {
        assert!(
            styled.contains(&needed.to_string()),
            "app.css never styles the {needed} level"
        );
    }
}

#[test]
fn the_https_handoff_opens_only_when_the_secure_side_answers() {
    let js = include_str!("assets/app.js");
    let css = include_str!("assets/app.css");
    let server = include_str!("server.rs");
    let dto = include_str!("dto.rs");

    // The offer exists only on the plain-HTTP page, and only when the
    // computer says the secure half is answering. The HTTP-only page keeps
    // its plain refusal: no link, no code request.
    assert!(
        js.contains("location.protocol === \"http:\" && !!state && state.https_available === true"),
        "the handoff link is a plain-HTTP-page offer gated on https_available"
    );
    let helper_start = server
        .find("fn https_available(&self) -> bool")
        .expect("the server decides https_available");
    let helper = &server[helper_start..helper_start + 400];
    assert!(
        helper.contains("WebTlsMode::HttpOnly") && helper.contains("tls_config().is_some()"),
        "https_available refuses in HTTP-only mode and without a certificate"
    );
    assert!(
        dto.contains("pub https_available: bool"),
        "the read model carries the flag to the page"
    );

    // The code is asked for on the tap, never rendered into the page ahead
    // of time: the button POSTs first and builds the link from the answer.
    let open_start = js
        .find("async function openOverHttps(button)")
        .expect("the page has the handoff opener");
    let exchange_start = js[open_start..]
        .find("async function exchangeHandoff")
        .map(|at| open_start + at)
        .expect("the page has the handoff exchange");
    let open = &js[open_start..exchange_start];
    assert!(
        open.contains("method: \"POST\"") && open.contains("\"/api/handoff\""),
        "the code is requested with a POST when the link is tapped"
    );
    assert!(
        open.contains("body.code") && open.contains("https://${location.host}/#handoff-"),
        "the link is built from the freshly requested code, on the same host"
    );

    // A secure locked row over plain HTTP, and the HTTPS-only update hint,
    // both carry the offer; the phone is told, next to the link, that it
    // may warn once about the self-signed certificate.
    assert!(
        js.contains("field.secure && httpsHandoffAvailable()"),
        "a secure locked row offers the handoff over plain HTTP"
    );
    assert!(
        js.contains("Continue over HTTPS to update"),
        "the HTTPS-only update hint offers the handoff too"
    );
    assert!(
        js.contains("self-signed certificate"),
        "the one-time certificate warning is noted beside the link"
    );
    assert!(
        css.contains(".https-handoff"),
        "the page styles the handoff link"
    );

    // The fragment is distinct from the pairing code's digits, is spent only
    // on the secure scheme, and leaves the address before anything runs.
    assert!(
        js.contains("^#handoff-([0-9a-f]{64})-(home|shots|settings)$"),
        "the handoff fragment carries the code and the view, distinct from the pairing digits"
    );
    assert!(
        js.contains("location.protocol === \"https:\""),
        "the fragment is spent only on the secure scheme"
    );
    let boot_start = js.find("(async () => {").expect("the page boots");
    let boot = &js[boot_start..boot_start + js[boot_start..].find("})()").unwrap()];
    let replace = boot
        .find("history.replaceState")
        .expect("the boot clears the address");
    let spend = boot
        .find("await exchangeHandoff(handoff[1], handoff[2])")
        .expect("the boot spends the code");
    assert!(
        replace < spend,
        "the code leaves the address before the exchange runs"
    );

    // An expired or spent code lands on the normal pairing screen with a
    // plain message: no separate error page, no silent retry.
    assert!(
        js.contains("showPair(body.error || \"That link has expired or was already used. Pair this device again.\")"),
        "a dead code lands on the pairing screen with a plain message"
    );

    // The route sits before the authorized gate: the secure half spends a
    // code without a session yet, and both halves keep the page's own
    // Origin and JSON-POST checks.
    let route = server
        .find("if path == \"/api/handoff\"")
        .expect("the server routes the handoff");
    let gate = server
        .find("if !self.authorized(req.headers())")
        .expect("the server has the authorized gate");
    assert!(
        route < gate,
        "the handoff route runs before the session gate: the exchange has no session yet"
    );
    let handler_start = server
        .find("async fn handoff(self, req: Request<Incoming>)")
        .expect("the server has the handoff handler");
    let handler_end = server[handler_start..]
        .find("async fn action(self, req: Request<Incoming>)")
        .map(|at| handler_start + at)
        .expect("the handoff handler ends before the action handler");
    let handler = &server[handler_start..handler_end];
    assert!(
        handler.contains("net::origin_allowed(req.headers(), self.secure)"),
        "the handoff keeps the Origin check of the page's own scheme"
    );
    assert!(
        handler.contains("session_cookie_value(true, &token)"),
        "the exchange answers with the Secure cookie"
    );

    // The code, the token and the address never reach the log: nothing in
    // the handoff handler formats anything — every logged line is a plain
    // string that names the event and nothing else.
    assert!(
        !handler.contains("format!"),
        "the handoff logs never interpolate the code, the token or the address"
    );
}

/// The whole handoff over the wire: a plain-HTTP device asks for its code,
/// the HTTPS side spends it for a Secure session on the same device record,
/// and the rules hold — single use, no code for an unpaired caller, no code
/// from another site's Origin, and no offer at all when the secure half
/// cannot answer.
#[tokio::test]
async fn the_handoff_continues_a_plain_session_over_https() {
    let harness =
        start_harness_in_mode("handoff-e2e", crate::settings::WebTlsMode::HttpsFallback).await;
    let plain = client();
    let http_cookie = pair(&harness).await;
    // The first plain read builds the snapshot, which asks whether HTTPS can
    // answer: that is when the certificate is made on the spot.
    let tbase = tls_base(&harness);
    let secure = tls_client(&harness);

    // The plain page is told the secure half answers.
    let state = plain
        .get(harness.url("/api/state"))
        .header(COOKIE, &http_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(state.status(), reqwest::StatusCode::OK);
    assert!(
        state
            .text()
            .await
            .unwrap()
            .contains("\"https_available\":true"),
        "the plain page is told HTTPS is available"
    );

    // An unpaired caller cannot ask for a code.
    let unauthed = plain
        .post(harness.url("/api/handoff"))
        .header(ORIGIN, harness.base.clone())
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthed.status(), reqwest::StatusCode::UNAUTHORIZED);

    // The paired device asks for its code, from the page's own Origin.
    let issued = plain
        .post(harness.url("/api/handoff"))
        .header(COOKIE, &http_cookie)
        .header(ORIGIN, harness.base.clone())
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(issued.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = issued.json().await.unwrap();
    let code = body["code"].as_str().expect("the code");
    assert_eq!(
        code.len(),
        64,
        "the code is high-entropy, not a pairing code"
    );
    assert!(
        code.bytes().all(|b| b.is_ascii_hexdigit()),
        "the code is hex, unlike the pairing digits"
    );

    // The HTTPS side spends it for a Secure session: no cookie needed, only
    // the code and this page's own Origin.
    let spent = secure
        .post(format!("{tbase}/api/handoff"))
        .header(ORIGIN, tbase.clone())
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(spent.status(), reqwest::StatusCode::OK);
    let secure_cookie = spent
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .find_map(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("the secure cookie")
        .to_string();
    assert!(
        secure_cookie.starts_with("__Host-"),
        "the Secure cookie keeps its __Host- name"
    );

    // The Secure session works over HTTPS, and the plain session keeps
    // working over HTTP: one device record, both schemes.
    let over_tls = secure
        .get(format!("{tbase}/api/state"))
        .header(COOKIE, &secure_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(over_tls.status(), reqwest::StatusCode::OK);
    let over_http = plain
        .get(harness.url("/api/state"))
        .header(COOKIE, &http_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(over_http.status(), reqwest::StatusCode::OK);

    // The code is single use: spending it again is refused with the plain
    // message the page shows on the pairing screen.
    let again = secure
        .post(format!("{tbase}/api/handoff"))
        .header(ORIGIN, tbase.clone())
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), reqwest::StatusCode::UNAUTHORIZED);
    let again_body: serde_json::Value = again.json().await.unwrap();
    assert_eq!(
        again_body["error"].as_str(),
        Some("That link has expired or was already used.")
    );

    // An unknown code meets the same refusal.
    let unknown = secure
        .post(format!("{tbase}/api/handoff"))
        .header(ORIGIN, tbase.clone())
        .json(&serde_json::json!({ "code": "0".repeat(64) }))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), reqwest::StatusCode::UNAUTHORIZED);

    // The Origin check holds on the plain half too: another site cannot
    // drive it, code or no code.
    let wrong_origin = plain
        .post(harness.url("/api/handoff"))
        .header(COOKIE, &http_cookie)
        .header(ORIGIN, "https://evil.example")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_origin.status(), reqwest::StatusCode::FORBIDDEN);

    // With the connection choice on HTTP-only, the offer disappears: the
    // page is never told HTTPS is available.
    harness
        .ctx
        .update_settings(|s| s.web.tls = crate::settings::WebTlsMode::HttpOnly);
    let fresh = client();
    let plain_state = fresh
        .get(harness.url("/api/state"))
        .header(COOKIE, &http_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(plain_state.status(), reqwest::StatusCode::OK);
    assert!(
        plain_state
            .text()
            .await
            .unwrap()
            .contains("\"https_available\":false"),
        "HTTP-only mode offers no handoff"
    );
}

/// The HEVC no-frame watchdog judges the pair, not only the first clip: a
/// stuck picture in either clip is a failure, and the second clip is only
/// judged once it actually has a src — one still preparing has its own
/// retries and must not trigger the fallback.
#[test]
fn the_hevc_watchdog_judges_both_clips_of_the_pair() {
    // A Windows checkout writes the assets with CRLF; the scan is LF-based.
    let js = include_str!("assets/app.js").replace("\r\n", "\n");
    let start = js
        .find("function startHevcWatchdog()")
        .expect("the page has the HEVC watchdog");
    let end = start + js[start..].find("\n}\n").expect("the watchdog ends");
    let body = &js[start..end];
    assert!(
        body.contains("stuck($(\"video\"))"),
        "the watchdog judges the first clip"
    );
    assert!(
        body.contains("second.hasAttribute(\"src\")") && body.contains("videoPaired"),
        "the watchdog judges the second clip of the pair, once it has a src"
    );
    assert!(
        body.contains("hevcFallback();"),
        "a stuck picture in either clip falls back once"
    );
}

/// The hotkey remote's stuck-key rules on the page: the press handler
/// captures the pointer (a slide-off never leaves a key down), holds are
/// tracked per pointer id (a second finger cannot strand the first), the
/// release waits for the press in flight (a quick tap cannot release before
/// the press lands), and a refused release is never silently treated as
/// released.
#[test]
fn the_remote_press_captures_and_the_release_waits_for_it() {
    // A Windows checkout writes the assets with CRLF; the scans are LF-based.
    let js = include_str!("assets/app.js").replace("\r\n", "\n");
    let start = js
        .find("function remotePressStart(card, pointerId)")
        .expect("remotePressStart exists");
    let end = start
        + js[start..]
            .find("function remoteDragStart")
            .expect("the block ends");
    let body = &js[start..end];
    assert!(
        body.contains("remoteHolds.set(pointerId, entry)"),
        "each pointer's hold is its own entry"
    );
    assert!(
        body.contains("entry.pending = action("),
        "the press keeps its in-flight promise"
    );
    assert!(
        body.contains("Promise.resolve(entry.pending)") && body.contains("remoteRelease"),
        "the release waits for the press in flight before it goes"
    );
    assert!(
        body.contains("if (!res.ok) remoteShowNotice(res.error);"),
        "a refused release shows its reason instead of passing for released"
    );
    // The non-edit press handler captures the pointer: a slide-off still
    // delivers the release to the button, so a held key never stays down.
    let card_btn = js
        .find("function remoteCardButton(r, card, group)")
        .expect("remoteCardButton exists");
    let card_btn_end = card_btn
        + js[card_btn..]
            .find("function remoteGroup")
            .expect("it ends");
    let handler = &js[card_btn..card_btn_end];
    let press_at = handler
        .find("remotePressStart(card, ev.pointerId);")
        .expect("the non-edit press handler exists");
    let before = &handler[..press_at];
    assert!(
        before
            .rfind("btn.setPointerCapture(ev.pointerId);")
            .is_some()
            && before.rfind("btn.setPointerCapture(ev.pointerId);")
                > before.rfind("ev.preventDefault();"),
        "the press captures the pointer so the release always lands"
    );
}

/// The remote's follow-mode edits name a layout: with nothing picked, the
/// page edits against the built-in follow mode resolves to (the operations
/// refuse the empty string), and the key sheet's modifier toggles live
/// outside the render so they stay selected across its re-renders.
#[test]
fn the_remote_edits_name_a_layout_and_the_modifiers_stick() {
    let js = include_str!("assets/app.js").replace("\r\n", "\n");
    let js = js.as_str();
    let start = js
        .find("function remoteLayoutId(r)")
        .expect("remoteLayoutId exists");
    let end = start
        + js[start..]
            .find("function remoteCardPatch")
            .expect("it ends");
    assert!(
        js[start..end].contains("r.follow_id"),
        "follow mode edits against the resolved built-in id, not \"\""
    );
    // The key sheet reads and writes the shared toggle list.
    let start = js
        .find("function renderKeySheet(sheet, r)")
        .expect("renderKeySheet exists");
    let end = start + js[start..].find("\n}\n").expect("it ends");
    let body = js[start..end].replace("\r\n", "\n");
    assert!(
        body.contains("remoteKeyMods.includes(mod)"),
        "the toggles are drawn from the shared list"
    );
    assert!(
        !body.contains("let modList"),
        "a local list would reset the toggles on every re-render"
    );
    assert!(
        body.contains("[...remoteKeyMods, spec]"),
        "the combo is built from the toggles that stay selected"
    );
}

/// A release must land even when the card no longer resolves in the active
/// layout: the layout changed while the card was held, and a refused
/// release would strand the key down.
#[test]
fn a_remote_release_lands_even_when_the_card_is_gone() {
    let dir = std::env::temp_dir().join(format!(
        "mlm2pro-remote-release-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let _cleanup = DirGuard(dir.clone());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(dir.clone(), tx);
    let clock = crate::remote::inject::fakes::FakeClock::default();
    let inj = crate::remote::inject::fakes::FakeInjector::new(clock);
    let events = inj.events();
    let ctrl = std::sync::Arc::new(
        crate::remote::RemoteController::spawn(Box::new(inj)).expect("the fake backend"),
    );
    ctx.set_remote_for_test(ctrl);
    ctx.update_settings(|s| {
        s.remote.enabled = true;
        s.remote.active_layout = "general".to_string();
    });
    ctx.set_simulator(Some(SimulatorTarget {
        simulator: FoundSimulator::GsPro,
        label: "GSPro".to_string(),
        addr: "127.0.0.1".to_string(),
        port: 921,
        owner_pid: 0,
    }));
    // The hold card goes down while the layout has it.
    crate::web::actions::apply(
        &ctx,
        Action::RemotePress {
            card: "fast_forward".to_string(),
            slot: crate::remote::DeviceSlot::PhonePortrait,
        },
        false,
    )
    .expect("the press lands");
    // The layout changes under the held card: it no longer resolves.
    ctx.update_settings(|s| s.remote.active_layout = "putting".to_string());
    // The release still lands — by the action, not by a card that is gone.
    crate::web::actions::apply(
        &ctx,
        Action::RemoteRelease {
            card: "fast_forward".to_string(),
            slot: crate::remote::DeviceSlot::PhonePortrait,
        },
        false,
    )
    .expect("the release must not refuse on a card the layout lost");
    assert!(
        events.steps().iter().any(|(_, up)| *up),
        "the held key was released: {:?}",
        events.steps()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Removes a temp dir on drop (the tests' temp folders never outlive the run).
struct DirGuard(std::path::PathBuf);
impl Drop for DirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The card sheet's rows keep their own controls: the "Show label" switch
/// sits in its own row (it used to land in the Key row's value cell), and
/// the Hold key row shows the real SendAfter key (never a placeholder word).
#[test]
fn the_card_sheet_rows_keep_their_own_controls() {
    let js = include_str!("assets/app.js");
    assert!(
        js.contains("remoteRow(\"Show label\", remoteSwitch("),
        "the Show label switch belongs to its own row"
    );
    assert!(
        !js.contains("fields.querySelector(\".remote-row .rc-val\")"),
        "the first-row lookup that put the switch in the Key row is gone"
    );
    assert!(
        js.contains("remoteKeyText(card.hold_key || \"\")"),
        "the Hold key row shows the real SendAfter key"
    );
    assert!(
        !js.contains("remoteKeyText(card.default_key ? \"ctrl+m\" : \"space\")"),
        "the placeholder hold-key label is gone"
    );
    // One icon form is written: the bare name, never the `user/` prefix.
    assert!(
        !js.contains("{ icon: `user/${name}` }"),
        "the page writes the bare icon name"
    );
}

/// The collapsed Shots row shows a club pill plus Carry, Total and Ball
/// Speed; the shot number and the time live in the expanded view only.
#[test]
fn the_collapsed_shot_row_has_pill_and_stats_and_the_meta_is_expanded_only() {
    let js = include_str!("assets/app.js");
    let css = include_str!("assets/app.css");
    for needle in [
        "function shotClubCode(",
        "function fillShotStats(",
        "element(\"span\", \"club-pill\")",
        "[\"Carry\", \"carry\"",
        "[\"Total\", \"total\"",
        "[\"Ball\", \"ball_speed\"",
        "row.meta.hidden = row.details.hidden;",
    ] {
        assert!(js.contains(needle), "app.js lacks {needle:?}");
    }
    let at = js.find("function fillShotStats(").expect("fillShotStats");
    let stats = js[at..].split("\nfunction ").next().unwrap_or("");
    assert!(!stats.contains("shot.number") && !stats.contains("toLocaleTimeString"));
    assert!(js.contains(
        "`Shot #${shot.number} · ${new Date(shot.created_at * 1000).toLocaleTimeString()}`"
    ));
    assert!(
        !js.contains("row.sub.textContent"),
        "the old sub line is gone"
    );
    assert!(css.contains(".club-pill") && css.contains(".shot-meta[hidden]"));
}

/// The scrub bar maps onto the clip's real playable time and clamps: the
/// seek target never comes from fps*time alone, so a frame rate that differs
/// from the file's cannot aim past the end.
#[test]
fn the_scrub_bar_maps_onto_the_playable_duration_and_clamps() {
    let js = include_str!("assets/app.js");
    for needle in [
        "function playableEnd(video)",
        "seekable.end(seekable.length - 1)",
        "function scrubFrames(end, fps)",
        "function frameSeconds(frame, frames, end)",
        "function secondsFrame(time, frames, end)",
        "Math.min((f + 0.5) / (frames + 1) * end, Math.max(0, end - 0.001))",
        "video.currentTime = frameSeconds(frame, frames, end);",
        "secondsFrame(video.currentTime, frames, end)",
    ] {
        assert!(js.contains(needle), "app.js lacks {needle:?}");
    }
    assert!(
        !js.contains("(frame + 0.5) / clipFps()"),
        "old fps-only seek maths is back"
    );
}

#[tokio::test]
async fn the_design_style_travels_in_the_appearance_table() {
    use crate::settings::DesignStyle;
    let (ctx, _rx, _guard) = context("design-style");
    let mut settings = ctx.get_settings();
    let expected = [
        (DesignStyle::LiquidSlate, "liquid-slate"),
        (DesignStyle::NordicPrecision, "nordic-precision"),
        (DesignStyle::TourBroadcast, "tour-broadcast"),
        (DesignStyle::ObsidianGlass, "obsidian-glass"),
        (DesignStyle::SoftStudio, "soft-studio"),
        (DesignStyle::TacticalPro, "tactical-pro"),
    ];
    assert_eq!(expected.len(), DesignStyle::ALL.len());
    let js = include_str!("assets/app.js");
    for (style, slug) in expected {
        settings.application_settings.design_style = style;
        let appearance = super::dto::appearance_dto(&settings);
        let json = serde_json::to_value(&appearance).unwrap();
        assert_eq!(json["pc"]["designStyle"], slug);
        assert!(
            js.contains(&format!("id: \"{slug}\"")),
            "{slug} missing in app.js"
        );
    }
}

#[test]
fn the_styles_and_the_liquid_glass_are_live_css_with_a_solid_fallback() {
    let css = include_str!("assets/app.css");
    for slug in [
        "nordic-precision",
        "tour-broadcast",
        "obsidian-glass",
        "soft-studio",
        "tactical-pro",
    ] {
        assert!(
            css.contains(&format!("html[data-style=\"{slug}\"]")),
            "{slug}"
        );
    }
    for token in [
        "--glass-bg:",
        "--glass-bg-strong:",
        "--glass-edge:",
        "--glass-blur:",
        "--glass-saturate:",
    ] {
        assert!(css.contains(token), "{token}");
    }
    assert!(css.contains("html[data-glass=\"1\"] .tabbar"));
    assert!(css.contains("border-radius: 999px"));
    assert!(css.contains("inset 0 1px 0 var(--glass-edge)"));
    let reduced = css
        .split("@media (prefers-reduced-transparency: reduce)")
        .nth(1)
        .expect("reduced-transparency fallback");
    let reduced = &reduced[..reduced.find("@supports").unwrap_or(reduced.len())];
    assert!(
        reduced.contains("--glass-bg: var(--card)") && reduced.contains("backdrop-filter: none")
    );
    assert!(css.contains("@supports not ((backdrop-filter: blur(1px))"));
}

#[test]
fn the_page_css_outside_the_root_block_has_no_colour_literals() {
    let css = include_str!("assets/app.css");
    let mut bad = Vec::new();
    for (n, line) in css.lines().enumerate() {
        let t = line.trim_start();
        // The root block and the category tiles define the palette's defaults.
        if t.starts_with("--") {
            continue;
        }
        let b = t.as_bytes();
        let hex = (0..b.len()).any(|i| {
            b[i] == b'#'
                && b.get(i + 1..i + 4)
                    .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit))
                && t.contains(':')
                && !t.starts_with('#')
                && !t[..i].ends_with(|c: char| c.is_alphanumeric())
        });
        if hex || t.contains("rgba(") || t.contains("rgb(") {
            bad.push((n + 1, t.to_string()));
        }
    }
    assert!(bad.is_empty(), "colour literals in app.css: {bad:?}");
}

#[test]
fn the_phone_follows_the_pc_style_or_keeps_its_own() {
    let js = include_str!("assets/app.js");
    let html = include_str!("assets/index.html");
    // Follow PC is the stored default and the fallback; the six styles are listed.
    assert!(js.contains("style: raw && typeof raw.style === \"string\" ? raw.style : \"pc\""));
    assert!(js.contains("function resolveStyle(look, appearance)"));
    assert!(js.contains("appearance.pc.designStyle"));
    assert!(js.contains("{ value: \"pc\", label: \"Follow PC\" }"));
    for label in [
        "Liquid Slate",
        "Nordic Precision",
        "Tour Broadcast",
        "Obsidian Glass",
        "Soft Studio",
        "Tactical Pro",
    ] {
        assert!(js.contains(&format!("label: \"{label}\"")), "{label}");
    }
    assert!(js.contains("document.documentElement.dataset.style = resolved.style"));
    assert!(js.contains("function applyGlassTokens("));
    assert!(html.contains("id=\"device-style\"") && html.contains("id=\"device-style-value\""));
    // The device's choice lives in the device-look store, never in a PC write.
    let block = js.split("function resolveStyle").nth(1).unwrap();
    let block = &block[..block
        .find("function saveDeviceLook")
        .unwrap_or(block.len())
        .min(900)];
    assert!(!block.contains("action("));
}

#[test]
fn the_tablet_home_and_settings_stay_compact_and_clip_with_an_ellipsis() {
    let css = include_str!("assets/app.css");
    let js = include_str!("assets/app.js");
    // Putting takes the second row alone instead of leaving an empty cell.
    assert!(css.contains("#putting-card:last-child:nth-child(odd) { grid-column: 1 / -1; }"));
    // An empty Last Shot stays compact, and app.js marks it.
    assert!(css.contains(".last-shot.empty .metrics { min-height: 0;"));
    assert!(js.contains("classList.toggle(\"empty\", !last)"));
    // Long settings values end in an ellipsis, never mid-word.
    let plain = css
        .split(".set-plain {")
        .nth(1)
        .expect("the plain value rule");
    let plain = plain.split('}').next().unwrap();
    for needle in [
        "overflow: hidden",
        "text-overflow: ellipsis",
        "white-space: nowrap",
        "min-width: 0",
    ] {
        assert!(plain.contains(needle), "{needle}");
    }
    // The This Phone subtitle names the resolved brightness for Follow PC.
    assert!(js.contains("Follow PC (${word})"));
}

/// W5: with the hotkey remote on and no simulator connected (or the unnamed
/// fallback), the page's Remote tab used to get four views with no groups
/// and drew an empty page. Every version now carries the cards, and a press
/// is still refused with a state reason until a simulator is connected.
#[test]
fn the_remote_page_has_its_cards_with_no_simulator_connected() {
    let (ctx, _rx, _guard) = context("remote-no-sim");
    ctx.update_settings(|s| s.remote.enabled = true);
    let remote = super::dto::snapshot(&ctx).remote;
    assert!(remote.enabled);
    assert!(remote.simulator.is_none());
    assert_eq!(remote.views.len(), 4);
    for view in &remote.views {
        let cards: usize = view.groups.iter().map(|g| g.cards.len()).sum();
        assert!(
            cards > 0,
            "{} has no cards with nothing connected",
            view.slot
        );
    }
    // The layout menu's rows are there too.
    assert!(!remote.layouts.is_empty());
    // A press refuses with the state reason, never a press of a guessed key.
    let refusal =
        super::actions::remote_card(&ctx, crate::remote::DeviceSlot::PhonePortrait, "club_up")
            .expect_err("a press with nothing connected is refused");
    assert!(
        refusal.message.contains("No simulator"),
        "unexpected refusal: {}",
        refusal.message
    );
}

/// What the page draws of the Remote tab, with the keys and the hold they
/// send left out (those are the simulator's): groups, cards, labels, icons,
/// sizes, colours, the layout rows.
fn remote_shape(remote: &super::dto::RemoteDto) -> Vec<String> {
    let mut shape: Vec<String> = remote
        .layouts
        .iter()
        .map(|l| format!("row {} {} {}", l.id, l.name, l.active))
        .collect();
    shape.push(format!("follow {}", remote.follow_id));
    for view in &remote.views {
        shape.push(format!("view {} {}", view.slot, view.aim));
        for group in &view.groups {
            shape.push(format!(
                "group {} {} {}",
                group.id, group.label, group.is_aim
            ));
            for card in &group.cards {
                shape.push(format!(
                    "card {} {} {} {} {} {} {}",
                    card.action,
                    card.label,
                    card.icon,
                    card.size,
                    card.color,
                    card.show_label,
                    card.changed
                ));
            }
        }
    }
    shape
}

fn simulator_target(found: FoundSimulator) -> SimulatorTarget {
    SimulatorTarget {
        simulator: found,
        label: "Simulator".to_string(),
        addr: "127.0.0.1".to_string(),
        port: 921,
        owner_pid: 0,
    }
}

/// H1: the simulator choice and the layout are separate. The page's Remote
/// tab draws the same layout for every simulator (and for none): the same
/// groups, cards, labels, icons and sizes; only the key of a card — and
/// whether it is disabled — follows the connected simulator.
#[test]
fn the_remote_page_layout_is_the_same_for_every_simulator() {
    let all = [
        FoundSimulator::GsPro,
        FoundSimulator::InfiniteTees,
        FoundSimulator::MuniGolf,
        FoundSimulator::MaxBogey,
        FoundSimulator::PureplayConnect,
        FoundSimulator::PureplayOpenConnect,
        FoundSimulator::Generic,
        FoundSimulator::Tester,
    ];
    let (ctx, _rx, _guard) = context("remote-same-layout");
    ctx.update_settings(|s| s.remote.enabled = true);
    let none = super::dto::snapshot(&ctx).remote;
    let expected = remote_shape(&none);
    assert!(expected.len() > 40, "the shared layout has its cards");
    assert_eq!(none.follow_id, "general");
    for found in all {
        ctx.set_simulator(Some(simulator_target(found)));
        let remote = super::dto::snapshot(&ctx).remote;
        assert_eq!(remote_shape(&remote), expected, "{found:?}");
    }
    ctx.set_simulator(None);
    assert_eq!(remote_shape(&super::dto::snapshot(&ctx).remote), expected);
}

/// H1: a card the connected simulator has no key for stays in its place,
/// disabled, with the reason; the cards it has a key for are enabled.
#[test]
fn a_card_without_a_key_on_the_connected_simulator_is_disabled_not_hidden() {
    let (ctx, _rx, _guard) = context("remote-disabled");
    ctx.update_settings(|s| s.remote.enabled = true);
    let card = |remote: &super::dto::RemoteDto, action: &str| {
        let view = &remote.views[0];
        view.groups
            .iter()
            .flat_map(|g| g.cards.iter())
            .find(|c| c.action == action)
            .unwrap_or_else(|| panic!("{action} is in the layout"))
            .clone()
    };
    // Nothing connected: every card disabled, the reason says to connect.
    let remote = super::dto::snapshot(&ctx).remote;
    let club_up = card(&remote, "club_up");
    assert!(!club_up.has_key);
    assert!(club_up
        .disabled_reason
        .as_deref()
        .unwrap()
        .contains("Connect"));
    // GSPro has a key for club up, MaxBogey has none (same card, disabled).
    ctx.set_simulator(Some(simulator_target(FoundSimulator::GsPro)));
    let remote = super::dto::snapshot(&ctx).remote;
    let club_up = card(&remote, "club_up");
    assert!(club_up.has_key && club_up.disabled_reason.is_none());
    assert_eq!(club_up.key.as_deref(), Some("i"));
    ctx.set_simulator(Some(simulator_target(FoundSimulator::MaxBogey)));
    let remote = super::dto::snapshot(&ctx).remote;
    let club_up = card(&remote, "club_up");
    assert!(!club_up.has_key);
    assert!(club_up
        .disabled_reason
        .as_deref()
        .unwrap()
        .contains("no keyboard shortcut"));
    assert_eq!(card(&remote, "mulligan").key.as_deref(), Some("m"));
    // Infinite Tees publishes none: every card is disabled and says so.
    ctx.set_simulator(Some(simulator_target(FoundSimulator::InfiniteTees)));
    let remote = super::dto::snapshot(&ctx).remote;
    for view in &remote.views {
        for card in view.groups.iter().flat_map(|g| g.cards.iter()) {
            assert!(!card.has_key, "{}", card.action);
            assert!(card
                .disabled_reason
                .as_deref()
                .unwrap()
                .contains("publishes no keyboard shortcuts"));
        }
    }
}

/// H1: what a press on the page sends is the connected simulator's key for
/// the card's action — the page's click goes through `RemotePress`, exactly
/// as the button's handler posts it. A card the simulator has no key for is
/// refused, never sent as another key.
#[test]
fn a_press_on_the_page_sends_the_connected_simulators_key() {
    use crate::remote::inject::KeyStep;
    use crate::remote::keys::{KeyTok, Mod};
    let table: &[(FoundSimulator, &str, &[KeyStep])] = &[
        (
            FoundSimulator::GsPro,
            "mulligan",
            &[KeyStep::Mod(Mod::Control), KeyStep::Key(KeyTok::M)],
        ),
        (
            FoundSimulator::MaxBogey,
            "mulligan",
            &[KeyStep::Key(KeyTok::M)],
        ),
        (
            FoundSimulator::MuniGolf,
            "mulligan",
            &[KeyStep::Key(KeyTok::M)],
        ),
        (
            FoundSimulator::PureplayConnect,
            "mulligan",
            &[KeyStep::Mod(Mod::Control), KeyStep::Key(KeyTok::M)],
        ),
        (
            FoundSimulator::GsPro,
            "scorecard",
            &[KeyStep::Key(KeyTok::T)],
        ),
        (
            FoundSimulator::MuniGolf,
            "scorecard",
            &[KeyStep::Key(KeyTok::S)],
        ),
        (
            FoundSimulator::PureplayConnect,
            "scorecard",
            &[KeyStep::Key(KeyTok::T)],
        ),
        (
            FoundSimulator::MaxBogey,
            "hit_shot",
            &[KeyStep::Key(KeyTok::Space)],
        ),
        (
            FoundSimulator::MuniGolf,
            "aim_reset",
            &[KeyStep::Key(KeyTok::R)],
        ),
        (
            FoundSimulator::GsPro,
            "aim_reset",
            &[KeyStep::Key(KeyTok::A)],
        ),
    ];
    let refused: &[(FoundSimulator, &str)] = &[
        (FoundSimulator::MaxBogey, "club_up"),
        (FoundSimulator::GsPro, "hit_shot"),
        (FoundSimulator::InfiniteTees, "mulligan"),
        (FoundSimulator::InfiniteTees, "club_up"),
    ];
    let run = |found: FoundSimulator, action: &str| {
        let (ctx, _rx, _guard) = context("remote-keys");
        let clock = crate::remote::inject::fakes::FakeClock::default();
        let inj = crate::remote::inject::fakes::FakeInjector::new(clock);
        let events = inj.events();
        let ctrl = std::sync::Arc::new(
            crate::remote::RemoteController::spawn(Box::new(inj)).expect("the fake backend"),
        );
        ctx.set_remote_for_test(ctrl);
        ctx.update_settings(|s| s.remote.enabled = true);
        ctx.set_simulator(Some(simulator_target(found)));
        let result = crate::web::actions::apply(
            &ctx,
            Action::RemotePress {
                card: action.to_string(),
                slot: crate::remote::DeviceSlot::PhonePortrait,
            },
            false,
        );
        let sent: Vec<KeyStep> = events
            .steps()
            .iter()
            .filter(|(_, up)| !up)
            .map(|(step, _)| *step)
            .collect();
        (result, sent)
    };
    for (found, action, keys) in table {
        let (result, sent) = run(*found, action);
        result.unwrap_or_else(|e| panic!("{found:?} {action}: {}", e.message));
        assert_eq!(sent, *keys, "{found:?} {action}");
    }
    for (found, action) in refused {
        let (result, sent) = run(*found, action);
        assert!(result.is_err(), "{found:?} {action} must be refused");
        assert!(sent.is_empty(), "{found:?} {action} sent {sent:?}");
    }
}

/// H1: a disabled card on the page is drawn disabled with its reason and
/// shows it when tapped; it never starts a press.
#[test]
fn a_disabled_remote_card_shows_its_reason_and_starts_no_press() {
    let js = include_str!("assets/app.js").replace("\r\n", "\n");
    let start = js
        .find("function remoteCardButton(r, card, group)")
        .expect("remoteCardButton");
    let end = start + js[start..].find("function remoteGroup").expect("it ends");
    let body = &js[start..end];
    assert!(body.contains("card.disabled_reason"));
    assert!(body.contains("aria-disabled"));
    assert!(body.contains("btn.title = card.disabled_reason"));
    let disabled_branch = body
        .find("else if (card.disabled_reason)")
        .expect("a branch for it");
    let press = body
        .find("remotePressStart(card, ev.pointerId)")
        .expect("the press");
    assert!(
        disabled_branch < press,
        "the disabled branch is taken before the press handler"
    );
    assert!(body[disabled_branch..press].contains("remoteShowNotice(card.disabled_reason)"));
}

/// W2: the top-left Back goes to the parent page and never calls the
/// browser's history for a sub-page; deeper pages rewrite the one entry the
/// list-to-page step pushed, so Back never replays visited menus.
#[test]
fn the_settings_back_button_goes_up_one_level_not_through_history() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let js = std::fs::read_to_string(root.join("src/web/assets/app.js")).unwrap();
    let start = js
        .find("$(\"settings-back\").addEventListener")
        .expect("back handler");
    let handler = &js[start..js[start..].find("function renderSettingsTab").unwrap() + start];
    assert!(
        handler.contains("openSettingsPage(parent.id, true)"),
        "{handler}"
    );
    let before_parent = &handler[..handler.find("openSettingsPage(parent.id").unwrap()];
    assert!(
        !before_parent.contains("history.back()"),
        "a sub-page's Back must not use the browser history"
    );
    assert!(js.contains("history.replaceState({ mlm2proSettings: id }"));
    assert!(js.contains("if (fromList) history.pushState({ mlm2proSettings: id }"));
}

/// W3: the text size is this device's own choice: a CSS variable, a store in
/// the browser, no PC setting, and every plain px font size in the sheet is
/// multiplied by it.
#[test]
fn the_text_size_is_a_per_device_scale_on_every_font_size() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    // A CRLF checkout — the Windows runner's git — must not change the
    // answer: every multi-line assertion below speaks LF, like the
    // include_str tests in this file.
    let css = std::fs::read_to_string(root.join("src/web/assets/app.css"))
        .unwrap()
        .replace("\r\n", "\n");
    let js = std::fs::read_to_string(root.join("src/web/assets/app.js"))
        .unwrap()
        .replace("\r\n", "\n");
    let html = std::fs::read_to_string(root.join("src/web/assets/index.html"))
        .unwrap()
        .replace("\r\n", "\n");
    assert!(css.contains("--font-scale: 1;"));
    for line in css.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("font-size: ") {
            let plain_px = value.trim_end_matches(';').ends_with("px")
                && !value.contains("calc")
                && !value.contains("clamp");
            assert!(!plain_px, "an unscaled font size: {line}");
        }
    }
    assert!(html.contains("id=\"device-fontsize\""));
    assert!(js.contains("setProperty(\"--font-scale\""));
    assert!(
        js.contains("size: raw && FONT_SIZES.some"),
        "the size is stored with the device look"
    );
}

/// W4/W5: the shot values share the row's width, and the remote sheet is
/// contained by its own page (position: relative), so it sits below the
/// safe-area inset instead of covering the viewport under the notch.
#[test]
fn the_shot_rows_fill_their_width_and_the_remote_sheet_stays_in_its_page() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    // A CRLF checkout — the Windows runner's git — must not change the
    // answer: the multi-line assertion below speaks LF.
    let css = std::fs::read_to_string(root.join("src/web/assets/app.css"))
        .unwrap()
        .replace("\r\n", "\n");
    let js = std::fs::read_to_string(root.join("src/web/assets/app.js"))
        .unwrap()
        .replace("\r\n", "\n");
    assert!(css.contains("grid-template-columns: repeat(auto-fit, minmax(64px, 1fr));"));
    assert!(css.contains("#page-remote { position: relative;"));
    assert!(js.contains("event.key === \"Escape\" && remoteSheetKind"));
    // The select overlay covers the whole row (W1), the name and reset
    // controls sit above it.
    the_multi_line_css_contract_holds(&css);
    assert!(css.contains(".set-name-btn { position: relative; z-index: 2;"));
}

/// The multi-line CSS contract, written LF: the assertions that a Windows
/// checkout (CRLF bytes) used to break. Every consumer normalises first, and
/// [`the_multi_line_css_contract_holds_a_crlf_checkout`] runs this exact
/// function against a CRLF-converted copy, so a Linux run catches what a
/// Windows run caught.
fn the_multi_line_css_contract_holds(css: &str) {
    let css = css.replace("\r\n", "\n");
    assert!(css.contains("max-width: none;\n  min-width: 0;\n  height: 100%;"));
    assert!(css.contains("overflow: hidden;\n  display: flex;"));
    assert!(css.contains("height: 100vh;\n  height: 100dvh;"));
}

/// The contract holds when the tests hand it CRLF bytes: the simulation
/// really is CRLF, and the normalisation the contract goes through is the
/// one the tests use. The host checkout may be CRLF itself — a Windows
/// runner checks it out that way — so the simulation starts from
/// LF-normalised bytes; the contract still runs on a real CRLF copy either
/// way.
#[test]
fn the_multi_line_css_contract_holds_a_crlf_checkout() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(root.join("src/web/assets/app.css")).unwrap();
    let checkout = raw.replace("\r\n", "\n").replace('\n', "\r\n");
    assert!(checkout.contains("\r\n"), "the simulation really is CRLF");
    the_multi_line_css_contract_holds(&checkout);
}

// ── The read-only Status API (no login) ─────────────────────────────────

/// The sorted key list of a JSON object, for the field-set snapshot: one
/// place, so a leaked key shows up as a set difference, never a miss.
fn key_set(value: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .expect("an object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

/// The Status API answers with no pairing, no cookie and no Origin: that is
/// the point of it. The headers are the API's contract: JSON, never cached,
/// readable from any app on the network.
#[tokio::test]
async fn the_status_api_answers_without_pairing() {
    let harness = start_harness("status-open", Duration::from_secs(5)).await;
    let client = client();
    let response = client
        .get(harness.url("/api/v1/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.headers()[hyper::header::CONTENT_TYPE],
        "application/json"
    );
    assert_eq!(response.headers()[hyper::header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()["access-control-allow-origin"], "*");
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["apiVersion"], 1);
    // The clock travels in RFC3339: a date, a time and a zone.
    let time = body["time"].as_str().expect("a time");
    assert!(
        time.contains('T') && (time.contains('+') || time.ends_with('Z')),
        "{time}"
    );
    assert!(body["simulator"].is_object());
    assert!(body["launchMonitor"].is_object());
    assert!(body["putting"].is_object());
    assert!(body["lastShot"].is_null(), "no shot yet");
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// The field-set snapshot: every key the API may ever carry, at every level.
/// A new key — even a harmless one — fails this test until it is added here
/// on purpose, so nothing leaks into the API silently.
#[tokio::test]
async fn the_status_api_field_set_is_pinned() {
    let harness = start_harness("status-keys", Duration::from_secs(5)).await;
    let ctx = harness.ctx.clone();
    ctx.record_shot(shot_record(3));
    let client = client();
    let response = client
        .get(harness.url("/api/v1/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(
        key_set(&body),
        vec![
            "apiVersion",
            "lastShot",
            "launchMonitor",
            "putting",
            "simulator",
            "time"
        ]
    );
    assert_eq!(key_set(&body["simulator"]), vec!["name", "state"]);
    assert_eq!(
        key_set(&body["launchMonitor"]),
        vec!["armed", "ball", "connection", "kind", "state"]
    );
    assert_eq!(key_set(&body["putting"]), vec!["connected", "enabled"]);
    let shot = body["lastShot"].clone();
    assert_eq!(
        key_set(&shot),
        vec![
            "backSpin",
            "ballSpeed",
            "carry",
            "club",
            "clubSpeed",
            "hla",
            "launchAngle",
            "number",
            "sideSpin",
            "spinAxis",
            "time",
            "total",
            "totalSpin",
            "units",
        ]
    );
    assert_eq!(
        key_set(&shot["units"]),
        vec!["angle", "distance", "speed", "spin"]
    );
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// The state words follow the drivers' own readiness, one mapping for every
/// driver: the V3 ball states, the FW 4.x unit that cannot tell, the Square
/// Golf, and the transport in use.
#[tokio::test]
async fn the_status_api_follows_the_driver_states() {
    let harness = start_harness("status-states", Duration::from_secs(5)).await;
    let ctx = harness.ctx.clone();
    let client = client();
    let status = || async {
        let response = client
            .get(harness.url("/api/v1/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        response.json::<serde_json::Value>().await.unwrap()
    };
    let wait = |armed, ball| {
        // The backend writes the arm flag from the driver's status; the
        // harness drives it directly, the way a driver's status change does.
        ctx.update_ui(|ui| ui.lm_armed = Some(armed));
        ctx.set_ball_wait(crate::launch_monitor::BallWait {
            armed,
            processing: false,
            ball,
            spot: None,
        });
    };
    use crate::launch_monitor::BallState;

    // Nothing running: the stored monitor's kind, no connection, everything
    // off.
    let body = status().await;
    assert_eq!(body["launchMonitor"]["kind"], "MLM2PRO");
    assert_eq!(body["launchMonitor"]["state"], "disconnected");
    assert_eq!(body["launchMonitor"]["connection"], serde_json::Value::Null);
    assert_eq!(body["launchMonitor"]["armed"], false);
    assert_eq!(body["launchMonitor"]["ball"], "unknown");
    assert_eq!(body["simulator"]["state"], "disconnected");
    assert_eq!(body["simulator"]["name"], serde_json::Value::Null);

    // A link on its way reads as connecting.
    ctx.update_ui(|ui| ui.monitor_link = Some(MonitorLinkState::Connecting));
    assert_eq!(status().await["launchMonitor"]["state"], "connecting");

    // Connected and disarmed.
    ctx.update_ui(|ui| ui.monitor_link = Some(MonitorLinkState::Connected));
    wait(false, BallState::Unknown);
    assert_eq!(status().await["launchMonitor"]["state"], "disarmed");

    // The V3 ball states, one word each.
    wait(true, BallState::Missing);
    let body = status().await;
    assert_eq!(body["launchMonitor"]["state"], "waiting_for_ball");
    assert_eq!(body["launchMonitor"]["ball"], "not_found");
    wait(true, BallState::Found);
    let body = status().await;
    assert_eq!(body["launchMonitor"]["state"], "ball_found");
    assert_eq!(body["launchMonitor"]["ball"], "out_of_area");
    wait(true, BallState::Locked);
    let body = status().await;
    assert_eq!(body["launchMonitor"]["state"], "ready");
    assert_eq!(body["launchMonitor"]["ball"], "ready");
    assert_eq!(body["launchMonitor"]["armed"], true);

    // A shot in progress.
    ctx.set_ball_wait(crate::launch_monitor::BallWait {
        armed: true,
        processing: true,
        ball: BallState::Locked,
        spot: None,
    });
    assert_eq!(status().await["launchMonitor"]["state"], "processing_shot");

    // The FW 4.x unit: armed and ready, the ball stays unknown.
    wait(true, BallState::Unknown);
    let body = status().await;
    assert_eq!(body["launchMonitor"]["state"], "ready");
    assert_eq!(body["launchMonitor"]["ball"], "unknown");

    // The Square Golf: its own name, and Bluetooth is its only transport.
    ctx.update_ui(|ui| ui.active_monitor = crate::launch_monitor::LaunchMonitorKind::Sgo);
    wait(true, BallState::Locked);
    let body = status().await;
    assert_eq!(body["launchMonitor"]["kind"], "SquareGolf");
    assert_eq!(body["launchMonitor"]["connection"], "ble");
    assert_eq!(body["launchMonitor"]["state"], "ready");

    // The Rapsodo transports: the mode the user chose, while the link is up.
    ctx.update_ui(|ui| ui.active_monitor = crate::launch_monitor::LaunchMonitorKind::Mlm2Pro);
    ctx.update_settings(|s| {
        s.monitors.mlm2pro.connection_mode =
            crate::launch_monitor::mlm2pro::ConnectionMode::NativeWifi;
    });
    assert_eq!(status().await["launchMonitor"]["connection"], "wifi");
    ctx.update_settings(|s| {
        s.monitors.mlm2pro.connection_mode = crate::launch_monitor::mlm2pro::ConnectionMode::Usb;
    });
    assert_eq!(status().await["launchMonitor"]["connection"], "usb");
    ctx.update_settings(|s| {
        s.monitors.mlm2pro.connection_mode =
            crate::launch_monitor::mlm2pro::ConnectionMode::ThirdPartyBle;
    });
    assert_eq!(status().await["launchMonitor"]["connection"], "ble");
    ctx.update_settings(|s| {
        s.monitors.mlm2xpro.connection_mode =
            crate::launch_monitor::mlm2xpro::mode::ConnectionMode::Wifi;
    });
    ctx.update_ui(|ui| ui.active_monitor = crate::launch_monitor::LaunchMonitorKind::Mlm2xPro);
    assert_eq!(status().await["launchMonitor"]["kind"], "MLM2XPRO");
    assert_eq!(status().await["launchMonitor"]["connection"], "wifi");

    // The link down again: no transport, disconnected.
    ctx.update_ui(|ui| ui.monitor_link = Some(MonitorLinkState::Disconnected));
    let body = status().await;
    assert_eq!(body["launchMonitor"]["state"], "disconnected");
    assert_eq!(body["launchMonitor"]["connection"], serde_json::Value::Null);

    // The simulator's side: looking reads as connecting, and only a connected
    // GSPro carries a name.
    ctx.update_ui(|ui| {
        ui.simulator_link = SimulatorLink {
            phase: SimulatorPhase::Connecting,
            label: "GSPro".into(),
        };
    });
    let body = status().await;
    assert_eq!(body["simulator"]["state"], "connecting");
    ctx.update_ui(|ui| {
        ui.simulator = Some(SimulatorTarget {
            simulator: FoundSimulator::GsPro,
            label: "GSPro".into(),
            addr: "192.0.2.10".into(),
            port: 921,
            owner_pid: 0,
        });
        ui.simulator_link = SimulatorLink {
            phase: SimulatorPhase::Connected,
            label: "GSPro".into(),
        };
    });
    let body = status().await;
    assert_eq!(body["simulator"]["state"], "connected");
    assert_eq!(body["simulator"]["name"], "GSPro");
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// The API's own switch: off, both addresses answer 404 like any unknown
/// one; on again, they answer. The page itself is never affected by either.
#[tokio::test]
async fn the_status_api_off_is_a_404_and_on_again_works() {
    let harness = start_harness("status-switch", Duration::from_secs(5)).await;
    let client = client();
    harness.ctx.update_settings(|s| s.web.status_api = false);
    for path in ["/api/v1/status", "/api/v1/stream"] {
        let response = client.get(harness.url(path)).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND, "{path}");
    }
    // The page keeps working while the API is off.
    assert_eq!(
        client.get(harness.url("/")).send().await.unwrap().status(),
        reqwest::StatusCode::OK
    );
    harness.ctx.update_settings(|s| s.web.status_api = true);
    assert_eq!(
        client
            .get(harness.url("/api/v1/status"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// Read-only: GET only. Every other method is refused with 405, whether the
/// API is on or the address would otherwise work.
#[tokio::test]
async fn the_status_api_is_get_only() {
    let harness = start_harness("status-methods", Duration::from_secs(5)).await;
    let client = client();
    for path in ["/api/v1/status", "/api/v1/stream"] {
        let post = client
            .post(harness.url(path))
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(
            post.status(),
            reqwest::StatusCode::METHOD_NOT_ALLOWED,
            "POST {path}"
        );
        let put = client
            .put(harness.url(path))
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(
            put.status(),
            reqwest::StatusCode::METHOD_NOT_ALLOWED,
            "PUT {path}"
        );
        let head = client.head(harness.url(path)).send().await.unwrap();
        assert_eq!(
            head.status(),
            reqwest::StatusCode::METHOD_NOT_ALLOWED,
            "HEAD {path}"
        );
    }
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// The stream's contract, on a listener with a short heartbeat: one `status`
/// event with the full document at once, a `shot` event with the last shot
/// on every shot, and a comment keep-alive in the quiet.
#[tokio::test]
async fn the_status_api_stream_carries_status_shot_and_keepalive() {
    let (ctx, _rx, _guard) = context("status-stream");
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
    // No pairing, no cookie: the stream opens on its own.
    let mut response = client
        .get(format!("{base}/api/v1/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.headers()[hyper::header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert_eq!(response.headers()["access-control-allow-origin"], "*");
    // The first event is the full document.
    let first = read_sse_until(&mut response, "event: status").await;
    assert!(first.contains("\"apiVersion\":1"), "{first}");
    assert!(first.contains("\"lastShot\":null"), "{first}");
    // A shot arrives: a `shot` event with the last shot object.
    ctx.record_shot(shot_record(9));
    let with_shot = read_sse_until(&mut response, "event: shot").await;
    assert!(with_shot.contains("\"number\":9"), "{with_shot}");
    // The quiet: a comment keep-alive, not an event.
    let mut seen_keepalive = false;
    let deadline = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < deadline && !seen_keepalive {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(300), response.chunk()).await
        {
            if String::from_utf8_lossy(&chunk).contains(": keep-alive") {
                seen_keepalive = true;
            }
        }
    }
    assert!(
        seen_keepalive,
        "the stream must keep itself warm with comments"
    );
    let _ = server.shutdown.send(true);
    server.task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The API streams have their own cap, apart from the paired page's: eight
/// open API streams never push a phone off, and the ninth is refused.
#[tokio::test]
async fn the_status_api_streams_are_capped_separately() {
    let harness = start_harness("status-cap", Duration::from_secs(5)).await;
    let client = client();
    let cap = super::server::MAX_API_STREAMS;
    let mut streams = Vec::new();
    for _ in 0..cap {
        let s = client
            .get(harness.url("/api/v1/stream"))
            .send()
            .await
            .unwrap();
        assert_eq!(s.status(), reqwest::StatusCode::OK, "under the cap");
        streams.push(s);
    }
    let ninth = client
        .get(harness.url("/api/v1/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(ninth.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    // The paired page's own streams are a separate count: with every API
    // slot busy, a phone still opens its event stream.
    let cookie = pair(&harness).await;
    let events = client
        .get(harness.url("/events"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(events.status(), reqwest::StatusCode::OK);
    // Dropping one API stream the way a reload does frees its slot.
    streams.pop();
    harness.ctx.set_lm_status("CONNECTED, READY");
    let mut accepted = false;
    for _ in 0..120 {
        let s = client
            .get(harness.url("/api/v1/stream"))
            .send()
            .await
            .unwrap();
        if s.status() == reqwest::StatusCode::OK {
            accepted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(accepted, "a dropped API stream did not free its slot");
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// The API's own switch ending a running stream: off means off, and the
/// stream does not carry on with the page running.
#[tokio::test]
async fn the_status_api_stream_ends_when_the_setting_goes_off() {
    let harness = start_harness("status-stream-off", Duration::from_secs(5)).await;
    let client = client();
    let mut response = client
        .get(harness.url("/api/v1/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    harness.ctx.update_settings(|s| s.web.status_api = false);
    // Nudge the state so the producer's next tick re-checks the switch.
    harness.ctx.set_lm_status("CONNECTED, READY");
    assert!(
        event_stream_ends(&mut response).await,
        "the stream must end when the API's switch goes off"
    );
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// The API never outlives the page: with the page off there is no listener,
/// so its addresses cannot answer at all.
#[tokio::test]
async fn the_status_api_never_answers_when_the_page_is_off() {
    let (ctx, _rx, _guard) = context("status-page-off");
    let dir = _guard.path().to_path_buf();
    let free = || {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        port
    };
    let port = free();
    ctx.update_settings(|s| {
        s.web.enabled = false;
        s.web.status_api = true;
        s.web.port = port;
    });
    let mut manager = WebManager::with_bind_ip(ctx.clone(), Some(IpAddr::from([127, 0, 0, 1])));
    assert!(manager.sync().is_none());
    assert_eq!(manager.bound_port(), None);
    let refused = tokio::time::timeout(
        Duration::from_millis(500),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await;
    assert!(
        !matches!(refused, Ok(Ok(_))),
        "the page off must leave nothing listening"
    );
    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// The stream uses the configured `Web.StatusApiIntervalMs`: with the tick
/// set to 50 ms, three sequential shot events travel well under the 500 ms
/// floor three 250 ms default ticks would require.
#[tokio::test]
async fn the_status_api_stream_uses_the_configured_interval() {
    let harness = start_harness("status-interval", Duration::from_secs(5)).await;
    harness
        .ctx
        .update_settings(|s| s.web.status_api_interval_ms = 50);
    let client = client();
    let mut response = client
        .get(harness.url("/api/v1/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let _ = read_sse_until(&mut response, "event: status").await;

    let start = Instant::now();
    for num in [10, 11, 12] {
        harness.ctx.record_shot(shot_record(num));
        let needle = format!("\"number\":{num}");
        let chunk = read_sse_until(&mut response, &needle).await;
        assert!(chunk.contains("event: shot"), "{chunk}");
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "three sequential updates at 50 ms should finish well before 500 ms (got {elapsed:?})"
    );
    let _ = std::fs::remove_dir_all(&harness.dir);
}

/// Enable Webcam Putting is the master switch: with it off the phone's
/// Connect and Auto Close are refused and start nothing; with it on they go
/// through. The card's DTO carries the switch for the page.
#[test]
fn the_master_switch_blocks_the_putting_actions() {
    let (ctx, mut rx, _guard) = context("putting-master");
    ctx.update_settings(|s| s.putting.putting_enabled = false);
    assert!(!crate::web::dto::snapshot(&ctx).putting.master);
    while rx.try_recv().is_ok() {}
    for action in [Action::PuttingConnect, Action::PuttingAutoClose] {
        let refused = crate::web::actions::apply(&ctx, action, false)
            .expect_err("refused with the master off");
        assert!(
            refused.message.contains("Enable Webcam Putting"),
            "{}",
            refused.message
        );
    }
    assert!(rx.try_recv().is_err(), "nothing was sent to the backend");
    ctx.update_settings(|s| s.putting.putting_enabled = true);
    assert!(crate::web::dto::snapshot(&ctx).putting.master);
    crate::web::actions::apply(&ctx, Action::PuttingConnect, false).expect("allowed");
    crate::web::actions::apply(&ctx, Action::PuttingAutoClose, false).expect("allowed");
    assert!(rx.try_recv().is_ok());
}

/// A harness whose safety-net timers and heartbeat are far too slow to fire
/// in a test: anything that arrives in time came from the state-change wake.
async fn event_driven_harness(tag: &str) -> Harness {
    let (ctx, rx, guard) = context(tag);
    harness_tuned(ctx, rx, guard, Duration::from_secs(5), |app| {
        app.fallback_interval = Some(Duration::from_secs(60));
        app.heart_interval = Duration::from_secs(60);
    })
    .await
}

/// Reads chunks for `window` and returns the whole text.
async fn read_sse_for(response: &mut reqwest::Response, window: Duration) -> String {
    let mut text = String::new();
    let deadline = Instant::now() + window;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match tokio::time::timeout(left, response.chunk()).await {
            Ok(Ok(Some(bytes))) => text.push_str(&String::from_utf8_lossy(&bytes)),
            _ => break,
        }
    }
    text
}

/// The `event:`/`data:` pairs in a stretch of SSE text.
fn sse_events(text: &str) -> Vec<(String, String)> {
    text.split("\n\n")
        .filter_map(|block| {
            let name = block.lines().find_map(|l| l.strip_prefix("event: "))?;
            let data = block.lines().find_map(|l| l.strip_prefix("data: "))?;
            Some((name.to_string(), data.to_string()))
        })
        .collect()
}

async fn open_page_events(harness: &Harness) -> reqwest::Response {
    let cookie = pair(harness).await;
    let mut response = client()
        .get(harness.url("/events"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    read_sse_until(&mut response, "event: snapshot").await;
    response
}

async fn open_api_stream(harness: &Harness) -> reqwest::Response {
    let mut api = client()
        .get(harness.url("/api/v1/stream"))
        .send()
        .await
        .unwrap();
    read_sse_until(&mut api, "event: status").await;
    // Let the producer settle into its wait.
    tokio::time::sleep(Duration::from_millis(100)).await;
    api
}

/// A state change reaches the paged stream within 100 ms with every timer set
/// to a minute: the push came from the wake, not a tick.
#[tokio::test]
async fn a_state_change_reaches_the_page_stream_without_waiting_for_a_timer() {
    let harness = event_driven_harness("sse-wake").await;
    let mut page = open_page_events(&harness).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = Instant::now();
    harness.ctx.set_lm_battery(77);
    let patch = read_sse_until(&mut page, "event: patch").await;
    let ms = started.elapsed();
    assert!(patch.contains("77%"), "{patch}");
    assert!(ms < Duration::from_millis(100), "page push took {ms:?}");
    eprintln!("page push: {ms:?}");
}

/// A burst of setter calls becomes a few patches whose last value is the
/// final one, never a hundred.
#[tokio::test]
async fn a_burst_of_changes_reaches_the_page_in_few_patches() {
    let harness = event_driven_harness("sse-burst").await;
    let mut page = open_page_events(&harness).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    for pct in 1..=100u8 {
        harness.ctx.set_lm_battery(pct);
    }
    let text = read_sse_for(&mut page, Duration::from_millis(400)).await;
    let patches = text.matches("event: patch").count();
    assert!(
        (1..=5).contains(&patches),
        "{patches} patches for one burst: {text}"
    );
    assert!(text.contains("100%"), "the final value arrives: {text}");
}

/// A value that did not change wakes nobody and sends nothing, on either
/// stream.
#[tokio::test]
async fn an_unchanged_value_sends_nothing() {
    let harness = event_driven_harness("sse-quiet").await;
    harness.ctx.set_lm_battery(50);
    harness.ctx.set_lm_rssi(-60);
    let mut page = open_page_events(&harness).await;
    let mut api = open_api_stream(&harness).await;
    // The telemetry repeats the same numbers, as the unit does every second.
    for _ in 0..20 {
        harness.ctx.set_lm_battery(50);
        harness.ctx.set_lm_rssi(-60);
    }
    let page_text = read_sse_for(&mut page, Duration::from_millis(300)).await;
    assert!(!page_text.contains("event:"), "page sent: {page_text}");
    let api_text = read_sse_for(&mut api, Duration::from_millis(100)).await;
    assert!(!api_text.contains("event:"), "api sent: {api_text}");
}

/// The envelope's top-level keys, in order.
const ENVELOPE_KEYS: [&str; 14] = [
    "seq",
    "time",
    "event",
    "shot",
    "ready",
    "arm",
    "ball",
    "battery",
    "launchMonitor",
    "simulator",
    "link",
    "putting",
    "settings",
    "resync",
];

/// The envelope for `event`/`section`, built the way the stream builds it.
fn envelope_json(seq: u64, time: &str, event: &'static str, section: &str, data: &Value) -> String {
    let mut envelope = super::status_api::Envelope::new(seq, event, section, data.clone());
    envelope.time = time.to_string();
    serde_json::to_string(&envelope).unwrap()
}

/// Every typed event is the same envelope: the same top-level keys in the
/// same order, only its own section holding data, every other one `null`.
#[test]
fn every_typed_event_has_the_identical_top_level_keys_in_the_same_order() {
    let (ctx, _rx, _guard) = context("envelope");
    let parts = super::status_api::parts(&ctx);
    let mut cases: Vec<(&'static str, &str, Value)> = parts.sections.clone();
    cases.push(("resync", "resync", serde_json::json!({ "missed": 3 })));
    assert_eq!(cases.len(), 11, "ten sections and the resync");
    for (event, section, data) in cases {
        let data = if data.is_null() {
            serde_json::json!({ "number": 1 })
        } else {
            data
        };
        let text = envelope_json(7, "2026-01-01T00:00:00.000Z", event, section, &data);
        // The expected text, key by key, in the documented order.
        let own = section;
        let mut expected = String::from("{");
        for (n, key) in ENVELOPE_KEYS.iter().enumerate() {
            if n > 0 {
                expected.push(',');
            }
            let value = match *key {
                "seq" => "7".to_string(),
                "time" => "\"2026-01-01T00:00:00.000Z\"".to_string(),
                "event" => format!("\"{event}\""),
                k if k == own => serde_json::to_string(&data).unwrap(),
                _ => "null".to_string(),
            };
            expected.push_str(&format!("\"{key}\":{value}"));
        }
        expected.push('}');
        assert_eq!(text, expected, "event {event}");
    }
}

/// The event names and the section each one fills: the documented list.
#[test]
fn the_typed_event_list_is_pinned() {
    let (ctx, _rx, _guard) = context("event-list");
    let list: Vec<(&str, &str)> = super::status_api::parts(&ctx)
        .sections
        .iter()
        .map(|(e, s, _)| (*e, *s))
        .collect();
    assert_eq!(
        list,
        vec![
            ("shot_event", "shot"),
            ("ready", "ready"),
            ("arm", "arm"),
            ("ball", "ball"),
            ("battery", "battery"),
            ("launch_monitor", "launchMonitor"),
            ("simulator", "simulator"),
            ("link", "link"),
            ("putting", "putting"),
            ("settings", "settings"),
        ]
    );
}

/// Parses an envelope event and checks the whole contract: the fixed key
/// list, the name, and only its own section non-null.
fn check_envelope(name: &str, data: &str, own_section: &str) -> Value {
    let value: Value = serde_json::from_str(data).unwrap();
    let object = value.as_object().expect("an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    let mut want = ENVELOPE_KEYS.to_vec();
    keys.sort_unstable();
    want.sort_unstable();
    assert_eq!(keys, want, "{name}: the key set");
    assert_eq!(object["event"], name);
    assert!(object["seq"].as_u64().unwrap() >= 1);
    assert!(object["time"].as_str().unwrap().ends_with('Z'));
    for key in ENVELOPE_KEYS.iter().skip(3) {
        if *key == own_section {
            assert!(!object[*key].is_null(), "{name}: {key} holds the data");
        } else {
            assert!(object[*key].is_null(), "{name}: {key} must be null");
        }
    }
    value
}

/// Each mutation produces exactly its own typed event, with the full fixed
/// key set, within 100 ms, with every timer a minute away.
#[tokio::test]
async fn each_state_mutation_produces_its_typed_event_at_once() {
    use crate::launch_monitor::{BallState, BallWait, ChargeState};
    let harness = event_driven_harness("sse-typed").await;
    let ctx = harness.ctx.clone();
    let mut api = open_api_stream(&harness).await;
    type Mutation = Box<dyn Fn()>;
    let cases: Vec<(&str, &str, Mutation)> = vec![
        (
            "battery",
            "battery",
            Box::new({
                let ctx = ctx.clone();
                move || ctx.set_lm_battery(81)
            }),
        ),
        (
            "launch_monitor",
            "launchMonitor",
            Box::new({
                let ctx = ctx.clone();
                move || ctx.set_lm_charging(ChargeState::Charging)
            }),
        ),
        (
            "arm",
            "arm",
            Box::new({
                let ctx = ctx.clone();
                move || {
                    ctx.set_ball_wait(BallWait {
                        armed: true,
                        processing: false,
                        ball: BallState::Unknown,
                        spot: None,
                    });
                }
            }),
        ),
        (
            "ball",
            "ball",
            Box::new({
                let ctx = ctx.clone();
                move || {
                    ctx.set_ball_wait(BallWait {
                        armed: true,
                        processing: false,
                        ball: BallState::Locked,
                        spot: None,
                    });
                }
            }),
        ),
        (
            "simulator",
            "simulator",
            Box::new({
                let ctx = ctx.clone();
                move || {
                    ctx.set_simulator_link(crate::state::SimulatorLink {
                        phase: crate::state::SimulatorPhase::Connecting,
                        label: String::new(),
                    })
                }
            }),
        ),
        (
            "link",
            "link",
            Box::new({
                let ctx = ctx.clone();
                move || ctx.set_link_warning("usb", "The link is unstable.")
            }),
        ),
        (
            "putting",
            "putting",
            Box::new({
                let ctx = ctx.clone();
                move || ctx.set_putting_enabled(true)
            }),
        ),
        (
            "settings",
            "settings",
            Box::new({
                let ctx = ctx.clone();
                move || ctx.update_settings(|s| s.video.auto_load_shot_history = false)
            }),
        ),
        (
            "shot_event",
            "shot",
            Box::new({
                let ctx = ctx.clone();
                move || ctx.record_shot(shot_record(3))
            }),
        ),
    ];
    for (name, section, mutate) in cases {
        let started = Instant::now();
        mutate();
        let mut text = String::new();
        let found = loop {
            let left = Duration::from_millis(100).saturating_sub(started.elapsed());
            if left.is_zero() {
                break None;
            }
            match tokio::time::timeout(left, api.chunk()).await {
                Ok(Ok(Some(bytes))) => {
                    text.push_str(&String::from_utf8_lossy(&bytes));
                    if let Some((_, data)) = sse_events(&text).into_iter().find(|(n, _)| n == name)
                    {
                        break Some(data);
                    }
                }
                _ => break None,
            }
        };
        let data = found.unwrap_or_else(|| panic!("no {name} event in 100 ms: {text}"));
        let elapsed = started.elapsed();
        let value = check_envelope(name, &data, section);
        eprintln!("{name}: {elapsed:?} {}", value[section]);
        // The rest of this burst of events (the status document and friends).
        text.push_str(&read_sse_for(&mut api, Duration::from_millis(60)).await);
        let typed: Vec<String> = sse_events(&text)
            .into_iter()
            .map(|(n, _)| n)
            .filter(|n| n != "status" && n != "shot")
            .collect();
        assert!(typed.contains(&name.to_string()), "{name}: {typed:?}");
        // Exactly this mutation's own event(s): no other typed event than
        // the ones it changes (a ball lock also moves `ready`).
        let allowed: Vec<&str> = match name {
            "arm" => vec!["arm", "ready", "ball"],
            "ball" => vec!["ball", "ready"],
            other => vec![other],
        };
        for event in &typed {
            assert!(
                allowed.contains(&event.as_str()),
                "{name} also sent {event}"
            );
        }
        assert_eq!(
            typed.iter().filter(|n| *n == name).count(),
            1,
            "{name} must arrive once: {typed:?}"
        );
    }
}

/// A stream that fell behind is told so, then gets the full status and every
/// typed section again.
#[tokio::test]
async fn a_lagging_stream_gets_a_resync_and_the_full_status() {
    let (ctx, rx, guard) = context("sse-lag");
    let harness = harness_tuned(ctx, rx, guard, Duration::from_secs(5), |app| {
        app.fallback_interval = Some(Duration::from_secs(60));
        app.heart_interval = Duration::from_secs(60);
        app.api_pause = Duration::from_millis(400);
    })
    .await;
    let ctx = harness.ctx.clone();
    let mut api = open_api_stream(&harness).await;
    // The first change keeps the producer resting for 400 ms; the next ones
    // pile up past the channel's capacity.
    ctx.set_lm_battery(1);
    tokio::time::sleep(Duration::from_millis(100)).await;
    for pct in 2..=200u8 {
        ctx.set_lm_battery(pct);
        // Other streams look at the state in the meantime (which re-opens
        // the door for the next message), while this one is still resting.
        let _ = super::status_api::parts(&ctx);
    }
    let text = read_sse_for(&mut api, Duration::from_millis(1200)).await;
    let events = sse_events(&text);
    let names: Vec<&str> = events.iter().map(|(n, _)| n.as_str()).collect();
    let at = names
        .iter()
        .position(|n| *n == "resync")
        .unwrap_or_else(|| panic!("no resync: {names:?}"));
    let value = check_envelope("resync", &events[at].1, "resync");
    assert!(value["resync"]["missed"].as_u64().unwrap() >= 1);
    let after = &names[at..];
    assert!(
        after.contains(&"status"),
        "the full status follows: {names:?}"
    );
    for typed in [
        "ready",
        "arm",
        "ball",
        "battery",
        "launch_monitor",
        "simulator",
        "link",
        "putting",
        "settings",
    ] {
        assert!(after.contains(&typed), "{typed} is sent again: {names:?}");
    }
    assert!(
        text.contains("\"percent\":200"),
        "the final battery: {names:?}"
    );
}

/// The resync path itself, driven directly: tiny channel, producer not
/// running.
#[tokio::test]
async fn the_broadcast_reports_lag_instead_of_blocking_the_sender() {
    let (ctx, _rx, _guard) = context("sse-lag-direct");
    let (mut rx, _listen) = ctx.subscribe_api_events();
    let started = Instant::now();
    for _ in 0..1000 {
        ctx.set_lm_charging(crate::launch_monitor::ChargeState::Charging);
        let _ = super::status_api::parts(&ctx);
        ctx.set_lm_charging(crate::launch_monitor::ChargeState::NotCharging);
        let _ = super::status_api::parts(&ctx);
    }
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "senders never wait for a slow receiver"
    );
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
    ));
}

/// The one example line per stream event that the summary document shows:
/// a realistic session state, real serialization, fixed `seq` and `time`.
fn summary_examples() -> Vec<(&'static str, String)> {
    use crate::launch_monitor::{BallState, BallWait, ChargeState};
    let (ctx, _rx, _guard) = context("summary-examples");
    ctx.update_ui(|ui| {
        ui.active_monitor = crate::launch_monitor::LaunchMonitorKind::Mlm2xPro;
        ui.monitor_link = Some(MonitorLinkState::Connected);
        ui.simulator_link = SimulatorLink {
            phase: SimulatorPhase::Connected,
            label: "GSPro".into(),
        };
        ui.simulator = Some(SimulatorTarget {
            simulator: FoundSimulator::GsPro,
            label: "GSPro".into(),
            addr: "127.0.0.1".into(),
            port: 921,
            owner_pid: 0,
        });
    });
    ctx.set_lm_battery(81);
    ctx.set_lm_charging(ChargeState::NotCharging);
    ctx.set_lm_rssi(-58);
    ctx.set_putting_enabled(true);
    ctx.set_ball_wait(BallWait {
        armed: true,
        processing: false,
        ball: BallState::Locked,
        spot: None,
    });
    ctx.record_shot(shot_record(14));
    ctx.update_ui(|ui| {
        if let Some(first) = std::sync::Arc::make_mut(&mut ui.shot_store).first_mut() {
            first.created_at = 1_766_687_412;
        }
    });
    let parts = super::status_api::parts(&ctx);
    let mut out = Vec::new();
    for (n, (event, section, mut data)) in parts.sections.into_iter().enumerate() {
        // The link section is quiet in a healthy session: show the warning.
        if event == "link" {
            data = serde_json::json!({ "warning": true, "mode": "usb" });
        }
        out.push((
            event,
            envelope_json(
                100 + n as u64,
                "2025-12-25T18:30:12.345Z",
                event,
                section,
                &data,
            ),
        ));
    }
    out.push((
        "resync",
        envelope_json(
            120,
            "2025-12-25T18:30:12.345Z",
            "resync",
            "resync",
            &serde_json::json!({ "missed": 64 }),
        ),
    ));
    out
}

/// The summary document shows the stream's real output: every example line
/// in it is byte for byte what the stream serializes. Run with
/// `MLM2PRO_PRINT_EXAMPLES=1 cargo test summary_examples -- --nocapture` to
/// print the lines to paste.
#[test]
fn the_summary_document_shows_the_real_serialized_events() {
    let examples = summary_examples();
    if std::env::var("MLM2PRO_PRINT_EXAMPLES").is_ok() {
        for (event, line) in &examples {
            println!("EXAMPLE {event} {line}");
        }
    }
    let doc = include_str!("../../docs/STATUS_API_EVENTS_SUMMARY.md");
    for (event, line) in &examples {
        assert!(
            doc.contains(line.as_str()),
            "docs/STATUS_API_EVENTS_SUMMARY.md has no real example for {event}: {line}"
        );
    }
}

/// The category squares and the video letterbox come from the palette's CSS
/// variables, never from typed colours (only the pre-JS `:root` fallback
/// block and the white ink over footage stay typed).
#[test]
fn category_and_video_colors_derive_from_the_palette() {
    let css = include_str!("assets/app.css");
    for line in css.lines() {
        let t = line.trim();
        if t.starts_with("--cat-") || t.starts_with("--video-bg") {
            assert!(
                !t.contains('#'),
                "typed colour in a palette-derived token: {t}"
            );
        }
    }
    assert!(css.contains("--video-bg: color-mix(in srgb, var(--surface) 15%, black);"));
    assert!(!css.contains("--cat-device: #"));
    assert!(!css.contains("html[data-dark=\"0\"] {\n  --state-ink: var(--strong);\n  --cat-"));
}

/// The page's idle grey is the desktop's `theme::idle`, shipped from Rust in
/// both palette shapes (`idl` short key, `idle` long key), and app.js maps
/// both keys to `--idle`.
#[test]
fn web_idle_color_is_the_desktop_idle() {
    use crate::settings::AppTheme;
    use crate::ui::theme::{self, ContrastLevel, Palette};
    let hex = |c: eframe::egui::Color32| format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b());
    let mut seen = std::collections::HashSet::new();
    for app_theme in [AppTheme::Default, AppTheme::Sunset, AppTheme::Fairway] {
        for dark in [true, false] {
            for level in [ContrastLevel::Standard, ContrastLevel::High] {
                let p = Palette::new(app_theme, dark, level);
                let dto = super::dto::palette_dto(&p);
                assert_eq!(
                    dto.idle,
                    hex(theme::idle(&p)),
                    "{app_theme:?} {dark} {level:?}"
                );
                let json = serde_json::to_value(&dto).unwrap();
                assert_eq!(json["idl"], hex(theme::idle(&p)));
                seen.insert(dto.idle);
            }
        }
    }
    assert!(seen.len() > 1, "idle follows the theme");
    let js = include_str!("assets/app.js");
    assert!(js.contains("idle: \"--idle\"") && js.contains("idl: \"--idle\""));
}

/// The page's ink tokens (`oidl`/`on_idle`, `odg`/`on_danger`, category
/// tiles) come from `theme.rs` in both palette shapes and app.js maps them.
#[test]
fn web_ink_and_tile_tokens_come_from_the_desktop_theme() {
    use crate::settings::AppTheme;
    use crate::ui::theme::{self, ContrastLevel, Palette};
    let hex = |c: eframe::egui::Color32| format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b());
    let p = Palette::new(AppTheme::Default, true, ContrastLevel::High);
    let dto = super::dto::palette_dto(&p);
    let json = serde_json::to_value(&dto).unwrap();
    let tiles = theme::category_tiles(&p);
    let letter = |c: eframe::egui::Color32| {
        if c == eframe::egui::Color32::WHITE {
            'w'
        } else {
            'b'
        }
    };
    assert_eq!(&json["tl"].as_str().unwrap()[18..24], &hex(tiles[3].0)[1..]);
    let ik: Vec<char> = json["ik"].as_str().unwrap().chars().collect();
    assert_eq!(ik[3], letter(tiles[3].1));
    assert_eq!(ik[10], letter(theme::on_idle(&p)));
    assert_eq!(ik[11], letter(theme::on_danger(&p)));
    let js = include_str!("assets/app.js");
    assert!(
        js.contains("on_idle: \"--on-idle\"")
            && js.contains("palette.ik")
            && js.contains("palette.tl")
    );
    let css = include_str!("assets/app.css");
    assert!(css.contains("color: var(--on-idle)") && css.contains("color: var(--on-danger)"));
}
