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
//! - [`with_agent`]: the lifetime (registered before the work, unregistered on
//!   success, failure, timeout and cancellation) over a [`Registrar`] trait;
//! - `bluez` (Linux only): the real `org.bluez.Agent1` object over the system
//!   D-Bus (`zbus`) and its registration with `org.bluez.AgentManager1`.

use super::bond_policy::BondPolicy;
use crate::logger::AppLogger;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// The longest the agent may stay registered: the connect and discovery
/// bounds twice over, plus slack. Past it the work is abandoned.
pub const MAX_REGISTERED: Duration = Duration::from_secs(90);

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
pub fn decide(policy: BondPolicy, target_mac: &str, device_path: &str, request: Request) -> Decision {
    if !policy.allows_pairing()
        || request == Request::Input
        || !path_is_device(device_path, target_mac)
    {
        return Decision::Reject;
    }
    Decision::Accept
}

/// Registers and unregisters the agent with the system's Bluetooth service.
pub trait Registrar: Send + Sync + 'static {
    /// Make the agent the one BlueZ asks. An error leaves nothing registered.
    fn register(&self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>>;
    /// Take it away again. Best effort.
    fn unregister(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// Unregisters when dropped while still registered (the work was cancelled by
/// a dropped future), so the agent is never left behind.
struct Lease<R: Registrar> {
    registrar: Arc<R>,
    registered: bool,
}

impl<R: Registrar> Drop for Lease<R> {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        let registrar = Arc::clone(&self.registrar);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move { registrar.unregister().await });
        }
    }
}

/// The work did not finish within [`MAX_REGISTERED`].
#[derive(Debug, PartialEq, Eq)]
pub struct TimedOut;

/// Run `work` with the agent registered: register first, unregister as soon
/// as `work` ends — however it ends — and give up on `work` after `limit`.
/// A registration that fails is one INFO line; `work` then runs anyway and
/// the desktop's own prompt appears as it would without the app.
pub async fn with_agent<R: Registrar, T>(
    registrar: Arc<R>,
    logger: &AppLogger,
    limit: Duration,
    work: impl Future<Output = T>,
) -> Result<T, TimedOut> {
    let registered = match registrar.register().await {
        Ok(()) => true,
        Err(e) => {
            logger.info(format!(
                "Bluetooth pairing agent not registered ({e}); the desktop may ask about pairing itself"
            ));
            false
        }
    };
    let mut lease = Lease {
        registrar: Arc::clone(&registrar),
        registered,
    };
    let result = tokio::time::timeout(limit, work).await.map_err(|_| TimedOut);
    if lease.registered {
        lease.registered = false;
        registrar.unregister().await;
    }
    result
}

/// Run `work` under the real BlueZ agent when this is Linux, the device is an
/// MLM2 unit, and the policy allows it; otherwise just run it.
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
        return match with_agent(registrar, logger, MAX_REGISTERED, work).await {
            Ok(result) => result,
            Err(TimedOut) => anyhow::bail!("timed out connecting (the pairing agent was removed)"),
        };
    }
    let _ = (mac, name, policy, logger);
    work.await
}

