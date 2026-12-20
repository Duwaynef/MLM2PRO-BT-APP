//! The LAN data plane of the experimental [`super::mode::ConnectionMode::Wifi`]
//! and [`super::mode::ConnectionMode::Usb`] modes.
//!
//! The vendor app talks to both the MLM2PRO and the MLM2XPRO as a network
//! device, so this reuses the MLM2PRO's LAN stack rather than copying it:
//!
//! * the pure-Rust CurveZMQ DEALER transport (`mlm::curvezmq`);
//! * the CurveZMQ server-seed bootstrap and the per-serial link profile from
//!   the partner service (`mlm::bootstrap`);
//! * the chunked file download (`mlm2pro::file_transfer`, via [`super::files`]);
//! * and the unit conversation itself — [`super::session::Session`] is free of
//!   I/O, so the same state machine runs over Bluetooth and over the network.
//!
//! What the vendor library (`libV3Lib.so`, disassembled) confirms: the wire
//! ids of this driver's commands, the `PIPIPI_DR`/`POPOPO` sentinels in its
//! `ZMQDealerRouterConnection`, the `:32501` RDC port, the `:64646`/`:64660`
//! file-transfer ports — and that it has **no CoAP** at all, so the MLM2PRO's
//! CoAP exchange is not part of this chain.
//!
//! What it does not confirm, and this module therefore bounds and traces:
//! the server-key mechanism (the vendor library has its own `ZMQKeyManager`;
//! the `:53560` probe here is the MLM2PRO's), and the key material the unit
//! wants for `APIAuthenticate` — the likelier cloud-profile form first, then
//! null keys once, logging which worked.
//!
//! Unconfirmed on a unit and visible in the trace when it matters: the USB
//! subnet and ids, and whether the `:53560` seed probe works on an MLM2XPRO.

use super::files;
use super::monitor::Shared;
use super::protocol::{self, Command};
use super::session::{Desired, Output, Session};
use super::trace::{TraceLog, TAG_LAN};
use crate::launch_monitor::mlm::bootstrap::{self, LinkProfile};
use crate::launch_monitor::mlm::curvezmq::CurveDealer;
use crate::launch_monitor::mlm::ids;
use crate::launch_monitor::mlm::mlm2pro::file_transfer::TransferPorts;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// The RDC command channel.
pub const RDC_PORT: u16 = 32501;
/// The CurveZMQ server-seed bootstrap.
pub const SEED_PORT: u16 = bootstrap::ZMTP_PORT;
/// The sentinels the MLM2PRO's router expects; the MLM2XPRO is assumed to
/// want the same, unconfirmed.
const SENTINEL_CONNECT: &[u8] = b"PIPIPI_DR";
const SENTINEL_DISCONNECT: &[u8] = b"POPOPO";

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
/// After the sentinel, wait this long for the unit's first word. Nothing
/// arriving does not fail the connection: the session carries on regardless.
const ANNOUNCE_WAIT: Duration = Duration::from_secs(3);
/// ZMTP keep-alive and the silence limit.
const PING_INTERVAL: Duration = Duration::from_secs(5);
const SILENCE_LIMIT: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(50);
/// The port probe and the pre-authentication device info.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const INFO_TIMEOUT: Duration = Duration::from_secs(5);
/// Cloud profile fetch bound.
const PROFILE_TIMEOUT: Duration = Duration::from_secs(10);
/// Between a teardown command and the next.
const TEARDOWN_SETTLE: Duration = Duration::from_millis(300);
/// The first-answer gate: when not one frame of any kind has arrived from the
/// unit this long after the conversation started, the attempt ends with a
/// conclusive reason instead of running on. A unit that is answering at all
/// answers the sentinel or the first command within seconds; the ZMTP
/// keep-alives do not count, so a unit whose stack is alive but whose API is
/// silent cannot hold the attempt open forever (the 2026-12-20 tester log ran
/// 501 s on a unit that answered nothing). The offline tests shorten it.
const FIRST_ANSWER_LIMIT: Duration = Duration::from_secs(120);
/// How long the teardown waits for what the unit already sent, so the close
/// that follows has nothing unread in it.
const DRAIN_CAP: Duration = Duration::from_millis(500);

/// The steps of a LAN attempt, in order. The Wi-Fi join steps come before
/// them and are planned by the caller, when there are any. Authentication
/// comes before the session setup: the unit takes the keys first, and the
/// setup is done when the unit is armed.
const PLAN: [&str; 9] = [
    "port probe",
    "CurveZMQ server seed",
    "CurveZMQ handshake",
    "PIPIPI_DR sentinel",
    "device identity",
    "link profile",
    "authentication",
    "session setup",
    "teardown",
];

