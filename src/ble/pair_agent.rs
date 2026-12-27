//! A BlueZ pairing agent that lives only while the app opens a link to an
//! MLM2 unit, so the desktop's "Trust and Authorize / Authorize Only / Deny"
//! prompt never appears.
//!
//! V3 firmware over Bluetooth needs a bond (the unit sends an SMP security
//! request and ignores V3 writes until it is paired). A bond without trust is
//! harmless; trust is what makes BlueZ grab the unit again by itself. So the
//! agent accepts the pairing for the one device the app is connecting to, and
//! **never sets `Trusted`**.
//!
//! Layers, each testable without a bus:
//! - [`decide`]: the pure accept/reject rule (target device only, never under
//!   `NoBond`);
//! - [`Sessions`]: the lifetime over a [`Registrar`] trait. The agent stays
//!   registered for the whole link session (the unit's security request only
//!   comes at the first encrypted write, long after discovery) and is
//!   unregistered when the link closes, when its guard is dropped, after the
//!   link is confirmed encrypted plus a margin, or at the safety cap;
//! - `bluez` (Linux only): the real `org.bluez.Agent1` object over the system
//!   D-Bus (`zbus`) and its registration with `org.bluez.AgentManager1`.

// Only Linux has a BlueZ agent; elsewhere the pure parts are still compiled
// (and tested) but nothing calls them.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use super::bond_policy::BondPolicy;
use crate::logger::AppLogger;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The longest the connect and discovery may take under the agent.
pub const MAX_REGISTERED: Duration = Duration::from_secs(90);
/// The safety cap on one registration, whatever happens to the link.
pub const SESSION_CAP: Duration = Duration::from_secs(180);
/// How long the agent stays after the link was seen working encrypted: a
/// late authorization request (the unit's follow-ups) still finds it.
pub const ENCRYPTED_MARGIN: Duration = Duration::from_secs(20);

/// What BlueZ asks the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// `RequestConfirmation`: confirm a passkey (Just Works shows none).
    Confirmation,
    /// `RequestAuthorization`: allow the pairing.
    Authorization,
    /// `AuthorizeService`: allow a service on the device.
    AuthorizeService,
    /// `RequestPinCode` / `RequestPasskey`: needs input the app cannot give.
    Input,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Reject,
}

/// Whether a name is an MLM2 unit (an MLM2PRO or MLM2XPRO prefix, any case):
/// the only devices the agent may ever answer for.
pub fn is_mlm2_name(name: &str) -> bool {
    use crate::launch_monitor::mlm::mlm2pro::filter::MLM2_NAME_PREFIXES;
    use crate::launch_monitor::mlm::mlm2xpro::filter::XPRO_NAME_PREFIXES;
    let upper = name.trim().to_ascii_uppercase();
    MLM2_NAME_PREFIXES
        .iter()
        .chain(XPRO_NAME_PREFIXES.iter())
        .any(|prefix| upper.starts_with(&prefix.to_ascii_uppercase()))
}

/// `/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF` for `AA:BB:CC:DD:EE:FF`'s device
/// name part, compared case-insensitively against a D-Bus device path.
pub fn path_is_device(path: &str, mac: &str) -> bool {
    let want = format!("dev_{}", mac.trim().replace([':', '-'], "_"));
    path.rsplit('/')
        .next()
        .is_some_and(|last| last.eq_ignore_ascii_case(&want))
}

/// The one rule: accept only what the app itself is connecting to, only for
/// requests that need no input from a person, and never under `NoBond`.
pub fn decide(
    policy: BondPolicy,
    target_mac: &str,
    device_path: &str,
    request: Request,
) -> Decision {
    if !policy.allows_pairing()
        || request == Request::Input
        || !path_is_device(device_path, target_mac)
    {
        return Decision::Reject;
    }
    Decision::Accept
}

/// The log line for an answer, naming the `Agent1` method BlueZ called.
pub fn decision_line(method: &str, decision: Decision) -> String {
    match decision {
        Decision::Accept => format!(
            "Bluetooth pairing request ({method}) from the launch monitor accepted by the app (no trust set)"
        ),
        Decision::Reject => format!(
            "Bluetooth pairing request ({method}) refused by the app (another device, or the bond policy forbids pairing)"
        ),
    }
}

