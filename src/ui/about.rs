//! Help page: a wiki-style viewer for `README.md` + `docs/*.md` (embedded at
//! compile time so the in-app help never drifts from the repository docs),
//! plus the "About & Updates" page (version, update status, project links).
//!
//! Layout mirrors the Settings page: a 220 px left `SidePanel` of grouped
//! pill buttons and a scrolling content column on the right.

use crate::settings::UpdateChannel;
use crate::state::{BackendCommand, UiState, UpdateInstallState, UpdateOutcome};
use crate::ui::{theme, update_progress_label, AppShell};
use crate::updates;
use eframe::egui;
use egui::text::LayoutJob;
use std::sync::OnceLock;

const REPO_URL: &str = "https://github.com/Duwaynef/MLM2PRO-BT-APP";
const RELEASES_URL: &str = "https://github.com/Duwaynef/MLM2PRO-BT-APP/releases";
const ISSUES_URL: &str = "https://github.com/Duwaynef/MLM2PRO-BT-APP/issues";
const KOFI_URL: &str = "https://ko-fi.com/D1D8VL7RV";
const ICONS8_URL: &str = "https://icons8.com";

/// Width of the left navigation tree (same as the Settings page).
const TREE_WIDTH: f32 = 220.0;
/// Height of a navigation pill (same as the Settings page).
const NAV_PILL_HEIGHT: f32 = 36.0;

// ── Pages ──────────────────────────────────────────────────────────────────

/// Every page reachable from the Help sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HelpPage {
    #[default]
    Overview,
    InstallWindows,
    InstallMacos,
    InstallLinux,
    LaunchMonitor,
    Simulator,
    Putting,
    ApiRelay,
    Video,
    ShotHistory,
    Tablet,
    ShotOptimizer,
    UpdateFromPhone,
    Contrast,
    FairPlay,
    Troubleshooting,
    Notices,
    About,
}

/// A markdown-backed help page.
struct DocPage {
    page: HelpPage,
    /// Sidebar label.
    label: &'static str,
    /// Repository path of the source file (used for link resolution and the
    /// "view on GitHub" footer).
    path: &'static str,
    source: &'static str,
}

const DOCS: [DocPage; 17] = [
    DocPage {
        page: HelpPage::Overview,
        label: "Overview",
        path: "README.md",
        source: include_str!("../../README.md"),
    },
    DocPage {
        page: HelpPage::InstallWindows,
        label: "Windows",
        path: "docs/install-windows.md",
        source: include_str!("../../docs/install-windows.md"),
    },
    DocPage {
        page: HelpPage::InstallMacos,
        label: "macOS",
        path: "docs/install-macos.md",
        source: include_str!("../../docs/install-macos.md"),
    },
    DocPage {
        page: HelpPage::InstallLinux,
        label: "Linux",
        path: "docs/install-linux.md",
        source: include_str!("../../docs/install-linux.md"),
    },
    DocPage {
        page: HelpPage::LaunchMonitor,
        label: "Launch Monitor",
        path: "docs/launch-monitor.md",
        source: include_str!("../../docs/launch-monitor.md"),
    },
    DocPage {
        page: HelpPage::Simulator,
        label: "Simulator",
        path: "docs/simulator-setup.md",
        source: include_str!("../../docs/simulator-setup.md"),
    },
    DocPage {
        page: HelpPage::Putting,
        label: "Putting",
        path: "docs/putting-setup.md",
        source: include_str!("../../docs/putting-setup.md"),
    },
    DocPage {
        page: HelpPage::ApiRelay,
        label: "API Relay",
        path: "docs/api-relay.md",
        source: include_str!("../../docs/api-relay.md"),
    },
    DocPage {
        page: HelpPage::Video,
        label: "Video & Alignment",
        path: "docs/video-and-alignment.md",
        source: include_str!("../../docs/video-and-alignment.md"),
    },
    DocPage {
        page: HelpPage::ShotHistory,
        label: "Shot History",
        path: "docs/shot-history.md",
        source: include_str!("../../docs/shot-history.md"),
    },
    DocPage {
        page: HelpPage::Tablet,
        label: "Phone & Tablet Page",
        path: "docs/tablet-page.md",
        source: include_str!("../../docs/tablet-page.md"),
    },
    DocPage {
        page: HelpPage::ShotOptimizer,
        label: "Shot Optimizer",
        path: "docs/shot-optimizer.md",
        source: include_str!("../../docs/shot-optimizer.md"),
    },
    DocPage {
        page: HelpPage::UpdateFromPhone,
        label: "Update from the Phone",
        path: "docs/update-from-phone.md",
        source: include_str!("../../docs/update-from-phone.md"),
    },
    DocPage {
        page: HelpPage::Contrast,
        label: "Contrast",
        path: "docs/contrast.md",
        source: include_str!("../../docs/contrast.md"),
    },
    DocPage {
        page: HelpPage::FairPlay,
        label: "Tournament & Fair Play",
        path: "docs/fair-play.md",
        source: include_str!("../../docs/fair-play.md"),
    },
    DocPage {
        page: HelpPage::Troubleshooting,
        label: "Troubleshooting",
        path: "docs/troubleshooting.md",
        source: include_str!("../../docs/troubleshooting.md"),
    },
    DocPage {
        page: HelpPage::Notices,
        label: "Third-Party Notices",
        path: "licenses/THIRD_PARTY_NOTICES.md",
        source: include_str!("../../licenses/THIRD_PARTY_NOTICES.md"),
    },
];

