//! Application entry point, CLI flag parser, and headless/GUI runtime bootstrap.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod ball_flight;
mod ble;
mod crash;
mod external;
mod flight_path;
mod headless_camera;
mod impact_overlay;
mod launch_monitor;
mod log_export;
mod logger;
mod measurement;
#[cfg(test)]
mod offline_integration_tests;
mod open_connect;
mod process;
mod pureplay;
mod putting;
mod putting_tracker;
#[cfg(test)]
mod testdirs;
// The hotkey remote core: part 2 (the web Remote tab) and part 3 (the PC
// editor) wire it into the backend and the UI; until they do, part of its
// API is unused inside this crate. The allow is scoped to the module and
// comes off when part 2/3 land.
#[allow(dead_code)]
mod remote;
mod sequence;
mod settings;
mod settings_upgrade;
mod shot_details;
mod shot_optimizer;
mod shot_store;
mod shot_timing;
mod single_instance;
mod state;
mod status;
mod sysinfo;
mod transform;
mod tray;
mod ui;
mod update_marker;
mod update_restart;
mod updates;
mod video;
mod web;

use std::path::PathBuf;
use std::time::Duration;

use backend::BackendOptions;
use launch_monitor::{ArmIntent, MonitorCommand, MonitorLinkState};
use state::{BackendCommand, SharedContext};
use tokio::sync::mpsc;

/// Maximum time to await the backend task's ordered shutdown before giving up
/// on joining it: everything the backend allows itself, plus slack for a
/// command it was still handling. Normal exits take a second or two.
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(backend::SHUTDOWN_BUDGET.as_secs() + 5);
const DEFAULT_HEADLESS_TIMEOUT_SECS: u64 = 35;
const HEADLESS_POLL_INTERVAL: Duration = Duration::from_millis(250);
const HEADLESS_POST_CONNECT_SETTLE: Duration = Duration::from_secs(3);
const HEADLESS_DISARM_DELAY: Duration = Duration::from_secs(10);
const HEADLESS_POST_DISARM_SETTLE: Duration = Duration::from_secs(5);

/// Parsed command line options (no external crate: `std::env::args` only).
#[derive(Debug, PartialEq, Eq)]
struct CliOptions {
    headless: bool,
    disconnect_only: bool,
    arm: bool,
    disarm: bool,
    /// `--camera <0|1>` (test option): camera ids to start during a headless run.
    cameras: Vec<u8>,
    timeout_secs: u64,
    /// Scripted live-test sequence (`--sequence`).
    sequence: Option<sequence::SequencePlan>,
    /// Optional per-step timeout override for `--sequence`.
    step_timeout_secs: Option<u64>,
    /// The explicit hotkey-remote test command (`--remote-test`).
    remote_test: Option<remote::RemoteTestOpts>,
    /// `--list-remote-keys`: print the allow-listed key specs and exit.
    list_remote_keys: bool,
    /// `--ble-bond-policy` (test option): the value as typed.
    ble_bond_policy: Option<String>,
    /// `--reprovision` (test option): the value as typed.
    reprovision: Option<String>,
    /// `--after-update <version>`: the update started this process. Only
    /// recorded in the restart logs; nothing else changes.
    after_update: Option<String>,
    /// `--openapi-scenario <name>`: run one OpenAPI scenario — the real
    /// OpenConnect client against the built-in GSPro-like tester with a
    /// simulated unit, no hardware, no GUI.
    openapi_scenario: Option<String>,
    /// `--out <dir>`: where `--openapi-scenario` writes its timelines.
    scenario_out: Option<PathBuf>,
    /// `--putting-eval <dir>`: offline putting ball auto-calibration harness.
    putting_eval_dir: Option<PathBuf>,
    /// `--putting-record <dir>`: save what the putting tracker sees.
    putting_record_dir: Option<PathBuf>,
    /// `--frames <n>` for `--putting-record`.
    putting_record_frames: Option<usize>,
    /// `--seconds <s>` for `--putting-record`: record at the camera's full rate.
    putting_record_seconds: Option<u32>,
    /// `--putting-replay <dir>`: replay recorded frames through the tracker.
    putting_replay_dir: Option<PathBuf>,
}

const USAGE: &str = "\
MLM2PRO Bluetooth Connector

Usage:
  mlm2pro-bt-app                     Launch the GUI (default)
  mlm2pro-bt-app --headless [flags]  Run the full connection flow without a GUI

