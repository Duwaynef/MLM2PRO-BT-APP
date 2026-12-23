# Third-party notices

## Trademarks and non-affiliation

This project is an independent, community-developed interoperability tool. It
is not affiliated with, endorsed, certified, sponsored or supported by any of
the companies and brands named on this page. All product names, logos and
trademarks are the property of their respective owners and are used here
solely to identify compatible hardware and software. No logo or brand artwork
of the launch-monitor, simulator or ball vendors named here is used in this
app.

- **Rapsodo** — "Rapsodo", "MLM2PRO", "MLM2XPRO", "RPT", "Shot Vision" and
  "Impact Vision" are names of Rapsodo Inc. products and features. The first
  four appear in this app to identify the supported units and the ball
  settings; the last two name the unit's own video clips in the app's
  interface.
- **Square Golf** — "Square Golf", "Home" and "Omni" are names of Invant
  Inc.'s products. They appear in this app to identify the supported units.
- **GSPro**, **Infinite Tees**, **Muni Golf** and **MaxBogey** — these names
  appear solely to identify the supported simulators; they are trademarks of
  their respective owners.
- **Callaway** and **Titleist** — "Callaway", "Chrome Soft", "Chrome Tour",
  "Titleist", "Pro V1" and "Pro V1x" appear solely to name the ball settings
  the units support; they are trademarks of their respective owners.
- **Pureplay** — see the Pureplay Connect section below.

## Interoperability

The Rapsodo and Square Golf connections are written independently for
interoperability, from how the devices and the vendors' own apps behave. No
code from any vendor or from other connector software is copied or included.

Shot data goes only to the simulator you connect to, and — if you turn it on —
to the phone and tablet page on your home network.

## Bundled components

- **FFmpeg** (macOS releases): the release archives bundle an FFmpeg binary
  built as an LGPL variant, next to the app's own executable. The app uses it
  strictly as a separate subprocess (camera and replay decoding, replay
  encoding). Its license and attribution notice is in **FFMPEG-LICENSE.txt** (in this folder),
  shipped in every archive and next to the binary in the macOS app; FFmpeg's
  own **FFmpeg-COPYING.txt** ships with it inside the macOS app.
- The application icon is a golf icon by Icons8 (https://icons8.com), used
  under the Icons8 free licence, which requires this credit.
- **Ubuntu Bold** (Ubuntu Font Family, https://font.ubuntu.com, © 2011
  Canonical Ltd / Dalton Maag) ships in `assets/fonts/Ubuntu-Bold.ttf` and is
  the app's bold weight; the file is from the Ubuntu family in the Google
  Fonts repository (https://github.com/google/fonts, `ufl/ubuntu`). It is
  licensed under the **Ubuntu Font Licence 1.0**, whose full text is in
  **assets/fonts/UFL.txt**. The proportional font the app draws with is
  Ubuntu-Light, bundled with egui under the same licence.
- The **Support on Ko-fi** button in the About window uses Ko-fi's own button
  image, provided by Ko-fi for supporters' links.

## Libraries

- **lz4_flex** (https://crates.io/crates/lz4_flex) — the lossless compression
  behind the video store's "Lossless compression" choice (`Video.LosslessCompression`),
  compiled into the app; pure Rust, no C library. MIT-licensed, the license
  text:

      The MIT License (MIT)

      Copyright (c) 2020 Pascal Seitz

      Permission is hereby granted, free of charge, to any person obtaining a copy of
      this software and associated documentation files (the "Software"), to deal in
      the Software without restriction, including without limitation the rights to
      use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
      the Software, and to permit persons to whom the Software is furnished to do so,
      subject to the following conditions:

      The above copyright notice and this permission notice shall be included in all
      copies or substantial portions of the Software.

      THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
      IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
      FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
      COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
      IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
      CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

## Colour palettes

- **Glacier** — the app theme renamed from "Nordic" — uses the colours of the
  Nord palette. The palette is MIT-licensed; the upstream repository
  (https://github.com/nordtheme/nord) states, exactly:

      MIT License (MIT)

      Copyright (c) 2016-present Sven Greb <development@svengreb.de> (https://www.svengreb.de)

  followed by the standard MIT permission and disclaimer text. The theme's hex
  values are that palette's; "Glacier" is this project's own name and is not a
  Nord or Arctic Ice Studio trademark.
- The other themes (Default, Fairway, Sunset, Crimson, Midnight, Graphite,
  Sand, Orchid) use colours authored for this project. None is copied from a
  published palette, editor scheme or product theme.

## Pureplay Connect protocol specification

Source: https://github.com/PureplayGolf/Pureplay-Connect
(`README.md`, `TERMS.md`, `LICENSE` at https://raw.githubusercontent.com/PureplayGolf/Pureplay-Connect/HEAD/)

What this project uses:

- The Pureplay Connect wire protocol specification (the `README.md` in that repository) as a
  reference for an independently written implementation. No code from that repository is used.
- Byte-accurate example frames from section 10 ("Worked examples") of the specification, used as
  expected values in this project's tests.

Licences, as stated by that repository:

- Its `README.md` licence section states: "Example code and code samples in this repository,
  including code blocks in the documentation: MIT (LICENSE)." and "The specification and other
  documentation: CC BY 4.0 (LICENSE-docs.md)."
  Creative Commons Attribution 4.0 International:
  https://creativecommons.org/licenses/by/4.0/
- Note: the `LICENSE` file at the root of that repository does not contain MIT licence text. It
  reads, exactly:

      Copyright (c) 2026 Beacon Games Pty Ltd, trading as Pureplay Golf. All rights reserved.

      You may use the files in this repository only under the Pureplay Connect Terms in TERMS.md.

  and the referenced `LICENSE-docs.md` file is not present in the repository. Use of the protocol
  in this project is under the Pureplay Connect Terms, version 1.1, November 2026
  (https://raw.githubusercontent.com/PureplayGolf/Pureplay-Connect/HEAD/TERMS.md), which the
  project maintainers have accepted.

Compliance with the terms that matter to this project:

- Terms 2.2: data received from Pureplay is used only to run the connection session; it is not
  used to build, train, tune or compare any simulator, ball flight or physics model or AI model.
- Terms 3.3: no players' personal information is sent. The device `Hello` carries no serial
  number and no brand identifier.
- Terms 4.2: no logo or brand artwork is used, "Pureplay" is not part of any product, package or
  binary name of this project, and nothing here suggests a partnership with, approval by,
  certification by, or endorsement from Pureplay Golf.

"Pureplay" and its logos are trademarks of Pureplay Golf. This app is not affiliated with, endorsed or certified by Pureplay Golf, and no Pureplay logo is used. This app uses Pureplay Connect (the CC BY 4.0 specification above) under the Pureplay Connect Terms, and with Pureplay's written OK for sending launch data.