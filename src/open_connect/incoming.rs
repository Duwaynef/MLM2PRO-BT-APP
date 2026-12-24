//! What the app does when a simulator says something: player info, arm, shot
//! acknowledgement, and the end of a round. Shared by the OpenConnect JSON
//! path and the Pureplay session, so both drive the launch monitor the same
//! way.
//!
//! The OpenConnect codes: 200 acknowledges the shot we sent, 201 carries the
//! player (club, handedness, distance) and arms, 203 says the round ended.

use crate::launch_monitor::{ArmIntent, MonitorCommand};
use crate::open_connect::protocol::{normalize_club_code, normalize_handed, PlayerInfo};
use crate::state::{BackendCommand, SharedContext};
use crate::status::PuttingBar;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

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
                    self.ctx.set_putting_bar(PuttingBar::PutterNotSelected);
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
            // The simulator holds the arm now: when its connection ends,
            // the unit is disarmed after the grace period — unless a manual
            // ARM takes over first.
            self.ctx.set_simulator_armed(true);
            self.ctx
                .logger
                .info("Simulator ready (201): ARM requested for the launch monitor");
            self.ctx.send(MonitorCommand::Arm(ArmIntent::Simulator));
        } else {
            // A doubled 201 (Infinite Tees sends everything twice) or a
            // ready after the unit re-armed itself: nothing new is asked.
            self.ctx
                .logger
                .debug("Simulator ready (201): already armed, no new ARM requested");
        }
    }

    /// Code 203: the simulator's round ended. The unit is disarmed then —
    /// whoever armed it, the simulator or the user by hand. Both real
    /// captures send 203 twice
    /// about two seconds apart with 201s between and around them: the
    /// doubled 203 sends no second disarm (the unit is already disarmed or
    /// disarming), and a 201 between two 203s arms again, so the second
    /// 203 disarms again.
    pub fn round_ended(&self) {
        // Whatever 203 means to the simulator that sent it, the remembered
        // ready is stale: the round moved on.
        self.ctx.take_simulator_ready_dropped();
        // The simulator's own armed bookkeeping goes with the round.
        let sim_armed = self.is_device_armed.swap(false, Ordering::SeqCst);
        // The round is over: any ARM still queued, retried or waiting for the
        // unit's post-shot disarm is withdrawn, whatever the gate below says —
        // the unit stays disarmed until the next 201 or a manual ARM. The
        // shot ack can already have cleared `is_device_armed` while the unit
        // reports disarmed mid-shot, and a doubled 203 finds both false: the
        // post-shot re-arm on `2008` must not bring the unit back then.
        self.ctx.send(MonitorCommand::CancelPendingArm);
        // A doubled 203 sends nothing once the unit is disarmed: Bluetooth
        // flips its flag as the disarm command writes; Native flips when
        // the unit confirms. While the unit still reports armed — however
        // it was armed — the disarm goes out.
        let unit_armed = self.ctx.monitor_status().is_some_and(|s| s.armed);
        if !round_end_disarms(sim_armed, unit_armed) {
            self.ctx
                .logger
                .debug("Round ended (203): no disarm requested - the unit is already disarmed");
            return;
        }
        self.ctx
            .logger
            .info("Round ended (203): disarming the launch monitor.");
        self.ctx.send(MonitorCommand::Disarm);
    }
}

/// Whether a round-ended (203) disarms: the simulator's own armed
/// bookkeeping, or the unit reporting armed however it was armed. Both
/// false means it is already disarmed — a doubled 203 sends nothing.
pub fn round_end_disarms(sim_armed: bool, unit_armed: bool) -> bool {
    sim_armed || unit_armed
}
