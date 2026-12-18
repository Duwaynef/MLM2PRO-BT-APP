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

/// Connect without pairing and discover services until every one of `required`
/// characteristics is known. The link is closed again on failure.
pub async fn open_link(p: &Peripheral, required: &[Uuid], logger: &AppLogger) -> Result<()> {
    let result = async {
        trust_on_bluez(p, logger).await;
        connect(p).await?;
        sleep(SETTLE_DELAY).await;
        discover(p, required).await
    }
    .await;
    if result.is_err() {
        close_link(p).await;
    }
    result
}

/// BlueZ never answers the connect call for some devices even though the link
/// comes up, so the link itself is watched as well.
async fn connect(p: &Peripheral) -> Result<()> {
    let link_up = async {
        loop {
            sleep(Duration::from_secs(1)).await;
            if is_connected(p).await {
                return;
            }
        }
    };
    tokio::select! {
        result = p.connect() => match result {
            Ok(()) => Ok(()),
            Err(_) if is_connected(p).await => Ok(()),
            Err(e) => Err(e).context("could not connect"),
        },
        () = link_up => Ok(()),
        () = sleep(CONNECT_TIMEOUT) => bail!("timed out connecting"),
    }
}

async fn discover(p: &Peripheral, required: &[Uuid]) -> Result<()> {
    let deadline = Instant::now() + DISCOVER_TIMEOUT;
    loop {
        // Right after connecting the list can still be empty or incomplete.
        let attempt = timeout(CALL_TIMEOUT, p.discover_services()).await;
        let found = p.characteristics();
        let missing: Vec<_> = required
            .iter()
            .filter(|uuid| !found.iter().any(|c| c.uuid == **uuid))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            if let Ok(Err(e)) = attempt {
                return Err(e).context("service discovery failed");
            }
            bail!("the device does not offer the characteristics {missing:?}");
        }
        if !is_connected(p).await {
            bail!("the device dropped the link during service discovery");
        }
        sleep(DISCOVER_RETRY_DELAY).await;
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
