# MLM2PRO-BT-APP (Rust Rewrite)

Cross-platform Rust connector bridging a Rapsodo MLM2PRO (3rd-party BLE or Native Wi-Fi / CurveZMQ) or a Square Golf Home/Omni (BLE, experimental) to GSPro / Infinite Tees (OpenConnect TCP) and optional webcam putting (`cam-putting-py`).

## Load the skill first
The details are in `.agents/skills/`. **Before reading or changing an area below, load its skill.**

| Area | Skill |
|---|---|
| **Any color, theme token, card, toolbar, popup, menu, banner, badge, focus ring, window chrome, breakpoint, safe-area, type size or spacing on desktop or web; UI modernization / Liquid Glass** | **`ui-design-rules`** (design rules skill, kept outside the repo) |
| `settings.rs`, `settings_upgrade.rs`, Settings page, `form.rs` | `app-settings` |
| `src/ui/`, windows, Home page, `src/video/` | `app-ui-shell` |
| `src/web/` (phone and tablet page) | `tablet-web-page` |
| `src/open_connect/`, `src/pureplay/` | `simulator-connections` |
| `src/putting.rs`, `src/putting_tracker/` | `putting-camera` |
| `src/launch_monitor/mlm/`, `src/bin/mlm2pro_usb_bridge/` | `rapsodo-drivers` |
| `src/launch_monitor/sgo/` | `square-golf-driver` |
| Rapsodo wire protocol (UUIDs, schemas, BLE/Wi-Fi join, CurveZMQ, sessions, files, alignment video) | `mlm2pro-protocol` |
| Square Golf wire protocol (GATT service `86601001`) | `ble-launch-monitor-8660` |
| iOS `.pklg` / `tshark` capture analysis | `mlm2pro-ble-log-analysis` |

## Branches & Layout
- Branches: `mlm2pro-linux` (Rust: `btleplug` + `egui`/`eframe` + `tokio` + `crypto_box`); `master` / `mlm2pro-windows-backup` (legacy C# WPF `.NET 9`).
- Core/UI: `src/main.rs` (`1280x720`), `backend.rs`, `state.rs`, `logger.rs`, `crash.rs`, `updates.rs`, `settings.rs` (`Settings.json` next to exe or `~/.config/MLM2PRO-BT-APP`), `shot_store.rs` (sessions: `shots/<session>/` with CSV, or one folder per shot), `ball_flight.rs` (carry estimate), `shot_optimizer.rs` (the optimizer's reference tables and pure evaluation; the sources and the two flagged anomalies are in `docs/shot-optimizer.md`), `update_marker.rs` (the one-time marker a phone-triggered update leaves for the next run, which then serves the tablet page on the port and connection it ran on even when `Web.Enabled` is off), `src/ui/` (`theme.rs`, `last_shot_window/` (the Last Shot window: the newest shot's numbers, vector drawings, looping videos, the Customize panel)), `.github/workflows/release.yml`.
- Shared (under `src/`): `ble/` (generic `DeviceFilter`, plus `connect.rs`: `BleCentral::find_device`/`open_link` for new drivers; the MLM2PRO managers still have their own connect code), `transform.rs` (app-wide byte transform behind the `enc:<hex>` coded values), `measurement.rs`.
- Monitor abstraction: `src/launch_monitor/` (`LaunchMonitor` trait, registry, events); `backend.rs` drives the active monitor only through it (`BackendCommand::Monitor(MonitorCommand)`, `MonitorEvent`). Device-only commands go through `MonitorCommand::Extension`, device-only UI state through `UiState::monitor_state`.
- Adding a monitor: a `LaunchMonitorKind` variant, a driver module with a `DESCRIPTOR`, one line in `MonitorRegistry::with_defaults`, and a `MonitorsSettings` field (with its lines in `merge_draft`, `restored_defaults` and `from_document`).

## Vocabulary
- Front LED, from the units' user guides. Common: solid red = on, not connected to an app; flashing blue = trying to connect; solid blue = connected; flashing red = low battery; solid amber = charging (off when full); flashing white = firmware update.
  - FW 4.x / V2 (MLM2PRO User Guide V2): solid blue also = shot processing; solid green = ready for a shot.
  - FW 6 / V3, MLM2PRO on FW 6 and MLM2XPRO (MLM2XPRO Quick Start Guide): flashing amber = shot processing; in play mode, amber = waiting for a ball, solid green = ball detected, may hit.
