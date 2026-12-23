//! Window of the built-in OpenConnect tester: a stand-in for the simulator that
//! shows what the app sends and lets the user pick the club.

use crate::open_connect::tester::{
    lock, AckMode, Command, Direction, LogEntry, MsgKind, Shot, State, Status, Tester,
    DEFAULT_CLUB, DEFAULT_READY_DELAY, MIN_DISTANCE,
};
use crate::open_connect::{BallData, OpenConnectApiMessage};
use crate::settings::{OpenConnectSettings, SIMULATOR_PORTS};
use crate::state::{BackendCommand, SharedContext};
use crate::ui::theme;
use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use std::time::Duration;

/// The simulator port the app looks for by itself that needs no privileges.
const UNPRIVILEGED_PORT: u16 = 9210;
const PORT_PRESETS: [(u16, &str); 3] = [
    (921, "921 (GSPro)"),
    (999, "999 (IT)"),
    (9210, "9210 (Muni)"),
];
const CLUBS: [(&str, &str); 6] = [
    ("PT", "PT (Putter)"),
    (DEFAULT_CLUB, "DR"),
    ("3W", "3W"),
    ("7I", "7I"),
    ("PW", "PW"),
    ("SW", "SW"),
];
/// HLA within this many degrees counts as straight.
const STRAIGHT_DEG: f64 = 0.5;
/// The preview widens the launch angle so small putting errors are visible.
const ANGLE_GAIN: f64 = 3.0;
/// Timeline rows are one line high: a longer line is cut here. The cut
/// keeps the row inside the window's width at the monospace size, so a
/// long JSON line never wraps into the fixed row height.
const MAX_ROW_CHARS: usize = 120;

/// Port to offer: the one the app connects to, if it can be opened.
/// The four readiness combinations of the OpenAPI status check.
const STATUS_COMBOS: [(&str, bool, Option<bool>); 4] = [
    ("Not ready", false, Some(false)),
    ("Ready, no ball", true, Some(false)),
    ("Ready, ball", true, Some(true)),
    ("Ready, no ball field", true, None),
];

fn tri(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "--",
    }
}

fn default_port(settings: &OpenConnectSettings) -> u16 {
    let privileged = settings.gs_pro_port < 1024 && !cfg!(any(windows, target_os = "macos"));
    // Found from any of the well-known ports only.
    if privileged && SIMULATOR_PORTS.contains(&settings.gs_pro_port) {
        UNPRIVILEGED_PORT
    } else {
        settings.gs_pro_port
    }
}

fn flags(message: &OpenConnectApiMessage, split: bool) -> String {
    let Some(o) = &message.shot_data_options else {
        return "-".to_string();
    };
    let flags = [
        (o.contains_ball_data, "Ball"),
        (o.contains_club_data, "Club"),
        // Before the rest, so that a narrow column does not cut it off.
        (split, "(split)"),
        (o.launch_monitor_is_ready, "Ready"),
        (o.is_heart_beat, "HB"),
    ];
    let set: Vec<&str> = flags.iter().filter(|f| f.0).map(|f| f.1).collect();
    set.join(" ")
}

/// The JSON of a shot; both packets if it arrived split.
fn shot_json(shot: &Shot) -> String {
    match &shot.club_raw {
        Some(club) => format!("{}\n\n{}", pretty_json(&shot.raw), pretty_json(club)),
        None => shot.raw.clone(),
    }
}

fn pretty_json(raw: &str) -> String {
    serde_json::from_str::<serde_json::Value>(raw)
        .and_then(|v| serde_json::to_string_pretty(&v))
        .unwrap_or_else(|_| raw.to_string())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Shots,
    Log,
    Timeline,
}

/// An open tester. Dropping it stops the server.
pub struct TesterWindow {
    ctx: SharedContext,
    server: Tester,
    ip: String,
    port: u16,
    tab: Tab,
    selected_shot: Option<u64>,
    selected_log: Option<u64>,
    hide_heartbeats: bool,
}

