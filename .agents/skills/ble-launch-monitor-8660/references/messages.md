# Messages

Offsets count from byte 0 of the GATT value. Numbers are little-endian. Bytes listed as unknown should be ignored on receipt and sent as zero.

## Commands (write to `86602101`)

Always 9 bytes, zero-padded:

| Offset | Content |
|---|---|
| 0 | `00` |
| 1 | Opcode |
| 2 | Sequence number: starts at 0 per connection, plus one per command, wraps at 256 |
| 3-8 | Parameters |

| Opcode | Purpose | Family | Parameters |
|---|---|---|---|
| `81` | Shot detection | both | `[3]` 0 off, 1 on, 2 alignment; `[4]` spin mode: `10` calculated, `11` measured |
| `82` | Select club | both | `[3]` club number, `[4]` club category, `[5]` hand: 0 right, 1 left |
| `83` | Request status | both | none; answered by event `03` |
| `85` | End alignment | `H` | all zero to cancel. Probably `[3]` 1 and `[4..7]` angle, i32, degrees x 100, to confirm; never recorded |
| `86` | Request usable state | both | none; answered by event `06` |
| `87` | Request club data | both | none; answered by event `07` |
| `88` | Display units | `O` | `[3]` speed: 0 m/s, 1 mph; `[4] [5]` distance: `0 0` metres, `1 1` yards, `1 2` yards with feet for putts |
| `89` | Green speed | `O` | `[3]` 0 to 5, for stimp 8 to 13 |
| `8A` | Carry adjustment | `O` | `[3]` percent + 100 |
| `92` | Request OS version | both | none; answered by event `10` |

`88`, `89` and `8A` only configure the unit itself. Telemetry keeps its units.

To set just the hand on `O`, send `82` with `[3]` = 0, `[4]` = `63`, `[5]` = hand.

Do not send `84`: its effect is unknown.

### Club codes

`n` is the number on the club.

| Club | `O`: number, category | `H`: number, category |
|---|---|---|
| Driver | `01 00` | `01 04` |
| Wood n | `n 01` | `n 05` |
| Hybrid n | `n+10 01` | `n+10 05` |
| Iron n | `n 02` | `n 06` |
| Pitching wedge | `0A 02` | `0A 06` |
| Gap wedge | `0B 02` | `0B 06` |
| Sand wedge | `0C 02` | `0C 06` |
| Lob wedge | `0D 02` | `0D 06` |
| Putter | `01 03` | `01 07` |

`n+10` is decimal: hybrid 3 is 13, or `0D`. The `H` category is the `O` category plus 4.

### Examples

| Frame | Meaning |
|---|---|
| `00 82 00 07 06 00 00 00 00` | `H`: 7 iron, right-handed |
| `00 81 01 01 11 00 00 00 00` | Arm with measured spin |
| `00 81 02 00 11 00 00 00 00` | Disarm |
| `00 83 03 00 00 00 00 00 00` | Request status |

## Notifications (`86602102`)

Byte `[0]` is the route:

| Route | Content |
|---|---|
| `11` | Event; its type is in `[1]` |
| `12` | Infrared remote: `[1..4]` key code, u32; `[5]` 0 released, 1 pressed, 2 repeat. Can be ignored |
| `71` | Clock, every 3 s: `[7..8]` seconds since power-on, big-endian. Can be ignored |
| `91` | Battery, about every 70 s: `[1]` percent, `[2]` 0 not charging, 1 discharging, 2 charging, 3 full, 5 no battery |

Accept short frames where the last byte is missing, such as a battery message without its charging state.

### Event `01`: ball

| Offset | Type | Content |
|---|---|---|
| 2 | u8 | Message counter |
| 3 | u8 | 0 not ready, above 0 ready, 100 ignore this message |
| 4 | u8 | 1 if a ball was found |
| 5, 9, 13 | i32 | Ball position X, Y, Z, millimetres x 100; zero without a ball |

`[3]` = 0 with `[4]` = 1 means that a ball was found but is not ready yet: move it, or wait until it lies still.

Position on `H`: **-X is towards the target, +Y is right**, and Z is the height relative to the sensor (about -110 for a ball on the floor). The ball has to lie in a square around X = 0, Y = 0: up to 75 mm from the middle in each direction on `H`, 125 mm on `O`. A ball is seen up to about 470 mm away. On `O` both signs are probably reversed (unconfirmed).

### Event `02`: shot

At least 17 bytes.

| Offset | Type | Content | Unit | Mask bit |
|---|---|---|---|---|
| 2 | u8 | Validity mask | | |
| 3 | i16 | Ball speed | m/s x 100 | 0 |
| 5 | i16 | Launch angle | degrees x 100 | 0 |
| 7 | i16 | Launch direction, right positive | degrees x 100 | 0 |
| 9 | i16 | Total spin | rpm | 1 |
| 11 | i16 | Spin axis, **left** positive | degrees x 100 | 2 |
| 13 | i16 | Backspin, negative for topspin | rpm | 4 |
| 15 | i16 | Side spin, **left** positive | rpm | 5 |

