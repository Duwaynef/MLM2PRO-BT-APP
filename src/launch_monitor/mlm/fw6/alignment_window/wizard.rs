//! The single-screen **Alignment** view: Impact Vision / Shot Vision camera
//! tabs, a Ball Placement ON/OFF toggle, the live camera feed, the Unit Level
//! readout + gauge under it, and "Start Session".

use super::overlay::{rgb, rgba};
use super::pumps::push_camera_start;
use super::tiles::{render_camera_tiles, TilesLayout};
use super::{set_alignment_gate, AlignmentWindowState};
use crate::launch_monitor::mlm2pro::alignment::{
    format_level_reading, gauge_indicator_x, level_page_texts, TiltFreshness, TiltReading,
    TiltStatus, ALIGNMENT_DESCRIPTION, CAMERA_GS, CAMERA_RS, GAUGE_BAND_ALPHA, GAUGE_BAND_LEFT_END,
    GAUGE_BAND_RIGHT_START, GAUGE_BAR_COLOR, GAUGE_GREEN_COLOR, GAUGE_LABEL_MINUS,
    GAUGE_LABEL_PLUS, GAUGE_RED_COLOR, LEVEL_ERROR_COLOR, LEVEL_OK_COLOR,
};
use crate::launch_monitor::mlm2pro::Mlm2ProView;
use crate::launch_monitor::MonitorCommand;
use crate::state::{SharedContext, UiState};
use crate::ui::theme;
use eframe::egui;
use std::time::Instant;

/// Gauge band height and label row height in egui points.
const GAUGE_HEIGHT_PT: f32 = 22.0;
const GAUGE_LABELS_PT: f32 = 16.0;

/// Render the Alignment screen. The footer (level readout, Start Session and
/// toggles) is laid out first in a bottom panel so the video always gets
/// exactly the space that is left.
pub(super) fn render_alignment(
    ui: &mut egui::Ui,
    ctx: &SharedContext,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    actions: &mut Vec<MonitorCommand>,
    freshness: TiltFreshness,
) {
    if state.wants_camera_start(ui_state, freshness) {
        state.wizard_camera_requested = Some(state.wizard.camera);
        let rs_live = state.camera_is_live(ui_state, CAMERA_RS);
        let gs_live = state.camera_is_live(ui_state, CAMERA_GS);
        push_camera_start(actions, state, state.wizard.camera, rs_live, gs_live);
    }

    // Sequence-deduplicated stabilized live feed so repeated UI repaints of
    // the same `9053` sample never defeat status debouncing.
    let stabilized = state.tilt_stab.commit_sample(
        ui_state.mlm2pro().tilt.as_ref(),
        ui_state.mlm2pro().tilt_seq,
        Instant::now(),
    );
    let display: Option<TiltReading> = state.tilt_gate.display(stabilized.as_ref()).cloned();

    camera_bar(ui, state, ui_state, actions);

    egui::TopBottomPanel::bottom("alignment_footer")
        .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 4)))
        .show_separator_line(false)
        .default_height(150.0)
        .show_inside(ui, |ui| {
            unit_level(ui, state, ui_state, actions, display.as_ref(), freshness);
            ui.add_space(4.0);
            session_controls(ui, ctx, state, ui_state, display.as_ref());
        });

    let layout = TilesLayout {
        center_line: ui_state.settings.video.alignment_overlay_enabled,
        ball_placement: state.wizard.ball_placement,
    };
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show_inside(ui, |ui| render_camera_tiles(ui, state, ui_state, layout));
}