/// Registers and unregisters the agent with the system's Bluetooth service.
pub trait Registrar: Send + Sync + 'static {
    /// Make the agent the one BlueZ asks. An error leaves nothing registered.
    fn register(&self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>>;
    /// Take it away again. Best effort.
    fn unregister(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// One registration, alive for one link session. Ending it (or dropping it)
/// unregisters the agent, once.
pub struct AgentSession {
    registrar: Arc<dyn Registrar>,
    logger: AppLogger,
    active: AtomicBool,
}

impl AgentSession {
    /// Unregister now, once; `why` goes into the log.
    pub async fn end(&self, why: &str) {
        if self.active.swap(false, Ordering::SeqCst) {
            self.registrar.unregister().await;
            self.logger
                .info(format!("Bluetooth pairing agent unregistered ({why})"));
        }
    }
}

impl Drop for AgentSession {
    fn drop(&mut self) {
        if !self.active.swap(false, Ordering::SeqCst) {
            return;
        }
        let registrar = Arc::clone(&self.registrar);
        let logger = self.logger.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                registrar.unregister().await;
                logger.info("Bluetooth pairing agent unregistered (the link was dropped)");
            });
        }
    }
}

/// The agent sessions of the open links, by device address.
#[derive(Default)]
pub struct Sessions {
    map: Mutex<HashMap<String, Arc<AgentSession>>>,
}

impl Sessions {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<AgentSession>>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Register the agent for the link to `key` and keep it until the session
    /// ends: [`Self::end`], the guard's drop, [`Self::encrypted`] plus its
    /// margin, or `cap`. A registration that fails is one INFO line and the
    /// connect goes on (the desktop's own prompt appears as it would
    /// without the app). Returns whether an agent is registered now.
    pub async fn open(
        &self,
        key: &str,
        registrar: Arc<dyn Registrar>,
        logger: &AppLogger,
        cap: Duration,
    ) -> bool {
        self.end(key, "a new link to the same device").await;
        if let Err(e) = registrar.register().await {
            logger.info(format!(
                "Bluetooth pairing agent not registered ({e}); the desktop may ask about pairing itself"
            ));
            return false;
        }
        logger.info("Bluetooth pairing agent registered (default)");
        let session = Arc::new(AgentSession {
            registrar,
            logger: logger.clone(),
            active: AtomicBool::new(true),
        });
        let watchdog = Arc::downgrade(&session);
        self.lock().insert(key.to_string(), session);
        tokio::spawn(async move {
            tokio::time::sleep(cap).await;
            if let Some(session) = watchdog.upgrade() {
                session.end("safety cap reached").await;
            }
        });
        true
    }

    /// The link to `key` closed (or the connect failed): unregister.
    pub async fn end(&self, key: &str, why: &str) {
        let session = self.lock().remove(key);
        if let Some(session) = session {
            session.end(why).await;
        }
    }

    /// The link to `key` was seen working encrypted: unregister after
    /// `margin` unless the session ended or was replaced by then.
    pub fn encrypted(self: &Arc<Self>, key: &str, margin: Duration) {
        let Some(session) = self.lock().get(key).cloned() else {
            return;
        };
        let weak = Arc::downgrade(&session);
        let sessions = Arc::downgrade(self);
        let key = key.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(margin).await;
            let (Some(session), Some(sessions)) = (weak.upgrade(), sessions.upgrade()) else {
                return;
            };
            // Only the session that was seen encrypted, not a newer one.
            let same = sessions
                .lock()
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &session));
            if same {
                sessions.lock().remove(&key);
                session.end("the link is encrypted").await;
            }
        });
    }
}

/// The process-wide sessions: one per open link.
pub fn sessions() -> &'static Arc<Sessions> {
    static SESSIONS: OnceLock<Arc<Sessions>> = OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

/// Open a link under the real BlueZ agent when this is Linux and the device
/// is an MLM2 unit: the agent is registered for the whole link session
/// ([`Sessions`]), not just this open. A failed or timed-out open ends it at
/// once; otherwise it stays until the link closes ([`end_session`]).
pub async fn guard_link<T>(
    mac: &str,
    name: Option<&str>,
    policy: BondPolicy,
    logger: &AppLogger,
    work: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    #[cfg(target_os = "linux")]
    if name.is_some_and(is_mlm2_name) {
        let registrar = Arc::new(bluez::BluezAgent::new(mac, policy, logger.clone()));
        sessions().open(mac, registrar, logger, SESSION_CAP).await;
        return match tokio::time::timeout(MAX_REGISTERED, work).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => {
                sessions().end(mac, "the connect failed").await;
                Err(e)
            }
            Err(_) => {
                sessions().end(mac, "the connect timed out").await;
                anyhow::bail!("timed out connecting")
            }
        };
    }
    let _ = (mac, name, policy, logger);
    work.await
}

