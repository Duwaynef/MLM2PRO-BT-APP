# Phone & Tablet Page (optional)

A simple control page for a phone or tablet on the same home network. It shows
your simulator and launch-monitor status, the last shot and recent shots, saved
swing videos, and a few settings, so you can run a session from across the room
instead of walking back to the computer.

The page is **off by default**. While it is off the app opens no network listener
and does no web work.

## Turning It On

1. Open **Settings** -> **Phone & Tablet**.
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

### The ufw Application Profile (Optional)

The Linux download also includes a ufw application profile for the page's
port: `mlm2pro-bt-app-phone-page.application`. The app never installs it — it
is for people who prefer ufw's own application system. To install it yourself
(your password, once):

```text
sudo cp mlm2pro-bt-app-phone-page.application /etc/ufw/applications.d/
sudo ufw allow app "MLM2PRO-BT-APP Phone Page"
```

ufw then manages the rule under that name, and `sudo ufw status` shows it.

An application profile cannot be limited to one network. For a
home-network-only rule without the app, use a plain rule with your home
subnet as the source — replace `192.168.1.0/24` with yours:

```text
sudo ufw allow in from 192.168.1.0/24 to any port 8099 proto tcp comment 'MLM2PRO-BT-APP phone page'
```

## Pairing a Phone or Tablet

The page pairs one device at a time with a one-time code:

1. On the **Phone & Tablet** settings page, keep it open while you pair.
   The code lasts **5 minutes** and works **once**; reopening the section makes a
   new one.
2. On the phone or tablet, either scan the QR code or open
   `http://<computer-address>:<port>` and type the code.
3. The device gets a private session cookie. Only that device is paired; the code
   itself is never sent through the URL query, it stays in the page fragment.

**Forget All Devices** (two clicks) closes every paired device at once and makes
them pair again.

### Continuing over HTTPS without pairing again

When the page runs with HTTPS available — the default *HTTPS, with HTTP as
fallback* choice — and you opened it over plain `http://`, the sensitive rows
and the update card's HTTPS-only hint carry a **Continue over HTTPS** button
(the note under the first one says your phone may ask once about the
self-signed certificate — that is the expected one-time warning below). On the
tap, and not before:

1. the page asks the computer for a **handoff code**: 256 bits of randomness
   (nothing like the pairing digits), valid for **60 seconds**, **single use**,
   bound to **this device and this network address**, at most one outstanding
   per device (a new tap retires the previous code), wrong exchanges
   rate-limited per address, and the code itself never reaches the log.
2. the phone opens `https://<the same address and port>/#handoff-…` — the code
   travels in the fragment only, never in a query string, and the secure page
   removes it from the address before anything else runs.
3. the secure page spends the code for a normal **Secure session on the same
   device record**: no second paired device appears, forgetting the device (or
   **Forget All Devices**) revokes both sessions at once, the plain-HTTP
   session keeps working, and you land on the same page — Home, Shots or
   Settings — you were on.

An expired or already-used code lands on the normal pairing screen with a plain
message: pair again as usual. The link never appears when the connection choice
is **HTTP only**, and the handoff weakens nothing — every existing HTTPS-only
refusal, the pairing rules, the Origin checks and the scheme separation all
stay as they are. *The one risk is the usual self-signed one: the phone cannot
prove the secure page is the right computer on the first connection unless you
compare the fingerprint — and a leaked code is worth little once it is 60
seconds old, spent, or spent from the wrong address.*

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

The three status bars — Simulator, launch monitor and Webcam Putting — show the same
words and the same colour as the desktop banners, live: one shared table in
`src/status.rs` turns the typed state (the driver's link, armed and
ARM-unconfirmed flag, the simulator's phase, the putting bar's own enum) into a
fixed, safe phrase and a tone, and both surfaces paint from it. A driver's own
text — which can name the unit or an address — never travels to the page; on
the desktop it stays in the banner's hover. A link that is still connecting
reads as connecting, never as lost, and an ARM the unit never confirmed reads
as *ARM NOT CONFIRMED, RESTART THE MLM2PRO*, never as working. The Dots level
colours each dot from the same tone.

Changes made on the tablet save at once, and the desktop app sees them. A setting
you are mid-way through editing on the desktop is not clobbered by a tablet
change to a different setting.

## The Remote Tab

