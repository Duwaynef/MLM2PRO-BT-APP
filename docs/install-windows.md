# Installing on Windows

This guide walks you through downloading, unzipping, and running MLM2PRO-BT-APP on Windows 10 or Windows 11, plus the optional (free) FFmpeg video tool.

There is no installer. The app is a single program file you can keep in any folder you like.

## What You Need

- **A 64-bit Windows 10 or Windows 11 PC.**
- **Bluetooth Low Energy (Bluetooth 4.0 or newer).** Almost every laptop has this built in. On a desktop PC without Bluetooth, a small USB Bluetooth adapter works fine.
- **Your MLM2PRO, charged and powered on.**
- **Optional: FFmpeg**, only if you want the alignment camera and shot video replays (see below).

## Step 1: Download the App

1. Open the [Releases page](https://github.com/Duwaynef/MLM2PRO-BT-APP/releases).
2. Under the newest release, open **Assets**.
3. Click **mlm2pro-bt-app-windows-x86_64.zip** to download it.

## Step 2: Extract (Unzip) It

Windows can open zip files on its own, but the app **must be extracted** before you run it. Running it from inside the zip means it cannot save your settings.

1. Open your **Downloads** folder.
2. Right-click **mlm2pro-bt-app-windows-x86_64.zip** and choose **Extract All...**
3. Pick a folder you own, for example `C:\Users\YourName\MLM2PRO-BT-APP` or a folder on your Desktop, and click **Extract**.

Inside you will find:

- **MLM2PRO-BT-APP.exe** (the app)
- **README.md** and **LICENSE.txt**

> **Why the folder matters:** The app saves **Settings.json**, its log file (**appLog.log**), and your saved shots **in the same folder as MLM2PRO-BT-APP.exe** whenever it is allowed to write there. That keeps everything together and easy to back up. If you put the app somewhere Windows protects (like `C:\Program Files`), it automatically uses `%APPDATA%\MLM2PRO-BT-APP` instead. See [Shot History & Your Files](shot-history.md).

## Step 3: First Launch and the SmartScreen Warning

1. Double-click **MLM2PRO-BT-APP.exe**.
2. Windows may show a blue box that says **"Windows protected your PC"**. This is Microsoft SmartScreen. It appears for apps that are not signed with a paid certificate, which is common for free hobby projects.
3. Click **More info**.
4. Click **Run anyway**.

You only need to do this the first time. If your antivirus quarantines the file, restore it and add an exception for the app folder.

## Step 4: Get Bluetooth Ready

1. Open **Settings** -> **Bluetooth & devices** and make sure **Bluetooth** is **On**.
2. Which connection mode you use decides whether you need to pair:
   - **Bluetooth Only (3rd-Party) mode:** You pair the MLM2PRO in Windows once. The full steps are in [Connecting Your Launch Monitor](launch-monitor.md).
   - **Wi-Fi + Bluetooth (Full Features) mode:** No Windows pairing needed. The app finds the MLM2PRO by itself.
3. **Windows 11 tip:** If the MLM2PRO does not show up when you click **Add device**, scroll down in **Bluetooth & devices** -> **Devices** and set **Bluetooth devices discovery** to **Advanced**.

## Step 5: Install FFmpeg (Optional)

**FFmpeg** is a free video tool. The app uses it to show the live **Alignment** camera and to play **shot video replays**. Shot data and your simulator work perfectly **without** it, so you can skip this if you do not need video.

The app looks for FFmpeg automatically in this order:

1. The **same folder** as MLM2PRO-BT-APP.exe
2. Anything on your system **PATH**
3. The usual install spots for **WinGet**, **Scoop**, and **Chocolatey**, plus `C:\ffmpeg\bin` and `C:\Program Files\ffmpeg\bin`

Pick **one** of the options below.

**Option A: WinGet (easiest, built into Windows 10/11)**

1. Right-click the Start button and open **Terminal** (or **PowerShell**).
2. Paste this and press **Enter**:

```powershell
winget install Gyan.FFmpeg
```

**Option B: Scoop**

```powershell
scoop install ffmpeg
```

**Option C: Chocolatey** (run the terminal as Administrator)

```powershell
choco install ffmpeg
```

**Option D: Manual copy into the app folder (no installer)**

1. Download a Windows FFmpeg build, for example the "essentials" zip from [gyan.dev](https://www.gyan.dev/ffmpeg/builds/).
2. Extract it and open its **bin** folder.
3. Copy **ffmpeg.exe** into the same folder as **MLM2PRO-BT-APP.exe**.

**Option E: Your own folder on PATH**

Put **ffmpeg.exe** in a folder such as `C:\ffmpeg\bin` (the app checks this folder even if it is not on PATH), or add any folder you like to your PATH in **System Properties** -> **Environment Variables**.

**Check that it works:** Open a new terminal and run:

```powershell
ffmpeg -version
```

If you see version information, you are set. **Restart MLM2PRO-BT-APP** after installing so it picks FFmpeg up.

## Step 6: You Are Ready

- Set up your launch monitor: [Connecting Your Launch Monitor](launch-monitor.md)
- Connect your simulator: [Simulator Setup](simulator-setup.md)
- Optional webcam putting: [Webcam Putting](putting-setup.md)

## Updating Later

When a new version is released, a red **Update Available** button appears in the top bar. Click it, download the new zip, and extract it **over your existing folder** (replace the old **MLM2PRO-BT-APP.exe**). Your **Settings.json** and saved shots stay where they are.

This also works for the older Windows-only version (1.x). Your settings are converted to the new format the first time you start the app, and the old file is kept as **Settings.json.before-upgrade-...**. If you put the new version in another folder, use **Import Settings** under **Settings** -> **Application** and pick your old **Settings.json**.
