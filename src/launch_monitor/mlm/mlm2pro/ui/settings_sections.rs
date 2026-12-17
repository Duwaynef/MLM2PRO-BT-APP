//! The MLM2PRO's part of the Settings page. Functions that edit the draft
//! return whether they changed it.

use super::alignment_window::set_alignment_gate;
use super::usb_bridge_prompt;
use super::Mlm2ProPanel;
use crate::launch_monitor::mlm2pro::settings::Mlm2ProSettings;
use crate::launch_monitor::mlm2pro::{ConnectionMode, Mlm2ProView, WifiMode};
use crate::launch_monitor::{ConnectionSlot, MonitorCommand, MonitorUiContext, WifiJoinInput};
use crate::settings::VideoSettings;
use crate::ui::form::{read_only_field, two_columns};
use crate::ui::theme;
use chrono::{DateTime, Local};
use eframe::egui;

pub(super) fn connection_mode(ui: &mut egui::Ui, draft: &mut Mlm2ProSettings) -> bool {
    let mut dirty = false;
    ui.horizontal(|ui| {
        ui.label("Connection Mode:");
        egui::ComboBox::from_id_salt("lm_connection_mode")
            .selected_text(draft.connection_mode.label())
            .show_ui(ui, |ui| {
                for candidate in ConnectionMode::ALL {
                    if ui
                        .selectable_value(&mut draft.connection_mode, candidate, candidate.label())
                        .changed()
                    {
                        dirty = true;
                    }
                }
            });
    });
    ui.label(
        egui::RichText::new(draft.connection_mode.hint())
            .weak()
            .size(13.0),
    );
    dirty
}

pub(super) fn connection_options(
    slot: ConnectionSlot,
    ui: &mut egui::Ui,
    draft: &mut Mlm2ProSettings,
) -> bool {
    match slot {
        ConnectionSlot::AfterAutoConnect => ui
            .checkbox(&mut draft.auto_wake, "Wake Launch Monitor Automatically")
            .changed(),
        ConnectionSlot::BeforeReconnectWait => {
            ui.label("Device Name:");
            ui.add_enabled(
                false,
                theme::text_input(&mut draft.bluetooth_device_name).desired_width(f32::INFINITY),
            );
            false
        }
    }
}

/// Sensor keep-alive while aligning.
pub(super) fn level_sensor_option(ui: &mut egui::Ui, video: &mut VideoSettings) -> bool {
    ui.checkbox(
        &mut video.auto_resume_tilt_stream,
        "Keep Alignment Level Sensor Active",
    )
    .on_hover_text(
        "Automatically refreshes the MLM2PRO if the tilt/level readout pauses \
         while you are aligning.",
    )
    .changed()
}

/// Which network the MLM2PRO joins: the user's router, or its own hotspot.
fn wifi_mode_selector(ui: &mut egui::Ui, mode: &mut WifiMode) -> bool {
    let mut dirty = false;
    ui.horizontal(|ui| {
        ui.label("Wi-Fi Mode:");
        egui::ComboBox::from_id_salt("mlm2pro_wifi_mode")
            .selected_text(mode.label())
            .show_ui(ui, |ui| {
                for candidate in WifiMode::ALL {
                    if ui.selectable_value(mode, candidate, candidate.label()).changed() {
                        dirty = true;
                    }
                }
            });
    });
    ui.label(egui::RichText::new(mode.hint()).weak().size(13.0));
    dirty
}

/// A value the user has to type into another program (the OS Wi-Fi joiner,
/// here): a wrapping monospace line with a Copy button, so a long hotspot name
/// or password is never cut off.
pub(super) fn copyable_field(ui: &mut egui::Ui, label: &str, value: &str) {
    let palette = theme::Palette::of(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(format!("{label}:"));
        if ui
            .button("Copy")
            .on_hover_text("Copy to clipboard")
            .clicked()
        {
            ui.ctx().copy_text(value.to_string());
        }
    });
    ui.add(
        egui::Label::new(
            egui::RichText::new(value)
                .monospace()
                .size(14.0)
                .color(palette.strong),
        )
        .wrap(),
    );
    ui.add_space(2.0);
}

