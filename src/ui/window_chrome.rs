//! The windows' own title bar — the Settings "Hide the title bar" switch.
//!
//! With the setting on, windows are opened without system decorations on
//! Windows and Linux: their top bar draws Windows 11-style minimize,
//! maximize/restore and close buttons flush at the top-right corner, the
//! empty bar space drags the window, a double click there maximizes or
//! restores it, and the window resizes from every edge and corner. On macOS
//! the native frame and its traffic lights stay: the title hides, the title
//! bar turns transparent and the content view fills the window, so the
//! traffic lights sit inside the app's top bar and the bar keeps the space
//! they need at its left.
//!
//! For the main window the setting applies after restarting the app (its
//! native viewport is already open). Sub-windows are created when opened and
//! pick up the live setting on open.
//!
//! On the main window, the close button runs the very same close handling as
//! the system close button: it raises [`super::AppShell::chrome_close_pressed`].
//! On sub-windows, it returns the same close signal as `close_requested()` so
//! each window runs its existing close teardown.

use eframe::egui;

use super::{theme, AppShell};

/// The top bar's own frame margin, shared by taller bars (Classic, Range HUD)
/// and their drag rect.
pub const BAR_MARGIN: egui::Margin = egui::Margin {
    left: 14,
    right: 14,
    top: 10,
    bottom: 10,
};

/// The width of the resize grab strips at the window's edges and corners, in
/// points: thin enough that the content around them stays usable, wide
/// enough to grab.
pub const EDGE: f32 = 6.0;

/// The space the native macOS traffic lights need at the left of the top
/// bar: the three buttons plus their margins, in native points — macOS
/// points are egui points here (`window_place::units_per_point`). Generous,
/// so the app's own buttons never sit under them.
pub const MACOS_TRAFFIC_LIGHTS: f32 = 78.0;

/// Standard Windows 11 title-bar height, in points.
pub const CAPTION_BAR_HEIGHT: f32 = 32.0;

/// Width of one Windows 11 caption button (Minimize / Maximize / Close).
pub const CAPTION_BUTTON_WIDTH: f32 = 46.0;

/// Total width reserved for the three flush caption buttons.
pub const CAPTION_BUTTONS_WIDTH: f32 = CAPTION_BUTTON_WIDTH * 3.0;

fn hide_title_bar_live_id() -> egui::Id {
    egui::Id::new("chrome_hide_title_bar_live")
}

fn sub_window_hide_id(viewport_id: egui::ViewportId) -> egui::Id {
    viewport_id.0.with("chrome_hide_title_bar")
}

/// The latched sub-window viewports of this frame, in latch order.
fn latched_ids_key() -> egui::Id {
    egui::Id::new("chrome_hide_latched_ids")
}

/// The sub-window viewports shown in the current frame.
fn shown_this_frame_key() -> egui::Id {
    egui::Id::new("chrome_hide_shown_ids")
}

/// Record that a sub-window's viewport was shown this frame, so the
/// end-of-frame sweep knows which latches are still alive.
pub fn mark_sub_window_shown(parent_ctx: &egui::Context, viewport_id: egui::ViewportId) {
    parent_ctx.data_mut(|d| {
        let mut shown: Vec<egui::Id> = d.get_temp(shown_this_frame_key()).unwrap_or_default();
        if !shown.contains(&viewport_id.0) {
            shown.push(viewport_id.0);
        }
        d.insert_temp(shown_this_frame_key(), shown);
    });
}

/// Forget a frame's start: the shown list is rebuilt while the frame draws.
pub fn begin_hide_title_bar_sweep(parent_ctx: &egui::Context) {
    parent_ctx.data_mut(|d| d.remove::<Vec<egui::Id>>(shown_this_frame_key()));
}

/// Clear the hide-title-bar latch of every sub-window that was not shown in
/// this frame. Every close path ends here — the window's own Close button, a
/// programmatic state close, a crashed body — so a later reopen always picks
/// up the current setting instead of a stale latch. Call once per frame,
/// after the sub-windows have drawn.
pub fn sweep_closed_sub_windows(parent_ctx: &egui::Context) {
    let shown: Vec<egui::Id> =
        parent_ctx.data(|d| d.get_temp(shown_this_frame_key()).unwrap_or_default());
    let latched: Vec<egui::Id> =
        parent_ctx.data(|d| d.get_temp(latched_ids_key()).unwrap_or_default());
    let keep: Vec<egui::Id> = latched
        .iter()
        .filter(|id| shown.contains(id))
        .cloned()
        .collect();
    parent_ctx.data_mut(|d| d.insert_temp(latched_ids_key(), keep));
    for id in &latched {
        if !shown.contains(id) {
            parent_ctx.data_mut(|d| d.remove::<bool>(sub_window_hide_id(egui::ViewportId(*id))));
        }
    }
}

/// Record the live "Hide the title bar" setting so newly opened sub-windows
/// honour it immediately.
pub fn set_hide_title_bar(ctx: &egui::Context, hide: bool) {
    ctx.data_mut(|d| d.insert_temp(hide_title_bar_live_id(), hide));
}

/// The live "Hide the title bar" setting recorded on `ctx`.
pub fn hide_title_bar_live(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(hide_title_bar_live_id()))
        .unwrap_or(false)
}