/// The ports of one connection. Fixed in production (the vendor library
/// loads `:32501`, `:64646` and `:64660` itself); the offline tests point
/// them at loopback mocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanPorts {
    pub rdc: u16,
    pub seed: u16,
    pub files_data: u16,
    pub files_seed: u16,
    /// Whether the connect phase probes the ports before opening anything.
    /// The loopback mocks of the offline tests cannot serve an empty
    /// connection, so they turn it off; production leaves it on.
    pub probe_ports: bool,
    /// How long the conversation may run with not one frame received before
    /// the first-answer gate ends it ([`FIRST_ANSWER_LIMIT`]); the offline
    /// tests shorten it.
    pub first_answer_limit: Duration,
}

impl Default for LanPorts {
    fn default() -> Self {
        Self {
            rdc: RDC_PORT,
            seed: SEED_PORT,
            files_data: crate::launch_monitor::mlm::mlm2pro::file_transfer::FILE_TRANSFER_PORT,
            files_seed: crate::launch_monitor::mlm::mlm2pro::file_transfer::FILE_TRANSFER_SEED_PORT,
            probe_ports: true,
            first_answer_limit: FIRST_ANSWER_LIMIT,
        }
    }
}

impl LanPorts {
    pub fn transfer(&self) -> TransferPorts {
        TransferPorts {
            data: self.files_data,
            seed: self.files_seed,
        }
    }
}

/// Which key material an authentication attempt used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthVariant {
    /// The cloud link profile's session keys, encrypted under its comm key.
    ProfileKeys,
    /// Empty session keys, encrypted under the static V3 key.
    NullKeys,
}

impl AuthVariant {
    pub fn label(self) -> &'static str {
        match self {
            Self::ProfileKeys => "the cloud profile's keys",
            Self::NullKeys => "null session keys",
        }
    }
}

/// One prepared authentication command: the wire data and what it means.
#[derive(Clone)]
struct AuthCommand {
    variant: AuthVariant,
    data: Value,
}

/// Whether something listens on `addr`: a refusal counts as an answer (the
/// port is reached), only a timeout means nothing answered.
fn port_listening(addr: SocketAddr) -> bool {
    match TcpStream::connect_timeout(&addr, PROBE_TIMEOUT) {
        Ok(_) => true,
        Err(e) => matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::HostUnreachable
        ),
    }
}

/// Whether the first-answer gate opens: not one frame of any kind has
/// arrived from the unit for longer than the limit.
fn first_answer_gate_opened(frames_seen: usize, waited: Duration, limit: Duration) -> bool {
    frames_seen == 0 && waited > limit
}

/// The conclusive line for a unit that takes the handshake and answers
/// nothing: what a remote debugger needs first, with no secret in it.
fn silent_unit_line(commands_sent: usize, waited: Duration) -> String {
    format!(
        "the unit answered nothing: {commands_sent} command(s) sent, no frame received in {} s; \
         the link itself is up (the sends went out), so the unit's API is not answering - check \
         that this is the MLM2XPRO on the link, that no other app holds it, and try Bluetooth mode",
        waited.as_secs()
    )
}

/// What [`connect`] ends with: the open dealer and everything the session and
/// the trace need.
pub struct LanConnection {
    pub dealer: CurveDealer,
    pub session: Session,
    pub ip: String,
    pub ports: LanPorts,
    /// Frames that arrived before the session started; the run feeds them in.
    early_frames: Vec<Vec<u8>>,
    auth: Vec<AuthCommand>,
    /// The variant of the authentication command in flight, if any.
    auth_in_flight: Option<AuthVariant>,
    /// How many authentication commands were already answered.
    auth_tried: usize,
    /// The authentication step, open until the unit answers or the attempt
    /// ends; dropping it without a result would mark it NOT REACHED.
    auth_step: Option<super::trace::StepGuard>,
    /// The session setup step: open once the unit has taken the
    /// authentication (or from the start when there is none), done when the
    /// unit is armed, failed when the attempt ends before that.
    session_step: Option<super::trace::StepGuard>,
    pub serial: Option<String>,
    pub profile: Option<LinkProfile>,
    /// Application frames received since the connect began, the sentinel's
    /// announcement included: any one of them proves the unit's API speaks.
    frames_seen: usize,
    /// Commands sent to the unit, the connect's own `GetDeviceInfo` included.
    commands_sent: usize,
    /// The conclusive silence line was logged once per attempt.
    no_answer_noted: bool,
}

impl Drop for LanConnection {
    fn drop(&mut self) {
        if let Some(mut guard) = self.auth_step.take() {
            guard.fail_if_open(
                "the attempt ended before the unit answered the authentication",
            );
        }
    }
}

