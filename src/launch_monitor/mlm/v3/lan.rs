//! The LAN data plane of the experimental [`super::mode::ConnectionMode::Wifi`]
//! and [`super::mode::ConnectionMode::Usb`] modes.
//!
//! The vendor app talks to both the MLM2PRO and the MLM2XPRO as a network
//! device, so this reuses the MLM2PRO's LAN stack rather than copying it:
//!
//! * the pure-Rust CurveZMQ DEALER transport (`mlm::curvezmq`);
//! * the CurveZMQ server-seed bootstrap and the per-serial link profile from
//!   the partner service (`mlm::bootstrap`);
//! * the chunked file download (`mlm::file_transfer`, via [`super::files`]);
//! * and the unit conversation itself — [`super::session::Session`] is free of
//!   I/O, so the same state machine runs over Bluetooth and over the network.
//!
//! The protocol's fixed parts: the wire ids of this driver's commands, the
//! `PIPIPI_DR`/`POPOPO` sentinels on the DEALER/ROUTER connection, the
//! `:32501` RDC port and the `:64646`/`:64660` file-transfer ports. The
//! client key is registered on the unit before it authenticates, so this
//! chain runs the MLM2PRO's CoAP exchange (`/cert` + `/dh` on `:5683`) when
//! there is a link profile's exchange blob — or the factory null licence's
//! DH data — and reopens the DEALER after a successful upload, in that
//! order.
//!
//! What is not confirmed on a unit, and this module therefore bounds and
//! traces: the server-key mechanism (the `:53560` probe here is the
//! MLM2PRO's), and the key
//! material the unit wants for `APIAuthenticate` — the likelier
//! cloud-profile form first, then the factory null licence's keys encrypted
//! under its own comm key, then the same keys in the plaintext form some
//! firmware expects, logging which worked. A refusal with code 2 or 3 after
//! a successful exchange replays the provisioning once, the protocol's
//! repair path.
//!
//! Unconfirmed on a unit and visible in the trace when it matters: the USB
//! subnet and ids, whether the unit serves CoAP at all, and whether the
//! `:53560` seed probe works on an MLM2XPRO.

use super::files;
use super::link_health::{LinkHealth, NetCounters, UnitLink};
use super::monitor::Shared;
use super::protocol::{self, Command};
use super::session::{Desired, Output, Session};
use super::trace::{TraceLog, TAG_LAN};
use crate::launch_monitor::mlm::bootstrap::{self, LinkProfile};
use crate::launch_monitor::mlm::curvezmq::CurveDealer;
use crate::launch_monitor::mlm::file_transfer::TransferPorts;
use crate::launch_monitor::mlm::ids;
use crate::logger::LogLevel;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// The RDC command channel.
pub use crate::launch_monitor::mlm::ids::RDC_PORT;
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
/// ZMTP keep-alive and the silence limit. Every `PING` tells the unit to
/// drop the connection when nothing else arrives within its TTL
/// (`curvezmq::zmtp::PING_TTL_DECISEC`, 5 s), so the interval must stay well
/// inside it: at 5 s (plus the 50 ms tick) a quiet stretch — the 3 s clock
/// wait, an 8 s `4029` wait — left the unit's side past the TTL. 1 s is what
/// the MLM2PRO's working RDC path sends (`rdc_zmq::protocol::HEARTBEAT_IVL`).
const PING_INTERVAL: Duration = Duration::from_secs(1);
const SILENCE_LIMIT: Duration = Duration::from_secs(30);
/// How long the LAN waits for the answer to `6000` before it goes on to `10001`.
/// 3 s, the protocol's own wait for the clock; `4029` is never skipped.
const LAN_CLOCK_WAIT: Duration = Duration::from_secs(3);
const TICK: Duration = Duration::from_millis(50);
/// The port probe and the pre-authentication device info.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const INFO_TIMEOUT: Duration = Duration::from_secs(5);
/// Cloud profile fetch bound.
const PROFILE_TIMEOUT: Duration = Duration::from_secs(10);
/// The CoAP exchange bound: the XPRO ladder (5 attempts x 8 s, 1 s between
/// them and 1 s after a success: [`bootstrap::XPRO_COAP_LADDER_MAX`], 45 s)
/// plus a margin, so the ladder's own limits are what ends it. A unit that
/// does not answer CoAP at all ends the exchange without it.
const EXCHANGE_TIMEOUT: Duration =
    Duration::from_secs(bootstrap::XPRO_COAP_LADDER_MAX.as_secs() + 5);
/// Between a teardown command and the next.
const TEARDOWN_SETTLE: Duration = Duration::from_millis(300);
/// The longest the teardown waits for the answer to `1003 DisconnectDevice`
/// (the protocol also wants about a second between `10003` and `POPOPO`).
/// The wait after `EndSession` before `DisconnectDevice`: the protocol wants
/// about a second (or the unit's `9042 SessionEnded`) so the unit does not
/// stick in-session.
const END_SESSION_SETTLE: Duration = Duration::from_millis(1000);
/// `APIEvent::SessionEnded`.
const SESSION_ENDED_EVENT: u64 = 9042;
const DISCONNECT_DEVICE_WAIT: Duration = Duration::from_millis(1000);
/// The first-answer gate: when not one frame of any kind has arrived from the
/// unit this long after the conversation started, the attempt ends with a
/// conclusive reason instead of running on. A unit that is answering at all
/// answers the sentinel or the first command within seconds; the ZMTP
/// keep-alives do not count, so a unit whose stack is alive but whose API is
/// silent cannot hold the attempt open forever (the 2026-12-20 tester log ran
/// 501 s on a unit that answered nothing). The offline tests shorten it.
const FIRST_ANSWER_LIMIT: Duration = Duration::from_secs(120);
/// The same gate for a DEALER reopened after the CoAP exchange: the unit
/// answered on the first one, so a reopened socket that stays silent this
/// long is dead (the 2026-12-21 log: not even the sentinel was answered,
/// and the attempt idled on 15 s authentication timeouts until the user gave
/// up). The attempt ends and the reconnect starts a fresh connection, on
/// which the unit already holds the uploaded licence.
const REOPEN_ANSWER_LIMIT: Duration = Duration::from_secs(20);
/// How long the teardown waits for what the unit already sent, so the close
/// that follows has nothing unread in it.
const DRAIN_CAP: Duration = Duration::from_millis(500);
/// The bound on the best-effort teardown when an attempt ends as lost
/// (refused authentication, a silent reopened DEALER): two commands with
/// their settle time, the sentinel and the drain fit well inside it, and a
/// dead socket can never hold the attempt open.
const LOST_TEARDOWN_LIMIT: Duration = Duration::from_secs(3);
/// The bound on releasing the old host session (`POPOPO`, then a short
/// drain) before the CoAP exchange: a dead socket must not hold the
/// re-provisioning up.
const RELEASE_LIMIT: Duration = Duration::from_secs(2);
/// The pause between the CoAP exchange (which already ends with its own 1 s
/// settle) and the fresh DEALER, so the unit's RDC server has taken the new
/// keys before the seed is fetched again.
const REOPEN_SETTLE: Duration = Duration::from_secs(1);

/// The steps of a LAN attempt, in order. The Wi-Fi join steps come before
/// them and are planned by the caller, when there are any. The CoAP exchange
/// comes before the authentication, and the authentication before the
/// session setup: the unit takes the keys first, and the setup is done when
/// the unit is armed.
const PLAN: [&str; 10] = [
    "port probe",
    "CurveZMQ server seed",
    "CurveZMQ handshake",
    "PIPIPI_DR sentinel",
    "device identity",
    "link profile",
    "CoAP exchange",
    "authentication",
    "session setup",
    "teardown",
];

/// The ports of one connection. Fixed in production (`:32501`, `:64646`
/// and `:64660`); the offline tests point them at loopback mocks.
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
    /// Whether the re-provisioning (CoAP exchange + fresh DEALER) may run
    /// after an authentication refusal. Production leaves it on; the offline
    /// tests turn it on only when they serve a loopback CoAP mock.
    pub provision: bool,
    /// The CoAP `/cert` + `/dh` port ([`bootstrap::COAP_PORT`] in production).
    pub coap: u16,
    /// The pause between the CoAP exchange and the fresh DEALER
    /// ([`REOPEN_SETTLE`]); the offline tests shorten it.
    pub reopen_settle: Duration,
}

impl Default for LanPorts {
    fn default() -> Self {
        Self {
            rdc: RDC_PORT,
            seed: SEED_PORT,
            files_data: crate::launch_monitor::mlm::file_transfer::FILE_TRANSFER_PORT,
            files_seed: crate::launch_monitor::mlm::file_transfer::FILE_TRANSFER_SEED_PORT,
            probe_ports: true,
            first_answer_limit: FIRST_ANSWER_LIMIT,
            provision: true,
            coap: bootstrap::COAP_PORT,
            reopen_settle: REOPEN_SETTLE,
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
    /// The cloud profile's keys, encrypted under the static comm key.
    ProfileKeysStatic,
    /// The cloud profile's keys as plain JSON (`IsEncrypted: false`).
    ProfileKeysPlaintext,
    /// The factory null licence's keys, encrypted under the licence's own
    /// comm key, with the vendor's UTC timestamp.
    NullKeys,
    /// The factory null licence's keys as plain JSON (`IsEncrypted: false`),
    /// the fallback for firmware that wants the unencrypted form.
    NullKeysPlaintext,
}

impl AuthVariant {
    pub fn label(self) -> &'static str {
        match self {
            Self::ProfileKeys => "the cloud profile's keys",
            Self::ProfileKeysStatic => "the cloud profile's keys under the static key",
            Self::ProfileKeysPlaintext => "the cloud profile's keys, unencrypted",
            Self::NullKeys => "the factory null licence's keys",
            Self::NullKeysPlaintext => "the factory null licence's keys, unencrypted",
        }
    }

    /// Whether this is one of the cloud profile's forms.
    fn is_profile_form(self) -> bool {
        matches!(
            self,
            Self::ProfileKeys | Self::ProfileKeysStatic | Self::ProfileKeysPlaintext
        )
    }

    /// The comm-key source this form talks under, for the log only.
    pub fn key_label(self) -> &'static str {
        match self {
            Self::ProfileKeys | Self::ProfileKeysPlaintext => "profile",
            Self::ProfileKeysStatic => "static",
            Self::NullKeys | Self::NullKeysPlaintext => "factory-null",
        }
    }

    /// The key source and body form, for the log only.
    pub fn form_label(self) -> &'static str {
        match self {
            Self::ProfileKeys => "profile, encrypted",
            Self::ProfileKeysStatic => "profile, encrypted (static key)",
            Self::ProfileKeysPlaintext => "profile, plaintext",
            Self::NullKeys => "factory-null, encrypted",
            Self::NullKeysPlaintext => "factory-null, plaintext",
        }
    }
}

/// One prepared authentication command: the wire data and what it means.
/// Shared by the LAN walk and the Bluetooth walk (`monitor.rs` builds the
/// Bluetooth one from [`auth_commands`], the same list).
#[derive(Clone)]
pub(crate) struct AuthCommand {
    pub(crate) variant: AuthVariant,
    pub(crate) data: Value,
    /// The partner id this form authenticates as (the servicing-only guard
    /// reads it; it is an id, not key material).
    pub(crate) partner_id: String,
    /// The comm key the session talks under once this form is accepted.
    pub(crate) key: [u8; 32],
}

