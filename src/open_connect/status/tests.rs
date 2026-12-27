use super::*;
use crate::launch_monitor::BallState;
use crate::open_connect::protocol::{BallData, OpenConnectApiMessage};
use crate::settings::{AppSettings, Simulator};
use crate::state::UiState;

fn wait(armed: bool, processing: bool, ball: BallState) -> BallWait {
    BallWait {
        armed,
        processing,
        ball,
        spot: None,
    }
}

fn inputs<'a>(wait: &'a BallWait, pureplay: bool) -> StatusInputs<'a> {
    StatusInputs {
        open_api_status: true,
        include_ball_detected: true,
        pretend_sgo: false,
        tournament: false,
        pureplay,
        // The mapping tests pin the fields, not the gate: the driver reports.
        readiness_reported: true,
        wait,
    }
}

fn keys(json: &str) -> serde_json::Value {
    serde_json::from_str::<serde_json::Value>(json).unwrap()["ShotDataOptions"].clone()
}

fn shot() -> OpenConnectApiMessage {
    OpenConnectApiMessage::new_shot(
        5,
        false,
        BallData {
            speed: 140.0,
            spin_axis: 1.5,
            total_spin: 3000.0,
            back_spin: 2999.0,
            side_spin: 79.0,
            hla: 0.5,
            vla: 14.0,
        },
        None,
        false,
    )
}

/// The pre-feature rule for a driver that cannot report readiness (no
/// status change, no ball wait): no status messages at all — not a
/// `Ready=false` — and its shots keep `Ready=true`, the ball key out.
#[test]
fn a_driver_without_a_readiness_source_sends_no_status_and_shots_keep_true() {
    // A state that would be ready and silent about the ball if it were
    // reported: the gate, not the state, decides.
    let state = wait(true, false, BallState::Unknown);
    let mut input = inputs(&state, false);
    input.readiness_reported = false;
    assert!(plan(&input).is_none(), "no status message without a report");
    // The pretend-SquareGolf keepalive caller falls back to its fixed
    // message when the plan is none, exactly as before the feature.
    input.pretend_sgo = true;
    assert!(plan(&input).is_none());
    // The shot carries true as always, byte for byte the old message.
    let before = shot().build_payload(false).unwrap();
    let mut silent = shot();
    apply_to_shot(&mut silent, true, true, false, None);
    assert_eq!(silent.build_payload(false).unwrap(), before);
    assert!(before.contains("\"LaunchMonitorIsReady\":true"));
    assert!(!before.contains("LaunchMonitorBallDetected"));
}

/// One test per row of the mapping table, through the real message.
#[test]
fn every_row_of_the_table_is_what_the_simulator_gets() {
    let rows = [
        // (armed, processing, ball) -> (ready, ball key)
        (wait(false, false, BallState::Missing), false, Some(false)),
        (wait(true, true, BallState::Locked), false, Some(false)),
        (wait(true, false, BallState::Missing), true, Some(false)),
        (wait(true, false, BallState::Found), true, Some(false)),
        (wait(true, false, BallState::Locked), true, Some(true)),
        (wait(true, false, BallState::Unknown), true, None),
        (wait(false, false, BallState::Unknown), false, None),
    ];
    for (state, ready, ball) in rows {
        let message = plan(&inputs(&state, false)).expect("a message");
        let options = keys(&message.json);
        assert_eq!(options["LaunchMonitorIsReady"], ready, "{state:?}");
        assert_eq!(options["IsHeartBeat"], true);
        assert_eq!(options["ContainsBallData"], false);
        assert_eq!(options["ContainsClubData"], false);
        match ball {
            Some(b) => assert_eq!(options["LaunchMonitorBallDetected"], b, "{state:?}"),
            None => assert!(
                options.get("LaunchMonitorBallDetected").is_none(),
                "{state:?}"
            ),
        }
        let value: serde_json::Value = serde_json::from_str(&message.json).unwrap();
        assert!(value.get("BallData").is_none() && value.get("ClubData").is_none());
    }
}

