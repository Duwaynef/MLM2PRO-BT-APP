use crate::launch_monitor::{ArmIntent, MonitorAction, MonitorCommand, MonitorUiContext};
use crate::measurement::{format_shots_csv, ShotRecord};
use crate::settings::LastShotLevel;
use crate::state::{BackendCommand, SimulatorPhase, Tournament, UiState};
use crate::ui::AppShell;
use crate::ui::{sessions, shot_filters, shot_metrics, theme};
use chrono::Local;
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Why a test-shot button is greyed out, and where to turn it off. Shared
/// with the tablet page, which refuses the same way with the same words.
pub(crate) const TOURNAMENT_OFF_HINT: &str =
    "Test shots are off in Tournament Mode. Turn it off in Settings, Simulator section.";

/// Why a test-shot button is greyed out under Pureplay's written permission.
pub(crate) const PUREPLAY_OFF_HINT: &str = "Not sent to Pureplay.";

/// How long the test shot button must be held to open Advanced Test Shot.
pub(crate) const ADVANCED_TEST_SHOT_HOLD: Duration = Duration::from_secs(5);

/// A banner narrower than this is the minimum-width card: the round's badge
/// shortens so the one-line status keeps as much of itself as it can. The
/// status font never steps down and the banner never wraps: a status that
/// does not fit truncates with an ellipsis, its hover carries the whole
/// text, and the card's height stays put whatever the status says.
pub(crate) const NARROW_BANNER_WIDTH: f32 = 320.0;

// The cards and their control rows as the last frame laid them out, so the
// fit test can check the Home cards' rules without pixels: no card has more
// than two rows of controls under the banner, in any state and at any size,
// and the three cards always share the same top, bottom and height — and
// width, side by side — none bigger than another.
#[cfg(test)]
thread_local! {
    pub(crate) static HOME_CARDS: std::cell::RefCell<Vec<(&'static str, egui::Rect)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// One vertical band per control row, per card, with the number of
    /// cells the row was laid out in: the cards' fixed grids (Simulator 2x2,
    /// launch monitor 2x3, Putting 2x2) are checked from these.
    pub(crate) static HOME_ROWS: std::cell::RefCell<Vec<(&'static str, f32, f32, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The simulator card's choice: where it sits, what it shows and what
    /// its hover carries.
    pub(crate) static HOME_CHOICE: std::cell::RefCell<
        Vec<(egui::Rect, String, String)>,
    > = const { std::cell::RefCell::new(Vec::new()) };
    /// The Putting card's Auto Close button: the button rect and whether it
    /// was on, so the test can check the footprint never shifts between the
    /// states — a plain button like its neighbours, the state lives in its
    /// text.
    pub(crate) static HOME_AUTO_BTN:
        std::cell::RefCell<Vec<(egui::Rect, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The collapsed cards' clickable names: which card and the rect the
    /// click has to land in, so the fit test can click them like a user.
    pub(crate) static HOME_TITLES:
        std::cell::RefCell<Vec<(HomeChip, egui::Rect)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The Shot Data toolbar's hamburger button: it carries no text for the
    /// tests to find, so the last frame leaves its rect here for a click.
    pub(crate) static SHOT_MENU_BUTTON: std::cell::RefCell<Option<egui::Rect>> =
        const { std::cell::RefCell::new(None) };
    /// The Shot Data card's outer rect (frame with margins): the fit test
    /// checks it takes the height that is left and stays inside the window.
    pub(crate) static HOME_SHOT_CARD: std::cell::RefCell<Option<egui::Rect>> =
        const { std::cell::RefCell::new(None) };
}

/// Note one control row of `card`: its vertical band and its cell count, in
/// viewport coordinates.
#[cfg(test)]
pub(crate) fn note_card_rows(card: &'static str, top: f32, bottom: f32, cols: usize) {
    HOME_ROWS.with(|rows| rows.borrow_mut().push((card, top, bottom, cols)));
}
/// The status banner's text size: the same on every card's banner.
pub(crate) const STATUS_FONT: f32 = 16.0;
/// The relay's half of the badge's hover when the relay is on.
const RELAY_HOVER: &str =
    "Tournament Mode is on and the relay is on: shots from the relay cannot be checked.";

pub fn render(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    #[cfg(test)]
    {
        // The fit test reads the last frame's cards and rows: start every
        // frame with a clean list.
        HOME_CARDS.with(|c| c.borrow_mut().clear());
        HOME_ROWS.with(|r| r.borrow_mut().clear());
        HOME_CHOICE.with(|c| c.borrow_mut().clear());
        HOME_AUTO_BTN.with(|c| c.borrow_mut().clear());
        HOME_TITLES.with(|t| t.borrow_mut().clear());
        SHOT_MENU_BUTTON.with(|b| *b.borrow_mut() = None);
        HOME_SHOT_CARD.with(|c| *c.borrow_mut() = None);
    }
    let total_width = ui.available_width();
    let spacing = 8.0;
    // The three status cards stand off the window border by the same outer
    // margin as the Last Shot and Shot Data cards (CARD_SIDE_MARGIN each
    // side), so their width is a third of what is left inside that margin —
    // sized off the full width they would overflow the frame and widen the
    // whole page.
    let cards_width = total_width - 2.0 * CARD_SIDE_MARGIN as f32;
    let card_width = (cards_width - spacing * 2.0) / 3.0;
    let ctx = ui.ctx().clone();

    if let Some(warning) = &state.link_warning {
        render_link_warning(ui, &app.ctx, warning);
        ui.add_space(6.0);
    }

    // The three status cards' state is a saved setting: drawn, collapsed to
    // their headers, or replaced by chips in the toolbar.
    let cards_state = state.settings.home_panels.cards_state;
    let collapsed = cards_state == crate::settings::HomeCardsState::Collapsed;
    let cards_open = !collapsed
        && ctx
            .data(|d| d.get_temp::<bool>(egui::Id::new("home_cards_open")))
            .unwrap_or(true);
    if cards_state != crate::settings::HomeCardsState::TopBar {
        // The same outer margin as the Last Shot and Shot Data cards below,
        // so all five stand off the window border equally.
        let side = egui::Frame::new().inner_margin(egui::Margin::symmetric(CARD_SIDE_MARGIN, 0));
        side.show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                simulator_card(app, ui, state, card_width, cards_open);
                monitor_card(app, &ctx, ui, state, card_width, cards_open);
                putting_card(app, ui, state, card_width, cards_open);
            });
        });
        if collapsed {
            // A collapsed card's name opens that section's controls; the
            // popup floats over the frame, so nothing behind moves and the
            // cards stay collapsed.
            collapsed_card_popup(app, &ctx, state);
        } else {
            // The state never outlives the collapsed view it belongs to.
            ctx.data_mut(|d| {
                d.insert_temp::<Option<HomeChip>>(egui::Id::new("home_collapsed_popup"), None);
            });
        }
        ui.add_space(12.0);
    }

    // ── Hero metrics + Shot Data ────────────────────────────────────────
    // A small outer margin keeps the two cards off the window border.
    let side = egui::Frame::new().inner_margin(egui::Margin::symmetric(CARD_SIDE_MARGIN, 0));
    side.show(ui, |ui| render_hero_metrics(app, ui, state));
    ui.add_space(12.0);
    side.show(ui, |ui| render_shot_card(app, ui, state));
}

/// Dismissible warning banner for an unstable USB or Wi-Fi connection.
/// Drawn above the 3-card row so all three cards keep identical heights and
/// the launch monitor's 2x3 button grid is unchanged.
pub(crate) fn render_link_warning(
    ui: &mut egui::Ui,
    ctx: &crate::state::SharedContext,
    warning: &crate::state::LinkWarning,
) {
    let bg = warning.tone.color(ui.ctx());
    let fg = theme::on_status(ui.ctx(), bg);
    let mut dismiss = false;
    egui::Frame::new()
        .fill(bg)
        .corner_radius(theme::StyleTokens::of(ui.ctx()).card_radius)
        .inner_margin(egui::Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                theme::status_dot(ui, fg);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&warning.message)
                            .color(fg)
                            .size(14.0)
                            .strong(),
                    )
                    .wrap(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(egui::RichText::new("Dismiss").strong()).clicked() {
                        dismiss = true;
                    }
                });
            });
        });
    if dismiss {
        ctx.clear_link_warning();
    }
}

/// Horizontal outer margin (px) on each side of every Home card — the three
/// status cards, the Last Shot panel and the Shot Data card all stand off the
/// window border by this much, so none touches the edge and none is wider
/// than the room between the margins.
pub(crate) const CARD_SIDE_MARGIN: i8 = 6;

/// The Simulator software card: header, status banner with its badges and
/// the simulator's buttons. The top bar's chip popup reuses it as it is.
pub fn simulator_card(
    app: &mut AppShell,
    ui: &mut egui::Ui,
    state: &UiState,
    card_width: f32,
    cards_open: bool,
) {
    // ── Simulator Software card ─────────────────────────────────────
    collapsible_card(
        ui,
        card_width,
        cards_open,
        "simulator",
        |ui| {
            card_header_row(ui, "Simulator", HomeChip::Simulator, !cards_open, |ui| {
                // The selected handedness and club ride on the theme's
                // good green, like every other "set and ready" value.
                theme::pill(ui, &state.gspro_handed, theme::good(ui.ctx()));
                ui.strong("HAND:");
                ui.add_space(8.0);
                theme::pill(ui, &state.gspro_club, theme::good(ui.ctx()));
                ui.strong("CLUB:");
            });
            ui.add_space(6.0);
            // ONE badge in the status banner's row, directly under the
            // heading: the Tournament Mode state, turned into the warning
            // colour with a "!" while the relay's shots cannot be
            // checked (its hover then says both things). One badge leaves
            // the status as much room as it can; the round's text
            // shortens to "Round" on a narrow banner and a status that
            // still does not fit truncates — one line, hover carries the
            // rest, the card never grows.
            let palette = theme::Palette::of(ui.ctx());
            let narrow = ui.available_width() < NARROW_BANNER_WIDTH;
            let relay = state.relay_unverified;
            // The same status font as the other cards' banners at every
            // width; a long status truncates (its hover carries the rest)
            // instead of shrinking below them.
            let size = STATUS_FONT;
            let sim_bar = crate::status::SimulatorBar::from(state.simulator_link.phase);
            theme::status_banner_toned(
                ui,
                sim_bar.phrase(),
                sim_bar.tone(),
                size,
                |ui, banner_bg| {
                    let (base_text, base_hover, fill) = match state.tournament {
                        Tournament::Locked => (
                            if narrow { "Round" } else { "Tournament round" },
                            "A recorded Pureplay round is running: only \
                             measured shots can go out, and test shots and \
                             relay shots are refused.",
                            palette.readable(palette.good),
                        ),
                        Tournament::On => (
                            "Tournament",
                            "Tournament Mode is on: test shots are off, and \
                             values the app makes up are not sent. Launch \
                             monitor estimates are still sent outside \
                             recorded Pureplay rounds.",
                            palette.accent,
                        ),
                        // A relay warning without a tournament is not a state
                        // the app can reach; nothing shows.
                        Tournament::Off => ("", "", palette.warning),
                    };
                    if !base_text.is_empty() {
                        let (text, hover, fill) = if relay {
                            (
                                format!("{base_text}!"),
                                format!("{base_hover} {RELAY_HOVER}"),
                                palette.readable(palette.warning),
                            )
                        } else {
                            (base_text.to_string(), base_hover.to_string(), fill)
                        };
                        theme::small_badge(ui, &text, fill, &hover, banner_bg);
                    }
                    ui.add_space(4.0);
                },
                // The driver's own words stay on the desktop, in the hover;
                // the banner and the phone show the fixed phrase.
                &state.gspro_status,
            );
        },
        |ui| {
            ui.add_space(8.0);

            // One control row for the search and the choice, in the
            // card's fixed two cells: the phase button on the left, the
            // menu on the right — the same two cells in every phase, so
            // nothing jumps and no cell is ever added. The menu wears
            // the buttons' look and shows the live choice; once
            // connected it shows the connected simulator's name, its
            // port on the hover, even when the choice is Auto — the
            // name never needs a column of its own. The phase button
            // carries the search's state: Connect, Cancel while the
            // search runs (the chooser window is open while Choosing and
            // cancels it), Disconnect once connected. While the link is
            // busy the menu waits and says what to do first; the
            // Settings page's menu stays available in every phase.
            let phase = state.simulator_link.phase;
            let current = state.settings.open_connect.simulator;
            let choice_enabled = phase == SimulatorPhase::Idle;
            let waiting_hover = match phase {
                    SimulatorPhase::Idle => "",
                    SimulatorPhase::Looking => {
                        "Looking for a simulator: wait for it to finish, or cancel it, to change the choice."
                    }
                    SimulatorPhase::Choosing => {
                        "A list of simulators is open: pick one there, or cancel the search, to change the choice."
                    }
                    SimulatorPhase::Connecting => {
                        "Connecting: wait for it to finish to change the choice."
                    }
                    SimulatorPhase::Connected => "Disconnect first to change the simulator.",
                };
            // The menu's text: the connected simulator's name once the
            // link is up, the setting's label otherwise; the hover
            // carries the name and the port once connected, and the
            // whole label otherwise. The discovered labels already
            // carry their port, so the button shows the name and the
            // hover the port — never the port twice.
            let (menu_label, menu_hover) = if phase == SimulatorPhase::Connected {
                let full = state
                    .simulator
                    .as_ref()
                    .map(|t| t.label.as_str())
                    .filter(|label| !label.is_empty())
                    .unwrap_or("Simulator")
                    .to_string();
                match state.simulator.as_ref() {
                    Some(t) => {
                        let suffix = format!(" (port {})", t.port);
                        let name = full
                            .strip_suffix(&suffix)
                            .unwrap_or(full.as_str())
                            .to_string();
                        let hover = if full.ends_with(&suffix) {
                            full.clone()
                        } else {
                            format!("{full}{suffix}")
                        };
                        (name, hover)
                    }
                    None => (full.clone(), full.clone()),
                }
            } else {
                (current.label().to_string(), current.label().to_string())
            };
            let mut picked = current;
            #[cfg(test)]
            let row_top = ui.cursor().min.y;
            ui.columns(2, |cols| {
                match phase {
                    SimulatorPhase::Idle => {
                        if full_btn(&mut cols[0], "Connect")
                            .on_hover_text("Connect to the simulator")
                            .clicked()
                        {
                            app.ctx.send(BackendCommand::ConnectGsPro);
                        }
                    }
                    SimulatorPhase::Looking | SimulatorPhase::Connecting => {
                        if full_btn(&mut cols[0], "Cancel")
                            .on_hover_text("Stop looking for a simulator")
                            .clicked()
                        {
                            app.ctx.send(BackendCommand::CancelSimulatorChoice);
                        }
                    }
                    SimulatorPhase::Choosing => {
                        // The chooser window is open with the list and
                        // its own buttons (sync_chooser_window); this
                        // cell cancels the search.
                        if full_btn(&mut cols[0], "Cancel")
                            .on_hover_text("Stop looking for a simulator")
                            .clicked()
                        {
                            app.ctx.send(BackendCommand::CancelSimulatorChoice);
                        }
                    }
                    SimulatorPhase::Connected => {
                        if full_btn(&mut cols[0], "Disconnect")
                            .on_hover_text("Disconnect from the simulator")
                            .clicked()
                        {
                            app.ctx.send(BackendCommand::DisconnectGsPro);
                        }
                    }
                }
                // The choice, in the second cell: drawn exactly like
                // the card's buttons — same height, fill, border,
                // radius, text size and colour, hover, pressed and
                // disabled looks included — with a small caret at the
                // right so it still reads as a menu. The opened list is
                // a normal list of choices.
                let resp = choice_button(&mut cols[1], &menu_label, choice_enabled);
                #[cfg(test)]
                HOME_CHOICE.with(|c| {
                    c.borrow_mut()
                        .push((resp.rect, menu_label.clone(), menu_hover.clone()))
                });
                if resp.clicked() {
                    cols[1]
                        .ctx()
                        .memory_mut(|m| m.toggle_popup(egui::Id::new("home_sim_choice_list")));
                }
                egui::popup_below_widget(
                    &cols[1],
                    egui::Id::new("home_sim_choice_list"),
                    &resp,
                    egui::popup::PopupCloseBehavior::CloseOnClick,
                    |ui| {
                        for option in crate::settings::Simulator::ALL {
                            ui.selectable_value(&mut picked, option, option.label());
                        }
                    },
                );
                if choice_enabled {
                    resp.on_hover_text(&menu_hover);
                } else if phase == SimulatorPhase::Connected {
                    resp.on_disabled_hover_text(format!("{waiting_hover} {menu_hover}"));
                } else {
                    resp.on_disabled_hover_text(waiting_hover);
                }
            });
            if picked != current {
                // The same function the Settings page's menu and the
                // phone page's row go through: what the choice being
                // left had is remembered, and this one takes its path
                // and port — or its defaults the first time.
                app.ctx.update_settings(|s| s.apply_simulator(picked));
            }
            #[cfg(test)]
            note_card_rows("simulator", row_top, ui.cursor().min.y, 2);

            // The second control row: the test shots and the start.
            ui.add_space(6.0);
            #[cfg(test)]
            let row2_top = ui.cursor().min.y;
            ui.columns(2, |cols| {
                // Test shots: greyed out while Tournament Mode is on or
                // while a Pureplay simulator is the one connected —
                // Pureplay's written permission keeps them out of the
                // app whatever the mode says. The backend refuses them
                // too; this is the visible half.
                let tournament_on = state.tournament.active();
                let pureplay = state.pureplay_simulator_active();
                let test_resp = if tournament_on {
                    disabled_btn(&mut cols[0], "Tournament")
                        .on_disabled_hover_text(TOURNAMENT_OFF_HINT)
                } else if pureplay {
                    // Pureplay's written permission: the short label
                    // names the reason, like the tournament one.
                    disabled_btn(&mut cols[0], "Pureplay").on_disabled_hover_text(PUREPLAY_OFF_HINT)
                } else {
                    full_btn(&mut cols[0], "Send Test Shot")
                        .on_hover_text("Click for random test shot; hold 5s for Advanced Test Shot")
                };
                if !tournament_on && !pureplay {
                    let primary_down = cols[0].input(|i| i.pointer.primary_down());
                    if (primary_down || !test_resp.is_pointer_button_down_on())
                        && app
                            .test_shot_hold
                            .update(&test_resp, ADVANCED_TEST_SHOT_HOLD)
                    {
                        app.test_shot_hold_suppress_click = true;
                        app.show_advanced_test_shot = true;
                    }
                    if test_resp.clicked() {
                        if !std::mem::take(&mut app.test_shot_hold_suppress_click) {
                            app.ctx.send(BackendCommand::SendTestShot);
                        }
                    } else if !test_resp.is_pointer_button_down_on() {
                        app.test_shot_hold_suppress_click = false;
                    }
                } else {
                    // A disabled button takes no press: forget any hold.
                    app.test_shot_hold_suppress_click = false;
                }

                if full_btn(&mut cols[1], "Start Simulator").clicked() {
                    app.ctx.send(BackendCommand::StartGsPro);
                }
            });
            #[cfg(test)]
            note_card_rows("simulator", row2_top, ui.cursor().min.y, 2);
        },
    );
}