/// The unit's own `Message` text for a refusal line, or nothing when empty.
/// The trace scrubs every line; the unit never puts key material in it.
fn refusal_suffix(message: Option<&str>) -> String {
    message
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| format!(", unit says: {m}"))
        .unwrap_or_default()
}

/// The factory-null licence's partner id: the zero UUID.
const ZERO_PARTNER_ID: &str = "00000000-0000-0000-0000-000000000000";

/// The partner id the unit is told on the LAN (`4029`): the licence's, the
/// zero UUID for the factory null — not the static Bluetooth partner id
/// (the TCP connect sets the partner id and the time itself).
///
/// With a cloud profile `4029` carries the static id, exactly as on the
/// working MLM2PRO path (`rdc_zmq`). The cloud mints the session keys for
/// `bootstrap::peer_id()`, so the profile's `10001` body and the CoAP
/// `/cert` + `/dh` carry that id, not the static one.
fn lan_partner_id(profile: Option<&LinkProfile>) -> Option<String> {
    if profile.is_some() {
        return bootstrap::static_peer_id().ok();
    }
    ids::factory_null_licence().ok().map(|l| l.partner_id)
}

/// The comm key of a TCP conversation before an authentication form is
/// accepted: the licence's, or the static key when it does not decode.
fn licence_comm_key() -> [u8; 32] {
    ids::factory_null_licence()
        .ok()
        .and_then(|l| protocol::decode_comm_key(&l.comm_key).ok())
        .or_else(|| ids::static_comm_key().ok())
        .unwrap_or([0u8; 32])
}

/// What to do with a post-login command the unit refused with code 2 or 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostLoginRecovery {
    /// Not a recovery case (`10001` itself, or another code).
    NotApplicable,
    /// Re-provision and re-authenticate, once per session.
    Reactivate,
    /// The one-shot guard was already spent.
    AlreadyTried,
    /// Code 3 on the factory-null (zero UUID) partner: the unit only
    /// accepts servicing commands for it; reactivating cannot help.
    ServicingOnly,
}

/// The `{2, 3}` recovery rule (it never applies to `APIAuthenticate`
/// itself): post-login commands only, never
/// `10001`; the servicing-only guard first, then the one-shot epoch guard.
fn post_login_recovery(
    command: Command,
    code: i32,
    last_auth_partner_id: Option<&str>,
    already_recovered: bool,
) -> PostLoginRecovery {
    if command == Command::ApiAuthenticate || !matches!(code, 2 | 3) {
        return PostLoginRecovery::NotApplicable;
    }
    let factory_null =
        last_auth_partner_id.is_some_and(|p| p.trim().eq_ignore_ascii_case(ZERO_PARTNER_ID));
    if code == 3 && factory_null {
        return PostLoginRecovery::ServicingOnly;
    }
    if already_recovered {
        PostLoginRecovery::AlreadyTried
    } else {
        PostLoginRecovery::Reactivate
    }
}

/// Whether something listens on `addr`: a refusal counts as an answer (the
/// port is reached), only a timeout means nothing answered.
async fn port_listening(addr: SocketAddr) -> bool {
    match tokio::time::timeout(PROBE_TIMEOUT, tokio::net::TcpStream::connect(addr)).await {
        Ok(Ok(_)) => true,
        Ok(Err(e)) => matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::HostUnreachable
        ),
        Err(_) => false,
    }
}

/// Whether the first-answer gate opens: not one frame of any kind has
/// arrived from the unit for longer than the limit.
fn first_answer_gate_opened(frames_seen: usize, waited: Duration, limit: Duration) -> bool {
    frames_seen == 0 && waited > limit
}

/// The first-answer limit of the DEALER now open: the configured one for the
/// first socket, at most [`REOPEN_ANSWER_LIMIT`] for one reopened after the
/// CoAP exchange.
fn answer_limit(reopened: bool, first_answer_limit: Duration) -> Duration {
    if reopened {
        first_answer_limit.min(REOPEN_ANSWER_LIMIT)
    } else {
        first_answer_limit
    }
}

/// The conclusive line for a reopened DEALER that answers nothing.
fn silent_reopen_line(waited: Duration) -> String {
    format!(
        "the unit answered nothing on the DEALER reopened after the CoAP exchange in {} s; \
         ending the attempt so the reconnect opens a fresh connection",
        waited.as_secs()
    )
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
    /// `None` only after a failed reopen: the old socket is closed first.
    pub dealer: Option<CurveDealer>,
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
    /// Whether the CoAP exchange went through in this attempt: the unit is
    /// already (or partly) provisioned, so a code 2/3 refusal replays the
    /// provisioning once instead of walking the key forms.
    coap_exchanged: bool,
    /// The one-shot provisioning replay already ran.
    provision_replayed: bool,
    /// Suppress CoAP re-provisioning for this connection (e.g. right after an
    /// unexpected link loss, so a drop never resets the unit's RDC server).
    suppress_reprovision: bool,
    /// The CoAP exchange took the current profile's keys in this attempt.
    exchange_uploaded: bool,
    /// `--reprovision`, read once when the connection opened.
    reprovision_mode: super::reprovision::ReprovisionMode,
    /// A fetch-only retry with the cloud's fresh profile is in flight: its
    /// outcome decides the line the trace gets and whether the profile is
    /// saved.
    fetch_only_pending: bool,
    /// The cloud, faked (tests only).
    #[cfg(test)]
    fetch_override: Option<FetchOverride>,
    /// The one-shot `{2, 3}` recovery for post-login commands already ran
    /// in this session.
    post_login_recovered: bool,
    /// The partner id of the authentication form last sent (the
    /// servicing-only guard).
    last_auth_partner_id: Option<String>,
    /// The authentication step, open until the unit answers or the attempt
    /// ends; dropping it without a result would mark it NOT REACHED.
    auth_step: Option<super::trace::StepGuard>,
    /// The session setup step: open once the unit has taken the
    /// authentication (or from the start when there is none), done when the
    /// unit is armed, failed when the attempt ends before that.
    session_step: Option<super::trace::StepGuard>,
    pub serial: Option<String>,
    pub profile: Option<LinkProfile>,
    /// The profile came from the saved cache (not freshly minted): code 4
    /// refreshes it from the partner service once.
    profile_cached: bool,
    /// Application frames received since the connect began, the sentinel's
    /// announcement included: any one of them proves the unit's API speaks.
    frames_seen: usize,
    /// When the last batch of frames left `dealer.recv()` (shot-timing stamps).
    recv_at: Instant,
    /// Frames received on the DEALER now open; a reopen starts it at 0.
    frames_on_dealer: usize,
    /// When the DEALER now open was opened (reopened), for its first-answer
    /// gate; `None` until the run starts.
    dealer_opened_at: Option<Instant>,
    /// The DEALER now open was reopened after the CoAP exchange.
    dealer_reopened: bool,
    /// Commands sent to the unit, the connect's own `GetDeviceInfo` included.
    commands_sent: usize,
    /// The conclusive silence line was logged once per attempt.
    no_answer_noted: bool,
}

impl Drop for LanConnection {
    fn drop(&mut self) {
        if let Some(mut guard) = self.auth_step.take() {
            guard.fail_if_open("the attempt ended before the unit answered the authentication");
        }
    }
}

