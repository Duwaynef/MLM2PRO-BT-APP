# Installing on macOS

This guide covers downloading the right Mac version, getting past Apple's "cannot be opened" warning and allowing Bluetooth and Camera access. FFmpeg, which the app needs for video, comes with the app.

## What You Need

- **A Mac with Bluetooth** (every modern Mac has it).
- **Your MLM2PRO, charged and powered on.**
- **FFmpeg**, used by the alignment camera and shot video replays, comes with the app: nothing to install.

## Step 1: Find Out Which Mac You Have

Apple sells two kinds of Macs, and each needs its own download.

1. Click the **Apple menu** (top-left corner) -> **About This Mac**.
2. Look at the line called **Chip** or **Processor**:
   - **Chip: Apple M1 / M2 / M3 / M4** (or newer) -> you need **Apple Silicon (arm64)**.
   - **Processor: Intel...** -> you need **Intel (x86_64)**.

| Your Mac | File to download |
| --- | --- |
| Apple Silicon (M-series chip) | `mlm2pro-bt-app-macos-arm64.tar.gz` |
| Intel processor | `mlm2pro-bt-app-macos-x86_64.tar.gz` |

## Step 2: Download and Unpack

1. Open the [Releases page](https://github.com/Duwaynef/MLM2PRO-BT-APP/releases) and download the file from the table above.
2. Double-click the downloaded `.tar.gz` file in **Downloads**. macOS unpacks it automatically.
3. You will now see **MLM2PRO-BT-APP.app** (plus **README.md**, **LICENSE.txt** and a **docs/** folder with the raw help files; the in-app Help page can open that folder).

## Step 3: Move It to Applications

Drag **MLM2PRO-BT-APP.app** into your **Applications** folder (open a Finder window and click **Applications** in the sidebar).

> **Why:** Apps that stay in Downloads can be moved into a temporary, read-only location by macOS when opened ("App Translocation"), which can cause odd problems. Applications is the safe home for it.

## Step 4: Open It the First Time (Gatekeeper)

The Mac release is **ad-hoc signed**. That means it is signed, but not "notarized" through Apple's paid developer program. Because of that, macOS **Gatekeeper** blocks it the first time and shows one of these messages:

- **"MLM2PRO-BT-APP" cannot be opened because Apple cannot check it for malicious software.**
- **"MLM2PRO-BT-APP" Not Opened** / **Apple could not verify "MLM2PRO-BT-APP" is free of malware.**
- **"MLM2PRO-BT-APP" is damaged and can't be opened. You should move it to the Trash.**

The app is not actually damaged. macOS shows these because the file came from a browser download, which gives it a **quarantine** flag. Remove that flag **before you open the app for the first time**:

1. Open **Terminal** (press **Command + Space**, type `Terminal`, press **Enter**).
2. Copy and paste this command, then press **Enter**:

```bash
xattr -cr /Applications/MLM2PRO-BT-APP.app
```

3. Double-click **MLM2PRO-BT-APP** in Applications. It opens normally from now on.

> **Tip:** If you kept the app somewhere else, type `xattr -cr ` (with a space at the end), **drag the app from Finder into the Terminal window** to fill in its location, and press **Enter**.

`xattr -cr` clears all extended attributes on the app, including the quarantine flag. A more targeted version that removes only the quarantine flag is:

```bash
xattr -dr com.apple.quarantine /Applications/MLM2PRO-BT-APP.app
```

**Why not just Privacy & Security -> Open Anyway?**

You can also double-click the app, close the warning with **Done** (do **not** click Move to Trash), and click **Open Anyway** under **System Settings** -> **Privacy & Security**. On newer macOS versions that alone is often not enough for ad-hoc signed apps: the icon keeps bouncing or gets **stuck in the Dock** and no window appears. If that happens, right-click the icon in the Dock, choose **Force Quit**, and run the `xattr -cr` command above.

**Updates do not need this again**

Once the app is installed, it can update itself: click **Update Available** in the top bar, or **Install Update & Restart** under **Help** -> **About & Updates**. Updates installed this way are not quarantined, so there is no need to run `xattr -cr` again. Only a version you download with your browser needs it. After an update, macOS may ask for the Bluetooth and Camera permissions again.

## Step 5: Allow Bluetooth and Camera

The first time the app uses them, macOS asks for permission:

- **Bluetooth:** Click **Allow**. Without it the app cannot find your MLM2PRO at all.
- **Camera:** Click **Allow** if you plan to use **webcam putting**. Skip it if you do not.

**Missed the popup or clicked Don't Allow?**

1. Open **System Settings** -> **Privacy & Security**.
2. Click **Bluetooth** and turn the switch **on** for **MLM2PRO-BT-APP**.
3. Click **Camera** and turn the switch **on** for **MLM2PRO-BT-APP** (for putting).
4. **Quit and reopen** the app so the change takes effect.

> **Note:** Bluetooth pairing in macOS System Settings is **not** needed in **Wi-Fi + Bluetooth (Full Features)** mode, where the app finds the MLM2PRO by itself. In **Bluetooth Only (3rd-Party)** mode, pair the unit once in macOS Bluetooth settings (see [Connecting Your Launch Monitor](launch-monitor.md)).

## First-Time Setup Window

On the first start the app opens a **First-Time Setup** window. Pick your launch monitor brand, model and (for Rapsodo) connection mode, then **Save**. Closing the window with the X changes nothing. You can change all of this later in **Settings** -> **Launch Monitor**.

## Step 6: FFmpeg for Video (comes with the app)

**FFmpeg** is a free video tool. The app uses it for the live **Alignment** camera and **shot video replays**. The Mac app **bundles its own FFmpeg** next to the app program, signed with the app, so there is **nothing to install**: both work out of the box.

**Fallback, only if the bundled one is ever missing** (an incomplete copy, say): when you open an app from Finder, macOS gives it a very short search path, so the app also checks the standard Homebrew and MacPorts folders on its own: `/opt/homebrew/bin` (Apple Silicon Homebrew), `/usr/local/bin` (Intel Homebrew), and `/opt/local/bin` (MacPorts). Put an FFmpeg into one of them:

1. **Homebrew:** in **Terminal**, `brew install ffmpeg` (install Homebrew first from [brew.sh](https://brew.sh) if `brew --version` says command not found).
2. **Or a manual download:** a ready-made macOS FFmpeg build (a single `ffmpeg` file) from a trusted source linked on [ffmpeg.org/download.html](https://ffmpeg.org/download.html), matching your Mac type, copied to `/usr/local/bin`:

```bash
sudo mkdir -p /usr/local/bin
sudo cp ~/Downloads/ffmpeg /usr/local/bin/
sudo chmod +x /usr/local/bin/ffmpeg
xattr -d com.apple.quarantine /usr/local/bin/ffmpeg
```

3. Check with `ffmpeg -version`.

**Last step:** nothing to do for the bundled FFmpeg. Only after installing a fallback one: **quit and reopen MLM2PRO-BT-APP**.

## Optional: Connect the MLM2PRO by USB Cable

Over USB the MLM2PRO (any firmware) and the MLM2XPRO act as a network adapter, and macOS has no driver for this kind. A small **bridge** program fills the gap. Choose **USB Cable** as the connection mode under **Settings**, and a window offers two:

- **TetherKit:** a free app from another developer that you install yourself. The window shows the steps.
- **Built-in helper (experimental):** comes with the app, nothing to install. Click **Start Bridge** and enter your Mac password in the Terminal window that opens. Keep that window open while you play.

Then click **Connect** in the app. To change your choice later, click **USB Bridge Setup...** in the USB settings. The same choice and bridge serve the MLM2PRO and the MLM2XPRO; this is still not tested on a real Mac.

> **Why the password?** macOS lets only an administrator add a network connection, so both options need it. You type it into macOS's own prompt, where nothing shows while you type. The app never sees it.

## Step 7: You Are Ready

- Set up your launch monitor: [Connecting Your Launch Monitor](launch-monitor.md)
- Connect your simulator: [Simulator Setup](simulator-setup.md)
- Optional webcam putting: [Webcam Putting](putting-setup.md)

## Where Your Settings Live on a Mac

On macOS the app keeps **Settings.json**, **appLog.log**, and your saved shots in:

```text
~/Library/Application Support/MLM2PRO-BT-APP
```

To open it, click **Go** -> **Go to Folder...** in Finder and paste the path above. More in [Shot History & Your Files](shot-history.md).