Headless flags:
  --timeout <secs>       Maximum run duration before a clean disconnect
                         (default: 35, or 1200 with --sequence)
  --arm                  Send the same ARM command as the GUI button once connected
  --disarm               Send the same DISARM command 10s after ARM (implies --arm)
  --camera <0|1>         TEST OPTION: start camera stream 0 (RS) and/or 1 (GS), also a
                         list \"0,1\" or repeated. Starts once disarmed; with --arm
                         again once armed, with --disarm again after the disarm;
                         logs started WxH@fps or the refusal, then stops it. FW 4.x:
                         camera 1 is skipped while armed (9034). Nothing is recorded.
  --disconnect-only      Just disconnect cleanly and exit (resets stale sessions)
  --sequence <plan>      Run scripted mode/step live tests in one process
                         Plan: \"mode:step,step,...;mode:...\"
                         Modes: ble, wifi, usb
                         Steps: connect, arm, disarm, disconnect, wait<N>
  --step-timeout <secs>  Per-step timeout override for --sequence
                         (default: 60 for connect, 20 for arm/disarm/disconnect)
  --ble-bond-policy <p>  TEST OPTION: how the app trusts/bonds a unit over BLE
                         (current|no-bond|no-trust|undo-after; default: no-trust,
                         which never runs `bluetoothctl trust` but pairs when the
                         unit needs it).
                         Also settable with MLM2PRO_BLE_BOND_POLICY (for the GUI);
                         the flag wins. Never saved in Settings.json.
  --reprovision <mode>   TEST OPTION: what an authentication refusal on the
                         MLM2PRO/XPRO Wi-Fi/USB link may re-provision
                         (never|fetch-only|full; default: full). never: no cloud
                         fetch and no CoAP; fetch-only: the cloud fetch and a
                         retry with its keys, never CoAP /cert /dh. Also settable
                         with MLM2PRO_REPROVISION; the flag wins.
  --after-update <ver>   Set by the built-in update on the new process; only
                         adds restart notes to the log. Do not use by hand.
  --openapi-scenario <name>
                         Run one OpenAPI scenario: the app's real OpenConnect
                         client against the built-in GSPro-like tester with a
                         simulated launch monitor — no hardware, no GUI. Writes
                         the tester's timeline to --out (default
                         /tmp/mlm2pro-bt-app/openapi-scenarios/<name>/) and
                         backs it up to research/tests/. Exits 0 when the
                         indicator sequence matches.
                         Scenarios: fw6-normal, fw4-normal, square-normal,
                         no-202, status-200-off, ball-field-off
  --out <dir>            Output folder for --openapi-scenario
  --putting-eval <dir>   Run offline putting ball auto-calibration evaluation
                         on a folder of PNG/JPG frames and exit. An optional
                         balls.txt there (lines: <name> <x> <y>, frame pixels)
                         also measures each ball as if clicked
  --putting-record <dir> Save what the putting tracker sees (the saved camera,
                         mode and camera profile): --frames as PNGs at the
                         tracker's size, or --seconds every raw frame at the
                         camera's own rate
  --frames <n>           Frames for --putting-record (default 60)
  --seconds <s>          Record at the camera's full rate for s seconds
                         (1 to 120; with --putting-record, not with --frames)
  --putting-replay <dir> Replay recorded frames through the putting tracker
                         offline: detections, coverage, missed runs, putts
  -h, --help             Print this help and exit

Headless runs skip the alignment window. On FW 4.x Native Wi-Fi the device is
armed as soon as the session is ready, with or without --arm.

Examples:
  ./mlm2pro-bt-app --headless --timeout 35 --arm --disarm
  ./mlm2pro-bt-app --sequence \"ble:connect,arm,disarm,disconnect;wifi:connect,arm,disarm,disconnect;usb:connect,arm,disarm,disconnect\"

Hotkey remote test command (sends real keys — run it on purpose):
  mlm2pro-bt-app --remote-test <key> [key ...] [flags]
  mlm2pro-bt-app --list-remote-keys

  Keys are allow-listed specs: a, f5, up, space, ctrl+m, ...
  --hold-ms <ms>     Hold each key that long before releasing (hold test)
  --repeat <n>       Send the whole sequence n times (rate-limit test)
  --gap-ms <ms>      Pause between keys
  --front-pid <pid>  Bring that process's window to the front first
  --max-hold-ms <ms> Shorten the max-hold limit (auto-release test)

Windows example, with Notepad open and focused:
  mlm2pro-bt-app --remote-test a b c ctrl+m f5 up down space --gap-ms 300
";

