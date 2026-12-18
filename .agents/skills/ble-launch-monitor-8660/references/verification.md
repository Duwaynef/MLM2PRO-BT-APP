# Verification

Status of this specification. When a capture disagrees with it, the capture is right: record the raw bytes and correct the specification.

## Confirmed on an `O` unit

- 9-byte commands, spin as raw rpm, and the sign of spin axis and side spin
- Shot mask `37`, and the state in `[3]` of event `03`
- Every notification arriving twice
- Company ID `0xFFFF`
- Old club data being served after a reconnect

Most `O` club codes are confirmed as well.

## Confirmed on an `H` unit

Recorded with firmware `lm` 1.10.29 and OS version 1.1, while a phone was connected:

- GATT map, firmware JSON, connection order, command layout and sequence number
- Club codes of driver, 3 wood, 3 and 5 hybrid, 4 to 9 iron, pitching, gap and sand wedge, and putter
- Arming with measured spin (`11`), disarming, and entering and leaving alignment
- Ball events, including the direction and the unit of the position
- Full shots: mask `37`, launch direction positive to the right (hit straight, left and right), and the relation between the four spin values
- Club data of a club with a sticker: mask `0F`, four angles that fit the flight of the ball
- Alignment: event `04` with the angle, left negative and right positive
- Putts: speed, launch angle and direction, no spin and no club data
- Status, usable, OS version, battery and clock messages

## Not confirmed

| Item | How to check |
|---|---|
| Sign of the spin axis on `H` (seven shots fit "left positive", but none was a clear draw) | Hit a clear fade and a clear draw |
| Sign of club path and face angle | Swing clearly from in to out with a club sticker |
| Confirming with `85`, `[3]` = 1 | Align at 3 degrees, confirm, and see whether later shots shift |
| Software correction | Turn the unit 4 degrees, align, and hit at the stick: the direction must be near 0 |
| Edges of the hitting area (on `H`, balls well inside and well outside behaved as specified) | Move a ball outwards until it is no longer accepted |
| Impact units | Compare with impact tape |
| Axis signs of the ball position on `O` | Move a ball towards the target |
| Whether `06` is sent without being asked for | Log an idle connection |
| How often the battery is reported | Log an idle connection for 10 minutes |
| When the unit goes to sleep | Leave it connected and idle for 30 minutes |
| Meaning of the bytes listed as unknown | Compare logs of different situations |

## Tests

Set the log level to Trace. The log then has every frame in hex, marked `TX` or `RX`.

1. **Connection:** the firmware JSON is read, event `06` reports usable, and on `H` with firmware 1.8 or newer event `10` answers `92`.
2. **Ball:** put a ball down and take it away; watch events `01` and `03`.
3. **Shots:** hit a straight shot, a clear fade and a clear draw. Compare speed, angles and spin with another display. For a right-handed player a fade must end up with a positive spin axis in the simulator.
4. **Club data:** each shot is followed by event `07`.
5. **Arming again:** hit three shots in a row without touching the computer.
6. **Spin modes:** hit the same club in both modes and compare.
7. **Clubs:** repeat with a wood, a hybrid, an iron, a wedge and the putter.
8. **Reconnect:** switch the unit off and on again.

Remove serial numbers and Bluetooth addresses from logs before sharing them.
