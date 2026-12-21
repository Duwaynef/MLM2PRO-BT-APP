//! The main window's own title bar — the Settings "Hide the title bar"
//! switch.
//!
//! With the setting on, the main window is opened without the system
//! decorations on Windows and Linux: its top bar draws the minimize,
//! maximize/restore and close buttons at the right end, the empty bar space
//! drags the window, a double click there maximizes or restores it, and the
//! window resizes from every edge and corner. On macOS the native frame and
//! its traffic lights stay: the title hides, the title bar turns transparent
//! and the content view fills the window, so the traffic lights sit inside
//! the app's top bar and the bar keeps the space they need at its left.
//!
//! Only the main window is affected — every other window keeps its title bar.
//! The setting applies after restarting the app: the window is already open
//! with the chrome it was opened with, so the shell remembers the value it
//! started with and a change waits for the next start.
//!
//! The close button runs the very same close handling as the system close
//! button: it raises the flag [`super::AppShell::chrome_close_pressed`], and
//! the shell's update treats it exactly like a close request from the window
//! manager — the unsaved-text question first, the close after.

use eframe::egui;

use super::{theme, AppShell};

/// The top bar's own frame margin, shared by the bar and the drag rect: the
/// drag rect is the whole bar, margins included.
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

/// The width of one of the three window buttons; the gap between them is the
/// bar's own item spacing.
pub const BUTTON_SIZE: f32 = 28.0;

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
            Edge::NorthEast => egui::Rect::from_min_size(egui::pos2(screen.max.x - t, screen.min.y), egui::vec2(t, t)),
            Edge::East => egui::Rect::from_min_size(egui::pos2(screen.max.x - t, screen.min.y), egui::vec2(t, h)),
            Edge::SouthEast => egui::Rect::from_min_size(egui::pos2(screen.max.x - t, screen.max.y - t), egui::vec2(t, t)),
            Edge::South => egui::Rect::from_min_size(egui::pos2(screen.min.x, screen.max.y - t), egui::vec2(w, t)),
            Edge::SouthWest => egui::Rect::from_min_size(egui::pos2(screen.min.x, screen.max.y - t), egui::vec2(t, t)),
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
/// window. Call at the very start of the top bar's panel, before any of its
/// widgets: the interact rect covers the whole bar — margins included — and
/// sits behind every widget of it, so a press on empty bar space drags the
/// window while a press on a button stays the button's.
pub fn bar_interactions(app: &mut AppShell, ctx: &egui::Context, ui: &mut egui::Ui) {
    let content = ui.min_rect();
    let bar_rect = egui::Rect::from_min_max(
        content.min - egui::vec2(BAR_MARGIN.left as f32, BAR_MARGIN.top as f32),
        content.max + egui::vec2(BAR_MARGIN.right as f32, BAR_MARGIN.bottom as f32),
    );
    let resp = ui.interact(
        bar_rect,
        egui::Id::new("titlebar_drag"),
        egui::Sense::click_and_drag(),
    );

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
    // (And the commands are sent outside every `data` closure: the context
    // lock is one and the same, and holding it across a command deadlocks
    // the thread.)
    let down = resp.is_pointer_button_down_on();
    if down && app.chrome_drag_grab.is_none() {
        app.chrome_drag_grab = grab_offset(ctx);
    } else if !down {
        // The button is up: the next press grabs anew.
        app.chrome_drag_grab = None;
    }
    if resp.drag_started() && on_wayland() {
        // Wayland: the client cannot place its own toplevel — winit no-ops
        // `set_outer_position` there ("Not possible on Wayland") — so the
        // compositor moves it instead: the interactive move starts once the
        // drag has begun. A double click never moves, so this never sees the
        // clicks of one, and the grab goes: the window's place is no longer
        // ours to command.
        app.chrome_drag_grab = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if resp.dragged() {
        if let Some(grab) = app.chrome_drag_grab {
            if let Some(pos) = drag_target(ctx, grab) {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
            }
        }
    }
    if resp.drag_stopped() {
        app.chrome_drag_grab = None;
    }

    // A double click on the empty bar maximizes or restores, like the system
    // title bar's.
    if resp.double_clicked() {
        app.chrome_drag_grab = None;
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
    ctx.input(|i| match (i.pointer.latest_pos(), i.viewport().inner_rect) {
        (Some(pointer), Some(inner)) => Some(pointer + inner.min.to_vec2() - grab),
        _ => None,
    })
}

/// The three window buttons at the right end of the top bar. Call inside the
/// toolbar's right-aligned group, before its other buttons: added first in
/// the right-to-left group they sit at the very right, and the group's
/// measured width — which the chips size themselves against — includes them,
/// so the chips keep their own space.
pub fn window_buttons(app: &mut AppShell, ctx: &egui::Context, ui: &mut egui::Ui) {
    // Added rightmost first: close, maximize, minimize — the bar reads
    // minimize, maximize, close from left to right, like the system's.
    let close = button(ui, "titlebar_close");
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    let max_label = if maximized { "Restore" } else { "Maximize" };
    let max = button(ui, "titlebar_maximize");
    let min = button(ui, "titlebar_minimize");
    let rects = [min.rect, max.rect, close.rect];

    if close.on_hover_text("Close").clicked() {
        // The system close button's own path: the shell's update asks about
        // unsaved text and closes when there is none, exactly as it does for
        // a close request from the window manager.
        app.chrome_close_pressed = true;
    }
    if max.on_hover_text(max_label).clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
    if min.on_hover_text("Minimize").clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }

    let color = ctx.style().visuals.strong_text_color();
    let painter = ui.painter();
    draw_window_button_icon(painter, rects[0], color, WindowButtonIcon::Minimize);
    draw_window_button_icon(
        painter,
        rects[1],
        color,
        if maximized {
            WindowButtonIcon::Restore
        } else {
            WindowButtonIcon::Maximize
        },
    );
    draw_window_button_icon(painter, rects[2], color, WindowButtonIcon::Close);

    // Where they were drawn, for the tests to click.
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("window_button_rects"), rects));
}

