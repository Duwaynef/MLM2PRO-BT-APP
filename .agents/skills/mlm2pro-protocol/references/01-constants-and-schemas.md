# 01 — Wire Constants, GATT Maps, IDs & Schemas

Wire-protocol & Rust connector specification.

Single source of truth for UUIDs, GATT handles, opcodes, command/event IDs, ports, timeouts, retries, byte layouts, crypto constants, and JSON/binary schemas. Other reference files (`02`–`06`) cross-reference this file rather than duplicating tables. Personal MACs, SSIDs, passwords, LAN IPs, serials, and live auth tokens are redacted while preserving exact byte lengths and structures.

---

## 1. BLE Service & GATT Characteristic Maps

Primary Service UUID: `DAF9B2A4-E4DB-4BE4-816D-298A050F25CD` (GAP name `BlueZ 5.50`, advertises `MLM2-<SERIAL>`; ignore `MLM2_BT_` unless exposing primary service; spans `0x000a`–`0x0041` per raw `f2979`).
Linux BlueZ quirk: enforce write flags strictly by inspecting `CharPropFlags` and falling back between `WriteType::WithResponse` and `WriteType::WithoutResponse`.
Props bitmask: `0x01`=Broadcast, `0x02`=Read, `0x04`=WriteNoRsp, `0x08`=Write, `0x10`=Notify, `0x20`=Indicate.

> **Unified FW `4.1.19` GATT Table (21 characteristics, `f3021` raw `btatt_raw` + live probe):** Raw 21-byte ATT Read-By-Type entries in iOS capture `f3021` (`t=63.906s`, conn `0x0050`, identical on `0x0042`/`0x004c`; decl handle = value − 1, CCC = value + 1) match the FW `4.1.19` live probe **1-for-1** (`f3087` on `0x0037` confirms FW `4.1.19`, HW `1.11`, battery `76%`). The apparent "Gen-A" handle shift and missing `4c7b68c6` in earlier notes were solely a `tshark -V` off-by-one display bug on synthetic `[Characteristic UUID:]` lines.

### 1.1 3rd-Party BLE Block (`0x000c`–`0x001e`, 8 Characteristics)

Roles from `mlm2pro.md:25-31` and `src/launch_monitor/mlm2pro/bluetooth.rs`; handles/props verified from raw `f3021` `btatt_raw`.

| Value h | Props | CCC | Full 128-bit UUID | Role | Notes |
|---|---|---|---|---|---|
| `0x000c` | `0x1a` R/W/N | `0x000d` | `ef6a028e-f78b-47a4-b56c-dda6dae85cbf` | `HEARTBEAT` | Client writes `[0x01]` every `2s` |
| `0x000f` | `0x08` W | — | `b1e9ce5b-48c8-4a28-89dd-12ffd779f5e1` | `AUTH_REQUEST` | 38B plaintext auth packet |
| `0x0011` | `0x10` N | `0x0012` | `02e525fd-7960-4ef0-bfb7-de0f514518ff` | `EVENTS` | AES-decrypted event codes |
| `0x0014` | `0x10` N | `0x0015` | `76830bce-b9a7-4f69-aeaa-fd5b9f6b0965` | `MEASUREMENT` | AES-decrypted `>=16B` LE shot payload |
| `0x0017` | `0x10` N | `0x0018` | `cfbbcb0d-7121-4bc2-bf54-8284166d61f0` | `WRITE_RESPONSE` | Auth / config ack notifications |
| `0x001a` | `0x08` W | — | `1ea0fa51-1649-4603-9c5f-59c940323471` | `COMMAND` | AES-encrypted 7B Arm/Disarm/Disconnect |
| `0x001c` | `0x08` W | — | `df5990cf-47fb-4115-8fdd-40061d40af84` | `CONFIGURE` | 18B `InitialParameters` written twice `200ms` apart |
| `0x001e` | `0x08` W | — | `3759f61e-c673-47b6-ab4f-c80fe8b23839` | (unused) | Reserved; unused in captures |

### 1.2 Native BLE Block (`0x0020`–`0x0040`, 13 Characteristics)

Encryption column verified from raw `f3021`–`f3222` and a live FW `4.1.19` probe: 5 characteristics carry encrypted reads/notifications (`0x0028`, `0x0034`, `0x003a`, `0x003d`, `0x0040`); `0x0031` InfoAlerts and `0x0037` VersionsAndBattery are **always plaintext**.

