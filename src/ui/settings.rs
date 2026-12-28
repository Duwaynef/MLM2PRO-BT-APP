use crate::launch_monitor::mlm2pro::ConnectionMode as Mlm2ProConnectionMode;
use crate::launch_monitor::mlm2xpro::mode::ConnectionMode as Mlm2xProConnectionMode;
use crate::launch_monitor::LaunchMonitorKind;
use crate::launch_monitor::{
    ConnectionSlot, MonitorSettingsSection, MonitorUiContext, SectionPlacement, SectionState,
    SwitchPick,
};
use crate::logger::LogLevel;
use crate::settings::{
    write_path, AppSettings, AppTheme, BallPillWhen, HomeCardsState, HomeDensity, HwAccelChoice,
    RapsodoModel, ReplayLayout, Simulator, WebTlsMode,
};
use crate::state::{RelayStatus, UiState};
use crate::ui::form::{
    self, check_row, combo, i32_drag, note, record_undo, restore, restore_in, setting_row,
    sub_heading, two_columns, u64_drag, valid_address, valid_any, valid_port, TextSection,
};
use crate::ui::log_export_window;
use crate::ui::replay_player::ReplayAngle;
use crate::ui::settings_transfer;
use crate::ui::{replay_popup, theme, AppShell};
use eframe::egui;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Instant;

/// Every page of the Settings page, in the order the sidebar lists them.
/// One page is shown at a time; each is a few cards of related rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Appearance,
    General,
    Simulator,
    LaunchMonitor,
    Putting,
    ShotsStorage,
    Replay,
    LastShot,
    Phone,
    Diagnostics,
}

impl Page {
    pub(super) const ALL: [Page; 10] = [
        Page::Appearance,
        Page::General,
        Page::Simulator,
        Page::LaunchMonitor,
        Page::Putting,
        Page::ShotsStorage,
        Page::Replay,
        Page::LastShot,
        Page::Phone,
        Page::Diagnostics,
    ];

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::General => "General",
            Self::Simulator => "Simulator",
            Self::LaunchMonitor => "Launch Monitor",
            Self::Putting => "Webcam Putting",
            Self::ShotsStorage => "Shots & Storage",
            Self::Replay => "Replay & Videos",
            Self::LastShot => "Last Shot Window",
            Self::Phone => "Phone & Tablet",
            Self::Diagnostics => "Diagnostics",
        }
    }

    /// The small muted label of the sidebar group the page sits in.
    fn group(self) -> &'static str {
        match self {
            Self::Appearance | Self::General => "GENERAL",
            Self::Simulator | Self::LaunchMonitor | Self::Putting => "DEVICES",
            Self::ShotsStorage | Self::Replay | Self::LastShot => "SHOTS & VIDEO",
            Self::Phone => "CONNECT",
            Self::Diagnostics => "SUPPORT",
        }
    }

    pub(super) fn index(self) -> usize {
        Self::ALL.iter().position(|p| *p == self).unwrap_or(0)
    }

    /// The page a driver section is drawn on.
    fn of_monitor_section(section: &MonitorSettingsSection) -> Self {
        match section.placement {
            SectionPlacement::AfterLaunchMonitor | SectionPlacement::LaunchMonitorAdvanced => {
                Self::LaunchMonitor
            }
            SectionPlacement::AfterVideo => Self::Replay,
        }
    }

    /// The settings of this page that have a restore button, for the
    /// "N changed" of the sidebar and the page header.
    fn restore_paths(self, app: &AppShell) -> Vec<&'static str> {
        let mut paths: Vec<&'static str> = match self {
            Self::Appearance => APPEARANCE_RESTORE.to_vec(),
            Self::General => GENERAL_RESTORE.to_vec(),
            Self::Simulator => SIMULATOR_RESTORE.to_vec(),
            Self::LaunchMonitor => LAUNCH_MONITOR_RESTORE
                .iter()
                .chain(app.monitor_panel.connection_restore())
                .copied()
                .collect(),
            Self::Putting => PUTTING_RESTORE.to_vec(),
            Self::ShotsStorage => STORAGE_RESTORE.to_vec(),
            Self::Replay => VIDEO_RESTORE.to_vec(),
            Self::LastShot => LAST_SHOT_RESTORE.to_vec(),
            Self::Phone => TABLET_RESTORE.to_vec(),
            Self::Diagnostics => DEBUG_RESTORE.to_vec(),
        };
        for section in app.monitor_panel.settings_sections() {
            if Self::of_monitor_section(section) == self {
                paths.extend(section.restore);
            }
        }
        paths.sort_unstable();
        paths.dedup();
        paths
    }

    /// Whether a typed box of `section` is drawn on this page.
    fn owns_text(self, section: TextSection) -> bool {
        match section {
            TextSection::Appearance => self == Self::Appearance,
            TextSection::Simulator => self == Self::Simulator,
            TextSection::LaunchMonitor | TextSection::Monitor(_) => self == Self::LaunchMonitor,
            TextSection::Putting => self == Self::Putting,
        }
    }

    fn render(self, app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
        match self {
            Self::Appearance => {
                page_columns(
                    ui,
                    app,
                    |ui, app| {
                        card(ui, app, state, "Theme", CardOpts::default(), |ui, app| {
                            render_theme_card(app, ui, state)
                        });
                        card(
                            ui,
                            app,
                            state,
                            "Home page",
                            CardOpts::default(),
                            |ui, app| render_home(app, ui, state),
                        );
                    },
                    |ui, app| {
                        card(
                            ui,
                            app,
                            state,
                            "Window & layout",
                            CardOpts::default(),
                            |ui, app| render_window_card(app, ui, state),
                        );
                    },
                );
                // The custom theme editor, while one of the slots is active.
                if let Some(slot) = state.settings.application_settings.theme.custom_slot() {
                    render_custom_theme_editor(app, ui, state, slot);
                }
            }
            Self::General => page_columns(
                ui,
                app,
                |ui, app| {
                    card(ui, app, state, "Updates", CardOpts::default(), |ui, app| {
                        render_updates_card(app, ui, state)
                    });
                    card(
                        ui,
                        app,
                        state,
                        "Startup & tray",
                        CardOpts::default(),
                        |ui, app| render_tray_card(app, ui, state),
                    );
                },
                |ui, app| {
                    card(
                        ui,
                        app,
                        state,
                        "Settings file",
                        CardOpts::default(),
                        |ui, app| render_settings_file_card(app, ui, state),
                    );
                    card(
                        ui,
                        app,
                        state,
                        "Phone remote",
                        CardOpts::default(),
                        |ui, app| render_remote_card(app, ui, state),
                    );
                },
            ),
            Self::Simulator => page_columns(
                ui,
                app,
                |ui, app| {
                    card(
                        ui,
                        app,
                        state,
                        "Connection",
                        CardOpts::default(),
                        |ui, app| render_sim_connection_card(app, ui, state),
                    );
                    card(
                        ui,
                        app,
                        state,
                        "Connector relay",
                        CardOpts::default(),
                        |ui, app| render_sim_relay_card(app, ui, state),
                    );
                },
                |ui, app| {
                    card(
                        ui,
                        app,
                        state,
                        "Launching",
                        CardOpts::default(),
                        |ui, app| render_sim_launch_card(app, ui, state),
                    );
                },
            ),
            Self::LaunchMonitor => page_columns(
                ui,
                app,
                |ui, app| {
                    card(ui, app, state, "Device", CardOpts::default(), |ui, app| {
                        render_lm_device_card(app, ui, state)
                    });
                    card(
                        ui,
                        app,
                        state,
                        "Connection",
                        CardOpts::default(),
                        |ui, app| render_lm_connection_card(app, ui, state),
                    );
                },
                |ui, app| {
                    monitor_cards(ui, app, state, Self::LaunchMonitor, false);
                    monitor_cards(ui, app, state, Self::LaunchMonitor, true);
                },
            ),
            Self::Putting => page_columns(
                ui,
                app,
                |ui, app| {
                    card(
                        ui,
                        app,
                        state,
                        "Webcam Putting",
                        CardOpts::default(),
                        |ui, app| render_putting_card(app, ui, state),
                    );
                },
                |ui, app| {
                    // The external app's settings only apply while the
                    // built-in tracker is off.
                    if !app.settings_draft.putting.use_native_putting {
                        card(
                            ui,
                            app,
                            state,
                            "External putting app",
                            CardOpts::default(),
                            |ui, app| render_putting_external_card(app, ui, state),
                        );
                    }
                },
            ),
            Self::ShotsStorage => page_columns(
                ui,
                app,
                |ui, app| {
                    card(
                        ui,
                        app,
                        state,
                        "Saving & keeping shots",
                        CardOpts::default(),
                        |ui, app| render_storage_card(app, ui, state),
                    );
                },
                |_, _| {},
            ),
            Self::Replay => page_columns(
                ui,
                app,
                |ui, app| {
                    card(
                        ui,
                        app,
                        state,
                        "Replay window",
                        CardOpts::default(),
                        |ui, app| render_replay_window_card(app, ui, state),
                    );
                    card(ui, app, state, "Popup", CardOpts::default(), |ui, app| {
                        render_popup_card(app, ui, state)
                    });
                },
                |ui, app| {
                    card(
                        ui,
                        app,
                        state,
                        "Overlays",
                        CardOpts::default(),
                        |ui, app| render_overlays_card(app, ui, state),
                    );
                    monitor_cards(ui, app, state, Self::Replay, false);
                    // Next to the ball video popup rows; only for a monitor
                    // that reports a ball state.
                    if state.monitor_capabilities.ball_status {
                        card(
                            ui,
                            app,
                            state,
                            "Ball status pill",
                            CardOpts::default(),
                            |ui, app| render_ball_pill_card(app, ui, state),
                        );
                    }
                    card(
                        ui,
                        app,
                        state,
                        "Video hardware",
                        CardOpts::default(),
                        |ui, app| render_hardware_card(app, ui, state),
                    );
                },
            ),
            Self::LastShot => page_columns(
                ui,
                app,
                |ui, app| {
                    card(
                        ui,
                        app,
                        state,
                        "Last Shot window",
                        CardOpts::default(),
                        |ui, app| render_last_shot_card(app, ui, state),
                    );
                },
                |_, _| {},
            ),
            Self::Phone => page_columns(
                ui,
                app,
                |ui, app| {
                    card(
                        ui,
                        app,
                        state,
                        "Phone & tablet page",
                        CardOpts::default(),
                        |ui, app| render_tablet(app, ui, state),
                    );
                },
                |_, _| {},
            ),
            Self::Diagnostics => page_columns(
                ui,
                app,
                |ui, app| {
                    card(
                        ui,
                        app,
                        state,
                        "Log file",
                        CardOpts::default(),
                        |ui, app| render_log_card(app, ui, state),
                    );
                    card(
                        ui,
                        app,
                        state,
                        "Shot files",
                        CardOpts::default(),
                        |ui, app| render_shot_files_card(app, ui, state),
                    );
                },
                |ui, app| {
                    card(ui, app, state, "Tools", CardOpts::default(), |ui, app| {
                        render_tools_card(app, ui, state)
                    });
                },
            ),
        }
    }
}

/// The settings of each section that have a restore button, as JSON paths.
pub(super) const APPEARANCE_RESTORE: &[&str] = &[
    "/ApplicationSettings/Theme",
    "/ApplicationSettings/DarkTheme",
    "/ApplicationSettings/ContrastLevel",
    "/ApplicationSettings/DesignStyle",
    "/ApplicationSettings/UiLayout",
    "/ApplicationSettings/UiScalePercent",
    "/ApplicationSettings/HideTitleBar",
    // The Home page's rows, under Appearance.
    "/HomePanels/LastShotPanel/Density",
    "/HomePanels/ShotsTable/Density",
    "/HomePanels/ShowDate",
    "/HomePanels/CardsState",
    // The custom theme names (typed boxes have no row of their own restore
    // button; they count towards the page's "N changed" like the rest).
    "/ApplicationSettings/CustomThemes/0/Name",
    "/ApplicationSettings/CustomThemes/1/Name",
    "/ApplicationSettings/CustomThemes/2/Name",
];
pub(super) const GENERAL_RESTORE: &[&str] = &[
    "/ApplicationSettings/UpdateChannel",
    "/ApplicationSettings/AutoCheckUpdates",
    "/ApplicationSettings/TrayEnabled",
    "/ApplicationSettings/MinimizeToTray",
];
pub(super) const SIMULATOR_RESTORE: &[&str] = &[
    "/OpenConnect/Simulator",
    // What each choice remembers: restoring the section forgets it, and the
    // choices take their defaults again.
    "/OpenConnect/SimulatorSlots",
    "/OpenConnect/AutoConnect",
    "/OpenConnect/TournamentMode",
    "/OpenConnect/AutoStartGsPro",
    "/OpenConnect/SkipGsProLauncher",
    "/OpenConnect/SplitPackets",
    "/OpenConnect/SplitPacketsBySimulator/InfiniteTees",
    "/OpenConnect/SplitPacketsBySimulator/MuniGolf",
    "/OpenConnect/SplitPacketsBySimulator/MaxBogey",
    "/OpenConnect/SplitPacketsBySimulator/PureplayOpenConnect",
    "/OpenConnect/WaitForClubData",
    "/OpenConnect/OpenApiStatus",
    "/OpenConnect/OpenApiIncludeBallDetected",
    "/OpenConnect/EnableApiRelay",
];
pub(super) const LAUNCH_MONITOR_RESTORE: &[&str] = &[
    "/LaunchMonitor/AutoStartLaunchMonitor",
    "/LaunchMonitor/ReconnectInterval",
];
pub(super) const PUTTING_RESTORE: &[&str] = &[
    "/Putting/PuttingEnabled",
    "/Putting/UseNativePutting",
    "/Putting/OnlyLaunchWhenPutting",
    "/Putting/HideConsoleWindow",
    "/Putting/AutoHidePuttingWhenAutoLaunchDisabled",
    "/Putting/KeepPuttingCamOnTop",
    "/Putting/HideExeLogs",
];
/// The Home page's own rows: the two cards' density and where the status
/// cards live. The value lists are edited in each card's own Customize
/// popup, on the page they change.
fn render_home(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let densities = HomeDensity::ALL.map(|d| (d, d.label()));
    let current = app
        .settings_draft
        .home_panels
        .last_shot_panel
        .density
        .label();
    let (_, slot) = setting_row(ui, "Last Shot size:", |ui| {
        combo(ui, "home_panel_density", current, form::MENU_WIDTH, |ui| {
            for (density, label) in densities {
                if ui
                    .selectable_value(
                        &mut app.settings_draft.home_panels.last_shot_panel.density,
                        density,
                        label,
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            }
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/HomePanels/LastShotPanel/Density"],
        "",
    );
    let current = app.settings_draft.home_panels.shots_table.density.label();
    let (_, slot) = setting_row(ui, "Shot Data size:", |ui| {
        combo(ui, "home_table_density", current, form::MENU_WIDTH, |ui| {
            for (density, label) in densities {
                if ui
                    .selectable_value(
                        &mut app.settings_draft.home_panels.shots_table.density,
                        density,
                        label,
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            }
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/HomePanels/ShotsTable/Density"],
        "",
    );
    let mut show_date = app.settings_draft.home_panels.show_date;
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(&mut show_date, "Shot labels carry the date")
            .on_hover_text(
                "The shot labels carry the created date after the number — in \
                 the Last Shot panel's header, the Last Shot window, the Shot \
                 Data table and the layouts' shot lists. Off (the default): \
                 the number alone, in less space.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    app.settings_draft.home_panels.show_date = show_date;
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/HomePanels/ShowDate"],
        "",
    );
    let states = HomeCardsState::ALL.map(|c| (c, c.label()));
    let current = app.settings_draft.home_panels.cards_state.label();
    let (_, slot) = setting_row(ui, "Status cards:", |ui| {
        combo(ui, "home_cards_state", current, form::MENU_WIDTH, |ui| {
            for (state_pick, label) in states {
                if ui
                    .selectable_value(
                        &mut app.settings_draft.home_panels.cards_state,
                        state_pick,
                        label,
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            }
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/HomePanels/CardsState"],
        "",
    );
    note(
        ui,
        "The value lists of each card are edited in its own Customize popup",
    );
}

pub(super) const STORAGE_RESTORE: &[&str] = &[
    "/Video/AutoLoadShotHistory",
    "/Video/GroupShotsBySession",
    "/Video/DontKeepVideos",
    "/Video/MaxSavedRounds",
    "/Video/MaxStorageMb",
    "/Video/PruneVideosOnly",
];
pub(super) const VIDEO_RESTORE: &[&str] = &[
    "/Video/AlignmentGateEnabled",
    "/Video/AutoResumeTiltStream",
    "/Video/AutoDownloadShotVideos",
    "/Video/AutoOpenShotReplay",
    "/Video/ReduceLiveVideo",
    "/Video/DecodeHardware",
    "/Video/EncodeHardware",
    "/Video/ReplayAsPopup",
    "/Video/ReplayWaitForBoth",
    "/Video/ReplayView",
    "/Video/PopupView",
    "/Video/PopupLayout",
    "/Video/PopupLingerSecs",
    "/Video/PopupWindow",
    "/Video/BallPillEnabled",
    "/Video/BallPillWhen",
    "/Video/BallPillWindow",
    "/Video/ShowQualityBadge",
    "/Video/ShowBallTracer",
    "/Video/ShowClubheadOverlay",
];
pub(super) const LAST_SHOT_RESTORE: &[&str] = &[
    "/Video/LastShotLayout",
    "/Video/LastShotOpenAtStart",
    "/Video/LastShotShowVideos",
    "/Video/LastShotVideo",
    "/Video/LastShotLoops",
];
pub(super) const TABLET_RESTORE: &[&str] = &[
    "/Web/Enabled",
    "/Web/Port",
    "/Web/Tls",
    "/Web/StatusApi",
    "/Web/StatusApiIntervalMs",
];
pub(super) const DEBUG_RESTORE: &[&str] = &[
    "/ApplicationSettings/LogLevel",
    "/ApplicationSettings/RotateLogOnStartup",
    "/ApplicationSettings/BackupLogOnRotate",
    "/Video/SaveImpactZip",
];

/// The Settings page's editing state, borrowed for one hook call. A macro
/// because the hooks and the restore buttons alternate, and each call needs
/// the fields afresh.
macro_rules! edit_state {
    ($app:expr) => {
        $crate::launch_monitor::SectionState {
            edits: &mut $app.text_edits,
            undo: &mut $app.undo,
            json: &mut $app.settings_json,
            pending_switch: &mut $app.pending_switch,
        }
    };
}

/// The index of the page being shown.
fn active_page(egui_ctx: &egui::Context) -> usize {
    egui_ctx
        .data(|d| d.get_temp::<usize>(egui::Id::new("settings_tree_active")))
        .unwrap_or(0)
        .min(Page::ALL.len() - 1)
}

/// Point the page's navigation at one page.
pub(super) fn show_page(egui_ctx: &egui::Context, wanted: Page) {
    egui_ctx.data_mut(|d| {
        d.insert_temp(egui::Id::new("settings_tree_active"), wanted.index());
    });
}

/// Point the page's navigation at the Diagnostics page, where the log level
/// lives.
pub(super) fn show_log_level(_app: &AppShell, egui_ctx: &egui::Context) {
    show_page(egui_ctx, Page::Diagnostics);
}

/// The width of the Settings page's sidebar on the left.
const SETTINGS_TREE_WIDTH: f32 = 220.0;
/// A card column is never narrower than this; below twice this (plus the
/// gap) the cards stack in one column.
const CARD_COLUMN_MIN: f32 = 480.0;
const CARD_COLUMN_GAP: f32 = 16.0;

/// Two columns of cards, or one column when they would be narrower than
/// [`CARD_COLUMN_MIN`]: whole cards stack, rows never get squeezed.
fn page_columns(
    ui: &mut egui::Ui,
    app: &mut AppShell,
    left: impl FnOnce(&mut egui::Ui, &mut AppShell),
    right: impl FnOnce(&mut egui::Ui, &mut AppShell),
) {
    form::columns(ui, app, CARD_COLUMN_MIN, CARD_COLUMN_GAP, left, right);
}

/// What a card shows besides its title.
#[derive(Default, Clone, Copy)]
struct CardOpts {
    /// `Some(open)`: the card folds, and starts open or collapsed.
    collapse: Option<bool>,
    /// Part of the fold's identity, so a change of mode gives the card its
    /// default again.
    mode: u8,
}

/// One card of a page: a frame with a title and the rows of the body, no
/// wider than its column. A folding card draws its rows only while open.
fn card(
    ui: &mut egui::Ui,
    app: &mut AppShell,
    _state: &UiState,
    title: &str,
    opts: CardOpts,
    body: impl FnOnce(&mut egui::Ui, &mut AppShell),
) {
    theme::card(ui).show(ui, |ui| {
        let w = ui.available_width();
        ui.set_width(w);
        // The card never grows wider than the column it is in: a row that
        // wants more overflows inside it instead of stretching the card.
        ui.set_max_width(w);
        ui.spacing_mut().item_spacing.y = 6.0;
        let heading = |ui: &mut egui::Ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(title).size(16.0).strong())
                    .truncate()
                    .sense(egui::Sense::click()),
            )
        };
        match opts.collapse {
            None => {
                heading(ui);
                ui.add_space(6.0);
                body(ui, app);
            }
            Some(default_open) => {
                let id = egui::Id::new(("settings_card_fold", title, opts.mode));
                let mut fold = egui::collapsing_header::CollapsingState::load_with_default_open(
                    ui.ctx(),
                    id,
                    default_open,
                );
                ui.horizontal(|ui| {
                    fold.show_toggle_button(ui, egui::collapsing_header::paint_default_icon);
                    if heading(ui).clicked() {
                        fold.toggle(ui);
                    }
                });
                fold.show_body_unindented(ui, |ui| {
                    ui.add_space(6.0);
                    body(ui, app);
                });
                fold.store(ui.ctx());
            }
        }
    });
    ui.add_space(12.0);
}

/// The cards of the active driver's sections that belong on `page`;
/// `advanced` picks the ones the driver placed under Advanced.
fn monitor_cards(
    ui: &mut egui::Ui,
    app: &mut AppShell,
    state: &UiState,
    page: Page,
    advanced: bool,
) {
    let sections = app.monitor_panel.settings_sections();
    for (i, section) in sections.iter().enumerate() {
        let is_advanced = section.placement == SectionPlacement::LaunchMonitorAdvanced;
        if Page::of_monitor_section(section) != page || is_advanced != advanced {
            continue;
        }
        // A driver can start a card folded (Wi-Fi in Bluetooth-only mode).
        let folded = app
            .monitor_panel
            .settings_section_starts_collapsed(i, &app.settings_draft);
        let opts = CardOpts {
            collapse: (folded || is_advanced).then_some(!folded && !is_advanced),
            mode: u8::from(folded),
        };
        card(ui, app, state, section.title, opts, |ui, app| {
            let cx = MonitorUiContext {
                ctx: &app.ctx,
                state,
            };
            let mut edit = SectionState {
                edits: &mut app.text_edits,
                undo: &mut app.undo,
                json: &mut app.settings_json,
                pending_switch: &mut app.pending_switch,
            };
            app.settings_dirty |=
                app.monitor_panel
                    .settings_section(i, ui, &cx, &mut app.settings_draft, &mut edit);
        });
    }
}

/// One entry of the sidebar: neutral fill while selected, an accent bar at
/// the left edge and a dot while text is still being typed on it. The
/// changed settings live in the one count on the General page, never here.
fn sidebar_entry(ui: &mut egui::Ui, page: Page, selected: bool, unsaved: bool) -> egui::Response {
    let palette = theme::Palette::of(ui.ctx());
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    if selected || resp.hovered() {
        let fill = if selected {
            palette.card
        } else {
            palette.hover
        };
        ui.painter().rect_filled(rect, theme::CORNER_RADIUS, fill);
    }
    if selected {
        let bar = egui::Rect::from_center_size(
            egui::pos2(rect.min.x + 2.5, rect.center().y),
            egui::vec2(3.5, 18.0),
        );
        ui.painter().rect_filled(bar, 2.0, palette.accent);
    }
    let text_color = if selected {
        palette.strong
    } else {
        palette.text
    };
    // The unsaved-text dot is the entry's only mark: a per-page count of
    // changed settings confused more than it told, and the one count of the
    // whole app lives next to Restore Default Settings on the General page.
    let right_pad = if unsaved { 34.0 } else { 8.0 };
    let label = form::truncate_to_width(ui, page.title(), rect.width() - 16.0 - right_pad);
    ui.painter().text(
        egui::pos2(rect.min.x + 14.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::TextStyle::Body.resolve(ui.style()),
        text_color,
    );
    if unsaved {
        ui.painter().circle_filled(
            egui::pos2(rect.max.x - 12.0, rect.center().y),
            3.5,
            palette.accent,
        );
    }
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::SelectableLabel, true, page.title())
    });
    resp
}

pub fn render(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // The fields drawn below are the ones the page has this frame.
    app.text_edits.begin_frame();
    egui::CentralPanel::default()
        .frame(egui::Frame::new())
        .show_inside(ui, |ui| {
            let mut active = active_page(ui.ctx());

            // ── Left sidebar of pages ────────────────────────────────────
            egui::SidePanel::left("settings_tree")
                .exact_width(SETTINGS_TREE_WIDTH)
                .frame(
                    egui::Frame::new()
                        .fill(theme::panel_fill(ui.ctx()))
                        .inner_margin(egui::Margin::symmetric(12, 14)),
                )
                .show_inside(ui, |ui| {
                    // Bottom-up: the build line pinned to the column's
                    // bottom — small, weak, never interactive, the hover
                    // carrying the whole string — and the page list above it
                    // in its own scroll area, so the line stays visible
                    // while the list scrolls when the window is short.
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                        let line = crate::updates::build_line();
                        let muted = theme::Palette::of(ui.ctx()).muted;
                        let resp = ui.add(
                            egui::Label::new(
                                egui::RichText::new(line.clone()).size(11.0).color(muted),
                            )
                            .wrap()
                            .selectable(false),
                        );
                        resp.on_hover_text(line);
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("settings_tree_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                // Back to the list's own top-down order.
                                ui.with_layout(
                                    egui::Layout::top_down_justified(egui::Align::LEFT),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        let mut group = "";
                                        for (i, page) in Page::ALL.iter().enumerate() {
                                            if page.group() != group {
                                                group = page.group();
                                                ui.add_space(if i == 0 { 0.0 } else { 8.0 });
                                                let muted = theme::Palette::of(ui.ctx()).muted;
                                                ui.label(
                                                    egui::RichText::new(group)
                                                        .size(12.0)
                                                        .color(muted),
                                                );
                                                ui.add_space(2.0);
                                            }
                                            let live = app.settings_json.live(&state.settings);
                                            let unsaved = app
                                                .text_edits
                                                .unsaved_in(live, |s| page.owns_text(s));
                                            if sidebar_entry(ui, *page, active == i, unsaved)
                                                .clicked()
                                            {
                                                active = i;
                                                ui.ctx().data_mut(|d| {
                                                    d.insert_temp(
                                                        egui::Id::new("settings_tree_active"),
                                                        i,
                                                    );
                                                });
                                            }
                                            ui.add_space(2.0);
                                        }
                                    },
                                );
                            });
                    });
                });

            // ── The active page ──────────────────────────────────────────
            let page = Page::ALL[active];
            // No count in the header: every changed setting already carries
            // its own revert icon, and the one count of the whole app lives
            // next to Restore Default Settings on the General page.
            egui::TopBottomPanel::top("settings_page_header")
                .frame(egui::Frame::new().inner_margin(egui::Margin {
                    left: 20,
                    right: 24,
                    top: 12,
                    bottom: 6,
                }))
                .show_inside(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        theme::section_title(ui, page.title());
                    });
                });
            egui::ScrollArea::vertical()
                .id_salt(("settings_scroll", active))
                .auto_shrink([false, false])
                .animated(false)
                .show(ui, |ui| {
                    // On very wide windows the content stays left-aligned next
                    // to the sidebar instead of stretching across the screen.
                    ui.set_max_width(ui.available_width().min(form::CONTENT_MAX_WIDTH));
                    egui::Frame::new()
                        .inner_margin(egui::Margin {
                            left: 20,
                            right: 24, // clear of the scroll bar
                            top: 6,
                            bottom: 24,
                        })
                        .show(ui, |ui| page.render(app, ui, state));
                    if page != Page::Simulator {
                        ui.ctx()
                            .data_mut(|d| d.remove::<bool>(egui::Id::new(PACKETS_POPUP_OPEN)));
                    }
                });
        });

    // Everything drawn: save what waits, once no pointer button is held, and
    // show the Undo bar for what was just saved. Fields whose rows are gone
    // (another mode is on) drop out with their texts.
    commit_draft(app, ui.ctx(), false);
    {
        let shown = Page::ALL[active_page(ui.ctx())];
        app.text_edits
            .prune_undrawn_except(|section| !shown.owns_text(section));
    }
    render_undo_bar(app, ui);
}

