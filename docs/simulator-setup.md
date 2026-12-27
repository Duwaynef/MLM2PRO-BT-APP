# Simulator Setup

MLM2PRO-BT-APP sends your shots to golf simulator software using **OpenConnect**, the shot-data "language" that GSPro made popular and that several other simulators also understand. This page explains how to connect to GSPro, Infinite Tees, Muni Golf, MaxBogey or a custom simulator, whether it runs on the same computer or another one.

All of these settings are in **Settings** -> **Simulator**. Checkboxes and the simulator menu save as soon as you change them; the address and port boxes have their own **Save** button.

## The Quick Way: the Simulator menu

The **Simulator** menu picks the simulator. Every choice remembers its own
program path and port: the first time you pick a choice it takes the usual
values for that simulator (GSPro's program path is
`C:\GSProV1\Core\GSP\GSPro.exe`; the others start with an empty program
path — the app never invents one), and switching away and back restores what
you had set under that choice. **Auto** and **Custom** have no values of
their own and keep whatever is in force:

| Choice | Usual port | Notes |
| --- | --- | --- |
| **GSPro** | **921** | Its program path starts at `C:\GSProV1\Core\GSP\GSPro.exe` |
| **Infinite Tees** | **999** | |
| **Muni Golf** | **9210** | |
| **MaxBogey** | **921** | MaxBogey Sim (Windows, maxbogey.com). 921 is the usual port, inferred from its guide and **not confirmed** with the product; the port box changes it. Only one program can use a port at a time — close GSPro |
| **Pureplay** | **9760** | Pureplay Connect's own protocol; the Pureplay rules below apply |
| **Pureplay (OpenConnect)** | **921** | GSPro-style OpenConnect JSON, like the Custom choice; the Pureplay rules below apply |
| **Auto** | — | Looks at every known port; no address of its own |

The choice saves at once, with the path and port it brings.

The same choice is on the Home screen, in the **Simulator** card: a dropdown
under the status banner, with the choices in the same order. Picking there
saves at once and both stay in sync. While the link is busy — looking,
choosing, connecting or connected — the dropdown waits and its hover says
what to do first; the Settings menu above stays available in every phase.

> **What is a port?** Think of the IP address as a building's street address and the port as the apartment number. The simulator "listens" at one specific port, and this app has to knock on the right door.

## Step by Step: Simulator on the Same Computer

This is the most common setup.

1. **Prepare the simulator.**
   - **GSPro:** Open GSPro. Its **OpenAPI / Connect** window (the small GSPro Connect window) must be running. That is the part that receives shots on port 921.
   - **Infinite Tees** or **Muni Golf:** Open the simulator and choose its OpenConnect / GSPro-compatible launch monitor option if it has one.
   - **MaxBogey:** Open MaxBogey Sim, connect your launch monitor, and choose the **GSPro Connect** type of monitor. Its guide says other monitors connect through GSPro Connect, so the app speaks OpenConnect JSON to it; port 921 is the usual one and is not yet confirmed with MaxBogey. Only one program can use a port at a time: close GSPro while MaxBogey runs.
2. In MLM2PRO-BT-APP, open **Settings** -> **Simulator** and pick the matching name in the **Simulator** menu.
3. Leave **Simulator IP Address** set to **127.0.0.1**. That special address means "this same computer".
4. If you typed an address or port, click **Save** next to them.
5. Go to the **Home** page and click **Connect** on the **Simulator Software** card.

The card's status changes to **CONNECTED**. After each shot it briefly shows **CONNECTED, SHOT SENT!**

## Step by Step: Simulator on Another Computer

You can run this app on one computer (near the launch monitor) and the simulator on another one, as long as both are on the **same network**.

**Find the simulator PC's IP address**

