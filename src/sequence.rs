//! Scripted headless live-test sequence runner (`--sequence`).
//!
//! Runs multiple connection-mode test blocks (`ble`, `wifi`, `usb`) in a single
//! process and single backend run by applying Connection Mode changes through
//! the same `SharedContext::update_settings` -> `BackendCommand::SettingsUpdated`
//! path as the Settings UI.

use crate::launch_monitor::mlm2pro::{ConnectionMode, Mlm2ProView};
use crate::launch_monitor::{
    ArmIntent, LaunchMonitorKind, MonitorCommand, MonitorLinkState, MonitorStatus, TransportKind,
};
use crate::state::SharedContext;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Overall timeout default when `--sequence` is used without `--timeout` (20 minutes).
pub const DEFAULT_SEQUENCE_TIMEOUT_SECS: u64 = 20 * 60;
pub const DEFAULT_CONNECT_STEP_TIMEOUT: Duration = Duration::from_secs(60);
pub const DEFAULT_ACTION_STEP_TIMEOUT: Duration = Duration::from_secs(20);
pub const DEFAULT_SETTLE_PAUSE: Duration = Duration::from_secs(2);
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(200);
pub const MODE_SWITCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Connection mode token in a `--sequence` plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceMode {
    Ble,
    Wifi,
    Usb,
}

impl SequenceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ble => "ble",
            Self::Wifi => "wifi",
            Self::Usb => "usb",
        }
    }

    pub fn connection_mode(self) -> ConnectionMode {
        match self {
            Self::Ble => ConnectionMode::ThirdPartyBle,
            Self::Wifi => ConnectionMode::NativeWifi,
            Self::Usb => ConnectionMode::Usb,
        }
    }

    pub fn expected_transports(self) -> &'static [TransportKind] {
        match self {
            Self::Ble => &[TransportKind::Ble],
            Self::Wifi => &[TransportKind::Ble, TransportKind::Wifi],
            Self::Usb => &[TransportKind::Usb],
        }
    }
}

/// Single step token inside a mode block of a `--sequence` plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceStep {
    Connect,
    Arm,
    Disarm,
    Disconnect,
    Wait(u64),
}

impl SequenceStep {
    pub fn default_timeout(self) -> Duration {
        match self {
            Self::Connect => DEFAULT_CONNECT_STEP_TIMEOUT,
            Self::Arm | Self::Disarm | Self::Disconnect => DEFAULT_ACTION_STEP_TIMEOUT,
            Self::Wait(secs) => Duration::from_secs(secs),
        }
    }
}

impl fmt::Display for SequenceStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect => f.write_str("connect"),
            Self::Arm => f.write_str("arm"),
            Self::Disarm => f.write_str("disarm"),
            Self::Disconnect => f.write_str("disconnect"),
            Self::Wait(secs) => write!(f, "wait{secs}"),
        }
    }
}

/// One `mode:step,step,...` block in a sequence plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeBlock {
    pub mode: SequenceMode,
    pub steps: Vec<SequenceStep>,
}

/// Parsed `--sequence` plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequencePlan {
    pub blocks: Vec<ModeBlock>,
}

/// Parse a `--sequence` plan string such as:
/// `"ble:connect,arm,disarm,disconnect;wifi:connect,arm,disarm,disconnect"`.
pub fn parse_plan(input: &str) -> Result<SequencePlan, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("sequence plan is empty".to_string());
    }

    let mut blocks = Vec::new();
    for raw_block in trimmed.split(';') {
        let block = raw_block.trim();
        if block.is_empty() {
            return Err("sequence contains an empty mode block".to_string());
        }
        let Some((raw_mode, raw_steps)) = block.split_once(':') else {
            return Err(format!(
                "missing ':' in mode block '{block}' (expected mode:step,step,...)"
            ));
        };

        let mode = match raw_mode.trim().to_ascii_lowercase().as_str() {
            "ble" => SequenceMode::Ble,
            "wifi" => SequenceMode::Wifi,
            "usb" => SequenceMode::Usb,
            other => {
                return Err(format!(
                    "unknown mode '{other}' (expected ble, wifi, or usb)"
                ));
            }
        };

        let raw_steps = raw_steps.trim();
        if raw_steps.is_empty() {
            return Err(format!("mode '{}' has no steps", mode.as_str()));
        }

        let mut steps = Vec::new();
        for raw_step in raw_steps.split(',') {
            let s = raw_step.trim().to_ascii_lowercase();
            if s.is_empty() {
                return Err(format!("mode '{}' contains an empty step", mode.as_str()));
            }
            let step = match s.as_str() {
                "connect" => SequenceStep::Connect,
                "arm" => SequenceStep::Arm,
                "disarm" => SequenceStep::Disarm,
                "disconnect" => SequenceStep::Disconnect,
                other if other.starts_with("wait") => {
                    let rest = &other[4..];
                    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(format!(
                            "invalid wait step '{other}' (expected wait<N> with positive integer seconds)"
                        ));
                    }
                    let secs = rest
                        .parse::<u64>()
                        .map_err(|_| format!("invalid wait duration in '{other}'"))?;
                    if secs == 0 {
                        return Err("wait step duration must be at least 1 second".to_string());
                    }
                    SequenceStep::Wait(secs)
                }
                other => {
                    return Err(format!(
                        "unknown step '{other}' (expected connect, arm, disarm, disconnect, or wait<N>)"
                    ));
                }
            };
            steps.push(step);
        }

        blocks.push(ModeBlock { mode, steps });
    }

    Ok(SequencePlan { blocks })
}

