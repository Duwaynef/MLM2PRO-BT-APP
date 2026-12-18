# Shot History, CSV Export & Your Files

Every shot you hit is saved, so you can look back at it, replay it, and export your numbers to a spreadsheet. This page also shows exactly where the app keeps its files on each system and how to back them up.

## Your Latest Shot

The **Last Shot** panel on the **Home** page shows the measured numbers from your most recent shot. A tile appears only for a value the launch monitor measured; a shot without one (a fail, say) shows none:

| Tile | Meaning |
| --- | --- |
| **Ball Speed** | How fast the ball left the club (mph) |
| **Club Speed** | How fast the club head was moving (mph) |
| **Smash** | Ball speed divided by club speed |
| **Carry (LM)** / **Total (LM)** / **Side Carry (LM)** / **Apex (LM)** | The launch monitor's own carry, total (carry plus roll), side carry and apex height, in yards. Hovering a tile says the unit's distance values are not confirmed on hardware |
| **Spin Rate** | Total ball spin (rpm) |
| **Spin Axis** | Tilt of the spin; positive and negative values show curve direction |
| **Launch H** | Horizontal launch angle, left or right of your target line |
| **Launch V** | Vertical launch angle, how high the ball took off |
| **Back Spin** / **Side Spin** | The spin split into back spin and side spin (rpm) |
| **Descent Angle** | The angle the ball is coming down at |
| **Attack** / **Club Path** / **Face Angle** / **Dynamic Loft** | Club numbers at impact, in degrees, when the unit measures them |
| **Impact H** / **Impact V** | Where on the face the ball struck, in inches (0 is dead centre); only the Square Golf Omni reports them |

Before your first shot it says **no shots yet -- connect and swing!** Use **Collapse** / **Expand** on the panel header to hide or show it.

The **Open in window** button opens the **Last Shot window**: its own window with the newest shot's numbers big enough to read from the hitting position, drawings of what the unit measured (the launch angle from the side, the direction with club path and face from above, the spin axis on the ball) and the shot's videos, looping as often as **Settings → Video → Last Shot Window** says. Only measured values are shown or drawn. The window can be opened at start from that setting, keeps its place and size, and goes full screen from its own button. A new shot replaces what it shows at once; the videos appear when they are ready.

## The Shot Data Table

Below that, **Shot Data** lists your shots with these columns: **Shot**, **Result**, **Club**, **Smash**, **Club Speed**, **Ball Speed**, **Spin Axis**, **Spin Rate**, **HLaunch**, **VLaunch**, **Back Spin**, **Side Spin**, **Attack**, **Path**, **Carry**, **Total**, **Side Carry**, **Apex**, **Descent**, **Face**, **Loft**, **Impact H**, **Impact V**, and **Replay**. The carry columns are the launch monitor's own distances, in yards; the table scrolls sideways when they do not all fit.

- **Result** shows whether the shot was a good read.
- **Club** comes from your simulator's club selection (see [Simulator Setup](simulator-setup.md)).
- **Smash** (smash factor) is ball speed divided by club speed. Around 1.45 to 1.50 with a driver is a well-struck shot.
- **Attack** (angle of attack) and **Path** (club path) are in degrees. They show **--** if the launch monitor did not measure them. Over Native Wi-Fi they appear a few seconds after the shot.
- **Replay** opens the shot in its own window, with video if clips were saved (see [Video Replays & Alignment](video-and-alignment.md)).

**Shots are kept between sessions.** The app opens a fresh session: the table starts empty. To list the shots of earlier sessions when the app starts, turn on **Load Previous Shots on Startup** in **Settings** -> **Video & Alignment**. Saved shots stay on disk and in the Shot Replays session browser either way.

**Clear All** asks what to clear:

- **Clear List Only** empties the table. The shots stay saved, so you can load them as a session, and they are listed again after a restart if **Load Previous Shots on Startup** is on.
- **Delete ... From Disk** deletes every shot in the table and its videos for good. While an earlier session is loaded, that is only this session.

**Nothing is ever deleted automatically.** Shots and their videos stay in the `shots` folder until you delete them yourself — with **Delete ... From Disk** above, or a session's **Delete...** in the Sessions window.

## Sessions

A session is everything from opening the app to closing it.

- **Load session...** above the table shows the shots of an earlier session, with their replays. **Current shots** goes back, and so does your next shot.
- **Sessions** opens a list of all sessions with the number of shots and videos, their size on disk, and the three longest hits. From there you can load a session, open its folder, or delete it. **Delete...** asks first, then removes the shots and videos of that session from disk for good. The button is hidden while **Save Each Session in Its Own Folder** is off.

**Longest hits are estimates.** The launch monitor does not measure distance, so the app works out the carry from ball speed, launch angle and spin, without wind. Your simulator may show different numbers.

Shots from older versions of the app know no session. They are listed together by day.

