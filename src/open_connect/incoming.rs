//! What the app does when a simulator says something: player info, arm, shot
//! acknowledgement, and no-shot. Shared by the OpenConnect JSON path and the
//! Pureplay session, so both drive the launch monitor the same way.
//!
//! The OpenConnect codes: 200 acknowledges the shot we sent, 201 carries the
//! player (club, handedness, distance) and arms, 203 says no shot came.

use crate::launch_monitor::{ArmIntent, MonitorCommand};
use crate::open_connect::protocol::{normalize_club_code, normalize_handed, PlayerInfo};
use crate::state::{BackendCommand, SharedContext};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A 203 disarms only if no shot went out for this long.
pub const DISARM_AFTER_SHOT_GUARD: Duration = Duration::from_secs(20);
/// ... and not right after an ARM either.
pub const DISARM_AFTER_ARM_GUARD: Duration = Duration::from_secs(5);

pub struct Incoming<'a> {
    pub ctx: &'a SharedContext,
    pub is_putting: &'a AtomicBool,
    pub is_device_armed: &'a AtomicBool,
    pub last_armed: &'a Mutex<Instant>,
    pub last_shot: &'a Mutex<Instant>,
}

impl Incoming<'_> {
    /// Code 200: the simulator acknowledged the shot we sent. Clears the
    /// stale armed flag so a later 201 (next hole/player info) can re-arm
    /// cleanly.
    pub fn shot_ack(&self, now: Instant) {
        if let Ok(mut guard) = self.last_shot.lock() {
            *guard = now;
        }
        self.is_device_armed.store(false, Ordering::SeqCst);
        // A shot went through: a remembered ready from the hold era is
        // stale. Simulators that answer every packet with its own 200
        // simply repeat a no-op.
        self.ctx.take_simulator_ready_dropped();
    }

    /// Code 201, player part: club and handedness. A putter starts putting,
    /// any other club stops it.
    pub fn player_info(&self, player: Option<&PlayerInfo>) {
        let Some(player) = player else {
            self.ctx
                .logger
                .warn("OpenConnectTCPClient: Invalid response or no player information");
            self.ctx.set_gspro_club("");
            self.ctx.set_gspro_handed("");
            return;
        };

        if let Some(handed) = &player.handed {
            let h = normalize_handed(handed);
            self.set_handed(&h);
        } else {
            self.ctx.set_gspro_handed("");
        }

        let club_norm = match &player.club {
            Some(club_raw) => self.set_club(club_raw),
            None => {
                self.ctx
                    .logger
                    .debug("OpenConnectTCPClient: No club information available");
                self.ctx.set_gspro_club("");
                String::new()
            }
        };
        let handed_norm = self.ctx.current_handed();

        if !club_norm.is_empty() || !handed_norm.is_empty() {
            self.ctx.send(MonitorCommand::SyncPlayer {
                club: club_norm,
                handed: handed_norm,
            });
        }
    }

    /// Handedness only, normalised. Used by the Pureplay `SetClubInfo` when
    /// the club byte is one we do not know.
    pub fn set_handed(&self, handed: &str) {
        let h = if handed.trim().eq_ignore_ascii_case("LEFT") {
            "LEFT"
        } else {
            "RIGHT"
        };
        self.ctx.set_gspro_handed(h);
    }

    /// The club part of a player message: normalise, start or stop putting,
    /// and hand the club to the launch monitor. Returns the normalised code.
    pub fn set_club(&self, club_raw: &str) -> String {
        let club = normalize_club_code(club_raw);
        self.ctx
            .logger
            .debug(format!("OpenConnectTCPClient: Response: {club}"));
        self.ctx.set_gspro_club(&club);
        if club == "PT" {
            self.ctx
                .logger
                .debug("OpenConnectTCPClient: Club selection is a putter");
            if !self.is_putting.swap(true, Ordering::SeqCst) {
                self.ctx.send(BackendCommand::StartPutting);
            }
        } else {
            self.ctx.logger.debug(format!(
                "OpenConnectTCPClient: Club selection is NOT a putter, it is {club}"
            ));
            if self.is_putting.swap(false, Ordering::SeqCst) {
                self.ctx.send(BackendCommand::StopPutting);
                if self.ctx.read_ui(|ui| ui.putting_wanted) {
                    self.ctx.set_putting_status("CONNECTED, PUTTER NOT SELECTED");
                }
            }
        }
        club
    }

    /// Code 201, arm part. Never while the launch monitor holds it off, and
    /// works again as soon as the hold is over.
    pub fn arm(&self, now: Instant) {
        if self.ctx.remote_arm_held() {
            // Leave `is_device_armed` clear: the next 201 after the hold
            // ends must be able to arm. The ready itself is remembered for
            // Start Session; a doubled message sets the same flag twice.
            self.ctx.remember_simulator_ready_dropped();
            self.ctx.logger.info(
                "OpenConnectTCPClient: Automatic ARM held until the launch monitor is ready for it",
            );
        } else if !self.is_device_armed.swap(true, Ordering::SeqCst) {
            if let Ok(mut guard) = self.last_armed.lock() {
                *guard = now;
            }
            self.ctx.send(MonitorCommand::Arm(ArmIntent::Simulator));
        }
    }

    /// Code 203: no shot came. Disarm when auto-disarm is on and enough time
    /// has passed since the last shot and the last ARM.
    pub fn no_shot(&self, now: Instant) {
        // Whatever 203 means to the simulator that sent it, the remembered
        // ready is stale: the round moved on.
        self.ctx.take_simulator_ready_dropped();
        if !self.ctx.get_settings().launch_monitor.auto_disarm {
            return;
        }
        let since_shot = self
            .last_shot
            .lock()
            .map(|g| now.saturating_duration_since(*g))
            .unwrap_or(Duration::ZERO);
        if since_shot >= DISARM_AFTER_SHOT_GUARD && self.is_device_armed.swap(false, Ordering::SeqCst)
        {
            self.ctx.logger.info("OpenConnectTCPClient: Sending disarm message");
            let prev = self
                .last_armed
                .lock()
                .map(|mut g| std::mem::replace(&mut *g, now))
                .unwrap_or(now);
            if now.saturating_duration_since(prev) > DISARM_AFTER_ARM_GUARD {
                self.ctx.send(MonitorCommand::Disarm);
            } else {
                self.ctx.send(BackendCommand::MonitorDelayed(MonitorCommand::Disarm));
            }
        }
    }
}
