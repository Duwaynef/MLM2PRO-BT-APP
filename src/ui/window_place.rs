//! Remembers where the user puts a window, and finds a place for it on the
//! monitors that are connected now.
//!
//! Positions are in desktop units: pixels, or points on macOS. Native Wayland
//! lets no app see or choose them, see [`prefer_x11`].

use eframe::egui;
use serde::{Deserialize, Deserializer, Serialize};

/// Distance from the screen edges, as a part of the screen size.
const EDGE_MARGIN: f32 = 0.05;
/// Part of a window that has to be on a monitor for its place to be used.
const MIN_VISIBLE: f32 = 0.75;
/// Assumed height of the title bar, in points.
const TITLE_BAR: f32 = 32.0;
/// The window manager gets this long to place a new window. What happens later
/// is the user's doing.
const SETTLE_SECS: f64 = 1.0;
const MAX_CORRECTIONS: u32 = 5;
/// Between two of them. A window that plays a video is drawn so often that all
/// would be over before the window manager has even shown it.
const CORRECTION_SECS: f64 = 0.15;

/// Whether it is time for correction number `done + 1`.
fn may_correct(done: u32, since_opened: f64) -> bool {
    done < MAX_CORRECTIONS && since_opened >= f64::from(done) * CORRECTION_SECS
}
/// A window that rests this long was put there.
const REST_SECS: f64 = 0.5;
const MIN_MOVE: f32 = 8.0;
const MIN_RESIZE: f32 = 3.0;

/// Where on the screen a window opens until the user moves it. Stored by name, so renaming a
/// variant breaks saved settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
    Center,
}

impl Corner {
    pub const ALL: [Self; 5] = [
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
        Self::Center,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::TopLeft => "Top Left",
            Self::TopRight => "Top Right",
            Self::BottomLeft => "Bottom Left",
            Self::BottomRight => "Bottom Right",
            Self::Center => "Center",
        }
    }

    /// Top left corner of something this large at this place in `area`.
    fn place(self, area: egui::Rect, size: egui::Vec2) -> egui::Pos2 {
        let far = area.max - size;
        match self {
            Self::TopLeft => area.min,
            Self::TopRight => egui::pos2(far.x, area.min.y),
            Self::BottomLeft => egui::pos2(area.min.x, far.y),
            Self::BottomRight => far,
            Self::Center => area.min + (far - area.min) / 2.0,
        }
    }
}

/// A name only a newer version knows gets the default instead of resetting the
/// whole settings file.
fn known_corner<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Corner, D::Error> {
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_default())
}

/// Identifies a screen across restarts.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ScreenId {
    /// The connection, such as `HDMI-A-1`. Windows can number them anew.
    pub name: String,
    /// The product; empty if unknown.
    pub model: String,
}

impl ScreenId {
    pub fn label(&self) -> &str {
        if self.model.is_empty() {
            self.name.trim_start_matches(r"\\.\")
        } else {
            &self.model
        }
    }

    /// The same product on the same connection, or else the only one of its
    /// kind, or else whatever is on that connection if products are unknown.
    fn find<'a>(&self, monitors: &'a [Monitor]) -> Option<&'a Monitor> {
        if let Some(exact) = monitors.iter().find(|m| m.id == *self) {
            return Some(exact);
        }
        if self.model.is_empty() {
            return monitors.iter().find(|m| m.id.name == self.name);
        }
        let mut same = monitors.iter().filter(|m| m.id.model == self.model);
        same.next().filter(|_| same.next().is_none())
    }
}

/// The connected screens for a settings page, looked up every few seconds.
#[derive(Default)]
pub struct ScreenList {
    monitors: Vec<Monitor>,
    read_at: Option<f64>,
}

impl ScreenList {
    pub fn refresh(&mut self, now: f64) {
        if self.read_at.is_none_or(|at| now - at > 2.0) {
            self.read_at = Some(now);
            self.monitors = monitors();
            // From left to right, as they stand.
            self.monitors
                .sort_by(|a, b| a.rect.min.x.total_cmp(&b.rect.min.x));
        }
    }

    pub fn is_connected(&self, id: &ScreenId) -> bool {
        id.find(&self.monitors).is_some()
    }

    /// Screens and how to call them.
    pub fn entries(&self) -> impl Iterator<Item = (&ScreenId, String)> {
        self.monitors.iter().map(|m| {
            let size = m.rect.size();
            let main = if m.primary { ", main" } else { "" };
            let text = format!("{} ({:.0} x {:.0}{main})", m.id.label(), size.x, size.y);
            (&m.id, text)
        })
    }
}

/// Smaller windows cannot be found or grabbed anymore. Larger ones end at the
/// edges of the screen anyway.
const MIN_SCALE: f32 = 0.2;
const MAX_SCALE: f32 = 20.0;

/// Where a window belongs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SavedPlace {
    /// `None` is the main screen, which also stands in for one that is not
    /// connected.
    pub screen: Option<ScreenId>,
    /// Corner or center of that screen. Used without a [`position`](Self::position), or
    /// if that is out of reach.
    #[serde(deserialize_with = "known_corner")]
    pub corner: Corner,
    /// Where the user moved the window: its top left corner including the title
    /// bar, in desktop units.
    pub position: Option<[f32; 2]>,
    /// Size relative to the default one, see [`scale`](Self::scale).
    pub scale: f32,
    /// Content size in points, if the user resized the window. Goes before
    /// [`scale`](Self::scale).
    pub size: Option<[f32; 2]>,
}

impl Default for SavedPlace {
    fn default() -> Self {
        Self {
            screen: None,
            corner: Corner::default(),
            position: None,
            scale: 1.0,
            size: None,
        }
    }
}

/// A scale as typed by the user, such as `1.25`, `1,25` or `1.25x`, within its
/// limits.
pub fn parse_scale(text: &str) -> Option<f32> {
    let number = text.trim().trim_end_matches(['x', 'X']).trim_end();
    let scale: f32 = number.replace(',', ".").parse().ok()?;
    (scale.is_finite() && scale > 0.0)
        .then(|| ((scale * 1000.0).round() / 1000.0).clamp(MIN_SCALE, MAX_SCALE))
}