fn button(ui: &mut egui::Ui, id: &str) -> egui::Response {
    ui.push_id(egui::Id::new(id), |ui| {
        ui.add(
            theme::toolbar_button("", None).min_size(egui::vec2(BUTTON_SIZE, theme::TOOLBAR_HEIGHT)),
        )
    })
    .inner
}

/// The glyph of one of the three window buttons, centred in `rect`: the same
/// drawing style as [`theme::draw_power_icon`] — the egui font has no glyphs
/// for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowButtonIcon {
    Minimize,
    Maximize,
    Restore,
    Close,
}

pub fn draw_window_button_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    color: egui::Color32,
    icon: WindowButtonIcon,
) {
    let c = rect.center();
    let stroke = egui::Stroke::new(1.8_f32, color);
    match icon {
        WindowButtonIcon::Minimize => {
            // A low horizontal bar, like the system's.
            let w = rect.height() * 0.30;
            let y = c.y + rect.height() * 0.16;
            painter.line_segment([egui::pos2(c.x - w, y), egui::pos2(c.x + w, y)], stroke);
        }
        WindowButtonIcon::Maximize => {
            // A square outline.
            let s = rect.height() * 0.28;
            painter.rect_stroke(
                egui::Rect::from_center_size(c, egui::vec2(s * 2.0, s * 2.0)),
                egui::CornerRadius::same(1),
                stroke,
                egui::StrokeKind::Middle,
            );
        }
        WindowButtonIcon::Restore => {
            // Two offset square outlines: the window behind, the one in front.
            let s = rect.height() * 0.21;
            painter.rect_stroke(
                egui::Rect::from_center_size(
                    c + egui::vec2(-s * 0.5, s * 0.5),
                    egui::vec2(s * 1.8, s * 1.8),
                ),
                egui::CornerRadius::same(1),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.rect_stroke(
                egui::Rect::from_center_size(
                    c + egui::vec2(s * 0.5, -s * 0.5),
                    egui::vec2(s * 1.8, s * 1.8),
                ),
                egui::CornerRadius::same(1),
                stroke,
                egui::StrokeKind::Middle,
            );
        }
        WindowButtonIcon::Close => {
            // An X.
            let s = rect.height() * 0.16;
            painter.line_segment([c + egui::vec2(-s, -s), c + egui::vec2(s, s)], stroke);
            painter.line_segment([c + egui::vec2(-s, s), c + egui::vec2(s, -s)], stroke);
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
    let screen = ctx.screen_rect();
    for edge in [Edge::North, Edge::South, Edge::East, Edge::West] {
        let rect = edge.rect(screen);
        egui::Area::new(egui::Id::new(("titlebar_resize", edge)))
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
        if ctx.input(|i| i.pointer.any_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(
                edge.resize_direction(),
            ));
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

    /// The 1 px inside stroke draws around the window when the title bar is
    /// hidden and the window is neither maximized nor fullscreen, and is
    /// skipped in both of those.
    #[test]
    fn the_window_border_draws_unless_maximized_or_fullscreen() {
        assert!(border_wanted(true, false, false));
        assert!(!border_wanted(false, false, false), "needs the hidden title bar");
        assert!(!border_wanted(true, true, false), "maximized skips it");
        assert!(!border_wanted(true, false, true), "fullscreen skips it");

        let drawn = border_shapes(false, false);
        assert_eq!(drawn.len(), 1, "one border rect when normal");
        assert_eq!(drawn[0].stroke.width, 1.0);
        assert_eq!(drawn[0].stroke_kind, egui::StrokeKind::Inside);
        assert_eq!(drawn[0].rect.max, egui::pos2(800.0, 600.0));
        assert!(border_shapes(true, false).is_empty(), "maximized draws none");
        assert!(border_shapes(false, true).is_empty(), "fullscreen draws none");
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
                    (along - (if edge == Edge::North || edge == Edge::South {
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
        assert_eq!(
            Edge::NorthWest.rect(screen).min,
            egui::pos2(100.0, 50.0)
        );
        assert_eq!(
            Edge::SouthEast.rect(screen).max,
            egui::pos2(900.0, 650.0)
        );
    }

    /// The eight zones carry their cursors and resize directions: the edges
    /// share four cursor shapes, and every edge resizes its own way.
    #[test]
    fn the_edges_have_their_cursors_and_directions() {
        let mut cursors: Vec<_> = Edge::ALL.iter().map(|e| format!("{:?}", e.cursor())).collect();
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
}