/// Commit the draft to the settings, once no pointer button is held, so a
/// drag or a typed number saves one time, on release. `force` commits at
/// once, as the unsaved-text question's Save does.
pub(super) fn commit_draft(app: &mut AppShell, egui_ctx: &egui::Context, force: bool) {
    if !app.settings_dirty {
        return;
    }
    if !force && egui_ctx.input(|i| i.pointer.any_down()) {
        return;
    }
    let draft = app.settings_draft.clone();
    let before = app.ctx.get_settings();
    app.ctx.update_settings(|s| merge_settings_draft(s, &draft));
    app.settings_dirty = false;
    let after = app.ctx.get_settings();
    record_undo(&mut app.undo, &before, &after);
}

/// The Undo bar: "Saved: <setting>" with an Undo button, at the bottom edge
/// of the page, for about [`UNDO_SECS`] seconds. It is an overlay; the page
/// does not move.
fn render_undo_bar(app: &mut AppShell, ui: &mut egui::Ui) {
    if app.undo.as_ref().is_some_and(|record| record.expired()) {
        app.undo = None;
    }
    let Some(record) = app.undo.as_ref() else {
        return;
    };
    let left = record.until.saturating_duration_since(Instant::now());
    ui.ctx().request_repaint_after(left);
    let label = format!("Saved: {}", record.label);
    let mut undo_clicked = false;
    // The bar sits over the settings content only, right of the section
    // list, so it never covers the list's "Remote Hotkey Layout" button or
    // the build line, in any layout.
    let page = ui.max_rect();
    let content_left = page.left() + SETTINGS_TREE_WIDTH;
    let bar_width = (page.right() - content_left - 24.0).max(120.0);
    // Centred over the content area (right of the section list): the bar is
    // as wide as its text needs, up to the content's width, and the area's
    // pivot puts its middle on the content's middle.
    egui::Area::new(egui::Id::new("settings_undo_bar"))
        .pivot(egui::Align2::CENTER_BOTTOM)
        .fixed_pos(egui::pos2(
            (content_left + page.right()) / 2.0,
            ui.ctx().screen_rect().bottom() - 14.0,
        ))
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            // One line while the content is wide enough: the bar wraps only
            // when the text really does not fit.
            ui.set_max_width(bar_width);
            let palette = theme::Palette::of(ui.ctx());
            theme::StyleTokens::of(ui.ctx())
                .popup_frame(&palette)
                .inner_margin(egui::Margin::symmetric(16, 8))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(&label);
                        if ui.button("Undo").clicked() {
                            undo_clicked = true;
                        }
                    });
                });
        });
    if undo_clicked {
        apply_undo(app);
    }
}

/// Put back exactly the values the Undo bar recorded. Nothing is recorded
/// for the Undo itself.
fn apply_undo(app: &mut AppShell) {
    let Some(record) = app.undo.take() else {
        return;
    };
    let entries = record.entries;
    // On the current settings: a driver write (link cache, known devices) in
    // between stays.
    let ui_state = app.ctx.snapshot();
    app.ctx.update_settings(|s| {
        for (path, value) in &entries {
            if let Some(updated) = write_path(s, path, value) {
                *s = updated;
            }
        }
    });
    // What the undone change does beyond the settings: the alignment gate.
    for (path, value) in &entries {
        app.monitor_panel
            .settings_side_effect(&app.ctx, path, value, &ui_state);
    }
}

/// Apply a settings change the page makes directly, and remember it for the
/// Undo bar.
fn change_with_undo(app: &mut AppShell, change: impl FnOnce(&mut AppSettings)) {
    let before = app.ctx.get_settings();
    app.ctx.update_settings(change);
    let after = app.ctx.get_settings();
    record_undo(&mut app.undo, &before, &after);
}

fn render_theme_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let live = &state.settings.application_settings;
    let mut theme_sel = live.theme;
    let selected_name = live.theme_display_name(theme_sel);
    let (_, slot) = setting_row(ui, "Color Theme:", |ui| {
        combo(ui, "app_theme", &selected_name, form::MENU_WIDTH, |ui| {
            for option in AppTheme::ALL {
                ui.selectable_value(&mut theme_sel, option, option.name());
            }
            // The three custom slots, named by the user; their
            // colours are edited in the editor below.
            ui.separator();
            for option in [AppTheme::Custom1, AppTheme::Custom2, AppTheme::Custom3] {
                if ui
                    .selectable_label(theme_sel == option, live.theme_display_name(option))
                    .clicked()
                {
                    theme_sel = option;
                }
            }
        });
    });
    if theme_sel != live.theme {
        change_with_undo(app, |s| s.application_settings.theme = theme_sel);
    }
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/Theme"],
        "",
    );
    if live.theme.is_builtin() {
        let dark = live.dark_theme;
        let (_, slot) = check_row(ui, |ui| {
            let mut dark = dark;
            if ui.checkbox(&mut dark, "Dark Mode").changed() {
                change_with_undo(app, |s| s.application_settings.dark_theme = dark);
            }
        });
        restore_in(
            ui,
            slot,
            &app.ctx,
            &state.settings,
            &mut app.settings_json,
            &mut app.settings_draft,
            &mut app.undo,
            &["/ApplicationSettings/DarkTheme"],
            "",
        );
    } else {
        // A custom theme is one colour set: dark or light follows its
        // background colour, so the switch has nothing to toggle.
        ui.add_space(6.0);
        note(
            ui,
            "Dark Mode applies to the built-in themes; a custom theme follows its \
             background colour.",
        );
    }
    // The old High Contrast switch is the six-level control now; the
    // level is the one setting, High the old black/white look.
    let mut level = live.contrast_level;
    let (_, slot) = setting_row(ui, "Contrast:", |ui| {
        combo(ui, "contrast_level", level.name(), form::MENU_WIDTH, |ui| {
            for option in crate::ui::theme::ContrastLevel::ALL {
                ui.selectable_value(&mut level, option, option.name());
            }
        });
    });
    if level != live.contrast_level {
        change_with_undo(app, |s| {
            s.application_settings.contrast_level = level;
        });
    }
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/ContrastLevel"],
        "",
    );
}

fn render_window_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let live_app = &state.settings.application_settings;
    // Shape language and page arrangement; both apply at once.
    let mut style = live_app.design_style;
    let (_, slot) = setting_row(ui, "Style:", |ui| {
        combo(ui, "design_style", style.label(), form::MENU_WIDTH, |ui| {
            for option in crate::settings::DesignStyle::ALL {
                ui.selectable_value(&mut style, option, option.label());
            }
        });
    });
    if style != live_app.design_style {
        change_with_undo(app, |s| {
            s.application_settings.design_style = style;
        });
    }
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/DesignStyle"],
        "",
    );
    let mut layout = live_app.ui_layout;
    let (layout_row, slot) = setting_row(ui, "Layout:", |ui| {
        combo(ui, "ui_layout", layout.label(), form::MENU_WIDTH, |ui| {
            for option in crate::settings::UiLayout::ALL {
                ui.selectable_value(&mut layout, option, option.label());
            }
        })
    });
    layout_row.on_hover_text(
        "How the main window is arranged: Classic, Cockpit Command, Canvas Studio \
         or Range HUD. In Classic, Alignment, Shot Replays and Putting Cam open \
         as popup windows; in the others they are pages with a pop-out button.",
    );
    if layout != live_app.ui_layout {
        change_with_undo(app, |s| {
            s.application_settings.ui_layout = layout;
        });
    }
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/UiLayout"],
        "",
    );
    render_zoom_row(app, ui, state);
    // The main window's own title bar. Like the log handling in the
    // Debug section, it applies when the app starts: the window is
    // already open with the chrome it was opened with.
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.application_settings.hide_title_bar,
                "Hide the title bar",
            )
            .on_hover_text(
                "The main window draws the window buttons in its own top bar \
                 instead of the system title bar, and drags and resizes from \
                 them. Every other window keeps its title bar.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/HideTitleBar"],
        "",
    );
    note(ui, "Applies after restarting the app");
    // The Home page's rows, still under Appearance.
}

fn render_updates_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let live_app = &state.settings.application_settings;
    // The update channel: the pick, or the build's own channel while
    // there is none. A pick saves at once and the check runs again;
    // the restore button un-picks it.
    let effective = live_app.effective_update_channel();
    let mut channel = effective;
    let (_, slot) = setting_row(ui, "Update channel:", |ui| {
        combo(
            ui,
            "update_channel",
            channel.name(),
            form::MENU_WIDTH,
            |ui| {
                for option in crate::settings::UpdateChannel::ALL {
                    ui.selectable_value(&mut channel, option, option.name());
                }
            },
        )
        .on_hover_text(
            "Preview offers preview builds, which may have bugs. Stable only \
             offers full releases.",
        );
    });
    if channel != effective {
        change_with_undo(app, |s| {
            s.application_settings.update_channel = Some(channel)
        });
        app.ctx.send(crate::BackendCommand::CheckForUpdates);
    }
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/UpdateChannel"],
        "",
    );
    // The startup check: saves at once. The manual check works either way.
    let auto = live_app.auto_check_updates;
    let mut auto_now = auto;
    let (_, slot) = check_row(ui, |ui| {
        ui.checkbox(&mut auto_now, "Check for updates automatically")
            .on_hover_text(
                "Looks for a newer version each time the app starts. The manual \
                 check in About still works when this is off.",
            );
    });
    if auto_now != auto {
        change_with_undo(app, |s| {
            s.application_settings.auto_check_updates = auto_now
        });
    }
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/AutoCheckUpdates"],
        "",
    );
}

fn render_tray_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // The system tray: both apply at once.
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.application_settings.tray_enabled,
                "Enable System Tray",
            )
            .on_hover_text(
                "Shows the app in the system tray, with a ui-click menu to \
                 show the window, connect or disconnect the launch monitor and \
                 the simulator, or quit. Without a tray on this desktop the app \
                 runs as before.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/TrayEnabled"],
        "",
    );
    let tray_on = app.settings_draft.application_settings.tray_enabled;
    let (_, slot) = check_row(ui, |ui| {
        ui.add_enabled_ui(tray_on, |ui| {
            if ui
                .checkbox(
                    &mut app.settings_draft.application_settings.minimize_to_tray,
                    "Minimize / Close to Tray",
                )
                .on_hover_text(
                    "The window's close and minimize buttons hide the window to \
                     the tray instead. Use Quit in the tray menu to exit.",
                )
                .changed()
            {
                app.settings_dirty = true;
            }
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/MinimizeToTray"],
        "",
    );
}

fn render_settings_file_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // A tidy block of buttons, ui-aligned like the rows above.
    setting_row(ui, "", |ui| {
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            settings_transfer::buttons(app, ui);
        });
    });
    setting_row(ui, "", |ui| {
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            render_restore_defaults(app, ui);
            // The one count of the whole app, and its list.
            render_changed_summary(app, ui, state);
        });
    });
}

/// "N changed from default", next to Restore Default Settings: the one count
/// of the whole app. Hidden at zero; its click opens the list of every
/// changed setting, grouped by the page that draws it — label, current
/// value, default value — each row carrying its own Reset on the very path
/// the rows' revert icons take, so the Undo bar works from here too.
fn render_changed_summary(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // Every changed setting, grouped by the page that draws it. A path two
    // pages share belongs to the first: the list names each setting once.
    let mut groups: Vec<(&'static str, Vec<form::ChangedSetting>)> = Vec::new();
    let mut seen: Vec<&'static str> = Vec::new();
    for page in Page::ALL {
        let paths = page.restore_paths(app);
        let changed: Vec<form::ChangedSetting> =
            form::changed_in(&mut app.settings_json, &state.settings, &paths)
                .into_iter()
                .filter(|setting| !seen.contains(&setting.path))
                .collect();
        seen.extend(changed.iter().map(|setting| setting.path));
        if !changed.is_empty() {
            groups.push((page.title(), changed));
        }
    }
    let total: usize = groups.iter().map(|(_, changed)| changed.len()).sum();
    let open_id = egui::Id::new("settings_changed_popup_open");
    if total == 0 {
        // Nothing to show: no button, and a list that emptied itself closes.
        ui.ctx().data_mut(|d| d.insert_temp(open_id, false));
        return;
    }
    let palette = theme::Palette::of(ui.ctx());
    let btn = ui
        .add(
            egui::Button::new(
                egui::RichText::new(format!("{total} changed from default"))
                    .color(palette.accent)
                    .strong(),
            )
            .frame(false),
        )
        .on_hover_text("See what changed from the defaults, and restore them one by one.");
    // The rect the tests click.
    ui.ctx()
        .data_mut(|d| d.insert_temp(egui::Id::new("settings_changed_button"), btn.rect));
    if btn.clicked() {
        let was_open = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(open_id))
            .unwrap_or(false);
        ui.ctx().data_mut(|d| d.insert_temp(open_id, !was_open));
    }
    if !ui
        .ctx()
        .data(|d| d.get_temp::<bool>(open_id))
        .unwrap_or(false)
    {
        return;
    }

    let mut close_popup = false;
    let popup_w = 430.0;
    let screen = ui.ctx().screen_rect();
    // Anchored under the button, clamped to stay on screen.
    let anchor_x = btn.rect.min.x.clamp(
        screen.min.x + 8.0,
        (screen.max.x - popup_w - 8.0).max(screen.min.x + 8.0),
    );
    let win = egui::Window::new("Changed from default")
        .id(egui::Id::new("settings_changed_popup"))
        .anchor(
            egui::Align2::LEFT_TOP,
            egui::vec2(anchor_x, btn.rect.max.y + 6.0),
        )
        .resizable(false)
        .collapsible(false)
        .title_bar(false)
        .max_height(460.0)
        .show(ui.ctx(), |ui| {
            ui.set_width(popup_w - 24.0);
            let muted = theme::Palette::of(ui.ctx()).muted;
            egui::ScrollArea::vertical()
                .id_salt("settings_changed_scroll")
                .show(ui, |ui| {
                    for (title, changed) in &groups {
                        ui.add_space(4.0);
                        ui.strong(*title);
                        ui.add_space(2.0);
                        for setting in changed {
                            // The label gets the row's whole width and wraps;
                            // the values and the Reset sit under it, right.
                            ui.add_space(2.0);
                            ui.label(crate::settings::setting_label(setting.path));
                            ui.horizontal(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("Reset")
                                            .on_hover_text(format!(
                                                "Restore the default: {}",
                                                setting.default
                                            ))
                                            .clicked()
                                        {
                                            // The rows' own restore path:
                                            // settings, draft and Undo bar
                                            // together.
                                            form::restore_now(
                                                &app.ctx,
                                                &state.settings,
                                                &mut app.settings_json,
                                                &mut app.settings_draft,
                                                &mut app.undo,
                                                &[setting.path],
                                            );
                                        }
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{}  →  {}",
                                                setting.current, setting.default
                                            ))
                                            .color(muted),
                                        );
                                    },
                                );
                            });
                        }
                    }
                });
        });

    // Close on any press outside the popup (and outside the trigger button).
    let popup_rect = win.as_ref().map(|ir| ir.response.rect);
    if ui.ctx().input(|i| i.pointer.any_pressed()) {
        let ptr = ui
            .ctx()
            .pointer_interact_pos()
            .unwrap_or_else(|| egui::pos2(f32::NEG_INFINITY, 0.0));
        let inside_popup = popup_rect.is_some_and(|r| r.contains(ptr));
        if !inside_popup && !btn.rect.contains(ptr) {
            close_popup = true;
        }
    }
    if close_popup {
        ui.ctx().data_mut(|d| d.insert_temp(open_id, false));
    }
}

fn render_remote_card(app: &mut AppShell, ui: &mut egui::Ui, _state: &UiState) {
    setting_row(ui, "", |ui| {
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            if ui
                .button("Remote layouts...")
                .on_hover_text(
                    "The editor for the phone remote: layouts, cards and keys. The \
                     remote's own settings are edited there, never on this page.",
                )
                .clicked()
            {
                app.open_remote_editor(ui.ctx());
            }
        });
    });
}
/// The custom theme editor of one slot: its name, its eight colours, the
/// variant it was copied from and the reset back to it.
///
/// Everything the editor changes lands in the draft and saves with the page's
/// own commit, so a dragged colour repaints every window live and saves once
/// on release. The editor follows the current look like the other settings
/// cards; only when the colours being picked would make its own labels
/// unreadable does it swap in [`theme::editor_palette`]'s fixed fallback, so
/// it stays readable even when a set collapses the theme around it.
fn render_custom_theme_editor(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState, slot: usize) {
    let live = &state.settings.application_settings;
    let name_path: &'static str = form::CUSTOM_THEME_NAME_PATHS[slot];
    // The slot as the draft holds it: what the editor shows and edits.
    let mut draft_theme = app
        .settings_draft
        .application_settings
        .custom_themes
        .get(slot)
        .cloned()
        .unwrap_or_default();
    let mut colors = draft_theme.base_colors();
    let mut dirty = false;

    // The editor's own frame and text colours: the live palette while its
    // labels hold the contrast floor, the fixed readable fallback otherwise;
    // the visuals swap below paints the widgets with the same set.
    let live_palette = theme::Palette::of(ui.ctx());
    let ed = theme::editor_palette(&live_palette);
    let saved_visuals = ui.ctx().style().visuals.clone();
    let fallback_visuals = theme::editor_visuals(&ed);
    if ed != live_palette {
        // Only a fallback swaps: a look that reads is drawn with the page's
        // own visuals, like every other settings card. The context swap covers
        // the popups and tooltips opened from the ctx.
        ui.ctx()
            .all_styles_mut(|style| style.visuals = fallback_visuals.clone());
    }

    ui.add_space(10.0);
    egui::Frame::new()
        .fill(ed.card)
        .stroke(ed.border_stroke())
        .corner_radius(theme::CORNER_RADIUS)
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            // The frame's content Ui inherited the page's style at creation;
            // set the editor's set here, before the first widget, so this Ui
            // and every child it creates draw with it. In follow mode that is
            // the page's own visuals already.
            ui.style_mut().visuals = fallback_visuals.clone();
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new("Custom Theme")
                    .strong()
                    .color(ed.strong)
                    .size(15.0),
            );
            ui.add_space(4.0);

            // The name, typed through the page's text-field rules: it reaches
            // the draft on Save/Enter, never before.
            let live_name = live
                .custom_theme(slot)
                .map(|stored| stored.name.trim().to_string())
                .unwrap_or_default();
            app.text_edits.field(
                ui,
                &format!("custom_theme_name_{slot}"),
                "Theme Name",
                TextSection::Appearance,
                &live_name,
                None,
                name_path,
                form::valid_theme_name,
                false,
                false,
                true,
                None,
                None,
                &mut app.settings_draft,
                &mut app.settings_dirty,
            );

            // The eight colours, one row each like the settings rows above.
            type Getter = fn(&theme::BaseColors) -> egui::Color32;
            type Setter = fn(&mut theme::BaseColors, egui::Color32);
            let rows: [(&str, Getter, Setter); 8] = [
                ("Background:", |c| c.background, |c, v| c.background = v),
                ("Card:", |c| c.card, |c, v| c.card = v),
                ("Text:", |c| c.text, |c, v| c.text = v),
                ("Secondary:", |c| c.secondary, |c, v| c.secondary = v),
                ("Accent:", |c| c.accent, |c, v| c.accent = v),
                ("Good:", |c| c.good, |c, v| c.good = v),
                ("Warning:", |c| c.warning, |c, v| c.warning = v),
                ("Error:", |c| c.error, |c, v| c.error = v),
            ];
            for (label, get, set) in rows {
                let mut value = get(&colors);
                setting_row(ui, label, |ui| {
                    let resp = egui::widgets::color_picker::color_edit_button_srgba(
                        ui,
                        &mut value,
                        egui::widgets::color_picker::Alpha::Opaque,
                    );
                    if resp.changed() {
                        set(&mut colors, value);
                        dirty = true;
                    }
                });
            }

            // Where the slot was copied from, and the reset back to it.
            let copied_label = |cv: &crate::settings::CopiedVariant| {
                format!(
                    "{} ({})",
                    cv.theme.name(),
                    if cv.dark { "Dark" } else { "Light" }
                )
            };
            let mut copy_pick = None;
            setting_row(ui, "Copy from:", |ui| {
                combo(
                    ui,
                    "custom_copy_from",
                    &copied_label(&draft_theme.copied),
                    form::MENU_WIDTH,
                    |ui| {
                        for variant in AppTheme::ALL {
                            for dark in [true, false] {
                                let label = format!(
                                    "{} ({})",
                                    variant.name(),
                                    if dark { "Dark" } else { "Light" }
                                );
                                if ui
                                    .selectable_label(
                                        draft_theme.copied.theme == variant
                                            && draft_theme.copied.dark == dark,
                                        label,
                                    )
                                    .clicked()
                                {
                                    copy_pick = Some((variant, dark));
                                }
                            }
                        }
                    },
                )
            });
            if let Some((variant, dark)) = copy_pick {
                colors = theme::BaseColors::from_builtin(variant, dark);
                dirty = true;
                // The local copy follows at once, so the reset row below
                // compares against the new source in this very frame.
                draft_theme.copied = crate::settings::CopiedVariant {
                    theme: variant,
                    dark,
                };
                if let Some(stored) = app
                    .settings_draft
                    .application_settings
                    .custom_themes
                    .get_mut(slot)
                {
                    stored.copied = draft_theme.copied;
                    stored.store_colors(&colors);
                }
            }

            let copied_colors =
                theme::BaseColors::from_builtin(draft_theme.copied.theme, draft_theme.copied.dark);
            let differs = colors != copied_colors;
            setting_row(ui, "", |ui| {
                let reset = ui.add_enabled(differs, egui::Button::new("Reset to the copied theme"));
                let hover = if differs {
                    format!(
                        "Back to the {} colours it was copied from.",
                        copied_label(&draft_theme.copied)
                    )
                } else {
                    "Already the copied theme's colours".to_string()
                };
                let reset = reset.on_hover_text(hover);
                if differs && reset.clicked() {
                    colors = copied_colors;
                    dirty = true;
                    if let Some(stored) = app
                        .settings_draft
                        .application_settings
                        .custom_themes
                        .get_mut(slot)
                    {
                        stored.store_colors(&colors);
                    }
                }
            });

            // Low contrast warns, never blocks: the pairs a picked set can
            // actually get wrong, each named with its ratio.
            let derived = colors.palette();
            let mut warnings = Vec::new();
            for (pair, a, b, floor) in [
                ("Text on Card", derived.text, derived.card, 4.5),
                ("Secondary on Card", derived.muted, derived.card, 3.0),
                ("Accent on Background", derived.accent, derived.surface, 3.0),
            ] {
                let ratio = theme::contrast(a, b);
                if ratio < floor {
                    warnings.push(format!("{pair} {ratio:.1}:1"));
                }
            }
            if !warnings.is_empty() {
                ui.colored_label(
                    theme::readable_on(&ed, ed.warning, ed.card, 4.5),
                    format!("Low contrast: {}.", warnings.join(", ")),
                );
            }
        });

    // The rest of the page keeps the theme it had.
    ui.ctx()
        .all_styles_mut(|style| style.visuals = saved_visuals.clone());

    if dirty {
        if let Some(stored) = app
            .settings_draft
            .application_settings
            .custom_themes
            .get_mut(slot)
        {
            stored.store_colors(&colors);
        }
        app.settings_dirty = true;
        // Every window repaints with the new colours while the drag goes on.
        ui.ctx().request_repaint();
    }
}