fn parse_cli_args_from<I, S>(args: I) -> Result<Option<CliOptions>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut opts = CliOptions {
        headless: false,
        ble_bond_policy: None,
        reprovision: None,
        after_update: None,
        disconnect_only: false,
        arm: false,
        disarm: false,
        cameras: Vec::new(),
        timeout_secs: DEFAULT_HEADLESS_TIMEOUT_SECS,
        sequence: None,
        step_timeout_secs: None,
        remote_test: None,
        list_remote_keys: false,
        openapi_scenario: None,
        scenario_out: None,
        putting_eval_dir: None,
        putting_record_dir: None,
        putting_record_frames: None,
        putting_record_seconds: None,
        putting_replay_dir: None,
    };
    let mut timeout_specified = false;
    // After `--remote-test`, every argument that is not another flag is a
    // key spec.
    let mut collecting_keys = false;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let a = arg.as_ref();
        if collecting_keys && !a.starts_with("--") {
            opts.remote_test
                .get_or_insert_with(remote::RemoteTestOpts::default)
                .keys
                .push(a.to_string());
            continue;
        }
        collecting_keys = false;
        match a {
            "-h" | "--help" => return Ok(None),
            "--headless" => opts.headless = true,
            "--arm" => opts.arm = true,
            update_restart::AFTER_UPDATE_ARG => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--after-update requires the previous version".to_string())?;
                opts.after_update = Some(value.as_ref().to_string());
            }
            "--reprovision" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--reprovision requires a value".to_string())?;
                launch_monitor::mlm::v3::reprovision::ReprovisionMode::parse(value.as_ref())
                    .map_err(|e| format!("--reprovision: {e}"))?;
                opts.reprovision = Some(value.as_ref().to_string());
            }
            "--ble-bond-policy" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--ble-bond-policy requires a value".to_string())?;
                ble::bond_policy::BondPolicy::parse(value.as_ref())
                    .map_err(|e| format!("--ble-bond-policy: {e}"))?;
                opts.ble_bond_policy = Some(value.as_ref().to_string());
            }
            "--camera" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--camera requires 0, 1 or a list like 0,1".to_string())?;
                headless_camera::parse_camera_ids(value.as_ref(), &mut opts.cameras)?;
            }
            "--disarm" => {
                opts.arm = true;
                opts.disarm = true;
            }
            "--disconnect-only" => {
                opts.headless = true;
                opts.disconnect_only = true;
            }
            "--sequence" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--sequence requires a plan string".to_string())?;
                opts.headless = true;
                opts.sequence = Some(sequence::parse_plan(value.as_ref())?);
            }
            "--step-timeout" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--step-timeout requires a value in seconds".to_string())?;
                let parsed = value
                    .as_ref()
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --step-timeout value: {}", value.as_ref()))?;
                if parsed == 0 {
                    return Err("--step-timeout must be at least 1 second".to_string());
                }
                opts.step_timeout_secs = Some(parsed);
            }
            "--timeout" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--timeout requires a value in seconds".to_string())?;
                let parsed = value
                    .as_ref()
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --timeout value: {}", value.as_ref()))?;
                if parsed == 0 {
                    return Err("--timeout must be at least 1 second".to_string());
                }
                opts.timeout_secs = parsed;
                timeout_specified = true;
            }
            "--list-remote-keys" => opts.list_remote_keys = true,
            "--openapi-scenario" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--openapi-scenario requires a scenario name".to_string())?;
                opts.openapi_scenario = Some(value.as_ref().to_string());
            }
            "--out" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--out requires a folder".to_string())?;
                opts.scenario_out = Some(PathBuf::from(value.as_ref()));
            }
            "--putting-eval" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--putting-eval requires a frames folder".to_string())?;
                opts.putting_eval_dir = Some(PathBuf::from(value.as_ref()));
            }
            "--putting-record" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--putting-record requires a folder".to_string())?;
                opts.putting_record_dir = Some(PathBuf::from(value.as_ref()));
            }
            "--frames" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--frames requires a number".to_string())?;
                let n: usize = value
                    .as_ref()
                    .parse()
                    .map_err(|_| "--frames must be a number from 1 to 600".to_string())?;
                if !(1..=600).contains(&n) {
                    return Err("--frames must be a number from 1 to 600".to_string());
                }
                opts.putting_record_frames = Some(n);
            }
            "--seconds" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--seconds requires a number".to_string())?;
                let n: u32 = value
                    .as_ref()
                    .parse()
                    .map_err(|_| "--seconds must be a number from 1 to 120".to_string())?;
                if !(1..=120).contains(&n) {
                    return Err("--seconds must be a number from 1 to 120".to_string());
                }
                opts.putting_record_seconds = Some(n);
            }
            "--putting-replay" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--putting-replay requires a frames folder".to_string())?;
                opts.putting_replay_dir = Some(PathBuf::from(value.as_ref()));
            }
            "--remote-test" => {
                collecting_keys = true;
                opts.remote_test
                    .get_or_insert_with(remote::RemoteTestOpts::default);
            }
            "--hold-ms" | "--repeat" | "--gap-ms" | "--front-pid" | "--max-hold-ms" => {
                let rt = opts
                    .remote_test
                    .as_mut()
                    .ok_or_else(|| format!("{a} requires --remote-test"))?;
                let value = iter.next().ok_or_else(|| format!("{a} requires a value"))?;
                let value = value.as_ref();
                let parsed = value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid {a} value: {value}"))?;
                match a {
                    "--hold-ms" => rt.hold_ms = Some(parsed),
                    "--repeat" => rt.repeat = parsed.max(1),
                    "--gap-ms" => rt.gap_ms = parsed,
                    "--front-pid" => {
                        rt.front_pid = Some(
                            u32::try_from(parsed)
                                .map_err(|_| format!("invalid {a} value: {value}"))?,
                        )
                    }
                    "--max-hold-ms" => rt.max_hold_ms = Some(parsed),
                    _ => {}
                }
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    if !opts.headless && (opts.arm || opts.disarm || timeout_specified || !opts.cameras.is_empty())
    {
        return Err(
            "headless flags (--arm, --disarm, --camera, --timeout) require --headless".to_string(),
        );
    }
    if opts.sequence.is_some() && !opts.cameras.is_empty() {
        return Err("--camera cannot be combined with --sequence".to_string());
    }
    if opts.step_timeout_secs.is_some() && opts.sequence.is_none() {
        return Err("--step-timeout requires --sequence".to_string());
    }
    if opts.sequence.is_some() && (opts.disconnect_only || opts.arm || opts.disarm) {
        return Err(
            "--sequence cannot be combined with --disconnect-only, --arm, or --disarm".to_string(),
        );
    }
    if opts.sequence.is_some() && !timeout_specified {
        opts.timeout_secs = sequence::DEFAULT_SEQUENCE_TIMEOUT_SECS;
    }
    if let Some(rt) = &opts.remote_test {
        if rt.keys.is_empty() {
            return Err("--remote-test needs at least one key".to_string());
        }
        if opts.headless
            || opts.arm
            || opts.disarm
            || timeout_specified
            || opts.sequence.is_some()
            || opts.step_timeout_secs.is_some()
        {
            return Err("--remote-test is a standalone command; it does not combine with the headless flags".to_string());
        }
    }
    if opts.list_remote_keys && (opts.headless || opts.remote_test.is_some()) {
        return Err("--list-remote-keys stands alone".to_string());
    }
    if let Some(name) = &opts.openapi_scenario {
        if opts.headless
            || opts.arm
            || opts.disarm
            || timeout_specified
            || opts.sequence.is_some()
            || opts.step_timeout_secs.is_some()
            || opts.remote_test.is_some()
            || opts.list_remote_keys
            || opts.disconnect_only
        {
            return Err("--openapi-scenario is a standalone command; it does not combine with the other flags".to_string());
        }
        if !scenario_names().contains(&name.as_str()) {
            return Err(format!(
                "unknown --openapi-scenario {name:?}; known: {}",
                scenario_names().join(", ")
            ));
        }
    }
    if opts.scenario_out.is_some() && opts.openapi_scenario.is_none() {
        return Err("--out requires --openapi-scenario".to_string());
    }
    if opts.putting_record_frames.is_some() && opts.putting_record_dir.is_none() {
        return Err("--frames requires --putting-record".to_string());
    }
    if opts.putting_record_seconds.is_some() && opts.putting_record_dir.is_none() {
        return Err("--seconds requires --putting-record".to_string());
    }
    if opts.putting_record_frames.is_some() && opts.putting_record_seconds.is_some() {
        return Err("--frames and --seconds are alternatives for --putting-record".to_string());
    }
    let putting_standalone = opts.putting_eval_dir.is_some()
        || opts.putting_record_dir.is_some()
        || opts.putting_replay_dir.is_some();
    let putting_combined = [
        opts.putting_eval_dir.is_some() as usize,
        opts.putting_record_dir.is_some() as usize,
        opts.putting_replay_dir.is_some() as usize,
    ]
    .into_iter()
    .sum::<usize>()
        > 1;
    if putting_standalone
        && (opts.headless
            || opts.arm
            || opts.disarm
            || timeout_specified
            || opts.sequence.is_some()
            || opts.step_timeout_secs.is_some()
            || opts.remote_test.is_some()
            || opts.list_remote_keys
            || opts.disconnect_only
            || opts.openapi_scenario.is_some()
            || putting_combined)
    {
        return Err("--putting-eval, --putting-record and --putting-replay are standalone commands; they do not combine with the other flags".to_string());
    }

    Ok(Some(opts))
}

