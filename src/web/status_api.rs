//! The read-only Status API: one JSON document describing what the app is
//! doing right now, for other apps on the home network. It rides the phone
//! page's port with no pairing and no login, and its one rule is the page's
//! own: nothing personal, nothing secret, nothing that names a machine
//! beyond the page itself ever travels. Every value is a fixed key from a
//! closed list or a measured number — a driver's free text, a device name,
//! an address, a serial, a path and a player name never reach it.
//!
//! The state words come from the same readiness source the simulator's
//! OpenAPI status uses ([`SharedContext::simulator_readiness`]), so the API
//! and the simulator never disagree about what the unit is doing.

use crate::launch_monitor::{
    BallState, BallWait, LaunchMonitorKind, MonitorLinkState, MonitorRegistry, MonitorStatus,
};
use crate::open_connect::FoundSimulator;
use crate::state::{SharedContext, SimulatorPhase, UiState};
use crate::status::PuttingBar;
use serde_json::{json, Value};

/// The document's schema version: every field set is pinned by a test, and
/// a change that adds or removes a key bumps this.
pub const API_VERSION: i64 = 1;

/// The whole status document: the top-level clock plus the four blocks.
pub fn status_json(ctx: &SharedContext) -> Value {
    parts(ctx).status
}

/// Everything the status API says about the app, built in ONE short pass
/// under the state lock: the full document plus every typed section. Nothing
/// is cloned wholesale (the shot store stays where it is) so a stream's
/// check holds the lock only as long as it takes to read a few fields.
pub struct Parts {
    pub status: Value,
    /// `(event name, section name, fixed-schema section)`, in send order.
    pub sections: Vec<(&'static str, &'static str, Value)>,
}

pub fn parts(ctx: &SharedContext) -> Parts {
    // Changes from here on send a new message to the streams.
    ctx.api_look_starts();
    // These take their own locks: read first, never inside the state lock.
    let status = ctx.monitor_status();
    let wait = ctx.simulator_readiness();
    let settings_rev = ctx.settings_revision();
    ctx.read_ui(|state| {
        let link = state
            .monitor_link
            .or_else(|| status.as_ref().map(|status| status.link));
        let monitor = launch_monitor_json(state, status.as_ref(), &wait);
        let simulator = simulator_json(state);
        let putting = putting_json(state);
        let last_shot = last_shot_json(state);
        let state_word = monitor_state(link, &wait, status.as_ref());
        let battery_known = state.lm_battery.ends_with('%');
        let percent: i64 = state
            .lm_battery
            .trim_end_matches('%')
            .parse()
            .unwrap_or(0);
        let rssi: Option<i64> = state.lm_rssi.parse().ok();
        let document = json!({
            "apiVersion": API_VERSION,
            "time": rfc3339_now(),
            "simulator": simulator,
            "launchMonitor": monitor,
            "putting": putting,
            "lastShot": last_shot,
        });
        let sections = vec![
            // The shot keeps the document's own object; `null` before any.
            ("shot_event", "shot", document["lastShot"].clone()),
            (
                "ready",
                "ready",
                json!({ "state": state_word, "ready": state_word == "ready" }),
            ),
            ("arm", "arm", json!({ "armed": wait.armed })),
            (
                "ball",
                "ball",
                json!({ "ball": ball_json(wait.ball), "processing": wait.processing }),
            ),
            (
                "battery",
                "battery",
                json!({ "known": battery_known, "percent": percent }),
            ),
            (
                "launch_monitor",
                "launchMonitor",
                json!({
                    "kind": document["launchMonitor"]["kind"].as_str().unwrap_or(""),
                    "connection": document["launchMonitor"]["connection"].as_str().unwrap_or(""),
                    "link": link_word(link),
                    "charging": state.lm_charging.label(),
                    "rssiKnown": rssi.is_some(),
                    "rssi": rssi.unwrap_or(0),
                }),
            ),
            (
                "simulator",
                "simulator",
                json!({
                    "state": document["simulator"]["state"].as_str().unwrap_or(""),
                    "name": document["simulator"]["name"].as_str().unwrap_or(""),
                }),
            ),
            (
                "link",
                "link",
                json!({
                    "warning": state.link_warning.is_some(),
                    "mode": state
                        .link_warning
                        .as_ref()
                        .map(|w| if w.mode == "usb" || w.mode == "wifi" { w.mode.as_str() } else { "" })
                        .unwrap_or(""),
                }),
            ),
            ("putting", "putting", document["putting"].clone()),
            ("settings", "settings", json!({ "revision": settings_rev })),
        ];
        Parts {
            status: document,
            sections,
        }
    })
}

