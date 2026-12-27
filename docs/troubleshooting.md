# Troubleshooting & FAQ

Most problems have a quick fix. Find your symptom below and work through the steps in order.

## First Things to Try

1. **Restart the MLM2PRO.** Turn it off, wait 10 seconds, and turn it back on.
2. **Restart the app.** Click the power button at the far left of the top bar to shut it down cleanly, then open it again.
3. **Close other apps that use the MLM2PRO**, such as the Rapsodo mobile app or another connector. Only one program can talk to it at a time.
4. **Look at the status lines** on the **Home** page cards. They usually say exactly what is wrong.

## Bluetooth

**The app never finds my MLM2PRO**

- Make sure Bluetooth is **on** in your computer's settings.
- **macOS:** Check **System Settings** -> **Privacy & Security** -> **Bluetooth** and make sure **MLM2PRO-BT-APP** is allowed. Quit and reopen the app after changing it.
- **Linux:** Check that BlueZ is running: `systemctl status bluetooth`. Start it with `sudo systemctl enable --now bluetooth` and run `rfkill unblock bluetooth`.
- Move the computer (or USB Bluetooth adapter) closer to the MLM2PRO.
- Check that **Auto-Connect Launch Monitor** and **Wake Launch Monitor Automatically** are ticked in **Settings** -> **Launch Monitor**.

**First-time pairing problems (Bluetooth Only mode)**

On **Windows**, if you previously used another MLM app or an older unit, disconnect first and click **Remove Old MLM Pairings** in **Settings** -> **Launch Monitor** to clear stale Bluetooth pairings starting with `MLM2` (`MLM2_BT_...`, `MLM2-...`, `MLM2XPRO...`). If you prefer to do it by hand (or on macOS/Linux):

1. Close the app.
2. In your computer's Bluetooth settings, **remove / forget** the MLM2PRO.
3. Turn Bluetooth **off and on** again.
4. Pair the device named **MLM2-** plus your serial number (on Linux, **BlueZ** is fine). **Do not** pair **MLM2_BT_...**.
5. Wait a moment, then open the app.

**The light stays red and never turns green (Bluetooth Only mode)**

- Power on the MLM2PRO and wait for a **solid red** light before opening the app.
- Make sure your simulator is **in a round or on the range**. The unit only turns green when the simulator is ready for a shot.
- Your 3rd party token may have expired. Click **Check Token** under Settings, **Third-Party Authorization** (Bluetooth Only mode); it tells how long is left on the token. If it fails, or the status shows **3RD PARTY TOKEN EXPIRED, REFRESH IN RAPSODO APP**, open the Rapsodo app and re-authorize **Awesome Golf** under **Play** -> **Third Party**.
- **CONNECT TO YOUR MLM2PRO ONCE FIRST** means the app has not received your 3rd party token yet. Connect once with internet access.

**The light is green but no shots appear**

- Click **Refresh** on the MLM2PRO card. Avoid pressing other connection buttons while the light is green.
- If it is still stuck, turn the MLM2PRO off and on again.

**The connection keeps dropping**

- Charge the MLM2PRO; a low battery causes dropouts.
- Check **Signal** on the MLM2PRO card. Readings around **-80 dBm** or lower are weak. Move closer or use a USB Bluetooth adapter on an extension cable.

## Wi-Fi + Bluetooth Mode

**It stays on "WI-FI SETUP NEEDED, OPEN SETTINGS"**

The app reached the MLM2PRO over Bluetooth but has not given it your Wi-Fi details. Go to **Settings** -> **Wi-Fi Setup**, enter your **Wi-Fi Network Name** and **Wi-Fi Password** (click **Save** next to each box), then click **Send Wi-Fi to MLM2PRO**.

**It never gets past "JOINING WI-FI..."**

- Double-check the Wi-Fi name and password (tick **Show**). Both are case-sensitive.
- Make sure your **computer is on the same network** as the one you gave the MLM2PRO. Guest networks often block devices from seeing each other; use your main network.
- If your router has separate **2.4 GHz** and **5 GHz** network names, try the 2.4 GHz one.
- Move the MLM2PRO closer to your router or a mesh point.

**Wi-Fi connected, but the app cannot reach the unit**

- Allow the app through your computer's firewall on **private networks**. On Windows, if a **"Allow access?"** popup appeared the first time, it may have been dismissed; check **Windows Defender Firewall** -> **Allow an app through firewall**.
- Some routers have "AP isolation" or "client isolation" turned on, which stops devices talking to each other. Turn it off for your main network.
- Restart the MLM2PRO and the app.

**The first connection fails on a new unit**

The first time you connect a unit in Wi-Fi mode, your computer needs internet access so the app can fetch that unit's security keys. Check your internet connection and try again.

