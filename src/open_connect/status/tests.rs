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
        policy: StatusPolicy::Setting,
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
    apply_to_shot(&mut silent, true, true, StatusPolicy::Setting, false, None);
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
        apply_to_shot(
            &mut shot,
            true,
            false,
            StatusPolicy::Setting,
            false,
            Some(&state),
        );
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
    apply_to_shot(
        &mut changed,
        false,
        true,
        StatusPolicy::Setting,
        false,
        Some(&state),
    );
    assert_eq!(changed.build_payload(false).unwrap(), before);
    // On, with no ball state known: still identical.
    let mut unknown = shot();
    apply_to_shot(
        &mut unknown,
        true,
        true,
        StatusPolicy::Setting,
        false,
        Some(&wait(true, false, BallState::Unknown)),
    );
    // A driver that cannot report readiness (FW 4.x): untouched, ready.
    let mut silent = shot();
    apply_to_shot(&mut silent, true, true, StatusPolicy::Setting, false, None);
    assert_eq!(silent.build_payload(false).unwrap(), before);
    assert_eq!(unknown.build_payload(false).unwrap(), before);
    // Pureplay: untouched.
    let mut pureplay = shot();
    apply_to_shot(
        &mut pureplay,
        true,
        true,
        StatusPolicy::Setting,
        true,
        Some(&state),
    );
    assert_eq!(pureplay.build_payload(false).unwrap(), before);
    assert!(!before.contains("LaunchMonitorBallDetected"));
}