pub fn tester_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("open_connect_tester_window")
}

impl TesterWindow {
    /// Opens the window with the server already listening.
    pub fn open(ctx: &SharedContext) -> Self {
        let repaint_ctx = ctx.clone();
        let window = Self {
            ctx: ctx.clone(),
            server: Tester::spawn(move || repaint_ctx.request_repaint()),
            ip: "127.0.0.1".to_string(),
            port: default_port(&ctx.get_settings().open_connect),
            tab: Tab::Shots,
            selected_shot: None,
            selected_log: None,
            hide_heartbeats: true,
        };
        window.start();
        window
    }

    /// Returns `false` when the user closed it.
    pub fn render(&mut self, scale_percent: u32, egui_ctx: &egui::Context) -> bool {
        theme::show_secondary_window(
            egui_ctx,
            tester_viewport_id(),
            "OpenConnect Tester",
            [1100.0, 740.0],
            [960.0, 600.0],
            scale_percent,
            |_, ui| self.ui(ui),
        )
    }

    fn command(&self, command: Command) {
        self.server.command(command);
    }

    fn start(&self) {
        self.command(Command::Start {
            ip: self.ip.clone(),
            port: self.port,
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let shared = self.server.shared.clone();
        let mut state = lock(&shared);
        egui::TopBottomPanel::top("tester_top").show_inside(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui, &state);
            ui.add_space(2.0);
        });
        egui::TopBottomPanel::bottom("tester_tabs")
            .resizable(true)
            .default_height(290.0)
            .min_height(150.0)
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, Tab::Shots, "Shots Table");
                    ui.selectable_value(&mut self.tab, Tab::Log, "Raw Wire Log");
                    ui.selectable_value(&mut self.tab, Tab::Timeline, "Timeline");
                });
                ui.separator();
                match self.tab {
                    Tab::Shots => self.shots_tab(ui, &mut state),
                    Tab::Log => self.log_tab(ui, &mut state),
                    Tab::Timeline => self.timeline_tab(ui, &mut state),
                }
            });
        egui::SidePanel::left("tester_club")
            .resizable(false)
            .exact_width(270.0)
            .show_inside(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.club_panel(ui, &mut state));
            });
        egui::CentralPanel::default().show_inside(ui, |ui| {
            ui.heading("Last Shot");
            let shot = state.shots.last();
            ui.horizontal_top(|ui| {
                trajectory(ui, shot.and_then(|s| s.message.ball_data.as_ref()));
                ui.add_space(8.0);
                ui.vertical(|ui| match shot {
                    Some(shot) => last_shot_card(ui, shot),
                    None => {
                        ui.weak("Waiting for a shot…");
                    }
                });
            });
        });
    }

    fn top_bar(&mut self, ui: &mut egui::Ui, state: &State) {
        let running = matches!(state.status, Status::Listening | Status::Connected(_));
        ui.horizontal(|ui| {
            ui.label("Bind IP");
            ui.add(egui::TextEdit::singleline(&mut self.ip).desired_width(110.0));
            ui.label("Port");
            ui.add(egui::DragValue::new(&mut self.port).range(1..=u16::MAX));
            for (port, label) in PORT_PRESETS {
                if ui.selectable_label(self.port == port, label).clicked() {
                    self.port = port;
                    if running {
                        self.start();
                    }
                }
            }
            ui.separator();
            if running {
                if ui.button("Stop Server").clicked() {
                    self.command(Command::Stop);
                }
            } else if ui.button("Start Server").clicked() {
                self.start();
            }
            let connected = matches!(state.status, Status::Connected(_));
            if ui
                .add_enabled(connected, egui::Button::new("Disconnect Client"))
                .clicked()
            {
                self.command(Command::Disconnect);
            }
            let waiting = matches!(state.status, Status::Listening);
            if ui
                .add_enabled(waiting, egui::Button::new("Connect App"))
                .on_hover_text("Connect this app to the tester, like Connect on the Home page")
                .clicked()
            {
                self.ctx.send(BackendCommand::ConnectGsPro);
            }
        });
        ui.horizontal(|ui| {
            let palette = theme::Palette::of(ui.ctx());
            let (color, text) = match &state.status {
                Status::Stopped => (palette.muted, "STOPPED".to_string()),
                Status::Listening => (palette.warning, "LISTENING".to_string()),
                Status::Connected(peer) => (palette.good, format!("CONNECTED ({peer})")),
                Status::Error(_) => (palette.error, "ERROR".to_string()),
            };
            let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 5.0, color);
            let readable = palette.readable(color);
            ui.label(RichText::new(text).color(readable).strong());
            ui.separator();
            ui.label(format!("Shots: {}", state.shot_count));
            ui.label(format!("Heartbeats: {}", state.heartbeat_count));
            ui.label(format!("Messages: {}", state.message_count));
            ui.separator();
            self.status_light(ui, state);
        });
        // The GSPro check: send each readiness combination on demand.
        ui.horizontal_wrapped(|ui| {
            ui.label("Send status:");
            for (label, ready, ball) in STATUS_COMBOS {
                if ui
                    .button(label)
                    .on_hover_text("One status message from the app with exactly these values")
                    .clicked()
                {
                    self.ctx.send(BackendCommand::SendSimulatorStatus(ready, ball));
                }
            }
        });
        if let Status::Error(e) = &state.status {
            let palette = theme::Palette::of(ui.ctx());
            let color = palette.readable(palette.error);
            ui.colored_label(color, e);
        }
    }

    /// The GSPro-like status light: big and green when the last message said
    /// ready, grey when it said not ready, and a ball indicator beside it
    /// (unknown/no/yes). It reflects the last message received, status or
    /// shot.
    fn status_light(&mut self, ui: &mut egui::Ui, state: &State) {
        let palette = theme::Palette::of(ui.ctx());
        let (light, text) = match state.last_ready {
            Some(true) => (palette.good, "READY"),
            Some(false) => (palette.muted, "NOT READY"),
            None => (palette.muted, "NO MESSAGE"),
        };
        let (rect, _) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 13.0, light);
        ui.label(
            RichText::new(text)
                .strong()
                .color(palette.readable(light)),
        );
        ui.add_space(8.0);
        let (ball_color, ball_text) = match state.last_ball_detected {
            Some(true) => (palette.good, "BALL: YES"),
            Some(false) => (palette.muted, "BALL: NO"),
            None => (palette.accent, "BALL: UNKNOWN"),
        };
        let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 7.0, ball_color);
        ui.label(
            RichText::new(ball_text)
                .color(palette.readable(ball_color)),
        );
        ui.add_space(4.0);
    }

    /// Every message the tester received and every reply it sent, with the
    /// readiness they carried, and the light changes between them.
    fn timeline_tab(&mut self, ui: &mut egui::Ui, state: &mut State) {
        ui.horizontal(|ui| {
            if ui.button("Clear").clicked() {
                state.timeline.clear();
            }
            ui.weak(format!("{} entries", state.timeline.len()));
        });
        let palette = theme::Palette::of(ui.ctx());
        let height = ui.text_style_height(&egui::TextStyle::Monospace);
        let entries = &state.timeline;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .stick_to_bottom(true)
            .show_rows(ui, height + 4.0, entries.len(), |ui, range| {
                for entry in &entries[range] {
                    let (arrow, color) = match entry.direction {
                        Direction::Rx => ("RX <--", palette.accent),
                        Direction::Tx => ("TX -->", palette.good),
                        Direction::Info => ("  --  ", palette.muted),
                    };
                    let kind = match entry.kind {
                        MsgKind::Status => "status",
                        MsgKind::Shot => "shot",
                        MsgKind::Club => "club",
                        MsgKind::PlayerInfo => "201",
                        MsgKind::Ack => "200",
                        MsgKind::Ready => "202",
                        MsgKind::Error => "5xx",
                        MsgKind::Info => "note",
                    };
                    let mut line = format!(
                        "{} {arrow} {kind:<8} ready:{} ball:{} shot:{}",
                        entry.time,
                        tri(entry.ready),
                        tri(entry.ball),
                        entry
                            .shot_number
                            .map_or_else(|| "--".to_string(), |n| n.to_string()),
                    );
                    if entry.direction != Direction::Info {
                        line.push_str(&format!("  {}", entry.text.replace(['\r', '\n'], " ")));
                    } else {
                        line.push_str(&format!("  {}", entry.text));
                    }
                    // One line high, like the wire log: cut the text to the
                    // row's width here — a long JSON line must not wrap into
                    // the fixed row height.
                    if line.chars().count() > MAX_ROW_CHARS {
                        let cut: String = line.chars().take(MAX_ROW_CHARS - 1).collect();
                        line = format!("{cut}…");
                    }
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    ui.label(
                        RichText::new(line)
                            .monospace()
                            .color(palette.readable(color)),
                    );
                }
            });
    }

    fn club_panel(&mut self, ui: &mut egui::Ui, state: &mut State) {
        ui.heading("Simulator / Club");
        ui.add_space(4.0);
        let mut changed = false;
        egui::Grid::new("clubs").num_columns(3).show(ui, |ui| {
            for (i, (code, label)) in CLUBS.into_iter().enumerate() {
                let button = egui::Button::new(RichText::new(label).strong())
                    .selected(state.club == code)
                    .min_size(egui::vec2(76.0, 30.0));
                if ui.add(button).clicked() {
                    state.club = code;
                    changed = true;
                }
                if i % 3 == 2 {
                    ui.end_row();
                }
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("Handed");
            for (left, label) in [(false, "RH"), (true, "LH")] {
                if ui
                    .selectable_label(state.left_handed == left, label)
                    .clicked()
                {
                    state.left_handed = left;
                    changed = true;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Distance to target");
            ui.add(
                egui::DragValue::new(&mut state.distance)
                    .range(MIN_DISTANCE..=1000.0)
                    .speed(0.5)
                    .suffix(" yd"),
            );
        });
        ui.add_space(8.0);
        let connected = matches!(state.status, Status::Connected(_));
        if ui
            .add_enabled(connected, egui::Button::new("Send Player Info (201)"))
            .clicked()
            || (changed && connected && state.auto_send_player)
        {
            self.command(Command::SendPlayer);
        }
        ui.checkbox(
            &mut state.auto_send_player,
            "Auto-send 201 on connect & club change",
        );
        ui.add_space(8.0);
        ui.label("Shot ACK");
        ui.horizontal(|ui| {
            ui.radio_value(&mut state.ack_mode, AckMode::Ok, "200 OK");
            ui.radio_value(&mut state.ack_mode, AckMode::Error, "501 Error");
            ui.radio_value(&mut state.ack_mode, AckMode::None, "No ACK");
        });
        ui.add_space(8.0);
        ui.strong("GSPro behaviour");
        ui.checkbox(
            &mut state.reply_200_to_status,
            "Reply 200 to status messages",
        )
        .on_hover_text("What GSPro really answers a status message with is unknown; test both");
        let mut ready_pair = state.gspro_ready_delay.is_some();
        if ui
            .checkbox(
                &mut ready_pair,
                "Send 202 \"GSPro ready\" + fresh 201 after a shot",
            )
            .on_hover_text("GSPro waits a few seconds after a shot's 200, then says it is ready and sends the next hole's 201")
            .changed()
        {
            state.gspro_ready_delay =
                if ready_pair { Some(DEFAULT_READY_DELAY) } else { None };
        }
        if let Some(delay) = &mut state.gspro_ready_delay {
            ui.indent("gspro_ready_delay", |ui| {
                ui.horizontal(|ui| {
                    ui.label("after");
                    let mut secs = delay.as_secs().max(1);
                    ui.add(egui::DragValue::new(&mut secs).range(1..=120).suffix(" s"));
                    *delay = Duration::from_secs(secs);
                });
            });
        }
    }

    fn shots_tab(&mut self, ui: &mut egui::Ui, state: &mut State) {
        if ui.button("Clear").clicked() {
            state.shots.clear();
            self.selected_shot = None;
        }
        let selected = state
            .shots
            .iter()
            .find(|s| Some(s.id) == self.selected_shot);
        // 300, not more: at the window's smallest size the shots table needs
        // the room for its columns, or the last one gets squeezed shut.
        egui::SidePanel::right("shot_json")
            .default_width(300.0)
            .show_inside(ui, |ui| {
                json_preview(ui, selected.map(shot_json).as_deref());
            });
        egui::CentralPanel::default().show_inside(ui, |ui| {
            ui.style_mut().interaction.selectable_labels = false;
            let mut table = TableBuilder::new(ui)
                .striped(true)
                .sense(egui::Sense::click());
            for width in [36.0, 85.0, 115.0, 50.0, 50.0, 45.0, 50.0, 40.0] {
                table = table.column(Column::initial(width).clip(true));
            }
            table
                .column(Column::remainder().clip(true))
                .header(20.0, |mut header| {
                    for title in [
                        "#", "Time", "Device", "Speed", "HLA", "VLA", "Spin", "Club", "Flags",
                    ] {
                        header.col(|ui| {
                            ui.strong(title);
                        });
                    }
                })
                .body(|body| {
                    body.rows(18.0, state.shots.len(), |mut row| {
                        // Newest first.
                        let shot = &state.shots[state.shots.len() - 1 - row.index()];
                        row.set_selected(self.selected_shot == Some(shot.id));
                        let m = &shot.message;
                        let ball = |f: fn(&BallData) -> f64, decimals: usize| {
                            m.ball_data
                                .as_ref()
                                .map_or("-".to_string(), |b| format!("{:.decimals$}", f(b)))
                        };
                        for cell in [
                            m.shot_number.to_string(),
                            shot.time.clone(),
                            m.device_id.clone(),
                            ball(|b| b.speed, 1),
                            ball(|b| b.hla, 1),
                            ball(|b| b.vla, 1),
                            ball(|b| b.total_spin, 0),
                            shot.club.clone(),
                            flags(m, shot.split),
                        ] {
                            row.col(|ui| {
                                ui.label(cell);
                            });
                        }
                        if row.response().clicked() {
                            self.selected_shot = Some(shot.id);
                        }
                    });
                });
        });
    }

    fn log_tab(&mut self, ui: &mut egui::Ui, state: &mut State) {
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.hide_heartbeats, "Hide Heartbeats");
            if ui.button("Clear").clicked() {
                state.log.clear();
                self.selected_log = None;
            }
        });
        let selected = state.log.iter().find(|e| Some(e.id) == self.selected_log);
        egui::SidePanel::right("log_json")
            .default_width(360.0)
            .show_inside(ui, |ui| {
                json_preview(ui, selected.map(|e| e.text.as_str()));
            });
        egui::CentralPanel::default().show_inside(ui, |ui| {
            let visible: Vec<&LogEntry> = state
                .log
                .iter()
                .filter(|e| !(self.hide_heartbeats && e.heartbeat))
                .collect();
            let palette = theme::Palette::of(ui.ctx());
            let height = ui.text_style_height(&egui::TextStyle::Monospace);
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .stick_to_bottom(true)
                .show_rows(ui, height, visible.len(), |ui, range| {
                    for entry in &visible[range] {
                        let (arrow, color) = match entry.direction {
                            Direction::Rx => ("RX <--", palette.accent),
                            Direction::Tx => ("TX -->", palette.good),
                            Direction::Info => ("  --  ", palette.muted),
                        };
                        let line = format!("{} {arrow} {}", entry.time, entry.text)
                            .replace(['\r', '\n'], " ");
                        let text = RichText::new(line)
                            .monospace()
                            .color(palette.readable(color));
                        let label =
                            egui::SelectableLabel::new(self.selected_log == Some(entry.id), text);
                        // Keep rows one line high; the preview shows the rest.
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                        if ui.add(label).clicked() {
                            self.selected_log = Some(entry.id);
                        }
                    }
                });
        });
    }
}

