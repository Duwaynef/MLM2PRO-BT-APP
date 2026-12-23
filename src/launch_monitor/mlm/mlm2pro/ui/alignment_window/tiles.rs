//! Camera tile renderer for the Alignment screen: one live camera view with
//! the centre line and the Ball Placement overlay painted over the video.

use super::layout::{rs_view_rect, TileChrome, TileSlot};
use super::overlay::{
    paint_data_toggles, paint_gs_overlay, paint_legend_bar, paint_rs_overlay, TileOverlay,
};
use super::pumps::{camera_stream, camera_stream_error, stream_label};
use super::AlignmentWindowState;
use crate::launch_monitor::mlm2pro::alignment::{
    BallPositionSample, BoxUIState, CAMERA_GS, GS_SENSOR_H, GS_SENSOR_W,
};
use crate::launch_monitor::mlm2pro::Mlm2ProView;
use crate::state::UiState;
use crate::ui::video_tiles::{fit_aspect_inside, truncate_label, upload_texture, TILE_HEADER_H};
use crate::video::{FramePump, PumpStatus};
use eframe::egui;

/// What [`render_camera_tiles`] paints over the video.
#[derive(Clone, Copy, Debug)]
pub(super) struct TilesLayout {
    /// Draw the centre line (`Settings.json` key `video.alignment_overlay_enabled`).
    pub center_line: bool,
    /// Ball Placement mode: hitting-area rings plus the legend (Impact Vision)
    /// or the Ball/Club Data toggles (Shot Vision).
    pub ball_placement: bool,
}

/// Build the overlay context (`None` before the first `9053` sample arrives).
pub(super) fn tile_overlay_ctx(
    layout: TilesLayout,
    sample: Option<&BallPositionSample>,
    box_state: BoxUIState,
    camera: u8,
) -> Option<TileOverlay<'_>> {
    Some(TileOverlay {
        sample: sample?,
        box_state,
        camera,
        center_line: layout.center_line,
        ball_placement: layout.ball_placement,
    })
}

/// Fill the remaining space with the selected camera's live view.
pub(super) fn render_camera_tiles(
    ui: &mut egui::Ui,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    layout: TilesLayout,
) {
    let camera = state.wizard.camera;
    let (id, name, pump, tex, size) = match camera {
        CAMERA_GS => (
            "mlm2pro_live_gs",
            "Impact Vision",
            &state.pump_gs,
            &mut state.tex_gs,
            &mut state.size_gs,
        ),
        _ => (
            "mlm2pro_live_rs",
            "Shot Vision",
            &state.pump_rs,
            &mut state.tex_rs,
            &mut state.size_rs,
        ),
    };
    let error = camera_stream_error(ui_state, camera);
    let pump_bad = matches!(
        pump.status(),
        PumpStatus::Failed(_) | PumpStatus::FfmpegMissing
    );
    // While the unit is armed the device refuses the camera stream: the
    // view is stopped and the tile says so, instead of retrying the
    // refused stream. Disarm brings the view back on its own.
    let armed_paused = state
        .paused_armed
        .get(camera as usize)
        .copied()
        .unwrap_or(false);
    let header = (error.is_some() || pump_bad || armed_paused).then(|| {
        if armed_paused {
            format!("{name} · Camera paused while the unit is armed")
        } else {
            stream_label(camera_stream(ui_state, camera), pump, error, name)
        }
    });
    let overlay = tile_overlay_ctx(
        layout,
        ui_state.mlm2pro().ball_position.as_ref(),
        state.wizard.box_state,
        camera,
    );
    let mut toggle_click: Option<BoxUIState> = None;
    let container = ui.available_size().max(egui::vec2(1.0, 1.0));
    video_tile(
        ui,
        id,
        TileSlot { tex, size },
        pump,
        TileChrome {
            header: header.as_deref(),
            container,
        },
        overlay.as_ref(),
        &mut toggle_click,
    );
    if let Some(box_state) = toggle_click {
        state.wizard.set_box_state(box_state);
    }
}

/// One live camera tile inside a fixed-size container. With a `9053` sample the
/// view is sensor-locked (portrait stage, Shot Vision panned onto the ball), so
/// toggling overlays never moves the video; before that it is aspect-fitted.
fn video_tile(
    ui: &mut egui::Ui,
    id: &str,
    slot: TileSlot<'_>,
    pump: &FramePump,
    chrome: TileChrome<'_>,
    overlay: Option<&TileOverlay<'_>>,
    toggle_click: &mut Option<BoxUIState>,
) {
    let container = chrome.container;
    ui.push_id(id, |ui| {
        let _ = ui.allocate_ui_with_layout(
            container,
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                if let Some(header) = chrome.header {
                    let (header_rect, _) = ui.allocate_exact_size(
                        egui::vec2(container.x.max(1.0), TILE_HEADER_H),
                        egui::Sense::hover(),
                    );
                    ui.painter().text(
                        header_rect.left_center() + egui::vec2(2.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        truncate_label(header, container.x - 8.0),
                        egui::FontId::proportional(14.0),
                        ui.ctx().style().visuals.strong_text_color(),
                    );
                }
                let area = ui.available_size();
                let (rect, _) = ui.allocate_exact_size(
                    egui::vec2(area.x.max(1.0), area.y.max(1.0)),
                    egui::Sense::hover(),
                );
                ui.painter().rect_filled(
                    rect,
                    6.0,
                    crate::ui::theme::video_bg(&crate::ui::theme::Palette::of(ui.ctx())),
                );
                if let Some(frame) = pump.next_frame() {
                    upload_texture(ui.ctx(), id, slot.tex, slot.size, &frame);
                }
                let stage = if overlay.is_some() {
                    fit_aspect_inside(rect, GS_SENSOR_W as f32 / GS_SENSOR_H as f32)
                } else {
                    rect
                };
                let img_rect = slot.tex.as_ref().and_then(|t| {
                    let [tw, th] = t.size();
                    if tw == 0 || th == 0 {
                        return None;
                    }
                    Some(match overlay {
                        Some(ov) if ov.camera == CAMERA_GS => stage,
                        Some(ov) => rs_view_rect(stage, ov.sample.x1, ov.sample.x2),
                        None => fit_aspect_inside(stage, tw as f32 / th as f32),
                    })
                });
                let (Some(tex), Some(img)) = (slot.tex.as_ref(), img_rect) else {
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        pump.status().label(),
                        egui::FontId::proportional(15.0),
                        crate::ui::theme::video_dim_text(),
                    );
                    return;
                };
                let clipped = ui.painter().with_clip_rect(stage);
                clipped.image(
                    tex.id(),
                    img,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    crate::ui::theme::image_tint(),
                );
                let Some(ov) = overlay else { return };
                let visible = img.intersect(stage);
                if ov.camera == CAMERA_GS {
                    paint_gs_overlay(&clipped, img, ov);
                    if ov.ball_placement && visible.width() > 0.0 {
                        paint_legend_bar(ui, visible);
                    }
                } else {
                    paint_rs_overlay(&clipped, img, ov);
                    if ov.ball_placement && visible.width() > 0.0 {
                        paint_data_toggles(ui, visible, ov.box_state, toggle_click);
                    }
                }
            },
        );
    });
}
