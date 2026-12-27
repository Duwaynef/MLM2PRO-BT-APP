# MLM2PRO-BT-APP — Offline QA & Refactor Regression Test Plan

> **Update, 2026-12-14, after this QA session:** production fixes have since been applied. §7 lists
> what changed and the current gate results; §5.0 is the short checklist to run when the device is
> powered on. Sections 1-6 record the QA session as it happened, so their line numbers, test counts
> and "no production change" statements describe the tree at that time. Entries whose behavior has
> changed since are marked **[now: ...]**.
>
> **Update, multi-monitor layout:** everything specific to the MLM2PRO has since moved under
> `src/launch_monitor/mlm2pro/`, behind the `LaunchMonitor` trait in `src/launch_monitor/`. File
> paths below (and the "Refactored location" column in §2.0) point to where the code is **now**;
> baseline file names and all line numbers are still those of the QA session. §8 lists the tests
> added for the settings migration and the monitor abstraction.
>
> **Document status:** COMPLETE — Phases 1–5 all executed; execution results, defects log and
> cleanup verification recorded in §6. Prepared 2026-12-14 (offline QA session).
>
> **Hard constraint honored:** the Rapsodo MLM2PRO unit was **powered OFF** for this entire effort.
> No live BLE/Wi-Fi device discovery, pairing, or session traffic was attempted. Every
> hardware-dependent path was exercised offline via mocks, fakes, scripted loopback peers,
> temporary config/data directories, and explicit timeout/error-path runs. Items that genuinely
> require the physical device are listed in §5 as `DEFERRED (LIVE HARDWARE REQUIRED)`.

---

## 1. Scope, Environment & Offline Strategy

### 1.1 Repository & refactor boundary

| Item | Value |
|---|---|
| Repository | `<repo-root>`, branch `mlm2pro-linux` |
| Pre-refactor baseline | `9c114377bc4805501564dcabcc0d2084358cf5de` — "video/docs: check app dir and OS fallback paths for ffmpeg…" (2026-12-13 22:56 −0600) |
| Refactored state under test | `5f1d8e04439532888a9501a89eeba93a4eda1aa3` — "Audit, harden, optimize, and modularize codebase" (2026-12-14 00:08 −0600) |
| Working tree at QA start | Clean except pre-existing untracked `.neon-audit-state.md`, `.neon-code-gap-report.md` (prior audit; used as cross-check input) and `vendor/` (904 MB unused vendored crate copies; nothing references them) |
| Diff size | 87 files changed, +30,334 / −24,803 |
| QA-session edits | Test-only (seams documented in §4.3); **no production logic modified** |

The refactor commit is the remediation + modularization of the prior source audit
(`.neon-code-gap-report.md`, gaps `GAP-01`…`GAP-26`, `LIVE-01`…`LIVE-03`). Caveat established
during this QA: **several items the audit attributes to the refactor were already present in the
baseline** (`GAP-19` `is_complete`, `GAP-20` spawn/redaction in `bluetooth.rs`/`rhost.rs`,
`GAP-23` mDNS, `GAP-24` camera commands, `LIVE-02` redaction, `LIVE-03` `DeviceIpOverride`
removal). The risk matrix below classifies deltas against what the diff *actually* contains.

### 1.2 Build & test stack

- Rust `1.100.1` / cargo `1.100.1` (Arch), Linux (CachyOS), KDE Plasma 6 Wayland host.
- Single binary crate (`src/main.rs`, 26 modules); no `tests/` integration dir — the project
  convention is in-source `#[cfg(test)]` modules, all compiled into one libtest binary.
- Runtime stack: tokio (multi-thread), egui/eframe 0.31 GUI, btleplug BLE, pure-Rust CurveZMQ,
  reqwest/rustls, AES-256-CBC crypto, nokhwa camera, ffmpeg subprocess video.
- Gates (AGENTS.md): `cargo test && cargo clippy --all-targets -- -D warnings && cargo build --release`.
  CI (`.github/workflows/release.yml`) runs `cargo test` + `cargo build --release` on
  ubuntu/windows/macos (no fmt/clippy step in CI).

### 1.3 Offline strategy (how hardware paths are exercised without hardware)

| Hardware dependency | Offline substitute used |
|---|---|
| FW 4.x CurveZMQ `:32501` device | Scripted loopback fake device (`src/launch_monitor/mlm2pro/rdc_zmq/e2e_tests.rs`): real CurveZMQ DEALER handshake + reactive RDC JSON command/event handling over `127.0.0.1:<ephemeral>` |
| FW 4.x CoAP `:5683` `/cert`+`/dh` | Mock UDP CoAP server answering `2.05 Content` + `"ok"`, recording payloads |
| KMS HTTPS / sandbox.rapsodo.com | Not exercised (would need network); auth ladder tested up to the CoAP repair step; fresh-KMS fetch path unit-tested via pure helpers only |
| BLE GATT (3rd-party + native) | No btleplug transport trait exists; discovery matching, packet codecs, key derivation, parsers unit-tested; manager state machine verified via code review + offline CLI runs (adapter present, device off → clean timeouts) |
| GSPro / OpenConnect TCP `:921` | Loopback mock simulator server (`src/offline_integration_tests.rs` TC-INT02) |
| Putting tracker HTTP `:8888` | Real `PuttingManager` HTTP server bound to an ephemeral loopback port + local HTTP client (TC-INT03) |
| Shot video / ffmpeg / RTSP | Unit tests for pump/timeline/arg builders; the hardware-decode retry runs against stub `ffmpeg` scripts (unix), real ffmpeg only where a test skips without it |
| Webcam (putting tracker) | Vision/state-machine pure functions unit-tested; camera enumeration `DEFERRED` |
| User config/data | `SharedContext::new_in_dir(temp)` in tests; binary copied to a temp dir for CLI/GUI runs (`resolve_data_dir()` prefers the writable exe dir) |

**Privacy/hygiene rules applied:** no real MAC addresses, serials, SSIDs, private LAN IPs,
personal domains, Tailscale hostnames, or tokens appear in fixtures, logs, or this document.
Device names in captured runtime logs are redacted here. All loopback servers, app instances and
`kwin-mcp` sessions created for QA are shut down and scratch files removed before the final report.

### 1.4 What "done" means for this plan

1. Every Critical/High/Medium refactor delta has a linked test (automated or explicitly
   `DEFERRED`), a risk rating, and an edge-case list (§2).
2. Every user-facing/internal function has a verification method tag (§3).
3. Automated suite is deterministic, hermetic, and fast; production bugs are never masked (§4, §6).
4. Real built binary exercised offline for CLI + GUI (§4.4, §6.3).
5. Reproducible final gate run + tidy `git status` (§6.1).

---

## 2. Refactor Comparison & Risk Matrix

### 2.0 Shape of the refactor

Nine monolithic files were split into directories (git recorded **no renames** — every old file is
a delete + new-dir adds; fidelity was verified by symbol-set comparison):

| Baseline file | Refactored location | Lines (old → new total) |
|---|---|---|
| `src/alignment.rs` | `src/launch_monitor/mlm2pro/alignment/{mod,geometry,protocol,tilt,wizard}.rs` | 1697 → 2019 |
| `src/curvezmq.rs` | `src/launch_monitor/mlm2pro/curvezmq/{mod,dealer,handshake,z85,zmtp,tests}.rs` | 1929 → 2188 |
| `src/kms.rs` | `src/launch_monitor/mlm2pro/kms/{mod,cloud,coap,zmtp_key}.rs` | 1376 → 1275 |
| `src/native_ble.rs` | `src/launch_monitor/mlm2pro/native_ble/{mod,gatt,handover,handshake,mdns,provisioning}.rs` | 2633 → 2722 |
| `src/open_connect.rs` | `src/open_connect/{mod,client,protocol,relay}.rs` | 1040 → 2067 |
| `src/putting_tracker.rs` | `src/putting_tracker/{mod,camera,state_machine,vision}.rs` | 1236 → 1734 |
| `src/rdc_zmq.rs` | `src/launch_monitor/mlm2pro/rdc_zmq/{mod,chain,camera,crypto,protocol,shots,teardown,telemetry,worker,tests}.rs` | 6398 → 6404 |
| `src/ui/video.rs` | `src/launch_monitor/mlm2pro/ui/alignment_window/{mod,layout,overlay,pumps,tiles,wizard}.rs`, `src/ui/{replay_browser,video_tiles}.rs` | 3146 → 3109 |
| `src/video.rs` | `src/video/{mod,ffmpeg,pump,timeline}.rs` | 1601 → 2222 |

New shared module: `src/ble/` and `src/launch_monitor/mlm2pro/filter.rs`, formerly `src/ble_common.rs` (merged discovery matching + GATT write fallback helpers
previously duplicated in `bluetooth.rs`/`native_ble.rs`). Wire-protocol invariants verified
intact across all splits: every GATT/command/event ID, port, Z85 alphabet, CurveZMQ box
prefixes/nonces, ZMTP constants, teardown budgets, AES IVs, `MS_TO_MPH = 2.2375`, 350 ms club
merge window, 2 s/6 s keepalive/watchdog, 7-byte BLE commands, 18-byte InitialParameters.

Test inventory: baseline 241 static `#[test]` fns → HEAD 309 (335 runtime) → **this QA session
352 runtime** (+17 new, §4.2).

### 2.1 Risk matrix — documented gap remediations (GAP-xx)

Risk = probability × impact that the refactor *changed* verified behavior for the worse.
"Tests" lists the tests pinning the invariant (existing = shipped in HEAD; new = added this QA).

