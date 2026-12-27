# 03 — LAN Bring-Up, CurveZMQ Transport, Authorization & Rust Map (Phases D–E)

Covers LAN discovery, CurveZMQ `:53560`/`:32501`, authorization (`APIAuthenticate`, CoAP DH repair), FW `4.1.19` live findings, and the Rust implementation map. Ports, IDs, schemas, and constants live in [01-constants-and-schemas.md](./01-constants-and-schemas.md).

---

## 1. Phase D — LAN Bring-Up & CurveZMQ Transport

> FW `4.x` RDC command/event traffic runs over **ZeroMQ DEALER/ROUTER + CurveZMQ on TCP**. CoAP UDP `:5683` is cert/DH repair only. Discovery is **mDNS/DNS-SD**.

### 1.1 Discovery & Direct Connect
- Browse with multicast UDP `:5353` (46B query and service `_RapsodoDevice.local.`, `01` §7.2). Strip `"MLM2-"` from the instance name to get the serial.
- Match the configured/known serial; never hardcode one.
- When IP and serial are already known, connect directly without mDNS.
- Direct connections must pass the discovered IP into authorization (see §2.3).

### 1.2 CurveZMQ Bring-Up Sequence (framing in `01` §7.2)
1. **Bootstrap (`:53560`):** plain ZMTP `REQ`; send a 100-char random ASCII mask; receive 100B (41B-stride repeated); XOR `reply[i]^mask[i]` (`0..40`) -> 40-char Z85 server key (`[40]=0x00`). No TLS/CURVE/KMS required here.
2. **Command/Event channel (`:32501`):** CURVE `DEALER` with that server key and a fresh client keypair. Immediately send single-frame `"PIPIPI_DR"` (legacy `"PIPIPI"` is rejected). Device responds `{"EventID":0,"IsEncrypted":false}` plus periodic telemetry (`2006`/`2020`, `9053`). Disconnect sentinel = `"POPOPO"`.
3. **Post-handshake init:** send `SyncSystemTime` (`6000`, PT, fire-and-forget) -> wait `1.5s` total -> send `GetCommunicationKey` (`4029`, PT, `{"PartnerId":"<pid>"}`), await `9040` (`5000ms`). Empty `Data` on `4029` draws silence.

---

## 2. Phase E — Authorization

### 2.1 Preconditions
- Serial known (else fail "serial not found").
- IP = explicit argument, else last connected IP, else the BLE-reported IP (else fail "IP not found"). `0.0.0.0` -> `192.168.35.1`.

### 2.2 `APIAuthenticate` (`10001`)
- Data: `{"PartnerId","ApiKey":<sessionKey>,"SecretKey":<sessionSecret>}` (encryption rules in `01` §4/§9). Reply event `9039` (or `9034` failure), `15s`.
- On success, persist the credentials to the cache. A failure is not fatal; fall through to repair.

### 2.3 Credential Order & CoAP DH Repair
1. Cached credentials (if any): authenticate; on failure run the DH upload, then authenticate again.
2. Fresh KMS credentials (if any): run the DH upload, then authenticate.
3. Otherwise authorization fails.
- **DH upload loop:** attempts `1..10`; each attempt `POST /cert` then `POST /dh` (`commKey`, `dhData`, `partnerId`). On success sleep `1s` and stop; on failure sleep `1s` and retry. Worst case for two sets `~20s` plus socket timeouts.
- The device IP is used only by the DH upload. An empty IP wastes the whole loop, so pass the scanned IP or skip CoAP repair on direct connections.

### 2.4 Post-Auth
- Failure: surface an authorization error and run full teardown (`05`).
- Success: mark connected, remember the connection type for quick reconnect (AP by BLE address; CLIENT by address + SSID), then start the session flow (`04`).

---

## 3. FW `4.1.19` Live Test Campaign (2026-12-13)

