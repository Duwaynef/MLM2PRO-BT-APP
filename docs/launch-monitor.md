# Connecting Your Launch Monitor

This page explains the ways MLM2PRO-BT-APP can talk to your Rapsodo MLM2PRO (Bluetooth, Wi-Fi + Bluetooth, or a USB cable), how to set each one up step by step, and how to keep the connection rock solid.

You choose the mode in **Settings** -> **Launch Monitor** -> **Connection Mode**. It is saved as soon as you pick it. While the unit is connected or connecting, the app first asks **Switch now?** because the switch disconnects it; while it is not, the switch happens at once.

## The Modes in Plain English

There are three modes. The table compares the two wireless ones; **USB Cable (Full Features)** gives you the same full features as Wi-Fi over a cable (see **Option 3** below).

| | Bluetooth Only (3rd-Party) | Wi-Fi + Bluetooth (Full Features) |
| --- | --- | --- |
| **How it talks** | Bluetooth the whole time | Bluetooth to wake and set up the unit, then your home Wi-Fi |
| **Shot data to your simulator** | Yes | Yes |
| **Alignment camera (live video)** | No | Yes (needs FFmpeg) |
| **Shot video replays** | No | Yes (needs FFmpeg) |
| **Unit level (tilt) readout** | No | Yes |
| **Rapsodo requirement** | A 3rd-party app authorized in the Rapsodo app | No third-party authorization needed |
| **Pairing in your computer's Bluetooth settings** | Yes, once | No |
| **Wi-Fi network needed** | No | Yes, computer and MLM2PRO on the same network — or the unit's own hotspot (see **Direct Connect** below) |

**Which should I pick?**

- Pick **Bluetooth Only (3rd-Party)** if you just want shots in your simulator with the least setup, or you play somewhere without Wi-Fi.
- Pick **Wi-Fi + Bluetooth (Full Features)** if you want the alignment camera, the level readout, and video replays of your shots, and your MLM2PRO runs firmware 3.x, 4.x or 6. Inside it, **Wi-Fi Mode** decides whether the unit joins your router (**Home Wi-Fi**) or runs its own hotspot that your computer joins (**Direct Connect**).

## Do I Need to Sign In to a Rapsodo Account?

**No sign-in happens inside this app.** It works like this instead:

- For an MLM2PRO on FW 6, Wi-Fi or USB is recommended. Over Bluetooth the unit cannot be disarmed from the app.
- **Bluetooth Only mode** uses the third-party authorization you set up in the **Rapsodo MLM2PRO mobile app**. The app reads that authorization automatically when it connects (you can see its expiry date in **Settings** -> **Third-Party Authorization**). Your computer needs an internet connection for this check.
- **Wi-Fi + Bluetooth mode** does not use the third-party authorization at all. The first time it connects to a unit, your computer needs internet access so the app can fetch that unit's security keys. After that they are stored (encrypted) in your **Settings.json**.

## Option 1: Bluetooth Only (3rd-Party)

**Step 1: Authorize a third-party app in the Rapsodo app**

1. Open the **Rapsodo MLM2PRO** app on your phone and sign in.
2. Go to **Play** -> **Third Party**.
3. Authorize **Awesome Golf**. (You do **not** need Awesome Golf itself. This app uses the same third-party access.)

> **Why:** Rapsodo only lets the MLM2PRO send shot data to outside programs when a third-party app is authorized on your account.

**Step 2: Pair the MLM2PRO with your computer (first time only)**

1. Turn the MLM2PRO on and wait for the light to turn **solid red**.
2. Open your computer's Bluetooth settings and choose **Add device** / **Pair new device**.
3. Pick the device named **MLM2-** followed by your serial number (on Linux it may appear as **BlueZ**, which is fine).
4. **Do not** pick the one named **MLM2_BT_...**. That is a different radio used for Wi-Fi setup.
5. Windows 11: if nothing shows up, set **Bluetooth devices discovery** to **Advanced** in **Bluetooth & devices** -> **Devices**.

**Step 3: Pick the mode in the app**

1. Open **Settings** -> **Launch Monitor**.
2. Set **Connection Mode** to **Bluetooth Only (3rd-Party)**; it saves at once.

**Step 4: Connect and play**

1. On the **Home** page, the **MLM2PRO** card shows the connection status. If it does not connect automatically, click **Connect**.
2. Start your simulator and **load into a round or the range**.
3. The MLM2PRO light turns **green** when it is ready for a shot. When you leave the round, it goes back to **blue**.

