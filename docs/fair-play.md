# Tournament Play and Fair Play

How this app marks and sends shot values, and what each simulator receives.
The rule behind everything on this page: a value is only sent as measured
when the launch monitor's own documentation says it measures it; when unsure
it is marked as an estimate or left out.

## Measured, estimated, missing

- **Measured**: the launch monitor measured this value for this very shot.
- **Estimated**: the value is a calculation — by the app, or by the unit
  itself as an approximation — and it leaves the app marked as an estimate.
- **Derived**: exact math from measured values, such as back and side spin
  worked out from total spin and axis. Derived values are never claimed as
  measurements to Pureplay: its own protocol marks them as estimates, and
  Pureplay (OpenConnect) leaves them out. Other simulators receive them like
  any value.
- **Missing**: the unit did not produce the value. The app never fills a gap
  with a guess.

## What each launch monitor measures

The table follows the app's own provenance code — the same code decides what
goes out.

| Launch monitor | Measured | Estimated | Not provided |
| --- | --- | --- | --- |
| MLM2PRO — Bluetooth | Ball speed, club speed, launch angle and launch direction, when the unit sends them. Spin total and axis with an RPT ball. | Spin without an RPT ball. Back and side spin, always worked out by the app from total and axis. | Club path, attack angle, face angle, loft, distances. |
| MLM2PRO — Wi-Fi/USB | Ball speed, launch angle, launch direction. Spin total and axis with an RPT ball. Club speed, club path and attack angle from the shot's own data, or from the unit's club event when that event is marked measured. | Spin without an RPT ball. Back and side spin the app works out. A club event held from before the shot, which may belong to another club. | Face angle, loft. Distances are stored and shown, never sent. |
| MLM2XPRO (experimental) | Ball speed, launch angle, launch direction, club speed, club path and attack angle, when the unit sends them. Spin total and axis with an RPT ball and the unit's valid-spin flag. | Spin otherwise. Back and side spin the app works out. | Face angle, loft. Distances are stored and shown, never sent. |
| Square Golf Home | Ball speed, launch angle, launch direction. Spin with the Measured spin mode. Club path and attack angle with the club marker on the club. | Spin with the Calculated spin mode. Face angle and dynamic loft (with the club marker), always estimates. Back and side spin the app works out. | Club speed — the Home does not send it. |
| Square Golf Omni | The Home's list, with the shaft sticker instead of the club marker, plus club speed when the unit sends it. | The Home's list. | — |
| Built-in putting camera | Ball speed and launch direction when the putting multiplier is exactly 1.0. | Ball speed and launch direction at any other multiplier. | Everything else a putt has: spin, launch angle, club data. |

A putt from an external program (cam-putting-py) cannot be checked: every
value it sends is an estimate.

## Never sent to any simulator

- Carry, total distance, side carry, apex and descent angle — the unit's own
  extra values. The app stores and shows them; they never leave it.
- Smash factor — worked out locally, for the app's shot displays only.
- Impact point — the Omni's impact position, shown in the app; it never
  leaves it.
- Shot type — the unit reports it; the app never sends it.

None of these goes to Pureplay, to GSPro or to any other simulator. They
stay in your own shot records and on your own screens.

## What each simulator receives

| Simulator | What goes out |
| --- | --- |
| GSPro, Infinite Tees, Muni Golf, MaxBogey, Custom | Every value, exactly as the launch monitor produced it. The OpenConnect format has no way to mark an estimate, so nothing is marked; the simulator decides what to do with the values. |
| Pureplay (its own protocol, port 9760) | Every value; estimates and derived values are marked as estimates. A recorded round takes measured values only: estimates are left out, and a shot without a measured ball speed and launch direction is not sent at all. The host's ball announcement is respected: when it says a markerless ball is in play, every spin value of that link's shots is sent as an estimate. |
| Pureplay (OpenConnect, port 921) | Measured values only — OpenConnect cannot mark an estimate, so every value that is not measured is left out. A shot without a measured ball speed or launch direction is not sent at all. |

### How the app recognises Pureplay (OpenConnect)

- The setting: **Settings → Simulator → Pureplay (OpenConnect)**.
- The program name: a program on this computer whose name contains
  "pureplay" and does not serve port 9760.
- Its messages: any message whose text contains "pureplay" — for example
  "Pureplay ready" — turns the Pureplay rules on for the rest of that
  session.
- For Pureplay on another computer, choosing the setting is the sure way: a
  program on another computer cannot be named, and its messages only count
  once they arrive.

## Tournament Mode

Tournament Mode is on by default, also after updating: test shots are off
until you turn it off in Settings.

What it does:

- Test shots are blocked — the Home button, the advanced dialog and the
  button in the test-shot window. Test shots are made-up values, and a
  tournament round must not carry them.
- The MLM2XPRO is set to standard air — 1013.25 hPa and 15 °C — whatever your
  settings say, so nobody can change the unit's air settings during a round.
- A Pureplay recorded round forces it on for the round, whatever the setting
  says.

What it does not do:

- It does not change what is measured. A measured value stays measured and
  an estimate stays an estimate.
- It does not make shots valid for any competition. Only the competition's
  own rules decide that.

## Always blocked for Pureplay

Whatever Tournament Mode says, these never reach a Pureplay simulator:

- Test shots.
- Shots from relay clients — the app is the only sender a Pureplay session
  accepts.
- External putting from cam-putting-py.

The built-in putting camera stays: its speed and direction follow the
provenance rules above.

And the other way round: no Pureplay session data is passed on to other
programs. Relay clients hear nothing from a Pureplay session.

## Fair play

- Apart from test shots, which Tournament Mode blocks (and which never
  reach Pureplay), everything the app sends is what the launch monitor
  produced, or exact math from it.
- When the app is unsure whether a value is a measurement, it marks it as an
  estimate or leaves it out.
- Whether a shot counts in a competition is decided by the competition, not
  by this app. For Pureplay: shots sent through this app can't be used in
  Pureplay competitions or tournaments unless Pureplay confirms that in
  writing.

See [Simulator Setup](simulator-setup.md) for the connection details and
[Webcam Putting](putting-setup.md) for the putting multiplier.