/// Sidebar groups, in render order.
const NAV_GROUPS: [(&str, &[HelpPage]); 5] = [
    ("Getting Started", &[HelpPage::Overview]),
    (
        "Installation",
        &[
            HelpPage::InstallWindows,
            HelpPage::InstallMacos,
            HelpPage::InstallLinux,
        ],
    ),
    (
        "Core Setup",
        &[
            HelpPage::LaunchMonitor,
            HelpPage::Simulator,
            HelpPage::Putting,
            HelpPage::ApiRelay,
        ],
    ),
    (
        "Features",
        &[
            HelpPage::Video,
            HelpPage::ShotHistory,
            HelpPage::Tablet,
            HelpPage::ShotOptimizer,
            HelpPage::UpdateFromPhone,
            HelpPage::Contrast,
        ],
    ),
    (
        "Reference",
        &[
            HelpPage::FairPlay,
            HelpPage::Troubleshooting,
            HelpPage::Notices,
            HelpPage::About,
        ],
    ),
];

fn doc_index(page: HelpPage) -> Option<usize> {
    DOCS.iter().position(|d| d.page == page)
}

/// The repository paths of every markdown-backed Help page: the pin test in
/// [`crate::updates`] holds them, the release workflow's copy lists and the
/// update's own [`crate::updates::HELP_DOCS`] to one set of names, so a new
/// doc can never ship without the update refreshing it and the Help window
/// showing it.
#[cfg(test)]
pub(crate) fn help_doc_paths() -> Vec<&'static str> {
    DOCS
        .iter()
        .map(|d| d.path)
        .filter(|p| p.starts_with("docs/"))
        .collect()
}

fn page_label(page: HelpPage) -> &'static str {
    match doc_index(page) {
        Some(i) => DOCS[i].label,
        None => "About & Updates",
    }
}

/// Parsed blocks of every doc page, indexed like [`DOCS`].
fn parsed_docs() -> &'static [Vec<Block>] {
    static PARSED: OnceLock<Vec<Vec<Block>>> = OnceLock::new();
    PARSED.get_or_init(|| DOCS.iter().map(|d| parse_markdown(d.source)).collect())
}

// ── Markdown model ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum Span {
    Text(String),
    Bold(String),
    Code(String),
    Link { text: String, url: String },
}

#[derive(Debug, Clone, PartialEq)]
enum ListMarker {
    Bullet,
    Number(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Block {
    Heading(u8, Vec<Span>),
    Paragraph(Vec<Span>),
    ListItem {
        indent: usize,
        marker: ListMarker,
        spans: Vec<Span>,
    },
    Code {
        code: String,
    },
    Quote(Vec<Span>),
    Table {
        header: Vec<Vec<Span>>,
        rows: Vec<Vec<Vec<Span>>>,
    },
    Rule,
}

/// Where a markdown link points.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LinkTarget {
    Page(HelpPage),
    External(String),
    /// Same-page anchor (`#section`) – nothing to do.
    None,
}

/// Resolve a link found in the doc at `from_path` (e.g. `docs/x.md`).
fn resolve_link(url: &str, from_path: &str) -> LinkTarget {
    let url = url.trim();
    if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:") {
        return LinkTarget::External(url.to_string());
    }
    let path = url.split('#').next().unwrap_or_default();
    if path.is_empty() {
        return LinkTarget::None;
    }
    // Normalise relative to the linking file's directory.
    let base_dir = from_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').collect()
    };
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let full = parts.join("/");
    if let Some(doc) = DOCS.iter().find(|d| d.path == full) {
        return LinkTarget::Page(doc.page);
    }
    LinkTarget::External(format!("{REPO_URL}/blob/HEAD/{full}"))
}

// ── Markdown parsing ───────────────────────────────────────────────────────

