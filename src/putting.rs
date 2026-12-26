use crate::open_connect::{BallData, OpenConnectApiMessage, ShotDataOptions};
use crate::state::{BackendCommand, SharedContext};
use crate::status::PuttingBar;
use serde::{Deserialize, Deserializer};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout, Duration};

const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 64 * 1024;
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Bind address for the putting HTTP receiver.
///
/// Intentional owner override: the receiver MUST bind every interface so
/// external LAN putting sources (e.g. `ball_tracking.exe` on another machine)
/// can reach `:8888`. The all-interfaces bind is the **IPv4 wildcard**
/// `0.0.0.0` (`std::net::Ipv4Addr::UNSPECIFIED`) — that is how Rust spells
/// it; `0:0:0:0` is shorthand from other stacks and is NOT a valid Rust IPv4
/// literal (the IPv6 all-interfaces equivalent would be `::` /
/// `Ipv6Addr::UNSPECIFIED`, which we do not use here). Do NOT narrow this to
/// `127.0.0.1` (regression DEF-03); loopback clients keep working because a
/// wildcard bind is a superset.
pub fn putting_listen_addr(port: u16) -> String {
    format!("{}:{port}", std::net::Ipv4Addr::UNSPECIFIED)
}

fn deserialize_number_or_string<'de, D>(deserializer: D) -> std::result::Result<f64, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumOrStr {
        Num(f64),
        Str(String),
    }

    let val = match NumOrStr::deserialize(deserializer)? {
        NumOrStr::Num(n) => n,
        NumOrStr::Str(s) => s.trim().parse::<f64>().map_err(serde::de::Error::custom)?,
    };
    if !val.is_finite() {
        return Err(serde::de::Error::custom("expected finite number"));
    }
    Ok(val)
}

#[derive(Debug, Clone, Deserialize)]
pub struct PuttingDataMessage {
    #[serde(rename = "ballData", alias = "BallData")]
    pub ball_data: Option<PuttingBallData>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PuttingBallData {
    #[serde(
        rename = "BallSpeed",
        alias = "ballSpeed",
        deserialize_with = "deserialize_number_or_string"
    )]
    pub ball_speed: f64,
    #[serde(
        rename = "TotalSpin",
        alias = "totalSpin",
        deserialize_with = "deserialize_number_or_string"
    )]
    pub total_spin: f64,
    #[serde(
        rename = "LaunchDirection",
        alias = "launchDirection",
        deserialize_with = "deserialize_number_or_string"
    )]
    pub launch_direction: f64,
}

struct HttpServerHandle {
    shutdown_tx: watch::Sender<bool>,
    join: JoinHandle<()>,
    /// The OS-assigned address the production receiver actually bound (DEF-03
    /// tests assert the wildcard scope from the LIVE listener, no probe
    /// rebind race). Read only by tests.
    #[cfg_attr(not(test), allow(dead_code))]
    bound_addr: std::net::SocketAddr,
}

#[derive(Clone)]
pub struct PuttingManager {
    ctx: SharedContext,
    server: Arc<AsyncMutex<Option<HttpServerHandle>>>,
    putting_enabled: Arc<AtomicBool>,
    manual_stop: Arc<AtomicBool>,
    child: Arc<AsyncMutex<Option<Child>>>,
    /// Turned on, by the settings or the user, whether or not it could start.
    wanted: Arc<AtomicBool>,
    /// The settings [`Self::apply_settings`] last acted on. Locked meanwhile, so
    /// that quick changes take effect one after the other.
    applied: Arc<AsyncMutex<PuttingChoice>>,
}

/// The settings that turn putting on and choose the tracker.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PuttingChoice {
    enabled: bool,
    native: bool,
}

impl PuttingChoice {
    fn current(ctx: &SharedContext) -> Self {
        ctx.read_ui(|ui| Self {
            enabled: ui.settings.putting.putting_enabled,
            native: ui.settings.putting.use_native_putting,
        })
    }
}

impl PuttingManager {
    pub fn new(ctx: SharedContext) -> Self {
        Self {
            wanted: Arc::new(AtomicBool::new(false)),
            applied: Arc::new(AsyncMutex::new(PuttingChoice::current(&ctx))),
            ctx,
            server: Arc::new(AsyncMutex::new(None)),
            putting_enabled: Arc::new(AtomicBool::new(false)),
            manual_stop: Arc::new(AtomicBool::new(false)),
            child: Arc::new(AsyncMutex::new(None)),
        }
    }

    /// Follow a change of "Enable Webcam Putting" (the master switch) or
    /// "Use Built-in Putting" (the engine). Other changes leave putting as it
    /// is, even if the user turned it on or off on the Home page. With the
    /// master off nothing runs, whatever the engine says.
    pub async fn apply_settings(&self) {
        let mut applied = self.applied.lock().await;
        let next = PuttingChoice::current(&self.ctx);
        let last = std::mem::replace(&mut *applied, next);
        let was_on = self.wanted.load(Ordering::SeqCst);
        let on = if next.enabled != last.enabled {
            next.enabled
        } else if next.native != last.native {
            // An engine switch starts the new engine only with the master on.
            next.enabled
        } else {
            was_on
        };
        if was_on && (!on || next.native != last.native) {
            self.disable().await;
        }
        if on && next != last {
            self.enable().await;
        }
    }

