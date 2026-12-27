use super::*;
use crate::launch_monitor::mlm::mlm2pro::alignment::BallPositionSample;
use crate::state::{BackendCommand, SharedContext};

fn sample(gs: Option<[(i32, i32); 4]>) -> BallPositionSample {
    BallPositionSample {
        gs,
        ..BallPositionSample::default()
    }
}

const INSIDE: [(i32, i32); 4] = [(391, 301), (98, 301), (128, 428), (346, 428)];

fn wants(waiting: bool) -> Wants {
    Wants {
        enabled: true,
        lan_v3: true,
        blocked: false,
        waiting,
        ready: false,
        alignment_open: false,
        linger: Linger::Secs(1.5),
    }
}

#[test]
fn the_pill_follows_the_ball_state() {
    assert_eq!(
        pill_for(BallState::Missing),
        Some(("BALL NOT FOUND", PillTone::Error))
    );
    assert_eq!(
        pill_for(BallState::Found),
        Some(("OUT OF HITTING AREA", PillTone::Warning))
    );
    assert_eq!(pill_for(BallState::Locked), Some(("READY", PillTone::Good)));
    assert_eq!(pill_for(BallState::Unknown), None);
}

#[test]
fn only_samples_inside_the_picture_are_drawn() {
    assert!(sample_in_picture(&sample(Some(INSIDE))));
    assert!(!sample_in_picture(&sample(Some([
        (391, -301),
        (98, -301),
        (128, -428),
        (346, -428)
    ]))));
    assert!(!sample_in_picture(&sample(Some([
        (900, 301),
        (98, 301),
        (128, 428),
        (346, 428)
    ]))));
    assert!(!sample_in_picture(&sample(None)));
    let skipped = overlay_plan(
        Some(&sample(Some([(0, -5), (1, 1), (2, 2), (3, 3)]))),
        BallState::Found,
        Some((10, 10)),
    );
    assert_eq!(
        skipped,
        OverlayPlan {
            rings: false,
            fill: false,
            dot: None
        }
    );
    assert!(!overlay_plan(None, BallState::Found, None).rings);
}

#[test]
fn the_fill_and_the_dot_follow_the_ball_state() {
    let s = sample(Some(INSIDE));
    let missing = overlay_plan(Some(&s), BallState::Missing, Some((200, 300)));
    assert_eq!(
        missing,
        OverlayPlan {
            rings: true,
            fill: false,
            dot: None
        }
    );
    let found = overlay_plan(Some(&s), BallState::Found, Some((200, 300)));
    assert_eq!(
        found,
        OverlayPlan {
            rings: true,
            fill: true,
            dot: Some((200, 300))
        }
    );
    let locked = overlay_plan(Some(&s), BallState::Locked, Some((200, 300)));
    assert_eq!(
        locked,
        OverlayPlan {
            rings: true,
            fill: false,
            dot: Some((200, 300))
        }
    );
    assert_eq!(
        overlay_plan(Some(&s), BallState::Found, Some((900, 300))).dot,
        None
    );
}

#[test]
fn it_opens_only_while_armed_waiting_over_v3_lan_and_on() {
    let mut video = BallVideo::default();
    assert!(video.wants_open(&wants(true), 0.0));
    let mut off = wants(true);
    off.enabled = false;
    assert!(!BallVideo::default().wants_open(&off, 0.0));
    let mut other = wants(true);
    other.lan_v3 = false;
    assert!(!BallVideo::default().wants_open(&other, 0.0));
    let mut alignment = wants(true);
    alignment.alignment_open = true;
    assert!(!BallVideo::default().wants_open(&alignment, 0.0));
}

#[test]
fn a_shot_a_disarm_or_a_disconnect_closes_it() {
    let mut video = BallVideo::default();
    assert!(video.wants_open(&wants(true), 0.0));
    assert!(!video.wants_open(&wants(false), 1.0));
    // Back while waiting, once the 2 s re-open pause (debounce) is over.
    assert!(video.wants_open(&wants(true), 3.5), "back while waiting");
}