/// Replace every `![alt](src)` image with its alt text.
fn strip_images(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(pos) = rest.find("![") {
        out.push_str(&rest[..pos]);
        match parse_link(&rest[pos + 1..]) {
            Some((alt, _url, len)) => {
                out.push_str(&alt);
                rest = &rest[pos + 1 + len..];
            }
            None => {
                out.push_str("![");
                rest = &rest[pos + 2..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Parse `[text](url)` at the start of `s`; returns (text, url, byte length).
fn parse_link(s: &str) -> Option<(String, String, usize)> {
    let inner = s.strip_prefix('[')?;
    let close = inner.find(']')?;
    let after = &inner[close + 1..];
    let url_part = after.strip_prefix('(')?;
    let url_end = url_part.find(')')?;
    let text = inner[..close].to_string();
    let url = url_part[..url_end].to_string();
    let len = 1 + close + 1 + 1 + url_end + 1;
    Some((text, url, len))
}

fn parse_inline(src: &str) -> Vec<Span> {
    let cleaned = strip_images(src);
    let mut spans = Vec::new();
    let mut buf = String::new();
    let mut rest = cleaned.as_str();
    let flush = |buf: &mut String, spans: &mut Vec<Span>| {
        if !buf.is_empty() {
            spans.push(Span::Text(std::mem::take(buf)));
        }
    };
    while let Some(ch) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("**") {
            if let Some(end) = after.find("**") {
                flush(&mut buf, &mut spans);
                spans.push(Span::Bold(after[..end].to_string()));
                rest = &after[end + 2..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end) = after.find('`') {
                flush(&mut buf, &mut spans);
                spans.push(Span::Code(after[..end].to_string()));
                rest = &after[end + 1..];
                continue;
            }
        }
        if ch == '[' {
            if let Some((text, url, len)) = parse_link(rest) {
                flush(&mut buf, &mut spans);
                spans.push(Span::Link { text, url });
                rest = &rest[len..];
                continue;
            }
        }
        buf.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    flush(&mut buf, &mut spans);
    spans
}

/// `- item`, `* item`, or `12. item` → (marker, text).
fn parse_list_marker(trimmed: &str) -> Option<(ListMarker, &str)> {
    if let Some(text) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        return Some((ListMarker::Bullet, text));
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        if let Some(text) = trimmed[digits..].strip_prefix(". ") {
            return Some((ListMarker::Number(trimmed[..digits].to_string()), text));
        }
    }
    None
}

fn split_table_row(line: &str) -> Vec<Vec<Span>> {
    let inner = line.trim();
    let inner = inner.strip_prefix('|').unwrap_or(inner);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    inner.split('|').map(|c| parse_inline(c.trim())).collect()
}

fn is_table_separator(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') && t.contains('-') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn parse_markdown(src: &str) -> Vec<Block> {
    let lines: Vec<&str> = src.lines().collect();
    let mut blocks = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    let flush_para = |para: &mut Vec<&str>, blocks: &mut Vec<Block>| {
        if !para.is_empty() {
            blocks.push(Block::Paragraph(parse_inline(&para.join(" "))));
            para.clear();
        }
    };

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end();
        let trimmed = line.trim_start();
        let lead = line.len() - trimmed.len();

        // Fenced code block.
        if trimmed.starts_with("```") {
            flush_para(&mut para, &mut blocks);
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                let l = lines[i];
                let strip = l.len() - l.trim_start().len();
                code_lines.push(&l[strip.min(lead)..]);
                i += 1;
            }
            i += 1; // closing fence
            blocks.push(Block::Code {
                code: code_lines.join("\n"),
            });
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut para, &mut blocks);
            i += 1;
            continue;
        }

        // ATX heading.
        let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Heading(
                hashes as u8,
                parse_inline(trimmed[hashes..].trim()),
            ));
            i += 1;
            continue;
        }

        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }

        // Table: header row, separator row, body rows.
        if trimmed.starts_with('|') && i + 1 < lines.len() && is_table_separator(lines[i + 1]) {
            flush_para(&mut para, &mut blocks);
            let header = split_table_row(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() && lines[i].trim_start().starts_with('|') {
                rows.push(split_table_row(lines[i]));
                i += 1;
            }
            blocks.push(Block::Table { header, rows });
            continue;
        }

        // Blockquote (consecutive `>` lines become one quote).
        if trimmed.starts_with('>') {
            flush_para(&mut para, &mut blocks);
            let mut quote = Vec::new();
            while i < lines.len() && lines[i].trim_start().starts_with('>') {
                let q = lines[i].trim_start()[1..].trim();
                if !q.is_empty() {
                    quote.push(q);
                }
                i += 1;
            }
            blocks.push(Block::Quote(parse_inline(&quote.join(" "))));
            continue;
        }

        if let Some((marker, text)) = parse_list_marker(trimmed) {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::ListItem {
                indent: lead / 2,
                marker,
                spans: parse_inline(text),
            });
            i += 1;
            continue;
        }

        para.push(trimmed);
        i += 1;
    }
    flush_para(&mut para, &mut blocks);
    blocks
}

// ── Rendering ──────────────────────────────────────────────────────────────

/// What the user asked for while the page was drawn.
enum HelpAction {
    Navigate(HelpPage),
    Copied,
}

struct TextStyleSpec {
    size: f32,
    color: egui::Color32,
}

fn body_style(ui: &egui::Ui) -> TextStyleSpec {
    TextStyleSpec {
        size: egui::TextStyle::Body.resolve(ui.style()).size,
        color: ui.visuals().text_color(),
    }
}

fn append_span(ui: &egui::Ui, job: &mut LayoutJob, span: &Span, style: &TextStyleSpec) {
    let proportional = egui::FontId::proportional(style.size);
    let strong = ui.visuals().strong_text_color();
    let (text, format) = match span {
        Span::Text(t) => (
            t.as_str(),
            egui::TextFormat::simple(proportional, style.color),
        ),
        Span::Bold(t) => (t.as_str(), egui::TextFormat::simple(proportional, strong)),
        Span::Code(t) => (
            t.as_str(),
            egui::TextFormat {
                font_id: egui::FontId::monospace(style.size * 0.92),
                color: strong,
                background: ui.visuals().code_bg_color,
                ..Default::default()
            },
        ),
        Span::Link { text, .. } => (
            text.as_str(),
            egui::TextFormat::simple(proportional, ui.visuals().hyperlink_color),
        ),
    };
    job.append(text, 0.0, format);
}

