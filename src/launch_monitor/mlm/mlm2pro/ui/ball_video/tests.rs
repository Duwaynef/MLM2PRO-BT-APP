use super::*;
use crate::launch_monitor::mlm2pro::alignment::BallPositionSample;
use crate::state::{BackendCommand, SharedContext};

fn sample(gs: Option<[(i32, i32); 4]>) -> BallPositionSample {
    BallPositionSample { gs, ..BallPositionSample::default() }
}

const INSIDE: [(i32, i32); 4] = [(391, 301), (98, 301), (128, 428), (346, 428)];

fn wants(waiting: bool) -> Wants {
    Wants {
        enabled: true,
        lan_v3: true,
        waiting,
        ready: false,
        alignment_open: false,
        linger: Linger::Secs(1.5),
    }
}

#[test]
fn the_pill_follows_the_ball_state() {
    assert_eq!(pill_for(BallState::Missing), Some(("BALL NOT FOUND", PillTone::Error)));
    assert_eq!(pill_for(BallState::Found), Some(("OUT OF HITTING AREA", PillTone::Warning)));
    assert_eq!(pill_for(BallState::Locked), Some(("READY", PillTone::Good)));
    assert_eq!(pill_for(BallState::Unknown), None);
}

#[test]
fn only_samples_inside_the_picture_are_drawn() {
    assert!(sample_in_picture(&sample(Some(INSIDE))));
    // A unit being moved sends corners far outside, even negative ones.
    assert!(!sample_in_picture(&sample(Some([(391, -301), (98, -301), (128, -428), (346, -428)]))));
    assert!(!sample_in_picture(&sample(Some([(900, 301), (98, 301), (128, 428), (346, 428)]))));
    assert!(!sample_in_picture(&sample(None)));
    let skipped = overlay_plan(Some(&sample(Some([(0, -5), (1, 1), (2, 2), (3, 3)]))), BallState::Found, Some((10, 10)));
    assert_eq!(skipped, OverlayPlan { rings: false, fill: false, dot: None });
    assert!(!overlay_plan(None, BallState::Found, None).rings);
}

#[test]
fn the_fill_and_the_dot_follow_the_ball_state() {
    let s = sample(Some(INSIDE));
    let missing = overlay_plan(Some(&s), BallState::Missing, Some((200, 300)));
    assert_eq!(missing, OverlayPlan { rings: true, fill: false, dot: None });
    let found = overlay_plan(Some(&s), BallState::Found, Some((200, 300)));
    assert_eq!(found, OverlayPlan { rings: true, fill: true, dot: Some((200, 300)) });
    // The area is not filled once the ball is in it.
    let locked = overlay_plan(Some(&s), BallState::Locked, Some((200, 300)));
    assert_eq!(locked, OverlayPlan { rings: true, fill: false, dot: Some((200, 300)) });
    // A spot outside the picture is not drawn (its space is unverified).
    assert_eq!(overlay_plan(Some(&s), BallState::Found, Some((900, 300))).dot, None);
}

#[test]
fn it_opens_only_while_armed_waiting_over_v3_lan_and_on() {
    let mut video = BallVideo::default();
    assert!(video.wants_open(&wants(true), 0.0));
    // Off by default: never opens.
    let mut off = wants(true);
    off.enabled = false;
    assert!(!BallVideo::default().wants_open(&off, 0.0));
    // Not over the V3 LAN link (FW 4.x, Bluetooth): never.
    let mut other = wants(true);
    other.lan_v3 = false;
    assert!(!BallVideo::default().wants_open(&other, 0.0));
    // The Alignment window has the camera: not at the same time.
    let mut alignment = wants(true);
    alignment.alignment_open = true;
    assert!(!BallVideo::default().wants_open(&alignment, 0.0));
}

#[test]
fn a_shot_a_disarm_or_a_disconnect_closes_it_even_when_pinned() {
    let mut video = BallVideo::default();
    assert!(video.wants_open(&wants(true), 0.0));
    video.rules.toggle_pin();
    assert!(video.rules.pinned());
    // Processing, disarm and disconnect all read as "not waiting".
    assert!(!video.wants_open(&wants(false), 1.0));
    assert!(video.wants_open(&wants(true), 2.0), "back while waiting, still pinned");
}

