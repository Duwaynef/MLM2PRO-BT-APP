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

/// Wait for a usable advertised name on the best candidate before the scan
/// stops. Some stacks deliver the name only in the scan response, which can
/// arrive after the advertisement that matched, and a connected device does
/// not advertise at all.
#[derive(Clone, Copy, Debug)]
pub struct FreshNameWait {
    /// How long to poll for the name.
    pub timeout: Duration,
    /// The shortest name that counts.
    pub min_len: usize,
}

/// How [`BleCentral::find_device_with`] scans. The defaults are those of
/// [`BleCentral::find_device`].
pub struct ScanOptions<'a> {
    /// Sees the properties of every advertisement, before the filter.
    pub observe_any: Option<&'a mut (dyn FnMut(&PeripheralProperties) + Send)>,
    /// Sees the properties of every advertisement the filter accepts.
    pub observe_match: Option<&'a mut (dyn FnMut(&PeripheralProperties) + Send)>,
    /// Only devices that are in range now (with a signal, or already
    /// connected) become candidates.
    pub require_in_range: bool,
    /// Keep the scan running until the best candidate's name arrived.
    pub fresh_name: Option<FreshNameWait>,
}

impl Default for ScanOptions<'_> {
    fn default() -> Self {
        Self {
            observe_any: None,
            observe_match: None,
            require_in_range: true,
            fresh_name: None,
        }
    }
}

/// The computer's Bluetooth adapter, opened on first use.
#[derive(Default)]
pub struct BleCentral {
    manager: Mutex<Option<Manager>>,
}

impl BleCentral {
    /// The one adapter cache of the app: every driver that shares it opens
    /// one `btleplug` manager between them instead of one each.
    pub fn shared() -> std::sync::Arc<BleCentral> {
        static SHARED: std::sync::OnceLock<std::sync::Arc<BleCentral>> = std::sync::OnceLock::new();
        std::sync::Arc::clone(SHARED.get_or_init(Default::default))
    }

    /// The peripherals the operating system already knows, ranked by how
    /// well they match `filter`. `None` when this computer has no adapter.
    pub async fn known_devices(
        &self,
        filter: &DeviceFilter,
    ) -> Result<Option<Vec<(MatchStrength, Peripheral)>>> {
        let Some(adapter) = self.adapter().await? else {
            return Ok(None);
        };
        let known = match timeout(CALL_TIMEOUT, adapter.peripherals()).await {
            Ok(Ok(known)) => known,
            _ => Vec::new(),
        };
        Ok(Some(super::rank_known_peripherals(filter, known).await))
    }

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
        mut observe: impl FnMut(&PeripheralProperties) + Send,
    ) -> Result<Option<FoundDevice>> {
        let mut options = ScanOptions {
            observe_match: Some(&mut observe),
            ..ScanOptions::default()
        };
        self.find_device_with(filter, window, cancelled, &mut options)
            .await
    }

    /// The scan behind [`find_device`] and [`find_device_observing`], with
    /// every option a driver may need: sightings before the filter, devices
    /// that are only listed, and the wait for a late advertised name.
    pub async fn find_device_with(
        &self,
        filter: &DeviceFilter,
        window: Duration,
        cancelled: impl Fn() -> bool,
        options: &mut ScanOptions<'_>,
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
            if let Some(observe) = options.observe_any.as_mut() {
                observe(&properties);
            }
            let Some(strength) = filter.classify(&properties, &id.to_string()) else {
                continue;
            };
            if let Some(observe) = options.observe_match.as_mut() {
                observe(&properties);
            }
            // A device somebody is already connected to does not advertise.
            if !options.require_in_range
                || properties.rssi.is_some()
                || is_connected(&peripheral).await
            {
                let found = FoundDevice {
                    peripheral,
                    strength,
                    properties,
                };
                candidates.offer(Instant::now(), strength, found);
            }
        }
        let best = candidates.into_best().map(|(_, found)| found);
        // The name has to arrive while the scan still runs.
        if let (Some(wait), Some(found)) = (options.fresh_name, best.as_ref()) {
            wait_for_local_name(&found.peripheral, wait, &cancelled).await;
        }
        let _ = timeout(CALL_TIMEOUT, adapter.stop_scan()).await;
        sleep(SETTLE_DELAY).await;
        if cancelled() {
            return Ok(None);
        }
        Ok(best)
    }
}