/// The launch monitor card: header pills, status banner and the monitor's
/// actions. The top bar's chip popup reuses it as it is.
pub fn monitor_card(
    app: &mut AppShell,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &UiState,
    card_width: f32,
    cards_open: bool,
) {
    // ── Launch monitor card ────────────────────────────────────────────
    let mut clicked = None;
    collapsible_card(
        ui,
        card_width,
        cards_open,
        "monitor",
        |ui| {
            card_header_row(
                ui,
                app.monitor.short_name,
                HomeChip::Monitor,
                !cards_open,
                |ui| {
                    let rssi_text = if state.lm_rssi.is_empty() {
                        "Signal --".to_string()
                    } else {
                        format!("Signal {} dBm", state.lm_rssi)
                    };
                    let rssi_bg = if state.lm_rssi.is_empty() {
                        theme::idle(&theme::Palette::of(ui.ctx()))
                    } else {
                        theme::rssi_color(ui.ctx(), &state.lm_rssi)
                    };
                    theme::pill(ui, &rssi_text, rssi_bg);

                    let batt_text = if state.lm_battery.is_empty() {
                        "Batt --".to_string()
                    } else {
                        format!("Batt {}", state.lm_battery)
                    };
                    let batt_bg = if state.lm_battery.is_empty() {
                        theme::idle(&theme::Palette::of(ui.ctx()))
                    } else {
                        theme::battery_color(ui.ctx(), &state.lm_battery)
                    };
                    theme::battery_pill(ui, &batt_text, batt_bg, state.lm_charging);
                    let cx = MonitorUiContext {
                        ctx: &app.ctx,
                        state,
                    };
                    app.monitor_panel.home_pills(ui, &cx);
                },
            );
            ui.add_space(6.0);
            let mstatus = app.ctx.monitor_status();
            let mon_bar = crate::status::MonitorBar::from(
                state
                    .monitor_link
                    .or_else(|| mstatus.as_ref().map(|s| s.link)),
                mstatus.as_ref().map(|s| s.armed).unwrap_or(false),
                state.arm_unconfirmed,
            );
            theme::status_banner_toned(
                ui,
                mon_bar.phrase(),
                mon_bar.tone(),
                16.0,
                |_ui, _bg| {},
                &state.lm_status,
            );
        },
        |ui| {
            ui.add_space(8.0);

            let generic = |label, hover, command| MonitorAction {
                label,
                hover,
                command,
            };
            let before = [
                generic("Connect", "", || MonitorCommand::Connect),
                generic("Disconnect", "", || MonitorCommand::Disconnect),
                generic("ARM", "", || MonitorCommand::Arm(ArmIntent::User)),
                generic("DISARM", "", || MonitorCommand::Disarm),
            ];
            let after = [generic(
                "Refresh",
                "Use this if the light is green but your shots do not show up",
                || MonitorCommand::Resubscribe,
            )];
            let actions: Vec<&MonitorAction> = before
                .iter()
                .chain(app.monitor_panel.home_actions())
                .chain(&after)
                .collect();
            for (row, actions) in actions.chunks(3).enumerate() {
                if row > 0 {
                    ui.add_space(6.0);
                }
                #[cfg(test)]
                let row_top = ui.cursor().min.y;
                ui.columns(3, |cols| {
                    for (col, action) in cols.iter_mut().zip(actions) {
                        let mut button = full_btn(col, action.label);
                        if !action.hover.is_empty() {
                            button = button.on_hover_text(action.hover);
                        }
                        if button.clicked() {
                            clicked = Some((action.command)());
                        }
                    }
                });
                #[cfg(test)]
                note_card_rows("monitor", row_top, ui.cursor().min.y, 3);
            }
        },
    );
    if let Some(command) = clicked {
        let cx = MonitorUiContext {
            ctx: &app.ctx,
            state,
        };
        let held_back = matches!(command, MonitorCommand::Connect)
            && app.monitor_panel.intercept_connect(ctx, &cx);
        if !held_back {
            app.ctx.send(command);
        }
    }
}

/// The Putting card: header, status banner and the putting buttons. The top
/// bar's chip popup reuses it as it is.
pub fn putting_card(
    app: &mut AppShell,
    ui: &mut egui::Ui,
    state: &UiState,
    card_width: f32,
    cards_open: bool,
) {
    // ── Putting card ────────────────────────────────────────────────
    collapsible_card(
        ui,
        card_width,
        cards_open,
        "putting",
        |ui| {
            card_header_row(ui, "Webcam Putting", HomeChip::Putting, !cards_open, |ui| {
                // Enable Webcam Putting (the master switch) off: "Off", nothing
                // else; with it on the pill shows whether putting is running.
                let (label, color) = if !state.settings.putting.putting_enabled {
                    ("Off", theme::idle(&theme::Palette::of(ui.ctx())))
                } else if state.putting_enabled {
                    ("Enabled", theme::good(ui.ctx()))
                } else {
                    ("Disabled", theme::idle(&theme::Palette::of(ui.ctx())))
                };
                theme::pill(ui, label, color);
            });
            ui.add_space(6.0);
            // The bar's own state with the master switch on; with it off the
            // card says so, and a monitor that putts from its own unit reads
            // as using that putting (status.rs: the one decision table).
            let bar = state
                .putting_bar
                .shown(state.active_monitor, state.settings.putting.putting_enabled);
            theme::status_banner_toned(ui, bar.phrase(), bar.tone(), 16.0, |_ui, _bg| {}, "");
        },
        |ui| {
            ui.add_space(8.0);

            // The master switch lives in Settings, never on this card: with it
            // off there is no Connect/Disconnect and Auto Close is greyed out.
            let master = state.settings.putting.putting_enabled;
            #[cfg(test)]
            let row_top = ui.cursor().min.y;
            ui.columns(2, |cols| {
                if !master || state.settings.putting.use_native_putting {
                    // Master off, or built-in putting (no Connect/Disconnect):
                    // keep the row height so the fixed 2x2 grid stays aligned.
                    cols[0].add_space(36.0);
                } else {
                    if full_btn(&mut cols[0], "Connect").clicked() {
                        app.ctx.send(BackendCommand::PuttingEnable);
                    }
                    if full_btn(&mut cols[1], "Disconnect").clicked() {
                        app.ctx.send(BackendCommand::PuttingDisable);
                    }
                }
            });
            #[cfg(test)]
            note_card_rows("putting", row_top, ui.cursor().min.y, 2);
            ui.add_space(6.0);

            #[cfg(test)]
            let row2_top = ui.cursor().min.y;
            ui.columns(2, |cols| {
                // A plain button of the buttons' look, like its
                // neighbours: the state lives in its text ("Auto Close:
                // On" / "Off"), the cell and the footprint stay the
                // same in both states. The second cell stays empty:
                // Advanced Test Shot has no button of its own any more
                // — it opens by holding the test shot button for five
                // seconds — and an empty cell stays empty.
                let auto_close = state.settings.putting.only_launch_when_putting;
                let label = if auto_close {
                    "Auto Close: On"
                } else {
                    "Auto Close: Off"
                };
                let resp = if master {
                    full_btn(&mut cols[0], label)
                } else {
                    disabled_btn(&mut cols[0], label)
                };
                #[cfg(test)]
                HOME_AUTO_BTN.with(|d| d.borrow_mut().push((resp.rect, auto_close)));
                let hover = if master {
                    "When on, putting opens with the camera as soon as the simulator \
                     selects the putter, and closes for every other club"
                } else {
                    super::PUTTING_OFF_HINT
                };
                if resp
                    .on_hover_text(hover)
                    .on_disabled_hover_text(hover)
                    .clicked()
                {
                    app.ctx.send(BackendCommand::PuttingToggleAutoClose);
                }
            });
            #[cfg(test)]
            note_card_rows("putting", row2_top, ui.cursor().min.y, 2);
        },
    );
}

fn render_hero_metrics(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // Not the one of an earlier session that is merely being looked at.
    let latest_shot = state
        .shots
        .first()
        .or_else(|| state.shot_store.first().map(|s| &s.shot));

    // The panel's fill is the page's, not a card's: the value cards inside
    // wear the cards.rs fill, the one the replay and Last Shot windows draw
    // on their own backgrounds — on a card-filled panel they were the panel,
    // and only the accent bars and the text showed. The stroke, corner and
    // margin stay theme::card's, so the panel still reads as a panel.
    let card = theme::card(ui)
        .fill(theme::Palette::of(ui.ctx()).surface)
        .show(ui, |ui| {
        // At the minimum window height there is no room for both the cards
        // and the shot table's rows, so the panel starts collapsed there and
        // the chevron opens it; everywhere else it starts open. The state is
        // the panel's alone: the status cards' own state — drawn, collapsed
        // or in the top bar — never touches it, in any of its three states.
        let level = last_shot_level(state, ui.ctx().screen_rect().height());
        let hint = format!("{} — click for {}", level.label(), level.next().label());
        let compact = level == LastShotLevel::Compact;
        // Compact is the one row where the title, its button, the shot's
        // label, the slim tiles and the "+N" all share a single centre line.
        // The row is allocated at the tile row's own height so every item
        // centres on that line — `ui.horizontal` centres them in the button
        // height instead and leaves the taller tiles off the line. Standard
        // and Expanded keep their tiles on rows of their own below.
        let row_height = if compact {
            collapsed_row_height(ui, state, latest_shot, level)
        } else {
            ui.spacing().interact_size.y
        };
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), row_height),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
            // The title itself opens or closes the panel in every level: the
            // accent bar and the text, and the pointer with a soft highlight
            // under it so it reads clickable.
            let (bar, _) =
                ui.allocate_exact_size(egui::vec2(3.5, 18.0), egui::Sense::hover());
            ui.painter().rect_filled(
                bar,
                2.0,
                theme::Palette::of(ui.ctx()).accent,
            );
            ui.add_space(2.0);
            // The hover highlight is last frame's hover, so it paints under
            // the text: the accent takes over the title under the pointer.
            let hover_id = egui::Id::new("last_shot_title_hovered");
            let mut rich = egui::RichText::new("Last Shot").size(18.0).strong();
            if ui
                .ctx()
                .data(|d| d.get_temp::<bool>(hover_id))
                .unwrap_or(false)
            {
                rich = rich.color(theme::Palette::of(ui.ctx()).accent);
            }
            let title = ui.add(egui::Button::new(rich).frame(false));
            ui.ctx()
                .data_mut(|d| d.insert_temp(hover_id, title.hovered()));
            if title.on_hover_text(&hint).clicked() {
                set_last_shot_level(&app.ctx, level.next());
            }
            let customize = ui
                .button("Customize")
                .on_hover_text(
                    "Choose which values this panel shows, in which order, and how much room they get",
                );
            ui.ctx().data_mut(|d| {
                d.insert_temp(egui::Id::new("home_panel_customize_button"), customize.rect)
            });
            if customize.clicked() {
                toggle_home_customize(ui.ctx(), HomeCard::Panel);
            }
            // The shot's own label and result beside the title: hideable in
            // this panel's Customize popup; the number alone by default,
            // the created date with the date setting on — the same setting
            // as the Last Shot window's header and the Shot Data table.
            let labels = &state.settings.home_panels;
            if let Some(shot) = latest_shot {
                if labels.show_shot {
                    let mut title = format!("Shot {}", shot.shot_number);
                    if labels.show_date {
                        if let Some(stored) = state.shot_store.first().filter(|s| s.shot == *shot) {
                            if let Some(at) = chrono::DateTime::from_timestamp(stored.created_at, 0)
                            {
                                let local = at.with_timezone(&chrono::Local);
                                title = format!("{title} · {}", local.format("%b %d %H:%M"));
                            }
                        }
                    }
                    ui.label(egui::RichText::new(title).strong());
                }
                if labels.show_result {
                    ui.weak(&shot.result);
                }
            }
            if compact {
                // Compact: the clickable title, Customize and the slim tiles
                // share this one row, on one centre line.
                render_collapsed_bar(ui, &app.ctx, state, latest_shot, level);
                return;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak(match latest_shot {
                    Some(_) => "most recent measurement",
                    None => "no shots yet -- connect and swing!",
                });
            });
        });
        if home_customize_open(ui.ctx()) == Some(HomeCard::Panel) {
            let hidden = hidden_panel_values(state, latest_shot);
            home_customize_popup(ui.ctx(), &app.ctx, state, HomeCard::Panel, &hidden);
        }
        if compact {
            return;
        }
        if level.one_row() {
            // Standard: the slim row of cards sits on its own row below the
            // header, as it always has.
            ui.horizontal(|ui| render_collapsed_bar(ui, &app.ctx, state, latest_shot, level));
            return;
        }
        ui.add_space(8.0);
        render_expanded_rows(ui, state, latest_shot);
    });
    // Where the Customize popup anchors: under the whole panel, so it never
    // covers the tiles. Read next frame.
    let rect = card.response.rect;
    ui.ctx()
        .data_mut(|d| d.insert_temp(egui::Id::new("home_panel_rect"), rect));
}

