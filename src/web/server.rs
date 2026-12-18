//! The HTTP server itself: one small HTTP/1 listener, fixed routes, strict
//! checks and Server-Sent Events. It runs in its own Tokio task, away from the
//! backend's shot path.

use super::actions::{self, Action, Refusal};
use super::dto::{self, PageDto};
use super::net;
use super::runtime::{WebRuntime, COOKIE_NAME, SESSION_TTL};
use super::video::{Clip, VideoService};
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
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const INDEX_HTML: &str = include_str!("assets/index.html");
const APP_CSS: &str = include_str!("assets/app.css");
const APP_JS: &str = include_str!("assets/app.js");
const BOOT_ERROR_JS: &str = include_str!("assets/boot-error.js");
const APP_ICON: &[u8] = include_bytes!("../../assets/mlm2pro-bt-app.png");

const MAX_CONNECTIONS: usize = 64;
pub(crate) const MAX_EVENT_STREAMS: usize = 4;
const MAX_BODY_BYTES: usize = 8 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const BODY_TIMEOUT: Duration = Duration::from_secs(10);
const STATE_INTERVAL: Duration = Duration::from_millis(200);
const HEARTBEAT: Duration = Duration::from_secs(15);
/// A stalled client must not hold an event slot: give up on it after this.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// Pause after a failing accept so the loop cannot spin.
const ACCEPT_RETRY: Duration = Duration::from_millis(50);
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
    let (shutdown, shutdown_rx) = watch::channel(false);
    let task = tokio::spawn(accept_loop(app, listener, shutdown_rx));
    Ok(RunningServer {
        task,
        shutdown,
        port,
    })
}

fn bind(app: &App, port: u16) -> Result<(tokio::net::TcpListener, u16), String> {
    let listener = match app.bind_ip {
        // Tests and locked-down runs stay on the given address.
        Some(std::net::IpAddr::V4(ip)) => std::net::TcpListener::bind((ip, port))
            .map_err(|error| bind_message(port, &error))?,
        Some(std::net::IpAddr::V6(ip)) => std::net::TcpListener::bind((ip, port))
            .map_err(|error| bind_message(port, &error))?,
        None => match try_bind_ipv6(port) {
            Ok(listener) => listener,
            Err(error) => {
                // Only a stack without IPv6 falls back to the IPv4 wildcard; a
                // taken port or denied permission is reported, not retried.
                if ipv6_unsupported(&error) && port >= 1024 {
                    std::net::TcpListener::bind(("0.0.0.0", port))
                        .map_err(|_| bind_message(port, &error))?
                } else {
                    return Err(bind_message(port, &error));
                }
            }
        },
    };
    let port = listener
        .local_addr()
        .map_err(|_| "The phone or tablet page could not start.".to_string())?
        .port();
    listener
        .set_nonblocking(true)
        .map_err(|_| "The phone or tablet page could not start.".to_string())?;
    let listener = tokio::net::TcpListener::from_std(listener)
        .map_err(|_| "The phone or tablet page could not start.".to_string())?;
    Ok((listener, port))
}

fn try_bind_ipv6(port: u16) -> Result<std::net::TcpListener, std::io::Error> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::from(0)))?;
    socket.set_only_v6(false)?;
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
    ) || matches!(error.raw_os_error(), Some(92) | Some(47) | Some(97) | Some(192) | Some(10047) | Some(10049))
}

fn bind_message(port: u16, error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::AddrInUse => {
            format!("Phone & tablet page: port {port} is already in use.")
        }
        std::io::ErrorKind::PermissionDenied => {
            format!("Phone & tablet page: permission is needed for port {port}.")
        }
        _ => "Phone & tablet page: the port could not be opened.".to_string(),
    }
}

