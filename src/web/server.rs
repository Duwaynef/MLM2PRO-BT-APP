//! The HTTP server itself: one small HTTP/1 listener, fixed routes, strict
//! checks and Server-Sent Events. It runs in its own Tokio task, away from the
//! backend's shot path.

use super::actions::{self, Action, Refusal};
use super::cert;
use super::dto::{self, PageDto};
use super::net;
use super::runtime::{cookie_name, HandoffError, WebRuntime, SESSION_TTL};
use super::video::{Clip, VideoService};
use crate::settings::WebTlsMode;
use futures::stream::unfold;
use futures::StreamExt as _;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::HeaderValue;
use hyper::{HeaderMap, Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const INDEX_HTML: &str = include_str!("assets/index.html");
const APP_CSS: &str = include_str!("assets/app.css");
const APP_JS: &str = include_str!("assets/app.js");
const BOOT_ERROR_JS: &str = include_str!("assets/boot-error.js");
const APP_ICON: &[u8] = include_bytes!("../../assets/mlm2pro-bt-app.png");

const MAX_CONNECTIONS: usize = 64;
pub(crate) const MAX_EVENT_STREAMS: usize = 4;
/// The read-only Status API's own streams, counted apart from the paired
/// page's: a busy API must never push the phones off, and busy phones never
/// push the API off.
pub(crate) const MAX_API_STREAMS: usize = 8;
const MAX_BODY_BYTES: usize = 8 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const BODY_TIMEOUT: Duration = Duration::from_secs(10);
const STATE_INTERVAL: Duration = Duration::from_millis(200);
const HEARTBEAT: Duration = Duration::from_secs(15);
/// A stream waits this long after a wake before it looks at the state. The
/// shot path changes the state many times in its first fraction of a
/// millisecond, and every look takes the state lock; the stream stays out of
/// that window so the simulator send and the launch monitor intake never
/// queue behind it. It is the only wait: no timer tick, no batching window.
const SETTLE: Duration = Duration::from_millis(2);
/// The page stream sends the first change at once; changes that follow within
/// this long merge into the next patch, so a burst never floods a phone.
const MERGE: Duration = Duration::from_millis(20);
/// A stalled client must not hold an event slot: give up on it after this.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// Pause after a failing accept so the loop cannot spin.
const ACCEPT_RETRY: Duration = Duration::from_millis(50);
/// The handshake budget: a connection that has not begun TLS within this is
/// dropped, counted against the existing connection limits like any other.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the running server looks for a certificate to renew or a
/// certificate the machine's addresses have outgrown.
const CERT_REFRESH: Duration = Duration::from_secs(6 * 3600);
const VIDEO_CHUNK: usize = 64 * 1024;

type Body = BoxBody<Bytes, std::convert::Infallible>;

/// A running listener. Sending shutdown stops the accept loop and every
/// connection task.
pub struct RunningServer {
    pub task: JoinHandle<()>,
    pub shutdown: watch::Sender<bool>,
    /// The port actually bound; tests use 0 and read it back.
    pub port: u16,
}

/// Bind first, so the desktop can show a clear message when a port is taken.
pub fn start(app: Arc<App>, port: u16) -> Result<RunningServer, String> {
    let (listener, port) = bind(&app, port)?;
    // The connection choice decides whether TLS is set up at all. With
    // HTTPS only and no certificate, the page does not start: a clear
    // message beats a silent fall back to clear text.
    let mode = app.ctx.effective_web_tls();
    if mode != WebTlsMode::HttpOnly {
        let store = Arc::new(cert::CertStore::new(&app.ctx.data_dir));
        let (current, error) = match store.refresh() {
            Ok(state) => (Some(state), None),
            Err(error) => (None, Some(error.clone())),
        };
        super::set_tls_info(Some(super::TlsInfo {
            fingerprint: current.as_ref().map(|state| state.fingerprint.clone()),
            warning: error.clone(),
        }));
        *app.tls.lock().unwrap_or_else(|e| e.into_inner()) = TlsState {
            store: Some(store.clone()),
            current,
        };
        if mode == WebTlsMode::HttpsOnly {
            if let Some(error) = error {
                return Err(format!("Phone & tablet page: {error}"));
            }
        }
    }
    let (shutdown, shutdown_rx) = watch::channel(false);
    // The running server re-checks the certificate every few hours: a new
    // address or a near-expiry certificate is replaced here, so new
    // connections pick the new one up without a restart.
    if app
        .tls
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .store
        .is_some()
    {
        let refresh_app = app.clone();
        let mut refresh_rx = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(CERT_REFRESH);
            loop {
                tokio::select! {
                    _ = refresh_rx.changed() => break,
                    _ = tick.tick() => {
                        let store = refresh_app
                            .tls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .store
                            .clone();
                        let Some(store) = store else { break };
                        match store.refresh() {
                            Ok(state) => {
                                let fingerprint = state.fingerprint.clone();
                                *refresh_app
                                    .tls
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner()) = TlsState {
                                    store: Some(store),
                                    current: Some(state),
                                };
                                super::set_tls_info(Some(super::TlsInfo {
                                    fingerprint: Some(fingerprint),
                                    warning: None,
                                }));
                            }
                            Err(error) => super::set_tls_info(Some(super::TlsInfo {
                                fingerprint: None,
                                warning: Some(error),
                            })),
                        }
                    }
                }
            }
        });
    }
    let task = tokio::spawn(accept_loop(app, listener, shutdown_rx));
    Ok(RunningServer {
        task,
        shutdown,
        port,
    })
}

fn bind(app: &App, port: u16) -> Result<(tokio::net::TcpListener, u16), String> {
    // A port released a moment ago can still answer EADDRINUSE for a brief
    // instant (a dying process's socket not fully gone); a few short retries
    // keep a fresh start from failing on that window. TIME_WAIT is no longer
    // one of those windows: the listener sets SO_REUSEADDR where that is safe
    // (see try_bind_ipv6), so a restart binds straight over the sockets the
    // previous instance left behind. Anything else is a real refusal and
    // reported as such.
    for attempt in 0..16 {
        match bind_once(app, port) {
            Ok(bound) => return Ok(bound),
            Err(error) => {
                if attempt < 15
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
                    )
                {
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                return Err(bind_message(port, &error));
            }
        }
    }
    unreachable!()
}

fn bind_once(app: &App, port: u16) -> Result<(tokio::net::TcpListener, u16), std::io::Error> {
    let listener = match app.bind_ip {
        // Tests and locked-down runs stay on the given address.
        Some(std::net::IpAddr::V4(ip)) => std::net::TcpListener::bind((ip, port))?,
        Some(std::net::IpAddr::V6(ip)) => std::net::TcpListener::bind((ip, port))?,
        None => match try_bind_ipv6(port) {
            Ok(listener) => listener,
            Err(error) => {
                // Only a stack without IPv6 falls back to the IPv4 wildcard; a
                // taken port or denied permission is reported, not retried.
                if ipv6_unsupported(&error) && port >= 1024 {
                    std::net::TcpListener::bind(("0.0.0.0", port))?
                } else {
                    return Err(error);
                }
            }
        },
    };
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    Ok((listener, port))
}

pub(crate) fn try_bind_ipv6(port: u16) -> Result<std::net::TcpListener, std::io::Error> {
    // pub(crate): the port-refusal test in web/tests.rs holds the port the
    // same way the server binds it, so the conflict is real on every
    // platform (a v4-only loopback holder does not conflict with this
    // dual-stack bind on Windows).
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::from(0)))?;
    socket.set_only_v6(false)?;
    // A restart must not wait out the TIME_WAIT sockets the previous instance
    // left on this port. On Linux those sockets only stop blocking a bind when
    // both the old and the new socket carried SO_REUSEADDR — and accepted
    // sockets inherit the option from their listener — so setting it here is
    // what makes the *next* restart fast. On macOS the binding socket alone is
    // enough. Windows must never set it: there SO_REUSEADDR lets a second
    // process steal the port from a live listener, so Windows keeps its
    // behaviour and reports the port as taken until the sockets expire.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    let address: SocketAddr = format!("[::]:{port}")
        .parse()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad address"))?;
    socket.bind(&address.into())?;
    socket.listen(128)?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

/// True only when the failure means "no IPv6 here", not "port taken" or
/// "permission denied", so the IPv4 fallback never masks a real problem.
/// The Winsock codes (Windows) are WSAEAFNOSUPPORT and WSAEADDRNOTAVAIL;
/// the others are the platforms' "network/address unavailable" errnos.
fn ipv6_unsupported(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        error.kind(),
        ErrorKind::Unsupported | ErrorKind::AddrNotAvailable
    ) || matches!(
        error.raw_os_error(),
        Some(92) | Some(47) | Some(97) | Some(192) | Some(10047) | Some(10049)
    )
}