/// Camera tabs (`IMPACT VISION` / `SHOT VISION`) with a 3pt accent
/// indicator under the active tab, and the Ball Placement toggle on the right.
fn camera_bar(
    ui: &mut egui::Ui,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    actions: &mut Vec<MonitorCommand>,
) {
    let rs_live = state.camera_is_live(ui_state, CAMERA_RS);
    let gs_live = state.camera_is_live(ui_state, CAMERA_GS);
    ui.horizontal(|ui| {
        for (camera_id, label) in [(CAMERA_GS, "IMPACT VISION"), (CAMERA_RS, "SHOT VISION")] {
            let active = state.wizard.camera == camera_id;
            let resp = ui.add(
                egui::Button::new(
                    egui::RichText::new(label)
                        .color(if active {
                            ui.visuals().strong_text_color()
                        } else {
                            ui.visuals().text_color()
                        })
                        .strong()
                        .size(14.0),
                )
                .frame(false)
                .min_size(egui::vec2(150.0, 28.0)),
            );
            if active {
                let rect = resp.rect;
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(rect.min.x, rect.max.y + 2.0),
                        egui::pos2(rect.max.x, rect.max.y + 5.0),
                    ),
                    0.0,
                    theme::Palette::of(ui.ctx()).accent,
                );
            }
            let hover = match camera_id {
                CAMERA_GS => "Impact Vision — close-up impact camera view.",
                _ => "Shot Vision — wide down-the-line camera view.",
            };
            if resp.on_hover_text(hover).clicked() && state.wizard.camera != camera_id {
                state.wizard.camera = camera_id;
                // Mid-session the cameras stay off until the user re-aligns.
                if ui_state.mlm2pro().camera_link_connected()
                    && !state.session_released
                    && !state.camera_is_live(ui_state, camera_id)
                {
                    state.wizard_camera_requested = Some(camera_id);
                    push_camera_start(actions, state, camera_id, rs_live, gs_live);
                }
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let on = state.wizard.ball_placement;
            let label = if on {
                "Ball Placement: ON"
            } else {
                "Ball Placement: OFF"
            };
            if theme::pill_tab_button(ui, label, on, 28.0)
                .on_hover_text(
                    "Show the ball placement target (hitting area) over the current \
                     camera view",
                )
                .clicked()
            {
                state.wizard.toggle_ball_placement();
            }
        });
    });
    ui.add_space(4.0); // room for the active tab's underline
}

/// Text color for a tilt status.
fn level_color(ui: &egui::Ui, status: Option<TiltStatus>) -> egui::Color32 {
    let palette = theme::Palette::of(ui.ctx());
    match status {
        Some(TiltStatus::Ok) => palette.readable(rgb(LEVEL_OK_COLOR)),
        Some(TiltStatus::TooFarForward | TiltStatus::TooFarBackwards) => {
            palette.readable(rgb(LEVEL_ERROR_COLOR))
        }
        Some(TiltStatus::Undefined) | None => ui.visuals().weak_text_color(),
    }
}

/// Compact Unit Level readout under the video: reading + status, freshness,
/// the level gauge, and one line of guidance.
fn unit_level(
    ui: &mut egui::Ui,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    actions: &mut Vec<MonitorCommand>,
    display: Option<&TiltReading>,
    freshness: TiltFreshness,
) {
    let status = display.map(|r| r.status);
    let color = level_color(ui, status);
    let (warning, info) = level_page_texts(status);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Unit Level").strong().size(15.0));
        match display {
            Some(r) => {
                ui.label(
                    egui::RichText::new(format!("{}°", format_level_reading(r.degrees)))
                        .size(20.0)
                        .strong()
                        .color(color),
                );
                let text = match (warning, r.status) {
                    (Some(w), _) => w,
                    (None, TiltStatus::Ok) => "Level",
                    (None, _) => "Unknown",
                };
                ui.label(egui::RichText::new(text).strong().color(color));
                if r.placed == Some(false) {
                    ui.label(egui::RichText::new("· unit not placed").weak());
                }
            }
            None => {
                ui.label(egui::RichText::new("Waiting for level data…").weak());
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            level_freshness(ui, state, ui_state, actions, freshness);
        });
    });
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(
            ui.available_width().max(120.0),
            GAUGE_HEIGHT_PT + GAUGE_LABELS_PT,
        ),
        egui::Sense::hover(),
    );
    paint_level_gauge(ui, rect, display);
    let guidance = match (warning, info) {
        (Some(_), Some(text)) => text,
        _ => ALIGNMENT_DESCRIPTION,
    };
    ui.label(egui::RichText::new(guidance).size(13.0).weak());
}

/// Right-aligned freshness note with a Refresh button when the feed stalls.
fn level_freshness(
    ui: &mut egui::Ui,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    actions: &mut Vec<MonitorCommand>,
    freshness: TiltFreshness,
) {
    let palette = theme::Palette::of(ui.ctx());
    if state.tilt_gate.is_locked() {
        ui.label(
            egui::RichText::new("Locked at session start")
                .color(palette.accent)
                .size(13.0),
        );
        return;
    }
    let refresh = |ui: &mut egui::Ui| {
        ui.button("Refresh")
            .on_hover_text("Restart the level readout")
            .clicked()
    };
    match freshness {
        TiltFreshness::Live => {
            let age = ui_state
                .mlm2pro()
                .tilt_updated_at
                .map(|t| t.elapsed().as_secs())
                .unwrap_or(0);
            ui.label(
                egui::RichText::new(format!("Live · updated {age}s ago"))
                    .color(palette.readable(palette.good))
                    .size(13.0),
            );
        }
        TiltFreshness::Stale => {
            if refresh(ui) {
                state.push_tilt_resume(ui_state, actions);
            }
            ui.label(
                egui::RichText::new("Level readout paused")
                    .color(palette.readable(palette.warning))
                    .size(13.0),
            );
        }
        TiltFreshness::Never => {
            if ui_state.mlm2pro().camera_link_connected() && refresh(ui) {
                state.push_tilt_resume(ui_state, actions);
            }
            let text = if ui_state.mlm2pro().camera_link_connected() {
                "No level data yet"
            } else {
                "Connecting…"
            };
            ui.label(egui::RichText::new(text).weak().size(13.0));
        }
    }
}

