//! OpenAPI scenarios: the app's REAL OpenConnect client against the
//! built-in GSPro-like tester, with a simulated launch-monitor state feed —
//! no hardware, no GUI.
//!
//! Each scenario drives a simulated unit (armed, processing, ball state,
//! shots) through the real backend: the real search, the real TCP session,
//! the real status messages and the real ack rules. What the tester received
//! and sent, and what its indicator showed over time, lands in a timeline
//! (JSON lines + readable text) in the output folder, backed up to
//! `research/tests/openapi-scenarios-<date>/<name>/`.
//!
//! The simulated unit poses as the MLM2PRO in a registry of its own, so the
//! backend never creates a real driver. Only one scenario runs at a time
//! ([`SCENARIO_LOCK`]); the tests hold it for their whole run.

use super::tester::{self, Tester};
use crate::launch_monitor::{
    ArmIntent, BallState, BallWait, LaunchMonitor, LaunchMonitorKind, MonitorCapabilities,
    MonitorCommand, MonitorDescriptor, MonitorEvent, MonitorFuture, MonitorLinkState,
    MonitorRegistry, MonitorServices, MonitorStatus, MonitorUiPanel, TransportKind,
};
use crate::settings::{AppSettings, Simulator};
use crate::state::{BackendCommand, SharedContext};
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

/// How long a single script step may take before the scenario fails.
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
/// The tester's GSPro-ready delay in scenarios: fast, but real.
const READY_DELAY: Duration = Duration::from_millis(300);

// ---------------------------------------------------------------------------
// The simulated launch monitor
// ---------------------------------------------------------------------------

/// What the simulated unit reports. The ball starts missing on a unit that
/// has a ball view; `ball: None` is a unit without one (FW 4.x): the ball
/// state stays Unknown and the ball key stays out of the messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScenarioState {
    pub connected: bool,
    pub armed: bool,
    pub processing: bool,
    pub ball: Option<BallState>,
}

impl Default for ScenarioState {
    fn default() -> Self {
        Self {
            connected: false,
            armed: false,
            processing: false,
            ball: Some(BallState::Missing),
        }
    }
}

/// The script's handle on the simulated unit. The monitor attaches the
/// publishing handles when the backend creates it; until then the state is
/// kept and nothing is reported.
#[derive(Clone)]
pub struct ScenarioControl {
    inner: std::sync::Arc<Mutex<ControlInner>>,
}

struct ControlInner {
    state: ScenarioState,
    ctx: Option<SharedContext>,
    event_tx: Option<UnboundedSender<MonitorEvent>>,
    next_shot: i32,
}

impl ScenarioControl {
    fn with_ball_view(has_ball_view: bool) -> Self {
        Self {
            inner: std::sync::Arc::new(Mutex::new(ControlInner {
                state: ScenarioState {
                    ball: if has_ball_view {
                        Some(BallState::Missing)
                    } else {
                        None
                    },
                    ..ScenarioState::default()
                },
                ctx: None,
                event_tx: None,
                next_shot: 0,
            })),
        }
    }

    /// The monitor hands its publishing handles over once.
    fn attach(&self, ctx: SharedContext, event_tx: UnboundedSender<MonitorEvent>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.ctx = Some(ctx);
        inner.event_tx = Some(event_tx);
    }

    pub fn state(&self) -> ScenarioState {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).state
    }

    fn set(&self, f: impl FnOnce(&mut ScenarioState)) {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut inner.state);
        }
        self.publish();
    }

    pub fn set_connected(&self, connected: bool) {
        self.set(|s| s.connected = connected);
    }

    /// The unit's own armed state changing — the 2008 before an auto re-arm,
    /// or the self re-arm after a shot.
    pub fn set_armed(&self, armed: bool) {
        self.set(|s| s.armed = armed);
    }

    pub fn set_processing(&self, processing: bool) {
        self.set(|s| s.processing = processing);
    }

    pub fn set_ball(&self, ball: BallState) {
        self.set(|s| s.ball = Some(ball));
    }

    /// A measured shot leaves as [`MonitorEvent::Shot`], exactly like a real
    /// driver's: the backend forwards it to the simulator.
    pub fn fire_shot(&self) -> i32 {
        let (event_tx, number) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.next_shot += 1;
            (inner.event_tx.clone(), inner.next_shot)
        };
        let Some(event_tx) = event_tx else {
            return -1;
        };
        let shot = crate::open_connect::protocol::OpenConnectApiMessage::new_shot(
            number,
            false,
            crate::open_connect::protocol::BallData {
                speed: 145.0,
                spin_axis: 1.0,
                total_spin: 2800.0,
                back_spin: 2790.0,
                side_spin: 60.0,
                hla: 0.8,
                vla: 12.5,
            },
            Some(crate::open_connect::protocol::ClubData::from_speed(112.0)),
            true,
        );
        let _ = event_tx.send(MonitorEvent::Shot(Box::new(shot)));
        number
    }

    /// The readiness to the backend and the status event to the UI — the
    /// ball wait first, so a status change finds it in place (the real
    /// drivers' order).
    fn publish(&self) {
        let (ctx, event_tx, state) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (inner.ctx.clone(), inner.event_tx.clone(), inner.state)
        };
        let (Some(ctx), Some(event_tx)) = (ctx, event_tx) else {
            return;
        };
        ctx.set_ball_wait(BallWait {
            armed: state.armed,
            processing: state.processing,
            ball: state.ball.unwrap_or(BallState::Unknown),
            spot: None,
        });
        let _ = event_tx.send(MonitorEvent::StatusChanged(MonitorStatus {
            link: if state.connected {
                MonitorLinkState::Connected
            } else {
                MonitorLinkState::Disconnected
            },
            armed: state.armed,
            text: "SCENARIO".to_string(),
            ready: state.connected && !state.processing,
            ..MonitorStatus::default()
        }));
    }
}

/// One scenario's control, for the monitor the backend creates. Tests run
/// one at a time ([`SCENARIO_LOCK`]), so a single slot is enough.
static CONTROL_SLOT: OnceLock<Mutex<Option<ScenarioControl>>> = OnceLock::new();