/// The scenario names, for the CLI validation.
fn scenario_names() -> Vec<&'static str> {
    open_connect::scenario::names()
}

fn parse_cli_args() -> Result<Option<CliOptions>, String> {
    parse_cli_args_from(std::env::args().skip(1))
}

/// Headless driver: connect, (optionally) arm/disarm, then always disconnect
/// cleanly and await the backend's ordered BLE/Wi-Fi teardown.
fn run_headless(
    ctx: SharedContext,
    cmd_rx: mpsc::UnboundedReceiver<BackendCommand>,
    opts: CliOptions,
) -> u8 {
    ctx.logger.enable_stdout_mirror();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: failed to start Tokio runtime: {e}");
            return 1;
        }
    };

    let backend_ctx = ctx.clone();
    let backend_opts = BackendOptions {
        headless: true,
        disconnect_only: opts.disconnect_only,
    };
    let backend_handle = runtime.spawn(backend::run(backend_ctx, cmd_rx, backend_opts));
    // Headless startup is done once the backend runs.
    ctx.finish_update_restart();

    let ok = runtime.block_on(async move {
        if opts.disconnect_only {
            ctx.logger
                .info("HEADLESS: --disconnect-only, sending clean disconnect");
            ctx.send(BackendCommand::Shutdown);
            let clean = join_backend_shutdown(&ctx, backend_handle, "HEADLESS").await;
            println!("HEADLESS: disconnect-only complete");
            return clean;
        }

        if let Some(plan) = opts.sequence {
            let (cancel_tx, mut cancel_rx) =
                tokio::sync::watch::channel::<Option<&'static str>>(None);
            let overall = Duration::from_secs(opts.timeout_secs);
            let watcher_tx = cancel_tx.clone();
            let watcher_logger = ctx.logger.clone();
            let watcher = tokio::spawn(async move {
                tokio::select! {
                    _ = tokio::time::sleep(overall) => {
                        watcher_logger.warn(format!(
                            "SEQ: overall timeout ({}s) reached",
                            overall.as_secs()
                        ));
                        let _ = watcher_tx.send(Some("overall timeout"));
                    }
                    res = tokio::signal::ctrl_c() => {
                        if res.is_ok() {
                            watcher_logger.warn("SEQ: Ctrl-C received, stopping cleanly");
                            let _ = watcher_tx.send(Some("interrupted (Ctrl-C)"));
                        }
                    }
                }
            });

            let config = sequence::SequenceConfig::for_cli(opts.step_timeout_secs);
            let mut driver = sequence::SharedContextDriver::new(ctx.clone(), &config);
            let records = sequence::run_sequence(&mut driver, &plan, config, &mut cancel_rx).await;
            watcher.abort();

            let cancelled = cancel_rx.borrow().is_some();
            let summary = sequence::format_summary_table(&records);
            ctx.logger.info(summary);

            // Always end with a clean disarm + disconnect before shutdown.
            ctx.send(MonitorCommand::Disarm);
            ctx.send(MonitorCommand::Disconnect);
            ctx.send(BackendCommand::Shutdown);
            let shutdown_ok = join_backend_shutdown(&ctx, backend_handle, "HEADLESS").await;
            return !cancelled && sequence::all_passed(&records) && shutdown_ok;
        }

        let opts_cameras_empty = opts.cameras.is_empty();
        ctx.send(MonitorCommand::Connect);

        let driver_ctx = ctx.clone();
        let (opt_arm, opt_timeout) = (opts.arm, opts.timeout_secs);
        let driver = tokio::spawn(async move {
            while driver_ctx
                .monitor_status()
                .is_none_or(|status| status.link != MonitorLinkState::Connected)
            {
                tokio::time::sleep(HEADLESS_POLL_INTERVAL).await;
            }
            driver_ctx.logger.info("HEADLESS: link up");
            tokio::time::sleep(HEADLESS_POST_CONNECT_SETTLE).await;

            if !opts.cameras.is_empty() {
                run_camera_steps(&driver_ctx, &opts).await;
            } else if opts.arm {
                driver_ctx.send(MonitorCommand::Arm(ArmIntent::User));
                driver_ctx.logger.info("HEADLESS: ARM sent");
                if opts.disarm {
                    tokio::time::sleep(HEADLESS_DISARM_DELAY).await;
                    driver_ctx.send(MonitorCommand::Disarm);
                    driver_ctx.logger.info("HEADLESS: DISARM sent");
                    tokio::time::sleep(HEADLESS_POST_DISARM_SETTLE).await;
                    driver_ctx.logger.debug("HEADLESS: post-DISARM settle done");
                }
            } else {
                driver_ctx
                    .logger
                    .info("HEADLESS: no --arm given, idling until timeout");
                tokio::time::sleep(Duration::from_secs(opts.timeout_secs)).await;
            }
        });
        let driver_abort = driver.abort_handle();

        let driver_ok = match tokio::time::timeout(Duration::from_secs(opt_timeout), driver).await {
            Ok(Ok(())) => true,
            Ok(Err(e)) => {
                ctx.logger
                    .error(format!("HEADLESS: driver task failed: {e}"));
                false
            }
            Err(_) => {
                // Abort the driver so it cannot send Arm/Disarm after Shutdown.
                driver_abort.abort();
                ctx.logger
                    .info(format!("HEADLESS: {}s timeout reached", opt_timeout));
                // Timeout is expected when idling without --arm.
                !opt_arm
            }
        };

        if !opts_cameras_empty {
            ctx.send(MonitorCommand::StopAllCameraStreams);
        }
        ctx.send(BackendCommand::Shutdown);
        let shutdown_ok = join_backend_shutdown(&ctx, backend_handle, "HEADLESS").await;
        driver_ok && shutdown_ok
    });

    println!("HEADLESS: clean disconnect complete, exiting");
    if ok {
        0
    } else {
        1
    }
}

