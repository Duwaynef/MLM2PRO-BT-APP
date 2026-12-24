# Razer Kiyo Pro Ultra: what Synapse sends (USB captures)

Source: two USBPcap captures of Razer Synapse on Windows, 2026-12-23, kept in
`research/tests/kiyo-ultra-usb-captures-2026-12-23/` (git-ignored). Camera USB
`1532:0e08`, bus 3 device 6 in both files.

- `kyro-ultra.pcapng`: replug, HDR on + Save, dark → light room + Save, HDR
  off + Save, low light compensation off + Save (once, never back on).
- `kyro-ultra-4k-30-to-1080p-60-performance-to-quality-then-auto-off.pcapng`:
  4K30 → 1080p60, auto quality performance → quality, auto off, manual quality
  to max, then lowest; Save after each.

## Transport

Every Razer command is UVC `SET_CUR` (bmRequestType `0x21`, bRequest `0x01`) to
interface 0, entity (extension unit) 6, selector 1, 8 bytes. The camera's reply
is read with `GET_CUR` on selector 2 (8 bytes, after `GET_LEN` selector 2).
Unit id is found by GUID in the app (`kiyo::UNIT_GUID`), not hard-coded.

The reply repeats the value at the same byte place, e.g. `c00e051e…` →
`0000001e00000000`, `c00e09 01 00 00 07 00` → `0000000100000700`.

## Commands seen (hex, 8 bytes)

| Setting | Command | Notes |
|---|---|---|
| HDR on | `ff02010000000000` then `ff07<room>000000000000` | Synapse always sends the room right after |
| HDR room | `ff07 00…` dark, `ff07 01…` light | sent as `ff0201…` + `ff07..` while HDR is on |
| HDR off | `ff02000000000000` | |
| Auto picture quality | `c00e09 01 00 00 <mode> 00` | mode `05` = performance, `07` = quality |
| Manual picture quality | `c00e090000000000` then `c00e0b <q> 00…` | q seen: 80, 87, 90 (max in Synapse), 10 (lowest) |
| Save (Synapse's Save button) | `c003a80000000000` | the only command per Save, 9 saves seen |
| Status poll, every 3 s | `c009080000000000` | reply bytes 4–6 a scene-dependent number (maybe exposure, not proven); every other reply is zero |

Low light compensation is **not** a Razer command: it is the standard Camera
Terminal selector `0x03` (`CT_AE_PRIORITY`, V4L2 `exposure_dynamic_framerate`),
`1` = on (may lower the frame rate), `0` = off. The app's "Keep Frame Rate in
Low Light" is the same switch, inverted.

HDR is **not** backlight compensation: Synapse never sent PU selector `0x01`.

Resolution / frame rate is plain UVC probe/commit (1080p60 = format 2, frame 13,
interval 166666); no Razer command, no `wCompQuality` (always 0).

## Startup restore after a replug (Synapse)

In order: queries `c00101`/`c00102`/`c00103` (replies are ASCII of what looks
like the serial: never log or send), `c00e04` metering, `c00e05` compensation,
`c00a01` focus mode, CT zoom `0x6e`, CT pan/tilt 0, CT AE priority 1, `c00e02`
2D NR, `c00301` (reply `0000010006010000`, maybe a version), PU power line 2
(60 Hz), `c00e03` mirror, PU brightness/contrast/saturation `0x80`, `ff06`
tracking, `c00e01` 3D NR, `ff01010300000000` (reply `84…`), `ff02` HDR,
`c008010000000000`, `c00e09` picture quality.

**Unknown, never send:** `ff01 01 03`, `c008 01`, `c001 0x`, `c00301`.

## What the app sends (`controls/kiyo.rs`)

`kiyo::commands(key, value, sent)` returns the list in Synapse's order. Room and
quality level are only kept (no command) until their switch allows them; the
switches (`kiyo_ultra_hdr`, `kiyo_ultra_quality_mode`) are in `MODE_SWITCHES`
so saved values are applied after them. Pinned by
`hdr_and_quality_match_the_synapse_captures`.

Stream restarts: `kiyo::RESTARTS_STREAM` (HDR, room) → `ControlDevice::restarts_stream`;
the worker counts `ControlState::restart_requests`, the putting window calls
`NativePuttingTracker::restart_camera()`. The worker keeps what the camera
already has per USB connection (`busnum-devnum`), so the reopen after the
restart does not send it again (a replug does). `TrackerSnapshot::opened`
counts only once the first frame arrived, so the panel never reads or sends
while the camera starts (the 17:54 freeze: a GET_CUR of white balance
temperature timed out 2 s after a mode change). Every control request and
failure is in the app log (`Camera controls: ...`). Pinned by
`a_setting_for_the_next_stream_asks_once_for_a_restart`.

The app's `SAVE` is `c0090a…` + `c003a8…` (from the older owner captures);
these Synapse captures show only `c003a8`.

## Live test on Linux (2026-12-23, 1080p60 MJPEG, dim room)

Script and results: `research/tests/kiyo-ultra-live-fps-2026-12-23/` (ffmpeg
wallclock per frame + `signalstats` YAVG; XU via `UVCIOC_CTRL_QUERY`, unit 6).

| State | fps | brightness (YAVG) |
|---|---|---|
| Low light off, HDR off | 60 | 74 |
| Low light **on** (mid-stream) | 30–40 (AE picks) | 101–105 |
| Low light off again (mid-stream) | 60 at once | 74 |
| HDR on/off **mid-stream** alone | no change | no change |
| HDR on (dark room) **at stream start** | **30** | 89 |
| HDR on (light room) at stream start | **30** | 95 (more neutral color than dark) |
| HDR off at stream start | 60 | 74 |

- **HDR only takes effect when the stream (re)starts**, and then caps 1080p60
  at 30 fps. Synapse restarts its preview (new probe/commit) after changes.
- **An HDR command mid-stream freezes the exposure state**: low light off sent
  together with HDR on left it at 40 fps; HDR off did not undo it; only a stream
  restart brought 60 back.
- Low light compensation (`exposure_dynamic_framerate`) works live, both ways.

## Not measured

Whether the picture quality changes the frame rate or frame size.