Live runs (BLE 113B join -> `:53560` -> CoAP `/cert`+`/dh` -> pure-Rust CURVE -> `PIPIPI_DR` -> command chain) verified:
1. **`4029` + `{"PartnerId"}` -> `9040`:** plaintext `GetCommunicationKeyResult` within 1s. Test unit returned the `Z`×43+`=` placeholder (slot unset).
2. **Event-only replies:** the device sends `APIEvent::*` (`9040`, `9039`, `9041`, `10010`), **no** reply envelopes.
3. **`9039` license grant:** full capability list (`ExpiresAt: "2027-01-01"`, `IsSandbox: false`).
4. **AES silence vs. plaintext-over-CURVE:** with the unset key, encrypted `10001`/`10008` drew silence; plaintext succeeded. Bridge defaults to plaintext (`RDC_SCRAMBLE=1` restores AES for provisioned units).
5. **`10002 StartSession` is auth-gated:** ignored before `9039`; yields `9041` (~1s) afterwards. `2006` `State`: `1` in session, `3` at end.
6. **Critical teardown hazard:** fire-and-forget `EndSession` + `POPOPO` leaves the device **stuck in-session** (next peer gets telemetry but no `EventID=0` and commands are ignored). Send `EndSession` (`10003`) and wait `~1s` (or `{9042, 2008}`) BEFORE `POPOPO`.
7. **Telemetry:** `2006` (~2s), `9053` (~1–2 Hz); `EventNumber` increments across connections.
8. **`6000 SyncSystemTime`:** plaintext fire-and-forget, no reply.
9. **BLE close drops LAN Wi-Fi:** standalone `:53560`/`:32501`/`:5683` probes require an active BLE session. (Reconnect IP gap: `02` §5.2.)
10. **CoAP `/cert` & `/dh`:** the protocol only requires them as auth repair after CurveZMQ connect. `/cert` returned a 178B ephemeral ECDSA P-256 PEM pubkey (changes per call); `/dh` returned `"ok"`. Cold-boot result: `05` HW2.
- **Still to live-test:** (a) auto-encrypted `Settings.json` + offline `KmsCache` reuse; (b) `/cert` PEM purpose; (c) live-swing capture on `:32501` (`9044`/`9035`/`9036` shot/club units & timing, ~13 MB `768x720` HEVC `hvc1` file transfer framing).

---

## 4. Rust Implementation Map (`mlm2pro-linux`)

| Module | Responsibilities |
|---|---|
| `src/launch_monitor/mlm2pro/kms/` | KMS credentials; serial extraction (`MLM2-` strip); 3-step `reqwest` (`rustls-tls`) KMS client (`cloud.rs`); RFC 7252 CoAP `:5683` (`coap.rs`); ZMTP 3.0 NULL `:53560` key fetch (`zmtp_key.rs`). |
| `src/settings.rs` | `CachedKmsCredentials`, `NativeWifiSettings.kms_cache`, `enc:<hex>` at-rest encryption for `WifiPassword` & cache secrets, `DeviceIpOverride`, `VerboseDiagnostics`. |
| `src/launch_monitor/mlm2pro/native_crypto.rs` | BLE crypto; client IP parsing (FW `4.1.19` 4B BE IPv4 and FW 3.x 5B+ `status==0`; rejects `MLM2*`, `0.0.0.0`, `255.255.255.255`). |
| `src/launch_monitor/mlm2pro/curvezmq/` | Pure-Rust RFC 26 CURVE `DEALER` over `crypto_box`, `VOUCH` sealed under `(S', c)` over `C'(32)||S(32)`, `0x04` command flag on `PING`/`PONG`, `PIPIPI_DR`/`POPOPO`. |
| `src/launch_monitor/mlm2pro/rdc_zmq/` | `RdcZmqClient` on `:32501`: `EventID==0` -> `6000` -> `4029` -> `9040` -> `10001` -> `9039` -> `10008` -> `10002` -> `9041` -> `10004`/`10005` (`2007`/`2008`). Plaintext default (`RDC_SCRAMBLE=1` AES; `RDC_SEED_SOURCE=ble|device|bootstrap|static`). Ordered teardown; session/club sync. Env knobs: `RDC_CMD_HANDSHAKE/ARM/DISARM/SESSION_INFO`, `RDC_LINK_DATA`, `RDC_HANDSHAKE_CASING=camel`, `RDC_HANDSHAKE_NO_TS=1`, `RDC_DIAG_CMDS`. |
| `src/launch_monitor/mlm2pro/native_ble/` | Serial (with `MLM2-<serial>` fallback on placeholder), handover (`KmsCache` -> `:53560` -> CoAP), FW `4.x` routes to `RdcZmqClient`, else FW `3.x` legacy `:6024`; player info sync. |