/// Latch "Hide the title bar" for a sub-window on its first frame so toggling
/// the setting applies to windows opened after the change without flipping an
/// already-open window's decorations mid-life.
pub fn sub_window_hide_title_bar(
    parent_ctx: &egui::Context,
    viewport_id: egui::ViewportId,
    first: bool,
) -> bool {
    let key = sub_window_hide_id(viewport_id);
    if first {
        let live = hide_title_bar_live(parent_ctx);
        parent_ctx.data_mut(|d| {
            d.insert_temp(key, live);
            let mut latched: Vec<egui::Id> = d.get_temp(latched_ids_key()).unwrap_or_default();
            if !latched.contains(&viewport_id.0) {
                latched.push(viewport_id.0);
            }
            d.insert_temp(latched_ids_key(), latched);
        });
        live
    } else {
        parent_ctx
            .data(|d| d.get_temp::<bool>(key))
            .unwrap_or_else(|| hide_title_bar_live(parent_ctx))
    }
}

/// Forget a closed sub-window's latched "Hide the title bar" value so its
/// next open picks up the current setting.
pub fn clear_sub_window_hide_title_bar(parent_ctx: &egui::Context, viewport_id: egui::ViewportId) {
    parent_ctx.data_mut(|d| d.remove::<bool>(sub_window_hide_id(viewport_id)));
}

/// The three caption button rects stored for tests (Minimize, Maximize, Close).
#[cfg(test)]
pub fn button_rects(ctx: &egui::Context, viewport_id: egui::ViewportId) -> Option<[egui::Rect; 3]> {
    ctx.data(|d| d.get_temp(egui::Id::new(("window_button_rects", viewport_id))))
}

/// The draggable title-bar rect stored for tests.
#[cfg(test)]
pub fn drag_rect(ctx: &egui::Context, viewport_id: egui::ViewportId) -> Option<egui::Rect> {
    ctx.data(|d| d.get_temp(egui::Id::new(("titlebar_drag_rect", viewport_id))))
}

/// Whether the app draws the window buttons itself: Windows and Linux. macOS
/// keeps its native traffic lights inside the bar.
pub fn draws_window_buttons() -> bool {
    cfg!(any(windows, target_os = "linux"))
}

/// The main window's viewport builder for the setting: off leaves it exactly
/// as it was; on, Windows and Linux lose the system decorations and macOS
/// keeps its frame but hides the title and lets the content fill the window
/// behind the transparent title bar, where the traffic lights stay.
pub fn main_viewport(
    builder: egui::ViewportBuilder,
    hide_title_bar: bool,
) -> egui::ViewportBuilder {
    if !hide_title_bar {
        return builder;
    }
    if cfg!(target_os = "macos") {
        builder
            .with_fullsize_content_view(true)
            .with_title_shown(false)
            .with_titlebar_shown(false)
    } else {
        builder.with_decorations(false)
    }
}

/// One of the eight resize zones around the window: the four edges and the
/// four corners.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Edge {
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
    NorthWest,
}

impl Edge {
    /// The eight zones, in acting order: the corners come after the edges
    /// they share a corner with, so at a corner point the corner is the zone
    /// that acts — see [`edge_resize_zones`].
    pub const ALL: [Edge; 8] = [
        Edge::North,
        Edge::South,
        Edge::East,
        Edge::West,
        Edge::NorthEast,
        Edge::NorthWest,
        Edge::SouthEast,
        Edge::SouthWest,
    ];

    /// The zone of this edge in the window's content rect: a strip of
    /// [`EDGE`] points along that edge or corner, inside the rect.
    pub fn rect(self, screen: egui::Rect) -> egui::Rect {
        let t = EDGE;
        let w = screen.width();
        let h = screen.height();
        match self {
            Edge::North => egui::Rect::from_min_size(screen.min, egui::vec2(w, t)),
            Edge::NorthEast => egui::Rect::from_min_size(
                egui::pos2(screen.max.x - t, screen.min.y),
                egui::vec2(t, t),
            ),
            Edge::East => egui::Rect::from_min_size(
                egui::pos2(screen.max.x - t, screen.min.y),
                egui::vec2(t, h),
            ),
            Edge::SouthEast => egui::Rect::from_min_size(
                egui::pos2(screen.max.x - t, screen.max.y - t),
                egui::vec2(t, t),
            ),
            Edge::South => egui::Rect::from_min_size(
                egui::pos2(screen.min.x, screen.max.y - t),
                egui::vec2(w, t),
            ),
            Edge::SouthWest => egui::Rect::from_min_size(
                egui::pos2(screen.min.x, screen.max.y - t),
                egui::vec2(t, t),
            ),
            Edge::West => egui::Rect::from_min_size(screen.min, egui::vec2(t, h)),
            Edge::NorthWest => egui::Rect::from_min_size(screen.min, egui::vec2(t, t)),
        }
    }

    /// The direction the window resizes in, for the resize command.
    pub fn resize_direction(self) -> egui::viewport::ResizeDirection {
        use egui::viewport::ResizeDirection as D;
        match self {
            Edge::North => D::North,
            Edge::NorthEast => D::NorthEast,
            Edge::East => D::East,
            Edge::SouthEast => D::SouthEast,
            Edge::South => D::South,
            Edge::SouthWest => D::SouthWest,
            Edge::West => D::West,
            Edge::NorthWest => D::NorthWest,
        }
    }

    /// The cursor the pointer shows over this edge.
    pub fn cursor(self) -> egui::CursorIcon {
        match self {
            Edge::North | Edge::South => egui::CursorIcon::ResizeVertical,
            Edge::East | Edge::West => egui::CursorIcon::ResizeHorizontal,
            Edge::NorthEast | Edge::SouthWest => egui::CursorIcon::ResizeNeSw,
            Edge::NorthWest | Edge::SouthEast => egui::CursorIcon::ResizeNwSe,
        }
    }
}

