# Video Replays & Alignment

In **Wi-Fi + Bluetooth (Full Features)** mode, the MLM2PRO's own cameras become available inside this app. You can use them to **line up and level** the unit before you play, and to **watch slow-motion replays** of every shot.

> **Requirements:** These features need **Wi-Fi + Bluetooth (Full Features)** mode (see [Connecting Your Launch Monitor](launch-monitor.md)) and the free **FFmpeg** video tool. Every release bundles an LGPL FFmpeg build next to the app, macOS included (see the install guide for [Windows](install-windows.md), [macOS](install-macos.md), or [Linux](install-linux.md)); a package-manager FFmpeg works as a fallback. In **Bluetooth Only** mode there is no video.

## Layouts: Windows or Tabs

**Settings** -> **Appearance** -> **Layout** picks how the main window is arranged:

- **Classic** (default): the pages sit in the main window and **Alignment**, **Shot Replays** and **Putting Cam** open as their own **popup windows**.
- **Cockpit Command**: a slim rail on the left, a hero shot with its numbers, and a detail stage.
- **Canvas Studio**: a floating dock at the bottom and a grid-style Home page.
- **Range HUD**: a status strip, one big stage you can read from the hitting position, and a drawer for the shot history.

In the three newer layouts, Alignment, Shot Replays and Putting Cam are **pages in the main window** (tabs) with a **pop-out** button on the page. Pop out moves the page to its own window; **Bring back** returns it. The camera keeps running while you do this.

## The Two Camera Views

The MLM2PRO has two cameras, and the app shows each one:

- **Impact Vision:** A close-up of the hitting area, used to see the ball and club at impact.
- **Shot Vision:** A wider, down-the-line view showing where the ball heads.

## Opening the Alignment Window

Click **Alignment** or **Shot Replays** in the top bar. A separate window called **Alignment & Shot Replays** opens with two tabs: **Alignment** and **Shot Replays**. Each button opens the window on its own tab. Close it with the **Close** button, which also stops all camera streams so the unit is free to track shots.

## Lining Up Your Launch Monitor (Alignment Tab)

Good alignment matters because the MLM2PRO measures direction relative to where it is pointing. If it is aimed a little left, every shot looks a little right of where it really went.

1. Place the MLM2PRO behind the ball as Rapsodo recommends and connect it in Wi-Fi mode.
2. Open **Alignment** and choose the **Impact Vision** or **Shot Vision** view.
3. Tick **Center line** to draw a guide line over the video. Turn the unit until the line points down your target line.
4. Turn **Ball Placement: ON** to show where the ball should sit in the hitting area. Place your ball on the target.
5. Watch the **Unit Level** readout under the video. It tells you **Tilt the unit forward to level** or **Tilt the unit back to level** until it says **Your unit is level.**
6. Click **Start Session**. The camera turns off while you play so the unit can focus on tracking shots, and the unit stays **disarmed**: it arms when you press **ARM** or when your simulator asks for it. A simulator ready that arrived while the window waited is honoured at Start Session if that simulator is still connected. Click **Re-align** whenever you want to check again.

If the level readout stops updating (**Level readout paused**), click **Refresh** to restart it. Ticking **Keep Alignment Level Sensor Active** in **Settings** -> **Replay & Videos** does this for you automatically.

**Require alignment before every session**

**Require alignment before session** in the Alignment window and **Require Alignment Before Session** in **Settings** -> **Replay & Videos** are the same setting. It is on by default, and changing it takes effect immediately. (Updating from a version where it was off by default turns it on once.)

