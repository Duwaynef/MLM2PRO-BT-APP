//! Async backend command coordinator (`backend::run`).
//!
//! Owns the lifecycle of the OpenConnect simulator bridge, the active launch
//! monitor, and the Putting manager, processing `BackendCommand` messages from
//! GUI and `--headless` drivers. The launch monitor is only ever used through
//! [`LaunchMonitor`], so nothing here depends on which product it is.
//!
//! [`LaunchMonitor`]: crate::launch_monitor::LaunchMonitor

use crate::launch_monitor::mlm2pro::Mlm2ProView;
use crate::launch_monitor::{
    ArmIntent, ChargeState, LaunchMonitorKind, MonitorCommand, MonitorEvent, MonitorFuture,
    MonitorHandle, MonitorLinkState, MonitorRegistry, MonitorServices,
};
use crate::logger::LogLevel;
use crate::open_connect::{OpenConnectApiMessage, OpenConnectManager, SIMULATOR_START_PATIENCE};
use crate::putting::PuttingManager;
use crate::putting_tracker::PuttClip;
use crate::state::{BackendCommand, SharedContext, ShotSource, UpdateInstallState, UpdateOutcome};
use crate::updates;
use crate::video::ShotClipDownload;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::task::Poll;
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::JoinHandle;
use tokio::time::{sleep, Duration};

/// Controls startup side effects for GUI vs headless CLI invocations.
#[derive(Debug, Clone, Copy, Default)]
pub struct BackendOptions {
    pub headless: bool,
    pub disconnect_only: bool,
}

/// Which background features [`run`] brings up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StartupPlan {
    /// Shot store, launch monitor background tasks, GSPro connect, OpenConnect relay,
    /// and (when enabled in settings) GSPro launch and putting.
    services: bool,
    /// GitHub release check. Its only output is a GUI button and snackbar.
    update_check: bool,
}

impl StartupPlan {
    fn new(opts: BackendOptions) -> Self {
        Self {
            services: !opts.disconnect_only,
            update_check: !opts.headless && !opts.disconnect_only,
        }
    }
}

/// Budget for each side step of shutdown: stopping putting, joining an
/// in-flight disconnect, and a driver dropping links it does not currently use.
/// Matches the 5 s BLE disconnect timeout. None of these owns a live device
/// session, so a wedged one must not stall exit.
pub(crate) const SHUTDOWN_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Budget for the launch monitor's live session. An ordered device teardown may
/// take 25 s (MLM2PRO RDC), and cutting that short can leave the device stuck
/// in-session (`03-lan-curvezmq-and-auth.md` §3 item 6); the rest covers
/// dropping the underlying (GATT) link.
pub(crate) const SHUTDOWN_ACTIVE_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(40);

/// Upper bound on handling [`BackendCommand::Shutdown`]: putting, then the
/// in-flight join, then the launch monitor. Callers joining the backend
/// task must wait at least this long.
pub const SHUTDOWN_BUDGET: Duration = Duration::from_secs(
    // Putting, the unit's final disarm, the in-flight join, the shot store's
    // last write, and the launch monitor's own session.
    4 * SHUTDOWN_DISCONNECT_TIMEOUT.as_secs() + SHUTDOWN_ACTIVE_DISCONNECT_TIMEOUT.as_secs(),
);

/// How long [`BackendCommand::MonitorDelayed`] holds back the device I/O.
const MONITOR_COMMAND_DELAY: Duration = Duration::from_secs(1);

/// Run one shutdown disconnect under `budget`, logging a scannable
/// completion/timeout marker for either outcome.
pub(crate) async fn disconnect_bounded<F: std::future::Future<Output = ()>>(
    name: &str,
    logger: &crate::logger::AppLogger,
    budget: Duration,
    fut: F,
) {
    match tokio::time::timeout(budget, fut).await {
        Ok(()) => logger.info(format!("Shutdown: {name} manager disconnect completed")),
        Err(_) => logger.error(format!(
            "Shutdown: {name} manager disconnect exceeded {budget:?} (wedged) - proceeding without it"
        )),
    }
}

/// Start launch monitor I/O without waiting for it. The first poll happens here
/// rather than on the spawned task, so commands that merely queue something for
/// the device take effect in the order they were sent. Returns the task running
/// the rest, if there is any.
async fn start_io(mut io: MonitorFuture) -> Option<JoinHandle<()>> {
    let first = std::future::poll_fn(|cx| Poll::Ready(io.as_mut().poll(cx))).await;
    first.is_pending().then(|| tokio::spawn(io))
}

/// Counts an ARM the user or the simulator asked for (`UiState::arm_requests`).
fn count_arm_request(ctx: &SharedContext, command: &MonitorCommand) {
    if matches!(
        command,
        MonitorCommand::Arm(ArmIntent::User | ArmIntent::Simulator)
    ) {
        ctx.update_ui(|ui| ui.arm_requests = ui.arm_requests.wrapping_add(1));
    }
}

fn execute(
    ctx: &SharedContext,
    monitor: &MonitorHandle,
    command: MonitorCommand,
) -> Option<MonitorFuture> {
    match monitor.execute(command) {
        Ok(io) => Some(io),
        Err(e) => {
            ctx.logger.warn(format!("Backend: command ignored - {e}"));
            None
        }
    }
}

/// Create the driver for `kind` and make it the active one. `None` if this
/// version has no such driver.
fn create_monitor(
    ctx: &SharedContext,
    registry: &MonitorRegistry,
    kind: LaunchMonitorKind,
) -> Option<(MonitorHandle, UnboundedReceiver<MonitorEvent>)> {
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let services = MonitorServices {
        ctx: ctx.clone(),
        event_tx,
    };
    let (Some(descriptor), Some(monitor)) =
        (registry.descriptor(kind), registry.create(kind, services))
    else {
        ctx.logger
            .error(format!("No driver for launch monitor {kind:?}"));
        return None;
    };
    ctx.logger.debug(format!(
        "Launch monitor: {} by {} ({:?})",
        descriptor.short_name,
        descriptor.vendor,
        monitor.kind()
    ));
    ctx.set_active_monitor(&monitor);
    Some((monitor, event_rx))
}

/// The one-line startup summary: the monitor this run connects to, the
/// Bluetooth adapter state, and the log level in force, so a support log says
/// for itself whether trace was on. No unit data ever reaches it.
fn startup_summary_line(monitor: &str, adapter: &str, level: LogLevel) -> String {
    format!(
        "Diagnostics: launch monitor {monitor}, Bluetooth adapter {adapter}, log level {level:?}"
    )
}

/// Final teardown of `monitor`, after any disconnect that is already running.
async fn shut_down_monitor(
    ctx: &SharedContext,
    monitor: &MonitorHandle,
    inflight_disconnect: &mut Option<JoinHandle<()>>,
) {
    // Decoders first: an active viewer can keep the device's session open.
    let _ = crate::video::kill_all_live_pumps();
    if let Some(video) = monitor.live_video() {
        video.stop_all_streams();
    }
    if let Some(prev) = inflight_disconnect.take() {
        let _ = tokio::time::timeout(SHUTDOWN_DISCONNECT_TIMEOUT, prev).await;
    }
    disconnect_bounded(
        "launch monitor",
        &ctx.logger,
        SHUTDOWN_ACTIVE_DISCONNECT_TIMEOUT,
        monitor.shutdown(),
    )
    .await;
}

async fn handle_monitor_event(
    ctx: &SharedContext,
    open_connect: &mut OpenConnectManager,
    event: MonitorEvent,
) {
    match event {
        MonitorEvent::Shot(msg) => open_connect.send_shot_data(*msg).await,
        MonitorEvent::ShotClipReady(clip) => handle_shot_clip_ready(ctx, clip),
        MonitorEvent::StatusChanged(status) => {
            ctx.update_ui(|ui| {
                ui.lm_armed = Some(status.armed && status.link != MonitorLinkState::Disconnected);
            });
            ctx.set_lm_status(status.text);
            ctx.update_ui(|ui| {
                ui.lm_battery = status.battery;
                ui.lm_rssi = status.rssi;
            });
            ctx.set_lm_charging(status.charging);
            // The unit's own arm state ends the simulator's bookkeeping: a
            // link down or a disarmed unit must not leave "armed" behind, or
            // the next simulator ready would never arm it (simulators do not
            // resend 201 when the unit reconnects).
            if matches!(status.link, MonitorLinkState::Disconnected) {
                open_connect.unit_link_ended();
                // A clip of the current session that has not arrived will
                // never arrive now: those shots read as not received.
                ctx.mark_session_videos_failed();
            } else if !status.armed {
                open_connect.unit_disarmed();
            }
        }
        MonitorEvent::AlignmentRequired if ctx.is_headless() => ctx
            .logger
            .warn("Launch monitor: alignment request ignored - no window to align in"),
        MonitorEvent::AlignmentRequired => ctx.hold_for_alignment(),
        MonitorEvent::Error(e) => ctx.logger.error(format!("Launch monitor: {e}")),
        MonitorEvent::Extension(event) => ctx
            .logger
            .debug(format!("Launch monitor: unhandled {event:?}")),
    }
}

/// Attach a downloaded shot clip (a temporary file) to its shot in `shots/`,
/// then — unless the "After Each Shot" choice is "Don't Show" — prompt the GUI
/// to show it. Runs the blocking store work on the worker pool.
fn handle_shot_clip_ready(ctx: &SharedContext, clip: ShotClipDownload) {
    let open_replay = ctx.get_settings().video.auto_open_shot_replay;
    let ctx = ctx.clone();
    tokio::task::spawn_blocking(move || {
        // Moves the temporary download into `shots/` (and deletes the
        // temp file either way), then offers the replay window. The clip's
        // Impact extras, if the zip carried any, go beside it first.
        let attached = ctx.attach_shot_video(
            clip.shot_id.as_deref(),
            clip.fps,
            &clip.path,
            clip.angle,
            clip.impact_frame,
            crate::state::ClipExtras {
                overlay: clip.overlay.as_ref(),
                details: clip.details.as_deref(),
            },
        );
        if let (true, Some(shot_id)) = (open_replay, attached) {
            ctx.update_ui(|ui| {
                ui.replay_prompt_seq += 1;
                ui.replay_prompt_shot = Some(shot_id);
            });
        }
    });
}

/// What a Search Network run reports to the backend loop: the scan task
/// turns its events into these; the kept connection travels with the answer.
enum NetworkSearchEvent {
    Progress {
        done: usize,
        total: usize,
    },
    Answered {
        addr: String,
        port: u16,
        display: String,
        label: String,
        stream: tokio::net::TcpStream,
    },
    Finished {
        cancelled: bool,
    },
}

/// One Search Network event: the panel's state follows, the kept
/// connections wait for the pick. A cancelled scan keeps nothing open.
fn handle_network_search_event(
    ctx: &SharedContext,
    streams: &mut std::collections::HashMap<String, tokio::net::TcpStream>,
    event: NetworkSearchEvent,
) {
    match event {
        NetworkSearchEvent::Progress { done, total } => {
            ctx.update_ui(|ui| ui.network_search.progress = Some((done, total)));
        }
        NetworkSearchEvent::Answered {
            addr,
            port,
            display,
            label,
            stream,
        } => {
            streams.insert(format!("{addr}:{port}"), stream);
            ctx.update_ui(|ui| {
                ui.network_search
                    .results
                    .push(crate::state::NetworkSearchRow {
                        addr,
                        port,
                        display,
                        label,
                    });
            });
        }
        NetworkSearchEvent::Finished { cancelled } => {
            if cancelled {
                streams.clear();
                ctx.update_ui(|ui| ui.network_search = crate::state::NetworkSearchUi::default());
            } else {
                // The scan is done: the rows wait for the pick and the
                // progress line goes away.
                ctx.update_ui(|ui| {
                    ui.network_search.progress = None;
                    ui.network_search.finished = true;
                });
            }
        }
    }
}