/// Outcome of one sequence step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    Pass,
    Fail(String),
    Skipped,
}

impl StepOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail(_) => "FAIL",
            Self::Skipped => "SKIPPED",
        }
    }
}

/// Recorded result for one step, used for the final summary table and exit code.
#[derive(Debug, Clone)]
pub struct StepRecord {
    pub mode: SequenceMode,
    pub step: SequenceStep,
    pub outcome: StepOutcome,
    pub elapsed: Duration,
}

/// Timing knobs for [`run_sequence`].
#[derive(Debug, Clone, Copy)]
pub struct SequenceConfig {
    pub step_timeout_override: Option<Duration>,
    pub settle_pause: Duration,
    pub poll_interval: Duration,
    pub mode_switch_timeout: Duration,
}

impl SequenceConfig {
    pub fn for_cli(step_timeout_secs: Option<u64>) -> Self {
        Self {
            step_timeout_override: step_timeout_secs.map(Duration::from_secs),
            settle_pause: DEFAULT_SETTLE_PAUSE,
            poll_interval: DEFAULT_POLL_INTERVAL,
            mode_switch_timeout: MODE_SWITCH_TIMEOUT,
        }
    }

    pub fn timeout_for(&self, step: SequenceStep) -> Duration {
        match step {
            SequenceStep::Wait(secs) => Duration::from_secs(secs),
            other => self
                .step_timeout_override
                .unwrap_or_else(|| other.default_timeout()),
        }
    }
}

/// Format one plain log line for a step outcome.
pub fn format_step_line(
    mode: SequenceMode,
    index: usize,
    total: usize,
    step: SequenceStep,
    outcome: &StepOutcome,
    elapsed: Duration,
) -> String {
    match outcome {
        StepOutcome::Pass => format!(
            "SEQ [{} {}/{}] {}: PASS in {:.1} s",
            mode.as_str(),
            index,
            total,
            step,
            elapsed.as_secs_f64()
        ),
        StepOutcome::Fail(reason) => format!(
            "SEQ [{} {}/{}] {}: FAIL: {}",
            mode.as_str(),
            index,
            total,
            step,
            reason
        ),
        StepOutcome::Skipped => format!(
            "SEQ [{} {}/{}] {}: SKIPPED",
            mode.as_str(),
            index,
            total,
            step
        ),
    }
}

/// Render the final summary table of every recorded step.
pub fn format_summary_table(records: &[StepRecord]) -> String {
    let mut out = String::new();
    out.push_str("SEQ summary:\n");
    out.push_str(&format!(
        "  {:<6} {:<12} {:<8} {:>8}\n",
        "MODE", "STEP", "RESULT", "SECONDS"
    ));
    out.push_str(&format!("  {}\n", "-".repeat(38)));
    for r in records {
        let secs = match r.outcome {
            StepOutcome::Skipped => "-".to_string(),
            _ => format!("{:.1}", r.elapsed.as_secs_f64()),
        };
        out.push_str(&format!(
            "  {:<6} {:<12} {:<8} {:>8}\n",
            r.mode.as_str(),
            r.step.to_string(),
            r.outcome.label(),
            secs
        ));
    }
    let passed = records
        .iter()
        .filter(|r| matches!(r.outcome, StepOutcome::Pass))
        .count();
    let failed = records
        .iter()
        .filter(|r| matches!(r.outcome, StepOutcome::Fail(_)))
        .count();
    let skipped = records
        .iter()
        .filter(|r| matches!(r.outcome, StepOutcome::Skipped))
        .count();
    out.push_str(&format!(
        "  Total: {passed} passed, {failed} failed, {skipped} skipped"
    ));
    out
}

