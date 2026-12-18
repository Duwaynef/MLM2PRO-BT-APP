//! The **Last Shot** window: the newest shot's numbers big enough to read
//! from the hitting position, own vector drawings of what the launch
//! monitor measured, and the shot's videos looping as the Settings ask.
//!
//! It is a window of its own (not part of the Home page): opened by the
//! "Open at Start" setting or from the Home Last Shot panel. A new shot
//! replaces what it shows at once; the videos follow when they are ready.
//! Only measured values are shown or drawn — nothing is estimated, and a
//! value the unit did not measure gets no tile, no line and no label.

use crate::measurement::ShotRecord;
use crate::settings::{ReplayLayout, VideoSettings};
use crate::shot_store::StoredShot;
use crate::state::{SharedContext, UiState};
use crate::ui::replay_player::ReplayPlayer;
use crate::ui::{shot_metrics::ShotMetric, theme};
use crate::ui::window_place::WindowMemory;
use eframe::egui;

/// Everything the Last Shot window owns. Held by `AppShell`, never cloned.
pub struct LastShotWindowState {
    player: ReplayPlayer,
    /// Id of the shot the player is set up for; the newest shot replaces it.
    shown: Option<String>,
    /// Plays left after the one running; `None` is endless. Reset for every
    /// new shot (the first play is one of the setting's plays).
    plays_left: Option<u8>,
    /// Whether the window asked for full screen (the button toggles it).
    fullscreen: bool,
    /// Cached viewport title so we don't format every frame.
    title: String,
}

impl LastShotWindowState {
    pub fn new() -> Self {
        Self {
            player: ReplayPlayer::default(),
            shown: None,
            plays_left: None,
            fullscreen: false,
            title: "MLM2PRO — Last Shot".to_string(),
        }
    }

    /// Stop the video decoders (window close / app exit).
    pub fn stop(&mut self, ctx: &SharedContext) {
        let had = self.shown.take();
        self.player.close();
        if let Some(id) = had {
            ctx.logger
                .info(format!("Last Shot: closed (decoders stopped, {id})"));
        }
    }
}

impl Default for LastShotWindowState {
    fn default() -> Self {
        Self::new()
    }
}

/// The viewport id of the Last Shot window (used to focus it on open).
pub fn last_shot_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("mlm2pro_last_shot_window")
}

/// Render the Last Shot window as a separate native OS viewport. Returns
/// `false` when the user closed it. `memory` is `None` while the window is
/// closed and holds its place while it is open.
pub fn render(
    ctx: &SharedContext,
    state: &mut LastShotWindowState,
    memory: &mut Option<WindowMemory>,
    ui_state: &UiState,
    egui_ctx: &egui::Context,
) -> bool {
    const MIN_SIZE: [f32; 2] = [640.0, 480.0];
    let scale_percent = ui_state
        .settings
        .application_settings
        .clamped_ui_scale_percent();
    let title = state.title.clone();
    let window = memory.get_or_insert_with(|| {
        let saved = ui_state.settings.video.last_shot_window.clone();
        WindowMemory::open(Some(egui_ctx), saved, [1000.0, 700.0], MIN_SIZE)
    });
    let save = |changed: Option<_>| {
        if let Some(geometry) = changed {
            ctx.update_settings(|s| s.video.last_shot_window = geometry);
        }
    };
    let builder = window
        .configure(theme::viewport_builder(), egui_ctx.zoom_factor())
        .with_title(title)
        .with_min_inner_size(MIN_SIZE);
    let id = last_shot_viewport_id();
    let still_open = theme::show_window(egui_ctx, id, builder, scale_percent, |vp_ctx, ui| {
        save(window.track(vp_ctx));
        render_body(ctx, state, ui_state, vp_ctx, ui);
    });
    if !still_open {
        save(window.close());
        *memory = None;
    }
    still_open
}