impl SavedPlace {
    /// The scale within its limits, whatever the settings file says.
    pub fn scale(&self) -> f32 {
        if self.scale.is_finite() {
            self.scale.clamp(MIN_SCALE, MAX_SCALE)
        } else {
            1.0
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Monitor {
    id: ScreenId,
    rect: egui::Rect,
    /// `None` if the whole desktop has one scale.
    scale: Option<f32>,
    primary: bool,
}

/// One showing of a window that stays on top, from opening to closing.
pub struct PlacedWindow {
    title: &'static str,
    /// Without title bar and frame.
    borderless: bool,
    /// Whether it takes the keyboard when it opens.
    active: bool,
    /// Still to be shown, after it was told not to take the keyboard.
    hidden: bool,
    /// The setting this window follows.
    saved: SavedPlace,
    /// When to ask again to be kept on top: a request from before the window
    /// was shown is lost.
    raise_at: Option<f64>,
    /// What the window was opened with. Kept, as changing the builder of an
    /// open window moves it.
    position: Option<egui::Pos2>,
    builder_position: Option<egui::Pos2>,
    size: egui::Vec2,
    opened_at: f64,
    corrections: u32,
    /// X11 can report the corner of the content instead of the title bar's.
    /// This is the difference.
    reported_offset: egui::Vec2,
    /// Place and size the user has not changed, or that are saved.
    settled: Option<(Option<egui::Pos2>, egui::Vec2)>,
    /// The latest different ones, and since when.
    changed: Option<(Option<egui::Pos2>, egui::Vec2, f64)>,
    /// Place and size as the settings say, before [`Self::take_shape`].
    base: (Option<egui::Pos2>, egui::Vec2),
    min_size: egui::Vec2,
    /// The shape taken last.
    aspect: Option<f32>,
    /// Always on top (the default); a window that must stay below another
    /// one asks for the normal level.
    on_top: bool,
}

impl PlacedWindow {
    /// Choose whether the window stays on top of the others.
    pub fn set_on_top(&mut self, on_top: bool) {
        self.on_top = on_top;
    }

    /// Content size in points as the settings say.
    pub fn base_size(&self) -> egui::Vec2 {
        self.base.1
    }

    /// Give a borderless window the shape (width / height) of its content. It
    /// stays as large as the user chose it, in the same corner or around the
    /// same center. Nothing happens while the shape stays the same.
    pub fn take_shape(&mut self, ctx: &egui::Context, aspect: f32) {
        let usable = aspect.is_finite() && aspect > 0.0;
        if !usable || self.aspect.is_some_and(|old| (old - aspect).abs() < 0.01) {
            return;
        }
        self.aspect = Some(aspect);
        let native = ctx.native_pixels_per_point().unwrap_or(1.0);
        let zoom = ctx.zoom_factor();
        let (position, size) = reshaped(
            &monitors(),
            &self.saved,
            self.base,
            aspect,
            self.min_size,
            |m| units_per_point(zoom, m.scale.unwrap_or(native)),
        );
        self.size = size;
        self.position = position;
        self.builder_position = position.map(|p| p / units_per_point(zoom, native));
        // The window manager may need to be told again, as after opening.
        self.opened_at = ctx.input(|i| i.time);
        self.corrections = 0;
    }

    pub fn open(
        ctx: &egui::Context,
        title: &'static str,
        active: bool,
        saved: SavedPlace,
        default_size: [f32; 2],
        min_size: [f32; 2],
    ) -> Self {
        Self::open_with(ctx, title, active, saved, default_size, min_size, false)
    }

    /// A window that is nothing but its content.
    pub fn open_borderless(
        ctx: &egui::Context,
        title: &'static str,
        active: bool,
        saved: SavedPlace,
        default_size: [f32; 2],
        min_size: [f32; 2],
    ) -> Self {
        Self::open_with(ctx, title, active, saved, default_size, min_size, true)
    }

    fn open_with(
        ctx: &egui::Context,
        title: &'static str,
        active: bool,
        saved: SavedPlace,
        default_size: [f32; 2],
        min_size: [f32; 2],
        borderless: bool,
    ) -> Self {
        let native = ctx.native_pixels_per_point().unwrap_or(1.0);
        let zoom = ctx.zoom_factor();
        let title_bar = if borderless { 0.0 } else { TITLE_BAR };
        let monitors = monitors();
        let (position, size) = place(&monitors, &saved, default_size, min_size, title_bar, |m| {
            units_per_point(zoom, m.scale.unwrap_or(native))
        });
        Self {
            title,
            borderless,
            active,
            hidden: !active && uses_x11(),
            saved,
            raise_at: None,
            position,
            builder_position: position.map(|p| p / units_per_point(zoom, native)),
            size,
            opened_at: ctx.input(|i| i.time),
            corrections: 0,
            reported_offset: egui::Vec2::ZERO,
            settled: None,
            changed: None,
            base: (position, size),
            min_size: min_size.into(),
            aspect: None,
            on_top: true,
        }
    }

    /// Whether the window is where `saved` says. If not, the setting was changed
    /// elsewhere and the window has to be opened anew.
    pub fn follows(&self, saved: &SavedPlace) -> bool {
        self.saved == *saved
    }

    pub fn configure(&self, builder: egui::ViewportBuilder) -> egui::ViewportBuilder {
        let mut builder = builder
            .with_title(self.title)
            .with_inner_size(self.size)
            .with_window_level(if self.on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            })
            .with_decorations(!self.borderless)
            .with_active(self.active);
        if !self.active && uses_x11() {
            // `track` shows it.
            builder = builder.with_visible(false);
        }
        match self.builder_position {
            Some(position) => builder.with_position(position),
            None => builder,
        }
    }

    /// Call every frame from inside the window. Returns the place to save when
    /// the user has changed it.
    pub fn track(&mut self, ctx: &egui::Context) -> Option<SavedPlace> {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        let (now, info) = ctx.input(|i| (i.time, i.viewport().clone()));
        if self.hidden {
            refuse_focus(self.title);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            self.hidden = false;
            self.raise_at = Some(now + 0.2);
            self.opened_at = now;
            return None;
        }
        if self.raise_at.is_some_and(|at| now >= at) {
            self.raise_at = None;
            if self.on_top {
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
            }
        }
        if info.maximized == Some(true) || info.minimized == Some(true) {
            return None;
        }
        let units = units_per_point(
            ctx.zoom_factor(),
            info.native_pixels_per_point.unwrap_or(1.0),
        );
        let position = info.outer_rect.map(|rect| rect.min * units);
        let size = ctx.screen_rect().size();
        if now - self.opened_at < SETTLE_SECS {
            // With several scales the first position can be off.
            if let (Some(at), Some(wanted)) = (position, self.position) {
                let off = at - wanted;
                self.reported_offset = title_bar_offset(off, units);
                if (off - self.reported_offset).length() > 2.0
                    && may_correct(self.corrections, now - self.opened_at)
                {
                    self.corrections += 1;
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(wanted / units));
                }
            }
            return None;
        }
        self.observe(position.map(|p| p - self.reported_offset), size, now)
    }

    fn observe(
        &mut self,
        position: Option<egui::Pos2>,
        size: egui::Vec2,
        now: f64,
    ) -> Option<SavedPlace> {
        let same = |a: (Option<egui::Pos2>, egui::Vec2), b: (Option<egui::Pos2>, egui::Vec2)| {
            let moved = match (a.0, b.0) {
                (Some(a), Some(b)) => a.distance(b) > MIN_MOVE,
                _ => false,
            };
            !moved && (a.1 - b.1).length() <= MIN_RESIZE
        };
        let current = (position, size);
        let settled = *self.settled.get_or_insert(current);
        if same(settled, current) {
            self.changed = None;
            return None;
        }
        match self.changed {
            Some((p, s, since)) if same((p, s), current) => {
                if now - since < REST_SECS {
                    return None;
                }
                self.close()
            }
            _ => {
                self.changed = Some((position, size, now));
                None
            }
        }
    }

    /// The window closes: a change that was still waiting to be saved.
    pub fn close(&mut self) -> Option<SavedPlace> {
        let (position, size, _) = self.changed.take()?;
        let (old_position, old_size) = self.settled.replace((position, size)).unzip();
        let moved = match (old_position.flatten(), position) {
            (Some(old), Some(new)) => old.distance(new) > MIN_MOVE,
            _ => false,
        };
        let resized = old_size.is_none_or(|old| (old - size).length() > MIN_RESIZE);
        self.saved = SavedPlace {
            screen: self.saved.screen.take(),
            corner: self.saved.corner,
            // What the user left alone keeps following the settings.
            position: if moved {
                position.map(|p| [p.x.round(), p.y.round()])
            } else {
                self.saved.position
            },
            scale: self.saved.scale,
            size: if resized {
                Some([size.x.round(), size.y.round()])
            } else {
                self.saved.size
            },
        };
        Some(self.saved.clone())
    }

    /// Tests read where the window was placed and in desktop units.
    #[cfg(test)]
    pub fn shape_for_test(&self) -> (Option<egui::Pos2>, egui::Vec2) {
        (self.position, self.size)
    }
}

/// Where the user left a normal window.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct WindowGeometry {
    /// Top left corner including the title bar, in desktop units. `None` until
    /// the window was open once, or if the desktop does not tell.
    pub position: Option<[f32; 2]>,
    /// Content size in points, without the app's own zoom.
    pub size: Option<[f32; 2]>,
    /// `position` and `size` are then those it goes back to.
    pub maximized: bool,
}

