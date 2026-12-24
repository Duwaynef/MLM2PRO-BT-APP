//! Operating-system pairing (bonding) for units whose characteristics need an
//! encrypted link.
//!
//! Windows does not pair on demand: a write to a characteristic that needs
//! encryption on a link that is not paired fails with
//! `HRESULT(0x8065000F)` ("The attribute requires encryption before it can be
//! read or written."). [`pair_ble_device`] asks Windows to pair the device
//! (Just Works, confirmation accepted by the app) with a bounded wait, so the
//! write can be repeated on the now-encrypted link. Other systems pair through
//! their own stack (BlueZ pairs on demand) and get an "unsupported" answer.

use tokio::time::Duration;

/// The longest a pairing request may take before it is given up.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub const PAIR_TIMEOUT: Duration = Duration::from_secs(20);

/// What to tell the user when automatic pairing is not possible.
pub const PAIR_HINT: &str =
    "pair this unit in Windows Bluetooth settings (Settings > Bluetooth & devices > Add device), \
     then connect again";

/// Prefix matched (case-insensitively) when enumerating old MLM Bluetooth
/// pairings for manual removal. Only a leading prefix match counts — for
/// example `MLM2_BT_123`, `MLM2-ABC` and `MLM2XPRO-1` match, while
/// `"My MLM2 speaker"` does not — so unrelated devices are never touched.
#[cfg_attr(not(windows), allow(dead_code))]
pub const MLM_PAIRING_PREFIX: &str = "MLM2";

/// Whether a Bluetooth device name starts with [`MLM_PAIRING_PREFIX`]
/// (case-insensitive ASCII). Non-prefix matches (e.g. `"My MLM2 speaker"`)
/// return `false` so unrelated Bluetooth devices are never unpaired.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_mlm_pairing_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed
        .get(..MLM_PAIRING_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(MLM_PAIRING_PREFIX))
}

/// Outcome of attempting to remove one paired MLM Bluetooth device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpairEntry {
    /// Device display name only (never its Bluetooth/MAC address or ID).
    pub name: String,
    /// `Ok(())` when removed (or already unpaired); `Err(reason)` otherwise.
    pub outcome: Result<(), String>,
}

/// Aggregated result of enumerating and unpairing old MLM Bluetooth devices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnpairBatchResult {
    pub entries: Vec<UnpairEntry>,
    /// Set if enumerating paired devices failed (e.g. Bluetooth radio off).
    pub enumeration_error: Option<String>,
}

impl UnpairBatchResult {
    /// Number of devices successfully removed (or already unpaired).
    pub fn removed_count(&self) -> usize {
        self.entries.iter().filter(|e| e.outcome.is_ok()).count()
    }

    /// Devices that could not be removed, with their failure reasons.
    pub fn failed_entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().filter_map(|e| match &e.outcome {
            Ok(()) => None,
            Err(reason) => Some((e.name.as_str(), reason.as_str())),
        })
    }
}

/// Whether a GATT error text says the attribute needs an encrypted (paired)
/// link: the Windows `E_BLUETOOTH_ATT_INSUFFICIENT_ENCRYPTION` code or its
/// English message, case-insensitively.
pub fn requires_encryption(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("0x8065000f") || lower.contains("requires encryption")
}

/// How a successful pairing request ended.
/// Only Windows makes them; elsewhere the request is unsupported.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairOutcome {
    /// Windows paired the device just now.
    Paired,
    /// The device was already paired.
    AlreadyPaired,
}

