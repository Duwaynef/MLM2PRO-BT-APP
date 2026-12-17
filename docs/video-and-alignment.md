# Video Replays & Alignment

In **Wi-Fi + Bluetooth (Full Features)** mode, the MLM2PRO's own cameras become available inside this app. You can use them to **line up and level** the unit before you play, and to **watch slow-motion replays** of every shot.

> **Requirements:** These features need **Wi-Fi + Bluetooth (Full Features)** mode (see [Connecting Your Launch Monitor](launch-monitor.md)) and the free **FFmpeg** video tool. The Windows and Linux releases bundle an LGPL FFmpeg build next to the app; on macOS install it from your package manager (see the install guide for [Windows](install-windows.md), [macOS](install-macos.md), or [Linux](install-linux.md)). In **Bluetooth Only** mode there is no video.

## The Two Camera Views

The MLM2PRO has two cameras, and the app shows each one:

- **Impact Vision:** A close-up of the hitting area, used to see the ball and club at impact.
- **Shot Vision:** A wider, down-the-line view showing where the ball heads.

## Opening the Alignment Window

Click **Alignment** or **Shot Replays** in the top bar. A separate window called **MLM2PRO — Alignment & Shot Replays** opens with two tabs: **Alignment** and **Shot Replays**. Each button opens the window on its own tab. Close it with the **Close** button, which also stops all camera streams so the unit is free to track shots.

## Lining Up Your Launch Monitor (Alignment Tab)

Good alignment matters because the MLM2PRO measures direction relative to where it is pointing. If it is aimed a little left, every shot looks a little right of where it really went.

1. Place the MLM2PRO behind the ball as Rapsodo recommends and connect it in Wi-Fi mode.
2. Open **Alignment** and choose the **Impact Vision** or **Shot Vision** view.
3. Tick **Center line** to draw a guide line over the video. Turn the unit until the line points down your target line.
4. Turn **Ball Placement: ON** to show where the ball should sit in the hitting area. Place your ball on the target.
5. Watch the **Unit Level** readout under the video. It tells you **Tilt the unit forward to level** or **Tilt the unit back to level** until it says **Your unit is level.**
6. Click **Start Session**. The camera turns off while you play so the unit can focus on tracking shots. Click **Re-align** whenever you want to check again.

If the level readout stops updating (**Level readout paused**), click **Refresh** to restart it. Ticking **Keep Alignment Level Sensor Active** in **Settings** -> **Video & Alignment** does this for you automatically.

**Require alignment before every session**

**Require alignment before session** in the Alignment window and **Require Alignment Before Session** in **Settings** -> **Video & Alignment** are the same setting. It is on by default, and changing it takes effect immediately. (Updating from a version where it was off by default turns it on once.)