/// The top bar's drag and double-click handling, for the frameless main
/// window with [`BAR_MARGIN`] (Classic, Range HUD). Call at the very start of
/// the top bar's panel, before any of its widgets: the interact rect covers
/// the bar's full width and height (excluding the top-right caption buttons)
/// and sits behind every widget of it, so a press on empty bar space drags
/// the window while a press on a button stays the button's.
pub fn bar_interactions(app: &mut AppShell, ctx: &egui::Context, ui: &mut egui::Ui) {
    let inner = ui.max_rect();
    let bar_rect = egui::Rect::from_min_max(
        inner.min - egui::vec2(BAR_MARGIN.left as f32, BAR_MARGIN.top as f32),
        inner.max + egui::vec2(BAR_MARGIN.right as f32, BAR_MARGIN.bottom as f32),
    );
    bar_interactions_rect(app, ctx, ui, bar_rect);
}

/// The top bar's drag and double-click handling for an explicit `bar_rect`
/// (used by zero-margin 32 px bars like Cockpit and Canvas).
pub fn bar_interactions_rect(
    app: &mut AppShell,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    bar_rect: egui::Rect,
) {
    let drag_rect = egui::Rect::from_min_max(
        bar_rect.min,
        egui::pos2(
            (bar_rect.max.x - CAPTION_BUTTONS_WIDTH).max(bar_rect.min.x),
            bar_rect.max.y,
        ),
    );
    drag_region(
        ctx,
        ui,
        egui::Id::new("titlebar_drag"),
        drag_rect,
        &mut app.chrome_drag_grab,
    );
}