fn link_word(link: Option<MonitorLinkState>) -> &'static str {
    match link {
        None | Some(MonitorLinkState::Disconnected) => "disconnected",
        Some(MonitorLinkState::Connecting) => "connecting",
        Some(MonitorLinkState::Connected) => "connected",
    }
}

/// The uniform envelope of every typed stream event: the same top-level keys
/// in the same order in every event, one key per section, and only the
/// event's own section holds data — every other one is `null`.
#[derive(serde::Serialize, Default)]
pub struct Envelope {
    /// Per-stream counter: 1, 2, 3 … for every typed event on the stream.
    pub seq: u64,
    /// RFC3339 UTC, millisecond precision.
    pub time: String,
    /// The event's name, the same as the SSE `event:` line.
    pub event: &'static str,
    pub shot: Option<Value>,
    pub ready: Option<Value>,
    pub arm: Option<Value>,
    pub ball: Option<Value>,
    pub battery: Option<Value>,
    #[serde(rename = "launchMonitor")]
    pub launch_monitor: Option<Value>,
    pub simulator: Option<Value>,
    pub link: Option<Value>,
    pub putting: Option<Value>,
    pub settings: Option<Value>,
    pub resync: Option<Value>,
}

impl Envelope {
    /// An event whose data sits in `section` (a name from [`parts`], or
    /// `"resync"`).
    pub fn new(seq: u64, event: &'static str, section: &str, data: Value) -> Self {
        let mut envelope = Envelope {
            seq,
            time: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            event,
            ..Default::default()
        };
        let slot = match section {
            "shot" => &mut envelope.shot,
            "ready" => &mut envelope.ready,
            "arm" => &mut envelope.arm,
            "ball" => &mut envelope.ball,
            "battery" => &mut envelope.battery,
            "launchMonitor" => &mut envelope.launch_monitor,
            "simulator" => &mut envelope.simulator,
            "link" => &mut envelope.link,
            "putting" => &mut envelope.putting,
            "settings" => &mut envelope.settings,
            _ => &mut envelope.resync,
        };
        *slot = Some(data);
        envelope
    }
}

/// The last shot as the API shows it, or `None` with an empty list. The
/// stream sends this as its `shot` event, so both come from this one place.
pub fn last_shot_json(state: &UiState) -> Option<Value> {
    Some(shot_json(state.shot_store.first()?))
}

fn simulator_json(state: &UiState) -> Value {
    // Looking and choosing are still on the way to a connection: they read
    // as connecting, never as lost.
    let sim_state = match state.simulator_link.phase {
        SimulatorPhase::Idle => "disconnected",
        SimulatorPhase::Looking | SimulatorPhase::Choosing | SimulatorPhase::Connecting => {
            "connecting"
        }
        SimulatorPhase::Connected => "connected",
    };
    // The name is the fixed product name or nothing at all: a listener's own
    // label may carry an address or a port, and the API carries no address.
    let name = if matches!(state.simulator_link.phase, SimulatorPhase::Connected) {
        match state.simulator.as_ref().map(|target| target.simulator) {
            Some(FoundSimulator::GsPro) => Some(json!("GSPro")),
            _ => None,
        }
    } else {
        None
    };
    json!({ "state": sim_state, "name": name })
}