- **On:** The Alignment window opens by itself when a new Wi-Fi session starts, and hitting stays paused until you click **Start Session**.
- **Off:** Alignment is skipped. The launch monitor still connects **disarmed** — it is armed when you click **ARM** or when your simulator tells it to (GSPro's "ready for shots"), like the official Rapsodo app.

## Watching Shot Replays

When **Automatically Download Shot Videos** is ticked (it is by default), the app downloads each shot's video clips from the MLM2PRO a few seconds after the shot. A shot has up to two clips:

- **Angle 1 — Down-The-Line (Shot Vision):** the swing video recorded by the MLM2PRO's radar camera.
- **Angle 2 — Impact Vision:** a close-up of the ball and club at impact, built from the high-speed frames the unit records for its own Impact Vision feature (the app assembles them into a clip on your computer, exactly like the official Rapsodo app does).

With **Open Shot Replay After Each Shot** ticked (default), the **Shot Replay** window opens by itself and plays as soon as a shot's video arrives. The swing video usually comes first; the impact video joins it side by side in the same window as soon as it has arrived, and both play from the start if the swing video was already over.

**From the Shot Data table**

1. On the **Home** page, find the shot in **Shot Data**.
2. Click its **Replay** button. Hover over the button to see how many clips the shot has.
3. A **Shot Replay** window opens with the shot's numbers and video controls:
   - **Angle:** Pick **Angle 1**, **Angle 2**, or **Side by side**.
   - **Play / Pause / Stop**, **Replay from start**, and the seek bar. The picture follows while you drag it.
   - **Step one frame back / forward** to study impact frame by frame.
   - **Speed:** **0.10x**, **0.25x**, **0.50x**, or **1.00x** for slow motion.

**From the Alignment window**

Click **Shot Replays** in the top bar (or open the **Shot Replays** tab) to browse all listed shots that have a video. It shows the same numbers and video controls as the **Replay** button. Pick a shot from the list, or go through them with **Older** and **Newer**.

## Video Settings

In **Settings** -> **Video & Alignment**:

| Setting | What it does |
| --- | --- |
| **Require Alignment Before Session** | Opens Alignment before each Wi-Fi session (see above; default on). Applies immediately. |
| **Automatically Download Shot Videos** | Saves each shot's clips so you can replay them. |
| **Open Shot Replay After Each Shot** | Opens the Shot Replay window and plays the video by itself when it arrives (default on). |
| **Keep Alignment Level Sensor Active** | Keeps the level readout from pausing while you align. |
| **Load Previous Shots on Startup** | Lists the shots of earlier sessions when the app starts (see [Shot History](shot-history.md)). |
| **Save Each Session in Its Own Folder** | One folder per session instead of one per shot. |
| **Video Frame Rate** | Live video frame rate, 5 to 30 fps (default **15**). Lower it if video feels sluggish. |
| **Video Resolution** | Size the live video is decoded at (default **640 x 360**). Lower it on older computers. |

Shots and their videos are **never deleted automatically** — only an explicit delete (Clear All with "Delete ... From Disk", or a session's **Delete...**) removes them.

## Where Videos Are Stored

Shot videos live in the **shots** folder inside the app's data folder, together with the shots' numbers:

```text
shots/
  session-20261215-170151/               (date and time the app was opened)
    shots.csv                            (the numbers of all shots)
    shot-001734567890-12.json            (one shot: time stamp + shot number)
    shot-001734567890-12_angle_1.mp4     (Down-The-Line swing clip)
    shot-001734567890-12_angle_2.mp4     (Impact Vision clip, if there is one)
```

With **Save Each Session in Its Own Folder** off, each shot has its own folder instead.

The exact location is shown at the bottom of **Settings** -> **Video & Alignment** (**Saved shot data and videos are stored in ...**). Videos are downloaded to a temporary file and moved straight into the shot's folder; nothing is kept in a separate cache, and nothing in `shots` is ever pruned automatically. See [Shot History & Your Files](shot-history.md) for the data folder on each system.

## How FFmpeg Is Used

The MLM2PRO streams live video and stores clips in formats that need decoding. The app runs **FFmpeg** in the background to turn them into pictures it can draw, and to assemble the Impact Vision clip from the unit's high-speed frames. Nothing is uploaded anywhere; it all happens on your computer.

The Windows and Linux releases ship an **LGPL FFmpeg build** (`ffmpeg.exe` / `ffmpeg`) next to the app, with its license and attribution in **FFMPEG-LICENSE.txt**. When encoding (putt replays, Impact Vision clips), the app prefers your graphics card's encoder and otherwise uses the LGPL-compatible **OpenH264** software encoder, falling back to **libx264** only when that is unavailable — so the bundled build works out of the box.

The app looks for FFmpeg in this order:

1. The same folder as the app program.
2. Every folder on your system **PATH**.
3. Standard install folders: **Windows** WinGet, Scoop, and Chocolatey folders, `C:\ffmpeg\bin`, `C:\Program Files\ffmpeg\bin`. **macOS** `/opt/homebrew/bin`, `/usr/local/bin`, `/opt/local/bin`. **Linux** `/usr/local/bin`, `/usr/bin`.

## Fixing Video Problems

- **Video tiles say "ffmpeg missing" or "ffmpeg not found":** On Windows and Linux the release bundles FFmpeg next to the app — make sure you extracted the whole zip/tar and that **ffmpeg.exe** / **ffmpeg** is still beside the program. On macOS install FFmpeg (see your install guide), then **quit and reopen the app**. Check it in a terminal with `ffmpeg -version`.
- **Stuck on "Connecting…" or "No picture right now":** Make sure the MLM2PRO card shows **CONNECTED**. Close the Alignment window and open it again. Check that your computer's firewall is not blocking the app on your home network.
- **Choppy or laggy video:** Lower **Video Frame Rate** and **Video Resolution**, and keep the computer close to your Wi-Fi router.
- **No Replay clips:** Make sure **Automatically Download Shot Videos** is ticked and you are in Wi-Fi mode. Clips appear a few seconds after the shot.

More help: [Troubleshooting](troubleshooting.md#video-and-ffmpeg).
