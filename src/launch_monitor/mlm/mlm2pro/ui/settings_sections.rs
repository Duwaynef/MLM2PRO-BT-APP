//! The MLM2PRO's part of the Settings page. Functions that edit the draft
//! return whether they changed it.

use super::alignment_window::set_alignment_gate;
use super::usb_bridge_prompt;
use super::Mlm2ProPanel;
use crate::launch_monitor::mlm2pro::settings::{tracking_mode, BallType, Mlm2ProSettings};
use crate::launch_monitor::mlm2pro::{ConnectionMode, Mlm2ProView, WifiMode};
use crate::launch_monitor::{
    unit_is_up, ConnectionSlot, MonitorCommand, MonitorUiContext, SectionState, SwitchPick,
    WifiJoinInput,
};
use crate::settings::{write_path, AppSettings};
use crate::ui::form::{
    self, check_row, combo, note, read_only_field, record_undo, restore, restore_in,
    restore_with_action_in, setting_row, two_columns, valid_any, TextSection,
};
use crate::ui::theme;
use chrono::{DateTime, Local};
use eframe::egui;
use serde_json::json;

pub(super) fn connection_mode(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    draft: &mut Mlm2ProSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let before = draft.connection_mode;
    let mut selected = before;
    let label = before.label().to_string();
    let mut picked = false;
    setting_row(ui, "Connection Mode:", |ui| {
        combo(ui, "lm_connection_mode", &label, form::MENU_WIDTH, |ui| {
            for candidate in ConnectionMode::ALL {
                if ui
                    .selectable_value(&mut selected, candidate, candidate.label())
                    .changed()
                {
                    picked = true;
                }
            }
        });
    });
    let mut dirty = false;
    if picked && selected != before {
        if unit_is_up(cx.ctx) {
            // The switch disconnects the unit: the shell asks first.
            *edit.pending_switch = Some(SwitchPick {
                path: "/Monitors/Mlm2Pro/ConnectionMode",
                value: json!(selected),
            });
        } else {
            draft.connection_mode = selected;
            dirty = true;
        }
    }
    dirty
}

pub(super) fn connection_options(
    slot: ConnectionSlot,
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut dirty = false;
    match slot {
        ConnectionSlot::AfterAutoConnect => {
            let (_, slot) = check_row(ui, |ui| {
                if ui
                    .checkbox(
                        &mut draft.monitors.mlm2pro.auto_wake,
                        "Wake Launch Monitor Automatically",
                    )
                    .changed()
                {
                    dirty = true;
                }
            });
            restore_in(
                ui,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2Pro/AutoWake"],
                "",
            );
            dirty
        }
        ConnectionSlot::BeforeReconnectWait => {
            // The ball menu on the right, above the device name.
            dirty |= ball_selector(ui, cx, draft, edit);
            ui.label("Device Name:");
            let name = &mut draft.monitors.mlm2pro.bluetooth_device_name;
            ui.add_enabled(false, theme::text_input(name).desired_width(f32::INFINITY));
            dirty
        }
    }
}

/// Sensor keep-alive while aligning.
pub(super) fn level_sensor_option(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut dirty = false;
    ui.horizontal_wrapped(|ui| {
        if ui
            .checkbox(
                &mut draft.video.auto_resume_tilt_stream,
                "Keep Alignment Level Sensor Active",
            )
            .on_hover_text(
                "Automatically refreshes the MLM2PRO if the tilt/level readout pauses \
                 while you are aligning.",
            )
            .changed()
        {
            dirty = true;
        }
        restore(
            ui,
            cx.ctx,
            &cx.state.settings,
            edit.json,
            draft,
            edit.undo,
            &["/Video/AutoResumeTiltStream"],
            "",
        );
    });
    dirty
}

/// The ball in play. Over Bluetooth it only reaches the unit at the next
/// connection, which the note next to it says.
fn ball_selector(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut dirty = false;
    let before = draft.monitors.mlm2pro.ball_type;
    let label = before.label().to_string();
    let (_, slot) = setting_row(ui, "Ball:", |ui| {
        combo(ui, "mlm2pro_ball_type", &label, form::MENU_WIDTH, |ui| {
            for candidate in BallType::ALL {
                ui.selectable_value(
                    &mut draft.monitors.mlm2pro.ball_type,
                    candidate,
                    candidate.label(),
                );
            }
        })
    });
    restore_in(
        ui,
        slot,
        cx.ctx,
        &cx.state.settings,
        edit.json,
        draft,
        edit.undo,
        &["/Monitors/Mlm2Pro/BallType"],
        "",
    );
    if draft.monitors.mlm2pro.ball_type != before {
        dirty = true;
    }
    if draft.monitors.mlm2pro.connection_mode == ConnectionMode::ThirdPartyBle {
        note(ui, "Over Bluetooth: from the next connection");
    }
    dirty
}