fn drag_region(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    id: egui::Id,
    drag_rect: egui::Rect,
    grab_slot: &mut Option<egui::Vec2>,
) {
    let vp_id = ctx.viewport_id();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(("titlebar_drag_rect", vp_id)), drag_rect));

    let resp = ui.interact(drag_rect, id, egui::Sense::click_and_drag());

    // The drag: the window follows the pointer through the window's own place
    // commands. The grab is the offset of the pointer from the window's outer
    // top left at the moment of the press — remembered on the press itself,
    // before the drag is decided, so the window moves by exactly the pointer's
    // distance from the press and never jumps; every frame after, the outer
    // top left goes back to `pointer - grab`. `ViewportCommand::StartDrag` is
    // not the primary: on Windows its system drag loop takes the mouse over
    // and never gives the button release back, so the double-click below
    // could never see its second click. It is the Wayland fallback below —
    // sent once the drag has begun, where the client cannot place its own
    // window at all and a double click never moves far enough to send it.
    let down = resp.is_pointer_button_down_on();
    if down && grab_slot.is_none() {
        *grab_slot = grab_offset(ctx);
    } else if !down {
        *grab_slot = None;
    }
    if resp.drag_started() && on_wayland() {
        *grab_slot = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if resp.dragged() {
        if let Some(grab) = *grab_slot {
            if let Some(pos) = drag_target(ctx, grab) {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
            }
        }
    }
    if resp.drag_stopped() {
        *grab_slot = None;
    }

    // A double click on the empty bar maximizes or restores, like the system
    // title bar's.
    if resp.double_clicked() {
        *grab_slot = None;
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
}

/// The offset of the pointer from the window's outer top left, in points:
/// what the drag keeps, so the window lands under the pointer again. `None`
/// while the window's place is unknown (a desktop that will not tell).
fn grab_offset(ctx: &egui::Context) -> Option<egui::Vec2> {
    let (pointer, inner, outer) = ctx.input(|i| {
        (
            i.pointer.latest_pos(),
            i.viewport().inner_rect,
            i.viewport().outer_rect,
        )
    });
    let (pointer, inner, outer) = (pointer?, inner?, outer?);
    Some(pointer.to_vec2() + inner.min.to_vec2() - outer.min.to_vec2())
}

/// Where the window's outer top left goes while dragging with `grab` held:
/// the pointer's absolute place minus the grab, in points.
fn drag_target(ctx: &egui::Context, grab: egui::Vec2) -> Option<egui::Pos2> {
    ctx.input(
        |i| match (i.pointer.latest_pos(), i.viewport().inner_rect) {
            (Some(pointer), Some(inner)) => Some(pointer + inner.min.to_vec2() - grab),
            _ => None,
        },
    )
}

/// Actions returned by [`draw_caption_buttons`].
#[derive(Debug, Clone, Copy, Default)]
struct CaptionAction {
    minimize: bool,
    toggle_maximize: bool,
    close: bool,
}

/// The three Windows 11-style caption buttons flush in the top-right corner
/// of a 32 px zero-margin bar (Cockpit, Canvas).
pub fn window_buttons(app: &mut AppShell, ctx: &egui::Context, ui: &mut egui::Ui) {
    let top_right = egui::pos2(ctx.screen_rect().max.x, ctx.screen_rect().min.y);
    let action = draw_caption_buttons(ctx, ui, top_right);
    apply_main_caption_action(app, ctx, action);
}

/// The three Windows 11-style caption buttons rendered flush in the
/// top-right corner of the window, independent of any panel margin or
/// horizontal scroll (Classic, Range HUD).
pub fn caption_buttons_area(app: &mut AppShell, ctx: &egui::Context) {
    let screen = ctx.screen_rect();
    let area_pos = egui::pos2(screen.max.x - CAPTION_BUTTONS_WIDTH, screen.min.y);
    let top_right = egui::pos2(screen.max.x, screen.min.y);
    let mut action = CaptionAction::default();
    egui::Area::new(egui::Id::new("window_caption_buttons"))
        .fixed_pos(area_pos)
        .default_size(egui::vec2(CAPTION_BUTTONS_WIDTH, CAPTION_BAR_HEIGHT))
        .order(egui::Order::Middle)
        .show(ctx, |ui| {
            action = draw_caption_buttons(ctx, ui, top_right);
        });
    apply_main_caption_action(app, ctx, action);
}

fn apply_main_caption_action(app: &mut AppShell, ctx: &egui::Context, action: CaptionAction) {
    if action.close {
        app.chrome_close_pressed = true;
    }
    if action.toggle_maximize {
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
    if action.minimize {
        app.minimize_main_window(ctx);
    }
}

/// Shared title bar for every sub-window when "Hide the title bar" is enabled.
/// The title as it fits `max_width`: cut at a character and closed with an
/// ellipsis, so a long title never runs into — or is sliced against — the
/// caption buttons at the bar's right.
fn title_fitting(ctx: &egui::Context, title: &str, font: egui::FontId, max_width: f32) -> String {
    let width = |text: &str| {
        ctx.fonts(|f| {
            f.layout_no_wrap(text.to_owned(), font.clone(), theme::measure_text())
                .size()
                .x
        })
    };
    if width(title) <= max_width {
        return title.to_string();
    }
    let mut cut = title.chars().count();
    loop {
        cut -= 1;
        let candidate = format!("{}…", title.chars().take(cut).collect::<String>());
        if cut == 0 || width(&candidate) <= max_width {
            return candidate;
        }
    }
}

/// Returns `true` when the user clicked the Close caption button, so the
/// caller closes the viewport through its normal OS close path.
pub fn sub_window_title_bar(
    vp_ctx: &egui::Context,
    viewport_id: egui::ViewportId,
    title: &str,
) -> bool {
    let palette = theme::Palette::of(vp_ctx);
    let focused = vp_ctx.input(|i| i.viewport().focused.unwrap_or(true));
    let mut close_clicked = false;
    let bar_id = viewport_id.0.with("chrome_bar");

    egui::TopBottomPanel::top(bar_id)
        .exact_height(CAPTION_BAR_HEIGHT)
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(palette.panel)
                .inner_margin(egui::Margin::ZERO),
        )
        .show(vp_ctx, |ui| {
            let bar_rect = ui.max_rect();
            if draws_window_buttons() {
                let drag_rect = egui::Rect::from_min_max(
                    bar_rect.min,
                    egui::pos2(
                        (bar_rect.max.x - CAPTION_BUTTONS_WIDTH).max(bar_rect.min.x),
                        bar_rect.max.y,
                    ),
                );
                let grab_key = viewport_id.0.with("chrome_drag_grab");
                let mut grab = vp_ctx
                    .data(|d| d.get_temp::<Option<egui::Vec2>>(grab_key))
                    .flatten();
                drag_region(
                    vp_ctx,
                    ui,
                    viewport_id.0.with("titlebar_drag"),
                    drag_rect,
                    &mut grab,
                );
                vp_ctx.data_mut(|d| {
                    if let Some(g) = grab {
                        d.insert_temp(grab_key, Some(g));
                    } else {
                        d.remove::<Option<egui::Vec2>>(grab_key);
                    }
                });

                // Title text on the left (small / weak, dimmed when unfocused).
                let title_color = if focused {
                    palette.muted
                } else {
                    theme::mix(palette.panel, palette.muted, 0.7)
                };
                let title_rect = egui::Rect::from_min_max(
                    egui::pos2(bar_rect.min.x + 12.0, bar_rect.min.y),
                    egui::pos2(drag_rect.max.x - 8.0, bar_rect.max.y),
                );
                if title_rect.is_positive() {
                    let clipped = ui.painter().with_clip_rect(title_rect);
                    let font = egui::FontId::proportional(12.0);
                    let shown = title_fitting(vp_ctx, title, font.clone(), title_rect.width());
                    clipped.text(
                        egui::pos2(title_rect.min.x, title_rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        &shown,
                        font,
                        title_color,
                    );
                }

                // Flush top-right caption buttons.
                let top_right = egui::pos2(bar_rect.max.x, bar_rect.min.y);
                let action = draw_caption_buttons(vp_ctx, ui, top_right);
                if action.close {
                    close_clicked = true;
                }
                if action.toggle_maximize {
                    let maximized = vp_ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                    vp_ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                }
                if action.minimize {
                    vp_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            } else {
                // macOS: keep native traffic lights at left, show title.
                ui.horizontal_centered(|ui| {
                    ui.add_space(MACOS_TRAFFIC_LIGHTS);
                    ui.label(egui::RichText::new(title).size(12.0).color(palette.muted));
                });
            }

            // Subtle bottom hairline under the title bar.
            ui.painter().line_segment(
                [
                    egui::pos2(bar_rect.min.x, bar_rect.max.y - 0.5),
                    egui::pos2(bar_rect.max.x, bar_rect.max.y - 0.5),
                ],
                egui::Stroke::new(1.0_f32, border_color(&palette, focused)),
            );
        });

    close_clicked
}

/// Draw the three flush 46×32 Windows 11 caption buttons ending at `top_right`
/// (order left→right: Minimize, Maximize/Restore, Close).
fn draw_caption_buttons(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    top_right: egui::Pos2,
) -> CaptionAction {
    let palette = theme::Palette::of(ctx);
    let (maximized, focused) = ctx.input(|i| {
        let v = i.viewport();
        (v.maximized.unwrap_or(false), v.focused.unwrap_or(true))
    });

    let close_rect = egui::Rect::from_min_size(
        egui::pos2(top_right.x - CAPTION_BUTTON_WIDTH, top_right.y),
        egui::vec2(CAPTION_BUTTON_WIDTH, CAPTION_BAR_HEIGHT),
    );
    let max_rect = egui::Rect::from_min_size(
        egui::pos2(close_rect.min.x - CAPTION_BUTTON_WIDTH, top_right.y),
        egui::vec2(CAPTION_BUTTON_WIDTH, CAPTION_BAR_HEIGHT),
    );
    let min_rect = egui::Rect::from_min_size(
        egui::pos2(max_rect.min.x - CAPTION_BUTTON_WIDTH, top_right.y),
        egui::vec2(CAPTION_BUTTON_WIDTH, CAPTION_BAR_HEIGHT),
    );
    let rects = [min_rect, max_rect, close_rect];

    let vp_id = ctx.viewport_id();
    let min_resp = ui.interact(
        min_rect,
        egui::Id::new(("titlebar_minimize", vp_id)),
        egui::Sense::click(),
    );
    let max_resp = ui.interact(
        max_rect,
        egui::Id::new(("titlebar_maximize", vp_id)),
        egui::Sense::click(),
    );
    let close_resp = ui.interact(
        close_rect,
        egui::Id::new(("titlebar_close", vp_id)),
        egui::Sense::click(),
    );

    let max_label = if maximized { "Restore" } else { "Maximize" };
    let min_action = min_resp.clone().on_hover_text("Minimize").clicked();
    let max_action = max_resp.clone().on_hover_text(max_label).clicked();
    let close_action = close_resp.clone().on_hover_text("Close").clicked();

    let glyph_rest = if focused { palette.text } else { palette.muted };
    let painter = ui.painter();

    let paint_btn =
        |rect: egui::Rect, resp: &egui::Response, is_close: bool, icon: WindowButtonIcon| {
            let hovered = resp.hovered();
            let pressed = resp.is_pointer_button_down_on();
            let fill = if is_close {
                if pressed {
                    Some(palette.caption_close_pressed)
                } else if hovered {
                    Some(palette.caption_close_hover)
                } else {
                    None
                }
            } else if pressed {
                Some(palette.caption_pressed)
            } else if hovered {
                Some(palette.caption_hover)
            } else {
                None
            };
            if let Some(fill) = fill {
                painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
            }
            let icon_color = if is_close && (hovered || pressed) {
                palette.on_caption_close
            } else {
                glyph_rest
            };
            if palette.high_contrast && (hovered || pressed) {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(
                        1.0_f32,
                        if is_close {
                            palette.on_caption_close
                        } else {
                            palette.border
                        },
                    ),
                    egui::StrokeKind::Inside,
                );
            }
            draw_window_button_icon(painter, rect, icon_color, icon);
        };

    paint_btn(min_rect, &min_resp, false, WindowButtonIcon::Minimize);
    paint_btn(
        max_rect,
        &max_resp,
        false,
        if maximized {
            WindowButtonIcon::Restore
        } else {
            WindowButtonIcon::Maximize
        },
    );
    paint_btn(close_rect, &close_resp, true, WindowButtonIcon::Close);

    // Where they were drawn, for the tests to click.
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::new(("window_button_rects", vp_id)), rects);
        if vp_id == egui::ViewportId::ROOT {
            d.insert_temp(egui::Id::new("window_button_rects"), rects);
        }
    });

    CaptionAction {
        minimize: min_action,
        toggle_maximize: max_action,
        close: close_action,
    }
}