/// The link to `mac` closed: take its agent away.
pub async fn end_session(mac: &str) {
    sessions().end(mac, "the link closed").await;
}

/// The link to `mac` works encrypted: the agent may go after a margin.
pub fn note_encrypted(mac: &str) {
    sessions().encrypted(mac, ENCRYPTED_MARGIN);
}

#[cfg(target_os = "linux")]
mod bluez {
    use super::{decide, decision_line, BondPolicy, Decision, Registrar, Request};
    use crate::logger::AppLogger;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;
    use zbus::zvariant::ObjectPath;

    /// Where the agent object lives on the app's own bus connection.
    const AGENT_PATH: &str = "/org/mlm2pro/agent";
    /// Just Works: no keyboard or display, so no passkey is ever shown.
    const CAPABILITY: &str = "NoInputNoOutput";

    #[derive(Debug, zbus::DBusError)]
    #[zbus(prefix = "org.bluez.Error")]
    enum AgentError {
        #[zbus(error)]
        ZBus(zbus::Error),
        Rejected(String),
    }

    struct Agent {
        target_mac: String,
        policy: BondPolicy,
        logger: AppLogger,
    }

    impl Agent {
        fn answer(
            &self,
            method: &str,
            device: &ObjectPath<'_>,
            request: Request,
        ) -> Result<(), AgentError> {
            let decision = decide(self.policy, &self.target_mac, device.as_str(), request);
            self.logger.info(decision_line(method, decision));
            match decision {
                Decision::Accept => Ok(()),
                Decision::Reject => Err(AgentError::Rejected("not accepted by the app".into())),
            }
        }
    }

    #[zbus::interface(name = "org.bluez.Agent1")]
    impl Agent {
        fn release(&self) {}

        fn request_pin_code(&self, device: ObjectPath<'_>) -> Result<String, AgentError> {
            self.answer("RequestPinCode", &device, Request::Input)
                .map(|()| String::new())
        }

        fn display_pin_code(&self, _device: ObjectPath<'_>, _pincode: String) {}

        fn request_passkey(&self, device: ObjectPath<'_>) -> Result<u32, AgentError> {
            self.answer("RequestPasskey", &device, Request::Input)
                .map(|()| 0)
        }

        fn display_passkey(&self, _device: ObjectPath<'_>, _passkey: u32, _entered: u16) {}

        fn request_confirmation(
            &self,
            device: ObjectPath<'_>,
            _passkey: u32,
        ) -> Result<(), AgentError> {
            self.answer("RequestConfirmation", &device, Request::Confirmation)
        }

        fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), AgentError> {
            self.answer("RequestAuthorization", &device, Request::Authorization)
        }

        fn authorize_service(
            &self,
            device: ObjectPath<'_>,
            _uuid: String,
        ) -> Result<(), AgentError> {
            self.answer("AuthorizeService", &device, Request::AuthorizeService)
        }

        fn cancel(&self) {}
    }

    /// The agent on its own system-bus connection, for one connect.
    pub struct BluezAgent {
        target_mac: String,
        policy: BondPolicy,
        logger: AppLogger,
        connection: Mutex<Option<zbus::Connection>>,
    }

    impl BluezAgent {
        pub fn new(mac: &str, policy: BondPolicy, logger: AppLogger) -> Self {
            Self {
                target_mac: mac.to_string(),
                policy,
                logger,
                connection: Mutex::new(None),
            }
        }

        async fn manager(connection: &zbus::Connection) -> zbus::Result<zbus::Proxy<'static>> {
            zbus::Proxy::new(
                connection,
                "org.bluez",
                "/org/bluez",
                "org.bluez.AgentManager1",
            )
            .await
        }