fn launch_monitor_json(state: &UiState, status: Option<&MonitorStatus>, wait: &BallWait) -> Value {
    let link = state
        .monitor_link
        .or_else(|| status.map(|status| status.link));
    json!({
        "kind": kind_json(state.active_monitor),
        "connection": connection_json(state, link),
        "state": monitor_state(link, wait, status),
        "armed": wait.armed,
        "ball": ball_json(wait.ball),
    })
}

/// The launch monitor's state, from the one readiness source and the driver's
/// link. `setting_up` is the only place a driver's own status line is read:
/// those lines are a closed list of fixed phrases ("CONNECTED, SETTING UP"),
/// and only the fixed key below ever travels — never the line itself.
fn monitor_state(
    link: Option<MonitorLinkState>,
    wait: &BallWait,
    status: Option<&MonitorStatus>,
) -> &'static str {
    match link {
        None | Some(MonitorLinkState::Disconnected) => "disconnected",
        Some(MonitorLinkState::Connecting) => "connecting",
        Some(MonitorLinkState::Connected) => {
            if status.is_some_and(|status| status.text.contains("SETTING UP")) {
                "setting_up"
            } else if wait.processing {
                "processing_shot"
            } else if !wait.armed {
                "disarmed"
            } else {
                match wait.ball {
                    BallState::Locked => "ready",
                    BallState::Found => "ball_found",
                    BallState::Missing => "waiting_for_ball",
                    // A unit that cannot tell (the FW 4.x): armed and ready,
                    // and the ball key says unknown.
                    BallState::Unknown => "ready",
                }
            }
        }
    }
}

/// The ball's state, in the API's own words.
fn ball_json(ball: BallState) -> &'static str {
    match ball {
        BallState::Unknown => "unknown",
        BallState::Missing => "not_found",
        BallState::Found => "out_of_area",
        BallState::Locked => "ready",
    }
}

/// The product name of the active monitor, or `None` when no driver is
/// registered for the stored choice.
fn kind_json(kind: LaunchMonitorKind) -> Option<&'static str> {
    let known = match kind {
        LaunchMonitorKind::Mlm2Pro => "MLM2PRO",
        LaunchMonitorKind::Mlm2xPro => "MLM2XPRO",
        LaunchMonitorKind::Sgo => "SquareGolf",
        // The test-only stand-in is never a product and never registered:
        // no name.
        #[cfg(test)]
        LaunchMonitorKind::Mock => return None,
    };
    MonitorRegistry::with_defaults()
        .descriptor(kind)
        .map(|_| known)
}

/// The transport in use, while the link is up. The Square Golf is Bluetooth
/// only; the Rapsodo units run the transport the user chose (the V3 engine's
/// mapping of that choice is one to one).
fn connection_json(state: &UiState, link: Option<MonitorLinkState>) -> Option<&'static str> {
    if !matches!(link, Some(MonitorLinkState::Connected)) {
        return None;
    }
    use crate::launch_monitor::mlm2pro::ConnectionMode as ProMode;
    use crate::launch_monitor::mlm2xpro::mode::ConnectionMode as XProMode;
    Some(match state.active_monitor {
        LaunchMonitorKind::Sgo => "ble",
        LaunchMonitorKind::Mlm2Pro => match state.settings.monitors.mlm2pro.connection_mode {
            ProMode::ThirdPartyBle => "ble",
            ProMode::NativeWifi => "wifi",
            ProMode::Usb => "usb",
        },
        LaunchMonitorKind::Mlm2xPro => match state.settings.monitors.mlm2xpro.connection_mode {
            XProMode::Bluetooth => "ble",
            XProMode::Wifi => "wifi",
            XProMode::Usb => "usb",
        },
        #[cfg(test)]
        LaunchMonitorKind::Mock => return None,
    })
}