fn render_body(
    ctx: &SharedContext,
    state: &mut LastShotWindowState,
    ui_state: &UiState,
    vp_ctx: &egui::Context,
    ui: &mut egui::Ui,
) {
    // --- header -------------------------------------------------------------
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Last Shot").strong().size(18.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Close").clicked() {
                vp_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            let (label, hover) = if state.fullscreen {
                ("Windowed", "Leave full screen")
            } else {
                ("Full Screen", "Show full screen")
            };
            if ui
                .button(label)
                .on_hover_text(hover)
                .clicked()
            {
                state.fullscreen = !state.fullscreen;
                vp_ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(
                    state.fullscreen,
                ));
            }
        });
    });
    ui.separator();

    // The newest shot, whether it is from this session or an earlier one.
    let Some(shot) = ui_state.shot_store.first() else {
        ui.add_space(16.0);
        ui.weak("No shots yet -- connect and swing!");
        return;
    };
    let s = &shot.shot;

    // A new shot replaces what the window shows at once.
    setup_for_new_shot(state, shot, &ui_state.settings.video);

    let parts = [
        format!("Shot {}", s.shot_number),
        s.club.clone(),
        s.result.clone(),
    ]
    .into_iter()
    .filter(|part| !part.trim().is_empty())
    .collect::<Vec<_>>()
    .join("  ·  ");
    ui.weak(parts);

    // --- the measured values, big enough to read from the hitting position --
    // The values, the drawings and the videos share the whole window: the
    // videos take a side column while it is wide and the space below
    // otherwise; the value size is clamped to the height the tiles get, so
    // the layout fills the window at any size instead of leaving the bottom
    // half empty.
    let tiles = crate::ui::shot_metrics::tiles(s);
    let width = ui.available_width();
    let height = ui.available_height();
    let ffmpeg_missing =
        ui_state.settings.video.last_shot_show_videos && state.player.ffmpeg_missing();
    let videos = ui_state.settings.video.last_shot_show_videos
        && shot.video_count() > 0
        && !ffmpeg_missing;
    // The videos take the space below the values when the window is tall
    // enough for them to be big; in a short window they sit in a side
    // column instead. A window with neither shows no video area.
    let video_below_h = if height >= 640.0 {
        (height * 0.40).clamp(240.0, 520.0)
    } else {
        0.0
    };
    let side_video = video_below_h == 0.0 && width >= 800.0;

    let main_w = if side_video {
        (width - (width * 0.40).max(320.0) - 12.0).max(420.0)
    } else {
        width
    };
    let cols = ((main_w / 170.0).round() as usize).clamp(3, 8);
    let rows = tiles.len().div_ceil(cols).max(1);
    let main_h = height - video_below_h;
    let draw_h = (main_h * 0.28).clamp(120.0, 340.0);
    // A row costs about 1.81 * value_font + 34: the frame margins and the
    // label, plus the raised degree sign at 1.45x that sets the row height.
    // The font is chosen so every row fits the space the values get; a
    // window too short for that scrolls the values instead of cutting them
    // or pushing the drawings out of the window.
    let row_budget = (main_h - draw_h - 8.0 * rows as f32) / rows as f32;
    let value_font = ((row_budget - 34.0) / 1.8125).clamp(12.0, 44.0);

    if tiles.is_empty() {
        ui.add_space(8.0);
        ui.weak("No measured values for this shot.");
        if ffmpeg_missing {
            ui.add_space(6.0);
            crate::ui::ffmpeg_notice::show(ui);
        }
    } else {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            // The values and the drawings, filling their column.
            ui.vertical(|ui| {
                ui.set_width(main_w);
                let chrome = 2.0
                    * (12.0 + theme::tile_stroke(&theme::Palette::of(ui.ctx())).width);
                let cell_w = (((main_w - 8.0 * (cols as f32 - 1.0)) / cols as f32) - chrome)
                    .max(40.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .max_height((main_h - draw_h - 8.0).max(0.0))
                    .show(ui, |ui| {
                        for (row, chunk) in tiles.chunks(cols).enumerate() {
                            if row > 0 {
                                ui.add_space(8.0);
                            }
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                for metric in chunk {
                                    let response = big_tile(ui, metric, cell_w, value_font);
                                    if let Some(hover) = metric.hover {
                                        response.on_hover_text(hover);
                                    }
                                }
                            });
                        }
                    });
                ui.add_space(8.0);
                render_drawings(ui, s, draw_h);
            });
            if side_video {
                let video_w = width - main_w - 12.0;
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(video_w, main_h), egui::Sense::hover());
                show_videos_here(ctx, state, ui, &rect, shot, ReplayLayout::Stacked);
            }
        });
        if videos && !side_video {
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(width, video_below_h), egui::Sense::hover());
            show_videos_here(ctx, state, ui, &rect, shot, ReplayLayout::SideBySide);
        }
    }
}

