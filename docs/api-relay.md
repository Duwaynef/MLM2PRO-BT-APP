# Connector Relay (API Relay)

The **Connector Relay** lets a **second connector app** reach your golf simulator **through** MLM2PRO-BT-APP, at the same time as your MLM2PRO.

## What It Is, in Plain English

Most simulators, such as GSPro, only accept **one** connector at a time. Normally that is MLM2PRO-BT-APP. But maybe you also want to use:

- a connector for **another launch monitor** (for example a putting-only device or a different launch monitor in the same bay),
- a **custom tool or script** that sends test shots,
- or an app that wants to **see** what your simulator is saying (current club, player info).

With the relay turned on, MLM2PRO-BT-APP pretends to be a simulator on a port of its own (default **951**). Your other app connects there instead of to the simulator. Anything it sends is passed straight on to your real simulator, and anything the simulator sends back is shared with it too. Everyone shares the one simulator connection. One exception: while a **Pureplay** simulator is connected, shots from relay clients are never sent, and nothing from a Pureplay session is shared with relay clients — see [Tournament Play and Fair Play](fair-play.md).

```text
MLM2PRO  --->  MLM2PRO-BT-APP  --->  Simulator (GSPro :921, Infinite Tees :999, ...)
                    ^
                    |  Connector Relay (:951)
Other connector ----+
```

## How to Turn It On

1. Open **Settings** -> **Simulator**.
2. (Optional) Choose a **Connector Relay Port**. The default is **951**.
3. Tick **Enable Connector Relay**. It starts **immediately**.
4. Look just below the checkbox:
   - **Relay running on port 951** (green): it is working.
   - **Relay not running: ...** (red): it could not open the port. The message says why.
5. If you changed the port, click **Save** next to **Connector Relay Port** so it is remembered next time.

Make sure MLM2PRO-BT-APP itself is connected to your simulator (the **Simulator Software** card on the **Home** page says **CONNECTED**). The relay forwards through that connection.

## Connecting Your Other App

1. Open the other connector app.
2. Where it asks for the **simulator IP address**, enter:
   - **127.0.0.1** if it runs on the same computer as MLM2PRO-BT-APP, or
   - the **IP address of the computer running MLM2PRO-BT-APP** if it runs on another computer (see [Simulator Setup](simulator-setup.md) for how to find an IP address).
3. Where it asks for the **simulator port**, enter **951** (or the port you chose).
4. Click **Connect** in that app.

Up to 16 apps can connect to the relay at once. When an app connects, it is sent the most recent message so it can catch up.

> **Tip:** Some connectors expect the simulator's own connect window (for example the GSPro Connect / OpenAPI window) to be open. Keep it open while you play.

## Choosing a Port

- **Windows and macOS:** Port **951** normally works.
- **Linux:** Ports below **1024** usually need special permission, so the relay may show **"no permission to open port 951"**. Pick a higher port such as **9510** instead, save, and use the same number in your other app.
- **"Already in use by another program":** Something else is using that port. Pick a different one.
- **From another computer:** Allow the port (TCP) through the firewall on the computer running MLM2PRO-BT-APP.

## Turning It Off

Untick **Enable Connector Relay**. It stops right away and disconnects any connected apps.
