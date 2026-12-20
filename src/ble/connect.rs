//! Finding a device and opening a GATT link to it, for any driver.

use super::{DeviceFilter, MatchStrength, ScanCandidates};
use crate::logger::AppLogger;
use anyhow::{anyhow, bail, Context, Result};
use btleplug::api::{
    Central as _, CentralEvent, Manager as _, Peripheral as _, PeripheralProperties, ScanFilter,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use std::future::Future;
use std::pin::Pin;
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout, Duration, Instant};
use uuid::Uuid;

const CALL_TIMEOUT: Duration = Duration::from_secs(8);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(15);
const DISCOVER_RETRY_DELAY: Duration = Duration::from_millis(500);
/// Pause after a scan and after connecting. Some stacks fail without it.
const SETTLE_DELAY: Duration = Duration::from_millis(250);

/// A device picked by [`BleCentral::find_device`].
pub struct FoundDevice {
    pub peripheral: Peripheral,
    pub strength: MatchStrength,
    pub properties: PeripheralProperties,
}

/// The computer's Bluetooth adapter, opened on first use.
#[derive(Default)]
pub struct BleCentral {
    manager: Mutex<Option<Manager>>,
}

impl BleCentral {
    /// The first adapter, or `None` if this computer has none.
    async fn adapter(&self) -> Result<Option<Adapter>> {
        let mut cached = self.manager.lock().await;
        if let Some(manager) = cached.as_ref() {
            if let Ok(Ok(adapters)) = timeout(CALL_TIMEOUT, manager.adapters()).await {
                return Ok(adapters.into_iter().next());
            }
            *cached = None;
        }
        let manager = bounded("initializing Bluetooth", Manager::new()).await?;
        let adapters = bounded("listing Bluetooth adapters", manager.adapters()).await?;
        *cached = Some(manager);
        Ok(adapters.into_iter().next())
    }

    /// Whether this computer has a Bluetooth adapter at all, for the startup
    /// support line: only the adapters listing is asked for, and a stack that
    /// cannot answer gives `Err` instead of holding the caller up.
    pub async fn adapter_present(&self) -> Result<bool> {
        Ok(self.adapter().await?.is_some())
    }