/// Ask Windows to pair the Bluetooth LE device at `mac` (in display order,
/// most significant byte first). Gives up after [`PAIR_TIMEOUT`].
#[cfg(target_os = "windows")]
pub async fn pair_ble_device(mac: [u8; 6]) -> Result<PairOutcome, String> {
    // The bond policy decides: NoBond never starts a pairing.
    if let Some(line) = super::bond_policy::pairing_refusal(super::bond_policy::policy(), "pairing")
    {
        return Err(line);
    }
    let task = tokio::task::spawn_blocking(move || windows_pair::pair_blocking(mac, PAIR_TIMEOUT));
    // The blocking side keeps its own deadline and cancels the request; this
    // outer limit only guards against a stuck thread.
    match tokio::time::timeout(PAIR_TIMEOUT + Duration::from_secs(3), task).await {
        Ok(Ok(result)) => {
            // Only a pairing the app made is the app's to undo.
            if matches!(result, Ok(PairOutcome::Paired)) {
                super::bond_policy::record_paired(mac);
            }
            result
        }
        Ok(Err(e)) => Err(format!("the pairing task ended unexpectedly: {e}")),
        Err(_) => Err(format!(
            "pairing timed out after {}s",
            PAIR_TIMEOUT.as_secs()
        )),
    }
}

/// Unpair the device at `mac` (WinRT `DeviceInformationPairing.UnpairAsync`),
/// for the `UndoAfter` bond policy. `Ok(false)` when it was not paired.
#[cfg(target_os = "windows")]
pub fn unpair_ble_device_blocking(mac: [u8; 6]) -> Result<bool, String> {
    windows_pair::unpair_blocking(mac, PAIR_TIMEOUT)
}

/// Enumerate paired Bluetooth LE and classic devices whose name starts with
/// [`MLM_PAIRING_PREFIX`] (case-insensitive) and unpair each on Windows.
/// Other Bluetooth devices are never touched.
#[cfg(target_os = "windows")]
pub fn unpair_all_mlm_blocking() -> UnpairBatchResult {
    windows_pair::unpair_all_mlm_blocking(PAIR_TIMEOUT)
}

/// Off Windows, bulk pairing removal is not supported (macOS provides no API
/// to remove pairings programmatically).
#[cfg(not(target_os = "windows"))]
pub fn unpair_all_mlm_blocking() -> UnpairBatchResult {
    UnpairBatchResult {
        entries: Vec::new(),
        enumeration_error: Some(
            "removing Bluetooth pairings is only supported on Windows".to_string(),
        ),
    }
}

/// Run [`unpair_all_mlm_blocking`] on a background thread wrapped in
/// [`crate::crash::guard`], logging each device removal by name only (never
/// MAC/address), and call `on_done` when the result is sent.
pub fn spawn_unpair_all_mlm(
    logger: crate::logger::AppLogger,
    on_done: impl FnOnce() + Send + 'static,
) -> std::sync::mpsc::Receiver<UnpairBatchResult> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawn = std::thread::Builder::new()
        .name("unpair-mlm".to_string())
        .spawn(move || {
            let result = match crate::crash::guard(unpair_all_mlm_blocking) {
                Ok(r) => r,
                Err(_) => UnpairBatchResult {
                    entries: Vec::new(),
                    enumeration_error: Some(
                        "removing Bluetooth pairings failed unexpectedly".to_string(),
                    ),
                },
            };
            for entry in &result.entries {
                match &entry.outcome {
                    Ok(()) => logger.info(format!(
                        "BLE: removed old Windows pairing for \"{}\"",
                        entry.name
                    )),
                    Err(reason) => logger.warn(format!(
                        "BLE: failed to remove Windows pairing for \"{}\": {reason}",
                        entry.name
                    )),
                }
            }
            if let Some(err) = &result.enumeration_error {
                logger.warn(format!("BLE: enumerating Windows pairings failed: {err}"));
            }
            let _ = tx.send(result);
            on_done();
        });
    if let Err(e) = spawn {
        // Thread never started: send an error directly on a new channel? We
        // already moved `tx`, so log; the receiver disconnects and UI recovers.
        eprintln!("unpair-mlm thread failed to start: {e}");
    }
    rx
}