/// Whether a bind error means "this port is already taken". On Windows a
/// bind over a **live** listener answers WSAEACCES (`PermissionDenied`)
/// instead of `EADDRINUSE`, and for the page's high home-network port the
/// two read the same to the user: the page runs as the user and has no
/// extra privilege to gain, so a Windows "permission" error on the port is
/// the port being taken. Taking the platform as an argument keeps the
/// mapping platform-independent and unit-testable on any OS (the AGENTS
/// rule: a local check that would have caught the Windows behaviour).
fn bind_error_is_in_use(error: &std::io::Error, on_windows: bool) -> bool {
    matches!(error.kind(), std::io::ErrorKind::AddrInUse)
        || (on_windows && matches!(error.kind(), std::io::ErrorKind::PermissionDenied))
}

fn bind_message(port: u16, error: &std::io::Error) -> String {
    if bind_error_is_in_use(error, std::env::consts::OS == "windows") {
        format!("Phone & tablet page: port {port} is already in use.")
    } else if matches!(error.kind(), std::io::ErrorKind::PermissionDenied) {
        format!("Phone & tablet page: permission is needed for port {port}.")
    } else {
        "Phone & tablet page: the port could not be opened.".to_string()
    }
}

/// Everything one server instance needs. Shared by all connection tasks.
pub struct App {
    ctx: crate::state::SharedContext,
    runtime: Arc<WebRuntime>,
    videos: Arc<VideoService>,
    connections: AtomicUsize,
    events: AtomicUsize,
    /// Open Status API streams (`/api/v1/stream`), counted apart from the
    /// paired page's event streams.
    api_streams: AtomicUsize,
    /// The page snapshot shared by every client, rebuilt only when the state
    /// revision or the scheme moves. Holds `(revision, secure, snapshot)`.
    snap_cache: std::sync::Mutex<Option<(u64, PageDto)>>,
    /// Test hook: how many snapshots were actually built.
    built: AtomicUsize,
    /// Production binds the IPv6 wildcard with IPv4 mapped; tests and
    /// locked-down runs bind loopback.
    pub(crate) bind_ip: Option<IpAddr>,
    pub(crate) header_timeout: Duration,
    /// The gap between the event-stream heartbeats; production keeps the
    /// page's silence clock fed, tests shorten it.
    pub(crate) heart_interval: Duration,
    /// Test hook: replaces the safety-net timer of both streams (the 200 ms
    /// page tick, the status API's interval) so a test can prove a push came
    /// from the state-change wake and not from a timer.
    pub(crate) fallback_interval: Option<Duration>,
    /// Test hook: the status API producer rests this long after handling a
    /// message, so a test can make a stream fall behind on purpose.
    pub(crate) api_pause: Duration,
    /// Pairing outcomes, for the log: counts only, never a code or a token.
    pub(crate) pair_ok: std::sync::atomic::AtomicU64,
    pub(crate) pair_fail: std::sync::atomic::AtomicU64,
    /// The last logged page load per peer, rate-limited to once a minute so
    /// a reload storm does not fill the log.
    pub(crate) page_loads: std::sync::Mutex<std::collections::HashMap<IpAddr, std::time::Instant>>,
    /// The last logged refused connection, rate-limited the same way.
    pub(crate) page_refused: std::sync::Mutex<Option<std::time::Instant>>,
    /// The page's TLS state: the certificate store and what it last served.
    tls: std::sync::Mutex<TlsState>,
}

/// What one server instance holds for TLS: the store that makes and keeps
/// the certificate, and the certificate the current connections use.
struct TlsState {
    store: Option<Arc<cert::CertStore>>,
    current: Option<Arc<cert::CertState>>,
}

impl App {
    /// The certificate config the connection choice needs right now. Made on
    /// the spot when the listener started plain and the choice has since moved
    /// to HTTPS — a PC edit, or the device's own row: the mode is read per
    /// connection and the store is cheap, so neither waits for a restart and a
    /// device changing its own connection mode keeps its session and its
    /// reply. A failure is remembered like a success: the periodic re-check
    /// belongs to the start that made the store, and a store made here lives
    /// as long as the process.
    fn tls_config(&self) -> Option<Arc<cert::CertState>> {
        if self.ctx.effective_web_tls() == WebTlsMode::HttpOnly {
            return None;
        }
        let mut guard = self.tls.lock().unwrap_or_else(|e| e.into_inner());
        if guard.store.is_some() {
            return guard.current.clone();
        }
        let store = Arc::new(cert::CertStore::new(&self.ctx.data_dir));
        let (current, error) = match store.refresh() {
            Ok(state) => (Some(state), None),
            Err(error) => (None, Some(error.clone())),
        };
        super::set_tls_info(Some(super::TlsInfo {
            fingerprint: current.as_ref().map(|state| state.fingerprint.clone()),
            warning: error,
        }));
        *guard = TlsState {
            store: Some(store),
            current: current.clone(),
        };
        current
    }

    /// Refusals go to the log once a minute at most, with the reason and
    /// never the peer's address: a scan would otherwise fill the log.
    fn log_refused_once(&self) {
        let mut last = self.page_refused.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        if last
            .map(|t| now.duration_since(t).as_secs() < 60)
            .unwrap_or(false)
        {
            return;
        }
        *last = Some(now);
        self.ctx.logger.warn(
            "Phone & tablet page: refused a connection from a peer that is not on a private network",
        );
    }

    /// The first page load per peer, rate-limited to once a minute per
    /// address: enough to see that a phone reached the page, without a
    /// reload storm in the log. The address appears only as the project's
    /// private-address tag, never in full.
    fn log_page_load(&self, peer: IpAddr) {
        let mut map = self.page_loads.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        if map
            .get(&peer)
            .map(|t| now.duration_since(*t).as_secs() < 60)
            .unwrap_or(false)
        {
            return;
        }
        map.insert(peer, now);
        self.ctx.logger.info(format!(
            "Phone & tablet page: loaded from {}",
            net::log_peer_tag(peer)
        ));
    }

    pub fn new(
        ctx: crate::state::SharedContext,
        runtime: Arc<WebRuntime>,
        videos: Arc<VideoService>,
    ) -> Self {
        Self {
            ctx,
            runtime,
            videos,
            connections: AtomicUsize::new(0),
            events: AtomicUsize::new(0),
            api_streams: AtomicUsize::new(0),
            snap_cache: std::sync::Mutex::new(None),
            built: AtomicUsize::new(0),
            bind_ip: None,
            header_timeout: HEADER_TIMEOUT,
            heart_interval: HEARTBEAT,
            fallback_interval: None,
            api_pause: Duration::ZERO,
            pair_ok: std::sync::atomic::AtomicU64::new(0),
            pair_fail: std::sync::atomic::AtomicU64::new(0),
            page_loads: std::sync::Mutex::new(std::collections::HashMap::new()),
            page_refused: std::sync::Mutex::new(None),
            tls: std::sync::Mutex::new(TlsState {
                store: None,
                current: None,
            }),
        }
    }

    /// The current page snapshot for all clients: built at most once per state
    /// revision, and the state lock is not held while the cache is consulted.
    /// The settings model is not part of it — the page loads that from
    /// `/api/settings` when Settings is opened, not with every shot.
    pub fn current_snapshot(&self) -> PageDto {
        let rev = self.ctx.state_revision();
        if let Some((cached, dto)) = self
            .snap_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            if *cached == rev {
                return dto.clone();
            }
        }
        let dto = dto::snapshot(&self.ctx);
        self.built.fetch_add(1, Ordering::SeqCst);
        *self.snap_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((rev, dto.clone()));
        dto
    }

    /// The snapshot a client of this scheme may see: the cache stays shared
    /// and scheme-free, and the secure-only update card is blanked here for a
    /// plain-HTTP connection instead (K1). The handoff link's condition rides
    /// along: whether this server can also be reached over HTTPS right now.
    pub fn snapshot_for(&self, secure: bool) -> PageDto {
        let mut dto = self.current_snapshot();
        dto.https_available = self.https_available();
        if !secure {
            dto.update = dto::UpdateDto::hidden();
        }
        dto
    }

    /// Whether the page can offer its "continue over HTTPS" handoff: the
    /// connection choice is not HTTP-only and a certificate is available, so
    /// the HTTPS half of the port actually answers. Made per request, never
    /// cached, because the choice and the certificate can move under a live
    /// page.
    fn https_available(&self) -> bool {
        if self.ctx.effective_web_tls() == WebTlsMode::HttpOnly {
            return false;
        }
        self.tls_config().is_some()
    }

    /// How many snapshots were built (test hook).
    #[cfg(test)]
    pub fn snapshots_built(&self) -> usize {
        self.built.load(Ordering::SeqCst)
    }
}