    pub async fn enable(&self) {
        let settings = self.ctx.get_settings();
        // The master switch first: with Enable Webcam Putting off nothing
        // putting-related runs, whoever asks.
        if !settings.putting.putting_enabled {
            return;
        }
        let already_on = self.wanted.swap(true, Ordering::SeqCst);
        self.ctx.set_putting_wanted(true);
        if settings.putting.use_native_putting {
            if already_on && self.putting_enabled.load(Ordering::SeqCst) {
                // Already on: nothing to start, nothing to log again.
                return;
            }
            // The native Rust tracker replaces ball_tracking.exe entirely, even
            // when an older ball_tracking.exe binary still exists on disk.
            self.ctx
                .logger
                .info("Native Rust putting tracker is enabled.");
            self.manual_stop.store(false, Ordering::SeqCst);
            self.putting_enabled.store(true, Ordering::SeqCst);
            self.ctx.set_putting_enabled(true);
            self.ctx.set_putting_bar(PuttingBar::Ready);
            return;
        }

        let exe_path = settings.putting.exe_path.clone();
        if !Path::new(&exe_path).exists() {
            self.ctx.logger.error("Putting executable missing.");
            self.ctx.logger.error(format!("{exe_path} file not found."));
            self.ctx
                .logger
                .info("Download latest release of ball_tracking program from https://github.com/alleexx/cam-putting-py/releases and unzip to same folder as this program");
            self.ctx.set_putting_bar(PuttingBar::ProgramMissing);
            return;
        }

        self.ctx.logger.debug("Putting executable exists.");
        self.manual_stop.store(false, Ordering::SeqCst);

        self.start_http_server(settings.putting.putting_port).await;

        self.putting_enabled.store(true, Ordering::SeqCst);
        self.ctx.set_putting_enabled(true);
        self.ctx.set_putting_bar(PuttingBar::Connected);

        if !settings.putting.only_launch_when_putting || self.ctx.current_club() == "PT" {
            sleep(Duration::from_millis(500)).await;
            self.start_putting().await;
        }
    }

    /// Submits a putt detected by the native Rust putting tracker. Reuses the
    /// exact same OpenConnect shot construction as the external HTTP path.
    pub fn submit_native_putt(
        &self,
        putt: &crate::putting_tracker::PuttShot,
        bypass_club_check: bool,
    ) {
        let ball_data = PuttingBallData {
            ball_speed: putt.speed_mph as f64,
            total_spin: 0.0,
            launch_direction: putt.hla_deg as f64,
        };
        if !is_valid_putt_data(&ball_data) {
            self.ctx.logger.warn(format!(
                "Ignoring invalid native putt data: speed={}, spin={}, hla={}",
                ball_data.ball_speed, ball_data.total_spin, ball_data.launch_direction
            ));
            return;
        }
        // Everything a user can send us about a putt, on one line.
        self.ctx.logger.debug(format!(
            "Native putting tracker detected shot: raw {:.2} mph x {:.2} multiplier = \
             {:.2} mph sent, HLA {:.2} deg, ball radius {:.1} px, {} fps",
            putt.raw_speed_mph,
            putt.speed_multiplier,
            putt.speed_mph,
            putt.hla_deg,
            putt.ball_radius_px,
            putt.camera_fps,
        ));
        dispatch_putt_shot(
            &self.ctx,
            &self.putting_enabled,
            Some(ball_data),
            bypass_club_check,
            true,
            putt.speed_measured,
        );
    }

    pub async fn disable(&self) {
        self.wanted.store(false, Ordering::SeqCst);
        self.ctx.set_putting_wanted(false);
        self.ctx.set_putting_bar(PuttingBar::Off);
        self.manual_stop.store(true, Ordering::SeqCst);
        self.putting_enabled.store(false, Ordering::SeqCst);
        self.ctx.set_putting_enabled(false);
        self.stop_putting(true).await;
        self.stop_http_server().await;
    }

    /// The simulator selected the putter, or the external tracker has to be
    /// started again. Does nothing while putting is turned off.
    pub async fn start_putting(&self) {
        if !self.wanted.load(Ordering::SeqCst) {
            return;
        }
        self.putting_enabled.store(true, Ordering::SeqCst);
        self.ctx.set_putting_enabled(true);
        let settings = self.ctx.get_settings();
        if !settings.putting.use_native_putting && settings.putting.launch_ball_tracker {
            self.launch_process().await;
        }
        self.ctx.set_putting_bar(PuttingBar::Ready);
    }

    pub async fn stop_putting(&self, force: bool) {
        if !force && !self.wanted.load(Ordering::SeqCst) {
            return;
        }
        if !force
            && self
                .ctx
                .read_ui(|ui| ui.settings.putting.use_native_putting)
        {
            // The built-in tracker has no process to stop. Its window follows
            // the club on its own, and no putt is sent without a putter.
            let on = self.wanted.load(Ordering::SeqCst);
            self.putting_enabled.store(on, Ordering::SeqCst);
            self.ctx.set_putting_enabled(on);
            return;
        }
        self.putting_enabled.store(false, Ordering::SeqCst);
        self.ctx.set_putting_enabled(false);
        let settings = self.ctx.get_settings();
        if (settings.putting.launch_ball_tracker && settings.putting.only_launch_when_putting)
            || force
        {
            self.kill_process().await;
            if !force {
                self.ctx.set_putting_bar(PuttingBar::Disconnected);
            }
        } else if settings.putting.auto_hide_putting_when_auto_launch_disabled {
            self.ctx.set_putting_bar(PuttingBar::PutterNotSelected);
        }
    }

    /// Turn following the putter selection on or off: the external tracker
    /// runs, or the built-in tracker's window is open, only with a putter.
    pub async fn toggle_auto_close(&self) {
        self.ctx.update_settings(|s| {
            s.putting.only_launch_when_putting = !s.putting.only_launch_when_putting;
        });
        let now_on = self
            .ctx
            .read_ui(|ui| ui.settings.putting.only_launch_when_putting);
        self.ctx.logger.info(format!(
            "Putting: Auto Close is now {}",
            if now_on { "on" } else { "off" }
        ));
        // With the master off or putting not wanted, only the setting flips;
        // nothing is started.
        if !self.wanted.load(Ordering::SeqCst)
            || self.ctx.read_ui(|ui| {
                ui.settings.putting.use_native_putting || !ui.settings.putting.putting_enabled
            })
        {
            return;
        }
        self.stop_putting(true).await;
        self.stop_http_server().await;
        self.enable().await;
    }

    pub async fn shutdown(&self) {
        self.manual_stop.store(true, Ordering::SeqCst);
        self.putting_enabled.store(false, Ordering::SeqCst);
        self.stop_http_server().await;
        self.kill_process().await;
    }

