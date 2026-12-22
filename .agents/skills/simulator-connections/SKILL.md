---
name: simulator-connections
description: "Code notes for connecting to golf simulators. Load before reading or changing: OpenConnect, open_connect/, GSPro, Infinite Tees, Muni Golf, MaxBogey, Pureplay, simulator discovery, auto-connect, Search Network, ports 921 999 9210 9760, split packets, shot or club payload, relay clients, mock simulator tester, Start Simulator."
---

# Simulator connections

## `src/open_connect/` (`921`/`999`/`951`)

`discovery.rs` finds simulators by their listening ports and resolves the owning program (Wine command lines included); `client.rs` is the connect state machine — phases Idle/Looking/Choosing/Connected, auto-connect search, fixed addresses retried while auto-connect is on, and a `preconnected` socket the Search Network kept for the session that runs on it; `network_search.rs` is the user-started scan of the computer's own private networks — plain TCP to `SIMULATOR_PORTS` only, nothing sent to a port, every answering connection kept open, named by mDNS reverse PTR / resolver / NetBIOS node status under a one-second budget; the backend owns the running scan and the picked row becomes the fixed address; `tester.rs` is the built-in mock simulator, window in `ui/tester_window.rs`.

## `src/pureplay/`

Pureplay Connect's own binary protocol: `wire.rs` frames + CRC-32C, `session.rs` the conversation state machine and the shot encoder with the provenance masks — `SetBallType` markerless downgrades every existing spin value to Estimated for the link (`UiState::pureplay_markerless`, one INFO line per change, reset per link). No code from the Pureplay repository, only its CC BY 4.0 spec + worked example frames, see `licenses/THIRD_PARTY_NOTICES.md`.

The Pureplay rules live in `UiState`: `pureplay_session` (the binary wire runs), `pureplay_target` (a discovered Pureplay target, or an OpenConnect session whose Message text contains "pureplay" — add-only, one INFO line), `pureplay_markerless`; `pureplay_simulator_active()` drives the always-on blocks (test shots, relay shots, external putting refused; no Pureplay data to relay clients) and the measured-only OpenConnect JSON filter (`OpenConnectApiMessage::pureplay_oc_json`: every unmeasured key omitted, no measured ball speed/HLA = no shot; selection in `client.rs` `shot_payload`/`club_payload`).

## Simulator slots

`settings.rs` `SimulatorSlots` (the `SimulatorSlots` OpenConnect keys, one entry per named choice) remembers each choice's program path and port: `apply_simulator` saves the choice being left on switch-away and loads the new one's on switch-in; a first pick takes the choice's defaults — GSPro keeps its usual program path, every other simulator starts with an empty path (the app never invents one) and the usual port — Auto and Custom have no values of their own and keep whatever is in force, and a damaged entry falls back alone. No version bump: a file without the slots takes the default and fills in as the user switches. The desktop menu and the phone page's simulator row go through the same `apply_simulator`; the merge, the section Restore, export, import and the undo bar carry the slots, and the phone page never shows a program path (the read model excludes the slots, with a test in `specs.rs`).