| Previous code (baseline) | Refactored code | Behavioral delta | Risk | Edge cases / failure modes | Tests |
|---|---|---|---|---|---|
| `rdc_zmq.rs::handle_inbound` — shot events `9043/9044/9046/9047` logged as unknown | `launch_monitor/mlm2pro/rdc_zmq/shots.rs` + `chain.rs` (GAP-01) | Full FW 4.x shot/club parsing, m/s→mph (`round1(v*2.2375)`), `ValidShotParams`/`BallSpeed>0` gate, 350 ms club merge + 2 s `recent_club`, dry-swing never forwarded | High | `9044` with/without inline club; `9046` late/never; duplicate shots (displaced flush); dry swing; invalid/NaN/Inf speeds; `Data` as object vs JSON string | existing: `parse_and_convert_fw4_shot_parameters_and_club_merge`, `dry_swing_9047_…`, `displaced_pending_shot_is_flushed_immediately_not_dropped`; **new: TC-E2E01** (full pipeline over wire) |
| `native_ble.rs` CoAP `/dh` sent Z85 pubkey; `kms.rs` ignored status byte, fixed msg_id, 5 s timeout, 0 retries | `launch_monitor/mlm2pro/kms/coap.rs` + `launch_monitor/mlm2pro/native_ble/handover.rs` (GAP-02) | `/dh` field 1 = KMS `commKey` (44-char B64); CoAP class `2.xx` + RST checks; random non-zero msg_id; `10×` retry + 1 s delays + 1 s settle | High | 4.xx/5.xx responses; RST; garbage/short frames; empty comm_key/dh_data/partner_id short-circuit; **per-attempt timeout later changed to 2.5 s → DEF-01** | existing: `coap_post_roundtrip_encoding`, `decode_coap_payload_rejects_error_status_codes_and_rst`, `coap_dh_retry_helper_succeeds_after_failures_and_passes_partner_id`, `coap_upload_short_circuits_on_invalid_argument`; **new: TC-E2E02** (repair ladder over wire) |
| `4029 GetCommunicationKey` used `DEMO_PARTNER_ID` | `kms::static_partner_id()` + `protocol.rs::comm_key_partner_body` (GAP-03) | Local connect commands (`4029`, `serial2_<pid>`) use STATIC id; KMS/CoAP/`10001` keep DEMO id; both AES-obfuscated hex | Critical | Wrong id ⇒ device returns `Z`×43+`=` placeholder; plaintext literal removed from `native_ble` | existing: `static_partner_id_decrypts_to_distinct_uuid`, `build_v2_serial_cmd_uses_static_partner_id_not_demo`, `comm_key_data_uses_static_partner_id_not_demo`; **new: TC-E2E01** (asserts both ids on the wire) |
| No `in_session`/`triggered` tracking; no auto re-arm; `is_device_armed` never cleared on `Code 200` | `chain.rs::rf1d_auto_rearm`, `worker.rs::handle_device_disarmed`, `open_connect/client.rs` (GAP-04) | `DeviceParams.State` 4/5 reconciliation; `2008` while `triggered && in_session && !user_disarmed && READY && !halted` ⇒ re-enqueue `10004`; explicit `disarm()` suppresses re-arm; GSPro `Code 200` clears armed flag | Critical | Re-arm storms; user-disarm vs auto-disarm; pending GS start suppression; `halted` chain | existing: `rf1d_auto_rearm_on_2008_after_shot_and_respects_user_disarm`, `code_200_clears_is_device_armed`, `device_disarmed_fires_pending_gs_start_once_and_suppresses_rf1d_rearm`; **new: TC-E2E01** |
| `disconnect()` fire-and-forget; BLE dropped mid-teardown; GUI exit dropped runtime; headless double-disconnect | `disconnect_and_wait` + `teardown.rs` + `main.rs` join (GAP-05) | Ordered teardown: `10005`→ack`2008` (3 s) → `10003`×3 awaiting `9042` (3 s/attempt, 1 s pause) → `1003` → 1 s flush → `POPOPO`; `halt_disconnect` ⇒ `POPOPO` only; `connect()` awaits prior teardown ≤5 s; GUI/headless join backend ≤35 s before runtime drop | Critical | Unacked EndSession ⇒ force-disarm recovery; teardown during halt; reconnect race; window close during teardown | existing: `teardown_packets_have_exact_ids_and_empty_data`, `teardown_plan_skips_endsession_on_halt_disconnect_and_orders_normal_exit`, `unacked_endsession_forces_disarm_recovery_before_disconnect_device`, `disconnect_and_wait_returns_immediately_when_not_connected`, `backend_shutdown_join_completes_within_timeout`; **new: TC-E2E01/TC-E2E03** |
| Chain dispatch: `MLMCommandFailed` `continue` before halt; `10008` waited 2 s×3; `9041` numeric missing; 2 s step timeout; pre-auth `10004`; dead `Status` branch advanced | `chain.rs` stage machine + `worker.rs` unified dispatch (GAP-06) | Per-stage timeouts 5 s/15 s/10 s; `10008` fire-and-forget; numeric+name event resolution; `9034` in Auth ⇒ repair, in CommKey/Start ⇒ halt; ARM queued pre-READY (`ARM_QUEUE_GRACE` 8 s); unsolicited JSON never advances | High | `9034` by id vs name; `SessionStartFailed`-style negative names; SystemBusy `Status 8` retry budget; queued ARM at every stage | existing: `mlm_command_failed_by_event_name_or_id_does_not_advance_auth_and_preserves_armed`, `session_started_9041_numeric_advances_to_ready`, `request_arm_in_stage_idle_queues_instead_of_sending`, `stage_timeouts_match_native_spec`, `auth_correlated_reply_honours_missing_and_nonzero_status`, `arm_grace_never_fires_pre_auth_and_send_arm_preserves_last_cmd_and_seq`; **new: TC-E2E01/02** |
| Single pre-connect CoAP attempt; permanent halt on `10001` failure | `chain.rs::run_auth_repair` ladder (GAP-07) | `Cached` → CoAP `/cert`+`/dh` repair → resend; → `CachedAfterCoapRepair` → fresh KMS fetch (needs serial from `2006` or cache) → CoAP → resend; → `FreshKmsAfterCoap` ⇒ exhaust+halt | High | Repair with/without serial; CoAP budget exhaustion; deferred-KMS wait for `2006`; creds mutation during repair | existing: `auth_phase_ladder_transitions_in_order`, `deferred_kms_waits_for_2006_serial_before_exhaustion`; **new: TC-E2E02** (CoAP repair + resend over wire) |
| `connect_rhost().await` blocked BLE notification loop | `launch_monitor/mlm2pro/native_ble/handover.rs` spawn + single-flight guard (GAP-08) | Handover runs off the GATT task; `rhost_connecting` flag dedupes concurrent spawns; released on cancel | High | Duplicate `ChangeWifiOk`+`ClientIpAddress`; cancel mid-connect | existing: `rhost_connecting_guard_deduplicates_concurrent_spawns`, `cancelled_rhost_connect_releases_the_single_flight_flag` |
| `:53560`/`:32501` gated on `Some(serial)` | `launch_monitor/mlm2pro/native_ble/handover.rs` probe outside serial gate (GAP-09) | Z85 bootstrap works without serial; KMS deferred until `2006 DeviceParams` delivers serial | High | `BlueZ 5.50` name; `Z`×43+`=` serial; `DeviceIpOverride` removed (LIVE-03) | existing: `resolve_connect_ip_never_invents_an_address`, `reconnect_route_distinguishes_provision_manual_and_no_serial` |
| Decrypt replaced whole message (dropped `EventName`/`EventNumber`); BLE key tried before static key | `launch_monitor/mlm2pro/rdc_zmq/crypto.rs::decrypt_inbound_envelope` (GAP-10) | Outer fields preserved; `Data` replaced; key order: static comm key → chain comm key → cached → BLE key; null/missing `IsEncrypted` passthrough | High | Encrypted shots; wrong keys; envelope without `Data` | existing: `decrypt_inbound_envelope_preserves_outer_fields_and_passthrough_null` |
| `10008`/`10021` sent pre-auth; club passed verbatim (`"DR"`) | `chain.rs` stash + `map_gspro_club_to_rapsodo` (GAP-11) | Session/club sync stashed until `READY`, flushed once; clubs mapped to Rapsodo codes | High | Sync before ready; `"DR"`/empty; multiple syncs (last wins) | existing: `session_and_club_info_stashed_before_ready_and_club_dr_maps_to_d`, `complete_session_ready_sets_in_session_and_flushes_all_pending_commands`; **new: TC-E2E01** (ordering on wire) |
| `AUTH_SETTLE_DELAY` 500 ms | `protocol.rs` 1500 ms (GAP-12) | 1.5 s between `6000` and `4029` (native `1.0 s`+`0.5 s`) | Low | Fast reconnects; timestamped commands | existing: `stage_timeouts_match_native_spec`, `sentinels_and_timing_are_unchanged` |
| `CurveDealer` bare TcpStream; case-sensitive `Socket-Type` | `launch_monitor/mlm2pro/curvezmq/handshake.rs` + `dealer.rs` (GAP-13) | Keepalive 1/1/3, `TCP_NODELAY`, 5 s write timeouts, case-insensitive metadata | Medium | Lossy links; slow handshake; odd-case peers | existing: `connect_with_keys_sets_tcp_nodelay`, `ready_socket_type_matches_case_insensitively`, `curve_dealer_full_handshake_and_echo` |
| ZMTP `SoCket-Type` typo; no 10 ms settle; no 41 B stride check | `launch_monitor/mlm2pro/kms/zmtp_key.rs` (GAP-14) | Correct key, 10 ms post-connect sleep, `[40]==0` stride validation, ERROR command handling | Medium | Firmware stride change; ZMTP errors | existing: `zmtp_ready_body_has_exact_socket_type_key`, `decode_server_key_reply_checks_41_byte_nul_stride`, `fetch_curve_server_key_answers_ping_and_decodes_reply`, `fetch_curve_server_key_reports_error_command_in_reply_loop` |
| CCC subscription after key writes; 6 CCCs; no timeouts; AP mode unused | `launch_monitor/mlm2pro/native_ble/handshake.rs` + `gatt.rs` (GAP-15) | 4 verified CCCs subscribed before auth/key writes; 15 s enc/activation timeouts; no AP fallback address; per-op GATT timeouts | Medium | Missed auth-fail alerts; stuck BlueZ ops | existing: `native_subscribe_uuids_matches_four_verified_cccs`, `resolve_connect_ip_never_invents_an_address`; **new gap-fill: provisioning serial tests (§4.2)** |
| `WifiScanAssembler::push_chunk` dropped empty SSID lines | `launch_monitor/mlm2pro/native_crypto.rs` (GAP-16) | Pair alignment preserved for hidden SSIDs; legacy comma parser fixed too | Medium | `\n-65\n` hidden AP; first-chunk hidden SSID | existing: `wifi_scan_hidden_ssid_preserves_pair_alignment`, `wifi_scan_first_chunk_hidden_ssid_and_legacy_hidden_ssid` |
| `10008` hardcoded `BallType=0`/`SessionType=0` | `protocol.rs::normalize_ball_type` (GAP-17) | User ball/session types sent; `6 → 2` Chrome remap | Low | BallType 6; out-of-range values | existing: `normalize_ball_type_remaps_6_to_2`, `session_info_packet_is_encrypted_with_session_fields` |
| Warning/lifecycle events unhandled; no wakeup | `chain.rs`/`worker.rs` (GAP-18) | `2021/2022/2023` warnings, `2024/2001` halt+disconnect, `2025` sleep ⇒ `10006` before `10004` | Medium | Sleep+arm race; power-off mid-session | existing: `sleep_2025_prepends_10006_wakeup_before_10004_arm`, `power_off_2024_sets_halt_disconnect`; **new: TC-E2E03** (power-off halt over wire) |
| `is_complete()` omitted `dh_data`; `try_read/try_write` lock wrapper | `settings.rs` + `launch_monitor/mlm2pro/kms/mod.rs` (GAP-19) | All four fields required; **baseline already had the fix**; `KmsSettingsStore` trait deleted as dead code (see DEF-19) | Low | Legacy cache entries missing `dh_data` | existing: `kms_credentials_is_complete_requires_all_four_fields`, `cached_credentials_completeness` |
| `connections.arm` `.as_bool()`; blocking WebAPI/reconnect in notif loop | `launch_monitor/mlm2pro/rhost.rs::parse_arm_flag` + spawned tasks (GAP-20; **baseline already fixed**) | Integer `0/1` accepted; fetch/reconnect off the GATT task | Low | Integer arm flags | existing: `parse_arm_flag_accepts_bool_and_integer` |
| Plaintext `STATIC_PARTNER_ID`; raw CommKey/token logging | `kms` obfuscated consts + `logger::redact_secret` + redaction on all log paths (GAP-21) | Secrets masked (`<redacted len=N>`); hex blobs length-only; `redact_secrets_str` masks secret-bearing JSON fields | Medium | VerboseDiagnostics on; error strings | existing: `redact_secret_masks_tokens_and_keys`, `redact_secret_masks_non_empty_values`, `redaction_masks_secret_bearing_fields`, `invalid_user_token_error_never_leaks_secret_text`; **new gap-fill: web_api TC-INT04** |

### 2.2 Risk matrix — UNDOCUMENTED deltas (not covered by GAP-xx/LIVE-xx)

These are the refactor's other behavioral changes, found by line-level diff review. Severity
drives the defect log (§6.4); each maps to a test or an explicit review item.

| # | Area | Previous → Refactored | Delta | Risk | Linked |
|---|---|---|---|---|---|
| U01 | `putting.rs:222` | bind `0.0.0.0:{port}` → `127.0.0.1:{port}` | Listening scope narrowed; external LAN putting clients can no longer reach `:8888` **[now: `0.0.0.0` restored, §7]** | **High** (behavior change, undocumented) | DEF-03; TC-INT03 pins loopback function |
| U02 | `launch_monitor/mlm2pro/kms/coap.rs:21` | `COAP_TIMEOUT` 15 s → 2.5 s | Per-attempt CoAP reply window shrunk 6× vs GAP-02 spec (10× budget kept ≤60 s handover) **[now: 15 s restored, capped before connect, §7]** | **Medium** | DEF-01; TC-E2E02 exercises retry ladder |
| U03 | `Cargo.toml:9` | eframe `web_screen_reader` feature dropped | Screen-reader integration disabled (desktop AT-SPI via `accesskit` retained) **[now: feature listed again, §7]** | Medium | DEF-02; TC-GUI12 checks AT-SPI exposure |
| U04 | `launch_monitor/mlm2pro/bluetooth.rs:935-1000` | heartbeat resubscribe cycle ~240 s → 120 s (monotonic clock; abort-previous restart) | Resubscribe every 120 s of silence now (matches verified-matrix claim); clock-jump safe | Low | Review; TC-GUI08 observes stability |
| U05 | `launch_monitor/mlm2pro/bluetooth.rs:617,646-651` | WRITE_RESPONSE: unbounded spawn → bounded `mpsc(16)` sequential worker | 17+ queued responses dropped (logged) under burst; head-of-line blocking behind 15 s WebAPI fetch **[now: queue 64, auth detached, §7]** | Medium | DEF-05 |
| U06 | `ble_common.rs:25-30,29-67`, now `ble/filter.rs` + `launch_monitor/mlm2pro/filter.rs` | discovery matching: bare `"BlueZ "` names no longer match without service UUID/known-id; `KnownBluetoothIDs` now matches platform id; case-insensitive; `MLM2_BT_` rejection extended; 5 s props-read timeout | Scan-filter semantics changed for both BLE managers **[now: ranked matching, `BlueZ*` last resort, §7]** | Medium | DEF-06; existing `ble_common` tests ×4 |
| U07 | `ui/settings.rs:810` | Save path: whole-draft → whitelist `merge_settings_draft` | New/out-of-page fields silently dropped on Save unless added to whitelist; Restore Defaults now 2-click + credential-preserving | Medium | DEF-07; TC-GUI05/06 |
| U08 | `backend.rs:379-393` | Shutdown disconnected both managers → only active-mode manager (+ RTSP pump kill, inflight-disconnect join) | Stale other-manager connection can survive teardown **[now: both disconnected, concurrently, §7]** | Medium | DEF-08; TC-CLI05 |
| U09 | `backend.rs:53-98` | headless no longer auto-starts GSPro/relay/putting/update-check; `--disconnect-only` implies headless & starts no background tasks; shot-store load `spawn_blocking` + skipped for disconnect-only | CLI behavior changes; exit codes now 0/1 from `driver_ok && shutdown_ok`; timed-out driver aborted **[now: headless starts GSPro, relay and putting again, §7]** | Medium | TC-CLI01..05 |
| U10 | `logger.rs:29-32,96-103` | per-line open → long-lived `BufWriter` (flush/line, lazy reopen) + `snapshot_arc` revision cache; poison recovery | `appLog.log` held open process-wide (Windows lock risk); console cache invalidation via `revision()` | Low | DEF-10; TC-GUI09 |
| U11 | `state.rs` | `UiState` collections → `Arc` snapshots (O(1)); poison-tolerant `lock_ui`; `shot_store_io` mutex; `MAX_IN_MEMORY_SHOTS=500`; `reserve_shot_id` (in-memory lists, unbounded suffix loop); snackbar expiry | Shot list capped at 500 in memory; disk I/O serialized (head-of-line blocking possible); corrupt-state propagation on poison | Low | existing state tests ×3; TC-INT01 |
| U12 | `settings.rs:516-580,583-621` | atomic temp+rename writes (0600 Unix); corrupt file backed up `Settings.json.corrupt-<ts>` + defaults + snackbar; encrypt failure now **fatal** (was plaintext fallback); corrupt `enc:` → `""`; macOS bundle guard; unique writability probe | Save failures are all-or-nothing; orphan `.Settings.json.tmp.*` possible if killed mid-write; existing world-readable Settings.json becomes 0600 | Medium | DEF-11; **new: `save_settings_fails_loudly_on_unwritable_dir`** |
| U13 | `launch_monitor/mlm2pro/rhost.rs:965-1030` | displaced first shot within 350 ms: silently dropped → flushed immediately club-less; 2001/9026 hard-cancel sibling tasks; writer `shutdown()`; monotonic watchdog; `connect_lock`; pending cleared on teardown | Rapid consecutive shots now emit 2 OpenConnect shots where baseline emitted 1 | Medium | DEF-14; existing `rapid_second_shot_flushes_displaced_first_shot_and_disconnect_clears_pending` |
| U14 | `launch_monitor/mlm2pro/native_crypto.rs:198` | `{"rapsodokey": null}` → whole-map JSON (baseline) → `Ok(None)` | Envelope semantics flip for explicit-null keys | Low | existing extended `rhost_encrypted_envelope` test |
| U15 | `launch_monitor/mlm2pro/file_transfer.rs:53-58` | 256 MiB / 8192-chunk caps; `StopTransfer` on **all** error paths; atomic `.part`+rename downloads; `extract_chunk_parts` 1-frame only when `last && crc==0`; `safe_cache_file_name` cross-platform + reserved stems; symlink-safe rotation | New hard-fail modes for >256 MiB clips; stricter frame acceptance **[now: same 1-frame rule, see protocol ref 04 §3.5, §7]** | Medium | DEF-16; existing file_transfer tests ×14 |
| U16 | `open_connect/protocol.rs:10` + `client.rs:19,106,271` | naive `\n` splitter → `JsonObjectFramer` (brace/string aware, 64 KiB cap, overflow recovery); writer channel unbounded → `mpsc(64)` + keepalive drop-on-full; `CONNECT_TIMEOUT` 2 s; TCP keepalive/nodelay; `MAX_RELAY_CLIENTS` 16 | Receive path strictly more correct; >64 KiB single JSON objects dropped; backpressure now visible | Medium | existing framer tests ×6 + relay test |
| U17 | `launch_monitor/mlm2pro/rdc_zmq/protocol.rs:219,386` | `build_session_info_packet` 8 positional args → `SessionInfoParams` struct | Source-breaking for external callers; in-tree updated; `normalize_ball_type` preserved inside | Low | DEF-18 |
| U18 | `launch_monitor/mlm2pro/curvezmq/dealer.rs:271-292` | server nonce advanced **before** AEAD verify → **after** | Genuine security fix: tampered frames can no longer poison the nonce window | — (fix) | existing `tampered_ciphertext_does_not_advance_server_nonce`; **new: multipart cap tests ×2** |
| U19 | `putting_tracker/camera.rs:375-397` | inline format ranking → pure `select_best_format`; priority order differs from baseline tuple | Edge-case camera format choice can differ (bounds 320×240..1280×720, ≥30 fps, MJPEG>YUYV) | Low | existing format tests ×2 |
| U20 | `launch_monitor/mlm2pro/alignment/tilt.rs:283` + `launch_monitor/mlm2pro/ui/alignment_window/wizard.rs:57` | `commit` → `commit_sample(sample, seq, now)` with wire-`seq` dedup + non-finite filter | Repeated-seq tilt samples dropped (display-only) | Low | existing `stabilizer_commit_sample_deduplicates_repeated_wire_seq` |
| U21 | `ui/mod.rs` + `ui/home.rs` | toolbar de-emoji; zoom-on-change only; putting-cam Focus; live-video close sends `StopAllCameraStreams`; exit uses `stop_nonblocking`; hero "Last Shot" = persisted newest (was oldest session shot); CSV export = persisted shots when non-empty; Side Spin unit `°`→`rpm` | User-visible fixes/improvements; exit no longer blocks on tracker teardown | Low | TC-GUI01..11 |
| U22 | `ui/replay_player.rs` | shared `ReplayPlayer` engine; timeline doesn't advance while pump starting; EOF ⇒ restart-from-zero; paused frame-step preview; pause keeps decoders | Replay behavior changes (both surfaces share the engine) | Low | existing replay tests ×4 |
| U23 | `video/pump.rs` | ffmpeg stderr drained continuously into 1024-ring (baseline read once after exit — pipe-fill deadlock risk); per-run status isolation; queue `pop_front`; zero-dim rejection; non-finite speed ignored; Unix exec-bit filter for ffmpeg discovery | Deadlock fix + validation hardening | Low | existing pump tests ×21 |
| U24 | `updates.rs:28-70` | prerelease/draft filtering; full-scan max-semver selection (baseline aborted on first non-newer tag); `v`/build-metadata stripping | Out-of-order release lists no longer hide updates; `-`-tags permanently invisible | Low | existing `select_best_update_skips_drafts_prereleases_and_out_of_order_tags` |
| U25 | `launch_monitor/mlm2pro/web_api.rs:12-23,56-75` | HTTPS-only enforcement; trailing-slash join; shared pooled client (15 s timeout) | `http://`/custom-scheme base URLs now silently fail (logged) | Low | **new: TC-INT04** |
| U26 | `main.rs:76-127` | CLI validation: `--timeout 0` rejected; arm/disarm/timeout require `--headless`; `--disconnect-only` implies headless | Stricter CLI (baseline silently ignored) | Low | existing `cli_arg_parsing_validates_flags_and_timeout`; TC-CLI01..03 |
| U27 | `shot_store.rs:284-340` + `state.rs` | atomic meta writes; clip-name sanitization + rollback; `shot_video_path` traversal rejection; shot-id reservation moved to `state.rs reserve_shot_id` (in-memory lists, unbounded suffix loop — never returns an id already in use, so it can never overwrite a saved shot) | Legacy meta with separator-containing clip names now resolve to `None` (unreplayable, safe) | Low | `reserve_shot_id_never_returns_an_id_already_in_use` (state.rs); existing shot-store tests ×9 |
| U28 | `launch_monitor/mlm2pro/kms/mod.rs` | `KmsSettingsStore` trait + `get_or_fetch_*` removed (zero callers, `#[allow(dead_code)]` in baseline) | GAP-19 fix path diverged (deleted instead of lock swap); safe dead-code removal | Low | DEF-19 |
| U29 | `launch_monitor/mlm2pro/rdc_zmq/mod.rs:132` | `MAX_CONCURRENT_FILE_TRANSFERS=2` semaphore for `9012` clip downloads | New throttling (baseline unbounded spawns) | Low | Review; live-deferred TC-DEF06 |
| U30 | `logger.rs:158` + `launch_monitor/mlm2pro/bluetooth.rs` | `redact_secret` format `*** (len=N)` → `<redacted len=N>` / `<empty>` | Log-format change (tests re-targeted) | Low | existing redaction tests |