#[test]
fn it_closes_after_the_delay_and_the_user_close_sticks() {
    let mut video = BallVideo::default();
    assert!(video.wants_open(&wants(true), 0.0));
    let mut ready = wants(true);
    ready.ready = true;
    assert!(video.wants_open(&ready, 1.0));
    assert!(video.wants_open(&ready, 2.4));
    assert!(!video.wants_open(&ready, 2.6), "closed after the 1.5 s delay");
    // Zero: closes the moment the ball is ready.
    let mut now = BallVideo::default();
    let mut zero = ready;
    zero.linger = Linger::Secs(0.0);
    let mut placing = wants(true);
    placing.linger = Linger::Secs(0.0);
    assert!(now.wants_open(&placing, 0.0));
    assert!(!now.wants_open(&zero, 1.0));
    // Stay open: until the shot.
    let mut stay = BallVideo::default();
    let mut placing = wants(true);
    placing.linger = Linger::UntilNotWaiting;
    assert!(stay.wants_open(&placing, 0.0));
    let mut ready = placing;
    ready.ready = true;
    assert!(stay.wants_open(&ready, 500.0));
    // The user closes it: shut until the ball was ready once.
    let mut closed = BallVideo::default();
    assert!(closed.wants_open(&wants(true), 0.0));
    closed.rules.user_closed();
    assert!(!closed.wants_open(&wants(true), 1.0));
}

/// Off by default draws nothing and starts no camera.
#[test]
fn off_by_default_draws_nothing_and_starts_no_camera() {
    let guard = crate::testdirs::TempDirGuard::new("ball-video-off");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), tx);
    assert!(!ctx.get_settings().monitors.mlm2pro.show_ball_position_video);
    // A unit that waits for a ball over the V3 LAN link.
    ctx.update_ui(|ui| {
        ui.mlm2pro_mut().v3_lan_connected = true;
        ui.ball_wait = crate::launch_monitor::BallWait {
            armed: true,
            processing: false,
            ball: BallState::Missing,
            spot: None,
        };
    });
    let egui = egui::Context::default();
    let mut video = BallVideo::default();
    for _ in 0..3 {
        let state = ctx.snapshot();
        let cx = MonitorUiContext { ctx: &ctx, state: &state };
        let _ = egui.run(egui::RawInput::default(), |egui_ctx| video.show(egui_ctx, &cx, false));
    }
    assert!(!video.camera_on());
    assert!(video.window.is_none());
    assert!(!video.decoder_running());
    while let Ok(command) = rx.try_recv() {
        assert!(!matches!(command, BackendCommand::Monitor(_)), "no camera command: {command:?}");
    }
}

/// On: the camera is asked for while waiting and stopped on a shot.
#[test]
fn on_it_asks_for_the_camera_and_stops_it_when_the_unit_stops_waiting() {
    let guard = crate::testdirs::TempDirGuard::new("ball-video-on");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), tx);
    ctx.update_settings(|s| s.monitors.mlm2pro.show_ball_position_video = true);
    let waiting = crate::launch_monitor::BallWait {
        armed: true,
        processing: false,
        ball: BallState::Missing,
        spot: None,
    };
    ctx.update_ui(|ui| {
        ui.mlm2pro_mut().v3_lan_connected = true;
        ui.ball_wait = waiting;
    });
    let egui = egui::Context::default();
    let mut video = BallVideo::default();
    let frame = |video: &mut BallVideo| {
        let state = ctx.snapshot();
        let cx = MonitorUiContext { ctx: &ctx, state: &state };
        let _ = egui.run(egui::RawInput::default(), |egui_ctx| video.show(egui_ctx, &cx, false));
    };
    frame(&mut video);
    assert!(video.camera_on());
    // A shot: the unit is processing.
    ctx.update_ui(|ui| ui.ball_wait.processing = true);
    frame(&mut video);
    assert!(!video.camera_on(), "the camera stops on a shot");
    let mut starts = Vec::new();
    while let Ok(command) = rx.try_recv() {
        if let BackendCommand::Monitor(MonitorCommand::Extension(ext)) = command {
            if let Some(Mlm2ProCommand::BallViewCamera { start }) = ext.downcast_ref::<Mlm2ProCommand>() {
                starts.push(*start);
            }
        }
    }
    assert_eq!(starts, vec![true, false]);
}