/// "Restore Default Settings", in the row with Export and Import: a second
/// confirming click, as it has always been. It keeps the link data and the
/// known devices, and is not undoable.
fn render_restore_defaults(app: &mut AppShell, ui: &mut egui::Ui) {
    if app.confirm_restore_defaults {
        if ui
            .add_sized(
                egui::vec2(200.0, 32.0),
                egui::Button::new(
                    egui::RichText::new("Confirm Restore Defaults")
                        .color(theme::on_status(ui.ctx(), theme::error(ui.ctx())))
                        .strong(),
                )
                .fill(theme::error(ui.ctx())),
            )
            .clicked()
        {
            let restored = app.ctx.get_settings().restored_defaults();
            // Again under the lock: the driver may just be storing link data.
            app.ctx.update_settings(|s| *s = s.restored_defaults());
            let next_scale = restored.application_settings.clamped_ui_scale_percent();
            app.settings_draft = restored;
            app.settings_dirty = false;
            theme::sync_zoom_factor(ui.ctx(), next_scale);
            app.confirm_restore_defaults = false;
            app.undo = None;
            app.ctx.show_snackbar(
                "Default settings restored. If you use Wi-Fi, enter your Wi-Fi details again.",
                3,
            );
        }
        if ui
            .add_sized(egui::vec2(80.0, 32.0), egui::Button::new("Cancel"))
            .clicked()
        {
            app.confirm_restore_defaults = false;
        }
    } else if ui
        .add_sized(
            egui::vec2(200.0, 32.0),
            egui::Button::new("Restore Default Settings"),
        )
        .on_hover_text(
            "Reset all settings to defaults while keeping your saved Wi-Fi and account details",
        )
        .clicked()
    {
        app.confirm_restore_defaults = true;
    }
}

/// UI scale control: the current percentage is a button that opens a small
/// popup with a 5%-step slider (70..=200); Apply sets and saves it live.
fn render_zoom_row(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let open_id = egui::Id::new("settings_zoom_popup_open");
    let pending_id = egui::Id::new("settings_zoom_popup_pending");
    let ctx = ui.ctx().clone();
    let scale = state
        .settings
        .application_settings
        .clamped_ui_scale_percent();

    let (btn_resp, slot) = setting_row(ui, "App Zoom:", |ui| {
        ui.add(
            egui::Button::new(egui::RichText::new(format!("{scale}%")).strong())
                .min_size(egui::vec2(64.0, form::ROW_HEIGHT)),
        )
        .on_hover_text("Open the UI scale slider")
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/UiScalePercent"],
        "%",
    );
    let btn_rect = btn_resp.rect;
    if btn_resp.clicked() {
        let was_open = ctx.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
        ctx.data_mut(|d| {
            d.insert_temp(open_id, !was_open);
            if !was_open {
                d.insert_temp(pending_id, scale as f32);
            }
        });
    }

    if !ctx.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false) {
        return;
    }
    let mut pending = ctx
        .data(|d| d.get_temp::<f32>(pending_id))
        .unwrap_or(scale as f32);
    let mut close_popup = false;
    let popup_w = 290.0;
    let screen = ctx.screen_rect();
    let anchor_x = btn_rect.min.x.clamp(
        screen.min.x + 8.0,
        (screen.max.x - popup_w - 8.0).max(screen.min.x + 8.0),
    );
    let win = egui::Window::new("UI Scale")
        .id(egui::Id::new("settings_zoom_scale_popup"))
        .anchor(
            egui::Align2::LEFT_TOP,
            egui::vec2(anchor_x, btn_rect.max.y + 6.0),
        )
        .resizable(false)
        .collapsible(false)
        .title_bar(false)
        .show(&ctx, |ui| {
            ui.set_width(popup_w - 24.0);
            ui.add(
                egui::Slider::new(&mut pending, 70.0..=200.0)
                    .step_by(5.0)
                    .fixed_decimals(0)
                    .suffix("%")
                    .text("UI scale"),
            );
            ui.horizontal_wrapped(|ui| {
                ui.add_space(2.0);
                if ui.button("Cancel").clicked() {
                    close_popup = true;
                }
                if ui
                    .button("Reset (100%)")
                    .on_hover_text("Set the slider back to 100%")
                    .clicked()
                {
                    pending = 100.0;
                }
                ui.add_space(10.0);
                if ui.add(theme::accent_button(&ctx, "Apply")).clicked() {
                    let next = (pending.round() as u32).clamp(70, 200);
                    change_with_undo(app, |s| s.application_settings.ui_scale_percent = next);
                    theme::sync_zoom_factor(&ctx, next);
                    close_popup = true;
                }
            });
        });
    ctx.data_mut(|d| d.insert_temp(pending_id, pending));

    // Close on any press outside the popup (and outside the trigger button).
    let popup_rect = win.as_ref().map(|ir| ir.response.rect);
    if ctx.input(|i| i.pointer.any_pressed()) {
        let ptr = ctx
            .pointer_interact_pos()
            .unwrap_or_else(|| egui::pos2(f32::NEG_INFINITY, 0.0));
        let inside_popup = popup_rect.is_some_and(|r| r.contains(ptr));
        if !inside_popup && !btn_rect.contains(ptr) {
            close_popup = true;
        }
    }
    if close_popup {
        ctx.data_mut(|d| d.insert_temp(open_id, false));
    }
}

fn render_tablet(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    if let Some(runtime) = crate::web::current() {
        runtime.set_section_open(true);
    }
    let live = &state.settings.web;
    let status = crate::web::desktop_status(live.enabled, live.port);

    // A phone-triggered update left the page running for this run even though
    // the saved setting is off (K3): say so where the setting is, and offer
    // the one-click way out. The saved settings themselves are untouched.
    if let Some(override_) = app.ctx.web_override() {
        let mut turn_off = false;
        setting_row(ui, "", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "On for this run, after an update from the phone (port {}).",
                    override_.port
                ));
                turn_off = ui.button("Turn Off").clicked();
            });
        });
        if turn_off {
            app.ctx.send(crate::state::BackendCommand::ClearWebOverride);
        }
        note(
            ui,
            "The page runs once more on the port the phone update used; the saved setting \
             below is unchanged.",
        );
    }

    let mut enabled = app.settings_draft.web.enabled;
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(&mut enabled, "Enable Phone & Tablet Page")
            .on_hover_text(
                "Serves a simple control page to phones and tablets on the same \
                 home network. Off: no listener and no web work.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    app.settings_draft.web.enabled = enabled;
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Web/Enabled"],
        "",
    );

    // The read-only Status API's own switch: its two addresses need no
    // pairing and carry nothing personal, so the page's own settings page —
    // not a phone — decides whether they exist.
    let mut status_api = app.settings_draft.web.status_api;
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(&mut status_api, "Status API (no login)")
            .on_hover_text(
                "A read-only feed for other apps on your network: the state of \
                 the simulator, the launch monitor and putting, and the last \
                 shot. No pairing, no login and nothing personal in it. Only \
                 served while the page itself is on. The addresses and fields \
                 are described in the Help page \"Status API\".",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    app.settings_draft.web.status_api = status_api;
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Web/StatusApi"],
        "",
    );
    // `Web.StatusApiIntervalMs` has no row: hidden since the stream is
    // event-driven (58c5342); it only sets the backup timer. The key stays in
    // Settings.json, in the draft copy and in the section restore.
    note(
        ui,
        "Read-only, local to your network, and never a secret: any app there \
         can read it without an account. The page above is the only door — \
         with the page off, these addresses do not exist.",
    );
    // The two addresses, with the page's own scheme and the address the
    // pairing code's QR uses below — the "Page Address:" pick, not blindly
    // the first one. Plain text while the page or the Status API is off:
    // nothing serves them then, so there is nothing to click.
    {
        let show_http = ui
            .data(|d| d.get_temp::<bool>(egui::Id::new("web-use-http")))
            .unwrap_or(false);
        let scheme = if live.tls == WebTlsMode::HttpOnly
            || (live.tls == WebTlsMode::HttpsFallback && show_http)
        {
            "http"
        } else {
            "https"
        };
        let picked = ui
            .ctx()
            .data(|d| d.get_temp::<usize>(egui::Id::new("web-qr-address")))
            .unwrap_or(0);
        let host = match picked {
            0 => status.addresses.first(),
            n => status
                .addresses
                .get(n - 1)
                .or_else(|| status.addresses.first()),
        }
        .map(|a| a.host.as_str());
        render_status_api_addresses(
            ui,
            &app.ctx.logger,
            scheme,
            &status,
            host,
            app.settings_draft.web.status_api && live.enabled,
        );
    }

    // The hotkey remote's own main switch: the very setting the Remote
    // layouts editor's "Enabled" switch writes (`Remote.Enabled`), written
    // the same way, straight to the live settings, never through the draft.
    let remote_on = state.settings.remote.enabled;
    let (_, _slot) = check_row(ui, |ui| {
        let mut on = remote_on;
        if ui
            .checkbox(&mut on, "Enable Remote Hotkeys")
            .on_hover_text(
                "Lets the phone or tablet page press the simulator's own keys. The same \
                 switch as Enabled in the Remote layouts editor.",
            )
            .changed()
        {
            change_with_undo(app, |s| s.remote.enabled = on);
        }
    });

    let mut port = u64::from(app.settings_draft.web.port);
    let (_, slot) = setting_row(ui, "Port:", |ui| {
        form::u64_drag(ui, &mut port, 1..=65535, "", &mut app.settings_dirty);
    });
    app.settings_draft.web.port = port as u16;
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Web/Port"],
        "",
    );
    note(ui, "Only devices on your home network can open this page.");
    if let Some(error) = &status.error {
        ui.colored_label(theme::error(ui.ctx()), error);
    }

    // The connection choice (ITEM I): one port, either scheme. The choice
    // is desktop-only; the phone never changes it.
    let mode_pick = app.settings_draft.web.tls;
    let mut picked_mode = mode_pick;
    let (_, slot) = setting_row(ui, "Connection:", |ui| {
        egui::ComboBox::from_id_salt("web-tls-mode")
            .selected_text(picked_mode.label())
            .show_ui(ui, |ui| {
                for candidate in WebTlsMode::ALL {
                    if ui
                        .selectable_label(picked_mode == candidate, candidate.label())
                        .clicked()
                    {
                        picked_mode = candidate;
                    }
                }
            });
    });
    app.settings_draft.web.tls = picked_mode;
    if picked_mode != mode_pick {
        // The draft alone saves nothing: commit_draft returns early while
        // the app is not dirty, so the pick would never be saved or applied
        // and the next draft sync would revert it. Every other dropdown on
        // this page sets the flag with its change.
        app.settings_dirty = true;
    }
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Web/Tls"],
        "",
    );
    note(
        ui,
        "Your browser will warn about the certificate once. That is expected:          the app makes its own.",
    );
    if let Some(warning) = &status.tls_warning {
        ui.colored_label(theme::warn(ui.ctx()), warning);
    }
    if picked_mode == WebTlsMode::HttpsFallback {
        // With the fallback, the shown link and QR can be the plain one for
        // a bookmark that must keep working; the same one-time pairing code
        // rules apply either way.
        let show_http = ui
            .data(|d| d.get_temp::<bool>(egui::Id::new("web-use-http")))
            .unwrap_or(false);
        let label = if show_http {
            "Show the HTTPS link instead"
        } else {
            "Use HTTP instead"
        };
        if ui.button(label).clicked() {
            ui.data_mut(|d| {
                d.insert_temp(egui::Id::new("web-use-http"), !show_http);
            });
        }
    }
    if let Some(fingerprint) = &status.tls_fingerprint {
        let show_fingerprint = ui
            .data(|d| d.get_temp::<bool>(egui::Id::new("web-show-fingerprint")))
            .unwrap_or(false);
        setting_row(ui, "Certificate:", |ui| {
            let label = if show_fingerprint {
                "Hide the fingerprint"
            } else {
                "Show the fingerprint"
            };
            if ui.button(label).clicked() {
                ui.data_mut(|d| {
                    d.insert_temp(egui::Id::new("web-show-fingerprint"), !show_fingerprint);
                });
            }
            if show_fingerprint {
                ui.weak(
                    egui::RichText::new(fingerprint.clone())
                        .monospace()
                        .size(12.0),
                );
            }
        });
    }

    if live.enabled {
        if let Some(code) = &status.pairing_code {
            // The address the QR and the text under it use. "Auto" follows
            // the ranking (default route first); picking one is not stored.
            if status.addresses.len() > 1 {
                let mut chosen = ui.ctx().data_mut(|d| {
                    *d.get_temp::<usize>(egui::Id::new("web-qr-address"))
                        .get_or_insert(0)
                });
                if chosen > status.addresses.len() {
                    chosen = 0;
                }
                setting_row(ui, "Page Address:", |ui| {
                    egui::ComboBox::from_id_salt("web-qr-address")
                        .selected_text(if chosen == 0 {
                            "Auto (best)".to_string()
                        } else {
                            format!(
                                "{} ({})",
                                status.addresses[chosen - 1].host,
                                status.addresses[chosen - 1].adapter
                            )
                        })
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(chosen == 0, "Auto (best)").clicked() {
                                chosen = 0;
                            }
                            for (i, address) in status.addresses.iter().enumerate() {
                                if ui
                                    .selectable_label(
                                        chosen == i + 1,
                                        format!("{} ({})", address.host, address.adapter),
                                    )
                                    .clicked()
                                {
                                    chosen = i + 1;
                                }
                            }
                        });
                });
                ui.ctx()
                    .data_mut(|d| d.insert_temp(egui::Id::new("web-qr-address"), chosen));
            }
            let picked = ui
                .ctx()
                .data(|d| d.get_temp::<usize>(egui::Id::new("web-qr-address")));
            let host = match picked.unwrap_or(0) {
                0 => status.addresses.first().map(|a| a.host.clone()),
                n => status.addresses.get(n - 1).map(|a| a.host.clone()),
            };
            let show_http = ui
                .data(|d| d.get_temp::<bool>(egui::Id::new("web-use-http")))
                .unwrap_or(false);
            let scheme = if live.tls == WebTlsMode::HttpOnly
                || (live.tls == WebTlsMode::HttpsFallback && show_http)
            {
                "http"
            } else {
                "https"
            };
            match tablet_pair_url(&status, code, host.as_deref(), scheme) {
                Some(url) => {
                    let url_without_code = format!(
                        "{scheme}://{}:{}",
                        host.clone().unwrap_or_default(),
                        status.port
                    );
                    setting_row(ui, "Pairing Code:", |ui| {
                        ui.strong(egui::RichText::new(code).monospace().size(18.0));
                    });
                    note(
                        ui,
                        "Scan the QR or type the code on the phone or tablet. It lasts 5 \
                         minutes and works once; this page replaces it while it is open.",
                    );
                    ui.add_space(6.0);
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            ui.strong("QR Code");
                            ui.weak("Scanning opens the page with the code filled in.");
                            if let Some(texture) = tablet_qr(app, ui.ctx(), &url) {
                                ui.add(
                                    egui::Image::from_texture(texture)
                                        .fit_to_exact_size(egui::vec2(132.0, 132.0)),
                                );
                            } else {
                                ui.weak("The QR cannot be shown.");
                            }
                            // The same page without the code, as text: typed
                            // instead of scanned, the code goes in the field.
                            ui.add_space(4.0);
                            ui.weak(format!("  {url_without_code}"));
                        });
                    });
                }
                // Never a loopback QR: with no LAN address the page cannot
                // be reached from a phone at all, so say that instead.
                None => note(ui, "No local address was found; connect a network first."),
            }
            ui.add_space(6.0);
            if !status.addresses.is_empty() {
                note(ui, "Open one of these on the phone or tablet:");
                for address in &status.addresses {
                    note(
                        ui,
                        &format!(
                            "  {scheme}://{}:{}  ({})",
                            address.host, status.port, address.adapter
                        ),
                    );
                }
            }
        } else {
            note(ui, "The pairing code appears when the page is running.");
        }

        // Windows only: point the user at the Firewall and certificate prompt
        // without changing system state or adding buttons.
        #[cfg(target_os = "windows")]
        note(
            ui,
            "Phone can't connect? Allow MLM2PRO-BT-APP through Windows Firewall \
             (Private networks), and if the phone warns about the certificate \
             choose Advanced → Proceed, or switch to HTTP.",
        );

        // Linux only: the firewall the page may sit behind, and the one
        // click that allows the home network through it. Windows and macOS
        // ask the user themselves, so nothing is offered here.
        #[cfg(target_os = "linux")]
        render_firewall_row(ui, status.port, &status.addresses);

        setting_row(ui, "Paired Devices:", |ui| {
            ui.label(if status.paired.is_empty() {
                "None yet.".to_string()
            } else {
                status.paired.len().to_string()
            });
        });
        // One 32px row per device, like every other settings row: the kind and
        // last-seen at the left, the name box and the Forget button right, so
        // all the Forget buttons line up in one column.
        for device in &status.paired {
            let key = egui::Id::new(("web-device-name", device.id.clone()));
            let kind = match device.kind.as_str() {
                "iphone" => "iPhone",
                "ipad" => "iPad",
                "android" => "Android",
                _ => "Computer",
            };
            let label = format!("{} · {}", kind, last_seen_text(device.last_seen));
            let (forget, _slot) = setting_row(ui, &label, |ui| {
                let mut draft = ui
                    .data_mut(|d| {
                        d.get_temp::<String>(key)
                            .unwrap_or_else(|| device.name.clone())
                    })
                    .clone();
                let response = ui.add_sized(
                    egui::vec2(170.0, form::ROW_HEIGHT),
                    egui::TextEdit::singleline(&mut draft).hint_text("Name this device"),
                );
                ui.data_mut(|d| d.insert_temp(key, draft.clone()));
                let commit = response.lost_focus()
                    || (response.changed() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                if commit && draft != device.name {
                    if let Some(runtime) = crate::web::current() {
                        runtime.set_device_name(&device.id, &draft);
                    }
                }
                // Right-to-left row: the Forget button sits right of the box,
                // at a fixed width, so the column stays aligned.
                ui.add_sized(
                    egui::vec2(74.0, form::ROW_HEIGHT),
                    egui::Button::new("Forget"),
                )
                .on_hover_text("Closes only this device's streams")
            });
            if forget.clicked() {
                if let Some(runtime) = crate::web::current() {
                    runtime.forget_device(&device.id);
                }
            }
        }
        if app.tablet_forget_confirm {
            setting_row(ui, "", |ui| {
                if ui
                    .add_sized(
                        egui::vec2(200.0, form::ROW_HEIGHT),
                        egui::Button::new(
                            egui::RichText::new("Confirm Forget All Devices")
                                .color(theme::on_status(ui.ctx(), theme::error(ui.ctx())))
                                .strong(),
                        )
                        .fill(theme::error(ui.ctx())),
                    )
                    .clicked()
                {
                    if let Some(runtime) = crate::web::current() {
                        runtime.forget_all();
                    }
                    app.tablet_forget_confirm = false;
                }
            });
            if ui.button("Cancel").clicked() {
                app.tablet_forget_confirm = false;
            }
        } else if ui
            .add_enabled(
                !status.paired.is_empty(),
                egui::Button::new("Forget All Devices"),
            )
            .on_hover_text("Closes every paired phone and tablet at once")
            .clicked()
        {
            app.tablet_forget_confirm = true;
        }
    } else {
        app.tablet_forget_confirm = false;
        note(ui, "Turn it on to pair a phone or tablet.");
    }
}

/// The two Status API URLs: clickable theme-coloured links on `host` — the
/// address the page's QR uses, the "Page Address:" pick — routed through
/// `crate::external::open_url`, and only while `active` (the page and the
/// Status API both on): with either off nothing serves them, so there is
/// nothing to click and they are plain non-clickable weak text. Without a
/// known LAN address they are the `<this computer>` placeholder, plain text
/// whether on or off.
fn render_status_api_addresses(
    ui: &mut egui::Ui,
    logger: &crate::logger::AppLogger,
    scheme: &str,
    status: &crate::web::DesktopStatus,
    host: Option<&str>,
    active: bool,
) {
    for suffix in ["/api/v1/status", "/api/v1/stream"] {
        let url = match host {
            Some(host) => format!("{scheme}://{host}:{}{suffix}", status.port),
            None => format!("{scheme}://<this computer>:{}{suffix}", status.port),
        };
        let text = egui::RichText::new(&url).monospace().size(12.0);
        if active && host.is_some() {
            if ui.link(text).on_hover_text(&url).clicked() {
                let _ = crate::external::open_url(Some(logger), &url);
            }
        } else {
            ui.weak(text);
        }
    }
}