| Value h | Props | CCC | Full 128-bit UUID | Role (`src/launch_monitor/mlm2pro/native_ble/gatt.rs`) | Enc | Notes |
|---|---|---|---|---|---|---|
| `0x0020` | `0x08` W | — | `f3e06560-713e-4559-a541-4ad3c17bd09c` | `ENCRYPTION` | No | 33B plaintext key exchange |
| `0x0022` | `0x08` W | — | `accbabba-0040-4c9e-9e04-dc3e4c7e92e4` | `AUTHENTICATION` | No | 8B plaintext `"rapsodo\0"` |
| `0x0024` | `0x08` W | — | `5e1744e9-1abe-48ad-8cec-9e481d9c3827` | `CONNECT_NETWORK` | Yes | 113B PT -> 128B CT (legacy `2.8.13`: 96B PT -> 112B CT) |
| `0x0026` | `0x08` W | — | `d49e2cf2-1992-4c0e-a890-685b9bb27a1d` | `CHANGE_DEV_CONN` | Yes | 2B PT `[ConnectionType, 0x00]` -> 16B CT; `ATT 0x0e` after `~5s` during join is normal |
| `0x0028` | `0x1a` R/W/N | `0x0029` | `36f2c9ae-2384-4fd6-a2f2-9720b0d0c8be` | `AVAILABLE_NETWORKS` | Yes | `"scan1\0"` (FW `>=2.56`) / `"scan\0"` legacy -> 16B CT; CCC enabled |
| `0x002b` | `0x12` R/N | `0x002c` | `3e428ebf-31d1-45c7-9ad7-3b03f0cfaff4` | `SIGNAL_STRENGTH` | No | `SignalStrength`: 1B signed `i8` dBm (`0x01` = disconnected); CCC not needed |
| `0x002e` | `0x12` R/N | `0x002f` | `99733ec3-59ce-4913-ba9b-9df32d123b4c` | (unused) | — | Unused |
| `0x0031` | `0x12` R/N | `0x0032` | `1115eb30-16dc-4fb6-8d0f-0012a4e1f741` | `INFO_ALERTS` | **No** | Plaintext 20B `InfoAlerts` `[info_type, code0, code1, ...]`; CCC optional |
| `0x0034` | `0x12` R/N | `0x0035` | `7a49abf2-8747-4f7f-9aaa-2398d0d5826a` | `CLIENT_IP_ADDRESS` | Yes | Pre-DHCP PT `"MLM2_MLM2_MLM2"` (14B); post-DHCP encrypted 20B PT `[IP4][status][15×0]` (capture) or 4B BE IPv4 (live probe); CCC enabled |
| `0x0037` | `0x12` R/N | `0x0038` | `62030e19-e702-4fa7-8d18-c9903af84875` | `VERSIONS_AND_BATTERY` | **No** | Plaintext 20B (`f3087`: `01 0b 04 01 13 4c 00...` -> HW `1.11`, FW `4.1.19`, batt `76%`, `isBp=false`); read only (CCC not enabled) |
| `0x003a` | `0x1a` R/W/N | `0x003b` | `e7bfa27a-edcc-40e9-b9f3-0da9b0bd2638` | `SERIAL_NUMBER` | Yes | TX `"serial2_<STATIC_PARTNER_ID>"` (44B->48B CT); RX 44B commKey/serial or `Z`×43+`=` placeholder; CCC `0x003b` enabled in the capture |
| `0x003d` | `0x12` R/N | `0x003e` | `9d448324-19d9-4858-99ea-4e1f72d676a8` | `AP_MODE` | Yes | 96B PT (`[0..32]` AP SSID + `[32..96]` AP pass) -> 112B CT (`f3222`); read only |
| `0x0040` | `0x12` R/N | `0x0041` | `4c7b68c6-100e-4d1f-b33a-2ef276a7ef6c` | `DEV_CONN_STATUS` | Yes | 20B PT (`[conn_type, rhost_status, stream_status, cmd_iface, ...]`) -> 32B CT (`f3151`/`f3221`); CCC enabled |

**Required service characteristics:** `ACCBABBA-…92E4` (auth), `D49E2CF2-…1D2A` (mode switch), `5E1744E9-…3827` (connect network), `E7BFA27A-…2638` (serial), `4C7B68C6-…EF6C` (conn status), `9D448324-…76A8` (AP mode). The remaining rows above are optional; full UUIDs in the table.

---

## 2. 3rd-Party BLE, OpenConnect TCP & Putting HTTP Schemas

### 2.1 3rd-Party BLE (`src/launch_monitor/mlm2pro/bluetooth.rs`, `src/launch_monitor/mlm2pro/crypto.rs`, `src/measurement.rs`, `src/launch_monitor/mlm2pro/web_api.rs`)
- **Crypto:** AES-256-CBC + PKCS7 (`DEFAULT_KEY` 32B, fixed `IV` 16B in `src/secrets.rs`).
- **`AUTH_REQUEST` (plaintext, 38B):** `01 00 00 00` (`i32` LE `1`) + `00 01` (enc type) + `<32B AES-256 key>`.
- **`WRITE_RESPONSE`:**
  - `value[0] == 2`: Auth response. `value[1] == 1` -> 3rd-party token expired (refresh in Rapsodo app). `value[1] == 0 && len >= 6` -> `user_id = i32::from_le_bytes(value[2..6])`.
  - Fetch `User { Id, Token, ExpireDate }` from `GET https://mlm.rapsodo.com/api/simulator/user/{user_id}` with header `Secret` (decrypted in `src/launch_monitor/mlm2pro/web_api.rs`). Note: legacy `WebApiTest` (`WebApiTest_Click`) observed returning mismatched User ID with `Expire Date 0` on FW `4.1.19`.
  - **`InitialParameters` (18B PT -> encrypted -> written to `CONFIGURE` twice, `200ms` apart):** `[1, 2, 0, 0]` + `air_pressure(0.0)` (2B LE) + `temperature(15.0)` (2B LE) + `token` (`i64` LE) + `[0, 0]`.
  - `value[0] == 0`: Configuration accepted.
- **Heartbeat:** Write `[0x01]` to `HEARTBEAT` every `2s` (start `5s` after auth); re-subscribe if `>120s` since last notification.
- **`COMMAND` (AES-encrypted 7B):** Arm `01 0D 00 01 00 00 00` (also `01 18 00 01 00 00 00`), Disarm `01 0D 00 00 00 00 00` (also `01 18 00 00 00 00 00`), Disconnect `00 00 00 00 00 00 00`.
- **`EVENTS` (AES-decrypted):** `0` = Shot happened, `1` = Processing shot, `2` = Ready, `3` + `byte[1]` = Battery %, `5` + `byte[1]==1` = Disarmed, `5` + `byte[1]==0` = armed (answers ARM about 1 s later, right before `2`; live capture).
- **`MEASUREMENT` (AES-decrypted, `>=16B` LE):**
  - `[0..2]` `i16` ClubHeadSpeed (`/ 10.0 * 2.2375` -> mph)
  - `[2..4]` `i16` BallSpeed (`/ 10.0 * 2.2375` -> mph)
  - `[4..6]` `i16` HLA (`/ 10.0`)
  - `[6..8]` `i16` VLA (`/ 10.0`)
  - `[8..10]` `i16` SpinAxis (`/ 10.0`)
  - `[10..12]` `u16` TotalSpin (RPM)
  - `[12..14]` / `[14..16]` `u16` Carry / Total distance (unused in OpenConnect)
  - Formulas: `BackSpin = round(TotalSpin * cos(rad(SpinAxis)))`, `SideSpin = round(TotalSpin * sin(rad(SpinAxis)))`, `Smash = round2(BallSpeed / ClubSpeed)`.

### 2.2 OpenConnect TCP & Putting HTTP (`src/open_connect/`, `src/putting.rs`)
- **GSPro / Infinite Tees TCP:** Client ports `921` (GSPro) / `999` (Infinite Tees). Handles `Code 200` (shot ack), `Code 201` (player/club update + arm + toggle putting on `PT`), `Code 203` (auto-disarm if enabled and `>20s` post-shot). Supports SquareGolf device spoofing + `2s` keepalive.
- **API Relay TCP:** Server on `ApiRelayPort` (default `951`; non-root Linux needs `>=1024` or `cap_net_bind_service`).
- **Putting HTTP:** Port `PuttingPort` (`8888`), accepts `POST`/`PUT` JSON `{"ballData":{"BallSpeed":...,"TotalSpin":...,"LaunchDirection":...}}` (number or string), sends when `Club == PT`.