impl Mlm2ProPanel {
    pub(super) fn wifi_setup(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        settings: &mut Mlm2ProSettings,
    ) -> bool {
        // USB mode has no Wi-Fi join data: the link is the cable itself.
        if settings.connection_mode == ConnectionMode::Usb {
            return self.usb_status(ui, cx);
        }
        let device = cx.state.mlm2pro();
        let draft = &mut settings.native_wifi;
        let mut dirty = wifi_mode_selector(ui, &mut draft.wifi_mode);
        // Direct Connect replaces the home-Wi-Fi flow: the unit runs its own
        // hotspot, so the saved join data is neither needed nor sent.
        let direct_ap = draft.wifi_mode == WifiMode::DirectAp;

        two_columns(ui, |left, right| {
            if direct_ap {
                self.direct_ap_hotspot(left, cx);
            }

            // Left column: Wi-Fi join data & scan/provision actions
            {
                let nw = &mut *draft;
                // In Direct Connect the unit runs its own hotspot, so the saved
                // join data is neither needed nor sent: shown greyed.
                left.label("Wi-Fi Network Name:");
                if left
                    .add_enabled(
                        !direct_ap,
                        theme::text_input(&mut nw.wifi_ssid).desired_width(f32::INFINITY),
                    )
                    .changed()
                {
                    dirty = true;
                }
                left.label("Wi-Fi Password:");
                left.horizontal(|ui| {
                    let avail = (ui.available_width() - 90.0).max(80.0);
                    if ui
                        .add_enabled(
                            !direct_ap,
                            theme::text_input(&mut nw.wifi_phrase)
                                .password(!self.show_wifi_phrase)
                                .desired_width(avail),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    ui.checkbox(&mut self.show_wifi_phrase, "Show");
                });
                if direct_ap {
                    left.label(
                        egui::RichText::new(
                            "Not needed for Direct Connect — the MLM2PRO runs its \
                             own hotspot, so these are never sent.",
                        )
                        .weak()
                        .size(13.0),
                    );
                }
            }

            if !direct_ap {
                left.add_space(4.0);
                left.horizontal_wrapped(|ui| {
                    if !cx.state.monitor_capabilities.wifi_provisioning {
                        return;
                    }
                    let scan_label = if device.wifi_scanning {
                        "Scanning..."
                    } else {
                        "Scan Networks"
                    };
                    if ui
                        .add_enabled(!device.wifi_scanning, egui::Button::new(scan_label))
                        .clicked()
                    {
                        cx.ctx.send(MonitorCommand::ScanWifiNetworks);
                    }

                    if ui
                        .button("Send Wi-Fi to MLM2PRO")
                        .on_hover_text(
                            "Send your Wi-Fi network name and password to the MLM2PRO over Bluetooth",
                        )
                        .clicked()
                    {
                        let ssid = draft.wifi_ssid.clone();
                        let phrase = draft.wifi_phrase.clone();
                        cx.ctx.update_settings(|s| {
                            let nw = &mut s.monitors.mlm2pro.native_wifi;
                            nw.wifi_ssid = ssid.clone();
                            nw.wifi_phrase = phrase.clone();
                        });
                        cx.ctx.send(MonitorCommand::ProvisionWifi(WifiJoinInput {
                            ssid,
                            phrase,
                        }));
                    }
                });

                if !device.wifi_scan_results.is_empty() {
                    left.add_space(4.0);
                    left.horizontal(|ui| {
                        ui.label("Nearby Networks:");
                        let current_ssid = draft.wifi_ssid.clone();
                        egui::ComboBox::from_id_salt("native_wifi_scan_combo")
                            .selected_text(if current_ssid.is_empty() {
                                "Select network..."
                            } else {
                                &current_ssid
                            })
                            .show_ui(ui, |ui| {
                                for (ssid, rssi) in &device.wifi_scan_results {
                                    let label = format!("{ssid} ({rssi} dBm)");
                                    if ui
                                        .selectable_label(draft.wifi_ssid == *ssid, label)
                                        .clicked()
                                    {
                                        draft.wifi_ssid = ssid.clone();
                                        dirty = true;
                                    }
                                }
                            });
                    });
                }
            }

            // Right column: AlgoMode, flags, and live telemetry
            let nw = &mut *draft;
            right.horizontal(|ui| {
                ui.label("Tracking Mode:");
                let mode_label = match nw.algo_mode {
                    0 => "Indoor",
                    1 => "Outdoor",
                    2 => "Practice",
                    3 => "Range",
                    _ => "Custom",
                };
                egui::ComboBox::from_id_salt("native_algo_mode")
                    .selected_text(mode_label)
                    .show_ui(ui, |ui| {
                        for (val, name) in
                            [(0, "Indoor"), (1, "Outdoor"), (2, "Practice"), (3, "Range")]
                        {
                            if ui.selectable_value(&mut nw.algo_mode, val, name).changed() {
                                dirty = true;
                            }
                        }
                    });
            });

            dirty |= right
                .add_enabled(
                    !direct_ap,
                    egui::Checkbox::new(
                        &mut nw.auto_provision_wifi,
                        "Automatically Send Wi-Fi Settings on Connect",
                    ),
                )
                .changed();

            right.add_space(4.0);
            let fw_disp = if device.native_fw_version.is_empty() {
                "--"
            } else {
                &device.native_fw_version
            };
            let ip_disp = if device.native_wifi_ip.is_empty() {
                "--"
            } else {
                &device.native_wifi_ip
            };
            right.small(format!("Firmware: {fw_disp} | IP Address: {ip_disp}"));
            right.horizontal(|ui| {
                if device.native_rhost_connected {
                    theme::pill(ui, "Wi-Fi Connected", theme::OK);
                } else {
                    theme::pill(ui, "Wi-Fi Disconnected", theme::MUTED);
                }
            });
        });
        dirty
    }

    /// USB mode: no join data to edit — the link is the cable itself. Shows
    /// the same telemetry the Wi-Fi section shows, over the USB link.
    fn usb_status(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) -> bool {
        let device = cx.state.mlm2pro();
        ui.label(
            egui::RichText::new(
                "Plug the MLM2PRO into this computer with a data-capable USB-C cable \
                 (the one that came with it, or any charge-and-sync cable). The app \
                 talks to the unit over its USB network link; no Wi-Fi or Bluetooth \
                 setup is needed.",
            )
            .weak()
            .size(13.0),
        );
        ui.add_space(4.0);
        let fw_disp = if device.native_fw_version.is_empty() {
            "--"
        } else {
            &device.native_fw_version
        };
        let ip_disp = if device.native_wifi_ip.is_empty() {
            "--"
        } else {
            &device.native_wifi_ip
        };
        ui.small(format!("Firmware: {fw_disp} | USB Link Address: {ip_disp}"));
        ui.horizontal(|ui| {
            if device.native_rhost_connected {
                theme::pill(ui, "USB Connected", theme::OK);
            } else {
                theme::pill(ui, "USB Disconnected", theme::MUTED);
            }
        });
        // macOS has no RNDIS driver: the link needs a bridge program, and the
        // user picks which one. Every other OS gets the link from the kernel.
        if usb_bridge_prompt::bridge_needed() {
            ui.add_space(4.0);
            if ui
                .button("USB Bridge Setup...")
                .on_hover_text(
                    "Choose how this computer provides the MLM2PRO's USB network link",
                )
                .clicked()
            {
                self.usb_bridge_prompt.get_or_insert_default();
                crate::ui::theme::focus_window(ui.ctx(), usb_bridge_prompt::viewport_id());
            }
        }
        false
    }

    /// The MLM2PRO's own hotspot in Direct Connect mode: what this computer has
    /// to join, and the name and password to type in when it could not do so by
    /// itself. The password is read from the unit over Bluetooth and is never
    /// written to `Settings.json`.
    fn direct_ap_hotspot(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        let state = cx.state.mlm2pro();
        ui.label(egui::RichText::new("MLM2PRO Hotspot").strong());

        // Also without a name: it says why there is none.
        if !state.direct_ap_status.is_empty() {
            ui.small(&state.direct_ap_status);
        }
        let Some(ssid) = (!state.direct_ap_ssid.is_empty()).then_some(state.direct_ap_ssid.as_str())
        else {
            // Not read yet: the app asks the unit for it while connecting.
            ui.label(
                egui::RichText::new(
                    "Set Wi-Fi Mode to Direct Connect, then connect: the app reads \
                     the hotspot name and password from the MLM2PRO and joins it \
                     for you.",
                )
                .weak()
                .size(13.0),
            );
            return;
        };

        ui.label(
            egui::RichText::new(
                "Join this network on this computer. The app does it by itself; \
                 these values are for joining by hand.",
            )
            .weak()
            .size(13.0),
        );
        ui.add_space(2.0);
        copyable_field(ui, "Hotspot Name", ssid);
        copyable_field(ui, "Hotspot Password", &state.direct_ap_phrase);
    }

    pub(super) fn third_party_handshake(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        // WebApi (read-only telemetry from backend)
        let web = &cx.state.settings.monitors.mlm2pro.web_api;
        let formatted_date = if web.web_api_expire_date > 0 {
            DateTime::from_timestamp(web.web_api_expire_date, 0)
                .map(|dt| {
                    dt.with_timezone(&Local)
                        .format("%Y-%m-%d %I:%M:%S %p")
                        .to_string()
                })
                .unwrap_or_else(|| "Invalid timestamp".to_string())
        } else {
            "Not set".to_string()
        };

        two_columns(ui, |left, right| {
            left.label("Authorization Expires:");
            left.label(egui::RichText::new(formatted_date).strong());
            left.small(web.web_api_expire_date.to_string());

            let toggle_label = if self.show_web_api_details {
                "Hide Connection Details"
            } else {
                "Show Connection Details"
            };
            right.horizontal(|ui| {
                if ui.button(toggle_label).clicked() {
                    self.show_web_api_details = !self.show_web_api_details;
                }
            });
            right.small("Read-only; updated automatically on connect.");
        });

        if self.show_web_api_details {
            ui.add_space(6.0);
            let mut url = web.web_api_url.clone();
            let mut code = web.web_api_code.clone();
            let mut user_id = web.web_api_user_id.to_string();
            let mut device_id = web.web_api_device_id.to_string();

            two_columns(ui, |left, right| {
                read_only_field(left, "Server URL", &mut url);
                read_only_field(left, "Auth Token", &mut code);
                read_only_field(right, "User ID", &mut user_id);
                read_only_field(right, "Device ID", &mut device_id);
            });
        }
    }

    /// The pre-session alignment gate, which applies immediately.
    pub(super) fn alignment_settings(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        ui.label(
            egui::RichText::new(
                "Alignment setup and shot video replays (available in Wi-Fi or USB \
                 mode; requires FFmpeg).",
            )
            .weak(),
        );
        ui.add_space(6.0);

        let mut gate = cx.state.settings.video.alignment_gate_enabled;
        if ui
            .checkbox(&mut gate, "Require Alignment Before Session")
            .on_hover_text(
                "Same setting as \"Require alignment before session\" in the Alignment window. \
                 Takes effect immediately.",
            )
            .changed()
            && set_alignment_gate(cx.ctx, &mut self.alignment, cx.state, gate)
        {
            self.close_alignment(cx.ctx, false);
        }
        ui.label(
            egui::RichText::new(
                "When checked, the Alignment window opens before your session so you can \
                 line up the MLM2PRO, and hitting stays paused until you click Start \
                 Session. When unchecked, alignment is skipped. Either way the launch \
                 monitor connects disarmed and is armed by your ARM or the simulator.",
            )
            .size(14.0),
        );
        ui.add_space(6.0);
    }
}