    /// Port the HTTP receiver is listening on; tests bind port `0`.
    #[cfg(test)]
    pub(crate) async fn bound_port(&self) -> Option<u16> {
        self.server
            .lock()
            .await
            .as_ref()
            .map(|h| h.bound_addr.port())
    }

    async fn start_http_server(&self, port: u16) {
        let mut guard = self.server.lock().await;
        if guard.as_ref().is_some_and(|h| !h.join.is_finished()) {
            return;
        }
        *guard = None;

        let addr = putting_listen_addr(port);
        self.ctx
            .logger
            .info(format!("Starting putting receiver on {addr}"));

        let listener = match TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => {
                self.ctx
                    .logger
                    .error(format!("Putting HTTP server failed to bind {addr}: {e}"));
                return;
            }
        };
        let bound_addr = match listener.local_addr() {
            Ok(a) => a,
            Err(e) => {
                self.ctx.logger.error(format!(
                    "Putting HTTP server failed to read local addr: {e}"
                ));
                return;
            }
        };

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let ctx = self.ctx.clone();
        let putting_enabled = self.putting_enabled.clone();

        let join = tokio::spawn(async move {
            loop {
                let accept = tokio::select! {
                    res = listener.accept() => res,
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                };
                let (mut stream, _) = match accept {
                    Ok(v) => v,
                    Err(e) => {
                        ctx.logger.error(format!("Putting HTTP accept error: {e}"));
                        continue;
                    }
                };

                let ctx_req = ctx.clone();
                let enabled_req = putting_enabled.clone();
                tokio::spawn(async move {
                    match timeout(HTTP_READ_TIMEOUT, read_http_request(&mut stream)).await {
                        Ok(Ok(Some((method, body)))) => {
                            let ok = if method == "POST" || method == "PUT" {
                                handle_putting_payload(&body, &ctx_req, &enabled_req).is_ok()
                            } else {
                                true
                            };
                            let resp = if ok {
                                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            } else {
                                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            };
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(e)) => {
                            ctx_req
                                .logger
                                .error(format!("HTTP session caught an error: {e}"));
                            let _ = stream
                                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await;
                        }
                        Err(_) => {
                            ctx_req
                                .logger
                                .warn("HTTP session timed out reading request");
                            let _ = stream
                                .write_all(b"HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await;
                        }
                    }
                });
            }
            drop(listener);
        });

        *guard = Some(HttpServerHandle {
            shutdown_tx,
            join,
            bound_addr,
        });
    }

    async fn stop_http_server(&self) {
        let handle = self.server.lock().await.take();
        if let Some(h) = handle {
            let _ = h.shutdown_tx.send(true);
            let _ = h.join.await;
        }
    }

    async fn launch_process(&self) {
        // Hold the child mutex across the existence check and spawn so
        // concurrent `start_putting()` calls are strictly serialized.
        let mut guard = self.child.lock().await;
        if let Some(existing) = guard.as_mut() {
            match existing.try_wait() {
                Ok(None) => return,
                Ok(Some(_)) => {
                    *guard = None;
                }
                Err(_) => {
                    if let Some(mut prev) = guard.take() {
                        let _ = prev.kill().await;
                        let _ = prev.wait().await;
                    }
                }
            }
        }

        let settings = self.ctx.get_settings();
        let exe_path = settings.putting.exe_path.clone();
        if !Path::new(&exe_path).exists() {
            self.ctx.logger.error(format!("{exe_path} file not found."));
            return;
        }

        let exe_name = Path::new(&exe_path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "ball_tracking".to_string());

        let mut args = vec![
            "-w".to_string(),
            settings.putting.webcam_index.to_string(),
            "-c".to_string(),
            settings.putting.ball_color.clone(),
            "-r".to_string(),
            settings.putting.cam_preview_width.to_string(),
        ];
        if !settings.putting.additional_exe_args.trim().is_empty() {
            args.extend(
                settings
                    .putting
                    .additional_exe_args
                    .split_whitespace()
                    .map(str::to_string),
            );
        }

        self.ctx
            .logger
            .info(format!("Starting putting camera: {exe_name}"));
        self.ctx.logger.debug(format!(
            "Putting camera command: '{exe_path} {}'",
            args.join(" ")
        ));

        let mut cmd = Command::new(&exe_path);
        cmd.args(&args)
            .env("PYTHONUNBUFFERED", "TRUE")
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Some(parent) = Path::new(&exe_path).parent() {
            if !parent.as_os_str().is_empty() {
                cmd.current_dir(parent);
            }
        }

        #[cfg(windows)]
        if settings.putting.hide_console_window {
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.ctx
                    .logger
                    .error(format!("Error opening putting process: {e}"));
                return;
            }
        };

