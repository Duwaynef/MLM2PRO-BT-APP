---
name: ble-launch-monitor-8660
description: >-
  BLE message specification for golf launch monitors that expose GATT service
  86601001-6b7e-439a-bdd1-489a3213e9bb (H and O families): discovery, connection order, 9-byte commands
  (0x81 arm, 0x82 club, 0x83 status, 0x86 usable, 0x87 club data, 0x92 OS version), notifications on
  86602102 (routes 0x11, 0x12, 0x91), shot and club data decoding, spin modes, signs, units, club codes,
  timing and alignment. Use it when changing or debugging the driver for these units.
---

# BLE Launch Monitor Protocol (service `86601001`)

An unofficial interoperability specification: what goes over the air, and how a host should behave. The transport is Bluetooth Low Energy GATT only, in plaintext, without pairing or login.

| File | Contents |
|---|---|
| this file | Discovery, GATT map, connection order, arming, timing, pitfalls |
| [references/messages.md](./references/messages.md) | Byte layout of every command and notification, club codes, examples |
| [references/verification.md](./references/verification.md) | What is confirmed, what is not, and how to test it |

**Conventions.** All offsets count from byte 0 of the GATT value, for commands and notifications alike. Multi-byte numbers are little-endian. `[n]` is the byte at offset `n`.

**Families.** The protocol has two variants. They are called `H` and `O` here and are the two values of the driver's `Model` enum: `H` is `Model::default()`. To find the driver, search `src/` for `8660_1001`.

## GATT map

Every UUID ends in `-6b7e-439a-bdd1-489a3213e9bb`.

| UUID | Use |
|---|---|
| `86601001` | Primary service |
| `86602001` | Serial number: read, text |
| `86602003` | Firmware versions: read, JSON text |
| `86602101` | Commands: write. `H` offers only writes **with** response; go by the characteristic's properties |
| `86602102` | All notifications |

Enable notifications on `86602102` only. Commands and shots need nothing else.

**Firmware JSON:** an object of strings, for example `{"launcher":"1.0.0","mmi":"1.2.0","lm":"1.10.29"}`. `lm` is the launch monitor firmware; `mmi` is a second component. Use the part before the first space and compare `major.minor.patch` numerically. Trim whitespace and NUL bytes first.

## Discovery

- Match the service UUID, or the advertised name prefixes in the driver's `filter.rs`. Do not rely on the service UUID being advertised.
- Manufacturer data with company ID `0xFFFF` that contains ASCII `0300A` (`30 33 30 30 41`) means family `O`. Anything else is `H`. `0xFFFF` is a shared test ID, so it identifies nothing by itself.
- The unit accepts one connection at a time. While something else is connected, it cannot be used.
- On Linux (BlueZ) the device has to be *trusted*, not paired. `Connect()` may never return although the link is up, so check the connection state as well.

## Connection order

1. Connect and discover services.
2. Open the notification stream, then enable notifications on `86602102`.
3. Read `86602003` for the firmware version.
4. Send `0x86` every 3 s until the unit reports that it is usable.
5. `H` with firmware 1.8 or newer: send `0x92` every 1 s until the OS version arrives. Give up after some attempts.
6. Select the club (`0x82`), then arm (`0x81`). Status messages show the new club only after the unit was armed.
7. Send `0x83` every 4 s. This is the only steady traffic, so it doubles as the link check.

To disconnect, disarm and close the GATT connection. There is no goodbye message.

## Arming and shots

- A shot (event `0x02`) is followed by a `0x87` request for its club data (event `0x07`). If nothing arrives, ask again, and send the shot without club data after a short wait.
- `H`: the unit goes idle after a shot. Arm it again once the club data is in, and after every club change. `O` stays armed.
- If an armed unit answers two status polls in a row with state 0 or 1, arm it again.
- While armed, the unit reports the ball about every 2 s and on changes (event `0x01`), with its position. Use it to tell the player where to move the ball.
- After a reconnect the unit can serve the club data of an old shot. Ignore club data that no shot is waiting for.

## Spin modes

Byte `[4]` of the arm command selects `0x11` measured or `0x10` calculated spin. The same shot fields carry the result either way.

| Family | Measured spin |
|---|---|
| `H` | OS version 1.1 or newer; otherwise send `0x10` |
| `O` | Accepts both |

## Version differences (`H` only)

| Version | Effect |
|---|---|
| `lm` older than 1.6.18 | No validity masks: treat every field as valid |
| `lm` older than 1.8.0 | Does not answer `0x92`; calculated spin only |
| OS 1.1 or newer | Can measure spin |

## Timing

| What | Value |
|---|---|
| Between two commands | at least 250 ms; faster ones can be lost |
| Status poll | 4 s |
| Usable poll | 3 s, until usable |
| OS version poll | 1 s, until answered |

## Pitfalls

1. **Messages are repeated.** `H` sends every shot and its club data three times, about 240 ms apart, and other messages can fall in between. Treat equal shot bytes within 3 s as one shot. `O` sends every notification twice. Other messages carry a counter in `[2]`.
2. **Spin is raw rpm.** Speeds and angles are divided by 100; total spin, backspin and side spin are not.
3. **Left and right are mixed.** Launch direction is positive to the right, but spin axis and side spin are positive to the left. Simulators expect positive to the right for all of them, so negate the two spin values.
4. **Missing is not zero.** `-32768`, or a cleared mask bit, means not measured.
5. **`H` never sends club speed, smash factor or impact position.** Report them as absent; do not estimate them.
6. **There is no putt flag.** A putt is a shot hit with the putter selected.
7. A command is only known to have worked by its effect, such as the state in event `0x03`.
8. Copy each frame when it is queued, so that a later command cannot change it.
9. An empty notification value means that the unit is hanging up.
10. `O` uses other club codes than `H`.