---

## 3. Native BLE Wire Payloads & Enums

All rows except the two explicit `PLAINTEXT` writes use AES-256-CBC + PKCS7 under the BLE session key (§4) and static IV `NATIVE_IV` (REDACTED). All PT->CT mappings decryption-verified against iOS capture (`02`, `capture-evidence.md`).

| Payload | Char (FW `4.1.19` h) | PT Layout | Wire Size | Notes / Citations |
|---|---|---|---|---|
| Auth marker | Authentication (`0x0022`) | `72 61 70 73 6f 64 6f 00` = `"rapsodo\0"` | **8B PLAINTEXT** | Never encrypted |
| Key exchange | Encryption (`0x0020`) | `01` \|\| `rand6` \|\| `key[4..24]` \|\| `rand6` | **33B PLAINTEXT** | Never encrypted; middle 20B random per process (iOS uses `30`×20) |
| Scan trigger | AvailableNetworks (`0x0028`) | `73 63 61 6e 31 00` = `"scan1\0"` (6B; FW `<2.56`: `"scan\0"`) | 16B CT | Encrypted |
| Scan results | AvailableNetworks (`0x0028` notify) | `\n`-delimited `SSID\nRSSI\n` UTF-8 (`\xNN` escapes): start `!starts("\n")&&ends("\n")`, mid `starts&&ends`, end `starts&&!ends` (or neither). Legacy `"scan\0"` (needs AP mode): comma-delimited `SSID,RSSI,...` ISO-8859-1 | Var (obs `144/144/80/32B` CT) | Verified `f3160`–`f3162` |
| Mode switch | ChangeDevConnection (`0x0026`) | `[ConnectionType, 0x00]` (`00 00`=AP, `01 00`=CLIENT) (2B) | 16B CT | `ATT 0x0e` ~`5s` during join is normal |
| Serial req | SerialNumber (`0x003a`) | `serial2_<STATIC_PARTNER_ID>` (44B; legacy `"serial\0"`) | 48B CT | Activates `STATIC_COMM_KEY` path |
| Serial rsp | SerialNumber (`0x003a`) | NUL-term ASCII serial OR 44B `Z`×43+`=` uninitialized placeholder (obs `f3081` & FW `4.1.19`) | 16/48B CT | Fallback to BLE local name `MLM2-<SERIAL>` on `Z`×43+`=` |
| Wi-Fi creds | ConnectNetwork (`0x0024`) | **113B PT (FW `>=4.0.19`):** `[0..32]` SSID UTF-8 NUL-padded \|\| `[32..112]` raw bytes of `AES-256-CBC(STATIC_COMM_KEY, pw + salt, no TS)` NUL-padded \|\| `[112]` signed byte inner-CT len. **Older firmware:** 96B PT (`[0..32]` SSID + `[32..96]` PT password) | 128B CT (legacy 112B CT) | Verified `f3169` |
| ApMode creds | ApMode (`0x003d`) | 96B PT: `[0..32]` NUL-padded AP SSID (e.g. `MLM2_<12-hex>`) \|\| `[32..96]` NUL-padded AP password (value REDACTED) | 112B CT | Verified `f3222` |
| Version/Batt | VersionsAndBattery (`0x0037`) | `[hw_maj, hw_min, fw_maj, fw_min, fw_patch, battery_pct, (opt) is_bp_device]` (6–7B in 20B frame); sentinel `77.50.95` (`"M2_"`) disables flags | **20B PLAINTEXT** | Always plaintext (verified `f3087`: `01 0b 04 01 13 4c 00...` = HW `1.11`, FW `4.1.19`, batt `76%`). Firmware features: `>=2.31` encrypted BLE, `>=2.39` quick reconnect, `>=2.56` paged Wi-Fi scan, `>=4.0.19` 113B credentials |
| DevConn | DevConnStatus (`0x0040`) | `[conn_type, rhost_status, stream_status, cmd_iface]` (4B in 20B PT): `conn` `0`=AP/`1`=CLIENT/`2`=transient; `rhost` `0`=CONNECTED/`1`=DISCOVERED/`2`=DISCONNECTED; `stream` `0`=OFF/`1`=ON; `cmd_iface` `0`=BLE/`1`=WIFI | 32B CT (20B PT) | Verified `f3151`/`f3221` |
| InfoAlerts | DeviceInfo/InfoAlerts (`0x0031`) | `[info_type, code0, code1]` (3B in 20B PT): `01 00 00`=encryption failed, `01 01 00`=network change failed, `01 02 00`=authentication failed; `02 00 00`=battery low, `02 01 00`=battery critical, `02 02 00`=temperature warning; `03 00 00`=network change succeeded, `03 01 00`=entering sleep, `03 02 00`=powering off | **20B PLAINTEXT** | Always plaintext; `info_type` byte per the codes listed |
| ClientIpAddress | ClientIpAddress (`0x0034`) | Capture (`f3152`/`f3220`): encrypted 20B PT `[ip0..ip3, status, 15×0]`, valid iff `status==0`. Live FW `4.1.19` probe also observed encrypted 4B BE IPv4 (no status byte). Pre-DHCP sentinel = 14B PT `"MLM2_MLM2_MLM2"` | 14B PT / 16B or 32B CT | Check `"MLM2*"` sentinel before AES-decrypt; reject `0.0.0.0` / `255.255.255.255` |
| SignalStrength | SignalStrength (`0x002b`) | 1B signed `i8` dBm (`0x01` = disconnected), every `5s` post-join | 1B PT | Probe §2/§3 |
| Unauth sentinel | Any encrypted char | Plaintext `"MLM2_MLM2_MLM2"` (14B) | 14B PT | Check before AES-decrypt |

**BLE Enums:** `ConnectionType`: `UNKNOWN(-1)`, `AP(0)`, `CLIENT(1)`. `CommandInterface`: `UNKNOWN(-1)`, `BLE(0)`, `WIFI(1)`.

---

## 4. Crypto Constants & Key Derivation