---

## 3. Complete Application Function Inventory

Verification method tags: **AU** = Automated Unit, **AI** = Automated Integration (loopback/temp-dir),
**AG** = Automated/Interactive Offline GUI/CLI, **DEF** = `DEFERRED (LIVE HARDWARE REQUIRED)`.

### 3.1 Startup, CLI, config, logging

| Function | Location | Method |
|---|---|---|
| CLI parse/validate (`--headless/--timeout/--arm/--disarm/--disconnect-only/-h`) | `main.rs:76-127` | AU (`cli_arg_parsing_validates_flags_and_timeout`) + AG (TC-CLI01..03) |
| Headless driver (connect flow, timeout, arm/disarm scheduling, exit codes) | `main.rs:135-241` | AG (TC-CLI04/05; offline device present in BlueZ cache but powered off ⇒ clean timeout path) |
| GUI bootstrap + shutdown join (35 s budget) **[now: 55 s limit]** | `main.rs:243-330` | AU (`backend_shutdown_join_completes_within_timeout`) + AG (TC-GUI10) |
| Settings schema/defaults/PascalCase keys (`Settings.json`) | `settings.rs` | AU ×18 + AI (TC-INT01 persistence) + AG (TC-GUI05/06) |
| Atomic save, encrypt-at-rest (`WifiPassword`, `KmsCache.*`, `WebApiToken`), corrupt backup, plaintext auto-upgrade | `settings.rs:377-630` | AU ×18 (incl. **new** `save_settings_fails_loudly_on_unwritable_dir`) |
| Data-dir resolution (exe dir → config dir → cwd; macOS bundle guard) | `settings.rs:462-510` | AU (`macos_app_bundle_dir_detection`) + AG (isolation via temp-dir binary copies) |
| Log rotation (overwrite/backup/append), snapshot cache, redaction | `logger.rs` | AU ×5 + AG (TC-GUI09 log inspection) |
| Update check (GitHub releases, semver, draft/prerelease filtering) | `updates.rs` | AU ×2; live fetch DEFERRED (network, not hardware) |
| WebAPI token fetch (https-only, Secret header, expiry parse) | `launch_monitor/mlm2pro/web_api.rs` | AU ×2 + AI (TC-INT04); live token DEFERRED |

### 3.2 3rd-party BLE path (FW 3.x / legacy)

| Function | Location | Method |
|---|---|---|
| Discovery matching (service UUID / name filter / known ids; `MLM2_BT_` rejection) | `ble/{filter,scan}.rs`, `launch_monitor/mlm2pro/filter.rs` | AU ×4 |
| Adapter enumeration, scan, connect w/ timeouts + generation tokens | `launch_monitor/mlm2pro/bluetooth.rs:156-450` | Review + AG (TC-GUI08 offline scan); DEF live connect |
| GATT setup: AUTH (38 B), InitialParameters (18 B ×2 @200 ms), subscriptions, WriteType fallback | `launch_monitor/mlm2pro/bluetooth.rs`, `launch_monitor/mlm2pro/crypto.rs:74-140` | AU (`aes_roundtrip_and_auth_packet`, `initial_parameters_bytes_match_csharp`, `arm_and_disarm_command_bytes_match_protocol`, **new** `extract_key_rejects_padded_and_wrong_header_requests`) |
| Measurement decode (16 B LE, /10×2.2375, spin derivation, smash factor) | `measurement.rs:43-140` | AU ×3 + **new** `parse_measurement_bounds_and_extremes` |
| Heartbeat 2 s tick / 120 s watchdog resubscribe / abort-restart | `launch_monitor/mlm2pro/bluetooth.rs:935-1000` | Review (U04); DEF live FW 3.x heartbeat |
| WRITE_RESPONSE bounded worker (16) **[now: 64]** | `launch_monitor/mlm2pro/bluetooth.rs:617-660` | Review (DEF-05); DEF live burst |
| Arm/Disarm 7-byte commands, is_armed semantics | `launch_monitor/mlm2pro/bluetooth.rs:1043-1075` | AU + DEF live |
| RHost FW 3.x UDP `:6023`/TCP `:6024` framing, keepalive/watchdog, shot/club events, 350 ms merge, displaced flush | `launch_monitor/mlm2pro/rhost.rs` | AU ×5 (parser, envelope, arm flag, conversions, displaced shot) |
| Session teardown on 2001/9026/disconnect (task abort, pending cleared) | `launch_monitor/mlm2pro/rhost.rs:670-720` | AU (displaced test) + DEF live |

### 3.3 Native Wi-Fi / FW 4.x path

| Function | Location | Method |
|---|---|---|
| Native BLE UUIDs, 4-CCC subscription set, per-op GATT timeouts | `launch_monitor/mlm2pro/native_ble/gatt.rs` | AU ×3 (`native_subscribe_uuids_…`, `searching_guard_…`, + provisioning **new** ×2) |
| Handshake: key exchange (32 B + 33 B), `rapsodo\0`, activation, 15 s timeouts, no AP fallback address | `launch_monitor/mlm2pro/native_ble/handshake.rs` | AU (`resolve_connect_ip_never_invents_an_address`) + DEF live |
| Wi-Fi provisioning: 113 B v2 / 96 B legacy credential encoders, `AddSalt`, `CLIENT` switch, ATT `0x0e` tolerance | `launch_monitor/mlm2pro/native_crypto.rs:285-378` | AU ×2 (`wifi_credentials_…`) |
| Wi-Fi scan assembly (paging, hidden-SSID alignment, legacy parser) | `launch_monitor/mlm2pro/native_crypto.rs:560-660` | AU ×3 |
| Notification parsers (VersionAndBattery, DevConn, InfoAlerts, ClientIpAddress 4 B/20 B, SignalStrength) | `launch_monitor/mlm2pro/native_crypto.rs:380-560` | AU ×2 |
| KMS 3-step HTTPS (`/auth`, `/device`, `/session`), serial strip, `CachedKmsCredentials` | `launch_monitor/mlm2pro/kms/cloud.rs`, `launch_monitor/mlm2pro/kms/mod.rs` | AU ×4; live KMS DEFERRED |
| CoAP `/cert`+`/dh` bootstrap (retry ladder, status/RST checks) | `launch_monitor/mlm2pro/kms/coap.rs` | AU ×5 + AI (TC-E2E02) |
| ZMTP `:53560` server-key fetch (41 B stride, 10 ms settle, ERROR handling) | `launch_monitor/mlm2pro/kms/zmtp_key.rs` | AU ×4 + loopback server test |
| CurveZMQ DEALER: Z85, ZMTP framing, CURVE handshake, MESSAGE boxes, PING/PONG, nonce window, multipart caps | `launch_monitor/mlm2pro/curvezmq/*` | AU/AI ×16 + **new** multipart cap tests ×2 + TC-E2E01 (real handshake) |
| mDNS recovery (`_RapsodoDevice.local.` query/parse, label/hop limits) | `launch_monitor/mlm2pro/native_ble/mdns.rs` | AU ×4 |
| Handover orchestration (`:53560` outside serial gate, single-flight, spawn off GATT, AP provisioning gate LIVE-01) | `launch_monitor/mlm2pro/native_ble/handover.rs`, `mod.rs` | AU ×6 + DEF live |
| RDC chain: stages, timeouts, auth ladder, ARM gating, wakeup, sleep/power-off, telemetry, deferred KMS | `launch_monitor/mlm2pro/rdc_zmq/chain.rs` | AU ×30 + AI (TC-E2E01/02/03) |
| RDC protocol: envelopes, command IDs/names, sentinels, TS format, redaction, preview | `launch_monitor/mlm2pro/rdc_zmq/protocol.rs` | AU ×14 |
| RDC crypto: AES-256-CBC + PKCS7 under comm key, `RDC_AES_IV`, `RDC_TS_FORMAT`, `RDC_ENCRYPT` opt-in | `launch_monitor/mlm2pro/rdc_zmq/crypto.rs` | AU ×5 |
| RDC shots: parse/validate/merge/emit, dry swing, trace synthesis, smash factor | `launch_monitor/mlm2pro/rdc_zmq/shots.rs` | AU ×4 + TC-E2E01 |
| RDC teardown: step planning, EndSession retry/followup, ack predicates | `launch_monitor/mlm2pro/rdc_zmq/teardown.rs` | AU ×6 + TC-E2E01/03 |
| RDC telemetry/camera state | `launch_monitor/mlm2pro/rdc_zmq/telemetry.rs`, `camera.rs` | AU ×6 |
| RDC worker: connect/disconnect_and_wait, sentinel, heartbeat PING, outbox pump, halt handling | `launch_monitor/mlm2pro/rdc_zmq/worker.rs` | AI (TC-E2E01/02/03) — **new coverage** |
| File transfer `ZMQFileTransfer` (`:64646`/`:64660`, CRC32, atomic downloads, caps, cache rotation) | `launch_monitor/mlm2pro/file_transfer.rs` | AU ×14 + DEF live download (TC-DEF06) |

### 3.4 Simulator bridge, putting, video, shots

| Function | Location | Method |
|---|---|---|
| OpenConnect client: connect/2 s timeout, keepalive, writer queue 64, framer 64 KiB, Codes 200/201/203 (203 always disarms and cancels pending re-arms), arm flags, simulator-gone grace (10 s) | `open_connect/client.rs` | AU ×3 + AI (TC-INT02) |
| OpenConnect protocol: shot payload build/validate, SquareGolf spoof, club/handed normalization, shot records | `open_connect/protocol.rs` | AU ×9 + TC-INT02 |
| API relay `:951` (16 clients, queue 64, restart) | `open_connect/relay.rs` | AU ×1 |
| Backend command coordination, mode dispatch, retention gating, inflight-disconnect serialization, shutdown order | `backend.rs` | AU (main.rs join test) + AG (TC-CLI05, TC-GUI10); review U08/U09 |
| SharedContext: snapshot Arcs, shot record/persist/attach-video, user_disarmed lifecycle, snackbars, settings update | `state.rs` | AU ×3 + AI (TC-INT01) |
| Shot store: ids, sanitize, atomic save, pruning, clip attach/rollback, traversal guards | `shot_store.rs` | AU ×10 + **new** ×1 |
| Putting HTTP receiver (external tracker mode only; `:8888`, all interfaces; parse, dispatch, validation, lifecycle) | `putting.rs` | AU ×4 + AI (TC-INT03) |
| Native putting tracker: camera enum/format select, vision (HSV, blob, morphology), state machine (start/finish zones, ghost rejection, HLA sign) | `putting_tracker/*` | AU ×17; camera-open DEFERRED (webcam) |
| Alignment: protocol (10009/10010, RTSP 9000/9001/9045/9053), tilt stabilizer (`commit_sample` dedup), geometry (overflow/NaN guards), wizard texts | `launch_monitor/mlm2pro/alignment/*` | AU ×41; live RTSP DEFERRED |
| Video: ffmpeg resolve/argv, pump lifecycle/stderr ring/queue/timeline, replay engine (EOF, paused preview, speed), layout/overlay/wizard UI math, hardware-decode retry without `-hwaccel` | `video/*`, `launch_monitor/mlm2pro/ui/alignment_window/*`, `ui/video_tiles.rs`, `ui/{replay_player,replay_browser}.rs` | AU ×40+ incl. `file_pump_retries_without_hwaccel_and_remembers` and `clip_retries_without_hwaccel_from_where_frames_stopped` (stub ffmpeg); live RTSP/ffmpeg playback DEFERRED (TC-DEF05/07) |
| CSV export (RFC 4180 + formula neutralization) | `measurement.rs:146` | AU (`csv_escapes_quotes_commas_and_formula_prefixes`) + AG (TC-GUI07 export) |

### 3.5 GUI surfaces (egui)

| Surface | Location | Method |
|---|---|---|
| Window shell, Home/Settings/About pill tabs, toolbar (theme, debug, putting cam, video, update) | `ui/mod.rs` | AG (TC-GUI01..04) |
| Home: hero metrics (latest persisted shot), RSSI/battery tiles, Recent Shots table, CSV export, test-shot hold button | `ui/home.rs` | AG (TC-GUI01/07/08) |
| Settings: nav tree + scroll targets, simulator/launch-monitor/native-wifi/putting/video/application sections, DragValue ranges, live save (draft commits on pointer release), per-setting restore-default buttons in a slot reserved on every row, Undo bar, 2-click restore defaults, Wi-Fi scan/provision controls; ungrouped typed boxes save alone, gone or disabled boxes drop their texts, the question's Save stays off while a text is unusable, Cancel drops the switch that waited, a confirmed switch is not asked twice, restore/undo write on the current settings and the gate's side effect with them | `ui/settings.rs`, `ui/form.rs`, `ui/mod.rs` | AG (TC-GUI05/06/15); AU `ungrouped_fields_save_alone`, `unsaved_question_save_cancel_and_the_confirmed_switch`, `monitor_swap_drops_the_old_monitors_texts`, `boxes_of_gone_modes_drop_their_unsaved_texts`, `undo_of_the_alignment_gate_applies_it`, `restore_hover_shows_the_label_the_control_shows`, `undo_bar_says_how_many_settings_for_many`, `settings_cards_fit_the_window_at_the_minimum_width`, `tree_click_scrolls_to_the_card`; scan/provision DEFERRED (Wi-Fi radio+device) |
| About: README parse/render, Ko-fi texture lazy load | `ui/about.rs` | AG (TC-GUI04) |
| Debug console (cached snapshot, copy/clear) + advanced debug (crypto tools) | `ui/debug.rs` | AG (TC-GUI09) |
| Test-shot panel (defaults, hold-to-send, spoof toggles from live settings) | `ui/test_shot.rs` | AG (TC-GUI08) |
| Putting window (async camera scan, HSV sliders, auto-calib) | `ui/putting_window.rs` | AG partial (window opens; scan DEFERRED webcam) |
| Live video window (dual tiles, wizard pages 1-3, camera gate/backoff, overlays, tilt) | `launch_monitor/mlm2pro/ui/alignment_window/*` | AU ×28 math; AG partial (window opens offline); DEF live RTSP |
| Shot replay window (shared ReplayPlayer, transport, scrub, angle bar) | `ui/replay_browser.rs`, `alignment_window` | AU ×4; AG partial; DEF live clips |
| Last Shot window (big value cards with group accents and Big/Normal, L/R formatting, arrangement + place picking + draggable dividers, customize panel with live preview, drawings with legend and enlarged top-view angles, looping videos, values scroll with a bar when the window is too short) | `ui/last_shot_window/*`, `ui/metric_picker.rs`, `ui/mod.rs` | AU `every_arrangement_and_assignment_fits_every_size` (8 arrangements × assignments × 5 sizes × with/without areas: inside, no overlap, usable minimums), `left_right_formatting_follows_the_drawings`, `no_label_rect_crosses_an_arrow_or_another_label` (VLA -10..70 drawn true, spin axis -90..90 drawn true, top-view enlargement over realistic combinations), `no_measured_value_is_lost_at_any_size` (every measured value visible at 640×480, 960×560, 1280×720, 1920×1080, with and without videos); AG TC-GUI11 |
| Theme: dark/light, accent, zoom sync (70..=200 clamp), status colors (0% battery = danger fix) | `ui/theme.rs` | AU ×2 + AG (TC-GUI03) |