The **Check Token** button (Settings, **Third-Party Authorization**) checks your 3rd party token and tells how long is left on it. It is only offered in Bluetooth Only mode.

## Option 2: Wi-Fi + Bluetooth (Full Features)

In this mode the app uses Bluetooth to wake the MLM2PRO and hand it your Wi-Fi details. The unit then joins your network, and from that point everything (shots, video, level readout) travels over Wi-Fi, which is faster and has much more bandwidth than Bluetooth.

**Before you start**

- Your **computer** and the **MLM2PRO** must be on the **same Wi-Fi network**. (Your computer can be wired by Ethernet, as long as it is the same network.)
- Bluetooth must be on, but you do **not** need to pair the MLM2PRO in your computer's settings.
- Your computer needs internet access the first time you connect a unit.

**Step 1: Pick the mode**

1. Open **Settings** -> **Launch Monitor**.
2. Set **Connection Mode** to **Wi-Fi + Bluetooth (Full Features)**; it saves at once.

**Step 2: Enter your Wi-Fi details**

1. Go to **Settings** -> **Wi-Fi Setup**.
2. Click **Scan for Networks** and pick yours from the **Wi-Fi Network** dropdown — the networks the unit itself can see, strongest signal first with four signal bars, and the computer's own network marked "(this computer)" and preselected. The name box is only for a name the unit did not list (a hidden or unscanned network), chosen as **Other network…**. Click **Save** next to the box to keep it.
3. Type your **Wi-Fi Password** and click **Save** next to it. Tick **Show** to double-check it. The password is stored encrypted on your computer.
4. Pick a **Tracking Mode**: **Indoor** or **Outdoor**, to match where you are hitting; it saves at once. (Files from older apps that hold the unit's Practice or Range codes load without a warning and show Indoor.)

You can also skip this: as long as no Wi-Fi is set up, **Connect** on the **Home** page opens a **Wi-Fi Setup** window. Choose **Home Wi-Fi** (click **Scan for Networks** and pick yours from the dropdown, or **Other network…** for a hidden name, then enter the password) or **Hotspot** (see **Direct Connect** below), and click **Save & Connect**. With Home Wi-Fi this also turns on **Automatically Send Wi-Fi Settings on Connect**, so step 3 is done for you.

**Step 3: Send the Wi-Fi details to the MLM2PRO (provisioning)**

"Provisioning" just means handing the MLM2PRO your Wi-Fi name and password over Bluetooth so it can join your network.

- Click **Send Wi-Fi to MLM2PRO**, **or**
- Tick **Automatically Send Wi-Fi Settings on Connect** so the app does it for you every time it connects.

You will see the MLM2PRO card status move through messages such as **LOOKING FOR DEVICE**, **JOINING WI-FI...**, and **CONNECTING OVER WI-FI...** to **CONNECTED**. Once joined, the **Wi-Fi Setup** section shows the unit's **Firmware** and **IP Address** and a green **Wi-Fi Connected** badge.

If you see **WI-FI SETUP NEEDED, OPEN SETTINGS**, the app reached the unit by Bluetooth but still needs your Wi-Fi details. Fill them in and click **Send Wi-Fi to MLM2PRO**.

**Step 4: Align (optional) and play**

- As long as **Require Alignment Before Session** is on (**Settings** -> **Replay & Videos**; it is by default), the **Alignment** window opens automatically so you can line up and level the unit. Click **Start Session** when you are ready: the unit stays disarmed until you press **ARM** or your simulator asks for it (a simulator ready that arrived while the window waited is honoured at Start Session). See [Video Replays & Alignment](video-and-alignment.md).
- The unit connects **disarmed**. It gets ready when your simulator asks for it (as soon as you are in a round) or when you click **ARM**.
- The card's status always follows the unit's confirmed state: it reads **READY** when the unit confirms an ARM — whether that confirmation arrives as the unit's own ack or as its periodic status broadcast, if the ack is ever lost — and back to **DISARMED** when the unit disarms. Pressing **ARM** while the Alignment window waits ends its *align* status at once, instead of leaving it until the ack.

## Option 3: USB Cable (Full Features)

Plug a **data-capable USB-C cable** from the unit's USB-C port to your computer, pick **USB Cable (Full Features)** as the **Connection Mode**, and connect. The unit serves a network link over the cable, so there is no Bluetooth pairing and no Wi-Fi setup. You get the same features as Wi-Fi mode: alignment camera, level readout and shot video replays (these need FFmpeg).

## Firmware 6

On firmware 6 the app opens an **Alignment** window of its own and a ball video popup. Both cameras can be used while the unit is armed (for example to place the ball). Alignment never arms the unit. Firmware 3.x and 4.x behave differently: no video while the unit is armed.

## Direct Connect (MLM2PRO Hotspot)

**Wi-Fi + Bluetooth** mode has a second way to reach the unit, chosen with **Wi-Fi Mode** in **Settings** -> **Wi-Fi Setup**:

- **Home Wi-Fi (Local Network)** — the default, and what every `Settings.json` written before this setting existed does. The app sends your router's name and password to the unit and it joins your network as a client. See Option 2 above.
- **Direct Connect (MLM2PRO Hotspot)** — the unit runs its own Wi-Fi access point and this computer joins it. Nothing is sent to your router, and no home Wi-Fi details are needed (the fields are greyed out).

Use Direct Connect where there is no suitable Wi-Fi network, or where you do not want the unit on the same network as your computer's other traffic.

**How it works**

1. Over Bluetooth the app switches the unit to access-point mode and reads back the hotspot name and password it generated.
2. It then joins that hotspot from your computer: `netsh wlan` on Windows, `nmcli` on Linux, `networksetup` on macOS.
3. Only once this computer really holds a `192.168.35.x` address does the app connect to the unit at `192.168.35.1`. If the join did not work, it says so instead of dialling a dead address, and shows you the name and password to join by hand.

**Step by step**

1. Open **Settings** -> **Wi-Fi Setup** and set **Wi-Fi Mode** to **Direct Connect (MLM2PRO Hotspot)**. The switch rebuilds the session, so while the unit is connected the app asks **Switch now?** first. It then reconnects and the unit's hotspot appears in the **MLM2PRO Hotspot** panel.
2. If the computer did not join by itself (it tries for about a minute or two), join it manually from your operating system's Wi-Fi list using the **Hotspot Name** and **Hotspot Password** shown there (each has a **Copy** button). The app notices and connects. The unit keeps the same hotspot until it is restarted or switched back.
3. Once the computer is on the hotspot the status line reads **CONNECTED** as usual, and **IP Address** shows `192.168.35.1`.

Notes:

- The hotspot password is read from the unit each time it connects and is only ever shown in this window — it is never written to `Settings.json` or to the log.
- While the computer is on the unit's hotspot it usually has no internet access, so connect to the internet some other way if you need it (for example Ethernet, or a second Wi-Fi adapter).
- When you click **Disconnect**, switch the mode, or close the app, the computer goes back to the Wi-Fi network it was on, and the hotspot is removed from its saved networks again unless you had saved it yourself. With a second Wi-Fi adapter that is not in use, the app joins with that one and leaves your home network alone.
- Switching back to **Home Wi-Fi** leaves the unit in hotspot mode until it gets your Wi-Fi settings: click **Send Wi-Fi to MLM2PRO**, or tick **Automatically Send Wi-Fi Settings on Connect**.
- The first time, let the app connect while the computer has internet access: it fetches the unit's keys before it joins the hotspot.
- Switching **Wi-Fi Mode** rebuilds the connection, exactly like switching **Connection Mode** does.

## Square Golf Home and Omni (Experimental)

The app can also work with **Square Golf** launch monitors over Bluetooth. This support is new and experimental: **shots and stick alignment have been confirmed on a real Home over Bluetooth** (Linux and Windows). The **Omni** is not tested yet; club data came back empty and is not confirmed, and spin modes and putts were not individually confirmed on hardware. Please compare the first shots with the numbers in the Square Golf app.

1. Close the **Square Golf** app on your phone. The unit only accepts one connection at a time.
2. Turn the unit on. Do **not** pair it in your computer's Bluetooth settings.
3. In **Settings** -> **Launch Monitor**, set **Launch Monitor** to **Square Golf (Home / Omni)**. The app switches over within a few seconds — it asks **Switch now?** first while the unit is connected; there is no need to restart it.
4. On the **Home** page, click **Connect** if it does not connect by itself, then load into a round or the range.

The **Square Golf** card on the **Home** page shows what the unit sees: **No Ball**, **Move Ball** (orange) or **Ball Ready** (green). The **Ball Position** button at the top opens the position window at any time; opened that way, it stays open until you close it. The window starts near the bottom right corner of your main screen, or the screen and corner you pick in the settings, and remembers where you move it and how large you make it. The light square is the hitting area, 15 x 15 cm (6 x 6 in) on a Home and 25 x 25 cm (10 x 10 in) on an Omni. The ball can lie anywhere inside it.

**Alignment (Home only):** to make sure straight shots also fly straight in the simulator, click **Alignment** at the top.

1. Lay the alignment stick on the floor straight in front of the unit, 42 cm (16.5 in) away, pointing at your target. This is not where the ball goes: the ball lies 23 cm (9 in) further from the target. Leave the stick still. The unit can need half a minute or longer to find it.
2. The window shows how far the stick points to the left (**L**) or right (**R**) of where the unit points. Turn the unit until it is close to 0.
3. Click **Save**. The app corrects the direction of every shot and putt by what is left, up to 5 degrees. The unit is ready for shots again once the window is closed.

The saved angle is shown on the **Alignment** button. It is kept when you restart the app, so align again, or click **Remove** in that window, whenever the unit has been moved.

After you click **Disconnect**, the app leaves the unit alone until you click **Connect** again, so your phone can use it.

| Setting | What it does |
| --- | --- |
| **Model** | **Automatic** recognizes the unit by itself. Choose **Home** or **Omni** only if it gets it wrong. |
| **Spin** | **Measured** or **Calculated**. A Home needs OS version 1.1 or newer to measure spin; older ones always calculate it. The mode really in use is shown below the setting while connected. |
| **Hand** | **Follow simulator** sends the hand your simulator has selected. **Right** or **Left** overrides it, for everything the app tells the unit: the club and the alignment stick. |
| **Send Selected Club to Launch Monitor** | Tells the unit which club and hand your simulator has selected. Turn it off if shots are not detected with some clubs. |
| **Ball Position Window**: **Screen**, **Position** | The screen and the corner, or the center, where the **Ball Position** window opens, for example your projector or a second screen. **Automatic** is your main screen, which is also used while the chosen one is not connected. Both take effect at once. If you move the window yourself, it stays where you put it and the position shows **Custom**; pick a screen or position to send it back. |
| **Ball Position Window**: **Size** | Five sizes from 0.5x to 2x, or **Custom** for your own: use the slider, or type any number from 0.2 to 20 and press Enter. The window never gets larger than the screen, and very small ones show only the picture. Takes effect at once. If you resize the window yourself, this shows **Resized by Hand**; pick a size to go back. |
| **Alignment Window** | The same for the **Alignment** window, which opens in the center of your main screen by default. |
| **Show Ball Position While Placing the Ball** | Keeps a small window open while the unit waits for the ball. It shows which way to move the ball, and closes a few seconds after the ball is ready. |
| **Ignore Full Shots Without Spin** | A full shot without spin is usually a misread and flies far too long. Off by default. Putts are always sent. |

The Home does not send club speed, so it is shown as 0. Club path, face angle, angle of attack and loft need a mark on the club: the club marker on the Home, the shaft sticker on the Omni. With **Enable Webcam Putting** on, putts come from the putting camera and the unit's own putt readings are ignored.

**Reporting a problem:** set **Settings** -> **Diagnostics** -> **Log file** card -> **Log Level** to **Trace**, repeat the problem, and attach **appLog.log** to your report. It then contains every message exchanged with the unit.

## Rapsodo MLM2XPRO (Experimental)

The **MLM2XPRO** is its own entry in the **Launch Monitor** list, separate from the MLM2PRO. This support was written from an analysis of Rapsodo's app and **has not been tried with a real unit**, so it may not connect or measure correctly.

### Connection modes

**Settings** -> **Launch Monitor** -> **Connection Mode**:

| Mode | What it does | Status |
| --- | --- | --- |
| **Bluetooth Only** | Shot data over the V3 Bluetooth link. No shot videos. | The default; the only mode tried at all. |
| **Wi-Fi (experimental)** | The unit joins your Wi-Fi network (the name and password below, sent over Bluetooth when connecting), then the app talks to it over Wi-Fi with the same protocol stack the MLM2PRO uses. Shot video downloads are expected to work. | Untested. |
| **USB Cable (experimental)** | The unit serves a network link over the USB-C port; the app finds it and uses it. Untested. |

Switching the mode while the unit is connected asks first; the switch disconnects it.

**Wi-Fi mode** needs the network name and password that appear under the **Launch Monitor** card; they are stored coded on disk, like the MLM2PRO's. The unit reports its address after joining; if it does not, the app looks for it over mDNS and then uses the address saved from an earlier session. The unit's own hotspot mode and the alignment wizard are **not** part of this.

**USB mode** tries the MLM2PRO's address (`192.168.36.1`) first. If nothing answers, it looks at the network interfaces that appeared since the app started, and probes the gateway-like peer of a small private subnet on ports 53560 and 32501 — never your home network. On Linux the adapter's USB id is logged when the OS gives it; on Windows and macOS it is not, so the tester guide below asks for it by hand. On macOS the OS has no RNDIS driver: start a bridge (for example TetherKit) first.

### Connecting

1. Close the Rapsodo app on your phone.
2. Turn the unit on.
3. In **Settings** -> **Launch Monitor**, set **Launch Monitor** to **Rapsodo MLM2XPRO**; it saves at once.
4. On the **Home** page, click **Connect** if it does not connect by itself.

The **Launch Monitor** card carries the MLM2XPRO's own rows: the **Ball**, the
**Extra Device Name** and **Send Selected Club to Launch Monitor** beside the
generic connection settings, and — under a collapsed **Advanced** heading — the
air pressure, temperature, sleep and switch-off times. The unit comes with the
buyer's choice of **Titleist Pro V1** or **Callaway Chrome Tour** RPT balls, so
the menu starts with those two and a new file starts on the Chrome Tour; pick
the ball that is in your box. **Tournament Mode** is on by default, also after
updating. While it is on (or a recorded round holds it on), the unit is always
told standard air — 1013.25 hPa and 15 °C — whatever the Advanced rows say, and
they grey out with the note "Off in Tournament Mode". Tournament Mode only
limits what this app sends; it does not make shots valid for Pureplay
competitions. There is no session-type choice any more: the unit is
always told Courses. If your unit is not found over Bluetooth, enter part of
its Bluetooth name under **Extra Device Name**.

A unit that asks for Rapsodo's online activation cannot be used yet. Compare the first shots with the Rapsodo app, especially whether left and right spin and direction are the right way round.

### Tester guide: reporting a problem in Wi-Fi or USB mode

Nobody here has an MLM2XPRO, so the trace log is how the modes get debugged remotely. Please do this:

1. Set **Settings** -> **Diagnostics** -> **Log file** card -> **Log Level** to **Trace**. Everything below happens at this level. While Trace is on, restarting the app keeps the previous log (it is backed up under `logs/` and included in the export), so a crash or a restart does not lose the evidence.
2. Connect, hit **3 shots**, and if a video is announced, let it download.
3. Use the app's **log export** (the zip it offers) and send it. It contains `appLog.log` and, if you ticked it, `Settings.json` — the settings in there hold only coded values; the log holds no Wi-Fi name or password, keys, tokens, full serials, MAC addresses or home addresses (a home address keeps its last number only; the unit's USB-link address and `192.168.35.1` are logged in full).
4. For **USB mode** also send:
   - Linux: the output of `lsusb -v` with the unit plugged in, **with the `iSerial` line removed** (it holds the serial).
   - Windows: the network adapter's name and IPv4 address (Device Manager or `ipconfig`), and the adapter's hardware ids if you can see them.
   - macOS: whether you started a USB bridge, and which one.