/// The decision is logged once when it flips, with its four inputs, and
/// never again while it stays the same (no line per frame).
#[test]
fn the_popup_decision_is_logged_once_per_change() {
    let mut video = BallVideo::default();
    let waiting = wants(true);
    assert_eq!(video.decision_line(false, &waiting), None, "starts closed");
    assert_eq!(
        video.decision_line(true, &waiting).as_deref(),
        Some(
            "ball video popup: open=true (enabled=true waiting=true lan=true alignment_open=false)"
        )
    );
    for _ in 0..3 {
        assert_eq!(video.decision_line(true, &waiting), None);
    }
    let mut aligned = wants(true);
    aligned.alignment_open = true;
    assert_eq!(
        video.decision_line(false, &aligned).as_deref(),
        Some(
            "ball video popup: open=false (enabled=true waiting=true lan=true alignment_open=true)"
        )
    );
    assert_eq!(video.decision_line(false, &aligned), None);
}

/// The borderless popup carries only its chrome — the corner x that closes
/// it, the drag that moves it and the edge/corner resize zones — and no
/// configuration buttons: its place, close delay and stay-open come from
/// Settings, like every other video popup.
#[test]
fn the_popup_carries_only_its_chrome_and_no_config_buttons() {
    let source = include_str!("ball_video.rs");
    let body =
        &source[source.find("pub fn show(").unwrap()..source.find("fn sync_camera").unwrap()];
    for forbidden in ["egui::Button", "ui.button", "ui.put(", "toggle_pin"] {
        assert!(!body.contains(forbidden), "popup draws {forbidden}");
    }
    for required in [
        "open_borderless",
        "edge_resize_zones",
        "ViewportCommand::Close",
        "Sense::drag",
    ] {
        assert!(body.contains(required), "popup lacks {required}");
    }
}

#[test]
fn it_closes_after_the_delay_and_the_user_close_sticks() {
    let mut video = BallVideo::default();
    assert!(video.wants_open(&wants(true), 0.0));
    let mut ready = wants(true);
    ready.ready = true;
    assert!(video.wants_open(&ready, 1.0));
    assert!(video.wants_open(&ready, 2.4));
    assert!(
        !video.wants_open(&ready, 2.6),
        "closed after the 1.5 s delay"
    );
    let mut now = BallVideo::default();
    let mut zero = ready;
    zero.linger = Linger::Secs(0.0);
    let mut placing = wants(true);
    placing.linger = Linger::Secs(0.0);
    assert!(now.wants_open(&placing, 0.0));
    assert!(!now.wants_open(&zero, 1.0));
    let mut stay = BallVideo::default();
    let mut placing = wants(true);
    placing.linger = Linger::UntilNotWaiting;
    assert!(stay.wants_open(&placing, 0.0));
    let mut ready = placing;
    ready.ready = true;
    assert!(stay.wants_open(&ready, 500.0));
    let mut closed = BallVideo::default();
    assert!(closed.wants_open(&wants(true), 0.0));
    closed.rules.user_closed();
    assert!(!closed.wants_open(&wants(true), 1.0));
}

/// When turned off, draws nothing and starts no camera, for both FW 6 identities.
#[test]
fn when_turned_off_draws_nothing_and_starts_no_camera() {
    for identity in [V3Identity::Mlm2Pro, V3Identity::Mlm2xPro] {
        let guard = crate::testdirs::TempDirGuard::new("ball-video-off");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), tx);
        assert!(identity.show_ball_position_video(&ctx.get_settings()));
        ctx.update_settings(|s| *identity.show_ball_position_video_mut(s) = false);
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
        let mut video = BallVideo::for_identity(identity);
        for _ in 0..3 {
            let state = ctx.snapshot();
            let cx = MonitorUiContext {
                ctx: &ctx,
                state: &state,
            };
            let _ = egui.run(egui::RawInput::default(), |egui_ctx| {
                video.show(egui_ctx, &cx, false)
            });
        }
        assert!(!video.camera_on(), "{identity:?}");
        assert!(video.window.is_none(), "{identity:?}");
        assert!(!video.decoder_running(), "{identity:?}");
        while let Ok(command) = rx.try_recv() {
            assert!(
                !matches!(command, BackendCommand::Monitor(_)),
                "{identity:?}: no camera command: {command:?}"
            );
        }
    }
}

