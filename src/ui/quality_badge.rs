//! The shot quality badge: a card in the replay stats band with what the unit
//! itself says about the shot's quality — the club data's provenance (measured
//! or estimated), how many GS club observations it was measured from, and the
//! unit's own clear warning flags (radar interference, spin not confident).
//!
//! Nothing here invents a score or interprets a value whose unit is unknown:
//! `ClubDataProjError` is stored with the shot and never displayed, and no
//! threshold turns the flags into a grade. When `show_quality_badge` is on, a
//! shot that carries none of this keeps its card slot with a dim dash so the
//! band height never jumps between shots.

use crate::impact_overlay::ImpactOverlay;
use crate::measurement::ShotRecord;

/// One line of the badge.
#[derive(Debug, Clone, PartialEq)]
pub struct BadgeLine {
    pub text: String,
    /// A warning-flag line: drawn in the theme's warning colour.
    pub warning: bool,
}

impl BadgeLine {
    fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            warning: false,
        }
    }

    fn warning(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            warning: true,
        }
    }
}

/// The badge's lines for a shot: the club data's provenance from the stored
/// `9046` reading, the number of club readings, and — from the shot's
/// Impact extras — the unit's clear warning flags. Empty when the shot
/// carries none of it: a shot without the data shows nothing.
pub fn lines(shot: &ShotRecord, overlay: Option<&ImpactOverlay>) -> Vec<BadgeLine> {
    let mut out = Vec::new();
    match shot.club_est_type {
        // 0 is what the unit reports for club data it measured from its
        // observations; anything else (3 = club never seen, 5, 8, …) stays an
        // estimate, exactly as the app's own provenance rule reads it.
        Some(0) => out.push(BadgeLine::new("Club data: measured")),
        Some(_) => out.push(BadgeLine::new("Club data: estimated")),
        None => {}
    }
    if let Some(n) = shot.club_num_gs_obs.filter(|n| *n > 0) {
        out.push(BadgeLine::new(format!("{n} club readings")));
    }
    if let Some(overlay) = overlay {
        if overlay.radar_interfered == Some(true) {
            out.push(BadgeLine::warning("Radar interference"));
        }
        if overlay.spin_confident == Some(false) {
            out.push(BadgeLine::warning("Spin not confident"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(est: Option<i64>, obs: Option<i64>) -> ShotRecord {
        ShotRecord {
            club_est_type: est,
            club_num_gs_obs: obs,
            ..Default::default()
        }
    }

    fn overlay(radar: Option<bool>, spin: Option<bool>) -> ImpactOverlay {
        ImpactOverlay {
            version: crate::impact_overlay::VERSION,
            radar_interfered: radar,
            spin_confident: spin,
            frames: Vec::new(),
        }
    }

    #[test]
    fn a_shot_without_anything_carries_no_lines() {
        assert!(lines(&record(None, None), None).is_empty());
        // Flags that say nothing (no flag either way) add nothing.
        assert!(lines(&record(None, None), Some(&overlay(None, None))).is_empty());
        assert!(lines(&record(None, None), Some(&overlay(Some(false), Some(true)))).is_empty());
    }

    #[test]
    fn measured_club_data_shows_its_readings() {
        let lines = lines(&record(Some(0), Some(7)), None);
        assert_eq!(
            lines,
            vec![
                BadgeLine::new("Club data: measured"),
                BadgeLine::new("7 club readings"),
            ]
        );
        assert!(lines.iter().all(|l| !l.warning));
    }

    #[test]
    fn any_other_estimation_type_reads_as_estimated() {
        for est in [1, 3, 5, 8] {
            let lines = lines(&record(Some(est), None), None);
            assert_eq!(
                lines,
                vec![BadgeLine::new("Club data: estimated")],
                "est {est}"
            );
        }
    }

    #[test]
    fn the_zip_flags_only_warn_when_they_say_so() {
        let clean = lines(&record(None, None), Some(&overlay(Some(false), Some(true))));
        assert!(clean.is_empty());
        let flagged = lines(&record(None, None), Some(&overlay(Some(true), Some(false))));
        assert_eq!(
            flagged,
            vec![
                BadgeLine {
                    text: "Radar interference".into(),
                    warning: true
                },
                BadgeLine {
                    text: "Spin not confident".into(),
                    warning: true
                },
            ]
        );
    }

    #[test]
    fn a_zero_reading_count_shows_no_line() {
        let lines = lines(&record(Some(0), Some(0)), None);
        assert_eq!(lines, vec![BadgeLine::new("Club data: measured")]);
    }
}