        async fn try_register(&self) -> zbus::Result<()> {
            let agent = Agent {
                target_mac: self.target_mac.clone(),
                policy: self.policy,
                logger: self.logger.clone(),
            };
            let connection = zbus::connection::Builder::system()?
                .serve_at(AGENT_PATH, agent)?
                .build()
                .await?;
            let manager = Self::manager(&connection).await?;
            let path = ObjectPath::try_from(AGENT_PATH)?;
            manager
                .call::<_, _, ()>("RegisterAgent", &(&path, CAPABILITY))
                .await?;
            // Without the default role BlueZ asks the desktop's agent. If
            // this is refused the agent is taken away again at once.
            if let Err(e) = manager
                .call::<_, _, ()>("RequestDefaultAgent", &(&path,))
                .await
            {
                let _ = manager.call::<_, _, ()>("UnregisterAgent", &(&path,)).await;
                return Err(e);
            }
            *self.connection.lock().unwrap_or_else(|e| e.into_inner()) = Some(connection);
            Ok(())
        }
    }

    impl Registrar for BluezAgent {
        fn register(&self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
            Box::pin(async move { self.try_register().await.map_err(|e| e.to_string()) })
        }

        fn unregister(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async move {
                let connection = self
                    .connection
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                let Some(connection) = connection else { return };
                if let (Ok(manager), Ok(path)) = (
                    Self::manager(&connection).await,
                    ObjectPath::try_from(AGENT_PATH),
                ) {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(3),
                        manager.call::<_, _, ()>("UnregisterAgent", &(&path,)),
                    )
                    .await;
                }
                // Dropping the last handle closes the connection.
                drop(connection);
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdirs::TempDirGuard;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const MAC: &str = "AA:BB:CC:DD:EE:01";
    const TARGET: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01";
    const OTHER: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02";

    #[test]
    fn only_mlm2_names_get_an_agent() {
        assert!(is_mlm2_name("MLM2-M2P0001"));
        assert!(is_mlm2_name("mlm2pro"));
        assert!(is_mlm2_name("MLM2-M2X0001"));
        assert!(!is_mlm2_name("Square Golf"));
        assert!(!is_mlm2_name("My Headphones"));
        assert!(!is_mlm2_name(""));
    }

    #[test]
    fn the_device_path_is_compared_with_the_target() {
        assert!(path_is_device(TARGET, MAC));
        assert!(path_is_device("/org/bluez/hci1/dev_aa_bb_cc_dd_ee_01", MAC));
        assert!(!path_is_device(OTHER, MAC));
        assert!(!path_is_device("/org/bluez/hci0", MAC));
    }

    #[test]
    fn it_accepts_only_the_target_and_never_under_no_bond() {
        for policy in [
            BondPolicy::NoTrust,
            BondPolicy::Current,
            BondPolicy::UndoAfter,
        ] {
            for request in [
                Request::Confirmation,
                Request::Authorization,
                Request::AuthorizeService,
            ] {
                assert_eq!(decide(policy, MAC, TARGET, request), Decision::Accept);
                assert_eq!(decide(policy, MAC, OTHER, request), Decision::Reject);
            }
            // Anything that needs a person's input is refused.
            assert_eq!(
                decide(policy, MAC, TARGET, Request::Input),
                Decision::Reject
            );
        }
        for request in [
            Request::Confirmation,
            Request::Authorization,
            Request::AuthorizeService,
        ] {
            assert_eq!(
                decide(BondPolicy::NoBond, MAC, TARGET, request),
                Decision::Reject
            );
        }
    }

    /// The decision has no way to trust a device: it only returns a verdict.
    /// The agent object implements no `Trusted` property call at all (guarded
    /// by the source scan below).
    #[test]
    fn the_log_line_names_the_agent_method() {
        assert_eq!(
            decision_line("RequestAuthorization", Decision::Accept),
            "Bluetooth pairing request (RequestAuthorization) from the launch monitor accepted by the app (no trust set)"
        );
        let refused = decision_line("AuthorizeService", Decision::Reject);
        assert!(refused.contains("(AuthorizeService)") && refused.contains("refused"));
    }

    #[test]
    fn the_agent_never_sets_trusted() {
        let source = include_str!("pair_agent.rs");
        let code = source.split("#[cfg(test)]").next().unwrap();
        let forbidden = ["Trusted", "\"Set\"", "set_trusted"];
        for word in forbidden {
            let hits = code
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .any(|l| l.contains(word));
            // The word may only appear in comments and in this test.
            assert!(!hits, "{word} is used outside comments");
        }
    }

    #[derive(Default)]
    struct Fake {
        registers: AtomicUsize,
        unregisters: AtomicUsize,
        fail_register: bool,
    }

    impl Registrar for Fake {
        fn register(&self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
            Box::pin(async move {
                self.registers.fetch_add(1, Ordering::SeqCst);
                if self.fail_register {
                    Err("another agent holds the default".into())
                } else {
                    Ok(())
                }
            })
        }

        fn unregister(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async move {
                self.unregisters.fetch_add(1, Ordering::SeqCst);
            })
        }
    }