/// The glyph of one of the three window buttons, centred in `rect`: Windows 11
/// thin 10×10 px, 1 px pixel-aligned strokes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowButtonIcon {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn snap_half(v: f32) -> f32 {
    v.floor() + 0.5
}

pub fn draw_window_button_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    color: egui::Color32,
    icon: WindowButtonIcon,
) {
    let c = rect.center();
    let stroke = egui::Stroke::new(1.0_f32, color);
    let half = 5.0_f32;
    match icon {
        WindowButtonIcon::Minimize => {
            let y = snap_half(c.y);
            painter.line_segment(
                [
                    egui::pos2((c.x - half).round(), y),
                    egui::pos2((c.x + half).round(), y),
                ],
                stroke,
            );
        }
        WindowButtonIcon::Maximize => {
            let min = egui::pos2(snap_half(c.x - half), snap_half(c.y - half));
            let max = egui::pos2(snap_half(c.x + half), snap_half(c.y + half));
            painter.rect_stroke(
                egui::Rect::from_min_max(min, max),
                egui::CornerRadius::ZERO,
                stroke,
                egui::StrokeKind::Middle,
            );
        }
        WindowButtonIcon::Restore => {
            // Front square (8×8, lower-left) and back square's visible top/right L (upper-right).
            let fx0 = snap_half(c.x - half);
            let fy0 = snap_half(c.y - half + 2.0);
            let fx1 = snap_half(c.x + half - 2.0);
            let fy1 = snap_half(c.y + half);
            painter.rect_stroke(
                egui::Rect::from_min_max(egui::pos2(fx0, fy0), egui::pos2(fx1, fy1)),
                egui::CornerRadius::ZERO,
                stroke,
                egui::StrokeKind::Middle,
            );
            let bx0 = fx0 + 2.0;
            let by0 = fy0 - 2.0;
            let bx1 = fx1 + 2.0;
            let by1 = fy1 - 2.0;
            painter.line_segment([egui::pos2(bx0, by0), egui::pos2(bx0, fy0)], stroke);
            painter.line_segment([egui::pos2(bx0, by0), egui::pos2(bx1, by0)], stroke);
            painter.line_segment([egui::pos2(bx1, by0), egui::pos2(bx1, by1)], stroke);
            painter.line_segment([egui::pos2(fx1, by1), egui::pos2(bx1, by1)], stroke);
        }
        WindowButtonIcon::Close => {
            let x0 = snap_half(c.x - half);
            let y0 = snap_half(c.y - half);
            let x1 = snap_half(c.x + half);
            let y1 = snap_half(c.y + half);
            painter.line_segment([egui::pos2(x0, y0), egui::pos2(x1, y1)], stroke);
            painter.line_segment([egui::pos2(x0, y1), egui::pos2(x1, y0)], stroke);
        }
    }
}

