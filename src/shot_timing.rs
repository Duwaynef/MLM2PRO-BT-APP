//! `[shot-timing]` trace stamps along the shot path, so a shot's latency can
//! be read from the log: unit frame received, session output, forward, the
//! simulator client's enqueue and socket write, the simulator's ack and the
//! shot store. Everything is written at TRACE only; with trace off, each stamp
//! costs one atomic load (the string is never built).
//!
//! One shot is in flight at a time, so one global slot holds its sequence
//! number and the instants. The lines of one shot share `seq=N`.

use crate::logger::{AppLogger, LogLevel};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A stamp older than this belongs to an earlier shot (a test shot or a shot
/// that was never answered) and is ignored.
const MAX_AGE: Duration = Duration::from_secs(30);

struct Slot {
    seq: u64,
    recv: Instant,
    enqueued: Option<Instant>,
}

static SEQ: AtomicU64 = AtomicU64::new(0);
static SLOT: Mutex<Option<Slot>> = Mutex::new(None);

fn slot() -> std::sync::MutexGuard<'static, Option<Slot>> {
    SLOT.lock().unwrap_or_else(|e| e.into_inner())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// A shot left the session `elapsed` after its frame was parsed: a new
/// sequence starts, counted from that frame.
pub fn begin(logger: &AppLogger, elapsed: Duration) {
    if !logger.is_enabled(LogLevel::Trace) {
        return;
    }
    let now = Instant::now();
    let recv = now.checked_sub(elapsed).unwrap_or(now);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    *slot() = Some(Slot {
        seq,
        recv,
        enqueued: None,
    });
    logger.trace(format!(
        "[shot-timing] seq={seq} stage=session-output since_recv={:.3} ms",
        ms(elapsed)
    ));
}

/// One stamp of the current shot: the stage and the time since its frame.
pub fn stamp(logger: &AppLogger, stage: &str) {
    if !logger.is_enabled(LogLevel::Trace) {
        return;
    }
    let guard = slot();
    if let Some(s) = guard.as_ref().filter(|s| s.recv.elapsed() < MAX_AGE) {
        logger.trace(format!(
            "[shot-timing] seq={} stage={stage} since_recv={:.3} ms",
            s.seq,
            ms(s.recv.elapsed())
        ));
    }
}

/// The shot was put on the simulator client's write queue.
pub fn enqueued(logger: &AppLogger) {
    if !logger.is_enabled(LogLevel::Trace) {
        return;
    }
    if let Some(s) = slot().as_mut() {
        s.enqueued = Some(Instant::now());
    }
    stamp(logger, "client-enqueued");
}

/// The writer task finished a socket write; for the first write after the
/// enqueue this is the shot's.
pub fn written(logger: &AppLogger) {
    if !logger.is_enabled(LogLevel::Trace) {
        return;
    }
    let guard = slot();
    let Some(s) = guard.as_ref().filter(|s| s.recv.elapsed() < MAX_AGE) else {
        return;
    };
    let Some(enq) = s.enqueued else { return };
    logger.trace(format!(
        "[shot-timing] seq={} stage=socket-written since_enqueue={:.3} ms since_recv={:.3} ms",
        s.seq,
        ms(enq.elapsed()),
        ms(s.recv.elapsed())
    ));
    drop(guard);
    if let Some(s) = slot().as_mut() {
        s.enqueued = None;
    }
}

/// The simulator acknowledged the shot: the last stamp of the sequence.
pub fn acked(logger: &AppLogger) {
    stamp(logger, "gspro-ack");
    if logger.is_enabled(LogLevel::Trace) {
        *slot() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shot_sequence_is_traced_and_silent_when_trace_is_off() {
        let guard = crate::testdirs::TempDirGuard::new("shot-timing");
        let path = guard.path().join("appLog.log");
        let logger = AppLogger::new_with_rotation(path, false, false);
        logger.set_level(LogLevel::Info);
        begin(&logger, Duration::from_millis(3));
        stamp(&logger, "x");
        assert!(logger.snapshot_arc().is_empty(), "no stamp below trace");
        logger.set_level(LogLevel::Trace);
        begin(&logger, Duration::from_millis(3));
        enqueued(&logger);
        written(&logger);
        acked(&logger);
        let text = logger.snapshot_arc();
        for stage in [
            "stage=session-output",
            "stage=client-enqueued",
            "stage=socket-written",
            "stage=gspro-ack",
        ] {
            assert!(text.contains(stage), "{stage} missing in {text}");
        }
        assert!(text.contains("[shot-timing] seq="));
    }
}