/// The Last Shot panel's tile sizing: one metrics row per Customize size
/// (`cards::TileLook`) — fonts, insets and gap together.
pub(crate) fn tile_sizing(state: &UiState) -> crate::ui::replay_stats::Sizing {
    crate::ui::replay_stats::Sizing::Tile(crate::ui::last_shot_window::cards::TileLook::of(
        state.settings.home_panels.last_shot_panel.density,
    ))
}

/// The picked values in their order as band cards: the shot's value, or the
/// dim dash when the shot lacks it, packed at the width each tile draws.
/// With auto-hide on and a shot in hand, the values the shot lacks are left
/// out at draw time — their boxes stay ticked, so they come back with the
/// data; with no shot at all the dashes stay, as they always did.
fn panel_cards(
    state: &UiState,
    latest_shot: Option<&ShotRecord>,
) -> Vec<crate::ui::replay_stats::StatCard> {
    let tiles: Vec<shot_metrics::ShotMetric> =
        latest_shot.map(shot_metrics::tiles).unwrap_or_default();
    let hide = state.settings.home_panels.auto_hide_empty && latest_shot.is_some();
    state
        .settings
        .home_panels
        .last_shot_panel
        .values
        .iter()
        .filter(|id| !hide || tiles.iter().any(|t| t.id == Some(**id)))
        .map(|id| {
            crate::ui::replay_stats::metric_card(
                *id,
                tiles.iter().find(|t| t.id == Some(*id)).cloned(),
            )
        })
        .collect()
}

/// The picked values the Last Shot panel's draw leaves out because the
/// current shot lacks them — the Customize popup's "(no data — hidden)"
/// footnote's list. Empty with no shot in hand: the dashes stay then.
fn hidden_panel_values(
    state: &UiState,
    latest_shot: Option<&ShotRecord>,
) -> Vec<crate::ui::shot_metrics::MetricId> {
    if !state.settings.home_panels.auto_hide_empty {
        return Vec::new();
    }
    let Some(shot) = latest_shot else {
        return Vec::new();
    };
    state
        .settings
        .home_panels
        .last_shot_panel
        .values
        .iter()
        .copied()
        .filter(|id| !shot_metrics::has_value(*id, shot))
        .collect()
}

/// The picked values the Shot Data table's draw leaves out because no shown
/// shot carries them — the same footnote's list for the table's popup. With
/// no rows shown there is nothing to judge, so none hide.
fn hidden_table_values(state: &UiState, shown: &[usize]) -> Vec<crate::ui::shot_metrics::MetricId> {
    if shown.is_empty() || !state.settings.home_panels.auto_hide_empty {
        return Vec::new();
    }
    state
        .settings
        .home_panels
        .shots_table
        .values
        .iter()
        .copied()
        .filter(|id| {
            !shown
                .iter()
                .any(|&i| shot_metrics::has_value(*id, &state.shot_store[i].shot))
        })
        .collect()
}

/// The height of the collapsed panel's one row: the tile row's own height
/// (the tallest card's), or the button height when there is nothing to show.
/// The row is allocated at this height so the title, the tiles and the "+N"
/// all centre on the same line.
fn collapsed_row_height(
    ui: &mut egui::Ui,
    state: &UiState,
    latest_shot: Option<&ShotRecord>,
    level: LastShotLevel,
) -> f32 {
    let cards = panel_cards(state, latest_shot);
    if cards.is_empty() {
        return ui.spacing().interact_size.y;
    }
    let sizing = tile_sizing(state);
    let slim = level.slim();
    let width = ui.available_width();
    let (_, row_h) = crate::ui::replay_stats::pack(ui, &cards, slim, width, true, sizing);
    row_h.max(ui.spacing().interact_size.y)
}

/// The collapsed panel: one row of the picked values in their order, as many
/// as fit, stretched evenly over the width like the replay band's row, and
/// the rest behind the "+N" — which expands the panel.
fn render_collapsed_bar(
    ui: &mut egui::Ui,
    ctx: &crate::state::SharedContext,
    state: &UiState,
    latest_shot: Option<&ShotRecord>,
    level: LastShotLevel,
) {
    let cards = panel_cards(state, latest_shot);
    if cards.is_empty() {
        if latest_shot.is_some() {
            ui.weak("No measured values for this shot.");
        }
        return;
    }
    let sizing = tile_sizing(state);
    let gap = sizing.gap();
    let width = ui.available_width();
    let slim = level.slim();
    let s0 = ui.spacing().item_spacing.x;
    // The "+N" button's width is its galley at the button text style plus
    // its padding — measured exactly as the button draws it.
    let btn_w_of = |hidden: usize, ui: &egui::Ui| -> f32 {
        if hidden == 0 {
            0.0
        } else {
            egui::WidgetText::from(format!("+{hidden}"))
                .into_galley(ui, None, f32::INFINITY, egui::TextStyle::Button)
                .size()
                .x
                + 2.0 * ui.spacing().button_padding.x
        }
    };
    // The button's width depends on how many values did not fit, and the
    // block the tiles are packed into depends on the button's width: settle
    // the two together (the digit count changes at most once or twice). The
    // block leaves the row's own item spacing (s0) before the button — the
    // spacing the block's advance adds — and the button ends at the row's
    // right edge.
    let mut btn_w = btn_w_of(0, ui);
    for _ in 0..4 {
        let block_w = (width - s0 - btn_w).max(40.0);
        let (rows, _) = crate::ui::replay_stats::pack(ui, &cards, slim, block_w, true, sizing);
        let n = rows.first().map(|r| r.len()).unwrap_or(0);
        let new_btn_w = btn_w_of(cards.len().saturating_sub(n), ui);
        let stable = (new_btn_w - btn_w).abs() < 0.5;
        btn_w = new_btn_w;
        if stable {
            break;
        }
    }
    // The final pack at the settled block width: the tiles fit inside it,
    // so nothing overflows the row.
    let block_w = (width - s0 - btn_w).max(40.0);
    let (rows, row_h) = crate::ui::replay_stats::pack(ui, &cards, slim, block_w, true, sizing);
    let n = rows.first().map(|r| r.len()).unwrap_or(0);
    let hidden = cards.len().saturating_sub(n);
    ui.allocate_ui_with_layout(
        egui::vec2(block_w, row_h),
        egui::Layout::top_down(egui::Align::LEFT),
        |ui| {
            let mut rects = Vec::new();
            crate::ui::replay_stats::draw_rows(
                ui,
                &cards,
                &rows,
                row_h,
                slim,
                &mut rects,
                sizing,
                Some(block_w),
            );
        },
    );
    if hidden > 0 {
        ui.spacing_mut().item_spacing.x = gap;
        let btn = ui.button(format!("+{hidden}"));
        #[cfg(test)]
        crate::ui::home::record_collapse_row_end(btn.rect.max.x);
        if btn
            .on_hover_text("More values — click to expand the panel")
            .clicked()
        {
            set_last_shot_level(ctx, LastShotLevel::Expanded);
        }
    } else {
        // No "+N": the justified tiles are the row's last element.
        #[cfg(test)]
        crate::ui::home::record_collapse_row_end(ui.cursor().min.x);
    }
}

#[cfg(test)]
thread_local! {
    /// The right edge the collapsed Last Shot row ends on — the "+N"
    /// button's right edge, or the tiles' when there is no button. The row
    /// must end exactly on the panel's right inner padding.
    static COLLAPSE_ROW_END: std::cell::Cell<f32> = const { std::cell::Cell::new(f32::NAN) };
}

#[cfg(test)]
pub fn record_collapse_row_end(x: f32) {
    COLLAPSE_ROW_END.with(|c| c.set(x));
}

#[cfg(test)]
pub fn last_collapse_row_end() -> f32 {
    COLLAPSE_ROW_END.with(|c| c.get())
}

/// The level the Last Shot card shows: the saved one, or — for a file that
/// never chose — Expanded on a tall window and Compact at the minimum height,
/// where the shot table needs the room.
pub(crate) fn last_shot_level(state: &UiState, screen_height: f32) -> LastShotLevel {
    state
        .settings
        .home_panels
        .last_shot_panel
        .level
        .unwrap_or(if screen_height >= 640.0 {
            LastShotLevel::Expanded
        } else {
            LastShotLevel::Compact
        })
}

/// Save the Last Shot card's level.
fn set_last_shot_level(ctx: &crate::state::SharedContext, level: LastShotLevel) {
    ctx.update_settings(|s| s.home_panels.last_shot_panel.level = Some(level));
}

/// The open panel: every picked value as a full card in even aligned rows,
/// stretched like the replay band — capped and scrolled in a short window so
/// the shot table below keeps its rows. A size that cannot show two full
/// rows in the band's room steps the drawn metrics down the ladder until two
/// do; the floor's rows scroll as they always did.
fn render_expanded_rows(ui: &mut egui::Ui, state: &UiState, latest_shot: Option<&ShotRecord>) {
    let cards = panel_cards(state, latest_shot);
    if cards.is_empty() {
        if latest_shot.is_some() {
            ui.weak("No measured values for this shot.");
        }
        return;
    }
    let width = ui.available_width();
    let avail = ui.available_height();
    // The shot card keeps at least this many table rows visible: five on a
    // normal window, three on the minimum height — but never more than the
    // table can show, so a short list does not hold room empty. The rows
    // past the cap scroll inside the panel, so no value is lost.
    let table_rows: f32 = if ui.ctx().screen_rect().height() >= 640.0 {
        5.0
    } else {
        3.0
    };
    let listed = state.shot_store.len().max(1) as f32;
    let table_scale = state.settings.home_panels.shots_table.density.scale();
    let reserve0 = 36.0 + table_rows.min(listed) * 32.0 * table_scale + 28.0 + 6.0;
    // A size that cannot show two full rows in the band's room steps down the
    // ladder until two do; a stepped size claims part of the table's keep to
    // make them room, and the floor's rows scroll as they always did. The
    // chosen size in the settings never changes — only what is drawn.
    let ladder = crate::ui::last_shot_window::cards::tile_ladder(
        state.settings.home_panels.last_shot_panel.density,
    );
    let mut chosen = ladder.len() - 1;
    for (i, look) in ladder.iter().enumerate() {
        let (rows, row_h) = crate::ui::replay_stats::pack(
            ui,
            &cards,
            false,
            width,
            false,
            crate::ui::replay_stats::Sizing::Tile(*look),
        );
        let reserve = if i == 0 {
            reserve0
        } else {
            reserve0.min((avail - (2.0 * row_h + look.gap)).max(0.0))
        };
        let (band_h, _) = band_height(rows.len(), row_h, look.gap, avail, reserve);
        let shown = ((band_h + look.gap) / (row_h + look.gap)).floor() as usize;
        if shown >= 2 {
            chosen = i;
            break;
        }
    }
    let look = ladder[chosen];
    let sizing = crate::ui::replay_stats::Sizing::Tile(look);
    let (mut rows, row_h) = crate::ui::replay_stats::pack(ui, &cards, false, width, false, sizing);
    let gap = look.gap;
    let reserve = if chosen == 0 {
        reserve0
    } else {
        reserve0.min((avail - (2.0 * row_h + gap)).max(0.0))
    };
    let (band_h, capped) = band_height(rows.len(), row_h, gap, avail, reserve);
    if capped {
        rows = crate::ui::replay_stats::pack(
            ui,
            &cards,
            false,
            (width - crate::ui::replay_stats::SCROLLBAR_W).max(40.0),
            false,
            sizing,
        )
        .0;
    }
    ui.allocate_ui_with_layout(
        egui::vec2(width, band_h),
        egui::Layout::top_down(egui::Align::LEFT),
        |ui| {
            if capped {
                egui::ScrollArea::vertical()
                    .id_salt("home_last_shot_rows")
                    .auto_shrink([false, true])
                    .max_height(band_h)
                    .scroll_bar_visibility(
                        egui::containers::scroll_area::ScrollBarVisibility::AlwaysVisible,
                    )
                    .show(ui, |ui| {
                        let mut rects = Vec::new();
                        crate::ui::replay_stats::draw_rows(
                            ui,
                            &cards,
                            &rows,
                            row_h,
                            false,
                            &mut rects,
                            sizing,
                            Some(ui.available_width()),
                        );
                    });
            } else {
                let mut rects = Vec::new();
                crate::ui::replay_stats::draw_rows(
                    ui,
                    &cards,
                    &rows,
                    row_h,
                    false,
                    &mut rects,
                    sizing,
                    Some(ui.available_width()),
                );
            }
        },
    );
}

/// The open panel's band: how tall it is, and whether it scrolls. The band
/// ends on a whole card row when it is capped — a scroll area that began
/// mid-card showed half a card's text with no way to reach it without
/// scrolling past it. Uncapped it is exactly the rows: allocating the
/// whole-row cap left empty space inside the card on a tall window, the cap
/// being as many whole rows as *could* fit, not as many as there are.
fn band_height(
    n_rows: usize,
    row_h: f32,
    gap: f32,
    available_height: f32,
    reserve: f32,
) -> (f32, bool) {
    let rows_h = n_rows as f32 * row_h + (n_rows as f32 - 1.0).max(0.0) * gap;
    // The cap ends on a whole card row: as many whole rows as fit; the rest
    // scroll.
    let cap = (available_height - reserve).max(row_h);
    let whole = ((cap + gap) / (row_h + gap)).floor().max(1.0) as usize;
    let band_h = whole as f32 * row_h + (whole as f32 - 1.0) * gap;
    if rows_h > band_h + 0.5 {
        (band_h, true)
    } else {
        (rows_h.max(row_h), false)
    }
}

fn render_shot_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let card = theme::card(ui).show(ui, |ui| {
        // The rows the filters leave: indexes into the store, newest first.
        let filtering = app.shot_filters.is_filtering();
        let shown = shot_filters::matching(&state.shot_store, &app.shot_filters);
        // The export feedback the old button used to carry: it stands beside
        // the hamburger for the two seconds after an export.
        let feedback = app
            .export_feedback
            .map(|(ok, _)| if ok { "Exported!" } else { "Export Failed" });
        // The filter controls join the header when they fit beside its other
        // controls, and take their own row only when they truly do not: a
        // narrow window never clips them, and setting a Club or a Show choice
        // never makes a second row by itself — the boxes do not change size.
        let inline = filter_row_fits_inline(
            ui,
            filtering,
            state.shot_store.len(),
            shown.len(),
            app.shot_filters.active_rules(),
            feedback,
        );
        ui.horizontal(|ui| {
            theme::section_title(ui, "Shot Data");
            if inline {
                filter_controls(app, ui, state, &shown);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Added first -> flush right: the hamburger menu, then
                // Customize beside it, then the session picker. Sessions,
                // Clear All and the CSV exports live in the menu.
                let burger = hamburger_button(ui);
                if burger.clicked() {
                    toggle_shot_menu(ui.ctx(), burger.rect);
                }
                if ui
                    .button("Customize")
                    .on_hover_text(
                        "Choose which columns this table shows, in which order, and how much room they get",
                    )
                    .clicked()
                {
                    toggle_home_customize(ui.ctx(), HomeCard::Table);
                }
                sessions::picker(ui, &app.ctx, state);
                if let Some(text) = feedback {
                    ui.weak(text);
                }
            });
        });
        if !inline {
            // The stable second row: the same controls, always here at this
            // width, so nothing shifts when a filter turns on or off.
            ui.horizontal(|ui| {
                filter_controls(app, ui, state, &shown);
            });
        }
        shot_data_menu(app, ui, state);
        let asked_for = app.confirm_clear_shots.as_ref();
        if asked_for.is_some_and(|list| !Arc::ptr_eq(list, &state.shot_store)) {
            app.confirm_clear_shots = None;
        }
        if home_customize_open(ui.ctx()) == Some(HomeCard::Table) {
            let hidden = hidden_table_values(state, &shown);
            home_customize_popup(ui.ctx(), &app.ctx, state, HomeCard::Table, &hidden);
        }
        if app.confirm_clear_shots.is_some() {
            render_clear_choice(app, ui, state);
        }

        ui.add_space(8.0);
        // Themed striped-row color for the table (egui uses faint_bg_color).
        ui.visuals_mut().faint_bg_color = theme::stripe(ui.ctx());
        // The columns follow the window. At high UI scales, or after the user
        // widened some, they can still need more room than there is.
        egui::ScrollArea::horizontal()
            .id_salt("shot_table_hscroll")
            .show(ui, |ui| {
                render_shot_table(app, ui, state, &shown);
            });
    });
    #[cfg(test)]
    HOME_SHOT_CARD.with(|c| *c.borrow_mut() = Some(card.response.rect));
    #[cfg(not(test))]
    drop(card);
}