fn putting_json(state: &UiState) -> Value {
    // The bars that mean a putting program or camera is there; a putt just
    // received or sent still has one.
    let connected = matches!(
        state.putting_bar,
        PuttingBar::Connected
            | PuttingBar::Ready
            | PuttingBar::PutterNotSelected
            | PuttingBar::PuttReceived
            | PuttingBar::ShotSent
    );
    json!({ "enabled": state.putting_enabled, "connected": connected })
}

fn shot_json(stored: &crate::shot_store::StoredShot) -> Value {
    let shot = &stored.shot;
    // The same gates as the desktop's Last Shot tiles (`ui::shot_metrics::
    // tiles`): a speed or spin rate of 0 is "not measured", never a plain
    // zero; the launch angles travel with the ball measurement they belong
    // to (a negative HLA or VLA is a measurement and stays); a spin rate
    // opens the spin axis, back and side spin (a negative side spin is a
    // hook, a measurement, not an absence); the unit's own distances pass
    // through as they are, a measured 0 included.
    let ball_measured = shot.ball_speed > 0.0;
    let spin_measured = shot.spin_rate > 0.0;
    json!({
        "number": shot.shot_number,
        "time": rfc3339_of(stored.created_at),
        "club": (!shot.club.is_empty()).then(|| shot.club.clone()),
        "ballSpeed": measured(shot.ball_speed),
        "launchAngle": ball_measured.then_some(shot.vla),
        "hla": ball_measured.then_some(shot.hla),
        "totalSpin": measured(shot.spin_rate),
        "spinAxis": spin_measured.then_some(shot.spin_axis),
        "backSpin": spin_measured.then_some(shot.back_spin),
        "sideSpin": spin_measured.then_some(shot.side_spin),
        "carry": shot.carry,
        "total": shot.total,
        "clubSpeed": measured(shot.club_speed),
        "units": { "speed": "mph", "distance": "yd", "angle": "deg", "spin": "rpm" },
    })
}

/// A measured quantity above zero, or nothing — the rule the page's shot
/// rows use (`dto::measured`): a 0 the unit never measured is absent, never
/// a plain zero.
fn measured(value: f64) -> Option<f64> {
    if value > 0.0 {
        Some(value)
    } else {
        None
    }
}