    /// Scan for up to `window` and return the best match of `filter`.
    ///
    /// Only devices that are in range now count. Operating systems also list
    /// devices they merely remember, and connecting to those just times out.
    pub async fn find_device(
        &self,
        filter: &DeviceFilter,
        window: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<FoundDevice>> {
        self.find_device_observing(filter, window, cancelled, |_| {})
            .await
    }

    /// Like [`find_device`], but `observe` sees the properties of every
    /// classified advertisement as it arrives, so a caller can watch what
    /// the scan saw beyond the best match. Rapsodo Auto needs the sightings
    /// of both model families, while the filter still returns one device.
    pub async fn find_device_observing(
        &self,
        filter: &DeviceFilter,
        window: Duration,
        cancelled: impl Fn() -> bool,
        mut observe: impl FnMut(&PeripheralProperties),
    ) -> Result<Option<FoundDevice>> {
        let adapter = self
            .adapter()
            .await?
            .ok_or_else(|| anyhow!("no Bluetooth adapter found on this computer"))?;
        let mut events = bounded("opening the Bluetooth event stream", adapter.events()).await?;
        let scan = adapter.start_scan(ScanFilter::default());
        bounded("starting the Bluetooth scan", scan).await?;

        let mut candidates = ScanCandidates::new(Instant::now(), window);
        while !candidates.is_done(Instant::now()) && !cancelled() {
            let event = tokio::select! {
                event = events.next() => event,
                () = sleep(Duration::from_millis(250)) => continue,
            };
            let id = match event {
                Some(CentralEvent::DeviceDiscovered(id) | CentralEvent::DeviceUpdated(id)) => id,
                Some(_) => continue,
                None => break,
            };
            let Ok(Ok(peripheral)) = timeout(CALL_TIMEOUT, adapter.peripheral(&id)).await else {
                continue;
            };
            let Ok(Ok(Some(properties))) = timeout(CALL_TIMEOUT, peripheral.properties()).await
            else {
                continue;
            };
            let Some(strength) = filter.classify(&properties, &id.to_string()) else {
                continue;
            };
            observe(&properties);
            // A device somebody is already connected to does not advertise.
            if properties.rssi.is_some() || is_connected(&peripheral).await {
                let found = FoundDevice {
                    peripheral,
                    strength,
                    properties,
                };
                candidates.offer(Instant::now(), strength, found);
            }
        }
        let _ = timeout(CALL_TIMEOUT, adapter.stop_scan()).await;
        sleep(SETTLE_DELAY).await;
        if cancelled() {
            return Ok(None);
        }
        Ok(candidates.into_best().map(|(_, found)| found))
    }
}

async fn bounded<T, E>(what: &str, io: impl Future<Output = Result<T, E>>) -> Result<T>
where
    E: std::error::Error + Send + Sync + 'static,
{
    match timeout(CALL_TIMEOUT, io).await {
        Ok(result) => result.with_context(|| format!("{what} failed")),
        Err(_) => bail!("timed out {what}"),
    }
}

pub async fn is_connected(p: &Peripheral) -> bool {
    matches!(timeout(CALL_TIMEOUT, p.is_connected()).await, Ok(Ok(true)))
}

/// Drop the link, waiting only briefly: there is nothing left to do about an
/// error.
pub async fn close_link(p: &Peripheral) {
    let _ = timeout(CALL_TIMEOUT, p.disconnect()).await;
}

/// The link operations [`open_link_via`] needs. Kept small on purpose, so the
/// connect and discovery decisions can be tested without a radio (tests at
/// the bottom of this file); [`BleLinkPeripheral`] is the real implementation.
trait BleLink {
    fn connect(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>>;
    fn disconnect(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>>;
    fn is_connected(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>>;
    fn discover_services(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>>;
    /// The characteristics known from the discovery calls so far.
    fn known_characteristics(&self) -> Vec<Uuid>;
}

/// [`BleLink`] over a real [`Peripheral`], applying the timeouts this module
/// has always applied.
struct BleLinkPeripheral<'a>(&'a Peripheral);

impl BleLink for BleLinkPeripheral<'_> {
    fn connect(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>> {
        Box::pin(async move { self.0.connect().await })
    }

    fn disconnect(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>> {
        Box::pin(async move { self.0.disconnect().await })
    }

    fn is_connected(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(async move {
            matches!(
                timeout(CALL_TIMEOUT, self.0.is_connected()).await,
                Ok(Ok(true))
            )
        })
    }

    fn discover_services(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>> {
        Box::pin(async move { self.0.discover_services().await })
    }

    fn known_characteristics(&self) -> Vec<Uuid> {
        self.0.characteristics().into_iter().map(|c| c.uuid).collect()
    }
}

/// Connect without pairing and discover services until every one of `required`
/// characteristics is known. The link is closed again on failure.
pub async fn open_link(p: &Peripheral, required: &[Uuid], logger: &AppLogger) -> Result<()> {
    let result = async {
        trust_on_bluez(p, logger).await;
        open_link_via(&BleLinkPeripheral(p), required, logger).await
    }
    .await;
    if result.is_err() {
        close_link(p).await;
    }
    result
}

/// The connect-then-discover sequence over any [`BleLink`], so the tests can
/// drive it without a radio. Every wait is a plain `await`, so a caller that
/// cancels (its `select!` drops this future) still works as before.
async fn open_link_via<L: BleLink>(p: &L, required: &[Uuid], logger: &AppLogger) -> Result<()> {
    connect_step(p, logger, 1).await?;
    sleep(SETTLE_DELAY).await;
    discover(p, required, logger, &DiscoverPolicy::default()).await
}

/// Timings and platform rule of the discovery loop. The defaults are the
/// production ones; the tests use shorter deadlines so the deadline paths run
/// quickly, and pass the rule explicitly so both behaviours are tested on
/// every platform.
#[derive(Clone, Copy)]
struct DiscoverPolicy {
    deadline: Duration,
    retry: Duration,
    /// Whether two `Ok`-with-an-empty-list answers in a row may trigger the
    /// one reconnect. On Linux an empty list right after connecting is normal
    /// (BlueZ has not resolved the services yet) and the loop simply waits.
    /// On the other backends a dead link swallows the `Unreachable` status of
    /// the service call and answers `Ok` with nothing, so there two empty
    /// answers in a row mean the link is gone.
    reconnect_on_empty: bool,
}

impl Default for DiscoverPolicy {
    fn default() -> Self {
        Self {
            deadline: DISCOVER_TIMEOUT,
            retry: DISCOVER_RETRY_DELAY,
            reconnect_on_empty: cfg!(not(target_os = "linux")),
        }
    }
}

/// Connect and get the backend ready for service discovery.
///
/// On Linux the connect call is raced against a watcher of the link itself -
/// unchanged, because BlueZ never answers the connect call for some devices
/// even though the link comes up. Everywhere else the call is awaited to
/// completion instead: abandoning it mid-call leaves the backend without the
/// GATT objects discovery needs, while the link flag can still say
/// "connected". Worst case with the retry below: two `CONNECT_TIMEOUT`s.
#[cfg(target_os = "linux")]
async fn connect_step<L: BleLink>(p: &L, logger: &AppLogger, attempt: usize) -> Result<()> {
    let start = Instant::now();
    // BlueZ never answers the connect call for some devices even though the link
    // comes up, so the link itself is watched as well.
    let link_up = async {
        loop {
            sleep(Duration::from_secs(1)).await;
            if p.is_connected().await {
                return;
            }
        }
    };
    let result = tokio::select! {
        result = p.connect() => match result {
            Ok(()) => Ok(()),
            Err(_) if p.is_connected().await => Ok(()),
            Err(e) => Err(e).context("could not connect"),
        },
        () = link_up => Ok(()),
        () = sleep(CONNECT_TIMEOUT) => bail!("timed out connecting"),
    };
    match &result {
        Ok(()) => logger.debug(format!(
            "BLE: connect attempt {attempt}: link up after {} ms",
            start.elapsed().as_millis()
        )),
        Err(e) => logger.warn(format!(
            "BLE: connect attempt {attempt}: {e:#} after {} ms",
            start.elapsed().as_millis()
        )),
    }
    result
}

#[cfg(not(target_os = "linux"))]
async fn connect_step<L: BleLink>(p: &L, logger: &AppLogger, attempt: usize) -> Result<()> {
    connect_awaited(p, logger, attempt).await
}

/// Await the connect call to completion, retrying once after an error.
///
/// The link flag never excuses an error: on these backends the objects
/// discovery needs are stored only by a completed call, and the flag can
/// outlive the link. This is what every non-Linux platform runs; the tests
/// drive it on every platform.
#[cfg_attr(target_os = "linux", allow(dead_code))]
async fn connect_awaited<L: BleLink>(p: &L, logger: &AppLogger, attempt: usize) -> Result<()> {
    let start = Instant::now();
    match timeout(CONNECT_TIMEOUT, p.connect()).await {
        Ok(Ok(())) => {
            logger.debug(format!(
                "BLE: connect attempt {attempt}: connected after {} ms",
                start.elapsed().as_millis()
            ));
            Ok(())
        }
        Ok(Err(first)) => {
            logger.warn(format!(
                "BLE: connect attempt {attempt}: {first} after {} ms - closing the link and trying once more",
                start.elapsed().as_millis()
            ));
            let _ = timeout(CALL_TIMEOUT, p.disconnect()).await;
            sleep(SETTLE_DELAY).await;
            match timeout(CONNECT_TIMEOUT, p.connect()).await {
                Ok(Ok(())) => {
                    logger.debug(format!(
                        "BLE: connect attempt {attempt} (retry): connected after {} ms",
                        start.elapsed().as_millis()
                    ));
                    Ok(())
                }
                Ok(Err(second)) => {
                    Err(second).context(format!("could not connect (first attempt: {first})"))
                }
                Err(_) => bail!("timed out connecting (retry)"),
            }
        }
        Err(_) => bail!("timed out connecting"),
    }
}

/// The characteristics a device offers, as a stable log list: deduplicated
/// and sorted, so two runs of the same unit compare directly.
fn offered_list(found: &[Uuid]) -> String {
    let mut uuids = found.to_vec();
    uuids.sort();
    uuids.dedup();
    uuids
        .iter()
        .map(Uuid::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Discover until every one of `required` is known.
///
/// `NotConnected` (the backend holds no GATT objects at all) means the link
/// is not really there, even when the link flag says otherwise: it gets one
/// reconnect - close, connect, settle - on every platform, and a second
/// `NotConnected` fails at once instead of looping to the deadline.
///
/// An `Ok` with an empty list means something different per platform. Right
/// after connecting, Linux has not resolved the services yet, so the loop
/// waits it out exactly as before. On the other backends a dead link swallows
/// the `Unreachable` status of the service call and answers `Ok` with
/// nothing, so there two empty answers in a row - with the normal retry pause
/// between them - trigger the one reconnect, shared with the `NotConnected`
/// one. Worst case with the reconnect: `DISCOVER_TIMEOUT` twice, plus the
/// connect calls inside it.
async fn discover<L: BleLink>(
    p: &L,
    required: &[Uuid],
    logger: &AppLogger,
    policy: &DiscoverPolicy,
) -> Result<()> {
    let mut deadline = Instant::now() + policy.deadline;
    let mut reconnects = 0;
    let mut consecutive_empty = 0;
    let mut attempt = 0;
    loop {
        attempt += 1;
        // Right after connecting the list can still be empty or incomplete.
        let call = timeout(CALL_TIMEOUT, p.discover_services()).await;
        let found = p.known_characteristics();
        let missing: Vec<_> = required
            .iter()
            .filter(|uuid| !found.contains(*uuid))
            .collect();
        if missing.is_empty() {
            logger.debug(format!(
                "BLE: discovery attempt {attempt}: {} characteristics known",
                found.len()
            ));
            return Ok(());
        }
        let not_connected = matches!(call, Ok(Err(btleplug::Error::NotConnected)));
        let empty = matches!(call, Ok(Ok(()))) && found.is_empty();
        consecutive_empty = if empty { consecutive_empty + 1 } else { 0 };
        // On Linux an empty list right after connecting is normal and the
        // loop simply waits; elsewhere two empty answers in a row mean the
        // dead link that answers `Ok` with nothing.
        let empty_reconnect = policy.reconnect_on_empty && consecutive_empty >= 2;
        if (not_connected || empty_reconnect) && reconnects == 0 {
            reconnects = 1;
            consecutive_empty = 0;
            logger.warn(format!(
                "BLE: discovery attempt {attempt}: {} - closing the link and reconnecting once",
                if not_connected {
                    "the unit reports Not connected"
                } else {
                    "two empty service lists in a row"
                },
            ));
            let _ = timeout(CALL_TIMEOUT, p.disconnect()).await;
            connect_step(p, logger, attempt + 1)
                .await
                .context("the reconnect after a failed discovery failed")?;
            sleep(SETTLE_DELAY).await;
            // A fresh budget: the reconnect restarted the discovery.
            deadline = Instant::now() + policy.deadline;
            continue;
        }
        if not_connected {
            bail!(
                "the unit still reports Not connected after one reconnect - the GATT link never came up"
            );
        }
        if Instant::now() >= deadline {
            if let Ok(Err(e)) = call {
                return Err(e).context("service discovery failed");
            }
            // The conclusive fact for a unit that does not speak the
            // expected dialect: which characteristics it does offer. The
            // 2026-12-20 tester's unit connected over BLE but offered none
            // of the V3 ones, and the log could not say what it offered
            // instead. UUIDs are protocol constants, never unit data.
            logger.warn(format!(
                "BLE: discovery gave up; the device offers {} characteristic(s): {}",
                found.len(),
                offered_list(&found)
            ));
            bail!("the device does not offer the characteristics {missing:?}");
        }
        let connected = p.is_connected().await;
        if !connected {
            bail!("the device dropped the link during service discovery");
        }
        logger.debug(format!(
            "BLE: discovery attempt {attempt}: {}, connected: {connected}",
            match &call {
                Ok(Ok(())) => format!("{}/{} characteristics", found.len(), required.len()),
                Ok(Err(e)) => format!("error {e}"),
                Err(_) => "the call timed out".to_string(),
            }
        ));
        sleep(policy.retry).await;
    }
}

/// BlueZ treats a device that is neither paired nor trusted as temporary and
/// may drop it before its services are resolved. Trusting it is a local flag,
/// not pairing. `btleplug` has no call for it. Best effort: without
/// `bluetoothctl` the connection is tried anyway.
#[cfg(target_os = "linux")]
async fn trust_on_bluez(p: &Peripheral, logger: &AppLogger) {
    let trusted = tokio::process::Command::new("bluetoothctl")
        .args(["trust", &p.address().to_string()])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match timeout(Duration::from_secs(3), trusted).await {
        Ok(Ok(output)) if output.status.success() => {}
        Ok(Ok(output)) => logger.debug(format!("bluetoothctl trust: {}", output.status)),
        Ok(Err(e)) => logger.debug(format!("bluetoothctl is not available: {e}")),
        Err(_) => logger.debug("bluetoothctl trust timed out"),
    }
}

#[cfg(not(target_os = "linux"))]
async fn trust_on_bluez(_p: &Peripheral, _logger: &AppLogger) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logger::AppLogger;
    use crate::testdirs::TempDirGuard;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;

    fn test_logger(tag: &str) -> (TempDirGuard, AppLogger) {
        let guard = TempDirGuard::new(tag);
        let logger = AppLogger::new_with_rotation(guard.path().join("appLog.log"), true, false);
        (guard, logger)
    }

    fn req() -> [Uuid; 2] {
        [Uuid::from_u128(1), Uuid::from_u128(2)]
    }

    /// What one `connect()` call of the [`FakeLink`] does.
    #[derive(Clone, Copy)]
    enum ConnectStep {
        /// Succeeds at once.
        Ok,
        /// Fails at once.
        Err,
        /// Succeeds after a pause - slower than the watcher's 1 s poll.
        SlowOk(Duration),
        /// Never answers: the BlueZ hang the Linux watcher exists for.
        Hangs,
    }

    /// What one `discover_services()` call of the [`FakeLink`] does.
    #[derive(Clone)]
    enum DiscoverStep {
        NotConnected,
        /// Ok, but nothing is known - what a dead Windows link gives.
        EmptyOk,
        /// Ok, and these characteristics become known.
        OkWith(Vec<Uuid>),
    }

    /// A link without a radio: scripted connect/discover answers, counted
    /// calls, and a connection flag the code under test reads like btleplug's.
    struct FakeLink {
        connect_script: StdMutex<Vec<ConnectStep>>,
        discover_script: StdMutex<Vec<DiscoverStep>>,
        connects: AtomicUsize,
        connects_index: AtomicUsize,
        disconnects: AtomicUsize,
        /// Connect calls that ran to completion; a `Hangs` step never does.
        connect_completed: AtomicUsize,
        discover_index: AtomicUsize,
        connected: AtomicBool,
        /// Hang test: `is_connected` answers true this long after the first
        /// connect call, whatever the connect step does.
        hang_flag_after: Option<Duration>,
        first_connect_at: StdMutex<Option<Instant>>,
        characteristics: StdMutex<Vec<Uuid>>,
    }

    impl FakeLink {
        fn new(connect: Vec<ConnectStep>, discover: Vec<DiscoverStep>) -> Self {
            Self {
                connect_script: StdMutex::new(connect),
                discover_script: StdMutex::new(discover),
                connects: AtomicUsize::new(0),
                connects_index: AtomicUsize::new(0),
                disconnects: AtomicUsize::new(0),
                connect_completed: AtomicUsize::new(0),
                discover_index: AtomicUsize::new(0),
                connected: AtomicBool::new(false),
                hang_flag_after: None,
                first_connect_at: StdMutex::new(None),
                characteristics: StdMutex::new(Vec::new()),
            }
        }
    }

    /// The scripted step for a call: the script position, clamped to the last
    /// entry once the script is used up, so a one-entry script repeats.
    fn next_step<T: Clone>(script: &StdMutex<Vec<T>>, index: &AtomicUsize) -> Option<T> {
        let script = script.lock().unwrap();
        let i = index.fetch_add(1, Ordering::SeqCst);
        script.get(i).cloned().or_else(|| script.last().cloned())
    }

    impl BleLink for FakeLink {
        fn connect(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>> {
            Box::pin(async move {
                if self.connects.fetch_add(1, Ordering::SeqCst) == 0 {
                    *self.first_connect_at.lock().unwrap() = Some(Instant::now());
                }
                match next_step(&self.connect_script, &self.connects_index) {
                    None | Some(ConnectStep::Ok) => {
                        self.connect_completed.fetch_add(1, Ordering::SeqCst);
                        self.connected.store(true, Ordering::SeqCst);
                        Ok(())
                    }
                    Some(ConnectStep::Err) => {
                        Err(btleplug::Error::TimedOut(Duration::from_millis(1)))
                    }
                    Some(ConnectStep::SlowOk(d)) => {
                        sleep(d).await;
                        self.connect_completed.fetch_add(1, Ordering::SeqCst);
                        self.connected.store(true, Ordering::SeqCst);
                        Ok(())
                    }
                    Some(ConnectStep::Hangs) => std::future::pending().await,
                }
            })
        }

        fn disconnect(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>> {
            Box::pin(async move {
                self.disconnects.fetch_add(1, Ordering::SeqCst);
                self.connected.store(false, Ordering::SeqCst);
                Ok(())
            })
        }

        fn is_connected(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
            Box::pin(async move {
                if self.connected.load(Ordering::SeqCst) {
                    return true;
                }
                if let Some(after) = self.hang_flag_after {
                    if let Some(at) = *self.first_connect_at.lock().unwrap() {
                        return at.elapsed() >= after;
                    }
                }
                false
            })
        }

        fn discover_services(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>> {
            Box::pin(async move {
                match next_step(&self.discover_script, &self.discover_index) {
                    None | Some(DiscoverStep::NotConnected) => Err(btleplug::Error::NotConnected),
                    Some(DiscoverStep::EmptyOk) => Ok(()),
                    Some(DiscoverStep::OkWith(uuids)) => {
                        self.characteristics.lock().unwrap().extend(uuids);
                        Ok(())
                    }
                }
            })
        }

        fn known_characteristics(&self) -> Vec<Uuid> {
            self.characteristics.lock().unwrap().clone()
        }
    }

    // `connect_awaited` is what every non-Linux platform runs; the tests drive
    // it here, on whatever platform runs the suite.

    #[tokio::test]
    async fn a_connect_slower_than_a_second_is_not_abandoned_off_linux() {
        let (_guard, logger) = test_logger("ble-slow-connect");
        let link = FakeLink::new(vec![ConnectStep::SlowOk(Duration::from_millis(1400))], vec![]);
        let start = Instant::now();
        connect_awaited(&link, &logger, 1).await.expect("connect");
        assert!(
            start.elapsed() >= Duration::from_millis(1300),
            "the call was waited out, not abandoned at the 1 s poll"
        );
        assert_eq!(
            link.connect_completed.load(Ordering::SeqCst),
            1,
            "the connect call ran to completion"
        );
    }

    #[tokio::test]
    async fn a_failed_connect_is_closed_and_retried_once_off_linux() {
        let (_guard, logger) = test_logger("ble-retry");
        let link = FakeLink::new(vec![ConnectStep::Err, ConnectStep::Ok], vec![]);
        connect_awaited(&link, &logger, 1).await.expect("retry succeeds");
        assert_eq!(link.connects.load(Ordering::SeqCst), 2);
        assert_eq!(link.disconnects.load(Ordering::SeqCst), 1, "closed before the retry");
    }

    #[tokio::test]
    async fn two_failed_connects_return_the_error_off_linux() {
        let (_guard, logger) = test_logger("ble-two-failures");
        let link = FakeLink::new(vec![ConnectStep::Err], vec![]);
        let e = connect_awaited(&link, &logger, 1).await.unwrap_err();
        assert!(format!("{e:#}").contains("could not connect"), "{e:#}");
        assert_eq!(link.connects.load(Ordering::SeqCst), 2, "exactly one retry");
    }

    #[tokio::test]
    async fn the_happy_path_connects_and_discovers_once() {
        let (_guard, logger) = test_logger("ble-happy");
        let required = req();
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![DiscoverStep::OkWith(required.to_vec())],
        );
        open_link_via(&link, &required, &logger).await.expect("open_link_via");
        assert_eq!(link.connects.load(Ordering::SeqCst), 1);
        assert_eq!(link.disconnects.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn discovery_recovers_with_one_reconnect() {
        let (_guard, logger) = test_logger("ble-recover");
        let required = req();
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![DiscoverStep::NotConnected, DiscoverStep::OkWith(required.to_vec())],
        );
        open_link_via(&link, &required, &logger).await.expect("recovers");
        assert_eq!(link.connects.load(Ordering::SeqCst), 2);
        assert_eq!(link.disconnects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_second_not_connected_fails_at_once() {
        let (_guard, logger) = test_logger("ble-not-connected-twice");
        let required = req();
        let link = FakeLink::new(vec![ConnectStep::Ok], vec![DiscoverStep::NotConnected]);
        let start = Instant::now();
        let e = open_link_via(&link, &required, &logger).await.unwrap_err();
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "no 15 s loop, took {:?}",
            start.elapsed()
        );
        assert!(
            format!("{e:#}").contains("still reports Not connected"),
            "{e:#}"
        );
        assert_eq!(link.connects.load(Ordering::SeqCst), 2, "one reconnect, then give up");
    }

    #[tokio::test]
    async fn an_empty_discovery_gets_one_reconnect_and_then_stops_reconnecting() {
        let (_guard, logger) = test_logger("ble-empty-budget");
        let required = req();
        // What a dead Windows link gives: Ok, but the list stays empty.
        let link = FakeLink::new(vec![ConnectStep::Ok], vec![DiscoverStep::EmptyOk]);
        // The link is up when discovery starts; only its answers are scripted.
        link.connected.store(true, Ordering::SeqCst);
        let policy = DiscoverPolicy {
            deadline: Duration::from_millis(400),
            retry: Duration::from_millis(50),
            reconnect_on_empty: true,
        };
        let start = Instant::now();
        let e = discover(&link, &required, &logger, &policy).await.unwrap_err();
        assert!(format!("{e:#}").contains("does not offer"), "{e:#}");
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_eq!(
            link.connects.load(Ordering::SeqCst),
            1,
            "the one reconnect happened, and the budget is shared - no second one"
        );
        assert_eq!(link.disconnects.load(Ordering::SeqCst), 1);
    }

    /// A unit that speaks another dialect: when discovery gives up, the log
    /// says which characteristics the device does offer, so the next log
    /// names the mismatch instead of a support round asking for it. The
    /// 2026-12-20 tester's unit connected over BLE but offered none of the
    /// V3 characteristics, and the log could not say what it offered instead.
    #[tokio::test]
    async fn a_giving_up_discovery_logs_what_the_device_offers() {
        let (guard, logger) = test_logger("ble-offered");
        let required = req();
        // The device offers two characteristics, one of them twice, and
        // neither is required: discovery runs to its deadline and gives up.
        let offered = [Uuid::from_u128(11), Uuid::from_u128(10), Uuid::from_u128(10)];
        let policy = DiscoverPolicy {
            deadline: Duration::from_millis(400),
            retry: Duration::from_millis(50),
            reconnect_on_empty: true,
        };
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![DiscoverStep::OkWith(offered.to_vec())],
        );
        link.connected.store(true, Ordering::SeqCst);
        let e = discover(&link, &required, &logger, &policy).await.unwrap_err();
        assert!(format!("{e:#}").contains("does not offer"), "{e:#}");
        // The file thread writes asynchronously: flush before reading.
        logger.flush_now();
        let text =
            std::fs::read_to_string(guard.path().join("appLog.log")).unwrap_or_default();
        assert!(
            text.contains("00000000-0000-0000-0000-00000000000a")
                && text.contains("00000000-0000-0000-0000-00000000000b"),
            "the offered characteristics are not in the log: {text}"
        );
        assert_eq!(
            text.matches("00000000-0000-0000-0000-00000000000a").count(),
            1,
            "the duplicate was deduplicated: {text}"
        );
        let at_a = text.find("00000000-0000-0000-0000-00000000000a").unwrap();
        let at_b = text.find("00000000-0000-0000-0000-00000000000b").unwrap();
        assert!(at_a < at_b, "the list is sorted: {text}");
    }

    /// The offered list is stable: sorted and deduplicated.
    #[test]
    fn the_offered_list_is_sorted_and_deduplicated() {
        let found = [
            Uuid::from_u128(11),
            Uuid::from_u128(10),
            Uuid::from_u128(11),
        ];
        assert_eq!(
            offered_list(&found),
            "00000000-0000-0000-0000-00000000000a, 00000000-0000-0000-0000-00000000000b"
        );
    }

    #[tokio::test]
    async fn the_linux_policy_waits_out_an_empty_list_and_succeeds() {
        let (_guard, logger) = test_logger("ble-linux-empty");
        let required = req();
        // The Linux rule: an empty list right after connecting is normal.
        let policy = DiscoverPolicy {
            deadline: Duration::from_secs(2),
            retry: Duration::from_millis(50),
            reconnect_on_empty: false,
        };
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![DiscoverStep::EmptyOk, DiscoverStep::OkWith(required.to_vec())],
        );
        link.connected.store(true, Ordering::SeqCst);
        discover(&link, &required, &logger, &policy)
            .await
            .expect("the services resolve and the discovery succeeds");
        assert_eq!(link.connects.load(Ordering::SeqCst), 0, "no reconnect");
        assert_eq!(link.disconnects.load(Ordering::SeqCst), 0, "no disconnect");
    }

    #[tokio::test]
    async fn one_empty_answer_alone_does_not_reconnect_off_linux() {
        let (_guard, logger) = test_logger("ble-one-empty");
        let required = req();
        let policy = DiscoverPolicy {
            deadline: Duration::from_secs(2),
            retry: Duration::from_millis(50),
            reconnect_on_empty: true,
        };
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![DiscoverStep::EmptyOk, DiscoverStep::OkWith(required.to_vec())],
        );
        link.connected.store(true, Ordering::SeqCst);
        discover(&link, &required, &logger, &policy)
            .await
            .expect("succeeds");
        assert_eq!(
            link.connects.load(Ordering::SeqCst),
            0,
            "one empty answer does not reconnect"
        );
        assert_eq!(link.disconnects.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn two_empty_answers_in_a_row_reconnect_once_off_linux() {
        let (_guard, logger) = test_logger("ble-two-empties");
        let required = req();
        let policy = DiscoverPolicy {
            deadline: Duration::from_secs(2),
            retry: Duration::from_millis(50),
            reconnect_on_empty: true,
        };
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![
                DiscoverStep::EmptyOk,
                DiscoverStep::EmptyOk,
                DiscoverStep::OkWith(required.to_vec()),
            ],
        );
        link.connected.store(true, Ordering::SeqCst);
        discover(&link, &required, &logger, &policy)
            .await
            .expect("recovers");
        assert_eq!(link.connects.load(Ordering::SeqCst), 1, "exactly one reconnect");
        assert_eq!(link.disconnects.load(Ordering::SeqCst), 1);
    }

    // The Linux watcher is the unchanged BlueZ behaviour; these two run only
    // where the Linux `connect_step` compiles.

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_linux_watcher_still_rescues_a_connect_that_never_answers() {
        let (_guard, logger) = test_logger("ble-linux-watcher");
        let mut link = FakeLink::new(vec![ConnectStep::Hangs], vec![]);
        link.hang_flag_after = Some(Duration::from_millis(1100));
        let start = Instant::now();
        connect_step(&link, &logger, 1).await.expect("watcher");
        assert!(start.elapsed() >= Duration::from_secs(1));
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(
            link.connect_completed.load(Ordering::SeqCst),
            0,
            "the connect call never completed; the watcher carried the link"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_linux_fallback_still_accepts_an_error_when_the_link_is_up() {
        let (_guard, logger) = test_logger("ble-linux-fallback");
        let link = FakeLink::new(vec![ConnectStep::Err], vec![]);
        link.connected.store(true, Ordering::SeqCst);
        connect_step(&link, &logger, 1).await.expect("unchanged fallback");
        assert_eq!(link.connects.load(Ordering::SeqCst), 1, "no retry on Linux");
    }
}