#[test]
fn ready_only_never_sends_the_ball_key() {
    for ball in [
        BallState::Unknown,
        BallState::Missing,
        BallState::Found,
        BallState::Locked,
    ] {
        let state = wait(true, false, ball);
        let mut input = inputs(&state, false);
        input.include_ball_detected = false;
        let message = plan(&input).unwrap();
        assert!(
            !message.json.contains("LaunchMonitorBallDetected"),
            "{message:?}"
        );
        let mut shot = shot();
        apply_to_shot(&mut shot, true, false, false, Some(&state));
        assert!(!shot
            .build_payload(false)
            .unwrap()
            .contains("LaunchMonitorBallDetected"));
    }
}

/// Status goes to every OpenConnect simulator, never to Pureplay.
#[test]
fn status_goes_to_every_simulator_kind_but_not_to_pureplay() {
    let state = wait(true, false, BallState::Locked);
    for simulator in Simulator::ALL {
        let mut settings = AppSettings::default();
        settings.open_connect.simulator = simulator;
        let ui = UiState::new(settings);
        let sent = plan(&inputs(&state, ui.pureplay_simulator_active())).is_some();
        let pureplay_open_connect = simulator == Simulator::PureplayOpenConnect;
        assert_eq!(sent, !pureplay_open_connect, "{simulator:?}");
    }
    // Pureplay Connect's own wire and a simulator that names itself Pureplay.
    let mut ui = UiState::new(AppSettings::default());
    ui.pureplay_session = true;
    assert!(plan(&inputs(&state, ui.pureplay_simulator_active())).is_none());
    let mut ui = UiState::new(AppSettings::default());
    ui.pureplay_target = true;
    assert!(plan(&inputs(&state, ui.pureplay_simulator_active())).is_none());
}

#[test]
fn off_sends_nothing_and_leaves_the_shot_json_byte_identical() {
    let state = wait(true, false, BallState::Locked);
    let mut off = inputs(&state, false);
    off.open_api_status = false;
    assert!(plan(&off).is_none());
    let before = shot().build_payload(false).unwrap();
    let mut changed = shot();
    apply_to_shot(&mut changed, false, true, false, Some(&state));
    assert_eq!(changed.build_payload(false).unwrap(), before);
    // On, with no ball state known: still identical.
    let mut unknown = shot();
    apply_to_shot(
        &mut unknown,
        true,
        true,
        false,
        Some(&wait(true, false, BallState::Unknown)),
    );
    // A driver that cannot report readiness (FW 4.x): untouched, ready.
    let mut silent = shot();
    apply_to_shot(&mut silent, true, true, false, None);
    assert_eq!(silent.build_payload(false).unwrap(), before);
    assert_eq!(unknown.build_payload(false).unwrap(), before);
    // Pureplay: untouched.
    let mut pureplay = shot();
    apply_to_shot(&mut pureplay, true, true, true, Some(&state));
    assert_eq!(pureplay.build_payload(false).unwrap(), before);
    assert!(!before.contains("LaunchMonitorBallDetected"));
}

/// A shot carries the real mapped ready state, taken from just before the
/// shot (not processing), so a normal shot from a ready unit says true.
#[test]
fn a_shot_carries_the_real_ready_state_from_before_the_shot() {
    let sent = |wait: Option<BallWait>, include: bool| {
        let mut message = shot();
        apply_to_shot(&mut message, true, include, false, wait.as_ref());
        keys(&message.build_payload(false).unwrap())
    };
    // Ready and locked, both modes.
    let locked = wait(true, false, BallState::Locked);
    let both = sent(Some(locked), true);
    assert_eq!(
        (
            &both["LaunchMonitorIsReady"],
            &both["LaunchMonitorBallDetected"]
        ),
        (&true.into(), &true.into())
    );
    let only = sent(Some(locked), false);
    assert_eq!(only["LaunchMonitorIsReady"], true);
    assert!(only.get("LaunchMonitorBallDetected").is_none());
    // Ready, ball not locked.
    let found = sent(Some(wait(true, false, BallState::Found)), true);
    assert_eq!(
        (
            found["LaunchMonitorIsReady"].as_bool(),
            found["LaunchMonitorBallDetected"].as_bool()
        ),
        (Some(true), Some(false))
    );
    // The unit was not ready before the shot: says false, in both modes.
    for include in [true, false] {
        assert_eq!(
            sent(Some(wait(false, false, BallState::Missing)), include)["LaunchMonitorIsReady"],
            false
        );
    }
    // No readiness reported: true as always.
    assert_eq!(sent(None, true)["LaunchMonitorIsReady"], true);
}