/// "seen just now", "seen 5 min ago", … then the date.
fn last_seen_text(unix: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ago = now.saturating_sub(unix);
    if ago < 60 {
        "seen just now".to_string()
    } else if ago < 3600 {
        format!("seen {} min ago", ago / 60)
    } else if ago < 86_400 {
        format!("seen {} h ago", ago / 3600)
    } else {
        let when = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(unix);
        chrono::DateTime::<chrono::Local>::from(when)
            .format("seen %Y-%m-%d %H:%M")
            .to_string()
    }
}

/// The page address the QR encodes, or None when there is no LAN address to
/// encode: a loopback QR would send the phone to itself, so the settings
/// section says so instead of drawing one.
fn tablet_pair_url(
    status: &crate::web::DesktopStatus,
    code: &str,
    host: Option<&str>,
    scheme: &str,
) -> Option<String> {
    let host = host.or_else(|| status.addresses.first().map(|a| a.host.as_str()))?;
    Some(crate::web::net::pair_url_for_host(
        host,
        status.port,
        code,
        scheme,
    ))
}

/// The Linux firewall row of the Phone & Tablet Page section: read-only
/// detection of ufw and firewalld, and the one click that allows the home
/// network through. Nothing here ever runs without the click, and the
/// command module keeps every spawn behind a fake-able runner so tests and
/// GUI runs never reach the real firewall.
#[cfg(target_os = "linux")]
fn render_firewall_row(ui: &mut egui::Ui, port: u16, addresses: &[crate::web::AddressInfo]) {
    use crate::web::firewall;
    // The same address the QR encodes, so the rule scopes the network the
    // phone actually arrives on.
    let picked = ui
        .ctx()
        .data(|d| d.get_temp::<usize>(egui::Id::new("web-qr-address")))
        .unwrap_or(0);
    let host = match picked {
        0 => addresses.first(),
        n => addresses.get(n - 1).or_else(|| addresses.first()),
    }
    .map(|a| a.host.as_str());
    let scope = host.and_then(crate::web::net::subnet_of);
    let status = firewall::status(port, scope.as_ref().map(|(subnet, _)| subnet.as_str()));
    if firewall::detecting() {
        // A background detection is running or landing: keep repainting so
        // the row shows the answer without another click. The detection
        // never runs on this thread, so the window never freezes on it.
        ui.ctx().request_repaint();
    }
    let Some(status) = status else {
        note(ui, "Checking the firewall…");
        return;
    };
    let Some(kind) = status.firewall else {
        return; // No firewall on this machine: nothing to say.
    };
    match status.rule {
        firewall::RuleState::Ours => {
            note(ui, &format!("Allowed on the firewall ({}).", kind.name()));
            if let Some((subnet, prefix)) = &scope {
                if let Some(commands) = firewall::remove_commands(kind, subnet, *prefix, port) {
                    firewall_action_row(ui, &commands, "Remove Firewall Rule…");
                }
            }
        }
        firewall::RuleState::Other => {
            note(ui, &format!("A firewall rule already allows port {port}."));
        }
        firewall::RuleState::Absent | firewall::RuleState::Unknown => {
            note(
                ui,
                &format!(
                    "The firewall ({}) may block phones and tablets.",
                    kind.name()
                ),
            );
            if let Some((subnet, prefix)) = &scope {
                if let Some(commands) = firewall::allow_commands(kind, subnet, *prefix, port) {
                    firewall_action_row(ui, &commands, "Allow on Firewall…");
                }
            }
        }
    }
}

/// The Allow/Remove button plus the exact command and its Copy button, on
/// the row's weak line the outcome lands while the worker runs.
#[cfg(target_os = "linux")]
fn firewall_action_row(ui: &mut egui::Ui, commands: &[(Vec<String>, String)], label: &str) {
    use crate::web::firewall;
    if firewall::pending() {
        // The worker is at the password prompt; keep the row repainting so
        // the outcome lands without another click.
        ui.ctx().request_repaint();
        note(ui, "Asking for the password…");
        return;
    }
    if let Some(outcome) = firewall::last_action() {
        note(ui, &outcome);
    }
    let display = commands
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join(" && ");
    setting_row(ui, "", |ui| {
        let allow = ui.add_sized(
            egui::vec2(180.0, form::ROW_HEIGHT),
            egui::Button::new(label),
        );
        let allow_clicked = allow.clicked();
        allow.on_hover_text(
            "Asks for the administrator password, then allows only the home \
             network on this one port. Nothing runs until this is clicked.",
        );
        if allow_clicked {
            firewall::run_on_worker(commands.to_vec());
        }
        if ui
            .add_sized(
                egui::vec2(60.0, form::ROW_HEIGHT),
                egui::Button::new("Copy"),
            )
            .clicked()
        {
            ui.ctx().copy_text(display.clone());
        }
    });
    note(ui, &display);
}

fn tablet_qr<'a>(
    app: &'a mut AppShell,
    ctx: &egui::Context,
    url: &str,
) -> Option<&'a egui::TextureHandle> {
    let key = url.to_string();
    if app.web_qr_key.as_ref() != Some(&key) {
        let code = crate::web::qr_code(url)?;
        let scale = 4_usize;
        let quiet = 4_usize;
        let size = (code.width() + quiet * 2) * scale;
        let mut pixels = vec![theme::QR_BACKGROUND; size * size];
        for y in 0..code.width() {
            for x in 0..code.width() {
                if code[(x, y)] == qrcode::Color::Dark {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let px = (x + quiet) * scale + dx;
                            let py = (y + quiet) * scale + dy;
                            pixels[py * size + px] = theme::QR_MODULE;
                        }
                    }
                }
            }
        }
        let image = egui::ColorImage {
            size: [size, size],
            pixels,
        };
        let texture = ctx.load_texture("tablet_pairing_qr", image, egui::TextureOptions::LINEAR);
        app.web_qr = Some(texture);
        app.web_qr_key = Some(key);
    }
    app.web_qr.as_ref()
}

fn render_log_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let level_label = format!("{:?}", app.settings_draft.application_settings.log_level);
    let (_, slot) = setting_row(ui, "Log Level:", |ui| {
        combo(ui, "log_level", &level_label, form::MENU_WIDTH, |ui| {
            for option in [
                LogLevel::Error,
                LogLevel::Warning,
                LogLevel::Info,
                LogLevel::Debug,
                LogLevel::Trace,
            ] {
                let level = &mut app.settings_draft.application_settings.log_level;
                if ui
                    .selectable_value(level, option, format!("{option:?}"))
                    .changed()
                {
                    app.settings_dirty = true;
                }
            }
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/LogLevel"],
        "",
    );
    let rotate = app
        .settings_draft
        .application_settings
        .rotate_log_on_startup;
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app
                    .settings_draft
                    .application_settings
                    .rotate_log_on_startup,
                "Clear Log File on Startup",
            )
            .on_hover_text(
                "Starts a clean log file each time you open the app. If Backup is \
                 enabled below, the previous log is archived first.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/RotateLogOnStartup"],
        "",
    );
    ui.add_enabled_ui(rotate, |ui| {
        let (_, slot) = check_row(ui, |ui| {
            if ui
                .checkbox(
                    &mut app.settings_draft.application_settings.backup_log_on_rotate,
                    "Keep Backup of Previous Log File",
                )
                .on_hover_text(
                    "Saves a timestamped copy of your previous log file instead of \
                     deleting it.",
                )
                .changed()
            {
                app.settings_dirty = true;
            }
        });
        restore_in(
            ui,
            slot,
            &app.ctx,
            &state.settings,
            &mut app.settings_json,
            &mut app.settings_draft,
            &mut app.undo,
            &["/ApplicationSettings/BackupLogOnRotate"],
            "",
        );
    });
    note(ui, "Applies when the app starts");
}

/// The Diagnostics page's "Shot files" card: the one file-keeping switch.
/// The row moved here from the Rapsodo drivers' "Shot Videos" section —
/// keeping the unit's zip is an inspection aid, and the Diagnostics page is
/// where an inspection aid belongs. Same key (`Video.SaveImpactZip`), same
/// behaviour: on, the zip is saved beside the shot's clips; off, the temp
/// file is deleted as before.
fn render_shot_files_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.save_impact_zip,
                "Keep the unit's shot zip files",
            )
            .on_hover_text(
                "Keeps the unit's impact-data zip next to each shot's videos, \
                 for inspection. Off saves space; on, each shot downloads one \
                 more file after its videos.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/SaveImpactZip"],
        "",
    );
    note(
        ui,
        "Only Rapsodo units deliver the zip: it holds the Impact Vision \
         frames and the shot's own data.",
    );
}

fn render_tools_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // Right: Debug Console window (same window the top bar used to open).
    let debug_label = if app.show_debug_console {
        "Close Debug Console"
    } else {
        "Open Debug Console"
    };
    let mut debug_resp = None;
    setting_row(ui, "", |ui| {
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            debug_resp = Some(
                ui.add(
                    egui::Button::new(egui::RichText::new(debug_label).strong())
                        .min_size(egui::vec2(0.0, form::ROW_HEIGHT)),
                )
                .on_hover_text(
                    "Click to toggle the Debug Console window;\n\
                     hold 1s or ui-click for Advanced Debug",
                ),
            );
        });
    });
    let debug_resp = debug_resp.expect("the row ran");
    let primary_down = ui.input(|i| i.pointer.primary_down());
    if (primary_down || !debug_resp.is_pointer_button_down_on())
        && app
            .debug_hold
            .update(&debug_resp, std::time::Duration::from_secs(1))
    {
        app.debug_hold_suppress_click = true;
        if let Some(open) = app.monitor_panel.debug_tool_open() {
            *open = true;
        }
    }
    if debug_resp.clicked() {
        if !std::mem::take(&mut app.debug_hold_suppress_click) {
            app.show_debug_console = !app.show_debug_console;
        }
    } else if !debug_resp.is_pointer_button_down_on() {
        app.debug_hold_suppress_click = false;
    }
    if debug_resp.secondary_clicked() {
        if let Some(open) = app.monitor_panel.debug_tool_open() {
            *open = !*open;
        }
    }
    note(ui, "Opens the live app log in its own window.");
    setting_row(ui, "", |ui| {
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            log_export_window::button(app, ui);
        });
    });
    let tester = setting_row(ui, "", |ui| {
        let mut clicked = false;
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            clicked = ui
                .add(
                    egui::Button::new(egui::RichText::new("Open OpenConnect Tester").strong())
                        .min_size(egui::vec2(0.0, form::ROW_HEIGHT)),
                )
                .clicked();
        });
        clicked
    })
    .0;
    if tester {
        app.open_tester(ui.ctx());
    }
    note(
        ui,
        "Stand-in for the simulator in its own window: pick a club and see every \
         shot the app sends.",
    );
    let popup = setting_row(ui, "", |ui| {
        let mut clicked = false;
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            clicked = ui
                .add(
                    egui::Button::new(egui::RichText::new("Test Last Shot as Popup").strong())
                        .min_size(egui::vec2(0.0, form::ROW_HEIGHT)),
                )
                .clicked();
        });
        clicked
    })
    .0;
    if popup {
        let mut shots = state.shot_store.iter();
        match shots.find(|shot| shot.video_count() > 0) {
            Some(shot) => app.open_replay_popup(shot, state),
            None => app
                .ctx
                .show_snackbar("There is no shot with a video yet.", 3),
        }
    }
    note(
        ui,
        "Plays the newest shot video in the popup, as after a real shot.",
    );
}

const SPLIT_PACKETS_HINT: &str =
    "Sends the ball data right away, so the ball flies without delay. The club data follows in a \
     second packet with the same shot number as soon as the launch monitor has it. Off: the shot \
     waits up to 3.5 seconds for the club data. Confirmed on GSPro and Pureplay Connect; not \
     tested on Custom and the built-in tester. A simulator that ignores the second packet loses \
     the club data; if club data goes missing, turn this off. The MLM2PRO over Wi-Fi and USB, \
     the MLM2XPRO and Square Golf shots use this switch.";
/// The four simulators whose docs never mention a club-only second packet:
/// their switch is untested, off by default.
const SPLIT_UNTESTED_HINT: &str =
    "This simulator has its own split-packets switch, off by default: its docs do not mention a \
     club-only second packet, so it is untested. On: the ball data goes right away and the club \
     data follows in a second packet with the same shot number. A simulator that ignores the \
     second packet loses the club data; if club data goes missing, turn this off.";
const SPLIT_PUREPLAY_HINT: &str =
    "Pureplay (OpenConnect) has its own split-packets switch, off by default. The app's Pureplay \
     wire can send the club data as its own frame, so this one is confirmed; the product's docs \
     do not mention the club-only second packet, so the switch stays off until a tester has \
     checked it. On: the ball data goes right away and the club data follows with the same shot \
     number.";

/// Which key a "Split Packets" row writes: the main switch — GSPro, Pureplay
/// Connect, Custom/Generic and the tester — or the one of the four
/// simulators whose docs never mention a club-only second packet.
#[derive(Clone, Copy, PartialEq)]
enum SplitKey {
    Main,
    InfiniteTees,
    MuniGolf,
    MaxBogey,
    PureplayOpenConnect,
}

impl SplitKey {
    fn name(self) -> &'static str {
        match self {
            SplitKey::Main => "GSPro / Custom",
            SplitKey::InfiniteTees => "Infinite Tees",
            SplitKey::MuniGolf => "Muni Golf",
            SplitKey::MaxBogey => "MaxBogey",
            SplitKey::PureplayOpenConnect => "Pureplay (OpenConnect)",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            SplitKey::Main => SPLIT_PACKETS_HINT,
            SplitKey::PureplayOpenConnect => SPLIT_PUREPLAY_HINT,
            _ => SPLIT_UNTESTED_HINT,
        }
    }

    fn path(self) -> &'static str {
        match self {
            SplitKey::Main => "/OpenConnect/SplitPackets",
            SplitKey::InfiniteTees => "/OpenConnect/SplitPacketsBySimulator/InfiniteTees",
            SplitKey::MuniGolf => "/OpenConnect/SplitPacketsBySimulator/MuniGolf",
            SplitKey::MaxBogey => "/OpenConnect/SplitPacketsBySimulator/MaxBogey",
            SplitKey::PureplayOpenConnect => {
                "/OpenConnect/SplitPacketsBySimulator/PureplayOpenConnect"
            }
        }
    }

    fn get(self, oc: &crate::settings::OpenConnectSettings) -> bool {
        match self {
            SplitKey::Main => oc.split_packets,
            SplitKey::InfiniteTees => oc.split_packets_by_simulator.infinite_tees,
            SplitKey::MuniGolf => oc.split_packets_by_simulator.muni_golf,
            SplitKey::MaxBogey => oc.split_packets_by_simulator.max_bogey,
            SplitKey::PureplayOpenConnect => oc.split_packets_by_simulator.pureplay_open_connect,
        }
    }

    fn set(self, oc: &mut crate::settings::OpenConnectSettings, value: bool) {
        match self {
            SplitKey::Main => oc.split_packets = value,
            SplitKey::InfiniteTees => oc.split_packets_by_simulator.infinite_tees = value,
            SplitKey::MuniGolf => oc.split_packets_by_simulator.muni_golf = value,
            SplitKey::MaxBogey => oc.split_packets_by_simulator.max_bogey = value,
            SplitKey::PureplayOpenConnect => {
                oc.split_packets_by_simulator.pureplay_open_connect = value
            }
        }
    }
}

/// One "Split Packets" check row with its restore button. A chosen
/// simulator's row reads "Split Packets"; a row of the Auto/Custom group
/// names its simulator. Pretend SGO greys the rows out with the reason
/// below.
fn split_packets_row(
    right: &mut egui::Ui,
    app: &mut AppShell,
    state: &UiState,
    key: SplitKey,
    group: bool,
) {
    let enabled = app.settings_draft.open_connect.supports_split_packets();
    let label = if group {
        format!("Split Packets for {}", key.name())
    } else {
        "Split Packets".to_string()
    };
    let (_, slot) = check_row(right, |ui| {
        let current = key.get(&app.settings_draft.open_connect);
        let mut split = current && enabled;
        if ui
            .add_enabled(enabled, egui::Checkbox::new(&mut split, &label))
            .on_hover_text(key.hint())
            .on_disabled_hover_text(key.hint())
            .changed()
        {
            key.set(&mut app.settings_draft.open_connect, split);
            app.settings_dirty = true;
        }
    });
    restore_in(
        right,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &[key.path()],
        "",
    );
}

/// Whether the "Include ball detected" row shows for the chosen simulator:
/// not for GSPro, Muni Golf and MaxBogey, whose status policy ignores the
/// setting (`status::StatusPolicy`). Auto and the others keep it.
pub(crate) fn include_ball_row_visible(simulator: Simulator) -> bool {
    !matches!(
        simulator,
        Simulator::GsPro | Simulator::MuniGolf | Simulator::MaxBogey
    )
}

/// The club-data wait, under the split rows. It only does something for a
/// simulator that does not split: a choice whose governing switch is on
/// definitely splits, and the row is disabled with the reason. Auto and
/// Custom may find a simulator that does not split, so they stay enabled.
/// OpenAPI status: ready and ball state to every OpenConnect simulator.
fn open_api_status_row(right: &mut egui::Ui, app: &mut AppShell, state: &UiState) {
    let (_, slot) = check_row(right, |ui| {
        let mut on = app.settings_draft.open_connect.open_api_status;
        if ui
            .checkbox(&mut on, "OpenAPI Status")
            .on_hover_text(
                "Tell the simulator when the launch monitor is ready and whether it \
                 sees a ball. Never sent to Pureplay.",
            )
            .changed()
        {
            app.settings_draft.open_connect.open_api_status = on;
            app.settings_dirty = true;
        }
    });
    restore_in(
        right,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/OpenConnect/OpenApiStatus"],
        "",
    );
    // GSPro, Muni Golf and MaxBogey have their own fixed rules (the stored
    // value stays, only the row goes); Auto and the rest keep it.
    if !include_ball_row_visible(app.settings_draft.open_connect.simulator) {
        return;
    }
    // Indented under it; greyed while the status is off.
    let (_, slot) = check_row(right, |ui| {
        ui.add_space(18.0);
        let mut on = app
            .settings_draft
            .open_connect
            .open_api_include_ball_detected;
        let enabled = app.settings_draft.open_connect.open_api_status;
        if ui
            .add_enabled(
                enabled,
                egui::Checkbox::new(&mut on, "Include ball detected"),
            )
            .on_hover_text(
                "Also tell the simulator whether the launch monitor sees a ball. \
                 Off by default: sends only Ready.",
            )
            .changed()
        {
            app.settings_draft
                .open_connect
                .open_api_include_ball_detected = on;
            app.settings_dirty = true;
        }
    });
    restore_in(
        right,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/OpenConnect/OpenApiIncludeBallDetected"],
        "",
    );
}

fn wait_for_club_row(right: &mut egui::Ui, app: &mut AppShell, state: &UiState) {
    const WAIT_HINT: &str = "Off: the shot goes to the simulator immediately; club path and \
        attack angle are shown here only. On: the shot waits up to 3.5 s for them.";
    const SPLIT_REASON: &str = "Split packets send club data separately";
    let (current, definitely_splits) = {
        let oc = &app.settings_draft.open_connect;
        let splits = match oc.simulator {
            Simulator::Auto | Simulator::Custom => false,
            Simulator::GsPro | Simulator::PureplayConnect => oc.split_packets,
            Simulator::InfiniteTees => oc.split_packets_by_simulator.infinite_tees,
            Simulator::MuniGolf => oc.split_packets_by_simulator.muni_golf,
            Simulator::MaxBogey => oc.split_packets_by_simulator.max_bogey,
            Simulator::PureplayOpenConnect => oc.split_packets_by_simulator.pureplay_open_connect,
        };
        (oc.wait_for_club_data, !oc.pretend_sgo && splits)
    };
    let enabled = !definitely_splits;
    let (_, slot) = check_row(right, |ui| {
        let mut wait = current && enabled;
        if ui
            .add_enabled(
                enabled,
                egui::Checkbox::new(&mut wait, "Wait for Club Path"),
            )
            .on_hover_text(WAIT_HINT)
            .on_disabled_hover_text(SPLIT_REASON)
            .changed()
        {
            app.settings_draft.open_connect.wait_for_club_data = wait;
            app.settings_dirty = true;
        }
    });
    restore_in(
        right,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/OpenConnect/WaitForClubData"],
        "",
    );
    if definitely_splits {
        note(right, SPLIT_REASON);
    }
}

fn render_sim_connection_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // The simulator the app connects to. Restore, undo and the Save
    // path all go through the page's standard rows.
    let current_sim = app.settings_draft.open_connect.simulator;
    let mut picked_sim = current_sim;
    let (_, slot) = setting_row(ui, "Simulator:", |ui| {
        combo(
            ui,
            "sim_choice",
            current_sim.label(),
            form::MENU_WIDTH,
            |ui| {
                for option in crate::settings::Simulator::ALL {
                    ui.selectable_value(&mut picked_sim, option, option.label());
                }
            },
        );
    });
    if picked_sim != current_sim {
        // The choice brings what the old Presets buttons used to
        // set: what it remembers (the path and the port), or its
        // defaults the first time. What is in force is remembered
        // for the choice being ui.
        app.settings_draft.apply_simulator(picked_sim);
        app.settings_dirty = true;
    }
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/OpenConnect/Simulator"],
        "",
    );
    // Pureplay's written permission, in plain words, beside the
    // choices it applies to (Pureplay Connect on 9760 and Pureplay
    // (OpenConnect) on 921 — the same simulator).
    if matches!(
        picked_sim,
        crate::settings::Simulator::PureplayConnect
            | crate::settings::Simulator::PureplayOpenConnect
    ) {
        note(
            ui,
            "Works with Pureplay. Shots sent through this app can't be used in \
             Pureplay competitions or tournaments unless Pureplay confirms that in \
             writing. Support for this connection comes from this app's project, not \
             from Pureplay.",
        );
    }
    // The address and the port belong to a named choice and to
    // Custom; Auto looks at every known port and has no address of
    // its own.
    if current_sim != crate::settings::Simulator::Auto {
        let ip = app.settings_draft.open_connect.gs_pro_ip.clone();
        app.text_edits.field(
            ui,
            "sim_ip",
            "Simulator IP Address",
            TextSection::Simulator,
            &ip,
            Some("simulator"),
            "/OpenConnect/GsProIp",
            valid_address,
            false,
            false,
            true,
            None,
            None,
            &mut app.settings_draft,
            &mut app.settings_dirty,
        );
        let port = app.settings_draft.open_connect.gs_pro_port;
        app.text_edits.field(
            ui,
            "sim_port",
            "Simulator Port",
            TextSection::Simulator,
            &port.to_string(),
            Some("simulator"),
            "/OpenConnect/GsProPort",
            valid_port,
            false,
            false,
            true,
            None,
            None,
            &mut app.settings_draft,
            &mut app.settings_dirty,
        );
    } else {
        note(ui, "Simulators on this computer are found by themselves.");
    }
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.open_connect.auto_connect,
                "Connect Automatically",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/OpenConnect/AutoConnect"],
        "",
    );
    // A fixed address is not looked for: the note says what the app
    // does with it instead.
    note(
        ui,
        if crate::open_connect::discovery::searchable(&app.settings_draft.open_connect) {
            "Looks for a simulator on this computer and connects when it finds one."
        } else {
            "Keeps trying this address until it connects."
        },
    );
    // Search Network: the user-started scan of the computer's own
    // networks. A picked result becomes the fixed address and
    // connects with the connection the scan kept.
    crate::ui::network_search::panel(&app.ctx, state, ui);
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.open_connect.tournament_mode,
                "Tournament Mode",
            )
            .on_hover_text("On by default, also after updating")
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/OpenConnect/TournamentMode"],
        "",
    );
    note(
        ui,
        "Tournament Mode is on by default, also after updating. Test shots are off, \
         and values the app makes up are not sent. Launch monitor estimates are still \
         sent outside recorded Pureplay rounds. Tournament Mode only limits what this \
         app sends; it does not make shots valid for Pureplay competitions.",
    );
}

