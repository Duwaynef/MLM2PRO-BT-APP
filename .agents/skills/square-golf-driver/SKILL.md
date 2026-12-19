---
name: square-golf-driver
description: "Source layout and hardware status of the Square Golf driver (wire protocol is in ble-launch-monitor-8660). Load before reading or changing: Square Golf, Square Home, Square Omni, SGO, src/launch_monitor/sgo/, ball position window, alignment stick, club codes, spin mode."
---

# Square Golf driver (`src/launch_monitor/sgo/`)

`protocol.rs` (encode/decode), `clubs.rs` (`Model` Home/Omni, club codes), `session.rs` (conversation state machine, no I/O, simulated-clock tests), `link.rs` (connection task), `monitor.rs` (trait impl, reconnect), `shot.rs` (to OpenConnect, flips spin signs), `filter.rs`, `settings.rs`, `state.rs`, `ui.rs`, `ball_view.rs` (ball position window), `align_view.rs` (alignment stick window). Protocol, club codes and putts checked against a recording from a Home; full shots, club data and stick alignment too. Shots and stick alignment confirmed on a real Home over Bluetooth (Linux and Windows); the Omni is not tested yet, club data came back empty and is not confirmed, and spin modes and putts were not individually confirmed on hardware. Alignment is corrected in software (`shot::aim`), never stored in the unit. Write it from the protocol specification; never copy code from other connectors or vendor software.