/// Connect the LAN data plane, step by step, each step traced.
///
/// `serial` is the unit's if it is already known (from the Bluetooth name in
/// Wi-Fi mode); `cached` gives its link profile from `Settings.json`, if
/// any, for the serial known once the device identity step ran (over USB the
/// serial only arrives there).
pub async fn connect(
    ip: &str,
    serial: Option<&str>,
    cached: impl FnOnce(Option<&str>) -> Option<LinkProfile>,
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
        let seed_open = port_listening(SocketAddr::new(addr.ip(), ports.seed)).await;
        let rdc_open = port_listening(addr).await;
        let files_open = port_listening(SocketAddr::new(addr.ip(), ports.files_data)).await;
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

    // Step 2: the CurveZMQ server key, fetched over a plain socket; only
    // the 41-byte key stride is read;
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
    let exchange = tokio::time::timeout(
        PROFILE_TIMEOUT,
        bootstrap::fetch_server_seed_v3(ip, ports.seed),
    )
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
                if let Ok(envelope) = protocol::decode_with(&frame, &licence_comm_key()) {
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
    let mut profile = cached(serial.as_deref()).filter(|p| p.is_complete());
    let profile_cached = profile.is_some();
    if profile.is_none() {
        if let Some(serial) = serial.clone() {
            match tokio::time::timeout(PROFILE_TIMEOUT, bootstrap::fetch_link_profile(&serial))
                .await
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

    // Step 7: the CoAP exchange is NOT run first. A unit that already holds
    // its licence answers `10001` on the first live connection, and the
    // exchange (plus the reopened DEALER) resets its RDC server. The
    // exchange runs only after a refusal (codes 2/3/4/14) or silence on
    // `10001`: see `replay_owed` and `reprovision`.
    let step = trace.step("CoAP exchange");
    step.skip_with("deferred until the first authentication is refused");
    let coap_exchanged = false;

    // Step 8: the authentication, after the session's own handshake and
    // ahead of its setup. `SetDeviceTime` (6000) must run before V3
    // `APIAuthenticate`, because the encrypted payload embeds the
    // UTC `TS` — the unit's clock must already be set — so the first form is
    // queued behind the prejoin handshake (and CheckBattery), not in front
    // of it. Only the first variant is queued; a refusal puts the next one
    // back at the front, the clock now synced.
    // On the LAN `4029` carries the licence's partner id (the zero UUID of
    // the factory null), not the static Bluetooth one.
    let peer_id = lan_partner_id(profile.as_ref()).or_else(|| {
        protocol::peer_id()
            .inspect_err(|e| trace.note(&format!("no partner id - {e:#}")))
            .ok()
    });
    let mut session = Session::new(desired, peer_id);
    session.set_query_sleep(protocol::sleep_query_enabled());
    // After the CoAP exchange the unit may ignore 6000 for the full 10 s
    // while it answers 10001 within milliseconds: do not wait that long.
    session.set_clock_wait(LAN_CLOCK_WAIT);
    let auth = auth_commands(profile.as_ref());
    let first_label = auth
        .first()
        .map_or("factory-null", |a| a.variant.key_label());
    session.set_comm_key(
        auth.first().map_or_else(licence_comm_key, |a| a.key),
        first_label,
    );
    session.set_external_auth_walk(true);
    trace.log(LogLevel::Info, &format!("comm key: {first_label}"));
    if let Some(first) = auth.first() {
        session.append_handshake(vec![(Command::ApiAuthenticate, first.data.clone())]);
    }
    // The manual GetDeviceInfo above took command number 1, when it was sent.
    if device_info_queried {
        session.resume_numbering_at(2);
    }
    let auth_in_flight = auth.first().map(|a| a.variant);
    let last_auth_partner_id = auth.first().map(|a| a.partner_id.clone());
    // Step 9: the session setup is done when the unit is armed, which
    // happens after the authentication; with no authentication to do, it
    // starts here.
    let (auth_step, session_step) = if auth.is_empty() {
        let guard = trace.step("authentication");
        guard.skip_with("no key material to authenticate with");
        (None, Some(trace.step("session setup")))
    } else {
        trace.note(&format!(
            "{} authentication form(s) prepared; {} goes first, the rest on a refusal",
            auth.len(),
            auth.first().map(|a| a.variant.label()).unwrap_or("?")
        ));
        (Some(trace.step("authentication")), None)
    };
    let connection = LanConnection {
        dealer: Some(dealer),
        session,
        ip: ip.to_string(),
        ports,
        early_frames,
        auth,
        auth_in_flight,
        auth_tried: 0,
        coap_exchanged,
        provision_replayed: false,
        suppress_reprovision: false,
        exchange_uploaded: false,
        reprovision_mode: super::reprovision::mode(),
        fetch_only_pending: false,
        #[cfg(test)]
        fetch_override: None,
        post_login_recovered: false,
        last_auth_partner_id,
        auth_step,
        session_step,
        serial,
        profile,
        profile_cached,
        frames_seen: 0,
        recv_at: Instant::now(),
        frames_on_dealer: 0,
        dealer_opened_at: None,
        dealer_reopened: false,
        // The connect's own GetDeviceInfo counts as a command sent.
        commands_sent: usize::from(device_info_queried),
        no_answer_noted: false,
    };
    Ok(connection)
}

/// The authentication commands, likeliest first: the cloud profile's keys
/// (under the static comm key, then the profile's, then plain JSON), then
/// the factory null licence — encrypted under its own comm key with the
/// vendor's UTC timestamp, then the same keys in the plaintext form some
/// firmware expects.
///
/// One list for both transports: the LAN walk and the Bluetooth walk
/// (`monitor.rs`) build theirs from it, so the two cannot drift apart.
pub(crate) fn auth_commands(profile: Option<&LinkProfile>) -> Vec<AuthCommand> {
    let mut commands = Vec::new();
    if let Some(profile) = profile.filter(|p| p.is_complete()) {
        // The cloud mints SessionKey/SessionSecret for `peer_id()`, so `10001`
        // must carry that same id (as on the working MLM2PRO path).
        let peer = bootstrap::peer_id().unwrap_or_default();
        if let Some(key) = decode_key(&profile.comm_seed).or(ids::static_comm_key().ok()) {
            // The keys under the static comm key go first: on FW 6.0.9 (V3)
            // an activated unit took this form at once (code 0, one round
            // trip), while the same keys under the profile's comm key drew
            // code 14. The profile-key form and the plain JSON one (like
            // `rdc_zmq`) stay behind it as fallbacks, all on this DEALER
            // before any CoAP reset.
            if let Ok(static_key) = ids::static_comm_key() {
                commands.push(AuthCommand {
                    variant: AuthVariant::ProfileKeysStatic,
                    data: protocol::auth_body_encrypted(
                        &peer,
                        &profile.session_seed_a,
                        &profile.session_seed_b,
                        &static_key,
                    )
                    .expect("the key and offset are valid"),
                    partner_id: peer.clone(),
                    key: static_key,
                });
            }
            commands.push(AuthCommand {
                variant: AuthVariant::ProfileKeys,
                data: protocol::auth_body_encrypted(
                    &peer,
                    &profile.session_seed_a,
                    &profile.session_seed_b,
                    &key,
                )
                .expect("the key and offset are valid"),
                partner_id: peer.clone(),
                key,
            });
            commands.push(AuthCommand {
                variant: AuthVariant::ProfileKeysPlaintext,
                data: json!({
                    "PartnerId": peer,
                    "ApiKey": profile.session_seed_a,
                    "SecretKey": profile.session_seed_b,
                }),
                partner_id: peer.clone(),
                key,
            });
        }
    }
    // The factory null licence: the keys every unit accepts for first setup,
    // encrypted under the licence's own comm key — and, for the firmware that
    // wants the unencrypted form, the same keys as plain JSON.
    if let Ok(licence) = ids::factory_null_licence() {
        if let Some(key) = decode_key(&licence.comm_key) {
            commands.push(AuthCommand {
                variant: AuthVariant::NullKeys,
                data: protocol::auth_body_encrypted(
                    &licence.partner_id,
                    &licence.api_key,
                    &licence.secret_key,
                    &key,
                )
                .expect("the key and offset are valid"),
                partner_id: licence.partner_id.clone(),
                key,
            });
        }
        commands.push(AuthCommand {
            variant: AuthVariant::NullKeysPlaintext,
            data: json!({
                "PartnerId": licence.partner_id,
                "ApiKey": licence.api_key,
                "SecretKey": licence.secret_key,
            }),
            partner_id: licence.partner_id.clone(),
            key: licence_comm_key(),
        });
    }
    commands
}

/// The exchange blob to upload before the authentication: the link
/// profile's, or the factory null licence's DH data when there is no profile
/// (or none carrying a blob). `None` when there is nothing to upload.
fn exchange_material(profile: Option<&LinkProfile>) -> Option<ExchangeMaterial> {
    if let Some(profile) = profile {
        if !profile.exchange_blob.is_empty() && !profile.comm_seed.is_empty() {
            return Some(ExchangeMaterial {
                comm_seed: profile.comm_seed.clone(),
                exchange_blob: profile.exchange_blob.clone(),
                peer_id: bootstrap::peer_id().unwrap_or_default(),
                source: "profile",
            });
        }
    }
    // The factory null licence always carries its DH data.
    match ids::factory_null_licence() {
        Ok(licence) if !licence.dh_data.is_empty() => Some(ExchangeMaterial {
            comm_seed: licence.comm_key.clone(),
            exchange_blob: licence.dh_data.clone(),
            peer_id: licence.partner_id.clone(),
            source: "factory-null",
        }),
        _ => None,
    }
}

/// One CoAP exchange's three values.
struct ExchangeMaterial {
    comm_seed: String,
    exchange_blob: String,
    peer_id: String,
    /// `profile` or `factory-null`: the log label, never a value.
    source: &'static str,
}

/// Whether the one-shot provisioning (CoAP exchange + reopened DEALER +
/// `6000 → 4029 → 10001`) is owed after an authentication failure. The
/// first `10001` goes out on the first live connection without any CoAP (a
/// unit that already holds its licence answers at once, and the exchange
/// resets its RDC server); a refusal with code 2, 3, 4 or 14, or no answer,
/// then runs the provisioning once before the key forms are walked.
/// A fake cloud for the offline tests: the serial in, a profile or an error
/// out.
#[cfg(test)]
pub type FetchOverride = Arc<dyn Fn(&str) -> Result<LinkProfile, String> + Send + Sync>;

/// Why a re-provision is not run, when it is not.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ReprovisionBlock {
    /// Right after a link loss (reconnect hardening).
    AfterLinkLoss,
    /// `--reprovision never`.
    Never,
    /// `--reprovision fetch-only`, on a path that has no fetch-only form
    /// (the recovery after a refused command, which could only run CoAP).
    FetchOnlyHasNoRetryHere,
}

impl ReprovisionBlock {
    /// What the trace says the refusal led to.
    fn explain(self) -> &'static str {
        match self {
            Self::AfterLinkLoss => "CoAP re-provision is suppressed right after a link loss",
            Self::Never => "re-provision skipped (never)",
            Self::FetchOnlyHasNoRetryHere => {
                "re-provision skipped (fetch-only: no CoAP, and no cloud retry for a refused command)"
            }
        }
    }

    /// The reason the attempt ends with.
    fn reason(self, refusal: &str) -> String {
        match self {
            Self::AfterLinkLoss => format!(
                "skipping CoAP re-provision right after a link loss ({refusal}); ending this attempt to let reconnect back-off retry"
            ),
            other => format!("{} ({refusal})", other.explain()),
        }
    }
}

/// What each field of a fetched profile did against the cached one, as
/// `same` or `different` per field, never a value.
fn compare_profiles(cached: Option<&LinkProfile>, fetched: &LinkProfile) -> String {
    let Some(cached) = cached else {
        return "no cached profile to compare with".to_string();
    };
    let word = |same: bool| if same { "same" } else { "different" };
    format!(
        "cloud keys against the cached ones: commKey {}, dhData {}, session key {}, session secret {}",
        word(cached.comm_seed == fetched.comm_seed),
        word(cached.exchange_blob == fetched.exchange_blob),
        word(cached.session_seed_a == fetched.session_seed_a),
        word(cached.session_seed_b == fetched.session_seed_b),
    )
}

/// Whether the one-shot provisioning (CoAP exchange + reopened DEALER +
/// `6000 → 4029 → 10001`) is owed after an authentication failure. The
/// first `10001` goes out on the first live connection without any CoAP (a
/// unit that already holds its licence answers at once, and the exchange
/// resets its RDC server); a refusal with code 2, 3, 4 or 14, or no answer,
/// then runs the provisioning once before the key forms are walked.
fn replay_owed(code: i32, can_provision: bool, provision_replayed: bool) -> bool {
    matches!(code, 2 | 3 | 4 | 14 | AUTH_TIMED_OUT) && can_provision && !provision_replayed
}

/// The profile to save once the unit accepted a login made with it: the
/// keys that logged in (never an unproven set), marked as sent when the CoAP
/// exchange took them in this attempt, and carrying the address it logged in
/// on.
fn proven_profile(profile: Option<&LinkProfile>, uploaded: bool, ip: &str) -> Option<LinkProfile> {
    let mut profile = profile.filter(|p| p.is_complete())?.clone();
    profile.coap_sent |= uploaded;
    // The saved address is the Wi-Fi fallback for the next join: never the
    // cable's peer (192.168.36.0/24), however this link got here.
    if let Ok(addr) = ip.parse::<std::net::Ipv4Addr>() {
        if !ids::on_usb_subnet(addr) {
            profile.last_known_ip = ip.to_string();
        }
    }
    Some(profile)
}

/// The code standing for "`10001` got no answer" in the refusal logic.
const AUTH_TIMED_OUT: i32 = -1;

/// The order of the re-provisioning. FW 6.0.9 goes silent on a reopened
/// DEALER when the CoAP upload arrives while the old host session is still
/// open, and a `POPOPO` sent only after that silence comes too late (the
/// unit stays in code 11, "A host is connected", until it is restarted). So
/// the old session is released first, while the RDC server still listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReprovisionStep {
    /// `POPOPO` on the old DEALER, then its socket is closed.
    ReleaseOldSession,
    /// CoAP `:5683` `/cert` + `/dh`.
    UploadExchange,
    /// The settle pause ([`LanPorts::reopen_settle`]).
    Settle,
    /// A fresh server seed, CURVE handshake and `PIPIPI_DR`.
    OpenFreshDealer,
}

/// The steps in the order they run.
const REPROVISION_ORDER: [ReprovisionStep; 4] = [
    ReprovisionStep::ReleaseOldSession,
    ReprovisionStep::UploadExchange,
    ReprovisionStep::Settle,
    ReprovisionStep::OpenFreshDealer,
];

/// Open a fresh DEALER after the CoAP exchange: the upload resets the unit's
/// ZMQ state, so the server seed is fetched again and a new CURVE connection
/// with its sentinel takes the place of the released one. Returns the new
/// dealer and the frames that arrive before the first command.
async fn open_fresh_dealer(ip: &str, ports: &LanPorts) -> Result<(CurveDealer, Vec<Vec<u8>>)> {
    let addr: SocketAddr = format!("{ip}:{}", ports.rdc)
        .parse()
        .with_context(|| format!("the unit address {ip} is not usable"))?;
    let exchange = tokio::time::timeout(
        PROFILE_TIMEOUT,
        bootstrap::fetch_server_seed_v3(ip, ports.seed),
    )
    .await
    .context("the seed probe timed out")?
    .context("the unit did not hand out a CurveZMQ server key")?;
    let mut dealer = CurveDealer::connect(addr, &exchange.seed, HANDSHAKE_TIMEOUT)
        .await
        .with_context(|| "the CURVE handshake failed".to_string())?;
    dealer
        .send(&[SENTINEL_CONNECT])
        .await
        .context("sending the PIPIPI_DR sentinel failed")?;
    let mut early_frames = Vec::new();
    match tokio::time::timeout(ANNOUNCE_WAIT, dealer.recv()).await {
        Ok(Ok(frames)) => early_frames.extend(frames),
        Ok(Err(e)) => return Err(anyhow!("{e}")),
        Err(_) => {}
    }
    Ok((dealer, early_frames))
}