pub async fn run(
    ctx: SharedContext,
    cmd_rx: UnboundedReceiver<BackendCommand>,
    opts: BackendOptions,
) {
    run_with_registry(ctx, cmd_rx, opts, &MonitorRegistry::with_defaults()).await;
}

pub(crate) async fn run_with_registry(
    ctx: SharedContext,
    mut cmd_rx: UnboundedReceiver<BackendCommand>,
    opts: BackendOptions,
    registry: &MonitorRegistry,
) {
    let mut open_connect = OpenConnectManager::new(ctx.clone());
    let putting = PuttingManager::new(ctx.clone());
    let mut web = crate::web::WebManager::new(ctx.clone());

    // A phone-triggered update left the port and connection the page ran on
    // for this run. The marker deletes itself as it is read, so one trigger
    // serves one run even if the new version crash-loops; the saved settings
    // stay as they are, and the saved `Web.Enabled` still wins over the
    // override (the web manager prefers the settings).
    if let Some(marker) =
        crate::update_marker::take_valid(&ctx.data_dir, &updates::current_version_display())
    {
        ctx.set_web_override(Some(crate::state::WebOverride {
            port: marker.port,
            tls: marker.tls,
        }));
        ctx.logger.info(format!(
            "Phone & tablet page: one run on port {} after an update from the phone",
            marker.port
        ));
    }

    let settings = ctx.get_settings();

    // After an update restart the first log line already says so.
    if !ctx.started_by_update() {
        ctx.logger.info("Application Started");
    }

    // One line of hardware identity for log bundles, off the startup path:
    // a slow query (the GPU enumeration, an `lspci` run) must not delay the
    // app, and the line never carries a hostname, user name, serial or path.
    {
        let logger = ctx.logger.clone();
        std::thread::spawn(move || crate::sysinfo::log_once(&logger));
    }

    // Demo knob for screenshots and tests: MLM2PRO_CHARGING_DEMO presets the
    // Home charging badge (charging / full / notcharging / unknown) so the
    // charging states can be seen without a unit. Never set in normal use.
    if let Ok(demo) = std::env::var("MLM2PRO_CHARGING_DEMO") {
        let (battery, charge) = match demo.as_str() {
            "charging" => ("80%".to_string(), ChargeState::Charging),
            "full" => ("100%".to_string(), ChargeState::Full),
            "notcharging" => ("45%".to_string(), ChargeState::NotCharging),
            "unknown" => (String::new(), ChargeState::Unknown),
            other => {
                ctx.logger.warn(format!(
                    "MLM2PRO_CHARGING_DEMO={other} is not a state; ignored"
                ));
                (String::new(), ChargeState::Unknown)
            }
        };
        ctx.update_ui(|ui| {
            ui.lm_battery = battery;
            ui.lm_charging = charge;
        });
    }

    // Demo knob for screenshots: MLM2PRO_WIFI_SCAN_DEMO presets the unit's
    // Wi-Fi scan ("Name:value,Name:value", the unit's own magnitude numbers)
    // so the setup window's dropdown can be seen without a unit. Made-up
    // names only; never set in normal use.
    if let Ok(demo) = std::env::var("MLM2PRO_WIFI_SCAN_DEMO") {
        let scan: Vec<(String, i32)> = demo
            .split(',')
            .filter_map(|entry| {
                let (ssid, value) = entry.split_once(':')?;
                let value = value.trim().parse::<i32>().ok()?;
                Some((ssid.trim().to_string(), value))
            })
            .filter(|(ssid, _)| !ssid.is_empty())
            .collect();
        ctx.update_ui(|ui| ui.mlm2pro_mut().wifi_scan_results = scan);
    }

    // Demo knob for screenshots: MLM2PRO_LINK_WARNING_DEMO ("usb" / "wifi")
    // presets the unstable-connection warning so the Home banner can be seen
    // without a real link drop. The texts match link_quality's notices;
    // never set in normal use.
    if let Ok(demo) = std::env::var("MLM2PRO_LINK_WARNING_DEMO") {
        let (mode, message) = match demo.as_str() {
            "usb" => (
                "usb",
                "USB connection unstable: 3 drops in 10 minutes. Try a different USB port or cable, and avoid hubs or extension cables.",
            ),
            "wifi" => (
                "wifi",
                "Wi-Fi connection unstable: 3 drops in 10 minutes. Move the unit closer to the router or check the Wi-Fi signal.",
            ),
            other => {
                ctx.logger.warn(format!(
                    "MLM2PRO_LINK_WARNING_DEMO={other} is not usb or wifi; ignored"
                ));
                ("", "")
            }
        };
        if !mode.is_empty() {
            ctx.set_link_warning(mode, message);
        }
    }

    let kind = settings.monitors.active_monitor;
    let Some((mut monitor, mut event_rx)) = create_monitor(&ctx, registry, kind) else {
        return;
    };
    // The support line every log should carry: what this run was told to
    // connect to, whether the computer has a Bluetooth adapter to scan with,
    // and the log level in force - a log that looks empty then says for
    // itself whether trace was on. The adapter query runs off the startup
    // path: a slow or broken Bluetooth stack delays nothing, and its answer
    // reaches only this one line.
    {
        let logger = ctx.logger.clone();
        let level = ctx.logger.level();
        let monitor = registry
            .descriptor(kind)
            .map(|d| d.short_name.to_string())
            .unwrap_or_else(|| "?".to_string());
        tokio::spawn(async move {
            let adapter = match crate::ble::BleCentral::default().adapter_present().await {
                Ok(true) => "present",
                Ok(false) => "none",
                // The stack's error text can name the adapter; the line
                // carries no hardware detail beyond its presence.
                Err(_) => "unknown (the Bluetooth stack did not answer)",
            };
            logger.info(startup_summary_line(&monitor, adapter, level));
        });
    }

    let plan = StartupPlan::new(opts);
    if plan.services {
        // May have to wait for the previous version to exit.
        std::thread::spawn(updates::cleanup_old_update_artifacts);
        let logger = ctx.logger.clone();
        std::thread::spawn(move || crate::video::warm_up(&logger));

        // The decode/encode hardware detection runs in the background: the
        // stored result, or a fresh measurement, never blocks startup.
        let ctx_hw = ctx.clone();
        std::thread::spawn(move || crate::video::hardware::ensure_detection(ctx_hw, false));

        // Load persisted shot data off the async worker pool so startup never stalls.
        let ctx_shots = ctx.clone();
        let _ = tokio::task::spawn_blocking(move || ctx_shots.load_shot_store()).await;

        // The master switch decides; auto-start belongs to the Python engine
        // only (the built-in tracker has no Connect to wait for).
        if settings.putting.putting_enabled
            && (settings.putting.use_native_putting || settings.putting.auto_start_putting)
        {
            let p = putting.clone();
            tokio::spawn(async move {
                p.enable().await;
            });
        }

        if settings.open_connect.auto_start_gs_pro {
            let ctx_gs = ctx.clone();
            tokio::task::spawn_blocking(move || {
                ctx_gs.send(if start_simulator_process(&ctx_gs).is_ok() {
                    BackendCommand::ConnectLaunchedGsPro
                } else {
                    BackendCommand::ConnectGsPro
                });
            });
        } else {
            // Non-blocking one-shot attempt: when GSPro is not running yet the
            // app stays usable and shows a clean NOT CONNECTED, not an error.
            open_connect.connect_at_startup();
        }

        open_connect.sync_relay();
        if let Some(message) = web.sync() {
            ctx.show_snackbar(message, 8);
        }
        monitor.start_background_tasks();
    }

    if plan.update_check {
        let current = updates::current_version_display();
        ctx.logger.info(format!("Current version: {current}"));
        if startup_check_due(ctx.get_settings().application_settings.auto_check_updates) {
            start_update_check(&ctx, false);
        } else {
            ctx.logger
                .info("Update check at startup is off (Check for updates automatically)");
        }
    }

    let mut inflight_disconnect: Option<JoinHandle<()>> = None;

    // Search Network: the running scan's handle, the connections it kept
    // (keyed like `SimulatorTarget::connect_addr`) and the events the scan
    // reports. The scan itself never runs unless the user clicks Start.
    let mut search: Option<crate::open_connect::network_search::Search> = None;
    let mut search_streams: std::collections::HashMap<String, tokio::net::TcpStream> =
        std::collections::HashMap::new();
    let (net_tx, mut net_rx) = mpsc::unbounded_channel::<NetworkSearchEvent>();

    // OpenAPI status: the manager is called this often; it runs its full
    // check every 200 ms, and every call while a staged second packet is owed.
    let mut status_tick = tokio::time::interval(std::time::Duration::from_millis(25));
    status_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let cmd = tokio::select! {
            // Shots first: one measured before `Shutdown` still goes out.
            biased;
            Some(event) = event_rx.recv() => {
                handle_monitor_event(&ctx, &mut open_connect, event).await;
                continue;
            }
            Some(event) = net_rx.recv() => {
                handle_network_search_event(&ctx, &mut search_streams, event);
                continue;
            }
            _ = status_tick.tick() => {
                open_connect.status_tick();
                continue;
            }
            cmd = cmd_rx.recv() => cmd,
        };
        let Some(cmd) = cmd else { break };
        match cmd {
            BackendCommand::ConnectGsPro => {
                if !open_connect.is_connected() {
                    open_connect.connect();
                }
            }
            BackendCommand::ConnectLaunchedGsPro => {
                open_connect.connect_when_ready(SIMULATOR_START_PATIENCE);
            }
            BackendCommand::DisconnectGsPro => {
                open_connect.disconnect();
            }
            BackendCommand::ChooseSimulator(target) => {
                open_connect.choose(target);
            }
            BackendCommand::CancelSimulatorChoice => {
                open_connect.cancel_choice();
            }
            BackendCommand::SearchNetworkStart => {
                // A second click cancels the first search: the cancel closes
                // every connection it kept.
                if let Some(old) = search.take() {
                    old.cancel();
                }
                search_streams.clear();
                ctx.update_ui(|ui| {
                    ui.network_search = crate::state::NetworkSearchUi {
                        active: true,
                        progress: None,
                        finished: false,
                        results: Vec::new(),
                    };
                });
                let tx = net_tx.clone();
                search = Some(crate::open_connect::network_search::start(move |event| {
                    use crate::open_connect::network_search::Event;
                    let mapped = match event {
                        Event::Progress { done, total } => {
                            NetworkSearchEvent::Progress { done, total }
                        }
                        Event::Answered(found) => {
                            let display = found.display();
                            match found.stream {
                                Some(stream) => NetworkSearchEvent::Answered {
                                    addr: found.addr.to_string(),
                                    port: found.port,
                                    display,
                                    label: found.label,
                                    stream,
                                },
                                None => return,
                            }
                        }
                        Event::Finished { cancelled } => NetworkSearchEvent::Finished { cancelled },
                    };
                    let _ = tx.send(mapped);
                }));
            }
            BackendCommand::SearchNetworkCancel => {
                if let Some(run) = search.take() {
                    run.cancel();
                }
                search_streams.clear();
                ctx.update_ui(|ui| ui.network_search = crate::state::NetworkSearchUi::default());
            }
            BackendCommand::SearchNetworkChoose { addr, port, label } => {
                // The connection the scan kept runs the session; a row that
                // is already gone (a click right after a cancel) falls back
                // to a normal connect by address.
                let key = format!("{addr}:{port}");
                let stored_addr = addr.clone();
                if let Some(stream) = search_streams.remove(&key) {
                    open_connect.install_preconnected(key, stream);
                }
                let (simulator, _) = crate::open_connect::discovery::by_port(port);
                // The pick is stored as the fixed address, like typing it
                // in: the Simulator choice moves to the port's named
                // simulator too, so the client treats the address as fixed
                // instead of searching past it. The marker tells the client
                // the settings write below is this pick, so its run on the
                // kept socket is not torn down.
                let choice = crate::open_connect::discovery::simulator_choice_for_port(port);
                open_connect.note_settings_pick(choice, stored_addr.clone(), port);
                open_connect.choose(crate::open_connect::SimulatorTarget {
                    simulator,
                    label,
                    addr,
                    port,
                    owner_pid: 0,
                });
                // The picked connection is the one that runs: the rest of
                // the scan closes with it.
                if let Some(run) = search.take() {
                    run.cancel();
                }
                search_streams.clear();
                ctx.update_ui(|ui| ui.network_search = crate::state::NetworkSearchUi::default());
                ctx.update_settings(|s| {
                    s.open_connect.simulator = choice;
                    s.open_connect.gs_pro_ip = stored_addr;
                    s.open_connect.gs_pro_port = port;
                });
            }
            BackendCommand::SendShot(msg) => {
                // The source rules decide; a made-up shot is a test shot.
                // Pureplay's written permission refuses test shots and
                // relay shots whatever Tournament Mode says; launch-monitor
                // shots always pass both rulesets.
                let source = if msg.provenance.made_up {
                    ShotSource::TestShot
                } else {
                    ShotSource::LaunchMonitor
                };
                if ctx.tournament_refuse(source) || ctx.pureplay_refuse(source) {
                    continue;
                }
                open_connect.send_shot_data(*msg).await;
            }
            BackendCommand::SendSimulatorStatus(ready, ball) => {
                open_connect.send_status_now(ready, ball);
            }
            BackendCommand::SendRawOpenConnectJson(json) => {
                if ctx.tournament_refuse(ShotSource::Relay)
                    || ctx.pureplay_refuse(ShotSource::Relay)
                {
                    continue;
                }
                open_connect.relay_outgoing_message(json);
            }
            BackendCommand::SendTestShot => {
                if ctx.tournament_refuse(ShotSource::TestShot)
                    || ctx.pureplay_refuse(ShotSource::TestShot)
                {
                    continue;
                }
                let pretend = ctx.get_settings().open_connect.pretend_sgo;
                let shot_num = ctx.next_shot_number();
                let msg = OpenConnectApiMessage::random_test_shot(shot_num, pretend);
                open_connect.send_shot_data(msg).await;
            }
            BackendCommand::StartGsPro => {
                let ctx_gs = ctx.clone();
                tokio::task::spawn_blocking(move || {
                    match start_simulator_process(&ctx_gs) {
                        Ok(()) => ctx_gs.send(BackendCommand::ConnectLaunchedGsPro),
                        Err(failure) => {
                            // The reason goes to the user, not only to the log:
                            // without it a failed Start looks like a dead button.
                            let message =
                                failure.message(ctx_gs.get_settings().open_connect.simulator);
                            ctx_gs.show_snackbar(message, 8);
                        }
                    }
                });
            }
            BackendCommand::Monitor(MonitorCommand::Disconnect) => {
                // The sender's location was logged by `SharedContext::send`;
                // this line marks where the backend acts on it.
                ctx.logger.info(format!(
                    "Disconnect: ending the {:?} session (Disconnect command)",
                    monitor.kind()
                ));
                // Kill every local ffmpeg RTSP decoder BEFORE device-side
                // teardown starts: an active viewer can keep the device's
                // session open.
                let killed = crate::video::kill_all_live_pumps();
                if killed > 0 {
                    ctx.logger
                        .info(format!("Disconnect: killed {killed} live RTSP decoder(s)"));
                }
                if let Some(prev) = inflight_disconnect.take() {
                    // Bounded: a wedged earlier disconnect must not freeze
                    // the command loop (and with it every later command).
                    let _ = tokio::time::timeout(SHUTDOWN_DISCONNECT_TIMEOUT, prev).await;
                }
                inflight_disconnect = start_io(monitor.disconnect()).await;
            }
            BackendCommand::Monitor(command) => {
                count_arm_request(&ctx, &command);
                // A manual ARM or a disarm ends the simulator's hold on the
                // arm: the simulator-gone grace must never override it.
                if matches!(
                    command,
                    MonitorCommand::Arm(ArmIntent::User) | MonitorCommand::Disarm
                ) {
                    ctx.set_simulator_armed(false);
                }
                if let Some(io) = execute(&ctx, &monitor, command) {
                    start_io(io).await;
                }
            }
            BackendCommand::MonitorDelayed(command) => {
                count_arm_request(&ctx, &command);
                if matches!(
                    command,
                    MonitorCommand::Arm(ArmIntent::User) | MonitorCommand::Disarm
                ) {
                    ctx.set_simulator_armed(false);
                }
                if let Some(io) = execute(&ctx, &monitor, command) {
                    let target = Arc::downgrade(&monitor);
                    tokio::spawn(async move {
                        sleep(MONITOR_COMMAND_DELAY).await;
                        // Not if another monitor has taken over meanwhile.
                        if target.strong_count() > 0 {
                            io.await;
                        }
                    });
                }
            }
            BackendCommand::PuttingEnable => {
                let p = putting.clone();
                tokio::spawn(async move {
                    p.enable().await;
                });
            }
            BackendCommand::PuttingDisable => {
                let p = putting.clone();
                tokio::spawn(async move {
                    p.disable().await;
                });
            }
            BackendCommand::StartPutting => {
                let p = putting.clone();
                tokio::spawn(async move {
                    p.start_putting().await;
                });
            }
            BackendCommand::StopPutting => {
                let p = putting.clone();
                tokio::spawn(async move {
                    p.stop_putting(false).await;
                });
            }
            BackendCommand::PuttingToggleAutoClose => {
                let p = putting.clone();
                tokio::spawn(async move {
                    p.toggle_auto_close().await;
                });
            }
            BackendCommand::SubmitNativePutt {
                putt,
                bypass_club_check,
            } => {
                putting.submit_native_putt(&putt, bypass_club_check);
            }
            BackendCommand::AttachPuttReplay(clip) => {
                let ctx_clip = ctx.clone();
                tokio::task::spawn_blocking(move || attach_putt_replay(&ctx_clip, &clip));
            }
            // Drivers normally deliver clips as `MonitorEvent::ShotClipReady`;
            // this keeps a direct send working the same way.
            BackendCommand::ShotClipReady(clip) => handle_shot_clip_ready(&ctx, clip),
            BackendCommand::ShotImpactZipReady { shot_id, path } => {
                let ctx = ctx.clone();
                tokio::task::spawn_blocking(move || {
                    ctx.attach_shot_impact_zip(shot_id.as_deref(), &path);
                });
            }
            BackendCommand::RefreshSessions => {
                let ctx = ctx.clone();
                tokio::task::spawn_blocking(move || ctx.refresh_sessions());
            }
            BackendCommand::ShowSession(id) => {
                let ctx = ctx.clone();
                tokio::task::spawn_blocking(move || ctx.show_session(id));
            }
            BackendCommand::ClearShots { delete_files } => {
                let ctx = ctx.clone();
                tokio::task::spawn_blocking(move || {
                    ctx.clear_shots(delete_files);
                    ctx.refresh_sessions();
                });
            }
            BackendCommand::DeleteSession { id, shots } => {
                let ctx = ctx.clone();
                tokio::task::spawn_blocking(move || {
                    ctx.delete_session(&id, shots);
                    ctx.refresh_sessions();
                });
            }
            BackendCommand::SettingsUpdated => {
                // The tablet page follows its setting and port live. This is
                // the only place the web manager is touched, so an off page
                // has no listener and no task.
                if let Some(message) = web.sync() {
                    ctx.show_snackbar(message, 8);
                }
                // Tournament Mode follows the setting, unless a recorded
                // round holds it on; the relay warning follows both.
                ctx.refresh_tournament();
                ctx.refresh_relay_unverified();
                open_connect.on_settings_updated();
                let p = putting.clone();
                tokio::spawn(async move {
                    p.apply_settings().await;
                });

                let kind = ctx.get_settings().monitors.active_monitor;
                if kind == monitor.kind() {
                    monitor.settings_changed().await;
                    ctx.set_monitor_capabilities(*monitor.capabilities());
                    continue;
                }
                let Some(descriptor) = registry.descriptor(kind) else {
                    ctx.logger
                        .error(format!("No driver for launch monitor {kind:?}"));
                    continue;
                };
                ctx.logger
                    .info(format!("Switching to {}", descriptor.display_name));
                ctx.set_lm_status(format!("SWITCHING TO {}", descriptor.short_name));
                shut_down_monitor(&ctx, &monitor, &mut inflight_disconnect).await;
                // What it measured still counts, what it says about itself does not.
                while let Ok(event) = event_rx.try_recv() {
                    if matches!(
                        event,
                        MonitorEvent::Shot(_) | MonitorEvent::ShotClipReady(_)
                    ) {
                        handle_monitor_event(&ctx, &mut open_connect, event).await;
                    }
                }
                ctx.reset_monitor_state(descriptor);
                let Some(next) = create_monitor(&ctx, registry, kind) else {
                    continue;
                };
                (monitor, event_rx) = next;
                if monitor.capabilities().player_sync {
                    monitor.sync_player(&ctx.current_club(), &ctx.current_handed());
                }
                if plan.services {
                    monitor.start_background_tasks();
                }
                // Rapsodo Auto switched inside a connection attempt: the new
                // driver carries it on, Auto-Connect or not.
                if ctx.take_auto_switch_connect(kind) {
                    ctx.logger.info(format!(
                        "Auto: {} connects for the attempt that found it",
                        descriptor.short_name
                    ));
                    tokio::spawn(monitor.connect());
                }
                open_connect.rearm_monitor();
            }
            BackendCommand::CheckForUpdates => start_update_check(&ctx, true),
            BackendCommand::InstallUpdate => start_update_install(&ctx, false),
            BackendCommand::PhoneInstallUpdate { version } => {
                // The page sent the tag it saw; if what is available moved on
                // since, installing the old one is refused (K1).
                let offered =
                    ctx.read_ui(|ui| ui.available_update.as_ref().map(|u| u.tag_name.clone()));
                match offered {
                    Some(tag) if updates::same_version(&tag, &version) => {
                        start_update_install(&ctx, true);
                    }
                    Some(tag) => {
                        // An install already in flight keeps its own state;
                        // the refusal is for a quiet updater only.
                        if !ctx.read_ui(|ui| ui.update_install_state.is_busy()) {
                            ctx.set_update_install_state(UpdateInstallState::Error(format!(
                                "The update available changed since the page loaded ({tag}). Check for updates again."
                            )));
                        }
                    }
                    None => {
                        if !ctx.read_ui(|ui| ui.update_install_state.is_busy()) {
                            ctx.set_update_install_state(UpdateInstallState::Error(
                                "No update is available right now. Check for updates again."
                                    .to_string(),
                            ));
                        }
                    }
                }
            }
            BackendCommand::ClearWebOverride => {
                ctx.set_web_override(None);
                if let Some(message) = web.sync() {
                    ctx.logger.warn(message);
                }
            }
            BackendCommand::Shutdown => {
                // Release any key the controller holds before the teardown:
                // a normal exit is covered by RemoteController::drop, and
                // disconnect()'s set_simulator(None) releases through the
                // remote sync — but the crash/kill path this guards must not
                // lean on either. The marker is the scannable proof it ran.
                ctx.remote_release_all();
                ctx.logger.info("Shutdown: remote keys released");
                let _ = crate::video::kill_all_live_pumps();
                web.shutdown().await;
                let _ = tokio::time::timeout(SHUTDOWN_DISCONNECT_TIMEOUT, putting.shutdown()).await;
                open_connect.stop_relay();
                open_connect.disconnect();
                // `disconnect` queued the unit's Disarm (and the withdrawal
                // of a pending re-arm) on this very channel, behind the
                // Shutdown just dequeued: the loop ends here, so they would
                // never run and a closed app left an armed unit. Run them
                // now, before the monitor is torn down.
                while let Ok(queued) = cmd_rx.try_recv() {
                    let command = match queued {
                        BackendCommand::Monitor(c) | BackendCommand::MonitorDelayed(c)
                            if matches!(
                                c,
                                MonitorCommand::Disarm | MonitorCommand::CancelPendingArm
                            ) =>
                        {
                            c
                        }
                        _ => continue,
                    };
                    if matches!(command, MonitorCommand::Disarm) {
                        ctx.set_simulator_armed(false);
                    }
                    if let Some(io) = execute(&ctx, &monitor, command) {
                        let _ = tokio::time::timeout(SHUTDOWN_DISCONNECT_TIMEOUT, io).await;
                    }
                }
                shut_down_monitor(&ctx, &monitor, &mut inflight_disconnect).await;
                // Every shot written so far is on disk before the process
                // goes on to the update or the exit (within a bound: a stuck
                // writer must not hold the exit), and so is every log line
                // the teardown produced.
                ctx.drain_shot_store_within(SHUTDOWN_DISCONNECT_TIMEOUT);
                // Clips the user chose not to keep go with the run.
                if ctx.get_settings().video.dont_keep_videos {
                    ctx.apply_retention_at_boundary(true);
                }
                ctx.logger.flush_now();
                break;
            }
        }
    }
}