fn render_sim_relay_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.open_connect.enable_api_relay,
                "Enable Connector Relay",
            )
            .on_hover_text("Forward simulator data to another connector app on the relay port.")
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/OpenConnect/EnableApiRelay"],
        "",
    );
    let relay_port = app.settings_draft.open_connect.api_relay_port;
    app.text_edits.field(
        ui,
        "relay_port",
        "Connector Relay Port",
        TextSection::Simulator,
        &relay_port.to_string(),
        None,
        "/OpenConnect/ApiRelayPort",
        valid_port,
        false,
        false,
        true,
        None,
        None,
        &mut app.settings_draft,
        &mut app.settings_dirty,
    );
    let palette = theme::Palette::of(ui.ctx());
    match &state.relay_status {
        RelayStatus::Stopped => {}
        RelayStatus::Starting(port) => {
            note(ui, &format!("Relay starting on port {port}..."));
        }
        RelayStatus::Listening(port) => {
            let text = format!("Relay running on port {port}");
            ui.colored_label(palette.readable(palette.good), text);
        }
        RelayStatus::Failed(reason) => {
            let text = format!("Relay not running: {reason}");
            ui.add(
                egui::Label::new(egui::RichText::new(text).color(palette.readable(palette.error)))
                    .wrap(),
            );
        }
    }
}

/// The Launcher card says what the path row cannot: the program path is
/// remembered per simulator choice, so the choice comes first. The same words
/// ride the Browse button's hover.
const SIM_PATH_NOTE: &str =
    "Each simulator remembers its own program path. Pick the simulator first, then Browse.";

fn render_sim_launch_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.open_connect.auto_start_gs_pro,
                "Launch Simulator Automatically",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/OpenConnect/AutoStartGsPro"],
        "",
    );
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.open_connect.skip_gs_pro_launcher,
                "Skip Simulator Launcher",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/OpenConnect/SkipGsProLauncher"],
        "",
    );
    note(ui, "Applies when the app starts");
    let exe = app.settings_draft.open_connect.gs_pro_exe.clone();
    let browse = app.text_edits.field(
        ui,
        "sim_exe",
        "Simulator Program Path",
        TextSection::Simulator,
        &exe,
        None,
        "/OpenConnect/GsProExe",
        valid_any,
        false,
        app.exe_picker.is_none(),
        true,
        None,
        Some(SIM_PATH_NOTE),
        &mut app.settings_draft,
        &mut app.settings_dirty,
    );
    note(ui, SIM_PATH_NOTE);
    if browse {
        let current = app.settings_draft.open_connect.gs_pro_exe.clone();
        app.exe_picker = open_exe_picker(&current, ui.ctx());
        if app.exe_picker.is_none() {
            app.ctx.show_snackbar("Could not open the file dialog.", 3);
        }
    }
    render_packets_advanced(app, ui, state);
    // The OpenAPI feed status and its "Include ball detected" switch
    // (it sat in the old Behaviour column, right under the club-data
    // wait, and stays on the page rather than behind "Advanced…").
    open_api_status_row(ui, app, state);
}

fn render_sim_packets_rows(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // Split packets: a chosen simulator shows one row for its own
    // value; Auto and Custom show the group, because the simulator
    // that is found decides which switch runs. Pureplay Connect is
    // ui out: its own protocol always takes both packets. Under
    // them, the club-data wait. Pretend SGO turns the split rows
    // off with the reason.
    match app.settings_draft.open_connect.simulator {
        Simulator::Auto | Simulator::Custom => {
            split_packets_row(ui, app, state, SplitKey::Main, true);
            split_packets_row(ui, app, state, SplitKey::InfiniteTees, true);
            split_packets_row(ui, app, state, SplitKey::MuniGolf, true);
            split_packets_row(ui, app, state, SplitKey::MaxBogey, true);
            split_packets_row(ui, app, state, SplitKey::PureplayOpenConnect, true);
        }
        Simulator::GsPro => split_packets_row(ui, app, state, SplitKey::Main, false),
        Simulator::InfiniteTees => split_packets_row(ui, app, state, SplitKey::InfiniteTees, false),
        Simulator::MuniGolf => split_packets_row(ui, app, state, SplitKey::MuniGolf, false),
        Simulator::MaxBogey => split_packets_row(ui, app, state, SplitKey::MaxBogey, false),
        Simulator::PureplayConnect => {}
        Simulator::PureplayOpenConnect => {
            split_packets_row(ui, app, state, SplitKey::PureplayOpenConnect, false)
        }
    }
    wait_for_club_row(ui, app, state);
    if app.settings_draft.open_connect.pretend_sgo {
        note(
            ui,
            "Split packets are not available while pretending to be SquareGolf.",
        );
    }
}

/// Where the split-packets popup is open (the id of its flag).
const PACKETS_POPUP_OPEN: &str = "settings_packets_popup_open";

/// The "Advanced…" row of the Launching card: a button that opens a popup
/// with one switch per packet kind (split packets and the club-path wait).
fn render_packets_advanced(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let open_id = egui::Id::new(PACKETS_POPUP_OPEN);
    let ctx = ui.ctx().clone();
    let (button, _slot) = setting_row(ui, "Packets:", |ui| {
        ui.button("Advanced…").on_hover_text(
            "Split packets and the club-path wait: how the shot data is sent to the \
             simulator.",
        )
    });
    let anchor = button.rect;
    let was_open = ctx.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    if button.clicked() {
        ctx.data_mut(|d| d.insert_temp(open_id, !was_open));
        return;
    }
    if !was_open {
        return;
    }
    let screen = ctx.screen_rect();
    let width = (screen.width() - 16.0).clamp(280.0, 460.0);
    let pos = egui::pos2(
        anchor.min.x.min((screen.max.x - width - 8.0).max(8.0)),
        (anchor.max.y + 6.0).min((screen.max.y - 60.0).max(8.0)),
    );
    let mut closed = false;
    let resp = egui::Area::new(egui::Id::new("settings_packets_popup"))
        .fixed_pos(pos)
        .order(egui::Order::Tooltip)
        .show(&ctx, |ui| {
            egui::Frame::popup(&ctx.style()).show(ui, |ui| {
                ui.set_width(width);
                // The close button in a fresh child rect: a right-to-left row
                // drawn straight in an Area feeds its rect back and grows it.
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 24.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("×").on_hover_text("Close").clicked() {
                                closed = true;
                            }
                        });
                    },
                );
                ui.strong("Packets");
                render_sim_packets_rows(app, ui, state);
            });
        });
    let popup_rect = resp.response.rect;
    let inside = |p: egui::Pos2| popup_rect.contains(p) || anchor.contains(p);
    let outside = ctx.input(|i| {
        if i.key_pressed(egui::Key::Escape) {
            return true;
        }
        i.events.iter().any(|e| match e {
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                ..
            } => !inside(*pos),
            _ => false,
        })
    });
    if closed || outside {
        ctx.data_mut(|d| d.insert_temp(open_id, false));
    }
}

/// The MLM driver the Model row asks for: the chosen model's own. Auto
/// keeps the MLM driver already running (a fresh Auto takes the
/// MLM2PRO's). An MLM2PRO on the V3 firmware is the MLM2PRO driver's like
/// any MLM2PRO: that driver runs its V3 engine itself (`mlm::v3::takeover`), so
/// the MLM2PRO chosen always means the MLM2PRO driver.
pub(super) fn rapsodo_driver_wanted(
    model: RapsodoModel,
    before: LaunchMonitorKind,
) -> LaunchMonitorKind {
    match model.kind() {
        Some(kind) => kind,
        None => match before {
            LaunchMonitorKind::Mlm2Pro | LaunchMonitorKind::Mlm2xPro => before,
            _ => LaunchMonitorKind::Mlm2Pro,
        },
    }
}

fn render_lm_device_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let before = app.settings_draft.monitors.active_monitor;
    // One menu entry per group: "Rapsodo" stands for both MLM drivers and
    // the Model row below says which one, or Auto; Square Golf stays its own.
    #[derive(PartialEq, Clone, Copy)]
    enum Group {
        Rapsodo,
        SquareGolf,
    }
    let mut group = if matches!(
        before,
        LaunchMonitorKind::Mlm2Pro | LaunchMonitorKind::Mlm2xPro
    ) {
        Group::Rapsodo
    } else {
        Group::SquareGolf
    };
    let mut model = app.settings_draft.monitors.rapsodo_model;
    // One two-column row: the monitor on the left, the driver's connection
    // row (mode, model, ...) on the right.
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            let sgo_name = app
                .monitors
                .descriptors()
                .iter()
                .find(|d| d.kind == LaunchMonitorKind::Sgo)
                .map_or("Square Golf", |d| d.display_name);
            let group_label = if group == Group::Rapsodo {
                "Rapsodo".to_string()
            } else {
                sgo_name.to_string()
            };
            setting_row(left, "Launch Monitor:", |ui| {
                combo(
                    ui,
                    "active_launch_monitor",
                    &group_label,
                    form::MENU_WIDTH,
                    |ui| {
                        ui.selectable_value(&mut group, Group::Rapsodo, "Rapsodo");
                        ui.selectable_value(&mut group, Group::SquareGolf, sgo_name);
                    },
                );
            });
            if group == Group::Rapsodo {
                let model_label = match (model, app.settings_draft.monitors.rapsodo_detected) {
                    (RapsodoModel::Auto, Some(detected)) => {
                        format!("Auto ({})", detected.label())
                    }
                    (RapsodoModel::Auto, None) => "Auto (looking...)".to_string(),
                    (chosen, _) => chosen.label().to_string(),
                };
                setting_row(left, "Model:", |ui| {
                    combo(ui, "rapsodo_model", &model_label, form::MENU_WIDTH, |ui| {
                        for choice in RapsodoModel::ALL {
                            ui.selectable_value(&mut model, choice, choice.label());
                        }
                    });
                });
                if model == RapsodoModel::Auto {
                    note(
                        left,
                        "Auto finds the model by the name the unit advertises, and by \
                         the unit's own characteristics when the name tells nothing.",
                    );
                    // Over USB there is no advertisement to read, and the
                    // units share the same Rockchip gadget: without a last
                    // detection Auto asks instead of guessing. (Saved Wi-Fi
                    // still hands over over BLE first, where the scan
                    // detects; the product-string probe before model-specific
                    // sends is unconfirmed on hardware, so it is not used.)
                    if app.settings_draft.monitors.rapsodo_detected.is_none()
                        && (app.settings_draft.monitors.mlm2pro.connection_mode
                            == Mlm2ProConnectionMode::Usb
                            || app.settings_draft.monitors.mlm2xpro.connection_mode
                                == Mlm2xProConnectionMode::Usb)
                    {
                        note(
                            left,
                            "Auto could not identify the unit over USB: \
                             pick MLM2PRO or MLM2XPRO.",
                        );
                    }
                }
            }
        },
        |right, app| {
            let cx = MonitorUiContext {
                ctx: &app.ctx,
                state,
            };
            app.settings_dirty |= app.monitor_panel.connection_mode(
                right,
                &cx,
                &mut app.settings_draft,
                &mut edit_state!(app),
            );
        },
    );
    // The group and the model decide the driver: a change goes through the
    // shell like every monitor switch. Auto keeps the driver already running
    // until it detects one; a fresh Auto takes the MLM2PRO sections, which
    // carry the web token and Wi-Fi a first connection needs.
    let wanted = match group {
        Group::Rapsodo => rapsodo_driver_wanted(model, before),
        Group::SquareGolf => LaunchMonitorKind::Sgo,
    };
    if app.settings_draft.monitors.rapsodo_model != model {
        app.settings_draft.monitors.rapsodo_model = model;
        app.settings_dirty = true;
    }
    if wanted != before {
        // The switch may hide the old monitor's text fields: every
        // monitor change goes through the shell, which asks about the
        // unsaved text and applies it at once while the unit is down.
        app.pending_switch = Some(SwitchPick {
            path: "/Monitors/ActiveMonitor",
            value: json!(wanted),
        });
    }
    if app.settings_draft.monitors.active_monitor != app.monitor_panel.kind() {
        // The backend is shutting the old one down and starting this one.
        note(ui, "Switching...");
    }
    if let Some(hint) = app.monitor_panel.connection_mode_hint(&app.settings_draft) {
        note(ui, hint);
    }
}

fn render_lm_connection_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            // Left: connection behaviour.
            let cx = MonitorUiContext {
                ctx: &app.ctx,
                state,
            };
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.launch_monitor.auto_start_launch_monitor,
                        "Auto-Connect Launch Monitor",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/LaunchMonitor/AutoStartLaunchMonitor"],
                "",
            );
            app.settings_dirty |= app.monitor_panel.connection_options(
                ConnectionSlot::AfterAutoConnect,
                left,
                &cx,
                &mut app.settings_draft,
                &mut edit_state!(app),
            );
        },
        |right, app| {
            // Right: device identity + timing.
            let cx = MonitorUiContext {
                ctx: &app.ctx,
                state,
            };
            app.settings_dirty |= app.monitor_panel.connection_options(
                ConnectionSlot::BeforeReconnectWait,
                right,
                &cx,
                &mut app.settings_draft,
                &mut edit_state!(app),
            );
            if !app.monitor_panel.connection_mode_shows_reconnect() {
                let (_, slot) = setting_row(right, "Reconnect Wait Time:", |ui| {
                    u64_drag(
                        ui,
                        &mut app.settings_draft.launch_monitor.reconnect_interval,
                        1..=3600,
                        " s",
                        &mut app.settings_dirty,
                    );
                });
                restore_in(
                    right,
                    slot,
                    &app.ctx,
                    &state.settings,
                    &mut app.settings_json,
                    &mut app.settings_draft,
                    &mut app.undo,
                    &["/LaunchMonitor/ReconnectInterval"],
                    " s",
                );
            }
        },
    );

    let cx = MonitorUiContext {
        ctx: &app.ctx,
        state,
    };
    app.settings_dirty |= app.monitor_panel.connection_extras(
        ui,
        &cx,
        &mut app.settings_draft,
        &mut edit_state!(app),
    );

    ui.add_space(6.0);
    let export = app.settings_draft.launch_monitor.custom_export_path.clone();
    app.text_edits.field(
        ui,
        "export_folder",
        "Shot Export Folder",
        TextSection::LaunchMonitor,
        &export,
        None,
        "/LaunchMonitor/CustomExportPath",
        valid_any,
        false,
        false,
        true,
        None,
        None,
        &mut app.settings_draft,
        &mut app.settings_dirty,
    );
}

fn render_putting_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.putting_enabled,
                        "Enable Webcam Putting",
                    )
                    .on_hover_text(
                        "The master switch for everything putting: the camera, the tracker, \
                         the putting window and popup, the external program, the listener and \
                         the READY bar. Off means none of it runs. \"Use Built-in Putting\" \
                         only picks which tracker runs.",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/PuttingEnabled"],
                "",
            );
            if app.settings_draft.putting.use_native_putting {
                sub_heading(left, "Built-in Tracker");
                let (_, slot) = check_row(left, |ui| {
                    if ui
                        .checkbox(
                            &mut app.settings_draft.putting.only_launch_when_putting,
                            "Open and Close Putting Window With the Putter",
                        )
                        .on_hover_text(
                            "Opens the putting video popup and starts the camera when your \
                             simulator selects the putter, and closes it for every other \
                             club (Auto Close on the Home page).",
                        )
                        .changed()
                    {
                        app.settings_dirty = true;
                    }
                });
                restore_in(
                    left,
                    slot,
                    &app.ctx,
                    &state.settings,
                    &mut app.settings_json,
                    &mut app.settings_draft,
                    &mut app.undo,
                    &["/Putting/OnlyLaunchWhenPutting"],
                    "",
                );
                sub_heading(left, "Putting Video Popup");
                note(
                    left,
                    "Where the borderless video-only popup opens when your \
                     simulator selects the putter. The full Putting window keeps \
                     every setting.",
                );
                app.putting_place.show(
                    left,
                    &app.ctx,
                    state,
                    &crate::ui::putting_window::PUTTING_WINDOW,
                );
            }
        },
        |right, app| {
            let (_, slot) = check_row(right, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.use_native_putting,
                        "Use Built-in Putting",
                    )
                    .on_hover_text(
                        "Chooses the engine only: the app's built-in webcam putting tracker instead of an \
                         external putting app.",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                right,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/UseNativePutting"],
                "",
            );
            let master = state.settings.putting.putting_enabled;
            let open_window = setting_row(right, "", |ui| {
                ui.add_enabled(master, egui::Button::new("Open Putting"))
                    .on_hover_text(
                        "Open or focus the built-in putting tracker window (same as the Putting \
                         Cam button in the top bar)",
                    )
                    .on_disabled_hover_text(super::PUTTING_OFF_HINT)
            })
            .0
            .clicked();
            if open_window {
                app.open_putting_window(right.ctx());
            }
        },
    );
}

fn render_putting_external_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    note(ui, "These apply when putting is turned on again.");
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.only_launch_when_putting,
                        "Only Run When Putter Is Selected",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/OnlyLaunchWhenPutting"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.hide_console_window,
                        "Hide External App Console Window",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/HideConsoleWindow"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app
                            .settings_draft
                            .putting
                            .auto_hide_putting_when_auto_launch_disabled,
                        "Auto-Hide Camera Window",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/AutoHidePuttingWhenAutoLaunchDisabled"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.keep_putting_cam_on_top,
                        "Keep Camera Window on Top",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/KeepPuttingCamOnTop"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.hide_exe_logs,
                        "Hide External App Logs",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/HideExeLogs"],
                "",
            );
        },
        |right, app| {
            let putting_port = app.settings_draft.putting.putting_port;
            setting_row(right, "Putting Port:", |ui| {
                ui.add_enabled(
                    false,
                    theme::text_input(&mut putting_port.to_string())
                        .desired_width(form::NUMBER_WIDTH),
                );
            });
            setting_row(right, "Camera Number:", |ui| {
                i32_drag(
                    ui,
                    &mut app.settings_draft.putting.webcam_index,
                    0..=64,
                    "",
                    &mut app.settings_dirty,
                );
            });
            setting_row(right, "Camera Preview Width:", |ui| {
                i32_drag(
                    ui,
                    &mut app.settings_draft.putting.cam_preview_width,
                    64..=3840,
                    " px",
                    &mut app.settings_dirty,
                );
            });
            let ball_color = app.settings_draft.putting.ball_color.clone();
            app.text_edits.field(
                right,
                "ball_color",
                "Ball Color",
                TextSection::Putting,
                &ball_color,
                None,
                "/Putting/BallColor",
                valid_any,
                false,
                false,
                true,
                None,
                None,
                &mut app.settings_draft,
                &mut app.settings_dirty,
            );
        },
    );

    ui.add_space(6.0);
    let (exe_path, exe_args) = (
        app.settings_draft.putting.exe_path.clone(),
        app.settings_draft.putting.additional_exe_args.clone(),
    );
    app.text_edits.field(
        ui,
        "putting_exe",
        "External Putting App Path",
        TextSection::Putting,
        &exe_path,
        None,
        "/Putting/ExePath",
        valid_any,
        false,
        false,
        true,
        None,
        None,
        &mut app.settings_draft,
        &mut app.settings_dirty,
    );
    app.text_edits.field(
        ui,
        "putting_args",
        "Extra Startup Options (External App)",
        TextSection::Putting,
        &exe_args,
        None,
        "/Putting/AdditionalExeArgs",
        valid_any,
        false,
        false,
        true,
        None,
        None,
        &mut app.settings_draft,
        &mut app.settings_dirty,
    );
}

/// What the "Auto" choice would use for one job, from the stored detection:
/// the hardware that measured fastest, or why software stands in.
fn hw_detection_note(result: Option<&crate::video::hardware::JobResult>, what: &str) -> String {
    match result {
        None => "Auto — nothing measured yet.".to_string(),
        Some(result) if result.software_ms == 0 => {
            format!("Auto could not measure {what}; the platform default stands in.")
        }
        Some(result) => match (&result.hardware, result.hardware_ms) {
            (Some(hw), Some(hw_ms)) => format!(
                "Auto found {hw} ({hw_ms} ms vs software {} ms).",
                result.software_ms
            ),
            _ => format!("Auto found no faster {what} hardware; software is used."),
        },
    }
}

/// The round counts the "Keep Shots for" menu offers (`0` is all).
pub(crate) const RETENTION_ROUNDS: [u32; 8] = [0, 1, 2, 3, 5, 10, 20, 50];
/// The size limits the menu offers, in megabytes (`0` is none).
pub(crate) const RETENTION_STORAGE_MB: [u64; 7] = [0, 500, 1024, 2048, 5120, 10240, 20480];

pub(crate) fn retention_rounds_text(rounds: u32) -> String {
    match rounds {
        0 => "All Rounds".to_string(),
        1 => "Last Round".to_string(),
        n => format!("Last {n} Rounds"),
    }
}

pub(crate) fn retention_storage_text(mb: u64) -> String {
    if mb == 0 {
        "Unlimited".to_string()
    } else if mb >= 1024 && mb.is_multiple_of(1024) {
        format!("{} GB", mb / 1024)
    } else {
        format!("{mb} MB")
    }
}

fn render_storage_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // What happens to the shots' files. The rows that need an MLM unit —
    // the video download ("Shot Vision" and "Impact Vision" clips), the
    // replay opening, the alignment gate and cameras — live in that driver's
    // "Shot Videos" section, under the same keys and labels.
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.group_shots_by_session,
                "Save Each Session in Its Own Folder",
            )
            .on_hover_text(
                "One folder per session with all its shots, videos and a CSV file. \
                 Uncheck to save every shot in a folder of its own. Shots saved so \
                 far stay where they are.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/GroupShotsBySession"],
        "",
    );
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.dont_keep_videos,
                "Play Videos Without Keeping Them",
            )
            .on_hover_text(
                "Shot videos play as usual during the session; their files are \
                 deleted when the app closes, or at the next start after a \
                 crash. The shot numbers stay. Off keeps every video.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/DontKeepVideos"],
        "",
    );
    let rounds = app.settings_draft.video.max_saved_rounds;
    let (_, slot) = setting_row(ui, "Keep Shots for:", |ui| {
        combo(
            ui,
            "max_saved_rounds",
            &retention_rounds_text(rounds),
            form::MENU_WIDTH,
            |ui| {
                let mut options = RETENTION_ROUNDS.to_vec();
                if !options.contains(&rounds) {
                    options.push(rounds);
                }
                for option in options {
                    if ui
                        .selectable_value(
                            &mut app.settings_draft.video.max_saved_rounds,
                            option,
                            retention_rounds_text(option),
                        )
                        .changed()
                    {
                        app.settings_dirty = true;
                    }
                }
            },
        );
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/MaxSavedRounds"],
        "",
    );
    let storage = app.settings_draft.video.max_storage_mb;
    let (_, slot) = setting_row(ui, "Storage Limit:", |ui| {
        combo(
            ui,
            "max_storage_mb",
            &retention_storage_text(storage),
            form::MENU_WIDTH,
            |ui| {
                let mut options = RETENTION_STORAGE_MB.to_vec();
                if !options.contains(&storage) {
                    options.push(storage);
                }
                for option in options {
                    if ui
                        .selectable_value(
                            &mut app.settings_draft.video.max_storage_mb,
                            option,
                            retention_storage_text(option),
                        )
                        .changed()
                    {
                        app.settings_dirty = true;
                    }
                }
            },
        );
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/MaxStorageMb"],
        "",
    );
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.prune_videos_only,
                "Only delete videos on cleanup (keep shot data)",
            )
            .on_hover_text(
                "When the round count or the storage limit cleans up old rounds, \
                 only their video clips are deleted; the shot numbers and CSV \
                 stay. Off deletes the whole old round.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/PruneVideosOnly"],
        "",
    );
    note(
        ui,
        "The oldest rounds are deleted when a shot is saved. The round being played is never deleted.",
    );
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.auto_load_shot_history,
                "Load Previous Shots on Startup",
            )
            .on_hover_text(
                "List the shots of earlier sessions when the app starts. \
                 Off by default, so a fresh session starts with an empty list. \
                 Saved shots stay on disk and in the Shot Replays session browser \
                 either way.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/AutoLoadShotHistory"],
        "",
    );
    note(ui, "Applies when the app starts");

    ui.add_space(4.0);
    ui.add(
        egui::Label::new(
            egui::RichText::new(format!(
                "Saved shot data and videos are stored in {}.",
                app.ctx.shots_dir().display()
            ))
            .weak(),
        )
        .wrap(),
    );
}