impl WindowGeometry {
    fn is_like(&self, other: &Self) -> bool {
        let near = |a: Option<[f32; 2]>, b: Option<[f32; 2]>, limit: f32| match (a, b) {
            (Some(a), Some(b)) => (a[0] - b[0]).hypot(a[1] - b[1]) <= limit,
            (a, b) => a.is_none() && b.is_none(),
        };
        self.maximized == other.maximized
            && near(self.position, other.position, MIN_MOVE)
            && near(self.size, other.size, MIN_RESIZE)
    }
}

/// Opens a normal window where the user left it, and notices when that changes.
pub struct WindowMemory {
    saved: WindowGeometry,
    /// Where it opens, unless that is up to the desktop.
    position: Option<egui::Pos2>,
    builder_position: Option<egui::Pos2>,
    size: egui::Vec2,
    /// Still to be done, once it is on the right screen.
    maximize: bool,
    /// Since when the window manager has been placing it.
    settling_since: Option<f64>,
    corrections: u32,
    /// As in [`PlacedWindow`].
    reported_offset: egui::Vec2,
    /// The latest change, and since when.
    changed: Option<(WindowGeometry, f64)>,
    /// The window has no title bar of its own (the main window with the
    /// hidden title bar on): no frame above the content, and no frame to
    /// correct for while the window manager places it.
    borderless: bool,
}

impl WindowMemory {
    /// `ctx` is `None` for the first window, before there is one.
    pub fn open(
        ctx: Option<&egui::Context>,
        saved: WindowGeometry,
        default_size: [f32; 2],
        min_size: [f32; 2],
    ) -> Self {
        Self::open_with_title_bar(ctx, saved, default_size, min_size, true)
    }

    /// Like [`Self::open`], for a window without a title bar of its own: it
    /// is placed without one, and nothing is corrected for a frame that is
    /// not there.
    pub fn open_without_title_bar(
        ctx: Option<&egui::Context>,
        saved: WindowGeometry,
        default_size: [f32; 2],
        min_size: [f32; 2],
    ) -> Self {
        Self::open_with_title_bar(ctx, saved, default_size, min_size, false)
    }

