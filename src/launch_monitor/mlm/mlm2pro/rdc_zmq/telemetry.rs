//! Telemetry (`2006 DeviceParams` / `2020`) and `9053 HittingAreaData`
//! ingestion with change-key deduplication and zero per-tick allocations on
//! steady frames.

use crate::launch_monitor::mlm2pro::Mlm2ProContext;
use crate::launch_monitor::ChargeState;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

use serde_json::Value;

use crate::launch_monitor::mlm2pro::bootstrap::LinkProfile;

use super::chain::{apply_device_state, ChainStage, RdcChain};
use super::protocol::json_as_i64;
use super::RdcZmqClient;

/// Mirror of the fields carried in `APIEvent::DeviceParams`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct TelemetrySnapshot {
    pub(super) fw: Option<String>,
    pub(super) state: Option<String>,
    pub(super) battery: Option<u64>,
    pub(super) remaining: Option<i64>,
}

/// Change classification for periodic telemetry streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TelemetryChange {
    First,
    Changed,
    Steady,
}

/// Compact change key for `9053 HittingAreaData` (avoids formatting a string
/// on every steady ~1-2 Hz tick).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HittingAreaKey {
    placed: Option<bool>,
    tilt: Option<String>,
}

/// Update `slot` with `snapshot` and classify whether this is the first
/// sample, a changed sample, or a steady repeat.
pub(super) fn record_telemetry_change(
    slot: &Mutex<Option<TelemetrySnapshot>>,
    snapshot: &TelemetrySnapshot,
) -> TelemetryChange {
    match slot.lock() {
        Ok(mut guard) => {
            let previous = guard.replace(snapshot.clone());
            match previous {
                Some(prev) if prev != *snapshot => TelemetryChange::Changed,
                Some(_) => TelemetryChange::Steady,
                None => TelemetryChange::First,
            }
        }
        Err(_) => TelemetryChange::First,
    }
}

/// Read `FwVersion`, `BatteryStatus.Percentage`, `State` and `RemainingShots`
/// out of a device-params / telemetry payload.
pub(super) fn read_snapshot(value: &Value) -> TelemetrySnapshot {
    let data = value.get("Data").unwrap_or(value);

    let fw = ["FwVersion", "FirmwareVersion"]
        .iter()
        .find_map(|key| data.get(*key).and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let battery = data
        .get("BatteryStatus")
        .and_then(|status| status.get("Percentage"))
        .and_then(as_u64)
        .or_else(|| {
            ["Battery", "BatteryLevel"].iter().find_map(|key| {
                data.get(*key)
                    .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
            })
        })
        .map(|level| level.min(100));

    let state = data.get("State").and_then(state_text);
    let remaining = json_as_i64(data.get("RemainingShots"));

    TelemetrySnapshot {
        fw,
        state,
        battery,
        remaining,
    }
}

/// One line describing a device-params snapshot, never the raw JSON.
pub(super) fn summarise(snapshot: &TelemetrySnapshot) -> String {
    let fw = snapshot.fw.as_deref().unwrap_or("-");
    let state = snapshot.state.as_deref().unwrap_or("-");
    let battery = snapshot
        .battery
        .map(|b| format!("{b}%"))
        .unwrap_or_else(|| "-".to_string());
    let remaining = snapshot
        .remaining
        .map(|r| r.to_string())
        .unwrap_or_else(|| "-".to_string());
    format!("fw={fw} state={state} battery={battery} remaining={remaining}")
}

fn as_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_i64().map(|v| v.max(0) as u64))
        .or_else(|| value.as_f64().map(|f| f as u64))
}

/// `BatteryStatus.IsCharging` of a device-params payload, as far as it says:
/// a bool or the numbers 0/1. Absence and anything else is `None` — unknown,
/// never "not charging". (Event `2006`, about every 2 s; the same field
/// arrives on the Native Wi-Fi and USB links alike.)
pub(super) fn read_charging(value: &Value) -> Option<bool> {
    let data = value.get("Data").unwrap_or(value);
    let raw = data
        .get("BatteryStatus")
        .and_then(|status| status.get("IsCharging"))
        .or_else(|| data.get("IsCharging"));
    match raw? {
        Value::Bool(what) => Some(*what),
        other => match json_as_i64(Some(other))? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
    }
}

