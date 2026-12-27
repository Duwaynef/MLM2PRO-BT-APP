# Installing on Linux

This guide covers downloading and extracting the Linux build, making sure Bluetooth (BlueZ) is running, the bundled FFmpeg video tool, allowing camera access for putting, and adding a menu icon.

## What You Need

- **A 64-bit (x86_64) Linux PC** with a desktop (X11 or Wayland).
- **Bluetooth Low Energy (Bluetooth 4.0 or newer)**, built in or a USB adapter.
- **BlueZ**, the standard Linux Bluetooth service (installed on almost every desktop distro).
- **Optional:** a **webcam** for putting. (FFmpeg for the alignment camera and shot video replays is bundled.)

## Step 1: Download and Extract

1. Open the [Releases page](https://github.com/Duwaynef/MLM2PRO-BT-APP/releases) and download **mlm2pro-bt-app-linux-x86_64.tar.gz**.
2. Extract it. In a file manager, right-click it and choose **Extract Here**, or use a terminal:

```bash
cd ~/Downloads
tar -xzf mlm2pro-bt-app-linux-x86_64.tar.gz
```

3. You now have a folder called **mlm2pro-bt-app-linux-x86_64** containing:
   - **mlm2pro-bt-app** (the app)
   - **ffmpeg** (the bundled FFmpeg, LGPL build — used for the alignment camera and shot video replays)
   - the **licenses** folder (**FFMPEG-LICENSE.txt** and **FFMPEG-COPYING.txt**) (FFmpeg attribution notice and license text)
   - **mlm2pro-bt-app.desktop** and **mlm2pro-bt-app.png** (optional menu entry and icon)
   - **README.md** and **LICENSE.txt**
   - **docs/** (the raw help files the in-app Help shows; the Help page can open this folder)

4. Move that folder somewhere permanent, such as `~/Apps/` or your home folder.

> **Why the folder matters:** The app saves **Settings.json**, **appLog.log**, and your saved shots **next to the program** when it can write there. If it cannot (for example in `/usr/local/bin`), it uses `~/.config/MLM2PRO-BT-APP` instead. See [Shot History & Your Files](shot-history.md).

## Step 2: Make Sure Bluetooth Is Running

Check the Bluetooth service:

```bash
systemctl status bluetooth
```

If it says **inactive** or **not found**, install and start BlueZ:

| Distro | Install command |
| --- | --- |
| Ubuntu / Debian / Mint / Pop!_OS | `sudo apt install bluez` |
| Arch / CachyOS / Manjaro / EndeavourOS | `sudo pacman -S bluez bluez-utils` |
| Fedora | `sudo dnf install bluez` |

Then turn it on and make it start at boot:

```bash
sudo systemctl enable --now bluetooth
```

Make sure the adapter is not switched off or blocked:

```bash
rfkill unblock bluetooth
bluetoothctl power on
```

**Pairing:** In **Bluetooth Only (3rd-Party)** mode you pair the MLM2PRO once (see [Connecting Your Launch Monitor](launch-monitor.md)). You can use your desktop's Bluetooth settings, or `bluetoothctl` in a terminal. In **Wi-Fi + Bluetooth** mode no pairing is needed.

## Step 3: FFmpeg (already included)

**FFmpeg** is a free video tool. The app uses it for the live **Alignment** camera and **shot video replays**. The Linux release already bundles an **LGPL FFmpeg build** as **ffmpeg** next to the app — nothing to install, and its license and attribution notice are in **licenses/FFMPEG-LICENSE.txt**.

The app finds FFmpeg next to the program first, then anywhere on your PATH, then in `/usr/local/bin` and `/usr/bin` (handy when a desktop launcher passes a minimal PATH). The bundled binary always wins, so you only need a system FFmpeg if you prefer one with more codecs:

| Distro | Command |
| --- | --- |
| Ubuntu / Debian / Mint | `sudo apt install ffmpeg` |
| Arch / CachyOS / Manjaro | `sudo pacman -S ffmpeg` |
| Fedora | `sudo dnf install ffmpeg` (enable RPM Fusion first for the full version) |

Check the bundled one:

```bash
./ffmpeg -version
```

## Step 4: Camera Permission (Only for Webcam Putting)

Linux webcams appear as `/dev/video0`, `/dev/video1`, and so on. On most desktops your user can already use them. If the putting window shows **none found** for the camera, check which group owns the device:

```bash
ls -l /dev/video*
```

If it belongs to the **video** group and your user is not in it, add yourself, then **log out and back in**:

```bash
sudo usermod -aG video $USER
```

## Step 5: Launch the App

From the extracted folder, double-click **mlm2pro-bt-app**, or run it from a terminal:

```bash
cd ~/Downloads/mlm2pro-bt-app-linux-x86_64
./mlm2pro-bt-app
```

If you get **Permission denied**, mark it as runnable once:

```bash
chmod +x mlm2pro-bt-app
```

Running from a terminal is also a great way to see messages if something goes wrong.

## First-Time Setup Window

On the first start the app opens a **First-Time Setup** window. Pick your launch monitor brand, model and (for Rapsodo) connection mode, then **Save**. Closing the window with the X changes nothing. You can change all of this later in **Settings** -> **Launch Monitor**.

## Step 6: Add a Menu Entry and Icon (Optional)

This gives you a proper app-menu entry and the correct taskbar icon on Wayland.

1. Put the program on your PATH, for example `~/.local/bin`:

```bash
mkdir -p ~/.local/bin
cp mlm2pro-bt-app ~/.local/bin/
```

2. Install the menu entry and icon:

```bash
install -Dm644 mlm2pro-bt-app.desktop -t ~/.local/share/applications
install -Dm644 mlm2pro-bt-app.png -t ~/.local/share/icons/hicolor/256x256/apps
```

> **Note:** `~/.local/bin` is a folder your user can write to, so Settings.json and shots will be saved there next to the program. If you would rather keep them in `~/.config/MLM2PRO-BT-APP`, copy the program to a system folder such as `/usr/local/bin` instead (needs `sudo`).

## Step 7: You Are Ready

- Set up your launch monitor: [Connecting Your Launch Monitor](launch-monitor.md)
- Connect your simulator: [Simulator Setup](simulator-setup.md)
- Optional webcam putting: [Webcam Putting](putting-setup.md)