    fn open_with_title_bar(
        ctx: Option<&egui::Context>,
        saved: WindowGeometry,
        default_size: [f32; 2],
        min_size: [f32; 2],
        titled: bool,
    ) -> Self {
        let native = ctx.and_then(|ctx| ctx.native_pixels_per_point());
        let native = native.unwrap_or(1.0);
        let wanted = SavedPlace {
            corner: Corner::Center,
            position: saved.position,
            size: saved.size,
            ..SavedPlace::default()
        };
        let (position, size) = place(
            &monitors(),
            &wanted,
            default_size,
            min_size,
            if titled { TITLE_BAR } else { 0.0 },
            |m| units_per_point(1.0, m.scale.unwrap_or(native)),
        );
        // Never opened before: the desktop knows best.
        let position = position.filter(|_| saved.position.is_some());
        Self {
            position,
            builder_position: position.map(|p| p / units_per_point(1.0, native)),
            size,
            maximize: saved.maximized,
            saved,
            settling_since: None,
            corrections: 0,
            reported_offset: egui::Vec2::ZERO,
            changed: None,
            borderless: !titled,
        }
    }

    /// `zoom` is that of the app when the window is created.
    pub fn configure(&self, builder: egui::ViewportBuilder, zoom: f32) -> egui::ViewportBuilder {
        let builder = builder.with_inner_size(self.size / zoom);
        match self.builder_position {
            Some(position) => builder.with_position(position / zoom),
            None => builder,
        }
    }

    /// Call every frame from inside the window. Returns what to save when the
    /// user has changed it.
    pub fn track(&mut self, ctx: &egui::Context) -> Option<WindowGeometry> {
        let (now, info) = ctx.input(|i| (i.time, i.viewport().clone()));
        if info.minimized == Some(true) || info.fullscreen == Some(true) {
            return None;
        }
        let zoom = ctx.zoom_factor();
        let units = units_per_point(zoom, info.native_pixels_per_point.unwrap_or(1.0));
        let outer = info.outer_rect.map(|rect| rect * units);
        let maximized = info.maximized == Some(true);
        let since = *self.settling_since.get_or_insert(now);
        if now - since < SETTLE_SECS {
            if let (Some(at), Some(wanted), false) = (outer, self.position, maximized) {
                let off = at.min - wanted;
                // A window without a title bar has no frame: the corner it
                // reports is the corner that was asked for.
                self.reported_offset = if self.borderless {
                    egui::Vec2::ZERO
                } else {
                    title_bar_offset(off, units)
                };
                if (off - self.reported_offset).length() > 2.0
                    && may_correct(self.corrections, now - since)
                {
                    self.corrections += 1;
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(wanted / units));
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return None;
        }
        if std::mem::take(&mut self.maximize) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            self.settling_since = Some(now);
            return None;
        }
        let current = if maximized {
            self.maximized_on(outer)
        } else {
            let size = ctx.screen_rect().size() * zoom;
            let position = outer.map(|rect| rect.min - self.reported_offset);
            WindowGeometry {
                position: position
                    .map(|p| [p.x.round(), p.y.round()])
                    .or(self.saved.position),
                size: Some([size.x.round(), size.y.round()]),
                maximized: false,
            }
        };
        ctx.request_repaint_after(std::time::Duration::from_millis(
            if self.changed.is_some() { 250 } else { 1000 },
        ));
        let saved = self.observe(current, now);
        if info.close_requested() {
            return self.close().or(saved);
        }
        saved
    }

    /// What to remember while the window fills the screen it is on.
    fn maximized_on(&self, outer: Option<egui::Rect>) -> WindowGeometry {
        let normal = self.saved.position;
        let elsewhere = outer.filter(|screen| {
            normal.is_none_or(|[x, y]| !screen.expand(40.0).contains(egui::pos2(x, y)))
        });
        WindowGeometry {
            position: elsewhere
                .map(|screen| [screen.min.x + 60.0, screen.min.y + 60.0])
                .or(normal),
            size: self.saved.size,
            maximized: true,
        }
    }

    fn observe(&mut self, current: WindowGeometry, now: f64) -> Option<WindowGeometry> {
        if current.is_like(&self.saved) {
            self.changed = None;
            return None;
        }
        match &self.changed {
            Some((latest, since)) if latest.is_like(&current) => {
                if now - since < REST_SECS {
                    return None;
                }
                self.close()
            }
            _ => {
                self.changed = Some((current, now));
                None
            }
        }
    }

    /// The window closes: a change that was still waiting to be saved.
    pub fn close(&mut self) -> Option<WindowGeometry> {
        let (geometry, _) = self.changed.take()?;
        self.saved = geometry.clone();
        Some(geometry)
    }
}

/// `off` if it looks like the size of a window frame, otherwise zero.
fn title_bar_offset(off: egui::Vec2, units: f32) -> egui::Vec2 {
    let is_frame = cfg!(not(any(windows, target_os = "macos")))
        && (0.0..=12.0 * units).contains(&off.x)
        && (12.0 * units..=60.0 * units).contains(&off.y);
    if is_frame {
        off
    } else {
        egui::Vec2::ZERO
    }
}

fn units_per_point(zoom: f32, native: f32) -> f32 {
    if cfg!(target_os = "macos") {
        zoom
    } else {
        zoom * native
    }
}

/// Position (`None` if it is up to the desktop) and content size in points.
fn place(
    monitors: &[Monitor],
    saved: &SavedPlace,
    default_size: [f32; 2],
    min_size: [f32; 2],
    title_bar: f32,
    units: impl Fn(&Monitor) -> f32,
) -> (Option<egui::Pos2>, egui::Vec2) {
    let size = saved.size.filter(|s| s.iter().all(|v| v.is_finite()));
    let size = size.map_or(saved.scale() * egui::Vec2::from(default_size), Into::into);
    let size = size.max(min_size.into());
    let Some(primary) = monitors.iter().find(|m| m.primary).or(monitors.first()) else {
        return (None, size);
    };
    let outer = |size: egui::Vec2, monitor| (size + egui::vec2(0.0, title_bar)) * units(monitor);

    if let Some([x, y]) = saved.position {
        let corner = egui::pos2(x, y);
        let on = |point| monitors.iter().find(|m| m.rect.contains(point));
        let rect = egui::Rect::from_min_size(corner, outer(size, on(corner).unwrap_or(primary)));
        // The title bar has to be within reach, to move the window.
        let handle = rect.center_top() + egui::vec2(0.0, 10.0);
        if on(handle).is_some() && visible_part(rect, monitors) >= MIN_VISIBLE {
            return (Some(corner), size);
        }
    }
    let chosen = saved.screen.as_ref().and_then(|id| id.find(monitors));
    let screen = chosen.unwrap_or(primary);
    let margin = screen.rect.size() * EDGE_MARGIN;
    let largest = (screen.rect.size() - 2.0 * margin) / units(screen);
    let size = size.min((largest - egui::vec2(0.0, title_bar)).max(min_size.into()));
    let area = screen.rect.shrink2(margin);
    let corner = saved.corner.place(area, outer(size, screen));
    (Some(corner.max(screen.rect.min)), size)
}