/// Wrapped inline text. Runs of non-link spans share one `LayoutJob` label so
/// they wrap naturally; links are separate clickable widgets.
fn render_inline(
    ui: &mut egui::Ui,
    spans: &[Span],
    style: &TextStyleSpec,
    from_path: &str,
    action: &mut Option<HelpAction>,
) {
    // Top-aligned so labels and links of the same font share a baseline.
    let layout = egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true);
    let initial = egui::vec2(ui.available_width(), 0.0);
    ui.allocate_ui_with_layout(initial, layout, |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let mut job = LayoutJob::default();
        for span in spans {
            if let Span::Link { text, url } = span {
                if !job.is_empty() {
                    ui.add(egui::Label::new(std::mem::take(&mut job)).wrap());
                }
                let target = resolve_link(url, from_path);
                let rich = egui::RichText::new(text.as_str()).size(style.size);
                let hover = match &target {
                    LinkTarget::Page(p) => format!("Open the \"{}\" help page", page_label(*p)),
                    LinkTarget::External(u) => u.clone(),
                    LinkTarget::None => String::new(),
                };
                let resp = ui.link(rich).on_hover_text(hover);
                if resp.clicked() {
                    match target {
                        LinkTarget::Page(p) => *action = Some(HelpAction::Navigate(p)),
                        LinkTarget::External(u) => {
                            let _ = crate::external::open_url(None, &u);
                        }
                        LinkTarget::None => {}
                    }
                }
            } else {
                append_span(ui, &mut job, span, style);
            }
        }
        if !job.is_empty() {
            ui.add(egui::Label::new(job).wrap());
        }
    });
}

fn render_cell(ui: &mut egui::Ui, spans: &[Span], style: &TextStyleSpec) {
    let mut job = LayoutJob::default();
    for span in spans {
        append_span(ui, &mut job, span, style);
    }
    ui.add(egui::Label::new(job).wrap());
}

