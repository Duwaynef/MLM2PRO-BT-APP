//! Drives the real Alignment window UI through a headless `egui::Context`.

use super::*;
use crate::launch_monitor::mlm2pro::alignment::{TiltReading, TiltStatus};
use std::path::PathBuf;
use tokio::sync::mpsc::UnboundedReceiver;

struct Window {
    ctx: SharedContext,
    rx: UnboundedReceiver<BackendCommand>,
    state: AlignmentWindowState,
    egui: egui::Context,
    dir: PathBuf,
}

impl Window {
    /// A connected session that the pre-arm gate just handed to the GUI.
    fn prompted(tag: &str) -> Self {
        let temp_guard = crate::testdirs::TempDirGuard::new(&format!("video-{tag}"));
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| s.video.alignment_gate_enabled = true);
        ctx.set_native_rhost_connected(true);
        ctx.begin_alignment_hold();
        let mut state = AlignmentWindowState::default();
        state.sync_connection(true);
        let mut last_seq = 0;
        assert!(take_alignment_prompt(&mut last_seq, &ctx.snapshot()));
        assert!(!take_alignment_prompt(&mut last_seq, &ctx.snapshot()));
        state.begin_alignment_prompt();
        let mut window = Self {
            ctx,
            rx,
            state,
            egui: egui::Context::default(),
            dir,
        };
        window.sent();
        window
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> (WindowOutcome, egui::FullOutput) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 1000.0),
            )),
            events,
            ..Default::default()
        };
        let ui_state = self.ctx.snapshot();
        let mut outcome = WindowOutcome::Open;
        let output = self.egui.clone().run(input, |egui_ctx| {
            outcome = render(&self.ctx, &mut self.state, &ui_state, egui_ctx);
        });
        (outcome, output)
    }

    /// Click the widget whose text is `label`, returning the final outcome.
    fn click(&mut self, label: &str) -> WindowOutcome {
        self.frame(vec![]); // embedded windows need a frame to settle
        self.frame(vec![]);
        let (_, output) = self.frame(vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|s| find_text(&s.shape, label))
            .unwrap_or_else(|| panic!("no {label:?} on screen"));
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        self.frame(vec![egui::Event::PointerMoved(pos)]);
        self.frame(vec![button(true)]);
        self.frame(vec![button(false)]).0
    }

    /// Commands queued since the last call.
    fn sent(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.rx.try_recv().ok())
            .map(|c| format!("{c:?}"))
            .collect()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Every text string painted in one frame.
fn texts(output: &egui::FullOutput) -> Vec<String> {
    fn walk(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    output.shapes.iter().for_each(|s| walk(&s.shape, &mut out));
    out
}

fn find_text(shape: &egui::Shape, label: &str) -> Option<egui::Pos2> {
    match shape {
        egui::Shape::Text(t) if t.galley.text() == label => {
            Some(t.pos + t.galley.rect.center().to_vec2())
        }
        egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| find_text(s, label)),
        _ => None,
    }
}

fn level() -> TiltReading {
    TiltReading {
        status: TiltStatus::Ok,
        degrees: 0.1,
        placed: Some(true),
        gs_cam_tilt_angle: None,
        zero_direction_angle: None,
    }
}