/// Pairing on demand is only needed (and only implemented) on Windows.
#[cfg(not(target_os = "windows"))]
pub async fn pair_ble_device(_mac: [u8; 6]) -> Result<PairOutcome, String> {
    Err("automatic pairing is only available on Windows".to_string())
}

/// The 48-bit Bluetooth address as Windows takes it.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) fn address_u64(mac: [u8; 6]) -> u64 {
    mac.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b))
}

#[cfg(target_os = "windows")]
pub(super) mod windows_pair {
    use super::{address_u64, is_mlm_pairing_name, PairOutcome, UnpairBatchResult, UnpairEntry};
    use std::collections::BTreeSet;
    use std::time::{Duration, Instant};
    use windows::Devices::Bluetooth::{BluetoothDevice, BluetoothLEDevice};
    use windows::Devices::Enumeration::{
        DeviceInformation, DeviceInformationCustomPairing, DevicePairingKinds,
        DevicePairingProtectionLevel, DevicePairingRequestedEventArgs, DevicePairingResult,
        DevicePairingResultStatus, DeviceUnpairingResultStatus,
    };
    use windows::Foundation::TypedEventHandler;
    use windows_future::{AsyncStatus, IAsyncOperation};

    const POLL: Duration = Duration::from_millis(50);

    /// Wait for `op` until `deadline`, cancelling it when the time is up.
    pub(in crate::ble) fn wait<T>(
        op: IAsyncOperation<T>,
        deadline: Instant,
        what: &str,
    ) -> Result<T, String>
    where
        T: windows::core::RuntimeType + 'static,
    {
        loop {
            let status = op.Status().map_err(|e| format!("{what}: {e}"))?;
            if status == AsyncStatus::Started {
                if Instant::now() >= deadline {
                    let _ = op.Cancel();
                    return Err(format!("{what}: timed out"));
                }
                std::thread::sleep(POLL);
                continue;
            }
            // Completed, Error or Canceled: `GetResults` reports which.
            return op.GetResults().map_err(|e| format!("{what}: {e}"));
        }
    }

    fn status_text(status: DevicePairingResultStatus) -> String {
        let name = match status {
            DevicePairingResultStatus::NotReadyToPair => "not ready to pair",
            DevicePairingResultStatus::NotPaired => "not paired",
            DevicePairingResultStatus::ConnectionRejected => "connection rejected",
            DevicePairingResultStatus::AuthenticationTimeout => "authentication timed out",
            DevicePairingResultStatus::AuthenticationNotAllowed => "authentication not allowed",
            DevicePairingResultStatus::AuthenticationFailure => "authentication failed",
            DevicePairingResultStatus::ProtectionLevelCouldNotBeMet => {
                "protection level could not be met"
            }
            DevicePairingResultStatus::AccessDenied => "access denied",
            DevicePairingResultStatus::PairingCanceled => "pairing cancelled",
            DevicePairingResultStatus::OperationAlreadyInProgress => "already in progress",
            DevicePairingResultStatus::RequiredHandlerNotRegistered => "handler not registered",
            DevicePairingResultStatus::RejectedByHandler => "rejected by handler",
            _ => "failed",
        };
        format!("{name} (status {})", status.0)
    }

    fn outcome(result: &DevicePairingResult) -> Result<PairOutcome, String> {
        let status = result
            .Status()
            .map_err(|e| format!("pairing status: {e}"))?;
        match status {
            DevicePairingResultStatus::Paired => Ok(PairOutcome::Paired),
            DevicePairingResultStatus::AlreadyPaired => Ok(PairOutcome::AlreadyPaired),
            other => Err(status_text(other)),
        }
    }