5. Note roughly when you clicked Connect, and anything the unit's light or screen showed.

What the log gives back, per connection attempt (`XPRO-BLE`, `XPRO-WIFI`, `XPRO-USB`, `XPRO-LAN`, `XPRO-FILE` tags, attempt number, ms since the attempt started):

- the app version and OS, the connection mode, and the unit with its serial masked;
- for Bluetooth: the advertisement data and the GATT characteristics with their properties;
- for USB: the adapter name, own address, peer, subnet, which ports answered, and the USB id where the OS gives it;
- every command and event in both directions with its id, name, sequence number, length and, for answers, the time it took; unknown or undecodable messages as hex (first 512 bytes) with the reason;
- every step with OK / FAILED / NOT REACHED and a final summary block — also at Info level when an attempt fails;
- file transfers as one line per file: name, type, size, duration, checksum result.

The first constants to check when a mode fails are marked in the source, and they are no longer guesses: the wire ids, the `PIPIPI_DR`/`POPOPO` sentinels and the file-transfer ports (64646/64660) are verified against the unit's behaviour and captures, and there is no CoAP exchange on V3. The CurveZMQ key seed is verified too: the server key is fetched from the unit's `:53560` over a plain socket — it sends 100 random bytes and XOR-decodes the first 41 bytes of the reply into a Z85 key — exactly what the `:53560` probe here does, as the vendor app does it, and the client keypair is generated fresh per connection. The XPRO fetch accepts a reply as short as the 41-byte key stride, and the trace logs the exchange's public facts: which ports answered, the reply's length and frame count, and the peer's ZMTP mechanism and version. What stays open: the authentication key material, the USB ids and subnet, and activation. The trace names each of them when it matters.

