# GUI acceptance checklist

The user's own rules for the desktop app and the phone/tablet page. A UI change counts as done only when every item it touches is checked in the running app (desktop: isolated kwin session; web: headless browser at phone and tablet sizes), with screenshots described against the item, and a test that **clicks** the control (no injected state). An item here never gets weakened to make a change pass.

## Every control
- Every button, menu item, tab and toggle does what it says when clicked, in every layout and every state. A control that does nothing is a failure.
- Every menu or popup can be closed (its X, Escape or a click outside, and the opener again).
- Save / Cancel buttons in every dialog and placement mode work.

## One app, not four (all layouts: Classic, Cockpit, Canvas, Range HUD)
- The main bar (top or side) of every layout shows LM, SIM and Putting as name + coloured status, the same look as Classic's main bar. Clicking one opens the same card popup as Classic, with all its commands. Nothing covers or hides the name or status.
- When a layout collapses its bar or rail, the LM and SIM status icons stay visible.
- Settings opens the Settings page (never a menu); Help is reachable from the bar. Layout options live on the Settings page, never in a separate popup settings window.
- Shot Replays, Alignment and Putting Cam open inside the main window as tabs, each with a pop-out button (the pop-out shows the same content). Settings and Help look like part of the app.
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
- Built-in putting has no Connect/Disconnect.
- The putting popup (auto open/close when the club is the putter) shows only the video, borderless, at a place chosen like the shot video popup; the place is set both in the putting window and in Settings.

## Home cards (AGENTS.md GUI rules)
- Max 2 rows of controls; fixed grids Simulator 2x2, LM 2x3, Putting 2x2; the three cards always the same size and in line.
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

## Settings page
- No setting is ever removed by a redesign; redesigns are mockups first, agreed before code.