The page has a **Remote** tab that presses your simulator's own keyboard shortcuts (mulligan, green reading, aim, hide the interface and so on). It is **off by default**. Turn it on with **Enable Remote Hotkeys** on **Settings** -> **Phone & Tablet**, or with **Enabled** in **Remote layouts...**. While it is off, the tab only says so.

- **Layout selector (top left):** by default the layout follows the simulator you are connected to; tap it to pick another built-in layout (**General golf**, **Putting**, **Minimal**) or one of your own. Buttons the connected simulator has no key for are shown greyed out.
- **Edit:** change the order and size of cards, rename layouts, pick icons and set the key a card sends. **+ Add** makes a new layout from the current one (up to 8 of your own). The page keeps a separate version for phone and tablet, upright and sideways.
- **Remote layouts...** on the desktop opens the same editor on the computer.
- Keys are only sent when the simulator runs **on this computer**. The app can bring the simulator window to the front before sending (**Bring simulator to front** in the Remote layouts editor, on by default).

The remote can only press keys from a fixed safe list and releases every key when the simulator disconnects or the app closes.

## This Device's Own Look

The Settings page carries a **This device** block, clearly apart from the
computer's theme rows: its own **Theme** and **Contrast**, saved in that
browser only — like the page's other device-local rows — so it **never writes
a PC setting**.

- **Theme** is *Same as PC* (the default), any built-in theme with its own
  dark-or-light choice, or one of the three custom slots by its name. A
  stored choice that no longer exists falls back to *Same as PC*.