/// Connect the LAN data plane, step by step, each step traced.
///
/// `serial` is the unit's if it is already known (from the Bluetooth name in
/// Wi-Fi mode); `cached` is its link profile from `Settings.json`, if any.
pub async fn connect(
    ip: &str,
    serial: Option<&str>,
    cached: Option<LinkProfile>,
    ports: LanPorts,
    desired: Desired,
    trace: &Arc<TraceLog>,
) -> Result<LanConnection> {
    let trace = trace.with_tag(TAG_LAN);
    trace.plan_steps(&PLAN);
    let addr: SocketAddr = format!("{ip}:{}", ports.rdc)
        .parse()
        .with_context(|| format!("the unit address {ip} is not usable"))?;

    // Step 1: which of the known ports answer. Informational, and the first
    // thing a remote debugger needs.
    let step = trace.step("port probe");
    if ports.probe_ports {
        let seed_open = port_listening(SocketAddr::new(addr.ip(), ports.seed));
        let rdc_open = port_listening(addr);
        let files_open = port_listening(SocketAddr::new(addr.ip(), ports.files_data));
        step.ok_with(format!(
            "seed :{} {}, rdc :{} {}, files :{} {}",
            ports.seed,
            if seed_open { "answered" } else { "no answer" },
            ports.rdc,
            if rdc_open { "answered" } else { "no answer" },
            ports.files_data,
            if files_open { "answered" } else { "no answer" },
        ));
    } else {
        step.skip_with("the offline tests");
    }

    // Step 2: the CurveZMQ server key. The vendor library fetches it the
    // same way over a plain socket, and reads only the 41-byte key stride;
    // what the exchange showed beyond the key (lengths, frame count, the
    // peer's ZMTP mechanism and version) is public data for the trace. The
    // data port's greeting is read too, when the probe runs: a failed
    // handshake is far easier to read with both mechanisms named.
    let step = trace.step("CurveZMQ server seed");
    if ports.probe_ports {
        match bootstrap::probe_peer_greeting(ip, ports.rdc).await {
            Ok((mechanism, version)) => trace.note(&format!(
                "data port :{} greets with {} ZMTP {}.{}",
                ports.rdc, mechanism, version.0, version.1
            )),
            Err(e) => trace.note(&format!(
                "data port :{} sends no ZMTP greeting ({e:#})",
                ports.rdc
            )),
        }
    }
    let exchange = tokio::time::timeout(PROFILE_TIMEOUT, bootstrap::fetch_server_seed_v3(ip, ports.seed))
        .await
        .context("the seed probe timed out")?
        .context("the unit did not hand out a CurveZMQ server key")?;
    trace.note(&format!(
        "seed port :{} answered: {} byte(s) in {} frame(s), peer {} ZMTP {}.{}",
        ports.seed,
        exchange.reply_len,
        exchange.reply_frames,
        exchange.peer_mechanism,
        exchange.peer_version.0,
        exchange.peer_version.1
    ));
    step.ok_with(format!("key obtained from :{}", ports.seed));

    // Step 3: the CurveZMQ handshake.
    let step = trace.step("CurveZMQ handshake");
    let mut dealer = CurveDealer::connect(addr, &exchange.seed, HANDSHAKE_TIMEOUT)
        .await
        .with_context(|| "the CURVE handshake failed".to_string())?;
    step.ok_with(format!(
        "peer Socket-Type={}",
        dealer.server_socket_type().unwrap_or("unknown")
    ));

    // Step 4: the sentinel and the unit's first word.
    let step = trace.step("PIPIPI_DR sentinel");
    dealer
        .send(&[SENTINEL_CONNECT])
        .await
        .context("sending the PIPIPI_DR sentinel failed")?;
    let mut early_frames = Vec::new();
    match tokio::time::timeout(ANNOUNCE_WAIT, dealer.recv()).await {
        Ok(Ok(frames)) => {
            step.ok_with(format!("the unit answered with {} frame(s)", frames.len()));
            early_frames.extend(frames);
        }
        Ok(Err(e)) => {
            step.fail(format!("the unit answered with an error: {e}"));
            return Err(anyhow!("{e:#}"));
        }
        Err(_) => {
            step.ok_with("nothing arrived; continuing without waiting");
        }
    }

    // Step 5: the serial, when it is not known yet. One unauthenticated
    // `GetDeviceInfo` may reveal it; if the unit refuses, that is logged and
    // the connection carries on without a cloud profile. Every frame of this
    // wait is kept for the session.
    let mut serial = serial.map(str::to_string);
    let step = trace.step("device identity");
    let mut device_info_queried = false;
    if serial.is_none() {
        device_info_queried = true;
        let message = protocol::encode(Command::GetDeviceInfo, 1, &Value::Null);
        dealer
            .send(&[message.as_slice()])
            .await
            .context("sending GetDeviceInfo failed")?;
        let deadline = Instant::now() + INFO_TIMEOUT;
        let mut answered = false;
        while !answered && Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(Ok(frames)) = tokio::time::timeout(left, dealer.recv()).await else {
                break;
            };
            for frame in frames {
                if let Ok(envelope) = protocol::decode(&frame) {
                    if matches!(
                        envelope.event_id,
                        protocol::event::DEVICE_INFO | protocol::event::COMMAND_RESULT
                    ) {
                        if let Some(s) = serial_of(&envelope.data) {
                            serial = Some(s);
                        }
                        // The answer to our own query: no point waiting longer.
                        answered = matches!(envelope.event_id, protocol::event::COMMAND_RESULT);
                    }
                }
                early_frames.push(frame);
            }
        }
    }
    match &serial {
        Some(s) => step.ok_with(format!("serial {}", trace.serial_pseudonym(s))),
        None => step.ok_with(
            "no serial arrived; the cloud profile cannot be fetched (open question for testers)",
        ),
    }

    // Step 6: the link profile, cached first, then the partner service.
    let step = trace.step("link profile");
    let mut profile = cached.filter(|p| p.is_complete());
    if profile.is_none() {
        if let Some(serial) = serial.clone() {
            match tokio::time::timeout(PROFILE_TIMEOUT, bootstrap::fetch_link_profile(&serial)).await
            {
                Ok(Ok(p)) if p.is_complete() => {
                    profile = Some(p.clone());
                    step.ok_with("fetched from the partner service");
                }
                Ok(Ok(_)) => step.ok_with("the partner service returned an incomplete profile"),
                Ok(Err(e)) => step.fail(format!("the partner service failed: {e}")),
                Err(_) => step.fail("the partner service timed out"),
            }
        } else {
            step.skip_with("no serial");
        }
    } else {
        step.ok_with("taken from the saved cache");
    }

    // Step 7: the authentication, in front of the session's own commands.
    // Only the first variant is queued; a refusal puts the next one back.
    // The vendor library has no CoAP, so there is no exchange step here
    // (the MLM2PRO's chain has one).
    let peer_id = protocol::peer_id()
        .inspect_err(|e| trace.note(&format!("no partner id - {e:#}")))
        .ok();
    let mut session = Session::new(desired, peer_id);
    let auth = auth_commands(profile.as_ref());
    if let Some(first) = auth.first() {
        session.prepend_handshake(vec![(Command::ApiAuthenticate, first.data.clone())]);
    }
    // The manual GetDeviceInfo above took command number 1, when it was sent.
    if device_info_queried {
        session.resume_numbering_at(2);
    }
    let auth_in_flight = auth.first().map(|a| a.variant);
    // Step 8: the session setup is done when the unit is armed, which
    // happens after the authentication; with no authentication to do, it
    // starts here.
    let (auth_step, session_step) = if auth.is_empty() {
        let guard = trace.step("authentication");
        guard.skip_with("no key material to authenticate with");
        (None, Some(trace.step("session setup")))
    } else {
        trace.note(&format!(
            "{} authentication form(s) prepared; the first goes first, the rest on a refusal",
            auth.len()
        ));
        (Some(trace.step("authentication")), None)
    };
    let connection = LanConnection {
        dealer,
        session,
        ip: ip.to_string(),
        ports,
        early_frames,
        auth,
        auth_in_flight,
        auth_tried: 0,
        auth_step,
        session_step,
        serial,
        profile,
        frames_seen: 0,
        // The connect's own GetDeviceInfo counts as a command sent.
        commands_sent: usize::from(device_info_queried),
        no_answer_noted: false,
    };
    Ok(connection)
}