- Values that must not sit in plain text are "coded" (`enc:<hex>` on disk); `transform.rs` provides `scramble`/`unscramble` with the app-wide `APP_SEED`/`APP_OFFSET` (both must never change).

## Invariants & Safety
- Keep exact PascalCase `Settings.json` keys (incl. `KnownBluetoothIDs`); keep `WifiPassword`/`KmsCache`/`WebApiToken` values `enc:<hex>` on disk.
- Keep `reqwest` on `rustls-tls` (no OpenSSL), `mlm/curvezmq/` pure-Rust (no `libzmq`), and `NSBluetoothAlwaysUsageDescription` + `NSCameraUsageDescription` in macOS `Info.plist`.
- Never commit `target/`, `Settings.json`, `appLog.log`, `mlm2bt/`, LAN IPs, MACs, serials, Wi-Fi phrases, or account codes/values.
- Panics go to the app log and end the app, except inside `crash::guard`; open windows only through `theme::show_window`, which needs it, and raise them with `theme::focus_window`, never with `send_viewport_cmd_to`.
- The phone/tablet page is off by default and never sends a serial, token, Wi-Fi value, path or foreign LAN address.
- While a Pureplay simulator is active (`UiState::pureplay_simulator_active()`), test shots, relay shots and external putting stay refused and only measured values are sent.
- **Putting has two separate settings, never mix them.** (1) **Enable Webcam Putting** (`putting_enabled`) is the master switch: off means nothing putting-related runs (no camera, no tracker, no popup, no ball_tracking.exe, no listener, no READY bar, putter selection does nothing); on turns it all on. (2) **Use Built-in Putting** (`use_native_putting`) only chooses the engine: the native Rust tracker or the old Python `ball_tracking.exe`. It says nothing about whether putting is enabled. Every putting code path checks (1) first, then uses (2) only to pick the engine.
- **FW 4.x and FW 6 differ around ARM and video** (FW 4.x: no video while armed, error 9034; FW 6: impact camera allowed while armed for ball placement; alignment never arms on FW 6). Read the "FW 4.x vs FW 6" section of the `rapsodo-drivers` skill before touching arm, camera or alignment code, and never apply a rule from one generation to the other without evidence.
- **Evidence provenance:** before reading ANY log, screenshot or note under `research/tests/` or `~/Projects/research/screenshots/`, read `research/tests/PROVENANCE.json`. It says which device (MLM2PRO / MLM2XPRO), firmware (FW 4.x / FW 6) and app each item came from. Never use an item as evidence for another device or firmware. Every new folder or file set gets an entry there when it is added.
- Never send the Kiyo Pro Ultra `exposure_time_absolute` or guessed commands.
- **FW 6 MLM2PRO and MLM2XPRO share code.** Before changing anything in a device-specific folder (`src/launch_monitor/mlm/mlm2pro/`, `src/launch_monitor/mlm/mlm2xpro/`, or an identity-gated branch in `v3/`), confirm the change is for that device only and write down the evidence (protocol notes, APK, logs). Anything both units can use is written once, in shared code (`v3/` or a common module), with one set of settings and rows, and works for both. A device gate needs evidence, never an assumption. Known exception: putting (`"PT"` to the unit) is MLM2XPRO-only; the MLM2PRO does not putt, even on FW 6.
- Write the Square Golf driver from the protocol specification; never copy code from other connectors or vendor software (nor from the Pureplay repository). Square alignment is corrected in software, never stored in the unit.
- **Theme ownership (see `ui-design-rules`):** app themes control 100% of GUI colors on desktop AND the phone/tablet page; desktop and mobile have separate theme settings except when the device is set to "Follow PC"; no hardcoded RGB/hex colors in UI views — every color comes from a semantic theme token.