/// Return `true` only when every recorded step passed (and there was at least one).
pub fn all_passed(records: &[StepRecord]) -> bool {
    !records.is_empty() && records.iter().all(|r| matches!(r.outcome, StepOutcome::Pass))
}

/// Check whether `status` confirms completion of `step`.
///
/// For `Connect`, the link counts as up only once the session is signed in
/// and set up. Every path writes a bare `"CONNECTED"` before its handshake or
/// session does (the 3rd-party BLE writes it right after the GATT link, the
/// FW 4.x RHost right after its TCP connect), so that exact line — and the
/// in-flight lines below — never confirm, while the session's own
/// `"CONNECTED, DISARMED"` / `"CONNECTED, READY"` / `"CONNECTED, ALIGN YOUR …"`
/// lines do. `"CONNECTING, SIGNING IN"` and `"CONNECTED, SETTING UP"` say the
/// sign-in or setup is still running; `"CONNECTED, NOT READY"` is a
/// resubscribe in flight, not a session.
pub fn step_confirmed(step: SequenceStep, status: &MonitorStatus) -> bool {
    match step {
        // `ready` is the driver's own "signed in and set up" signal.
        SequenceStep::Connect => status.link == MonitorLinkState::Connected && status.ready,
        // Only the unit's own ARM/DISARM answer counts, never the command
        // the app sent.
        SequenceStep::Arm => {
            status.link == MonitorLinkState::Connected && status.armed && !status.arm_unconfirmed
        }
        SequenceStep::Disarm => {
            status.link == MonitorLinkState::Connected && !status.armed && !status.arm_unconfirmed
        }
        SequenceStep::Disconnect => status.link == MonitorLinkState::Disconnected,
        SequenceStep::Wait(_) => true,
    }
}

/// Host abstraction used by [`run_sequence`] so the state machine is testable
/// without real Bluetooth/Wi-Fi/USB hardware.
pub trait SequenceDriver {
    fn current_connection_mode(&self) -> ConnectionMode;
    fn switch_mode(
        &mut self,
        mode: SequenceMode,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>>;
    fn send_command(&mut self, cmd: MonitorCommand);
    fn status(&self) -> Option<MonitorStatus>;
    /// The transport the live link actually rides on right now (`None` while
    /// nothing is connected): a BLE block that ends up on the LAN, or a Wi-Fi
    /// block that ends up on the cable's peer, did not connect as asked.
    fn link_transport(&self) -> Option<TransportKind>;
    fn log_line(&self, line: String);
}

/// Live driver backed by [`SharedContext`] and the real backend task.
pub struct SharedContextDriver {
    ctx: SharedContext,
    mode_switch_timeout: Duration,
    poll_interval: Duration,
}

impl SharedContextDriver {
    pub fn new(ctx: SharedContext, config: &SequenceConfig) -> Self {
        Self {
            ctx,
            mode_switch_timeout: config.mode_switch_timeout,
            poll_interval: config.poll_interval,
        }
    }
}

impl SequenceDriver for SharedContextDriver {
    fn current_connection_mode(&self) -> ConnectionMode {
        self.ctx.get_settings().monitors.mlm2pro.connection_mode
    }

    fn switch_mode(
        &mut self,
        mode: SequenceMode,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        let target = mode.connection_mode();
        let expected_transports = mode.expected_transports();
        let timeout = self.mode_switch_timeout;
        let poll = self.poll_interval;
        Box::pin(async move {
            if self
                .ctx
                .monitor_status()
                .is_some_and(|s| s.link != MonitorLinkState::Disconnected)
            {
                return Err("cannot switch mode while connected".to_string());
            }
            self.ctx.logger.info(format!(
                "SEQ: switching connection mode to {} ({target:?})",
                mode.as_str()
            ));
            // Same in-app path as changing Connection Mode in Settings: persist
            // the setting and notify the backend (`SettingsUpdated`), which
            // awaits `monitor.settings_changed()` and updates capabilities.
            self.ctx.update_settings(|s| {
                s.monitors.mlm2pro.connection_mode = target;
            });
            let deadline = Instant::now() + timeout;
            loop {
                let matches = self
                    .ctx
                    .read_ui(|ui| ui.monitor_capabilities.transports == expected_transports);
                if matches {
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "mode switch timeout after {:.1} s",
                        timeout.as_secs_f64()
                    ));
                }
                tokio::time::sleep(poll).await;
            }
        })
    }

    fn send_command(&mut self, cmd: MonitorCommand) {
        self.ctx.send(cmd);
    }

    fn status(&self) -> Option<MonitorStatus> {
        self.ctx.monitor_status()
    }

    fn link_transport(&self) -> Option<TransportKind> {
        let status = self.ctx.monitor_status()?;
        if status.link != MonitorLinkState::Connected {
            return None;
        }
        // The LAN flag plus the link's own address: a 192.168.36.x peer is the
        // unit's USB cable, any other LAN address is the home Wi-Fi. With no
        // LAN flag the link is the Bluetooth one.
        let (lan, ip) = self.ctx.read_ui(|ui| {
            (
                ui.mlm2pro().v3_lan_connected || ui.mlm2pro().native_rhost_connected,
                ui.mlm2pro().native_wifi_ip.clone(),
            )
        });
        if lan {
            return Some(if on_usb_subnet(&ip) {
                TransportKind::Usb
            } else {
                TransportKind::Wifi
            });
        }
        // The MLM2XPRO's V3 engine publishes no LAN flag and no address for
        // its link, so a connected XPRO's transport cannot be told apart from
        // Bluetooth here: `None` says exactly that, and no block fails on it.
        if self.ctx.get_settings().monitors.active_monitor == LaunchMonitorKind::Mlm2xPro {
            return None;
        }
        Some(TransportKind::Ble)
    }

    fn log_line(&self, line: String) {
        self.ctx.logger.info(line);
    }
}