- **Windows:** On the simulator PC, open **Terminal** or **Command Prompt**, type `ipconfig`, and press **Enter**. Look for **IPv4 Address** under your active Wi-Fi or Ethernet adapter, for example `192.168.1.50`.
- **macOS:** **System Settings** -> **Wi-Fi** (or **Network**) -> **Details...** next to the connected network. The IP address is listed there.
- **Linux:** Run `ip -4 addr` and look for the `inet` address on your network adapter.

**Enter it in this app**

1. In **Settings** -> **Simulator**, type that address into **Simulator IP Address** (for example `192.168.1.50`).
2. Check that **Simulator Port** matches your simulator (921 for GSPro, 999 for Infinite Tees, 9210 for Muni Golf).
3. Click **Save** next to them, then **Connect** on the **Home** page.

**Allow it through the firewall**

The simulator PC has to accept incoming connections on its port. If Windows asks **"Allow access?"** when the simulator starts, click **Allow** for **Private networks**. If you missed that popup, add an inbound rule for the port (for example TCP 921) in **Windows Defender Firewall** -> **Advanced settings**.

> **Tip:** Give the simulator PC a fixed ("reserved") IP address in your router settings so the address you typed never changes.

## Search Network

If you do not know the simulator's address, you can look for it instead of typing it in:

1. In **Settings** -> **Simulator**, click **Search Network** (the same button is in the **Choose a Simulator** window).
2. The app walks the private networks of the computer's own adapters — at most each adapter's own /24 — and connects to the known simulator ports only (921, 999, 9210, 9760). Nothing is ever sent to a port; a host that takes the connection answers.
3. Hosts that answer appear as rows like `DESKTOP-PC (192.168.1.50) — Simulator on port 921` while the progress bar fills. **Cancel** stops the search.
4. Click a row to connect: the address and port are stored as the **Simulator IP Address** and **Simulator Port**, the **Simulator** choice moves to that port's simulator (GSPro on 921, Pureplay Connect on 9760, Infinite Tees on 999, Muni Golf on 9210, Custom when the port names none), so the pick is stored like typing it in — and the connection the search made runs the session.

The search runs only when you click it — never on its own. GSPro accepts exactly one connection: if a searched connection does not stay up, restart GSPro and connect again. On macOS the first search may ask for local-network permission; the app needs it to scan.

## Connecting Automatically

- When MLM2PRO-BT-APP starts, it **tries to connect to the simulator once by itself**, or for up to 60 seconds if it also launches the simulator (see below). If the simulator was not running yet, the status shows **CONNECTION FAILED, IS THE SIMULATOR RUNNING?** or **NOT CONNECTED**. Just click **Connect** on the **Simulator Software** card once your simulator is up.
- If nothing answers on your **Simulator Port**, the app also tries the other usual ports (**921**, **999** and **9210**) and tells you if it finds the simulator there. It does not do this if you entered a different port of your own.
- If sending a shot fails, the app automatically tries to reconnect and send again.

**Launch the simulator for you**

1. Set **Simulator Program Path** to your simulator's program. Click **Browse...** to pick it.
2. Tick **Launch Simulator Automatically** to start it whenever MLM2PRO-BT-APP opens.
3. Or click **Start Simulator** on the **Home** page whenever you want.

Either way, the app then waits up to 60 seconds for the simulator to get ready and connects by itself. Meanwhile the status shows **LOOKING FOR SIMULATOR...** with the seconds left; click **Disconnect** to stop looking. If it ends with **NOT CONNECTED, SIMULATOR NOT FOUND**, check the port, or click **Connect** once the simulator has finished loading.

For GSPro, pointing the path straight at **GSPro.exe** (instead of the GSPro launcher) opens the game directly. The **Skip Simulator Launcher** setting is saved with your other settings as a preference.

## Split Packets

Over Native Wi-Fi, the MLM2PRO reports the club data (angle of attack, club path) 2 to 2.5 seconds after the ball data. The **Split Packets** settings decide what happens meanwhile:

- **Split Packets (on by default):** the ball data goes to the simulator right away, so the ball flies without delay. The club data follows in a second packet with the same shot number as soon as it is there. This switch covers GSPro, Pureplay Connect, Custom/Generic and the built-in tester.
- **Off:** no second packet goes out. Whether the shot itself waits for the club data is the **Wait for Club Path** switch's call (below): off, the shot goes to the simulator immediately and club data that arrives later updates the app's record only.
- **Infinite Tees, Muni Golf, MaxBogey and Pureplay (OpenConnect)** have their own switches, stored together and all off by default: their docs never mention a club-only second packet, so splitting for them is untested. With **Auto** or **Custom**, the app does not know yet which simulator it will find, so the group shows one row per simulator; a chosen simulator shows one row for its own value. Pureplay Connect has no row of its own — its protocol always takes both packets.

Splitting is confirmed on GSPro and Pureplay Connect. A simulator that ignores the second packet loses the club data — if club data goes missing for your simulator, turn its switch off. The shot list, the replay window and the CSV files show the club data either way. While **Pretend to be SquareGolf** is on, the split rows are greyed out: SGO-format packets always claim to contain both.

**Wait for Club Path** (off by default) decides what happens for a simulator that does not split: off, the shot goes to the simulator immediately and club path and attack angle that arrive later update the app's record only; on, the shot waits up to 3.5 seconds for them. The row is greyed out when the chosen simulator definitely splits — split packets send the club data separately anyway.

## Club Selection Sync

When your simulator tells the app which club and which hand you are playing, the **Simulator Software** card shows them as **CLUB** and **HAND**. This matters because:

- Shots in the **Shot Data** table are labeled with the club you were using.
- Selecting the **putter** (club code **PT**) is how the app knows to send **webcam putts** instead of full swings. See [Webcam Putting](putting-setup.md).
- When the simulator says it is ready for the next shot, the app automatically **arms** the MLM2PRO.

## Testing Without Hitting a Ball

Click **Send Test Shot** on the **Simulator Software** card to send a random test shot. It is a great way to confirm the connection before you set up the mat. Hold the button for 5 seconds to open **Advanced Test Shot**, where you can enter exact numbers; a normal click sends the shot, and letting go before the five seconds sends it as a click does.

### Testing Without a Simulator

**Open OpenConnect Tester** in **Settings** -> **Diagnostics** (**Tools** card) opens a stand-in for the simulator in its own window. Click **Connect App** there, then:

- Pick a club to see how the app reacts, for example the putter to try putting.
- Every shot the app sends appears in the table. Click one to see the exact message, or open **Raw Wire Log** for all traffic.
- Choose how it answers shots (**200 OK**, **501 Error**, or not at all).

It listens on your **Simulator Port**. On Linux, ports below 1024 are reserved, so it uses **9210** instead, which the app also finds. If the real simulator is running, close it first or pick another port. Closing the window stops the tester.

## Custom OpenConnect Simulators

Any program that accepts GSPro-style OpenConnect shot data over TCP should work:

1. Find the IP address and port the program listens on (check its documentation).
2. Type them into **Simulator IP Address** and **Simulator Port**.
3. Click **Save** next to them, then **Connect**.

## Pureplay

The **Pureplay** choice connects with Pureplay Connect's own protocol on port 9760; **Pureplay (OpenConnect)** speaks GSPro-style OpenConnect JSON on port 921, like the Custom choice. As far as this app's rules go, both are the same simulator.

**Setting up**

