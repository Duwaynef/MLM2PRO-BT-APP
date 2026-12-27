# GUI acceptance checklist

The user's own rules for the desktop app and the phone/tablet page. A UI change counts as done only when every item it touches is checked in the running app (desktop: isolated kwin session; web: headless browser at phone and tablet sizes), with screenshots described against the item, and a test that **clicks** the control (no injected state). An item here never gets weakened to make a change pass.

## Every control
- Every button, menu item, tab and toggle does what it says when clicked, in every layout and every state. A control that does nothing is a failure.
- Every menu or popup can be closed (its X, Escape or a click outside, and the opener again).
- Save / Cancel buttons in every dialog and placement mode work.

## One app, not four (all layouts: Classic, Cockpit, Canvas, Range HUD)
- The main bar (top or side) of every layout shows LM, SIM and Webcam Putting as name + coloured status, the same look as Classic's main bar. Clicking one opens the same card popup as Classic, with all its commands. Nothing covers or hides the name or status.
- When a layout collapses its bar or rail, the LM and SIM status icons stay visible.
- Settings opens the Settings page (never a menu); Help is reachable from the bar. Layout options live on the Settings page, never in a separate popup settings window.
- Shot Replays, Alignment and Putting Cam open inside the main window as tabs, each with a pop-out button (the pop-out shows the same content), in every layout except Classic. Classic opens them as their own popup windows by design (src/ui/mod.rs `inline_layout`). Settings and Help look like part of the app.
- Home is customizable from the same layouts and cards as the full-size Last Shot window; one card list serves every layout.

## Window chrome
- "Hide the title bar" is honoured by the main window AND every sub-window, in every layout.
- Own window buttons follow modern Windows apps (Windows design, not Linux), with colours from theme tokens.
- Borderless popups that can be placed by hand resize from every edge, not only the corner.

## Replays
- ONE replay window: the "Alignment & Shot Replays" window (Replay tab, shot picker). The Shot Replays button and clicking a shot in Shot Data open this same window, on the selected shot. Never a second, different window.

## Last Shot window
- The chosen arrangement is drawn exactly as chosen; only Auto picks the best fit. Up to 4 cards. When space is tight, Values keeps its font size first; drawings (shapes) give up space first.
- Previous / Next to step through earlier shots.
- An area placed in the layout (e.g. the Shot Optimizer) shows; no separate enable button overrides the layout.

## Putting
- **Two separate settings.** *Enable Webcam Putting* (`putting_enabled`) is the master switch: off means nothing putting-related runs (no camera, tracker, popup, `ball_tracking.exe`, listener or READY bar; selecting the putter does nothing); on turns it all on. *Use Built-in Putting* (`use_native_putting`) only picks the engine (native Rust tracker or the old Python `ball_tracking.exe`) and never implies on or off.
- **The Home card is named "Webcam Putting"** (desktop card and status chip, phone card title and dot); the old "Putting" name is retired. The card keeps its 2x2 grid and the three cards stay the same size and in line, in every state and size.
- **Card status with the master off:** a monitor that putts from its own unit (MLM2XPRO, every Square Golf) selected shows the status **green, "Using launch monitor putting"** — the unit does the putting, so the card reads as working. The MLM2PRO never putts and keeps the plain off state. Enabling *Enable Webcam Putting* is the only override: the card then shows the normal webcam putting states. Nothing auto-detects a switch.
- The Home Webcam Putting card has no toggle or Enable button. Master off: pill "Off", no Connect/Disconnect, Auto Close greyed out, same size and grid slot. Master on + built-in: status only, no Connect/Disconnect (built-in putting has no Connect/Disconnect, master on). Master on + Python engine: Connect/Disconnect as before. The phone page card follows the same rules; its settings row "Webcam Putting" is the switch.
- With the master off, the toolbar's Putting Cam button, Settings' Open Putting and the Putting page open no window and start no camera (greyed out; hover: "Turn on Enable Webcam Putting in Settings first").
- **'Auto Close' on the Home Webcam Putting card is the same setting as 'Open and Close Putting Window With the Putter' in Settings** (`putting.OnlyLaunchWhenPutting`): one key, two labels. The popup closes on any non-putter club and whenever the guard goes off (master off, engine changed, Auto Close off, putting not wanted); it stays only while the simulator reports no club. Every open/close is logged at INFO with its reason, and a close ends the native window.
- **The Ball Position Video popup is borderless**, like the other video windows: no title bar or frame, opened through `theme::show_window`; drag the picture to move it, the x in its corner closes it, and its edges and corners resize it. It carries no configuration buttons: its place, close delay and stay-open come from Settings. It is **on by default** for new and existing installs (the settings upgrade turns it on), and closes on a shot, a disarm or a disconnect whatever the settings say.
- The putting popup (auto open/close when the club is the putter) shows only the video, borderless, at a place chosen like the shot video popup; the place is set both in the putting window and in Settings.

## Home cards (AGENTS.md GUI rules)
- Max 2 rows of controls; fixed grids Simulator 2x2, LM 2x3, Webcam Putting 2x2; the three cards always the same size and in line.
- Classic Last Shot tiles: the size (Compact / Comfortable / Spacious) sets padding, gap, tile size AND fonts together (one table, `cards::TileLook`), never only the font. The value is large and the focus, the label above it is readable from a couple of feet (the `text` token lifted to 4.5:1 on the card, never the soft `muted`), the tiles fill the row width, and the Customize popup opens under the panel and never covers the tiles.
- Shot Data: any column can be bold with its own checkbox in Customize (default Ball Speed, Carry, Total).
- Classic Last Shot: no collapse chevron; the "Last Shot" title is shown in every level and toggles it.

## Remote hotkeys
- One set of layouts for every simulator; only the keys change with the simulator.
- On the phone, enabling remote keys on the PC shows the remote page with its buttons; its Layout button works; its menu closes.

## Phone / tablet page
- Test portrait and landscape on phone and tablet sizes; every Settings button works in both.
- The top-left back button goes up one menu level, never back through browser history.
- Content uses the full width (e.g. Recent Shots), no large empty side areas.
- A font size option per device.

## First-Time Setup
- On first launch (or whenever `ApplicationSettings.FirstRunSetupDone` is missing or `false`), the "First-Time Setup" opens as a modal dialog inside the main window (not an OS window), centered over a dimmed backdrop, pre-filled from current settings. Clicks on the Home page behind it do nothing until Save or ×. It fits the main window at its minimum size, with Save always visible.
- Brand offers Rapsodo and Square Golf; Model defaults to Auto (Rapsodo: Auto / MLM2PRO / MLM2XPRO; Square Golf: Automatic / Home / Omni).
- Connection type is shown only for Rapsodo (with its one-line hint underneath) and hidden for Square Golf. In Rapsodo Auto mode, Save writes the chosen transport to both `Monitors.Mlm2Pro.ConnectionMode` and `Monitors.Mlm2xPro.ConnectionMode`.
- Clicking Save persists the selections and `FirstRunSetupDone = true` with no "Switch now?" prompt and closes the dialog. Closing with the dialog's × button (or Escape) persists only `FirstRunSetupDone = true` and leaves all other settings untouched.

## Settings page
- No setting is ever removed by a redesign; redesigns are mockups first, agreed before code.