/// The authentication commands, likeliest first: the cloud profile's keys,
/// then null keys. Only the forms the unit could plausibly want; never more
/// than two.
fn auth_commands(profile: Option<&LinkProfile>) -> Vec<AuthCommand> {
    let peer = bootstrap::static_peer_id().unwrap_or_default();
    let static_key = static_comm_key().ok();
    let mut commands = Vec::new();
    if let Some(profile) = profile.filter(|p| p.is_complete()) {
        if let Some(key) = decode_key(&profile.comm_seed).or(static_key) {
            commands.push(AuthCommand {
                variant: AuthVariant::ProfileKeys,
                data: auth_data(&profile.session_seed_a, &profile.session_seed_b, &peer, &key),
            });
            if let Some(key) = static_key {
                commands.push(AuthCommand {
                    variant: AuthVariant::NullKeys,
                    data: auth_data("", "", &peer, &key),
                });
            }
        }
    } else if let Some(key) = static_key {
        commands.push(AuthCommand {
            variant: AuthVariant::NullKeys,
            data: auth_data("", "", &peer, &key),
        });
    }
    commands
}

/// The auth body as it goes on the wire: scrambled JSON, base64.
fn auth_data(api_key: &str, secret_key: &str, peer: &str, key: &[u8; 32]) -> Value {
    let body = json!({
        "ApiKey": api_key,
        "PartnerId": peer,
        "SecretKey": secret_key,
    });
    let plain = serde_json::to_vec(&body).expect("plain values serialize");
    let scrambled =
        crate::transform::scramble_with_offset(&plain, key, &protocol::COMM_OFFSET)
    .expect("the key and offset are valid");
    Value::String(base64::engine::general_purpose::STANDARD.encode(scrambled))
}