---

## 4. Test Case Specifications

### 4.1 Existing automated suite (shipped in HEAD, re-verified this session)

335 runtime tests at HEAD (352 after this QA). The gap-remediation tests named in the audit
(`.neon-code-gap-report.md`) were all verified present (three were renamed during remediation:
`dry_swing_9047_sets_triggered_clears_recent_club_and_never_forwards_shot`,
`kms_credentials_is_complete_requires_all_four_fields`,
`backend_shutdown_join_completes_within_timeout`). Per-gap test mapping: §2.1/§2.2 tables.

### 4.2 New tests added by this QA session (+17, all green)

#### TC-E2E01 `tc_e2e01_full_fw4_session_lifecycle_over_loopback_curvezmq`
- **File:** `src/launch_monitor/mlm2pro/rdc_zmq/e2e_tests.rs` · **Type:** automated offline E2E · **Runtime:** ~5 s
- **Preconditions:** none (no hardware, no fixed ports; ephemeral loopback port via
  `connect_on_port` seam).
- **Setup:** scripted fake FW 4.x device: real CurveZMQ server handshake (reused
  `curvezmq::tests` harness) + reactive RDC command handler (`6000`→silent, `4029`→`9040`
  CommKey, `10001`→`9039`, `10008`→silent, `10002`→`9041`, `10004`→`2007`, `10005`→`2008`,
  `10003`→`9042`, `POPOPO`→end) + event-injection channel; temp data dir via
  `SharedContext::new_in_dir`.
- **Steps/assertions:**
  1. `connect_on_port` succeeds; device sees `PIPIPI_DR` sentinel; answers `EventID=0`.
  2. Wire order `6000 < 4029 < 10001 < 10002`; `CommandNumber` starts at 1 and strictly increases.
  3. GAP-03: `4029` `Data.PartnerId == kms::static_partner_id()`; `10001` `Data.PartnerId ==
     kms::partner_id()` (demo), `ApiKey/SecretKey` == injected KMS creds, `IsEncrypted=false`
     (GAP-22 plaintext default), PascalCase keys.
  4. `arm()` at READY emits `10004`; device `2007` ⇒ `is_armed()`.
  5. GAP-01: inject `9043` + `9044` (BallSpeed 65 m/s, no club) + `9046` (AttackAngle −2.4,
     ClubPath 1.7) 100 ms later ⇒ exactly one `BackendCommand::SendShot` with `Speed ==
     round1(65×2.2375) == 145.4`, merged `AngleOfAttack == −2.4`, `Path == 1.7`.
  6. GAP-04: inject `2008` ⇒ auto re-arm `10004` emitted; device `2007` ⇒ armed again.
  7. GAP-05: `disconnect_and_wait(30 s)` ⇒ device receives `10005` → `10003` → `1003` →
     `POPOPO` in that order; exactly one `10005`/`10003`; client reports disconnected.
  8. Reconnect: fresh handshake; `CommandNumber` resets to 1; second teardown ends cleanly.
- **Negative/fault coverage:** implicit — any ordering/ID/number regression fails specific
  assertions; server task panics surface as test failures via wait deadlines.
- **Traceability:** GAP-01/03/04/05/06/11/12/17/18/22 + worker-loop integration (new coverage).

#### TC-E2E02 `tc_e2e02_auth_failure_triggers_coap_repair_then_success`
- **File:** `src/launch_monitor/mlm2pro/rdc_zmq/e2e_tests.rs` · **Type:** automated offline E2E · **Runtime:** ~6 s
- **Preconditions:** none. The mock CoAP server uses an ephemeral port injected into the client, so
  the test always runs; it also asserts that the production default is `5683`.
- **Setup:** fake device rejects the first `10001` with `9034 MLMCommandFailed`; mock CoAP UDP
  server answers `2.05 Content` + `"ok"` and records payloads.
- **Steps/assertions:** first `9034` ⇒ chain stays in Auth (GAP-06) and schedules repair
  (GAP-07); CoAP receives `POST /cert` payload `partner;<demo pid>` then `POST /dh` payload
  `<commKey>;<dhData>;<demo pid>` (field 1 = KMS commKey, GAP-02); resent `10001` answered
  `9039` ⇒ `10002` follows; arm + clean teardown complete.
- **Traceability:** GAP-02/06/07 through the real async worker + repair ladder.

#### TC-E2E03 `tc_e2e03_power_off_halts_chain_and_teardown_sends_only_popopo`
- **File:** `src/launch_monitor/mlm2pro/rdc_zmq/e2e_tests.rs` · **Type:** automated offline E2E · **Runtime:** ~3 s
- **Setup:** fake device sends `2024 PowerOff` immediately after `9041`.
- **Steps/assertions:** worker auto-closes; device receives `POPOPO` exactly once and **no**
  `10005`/`10003`/`1003` within a 750 ms grace window; client reports disconnected.
- **Traceability:** GAP-05 `halt_disconnect` + GAP-18 power-off semantics.

#### TC-INT01 `tc_int01_shot_persistence_never_prunes`
- **File:** `src/offline_integration_tests.rs` · **Type:** automated offline integration
- **Steps/assertions:** 3× `record_shot` ⇒ 3 `shots/shot-*` dirs each with `meta.json`;
  `load_shot_store` ⇒ 3 in memory, newest first; more shots + a settings change ⇒ still 4 on
  disk (nothing is ever auto-pruned); explicit `clear_shots(true)` ⇒ 0 on disk.
- **Traceability:** U11/U27 (shot_store_io, unique ids, no automatic deletion) through SharedContext.

#### TC-INT02 `tc_int02_openconnect_bridge_loopback_simulator`
- **File:** `src/offline_integration_tests.rs` · **Type:** automated offline integration
- **Setup:** temp-dir ctx; `gs_pro_ip/port` → loopback mock GSPro (`TcpListener` on ephemeral port).
- **Steps/assertions:** `OpenConnectManager::connect` ⇒ mock accepts, `is_connected()`;
  mock sends `Code 201` + player info ⇒ `BackendCommand::ArmDevice` queued (GAP-04 path);
  `send_shot_data(valid)` ⇒ mock receives JSON with `DeviceId=GSPRO-MLM2PRO`, `ShotNumber=42`,
  `BallData.Speed=145.4/Vla=13.8/Hla=−1.4`, `ClubData.AngleOfAttack=−2.4/Path=1.7`,
  `ShotDataOptions.ContainsBallData/ContainsClubData=true, IsHeartBeat=false`;
  `send_shot_data(speed=0)` ⇒ rejected locally, **no** wire traffic; `disconnect()` ⇒
  `is_connected()==false` and mock observes EOF within 5 s.
- **Traceability:** U16 framer/queue, GAP-04, shot→bridge pipeline (new E2E coverage).

#### TC-INT03 `tc_int03_putting_http_receiver_loopback`
- **File:** `src/offline_integration_tests.rs` · **Type:** automated offline integration
- **Setup:** temp-dir ctx; `use_native_putting=false`, `exe_path` = dummy executable script,
  `putting_port` = ephemeral; `set_gspro_club("PT")`.
- **Steps/assertions:** `enable()` ⇒ `putting_enabled`; HTTP POST
  `{"ballData":{"BallSpeed":"52.5","TotalSpin":800,"LaunchDirection":"-2.5"}}` ⇒ `200 OK` +
  `SendShot` with speed 52.5/hla −2.5/spin 800 and `contains_ball_data && !contains_club_data`
  (string-encoded numbers exercise the tolerant deserializer); POST zero-speed putt ⇒ rejected
  (no `SendShot` among drained commands); `shutdown()` ⇒ port released (rebind succeeds).
- **Negative:** zero-speed validation; `StartPutting` auto-command from `enable()` tolerated
  (drained, not a shot).
- **Traceability:** U01 functional pin; putting dispatch/validation.

#### TC-INT04 `tc_int04_web_api_refuses_cleartext_and_unreachable`
- **File:** `src/offline_integration_tests.rs` · **Type:** automated offline integration
- **Steps/assertions:** `fetch_user_token("http://127.0.0.1:9/", …)` ⇒ `None` + log contains
  "must use https" (no socket opened); `fetch_user_token("https://127.0.0.1:1/", …)` ⇒ `None` +
  logged failure (clean error path, no panic).
- **Traceability:** U25 HTTPS-only enforcement.

#### Unit gap-fills (new `#[test]` fns in existing modules)