/// The filter controls: the club menu, the Show menu, the Advanced button
/// with its active-rule count, the "shown of total" count and, while
/// filtering, Clear filters. The same controls in the header or in their own
/// row.
fn filter_controls(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState, shown: &[usize]) {
    // The chosen club is gone from the list (another session was loaded):
    // back to All, never a filter that matches nothing by accident.
    let clubs = shot_filters::clubs_in(&state.shot_store);
    if !app.shot_filters.club.is_empty() && !clubs.contains(&app.shot_filters.club) {
        app.shot_filters.club = String::new();
    }
    let club_label = if app.shot_filters.club.is_empty() {
        "Club: All".to_string()
    } else {
        format!("Club: {}", club_menu_label(&app.shot_filters.club))
    };
    let mut pick: Option<String> = None;
    egui::ComboBox::from_id_salt("shot_filter_club")
        .width(138.0)
        .selected_text(club_label)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(app.shot_filters.club.is_empty(), "All")
                .clicked()
            {
                pick = Some(String::new());
            }
            for club in &clubs {
                let selected = *club == app.shot_filters.club;
                if ui
                    .selectable_label(selected, club_menu_label(club))
                    .clicked()
                {
                    pick = Some(club.clone());
                }
            }
        })
        .response
        .on_hover_text("Show one club's shots, or all of them");
    if let Some(club) = pick {
        app.shot_filters.club = club;
    }

    // The Show menu: the choice lives in the filters, the menu only changes it.
    egui::ComboBox::from_id_salt("shot_filter_kind")
        .width(138.0)
        .selected_text(app.shot_filters.kind.label())
        .show_ui(ui, |ui| {
            for option in shot_filters::ShotKind::ALL {
                ui.selectable_value(&mut app.shot_filters.kind, option, option.option());
            }
        })
        .response
        .on_hover_text("Show the full swings, the putts, or both");

    let rules = app.shot_filters.active_rules();
    let label = if rules > 0 {
        format!("Advanced ({rules})")
    } else {
        "Advanced".to_string()
    };
    if ui
        .button(label)
        .on_hover_text("Filter by any column's value, shown or hidden")
        .clicked()
    {
        app.open_shot_filters(ui.ctx());
    }
    ui.weak(format!("{} of {}", shown.len(), state.shot_store.len()));
    if app.shot_filters.is_filtering()
        && ui
            .button("Clear filters")
            .on_hover_text("Back to every shot: the club, the Show choice and every rule")
            .clicked()
    {
        app.shot_filters.clear();
    }
}

/// A club as the menu shows it: the empty one reads "(none)".
fn club_menu_label(club: &str) -> String {
    if club.is_empty() {
        "(none)".to_string()
    } else {
        club.to_string()
    }
}

/// Whether the filter controls fit beside the header's other controls at
/// this width. Measured widget by widget — the title at its own galley, the
/// two menus at their fixed widths, the buttons at their text plus the
/// theme's padding — with the layout's own gaps counted exactly once, so the
/// second row appears only when the widgets truly cannot share one row.
fn filter_row_fits_inline(
    ui: &egui::Ui,
    filtering: bool,
    total: usize,
    shown: usize,
    rules: usize,
    feedback: Option<&str>,
) -> bool {
    let body_size = egui::TextStyle::Body.resolve(ui.style()).size;
    let button_size = egui::TextStyle::Button.resolve(ui.style()).size;
    let text_w = |text: &str, size: f32| -> f32 {
        let text = text.to_owned();
        ui.fonts(|f| {
            f.layout_no_wrap(
                text,
                egui::FontId::proportional(size),
                theme::measure_text(),
            )
            .size()
            .x
        })
    };
    // A button's chrome: exactly what egui adds around its text.
    let pad = ui.spacing().button_padding.x * 2.0;
    let gap = ui.spacing().item_spacing.x;
    let mut need = 0.0;
    // The title's own row: accent bar, the gap and space before the galley.
    need += 3.5 + gap + 2.0 + text_w("Shot Data", 18.0);
    // The filters: the two menus at their fixed widths, Advanced, the count
    // and, while filtering, Clear filters.
    need += gap + 138.0;
    need += gap + 138.0;
    need += gap + text_w(&format!("Advanced ({rules})"), button_size) + pad;
    need += gap + text_w(&format!("{shown} of {total}"), body_size);
    if filtering {
        need += gap + text_w("Clear filters", button_size) + pad;
    }
    // The right group: the hamburger, the session picker at its fixed width,
    // and the export feedback while it stands.
    need += gap + SHOT_MENU_BUTTON_W;
    need += gap + text_w("Customize", button_size) + pad;
    need += gap + 210.0;
    if let Some(text) = feedback {
        need += gap + text_w(text, body_size);
    }
    need <= ui.available_width()
}

/// The Shot Data toolbar's hamburger button: three painted lines — the egui
/// font has no such glyph — in a plain button beside its neighbours. Its
/// width is a constant so the fit measurement and the button agree.
const SHOT_MENU_BUTTON_W: f32 = 34.0;
/// The menu's width: wide enough for the export entries without clipping.
const SHOT_MENU_W: f32 = 190.0;

fn hamburger_button(ui: &mut egui::Ui) -> egui::Response {
    let h = ui.spacing().interact_size.y.max(26.0);
    let resp = ui.add(egui::Button::new("").min_size(egui::vec2(SHOT_MENU_BUTTON_W, h)));
    theme::draw_menu_icon(
        ui.painter(),
        resp.rect,
        ui.ctx().style().visuals.strong_text_color(),
    );
    #[cfg(test)]
    SHOT_MENU_BUTTON.with(|b| *b.borrow_mut() = Some(resp.rect));
    resp.on_hover_text("Sessions, Clear All and CSV export")
}

fn shot_menu_anchor_id() -> egui::Id {
    egui::Id::new("shot_data_menu_anchor")
}

/// The hamburger opens under its button; a second press closes it. A fresh
/// open starts clean.
fn toggle_shot_menu(ctx: &egui::Context, anchor: egui::Rect) {
    ctx.data_mut(|d| {
        let open = d.get_temp::<egui::Rect>(shot_menu_anchor_id()).is_some();
        if open {
            d.remove::<egui::Rect>(shot_menu_anchor_id());
        } else {
            d.insert_temp(shot_menu_anchor_id(), anchor);
        }
    });
}

/// The hamburger menu: Sessions, Clear All and the two CSV exports — all of
/// the list, or only what the filters leave. Customize stays on the header
/// row. The menu is one plain popup, like the replay menus: a popup frame
/// under the button, its right edge on the button's, every entry a
/// full-width left-aligned row. It floats in an Area, so it never moves the
/// layout behind it, and it closes on Escape, on a press that completes
/// outside it, or when the page behind is scrolled.
fn shot_data_menu(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let Some(anchor) = ui
        .ctx()
        .data(|d| d.get_temp::<egui::Rect>(shot_menu_anchor_id()))
    else {
        return;
    };
    let screen = ui.ctx().screen_rect();
    // Right edges level, shifted into the screen and lifted when the screen
    // runs out below it: the menu never leaves the screen.
    let pos = egui::pos2(
        (anchor.max.x - SHOT_MENU_W)
            .min(screen.max.x - SHOT_MENU_W - 8.0)
            .max(screen.min.x + 8.0),
        (anchor.max.y + 4.0)
            .min((screen.max.y - 200.0).max(screen.min.y + 8.0))
            .max(screen.min.y + 8.0),
    );
    let mut close = false;
    let mut export: Option<bool> = None;
    let mut menu_rect = egui::Rect::NOTHING;
    let listed = state.shot_store.len();
    let filtering = app.shot_filters.is_filtering();
    let filtered_count = shot_filters::matching(&state.shot_store, &app.shot_filters).len();
    egui::Area::new(shot_menu_anchor_id().with("area"))
        .fixed_pos(pos)
        .order(egui::Order::Tooltip)
        .show(ui.ctx(), |ui| {
            menu_rect = egui::Frame::popup(&ui.ctx().style())
                .show(ui, |ui| {
                    ui.set_width(SHOT_MENU_W);
                    ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                        if state.settings.video.group_shots_by_session
                            && ui
                                .button("Sessions")
                                .on_hover_text(
                                    "All saved sessions with their shots, size and longest hits",
                                )
                                .clicked()
                        {
                            app.open_sessions(ui.ctx());
                            close = true;
                        }
                        if ui
                            .add_enabled(listed > 0, egui::Button::new("Clear All"))
                            .on_hover_text("Empty this list, or delete its shots")
                            .clicked()
                        {
                            app.confirm_clear_shots = match app.confirm_clear_shots.take() {
                                Some(_) => None,
                                None => Some(state.shot_store.clone()),
                            };
                            close = true;
                        }
                        ui.separator();
                        if ui
                            .button("Export all (CSV)")
                            .on_hover_text(format!(
                                "Every shot in the list ({})",
                                sessions::count(listed, "shot")
                            ))
                            .clicked()
                        {
                            export = Some(false);
                        }
                        if ui
                            .add_enabled(filtering, egui::Button::new("Export filtered (CSV)"))
                            .on_hover_text(format!(
                                "The shots the filters leave ({})",
                                sessions::count(filtered_count, "shot")
                            ))
                            .on_disabled_hover_text("Turn a filter on to export only its shots")
                            .clicked()
                        {
                            export = Some(true);
                        }
                    });
                })
                .response
                .rect;
        });
    if let Some(filtered) = export {
        run_export(app, state, filtered);
        close = true;
    }
    // Close when a row was picked, on Escape, or on a press that completes
    // outside everything — the replay stats menu's rule: closing on the
    // press frame would swallow every option click. A scroll closes it too:
    // the page behind moves, and the anchor is no longer under the button.
    let outside = ui.ctx().input(|i| {
        let pos = i.pointer.interact_pos().unwrap_or(egui::pos2(-99.0, -99.0));
        i.key_pressed(egui::Key::Escape)
            || i.events
                .iter()
                .any(|e| matches!(e, egui::Event::MouseWheel { .. }))
            || (i.pointer.any_released() && !anchor.contains(pos) && !menu_rect.contains(pos))
    });
    if close || outside {
        ui.ctx().data_mut(|d| {
            d.remove::<egui::Rect>(shot_menu_anchor_id());
        });
    }
}

/// What "Clear All" is to clear. Deleting takes this second click.
fn render_clear_choice(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let listed = state.shot_store.len();
    let mut choice = None;
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Clear List Only")
            .on_hover_text("The shots stay saved and can be loaded again as a session")
            .clicked()
        {
            choice = Some(false);
        }
        let text = format!(
            "Delete {} and Videos From Disk",
            sessions::count(listed, "Shot")
        );
        if ui
            .add(theme::danger_button(ui.ctx(), &text))
            .on_hover_text("Deletes every shot in this list for good")
            .clicked()
        {
            choice = Some(true);
        }
        if ui.button("Cancel").clicked() {
            app.confirm_clear_shots = None;
        }
    });
    if let Some(delete_files) = choice {
        app.ctx.send(BackendCommand::ClearShots { delete_files });
        app.confirm_clear_shots = None;
    }
}

/// Renders a card header as one single non-wrapping row: the title pinned
/// to the LEFT edge of the card and the status pills pinned to the RIGHT
/// edge (e.g. battery and signal).
///
/// The `pills` closure is added first so the pills land flush with the
/// right edge; the title then claims every remaining pixel up to the left
/// edge and is painted as a direct widget (galley + accent bar, matching
/// [`theme::section_title`]). The header never wraps to a second line: if
/// the space left over is too narrow, the title font steps down (18->11px)
/// and, only as a last resort, ellipsizes.
fn card_header_row(
    ui: &mut egui::Ui,
    title: &str,
    which: HomeChip,
    collapsed: bool,
    pills: impl FnOnce(&mut egui::Ui),
) {
    let row = egui::Layout::right_to_left(egui::Align::Center);
    ui.with_layout(row, |ui| {
        // Added first -> flush with the right edge of the card.
        pills(ui);
        ui.add_space(10.0);

        // Everything from the (now-advanced) cursor to the card's left
        // edge belongs to the title.
        let title_area = ui.available_size_before_wrap().x;
        let bar_w = 3.5;
        let gap = 4.0;
        // A collapsed card's name is the button that opens its controls
        // and carries a little arrow after it: reserve the arrow's strip
        // so the name still never spills past the card.
        let arrow_w = if collapsed { 16.0 } else { 0.0 };
        // Reserve the accent bar's strip so it can never spill past the card.
        let max_text_w = (title_area - bar_w - gap - arrow_w).max(0.0);

        // One title size for every card; a title too long for its room
        // truncates instead of shrinking below the other cards.
        let layout_title = |size: f32, mode: egui::TextWrapMode| {
            egui::WidgetText::from(egui::RichText::new(title).size(size).strong()).into_galley(
                ui,
                Some(mode),
                max_text_w,
                egui::FontSelection::Default,
            )
        };
        let mut galley = layout_title(18.0, egui::TextWrapMode::Extend);
        if galley.size().x > max_text_w {
            galley = layout_title(18.0, egui::TextWrapMode::Truncate);
        }
        // The painted title's width, for the arrow that follows it.
        let title_w = galley.size().x;

        // Allocate the full title area so the accent bar sits exactly at the
        // card's left edge (RTL placement: the rect's right edge is the cursor).
        // A collapsed card's name is a button: it opens the section's
        // controls, the way the top bar's chip does; an open card's name
        // stays what it always was.
        let sense = if collapsed {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        };
        let desired = egui::vec2(title_area.max(0.0), galley.size().y.max(20.0));
        let (rect, resp) = ui.allocate_at_least(desired, sense);
        let palette = theme::Palette::of(ui.ctx());
        let hovered = collapsed && resp.hovered();

        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.min.x, rect.center().y - 9.0),
                egui::vec2(bar_w, 18.0),
            ),
            2.0,
            palette.accent,
        );
        ui.painter().galley(
            egui::pos2(
                rect.min.x + bar_w + gap,
                rect.center().y - galley.size().y / 2.0,
            ),
            galley,
            if hovered {
                palette.accent
            } else {
                ui.visuals().text_color()
            },
        );
        if collapsed {
            // The little triangle after the name, and the pointing hand on
            // hover: the name shows it is clickable. A painted triangle,
            // not a glyph: the default font has no right-pointing triangle.
            if hovered {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let tri_w = 5.0;
            let tri_h = 9.0;
            let cx = rect.min.x + bar_w + gap + title_w + 8.0;
            let cy = rect.center().y;
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(cx, cy - tri_h / 2.0),
                    egui::pos2(cx + tri_w, cy),
                    egui::pos2(cx, cy + tri_h / 2.0),
                ],
                if hovered {
                    palette.accent
                } else {
                    ui.visuals().weak_text_color()
                },
                egui::Stroke::NONE,
            ));
            if resp.clicked() {
                // Opens this section's popup — or closes it again when it
                // is the one already open. The rect anchors the popup
                // under the name.
                ui.ctx().data_mut(|d| {
                    let open = d
                        .get_temp::<Option<HomeChip>>(egui::Id::new("home_collapsed_popup"))
                        .flatten();
                    d.insert_temp(
                        egui::Id::new("home_collapsed_popup"),
                        if open == Some(which) {
                            None
                        } else {
                            Some(which)
                        },
                    );
                    d.insert_temp(egui::Id::new("home_collapsed_rect"), rect);
                });
            }
            #[cfg(test)]
            HOME_TITLES.with(|t| t.borrow_mut().push((which, rect)));
        }
    });
}