fn decode_key(b64: &str) -> Option<[u8; 32]> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    bytes.try_into().ok()
}

fn static_comm_key() -> Result<[u8; 32]> {
    let text = String::from_utf8(ids::unscramble_embedded(ids::STATIC_COMM_SEED_HEX)?)?;
    decode_key(&text).context("the static comm key has the wrong size")
}

/// A serial-looking string: long enough and alphanumeric.
fn looks_like_serial(value: &str) -> bool {
    value.len() >= 6 && value.chars().all(|c| c.is_ascii_alphanumeric())
}

/// The serial of a `GetDeviceInfo` answer, if it carries one. The unit may
/// put it at the top level or inside the command result's `Data`.
fn serial_of(data: &Value) -> Option<String> {
    let direct = data.get("SerialNo").and_then(Value::as_str);
    let nested = data
        .get("Data")
        .and_then(|data| data.get("SerialNo"))
        .and_then(Value::as_str);
    let serial = direct.or(nested)?.trim();
    looks_like_serial(serial).then(|| serial.to_string())
}

/// How [`LanConnection::run`] ended.
#[derive(Debug)]
pub enum RunEnd {
    Stopped,
    Lost(String),
    /// The unit cannot be used with this app (an older unit, say).
    Unusable(String),
}

/// What to do after one session output.
enum Flow {
    Continue,
    Stop(RunEnd),
}

/// What the run loop's select produced; handled outside the select so its
/// futures and the loop body never borrow the same piece at once.
enum Event {
    Frames(
        std::result::Result<Vec<Vec<u8>>, crate::launch_monitor::mlm::curvezmq::CurveError>,
    ),
    Command(Option<super::link::LinkCommand>),
    Tick,
}

impl LanConnection {
    /// Run the conversation until the link is lost or a `Stop` command
    /// arrives. Outputs go to the driver's [`Shared`], exactly as over
    /// Bluetooth.
    pub async fn run(
        mut self,
        commands: mpsc::UnboundedReceiver<super::link::LinkCommand>,
        shared: &Arc<Shared>,
        trace: &Arc<TraceLog>,
    ) -> RunEnd {
        let trace = trace.with_tag(TAG_LAN);
        let end = self.run_inner(commands, shared, &trace).await;
        self.end_session_step();
        end
    }

    async fn run_inner(
        &mut self,
        mut commands: mpsc::UnboundedReceiver<super::link::LinkCommand>,
        shared: &Arc<Shared>,
        trace: &TraceLog,
    ) -> RunEnd {
        shared.session_changed(&self.session);
        let opened_at = Instant::now();
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_ping = Instant::now();
        let mut sent_at: std::collections::HashMap<u32, Instant> = std::collections::HashMap::new();
        let mut early = std::mem::take(&mut self.early_frames);
        loop {
            // Frames that arrived before the session existed: logged like
            // any inbound frame, then fed to the session.
            while !early.is_empty() {
                let frame = early.remove(0);
                self.trace_inbound(&frame, trace, &mut sent_at);
                if let Flow::Stop(end) = self.feed(frame, shared, trace) {
                    return end;
                }
            }
            let event = tokio::select! {
                biased;
                received = self.dealer.recv() => Event::Frames(received),
                command = commands.recv() => Event::Command(command),
                _ = ticker.tick() => Event::Tick,
            };
            match event {
                Event::Frames(Ok(frames)) => {
                    for frame in frames {
                        self.trace_inbound(&frame, trace, &mut sent_at);
                        if let Flow::Stop(end) = self.feed(frame, shared, trace) {
                            return end;
                        }
                    }
                }
                Event::Frames(Err(e)) => {
                    trace.error("receive", &format!("{e}"), None, "counting the link lost");
                    return RunEnd::Lost(format!("the unit stopped answering: {e}"));
                }
                Event::Command(Some(super::link::LinkCommand::Update)) => {
                    self.session.set_desired(shared.desired());
                }
                Event::Command(Some(super::link::LinkCommand::CancelPendingArm)) => {
                    self.session.cancel_pending_arm();
                }
                Event::Command(Some(super::link::LinkCommand::Stop(ack))) => {
                    self.teardown(trace).await;
                    let _ = ack.send(());
                    return RunEnd::Stopped;
                }
                // Nothing to resubscribe over a socket.
                Event::Command(Some(super::link::LinkCommand::Resubscribe)) => {}
                Event::Command(None) => {
                    self.teardown(trace).await;
                    return RunEnd::Stopped;
                }
                Event::Tick => {
                    let now = Instant::now();
                    if now.duration_since(last_ping) >= PING_INTERVAL {
                        last_ping = now;
                        if let Err(e) = self.dealer.ping().await {
                            trace.repeat("keep-alive failed", "");
                            trace.note(&format!("the keep-alive failed: {e}"));
                        }
                    }
                    if self.dealer.silent_for() > SILENCE_LIMIT {
                        trace.timeout(
                            "anything from the unit",
                            &format!("nothing for {} s", SILENCE_LIMIT.as_secs()),
                        );
                        return RunEnd::Lost("the unit went silent".into());
                    }
                    // The first-answer gate: the ZMTP keep-alives above can
                    // go on for ever while the unit's API answers nothing, so
                    // a unit that has not spoken a frame of its own within the
                    // limit ends the attempt with a conclusive reason.
                    if first_answer_gate_opened(
                        self.frames_seen,
                        opened_at.elapsed(),
                        self.ports.first_answer_limit,
                    ) {
                        let line = silent_unit_line(self.commands_sent, opened_at.elapsed());
                        trace.timeout("any answer from the unit", &line);
                        shared.handle(Output::Notice(
                            "The MLM2XPRO answered nothing on the link. See the trace log (Export Logs for Support), then try Bluetooth mode.".to_string(),
                        ));
                        return RunEnd::Lost(line);
                    }
                    trace.repeat("link alive", "");
                    for output in self.session.tick(now) {
                        if let Flow::Stop(end) = self.handle_output(output, shared, trace) {
                            return end;
                        }
                    }
                    self.note_armed();
                }
            }
            if let Some(message) = self.session.next_message(Instant::now()) {
                let (id, name, seq) = command_of(&message);
                let decoded = decoded_message(&message);
                trace.message(&super::trace::Message {
                    direction: "TX",
                    id,
                    name: &name,
                    seq,
                    payload: &message,
                    decoded: decoded.as_ref(),
                    reply_ms: None,
                });
                if let Err(e) = self.dealer.send(&[message.as_slice()]).await {
                    trace.error("send", &format!("{e}"), None, "counting the link lost");
                    return RunEnd::Lost(format!("the unit stopped answering: {e}"));
                }
                self.commands_sent += 1;
                sent_at.insert(seq, Instant::now());
            }
        }
    }