/// The context hands the shot the state from before processing began.
#[test]
fn the_shot_readiness_ignores_the_processing_state() {
    let ctx = UiState::new(AppSettings::default());
    let _ = ctx;
    let dir = crate::testdirs::TempDirGuard::new("shot-readiness");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = crate::state::SharedContext::new_in_dir(dir.path().to_path_buf(), tx);
    assert!(ctx.shot_readiness().is_none(), "no driver reports yet");
    ctx.set_ball_wait(wait(true, false, BallState::Locked));
    ctx.set_ball_wait(wait(true, true, BallState::Locked));
    let before = ctx.shot_readiness().expect("reported");
    assert!(before.waiting(), "the unit was ready when it fired");
    let mut message = shot();
    apply_to_shot(&mut message, true, true, false, Some(&before));
    assert_eq!(
        keys(&message.build_payload(false).unwrap())["LaunchMonitorIsReady"],
        true
    );
}

#[test]
fn the_pretend_squaregolf_keepalive_carries_the_real_values() {
    let state = wait(true, false, BallState::Missing);
    let mut input = inputs(&state, false);
    input.pretend_sgo = true;
    let message = plan(&input).unwrap();
    let options = keys(&message.json);
    assert_eq!(options["LaunchMonitorIsReady"], true);
    assert_eq!(options["LaunchMonitorBallDetected"], false);
    assert!(message.json.contains("\"DeviceID\":\"SquareGolf\""));
    // Tournament Mode pauses the made-up format, status included.
    input.tournament = true;
    assert!(plan(&input).is_none());
    // Not ready is never hard-coded to true.
    let idle = wait(false, false, BallState::Unknown);
    let mut input = inputs(&idle, false);
    input.pretend_sgo = true;
    assert_eq!(
        keys(&plan(&input).unwrap().json)["LaunchMonitorIsReady"],
        false
    );
}

#[test]
fn identical_status_is_never_repeated_and_changes_are_throttled() {
    let t0 = Instant::now();
    let mut state = StatusState::default();
    let ready = (true, Some(false));
    let ball = (true, Some(true));
    assert!(state.due(1, ready, t0));
    state.sent(1, ready, t0);
    // The same state: never, however long it has been.
    assert!(!state.due(1, ready, t0 + Duration::from_secs(60)));
    // A change inside the gap waits, after it goes.
    assert!(!state.due(1, ball, t0 + Duration::from_millis(100)));
    assert!(state.due(1, ball, t0 + MIN_GAP));
    state.sent(1, ball, t0 + MIN_GAP);
    // A new connection gets the current state at once.
    assert!(state.due(2, ball, t0 + MIN_GAP + Duration::from_millis(1)));
    state.reset();
    assert!(state.due(2, ball, t0));
}

/// Changes during the gap coalesce: only the latest state goes out.
#[test]
fn pending_changes_coalesce_into_the_latest() {
    let t0 = Instant::now();
    let mut state = StatusState::default();
    state.sent(1, (true, Some(false)), t0);
    // Flips inside the gap: each tick reads the current state.
    let at = t0 + Duration::from_millis(100);
    assert!(!state.due(1, (true, Some(true)), at));
    // The state went back to what was sent: nothing is owed.
    assert!(!state.due(
        1,
        (true, Some(false)),
        t0 + MIN_GAP + Duration::from_secs(1)
    ));
    // The latest differing state goes after the gap, once.
    assert!(state.due(1, (false, Some(false)), t0 + MIN_GAP));
}

