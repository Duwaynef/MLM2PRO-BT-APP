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
| Status poll, every 3 s | `c009080000000000` | reply byte 4: `00` while the camera restarts the stream after a mode change, `01` once settled (VM capture, every restart); bytes 5–6 briefly non-zero right after an exposure change (`44be`, `b7aa`), meaning not proven |

The complete per-control map (every Synapse 4 control) is in **Full Synapse
control map** below.

Low light compensation is **not** a Razer command: it is the standard Camera
Terminal selector `0x03` (`CT_AE_PRIORITY`, V4L2 `exposure_dynamic_framerate`),
`1` = on (may lower the frame rate), `0` = off. The app's "Keep Frame Rate in
Low Light" is the same switch, inverted.

HDR is **not** backlight compensation: Synapse never sent PU selector `0x01`.

Resolution / frame rate is plain UVC probe/commit (1080p60 = format 2, frame 13,
interval 166666); no Razer command, no `wCompQuality` (always 0).

## Startup restore after a replug (Synapse)

In order: queries `c00101`/`c00102`/`c00103` (replies are the ASCII
serial: never log or send), `c00e04` metering, `c00e05` compensation,
`c00a01` focus mode, CT zoom `0x6e`, CT pan/tilt 0, CT AE priority 1, `c00e02`
2D NR, `c00301` (firmware version, see Identity reads), PU power line 2
(60 Hz), `c00e03` mirror, PU brightness/contrast/saturation `0x80`, `ff06`
tracking, `c00e01` 3D NR, `ff01010300000000` (reply `84…`), `ff02` HDR,
`c008010000000000`, `c00e09` picture quality.

`ff01 01 03` is lens distortion compensation on and `c008 01 00 00` is the
watermark off (both mapped in the VM capture below).

**Identity reads** (confirmed 2026-12-23 against Synapse's device page, the
**?** at the top right of the Kiyo tab):
- `c00101`, `c00102`, `c00103`: the serial number, 5 ASCII characters per reply
  in bytes 3–7; the three replies joined give the 15-character serial Synapse
  shows. **Never log, display remotely or send it.**
- `c00301`: firmware version, reply `00 00 01 00 06 01 00 00` = bytes 2–5 =
  `1.0.6.1` (Synapse: "Firmware version: 1.0.6.1").

None of the four changes anything; still never send them from the app without
a reason (the serial must not end up in logs).

## Full Synapse control map (VM capture, 2026-12-23)

Source: Synapse 4.0.86 in the Windows VM (patched QEMU passthrough), host-side
usbmon, one control changed at a time with a timestamped click log. Files in
`research/tests/kiyo-ultra-vm-settings-map-2026-12-23/` (git-ignored):
`synapse3-every-setting.pcap` (first 512 bytes per packet: every control
transfer, video only as headers), `synapse3-click-marks.log` (epoch + control),
`usbmon_summary.py`, `cmds.py`. **Save was never pressed**; everything was put
back to its starting value, so the camera kept what it had.

XU = Razer `SET_CUR` unit 6 selector 1 (8 bytes, byte 0 first). The camera
echoes the value in its `GET_CUR` selector 2 reply. CT = Camera Terminal
(unit 1), PU = Processing Unit (unit 3), standard UVC.

### Camera tab

| Control | Sent | Values |
|---|---|---|
| Zoom | CT `0x0b` zoom absolute | 100–400 (1.0x–4.0x); greyed out at 1440p/4K while lens distortion compensation is on |
| Pan & Tilt (pad + arrows) | CT `0x0d` pan/tilt absolute, 2 x int32 LE | step 3600, ±36000 |
| Zoom presets 1–5, shortcut key | (none of their own) | Synapse stores zoom/pan per preset and sends CT `0x0b` + `0x0d` |
| Auto focus off | CT `0x08` focus auto `00`, then CT `0x06` focus absolute | focus absolute 1–450 (manual slider) |
| Auto focus on | CT `0x08` `01` | then re-sends `c00a01…` and `ff06…` |
| Focus mode | XU `c00a01 <m> 00 00 00 <l>` | m: `00` Standard, `01` Face |
| Focus lighting | (same command, byte 7) | l: `00` Standard, `01` Stylized |
| Focus tracking | XU `ff06 <t>` | t: `00` Responsive, `01` Passive (always sent after `c00a01`) |
| Auto exposure on | CT `0x02` AE mode `08` (aperture priority) | then re-sends metering + compensation |
| Metering | XU `c00e04 <m>` | `00` Average, `01` Center, `05` Face |
| Compensation | XU `c00e05 <v>` | v 0–60 (`00`–`3c`), EV = (v − 30) / 10, default `1e` = 0 |
| Auto exposure reset (↺) | XU `c00e04 00` + `c00e05 1e` | Synapse-side defaults |
| Auto exposure off | CT `0x02` AE mode `01` + CT `0x04` exposure_time_absolute **2047** (max), then XU ISO + shutter | Synapse parks the UVC exposure at its maximum and sets the real shutter with the XU command (why the app never sends `exposure_time_absolute`) |
| ISO (manual exposure) | XU `c00901 <i>` | i `01`–`07` = 100, 200, 400, 800, 1600, 3200, 6400 |
| Shutter speed (manual) | XU `c00905 <µs, 32-bit big-endian in bytes 3–6> 00` | 500 µs (1/2000) … 100000 µs (1/10). Steps seen: 500, 1000, 1250, 2000, 2500, 3125, 4000, 5000, 6250, 8333, 10000, 11111, 13333, 16666, 20000, 25000, 30303, 33333, 40000, 41666, 50000, 58823, 62500, 66666, 76923, 83333, 90909, 100000 (slider clicked 1–10 px apart; a step between two clicks could be missing) |

