# Installing on macOS

This guide covers downloading the right Mac version, getting past Apple's "cannot be opened" warning, allowing Bluetooth and Camera access, and installing the optional FFmpeg video tool.

## What You Need

- **A Mac with Bluetooth** (every modern Mac has it).
- **Your MLM2PRO, charged and powered on.**
- **Optional: FFmpeg**, only for the alignment camera and shot video replays.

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
3. You will now see **MLM2PRO-BT-APP.app** (plus **README.md** and **LICENSE.txt**).

## Step 3: Move It to Applications

Drag **MLM2PRO-BT-APP.app** into your **Applications** folder (open a Finder window and click **Applications** in the sidebar).

> **Why:** Apps that stay in Downloads can be moved into a temporary, read-only location by macOS when opened ("App Translocation"), which can cause odd problems. Applications is the safe home for it.

## Step 4: Open It the First Time (Gatekeeper)

The Mac release is **ad-hoc signed**. That means it is signed, but not "notarized" through Apple's paid developer program. Because of that, macOS **Gatekeeper** blocks it the first time and shows one of these messages:

- **"MLM2PRO-BT-APP" cannot be opened because Apple cannot check it for malicious software.**
- **"MLM2PRO-BT-APP" Not Opened** / **Apple could not verify "MLM2PRO-BT-APP" is free of malware.**
- **"MLM2PRO-BT-APP" is damaged and can't be opened. You should move it to the Trash.**

The app is not actually damaged. macOS shows these because the file came from a browser download. Use **Method A** first; if you see the "damaged" message, go straight to **Method B**.

**Method A: Privacy & Security -> Open Anyway**

1. Double-click **MLM2PRO-BT-APP** in Applications. When the warning appears, click **Done** or **OK** (do **not** click Move to Trash).
2. Open the **Apple menu** -> **System Settings** -> **Privacy & Security**.
3. Scroll down to the **Security** section. You will see a message like **"MLM2PRO-BT-APP" was blocked to protect your Mac.**
4. Click **Open Anyway**.
5. Enter your Mac password (or use Touch ID) when asked.
6. In the next box, click **Open Anyway** (or **Open**) once more.

On older macOS versions (Monterey and earlier) you can also **right-click** (or Control-click) the app, choose **Open**, then click **Open** in the dialog.

**Method B: Terminal command (works for every message, including "damaged")**

This removes the "downloaded from the internet" flag (called the **quarantine** attribute) from the app.

1. Open **Terminal** (press **Command + Space**, type `Terminal`, press **Enter**).
2. Copy and paste this command, then press **Enter**:

```bash
xattr -cr /Applications/MLM2PRO-BT-APP.app
```

3. Double-click the app again. It opens normally from now on.

> **Tip:** If you kept the app somewhere else, type `xattr -cr ` (with a space at the end), **drag the app from Finder into the Terminal window** to fill in its location, and press **Enter**.

`xattr -cr` clears all extended attributes on the app, including the quarantine flag. A more targeted version that removes only the quarantine flag is:

```bash
xattr -dr com.apple.quarantine /Applications/MLM2PRO-BT-APP.app
```

You only need to do this once per download. Repeat it after you install an update.

## Step 5: Allow Bluetooth and Camera

The first time the app uses them, macOS asks for permission:

- **Bluetooth:** Click **Allow**. Without it the app cannot find your MLM2PRO at all.
- **Camera:** Click **Allow** if you plan to use **webcam putting**. Skip it if you do not.

**Missed the popup or clicked Don't Allow?**

1. Open **System Settings** -> **Privacy & Security**.
2. Click **Bluetooth** and turn the switch **on** for **MLM2PRO-BT-APP**.
3. Click **Camera** and turn the switch **on** for **MLM2PRO-BT-APP** (for putting).
4. **Quit and reopen** the app so the change takes effect.

> **Note:** Bluetooth pairing in macOS System Settings is **not** needed. The app finds the MLM2PRO by itself in both connection modes.

## Step 6: Install FFmpeg (Optional, for Video)

**FFmpeg** is a free video tool. The app uses it for the live **Alignment** camera and **shot video replays**. Everything else works without it.

When you open an app from Finder, macOS gives it a very short search path, so the app also checks the standard Homebrew and MacPorts folders on its own: `/opt/homebrew/bin` (Apple Silicon Homebrew), `/usr/local/bin` (Intel Homebrew), and `/opt/local/bin` (MacPorts).

**Option A: Homebrew (recommended)**

Homebrew is a free, popular tool for installing programs on a Mac.

1. Open **Terminal**.
2. Check whether Homebrew is already installed:

```bash
brew --version
```

3. If you see **command not found**, install Homebrew by following the one-line instructions at [brew.sh](https://brew.sh). Read the end of its output: on Apple Silicon it shows two or three extra **"Next steps"** commands to add Homebrew to your PATH. Run those too.
4. Install FFmpeg:

```bash
brew install ffmpeg
```

5. This can take a few minutes. When it finishes, check it:

```bash
ffmpeg -version
```

**Option B: Manual download**

1. Download a ready-made macOS FFmpeg build (a single `ffmpeg` file) from a trusted source linked on [ffmpeg.org/download.html](https://ffmpeg.org/download.html). Make sure it matches your Mac type (Apple Silicon or Intel).
2. Copy it into `/usr/local/bin` so the app can find it:

```bash
sudo mkdir -p /usr/local/bin
sudo cp ~/Downloads/ffmpeg /usr/local/bin/
sudo chmod +x /usr/local/bin/ffmpeg
xattr -d com.apple.quarantine /usr/local/bin/ffmpeg
```

3. Check it with `ffmpeg -version`.

> **Why not inside the .app?** Adding files inside **MLM2PRO-BT-APP.app** breaks its signature and can trigger the "damaged" warning again. `/usr/local/bin` is the safe spot.

**Last step:** **Quit and reopen MLM2PRO-BT-APP** after installing FFmpeg.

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