1. Open **Settings** -> **Simulator** and pick **Pureplay** (recommended: Pureplay's own documented protocol, port 9760) or **Pureplay (OpenConnect)** (port 921). The choice saves at once and fills in the usual port.
2. Click **Connect** on the **Home** page. The app finds the Pureplay program on this computer by its name.
3. For Pureplay on another computer, type that computer's address into **Simulator IP Address** (the "Simulator on Another Computer" section above) and keep the Pureplay choice: a program on another computer cannot be named, and the choice is what applies the Pureplay rules from the first shot.

**Recorded rounds**

When Pureplay starts a recorded round (its strict-mode message), the app holds Tournament Mode on for the round: measured values only. Estimates are left out, and a shot without a measured ball speed and launch direction is not sent at all. The round ends with the link.

**The steps the app takes for Pureplay**

- Estimates and calculated values are marked as estimates on Pureplay's own protocol; in a recorded round they are left out instead.
- Over **Pureplay (OpenConnect)** every value that is not measured is left out of the shot's JSON, because OpenConnect cannot mark a value as estimated — a shot without a measured ball speed or launch direction is not sent at all.
- Test shots, shots from relay clients and external putting (cam-putting-py) are never sent — Tournament Mode or not. The built-in putting camera stays available: its speed and direction follow the provenance rules.
- No Pureplay session data is passed on to other programs: relay clients hear nothing from the session.
- When the host announces a markerless ball, every spin value of that link's shots is sent as an estimate.
- Other simulators receive all values.

For the full rules — what each launch monitor measures, and what each simulator receives — see [Tournament Play and Fair Play](fair-play.md).

**How the app recognises Pureplay**

The app recognises Pureplay by itself: a Pureplay program running on this computer is found by its name, and a simulator that names itself in its own messages (for example "Pureplay ready") turns the Pureplay rules on for the rest of that session however it was reached.

Works with Pureplay. Shots sent through this app can't be used in Pureplay competitions or tournaments unless Pureplay confirms that in writing. Support for this connection comes from this app's project, not from Pureplay. Pureplay can withdraw its OK for this connection at any time; if it does, a later version removes Pureplay support.

## Simulator program path

Settings -> Simulator's **Launching** card holds the program that **Start Simulator**
launches (the **Simulator Program Path** row). Four things about it:

- **Each simulator remembers its own program path.** Pick the simulator first, then
  **Browse**: the path you pick is stored for the choice in force, and switching the
  choice shows that choice's saved path. Browsing under Auto or Custom keeps no memory
  of its own, so pick the simulator before browsing.
- Pick the simulator's real `.exe` file, not a shortcut: a Steam or Windows shortcut
  (`.lnk`, `.url`) cannot be started directly, and the app refuses it with a message
  saying so.
- A simulator that needs administrator rights cannot be started by the app: start it
  yourself (or run this app as administrator) and press **Connect**.
- When **Start Simulator** cannot launch the program, the reason appears as a message
  on the Home page (`<simulator>` is the choice in force, e.g. GSPro):
  - "The <simulator> application path is empty — pick the program file in Settings >
    Simulator." No path is stored for the choice in force; browse one.
  - "The <simulator> application does not exist — the path in Settings > Simulator
    points nowhere." The stored path no longer exists on this computer.
  - "Pick the simulator's .exe file, not a shortcut (Steam shortcuts can't be started
    directly)" The stored path is a `.lnk` or `.url` shortcut; browse the real `.exe`.
  - "This simulator needs administrator rights — start it yourself or run this app as
    administrator." Windows refused to start the program without elevation.
  - "Error starting the <simulator>: …" Windows refused for another reason; the message
    carries its text.

## Simulator Software Card Status Messages

| Status | Meaning |
| --- | --- |
| **CONNECTED** | Connected and ready. |
| **CONNECTED, SHOT SENT!** | The last shot reached the simulator. |
| **CONNECTED, SHOT NOT READ, HIT AGAIN** | The simulator rejected the shot data (usually a misread). Just hit again. |
| **NOT CONNECTED** / **DISCONNECTED** | Not connected. Click **Connect**. |
| **CONNECTION FAILED, IS THE SIMULATOR RUNNING?** | Could not reach the simulator. Check it is running, then the IP address, port, and firewall. |
| **DISCONNECTED, FAILED TO SEND SHOT** | The connection dropped while sending. Click **Connect**. |

Want to use another connector app at the same time? See [Connector Relay](api-relay.md). Problems? See [Troubleshooting](troubleshooting.md).