Bit 3 is not used, so a complete shot has mask `37`. A putt on `H` has mask `13`, with all spin values zero. `-32768` means no value. Total spin is a magnitude. Ignore the spin of putts.

Recorded from an `H`, hit straight, left and right with a driver:

| Frame | Speed | Up | Direction | Spin | Axis | Back | Side |
|---|---|---|---|---|---|---|---|
| `11 02 37 2C 07 64 08 29 00 9C 0C 59 FA 36 0C DA FC` | 18.36 | 21.48 | 0.41 | 3228 | -14.47 | 3126 | -806 |
| `11 02 37 68 05 33 07 60 FB 20 0B 21 FD 09 0B 94 FE` | 13.84 | 18.43 | -11.84 | 2848 | -7.35 | 2825 | -364 |
| `11 02 37 DB 03 86 09 4C 07 DC 05 48 FF DC 05 D0 FF` | 9.87 | 24.38 | 18.68 | 1500 | -1.84 | 1500 | -48 |

Example (made up): `11 02 37 88 13 08 07 FA 00 70 17 F4 01 59 17 0B 02` is 50.00 m/s, 18.00 degrees up, 2.50 degrees right, 6000 rpm, axis 5.00 degrees left, backspin 5977, side spin 523 left. For a simulator that is axis -5.00 and side spin -523.

Total spin, axis, backspin and side spin are related: backspin = total x cos(axis), side spin = total x sin(axis). Use this to fill in a missing value.

### Event `03`: status

| Offset | Content |
|---|---|
| 2 | Message counter |
| 3 | State: 0 none, 1 idle, 2 initializing, 3 detecting, 4 ready, 5 shot, 6 done |
| 4 | `H`: the state again |
| 5, 6, 7, 8 | `H` with recent firmware: club category, club number, hand, sensor |

### Event `04`: alignment (`H`)

| Offset | Type | Content |
|---|---|---|
| 3 | u8 | 0 unstable, 1 stable, 2 finished |
| 5 | i32 | Angle, degrees x 100, right positive |
| 9, 13, 17 | i32 | Position X, Y, Z, divided by 100; probably millimetres |

It is 21 bytes long, one more than a notification can carry with the default MTU. The last byte can therefore be missing: treat it as zero.

While the stick lies still, a message with `[3]` = 1 arrives about every 1.5 s, and its angle varies by about 0.1 degrees. None arrives while the stick moves. Recorded examples:

| Frame | Angle | Stick |
|---|---|---|
| `11 04 14 01 00 9E FF FF FF DE 03 00 00 28 B9 00 00 0E DD FF FF` | -0.98 | nearly straight |
| `11 04 18 01 00 C0 FD FF FF 20 02 00 00 7B BC 00 00 3D DD FF FF` | -5.76 | pointing left |
| `11 04 1E 01 00 AA 03 00 00 E5 03 00 00 0D BA 00 00 51 DD FF FF` | 9.38 | pointing right |

The position was about X 10, Y 475, Z -89 throughout.

Sequence:

The stick lies straight in front of the unit, 42 cm away, not where the ball goes: the hitting area is 23 cm further from the target.

1. Send `82` with `[3]` = 0, `[4]` = `08`, `[5]` = hand, then `81` with `[3]` = 2.
2. Follow the angle in the `04` events.
3. Send `85` with zeros.
4. Select the club again and arm.

Correct the shots in software: subtract the angle from launch direction, club path and face angle. Angles above about 5 degrees should be fixed by turning the unit.

Do not rely on a correction inside the unit. In the only recording of a confirmed alignment, the phone sent `85` with zeros, the cancel form. By its manual, `H` can take the direction of the stick as its target line, up to 5 degrees, until it is restarted; whether the confirm form does that is unknown, and correcting in both places would count the angle twice.

Until the unit recognizes an alignment stick it sends no `04` at all, while event `03` shows category `08`. This can take more than half a minute. Tell the user that it is still looking.

### Event `06`: usable

`[3]` is 1 once the unit can be used.

### Event `07`: club data

`[2]` is the validity mask; bit 0 belongs to the first field, bit 1 to the second, and so on. All fields are i16 divided by 100, and `-32768` means no value. Fields that were not measured can also read `-1` (raw): after a putt `H` sends mask `00` and four times `-1`.

| Offset | Content | Unit | Family |
|---|---|---|---|
| 3 | Club path | degrees | both |
| 5 | Face angle | degrees | both |
| 7 | Angle of attack | degrees | both |
| 9 | Dynamic loft | degrees | both |
| 11 | Impact, horizontal | probably mm | `O` |
| 13 | Impact, vertical | probably mm | `O` |
| 15 | Club speed | m/s | `O` |
| 17 | Smash factor | ratio | `O` |

The message has 11 bytes on `H` and 19 on `O`.

`H` measures the club only if it carries the reflective club sticker; without one the mask is `00`. Recorded with a sticker: `11 07 0F CF 04 27 FF D5 00 AC 09` is path 12.31, face -2.17, attack 2.13, loft 24.76. The answer to `87` came about 0.7 s after the shot, and a second time 0.5 s later.

### Event `10`: OS version

`[3]` major, `[4]` minor.

### Other events

Ignore unknown routes and event types.
