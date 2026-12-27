# Status API (read-only, no login)

A small read-only HTTP API on the Phone & Tablet Page's port, for other apps on
your home network: a home automation scene, a scoreboard, a stream overlay —
whatever wants to know what the session is doing, without pairing and without
an account.

It is **off when the page is off** (the page's setting is the only door) and
can be switched off on its own in **Settings -> Phone & Tablet Page -> Status
API (no login)** (on by default). With the switch off, its addresses answer
`404` like any address the page does not know.

## The two addresses

With the page running on port `8099`:

```text
http://<pc>:8099/api/v1/status
http://<pc>:8099/api/v1/stream
```

Both work over plain HTTP and HTTPS, like the page itself.

## `GET /api/v1/status`

One JSON document, never cached, readable from any app on the network
(`Access-Control-Allow-Origin: *`). Nothing personal ever travels in it: no
serial, no MAC or IP address, no token, no Wi-Fi value, no file path, no
player name — only fixed state words and measured numbers.

```bash
curl http://<pc>:8099/api/v1/status
```

```json
{
  "apiVersion": 1,
  "time": "2026-12-23T14:55:01+00:00",
  "simulator": { "state": "connected", "name": "GSPro" },
  "launchMonitor": {
    "kind": "MLM2PRO",
    "connection": "wifi",
    "state": "ready",
    "armed": true,
    "ball": "ready"
  },
  "putting": { "enabled": true, "connected": false },
  "lastShot": {
    "number": 3,
    "time": "2026-12-23T14:54:12+00:00",
    "club": "Driver",
    "ballSpeed": 163.2,
    "launchAngle": 13.5,
    "hla": -1.2,
    "totalSpin": 2650,
    "spinAxis": -4.5,
    "backSpin": 2640,
    "sideSpin": -208,
    "carry": 250,
    "total": 260,
    "clubSpeed": 110.5,
    "units": { "speed": "mph", "distance": "yd", "angle": "deg", "spin": "rpm" }
  }
}
```

The state words:

- `simulator.state` — `disconnected`, `connecting` or `connected`;
  `simulator.name` is `"GSPro"` when the connected simulator is GSPro, and
  `null` otherwise.
- `launchMonitor.state` — `disconnected`, `connecting`, `setting_up`,
  `disarmed`, `waiting_for_ball`, `ball_found`, `ready` or `processing_shot`.
  A unit that cannot tell where the ball is (the FW 4.x) reads `ready` with
  `ball: "unknown"` once armed.
- `launchMonitor.connection` — `ble`, `wifi` or `usb` while connected, `null`
  otherwise.
- `launchMonitor.ball` — `not_found`, `out_of_area`, `ready` or `unknown`.
- `lastShot` is `null` until the session has a shot. A value the unit did not
  measure is `null`, never a plain zero; the units are the app's own
  (mph, yards, degrees, rpm).

## `GET /api/v1/stream`

The same document as Server-Sent Events, **event-driven**: every state change
is looked at about 2 ms after it happens and sent at once; no timer decides
when.

```bash
curl -N http://<pc>:8099/api/v1/stream
```

What the stream sends, in this order within one look:

1. `status` once, as soon as you connect (the full document).
2. `shot` (old payload, unchanged) when a new shot is the last shot; identity
   is `number` + `time`.
3. The **typed events** (below), one per section that really changed.
4. `status` (old payload, unchanged) when the document differs from the one
   last sent (the top-level `time` is ignored).
5. A comment keep-alive (`: keep-alive`) every 15 seconds in the quiet.

Nothing is sent when nothing changed: a value that repeats (the unit reports
its battery and signal every second or two) sends no event. A safety-net check
at `Web.StatusApiIntervalMs` (`50..=1000`, default 250 ms) runs the same look
on a timer, so nothing can stall if a wake were ever missed; it also sends
only real differences. The setting is therefore a fallback now, not a rate, and it has no row in the
Settings page or the phone page; it can only be changed in `Settings.json`.

### The envelope

Every typed event has the same JSON object: the same top-level keys in the
same order; only the section named by `event` holds data, every other section
is `null`.

```ts
interface Envelope {
  seq: number;            // typed events on this stream: 1, 2, 3 ...
  time: string;           // RFC3339 UTC, millisecond precision
  event: "shot_event" | "ready" | "arm" | "ball" | "battery" |
         "launch_monitor" | "simulator" | "link" | "putting" |
         "settings" | "resync";   // same text as the SSE `event:` line
  shot:          Shot | null;     // the old `shot` payload (see above)
  ready:         { state: string; ready: boolean } | null;
  arm:           { armed: boolean } | null;
  ball:          { ball: "unknown" | "not_found" | "out_of_area" | "ready";
                   processing: boolean } | null;
  battery:       { known: boolean; percent: number } | null;
  launchMonitor: { kind: string; connection: string;
                   link: "disconnected" | "connecting" | "connected";
                   charging: string; rssiKnown: boolean; rssi: number } | null;
  simulator:     { state: "disconnected" | "connecting" | "connected";
                   name: string } | null;
  link:          { warning: boolean; mode: string } | null;
  putting:       { enabled: boolean; connected: boolean } | null;
  settings:      { revision: number } | null;
  resync:        { missed: number } | null;
}
```

Inside a present section every key is always there; what does not apply is
empty: `""` for text (`connection`, `name`, `mode`, `kind` when no driver),
`0` for numbers, `false` for flags, `"unknown"` / `"disconnected"` for the
state words. Keys inside a section are in alphabetical order; the envelope's
own keys are in the order above. The one exception is `shot` (the old shot
payload), whose measured values are `null` when the unit did not measure them,
as before.

| event | section | fires when | what moves it |
|---|---|---|---|
| `shot_event` | `shot` | a new last shot (number + time) | a shot recorded |
| `ready` | `ready` | the state word or `ready` flag changes | link, arm, ball, setup, processing |
| `arm` | `arm` | `armed` changes | the unit's readiness report |
| `ball` | `ball` | `ball` or `processing` changes | the unit's ball report, shot processing |
| `battery` | `battery` | the level changes | the unit's battery report |
| `launch_monitor` | `launchMonitor` | kind, connection, link, charging or rssi changes | driver link, charging report, signal report |
| `simulator` | `simulator` | state or name changes | the simulator link |
| `link` | `link` | the warning appears, disappears or changes mode | the unstable-link warning (shows `usb`/`wifi` only, never the message) |
| `putting` | `putting` | `enabled` or `connected` changes | the putting switch and bar |
| `settings` | `settings` | the settings revision moves | any settings write; **no values ever** |
| `resync` | `resync` | this stream missed messages | see below |

The old `status` and `shot` events are **unchanged** (same payload, same
rules) and still sent; `shot_event` is the enveloped form of `shot` because
the name `shot` stays with the old payload. `seq` counts typed events only
(not `status`, `shot` or keep-alives) and restarts at 1 for every connection.

### Delivery, lag and limits

- The app tells each stream about a change with one small message; the stream
  works out what changed on its own task, never on the thread that changed it
  (the shot path only does an atomic check and, with a stream open, one
  message). A stream looks about 2 ms after the first change of a burst and
  reads everything that is waiting in that one look.
- A stream that falls behind (a client that reads too slowly) gets `resync`
  (how many messages it missed), then the full `status`, then every typed
  section's current value once, and goes on. A client that stalls for 10 s is
  disconnected.
- Rate: bounded by the state itself — repeated values send nothing, and a
  burst becomes one look. A busy shot sends a handful of events.
- At most eight streams are open at a time; the ninth is refused with `503`
  until one closes. The stream ends when the API's switch goes off.
- Open, read-only: `GET` only (`405` otherwise), no login or pairing, CORS
  `Access-Control-Allow-Origin: *`, `Cache-Control: no-store`.
- Nothing personal in any event: no serial, address, token, Wi-Fi value, path,
  player name or driver text.

### Minimal clients

```js
const es = new EventSource("http://<pc>:8099/api/v1/stream");
for (const name of ["shot_event", "ready", "arm", "ball", "battery",
                    "launch_monitor", "simulator", "link", "putting",
                    "settings", "resync"]) {
  es.addEventListener(name, (e) => {
    const m = JSON.parse(e.data);        // m.event === name
    console.log(m.seq, m.event, m[m.event === "launch_monitor" ? "launchMonitor"
                                 : m.event === "shot_event" ? "shot" : m.event]);
  });
}
es.addEventListener("status", (e) => render(JSON.parse(e.data)));
```

```python
import json, requests
event = None
with requests.get("http://<pc>:8099/api/v1/stream", stream=True) as r:
    for line in r.iter_lines(decode_unicode=True):
        if line.startswith("event: "):
            event = line[7:]
        elif line.startswith("data: "):
            data = json.loads(line[6:])
            print(event, data.get("seq"), data)
```

### Versioning

`apiVersion` in the status document stays `1`: the document did not change.
The typed events are an addition (2026-12-25): the stream became event-driven
and gained the envelope events; `status` and `shot` kept their payload. A new
section or event may be added later; ignore what you do not know. Short
summary for integrators: `STATUS_API_EVENTS_SUMMARY.md`. The summary's example
lines are real serialized output, pinned by a test.

## Safety

Read-only: `GET` only, every other method is refused with `405`. The API is
available only to devices that can already reach the page on the home network,
and it never asks for a login because it never carries anything worth
protecting — its one promise is that nothing personal is ever in the
document. A test pins the exact field set at every level, so a new value
cannot appear in the API unnoticed.