#[cfg_attr(not(test), allow(unused_variables))]
fn collapsible_card(
    ui: &mut egui::Ui,
    width: f32,
    open: bool,
    name: &'static str,
    header: impl FnOnce(&mut egui::Ui),
    body: impl FnOnce(&mut egui::Ui),
) {
    let inner = ui.allocate_ui_with_layout(
        egui::vec2(width, 0.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            theme::card(ui).show(ui, |ui| {
                // Clamp to the card's fixed width minus frame margins so no
                // content can spill outside the card or the window.
                let inner_w = (width - theme::card_chrome(ui.ctx())).max(1.0);
                ui.set_width(inner_w);
                header(ui);
                if open {
                    body(ui);
                }
            });
        },
    );
    #[cfg(test)]
    HOME_CARDS.with(|cards| cards.borrow_mut().push((name, inner.response.rect)));
    #[cfg(not(test))]
    drop(inner);
}

/// Columns of the shot table, and the widest text each usually has.
/// Widths of the columns of the shot table.
///
/// A resizable table keeps its widths whatever happens to the window. This gives
/// it new ones when the room changes, in the proportions the user chose.
#[derive(Default)]
pub struct ShotColumns {
    /// Each column's part of the table. Empty until they were first shown.
    shares: Vec<f32>,
    /// What the table was last given, for this much room.
    widths: Vec<f32>,
    room: f32,
    /// The density scale the widths were made for.
    scale: f32,
    /// What the table last had, and for how many frames with the same room.
    shown: Vec<f32>,
    frames: u32,
}

impl ShotColumns {
    /// Returns whether the table has to take new [`Self::widths`].
    fn fit(&mut self, room: f32, scale: f32, smallest: impl FnOnce() -> Vec<f32>) -> bool {
        let smallest = smallest();
        // A density change keeps the room but changes the text size, so it
        // needs new widths too — as does a column appearing or hiding, which
        // changes how many there are.
        if !self.widths.is_empty()
            && (self.room - room).abs() < 0.5
            && (self.scale - scale).abs() < 1e-4
            && self.shares.len() == smallest.len()
        {
            return false;
        }
        self.scale = scale;
        if self.shares.len() != smallest.len() {
            self.shares = vec![1.0; smallest.len()];
        }
        self.widths = share_out(room, &self.shares, &smallest);
        self.room = room;
        self.frames = 0;
        true
    }

    /// Call with the widths the table has. Remembers what the user did to them.
    fn track(&mut self, widths: &[f32]) {
        // The table takes a moment to settle after it got new widths.
        const SETTLE_FRAMES: u32 = 3;
        let same = self.shown.len() == widths.len()
            && (self.shown.iter().zip(widths)).all(|(a, b)| (a - b).abs() < 0.5);
        if self.frames >= SETTLE_FRAMES && !same {
            self.shares = widths.to_vec();
        }
        self.shown = widths.to_vec();
        self.frames = self.frames.saturating_add(1);
    }
}

/// Split `room` in proportion to `shares`, but give each at least its `smallest`.
fn share_out(room: f32, shares: &[f32], smallest: &[f32]) -> Vec<f32> {
    let mut widths = smallest.to_vec();
    let mut flexible = vec![true; shares.len()];
    loop {
        let (mut left, mut total) = (room, 0.0);
        for i in 0..shares.len() {
            if flexible[i] {
                total += shares[i];
            } else {
                left -= smallest[i];
            }
        }
        let mut done = true;
        for i in 0..shares.len() {
            if flexible[i] {
                widths[i] = left * shares[i] / total;
                if widths[i] < smallest[i] {
                    (widths[i], flexible[i], done) = (smallest[i], false, false);
                }
            }
        }
        if done {
            return widths;
        }
    }
}

/// Which status card's popup the toolbar's chip has open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HomeChip {
    Simulator,
    Monitor,
    Putting,
}

/// Where the shared LM / SIM / Putting status chips live and which way their
/// popup opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChipPlacement {
    /// Horizontal top bar (Classic, Range HUD): popup opens below the chip.
    TopBar,
    /// Vertical side rail (Cockpit): popup opens beside the chip.
    SideRail,
    /// Horizontal bottom dock (Canvas): popup opens above the chip.
    BottomDock,
    /// The collapsed Cockpit rail: only the LM and SIM status dots (no
    /// Putting chip); the popup opens beside them like the full rail's.
    SideRailCollapsed,
}

/// The toolbar chips of the top-bar state: a dot in the card's exact banner
/// colour, the short name and the main info, and a click that opens a popup
/// with the card's complete content — the same code the card runs. The
/// chips shrink in a fixed order so the dots stay at the minimum window and
/// at 150% scale; the short name never goes.
/// The width the Ko-fi cup icon stage saves off the right button group:
/// the "Buy me a coffee" text and its padding, minus the icon itself.
pub fn kofi_saving(ui: &egui::Ui) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let w = ui
        .painter()
        .layout_no_wrap("Buy me a coffee".to_owned(), font, theme::measure_text())
        .size()
        .x;
    (w + 24.0 - 28.0).max(60.0)
}

/// Whether the Ko-fi text button becomes the small cup icon because the
/// right button group does not fit with its text: the group measures itself
/// as it draws it (`home_right_w_full`) and the space really left for it is
/// read here. Used when the chips are not in the bar and so nothing else can
/// shrink — at the minimum width the group's buttons would otherwise reach
/// over the tabs.
pub fn kofi_icon_stage(ui: &egui::Ui, ctx: &egui::Context) -> bool {
    let room = ui.available_width();
    let right_full = ctx
        .data(|d| d.get_temp::<f32>(egui::Id::new("home_right_w_full")))
        .filter(|w| *w > 60.0)
        .unwrap_or(470.0);
    (room - right_full) < 8.0
}

/// Classic toolbar wrapper: measures room against the right button group,
/// manages the Ko-fi cup icon stage, and draws the shared status chips.
pub fn chips(app: &mut AppShell, ctx: &egui::Context, ui: &mut egui::Ui, state: &UiState) {
    // The button group on the right is pinned to the toolbar's right edge, so
    // the chips size themselves against the space that is really left: the
    // toolbar measures that group as it draws it and the chips read it here.
    let room = ui.available_width();
    let right_full = ctx
        .data(|d| d.get_temp::<f32>(egui::Id::new("home_right_w_full")))
        .filter(|w| *w > 60.0)
        .unwrap_or(470.0);
    // With the room tight the Ko-fi text button becomes the cup icon (the
    // right group reads this flag right after the chips, same frame), which
    // is the space that lets the chips stay beside it instead of under it.
    let kofi_on = (room - right_full - 24.0) < 240.0;
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::new("home_kofi_icon"), kofi_on);
    });
    let right = (right_full - if kofi_on { kofi_saving(ui) } else { 0.0 }).max(60.0);
    let available = (room - right - 24.0).max(0.0);
    status_chips(app, ctx, ui, state, ChipPlacement::TopBar, Some(available));
}

/// Shared LM / SIM / Putting status chips used by every layout's main bar.
/// Each chip shows the name and coloured status dot (from `SimulatorBar`,
/// `MonitorBar`, `PuttingBar`), and clicking it opens the shared `card_popup`
/// anchored relative to `placement`.
pub fn status_chips(
    app: &mut AppShell,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &UiState,
    placement: ChipPlacement,
    max_width: Option<f32>,
) {
    let palette = theme::Palette::of(ctx);
    let available = max_width.unwrap_or_else(|| ui.available_width()).max(0.0);

    let name_font = egui::FontId::proportional(12.0);
    let info_font = egui::FontId::proportional(11.0);
    let w_of = |ui: &egui::Ui, text: &str, font: egui::FontId| -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        ui.painter()
            .layout_no_wrap(text.to_owned(), font, palette.strong)
            .size()
            .x
    };

    let sim_bar = crate::status::SimulatorBar::from(state.simulator_link.phase);
    let mon_bar = crate::status::MonitorBar::from(
        state
            .monitor_link
            .or_else(|| app.ctx.monitor_status().map(|s| s.link)),
        app.ctx.monitor_status().map(|s| s.armed).unwrap_or(false),
        state.arm_unconfirmed,
    );
    // The chip carries the one decision the card runs (status.rs): the same
    // bar, the same words, the same colour — never a raw bar that could
    // disagree with the card behind it.
    let put_bar = state
        .putting_bar
        .shown(state.active_monitor, state.settings.putting.putting_enabled);

    let sim_name = state
        .simulator
        .as_ref()
        .map(|t| t.label.clone())
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "Simulator".into());
    let sim_info = if state.gspro_club.is_empty() && state.gspro_handed.is_empty() {
        String::new()
    } else if state.gspro_club.is_empty() || state.gspro_handed.is_empty() {
        if state.gspro_club.is_empty() {
            state.gspro_handed.clone()
        } else {
            state.gspro_club.clone()
        }
    } else {
        format!("{} · {}", state.gspro_club, state.gspro_handed)
    };
    let mon_name = app.monitor.short_name.to_string();
    let mon_info = if state.lm_battery.is_empty() && state.lm_rssi.is_empty() {
        String::new()
    } else {
        format!("{} {}", state.lm_battery, state.lm_rssi)
    };
    let put_name = "Webcam Putting";
    let put_info = if state.putting_enabled { "On" } else { "Off" };
    let badge = if state.tournament.active() {
        "T"
    } else if state.relay_unverified {
        "!"
    } else {
        ""
    };

    let tones = [
        sim_bar.tone().color(ui.ctx()),
        mon_bar.tone().color(ui.ctx()),
        put_bar.tone().color(ui.ctx()),
    ];
    let phrases = [sim_bar.phrase(), mon_bar.phrase(), put_bar.phrase()];
    let hovers: [String; 3] = [
        format!("{} — {} · {}", state.gspro_status, sim_name, sim_info),
        format!(
            "{} — {} · {}",
            state.lm_status,
            app.monitor.short_name,
            if mon_info.is_empty() {
                state.lm_status.clone()
            } else {
                mon_info.clone()
            }
        ),
        if put_bar == crate::status::PuttingBar::LaunchMonitorPutting {
            // The unit does the putting while the master switch is off: the
            // hover says so in the switch's own words.
            format!("{} — Enable Webcam Putting is off", put_bar.phrase())
        } else {
            format!(
                "{} — putting {}",
                put_bar.phrase(),
                if state.putting_enabled { "on" } else { "off" }
            )
        },
    ];

    let mut clicked = None;
    let mut rects: [egui::Rect; 3] = [egui::Rect::ZERO; 3];

    if placement == ChipPlacement::SideRailCollapsed {
        // The narrow rail keeps only what must stay visible: the status dot
        // of the simulator and of the launch monitor, each a button that
        // opens its card popup. The Putting chip is hidden.
        let tokens = theme::StyleTokens::of(ui.ctx());
        let dot_w = ui.available_width().max(28.0);
        for i in 0..2 {
            let (rect, resp) = ui.allocate_exact_size(
                egui::vec2(dot_w, theme::TOOLBAR_HEIGHT),
                egui::Sense::click(),
            );
            rects[i] = rect;
            // Where the dot sits, for the tests that click it.
            ctx.data_mut(|d| d.insert_temp(egui::Id::new(("rail_status_dot", i)), rect));
            let stroke = if resp.hovered() {
                egui::Stroke::new(tokens.card_stroke.width.max(1.0), palette.accent)
            } else {
                tokens.card_stroke
            };
            ui.painter().rect(
                rect,
                tokens.pill_radius,
                tokens.card_fill(&palette),
                stroke,
                egui::StrokeKind::Inside,
            );
            ui.painter().circle_filled(rect.center(), 5.0, tones[i]);
            if resp.on_hover_text(hovers[i].clone()).clicked() {
                clicked = Some(if i == 0 {
                    HomeChip::Simulator
                } else {
                    HomeChip::Monitor
                });
            }
        }
    } else if placement == ChipPlacement::SideRail {
        let names: [&str; 3] = [&sim_name, &mon_name, put_name];
        let chip_w = ui.available_width().max(80.0);
        let tokens = theme::StyleTokens::of(ui.ctx());
        for i in 0..3 {
            let text_h = 16.0;
            let phrase_h = 14.0;
            let chip_h = text_h + phrase_h + 12.0;
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(chip_w, chip_h), egui::Sense::click());
            rects[i] = rect;
            let stroke = if resp.hovered() {
                egui::Stroke::new(tokens.card_stroke.width.max(1.0), palette.accent)
            } else {
                tokens.card_stroke
            };
            ui.painter().rect(
                rect,
                tokens.pill_radius,
                tokens.card_fill(&palette),
                stroke,
                egui::StrokeKind::Inside,
            );
            // Dot + name on the top line, fixed status phrase underneath so
            // nothing ever covers the name or status in a narrow rail.
            let top_y = rect.min.y + 6.0 + text_h * 0.5;
            ui.painter()
                .circle_filled(egui::pos2(rect.min.x + 11.0, top_y), 4.0, tones[i]);
            let name_g =
                ui.painter()
                    .layout_no_wrap(names[i].to_owned(), name_font.clone(), palette.strong);
            ui.painter().galley(
                egui::pos2(rect.min.x + 20.0, top_y - name_g.size().y / 2.0),
                name_g.clone(),
                palette.strong,
            );
            if i == 0 && !badge.is_empty() {
                let bx = rect.min.x + 20.0 + name_g.size().x + 4.0;
                let br =
                    egui::Rect::from_min_size(egui::pos2(bx, top_y - 7.0), egui::vec2(12.0, 14.0));
                let bfill = if badge == "T" {
                    palette.accent
                } else {
                    palette.warning
                };
                ui.painter()
                    .rect_filled(br, egui::CornerRadius::same(3), bfill);
                ui.painter().text(
                    br.center(),
                    egui::Align2::CENTER_CENTER,
                    badge.to_string(),
                    egui::FontId::proportional(10.0),
                    palette.strong,
                );
            }
            let phrase_y = rect.min.y + 6.0 + text_h + 2.0;
            let phrase_w = (chip_w - 28.0).max(40.0);
            let mut phrase_g = ui.painter().layout(
                phrases[i].to_owned(),
                info_font.clone(),
                palette.muted,
                phrase_w,
            );
            // The chip's status line is one line tall: where the phrase does
            // not fit on it, the short form of the same state is drawn
            // instead — never wrapped out of the chip, never truncated.
            if i == 2 && phrase_g.size().y > phrase_h {
                phrase_g = ui.painter().layout(
                    put_bar.short_phrase().to_owned(),
                    info_font.clone(),
                    palette.muted,
                    phrase_w,
                );
            }
            ui.painter().galley(
                egui::pos2(rect.min.x + 20.0, phrase_y),
                phrase_g,
                palette.muted,
            );
            if resp.on_hover_text(hovers[i].clone()).clicked() {
                clicked = Some(match i {
                    0 => HomeChip::Simulator,
                    1 => HomeChip::Monitor,
                    _ => HomeChip::Putting,
                });
            }
        }
    } else {
        // One entry per chip at the five stages, widest first: name + info,
        // the name alone, the short name, and the initial. The first stage
        // that fits the room decides; the dots never move and the full text
        // is on the hover, so nothing is lost when a stage drops away.
        let stages: [[String; 3]; 5] = [
            [sim_name.clone(), mon_name.clone(), put_name.into()],
            [sim_name.clone(), mon_name.clone(), put_name.into()],
            ["Sim".into(), mon_name.clone(), put_name.into()],
            ["Sim".into(), mon_name.clone(), "Put".into()],
            ["S".into(), "M".into(), "P".into()],
        ];
        let infos: [[String; 3]; 5] = [
            [sim_info.clone(), mon_info.clone(), put_info.into()],
            [String::new(), String::new(), String::new()],
            [String::new(), String::new(), String::new()],
            [String::new(), String::new(), String::new()],
            [String::new(), String::new(), String::new()],
        ];
        // usize::MAX while nothing fits; the loop breaks on the first stage
        // that does, so "no break" is what forces the dots-only stage.
        let mut stage = usize::MAX;
        for st in 0..5 {
            let mut total = 8.0 * 2.0;
            for i in 0..3 {
                let mut w = 17.0;
                w += w_of(ui, &stages[st][i], name_font.clone());
                if !infos[st][i].is_empty() {
                    w += 6.0 + w_of(ui, &infos[st][i], info_font.clone());
                }
                if i == 0 && !badge.is_empty() {
                    w += 4.0 + 14.0;
                }
                total += w + 8.0;
            }
            if total <= available {
                stage = st;
                break;
            }
        }
        if stage == usize::MAX {
            // Even the initials do not fit: dots only, still clickable.
            stage = 5;
        }

        let dot_w = if stage == 5 {
            ((available - 4.0 - 16.0) / 3.0).clamp(12.0, 22.0)
        } else {
            22.0
        };
        let dot_count = if stage == 5 {
            (((available - 4.0 + 8.0) / (dot_w + 8.0)) as usize).clamp(1, 3)
        } else {
            3
        };

        let old_spacing = ui.spacing().item_spacing.x;
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.add_space(4.0);
        for i in 0..dot_count {
            let mut w = dot_w;
            if stage < 5 {
                w = 17.0;
                w += w_of(ui, &stages[stage][i], name_font.clone());
                if !infos[stage][i].is_empty() {
                    w += 6.0 + w_of(ui, &infos[stage][i], info_font.clone());
                }
                if i == 0 && !badge.is_empty() {
                    w += 4.0 + 14.0;
                }
                w += 8.0;
            }
            // The dots-only stage may go below the usual chip floor so three
            // dots always fit the room left of the right group.
            let chip_w = if stage == 5 {
                w.clamp(12.0, 260.0)
            } else {
                w.clamp(22.0, 260.0)
            };
            let resp = ui.add(
                theme::toolbar_button("", None).min_size(egui::vec2(chip_w, theme::TOOLBAR_HEIGHT)),
            );
            let rect = resp.rect;
            rects[i] = rect;
            ui.painter()
                .circle_filled(rect.left_center() + egui::vec2(9.0, 0.0), 4.0, tones[i]);
            if stage < 5 {
                let name_g = ui.painter().layout_no_wrap(
                    stages[stage][i].clone(),
                    name_font.clone(),
                    palette.strong,
                );
                ui.painter().galley(
                    egui::pos2(rect.min.x + 17.0, rect.center().y - name_g.size().y / 2.0),
                    name_g.clone(),
                    palette.strong,
                );
                let mut x = rect.min.x + 17.0 + name_g.size().x;
                if !infos[stage][i].is_empty() {
                    let info_g = ui.painter().layout_no_wrap(
                        infos[stage][i].clone(),
                        info_font.clone(),
                        palette.muted,
                    );
                    ui.painter().galley(
                        egui::pos2(x + 6.0, rect.center().y - info_g.size().y / 2.0),
                        info_g,
                        palette.muted,
                    );
                    x += 6.0 + w_of(ui, &infos[stage][i], info_font.clone());
                }
                if i == 0 && !badge.is_empty() {
                    let br = egui::Rect::from_min_size(
                        egui::pos2(x + 4.0, rect.center().y - 7.0),
                        egui::vec2(12.0, 14.0),
                    );
                    let fill = if badge == "T" {
                        palette.accent
                    } else {
                        palette.warning
                    };
                    ui.painter()
                        .rect_filled(br, egui::CornerRadius::same(3), fill);
                    ui.painter().text(
                        br.center(),
                        egui::Align2::CENTER_CENTER,
                        badge.to_string(),
                        egui::FontId::proportional(10.0),
                        palette.strong,
                    );
                }
            }
            if resp.clone().on_hover_text(hovers[i].clone()).clicked() {
                clicked = Some(match i {
                    0 => HomeChip::Simulator,
                    1 => HomeChip::Monitor,
                    _ => HomeChip::Putting,
                });
            }
        }
        ui.spacing_mut().item_spacing.x = old_spacing;
    }

    let open = ctx
        .data(|d| d.get_temp::<Option<HomeChip>>(egui::Id::new("home_chip_popup")))
        .flatten();
    // Clicking the chip that is already open closes it again, the way the
    // collapsed cards' names do; any other chip switches the popup to it.
    // Opening a chip also closes any collapsed-card popup so never more than
    // one popup is open.
    let want = match clicked {
        Some(chip) if open == Some(chip) => {
            ctx.data_mut(|d| {
                d.insert_temp::<Option<HomeChip>>(egui::Id::new("home_chip_popup"), None);
                d.insert_temp(egui::Id::new("home_chip_rect"), rects[chip as usize]);
            });
            None
        }
        Some(chip) => {
            ctx.data_mut(|d| {
                d.insert_temp::<Option<HomeChip>>(egui::Id::new("home_chip_popup"), Some(chip));
                d.insert_temp(egui::Id::new("home_chip_rect"), rects[chip as usize]);
                d.insert_temp::<Option<HomeChip>>(egui::Id::new("home_collapsed_popup"), None);
            });
            Some(chip)
        }
        None => open,
    };
    if let Some(which) = want {
        let anchor = ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("home_chip_rect")))
            .unwrap_or(rects[which as usize]);
        card_popup(
            app,
            ctx,
            state,
            which,
            anchor,
            placement,
            egui::Id::new("home_chip_popup_area"),
            egui::Id::new("home_chip_popup"),
        );
    }
}