#[test]
fn start_session_closes_the_window_then_stops_streams_then_arms() {
    let mut w = Window::prompted("start");
    assert_eq!(w.frame(vec![]).0, WindowOutcome::Open);
    assert_eq!(
        w.sent(),
        ["Monitor(StartCameraStream { camera_id: 1 })"],
        "opens on Impact Vision"
    );

    w.ctx.set_tilt(level());
    assert_eq!(w.click("Start Session"), WindowOutcome::SessionStarted);
    assert!(w.sent().is_empty(), "only `close` sends the start sequence");
    close(&w.ctx, &mut w.state, true);
    // Starting the session never arms the unit itself: it arms for the user's
    // ARM button or for a simulator that asked (see the remembered-ready test).
    assert_eq!(w.sent(), ["Monitor(StopAllCameraStreams)"]);
    assert!(!w.ctx.awaiting_alignment(), "the hold is over either way");
    assert!(w.state.session_released && w.state.tilt_gate.is_locked());
    assert!(!w.state.pre_arm_gate);

    // Reopening in the same session must not restart the Impact camera, even
    // on a camera tab click.
    assert_eq!(w.state.tab, VideoTab::Alignment);
    assert_eq!(w.frame(vec![]).0, WindowOutcome::Open);
    w.click("SHOT VISION");
    w.click("IMPACT VISION");
    assert!(w.sent().is_empty());

    // Re-align turns the camera back on and unfreezes the level readout.
    assert_eq!(w.click("Re-align"), WindowOutcome::Open);
    assert!(!w.state.session_released && !w.state.tilt_gate.is_locked());
    w.frame(vec![]);
    assert_eq!(w.sent(), ["Monitor(StartCameraStream { camera_id: 1 })"]);

    // Disconnecting while the window is closed resets it for the next session.
    w.state.session_released = true;
    w.state.sync_connection(false);
    assert!(!w.state.session_released && !w.state.tilt_gate.is_locked());
}

/// Start Session honours a simulator ready the alignment hold dropped, but
/// only while that simulator's link is still connected.
#[test]
fn start_session_arms_only_for_a_simulator_ready_it_remembered() {
    let mut w = Window::prompted("remembered");
    w.frame(vec![]);
    w.sent();
    w.ctx.set_tilt(level());
    w.ctx.remember_simulator_ready_dropped();
    w.ctx
        .update_ui(|ui| ui.simulator_link.phase = SimulatorPhase::Connected);
    close(&w.ctx, &mut w.state, true);
    assert_eq!(
        w.sent(),
        [
            "Monitor(StopAllCameraStreams)",
            "MonitorDelayed(Arm(Simulator))"
        ],
        "the simulator did ask"
    );
    assert!(!w.ctx.take_simulator_ready_dropped(), "taken exactly once");

    // The link is gone by now: the unit stays disarmed.
    let mut w = Window::prompted("gone");
    w.frame(vec![]);
    w.sent();
    w.ctx.set_tilt(level());
    w.ctx.remember_simulator_ready_dropped();
    w.ctx
        .update_ui(|ui| ui.simulator_link.phase = SimulatorPhase::Idle);
    close(&w.ctx, &mut w.state, true);
    assert_eq!(w.sent(), ["Monitor(StopAllCameraStreams)"]);
}

/// A simulator ready after Start Session arms as usual: the hold is over, so
/// nothing is dropped any more.
#[test]
fn a_simulator_ready_after_start_session_is_not_held() {
    let mut w = Window::prompted("after");
    w.frame(vec![]);
    w.ctx.set_tilt(level());
    assert_eq!(w.click("Start Session"), WindowOutcome::SessionStarted);
    close(&w.ctx, &mut w.state, true);
    assert!(!w.ctx.awaiting_alignment());
    assert!(!w.ctx.take_simulator_ready_dropped());
}

#[test]
fn closing_without_start_session_only_stops_streams() {
    let mut w = Window::prompted("x");
    w.frame(vec![]);
    w.sent();
    close(&w.ctx, &mut w.state, false);
    assert_eq!(w.sent(), ["Monitor(StopAllCameraStreams)"]);
    assert!(!w.state.session_released);
    assert!(w.ctx.awaiting_alignment(), "the device is still held");
}

#[test]
fn single_screen_shows_level_under_the_video_and_only_two_tabs() {
    let mut w = Window::prompted("screen");
    w.ctx.set_tilt(level());
    w.frame(vec![]);
    w.frame(vec![]);
    let (_, output) = w.frame(vec![]);
    let shown = texts(&output);
    for expected in [
        "Alignment",
        "Shot Replays",
        "IMPACT VISION",
        "SHOT VISION",
        "Ball Placement: OFF",
        "Unit Level",
        "+0.1°",
        "Level",
        "Start Session",
        "Require alignment before session",
    ] {
        assert!(shown.iter().any(|t| t == expected), "{expected:?} missing");
    }
    for gone in [
        "Live Video",
        "1. Alignment",
        "2. Unit Level",
        "3. Ball Placement",
        "Continue >",
        "Skip / auto-start session",
    ] {
        assert!(!shown.iter().any(|t| t == gone), "{gone:?} still shown");
    }
}