| Constant | Value / Formula | Rust |
|---|---|---|
| `STATIC_COMM_KEY` | REDACTED (44-char Base64 = 32B AES-256 key) | `src/launch_monitor/mlm2pro/native_crypto.rs`, `src/launch_monitor/mlm2pro/rdc_zmq/` |
| AES mode | AES-256-CBC + PKCS7, 16B IV | `src/launch_monitor/mlm2pro/native_crypto.rs` |
| Static IV (`NATIVE_IV`) | REDACTED (16B); decryption-verified against capture | `src/launch_monitor/mlm2pro/native_crypto.rs` |
| Timestamp injection (RDC app-layer AES) | Parse JSON, insert `"TS"` = local time `"%d-%m-%Y-%H-%M-%S"`, re-serialize, encrypt | `src/launch_monitor/mlm2pro/rdc_zmq/crypto.rs` |
| BLE 32B session key | `key[0..4]` = last 4 ASCII of `MLM2-<SUFFIX>`; `key[4..24]` = 20 random chars from `0-9A-Za-z`; `key[24..32]` = `NATIVE_KEY_SUFFIX` (8-byte constant, decoded via `unmask(NATIVE_KEY_SUFFIX_ENC)`) | `src/launch_monitor/mlm2pro/native_crypto.rs` |
| Password salt | Append / strip 4 random uppercase ASCII letters (`'A'..'Z'`) | `src/launch_monitor/mlm2pro/native_crypto.rs` |
| KMS credentials | REDACTED (partner ID, API key, secret key; 36-char UUIDs) | `src/launch_monitor/mlm2pro/kms/mod.rs` |
| `STATIC_PARTNER_ID` | REDACTED (UUID; local device connect only) | `src/launch_monitor/mlm2pro/kms/mod.rs` |

---

## 5. Command IDs

`CommandName` = `"APICommand::<Name>"`. `isEnc=1` means app-layer encrypted `Data`; `PT` means plaintext inside CurveZMQ.

### 5.1 FW 4.x

| ID | Name | Reply events / timeout |
|---|---|---|
| 10001 | `APIAuthenticate` | `{9039, 9034}` / `15s` (`isEnc=1`) |
| 10002 | `StartSession` | `{9041}` / `10s` (PT) |
| 10003 | `EndSession` | `{2008, 9042}` / `10s` (PT) |
| 10004 | `ArmDevice` | `{2007}` / `10s` (PT) |
| 10005 | `DisarmDevice` | `{2008}` / `10s` (PT) |
| 10006 | `WakeupDevice` | fire-and-forget (PT) |
| 10007 | `CheckBattery` | — |
| 10008 | `SetSessionInfo` | fire-and-forget (`isEnc=1`) |
| 10009 | `StartCameraStream` | `{9000}` / `15s` (PT) |
| 10010 | `StopCameraStream` | `{9001}` / `15s` (PT) |
| 10011 | `ConfigureSleep` | fire-and-forget (`isEnc=1`) |
| 10012 | `GetSleepConfiguration` | `{10010}` / `10s` (PT) |
| 10014 | `ActivateFWUpgradeMode` | — |
| 10015 | `CancelFWUpgradeMode` | — |
| 10016 | `GetDebugData` | — |
| 10020 | `SimulateTrigger` | fire-and-forget, PT |
| 10021 | `SetGolfClubType` | fire-and-forget, `isEnc=1` |
| 10022 | `UploadFileToDevice` | — |
| 10023 | `FirmwareUpgrade` | — |
| 10025 | `CheckDeviceSpace` | — |
| 10026 | `RestoreSession` | — |
| 10027 | `EnableBLE` | — |
| 10028 | `CaptureRadarData` | fire-and-forget, PT |
| 10029 | `DisableBLE` | — |
| 11000 | `LogRequest` | — |

### 5.2 FW 3.x and shared

`GetCommunicationKey` (`4029`) and `SyncSystemTime` (`6000`) are also used on FW 4.x.

| ID | Name | ID | Name | ID | Name |
|---|---|---|---|---|---|
| 1 | `Measure` | 4007 | `MLMFWUpgradeMode` | 4026 | `EnableTrigger` |
| 1000 | `DiscoverNetworkDevices` | 4008 | `MLMFWUpgradeModeCancel` | 4027 | `DisableTrigger` |
| 1001 | `DiscoverSoftwareNetworkDevices` | 4009 | `MLMUpgradeFirmware` | 4028 | `EnableV2Api` |
| 1002 | `ConnectDevice` | 4011 | `MLMSetTokenSimPartner` | 4029 | `GetCommunicationKey` (wait `{9040}`, `5000ms`) |
| 1003 | `DisconnectDevice` | 4012 | `MLMSetAvailableSimPartners` | 4030 | `MLMRiffDownloaded` |
| 1004 | `GetLogFiles` | 4013 | `MLMStartPing` | 5000 | `ConfirmClientConnection` |
| 2000 | `UploadFirmwareFiles` | 4014 | `MLMStopPing` | 5001 | `StartStreaming` |
| 2001 | `DoOtaUpgrade` | 4015 | `MLMClubImagesDownloaded` | 5003 | `UpgradeApplication` |
| 2002 | `SetNetworkConfiguration` | 4016 | `MLMLogRequest` | 5004 | `KeepAlive` |
| 2005 | `SetDeviceConfiguration` | 4017 | `MLMLogDownloaded` | 6000 | `SyncSystemTime` |
| 2006 | `GetDeviceConfiguration` | 4018 | `MLMQuickConnect` | 6001 | `RemoveFile` |
| 4000 | `MLMStartRTSPStream` | 4021 | `MLMSetConfig` | 7000 | `GetData` |
| 4001 | `MLMStopRTSPStream` | 4022 | `MLMGetConfig` | 7008 | `ShutdownDevice` |
| 4004 | `MLMClubInfo` | 4023 | `MLMGSStreamEnable` | 7009 | `RebootDevice` |

---

## 6. Event IDs & Value Enums

### 6.1 Events

Wire `EventName` = `"APIEvent::<Name>"`. Ignore IDs that are not listed.