/// The popup a toolbar chip or a collapsed card's name opens: the section's
/// whole card — the same code the Home row runs, so the fixed grids, the
/// Tournament and Pureplay rules and the test-shot hold come with it — under
/// an X. It closes by the X, Escape, a press outside it, or the name/chip
/// again (the callers toggle that). The anchor is the chip's or the card
/// name's rect; placement chooses whether the popup sits below a top chip,
/// beside a rail chip, or above a dock chip, never moving the layout behind
/// it: an Area floats over the frame.
#[allow(clippy::too_many_arguments)]
fn card_popup(
    app: &mut AppShell,
    ctx: &egui::Context,
    state: &UiState,
    which: HomeChip,
    anchor: egui::Rect,
    placement: ChipPlacement,
    area_id: egui::Id,
    open_key: egui::Id,
) {
    let screen = ctx.screen_rect();
    let width = (screen.width() / 2.4).clamp(300.0, 560.0);
    let area = match placement {
        ChipPlacement::TopBar => {
            let pos = egui::pos2(
                anchor.min.x.min((screen.width() - width - 8.0).max(8.0)),
                anchor.max.y + 6.0,
            );
            egui::Area::new(area_id).fixed_pos(pos)
        }
        ChipPlacement::SideRail | ChipPlacement::SideRailCollapsed => {
            let x = if anchor.max.x + 6.0 + width <= screen.max.x - 8.0 {
                anchor.max.x + 6.0
            } else {
                (anchor.min.x - 6.0 - width).max(8.0)
            };
            let y = anchor.max.y.min((screen.max.y - 8.0).max(8.0));
            egui::Area::new(area_id)
                .pivot(egui::Align2::LEFT_BOTTOM)
                .fixed_pos(egui::pos2(x, y))
        }
        ChipPlacement::BottomDock => {
            let x = anchor.min.x.min((screen.width() - width - 8.0).max(8.0));
            let y = (anchor.min.y - 6.0).max(8.0);
            egui::Area::new(area_id)
                .pivot(egui::Align2::LEFT_BOTTOM)
                .fixed_pos(egui::pos2(x, y))
        }
    };
    let mut closed = false;
    let resp = area.order(egui::Order::Tooltip).show(ctx, |ui| {
        egui::Frame::popup(&ctx.style()).show(ui, |ui| {
            ui.set_width(width);
            // The X sits top right, above the card's own header — in a
            // fresh child rect of its own: a right-to-left row drawn
            // directly in the Area's content ui feeds the inherited
            // rect back into the layout and grows it a row's worth
            // every repaint, while the same row inside an explicitly
            // allocated child is stable.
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
            match which {
                HomeChip::Simulator => simulator_card(app, ui, state, width, true),
                HomeChip::Monitor => monitor_card(app, ctx, ui, state, width, true),
                HomeChip::Putting => putting_card(app, ui, state, width, true),
            };
        });
    });
    if closed {
        ctx.data_mut(|d| {
            d.insert_temp::<Option<HomeChip>>(open_key, None);
        });
    }
    // A fast click can land its press and release in one frame, so the
    // pointer state alone misses it: the click events themselves are
    // checked. The popup's own rect and the anchor both count as inside,
    // so a click on another chip or another card's name switches instead
    // of merely closing.
    let popup_rect = resp.response.rect;
    let inside = |p: egui::Pos2| popup_rect.contains(p) || anchor.contains(p);
    let outside = ctx.input(|i| {
        if i.key_pressed(egui::Key::Escape) {
            return true;
        }
        if i.pointer.any_pressed()
            && !inside(i.pointer.interact_pos().unwrap_or(egui::pos2(-99.0, -99.0)))
        {
            return true;
        }
        i.events
            .iter()
            .filter_map(|e| match e {
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    ..
                } => Some(*pos),
                _ => None,
            })
            .any(|pos| !inside(pos))
    });
    if outside {
        ctx.data_mut(|d| {
            d.insert_temp::<Option<HomeChip>>(open_key, None);
        });
    }
}

/// The collapsed cards' name-click popup: the section whose name was clicked
/// last, anchored under that name. Only the Collapsed state draws it; the
/// state is cleared whenever the cards are not collapsed, so switching the
/// setting never leaves a popup behind.
fn collapsed_card_popup(app: &mut AppShell, ctx: &egui::Context, state: &UiState) {
    let which = ctx
        .data(|d| d.get_temp::<Option<HomeChip>>(egui::Id::new("home_collapsed_popup")))
        .flatten();
    let Some(which) = which else {
        return;
    };
    if ctx
        .data(|d| d.get_temp::<Option<HomeChip>>(egui::Id::new("home_chip_popup")))
        .flatten()
        .is_some()
    {
        ctx.data_mut(|d| {
            d.insert_temp::<Option<HomeChip>>(egui::Id::new("home_collapsed_popup"), None);
        });
        return;
    }
    let anchor = ctx
        .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("home_collapsed_rect")))
        .unwrap_or_else(|| ctx.screen_rect());
    card_popup(
        app,
        ctx,
        state,
        which,
        anchor,
        ChipPlacement::TopBar,
        egui::Id::new("home_collapsed_popup_area"),
        egui::Id::new("home_collapsed_popup"),
    );
}

/// The two Home cards whose lists and density the Customize popups edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HomeCard {
    Panel,
    Table,
}

fn home_customize_open(ctx: &egui::Context) -> Option<HomeCard> {
    ctx.data(|d| d.get_temp::<Option<HomeCard>>(egui::Id::new("home_customize_open")))
        .flatten()
}

fn toggle_home_customize(ctx: &egui::Context, which: HomeCard) {
    let open = home_customize_open(ctx);
    // The next opening is placed afresh, then left where the user drags it.
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(("home_customize_placed", which)), false));
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::new("home_customize_open"),
            if open == Some(which) {
                None
            } else {
                Some(which)
            },
        )
    });
}

/// One Home card's current list and density.
fn home_panel(
    which: HomeCard,
    s: &crate::settings::HomePanelsSettings,
) -> crate::settings::HomePanelSettings {
    match which {
        HomeCard::Panel => s.last_shot_panel.clone(),
        HomeCard::Table => s.shots_table.clone(),
    }
}

fn set_home_panel(
    which: HomeCard,
    s: &mut crate::settings::HomePanelsSettings,
    new: &crate::settings::HomePanelSettings,
) {
    match which {
        HomeCard::Panel => s.last_shot_panel = new.clone(),
        HomeCard::Table => s.shots_table = new.clone(),
    }
}

/// The compact Customize popup of one Home card: density on top, the value
/// list with its drag reorder, Reset with an Undo, and the card behind the
/// popup updates as the edits land. Esc or Done closes it.
/// What the Customize popup takes besides its value list: title, size row,
/// the two checkboxes, the list's caption, the buttons and the frame.
const POPUP_CHROME_H: f32 = 80.0;
/// The width of the wide popup's left column (size, checkboxes, buttons).
const POPUP_LEFT_W: f32 = 240.0;
/// The wide popup's width with its frame.
const POPUP_W: f32 = POPUP_LEFT_W + 340.0 + 40.0;

/// Where the Last Shot panel's Customize popup opens: under the whole panel
/// (never over its tiles), starting at the Customize button and kept inside
/// the screen's width.
pub(crate) fn customize_anchor(
    screen: egui::Rect,
    panel: egui::Rect,
    button: egui::Rect,
) -> egui::Pos2 {
    let x = button
        .min
        .x
        .min(screen.max.x - POPUP_W - 4.0)
        .max(screen.min.x + 4.0);
    egui::pos2(x, panel.max.y + 6.0)
}