/// A shot carries the real mapped ready state, taken from just before the
/// shot (not processing), so a normal shot from a ready unit says true.
#[test]
fn a_shot_carries_the_real_ready_state_from_before_the_shot() {
    let sent = |wait: Option<BallWait>, include: bool| {
        let mut message = shot();
        apply_to_shot(
            &mut message,
            true,
            include,
            StatusPolicy::Setting,
            false,
            wait.as_ref(),
        );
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
    apply_to_shot(
        &mut message,
        true,
        true,
        StatusPolicy::Setting,
        false,
        Some(&before),
    );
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
    let json = crate::open_connect::protocol::build_status_message(0, true, None, true).unwrap();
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
        StatusPolicy::Setting,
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

// ---- per-simulator status policy ----

use crate::open_connect::discovery::FoundSimulator;

const MS: fn(u64) -> Duration = Duration::from_millis;
const OFF: (bool, Option<bool>) = (false, Some(false));

/// One tick of the client with injected time; returns the packet and commits it.
fn tick(
    state: &mut StatusState,
    policy: StatusPolicy,
    target: (bool, Option<bool>),
    gate_open: bool,
    now: Instant,
) -> Option<Packet> {
    let p = decide(state, policy, 1, target, gate_open, gate_open, now)?;
    commit(state, &p, 1, now);
    Some(p)
}

fn json_of(p: &Packet) -> serde_json::Value {
    keys(&json_for(p.fields, false, p.heartbeat).unwrap())
}

#[test]
fn the_policy_follows_the_connected_simulator() {
    use crate::settings::Simulator as Chosen;
    use FoundSimulator::*;
    let p = |s, pretend| StatusPolicy::for_simulator(Chosen::Auto, s, pretend);
    assert_eq!(p(Some(GsPro), false), StatusPolicy::GsPro);
    assert_eq!(p(Some(MuniGolf), false), StatusPolicy::Staged);
    assert_eq!(p(Some(MaxBogey), false), StatusPolicy::Staged);
    assert_eq!(p(Some(InfiniteTees), false), StatusPolicy::Setting);
    assert_eq!(p(Some(Generic), false), StatusPolicy::Setting);
    assert_eq!(p(None, false), StatusPolicy::Setting);
    // The made-up SquareGolf shape keeps today's behaviour.
    assert_eq!(p(Some(MuniGolf), true), StatusPolicy::Setting);
}

#[test]
fn staged_rising_edge_sends_two_packets_in_order_with_exact_flags() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let policy = StatusPolicy::Staged;
    // First state on a connection: not ready.
    let p = tick(&mut st, policy, OFF, true, t0).unwrap();
    assert_eq!(p.kind, PacketKind::Change);
    let j = json_of(&p);
    assert_eq!(j["LaunchMonitorIsReady"], false);
    assert_eq!(j["LaunchMonitorBallDetected"], false);
    assert_eq!(j["IsHeartBeat"], false);
    // Rising edge: held first (no packet), then packet one.
    let t1 = t0 + MS(1000);
    assert!(tick(&mut st, policy, STAGED_READY, true, t1).is_none());
    let t2 = t1 + HOLD;
    let first = tick(&mut st, policy, STAGED_READY, true, t2).unwrap();
    let j = json_of(&first);
    assert_eq!(first.kind, PacketKind::FirstOfPair);
    assert_eq!(j["LaunchMonitorIsReady"], true);
    assert_eq!(j["LaunchMonitorBallDetected"], false);
    assert_eq!(j["IsHeartBeat"], false);
    // Not before 100 ms, regardless of MIN_GAP (500 ms).
    assert!(tick(&mut st, policy, STAGED_READY, true, t2 + MS(99)).is_none());
    let second = tick(&mut st, policy, STAGED_READY, true, t2 + STAGE_GAP).unwrap();
    let j = json_of(&second);
    assert_eq!(second.kind, PacketKind::Second);
    assert_eq!(j["LaunchMonitorIsReady"], true);
    assert_eq!(j["LaunchMonitorBallDetected"], true);
    assert_eq!(j["IsHeartBeat"], false);
    // Nothing more owed; settled state repeats only as a heartbeat.
    assert!(tick(&mut st, policy, STAGED_READY, true, t2 + MS(400)).is_none());
    let ka = tick(
        &mut st,
        policy,
        STAGED_READY,
        true,
        t2 + STAGE_GAP + KEEPALIVE,
    )
    .unwrap();
    let j = json_of(&ka);
    assert_eq!(ka.kind, PacketKind::Keepalive);
    assert_eq!(j["LaunchMonitorIsReady"], true);
    assert_eq!(j["LaunchMonitorBallDetected"], true);
    assert_eq!(j["IsHeartBeat"], true);
}

#[test]
fn staged_second_packet_is_cancelled_when_the_state_drops() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let policy = StatusPolicy::Staged;
    tick(&mut st, policy, OFF, true, t0).unwrap();
    let t1 = t0 + MS(1000);
    tick(&mut st, policy, STAGED_READY, true, t1);
    let t2 = t1 + HOLD;
    assert_eq!(
        tick(&mut st, policy, STAGED_READY, true, t2).unwrap().kind,
        PacketKind::FirstOfPair
    );
    // Dropped before the 100 ms: no second packet; the fall follows its own
    // hold and gap, as one packet ready:false, ball:false.
    assert!(tick(&mut st, policy, OFF, true, t2 + MS(100)).is_none());
    assert!(tick(&mut st, policy, OFF, true, t2 + MS(300)).is_none());
    let fall = tick(&mut st, policy, OFF, true, t2 + MS(100) + HOLD).unwrap();
    let j = json_of(&fall);
    assert_eq!(fall.kind, PacketKind::Change);
    assert_eq!(j["LaunchMonitorIsReady"], false);
    assert_eq!(j["LaunchMonitorBallDetected"], false);
    assert_eq!(j["IsHeartBeat"], false);
    // And the second one never appears afterwards.
    assert!(tick(&mut st, policy, OFF, true, t2 + MS(2000)).is_none());
}

#[test]
fn staged_falling_edge_is_one_packet() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let policy = StatusPolicy::Staged;
    tick(&mut st, policy, STAGED_READY, true, t0).unwrap(); // first of pair
    tick(&mut st, policy, STAGED_READY, true, t0 + STAGE_GAP).unwrap(); // second
    let t1 = t0 + MS(2000);
    assert!(tick(&mut st, policy, OFF, true, t1).is_none()); // hold
    let fall = tick(&mut st, policy, OFF, true, t1 + HOLD).unwrap();
    assert_eq!(fall.fields, OFF);
    assert!(!fall.heartbeat);
    assert!(tick(&mut st, policy, OFF, true, t1 + HOLD + MS(300)).is_none());
}