fn render_overlays_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // The overlays drawn over the shot's videos: three switches, all off by
    // default — off is exactly what the app showed before they existed. They
    // apply to the shots already saved at once: everything is drawn from the
    // shot's stored data at display time, never burned into the mp4.
    ui.add_space(10.0);
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.show_quality_badge,
                "Shot Quality Badge",
            )
            .on_hover_text(
                "Show a Quality card in the replay stats band with what the \
                 unit says about the shot: whether the club data was measured \
                 or estimated, how many club readings it was measured from, \
                 and the unit's own warning flags (radar interference, spin \
                 not confident). Off by default; shots without the data show \
                 a dim dash so the band height stays fixed.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/ShowQualityBadge"],
        "",
    );
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.show_ball_tracer,
                "Ball Tracer",
            )
            .on_hover_text(
                "Draw the ball's detected positions over the Impact Vision \
                 video as a trail that grows with playback, scrubbing and \
                 stepping — in the replay windows, the Last Shot window and \
                 the compare view alike. Off by default; shots without the \
                 unit's detections show nothing.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/ShowBallTracer"],
        "",
    );
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.show_clubhead_overlay,
                "Clubhead Overlay",
            )
            .on_hover_text(
                "Draw the clubhead's contour and its keypoints over the \
                 Impact Vision video through the swing and impact. Off by \
                 default; shots without the unit's club detections show \
                 nothing.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/ShowClubheadOverlay"],
        "",
    );
    note(
        ui,
        "The overlays apply to the shots already saved: they are drawn from \
         each shot's stored data when it is shown, and never change the \
         videos themselves.",
    );
}

