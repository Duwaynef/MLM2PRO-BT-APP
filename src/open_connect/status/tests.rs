use super::*;
use crate::launch_monitor::BallState;
use crate::open_connect::protocol::{BallData, OpenConnectApiMessage};
use crate::settings::{AppSettings, Simulator};
use crate::state::UiState;

fn wait(armed: bool, processing: bool, ball: BallState) -> BallWait {
    BallWait { armed, processing, ball, spot: None }
}

fn inputs<'a>(wait: &'a BallWait, pureplay: bool) -> StatusInputs<'a> {
    StatusInputs {
        open_api_status: true,
        include_ball_detected: true,
        pretend_sgo: false,
        tournament: false,
        pureplay,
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
            None => assert!(options.get("LaunchMonitorBallDetected").is_none(), "{state:?}"),
        }
        let value: serde_json::Value = serde_json::from_str(&message.json).unwrap();
        assert!(value.get("BallData").is_none() && value.get("ClubData").is_none());
    }
}

#[test]
fn ready_only_never_sends_the_ball_key() {
    for ball in [BallState::Unknown, BallState::Missing, BallState::Found, BallState::Locked] {
        let state = wait(true, false, ball);
        let mut input = inputs(&state, false);
        input.include_ball_detected = false;
        let message = plan(&input).unwrap();
        assert!(!message.json.contains("LaunchMonitorBallDetected"), "{message:?}");
        let mut shot = shot();
        apply_to_shot(&mut shot, true, false, false, &state);
        assert!(!shot.build_payload(false).unwrap().contains("LaunchMonitorBallDetected"));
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
    apply_to_shot(&mut changed, false, true, false, &state);
    assert_eq!(changed.build_payload(false).unwrap(), before);
    // On, with no ball state known: still identical.
    let mut unknown = shot();
    apply_to_shot(&mut unknown, true, true, false, &wait(true, false, BallState::Unknown));
    assert_eq!(unknown.build_payload(false).unwrap(), before);
    // Pureplay: untouched.
    let mut pureplay = shot();
    apply_to_shot(&mut pureplay, true, true, true, &state);
    assert_eq!(pureplay.build_payload(false).unwrap(), before);
    assert!(!before.contains("LaunchMonitorBallDetected"));
}

#[test]
fn a_shot_carries_the_ball_state_and_stays_ready() {
    let mut message = shot();
    apply_to_shot(&mut message, true, true, false, &wait(true, false, BallState::Locked));
    let options = keys(&message.build_payload(false).unwrap());
    assert_eq!(options["LaunchMonitorBallDetected"], true);
    // A measured shot is never marked not ready.
    assert_eq!(options["LaunchMonitorIsReady"], true);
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
    assert_eq!(keys(&plan(&input).unwrap().json)["LaunchMonitorIsReady"], false);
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
    assert!(!state.due(1, (true, Some(false)), t0 + MIN_GAP + Duration::from_secs(1)));
    // The latest differing state goes after the gap, once.
    assert!(state.due(1, (false, Some(false)), t0 + MIN_GAP));
}

#[test]
fn no_status_between_a_shot_and_its_answer_or_just_after() {
    let t0 = Instant::now();
    let mut gate = ShotGate::default();
    assert!(gate.open(t0), "no shot yet");
    gate.shot_sent(t0);
    assert!(!gate.open(t0 + Duration::from_secs(1)), "waiting for the answer");
    gate.answered(t0 + Duration::from_secs(2));
    assert!(!gate.open(t0 + Duration::from_millis(2100)), "inside the gap");
    assert!(gate.open(t0 + Duration::from_secs(2) + AFTER_RESPONSE_GAP));
    // A shot nobody answers stops blocking after the patience.
    let mut gate = ShotGate::default();
    gate.shot_sent(t0);
    assert!(!gate.open(t0 + Duration::from_secs(4)));
    assert!(gate.open(t0 + Duration::from_secs(6)));
    // The time since the shot, for the 202 log line.
    assert_eq!(gate.since_shot(t0 + Duration::from_secs(3)), Some(Duration::from_secs(3)));
}

#[test]
fn the_status_message_without_a_ball_key_has_the_plain_shape() {
    let json = crate::open_connect::protocol::build_status_message(0, true, None).unwrap();
    assert_eq!(
        json,
        r#"{"DeviceID":"GSPRO-MLM2PRO","Units":"Yards","ShotNumber":0,"APIversion":"1","ShotDataOptions":{"ContainsBallData":false,"ContainsClubData":false,"LaunchMonitorIsReady":true,"IsHeartBeat":true}}"#
    );
}
