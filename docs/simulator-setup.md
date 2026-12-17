# Simulator Setup

MLM2PRO-BT-APP sends your shots to golf simulator software using **OpenConnect**, the shot-data "language" that GSPro made popular and that several other simulators also understand. This page explains how to connect to GSPro, Infinite Tees, Muni Golf, or a custom simulator, whether it runs on the same computer or another one.

All of these settings are in **Settings** -> **Simulator**. Checkboxes and presets save as soon as you change them; the address and port boxes have their own **Save** button.

## The Quick Way: Presets

At the top of the **Simulator** section are three **Presets** buttons. Each one fills in the usual port for that simulator:

| Preset button | Port it sets | Notes |
| --- | --- | --- |
| **GSPro** | **921** | Also sets the program path to `C:\GSProV1\Core\GSP\GSPro.exe` |
| **Infinite Tees** | **999** | |
| **Muni Golf** | **9210** | |

After clicking a preset, the settings are saved at once.

> **What is a port?** Think of the IP address as a building's street address and the port as the apartment number. The simulator "listens" at one specific port, and this app has to knock on the right door.

## Step by Step: Simulator on the Same Computer

This is the most common setup.

1. **Prepare the simulator.**
   - **GSPro:** Open GSPro. Its **OpenAPI / Connect** window (the small GSPro Connect window) must be running. That is the part that receives shots on port 921.
   - **Infinite Tees** or **Muni Golf:** Open the simulator and choose its OpenConnect / GSPro-compatible launch monitor option if it has one.
2. In MLM2PRO-BT-APP, open **Settings** -> **Simulator** and click the matching **preset**.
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

## Split Packets (GSPro)

Over Native Wi-Fi, the MLM2PRO reports the club data (angle of attack, club path) 2 to 2.5 seconds after the ball data. **OpenConnect Split Packets (GSPro)** decides what happens meanwhile:

- **On (default):** The ball data goes to GSPro right away, so the ball flies without delay. The club data follows in a second packet with the same shot number as soon as it is there.
- **Off, or any other simulator:** The shot is sent once, when the club data is there, but at most 3.5 seconds after the ball data.

The app recognizes GSPro by its port, **921**. With another port the box is grayed out. Either way, the shot list, the replay window and the CSV files show the club data.

## Club Selection Sync

When your simulator tells the app which club and which hand you are playing, the **Simulator Software** card shows them as **CLUB** and **HAND**. This matters because:

- Shots in the **Shot Data** table are labeled with the club you were using.
- Selecting the **putter** (club code **PT**) is how the app knows to send **webcam putts** instead of full swings. See [Webcam Putting](putting-setup.md).
- When the simulator says it is ready for the next shot, the app automatically **arms** the MLM2PRO.

## Testing Without Hitting a Ball

Click **Send Test Shot** on the **Simulator Software** card to send a random test shot. It is a great way to confirm the connection before you set up the mat. Hold the button for 2 seconds (or right-click it) to open **Advanced Test Shot**, where you can enter exact numbers.

### Testing Without a Simulator

**Open OpenConnect Tester** in **Settings** -> **Debug** opens a stand-in for the simulator in its own window. Click **Connect App** there, then:

- Pick a club to see how the app reacts, for example the putter to try putting.
- Every shot the app sends appears in the table. Click one to see the exact message, or open **Raw Wire Log** for all traffic.
- Choose how it answers shots (**200 OK**, **501 Error**, or not at all).

It listens on your **Simulator Port**. On Linux, ports below 1024 are reserved, so it uses **9210** instead, which the app also finds. If the real simulator is running, close it first or pick another port. Closing the window stops the tester.

## Custom OpenConnect Simulators

Any program that accepts GSPro-style OpenConnect shot data over TCP should work:

1. Find the IP address and port the program listens on (check its documentation).
2. Type them into **Simulator IP Address** and **Simulator Port**.
3. Click **Save** next to them, then **Connect**.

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
