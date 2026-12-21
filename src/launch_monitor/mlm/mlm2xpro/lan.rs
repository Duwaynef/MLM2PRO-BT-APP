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
//! `ZMQDealerRouterConnection`, the `:32501` RDC port and the `:64646`/`:64660`
//! file-transfer ports. The library itself has no CoAP — but the 2.1.3 app
//! around it registers the client key on the unit before it authenticates
//! (`ConnectionManager.uploadDhData` + `reconnectForProvisioning`), so this
//! chain runs the MLM2PRO's CoAP exchange (`/cert` + `/dh` on `:5683`) when
//! there is a link profile's exchange blob — or the factory null licence's
//! DH data — and reopens the DEALER after a successful upload, exactly the
//! vendor's order.
//!
//! What is not confirmed on a unit, and this module therefore bounds and
//! traces: the server-key mechanism (the vendor library has its own
//! `ZMQKeyManager`; the `:53560` probe here is the MLM2PRO's), and the key
//! material the unit wants for `APIAuthenticate` — the likelier
//! cloud-profile form first, then the factory null licence's keys encrypted
//! under its own comm key, then the same keys in the plaintext form some
//! firmware expects, logging which worked. A refusal with code 2 or 3 after
//! a successful exchange replays the provisioning once, the vendor's repair
//! path.
//!
//! Unconfirmed on a unit and visible in the trace when it matters: the USB
//! subnet and ids, whether the unit serves CoAP at all, and whether the
//! `:53560` seed probe works on an MLM2XPRO.

use super::files;
use super::monitor::Shared;
use super::protocol::{self, Command};
use super::session::{Desired, Output, Session};
use super::trace::{TraceLog, TAG_LAN};
use crate::logger::LogLevel;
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
/// How long the LAN waits for the answer to `6000` before it goes on to `10001`.
const LAN_CLOCK_WAIT: Duration = Duration::from_millis(1500);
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
            Self::NullKeys => "the factory null licence's keys",
            Self::NullKeysPlaintext => "the factory null licence's keys, unencrypted",
        }
    }

    /// The comm-key source this form talks under, for the log only.
    pub fn key_label(self) -> &'static str {
        match self {
            Self::ProfileKeys => "profile",
            Self::NullKeys | Self::NullKeysPlaintext => "factory-null",
        }
    }

    /// The key source and body form, for the log only.
    pub fn form_label(self) -> &'static str {
        match self {
            Self::ProfileKeys => "profile, encrypted",
            Self::NullKeys => "factory-null, encrypted",
            Self::NullKeysPlaintext => "factory-null, plaintext",
        }
    }
}