fn json_preview(ui: &mut egui::Ui, raw: Option<&str>) {
    egui::ScrollArea::both()
        .auto_shrink(false)
        .show(ui, |ui| match raw {
            Some(raw) => {
                ui.add(egui::Label::new(RichText::new(pretty_json(raw)).monospace()).extend());
            }
            None => {
                ui.weak("Click a row to inspect its JSON.");
            }
        });
}

/// Positive HLA is right of the target line: a push for a right-hander.
fn hla_shape(hla: f64, left_handed: bool) -> &'static str {
    if hla.abs() <= STRAIGHT_DEG {
        "Straight"
    } else if (hla > 0.0) != left_handed {
        "Push"
    } else {
        "Pull"
    }
}

fn hla_color(palette: &theme::Palette, hla: f64) -> Color32 {
    if hla.abs() <= STRAIGHT_DEG {
        palette.good
    } else {
        palette.warning
    }
}

fn last_shot_card(ui: &mut egui::Ui, shot: &Shot) {
    let m = &shot.message;
    ui.label(format!(
        "Shot #{}  •  {}  •  {}  •  {}",
        m.shot_number, m.device_id, shot.club, shot.time
    ));
    ui.weak(format!("Units: {}  •  API {}", m.units, m.api_version));
    let big = |ui: &mut egui::Ui, title: &str, value: String, color: Color32| {
        ui.vertical(|ui| {
            ui.weak(title);
            ui.label(RichText::new(value).size(28.0).strong().color(color));
        });
    };
    let strong = ui.visuals().strong_text_color();
    let palette = theme::Palette::of(ui.ctx());
    if let Some(b) = &m.ball_data {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            big(ui, "Ball speed (mph)", format!("{:.1}", b.speed), strong);
            ui.add_space(16.0);
            let side = match hla_shape(b.hla, shot.left_handed) {
                "Straight" => "",
                _ if b.hla > 0.0 => " (right)",
                _ => " (left)",
            };
            let title = format!("HLA: {}{side}", hla_shape(b.hla, shot.left_handed));
            let color = palette.readable(hla_color(&palette, b.hla));
            big(ui, &title, format!("{:+.1}°", b.hla), color);
            ui.add_space(16.0);
            big(ui, "VLA", format!("{:.1}°", b.vla), strong);
        });
        ui.add_space(6.0);
        egui::Grid::new("spin")
            .num_columns(4)
            .spacing([20.0, 4.0])
            .show(ui, |ui| {
                for title in ["Total spin", "Back spin", "Side spin", "Spin axis"] {
                    ui.weak(title);
                }
                ui.end_row();
                ui.label(format!("{:.0} rpm", b.total_spin));
                ui.label(format!("{:.0} rpm", b.back_spin));
                ui.label(format!("{:.0} rpm", b.side_spin));
                ui.label(format!("{:.1}°", b.spin_axis));
                ui.end_row();
            });
    }
    let has_club = m
        .shot_data_options
        .as_ref()
        .is_none_or(|o| o.contains_club_data);
    if let Some(c) = m.club_data.as_ref().filter(|_| has_club) {
        ui.add_space(6.0);
        ui.strong("Club data");
        let mut parts = vec![format!("Speed {:.1} mph", c.speed)];
        for (name, value) in [
            ("AoA", c.angle_of_attack),
            ("Path", c.path),
            ("Face", c.face_to_target),
            ("Loft", c.loft),
        ] {
            if let Some(v) = value {
                parts.push(format!("{name} {v:.1}°"));
            }
        }
        ui.label(parts.join("  •  "));
    }
}