/// Look for a newer release in the background. Nobody waits for the check at
/// startup, so unlike one `requested` by the user it only speaks up if there is
/// an update — or, when the user asked, why the channel has nothing to offer.
/// The check at startup runs only while "Check for updates automatically" is
/// on; the manual check (`CheckForUpdates`) never asks.
fn startup_check_due(auto_check_updates: bool) -> bool {
    auto_check_updates
}

fn start_update_check(ctx: &SharedContext, requested: bool) {
    if !ctx.begin_update_check() {
        return;
    }
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let channel = ctx.read_ui(|ui| ui.settings.application_settings.effective_update_channel());
        let result =
            updates::check_for_updates("DuwayneF", "MLM2PRO-BT-APP", channel, &ctx.logger).await;
        let outcome = match result {
            Ok(updates::ChannelCheck::Update(update)) => {
                ctx.update_ui(|ui| {
                    ui.available_update = Some(update);
                    ui.update_outcome = None;
                    ui.update_install_state = UpdateInstallState::Idle;
                });
                ctx.show_snackbar("Application update available, click button on menu bar", 5);
                return;
            }
            Ok(updates::ChannelCheck::UpToDate) => UpdateOutcome::UpToDate,
            Ok(updates::ChannelCheck::NoReleaseOnChannel) => UpdateOutcome::NoReleaseOnChannel,
            Err(e) => {
                ctx.logger.warn(format!("Update check failed: {e}"));
                ctx.set_update_install_state(if requested {
                    UpdateInstallState::Error(format!("Could not check for updates: {e}"))
                } else {
                    UpdateInstallState::Idle
                });
                return;
            }
        };
        ctx.update_ui(|ui| {
            ui.available_update = None;
            ui.update_outcome = Some(outcome);
            ui.update_install_state = UpdateInstallState::Idle;
        });
        if requested {
            let message = match outcome {
                UpdateOutcome::UpToDate => "You have the newest version.",
                // An empty channel is not "up to date": the app says so.
                UpdateOutcome::NoReleaseOnChannel => "No stable release yet.",
            };
            ctx.show_snackbar(message, 5);
        }
    });
}