fn home_customize_popup(
    egui_ctx: &egui::Context,
    cx: &crate::state::SharedContext,
    state: &UiState,
    which: HomeCard,
    hidden_ids: &[crate::ui::shot_metrics::MetricId],
) {
    let title = match which {
        HomeCard::Panel => "Customize — Last Shot panel",
        HomeCard::Table => "Customize — Shot Data",
    };
    let close = std::cell::Cell::new(false);
    // The Last Shot panel's popup opens under the panel, at its Customize
    // button, so it never covers the tiles — it follows the panel's bottom as
    // a size change makes the tiles taller — and the list scrolls in the room
    // the screen leaves it. Once the user drags it, it stays where they put it.
    let placed_id = egui::Id::new(("home_customize_placed", which));
    let anchor = if which == HomeCard::Panel {
        egui_ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("home_panel_rect")))
            .map(|panel| {
                let button = egui_ctx
                    .data(|d| {
                        d.get_temp::<egui::Rect>(egui::Id::new("home_panel_customize_button"))
                    })
                    .unwrap_or(panel);
                customize_anchor(egui_ctx.screen_rect(), panel, button)
            })
    } else {
        None
    };
    let list_h = match anchor {
        Some(pos) => (egui_ctx.screen_rect().max.y - pos.y - POPUP_CHROME_H).clamp(96.0, 320.0),
        None => 320.0,
    };
    let mut window = egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        // The popup's own title row carries its name and Done; the window's
        // native bar would put a second, empty bar above it.
        .title_bar(false)
        // Opened at the right of the window, so the card being edited —
        // full width on the Home page — stays visible on its left; a narrow
        // window has no such room and centres it instead.
        .default_pos({
            let screen = egui_ctx.screen_rect();
            if screen.width() >= 760.0 {
                egui::pos2(screen.max.x - 356.0, screen.min.y + 90.0)
            } else {
                egui::pos2(
                    screen.center().x - 170.0,
                    (screen.height() * 0.18).max(40.0),
                )
            }
        });
    // `placed_id` holds "the user moved it".
    let moved = egui_ctx
        .data(|d| d.get_temp::<bool>(placed_id))
        .unwrap_or(false);
    if let (false, Some(pos)) = (moved, anchor) {
        window = window.current_pos(pos);
    }
    let controls = |ui: &mut egui::Ui| {
        // Density on top, behind its own label.
        ui.horizontal(|ui| {
            ui.strong("Size:");
            let mut density = snapshot(cx, state, which).density;
            let _ = egui::ComboBox::from_id_salt(("home_density", which))
                .selected_text(density.label())
                .show_ui(ui, |ui| {
                    // Roomier option cells: padding inside each and space
                    // between them.
                    ui.spacing_mut().button_padding = egui::vec2(12.0, 6.0);
                    ui.spacing_mut().item_spacing.y = 6.0;
                    for option in crate::settings::HomeDensity::ALL {
                        if ui
                            .selectable_value(&mut density, option, option.label())
                            .on_hover_text("How much room a row takes")
                            .changed()
                        {
                            let mut updated = snapshot(cx, state, which);
                            updated.density = option;
                            commit_home_panel(cx, which, &updated);
                        }
                    }
                });
        });
        ui.add_space(6.0);
        // The shot label toggles, on the same setting in both popups:
        // they hide the shot number and the result in the Last Shot
        // panel's header, the Last Shot window's header and the Shot
        // Data table's columns — both on by default.
        let mut show_shot = state.settings.home_panels.show_shot;
        if ui
            .checkbox(&mut show_shot, "Show number")
            .on_hover_text(
                "The shot's number — in the Last Shot panel's header, the \
             Last Shot window and the Shot Data table",
            )
            .changed()
        {
            let value = show_shot;
            cx.update_settings(move |s| s.home_panels.show_shot = value);
        }
        let mut show_result = state.settings.home_panels.show_result;
        if ui
            .checkbox(&mut show_result, "Show result")
            .on_hover_text(
                "The shot's result — in the Last Shot panel's header, the \
             Last Shot window and the Shot Data table",
            )
            .changed()
        {
            let value = show_result;
            cx.update_settings(move |s| s.home_panels.show_result = value);
        }
    };
    let list = |ui: &mut egui::Ui| {
        ui.add_space(6.0);
        ui.weak("Values — Drag a row or use the arrows to reorder");
        let mut values = snapshot(cx, state, which).values;
        let mut bold = snapshot(cx, state, which).bold;
        let mut reorder = egui_ctx
            .data(|d| d.get_temp::<Option<usize>>(egui::Id::new("home_reorder")))
            .flatten();
        egui::ScrollArea::vertical()
            .id_salt(("home_customize_list", which))
            .max_height(list_h)
            .show(ui, |ui| {
                // The draw-time hide's footnote: a value the draw leaves out
                // for lack of data says so next to its row, while it is on.
                let hidden = state.settings.home_panels.auto_hide_empty;
                let note = |id: &crate::ui::shot_metrics::MetricId| -> Option<&'static str> {
                    (hidden && hidden_ids.contains(id)).then_some("(no data — hidden)")
                };
                if which == HomeCard::Table {
                    // The table's columns each get a Bold box.
                    crate::ui::metric_picker::pick_rows_bold(
                        ui,
                        &mut values,
                        &mut bold,
                        &mut reorder,
                        &note,
                    );
                } else {
                    crate::ui::metric_picker::pick_rows(ui, &mut values, &mut reorder, &note);
                }
            });
        egui_ctx.data_mut(|d| d.insert_temp(egui::Id::new("home_reorder"), reorder));
        let live = snapshot(cx, state, which);
        if values != live.values || bold != live.bold {
            let mut updated = live;
            updated.values = values;
            updated.bold = bold;
            commit_home_panel(cx, which, &updated);
        }
    };
    let buttons = |ui: &mut egui::Ui| {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Reset to default").clicked() {
                home_reset(which, cx, state, egui_ctx);
            }
            let undone = egui_ctx.data(|d| {
                d.get_temp::<crate::settings::HomePanelSettings>(egui::Id::new((
                    "home_undo",
                    which,
                )))
            });
            // A real button: `ui.weak` is a label with hover sense, so
            // its `clicked()` never fired and a Reset could not be undone.
            if undone.is_some() && ui.button("Undo").clicked() {
                home_undo(which, cx, egui_ctx);
            }
            // One setting for both popups, like Show number and Show result:
            // the draw leaves out what has no data, while the boxes above stay
            // ticked. On the buttons row so the popup never grows taller than
            // the room under the panel.
            let mut auto_hide = state.settings.home_panels.auto_hide_empty;
            let hide_label = if which == HomeCard::Table {
                "Auto hide empty columns"
            } else {
                "Auto hide empty values"
            };
            if ui
                .checkbox(&mut auto_hide, hide_label)
                .on_hover_text(
                    "Leave out the columns (values) with no data in the shown \
                 shots: their boxes stay ticked and their order untouched, \
                 and they come back when a shot carries the value",
                )
                .changed()
            {
                let value = auto_hide;
                cx.update_settings(move |s| s.home_panels.auto_hide_empty = value);
            }
        });
    };
    // The popup's own title bar row: its name on the left, its one button
    // (Done) on the right, always visible above the scrolling list — the
    // window's own title bar stays off so this row is the title bar.
    let title_row = |ui: &mut egui::Ui| {
        ui.horizontal(|ui| {
            ui.strong(egui::RichText::new(title).size(15.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Done").clicked() {
                    close.set(true);
                }
            });
        });
    };
    let shown = window.show(egui_ctx, |ui| {
        title_row(ui);
        if anchor.is_some() {
            // Wide and short, so it fits under the panel: the size and
            // the buttons left, the value list right.
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(POPUP_LEFT_W);
                    controls(ui);
                    buttons(ui);
                });
                ui.vertical(|ui| {
                    ui.set_width(340.0);
                    list(ui);
                });
            });
        } else {
            ui.set_width(340.0);
            controls(ui);
            list(ui);
            buttons(ui);
        }
        if egui_ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close.set(true);
        }
    });
    if shown
        .as_ref()
        .is_some_and(|w| w.response.drag_delta() != egui::Vec2::ZERO)
    {
        egui_ctx.data_mut(|d| d.insert_temp(placed_id, true));
    }
    // Where the popup sits, for the tests that hold its title row.
    if let Some(ir) = shown.as_ref() {
        egui_ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new(("home_customize_popup_rect", which)),
                ir.response.rect,
            );
        });
    }
    if close.get() {
        egui_ctx.data_mut(|d| {
            d.insert_temp(placed_id, false);
            d.insert_temp::<Option<HomeCard>>(egui::Id::new("home_customize_open"), None);
            d.remove::<egui::Rect>(egui::Id::new(("home_customize_popup_rect", which)));
        });
    }
}

/// The settings of one card, read from the live settings.
fn snapshot(
    _cx: &crate::state::SharedContext,
    state: &UiState,
    which: HomeCard,
) -> crate::settings::HomePanelSettings {
    home_panel(which, &state.settings.home_panels)
}

/// Commit one card's panel: the card behind the popup previews it at once.
fn commit_home_panel(
    cx: &crate::state::SharedContext,
    which: HomeCard,
    updated: &crate::settings::HomePanelSettings,
) {
    let updated = updated.clone();
    let flag = which;
    cx.update_settings(move |s| {
        set_home_panel(flag, &mut s.home_panels, &updated);
    });
}

/// The Customize popup's Reset: remembers the card's current list so Undo can
/// put it back, and writes the card's own default. `HomePanelSettings::default()`
/// is the Last Shot panel's list (TILE_ORDER); writing it to the Shot Data card
/// put the panel's values into the table, so the reset takes the matching panel
/// of `HomePanelsSettings::default()`.
fn home_reset(
    which: HomeCard,
    cx: &crate::state::SharedContext,
    state: &UiState,
    egui_ctx: &egui::Context,
) {
    let before = snapshot(cx, state, which);
    egui_ctx.data_mut(|d| d.insert_temp(egui::Id::new(("home_undo", which)), before));
    commit_home_panel(
        cx,
        which,
        &home_panel(which, &crate::settings::HomePanelsSettings::default()),
    );
}

/// The Customize popup's Undo: puts back the list Reset stored and clears the
/// snapshot, so Undo is a one-shot.
fn home_undo(which: HomeCard, cx: &crate::state::SharedContext, egui_ctx: &egui::Context) {
    let id = egui::Id::new(("home_undo", which));
    let before = egui_ctx.data(|d| d.get_temp::<crate::settings::HomePanelSettings>(id));
    if let Some(before) = before {
        commit_home_panel(cx, which, &before);
    }
    egui_ctx.data_mut(|d| d.remove::<crate::settings::HomePanelSettings>(id));
}

/// The cell of one metric in the Shot Data table, in today's formatting.
fn table_cell(id: crate::ui::shot_metrics::MetricId, s: &crate::measurement::ShotRecord) -> String {
    use crate::ui::shot_metrics::MetricId as M;
    let angle = |v: Option<f64>| {
        v.map(|a| format!("{a:.1} °"))
            .unwrap_or_else(|| "--".into())
    };
    let yards = |v: Option<f64>| {
        v.map(|y| format!("{y:.0} yd"))
            .unwrap_or_else(|| "--".into())
    };
    let inches = |v: Option<f64>| {
        v.map(|y| format!("{y:.2} in"))
            .unwrap_or_else(|| "--".into())
    };
    match id {
        M::Smash => format!("{:.2} ×", s.smash_factor),
        M::ClubSpeed => format!("{:.2} mph", s.club_speed),
        M::BallSpeed => format!("{:.2} mph", s.ball_speed),
        M::SpinAxis => format!("{:.1} °", s.spin_axis),
        M::SpinRate => format!("{:.0} rpm", s.spin_rate),
        M::LaunchH => format!("{:.1} °", s.hla),
        M::LaunchV => format!("{:.1} °", s.vla),
        M::BackSpin => format!("{:.0} rpm", s.back_spin),
        M::SideSpin => format!("{:.0} rpm", s.side_spin),
        M::Attack => angle(s.attack_angle),
        M::ClubPath => angle(s.club_path),
        M::Carry => yards(s.carry),
        M::Total => yards(s.total),
        M::SideCarry => yards(s.side_carry),
        M::Apex => yards(s.apex),
        M::Descent => angle(s.descent_angle),
        M::FaceAngle => angle(s.face_angle),
        M::DynamicLoft => angle(s.dynamic_loft),
        M::ImpactH => inches(s.impact_horizontal),
        M::ImpactV => inches(s.impact_vertical),
    }
}

/// One column of the Shot Data table: an id column that never goes away, a
/// picked metric, or the replay action.
enum TableCol {
    Shot,
    Result,
    Club,
    Metric(crate::ui::shot_metrics::MetricId),
    Replay,
}

/// The sample a column is sized for, as today's table was.
fn sample_for(id: crate::ui::shot_metrics::MetricId) -> &'static str {
    use crate::ui::shot_metrics::MetricId as M;
    match id {
        M::Smash => "0.00 ×",
        M::ClubSpeed => "000.00 mph",
        M::BallSpeed => "000.00 mph",
        M::SpinAxis => "-00.0 °",
        M::SpinRate => "00000 rpm",
        M::LaunchH => "-00.0 °",
        M::LaunchV => "-00.0 °",
        M::BackSpin => "00000 rpm",
        M::SideSpin => "-0000 rpm",
        M::Attack => "-00.0 °",
        M::ClubPath => "-00.0 °",
        M::Carry => "000 yd",
        M::Total => "000 yd",
        M::SideCarry => "-00 yd",
        M::Apex => "00 yd",
        M::Descent => "-00.0 °",
        M::FaceAngle => "-00.0 °",
        M::DynamicLoft => "00.0 °",
        M::ImpactH => "-0.00 in",
        M::ImpactV => "-0.00 in",
    }
}

/// Width each column needs to show its texts on one line, at the density.
fn smallest_for<'a>(ui: &egui::Ui, cols: &[(&'a str, &'a str, TableCol)], scale: f32) -> Vec<f32> {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let width = |text: &str| {
        let text = text.to_owned();
        ui.fonts(|f| f.layout_no_wrap(text, font.clone(), theme::measure_text()))
            .size()
            .x
    };
    cols.iter()
        .map(|(title, text, _)| column_floor(width(title), width(text), scale))
        .collect()
}

/// Narrowest a column may be: its widest text (measured at the base size)
/// scaled with the density, plus padding so neighbours never touch.
fn column_floor(title_w: f32, text_w: f32, scale: f32) -> f32 {
    (title_w.max(text_w).max(36.0).ceil() + 1.0) * scale + 8.0
}

/// The Shot column's widest text: the real labels (a shot number plus, when
/// two shots of the list share it, their created time), so the column fits
/// them instead of spilling into its neighbour.
fn shot_column_widest(labels: &[String]) -> String {
    labels
        .iter()
        .map(|l| l.as_str())
        .max_by_key(|l| l.chars().count())
        .unwrap_or("000")
        .to_string()
}

/// Centre one cell's content in its column. The table's own cell layout
/// only vertical-centres: a single label or button hugs the left edge of
/// the cell, so the header and the data would centre on different points.
/// A centred sub-UI fills the cell and centres within it.
fn cell_centered<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let desired = ui.layout();
    let layout = egui::Layout::centered_and_justified(egui::Direction::TopDown)
        .with_main_wrap(false)
        .with_cross_justify(false)
        .with_main_align(desired.main_align)
        .with_cross_align(desired.cross_align);
    ui.allocate_new_ui(egui::UiBuilder::new().layout(layout), add)
        .inner
}

fn render_shot_table(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState, shown: &[usize]) {
    let scale = state.settings.home_panels.shots_table.density.scale();
    let bold = &state.settings.home_panels.shots_table.bold;
    let header_height = 32.0 * scale;
    // Down to the bottom of the window, if that is not too little: at least
    // three rows, whatever the density. The header is drawn above the scroll
    // area, so the body's own floor is the rows alone — counting the header
    // here too made the card taller than the leftover at the minimum window
    // and pushed it off the bottom.
    let body_height = (ui.available_height() - header_height - ui.spacing().item_spacing.y)
        .max(3.0 * 32.0 * scale);
    let palette = theme::Palette::of(ui.ctx());
    let header_text = palette.button_text;
    let base = egui::TextStyle::Body.resolve(ui.style()).size;

    // The Shot column's labels are the table's own (`shot_metrics::table_labels`),
    // computed over the full store so a filter never changes a shot's label:
    // the number alone while the date setting is off, the date with it on.
    let labels_on = state.settings.home_panels.show_date;
    let all_labels = crate::ui::shot_metrics::table_labels(
        &state
            .shot_store
            .iter()
            .map(|stored| (stored.shot.shot_number, Some(stored.created_at)))
            .collect::<Vec<_>>(),
        labels_on,
    );
    let labels: Vec<String> = shown.iter().map(|&idx| all_labels[idx].clone()).collect();
    let widest_shot = shot_column_widest(&labels);
    // The fixed id columns stay — each hideable in the card's Customize
    // popup; the picked metrics follow in their order; the replay action
    // closes the row.
    let panels = &state.settings.home_panels;
    let mut cols: Vec<(&str, &str, TableCol)> = Vec::new();
    if panels.show_shot {
        cols.push(("Shot", &widest_shot, TableCol::Shot));
    }
    if panels.show_result {
        cols.push(("Result", "Invalid", TableCol::Result));
    }
    cols.push(("Club", "PT", TableCol::Club));
    // With auto-hide on, a metric column no shown shot carries a value for
    // is left out at draw time: its box stays ticked and its place in the
    // list untouched, so it comes back when a shot carries the value. The
    // id columns and the replay action never hide.
    for id in &state.settings.home_panels.shots_table.values {
        if panels.auto_hide_empty
            && !shown.is_empty()
            && !shown
                .iter()
                .any(|&i| crate::ui::shot_metrics::has_value(*id, &state.shot_store[i].shot))
        {
            continue;
        }
        cols.push((
            crate::ui::shot_metrics::table_name(*id),
            sample_for(*id),
            TableCol::Metric(*id),
        ));
    }
    cols.push(("Replay", "", TableCol::Replay));

    let gaps = (cols.len() - 1) as f32 * ui.spacing().item_spacing.x;
    let room = ui.available_width() - ui.spacing().scroll.allocated_width() - gaps;
    let columns = &mut app.shot_columns;
    let refit = columns.fit(room, scale, || smallest_for(ui, &cols, scale));

    let mut table = TableBuilder::new(ui)
        .id_salt("shot_table")
        .striped(true)
        .resizable(true)
        // Every cell — the header row and the data alike — centres its text
        // in the column, so a row reads as centred columns instead of text
        // hugging the left edge of each cell.
        .cell_layout(egui::Layout {
            main_align: egui::Align::Center,
            ..egui::Layout::left_to_right(egui::Align::Center)
        })
        .auto_shrink([true, false])
        .min_scrolled_height(body_height)
        .max_scroll_height(body_height);
    if refit {
        table.reset();
    }
    let (_, others) = columns.widths.split_last().expect("there are columns");
    for width in others {
        table = table.column(Column::initial(*width).at_least(36.0 * scale));
    }
    table = table.column(Column::remainder().at_least(36.0 * scale));

    // Which row pressed its replay button (handled after the table so the
    // `app` borrow stays clean).
    let mut replay_row: Option<usize> = None;

    table
        .header(header_height, |mut header| {
            for (title, _, _) in &cols {
                header.col(|ui| {
                    cell_centered(ui, |ui| {
                        ui.label(
                            egui::RichText::new(*title)
                                .strong()
                                .size(base * scale)
                                .color(header_text),
                        );
                    });
                });
            }
        })
        .body(|body| {
            columns.track(body.widths());
            // Rows come from the persistent shot store (newest first), so
            // previous sessions' shots stay listed across restarts. The
            // filters narrow the list: `shown` holds the store's indexes that
            // pass them, in the store's order.
            body.rows(32.0 * scale, shown.len(), |mut row| {
                let idx = shown[row.index()];
                let stored = &state.shot_store[idx];
                let s = &stored.shot;
                // One column per spec, in order.
                for (_, _, kind) in &cols {
                    let strong = matches!(kind, TableCol::Metric(id) if bold.contains(id));
                    match kind {
                        TableCol::Shot => {
                            let label = labels[row.index()].clone();
                            row.col(|ui| {
                                cell_centered(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(label.as_str()).size(base * scale),
                                    );
                                });
                            });
                        }
                        TableCol::Result => {
                            row.col(|ui| {
                                cell_centered(ui, |ui| {
                                    let color = match s.result.as_str() {
                                        "Good" => palette.readable(palette.good),
                                        "Bad" | "Invalid" => palette.readable(palette.error),
                                        _ => ui.visuals().text_color(),
                                    };
                                    ui.label(
                                        egui::RichText::new(&s.result)
                                            .color(color)
                                            .strong()
                                            .size(base * scale),
                                    );
                                });
                            });
                        }
                        TableCol::Club => {
                            row.col(|ui| {
                                cell_centered(ui, |ui| {
                                    ui.label(egui::RichText::new(&s.club).size(base * scale));
                                });
                            });
                        }
                        TableCol::Metric(id) => {
                            row.col(|ui| {
                                cell_centered(ui, |ui| {
                                    let text = egui::RichText::new(table_cell(*id, s)).size(base * scale);
                                    // A bold column wears the real bold face
                                    // (the bundled proportional font has none)
                                    // and keeps the strong colour on top.
                                    ui.label(if strong {
                                        text.font(theme::bold_font(base * scale)).strong()
                                    } else {
                                        text
                                    });
                                });
                            });
                        }
                        TableCol::Replay => {
                            row.col(|ui| {
                                cell_centered(ui, |ui| {
                                    // Per-shot replay: opens that shot in a
                                    // dedicated OS window (metrics + both angles
                                    // + scrub + speed). A shot without clips has
                                    // nothing to replay: its arrow is disabled
                                    // (greyed, same size so the column stays in
                                    // line) and a click on it does nothing.
                                    let videos = stored.video_count();
                                    // Less vertical padding, so the button fits
                                    // the row.
                                    ui.spacing_mut().button_padding.y = 3.0;
                                    let btn = ui.add_enabled(
                                        videos > 0,
                                        // ASCII-only glyph: the bundled egui font
                                        // has no U+25B6 (renders as a tofu box).
                                        egui::Button::new(
                                            egui::RichText::new(">").strong().size(base * scale),
                                        )
                                        .min_size(egui::vec2(34.0 * scale, 24.0 * scale)),
                                    );
                                    let hover = if videos > 0 {
                                        format!("Replay this shot in the Shot Replays window ({videos} clip(s))")
                                    } else {
                                        "No video stored for this shot".to_string()
                                    };
                                    if btn.on_hover_text(hover).clicked() {
                                        replay_row = Some(idx);
                                    }
                                });
                            });
                        }
                    }
                }
            });
        });

    if let Some(idx) = replay_row {
        if let Some(stored) = state.shot_store.get(idx) {
            app.open_shot_replay(stored, ui.ctx());
        }
    }
}

