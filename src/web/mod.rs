//! Opt-in local web page for a tablet near the hitting area.
//!
//! The page is plain HTTP on the home network. It is off by default: with the
//! setting off there is no listener, no web task and no per-frame work.

pub mod actions;
pub(crate) mod cert;
pub(crate) mod dto;
#[cfg(target_os = "linux")]
pub mod firewall;
pub mod net;
pub mod runtime;
mod server;
pub(crate) mod specs;
pub(crate) mod status_api;
mod video;

pub use runtime::{current, install, WebRuntime};
use serde::Serialize;
use std::sync::{Arc, Mutex, OnceLock};

/// Why the listener could not start, for the desktop Settings page only.
static SERVER_ERROR: OnceLock<Mutex<Option<String>>> = OnceLock::new();

/// What the running server's certificate is: the fingerprint for the
/// settings row and, when TLS could not start, the warning the settings
/// section shows. Nothing secret: the fingerprint is public by design.
static TLS_INFO: OnceLock<Mutex<Option<TlsInfo>>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct TlsInfo {
    pub fingerprint: Option<String>,
    pub warning: Option<String>,
}

fn tls_info_slot() -> &'static Mutex<Option<TlsInfo>> {
    TLS_INFO.get_or_init(|| Mutex::new(None))
}

pub(crate) fn set_tls_info(info: Option<TlsInfo>) {
    *tls_info_slot().lock().unwrap_or_else(|e| e.into_inner()) = info;
}

fn tls_info() -> Option<TlsInfo> {
    tls_info_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// How long a stopped server's accept loop gets to abort its connection
/// tasks before it is cancelled anyway.
const SERVER_STOP_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

fn error_slot() -> &'static Mutex<Option<String>> {
    SERVER_ERROR.get_or_init(|| Mutex::new(None))
}

