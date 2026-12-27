# 02 — Overview, KMS Prerequisites & BLE-to-Wi-Fi Join (Phases A–C)

Covers transport architecture, KMS/CoAP prerequisites & keys, Phase A BLE handshake, Phase B Wi-Fi scan & 113B provisioning, and Phase C join verification. UUIDs, GATT tables, wire layouts, command IDs, and timing constants live in [01-constants-and-schemas.md](./01-constants-and-schemas.md). Rust: `src/launch_monitor/mlm2pro/native_ble/`, `src/launch_monitor/mlm2pro/native_crypto.rs`, `src/launch_monitor/mlm2pro/kms/`.

---

## 1. Dual-Transport Architecture

- **Two radios, one session:**
  - **BLE GATT** = control/provisioning only (discovery, activation, session-key exchange, Wi-Fi scan/creds, AP<->CLIENT mode switch, alerts, IP, version/battery). Carries **no shot data** in native-Wi-Fi mode.
  - **Native Wi-Fi (client mode)** = RDC data channel over LAN (ZeroMQ DEALER/ROUTER + CurveZMQ, ports `53560`/`32501`; see `03`). CoAP UDP `:5683` is cert/DH repair only; legacy RHost TCP `:6024` / UDP `:6023` is FW 3.x only (closed on FW `4.1.19`).
- **Pipeline:** Phase A (BLE connect/MTU `517`/auth/key/notifications) -> Phase B (optional AP mode, AP credentials, `"scan1\0"`, 113B `ConnectNetwork`, `200ms`, `[CLIENT,0]`) -> Phase C (InfoAlerts/ClientIpAddress, AP fallback `192.168.35.1`) -> LAN discovery/CurveZMQ/auth/session/arm/shots (`03`–`04`).
- **GATT table (FW `4.1.19`, verified from raw ATT `btatt_raw` bytes of `f3021`):** 21 declarations, `0x000b..0x0040`, including `DevConnStatus` (`4C7B68C6-…`) at `0x0040` (`0x12` R/N), `AvailableNetworks` (`36F2C9AE`) at `0x0028` (`0x1a`), and `SerialNumber` (`E7BFA27A`) at `0x003a` (`0x1a`). **Bind by UUID; never hardcode ATT handles.** (`tshark -V` shows synthetic UUID lines off by one.)
- **Encryption boundary:** only `DevConnStatus`, `ApMode`, `SerialNumber`, `AvailableNetworks`, and `ClientIpAddress` payloads are decrypted. **`VersionsAndBattery` (`0x0037`) and InfoAlerts (`0x0031`) are ALWAYS plaintext** (`f3087`: `01 0b 04 01 13 4c 00...` = HW `1.11`, FW `4.1.19`, battery `76%`, not a BP device).

---

## 2. Prerequisites: KMS Cloud, Cache & Keys

- **Credentials:** one KMS partner triplet (partner ID / API key / secret key) against `KMS_BASE_URL` (`src/launch_monitor/mlm2pro/kms/cloud.rs`). A separate `STATIC_PARTNER_ID` is used only for local device connect calls and `"serial2_<STATIC_PARTNER_ID>"`.
- **Device registration (3 steps, `01` §7.3):**
  1. `POST /auth` -> `token`.
  2. `POST /api/v1/kms/partner/device` + `Bearer <token>` -> `commKey`, `dhData`.
  3. `POST /api/v1/kms/partner/device/session` + same token -> `sessionKey`, `sessionSecret`.
- **Offline fallback:** cache credentials per serial; prefer fresh KMS registration once per process, fall back to the cache. Save to the cache only after the device accepts `APIAuthenticate`.
- Fetch the KMS credentials before the BLE connect; the serial comes from the `MLM2-<SERIAL>` name.
- **Which commands are app-layer encrypted:** only `APIAuthenticate` (`10001`), `ConfigureSleep` (`10011`), `SetSessionInfo` (`10008`), `SetGolfClubType` (`10021`), with `STATIC_COMM_KEY` and timestamp injection. All others are plaintext inside CurveZMQ. The transport itself performs no additional AES.
- **Firmware note:** with an unset comm key (`Z` placeholder), FW `4.1.19` silently drops AES frames and accepts plaintext (`IsEncrypted=false`). With the real key from `4029`, AES works (`05` HW1).
- **CoAP cert/DH repair (`:5683`, `15s` timeout):** needed only as an authentication repair step: up to `10` attempts, `1s` sleep after each failure and `1s` after success; `/cert` then `/dh`. Full flow in `03` §2.3.

---

## 3. Phase A — BLE Connection & Handshake

1. **GATT connect:** stop scanning, connect without auto-reconnect (outer timeout `30000ms`), request `MTU=517`, discover the primary service and characteristics.
2. **Activation (`15000ms` timeout):**
   - Write `"rapsodo\0"` (8B, **PLAINTEXT**) to Authentication.
   - Read VersionsAndBattery (plaintext).
   - After the sequence below, wait a `2s` grace delay.