#[test]
fn staged_second_packet_respects_the_shot_gate() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let policy = StatusPolicy::Staged;
    tick(&mut st, policy, STAGED_READY, true, t0).unwrap();
    // Gate closed (a shot is in flight): it waits, and goes once open.
    assert!(tick(&mut st, policy, STAGED_READY, false, t0 + MS(150)).is_none());
    let second = tick(&mut st, policy, STAGED_READY, true, t0 + MS(700)).unwrap();
    assert_eq!(second.kind, PacketKind::Second);
}

#[test]
fn staged_keepalive_while_settling_repeats_the_last_sent_state_as_heartbeat() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let policy = StatusPolicy::Staged;
    tick(&mut st, policy, OFF, true, t0).unwrap();
    // A flipping target is never held; the keepalive still goes with the
    // last sent state and heartbeat true.
    let t = t0 + KEEPALIVE;
    assert!(tick(&mut st, policy, STAGED_READY, true, t - MS(10)).is_none());
    let ka = tick(&mut st, policy, STAGED_READY, true, t).unwrap();
    assert_eq!(ka.kind, PacketKind::Keepalive);
    assert_eq!(ka.fields, OFF);
    assert!(ka.heartbeat);
}

#[test]
fn gspro_changes_send_heartbeat_false_and_keepalives_true() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let policy = StatusPolicy::GsPro;
    let a = tick(&mut st, policy, (true, None), true, t0).unwrap();
    assert_eq!(a.kind, PacketKind::Change);
    assert_eq!(a.fields, (true, None));
    assert!(!a.heartbeat);
    assert_eq!(json_of(&a)["IsHeartBeat"], false);
    assert!(json_of(&a).get("LaunchMonitorBallDetected").is_none());
    // A rising edge is one packet, never a two-step.
    assert!(tick(&mut st, policy, (false, None), true, t0 + MS(1000)).is_none());
    let b = tick(&mut st, policy, (false, None), true, t0 + MS(1000) + HOLD).unwrap();
    assert!(!b.heartbeat);
    let t = t0 + MS(2000);
    assert!(tick(&mut st, policy, (true, None), true, t).is_none());
    let c = tick(&mut st, policy, (true, None), true, t + HOLD).unwrap();
    assert_eq!(c.kind, PacketKind::Change);
    assert!(!st.second_owed());
    assert!(tick(&mut st, policy, (true, None), true, t + HOLD + MS(300)).is_none());
    let ka = tick(&mut st, policy, (true, None), true, t + HOLD + KEEPALIVE).unwrap();
    assert_eq!(ka.kind, PacketKind::Keepalive);
    assert_eq!(ka.fields, (true, None));
    assert!(ka.heartbeat);
}

#[test]
fn the_setting_policy_keeps_the_heartbeat_true() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let a = tick(&mut st, StatusPolicy::Setting, (true, None), true, t0).unwrap();
    assert!(a.heartbeat);
    assert_eq!(json_of(&a)["IsHeartBeat"], true);
}

#[test]
fn the_plan_for_staged_ignores_the_setting_and_always_has_the_ball_key() {
    // FW 6: ready needs a locked ball; ball flag = ready, both ways.
    for include in [false, true] {
        for (w, expect) in [
            (wait(true, false, BallState::Locked), (true, Some(true))),
            (wait(true, false, BallState::Found), (false, Some(false))),
            (wait(true, false, BallState::Missing), (false, Some(false))),
            (wait(false, false, BallState::Locked), (false, Some(false))),
            // FW 4.x: no ball state, armed is ready.
            (wait(true, false, BallState::Unknown), (true, Some(true))),
            (wait(false, false, BallState::Unknown), (false, Some(false))),
        ] {
            let mut i = inputs(&w, false);
            i.policy = StatusPolicy::Staged;
            i.include_ball_detected = include;
            assert_eq!(plan(&i).unwrap().fields, expect, "include={include}");
        }
    }
}

