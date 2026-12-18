use crate::ui::{theme, AppShell};
use eframe::egui;

pub fn render_debug_console(app: &mut AppShell, egui_ctx: &egui::Context, scale_percent: u32) {
    let still_open = theme::show_secondary_window(
        egui_ctx,
        egui::ViewportId::from_hash_of("debug_console_window"),
        "Debug Console",
        [700.0, 480.0],
        [420.0, 260.0],
        scale_percent,
        |_vp_ctx, ui| {
            render_debug_console_inner(app, ui);
        },
    );
    if !still_open {
        app.show_debug_console = false;
    }
}

fn render_debug_console_inner(app: &mut AppShell, ui: &mut egui::Ui) {
    let rev = app.ctx.logger.revision();
    if rev != app.debug_log_rev {
        app.debug_log_cache = app.ctx.logger.snapshot_arc();
        app.debug_log_rev = rev;
    }

    egui::TopBottomPanel::top("debug_toolbar").show_inside(ui, |ui| {
        ui.horizontal(|ui| {
            ui.checkbox(&mut app.debug_auto_scroll, "Auto-scroll");
            if ui.button("Copy All").clicked() {
                ui.ctx().copy_text((*app.debug_log_cache).clone());
            }
            if ui.button("Clear").clicked() {
                app.ctx.logger.clear();
                app.debug_log_cache = app.ctx.logger.snapshot_arc();
                app.debug_log_rev = app.ctx.logger.revision();
            }
            if ui.button("Advanced Debug").clicked() {
                if let Some(open) = app.monitor_panel.debug_tool_open() {
                    *open = true;
                }
            }
        });
    });

    egui::ScrollArea::vertical()
        .id_salt("debug_console_log_scroll")
        .auto_shrink([false, false])
        .stick_to_bottom(app.debug_auto_scroll)
        .show(ui, |ui| {
            let mut log_view = app.debug_log_cache.as_str();
            ui.add(
                egui::TextEdit::multiline(&mut log_view)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY),
            );
        });
}
