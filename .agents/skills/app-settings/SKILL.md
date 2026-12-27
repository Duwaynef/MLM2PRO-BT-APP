---
name: app-settings
description: "Code notes for settings and the Settings page. Load before changing: Settings.json, settings keys, settings.rs, settings_upgrade.rs, CURRENT_VERSION, export/import, Restore Defaults, Undo bar, settings draft, form.rs, settings rows, launch monitor switch."
---

# Settings

`settings.rs` holds the common sections and `monitors` (`ActiveMonitor` + one section per monitor, each type in its driver's `settings.rs`). `MonitorsSettings::merge_draft`/`restored_defaults` are the only places that list all of them.

The Settings page saves live: `AppShell.settings_draft` commits through `settings::commit_draft` once no pointer button is held (a drag or typed number saves one time, on release); `merge_settings_draft` is the whitelist a new page-edited field must join (the `merge_settings_draft_matches_documented_contract` test guards it). Typed boxes go through `form::TextEdits` (text never reaches the draft until Save/Enter; groups save together and an ungrouped box saves alone; the row is box, then Save, Cancel, Browse and the trailing control, with the reason or "Saved" on its own weak line below; a box whose row is gone or disabled drops its text; `settings::write_path` writes one value by JSON pointer, read back through `parse`).

Restore buttons (`form::restore`) reset their paths to the defaults and hide when equal, their hover showing the label the control shows, and a setting with a side effect (the alignment gate) gets it through `MonitorUiPanel::settings_side_effect`; the Undo bar (`settings::undo_diff`) restores exactly the changed paths, ignoring window places, link caches and driver-written data, and says "N settings" above three; restore, undo and the confirmed switches write through `write_path` inside `update_settings`, so a driver write in between stays. A field with no restore button on purpose: typed boxes, the monitor/connection/Wi-Fi choices, USB bridge, device name, Tracking Mode, camera number, ball color, preview width, putting port and paths, export folder.

The file holds exactly the settings this version uses plus `SettingsVersion`; unknown keys are dropped, and a null or unusable value gets its default without affecting the others. Files of older layouts (version 0: the C# app and the first Rust versions) are backed up as `Settings.json.before-upgrade-*` and rewritten while loading, see `settings_upgrade.rs`. New keys only need a default and removed ones nothing; renaming, moving or reinterpreting a key needs a higher `CURRENT_VERSION` and a step in `upgrade`. Files need not be readable by older versions.

`ApplicationSettings.FirstRunSetupDone` (default `false`) is the First-Time Setup modal's done flag: the modal in the main window (`src/ui/first_run_setup.rs`) writes it itself and the Settings page never edits it, so it sits in `DOCUMENTED_EXCLUSIONS` like `OnboardedV2`; Restore Defaults keeps it.

Saving another `ActiveMonitor` switches without a restart: the backend shuts the old driver down for good (`LaunchMonitor::shutdown`), clears its state (`reset_monitor_state`) and creates the new one; the shell swaps the UI panel when `UiState::active_monitor` changes.

## Settings rows

One system in `form.rs`: label left, control right-aligned, a 26px restore slot reserved on every row so buttons appear without moving anything (`form::setting_row`/`check_row` with `restore_in`), 32px rows, 240px menus (180px in narrow columns) whose closed text is truncated (full text on hover and in the list), 96px number boxes, notes weak and left-aligned under their row; `two_columns` stacks when a column would be under 280px and the page content never grows past 1200px. `ui.columns` is not used for them: it grows the card to the columns' smallest widths.

## Pages (sidebar)

The Settings page is a sidebar of ten pages (`settings::Page`: Appearance, General, Simulator, Launch Monitor, Putting, Shots & Storage, Replay & Videos, Last Shot Window, Phone & Tablet, Diagnostics) and one page at a time, each a few cards (`card(...)`, two columns from 2x480 px, else stacked) in `Page::render`; the active index is the egui temp `settings_tree_active` (`show_page`, `show_log_level`). Driver sections are cards by `SectionPlacement`: `AfterLaunchMonitor` and `LaunchMonitorAdvanced` on Launch Monitor, `AfterVideo` on Replay & Videos; `MonitorUiPanel::settings_section_starts_collapsed` folds a card (MLM2PRO Wi-Fi Setup and Shot Videos in Bluetooth-only mode). Restore lists are per page (`APPEARANCE_RESTORE`, `GENERAL_RESTORE`, `STORAGE_RESTORE`, `VIDEO_RESTORE`, `LAST_SHOT_RESTORE`, ...); the sidebar number and the page header count them. Typed boxes of a page not on screen keep their texts (`prune_undrawn_except`). Split packets and the club-path wait sit in the Simulator page's "Advanced…" popup. Menus are 280 px (`MENU_WIDTH`).

**Hidden key `Web.StatusApiIntervalMs`:** no row on the desktop Settings page or the phone page (the status API stream is event-driven since 58c5342; the key only sets the backup safety-net timer). Kept as is: Settings.json key, default 250, clamp 50..=1000, lenient reader, draft copy, section restore, export/import. No version bump. Pinned by `hidden_status_api_interval_has_no_row_but_still_loads_and_clamps` (web/specs.rs) and `status_api_interval_round_trips_clamps_and_resets` (settings.rs).

`Video.BallPillEnabled` (false), `Video.BallPillWhen` (`Waiting` | `Connected`, default `Waiting`) and `Video.BallPillWindow` (`SavedPlace`) are the floating ball status pill's settings, one set for all monitors. Enabled and When merge from the draft; the window place is saved by the window itself (`DOCUMENTED_EXCLUSIONS`). No version bump (new keys only).