## Auto-Connect and Reconnecting

These live in **Settings** -> **Launch Monitor**:

- **Auto-Connect Launch Monitor:** Connects as soon as the app opens and keeps trying in the background. Leave this on.
- **Ball:** The ball you play, which is what the unit reports your shots for. The default is **Callaway RPT (came with the MLM2PRO)**, the ball the unit ships with; change it only when you play a different one, because the unit corrects spin and flight per ball. It applies in Wi-Fi and USB mode as soon as you save, and over Bluetooth from the next connection on.
- **Reconnect Wait Time:** How many seconds to wait between reconnect attempts after the connection drops (default **10 s**).
- **Device Name:** Read-only. Shows the unit the app last connected to.

**Arming:** When your simulator is in a round and ready for a shot, the app automatically **arms** the MLM2PRO (green light). You can also use the **ARM** / **DISARM** buttons on the MLM2PRO card yourself. If the simulator's connection drops or the game closes, the app disarms the unit after a short grace period (10 seconds) — but only when the simulator had armed it; a manual **ARM** is never overridden, and a simulator that reconnects within the grace period keeps the arm. When a round ends (or the simulator is gone), any arm the driver still has queued, retried or waiting for the unit's own post-shot re-arm is withdrawn too: the unit stays disarmed until the next round or a manual **ARM**.