#[test]
fn start_session_needs_a_level_unit_while_the_gate_is_on() {
    let mut w = Window::prompted("gate");
    assert_eq!(
        w.click("Start Session"),
        WindowOutcome::Open,
        "not level yet"
    );
    assert!(!w.state.session_released);

    w.ctx.set_tilt(TiltReading {
        status: TiltStatus::TooFarForward,
        degrees: 0.6,
        ..level()
    });
    assert_eq!(w.click("Start Session"), WindowOutcome::Open, "tilted");
    assert!(!w.state.session_released);

    w.state.begin_alignment_prompt();
    assert!(!w.state.session_released);
    assert_eq!(w.state.tab, VideoTab::Alignment);
    assert_eq!(w.state.wizard_camera_requested, None);
    assert!(!w.state.wizard.ball_placement);
}

#[test]
fn ball_placement_toggle_keeps_the_current_camera_view() {
    let mut w = Window::prompted("ball");
    w.frame(vec![]);
    assert_eq!(w.sent(), ["Monitor(StartCameraStream { camera_id: 1 })"]);

    w.click("Ball Placement: OFF");
    assert!(w.state.wizard.ball_placement);
    assert_eq!(w.state.wizard.camera, CAMERA_GS, "still Impact Vision");
    assert!(w.sent().is_empty(), "no camera switch");

    w.click("SHOT VISION");
    assert_eq!(w.state.wizard.camera, CAMERA_RS);
    assert!(w.state.wizard.ball_placement, "survives a tab change");
    assert_eq!(w.sent(), ["Monitor(StartCameraStream { camera_id: 0 })"]);

    w.click("Ball Placement: ON");
    assert!(!w.state.wizard.ball_placement);
    assert_eq!(w.state.wizard.camera, CAMERA_RS, "still Shot Vision");
    assert!(w.sent().is_empty());
}

#[test]
fn shot_replays_tab_only_shows_where_videos_are_stored() {
    let mut w = Window::prompted("replays");
    assert_eq!(w.click("Shot Replays"), WindowOutcome::Open);
    assert_eq!(w.state.tab, VideoTab::Replay);
    let (_, output) = w.frame(vec![]);
    let shown = texts(&output);
    let dir = w.ctx.shots_dir().display().to_string();
    assert!(shown.iter().any(|t| t == "No shot replays yet."));
    // The storage location is the "Saved in" link's hover, not page text.
    assert!(shown.iter().any(|t| t == "Saved in"), "{shown:?}");
    assert!(!shown.iter().any(|t| t == &dir), "{dir} is hover text only");
    for t in &shown {
        assert!(
            !t.contains("9012") && !t.contains("ZMQFileTransfer") && !t.contains("64646"),
            "technical text shown: {t}"
        );
    }
    assert!(!shown.iter().any(|t| t == "Start Session"));
}

#[test]
fn unchecking_the_gate_releases_a_waiting_session() {
    let mut w = Window::prompted("uncheck");
    w.frame(vec![]);
    w.sent();
    assert_eq!(
        w.click("Require alignment before session"),
        WindowOutcome::Closed
    );
    assert!(!w.ctx.get_settings().video.alignment_gate_enabled);
    assert!(
        !w.ctx.awaiting_alignment(),
        "claimed before SettingsUpdated runs"
    );
    close(&w.ctx, &mut w.state, false);
    assert_eq!(
        w.sent(),
        ["SettingsUpdated", "Monitor(StopAllCameraStreams)"],
        "only the user or the simulator arms the device"
    );

    // With nothing waiting it is a plain setting.
    for _ in 0..2 {
        assert_eq!(
            w.click("Require alignment before session"),
            WindowOutcome::Open
        );
    }
}