fn render_blocks(
    ui: &mut egui::Ui,
    blocks: &[Block],
    page_idx: usize,
    action: &mut Option<HelpAction>,
) {
    let from_path = DOCS[page_idx].path;
    let palette = theme::Palette::of(ui.ctx());
    let body = body_style(ui);

    for (bi, block) in blocks.iter().enumerate() {
        match block {
            Block::Heading(level, spans) => {
                let (size, gap) = match level {
                    1 => (28.0, 4.0),
                    2 => (22.0, 16.0),
                    _ => (18.5, 10.0),
                };
                ui.add_space(gap);
                let style = TextStyleSpec {
                    size,
                    color: ui.visuals().strong_text_color(),
                };
                if *level == 2 {
                    // Accent bar, like `theme::section_title`.
                    let r = ui
                        .horizontal_top(|ui| {
                            ui.add_space(12.0);
                            render_inline(ui, spans, &style, from_path, action);
                        })
                        .response
                        .rect;
                    ui.painter().rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(r.min.x, r.min.y + 3.0),
                            egui::pos2(r.min.x + 4.0, r.max.y - 3.0),
                        ),
                        2.0,
                        palette.accent,
                    );
                } else {
                    render_inline(ui, spans, &style, from_path, action);
                }
                if *level == 1 {
                    ui.add_space(2.0);
                    ui.separator();
                }
                ui.add_space(4.0);
            }
            Block::Paragraph(spans) => {
                render_inline(ui, spans, &body, from_path, action);
                ui.add_space(8.0);
            }
            Block::ListItem {
                indent,
                marker,
                spans,
            } => {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(8.0 + *indent as f32 * 22.0);
                    let marker_text = match marker {
                        ListMarker::Bullet => "•".to_string(),
                        ListMarker::Number(n) => format!("{n}."),
                    };
                    let marker_w = 24.0;
                    ui.allocate_ui_with_layout(
                        egui::vec2(marker_w, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(marker_w);
                            ui.label(
                                egui::RichText::new(marker_text)
                                    .size(body.size)
                                    .color(palette.accent)
                                    .strong(),
                            );
                        },
                    );
                    ui.vertical(|ui| render_inline(ui, spans, &body, from_path, action));
                });
                let next_is_item = matches!(blocks.get(bi + 1), Some(Block::ListItem { .. }));
                ui.add_space(if next_is_item { 3.0 } else { 10.0 });
            }
            Block::Code { code } => {
                egui::Frame::new()
                    .fill(palette.stripe)
                    .stroke(palette.border_stroke())
                    .corner_radius(theme::CORNER_RADIUS)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                                if ui
                                    .small_button("Copy")
                                    .on_hover_text("Copy to clipboard")
                                    .clicked()
                                {
                                    ui.ctx().copy_text(code.clone());
                                    *action = Some(HelpAction::Copied);
                                }
                                ui.with_layout(
                                    egui::Layout::left_to_right(egui::Align::Min),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(code.as_str())
                                                    .monospace()
                                                    .size(body.size * 0.92)
                                                    .color(palette.strong),
                                            )
                                            .wrap(),
                                        );
                                    },
                                );
                            });
                        });
                    });
                ui.add_space(10.0);
            }
            Block::Quote(spans) => {
                let resp = egui::Frame::new()
                    .fill(palette.stripe)
                    .corner_radius(theme::CORNER_RADIUS)
                    .inner_margin(egui::Margin {
                        left: 16,
                        right: 12,
                        top: 10,
                        bottom: 10,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        render_inline(ui, spans, &body, from_path, action);
                    })
                    .response;
                let r = resp.rect;
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(r.min, egui::pos2(r.min.x + 4.0, r.max.y)),
                    egui::CornerRadius {
                        nw: 4,
                        sw: 4,
                        ne: 0,
                        se: 0,
                    },
                    palette.accent,
                );
                ui.add_space(10.0);
            }
            Block::Table { header, rows } => {
                let cols = header.len().max(1);
                let spacing = egui::vec2(18.0, 8.0);
                let avail = ui.available_width() - 28.0;
                let max_col = ((avail - spacing.x * (cols as f32 - 1.0)) / cols as f32).max(120.0);
                let header_style = TextStyleSpec {
                    size: body.size,
                    color: ui.visuals().strong_text_color(),
                };
                egui::Frame::new()
                    .stroke(palette.border_stroke())
                    .corner_radius(theme::CORNER_RADIUS)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.visuals_mut().faint_bg_color = palette.stripe;
                        egui::Grid::new(("help_table", page_idx, bi))
                            .num_columns(cols)
                            .striped(true)
                            .spacing(spacing)
                            .min_col_width(60.0)
                            .max_col_width(max_col)
                            .show(ui, |ui| {
                                for cell in header {
                                    let bold: Vec<Span> = cell
                                        .iter()
                                        .map(|s| match s {
                                            Span::Text(t) => Span::Bold(t.clone()),
                                            other => other.clone(),
                                        })
                                        .collect();
                                    render_cell(ui, &bold, &header_style);
                                }
                                ui.end_row();
                                for row in rows {
                                    for c in 0..cols {
                                        match row.get(c) {
                                            Some(cell) => render_cell(ui, cell, &body),
                                            None => {
                                                ui.label("");
                                            }
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                ui.add_space(10.0);
            }
            Block::Rule => {
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);
            }
        }
    }
}

// ── Page chrome ────────────────────────────────────────────────────────────

pub fn render(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    egui::CentralPanel::default()
        .frame(egui::Frame::new())
        .show_inside(ui, |ui| {
            egui::SidePanel::left("help_tree")
                .exact_width(TREE_WIDTH)
                .resizable(false)
                .frame(
                    egui::Frame::new()
                        .fill(theme::panel_fill(ui.ctx()))
                        .inner_margin(egui::Margin::symmetric(12, 14)),
                )
                .show_inside(ui, |ui| render_nav(app, ui));

            let mut scroll = egui::ScrollArea::vertical()
                .id_salt(("help_scroll", app.help_page))
                .auto_shrink([false, false]);
            if std::mem::take(&mut app.help_scroll_top) {
                scroll = scroll.vertical_scroll_offset(0.0);
            }
            let mut action = None;
            scroll.show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin {
                        left: 20,
                        right: 24, // clear of the scroll bar
                        top: 12,
                        bottom: 24,
                    })
                    .show(ui, |ui| match doc_index(app.help_page) {
                        Some(idx) => {
                            theme::card(ui).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                render_blocks(ui, &parsed_docs()[idx], idx, &mut action);
                                render_doc_footer(ui, idx);
                            });
                        }
                        None => render_about(app, ui, state),
                    });
            });

            match action {
                Some(HelpAction::Navigate(page)) => select_page(app, page),
                Some(HelpAction::Copied) => app.ctx.show_snackbar("Copied to clipboard", 2),
                None => {}
            }
        });
}

fn select_page(app: &mut AppShell, page: HelpPage) {
    if app.help_page != page {
        app.help_page = page;
        app.help_scroll_top = true;
    }
}

fn render_nav(app: &mut AppShell, ui: &mut egui::Ui) {
    egui::ScrollArea::vertical()
        .id_salt("help_tree_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                for (gi, (group, pages)) in NAV_GROUPS.iter().enumerate() {
                    if gi > 0 {
                        ui.add_space(5.0);
                    }
                    ui.label(
                        egui::RichText::new(group.to_uppercase())
                            .size(12.5)
                            .strong()
                            .color(theme::Palette::of(ui.ctx()).muted),
                    );
                    ui.add_space(3.0);
                    for page in pages.iter() {
                        if theme::pill_tab_button(
                            ui,
                            page_label(*page),
                            app.help_page == *page,
                            NAV_PILL_HEIGHT,
                        )
                        .clicked()
                        {
                            select_page(app, *page);
                        }
                        ui.add_space(3.0);
                    }
                }
            });
        });
}