/// Top-down view: the dashed target line, the launch direction, and ball speed
/// as line length and bar height.
fn trajectory(ui: &mut egui::Ui, ball: Option<&BallData>) {
    let size = egui::vec2(230.0, ui.available_height().clamp(180.0, 320.0));
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    // The preview is a picture, so it sits on the shared video background
    // with its marks lifted to read on it.
    let palette = theme::Palette::of(ui.ctx());
    let canvas = theme::video_bg(&palette);
    let ink = theme::text_on(canvas);
    let faint = theme::readable_on(&palette, palette.muted, canvas, 4.5);
    painter.rect_filled(rect, 6.0, canvas);
    let origin = egui::pos2(rect.center().x - 10.0, rect.bottom() - 28.0);
    let reach = origin.y - rect.top() - 24.0;
    let font = egui::FontId::proportional(11.0);
    painter.extend(egui::Shape::dashed_line(
        &[origin, origin - egui::vec2(0.0, reach)],
        egui::Stroke::new(1.5_f32, faint),
        6.0,
        4.0,
    ));
    painter.text(
        egui::pos2(origin.x, rect.top() + 4.0),
        egui::Align2::CENTER_TOP,
        "TARGET",
        font.clone(),
        faint,
    );
    painter.circle_filled(origin, 6.0, ink);
    let Some(ball) = ball else { return };

    let full_scale = if ball.speed <= 25.0 { 25.0 } else { 200.0 };
    let fraction = (ball.speed / full_scale).clamp(0.0, 1.0) as f32;
    let angle = (ball.hla * ANGLE_GAIN).clamp(-60.0, 60.0).to_radians() as f32;
    let length = reach * fraction.max(0.08);
    let direction = egui::vec2(angle.sin(), -angle.cos());
    painter.arrow(
        origin,
        direction * length,
        egui::Stroke::new(3.0_f32, hla_color(&palette, ball.hla)),
    );

    let bar = egui::Rect::from_min_max(
        egui::pos2(rect.right() - 22.0, origin.y - reach),
        egui::pos2(rect.right() - 10.0, origin.y),
    );
    painter.rect_filled(bar, 2.0, theme::Palette::of(ui.ctx()).surface);
    let mut filled = bar;
    filled.set_top(bar.bottom() - bar.height() * fraction);
    painter.rect_filled(filled, 2.0, palette.accent);
    painter.text(
        egui::pos2(rect.right() - 4.0, rect.top() + 4.0),
        egui::Align2::RIGHT_TOP,
        format!("{full_scale:.0} mph"),
        font.clone(),
        faint,
    );
    painter.text(
        egui::pos2(rect.center().x, rect.bottom() - 4.0),
        egui::Align2::CENTER_BOTTOM,
        format!(
            "{:.1} mph  {:+.1}°  (angle drawn ×{ANGLE_GAIN:.0})",
            ball.speed, ball.hla
        ),
        font,
        ink,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hla_shape_follows_handedness() {
        assert_eq!(hla_shape(0.3, false), "Straight");
        assert_eq!(hla_shape(2.0, false), "Push");
        assert_eq!(hla_shape(2.0, true), "Pull");
        assert_eq!(hla_shape(-2.0, false), "Pull");
    }

    #[test]
    fn offered_port_is_one_the_app_connects_to() {
        let mut settings = OpenConnectSettings {
            gs_pro_port: 12_345,
            ..Default::default()
        };
        assert_eq!(default_port(&settings), 12_345);
        for port in SIMULATOR_PORTS {
            settings.gs_pro_port = port;
            let offered = default_port(&settings);
            assert!(SIMULATOR_PORTS.contains(&offered));
            assert!(offered >= 1024 || cfg!(any(windows, target_os = "macos")));
        }
    }
}
