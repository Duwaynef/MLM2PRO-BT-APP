# 04 — Session Start, Arm/Disarm, Shot Data & File Transfer (Phases F–H)

Command/event IDs, enums, and JSON schemas live in [01-constants-and-schemas.md](./01-constants-and-schemas.md). Rust: `src/launch_monitor/mlm2pro/rdc_zmq/`, `src/launch_monitor/mlm2pro/file_transfer.rs`.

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
- Messages: `InitFileTransfer`, `RequestChunk`, `ChunkInfo`, `DownloadFileCommandData` (`chunk_count`, `chunk_index`, `chunkSize`, `chunk_size`, `ident`).
- Each chunk is CRC32-checked; a CRC mismatch, chunk-index mismatch, undecodable request, or missing blob terminates the transfer. Each reply is `ChunkInfo` (frame 0) + blob (frame 1).
- File-ready events: `9012` swing video, `9002` RIFF, `9030` shot log, carrying filenames.