| ID | Name | ID | Name | ID | Name |
|---|---|---|---|---|---|
| 1000 | `DevicesDiscovered` | 9002 | `MLMRiffReady` | 9039 | `APIAuthenticationResult` |
| 1001 | `DiscoveryFailed` | 9003 | `MLMRiffDownloaded` | 9040 | `GetCommunicationKeyResult` |
| 1002 | `LogFiles` | 9004 | `MLMProcessAlgoBegin` | 9041 | `SessionStarted` |
| 2000 | `DeviceConnected` | 9005 | `MLMProcessAlgoEnd` | 9042 | `SessionEnded` |
| 2001 | `DeviceDisconnected` | 9007 | `MLMAlignmentLine` | 9043 | `ShotTriggered` |
| 2002 | `FirmwareFilesUploaded` | 9008 | `MLMDetectedClub` | 9044 | `ShotParameters` |
| 2003 | `OtaUpgradeCompleted` | 9009 | `MLMRecognizedClub` | 9045 | `BallAlignmentData` |
| 2004 | `DeviceInfo` | 9010 | `MLMBallDetectionStatus` | 9046 | `ClubDataParameters` |
| 2005 | `DeviceConfiguration` | 9011 | `MLMDeviceReady` | 9047 | `DrySwingParameters` |
| 2006 | `DeviceParams` | 9012 | `MLMFileReady` | 9048 | `DeviceSpaceAvailable` |
| 2007 | `DeviceArmed` | 9013 | `MLMFileDownloaded` | 9050 | `FirmwareUpdateComplete` |
| 2008 | `DeviceDisarmed` | 9015 | `MLMRiffFailed` | 9051 | `FirmwareUpdateProgress` |
| 2014 | `VideoFile` | 9016 | `MLMFileFailed` | 9052 | `ThirdPartySessionData` |
| 2015 | `NetworkConfiguration` | 9022 | `MLMSetTokenSimPartnerReceived` | 9053 | `HittingAreaData` |
| 2016 | `StateMachineStatus` | 9023 | `MLMSetAvailableSimPartnersReceived` | 10001 | `RTSPStreamStarted` |
| 2018 | `BatteryAlarm` | 9024 | `MLMApplicationStarted` | 10002 | `RTSPStreamStopped` |
| 2019 | `PowerStatus` | 9025 | `MLMSleepModeTimeout` | 10003 | `ProcessAlgoBegin` |
| 2020 | `BatteryStatus` | 9026 | `MLMPoweroffMode` | 10004 | `ProcessAlgoEnd` |
| 2021 | `LowBattery` | 9027 | `MLMPingAck` | 10005 | `LogsReady` |
| 2022 | `CriticalBattery` | 9028 | `MLMVideoRecordEnd` | 10006 | `LogsDownloaded` |
| 2023 | `HeatWarning` | 9029 | `MLMClubImagesReady` | 10007 | `FileReady` |
| 2024 | `PowerOff` | 9030 | `MLMLogsReady` | 10008 | `RiffReady` |
| 2025 | `Sleep` | 9031 | `MLMLogsDownloaded` | 10009 | `FWUpgradeModeStatus` |
| 5000 | `StreamingStarted` | 9034 | `MLMCommandFailed` | 10010 | `SleepConfiguration` |
| 5001 | `BinaryBuffer` | 9035 | `MLMGSFrame` | 10012 | `ZMQConnectionDropped` |
| 7000 | `GetDataFinished` | 9036 | `MLMClubDataAlgoEnd` | 10013 | `ZMQConnectionRecovered` |
| 9000 | `MLMRTSPStreamStarted` | 9037 | `MLMConfigData` | 11003 | `HeartBeatSignal` |
| 9001 | `MLMRTSPStreamStopped` | 9038 | `MLMConfigChangeResult` |  |  |

### 6.2 Event Meaning

Several IDs can carry the same meaning, depending on firmware. Shot triggers carry no device timestamp; stamp them locally.

| Meaning | Events |
|---|---|
| Device disconnected | `2001` |
| Device state and battery | `2006` |
| Armed / disarmed | `2007` / `2008` |
| Low battery / critical battery / heat | `2021` / `2022` / `2023` |
| Power off / sleep | `2024` / `2025` |
| Camera stream started / stopped | `9000` / `9001` |
| Shot triggered, processing | `9004`, `9043` |
| Shot result | `9005`, `9044` |
| Club detected | `9008`, `9009` |
| Club data / dry swing | `9046` / `9047` |
| Swing video / RIFF / log file ready | `9012` / `9002` / `9030` (fetched via `:64646`) |
| Hitting area | `9053` |
| Ball alignment (no known use) | `9045` |

### 6.3 Value Enums

- **`DeviceParams.State`:** `Discoverable(0)`, `Connected(1)`, `Idle(2)`, `Disarmed(3)`, `Armed(4)`; `5` = triggered.
- **Camera IDs:** `0` = RS (ball/placement), `1` = GS (impact).
- **`BallType`:** `NO_BALL(-1)`, `PREMIUM(0)`, `RANGE(1)`, `CALLAWAY_CHROME_SOFT_X(2)`, `TITLEIST_PRO_V1(3)`, `TITLEIST_PRO_V1_X(4)`, `CALLAWAY_CHROME_TOUR(6)` (gap at `5`; send `6` as `2`).
- **`SessionType` (= the algo mode; `10008 SetSessionInfo` `SessionType`, the FW 3.x `4003 MLMSessionInfo` `AlgoMode`):** `Indoor`/`ST_Net` (`0`), `Outdoor`/`ST_Range` (`1`), `DrySwing`/`ST_DrySwing` (`2`), `Putting`/`ST_Putting` (`3`) — the same numbers in the V2 (FW 4.x) and V3 (FW 6) official apps (`rapsodo-golf/jadx defpackage/ad.java:22-26`: `Indoor(0) Outdoor(1) DrySwing(2) Putting(3)`; `mlm2pro/jadx V2ApiModels SessionType`: `ST_Net(0) ST_Range(1) ST_DrySwing(2) ST_Putting(3)`). The official apps send only Indoor/Outdoor in normal play; this connector sends `0`/`1` from the Tracking Mode setting (every other stored code maps to Indoor). There is no separate putting command: a unit-side putt is a normal shot whose result is flagged (see `strShotType` in §9).
- **`LogType`:** `RIFF(0)`, `FULL(1)`, `FULL_SIM(2)`.

---

## 7. LAN Ports, CurveZMQ, mDNS, KMS & CoAP Constants

### 7.1 FW `4.1.19` Live LAN Port Map (Probe-Verified)