fn render_doc_footer(ui: &mut egui::Ui, idx: usize) {
    let doc = &DOCS[idx];
    ui.add_space(12.0);
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.weak(format!("Source: {}", doc.path));
        ui.weak("·");
        let url = format!("{REPO_URL}/blob/HEAD/{}", doc.path);
        if ui
            .link("View on GitHub")
            .on_hover_text(url.as_str())
            .clicked()
        {
            let _ = crate::external::open_url(None, &url);
        }
        // The raw files ship next to the program; the link only shows when
        // that folder is really there.
        if let Some(dir) = help_folder() {
            if ui.link("Open Help Folder").clicked() {
                let _ = crate::external::open_path(None, &dir);
            }
        }
    });
}

/// The docs folder next to the program, when there is one.
fn help_folder() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("docs");
    dir.is_dir().then_some(dir)
}

fn render_about(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let palette = theme::Palette::of(ui.ctx());

    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(egui::RichText::new("MLM2PRO-BT-APP").size(28.0).strong());
        ui.add_space(2.0);
        ui.label(
            "Connect your Rapsodo MLM2PRO to GSPro, Infinite Tees, Muni Golf, MaxBogey, \
             and other OpenConnect simulators on Windows, macOS, and Linux.",
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label("Version:");
            let version = updates::current_version_display();
            if updates::is_preview_build() {
                theme::pill(ui, &version, palette.accent);
                theme::pill(ui, "Preview Build", theme::BLUE_GREY);
            } else {
                theme::pill(ui, &format!("v{version}"), palette.accent);
            }
        });
    });

    ui.add_space(12.0);
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_title(ui, "Welcome Guide");
        ui.add_space(6.0);
        ui.label("A short tour of what is new in 2.0, with shortcuts to the settings.");
        ui.add_space(6.0);
        if ui.button("Show Welcome Guide").clicked() {
            crate::ui::onboarding::open(app, ui.ctx());
        }
    });

    ui.add_space(12.0);
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_title(ui, "Updates");
        ui.add_space(6.0);
        render_updates(app, ui, state);
    });

    ui.add_space(12.0);
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_title(ui, "Links & Support");
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if let Some(tex) = &app.kofi_texture {
                let img_btn = egui::ImageButton::new(egui::load::SizedTexture::new(
                    tex.id(),
                    tex.size_vec2(),
                ));
                if ui.add(img_btn).on_hover_text("Support on Ko-fi").clicked() {
                    let _ = crate::external::open_url(Some(&app.ctx.logger), KOFI_URL);
                }
            } else if ui.button("Support on Ko-fi").clicked() {
                let _ = crate::external::open_url(Some(&app.ctx.logger), KOFI_URL);
            }
            if ui
                .add_sized(
                    egui::vec2(223.0, theme::TOOLBAR_HEIGHT),
                    egui::Button::new("Open GitHub Repository"),
                )
                .clicked()
            {
                let _ = crate::external::open_url(Some(&app.ctx.logger), REPO_URL);
            }
            if ui
                .add_sized(
                    egui::vec2(160.0, theme::TOOLBAR_HEIGHT),
                    egui::Button::new("Report an Issue"),
                )
                .clicked()
            {
                let _ = crate::external::open_url(Some(&app.ctx.logger), ISSUES_URL);
            }
        });
        ui.add_space(6.0);
        ui.small(
            "Found a bug? Open an issue on GitHub and attach appLog.log (see Troubleshooting).",
        );
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.weak(egui::RichText::new("App icon by").small());
            if ui
                .link(egui::RichText::new("Icons8").small())
                .clicked()
            {
                let _ = crate::external::open_url(Some(&app.ctx.logger), ICONS8_URL);
            }
        });
    });

    ui.add_space(12.0);
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_title(ui, "Thank You");
        ui.add_space(6.0);
        ui.label(
            "Thanks to the projects that came before this one for inspiration, code, and \
             design ideas:",
        );
        for (name, url) in [
            (
                "cam-putting-py by alleexx",
                "https://github.com/alleexx/cam-putting-py",
            ),
            (
                "gsp-r10-adapter by mholow",
                "https://github.com/mholow/gsp-r10-adapter",
            ),
            (
                "MLM2PRO-GSPro-Connector by springbok",
                "https://github.com/springbok/MLM2PRO-GSPro-Connector",
            ),
        ] {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.label("•");
                ui.hyperlink_to(name, url);
            });
        }
    });
}

