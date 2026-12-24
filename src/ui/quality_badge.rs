//! The shot quality badge: a small card drawn over the replay and Last Shot
//! videos with what the unit itself says about the shot's quality — the club
//! data's provenance (measured or estimated), how many GS club observations
//! it was measured from, and the unit's own clear warning flags (radar
//! interference, spin not confident).
//!
//! Nothing here invents a score or interprets a value whose unit is unknown:
//! `ClubDataProjError` is stored with the shot and never displayed, and no
//! threshold turns the flags into a grade. A shot that carries none of this
//! shows no badge at all — the same as the setting being off — and the badge
//! is painted over the video, so it never moves a single pixel of layout.

use crate::impact_overlay::ImpactOverlay;
use crate::measurement::ShotRecord;
use crate::ui::theme;
use eframe::egui;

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

/// The badge's text size and spacing, in points.
const FONT_SIZE: f32 = 12.0;
const PAD_X: f32 = 10.0;
const PAD_Y: f32 = 6.0;
const LINE_GAP: f32 = 2.0;
/// The gap the badge keeps from the video's edges.
const MARGIN: f32 = 8.0;

/// Paint the badge in the top-right corner of `area` (the tile's picture
/// rect), in the theme's card design. Draws nothing when there are no lines
/// or the badge would not fit without clipping — a badge never covers more
/// of the picture than the corner it was given.
pub fn draw(painter: &egui::Painter, ctx: &egui::Context, area: egui::Rect, lines: &[BadgeLine]) {
    if lines.is_empty() || area.width() < 40.0 || area.height() < 40.0 {
        return;
    }
    let palette = theme::Palette::of(ctx);
    let font = egui::FontId::proportional(FONT_SIZE);
    let galleys: Vec<std::sync::Arc<egui::Galley>> = lines
        .iter()
        .map(|l| {
            let color = if l.warning {
                palette.warning
            } else {
                palette.text
            };
            painter.layout_no_wrap(l.text.clone(), font.clone(), color)
        })
        .collect();
    let text_w = galleys.iter().map(|g| g.size().x).fold(0.0_f32, f32::max);
    let text_h: f32 = galleys.iter().map(|g| g.size().y).sum::<f32>()
        + LINE_GAP * lines.len().saturating_sub(1) as f32;
    // The card's own stripe width, as in `last_shot_window::cards`.
    let w = text_w + 2.0 * PAD_X + 5.0;
    let h = text_h + 2.0 * PAD_Y;
    if w + 2.0 * MARGIN > area.width() || h + 2.0 * MARGIN > area.height() {
        return;
    }
    let rect = egui::Rect::from_min_size(
        area.max - egui::vec2(MARGIN + w, MARGIN + h),
        egui::vec2(w, h),
    );
    // The card's chrome: the rounded fill, the stroke and the accent stripe.
    painter.rect(
        rect,
        egui::CornerRadius::same(theme::CORNER_RADIUS.round() as u8),
        palette.card,
        theme::tile_stroke(&palette),
        egui::StrokeKind::Middle,
    );
    let stripe = egui::Rect::from_min_size(
        egui::pos2(rect.min.x + 5.0, rect.min.y + 6.0),
        egui::vec2(3.0, (rect.height() - 12.0).max(4.0)),
    );
    painter.rect_filled(stripe, egui::CornerRadius::same(2), palette.accent);
    let mut y = rect.min.y + PAD_Y;
    for (line, galley) in lines.iter().zip(galleys.iter()) {
        let color = if line.warning {
            palette.warning
        } else {
            palette.text
        };
        painter.galley(
            egui::pos2(rect.min.x + PAD_X + 5.0, y),
            galley.clone(),
            color,
        );
        y += galley.size().y + LINE_GAP;
    }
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