/// The shot's videos in `rect`, looping as the settings ask.
fn show_videos_here(
    ctx: &SharedContext,
    state: &mut LastShotWindowState,
    ui: &mut egui::Ui,
    rect: &egui::Rect,
    shot: &StoredShot,
    layout: ReplayLayout,
) {
    if rect.height() < 60.0 {
        return;
    }
    let shots_dir = ctx.shots_dir();
    state.player.show_bare(
        ui,
        *rect,
        shot,
        &shots_dir,
        layout,
    );
    // Loop: the setting's plays, endless when it says 0.
    if state.player.has_ended() && loop_again(&mut state.plays_left) {
        state.player.restart_from_zero(shot, &shots_dir);
    }
}

/// Set the player up for `shot` when it is a new one: the angle follows the
/// setting also while the window stays on one shot, the new shot starts its
/// videos by itself, and its plays start over.
fn setup_for_new_shot(
    state: &mut LastShotWindowState,
    shot: &StoredShot,
    settings: &VideoSettings,
) {
    state.player.prefer(settings.last_shot_video, shot);
    if state.shown.as_deref() == Some(shot.id.as_str()) {
        return;
    }
    state.shown = Some(shot.id.clone());
    state.title = format!("MLM2PRO — Last Shot · {}", shot.id);
    state.player.configure_for_shot(shot);
    // 0 plays means endless; otherwise the first play is one of them.
    state.plays_left = if settings.last_shot_loops == 0 {
        None
    } else {
        Some(settings.last_shot_loops - 1)
    };
    if settings.last_shot_show_videos {
        state.player.autoplay();
    }
}

/// Whether the videos play again after one ended: endless while `plays_left`
/// is `None`, otherwise it counts the plays left after the running one.
fn loop_again(plays_left: &mut Option<u8>) -> bool {
    match plays_left {
        None => true,
        Some(0) => false,
        Some(left) => {
            *left -= 1;
            true
        }
    }
}

/// One big value tile: the label over a value sized to read from the
/// hitting position. `min_width` is the cell width the grid computed (the
/// tile fills it, never runs past it); `value_font` is clamped to the height
/// the tiles get. The degree sign sits at the number at a raised, larger
/// size — as on the web page — while other units stay small and close.
/// Returns the tile's response for its hover text.
fn big_tile(ui: &mut egui::Ui, metric: &ShotMetric, min_width: f32, value_font: f32) -> egui::Response {
    let palette = theme::Palette::of(ui.ctx());
    // The value row shrinks to the cell: at the minimum width a 44 px value
    // cannot fit a ~120 px tile, and a value is never cut.
    let galley_w = |text: &str, size: f32| -> f32 {
        egui::WidgetText::from(egui::RichText::new(text).size(size).strong())
            .into_galley(ui, None, f32::INFINITY, egui::FontSelection::Default)
            .size()
            .x
    };
    let fits = |font: f32| -> bool {
        let extra = if metric.unit == "°" {
            galley_w("°", font * 1.45)
        } else if metric.unit.is_empty() {
            0.0
        } else {
            galley_w(metric.unit, (font * 0.5).clamp(11.0, 18.0))
        };
        galley_w(&metric.value, font) + extra + 2.0 <= min_width - 24.0
    };
    let mut value_font = value_font;
    while value_font > 12.0 && !fits(value_font) {
        value_font -= 1.0;
    }
    egui::Frame::new()
        .fill(theme::tile(ui.ctx()))
        .stroke(theme::tile_stroke(&palette))
        .corner_radius(theme::CORNER_RADIUS)
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_min_width(min_width);
            ui.vertical(|ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(metric.label)
                            .size((value_font * 0.42).clamp(11.0, 15.0))
                            .color(palette.muted),
                    )
                    .truncate(),
                );
                // Top-aligned so the raised degree sign rises above the
                // number instead of centring on it.
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    ui.label(
                        egui::RichText::new(&metric.value)
                            .size(value_font)
                            .strong()
                            .color(palette.strong),
                    );
                    if metric.unit == "°" {
                        ui.label(
                            egui::RichText::new("°")
                                .size(value_font * 1.45)
                                .strong()
                                .color(palette.strong),
                        );
                    } else if !metric.unit.is_empty() {
                        ui.label(
                            egui::RichText::new(metric.unit)
                                .size((value_font * 0.5).clamp(11.0, 18.0))
                                .color(palette.muted),
                        );
                    }
                });
            });
        })
        .response
}