/// On: both identities ask for the camera while armed+waiting over LAN and
/// stop it when the unit stops waiting; neither starts over non-LAN (Bluetooth).
#[test]
fn on_both_identities_ask_for_camera_over_lan_and_not_over_bluetooth() {
    for identity in [V3Identity::Mlm2Pro, V3Identity::Mlm2xPro] {
        let guard = crate::testdirs::TempDirGuard::new("ball-video-on");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), tx);
        ctx.update_settings(|s| *identity.show_ball_position_video_mut(s) = true);
        let waiting = crate::launch_monitor::BallWait {
            armed: true,
            processing: false,
            ball: BallState::Missing,
            spot: None,
        };
        let egui = egui::Context::default();
        let mut video = BallVideo::for_identity(identity);
        let frame = |video: &mut BallVideo| {
            let state = ctx.snapshot();
            let cx = MonitorUiContext {
                ctx: &ctx,
                state: &state,
            };
            let _ = egui.run(egui::RawInput::default(), |egui_ctx| {
                video.show(egui_ctx, &cx, false)
            });
        };

        // Bluetooth (not V3 LAN): never opens or asks for the camera.
        ctx.update_ui(|ui| {
            ui.mlm2pro_mut().v3_lan_connected = false;
            ui.ball_wait = waiting;
        });
        frame(&mut video);
        assert!(
            !video.camera_on(),
            "{identity:?} must not start over Bluetooth"
        );

        // V3 LAN (Wi-Fi or USB): asks for the camera.
        ctx.update_ui(|ui| {
            ui.mlm2pro_mut().v3_lan_connected = true;
            ui.ball_wait = waiting;
        });
        frame(&mut video);
        assert!(video.camera_on(), "{identity:?} must start over V3 LAN");

        // A shot: the unit is processing.
        ctx.update_ui(|ui| ui.ball_wait.processing = true);
        frame(&mut video);
        assert!(
            !video.camera_on(),
            "{identity:?}: the camera stops on a shot"
        );
        let mut starts = Vec::new();
        while let Ok(command) = rx.try_recv() {
            if let BackendCommand::Monitor(MonitorCommand::Extension(ext)) = command {
                if let Some(Mlm2ProCommand::BallViewCamera { start }) =
                    ext.downcast_ref::<Mlm2ProCommand>()
                {
                    starts.push(*start);
                }
            }
        }
        assert_eq!(starts, vec![true, false], "{identity:?}");
    }
}

/// The session wants the unit disarmed, or gave up disarming it: the popup
/// stays shut and asks for no camera, so it never joins the fight.
#[test]
fn a_blocked_session_opens_no_popup_and_asks_for_no_camera() {
    let mut video = BallVideo::default();
    let blocked = Wants {
        blocked: true,
        ..wants(true)
    };
    assert!(!video.wants_open(&blocked, 0.0));
    assert!(video.wants_open(&wants(true), 10.0), "unblocked it opens");

    let guard = crate::testdirs::TempDirGuard::new("ball-video-blocked");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), tx);
    let identity = V3Identity::Mlm2Pro;
    ctx.update_settings(|s| *identity.show_ball_position_video_mut(s) = true);
    ctx.update_ui(|ui| {
        let state = ui.mlm2pro_mut();
        state.v3_lan_connected = true;
        state.v3_popup_blocked = true;
        ui.ball_wait = crate::launch_monitor::BallWait {
            armed: true,
            processing: false,
            ball: BallState::Missing,
            spot: None,
        };
    });
    let egui = egui::Context::default();
    let mut shown = BallVideo::for_identity(identity);
    let state = ctx.snapshot();
    let cx = MonitorUiContext {
        ctx: &ctx,
        state: &state,
    };
    let _ = egui.run(egui::RawInput::default(), |egui_ctx| {
        shown.show(egui_ctx, &cx, false)
    });
    assert!(!shown.camera_on());
    while let Ok(command) = rx.try_recv() {
        assert!(
            !matches!(command, BackendCommand::Monitor(_)),
            "no camera request: {command:?}"
        );
    }
}

/// FW 4.x never sets the V3 LAN flag, so its popup never opens and no
/// ball-view camera is requested, armed or not.
#[test]
fn a_unit_without_the_v3_lan_link_never_opens_the_popup() {
    let mut video = BallVideo::default();
    let fw4 = Wants {
        lan_v3: false,
        ..wants(true)
    };
    for now in [0.0, 5.0, 50.0] {
        assert!(!video.wants_open(&fw4, now));
    }
}

/// The popup that just closed does not open again within 2 s.
#[test]
fn the_popup_does_not_reopen_within_two_seconds_of_closing() {
    let mut video = BallVideo::default();
    assert!(video.wants_open(&wants(true), 0.0));
    assert!(!video.wants_open(&wants(false), 1.0), "closed");
    assert!(!video.wants_open(&wants(true), 1.2), "debounced");
    assert!(!video.wants_open(&wants(true), 2.9), "still inside 2 s");
    assert!(video.wants_open(&wants(true), 3.1), "after the pause");
}