/// The Settings page uses the same switch, with the window open or closed.
#[test]
fn settings_checkbox_applies_the_gate_like_the_window_does() {
    let mut w = Window::prompted("settings-gate");
    let ui_state = w.ctx.snapshot();
    assert!(!set_alignment_gate(&w.ctx, &mut w.state, &ui_state, true));
    assert!(
        w.ctx.awaiting_alignment(),
        "turning it on changes nothing here"
    );
    w.sent();

    close(&w.ctx, &mut w.state, false);
    w.sent();
    let ui_state = w.ctx.snapshot();
    assert!(set_alignment_gate(&w.ctx, &mut w.state, &ui_state, false));
    assert!(!w.ctx.awaiting_alignment());
    close(&w.ctx, &mut w.state, false);
    assert_eq!(
        w.sent(),
        ["SettingsUpdated", "Monitor(StopAllCameraStreams)"],
        "only the user or the simulator arms the device"
    );

    let ui_state = w.ctx.snapshot();
    assert!(!set_alignment_gate(&w.ctx, &mut w.state, &ui_state, false));
    assert_eq!(w.sent(), ["SettingsUpdated"], "nothing is waiting any more");
}

#[test]
fn tilt_resume_stays_off_impact_vision_and_holds_its_camera() {
    let mut w = Window::prompted("tilt");
    let mut ui_state = w.ctx.snapshot();
    let stale = TiltFreshness::Stale;
    assert!(
        !w.state.wants_tilt_resume(&ui_state, stale),
        "Impact Vision"
    );
    w.state.wizard.camera = CAMERA_RS;
    assert!(w.state.wants_tilt_resume(&ui_state, stale));
    assert!(!w.state.wants_tilt_resume(&ui_state, TiltFreshness::Live));
    w.state.wizard.camera = CAMERA_GS;

    ui_state.mlm2pro_mut().camera_streams[CAMERA_GS as usize] = Some(
        crate::launch_monitor::mlm2pro::alignment::CameraStreamInfo {
            camera_id: CAMERA_GS,
            fps: 5,
            width: 640,
            height: 480,
            url: String::new(),
        },
    );
    w.state.wizard_camera_requested = Some(CAMERA_GS);
    let mut actions = Vec::new();
    w.state.push_tilt_resume(&ui_state, &mut actions);
    assert!(matches!(
        actions[..],
        [
            MonitorCommand::StopCameraStream {
                camera_id: CAMERA_GS
            },
            MonitorCommand::Arm(ArmIntent::AlignmentPreview)
        ]
    ));
    assert_eq!(w.state.wizard_camera_requested, None);

    // Impact Vision comes back once the level readout is live again.
    ui_state.mlm2pro_mut().camera_streams[CAMERA_GS as usize] = None;
    assert!(!w.state.wants_camera_start(&ui_state, stale), "held");
    assert!(w.state.wants_camera_start(&ui_state, TiltFreshness::Live));

    w.state.wizard.camera = CAMERA_RS;
    w.state.last_auto_arm = Some(Instant::now());
    assert!(!w.state.wants_tilt_resume(&ui_state, stale), "cooldown");
}

/// The GS view is the one the device refuses while armed (9034): it stops and
/// disarm brings it back. RS is the opposite — it streams only while armed
/// (`camera_start_plan` queues RS and arms first) — so the arm state must never
/// stop it. Gating RS on armed was killing Shot Vision the instant the unit
/// armed, which is exactly when RS becomes streamable.
#[test]
fn only_the_gs_view_stops_while_armed_and_rs_keeps_streaming() {
    let _ffmpeg = crate::video::lock_for_tests();
    let mut ui_state = UiState::new(crate::settings::AppSettings::default());
    ui_state.mlm2pro_mut().camera_streams[CAMERA_RS as usize] = Some(
        crate::launch_monitor::mlm2pro::alignment::CameraStreamInfo {
            camera_id: CAMERA_RS,
            fps: 20,
            width: 768,
            height: 720,
            url: "rtsp://192.0.2.44:554/rapsodo/live".to_string(),
        },
    );
    ui_state.mlm2pro_mut().camera_streams[CAMERA_GS as usize] = Some(
        crate::launch_monitor::mlm2pro::alignment::CameraStreamInfo {
            camera_id: CAMERA_GS,
            fps: 5,
            width: 640,
            height: 480,
            url: "rtsp://192.0.2.44:554/impact".to_string(),
        },
    );
    let mut state = AlignmentWindowState::default();

    // Armed: the GS view is stopped and knows the reason; RS — which streams
    // only while armed — is NOT stopped by the arm state.
    ui_state.mlm2pro_mut().native_armed = true;
    pumps::sync_live_pumps(&mut state, &ui_state);
    assert!(
        state.paused_armed[CAMERA_GS as usize],
        "the GS view stops while armed"
    );
    assert!(
        !state.paused_armed[CAMERA_RS as usize],
        "RS streams while armed: the arm state must not stop it"
    );

    // Disarm with the window still open: the GS view comes back.
    ui_state.mlm2pro_mut().native_armed = false;
    pumps::sync_live_pumps(&mut state, &ui_state);
    assert!(
        !state.paused_armed[CAMERA_GS as usize],
        "the GS pause is over"
    );
}