/// Poll `p`'s advertised name every 200 ms until it is at least
/// `wait.min_len` bytes long, `wait.timeout` passed or the scan is cancelled.
async fn wait_for_local_name(p: &Peripheral, wait: FreshNameWait, cancelled: &impl Fn() -> bool) {
    let deadline = Instant::now() + wait.timeout;
    loop {
        let usable = super::peripheral_local_name(p)
            .await
            .is_some_and(|name| name.len() >= wait.min_len);
        if usable || cancelled() || Instant::now() >= deadline {
            return;
        }
        sleep(Duration::from_millis(200)).await;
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
    close_link_within(p, CALL_TIMEOUT).await;
}

/// [`close_link`] with the caller's wait. Every disconnect of a driver goes
/// through here, so the bond policy can undo trust and bond after it.
pub async fn close_link_within(p: &Peripheral, limit: Duration) {
    let _ = timeout(limit, p.disconnect()).await;
    super::bond_policy::on_disconnect(p.address().to_string(), None).await;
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
    /// The platform whose refused-connect hint applies (tests override it).
    fn platform(&self) -> super::win_diag::Platform {
        super::win_diag::Platform::current()
    }
    /// Windows only: the diagnostic line once per connect (radio, USB link).
    fn preflight_diagnostic(&self) -> Pin<Box<dyn Future<Output = Option<String>> + Send + '_>> {
        Box::pin(async { None })
    }
    /// Windows only: the diagnostic for a failed connect call.
    fn failure_diagnostic(
        &self,
        _what: &'static str,
        _elapsed_ms: u128,
    ) -> Pin<Box<dyn Future<Output = Option<super::win_diag::FailureReport>> + Send + '_>> {
        Box::pin(async { None })
    }
    /// Windows only: remove the system's pairing with the unit. `Ok(true)`
    /// when one was removed.
    fn remove_stale_pairing(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + '_>> {
        Box::pin(async { Ok(false) })
    }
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
        self.0
            .characteristics()
            .into_iter()
            .map(|c| c.uuid)
            .collect()
    }

    #[cfg(windows)]
    fn preflight_diagnostic(&self) -> Pin<Box<dyn Future<Output = Option<String>> + Send + '_>> {
        Box::pin(async move {
            let task = tokio::task::spawn_blocking(super::win_diag::preflight);
            let limit = super::win_diag::PROBE_LIMIT + Duration::from_secs(1);
            match timeout(limit, task).await {
                Ok(Ok(line)) => Some(line),
                Ok(Err(e)) => Some(format!("BLE Windows diagnostic: preflight failed: {e}")),
                Err(_) => Some("BLE Windows diagnostic: preflight timed out".to_string()),
            }
        })
    }

    #[cfg(windows)]
    fn failure_diagnostic(
        &self,
        what: &'static str,
        elapsed_ms: u128,
    ) -> Pin<Box<dyn Future<Output = Option<super::win_diag::FailureReport>> + Send + '_>> {
        Box::pin(async move {
            let mac = self.0.address().into_inner();
            let task = tokio::task::spawn_blocking(move || super::win_diag::probe_blocking(mac));
            let limit = super::win_diag::PROBE_LIMIT + Duration::from_secs(1);
            let rssi = timeout(Duration::from_secs(1), self.0.properties())
                .await
                .ok()
                .and_then(|r| r.ok().flatten())
                .and_then(|p| p.rssi);
            let mut probe = match timeout(limit, task).await {
                Ok(Ok(probe)) => probe,
                Ok(Err(e)) => super::win_diag::Probe {
                    note: Some(format!("probe failed: {e}")),
                    ..Default::default()
                },
                Err(_) => super::win_diag::Probe {
                    note: Some("probe timed out".to_string()),
                    ..Default::default()
                },
            };
            probe.rssi = rssi;
            Some(super::win_diag::FailureReport {
                line: super::win_diag::failure_line(what, elapsed_ms, &probe),
                paired: probe.is_paired,
            })
        })
    }

    #[cfg(windows)]
    fn remove_stale_pairing(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + '_>> {
        Box::pin(async move {
            let mac = self.0.address().into_inner();
            let task =
                tokio::task::spawn_blocking(move || super::bond::unpair_ble_device_blocking(mac));
            match timeout(super::win_diag::UNPAIR_LIMIT, task).await {
                Ok(Ok(result)) => result,
                Ok(Err(e)) => Err(format!("the unpair task ended unexpectedly: {e}")),
                Err(_) => Err(format!(
                    "timed out after {} s",
                    super::win_diag::UNPAIR_LIMIT.as_secs()
                )),
            }
        })
    }
}