/// The export the Shot Data card runs: the filtered list or the whole one.
/// The persistent shot store when there is one, falling back to the
/// in-memory session shots as today.
pub(crate) fn run_export(app: &mut AppShell, state: &UiState, filtered: bool) {
    let store = &state.shot_store;
    let records: Vec<ShotRecord> = if filtered && !store.is_empty() {
        store
            .iter()
            .filter(|stored| app.shot_filters.matches(&stored.shot))
            .map(|stored| stored.shot.clone())
            .collect()
    } else if !store.is_empty() {
        store.iter().map(|stored| stored.shot.clone()).collect()
    } else {
        state.shots.as_ref().clone()
    };
    match export_shots_csv(app, &records) {
        Ok(path) => {
            app.export_feedback = Some((true, Instant::now()));
            app.ctx
                .show_snackbar(format!("Saved successfully to {}", path.display()), 3);
        }
        Err(e) => {
            app.export_feedback = Some((false, Instant::now()));
            app.ctx.show_snackbar(format!("Export failed: {e}"), 3);
        }
    }
}

fn export_shots_csv(app: &AppShell, records: &[ShotRecord]) -> anyhow::Result<PathBuf> {
    let settings = app.ctx.get_settings();
    let custom = settings.launch_monitor.custom_export_path.trim();
    let folder = if custom.is_empty() {
        app.ctx.data_dir.join("Export")
    } else {
        let p = Path::new(custom);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            app.ctx.data_dir.join(p)
        }
    };
    fs::create_dir_all(&folder)?;
    let filename = format!("ShotData_{}.csv", Local::now().format("%Y%m%d_%H%M%S"));
    let full_path = folder.join(filename);
    let csv = format_shots_csv(records);
    fs::write(&full_path, csv)?;
    Ok(full_path)
}

/// Card button that fills its column. In narrow columns the label shrinks so it
/// always keeps clear of the button border.
fn full_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    full_btn_state(ui, label, true)
}

/// The greyed-out twin of [`full_btn`]: the same footprint, no click. The
/// hover text is the disabled one, because that is when it is shown.
fn disabled_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    full_btn_state(ui, label, false)
}

fn full_btn_state(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    const SIDE_GAP: f32 = 8.0;
    let width = ui.available_width();
    let font = button_font(ui, label, width - 2.0 * SIDE_GAP);
    ui.scope(|ui| {
        ui.spacing_mut().button_padding.x = SIDE_GAP;
        let button = || {
            egui::Button::new(egui::RichText::new(label).size(font))
                .truncate()
                .corner_radius(6.0)
        };
        if enabled {
            ui.add_sized(egui::vec2(width, 36.0), button())
        } else {
            // The same centred layout as every other button (add_sized wraps
            // in it), with the disabled look: a greyed button whose text
            // lined up left would be the only one off-centre on the page.
            ui.allocate_ui_with_layout(
                egui::vec2(width, 36.0),
                egui::Layout::centered_and_justified(egui::Direction::TopDown),
                |ui| ui.add_enabled(false, button().min_size(egui::vec2(width, 36.0))),
            )
            .inner
        }
    })
    .inner
}

/// The simulator choice, drawn exactly like the card's buttons: same
/// height, fill, border, radius, text size and colour, hover, pressed and
/// disabled looks included — [`full_btn_state`] verbatim — with a small
/// caret at the right so it still reads as a menu. The label truncates and
/// the hover carries the rest; the opened list is a normal list.
fn choice_button(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    const SIDE_GAP: f32 = 8.0;
    const CARET: f32 = 10.0;
    let width = ui.available_width();
    let font = button_font(ui, label, width - 2.0 * SIDE_GAP - CARET);
    let resp = ui
        .scope(|ui| {
            ui.spacing_mut().button_padding.x = SIDE_GAP;
            let button = || {
                egui::Button::new(egui::RichText::new(label).size(font))
                    .truncate()
                    .corner_radius(6.0)
            };
            if enabled {
                ui.add_sized(egui::vec2(width, 36.0), button())
            } else {
                // The same centred layout as every other button, with the
                // disabled look: [`disabled_btn`]'s, verbatim.
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 36.0),
                    egui::Layout::centered_and_justified(egui::Direction::TopDown),
                    |ui| ui.add_enabled(false, button().min_size(egui::vec2(width, 36.0))),
                )
                .inner
            }
        })
        .inner;
    // The caret, at the right of the button, in the colour the button's own
    // text is in right now — idle, hover, pressed and disabled included:
    // the same call the button makes for its galley.
    let visuals = ui.style().interact(&resp);
    let r = resp.rect;
    let x = r.max.x - SIDE_GAP;
    let cy = r.center().y;
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(x - CARET, cy - 2.0),
            egui::pos2(x, cy - 2.0),
            egui::pos2(x - CARET / 2.0, cy + 3.0),
        ],
        visuals.text_color(),
        egui::Stroke::NONE,
    ));
    resp
}

/// The button text size that keeps `label` within `max_width`, shrinking to
/// 9px at the very least.
fn button_font(ui: &mut egui::Ui, label: &str, max_width: f32) -> f32 {
    let mut font = egui::TextStyle::Button.resolve(ui.style());
    ui.fonts(|fonts| {
        let text_width = |font: &egui::FontId| {
            fonts
                .layout_no_wrap(label.to_owned(), font.clone(), theme::measure_text())
                .size()
                .x
        };
        while font.size > 9.0 && text_width(&font) > max_width {
            font.size -= 0.5;
        }
    });
    font.size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_share_the_room_but_stay_readable() {
        assert_eq!(share_out(90.0, &[1.0, 2.0], &[10.0, 10.0]), [30.0, 60.0]);
        assert_eq!(share_out(90.0, &[1.0, 8.0], &[30.0, 10.0]), [30.0, 60.0]);
        assert_eq!(share_out(5.0, &[1.0, 1.0], &[30.0, 10.0]), [30.0, 10.0]);
    }

    /// C5-7: the open panel's band is exactly the rows when they all fit.
    /// Before the fix it was allocated the whole-row cap — as many rows as
    /// *could* fit — so a tall window with a short list showed empty space
    /// inside the Last Shot card. Capped, it is the cap and the rows scroll.
    #[test]
    fn the_open_panel_band_is_the_rows_when_they_fit() {
        let row_h = 100.0;
        let gap = 8.0;
        // A tall window, three rows: the band is the three rows, not the many
        // whole rows the cap would allow.
        let (band, capped) = band_height(3, row_h, gap, 2000.0, 200.0);
        assert!(!capped, "three rows fit a tall window");
        let rows_h = 3.0 * row_h + 2.0 * gap;
        assert!(
            (band - rows_h).abs() < 0.5,
            "the band is the rows: {band} vs {rows_h}"
        );
        // The old whole-row cap would have been far taller — the empty space.
        let cap = (2000.0f32 - 200.0).max(row_h);
        let whole = ((cap + gap) / (row_h + gap)).floor() as usize;
        let old_band = whole as f32 * row_h + (whole as f32 - 1.0) * gap;
        assert!(
            old_band > band + 100.0,
            "the cap was much taller: {old_band}"
        );
        // A short window, many rows: capped at the cap, the rows scroll.
        let (band, capped) = band_height(20, row_h, gap, 300.0, 200.0);
        assert!(capped, "twenty rows do not fit a short window");
        assert!(
            band < 20.0 * row_h,
            "the capped band is the cap, not all rows"
        );
    }

    /// C5-8: the Customize popup's Reset writes the card's own default, and
    /// Undo puts the list back. Before the fix Reset used
    /// `HomePanelSettings::default()` — the Last Shot panel's list — for both
    /// cards, so resetting Shot Data wrote the panel's 20 values into the
    /// 9-column table; and "Undo" was a `ui.weak` label whose `clicked()`
    /// never fired, so a reset could not be undone.
    #[test]
    fn reset_writes_the_cards_own_default_and_undo_restores() {
        use crate::ui::shot_metrics::{TABLE_DEFAULT, TILE_ORDER};
        let temp_guard = crate::testdirs::TempDirGuard::new("home-reset");
        let dir = temp_guard.path().join("ctx");
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cx = crate::state::SharedContext::new_in_dir(dir, tx);
        // The Shot Data table holding the panel's list — the corruption the
        // reset bug produced — so a correct reset has something to undo.
        cx.update_settings(|s| s.home_panels.shots_table.values = TILE_ORDER.to_vec());
        let egui_ctx = egui::Context::default();
        let state = cx.snapshot();
        // Reset the Shot Data card: its own default, not the panel's.
        home_reset(HomeCard::Table, &cx, &state, &egui_ctx);
        assert_eq!(
            cx.get_settings().home_panels.shots_table.values,
            TABLE_DEFAULT.to_vec(),
            "Reset wrote the Shot Data card's own default"
        );
        // Undo puts the list from before the reset back.
        home_undo(HomeCard::Table, &cx, &egui_ctx);
        assert_eq!(
            cx.get_settings().home_panels.shots_table.values,
            TILE_ORDER.to_vec(),
            "Undo restored the list from before the reset"
        );
        // The Last Shot card resets to the panel's own default.
        cx.update_settings(|s| s.home_panels.last_shot_panel.values = TABLE_DEFAULT.to_vec());
        let state = cx.snapshot();
        home_reset(HomeCard::Panel, &cx, &state, &egui_ctx);
        assert_eq!(
            cx.get_settings().home_panels.last_shot_panel.values,
            TILE_ORDER.to_vec(),
            "Reset wrote the Last Shot card's own default"
        );
    }

    #[test]
    fn columns_the_user_changed_keep_their_proportions() {
        let smallest = || vec![10.0, 10.0];
        let mut columns = ShotColumns::default();
        assert!(columns.fit(100.0, 1.0, smallest));
        assert_eq!(columns.widths, [50.0, 50.0]);
        for _ in 0..5 {
            assert!(!columns.fit(100.0, 1.0, smallest));
            columns.track(&[50.0, 50.0]);
        }
        // Dragged.
        columns.track(&[60.0, 40.0]);
        columns.track(&[75.0, 25.0]);
        assert!(columns.fit(200.0, 1.0, smallest));
        assert_eq!(columns.widths, [150.0, 50.0]);
        // Too small for that, and back: what the table does about it is not the
        // user's wish.
        assert!(columns.fit(24.0, 1.0, smallest));
        columns.track(&[14.0, 10.0]);
        columns.track(&[15.0, 10.0]);
        assert!(columns.fit(100.0, 1.0, smallest));
        assert_eq!(columns.widths, [75.0, 25.0]);
    }
    /// Comfortable and Spacious give every column more room than Compact,
    /// enough for the scaled text, and a density change alone refits.
    #[test]
    fn denser_text_gets_wider_shot_columns() {
        use crate::settings::HomeDensity;
        let (title_w, text_w) = (40.0_f32, 52.0_f32);
        let floor = |d: HomeDensity| column_floor(title_w, text_w, d.scale());
        let (c, m, s) = (
            floor(HomeDensity::Compact),
            floor(HomeDensity::Comfortable),
            floor(HomeDensity::Spacious),
        );
        assert!(c < m && m < s, "{c} < {m} < {s}");
        for d in HomeDensity::ALL {
            assert!(
                floor(d) >= title_w.max(text_w) * d.scale(),
                "{d:?} fits its scaled text"
            );
        }
        let mut columns = ShotColumns::default();
        let smallest = |d: HomeDensity| move || vec![column_floor(title_w, text_w, d.scale()); 2];
        assert!(columns.fit(1000.0, 1.0, smallest(HomeDensity::Compact)));
        assert!(!columns.fit(1000.0, 1.0, smallest(HomeDensity::Compact)));
        assert!(
            columns.fit(1000.0, 1.5, smallest(HomeDensity::Spacious)),
            "same room, new density refits"
        );
        let tight = 2.0 * s;
        assert!(columns.fit(tight, 1.5, smallest(HomeDensity::Spacious)));
        assert!(columns.widths.iter().all(|w| *w >= s - 0.01));
    }

    #[test]
    fn link_warning_renders_text_and_clears_on_dismiss() {
        let temp_guard = crate::testdirs::TempDirGuard::new("home-link-warn");
        let dir = temp_guard.path().join("ctx");
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cx = crate::state::SharedContext::new_in_dir(dir, tx);
        let msg = "USB connection unstable: 3 drops in 10 minutes. Try a different USB port or cable, and avoid hubs or extension cables.";
        cx.set_link_warning("usb", msg);
        let warning = cx.snapshot().link_warning.expect("warning stored");
        assert_eq!(warning.mode, "usb");
        assert_eq!(warning.tone, crate::status::Tone::Warning);
        assert_eq!(warning.message, msg);

        let egui_ctx = egui::Context::default();
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                render_link_warning(ui, &cx, &warning);
            });
        });
        cx.clear_link_warning();
        assert!(
            cx.snapshot().link_warning.is_none(),
            "dismiss clears warning"
        );
    }
}