/// The three drawings, side by side while they fit, filling `height`: the
/// launch angle from the side, the direction with club path and face from
/// above, and the spin axis on the ball. A card appears only when the unit
/// measured something for it; with nothing measured there are no drawings.
fn render_drawings(ui: &mut egui::Ui, s: &ShotRecord, height: f32) {
    // The same "measured" gates the tiles use.
    let side = s.ball_speed > 0.0;
    let top = s.ball_speed > 0.0 || s.club_path.is_some() || s.face_angle.is_some();
    let spin = s.spin_rate > 0.0;
    let count = usize::from(side) + usize::from(top) + usize::from(spin);
    if count == 0 {
        return;
    }
    let gap = 8.0;
    let available = ui.available_width();
    let card_w = ((available - gap * (count as f32 - 1.0)) / count as f32).max(190.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        if side {
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(card_w, height), egui::Sense::hover());
            drawing_card(ui, rect, "Launch Angle", |painter, area, palette| {
                draw_side_view(painter, area, s.vla, palette);
            });
        }
        if top {
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(card_w, height), egui::Sense::hover());
            // The direction is measured with the ball flight; the path and
            // the face with the club data.
            let dir = side.then_some(s.hla);
            drawing_card(ui, rect, "Direction · Path · Face", |painter, area, palette| {
                draw_top_view(painter, area, dir, s.club_path, s.face_angle, palette);
            });
        }
        if spin {
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(card_w, height), egui::Sense::hover());
            drawing_card(ui, rect, "Spin Axis", |painter, area, palette| {
                draw_spin_axis(painter, area, s.spin_axis, palette);
            });
        }
    });
}

/// A drawing card: its fill, its title and the drawing below the title.
fn drawing_card(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    title: &str,
    draw: impl FnOnce(&egui::Painter, egui::Rect, &theme::Palette),
) {
    let palette = theme::Palette::of(ui.ctx());
    ui.painter()
        .rect_filled(rect, theme::CORNER_RADIUS, theme::tile(ui.ctx()));
    let stroke = theme::tile_stroke(&palette);
    if stroke.width > 0.0 {
        ui.painter()
            .rect_stroke(rect, theme::CORNER_RADIUS, stroke, egui::StrokeKind::Inside);
    }
    ui.painter().text(
        rect.min + egui::vec2(10.0, 7.0),
        egui::Align2::LEFT_TOP,
        title,
        egui::FontId::proportional(15.0),
        palette.muted,
    );
    let inner =
        egui::Rect::from_min_max(rect.min + egui::vec2(0.0, 30.0), rect.max - egui::vec2(0.0, 6.0));
    draw(ui.painter(), inner, &palette);
}

/// A filled arrowhead at `to`, pointing along `from -> to`.
fn arrow_head(
    painter: &egui::Painter,
    from: egui::Pos2,
    to: egui::Pos2,
    color: egui::Color32,
    size: f32,
) {
    let dir = (to - from).normalized();
    let side = egui::vec2(-dir.y, dir.x);
    let a = to - dir * size + side * (size * 0.55);
    let b = to - dir * size - side * (size * 0.55);
    painter.add(egui::Shape::convex_polygon(
        vec![to, a, b],
        color,
        egui::Stroke::NONE,
    ));
}

/// The end of a line of `length` px from `center`, `degrees` off the
/// reference direction, on screen (y grows down). `up` picks the reference:
/// `true` is up the screen (the top view's target line), `false` is to the
/// right (the side view's range line). Positive `degrees` turn right resp.
/// up — the measured angles' own direction.
fn angled_point(center: egui::Pos2, length: f32, degrees: f64, up: bool) -> egui::Pos2 {
    let (sin, cos) = degrees.to_radians().sin_cos();
    if up {
        // 0° straight up; positive turns right.
        egui::pos2(center.x + length * sin as f32, center.y - length * cos as f32)
    } else {
        // 0° to the right; positive turns up.
        egui::pos2(center.x + length * cos as f32, center.y - length * sin as f32)
    }
}