/// Write the one-run web marker for a phone-triggered install that succeeded:
/// the port and connection the page ran on, so the run after the restart
/// serves the page again even when the saved setting is off (K3). Only the
/// phone path reaches this; a desktop install writes no marker.
pub(crate) fn write_marker_for_phone(ctx: &SharedContext, tag: &str) {
    ctx.set_phone_update_pending(false);
    let web = ctx.get_settings().web;
    let (port, tls) = match ctx.web_override() {
        Some(override_) => (override_.port, override_.tls),
        None => (web.port, web.tls),
    };
    match crate::update_marker::write(&ctx.data_dir, port, tls, tag) {
        Ok(()) => ctx.logger.info(format!(
            "Update installed from the phone; the page will run on port {port} for one run"
        )),
        Err(e) => ctx
            .logger
            .warn(format!("Could not write the update marker: {e}")),
    }
}

/// Install the available update in the background, then have the GUI close.
/// `main` starts the new version once everything is shut down.
fn start_update_install(ctx: &SharedContext, from_phone: bool) {
    let Some(update) = ctx.begin_update_install() else {
        // Busy or nothing installable: nothing starts, and an install that
        // is already running keeps its own phone flag.
        return;
    };
    // Set only for an install that really started, so a refused or duplicate
    // request neither leaves the flag behind nor clears a running one's.
    if from_phone {
        ctx.set_phone_update_pending(true);
    }
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let progress_ctx = ctx.clone();
        let progress = move |state| progress_ctx.set_update_install_state(state);
        match updates::download_and_install_update(&update, progress, &ctx.logger).await {
            Ok(()) => {
                // A phone-triggered install leaves the page's port and
                // connection for the run after this one (K3). The marker is
                // written only here: a failed install keeps running with no
                // marker, exactly as the phone page reports.
                if ctx.phone_update_pending() {
                    write_marker_for_phone(&ctx, &update.tag_name);
                }
                ctx.show_snackbar("Update installed, restarting...", 10);
                ctx.update_ui(|ui| {
                    ui.update_install_state = UpdateInstallState::Restarting;
                    ui.should_exit = true;
                });
            }
            Err(e) => {
                ctx.logger.error(format!("Update failed: {e}"));
                ctx.show_snackbar(format!("Update failed: {e}"), 8);
                // The install failed and keeps running: no marker is written,
                // so the phone's pending flag ends here — a later desktop
                // success must not be read as the phone's.
                ctx.set_phone_update_pending(false);
                ctx.set_update_install_state(UpdateInstallState::Error(e));
            }
        }
    });
}

/// Stores the clip with its putt and deletes the temporary file in any case.
fn attach_putt_replay(ctx: &SharedContext, clip: &PuttClip) {
    match ctx.attach_putt_video(clip) {
        Ok(Some(name)) => ctx.logger.info(format!("Putt replay saved as {name}")),
        Ok(None) => ctx
            .logger
            .info("Putt replay discarded: the putt was not recorded"),
        Err(e) => ctx.logger.error(format!("Putt replay not saved: {e}")),
    }
    if let Err(e) = std::fs::remove_file(&clip.path) {
        ctx.logger.warn(format!(
            "Cannot delete temporary putt replay {}: {e}",
            clip.path.display()
        ));
    }
}

/// Why starting the simulator program failed. The log and the snackbar
/// share one text per reason, and every mapping here is pure so the Linux
/// tests can pin them all (os error 740 included).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimulatorStartFailure {
    /// The program path setting is empty.
    EmptyPath,
    /// The path points at nothing.
    MissingFile,
    /// A `.lnk`/`.url` shortcut: it cannot be started directly.
    Shortcut,
    /// The program asks for administrator rights (Windows os error 740).
    NeedsAdmin,
    /// Anything else that went wrong while starting it.
    Other(String),
}

impl SimulatorStartFailure {
    /// The text the user sees (and the log carries) for this failure.
    pub fn message(&self, choice: crate::settings::Simulator) -> String {
        let name = choice.label();
        match self {
            Self::EmptyPath => format!(
                "The {name} application path is empty — pick the program file in Settings > Simulator."
            ),
            Self::MissingFile => format!(
                "The {name} application does not exist — the path in Settings > Simulator points nowhere."
            ),
            Self::Shortcut => "Pick the simulator's .exe file, not a shortcut (Steam shortcuts can't be started directly)".to_string(),
            Self::NeedsAdmin => "This simulator needs administrator rights — start it yourself or run this app as administrator.".to_string(),
            Self::Other(error) => format!("Error starting the {name}: {error}"),
        }
    }
}

/// A Windows shell shortcut. CreateProcess cannot run `.lnk`/`.url` files,
/// and the app never opens them through the shell (external opens go
/// through [`crate::external`] only), so they are refused with a clear
/// message instead of tried. The check is platform-neutral: a plain command
/// cannot start a shortcut on any OS.
fn is_shortcut(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some(ext) if ext.eq_ignore_ascii_case("lnk") || ext.eq_ignore_ascii_case("url")
    )
}

/// Maps a spawn error onto the failure the user should see: Windows
/// `ERROR_ELEVATION_REQUIRED` (740) asks for admin rights, everything else
/// reports the error itself.
fn spawn_failure(error: &std::io::Error) -> SimulatorStartFailure {
    if error.raw_os_error() == Some(740) {
        SimulatorStartFailure::NeedsAdmin
    } else {
        SimulatorStartFailure::Other(error.to_string())
    }
}