/// Which network the MLM2PRO joins: the user's router, or its own hotspot.
/// Switching it rebuilds the session like a transport switch does, so while
/// the unit is up the shell asks first.
fn wifi_mode_selector(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    mode: &mut WifiMode,
    edit: &mut SectionState<'_>,
) -> bool {
    let before = *mode;
    let mut selected = before;
    let label = before.label().to_string();
    let mut picked = false;
    setting_row(ui, "Wi-Fi Mode:", |ui| {
        combo(ui, "mlm2pro_wifi_mode", &label, form::MENU_WIDTH, |ui| {
            for candidate in WifiMode::ALL {
                if ui.selectable_value(&mut selected, candidate, candidate.label()).changed() {
                    picked = true;
                }
            }
        });
    });
    let mut dirty = false;
    if picked && selected != before {
        if unit_is_up(cx.ctx) {
            *edit.pending_switch = Some(SwitchPick {
                path: "/Monitors/Mlm2Pro/WifiMode",
                value: json!(selected),
            });
        } else {
            *mode = selected;
            dirty = true;
        }
    }
    note(ui, before.hint());
    dirty
}

impl Mlm2ProPanel {
    pub(super) fn wifi_setup(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        // USB mode has no Wi-Fi join data: the link is the cable itself.
        if draft.monitors.mlm2pro.connection_mode == ConnectionMode::Usb {
            return self.usb_status(ui, cx);
        }
        let device = cx.state.mlm2pro();
        // Direct Connect replaces the home-Wi-Fi flow: the unit runs its own
        // hotspot, so the saved join data is neither needed nor sent.
        let direct_ap =
            draft.monitors.mlm2pro.native_wifi.wifi_mode == WifiMode::DirectAp;
        let mut payload = (draft, edit);
        let mut dirty_l = false;
        let mut dirty_r = false;
        two_columns(
            ui,
            &mut payload,
            |left, p| {
                let (draft, edit) = p;
                dirty_l |= wifi_mode_selector(
                    left,
                    cx,
                    &mut draft.monitors.mlm2pro.native_wifi.wifi_mode,
                    edit,
                );
                let direct_ap =
                    draft.monitors.mlm2pro.native_wifi.wifi_mode == WifiMode::DirectAp;
                if direct_ap {
                    self.direct_ap_hotspot(left, cx);
                }

                // Left column: Wi-Fi join data & scan/provision actions. The
                // fields are typed and saved with their own buttons; in Direct
                // Connect they are greyed, the unit runs its own hotspot.
                let (ssid, phrase) = {
                    let nw = &draft.monitors.mlm2pro.native_wifi;
                    (nw.wifi_ssid.clone(), nw.wifi_phrase.clone())
                };
                // The scan as a dropdown with the scan button beside it, and
                // the name box only for a name the unit did not list.
                let this_computer = crate::launch_monitor::mlm::wifi_current::cached();
                if !direct_ap {
                    let shown = edit.edits.shown("wifi_ssid", &ssid);
                    if shown.is_empty() && !self.wifi_pc_prefill {
                        if let Some(name) = &this_computer {
                            if device
                                .wifi_scan_results
                                .iter()
                                .any(|(listed, _)| listed == name)
                            {
                                edit.edits.fill("wifi_ssid", name);
                                self.wifi_pc_prefill = true;
                            }
                        }
                    }
                    let shown = edit.edits.shown("wifi_ssid", &ssid);
                    let (pick, scan_clicked) = crate::launch_monitor::mlm::wifi_picker::row(
                        left,
                        "mlm2pro_wifi_settings_scan",
                        &device.wifi_scan_results,
                        &shown,
                        this_computer.as_deref(),
                        device.wifi_scanning,
                        cx.state.monitor_capabilities.wifi_provisioning,
                    );
                    if scan_clicked {
                        cx.ctx.send(MonitorCommand::ScanWifiNetworks);
                    }
                    match pick {
                        crate::launch_monitor::mlm::wifi_picker::Pick::Selected(name) => {
                            edit.edits.fill("wifi_ssid", &name);
                            self.wifi_other = false;
                        }
                        crate::launch_monitor::mlm::wifi_picker::Pick::Other => self.wifi_other = true,
                        crate::launch_monitor::mlm::wifi_picker::Pick::None => {}
                    }
                    if crate::launch_monitor::mlm::wifi_picker::name_box_needed(
                        &device.wifi_scan_results,
                        &shown,
                        self.wifi_other,
                    ) {
                        edit.edits.field(
                            left,
                            "wifi_ssid",
                            "Wi-Fi Network Name",
                            TextSection::Monitor(0),
                            &ssid,
                            Some("wifi"),
                            "/Monitors/Mlm2Pro/WifiSsid",
                            valid_any,
                            false,
                            false,
                            !direct_ap,
                            None,
                            None,
                            draft,
                            &mut dirty_l,
                        );
                    }
                }
                edit.edits.field(
                    left,
                    "wifi_phrase",
                    "Wi-Fi Password",
                    TextSection::Monitor(0),
                    &phrase,
                    Some("wifi"),
                    "/Monitors/Mlm2Pro/WifiPassword",
                    valid_any,
                    !self.show_wifi_phrase,
                    false,
                    !direct_ap,
                    Some(&mut |ui| {
                        ui.checkbox(&mut self.show_wifi_phrase, "Show");
                    }),
                    None,
                    draft,
                    &mut dirty_l,
                );
                if direct_ap {
                    note(
                        left,
                        "Not needed for Direct Connect — the MLM2PRO runs its own hotspot, \
                         so these are never sent.",
                    );
                } else {
                    note(left, "From the next connection");
                }

                if !direct_ap {
                    left.add_space(4.0);
                    setting_row(left, "", |ui| {
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        if !cx.state.monitor_capabilities.wifi_provisioning {
                            return;
                        }
                        if ui
                            .button("Send Wi-Fi to MLM2PRO")
                            .on_hover_text(
                                "Send your Wi-Fi network name and password to the MLM2PRO over \
                                 Bluetooth",
                            )
                            .clicked()
                        {
                            // What is shown is what is sent, typed text included.
                            let ssid = edit
                                .edits
                                .shown("wifi_ssid", &draft.monitors.mlm2pro.native_wifi.wifi_ssid);
                            let phrase = edit.edits.shown(
                                "wifi_phrase",
                                &draft.monitors.mlm2pro.native_wifi.wifi_phrase,
                            );
                            let before = cx.ctx.get_settings();
                            cx.ctx.update_settings(|s| {
                                let nw = &mut s.monitors.mlm2pro.native_wifi;
                                nw.wifi_ssid = ssid.clone();
                                nw.wifi_phrase = phrase.clone();
                            });
                            let after = cx.ctx.get_settings();
                            record_undo(edit.undo, &before, &after);
                            // The draft must not roll the sent values back.
                            for (path, value) in [
                                ("/Monitors/Mlm2Pro/WifiSsid", json!(ssid.clone())),
                                ("/Monitors/Mlm2Pro/WifiPassword", json!(phrase.clone())),
                            ] {
                                if let Some(updated) = write_path(draft, path, &value) {
                                    **draft = updated;
                                }
                            }
                            edit.edits.clear("wifi_ssid");
                            edit.edits.clear("wifi_phrase");
                            cx.ctx.send(MonitorCommand::ProvisionWifi(WifiJoinInput {
                                ssid,
                                phrase,
                            }));
                        }
                        });
                    });
                }
            },
            |right, p| {
                let (draft, edit) = p;
                // Right column: tracking mode, the auto-send flag, and live
                // telemetry. Tracking Mode has no restore button on purpose.
                let mode_label = if tracking_mode(
                    draft.monitors.mlm2pro.native_wifi.algo_mode,
                ) == 1
                {
                    "Outdoor"
                } else {
                    "Indoor"
                };
                setting_row(right, "Tracking Mode:", |ui| {
                    combo(ui, "native_algo_mode", mode_label, form::MENU_WIDTH, |ui| {
                        for (val, name) in [(0, "Indoor"), (1, "Outdoor")] {
                            if ui
                                .selectable_value(
                                    &mut draft.monitors.mlm2pro.native_wifi.algo_mode,
                                    val,
                                    name,
                                )
                                .changed()
                            {
                                dirty_r = true;
                            }
                        }
                    });
                });

                let (_, slot) = check_row(right, |ui| {
                    let mut provision = draft.monitors.mlm2pro.native_wifi.auto_provision_wifi;
                    if ui
                        .add_enabled(
                            !direct_ap,
                            egui::Checkbox::new(
                                &mut provision,
                                "Automatically Send Wi-Fi Settings on Connect",
                            ),
                        )
                        .changed()
                    {
                        draft.monitors.mlm2pro.native_wifi.auto_provision_wifi = provision;
                        dirty_r = true;
                    }
                });
                restore_in(
                    right,
                    slot,
                    cx.ctx,
                    &cx.state.settings,
                    edit.json,
                    draft,
                    edit.undo,
                    &["/Monitors/Mlm2Pro/AutoProvisionWifi"],
                    "",
                );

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
                note(right, &format!("Firmware: {fw_disp} | IP Address: {ip_disp}"));
                setting_row(right, "", |ui| {
                    if device.native_rhost_connected {
                        theme::pill(ui, "Wi-Fi Connected", theme::good(ui.ctx()));
                    } else {
                        theme::pill(ui, "Wi-Fi Disconnected", theme::MUTED);
                    }
                });
            },
        );
        let (_draft, _edit) = payload;
        dirty_l || dirty_r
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
        ui.horizontal_wrapped(|ui| {
            if device.native_rhost_connected {
                theme::pill(ui, "USB Connected", theme::good(ui.ctx()));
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
        theme::copyable_field(ui, "Hotspot Name", ssid);
        theme::copyable_field(ui, "Hotspot Password", &state.direct_ap_phrase);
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

        let toggle_label = if self.show_web_api_details {
            "Hide Connection Details"
        } else {
            "Show Connection Details"
        };
        let payload = &mut self.show_web_api_details;
        two_columns(
            ui,
            payload,
            |left, _p| {
                left.label("Authorization Expires:");
                left.label(egui::RichText::new(formatted_date).strong());
                // The bare epoch number only when there is a date behind it.
                if web.web_api_expire_date > 0 {
                    note(left, &web.web_api_expire_date.to_string());
                }
            },
            |right, p| {
                let show = p;
                setting_row(right, "", |ui| {
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        if ui.button(toggle_label).clicked() {
                            *show = !*show;
                        }
                    });
                });
                note(right, "Read-only; updated automatically on connect.");
            },
        );

        if self.show_web_api_details {
            ui.add_space(6.0);
            let mut url = web.web_api_url.clone();
            let mut code = web.web_api_code.clone();
            let mut user_id = web.web_api_user_id.to_string();
            let mut device_id = web.web_api_device_id.to_string();

            two_columns(
                ui,
                &mut (),
                |left, _p| {
                    read_only_field(left, "Server URL", &mut url);
                    read_only_field(left, "Auth Token", &mut code);
                },
                |right, _p| {
                    read_only_field(right, "User ID", &mut user_id);
                    read_only_field(right, "Device ID", &mut device_id);
                },
            );
        }
    }

    /// The pre-session alignment gate, which applies immediately.
    pub(super) fn alignment_settings(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) {
        note(
            ui,
            "Alignment setup and shot video replays (available in Wi-Fi or USB \
             mode; requires FFmpeg).",
        );

        let mut gate = cx.state.settings.video.alignment_gate_enabled;
        let (_, slot) = check_row(ui, |ui| {
            if ui
                .checkbox(&mut gate, "Require Alignment Before Session")
                .on_hover_text(
                    "Same setting as \"Require alignment before session\" in the Alignment \
                     window. When checked, the Alignment window opens before your session \
                     so you can line up the MLM2PRO, and hitting stays paused until you \
                     click Start Session. When unchecked, alignment is skipped. Either way \
                     the launch monitor connects disarmed and is armed by your ARM or the \
                     simulator.",
                )
                .changed()
            {
                // The gate is applied at once; the Undo bar remembers it.
                let before = cx.ctx.get_settings();
                let closed = set_alignment_gate(cx.ctx, &mut self.alignment, cx.state, gate);
                let after = cx.ctx.get_settings();
                record_undo(edit.undo, &before, &after);
                if closed {
                    self.close_alignment(cx.ctx, false);
                }
            }
        });
        restore_with_action_in(
            ui,
            slot,
            cx.ctx,
            &cx.state.settings,
            edit.json,
            draft,
            edit.undo,
            &["/Video/AlignmentGateEnabled"],
            "",
            || {
                // The same effect as the checkbox, not only the value.
                let closed = set_alignment_gate(cx.ctx, &mut self.alignment, cx.state, true);
                if closed {
                    self.close_alignment(cx.ctx, false);
                }
            },
        );
        ui.add_space(6.0);
    }
}