/// True on a Wayland session. There the compositor, not the client, places
/// and resizes toplevel windows: winit no-ops `set_outer_position` and moves
/// and resizes interactively instead (`xdg_toplevel._move` / `.resize`).
///
/// The unit tests always take the manual path on every machine — the
/// interactive move needs a real compositor and is checked in a session.
#[cfg(all(target_os = "linux", not(test)))]
fn on_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

#[cfg(any(not(target_os = "linux"), test))]
fn on_wayland() -> bool {
    false
}

/// The resize zones at the window's edges and corners, for the frameless main
/// window. Call at the end of the update, over everything: they are the front
/// layer, so a press at the very edge resizes the window instead of reaching
/// the content under it, and the pointer shows the resize cursor over them.
///
/// Each edge strip is an area of its own, sized to the strip from the first
/// frame (`default_size`): an area that has to measure its content first
/// starts at the style's default area size, and the screen clamp would move
/// it away from the edge it belongs to — its click-catching background over
/// the content. The corners need no areas of their own: the edge strips
/// cover them geometrically, and their background takes the press there.
///
/// The cursor and the resize direction come from the pointer's place, not
/// from the widgets under it: a press moves an area's layer to the top for
/// good, so layer stacking alone would let the edge a corner was pressed
/// after beat the corner itself. [`Edge::ALL`] lists the corners last: the
/// last zone that contains the pointer is the one that acts.
pub fn edge_resize_zones(ctx: &egui::Context) {
    let (maximized, fullscreen) = ctx.input(|i| {
        let vp = i.viewport();
        (vp.maximized == Some(true), vp.fullscreen == Some(true))
    });
    if maximized || fullscreen {
        return;
    }
    let screen = ctx.screen_rect();
    let vp_id = ctx.viewport_id();
    for edge in [Edge::North, Edge::South, Edge::East, Edge::West] {
        let rect = edge.rect(screen);
        egui::Area::new(egui::Id::new(("titlebar_resize", vp_id, edge)))
            .fixed_pos(rect.min)
            .default_size(rect.size())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                // Drag sense so the strip's own widgets stay above the
                // content's while the pointer is over it. The resize itself
                // is decided below, from the pointer's place.
                ui.push_id(edge, |ui| ui.allocate_rect(rect, egui::Sense::drag()));
            });
    }

    let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) else {
        return;
    };
    let mut over: Option<Edge> = None;
    for edge in Edge::ALL {
        if edge.rect(screen).contains(pos) {
            over = Some(edge);
        }
    }
    if let Some(edge) = over {
        ctx.set_cursor_icon(edge.cursor());
        // The press frame is the resize frame: the system takes the mouse
        // from here (a modal resize loop on Windows and X11), so the drag
        // never has to be followed.
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(edge.resize_direction()));
        }
    }
}

/// Whether the frameless window wears its 1 px outer border: with the title
/// bar hidden, and not while the window fills the screen (maximized or
/// fullscreen), where an edge line would only eat a pixel of content.
pub fn border_wanted(hide_title_bar: bool, maximized: bool, fullscreen: bool) -> bool {
    hide_title_bar && !maximized && !fullscreen
}

/// The border's colour: an opaque, subtle hairline (a little lighter than the
/// toolbar on dark themes, a little darker than the surface on light ones),
/// stronger while the window has focus. Opaque colours avoid the gamma-blend
/// brightening of translucent strokes, so all four edges look the same. No
/// panel frame draws its own outer stroke, so nothing doubles it up.
pub fn border_color(palette: &theme::Palette, focused: bool) -> egui::Color32 {
    // The toolbar colour moved toward the theme's own border colour: lighter
    // than the bar on dark themes, darker on light ones, and whatever the
    // contrast level makes the border (pure black/white at High, where the
    // focused edge is the full border colour).
    let strength = match (palette.high_contrast, focused) {
        (true, true) => 1.0,
        (true, false) => 0.6,
        (false, true) => 0.55,
        (false, false) => 0.3,
    };
    theme::mix(palette.panel, palette.border, strength)
}