/// Which characteristics service discovery waits for.
#[derive(Clone, Copy, Debug)]
pub enum Needed<'a> {
    /// Every one of these.
    All(&'a [Uuid]),
    /// Every one of at least one of these sets: for a driver that accepts
    /// more than one firmware dialect and decides after discovery.
    AnyOf(&'a [&'a [Uuid]]),
    /// Whatever the device offers, as long as it offers something: a
    /// read-only look at the list.
    Anything,
}

impl Needed<'_> {
    /// `None` once `found` satisfies the need, else what is still missing
    /// (for [`Needed::AnyOf`], of the set that is closest to complete).
    fn missing(&self, found: &[Uuid]) -> Option<Vec<Uuid>> {
        let missing_of = |set: &[Uuid]| -> Vec<Uuid> {
            set.iter()
                .filter(|uuid| !found.contains(uuid))
                .copied()
                .collect()
        };
        let missing = match self {
            Self::All(required) => missing_of(required),
            Self::AnyOf(sets) => sets
                .iter()
                .map(|set| missing_of(set))
                .min_by_key(Vec::len)
                .unwrap_or_default(),
            Self::Anything if found.is_empty() => return Some(Vec::new()),
            Self::Anything => Vec::new(),
        };
        (!missing.is_empty()).then_some(missing)
    }

    /// How many characteristics complete the need, for the progress log.
    fn wanted(&self) -> usize {
        match self {
            Self::All(required) => required.len(),
            Self::AnyOf(sets) => sets.iter().map(|set| set.len()).min().unwrap_or(0),
            Self::Anything => 1,
        }
    }
}

/// What [`open_link_with`] waits for, and how long each phase may take.
#[derive(Clone, Copy, Debug)]
pub struct LinkSpec<'a> {
    pub needed: Needed<'a>,
    /// Bound on one connect call.
    pub connect_timeout: Duration,
    /// Bound on the discovery loop (renewed once after its one reconnect).
    pub discover_timeout: Duration,
}

impl<'a> LinkSpec<'a> {
    /// The defaults [`open_link`] uses: every one of `required`, 20 s to
    /// connect, 15 s to discover.
    pub const fn all(required: &'a [Uuid]) -> Self {
        Self {
            needed: Needed::All(required),
            connect_timeout: CONNECT_TIMEOUT,
            discover_timeout: DISCOVER_TIMEOUT,
        }
    }
}

/// Connect without pairing and discover services until every one of `required`
/// characteristics is known. The link is closed again on failure.
pub async fn open_link(p: &Peripheral, required: &[Uuid], logger: &AppLogger) -> Result<()> {
    open_link_with(p, &LinkSpec::all(required), logger).await
}