/// "Start Session" (or "Re-align" once started) and the window's toggles.
fn session_controls(
    ui: &mut egui::Ui,
    ctx: &SharedContext,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    display: Option<&TiltReading>,
) {
    let connected = ui_state.mlm2pro().camera_link_connected();
    let gate_enabled = ui_state.settings.video.alignment_gate_enabled;
    let gate_pending = gate_enabled && connected && !state.session_released;
    ui.horizontal_wrapped(|ui| {
        if state.session_released {
            if ui
                .add(theme::accent_button(ui.ctx(), "Re-align"))
                .on_hover_text(
                    "Turn the camera back on and check the level again. Click Start \
                     Session when you are done.",
                )
                .clicked()
            {
                state.realign();
            }
            ui.label(
                egui::RichText::new("Session started — the camera is off while you play.")
                    .weak()
                    .size(13.0),
            );
        } else {
            let aligned = display.is_some_and(|r| r.is_aligned());
            let can_start = connected && (aligned || !gate_pending);
            let start = ui
                .add_enabled(
                    can_start,
                    theme::accent_button(ui.ctx(), "Start Session")
                        .min_size(egui::vec2(120.0, 30.0)),
                )
                .on_hover_text(
                    "Close this window. The launch monitor arms when you press ARM \
                     or your simulator asks for it.",
                );
            if start.clicked() {
                state.start_session();
            }
            let hint = if !connected {
                Some("Connect the launch monitor to start")
            } else if !can_start {
                Some("Level the unit to start, or untick \"Require alignment before session\"")
            } else {
                None
            };
            if let Some(hint) = hint {
                ui.label(egui::RichText::new(hint).weak().size(13.0));
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        let mut gate = gate_enabled;
        if ui
            .checkbox(&mut gate, "Require alignment before session")
            .on_hover_text(
                "When checked, this window opens before your session and holds it\n\
                 until you click Start Session. A simulator ready that arrives\n\
                 meanwhile is remembered, not lost: Start Session arms for it while\n\
                 that simulator is still connected.\n\
                 When unchecked, alignment is skipped, including a session that is\n\
                 waiting now. Either way the launch monitor stays disarmed until you\n\
                 press ARM or your simulator asks for it.\n\
                 Same setting as Settings > Video & Alignment.",
            )
            .changed()
        {
            // Releasing a waiting session also closes the window.
            set_alignment_gate(ctx, state, ui_state, gate);
        }
        ui.separator();
        let mut line = ui_state.settings.video.alignment_overlay_enabled;
        if ui
            .checkbox(&mut line, "Center line")
            .on_hover_text("Draw the alignment center line over the video")
            .changed()
        {
            ctx.update_settings(move |s| s.video.alignment_overlay_enabled = line);
        }
    });
}

/// Level gauge: 2pt `#404040` bottom bar, red `#EF4444` @0.2 bands at
/// 0..20% and 80..100%, green `#05944F` @0.2 band at 20..80%, 1pt ticks at
/// 20%/80%, `-0.3`/`+0.3` labels, plus a moving needle indicator.
fn paint_level_gauge(ui: &egui::Ui, rect: egui::Rect, reading: Option<&TiltReading>) {
    let painter = ui.painter();
    let bar_h = 2.0;
    let band = egui::Rect::from_min_max(
        rect.min,
        egui::pos2(rect.max.x, rect.max.y - GAUGE_LABELS_PT - bar_h),
    );
    let w = band.width();
    let x20 = band.min.x + GAUGE_BAND_LEFT_END * w;
    let x80 = band.min.x + GAUGE_BAND_RIGHT_START * w;
    let alpha = (GAUGE_BAND_ALPHA * 255.0).round() as u8;
    let red = rgba(GAUGE_RED_COLOR, alpha);
    let green = rgba(GAUGE_GREEN_COLOR, alpha);
    painter.rect_filled(
        egui::Rect::from_min_max(band.min, egui::pos2(x20, band.max.y)),
        0.0,
        red,
    );
    painter.rect_filled(
        egui::Rect::from_min_max(egui::pos2(x20, band.min.y), egui::pos2(x80, band.max.y)),
        0.0,
        green,
    );
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(x80, band.min.y),
            egui::pos2(band.max.x, band.max.y),
        ),
        0.0,
        red,
    );
    let bar_color = rgb(GAUGE_BAR_COLOR);
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(rect.min.x, band.max.y),
            egui::pos2(rect.max.x, band.max.y + bar_h),
        ),
        0.0,
        bar_color,
    );
    painter.line_segment(
        [egui::pos2(x20, band.min.y), egui::pos2(x20, band.max.y)],
        egui::Stroke::new(1.0_f32, bar_color),
    );
    painter.line_segment(
        [egui::pos2(x80, band.min.y), egui::pos2(x80, band.max.y)],
        egui::Stroke::new(1.0_f32, bar_color),
    );
    let label_y = band.max.y + bar_h + 2.0;
    let text_color = ui.ctx().style().visuals.text_color();
    for (x, label) in [(x20, GAUGE_LABEL_MINUS), (x80, GAUGE_LABEL_PLUS)] {
        painter.text(
            egui::pos2(x, label_y),
            egui::Align2::CENTER_TOP,
            label,
            egui::FontId::proportional(12.0),
            text_color,
        );
    }
    if let Some(r) = reading {
        let ix = band.min.x + gauge_indicator_x(r.degrees) * w;
        let color = match r.status {
            TiltStatus::Ok => rgb(LEVEL_OK_COLOR),
            _ => rgb(LEVEL_ERROR_COLOR),
        };
        painter.line_segment(
            [egui::pos2(ix, band.min.y), egui::pos2(ix, band.max.y)],
            egui::Stroke::new(2.0_f32, color),
        );
        painter.circle_filled(egui::pos2(ix, band.min.y), 3.5, color);
    }
}

