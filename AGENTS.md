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
| Branches, layout, adding a monitor, build gates, Windows check, external-open rules | `build-and-verify` |
| iOS `.pklg` / `tshark` capture analysis | `mlm2pro-ble-log-analysis` |

## Branches & Layout
- Branches: `mlm2pro-linux` (Rust: `btleplug` + `egui`/`eframe` + `tokio`); `master` / `mlm2pro-windows-backup` (legacy C# WPF). Full layout, monitor abstraction and "adding a monitor": skill `build-and-verify` (load before adding a monitor or moving modules).
- Settings keys and `Settings.json` location: `settings.rs` (skill `app-settings`). Coded values use `transform.rs` (`enc:<hex>`).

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
- Testing is local. GitHub Actions only as the last step before a release, on a temporary test branch, with the user's approval; never push (pushing `mlm2pro-linux` publishes a preview release). Full `v*` releases are created as drafts: add the title and release notes on the release page, then publish by hand.
- The Windows compile check runs natively on a Windows machine, always with `--target x86_64-pc-windows-msvc` (`cargo check --all-targets`), and the report names the target. This PC cannot cross-compile for Windows.
- Builds stay in the working copy's `target/`; temp files only in `/tmp/mlm2pro-bt-app/<task>/` (skill `temp-and-builds`). After UI changes resize every window (`TC-GUI11`); new windows go into `WindowTest::open_all`; never let content set its own width.
- External opens (never the user's browser) go only through `crate::external`; GUI/kwin/test runs set `MLM2PRO_NO_EXTERNAL_OPEN=1`, `BROWSER=/bin/false`, `HOME`/`XDG_*` under `/tmp` and a fake-bin `PATH`; check the fake-bin log afterwards.
- Full text (Windows check rationale, failure follow-up rule, fake-bin list, scan test, temp rules): skill `build-and-verify`, load before building, testing, a Windows check or a GUI run.
