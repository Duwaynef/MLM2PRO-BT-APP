---
name: mlm2pro-ble-log-analysis
description: >-
  Runbook for analyzing iOS sysdiagnose BLE packet captures (.pklg, PacketLogger HCI),
  tshark GATT traces, ATT handle/UUID discovery, AES-256-CBC payload decryption, netstat,
  skywalk, and powerlogs SQLite in a local capture directory.
---

# BLE Sysdiagnose & `.pklg` Analysis Router

`<captures>` stands for the directory that holds the raw captures, outside the repository; never commit raw logs, LAN IPs, MACs, Wi-Fi creds, serials, or tokens. Wire keys/IV are never stored here.

| Reference | Contents |
|---|---|
| [capture-evidence.md](./references/capture-evidence.md) | `tshark`/`openssl`/`netstat`/`powerlogs` cookbook, 3-session `.pklg` trace (`f2958`–`f14019`), raw `f3021` 21-char FW `4.1.19` table, iPhone DB UUIDs, errors, decrypted payloads. |
| [02-prereqs-ble-and-wifi-join.md](../mlm2pro-protocol/references/02-prereqs-ble-and-wifi-join.md) | Protocol walkthrough matching iOS BLE activation, `"scan1\0"`, 113B creds, `ATT 0x0e`, and IP join frames. |

## Core Rules
- **Direction (`packetlogger.type`):** `0x02`=Sent (iPhone→device), `0x03`=Recv (device→iPhone). Both sides act as GATT client/server; never rely on handle alone.
- **UUID Discovery (`btatt.opcode == 0x09`):** Do NOT trust `tshark -V` `[Characteristic UUID:]` or bare `UUID:` lines (off-by-one shift). Decode raw 21B `btatt_raw` via `tshark -T json -x` and reverse LE UUID bytes (`capture-evidence.md` §1 #3).
- **Decryption:** `printf "<HEX>" | xxd -r -p | openssl enc -d -aes-256-cbc -K <KEY_HEX> -iv <IV_HEX> | xxd` (key derivation in [01-constants-and-schemas.md](../mlm2pro-protocol/references/01-constants-and-schemas.md) §4).