fn render_last_shot_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // The Last Shot window: its own OS window with the newest shot's numbers
    // big, drawings of what the unit measured, and looping videos. Its place
    // is the window's own; these choices save with the rest of the page.
    ui.add_space(10.0);
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.last_shot_open_at_start,
                "Open at Start",
            )
            .on_hover_text(
                "Open the Last Shot window when the app starts: the newest shot's \
                 numbers big enough to read from the hitting position, drawings of \
                 what the unit measured, and the shot's videos.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/LastShotOpenAtStart"],
        "",
    );
    note(ui, "Applies when the app starts");
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.last_shot_show_videos,
                "Show Videos in Last Shot Window",
            )
            .on_hover_text(
                "Play the shot's videos in the Last Shot window. The videos appear \
                 when they are ready; a shot without them shows its numbers only, \
                 and no empty video area.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/LastShotShowVideos"],
        "",
    );
    let views = ReplayAngle::ALL.map(|view| (view, view.setting_label()));
    let current = app.settings_draft.video.last_shot_video.setting_label();
    let (_, slot) = setting_row(ui, "Video:", |ui| {
        combo(ui, "last_shot_video", current, form::MENU_WIDTH, |ui| {
            for (view, label) in views {
                if ui
                    .selectable_value(&mut app.settings_draft.video.last_shot_video, view, label)
                    .changed()
                {
                    app.settings_dirty = true;
                }
            }
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/LastShotVideo"],
        "",
    );
    let loops = app.settings_draft.video.last_shot_loops;
    let current = if loops == 0 {
        "Endless".to_string()
    } else {
        format!("{loops} plays")
    };
    let (_, slot) = setting_row(ui, "Play video:", |ui| {
        combo(ui, "last_shot_loops", &current, form::MENU_WIDTH, |ui| {
            for count in 1..=10_u8 {
                if ui
                    .selectable_value(
                        &mut app.settings_draft.video.last_shot_loops,
                        count,
                        format!("{count} plays"),
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            }
            if ui
                .selectable_value(&mut app.settings_draft.video.last_shot_loops, 0, "Endless")
                .changed()
            {
                app.settings_dirty = true;
            }
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/LastShotLoops"],
        "",
    );
    note(
        ui,
        "How many times the Last Shot window plays the shot's videos; the first \
         play counts as one. A new shot starts its plays over.",
    );
    let (_, _slot) = setting_row(ui, "Last Shot window:", |ui| {
        if ui
            .button("Customize...")
            .on_hover_text("Choose the values and the layout in the Last Shot window")
            .clicked()
        {
            app.open_last_shot_panel(ui.ctx());
        }
    });

    ui.add_space(10.0);
}

fn render_hardware_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let decode_choice = app.settings_draft.video.decode_hardware;
    let (_, slot) = setting_row(ui, "Decode:", |ui| {
        let mut picked = decode_choice;
        combo(
            ui,
            "decode_hardware",
            picked.label(),
            form::MENU_WIDTH,
            |ui| {
                for candidate in HwAccelChoice::ALL {
                    if ui
                        .selectable_value(&mut picked, candidate, candidate.label())
                        .changed()
                    {
                        app.settings_draft.video.decode_hardware = picked;
                        app.settings_dirty = true;
                    }
                }
            },
        )
        .on_hover_text(
            "Auto uses the decode hardware this computer measured fastest; \
             Graphics card uses it even when it measured slower; \
             Software never uses hardware acceleration.",
        );
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/DecodeHardware"],
        "",
    );
    note(
        ui,
        &hw_detection_note(
            state
                .settings
                .video
                .hw_detection
                .as_ref()
                .map(|d| &d.decode),
            "decoding",
        ),
    );
    // The one trade-off of the "Graphics card" choice, under the row in every
    // state so picking it never moves the page.
    note(
        ui,
        "Graphics card lowers processor use, but on most PCs replays are \
         slower to start than with Software.",
    );
    let encode_choice = app.settings_draft.video.encode_hardware;
    let (_, slot) = setting_row(ui, "Encode:", |ui| {
        let mut picked = encode_choice;
        combo(
            ui,
            "encode_hardware",
            picked.label(),
            form::MENU_WIDTH,
            |ui| {
                for candidate in [HwAccelChoice::Auto, HwAccelChoice::Software] {
                    if ui
                        .selectable_value(&mut picked, candidate, candidate.label())
                        .changed()
                    {
                        app.settings_draft.video.encode_hardware = picked;
                        app.settings_dirty = true;
                    }
                }
            },
        )
        .on_hover_text(
            "Auto uses the encode hardware this computer measured fastest for \
             the Impact Vision clip and the phone's re-encode; Software never \
             does.",
        );
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/EncodeHardware"],
        "",
    );
    note(
        ui,
        &hw_detection_note(
            state
                .settings
                .video
                .hw_detection
                .as_ref()
                .map(|d| &d.impact_encode),
            "encoding",
        ),
    );
    let (check_again, _) = setting_row(ui, "", |ui| {
        ui.button("Check Again").on_hover_text(
            "Measure the decode and encode hardware again with this \
             computer's ffmpeg, and remember the answer.",
        )
    });
    if check_again.clicked() {
        crate::video::hardware::ensure_detection(app.ctx.clone(), true);
    }
}

/// How new shots are replayed. Saved with the rest of the page, once no
/// pointer button is held; the replay windows change the same settings, and
/// the draft follows them.
fn render_replay_window_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let views = ReplayAngle::ALL.map(|view| (view, view.setting_label()));

    let choice = crate::settings::AfterEachShot::of(&app.settings_draft.video);
    let (_, slot) = setting_row(ui, "After Each Shot:", |ui| {
        let mut picked = choice;
        combo(
            ui,
            "after_each_shot",
            picked.label(),
            form::MENU_WIDTH,
            |ui| {
                for candidate in crate::settings::AfterEachShot::ALL {
                    if ui
                        .selectable_value(&mut picked, candidate, candidate.label())
                        .changed()
                    {
                        candidate.apply(&mut app.settings_draft.video);
                        app.settings_dirty = true;
                    }
                }
            },
        )
        .on_hover_text(
            "What opens when a new shot's video has been downloaded. Don't Show \
             opens nothing after any shot; the Last Shot window has its own video \
             setting.",
        );
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/AutoOpenShotReplay", "/Video/ReplayAsPopup"],
        "",
    );
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.replay_wait_for_both,
                "Wait for Both Videos",
            )
            .on_hover_text(
                "The second video arrives a few seconds after the first. With Both \
                 Videos chosen: on, both start together once they are there; off, the \
                 first one plays ui away, then both. A single video choice plays \
                 that video and waits for it to arrive.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/ReplayWaitForBoth"],
        "",
    );
    let current = views
        .iter()
        .find(|(view, _)| *view == app.settings_draft.video.replay_view)
        .map_or("", |(_, text)| text);
    let (_, slot) = setting_row(ui, "Videos:", |ui| {
        combo(ui, "replay_view", current, form::MENU_WIDTH, |ui| {
            for (option, text) in &views {
                if ui
                    .selectable_value(&mut app.settings_draft.video.replay_view, *option, *text)
                    .changed()
                {
                    app.settings_dirty = true;
                }
            }
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/ReplayView"],
        "",
    );
    note(
        ui,
        "Also remembers what you choose in the window, and where you put it.",
    );
}

/// The floating ball status pill: enable, when it shows, and its place.
fn render_ball_pill_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.ball_pill_enabled,
                "Show Floating Ball Status Pill",
            )
            .on_hover_text(
                "A small borderless window with only the ball status (the pill of \
                 the ball position video), kept on top of other windows.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/BallPillEnabled"],
        "",
    );
    let enabled = app.settings_draft.video.ball_pill_enabled;
    let current = app.settings_draft.video.ball_pill_when.label();
    let (_, slot) = setting_row(ui, "Shows:", |ui| {
        ui.add_enabled_ui(enabled, |ui| {
            combo(ui, "ball_pill_when", current, form::MENU_WIDTH, |ui| {
                for option in BallPillWhen::ALL {
                    if ui
                        .selectable_value(
                            &mut app.settings_draft.video.ball_pill_when,
                            option,
                            option.label(),
                        )
                        .changed()
                    {
                        app.settings_dirty = true;
                    }
                }
            });
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/BallPillWhen"],
        "",
    );
    app.ball_pill_place
        .show(ui, &app.ctx, state, &crate::ui::ball_pill::PLACE);
    restore(
        ui,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/BallPillWindow"],
        "",
    );
}

fn render_popup_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let views = ReplayAngle::ALL.map(|view| (view, view.setting_label()));
    let layouts = ReplayLayout::ALL.map(|layout| (layout, layout.label()));

    let current = views
        .iter()
        .find(|(view, _)| *view == app.settings_draft.video.popup_view)
        .map_or("", |(_, text)| text);
    let (_, slot) = setting_row(ui, "Videos:", |ui| {
        combo(ui, "popup_view", current, form::MENU_WIDTH, |ui| {
            for (option, text) in &views {
                if ui
                    .selectable_value(&mut app.settings_draft.video.popup_view, *option, *text)
                    .changed()
                {
                    app.settings_dirty = true;
                }
            }
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/PopupView"],
        "",
    );
    let side_by_side = app.settings_draft.video.popup_view == ReplayAngle::SideBySide;
    let current = layouts
        .iter()
        .find(|(layout, _)| *layout == app.settings_draft.video.popup_layout)
        .map_or("", |(_, text)| text);
    let (_, slot) = setting_row(ui, "Arrangement:", |ui| {
        ui.add_enabled_ui(side_by_side, |ui| {
            combo(ui, "popup_layout", current, form::MENU_WIDTH, |ui| {
                for (option, text) in &layouts {
                    if ui
                        .selectable_value(
                            &mut app.settings_draft.video.popup_layout,
                            *option,
                            *text,
                        )
                        .changed()
                    {
                        app.settings_dirty = true;
                    }
                }
            });
        });
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/PopupLayout"],
        "",
    );
    let (_, slot) = setting_row(ui, "Closes After:", |ui| {
        if ui
            .add_sized(
                egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                egui::DragValue::new(&mut app.settings_draft.video.popup_linger_secs)
                    .range(0..=60)
                    .suffix(" s")
                    // A typed number commits on Enter or leaving the box.
                    .update_while_editing(false),
            )
            .on_hover_text("How long the popup stays after the last video has finished playing.")
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/PopupLingerSecs"],
        " s",
    );
    app.popup_place
        .show(ui, &app.ctx, state, &replay_popup::PLACE);
    // One button for the whole place group: screen, position and
    // size; the slot keeps its restore button on the line.
    let (adjust, slot) = setting_row(ui, "", |ui| {
        ui.button("Place and Resize by Hand...")
            .on_hover_text("Opens the popup so that you can drag it where it belongs.")
    });
    let adjust = adjust.clicked();
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/PopupWindow"],
        "",
    );
    if adjust {
        app.adjust_replay_popup(state);
    }
}

fn open_exe_picker(
    current: &str,
    egui_ctx: &egui::Context,
) -> Option<mpsc::Receiver<Option<PathBuf>>> {
    let start_dir = Path::new(current.trim())
        .parent()
        .filter(|dir| dir.is_dir())
        .map(Path::to_path_buf);
    open_dialog(egui_ctx, move || {
        let mut dialog = rfd::FileDialog::new().set_title("Select Simulator Program");
        if cfg!(windows) {
            dialog = dialog
                .add_filter("Programs", &["exe", "bat", "cmd", "lnk"])
                .add_filter("All Files", &["*"]);
        }
        if let Some(dir) = start_dir {
            dialog = dialog.set_directory(dir);
        }
        dialog.pick_file()
    })
}

/// Run a native file dialog on its own thread so the UI keeps running. The
/// result arrives on the returned channel (`None` inside = cancelled).
pub(super) fn open_dialog(
    egui_ctx: &egui::Context,
    show: impl FnOnce() -> Option<PathBuf> + Send + 'static,
) -> Option<mpsc::Receiver<Option<PathBuf>>> {
    let egui_ctx = egui_ctx.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("file-dialog".into())
        .spawn(move || {
            // The Linux portal backend talks D-Bus through Tokio.
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build();
            let _guard = runtime.as_ref().ok().map(|rt| rt.enter());
            let _ = tx.send(show());
            egui_ctx.request_repaint();
        })
        .ok()?;
    Some(rx)
}

/// Record a program the user picked with Browse: it becomes the path in
/// force and — for a named choice — its remembered entry too, so switching
/// away and back keeps the pick. Auto and Custom remember nothing and keep
/// the path in force.
fn remember_picked_program(draft: &mut AppSettings, path: &str) {
    let oc = &mut draft.open_connect;
    let path = crate::settings::clean_program_path(path);
    let path = path.as_str();
    oc.gs_pro_exe = path.to_string();
    let choice = oc.simulator;
    oc.simulator_slots.remember(choice, path, oc.gs_pro_port);
}

/// Take the file dialog result, if it has finished, as an unsaved edit.
pub(super) fn poll_exe_picker(app: &mut AppShell) {
    let Some(rx) = &app.exe_picker else {
        return;
    };
    match rx.try_recv() {
        Err(mpsc::TryRecvError::Empty) => return,
        Ok(Some(path)) => {
            let picked = path.to_string_lossy().into_owned();
            remember_picked_program(&mut app.settings_draft, &picked);
            // The dialog result is saved at once; any typed text is gone.
            app.text_edits.clear("sim_exe");
            app.settings_dirty = true;
        }
        Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {}
    }
    app.exe_picker = None;
}

/// Merge only the user-editable fields owned by the Settings page, preserving
/// backend-owned link data, caches, and secondary-window preferences.
fn merge_settings_draft(target: &mut AppSettings, draft: &AppSettings) {
    // OpenConnect (preserve pretend_sgo)
    target.open_connect.simulator = draft.open_connect.simulator;
    target.open_connect.auto_connect = draft.open_connect.auto_connect;
    target.open_connect.tournament_mode = draft.open_connect.tournament_mode;
    target.open_connect.auto_start_gs_pro = draft.open_connect.auto_start_gs_pro;
    target.open_connect.skip_gs_pro_launcher = draft.open_connect.skip_gs_pro_launcher;
    target.open_connect.gs_pro_ip = draft.open_connect.gs_pro_ip.clone();
    target.open_connect.gs_pro_port = draft.open_connect.gs_pro_port;
    target.open_connect.gs_pro_exe = draft.open_connect.gs_pro_exe.clone();
    target.open_connect.simulator_slots = draft.open_connect.simulator_slots.clone();
    target.open_connect.enable_api_relay = draft.open_connect.enable_api_relay;
    target.open_connect.api_relay_port = draft.open_connect.api_relay_port;
    target.open_connect.split_packets = draft.open_connect.split_packets;
    target.open_connect.split_packets_by_simulator.infinite_tees =
        draft.open_connect.split_packets_by_simulator.infinite_tees;
    target.open_connect.split_packets_by_simulator.muni_golf =
        draft.open_connect.split_packets_by_simulator.muni_golf;
    target.open_connect.split_packets_by_simulator.max_bogey =
        draft.open_connect.split_packets_by_simulator.max_bogey;
    target
        .open_connect
        .split_packets_by_simulator
        .pureplay_open_connect = draft
        .open_connect
        .split_packets_by_simulator
        .pureplay_open_connect;
    target.open_connect.wait_for_club_data = draft.open_connect.wait_for_club_data;
    target.open_connect.open_api_status = draft.open_connect.open_api_status;
    target.open_connect.open_api_include_ball_detected =
        draft.open_connect.open_api_include_ball_detected;

    // Launch monitors: each one decides what belongs to its driver (MLM2PRO:
    // preserve bluetooth_device_name, known_bluetooth_ids, link_cache and the
    // web API account, see `Mlm2ProSettings::merge_draft`).
    target.launch_monitor = draft.launch_monitor.clone();
    target.monitors.merge_draft(&draft.monitors);

    // Putting (preserve native_putting, auto_start_putting, putting_port, launch_ball_tracker)
    target.putting.use_native_putting = draft.putting.use_native_putting;
    target.putting.putting_enabled = draft.putting.putting_enabled;
    target.putting.only_launch_when_putting = draft.putting.only_launch_when_putting;
    target.putting.hide_console_window = draft.putting.hide_console_window;
    target.putting.auto_hide_putting_when_auto_launch_disabled =
        draft.putting.auto_hide_putting_when_auto_launch_disabled;
    target.putting.keep_putting_cam_on_top = draft.putting.keep_putting_cam_on_top;
    target.putting.hide_exe_logs = draft.putting.hide_exe_logs;
    target.putting.webcam_index = draft.putting.webcam_index;
    target.putting.ball_color = draft.putting.ball_color.clone();
    target.putting.cam_preview_width = draft.putting.cam_preview_width;
    target.putting.exe_path = draft.putting.exe_path.clone();
    target.putting.additional_exe_args = draft.putting.additional_exe_args.clone();

    // Home cards: the two lists, their densities and the cards state.
    target.home_panels = draft.home_panels.clone();

    // Video (preserve alignment_overlay_enabled; alignment_gate_enabled is
    // applied by the Alignment section as soon as it is toggled)
    target.video.auto_download_shot_videos = draft.video.auto_download_shot_videos;
    target.video.save_impact_zip = draft.video.save_impact_zip;
    target.video.auto_open_shot_replay = draft.video.auto_open_shot_replay;
    target.video.auto_load_shot_history = draft.video.auto_load_shot_history;
    target.video.group_shots_by_session = draft.video.group_shots_by_session;
    target.video.dont_keep_videos = draft.video.dont_keep_videos;
    target.video.max_saved_rounds = draft.video.max_saved_rounds;
    target.video.max_storage_mb = draft.video.max_storage_mb;
    target.video.prune_videos_only = draft.video.prune_videos_only;
    target.video.auto_resume_tilt_stream = draft.video.auto_resume_tilt_stream;
    target.video.reduce_live_video = draft.video.reduce_live_video;
    target.video.replay_as_popup = draft.video.replay_as_popup;
    target.video.replay_wait_for_both = draft.video.replay_wait_for_both;
    target.video.replay_view = draft.video.replay_view;
    target.video.replay_stats = draft.video.replay_stats.clone();
    target.video.popup_view = draft.video.popup_view;
    target.video.popup_layout = draft.video.popup_layout;
    target.video.popup_linger_secs = draft.video.popup_linger_secs;
    target.video.ball_pill_enabled = draft.video.ball_pill_enabled;
    target.video.ball_pill_when = draft.video.ball_pill_when;
    target.video.last_shot_open_at_start = draft.video.last_shot_open_at_start;
    target.video.last_shot_show_videos = draft.video.last_shot_show_videos;
    target.video.last_shot_video = draft.video.last_shot_video;
    target.video.last_shot_loops = draft.video.last_shot_loops;
    target.video.show_quality_badge = draft.video.show_quality_badge;
    target.video.show_ball_tracer = draft.video.show_ball_tracer;
    target.video.show_clubhead_overlay = draft.video.show_clubhead_overlay;
    target.video.decode_hardware = draft.video.decode_hardware;
    target.video.encode_hardware = draft.video.encode_hardware;
    target.web.enabled = draft.web.enabled;
    target.web.port = draft.web.port;
    target.web.tls = draft.web.tls;
    target.web.status_api = draft.web.status_api;
    target.web.status_api_interval_ms = draft.web.status_api_interval_ms;

    // Application (preserve debug_console; dark_theme, theme,
    // contrast_level and ui_scale_percent persist immediately when changed).
    // The custom theme slots and the hidden title bar belong to the page:
    // they save with the draft, once on release. The title bar applies after
    // restarting the app.
    target.application_settings.log_level = draft.application_settings.log_level;
    target.application_settings.rotate_log_on_startup =
        draft.application_settings.rotate_log_on_startup;
    target.application_settings.backup_log_on_rotate =
        draft.application_settings.backup_log_on_rotate;
    target.application_settings.custom_themes = draft.application_settings.custom_themes.clone();
    target.application_settings.hide_title_bar = draft.application_settings.hide_title_bar;
    target.application_settings.tray_enabled = draft.application_settings.tray_enabled;
    target.application_settings.minimize_to_tray = draft.application_settings.minimize_to_tray;
}

#[cfg(test)]
mod tests {
    use super::merge_settings_draft;
    use crate::launch_monitor::LaunchMonitorKind;
    use crate::settings::AppSettings;
    use eframe::egui;
    use std::collections::BTreeSet;

    /// A pick that carries quotes is stored clean, in force and remembered.
    #[test]
    fn a_browsed_path_with_quotes_is_stored_clean() {
        use crate::settings::Simulator;
        let mut draft = AppSettings::default();
        draft.open_connect.simulator = Simulator::MaxBogey;
        super::remember_picked_program(&mut draft, "\"D:\\Max Bogey\\MaxBogey Sim.exe\"");
        assert_eq!(
            draft.open_connect.gs_pro_exe,
            r"D:\Max Bogey\MaxBogey Sim.exe"
        );
        assert_eq!(
            draft
                .open_connect
                .simulator_slots
                .get(Simulator::MaxBogey)
                .map(|r| r.exe.as_str()),
            Some(r"D:\Max Bogey\MaxBogey Sim.exe")
        );
    }

    /// A program picked with Browse becomes the path in force and — for a
    /// named choice — its remembered entry too, so switching away and back
    /// keeps the pick; Auto and Custom remember nothing.
    #[test]
    fn browsing_a_program_stores_it_in_the_current_choice_slot() {
        use crate::settings::{RememberedSimulator, Simulator};
        // A named choice: the pick is remembered for it as well.
        let mut draft = AppSettings::default();
        draft.open_connect.simulator = Simulator::MuniGolf;
        draft.open_connect.gs_pro_port = 9210;
        super::remember_picked_program(&mut draft, r"D:\muni\muni.exe");
        assert_eq!(draft.open_connect.gs_pro_exe, r"D:\muni\muni.exe");
        assert_eq!(
            draft.open_connect.simulator_slots.get(Simulator::MuniGolf),
            Some(&RememberedSimulator {
                exe: r"D:\muni\muni.exe".into(),
                port: 9210,
            })
        );
        // Auto and Custom keep no memory: the path stays in force only.
        let mut draft = AppSettings::default();
        draft.open_connect.simulator = Simulator::Auto;
        super::remember_picked_program(&mut draft, r"D:\muni\muni.exe");
        assert_eq!(draft.open_connect.gs_pro_exe, r"D:\muni\muni.exe");
        assert!(draft
            .open_connect
            .simulator_slots
            .get(Simulator::Auto)
            .is_none());
    }

    /// The MLM2PRO chosen always means the MLM2PRO driver — an MLM2PRO on the
    /// V3 firmware included, which that driver runs on its V3 engine; an
    /// MLM2XPRO driver left running by the old hand-off goes back. Auto keeps
    /// the MLM driver running.
    #[test]
    fn the_model_row_picks_the_models_own_driver() {
        use super::rapsodo_driver_wanted as wanted;
        use crate::settings::RapsodoModel::{Auto, Mlm2Pro, Mlm2xPro};
        use LaunchMonitorKind as K;
        assert_eq!(
            wanted(Mlm2Pro, K::Mlm2xPro),
            K::Mlm2Pro,
            "never the MLM2XPRO driver"
        );
        assert_eq!(wanted(Mlm2Pro, K::Mlm2Pro), K::Mlm2Pro);
        assert_eq!(wanted(Mlm2Pro, K::Sgo), K::Mlm2Pro);
        assert_eq!(wanted(Mlm2xPro, K::Mlm2Pro), K::Mlm2xPro);
        assert_eq!(wanted(Auto, K::Mlm2xPro), K::Mlm2xPro);
        assert_eq!(wanted(Auto, K::Mlm2Pro), K::Mlm2Pro);
        assert_eq!(wanted(Auto, K::Sgo), K::Mlm2Pro);
    }

    /// Fields intentionally NOT merged by `merge_settings_draft` (owned by the
    /// backend, persisted immediately elsewhere, or edited in secondary windows).
    /// This is the documented contract; see the per-section comments in
    /// `merge_settings_draft`. Kept in PascalCase `Section.Field` form.
    const DOCUMENTED_EXCLUSIONS: &[&str] = &[
        // Written by the windows themselves when the user moves them.
        "Monitors.Mlm2Pro.BallVideoWindow",
        "Monitors.Mlm2xPro.BallVideoWindow",
        "Monitors.SquareGolf.AlignmentWindow",
        "Monitors.SquareGolf.BallWindow",
        "Monitors.SquareGolf.TargetAngle",
        "OpenConnect.SimulatorWindow",
        // Application: theme/scale/console persist immediately on toggle;
        // the update channel is picked live on the Settings page and on the
        // phone, and a fresh file carries no channel at all.
        "ApplicationSettings.UpdateChannel",
        // The startup update check saves live, like the channel.
        "ApplicationSettings.AutoCheckUpdates",
        "ApplicationSettings.DarkTheme",
        "ApplicationSettings.Theme",
        "ApplicationSettings.ContrastLevel",
        "ApplicationSettings.DesignStyle",
        "ApplicationSettings.UiLayout",
        // The Cockpit rail's chevron saves the state at once.
        "ApplicationSettings.CockpitRailCollapsed",
        // The welcome guide and the first-time setup window write their own
        // flags.
        "ApplicationSettings.OnboardedV2",
        "ApplicationSettings.FirstRunSetupDone",
        "ApplicationSettings.DebugConsole",
        "ApplicationSettings.UiScalePercent",
        // OpenConnect: simulator-identity flags owned by the simulator
        // choice / other UI.
        "OpenConnect.PretendSquareGolf",
        // Link data, device name and known IDs, maintained by the driver.
        "Monitors.Mlm2Pro.WebApiUrl",
        "Monitors.Mlm2Pro.WebApiToken",
        "Monitors.Mlm2Pro.WebApiUserId",
        "Monitors.Mlm2Pro.WebApiExpireDate",
        "Monitors.Mlm2Pro.WebApiDeviceId",
        "Monitors.Mlm2Pro.BluetoothDeviceName",
        "Monitors.Mlm2Pro.KnownBluetoothIDs",
        "Monitors.Mlm2Pro.KmsCache",
        "Monitors.Mlm2xPro.KmsCache",
        // Putting: tracker-launch policy + native tracker config owned elsewhere.
        "Putting.AutoStartPutting",
        "Putting.PuttingPort",
        "Putting.LaunchBallTracker",
        "Putting.NativePutting",
        // Saved at once by the place controls on the Putting page and in the
        // Putting window's panel, like the video popup's place below.
        "Putting.PopupPlace",
        // Video: overlay toggled from the Video window, gate applied live.
        "Video.AlignmentGateEnabled",
        "Video.AlignmentOverlayEnabled",
        // The Shot Optimizer's legacy switch: its Settings row and the
        // Customize checkbox are gone and the area's visibility follows the
        // Customize layout's places, so the page never edits it. The key
        // stays for old files to deserialize, and a save keeps whatever the
        // file holds (merge writes into the live settings).
        "Video.OptimizerEnabled",
        // Replays: the places belong to the windows themselves; the choices
        // are saved with the rest of the page now.
        "Video.ReplayWindow",
        "Video.LastShotWindow",
        // Edited in the Last Shot window itself, like its place.
        "Video.LastShotLayout",
        // Edited in the Last Shot window's Customize panel and on the phone
        // page, like the window's arrangement above.
        "Video.LastShotFlightLine",
        // Edited in the replay player's own drop-down, saved at once like the
        // window places above.
        "Video.PreloadMode",
        "Video.LosslessCompression",
        // The hardware detection's stored result: written by the app itself,
        // with the context it was measured in; the page only offers the
        // Auto/Software choices and the "Check Again" button.
        "Video.HwDetection",
        "Video.PopupWindow",
        // The floating ball pill's place: saved by the window itself, and
        // edited by the place controls at once.
        "Video.BallPillWindow",
        "ApplicationSettings.MainWindow",
        // The hotkey remote: edited through the typed operations of the
        // Remote tab and the PC editor (part 2/3), never on the Settings
        // page — the page's draft never holds it, and merging a stale draft
        // over live remote edits would drop them.
        "Remote.Enabled",
        "Remote.BringToFront",
        "Remote.ActiveLayout",
        "Remote.Overrides",
        "Remote.CustomLayouts",
    ];

    /// The settings as JSON, with each monitor lifted to a section of its own
    /// (`Monitors.Mlm2Pro`) so that its fields are compared one by one.
    fn sections(settings: &AppSettings) -> serde_json::Value {
        let mut json = serde_json::to_value(settings).unwrap();
        let monitors = json["Monitors"].as_object_mut().unwrap();
        let active = monitors.remove("ActiveMonitor").unwrap();
        for (kind, fields) in std::mem::take(monitors) {
            json[format!("Monitors.{kind}")] = fields;
        }
        json["Monitors"]["ActiveMonitor"] = active;
        json
    }

    /// Collects `Section.Field` paths (no recursion into nested values) where the
    /// two settings JSON objects differ.
    fn unmerged_paths(draft: &serde_json::Value, target: &serde_json::Value) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let Some(draft_obj) = draft.as_object() else {
            return out;
        };
        let Some(target_obj) = target.as_object() else {
            return out;
        };
        for (section, draft_fields) in draft_obj {
            let Some(target_fields) = target_obj.get(section).and_then(|v| v.as_object()) else {
                // Whole section missing/differing in target.
                if draft_fields != target_obj.get(section).unwrap_or(&serde_json::Value::Null) {
                    out.insert(format!("{section}.*"));
                }
                continue;
            };
            let Some(draft_fields_obj) = draft_fields.as_object() else {
                continue;
            };
            for (field, draft_val) in draft_fields_obj {
                let target_val = target_fields.get(field).unwrap_or(&serde_json::Value::Null);
                if draft_val != target_val {
                    out.insert(format!("{section}.{field}"));
                }
            }
        }
        out
    }

    /// DEF-07 future-proofing: the distinctive draft must actually customize
    /// **every** schema field. If a new field is added to `AppSettings` and this
    /// helper is not updated, the field will equal its default and this test
    /// fails — forcing the author to exercise (and classify) it.
    #[test]
    fn distinctive_draft_covers_every_schema_field() {
        let draft = crate::settings::distinctive::settings();
        let default = AppSettings::default();
        let dj = sections(&draft);
        let defaultj = sections(&default);

        let dj_obj = dj.as_object().expect("draft object");
        let default_obj = defaultj.as_object().expect("default object");
        let mut not_customized = Vec::new();
        for (section, fields) in dj_obj {
            let Some(fields_obj) = fields.as_object() else {
                continue;
            };
            let default_fields = default_obj.get(section).and_then(|v| v.as_object());
            for (field, val) in fields_obj {
                let default_val = default_fields
                    .and_then(|f| f.get(field))
                    .unwrap_or(&serde_json::Value::Null);
                if val == default_val {
                    not_customized.push(format!("{section}.{field}"));
                }
            }
        }
        assert!(
            not_customized.is_empty(),
            "crate::settings::distinctive::settings() must customize every schema field; \
             these still equal their default (add them to the helper): {not_customized:?}"
        );
    }

    /// DEF-07 regression guard: `merge_settings_draft` (the Settings-page Save
    /// path) must propagate every user-editable field and drop **only** the
    /// documented backend-owned/secondary-window fields. A new field added to
    /// the schema but forgotten in the whitelist shows up here as an unmerged
    /// path absent from [`DOCUMENTED_EXCLUSIONS`], failing the test.
    #[test]
    fn merge_settings_draft_matches_documented_contract() {
        let draft = crate::settings::distinctive::settings();
        let mut target = AppSettings::default();
        merge_settings_draft(&mut target, &draft);

        let draftj = sections(&draft);
        let targetj = sections(&target);
        let unmerged = unmerged_paths(&draftj, &targetj);
        let expected: BTreeSet<String> = DOCUMENTED_EXCLUSIONS
            .iter()
            .map(|s| s.to_string())
            .collect();

        assert_eq!(
            unmerged,
            expected,
            "merge_settings_draft whitelist drifted from the documented contract.\n\
             unmerged-but-not-excluded (would be silently dropped on Save): {:?}\n\
             excluded-but-actually-merged (stale exclusion entry): {:?}",
            unmerged.difference(&expected).collect::<Vec<_>>(),
            expected.difference(&unmerged).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn monitor_sections_are_placed_on_the_page_the_driver_asks_for() {
        use super::Page;
        use crate::launch_monitor::{MonitorSettingsSection, SectionPlacement};
        let page = |placement| {
            Page::of_monitor_section(&MonitorSettingsSection {
                title: "",
                placement,
                restore: &[],
            })
        };
        assert_eq!(
            page(SectionPlacement::AfterLaunchMonitor),
            Page::LaunchMonitor
        );
        assert_eq!(
            page(SectionPlacement::LaunchMonitorAdvanced),
            Page::LaunchMonitor
        );
        assert_eq!(page(SectionPlacement::AfterVideo), Page::Replay);
        // The sidebar always lists the same ten pages, whatever the monitor.
        assert_eq!(Page::ALL.len(), 10);
        for (i, page) in Page::ALL.iter().enumerate() {
            assert_eq!(page.index(), i);
        }
    }

    /// Every text of one rendered frame with its position.
    fn rendered_texts(shapes: Vec<egui::epaint::ClippedShape>) -> Vec<(String, egui::Pos2)> {
        fn collect(shape: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
            match shape {
                egui::Shape::Text(text) => out.push((text.galley.text().to_string(), text.pos)),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        shapes.iter().for_each(|s| collect(&s.shape, &mut out));
        out
    }

    /// The MLM2PRO's settings keep the order users know, although the shell and
    /// the driver each contribute a part of the rows.
    #[test]
    fn sgo_page_shows_its_own_options_only() {
        let texts = rendered_page(LaunchMonitorKind::Sgo);
        let shown = |label: &str| texts.iter().any(|(text, _)| text == label);
        for label in [
            "Model:",
            "Ball Position Window",
            "Alignment Window",
            "Screen:",
            "Position:",
            "Size:",
            "Center",
            "Default (1x)",
            "Export Settings...",
            "Import Settings...",
            "Bottom Right",
            "Spin:",
            "Hand:",
            "Send Selected Club to Launch Monitor",
            "Ignore Full Shots Without Spin",
            "Show Ball Position While Placing the Ball",
            "Auto-Connect Launch Monitor",
        ] {
            assert!(shown(label), "{label}: {texts:?}");
        }
        // The place menus are one width: their closed text may be truncated.
        assert!(
            texts
                .iter()
                .any(|(text, _)| text.starts_with("Automatic (main scre")),
            "{texts:?}"
        );
        // The monitor menu is one width: the closed text may be truncated.
        assert!(
            texts
                .iter()
                .any(|(text, _)| text.starts_with("Square Golf (Home /")),
            "{texts:?}"
        );
        for label in [
            "Connection Mode:",
            "Wi-Fi Setup",
            "Third-Party Authorization",
            "Device Name:",
        ] {
            assert!(!shown(label), "{label}");
        }
    }

    #[test]
    fn mlm2xpro_page_shows_its_own_options_only() {
        let texts = rendered_page(LaunchMonitorKind::Mlm2xPro);
        let shown = |label: &str| texts.iter().any(|(text, _)| text == label);
        for label in [
            // The grouped menu closes on the group name, not the driver's.
            "Rapsodo",
            // The driver's rows sit inside the generic Launch Monitor card:
            // the mode with its note, the ball with the box-balls note, the
            // device name and the club checkbox.
            "Connection Mode:",
            "Shot data over V3 Bluetooth. No shot videos.",
            "Ball:",
            "The MLM2XPRO comes with Titleist Pro V1 or Callaway Chrome Tour \
             RPT balls: pick the one in your box.",
            "Extra Device Name:",
            "Send Selected Club to Launch Monitor",
            "Auto-Connect Launch Monitor",
            // The numbers live under the collapsed Advanced heading.
            "Advanced",
            // The MLM menu group carries the Model row on every its page.
            "Model:",
            "Auto (looking...)",
        ] {
            assert!(shown(label), "{label}: {texts:?}");
        }
        for label in [
            "Wi-Fi Setup",
            "Device Name:",
            // The session type is gone: the unit is always told Courses.
            "Session Type:",
            // Collapsed, so their rows are not drawn until it is opened.
            "Air Pressure:",
            "Temperature:",
            "Sleep After:",
        ] {
            assert!(!shown(label), "{label}");
        }
    }

    /// Every text on the Settings page's Simulator section, with the settings
    /// `with` shapes.
    fn rendered_simulator_section(
        with: impl FnOnce(&mut crate::settings::AppSettings),
    ) -> Vec<(String, egui::Pos2)> {
        let temp_guard = crate::testdirs::TempDirGuard::new("sim-section");
        let dir = temp_guard.path().join(format!(
            "mlm2pro-sim-section-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(with);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());
        // The Simulator section's place in the navigation tree.
        let active = super::Page::Simulator.index();
        egui_ctx.data_mut(|d| d.insert_temp(egui::Id::new("settings_tree_active"), active));
        let state = ctx.snapshot();

        // Tall enough to show the whole page without scrolling.
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 6000.0),
            )),
            ..Default::default()
        };
        let mut texts = Vec::new();
        for _ in 0..3 {
            let output = egui_ctx.run(input.clone(), |egui_ctx| {
                egui::CentralPanel::default()
                    .show(egui_ctx, |ui| super::render(&mut app, ui, &state));
            });
            texts = rendered_texts(output.shapes);
        }
        let _ = std::fs::remove_dir_all(&dir);
        texts
    }

    /// The Simulator section: the menu, the address rows that follow the
    /// choice, and the two checkboxes with their notes, word for word.
    #[test]
    fn the_simulator_section_shows_its_rows_and_notes() {
        let texts = rendered_simulator_section(|_| {});
        let all: String = texts
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let shown = |label: &str| texts.iter().any(|(text, _)| text == label);
        let has = |fragment: &str| all.contains(fragment);

        // The menu, with the stored choice shown.
        assert!(shown("Simulator:"));
        assert!(shown("Auto"));
        // Auto has no address of its own: the rows are gone, the weak note
        // says the simulators here are found by themselves.
        assert!(!shown("Simulator IP Address:"));
        assert!(!shown("Simulator Port:"));
        assert!(has("Simulators on this computer are found by themselves."));

        // The two checkboxes and their notes, word for word.
        assert!(shown("Connect Automatically"));
        assert!(has(
            "Looks for a simulator on this computer and connects when it finds one."
        ));
        assert!(shown("Tournament Mode"));
        assert!(has(
            "Test shots are off, and values the app makes up are not sent."
        ));
        assert!(has(
            "Launch monitor estimates are still sent outside recorded Pureplay rounds."
        ));
        // The general mode is never described as "measured values only".
        assert!(!has("measured values only"));
    }

    /// A named choice — and Custom — shows the address and the port rows.
    #[test]
    fn the_simulator_section_shows_address_rows_for_a_named_choice() {
        let texts = rendered_simulator_section(|s| {
            s.open_connect.simulator = crate::settings::Simulator::Custom;
        });
        let shown = |label: &str| texts.iter().any(|(text, _)| text == label);
        assert!(shown("Simulator:"));
        assert!(shown("Custom"));
        assert!(shown("Simulator IP Address:"));
        assert!(shown("Simulator Port:"));
        // No "found by themselves" note while an address is on the page.
        let all: String = texts
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!all.contains("found by themselves"));
        // A loopback address is still searched for; a fixed one is not, and
        // the auto-connect note says what it does instead.
        let loopback = rendered_simulator_section(|s| {
            s.open_connect.simulator = crate::settings::Simulator::Custom;
            s.open_connect.gs_pro_ip = "127.0.0.1".into();
        });
        assert!(loopback.iter().any(|(text, _)| text
            == "Looks for a simulator on this computer and connects when it finds one."));
        let fixed = rendered_simulator_section(|s| {
            s.open_connect.simulator = crate::settings::Simulator::Custom;
            s.open_connect.gs_pro_ip = "192.0.2.50".into();
        });
        assert!(fixed
            .iter()
            .any(|(text, _)| text == "Keeps trying this address until it connects."));
    }

    /// The Settings page's plain-text build line, pinned at the bottom of
    /// the section list: the same source the update check reads, so the two
    /// can never disagree — and a build nothing was tagged as never claims
    /// a preview number it is not. The line belongs to the page, not to one
    /// section: this renders the Application section and finds it there.
    #[test]
    fn the_settings_page_shows_the_build_line() {
        // The line's shape for every case the workflow can bake in.
        let version = crate::updates::parse_release_tag(env!("CARGO_PKG_VERSION")).unwrap();
        let base = format!("{}.{}.{}", version.major, version.minor, version.patch);
        assert_eq!(
            crate::updates::build_line_from(None),
            format!("Build: {base} (local build)")
        );
        assert_eq!(
            crate::updates::build_line_from(Some("preview-2-0-0-9")),
            "Build: 2.0.0 preview 9"
        );
        assert_eq!(
            crate::updates::build_line_from(Some("v2.0.0")),
            "Build: 2.0.0"
        );

        // The line shows on a section that is not the Debug one.
        let temp_guard = crate::testdirs::TempDirGuard::new("debug-build");
        let dir = temp_guard.path().join(format!(
            "mlm2pro-debug-build-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());
        // The first section in the navigation tree: the line is pinned to
        // the column beside it, on every section.
        let active = super::Page::Appearance.index();
        egui_ctx.data_mut(|d| d.insert_temp(egui::Id::new("settings_tree_active"), active));
        let state = ctx.snapshot();
        // Tall enough to show the whole page without scrolling.
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 6000.0),
            )),
            ..Default::default()
        };
        let mut texts = Vec::new();
        for _ in 0..3 {
            let output = egui_ctx.run(input.clone(), |egui_ctx| {
                egui::CentralPanel::default()
                    .show(egui_ctx, |ui| super::render(&mut app, ui, &state));
            });
            texts = rendered_texts(output.shapes);
        }
        let _ = std::fs::remove_dir_all(&dir);
        let line = crate::updates::build_line();
        assert!(
            texts.iter().any(|(text, _)| *text == line),
            "the Settings page shows the build line {line:?}"
        );
    }

    /// Every text of every Settings page while `kind` is the active monitor,
    /// with the settings `with` shapes, page by page (1280 px wide).
    fn rendered_pages(
        kind: LaunchMonitorKind,
        with: impl FnOnce(&mut crate::settings::AppSettings),
    ) -> Vec<(super::Page, Vec<(String, egui::Pos2)>)> {
        let temp_guard = crate::testdirs::TempDirGuard::new("settings-order");
        let dir = temp_guard.path().join(format!(
            "mlm2pro-settings-order-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| s.monitors.active_monitor = kind);
        ctx.update_settings(with);
        ctx.update_ui(|ui| ui.active_monitor = kind);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());
        let state = ctx.snapshot();

        // Tall enough to show a whole page without scrolling.
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 6000.0),
            )),
            ..Default::default()
        };
        let mut pages = Vec::new();
        for page in super::Page::ALL {
            super::show_page(&egui_ctx, page);
            let mut texts = Vec::new();
            for _ in 0..3 {
                let output = egui_ctx.run(input.clone(), |egui_ctx| {
                    egui::CentralPanel::default()
                        .show(egui_ctx, |ui| super::render(&mut app, ui, &state));
                });
                texts = rendered_texts(output.shapes);
            }
            pages.push((page, texts));
        }
        let _ = std::fs::remove_dir_all(&dir);
        pages
    }

    /// The texts of all pages together (positions only mean something within
    /// one page).
    fn rendered_page(kind: LaunchMonitorKind) -> Vec<(String, egui::Pos2)> {
        rendered_pages(kind, |_| {})
            .into_iter()
            .flat_map(|(_, texts)| texts)
            .collect()
    }

    /// The texts of one page.
    fn page_texts(
        pages: &[(super::Page, Vec<(String, egui::Pos2)>)],
        page: super::Page,
    ) -> &[(String, egui::Pos2)] {
        &pages.iter().find(|(p, _)| *p == page).expect("the page").1
    }

    #[test]
    fn mlm2pro_settings_keep_their_order_on_the_page() {
        use super::Page;
        use crate::launch_monitor::mlm2pro::ConnectionMode;
        let pages = rendered_pages(LaunchMonitorKind::Mlm2Pro, |s| {
            s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        });
        // In the page, labels in the order given (one column of one page).
        let in_order = |page: Page, labels: &[&str]| {
            let texts = page_texts(&pages, page);
            let mut last = f32::NEG_INFINITY;
            for label in labels {
                let found: Vec<&egui::Pos2> = texts
                    .iter()
                    .filter(|(text, pos)| text == label && pos.x > 220.0)
                    .map(|(_, pos)| pos)
                    .collect();
                assert_eq!(found.len(), 1, "{label}: {texts:?}");
                assert!(found[0].y > last, "{label} is out of order");
                last = found[0].y;
            }
        };
        // The sidebar lists the ten pages in order.
        let texts = page_texts(&pages, Page::Appearance);
        let mut last = f32::NEG_INFINITY;
        for page in Page::ALL {
            let y = texts
                .iter()
                .find(|(text, pos)| text == page.title() && pos.x < 220.0)
                .unwrap_or_else(|| panic!("{} is in the sidebar", page.title()))
                .1
                .y;
            assert!(y > last, "{} is out of order", page.title());
            last = y;
        }
        in_order(
            Page::LaunchMonitor,
            &[
                "Auto-Connect Launch Monitor",
                "Ball:",
                "Device Name:",
                "Reconnect Wait Time:",
            ],
        );
        // The storage rows are on their page; the rows that need an MLM unit
        // sit, in order, in the "Shot Videos" card of the Replay page.
        in_order(
            Page::ShotsStorage,
            &[
                "Save Each Session in Its Own Folder",
                "Load Previous Shots on Startup",
            ],
        );
        in_order(
            Page::Replay,
            &[
                "Automatically Download Shot Videos",
                "Require Alignment Before Session",
                "Keep Alignment Level Sensor Active",
                "Reduce Live Video Quality (Slow Computers)",
            ],
        );
        assert!(
            page_texts(&pages, Page::LaunchMonitor)
                .iter()
                .any(|(text, _)| text == "Scan for Networks"),
            "shown although no backend is running yet"
        );
    }

    /// Bluetooth only has no Wi-Fi and no alignment: their cards start folded
    /// and open with a click on the title; Wi-Fi mode shows them open.
    #[test]
    fn bluetooth_only_starts_the_wifi_and_alignment_cards_folded() {
        use super::Page;
        use crate::launch_monitor::mlm2pro::ConnectionMode;
        let has = |pages: &[(Page, Vec<(String, egui::Pos2)>)], page, label: &str| {
            page_texts(pages, page).iter().any(|(t, _)| t == label)
        };
        let ble = rendered_pages(LaunchMonitorKind::Mlm2Pro, |_| {});
        assert!(
            has(&ble, Page::LaunchMonitor, "Wi-Fi Setup"),
            "the title stays"
        );
        assert!(
            !has(&ble, Page::LaunchMonitor, "Scan for Networks"),
            "folded"
        );
        assert!(has(&ble, Page::Replay, "Shot Videos"));
        assert!(
            !has(&ble, Page::Replay, "Require Alignment Before Session"),
            "folded"
        );
        // Not Third-Party Authorization's: it is Advanced, folded either way.
        assert!(!has(&ble, Page::LaunchMonitor, "Authorization Expires:"));
        let wifi = rendered_pages(LaunchMonitorKind::Mlm2Pro, |s| {
            s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        });
        assert!(has(&wifi, Page::LaunchMonitor, "Scan for Networks"), "open");
        assert!(
            has(&wifi, Page::LaunchMonitor, "Refresh"),
            "the picker row re-reads the computer's network"
        );
        assert!(has(&wifi, Page::Replay, "Require Alignment Before Session"));
    }

    /// The restore buttons cover what they must, and never what they must
    /// not: typed boxes, connections, Wi-Fi, the monitor choice and the
    /// like keep no "restore default" of their own.
    #[test]
    fn restore_lists_exclude_what_must_not_be_restored() {
        let all: Vec<&str> = super::APPEARANCE_RESTORE
            .iter()
            .chain(super::GENERAL_RESTORE)
            .chain(super::STORAGE_RESTORE)
            .chain(super::LAST_SHOT_RESTORE)
            .chain(super::SIMULATOR_RESTORE)
            .chain(super::LAUNCH_MONITOR_RESTORE)
            .chain(super::PUTTING_RESTORE)
            .chain(super::VIDEO_RESTORE)
            .chain(super::TABLET_RESTORE)
            .chain(super::DEBUG_RESTORE)
            .copied()
            .collect();
        for excluded in [
            "/OpenConnect/GsProIp",
            "/OpenConnect/GsProPort",
            "/OpenConnect/GsProExe",
            "/OpenConnect/ApiRelayPort",
            "/Monitors/ActiveMonitor",
            "/Monitors/Mlm2Pro/ConnectionMode",
            "/Monitors/Mlm2Pro/WifiSsid",
            "/Monitors/Mlm2Pro/WifiPassword",
            "/Monitors/Mlm2Pro/WifiMode",
            "/Monitors/Mlm2Pro/UsbBridge",
            "/Monitors/Mlm2Pro/BluetoothDeviceName",
            "/Monitors/Mlm2Pro/AlgoMode",
            "/Monitors/SquareGolf/Model",
            "/Putting/WebcamIndex",
            "/Putting/BallColor",
            "/Putting/CamPreviewWidth",
            "/Putting/PuttingPort",
            "/Putting/ExePath",
            "/Putting/AdditionalExeArgs",
            "/LaunchMonitor/CustomExportPath",
        ] {
            assert!(
                !all.contains(&excluded),
                "{excluded} must stay without a button"
            );
        }
        for expected in [
            "/ApplicationSettings/Theme",
            "/ApplicationSettings/DarkTheme",
            "/ApplicationSettings/ContrastLevel",
            "/ApplicationSettings/DesignStyle",
            "/ApplicationSettings/UiLayout",
            "/ApplicationSettings/UiScalePercent",
            "/ApplicationSettings/LogLevel",
            "/ApplicationSettings/RotateLogOnStartup",
            "/ApplicationSettings/BackupLogOnRotate",
            "/OpenConnect/AutoStartGsPro",
            "/OpenConnect/SkipGsProLauncher",
            "/OpenConnect/SplitPackets",
            "/OpenConnect/SplitPacketsBySimulator/InfiniteTees",
            "/OpenConnect/SplitPacketsBySimulator/MuniGolf",
            "/OpenConnect/SplitPacketsBySimulator/MaxBogey",
            "/OpenConnect/SplitPacketsBySimulator/PureplayOpenConnect",
            "/OpenConnect/WaitForClubData",
            "/OpenConnect/OpenApiStatus",
            "/OpenConnect/OpenApiIncludeBallDetected",
            "/OpenConnect/EnableApiRelay",
            "/LaunchMonitor/AutoStartLaunchMonitor",
            "/LaunchMonitor/ReconnectInterval",
            "/Putting/PuttingEnabled",
            "/Putting/UseNativePutting",
            "/Putting/OnlyLaunchWhenPutting",
            "/Video/AlignmentGateEnabled",
            "/Video/AutoResumeTiltStream",
            "/Video/AutoDownloadShotVideos",
            "/Video/AutoOpenShotReplay",
            "/Video/DecodeHardware",
            "/Video/EncodeHardware",
            "/Video/AutoLoadShotHistory",
            "/Video/GroupShotsBySession",
            "/Video/DontKeepVideos",
            "/Video/MaxSavedRounds",
            "/Video/MaxStorageMb",
            "/Video/ReduceLiveVideo",
            "/Video/ReplayAsPopup",
            "/Video/ReplayWaitForBoth",
            "/Video/ReplayView",
            "/Video/PopupView",
            "/Video/PopupLayout",
            "/Video/PopupLingerSecs",
            "/Video/PopupWindow",
            "/Video/BallPillEnabled",
            "/Video/BallPillWhen",
            "/Video/BallPillWindow",
        ] {
            assert!(all.contains(&expected), "{expected} needs a restore button");
        }
    }

    /// The page has no "Save Settings" button and no hint of one any more.
    #[test]
    fn no_save_settings_anywhere_on_the_page() {
        let texts = rendered_page(LaunchMonitorKind::Mlm2Pro);
        for (text, _) in &texts {
            assert!(
                !text.contains("Save Settings") && !text.contains("Save to switch"),
                "{text:?}"
            );
        }
    }

    /// A change waits while a pointer button is held — a slider or a typed
    /// number — and commits once, on release, with an Undo record.
    #[test]
    fn the_draft_commits_once_on_release() {
        let temp_guard = crate::testdirs::TempDirGuard::new("commit");
        let dir = temp_guard.path().join(format!(
            "mlm2pro-commit-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());

        app.settings_draft.open_connect.gs_pro_port = 1234;
        app.settings_dirty = true;
        let press = |pressed| egui::Event::PointerButton {
            pos: egui::pos2(10.0, 10.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };

        // While the button is held, nothing is committed.
        let _ = egui_ctx.run(
            egui::RawInput {
                events: vec![press(true)],
                ..Default::default()
            },
            |egui_ctx| super::commit_draft(&mut app, egui_ctx, false),
        );
        assert!(app.settings_dirty, "held: not yet");
        assert_eq!(ctx.get_settings().open_connect.gs_pro_port, 921);

        // On release it commits once, and the Undo bar remembers it.
        let _ = egui_ctx.run(
            egui::RawInput {
                events: vec![press(false)],
                ..Default::default()
            },
            |egui_ctx| super::commit_draft(&mut app, egui_ctx, false),
        );
        assert!(!app.settings_dirty);
        assert_eq!(ctx.get_settings().open_connect.gs_pro_port, 1234);
        assert!(app.undo.is_some(), "the Undo bar remembers it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C5-1: the Connection dropdown is a settings row like any other — its
    /// pick marks the draft dirty, so commit_draft saves and applies it.
    /// Before the fix the row wrote the pick into the draft without the flag,
    /// the commit returned early, and the next draft sync reverted the pick.
    #[test]
    fn the_connection_choice_marks_the_draft_dirty() {
        let temp_guard = crate::testdirs::TempDirGuard::new("tls-pick");
        let dir = temp_guard
            .path()
            .join(format!("mlm2pro-tls-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());
        let state = ctx.snapshot();
        assert_eq!(
            app.settings_draft.web.tls,
            crate::settings::WebTlsMode::HttpsFallback
        );

        // The centre of the first text equal to `text`, if drawn.
        let text_center = |output: &egui::FullOutput, text: &str| -> Option<egui::Pos2> {
            for shape in &output.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    if t.galley.text() == text {
                        return Some(t.visual_bounding_rect().center());
                    }
                }
            }
            None
        };
        let mut frame = |events: Vec<egui::Event>| -> egui::FullOutput {
            egui_ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 2000.0),
                    )),
                    events,
                    ..Default::default()
                },
                |egui_ctx| {
                    egui::CentralPanel::default().show(egui_ctx, |ui| {
                        super::render_tablet(&mut app, ui, &state);
                    });
                },
            )
        };
        let press = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };

        // Open the Connection dropdown on its current pick…
        let closed = frame(Vec::new());
        let combo = text_center(&closed, crate::settings::WebTlsMode::HttpsFallback.label())
            .expect("the Connection row shows its pick");
        frame(vec![egui::Event::PointerMoved(combo)]);
        frame(vec![press(combo, true)]);
        frame(vec![press(combo, false)]);
        frame(Vec::new());
        // …and pick another mode.
        let open = frame(Vec::new());
        let candidate = text_center(&open, crate::settings::WebTlsMode::HttpsOnly.label())
            .expect("the dropdown lists HTTPS only");
        frame(vec![egui::Event::PointerMoved(candidate)]);
        frame(vec![press(candidate, true)]);
        frame(vec![press(candidate, false)]);
        frame(Vec::new());

        assert_eq!(
            app.settings_draft.web.tls,
            crate::settings::WebTlsMode::HttpsOnly,
            "the pick reached the draft"
        );
        assert!(
            app.settings_dirty,
            "the pick marks the draft dirty, so the commit saves it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The rows that need an MLM unit moved out of the generic Video page
    /// into the driver's "Shot Videos" section: the Video page no longer
    /// draws them, the section draws them — under the same labels and keys.
    /// The replay opening moved back: the one "After Each Shot" choice sits
    /// on the Video page, next to the replay options.
    #[test]
    fn the_rapsodo_video_rows_live_in_the_shot_videos_section() {
        use super::Page;
        use crate::launch_monitor::mlm2pro::ConnectionMode;
        const MOVED: [&str; 3] = [
            "Automatically Download Shot Videos",
            "Reduce Live Video Quality (Slow Computers)",
            "Require Alignment Before Session",
        ];
        let pages = rendered_pages(LaunchMonitorKind::Mlm2Pro, |s| {
            s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        });
        // The moved rows sit under the "Shot Videos" card title of the
        // Replay page, exactly once each; the page's own cards are others.
        let replay = page_texts(&pages, Page::Replay);
        let title_y = replay
            .iter()
            .find(|(t, pos)| t == "Shot Videos" && pos.x > 220.0)
            .map(|(_, pos)| pos.y)
            .expect("the Shot Videos card title");
        for label in MOVED {
            let rows: Vec<_> = replay.iter().filter(|(t, _)| t == label).collect();
            assert_eq!(
                rows.len(),
                1,
                "{label} drawn {rows:?} — once, in the section"
            );
            assert!(
                rows[0].1.y > title_y,
                "{label} is not in the Shot Videos card"
            );
        }
        // The keep-the-zip switch moved to the Diagnostics page's "Shot
        // files" card: there exactly once, never in the section.
        let diagnostics = page_texts(&pages, Page::Diagnostics);
        let kept: Vec<_> = diagnostics
            .iter()
            .filter(|(t, _)| t == "Keep the unit's shot zip files")
            .collect();
        assert_eq!(
            kept.len(),
            1,
            "the switch drawn {kept:?} — once, on Diagnostics"
        );
        assert!(
            !replay
                .iter()
                .any(|(t, _)| t == "Keep the unit's shot zip files"),
            "the switch on Replay as well"
        );
        // The storage rows are on the Shots & Storage page, never on Replay.
        let storage = page_texts(&pages, Page::ShotsStorage);
        for label in [
            "Save Each Session in Its Own Folder",
            "Load Previous Shots on Startup",
        ] {
            assert!(storage.iter().any(|(t, _)| t == label), "{label}");
            assert!(!replay.iter().any(|(t, _)| t == label), "{label} on Replay");
        }
        // The one "After Each Shot" choice sits on the Replay page with the
        // replay options — never in the driver's section.
        let after: Vec<_> = replay
            .iter()
            .filter(|(t, _)| t == "After Each Shot:")
            .collect();
        assert_eq!(after.len(), 1, "the choice drawn {after:?}");

        // Square Golf: no such section, so the rows are nowhere on its pages.
        let sgo_video = rendered_page(LaunchMonitorKind::Sgo);
        for label in MOVED {
            assert!(
                !sgo_video.iter().any(|(t, _)| t == label),
                "{label} on the Square Golf page"
            );
        }
        // The choice is generic: every monitor's Replay page has it.
        assert!(
            sgo_video.iter().any(|(t, _)| t == "After Each Shot:"),
            "the choice is missing from the Square Golf page"
        );
    }

    /// Undo puts back exactly what the change altered, even after the driver
    /// wrote something unrelated in between.
    #[test]
    fn undo_restores_exactly_the_change_after_an_unrelated_driver_write() {
        use crate::launch_monitor::mlm2pro::settings::{BallType, LinkProfile};

        let temp_guard = crate::testdirs::TempDirGuard::new("undo");
        let dir = temp_guard.path().join(format!(
            "mlm2pro-undo-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());

        // The user changes the ball type.
        app.settings_draft.monitors.mlm2pro.ball_type = BallType::Premium;
        app.settings_dirty = true;
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            super::commit_draft(&mut app, egui_ctx, false)
        });
        assert_eq!(
            ctx.get_settings().monitors.mlm2pro.ball_type,
            BallType::Premium
        );
        assert!(app.undo.is_some());

        // The driver stores link data meanwhile — not undoable, and not
        // touched by the Undo.
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.native_wifi.link_cache.insert(
                "SERIAL".to_string(),
                LinkProfile {
                    comm_seed: "x".to_string(),
                    ..LinkProfile::default()
                },
            );
        });

        super::apply_undo(&mut app);
        assert_eq!(
            ctx.get_settings().monitors.mlm2pro.ball_type,
            BallType::default(),
            "the ball is back"
        );
        assert_eq!(
            ctx.get_settings()
                .monitors
                .mlm2pro
                .native_wifi
                .link_cache
                .len(),
            1,
            "the driver's data stays"
        );
        assert!(app.undo.is_none(), "the bar is gone after the Undo");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Boxes of a mode that is gone drop their unsaved texts (A.7): in USB
    /// mode the Wi-Fi boxes are not drawn, so no question may ask about them.
    #[test]
    fn boxes_of_gone_modes_drop_their_unsaved_texts() {
        use crate::launch_monitor::mlm2pro::ConnectionMode;
        use crate::ui::ActivePage;
        let temp_guard = crate::testdirs::TempDirGuard::new("gone-boxes");
        let dir = temp_guard.path().join(format!(
            "mlm2pro-gone-boxes-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        // A saved name the unit did not list keeps the name box drawn and
        // registered, which is what the unsaved-text question watches; it is
        // set before the shell takes its draft copy.
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.native_wifi.wifi_ssid = "OldNet".into();
            // Wi-Fi mode: the Wi-Fi card is open on the Launch Monitor page.
            s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        });
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());
        super::show_page(&egui_ctx, super::Page::LaunchMonitor);
        app.page = ActivePage::Settings;
        let state = ctx.snapshot();
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                super::render(&mut app, ui, &state);
            });
        });
        app.text_edits.fill("wifi_ssid", "HomeNet");
        let live = crate::settings::settings_document(&ctx.get_settings());
        assert!(
            app.text_edits.has_unsaved(&live),
            "the Wi-Fi name is unsaved"
        );
        // USB mode has no Wi-Fi join data: the boxes are gone.
        ctx.update_settings(|s| s.monitors.mlm2pro.connection_mode = ConnectionMode::Usb);
        app.settings_draft.monitors.mlm2pro.connection_mode = ConnectionMode::Usb;
        let state = ctx.snapshot();
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                super::render(&mut app, ui, &state);
            });
        });
        assert!(
            !app.text_edits.has_unsaved(&live),
            "a box nobody can see asks nothing"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Undoing the alignment gate has the same effect as the checkbox (A.9):
    /// a session waiting for its alignment is released, not just the value.
    #[test]
    fn undo_of_the_alignment_gate_applies_it() {
        use super::apply_undo;
        use crate::launch_monitor::mlm2pro::Mlm2ProContext;
        use crate::ui::form::UndoRecord;
        let temp_guard = crate::testdirs::TempDirGuard::new("gate-undo");
        let dir = temp_guard.path().join(format!(
            "mlm2pro-gate-undo-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());

        // A session waits for its alignment over a connected unit.
        ctx.set_native_rhost_connected(true);
        ctx.begin_alignment_hold();
        assert!(ctx.awaiting_alignment());

        app.undo = Some(UndoRecord::new(
            "Require Alignment Before Session".to_string(),
            vec![(
                "/Video/AlignmentGateEnabled".to_string(),
                serde_json::json!(false),
            )],
        ));
        apply_undo(&mut app);
        assert!(!ctx.get_settings().video.alignment_gate_enabled);
        assert!(
            !ctx.awaiting_alignment(),
            "the waiting session was released"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_settings_draft_keeps_the_backend_owned_fields() {
        // The draft merge is the live-save commit: it takes the user-editable
        // fields over and leaves the driver's link data, caches and window
        // places alone, so a commit can never roll them back.
        let mut live = crate::settings::distinctive::settings();
        let cache = live.monitors.mlm2pro.native_wifi.link_cache.clone();
        let mut draft = AppSettings::default();
        draft.open_connect.gs_pro_port = 1234;
        draft.video.auto_download_shot_videos = false;
        merge_settings_draft(&mut live, &draft);
        assert_eq!(live.open_connect.gs_pro_port, 1234);
        assert!(!live.video.auto_download_shot_videos);
        assert_eq!(
            live.monitors.mlm2pro.native_wifi.link_cache, cache,
            "link data survives the commit"
        );
        assert_eq!(
            live.monitors.mlm2pro.known_bluetooth_ids,
            crate::settings::distinctive::settings()
                .monitors
                .mlm2pro
                .known_bluetooth_ids
        );
    }

    #[test]
    fn status_api_addresses_are_clickable_links_when_host_is_known() {
        let temp_guard = crate::testdirs::TempDirGuard::new("status-api-links");
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir, tx);
        let egui_ctx = egui::Context::default();

        let text_center = |output: &egui::FullOutput, text: &str| -> Option<egui::Pos2> {
            for shape in &output.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    if t.galley.text() == text {
                        return Some(t.visual_bounding_rect().center());
                    }
                }
            }
            None
        };
        let press = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };

        let status = crate::web::DesktopStatus {
            enabled: true,
            port: 8099,
            tls_fingerprint: None,
            tls_warning: None,
            addresses: vec![crate::web::AddressInfo {
                host: "192.0.2.10".to_string(),
                adapter: "eth0".to_string(),
            }],
            pairing_code: None,
            pairing_expires_in_secs: None,
            paired: Vec::new(),
            error: None,
        };
        let frame = |status: &crate::web::DesktopStatus,
                     host: Option<&str>,
                     active: bool,
                     events: Vec<egui::Event>| {
            egui_ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 400.0),
                    )),
                    events,
                    ..Default::default()
                },
                |egui_ctx| {
                    egui::CentralPanel::default().show(egui_ctx, |ui| {
                        super::render_status_api_addresses(
                            ui,
                            &ctx.logger,
                            "http",
                            status,
                            host,
                            active,
                        );
                    });
                },
            )
        };

        let url = "http://192.0.2.10:8099/api/v1/status";
        let out = frame(&status, Some("192.0.2.10"), true, Vec::new());
        let pos = text_center(&out, url).expect("status URL is rendered");
        frame(
            &status,
            Some("192.0.2.10"),
            true,
            vec![egui::Event::PointerMoved(pos)],
        );
        // The link carries an `on_hover_text` tooltip. egui reports a widget
        // as not hovered for the single frame its tooltip first draws, so a
        // press on that frame misses the link. Two idle frames let the tooltip
        // appear and the hover settle back, so the press lands the way a real
        // user's click does: hover, see the URL, then press and release.
        frame(&status, Some("192.0.2.10"), true, Vec::new());
        frame(&status, Some("192.0.2.10"), true, Vec::new());
        frame(&status, Some("192.0.2.10"), true, vec![press(pos, true)]);
        frame(&status, Some("192.0.2.10"), true, vec![press(pos, false)]);
        assert!(
            ctx.logger
                .snapshot_arc()
                .contains("external open suppressed: url"),
            "clicking the link must route through crate::external::open_url"
        );

        // With no known address, the placeholder stays plain non-clickable text.
        ctx.logger.clear();
        let placeholder_status = crate::web::DesktopStatus {
            addresses: Vec::new(),
            ..status
        };
        let placeholder = "http://<this computer>:8099/api/v1/status";
        let out = frame(&placeholder_status, None, true, Vec::new());
        let pos = text_center(&out, placeholder).expect("placeholder URL is rendered");
        frame(
            &placeholder_status,
            None,
            true,
            vec![egui::Event::PointerMoved(pos)],
        );
        frame(&placeholder_status, None, true, Vec::new());
        frame(&placeholder_status, None, true, Vec::new());
        frame(&placeholder_status, None, true, vec![press(pos, true)]);
        frame(&placeholder_status, None, true, vec![press(pos, false)]);
        assert!(
            !ctx.logger
                .snapshot_arc()
                .contains("external open suppressed: url"),
            "placeholder URL must not be clickable"
        );
    }

    /// The links follow the address the page's QR uses — the "Page Address:"
    /// pick, not blindly the first one — and are plain non-clickable text
    /// while the Status API or the page is off: nothing serves them then.
    #[test]
    fn status_api_links_follow_the_picked_address_and_go_plain_when_off() {
        let temp_guard = crate::testdirs::TempDirGuard::new("status-api-links-off");
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir, tx);
        let egui_ctx = egui::Context::default();

        let text_center = |output: &egui::FullOutput, text: &str| -> Option<egui::Pos2> {
            for shape in &output.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    if t.galley.text() == text {
                        return Some(t.visual_bounding_rect().center());
                    }
                }
            }
            None
        };
        let press = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };

        // Two addresses: the first is not the one the QR picked.
        let status = crate::web::DesktopStatus {
            enabled: true,
            port: 8099,
            tls_fingerprint: None,
            tls_warning: None,
            addresses: vec![
                crate::web::AddressInfo {
                    host: "192.0.2.10".to_string(),
                    adapter: "eth0".to_string(),
                },
                crate::web::AddressInfo {
                    host: "192.0.2.20".to_string(),
                    adapter: "wlan0".to_string(),
                },
            ],
            pairing_code: None,
            pairing_expires_in_secs: None,
            paired: Vec::new(),
            error: None,
        };
        let frame = |host: Option<&str>, active: bool, events: Vec<egui::Event>| {
            egui_ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 400.0),
                    )),
                    events,
                    ..Default::default()
                },
                |egui_ctx| {
                    egui::CentralPanel::default().show(egui_ctx, |ui| {
                        super::render_status_api_addresses(
                            ui,
                            &ctx.logger,
                            "http",
                            &status,
                            host,
                            active,
                        );
                    });
                },
            )
        };

        // On: the picked address (the second one) is the link, the first is
        // not rendered at all.
        let picked_url = "http://192.0.2.20:8099/api/v1/status";
        let out = frame(Some("192.0.2.20"), true, Vec::new());
        assert!(
            text_center(&out, picked_url).is_some(),
            "the picked address must be the link"
        );
        assert!(
            text_center(&out, "http://192.0.2.10:8099/api/v1/status").is_none(),
            "the first address must not be used"
        );

        // Off (the page or the Status API off): the same URL is rendered as
        // plain text, and pressing it opens nothing.
        ctx.logger.clear();
        let out = frame(Some("192.0.2.20"), false, Vec::new());
        let pos = text_center(&out, picked_url).expect("off URL is rendered as text");
        frame(
            Some("192.0.2.20"),
            false,
            vec![egui::Event::PointerMoved(pos)],
        );
        frame(Some("192.0.2.20"), false, Vec::new());
        frame(Some("192.0.2.20"), false, Vec::new());
        frame(Some("192.0.2.20"), false, vec![press(pos, true)]);
        frame(Some("192.0.2.20"), false, vec![press(pos, false)]);
        assert!(
            !ctx.logger
                .snapshot_arc()
                .contains("external open suppressed: url"),
            "an off Status API must not serve clickable links"
        );
    }
}