/// The current time, RFC3339 in UTC.
fn rfc3339_now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// A stored shot's time, RFC3339 in UTC; the empty string for a clock that
/// cannot be read (never happens with a stored shot, and the document keeps
/// its shape all the same).
fn rfc3339_of(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|at| at.to_rfc3339())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mapping table for the launch monitor's state, from the same
    /// readiness the simulator's status uses: (link, armed, processing,
    /// ball, setting-up line) -> the state word.
    #[test]
    fn the_monitor_state_table() {
        use MonitorLinkState::*;
        let state = |link, armed, processing, ball, setting_up: bool| {
            let wait = BallWait {
                armed,
                processing,
                ball,
                spot: None,
            };
            let status = setting_up.then(|| MonitorStatus {
                text: "CONNECTED, SETTING UP".into(),
                ..Default::default()
            });
            monitor_state(link, &wait, status.as_ref())
        };
        // No link at all, and a link that is down: disconnected.
        assert_eq!(
            state(None, false, false, BallState::Unknown, false),
            "disconnected"
        );
        assert_eq!(
            state(Some(Disconnected), true, false, BallState::Locked, false),
            "disconnected"
        );
        // A link on its way reads as connecting, whatever the readiness says.
        assert_eq!(
            state(Some(Connecting), false, false, BallState::Unknown, false),
            "connecting"
        );
        // Setting up outranks the shot flag: the unit is not shooting yet.
        assert_eq!(
            state(Some(Connected), false, true, BallState::Unknown, true),
            "setting_up"
        );
        // Connected: the shot flag, then the arm, then the ball.
        assert_eq!(
            state(Some(Connected), true, true, BallState::Locked, false),
            "processing_shot"
        );
        assert_eq!(
            state(Some(Connected), false, false, BallState::Missing, false),
            "disarmed"
        );
        assert_eq!(
            state(Some(Connected), true, false, BallState::Missing, false),
            "waiting_for_ball"
        );
        assert_eq!(
            state(Some(Connected), true, false, BallState::Found, false),
            "ball_found"
        );
        assert_eq!(
            state(Some(Connected), true, false, BallState::Locked, false),
            "ready"
        );
        // FW 4.x: armed, no ball view at all — ready, and the ball key says
        // unknown.
        assert_eq!(
            state(Some(Connected), true, false, BallState::Unknown, false),
            "ready"
        );
    }

    /// The ball words, one per state the drivers can report.
    #[test]
    fn the_ball_words() {
        assert_eq!(ball_json(BallState::Unknown), "unknown");
        assert_eq!(ball_json(BallState::Missing), "not_found");
        assert_eq!(ball_json(BallState::Found), "out_of_area");
        assert_eq!(ball_json(BallState::Locked), "ready");
    }

    /// The shot's measured-value gates: a 0 the unit never measured is null,
    /// a measured spin opens back and side (a hook stays negative), and the
    /// unit's own distances pass through as they are.
    #[test]
    fn the_shot_value_gates() {
        let shot = |f: fn(&mut crate::measurement::ShotRecord)| {
            let mut record = crate::measurement::ShotRecord::default();
            f(&mut record);
            record
        };
        let value = |record: crate::measurement::ShotRecord| {
            let stored = crate::shot_store::StoredShot::new(
                "test".into(),
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
                record,
            );
            shot_json(&stored)
        };
        // A shot without measurements: every measured key null, the shape
        // the same.
        let bare = value(shot(|_| {}));
        for key in [
            "ballSpeed",
            "launchAngle",
            "hla",
            "totalSpin",
            "spinAxis",
            "backSpin",
            "sideSpin",
            "clubSpeed",
        ] {
            assert_eq!(bare[key], Value::Null, "{key} is not measured");
        }
        assert_eq!(bare["carry"], Value::Null);
        assert_eq!(bare["total"], Value::Null);
        assert_eq!(bare["club"], Value::Null, "no club, no name");
        // A measured shot: the values travel, the hook stays negative.
        let full = value(shot(|record| {
            record.shot_number = 7;
            record.club = "Driver".into();
            record.ball_speed = 163.2;
            record.club_speed = 110.5;
            record.vla = 13.5;
            record.hla = -1.2;
            record.spin_rate = 2650.0;
            record.spin_axis = -4.5;
            record.back_spin = 2640.0;
            record.side_spin = -208.0;
            record.carry = Some(250.0);
            record.total = Some(260.0);
        }));
        assert_eq!(full["number"], 7);
        assert_eq!(full["club"], "Driver");
        assert_eq!(full["ballSpeed"], 163.2);
        assert_eq!(full["clubSpeed"], 110.5);
        assert_eq!(full["launchAngle"], 13.5);
        assert_eq!(full["hla"], -1.2);
        assert_eq!(full["totalSpin"], 2650.0);
        assert_eq!(full["spinAxis"], -4.5);
        assert_eq!(full["backSpin"], 2640.0);
        assert_eq!(full["sideSpin"], -208.0);
        assert_eq!(full["carry"], 250.0);
        assert_eq!(full["total"], 260.0);
        assert_eq!(full["time"], "2023-11-14T22:13:20+00:00");
        assert_eq!(full["units"]["speed"], "mph");
        assert_eq!(full["units"]["distance"], "yd");
        assert_eq!(full["units"]["angle"], "deg");
        assert_eq!(full["units"]["spin"], "rpm");
        // A measured 0 distance stays 0: only "not measured" is null.
        let zero = value(shot(|record| {
            record.carry = Some(0.0);
        }));
        assert_eq!(zero["carry"], 0.0);
    }
}