fn control_slot() -> &'static Mutex<Option<ScenarioControl>> {
    CONTROL_SLOT.get_or_init(|| Mutex::new(None))
}

/// The scenarios hold this for their whole run: the control slot is one.
/// A tokio mutex: the run holds it across await points by design.
pub static SCENARIO_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What the scenario monitor claims it can do: armable by the simulator,
/// takes the club, and nothing else.
static CAPS: MonitorCapabilities = MonitorCapabilities {
    transports: &[TransportKind::Wifi],
    wifi_provisioning: false,
    live_video: false,
    shot_video_download: false,
    shot_video_angles: 0,
    alignment: false,
    player_sync: true,
    remote_arm: true,
    ball_status: false,
};

#[derive(Debug, Default)]
pub struct ScenarioPanel;

impl MonitorUiPanel for ScenarioPanel {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mlm2Pro
    }
}

/// The simulated unit. It poses as the MLM2PRO in the scenario's own
/// registry, so the backend never creates a real driver.
#[derive(Clone)]
pub struct ScenarioMonitor {
    control: ScenarioControl,
}

impl ScenarioMonitor {
    fn new(services: MonitorServices, control: ScenarioControl) -> Self {
        control.attach(services.ctx, services.event_tx);
        Self { control }
    }

    fn status(&self) -> MonitorStatus {
        let state = self.control.state();
        MonitorStatus {
            link: if state.connected {
                MonitorLinkState::Connected
            } else {
                MonitorLinkState::Disconnected
            },
            armed: state.armed,
            text: "SCENARIO".to_string(),
            ready: state.connected && !state.processing,
            ..MonitorStatus::default()
        }
    }
}

impl LaunchMonitor for ScenarioMonitor {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mlm2Pro
    }

    fn capabilities(&self) -> &'static MonitorCapabilities {
        &CAPS
    }

    fn status(&self) -> MonitorStatus {
        self.status()
    }

    fn start_background_tasks(&self) {}

    fn connect(&self) -> MonitorFuture {
        self.control.set_connected(true);
        Box::pin(std::future::ready(()))
    }

    fn disconnect(&self) -> MonitorFuture {
        self.control.set_connected(false);
        Box::pin(std::future::ready(()))
    }

    fn arm(&self, _intent: ArmIntent) -> MonitorFuture {
        self.control.set_armed(true);
        Box::pin(std::future::ready(()))
    }

    fn disarm(&self) -> MonitorFuture {
        self.control.set_armed(false);
        Box::pin(std::future::ready(()))
    }

    fn resubscribe(&self) -> MonitorFuture {
        Box::pin(std::future::ready(()))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The scenario's registration entry: the same shape every product provides,
/// posing as the MLM2PRO so the default settings find it.
fn descriptor() -> MonitorDescriptor {
    MonitorDescriptor {
        kind: LaunchMonitorKind::Mlm2Pro,
        vendor: "Scenario",
        display_name: "OpenAPI Scenario Unit",
        short_name: "SCEN",
        capabilities: |_| &CAPS,
        create: |services| {
            let control = control_slot()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .expect("the scenario set its control before the backend started");
            std::sync::Arc::new(ScenarioMonitor::new(services, control))
        },
        ui_panel: || Box::new(ScenarioPanel),
    }
}

// ---------------------------------------------------------------------------
// The scenarios
// ---------------------------------------------------------------------------

/// One scenario: the tester's setup, the app settings it needs, the unit's
/// ball view, and the script that drives it.
pub struct Scenario {
    pub name: &'static str,
    pub description: &'static str,
    /// "Include ball detected": the ball key in the messages or not.
    pub include_ball_detected: bool,
    /// The unit can tell a ball state (FW 4.x cannot).
    pub has_ball_view: bool,
    pub reply_200_to_status: bool,
    pub gspro_ready_delay: Option<Duration>,
    /// The tester concatenates its replies ("{200}{201}" in one write):
    /// the app's framer must split them.
    pub concat_replies: bool,
    /// The indicator sequence the scenario must produce, ready and ball per
    /// step, in order. A leading "connected, not yet armed" grey may appear
    /// ahead of it (the first status tick racing the 201).
    pub expected_light: Vec<(Option<bool>, Option<bool>)>,
    pub run: for<'a> fn(&'a Script) -> ScriptFuture<'a>,
}

/// What a script gets: the app's context, the tester, the unit's controls.
pub struct Script {
    pub ctx: SharedContext,
    pub tester: tester::Shared,
    pub control: ScenarioControl,
}

/// A script's future: borrows the script for as long as it runs.
type ScriptFuture<'a> = futures::future::BoxFuture<'a, Result<Vec<String>, String>>;