async fn accept_loop(
    app: Arc<App>,
    listener: tokio::net::TcpListener,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut builder = auto::Builder::new(TokioExecutor::new());
    {
        let mut http1 = builder.http1();
        http1
            .timer(TokioTimer::new())
            .header_read_timeout(app.header_timeout)
            .max_headers(64)
            .max_buf_size(16 * 1024);
    }
    let builder = builder.http1_only();
    let mut connections: Vec<JoinHandle<()>> = Vec::new();
    loop {
        connections.retain(|handle| !handle.is_finished());
        tokio::select! {
            biased;
            _ = shutdown.changed() => break,
            accepted = listener.accept() => {
                // A failing accept must not spin the loop.
                let Ok((stream, peer)) = accepted else {
                    tokio::time::sleep(ACCEPT_RETRY).await;
                    continue;
                };
                // One canonical address before anything looks at it: the
                // rules, the log tag, the rate keys and the handoff's address
                // binding must not tell an IPv4-mapped peer and its IPv4 form
                // apart (the same phone, two reports of it).
                let peer_ip = net::normalize_peer(peer.ip());
                if !net::allowed_peer(peer_ip) {
                    app.log_refused_once();
                    continue;
                }
                if app.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    app.connections.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let app = app.clone();
                let builder = builder.clone();
                let handle = tokio::spawn(async move {
                    let _guard = ConnectionGuard(app.clone());
                    // One port, two schemes: the first byte decides. A
                    // connection that never becomes readable, or whose TLS
                    // fails, is dropped here without touching the page.
                    let Some((stream, secure)) = upgrade(&app, stream).await else {
                        return;
                    };
                    let service = Router {
                        app: app.clone(),
                        peer: peer_ip,
                        secure,
                    };
                    let _ = builder.serve_connection(TokioIo::new(stream), service).await;
                });
                connections.push(handle);
            }
        }
    }
    for handle in connections {
        handle.abort();
    }
}

struct ConnectionGuard(Arc<App>);
impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The page a plain-HTTP request gets when the choice is HTTPS only: a short
/// hint, no session, no settings, no data of any kind.
const HTTPS_HINT: &str = "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width, initial-scale=1'><title>HTTPS only</title><p style='font:16px system-ui;padding:24px'>This page is set to HTTPS only. Open the https:// address of the page instead.</p>";

/// One port, two schemes. The first byte of a connection decides: 0x16 is a
/// TLS handshake and gets one; anything else is plain HTTP. The peek is
/// bounded by the handshake budget, so a garbage or a stalled client cannot
/// hold a connection slot, and both schemes run inside the same limits.
async fn upgrade(app: &Arc<App>, stream: tokio::net::TcpStream) -> Option<(Stream, bool)> {
    // The mode and the certificate are read per connection: a listener that
    // started plain serves HTTPS as soon as the choice moves to it, and one
    // that started with a certificate drops it the moment the choice moves
    // away, neither waiting for a restart.
    let config = app.tls_config();
    if config.is_none() {
        return Some((Stream::Plain(stream), false));
    }
    let mut first = [0u8; 1];
    let Ok(Ok(1)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.peek(&mut first)).await else {
        return None;
    };
    if first[0] != 0x16 {
        return Some((Stream::Plain(stream), false));
    }
    let acceptor = tokio_rustls::TlsAcceptor::from(config.unwrap().config.clone());
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => Some((Stream::Tls(Box::new(tls)), true)),
        _ => None,
    }
}