#[test]
fn gspro_ignores_the_setting_both_ways_and_others_follow_it() {
    let locked = wait(true, false, BallState::Locked);
    let found = wait(true, false, BallState::Found);
    let fields = |policy, include, w: &BallWait| {
        let mut i = inputs(w, false);
        i.policy = policy;
        i.include_ball_detected = include;
        plan(&i).unwrap().fields
    };
    for include in [false, true] {
        assert_eq!(fields(StatusPolicy::GsPro, include, &locked), (true, None));
        assert_eq!(fields(StatusPolicy::GsPro, include, &found), (false, None));
        let unknown = wait(true, false, BallState::Unknown);
        assert_eq!(fields(StatusPolicy::GsPro, include, &unknown), (true, None));
    }
    assert_eq!(
        fields(StatusPolicy::Setting, true, &found),
        (true, Some(false))
    );
    assert_eq!(fields(StatusPolicy::Setting, false, &found), (false, None));
    // The plan's default message carries heartbeat true; `decide` sets it.
    let mut i = inputs(&locked, false);
    i.policy = StatusPolicy::GsPro;
    assert_eq!(keys(&plan(&i).unwrap().json)["IsHeartBeat"], true);
}

#[test]
fn shots_are_unaffected_by_staging_and_gspro_drops_the_ball_key() {
    let w = wait(true, false, BallState::Locked);
    let payload = |policy, include| {
        let mut m = shot();
        apply_to_shot(&mut m, true, include, policy, false, Some(&w));
        m.build_payload(false).unwrap()
    };
    // Staged shots follow the setting exactly as before.
    assert_eq!(
        payload(StatusPolicy::Staged, true),
        payload(StatusPolicy::Setting, true)
    );
    assert_eq!(
        payload(StatusPolicy::Staged, false),
        payload(StatusPolicy::Setting, false)
    );
    assert!(payload(StatusPolicy::Setting, true).contains("LaunchMonitorBallDetected"));
    // GSPro ignores the setting.
    assert_eq!(
        payload(StatusPolicy::GsPro, true),
        payload(StatusPolicy::Setting, false)
    );
}

#[test]
fn the_chosen_simulator_wins_over_the_detected_kind_except_for_auto() {
    use crate::settings::Simulator as C;
    use FoundSimulator::*;
    let f = StatusPolicy::for_simulator;
    // A listener the discovery could not name still gets the chosen policy.
    assert_eq!(f(C::MaxBogey, Some(Generic), false), StatusPolicy::Staged);
    assert_eq!(f(C::MuniGolf, None, false), StatusPolicy::Staged);
    assert_eq!(f(C::GsPro, Some(Generic), false), StatusPolicy::GsPro);
    // The choice wins over a different detected kind.
    assert_eq!(
        f(C::InfiniteTees, Some(MaxBogey), false),
        StatusPolicy::Setting
    );
    assert_eq!(f(C::GsPro, Some(MuniGolf), false), StatusPolicy::GsPro);
    // Auto follows the detected kind.
    assert_eq!(f(C::Auto, Some(MaxBogey), false), StatusPolicy::Staged);
    assert_eq!(f(C::Auto, Some(Generic), false), StatusPolicy::Setting);
    // Pretend-SquareGolf keeps the setting whatever is chosen.
    assert_eq!(f(C::MaxBogey, Some(MaxBogey), true), StatusPolicy::Setting);
}

#[test]
fn a_status_reply_does_not_delay_the_second_packet_but_a_shot_does() {
    let t0 = Instant::now();
    let mut gate = ShotGate::default();
    // Packet one is in line; its 200 comes back at t0+10.
    gate.status_sent(t0);
    assert_eq!(gate.answered(t0 + MS(10)), Some(InFlight::Status));
    // The plain gate waits out the after-response gap, the second does not.
    assert!(!gate.open(t0 + MS(100)));
    assert!(gate.open_for_second(t0 + MS(100)));
    // A shot in flight blocks both; its answer's gap blocks both.
    gate.shot_sent(t0 + MS(200));
    assert!(!gate.open_for_second(t0 + MS(250)));
    assert_eq!(gate.answered(t0 + MS(300)), Some(InFlight::Shot));
    assert!(!gate.open_for_second(t0 + MS(400)));
    assert!(gate.open_for_second(t0 + MS(800)));
}