#[cfg(target_os = "linux")]
mod bluez {
    use super::{decide, BondPolicy, Decision, Registrar, Request};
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
        fn answer(&self, device: &ObjectPath<'_>, request: Request) -> Result<(), AgentError> {
            match decide(self.policy, &self.target_mac, device.as_str(), request) {
                Decision::Accept => {
                    self.logger.info(
                        "Bluetooth pairing request from the launch monitor accepted by the app (no trust set)",
                    );
                    Ok(())
                }
                Decision::Reject => {
                    self.logger.info(
                        "Bluetooth pairing request refused by the app (another device, or the bond policy forbids pairing)",
                    );
                    Err(AgentError::Rejected("not accepted by the app".into()))
                }
            }
        }
    }

    #[zbus::interface(name = "org.bluez.Agent1")]
    impl Agent {
        fn release(&self) {}

        fn request_pin_code(&self, device: ObjectPath<'_>) -> Result<String, AgentError> {
            self.answer(&device, Request::Input).map(|()| String::new())
        }

        fn display_pin_code(&self, _device: ObjectPath<'_>, _pincode: String) {}

        fn request_passkey(&self, device: ObjectPath<'_>) -> Result<u32, AgentError> {
            self.answer(&device, Request::Input).map(|()| 0)
        }

        fn display_passkey(&self, _device: ObjectPath<'_>, _passkey: u32, _entered: u16) {}

        fn request_confirmation(
            &self,
            device: ObjectPath<'_>,
            _passkey: u32,
        ) -> Result<(), AgentError> {
            self.answer(&device, Request::Confirmation)
        }

        fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), AgentError> {
            self.answer(&device, Request::Authorization)
        }

        fn authorize_service(
            &self,
            device: ObjectPath<'_>,
            _uuid: String,
        ) -> Result<(), AgentError> {
            self.answer(&device, Request::AuthorizeService)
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
            if let Err(e) = manager.call::<_, _, ()>("RequestDefaultAgent", &(&path,)).await {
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
        for policy in [BondPolicy::NoTrust, BondPolicy::Current, BondPolicy::UndoAfter] {
            for request in [
                Request::Confirmation,
                Request::Authorization,
                Request::AuthorizeService,
            ] {
                assert_eq!(decide(policy, MAC, TARGET, request), Decision::Accept);
                assert_eq!(decide(policy, MAC, OTHER, request), Decision::Reject);
            }
            // Anything that needs a person's input is refused.
            assert_eq!(decide(policy, MAC, TARGET, Request::Input), Decision::Reject);
        }
        for request in [Request::Confirmation, Request::Authorization, Request::AuthorizeService] {
            assert_eq!(decide(BondPolicy::NoBond, MAC, TARGET, request), Decision::Reject);
        }
    }

    /// The decision has no way to trust a device: it only returns a verdict.
    /// The agent object implements no `Trusted` property call at all (guarded
    /// by the source scan below).
    #[test]
    fn the_agent_never_sets_trusted() {
        let source = include_str!("pair_agent.rs");
        let code = source.split("#[cfg(test)]").next().unwrap();
        let forbidden = ["Trusted", "\"Set\"", "set_trusted"];
        for word in forbidden {
            let hits = code.lines().filter(|l| !l.trim_start().starts_with("//")).any(|l| l.contains(word));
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

    #[tokio::test]
    async fn it_is_unregistered_after_success_and_after_failure() {
        let (_g, log) = logger();
        let fake = Arc::new(Fake::default());
        let ok = with_agent(Arc::clone(&fake), &log, Duration::from_secs(5), async { Ok::<_, ()>(1) })
            .await;
        assert_eq!(ok, Ok(Ok(1)));
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 1);

        let failed = with_agent(Arc::clone(&fake), &log, Duration::from_secs(5), async {
            Err::<(), _>("the connect failed")
        })
        .await;
        assert_eq!(failed, Ok(Err("the connect failed")));
        assert_eq!(fake.registers.load(Ordering::SeqCst), 2);
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn it_is_unregistered_when_the_work_times_out() {
        let (_g, log) = logger();
        let fake = Arc::new(Fake::default());
        let result = with_agent(Arc::clone(&fake), &log, Duration::from_millis(30), async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        })
        .await;
        assert_eq!(result, Err(TimedOut));
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn it_is_unregistered_when_the_connect_is_cancelled() {
        let (_g, log) = logger();
        let fake = Arc::new(Fake::default());
        // A caller that drops the future (a cancelled connect).
        let outer = tokio::time::timeout(
            Duration::from_millis(30),
            with_agent(Arc::clone(&fake), &log, Duration::from_secs(60), async {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }),
        )
        .await;
        assert!(outer.is_err());
        // The lease's drop unregisters on its own task.
        for _ in 0..50 {
            if fake.unregisters.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_failed_registration_runs_the_work_and_never_unregisters() {
        let (_g, log) = logger();
        let fake = Arc::new(Fake {
            fail_register: true,
            ..Default::default()
        });
        let result =
            with_agent(Arc::clone(&fake), &log, Duration::from_secs(5), async { 7 }).await;
        assert_eq!(result, Ok(7), "the connect goes on");
        assert_eq!(fake.registers.load(Ordering::SeqCst), 1);
        assert_eq!(fake.unregisters.load(Ordering::SeqCst), 0, "nothing was registered");
    }
}