#[test]
fn no_status_between_a_shot_and_its_answer_or_just_after() {
    let t0 = Instant::now();
    let mut gate = ShotGate::default();
    assert!(gate.open(t0), "no shot yet");
    gate.shot_sent(t0);
    assert!(
        !gate.open(t0 + Duration::from_secs(1)),
        "waiting for the answer"
    );
    gate.answered(t0 + Duration::from_secs(2));
    assert!(
        !gate.open(t0 + Duration::from_millis(2100)),
        "inside the gap"
    );
    assert!(gate.open(t0 + Duration::from_secs(2) + AFTER_RESPONSE_GAP));
    // A shot nobody answers stops blocking after the patience.
    let mut gate = ShotGate::default();
    gate.shot_sent(t0);
    assert!(!gate.open(t0 + Duration::from_secs(4)));
    assert!(gate.open(t0 + Duration::from_secs(6)));
    // The time since the shot, for the 202 log line.
    assert_eq!(
        gate.since_shot(t0 + Duration::from_secs(3)),
        Some(Duration::from_secs(3))
    );
    // In flight, in send order: a status's answer answers the status, the
    // shot's answer acks — a status 200 never stands in for the shot's.
    let mut gate = ShotGate::default();
    gate.status_sent(t0);
    gate.shot_sent(t0 + Duration::from_millis(10));
    assert_eq!(gate.in_flight(), 2);
    assert!(!gate.open(t0 + Duration::from_millis(20)), "a shot waits");
    assert_eq!(
        gate.answered(t0 + Duration::from_millis(30)),
        Some(InFlight::Status),
        "the first answer answers the first message"
    );
    assert!(
        !gate.open(t0 + Duration::from_millis(40)),
        "the shot still waits"
    );
    assert_eq!(
        gate.answered(t0 + Duration::from_millis(50)),
        Some(InFlight::Shot),
        "then the shot's own answer acks"
    );
    assert_eq!(gate.in_flight(), 0);
    // A lost status reply drops out of the line after its patience, so the
    // shot's answer still finds the shot.
    let mut gate = ShotGate::default();
    gate.status_sent(t0);
    gate.shot_sent(t0 + Duration::from_millis(100));
    assert_eq!(
        gate.answered(t0 + Duration::from_secs(3)),
        Some(InFlight::Shot),
        "a status older than a second is lost, the shot is not"
    );
    // An empty line answers nothing.
    let mut gate = ShotGate::default();
    assert_eq!(gate.answered(t0), None);
}

#[test]
fn the_keepalive_repeats_the_current_state_after_five_seconds() {
    let t0 = Instant::now();
    let mut state = StatusState::default();
    assert!(!state.keepalive_due(1, t0), "nothing sent yet");
    state.sent(1, (true, Some(false)), t0);
    assert!(!state.keepalive_due(1, t0 + Duration::from_secs(4)));
    assert!(state.keepalive_due(1, t0 + KEEPALIVE));
    // A new connection's first message is `due`'s job, not the keep-alive's.
    assert!(!state.keepalive_due(2, t0 + KEEPALIVE));
    // And a send resets the clock.
    state.sent(1, (true, Some(false)), t0 + KEEPALIVE);
    assert!(!state.keepalive_due(1, t0 + KEEPALIVE + Duration::from_secs(4)));
    assert!(state.keepalive_due(1, t0 + 2 * KEEPALIVE));
}

#[test]
fn the_status_message_without_a_ball_key_has_the_plain_shape() {
    let json = crate::open_connect::protocol::build_status_message(0, true, None).unwrap();
    assert_eq!(
        json,
        r#"{"DeviceID":"GSPRO-MLM2PRO","Units":"Yards","ShotNumber":0,"APIversion":"1","ShotDataOptions":{"ContainsBallData":false,"ContainsClubData":false,"LaunchMonitorIsReady":true,"IsHeartBeat":true}}"#
    );
}

#[test]
fn gate_reset_forgets_everything_in_flight() {
    let t0 = Instant::now();
    let mut gate = ShotGate::default();
    gate.shot_sent(t0);
    gate.status_sent(t0);
    gate.reset();
    assert_eq!(gate.in_flight(), 0);
    assert!(gate.open(t0));
    assert_eq!(gate.since_shot(t0), None);
}