/// FW 6 (V3 over LAN) allows both cameras while the unit is armed: neither
/// view is paused by the arm state. FW 4.x keeps its pause (test above).
#[test]
fn on_fw6_neither_view_stops_while_armed() {
    let _ffmpeg = crate::video::lock_for_tests();
    let mut ui_state = UiState::new(crate::settings::AppSettings::default());
    ui_state.mlm2pro_mut().camera_streams[CAMERA_GS as usize] = Some(
        crate::launch_monitor::mlm2pro::alignment::CameraStreamInfo {
            camera_id: CAMERA_GS,
            fps: 5,
            width: 640,
            height: 480,
            url: "rtsp://192.0.2.44:554/impact".to_string(),
        },
    );
    ui_state.mlm2pro_mut().v3_lan_connected = true;
    ui_state.mlm2pro_mut().native_armed = true;
    let mut state = AlignmentWindowState::default();
    pumps::sync_live_pumps(&mut state, &ui_state);
    assert_eq!(state.paused_armed, [false, false]);
    assert!(ui_state.mlm2pro().camera_while_armed_ok());
    // FW 4.x (RHost link): the rule is unchanged.
    ui_state.mlm2pro_mut().v3_lan_connected = false;
    ui_state.mlm2pro_mut().native_rhost_connected = true;
    assert!(!ui_state.mlm2pro().camera_while_armed_ok());
}

/// FW 4.x behaves as before this branch: reopening the window after Start
/// Session, while ARMED, sends no camera start (which would make the RDC
/// worker disarm the unit) and no disarm. Only "Re-align" starts it.
#[test]
fn fw4_reopen_while_armed_sends_no_camera_start_and_no_disarm() {
    let mut w = Window::prompted("reopen-fw4");
    w.frame(vec![]);
    w.sent();
    w.ctx.set_tilt(level());
    assert_eq!(w.click("Start Session"), WindowOutcome::SessionStarted);
    close(&w.ctx, &mut w.state, true);
    w.ctx.set_native_armed(true);
    w.sent();
    w.state
        .prepare_open(w.ctx.snapshot().mlm2pro().camera_while_armed_ok());
    for _ in 0..3 {
        w.frame(vec![]);
    }
    assert!(
        w.state.session_released,
        "still released: nothing restarted"
    );
    assert_eq!(w.sent(), Vec::<String>::new(), "no start, no disarm");
}

/// The 2026-12-27 log: Start Session closed the window, and the reopened
/// window sent no StartCameraStream. Reopening restarts the shown tile's
/// stream, with no arm or disarm.
#[test]
fn reopening_after_start_session_requests_the_camera_again() {
    let mut w = Window::prompted("reopen");
    w.frame(vec![]);
    assert_eq!(w.sent(), ["Monitor(StartCameraStream { camera_id: 1 })"]);
    w.ctx.set_tilt(level());
    assert_eq!(w.click("Start Session"), WindowOutcome::SessionStarted);
    close(&w.ctx, &mut w.state, true);
    w.sent();
    // Closed: the unit's stream is gone; the user reopens the window.
    w.state.prepare_open(true);
    w.frame(vec![]);
    assert_eq!(
        w.sent(),
        ["Monitor(StartCameraStream { camera_id: 1 })"],
        "the reopened window asks for its stream"
    );
    assert!(!w.state.session_released);
}

