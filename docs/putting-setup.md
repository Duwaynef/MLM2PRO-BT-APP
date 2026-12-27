# Webcam Putting

The MLM2PRO does not track putts well indoors, so this app can use an ordinary **webcam** to watch your putts and send them to your simulator instead. This page explains both putting options, how to place the camera, how to tune ball detection, and how putting works inside GSPro or Infinite Tees.

## Two Putting Options

| | Built-in Putting (recommended) | External Putting App (legacy) |
| --- | --- | --- |
| **What it is** | A putting tracker built right into this app | The separate **cam-putting-py** program (**ball_tracking.exe**) |
| **Extra download** | None | Yes ([cam-putting-py releases](https://github.com/alleexx/cam-putting-py/releases)) |
| **Platforms** | Windows, macOS, Linux | Windows (ball_tracking.exe) |
| **How putts arrive** | Directly inside the app | The external app sends them to this app on port **8888** |
| **Setting** | **Use Built-in Putting** ticked (default) | **Use Built-in Putting** unticked |

Most people should use **Built-in Putting**.

Whichever you pick, the **Webcam Putting** card on the **Home** page reads **Using launch monitor putting** (in green) when the selected monitor is an **MLM2XPRO** or a **Square Golf** unit and **Enable Webcam Putting** is off: those units do the putting themselves. The MLM2PRO never putts, so its card keeps the plain off state. Ticking **Enable Webcam Putting** is the only thing that switches the card to the webcam's own states — nothing auto-detects it.

## What You Need

- A **webcam**. A basic 720p USB webcam works. Higher frame rates (60 fps) track fast putts better.
- A way to mount it **above or beside your putting area**, looking at the ball's path.
- A **putting mat** with even lighting.
- Your simulator connected (see [Simulator Setup](simulator-setup.md)).
- **macOS:** allow **Camera** access when asked (see [Installing on macOS](install-macos.md)). **Linux:** see the camera note in [Installing on Linux](install-linux.md).

## Camera Placement and Lighting Tips

- **Look straight down if you can.** A camera mounted overhead, looking down at the mat, gives the most accurate speed and direction. A side view also works if it sees the whole path.
- **Frame the ball's path left-to-right or right-to-left** across the picture. The tracker measures putts that travel sideways across the image.
- **Show a stretch of mat in front of the ball.** The ball needs a little room to travel before it leaves the picture.
- **Light it evenly.** Avoid strong shadows, bright spots, and flickering lights. Daylight-style LED lights are ideal.
- **Use a contrasting ball.** A **yellow** or **orange** ball on a green mat is the easiest for the camera to see. White works too, but watch for white lines or reflections on the mat.
- **Keep the camera still.** Any bump changes the zones you set up.

## Set Up Built-in Putting (Step by Step)

**Step 1: Turn putting on**

1. Open **Settings** -> **Webcam Putting**.
2. Tick **Enable Webcam Putting** — it saves as soon as you tick it. With it off nothing putting-related runs (no camera, no window, no program).
3. Make sure **Use Built-in Putting** is ticked.

The **Webcam Putting** card on the **Home** page should now say **Enabled** with the status **CONNECTED, READY**. If it does not, click **Connect** on that card.

**Step 2: Open the putting window**

Click **Putting Cam** in the top bar (or **Open Putting** next to **Use Built-in Putting** in Settings). The **MLM2PRO Putting Tracker** window opens with its settings on the side and starts your camera. Click a heading to open or close that group; **Save Settings** and **Revert** are always at the bottom.

**Step 3: Choose your camera**

1. Pick your webcam from the **Camera** list.
2. If it is missing, plug it in and click **Refresh** to rescan.
3. The live picture appears. **Stop Camera** and **Start Camera** turn it off and on.

**Resolution and frame rate**

Under **Camera & Video** you can pick any **Resolution** and **Frame Rate** your webcam reports, up to 4K and 120 fps or more if it has them. The lists fill once the camera runs.

- **Automatic** uses the largest picture up to 1080p that reaches 60 fps. For fast putts a high frame rate helps more than a larger picture.
- Many webcams are slower in 4K, so check what **up to ... fps** says.
- A different resolution may show more or less of the mat. Check your zones after changing it.
- A yellow exclamation mark next to **Camera & Video** means the camera delivers fewer frames than chosen; point at it to see why. Try more light first: many webcams slow down in the dark. On Linux, **Keep Frame Rate in Low Light** asks the camera not to, which makes the picture darker instead. Also check that **Anti-Flicker** matches your mains power: on a Razer Kiyo Pro Ultra the wrong value costs another 5 fps. If nothing helps, the camera's own automatic exposure is limiting it.

**Camera controls (Linux)**

**Exposure**, **Focus & Framing** and **Color & Detail** list the picture settings your webcam offers while it runs. Changes apply at once. **Save Settings** keeps them for this camera, and the app applies them whenever it starts. **Reset & Storage** brings back the camera's defaults.

For steady ball detection, set these once the picture looks right:

- Turn off **Automatic Focus** and **Automatic White Balance**, so nothing shifts during a putt.
- Set **Exposure** to **Manual** with a short **Exposure Time**. A rolling ball blurs less, but you need more light.

If the camera stops answering after a change, the app stops sending anything, forgets that setting and tells you to replug the camera.

**Razer Kiyo Pro Ultra:** this camera also gets shutter speed, ISO, noise reduction, metering and more in these groups. Razer does not document these functions; owners worked them out. The camera cannot report them, so they show **Not set** until you choose something. The standard exposure time and gain are left out because they can make this camera hang. **Save to Camera** stores the Razer settings in the camera itself. You only need it to use them in other programs.

**Step 4: Choose your ball color**

Under **Ball Detection**, pick the **Ball Color**: **Yellow**, **Orange**, **Green**, **Red**, or **White** (the numbered versions such as **Yellow 2** or **Orange 3** are alternative shades). Go by what the camera shows, not the ball's name: a fluorescent orange ball often looks red to a webcam, so try **Red** as well. A built-in color sets **Hue**, **Saturation** and **Brightness**. If you change any of them, the ball shows as **Custom**, and **Back to ...** undoes the changes. **Ball Radius** is yours to set with any color, because it depends on the height of your camera. Balls of your own keep their radius as well.

You can keep as many balls of your own as you like. They are at the top of the list:

- **New...** saves the current values under a name you choose. To make one from scratch, pick the closest color, adjust it, then click **New...**.
- **Update** saves your changes in the ball of your own that you chose last.
- **Delete** removes it. The built-in colors cannot be changed or deleted.

These are saved right away. If you only choose another ball, click **Save Settings** to keep it for the next start.

Turn on **Show Detection View** to see what the tracker "sees": the ball should show up as a clean white blob. If the mat or other objects also light up, try another color. Use **Ball Radius** (smallest and largest) to ignore things that are too small or too big to be your ball. If something has the right color but does not count, the picture says why, for example "20 px: too small (minimum 33)". If only the size is wrong, **Ball Detection** shows a yellow exclamation mark as well.

The two numbers are limits, not the ideal size: the light and the distance change the measured size a little, so leave room on both sides. Once your ball lies in a zone, the panel shows its size and the limits it suggests, and **Set From Ball** uses them. Check first that the circle in the picture is around your ball.

**Step 5: Set up the zones (your "ROI")**

The zones tell the tracker where to look. Balls and anything else outside of both zones are ignored, which avoids false putts. **Show Detection View** shows only what is inside.

- **Starting Zone (green):** Where you set the ball down before putting. The tracker waits for a ball to sit still here.
- **Tracking Zone (blue):** The stretch in front of the ball where the putt is measured.
- **Height of Both:** Top and bottom edge of the two zones.

**Step 6: Set the direction**

Under **Direction & Speed**, set **Putt Direction** to match how the ball rolls across the picture. If putts come out mirrored (pulls show as pushes), turn on **Invert Push / Pull (Flip HLA)**.

**Step 7: Calibrate**

The tracker needs to know how many pixels make up a meter so it can turn movement into ball speed.

- **Auto Calibration:** Leave it on. It uses the known size of a golf ball to work this out. This is the easiest option.
- **Manual:** Turn it off and enter **Manual Scale** yourself if auto results seem off.
- **Speed Multiplier:** If putts consistently come up short or long in the simulator, nudge this up or down a little. At **1.0** the speed is the camera's own measurement; at any other value it is sent as an estimate, and a Pureplay recorded round requires **1.0** (see [Tournament Play and Fair Play](fair-play.md)). While a **Pureplay simulator is active** the multiplier is **locked at 1.0** — the field shows it greyed out, the tracker measures every putt at 1.0 (so the speed counts as measured and the putt is sent), and your saved value is not overwritten: it comes back for every other simulator. Use calibration to adjust distance instead.

**Step 8: Save and test**

1. Click **Save Settings** in the putting window.
2. Set a ball in the starting zone. The status in the picture shows **WAITING FOR BALL**, then **ARMED** when it sees a still ball, then **TRACKING** as it rolls, then **COOLDOWN**.
3. To test without selecting a putter in your simulator, turn on **Allow Test Putts Without Putter**. Remember to turn it off afterwards.

**Putt replays**

With **Save Putt Replays** on (default, under **Putt Replays**), every recorded putt gets a short video with its speed, direction and ball path drawn in. Watch it in the Replay Browser like any other shot video. This needs **ffmpeg**, like the other video features.

Replays have the resolution and frame rate of the camera. **Video Quality** sets how much they are compressed, from **Low** to **Max**; the line below it shows roughly how much space a putt takes. Videos larger than 1080p at 60 fps are encoded by your graphics card if it can.

Use **Hide Settings >>** to make the camera picture bigger once everything works.

## Opening and Closing With the Putter

With **Auto Close: On** (the button on the **Webcam Putting** card of the **Home** page, or **Open and Close Putting Window With the Putter** in **Settings** -> **Webcam Putting**), the putting window opens with its camera as soon as your simulator selects the putter, and closes for every other club. Putting must be enabled.

You can still open or close the window yourself; it follows the club again at the next change. With **Auto Close: Off** it only opens and closes when you do it.

## Putting in GSPro, Infinite Tees, and Others

- **Putts are sent only when the putter is selected** in your simulator (the **Simulator Software** card shows **CLUB: PT**). Full swings from the MLM2PRO are used for every other club.
- When you reach the green, your simulator usually picks the putter for you. Putt on your mat as normal and the putt appears in the game.
- **GSPro:** In GSPro's settings, make sure putting is set to use your launch monitor / OpenAPI rather than its own auto-putt option.

## External Putting App (cam-putting-py / ball_tracking.exe)

Use this only if you already rely on the standalone tracker.

1. Download **ball_tracking** from the [cam-putting-py releases](https://github.com/alleexx/cam-putting-py/releases) and unzip it. By default the app looks for `./ball_tracking/ball_tracking.exe` (a **ball_tracking** folder next to this app).
2. In **Settings** -> **Webcam Putting**, tick **Enable Webcam Putting** and **untick Use Built-in Putting**. The **External Putting App** options appear.
3. Set **External Putting App Path** to your **ball_tracking.exe** if it is somewhere else.
4. Set **Camera Number** (0 is usually the first webcam), **Ball Color** (for example `white`, `yellow`, or `orange`), and **Camera Preview Width**.
5. Optional settings:
   - **Only Run When Putter Is Selected:** Starts the external app only when you pick the putter.
   - **Hide External App Console Window**, **Auto-Hide Camera Window**, **Keep Camera Window on Top**, **Hide External App Logs**.
   - **Extra Startup Options (External App):** Extra command-line options passed to ball_tracking.exe.
6. If you typed into any of the boxes, click **Save** next to it.

The external app sends putts to this app on **Putting Port 8888** (shown read-only). This app listens on all network interfaces, so ball_tracking.exe can even run on another PC on your network as long as your firewall allows TCP port 8888.

Problems? See [Troubleshooting](troubleshooting.md#putting).
