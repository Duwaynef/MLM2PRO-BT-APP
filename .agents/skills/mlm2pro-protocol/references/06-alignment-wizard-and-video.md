# 06 — Alignment Wizard & Video Pipeline

Behaviour spec for `src/launch_monitor/mlm2pro/alignment/`, `src/video/`, `src/launch_monitor/mlm2pro/ui/alignment_window/`. Wire IDs per `01`/`04`. Zero PII.

---

## 1. Wizard

| Step | Purpose | Shows | Can continue |
|---|---|---|---|
| 1 | Aim the unit | Camera view with the centre line only | always |
| 2 | Level the unit | Level gauge; the stream keeps running | only when level |
| 3 | Place the ball | Camera view with the hitting-area boxes | starts the session |

- It opens by itself once, when the first RTSP stream succeeds. A shot in progress closes it, and closing it resets it to step 1.
- Wording, sizes and styling are the connector's own choice and live in `ui/alignment_window/`.
- Show a warning while a 3rd-party session is active, and a message while there is no stream or it failed.
- The unit stands about 7.5 ft from the ball, with the centre line on the target.

## 2. Cameras
- GS is the impact camera, RS the wide camera that shows the ball and the hitting area. The user can switch between them.
- GS fills its area; RS keeps the ratio 1536:1440.

## 3. Level
- The device decides: `tiltAngleStatus` is `"OK"`, `"tiltedTooFront"` or `"tiltedTooBackwards"`. An empty string means no change. Do not apply a threshold of your own.
- Tilted to the front: raise the front. Tilted backwards: raise the back.
- `tiltAngleStatusScore` (default `0.0`) is the reading in degrees. About ±0.3 counts as level.

## 4. Ball Placement
- The larger area gives ball data only. Club path and angle of attack need the ball in the smaller club-data area, which gives ball data as well.
- On RS, one of the two areas is shown at a time (ball by default). On GS both are drawn together.

---

## 5. Overlay Geometry

Coordinate spaces: **RS** (`rx/ry`, `narrowrx/ry`, `x1`, `x2`) = `1536×1440`; **GS** (`gsrx/ry`, `gsNarrowrx/ry`) = `480×640`. Mapping is a pure linear sensor->view scale; no rotation, flip, or letterbox.

### 5.1 RS
- Ball box (ball area active): segments `r3→r4→r1→r2→r3`.
- Club box (club area active): same ring on `narrowr*`.
- Centre line: `x = (rx4 + rx3) / 2` (integer division, missing = 0), full height.
- Step 1 draws the centre line only.

### 5.2 GS
- Outer box (ball area), with 5 px sensor offsets:
  1. `(gsrx3, gsry3-5) → (gsrx4, gsry4-5)`
  2. `(gsrx4+5, gsry4) → (gsrx1+5, gsry1)`
  3. `(gsrx1, gsry1+5) → (gsrx2, gsry2+5)`
  4. `(gsrx2, gsry2) → (gsrx3, gsry3)`
- Inner box: ring `3→4→1→2→3` on `gsNarrow*` (club area), no offsets.
- Centre line: `x = (gsrx1 + gsrx2) / 2`, full height.
- Step 1 draws the centre line only; step 3 draws boxes and line.

### 5.3 RS Ball-Line Pan
- Only when `x1`/`x2` present; otherwise reset. With view width `W` and container width `P`, if `W != P`:
  `mid = (x1 + x2) / 2`; `i = ((mid - 768) * W) / 1536`; `off = -abs((W - P) / 2)`; `targetX = mid <= 1536 ? off - i : off + i`; if `P > targetX + W` then `targetX += P - (targetX + W)`; apply only when `P <= W`.
- `targetX` is an **absolute container-relative left** (screen left = `stage.min.x + targetX`); move video and overlay together.
- With a portrait stage (480:640) the RS view overflows and is cropped/panned.

### 5.4 View Aspect
- RS video rect uses `1536:1440` (≈1.067, decoded 768×720 matches); GS uses `480:640` portrait. Stretch-fill inside the rect; GS is static (no pan).

## 6. Streams & Events
- `9000` camera started `{CameraId,Fps,Height,Url,Width}`: rewrite `0.0.0.0` -> `192.168.35.1`. `9001` stops the stream and releases the player.
- The URL is always device-provided. RS = `rtsp://<ip>:554/rapsodo/live` HEVC 768×720@20. GS = `rtsp://<ip>:1554/rapsodo/impact` HEVC @5 fps.
- **GS geometry is swapped on the wire:** `9000` says `Width:640,Height:480` but frames are `480x640` portrait; decode with the sensor aspect.
- Bound the frame queue and drop when full; treat a stream without frames for 5 s as stalled.
- `9053` -> ball position: `x1,x2,rx*,ry*` missing = 0; `narrow*`, `gs*` optional; FW adds `y1`, `y2`, `tiltMaxLineY`, `tiltMinLineY`, `isDevicePlaced` (ignored). `9045` is unused.

## 7. Camera Switching & Arm State (live-verified FW `4.1.19`)
- Default camera = **GS**. Alignment runs **disarmed**, so shots are not detected meanwhile.
- **GS start sequence** (`src/launch_monitor/mlm2pro/rdc_zmq/`, `camera_start_plan` + `gs_start_pending`): `10010 {"CameraId":0}` -> `10005` -> wait `2008` -> `10009 {"CameraId":1}` -> `9000` URL (fallback URL above only if `9000` never arrives and no `9001` postdates the request). Starting GS while armed with RS streaming yields `9034`. Suppress auto re-arm while GS is shown.
- Step 2->3 and 3->2 re-select GS. Closing the wizard or starting the session: wake if needed, arm (`10004`), stop GS, start RS. The wizard never sends `StartSession`, `SetSessionInfo`, or `SetGolfClubType`.
