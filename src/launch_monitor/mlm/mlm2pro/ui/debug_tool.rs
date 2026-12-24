//! "Advanced Debug" window: scramble and unscramble captured 3rd-party BLE packets.

use crate::launch_monitor::mlm2pro::packets::{
    bytes_to_upper_hex, extract_seed_from_handshake_request, hex_to_bytes_lenient, scramble_slice,
    unscramble_slice,
};
use crate::launch_monitor::MonitorUiContext;
use crate::ui::theme;
use eframe::egui;

#[derive(Default)]
pub struct DebugTool {
    pub open: bool,
    key_hex: String,
    get_key: bool,
    input: String,
    output: String,
}

pub fn render(tool: &mut DebugTool, cx: &MonitorUiContext<'_>, egui_ctx: &egui::Context) {
    let scale_percent = cx
        .state
        .settings
        .application_settings
        .clamped_ui_scale_percent();
    let still_open = theme::show_secondary_window(
        egui_ctx,
        egui::ViewportId::from_hash_of("advanced_debug_window"),
        "Advanced Debug",
        [760.0, 560.0],
        [480.0, 340.0],
        scale_percent,
        |_vp_ctx, ui| {
            render_inner(tool, cx, ui);
        },
    );
    if !still_open {
        tool.open = false;
    }
}

fn render_inner(tool: &mut DebugTool, cx: &MonitorUiContext<'_>, ui: &mut egui::Ui) {
    ui.label("Output");
    egui::ScrollArea::vertical()
        .id_salt("adv_debug_output_scroll")
        .max_height((ui.available_height() - 230.0).max(80.0))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut tool.output)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY)
                    .interactive(true),
            );
        });

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label("Key:");
        ui.add(
            egui::TextEdit::singleline(&mut tool.key_hex)
                .desired_width((ui.available_width() - 110.0).max(120.0)),
        );
        ui.checkbox(&mut tool.get_key, "Get Key");
    });

    ui.add_space(6.0);
    ui.label("Input (hex lines for Unscramble, text lines for Scramble):");
    ui.horizontal_top(|ui| {
        ui.add(
            egui::TextEdit::multiline(&mut tool.input)
                .font(egui::TextStyle::Monospace)
                .desired_width((ui.available_width() - 110.0).max(120.0))
                .desired_rows(6),
        );

        ui.vertical(|ui| {
            if ui
                .add_sized(egui::vec2(96.0, 36.0), egui::Button::new("Unscramble"))
                .clicked()
            {
                if tool.get_key {
                    if !tool.key_hex.trim().is_empty() {
                        match hex_to_bytes_lenient(&tool.key_hex)
                            .ok()
                            .and_then(|b| extract_seed_from_handshake_request(&b))
                        {
                            Some(k) => {
                                tool.output
                                    .push_str(&format!("Key: {}\n", bytes_to_upper_hex(&k)));
                            }
                            None => {
                                tool.output.push_str("Invalid handshake request hex\n");
                            }
                        }
                    }
                } else {
                    match hex_to_bytes_lenient(&tool.key_hex) {
                        Ok(key_bytes) => {
                            for line in tool.input.lines() {
                                if line.trim().is_empty() {
                                    continue;
                                }
                                match hex_to_bytes_lenient(line)
                                    .and_then(|scrambled| unscramble_slice(&scrambled, &key_bytes))
                                {
                                    Ok(plain) => {
                                        let hex_out = bytes_to_upper_hex(&plain);
                                        cx.ctx
                                            .logger
                                            .debug(format!("Unscrambled Bytes: {hex_out}"));
                                        tool.output.push_str(&hex_out);
                                        tool.output.push('\n');
                                        tool.output.push_str(&String::from_utf8_lossy(&plain));
                                        tool.output.push('\n');
                                    }
                                    Err(e) => {
                                        cx.ctx.logger.warn(format!("An error occurred: {e}"));
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            cx.ctx.logger.warn(format!("Invalid key hex: {e}"));
                        }
                    }
                }
            }

            ui.add_space(6.0);

            if ui
                .add_sized(egui::vec2(96.0, 36.0), egui::Button::new("Scramble"))
                .clicked()
            {
                match hex_to_bytes_lenient(&tool.key_hex) {
                    Ok(key_bytes) => {
                        for line in tool.input.lines() {
                            match scramble_slice(line.as_bytes(), &key_bytes) {
                                Ok(scrambled) => {
                                    let hex_out = bytes_to_upper_hex(&scrambled);
                                    cx.ctx.logger.debug(format!("Scrambled Bytes: {hex_out}"));
                                    tool.output.push_str(&hex_out);
                                    tool.output.push('\n');
                                }
                                Err(e) => {
                                    cx.ctx.logger.warn(format!("An error occurred: {e}"));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        cx.ctx.logger.warn(format!("Invalid key hex: {e}"));
                    }
                }
            }
        });
    });
}