3. **Session key (`01` §4):** `name_tail(4) || 20 random chars [0-9A-Za-z] || NATIVE_KEY_SUFFIX(8)`; cache per device name. BLE AES-256-CBC/PKCS7 uses static IV `NATIVE_IV`. (The captured session uses a fixed `30`×20 middle; the device accepts any 20B.)
4. **Tail sequence:**
   1. Write `01 || rand6 || key[4..24] || rand6` (**33B PLAINTEXT**) to Encryption; wait `1000ms`.
   2. Enable CCC notifications: DevConnStatus, ClientIpAddress, InfoAlerts, AvailableNetworks (the capture enables `0x0029`, `0x0035`, `0x003b`, `0x0041`). `SignalStrength` is never needed.
   3. Write `"serial2_<STATIC_PARTNER_ID>"` (44B PT -> **48B AES CT**) to SerialNumber.
- **Gate:** callers wait (up to `15000ms`) until the key exchange completes before any encrypted operation.

---

## 4. Phase B — Wi-Fi Scan & 113-Byte Credential Provisioning

### 4.1 Encryption rule
**Only two BLE writes are plaintext:** `"rapsodo\0"` and the 33B key blob. Every other write (AP mode, CLIENT mode, `serial2_`, `"scan1\0"`, 113B credentials) is encrypted with the session key.

### 4.2 BLE Wi-Fi Scan
- Write `"scan1\0"` (`73 63 61 6E 31 00`, 6B PT -> **16B CT**) to AvailableNetworks; wait up to the scan timeout (`60s`, default `120s`).
- Results arrive as notifications: the first chunk replaces the list, later chunks merge (dedupe by SSID), the last chunk ends the wait. Format (`\n`-delimited chunks) in `01` §3.

### 4.3 `ConnectNetwork` Provisioning & Mode Switch
1. **Inner password encryption:** password + 4 random letters `A`–`Z` -> AES-256-CBC/PKCS7 under `STATIC_COMM_KEY`, `NATIVE_IV`, no timestamp.
2. **113B PT:** `[0..32]` UTF-8 SSID zero-padded || `[32..112]` raw inner ciphertext zero-padded to 80B || `[112]` ciphertext length byte.
3. Write -> **128B AES CT** to ConnectNetwork.
4. Delay **`200ms`**.
5. Write `[0x01, 0x00]` (CLIENT) -> **16B AES CT** to ChangeDevConnection.
6. Wait (up to `60s`) for a valid IP notification.
- **Live quirk (FW `4.1.19` & iOS capture):** ChangeDevConnection returns **`ATT Error 0x0e` after `~5s`** while the device joins — normal. Issuing it *without* prior ConnectNetwork fails immediately with InfoAlerts `[1,1,0]` (network change failed).

### 4.4 AP Mode & AP Credentials
- To enter AP mode write `[0x00, 0x00]` (16B CT) to ChangeDevConnection and poll DevConnStatus every `2000ms` (budget `120s`) until it reports AP.
- AP credentials: read ApMode (`9D448324`), `10000ms` timeout; 96B PT -> 112B CT; cache per serial.
- **Fast path:** if DevConnStatus already reports CLIENT and quick connect is supported, read ClientIpAddress and skip provisioning when valid (see §5.2 reconnect gap).

---

## 5. Phase C — Join Verification & IP Acquisition

### 5.1 Alert Channel (InfoAlerts, plaintext)
- `01 01 00` (network change failed): abort the join ("cannot connect to network").
- `03 00 00` (network change succeeded): read ClientIpAddress.
- Other codes are informational (`01` §3).

### 5.2 IP Read, AP Fallback & Reconnect Gap
- Read ClientIpAddress (`10000ms`). Payload: bytes `0..3` IPv4, `status = data[4]`, valid iff `status == 0` (treat `len < 5` as invalid).
- If the result is `0.0.0.0` while in AP mode, use `192.168.35.1`.
- A valid IP notification may resume the Phase-B wait early.
- **FW `4.1.19` reconnect gap (live-verified):** when the device is already on LAN from a previous join, ClientIpAddress returns 32B that **fail PKCS7 unpad under the new session key** (SerialNumber still decrypts) — the IP characteristic stays keyed to the join session. Workarounds: mDNS discovery (`03` §1.1), `DeviceIpOverride`, persisted last IP, or AP<->CLIENT re-join.
- **iOS capture completion proof ([capture-evidence.md](../../mlm2pro-ble-log-analysis/references/capture-evidence.md)):** `0x0022` `"rapsodo\0"` `f3022`, `0x0020` 33B key `f3032`, `0x003a` 48B `serial2_` `f3044`, `0x0037` versions `f3087`, `0x0028` `"scan1\0"` `f3138` -> chunks `f3160`–`f3162`, `0x0024` 128B credentials `f3169`, `0x0026` `[01 00]` `f3171` -> `ATT 0x0e` `+5.04s` `f3184`, `0x0034` IP notification `+7.30s` `f3220` + `0x0040` `01 02` `f3221`, `0x003d` AP credentials `f3222`.