/// Content of the Updates card.
fn render_updates(app: &AppShell, ui: &mut egui::Ui, state: &UiState) {
    let install_state = &state.update_install_state;
    let busy = install_state.is_busy();

    match &state.available_update {
        Some(update) => {
            ui.horizontal_wrapped(|ui| {
                theme::pill(ui, "Update Available", theme::error(ui.ctx()));
                ui.label(format!("{} has been released.", update.tag_name));
                if update.is_prerelease {
                    theme::pill(ui, "Preview Build", theme::BLUE_GREY);
                }
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let download = if update.can_self_update() {
                    let install = theme::accent_button(ui.ctx(), "Install Update & Restart");
                    if ui.add_enabled(!busy, install).clicked() {
                        app.ctx.send(BackendCommand::InstallUpdate);
                    }
                    // The way out if this app cannot replace itself.
                    matches!(install_state, UpdateInstallState::Error(_))
                        && ui.button("Download Manually").clicked()
                } else {
                    let download = theme::accent_button(ui.ctx(), "Download the New Version");
                    ui.add(download)
                        .on_hover_text(update.html_url.as_str())
                        .clicked()
                };
                if download {
                    let _ = crate::external::open_url(Some(&app.ctx.logger), &update.html_url);
                }
            });
        }
        None if *install_state == UpdateInstallState::Idle
            && state.update_outcome == Some(UpdateOutcome::NoReleaseOnChannel) => {
            // The channel is empty, which is not "up to date": the app says
            // what the channel holds.
            ui.horizontal_wrapped(|ui| {
                theme::pill(ui, "Stable Channel", theme::BLUE_GREY);
                ui.label("No stable release yet.");
            });
        }
        None if *install_state == UpdateInstallState::Idle => {
            ui.horizontal_wrapped(|ui| {
                theme::pill(ui, "Up to Date", theme::good(ui.ctx()));
                ui.label("No newer version was found.");
            });
        }
        None => {}
    }

    match install_state {
        UpdateInstallState::Idle => {}
        UpdateInstallState::Error(reason) => {
            ui.add_space(6.0);
            let color = theme::Palette::of(ui.ctx()).strong;
            ui.label(egui::RichText::new(reason).color(color));
        }
        UpdateInstallState::Downloading {
            downloaded,
            total: Some(total @ 1..),
        } => {
            ui.add_space(6.0);
            ui.add(egui::ProgressBar::new(
                *downloaded as f32 / *total as f32,
            ));
            ui.label(update_progress_label(install_state));
        }
        _ => {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(update_progress_label(install_state));
            });
        }
    }

    ui.add_space(6.0);
    ui.small(
        "The app checks GitHub for new releases each time it starts. When one is found, \
         an Update Available button also appears in the top bar.",
    );
    ui.add_space(6.0);
    // The channel dropdown: the pick, or the build's own channel while there
    // is none. A pick is stored and the check runs again at once; the file
    // never carries a default.
    let effective = state.settings.application_settings.effective_update_channel();
    let mut picked = None;
    ui.add_enabled_ui(!busy, |ui| {
        ui.horizontal(|ui| {
            ui.label("Update channel");
            ui.add_space(6.0);
            egui::ComboBox::from_id_salt("update_channel")
                .selected_text(effective.name())
                .show_ui(ui, |ui| {
                    for channel in UpdateChannel::ALL {
                        if ui
                            .selectable_label(effective == channel, channel.name())
                            .clicked()
                            && channel != effective
                        {
                            picked = Some(channel);
                        }
                    }
                });
        });
    });
    if let Some(channel) = picked {
        app.ctx
            .update_settings(|s| s.application_settings.update_channel = Some(channel));
        app.ctx.send(BackendCommand::CheckForUpdates);
    }
    ui.small(match effective {
        UpdateChannel::Preview => "Previews are for testing new features and may have bugs.",
        UpdateChannel::Stable => "Only full releases are offered; previews are never offered.",
    });
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        let check = egui::Button::new("Check for Updates");
        if ui.add_enabled(!busy, check).clicked() {
            app.ctx.send(BackendCommand::CheckForUpdates);
        }
        if ui.button("Open Releases Page").clicked() {
            let _ = crate::external::open_url(Some(&app.ctx.logger), RELEASES_URL);
        }
    });
}

#[cfg(test)]
mod tests {
    /// The release archives carry every help file the in-app Help shows,
    /// and nothing of the internal test plan.
    #[test]
    fn the_release_archives_carry_every_help_file() {
        let yml = include_str!("../../.github/workflows/release.yml");
        for doc in DOCS {
            assert!(yml.contains(doc.path), "{} is not packaged", doc.path);
        }
        assert!(!yml.contains("TEST_PLAN"), "the test plan is not shipped");
    }