fn decode_key(b64: &str) -> Option<[u8; 32]> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    bytes.try_into().ok()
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
    Frames(std::result::Result<Vec<Vec<u8>>, crate::launch_monitor::mlm::curvezmq::CurveError>),
    Command(Option<super::link::LinkCommand>),
    Tick,
}

impl LanConnection {
    /// Why the re-provisioning must not run now, if so.
    fn reprovision_block(&self) -> Option<ReprovisionBlock> {
        use super::reprovision::ReprovisionMode;
        if self.reprovision_mode == ReprovisionMode::Never {
            Some(ReprovisionBlock::Never)
        } else if self.suppress_reprovision {
            Some(ReprovisionBlock::AfterLinkLoss)
        } else {
            None
        }
    }

    /// The mode on this connection only (the global is process-wide), and
    /// the fake cloud.
    #[cfg(test)]
    pub fn set_reprovision_for_test(
        &mut self,
        mode: super::reprovision::ReprovisionMode,
        cloud: Option<FetchOverride>,
    ) {
        self.reprovision_mode = mode;
        self.fetch_override = cloud;
    }

    /// The cloud profile of `serial`, bounded; the fake one under test.
    async fn fetch_profile(&self, serial: &str) -> Result<LinkProfile, String> {
        #[cfg(test)]
        if let Some(cloud) = &self.fetch_override {
            return cloud(serial);
        }
        match tokio::time::timeout(PROFILE_TIMEOUT, bootstrap::fetch_link_profile(serial)).await {
            Ok(Ok(p)) => Ok(p),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("the partner service timed out".to_string()),
        }
    }