If an **ARM** — yours or the simulator's — goes out and the unit does not confirm it within 10 seconds (a healthy unit answers in about a second), the app retries it, and if the unit still has not answered the status reads **ARM NOT CONFIRMED, RESTART THE MLM2PRO**: restart the unit. The warning is advice only — it never disconnects or re-arms anything by itself — and it clears as soon as the unit confirms an ARM, reports a disarm, the connection drops, or a new session starts.

## The MLM2PRO Card on the Home Page

- **Status line:** What the connection is doing right now, such as **CONNECTED, READY**, **DEVICE SLEEPING**, or **DISCONNECTED**.
- **Batt** and **Signal:** Battery level — a bolt on the pill means the unit is charging — and Bluetooth signal strength in dBm (closer to 0 is stronger; around -80 dBm or lower is weak).
- **Connect / Disconnect, ARM / DISARM:** Manual controls. After **Disconnect** the app leaves the unit alone until you click **Connect** again, even with **Auto-Connect Launch Monitor** on. One exception: when the simulator had armed the unit, **Disconnect** disarms it at once; a manual **ARM** is never overridden.
- **Refresh:** Refreshes the shot data connection. Use it if the light is green but shots are not appearing.

## Best Practices for a Stable Connection

- **Keep it close.** Bluetooth works best within a few meters with nothing metal in between. A USB Bluetooth adapter on a short extension cable, placed in view of the MLM2PRO, helps a lot on desktop PCs.
- **Charge the MLM2PRO.** A low battery causes dropouts and sleep.
- **Avoid crowded 2.4 GHz air.** Microwaves, wireless speakers, and lots of other Bluetooth devices nearby can interfere.
- **Strong Wi-Fi (Wi-Fi mode).** Put your router or a mesh point near your hitting bay. A wired connection for the computer is ideal.
- **One app at a time.** Close the Rapsodo mobile app and any other connector before connecting. Only one program can talk to the MLM2PRO at once.
- **Do not press other buttons while the light is green.** If shots stop appearing, try **Refresh** first.

Still stuck? See [Troubleshooting](troubleshooting.md).