/// `base` (from [`place`], without a title bar) in the shape `aspect`: the same
/// area, unless the screen or `min_size` forbids it, in the saved corner or, if
/// the user moved the window, around its center.
fn reshaped(
    monitors: &[Monitor],
    saved: &SavedPlace,
    base: (Option<egui::Pos2>, egui::Vec2),
    aspect: f32,
    min_size: egui::Vec2,
    units: impl Fn(&Monitor) -> f32,
) -> (Option<egui::Pos2>, egui::Vec2) {
    let (position, base) = base;
    let width = (base.x * base.y * aspect).sqrt();
    let size = egui::vec2(width, width / aspect);
    let size = size * (min_size.x / size.x).max(min_size.y / size.y).max(1.0);
    let Some(position) = position else {
        return (None, size);
    };
    let center = |m: &Monitor| position + base * units(m) / 2.0;
    let screen = monitors.iter().find(|m| m.rect.contains(center(m)));
    let Some(screen) = screen
        .or(monitors.iter().find(|m| m.primary))
        .or(monitors.first())
    else {
        return (None, size);
    };
    let units = units(screen);
    let area = screen.rect.shrink2(screen.rect.size() * EDGE_MARGIN);
    let largest = area.size() / units;
    let size = size * (largest.x / size.x).min(largest.y / size.y).min(1.0);
    let outer = size * units;
    let moved = saved.position == Some([position.x, position.y]);
    let corner = if moved {
        position + base * units / 2.0 - outer / 2.0
    } else {
        saved.corner.place(area, outer)
    };
    let corner = corner.min(screen.rect.max - outer).max(screen.rect.min);
    (Some(corner), size)
}

fn visible_part(rect: egui::Rect, monitors: &[Monitor]) -> f32 {
    let area = |rect: egui::Rect| rect.width().max(0.0) * rect.height().max(0.0);
    let visible: f32 = monitors
        .iter()
        .map(|m| area(m.rect.intersect(rect)))
        .sum::<f32>();
    visible / area(rect).max(1.0)
}

/// Whether the desktop lets the app choose where its windows are.
pub fn can_place_windows() -> bool {
    cfg!(any(windows, target_os = "macos")) || uses_x11()
}

/// The connected monitors; empty if they cannot be known.
#[cfg(any(windows, target_os = "macos"))]
fn monitors() -> Vec<Monitor> {
    #[cfg(test)]
    if let Some(monitors) = test_monitors() {
        return monitors;
    }
    let all = display_info::DisplayInfo::all().unwrap_or_default();
    all.into_iter()
        .map(|m| Monitor {
            id: ScreenId {
                // Made-up names contain a number that changes.
                model: Some(m.friendly_name)
                    .filter(|name| !name.starts_with("Unknown Display"))
                    .unwrap_or_default(),
                name: m.name,
            },
            rect: egui::Rect::from_min_size(
                egui::pos2(m.x as f32, m.y as f32),
                egui::vec2(m.width as f32, m.height as f32),
            ),
            scale: Some(m.scale_factor),
            primary: m.is_primary,
        })
        .collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn monitors() -> Vec<Monitor> {
    #[cfg(test)]
    if let Some(monitors) = test_monitors() {
        return monitors;
    }
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::xproto::ConnectionExt as _;

    if !uses_x11() {
        return Vec::new();
    }
    let name_of = |connection: &x11rb::rust_connection::RustConnection, atom| {
        let reply = connection.get_atom_name(atom).ok()?.reply().ok()?;
        Some(String::from_utf8_lossy(&reply.name).into_owned())
    };
    let query = || -> Option<Vec<Monitor>> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        let reply = connection.randr_get_monitors(root, true).ok()?;
        let monitors = reply.reply().ok()?.monitors;
        Some(
            monitors
                .into_iter()
                .map(|m| Monitor {
                    id: ScreenId {
                        name: name_of(&connection, m.name).unwrap_or_default(),
                        model: String::new(),
                    },
                    rect: egui::Rect::from_min_size(
                        egui::pos2(f32::from(m.x), f32::from(m.y)),
                        egui::vec2(f32::from(m.width), f32::from(m.height)),
                    ),
                    scale: None,
                    primary: m.primary,
                })
                .collect(),
        )
    };
    query().unwrap_or_default()
}

/// Set to anything to run natively on Wayland, without window placement.
#[cfg(not(any(windows, target_os = "macos")))]
const WAYLAND_OPT_OUT: &str = "MLM2PRO_WAYLAND";

/// On Wayland, whether to run through XWayland: only there can a window be
/// placed and kept above a simulator.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn prefer_x11() -> bool {
    static PREFER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PREFER
        .get_or_init(|| std::env::var_os(WAYLAND_OPT_OUT).is_none() && x11rb::connect(None).is_ok())
}