/// The `--camera` run: camera probes between the arm steps, in the order
/// `headless_camera::plan` gives. Armed probes wait for the unit's confirmation.
async fn run_camera_steps(ctx: &SharedContext, opts: &CliOptions) {
    use headless_camera::{Phase, Step};
    for step in headless_camera::plan(opts.arm, opts.disarm) {
        match step {
            Step::Probe(phase) => {
                if phase == Phase::Armed {
                    for _ in 0..40 {
                        let armed = ctx
                            .monitor_status()
                            .is_some_and(|s| s.armed && !s.arm_unconfirmed);
                        if armed {
                            break;
                        }
                        tokio::time::sleep(HEADLESS_POLL_INTERVAL).await;
                    }
                }
                headless_camera::probe(ctx, &opts.cameras, phase).await;
            }
            Step::Arm => {
                ctx.send(MonitorCommand::Arm(ArmIntent::User));
                ctx.logger.info("HEADLESS: ARM sent");
            }
            Step::Disarm => {
                ctx.send(MonitorCommand::Disarm);
                ctx.logger.info("HEADLESS: DISARM sent");
                tokio::time::sleep(HEADLESS_POST_DISARM_SETTLE).await;
            }
        }
    }
    ctx.send(MonitorCommand::StopAllCameraStreams);
}

/// Await the backend task's ordered shutdown within `SHUTDOWN_JOIN_TIMEOUT`,
/// logging rather than hanging if the join overruns.
async fn join_backend_shutdown(
    ctx: &SharedContext,
    mut handle: tokio::task::JoinHandle<()>,
    prefix: &str,
) -> bool {
    match tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, &mut handle).await {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            ctx.logger
                .error(format!("{prefix}: backend task failed: {e}"));
            false
        }
        Err(_) => {
            // Stop the task: left running it would go on driving the device
            // while the process exits.
            handle.abort();
            ctx.logger.error(format!(
                "{prefix}: backend shutdown join timed out - backend aborted"
            ));
            false
        }
    }
}