    /// Feed one frame to the session and handle its outputs.
    fn feed(&mut self, frame: Vec<u8>, shared: &Arc<Shared>, trace: &TraceLog) -> Flow {
        self.frames_seen += 1;
        for output in self.session.on_message(&frame, Instant::now()) {
            match self.handle_output(output, shared, trace) {
                Flow::Continue => {}
                stop => return stop,
            }
        }
        self.note_armed();
        Flow::Continue
    }

    /// The session setup step is done only when the unit is armed; the
    /// check runs after every batch of outputs.
    fn note_armed(&mut self) {
        if self.session.is_armed() {
            if let Some(guard) = self.session_step.take() {
                guard.ok_with("the unit is armed and ready");
            }
        }
    }

    /// The session setup starts once the unit has taken the authentication.
    fn open_session_step(&mut self, trace: &TraceLog) {
        if self.session_step.is_none() {
            self.session_step = Some(trace.step("session setup"));
        }
    }

    /// The session setup is done only when the unit is armed. When the
    /// attempt ends before that, the step fails with the last refused
    /// command and code, so the summary says what stopped it.
    fn end_session_step(&mut self) {
        if let Some(guard) = self.session_step.take() {
            match self.session.last_failed() {
                Some((command, code)) => guard.fail(format!(
                    "the unit never became armed; it refused {} with code {code} ({})",
                    command.name(),
                    protocol::error_text(code)
                )),
                None => guard.fail("the unit never became armed"),
            }
        }
    }