    /// Relative links between the README and the docs resolve, so the
    /// package reads the same as the repository.
    #[test]
    fn relative_help_links_resolve() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for doc in DOCS {
            let file = root.join(doc.path);
            let text =
                std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", doc.path));
            for link in text.split("](").skip(1).map(|t| t.split(')').next().unwrap_or("")) {
                let link = link.trim();
                if link.is_empty()
                    || link.starts_with("http://")
                    || link.starts_with("https://")
                    || link.starts_with('#')
                {
                    continue;
                }
                let link = link.split('#').next().unwrap_or(link);
                if link.is_empty() {
                    continue;
                }
                let target = if let Some(rest) = link.strip_prefix("../") {
                    // From docs/ up to the repository root.
                    root.join(rest)
                } else {
                    file.parent().unwrap().join(link)
                };
                assert!(target.exists(), "{} links to missing {link}", doc.path);
            }
        }
    }

    use super::*;

    #[test]
    fn every_help_page_is_reachable_from_the_sidebar() {
        let nav: Vec<HelpPage> = NAV_GROUPS
            .iter()
            .flat_map(|(_, p)| p.iter().copied())
            .collect();
        for doc in &DOCS {
            assert!(nav.contains(&doc.page), "{} missing from sidebar", doc.path);
        }
        assert!(nav.contains(&HelpPage::About));
        assert_eq!(nav.len(), DOCS.len() + 1, "duplicate sidebar entry");
    }

    #[test]
    fn every_doc_parses_with_a_title() {
        for (doc, blocks) in DOCS.iter().zip(parsed_docs()) {
            assert!(
                matches!(blocks.first(), Some(Block::Heading(1, _))),
                "{} must start with an H1",
                doc.path
            );
        }
    }

    /// Relative links between docs must resolve to an in-app page, so the
    /// Help sidebar and the repository docs never drift apart.
    #[test]
    fn every_relative_doc_link_resolves_to_a_help_page() {
        fn links(spans: &[Span], out: &mut Vec<String>) {
            for s in spans {
                if let Span::Link { url, .. } = s {
                    out.push(url.clone());
                }
            }
        }
        for (doc, blocks) in DOCS.iter().zip(parsed_docs()) {
            let mut urls = Vec::new();
            for b in blocks {
                match b {
                    Block::Heading(_, s)
                    | Block::Paragraph(s)
                    | Block::Quote(s)
                    | Block::ListItem { spans: s, .. } => links(s, &mut urls),
                    Block::Table { header, rows } => {
                        for c in header.iter().chain(rows.iter().flatten()) {
                            links(c, &mut urls);
                        }
                    }
                    Block::Code { .. } | Block::Rule => {}
                }
            }
            for url in urls {
                if url.starts_with("http") {
                    continue;
                }
                assert!(
                    matches!(resolve_link(&url, doc.path), LinkTarget::Page(_)),
                    "{}: link {url} does not resolve to a help page",
                    doc.path
                );
            }
        }
    }

    #[test]
    fn resolves_relative_and_external_links() {
        assert_eq!(
            resolve_link("docs/install-macos.md", "README.md"),
            LinkTarget::Page(HelpPage::InstallMacos)
        );
        assert_eq!(
            resolve_link("troubleshooting.md#putting", "docs/putting-setup.md"),
            LinkTarget::Page(HelpPage::Troubleshooting)
        );
        assert_eq!(
            resolve_link("../README.md", "docs/api-relay.md"),
            LinkTarget::Page(HelpPage::Overview)
        );
        assert_eq!(
            resolve_link("https://brew.sh", "docs/install-macos.md"),
            LinkTarget::External("https://brew.sh".into())
        );
        assert_eq!(resolve_link("#top", "README.md"), LinkTarget::None);
        assert_eq!(
            resolve_link("TEST_PLAN.md", "docs/x.md"),
            LinkTarget::External(format!("{REPO_URL}/blob/HEAD/docs/TEST_PLAN.md"))
        );
    }

    #[test]
    fn parses_inline_bold_code_links_and_images() {
        assert_eq!(
            parse_inline("Click **Save** then run `ls` ([docs](a.md))."),
            vec![
                Span::Text("Click ".into()),
                Span::Bold("Save".into()),
                Span::Text(" then run ".into()),
                Span::Code("ls".into()),
                Span::Text(" (".into()),
                Span::Link {
                    text: "docs".into(),
                    url: "a.md".into()
                },
                Span::Text(").".into()),
            ]
        );
        assert_eq!(
            parse_inline("[![Ko-fi](https://x/img.svg)](https://ko-fi.com/x)"),
            vec![Span::Link {
                text: "Ko-fi".into(),
                url: "https://ko-fi.com/x".into()
            }]
        );
        // Unterminated markers stay literal.
        assert_eq!(parse_inline("a ** b"), vec![Span::Text("a ** b".into())]);
    }

    #[test]
    fn parses_block_structure() {
        let md = "# Title\n\nPara one\ncontinues.\n\n## Sub\n\n- a\n   - nested\n2. two\n\n\
                  > tip\n> more\n\n```bash\n  echo hi\n```\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n---\n";
        let blocks = parse_markdown(md);
        assert!(matches!(&blocks[0], Block::Heading(1, _)));
        assert_eq!(
            blocks[1],
            Block::Paragraph(vec![Span::Text("Para one continues.".into())])
        );
        assert!(matches!(&blocks[2], Block::Heading(2, _)));
        assert!(matches!(
            &blocks[3],
            Block::ListItem {
                indent: 0,
                marker: ListMarker::Bullet,
                ..
            }
        ));
        assert!(matches!(&blocks[4], Block::ListItem { indent: 1, .. }));
        assert!(matches!(
            &blocks[5],
            Block::ListItem { marker: ListMarker::Number(n), .. } if n == "2"
        ));
        assert_eq!(blocks[6], Block::Quote(vec![Span::Text("tip more".into())]));
        assert_eq!(
            blocks[7],
            Block::Code {
                code: "  echo hi".into()
            }
        );
        match &blocks[8] {
            Block::Table { header, rows } => {
                assert_eq!(header.len(), 2);
                assert_eq!(rows.len(), 1);
            }
            other => panic!("expected table, got {other:?}"),
        }
        assert_eq!(blocks[9], Block::Rule);
        assert_eq!(blocks.len(), 10);
    }
}
