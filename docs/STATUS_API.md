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

The same document as Server-Sent Events:

```bash
curl -N http://<pc>:8099/api/v1/stream
```

- one `status` event with the full document as soon as you connect;
- a `status` event on every change (at most about four per second — several
  changes inside one moment travel as one event);
- a `shot` event with the last shot object on every new shot;
- a comment keep-alive every 15 seconds in the quiet.

At most eight streams are open at a time; the ninth is refused with `503`
until one closes. The stream ends when the API's switch goes off.

## Safety

Read-only: `GET` only, every other method is refused with `405`. The API is
available only to devices that can already reach the page on the home network,
and it never asks for a login because it never carries anything worth
protecting — its one promise is that nothing personal is ever in the
document. A test pins the exact field set at every level, so a new value
cannot appear in the API unnoticed.
