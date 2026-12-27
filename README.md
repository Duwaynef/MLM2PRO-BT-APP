# MLM2PRO-BT-APP

Connect your **Rapsodo MLM2PRO** launch monitor to **GSPro**, **Infinite Tees**, **Muni Golf**, or any other OpenConnect-compatible golf simulator on **Windows, macOS, and Linux**. Along the way you also get an optional **alignment camera**, **shot video replays**, **webcam putting**, and a saved **shot history** you can export to a spreadsheet.

The app is free. You do not need to edit any config files or enter an API key.

[![Support on Ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/D1D8VL7RV)

Run into a bug? Please [open an issue on GitHub](https://github.com/Duwaynef/MLM2PRO-BT-APP/issues) so it can be looked into.

## What It Does

- **Sends every shot to your simulator.** Ball speed, launch angles, spin, and club speed go straight to GSPro, Infinite Tees, Muni Golf, MaxBogey, Pureplay, or a custom OpenConnect simulator.
- **Finds your simulator by itself.** With **Auto**, the app looks for a running simulator on this computer and connects when it finds one; if more than one is found, you pick from a list. **Tournament Mode** turns test shots off.
- **Three ways to connect your MLM2PRO.** Use simple **Bluetooth Only (3rd-Party)** mode, or **Wi-Fi + Bluetooth (Full Features)** or **USB Cable (Full Features)** mode for the alignment camera and shot videos.
- **Square Golf support (experimental).** Square Golf **Home** and **Omni** units can be used instead of an MLM2PRO. See [Connecting Your Launch Monitor](docs/launch-monitor.md).
- **Rapsodo MLM2XPRO support (experimental).** Bluetooth, Wi-Fi (experimental) and USB cable (experimental). The Wi-Fi and USB modes have not been tried with a unit yet. See [Connecting Your Launch Monitor](docs/launch-monitor.md).
- **Webcam putting.** A built-in putting tracker turns any webcam into a putting sensor. No extra program needed.
- **Logs for support.** *Export Logs for Support* in **Settings** -> **Diagnostics** (**Tools** card) saves the log files (and, if you choose, your settings) as one zip file.
- **Shot history.** Every shot is saved, can be replayed with video, and can be exported to a CSV file.
- **Connector Relay.** Lets other connector apps reach your simulator through this app.
- **Tablet page (optional).** Turn on a simple home-network web page to watch status, shots and videos and run a session from a tablet or phone. Off by default. See [Phone & Tablet Page](docs/tablet-page.md).
- **Search Network (optional).** When a simulator is not found on this computer, *Search Network* looks for simulators on the networks you are connected to. You start it, you pick the result. See [Simulator Setup](docs/simulator-setup.md).
- **Automatic update notifications.** When a newer version is out, an **Update Available** button appears in the top bar.

## Quick Start

1. **Download** the right file for your computer from the [Releases page](https://github.com/Duwaynef/MLM2PRO-BT-APP/releases). See the install guide for your system below.
2. **Open the app.** Your settings file is created for you automatically. On the first start a **First-Time Setup** window opens and asks which launch monitor you use and how it connects. You can close it and change that later in **Settings** -> **Launch Monitor**.
3. **Pick how to connect your MLM2PRO** in **Settings** -> **Launch Monitor** -> **Connection Mode** — it saves as soon as you pick it. Not sure which one? Read [Connecting Your Launch Monitor](docs/launch-monitor.md).
4. **Pick your simulator.** In **Settings** -> **Simulator**, pick **GSPro**, **Infinite Tees**, **Muni Golf** or **MaxBogey** in the **Simulator** menu; it saves at once.
5. **Start your simulator**, then click **Connect** on the **Simulator Software** card on the **Home** page.
6. **Hit a shot!** Your numbers show up under **Last Shot** and in the **Shot Data** table, and they are sent to your simulator.

> **Tip:** The **Help** page inside the app contains this whole guide, so you can read it without leaving the app.

## Help & Documentation

**Installation**

- [Installing on Windows](docs/install-windows.md)
- [Installing on macOS](docs/install-macos.md)
- [Installing on Linux](docs/install-linux.md)

**Core Setup**

- [Connecting Your Launch Monitor](docs/launch-monitor.md) (Bluetooth Only vs. Wi-Fi + Bluetooth)
- [Simulator Setup](docs/simulator-setup.md) (GSPro, Infinite Tees, Muni Golf, custom)
- [Webcam Putting](docs/putting-setup.md)
- [Connector Relay (API Relay)](docs/api-relay.md)

**Features**

- [Video Replays & Alignment](docs/video-and-alignment.md)
- [Shot History, CSV Export & Your Files](docs/shot-history.md)
- [Phone & Tablet Page](docs/tablet-page.md) (optional home-network control page)
- [Update from the Phone](docs/update-from-phone.md) (ask the computer to update itself)
- [Status API](docs/STATUS_API.md) (read-only feed for other apps on your network)
- [Shot Optimizer](docs/shot-optimizer.md) (where your numbers sit against the references)

**Reference**

- [Tournament Play & Fair Play](docs/fair-play.md)
- [Troubleshooting & FAQ](docs/troubleshooting.md)

## Which Download Do I Need?

| Your computer | File to download |
| --- | --- |
| Windows 10 / 11 (64-bit) | `mlm2pro-bt-app-windows-x86_64.zip` |
| Mac with Apple Silicon (M1, M2, M3, M4...) | `mlm2pro-bt-app-macos-arm64.tar.gz` |
| Mac with an Intel processor | `mlm2pro-bt-app-macos-x86_64.tar.gz` |
| Linux (64-bit PC) | `mlm2pro-bt-app-linux-x86_64.tar.gz` |

## Thank You

Thank you to the many projects that came before this one and provided inspiration, code, or design ideas:

- [cam-putting-py by alleexx](https://github.com/alleexx/cam-putting-py)
- [gsp-r10-adapter by mholow](https://github.com/mholow/gsp-r10-adapter)
- [MLM2PRO-GSPro-Connector by springbok](https://github.com/springbok/MLM2PRO-GSPro-Connector)

## Disclaimer & Legal Notice

**Unofficial Project / Trademarks:**  
This project is an independent, community-developed interoperability tool. It is **not** affiliated with, endorsed by, certified by, sponsored by, or supported by Rapsodo Inc., Invant Inc. (Square Golf), GSPro, Infinite Tees, Muni Golf, MaxBogey, Callaway, Titleist, or Pureplay Golf. All product names, logos, and trademarks are the property of their respective owners and are used solely to identify compatible hardware and software.

**App Icon Credit:**  
App icon by Icons8 (https://icons8.com), used under the Icons8 free licence, which requires this credit.

**Interoperability Purpose (17 U.S.C. § 1201(f)):**  
This software is created solely to enable interoperability between lawfully owned golf launch monitors and third-party golf simulation software (including on operating systems not officially supported by the hardware vendors).

**No Vendor Code & No Subscription Bypass:**  
- This repository contains no vendor source code, binaries, firmware, or copyrighted assets.  
- This software is **not** intended to—and must not be used to—bypass vendor subscriptions, licensing requirements, or paid features. Users are responsible for complying with all applicable terms and maintaining any subscriptions required by their launch monitor or simulator vendor.

**No Warranty:**  
This software is provided "as is", without warranty of any kind. Use at your own risk.

**Rightsholder Contact:**  
If you represent a hardware or software vendor and have a concern regarding any content in this repository, please contact the maintainer directly via [GitHub (@Duwaynef)](https://github.com/Duwaynef) or `duwaynef-oss.reliably264@8shield.net` before submitting a formal takedown notice so the issue can be addressed promptly.