/// Returns whether it was started, or the reason it was not.
fn start_simulator_process(ctx: &SharedContext) -> Result<(), SimulatorStartFailure> {
    let settings = ctx.get_settings();
    let choice = settings.open_connect.simulator;
    // Quotes from "Copy as path" never reach the check or the launch.
    let exe_path = crate::settings::clean_program_path(&settings.open_connect.gs_pro_exe);
    let name = choice.label();
    if exe_path.trim().is_empty() {
        let failure = SimulatorStartFailure::EmptyPath;
        ctx.logger.warn(failure.message(choice));
        return Err(failure);
    }

    let path = Path::new(&exe_path);
    // The logger has no path-redaction helper, so only the file name and
    // extension reach the log, never the user folder.
    let file = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "<no file name>".to_string());
    ctx.logger
        .info(format!("Starting the {name} application: {file}"));
    if !path.exists() {
        let failure = SimulatorStartFailure::MissingFile;
        ctx.logger.warn(failure.message(choice));
        return Err(failure);
    }
    if is_shortcut(path) {
        ctx.logger.warn(format!(
            "The {name} application is a shortcut ({file}); it cannot be started directly."
        ));
        return Err(SimulatorStartFailure::Shortcut);
    }

    let mut cmd = Command::new(path);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            cmd.current_dir(parent);
        }
    }

    match cmd.spawn() {
        Ok(_) => {
            ctx.logger.info(format!("{name} Started"));
            Ok(())
        }
        Err(e) => {
            ctx.logger
                .error(format!("Error starting the {name} process: {e}"));
            Err(spawn_failure(&e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2pro::{ConnectionMode, Mlm2ProContext};
    use crate::launch_monitor::{
        ArmIntent, ChargeState, LaunchMonitor, MonitorCapabilities, MonitorDescriptor,
        MonitorError, MonitorExtension, MonitorStatus,
    };
    use std::time::Instant;
    use tokio::io::AsyncReadExt;

    /// A data folder that removes itself when the test ends — **also when it
    /// panics**. The guard comes first so callers bind it first: it drops
    /// last, after everything that uses the folder.
    fn temp_test_dir(tag: &str) -> (crate::testdirs::TempDirGuard, std::path::PathBuf) {
        let guard = crate::testdirs::TempDirGuard::new(&format!("backend-{tag}"));
        let dir = guard.path().to_path_buf();
        (guard, dir)
    }

    fn read_app_log(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("appLog.log")).unwrap_or_default()
    }

    /// DEF-08: `Shutdown` must invoke disconnect teardown for BOTH managers
    /// even when the active mode designates only one of them — neither manager
    /// is skipped (baseline `9c11437:src/backend.rs` parity). Verified via the
    /// scannable shutdown markers + the Bluetooth manager's own teardown log.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_disconnects_both_managers() {
        let (_guard, dir) = temp_test_dir("def08-both");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.connection_mode = ConnectionMode::ThirdPartyBle;
        });

        let run = tokio::spawn(run(
            ctx.clone(),
            rx,
            BackendOptions {
                headless: true,
                disconnect_only: true,
            },
        ));
        // Let the run loop initialize, then shut it down.
        tokio::time::sleep(Duration::from_millis(100)).await;
        ctx.send(BackendCommand::Shutdown);
        tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .expect("run() must exit on Shutdown")
            .unwrap();

        let log = read_app_log(&dir);
        // Active manager (Bluetooth) ran its own full teardown...
        assert!(
            log.contains("Disconnected and cleaned up resources."),
            "active Bluetooth manager teardown marker missing from appLog"
        );
        // ...and the inactive manager (NativeWifi) was disconnected too.
        assert!(
            log.contains("Shutdown: NativeWifi manager disconnect completed"),
            "inactive NativeWifi manager must not be skipped on shutdown; appLog tail: {}",
            log.lines().rev().take(6).collect::<Vec<_>>().join(" | ")
        );
    }

    /// DEF-08: a wedged manager disconnect must not stall exit: its budget
    /// expires, the timeout is logged, and shutdown moves on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_disconnect_bounded_gives_up_on_wedged_manager() {
        let (_guard, dir) = temp_test_dir("def08-wedged");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);

        const BUDGET: Duration = Duration::from_millis(200);
        let start = Instant::now();
        disconnect_bounded(
            "WedgedManager",
            &ctx.logger,
            BUDGET,
            std::future::pending::<()>(),
        )
        .await;
        let elapsed = start.elapsed();

        assert!(
            elapsed >= BUDGET,
            "bounded disconnect must honor the full budget before giving up (took {elapsed:?})"
        );
        assert!(
            elapsed < BUDGET + Duration::from_secs(2),
            "bounded disconnect must give up promptly at the budget (took {elapsed:?})"
        );
        // The file thread writes asynchronously: flush before reading.
        ctx.logger.flush_now();
        let log = read_app_log(&dir);
        assert!(log.contains("Shutdown: WedgedManager manager disconnect exceeded"));
    }

    /// C3-3: `Shutdown` releases the keys the remote controller holds. The
    /// effect below is also reached through `disconnect()`'s
    /// `set_simulator(None)` → remote sync (a held key always has a target,
    /// so the sync releases it) and through `RemoteController::drop`; the
    /// explicit release at the top of the arm is the crash/kill-path proof,
    /// and the scannable marker is what pins that it ran.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_releases_a_held_remote_key() {
        use crate::remote::cards::{CardColor, CardSize, HoldMode, ResolvedCard};
        use crate::remote::inject::fakes::{FakeClock, FakeInjector};
        use crate::remote::inject::KeyStep;
        use crate::remote::settings::RemoteSettings;
        use crate::remote::{KeyCombo, KeyTok, RemoteController};

        let (_guard, dir) = temp_test_dir("c3-3-shutdown");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);

        let clock = FakeClock::default();
        let inj = FakeInjector::new(clock);
        let events = inj.events();
        let ctrl = Arc::new(RemoteController::spawn(Box::new(inj)).expect("thread"));
        ctx.set_remote_for_test(ctrl.clone());
        let settings = RemoteSettings {
            enabled: true,
            ..Default::default()
        };
        ctrl.update(
            &settings,
            Some(&crate::remote::ConnectionInfo {
                local: true,
                pid: 42,
                label: "GSPro".to_string(),
            }),
        );
        let _ = ctrl.held_action(); // Round trip: the update went through.
        let hold = ResolvedCard {
            action: "fast_forward".to_string(),
            group: "g".to_string(),
            label: "Fast forward".to_string(),
            icon: "mulligan".to_string(),
            show_label: true,
            size: CardSize::Small,
            color: CardColor::None,
            key: Some(KeyCombo::parse("space").expect("key")),
            double_tap: None,
            hold: HoldMode::KeepDown,
            changed: false,
        };
        ctrl.press(&hold).unwrap();
        let _ = ctrl.held_action();
        assert_eq!(
            ctrl.held_action().as_deref(),
            Some("fast_forward"),
            "the hold must be in effect before the shutdown"
        );

        let run = tokio::spawn(run(
            ctx.clone(),
            rx,
            BackendOptions {
                headless: true,
                disconnect_only: true,
            },
        ));
        tokio::time::sleep(Duration::from_millis(100)).await;
        ctx.send(BackendCommand::Shutdown);
        tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .expect("run() must exit on Shutdown")
            .unwrap();

        // The key held at shutdown time is released, not left down.
        assert_eq!(
            ctrl.held_action(),
            None,
            "shutdown left the remote key held"
        );
        assert!(
            events
                .steps()
                .iter()
                .any(|(step, up)| *up && *step == KeyStep::Key(KeyTok::Space)),
            "the held space key was never released: {:?}",
            events.steps()
        );
        // And the explicit release ran: the scannable marker (the effect
        // above is also reachable through disconnect()'s remote sync, so the
        // marker is what pins the Shutdown-arm call itself).
        let log = read_app_log(&dir);
        assert!(
            log.contains("Shutdown: remote keys released"),
            "the Shutdown-arm release did not run; appLog tail: {}",
            log.lines().rev().take(6).collect::<Vec<_>>().join(" | ")
        );
    }

    /// C3-8: a phone install request that could not start (the updater is
    /// busy) leaves no pending flag behind, or a later desktop install
    /// success would be read as the phone's and write its marker — serving
    /// the page the next run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_busy_updater_clears_the_phone_pending_flag() {
        let (_guard, dir) = temp_test_dir("c3-8-busy");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir, tx);
        // The updater is busy: begin_update_install refuses to start.
        ctx.set_update_install_state(UpdateInstallState::Downloading {
            downloaded: 0,
            total: None,
        });
        assert!(!ctx.phone_update_pending());

        start_update_install(&ctx, true);

        assert!(
            !ctx.phone_update_pending(),
            "a request that could not start leaves no phone flag behind"
        );
        // A running phone install keeps its flag when a duplicate is refused.
        ctx.set_phone_update_pending(true);
        start_update_install(&ctx, true);
        assert!(ctx.phone_update_pending());
    }

    /// C3-8: a failed install leaves no pending flag behind, for the same
    /// reason. The update carries no archive name for this computer, so the
    /// download is refused before any network is touched.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_install_clears_the_phone_pending_flag() {
        let (_guard, dir) = temp_test_dir("c3-8-err");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir, tx);
        // Self-updateable (the urls are there) but no archive name: the
        // download refuses before the network.
        let update = crate::updates::UpdateInfo {
            tag_name: "v9.9.9".to_string(),
            html_url: "https://example.test/r".to_string(),
            asset_name: None,
            asset_url: Some("https://example.test/a".to_string()),
            sha256sums_url: Some("https://example.test/s".to_string()),
            body: None,
            is_prerelease: false,
        };
        ctx.update_ui(|ui| ui.available_update = Some(update));

        start_update_install(&ctx, true);

        // The install fails into the Error state, and the flag ends with it.
        let deadline = Instant::now() + Duration::from_secs(5);
        let state = loop {
            let state = ctx.read_ui(|ui| ui.update_install_state.clone());
            if matches!(state, UpdateInstallState::Error(_)) || Instant::now() >= deadline {
                break state;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(
            matches!(state, UpdateInstallState::Error(_)),
            "the install must fail into the Error state, got {state:?}"
        );
        assert!(
            !ctx.phone_update_pending(),
            "a failed install leaves no phone flag behind"
        );
    }

    /// C3-8: a phone install request whose version no longer matches (or has
    /// no update at all) refuses a *quiet* updater, but must not overwrite an
    /// install already in flight with an Error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stale_phone_request_leaves_an_in_flight_install_alone() {
        let (_guard, dir) = temp_test_dir("c3-8-guard");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        // An update is on offer, and an install of it is in flight.
        let update = crate::updates::UpdateInfo {
            tag_name: "v2.0.5".to_string(),
            html_url: "https://example.test/r".to_string(),
            asset_name: Some("archive".to_string()),
            asset_url: Some("https://example.test/a".to_string()),
            sha256sums_url: Some("https://example.test/s".to_string()),
            body: None,
            is_prerelease: false,
        };
        ctx.update_ui(|ui| ui.available_update = Some(update));
        ctx.set_update_install_state(UpdateInstallState::Downloading {
            downloaded: 0,
            total: None,
        });

        let run = tokio::spawn(run(
            ctx.clone(),
            rx,
            BackendOptions {
                headless: true,
                disconnect_only: true,
            },
        ));
        // Both commands queue on the channel; the loop takes them in order,
        // so the stale request is handled before the shutdown ends the run.
        ctx.send(BackendCommand::PhoneInstallUpdate {
            version: "v9.9.9".to_string(),
        });
        ctx.send(BackendCommand::Shutdown);
        tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .expect("run() must exit on Shutdown")
            .unwrap();

        let state = ctx.read_ui(|ui| ui.update_install_state.clone());
        assert!(
            !matches!(state, UpdateInstallState::Error(_)),
            "the in-flight install keeps its state, not an Error: {state:?}"
        );
    }

    /// Turning the gate off in Settings while a session waits for alignment
    /// releases it; so does an explicit ARM.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn alignment_hold_is_released_by_settings_or_arm() {
        let (_guard, dir) = temp_test_dir("align-release");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
            s.video.alignment_gate_enabled = true;
        });
        let backend = tokio::spawn(run(
            ctx.clone(),
            rx,
            BackendOptions {
                headless: true,
                disconnect_only: true,
            },
        ));
        let released = || async {
            let deadline = Instant::now() + Duration::from_secs(5);
            while ctx.awaiting_alignment() && Instant::now() < deadline {
                sleep(Duration::from_millis(10)).await;
            }
            !ctx.awaiting_alignment()
        };

        ctx.begin_alignment_hold();
        ctx.update_settings(|s| s.video.auto_download_shot_videos = false);
        sleep(Duration::from_millis(200)).await;
        assert!(ctx.awaiting_alignment(), "unrelated settings keep the hold");
        ctx.send(MonitorCommand::Arm(ArmIntent::Simulator));
        ctx.send(MonitorCommand::Arm(ArmIntent::AlignmentPreview));
        sleep(Duration::from_millis(200)).await;
        assert!(ctx.awaiting_alignment(), "automatic ARMs keep the hold");
        ctx.send(MonitorCommand::Arm(ArmIntent::User));
        assert!(released().await);

        ctx.begin_alignment_hold();
        ctx.update_settings(|s| s.video.alignment_gate_enabled = false);
        assert!(released().await);

        ctx.send(BackendCommand::Shutdown);
        backend.await.unwrap();
        let log = read_app_log(&dir);
        assert_eq!(
            log.matches("gate turned off while waiting").count(),
            1,
            "{log}"
        );
    }

    /// A unit link down through the event loop ends the simulator's armed
    /// bookkeeping and forgets the remembered ready, so the next 201 can arm
    /// it again - the simulators do not resend it when the unit reconnects.
    #[tokio::test]
    async fn unit_link_down_resets_the_simulator_bookkeeping() {
        let (_guard, dir) = temp_test_dir("unit-link-down");
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir, cmd_tx);
        let mut mgr = OpenConnectManager::new(ctx.clone());
        ctx.remember_simulator_ready_dropped();
        handle_monitor_event(
            &ctx,
            &mut mgr,
            MonitorEvent::StatusChanged(MonitorStatus {
                link: MonitorLinkState::Disconnected,
                armed: false,
                text: "Disconnected".into(),
                battery: String::new(),
                charging: ChargeState::Unknown,
                rssi: String::new(),
                firmware: String::new(),
                ..MonitorStatus::default()
            }),
        )
        .await;
        assert!(
            !ctx.take_simulator_ready_dropped(),
            "a unit link down forgets the remembered ready"
        );
    }

    /// A driver that only logs, standing in for a product this file knows
    /// nothing about.
    struct FakeMonitor(MonitorServices);

    static FAKE_CAPS: MonitorCapabilities = MonitorCapabilities {
        live_video: true,
        ..MonitorCapabilities::NONE
    };

    impl FakeMonitor {
        fn note(&self, what: &str) -> MonitorFuture {
            self.0.ctx.logger.info(format!("fake: {what} requested"));
            let (logger, what) = (self.0.ctx.logger.clone(), what.to_string());
            Box::pin(async move { logger.info(format!("fake: {what} sent")) })
        }
    }

    impl LaunchMonitor for FakeMonitor {
        fn kind(&self) -> LaunchMonitorKind {
            LaunchMonitorKind::default()
        }
        fn capabilities(&self) -> &'static MonitorCapabilities {
            &FAKE_CAPS
        }
        fn status(&self) -> MonitorStatus {
            MonitorStatus {
                text: "FAKE".into(),
                ..MonitorStatus::default()
            }
        }
        fn start_background_tasks(&self) {}
        fn connect(&self) -> MonitorFuture {
            let shot = OpenConnectApiMessage::random_test_shot(77, false);
            let _ = self.0.event_tx.send(MonitorEvent::Shot(Box::new(shot)));
            self.note("connect")
        }
        fn disconnect(&self) -> MonitorFuture {
            self.note("disconnect")
        }
        fn arm(&self, intent: ArmIntent) -> MonitorFuture {
            self.note(&format!("arm {intent:?}"))
        }
        fn disarm(&self) -> MonitorFuture {
            self.note("disarm")
        }
        fn resubscribe(&self) -> MonitorFuture {
            self.note("resubscribe")
        }
        fn extension_command(
            &self,
            command: MonitorExtension,
        ) -> Result<MonitorFuture, MonitorError> {
            match command.downcast_ref::<u8>() {
                Some(n) => Ok(self.note(&format!("extension {n}"))),
                None => Err(MonitorError::Unsupported("that")),
            }
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// The backend drives whatever the registry creates, in command order.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn any_registered_monitor_is_driven_through_the_trait() {
        let (_guard, dir) = temp_test_dir("fake-monitor");
        let gspro = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| {
            // The search follows the settings choice: a specific port, the
            // one the fake simulator listens on.
            s.open_connect.simulator = crate::settings::Simulator::Custom;
            s.open_connect.gs_pro_ip = "127.0.0.1".to_string();
            s.open_connect.gs_pro_port = gspro.local_addr().unwrap().port();
        });
        let mut registry = MonitorRegistry::default();
        registry.register(MonitorDescriptor {
            kind: LaunchMonitorKind::default(),
            vendor: "Fake",
            display_name: "Fake",
            short_name: "Fake",
            capabilities: |_| &FAKE_CAPS,
            create: |services| Arc::new(FakeMonitor(services)),
            ui_panel: || unreachable!("the backend has no UI"),
        });
        let backend_ctx = ctx.clone();
        let backend = tokio::spawn(async move {
            let opts = BackendOptions {
                headless: true,
                disconnect_only: true,
            };
            run_with_registry(backend_ctx, rx, opts, &registry).await;
        });

        ctx.send(BackendCommand::ConnectGsPro);
        let (mut sim, _) = tokio::time::timeout(Duration::from_secs(10), gspro.accept())
            .await
            .expect("connects to the simulator")
            .unwrap();
        while ctx.snapshot().gspro_status != "CONNECTED" {
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(ctx.snapshot().monitor_capabilities, FAKE_CAPS);
        assert_eq!(ctx.monitor_status().unwrap().text, "FAKE");

        ctx.send(BackendCommand::MonitorDelayed(MonitorCommand::Disarm));
        ctx.send(MonitorCommand::Connect);
        ctx.send(MonitorCommand::Arm(ArmIntent::User));
        ctx.send(MonitorCommand::Arm(ArmIntent::Simulator)); // not in FAKE_CAPS
        ctx.send(MonitorCommand::Extension(MonitorExtension::new(7u8)));
        ctx.send(MonitorCommand::Extension(MonitorExtension::new("other")));
        ctx.send(MonitorCommand::Disconnect);

        let mut received = String::new();
        while !received.contains("\"ShotNumber\":77") {
            let mut buf = [0u8; 4096];
            let n = tokio::time::timeout(Duration::from_secs(5), sim.read(&mut buf))
                .await
                .expect("the shot reaches the simulator")
                .unwrap();
            assert_ne!(n, 0, "{received}");
            received.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        sleep(MONITOR_COMMAND_DELAY + Duration::from_millis(500)).await;
        ctx.send(BackendCommand::Shutdown);
        backend.await.unwrap();
        assert!(ctx.monitor_status().is_none(), "the driver was dropped");

        let log = read_app_log(&dir);
        let steps: Vec<&str> = log
            .lines()
            .filter_map(|l| l.split_once("fake: ").map(|(_, step)| step.trim()))
            .collect();
        assert_eq!(
            steps,
            [
                "disarm requested",
                "connect requested",
                "connect sent",
                "arm User requested",
                "arm User sent",
                "extension 7 requested",
                "extension 7 sent",
                "disconnect requested",
                "disconnect sent",
                "disarm sent",
                "disconnect requested",
                "disconnect sent",
            ]
        );
        assert_eq!(log.matches("command ignored").count(), 2, "{log}");
    }

    /// A driver that arms and disarms for real (an atomic) and logs each,
    /// so a test sees whether the unit was disarmed and before which step.
    struct ArmWatchMonitor(MonitorServices, Arc<std::sync::atomic::AtomicBool>);

    static ARM_WATCH_CAPS: MonitorCapabilities = MonitorCapabilities {
        remote_arm: true,
        ..MonitorCapabilities::NONE
    };

    impl LaunchMonitor for ArmWatchMonitor {
        fn kind(&self) -> LaunchMonitorKind {
            LaunchMonitorKind::default()
        }
        fn capabilities(&self) -> &'static MonitorCapabilities {
            &ARM_WATCH_CAPS
        }
        fn status(&self) -> MonitorStatus {
            MonitorStatus {
                link: MonitorLinkState::Connected,
                armed: self.1.load(std::sync::atomic::Ordering::SeqCst),
                text: "ARMWATCH".into(),
                ..MonitorStatus::default()
            }
        }
        fn start_background_tasks(&self) {}
        fn connect(&self) -> MonitorFuture {
            Box::pin(std::future::ready(()))
        }
        fn disconnect(&self) -> MonitorFuture {
            let logger = self.0.ctx.logger.clone();
            Box::pin(async move { logger.info("armwatch: disconnect sent") })
        }
        fn arm(&self, _intent: ArmIntent) -> MonitorFuture {
            self.1.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(std::future::ready(()))
        }
        fn disarm(&self) -> MonitorFuture {
            self.1.store(false, std::sync::atomic::Ordering::SeqCst);
            let logger = self.0.ctx.logger.clone();
            Box::pin(async move { logger.info("armwatch: disarm sent") })
        }
        fn resubscribe(&self) -> MonitorFuture {
            Box::pin(std::future::ready(()))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// Closing the app while the simulator holds the unit armed disarms the
    /// unit — within the grace period, before the driver is torn down. The
    /// Disarm the simulator disconnect queues sat behind the `Shutdown`
    /// already dequeued and was dropped, leaving the unit armed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn closing_the_app_disarms_an_armed_simulator_unit() {
        use tokio::io::AsyncWriteExt;

        let (_guard, dir) = temp_test_dir("close-disarms");
        let gspro = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| {
            s.launch_monitor.auto_start_launch_monitor = false;
            s.open_connect.simulator = crate::settings::Simulator::Custom;
            s.open_connect.gs_pro_ip = "127.0.0.1".to_string();
            s.open_connect.gs_pro_port = gspro.local_addr().unwrap().port();
        });
        let mut registry = MonitorRegistry::default();
        registry.register(MonitorDescriptor {
            kind: LaunchMonitorKind::default(),
            vendor: "Fake",
            display_name: "ArmWatch",
            short_name: "ArmWatch",
            capabilities: |_| &ARM_WATCH_CAPS,
            create: |services| {
                Arc::new(ArmWatchMonitor(
                    services,
                    Arc::new(std::sync::atomic::AtomicBool::new(false)),
                ))
            },
            ui_panel: || unreachable!("the backend has no UI"),
        });
        let backend_ctx = ctx.clone();
        let backend = tokio::spawn(async move {
            let opts = BackendOptions {
                headless: true,
                disconnect_only: true,
            };
            run_with_registry(backend_ctx, rx, opts, &registry).await;
        });

        ctx.send(BackendCommand::ConnectGsPro);
        let (mut sim, _) = tokio::time::timeout(Duration::from_secs(10), gspro.accept())
            .await
            .expect("connects to the simulator")
            .unwrap();
        sim.write_all(br#"{"Code":201,"Message":"","Player":{"Handed":"RH","Club":"DR"}}"#)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !(ctx.monitor_status().is_some_and(|s| s.armed)
            && ctx.read_ui(|ui| ui.simulator_armed))
        {
            assert!(
                Instant::now() < deadline,
                "the simulator never armed the unit"
            );
            sleep(Duration::from_millis(10)).await;
        }

        ctx.send(BackendCommand::Shutdown);
        // Well inside the ten-second simulator-gone grace.
        tokio::time::timeout(Duration::from_secs(8), backend)
            .await
            .expect("the backend exits")
            .unwrap();
        ctx.logger.flush_now();
        let log = read_app_log(&dir);
        let disarm = log.find("armwatch: disarm sent");
        let disconnect = log.find("armwatch: disconnect sent");
        assert!(disarm.is_some(), "closing left the unit armed: {log}");
        assert!(
            disarm < disconnect,
            "the disarm comes before the teardown: {log}"
        );
    }

    /// Saving another monitor in the settings hands over to its driver: the old
    /// one is torn down first, leaves nothing behind, and the new one gets the
    /// ARM the simulator had already asked for.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn another_monitor_takes_over_without_a_restart() {
        use crate::launch_monitor::mock_monitor;
        use tokio::io::AsyncWriteExt;

        let (_guard, dir) = temp_test_dir("switch");
        let gspro = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| {
            s.launch_monitor.auto_start_launch_monitor = false;
            s.open_connect.simulator = crate::settings::Simulator::Custom;
            s.open_connect.gs_pro_ip = "127.0.0.1".to_string();
            s.open_connect.gs_pro_port = gspro.local_addr().unwrap().port();
        });
        let mut registry = MonitorRegistry::default();
        registry.register(mock_monitor::DESCRIPTOR);
        registry.register(MonitorDescriptor {
            kind: LaunchMonitorKind::Mlm2Pro,
            vendor: "Fake",
            display_name: "Fake",
            short_name: "Fake",
            capabilities: |_| &FAKE_CAPS,
            create: |services| Arc::new(FakeMonitor(services)),
            ui_panel: || unreachable!("the backend has no UI"),
        });
        let backend_ctx = ctx.clone();
        let backend = tokio::spawn(async move {
            let opts = BackendOptions {
                headless: true,
                disconnect_only: true,
            };
            run_with_registry(backend_ctx, rx, opts, &registry).await;
        });
        let until = |what: &'static str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        ctx.send(BackendCommand::ConnectGsPro);
        let (mut sim, _) = gspro.accept().await.unwrap();
        sim.write_all(br#"{"Code":201,"Message":"","Player":{"Handed":"RH","Club":"DR"}}"#)
            .await
            .unwrap();
        // The fake one cannot be armed by the simulator, but was asked to.
        until("asked to arm", &|| {
            read_app_log(&dir).contains("command ignored")
        });
        ctx.hold_for_alignment();
        ctx.set_lm_battery(50);
        ctx.set_lm_charging(ChargeState::Charging);
        ctx.set_lm_rssi(-40);
        // Must not reach the device after the switch.
        ctx.send(BackendCommand::MonitorDelayed(MonitorCommand::Disarm));

        ctx.update_settings(|s| s.monitors.active_monitor = LaunchMonitorKind::Mock);
        until("the mock is armed", &|| {
            ctx.monitor_status()
                .is_some_and(|status| status.text == "MOCK" && status.armed)
        });
        let state = ctx.snapshot();
        assert_eq!(state.active_monitor, LaunchMonitorKind::Mock);
        assert_eq!(state.monitor_capabilities, mock_monitor::CAPS);
        assert_eq!(state.lm_status, "NOT CONNECTED");
        assert!(state.lm_battery.is_empty() && state.lm_rssi.is_empty());
        assert_eq!(
            state.lm_charging,
            ChargeState::Unknown,
            "the charging state goes with the battery"
        );
        assert!(!state.remote_arm_held);
        assert_eq!(state.alignment_prompt_seq, 0, "no stale alignment prompt");
        assert_eq!(state.gspro_status, "CONNECTED", "the simulator stays");
        sleep(MONITOR_COMMAND_DELAY + Duration::from_millis(300)).await;
        let log = read_app_log(&dir);
        assert!(log.contains("fake: disconnect sent"), "{log}");
        assert!(!log.contains("fake: disarm sent"), "{log}");

        // And back, quitting at the same moment.
        ctx.update_settings(|s| s.monitors.active_monitor = LaunchMonitorKind::Mlm2Pro);
        ctx.send(BackendCommand::Shutdown);
        tokio::time::timeout(Duration::from_secs(10), backend)
            .await
            .expect("still exits")
            .unwrap();
        assert_eq!(ctx.snapshot().active_monitor, LaunchMonitorKind::Mlm2Pro);
        let log = read_app_log(&dir);
        assert_eq!(log.matches("fake: disconnect sent").count(), 2, "{log}");
    }

    /// Rapsodo Auto switched inside a connection attempt: the driver the
    /// backend brings up carries the attempt on and connects, with
    /// Auto-Connect off (the 2026-12-21 log's first attempt: the switch
    /// happened, then the new driver sat idle until a restart). A switch
    /// without that request connects nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_auto_switch_connects_the_next_driver() {
        use crate::launch_monitor::mock_monitor;

        let (_guard, dir) = temp_test_dir("auto-switch-connect");
        let (tx, rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| s.launch_monitor.auto_start_launch_monitor = false);
        let mut registry = MonitorRegistry::default();
        registry.register(mock_monitor::DESCRIPTOR);
        registry.register(MonitorDescriptor {
            kind: LaunchMonitorKind::Mlm2Pro,
            vendor: "Fake",
            display_name: "Fake",
            short_name: "Fake",
            capabilities: |_| &FAKE_CAPS,
            create: |services| Arc::new(FakeMonitor(services)),
            ui_panel: || unreachable!("the backend has no UI"),
        });
        let backend_ctx = ctx.clone();
        let backend = tokio::spawn(async move {
            let opts = BackendOptions {
                headless: true,
                disconnect_only: true,
            };
            run_with_registry(backend_ctx, rx, opts, &registry).await;
        });
        let until = |what: &'static str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let mock_link = || {
            ctx.monitor_status()
                .filter(|s| s.text == "MOCK")
                .map(|s| s.link)
        };

        // A plain switch: the mock comes up and stays down.
        ctx.update_settings(|s| s.monitors.active_monitor = LaunchMonitorKind::Mock);
        until("the mock is up", &|| mock_link().is_some());
        sleep(Duration::from_millis(300)).await;
        assert_eq!(
            mock_link(),
            Some(MonitorLinkState::Disconnected),
            "no connect asked"
        );

        // Back, then the Auto switch of a running attempt: it connects.
        ctx.update_settings(|s| s.monitors.active_monitor = LaunchMonitorKind::Mlm2Pro);
        until("the fake is back", &|| {
            ctx.read_ui(|ui| ui.active_monitor) == LaunchMonitorKind::Mlm2Pro
        });
        ctx.update_ui(|ui| ui.auto_switch_connect = Some(LaunchMonitorKind::Mock));
        ctx.update_settings(|s| s.monitors.active_monitor = LaunchMonitorKind::Mock);
        until("the mock connects for the attempt", &|| {
            mock_link() == Some(MonitorLinkState::Connected)
        });
        assert!(ctx.read_ui(|ui| ui.auto_switch_connect).is_none(), "taken");

        ctx.send(BackendCommand::Shutdown);
        tokio::time::timeout(Duration::from_secs(10), backend)
            .await
            .expect("exits")
            .unwrap();
    }

    /// The driver's status carries the charging state to the UI next to the
    /// battery; a change is logged once, a steady report stays silent, and
    /// the disconnect status clears both together.
    #[tokio::test]
    async fn charging_state_flows_with_the_battery_and_is_cleared() {
        let (_guard, dir) = temp_test_dir("charging-state");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.logger.set_level(crate::logger::LogLevel::Debug);
        let mut open_connect = OpenConnectManager::new(ctx.clone());
        let charging_lines = || {
            // The file thread writes asynchronously: flush before reading.
            ctx.logger.flush_now();
            read_app_log(&dir)
                .lines()
                .filter(|line| line.contains("LM charging:"))
                .count()
        };

        let connected = MonitorStatus {
            text: "CONNECTED".into(),
            battery: "80%".into(),
            charging: ChargeState::Charging,
            ..MonitorStatus::default()
        };
        handle_monitor_event(
            &ctx,
            &mut open_connect,
            MonitorEvent::StatusChanged(connected.clone()),
        )
        .await;
        let snap = ctx.snapshot();
        assert_eq!(snap.lm_battery, "80%");
        assert_eq!(snap.lm_charging, ChargeState::Charging);
        assert_eq!(charging_lines(), 1, "logged once");

        // The same report again: nothing new, no second line.
        handle_monitor_event(
            &ctx,
            &mut open_connect,
            MonitorEvent::StatusChanged(connected.clone()),
        )
        .await;
        assert_eq!(charging_lines(), 1, "still once");

        // Unplugged, still connected: one more line.
        let not_charging = MonitorStatus {
            charging: ChargeState::NotCharging,
            ..connected.clone()
        };
        handle_monitor_event(
            &ctx,
            &mut open_connect,
            MonitorEvent::StatusChanged(not_charging),
        )
        .await;
        assert_eq!(ctx.snapshot().lm_charging, ChargeState::NotCharging);
        assert_eq!(charging_lines(), 2);

        // Disconnect: the default status clears the battery and the claim.
        handle_monitor_event(
            &ctx,
            &mut open_connect,
            MonitorEvent::StatusChanged(MonitorStatus {
                text: "DISCONNECTED".into(),
                ..MonitorStatus::default()
            }),
        )
        .await;
        let snap = ctx.snapshot();
        assert!(snap.lm_battery.is_empty());
        assert_eq!(snap.lm_charging, ChargeState::Unknown);
        // The file thread writes asynchronously: flush before reading.
        ctx.logger.flush_now();
        assert!(
            read_app_log(&dir).contains("LM charging: unknown"),
            "the clearing is logged too"
        );
    }

    /// The OpenAPI status gate: nothing counts as reported until a driver
    /// says something; a status change is the first report, and a ball wait
    /// alone is one too. Until then the shots keep `Ready=true` (no settled
    /// readiness), and the status messages stay out (`StatusInputs`).
    #[tokio::test]
    async fn readiness_is_reported_only_once_a_driver_says_something() {
        let (_guard, dir) = temp_test_dir("readiness-reported");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let mut open_connect = OpenConnectManager::new(ctx.clone());
        assert!(!ctx.readiness_reported(), "a silent driver reports nothing");
        assert!(!ctx.simulator_readiness().armed);
        assert!(ctx.shot_readiness().is_none(), "shots keep true");

        // A driver that only pushes a ball wait reports its readiness too.
        ctx.set_ball_wait(crate::launch_monitor::BallWait {
            armed: true,
            ..Default::default()
        });
        assert!(ctx.readiness_reported());
        assert!(ctx.simulator_readiness().waiting());

        // A status change carries the armed state, disconnected included.
        handle_monitor_event(
            &ctx,
            &mut open_connect,
            MonitorEvent::StatusChanged(MonitorStatus {
                text: "CONNECTED, READY".into(),
                armed: true,
                link: MonitorLinkState::Connected,
                ..MonitorStatus::default()
            }),
        )
        .await;
        assert_eq!(ctx.snapshot().lm_armed, Some(true));
        handle_monitor_event(
            &ctx,
            &mut open_connect,
            MonitorEvent::StatusChanged(MonitorStatus {
                text: "DISCONNECTED".into(),
                ..MonitorStatus::default()
            }),
        )
        .await;
        assert_eq!(ctx.snapshot().lm_armed, Some(false));
    }

    /// `AlignmentRequired` does all a driver needs to get its alignment window
    /// opened, not just hold back simulator ARMs.
    #[tokio::test]
    async fn alignment_required_holds_arms_and_prompts_the_gui() {
        let (_guard, dir) = temp_test_dir("align-event");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let mut open_connect = OpenConnectManager::new(ctx.clone());
        let status = MonitorStatus {
            text: "ALIGN ME".into(),
            ..MonitorStatus::default()
        };

        handle_monitor_event(&ctx, &mut open_connect, MonitorEvent::StatusChanged(status)).await;
        handle_monitor_event(&ctx, &mut open_connect, MonitorEvent::AlignmentRequired).await;
        let snap = ctx.snapshot();
        assert!(snap.remote_arm_held);
        assert_eq!(snap.alignment_prompt_seq, 1);
        assert_eq!(snap.lm_status, "ALIGN ME", "the driver owns the status");
        assert!(ctx.release_remote_arm());

        let headless = ctx.clone().with_headless(true);
        handle_monitor_event(
            &headless,
            &mut open_connect,
            MonitorEvent::AlignmentRequired,
        )
        .await;
        let snap = ctx.snapshot();
        assert!(!snap.remote_arm_held, "nobody could end the hold");
        assert_eq!(snap.alignment_prompt_seq, 1);
    }

    #[test]
    fn the_startup_update_check_follows_the_setting() {
        assert!(startup_check_due(true));
        assert!(!startup_check_due(false));
    }

    #[test]
    fn only_disconnect_only_skips_startup_services() {
        let plan = |headless, disconnect_only| {
            StartupPlan::new(BackendOptions {
                headless,
                disconnect_only,
            })
        };
        let gui = plan(false, false);
        assert!(gui.services && gui.update_check);
        let headless = plan(true, false);
        assert!(
            headless.services,
            "--headless must start the simulator bridge"
        );
        assert!(!headless.update_check, "no GUI to show an update in");
        let disconnect_only = plan(true, true);
        assert!(!disconnect_only.services && !disconnect_only.update_check);
    }

    /// The startup summary carries the monitor, the adapter state and the log
    /// level, so a support log says for itself whether trace was on. The
    /// 2026-12-20 tester ran most of a session at Info level and the log
    /// looked empty; the level in the line ends that question.
    #[test]
    fn the_startup_summary_names_monitor_adapter_and_level() {
        let line = startup_summary_line("MLM2XPRO", "none", LogLevel::Info);
        assert!(line.contains("MLM2XPRO"), "{line}");
        assert!(line.contains("Bluetooth adapter none"), "{line}");
        assert!(line.contains("log level Info"), "{line}");
        let traced = startup_summary_line("MLM2PRO", "present", LogLevel::Trace);
        assert!(traced.contains("Bluetooth adapter present"), "{traced}");
        assert!(traced.contains("log level Trace"), "{traced}");
        let unknown = startup_summary_line("MLM2XPRO", "unknown", LogLevel::Debug);
        assert!(unknown.contains("Bluetooth adapter unknown"), "{unknown}");
    }

    /// Run the real backend headless against a loopback GSPro and report
    /// whether it connected there, plus its log.
    async fn run_headless_startup(disconnect_only: bool) -> (bool, String) {
        let (_guard, dir) = temp_test_dir(if disconnect_only {
            "m5-disc"
        } else {
            "m5-headless"
        });
        let gspro = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gspro_port = gspro.local_addr().unwrap().port();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| {
            s.launch_monitor.auto_start_launch_monitor = false; // no BLE scan
            s.open_connect.auto_start_gs_pro = false;
            s.open_connect.simulator = crate::settings::Simulator::Custom;
            s.open_connect.gs_pro_ip = "127.0.0.1".to_string();
            s.open_connect.gs_pro_port = gspro_port;
            s.open_connect.enable_api_relay = true;
            s.open_connect.api_relay_port = 0;
            s.putting.putting_enabled = true;
            s.putting.auto_start_putting = true;
            s.putting.use_native_putting = true;
        });
        // Drop the `SettingsUpdated` just queued: it would start the relay itself.
        while rx.try_recv().is_ok() {}
        let backend = tokio::spawn(run(
            ctx.clone(),
            rx,
            BackendOptions {
                headless: true,
                disconnect_only,
            },
        ));

        let wait = Duration::from_millis(if disconnect_only { 500 } else { 10_000 });
        let connected = tokio::time::timeout(wait, gspro.accept()).await.is_ok();
        if connected {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline
                && !(ctx.snapshot().putting_enabled
                    && read_app_log(&dir).contains("OpenConnectServer: Starting server"))
            {
                sleep(Duration::from_millis(20)).await;
            }
        }
        ctx.send(BackendCommand::Shutdown);
        tokio::time::timeout(SHUTDOWN_BUDGET, backend)
            .await
            .expect("run() must exit on Shutdown")
            .unwrap();
        let log = read_app_log(&dir);
        (connected, log)
    }

    /// M5: `--headless` runs the same simulator bridge as the GUI.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn headless_starts_gspro_relay_and_putting() {
        let (connected, log) = run_headless_startup(false).await;
        assert!(connected, "headless must connect to GSPro");
        assert!(log.contains("OpenConnectServer: Starting server"), "{log}");
        assert!(
            log.contains("Native Rust putting tracker is enabled."),
            "{log}"
        );
    }

    /// The simulator opens its port only some time after it was launched.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connects_to_a_launched_simulator_once_it_is_ready() {
        for automatic in [true, false] {
            let (_guard, dir) = temp_test_dir("launch-sim");
            // Refuses connections until it listens.
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let addr = socket.local_addr().unwrap();
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let ctx = SharedContext::new_in_dir(dir.clone(), tx);
            ctx.update_settings(|s| {
                s.launch_monitor.auto_start_launch_monitor = false; // no BLE scan
                s.putting.putting_enabled = false;
                s.open_connect.auto_start_gs_pro = automatic;
                s.open_connect.simulator = crate::settings::Simulator::Custom;
                s.open_connect.gs_pro_exe = "/bin/pwd".to_string();
                s.open_connect.gs_pro_ip = addr.ip().to_string();
                s.open_connect.gs_pro_port = addr.port();
            });
            let opts = BackendOptions {
                headless: true,
                disconnect_only: !automatic,
            };
            let backend = tokio::spawn(run(ctx.clone(), rx, opts));
            if !automatic {
                ctx.send(BackendCommand::StartGsPro);
            }
            let status = || ctx.snapshot().gspro_status;
            let deadline = Instant::now() + Duration::from_secs(10);
            while !status().starts_with("WAITING FOR THE SIMULATOR TO START") {
                assert!(Instant::now() < deadline, "{}", status());
                sleep(Duration::from_millis(10)).await;
            }
            sleep(Duration::from_millis(2500)).await;
            let sim = socket.listen(8).unwrap();
            tokio::time::timeout(Duration::from_secs(5), sim.accept())
                .await
                .expect("connects by itself")
                .unwrap();
            ctx.send(BackendCommand::Shutdown);
            tokio::time::timeout(SHUTDOWN_BUDGET, backend)
                .await
                .expect("run() must exit on Shutdown")
                .unwrap();
        }
    }

    /// A path pasted with its quotes ("Copy as path") is checked and launched
    /// clean: the check passes and the log names the file without the quote.
    #[cfg(unix)]
    #[test]
    fn a_quoted_program_path_is_started_clean() {
        let (_guard, dir) = temp_test_dir("quoted-launch");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| {
            s.open_connect.simulator = crate::settings::Simulator::MaxBogey;
            // Set directly, as a value that never went through loading.
            s.open_connect.gs_pro_exe = "  \"/bin/pwd\"  ".to_string();
        });
        assert_eq!(start_simulator_process(&ctx), Ok(()));
        let log = read_app_log(&dir);
        assert!(
            log.contains("Starting the MaxBogey application: pwd"),
            "{log}"
        );
        assert!(!log.contains("pwd\""), "{log}");
    }

    /// The failure texts name the choice (never a hardcoded "GSPro") and
    /// give the reason the snackbar shows.
    #[test]
    fn start_failure_messages_name_the_choice_and_the_reason() {
        use crate::settings::Simulator;
        assert_eq!(
            SimulatorStartFailure::EmptyPath.message(Simulator::MuniGolf),
            "The Muni Golf application path is empty — pick the program file in Settings > Simulator."
        );
        assert_eq!(
            SimulatorStartFailure::MissingFile.message(Simulator::GsPro),
            "The GSPro application does not exist — the path in Settings > Simulator points nowhere."
        );
        assert_eq!(
            SimulatorStartFailure::Shortcut.message(Simulator::Auto),
            "Pick the simulator's .exe file, not a shortcut (Steam shortcuts can't be started directly)"
        );
        assert_eq!(
            SimulatorStartFailure::NeedsAdmin.message(Simulator::Auto),
            "This simulator needs administrator rights — start it yourself or run this app as administrator."
        );
        assert_eq!(
            SimulatorStartFailure::Other("os error 5".into()).message(Simulator::Custom),
            "Error starting the Custom: os error 5"
        );
    }

    /// Windows `ERROR_ELEVATION_REQUIRED` (740) is the admin case; the code
    /// is what matters and `from_raw_os_error` works on every platform.
    #[test]
    fn a_spawn_error_740_is_the_admin_case() {
        assert_eq!(
            spawn_failure(&std::io::Error::from_raw_os_error(740)),
            SimulatorStartFailure::NeedsAdmin
        );
        assert!(matches!(
            spawn_failure(&std::io::Error::from_raw_os_error(5)),
            SimulatorStartFailure::Other(_)
        ));
    }

    /// `.lnk`/`.url` shortcuts are refused before any spawn attempt.
    #[test]
    fn shortcuts_are_recognised_by_extension() {
        assert!(is_shortcut(Path::new(r"C:\games\GSPro.lnk")));
        assert!(is_shortcut(Path::new("/tmp/GSPro.LNK")));
        assert!(is_shortcut(Path::new(r"C:\games\store.url")));
        assert!(!is_shortcut(Path::new(r"C:\games\GSPro.exe")));
        assert!(!is_shortcut(Path::new("GSPro")));
    }

    /// M5: `--disconnect-only` must not touch anything but the launch monitor.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_only_starts_nothing() {
        let (connected, log) = run_headless_startup(true).await;
        assert!(!connected, "--disconnect-only must not connect to GSPro");
        assert!(!log.contains("OpenConnectServer: Starting server"), "{log}");
        assert!(!log.contains("putting tracker is enabled"), "{log}");
    }

    /// Tournament Mode at the backend: the made-up shots are refused with
    /// the setting's text; a relay shot passes while the setting is on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tournament_mode_refuses_at_the_backend() {
        let (_guard, ctx, _closed_port, backend) = tournament_backend("tournament-refuse");

        // A test shot is refused, and nothing is stored.
        ctx.send(BackendCommand::SendTestShot);
        for _ in 0..400 {
            if ctx
                .snapshot()
                .snackbar
                .as_ref()
                .is_some_and(|(m, ..)| m.contains("Test shots are off in Tournament Mode"))
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        let snack = ctx.snapshot().snackbar.expect("the refusal");
        assert!(
            snack.0.contains(
                "Test shots are off in Tournament Mode. You can turn it off in the settings."
            ),
            "{}",
            snack.0
        );
        assert!(ctx.snapshot().shots.is_empty());

        // A made-up shot through SendShot is a test shot; the notice is
        // throttled, but the shot stays refused.
        let made_up = OpenConnectApiMessage::random_test_shot(1, false);
        assert!(made_up.provenance.made_up);
        ctx.send(BackendCommand::SendShot(Box::new(made_up)));
        sleep(Duration::from_millis(300)).await;
        assert!(ctx.snapshot().shots.is_empty(), "still refused");

        // A relay shot passes while the setting is on.
        let relay_shot = relay_shot_json();
        ctx.send(BackendCommand::SendRawOpenConnectJson(relay_shot));
        for _ in 0..400 {
            if ctx.snapshot().shots.first().map(|s| s.result.as_str()) == Some("Relayed") {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            ctx.snapshot().shots.first().map(|s| s.result.as_str()),
            Some("Relayed"),
            "the setting lets relay shots through"
        );

        shutdown_backend(ctx, backend).await;
    }

    /// A Pureplay recorded round refuses the test and the relay shots with
    /// the round's text.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tournament_round_refuses_at_the_backend() {
        let (_guard, ctx, _closed_port, backend) = tournament_backend("tournament-round");
        // The round is on from the start: a fresh notice throttle.
        ctx.tournament_round_started();
        assert!(ctx.tournament_locked());

        ctx.send(BackendCommand::SendTestShot);
        for _ in 0..400 {
            if ctx.snapshot().snackbar.as_ref().is_some_and(|(m, ..)| {
                m.contains("Test shots are off during a Pureplay tournament round.")
            }) {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        assert!(
            ctx.snapshot().snackbar.as_ref().is_some_and(
                |(m, ..)| m.contains("Test shots are off during a Pureplay tournament round.")
            ),
            "{:?}",
            ctx.snapshot().snackbar
        );
        assert!(ctx.snapshot().shots.is_empty());

        // Relay shots do not go through a round either.
        ctx.send(BackendCommand::SendRawOpenConnectJson(relay_shot_json()));
        sleep(Duration::from_millis(300)).await;
        assert!(
            ctx.snapshot().shots.is_empty(),
            "the round refuses relay shots"
        );

        shutdown_backend(ctx, backend).await;
    }

    /// The backend under test, with a closed port of the machine's own so
    /// nothing real is ever touched. The guard comes first: callers hold it
    /// until the backend task has shut down.
    fn tournament_backend(
        tag: &str,
    ) -> (
        crate::testdirs::TempDirGuard,
        SharedContext,
        u16,
        tokio::task::JoinHandle<()>,
    ) {
        let (guard, dir) = temp_test_dir(tag);
        let closed = tokio::net::TcpSocket::new_v4().unwrap();
        closed.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let closed_port = closed.local_addr().unwrap().port();

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir, tx);
        ctx.update_settings(|s| {
            s.open_connect.gs_pro_ip = "127.0.0.1".to_string();
            s.open_connect.gs_pro_port = closed_port;
        });
        let backend = tokio::spawn(run(
            ctx.clone(),
            rx,
            BackendOptions {
                headless: true,
                disconnect_only: true,
            },
        ));
        (guard, ctx, closed_port, backend)
    }

    fn relay_shot_json() -> String {
        r#"{"DeviceID":"other","ShotNumber":5,"APIversion":"1","BallData":{"Speed":100.0,"SpinAxis":0.0,"TotalSpin":0.0,"BackSpin":0.0,"SideSpin":0.0,"Hla":0.0,"Vla":10.0},"ShotDataOptions":{"ContainsBallData":true,"ContainsClubData":false,"LaunchMonitorIsReady":true,"IsHeartBeat":false}}"#
            .to_string()
    }

    async fn shutdown_backend(ctx: SharedContext, backend: tokio::task::JoinHandle<()>) {
        ctx.send(BackendCommand::Shutdown);
        tokio::time::timeout(SHUTDOWN_BUDGET, backend)
            .await
            .expect("run() exits")
            .unwrap();
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }
}