| Port | Proto | State | Role |
|---|---|---|---|
| `22` | TCP | OPEN | SSH / SFTP (file transfer / logs) |
| `80` | TCP | OPEN | HTTP (device web endpoint) |
| `32501` (`0x7EF5`) | TCP | OPEN | CurveZMQ DEALER/ROUTER command/event channel |
| `53560` (`0xD138`) | TCP | OPEN | CurveZMQ server-key bootstrap (`CURVE_KEY_PORT`) |
| `64646` (`0xFC86`) | TCP | Native | `ZMQFileTransfer` chunked transfer channel (`65536B` download / `1048576B` upload) |
| `64660` (`0xFC94`) | TCP | Native | `CURVE_KEY_PORT_FILETRANS` |
| `5683` | UDP | OPEN | CoAP device auth (`GET /.well-known/core` -> ACK `4.04 Not Found`) |
| `5353` (`0x14E9`) | UDP | mDNS | Embedded mDNS/DNS-SD discovery |
| `443` / `554` / `8554` | TCP | CLOSED | TLS / RTSP (`ECONNREFUSED`) |
| `6024` / `6023` | TCP / UDP | CLOSED / NO REPLY | Legacy FW 3.x RHost (removed on FW `4.1.19`) |

### 7.2 CurveZMQ / ZMTP 3.0 & mDNS Constants (`src/launch_monitor/mlm2pro/curvezmq/`, `src/launch_monitor/mlm2pro/kms/`)

- **Constants:** reject-log debounce `2000 ms`, connection-dropped debounce `1500 ms`, `CURVE_KEY_PORT = 53560`, Z85 key buffer `41` B, `CURVE_KEY_PORT_FILETRANS = 64660`, file transfer port `64646`.
- **Bootstrap `:53560`:** plain ZMTP `REQ` carrying a 100-char random ASCII mask; options `RCVTIMEO=2000`, `SNDTIMEO=2000`, `LINGER=0`, `REQ_RELAXED=1`, `REQ_CORRELATE=1`, `HEARTBEAT_IVL=1000`, `HEARTBEAT_TIMEOUT=5000`; ~`10ms` settle after connect. Reply = 100B, 41B-stride repeated block (`[0..39]` Z85 server key, `[40]=0x00`); XOR `reply[i] ^ mask[i]` (`i<40`, period 41).
- **DEALER `:32501`:** single-frame messages (no empty delimiter; retry `EAGAIN` every `100ms`); socket options `RCVTIMEO=1000`, `SNDTIMEO=1000`, `LINGER=0`, `SNDHWM=200`, `RCVHWM=0`, `HEARTBEAT_IVL=1000`, `HEARTBEAT_TIMEOUT=5000`, `HEARTBEAT_TTL=5000`, `RECONNECT_IVL=100`, `RECONNECT_IVL_MAX=1000`, `TCP_KEEPALIVE=1`, `IDLE=1`, `INTVL=1`, `CNT=3`, `HANDSHAKE_IVL=10000`. Sentinels: `PIPIPI_DR` (connect), `POPOPO` (disconnect). The device rejects a legacy `PIPIPI` connect.
- **Raw ZMTP 3.0 & RFC 26 CURVE framing (`src/launch_monitor/mlm2pro/kms/zmtp_key.rs`, `src/launch_monitor/mlm2pro/curvezmq/`):** Strip 1B command-name length octet (`0x05`) before `"READY"`/`"ERROR"`; long-form frames (`flags & 0x02`) use 8B BE `u64` length. `INITIATE` `VOUCH` box sealed with `(S', c)` over `C'(32) || S(32)`, nonce `VOUCH---` + 16 random bytes. Every `MESSAGE` box plaintext = `1B flags (0x00 data / 0x01 MORE / 0x04 COMMAND) || payload`; `PING`/`PONG` MUST prefix `0x04` before `\x04PING`/`\x04PONG`.
- **mDNS:** service `_RapsodoDevice.local.`; browse query (**46B**): `000000000001000000000000095f7365727669636573075f646e732d7364045f756470056c6f63616c00000c8001` (txid `0000`, flags `0000`, QDCOUNT `0001`, AN/NS/AR `0000`, QNAME `_services._dns-sd._udp.local.`, QTYPE `000c` PTR, QCLASS `8001` IN|QU). Instance names are `MLM2-<SERIAL>`.

### 7.3 KMS Endpoints, Credential Cache & CoAP `:5683`

KMS base URL: `KMS_BASE_URL` in `src/launch_monitor/mlm2pro/kms/cloud.rs` (timeouts: connect `30s`, read `60s`, write `60s`).

| # | Method & Path | Request Wire JSON | Auth Header | Response Wire JSON |
|---|---|---|---|---|
| 1 | `POST /auth` | `{"partnerID","apiKey","secretKey"}` | — | `{"token":"<173-char JWT>"}` |
| 2 | `POST /api/v1/kms/partner/device` | `{"serialNumber"}` | `Bearer <token>` | `{"partnerID","serialNumber","dh.Data","commKey"}` (44-char commKey, 1744/1748-char `dh.Data`) |
| 3 | `POST /api/v1/kms/partner/device/session` | `{"serialNumber"}` | `Bearer <token>` | `{"SessionKey","SessionSecret"}` (309/556 chars; the live sandbox also returns an ignorable extra `"SessionKeyStr"`) |

- **Credential cache:** per serial, store `commKey`, `sessionKey`, `sessionSecret`, `dhData` (`CachedKmsCredentials` in `src/settings.rs`, encrypted at rest). Persist after the device accepts `APIAuthenticate`; use the cache as offline fallback.
- **CoAP UDP `:5683`:** RFC 7252 CON POST (header `0x40`, code `0x02`, `Uri-Path`, `0xFF` marker, no DTLS, `15s` timeout):
  - `POST /cert` payload `partner;<partnerId>` — any non-null reply = OK (live FW `4.1.19` returns 178B ephemeral ECDSA P-256 PEM pubkey).
  - `POST /dh` payload `<clientPublicKey>;<dhData>;<partnerId>` — reply must equal `"ok"`. Pass the 44-char Base64 KMS `commKey` as `<clientPublicKey>` (misnomer; live tests also observed `"ok"` with a 40-char Z85 pubkey).