- **Contrast** is *Auto* (the default), Softer, Soft, Standard, Enhanced,
  Strong or High. The note under it says: *Auto uses higher contrast if this
  device asks for it, and otherwise matches the computer. Any other level
  applies to this device only.* (Under the hood *Auto* is Enhanced when the
  device itself reports `(prefers-contrast: more)` and otherwise the
  computer's level; a picked level ignores both.)
- The colours are computed on the computer — the same Rust palette code the
  desktop paints with, every theme at every level — and travel in the read
  model; the page applies them as CSS variables, so the strict CSP stays as
  strict as it was and every name goes in through `textContent` only. An
  edit on the computer (a custom slot recoloured or renamed, a theme change)
  reaches every paired device live.
- The table rides the snapshot a device gets when it connects and only moves
  again when a palette really moves; a shot or a status patch never carries
  it. The last paint is remembered in the browser, so a reload does not
  flash the default theme before the read model arrives.
- Levels other than Standard visibly reach the page — borders, weak text,
  the state colours as text, inputs, checkboxes, disabled text and the focus
  ring — without a font size change and without a layout shift.

**This device's display** (`app.js` device-display block, `mlm2pro-device-display`):
under the device's theme and contrast, the same card carries the display the
phone or tablet chooses for itself — which Last Shot values show, in which
order and how big (Big), and which fields the shot rows show — in the same
value-list rows the computer's lists use, with a Reset for each. The choices
live in that browser alone (`localStorage`, beside the device look); the
defaults are every value in the app's order at normal size, a stored choice
is read tolerantly (unknown ids drop, missing ones append), and the Home
tiles and shot rows follow it live. The computer's own lists — the Last Shot
window's values, the two Home cards' values and size — stay in the sections
above, keep editing the computer, and say "On the computer" in their notes.
Measured data and monitor-driven state stay shared; only the display is
each device's own.

## Choosing How The Home Cards Are Shown

One button — at the end of the Home / Shots / Settings bar — cycles three
levels for the **Simulator**, **launch monitor** and **Webcam Putting** cards, and
the pick is stored in that browser alone (like the device look and the
automatic-video preference), so every device keeps its own:

- **Full** (the default): the cards as they have always been — name, pills,
  status bar and buttons.
- **Compact**: each card keeps its name, pills and status bar and hides its
  buttons; a small arrow by the name shows it is tappable, and tapping the
  name opens a popup with that section's controls.
- **Dots**: one row of three coloured circles — the colour each section's
  status bar carries — with the labels *Sim*, *Monitor* and *Webcam Putting*;
  tapping a dot opens a popup with the whole section. The status is also in
  the dot's accessible name, so colour is never the only carrier.

The popup shows one section only — its real card, moved in as it is — so it
updates live and follows the same rules as the page: the Test Shot button
stays hidden while a refusal is in force, and confirms still confirm. It
closes by tapping outside it, by its ✕, by Escape or by the browser's Back
button — Back closes the popup without ever leaving the page — and it closes
itself safely when the connection drops or the session ends. Rotating the
device keeps both the chosen level and an open popup.

## Phones and Small Screens

The page adapts to the **size and orientation** of the screen, not to the device
name — there is no phone/tablet detection:

- **Portrait phone:** a bottom tab bar (Home / Shots / Settings) sits within thumb
  reach, and the Last Shot numbers are big two-column tiles so ball speed, spin
  and launch stay on screen without scrolling.
- **Landscape phone:** the three cards share one slim row, Last Shot keeps
  whole readable tiles above the fold and the page scrolls for what is left;
  safe-area insets keep content clear of notches and home bars.
- Tap targets are at least 44 px, form controls use 16 px text so iOS does not
  zoom, and nothing needs hover. At 320 px width and with large system text the
  page never scrolls sideways.
- Videos play **inline and muted** (as phones require) and the player's own
  controls fit both orientations; rotating keeps your place in the clip. The
  player draws every control itself — no native `controls`, no full screen, no
  AirPlay: a round play/pause button, a slim scrubber with the played part
  filled and a large easy-to-drag thumb with the frame number small beside it,
  the speeds as one segmented pill, Loop as an icon toggle whose on state
  fills it, and the camera angles as a second segmented row. Every control is
  at least 44 px to touch, the icons are inline SVG in the theme's own
  colours, and every theme and contrast level — High included — paints them.
- **HEVC straight from the recording:** a device that can play HEVC
  (`canPlayType` for `hvc1`/`hev1`) asks for it with `?hevc=1`; the server
  then never re-encodes — an HEVC source is served as is when it is already
  `hvc1` mp4 with faststart, and otherwise stream-copied with `-tag:v hvc1`
  and faststart into its own cache entry. Devices without support, H.264
  sources and failed remuxes get the browser-safe H.264 copy exactly as
  before, and the response says which copy it served
  (`x-mlm2pro-codec`). A device that claimed HEVC and then fails to play it
  (error, no frame within four seconds, zero width) falls back once, on the
  H.264 copy, and remembers that in its own browser — never on the computer.
  The request only chooses between the two copies; it never names a path or
  an ffmpeg argument, and without ffmpeg nothing changes.
- **The first request answers a clip that needs no re-encode:** a clip that
  is served as is, or only remuxed, is Ready on the very first request (the
  first request waits a bounded moment for the worker; probing never queues
  behind other clips' conversions). Only a real conversion reports
  "preparing", and then the page retries quickly once (500 ms) and backs off
  to every 2 s. The clips of a pair probe and retry on their own, so one
  never holds back the other. Every video request leaves one line in the app
  log — shot, angle, codec served, as-is/remux/converted, milliseconds, and
  what the device asked for — and nothing else: no paths, addresses or
  tokens.
- Heights use dynamic viewport units (`dvh`/`svh`), so the browser's own bars
  never cover the tab bar.
- **The video window swipes down to close and taps to play/pause.** Dragging
  the picture (or the black area above or below it, or the title) downward
  makes the picture follow your finger and fade; releasing it past about
  90 px — or a quick downward flick — closes the window through the same path
  as the ✕ (the video pauses and the page's scroll is handed back). Releasing
  earlier springs the picture home. Upward or sideways drags do nothing, and a
  second finger (a pinch) cancels the gesture, so the scrubber, the speed and
  angle pills and the ✕ keep working exactly as before. A tap on the picture
  toggles play/pause — the one path the round button uses too, so a pair never
  splits and the button's icon follows — with a brief flash in the centre
  showing which way it went; a drag or swipe is never a tap. In short
  landscape the tap also brings the control bar back. It all works in
  portrait, landscape and the paired view alike, and the page behind never
  scrolls while the window is open.

## Add To Home Screen

On a tablet you can install the page like an app: in Safari (iOS) use
**Share** -> **Add to Bookmarks / Home Screen**, or on Android Chrome use
**Menu** -> **Add to Home screen**. It then opens full-screen without browser
chrome.

## Good To Know

- **HTTPS with a self-made certificate; HTTP as a fallback.** The page listens
  for both schemes on the one port (the firewall rule you already made covers
  both). The certificate is made by the app itself the first time you enable the
  page, so **your browser will warn about it once. That is expected.** It is not
  an attack; it is the app telling you it wrote its own certificate.
  - What the warning does and does not mean: the certificate protects against
    listening in — once you are on this computer, nobody else on the network can
    read your session. But the **first** connection cannot prove it is the right
    computer unless you compare the fingerprint: the Settings section has a
    **Show the fingerprint** row; compare it with the address your browser
    reports (Chrome: click *Advanced* → the certificate name is the SHA-256 of
    the certificate; Firefox: *View Certificate* → *Details* → *SHA-256
    fingerprint*). If they match, accept it for good.
  - **How to continue, per browser.** Chrome/Edge: *Advanced* → *Proceed to
    … (unsafe)*, or type `thisisunsafe` on the warning page. Firefox: *Advanced*
    → *Accept the Risk and Continue*. Safari on iPhone/iPad: *Show Details* →
    *visit this website*. Android Chrome: *Advanced* → *Proceed*. Once accepted,
    the phone trusts this certificate for this network.
  - **No root certificate is installed and none should be.** There is no own CA
    and no instructions to install a root: the app makes a leaf certificate and
    the phone trusts it per-network, like every other self-signed page.
  - **The certificate is stable while the computer keeps the addresses it was
    made with.** If the computer's IP changes (a new address the SANs miss), a
    new certificate is issued and the browser warns **once more** — that is the
    price of the self-made approach, and the fingerprint check is how you tell
    the change from a stranger. It renews itself shortly before expiry.
  - **iPhone video:** tested on an iPhone (Safari 27.3) over the self-signed
    HTTPS page: muted playsinline autoplay, seeking, a second video started by a
    tap, SSE, pairing from the URL fragment and the `__Host-` Secure HttpOnly
    SameSite=Strict cookie (which the video player also sends) all work. If
    videos do not play on your device, use HTTP: with the default "HTTPS, with
    HTTP as fallback" choice the Settings section shows a **Use HTTP instead**
    button that switches the QR and the link to the plain scheme. Existing
    plain-HTTP bookmarks keep working with the default choice; there is no
    automatic redirect and no HSTS, because a redirect would break the fallback.
- **Home network only.** The page refuses connections from outside your private
  network and never exposes serials, passwords, keys or file paths. Over plain
  HTTP it carries less still: the Wi-Fi name and password, the custom simulator
  address and the relay port only exist over HTTPS (the row shows *Open this page
  over HTTPS to change this*, with a **Continue over HTTPS** button when the
  secure half can answer), and the Wi-Fi password is write-only — it is never
  sent back. **Do not** port-forward the page or expose it to the internet.
- **Windows firewall.** The first time the page runs, Windows Firewall may ask
  whether to allow the app. Tick it for **private networks** so phones and
  tablets can reach it. If a phone (including **Android Chrome**) cannot
  connect, allow **MLM2PRO-BT-APP** through Windows Firewall (**Private
  networks**), and if it warns about the self-signed certificate choose
  **Advanced** → **Proceed**, or switch to **HTTP**.
- **Screen sleep.** A web page cannot reliably keep a tablet awake. If the device
  locks its screen, the page pauses and reconnects by itself when you wake it;
  buttons stay disabled while it is disconnected. For a long session, keep the
  tablet plugged in and raise its auto-lock timeout if you can.
- **Works offline.** The page needs the app and your home network, but not the
  internet.

> **Note:** The page is built and tested against current Safari, Chrome and
> Firefox engines, including headless-browser runs and screenshots at phone,
> tablet and desktop sizes. It has not been verified on a physical iPad or iPhone.

## What The Page Can Change

Every desktop setting and action, and whether the phone page offers it. The
page is on the home network, so a paired device must never be able to run
programs, read secrets or lock the user out: anything that could do so stays on
the computer, and where that is harmless the page shows the value as "Set on the
computer" instead of hiding it. The few values that are useful on a phone but
sensitive (the Wi-Fi name and password, the custom simulator address, the relay
port) are offered over HTTPS only; over plain HTTP their rows appear without a
value and with the reason, and a write is refused.

| Setting / action | Phone | Reason |
| --- | --- | --- |
| This device's theme and contrast | yes, device-local | the "This device" block: saved in that browser only, never writes a PC setting; the computer's own Color Theme, Dark Mode and Contrast rows stay rows of the table below |
| Color Theme, Contrast, App Zoom | yes | this device's view of the desktop's rendering; harmless, same write path. The Color Theme row also offers the three custom themes, by their own names; their colours are edited on the computer, so the row never carries them |
| Dark Mode | yes, unless a custom theme is active | as above; a custom theme is one colour set whose dark or light form follows its background colour, so the switch is not offered while one is active |
| Log Level, Clear Log File On Startup, Keep Backup | yes | debugging helpers; no secret, no program |
| Open Debug Console / Export Logs | no | opens a PC window / reads the PC's files |
| Simulator choice | yes | the list of simulators found on the computer; choosing is a reconnect, not a program launch |
| Connect Automatically, Skip Simulator Launcher | yes | behaviour switches, no secrets |
| Tournament Mode | yes | the same lock the desktop offers; refusals stay |
| Launch Simulator Automatically | yes | only toggles a setting; the program that starts is the one already set on the PC |
| Start Simulator (now) | yes | may run only the program already set on the PC, with the same refusals |
| Split Packets (GSPRO/Infinite Tees/Muni/MaxBogey/Pureplay), Wait For Club Path | yes | wire behaviour switches |
| Enable Connector Relay | no | the switch stays on the desktop |
| Connector Relay Port | HTTPS only, with confirm | the relay address a tablet dials; changing it moves the relay |
| Custom simulator address | HTTPS only | a custom address is only useful where the page is encrypted; over HTTP the row shows without a value |
| Launch Monitor choice (MLM2PRO, MLM2XPRO, Square) | yes | same pick as the desktop, with the "Switch now?" ask while connected |
| Connection mode (Bluetooth, Wi-Fi, USB) | yes | the same pick; AlgoMode only where the desktop allows it (Wi-Fi and USB) |
| Wi-Fi name | HTTPS only | the name identifies the user's network, so it stays behind the certificate |
| Wi-Fi password | HTTPS only, write-only | a secret (`enc:` on disk): it can be typed in but never comes back; the row shows "Set / not set" |
| KMS / token / coded values | no | secrets |
| Tracking Mode, club data, alignment | yes | device settings with the same refusals |
| Putting connect / disconnect / auto close | yes | device actions |
| Putting Speed Multiplier | yes, locked while Pureplay is active | the tracker uses an effective 1.0 then (the speed counts as measured); the row shows the lock's reason, writes are refused, and the saved value comes back for other simulators |
| Webcam putting camera choice | no | file/program access on the PC |
| Shot videos: auto download, replay as popup, popup view/layout/linger, wait for both | yes | view preferences, same side effects |
| Last Shot open at start, show videos, window place | no | window places are PC windows |
| Test shot | yes | hidden on the page itself while Tournament Mode (on or locked) or a Pureplay simulator refuses it — no greyed button, no note, no empty gap — and back as soon as either lets go; the server still refuses with the desktop's own words; never a simulator run beyond the set program |
| Recent shots, shot list, density and value lists | yes | read model plus the D/D2 Home lists below |
| Home: Last Shot size, Shot Data size, Status cards | yes | the D/D2 Home settings; the value lists edit the same two lists the desktop popups edit |
| Home Customize popups (value lists, density) | yes | the same typed writes as the desktop popups |
| Search Network / choose a simulator | yes | the same search and chooser |
| Session list | yes | read model |
| Shot folder, export CSV, save paths | no | file paths and programs on the PC |
| Import / Export Settings, Restore Default Settings | no | moves whole settings files around the PC |
| Update / install / exit | no | runs programs and ends the session |
| Phone & Tablet Page: enable, port, pairing code, Forget All | no | the page's own security: a paired device must not turn it off or read its codes |
| Firewall | no | PC system state |
| Open PC windows (alignment, ball position, debug) | no | PC windows |

The page never writes a free JSON pointer: every write goes through one typed
table (id, path, type, allowed values, condition, confirmation) that also
generates the read model, so a setting is either in that table or in the
explicit exclusion list above, and a test walks every setting and fails if it
is in neither.


## Updating the app from the page

The Settings page can ask the computer to update itself: **App update** shows
the version running, checks for a newer one, and — after a confirm that names
the version and says the restart discards any text being typed on the computer —
installs it while the phone watches a full-screen progress and reports whether
the computer came back on it. The page keeps running for one run after such an
update even if the saved setting is off, and a failed install never restarts
the computer into a loop. Updating from preview 8 cannot be done from the
phone; from preview 9 on it can. Full details in **Update from the Phone** in
the in-app Help.