/// The two halves of one accepted connection.
enum Stream {
    Plain(tokio::net::TcpStream),
    // Boxed: the TLS stream is much larger than a plain socket, and the
    // enum lives in every connection task.
    Tls(Box<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>),
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match &mut *self {
            Stream::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Stream::Tls(tls) => Pin::new(tls.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match &mut *self {
            Stream::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Stream::Tls(tls) => Pin::new(tls.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match &mut *self {
            Stream::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Stream::Tls(tls) => Pin::new(tls.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match &mut *self {
            Stream::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Stream::Tls(tls) => Pin::new(tls.as_mut()).poll_shutdown(cx),
        }
    }
}

#[derive(Clone)]
struct Router {
    app: Arc<App>,
    peer: IpAddr,
    /// Whether this connection arrived over TLS: the cookie, the Origin
    /// check and the HTTPS-only values all follow it, never a header.
    secure: bool,
}

impl hyper::service::Service<Request<Incoming>> for Router {
    type Response = Response<Body>;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Body>, Self::Error>> + Send>>;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        let router = self.clone();
        Box::pin(async move { Ok(router.respond(req).await) })
    }
}

impl Router {
    async fn respond(self, req: Request<Incoming>) -> Response<Body> {
        let method = req.method().clone();
        if !net::host_allowed(req.headers()) {
            self.app
                .ctx
                .logger
                .warn("Phone & tablet page: refused a request whose Host is not this computer's");
            return error(
                &method,
                StatusCode::FORBIDDEN,
                "This address cannot open the phone or tablet page.",
            );
        }
        // HTTPS only: a plain-HTTP request gets the hint and nothing else —
        // no session, no settings, no data. An API call gets a non-200 status
        // so the phone never reads the hint as a successful action (a 200 on a
        // POST made the page act as if the change had landed).
        let path = req.uri().path().to_string();
        if !self.secure && self.app.ctx.effective_web_tls() == WebTlsMode::HttpsOnly {
            if path.starts_with("/api/") {
                return error(
                    &method,
                    StatusCode::FORBIDDEN,
                    "This page is set to HTTPS only. Open the https:// address of the page instead.",
                );
            }
            return static_response(&method, "text/html; charset=utf-8", HTTPS_HINT);
        }
        if path.contains("..") || path.contains('%') {
            return error(
                &method,
                StatusCode::BAD_REQUEST,
                "That address is not valid.",
            );
        }
        if path == "/" && matches!(method, Method::GET | Method::HEAD) {
            self.app.log_page_load(self.peer);
            // The boot check's hold: one invisible resource the test makes
            // slow, so the asynchronous boot finishes before the browser's
            // screenshot fires. Off unless the test turns it on.
            let hold = self.app.ctx.boot_hold_ms.load(Ordering::SeqCst);
            if hold > 0 {
                let html = INDEX_HTML.replace(
                    "</body>",
                    "<img src=\"/__hold\" alt=\"\" style=\"position:absolute;opacity:0;pointer-events:none;width:1px;height:1px\"></body>",
                );
                return static_response(&method, "text/html; charset=utf-8", &html);
            }
            return static_response(&method, "text/html; charset=utf-8", INDEX_HTML);
        }
        if path == "/__hold" && matches!(method, Method::GET | Method::HEAD) {
            let hold = self.app.ctx.boot_hold_ms.load(Ordering::SeqCst);
            if hold > 0 {
                tokio::time::sleep(Duration::from_millis(hold)).await;
            }
            return static_response(&method, "image/svg+xml", "");
        }
        if path == "/app.css" && matches!(method, Method::GET | Method::HEAD) {
            return static_response(&method, "text/css; charset=utf-8", APP_CSS);
        }
        if path == "/boot-error.js" && matches!(method, Method::GET | Method::HEAD) {
            return static_response(&method, "text/javascript; charset=utf-8", BOOT_ERROR_JS);
        }
        if path == "/app.js" && matches!(method, Method::GET | Method::HEAD) {
            return static_response(&method, "text/javascript; charset=utf-8", APP_JS);
        }
        if path == "/icon.png" && matches!(method, Method::GET | Method::HEAD) {
            return binary_static_response(&method, APP_ICON);
        }
        if path == "/api/pair" {
            if method != Method::POST {
                return error(&method, StatusCode::METHOD_NOT_ALLOWED, "Use POST to pair.");
            }
            return self.pair(req).await;
        }
        if path == "/api/handoff" {
            if method != Method::POST {
                return error(
                    &method,
                    StatusCode::METHOD_NOT_ALLOWED,
                    "Use POST for the handoff.",
                );
            }
            return self.handoff(req).await;
        }
        // The read-only Status API: it rides the page's port but never its
        // pairing — no cookie, no code, no Origin check — and it exists only
        // while the page itself runs (with the page off there is no listener
        // at all) and its own switch is on. With the switch off these
        // addresses answer 404, like every other address the page does not
        // know. Read-only: GET only, everything else is refused.
        if path == "/api/v1/status" || path == "/api/v1/stream" {
            if !self.app.ctx.get_settings().web.status_api {
                return error(
                    &method,
                    StatusCode::NOT_FOUND,
                    "That address is not on the phone or tablet page.",
                );
            }
            if method != Method::GET {
                return error(
                    &method,
                    StatusCode::METHOD_NOT_ALLOWED,
                    "The status API is read-only: use GET.",
                );
            }
            return if path == "/api/v1/status" {
                self.status()
            } else {
                self.status_stream()
            };
        }
        if !self.authorized(req.headers()) {
            return error(&method, StatusCode::UNAUTHORIZED, "Pair this device first.");
        }
        match path.as_str() {
            "/api/state" if method == Method::GET || method == Method::HEAD => {
                let snapshot = json!(self.app.snapshot_for(self.secure));
                let mut response = json_response(&method, StatusCode::OK, &snapshot);
                // Renew the session cookie while the device is in use.
                if let Some(token) = cookie_token(req.headers(), cookie_name(self.secure)) {
                    if let Ok(value) =
                        HeaderValue::from_str(&session_cookie_value(self.secure, &token))
                    {
                        response
                            .headers_mut()
                            .insert(hyper::header::SET_COOKIE, value);
                    }
                }
                response
            }
            // The settings model on its own: the page loads it when Settings
            // is opened and while it is open, not with every shot.
            "/api/settings" if method == Method::GET || method == Method::HEAD => {
                // The boot check counts these: a page that booted asks.
                self.app.ctx.settings_fetches.fetch_add(1, Ordering::SeqCst);
                let settings = json!(dto::settings_snapshot(&self.app.ctx, self.secure));
                json_response(&method, StatusCode::OK, &settings)
            }
            "/events" if method == Method::GET => self.events(req.headers()),
            "/api/action" if method == Method::POST => self.action(req).await,
            _ if path.starts_with("/api/video/")
                && (method == Method::GET || method == Method::HEAD) =>
            {
                let query = req.uri().query().unwrap_or_default();
                let retry = query.split('&').any(|p| p == "retry=1");
                // The page says only which of the two copies it would like;
                // the server decides what a source can actually be.
                let hevc = query.split('&').any(|p| p == "hevc=1");
                self.video(&method, &path, req.headers(), retry, hevc).await
            }
            _ => error(
                &method,
                StatusCode::NOT_FOUND,
                "That address is not on the phone or tablet page.",
            ),
        }
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        let Some(token) = cookie_token(headers, cookie_name(self.secure)) else {
            return false;
        };
        self.app.runtime.authenticate(&token, self.secure)
    }

    async fn pair(self, req: Request<Incoming>) -> Response<Body> {
        let method = Method::POST;
        if !post_json(req.headers()) {
            return error(
                &method,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Pairing must be a JSON POST from this page.",
            );
        }
        if !net::origin_allowed(req.headers(), self.secure) {
            self.app
                .ctx
                .logger
                .warn("Phone & tablet page: refused a request whose Origin is not this page's");
            return error(
                &method,
                StatusCode::FORBIDDEN,
                "That request came from another site.",
            );
        }
        let Ok(body) = read_json_body(req).await else {
            return error(
                &method,
                StatusCode::BAD_REQUEST,
                "That pairing request is not valid.",
            );
        };
        let request: PairRequest = serde_json::from_value(body).unwrap_or(PairRequest {
            code: String::new(),
            device: None,
        });
        match self.app.runtime.pair(
            request.code.trim(),
            self.peer,
            request.device.as_deref(),
            self.secure,
        ) {
            super::runtime::PairOutcome::Paired(token) => {
                let total = self.app.pair_ok.fetch_add(1, Ordering::SeqCst) + 1;
                self.app.ctx.logger.info(format!(
                    "Phone & tablet page: pairing succeeded ({total} total)"
                ));
                let mut response = json_response(&method, StatusCode::OK, &json!({ "ok": true }));
                if let Ok(value) = HeaderValue::from_str(&session_cookie_value(self.secure, &token))
                {
                    response
                        .headers_mut()
                        .insert(hyper::header::SET_COOKIE, value);
                }
                response
            }
            super::runtime::PairOutcome::WrongCode | super::runtime::PairOutcome::Expired => {
                let total = self.app.pair_fail.fetch_add(1, Ordering::SeqCst) + 1;
                self.app.ctx.logger.warn(format!(
                    "Phone & tablet page: pairing refused, wrong or expired code ({total} total)"
                ));
                error(
                    &method,
                    StatusCode::UNAUTHORIZED,
                    "This code is wrong or has expired.",
                )
            }
            super::runtime::PairOutcome::Limited(left) => {
                let total = self.app.pair_fail.fetch_add(1, Ordering::SeqCst) + 1;
                self.app.ctx.logger.warn(format!(
                    "Phone & tablet page: pairing refused, too many wrong codes ({total} total)"
                ));
                let mut response = error(
                    &method,
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many wrong codes. Wait before trying again.",
                );
                if let Ok(value) = HeaderValue::from_str(&left.as_secs().to_string()) {
                    response.headers_mut().insert("retry-after", value);
                }
                response
            }
        }
    }

    /// The handoff, one path two schemes: over plain HTTP an authenticated
    /// session asks for a one-time code to continue over HTTPS; over HTTPS the
    /// page spends such a code for a Secure session on the same device record.
    /// Both come from the page itself (the Origin check), and neither the code
    /// nor the token ever reaches the log.
    async fn handoff(self, req: Request<Incoming>) -> Response<Body> {
        let method = Method::POST;
        if !post_json(req.headers()) {
            return error(
                &method,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "The handoff must be a JSON POST from this page.",
            );
        }
        if !net::origin_allowed(req.headers(), self.secure) {
            self.app.ctx.logger.warn(
                "Phone & tablet page: refused a handoff request whose Origin is not this page's",
            );
            return error(
                &method,
                StatusCode::FORBIDDEN,
                "That request came from another site.",
            );
        }
        // The plain-HTTP session rides the cookie; read it before the body
        // consumes the request. The HTTPS side spends a code from the body.
        let session_token = (!self.secure)
            .then(|| cookie_token(req.headers(), cookie_name(false)))
            .flatten();
        let Ok(body) = read_json_body(req).await else {
            return error(
                &method,
                StatusCode::BAD_REQUEST,
                "That handoff request is not valid.",
            );
        };
        if self.secure {
            self.handoff_exchange(&method, &body)
        } else {
            self.handoff_issue(&method, session_token.as_deref())
        }
    }

    /// The plain-HTTP half: the signed-in device asks for its one-time code.
    fn handoff_issue(&self, method: &Method, token: Option<&str>) -> Response<Body> {
        let Some(token) = token else {
            return error(method, StatusCode::UNAUTHORIZED, "Pair this device first.");
        };
        match self.app.runtime.issue_handoff(token, self.peer) {
            Ok(code) => {
                // The code is the answer, and nothing about it is logged.
                self.app
                    .ctx
                    .logger
                    .info("Phone & tablet page: handoff code issued for a secure sign-in");
                json_response(method, StatusCode::OK, &json!({ "code": code }))
            }
            Err(HandoffError::NotAuthorized) => {
                error(method, StatusCode::UNAUTHORIZED, "Pair this device first.")
            }
            Err(HandoffError::Limited(left)) => self.handoff_limited(method, left),
            Err(_) => error(
                method,
                StatusCode::BAD_REQUEST,
                "The handoff is not available.",
            ),
        }
    }

    /// The HTTPS half: the page spends its code for a Secure session on the
    /// same device record, and the cookie carries it.
    fn handoff_exchange(&self, method: &Method, body: &Value) -> Response<Body> {
        let code = body.get("code").and_then(Value::as_str).unwrap_or("");
        match self.app.runtime.exchange_handoff(code.trim(), self.peer) {
            Ok(token) => {
                self.app
                    .ctx
                    .logger
                    .info("Phone & tablet page: handoff exchanged for a secure session");
                let mut response = json_response(method, StatusCode::OK, &json!({ "ok": true }));
                if let Ok(value) = HeaderValue::from_str(&session_cookie_value(true, &token)) {
                    response
                        .headers_mut()
                        .insert(hyper::header::SET_COOKIE, value);
                }
                response
            }
            Err(HandoffError::Expired) | Err(HandoffError::Invalid) => {
                self.app
                    .ctx
                    .logger
                    .warn("Phone & tablet page: handoff refused, the code is expired or spent");
                error(
                    method,
                    StatusCode::UNAUTHORIZED,
                    "That link has expired or was already used.",
                )
            }
            Err(HandoffError::Limited(left)) => self.handoff_limited(method, left),
            Err(HandoffError::NotAuthorized) => {
                error(method, StatusCode::UNAUTHORIZED, "Pair this device first.")
            }
        }
    }

    fn handoff_limited(&self, method: &Method, left: Duration) -> Response<Body> {
        self.app
            .ctx
            .logger
            .warn("Phone & tablet page: handoff refused, too many attempts");
        let mut response = error(
            method,
            StatusCode::TOO_MANY_REQUESTS,
            "Too many attempts. Wait before trying again.",
        );
        if let Ok(value) = HeaderValue::from_str(&left.as_secs().to_string()) {
            response.headers_mut().insert("retry-after", value);
        }
        response
    }

    async fn action(self, req: Request<Incoming>) -> Response<Body> {
        let method = Method::POST;
        if !post_json(req.headers()) {
            return error(
                &method,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Actions must be a JSON POST from this page.",
            );
        }
        if !net::origin_allowed(req.headers(), self.secure) {
            self.app
                .ctx
                .logger
                .warn("Phone & tablet page: refused a request whose Origin is not this page's");
            return error(
                &method,
                StatusCode::FORBIDDEN,
                "That request came from another site.",
            );
        }
        let Ok(body) = read_json_body(req).await else {
            return error(
                &method,
                StatusCode::BAD_REQUEST,
                "That action is not valid.",
            );
        };
        let action: Action = match serde_json::from_value(body) {
            Ok(action) => action,
            Err(_) => {
                return error(
                    &method,
                    StatusCode::BAD_REQUEST,
                    "That action is not on the phone or tablet page.",
                )
            }
        };
        if self.app.runtime.take_refuse() {
            // Test hook: stands in for a refusal from a stale control list.
            return error(&method, StatusCode::CONFLICT, "That change was refused.");
        }
        match actions::apply(&self.app.ctx, action, self.secure) {
            Ok(()) => json_response(&method, StatusCode::OK, &json!({ "ok": true })),
            Err(Refusal { status, message }) => {
                let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
                error(&method, status, &message)
            }
        }
    }

    fn events(self, headers: &HeaderMap) -> Response<Body> {
        if self.app.events.fetch_add(1, Ordering::SeqCst) >= MAX_EVENT_STREAMS {
            self.app.events.fetch_sub(1, Ordering::SeqCst);
            return error(
                &Method::GET,
                StatusCode::SERVICE_UNAVAILABLE,
                "Too many phones or tablets are open.",
            );
        }
        // The token stays in the producer task only; it is never logged.
        let Some(token) = cookie_token(headers, cookie_name(self.secure)) else {
            self.app.events.fetch_sub(1, Ordering::SeqCst);
            return error(
                &Method::GET,
                StatusCode::UNAUTHORIZED,
                "Pair this device first.",
            );
        };
        let last = self.app.snapshot_for(self.secure);
        self.app.ctx.logger.info(format!(
            "Phone & tablet page: event stream opened from {}",
            net::log_peer_tag(self.peer)
        ));
        let initial = format!(
            "event: snapshot\ndata: {}\n\n",
            serde_json::to_string(&last).unwrap_or_else(|_| "{}".to_string())
        );
        let state = EventState {
            app: self.app.clone(),
            secure: self.secure,
            token,
            generation: self.app.runtime.generation(),
            last,
            // None = "the cached revision is unknown": the producer checks once
            // at start, so a change between the snapshot and the spawn is sent.
            seen_rev: None,
            state_timer: {
                let every = self.app.fallback_interval.unwrap_or(STATE_INTERVAL);
                tokio::time::interval_at(tokio::time::Instant::now() + every, every)
            },
            heart_timer: tokio::time::interval_at(
                tokio::time::Instant::now() + self.app.heart_interval,
                self.app.heart_interval,
            ),
            _guard: EventGuard {
                app: self.app.clone(),
                tag: net::log_peer_tag(self.peer),
            },
        };
        let (tx, rx) = mpsc::channel::<Frame<Bytes>>(4);
        tokio::spawn(event_producer(state, tx));
        let updates = unfold(rx, |mut rx| async move {
            rx.recv().await.map(|frame| (Ok(frame), rx))
        });
        let body = StreamBody::new(
            futures::stream::once(async move {
                Ok::<Frame<Bytes>, std::convert::Infallible>(Frame::data(Bytes::from(initial)))
            })
            .chain(updates),
        );
        let mut response = Response::new(BodyExt::boxed(body));
        *response.status_mut() = StatusCode::OK;
        common_headers(response.headers_mut());
        response.headers_mut().insert(
            hyper::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        response.headers_mut().insert(
            hyper::header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
        response
    }

    /// `GET /api/v1/status`: the whole status document, no pairing, no
    /// cookie. `Access-Control-Allow-Origin: *` is the point of the API —
    /// any app on the network may read it — and the document itself carries
    /// nothing personal, so an open read is safe.
    fn status(self) -> Response<Body> {
        let snapshot = super::status_api::status_json(&self.app.ctx);
        let mut response = json_response(&Method::GET, StatusCode::OK, &snapshot);
        response.headers_mut().insert(
            hyper::header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        response
    }

    /// `GET /api/v1/stream`: the same document as Server-Sent Events — one
    /// `status` event at once, then, event-driven, a `status` event, a `shot`
    /// event and the typed envelope events on every change, with a comment
    /// keep-alive in the quiet. Its own cap, apart from the paired
    /// page's event streams.
    fn status_stream(self) -> Response<Body> {
        if self.app.api_streams.fetch_add(1, Ordering::SeqCst) >= MAX_API_STREAMS {
            self.app.api_streams.fetch_sub(1, Ordering::SeqCst);
            return error(
                &Method::GET,
                StatusCode::SERVICE_UNAVAILABLE,
                "Too many status API streams are open.",
            );
        }
        // The peer's address stays in the log's private-address words only.
        self.app.ctx.logger.info(format!(
            "Phone & tablet page: status API stream opened from {}",
            net::log_peer_tag(self.peer)
        ));
        // Subscribed before the first look: a change in between is caught by
        // the first message or the safety-net check.
        let (rx, listen) = self.app.ctx.subscribe_api_events();
        let initial_parts = super::status_api::parts(&self.app.ctx);
        let initial_sections: Vec<Value> = initial_parts
            .sections
            .iter()
            .map(|(_, _, v)| v.clone())
            .collect();
        let initial = initial_parts.status;
        let interval = api_stream_interval(&self.app.ctx);
        // Missed ticks are delayed, not burst: a producer that fell behind (a
        // stalled send, a busy frame) must not fire a burst of ticks the
        // moment it wakes — one event per interval, always.
        let every = self.app.fallback_interval.unwrap_or(interval);
        let mut state_timer = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        state_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let state = ApiStreamState {
            app: self.app.clone(),
            secure: self.secure,
            // The comparison starts at the document the client is about to
            // receive, so the first event is the first real change.
            last: without_time(&initial),
            last_shot: initial.get("lastShot").cloned(),
            sections: initial_sections,
            seq: 0,
            rx,
            state_timer,
            state_interval: interval,
            heart_timer: tokio::time::interval_at(
                tokio::time::Instant::now() + self.app.heart_interval,
                self.app.heart_interval,
            ),
            _listen: listen,
            _guard: ApiStreamGuard {
                app: self.app.clone(),
                tag: net::log_peer_tag(self.peer),
            },
        };
        let (tx, rx) = mpsc::channel::<Frame<Bytes>>(4);
        tokio::spawn(api_stream_producer(state, tx));
        let updates = unfold(rx, |mut rx| async move {
            rx.recv().await.map(|frame| (Ok(frame), rx))
        });
        let initial_frame = format!(
            "event: status\ndata: {}\n\n",
            serde_json::to_string(&initial).unwrap_or_else(|_| "{}".to_string())
        );
        let body = StreamBody::new(
            futures::stream::once(async move {
                Ok::<Frame<Bytes>, std::convert::Infallible>(Frame::data(Bytes::from(
                    initial_frame,
                )))
            })
            .chain(updates),
        );
        let mut response = Response::new(BodyExt::boxed(body));
        *response.status_mut() = StatusCode::OK;
        common_headers(response.headers_mut());
        response.headers_mut().insert(
            hyper::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        response.headers_mut().insert(
            hyper::header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
        response.headers_mut().insert(
            hyper::header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        response
    }

    async fn video(
        self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        retry: bool,
        hevc: bool,
    ) -> Response<Body> {
        let mut parts = path.trim_start_matches("/api/video/").split('/');
        let (Some(id), Some(angle), None) = (parts.next(), parts.next(), parts.next()) else {
            return error(
                method,
                StatusCode::NOT_FOUND,
                "That video is not on the phone or tablet page.",
            );
        };
        let angle: u8 = match angle {
            "1" => 1,
            "2" => 2,
            _ => {
                return error(
                    method,
                    StatusCode::NOT_FOUND,
                    "That video is not on the phone or tablet page.",
                )
            }
        };
        let prepared = if retry {
            self.app.videos.retry(id, angle, hevc).await
        } else {
            self.app.videos.prepare(id, angle, hevc).await
        };
        match prepared {
            Clip::Ready(path, codec) => {
                let mut response =
                    serve_video(method, &path, headers.get(hyper::header::RANGE)).await;
                // Which copy was served, so the page can fall back once when
                // a device claimed HEVC and then failed to play it.
                response
                    .headers_mut()
                    .insert("x-mlm2pro-codec", HeaderValue::from_static(codec.label()));
                response
            }
            Clip::Preparing => error(
                method,
                StatusCode::SERVICE_UNAVAILABLE,
                "That video is still being prepared.",
            ),
            Clip::Failed(message) => error(method, StatusCode::UNPROCESSABLE_ENTITY, message),
        }
    }
}

#[derive(Deserialize)]
struct PairRequest {
    code: String,
    /// The device type the page worked out about itself (iphone, ipad,
    /// android, computer); anything else is stored as a computer.
    #[serde(default)]
    device: Option<String>,
}

async fn event_producer(mut state: EventState, tx: mpsc::Sender<Frame<Bytes>>) {
    // Counted as a listener for state-change wakes for as long as this runs.
    let app = state.app.clone();
    let _watch = app.ctx.watch_state_changes();
    state
        .state_timer
        .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let notify = state.app.runtime.notify();
        let renewed = notify.notified();
        // Created before the revision is read: a change in between wakes it.
        let changed = app.ctx.state_changed();
        let dirty = state.seen_rev != Some(state.app.ctx.state_revision());
        // When the client goes away (a reload drops the response body and with
        // it the receiver), end at once so the event slot is freed immediately.
        let closed = tx.closed();
        tokio::select! {
            _ = renewed => {
                if state.expired() { break; }
            }
            _ = closed => {
                break;
            }
            _ = async { if !dirty { changed.await } } => {
                // Something moved: send it after the settle. The only other
                // wait comes after the send, so changes right behind it merge
                // into the next patch.
                tokio::select! {
                    _ = tokio::time::sleep(SETTLE) => {}
                    _ = tx.closed() => { break; }
                }
                if !push_patch(&mut state, &tx).await { break; }
                tokio::select! {
                    _ = tokio::time::sleep(MERGE) => {}
                    _ = tx.closed() => { break; }
                }
            }
            _ = state.state_timer.tick() => {
                // The safety net: the same comparison on a timer, so nothing
                // can stall if a wake were ever missed.
                if !push_patch(&mut state, &tx).await { break; }
            }
            _ = state.heart_timer.tick() => {
                // A visible event, not a comment: the page's silence clock
                // listens for it, so a quiet page never reconnects while the
                // server is healthy.
                let frame = Frame::data(Bytes::from("event: ping\ndata: 1\n\n"));
                if !send_frame(&tx, frame).await { break; }
            }
        }
    }
}

/// One state check of a page stream: false when the stream must end. Sends a
/// patch only when the snapshot really differs from the last one sent.
async fn push_patch(state: &mut EventState, tx: &mpsc::Sender<Frame<Bytes>>) -> bool {
    if state.expired() {
        return false;
    }
    // Read before the snapshot is built: a change during the build leaves the
    // stream dirty, so the next round picks it up.
    state.seen_rev = Some(state.app.ctx.state_revision());
    let now = state.app.snapshot_for(state.secure);
    if now == state.last {
        return true;
    }
    let patch = json_patch(&state.last, &now);
    state.last = now;
    let data = serde_json::to_string(&patch).unwrap_or_else(|_| "{}".to_string());
    let frame = Frame::data(Bytes::from(format!("event: patch\ndata: {data}\n\n")));
    send_frame(tx, frame).await
}

/// Send one SSE frame, but never hang on a stalled client: a slow send closes
/// the stream instead of holding a slot forever.
async fn send_frame(tx: &mpsc::Sender<Frame<Bytes>>, frame: Frame<Bytes>) -> bool {
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, tx.send(frame)).await,
        Ok(Ok(()))
    )
}

struct EventState {
    app: Arc<App>,
    token: String,
    secure: bool,
    generation: u64,
    last: PageDto,
    /// The state revision the last comparison started from.
    seen_rev: Option<u64>,
    state_timer: tokio::time::Interval,
    heart_timer: tokio::time::Interval,
    _guard: EventGuard,
}

impl EventState {
    fn expired(&self) -> bool {
        self.app.runtime.generation() != self.generation
            || !self.app.runtime.authenticate(&self.token, self.secure)
            // HTTPS only: a stream that arrived over plain HTTP stops the moment
            // the choice moves to HTTPS-only, so it cannot keep carrying PageDto
            // in the clear. The producer re-checks this on every state tick, so
            // the stream closes promptly after the switch.
            || (!self.secure
                && self.app.ctx.effective_web_tls() == WebTlsMode::HttpsOnly)
    }
}

struct EventGuard {
    app: Arc<App>,
    /// Where the stream came from, in the log's private-address words.
    tag: String,
}
impl Drop for EventGuard {
    fn drop(&mut self) {
        self.app.events.fetch_sub(1, Ordering::SeqCst);
        // A client that is gone can never send the release: the held key
        // (if any) goes up here, so nothing stays down after a lost page.
        self.app.ctx.remote_release_all();
        self.app.ctx.logger.info(format!(
            "Phone & tablet page: event stream closed from {}",
            self.tag
        ));
    }
}

/// The configured Status API stream tick interval, clamped to the allowed
/// range. The range's minimum is above zero ([`crate::settings::STATUS_API_INTERVAL_MIN_MS`]),
/// so the clamped value is never zero and no fallback is needed.
fn api_stream_interval(ctx: &crate::state::SharedContext) -> Duration {
    let ms = ctx.get_settings().web.status_api_interval_ms;
    let clamped = ms.clamp(
        crate::settings::STATUS_API_INTERVAL_MIN_MS,
        crate::settings::STATUS_API_INTERVAL_MAX_MS,
    );
    Duration::from_millis(clamped)
}

/// The read-only Status API's stream producer. Event-driven: every state
/// change reaches it as one message from the context and is turned into
/// events at once — the old `status` document and `shot` event unchanged,
/// plus one typed envelope event per section that really changed. A timer at
/// the configured interval stays as a safety net (it sends only a real
/// difference too), a comment keep-alive covers the quiet. It ends when the
/// client goes, when the API's own switch goes off, or when a send stalls.
async fn api_stream_producer(mut state: ApiStreamState, tx: mpsc::Sender<Frame<Bytes>>) {
    loop {
        let notify = state.app.runtime.notify();
        let renewed = notify.notified();
        // When the client goes away (a reload drops the response body and
        // with it the receiver), end at once so the stream slot is freed.
        let closed = tx.closed();
        tokio::select! {
            _ = renewed => {
                if state.expired() { break; }
            }
            _ = closed => {
                break;
            }
            message = state.rx.recv() => {
                let mut lagged = match message {
                    Ok(_) => None,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => Some(n),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                // Stay out of the shot path's first moments (see SETTLE).
                tokio::time::sleep(SETTLE).await;
                // Whatever else is already waiting is part of the same look
                // at the state: no timer, no window, just no pointless repeat.
                loop {
                    match state.rx.try_recv() {
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                            lagged = Some(lagged.unwrap_or(0) + n);
                        }
                        Err(_) => break,
                    }
                }
                let ok = match lagged {
                    Some(missed) => api_resync(&mut state, &tx, missed).await,
                    None => api_check(&mut state, &tx).await,
                };
                if !ok { break; }
                if !state.app.api_pause.is_zero() {
                    tokio::time::sleep(state.app.api_pause).await;
                }
            }
            _ = state.state_timer.tick() => {
                // Re-arm immediately if the user changed the interval while
                // this stream was open — delayed ticks there too, so the new
                // interval never bursts after the change.
                let desired = api_stream_interval(&state.app.ctx);
                if desired != state.state_interval {
                    state.state_interval = desired;
                    let every = state.app.fallback_interval.unwrap_or(desired);
                    let mut timer = tokio::time::interval_at(
                        tokio::time::Instant::now() + every,
                        every,
                    );
                    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    state.state_timer = timer;
                }
                // The safety net: the same check on a timer.
                if !api_check(&mut state, &tx).await { break; }
            }
            _ = state.heart_timer.tick() => {
                // A comment keep-alive: no event, just keeping the path warm.
                let frame = Frame::data(Bytes::from(": keep-alive\n\n"));
                if !send_frame(&tx, frame).await {
                    break;
                }
            }
        }
    }
}

fn sse_frame(event: &str, data: &str) -> Frame<Bytes> {
    Frame::data(Bytes::from(format!("event: {event}\ndata: {data}\n\n")))
}

/// One typed envelope event.
async fn send_envelope(
    state: &mut ApiStreamState,
    tx: &mpsc::Sender<Frame<Bytes>>,
    event: &'static str,
    section: &str,
    data: Value,
) -> bool {
    state.seq += 1;
    let envelope = super::status_api::Envelope::new(state.seq, event, section, data);
    let json = serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".to_string());
    send_frame(tx, sse_frame(event, &json)).await
}

/// The stream missed messages: tell the client, give it the full status, and
/// then the current value of every typed section, so nothing stays unknown.
async fn api_resync(
    state: &mut ApiStreamState,
    tx: &mpsc::Sender<Frame<Bytes>>,
    missed: u64,
) -> bool {
    if state.expired() {
        return false;
    }
    if !send_envelope(
        state,
        tx,
        "resync",
        "resync",
        serde_json::json!({ "missed": missed }),
    )
    .await
    {
        return false;
    }
    api_check_inner(state, tx, true).await
}

/// One status check of an API stream: false when the stream must end.
async fn api_check(state: &mut ApiStreamState, tx: &mpsc::Sender<Frame<Bytes>>) -> bool {
    // The API's own switch or a move to HTTPS-only ends the stream.
    if state.expired() {
        return false;
    }
    api_check_inner(state, tx, false).await
}

/// Looks at the state once and sends what really changed: the `shot` event
/// for a new last shot, the typed envelope events for the sections that
/// moved, and the `status` document when it differs (the top-level clock
/// ignored). `everything` sends the full status and every section.
async fn api_check_inner(
    state: &mut ApiStreamState,
    tx: &mpsc::Sender<Frame<Bytes>>,
    everything: bool,
) -> bool {
    let parts = super::status_api::parts(&state.app.ctx);
    let now = parts.status;
    let now_shot = now.get("lastShot").cloned();
    // A shot's number and time are its identity on the wire: the document
    // carries no id or file name.
    let shot_fresh = match (&now_shot, &state.last_shot) {
        (Some(cur), Some(prev)) => {
            cur.get("number") != prev.get("number") || cur.get("time") != prev.get("time")
        }
        (Some(_), None) => true,
        (None, _) => false,
    };
    if shot_fresh {
        if let Some(shot) = &now_shot {
            let data = serde_json::to_string(shot).unwrap_or_else(|_| "{}".to_string());
            if !send_frame(tx, sse_frame("shot", &data)).await {
                return false;
            }
        }
    }
    let first = state.sections.is_empty();
    let mut next_sections = Vec::with_capacity(parts.sections.len());
    for (index, (event, section, value)) in parts.sections.into_iter().enumerate() {
        let changed = if event == "shot_event" {
            // The shot section follows the identity above.
            shot_fresh && !value.is_null()
        } else {
            everything || (!first && state.sections.get(index) != Some(&value))
        };
        if changed
            && !(everything && value.is_null())
            && !send_envelope(state, tx, event, section, value.clone()).await
        {
            return false;
        }
        next_sections.push(value);
    }
    state.sections = next_sections;
    // The change comparison ignores the top-level clock: it moves every tick,
    // and a moving clock is not a change.
    let now_body = without_time(&now);
    if everything || now_body != state.last {
        state.last = now_body;
        state.last_shot = now_shot;
        let data = serde_json::to_string(&now).unwrap_or_else(|_| "{}".to_string());
        if !send_frame(tx, sse_frame("status", &data)).await {
            return false;
        }
    }
    true
}

struct ApiStreamState {
    app: Arc<App>,
    secure: bool,
    /// The last status document sent, without its top-level clock.
    last: Value,
    /// The last `lastShot` document sent, for the shot event's identity.
    last_shot: Option<Value>,
    /// The typed sections as last looked at, in `status_api::parts` order;
    /// empty until the first look.
    sections: Vec<Value>,
    /// Counts the typed events sent on this stream.
    seq: u64,
    /// State-change messages from the context.
    rx: tokio::sync::broadcast::Receiver<u64>,
    state_timer: tokio::time::Interval,
    state_interval: Duration,
    heart_timer: tokio::time::Interval,
    _listen: crate::state::StateWatchGuard,
    _guard: ApiStreamGuard,
}

impl ApiStreamState {
    fn expired(&self) -> bool {
        api_stream_expired(
            self.app.ctx.get_settings().web.status_api,
            self.secure,
            self.app.ctx.effective_web_tls(),
        )
    }
}

fn api_stream_expired(status_api: bool, secure: bool, tls: WebTlsMode) -> bool {
    !status_api || (!secure && tls == WebTlsMode::HttpsOnly)
}

/// The status document without its top-level clock: the comparison a
/// change-driven stream makes.
fn without_time(value: &Value) -> Value {
    let mut copy = value.clone();
    if let Some(object) = copy.as_object_mut() {
        object.remove("time");
    }
    copy
}

struct ApiStreamGuard {
    app: Arc<App>,
    /// Where the stream came from, in the log's private-address words.
    tag: String,
}
impl Drop for ApiStreamGuard {
    fn drop(&mut self) {
        self.app.api_streams.fetch_sub(1, Ordering::SeqCst);
        self.app.ctx.logger.info(format!(
            "Phone & tablet page: status API stream closed from {}",
            self.tag
        ));
    }
}

/// The Set-Cookie value for a session token, renewed to the full lifetime so a
/// device in use never expires while the page is open.
fn session_cookie_value(secure: bool, token: &str) -> String {
    // The HTTPS cookie carries Secure and the __Host- name; the plain one
    // keeps working for bookmarks.
    let flags = if secure {
        "; HttpOnly; SameSite=Strict; Path=/; Secure; Max-Age="
    } else {
        "; HttpOnly; SameSite=Strict; Path=/; Max-Age="
    };
    format!(
        "{}={token}{flags}{}",
        cookie_name(secure),
        SESSION_TTL.as_secs()
    )
}

fn cookie_token(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookies = headers.get(hyper::header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|cookie| {
        let (key, value) = cookie.split_once('=')?;
        (key.trim() == name).then(|| value.trim().to_string())
    })
}

fn post_json(headers: &HeaderMap) -> bool {
    let Some(content_type) = headers
        .get(hyper::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    content_type
        .split(';')
        .next()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
}

async fn read_json_body(req: Request<Incoming>) -> Result<Value, ()> {
    let limited = Limited::new(req.into_body(), MAX_BODY_BYTES);
    let collected = tokio::time::timeout(BODY_TIMEOUT, limited.collect())
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    let bytes = collected.to_bytes();
    if bytes.len() > MAX_BODY_BYTES {
        return Err(());
    }
    serde_json::from_slice(&bytes).map_err(|_| ())
}

fn common_headers(headers: &mut HeaderMap) {
    let insert = |headers: &mut HeaderMap, name: &'static str, value: &'static str| {
        headers.insert(name, HeaderValue::from_static(value));
    };
    insert(
        headers,
        "content-security-policy",
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; media-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
    );
    insert(headers, "x-content-type-options", "nosniff");
    insert(headers, "x-frame-options", "DENY");
    insert(headers, "referrer-policy", "no-referrer");
    // Never cached: after an update the page must load its own new assets
    // (item K5), and a stale app.js must never outlive the app that serves it.
    insert(headers, "cache-control", "no-store");
}

fn error(method: &Method, status: StatusCode, message: &str) -> Response<Body> {
    let body = json!({ "error": message });
    let mut response = body_response(method, status, &body);
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    response
}

fn json_response(method: &Method, status: StatusCode, value: &Value) -> Response<Body> {
    body_response(method, status, value)
}

fn body_response(method: &Method, status: StatusCode, value: &Value) -> Response<Body> {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let mut response = if *method == Method::HEAD {
        Response::new(Full::new(Bytes::new()).boxed())
    } else {
        Response::new(Full::new(Bytes::from(bytes.clone())).boxed())
    };
    *response.status_mut() = status;
    common_headers(response.headers_mut());
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(value) = HeaderValue::from_str(&bytes.len().to_string()) {
        response
            .headers_mut()
            .insert(hyper::header::CONTENT_LENGTH, value);
    }
    response
}

fn static_response(method: &Method, content_type: &'static str, text: &str) -> Response<Body> {
    let bytes = text.as_bytes();
    let mut response = if *method == Method::HEAD {
        Response::new(Full::new(Bytes::new()).boxed())
    } else {
        Response::new(Full::new(Bytes::from(bytes.to_vec())).boxed())
    };
    *response.status_mut() = StatusCode::OK;
    common_headers(response.headers_mut());
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response
            .headers_mut()
            .insert(hyper::header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&bytes.len().to_string()) {
        response
            .headers_mut()
            .insert(hyper::header::CONTENT_LENGTH, value);
    }
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    response
}

fn binary_static_response(method: &Method, bytes: &[u8]) -> Response<Body> {
    let mut response = if *method == Method::HEAD {
        Response::new(Full::new(Bytes::new()).boxed())
    } else {
        Response::new(Full::new(Bytes::from(bytes.to_vec())).boxed())
    };
    *response.status_mut() = StatusCode::OK;
    common_headers(response.headers_mut());
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        HeaderValue::from_static("image/png"),
    );
    if let Ok(value) = HeaderValue::from_str(&bytes.len().to_string()) {
        response
            .headers_mut()
            .insert(hyper::header::CONTENT_LENGTH, value);
    }
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    response
}

#[derive(Debug, PartialEq, Eq)]
enum Range {
    Full,
    Bytes(u64, u64),
    Invalid,
}

fn parse_range(value: Option<&HeaderValue>, len: u64) -> Range {
    let Some(value) = value.and_then(|value| value.to_str().ok()) else {
        return Range::Full;
    };
    let Some(spec) = value.strip_prefix("bytes=") else {
        return Range::Full;
    };
    if spec.contains(',') || spec.len() > 40 {
        return Range::Full;
    }
    if let Some(suffix) = spec.strip_prefix('-') {
        let Ok(count) = suffix.parse::<u64>() else {
            return Range::Invalid;
        };
        if count == 0 || len == 0 {
            return Range::Invalid;
        }
        let start = len.saturating_sub(count);
        return Range::Bytes(start, len - 1);
    }
    let Some((start_text, end_text)) = spec.split_once('-') else {
        return Range::Full;
    };
    let Ok(start) = start_text.parse::<u64>() else {
        return Range::Invalid;
    };
    if start >= len {
        return Range::Invalid;
    }
    let end = if end_text.is_empty() {
        len - 1
    } else {
        match end_text.parse::<u64>() {
            Ok(end) if end >= start => end.min(len - 1),
            _ => return Range::Invalid,
        }
    };
    Range::Bytes(start, end)
}

async fn serve_video(
    method: &Method,
    path: &std::path::Path,
    range_header: Option<&HeaderValue>,
) -> Response<Body> {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return error(
            method,
            StatusCode::NOT_FOUND,
            "That video is no longer available.",
        );
    };
    let len = meta.len();
    let range = parse_range(range_header, len);
    let (status, start, end) = match range {
        Range::Full => (StatusCode::OK, 0, len.saturating_sub(1)),
        Range::Bytes(start, end) => (StatusCode::PARTIAL_CONTENT, start, end),
        Range::Invalid => {
            let mut response = error(
                method,
                StatusCode::RANGE_NOT_SATISFIABLE,
                "That video range is not valid.",
            );
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{len}")) {
                response
                    .headers_mut()
                    .insert(hyper::header::CONTENT_RANGE, value);
            }
            return response;
        }
    };
    let length = end.saturating_sub(start) + if len == 0 { 0 } else { 1 };
    let mut response = if *method == Method::HEAD || len == 0 {
        Response::new(Full::new(Bytes::new()).boxed())
    } else {
        match tokio::fs::File::open(path).await {
            Ok(file) => {
                use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
                let file = Arc::new(tokio::sync::Mutex::new(file));
                if start > 0
                    && file
                        .lock()
                        .await
                        .seek(std::io::SeekFrom::Start(start))
                        .await
                        .is_err()
                {
                    Response::new(Full::new(Bytes::new()).boxed())
                } else {
                    let remaining = Arc::new(AtomicU64::new(length));
                    let stream = unfold((file, remaining), |(file, remaining)| async move {
                        let left = remaining.load(Ordering::SeqCst);
                        if left == 0 {
                            return None;
                        }
                        let mut buf = vec![0_u8; VIDEO_CHUNK.min(left as usize)];
                        let read = file.lock().await.read(&mut buf).await;
                        match read {
                            Ok(0) | Err(_) => None,
                            Ok(read) => {
                                remaining.fetch_sub(read as u64, Ordering::SeqCst);
                                buf.resize(read, 0);
                                Some((Ok(Frame::data(Bytes::from(buf))), (file, remaining)))
                            }
                        }
                    });
                    Response::new(BodyExt::boxed(StreamBody::new(stream)))
                }
            }
            Err(_) => Response::new(Full::new(Bytes::new()).boxed()),
        }
    };
    *response.status_mut() = status;
    common_headers(response.headers_mut());
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        HeaderValue::from_static("video/mp4"),
    );
    response.headers_mut().insert(
        hyper::header::ACCEPT_RANGES,
        HeaderValue::from_static("bytes"),
    );
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        response
            .headers_mut()
            .insert(hyper::header::CONTENT_LENGTH, value);
    }
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{len}")) {
            response
                .headers_mut()
                .insert(hyper::header::CONTENT_RANGE, value);
        }
    }
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

pub(crate) fn json_patch(old: &PageDto, new: &PageDto) -> Value {
    let old = json!(old);
    let new = json!(new);
    let (Some(old), Some(new)) = (old.as_object(), new.as_object()) else {
        return new;
    };
    let mut patch = Map::new();
    for (key, value) in new {
        if old.get(key) != Some(value) {
            patch.insert(key.clone(), value.clone());
        }
    }
    Value::Object(patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_cover_full_single_and_suffix_requests() {
        assert_eq!(parse_range(None, 100), Range::Full);
        assert_eq!(
            parse_range(Some(&header("bytes=0-")), 100),
            Range::Bytes(0, 99)
        );
        assert_eq!(
            parse_range(Some(&header("bytes=10-19")), 100),
            Range::Bytes(10, 19)
        );
        assert_eq!(
            parse_range(Some(&header("bytes=90-200")), 100),
            Range::Bytes(90, 99)
        );
        assert_eq!(
            parse_range(Some(&header("bytes=-20")), 100),
            Range::Bytes(80, 99)
        );
        assert_eq!(
            parse_range(Some(&header("bytes=100-")), 100),
            Range::Invalid
        );
        assert_eq!(
            parse_range(Some(&header("bytes=50-10")), 100),
            Range::Invalid
        );
        assert_eq!(
            parse_range(Some(&header("bytes=0-,20-30")), 100),
            Range::Full
        );
    }

    fn header(value: &str) -> HeaderValue {
        HeaderValue::from_str(value).unwrap()
    }

    /// The IPv4 fallback covers a stack without IPv6 — on Windows that is a
    /// Winsock bind code, never a taken port or denied permission.
    #[test]
    fn the_ipv4_fallback_only_covers_a_missing_ipv6_stack() {
        use std::io::{Error, ErrorKind};
        // Windows: WSAEAFNOSUPPORT / WSAEADDRNOTAVAIL — no IPv6 here.
        assert!(ipv6_unsupported(&Error::from_raw_os_error(10047)));
        assert!(ipv6_unsupported(&Error::from_raw_os_error(10049)));
        // The portable kinds.
        assert!(ipv6_unsupported(&Error::new(ErrorKind::Unsupported, "x")));
        assert!(ipv6_unsupported(&Error::new(
            ErrorKind::AddrNotAvailable,
            "x"
        )));
        // A taken port or denied permission is not "no IPv6".
        assert!(!ipv6_unsupported(&Error::new(ErrorKind::AddrInUse, "x")));
        assert!(!ipv6_unsupported(&Error::new(
            ErrorKind::PermissionDenied,
            "x"
        )));
        // Windows: WSAEACCES — a permission problem, not a missing stack.
        assert!(!ipv6_unsupported(&Error::from_raw_os_error(10013)));
    }

    fn free_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        port
    }

    /// A restart must not wait out the sockets the previous instance left on
    /// the port. On Linux a TIME_WAIT socket stops blocking a bind only when
    /// both sides carried SO_REUSEADDR, and accepted sockets inherit the
    /// option from their listener — so setting it on the listener is what
    /// makes the *next* restart bind straight over the leftovers. (macOS
    /// exempts them for the binding socket alone.) The plain-bind contrast
    /// this test once made is not reliable across address families, so the
    /// leftovers are held open instead: the rebind below is the production
    /// path succeeding over a port that is genuinely still occupied.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_listener_rebinds_straight_over_the_sockets_a_restart_leaves() {
        let port = free_port();
        // One connection through the production path, closed the way a killed
        // app's connection is: the app side sends FIN first and the socket
        // ends up in TIME_WAIT on this port. It stays open until the end, so
        // the port is still occupied when the rebind is attempted.
        let listener = try_bind_ipv6(port).unwrap();
        let client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (server_side, _) = loop {
            match listener.accept() {
                Ok(pair) => break pair,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("accept failed: {error}"),
            }
        };
        server_side.shutdown(std::net::Shutdown::Write).unwrap();
        drop(client);
        drop(listener);
        // Let the close settle into TIME_WAIT, like a restart leaves it.
        std::thread::sleep(Duration::from_millis(300));

        // The production path rebinds at once over the occupied port.
        let rebound =
            try_bind_ipv6(port).expect("the listener must rebind over a restart's leftovers");
        drop(rebound);
        drop(server_side);
    }

    /// A live listener is a different matter: SO_REUSEADDR never steals a
    /// port, and the page must still report the port as in use. The report
    /// is platform-independent: Linux and macOS answer the bind with
    /// EADDRINUSE, Windows with WSAEACCES — the mapping above reads both as
    /// "already in use", which is what this test pins on every platform.
    #[test]
    fn a_live_listener_still_blocks_the_bind_and_stays_reported() {
        let port = free_port();
        let blocker = try_bind_ipv6(port).unwrap();
        let error = try_bind_ipv6(port).unwrap_err();
        assert!(bind_message(port, &error).contains("already in use"));
        drop(blocker);
    }

    /// The mapping itself, testable on any OS: "address in use" is in use
    /// everywhere; "permission denied" is in use only on Windows, where a
    /// live listener answers WSAEACCES and the page's high port has no
    /// privilege to gain. Elsewhere permission stays permission.
    #[test]
    fn the_bind_error_mapping_reads_windows_permission_as_in_use() {
        let in_use = std::io::Error::from(std::io::ErrorKind::AddrInUse);
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let other = std::io::Error::from(std::io::ErrorKind::Unsupported);
        assert!(bind_error_is_in_use(&in_use, true));
        assert!(bind_error_is_in_use(&in_use, false));
        assert!(bind_error_is_in_use(&denied, true));
        assert!(!bind_error_is_in_use(&denied, false));
        assert!(!bind_error_is_in_use(&other, true));
        assert!(!bind_error_is_in_use(&other, false));
        // And the production message follows the mapping: on Windows a
        // permission error on the port reads as "already in use".
        let message = bind_message(8099, &denied);
        let expected_in_use = std::env::consts::OS == "windows";
        assert_eq!(
            message.contains("already in use"),
            expected_in_use,
            "bind_message followed the platform mapping"
        );
    }

    #[test]
    fn api_stream_expires_on_plain_http_under_https_only() {
        assert!(!api_stream_expired(true, false, WebTlsMode::HttpOnly));
        assert!(api_stream_expired(true, false, WebTlsMode::HttpsOnly));
        assert!(!api_stream_expired(true, true, WebTlsMode::HttpsOnly));
        assert!(api_stream_expired(false, true, WebTlsMode::HttpOnly));
    }
}
