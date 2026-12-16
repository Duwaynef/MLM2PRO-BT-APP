//! The MLM2PRO's part of the Settings page. Functions that edit the draft
//! return whether they changed it.

use super::alignment_window::set_alignment_gate;
use super::Mlm2ProPanel;
use crate::launch_monitor::mlm2pro::settings::{Mlm2ProSettings, NativeWifiSettings};
use crate::launch_monitor::mlm2pro::{ConnectionMode, Mlm2ProView};
use crate::launch_monitor::{ConnectionSlot, MonitorCommand, MonitorUiContext, WifiCredentials};
use crate::settings::VideoSettings;
use crate::ui::form::{labeled_text_edit, read_only_field, two_columns};
use crate::ui::theme;
use chrono::{DateTime, Local};
use eframe::egui;

pub(super) fn connection_mode(ui: &mut egui::Ui, draft: &mut Mlm2ProSettings) -> bool {
    let mut dirty = false;
    ui.horizontal(|ui| {
        ui.label("Connection Mode:");
        let selected_label = match draft.connection_mode {
            ConnectionMode::ThirdPartyBle => "Bluetooth Only (3rd-Party)",
            ConnectionMode::NativeWifi => "Wi-Fi + Bluetooth (Full Features)",
        };
        egui::ComboBox::from_id_salt("lm_connection_mode")
            .selected_text(selected_label)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_value(
                        &mut draft.connection_mode,
                        ConnectionMode::ThirdPartyBle,
                        "Bluetooth Only (3rd-Party)",
                    )
                    .changed()
                {
                    dirty = true;
                }
                if ui
                    .selectable_value(
                        &mut draft.connection_mode,
                        ConnectionMode::NativeWifi,
                        "Wi-Fi + Bluetooth (Full Features)",
                    )
                    .changed()
                {
                    dirty = true;
                }
            });
    });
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

impl Mlm2ProPanel {
    pub(super) fn wifi_setup(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut NativeWifiSettings,
    ) -> bool {
        let device = cx.state.mlm2pro();
        let mut dirty = false;
        two_columns(ui, |left, right| {
            // Left column: Wi-Fi credentials & scan/provision actions
            {
                let nw = &mut *draft;
                labeled_text_edit(left, "Wi-Fi Network Name", &mut nw.wifi_ssid, &mut dirty);
                left.label("Wi-Fi Password:");
                left.horizontal(|ui| {
                    let avail = (ui.available_width() - 90.0).max(80.0);
                    if ui
                        .add(
                            theme::text_input(&mut nw.wifi_password)
                                .password(!self.show_wifi_password)
                                .desired_width(avail),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    ui.checkbox(&mut self.show_wifi_password, "Show");
                });
            }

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
                    let password = draft.wifi_password.clone();
                    cx.ctx.update_settings(|s| {
                        let nw = &mut s.monitors.mlm2pro.native_wifi;
                        nw.wifi_ssid = ssid.clone();
                        nw.wifi_password = password.clone();
                    });
                    cx.ctx.send(MonitorCommand::ProvisionWifi(WifiCredentials {
                        ssid,
                        password,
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

            if right
                .checkbox(
                    &mut nw.auto_provision_wifi,
                    "Automatically Send Wi-Fi Settings on Connect",
                )
                .changed()
            {
                dirty = true;
            }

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

    pub(super) fn third_party_auth(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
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
            let mut token = web.web_api_token.clone();
            let mut user_id = web.web_api_user_id.to_string();
            let mut device_id = web.web_api_device_id.to_string();

            two_columns(ui, |left, right| {
                read_only_field(left, "Server URL", &mut url);
                read_only_field(left, "Auth Token", &mut token);
                read_only_field(right, "User ID", &mut user_id);
                read_only_field(right, "Device ID", &mut device_id);
            });
        }
    }

    /// The pre-session alignment gate, which applies immediately.
    pub(super) fn alignment_settings(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        ui.label(
            egui::RichText::new(
                "Alignment setup and shot video replays (available in \
                 Wi-Fi + Bluetooth mode; requires FFmpeg).",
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
            self.close_alignment(cx.ctx, true);
        }
        ui.label(
            egui::RichText::new(
                "When checked, the Alignment window opens before your session so you can \
                 line up the MLM2PRO, and hitting stays paused until you click Start \
                 Session. When unchecked, alignment is skipped and the launch monitor \
                 gets ready automatically.",
            )
            .size(14.0),
        );
        ui.add_space(6.0);
    }
}