- **Other:** `mlm.rapsodo.com` (3rd-party token API, §2.1). AP-mode gateway IP: `192.168.35.1`.

---

## 8. Master Timing, Timeout & Retry Table

| Constant / Operation | Value |
|---|---|
| BLE activation timeout | `15000 ms` |
| Wi-Fi scan auto-stop max / min | `30 s` / `1 s` |
| GATT connect request (outer) | `30000 ms` |
| Delay between 113B credentials and CLIENT switch | `200 ms` |
| Serial (comm key) read | `20000 ms` |
| BLE disconnect | `5000 ms` |
| Encryption wait | `15000 ms` |
| MTU | `517` (device also initiates on iOS) |
| AP credentials / IP address reads | `10000 ms` |
| Settle after sending encryption key | `1000 ms` (legacy `200 ms`) |
| AP-mode poll step | `2000 ms` (budget `120 s`) |
| Connect network / connect LAN / BLE scan / TCP scan / TCP connect | `60 s` (BLE scan default `120 s`) |
| Wi-Fi connection | `45000 ms` |
| BLE connection / BLE authentication | `15000 ms` / `30000 ms` |
| Post-activation grace delay | `2000 ms` |
| KMS connect / read / write | `30 s` / `60 s` / `60 s` |
| CoAP reply timeout / DH upload retries | `15 s` / `10` attempts × `1 s` (+ `1 s` post-success delay) |
| Command retries & busy back-off | max `3` attempts, `1000 ms` sleep on busy |
| Connect pacing before `4029` | `1.0 s` after `6000` + `0.5 s` (total `1.5 s`); `4029` wait `5000 ms` |
| Command reply windows | `10001/10009/10010`: `15 s`; `10002/10003/10004/10005/10012`: `10 s` |
| FW `4.1.19` `EndSession` -> `POPOPO` wait | `~1 s` |
| Legacy RHost `KeepAlive` (`5004`) / timeout | `2.0 s` / `6.0 s` |

---

## 9. JSON & Binary Wire Schemas

- **FW 4.x ZMQ Command Envelope:**
  `{"CommandName":"APICommand::<Name>","CommandID":<u16>,"CommandNumber":<n>,"IsEncrypted":<bool>,"Data":<obj|b64_str>}`.
  Empty input is sent as `{}`. When `IsEncrypted==0`: `Data` is embedded as a JSON value. When `IsEncrypted==1`: `Data` is a Base64 JSON string (pre-encrypted by the sender).
- **FW 4.x ZMQ Event Envelope (live-verified):**
  `{"Data":{...,"evtID":<n>},"DeviceID":0,"EventID":<APIEvent>,"EventName":"APIEvent::<Name>","EventNumber":<monotonic_n>,"IsEncrypted":<bool>}`.
- **Replies:** the device answers wire commands **only** with `APIEvent::*` frames. A reply `Status`, where present, is `0`=ok, `8`=busy, `-1`=error.
- **Key Command Payloads (PascalCase wire keys):**
  - `SyncSystemTime` (`6000`, PT): `{"year":<full year>,"month":<1..12>,"day":<1..31>,"hour":<0..23>,"minute":<0..59>,"second":<0..59>}`.
  - `GetCommunicationKey` (`4029`, PT): `{"PartnerId":"<pid>"}` (empty `Data` draws total silence).
  - `APIAuthenticate` (`10001`): `{"PartnerId","ApiKey","SecretKey"}` (`ApiKey`=session key, `SecretKey`=session secret).
  - `SetSessionInfo` (`10008`): `{"BallType","SessionType","Barometer":f32,"Temperature":f32,"Handedness"}`. `SessionType` is the algo mode (§6.3): Indoor `0` / Outdoor `1` / DrySwing `2` / Putting `3`; this connector sends `0`/`1`.
  - `SetGolfClubType` (`10021`): `{"ClubType":"<code>"}` — the club code is **text** on both V2 and V3 (e.g. `"DR"`, `"7I"`; the putter is `"PT"`). The official FW 6 app normalises a lower-case `"pt"` to `"PT"` (`rapsodo-golf/jadx ConnectionManagerKt.checkPutter`).
  - `ConfigureSleep` (`10011`): `{"SleepSec","TurnOffSec"}` (check the order by reading it back with `10012`).
  - `StartCameraStream`/`StopCameraStream` (`10009`/`10010`): `{"CameraId":<0|1>}`.
  - `Connections` (inside device params): `{"arm":Integer,"ble3rd":Integer}`.
