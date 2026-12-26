# Status API stream: the new typed events (summary)

**What changed.** `GET /api/v1/stream` now sends every change the moment it
happens (about 2 ms after, no timer wait), and each kind of change arrives as
its own typed event: the battery moves, you get a `battery` event; the unit is
armed, you get an `arm` event. The old `status` event (the whole document) and
the old `shot` event are **unchanged** and still sent, so existing clients keep
working. Nothing is sent when a value did not change.

## The envelope (every typed event)

Same top-level keys, same order, in every typed event. Only the section named
by `event` holds data; every other section is `null`. Inside a section every
key is always present; a value that does not apply is empty (`""`, `0`, `false`),
never left out. Keys inside a section are in alphabetical order.

`seq` (counts typed events on this stream: 1, 2, 3 ...), `time` (UTC, RFC3339,
milliseconds), `event` (same text as the SSE `event:` line), then the sections
`shot`, `ready`, `arm`, `ball`, `battery`, `launchMonitor`, `simulator`,
`link`, `putting`, `settings`, `resync`.

## The events

The shot event is named `shot_event` (the old `shot` event keeps its old,
unwrapped payload).

### `shot_event` - a new shot was recorded
```json
{"seq":100,"time":"2025-12-25T18:30:12.345Z","event":"shot_event","shot":{"backSpin":2640.0,"ballSpeed":163.2,"carry":null,"club":"Driver","clubSpeed":110.5,"hla":1.2,"launchAngle":13.5,"number":14,"sideSpin":208.0,"spinAxis":-4.5,"time":"2025-12-25T18:30:12+00:00","total":null,"totalSpin":2650.0,"units":{"angle":"deg","distance":"yd","speed":"mph","spin":"rpm"}},"ready":null,"arm":null,"ball":null,"battery":null,"launchMonitor":null,"simulator":null,"link":null,"putting":null,"settings":null,"resync":null}
```

`shot` has the same fields as the old `shot` event (a value the unit did not
measure is `null`, never 0; units are mph, yd, deg, rpm).

### `ready` - the launch monitor's overall state changed
```json
{"seq":101,"time":"2025-12-25T18:30:12.345Z","event":"ready","shot":null,"ready":{"ready":true,"state":"ready"},"arm":null,"ball":null,"battery":null,"launchMonitor":null,"simulator":null,"link":null,"putting":null,"settings":null,"resync":null}
```

| field | type | meaning | empty |
|---|---|---|---|
| state | string | `disconnected`, `connecting`, `setting_up`, `disarmed`, `waiting_for_ball`, `ball_found`, `ready`, `processing_shot` | - |
| ready | bool | state is `ready` | `false` |

### `arm` - armed or disarmed
```json
{"seq":102,"time":"2025-12-25T18:30:12.345Z","event":"arm","shot":null,"ready":null,"arm":{"armed":true},"ball":null,"battery":null,"launchMonitor":null,"simulator":null,"link":null,"putting":null,"settings":null,"resync":null}
```

| field | type | meaning | empty |
|---|---|---|---|
| armed | bool | the unit is armed | `false` |

### `ball` - the ball state changed
```json
{"seq":103,"time":"2025-12-25T18:30:12.345Z","event":"ball","shot":null,"ready":null,"arm":null,"ball":{"ball":"ready","processing":false},"battery":null,"launchMonitor":null,"simulator":null,"link":null,"putting":null,"settings":null,"resync":null}
```

| field | type | meaning | empty |
|---|---|---|---|
| ball | string | `unknown`, `not_found`, `out_of_area`, `ready` | `unknown` |
| processing | bool | a shot is being processed | `false` |

### `battery` - the unit's battery changed
```json
{"seq":104,"time":"2025-12-25T18:30:12.345Z","event":"battery","shot":null,"ready":null,"arm":null,"ball":null,"battery":{"known":true,"percent":81},"launchMonitor":null,"simulator":null,"link":null,"putting":null,"settings":null,"resync":null}
```

| field | type | meaning | empty |
|---|---|---|---|
| known | bool | the unit reported a battery level | `false` |
| percent | int | 0-100 | `0` |

