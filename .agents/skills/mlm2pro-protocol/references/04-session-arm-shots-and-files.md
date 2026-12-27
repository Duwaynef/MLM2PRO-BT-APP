# 04 — Session Start, Arm/Disarm, Shot Data & File Transfer (Phases F–H)

Command/event IDs, enums, and JSON schemas live in [01-constants-and-schemas.md](./01-constants-and-schemas.md). Rust: `src/launch_monitor/mlm2pro/rdc_zmq/`, `src/launch_monitor/mlm/file_transfer.rs`.

---

## 1. Phase F — Session State Machine

### 1.1 State & Intent Queue

| Flag | Set by | Cleared by |
|---|---|---|
| `inSession` | StartSession success | EndSession / disconnect |
| `armed` | arm success, `2007`, `DeviceParams` armed | disarm, shot trigger/parameters, `2008`, `DeviceParams` not armed, disconnect |
| `triggered` | shot fired, `State==5`, simulated trigger | `2007`, re-arm, disconnect |
| `sleeping` | sleep event (`2025`) | wakeup, device connected/disconnected |
| camera RS / GS | `(started, streamUrl)` per stream | stream stop / disconnect |

- Intents (arm, disarm, session info, club info, authenticate, end session) are processed first-in, first-out from one bounded queue.
- **Retry convention:** max **3 attempts** while the goal is unmet; success updates the flag; a non-busy failure stops immediately (reconciled later by `DeviceParams`); busy sleeps `1000ms`.

### 1.2 Session Commands, Cameras & Sleep
- **Arm intent (with camera state):**
  1. If sleeping: `WakeupDevice` (`10006`), ≤3.
     **Connector (V3 session, `v3/session.rs`):** it now wakes too — one `WakeupDevice` (`10006`, empty `Data`, no answer awaited) right before an Arm attempt while the unit is known to sleep (sleeping is set by the unit's `2010` sleep-mode / `2011` power-off events, which the connector reads as its Sleep/PowerOff; the APK table's `2024`/`2025` ids are used for the disarm alias and the ball view on the wire, so they are not read as sleep), and again before attempts 2 and 3 of an unconfirmed Arm (≤3 wakes per intent). Never on connect, never for Disarm. Assumption: there is no FW 6 sleep capture yet, so the wake payload and its effect are unverified.
  2. If not armed: `ArmDevice` (`10004`), ≤3. (Sleeping only controls step 1; arming and camera switching always run.)
  3. Camera switch per requested state (below).
- **Camera states:**

| State | On disarm intent | On arm intent |
|---|---|---|
| `DISARM_GS` | start GS | start GS |
| `DISARM_RS` | start RS | start RS |
| `ARM_RS` | no-op | stop GS, start RS |
| `ARM_CLOSE_CAM` / `DISARM_CLOSE_CAM` | stop both | stop both |

- **Start stream** (`10009`, `{"CameraId"}`), ≤3: rewrite host `0.0.0.0` -> `192.168.35.1` in the returned URL. **Stop stream** (`10010`), ≤3.
- **Session info intent:**
  1. Remap `BallType` `6` -> `2` (firmware lacks Chrome Tour).
  2. `SetSessionInfo` (`10008`, encrypted), ≤3.
  3. Only if that succeeded and not yet in session: `StartSession` (`10002`, PT), ≤3.
- **Club info intent:** `SetGolfClubType` (`10021`, encrypted), busy-retry only.
- **End session intent:** if in session, `EndSession` (`10003`), ≤3 -> clear `inSession`.
- **Sleep:** `ConfigureSleep` (`10011`, encrypted); `GetSleepConfiguration` (`10012`).
  **Connector (V3 session):** only under the env var `MLM2PRO_QUERY_SLEEP=1` it sends ONE `GetSleepConfiguration` (`10012`, empty `Data`, 10 s window, read-only) after the session setup and logs `Sleep configuration (read-only): sleep <n>s, off <n>s` or `... not answered`. The answer is read from the command result's `Data` (`{"SleepSec","TurnOffSec"}`) or from event `10010`. It never writes the sleep config. Unverified on hardware: empty `Data` as the payload form (the APK passes `""`), and whether FW 6 answers as a result or as event `10010`.
- **Simulated trigger:** `SimulateTrigger` (`10020`) sets `triggered`.

### 1.3 Wire Reply Windows
`10001` (`{9039,9034}`, `15s`, encrypted), `10009` (`{9000}`, `15s`), `10010` (`{9001}`, `15s`), `10002` (`{9041}`, `10s`), `10004` (`{2007}`, `10s`), `10005` (`{2008}`, `10s`), `10003` (`{2008,9042}`, `10s`), `10012` (`{10010}`, `10s`). Fire-and-forget: `10008`, `10021`, `10011` (encrypted), `10006`, `10020`, `10028`. Commands are serialized (one in flight).

---

## 2. Phase G — Arm / Disarm State Machine

### 2.1 Disarm Intent
1. If armed: `DisarmDevice` (`10005`, empty data), ≤3 (`1000ms` busy sleep).
2. The camera switch **always** runs (table in §1.2).
3. Session and sleep flags are untouched.

### 2.2 Event Handling
- **`DeviceParams` `State`:** `4` -> armed; `0..3` -> not armed; `5` -> triggered (`armed=false`, `triggered=true`). This reconciles lost acks. The same event carries battery, `FwVersion`, and a 3rd-party-active flag (`ble3rd`, normally absent).
- **Shot trigger / shot parameters / dry swing:** `armed=false`, `triggered=true`.
- **`2007 DeviceArmed`:** `triggered=false`, `armed=true`.
- **`2008 DeviceDisarmed`:** `armed=false`; if `triggered`, clear it and, **if in session, auto re-arm** by re-enqueueing the last arm intent (default `ARM_RS`).
- UIs disarm when leaving the play view (`DISARM_CLOSE_CAM`) and re-arm on return (`ARM_RS`).