/// A line in dashes, so the target line never reads as a measured one.
fn dashed_line(painter: &egui::Painter, from: egui::Pos2, to: egui::Pos2, color: egui::Color32) {
    const DASHES: usize = 8;
    for i in (0..DASHES).step_by(2) {
        let a = from.lerp(to, i as f32 / DASHES as f32);
        let b = from.lerp(to, (i + 1) as f32 / DASHES as f32);
        painter.line(vec![a, b], egui::Stroke::new(1.0_f32, color));
    }
}

/// Side view of the launch: the range line, the ball on it, and the launch
/// line at the vertical launch angle with its value.
fn draw_side_view(
    painter: &egui::Painter,
    area: egui::Rect,
    vla: f64,
    palette: &theme::Palette,
) {
    let ground_y = area.max.y - 12.0;
    painter.line(
        vec![
            egui::pos2(area.min.x + 8.0, ground_y),
            egui::pos2(area.max.x - 8.0, ground_y),
        ],
        egui::Stroke::new(2.0_f32, palette.muted),
    );
    let ball = egui::pos2(area.min.x + 24.0, ground_y - 6.0);
    painter.circle_filled(ball, 6.0, palette.text);
    // The reference horizontal, and the launch line long enough to stay in
    // the card at any angle.
    let (sin, cos) = vla.to_radians().sin_cos();
    let sin = sin.abs().max(0.08) as f32;
    let cos = cos.abs().max(0.08) as f32;
    let len = ((area.width() - 52.0) / cos)
        .min((ground_y - area.min.y - 14.0) / sin)
        .max(24.0);
    dashed_line(
        painter,
        ball,
        egui::pos2(ball.x + len, ball.y),
        palette.muted,
    );
    let end = angled_point(ball, len, vla, false);
    painter.line(vec![ball, end], egui::Stroke::new(3.5_f32, theme::OK));
    arrow_head(painter, ball, end, theme::OK, 12.0);
    painter.text(
        egui::pos2(area.max.x - 8.0, area.min.y),
        egui::Align2::RIGHT_TOP,
        format!("{vla:.1}°"),
        egui::FontId::proportional(20.0),
        palette.strong,
    );
}

/// Top view from above the ball: the target line up the screen, and the
/// measured launch direction, club path and face angle as lines from the
/// ball, each labelled with its own value at its end. `None` is not
/// measured: no line, no label.
fn draw_top_view(
    painter: &egui::Painter,
    area: egui::Rect,
    direction: Option<f64>,
    path: Option<f64>,
    face: Option<f64>,
    palette: &theme::Palette,
) {
    let ball = egui::pos2(area.center().x, area.max.y - 16.0);
    let len = (area.height() - 30.0).max(30.0);
    dashed_line(
        painter,
        ball,
        egui::pos2(ball.x, ball.y - len - 10.0),
        palette.muted,
    );
    // Staggered lengths so the labels of close angles do not pile up.
    let lines: [(Option<f64>, f32, egui::Color32, &str); 3] = [
        (direction, len, palette.text, "Dir"),
        (path, len * 0.78, theme::OK, "Path"),
        (face, len * 0.56, theme::DANGER, "Face"),
    ];
    for (value, length, color, name) in lines {
        let Some(value) = value else { continue };
        let end = angled_point(ball, length, value, true);
        painter.line(vec![ball, end], egui::Stroke::new(3.5_f32, color));
        arrow_head(painter, ball, end, color, 12.0);
        painter.text(
            end + egui::vec2(6.0, 2.0),
            egui::Align2::LEFT_TOP,
            format!("{name} {value:.1}°"),
            egui::FontId::proportional(16.0),
            color,
        );
    }
    painter.circle_filled(ball, 6.0, palette.text);
}