## GUI rules
- **`docs/GUI_ACCEPTANCE.md` is the user's acceptance checklist for the desktop app and the phone/tablet page.** Every UI change is checked against the items it touches, in the running app and with a test that clicks the control, before it is called done. New rules from the user go into that file.
- The Home cards (Simulator, launch monitor, Putting) have **never more than 2 rows of controls** under the status banner, in every state and at every window size. A new control takes a free cell; it never adds a row or a column.
- Fixed control grids (rows x columns), in every state and for every launch monitor: **Simulator 2x2, launch monitor 2x3, Putting 2x2**. A cell with nothing to show stays empty. Status text never takes a cell of its own (the connected simulator's name is shown in the simulator menu).
- Advanced Test Shot has no button of its own: it opens by holding the test shot button for 5 seconds.
- The three Home cards (Simulator, launch monitor, Putting) are **always in line with each other and the same size**: same top and bottom edge and the same height, in every state and at every window size. None is ever bigger than another.

## Headless Live Testing Rule
- For live hardware testing (MLM2PRO / MLM2XPRO / Square Golf BLE, Wi-Fi, LAN, arm/disarm), ALWAYS run the app with `--headless` in a throwaway directory (e.g. `./mlm2pro-bt-app --headless --timeout 40 --arm --disarm`), never the GUI in `kwin-mcp`. Reserve `kwin-mcp` strictly for visual/GUI layout verification.

## Build & Verify
```bash
cargo test && cargo clippy --all-targets -- -D warnings && cargo build --release
```
- **Testing is local.** GitHub Actions is only the last step before a release, on a temporary test branch, with the user's approval. Every Windows or macOS build failure gets a local check that would have caught it, added with the fix and run before the next Actions build: a unit test for behaviour (keep platform logic testable on Linux), a cross-target compile check for compile errors; if it cannot be reproduced locally, record why. Note that pushing `mlm2pro-linux` to GitHub publishes a preview release (see the `resolve-tag` job in `.github/workflows/release.yml`) — never push unless asked.
- **The Windows compile check runs natively on a Windows machine.** This PC's toolchain (system rustc, host target only, no rustup) cannot compile for Windows: a cross-target `cargo check --target x86_64-pc-windows-msvc` needs the Windows `rust-std`, which would mean installing a new toolchain — not allowed here, recorded as the reason it cannot run locally. The check that would have caught the ungated Unix-only test code (`cargo test` on Windows does not compile when `cargo build --release` does, because only the test profile builds `#[cfg(test)]` code) is the native one on that machine: sync the source there and run `cargo check --all-targets --target x86_64-pc-windows-msvc` in that folder — `--all-targets` includes the test targets, so it catches exactly what broke. Run it before the next Windows release build. A Windows check must always include `--target x86_64-pc-windows-msvc`, and the report must state the target checked.
- **Temp files:** never directly in `/tmp`. Agents put everything under `/tmp/mlm2pro-bt-app/<task>/` and run tests with `TMPDIR` set to a folder there (create it first). Tests remove the temp folders they make. Delete your task folder's leftovers when done. Builds are not temp files: they stay in the project's `target/` (no `CARGO_TARGET_DIR` or build output in `/tmp`; a git worktree uses its own `target/` inside that worktree; never delete `target/` as cleanup). `/tmp` is tmpfs (RAM) and Basalt needs that RAM: keep `/tmp` to small, short-lived files (no big copies, build trees, unpacked archives, videos or captures; check `du -sh` first, put large things on disk, ask if unsure).
- After UI changes also resize every window in the real app, see `TC-GUI11` in `docs/TEST_PLAN.md`. New windows go into `WindowTest::open_all` (`src/ui/mod.rs`), whose tests draw all windows at many sizes. Never let content set its own width: one row that is too wide makes everything below it too wide as well.
- **External opens (never the user's browser):** every link, the Ko-fi/support buttons, the update and release pages and the shot folder go through `crate::external` (`open_url`/`open_path`) — the only place that may spawn `xdg-open`/the default browser. With `MLM2PRO_NO_EXTERNAL_OPEN` set — or always under `cfg(test)` — the helper only logs `external open suppressed: <kind>` (never the URL or path). A scan test (`every_external_open_goes_through_the_helper`) fails the build on a direct `open::that` or opener command anywhere outside `src/external.rs`. **Test copies and GUI/kwin sessions run with `MLM2PRO_NO_EXTERNAL_OPEN=1`, `BROWSER=/bin/false`, `HOME`/`XDG_*` under `/tmp`, and a fake-bin folder first in `PATH`** (`xdg-open`, `gio`, `kde-open`, `kde-open5`, `sensible-browser`, `x-www-browser`, `brave`, `brave-browser` that only log their arguments and exit) — otherwise a click on such a button reaches the user's real browser profile. Check the fake-bin log after every GUI run: any line means something tried to open externally.