    /// Custom pairing that accepts the Just Works confirmation itself, so no
    /// system dialog has to be answered.
    fn pair_custom(
        custom: &DeviceInformationCustomPairing,
        deadline: Instant,
    ) -> Result<PairOutcome, String> {
        let handler = TypedEventHandler::<
            DeviceInformationCustomPairing,
            DevicePairingRequestedEventArgs,
        >::new(|_, args| {
            if let Ok(args) = args.ok() {
                args.Accept()?;
            }
            Ok(())
        });
        let token = custom
            .PairingRequested(&handler)
            .map_err(|e| format!("pairing handler: {e}"))?;
        let result = custom
            .PairWithProtectionLevelAsync(
                DevicePairingKinds::ConfirmOnly,
                DevicePairingProtectionLevel::Encryption,
            )
            .map_err(|e| format!("pairing request: {e}"))
            .and_then(|op| wait(op, deadline, "pairing"));
        let _ = custom.RemovePairingRequested(token);
        outcome(&result?)
    }

    pub fn unpair_blocking(mac: [u8; 6], limit: Duration) -> Result<bool, String> {
        let deadline = Instant::now() + limit;
        let device = BluetoothLEDevice::FromBluetoothAddressAsync(address_u64(mac))
            .map_err(|e| format!("device lookup: {e}"))
            .and_then(|op| wait(op, deadline, "device lookup"))?;
        let pairing = device
            .DeviceInformation()
            .and_then(|info| info.Pairing())
            .map_err(|e| format!("pairing information: {e}"))?;
        if !pairing.IsPaired().unwrap_or(false) {
            return Ok(false);
        }
        let result = pairing
            .UnpairAsync()
            .map_err(|e| format!("unpair request: {e}"))
            .and_then(|op| wait(op, deadline, "unpairing"))?;
        match result.Status().map_err(|e| format!("unpair status: {e}"))? {
            DeviceUnpairingResultStatus::Unpaired
            | DeviceUnpairingResultStatus::AlreadyUnpaired => Ok(true),
            other => Err(format!("unpairing failed (status {})", other.0)),
        }
    }