/// Everything one server instance needs. Shared by all connection tasks.
pub struct App {
    ctx: crate::state::SharedContext,
    runtime: Arc<WebRuntime>,
    videos: Arc<VideoService>,
    connections: AtomicUsize,
    events: AtomicUsize,
    /// The page snapshot shared by every client, rebuilt only when the state
    /// revision moves. Holds `(revision, snapshot)`.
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
    /// Pairing outcomes, for the log: counts only, never a code or a token.
    pub(crate) pair_ok: std::sync::atomic::AtomicU64,
    pub(crate) pair_fail: std::sync::atomic::AtomicU64,
    /// The last logged page load per peer, rate-limited to once a minute so
    /// a reload storm does not fill the log.
    pub(crate) page_loads: std::sync::Mutex<std::collections::HashMap<IpAddr, std::time::Instant>>,
    /// The last logged refused connection, rate-limited the same way.
    pub(crate) page_refused: std::sync::Mutex<Option<std::time::Instant>>,
}

impl App {
    /// Refusals go to the log once a minute at most, with the reason and
    /// never the peer's address: a scan would otherwise fill the log.
    fn log_refused_once(&self) {
        let mut last = self
            .page_refused
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
        let mut map = self
            .page_loads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        if map
            .get(&peer)
            .map(|t| now.duration_since(*t).as_secs() < 60)
            .unwrap_or(false)
        {
            return;
        }
        map.insert(peer, now);
        self.ctx
            .logger
            .info(format!("Phone & tablet page: loaded from {}", net::log_peer_tag(peer)));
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
            snap_cache: std::sync::Mutex::new(None),
            built: AtomicUsize::new(0),
            bind_ip: None,
            header_timeout: HEADER_TIMEOUT,
            heart_interval: HEARTBEAT,
            pair_ok: std::sync::atomic::AtomicU64::new(0),
            pair_fail: std::sync::atomic::AtomicU64::new(0),
            page_loads: std::sync::Mutex::new(std::collections::HashMap::new()),
            page_refused: std::sync::Mutex::new(None),
        }
    }

    /// The current page snapshot for all clients: built at most once per state
    /// revision, and the state lock is not held while the cache is consulted.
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
                if !net::allowed_peer(peer.ip()) {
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
                    let service = Router {
                        app: app.clone(),
                        peer: peer.ip(),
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

#[derive(Clone)]
struct Router {
    app: Arc<App>,
    peer: IpAddr,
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
            return error(&method, StatusCode::FORBIDDEN, "This address cannot open the phone or tablet page.");
        }
        let path = req.uri().path().to_string();
        if path.contains("..") || path.contains('%') {
            return error(&method, StatusCode::BAD_REQUEST, "That address is not valid.");
        }
        if path == "/" && matches!(method, Method::GET | Method::HEAD) {
            self.app.log_page_load(self.peer);
            return static_response(&method, "text/html; charset=utf-8", INDEX_HTML);
        }
        if path == "/app.css" && matches!(method, Method::GET | Method::HEAD) {
            return static_response(&method, "text/css; charset=utf-8", APP_CSS);
        }
        if path == "/boot-error.js" && matches!(method, Method::GET | Method::HEAD) {
            return static_response(
                &method,
                "text/javascript; charset=utf-8",
                BOOT_ERROR_JS,
            );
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
        if !self.authorized(req.headers()) {
            return error(&method, StatusCode::UNAUTHORIZED, "Pair this device first.");
        }
        match path.as_str() {
            "/api/state" if method == Method::GET || method == Method::HEAD => {
                let snapshot = json!(self.app.current_snapshot());
                let mut response = json_response(&method, StatusCode::OK, &snapshot);
                // Renew the session cookie while the device is in use.
                if let Some(token) = cookie_token(req.headers(), COOKIE_NAME) {
                    if let Ok(value) = HeaderValue::from_str(&session_cookie_value(&token)) {
                        response.headers_mut().insert(hyper::header::SET_COOKIE, value);
                    }
                }
                response
            }
            "/events" if method == Method::GET => self.events(req.headers()),
            "/api/action" if method == Method::POST => self.action(req).await,
            _ if path.starts_with("/api/video/")
                && (method == Method::GET || method == Method::HEAD) =>
            {
                let retry = req
                    .uri()
                    .query()
                    .is_some_and(|q| q.split('&').any(|p| p == "retry=1"));
                self.video(&method, &path, req.headers(), retry).await
            }
            _ => error(&method, StatusCode::NOT_FOUND, "That address is not on the phone or tablet page."),
        }
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        let Some(token) = cookie_token(headers, COOKIE_NAME) else {
            return false;
        };
        self.app.runtime.authenticate(&token)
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
        if !net::origin_allowed(req.headers()) {
            self.app
                .ctx
                .logger
                .warn("Phone & tablet page: refused a request whose Origin is not this page's");
            return error(&method, StatusCode::FORBIDDEN, "That request came from another site.");
        }
        let Ok(body) = read_json_body(req).await else {
            return error(&method, StatusCode::BAD_REQUEST, "That pairing request is not valid.");
        };
        let request: PairRequest = serde_json::from_value(body).unwrap_or(PairRequest {
            code: String::new(),
            device: None,
        });
        match self.app.runtime.pair(request.code.trim(), self.peer, request.device.as_deref()) {
            super::runtime::PairOutcome::Paired(token) => {
                let total = self
                    .app
                    .pair_ok
                    .fetch_add(1, Ordering::SeqCst)
                    + 1;
                self.app.ctx.logger.info(format!(
                    "Phone & tablet page: pairing succeeded ({total} total)"
                ));
                let mut response =
                    json_response(&method, StatusCode::OK, &json!({ "ok": true }));
                if let Ok(value) = HeaderValue::from_str(&session_cookie_value(&token)) {
                    response.headers_mut().insert(hyper::header::SET_COOKIE, value);
                }
                response
            }
            super::runtime::PairOutcome::WrongCode | super::runtime::PairOutcome::Expired => {
                let total = self
                    .app
                    .pair_fail
                    .fetch_add(1, Ordering::SeqCst)
                    + 1;
                self.app.ctx.logger.warn(format!(
                    "Phone & tablet page: pairing refused, wrong or expired code ({total} total)"
                ));
                error(
                    &method,
                    StatusCode::UNAUTHORIZED,
                    "That code is not correct any more. Ask for a new one.",
                )
            }
            super::runtime::PairOutcome::Limited(left) => {
                let total = self
                    .app
                    .pair_fail
                    .fetch_add(1, Ordering::SeqCst)
                    + 1;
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

    async fn action(self, req: Request<Incoming>) -> Response<Body> {
        let method = Method::POST;
        if !post_json(req.headers()) {
            return error(
                &method,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Actions must be a JSON POST from this page.",
            );
        }
        if !net::origin_allowed(req.headers()) {
            self.app
                .ctx
                .logger
                .warn("Phone & tablet page: refused a request whose Origin is not this page's");
            return error(&method, StatusCode::FORBIDDEN, "That request came from another site.");
        }
        let Ok(body) = read_json_body(req).await else {
            return error(&method, StatusCode::BAD_REQUEST, "That action is not valid.");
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
        match actions::apply(&self.app.ctx, action) {
            Ok(()) => json_response(&method, StatusCode::OK, &json!({ "ok": true })),
            Err(Refusal { status, message }) => {
                let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
                error(&method, status, message)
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
        let Some(token) = cookie_token(headers, COOKIE_NAME) else {
            self.app.events.fetch_sub(1, Ordering::SeqCst);
            return error(
                &Method::GET,
                StatusCode::UNAUTHORIZED,
                "Pair this device first.",
            );
        };
        let last = self.app.current_snapshot();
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
            token,
            generation: self.app.runtime.generation(),
            last,
            state_timer: tokio::time::interval_at(
                tokio::time::Instant::now() + STATE_INTERVAL,
                STATE_INTERVAL,
            ),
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
        response
            .headers_mut()
            .insert(hyper::header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    async fn video(
        self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        retry: bool,
    ) -> Response<Body> {
        let mut parts = path.trim_start_matches("/api/video/").split('/');
        let (Some(id), Some(angle), None) = (parts.next(), parts.next(), parts.next()) else {
            return error(method, StatusCode::NOT_FOUND, "That video is not on the phone or tablet page.");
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
            self.app.videos.retry(id, angle).await
        } else {
            self.app.videos.prepare(id, angle).await
        };
        match prepared {
            Clip::Ready(path) => {
                serve_video(method, &path, headers.get(hyper::header::RANGE)).await
            }
            Clip::Preparing => error(
                method,
                StatusCode::SERVICE_UNAVAILABLE,
                "That video is still being prepared.",
            ),
            Clip::Failed(message) => {
                error(method, StatusCode::UNPROCESSABLE_ENTITY, message)
            }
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
    loop {
        let notify = state.app.runtime.notify();
        let renewed = notify.notified();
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
            _ = state.state_timer.tick() => {
                if state.expired() { break; }
                let now = state.app.current_snapshot();
                if now == state.last { continue; }
                let patch = json_patch(&state.last, &now);
                state.last = now;
                let data = serde_json::to_string(&patch).unwrap_or_else(|_| "{}".to_string());
                let frame = Frame::data(Bytes::from(format!("event: patch\ndata: {data}\n\n")));
                if !send_frame(&tx, frame).await { break; }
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
    generation: u64,
    last: PageDto,
    state_timer: tokio::time::Interval,
    heart_timer: tokio::time::Interval,
    _guard: EventGuard,
}

impl EventState {
    fn expired(&self) -> bool {
        self.app.runtime.generation() != self.generation
            || !self.app.runtime.authenticate(&self.token)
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
        self.app
            .ctx
            .logger
            .info(format!("Phone & tablet page: event stream closed from {}", self.tag));
    }
}

/// The Set-Cookie value for a session token, renewed to the full lifetime so a
/// device in use never expires while the page is open.
fn session_cookie_value(token: &str) -> String {
    format!(
        "{COOKIE_NAME}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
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
}

fn error(method: &Method, status: StatusCode, message: &'static str) -> Response<Body> {
    let body = json!({ "error": message });
    let mut response = body_response(method, status, &body);
    response
        .headers_mut()
        .insert(hyper::header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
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
        response.headers_mut().insert(hyper::header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&bytes.len().to_string()) {
        response
            .headers_mut()
            .insert(hyper::header::CONTENT_LENGTH, value);
    }
    response
        .headers_mut()
        .insert(hyper::header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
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
    response
        .headers_mut()
        .insert(hyper::header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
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
                response.headers_mut().insert(hyper::header::CONTENT_RANGE, value);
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
                                Some((
                                    Ok(Frame::data(Bytes::from(buf))),
                                    (file, remaining),
                                ))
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

fn json_patch(old: &PageDto, new: &PageDto) -> Value {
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
        assert_eq!(parse_range(Some(&header("bytes=0-")), 100), Range::Bytes(0, 99));
        assert_eq!(parse_range(Some(&header("bytes=10-19")), 100), Range::Bytes(10, 19));
        assert_eq!(parse_range(Some(&header("bytes=90-200")), 100), Range::Bytes(90, 99));
        assert_eq!(parse_range(Some(&header("bytes=-20")), 100), Range::Bytes(80, 99));
        assert_eq!(parse_range(Some(&header("bytes=100-")), 100), Range::Invalid);
        assert_eq!(parse_range(Some(&header("bytes=50-10")), 100), Range::Invalid);
        assert_eq!(parse_range(Some(&header("bytes=0-,20-30")), 100), Range::Full);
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
        assert!(ipv6_unsupported(&Error::new(ErrorKind::AddrNotAvailable, "x")));
        // A taken port or denied permission is not "no IPv6".
        assert!(!ipv6_unsupported(&Error::new(ErrorKind::AddrInUse, "x")));
        assert!(!ipv6_unsupported(&Error::new(ErrorKind::PermissionDenied, "x")));
        // Windows: WSAEACCES — a permission problem, not a missing stack.
        assert!(!ipv6_unsupported(&Error::from_raw_os_error(10013)));
    }
}