/// Anti-flicker: a changed state is sent only once it has held, a brief
/// flip never goes out, and the last state arrives from a later tick even
/// when nothing else happens.
#[test]
fn a_changed_state_is_sent_only_after_it_has_held_and_the_last_one_arrives() {
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    let mut state = StatusState::default();
    let off = (false, None);
    let on = (true, None);
    // A new connection always gets the current state at once.
    assert!(state.held(1, off, t0));
    state.sent(1, off, t0);
    // A brief flip to ready and back: never due.
    assert!(!state.held(1, on, t0 + ms(250)));
    assert!(state.held(1, off, t0 + ms(400)), "back to what was sent");
    assert!(!state.due(1, off, t0 + ms(400)));
    // A change that holds: pending first, delivered by the first tick
    // after HOLD without any other event.
    assert!(!state.held(1, on, t0 + ms(1000)));
    assert!(!state.held(1, on, t0 + ms(1250)));
    assert!(state.held(1, on, t0 + ms(1000) + HOLD));
    assert!(state.due(1, on, t0 + ms(1000) + HOLD));
    state.sent(1, on, t0 + ms(1500));
    // A change then another: the clock restarts for the latest state.
    assert!(!state.held(1, off, t0 + ms(2000)));
    assert!(!state.held(1, (true, Some(true)), t0 + ms(2400)));
    assert!(!state.held(1, (true, Some(true)), t0 + ms(2800)));
    assert!(state.held(1, (true, Some(true)), t0 + ms(2900)));
    // A new connection is not held back.
    assert!(state.held(2, off, t0 + ms(3000)));
}

/// The ball rules reach the status message itself: setting off, no ball is
/// not ready; setting on, ready stays and the flag follows the lock.
#[test]
fn the_status_plan_follows_the_ball_rules() {
    let plan_for = |include: bool, ball: BallState| {
        let w = wait(true, false, ball);
        let mut i = inputs(&w, false);
        i.include_ball_detected = include;
        plan(&i).map(|m| m.fields)
    };
    assert_eq!(plan_for(false, BallState::Missing), Some((false, None)));
    assert_eq!(plan_for(false, BallState::Found), Some((false, None)));
    assert_eq!(plan_for(false, BallState::Locked), Some((true, None)));
    assert_eq!(plan_for(false, BallState::Unknown), Some((true, None)));
    assert_eq!(
        plan_for(true, BallState::Missing),
        Some((true, Some(false)))
    );
    assert_eq!(plan_for(true, BallState::Locked), Some((true, Some(true))));
    assert_eq!(plan_for(true, BallState::Unknown), Some((true, None)));
}

/// A shot is never held by the debounce and keeps its payload: ready from
/// before the shot, even when the ball view says missing as the ball leaves.
#[test]
fn a_shot_is_unaffected_by_the_ball_rules() {
    let mut msg = shot();
    apply_to_shot(
        &mut msg,
        true,
        false,
        false,
        Some(&wait(true, false, BallState::Missing)),
    );
    let options = msg.shot_data_options.as_ref().unwrap();
    assert!(options.launch_monitor_is_ready);
    assert_eq!(options.launch_monitor_ball_detected, None);
}

/// A state that flips faster than HOLD never sends a change, yet the
/// keep-alive still goes out on time, carrying the LAST SENT state.
#[test]
fn the_keepalive_survives_a_state_that_keeps_flipping() {
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    let mut state = StatusState::default();
    let off = (false, None);
    let on = (true, None);
    assert!(state.held(1, off, t0));
    state.sent(1, off, t0);
    let mut now = t0;
    let mut flip = on;
    // Flip every 250 ms for six seconds: nothing is ever held.
    while now < t0 + KEEPALIVE + ms(1000) {
        now += ms(250);
        if flip == on {
            assert!(!state.held(1, flip, now), "a flipping change never holds");
        } else {
            // Back to the sent state: nothing to send, the pending is gone.
            assert!(state.held(1, flip, now));
            assert!(!state.due(1, flip, now));
        }
        if state.keepalive_due(1, now) {
            // The keep-alive carries the settled state, not the flipping one.
            assert_eq!(state.last_sent(1), Some(off));
            state.keepalive_sent(1, now);
            assert!(!state.keepalive_due(1, now));
            assert!(now - t0 >= KEEPALIVE && now - t0 < KEEPALIVE + ms(250));
            break;
        }
        flip = if flip == on { off } else { on };
    }
    assert!(now - t0 >= KEEPALIVE, "the keep-alive went out");
    // The pending change survived the keep-alive: it still needs its hold.
    let start = now;
    assert!(!state.held(1, on, start));
    assert!(!state.held(1, on, start + ms(250)));
    assert!(state.held(1, on, start + HOLD));
}