#[cfg(test)]
mod tests {
    use crate::launch_monitor::mlm2pro::alignment::{
        build_camera_stream_packet, camera_switch_needs_stop_other, level_page_texts, TiltStatus,
        CAMERA_GS, CAMERA_RS,
    };

    #[test]
    fn wizard_camera_tab_sends_command_sequence() {
        assert!(camera_switch_needs_stop_other(CAMERA_RS, true, false));
        assert!(camera_switch_needs_stop_other(CAMERA_GS, true, false));
        assert!(!camera_switch_needs_stop_other(CAMERA_RS, true, true));

        let rs = build_camera_stream_packet(true, CAMERA_RS, 7, false);
        let gs = build_camera_stream_packet(true, CAMERA_GS, 7, false);
        let rs_v: serde_json::Value = serde_json::from_str(&rs).unwrap();
        let gs_v: serde_json::Value = serde_json::from_str(&gs).unwrap();
        assert_eq!(rs_v.get("CommandID").and_then(|v| v.as_u64()), Some(10009));
        assert_eq!(gs_v.get("CommandID").and_then(|v| v.as_u64()), Some(10009));
        assert_eq!(
            rs_v.get("Data")
                .and_then(|d| d.get("CameraId"))
                .and_then(|v| v.as_u64()),
            Some(0)
        );
        assert_eq!(
            gs_v.get("Data")
                .and_then(|d| d.get("CameraId"))
                .and_then(|v| v.as_u64()),
            Some(1)
        );
        let stop = build_camera_stream_packet(false, CAMERA_GS, 8, false);
        let stop_v: serde_json::Value = serde_json::from_str(&stop).unwrap();
        assert_eq!(
            stop_v.get("CommandID").and_then(|v| v.as_u64()),
            Some(10010)
        );
    }

    #[test]
    fn level_page_texts_match_status_mapping() {
        assert_eq!(
            level_page_texts(Some(TiltStatus::Ok)),
            (None, Some("Your unit is level."))
        );
        let (w, i) = level_page_texts(Some(TiltStatus::TooFarForward));
        assert_eq!(w, Some("Unit Tilted Too Far Forward"));
        assert!(i.unwrap().starts_with("Tilt the unit back to level"));

        let (w, i) = level_page_texts(Some(TiltStatus::TooFarBackwards));
        assert_eq!(w, Some("Unit Tilted Too Far Backward"));
        assert!(i.unwrap().starts_with("Tilt the unit forward to level"));

        assert_eq!(level_page_texts(Some(TiltStatus::Undefined)), (None, None));
        assert_eq!(level_page_texts(None), (None, None));
    }
}