---

## 3. Phase H — Shot Data & File Transfer

### 3.1 Event Pull & Decryption
- Events with `IsEncrypted` false/absent or unparseable envelopes pass through raw; `IsEncrypted==true` `Data` is decrypted without timestamp; decrypt failure drops the event.
- Unknown or unparseable events are dropped. Do not log high-rate `HittingAreaData`, `BallAlignmentData`, or `DeviceParams` in full.
- `CameraStarted`: rewrite `0.0.0.0` to the device IP (or `192.168.35.1`).
- Shot-trigger and dry-swing events carry no device timestamp; stamp locally.

### 3.2 Manual Radar Capture
`CaptureRadarData` (`10028`), empty data, plaintext, fire-and-forget.

### 3.3 Shot Flow
`9043` (processing) -> `9044`/`9005` shot parameters (or `9047` dry swing) -> optional `9046` club data, `9008`/`9009` detected club, `9012`/`9002`/`9030` files. Derived math (smash, trace synthesis, validity, units) in `01` §9. Only `RIFF` logs are of use to a connector.

### 3.4 Alerts
Low/critical battery, heat warning, sleep, and disconnect events surface as UI warnings. Power-off (`2024`) should be handled as link loss with explicit teardown.

### 3.5 Chunked File Transfer (`ZMQFileTransfer`)
- Transfer port **`64646`**, CurveZMQ key port **`64660`**, download chunk **`65536`** B, upload chunk **`1048576`** B.
- **One client at a time:** a second connection to `64646` restarts the running transfer at chunk 0 and gets no reply itself (FW 4.1.19, 2026-12-16). Download one file after the other, as `ZMQFileTransferHost::launchDownload` does.
- **End every transfer with `stop_transfer:true`, also after the last chunk.** Without it, a client connecting right afterwards got no answer at all in 4 of 4 cases (FW 4.1.19, 2026-12-16); after a stop and 1 s every retry worked. That the stop alone is enough is still to be confirmed on hardware.
- Messages: `InitFileTransfer`, `RequestChunk`, `ChunkInfo`, `DownloadFileCommandData` (`chunk_count`, `chunk_index`, `chunkSize`, `chunk_size`, `ident`).
- Each chunk is CRC32-checked; a CRC mismatch, chunk-index mismatch, undecodable request, or missing blob terminates the transfer. Each reply is `ChunkInfo` (frame 0) + blob (frame 1).
- File-ready events: `9012` swing video, `9002` RIFF, `9030` shot log, carrying filenames.

### 3.6 Impact Vision & Down-The-Line Videos (verified live, FW 4.1.19)
Per shot the device autonomously produces **two** artifacts — there is **no** capture-control
command and **no** `SetSessionInfo`/`StartSession` flag for video (`10008` carries only
`BallType/SessionType/Barometer/Temperature/Handedness`; `10002` is empty):

| Artifact | Device file | Announcement |
| --- | --- | --- |
| Down-The-Line swing video (RS camera, HEVC 1536x1440 @ 40 fps) | `/userdata/riff/videos/RIFF_<DD>_<MM>_<YYYY>_<H>_<M>_<S>.mp4` | `9012 MLMFileReady` `{"FileName","Fps","ShotFrame"}` |
| Impact Vision high-speed frames (GS camera) | `/userdata/riff/RIFF_<same timestamp>.zip` | `9002 MLMRiffReady` `{"FileName"}` |

- Both share the **same `RIFF_<timestamp>` stem**, which ties them to the same shot.
- Per-shot wire order (live capture): `9043` -> ~3 s `9044` -> ~2 s `9046` -> ~1 s `9012` ->
  ~1 s `9002`. Exactly **one** `9012` and **one** `9002` per shot.
- The RIFF zip holds the GS impact frames as `RIFF_<ts>/gscamOuts/frame_<N>_exp_<E>_gain_<G>.png` (640x480 gray, unordered) plus `algoResult.json` and other data; the official app renames them to `%02d.png` by `<N>`.
  **Impact Vision is generated client-side** — the official app downloads the zip over the same
  `ZMQFileTransfer` `:64646` channel and runs, on the phone:
  `ffmpeg -y -framerate 3 -i <extracted>/%02d.png -c:v libx264 -pix_fmt yuv420p -vf transpose=3 <stem>_impact.mp4`
  (retried up to 3x; `transpose=3` matches the GS sensor's 480x640 portrait orientation). It is
  never a video file on the device.
- The official native lib auto-downloads on `9012`/`9002`/`9030` and then issues a
  `RemoveFileOnDevice` (`RemoveFileCommandData{Path}`) to free device storage.
- `9028 MLMVideoRecordEnd` is a log-only no-op in the official lib. `4023 MLMGSStreamEnable` and
  `2014 VideoFile` are legacy FW 3.x RHost mechanisms, irrelevant to FW 4.x post-shot retrieval.
- Beware two event-ID spaces: the wire uses `APIEvent` ids (`9012`, `9002`, `2006`...), while the
  official app's Java layer uses an internal `RDCEventId` space (`2006`=ShotParameters,
  `2014`=HeatWarning, `2018`=SwingVideoFileReady, `2019`=RiffFileReady...). The wire table in `01`
  §6.1 is authoritative for FW 4.x.
- This app implements it in `src/launch_monitor/mlm2pro/riff.rs` + `rdc_zmq/shots.rs`:
  `9012` -> Angle 1 (DTL), `9002` -> extract zip -> generate the Impact Vision mp4 with the same
  ffmpeg command (OpenH264 fallback) -> Angle 2, both attached to the same shot.
