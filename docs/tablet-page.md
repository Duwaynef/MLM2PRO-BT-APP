# Phone & Tablet Page (optional)

A simple control page for a phone or tablet on the same home network. It shows
your simulator and launch-monitor status, the last shot and recent shots, saved
swing videos, and a few settings, so you can run a session from across the room
instead of walking back to the computer.

The page is **off by default**. While it is off the app opens no network listener
and does no web work.

## Turning It On

1. Open **Settings** -> **Phone & Tablet Page**.
2. Tick **Enable Phone & Tablet Page**.
3. Set the **Port** if you need one other than `8099`, then click **Save**.

The section then shows a **Pairing Code**, a **QR Code** with its address as
text underneath, the local addresses you can open (with a picker when there is
more than one), and how many devices are paired.

## Firewall (Linux)

If the computer runs **ufw** or **firewalld**, the section detects it and, when
no rule for the page's port exists, says so and offers an **Allow on
Firewall…** button next to the exact command it would run. The button asks for
the administrator password and adds a rule that allows **only the home
network** — the subnet of the address the QR uses — on that **one port**, with
the comment `MLM2PRO-BT-APP phone page` so it can be recognised and removed
again (**Remove Firewall Rule…**). Nothing is ever changed without that click,
and nothing is changed at all on Windows or macOS, which ask the user
themselves. See [Troubleshooting](troubleshooting.md) for the manual commands.

## Pairing a Phone or Tablet

The page pairs one device at a time with a one-time code:

1. On the **Phone & Tablet Page** settings section, keep it open while you pair.
   The code lasts **5 minutes** and works **once**; reopening the section makes a
   new one.
2. On the phone or tablet, either scan the QR code or open
   `http://<computer-address>:<port>` and type the code.
3. The device gets a private session cookie. Only that device is paired; the code
   itself is never sent through the URL query, it stays in the page fragment.

**Forget All Devices** (two clicks) closes every paired device at once and makes
them pair again.

### Home-Screen icons keep their own cookies

A browser stores the session cookie per profile, and an installed
**Add to Home Screen** icon (iPad or iPhone) can get its own separate storage.
That means an icon installed earlier — or a second icon for the same page — is a
separate pairing: it may ask for the code **once more** the first time you open
it, even though another icon stays paired. That is the one-time-code rule doing
its job, not a fault. Re-pair it once and it stays paired.

## What The Page Shows

- **Simulator** — connection state, club, handedness, Tournament Mode and relay
  badges, and the Connect / Cancel / Disconnect buttons.
- **Launch monitor** — state, battery and signal, plus Connect / Disconnect and
  ARM / DISARM.
- **Last shot** and **Recent shots** — the key numbers, and the saved Shot Vision
  and Impact Vision clips when they exist. Videos play in the page with speed and
  frame controls.
- **Settings** — simulator choice, Connect Automatically, Tournament Mode (on by
  default, also after updating), and a short list of launch-monitor settings (for the MLM2PRO: Auto Wake, Ball and, on
  Native Wi-Fi, Tracking Mode; for the MLM2XPRO and Square Golf: their main
  options). This is a small subset — the full settings stay in the desktop app.

Changes made on the tablet save at once, and the desktop app sees them. A setting
you are mid-way through editing on the desktop is not clobbered by a tablet
change to a different setting.

## Phones and Small Screens

The page adapts to the **size and orientation** of the screen, not to the device
name — there is no phone/tablet detection:

- **Portrait phone:** a bottom tab bar (Home / Shots / Settings) sits within thumb
  reach, and the Last Shot numbers are big two-column tiles so ball speed, spin
  and launch stay on screen without scrolling.
- **Landscape phone:** the tiles run four across and status plus buttons stay on
  one slim row; safe-area insets keep content clear of notches and home bars.
- Tap targets are at least 44 px, form controls use 16 px text so iOS does not
  zoom, and nothing needs hover. At 320 px width and with large system text the
  page never scrolls sideways.
- Videos play **inline and muted** (as phones require) and the video controls fit
  both orientations; rotating keeps your place in the clip.
- Heights use dynamic viewport units (`dvh`/`svh`), so the browser's own bars
  never cover the tab bar.

## Add To Home Screen

On a tablet you can install the page like an app: in Safari (iOS) use
**Share** -> **Add to Bookmarks / Home Screen**, or on Android Chrome use
**Menu** -> **Add to Home screen**. It then opens full-screen without browser
chrome.

## Good To Know

- **Plain HTTP, home network only.** The page is not encrypted and is meant only
  for devices you trust on your local network. It refuses connections from
  outside your private network and never exposes serials, passwords, keys or file
  paths. **Do not** port-forward it or expose it to the internet.
- **Windows firewall.** The first time the page runs, Windows Firewall may ask
  whether to allow the app. Tick it for **private networks** so tablets can reach
  it. If a tablet cannot connect, check that the app is allowed through the
  firewall on the private network.
- **Screen sleep.** A web page cannot reliably keep a tablet awake. If the device
  locks its screen, the page pauses and reconnects by itself when you wake it;
  buttons stay disabled while it is disconnected. For a long session, keep the
  tablet plugged in and raise its auto-lock timeout if you can.
- **Works offline.** The page needs the app and your home network, but not the
  internet.

> **Note:** The page is built and tested against current Safari, Chrome and
> Firefox engines, including headless-browser runs and screenshots at phone,
> tablet and desktop sizes. It has not been verified on a physical iPad or iPhone.