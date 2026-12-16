# 05 — Teardown, Reconnection & Open Gaps

Constants, enums, and command IDs live in [01-constants-and-schemas.md](./01-constants-and-schemas.md). Rust: `src/launch_monitor/mlm2pro/rdc_zmq/teardown.rs`, `src/launch_monitor/mlm2pro/native_ble/`, `src/backend.rs`.

---

## 1. Teardown, Reconnection & Failure Handling

### 1.1 Triggers
Explicit disconnect, authorization failure, app exit, completed firmware transfer, device power-off.

### 1.2 Cascade
1. Mark disconnecting; clear pending intents.
2. In parallel, drop the BLE link.
3. End the LAN session (§1.3), then release any OS network binding (idempotent).
4. Reset flags: `sleeping`, `inSession`, `triggered`, `armed` all false; cameras stopped.
- On LAN disconnect failure, retry, then force-release and surface an error rather than stalling in "disconnecting".

### 1.3 Wire Order
- Disarm (`10005`) if armed -> `EndSession` (`10003`, up to 3 attempts, `1s` pause) -> `DisconnectDevice` (`1003`) -> `POPOPO`.
- Disconnecting while still in session is invalid: end the session first.
- **FW `4.1.19` rule (`03` §3 #6):** always wait `~1s` (or for `{9042, 2008}`) after `EndSession` **before** `POPOPO`; otherwise the device sticks in-session.
- Finishing a game = disarm (`DISARM_CLOSE_CAM`) then `EndSession`.

### 1.4 Reconnection
- Retry from the failed stage: KMS/BLE/auth failures redo the BLE connect; LAN/direct failures redo the network connect; if BLE is down, rescan first.
- Host-initiated sequence: disconnecting -> session link down -> disconnected. Device-initiated (`2001`): straight to link down.
- Auto-reconnect is an explicit connector design choice; the protocol does not require it.

---

## 2. Open and Resolved Questions

| ID | Status | Summary | Decision |
|---|---|---|---|
| **Q1** | Resolved | Single FW `4.1.19` GATT map (`f3021`); session key middle is random per process (`30`×20 in the capture). | Bind by UUID; random 20B middle. |
| **Q2** | Resolved | 128B write `f3169`/`f13990` decrypts to the 113B credential layout; common 32B prefix = same SSID. | Use 113B layout. |
| **Q3** | Resolved | `f3171`/`f13992` = `[01 00]`; `ATT 0x0e` `+5.04s` is normal (IP follows `+7.30s`). | Tolerate `0x0e`. |
| **Q4** | Resolved | `serial2_` 48B, `scan1` 16B, serial response `Z`×43+`=`, AP creds 96B `MLM2_<12-hex>`. | Match PT->CT formats. |
| **Q5** | Resolved | Either side may initiate MTU `517`. | Informational. |
| **Q6** | Resolved | More than one CCC set works; `SignalStrength` is not needed. | Subscribe to union. |
| **Q7**/**Q10** | Resolved | `4C7B68C6` is at `0x0040`; `tshark -V` UUID lines are unreliable. | Decode raw `btatt_raw`. |
| **Q8** | Open (low) | Device probes iPhone GATT services and tolerates `AttrNotFound`. | Ignore. |
| **Q9** | Open | BLE module vendor OUI `54:08:3b`. | None. |
| **Q12** | Partial | Empty IP only affects DH upload, wasting `~20s`. | Pass scanned IP or skip repair. |
| **Q13** | Resolved | Discovery is mDNS/DNS-SD on `5353`. | mDNS or direct IP. |
| **Q21**/**Q22** | Open | `BallAlignmentData` unused; `HittingAreaData` (`9053`) carries ball position. | Ignore unknown IDs gracefully. |
| **Q23** | Open | No device timestamps on shot events. | Timestamp locally. |
| **Q25** | Needs hardware test | `State==5` = triggered; not yet seen in a live capture. | Accept `ShotTrigger` and `State==5`, reconcile. |
| **R7** | Resolved | File transfer ports/chunk sizes (`04` §3.5). | — |
| **R13** | Needs hardware test | Live swing payload units and `:64646` transfer bytes. | Capture a live swing. |
| **HW1** | Verified live FW `4.1.19` | With `RDC_ENCRYPT=1` and the real 44-char comm key from `4029`: AES `10001` -> `9039`, `10008` -> `9041`, `10004` -> `2007`, `10005` -> `2008`, clean teardown. Earlier AES silence was due to the placeholder key. | AES optional for provisioned units. |
| **HW2** | Verified live FW `4.1.19` | Cold boot with `CoapSent=true`: CURVE `:32501` connected and `10001` succeeded with no pre-connect `/cert`+`/dh`. | CoAP is repair-only. |