fn state_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// One-line schema/range digest of a `9053` sample for the first-sample log
/// (numbers only — no PII).
fn format_ranges(sample: &crate::launch_monitor::mlm2pro::alignment::BallPositionSample) -> String {
    let q = |name: &str, quad: &Option<[(i32, i32); 4]>| match quad {
        Some(p) => format!(
            "{name}=x[{0}..{1}] y[{2}..{3}]",
            p.iter().map(|c| c.0).min().unwrap_or(0),
            p.iter().map(|c| c.0).max().unwrap_or(0),
            p.iter().map(|c| c.1).min().unwrap_or(0),
            p.iter().map(|c| c.1).max().unwrap_or(0),
        ),
        None => format!("{name}=absent"),
    };
    let rs = if sample.rs_present {
        let p = &sample.rs;
        format!(
            "rs=x[{}..{}] y[{}..{}]",
            p.iter().map(|c| c.0).min().unwrap_or(0),
            p.iter().map(|c| c.0).max().unwrap_or(0),
            p.iter().map(|c| c.1).min().unwrap_or(0),
            p.iter().map(|c| c.1).max().unwrap_or(0),
        )
    } else {
        "rs=absent".to_string()
    };
    format!(
        "x1={} x2={} {} {} {} {} tilt={:?} score={:?} placed={:?}",
        sample.x1,
        sample.x2,
        rs,
        q("narrow", &sample.rs_narrow),
        q("gs", &sample.gs),
        q("gsNarrow", &sample.gs_narrow),
        sample.tilt_angle_status,
        sample.tilt_angle_status_score,
        sample.is_device_placed,
    )
}