    /// `--reprovision fetch-only`, after every cached form was refused: fetch
    /// the cloud's current profile, say per field whether it differs from the
    /// cached one, and authenticate again with it. Never CoAP `/cert`, `/dh`;
    /// the open DEALER stays. `None` when it cannot even try: the attempt then
    /// ends cleanly.
    async fn fetch_only_retry(
        &mut self,
        code: i32,
        variant: Option<AuthVariant>,
        trace: &TraceLog,
    ) -> Option<()> {
        trace.error(
            "authentication",
            &format!(
                "the unit refused {} with code {code} ({}); fetch-only: asking the cloud for the current keys, no CoAP",
                variant.map(|v| v.label()).unwrap_or("?"),
                protocol::error_text(code)
            ),
            Some(code),
            "fetching the cloud's keys and authenticating again",
        );
        let serial = self.serial.clone()?;
        match self.fetch_profile(&serial).await {
            Ok(fresh) if fresh.is_complete() => {
                trace.note(&format!(
                    "fetch-only: {}",
                    compare_profiles(self.profile.as_ref(), &fresh)
                ));
                self.profile = Some(fresh);
                self.profile_cached = false;
                self.fetch_only_pending = true;
                self.queue_reauthentication(trace);
                Some(())
            }
            Ok(_) => {
                trace.note("fetch-only: the cloud returned an incomplete profile");
                None
            }
            Err(e) => {
                trace.note(&format!("fetch-only: the cloud fetch failed ({e})"));
                None
            }
        }
    }
    /// Apply reconnect-hardening context to this connection before running it.
    ///
    /// - `suppress_reprovision`: skip CoAP `/cert` + `/dh` replay after a
    ///   recent link loss and end the attempt so back-off can retry.
    /// - `end_stale_session`: send `EndSession` (10003) once after auth and
    ///   before `10008` when the previous connection was lost in session.
    pub fn set_reconnect_context(&mut self, suppress_reprovision: bool, end_stale_session: bool) {
        self.suppress_reprovision = suppress_reprovision;
        self.session.set_end_stale_session(end_stale_session);
    }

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
        let (label, iface) = shared.link_health_context();
        let mut health = LinkHealth::new(label, iface, Instant::now());
        let end = self.run_inner(commands, shared, &trace, &mut health).await;
        if let Some(dealer) = self.dealer.as_mut() {
            health.on_ping_samples(dealer.take_ping_samples());
        }
        shared.set_health_summary(health.summary(Instant::now()));
        self.end_session_step();
        end
    }

    async fn run_inner(
        &mut self,
        mut commands: mpsc::UnboundedReceiver<super::link::LinkCommand>,
        shared: &Arc<Shared>,
        trace: &TraceLog,
        health: &mut LinkHealth,
    ) -> RunEnd {
        shared.lan_session_changed(&self.session, self.signed_in());
        let opened_at = Instant::now();
        self.dealer_opened_at = Some(opened_at);
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_ping = Instant::now();
        let mut sent_at: std::collections::HashMap<u32, Instant> = std::collections::HashMap::new();
        loop {
            // Frames that arrived before the session existed, or on a DEALER
            // reopened during re-provisioning: logged like any inbound frame,
            // then fed to the session.
            let mut early = std::mem::take(&mut self.early_frames);
            while !early.is_empty() {
                let frame = early.remove(0);
                let note = self.trace_inbound(&frame, trace, &mut sent_at);
                note.record(health);
                if let Flow::Stop(end) = self.feed(frame, shared, trace).await {
                    return end;
                }
            }
            let Some(dealer) = self.dealer.as_mut() else {
                return RunEnd::Lost("the DEALER could not be reopened".into());
            };
            let event = tokio::select! {
                biased;
                received = dealer.recv() => Event::Frames(received),
                command = commands.recv() => Event::Command(command),
                _ = ticker.tick() => Event::Tick,
            };
            match event {
                Event::Frames(Ok(frames)) => {
                    let recv_at = Instant::now();
                    health.on_frames(frames.len(), recv_at);
                    for frame in frames {
                        self.recv_at = recv_at;
                        let note = self.trace_inbound(&frame, trace, &mut sent_at);
                        note.record(health);
                        if let Flow::Stop(end) = self.feed(frame, shared, trace).await {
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
                Event::Command(Some(super::link::LinkCommand::Camera { start, camera_id })) => {
                    self.session.request_camera(start, camera_id);
                }
                Event::Command(Some(super::link::LinkCommand::BallViewCamera { start })) => {
                    self.session.request_ball_view_camera(start);
                }
                Event::Command(None) => {
                    self.teardown(trace).await;
                    return RunEnd::Stopped;
                }
                Event::Tick => {
                    let now = Instant::now();
                    if let Some(dealer) = self.dealer.as_mut() {
                        health.on_ping_samples(dealer.take_ping_samples());
                    }
                    if health.window_due(now) {
                        // Strings and sysfs reads only when Debug is on.
                        let debug = shared.ctx.logger.is_enabled(LogLevel::Debug);
                        let net = if debug {
                            health.iface().and_then(NetCounters::read)
                        } else {
                            None
                        };
                        if let Some(line) = health.close_window(now, net, debug) {
                            trace.log(LogLevel::Debug, &line);
                        }
                    }
                    if now.duration_since(last_ping) >= PING_INTERVAL {
                        last_ping = now;
                        if let Some(dealer) = self.dealer.as_mut() {
                            if let Err(e) = dealer.ping().await {
                                trace.repeat("keep-alive failed", "");
                                trace.note(&format!("the keep-alive failed: {e}"));
                            }
                        }
                    }
                    if self
                        .dealer
                        .as_ref()
                        .is_some_and(|d| d.silent_for() > SILENCE_LIMIT)
                    {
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
                    // The same gate for a DEALER reopened after the CoAP
                    // exchange: the frames of the first socket do not keep
                    // a dead second one open.
                    let dealer_waited = self
                        .dealer_opened_at
                        .map_or(Duration::ZERO, |at| at.elapsed());
                    if self.dealer_reopened
                        && first_answer_gate_opened(
                            self.frames_on_dealer,
                            dealer_waited,
                            answer_limit(true, self.ports.first_answer_limit),
                        )
                    {
                        let line = silent_reopen_line(dealer_waited);
                        trace.timeout("any answer on the reopened DEALER", &line);
                        return self.lost_after_teardown(line, trace).await;
                    }
                    trace.repeat("link alive", "");
                    for output in self.session.tick(now) {
                        if let Flow::Stop(end) = self.handle_output(output, shared, trace).await {
                            return end;
                        }
                    }
                    self.note_armed();
                }
            }
            if let Some(message) = self.session.next_message(Instant::now()) {
                let seq = trace_outbound(&message, trace);
                let Some(dealer) = self.dealer.as_mut() else {
                    return RunEnd::Lost("the DEALER could not be reopened".into());
                };
                if let Err(e) = dealer.send(&[message.as_slice()]).await {
                    trace.error("send", &format!("{e}"), None, "counting the link lost");
                    return RunEnd::Lost(format!("the unit stopped answering: {e}"));
                }
                self.commands_sent += 1;
                sent_at.insert(seq, Instant::now());
            }
            // Like the Bluetooth link: the status line follows the session
            // (armed, Ball Detected / Ready); it only goes out on a change.
            // Until the unit took the authentication the link is still
            // connecting.
            shared.lan_session_changed(&self.session, self.signed_in());
        }
    }

    /// Feed one frame to the session and handle its outputs.
    async fn feed(&mut self, frame: Vec<u8>, shared: &Arc<Shared>, trace: &TraceLog) -> Flow {
        self.frames_seen += 1;
        self.frames_on_dealer += 1;
        let outputs = self.session.on_message(&frame, Instant::now());
        if shared.ctx.logger.is_enabled(LogLevel::Trace)
            && outputs.iter().any(|o| matches!(o, Output::Shot(..)))
        {
            // The frame that produced a shot: dealer.recv() to the end of
            // `on_message` (the session decoded it).
            shared.ctx.logger.trace(format!(
                "[shot-timing] stage=frame-decoded since_dealer_recv={:.3} ms",
                self.recv_at.elapsed().as_secs_f64() * 1000.0
            ));
        }
        for output in outputs {
            match self.handle_output(output, shared, trace).await {
                Flow::Continue => {}
                stop => return stop,
            }
        }
        self.note_armed();
        Flow::Continue
    }

    /// Whether the unit took the authentication (or none was needed): the
    /// authentication step is closed. Before that the banner says the link
    /// is still connecting.
    fn signed_in(&self) -> bool {
        self.auth_step.is_none()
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
    /// command and code, so the summary says what stopped it. With no ARM
    /// ever requested there was nothing to stop: the step ends as a plain
    /// note, not an error (the 2026-12-22 log called a clean idle
    /// connection a failure).
    fn end_session_step(&mut self) {
        if let Some(guard) = self.session_step.take() {
            match self.session.last_failed() {
                Some((command, code)) => guard.fail(format!(
                    "the unit never became armed; it refused {} with code {code} ({})",
                    command.name(),
                    protocol::error_text(code)
                )),
                // An ARM was asked for and never confirmed: still an error.
                None if self.session.wants_arm() => guard.fail("the unit never became armed"),
                None => guard.note("not armed: no ARM requested"),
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
    ) -> InboundNote {
        trace_inbound_frame(frame, trace, sent_at)
    }

    /// One session output: the auth retry and the provisioning replay live
    /// here, everything else goes to the driver.
    async fn handle_output(
        &mut self,
        output: Output,
        shared: &Arc<Shared>,
        trace: &TraceLog,
    ) -> Flow {
        match output {
            Output::AuthFinished(true, _, _) => {
                let variant = self.auth_in_flight.take();
                if let Some(guard) = self.auth_step.take() {
                    guard.ok_with(format!(
                        "worked with {}",
                        variant.map(|v| v.label()).unwrap_or("an unknown form")
                    ));
                }
                // The unit took the keys: the session talks under that
                // form's comm key from here on.
                if let Some(accepted) = self.auth.get(self.auth_tried) {
                    self.session
                        .set_comm_key(accepted.key, accepted.variant.key_label());
                    trace.log(
                        LogLevel::Info,
                        &format!(
                            "comm key: {} (authentication accepted)",
                            accepted.variant.key_label()
                        ),
                    );
                }
                if std::mem::take(&mut self.fetch_only_pending) {
                    trace
                        .note("logged in with the cloud's current keys; the unit was not re-keyed");
                }
                self.save_proven_profile(shared, trace);
                // The session setup runs on.
                self.open_session_step(trace);
                Flow::Continue
            }
            Output::NotSignedIn(command, code) => {
                self.post_login_refused(command, code, shared, trace).await
            }
            Output::AuthTimedOut => {
                // `10001` got no answer: the same road as a refusal, and
                // when every form (and the provisioning) is spent the
                // attempt ends instead of idling on heartbeats.
                Box::pin(self.handle_output(
                    Output::AuthFinished(false, AUTH_TIMED_OUT, None),
                    shared,
                    trace,
                ))
                .await
            }
            Output::AuthFinished(false, code, message) => {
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
                // The unit's own words with the refusal, for the trace. The
                // message is the unit's text; the trace scrubs it like every
                // line, and no key material is ever in it.
                let unit_message = message.clone().filter(|m| !m.trim().is_empty());
                if let Some(text) = message.filter(|m| !m.trim().is_empty()) {
                    trace.note(&format!(
                        "the authentication command result: code {code} ({}), the unit says: {text}",
                        protocol::error_text(code)
                    ));
                }
                // One-shot provisioning replay: the unit is already (or
                // partly) provisioned and still wants it - redo the exchange
                // and re-authenticate once, before walking the key forms.
                // ... but only once every profile form was refused on this
                // DEALER (static-key and plaintext forms come first).
                let more_profile_forms = self
                    .auth
                    .get(self.auth_tried + 1)
                    .is_some_and(|next| next.variant.is_profile_form());
                if !more_profile_forms
                    && replay_owed(code, self.ports.provision, self.provision_replayed)
                {
                    if let Some(block) = self.reprovision_block() {
                        let reason = block.reason(&format!(
                            "authentication code {code}, {}",
                            protocol::error_text(code)
                        ));
                        if let Some(mut guard) = self.auth_step.take() {
                            guard.fail_if_open(reason.clone());
                        }
                        trace.error(
                            "authentication",
                            &format!(
                                "the unit refused {} with code {code} ({}); {}",
                                variant.map(|v| v.label()).unwrap_or("?"),
                                protocol::error_text(code),
                                block.explain()
                            ),
                            Some(code),
                            "ending this attempt cleanly",
                        );
                        return Flow::Stop(self.lost_after_teardown(reason, trace).await);
                    }
                    self.provision_replayed = true;
                    if self.reprovision_mode == super::reprovision::ReprovisionMode::FetchOnly {
                        if self.fetch_only_retry(code, variant, trace).await.is_some() {
                            return Flow::Continue;
                        }
                        let reason =
                            "the cloud's keys could not be fetched; /dh skipped (fetch-only)"
                                .to_string();
                        if let Some(mut guard) = self.auth_step.take() {
                            guard.fail_if_open(reason.clone());
                        }
                        trace.error(
                            "authentication",
                            &reason,
                            Some(code),
                            "ending this attempt cleanly",
                        );
                        return Flow::Stop(self.lost_after_teardown(reason, trace).await);
                    }
                    self.coap_exchanged = true;
                    return self.replay_provisioning(code, variant, trace).await;
                }
                self.auth_tried += 1;
                let next = self.auth.get(self.auth_tried).cloned();
                let unit_text = refusal_suffix(unit_message.as_deref());
                let form = variant.map(|v| v.form_label()).unwrap_or("?");
                match next {
                    Some(next) => {
                        trace.error(
                            "authentication",
                            &format!(
                                "the unit refused {} [{form}] with code {code} ({}){unit_text}",
                                variant.map(|v| v.label()).unwrap_or("?"),
                                protocol::error_text(code)
                            ),
                            Some(code),
                            &format!("trying {}", next.variant.label()),
                        );
                        self.session
                            .push_handshake_front(Command::ApiAuthenticate, next.data.clone());
                        self.auth_in_flight = Some(next.variant);
                        self.last_auth_partner_id = Some(next.partner_id.clone());
                        Flow::Continue
                    }
                    None => {
                        if std::mem::take(&mut self.fetch_only_pending) {
                            trace.error(
                                "authentication",
                                "the cloud's keys were refused; /dh skipped (fetch-only)",
                                Some(code),
                                "ending this attempt cleanly",
                            );
                        }
                        if let Some(mut guard) = self.auth_step.take() {
                            guard.fail_if_open(format!(
                                "the unit refused authentication [{form}] (code {code}, {}) after {} attempt(s){unit_text}",
                                protocol::error_text(code),
                                self.auth_tried
                            ));
                        }
                        let reason = format!(
                            "the unit refused authentication [{form}] (code {code}, {}){unit_text}",
                            protocol::error_text(code)
                        );
                        Flow::Stop(self.lost_after_teardown(reason, trace).await)
                    }
                }
            }
            Output::FileReady(data) => {
                let shared_for_timeout = Arc::clone(shared);
                files::handle_file_ready(
                    &shared.ctx,
                    shared.identity(),
                    trace,
                    &self.ip,
                    &data,
                    self.ports.transfer(),
                    Some(Arc::new(move || shared_for_timeout.note_chunk_timeout())),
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
            Output::Info(_) | Output::Warn(_) => {
                shared.handle(output);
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

    /// The one-shot provisioning replay after an authentication refusal
    /// (code 2, 3, 4, 14 or no answer): release the old host session, redo
    /// the CoAP exchange, save a fresh profile the unit took, open a fresh
    /// DEALER after a short settle, and send the clock, the partner id and
    /// the first authentication form again, freshly built with a new
    /// timestamp.
    async fn replay_provisioning(
        &mut self,
        code: i32,
        variant: Option<AuthVariant>,
        trace: &TraceLog,
    ) -> Flow {
        trace.error(
            "authentication",
            &format!(
                "the unit refused {} with code {code} ({}); running the provisioning (CoAP exchange) once",
                variant.map(|v| v.label()).unwrap_or("?"),
                protocol::error_text(code)
            ),
            Some(code),
            "re-provisioning and re-authenticating",
        );
        // Code 4 (licence not recovered) with a cached profile: the cache is
        // stale, so fetch a fresh one from the partner service once. On any
        // failure keep the cached profile; the factory-null forms follow as
        // before.
        if code == 4 && self.profile_cached {
            self.profile_cached = false;
            if let Some(serial) = self.serial.clone() {
                match self.fetch_profile(&serial).await {
                    Ok(p) if p.is_complete() => {
                        self.profile = Some(p);
                        trace.note("the cached link profile was stale; a fresh one came from the partner service");
                    }
                    Ok(_) => trace.note(
                        "the partner service returned an incomplete profile; keeping the cached one",
                    ),
                    Err(e) => trace.note(&format!(
                        "the partner service failed ({e}); keeping the cached profile"
                    )),
                }
            }
        }
        self.reprovision(trace).await;
        self.queue_reauthentication(trace);
        Flow::Continue
    }

    /// The unit accepted a login: only now are the keys proven, so only now
    /// are they saved (marked as sent when the CoAP exchange took them). A
    /// refused or failed attempt never reaches this, so an unproven profile
    /// (fresh from the cloud, or just uploaded and refused) never replaces a
    /// working cached one.
    fn save_proven_profile(&self, shared: &Arc<Shared>, trace: &TraceLog) {
        if let (Some(serial), Some(profile)) = (
            self.serial.clone(),
            proven_profile(self.profile.as_ref(), self.exchange_uploaded, &self.ip),
        ) {
            let identity = shared.identity();
            shared
                .ctx
                .update_settings(|s| identity.save_profile(s, &serial, profile.clone()));
            trace.note("the link profile that logged in was saved for the next connection");
        }
    }

    /// The attempt ends as lost while the DEALER may still be open: release
    /// the unit's host session first (best effort, bounded), so the next
    /// Wi-Fi join is not refused with code 11 ("A host is connected").
    async fn lost_after_teardown(&mut self, reason: String, trace: &TraceLog) -> RunEnd {
        if self.dealer.is_some()
            && tokio::time::timeout(LOST_TEARDOWN_LIMIT, self.teardown(trace))
                .await
                .is_err()
        {
            trace.note("the teardown after the lost attempt timed out");
        }
        RunEnd::Lost(reason)
    }

    /// A post-login command (10008, 10011, ...) was refused with code 2 or
    /// 3. The recovery rule ([`post_login_recovery`]): never for `10001`
    /// itself; the servicing-only guard first (code 3 on the zero-UUID
    /// partner: log it and do not reactivate); otherwise one reactivation
    /// per session — re-provision, re-run the clock and partner id,
    /// re-authenticate, and send the setup again.
    async fn post_login_refused(
        &mut self,
        command: Command,
        code: i32,
        shared: &Arc<Shared>,
        trace: &TraceLog,
    ) -> Flow {
        let notice = || {
            shared.handle(Output::Notice(
                super::session::ACTIVATION_NOTICE.to_string(),
            ));
        };
        match post_login_recovery(
            command,
            code,
            self.last_auth_partner_id.as_deref(),
            self.post_login_recovered,
        ) {
            PostLoginRecovery::NotApplicable => {}
            PostLoginRecovery::ServicingOnly => {
                trace.note(&format!(
                    "{} was refused with code {code} ({}): the factory null licence is \
                     servicing-only; not reactivating",
                    command.name(),
                    protocol::error_text(code)
                ));
                notice();
            }
            PostLoginRecovery::AlreadyTried => {
                trace.note(&format!(
                    "{} was refused with code {code} again after the one recovery of this session",
                    command.name()
                ));
                notice();
            }
            PostLoginRecovery::Reactivate => {
                if let Some(block) = self.reprovision_block() {
                    let reason = block.reason(&format!(
                        "{} refused with code {code}, {}",
                        command.name(),
                        protocol::error_text(code)
                    ));
                    trace.error(
                        "session",
                        &format!(
                            "the unit refused {} with code {code} ({}); {}",
                            command.name(),
                            protocol::error_text(code),
                            block.explain()
                        ),
                        Some(code),
                        "ending this attempt cleanly",
                    );
                    return Flow::Stop(self.lost_after_teardown(reason, trace).await);
                }
                if self.reprovision_mode == super::reprovision::ReprovisionMode::FetchOnly {
                    let block = ReprovisionBlock::FetchOnlyHasNoRetryHere;
                    let reason = block.reason(&format!(
                        "{} refused with code {code}, {}",
                        command.name(),
                        protocol::error_text(code)
                    ));
                    trace.error(
                        "session",
                        &format!(
                            "the unit refused {} with code {code} ({}); {}",
                            command.name(),
                            protocol::error_text(code),
                            block.explain()
                        ),
                        Some(code),
                        "ending this attempt cleanly",
                    );
                    return Flow::Stop(self.lost_after_teardown(reason, trace).await);
                }
                self.post_login_recovered = true;
                trace.error(
                    "session",
                    &format!(
                        "the unit refused {} with code {code} ({})",
                        command.name(),
                        protocol::error_text(code)
                    ),
                    Some(code),
                    "re-provisioning and re-authenticating once",
                );
                self.reprovision(trace).await;
                self.session.redo_setup();
                self.queue_reauthentication(trace);
            }
        }
        Flow::Continue
    }

    /// Redo the CoAP exchange on a released unit and open a fresh DEALER, in
    /// [`REPROVISION_ORDER`]: `POPOPO` and the close of the old socket come
    /// before the upload, the settle pause after it. With `persist` (the
    /// driver and whether the profile was freshly fetched), a fresh profile
    /// the unit took is saved right after the upload. Returns whether the
    /// unit took the CoAP upload.
    async fn reprovision(&mut self, trace: &TraceLog) -> bool {
        if !self.ports.provision {
            return false;
        }
        let Some(material) = exchange_material(self.profile.as_ref()) else {
            return false;
        };
        let mut uploaded = false;
        for step in REPROVISION_ORDER {
            match step {
                ReprovisionStep::ReleaseOldSession => self.release_old_session(trace).await,
                ReprovisionStep::UploadExchange => {
                    uploaded = self.upload_exchange(&material, trace).await;
                    // Saved only when a login with these keys is accepted.
                    self.exchange_uploaded |= uploaded;
                }
                ReprovisionStep::Settle => tokio::time::sleep(self.ports.reopen_settle).await,
                ReprovisionStep::OpenFreshDealer => {
                    // The old socket is gone whatever the upload did, so a
                    // fresh one opens either way: with the new keys after a
                    // good upload, else for the remaining key forms.
                    match open_fresh_dealer(&self.ip, &self.ports).await {
                        Ok((dealer, frames)) => {
                            self.dealer = Some(dealer);
                            // The new socket's own first-answer gate.
                            self.frames_on_dealer = 0;
                            self.dealer_opened_at = Some(Instant::now());
                            self.dealer_reopened = true;
                            self.early_frames.extend(frames);
                            trace.note(if uploaded {
                                "the exchange went through again; a fresh DEALER was opened"
                            } else {
                                "the exchange did not go through; a fresh DEALER was opened"
                            });
                        }
                        Err(e) => trace.note(&format!("the DEALER could not be reopened: {e:#}")),
                    }
                }
            }
        }
        uploaded
    }

    /// Release the unit's host session before the CoAP exchange: `POPOPO`
    /// on the still-open DEALER, a short drain so the close is graceful,
    /// then the socket is dropped. Bounded: a dead socket only costs
    /// [`RELEASE_LIMIT`].
    async fn release_old_session(&mut self, trace: &TraceLog) {
        if self.dealer.is_none() {
            trace.note("no open DEALER to release before the CoAP exchange");
            return;
        }
        let released = tokio::time::timeout(RELEASE_LIMIT, async {
            let sent = match self.dealer.as_mut() {
                Some(dealer) => dealer.send(&[SENTINEL_DISCONNECT]).await,
                None => return Err(anyhow!("the DEALER is already closed")),
            };
            self.drain_inbound().await;
            sent.map_err(|e| anyhow!("{e}"))
        })
        .await;
        // Dropping the socket closes the TCP connection.
        self.dealer = None;
        match released {
            Ok(Ok(())) => {
                trace.note("POPOPO sent before the CoAP exchange; the old DEALER was closed")
            }
            Ok(Err(e)) => trace.note(&format!(
                "POPOPO before the CoAP exchange failed ({e:#}); the old DEALER was closed"
            )),
            Err(_) => {
                trace.note("POPOPO before the CoAP exchange timed out; the old DEALER was closed")
            }
        }
    }

    /// CoAP `/cert` + `/dh` with the given material. Returns whether the
    /// unit took it.
    async fn upload_exchange(&self, material: &ExchangeMaterial, trace: &TraceLog) -> bool {
        trace.log(
            LogLevel::Info,
            &format!(
                "CoAP :5683 re-uploading the {} exchange material",
                material.source
            ),
        );
        let upload = tokio::time::timeout(
            EXCHANGE_TIMEOUT,
            bootstrap::upload_exchange_blob_xpro(
                &self.ip,
                self.ports.coap,
                &material.comm_seed,
                &material.exchange_blob,
                &material.peer_id,
                &|line| trace.log(LogLevel::Info, &format!("CoAP :5683 {line}")),
            ),
        )
        .await;
        match upload {
            Ok(Ok(true)) => return true,
            Ok(Ok(false)) => trace.note("the unit never answered the exchange again"),
            Ok(Err(e)) => trace.note(&format!("the exchange failed again: {e:#}")),
            Err(_) => trace.note("the exchange timed out again"),
        }
        false
    }

    /// The authentication goes again on the new connection: the clock
    /// (`6000`) and the partner id (`4029` → `9040`) first — the protocol
    /// sets both before `APIAuthenticate` — then the first form, freshly built with a new
    /// timestamp, and the remaining forms after it on a refusal.
    fn queue_reauthentication(&mut self, trace: &TraceLog) {
        self.auth = auth_commands(self.profile.as_ref());
        self.auth_tried = 0;
        if let Some(first) = self.auth.first() {
            self.session
                .set_comm_key(first.key, first.variant.key_label());
            trace.log(
                LogLevel::Info,
                &format!(
                    "comm key: {} (re-authentication)",
                    first.variant.key_label()
                ),
            );
            self.session.push_reprovision_handshake(first.data.clone());
            self.auth_in_flight = Some(first.variant);
            self.last_auth_partner_id = Some(first.partner_id.clone());
            trace.note(&format!(
                "authentication: replaying the clock and partner id, then {}",
                first.variant.label()
            ));
        }
    }

    /// Ordered teardown: the session's final commands, then the sentinel.
    async fn teardown(&mut self, trace: &TraceLog) {
        let step = trace.step("teardown");
        let Some(dealer) = self.dealer.as_mut() else {
            step.ok_with("no open DEALER");
            return;
        };
        let mut sent_at: std::collections::HashMap<u32, Instant> = std::collections::HashMap::new();
        for message in self.session.final_messages() {
            let seq = trace_outbound(&message, trace);
            if dealer.send(&[message.as_slice()]).await.is_err() {
                break;
            }
            sent_at.insert(seq, Instant::now());
            let ends_session = command_of(&message).0 == Command::EndSession.id();
            let deadline = tokio::time::sleep(if ends_session {
                END_SESSION_SETTLE
            } else {
                TEARDOWN_SETTLE
            });
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    received = dealer.recv() => match received {
                        Ok(frames) => {
                            let mut ended = false;
                            for frame in frames {
                                trace_inbound_frame(&frame, trace, &mut sent_at);
                                ended |= ends_session
                                    && serde_json::from_slice::<Value>(&frame)
                                        .ok()
                                        .and_then(|v| v.get("EventID").and_then(Value::as_u64))
                                        == Some(SESSION_ENDED_EVENT);
                            }
                            if ended {
                                break;
                            }
                        }
                        Err(_) => break,
                    },
                    _ = &mut deadline => break,
                }
            }
        }
        // The documented order: ... EndSession (10003) -> DisconnectDevice
        // (1003) -> POPOPO. Without 1003 the unit's LED stays blue. No answer
        // is fine; the wait is bounded.
        let message = self.session.disconnect_device_message();
        let seq = trace_outbound(&message, trace);
        if dealer.send(&[message.as_slice()]).await.is_ok() {
            sent_at.insert(seq, Instant::now());
            let mut unsupported = false;
            let deadline = tokio::time::sleep(DISCONNECT_DEVICE_WAIT);
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    received = dealer.recv() => match received {
                        Ok(frames) => {
                            for frame in frames {
                                trace_inbound_frame(&frame, trace, &mut sent_at);
                                unsupported |= is_unsupported_disconnect_reply(&frame);
                            }
                            // The unit's "unsupported" reply carries
                            // CommandNumber 0, so it never matches `seq`: it
                            // is an answer all the same.
                            if unsupported || !sent_at.contains_key(&seq) {
                                break;
                            }
                        }
                        Err(_) => break,
                    },
                    _ = &mut deadline => break,
                }
            }
            if unsupported {
                trace.note("teardown: unit does not support DisconnectDevice (1003)");
            } else if sent_at.contains_key(&seq) {
                trace.note("teardown: no answer to DisconnectDevice (1003) within 1 s");
            } else {
                trace.note("teardown: DisconnectDevice (1003) answered");
            }
        }
        match dealer.send(&[SENTINEL_DISCONNECT]).await {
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
        let Some(dealer) = self.dealer.as_mut() else {
            return;
        };
        let deadline = tokio::time::sleep(DRAIN_CAP);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                received = dealer.recv() => {
                    if received.is_err() {
                        return;
                    }
                }
                _ = &mut deadline => return,
            }
        }
    }
}

/// Trace one outbound message in the normal TX format. Returns its sequence number.
fn trace_outbound(message: &[u8], trace: &TraceLog) -> u32 {
    let (id, name, seq) = command_of(message);
    let decoded = decoded_message(message);
    trace.message(&super::trace::Message {
        direction: "TX",
        id,
        name: &name,
        seq,
        payload: message,
        decoded: decoded.as_ref(),
        reply_ms: None,
    });
    seq
}

/// What the trace already decoded of an inbound frame, for the link-health
/// log (nothing is parsed twice).
#[derive(Debug, Default)]
struct InboundNote {
    /// How long the command this frame answers waited for it.
    reply_ms: Option<u128>,
    /// The unit's own link block, from a `2006` event.
    unit_link: Option<UnitLink>,
}

impl InboundNote {
    fn record(self, health: &mut LinkHealth) {
        if let Some(ms) = self.reply_ms {
            health.on_command_reply(ms);
        }
        if let Some(link) = self.unit_link {
            health.on_unit_link(link);
        }
    }
}

/// Trace one inbound frame in the normal RX format, attaching `reply_ms` when
/// it answers a command tracked in `sent_at`.
fn trace_inbound_frame(
    frame: &[u8],
    trace: &TraceLog,
    sent_at: &mut std::collections::HashMap<u32, Instant>,
) -> InboundNote {
    let decoded = serde_json::from_slice::<Value>(frame).ok();
    let id = decoded
        .as_ref()
        .and_then(|v| v.get("EventID"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u16;
    match id {
        protocol::event::HEARTBEAT_SIGNAL => {
            trace.repeat("heartbeat", "");
            return InboundNote::default();
        }
        protocol::event::DEVICE_PARAMS => {
            trace.repeat("device params", "");
            return InboundNote {
                reply_ms: None,
                unit_link: decoded.as_ref().and_then(UnitLink::from_event),
            };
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
        decoded
            .as_ref()
            .and_then(|v| {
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
    InboundNote {
        reply_ms,
        unit_link: None,
    }
}

/// The unit's error code for a command it does not have.
const ERROR_UNSUPPORTED_COMMAND: i64 = 16;

/// Whether `frame` is the `CommandResult` of `1003 DisconnectDevice` with
/// error 16 "Unsupported command on this device": FW 6 answers so, with
/// `CommandNumber` 0 (2026-12-27 log), so the answer cannot be matched to the
/// command by number.
fn is_unsupported_disconnect_reply(frame: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(frame) else {
        return false;
    };
    let data = &value["Data"];
    value["EventID"].as_u64() == Some(u64::from(protocol::event::COMMAND_RESULT))
        && data["CommandID"].as_u64() == Some(u64::from(Command::DisconnectDevice.id()))
        && data["ErrorCode"].as_i64() == Some(ERROR_UNSUPPORTED_COMMAND)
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
    let seq = value
        .get("CommandNumber")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    (id, name, seq)
}

/// The decoded form of an outbound message for the trace. A scrambled body is
/// a base64 blob; it is replaced here by its shape, the trace hides secret
/// fields too. The authentication body is key material in every form — the
/// encrypted one and the plaintext fallback alike — so it never reaches the
/// trace at all.
fn decoded_message(message: &[u8]) -> Option<Value> {
    let mut value: Value = serde_json::from_slice(message).ok()?;
    let is_auth = value.get("CommandID").and_then(Value::as_u64)
        == Some(u64::from(Command::ApiAuthenticate.id()));
    if is_auth {
        value["Data"] = json!("<authentication payload hidden>");
    } else if value.get("IsEncrypted").and_then(Value::as_bool) == Some(true) {
        let len = value
            .get("Data")
            .and_then(Value::as_str)
            .map_or(0, str::len);
        value["Data"] = json!(format!("<scrambled, {len} bytes>"));
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Open an encrypted auth body under `key`; the values are never
    /// printed, only their shape is checked.
    fn open_auth_body(data: &Value, key: &[u8; 32]) -> Option<Value> {
        let text = data.as_str()?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text)
            .ok()?;
        let plain =
            crate::transform::unscramble_with_offset(&bytes, key, &protocol::COMM_OFFSET).ok()?;
        serde_json::from_slice(&plain).ok()
    }

    fn fresh_profile() -> LinkProfile {
        LinkProfile {
            comm_seed: base64::engine::general_purpose::STANDARD.encode([9u8; 32]),
            exchange_blob: "fresh-blob".into(),
            session_seed_a: "fresh-a".into(),
            session_seed_b: "fresh-b".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_proven_profile_keeps_its_keys_and_marks_what_the_unit_took() {
        let fresh = fresh_profile();
        let saved = proven_profile(Some(&fresh), true, "10.0.0.9").expect("saved");
        assert!(saved.coap_sent && saved.same_keys(&fresh));
        assert_eq!(saved.last_known_ip, "10.0.0.9");
        // No upload this attempt: the CoAP state is whatever it was.
        assert!(
            !proven_profile(Some(&fresh), false, "10.0.0.9")
                .unwrap()
                .coap_sent
        );
        // No (or an incomplete) profile: nothing to save.
        assert!(proven_profile(None, true, "10.0.0.9").is_none());
        assert!(proven_profile(Some(&LinkProfile::default()), true, "10.0.0.9").is_none());
        // The cable's peer is never saved as the Wi-Fi fallback address.
        let usb = proven_profile(Some(&fresh), true, "192.168.36.1").unwrap();
        assert!(usb.last_known_ip.is_empty(), "{}", usb.last_known_ip);
    }

    #[test]
    fn a_proven_profile_replaces_the_stale_cache_entry() {
        use super::super::identity::V3Identity;
        let mut settings = crate::settings::AppSettings::default();
        let stale = LinkProfile {
            comm_seed: base64::engine::general_purpose::STANDARD.encode([1u8; 32]),
            exchange_blob: "stale-blob".into(),
            session_seed_a: "stale-a".into(),
            session_seed_b: "stale-b".into(),
            coap_sent: true,
            ..Default::default()
        };
        let fresh = fresh_profile();
        for identity in [V3Identity::Mlm2Pro, V3Identity::Mlm2xPro] {
            identity.save_profile(&mut settings, "S1", stale.clone());
            let saved = proven_profile(Some(&fresh), true, "10.0.0.9").unwrap();
            identity.save_profile(&mut settings, "S1", saved);
            let cached = identity.link_cache(&settings)["S1"].clone();
            assert!(cached.same_keys(&fresh), "{identity:?}");
            assert!(cached.coap_sent, "{identity:?}");
        }
    }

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
        assert_eq!(commands.len(), 5);
        assert_eq!(commands[0].variant, AuthVariant::ProfileKeysStatic);
        assert_eq!(commands[1].variant, AuthVariant::ProfileKeys);
        assert_eq!(commands[2].variant, AuthVariant::ProfileKeysPlaintext);
        // The static form opens under the static key and wins that key.
        let static_key = ids::static_comm_key().unwrap();
        assert_eq!(commands[0].key, static_key);
        let body = open_auth_body(&commands[0].data, &static_key).expect("the body opens");
        assert_eq!(body["ApiKey"], "key-a");
        assert_eq!(body["PartnerId"], bootstrap::peer_id().unwrap());
        let plain = commands[2].data.as_object().expect("plain JSON");
        assert_eq!(plain.get("ApiKey").and_then(Value::as_str), Some("key-a"));
        assert!(plain.get("TS").is_none());
        let commands: Vec<_> = commands
            .into_iter()
            .filter(|c| {
                !matches!(
                    c.variant,
                    AuthVariant::ProfileKeysStatic | AuthVariant::ProfileKeysPlaintext
                )
            })
            .collect();
        assert_eq!(commands[1].variant, AuthVariant::NullKeys);
        assert_eq!(commands[2].variant, AuthVariant::NullKeysPlaintext);
        // The first is the profile's keys, encrypted under the profile's
        // comm key, with the vendor's timestamp.
        let key = decode_key(&profile.comm_seed).unwrap();
        let body = open_auth_body(&commands[0].data, &key).expect("the body opens");
        assert_eq!(body["ApiKey"], "key-a");
        assert_eq!(body["SecretKey"], "key-b");
        assert!(body["TS"].as_str().is_some_and(|ts| !ts.is_empty()));
        // The second is the factory null licence's keys, encrypted under
        // the licence's own comm key - not empty strings any more.
        let licence = ids::factory_null_licence().expect("the licence unscrambles");
        let factory_key = decode_key(&licence.comm_key).expect("the factory comm key");
        let body = open_auth_body(&commands[1].data, &factory_key).expect("the body opens");
        assert!(
            body["ApiKey"] == licence.api_key && body["SecretKey"] == licence.secret_key,
            "the factory form carries the licence's keys"
        );
        assert_eq!(body["PartnerId"], licence.partner_id);
        assert!(body["TS"].as_str().is_some_and(|ts| !ts.is_empty()));
        // And the third carries the same keys as plain JSON, unencrypted.
        let body = commands[2].data.as_object().expect("plain JSON");
        assert!(
            body.get("ApiKey").and_then(Value::as_str) == Some(licence.api_key.as_str())
                && body.get("SecretKey").and_then(Value::as_str)
                    == Some(licence.secret_key.as_str()),
            "the plaintext form carries the licence's keys"
        );
        assert!(
            body.get("TS").is_none(),
            "the plaintext form has no timestamp"
        );
    }

    /// FW 6.0.9 (live): the profile's keys under the static key took `10001`
    /// at once (code 0), under the profile's comm key they drew code 14. The
    /// static form leads, every fallback stays behind it in order, and each
    /// form talks under the key that encrypted it.
    #[test]
    fn the_static_key_profile_form_leads_and_every_fallback_stays() {
        let profile = LinkProfile {
            comm_seed: base64::engine::general_purpose::STANDARD.encode([3u8; 32]),
            exchange_blob: "blob".into(),
            session_seed_a: "a".into(),
            session_seed_b: "b".into(),
            ..Default::default()
        };
        let order: Vec<_> = auth_commands(Some(&profile))
            .iter()
            .map(|c| c.variant)
            .collect();
        assert_eq!(
            order,
            vec![
                AuthVariant::ProfileKeysStatic,
                AuthVariant::ProfileKeys,
                AuthVariant::ProfileKeysPlaintext,
                AuthVariant::NullKeys,
                AuthVariant::NullKeysPlaintext,
            ]
        );
        let commands = auth_commands(Some(&profile));
        assert_eq!(commands[0].key, ids::static_comm_key().unwrap());
        assert_eq!(commands[0].variant.key_label(), "static");
        assert_eq!(commands[1].key, [3u8; 32]);
        assert!(open_auth_body(&commands[1].data, &[3u8; 32]).is_some());
    }

    #[test]
    fn without_a_profile_the_factory_forms_carry_on() {
        let commands = auth_commands(None);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].variant, AuthVariant::NullKeys);
        assert_eq!(commands[1].variant, AuthVariant::NullKeysPlaintext);
        // An incomplete profile is no profile.
        let incomplete = LinkProfile::default();
        assert_eq!(auth_commands(Some(&incomplete)).len(), 2);
    }

    /// The exchange material: the profile's blob first, the factory null
    /// licence's DH data when there is no profile or none with a blob.
    #[test]
    fn the_exchange_material_prefers_the_profile_then_the_licence() {
        let profile = LinkProfile {
            comm_seed: "comm".into(),
            exchange_blob: "blob".into(),
            ..Default::default()
        };
        let material = exchange_material(Some(&profile)).expect("the profile's material");
        assert_eq!(material.comm_seed, "comm");
        assert_eq!(material.exchange_blob, "blob");
        // No profile, and an incomplete one: the factory null licence.
        let licence = ids::factory_null_licence().expect("the licence unscrambles");
        for profile in [None, Some(&LinkProfile::default())] {
            let material = exchange_material(profile).expect("the licence's material");
            assert_eq!(material.comm_seed, licence.comm_key);
            assert_eq!(material.exchange_blob, licence.dh_data);
            assert_eq!(material.peer_id, licence.partner_id);
        }
        // A profile without a blob still falls back to the licence.
        let without_blob = LinkProfile {
            comm_seed: "comm".into(),
            ..Default::default()
        };
        let material = exchange_material(Some(&without_blob)).expect("the licence's material");
        assert_eq!(material.exchange_blob, licence.dh_data);
    }

    /// The one-shot replay: owed on codes 2 and 3 only when the exchange
    /// already went through, and only once.
    #[test]
    fn the_provisioning_replay_is_owed_once_per_attempt() {
        for code in [2, 3, 4, 14, AUTH_TIMED_OUT] {
            assert!(replay_owed(code, true, false), "code {code}");
        }
        assert!(!replay_owed(2, false, false), "no CoAP to run (offline)");
        assert!(!replay_owed(5, true, false), "another code walks the forms");
        assert!(
            !replay_owed(2, true, true),
            "the replay runs at most once per attempt"
        );
    }

    /// The XPRO ladder (5 x 8 s + delays = 45 s) fits inside the outer cap.
    #[test]
    fn the_exchange_cap_covers_the_xpro_coap_ladder() {
        assert!(EXCHANGE_TIMEOUT >= Duration::from_secs(45));
        assert!(EXCHANGE_TIMEOUT > bootstrap::XPRO_COAP_LADDER_MAX);
    }

    /// On the LAN `4029` carries the licence's partner id, the factory null's
    /// zero UUID - not the static Bluetooth partner id.
    #[test]
    fn the_lan_partner_id_is_the_licences_zero_uuid() {
        let id = lan_partner_id(None).expect("the licence unscrambles");
        assert_eq!(id, ZERO_PARTNER_ID);
        assert_ne!(Some(id), protocol::peer_id().ok());
    }

    /// With a cloud profile `4029` carries the static partner id, the one
    /// the profile's `10001` body and the CoAP exchange use.
    #[test]
    fn the_lan_partner_id_is_the_static_id_with_a_cloud_profile() {
        let profile = LinkProfile::default();
        let id = lan_partner_id(Some(&profile)).expect("the static id unscrambles");
        assert_eq!(Some(id.clone()), bootstrap::static_peer_id().ok());
        assert_ne!(id, ZERO_PARTNER_ID);
    }

    /// The profile's `10001` and CoAP exchange carry the id the cloud minted
    /// the session keys for (`peer_id()`), not the static `4029` id.
    #[test]
    fn the_profile_auth_and_coap_use_the_cloud_minting_partner_id() {
        let profile = LinkProfile {
            comm_seed: "comm".into(),
            exchange_blob: "blob".into(),
            session_seed_a: "a".into(),
            session_seed_b: "b".into(),
            ..Default::default()
        };
        let minted = bootstrap::peer_id().unwrap();
        assert_ne!(minted, bootstrap::static_peer_id().unwrap());
        let material = exchange_material(Some(&profile)).expect("profile material");
        assert_eq!(material.peer_id, minted);
        if profile.is_complete() {
            let commands = auth_commands(Some(&profile));
            assert_eq!(commands[0].variant, AuthVariant::ProfileKeysStatic);
            for command in commands.iter().filter(|c| c.variant.is_profile_form()) {
                assert_eq!(command.partner_id, minted);
            }
        }
    }

    /// Each form carries the partner id it authenticates as and the comm
    /// key the session then talks under: the licence's, for the factory
    /// forms (TCP), and the profile's for the profile form.
    #[test]
    fn the_auth_forms_carry_their_partner_id_and_session_key() {
        let licence = ids::factory_null_licence().unwrap();
        let commands = auth_commands(None);
        for command in &commands {
            assert_eq!(command.partner_id, licence.partner_id);
            assert_eq!(command.key, licence_comm_key());
        }
        assert_eq!(
            licence_comm_key(),
            protocol::decode_comm_key(&licence.comm_key).unwrap()
        );
    }

    #[test]
    fn the_code_2_3_recovery_never_applies_to_the_auth_and_is_one_shot() {
        use PostLoginRecovery::*;
        let other = Some("11111111-2222-3333-4444-555555555555");
        // Never for 10001 itself, in any code.
        for code in [2, 3] {
            assert_eq!(
                post_login_recovery(Command::ApiAuthenticate, code, other, false),
                NotApplicable
            );
        }
        // Other codes are not this recovery.
        assert_eq!(
            post_login_recovery(Command::SetSessionInfo, 4, other, false),
            NotApplicable
        );
        // Post-login commands recover once.
        for code in [2, 3] {
            assert_eq!(
                post_login_recovery(Command::SetSessionInfo, code, other, false),
                Reactivate
            );
            assert_eq!(
                post_login_recovery(Command::SetSessionInfo, code, other, true),
                AlreadyTried
            );
        }
    }

    /// Code 3 on the zero-UUID (factory null) partner is servicing-only:
    /// no reactivation, whether or not the one-shot is spent. Code 2 on it
    /// still recovers.
    #[test]
    fn code_3_on_the_zero_uuid_partner_is_servicing_only() {
        use PostLoginRecovery::*;
        let zero = Some(ZERO_PARTNER_ID);
        for spent in [false, true] {
            assert_eq!(
                post_login_recovery(Command::StartSession, 3, zero, spent),
                ServicingOnly
            );
        }
        assert_eq!(
            post_login_recovery(Command::StartSession, 2, zero, false),
            Reactivate
        );
        assert_eq!(
            post_login_recovery(Command::ApiAuthenticate, 3, zero, false),
            NotApplicable
        );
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
        // The authentication body is key material in every form: hidden
        // whether encrypted or plaintext.
        let encrypted = protocol::encode(Command::ApiAuthenticate, 5, &json!("<base64 blob>"));
        let decoded = decoded_message(&encrypted).unwrap();
        assert!(decoded["Data"].as_str().unwrap().contains("hidden"));
        let plaintext = protocol::encode(
            Command::ApiAuthenticate,
            6,
            &json!({"PartnerId": "p", "ApiKey": "a", "SecretKey": "s"}),
        );
        let decoded = decoded_message(&plaintext).unwrap();
        assert!(decoded["Data"].as_str().unwrap().contains("hidden"));
    }

    #[tokio::test]
    async fn a_listening_port_is_found() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(port_listening(addr).await);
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
        assert!(ports.provision, "production may re-provision");
        assert_eq!(ports.coap, 5683);
        assert_eq!(ports.reopen_settle, REOPEN_SETTLE);
        assert!(
            (Duration::from_millis(500)..=Duration::from_secs(1)).contains(&REOPEN_SETTLE),
            "a brief settle before the fresh DEALER"
        );
    }

    #[test]
    fn the_old_session_is_released_before_the_coap_exchange_and_the_fresh_dealer() {
        let at = |step| REPROVISION_ORDER.iter().position(|s| *s == step).unwrap();
        assert_eq!(
            REPROVISION_ORDER[0],
            ReprovisionStep::ReleaseOldSession,
            "POPOPO goes out first, while the unit's RDC server still listens"
        );
        assert!(at(ReprovisionStep::ReleaseOldSession) < at(ReprovisionStep::UploadExchange));
        assert!(at(ReprovisionStep::UploadExchange) < at(ReprovisionStep::Settle));
        assert!(at(ReprovisionStep::Settle) < at(ReprovisionStep::OpenFreshDealer));
        assert_eq!(REPROVISION_ORDER.len(), 4, "every step runs exactly once");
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

    /// The keep-alive stays well inside the TTL every `PING` announces: at
    /// 5 s against a 5 s TTL (the 2026-12-21 log) any quiet stretch left the
    /// unit's side past it. 1 s, as the MLM2PRO's working RDC path.
    #[test]
    fn the_keep_alive_stays_inside_the_ping_ttl() {
        let ttl = Duration::from_millis(
            u64::from(crate::launch_monitor::mlm::curvezmq::zmtp::PING_TTL_DECISEC) * 100,
        );
        assert!(
            PING_INTERVAL + TICK < ttl / 2,
            "{PING_INTERVAL:?} vs TTL {ttl:?}"
        );
        assert_eq!(PING_INTERVAL, Duration::from_secs(1));
    }

    /// A DEALER reopened after the CoAP exchange gets its own, short
    /// first-answer gate: the first socket's frames do not hold a dead
    /// second one open (the 2026-12-21 log idled until the user gave up).
    #[test]
    fn a_silent_reopened_dealer_ends_the_attempt_soon() {
        assert_eq!(answer_limit(false, FIRST_ANSWER_LIMIT), FIRST_ANSWER_LIMIT);
        assert_eq!(answer_limit(true, FIRST_ANSWER_LIMIT), REOPEN_ANSWER_LIMIT);
        assert_eq!(
            answer_limit(true, Duration::from_secs(5)),
            Duration::from_secs(5),
            "a shorter test limit stays"
        );
        let limit = answer_limit(true, FIRST_ANSWER_LIMIT);
        assert!(first_answer_gate_opened(
            0,
            limit + Duration::from_secs(1),
            limit
        ));
        assert!(!first_answer_gate_opened(
            1,
            Duration::from_secs(9999),
            limit
        ));
        let line = silent_reopen_line(Duration::from_secs(21));
        assert!(line.contains("reopened"), "{line}");
        assert!(line.contains("21 s"), "{line}");
    }

    /// The conclusive line names the counts and carries no secret.
    #[test]
    fn the_silent_unit_line_names_the_counts() {
        let line = silent_unit_line(8, Duration::from_secs(120));
        assert!(line.contains("answered nothing"), "{line}");
        assert!(line.contains("8 command(s) sent"), "{line}");
        assert!(line.contains("120 s"), "{line}");
    }

    /// The handshake ordering: `SetDeviceTime` (6000)
    /// always runs before V3 `APIAuthenticate` (10001), because the
    /// encrypted auth payload embeds the UTC `TS` — the unit's clock must
    /// already be set. The auth is therefore queued after the prejoin
    /// handshake (time, partner id, device info) and the battery check,
    /// and the session setup (`SetSessionInfo` 10008 and after) follows it.
    #[test]
    fn the_auth_is_queued_after_the_vendor_handshake_and_before_the_setup() {
        let mut session = Session::new(
            Desired {
                armed: true,
                arm_requests: 0,
                club: Some("DR".into()),
                info: super::super::session::SessionInfo {
                    ball_type: 1,
                    session_type: 3,
                    barometer: 1013.0,
                    temperature: 20.0,
                    handedness: 1,
                },
                sleep: None,
                wait_for_club: true,
            },
            Some("partner".into()),
        );
        session.append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        let now = Instant::now();
        let mut ids = Vec::new();
        while ids.len() < 9 {
            let Some(message) = session.next_message(now) else {
                panic!("the session stopped at {ids:?}, before the setup ran");
            };
            let value: Value = serde_json::from_slice(&message).unwrap();
            let id = value["CommandID"].as_u64().unwrap();
            let number = value["CommandNumber"].as_u64().unwrap() as u32;
            ids.push(id);
            session.on_message(&protocol::fixtures::result(number, 0, Value::Null), now);
            if id == 4029 {
                // The partner id is only accepted with its result event.
                session.on_message(&protocol::fixtures::event(9040, Value::Null), now);
            }
        }
        assert_eq!(
            ids,
            [6000, 4029, 10026, 10007, 10001, 10008, 10002, 10021, 10004],
            "the auth runs after the vendor's handshake, before the setup"
        );
    }

    #[test]
    fn teardown_final_message_and_reply_are_traced() {
        let dir = crate::testdirs::TempDirGuard::new("lan-teardown-trace");
        let path = dir.path().join("appLog.log");
        let logger = crate::logger::AppLogger::new_with_rotation(path.clone(), true, false);
        logger.set_level(LogLevel::Trace);
        let trace = TraceLog::new(logger.clone(), super::super::trace::TAG_LAN, 1, "test");

        let end_session = protocol::encode(Command::EndSession, 42, &json!({}));
        let seq = trace_outbound(&end_session, &trace);
        assert_eq!(seq, 42);

        let mut sent_at = std::collections::HashMap::from([(seq, Instant::now())]);
        let reply = protocol::fixtures::result(seq, 0, Value::Null);
        trace_inbound_frame(&reply, &trace, &mut sent_at);
        assert!(sent_at.is_empty(), "reply consumed the tracked command");

        logger.flush_now();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("TX id 10003"), "{text}");
        assert!(text.contains("seq 42"), "{text}");
        assert!(
            text.contains(&format!("{} bytes", end_session.len())),
            "{text}"
        );
        assert!(
            text.contains(&format!("RX id {}", protocol::event::COMMAND_RESULT)),
            "{text}"
        );
        assert!(text.contains("ms to reply"), "{text}");
    }
}