/// Tell the window manager not to activate our window with this title when it
/// appears. winit ignores `with_active(false)` on X11.
#[cfg(not(any(windows, target_os = "macos")))]
fn refuse_focus(title: &str) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};
    use x11rb::wrapper::ConnectionExt as _;

    let request = || -> Result<(), Box<dyn std::error::Error>> {
        let (connection, screen) = x11rb::connect(None)?;
        let atom = |name: &str| connection.intern_atom(false, name.as_bytes());
        let (pid, name) = (atom("_NET_WM_PID")?, atom("_NET_WM_NAME")?);
        let user_time = atom("_NET_WM_USER_TIME")?.reply()?.atom;
        let (pid, name) = (pid.reply()?.atom, name.reply()?.atom);
        let root = connection.setup().roots[screen].root;
        // A window that was never shown is still a direct child of the root.
        for window in connection.query_tree(root)?.reply()?.children {
            let property =
                |atom| connection.get_property(false, window, atom, AtomEnum::ANY, 0, 64);
            let (owner, caption) = (property(pid)?, property(name)?);
            // Windows can vanish meanwhile.
            let (Ok(owner), Ok(caption)) = (owner.reply(), caption.reply()) else {
                continue;
            };
            let ours = owner.value32().and_then(|mut v| v.next()) == Some(std::process::id());
            if ours && caption.value == title.as_bytes() {
                connection.change_property32(
                    PropMode::REPLACE,
                    window,
                    user_time,
                    AtomEnum::CARDINAL,
                    &[0],
                )?;
            }
        }
        // Waits until the server has seen it all.
        connection.sync()?;
        Ok(())
    };
    let _ = request();
}

#[cfg(any(windows, target_os = "macos"))]
fn refuse_focus(_title: &str) {}

#[cfg(any(windows, target_os = "macos"))]
fn uses_x11() -> bool {
    false
}

#[cfg(not(any(windows, target_os = "macos")))]
fn uses_x11() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    prefer_x11() || !(set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET"))
}

// Tests pin the monitors [`place`] sees on their thread; `None` lets the
// real query run again. `(x, y, width, height, primary)` per monitor.
#[cfg(test)]
type MonitorSpec = (f32, f32, f32, f32, bool);