    /// Enumerate paired Bluetooth LE and classic devices whose name starts
    /// with `MLM2` (case-insensitive) and unpair each one. Other devices are
    /// never touched. Deduplicates by WinRT device ID so a dual-mode entry is
    /// only unpaired once.
    pub fn unpair_all_mlm_blocking(limit: Duration) -> UnpairBatchResult {
        let deadline = Instant::now() + limit;
        let mut out = UnpairBatchResult::default();
        let mut seen_ids = BTreeSet::<String>::new();
        let selectors = [
            (
                "Bluetooth LE",
                BluetoothLEDevice::GetDeviceSelectorFromPairingState(true),
            ),
            (
                "Bluetooth Classic",
                BluetoothDevice::GetDeviceSelectorFromPairingState(true),
            ),
        ];

        let mut errors = Vec::new();
        for (kind, selector_res) in selectors {
            let selector = match selector_res {
                Ok(s) => s,
                Err(e) => {
                    errors.push(format!("{kind} selector: {e}"));
                    continue;
                }
            };
            let devices = match DeviceInformation::FindAllAsyncAqsFilter(&selector)
                .map_err(|e| format!("{kind} device lookup: {e}"))
                .and_then(|op| wait(op, deadline, &format!("{kind} device lookup")))
            {
                Ok(list) => list,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            for info in devices {
                let name = info.Name().map(|h| h.to_string()).unwrap_or_default();
                if !is_mlm_pairing_name(&name) {
                    continue;
                }
                let id = info.Id().map(|h| h.to_string()).unwrap_or_default();
                if !id.is_empty() && !seen_ids.insert(id) {
                    continue;
                }
                let outcome = match info.Pairing() {
                    Ok(pairing) => {
                        if !pairing.IsPaired().unwrap_or(false) {
                            Ok(())
                        } else {
                            pairing
                                .UnpairAsync()
                                .map_err(|e| format!("unpair request: {e}"))
                                .and_then(|op| wait(op, deadline, "unpairing"))
                                .and_then(|result| {
                                    match result
                                        .Status()
                                        .map_err(|e| format!("unpair status: {e}"))?
                                    {
                                        DeviceUnpairingResultStatus::Unpaired
                                        | DeviceUnpairingResultStatus::AlreadyUnpaired => Ok(()),
                                        other => {
                                            Err(format!("unpairing failed (status {})", other.0))
                                        }
                                    }
                                })
                        }
                    }
                    Err(e) => Err(format!("pairing information: {e}")),
                };
                out.entries.push(UnpairEntry { name, outcome });
            }
        }
        if !errors.is_empty() {
            out.enumeration_error = Some(errors.join("; "));
        }
        out
    }

    pub fn pair_blocking(mac: [u8; 6], limit: Duration) -> Result<PairOutcome, String> {
        let deadline = Instant::now() + limit;
        let device = BluetoothLEDevice::FromBluetoothAddressAsync(address_u64(mac))
            .map_err(|e| format!("device lookup: {e}"))
            .and_then(|op| wait(op, deadline, "device lookup"))?;
        let pairing = device
            .DeviceInformation()
            .and_then(|info| info.Pairing())
            .map_err(|e| format!("pairing information: {e}"))?;
        if pairing.IsPaired().unwrap_or(false) {
            return Ok(PairOutcome::AlreadyPaired);
        }
        let custom_error = match pairing.Custom() {
            Ok(custom) => match pair_custom(&custom, deadline) {
                Ok(done) => return Ok(done),
                Err(e) => e,
            },
            Err(e) => format!("custom pairing: {e}"),
        };
        if Instant::now() >= deadline {
            return Err(custom_error);
        }
        // The basic request: Windows may show its own confirmation.
        let result = pairing
            .PairWithProtectionLevelAsync(DevicePairingProtectionLevel::Encryption)
            .map_err(|e| format!("pairing request: {e}"))
            .and_then(|op| wait(op, deadline, "pairing"))
            .map_err(|e| format!("{custom_error}; basic {e}"))?;
        outcome(&result).map_err(|e| format!("{custom_error}; basic {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_windows_encryption_error_is_recognised() {
        // As logged on Windows for an unpaired unit.
        let logged = "Error { code: HRESULT(0x8065000F), message: \"The attribute requires \
                      encryption before it can be read or written.\" }";
        assert!(requires_encryption(logged));
        assert!(requires_encryption("hresult(0x8065000f)"));
        assert!(requires_encryption("The attribute REQUIRES ENCRYPTION"));
        assert!(!requires_encryption(
            "GATT Protocol Error: Write Not Permitted"
        ));
        assert!(!requires_encryption(
            "HRESULT(0x80000013): The object has been closed."
        ));
        assert!(!requires_encryption("timed out after 4000ms"));
        assert!(!requires_encryption(""));
    }

    #[test]
    fn the_address_is_read_most_significant_byte_first() {
        assert_eq!(address_u64([0, 0, 0, 0, 0, 0]), 0);
        assert_eq!(
            address_u64([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]),
            0xAABB_CCDD_EEFF
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn pairing_is_unsupported_off_windows() {
        let result = futures::executor::block_on(pair_ble_device([1, 2, 3, 4, 5, 6]));
        assert!(result.is_err());
    }

    #[test]
    fn mlm_pairing_name_matches_only_prefix_case_insensitively() {
        assert!(is_mlm_pairing_name("MLM2_BT_123"));
        assert!(is_mlm_pairing_name("MLM2-ABC"));
        assert!(is_mlm_pairing_name("MLM2XPRO-1"));
        assert!(is_mlm_pairing_name("mlm2-lowercase"));
        assert!(is_mlm_pairing_name("  MLM2_BT_999  "));

        assert!(!is_mlm_pairing_name("My MLM2 speaker"));
        assert!(!is_mlm_pairing_name("Headphones"));
        assert!(!is_mlm_pairing_name("MLM"));
        assert!(!is_mlm_pairing_name(""));
        // Leading multi-byte UTF-8 must not panic on slicing.
        assert!(!is_mlm_pairing_name("éMLM2-123"));
    }
}