/// Whether the link's address is the unit's USB cable peer (192.168.36.0/24):
/// a Wi-Fi or BLE block ending up here would ride the cable unnoticed.
fn on_usb_subnet(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>()
        .is_ok_and(crate::launch_monitor::mlm::ids::on_usb_subnet)
}

/// The transport in the plain words the SEQ log uses.
fn transport_label(transport: Option<TransportKind>) -> String {
    match transport {
        Some(TransportKind::Ble) => "Bluetooth".to_string(),
        Some(TransportKind::Wifi) => "Wi-Fi".to_string(),
        Some(TransportKind::Usb) => "the USB cable".to_string(),
        None => "unknown (the unit does not report it)".to_string(),
    }
}

/// Whether the transport a confirmed connect actually rode contradicts the
/// block that asked for it: the cable stays plugged in during the Wi-Fi block,
/// so a link on the cable's peer is not a Wi-Fi connect, however it got there.
fn transport_mismatch(mode: SequenceMode, transport: Option<TransportKind>) -> Option<String> {
    let want = match mode {
        SequenceMode::Ble => TransportKind::Ble,
        SequenceMode::Wifi => TransportKind::Wifi,
        SequenceMode::Usb => TransportKind::Usb,
    };
    match transport {
        Some(TransportKind::Usb) if mode == SequenceMode::Wifi => Some(
            "the link came up on the USB cable address while Wi-Fi was asked for".to_string(),
        ),
        Some(actual) if actual != want => Some(format!(
            "the link rode {actual:?} while the {} block asked for {want:?}",
            mode.as_str()
        )),
        _ => None,
    }
}

async fn sleep_or_cancel(
    duration: Duration,
    cancel: &mut watch::Receiver<Option<&'static str>>,
) -> Option<&'static str> {
    if let Some(reason) = *cancel.borrow() {
        return Some(reason);
    }
    tokio::select! {
        _ = tokio::time::sleep(duration) => None,
        res = cancel.changed() => {
            if res.is_ok() {
                *cancel.borrow()
            } else {
                None
            }
        }
    }
}

async fn wait_for_confirmation<D: SequenceDriver>(
    driver: &D,
    step: SequenceStep,
    timeout: Duration,
    poll_interval: Duration,
    cancel: &mut watch::Receiver<Option<&'static str>>,
) -> StepOutcome {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(reason) = *cancel.borrow() {
            return StepOutcome::Fail(reason.to_string());
        }
        if let Some(status) = driver.status() {
            if step_confirmed(step, &status) {
                return StepOutcome::Pass;
            }
            if matches!(step, SequenceStep::Arm | SequenceStep::Disarm)
                && status.link == MonitorLinkState::Disconnected
            {
                return StepOutcome::Fail("link disconnected while waiting".to_string());
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return StepOutcome::Fail(format!("timeout after {:.1} s", timeout.as_secs_f64()));
        }
        let sleep_for = (deadline - now).min(poll_interval);
        if let Some(reason) = sleep_or_cancel(sleep_for, cancel).await {
            return StepOutcome::Fail(reason.to_string());
        }
    }
}