### `launch_monitor` - connection, charging or signal changed
```json
{"seq":105,"time":"2025-12-25T18:30:12.345Z","event":"launch_monitor","shot":null,"ready":null,"arm":null,"ball":null,"battery":null,"launchMonitor":{"charging":"not charging","connection":"ble","kind":"MLM2XPRO","link":"connected","rssi":-58,"rssiKnown":true},"simulator":null,"link":null,"putting":null,"settings":null,"resync":null}
```

| field | type | meaning | empty |
|---|---|---|---|
| kind | string | `MLM2PRO`, `MLM2XPRO`, `SquareGolf` | `""` |
| connection | string | `ble`, `wifi`, `usb` while connected | `""` |
| link | string | `disconnected`, `connecting`, `connected` | `disconnected` |
| charging | string | `unknown`, `not charging`, `charging`, `fully charged` | `unknown` |
| rssiKnown | bool | a signal value is known | `false` |
| rssi | int | signal strength (dBm) | `0` |

### `simulator` - the simulator connection changed
```json
{"seq":106,"time":"2025-12-25T18:30:12.345Z","event":"simulator","shot":null,"ready":null,"arm":null,"ball":null,"battery":null,"launchMonitor":null,"simulator":{"name":"GSPro","state":"connected"},"link":null,"putting":null,"settings":null,"resync":null}
```

| field | type | meaning | empty |
|---|---|---|---|
| state | string | `disconnected`, `connecting`, `connected` | - |
| name | string | `GSPro` when connected to it | `""` |

### `link` - the unstable-connection warning appeared or went
```json
{"seq":107,"time":"2025-12-25T18:30:12.345Z","event":"link","shot":null,"ready":null,"arm":null,"ball":null,"battery":null,"launchMonitor":null,"simulator":null,"link":{"mode":"usb","warning":true},"putting":null,"settings":null,"resync":null}
```

| field | type | meaning | empty |
|---|---|---|---|
| warning | bool | the app shows a link warning | `false` |
| mode | string | `usb` or `wifi` while warning | `""` |

### `putting` - putting changed
```json
{"seq":108,"time":"2025-12-25T18:30:12.345Z","event":"putting","shot":null,"ready":null,"arm":null,"ball":null,"battery":null,"launchMonitor":null,"simulator":null,"link":null,"putting":{"connected":false,"enabled":true},"settings":null,"resync":null}
```

| field | type | meaning | empty |
|---|---|---|---|
| enabled | bool | webcam putting is switched on | `false` |
| connected | bool | a putting program or camera is there | `false` |

### `settings` - a setting changed (no values, ever)
```json
{"seq":109,"time":"2025-12-25T18:30:12.345Z","event":"settings","shot":null,"ready":null,"arm":null,"ball":null,"battery":null,"launchMonitor":null,"simulator":null,"link":null,"putting":null,"settings":{"revision":1},"resync":null}
```

| field | type | meaning | empty |
|---|---|---|---|
| revision | int | counts settings changes since the app started | `0` |

### `resync` - this stream fell behind
```json
{"seq":120,"time":"2025-12-25T18:30:12.345Z","event":"resync","shot":null,"ready":null,"arm":null,"ball":null,"battery":null,"launchMonitor":null,"simulator":null,"link":null,"putting":null,"settings":null,"resync":{"missed":64}}
```

| field | type | meaning | empty |
|---|---|---|---|
| missed | int | how many change messages were skipped | `0` |

A `resync` is followed by one full `status` event and then the current value
of every section above, so nothing stays unknown.

## How to update your client

- Listen by event name (`addEventListener("battery", ...)`) or read the `event`
  key; both say the same thing.
- Ignore sections and events you do not know: more may be added.
- `null` means "no data in this event", not "unknown". Unknown is the empty
  value inside a present section (`known: false`, `""`, `0`).
- `seq` only grows on one stream and restarts at 1 on a new connection; use it
  to order and to detect a gap.
- On `resync` (or when you reconnect), read `/api/v1/status` or just take the
  `status` event that follows.
- Keep the old `status` and `shot` handling if you have it: it did not change.
- Full details: `STATUS_API.md`.