        let spawned_id = child.id();
        let hide_logs = settings.putting.hide_exe_logs;
        if let Some(stdout) = child.stdout.take() {
            let logger = self.ctx.logger.clone();
            let name = exe_name.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if !hide_logs && !line.trim().is_empty() {
                        logger.debug(format!("[{name}] {line}"));
                    }
                }
            });
        }
        if let Some(stderr) = child.stderr.take() {
            let logger = self.ctx.logger.clone();
            let name = exe_name.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if !hide_logs && !line.trim().is_empty() {
                        logger.debug(format!("[{name}] {line}"));
                    }
                }
            });
        }

        if let Some(mut prev) = guard.replace(child) {
            let _ = prev.kill().await;
            let _ = prev.wait().await;
        }
        drop(guard);

        // Monitor process exit for auto-relaunch
        let child_arc = self.child.clone();
        let ctx = self.ctx.clone();
        let putting_enabled = self.putting_enabled.clone();
        let manual_stop = self.manual_stop.clone();
        let only_when_putting = settings.putting.only_launch_when_putting;
        tokio::spawn(async move {
            loop {
                sleep(Duration::from_millis(500)).await;
                let mut guard = child_arc.lock().await;
                let Some(proc) = guard.as_mut() else {
                    break;
                };
                if proc.id() != spawned_id {
                    break;
                }
                match proc.try_wait() {
                    Ok(Some(_)) => {
                        *guard = None;
                        drop(guard);
                        if (putting_enabled.load(Ordering::SeqCst) || !only_when_putting)
                            && !manual_stop.load(Ordering::SeqCst)
                        {
                            ctx.logger
                                .warn(format!("{exe_name} closed unexpectedly. Reopening..."));
                            ctx.send(BackendCommand::StartPutting);
                        } else {
                            ctx.logger.info(format!("{exe_name} closed"));
                        }
                        break;
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        });
    }

    async fn kill_process(&self) {
        let mut guard = self.child.lock().await;
        if let Some(mut child) = guard.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

fn is_valid_putt_data(ball: &PuttingBallData) -> bool {
    ball.ball_speed.is_finite()
        && ball.total_spin.is_finite()
        && ball.launch_direction.is_finite()
        && ball.ball_speed > 0.0
}

fn dispatch_putt_shot(
    ctx: &SharedContext,
    putting_enabled: &Arc<AtomicBool>,
    ball_data: Option<PuttingBallData>,
    bypass_club_check: bool,
    is_native: bool,
    speed_measured: bool,
) {
    if !ctx.read_ui(|ui| ui.settings.putting.putting_enabled) {
        return;
    }
    ctx.set_putting_bar(PuttingBar::PuttReceived);

    // The source rules: a recorded round takes the built-in camera only,
    // and only with the multiplier at 1.0. Pureplay's written permission
    // refuses external putting whatever Tournament Mode says; the built-in
    // camera stays.
    let source = if is_native {
        crate::state::ShotSource::BuiltInPutting(speed_measured)
    } else {
        crate::state::ShotSource::ExternalPutting
    };
    if ctx.tournament_refuse(source) || ctx.pureplay_refuse(source) {
        ctx.set_putting_bar(PuttingBar::Connected);
        return;
    }

    let club_ok = bypass_club_check || ctx.current_club() == "PT";
    if putting_enabled.load(Ordering::SeqCst) && club_ok {
        if let Some(putt_ball) = ball_data {
            if !is_valid_putt_data(&putt_ball) {
                ctx.logger.warn(format!(
                    "Rejecting invalid putt data: speed={}, spin={}, hla={}",
                    putt_ball.ball_speed, putt_ball.total_spin, putt_ball.launch_direction
                ));
                ctx.set_putting_bar(PuttingBar::Connected);
            } else {
                let settings = ctx.get_settings();
                let shot_num = ctx.next_shot_number();
                // The built-in camera measures speed and direction when
                // nothing adjusted them; everything else a putt has, the
                // camera does not measure at all. The external program is
                // an estimate we cannot check.
                let mut provenance = crate::open_connect::ShotProvenance::default();
                if is_native {
                    // The camera measures speed and direction when nothing
                    // adjusted them; everything else a putt has, it does not
                    // measure at all.
                    use crate::open_connect::Provenance::Missing;
                    provenance.vla = Missing;
                    provenance.total_spin = Missing;
                    provenance.back_spin = Missing;
                    provenance.side_spin = Missing;
                    provenance.spin_axis = Missing;
                    provenance.club_speed = Missing;
                    provenance.attack_angle = Missing;
                    provenance.club_path = Missing;
                    provenance.face_angle = Missing;
                    provenance.loft = Missing;
                    if speed_measured {
                        use crate::open_connect::Provenance::Measured;
                        provenance.ball_speed = Measured;
                        provenance.hla = Measured;
                    }
                }
                // The external program is an estimate we cannot check: the
                // default provenance stands.
                let msg = OpenConnectApiMessage::new_shot(
                    shot_num,
                    settings.open_connect.pretend_sgo,
                    BallData {
                        speed: putt_ball.ball_speed,
                        spin_axis: 0.0,
                        total_spin: putt_ball.total_spin,
                        back_spin: 0.0,
                        side_spin: 0.0,
                        hla: putt_ball.launch_direction,
                        vla: 0.0,
                    },
                    None,
                    false,
                )
                .with_provenance(provenance);
                ctx.send(BackendCommand::SendShot(Box::new(OpenConnectApiMessage {
                    shot_data_options: Some(ShotDataOptions {
                        contains_ball_data: true,
                        contains_club_data: false,
                        launch_monitor_is_ready: true,
                        launch_monitor_ball_detected: None,
                        is_heart_beat: false,
                    }),
                    ..msg
                })));
                ctx.set_putting_bar(PuttingBar::ShotSent);
            }
        }
    } else {
        ctx.set_putting_bar(PuttingBar::Connected);
        ctx.logger.info(if is_native {
            "Not sending native putt because selected club is not putter"
        } else {
            "Not sending Putt because selected club is not putter"
        });
    }

    let ctx_reset = ctx.clone();
    let enabled_reset = putting_enabled.clone();
    tokio::spawn(async move {
        sleep(Duration::from_secs(2)).await;
        if enabled_reset.load(Ordering::SeqCst) {
            ctx_reset.set_putting_bar(PuttingBar::Ready);
        }
    });
}

async fn read_http_request<R: AsyncRead + Unpin>(
    stream: &mut R,
) -> anyhow::Result<Option<(String, String)>> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 1024];

    let header_end = loop {
        if let Some(pos) = find_double_crlf(&buf) {
            break pos;
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX_HTTP_HEADER_BYTES {
            return Err(anyhow::anyhow!("HTTP header too large"));
        }
    };

    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let method = request_line
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_uppercase();

    let mut content_length: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| anyhow::anyhow!("invalid Content-Length header"))?;
            }
        }
    }

    if content_length > MAX_HTTP_BODY_BYTES {
        return Err(anyhow::anyhow!(
            "HTTP body too large: {content_length} bytes (max {MAX_HTTP_BODY_BYTES})"
        ));
    }

    let body_start = header_end
        .checked_add(4)
        .ok_or_else(|| anyhow::anyhow!("HTTP header offset overflow"))?;
    let total_len = body_start
        .checked_add(content_length)
        .ok_or_else(|| anyhow::anyhow!("HTTP content length overflow"))?;

    while buf.len() < total_len {
        let remaining = total_len - buf.len();
        let to_read = remaining.min(tmp.len());
        let n = stream.read(&mut tmp[..to_read]).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }

    let available = buf.len().saturating_sub(body_start);
    let len = content_length.min(available);
    let body_end = body_start
        .checked_add(len)
        .ok_or_else(|| anyhow::anyhow!("HTTP body slice overflow"))?;
    let body = String::from_utf8_lossy(&buf[body_start..body_end]).to_string();
    Ok(Some((method, body)))
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn handle_putting_payload(
    body: &str,
    ctx: &SharedContext,
    putting_enabled: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    ctx.logger
        .debug(format!("Received Putting request: {body}"));
    let message: PuttingDataMessage = serde_json::from_str(body)?;
    ctx.logger.debug("Putting request converted");
    // The external program cannot vouch for its values.
    dispatch_putt_shot(ctx, putting_enabled, message.ball_data, false, false, false);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn putting_json_parses_numbers_and_strings() {
        let numeric = r#"{"ballData":{"BallSpeed":12.5,"TotalSpin":120,"LaunchDirection":-1.2}}"#;
        let stringy =
            r#"{"ballData":{"BallSpeed":"12.5","TotalSpin":"120","LaunchDirection":"-1.2"}}"#;

        let p1: PuttingDataMessage = serde_json::from_str(numeric).unwrap();
        let p2: PuttingDataMessage = serde_json::from_str(stringy).unwrap();
        assert_eq!(p1.ball_data.as_ref().unwrap().ball_speed, 12.5);
        assert_eq!(p2.ball_data.as_ref().unwrap().launch_direction, -1.2);
    }

    #[test]
    fn putting_json_rejects_non_finite_floats() {
        let cases = [
            r#"{"ballData":{"BallSpeed":"NaN","TotalSpin":0,"LaunchDirection":0}}"#,
            r#"{"ballData":{"BallSpeed":"inf","TotalSpin":0,"LaunchDirection":0}}"#,
            r#"{"ballData":{"BallSpeed":5.0,"TotalSpin":"-Infinity","LaunchDirection":0}}"#,
            r#"{"ballData":{"BallSpeed":5.0,"TotalSpin":0,"LaunchDirection":"Infinity"}}"#,
        ];
        for raw in cases {
            assert!(
                serde_json::from_str::<PuttingDataMessage>(raw).is_err(),
                "expected non-finite rejection for {raw}"
            );
        }

        assert!(!is_valid_putt_data(&PuttingBallData {
            ball_speed: f64::NAN,
            total_spin: 0.0,
            launch_direction: 0.0,
        }));
        assert!(!is_valid_putt_data(&PuttingBallData {
            ball_speed: 0.0,
            total_spin: 0.0,
            launch_direction: 0.0,
        }));
        assert!(!is_valid_putt_data(&PuttingBallData {
            ball_speed: 5.0,
            total_spin: 0.0,
            launch_direction: f64::INFINITY,
        }));
        assert!(is_valid_putt_data(&PuttingBallData {
            ball_speed: 5.0,
            total_spin: 0.0,
            launch_direction: -1.5,
        }));
    }

    #[tokio::test]
    async fn http_request_parses_valid_post() {
        let payload = r#"{"ballData":{"BallSpeed":6.2,"TotalSpin":0,"LaunchDirection":0.5}}"#;
        let raw = format!(
            "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        );
        let mut cursor = std::io::Cursor::new(raw.into_bytes());
        let (method, body) = read_http_request(&mut cursor).await.unwrap().unwrap();
        assert_eq!(method, "POST");
        assert_eq!(body, payload);
    }

    #[tokio::test]
    async fn http_request_rejects_oversized_header() {
        let raw = vec![b'A'; MAX_HTTP_HEADER_BYTES + 128];
        let mut cursor = std::io::Cursor::new(raw);
        let err = read_http_request(&mut cursor).await.unwrap_err();
        assert!(err.to_string().contains("header too large"));
    }

    #[tokio::test]
    async fn http_request_rejects_oversized_and_overflow_content_length() {
        let oversized = format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_HTTP_BODY_BYTES + 1
        );
        let mut c1 = std::io::Cursor::new(oversized.into_bytes());
        assert!(read_http_request(&mut c1).await.is_err());

        let overflow = format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n", usize::MAX);
        let mut c2 = std::io::Cursor::new(overflow.into_bytes());
        assert!(read_http_request(&mut c2).await.is_err());

        let invalid = b"POST / HTTP/1.1\r\nContent-Length: -10\r\n\r\n".to_vec();
        let mut c3 = std::io::Cursor::new(invalid);
        assert!(read_http_request(&mut c3).await.is_err());
    }

    #[tokio::test]
    async fn saved_putting_settings_apply_at_once() {
        let temp_guard = crate::testdirs::TempDirGuard::new("putting");
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        // Stands in for the external tracker; it is not launched without a putter.
        let exe = dir.join("ball_tracking");
        ctx.update_settings(|s| {
            s.putting.putting_enabled = false;
            s.putting.putting_port = 0;
            s.putting.exe_path = exe.to_string_lossy().into_owned();
        });
        let mgr = PuttingManager::new(ctx.clone());
        let save = async |enabled: bool, native: bool| {
            ctx.update_settings(|s| {
                s.putting.putting_enabled = enabled;
                s.putting.use_native_putting = native;
            });
            mgr.apply_settings().await;
            let on = ctx.read_ui(|ui| ui.putting_enabled);
            (on, mgr.bound_port().await.is_some())
        };

        assert_eq!(save(true, true).await, (true, false), "built-in");
        assert_eq!(save(true, false).await, (false, false), "no such program");
        assert_eq!(save(true, true).await, (true, false), "back again");
        std::fs::write(&exe, "").unwrap();
        assert_eq!(save(true, false).await, (true, true), "external");
        assert_eq!(save(false, false).await, (false, false), "off");
        assert_eq!(
            save(false, true).await,
            (false, false),
            "built-in alone does not turn it on: the master stays off"
        );
        assert_eq!(
            save(false, false).await,
            (false, false),
            "an engine switch with the master off stays off"
        );
        // The master switched while built-in is chosen: putting follows it.
        assert_eq!(save(false, true).await, (false, false));
        assert_eq!(save(true, true).await, (true, false), "master on");
        assert_eq!(save(false, true).await, (false, false), "master off");
        assert_eq!(save(true, true).await, (true, false), "master on again");
        // Leaving built-in with the master on starts the external tracker.
        assert_eq!(save(true, false).await, (true, true));
        // Turned off on the Home page: only a change of these settings matters.
        mgr.disable().await;
        assert_eq!(save(true, false).await, (false, false));
        mgr.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn auto_close_and_other_clubs_leave_built_in_putting_on() {
        let temp_guard = crate::testdirs::TempDirGuard::new("putting");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| s.putting.putting_enabled = true);
        let mgr = PuttingManager::new(ctx.clone());
        let on = || ctx.read_ui(|ui| (ui.putting_wanted, ui.putting_enabled));

        // Toggling it must not turn putting on.
        mgr.toggle_auto_close().await;
        assert!(!ctx.get_settings().putting.only_launch_when_putting);
        assert!(
            ctx.logger
                .snapshot_arc()
                .to_string()
                .contains("Putting: Auto Close is now off"),
            "the toggle is logged"
        );
        assert_eq!(on(), (false, false));

        mgr.enable().await;
        mgr.start_putting().await;
        mgr.stop_putting(false).await;
        assert_eq!(on(), (true, true), "ready for the next putter");
        mgr.disable().await;
        assert_eq!(on(), (false, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Selecting the putter in the simulator must not turn putting on.
    #[tokio::test]
    async fn the_putter_does_not_start_putting_that_is_turned_off() {
        let temp_guard = crate::testdirs::TempDirGuard::new("putting");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let mgr = PuttingManager::new(ctx.clone());
        let shown = || ctx.read_ui(|ui| (ui.putting_enabled, ui.putting_bar.phrase().to_string()));
        for native in [true, false] {
            ctx.update_settings(|s| s.putting.use_native_putting = native);
            let before = shown();
            mgr.start_putting().await;
            assert_eq!(shown(), before, "never turned on");
            mgr.stop_putting(false).await;
            assert_eq!(shown(), before, "another club");
            assert!(!before.0 && !before.1.contains("READY"));
        }

        ctx.update_settings(|s| {
            s.putting.use_native_putting = true;
            s.putting.putting_enabled = true;
        });
        mgr.enable().await;
        mgr.disable().await;
        mgr.start_putting().await;
        assert_eq!(
            shown(),
            (false, "PUTTING OFF".to_string()),
            "turned off again"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The master switch: with Enable Webcam Putting off, nothing asks putting
    /// to run — not a Connect, not the putter, not Auto Close — for either
    /// engine. Only the Auto Close setting itself flips.
    #[tokio::test]
    async fn with_the_master_off_nothing_putting_runs() {
        let temp_guard = crate::testdirs::TempDirGuard::new("putting-master");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let mgr = PuttingManager::new(ctx.clone());
        let state = || {
            ctx.read_ui(|ui| {
                (
                    ui.putting_wanted,
                    ui.putting_enabled,
                    ui.putting_bar.phrase().to_string(),
                )
            })
        };
        for native in [true, false] {
            ctx.update_settings(|s| {
                s.putting.putting_enabled = false;
                s.putting.use_native_putting = native;
            });
            let before = state();
            mgr.enable().await;
            assert_eq!(state(), before, "Connect / startup, native={native}");
            ctx.set_gspro_club("PT");
            mgr.start_putting().await;
            assert_eq!(state(), before, "the putter, native={native}");
            let auto = ctx.get_settings().putting.only_launch_when_putting;
            mgr.toggle_auto_close().await;
            assert_eq!(state(), before, "Auto Close, native={native}");
            assert_eq!(
                ctx.get_settings().putting.only_launch_when_putting,
                !auto,
                "the setting itself flips"
            );
            assert!(mgr.bound_port().await.is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// DEF-03 regression: the listen address must be the IPv4 wildcard
    /// (`0.0.0.0` — the `0:0:0:0` all-interfaces form), never `127.0.0.1`.
    #[test]
    fn putting_listen_addr_is_ipv4_wildcard() {
        assert_eq!(putting_listen_addr(8888), "0.0.0.0:8888");
        assert_eq!(putting_listen_addr(9999), "0.0.0.0:9999");
        let parsed: std::net::SocketAddr = putting_listen_addr(8888).parse().unwrap();
        assert!(
            parsed.ip().is_unspecified(),
            "bind ip must be unspecified (wildcard), got {}",
            parsed.ip()
        );
        assert_eq!(parsed.port(), 8888);
    }

    /// DEF-03 regression (race-free): bind the ACTUAL production receiver via
    /// `start_http_server` on an OS-chosen ephemeral port (port 0 — no
    /// probe-bind/drop/rebind TOCTOU like the old test had), assert the LIVE
    /// listener's local address is the IPv4 wildcard (`Ipv4Addr::UNSPECIFIED`,
    /// `0.0.0.0`), and serve a real HTTP POST through the running receiver.
    #[tokio::test]
    async fn putting_receiver_binds_wildcard_and_serves_live_post() {
        let temp_guard = crate::testdirs::TempDirGuard::new("def03-live");
        let dir = temp_guard.path().join(format!(
            "mlm2pro-def03-live-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let mgr = PuttingManager::new(ctx.clone());
        // PT club + enabled so a valid putt dispatches through the receiver.
        ctx.update_settings(|s| s.putting.putting_enabled = true);
        ctx.set_gspro_club("PT");
        mgr.putting_enabled.store(true, Ordering::SeqCst);

        // Port 0 => OS-chosen ephemeral port; the manager binds via
        // `putting_listen_addr` exactly like production.
        mgr.start_http_server(0).await;

        let bound = {
            let guard = mgr.server.lock().await;
            guard
                .as_ref()
                .expect("production receiver must be up")
                .bound_addr
        };
        assert!(
            bound.ip().is_unspecified(),
            "production receiver must bind the IPv4 wildcard (0.0.0.0), got {bound}"
        );
        assert_ne!(bound.port(), 0, "OS must have assigned a real port");

        // A loopback client reaches the wildcard bind (no regression for the
        // common local-tracker case) and the live receiver answers 200 OK.
        let payload = r#"{"ballData":{"BallSpeed":7.5,"TotalSpin":10,"LaunchDirection":0.25}}"#;
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", bound.port()))
            .await
            .expect("loopback client must reach a wildcard-bound receiver");
        stream
            .write_all(
                format!(
                    "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).await.unwrap();
        let resp_head = String::from_utf8_lossy(&resp);
        assert!(
            resp_head.starts_with("HTTP/1.1 200 OK"),
            "live receiver must accept the POST, got: {resp_head}"
        );

        // The putt was dispatched through the live receiver.
        assert_eq!(ctx.snapshot().putting_bar, PuttingBar::ShotSent);

        mgr.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The guard rides along in the tuple: it removes the folder when the
    /// test drops it, panics included.
    fn putt_ctx(
        tag: &str,
    ) -> (
        crate::testdirs::TempDirGuard,
        crate::state::SharedContext,
        Arc<AtomicBool>,
        tokio::sync::mpsc::UnboundedReceiver<BackendCommand>,
    ) {
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let temp_guard = crate::testdirs::TempDirGuard::new(&format!("putt-{tag}"));
        let dir = temp_guard.path().to_path_buf();
        let ctx = crate::state::SharedContext::new_in_dir(dir, cmd_tx);
        ctx.update_settings(|s| s.putting.putting_enabled = true);
        // The settings write queues a SettingsUpdated on the test channel;
        // drop it so the shot assertions only ever see putt commands.
        let mut cmd_rx = cmd_rx;
        while cmd_rx.try_recv().is_ok() {}
        (temp_guard, ctx, Arc::new(AtomicBool::new(true)), cmd_rx)
    }

    async fn sent_putt(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<BackendCommand>,
    ) -> Option<OpenConnectApiMessage> {
        match rx.recv().await {
            Some(BackendCommand::SendShot(msg)) => Some(*msg),
            Some(other) => panic!("unexpected command: {other:?}"),
            None => None,
        }
    }

    /// The measured speed goes out as it is: no floor raises a slow putt,
    /// and Tournament Mode by the setting does not hold it back.
    #[tokio::test]
    async fn a_slow_putt_goes_out_as_it_was_measured() {
        let (_keep, ctx, enabled, mut rx) = putt_ctx("slow");
        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 0.3,
                total_spin: 0.0,
                launch_direction: 0.1,
            }),
            true,
            true,
            true,
        );
        let msg = tokio::time::timeout(Duration::from_secs(2), sent_putt(&mut rx))
            .await
            .expect("the putt goes out")
            .unwrap();
        let speed = msg.ball_data.unwrap().speed;
        assert!(
            (speed - 0.3).abs() < 1e-6,
            "0.3 mph must not be raised: {speed}"
        );
        // The built-in camera measured it: speed and direction are measured,
        // everything else a putt has, the camera does not measure.
        use crate::open_connect::Provenance;
        assert_eq!(msg.provenance.ball_speed, Provenance::Measured);
        assert_eq!(msg.provenance.hla, Provenance::Measured);
        assert_eq!(msg.provenance.vla, Provenance::Missing);
        assert_eq!(msg.provenance.total_spin, Provenance::Missing);
        assert_eq!(msg.provenance.club_speed, Provenance::Missing);
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }

    /// A multiplier means the speed is not the tracker's own measurement: an
    /// estimate by the setting, and refused by a recorded round.
    #[tokio::test]
    async fn a_multiplied_putt_is_an_estimate_and_a_round_refuses_it() {
        let (_keep, ctx, enabled, mut rx) = putt_ctx("multiplier");
        // By the setting it still goes out.
        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 2.0,
                total_spin: 0.0,
                launch_direction: 0.0,
            }),
            true,
            true,
            false,
        );
        let msg = tokio::time::timeout(Duration::from_secs(2), sent_putt(&mut rx))
            .await
            .expect("the setting sends it")
            .unwrap();
        use crate::open_connect::Provenance;
        assert_eq!(msg.provenance.ball_speed, Provenance::Estimated);

        // A recorded round needs the multiplier at 1.0.
        ctx.tournament_round_started();
        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 2.0,
                total_spin: 0.0,
                launch_direction: 0.0,
            }),
            true,
            true,
            false,
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(300), sent_putt(&mut rx))
                .await
                .is_err(),
            "a recorded round does not take a multiplied putt"
        );
        let snap = ctx.snapshot();
        assert!(snap
            .snackbar
            .as_ref()
            .unwrap()
            .0
            .contains("putting speed multiplier at 1.0"));

        // The measured one does go.
        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 2.0,
                total_spin: 0.0,
                launch_direction: 0.0,
            }),
            true,
            true,
            true,
        );
        tokio::time::timeout(Duration::from_secs(2), sent_putt(&mut rx))
            .await
            .expect("the measured putt goes")
            .unwrap();
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }

    /// Any program can post to the putting port: a recorded round takes the
    /// built-in camera only. By the setting the external values go out as
    /// estimates.
    #[tokio::test]
    async fn external_putts_follow_the_source_rules() {
        let (_keep, ctx, enabled, mut rx) = putt_ctx("external");
        // By the setting: out as estimates.
        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 3.0,
                total_spin: 0.0,
                launch_direction: 0.2,
            }),
            true,
            false,
            false,
        );
        let msg = tokio::time::timeout(Duration::from_secs(2), sent_putt(&mut rx))
            .await
            .expect("the setting sends it")
            .unwrap();
        use crate::open_connect::Provenance;
        assert_eq!(msg.provenance.ball_speed, Provenance::Estimated);
        assert_eq!(msg.provenance.hla, Provenance::Estimated);

        // A recorded round: not from the putting port.
        ctx.tournament_round_started();
        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 3.0,
                total_spin: 0.0,
                launch_direction: 0.2,
            }),
            true,
            false,
            false,
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(300), sent_putt(&mut rx))
                .await
                .is_err(),
            "a recorded round does not take the putting port"
        );
        let snap = ctx.snapshot();
        assert!(snap
            .snackbar
            .as_ref()
            .unwrap()
            .0
            .contains("built-in putting camera"));
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }

    /// Pureplay's written permission: external putting never reaches a
    /// Pureplay simulator, whatever Tournament Mode says; the built-in
    /// camera stays.
    #[tokio::test]
    async fn a_pureplay_session_refuses_external_putting_only() {
        let (_keep, ctx, enabled, mut rx) = putt_ctx("pureplay");
        ctx.set_pureplay_session(true);

        // External: refused, with the Pureplay reason.
        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 3.0,
                total_spin: 0.0,
                launch_direction: 0.2,
            }),
            true,
            false,
            false,
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(300), sent_putt(&mut rx))
                .await
                .is_err(),
            "Pureplay does not take the putting port"
        );
        let snap = ctx.snapshot();
        assert!(
            snap.snackbar
                .as_ref()
                .unwrap()
                .0
                .contains("not sent to Pureplay"),
            "the refusal reason is Pureplay's permission"
        );

        // The built-in camera stays: a measured putt passes both rule sets.
        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 3.0,
                total_spin: 0.0,
                launch_direction: 0.2,
            }),
            true,
            true,
            true,
        );
        tokio::time::timeout(Duration::from_secs(2), sent_putt(&mut rx))
            .await
            .expect("the built-in camera stays")
            .unwrap();
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }

    /// The built-in camera to Pureplay (OpenConnect): OpenConnect JSON
    /// cannot mark estimates, so the putting multiplier decides whether
    /// the putt goes at all. At anything other than 1.0 the speed is no
    /// longer the camera's measurement — Estimated — and the wire rule
    /// refuses the shot; at 1.0 the measured speed and direction go out.
    #[tokio::test]
    async fn pureplay_open_connect_takes_the_putt_only_at_multiplier_one() {
        let (_keep, ctx, enabled, mut rx) = putt_ctx("pureplay-oc");
        ctx.update_settings(|s| {
            s.open_connect.simulator = crate::settings::Simulator::PureplayOpenConnect;
        });
        // The setting change itself arrives on the channel first.
        let _ = rx.recv().await;

        // Multiplier other than 1.0: speed and direction stay estimates.
        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 3.0,
                total_spin: 0.0,
                launch_direction: 0.2,
            }),
            true,
            true,
            false,
        );
        let msg = tokio::time::timeout(Duration::from_secs(2), sent_putt(&mut rx))
            .await
            .expect("the dispatch still forwards it; the wire rule decides")
            .unwrap();
        use crate::open_connect::Provenance;
        assert_eq!(msg.provenance.ball_speed, Provenance::Estimated);
        assert_eq!(msg.provenance.hla, Provenance::Estimated);
        assert!(
            msg.pureplay_oc_json().is_none(),
            "the OpenConnect rule refuses the estimated putt"
        );

        // Multiplier 1.0: speed and direction are the camera's measurement
        // and the shot goes, with exactly those two values.
        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 3.0,
                total_spin: 0.0,
                launch_direction: 0.2,
            }),
            true,
            true,
            true,
        );
        let msg = tokio::time::timeout(Duration::from_secs(2), sent_putt(&mut rx))
            .await
            .expect("the measured putt is forwarded")
            .unwrap();
        assert_eq!(msg.provenance.ball_speed, Provenance::Measured);
        assert_eq!(msg.provenance.hla, Provenance::Measured);
        let json = msg
            .pureplay_oc_json()
            .expect("the measured putt goes out")
            .expect("it serializes");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["BallData"]["Speed"], 3.0);
        assert_eq!(v["BallData"]["Hla"], 0.2);
        assert!(v["BallData"].get("Vla").is_none());
        assert!(v["BallData"].get("TotalSpin").is_none());
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }

    #[tokio::test]
    async fn toggle_auto_close_does_not_enable_when_not_wanted() {
        let (_keep, ctx, _enabled, _rx) = putt_ctx("toggle-unwanted");
        ctx.update_settings(|s| {
            s.putting.putting_enabled = true;
            s.putting.use_native_putting = false;
            s.putting.only_launch_when_putting = false;
        });
        ctx.set_putting_bar(PuttingBar::Off);
        let mgr = PuttingManager::new(ctx.clone());
        // wanted starts false: toggling auto-close flips the setting only.
        mgr.toggle_auto_close().await;
        assert!(ctx.read_ui(|ui| ui.settings.putting.only_launch_when_putting));
        assert!(mgr.bound_port().await.is_none());
        assert_eq!(ctx.snapshot().putting_bar, PuttingBar::Off);
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }

    #[tokio::test]
    async fn dispatch_putt_shot_does_nothing_when_master_switch_is_off() {
        let (_keep, ctx, enabled, mut rx) = putt_ctx("master-off");
        ctx.update_settings(|s| s.putting.putting_enabled = false);
        while rx.try_recv().is_ok() {}
        ctx.set_putting_bar(PuttingBar::Off);

        dispatch_putt_shot(
            &ctx,
            &enabled,
            Some(PuttingBallData {
                ball_speed: 3.0,
                total_spin: 0.0,
                launch_direction: 0.2,
            }),
            true,
            true,
            true,
        );
        assert_eq!(ctx.snapshot().putting_bar, PuttingBar::Off);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), sent_putt(&mut rx))
                .await
                .is_err(),
            "no putt is sent while the master switch is off"
        );
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }
}