| Test | File | Covers |
|---|---|---|
| `extract_key_rejects_padded_and_wrong_header_requests` | `launch_monitor/mlm2pro/crypto.rs` | U-strictness: 39 B padded / 37 B short / corrupted header bytes all rejected (38 B valid header still accepted by existing test) |
| `club_and_handedness_maps_cover_protocol_codes` | `measurement.rs` | GAP-11 mapping table: `DR/dr/""/whitespace → "D"`, trim+upper other clubs, `LEFT/LH → 0`, else `1` |
| `parse_measurement_bounds_and_extremes` | `measurement.rs` | 15 B/0 B rejected; all-zero decodes zeros; `i16::MIN/MAX` + `u16::MAX` extremes stay finite and match `/10×2.2375` formula |
| `ui_scale_clamps_to_the_safe_range` | `settings.rs` | Clamp boundaries 0/69/70/100/199/200/201/`u32::MAX` → 70..=200 |
| `save_settings_fails_loudly_on_unwritable_dir` | `settings.rs` | U12 fault injection: read-only dir ⇒ `Err`, no partial file (Unix) |
| `reserve_shot_id_never_returns_an_id_already_in_use` | `state.rs` | U27: base id, then `-1`, `-2` … unbounded suffixes on collisions; never returns an id already in use |
| `the_home_cards_follow_their_settings` | `ui/mod.rs` | The Home cards follow their settings: default view equals today's, the two lists are independent and in their order, density makes the tiles bigger, collapsed hides the bodies, the top bar hides the cards and shows the chips, and a chip's popup carries the card's complete content |
| `the_collapsed_cards_names_open_their_controls` | `ui/mod.rs` | A collapsed card's name pops up that section's controls — the card's own grid, the same code — under the name; the layout behind never moves and the cards stay collapsed; the X, Escape, a press outside and the name again all close it; another name switches the popup; it holds its size across repaints and works at the minimum window and 150% |
| `the_three_bars_have_one_closed_table_of_words_and_colours` | `status.rs` | The one shared status table: every typed state maps to a fixed, safe phrase and a tone; a link in progress never reads as lost; armed reads armed only while armed |
| `the_three_status_bars_carry_the_shared_table_s_words_and_tones` | `web/tests.rs` | The phone's three status bars carry the shared table's words and tones — the same the desktop banners paint — and the snapshot never re-guesses from driver text |
| `the_phone_s_monitor_buttons_mirror_the_desktop_s_enablement` | `web/tests.rs` | The phone's ARM/DISARM greying mirrors the desktop's and the driver's own enablement conditions, and the page never re-colours a banner from its words |
| `the_phone_keeps_its_own_display_choices_next_to_the_device_look` | `web/tests.rs` | The phone's display choices (which Last Shot values show, order and size; which fields the shot rows show) live in that browser beside its look, with a Reset per list; the computer's lists keep editing the computer and say so |
| `the_status_follows_the_armed_state_however_it_is_confirmed` | `launch_monitor/mlm2pro/rdc_zmq/tests.rs` | A lost `2007` is reconciled by `2006 DeviceParams State` exactly like the ack: the status reads READY/DISARMED from the confirmed state once the session chain is complete and no alignment hold waits; the hold keeps *ALIGN YOUR MLM2PRO* until Start Session (`arm_intents_respect_the_alignment_hold` pins the user-ARM rewrite) |
| `an_unanswered_arm_warns_and_any_confirmation_clears_it` | `launch_monitor/mlm2pro/rdc_zmq/tests.rs` | An ARM the unit never answers raises *ARM NOT CONFIRMED, RESTART THE MLM2PRO* on the first ack-window expiry — message only, the retry ladder sends exactly what it sent before — and `2007`, `2008`, a new session (`9041`), a disarm or a disconnect clears it; a busy reply is an answer and never raises it (`disarm_and_disconnect_clear_the_arm_unconfirmed_warning` pins the monitor-level clears, the phone parity test the shared table's words and tone) |
| `the_home_panels_section_reads_tolerantly` | `settings.rs` | The HomePanels section: unknown and repeated ids drop, a damaged list or density falls back to the default, and what survives writes back as it read |
| `the_bands_stay_inside_the_card_and_apart` + `the_drawing_bands_stay_inside_their_cards` | `ui/last_shot_window/drawings.rs`, `ui/mod.rs` | Every drawing card reserves title, value, legend and picture rects from the real text sizes: inside the card, clear of each other, title never cut, value ≥8 px under the title — checked purely at the card sizes and again on the real window at 640×480…2560×1440; the spin axis's drawn lower end matches its letter for +, − and 0 (`the_spin_tilt_matches_its_letter`) |
| `no_measured_value_is_lost_at_any_size` | `ui/mod.rs` | Last Shot window with every measured value picked (incl. Dynamic Loft, Impact H/V): all tiles visible or scrolled-to with a visible bar at 640×480, 960×560, 1280×720, 1920×1080, with and without videos; a dropped or clipped tile fails |
| `every_arrangement_and_assignment_fits_every_size` | `ui/last_shot_window/layout.rs` | 8 arrangements × every place assignment × 640×480…2560×1440 × with/without video and drawings: slots inside the window, never overlapping, keep their usable minimum — or the window goes values-only for that size |
| `left_right_formatting_follows_the_drawings` | `ui/last_shot_window/cards.rs` | L/R letters on Launch H, Spin Axis, Side Spin ("2.5° L"), zero without a letter; Club Path and Face Angle keep their signs (no local sign source); Side Carry and speeds keep their signs |
| `every_metric_has_an_id_and_can_be_shown` | `ui/shot_metrics.rs` | All 20 MetricIds have a tile in a full shot; no tile without an id |
| `last_shot_layout_roundtrips_and_tolerates_damage` | `settings.rs` | Video.LastShotLayout round trip; damaged file: unknown value name drops only that entry, repeats collapse, bad arrangement/place/ratio fall back, missing values list falls back to defaults, empty list stays empty |
| `serial_validation_rejects_placeholders_and_garbage` | `launch_monitor/mlm2pro/native_ble/provisioning.rs` | GAP-15-adjacent: `Z`×43+`=` placeholder, short/non-alnum/all-Z rejected; valid serials accepted |
| `uninit_sentinel_matches_mlm2_patterns` | `launch_monitor/mlm2pro/native_ble/provisioning.rs` | `MLM2_MLM2_MLM2` + 14 B `MLM2_*` patterns; wrong length/prefix rejected |
| `multipart_frame_cap_rejects_runaway_message` | `launch_monitor/mlm2pro/curvezmq/tests.rs` | U18-adjacent: 65 MORE-flagged frames ⇒ `CurveError::Protocol` (no unbounded buffering) |
| `multipart_byte_cap_rejects_runaway_message` | `launch_monitor/mlm2pro/curvezmq/tests.rs` | 62×70 KB frames (>4 MiB, <64 frames) ⇒ `CurveError::Protocol` |

### 4.3 Testability seams added (documented, strictly non-behavioral)

1. `src/launch_monitor/mlm2pro/curvezmq/mod.rs` — `mod tests` → `pub(crate) mod tests`; `BOX_PREFIX_MSG_CLIENT` →
   `pub(crate)`; harness fns (`accept_curve_handshake`, `read_frame_raw`, `read_n`,
   `write_frame_raw`, `decrypt_server_message`, `read_client_message`, `send_message`,
   `build_ready_body`) and `AcceptedCurve` → `pub(crate)`. Test-only code; zero production impact.
2. **[now: `connect_on_port` is `#[cfg(test)]` and wraps `connect()`, not the reverse; §7]**
   `src/launch_monitor/mlm2pro/rdc_zmq/worker.rs` — `connect()` split into `connect()` (unchanged public signature,
   delegates with `RDC_ZMQ_PORT`) + `pub(crate) connect_on_port(ip, port, …)` carrying the
   byte-identical body. Production behavior unchanged; tests dial an ephemeral port instead of
   binding the fixed `:32501`.
3. `src/main.rs` — `#[cfg(test)] mod offline_integration_tests;` (test-only module).
4. `src/launch_monitor/mlm2pro/rdc_zmq/mod.rs` — `#[cfg(test)] mod e2e_tests;` (test-only module).
5. `src/launch_monitor/mlm2pro/native_ble/provisioning.rs` — new `#[cfg(test)] mod tests` (convention-matching).

No production logic, config keys, IDs, dependencies, or architecture were modified.

### 4.4 Manual offline GUI/CLI test cases (executed in Phase 4 — results in §6.3)

| ID | Case | Steps | Expected |
|---|---|---|---|
| TC-CLI01 | `--help` | run binary with `-h` | usage text, exit 0 |
| TC-CLI02 | unknown arg | `--bogus` | error message, non-zero exit |
| TC-CLI03 | `--timeout 0` / flags without `--headless` | each variant | validation error, non-zero exit (U26) |
| TC-CLI04 | headless offline | `--headless --timeout 8` with device powered off | clean timeout → disconnect → exit 0; no hang/panic; isolated files only in run dir |
| TC-CLI05 | `--disconnect-only` offline | run with device off | clean exit (no background tasks, U09) |
| TC-GUI01 | launch + Home page | kwin virtual session, isolated dir | 1280×720 window, Home renders, status tiles, no panics in log |
| TC-GUI02 | tab navigation | Home → Settings → About → Home | each page renders |
| TC-GUI03 | theme toggle + zoom | toggle Dark/Light; set UI scale out-of-range | theme flips; scale clamps 70..=200 (U21) |
| TC-GUI04 | About page | render README content | parsed README, no per-frame reparse cost |
| TC-GUI05 | settings edit + live save | change a checkbox, menu, slider or DragValue; type in a text box | checkboxes, menus, sliders and numbers save on release; typed boxes offer Save/Cancel and save together; the value persists |
| TC-GUI06 | save/restart persistence | save settings, quit, relaunch in same dir | values persist (Settings.json 0600, PascalCase) |
| TC-GUI07 | CSV export | Recent Shots → export | file written under run dir; header + rows; formula-neutralized |
| TC-GUI08 | scan/connect offline | click scan/connect with device off | status feedback, clean timeout, UI stays responsive, no freeze |
| TC-GUI09 | debug console | open debug, check log lines | redacted secrets, no raw tokens; console updates |
| TC-GUI10 | graceful close | close window | shutdown join runs (≤55 s limit, normally 1-2 s), process exits cleanly |
| TC-GUI11 | window resize/focus | **Required after every UI change, for every window** (main with each page, Sessions, Shot Replay, Alignment & Shot Replays, Putting Cam, OpenConnect Tester, debug console), with stored shots and a playing replay: smallest size → maximized → wide and low → narrow and tall → default size; refocus | content fills the window and nothing is cut off at the sides; replay controls stay visible; the shot table uses the full width and height; back at the default size everything looks as before; no panic in the log. AU: `every_window_fits_its_content_at_any_size` (draws the Settings page with **both** Wi-Fi modes, the Direct Connect hotspot panel included, and **USB mode**, and fails on a card or the scroll content wider than the window although no text is), `replay_controls_stay_in_the_window`, `the_shot_table_scales_with_the_window`, `resizing_back_and_forth_leaves_no_traces` (`ui/mod.rs`), `resizing_keeps_everything_in_the_window` (`ui/replay_browser.rs`), `the_top_bar_never_clips_or_overlaps_down_to_the_minimum_size` (`alignment_window/tests.rs`: the replay window's wrapping top bar and whole-row stats band at 640x560 and wider, both tabs), `the_header_keeps_the_new_shot_pill_inside_the_window` (Last Shot, 640..1300 px). New windows go into `WindowTest::open_all` |
| TC-GUI12 | AT-SPI exposure | `accessibility_tree` while running | window/widgets discoverable (U03 impact check) |

### 4.5 Coverage gaps knowingly accepted (documented, not tested offline)

- btleplug `Manager` has no injectable transport trait; a fake BLE adapter would require a
  production seam beyond the minimal-seam budget. GATT manager state machine verified by review
  + offline CLI runs; live connect DEFERRED.
- KMS HTTPS fetch, GitHub update fetch, real WebAPI token: network-bound, not hardware-bound;
  exercised only up to their pure logic + guard paths.
- ffmpeg subprocess playback, RTSP decode, webcam capture: host-tool/camera dependent; pure
  logic (argv builders, pumps, timeline, vision, state machine) unit-tested.

---

## 5. Live-Hardware Deferred Checklist (`DEFERRED (LIVE HARDWARE REQUIRED)`)

### 5.0 Run these first

These are the paths changed by the fixes in §7 that only hardware can confirm. Turn on
`NativeWifi.VerboseDiagnostics`, and look in `appLog.log` for the quoted text.

| # | Do this | Expect | Covers |
|---|---|---|---|
| L-1 | Power-cycle the device, connect over Native Wi-Fi with cached credentials | `RDC CurveZMQ connected`, then `SESSION READY` within a few seconds. Note whether `CoAP /cert+/dh upload: ok` came first and how long it took | H1 |
| L-2 | Repeat L-1 with UDP 5683 to the device blocked in the host firewall | About 20 s of waiting, `upload not completed ... connecting anyway`, then the RDC connect. If auth now succeeds without the upload, open question `HW2` is answered | H1 |
| L-3 | Still blocked: press Disconnect while `auth repair ladder` is active (only if auth fails in L-2) | Disconnect finishes within about 3 s and the device LED leaves solid blue | M3 |
| L-4 | Arm, disarm, arm again | Armed both times, steady blue LED; one `ARM packet` per press | H2 |
| L-5 | Open the alignment wizard right after pressing Arm, then close it | Impact camera starts, no `ARM packet` while it is open, no `9034`; closing arms the device | H2 |
| L-6 | Let the device go to sleep, wait a minute, then arm | It stays asleep until you arm. Then `10006`, `10004`, armed | H2 |
| L-7 | If any ARM fails: keep the log | Shows whether FW 4.x sends a `Status`, a `9034` or nothing. This decides whether the app-side retries are useful | H2 |
| L-8 | Connect with a Linux PC nearby that is discoverable over Bluetooth | `Found device: MLM2-...`, never the PC | M2 |
| L-9 | 3rd-party BLE mode with an expired app token | Status `3RD PARTY TOKEN EXPIRED, REFRESH IN RAPSODO APP` | M1 |
| L-10 | `--headless --timeout 60 --arm` with GSPro running, hit a ball | Shot reaches GSPro; exit code 0 | M5 |
| L-11 | Quit the app during a live session | Log shows `SessionEnded` and `POPOPO sent`; reconnecting right away works | L1 |
| L-12 | Hit a shot with video download on | The clip plays to the end. A `without its blob frame` error would mean the device does send header-only chunks | L2 |
| L-13 | With new settings (`Require alignment before session` is on by default), connect over Native Wi-Fi | Alignment window opens by itself, status `CONNECTED - ALIGN UNIT`, no `ARM packet`, no `9034`; tilt updates on page 2 while disarmed. `Start Session` closes the window, then two `10010`, then one `ARM packet` about 1 s later | Alignment gate |
| L-14 | As L-13, but close the window with X; then reconnect | Device stays disarmed and the window stays closed; the next connection opens it again | Alignment gate |
| L-15 | Turn the setting off and connect; repeat with `--headless` and the setting on | No window and **no** `ARM packet`: the session stays DISARMED (`session ready - left disarmed...`) until the user ARM or a simulator `201` arms it | Alignment gate / no auto-arm |
| L-16 | With Auto-Connect on, click Disconnect while connected, while searching and while connecting, in both connection modes; wait 60 s; click Connect | Status ends at `DISCONNECTED` and stays there, no `Looking for devices` in the log; Connect works again | User disconnect |
| L-17 | Wi-Fi mode without Wi-Fi settings: click Connect, choose Home Wi-Fi, Scan for Networks, pick one, Save & Connect; repeat with Hotspot, and with Cancel after a scan | Window opens; the scan connects Bluetooth only (`CHOOSE A WI-FI NETWORK`), then lists networks; saving goes on over the same Bluetooth link; `WifiPassword` is `enc:`; Cancel ends at `DISCONNECTED` | Wi-Fi setup window |
| L-18 | Hit 3 shots in Wi-Fi mode, two of them quickly | Log: every `FileTransfer: started` follows the end of the one before, no `chunk index mismatch`; both `angle_1` and `angle_2` per shot; one Shot Replay window that changes to Side by side | Shot videos |
| L-19 | GSPro connected, Wi-Fi mode, split packets on: hit 3 shots, watch GSPro's club data; repeat with the setting off | On: `(ball data, club data follows)` at once, about 2 s later `(club data)` with the same number, GSPro shows it on that shot and counts no extra shot. Off: one packet `(with club data)`, about 2 s after `shot received`. Attack and Path in the table, replay window and `shots.csv` | Split packets |
| L-20 | 3rd-party BLE on Windows, connected: switch the unit off | Within about 2 s of the first failed write one `connection to the device lost`, status `DISCONNECTED`, no more writes to `ef6a028e`; with Auto-Connect it reconnects once the unit is back | Closed GATT handle |
| L-21 | Hit one shot per driver (Native Wi-Fi, 3rd-party BLE; an Omni for the impact position) and compare Last Shot, the shot table and `shots.csv` with the unit's own app for the same shot | Carry/Total/Side Carry/Apex read as plausible yards — the unit reports metres and the conversion is **not confirmed on hardware** — and the 3rd-party BLE carry/total equal the raw payload bytes; Face Angle / Dynamic Loft / Impact H/V appear only where the unit measures them (Omni impact converted from probably-mm to inches); a Fail shot shows no value tiles | All Shot Data |
| L-22 | With a simulator other than GSPro or Pureplay Connect connected (Infinite Tees, Muni Golf, MaxBogey or Pureplay (OpenConnect) with its own switch turned on, or a generic listener with the main switch on), Wi-Fi mode, split packets on: hit 3 shots | Splitting for simulators other than GSPro and Pureplay Connect is **not confirmed** (their docs never mention the club-only second packet): the ball data must arrive at once and the club data must follow in the second packet with the same shot number — **please check the club data arrives** (attack, path, club speed on the shot, in the replay window and in `shots.csv`). A simulator that ignores the second packet loses the club data: turn its switch off and report which simulator | Split packets for every simulator |
| L-23 | Per connection mode (USB, Wi-Fi, 3rd-party Bluetooth) and per simulator (Muni Golf, Infinite Tees, GSPro): hit 3 shots with **Wait for Club Path** off (default) and on; watch the simulator's club data and the app's own `shot #N sent N ms after the shot` log line | Off: the shot reaches the simulator at once (the log line shows a few ms; the 3rd-party BLE delay is the unit's own reporting time) and late club path/attack update the shot list, replay window, web page and `shots.csv` without a second simulator packet. On: the shot waits up to 3.5 s and arrives with the club data merged. Impact-to-simulator timing must not regress for USB/Wi-Fi | Wait for Club Path |

### 5.1 Full list

Ready-to-execute when the MLM2PRO is powered on. Each item states the offline proxy already
verified and the specific live assertion still missing.

| # | Item | Offline proxy done | Live assertion needed |
|---|---|---|---|
| TC-DEF01 | 3rd-party BLE connect (FW 3.x) | discovery matching AU; offline CLI timeout path | GATT connect → AUTH → InitialParameters ×2 → heartbeat 2 s/120 s resubscribe against real device |
| TC-DEF02 | Native BLE FW 4.x handshake + Wi-Fi join | CCC set/timeout AU; credential encoders AU; mDNS AU | `rapsodo\0` + 33 B key write, activation, `ClientIpAddress` (0x0034), provisioning 113 B flow |
| TC-DEF03 | KMS HTTPS + CoAP against real device | CoAP mock + retry ladder (TC-E2E02); KMS pure logic AU | `KMS_BASE_URL` 3-step fetch; `/cert`+`/dh` accepted by FW; `RDC_ENCRYPT=1` AES path (HW1 re-check) |
| TC-DEF04 | Live swing shot wire capture | TC-E2E01 synthetic shot pipeline | Exact `9044` vs `9005` vs `10004` emission, inline vs separate `9046`, unit scaling/sign conventions, encrypted vs plaintext (R13/Q25) |
| TC-DEF05 | RTSP cameras + ffmpeg playback | pump/timeline/argv AU; overlay math AU | `10009/10010` stream start/stop, `9000/9001/9045` decode, wizard overlays vs real video |
| TC-DEF06 | `ZMQFileTransfer` shot-video download | frame codec/CRC AU; semaphore review (U29) | `9012 MLMFileReady` → `:64646` download → attach to shot → replay; `9002 MLMRiffReady` zip → Impact Vision clip |
| TC-DEF07 | Putting tracker webcam | vision/state-machine AU; HTTP receiver AI | Camera enumeration, ball detection, auto-calibration on a real putt |
| TC-DEF08 | GSPro interop | loopback mock (TC-INT02) | Real GSPro/InfiniteTees: `Code 200/201/203` behavior (203 always disarms), simulator-gone grace, SquareGolf spoof (`GAP-25` quirk still deferred per prior user decision) |
| TC-DEF09 | Teardown on real FW | TC-E2E01/03 scripted teardown | `10005→10003×3→1003→POPOPO` timing vs device ack latency; reconnect-immediately-after-teardown (previously live-verified on FW 4.1.19 — re-confirm after any transport change) |
| TC-DEF10 | Putting from another machine | wildcard bind and live POST tested on loopback | External tracker mode only: a putt posted from another LAN machine to `:8888` arrives |

---

## 6. Execution Results & Defects Log

### 6.1 Automated gates (exact commands, exit codes)

All commands run from `<repo-root>` on 2026-12-14 (offline QA session).

| # | Command | Baseline state (HEAD, pre-QA) | Final state (post-QA) | Exit |
|---|---|---|---|---|
| G1 | `cargo test --all-targets` | 335 passed / 0 failed / 0 ignored (0.7 s) | **352 passed / 0 failed / 0 ignored** (~5 s) | 0 |
| G2 | `cargo clippy --all-targets -- -D warnings` | clean | clean | 0 |
| G3 | `cargo build --release` | up-to-date binary `target/release/mlm2pro-bt-app` (10,729,200 B) | rebuilt after test-only edits; production code unchanged | 0 |
| G4 | `cargo test tc_e2e` ×3 repeats | — | 3/3 passed each run (stability check) | 0 |
| G5 | `cargo test tc_int` | — | 4/4 passed | 0 |

New test count: **+17** (3 E2E + 4 integration + 10 unit gap-fills). No existing test was
modified or removed; two existing test modules gained visibility-only changes (§4.3).

### 6.2 Static analysis observations

- `git diff --stat 9c11437..HEAD`: 87 files, +30,334/−24,803 (refactor commit).
- QA-session diff (test-only): `src/launch_monitor/mlm2pro/curvezmq/mod.rs`, `src/launch_monitor/mlm2pro/curvezmq/tests.rs`,
  `src/launch_monitor/mlm2pro/rdc_zmq/mod.rs`, `src/launch_monitor/mlm2pro/rdc_zmq/worker.rs` (seam), `src/main.rs` (mod decl),
  new `src/launch_monitor/mlm2pro/rdc_zmq/e2e_tests.rs`, new `src/offline_integration_tests.rs`, plus test additions in
  `src/launch_monitor/mlm2pro/crypto.rs`, `src/measurement.rs`, `src/settings.rs`, `src/shot_store.rs`,
  `src/launch_monitor/mlm2pro/native_ble/provisioning.rs`. No production behavior edited.
- `git status` after cleanup: only pre-existing untracked files (`.neon-audit-state.md`,
  `.neon-code-gap-report.md`, `vendor/`) plus the new `docs/TEST_PLAN.md` and the test-only
  source edits — no stray temp files, screenshots, or running processes (verified in §6.5).

### 6.3 Manual offline functional results (CLI + GUI)

#### CLI (real release binary, isolated run dirs under `/tmp/opencode/mlm2pro-qa/`)

| ID | Command | Result | Evidence |
|---|---|---|---|
| TC-CLI01 | `--help` | **PASS** | exit 0; usage text printed |
| TC-CLI02 | `--bogus` | **PASS** | exit 2; `error: unknown argument: --bogus` + usage |
| TC-CLI03 | `--headless --timeout 0`; `--arm` (no `--headless`); `--headless --timeout abc` | **PASS** | exit 2 each; `--timeout must be at least 1 second`; `headless flags (--arm, --disarm, --timeout) require --headless`; `invalid --timeout value: abc` |
| TC-CLI04 | `--headless --timeout 8` (device powered off) | **PASS** | exit 0 in 15.3 s; log: `HEADLESS: 8s timeout reached` → `Disconnected and cleaned up resources.` → `HEADLESS: clean disconnect complete, exiting`; no panic/hang; only `Settings.json` (0600), `appLog.log`, `shots/` created inside the run dir. BlueZ cache still lists the (off) device name, so the scan finds it and times out connecting — the required offline behavior. Serial redacted here. |
| TC-CLI05 | `--disconnect-only` | **PASS** | exit 0 in 0.25 s; `HEADLESS: disconnect-only complete`; no background tasks started; isolated files only |

#### GUI (kwin-mcp isolated virtual session, 1400×820, `isolate_home=true`; binary copied to a temp run dir)

| ID | Case | Result | Evidence |
|---|---|---|---|
| TC-GUI01 | Launch + Home page | **PASS** | Window "MLM2PRO Bluetooth Connector" 1280×720; Home renders Simulator/MLM2PRO/Webcam Putting panels, Last Shot hero tiles, Shot Data table; `appLog.log` clean; no panics |
| TC-GUI02 | Tab navigation | **PASS** | Home → Settings → About → Home all render; nav tree + scroll targets on Settings |
| TC-GUI03 | Theme toggle | **PASS** | Toolbar Light→Dark click flips full UI palette; button label flips; theme persisted across restart |
| TC-GUI04 | About page | **PASS** | README parsed and rendered (Help & About, sections, GitHub/Ko-fi buttons) |
| TC-GUI05 | Settings edit + live save | **PASS** (re-run after the live-save redesign) | Typed box: text stays out of the settings until **Save** next to it (or Enter); checkbox and menu changes save on release with no button; `Settings.json` updated (mode 0600, PascalCase keys intact); restart shows the values |
| TC-GUI06 | Save/restart persistence | **PASS** | Full app restart in same run dir shows `Reconnect Interval: 25 s`; light theme persisted |
| TC-GUI07 | CSV export | **N/A offline** | No shot data exists offline; button present; export logic covered by unit test `csv_escapes_quotes_commas_and_formula_prefixes` |
| TC-GUI08 | Scan/connect with device off | **PASS** | Connect → `ATTEMPTING TO CONNECT: MLM2-…` → after 15 s BLE timeout: `Timed out connecting…` → rescan loop (backup manager, by design); UI fully responsive throughout; zero freezes/crashes; `SERVER ERROR` red banner is the Simulator panel (no GSPro offline — expected) |
| TC-GUI09 | Debug console | **PASS** | Separate "Debug Console" window with live log lines, Auto-scroll/Copy All/Clear/Advanced Debug; toolbar shows `Debug (open)`; closes cleanly |
| TC-GUI10 | Graceful close | **PASS** | Window close → ordered backend teardown (`Disconnected from server.` → BLE timeout → `Disconnected and cleaned up resources.`) → process exits ~9–16 s (within 35 s join budget); 0 panic/backtrace lines in `appLog.log` |
| TC-GUI11 | Resize/focus | **PASS** | 1000×620 resize reflows panels; long labels truncate with ellipsis; no artifacts |
| TC-GUI12 | AT-SPI exposure | **PASS** | `accessibility_tree` exposes 93 named elements (buttons/labels with rects) via `accesskit` even with eframe `web_screen_reader` dropped (DEF-02 impact: desktop a11y unaffected) |

| TC-GUI13 | Shot video popup | **PASS (with notes)** | Isolated kwin session, 1920x1080, release copy run over XWayland (the kwin-mcp virtual session has no XWayland; natively on Wayland no app can place windows, which is what made the old run see wrong corners). Positions measured at the X server (no WM, so requested == actual): TopLeft (96,54), TopRight (1184,54), BottomLeft (96,666), BottomRight (1184,666), Center (640,360), all 640x360 = 5% margins, borderless; scales 0.5/2/1.3 at BottomRight give (1504,846) 320x180, (544,306) 1280x720, (992,558) 832x468 — all exact. Views Video 1 / Video 2 / Both side-by-side / Both top-and-bottom each show the right tiles (screenshots kept in the test scratch). Click on the video pauses (timer frozen across screenshots 2 s apart), click again resumes; x closes, also at EOF. Linger self-close after the end at 0/3/10 s: mouse elsewhere and mouse lying still under the popup both close after the linger; mouse moved over the popup keeps it open until the mouse leaves (+linger) — except linger 0, which closes at the end even with the pointer over it (`is_over` re-inserts `ended_at` and `0 >= 0` wins, `replay_popup.rs:155-163` vs `:184-187`). Focus: with the popup open, typing lands in a main-window text field and the popup never takes the X input focus. "Place and Resize by Hand...": Save stores the moved+resized place (`Position`/`Size` in `Settings.json`), the next popup and the popup after a restart equal it within 0 px; Cancel leaves `Settings.json` untouched; Position shows "Custom" and Size "Resized by Hand"; picking a corner restores the corner label and clears `Position`. Notes: drag-to-move and the corner-grip resize need a window manager, absent in this WM-less environment, so the move/resize was applied through X configure (same `PlacedWindow.observe`/`close` path, `window_place.rs:373-432`); click-after-end restart was seen once on the original clip but not reproduced after the clip files were replaced mid-session (play clicks and x on those popups do land) — retest on a clean run; the five-position matrix through the Settings combos and a second virtual output were not run (single output; combo dropdowns flaky under kwin EIS input). Round 2 re-verified on a clean run: click-after-end replays from the start in the popup and in the Shot Replay window (5 times each, timer 01.0-01.2 after the click vs 02.933 frozen); late-second-clip gating (wait-for-both, 10 s fallback, single-angle views, close-before-second, replacement) verified with a scripted hook build for window and popup; the linger-0 "stays while pointed at" fix could NOT be re-verified in the WM-less session (with linger 0 the popup closed ~2 s after the end despite the pointer being moved over it twice; pointer-move registration in egui unconfirmed) — re-check by hand. |
| TC-GUI15 | Live-save page: restore buttons, Undo bar, questions | **PASS** (isolated kwin session, 1280x800 and 960x560) | Changed values show a round-arrow restore button and a weak "N changed" in the section title; a change raises the bottom "Saved: <setting>" + **Undo** bar (undo puts the value back, ignoring driver/window writes); typing raises **Cancel**/**Save** next to the box and a dot in the tree; leaving the page asks "You have unsaved text: …" with Save/Discard/Cancel (Save persisted `GsProIp`); the close button is held with `CancelClose` the same way; screenshots in the smoke scratch. The "Switch now?" dialog needs a connected unit and could not be raised here (combo drop-downs are flaky under this input backend); covered by `a_switch_asks_while_the_unit_is_up_and_not_while_it_is_down` |
| TC-GUI16 | Putting master switch | **PASS** (unit/UI tests) | Enable Webcam Putting off: `with_the_master_off_nothing_putting_runs`, `putting_window_follows_the_putter_with_its_camera` (popup and camera stay off with the putter forced), `putting_card_hides_connect_disconnect_for_native_putting` (pill Off, no Connect/Disconnect, Auto Close greyed), `the_putting_cam_button_needs_the_master_switch`, `the_master_switch_blocks_the_putting_actions` (phone). Engine switch with the master off stays off (`saved_putting_settings_apply_at_once`). |
| TC-GUI14 | Remembered window places | **PASS (with notes)** | Isolated kwin session, no XWayland WM (none installed; own Xwayland without a window manager, so X geometry == requested geometry). Shot Replay window: moved+resized to (200,150) 900x600, saved to `Settings.json`, reopened and after a restart at exactly the same place (0 px); 10 open/close cycles without touching it: geometry identical, no title-bar creep; chosen angle and "Both Videos" persist across close/reopen/restart and are mirrored in Settings > Video; click on a video pauses (frozen over 2 s) and resumes. Main window: move/resize saved live; saved position restored ((10,10) observed); 5 restarts without drift; a saved place far outside all screens ((5000,5000)) opens visibly at the centered fallback (480,244) on 1920x1080. Notes: the main-window *size* restore could not be exercised here because the X screen resets to 640x480 at app connect and MIN_MAIN_SIZE (960x560) then never fits, so the size path always falls back; maximize/un-maximize and maximized-on-a-second-monitor were not run in the GUI (no window manager installed; kwin-mcp provides none) — the place-keeping semantics are covered by the unit test `maximizing_keeps_the_normal_place` (window_place.rs:906). Two-monitor run (output_count=2): the app lists one X monitor "XWAYLAND0 (3840x1080)" because XWayland merges the outputs into a single X screen; with that screen chosen explicitly the popup opens at the exact 5% margins (TopLeft (192,54), BottomRight (3008,666), Center (1600,360)); shrinking to one output keeps it fully visible; a fake RandR layout was not possible (no xrandr binary, python-Xlib exposes no monitor creation), so by-hand places on a second screen stay untested. |

Notes: device serial visible in UI/log is the user's own device name from the local BlueZ cache;
screenshots were transient kwin-mcp scratch and are deleted with the session. Two zombie
`mlm2pro-bt-app` entries observed post-exit were the kwin-mcp launcher not reaping children
(app processes themselves exited; reaped at `session_stop`).

### 6.4 Defects & refactor regressions found

Severity scale: Critical / High / Medium / Low / Info. **None of these were "fixed" silently**;
production code was left untouched per the task constraints. "Recommended fix" is advisory.

| ID | Severity | Location | Finding | Expected vs actual | Root cause | Recommended fix / disposition |
|---|---|---|---|---|---|---|
| DEF-01 | Medium | `src/launch_monitor/mlm2pro/kms/coap.rs:20-21` | `COAP_TIMEOUT` reduced 15 s → **2.5 s** vs baseline `kms.rs:627` (15 s) | GAP-02 spec and the device contract mandate 15 s per attempt; refactor uses 2.5 s "so 10 attempts stay within a 60 s handover budget" | Intentional budget trade-off made during hardening, but it contradicts the documented wire contract and will fail slow-but-valid replies (>2.5 s) on lossy Wi-Fi | Review: either restore 15 s with a capped attempt count, or make the timeout configurable; keep whichever value, document it in the protocol skill refs. TC-E2E02 pins the ladder mechanics either way **FIXED (§7):** 15 s restored; the pre-connect upload is capped at 20 s instead |
| DEF-02 | Medium | `Cargo.toml:9` | eframe feature **`web_screen_reader` dropped** (baseline had it; `accesskit` retained) | Undocumented dependency change; screen-reader/a11y integration disabled | Likely accidental during feature cleanup | Re-add `web_screen_reader` unless the drop was deliberate; verify AT-SPI exposure via TC-GUI12 **FIXED (§7):** feature listed again |
| DEF-03 | **High** | `src/putting.rs:222` | Putting HTTP receiver bind changed `0.0.0.0:{port}` → `127.0.0.1:{port}` (baseline `putting.rs:238`) | External LAN putting sources (the reason the HTTP path exists) can no longer reach `:8888`; fails silently (bind succeeds, peers just can't connect) | Undocumented hardening during the putting rework | Confirm intent with the owner: if external sources matter, restore `0.0.0.0` (optionally behind a setting); TC-INT03 pins current loopback behavior **FIXED (§7):** `0.0.0.0` restored by owner decision |
| DEF-04 | Low | `src/launch_monitor/mlm2pro/bluetooth.rs:935-1000` | Heartbeat resubscribe cycle ~240 s → **120 s**; watchdog now monotonic; abort-previous-and-restart | New cycle matches the verified-matrix "120 s resubscribe" claim, but is a wire-visible timing change vs baseline | Fix toward documented contract | Informational; watch live FW 3.x behavior (TC-DEF01) **KEPT:** follows the documented 120 s rule |
| DEF-05 | Medium | `src/launch_monitor/mlm2pro/bluetooth.rs:617,646-651` | WRITE_RESPONSE handling: unbounded spawn → bounded `mpsc(16)` sequential worker; 17+ queued responses **dropped** (logged) | Baseline never dropped (but could flood); a 15 s WebAPI fetch at the queue head now blocks/drops GATT write responses | Backpressure hardening | Acceptable if bursts never exceed 16; otherwise enlarge queue or prioritize auth responses. No test possible without a btleplug seam **FIXED (§7):** queue 64, auth detached, one task per connection, expired token always reported |
| DEF-06 | Medium | `src/ble_common.rs:29-67`, now `src/ble/filter.rs` + `src/launch_monitor/mlm2pro/filter.rs` | Discovery matching tightened: bare `"BlueZ "` names no longer match without service UUID/known-id; `KnownBluetoothIDs` now matches platform id (was name substring); case-insensitive; `MLM2_BT_` rejection extended to native path; 5 s props-read timeout | Devices previously auto-connected by BlueZ name only may no longer match | Unification of two divergent matchers | Verify against the user's real device name/UUID (TC-DEF01/02); existing 4 `ble_common` (now `launch_monitor/mlm2pro/filter.rs`) tests pin the new rules **FIXED (§7):** ranked matching |
| DEF-07 | Medium | `src/ui/settings.rs:810-869` | Settings Save is now a **whitelist merge** (`merge_settings_draft`) | New `AppSettings` fields edited elsewhere are silently dropped on Save unless added to the whitelist; baseline saved the whole draft | Drift-prevention refactor | Add a compile-time or test guard tying the whitelist to the schema (e.g., a unit test asserting every field is covered); document the invariant next to the function **GUARDED (§7):** tests tie the whitelist to the schema |
| DEF-08 | Medium | `src/backend.rs:379-393` | Shutdown disconnects **only the active-mode** manager (baseline disconnected both) | A stale connection in the non-active manager can survive process teardown | Simplification during hardening | Belt-and-braces: also disconnect the inactive manager on Shutdown (cost: one extra no-op await) **FIXED (§7):** both managers, concurrently, each with a limit |
| DEF-09 | Low | `src/backend.rs:53-98`, `src/main.rs:135-241` | Headless no longer auto-starts GSPro/relay/putting/update-check; `--disconnect-only` implies headless and starts no background tasks; exit codes now meaningful (0/1); timed-out driver aborted | CLI users relying on headless GSPro auto-connect see different behavior | Intentional CLI semantics cleanup | Informational; TC-CLI04/05 verify offline cleanliness **FIXED (§7):** headless startup restored by owner decision |
| DEF-10 | Low | `src/logger.rs:29-32,96-103` | `appLog.log` now held open process-wide (BufWriter, flush/line) | On Windows the file is locked against external rotation/deletion for the process lifetime; externally rotated files noticed only on write error | Perf refactor (per-line open removed) | Acceptable on Linux/macOS; document Windows limitation or add periodic reopen |
| DEF-11 | Low | `src/settings.rs:516-580` | Atomic save (temp+rename, 0600 Unix): encrypt failure now **fatal** (baseline fell back to plaintext); corrupt `enc:` → `""`; orphan `.Settings.json.tmp.*` possible if killed mid-write; existing world-readable Settings.json becomes 0600 | Security-positive, but all settings edits are lost when one secret fails to encrypt | Hardening | Keep; consider surfacing the encrypt error to the UI snackbar; new test pins the fatal path |
| DEF-12 | Info | `src/shot_store.rs:104-118` | `unique_shot_id` TOCTOU: two concurrent writers could still pick the same id | The function was later removed entirely: `state.rs reserve_shot_id` does no disk checks at all (the recording task must not block on I/O); uniqueness rests on the id structure plus the in-memory lists of the single process | Collision-avoidance design | Resolved by removing the disk check; revisit if multi-instance support is ever added |
| DEF-13 | Info | `src/shot_store.rs:334-337` | Legacy `meta.json` clip names containing separators now resolve to `None` (unreplayable) instead of dangerous paths | Intentional path-traversal hardening | `is_safe_clip_name` gate | No action |
| DEF-14 | Medium | `src/launch_monitor/mlm2pro/rhost.rs:965-1030` | Displaced first shot within the 350 ms window is now **flushed immediately club-less** (baseline silently dropped it) → rapid consecutive shots emit 2 OpenConnect shots where baseline emitted 1 | Shot *count* change visible to GSPro; GSPro-side dedup unverified | Fix for lost-shot bug | Tested (`rapid_second_shot_flushes_displaced_first_shot…`); watch GSPro behavior live (TC-DEF08) |
| DEF-15 | Low | `src/launch_monitor/mlm2pro/native_crypto.rs:198` | `{"rapsodokey": null}` envelope now decodes to `Ok(None)` (baseline treated the whole map as plaintext payload) | Semantics flip for explicit-null keys | Stricter decoder | No live-capture evidence either way; tested; revisit if FW 3.x captures show null keys |
| DEF-16 | Medium | `src/launch_monitor/mlm2pro/file_transfer.rs:53-58,525-528` | New hard caps: 256 MiB / 8192 chunks; `StopTransfer` sent on **all** error paths; `extract_chunk_parts` accepts 1-frame replies only for `last && crc==0` | Legit >256 MiB replay clips now hard-fail; header-only mid-stream chunks (if any device variant sends them) rejected earlier | Bounded-resource hardening | Raise caps if larger clips are expected (TC-DEF06 live check); stop-on-error adds ≤1 s latency per failure **KEPT:** the strict 1-frame rule is confirmed by the protocol spec (ref 04 §3.5); caps unchanged |
| DEF-17 | Medium | `src/open_connect/protocol.rs:10`, `src/open_connect/client.rs:19,106,275` | Receive path: naive splitter → `JsonObjectFramer` (64 KiB cap, overflow recovery); writer queue unbounded → `mpsc(64)`; SquareGolf keepalive **dropped with log** when full; `CONNECT_TIMEOUT` 2 s | >64 KiB single JSON objects dropped; backpressure now visible; slow GSPro handshake (>2 s) fails | Correctness + bounds hardening | 6 framer tests + relay test pin behavior; keep 64 KiB (GSPro messages are ~1 KB) |
| DEF-18 | Low | `src/launch_monitor/mlm2pro/rdc_zmq/protocol.rs:219,386` | `build_session_info_packet` signature: 8 positional args → `SessionInfoParams` struct | Source-breaking for any external caller; in-tree updated | Testability/API cleanup | Informational for downstream forks |
| DEF-19 | Info | `src/launch_monitor/mlm2pro/kms/mod.rs` | `KmsSettingsStore` trait + `get_or_fetch_kms_credentials*` removed (were `#[allow(dead_code)]`, zero callers in baseline) | GAP-19's "switch to std RwLock" recommendation diverged: abstraction deleted instead | Dead-code deletion | Safe; note for downstream forks |
| DEF-20 | Low | `src/putting_tracker/camera.rs:375-397` | Camera format selection extracted to pure `select_best_format`; ranking priority differs from baseline inline tuple | Edge-case format choice can differ (bounds 320×240..1280×720, ≥30 fps, MJPEG>YUYV) | Refactor-for-test | 2 tests pin new ranking; verify on real webcam (TC-DEF07) |
| DEF-21 | Info (fix) | `src/launch_monitor/mlm2pro/curvezmq/dealer.rs:271-292` | **Security fix verified:** server nonce now advances only *after* AEAD authentication succeeds (baseline advanced before) | Tampered frames could poison the nonce window and brick the session until reconnect | Late hardening | Keep; pinned by `tampered_ciphertext_does_not_advance_server_nonce` + new multipart cap tests |
| DEF-22 | Low | `src/launch_monitor/mlm2pro/rdc_zmq/mod.rs:132` | `MAX_CONCURRENT_FILE_TRANSFERS=2` semaphore for `9012` clip downloads (baseline unbounded spawns) | New throttling | Bounded-resource hardening | Reasonable; live-check download queueing (TC-DEF06) |
| DEF-23 | Info | `src/putting.rs:96-134` | `enable()` with `use_native_putting=true` now short-circuits **even when `ball_tracking.exe` exists**; `enable()` also auto-fires `StartPutting` when `!only_launch_when_putting` or club == PT | Users with both configured see different tracker behavior | Native tracker precedence | Intentional per native-tracker rollout; TC-INT03 documents the `StartPutting` side effect **KEPT** by owner decision: native putting does not use `:8888` |
| DEF-24 | Low | `src/ui/mod.rs:647,690` | App exit uses `putting_tracker.stop_nonblocking()` | Tracker process may still be running briefly when the app exits (baseline waited) | Non-blocking exit (GAP-05-adjacent) | Acceptable; tracker `kill_on_drop` reaps it **FIXED (§7):** exit waits up to 1 s; a stopped thread cannot publish state or putts |
| DEF-25 | Info | QA seams (§4.3) | Test-only visibility/seam changes: `curvezmq::tests` pub(crate), `connect_on_port`, two `#[cfg(test)]` modules | No production behavior change | Required for offline E2E | Documented; revert-able by deleting the seam code **DONE (§7):** `connect_on_port` is test-only |

**Verified-no-issue highlights** (reviewed, no action): all wire constants/IDs/ports/AES IVs
byte-identical across the splits; CURVE/Z85/ZMTP framing preserved; teardown budgets unchanged
(`END_SESSION_MAX_ATTEMPTS=3`, `WAIT_PER_ATTEMPT=3 s`, `RETRY_PAUSE=1 s`, `DISARM_TEARDOWN_WAIT=3 s`,
`DISCONNECT_FLUSH_DELAY=1 s`); `MS_TO_MPH=2.2375` and `/10.0` raw scaling unchanged; 350 ms/2 s
club-merge windows preserved; KMS encrypted hex blobs byte-identical; `Settings.json` PascalCase
schema unchanged (no key added/removed/renamed by the refactor commit).

### 6.5 Hygiene & cleanup verification

- **User config/data untouched:** `~/.config/MLM2PRO-BT-APP` was never created or modified by any
  QA run (verified absent at cleanup). All CLI/GUI runs used binary copies inside temp run dirs
  (`resolve_data_dir()` prefers the writable exe dir), so `Settings.json`/`appLog.log`/`shots/`
  landed only there.
- **Processes/sessions:** both GUI instances exited (zombie entries were the kwin-mcp launcher
  not reaping; gone after `session_stop`); `kwin-mcp` session stopped; isolated home removed;
  this session's screenshot dir auto-deleted by `session_stop` (`keep_screenshots=false`); no
  `mlm2pro-bt-app` processes remain; the user's live KDE/kwin session was never connected to.
- **Loopback servers:** all mock servers (CurveZMQ fake device, CoAP UDP, mock GSPro, putting
  HTTP) run in-process inside `cargo test` and die with the test binary; nothing bound to the
  host after the suite (fixed ports used: none — ephemeral only, including
  the CoAP mock, since the fixes in §7).
- **Scratch:** `/tmp/opencode/mlm2pro-qa/` (run dirs, binary copies, captured logs) removed after
  results were transcribed into this document. Note: several **pre-existing** unit tests
  (`open_connect::client`/`relay`, etc.) leave ephemeral `/tmp/mlm2pro-oc-test-*` /
  `mlm2pro-relay-test-*` scratch dirs behind on every run (pre-existing behavior, not introduced
  by this QA); today's leftovers were removed, and `/tmp/mlm2pro-live-tests` (prior-session
  evidence) was deliberately preserved.
- **Repo tidiness:** `git status` shows only (a) pre-existing untracked files that predate this
  QA (`.neon-audit-state.md`, `.neon-code-gap-report.md`, `vendor/`), (b) the new
  `docs/TEST_PLAN.md`, and (c) the test-only source edits listed in §6.2. No stray temp files,
  screenshots, or orphan processes. `git diff --stat` touches production files only via the
  documented test-only seams (§4.3).

---

## 7. Fixes applied after this QA session

| Finding | Change | Automated coverage |
|---|---|---|
| H1 | Pre-connect CoAP upload capped at 20 s, 20 s of the handover reserved for the RDC connect | `silent_coap_peer_still_reaches_rdc_connect`, `pre_connect_steps_always_leave_room_for_rdc_connect` |
| H2 | ARM retries end on disarm, `2007`, `2008`, `State` 4/5, sleep, power-off, shot events and GS start; each request has a fresh budget | `device_events_cancel_the_pending_arm_retry`, `rearm_after_disarm_starts_a_fresh_budget`, `gs_camera_start_cancels_the_pending_arm`, TC-E2E06, TC-E2E07 |
| M1, I1 | Expired token reported even while auth is running; auth slot cannot leak | `token_expired_is_reported_while_auth_is_in_flight`, `auth_slot_is_released_when_the_task_is_never_polled` |
| M2 | Scan candidates ranked; `BlueZ*` only when nothing else is found | `nearby_bluez_host_cannot_preempt_an_mlm2_device` and 5 more in `launch_monitor/mlm2pro/filter.rs` and `ble/{filter,scan}.rs` |
| M3 | Auth repair no longer blocks the RDC worker | TC-E2E04, TC-E2E05 |
| M4 | Pre-connect KMS fetch capped at 20 s | `stalled_kms_fetch_gives_up_at_its_cap` |
| M5 | `--headless` starts GSPro, relay and putting; `--disconnect-only` does not | `headless_starts_gspro_relay_and_putting`, `disconnect_only_starts_nothing` |
| L1 | Managers disconnect concurrently; exit waits for the full backend budget | `shutdown_disconnects_both_managers`, `shutdown_disconnect_bounded_gives_up_on_wedged_manager` |
| L2 | Chunk without its blob rejected unless it is an empty last chunk | `extract_chunk_parts_enforces_frame_count` |
| L3 | Stopped camera thread cannot send a putt | `stopped_session_does_not_emit_a_stale_putt` |
| L4 | CURVE handshake limit 10 s | `sentinels_and_timing_are_unchanged` |
| I2, PAR-04 | Connect log shows the real port; native BLE connect limit 20 s | Review |
| Tests | TC-INT02 reads the socket instead of comparing a local buffer; TC-INT02/03 have no bind-release-rebind gap; TC-E2E02 no longer skips; read-only directory test skips for root; duplicate loop removed | The tests themselves |

New end-to-end cases in `src/launch_monitor/mlm2pro/rdc_zmq/e2e_tests.rs`: TC-E2E04 disconnect and heartbeats during auth repair,
TC-E2E05 late auth success cancels the repair, TC-E2E06 ARM after a busy reply and a rejection, TC-E2E07
missing ARM ack and disarm.

Current gates:

| Command | Result |
|---|---|
| `cargo test --locked` | 403 passed, 0 failed, 0 ignored |
| `cargo clippy --all-targets -- -D warnings` | clean |
| `cargo build --release --locked` | ok |

---

## 8. Settings migration & monitor abstraction

MLM2PRO settings moved to `Monitors.Mlm2Pro`. Files of older layouts are backed up and rewritten on
load; only the current layout is written. Tests are in `src/settings.rs` unless noted.

| Scenario | Automated coverage |
|---|---|
| File of the last C# release (.NET 9): imported and upgraded in place, unused keys gone | `a_dotnet_file_is_taken_over_cleaned_and_saved_in_the_new_format`, `key_names_of_earlier_dotnet_releases_are_understood`, `only_users_of_the_external_tracker_stay_with_it` (`src/settings_upgrade.rs`) |
| File of the first Rust versions: every value survives | `flat_settings_file_migrates_without_losing_a_value`, `flat_fixture_changes_every_setting` (fails when a setting is missing from the fixture) |
| Both layouts present | `monitors_section_wins_and_gaps_are_filled_from_the_old_keys` |
| Plaintext secrets are encrypted | `load_settings_auto_encrypts_plaintext_wifi_password_on_disk`, `load_settings_upgrades_plaintext_kms_cache_on_disk`, `web_api_token_is_encrypted_on_disk_and_auto_upgraded`, `plaintext_secrets_of_every_kms_serial_are_encrypted` |
| Corrupt file | `corrupt_settings_file_is_backed_up_before_reset` |
| Null or unusable single values | `a_null_or_unusable_setting_gets_its_default_and_leaves_the_others_alone`, `a_value_out_of_range_does_not_cost_the_credentials` |
| Unknown keys, file of a newer version | `unknown_settings_are_dropped_and_do_not_reset_the_file` |
| `WifiMode` (Home Wi-Fi vs Direct Connect) missing, null or unusable | `wifi_mode_defaults_to_local_network_and_roundtrips` — a file written before the setting existed keeps `LocalNetwork` |
| Direct Connect decision and hotspot handling | `direct_ap_action` / `local_network_never_enters_the_direct_ap_branch` / `direct_ap_switches_the_unit_before_reading_its_hotspot` (`src/launch_monitor/mlm2pro/native_ble/direct_ap.rs`), `ap_mode_ninety_six_byte_plaintext_splits_ssid_and_password` (`native_crypto.rs`), `subnet_detection_accepts_only_the_direct_ap_third_octet`, `address_scan_finds_the_gateway_subnet_in_every_format`, `windows_profile_escapes_ssid_and_password`, `temporary_profile_file_is_gone_after_it_is_dropped`, `netsh_interfaces_are_read_in_any_language`, `nmcli_adapters_carry_their_network_and_connection`, `leaving_the_hotspot_restores_only_what_the_join_changed` (`native_ble/direct_wifi.rs`), `wifi_mode_switch_rebuilds_the_native_session` (`monitor/tests.rs`) |
| Capabilities known before the driver exists | `capabilities_are_known_before_the_driver_exists` (`src/launch_monitor/mlm2pro/monitor/tests.rs`) |
| `MonitorEvent::AlignmentRequired` | `alignment_required_holds_arms_and_prompts_the_gui` (`src/backend.rs`) |
| Order of the MLM2PRO's settings on the page | `mlm2pro_settings_keep_their_order_on_the_page`, `monitor_sections_are_listed_where_the_driver_places_them` (`src/ui/settings.rs`) |
| A second driver | `src/launch_monitor/mock_monitor.rs`, `any_registered_monitor_is_driven_through_the_trait` (`src/backend.rs`) |

---

## 9. Review round 2 — simulator search engine & screens

Two parts, both TDD (each engine fix landed with a failing test first). The engine
changes are in `src/open_connect/` (discovery + client); the screens in `src/ui/`.

### 9.1 Engine (Part A)

| Scenario | Automated coverage |
|---|---|
| The program is found through Wine's command line, not the `wine` loader | `program_file_takes_the_exe_from_a_wine_command_line` (`discovery.rs`) |
| `wineserver`/`services.exe`/`explorer.exe` never claim a socket the real program owns; an unreadable name beats `wineserver`; pure `prefer_owner` picks the first non-service pid | `wineserver_does_not_take_the_sockets_of_the_programs` (`discovery.rs`) |
| A chosen session that ends does not kick off a new search (auto-connect off) | `a_chosen_session_that_ends_does_not_start_a_new_search` (`client.rs`) |
| A fixed (non-searchable) address is retried while auto-connect is on | `a_fixed_address_is_retried_with_auto_connect_on`, `a_fixed_address_session_end_keeps_retrying` (`client.rs`) |
| …and with auto-connect off it makes one attempt, then goes Idle | `a_fixed_address_session_end_with_auto_connect_off_ends_idle` (`client.rs`) |
| Late club data goes out in the format the shot used (effective pretend honours Tournament Mode) | `late_club_data_follows_the_format_the_shot_used` (`client.rs`) |

### 9.2 Screens (Part B)

| Scenario | Automated coverage |
|---|---|
| The Home simulator card's button row follows `simulator_link.phase` (Connect / Cancel / Choose…+Cancel / Disconnect), fixed slots so nothing jumps | `the_simulator_card_follows_the_phase` (`ui/mod.rs`) |
| Tournament badges beside the heading follow the state (On / Locked / relay warning) | `the_tournament_badges_follow_the_state` (`ui/mod.rs`) |
| Test shots are greyed out with "Off in Tournament Mode" while Tournament is On or Locked | `test_shots_are_off_in_tournament_mode` (`ui/mod.rs`) |
| The chooser window opens when the phase becomes Choosing and closes when it leaves | `the_chooser_window_follows_the_phase` (`ui/mod.rs`) |
| Chooser rows show port and address (address only off loopback) and keep their order, appending new ones | `rows_show_the_port_and_the_address_only_off_loopback`, `rows_keep_their_order_and_append_new_ones` (`ui/simulator_chooser.rs`) |
| Settings simulator section: menu, conditional address rows, both checkboxes + notes | `the_simulator_section_shows_its_rows_and_notes`, `the_simulator_section_shows_address_rows_for_a_named_choice` (`ui/settings.rs`) |
| No repaint timer while idle; the idle search asks for no repaint (count test) | `scan_cadence_and_idle_status` (`client.rs`) |
| Every window draws all content at every size, nothing cut off at the sides | `every_window_fits_its_content_at_any_size`, `opening_windows_at_once_creates_exactly_these` (`ui/mod.rs`) |

### 9.3 Gates after this round

| Command | Result |
|---|---|
| `cargo test` | 947 + 17 = 964 passed, 0 failed |
| `cargo clippy --all-targets -- -D warnings` | clean |
| `cargo build --release` | ok |
---

## 10. Tablet web page (opt-in local control page)

`src/web/` serves a control page to tablets/phones on the home network over
HTTPS with plain HTTP as a fallback on the one port (ITEM I). It is **off by
default**: with the setting off there is no listener, no web task and no
per-frame work. Tests live in `src/web/` unless noted; the desktop half is the
**Phone & Tablet Page** settings section.

### 10.1 Server, auth & network security

| Scenario | Automated coverage |
|---|---|
| Pairing is required; a code works once and is replaced while the section is open | `pairing_is_required_and_code_is_single_use`, `code_is_random_one_time_and_renews_while_the_section_is_open` (`runtime.rs`) |
| Wrong codes are rate-limited per IP and in total | `wrong_codes_are_rate_limited` (`tests.rs`), `wrong_codes_are_limited_per_ip_and_total` (`runtime.rs`) |
| Only private/link-local/loopback peers reach the page | `peers_are_limited_to_home_network_and_loopback` (`net.rs`) |
| Host must be an allowed IP or this computer's name; Origin must match on plain HTTP | `host_must_be_an_allowed_ip_or_this_computers_name`, `origin_must_match_the_host_on_plain_http` (`net.rs`), `host_and_origin_are_checked` (`tests.rs`) |
| Session tokens are stored as hashes only; Forget All closes every stream | `only_token_hashes_are_stored_and_forget_closes_streams` (`runtime.rs`), `two_tablets_get_events_and_forgetting_closes_them` (`tests.rs`) |
| The read model carries no serial, token, Wi-Fi value, key, path or foreign LAN address | `dto_never_carries_made_up_secrets` (`tests.rs`) |
| Oversized bodies are refused; slow and broken clients cannot stall the server | `oversized_bodies_are_refused`, `slow_and_broken_clients_cannot_stall_the_server` (`tests.rs`) |
| Enable / disable / port change / taken port follow the setting live | `server_lifecycle_follows_settings_and_reports_taken_ports` (`tests.rs`) |
| The pairing code stays in the URL fragment | `pairing_url_keeps_the_code_in_the_fragment` (`mod.rs`) |

### 10.1b TLS on one port, and the typed settings table

| Scenario | Automated coverage |
|---|---|
| Both schemes on one port; a session never crosses schemes; the cookies are separate names | `both_schemes_share_the_port_and_never_share_sessions`, `a_session_never_crosses_schemes` (`runtime.rs`) |
| Garbage or a stalled first byte never reaches the page | `garbage_and_stalled_first_bytes_never_reach_the_page` (`tests.rs`) |
| HTTPS only: plain HTTP gets a hint page with no data; HTTP only: TLS is not answered with the page | `the_connection_choice_switches_schemes_without_a_restart` (`tests.rs`) |
| Origin matches the scheme of the connection | `origin_must_match_the_scheme_of_the_connection` (`net.rs`) |
| Secure-only values (Wi-Fi name/password, custom address, relay port) exist only over HTTPS; the password is write-only; the plain SSE snapshot says the same | `secure_only_values_stay_behind_https` (`tests.rs`) |
| Video ranges work over HTTPS | `video_ranges_work_over_https_too` (`tests.rs`) |
| Forget All closes both kinds of streams | `forget_all_closes_both_kinds_of_streams` (`tests.rs`) |
| The certificate is made once, loads back the same, is replaced when corrupt, and is private on disk | `a_new_pair_loads_back_with_the_same_fingerprint`, `a_corrupt_file_makes_a_new_certificate` (`cert.rs`) |
| Every settings leaf is listed in the typed table or in the exclusion list with a reason; row pointers exist | `every_setting_is_listed_or_excluded` (`specs.rs`) |
| Excluded values are never sent; writes are validated against the row; rows follow monitor and condition | `excluded_values_are_never_sent`, `writes_are_validated_against_the_row`, `rows_follow_their_monitor_and_condition` (`specs.rs`) |

### 10.2 Actions & settings

| Scenario | Automated coverage |
|---|---|
| The write list is the fixed typed enum; unknown actions are refused | `action_enum_is_the_fixed_list` (`tests.rs`) |
| Every action and refusal follows the desktop state (simulator phases, monitor, named fields) | `every_action_and_refusal_follows_desktop_state` (`tests.rs`) |
| A tablet write reaches a dirty desktop draft and back; the user's own edit wins | `tablet_settings_reach_the_desktop_draft_and_back` (`tests.rs`), `the_draft_follows_the_live_settings` (`ui/mod.rs`) |
| The new `Web` keys join the Save whitelist and the upgrade fixture | `merge_settings_draft_matches_documented_contract`, `flat_fixture_changes_every_setting`, `flat_settings_file_migrates_without_losing_a_value`, `a_dotnet_file_is_taken_over_cleaned_and_saved_in_the_new_format` (`ui/settings.rs`, `settings.rs`, `settings_upgrade.rs`) |

### 10.3 Video

| Scenario | Automated coverage |
|---|---|
| Range/206 serving; a shot id cannot escape the store through the URL | `video_ranges_and_traversal_are_safe`, `shot_ids_cannot_escape_the_store` (`tests.rs`, `video.rs`) |
| Range parsing: full, single, suffix, invalid, multi-range | `ranges_cover_full_single_and_suffix_requests` (`server.rs`) |
| A saved clip is probed for browser-playable H.264/yuv420p before caching | `probe_recognises_browser_video` (`video.rs`) |
| "Load Previous Shots on Startup" defaults to off: a fresh session starts with an empty list; saved shots stay on disk and in the sessions browser; files that store the key keep it | `a_fresh_start_lists_no_earlier_shots`, `earlier_shots_are_listed_at_startup_only_if_wanted` (`state.rs`), `flat_settings_file_migrates_without_losing_a_value` (`settings.rs`) |

### 10.4 Gates after this round

| Command | Result |
|---|---|
| `cargo test` | 971 + 17 = 988 passed, 0 failed |
| `cargo clippy --all-targets -- -D warnings` | clean |
| `cargo build --release` | ok (binary 24,967,536 B vs 24,477,704 B baseline, +478 KiB) |

**Manual/GUI:** verified in an isolated kwin-mcp virtual session and a headless
browser at the required sizes; see the scratchpad `web/shots/`. **Not tested on a
physical iPad** — current Safari/Chrome/Firefox only.

## 11. Search Network (user-started scan of the private networks)

`src/open_connect/network_search.rs` walks the private IPv4 networks of the
computer's own adapters and connects to the known simulator ports, keeping
every connection that answered (GSPro accepts exactly one connection, so the
socket the scan made is the socket the session runs on). The backend owns the
running scan; the button and the results panel are shared by the Simulator
settings section and the chooser window (`src/ui/network_search.rs`). Only a
click starts a search, only a click on a row connects, and a picked row's
address and port are stored as the fixed address.

### 11.1 The scan module (`network_search.rs`)

| Scenario | Automated coverage |
|---|---|
| A loopback listener answers and keeps one connection; the scan finds it | `loopback_answer_keeps_one_connection` |
| Cancelling keeps nothing open | `cancel_keeps_nothing_open` |
| Private IPv4 space only: 10/8, 172.16/12, 192.168/16; public never scanned | `private_space_boundaries` |
| Slice shapes: /32 is the host, a /24 loses network and broadcast | `hosts_of_slice_shapes` |
| Port wording matches `open_connect::discovery::by_port` | `labels_match_the_app_wording` |
| Names are cleaned of control characters and capped | `names_are_cleaned_and_capped` |
| The mDNS reverse-PTR question and parser | `ptr_question_and_parse` |
| NetBIOS node status: the 50-byte query is the RFC 1002 spec (id, flags, one question for the encoded "*" name, type NBSTAT, class IN) | `netbios_question_is_the_fifty_byte_spec` |
| NetBIOS replies: the work-station name comes from the first entry with suffix 0x00 and no group flag; a truncated reply, a wrong transaction id or a missing response bit name nothing | `netbios_reply_names_the_work_station` |

### 11.2 Wiring

| Scenario | Coverage |
|---|---|
| The chosen row's connection is the one the session runs on; the rest close | code path: `backend.rs` `SearchNetworkChoose` -> `OpenConnectManager::install_preconnected` -> `connect_and_run` takes it before connecting by address |
| A searched connection that falls over at once says GSPro accepts one connection | `connect_and_run` snackbar window (`SEARCH_FAIL_HINT_WINDOW`) |
| A picked row's address and port are stored as the fixed address | `backend.rs` `SearchNetworkChoose` -> `update_settings` |

**Not run yet (phase 2):** the module's tests and the wiring above are written
but not executed; the live scan against real simulators needs hardware.

## Phone-triggered app update (K)

Unit and API tests (`cargo test`, all in `src/web/tests.rs` and
`src/update_marker.rs`):

| Case | Test |
| --- | --- |
| Marker serves one run, then is gone | `a_fresh_marker_is_taken_once_and_then_gone` |
| Stale / broken / foreign / other-version markers deleted and ignored | `stale_broken_and_foreign_markers_are_deleted_and_ignored` |
| Marker next to the device file, device file untouched | `the_phone_marker_sits_next_to_the_device_file_and_serves_one_run` |
| Update card HTTPS-only; plain HTTP gets no version and a 403 on the actions | `the_update_card_is_https_only_and_plain_http_gets_no_version` |
| Refusals: no update, changed version, cannot self-update, busy update, running download, tracked putt | `update_install_refuses_with_a_reason_and_waits_for_busy_work` |
| One update at a time on a second trigger | same test, second install while installing |
| A held port refuses with a reason | `a_port_someone_else_holds_refuses_with_a_reason` |

Manual (needs a desktop): the Settings > Phone & Tablet Page row "On for this
run, after an update from the phone" with Turn Off while the override is live;
the full-screen phone progress and its three messages against a computer that
really restarts; the desktop close-ask being bypassed by an install.
**Not run:** the two-builds + fake-release-server end-to-end — the installer
downloads HTTPS-only against compiled-in trust roots, so a local server cannot
be trusted without a test knob that would weaken the invariant
(`docs/update-from-phone.md`).

## Phone-triggered update: what only a real machine can prove (K review)

The installer downloads over **HTTPS only** (`https_only(true)` in
`src/updates.rs`) against reqwest's compiled-in trust roots. There is no way
to point it at a test certificate store without adding a trust-injection knob
that would weaken the invariant for everyone, so the two-local-builds +
fake-release-server end-to-end run was **not done**. What that leaves unproven:

- **Linux**: the archive really replaces the running program, the new version
  really starts from `start_installed_update`, and the one-run marker really
  brings the page back once on the saved port with the setting off.
- **macOS**: the `/bin/sh` bundle-swap script really waits for the old process
  (its logic has a unit test with a fake opener; the script itself, the
  `kill -0` wait and the `exec` of the opener have not run on a Mac), and
  Gatekeeper/Translocation behaves with the swapped bundle.
- **Windows**: the zip really replaces the locked program file (the
  staging/rename-aside layout has unit coverage; the live file lock, UAC and
  the restart have not run on Windows).
- The phone's two-second reconnect and its three-minute message against a
  computer that really goes away and comes back.

Covered by `cargo test` instead: the marker lifecycle (fresh, stale, broken,
foreign, other-version, used-once; the device file untouched), the HTTPS-only
card and the 403 over plain HTTP, every refusal including the version re-check
and one-update-at-a-time, and a held port refusing with a reason. See
`docs/update-from-phone.md` for the user-facing side.

### Source-table anomalies the optimizer must keep skipping

- The 2010 driver fitting chart's spin does not reproduce its own quoted
  example (launch angles do); the chart is used for ball speed only.
- The women's 2023 average prints a 3-wood spin of 2595 rpm, an anomaly
  confirmed at 4x zoom on the source graphic; it is left out and the row
  interpolates from the other tour alone.