/// [`open_link`] with the need and the timeouts chosen by the caller. The
/// link is closed again on failure. A discovery that ran out of time while
/// the service call itself kept timing out fails with "service discovery
/// timed out" ([`is_service_discovery_timeout`]), which is what the
/// [`StaleBondRetry`] recovery looks for.
pub async fn open_link_with(p: &Peripheral, spec: &LinkSpec<'_>, logger: &AppLogger) -> Result<()> {
    let result = async {
        super::bond_policy::on_connect(p.address().to_string(), logger).await;
        // The bond policy decides whether a pairing agent answers for this
        // link (an MLM2 unit, Linux): see `bond_policy::guard_link`.
        let name = super::peripheral_local_name(p).await;
        super::bond_policy::guard_link(
            &p.address().to_string(),
            name.as_deref(),
            logger,
            open_link_spec_via(&BleLinkPeripheral(p), spec, logger),
        )
        .await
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
#[cfg(test)]
async fn open_link_via<L: BleLink>(p: &L, required: &[Uuid], logger: &AppLogger) -> Result<()> {
    open_link_spec_via(p, &LinkSpec::all(required), logger).await
}

async fn open_link_spec_via<L: BleLink>(
    p: &L,
    spec: &LinkSpec<'_>,
    logger: &AppLogger,
) -> Result<()> {
    let policy = DiscoverPolicy {
        deadline: spec.discover_timeout,
        connect_timeout: spec.connect_timeout,
        ..DiscoverPolicy::default()
    };
    connect_step(p, logger, 1, policy.connect_timeout).await?;
    sleep(SETTLE_DELAY).await;
    discover(p, &spec.needed, logger, &policy).await
}

/// Timings and platform rule of the discovery loop. The defaults are the
/// production ones; the tests use shorter deadlines so the deadline paths run
/// quickly, and pass the rule explicitly so both behaviours are tested on
/// every platform.
#[derive(Clone, Copy)]
struct DiscoverPolicy {
    deadline: Duration,
    /// Bound on the connect call of the one reconnect.
    connect_timeout: Duration,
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
            connect_timeout: CONNECT_TIMEOUT,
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
async fn connect_step<L: BleLink>(
    p: &L,
    logger: &AppLogger,
    attempt: usize,
    limit: Duration,
) -> Result<()> {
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
        () = sleep(limit) => bail!("timed out connecting"),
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
async fn connect_step<L: BleLink>(
    p: &L,
    logger: &AppLogger,
    attempt: usize,
    limit: Duration,
) -> Result<()> {
    connect_awaited(p, logger, attempt, limit).await
}

/// Await the connect call to completion, retrying once after an error.
///
/// The link flag never excuses an error: on these backends the objects
/// discovery needs are stored only by a completed call, and the flag can
/// outlive the link. This is what every non-Linux platform runs; the tests
/// drive it on every platform.
#[cfg_attr(target_os = "linux", allow(dead_code))]
async fn connect_awaited<L: BleLink>(
    p: &L,
    logger: &AppLogger,
    attempt: usize,
    limit: Duration,
) -> Result<()> {
    if attempt == 1 {
        if let Some(line) = p.preflight_diagnostic().await {
            logger.info(line);
        }
    }
    let start = Instant::now();
    match timeout(limit, p.connect()).await {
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
            let mut paired = None;
            if let Some(report) = p
                .failure_diagnostic("first attempt", start.elapsed().as_millis())
                .await
            {
                logger.warn(report.line);
                paired = report.paired;
            }
            let _ = timeout(CALL_TIMEOUT, p.disconnect()).await;
            // A stale Windows pairing makes the system refuse the link; remove
            // it once, on the first call of a connect only, then retry.
            let mut removed = false;
            if attempt == 1
                && super::win_diag::should_remove_pairing(super::bond_policy::policy(), paired)
            {
                match p.remove_stale_pairing().await {
                    Ok(true) => {
                        removed = true;
                        logger.warn("BLE: removed a stale Windows pairing for the unit, retrying");
                        sleep(super::win_diag::AFTER_UNPAIR_DELAY).await;
                    }
                    Ok(false) => logger.debug("BLE: no Windows pairing to remove"),
                    Err(e) => {
                        logger.warn(format!("BLE: could not remove the Windows pairing: {e}"))
                    }
                }
            }
            sleep(SETTLE_DELAY).await;
            match timeout(limit, p.connect()).await {
                Ok(Ok(())) => {
                    logger.debug(format!(
                        "BLE: connect attempt {attempt} (retry): connected after {} ms",
                        start.elapsed().as_millis()
                    ));
                    Ok(())
                }
                Ok(Err(second)) => {
                    if let Some(report) = p
                        .failure_diagnostic("retry", start.elapsed().as_millis())
                        .await
                    {
                        logger.warn(report.line);
                    }
                    // The peripheral came from the scan's list, so it was found.
                    if let Some(hint) =
                        super::win_diag::refused_hint(p.platform(), true, true, removed)
                    {
                        logger.warn(format!("BLE: the connect was refused twice (removed pairing: {removed}): {second}"));
                        bail!("{hint}");
                    }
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

/// Discover until `needed` is known.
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
    needed: &Needed<'_>,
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
        let Some(missing) = needed.missing(&found) else {
            logger.debug(format!(
                "BLE: discovery attempt {attempt}: {} characteristics known",
                found.len()
            ));
            return Ok(());
        };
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
            connect_step(p, logger, attempt + 1, policy.connect_timeout)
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
            // The service call itself never answered: the hang a stale
            // BlueZ cache causes, which the stale-bond recovery looks for.
            if call.is_err() {
                bail!(
                    "service discovery timed out after {}s",
                    policy.deadline.as_secs()
                );
            }
            if matches!(needed, Needed::Anything) {
                bail!("the device does not offer any characteristics");
            }
            bail!("the device does not offer the characteristics {missing:?}");
        }
        let connected = p.is_connected().await;
        if !connected {
            bail!("the device dropped the link during service discovery");
        }
        logger.debug(format!(
            "BLE: discovery attempt {attempt}: {}, connected: {connected}",
            match &call {
                Ok(Ok(())) => format!("{}/{} characteristics", found.len(), needed.wanted()),
                Ok(Err(e)) => format!("error {e}"),
                Err(_) => "the call timed out".to_string(),
            }
        ));
        sleep(policy.retry).await;
    }
}

/// Whether a connect error says that GATT service discovery timed out. Both
/// the wording of this module's discovery and the driver's
/// `discover_services timed out after Ns` count.
pub fn is_service_discovery_timeout(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("service discovery timed out") || lower.contains("discover_services timed out")
}

/// The one-shot guard of the stale-bond recovery: the BlueZ cache of a device
/// is cleared at most once per connect attempt, and only after a discovery
/// timeout. A unit that connects normally never reaches it.
#[derive(Debug, Default)]
pub struct StaleBondRetry {
    cleared: bool,
}

impl StaleBondRetry {
    pub fn new() -> Self {
        Self::default()
    }

    /// `true` exactly once: for the first discovery timeout on Linux.
    pub fn should_clear(&mut self, error: &str) -> bool {
        if cfg!(target_os = "linux") && !self.cleared && is_service_discovery_timeout(error) {
            self.cleared = true;
            return true;
        }
        false
    }

    #[cfg(test)]
    pub fn already_cleared(&self) -> bool {
        self.cleared
    }
}

/// The hint shown when the retry after clearing the cache failed as well.
pub const STALE_BOND_HINT: &str = "Service discovery timed out \u{2014} try power-cycling the unit or removing it from Bluetooth settings";

/// Forget a device in BlueZ (`bluetoothctl remove`), so its cached GATT
/// database - stale after a firmware update - is rebuilt on the next connect.
/// Best effort: a missing `bluetoothctl` or an error is only logged.
pub async fn clear_bluez_cache(mac: &str, logger: &AppLogger) {
    if !cfg!(target_os = "linux") {
        return;
    }
    logger.info(format!(
        "BLE: clearing stale BlueZ cache for {} and retrying (helps after firmware updates when BlueZ's cached GATT database hangs)",
        crate::logger::redact_value(mac)
    ));
    super::bond_policy::on_stale_bond(mac.to_string(), logger).await;
    sleep(Duration::from_secs(1)).await;
}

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

    #[test]
    fn service_discovery_timeout_is_recognised() {
        assert!(is_service_discovery_timeout("Service discovery timed out"));
        assert!(is_service_discovery_timeout(
            "discover_services timed out after 15s"
        ));
        assert!(!is_service_discovery_timeout("connect timed out after 20s"));
        assert!(!is_service_discovery_timeout("the device dropped the link"));
    }

    #[test]
    fn stale_bond_clear_is_one_shot_and_only_after_a_timeout() {
        let mut g = StaleBondRetry::new();
        assert!(!g.should_clear("could not connect"));
        assert!(!g.already_cleared());
        if cfg!(target_os = "linux") {
            assert!(g.should_clear("Service discovery timed out"));
            assert!(g.already_cleared());
        }
        assert!(!g.should_clear("Service discovery timed out"));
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
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        Hangs,
    }

    /// What one `discover_services()` call of the [`FakeLink`] does.
    #[derive(Clone)]
    enum DiscoverStep {
        NotConnected,
        /// Fails with a generic discovery error.
        Err,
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
        /// What the fake Windows probe reports, and how often it was unpaired.
        paired: Option<bool>,
        unpairs: AtomicUsize,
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
                paired: None,
                unpairs: AtomicUsize::new(0),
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
        fn platform(&self) -> super::super::win_diag::Platform {
            super::super::win_diag::Platform::Windows
        }

        fn failure_diagnostic(
            &self,
            _what: &'static str,
            _elapsed_ms: u128,
        ) -> Pin<Box<dyn Future<Output = Option<super::super::win_diag::FailureReport>> + Send + '_>>
        {
            Box::pin(async move {
                Some(super::super::win_diag::FailureReport {
                    line: "fake diagnostic".to_string(),
                    paired: self.paired,
                })
            })
        }

        fn remove_stale_pairing(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + '_>> {
            Box::pin(async move {
                self.unpairs.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            })
        }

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

        fn discover_services(
            &self,
        ) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>> {
            Box::pin(async move {
                match next_step(&self.discover_script, &self.discover_index) {
                    None | Some(DiscoverStep::NotConnected) => Err(btleplug::Error::NotConnected),
                    Some(DiscoverStep::Err) => Err(btleplug::Error::Other("gatt error".into())),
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
        let link = FakeLink::new(
            vec![ConnectStep::SlowOk(Duration::from_millis(1400))],
            vec![],
        );
        let start = Instant::now();
        connect_awaited(&link, &logger, 1, CONNECT_TIMEOUT)
            .await
            .expect("connect");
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
        connect_awaited(&link, &logger, 1, CONNECT_TIMEOUT)
            .await
            .expect("retry succeeds");
        assert_eq!(link.connects.load(Ordering::SeqCst), 2);
        assert_eq!(
            link.disconnects.load(Ordering::SeqCst),
            1,
            "closed before the retry"
        );
    }

    #[tokio::test]
    async fn two_failed_connects_return_the_error_off_linux() {
        let (_guard, logger) = test_logger("ble-two-failures");
        let link = FakeLink::new(vec![ConnectStep::Err], vec![]);
        let e = connect_awaited(&link, &logger, 1, CONNECT_TIMEOUT)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("could not connect"), "{e:#}");
        assert_eq!(link.connects.load(Ordering::SeqCst), 2, "exactly one retry");
    }

    #[tokio::test(start_paused = true)]
    async fn a_paired_unit_is_unpaired_once_before_the_retry() {
        let (_guard, logger) = test_logger("ble-unpair");
        let mut link = FakeLink::new(vec![ConnectStep::Err, ConnectStep::Ok], vec![]);
        link.paired = Some(true);
        connect_awaited(&link, &logger, 1, CONNECT_TIMEOUT)
            .await
            .expect("retry succeeds");
        assert_eq!(link.unpairs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_failure_after_unpairing_gives_the_hint_and_no_second_unpair() {
        let (_guard, logger) = test_logger("ble-unpair-twice");
        let mut link = FakeLink::new(vec![ConnectStep::Err], vec![]);
        link.paired = Some(true);
        let e = connect_awaited(&link, &logger, 1, CONNECT_TIMEOUT)
            .await
            .unwrap_err();
        assert!(
            format!("{e:#}").contains("Windows refused the Bluetooth connection"),
            "{e:#}"
        );
        assert_eq!(link.unpairs.load(Ordering::SeqCst), 1);
        // A reconnect inside discovery (attempt > 1) never unpairs again.
        let mut again = FakeLink::new(vec![ConnectStep::Err, ConnectStep::Ok], vec![]);
        again.paired = Some(true);
        connect_awaited(&again, &logger, 2, CONNECT_TIMEOUT)
            .await
            .expect("retry");
        assert_eq!(again.unpairs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_unpaired_or_unknown_unit_is_never_unpaired() {
        let (_guard, logger) = test_logger("ble-no-unpair");
        for paired in [Some(false), None] {
            let mut link = FakeLink::new(vec![ConnectStep::Err], vec![]);
            link.paired = paired;
            let e = connect_awaited(&link, &logger, 1, CONNECT_TIMEOUT)
                .await
                .unwrap_err();
            assert!(format!("{e:#}").contains("could not connect"), "{e:#}");
            assert_eq!(link.unpairs.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn the_happy_path_connects_and_discovers_once() {
        let (_guard, logger) = test_logger("ble-happy");
        let required = req();
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![DiscoverStep::OkWith(required.to_vec())],
        );
        open_link_via(&link, &required, &logger)
            .await
            .expect("open_link_via");
        assert_eq!(link.connects.load(Ordering::SeqCst), 1);
        assert_eq!(link.disconnects.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn discovery_recovers_with_one_reconnect() {
        let (_guard, logger) = test_logger("ble-recover");
        let required = req();
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![
                DiscoverStep::NotConnected,
                DiscoverStep::OkWith(required.to_vec()),
            ],
        );
        open_link_via(&link, &required, &logger)
            .await
            .expect("recovers");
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
        assert_eq!(
            link.connects.load(Ordering::SeqCst),
            2,
            "one reconnect, then give up"
        );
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
            connect_timeout: CONNECT_TIMEOUT,
            retry: Duration::from_millis(50),
            reconnect_on_empty: true,
        };
        let start = Instant::now();
        let e = discover(&link, &Needed::All(&required), &logger, &policy)
            .await
            .unwrap_err();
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
        let offered = [
            Uuid::from_u128(11),
            Uuid::from_u128(10),
            Uuid::from_u128(10),
        ];
        let policy = DiscoverPolicy {
            deadline: Duration::from_millis(400),
            connect_timeout: CONNECT_TIMEOUT,
            retry: Duration::from_millis(50),
            reconnect_on_empty: true,
        };
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![DiscoverStep::OkWith(offered.to_vec())],
        );
        link.connected.store(true, Ordering::SeqCst);
        let e = discover(&link, &Needed::All(&required), &logger, &policy)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("does not offer"), "{e:#}");
        // The file thread writes asynchronously: flush before reading.
        logger.flush_now();
        let text = std::fs::read_to_string(guard.path().join("appLog.log")).unwrap_or_default();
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

    /// `AnyOf` is satisfied by any complete set; until then it reports the
    /// set closest to complete. `Anything` needs a non-empty list.
    #[test]
    fn needed_any_of_and_anything_decide_as_documented() {
        let a = [Uuid::from_u128(1), Uuid::from_u128(2)];
        let b = [Uuid::from_u128(3)];
        let sets: [&[Uuid]; 2] = [&a, &b];
        let any = Needed::AnyOf(&sets);
        assert_eq!(any.missing(&[Uuid::from_u128(3)]), None);
        assert_eq!(any.missing(&a), None);
        assert_eq!(
            any.missing(&[Uuid::from_u128(1)]),
            Some(vec![Uuid::from_u128(2)])
        );
        assert_eq!(Needed::Anything.missing(&[]), Some(Vec::new()));
        assert_eq!(Needed::Anything.missing(&[Uuid::from_u128(9)]), None);
        assert_eq!(Needed::All(&a).missing(&a), None);
    }

    /// A unit of either dialect completes an `AnyOf` discovery at once.
    #[tokio::test]
    async fn an_any_of_discovery_accepts_either_dialect() {
        let (_guard, logger) = test_logger("ble-any-of");
        let legacy = [Uuid::from_u128(1), Uuid::from_u128(2)];
        let v3 = [Uuid::from_u128(5)];
        let sets: [&[Uuid]; 2] = [&legacy, &v3];
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![DiscoverStep::OkWith(v3.to_vec())],
        );
        let spec = LinkSpec {
            needed: Needed::AnyOf(&sets),
            connect_timeout: CONNECT_TIMEOUT,
            discover_timeout: Duration::from_secs(2),
        };
        open_link_spec_via(&link, &spec, &logger)
            .await
            .expect("the V3 set completes the need");
        assert_eq!(link.connects.load(Ordering::SeqCst), 1);
    }

    /// A service call that never answers ends in the wording the stale-bond
    /// recovery recognises.
    #[tokio::test(start_paused = true)]
    async fn a_hanging_discovery_reports_a_service_discovery_timeout() {
        let (_guard, logger) = test_logger("ble-hang-discovery");
        let link = HangingDiscovery;
        let policy = DiscoverPolicy {
            deadline: Duration::from_millis(100),
            connect_timeout: CONNECT_TIMEOUT,
            retry: Duration::from_millis(10),
            reconnect_on_empty: false,
        };
        let e = tokio::time::timeout(
            Duration::from_secs(30),
            discover(&link, &Needed::All(&req()), &logger, &policy),
        )
        .await
        .expect("bounded")
        .unwrap_err();
        assert!(is_service_discovery_timeout(&format!("{e:#}")), "{e:#}");
    }

    /// A link whose discovery call never answers.
    struct HangingDiscovery;

    impl BleLink for HangingDiscovery {
        fn connect(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>> {
            Box::pin(async { Ok(()) })
        }
        fn disconnect(&self) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>> {
            Box::pin(async { Ok(()) })
        }
        fn is_connected(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
            Box::pin(async { true })
        }
        fn discover_services(
            &self,
        ) -> Pin<Box<dyn Future<Output = btleplug::Result<()>> + Send + '_>> {
            Box::pin(std::future::pending())
        }
        fn known_characteristics(&self) -> Vec<Uuid> {
            Vec::new()
        }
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
            connect_timeout: CONNECT_TIMEOUT,
            retry: Duration::from_millis(50),
            reconnect_on_empty: false,
        };
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![
                DiscoverStep::EmptyOk,
                DiscoverStep::OkWith(required.to_vec()),
            ],
        );
        link.connected.store(true, Ordering::SeqCst);
        discover(&link, &Needed::All(&required), &logger, &policy)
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
            connect_timeout: CONNECT_TIMEOUT,
            retry: Duration::from_millis(50),
            reconnect_on_empty: true,
        };
        let link = FakeLink::new(
            vec![ConnectStep::Ok],
            vec![
                DiscoverStep::EmptyOk,
                DiscoverStep::OkWith(required.to_vec()),
            ],
        );
        link.connected.store(true, Ordering::SeqCst);
        discover(&link, &Needed::All(&required), &logger, &policy)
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
            connect_timeout: CONNECT_TIMEOUT,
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
        discover(&link, &Needed::All(&required), &logger, &policy)
            .await
            .expect("recovers");
        assert_eq!(
            link.connects.load(Ordering::SeqCst),
            1,
            "exactly one reconnect"
        );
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
        connect_step(&link, &logger, 1, CONNECT_TIMEOUT)
            .await
            .expect("watcher");
        assert!(start.elapsed() >= Duration::from_secs(1));
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(
            link.connect_completed.load(Ordering::SeqCst),
            0,
            "the connect call never completed; the watcher carried the link"
        );
    }

    #[tokio::test]
    async fn discovery_error_at_deadline_reports_service_discovery_failed() {
        let (_guard, logger) = test_logger("ble-discover-err");
        let required = req();
        let policy = DiscoverPolicy {
            deadline: Duration::from_millis(60),
            connect_timeout: CONNECT_TIMEOUT,
            retry: Duration::from_millis(20),
            reconnect_on_empty: false,
        };
        let link = FakeLink::new(vec![ConnectStep::Ok], vec![DiscoverStep::Err]);
        link.connected.store(true, Ordering::SeqCst);
        let err = discover(&link, &Needed::All(&required), &logger, &policy)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}")
                .to_ascii_lowercase()
                .contains("service discovery failed"),
            "{err:#}"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_linux_fallback_still_accepts_an_error_when_the_link_is_up() {
        let (_guard, logger) = test_logger("ble-linux-fallback");
        let link = FakeLink::new(vec![ConnectStep::Err], vec![]);
        link.connected.store(true, Ordering::SeqCst);
        connect_step(&link, &logger, 1, CONNECT_TIMEOUT)
            .await
            .expect("unchanged fallback");
        assert_eq!(link.connects.load(Ordering::SeqCst), 1, "no retry on Linux");
    }
}