Every ISO/shutter change re-sends AE mode `01` + exposure 2047 + the old ISO +
shutter, then the new value. Every metering/compensation change sends the old
metering, the compensation, then the new value.

### Processing tab

| Control | Sent | Values |
|---|---|---|
| Resolution | standard UVC probe/commit only | Synapse lists 4K30, 1440p30, 1080p60, 1080p30, 720p60, 720p30, 480p60, 480p30, 360p60, 360p30 (MJPEG). Commit seen: 4K30 = format 2 frame `0x12` interval 333333; 1080p60 = format 2 frame `0x0d` interval 166666 |
| Auto MJPEG quality | XU `c00e09 01 00 00 <q> 00` | q `05` Performance, `07` Quality |
| Manual MJPEG quality | XU `c00e09 00…` then `c00e0b <v>` | v 10–90 decimal (`0a`–`5a`); switching to manual starts at 80 |
| HDR | XU `ff02 <0/1>` (+ `ff07 <room>` when on) | room `00` Dark, `01` Bright |
| Lens distortion compensation | XU `ff01 <on> 03` | `ff01 01 03` on, `ff01 00 03` off; field of view 72.5° on, 82° off |
| Low light compensation | CT `0x03` AE priority | `01` on, `00` off (confirmed) |
| 2D noise reduction | XU `c00e02 <0/1>` | always sent together with 3D |
| 3D noise reduction | XU `c00e01 <0/1>` | always sent after 2D |

**Stream restarts** (Synapse re-commits the stream a few seconds later, poll
byte 4 drops to `00`): HDR, HDR room, lens distortion compensation, MJPEG
quality (auto/manual, mode and level), watermark on/off/position, resolution.

### Image tab

| Control | Sent | Values |
|---|---|---|
| Brightness, contrast, saturation | PU `0x02`, `0x03`, `0x07` | 0–255, default 128 |
| Image presets | PU only | Default 128/128/128 + WB auto; Cool 85/120/180 + WB manual 3700 K; Vibrant 90/150/170 + WB auto; Warm 110/128/140 + WB manual 6000 K; Custom = the user's own values (128/128/128 + auto here). Order: brightness/contrast/saturation |
| White balance | PU `0x0b` auto `01`/`00`, PU `0x0a` temperature | 2800–7500 K, step 10; every change re-sends brightness/contrast/saturation |
| Anti-flicker | PU `0x05` power line | `01` 50 Hz, `02` 60 Hz |
| Watermark | XU `c00801 <on> <pos>` | on `01`/off `00`; pos `00` bottom right (default), `01` top left, `02` top right, `03` bottom left, `04` top centre, `05` bottom centre. Burned into the video by the camera ("SHOT ON RAZER KIYO PRO ULTRA"); Synapse allows it at 1080p and up |
| Mirror video | XU `c00e03 <0/1>` | |
| Windows UVC Settings | opens the Windows camera dialog | not a camera command |

Not in Synapse at all (standard UVC only, from `v4l2-ctl --list-ctrls-menus`):
sharpness (PU `0x08`, 0–255, default 128), gain (0–255, default 0; read 180
here), backlight compensation (0–1). The camera also offers YUYV and H264
(up to 1080p) and NV12 (up to 4K) besides MJPEG (MJPEG 5–60 fps up to 1080p,
5–30 fps at 1440p/4K).

Microphone: when the camera connects, Windows' own audio driver (not Synapse)
sets the USB Audio feature unit 5 on interface 2: selector 1 (mute) `00`,
selector 2 (volume) `0x1e00` (max reported `0x1e00`, min `0`). Synapse has no
microphone control.

### Startup restore after a camera reset (VM capture)

The camera re-enumerated once mid-session; Synapse then read the serial-like
`c00101`–`c00103` and wrote its whole profile in this order: `c00e04`,
`c00e05`, `c00a01`, CT zoom, CT pan/tilt (twice), CT AE priority, `c00e02`,
`c00301` (read), PU power line, `c00e03`, PU brightness, `ff01 01 03`,
`ff02 00`, `c00801 00 00`, `c00e09`, `ff06`, `c00e01`, PU contrast, then the
same list again, then PU saturation.

### Save (online sources, 2026-12-23)