impl RdcZmqClient {
    /// Mirror `APIEvent::DeviceParams` / telemetry into `SharedContext`.
    ///
    /// Steady 2s telemetry ticks are gated behind `verbose_diagnostics` so
    /// normal sessions only log the first frame and state/battery changes.
    ///
    /// GAP-09: harvests `Data.Serial` into `chain.device_serial`. When the
    /// chain is waiting in [`ChainStage::Handshake`] with no cached link profile,
    /// receiving a serial triggers the deferred-profile handshake repair immediately.
    pub(super) fn ingest_device_params(
        &self,
        value: &Value,
        event_id: i64,
        chain: &mut RdcChain,
        creds: Option<&LinkProfile>,
    ) {
        let snapshot = read_snapshot(value);
        if crate::launch_monitor::mlm::v3::takeover::has_v3_link_telemetry(value)
            && !self.v3_telemetry.swap(true, Ordering::SeqCst)
        {
            self.ctx
                .logger
                .debug("RDC: the device telemetry carries the V3 link block");
        }

        let data = value.get("Data").unwrap_or(value);
        let serial = ["Serial", "serial"]
            .iter()
            .find_map(|key| data.get(*key).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(serial) = serial {
            chain.device_serial = Some(serial);
        }
        // Only trigger deferred-profile repair once `device_serial` is actually
        // known so a serial-less 2006 frame never causes premature exhaustion.
        if chain.stage == ChainStage::Handshake
            && !chain.halted
            && creds.is_none()
            && chain.device_serial.is_some()
        {
            chain.handshake_repair_needed = true;
            chain.step_due = None;
        }

        // GAP-04: reconcile ARMED bookkeeping from `Data.State`.
        if let Some(state) = json_as_i64(data.get("State")) {
            if let Some(armed) = apply_device_state(chain, state) {
                self.set_armed(armed);
                if state == 5 {
                    // `2006` says triggered: the shot processes exactly
                    // like a `9043` would, until the next arm.
                    self.ctx.set_native_processing(true);
                }
                // A `2006` State of 4 (armed) or 5 (triggered) proves the ARM
                // took effect exactly like the `2007` ack: clear the
                // unconfirmed-ARM warning a lost `2007` left up, so the banner
                // stops saying RESTART while the unit is armed and READY.
                if state == 4 || state == 5 {
                    self.ctx.set_arm_unconfirmed(false);
                }
                // The status follows the confirmed ARM state however it
                // arrives: a `2007` lost on the wire is reconciled here
                // exactly like the ack itself, once the session chain is
                // complete and no alignment hold waits for the user.
                if chain.stage == ChainStage::Ready && !self.ctx.awaiting_alignment() {
                    self.ctx.set_lm_status(if armed {
                        "CONNECTED, READY"
                    } else {
                        "CONNECTED, DISARMED"
                    });
                }
            }
        }

        if let Some(fw) = snapshot.fw.as_deref() {
            self.ctx.set_native_fw_version(fw);
        }
        if let Some(level) = snapshot.battery {
            self.ctx.set_lm_battery(level.min(100) as u8);
        }
        if let Some(charging) = read_charging(value) {
            self.ctx.set_lm_charging(if charging {
                ChargeState::Charging
            } else {
                ChargeState::NotCharging
            });
        }

        match record_telemetry_change(&self.telemetry, &snapshot) {
            TelemetryChange::First => self.ctx.logger.debug(format!(
                "RDC evtID {event_id} DeviceParams (first): {}",
                summarise(&snapshot)
            )),
            TelemetryChange::Changed => self.ctx.logger.debug(format!(
                "RDC evtID {event_id} DeviceParams (changed): {}",
                summarise(&snapshot)
            )),
            TelemetryChange::Steady => {
                if self.ctx.verbose_diagnostics() {
                    self.ctx
                        .logger
                        .debug(format!("RDC evtID {event_id}: {}", summarise(&snapshot)));
                }
            }
        }
    }

    /// Ingest `HittingAreaData` (`9053`) — ~1-2 Hz radar telemetry.
    /// Acquires `self.hitting_area` once and avoids allocating on steady ticks.
    pub(super) fn ingest_hitting_area(&self, value: &Value) {
        let data = value.get("Data").unwrap_or(value);
        let placed = data.get("isDevicePlaced").and_then(Value::as_bool);
        let tilt = data.get("tiltAngleStatus").and_then(Value::as_str);

        if let Some(reading) = crate::launch_monitor::mlm2pro::alignment::parse_tilt_reading(value)
        {
            self.ctx.set_tilt(reading);
        }
        let sample = crate::launch_monitor::mlm2pro::alignment::parse_ball_position_sample(value);
        if let Some(ref s) = sample {
            self.ctx.set_ball_position(s.clone());
        }

        let (log_first_ranges, change) = match self.hitting_area.lock() {
            Ok(mut guard) => {
                let was_none = guard.is_none();
                let change = if placed.is_none() && tilt.is_none() {
                    if was_none && sample.is_some() {
                        *guard = Some(HittingAreaKey {
                            placed: None,
                            tilt: None,
                        });
                    }
                    None
                } else {
                    match guard.as_ref() {
                        None => {
                            *guard = Some(HittingAreaKey {
                                placed,
                                tilt: tilt.map(str::to_owned),
                            });
                            Some(TelemetryChange::First)
                        }
                        Some(prev) if prev.placed != placed || prev.tilt.as_deref() != tilt => {
                            let is_first_summary = prev.placed.is_none() && prev.tilt.is_none();
                            *guard = Some(HittingAreaKey {
                                placed,
                                tilt: tilt.map(str::to_owned),
                            });
                            Some(if is_first_summary {
                                TelemetryChange::First
                            } else {
                                TelemetryChange::Changed
                            })
                        }
                        Some(_) => Some(TelemetryChange::Steady),
                    }
                };
                (was_none, change)
            }
            Err(_) => (
                true,
                if placed.is_some() || tilt.is_some() {
                    Some(TelemetryChange::First)
                } else {
                    None
                },
            ),
        };

        if log_first_ranges {
            if let Some(s) = sample {
                let ranges = format_ranges(&s);
                self.ctx
                    .logger
                    .debug(format!("RDC evt9053 HittingArea fields: {ranges}"));
            }
        }

        let label = match change {
            Some(TelemetryChange::First) => "first",
            Some(TelemetryChange::Changed) => "changed",
            _ => return,
        };
        let summary = match (placed, tilt) {
            (Some(p), Some(t)) => format!("placed={p} tilt={t}"),
            (Some(p), None) => format!("placed={p}"),
            (None, Some(t)) => format!("tilt={t}"),
            (None, None) => return,
        };
        self.ctx
            .logger
            .debug(format!("RDC evt9053 HittingArea ({label}): {summary}"));
    }
}