## Simulator Will Not Connect

**Status shows CONNECTION FAILED, IS THE SIMULATOR RUNNING? or NOT CONNECTED**

1. Make sure the simulator is **running** (for GSPro, its **Connect / OpenAPI** window must be open).
2. Check **Simulator Port** in **Settings** -> **Simulator**: **921** for GSPro, **999** for Infinite Tees, **9210** for Muni Golf. **921** is also the usual port for MaxBogey Sim, though that is not yet confirmed with the product. Pick the matching name in the **Simulator** menu to be sure.
3. Same computer? **Simulator IP Address** should be **127.0.0.1**.
4. Another computer? Use that computer's IP address (see [Simulator Setup](simulator-setup.md)) and make sure both are on the same network.
5. Allow the simulator through the **firewall** on the simulator computer (inbound TCP on its port).
6. Click **Save** next to the address and port if you changed them, then **Connect** on the **Simulator Software** card.

**Connected, but shots do not show up in the simulator**

- Click **Send Test Shot** on the **Simulator Software** card. If the test shot appears, the simulator link is fine and the issue is on the launch monitor side (see the Bluetooth or Wi-Fi sections above).
- **CONNECTED, SHOT NOT READ, HIT AGAIN** means the simulator rejected that shot's data. Just hit again.
- Make sure no other connector is also connected to the simulator. Use the [Connector Relay](api-relay.md) if you need two.

**The Connector Relay will not start**

The message under **Enable Connector Relay** explains why. On **Linux**, ports below 1024 need special permission; use a higher port such as **9510**. If it says **already in use**, choose a different port.

## Putting

**No camera is listed**

- Plug in the webcam and click **Refresh** in the putting window.
- **macOS:** Allow **Camera** in **System Settings** -> **Privacy & Security** -> **Camera**, then reopen the app.
- **Linux:** Add your user to the **video** group (`sudo usermod -aG video $USER`) and log out and back in.
- Close other apps that may be using the camera (video calls, OBS, and so on).

**The ball is not detected**

- Tick **Show Detection View**. The ball should be a clean white blob.
- Try a different **Ball Color** (for example **Yellow 2** or **White 2**), or improve the lighting.
- If the side panel says the ball is ignored because of its size, click **Set From Ball**, or adjust **Ball Radius** yourself.
- Make sure the ball sits inside the green **Starting Zone**. Nothing outside of the two zones is detected.

**Putts are detected but do not reach the simulator**

- Putts are only sent when the **putter is selected** in the simulator (**CLUB: PT** on the **Simulator Software** card). For testing, turn on **Allow Test Putts Without Putter**.
- Make sure **Enable Webcam Putting** is ticked in **Settings** -> **Webcam Putting** and the **Webcam Putting** card says **Enabled**. If not, click **Connect** on that card.

**Putts go the wrong way, or too short / long**

- Check **Putt Direction** and try **Invert Push / Pull (Flip HLA)**.
- Keep **Auto Calibration** on, or adjust **Manual Scale**, then fine-tune **Speed Multiplier**.

**External putting app says "ball_tracking.exe missing"**

Set **External Putting App Path** to the full location of **ball_tracking.exe**, or switch back to **Use Built-in Putting**.

## Video and FFmpeg

**Video says "ffmpeg missing" or "ffmpeg not found"**

Every release bundles FFmpeg next to the app: make sure you extracted the whole archive and that **ffmpeg.exe** / **ffmpeg** is still beside the program. Only when it really is missing, install one (see [Windows](install-windows.md), [macOS](install-macos.md), or [Linux](install-linux.md)) and then **quit and reopen the app**. Confirm it is found by running `ffmpeg -version` in a terminal.

**macOS: installed with Homebrew but still "not found"**

Check where it was installed with `which ffmpeg`. The app checks `/opt/homebrew/bin`, `/usr/local/bin`, and `/opt/local/bin`. If yours is elsewhere, copy or link it into `/usr/local/bin`.

**No video at all, even with FFmpeg**

Video only works in **Wi-Fi + Bluetooth (Full Features)** mode. In **Bluetooth Only** mode there are no cameras.

**Video is stalled or choppy**

Close and reopen the **Alignment** window, turn on **Reduce Live Video Quality (Slow Computers)** in **Settings** -> **Replay & Videos**, and improve your Wi-Fi signal.

## macOS: "App is damaged" or "cannot be opened"

The Mac release is not notarized by Apple, so Gatekeeper blocks it after a browser download. Follow **Step 4** in [Installing on macOS](install-macos.md), or run this in Terminal:

```bash
xattr -cr /Applications/MLM2PRO-BT-APP.app
```