/// One prepared authentication command: the wire data and what it means.
#[derive(Clone)]
struct AuthCommand {
    variant: AuthVariant,
    data: Value,
    /// The partner id this form authenticates as (the servicing-only guard
    /// reads it; it is an id, not key material).
    partner_id: String,
    /// The comm key the session talks under once this form is accepted.
    key: [u8; 32],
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
/// (APK `ConnectTCPHandler` → `setPartnerIdAndTime`).
fn lan_partner_id() -> Option<String> {
    ids::factory_null_licence().ok().map(|l| l.partner_id)
}

/// The comm key of a TCP conversation before an authentication form is
/// accepted: the licence's, or the static key when it does not decode.
fn licence_comm_key() -> [u8; 32] {
    ids::factory_null_licence()
        .ok()
        .and_then(|l| protocol::decode_comm_key(&l.comm_key).ok())
        .or_else(|| static_comm_key().ok())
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

/// The `{2, 3}` recovery rule (the APK's `V3ApiManager` returns early for
/// `APIAuthenticate` itself, smali:172323): post-login commands only, never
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
    let factory_null = last_auth_partner_id.is_some_and(|p| p.trim().eq_ignore_ascii_case(ZERO_PARTNER_ID));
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
    /// Whether the CoAP exchange went through in this attempt: the unit is
    /// already (or partly) provisioned, so a code 2/3 refusal replays the
    /// provisioning once instead of walking the key forms.
    coap_exchanged: bool,
    /// The one-shot provisioning replay already ran.
    provision_replayed: bool,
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

    // Step 7: the CoAP exchange. The vendor library itself has no CoAP, but
    // the 2.1.3 app registers the client key on the unit before it
    // authenticates (ConnectionManager.uploadDhData +
    // reconnectForProvisioning): POST /cert then /dh on :5683 with the
    // link profile's exchange blob — or the factory null licence's DH data
    // when there is no profile. A successful upload resets the unit's ZMQ
    // state, so the DEALER is reopened — fresh seed, fresh CURVE connection,
    // sentinel — before the authentication goes out.
    let step = trace.step("CoAP exchange");
    let mut coap_exchanged = false;
    if !ports.probe_ports {
        step.skip_with("the offline tests");
    } else {
        match exchange_material(profile.as_ref()) {
            None => step.skip_with("no exchange material"),
            Some(material) => {
                trace.log(
                    LogLevel::Info,
                    &format!("CoAP :5683 uploading the {} exchange material", material.source),
                );
                let upload = tokio::time::timeout(
                    EXCHANGE_TIMEOUT,
                    bootstrap::upload_exchange_blob_xpro(
                        ip,
                        bootstrap::COAP_PORT,
                        &material.comm_seed,
                        &material.exchange_blob,
                        &material.peer_id,
                        &|line| trace.log(LogLevel::Info, &format!("CoAP :5683 {line}")),
                    ),
                )
                .await;
                match upload {
                    Ok(Ok(true)) => match reopen_dealer(ip, &ports).await {
                        Ok((reopened, frames)) => {
                            dealer = reopened;
                            early_frames.extend(frames);
                            coap_exchanged = true;
                            step.ok_with(
                                "the unit took the exchange; the DEALER was reopened",
                            );
                        }
                        Err(e) => step.fail(format!(
                            "the unit took the exchange, but the DEALER could not be reopened: {e:#}"
                        )),
                    },
                    Ok(Ok(false)) => step.fail(
                        "the unit never answered the exchange; carrying on without it",
                    ),
                    Ok(Err(e)) => step.fail(format!("the exchange failed: {e:#}")),
                    Err(_) => step.fail(
                        "the exchange timed out; carrying on without it",
                    ),
                }
            }
        }
    }

    // Step 8: the authentication, after the session's own handshake and
    // ahead of its setup. The APK runs `syncClock` / `SetDeviceTime` (6000)
    // before V3 `APIAuthenticate`, because the encrypted payload embeds the
    // UTC `TS` — the unit's clock must already be set — so the first form is
    // queued behind the prejoin handshake (and CheckBattery), not in front
    // of it. Only the first variant is queued; a refusal puts the next one
    // back at the front, the clock now synced.
    // On the LAN `4029` carries the licence's partner id (the zero UUID of
    // the factory null), not the static Bluetooth one.
    let peer_id = lan_partner_id().or_else(|| {
        protocol::peer_id()
            .inspect_err(|e| trace.note(&format!("no partner id - {e:#}")))
            .ok()
    });
    let mut session = Session::new(desired, peer_id);
    // After the CoAP exchange the unit may ignore 6000 for the full 10 s
    // while it answers 10001 within milliseconds: do not wait that long.
    session.set_clock_wait(LAN_CLOCK_WAIT);
    let auth = auth_commands(profile.as_ref());
    let first_label = auth.first().map_or("factory-null", |a| a.variant.key_label());
    session.set_comm_key(auth.first().map_or_else(licence_comm_key, |a| a.key), first_label);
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
            auth.first()
                .map(|a| a.variant.label())
                .unwrap_or("?")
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
        coap_exchanged,
        provision_replayed: false,
        post_login_recovered: false,
        last_auth_partner_id,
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
/// then the factory null licence — encrypted under its own comm key with the
/// vendor's UTC timestamp, then the same keys in the plaintext form some
/// firmware expects.
fn auth_commands(profile: Option<&LinkProfile>) -> Vec<AuthCommand> {
    let mut commands = Vec::new();
    if let Some(profile) = profile.filter(|p| p.is_complete()) {
        let peer = bootstrap::static_peer_id().unwrap_or_default();
        if let Some(key) = decode_key(&profile.comm_seed).or(static_comm_key().ok()) {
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
        }
    }
    // The factory null licence: the vendor app's built-in keys, encrypted
    // under the licence's own comm key — and, for the firmware that wants
    // the unencrypted form, the same keys as plain JSON.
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
                peer_id: bootstrap::static_peer_id().unwrap_or_default(),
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

/// Whether a one-shot provisioning replay is owed after an authentication
/// refusal: codes 2 ("not signed in") and 3 ("licence limitation") mean the
/// unit wants provisioning. When the exchange already went through — the
/// unit is already or partly provisioned — and it still refuses, the
/// provisioning is redone once, the vendor's repair path; a refusal with no
/// exchange behind it walks the key forms instead.
fn replay_owed(code: i32, coap_exchanged: bool, provision_replayed: bool) -> bool {
    matches!(code, 2 | 3) && coap_exchanged && !provision_replayed
}

/// Reopen the DEALER after the CoAP exchange: the upload resets the unit's
/// ZMQ state, so the server seed is fetched again and a fresh CURVE
/// connection with its sentinel replaces the old socket. Returns the new
/// dealer and the frames that arrive before the first command.
async fn reopen_dealer(ip: &str, ports: &LanPorts) -> Result<(CurveDealer, Vec<Vec<u8>>)> {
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
                if let Flow::Stop(end) = self.feed(frame, shared, trace).await {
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
                        if let Flow::Stop(end) = self.handle_output(output, shared, trace).await {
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
    async fn feed(&mut self, frame: Vec<u8>, shared: &Arc<Shared>, trace: &TraceLog) -> Flow {
        self.frames_seen += 1;
        for output in self.session.on_message(&frame, Instant::now()) {
            match self.handle_output(output, shared, trace).await {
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
                    self.session.set_comm_key(accepted.key, accepted.variant.key_label());
                    trace.log(
                        LogLevel::Info,
                        &format!("comm key: {} (authentication accepted)", accepted.variant.key_label()),
                    );
                }
                // The session setup runs on.
                self.open_session_step(trace);
                Flow::Continue
            }
            Output::NotSignedIn(command, code) => {
                self.post_login_refused(command, code, shared, trace).await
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
                if replay_owed(code, self.coap_exchanged, self.provision_replayed) {
                    self.provision_replayed = true;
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
                        if let Some(mut guard) = self.auth_step.take() {
                            guard.fail_if_open(format!(
                                "the unit refused authentication [{form}] (code {code}, {}) after {} attempt(s){unit_text}",
                                protocol::error_text(code),
                                self.auth_tried
                            ));
                        }
                        Flow::Stop(RunEnd::Lost(format!(
                            "the unit refused authentication [{form}] (code {code}, {}){unit_text}",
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

    /// The one-shot provisioning replay after a code 2/3 authentication
    /// refusal: redo the CoAP exchange, reopen the DEALER when it went
    /// through, and send the first authentication form again, freshly built
    /// with a new timestamp. The vendor's repair path is exactly this
    /// (`uploadDhData` + `reconnectForProvisioning` + `auth`).
    async fn replay_provisioning(
        &mut self,
        code: i32,
        variant: Option<AuthVariant>,
        trace: &TraceLog,
    ) -> Flow {
        trace.error(
            "authentication",
            &format!(
                "the unit refused {} with code {code} ({}) although the provisioning went through; replaying it once",
                variant.map(|v| v.label()).unwrap_or("?"),
                protocol::error_text(code)
            ),
            Some(code),
            "re-provisioning and re-authenticating",
        );
        self.reprovision(trace).await;
        self.queue_reauthentication(trace);
        Flow::Continue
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
            shared.handle(Output::Notice(super::session::ACTIVATION_NOTICE.to_string()));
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

    /// Redo the CoAP exchange and reopen the DEALER when it went through.
    async fn reprovision(&mut self, trace: &TraceLog) {
        if self.ports.probe_ports {
            if let Some(material) = exchange_material(self.profile.as_ref()) {
                trace.log(
                    LogLevel::Info,
                    &format!("CoAP :5683 re-uploading the {} exchange material", material.source),
                );
                let upload = tokio::time::timeout(
                    EXCHANGE_TIMEOUT,
                    bootstrap::upload_exchange_blob_xpro(
                        &self.ip,
                        bootstrap::COAP_PORT,
                        &material.comm_seed,
                        &material.exchange_blob,
                        &material.peer_id,
                        &|line| trace.log(LogLevel::Info, &format!("CoAP :5683 {line}")),
                    ),
                )
                .await;
                match upload {
                    Ok(Ok(true)) => match reopen_dealer(&self.ip, &self.ports).await {
                        Ok((dealer, frames)) => {
                            self.dealer = dealer;
                            self.early_frames.extend(frames);
                            trace.note("the exchange went through again; the DEALER was reopened");
                        }
                        Err(e) => {
                            trace.note(&format!("the DEALER could not be reopened: {e:#}"))
                        }
                    },
                    Ok(Ok(false)) => trace.note("the unit never answered the exchange again"),
                    Ok(Err(e)) => trace.note(&format!("the exchange failed again: {e:#}")),
                    Err(_) => trace.note("the exchange timed out again"),
                }
            }
        }
    }

    /// The authentication goes again on the new connection: the clock
    /// (`6000`) and the partner id (`4029` → `9040`) first — the APK's
    /// `setPartnerIdAndTime` + `syncDeviceClock` that precede
    /// `APIAuthenticate` — then the first form, freshly built with a new
    /// timestamp, and the remaining forms after it on a refusal.
    fn queue_reauthentication(&mut self, trace: &TraceLog) {
        self.auth = auth_commands(self.profile.as_ref());
        self.auth_tried = 0;
        if let Some(first) = self.auth.first() {
            self.session.set_comm_key(first.key, first.variant.key_label());
            trace.log(
                LogLevel::Info,
                &format!("comm key: {} (re-authentication)", first.variant.key_label()),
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
        let len = value.get("Data").and_then(Value::as_str).map_or(0, str::len);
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
        let bytes = base64::engine::general_purpose::STANDARD.decode(text).ok()?;
        let plain =
            crate::transform::unscramble_with_offset(&bytes, key, &protocol::COMM_OFFSET).ok()?;
        serde_json::from_slice(&plain).ok()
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
        assert_eq!(commands.len(), 3);
        assert_eq!(commands[0].variant, AuthVariant::ProfileKeys);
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
        assert!(body.get("TS").is_none(), "the plaintext form has no timestamp");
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
        assert!(replay_owed(2, true, false));
        assert!(replay_owed(3, true, false));
        assert!(!replay_owed(2, false, false), "nothing provisioned yet");
        assert!(!replay_owed(4, true, false), "another code walks the forms");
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
        let id = lan_partner_id().expect("the licence unscrambles");
        assert_eq!(id, ZERO_PARTNER_ID);
        assert_ne!(Some(id), protocol::peer_id().ok());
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
        let encrypted = protocol::encode(
            Command::ApiAuthenticate,
            5,
            &json!("<base64 blob>"),
        );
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

    /// The APK's handshake ordering: `syncClock` / `SetDeviceTime` (6000)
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
}