    /// One inbound frame to the trace: quiet events are summarized, the rest
    /// written out whole. A command result carries the time its command
    /// waited for the answer.
    fn trace_inbound(
        &self,
        frame: &[u8],
        trace: &TraceLog,
        sent_at: &mut std::collections::HashMap<u32, Instant>,
    ) {
        let decoded = serde_json::from_slice::<Value>(frame).ok();
        let id = decoded
            .as_ref()
            .and_then(|v| v.get("EventID"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u16;
        match id {
            protocol::event::HEARTBEAT_SIGNAL => {
                trace.repeat("heartbeat", "");
                return;
            }
            protocol::event::DEVICE_PARAMS => {
                trace.repeat("device params", "");
                return;
            }
            _ => {}
        }
        let name = decoded
            .as_ref()
            .and_then(|v| v.get("EventName"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        // The answer to a command we sent: how long it waited.
        let reply_ms = if id == protocol::event::COMMAND_RESULT {
            decoded.as_ref().and_then(|v| {
                v.get("Data")
                    .and_then(|d| d.get("CommandNumber"))
                    .and_then(Value::as_u64)
                    .and_then(|number| sent_at.remove(&(number as u32)))
            })
            .map(|sent| sent.elapsed().as_millis())
        } else {
            None
        };
        trace.message(&super::trace::Message {
            direction: "RX",
            id,
            name: &name,
            seq: 0,
            payload: frame,
            decoded: decoded.as_ref(),
            reply_ms,
        });
    }

    /// One session output: the auth retry lives here, everything else goes to
    /// the driver.
    fn handle_output(
        &mut self,
        output: Output,
        shared: &Arc<Shared>,
        trace: &TraceLog,
    ) -> Flow {
        match output {
            Output::AuthFinished(true, _) => {
                let variant = self.auth_in_flight.take();
                if let Some(guard) = self.auth_step.take() {
                    guard.ok_with(format!(
                        "worked with {}",
                        variant.map(|v| v.label()).unwrap_or("an unknown form")
                    ));
                }
                // The unit took the keys: the session setup runs on.
                self.open_session_step(trace);
                Flow::Continue
            }
            Output::AuthFinished(false, code) => {
                let variant = self.auth_in_flight.take();
                // The unit does not use this command at all: carry on.
                if matches!(code, 103 | 16) {
                    if let Some(guard) = self.auth_step.take() {
                        guard.ok_with(format!(
                            "the unit refused with code {code} ({}); continuing without it",
                            protocol::error_text(code)
                        ));
                    }
                    self.open_session_step(trace);
                    return Flow::Continue;
                }
                self.auth_tried += 1;
                let next = self.auth.get(self.auth_tried).cloned();
                match next {
                    Some(next) => {
                        trace.error(
                            "authentication",
                            &format!(
                                "the unit refused {} with code {code} ({})",
                                variant.map(|v| v.label()).unwrap_or("?"),
                                protocol::error_text(code)
                            ),
                            Some(code),
                            &format!("trying {}", next.variant.label()),
                        );
                        self.session
                            .push_handshake_front(Command::ApiAuthenticate, next.data.clone());
                        self.auth_in_flight = Some(next.variant);
                        Flow::Continue
                    }
                    None => {
                        if let Some(mut guard) = self.auth_step.take() {
                            guard.fail_if_open(format!(
                                "the unit refused authentication (code {code}, {}) after {} attempt(s)",
                                protocol::error_text(code),
                                self.auth_tried
                            ));
                        }
                        Flow::Stop(RunEnd::Lost(format!(
                            "the unit refused authentication (code {code}, {})",
                            protocol::error_text(code)
                        )))
                    }
                }
            }
            Output::FileReady(data) => {
                files::handle_file_ready(
                    &shared.ctx,
                    trace,
                    &self.ip,
                    &data,
                    self.ports.transfer(),
                );
                Flow::Continue
            }
            Output::Log(text) => {
                // The first command that got no answer at all: state the
                // counts once, so the log tells a unit that is slow apart from
                // one whose API never answers.
                if !self.no_answer_noted && text.starts_with("no answer to") {
                    self.no_answer_noted = true;
                    trace.error(
                        "unit silence",
                        &format!(
                            "the unit answered none of the commands sent so far ({} sent, {} frame(s) received)",
                            self.commands_sent, self.frames_seen
                        ),
                        None,
                        "carrying on; the attempt ends if no frame arrives at all within the first-answer limit",
                    );
                }
                shared.handle(Output::Log(text));
                Flow::Continue
            }
            Output::Lost(reason) => Flow::Stop(RunEnd::Lost(reason.to_string())),
            Output::Unusable(reason) => Flow::Stop(RunEnd::Unusable(reason)),
            output => {
                shared.handle(output);
                Flow::Continue
            }
        }
    }

    /// Ordered teardown: the session's final commands, then the sentinel.
    async fn teardown(&mut self, trace: &TraceLog) {
        let step = trace.step("teardown");
        for message in self.session.final_messages() {
            if self.dealer.send(&[message.as_slice()]).await.is_err() {
                break;
            }
            tokio::time::sleep(TEARDOWN_SETTLE).await;
        }
        match self.dealer.send(&[SENTINEL_DISCONNECT]).await {
            Ok(()) => step.ok_with("POPOPO sent"),
            Err(e) => step.fail(format!("POPOPO failed: {e}")),
        }
        self.drain_inbound().await;
    }

    /// Read and drop what the unit already sent, bounded, before the socket
    /// goes. Closing with bytes still unread makes Windows reset the peer
    /// instead of delivering a clean end, and that reset can swallow the
    /// peer's last frames; draining first makes the close graceful on every
    /// platform. The session is over, so the frames are only read away.
    async fn drain_inbound(&mut self) {
        let deadline = tokio::time::sleep(DRAIN_CAP);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                received = self.dealer.recv() => {
                    if received.is_err() {
                        return;
                    }
                }
                _ = &mut deadline => return,
            }
        }
    }
}

/// The command of an outbound message, for the trace.
fn command_of(message: &[u8]) -> (u16, String, u32) {
    let Ok(value) = serde_json::from_slice::<Value>(message) else {
        return (0, "undecodable".into(), 0);
    };
    let id = value.get("CommandID").and_then(Value::as_u64).unwrap_or(0) as u16;
    let name = value
        .get("CommandName")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let seq = value.get("CommandNumber").and_then(Value::as_u64).unwrap_or(0) as u32;
    (id, name, seq)
}

/// The decoded form of an outbound message for the trace. A scrambled body is
/// a base64 blob; it is replaced here by its shape, the trace hides secret
/// fields too.
fn decoded_message(message: &[u8]) -> Option<Value> {
    let mut value: Value = serde_json::from_slice(message).ok()?;
    if value.get("IsEncrypted").and_then(Value::as_bool) == Some(true) {
        let len = value.get("Data").and_then(Value::as_str).map_or(0, str::len);
        value["Data"] = json!(format!("<scrambled, {len} bytes>"));
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_auth_commands_follow_the_profile_when_there_is_one() {
        let profile = LinkProfile {
            comm_seed: base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
            exchange_blob: "blob".into(),
            session_seed_a: "key-a".into(),
            session_seed_b: "key-b".into(),
            ..Default::default()
        };
        let commands = auth_commands(Some(&profile));
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].variant, AuthVariant::ProfileKeys);
        assert_eq!(commands[1].variant, AuthVariant::NullKeys);
        // The data is a base64 blob that opens back to the auth body.
        let text = commands[0].data.as_str().unwrap();
        let bytes = base64::engine::general_purpose::STANDARD.decode(text).unwrap();
        let key = decode_key(&profile.comm_seed).unwrap();
        let plain =
            crate::transform::unscramble_with_offset(&bytes, &key, &protocol::COMM_OFFSET).unwrap();
        let body: Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(body["ApiKey"], "key-a");
        assert_eq!(body["SecretKey"], "key-b");
    }

    #[test]
    fn without_a_profile_only_the_null_form_exists() {
        let commands = auth_commands(None);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].variant, AuthVariant::NullKeys);
        let incomplete = LinkProfile::default();
        assert_eq!(auth_commands(Some(&incomplete)).len(), 1);
    }

    #[test]
    fn the_serial_needs_to_look_like_one() {
        assert!(serial_of(&json!({"SerialNo": "M2X000111222333"})).is_some());
        // Inside the command result's Data, as the wire carries it.
        assert!(serial_of(&json!({"Data": {"SerialNo": "M2X000111222333"}})).is_some());
        assert!(serial_of(&json!({"SerialNo": "x"})).is_none());
        assert!(serial_of(&json!({"SerialNo": "not one!"})).is_none());
        assert!(serial_of(&json!({})).is_none());
    }

    #[test]
    fn outbound_messages_describe_their_command() {
        let message = protocol::encode(Command::Arm, 3, &Value::Null);
        let (id, name, seq) = command_of(&message);
        assert_eq!((id, seq), (10004, 3));
        assert!(name.contains("Arm"));
        let decoded = decoded_message(&message).unwrap();
        assert_eq!(decoded["CommandID"], 10004);
        // A scrambled body is hidden behind its length.
        let scrambled = protocol::encode(Command::SetClub, 4, &json!({"ClubType": "DR"}));
        let decoded = decoded_message(&scrambled).unwrap();
        assert!(decoded["Data"].as_str().unwrap().contains("scrambled"));
    }

    #[tokio::test]
    async fn a_listening_port_is_found() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(port_listening(addr));
        let ports = LanPorts {
            rdc: addr.port(),
            probe_ports: true,
            ..LanPorts::default()
        };
        assert!(ports.probe_ports);
    }

    #[test]
    fn the_ports_default_to_the_documented_ones() {
        let ports = LanPorts::default();
        assert_eq!((ports.rdc, ports.seed), (32501, 53560));
        assert_eq!((ports.files_data, ports.files_seed), (64646, 64660));
        assert_eq!(ports.first_answer_limit, FIRST_ANSWER_LIMIT);
    }

    /// The gate needs total silence: one frame of any kind is an answer, and
    /// so is any frame within the limit. The 2026-12-20 tester log ran 501 s
    /// on a unit that answered nothing; with the gate it ends conclusive.
    #[test]
    fn the_first_answer_gate_needs_total_silence() {
        let limit = Duration::from_secs(120);
        assert!(first_answer_gate_opened(0, Duration::from_secs(121), limit));
        assert!(!first_answer_gate_opened(
            0,
            Duration::from_secs(119),
            limit
        ));
        assert!(
            !first_answer_gate_opened(1, Duration::from_secs(9999), limit),
            "one frame is an answer"
        );
    }

    /// The conclusive line names the counts and carries no secret.
    #[test]
    fn the_silent_unit_line_names_the_counts() {
        let line = silent_unit_line(8, Duration::from_secs(120));
        assert!(line.contains("answered nothing"), "{line}");
        assert!(line.contains("8 command(s) sent"), "{line}");
        assert!(line.contains("120 s"), "{line}");
    }
}