## Windows: "Windows protected your PC"

Click **More info**, then **Run anyway**. See [Installing on Windows](install-windows.md).

## Phone & Tablet Page stays blank or loads forever (firewall)

If the page never appears on the phone or tablet, the computer's firewall is
the usual cause: distributions such as CachyOS ship **ufw** active with
incoming connections denied, so the page's port (8099 by default) is dropped
silently and the page loads forever.

On Linux, **Settings -> Phone & Tablet** detects ufw and firewalld and,
when a rule for the port is missing, offers an **Allow on Firewall…** button
and the exact command. It asks for the administrator password, and the rule it
adds allows **only your home network** (the chosen address's subnet) on that
**one port** — not the whole machine. Windows and macOS ask the user
themselves when the page first listens, so the app never touches their
firewalls.

On **Windows**, if a phone (including **Android Chrome**) cannot connect:

- Check **Windows Defender Firewall** -> **Allow an app through firewall** and
  make sure **MLM2PRO-BT-APP** is allowed on **Private networks**.
- On a PC with more than one network adapter, pick your main LAN/Wi-Fi address
  under **Page Address** if needed (the default **Auto (best)** follows the
  Windows default route).
- If the phone warns about the self-signed certificate, choose **Advanced** →
  **Proceed** (on Android Chrome, or the matching option in your browser), or
  switch to **HTTP** in **Settings -> Phone & Tablet**.

Manually, the same rule is:

```bash
sudo ufw allow from 192.168.1.0/24 to any port 8099 proto tcp comment "MLM2PRO-BT-APP phone page"
```

(substitute your home network and port), or with firewalld:

```bash
sudo firewall-cmd --permanent --add-rich-rule='rule family="ipv4" source address="192.168.1.0/24" port port="8099" protocol="tcp" accept'
sudo firewall-cmd --reload
```

To remove it again, the settings section offers **Remove Firewall Rule…**, or:

```bash
sudo ufw delete allow from 192.168.1.0/24 to any port 8099 proto tcp
```

## Settings Are Back to Default or Not What You Set

The app reads **Settings.json** from the folder where the app itself (the **.exe**) is, not from the folder you start it from. A shortcut with a different "Start in" folder, a launcher, or a command line run from another folder does not change that. Copying only the .exe into a new folder starts with default settings; copy **Settings.json** along with it. (If the .exe's folder cannot be written to, such as **Program Files**, the app uses `%APPDATA%\MLM2PRO-BT-APP` instead.)

## Getting Help and Sharing Logs

1. Open **Settings** -> **Diagnostics** and click **Open Debug Console** to see the live log.
2. To share a log file, find **appLog.log** in the app's data folder (see [Shot History & Your Files](shot-history.md)).
3. Passwords and sensitive tokens are automatically hidden in the log, but take a quick look before posting it anywhere.
4. Open an issue on the [GitHub Issues page](https://github.com/Duwaynef/MLM2PRO-BT-APP/issues) describing what you expected, what happened, your operating system, and your connection mode, and attach the log.

## FAQ

**Why are the test shots greyed out?**
Tournament Mode is on by default, also after updating. Test shots are off until you turn it off in **Settings** -> **Simulator** -> **Tournament Mode**. Tournament Mode only limits what this app sends; it does not make shots valid for Pureplay competitions.

**Do I need third-party authorization?**
For **Bluetooth Only (3rd-Party)** mode, yes: authorize a third-party app in the Rapsodo MLM2PRO app, and this app reads that authorization when it connects. **Wi-Fi + Bluetooth** mode does not use third-party authorization.

**Do I need Awesome Golf?**
No. You only authorize Awesome Golf in the Rapsodo app; this app uses that same third-party access.

**Can I use the app without FFmpeg?**
Yes. Only the alignment camera and video replays need it.

**Does the app send my data anywhere?**
Shot data goes to your simulator (and any app connected to the Connector Relay). The app also contacts Rapsodo's servers for authorization and security keys, and GitHub to check for updates.

**How do I update?**
When the red **Update Available** button appears in the top bar, click it. The app installs the new version and restarts. Your settings and shots are kept. You can also check for updates yourself under **Help** -> **About & Updates**, where the **Update channel** choice decides what is offered: **Preview** offers preview and test builds as well. Until you pick a channel it follows the build — a preview build offers previews, a full release only full releases — and when the stable channel has no full release yet the app says so instead of claiming you are up to date.

### The app looks blurry or behaves oddly on Linux with Wayland

On Wayland the app runs through XWayland, because only there can it place its windows and keep them above your simulator. Start it with the environment variable `MLM2PRO_WAYLAND=1` to run it natively instead. Your desktop then decides where windows open.