- **Shot / Ball / DrySwing Models (PascalCase wire keys):**
  - `ShotParametersData` (25 fields): `Apex, AttackAngle, BackSpin, BallSpeed, Carry, CarryTotal, ClubAoA, ClubPath, ClubSpeed, ClubType, DecentAngle, Finished, LaunchAngle, LaunchDirection, Rolling, SideCarry, SideSpin, SpinAxis, SpinRate, TraceLastIndex, TraceLastTime, TracePolyCoeffsBackSpin, TracePolyCoeffsUV, TracePolyCoeffsXYZ, ValidShotParams`.
  - **Putt flag:** a shot result may also carry `ShotType` (int) and `strShotType` (text); `strShotType` equal to `"PUTTING"` (case-insensitive — the official app's `isPutting()`, `rapsodo-golf/jadx V2Events.java:1697-1699`, constant `ModelsKt.SHOT_TYPE_NAME_PUTTING = "PUTTING"`) marks the shot as a putt. There is no separate putting command: a putt is a normal shot with the putter's club, flagged this way.
  - Derived values: smash factor = `BallSpeed / ClubSpeed` (`0` when club speed is `0`); trace times are `t[i] = i * TraceLastTime / TraceLastIndex`; use a shot only when `ValidShotParams`. `ClubSpeed`/`BallSpeed` are **m/s** (validity `<67.0` / `<100.0`; mph = `* 2.2375`).
  - `DrySwingParameters`: `{"ClubSpeed","ValidDrySwingParams"}`.
  - `ClubDataParameters`: `{"AttackAngle","ClubPath","ClubDataEstType"}`; camera started: `{"CameraId","Fps","Height","Url","Width"}`; swing video: `{"FileName","Fps","ShotFrame"}`; RIFF/log file: `{"FileName"}`; detected club: `{"ClubType"}`.
  - Ball position (`9053`, 36 fields): 34 `int` coords (`x1, x2, rx1..rx4, ry1..ry4, narrowrx1..4, narrowry1..4, gsNarrowrx1..4, gsNarrowry1..4, gsrx1..4, gsry1..4`) + `tiltAngleStatus:String`, `tiltAngleStatusScore:Double`.
- **Live-Verified FW `4.1.19` Event Payloads:**
  - `9040 GetCommunicationKeyResult`: `{"Data":{"CommKey":"<44-char>","evtID":9040},"DeviceID":0,"EventID":9040,"EventName":"APIEvent::GetCommunicationKeyResult","EventNumber":<n>,"IsEncrypted":false}` (test unit returned `Z`×43+`=`).
  - `9039 APIAuthenticationResult`: `{"Capabilities":["Rapsodo","ShotData","SpinData","ClubData","DrySwing","Putting","ImpactVideo","ImpactStream","SwingVideo","SwingStream","Trace3D","Trace2D","TraceBackSpin"],"Device":"<SERIAL>","Domain":"Golf","EMail":"","ExpiresAt":"2027-01-01","IsSandbox":false,"PartnerID":"<36-char UUID>","PartnerName":"Rapsodo","Profile":"Regular","Type":"","Version":"","evtID":9039}`.
  - `2006 DeviceParams` (~2s): `{"BatteryStatus":{"IsCharging":0,"Level":<0-2>,"Percentage":<0-100>,"Voltage":<f>},"FwVersion":"4.1.19","RemainingShots":<i>,"Serial":"<SERIAL>","State":<0-4>,"Temperature":{"BatteryTemp":<f>,"CpuTemp":<f>,"NpuTemp":<f>},"evtID":2006}`.
  - `9053 HittingAreaData` (~1–2 Hz): `rx1..4/ry1..4`, `narrowrx*/narrowry*`, `gsrx*/gsry*/gsNarrowrx*/gsNarrowry*`, `isDevicePlaced:bool`, `tiltAngleStatus`, `tiltAngleStatusScore:f`, `tiltMaxLineY`, `tiltMinLineY`, `x1/y1/x2/y2`.
  - `10010 SleepConfiguration`: `{"SleepSec":300,"TurnOffSec":600}`.
- **File transfer messages:**
  - `InitFileTransfer`, `RequestChunk`, `ChunkInfo`, `DownloadFileCommandData`; fields `chunk_count`, `chunk_index`, `chunkSize`, `chunk_size`, `ident`.

---

## 10. Legacy RHost Protocol (FW 3.x — Dead on FW `4.1.19`)

Applies to FW `3.x` only.
- **Transport:** UDP `6023` broadcast `DiscoverNetworkDevices` (`1000`) -> unicast `ConfirmClientConnection` (`5000`) -> persistent TCP `6024`. `KeepAlive` (`5004`, empty data) every `2.0s`, `6.0s` timeout.
- **Framing:** 16B ASCII header `RAPGJSON%08X` (UTF-8 JSON, uppercase hex len) or `RAPGCHAR%08X` (binary). TX `{"CommandName","CommandID","CommandNumber","Data":{"rapsodokey":"<b64(AES-256-CBC(json, ble_session_key, NATIVE_IV))>"}}` (empty data -> `{}`; cmd `4024` unencrypted); RX `{"EventName","EventID","Data":{"rapsodokey":...}}`.
- **3rd-Party Auth Token Provisioning (over TCP `6024`, not BLE):** Fetch cloud token `{id, token, expireDate}` -> `MLMSetAvailableSimPartners` (`4012`, `{"PartnerIds":[<i32>,...]}`) -> ack `9023` -> `MLMSetTokenSimPartner` (`4011`, `{"TokenPartner":<i64>,"UserId":<i32>,"PartnerId":<i32>}`) -> ack `9022`.
- **Legacy Payloads & Video:** `4003` `MLMSessionInfo` `{"AlgoMode":<0..3>,"BallType":<int>,"Barometer":<f64>,"Temperature":<f64>,"Handiness":<0=L,1=R>}`; `4004` `MLMClubInfo` `{"Club":"<code, e.g. D>"}`; `4018` `MLMQuickConnect` `{"IpAddress":"<ip>"}`; `4023` `MLMGSStreamEnable` `{"enable":0|1}` or `{"enable":1,"fps":<int>,"type":<int>}` (streams `RAPGCHAR%08X` `GsFrameId` buffers: JPEG FW `>3.8.8`, raw grayscale older, rotated 270°); `4000`->`9000` RTSP `url`; `9005` `ShotSummary` (`ClubSpeed`, `BallSpeed`, `SmashFactor`, `LaunchDirection`, `LaunchAngle`, `SpinRate`, `SpinAxis`, `BackSpin`, `SideSpin`, `Carry`, `CarryTotal`, `SideCarry`, `Apex`, `DecentAngle`, `Club`, `ShotType`, `CreatedAt`, `EstimationType`, `TraceStartingFrame`, `TraceT`, `TraceUV`, `TraceXYZ`, `NumberOfObservations`, `PixelErrorPerObservation`, `Rolling`, `golfInitDist`, `golfResultStatus`, `initBallX`, `initBallY`, `rollStartXZEndXZ`, `vx`, `vy`, `vz`; validity `ClubSpeed<67.0`, `BallSpeed<100.0` confirms **m/s** -> mph `* 2.2375` / `2.23694`); `9036` `ClubDataSummary` (`AttackAngle`, `ClubPath`, `ClubSpeed`, `CreatedAt`); shot video/RIF: older FW SFTP `:22` via `9012`/`9002` `path`, FW `3.8.61+` ~13 MB `768x720` HEVC (`hvc1`) directly over TCP `6024`.
- **FW 3.x vs. FW 4.x ID split:** FW 3.x uses `2003=ArmDevice`, `2004=DisarmDevice`, `4003=MLMSessionInfo`, `5002=SimulateTrigger`, `6000=SetSystemTime`; FW 4.x replaces these with `10004=ArmDevice`, `10005=DisarmDevice`, `10008=SetSessionInfo`, `10020=SimulateTrigger`, `6000=SyncSystemTime`. All shared IDs (`1000, 1002, 1003, 4000, 4001, 4004, 4011, 4012, 4016, 4018, 4023, 5000, 5004`, events `2000, 2001, 2004, 2006, 2007, 2008, 9000`–`9036`) match.