    fn logger() -> (TempDirGuard, AppLogger) {
        let guard = TempDirGuard::new("pair-agent");
        let logger = AppLogger::new_with_rotation(guard.path().join("appLog.log"), true, false);
        (guard, logger)
    }

    fn session_parts() -> (TempDirGuard, AppLogger, Arc<Fake>, Arc<Sessions>) {
        let (g, log) = logger();
        (
            g,
            log,
            Arc::new(Fake::default()),
            Arc::new(Sessions::default()),
        )
    }

    async fn settle(fake: &Fake, want: usize) {
        for _ in 0..100 {
            if fake.unregisters.load(Ordering::SeqCst) == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The agent is still registered after the open returned (the writes come
    /// later) and goes when the link closes - once.
    #[tokio::test]
    async fn the_agent_lives_through_the_session_and_ends_on_close() {
        let (_g, log, fake, sessions) = session_parts();
        let registrar: Arc<dyn Registrar> = fake.clone();
        assert!(
            sessions
                .open(MAC, registrar, &log, Duration::from_secs(60))
                .await
        );
        assert_eq!(fake.registers.load(Ordering::SeqCst), 1);
        // The discovery is over and the writes happen: still registered.
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 0);
        sessions.end(MAC, "the link closed").await;
        sessions.end(MAC, "the link closed").await;
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 1, "once");
    }

    /// A dropped link guard (the sessions map dropped) unregisters too.
    #[tokio::test]
    async fn the_agent_ends_when_its_guard_is_dropped() {
        let (_g, log, fake, sessions) = session_parts();
        let registrar: Arc<dyn Registrar> = fake.clone();
        sessions
            .open(MAC, registrar, &log, Duration::from_secs(60))
            .await;
        drop(sessions);
        settle(&fake, 1).await;
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 1);
    }

    /// The safety cap ends a session nothing else ended.
    #[tokio::test]
    async fn the_safety_cap_ends_the_session() {
        let (_g, log, fake, sessions) = session_parts();
        let registrar: Arc<dyn Registrar> = fake.clone();
        sessions
            .open(MAC, registrar, &log, Duration::from_millis(30))
            .await;
        settle(&fake, 1).await;
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 1);
    }

    /// Encryption confirmed: the agent goes after the margin, not before.
    #[tokio::test]
    async fn encryption_ends_the_session_after_the_margin() {
        let (_g, log, fake, sessions) = session_parts();
        let registrar: Arc<dyn Registrar> = fake.clone();
        sessions
            .open(MAC, registrar, &log, Duration::from_secs(60))
            .await;
        sessions.encrypted(MAC, Duration::from_millis(80));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            fake.unregisters.load(Ordering::SeqCst),
            0,
            "not before the margin"
        );
        settle(&fake, 1).await;
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 1);
    }

    /// A new link to the same device replaces the old session cleanly.
    #[tokio::test]
    async fn a_second_open_replaces_the_first() {
        let (_g, log, fake, sessions) = session_parts();
        for _ in 0..2 {
            let registrar: Arc<dyn Registrar> = fake.clone();
            sessions
                .open(MAC, registrar, &log, Duration::from_secs(60))
                .await;
        }
        assert_eq!(fake.registers.load(Ordering::SeqCst), 2);
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 1);
        sessions.end(MAC, "the link closed").await;
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_failed_registration_stores_no_session() {
        let (_g, log) = logger();
        let fake = Arc::new(Fake {
            fail_register: true,
            ..Default::default()
        });
        let sessions = Arc::new(Sessions::default());
        let registrar: Arc<dyn Registrar> = fake.clone();
        assert!(
            !sessions
                .open(MAC, registrar, &log, Duration::from_secs(60))
                .await
        );
        sessions.end(MAC, "the link closed").await;
        assert_eq!(
            fake.unregisters.load(Ordering::SeqCst),
            0,
            "nothing was registered"
        );
    }
}