#[cfg(test)]
thread_local! {
    static TEST_MONITORS: std::cell::RefCell<Option<Vec<Monitor>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn test_monitors() -> Option<Vec<Monitor>> {
    TEST_MONITORS.with(|pinned| pinned.borrow().clone())
}

#[cfg(test)]
pub fn set_monitors_for_test(monitors: Option<Vec<MonitorSpec>>) {
    TEST_MONITORS.with(|pinned| {
        *pinned.borrow_mut() = monitors.map(|list| {
            list.into_iter()
                .enumerate()
                .map(|(i, (x, y, w, h, primary))| Monitor {
                    id: ScreenId {
                        name: format!("test-{i}"),
                        model: String::new(),
                    },
                    rect: egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h)),
                    scale: None,
                    primary,
                })
                .collect()
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: [f32; 2] = [300.0, 350.0];
    const MIN: [f32; 2] = [220.0, 260.0];

    fn monitor(x: f32, y: f32, w: f32, h: f32, primary: bool) -> Monitor {
        Monitor {
            id: ScreenId {
                name: format!("at {x}"),
                model: String::new(),
            },
            rect: egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h)),
            scale: None,
            primary,
        }
    }

    fn saved(x: f32, y: f32) -> SavedPlace {
        SavedPlace {
            position: Some([x, y]),
            size: Some([400.0, 450.0]),
            ..SavedPlace::default()
        }
    }

    fn placed(monitors: &[Monitor], saved: SavedPlace) -> (Option<egui::Pos2>, egui::Vec2) {
        place(monitors, &saved, DEFAULT, MIN, TITLE_BAR, |_| 1.5)
    }

    fn memory(saved: WindowGeometry) -> WindowMemory {
        WindowMemory {
            maximize: saved.maximized,
            saved,
            position: None,
            builder_position: None,
            size: egui::vec2(800.0, 600.0),
            settling_since: None,
            corrections: 0,
            reported_offset: egui::Vec2::ZERO,
            changed: None,
            borderless: false,
        }
    }

    #[test]
    fn corrections_are_spread_over_the_time_to_settle() {
        // Drawn at 120 fps.
        let mut sent = Vec::new();
        for frame in 0..120 {
            let at = f64::from(frame) / 120.0;
            if may_correct(sent.len() as u32, at) {
                sent.push(at);
            }
        }
        assert_eq!(sent.len(), 5);
        assert!(sent[4] >= 0.6 && sent[4] < SETTLE_SECS, "{sent:?}");
    }

    #[test]
    fn a_window_is_remembered_where_it_rests() {
        let mut window = memory(WindowGeometry::default());
        let at = |x: f32, w: f32| WindowGeometry {
            position: Some([x, 20.0]),
            size: Some([w, 500.0]),
            maximized: false,
        };
        // Where the desktop put it is remembered, too.
        assert_eq!(window.observe(at(10.0, 800.0), 1.0), None);
        assert_eq!(window.observe(at(10.0, 800.0), 1.6), Some(at(10.0, 800.0)));
        assert_eq!(window.observe(at(12.0, 801.0), 3.0), None, "rounding");
        for step in 0..5 {
            let moving = at(100.0 + 50.0 * step as f32, 800.0);
            assert_eq!(window.observe(moving, 4.0 + 0.1 * f64::from(step)), None);
        }
        assert!(window.observe(at(300.0, 900.0), 5.0).is_none());
        assert_eq!(window.close(), Some(at(300.0, 900.0)), "closed right after");
        assert_eq!(window.close(), None);
    }

    /// Maximized, the window keeps the place it goes back to.
    #[test]
    fn maximizing_keeps_the_normal_place() {
        let normal = WindowGeometry {
            position: Some([100.0, 100.0]),
            size: Some([800.0, 600.0]),
            maximized: false,
        };
        let window = memory(normal.clone());
        let screen =
            |x: f32| egui::Rect::from_min_size(egui::pos2(x, 0.0), egui::vec2(1920.0, 1080.0));
        let maximized = window.maximized_on(Some(screen(0.0)));
        assert!(maximized.maximized);
        assert_eq!(maximized.position, normal.position);
        assert_eq!(maximized.size, normal.size);
        // Dragged to the other monitor and maximized there at once.
        let other = window.maximized_on(Some(screen(1920.0)));
        assert!(screen(1920.0).contains(other.position.unwrap().into()));
        assert_eq!(window.maximized_on(None).position, normal.position);
    }

    /// A new shape keeps the size the user chose, the corner and the screen.
    #[test]
    fn a_new_shape_keeps_size_and_corner() {
        let monitors = [
            monitor(0.0, 0.0, 1920.0, 1080.0, true),
            monitor(1920.0, 0.0, 2560.0, 1440.0, false),
        ];
        let min = egui::vec2(160.0, 90.0);
        let popup = |saved: &SavedPlace, aspect: f32| {
            let base = place(&monitors, saved, [640.0, 360.0], [160.0, 90.0], 0.0, |_| {
                1.0
            });
            let (at, size) = reshaped(&monitors, saved, base, aspect, min, |_| 1.0);
            (base, egui::Rect::from_min_size(at.unwrap(), size))
        };
        for corner in Corner::ALL {
            for scale in [0.5, 1.0, 1.5] {
                for aspect in [0.75, 1.07, 16.0 / 9.0, 3.55] {
                    let saved = SavedPlace {
                        corner,
                        scale,
                        ..SavedPlace::default()
                    };
                    let ((_, base), new) = popup(&saved, aspect);
                    let area = monitors[0].rect.shrink2(egui::vec2(96.0, 54.0));
                    let expected = corner.place(area, new.size());
                    assert!(
                        new.min.distance(expected) < 0.5,
                        "{corner:?} {scale} {aspect}"
                    );
                    assert!((new.width() / new.height() - aspect).abs() < 0.01);
                    let same = (new.area() / (base.x * base.y) - 1.0).abs() < 0.01;
                    let limited =
                        new.height() > area.height() - 1.0 || new.width() > area.width() - 1.0;
                    assert!(same || limited, "{corner:?} {scale} {aspect}: {new:?}");
                }
            }
        }
        // Moved by hand to the second screen: around the same center.
        let moved = SavedPlace {
            position: Some([2400.0, 300.0]),
            size: Some([800.0, 450.0]),
            ..SavedPlace::default()
        };
        let (_, new) = popup(&moved, 3.0);
        assert!(
            new.center().distance(egui::pos2(2800.0, 525.0)) < 0.5,
            "{new:?}"
        );
        // At the edge of a screen it stays on it.
        let edge = SavedPlace {
            position: Some([1900.0 + 20.0, 0.0]),
            size: Some([300.0, 300.0]),
            ..SavedPlace::default()
        };
        assert!(monitors[1].rect.contains_rect(popup(&edge, 3.5).1));
    }

    #[test]
    fn starts_at_the_bottom_right_of_the_primary_monitor() {
        let monitors = [
            monitor(-1920.0, 0.0, 1920.0, 1080.0, false),
            monitor(0.0, 0.0, 3840.0, 2160.0, true),
        ];
        let (position, size) = placed(&monitors, SavedPlace::default());
        assert_eq!(size, egui::Vec2::from(DEFAULT));
        // 5 % of the screen remain on the right and below.
        let expected = egui::pos2(3840.0 - 192.0 - 450.0, 2160.0 - 108.0 - 573.0);
        assert!(position.unwrap().distance(expected) < 0.01, "{position:?}");
    }

    #[test]
    fn every_corner_keeps_its_distance_from_the_edges() {
        let screen = monitor(100.0, 200.0, 2000.0, 1000.0, true);
        // 100 and 50 units of margin, 450 x 573 for the window.
        for (corner, x, y) in [
            (Corner::TopLeft, 200.0, 250.0),
            (Corner::TopRight, 1550.0, 250.0),
            (Corner::BottomLeft, 200.0, 577.0),
            (Corner::BottomRight, 1550.0, 577.0),
            (Corner::Center, 875.0, 413.5),
        ] {
            let place = SavedPlace {
                corner,
                ..SavedPlace::default()
            };
            let screens = [screen.clone()];
            let position = placed(&screens, place.clone()).0.unwrap();
            assert!(position.distance(egui::pos2(x, y)) < 0.01, "{position:?}");

            // Also where a window out of reach goes.
            let lost = SavedPlace {
                position: Some([9000.0, 0.0]),
                ..place
            };
            assert_eq!(placed(&screens, lost).0, Some(position));
        }
    }

    #[test]
    fn the_corner_is_that_of_the_chosen_screen() {
        let main = monitor(0.0, 0.0, 2000.0, 1000.0, true);
        let projector = monitor(2000.0, 0.0, 1000.0, 1000.0, false);
        let place = SavedPlace {
            screen: Some(projector.id.clone()),
            corner: Corner::TopLeft,
            ..SavedPlace::default()
        };
        let at = |screens: &[Monitor], place: &SavedPlace| placed(screens, place.clone()).0;
        let both = [main.clone(), projector];
        assert_eq!(at(&both, &place), Some(egui::pos2(2050.0, 50.0)));
        let unplugged = at(&[main], &place);
        assert_eq!(unplugged, Some(egui::pos2(100.0, 50.0)), "same corner");

        // Moved by hand, that counts.
        let moved = SavedPlace {
            position: Some([300.0, 300.0]),
            ..place
        };
        assert_eq!(at(&both, &moved), Some(egui::pos2(300.0, 300.0)));
    }

    #[test]
    fn screens_are_recognized_after_renumbering() {
        let screen = |name: &str, model: &str| Monitor {
            id: ScreenId {
                name: name.into(),
                model: model.into(),
            },
            ..monitor(0.0, 0.0, 100.0, 100.0, false)
        };
        let find =
            |id: &Monitor, screens: &[Monitor]| id.id.find(screens).map(|m| m.id.name.clone());
        let projector = screen("1", "BenQ");
        let renumbered = [screen("1", "Dell"), screen("2", "BenQ")];
        assert_eq!(find(&projector, &renumbered).as_deref(), Some("2"));
        let twins = [screen("2", "BenQ"), screen("1", "BenQ")];
        assert_eq!(find(&projector, &twins).as_deref(), Some("1"));
        assert_eq!(find(&screen("3", "BenQ"), &twins), None, "which one?");
        assert_eq!(find(&projector, &[screen("1", "Dell")]), None);

        let nameless = screen("HDMI-A-1", "");
        assert_eq!(nameless.id.label(), "HDMI-A-1");
        assert_eq!(screen(r"\\.\DISPLAY1", "").id.label(), "DISPLAY1");
        assert_eq!(
            find(&nameless, std::slice::from_ref(&nameless)).as_deref(),
            Some("HDMI-A-1")
        );
    }

    #[test]
    fn the_scale_counts_until_the_user_resizes() {
        let screen = [monitor(0.0, 0.0, 4000.0, 4000.0, true)];
        let size = |scale, size| {
            let place = SavedPlace {
                scale,
                size,
                ..SavedPlace::default()
            };
            placed(&screen, place).1
        };
        assert_eq!(size(2.0, None), egui::vec2(600.0, 700.0));
        assert_eq!(size(2.0, Some([333.0, 444.0])), egui::vec2(333.0, 444.0));
        assert_eq!(size(0.0, None), egui::vec2(220.0, 260.0), "the minimum");
        assert_eq!(size(f32::NAN, None), egui::Vec2::from(DEFAULT));
        // As large as fits between the margins.
        assert_eq!(size(1e9, None), egui::vec2(2400.0, 2400.0 - TITLE_BAR));
    }

    #[test]
    fn scales_can_be_typed() {
        for (text, scale) in [
            ("1.25", Some(1.25)),
            (" 0,375 x ", Some(0.375)),
            ("6X", Some(6.0)),
            ("0.3", Some(0.3)),
            ("0.01", Some(MIN_SCALE)),
            ("500", Some(MAX_SCALE)),
            ("0", None),
            ("-2", None),
            ("", None),
            ("big", None),
            ("inf", None),
        ] {
            assert_eq!(parse_scale(text), scale, "{text:?}");
        }
    }

    #[test]
    fn reads_places_from_other_versions() {
        let read = |json| serde_json::from_str::<SavedPlace>(json).unwrap();
        let place = read(r#"{"Position": [1.0, 2.0]}"#);
        assert_eq!(place.corner, Corner::BottomRight);
        assert_eq!(place.position, Some([1.0, 2.0]));
        let place = read(r#"{"Corner": "Middle", "Size": [300.0, 300.0]}"#);
        assert_eq!(place.corner, Corner::BottomRight);
        assert_eq!(place.size, Some([300.0, 300.0]));
        assert_eq!(place.scale, 1.0);
        assert_eq!(read(r#"{"Corner": "TopLeft"}"#).corner, Corner::TopLeft);
    }

    #[test]
    fn a_saved_place_is_used_while_its_monitor_is_connected() {
        let primary = monitor(0.0, 0.0, 2560.0, 1440.0, true);
        let left = monitor(-1920.0, 0.0, 1920.0, 1080.0, false);
        let place = saved(-1500.0, 100.0);
        let there = (Some(egui::pos2(-1500.0, 100.0)), egui::vec2(400.0, 450.0));
        assert_eq!(placed(&[primary.clone(), left], place.clone()), there);

        let (position, size) = placed(std::slice::from_ref(&primary), place);
        assert!(primary.rect.contains(position.unwrap()));
        assert_eq!(size, there.1, "the size is kept");
    }

    #[test]
    fn places_out_of_reach_are_not_used() {
        let screen = [monitor(0.0, 0.0, 2560.0, 1440.0, true)];
        for (x, y, used) in [
            (0.0, 0.0, true),
            (-100.0, 200.0, true),
            (-400.0, 200.0, false),
            (2400.0, 200.0, false),
            (500.0, -60.0, false),
            (500.0, 1300.0, false),
            (f32::NAN, 0.0, false),
        ] {
            let (position, _) = placed(&screen, saved(x, y));
            assert_eq!(position == Some(egui::pos2(x, y)), used, "{x} {y}");
        }
    }

    #[test]
    fn fits_small_screens_and_copes_without_any() {
        let small = [monitor(0.0, 0.0, 800.0, 600.0, true)];
        let huge = SavedPlace {
            size: Some([5000.0, f32::MAX]),
            ..SavedPlace::default()
        };
        let (position, size) = placed(&small, huge);
        assert!(position.unwrap().x >= 0.0 && position.unwrap().y >= 0.0);
        assert!(size.x * 1.5 <= 800.0 && size.y * 1.5 <= 600.0);
        let (position, _) = placed(&[], saved(10.0, 10.0));
        assert_eq!(position, None, "up to the desktop");
    }

    #[test]
    fn saves_once_the_user_lets_go() {
        let size = egui::vec2(300.0, 350.0);
        let mut window = PlacedWindow {
            title: "",
            borderless: false,
            active: true,
            hidden: false,
            saved: SavedPlace::default(),
            raise_at: None,
            position: None,
            builder_position: None,
            size,
            opened_at: 0.0,
            corrections: 0,
            reported_offset: egui::Vec2::ZERO,
            settled: None,
            changed: None,
            base: (None, size),
            min_size: egui::Vec2::ZERO,
            aspect: None,
            on_top: true,
        };
        let at = |x| Some(egui::pos2(x, 50.0));
        assert_eq!(window.observe(at(100.0), size, 1.0), None);
        assert_eq!(window.observe(at(103.0), size, 2.0), None, "rounding");
        // Dragging.
        for step in 0..10 {
            let x = 200.0 + 20.0 * step as f32;
            assert_eq!(window.observe(at(x), size, 3.0 + 0.1 * step as f64), None);
        }
        let place = window.observe(at(380.0), size, 4.6).expect("at rest");
        assert_eq!(place.position, Some([380.0, 50.0]));
        assert_eq!(place.size, None, "only moved");
        assert!(window.follows(&place));
        // The user picks a corner in the settings.
        let corner = SavedPlace {
            position: None,
            ..place
        };
        assert!(!window.follows(&corner));
        assert_eq!(window.observe(at(380.0), size, 9.0), None, "saved already");

        // Closed right after resizing, and a desktop that hides positions.
        assert_eq!(window.observe(None, size * 2.0, 10.0), None);
        let place = window.close().expect("not lost");
        assert_eq!(
            (place.position, place.size),
            (Some([380.0, 50.0]), Some([600.0, 700.0]))
        );
        assert_eq!(window.close(), None);
    }
}