/// A crisp 1 px stroke just inside the frameless main window's edge, so the
/// window reads as a window on any background. Call beside
/// [`edge_resize_zones`]; draws nothing while maximized or fullscreen.
pub fn draw_window_border(ctx: &egui::Context) {
    let (maximized, fullscreen, focused) = ctx.input(|i| {
        let v = i.viewport();
        (
            v.maximized.unwrap_or(false),
            v.fullscreen.unwrap_or(false),
            v.focused.unwrap_or(true),
        )
    });
    if !border_wanted(true, maximized, fullscreen) {
        return;
    }
    let palette = theme::Palette::of(ctx);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("window_border"),
    ));
    painter.rect_stroke(
        ctx.screen_rect(),
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0_f32, border_color(&palette, focused)),
        egui::StrokeKind::Inside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The border shapes a frame draws, given the viewport flags.
    fn border_shapes(maximized: bool, fullscreen: bool) -> Vec<egui::epaint::RectShape> {
        let ctx = egui::Context::default();
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let info = egui::ViewportInfo {
            maximized: Some(maximized),
            fullscreen: Some(fullscreen),
            ..Default::default()
        };
        raw.viewports.insert(egui::ViewportId::ROOT, info);
        let out = ctx.run(raw, draw_window_border);
        out.shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::epaint::Shape::Rect(r) => Some(r),
                _ => None,
            })
            .collect()
    }

    /// A title too long for the bar is cut at a character and closed with an
    /// ellipsis, so it never runs into — or is sliced against — the caption
    /// buttons; a title that fits stays untouched.
    #[test]
    fn the_bar_title_gets_an_ellipsis_instead_of_reaching_the_buttons() {
        let ctx = egui::Context::default();
        let mut short_fits = false;
        let mut room = String::new();
        let mut wide = 0.0f32;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let font = egui::FontId::proportional(12.0);
            let short = "MLM2PRO — Last Shot";
            let long = "MLM2PRO — Last Shot · shot-20261222-221301-1";
            short_fits = title_fitting(ctx, short, font.clone(), 1000.0) == short;
            room = title_fitting(ctx, long, font.clone(), 120.0);
            wide = ctx.fonts(|f| {
                f.layout_no_wrap(room.clone(), font.clone(), egui::Color32::WHITE)
                    .size()
                    .x
            });
        });
        assert!(short_fits, "a title that fits stays untouched");
        assert!(room.ends_with('…'), "{room}");
        assert!(room.chars().count() < long_chars(), "{room}");
        assert!(wide <= 120.0, "{room} is {wide} wide");
    }

    fn long_chars() -> usize {
        "MLM2PRO — Last Shot · shot-20261222-221301-1"
            .chars()
            .count()
    }

    /// The 1 px inside stroke draws around the window when the title bar is
    /// hidden and the window is neither maximized nor fullscreen, and is
    /// skipped in both of those.
    #[test]
    fn the_window_border_draws_unless_maximized_or_fullscreen() {
        assert!(border_wanted(true, false, false));
        assert!(
            !border_wanted(false, false, false),
            "needs the hidden title bar"
        );
        assert!(!border_wanted(true, true, false), "maximized skips it");
        assert!(!border_wanted(true, false, true), "fullscreen skips it");

        let drawn = border_shapes(false, false);
        assert_eq!(drawn.len(), 1, "one border rect when normal");
        assert_eq!(drawn[0].stroke.width, 1.0);
        assert_eq!(drawn[0].stroke_kind, egui::StrokeKind::Inside);
        assert_eq!(drawn[0].rect.max, egui::pos2(800.0, 600.0));
        assert!(
            border_shapes(true, false).is_empty(),
            "maximized draws none"
        );
        assert!(
            border_shapes(false, true).is_empty(),
            "fullscreen draws none"
        );
    }

    /// Focused is brighter than unfocused.
    #[test]
    fn the_border_is_brighter_when_focused() {
        let palette = theme::Palette::of(&egui::Context::default());
        let (on, off) = (border_color(&palette, true), border_color(&palette, false));
        assert_ne!(on, off);
    }

    /// The hairline is derived from the palette: it sits between the toolbar
    /// colour and the border colour for every theme variant and contrast
    /// level, and a custom palette moves it.
    #[test]
    fn the_border_follows_the_palette() {
        use crate::settings::AppTheme;
        let between = |v: u8, a: u8, b: u8| v >= a.min(b) && v <= a.max(b);
        for theme in AppTheme::ALL {
            for dark in [true, false] {
                for level in theme::ContrastLevel::ALL {
                    let p = theme::Palette::new(theme, dark, level);
                    for focused in [true, false] {
                        let c = border_color(&p, focused);
                        assert!(
                            between(c.r(), p.panel.r(), p.border.r())
                                && between(c.g(), p.panel.g(), p.border.g())
                                && between(c.b(), p.panel.b(), p.border.b()),
                            "{theme:?} dark={dark} {level:?} focused={focused}: {c:?}"
                        );
                    }
                    if level == theme::ContrastLevel::High {
                        assert_eq!(border_color(&p, true), p.border);
                    }
                }
            }
        }
        let mut custom = theme::Palette::of(&egui::Context::default());
        let before = border_color(&custom, true);
        custom.border = egui::Color32::from_rgb(200, 30, 30);
        assert_ne!(border_color(&custom, true), before);
    }

    /// Every zone is a thin strip inside the window: the edges span the whole
    /// side, the corners are squares, and none of them leaves the rect.
    #[test]
    fn the_resize_zones_are_thin_strips_at_the_edges() {
        let screen = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(800.0, 600.0));
        for edge in Edge::ALL {
            let rect = edge.rect(screen);
            assert!(
                screen.contains_rect(rect),
                "{edge:?} leaves the window: {rect:?}"
            );
            let corner = edge == Edge::NorthEast
                || edge == Edge::SouthEast
                || edge == Edge::SouthWest
                || edge == Edge::NorthWest;
            if corner {
                assert!(
                    (rect.width() - EDGE).abs() < 0.01 && (rect.height() - EDGE).abs() < 0.01,
                    "{edge:?} is not a corner square: {rect:?}"
                );
            } else {
                let along = if edge == Edge::North || edge == Edge::South {
                    rect.width()
                } else {
                    rect.height()
                };
                let across = if edge == Edge::North || edge == Edge::South {
                    rect.height()
                } else {
                    rect.width()
                };
                assert!(
                    (along
                        - (if edge == Edge::North || edge == Edge::South {
                            screen.width()
                        } else {
                            screen.height()
                        }))
                    .abs()
                        < 0.01,
                    "{edge:?} does not span its side: {rect:?}"
                );
                assert!(
                    (across - EDGE).abs() < 0.01,
                    "{edge:?} is not {EDGE} points thick: {rect:?}"
                );
            }
        }
        // The corners sit at the corners they are named after.
        assert_eq!(Edge::NorthWest.rect(screen).min, egui::pos2(100.0, 50.0));
        assert_eq!(Edge::SouthEast.rect(screen).max, egui::pos2(900.0, 650.0));
    }

    /// The eight zones carry their cursors and resize directions: the edges
    /// share four cursor shapes, and every edge resizes its own way.
    #[test]
    fn the_edges_have_their_cursors_and_directions() {
        let mut cursors: Vec<_> = Edge::ALL
            .iter()
            .map(|e| format!("{:?}", e.cursor()))
            .collect();
        cursors.sort();
        cursors.dedup();
        assert_eq!(cursors.len(), 4, "the edges share four cursor shapes");
        for (i, a) in Edge::ALL.iter().enumerate() {
            for b in &Edge::ALL[i + 1..] {
                assert_ne!(
                    a.resize_direction(),
                    b.resize_direction(),
                    "{a:?} and {b:?} resize the same way"
                );
            }
        }
    }

    /// Off leaves the builder exactly as it was; on, the platforms that draw
    /// their own buttons lose the decorations.
    #[test]
    fn the_main_viewport_follows_the_setting() {
        let off = main_viewport(egui::ViewportBuilder::default(), false);
        assert_eq!(off.decorations, None, "off keeps today's window");

        let on = main_viewport(egui::ViewportBuilder::default(), true);
        if cfg!(target_os = "macos") {
            // macOS keeps its frame and its traffic lights; the title hides
            // and the content fills the window behind them.
            assert_eq!(on.decorations, None);
            assert_eq!(on.fullsize_content_view, Some(true));
            assert_eq!(on.title_shown, Some(false));
            assert_eq!(on.titlebar_shown, Some(false));
        } else {
            assert_eq!(on.decorations, Some(false));
            assert!(draws_window_buttons());
        }
    }

    /// The bar's drag rect is the whole bar, its frame margin included.
    #[test]
    fn the_drag_rect_covers_the_margins() {
        let content = egui::Rect::from_min_size(egui::pos2(14.0, 10.0), egui::vec2(932.0, 34.0));
        let bar = egui::Rect::from_min_max(
            content.min - egui::vec2(BAR_MARGIN.left as f32, BAR_MARGIN.top as f32),
            content.max + egui::vec2(BAR_MARGIN.right as f32, BAR_MARGIN.bottom as f32),
        );
        assert_eq!(bar.min, egui::pos2(0.0, 0.0));
        assert_eq!(bar.max, egui::pos2(960.0, 54.0));
    }

    /// Caption button palette tokens are defined across every built-in theme,
    /// dark/light mode, and contrast level, with readable close-hover glyphs.
    #[test]
    fn caption_tokens_follow_every_theme_and_contrast_level() {
        use crate::settings::AppTheme;
        for theme in AppTheme::ALL {
            if !theme.is_builtin() {
                continue;
            }
            for dark in [true, false] {
                for level in theme::ContrastLevel::ALL {
                    let p = theme::Palette::new(theme, dark, level);
                    assert_ne!(
                        p.caption_hover, p.panel,
                        "{theme:?} dark={dark} {level:?}: hover must differ from panel"
                    );
                    assert_ne!(
                        p.caption_pressed, p.panel,
                        "{theme:?} dark={dark} {level:?}: pressed must differ from panel"
                    );
                    assert_ne!(
                        p.caption_close_hover, p.caption_close_pressed,
                        "{theme:?} dark={dark} {level:?}: close pressed must differ from hover"
                    );
                    let close_contrast = theme::contrast(p.caption_close_hover, p.on_caption_close);
                    assert!(
                        close_contrast >= 4.5,
                        "{theme:?} dark={dark} {level:?}: close glyph contrast {close_contrast:.2}"
                    );
                }
            }
        }
    }

    /// Windows 11 caption button glyphs use crisp 1 px strokes.
    #[test]
    fn caption_icons_use_one_pixel_strokes() {
        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(CAPTION_BUTTON_WIDTH, CAPTION_BAR_HEIGHT),
        );
        for icon in [
            WindowButtonIcon::Minimize,
            WindowButtonIcon::Maximize,
            WindowButtonIcon::Restore,
            WindowButtonIcon::Close,
        ] {
            let out = ctx.run(
                egui::RawInput {
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ctx| {
                    let painter = ctx.layer_painter(egui::LayerId::new(
                        egui::Order::Foreground,
                        egui::Id::new("icon_test"),
                    ));
                    draw_window_button_icon(&painter, rect, theme::Palette::of(ctx).text, icon);
                },
            );
            assert!(!out.shapes.is_empty(), "{icon:?} drew nothing");
            for s in out.shapes {
                match s.shape {
                    egui::epaint::Shape::LineSegment { stroke, .. } => {
                        assert_eq!(stroke.width, 1.0, "{icon:?} stroke width");
                    }
                    egui::epaint::Shape::Rect(r) => {
                        assert_eq!(r.stroke.width, 1.0, "{icon:?} stroke width");
                    }
                    _ => {}
                }
            }
        }
    }
}