**How sessions are saved** is set by **Save Each Session in Its Own Folder** in **Settings** -> **Video & Alignment**. On (default), each session has one folder with all its shots, videos and a `shots.csv`. Off, every shot has a folder of its own. Changing it affects new shots only; nothing is moved.

Either way, **every session is written to a CSV file as you play**, one line per shot. If the file is open in Excel, which locks it, the missing lines follow with a later shot.

## Exporting to CSV (Spreadsheet)

A CSV file opens in Excel, Google Sheets, Numbers, or LibreOffice. It is the easiest way to work out averages, gapping, and session stats.

1. On the **Home** page, click **Export CSV** at the top of the **Shot Data** panel.
2. The button briefly changes to **Exported!** and a message shows the full path, for example **Saved successfully to ...\Export\ShotData_20260315_184512.csv**.
3. Open that file in your spreadsheet program.

The file includes the same columns as the table: `ShotNumber, Result, Club, Smash, ClubSpeed, BallSpeed, SpinAxis, SpinRate, HLA, VLA, BackSpin, SideSpin, AttackAngle, ClubPath, Carry, Total, SideCarry, Apex, DescentAngle, FaceAngle, DynamicLoft, ImpactH, ImpactV`. It contains the shots shown in the table. A value the launch monitor did not measure is an empty cell, never a 0.

**Choosing where exports go**

In **Settings** -> **Launch Monitor**, set **Shot Export Folder**:

- **Empty (default):** an **Export** folder inside the app's data folder.
- **A full path** (for example `D:\Golf\Exports` or `/home/me/Golf`): that exact folder.
- **A short name** (for example `MyExports`): a folder with that name inside the data folder.

Click **Save** next to **Shot Export Folder** after changing it. The folder is created for you if it does not exist.

> **Tip:** In your spreadsheet, filter by **Club** and use an average formula on **BallSpeed** or **SpinRate** to build quick per-club stats for your session.

## Where Your Files Are Stored

The app keeps everything in one **data folder**. Which folder it picks:

| System | Data folder |
| --- | --- |
| **Windows** | The **same folder as MLM2PRO-BT-APP.exe**, if the app can write there. Otherwise `%APPDATA%\MLM2PRO-BT-APP` (usually `C:\Users\YourName\AppData\Roaming\MLM2PRO-BT-APP`). |
| **macOS** | `~/Library/Application Support/MLM2PRO-BT-APP` |
| **Linux** | The **same folder as the mlm2pro-bt-app program**, if the app can write there. Otherwise `~/.config/MLM2PRO-BT-APP`. |

The exact path for saved shots is also shown at the bottom of **Settings** -> **Video & Alignment**.

**What is inside**

| File or folder | What it is |
| --- | --- |
| **Settings.json** | All your settings. Wi-Fi password and security keys are stored encrypted. |
| **appLog.log** | The app's log, useful when asking for help. |
| **appLog-....log** | Older logs, if **Keep Backup of Previous Log File** is on (**Settings** -> **Debug**). |
| **shots/session-.../** | One folder per session: `shots.csv` (all numbers), and for each shot a `.json` file and its `_angle_1.mp4` (Down-The-Line swing) / `_angle_2.mp4` (Impact Vision) videos. |
| **shots/shot-.../** | A shot saved on its own (older versions, or **Save Each Session in Its Own Folder** off): `meta.json`, `angle_1.mp4`, `angle_2.mp4`. The CSV of such a session is `shots/session-....csv`. |
| **Export/** | Your CSV exports (unless you chose another **Shot Export Folder**). |
| **Settings.json.before-import-...** | Your previous settings, kept each time you import settings. |
| **Settings.json.before-upgrade-...** | Your settings file from an older version of the app, kept when the app converts it to the current format. |
| **Settings.json.corrupt-...** | Only appears if a damaged settings file was found and replaced with defaults. |

**Opening the folder quickly**

- **Windows:** Press **Win + R**, type `%APPDATA%\MLM2PRO-BT-APP`, and press **Enter** (or just open the folder where MLM2PRO-BT-APP.exe lives).
- **macOS:** In Finder, choose **Go** -> **Go to Folder...** and paste `~/Library/Application Support/MLM2PRO-BT-APP`.
- **Linux:** Open the program's folder, or `~/.config/MLM2PRO-BT-APP` (press **Ctrl + H** in most file managers to show hidden folders).

## Backing Up and Moving to a New Computer

1. **Close the app** so nothing is being written.
2. Copy the whole data folder (or just **Settings.json** and the **shots** folder) to a USB drive or cloud folder.
3. To restore, copy them back into the data folder on the new computer **before** opening the app.

To move only your settings, use **Export Settings** and **Import Settings** under **Settings** -> **Application**. The exported file has the date in its name. Restart the app after importing.

> **Note:** **Settings.json** contains encrypted secrets (your Wi-Fi password and launch monitor keys) that are tied to this app, not to your computer. Still, treat the file as private and do not post it online.

**Starting fresh:** Use **Restore Default Settings** at the bottom of the Settings page, or close the app and delete **Settings.json**. A new one is created the next time you open the app.