/// The spin axis on the ball: the ball as a circle, the axis as the line
/// through its centre at the measured angle from horizontal, and the value.
fn draw_spin_axis(
    painter: &egui::Painter,
    area: egui::Rect,
    axis: f64,
    palette: &theme::Palette,
) {
    let center = area.center() + egui::vec2(0.0, 4.0);
    let radius = (area.height() * 0.38).min(area.width() * 0.30).max(14.0);
    painter.circle(
        center,
        radius,
        egui::Color32::TRANSPARENT,
        egui::Stroke::new(2.0_f32, palette.muted),
    );
    let len = radius + 14.0;
    let (sin, cos) = axis.to_radians().sin_cos();
    let dx = len * cos as f32;
    let dy = len * sin as f32;
    painter.line(
        vec![
            egui::pos2(center.x - dx, center.y + dy),
            egui::pos2(center.x + dx, center.y - dy),
        ],
        egui::Stroke::new(3.5_f32, theme::OK),
    );
    arrow_head(
        painter,
        egui::pos2(center.x - dx, center.y + dy),
        egui::pos2(center.x + dx, center.y - dy),
        theme::OK,
        12.0,
    );
    painter.circle_filled(center, 5.0, palette.text);
    painter.text(
        egui::pos2(area.max.x - 8.0, area.min.y),
        egui::Align2::RIGHT_TOP,
        format!("{axis:.1}°"),
        egui::FontId::proportional(20.0),
        palette.strong,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0 is endless; N plays leave N-1 after the running one.
    #[test]
    fn the_first_play_is_one_of_the_setting_s_plays() {
        let mut endless = None;
        assert!(loop_again(&mut endless), "endless loops");
        assert!(loop_again(&mut endless), "and keeps going");

        let mut once = Some(1 - 1); // loops = 1
        assert!(!loop_again(&mut once), "one play, then stop");

        let mut three = Some(3 - 1); // loops = 3
        assert!(loop_again(&mut three));
        assert!(loop_again(&mut three));
        assert!(!loop_again(&mut three));
    }

    /// A new shot is any shot the player is not set up for yet.
    #[test]
    fn a_new_shot_is_the_one_the_player_has_not_shown() {
        let mut state = LastShotWindowState::new();
        assert!(state.shown.is_none());
        let shot = StoredShot::new(
            "shot-9".to_string(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        setup_for_new_shot(
            &mut state,
            &shot,
            &VideoSettings {
                last_shot_show_videos: true,
                last_shot_loops: 2,
                ..VideoSettings::default()
            },
        );
        assert_eq!(state.shown.as_deref(), Some("shot-9"));
        assert_eq!(state.plays_left, Some(1), "2 plays, one running");
        assert_eq!(
            state.title, "MLM2PRO — Last Shot · shot-9",
            "the title follows the shot"
        );
        // The same shot again: nothing resets.
        state.plays_left = Some(0);
        setup_for_new_shot(&mut state, &shot, &VideoSettings::default());
        assert_eq!(state.plays_left, Some(0), "not reset");
        // A new shot with 0 (endless) starts endless again.
        let next = StoredShot::new(
            "shot-10".to_string(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        let endless = VideoSettings {
            last_shot_loops: 0,
            ..VideoSettings::default()
        };
        setup_for_new_shot(&mut state, &next, &endless);
        assert_eq!(state.plays_left, None);
        assert_eq!(state.shown.as_deref(), Some("shot-10"));
    }

    /// The drawings' geometry: 0° along the reference, positive turns right
    /// (top view) resp. up (side view), and the screen's y grows down.
    #[test]
    fn angled_points_turn_the_right_way() {
        let center = egui::pos2(100.0, 200.0);
        // Top view: up is -y.
        assert_eq!(angled_point(center, 50.0, 0.0, true), egui::pos2(100.0, 150.0));
        let right = angled_point(center, 50.0, 90.0, true);
        assert!((right.x - 150.0).abs() < 1e-3 && (right.y - 200.0).abs() < 1e-3);
        let left = angled_point(center, 50.0, -90.0, true);
        assert!((left.x - 50.0).abs() < 1e-3 && (left.y - 200.0).abs() < 1e-3);
        // Side view: right is +x, up is -y.
        let straight = angled_point(center, 50.0, 0.0, false);
        assert_eq!(straight, egui::pos2(150.0, 200.0));
        let up = angled_point(center, 50.0, 45.0, false);
        assert!((up.x - (100.0 + 50.0 * std::f32::consts::FRAC_1_SQRT_2)).abs() < 1e-3);
        assert!((up.y - (200.0 - 50.0 * std::f32::consts::FRAC_1_SQRT_2)).abs() < 1e-3);
    }
}