impl Scenario {
    fn all() -> Vec<Scenario> {
        vec![
            Scenario {
                name: "fw6-normal",
                description: "FW 6: 201 arms, ready, ball found, locked, shot, \
                    processing, self re-arm, locked, shot — ends ready",
                include_ball_detected: true,
                has_ball_view: true,
                reply_200_to_status: true,
                gspro_ready_delay: Some(READY_DELAY),
                concat_replies: false,
                expected_light: vec![
                    (Some(true), Some(false)),
                    (Some(true), Some(true)),
                    (Some(false), Some(false)),
                    (Some(true), Some(false)),
                    (Some(true), Some(true)),
                    (Some(false), Some(false)),
                    (Some(true), Some(false)),
                ],
                run: |s| Box::pin(fw6_flow(s)),
            },
            Scenario {
                name: "fw4-normal",
                description: "FW 4: 201 arms, ready, shot, the 2008, auto re-arm; \
                    no ball state, the ball key stays out",
                include_ball_detected: true,
                has_ball_view: false,
                reply_200_to_status: true,
                gspro_ready_delay: Some(READY_DELAY),
                concat_replies: false,
                expected_light: vec![(Some(true), None), (Some(false), None), (Some(true), None)],
                run: |s| Box::pin(fw4_flow(s)),
            },
            Scenario {
                name: "square-normal",
                description: "Square Golf: 201 arms, ready, ball, shot, processing, \
                    back to ready — ends ready",
                include_ball_detected: true,
                has_ball_view: true,
                reply_200_to_status: true,
                gspro_ready_delay: Some(READY_DELAY),
                concat_replies: false,
                expected_light: vec![
                    (Some(true), Some(false)),
                    (Some(true), Some(true)),
                    (Some(false), Some(false)),
                    (Some(true), Some(false)),
                ],
                run: |s| Box::pin(square_flow(s)),
            },
            Scenario {
                name: "no-202",
                description: "The tester never sends the 202: the app must not depend \
                    on it — same flow as fw6-normal",
                include_ball_detected: true,
                has_ball_view: true,
                reply_200_to_status: true,
                gspro_ready_delay: None,
                concat_replies: false,
                expected_light: vec![
                    (Some(true), Some(false)),
                    (Some(true), Some(true)),
                    (Some(false), Some(false)),
                    (Some(true), Some(false)),
                    (Some(true), Some(true)),
                    (Some(false), Some(false)),
                    (Some(true), Some(false)),
                ],
                run: |s| Box::pin(no_202_flow(s)),
            },
            Scenario {
                name: "status-200-off",
                description: "The tester does not answer status messages: the status \
                    flow and the shot acks must not depend on the answer",
                include_ball_detected: true,
                has_ball_view: true,
                reply_200_to_status: false,
                gspro_ready_delay: Some(READY_DELAY),
                concat_replies: false,
                expected_light: vec![
                    (Some(true), Some(false)),
                    (Some(true), Some(true)),
                    (Some(false), Some(false)),
                    (Some(true), Some(false)),
                    (Some(true), Some(true)),
                    (Some(false), Some(false)),
                    (Some(true), Some(false)),
                ],
                run: |s| Box::pin(status_200_off_flow(s)),
            },
            Scenario {
                name: "ball-field-off",
                description: "\"Include ball detected\" off: the ball key stays out of \
                    every message, the light follows the readiness only",
                include_ball_detected: false,
                has_ball_view: true,
                reply_200_to_status: true,
                gspro_ready_delay: Some(READY_DELAY),
                concat_replies: false,
                expected_light: vec![
                    (Some(true), None),
                    (Some(false), None),
                    (Some(true), None),
                    (Some(false), None),
                    (Some(true), None),
                ],
                run: |s| Box::pin(ball_field_off_flow(s)),
            },
            Scenario {
                name: "gspro-concat",
                description: "GSPro concatenates its replies (\"{200}{201}\" in one \
                    read): the framer must split them and the flow must hold",
                include_ball_detected: true,
                has_ball_view: true,
                reply_200_to_status: true,
                gspro_ready_delay: Some(READY_DELAY),
                concat_replies: true,
                expected_light: vec![
                    (Some(true), Some(false)),
                    (Some(true), Some(true)),
                    (Some(false), Some(false)),
                    (Some(true), Some(false)),
                    (Some(true), Some(true)),
                    (Some(false), Some(false)),
                    (Some(true), Some(false)),
                ],
                run: |s| Box::pin(gspro_concat_flow(s)),
            },
        ]
    }
}

/// The names, for the CLI and the tests.
pub fn names() -> Vec<&'static str> {
    Scenario::all().iter().map(|s| s.name).collect()
}

fn find(name: &str) -> Result<Scenario, String> {
    Scenario::all()
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("unknown scenario {name:?}; known: {}", names().join(", ")))
}

// ---------------------------------------------------------------------------
// The scripts
// ---------------------------------------------------------------------------