Synapse's Save (`c003a8`) stores the Razer settings in the camera's memory:
Razer's master guide ("Save and store Razer Synapse settings to your camera and
use them on other applications"), and the open-source macOS app kiyo-control
(its `save-to-camera` sends the same thing). Per kiyo-control, standard UVC
settings (zoom, brightness …) are not kept across a replug. Razer's support FAQ
says to turn the preview off before unplugging so the camera can store its
advanced settings. Verified 2026-12-23 with a replug test (cameractrls,
`c003a8` alone): Mirror on + Save stayed mirrored after a replug with no
command sent; Mirror off + Save came back normal after the next replug
(frames in `research/tests/cameractrls-kiyo-ultra-live-2026-12-23/save-replug/`).

### Measured effects (cameractrls live test, 2026-12-23)

Files: `research/tests/cameractrls-kiyo-ultra-live-2026-12-23/full-sweep/`.
- Replies: `c00e…` and `c00905` keep the byte places; `c00901`, `c00801`,
  `c00a01` move bytes 3–6 one place up (sent `c00901 07` → `00 00 07 …`;
  `c00a01` lighting stays in byte 7). `ff…` commands always reply zeros.
- ISO 100→6400 and shutter 1/2000→1/30 raise brightness step by step. A shutter
  longer than one frame has no effect (flat above 1/30 at 30 fps; 1/30→1/10
  still brighter at 5 fps).
- Compensation works both ways when AE has room (−3 / 0 / +3 EV: YAVG 20 / 96 /
  111 with low light compensation on); in a dark room + values saturate.
- 3D NR off roughly doubles frame-to-frame noise; 2D NR has a small effect.
- HDR, lens distortion, watermark and MJPEG quality changed **while a stream
  runs** do nothing until the next stream start; the stream does not stall or
  drop frames (no restart by the camera itself).
- MJPEG auto is a bitrate controller: the camera changes its JPEG quantization
  tables every 10 frames, stepping toward a target, and a new stream starts from
  the tables the last one ended with (so 3–4 s samples are misleading). Settled
  (25 s, luma table sum, lower = less compression; manual 80 = 1477, 50 = 3688):
  1080p60 both ≈ 1400–1477, ~155 KiB (no real difference); 4K30 Performance
  7084–8680, ~575–630 KiB, Quality 5756, ~756 KiB. So Quality = less
  compression at 4K, Performance = less USB bandwidth. Manual levels use fixed
  tables (4K 50/80/90: ~1.0/1.7/2.8 MiB). Always 4:2:2.
- Synapse also re-sends `c00e09 01 00 00 <05/07>` by itself on some resolution
  changes.

## What the app sends (`controls/kiyo.rs`)

`kiyo::commands(key, value, sent)` returns the list in Synapse's order. Room and
quality level are only kept (no command) until their switch allows them; the
switches (`kiyo_ultra_hdr`, `kiyo_ultra_quality_mode`) are in `MODE_SWITCHES`
so saved values are applied after them. Pinned by
`hdr_and_quality_match_the_synapse_captures`. Focus mode (`kiyo_ultra_focus_mode`)
and Focus Lighting (`kiyo_ultra_focus_lighting`) are one command, `c00a01 <mode>
000000 <lighting>`, built from both values (`focus_mode_and_lighting_keep_each_other`).
Lens Correction (`kiyo_ultra_lens_correction`) is `ff01 <on> 03`. The watermark
(`c00801`) is deliberately not offered: it would be burned into the tracked picture.

Stream restarts: `kiyo::RESTARTS_STREAM` (HDR, room, picture quality mode and
level, lens correction; `settings_for_the_next_stream_restart_it`) →
`ControlDevice::restarts_stream`;
the worker counts `ControlState::restart_requests`, the putting window calls
`NativePuttingTracker::restart_camera()`. The worker keeps what the camera
already has per USB connection (`busnum-devnum`), so the reopen after the
restart does not send it again (a replug does). `TrackerSnapshot::opened`
counts only once the first frame arrived, so the panel never reads or sends
while the camera starts (the 17:54 freeze: a GET_CUR of white balance
temperature timed out 2 s after a mode change). Every control request and
failure is in the app log (`Camera controls: ...`). Pinned by
`a_setting_for_the_next_stream_asks_once_for_a_restart`.

The app's `SAVE` is `c003a8…` only, as Synapse sends it (the older owner
captures' extra `c0090a…` is no longer sent; a replug test proved `c003a8`
alone stores the settings).

GUI check 2026-12-23 (real Kiyo, isolated kwin session, usbmon): Focus
Lighting Stylized → `c00a010000000001`, then Focus On Faces → `c00a010100000001`;
Lens Off → `ff01000300000000` + stream restart (wider view after it); Picture
Quality Manual → `c00e09 00…` + `c00e0b 5a…` + stream restart. After a restart
the reopened device re-applies the changed profile values (focus mode first
with lighting 0, then lighting), ending in the right state.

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