fn main() -> eframe::Result<()> {
    let opts = match parse_cli_args() {
        Ok(None) => {
            print!("{USAGE}");
            return Ok(());
        }
        Ok(Some(opts)) => opts,
        Err(msg) => {
            eprintln!("error: {msg}\n\n{USAGE}");
            std::process::exit(2);
        }
    };

    // The hotkey remote's explicit test commands run before anything else:
    // no settings, no backend, no GUI — just the injection engine.
    if opts.list_remote_keys {
        for spec in remote::list_key_specs() {
            println!("{spec}");
        }
        return Ok(());
    }
    if let Some(rt) = &opts.remote_test {
        std::process::exit(remote::run_cli_test(rt));
    }

    // The OpenAPI scenarios: the real client against the built-in tester,
    // with a simulated unit — before anything else starts, no GUI, no
    // hardware, no settings of the user's own.
    if let Some(name) = &opts.openapi_scenario {
        std::process::exit(open_connect::scenario::run_cli(
            name,
            opts.scenario_out.as_deref(),
        ));
    }
    if let Some(dir) = &opts.putting_eval_dir {
        std::process::exit(putting_tracker::eval::run_folder_cli(dir));
    }
    if let Some(dir) = &opts.putting_replay_dir {
        std::process::exit(putting_tracker::replay_frames::run_cli(dir));
    }
    if let Some(dir) = &opts.putting_record_dir {
        let path = settings::resolve_data_dir().join("Settings.json");
        let cfg = settings::load_settings(&path).putting.native_putting;
        match opts.putting_record_seconds {
            Some(seconds) => {
                std::process::exit(putting_tracker::record::run_seconds_cli(dir, seconds, &cfg));
            }
            None => {
                let count = opts.putting_record_frames.unwrap_or(60);
                std::process::exit(putting_tracker::record::run_record_cli(dir, count, &cfg));
            }
        }
    }

    // Started by the built-in update: leave a note before anything can fail
    // (a panic or a busy lock otherwise leaves no trace at all).
    if let Some(from) = &opts.after_update {
        let data_dir = settings::resolve_data_dir();
        update_restart::set_after_update(from);
        update_restart::install_early_panic_hook(data_dir.clone());
        update_restart::note_start(&data_dir, from, &updates::current_version_display());
    }

    // One GUI per data folder, checked before the log and the settings are
    // opened: a second instance would clobber both and fight over Bluetooth.
    // Unit tests never reach `main`; the cfg keeps the guard out of them.
    #[cfg(not(test))]
    let instance_lock = if opts.headless {
        None
    } else {
        match single_instance::acquire_in(
            &settings::resolve_data_dir(),
            single_instance::STARTUP_WAIT,
        ) {
            single_instance::Acquire::Acquired(lock) => Some(lock),
            single_instance::Acquire::Busy(path) => {
                if opts.after_update.is_some() {
                    update_restart::note_busy(&settings::resolve_data_dir());
                }
                eprintln!(
                    "MLM2PRO Bluetooth Connector is already running for this folder \
                     (lock held: {}). Exiting.",
                    path.display()
                );
                std::process::exit(1);
            }
            single_instance::Acquire::Unavailable(e) => {
                eprintln!("warning: single-instance lock unavailable ({e}); continuing without it");
                None
            }
        }
    };

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<BackendCommand>();
    let ctx = SharedContext::new(cmd_tx).with_headless(opts.headless);
    crash::install(&ctx.logger);

    // The test options: chosen once, here, never stored in the settings.
    let bond_policy = match ble::bond_policy::resolve(
        opts.ble_bond_policy.as_deref(),
        std::env::var(ble::bond_policy::ENV_VAR).ok().as_deref(),
    ) {
        Ok(policy) => policy,
        Err(msg) => {
            eprintln!("error: {msg}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    ble::bond_policy::set_policy(bond_policy);
    ble::bond_policy::log_active(&ctx.logger);
    let reprovision = match launch_monitor::mlm::v3::reprovision::resolve(
        opts.reprovision.as_deref(),
        std::env::var(launch_monitor::mlm::v3::reprovision::ENV_VAR)
            .ok()
            .as_deref(),
    ) {
        Ok(mode) => mode,
        Err(msg) => {
            eprintln!("error: {msg}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    launch_monitor::mlm::v3::reprovision::set_mode(reprovision);
    if reprovision == launch_monitor::mlm::v3::reprovision::ReprovisionMode::Full {
        ctx.logger.info("re-provision mode: full (default)");
    } else {
        ctx.logger.info(format!(
            "re-provision mode: {} (test option)",
            reprovision.name()
        ));
    }
    let exit_logger = ctx.logger.clone();

    if opts.headless {
        let code = run_headless(ctx, cmd_rx, opts);
        ble::bond_policy::undo_all_at_exit(&exit_logger);
        std::process::exit(i32::from(code));
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: failed to start Tokio runtime: {e}");
            std::process::exit(1);
        }
    };

    let backend_handle =
        runtime.spawn(backend::run(ctx.clone(), cmd_rx, BackendOptions::default()));

    // The main window's chrome follows the "Hide the title bar" setting as
    // it was saved: the window is opened with it, and a change applies after
    // restarting the app.
    let hide_title_bar = ctx.get_settings().application_settings.hide_title_bar;
    let viewport = ui::main_window_memory(&ctx)
        .configure(
            ui::window_chrome::main_viewport(ui::theme::viewport_builder(), hide_title_bar),
            1.0,
        )
        .with_min_inner_size(ui::MIN_MAIN_SIZE);

    #[cfg_attr(any(windows, target_os = "macos"), allow(unused_mut))]
    let mut options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    if ui::window_place::prefer_x11() {
        use winit::platform::x11::EventLoopBuilderExtX11;
        options.event_loop_builder = Some(Box::new(|builder| {
            builder.with_x11();
        }));
    }

    let gui_ctx = ctx.clone();
    let gui_result = eframe::run_native(
        "MLM2PRO Bluetooth Connector",
        options,
        Box::new(move |cc| Ok(Box::new(ui::AppShell::new(cc, gui_ctx)))),
    );

    // Ensure backend ordered teardown completes before dropping the Tokio runtime.
    ctx.send(BackendCommand::Shutdown);
    runtime.block_on(async {
        let _ = join_backend_shutdown(&ctx, backend_handle, "GUI").await;
    });

    ble::bond_policy::undo_all_at_exit(&exit_logger);

    // Only now: the new version wants the launch monitor, ports and files —
    // and the instance lock, which goes first.
    #[cfg(not(test))]
    drop(instance_lock);
    updates::start_installed_update(&ctx.logger, &ctx.data_dir);
    // The log thread's last wait: nothing queued leaves unwritten.
    ctx.logger.flush_now();

    gui_result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn putting_record_takes_a_folder_and_a_frame_count_and_stands_alone() {
        let opts = parse_cli_args_from(["--putting-record", "/tmp/x", "--frames", "30"])
            .unwrap()
            .unwrap();
        assert_eq!(opts.putting_record_dir, Some(PathBuf::from("/tmp/x")));
        assert_eq!(opts.putting_record_frames, Some(30));
        assert!(parse_cli_args_from(["--putting-record"]).is_err());
        assert!(parse_cli_args_from(["--frames", "30"]).is_err());
        assert!(parse_cli_args_from(["--putting-record", "/tmp/x", "--frames", "0"]).is_err());
        assert!(parse_cli_args_from(["--putting-record", "/tmp/x", "--frames", "601"]).is_err());
        assert!(parse_cli_args_from(["--putting-record", "/tmp/x", "--headless"]).is_err());
        assert!(
            parse_cli_args_from(["--putting-record", "/tmp/x", "--putting-eval", "/tmp/y"])
                .is_err()
        );
    }

    /// `--seconds <s>` records at the camera's full rate: 1 to 120 seconds,
    /// only with `--putting-record`, and never together with `--frames`.
    #[test]
    fn seconds_records_at_full_rate_and_excludes_frames() {
        let opts = parse_cli_args_from(["--putting-record", "/tmp/x", "--seconds", "5"])
            .unwrap()
            .unwrap();
        assert_eq!(opts.putting_record_dir, Some(PathBuf::from("/tmp/x")));
        assert_eq!(opts.putting_record_seconds, Some(5));
        assert!(parse_cli_args_from(["--putting-record", "/tmp/x", "--seconds", "1"]).is_ok());
        assert!(parse_cli_args_from(["--putting-record", "/tmp/x", "--seconds", "120"]).is_ok());
        assert!(parse_cli_args_from(["--putting-record", "/tmp/x", "--seconds", "0"]).is_err());
        assert!(parse_cli_args_from(["--putting-record", "/tmp/x", "--seconds", "121"]).is_err());
        assert!(parse_cli_args_from(["--putting-record", "/tmp/x", "--seconds"]).is_err());
        assert!(parse_cli_args_from(["--putting-record", "/tmp/x", "--seconds", "x"]).is_err());
        assert!(parse_cli_args_from(["--seconds", "5"]).is_err());
        assert!(parse_cli_args_from([
            "--putting-record",
            "/tmp/x",
            "--seconds",
            "5",
            "--frames",
            "30"
        ])
        .is_err());
        assert!(parse_cli_args_from([
            "--putting-record",
            "/tmp/x",
            "--seconds",
            "5",
            "--headless"
        ])
        .is_err());
        assert!(USAGE.contains("--seconds") && USAGE.contains("--putting-replay"));
    }

    /// `--putting-replay <dir>` stands alone, like the eval and record flags.
    #[test]
    fn putting_replay_is_standalone() {
        let opts = parse_cli_args_from(["--putting-replay", "/tmp/x"])
            .unwrap()
            .unwrap();
        assert_eq!(opts.putting_replay_dir, Some(PathBuf::from("/tmp/x")));
        assert!(parse_cli_args_from(["--putting-replay"]).is_err());
        assert!(parse_cli_args_from(["--putting-replay", "/tmp/x", "--headless"]).is_err());
        assert!(
            parse_cli_args_from(["--putting-replay", "/tmp/x", "--putting-record", "/tmp/y"])
                .is_err()
        );
        assert!(
            parse_cli_args_from(["--putting-replay", "/tmp/x", "--putting-eval", "/tmp/y"])
                .is_err()
        );
        assert!(parse_cli_args_from(["--putting-replay", "/tmp/x", "--frames", "30"]).is_err());
    }

    #[test]
    fn the_test_options_parse_and_bad_values_are_refused() {
        let opts = parse_cli_args_from(["--ble-bond-policy", "no-bond", "--reprovision", "never"])
            .unwrap()
            .unwrap();
        assert_eq!(opts.ble_bond_policy.as_deref(), Some("no-bond"));
        assert_eq!(opts.reprovision.as_deref(), Some("never"));
        let plain = parse_cli_args_from(["--headless"]).unwrap().unwrap();
        assert_eq!(plain.ble_bond_policy, None);
        assert_eq!(plain.reprovision, None);
        assert!(parse_cli_args_from(["--reprovision"]).is_err());
        assert!(parse_cli_args_from(["--reprovision", "always"]).is_err());
        assert!(parse_cli_args_from(["--ble-bond-policy"]).is_err());
        assert!(parse_cli_args_from(["--ble-bond-policy", "bond"]).is_err());
        assert!(USAGE.contains("--ble-bond-policy") && USAGE.contains("--reprovision"));
    }

    #[test]
    fn the_bond_policy_flag_beats_the_environment() {
        use ble::bond_policy::{resolve, BondPolicy};
        assert_eq!(
            resolve(Some("no-trust"), Some("no-bond")),
            Ok(BondPolicy::NoTrust)
        );
        assert_eq!(resolve(None, Some("undo-after")), Ok(BondPolicy::UndoAfter));
    }

    #[tokio::test]
    async fn backend_shutdown_join_completes_within_timeout() {
        let (tx, mut rx) = mpsc::unbounded_channel::<BackendCommand>();
        let backend_handle = tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                if matches!(cmd, BackendCommand::Shutdown) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        });

        tx.send(BackendCommand::Shutdown).expect("channel open");
        let joined = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, backend_handle).await;
        assert!(
            joined.is_ok(),
            "backend task did not finish within SHUTDOWN_JOIN_TIMEOUT"
        );
        joined.unwrap().expect("backend task did not panic");
    }

    #[test]
    fn cli_arg_parsing_validates_flags_and_timeout() {
        assert_eq!(parse_cli_args_from(["--help"]).unwrap(), None);
        assert!(parse_cli_args_from(["--arm"]).is_err());
        assert!(parse_cli_args_from(["--headless", "--timeout", "0"]).is_err());
        let opts = parse_cli_args_from(["--headless", "--disarm", "--timeout", "20"])
            .unwrap()
            .unwrap();
        assert!(opts.headless && opts.arm && opts.disarm);
        assert_eq!(opts.timeout_secs, 20);
        let disc = parse_cli_args_from(["--disconnect-only"]).unwrap().unwrap();
        assert!(disc.headless && disc.disconnect_only);

        let cam = parse_cli_args_from(["--headless", "--camera", "0,1", "--camera", "1", "--arm"])
            .unwrap()
            .unwrap();
        assert_eq!(cam.cameras, [0, 1]);
        assert!(parse_cli_args_from(["--camera", "0"]).is_err());
        assert!(parse_cli_args_from(["--headless", "--camera", "3"]).is_err());
        assert!(parse_cli_args_from(["--headless", "--camera"]).is_err());
        let seq = parse_cli_args_from(["--sequence", "ble:connect,arm,disarm,disconnect"])
            .unwrap()
            .unwrap();
        assert!(seq.headless);
        assert!(seq.sequence.is_some());
        assert_eq!(seq.timeout_secs, sequence::DEFAULT_SEQUENCE_TIMEOUT_SECS);
        assert_eq!(seq.step_timeout_secs, None);

        let seq_custom = parse_cli_args_from([
            "--sequence",
            "wifi:connect,disconnect",
            "--step-timeout",
            "15",
            "--timeout",
            "180",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(seq_custom.step_timeout_secs, Some(15));
        assert_eq!(seq_custom.timeout_secs, 180);

        let after = parse_cli_args_from(["--after-update", "v1.2.3"])
            .unwrap()
            .unwrap();
        assert_eq!(after.after_update.as_deref(), Some("v1.2.3"));
        assert!(!after.headless);
        let both = parse_cli_args_from(["--headless", "--after-update", "v1", "--arm"])
            .unwrap()
            .unwrap();
        assert!(both.headless && both.arm && both.after_update.is_some());
        assert_eq!(
            parse_cli_args_from(["--headless"])
                .unwrap()
                .unwrap()
                .after_update,
            None
        );
        assert!(parse_cli_args_from(["--after-update"]).is_err());
        assert!(USAGE.contains("--after-update"));

        assert!(parse_cli_args_from(["--step-timeout", "10"]).is_err());
        assert!(parse_cli_args_from(["--sequence", "ble:connect", "--step-timeout", "0"]).is_err());
        assert!(parse_cli_args_from(["--sequence", "ble:connect", "--arm"]).is_err());
        assert!(parse_cli_args_from(["--sequence", "ble:connect", "--disconnect-only"]).is_err());
    }

    #[test]
    fn the_openapi_scenario_flag_parses_and_stands_alone() {
        let opts = parse_cli_args_from(["--openapi-scenario", "fw6-normal", "--out", "/tmp/x"])
            .unwrap()
            .unwrap();
        assert_eq!(opts.openapi_scenario.as_deref(), Some("fw6-normal"));
        assert_eq!(opts.scenario_out, Some(PathBuf::from("/tmp/x")));
        assert!(parse_cli_args_from(["--openapi-scenario"]).is_err());
        assert!(parse_cli_args_from(["--openapi-scenario", "nope"]).is_err());
        assert!(parse_cli_args_from(["--out", "/tmp/x"]).is_err());
        assert!(parse_cli_args_from(["--openapi-scenario", "fw6-normal", "--headless"]).is_err());
        assert!(USAGE.contains("--openapi-scenario"));
    }
}