#[test]
fn the_second_packet_goes_on_the_100ms_mark_with_a_closed_plain_gate() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let policy = StatusPolicy::Staged;
    let first = decide(&mut st, policy, 1, STAGED_READY, true, true, t0).unwrap();
    commit(&mut st, &first, 1, t0);
    assert!(st.second_owed());
    // The plain gate is shut by the status reply's gap; the second ignores it.
    assert!(decide(&mut st, policy, 1, STAGED_READY, false, true, t0 + MS(99)).is_none());
    let second = decide(&mut st, policy, 1, STAGED_READY, false, true, t0 + MS(100)).unwrap();
    assert_eq!(second.kind, PacketKind::Second);
    // A shot gate that is really closed holds it.
    let mut st = StatusState::default();
    let first = decide(&mut st, policy, 1, STAGED_READY, true, true, t0).unwrap();
    commit(&mut st, &first, 1, t0);
    assert!(decide(&mut st, policy, 1, STAGED_READY, false, false, t0 + MS(300)).is_none());
    assert!(st.second_owed(), "still owed once the gate opens");
}

#[test]
fn a_policy_switch_while_the_second_is_owed_clears_the_debt_and_sends_nothing() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let first = decide(
        &mut st,
        StatusPolicy::Staged,
        1,
        STAGED_READY,
        true,
        true,
        t0,
    )
    .unwrap();
    commit(&mut st, &first, 1, t0);
    assert!(st.second_owed());
    for policy in [StatusPolicy::Setting, StatusPolicy::GsPro] {
        let mut st2 = StatusState::default();
        commit(&mut st2, &first, 1, t0);
        assert!(st2.second_owed());
        // Same state, past the 100 ms mark: no second packet, debt gone.
        let p = decide(&mut st2, policy, 1, STAGED_READY, true, true, t0 + MS(150));
        assert!(p.is_none() || p.unwrap().kind != PacketKind::Second);
        assert!(!st2.second_owed(), "{policy:?} cleared the debt");
    }
    // Back to Staged later: nothing stale is owed.
    let mut st3 = StatusState::default();
    commit(&mut st3, &first, 1, t0);
    decide(
        &mut st3,
        StatusPolicy::Setting,
        1,
        STAGED_READY,
        true,
        true,
        t0 + MS(10),
    );
    let p = decide(
        &mut st3,
        StatusPolicy::Staged,
        1,
        STAGED_READY,
        true,
        true,
        t0 + MS(200),
    );
    assert!(p.is_none_or(|p| p.kind != PacketKind::Second));
}

#[test]
fn the_second_packet_is_dropped_across_a_new_connection() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let first = decide(
        &mut st,
        StatusPolicy::Staged,
        1,
        STAGED_READY,
        true,
        true,
        t0,
    )
    .unwrap();
    commit(&mut st, &first, 1, t0);
    // Generation 2: the debt is dropped, the new link gets a fresh first packet.
    let p = decide(
        &mut st,
        StatusPolicy::Staged,
        2,
        STAGED_READY,
        true,
        true,
        t0 + MS(150),
    )
    .unwrap();
    assert_eq!(p.kind, PacketKind::FirstOfPair);
    assert!(!st.second_owed() || st.second_step(2, STAGED_READY, t0 + MS(150)) != SecondStep::Send);
    // And a reset (disconnect) forgets it too.
    commit(&mut st, &p, 2, t0 + MS(150));
    assert!(st.second_owed());
    st.reset();
    assert!(!st.second_owed());
}

#[test]
fn a_failed_send_leaves_the_debt_for_a_retry() {
    let t0 = Instant::now();
    let mut st = StatusState::default();
    let first = decide(
        &mut st,
        StatusPolicy::Staged,
        1,
        STAGED_READY,
        true,
        true,
        t0,
    )
    .unwrap();
    commit(&mut st, &first, 1, t0);
    // The second is decided but its write fails: no commit. It is decided
    // again on the next tick, then committed once.
    let a = decide(
        &mut st,
        StatusPolicy::Staged,
        1,
        STAGED_READY,
        true,
        true,
        t0 + MS(100),
    )
    .unwrap();
    assert_eq!(a.kind, PacketKind::Second);
    assert!(st.second_owed());
    let b = decide(
        &mut st,
        StatusPolicy::Staged,
        1,
        STAGED_READY,
        true,
        true,
        t0 + MS(125),
    )
    .unwrap();
    assert_eq!(b, Packet { ..a });
    commit(&mut st, &b, 1, t0 + MS(125));
    assert!(!st.second_owed());
}