async fn wait_for(desc: &str, mut cond: impl FnMut() -> bool) -> Result<(), String> {
    let deadline = Instant::now() + STEP_TIMEOUT;
    while !cond() {
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {desc}"));
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    Ok(())
}

fn light(tester: &tester::Shared) -> (Option<bool>, Option<bool>) {
    let state = tester::lock(tester);
    (state.last_ready, state.last_ball_detected)
}

fn timeline_len(tester: &tester::Shared) -> usize {
    tester::lock(tester).timeline.len()
}

/// Waits until a new timeline entry matching `pred` arrives; returns it.
async fn wait_timeline(
    tester: &tester::Shared,
    desc: &str,
    since: usize,
    pred: impl Fn(&tester::TimelineEntry) -> bool,
) -> Result<(), String> {
    wait_for(desc, || {
        let state = tester::lock(tester);
        state.timeline[since.min(state.timeline.len())..]
            .iter()
            .any(&pred)
    })
    .await
}

/// Waits for the GSPro pair from `since` on: the 202 "GSPro ready", then a
/// fresh 201. The pair lands a moment after the shot's 200; the 201 arms
/// again, so a script that disarms the unit after a shot must let it land
/// first.
async fn wait_ready_pair(script: &Script, since: usize) -> Result<(), String> {
    wait_for("the 202 \"GSPro ready\" and the fresh 201", || {
        let state = tester::lock(&script.tester);
        let mut seen_202 = false;
        for entry in state
            .timeline
            .get(since.min(state.timeline.len())..)
            .into_iter()
            .flatten()
        {
            if entry.direction == tester::Direction::Tx && entry.kind == tester::MsgKind::Ready {
                seen_202 = true;
            }
            if seen_202
                && entry.direction == tester::Direction::Tx
                && entry.kind == tester::MsgKind::PlayerInfo
            {
                return true;
            }
        }
        false
    })
    .await
}

/// The flow every GSPro-like scenario shares: the app connects at startup,
/// the tester's 201 arms the unit, and the script walks the unit through its
/// states and two shot cycles, ending ready. `ready_pair`: the tester sends
/// the 202 + fresh 201 after each shot's 200 (the no-202 scenario: never).
async fn gspro_flow(script: &Script, ready_pair: bool) -> Result<Vec<String>, String> {
    let mut steps = vec![];
    // The app connected itself at startup; the tester greeted with the 201.
    wait_for("the simulator to connect", || {
        matches!(
            tester::lock(&script.tester).status,
            tester::Status::Connected(_)
        )
    })
    .await?;
    steps.push("simulator connected; the tester's 201 greeted the app".into());

    // The simulated unit comes up.
    script.ctx.send(MonitorCommand::Connect);
    wait_for("the unit to report connected", || {
        script
            .ctx
            .monitor_status()
            .is_some_and(|s| s.link == MonitorLinkState::Connected)
    })
    .await?;
    steps.push("unit connected, disarmed".into());

    // The 201 arms it — the greeting may already have arrived.
    wait_for("the unit to be armed by the 201", || {
        script.control.state().armed
    })
    .await?;
    wait_for("the light to show ready, no ball", || {
        light(&script.tester) == (Some(true), Some(false))
    })
    .await?;
    steps.push("armed by the 201: light green, ball no".into());

    // Ball found: the mapping keeps it green, ball no (found is not locked).
    script.control.set_ball(BallState::Found);
    tokio::time::sleep(Duration::from_millis(700)).await;
    if light(&script.tester) != (Some(true), Some(false)) {
        return Err("ball found must keep the light green, ball no".into());
    }
    steps.push("ball found: still green, ball no (found is not locked)".into());

    // Locked: green, ball yes.
    script.control.set_ball(BallState::Locked);
    wait_for("the light to show ready, ball", || {
        light(&script.tester) == (Some(true), Some(true))
    })
    .await?;
    steps.push("ball locked: light green, ball yes".into());

    // The keep-alive: with no change, the current state goes out again
    // after five seconds, so a lost update self-heals.
    let before = timeline_len(&script.tester);
    tokio::time::sleep(Duration::from_millis(5600)).await;
    wait_timeline(&script.tester, "the keep-alive status", before, |e| {
        e.direction == tester::Direction::Rx
            && e.kind == tester::MsgKind::Status
            && e.ready == Some(true)
            && e.ball == Some(true)
    })
    .await?;
    steps.push("keep-alive: the current state repeated after 5 s".into());

    // Shot 1: out with the readiness from just before it.
    let since = timeline_len(&script.tester);
    let number = script.control.fire_shot();
    wait_timeline(&script.tester, "the shot to reach the tester", since, |e| {
        e.direction == tester::Direction::Rx
            && e.kind == tester::MsgKind::Shot
            && e.shot_number == Some(number)
    })
    .await?;
    steps.push(format!("shot {number} sent and acknowledged"));

    // GSPro's pair: the 202, then a fresh 201. It arms again, so a script
    // that changes the arm after a shot lets it land first.
    if ready_pair {
        wait_ready_pair(script, since).await?;
        steps.push("GSPro answered with 202 \"GSPro ready\" and a fresh 201".into());
    }

    // Processing: grey, once the shot's answer opened the gate.
    script.control.set_processing(true);
    wait_for("the light to go grey while processing", || {
        light(&script.tester) == (Some(false), Some(false))
    })
    .await?;
    steps.push("processing: light grey".into());

    // The unit re-arms itself and the ball is gone with the shot: green
    // again, no ball.
    script.control.set_ball(BallState::Missing);
    script.control.set_processing(false);
    wait_for("the light to return to green after the re-arm", || {
        light(&script.tester) == (Some(true), Some(false))
    })
    .await?;
    steps.push("self re-arm: light green, ball no".into());

    // Locked and a second shot, then processing and the re-arm again.
    script.control.set_ball(BallState::Locked);
    wait_for("the light to show ready, ball", || {
        light(&script.tester) == (Some(true), Some(true))
    })
    .await?;
    let since = timeline_len(&script.tester);
    let number = script.control.fire_shot();
    wait_timeline(
        &script.tester,
        "the second shot to reach the tester",
        since,
        |e| {
            e.direction == tester::Direction::Rx
                && e.kind == tester::MsgKind::Shot
                && e.shot_number == Some(number)
        },
    )
    .await?;
    steps.push(format!("shot {number} sent and acknowledged"));
    script.control.set_processing(true);
    wait_for("the light to go grey while processing", || {
        light(&script.tester) == (Some(false), Some(false))
    })
    .await?;
    script.control.set_ball(BallState::Missing);
    script.control.set_processing(false);
    wait_for("the light to return to green after the re-arm", || {
        light(&script.tester) == (Some(true), Some(false))
    })
    .await?;
    steps.push("second shot, processing, self re-arm: ends green".into());
    Ok(steps)
}

/// FW 6 walks the full flow.
async fn fw6_flow(script: &Script) -> Result<Vec<String>, String> {
    gspro_flow(script, true).await
}

async fn no_202_flow(script: &Script) -> Result<Vec<String>, String> {
    let mut steps = gspro_flow(script, false).await?;
    // The tester never sent a 202: confirm none is in the timeline.
    let state = tester::lock(&script.tester);
    if state
        .timeline
        .iter()
        .any(|e| e.kind == tester::MsgKind::Ready)
    {
        return Err("the no-202 tester must not send a 202".into());
    }
    steps.push("no 202 ever arrived; the flow did not depend on it".into());
    Ok(steps)
}

async fn status_200_off_flow(script: &Script) -> Result<Vec<String>, String> {
    let mut steps = gspro_flow(script, true).await?;
    // Only the shots were answered; every status message went unanswered.
    let state = tester::lock(&script.tester);
    let acks = state
        .timeline
        .iter()
        .filter(|e| e.kind == tester::MsgKind::Ack)
        .count();
    let shots = state.shot_count as usize;
    if acks != shots {
        return Err(format!(
            "expected exactly one 200 per shot ({shots}), got {acks}"
        ));
    }
    steps.push(format!(
        "{acks} 200s for {shots} shots; the status messages went unanswered"
    ));
    Ok(steps)
}

/// FW 4.x: no ball state at all — the ball key stays out of every message.
async fn fw4_flow(script: &Script) -> Result<Vec<String>, String> {
    let mut steps = vec![];
    wait_for("the simulator to connect", || {
        matches!(
            tester::lock(&script.tester).status,
            tester::Status::Connected(_)
        )
    })
    .await?;
    steps.push("simulator connected; the tester's 201 greeted the app".into());

    script.ctx.send(MonitorCommand::Connect);
    wait_for("the unit to report connected", || {
        script
            .ctx
            .monitor_status()
            .is_some_and(|s| s.link == MonitorLinkState::Connected)
    })
    .await?;
    wait_for("the unit to be armed by the 201", || {
        script.control.state().armed
    })
    .await?;
    wait_for("the light to show ready, ball unknown", || {
        light(&script.tester) == (Some(true), None)
    })
    .await?;
    steps.push("armed by the 201: light green, ball unknown (FW 4 has no ball state)".into());

    // A shot: ready from just before it, no ball key.
    let since = timeline_len(&script.tester);
    let number = script.control.fire_shot();
    wait_timeline(&script.tester, "the shot to reach the tester", since, |e| {
        e.direction == tester::Direction::Rx
            && e.kind == tester::MsgKind::Shot
            && e.shot_number == Some(number)
    })
    .await?;
    steps.push(format!("shot {number} sent and acknowledged"));

    // GSPro's pair lands first: its 201 arms again, and the 2008 below is
    // the unit's own state after that.
    wait_ready_pair(script, since).await?;

    // The 2008: the unit reports itself disarmed before its auto re-arm.
    script.control.set_armed(false);
    wait_for("the light to go grey after the 2008", || {
        light(&script.tester) == (Some(false), None)
    })
    .await?;
    steps.push("the 2008: light grey".into());

    // The auto re-arm: green again.
    script.control.set_armed(true);
    wait_for("the light to return to green after the auto re-arm", || {
        light(&script.tester) == (Some(true), None)
    })
    .await?;
    steps.push("auto re-arm: light green, ends ready".into());
    Ok(steps)
}

/// Square Golf: a ball view and a processing state like FW 6, but the unit
/// goes straight back to ready after the shot.
async fn square_flow(script: &Script) -> Result<Vec<String>, String> {
    let mut steps = vec![];
    wait_for("the simulator to connect", || {
        matches!(
            tester::lock(&script.tester).status,
            tester::Status::Connected(_)
        )
    })
    .await?;
    steps.push("simulator connected; the tester's 201 greeted the app".into());

    script.ctx.send(MonitorCommand::Connect);
    wait_for("the unit to report connected", || {
        script
            .ctx
            .monitor_status()
            .is_some_and(|s| s.link == MonitorLinkState::Connected)
    })
    .await?;
    wait_for("the unit to be armed by the 201", || {
        script.control.state().armed
    })
    .await?;
    wait_for("the light to show ready, no ball", || {
        light(&script.tester) == (Some(true), Some(false))
    })
    .await?;
    steps.push("armed by the 201: light green, ball no".into());

    script.control.set_ball(BallState::Found);
    tokio::time::sleep(Duration::from_millis(700)).await;
    script.control.set_ball(BallState::Locked);
    wait_for("the light to show ready, ball", || {
        light(&script.tester) == (Some(true), Some(true))
    })
    .await?;
    steps.push("ball locked: light green, ball yes".into());

    let since = timeline_len(&script.tester);
    let number = script.control.fire_shot();
    wait_timeline(&script.tester, "the shot to reach the tester", since, |e| {
        e.direction == tester::Direction::Rx
            && e.kind == tester::MsgKind::Shot
            && e.shot_number == Some(number)
    })
    .await?;
    steps.push(format!("shot {number} sent and acknowledged"));
    // The pair's 201 arms again; let it land before the next state change.
    wait_ready_pair(script, since).await?;

    script.control.set_processing(true);
    wait_for("the light to go grey while processing", || {
        light(&script.tester) == (Some(false), Some(false))
    })
    .await?;
    steps.push("processing: light grey".into());

    // The shot is over: the ball is gone and the unit is ready again.
    script.control.set_ball(BallState::Missing);
    script.control.set_processing(false);
    wait_for("the light to return to green after the shot", || {
        light(&script.tester) == (Some(true), Some(false))
    })
    .await?;
    steps.push("back to ready: light green, ends ready".into());
    Ok(steps)
}

/// "Include ball detected" off: the ball key stays out of every message, so
/// the light follows the readiness only.
async fn ball_field_off_flow(script: &Script) -> Result<Vec<String>, String> {
    let mut steps = gspro_flow_without_ball_fields(script).await?;
    let state = tester::lock(&script.tester);
    if state
        .timeline
        .iter()
        .any(|e| e.direction == tester::Direction::Rx && e.ball.is_some())
    {
        return Err("no received message may carry the ball key".into());
    }
    steps.push("no message ever carried the ball key; the light followed the readiness".into());
    Ok(steps)
}

/// The FW 6 flow with the ball-field assertions in place: the unit walks the
/// same states, but no message may carry a ball key, so the light only ever
/// shows the readiness.
async fn gspro_flow_without_ball_fields(script: &Script) -> Result<Vec<String>, String> {
    let mut steps = vec![];
    wait_for("the simulator to connect", || {
        matches!(
            tester::lock(&script.tester).status,
            tester::Status::Connected(_)
        )
    })
    .await?;
    steps.push("simulator connected; the tester's 201 greeted the app".into());

    script.ctx.send(MonitorCommand::Connect);
    wait_for("the unit to report connected", || {
        script
            .ctx
            .monitor_status()
            .is_some_and(|s| s.link == MonitorLinkState::Connected)
    })
    .await?;
    wait_for("the unit to be armed by the 201", || {
        script.control.state().armed
    })
    .await?;
    // Ball flag off: armed alone is not ready; a ball seen outside the area
    // is not ready either; only a ball locked in the hitting area is.
    tokio::time::sleep(Duration::from_millis(900)).await;
    if light(&script.tester).0 == Some(true) {
        return Err("armed with no ball must not be ready (ball flag off)".into());
    }
    steps.push("armed by the 201, no ball: not ready (the key is off)".into());

    script.control.set_ball(BallState::Found);
    tokio::time::sleep(Duration::from_millis(900)).await;
    if light(&script.tester).0 == Some(true) {
        return Err("a ball outside the hitting area must not be ready".into());
    }
    steps.push("ball found outside the area: still not ready".into());

    script.control.set_ball(BallState::Locked);
    wait_for("the light to show ready", || {
        light(&script.tester).0 == Some(true)
    })
    .await?;
    steps.push("ball locked: light green, no ball key".into());

    let since = timeline_len(&script.tester);
    let number = script.control.fire_shot();
    wait_timeline(&script.tester, "the shot to reach the tester", since, |e| {
        e.direction == tester::Direction::Rx
            && e.kind == tester::MsgKind::Shot
            && e.shot_number == Some(number)
    })
    .await?;
    steps.push(format!("shot {number} sent and acknowledged"));
    // The pair's 201 arms again; let it land before the next state change.
    wait_ready_pair(script, since).await?;

    // The ball left with the shot: not ready until the next one is locked.
    script.control.set_ball(BallState::Missing);
    wait_for("the light to go grey with no ball after the shot", || {
        light(&script.tester) == (Some(false), None)
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(900)).await;
    if light(&script.tester).0 == Some(true) {
        return Err("no ball after the shot must stay not ready (ball flag off)".into());
    }
    steps.push("ball gone after the shot: light grey until the next lock".into());
    script.control.set_ball(BallState::Locked);
    wait_for("the light to show ready with the next ball", || {
        light(&script.tester) == (Some(true), None)
    })
    .await?;

    script.control.set_processing(true);
    wait_for("the light to go grey while processing", || {
        light(&script.tester) == (Some(false), None)
    })
    .await?;
    steps.push("processing: light grey".into());

    script.control.set_processing(false);
    wait_for("the light to return to green after the re-arm", || {
        light(&script.tester) == (Some(true), None)
    })
    .await?;
    steps.push("self re-arm: light green, ends ready".into());
    Ok(steps)
}

/// The flow where the tester concatenates its replies: the shot's ack and
/// the player 201 in one write, the ready pair in one write. The app's
/// framer splits them; the flow must hold exactly.
async fn gspro_concat_flow(script: &Script) -> Result<Vec<String>, String> {
    let mut steps = gspro_flow(script, true).await?;
    let state = tester::lock(&script.tester);
    // Proof the tester really concatenated: the wire log holds the whole
    // write — one carrying the ack and the 201, one carrying the pair.
    let concat_ack = state.log.iter().any(|e| {
        e.direction == tester::Direction::Tx
            && e.text.contains(r#""Code":200"#)
            && e.text.contains(r#""Code":201"#)
    });
    let concat_pair = state.log.iter().any(|e| {
        e.direction == tester::Direction::Tx
            && e.text.contains(r#""Code":202"#)
            && e.text.contains(r#""Code":201"#)
    });
    if !concat_ack || !concat_pair {
        return Err(format!(
            "the tester must send the ack+201 and the pair+201 in one write (ack={concat_ack}, pair={concat_pair})"
        ));
    }
    steps.push("the concatenated writes were split cleanly: ack+201, then 202+201".into());
    Ok(steps)
}

// ---------------------------------------------------------------------------
// The runner
// ---------------------------------------------------------------------------

/// What a scenario run produced.
pub struct ScenarioOutcome {
    pub name: String,
    pub description: String,
    pub steps: Vec<String>,
    pub expected_light: Vec<(Option<bool>, Option<bool>)>,
    /// `(ms since the tester started, ready, ball)` per light change.
    pub light_history: Vec<(u128, Option<bool>, Option<bool>)>,
    pub passed: bool,
    pub problems: Vec<String>,
    pub files: Vec<PathBuf>,
}

impl ScenarioOutcome {
    /// The readable light sequence: `green(ball)` / `grey` / `unknown`.
    pub fn light_sequence(&self) -> String {
        self.light_history
            .iter()
            .skip_while(|(_, r, b)| r.is_none() && b.is_none())
            .map(|(_, r, b)| match (r, b) {
                (Some(true), Some(true)) => "green(ball)".to_string(),
                (Some(true), Some(false)) => "green(no ball)".to_string(),
                (Some(true), None) => "green(ball unknown)".to_string(),
                (Some(false), _) => "grey".to_string(),
                (None, _) => "unknown".to_string(),
            })
            .collect::<Vec<_>>()
            .join(" -> ")
    }
}

/// Whether the light history matches the expected sequence: the initial
/// unknown drops off, and a leading "connected, not yet armed" grey is
/// allowed (the first status tick racing the 201).
fn matches_light(
    expected: &[(Option<bool>, Option<bool>)],
    history: &[(u128, Option<bool>, Option<bool>)],
) -> Result<(), String> {
    let mut actual: Vec<(Option<bool>, Option<bool>)> =
        history.iter().map(|(_, r, b)| (*r, *b)).collect();
    if actual.first() == Some(&(None, None)) {
        actual.remove(0);
    }
    let leading_grey = (Some(false), expected.first().map(|e| e.1).unwrap_or(None));
    if actual.first() == Some(&leading_grey) {
        actual.remove(0);
    }
    if actual == expected {
        Ok(())
    } else {
        Err(format!("expected {expected:?}, got {actual:?}"))
    }
}

fn free_port() -> std::io::Result<u16> {
    let probe = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(probe.local_addr()?.port())
}

/// Runs one scenario end to end and writes its timeline. The working folder
/// (settings, log, shots) is temporary; the timelines land in `out` (or the
/// default folder) and the backup.
pub async fn run(name: &str, out: Option<&Path>) -> Result<ScenarioOutcome, String> {
    let _guard = SCENARIO_LOCK.lock().await;
    let scenario = find(name)?;

    // The working folder: settings, log, shots — temporary, deleted at the end.
    let work = std::env::temp_dir().join("mlm2pro-bt-app").join(format!(
        "openapi-scenario-{}-{}-{}",
        scenario.name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&work).map_err(|e| format!("cannot create {work:?}: {e}"))?;

    // The tester, GSPro-like with the scenario's settings.
    let port = free_port().map_err(|e| format!("no free port: {e}"))?;
    let tester = Tester::spawn(|| {});
    {
        let mut state = tester::lock(&tester.shared);
        state.reply_200_to_status = scenario.reply_200_to_status;
        state.gspro_ready_delay = scenario.gspro_ready_delay;
        state.concat_replies = scenario.concat_replies;
    }
    tester.command(tester::Command::Start {
        ip: "127.0.0.1".to_string(),
        port,
    });
    wait_for("the tester to listen", || {
        matches!(
            tester::lock(&tester.shared).status,
            tester::Status::Listening
        )
    })
    .await?;

    // The app's context, pointed at the tester.
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<BackendCommand>();
    let ctx = SharedContext::new_in_dir(work.clone(), cmd_tx).with_headless(true);
    let include_ball = scenario.include_ball_detected;
    ctx.update_settings(|s: &mut AppSettings| {
        // Debug level: the status messages and their replies log at Debug,
        // and the app log is part of the evidence.
        s.application_settings.log_level = crate::logger::LogLevel::Debug;
        s.open_connect.simulator = Simulator::Custom;
        s.open_connect.gs_pro_ip = "127.0.0.1".to_string();
        s.open_connect.gs_pro_port = port;
        s.open_connect.auto_connect = true;
        s.open_connect.auto_start_gs_pro = false;
        s.open_connect.open_api_status = true;
        s.open_connect.open_api_include_ball_detected = include_ball;
        s.open_connect.pretend_sgo = false;
        s.open_connect.tournament_mode = false;
        s.open_connect.enable_api_relay = false;
        s.monitors.active_monitor = LaunchMonitorKind::Mlm2Pro;
    });

    // The simulated unit in a registry of its own.
    let control = ScenarioControl::with_ball_view(scenario.has_ball_view);
    *control_slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(control.clone());
    let mut registry = MonitorRegistry::default();
    registry.register(descriptor());

    let backend = {
        let registry = registry;
        let backend_ctx = ctx.clone();
        tokio::spawn(async move {
            crate::backend::run_with_registry(
                backend_ctx,
                cmd_rx,
                crate::backend::BackendOptions {
                    headless: true,
                    disconnect_only: false,
                },
                &registry,
            )
            .await;
        })
    };

    // The script runs the real client against the tester.
    let script = Script {
        ctx: ctx.clone(),
        tester: tester.shared.clone(),
        control: control.clone(),
    };
    let result = (scenario.run)(&script).await;

    // Collect what the tester saw, before anything tears down.
    let (timeline, light_history, shot_count) = {
        let state = tester::lock(&script.tester);
        (
            state.timeline.clone(),
            state.light_history.clone(),
            state.shot_count,
        )
    };

    // Shut the app down cleanly.
    ctx.send(BackendCommand::Shutdown);
    let shutdown_ok = tokio::time::timeout(Duration::from_secs(30), backend)
        .await
        .is_ok_and(|r| r.is_ok());

    let mut problems = Vec::new();
    let steps = match &result {
        Ok(steps) => steps.clone(),
        Err(e) => {
            problems.push(format!("the scenario failed: {e}"));
            Vec::new()
        }
    };
    if !shutdown_ok {
        problems.push("the backend did not shut down cleanly".into());
    }
    if let Err(e) = matches_light(&scenario.expected_light, &light_history) {
        problems.push(e);
    }

    // The timelines: JSON lines + readable text + a summary, in `out`. The
    // default is the task folder the scenarios live in, not whatever TMPDIR
    // happens to say (the working folder below still follows TMPDIR).
    #[cfg(unix)]
    let default_base = PathBuf::from("/tmp/mlm2pro-bt-app/openapi-scenarios");
    #[cfg(not(unix))]
    let default_base = std::env::temp_dir()
        .join("mlm2pro-bt-app")
        .join("openapi-scenarios");
    let out_dir = out
        .map(PathBuf::from)
        .unwrap_or_else(|| default_base.join(scenario.name));
    let written = write_outputs(
        &scenario,
        &steps,
        &timeline,
        &light_history,
        shot_count,
        &out_dir,
        &work,
    )?;
    let mut files = written.clone();
    files.extend(backup_outputs(scenario.name, &written)?);

    // The working folder was ours: gone.
    let _ = std::fs::remove_dir_all(&work);
    drop(tester);

    Ok(ScenarioOutcome {
        name: scenario.name.to_string(),
        description: scenario.description.to_string(),
        steps,
        expected_light: scenario.expected_light.clone(),
        light_history,
        passed: problems.is_empty(),
        problems,
        files,
    })
}

fn write_outputs(
    scenario: &Scenario,
    steps: &[String],
    timeline: &[tester::TimelineEntry],
    light_history: &[(u128, Option<bool>, Option<bool>)],
    shot_count: u64,
    out_dir: &Path,
    work: &Path,
) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("cannot create {out_dir:?}: {e}"))?;
    let mut files = Vec::new();

    // JSON lines: one entry per line, for tools.
    let jsonl_path = out_dir.join("timeline.jsonl");
    let mut jsonl = String::new();
    for entry in timeline {
        jsonl.push_str(&serde_json::to_string(entry).map_err(|e| e.to_string())?);
        jsonl.push('\n');
    }
    std::fs::write(&jsonl_path, jsonl).map_err(|e| format!("{}: {e}", jsonl_path.display()))?;
    files.push(jsonl_path);

    // The readable timeline: the light over time, then every message.
    let txt_path = out_dir.join("timeline.txt");
    let mut txt = format!(
        "OpenAPI scenario: {}\n{}\n\n--- the indicator over time ---\n",
        scenario.name, scenario.description
    );
    for (ms, ready, ball) in light_history {
        txt.push_str(&format!("  {ms:>7} ms  {}\n", light_words(*ready, *ball)));
    }
    txt.push_str("\n--- what the tester received and sent ---\n");
    for entry in timeline {
        let dir = match entry.direction {
            tester::Direction::Rx => "RX <--",
            tester::Direction::Tx => "TX -->",
            tester::Direction::Info => "  --  ",
        };
        txt.push_str(&format!(
            "{} {dir} {:<8} ready:{:<5} ball:{:<5} shot:{}  {}\n",
            entry.time,
            kind_word(entry.kind),
            tri(entry.ready),
            tri(entry.ball),
            entry
                .shot_number
                .map_or("--".to_string(), |n| n.to_string()),
            entry.text.replace(['\r', '\n'], " "),
        ));
    }
    std::fs::write(&txt_path, txt).map_err(|e| format!("{}: {e}", txt_path.display()))?;
    files.push(txt_path);

    // The summary: the steps, the sequences, the verdict.
    let summary_path = out_dir.join("summary.txt");
    let mut summary = format!(
        "scenario: {}\n{}\n\nconfig: include_ball_detected={} reply_200_to_status={} \
         gspro_ready_delay={:?}\n\n--- steps ---\n",
        scenario.name,
        scenario.description,
        scenario.include_ball_detected,
        scenario.reply_200_to_status,
        scenario.gspro_ready_delay,
    );
    for (i, step) in steps.iter().enumerate() {
        summary.push_str(&format!("  {}. {}\n", i + 1, step));
    }
    summary.push_str(&format!(
        "\nshots received: {shot_count}\n\n--- indicator sequence ---\n"
    ));
    let history: Vec<_> = light_history.iter().map(|(_, r, b)| (*r, *b)).collect();
    summary.push_str(&format!(
        "  expected: {:?}\n  actual:   {:?}\n",
        scenario.expected_light, history
    ));
    std::fs::write(&summary_path, summary)
        .map_err(|e| format!("{}: {e}", summary_path.display()))?;
    files.push(summary_path);

    // The app's own log: the arm/disarm/status lines belong to the evidence.
    let log = work.join("appLog.log");
    if log.is_file() {
        let dest = out_dir.join("appLog.log");
        if std::fs::copy(&log, &dest).is_ok() {
            files.push(dest);
        }
    }
    Ok(files)
}

fn light_words(ready: Option<bool>, ball: Option<bool>) -> String {
    format!(
        "{} / ball {}",
        match ready {
            Some(true) => "green (ready)".to_string(),
            Some(false) => "grey (not ready)".to_string(),
            None => "grey (no message yet)".to_string(),
        },
        tri(ball)
    )
}

fn kind_word(kind: tester::MsgKind) -> &'static str {
    match kind {
        tester::MsgKind::Status => "status",
        tester::MsgKind::Shot => "shot",
        tester::MsgKind::Club => "club",
        tester::MsgKind::PlayerInfo => "201",
        tester::MsgKind::Ack => "200",
        tester::MsgKind::Ready => "202",
        tester::MsgKind::Error => "5xx",
        tester::MsgKind::Info => "note",
    }
}

fn tri(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "--",
    }
}

/// The backup: `research/tests/openapi-scenarios-<date>/<name>/`, never
/// overwriting — a name that is there gets the next free suffix.
fn backup_outputs(name: &str, files: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let date = chrono::Local::now().format("%Y-%m-%d");
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("research")
        .join("tests")
        .join(format!("openapi-scenarios-{date}"));
    let mut dir = base.join(name);
    let mut suffix = 1;
    while dir.exists() {
        suffix += 1;
        dir = base.join(format!("{name}-{suffix}"));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {dir:?}: {e}"))?;
    let mut copied = Vec::new();
    for file in files {
        if let Some(file_name) = file.file_name() {
            let dest = dir.join(file_name);
            if std::fs::copy(file, &dest).is_ok() {
                copied.push(dest);
            }
        }
    }
    Ok(copied)
}

/// The CLI entry: run one scenario, print what happened, and answer with the
/// exit code (0 passed, 1 the scenario or the app failed, 2 could not run).
pub fn run_cli(name: &str, out: Option<&Path>) -> i32 {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: failed to start the Tokio runtime: {e}");
            return 1;
        }
    };
    let outcome = runtime.block_on(run(name, out));
    match outcome {
        Ok(outcome) => {
            println!("scenario {} — {}", outcome.name, outcome.description);
            for step in &outcome.steps {
                println!("  {step}");
            }
            println!("indicator: {}", outcome.light_sequence());
            println!("expected:  {:?}", outcome.expected_light);
            for file in &outcome.files {
                println!("wrote {}", file.display());
            }
            if outcome.passed {
                println!("PASS");
                0
            } else {
                for problem in &outcome.problems {
                    eprintln!("FAIL: {problem}");
                }
                1
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One scenario end to end: the indicator sequence must be exactly the
    /// expected one (a leading grey allowed), and the unit must end ready —
    /// the light green.
    async fn check(name: &str) {
        let outcome = run(name, None).await.expect("the scenario runs");
        assert!(
            outcome.passed,
            "{}: {:?}\nsteps: {:#?}\nlight: {}",
            outcome.name,
            outcome.problems,
            outcome.steps,
            outcome.light_sequence()
        );
        let last = outcome.light_history.last().expect("a message arrived");
        assert_eq!(
            last.1,
            Some(true),
            "{} must end ready (green): light {}",
            outcome.name,
            outcome.light_sequence()
        );
    }

    #[tokio::test]
    async fn fw6_normal_walks_the_full_sequence() {
        check("fw6-normal").await;
    }

    #[tokio::test]
    async fn fw4_normal_keeps_the_ball_key_out() {
        check("fw4-normal").await;
    }

    #[tokio::test]
    async fn square_normal_ends_ready() {
        check("square-normal").await;
    }

    #[tokio::test]
    async fn no_202_does_not_break_the_flow() {
        check("no-202").await;
    }

    #[tokio::test]
    async fn status_200_off_keeps_the_flow_going() {
        check("status-200-off").await;
    }

    #[tokio::test]
    async fn ball_field_off_omits_the_ball_key() {
        check("ball-field-off").await;
    }

    #[tokio::test]
    async fn gspro_concat_replies_split_cleanly() {
        check("gspro-concat").await;
    }

    /// The sequence matcher: the initial unknown drops, a leading grey is
    /// allowed, the rest must match exactly.
    #[test]
    fn the_sequence_matcher_takes_the_leading_grey_only() {
        let expected = vec![(Some(true), Some(false))];
        let history = |pairs: &[(Option<bool>, Option<bool>)]| {
            pairs
                .iter()
                .enumerate()
                .map(|(i, (r, b))| (i as u128, *r, *b))
                .collect::<Vec<_>>()
        };
        assert!(matches_light(
            &expected,
            &history(&[(None, None), (Some(true), Some(false))])
        )
        .is_ok());
        assert!(matches_light(
            &expected,
            &history(&[
                (None, None),
                (Some(false), Some(false)),
                (Some(true), Some(false))
            ])
        )
        .is_ok());
        assert!(matches_light(
            &expected,
            &history(&[
                (None, None),
                (Some(true), Some(false)),
                (Some(true), Some(true))
            ])
        )
        .is_err());
        // A leading grey that is not the first expected step's ball shape is
        // not the allowed one.
        assert!(matches_light(
            &expected,
            &history(&[(None, None), (Some(false), None), (Some(true), Some(false))])
        )
        .is_err());
    }
}