async fn try_disconnect<D: SequenceDriver>(
    driver: &mut D,
    timeout: Duration,
    poll_interval: Duration,
    cancel: &mut watch::Receiver<Option<&'static str>>,
) -> bool {
    driver.send_command(MonitorCommand::Disconnect);
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = driver.status() {
            if status.link == MonitorLinkState::Disconnected {
                return true;
            }
        }
        if Instant::now() >= deadline || cancel.borrow().is_some() {
            return false;
        }
        tokio::time::sleep(poll_interval).await;
    }
}

/// Execute `plan` sequentially against `driver`, returning one [`StepRecord`]
/// per step in the plan (including `SKIPPED` entries after failures or cancellation).
pub async fn run_sequence<D: SequenceDriver>(
    driver: &mut D,
    plan: &SequencePlan,
    config: SequenceConfig,
    cancel: &mut watch::Receiver<Option<&'static str>>,
) -> Vec<StepRecord> {
    let mut records = Vec::new();
    let disconnect_timeout = config.timeout_for(SequenceStep::Disconnect);

    for block in &plan.blocks {
        let total = block.steps.len();
        let mut aborted = cancel.borrow().is_some();

        // Switch connection mode only while disconnected.
        if !aborted && driver.current_connection_mode() != block.mode.connection_mode() {
            // Always send Disconnect first so a live session ends and
            // `user_disconnected` stays set across `settings_changed` even when
            // Auto-Connect is enabled.
            let was_connected = driver
                .status()
                .is_some_and(|s| s.link != MonitorLinkState::Disconnected);
            driver.send_command(MonitorCommand::Disconnect);
            if was_connected {
                let disconnected =
                    try_disconnect(driver, disconnect_timeout, config.poll_interval, cancel).await;
                if !disconnected {
                    let reason = (*cancel.borrow())
                        .unwrap_or("cannot switch mode while connected")
                        .to_string();
                    let first_step = block.steps[0];
                    let outcome = StepOutcome::Fail(reason);
                    driver.log_line(format_step_line(
                        block.mode,
                        1,
                        total,
                        first_step,
                        &outcome,
                        Duration::ZERO,
                    ));
                    records.push(StepRecord {
                        mode: block.mode,
                        step: first_step,
                        outcome,
                        elapsed: Duration::ZERO,
                    });
                    for (idx, &step) in block.steps.iter().enumerate().skip(1) {
                        let skipped = StepOutcome::Skipped;
                        driver.log_line(format_step_line(
                            block.mode,
                            idx + 1,
                            total,
                            step,
                            &skipped,
                            Duration::ZERO,
                        ));
                        records.push(StepRecord {
                            mode: block.mode,
                            step,
                            outcome: skipped,
                            elapsed: Duration::ZERO,
                        });
                    }
                    continue;
                }
            }

            if let Err(err) = driver.switch_mode(block.mode).await {
                let first_step = block.steps[0];
                let outcome = StepOutcome::Fail(err);
                driver.log_line(format_step_line(
                    block.mode,
                    1,
                    total,
                    first_step,
                    &outcome,
                    Duration::ZERO,
                ));
                records.push(StepRecord {
                    mode: block.mode,
                    step: first_step,
                    outcome,
                    elapsed: Duration::ZERO,
                });
                for (idx, &step) in block.steps.iter().enumerate().skip(1) {
                    let skipped = StepOutcome::Skipped;
                    driver.log_line(format_step_line(
                        block.mode,
                        idx + 1,
                        total,
                        step,
                        &skipped,
                        Duration::ZERO,
                    ));
                    records.push(StepRecord {
                        mode: block.mode,
                        step,
                        outcome: skipped,
                        elapsed: Duration::ZERO,
                    });
                }
                continue;
            }
        }

        let mut mode_failed = aborted;
        for (idx, &step) in block.steps.iter().enumerate() {
            let step_num = idx + 1;
            if mode_failed || cancel.borrow().is_some() {
                mode_failed = true;
                let outcome = StepOutcome::Skipped;
                driver.log_line(format_step_line(
                    block.mode,
                    step_num,
                    total,
                    step,
                    &outcome,
                    Duration::ZERO,
                ));
                records.push(StepRecord {
                    mode: block.mode,
                    step,
                    outcome,
                    elapsed: Duration::ZERO,
                });
                continue;
            }

            let started = Instant::now();
            let outcome = match step {
                SequenceStep::Wait(secs) => {
                    match sleep_or_cancel(Duration::from_secs(secs), cancel).await {
                        Some(reason) => StepOutcome::Fail(reason.to_string()),
                        None => StepOutcome::Pass,
                    }
                }
                SequenceStep::Connect => {
                    driver.send_command(MonitorCommand::Connect);
                    let confirmed = wait_for_confirmation(
                        driver,
                        step,
                        config.timeout_for(step),
                        config.poll_interval,
                        cancel,
                    )
                    .await;
                    if !matches!(confirmed, StepOutcome::Pass) {
                        confirmed
                    } else {
                        // The SEQ log says which transport the link actually
                        // uses, and a block whose link rode another transport
                        // (the plugged-in cable during Wi-Fi, above all) fails
                        // instead of passing on a wrong link.
                        let transport = driver.link_transport();
                        driver.log_line(format!(
                            "SEQ [{} {}/{}] connect: the link rides on {}",
                            block.mode.as_str(),
                            step_num,
                            total,
                            transport_label(transport),
                        ));
                        match transport_mismatch(block.mode, transport) {
                            Some(reason) => StepOutcome::Fail(reason),
                            None => confirmed,
                        }
                    }
                }
                SequenceStep::Arm => {
                    driver.send_command(MonitorCommand::Arm(ArmIntent::User));
                    wait_for_confirmation(
                        driver,
                        step,
                        config.timeout_for(step),
                        config.poll_interval,
                        cancel,
                    )
                    .await
                }
                SequenceStep::Disarm => {
                    driver.send_command(MonitorCommand::Disarm);
                    wait_for_confirmation(
                        driver,
                        step,
                        config.timeout_for(step),
                        config.poll_interval,
                        cancel,
                    )
                    .await
                }
                SequenceStep::Disconnect => {
                    driver.send_command(MonitorCommand::Disconnect);
                    wait_for_confirmation(
                        driver,
                        step,
                        config.timeout_for(step),
                        config.poll_interval,
                        cancel,
                    )
                    .await
                }
            };
            let elapsed = started.elapsed();

            driver.log_line(format_step_line(
                block.mode, step_num, total, step, &outcome, elapsed,
            ));
            let passed = matches!(outcome, StepOutcome::Pass);
            records.push(StepRecord {
                mode: block.mode,
                step,
                outcome,
                elapsed,
            });

            if passed {
                if !matches!(step, SequenceStep::Wait(_))
                    && !config.settle_pause.is_zero()
                    && sleep_or_cancel(config.settle_pause, cancel).await.is_some()
                {
                    aborted = true;
                    mode_failed = true;
                }
            } else {
                mode_failed = true;
                if cancel.borrow().is_some() {
                    aborted = true;
                } else {
                    let _ = try_disconnect(
                        driver,
                        disconnect_timeout,
                        config.poll_interval,
                        cancel,
                    )
                    .await;
                }
            }
        }
        let _ = aborted;
    }

    records
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mock_monitor::MockMonitor;
    use crate::launch_monitor::{LaunchMonitor, MonitorServices};
    use crate::state::BackendCommand;
    use crate::testdirs::TempDirGuard;
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;

    #[test]
    fn parse_plan_accepts_full_example_and_whitespace() {
        let plan = parse_plan(
            " ble : connect , arm , disarm , wait5 , disconnect ; \
             WIFI:connect,arm,disarm,disconnect; \
             usb: connect, arm, disarm, disconnect ",
        )
        .expect("valid plan");
        assert_eq!(plan.blocks.len(), 3);
        assert_eq!(plan.blocks[0].mode, SequenceMode::Ble);
        assert_eq!(
            plan.blocks[0].steps,
            vec![
                SequenceStep::Connect,
                SequenceStep::Arm,
                SequenceStep::Disarm,
                SequenceStep::Wait(5),
                SequenceStep::Disconnect,
            ]
        );
        assert_eq!(plan.blocks[1].mode, SequenceMode::Wifi);
        assert_eq!(plan.blocks[2].mode, SequenceMode::Usb);
        assert_eq!(
            plan.blocks[0].mode.connection_mode(),
            ConnectionMode::ThirdPartyBle
        );
        assert_eq!(
            plan.blocks[1].mode.connection_mode(),
            ConnectionMode::NativeWifi
        );
        assert_eq!(plan.blocks[2].mode.connection_mode(), ConnectionMode::Usb);
    }

    #[test]
    fn parse_plan_rejects_invalid_inputs() {
        for bad in [
            "",
            "   ",
            "ble",
            "ble:",
            "ble:  ",
            "ble:connect;",
            ";ble:connect",
            "ble:connect;;wifi:connect",
            "ble:connect,",
            "ble:,arm",
            "bt:connect",
            "ethernet:connect",
            "ble:sleep",
            "ble:wait",
            "ble:wait0",
            "ble:wait-5",
            "ble:wait5s",
            "ble:waitabc",
        ] {
            assert!(parse_plan(bad).is_err(), "expected error for '{bad}'");
        }
    }

    #[test]
    fn step_confirmed_checks_signed_in_and_arm_state() {
        let signing_in = MonitorStatus {
            link: MonitorLinkState::Connecting,
            armed: false,
            text: "CONNECTING, SIGNING IN".to_string(),
            ..MonitorStatus::default()
        };
        assert!(!step_confirmed(SequenceStep::Connect, &signing_in));

        let setting_up = MonitorStatus {
            link: MonitorLinkState::Connected,
            armed: false,
            text: "CONNECTED, SETTING UP".to_string(),
            ..MonitorStatus::default()
        };
        assert!(!step_confirmed(SequenceStep::Connect, &setting_up));

        // The 3rd-party BLE path writes a bare "CONNECTED" right after the
        // GATT link, before the handshake: it must not confirm a connect.
        let bare = MonitorStatus {
            link: MonitorLinkState::Connected,
            armed: false,
            text: "CONNECTED".to_string(),
            ..MonitorStatus::default()
        };
        assert!(!step_confirmed(SequenceStep::Connect, &bare));

        // A resubscribe in flight is not a session either.
        let not_ready = MonitorStatus {
            link: MonitorLinkState::Connected,
            armed: false,
            text: "CONNECTED, NOT READY".to_string(),
            ..MonitorStatus::default()
        };
        assert!(!step_confirmed(SequenceStep::Connect, &not_ready));

        let disarmed = MonitorStatus {
            link: MonitorLinkState::Connected,
            armed: false,
            text: "CONNECTED, DISARMED".to_string(),
            ready: true,
            ..MonitorStatus::default()
        };
        assert!(step_confirmed(SequenceStep::Connect, &disarmed));
        assert!(step_confirmed(SequenceStep::Disarm, &disarmed));
        assert!(!step_confirmed(SequenceStep::Arm, &disarmed));

        let armed = MonitorStatus {
            link: MonitorLinkState::Connected,
            armed: true,
            text: "CONNECTED, READY".to_string(),
            ready: true,
            ..MonitorStatus::default()
        };
        assert!(step_confirmed(SequenceStep::Arm, &armed));
        assert!(!step_confirmed(SequenceStep::Disarm, &armed));

        // The 3rd-party BLE driver says "ready" itself: its bare "CONNECTED"
        // confirms once the handshake and CONFIG were accepted, and never
        // before, whatever the text says.
        let bare_ready = MonitorStatus {
            ready: true,
            ..bare.clone()
        };
        assert!(step_confirmed(SequenceStep::Connect, &bare_ready));
        assert!(!step_confirmed(SequenceStep::Connect, &bare));

        // ARM/DISARM count only once the unit itself answered.
        let unconfirmed_arm = MonitorStatus {
            arm_unconfirmed: true,
            ..armed.clone()
        };
        assert!(!step_confirmed(SequenceStep::Arm, &unconfirmed_arm));
        let unconfirmed_disarm = MonitorStatus {
            arm_unconfirmed: true,
            ..disarmed.clone()
        };
        assert!(!step_confirmed(SequenceStep::Disarm, &unconfirmed_disarm));

        let down = MonitorStatus {
            link: MonitorLinkState::Disconnected,
            armed: false,
            text: "DISCONNECTED".to_string(),
            ..MonitorStatus::default()
        };
        assert!(step_confirmed(SequenceStep::Disconnect, &down));
    }

    struct MockDriver {
        monitor: MockMonitor,
        mode: ConnectionMode,
        switched_to: Vec<SequenceMode>,
        logs: Arc<Mutex<Vec<String>>>,
        ignore_arm: bool,
        commands: Vec<String>,
    }

    impl MockDriver {
        fn new(mode: ConnectionMode) -> (Self, TempDirGuard) {
            let guard = TempDirGuard::new("sequence-mock");
            let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel::<BackendCommand>();
            let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), cmd_tx);
            let (event_tx, _event_rx) = mpsc::unbounded_channel();
            let monitor = MockMonitor::new(MonitorServices { ctx, event_tx });
            (
                Self {
                    monitor,
                    mode,
                    switched_to: Vec::new(),
                    logs: Arc::new(Mutex::new(Vec::new())),
                    ignore_arm: false,
                    commands: Vec::new(),
                },
                guard,
            )
        }
    }

    impl SequenceDriver for MockDriver {
        fn current_connection_mode(&self) -> ConnectionMode {
            self.mode
        }

        fn switch_mode(
            &mut self,
            mode: SequenceMode,
        ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
            self.switched_to.push(mode);
            self.mode = mode.connection_mode();
            Box::pin(std::future::ready(Ok(())))
        }

        fn send_command(&mut self, cmd: MonitorCommand) {
            let fut = match &cmd {
                MonitorCommand::Connect => {
                    self.commands.push("connect".to_string());
                    Some(self.monitor.connect())
                }
                MonitorCommand::Disconnect => {
                    self.commands.push("disconnect".to_string());
                    Some(self.monitor.disconnect())
                }
                MonitorCommand::Arm(intent) => {
                    self.commands.push("arm".to_string());
                    if self.ignore_arm {
                        None
                    } else {
                        Some(self.monitor.arm(*intent))
                    }
                }
                MonitorCommand::Disarm => {
                    self.commands.push("disarm".to_string());
                    Some(self.monitor.disarm())
                }
                _ => None,
            };
            if let Some(f) = fut {
                tokio::spawn(f);
            }
        }

        fn status(&self) -> Option<MonitorStatus> {
            Some(self.monitor.status())
        }

        fn link_transport(&self) -> Option<TransportKind> {
            // The mock does not report which transport its link rides on,
            // like the MLM2XPRO's LAN link: no block fails on it.
            None
        }

        fn log_line(&self, line: String) {
            self.logs.lock().unwrap().push(line);
        }
    }

    fn fast_config(step_timeout_ms: u64) -> SequenceConfig {
        SequenceConfig {
            step_timeout_override: Some(Duration::from_millis(step_timeout_ms)),
            settle_pause: Duration::ZERO,
            poll_interval: Duration::from_millis(10),
            mode_switch_timeout: Duration::from_millis(100),
        }
    }

    #[tokio::test]
    async fn run_sequence_passes_across_mode_switches() {
        let plan =
            parse_plan("ble:connect,arm,disarm,disconnect;wifi:connect,arm,disarm,disconnect")
                .unwrap();
        let (mut driver, _guard) = MockDriver::new(ConnectionMode::ThirdPartyBle);
        let (_tx, mut rx) = watch::channel(None);

        let records = run_sequence(&mut driver, &plan, fast_config(200), &mut rx).await;

        assert!(all_passed(&records));
        assert_eq!(records.len(), 8);
        assert_eq!(driver.switched_to, vec![SequenceMode::Wifi]);
        let summary = format_summary_table(&records);
        assert!(summary.contains("Total: 8 passed, 0 failed, 0 skipped"), "{summary}");
    }

    #[tokio::test]
    async fn run_sequence_disconnects_skips_rest_of_mode_and_continues() {
        let plan =
            parse_plan("ble:connect,arm,disarm,disconnect;usb:connect,disconnect").unwrap();
        let (mut driver, _guard) = MockDriver::new(ConnectionMode::ThirdPartyBle);
        driver.ignore_arm = true;
        let (_tx, mut rx) = watch::channel(None);

        let records = run_sequence(&mut driver, &plan, fast_config(60), &mut rx).await;

        assert!(!all_passed(&records));
        assert_eq!(records.len(), 6);
        assert!(matches!(records[0].outcome, StepOutcome::Pass)); // ble connect
        assert!(matches!(records[1].outcome, StepOutcome::Fail(_))); // ble arm timeout
        assert!(matches!(records[2].outcome, StepOutcome::Skipped)); // ble disarm
        assert!(matches!(records[3].outcome, StepOutcome::Skipped)); // ble disconnect
        assert!(matches!(records[4].outcome, StepOutcome::Pass)); // usb connect
        assert!(matches!(records[5].outcome, StepOutcome::Pass)); // usb disconnect
        assert_eq!(driver.switched_to, vec![SequenceMode::Usb]);
        // Disconnect was sent as cleanup after the failed arm step.
        assert!(driver.commands.contains(&"disconnect".to_string()));
        let logs = driver.logs.lock().unwrap();
        assert!(logs.iter().any(|l| l.contains("SEQ [ble 2/4] arm: FAIL:")));
        assert!(logs.iter().any(|l| l.contains("SEQ [ble 3/4] disarm: SKIPPED")));
    }

    #[tokio::test]
    async fn run_sequence_handles_cancellation() {
        let plan = parse_plan("ble:connect,arm,disarm,disconnect").unwrap();
        let (mut driver, _guard) = MockDriver::new(ConnectionMode::ThirdPartyBle);
        let (tx, mut rx) = watch::channel(None);
        tx.send(Some("interrupted (Ctrl-C)")).unwrap();

        let records = run_sequence(&mut driver, &plan, fast_config(200), &mut rx).await;

        assert!(!all_passed(&records));
        assert_eq!(records.len(), 4);
        assert!(records
            .iter()
            .all(|r| matches!(r.outcome, StepOutcome::Skipped)));
    }
}