pub fn server_error() -> Option<String> {
    error_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn set_server_error(error: Option<String>) {
    *error_slot().lock().unwrap_or_else(|e| e.into_inner()) = error;
}

/// One address another device can use, with the adapter it came from.
#[derive(Debug, Clone, Serialize)]
pub struct AddressInfo {
    pub host: String,
    pub adapter: String,
}

/// What the desktop "Phone & Tablet Page" section shows.
#[derive(Debug, Clone, Serialize)]
pub struct DesktopStatus {
    pub enabled: bool,
    pub port: u16,
    pub tls_fingerprint: Option<String>,
    pub tls_warning: Option<String>,
    pub addresses: Vec<AddressInfo>,
    pub pairing_code: Option<String>,
    pub pairing_expires_in_secs: Option<u64>,
    pub paired: Vec<runtime::DeviceInfo>,
    pub error: Option<String>,
}

/// Read the current web state for the Settings page. Never includes a session
/// token, pairing hash or file path.
pub fn desktop_status(enabled: bool, port: u16) -> DesktopStatus {
    let runtime = current();
    DesktopStatus {
        enabled,
        port,
        addresses: net::usable_addresses(&net::local_interfaces())
            .into_iter()
            .map(|(adapter, ip)| AddressInfo {
                host: net::url_host(ip),
                adapter,
            })
            .collect(),
        pairing_code: runtime.as_ref().and_then(|r| r.pairing_code_for_section()),
        pairing_expires_in_secs: runtime
            .as_ref()
            .and_then(|r| r.pairing_expires_in())
            .map(|left| left.as_secs()),
        paired: runtime.map(|r| r.paired_devices()).unwrap_or_default(),
        error: server_error(),
        tls_fingerprint: tls_info().and_then(|info| info.fingerprint),
        tls_warning: tls_info().and_then(|info| info.warning),
    }
}

/// The QR content. The code stays in the URL fragment, so neither the server
/// nor a proxy sees it in a request line.
#[cfg(test)]
pub fn pair_url(ip: std::net::IpAddr, port: u16, code: &str) -> String {
    net::pair_url(ip, port, code)
}

/// The QR matrix for a pairing URL, or `None` if it cannot be encoded.
pub fn qr_code(url: &str) -> Option<qrcode::QrCode> {
    qrcode::QrCode::new(url).ok()
}

/// Starts and stops the listener when the setting changes. The backend calls
/// this only on `SettingsUpdated`, so an off page costs nothing per frame.
pub struct WebManager {
    ctx: crate::state::SharedContext,
    runtime: Arc<WebRuntime>,
    server: Option<server::RunningServer>,
    /// The active conversion worker, cancelled when the page stops.
    videos: Option<Arc<video::VideoService>>,
    desired: Option<u16>,
    bind_ip: Option<std::net::IpAddr>,
}

impl WebManager {
    pub fn new(ctx: crate::state::SharedContext) -> Self {
        Self::with_bind_ip(ctx, None)
    }

    pub(crate) fn with_bind_ip(
        ctx: crate::state::SharedContext,
        bind_ip: Option<std::net::IpAddr>,
    ) -> Self {
        // The runtime only holds the pairing state and device hashes. It is
        // not a task: with the page off there is still no listener or work.
        let runtime = WebRuntime::new(&ctx.data_dir);
        install(Some(runtime.clone()));
        Self {
            ctx,
            runtime,
            server: None,
            videos: None,
            desired: None,
            bind_ip,
        }
    }

    /// Apply the current setting. Returns a user-facing message when the port
    /// could not be opened.
    pub fn sync(&mut self) -> Option<String> {
        let web = self.ctx.get_settings().web;
        // The saved setting wins: a run that enables the page drops the
        // one-run override, and the override only speaks while the saved
        // setting is off (K3).
        let override_ = match self.ctx.web_override() {
            Some(override_) if !web.enabled => Some(override_),
            _ => {
                if self.ctx.web_override().is_some() {
                    self.ctx.set_web_override(None);
                }
                None
            }
        };
        let (running, port) = match override_ {
            Some(override_) => (true, override_.port),
            None => (web.enabled, web.port),
        };
        if !running {
            self.stop();
            set_server_error(None);
            return None;
        }
        if self.desired == Some(port) && self.server.is_some() {
            set_server_error(None);
            // A plain-HTTP event stream must stop the moment the connection
            // choice moves to HTTPS-only: wake the streams so they re-check and
            // close at once instead of waiting for the next state tick. The
            // producer's own check (EventState::expired) is what ends them.
            if self.ctx.effective_web_tls() == crate::settings::WebTlsMode::HttpsOnly {
                self.runtime.notify().notify_waiters();
            }
            return None;
        }
        self.stop();
        let videos = video::VideoService::new(self.ctx.clone());
        self.videos = Some(videos.clone());
        let mut app = server::App::new(self.ctx.clone(), self.runtime.clone(), videos);
        app.bind_ip = self.bind_ip;
        match server::start(Arc::new(app), port) {
            Ok(running_server) => {
                // The port is not secret; the desktop shows it anyway, and it
                // helps when a tablet cannot reach the page.
                self.ctx.logger.info(format!(
                    "Phone & tablet page listening on port {}",
                    running_server.port
                ));
                set_server_error(None);
                self.server = Some(running_server);
                self.desired = Some(port);
                None
            }
            Err(message) => {
                set_server_error(Some(message.clone()));
                self.server = None;
                self.desired = Some(port);
                Some(message)
            }
        }
    }

    fn stop(&mut self) {
        set_tls_info(None);
        // Switching the page off kills every outstanding handoff code: a code
        // is a short ticket to continue over HTTPS, and with the page off
        // there is nothing to continue into.
        self.runtime.clear_handoffs();
        if let Some(server) = self.server.take() {
            let _ = server.shutdown.send(true);
            // The accept loop aborts its connection tasks on the way out;
            // give it that moment instead of cancelling it mid-flight, or
            // the connections it already serves — event streams, video —
            // would keep running with the page off. The abort after the
            // grace period is a no-op once the loop is done, or the
            // backstop for a wedged one.
            let task = server.task;
            match tokio::runtime::Handle::try_current() {
                Ok(handle) => {
                    handle.spawn(async move {
                        tokio::time::sleep(SERVER_STOP_GRACE).await;
                        task.abort();
                    });
                }
                // Nothing to wait on outside a runtime: cancel now.
                Err(_) => task.abort(),
            }
        }
        if let Some(videos) = self.videos.take() {
            videos.shutdown();
        }
        self.desired = None;
    }

    /// The port actually bound, for tests and diagnostics.
    #[cfg(test)]
    pub(crate) fn bound_port(&self) -> Option<u16> {
        self.server.as_ref().map(|server| server.port)
    }

    /// The runtime the manager installed, for tests.
    #[cfg(test)]
    pub(crate) fn runtime(&self) -> &Arc<WebRuntime> {
        &self.runtime
    }

    /// Ordered app shutdown: close the listener and its connections promptly.
    pub async fn shutdown(&mut self) {
        if let Some(videos) = self.videos.take() {
            videos.shutdown();
        }
        let Some(server) = self.server.take() else {
            return;
        };
        let _ = server.shutdown.send(true);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server.task).await;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod pairing_tests {
    use super::*;

    #[test]
    fn pairing_url_keeps_the_code_in_the_fragment() {
        let url = pair_url("192.168.1.4".parse().unwrap(), 8099, "12345678");
        assert_eq!(url, "http://192.168.1.4:8099/#12345678");
        assert!(!url.contains("12345678?"));
        assert!(qr_code(&url).is_some());
    }
}