- **On:** The Alignment window opens by itself when a new Wi-Fi session starts, and hitting stays paused until you click **Start Session**. While it waits the unit stays disarmed; a simulator ready that arrives meanwhile is remembered, and Start Session arms for it while that simulator is still connected.
- **Off:** Alignment is skipped. The launch monitor still connects **disarmed** — it is armed when you click **ARM** or when your simulator tells it to (GSPro's "ready for shots"), like the official Rapsodo app.

## Watching Shot Replays

When **Automatically Download Shot Videos** is ticked (it is by default), the app downloads each shot's video clips from the MLM2PRO a few seconds after the shot. A shot has up to two clips:

- **Angle 1 — Down-The-Line (Shot Vision):** the swing video recorded by the MLM2PRO's radar camera.
- **Angle 2 — Impact Vision:** a close-up of the ball and club at impact, built from the high-speed frames the unit records for its own Impact Vision feature (the app assembles them into a clip on your computer, exactly like the official Rapsodo app does).

With **Open Shot Replay After Each Shot** ticked (default), the **Shot Replay** window opens by itself and plays as soon as a shot's video arrives. The swing video usually comes first; the impact video joins it side by side in the same window as soon as it has arrived, and both play from the start if the swing video was already over.

The video space is preset and held: every video window lays its tiles out from the first frame — from the sizes the two cameras record (or the sizes earlier clips of each angle measured), not from a clip that is still on its way — so nothing shifts when a clip arrives. An empty pane keeps a soft frame while it loads, and the **Last Shot** window holds its video area even for a shot with no video, which reads **No video** in the empty frame.

**From the Shot Data table**

1. On the **Home** page, find the shot in **Shot Data**.
2. Click its **Replay** button. Hover over the button to see how many clips the shot has.
3. A **Shot Replay** window opens with the shot's numbers and video controls:
   - **Angle:** a full-rounded switch — **Shot Vision**, **Impact Vision**, or **Both**.
   - The round **Play / Pause** button, **Stop**, **Replay from start**, and a slim seek bar across the full width of the video; the frame number sits in the readout at the row's end, not beside the bar. The picture follows while you drag the bar.
   - **Step one frame back / forward** to study impact frame by frame.
   - **Speed:** one segmented pill — **0.1×**, **0.25×**, **0.5×**, or **1×** — for slow motion.
   - The round **loop** toggle: on, the clip starts over at the end instead of stopping.

**From the Alignment window**

Click **Shot Replays** in the top bar (or open the **Shot Replays** tab) to browse all listed shots that have a video. It shows the same numbers and video controls as the **Replay** button. Pick a shot from the list, or go through them with **Older** and **Newer**.

## Video Settings

In **Settings** -> **Replay & Videos**:

| Setting | What it does |
| --- | --- |
| **Require Alignment Before Session** | Opens Alignment before each Wi-Fi session (see above; default on). Applies immediately. |
| **Automatically Download Shot Videos** | Saves each shot's clips so you can replay them. |
| **After Each Shot** | What opens when a new shot's video has been downloaded: the full **Shot Replay Window** (default), the **Video Popup** (just the video above your simulator, closing by itself), or **Don't Show**. |
| **Wait for Both Videos** | The second video arrives a few seconds after the first. On (default): both start together. Off: the first plays right away, then both. |
| **Shot Replay Window: Videos** | Video 1, video 2 or both. Also remembers what you choose in the window. |
| **Video Popup** | Which videos it shows, side by side or top and bottom, how long it stays, and its screen, position and size. **Place and Resize by Hand...** lets you drag it where you want it. |
| **Keep Alignment Level Sensor Active** | Keeps the level readout from pausing while you align. |
| **Load Previous Shots on Startup** | Lists the shots of earlier sessions when the app starts. Off by default: the app opens a fresh session with an empty list (see [Shot History](shot-history.md)). |
| **Save Each Session in Its Own Folder** | One folder per session instead of one per shot. |
| **Reduce Live Video Quality (Slow Computers)** | Decodes the live alignment cameras smaller and less often than the unit sends (at most 640 x 360 and 15 fps, same picture). Shot replays are not affected. Off by default. |
| **Video Hardware — Decode / Encode** | **Auto** (default) uses the hardware this computer measured fastest for playing videos back and for making the Impact Vision clip and the phone's copy; **Software** never uses hardware acceleration. The rows show what was measured, and **Check Again** measures again. |

Shots and their videos are **never deleted automatically** — only an explicit delete (Clear All with "Delete ... From Disk", or a session's **Delete...**) removes them.

## Where Videos Are Stored

Shot videos live in the **shots** folder inside the app's data folder, together with the shots' numbers:

```text
shots/
  session-20261215-170151/               (date and time the app was opened)
    shots.csv                            (the numbers of all shots)
    shot-20261215-170312-12.json         (one shot: date, time and shot number)
    shot-20261215-170312-12_angle_1.mp4  (Down-The-Line swing clip)
    shot-20261215-170312-12_angle_2.mp4  (Impact Vision clip, if there is one)
```

With **Save Each Session in Its Own Folder** off, each shot has its own folder instead.

The exact location is shown at the bottom of **Settings** -> **Shots & Storage** (**Saved shot data and videos are stored in ...**). Videos are downloaded to a temporary file and moved straight into the shot's folder; nothing is kept in a separate cache, and nothing in `shots` is ever pruned automatically. See [Shot History & Your Files](shot-history.md) for the data folder on each system.

## How FFmpeg Is Used

The MLM2PRO streams live video and stores clips in formats that need decoding. The app runs **FFmpeg** in the background to turn them into pictures it can draw, and to assemble the Impact Vision clip from the unit's high-speed frames. Nothing is uploaded anywhere; it all happens on your computer.

Every release ships an **LGPL FFmpeg build** (`ffmpeg.exe` / `ffmpeg`) next to the app, macOS included and signed with it, with its license and attribution in **licenses/FFMPEG-LICENSE.txt**. The app measures what your computer is fastest at — a short decode, an Impact Vision-sized encode and a longer re-encode, each piece of hardware against the software encoders — and uses the faster of the two; slower hardware is never chosen. The software baseline is the LGPL-compatible **OpenH264**, with **libx264** behind it where that is available. The measurement is remembered and re-checked when the app or FFmpeg changes, and a hardware job that fails switches to software for good. **Settings** -> **Replay & Videos** -> **Video hardware** card can force Software for decoding or encoding, shows what was measured, and re-measures with **Check Again** — so the bundled build works out of the box.

The app looks for FFmpeg in this order:

1. The same folder as the app program.
2. Every folder on your system **PATH**.
3. Standard install folders: **Windows** WinGet, Scoop, and Chocolatey folders, `C:\ffmpeg\bin`, `C:\Program Files\ffmpeg\bin`. **macOS** `/opt/homebrew/bin`, `/usr/local/bin`, `/opt/local/bin`. **Linux** `/usr/local/bin`, `/usr/bin`.

## Fixing Video Problems

- **"Shot videos need FFmpeg" instead of the replay:** FFmpeg was not found. Follow the steps shown there for your system; the videos appear by themselves once it is installed.
- **Video tiles say "ffmpeg missing" or "ffmpeg not found":** Every release bundles FFmpeg next to the app — make sure you extracted the whole zip/tar and that **ffmpeg.exe** / **ffmpeg** is still beside the program. Only when it really is missing, install a fallback from your install guide, then **quit and reopen the app**. Check it in a terminal with `ffmpeg -version`.
- **Stuck on "Connecting…" or "No picture right now":** Make sure the MLM2PRO card shows **CONNECTED**. Close the Alignment window and open it again. Check that your computer's firewall is not blocking the app on your home network.
- **Choppy or laggy video:** Turn on **Reduce Live Video Quality (Slow Computers)** in **Settings** -> **Replay & Videos**, and keep the computer close to your Wi-Fi router.
- **No Replay clips:** Make sure **Automatically Download Shot Videos** is ticked and you are in Wi-Fi mode. Clips appear a few seconds after the shot.

More help: [Troubleshooting](troubleshooting.md#video-and-ffmpeg).