/// The replay window's top bar never clips or overlaps: at the window's
/// minimum size (640x560) and wider, on both tabs, every button is fully
/// inside the window and none is painted over another (TC-GUI11).
#[test]
fn the_top_bar_never_clips_or_overlaps_down_to_the_minimum_size() {
    let temp_guard = crate::testdirs::TempDirGuard::new("video-top-bar");
    let dir = temp_guard.path().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(dir.clone(), tx);
    let mut ui_state = ctx.snapshot();
    let mut shots = Vec::new();
    for number in [12, 11] {
        let mut shot = crate::shot_store::StoredShot::new(
            format!("shot-{number}"),
            std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + number as u64),
            crate::measurement::ShotRecord {
                shot_number: number,
                club: "7I".into(),
                ball_speed: 120.0,
                ..Default::default()
            },
        );
        shot.angle1 = Some("angle_1.mp4".to_string());
        shots.push(shot);
    }
    ui_state.shot_store = shots.into();
    // The tallest band: every stat drawn in rows, the case a short window cuts.
    let mut settings = (*ui_state.settings).clone();
    settings.video.replay_stats.size = crate::settings::ReplayStatsSize::Expanded;
    ui_state.settings = std::sync::Arc::new(settings);
    let egui_ctx = egui::Context::default();
    crate::ui::theme::apply(
        &egui_ctx,
        crate::ui::theme::theme_key(&ui_state.settings.application_settings),
    );
    let labels = [
        "Close",
        "Older",
        "Newer",
        "Details",
        "Saved in",
        "Customize",
        "Alignment",
        "Shot Replays",
    ];
    for tab in [VideoTab::Replay, VideoTab::Alignment] {
        for (w, h) in [
            (640.0, 560.0),
            (700.0, 560.0),
            (800.0, 560.0),
            (900.0, 600.0),
            (960.0, 560.0),
            (1080.0, 760.0),
            (1400.0, 800.0),
        ] {
            let mut state = AlignmentWindowState::default();
            state.show_tab(tab);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            let mut found: Vec<(String, egui::Rect)> = Vec::new();
            let mut cut: Vec<(String, egui::Rect, egui::Rect)> = Vec::new();
            // A few frames: the bar measures its groups, then lays out.
            for _ in 0..4 {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let output = egui_ctx.run(input, |c| {
                    egui::CentralPanel::default().show(c, |ui| {
                        render_inner(&ctx, &mut state, &ui_state, c, ui, false);
                    });
                });
                found.clear();
                cut.clear();
                for shape in &output.shapes {
                    if let egui::Shape::Text(t) = &shape.shape {
                        let text = t.galley.text().to_string();
                        // No text is cut by its clip (a half row of the band).
                        let r = t.visual_bounding_rect();
                        // (Text wholly outside the clip is scrolled away, not cut.)
                        let clip = shape.clip_rect.expand(1.0);
                        if r.is_positive() && clip.intersects(r) && !clip.contains_rect(r) {
                            cut.push((text.clone(), r, shape.clip_rect));
                        }
                        if labels.contains(&text.as_str()) {
                            found.push((text, t.visual_bounding_rect()));
                        }
                    }
                }
            }
            assert!(
                cut.is_empty(),
                "{tab:?} at {w}x{h}: text cut by its clip: {cut:?}"
            );
            let want = if tab == VideoTab::Replay { 8 } else { 3 };
            assert_eq!(found.len(), want, "{tab:?} at {w}x{h}: {found:?}");
            for (i, (text, rect)) in found.iter().enumerate() {
                assert!(
                    screen.contains_rect(*rect),
                    "{tab:?} at {w}x{h}: {text:?} {rect:?} leaves the window"
                );
                for (other, orect) in &found[i + 1..] {
                    assert!(
                        !rect.intersects(*orect),
                        "{tab:?} at {w}x{h}: {text:?} {rect:?} overlaps {other:?} {orect:?}"
                    );
                }
            }
        }
    }
}
