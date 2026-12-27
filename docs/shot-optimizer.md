# Shot Optimizer

The Last Shot window can show, next to your numbers, where each one sits
against the ranges good ball-strikers land in. There is no on/off checkbox:
the optimizer is one of the window's areas, and it shows when your window
layout gives it a place. The default layout does. To move it or take it away,
open **Customize** in the Last Shot window's header and change **Where each area
goes** (see [Shot History](shot-history.md)).
Nothing leaves your computer; the tables are built into the app. When the
optimizer has a place but the window has no room for it, one small line at the
bottom says to make the window larger rather than showing nothing.

## The five rows

| Row | What it compares your shot to |
| --- | --- |
| Spin Loft | Dynamic loft minus attack angle: the loft the ball leaves with. On the driver the reference is the 2010 fitting chart's own dynamic loft for the swing, the attack taken off it, two degrees either side. No other club has a published reference, so those rows show the number and say "No published spin loft for this club". |
| Ball Speed | The ball speed the reference expects for your club speed and attack, from the fitting chart (driver) or from the tour averages' smash factor (every other club). One-sided: three percent under the reference is the bottom of the good band and the band runs to the end of the track — faster is never a fault, never "High". |
| Launch Angle | The launch angle that carries farthest for your ball speed and attack, from the PING optimal launch-and-spin chart. The driver's chart gives an optimum, so one degree either side; the tour averages are averages, so two degrees. |
| Spin Rate | The spin rate that pairs with that launch angle. Three hundred rpm either side on the driver's chart optimum; ten percent of the reference on the tour averages. |
| Height | The maximum height tour players hit with that club, interpolated between the two tours' averages. Four yards either side. |

The tolerances are **the app's own choice, not the sources'**: a chart's
optimum keeps a narrow band, an average a wider one, and the ball-speed band is
one-sided on purpose. They are here so the words mean something consistent, not
because any source publishes them.

Each row shows your number, a slider with the good band marked, and the word
**Low**, **Good** or **High** — the word never depends on colour alone. A dash
means the unit did not measure that part of the shot, never a zero; the row
still shows its band and says **Not measured**. In a small slot the reference
line under the rows becomes an info icon in the header, the target text moves
beside the state word, and the value shrinks — in that order, and never
overlapping.

## Where the numbers come from

- Launch angle and spin rate: the PING optimal launch & spin chart (ball speed
  against angle of attack), interpolated between its rows.
- Ball speed (driver): the 2010 driver fitting chart optimised for carry,
  interpolated by club speed and attack angle; its dynamic-loft column is also
  the driver's spin-loft reference.
- Everything else, and height: 2023 tour averages (men's and women's),
  interpolated by club speed; a shot slower than the slower tour's average for
  that club gets no height target, because the reference is for faster swings.

One cell of the women's averages is printed wrong in the source graphic (the
3-wood's spin); it is left out on purpose and the row interpolates from the
other tour alone. The fitting chart's spin does not reproduce its own quoted
worked example; the launch angles do. Both are noted in
`docs/TEST_PLAN.md` so nobody re-derives them from scratch.

## What it will not do

- It will not guess. Outside a table's edges by more than five percent there is
  no reference, and no extrapolation.
- It will not advise on your swing. The rows say where you are relative to the
  references; the swing is yours.
- It will not cover clubs the tables do not have: the other wedges and the
  putter show "No reference for this club".

## This shot, or your last few

The header's switch reads **This shot** / **Last 5 average**: the rows compare
**this shot**, or the **average of the last five shots with the same club** in
the current session (up to five; putts and shots the unit misread are left
out), and the header says how many shots went into the average. The switch is
greyed while the session has no shots to average.
