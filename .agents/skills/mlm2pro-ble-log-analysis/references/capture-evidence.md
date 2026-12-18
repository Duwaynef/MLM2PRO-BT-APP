# iOS Sysdiagnose `.pklg` Capture Evidence & CLI Cookbook

Source capture: `<captures>/logs/Bluetooth/bluetoothd-hci-latest.pklg` (17,011 HCI frames, 379 ATT frames, 3 MLM2PRO activation sessions on FW `4.1.19`). Cross-links: [02-prereqs-ble-and-wifi-join.md](../../mlm2pro-protocol/references/02-prereqs-ble-and-wifi-join.md) (protocol phases A–C), [01-constants-and-schemas.md](../../mlm2pro-protocol/references/01-constants-and-schemas.md) (GATT maps, crypto, schemas).

**Redaction & fidelity:** Device BD_ADDR NIC octets masked (vendor OUI `54:08:3b` = "LiandianComm" only, `Q9`). Decrypted personal SSIDs, LAN IPs, serials, and inner password ciphertexts are structurally redacted; all live-capture wire ciphertexts are replaced with `<REDACTED_*>` placeholders (byte lengths and structure preserved); handles, opcodes, UUIDs, frame numbers, and timestamps remain 100% verbatim with zero truncation.

---

## 1. CLI Extraction Cookbook (`<captures>/`)

```bash
# 1. Find MLM2PRO BLE connection handles & advertisements
tshark -r <captures>/logs/Bluetooth/bluetoothd-hci-latest.pklg \
  -Y 'btcommon.eir_ad.entry.device_name contains "MLM2" || bthci_evt.le_meta_subevent == 0x0a' \
  -T fields -e frame.number -e frame.time_relative -e bthci_evt.connection_handle -e bthci_evt.bd_addr -e btcommon.eir_ad.entry.device_name

# 2. Dump GATT reads, writes & notifications for a handle (e.g. 0x0050)
tshark -r <captures>/logs/Bluetooth/bluetoothd-hci-latest.pklg \
  -Y 'bthci_acl.chandle == 0x0050 && btatt && (btatt.opcode == 0x12 || btatt.opcode == 0x52 || btatt.opcode == 0x1b || btatt.opcode == 0x1d || btatt.opcode == 0x0a || btatt.opcode == 0x0b)' \
  -T fields -e frame.number -e frame.time_relative -e btatt.opcode -e btatt.handle -e btatt.value -e _ws.col.Info

# 3. Map handles (0x000c-0x0040) to 128-bit UUIDs from RAW btatt_raw bytes:
#    WARNING: tshark -V has an off-by-one bug in its synthetic [Characteristic UUID:] line!
#    Always decode raw opcode 0x09 entries ([decl:2LE][props:1][val:2LE][uuid:16LE reversed]) via -T json -x:
tshark -r <captures>/logs/Bluetooth/bluetoothd-hci-latest.pklg -Y 'frame.number == 3021' -T json -x

# 4. Decrypt BLE payloads (-nopad when verifying PKCS7 padding)
printf "<HEX>" | xxd -r -p | openssl enc -d -aes-256-cbc -nopad -K <KEY_HEX> -iv <IV_HEX> | xxd

# 5. Inspect Wi-Fi/video sockets (Wi-Fi MAC is typically BLE_MAC - 1) & VideoToolbox powerlogs
grep -nE "6024|32501|53560|MLM\." <captures>/logs/Networking/netstat.txt <captures>/logs/Networking/skywalk.txt
python3 -c 'import sqlite3; c=sqlite3.connect("file:<captures>/logs/powerlogs/<FILE>.PLSQL?mode=ro", uri=True); print(c.execute("SELECT timestamp,resWidth,resHeight,videoCodecType,numFramesDecoded FROM PLVideoAgent_EventBackward_VTSession WHERE BundleID=\"com.rapsodo.MLM2\" ORDER BY timestamp DESC LIMIT 10").fetchall())'
```

**Direction convention (`packetlogger.type`):** `0x02` = Sent (`S`, iPhone -> device), `0x03` = Recv (`R`, device -> iPhone). Both endpoints act as GATT client and server on one ACL link with overlapping handle ranges; always disambiguate by direction.

---

## 2. Session Overview & Opcode Counts

| Session / Conn | Frame Range | Time (s) | ATT Frames | Notes |
|---|---|---|---|---|
| `s1` (`0x0050`) | `f2958`–`f3222` | `63.249`–`82.423` | 123 | Full activation + Wi-Fi scan + 113B creds + mode switch + IP join + ApMode read |
| `s2` (`0x0042`) | `f11828`–`f12415` | `350.694`–`392.695` | 101 | Activation + Wi-Fi scan only; no `0x0024`/`0x0026` writes or `0x003d` read |
| `s3` (`0x004c`) | `f13556`–`f14019` | `441.658`–`459.812` | 123 | Full repeat of `s1` skeleton |

*(Remaining 32 of 379 ATT frames belong to non-MLM2PRO connection `0x0045`, `f207`–`f9229`.)*

Opcode counts `(0x0042 / 0x004c / 0x0050)`: `0x01 ErrorRsp` (5/6/6), `0x02 MTUReq` (1/1/1), `0x03 MTURsp` (1/1/1), `0x04 FindInfoReq` (12/16/16), `0x05 FindInfoRsp` (12/16/16), `0x08 ReadByTypeReq` (9/9/9), `0x09 ReadByTypeRsp` (7/7/7), `0x0a ReadReq` (10/11/11), `0x0b ReadRsp` (10/11/11), `0x10 ReadByGroupTypeReq` (9/9/9), `0x11 ReadByGroupTypeRsp` (6/6/6), `0x12 WriteReq` (6/12/12), `0x13 WriteRsp` (6/11/11), `0x1b Notification` (7/7/7).

---

## 3. FW `4.1.19` GATT Declaration Table (`f3021`, 21 Characteristics) & iPhone DB UUIDs

Service `DAF9B2A4-E4DB-4BE4-816D-298A050F25CD` (`0x000a`–`0x0041`, raw `f2979`/`f11917`/`f13572`: `11140a004100cd250f058a296d81e44bdbe4a4b2f9da`). Source: raw `btatt_raw` bytes of `f3021` (`t=63.794s`, reply to `f3014`; byte-identical in `f11956`/`f13682`, `entry_len=21`, 21 entries). **`4c7b68c6-100e-4d1f-b33a-2ef276a7ef6c` (`DevConnStatus`) is PRESENT at `0x0040` (`Q7`/`Q10`; `tshark -V` displays it one row off).**

| Decl | Value | Props | Characteristic UUID (Raw `btatt_raw` LE Reversed) | Role (`src/launch_monitor/mlm2pro/native_ble/gatt.rs`, `src/launch_monitor/mlm2pro/bluetooth.rs`) | Raw Wire LE UUID (`btatt.uuid128`) | CCC |
|---|---|---|---|---|---|---|
| `0x000b` | `0x000c` | `0x1a` R/W/N | `ef6a028e-f78b-47a4-b56c-dda6dae85cbf` | 3rd-party `HEARTBEAT` | `bf5ce8daa6dd6cb5a4478bf78e026aef` | — |
| `0x000e` | `0x000f` | `0x08` W | `b1e9ce5b-48c8-4a28-89dd-12ffd779f5e1` | 3rd-party `AUTH_REQUEST` | `e1f579d7ff12dd89284ac8485bcee9b1` | — |
| `0x0010` | `0x0011` | `0x10` N | `02e525fd-7960-4ef0-bfb7-de0f514518ff` | 3rd-party `EVENTS` | `ff1845510fdeb7bff04e6079fd25e502` | — |
| `0x0013` | `0x0014` | `0x10` N | `76830bce-b9a7-4f69-aeaa-fd5b9f6b0965` | 3rd-party `MEASUREMENT` | `65096b9f5bfdaaae694fa7b9ce0b8376` | — |
| `0x0016` | `0x0017` | `0x10` N | `cfbbcb0d-7121-4bc2-bf54-8284166d61f0` | 3rd-party `WRITE_RESPONSE` | `f0616d16848254bfc24b21710dcbbbcf` | — |
| `0x0019` | `0x001a` | `0x08` W | `1ea0fa51-1649-4603-9c5f-59c940323471` | 3rd-party `COMMAND` | `71343240c9595f9c0346491651faa01e` | — |
| `0x001b` | `0x001c` | `0x08` W | `df5990cf-47fb-4115-8fdd-40061d40af84` | 3rd-party `CONFIGURE` | `84af401d0640dd8f1541fb47cf9059df` | — |
| `0x001d` | `0x001e` | `0x08` W | `3759f61e-c673-47b6-ab4f-c80fe8b23839` | 3rd-party (unused) | `3938b2e80fc84fabb64773c61ef65937` | — |
| `0x001f` | `0x0020` | `0x08` W | `f3e06560-713e-4559-a541-4ad3c17bd09c` | `ENCRYPTION` | `9cd07bc1d34a41a559453e716065e0f3` | — |
| `0x0021` | `0x0022` | `0x08` W | `accbabba-0040-4c9e-9e04-dc3e4c7e92e4` | `AUTHENTICATION` | `e4927e4c3edc049e9e4c4000baabcbac` | — |
| `0x0023` | `0x0024` | `0x08` W | `5e1744e9-1abe-48ad-8cec-9e481d9c3827` | `CONNECT_NETWORK` | `27389c1d489eec8cad48be1ae944175e` | — |
| `0x0025` | `0x0026` | `0x08` W | `d49e2cf2-1992-4c0e-a890-685b9bb27a1d` | `CHANGE_DEV_CONN` | `1d7ab29b5b6890a80e4c9219f22c9ed4` | — |
| `0x0027` | `0x0028` | `0x1a` R/W/N | `36f2c9ae-2384-4fd6-a2f2-9720b0d0c8be` | `AVAILABLE_NETWORKS` | `bec8d0b02097f2a2d64f8423aec9f236` | `0x0029` |
| `0x002a` | `0x002b` | `0x12` R/N | `3e428ebf-31d1-45c7-9ad7-3b03f0cfaff4` | SignalStrength | `f4afcff0033bd79ac745d131bf8e423e` | — |
| `0x002d` | `0x002e` | `0x12` R/N | `99733ec3-59ce-4913-ba9b-9df32d123b4c` | Unused | `4c3b122df39d9bba1349ce59c33e7399` | — |
| `0x0030` | `0x0031` | `0x12` R/N | `1115eb30-16dc-4fb6-8d0f-0012a4e1f741` | `INFO_ALERTS` | `41f7e1a412000f8db64fdc1630eb1511` | — |
| `0x0033` | `0x0034` | `0x12` R/N | `7a49abf2-8747-4f7f-9aaa-2398d0d5826a` | `CLIENT_IP_ADDRESS` | `6a82d5d09823aa9a7f4f4787f2ab497a` | `0x0035` |
| `0x0036` | `0x0037` | `0x12` R/N | `62030e19-e702-4fa7-8d18-c9903af84875` | `VERSIONS_AND_BATTERY` | `7548f83a90c9188da74f02e7190e0362` | — |
| `0x0039` | `0x003a` | `0x1a` R/W/N | `e7bfa27a-edcc-40e9-b9f3-0da9b0bd2638` | `SERIAL_NUMBER` (comm key) | `3826bdb0a90df3b9e940cced7aa2bfe7` | `0x003b` |
| `0x003c` | `0x003d` | `0x12` R/N | `9d448324-19d9-4858-99ea-4e1f72d676a8` | `AP_MODE` | `a876d6721f4eea995848d9192483449d` | — |
| `0x003f` | `0x0040` | `0x12` R/N | `4c7b68c6-100e-4d1f-b33a-2ef276a7ef6c` | `DEV_CONN_STATUS` | `6cefa776f22e3ab31f4d0e10c6687b4c` | `0x0041` |

**iPhone GATT Server DB probed by device (`Q8`, `dev-as-client` Recv requests):**
- Standard services: Generic Attribute `0x1801` (`0x0006`–`0x0009`), Device Information `0x180a` (`0x000a`–`0x000e`), Current Time `0x1805` (`0x003d`–`0x0042`); device reads Device Name (`0x0003` -> `"iPhone"`), Appearance (`0x0005` -> `64`), Characteristic Extended Properties (`0x0032`/`0x0037`/`0x0046`/`0x0050`/`0x0054`/`0x0058` -> `0x0001`), and writes `0x0009` Indicate `0x0002`.
- Raw LE service UUIDs in `ReadByGroupTypeRsp`: `0x0034`–`0x0038` `ae045ddc-43d3-9093-4245-6749e080a49f` (`9fa480e0-4967-4542-9390-d343dc5d04ae`); `0x004d`–`0x0058` `dcf855ad-02c5-f48e-3a43-360f2b50d389` (`89d3502b-0f36-433a-8ef4-c502ad55f8dc`).
- Resolved iPhone service/char pairs (`f3028`, `f3039`):
  - `7905f431-b5ce-4e99-a40f-4b1e122d00d0` (ANCS) / `69d1d8f3-45e1-49a8-9821-9bbdfdaad9d9` (`0x0045`), `9fbf120d-6301-42d9-8c58-25e699a21dbd` (`0x0048`), `22eac6e9-24d6-4bb5-be44-b36ace7c7bfb` (`0x004b`)
  - `89d3502b-0f36-433a-8ef4-c502ad55f8dc` (AMS) / `9b3c81d8-57b1-4a8a-b8df-0e56f7ca51c2` (`0x004f`), `2f7cabce-808d-411f-9a0c-bb92ba96c102` (`0x0053`), `c6b2f38c-23ab-46d8-a6ab-a3a870bbd5d7` (`0x0057`)
  - `9fa480e0-4967-4542-9390-d343dc5d04ae` / `af0badb1-5b99-43cd-917a-a77bc549e3cc` (`0x0036`)
  - `d0611e78-bbb4-4591-a5f8-487910ae4366` (Continuity) / `8667556c-9a37-4c91-84ed-54ee27d90049` (`0x0031`, CEP `0x0032` -> `0x0001`)

---

## 4. Deduplicated Wire Payload Registry (`P01`–`P26`, Ciphertext Redacted, 45/45 Verified)

Identical CTs across sessions result from iOS using the same fixed placeholder session key (`name-tail || 30×20 || NATIVE_KEY_SUFFIX`, 8B constant in `src/launch_monitor/mlm2pro/native_crypto.rs`) and static IV (`NATIVE_IV`, REDACTED) with identical plaintexts. Shared CBC prefixes: `P10`/`P14`/`P23` share first 16B `<REDACTED_SHARED_PREFIX_A>`; `P11`/`P15`/`P24` share `<REDACTED_SHARED_PREFIX_B>`; `P17`/`P26` share first 32B `<REDACTED_SHARED_PREFIX_C>` (same SSID block).

| ID | Len | Frames | Wire Payload (plaintext verbatim; ciphertext redacted) |
|---|---|---|---|
| `P01` | 8B | `f3022`, `f11957`, `f13683` | `726170736f646f00` |
| `P02` | 33B | `f11977` (s2) | `<REDACTED_33B_KEYEX_CIPHERTEXT>` |
| `P03` | 32B | `f3221`, `f11987`, `f14017` | `<REDACTED_32B_DEVCONN_CIPHERTEXT>` |
| `P04` | 48B | `f3044`, `f11989`, `f13786` | `<REDACTED_48B_SERIAL2_CIPHERTEXT>` |
| `P05` | 48B | `f3081`, `f11994`, `f12023`, `f13791`, `f13821` | `<REDACTED_48B_SERIAL_CIPHERTEXT>` |
| `P06` | 20B | `f12029`, `f13827` | `010b040113470000000000000000000000000000` |
| `P07` | 16B | `f3138`, `f12285`, `f13878` | `<REDACTED_16B_SCAN_TRIGGER_CIPHERTEXT>` |
| `P08` | 32B | `f3151`, `f12324`, `f13784` | `<REDACTED_32B_DEVCONN_CIPHERTEXT>` |
| `P09` | 32B | `f3152`, `f12325` | `<REDACTED_32B_CLIENTIP_CIPHERTEXT>` |
| `P10` | 144B | `f12331` (s2) | `<REDACTED_144B_SCAN_CHUNK_CIPHERTEXT>` |
| `P11` | 144B | `f12412` (s2) | `<REDACTED_144B_SCAN_CHUNK_CIPHERTEXT>` |
| `P12` | 32B | `f12415` (s2) | `<REDACTED_32B_SCAN_TAIL_CIPHERTEXT>` |
| `P13` | 33B | `f13755` (s3) | `<REDACTED_33B_KEYEX_CIPHERTEXT>` |
| `P14` | 144B | `f13900` (s3) | `<REDACTED_144B_SCAN_CHUNK_CIPHERTEXT>` |
| `P15` | 144B | `f13902` (s3) | `<REDACTED_144B_SCAN_CHUNK_CIPHERTEXT>` |
| `P16` | 80B | `f13903` (s3) | `<REDACTED_80B_SCAN_CHUNK_CIPHERTEXT>` |
| `P17` | 128B | `f13990` (s3) | `<REDACTED_113B_WIFI_CREDS_CIPHERTEXT>` |
| `P18` | 16B | `f3171`, `f13992` | `<REDACTED_16B_MODE_SWITCH_CIPHERTEXT>` |
| `P19` | 32B | `f3220`, `f14018` | `<REDACTED_32B_CLIENTIP_CIPHERTEXT>` |
| `P20` | 112B | `f3222`, `f14019` | `<REDACTED_96B_APMODE_CREDS_CIPHERTEXT>` |
| `P21` | 33B | `f3032` (s1) | `<REDACTED_33B_KEYEX_CIPHERTEXT>` |
| `P22` | 20B | `f3087` (s1) | `010b0401134c0000000000000000000000000000` |
| `P23` | 144B | `f3160` (s1) | `<REDACTED_144B_SCAN_CHUNK_CIPHERTEXT>` |
| `P24` | 144B | `f3161` (s1) | `<REDACTED_144B_SCAN_CHUNK_CIPHERTEXT>` |
| `P25` | 80B | `f3162` (s1) | `<REDACTED_80B_SCAN_CHUNK_CIPHERTEXT>` |
| `P26` | 128B | `f3169` (s1) | `<REDACTED_113B_WIFI_CREDS_CIPHERTEXT>` |

---

## 5. Aligned 3-Session MLM2PRO Wire Trace

| Step | Dir / Op / Handle | `s1 (0x0050)` `f# @t(s)` | `s2 (0x0042)` `f# @t(s)` | `s3 (0x004c)` `f# @t(s)` | Payload / Detail |
|---|---|---|---|---|---|
| 1. MTU exchange | `R MTUReq -> S MTURsp` | `f2958@63.249 -> f2968@63.310` | `f11828@350.694 -> f11864@350.754` | `f13556@441.658 -> f13560@441.689` | Device-initiated `517 <-> 517` (`Q5`) |
| 2. Service disc (`0x1801`) | `S ReadByGrp -> R Rsp` | `f2969@63.317 -> f2973@63.368` | `f11870@350.761 -> f11904@350.813` | `f13561@441.695 -> f13565@441.747` | `0x0006..0x0009` `0x1801` |
| 3. Service disc (`MLM2`) | `S ReadByGrp -> R Rsp` | `f2974@63.368 -> f2979@63.429` | `f11907@350.813 -> f11917@350.872` | `f13566@441.748 -> f13572@441.807` | `0x000a..0x0041` `DAF9B2A4-E4DB-4BE4-816D-298A050F25CD` |
| 4. Service disc end | `S ReadByGrp -> R Err 0x0a` | `f2980@63.429 -> f2987@63.488` | `f11918@350.872 -> f11923@350.932` | `f13573@441.807 -> f13578@441.870` | `0x0042-0xffff` AttrNotFound |
| 5. Service-Changed CCC | `S ReadByType/FindInfo/Write 0x0009` | `f2988->f2993, f2994->f3001, f3004@63.640->f3009` | `f11926->f11931, f11932->f11937, f11938@351.054->f11943` | `f13581->f13585, f13587->f13592, f13593@442.019->f13598` | `cfg=0x0002(Indicate)` |
| 6. Char declaration table | `S ReadByType -> R Rsp` | `f3014@63.730 -> f3021@63.794` | `f11948@351.117 -> f11956@351.205` | `f13603@442.110 -> f13682@442.379` | 21 declarations (§3) |
| 7. Auth marker | `S Write 0x0022 -> R Rsp` | `f3022@63.799 -> f3031@63.938` | `f11957@351.208 -> f11976@351.535` | `f13683@442.382 -> f13752@442.531` | `P01` (`"rapsodo\0"`, `Authentication`) |
| 8. Key exchange (33B) | `S Write 0x0020 -> R Rsp` | `f3032@63.939 -> f3043@64.088` | `f11977@351.536 -> f11988@351.684` | `f13755@442.532 -> f13785@442.680` | s1 `P21` / s2 `P02` / s3 `P13` (`30`×20) |
| 9. Early `0x0040` notif | `R Notif 0x0040` | — | `f11987@351.683` (`P03`) | `f13784@442.680` (`P08`) | `DevConnStatus` |
| 10. Serial2 token (48B) | `S Write 0x003a -> R Rsp` | `f3044@64.089 -> f3049@64.149` | `f11989@351.686 -> f11995@351.744` | `f13786@442.681 -> f13792@442.741` | `P04` (encrypted `serial2_<STATIC_PARTNER_ID>`, 44B PT) |
| 11. `0x003a` notif | `R Notif 0x003a` | — | `f11994@351.744` (`P05`) | `f13791@442.741` (`P05`) | Same 48B as step 12 read rsp |
| 12. Read `0x003a` | `S Read 0x003a -> R Rsp` | `f3076@64.604 -> f3081@64.659` | `f12018@352.206 -> f12023@352.254` | `f13816@443.214 -> f13821@443.249` | `P05` (`Z`×43+`=`) |
| 13. Read `0x0037` | `S Read 0x0037 -> R Rsp` | `f3082@64.660 -> f3087@64.749` (`P22`) | `f12024@352.255 -> f12029@352.314` (`P06`) | `f13822@443.250 -> f13827@443.309` (`P06`) | Plaintext 20B `VersionsAndBattery`: HW `1.11`, FW `4.1.19`, batt `76%` (`0x4c`) / `71%` (`0x47`), `isBpDevice=false` |
| 14. Enable CCCs (4×) | `S FindInfo/Write 0x0041,29,35,3b` | `f3088/f3093/f3094/f3099`, `f3100/f3105/f3106/f3111`, `f3112/f3117/f3118/f3123`, `f3124/f3127/f3128/f3136` (`64.753-65.259`) | — (skipped in s2) | `f13828/f13833/f13834/f13840`, `f13841/f13847/f13848/f13853`, `f13854/f13859/f13860/f13865`, `f13866/f13871/f13872/f13877` (`443.310-443.851`) | `cfg=0x0001(Notify)` on `DevConnStatus`, `AvailableNetworks`, `ClientIpAddress`, `SerialNumber` |
| 15. Dev->iPhone `0x0009` | `R Write 0x0009 -> S Rsp` | `f3129@65.199 -> f3130@65.200` | `f12044@352.613 -> f12045@352.614` | `f13874@443.818 -> f13875@443.818` | `cfg=0x0002(Indicate)` |
| 16. Wi-Fi scan trigger | `S Write 0x0028 -> R Rsp` | `f3138@65.259 -> f3144@65.319` | `f12285@386.698 -> f12290@386.815` | `f13878@443.851 -> f13883@443.911` | `P07` (encrypted `"scan1\0"`) |
| 17. GAP char read | `S ReadByType 0x0001-0x0005` | `f3149@66.457 -> f3150@66.519` | `f12056@353.905 -> f12057@353.962` | `f13891@445.888 -> f13892@445.948` | GAP Device Name (`MLM2-<REDACTED>`, 17B) |
| 18. Pre-join status notifs | `R Notif 0x0040`, `0x0034` | `f3151@66.609` (`P08`), `f3152@66.610` (`P09`) | `f12324@388.046` (`P08`), `f12325@388.075` (`P09`) | — | `02 02`+18×`00` transient + `0.0.0.0` status `01` |
| 19. Scan chunks (3×) | `R Notif 0x0028` | `f3160@70.660` (`P23`), `f3161@70.930` (`P24`), `f3162@71.229` (`P25`) | `f12331@392.096` (`P10`), `f12412@392.396` (`P11`), `f12415@392.695` (`P12`) | `f13900@448.409` (`P14`), `f13902@448.709` (`P15`), `f13903@449.008` (`P16`) | `144/144/80B` (`s2` final `32B`) |
| 20. Wi-Fi creds (128B) | `S Write 0x0024 -> R Rsp` | `f3169@75.121 -> f3170@75.160` (`P26`) | — | `f13990@452.892 -> f13991@452.938` (`P17`) | Encrypted 113B creds -> OK |
| 21. Mode switch (16B) | `S Write 0x0026 -> R Err 0x0e` | `f3171@75.160 -> f3184@80.199` (`P18`) | — | `f13992@452.939 -> f14011@457.978` (`P18`) | Encrypted `[01 00]` -> normal `0x0e` `+5.04s` |
| 22. Read `0x003d` req | `S Read 0x003d` | `f3185@80.200` | — | `f14012@457.979` | `ApMode` read; answered at step 24 |
| 23. Join-complete notifs | `R Notif 0x0034` & `0x0040` | `f3220@82.420` (`P19`), `f3221@82.421` (`P03`) | — | `f14017@459.809` (`P03`), `f14018@459.810` (`P19`) | Valid LAN IP (`+7.30s`) + CLIENT `01 02`+18×`00` |
| 24. Read `0x003d` rsp | `R ReadRsp 0x003d` | `f3222@82.423` (`P20`) | — | `f14019@459.812` (`P20`) | 112B CT -> 96B `ApMode` creds |

**Device-as-client iPhone-DB probe frames (interleaved Recv requests -> Sent replies; GroupType ranges `0x0001-0xffff`, `0x000f-0xffff`, `0x0039-0xffff`, `0x0043-0xffff`, `0x0059-0xffff`; ReadByType end `0x0057-0x0058`; FindInfo handles `0x0009`, `0x0032-0x0033`, `0x0037-0x0038`, `0x003c`, `0x0040`, `0x0046`, `0x0049`, `0x004c`, `0x0050-0x0051`, `0x0054-0x0055`, `0x0058`):**
- `s1 (0x0050)`: GroupType `f2975->f2976`, `f2981->f2982`, `f2989->f2990`, `f2995->f2996`, `f3002->f3003(0x0a)`, `f3005->f3006(0x0a)`; ReadByType `f3016->f3017(0x0a)`, `f3024->f3025`, `f3027->f3028`, `f3033->f3034`, `f3038->f3039`, `f3040->f3041(0x0a)`; FindInfo/Read CEP `0x0001` `f3046->f3047`, `f3050->f3051`, `f3055->f3056` (`0x0032`), `f3057->f3058`, `f3060->f3061` (`0x0037`), `f3063->f3064`, `f3066->f3067`, `f3071->f3072`, `f3073->f3074` (`0x0046`), `f3079->f3080`, `f3085->f3086`, `f3091->f3092`, `f3097->f3098` (`0x0050`), `f3103->f3104`, `f3109->f3110` (`0x0054`), `f3115->f3116`, `f3121->f3122` (`0x0058`); GAP reads `f3137->f3139` (`"iPhone"`), `f3142->f3143` (`64`).
- `s2 (0x0042)`: `f11905->f11908`, `f11919->f11920`, `f11924->f11925`, `f11929->f11930`, `f11935->f11936(0x0a)`, `f11941->f11942(0x0a)`, `f11951->f11952(0x0a)`, `f11959->f11960`, `f11962->f11963`, `f11965->f11966`, `f11968->f11969`, `f11971->f11972(0x0a)`, `f11974->f11975`, `f11982->f11983`, `f11984->f11985` (`0x0032`), `f11991->f11992`, `f11996->f11997` (`0x0037`), `f11999->f12000`, `f12002->f12003`, `f12005->f12006`, `f12008->f12009` (`0x0046`), `f12013->f12014`, `f12015->f12016`, `f12020->f12021`, `f12026->f12027` (`0x0050`), `f12032->f12033`, `f12034->f12035` (`0x0054`), `f12037->f12038`, `f12040->f12041` (`0x0058`), `f12047->f12048` (`"iPhone"`), `f12050->f12051` (`64`).
- `s3 (0x004c)`: `f13567->f13568`, `f13574->f13575`, `f13579->f13580`, `f13584->f13586`, `f13590->f13591(0x0a)`, `f13596->f13597(0x0a)`, `f13607->f13608(0x0a)`, `f13703->f13704`, `f13741->f13742`, `f13753->f13754`, `f13759->f13760`, `f13765->f13768(0x0a)`, `f13788->f13789`, `f13793->f13794`, `f13798->f13799` (`0x0032`), `f13802->f13803`, `f13804->f13805` (`0x0037`), `f13807->f13808`, `f13810->f13811`, `f13813->f13814`, `f13818->f13819` (`0x0046`), `f13824->f13825`, `f13830->f13831`, `f13837->f13838`, `f13844->f13845` (`0x0050`), `f13850->f13851`, `f13856->f13857` (`0x0054`), `f13862->f13863`, `f13868->f13869` (`0x0058`), `f13880->f13881` (`"iPhone"`), `f13884->f13885` (`64`).

**Complete Error-Response Inventory (17/17 Verified):**
- `0x0a AttrNotFound` (normal discovery termination, 15 frames): `s1` `f2987`(R, `f2980`), `f3003`(S, `f3002`), `f3006`(S, `f3005`), `f3017`(S, `f3016`), `f3041`(S, `f3040`); `s2` `f11923`(R, `f11918`), `f11936`(S, `f11935`), `f11942`(S, `f11941`), `f11952`(S, `f11951`), `f11972`(S, `f11971`); `s3` `f13578`(R, `f13573`), `f13591`(S, `f13590`), `f13597`(S, `f13596`), `f13608`(S, `f13607`), `f13768`(S, `f13765`).
- `0x0e UnlikelyError` (normal join-in-progress on `0x0026`, 2 frames): `s1` `f3184`(R, `f3171`, `+5.04s`), `s3` `f14011`(R, `f13992`, `+5.04s`).

---

## 6. Decryption Verification Suite (Redacted)

Decrypted via `openssl enc -d -aes-256-cbc -nopad` using iOS session key `name-tail(4B, redacted) || 30×20 || NATIVE_KEY_SUFFIX` (8B constant in `src/launch_monitor/mlm2pro/native_crypto.rs`) + static IV `NATIVE_IV` (REDACTED) (13/13 encrypted frames pass PKCS7 unpad; 100% aligned with §3 FW `4.1.19` declarations).

| Frame / Payload | Dir / Handle Role | CT -> PT | PKCS7 | Decrypted Content (Redacted / Structural) |
|---|---|---|---|---|
| `f3022` (`P01`) | S -> `0x0022` `Authentication` | 8B PT | n/a | `72 61 70 73 6f 64 6f 00` = `"rapsodo\0"` |
| `f3032` (`P21`) | S -> `0x0020` `Encryption` | 33B PT | n/a | `01` \|\| `<6B rand>` \|\| `30`×20 \|\| `<6B rand>` |
| `f3044` (`P04`) | S -> `0x003a` `SerialNumber` | 48 -> 44B | OK | `serial2_<STATIC_PARTNER_ID>` (44B exact) |
| `f3138` (`P07`) | S -> `0x0028` `AvailableNetworks` | 16 -> 6B | OK | `73 63 61 6E 31 00` = `"scan1\0"` (exact) |
| `f3171` (`P18`) | S -> `0x0026` `ChangeDevConnection` | 16 -> 2B | OK | `01 00` = `[CLIENT, 0]` (exact; `ATT 0x0e` `+5.04s` normal) |
| `f3169` (`P26`) | S -> `0x0024` `ConnectNetwork` | 128 -> 113B | OK | `[0..32]` `<REDACTED 15-char SSID>`+NULs; `[32..112]` `<REDACTED 16B inner CT>`+NULs; `[112]=0x10` (16) |
| `f3081` (`P05`) | R <- `0x003a` `SerialNumber` | 48 -> 44B | OK | `Z`×43 + `=` (uninitialized-serial sentinel) |
| `f3087` (`P22`) | R <- `0x0037` `VersionsAndBattery` | 20B PT | n/a | **PLAINTEXT:** `01 0b 04 01 13 4c` + 14×`00` -> HW `1.11`, FW `4.1.19`, batt `76%` (`s2/s3` `P06` `0x47`=`71%`), `isBpDevice=false` |
| `f3222` (`P20`) | R <- `0x003d` `ApMode` | 112 -> 96B | OK | `[0..32]` `MLM2_<REDACTED 12-hex>\0` (17B); `[32..96]` `<REDACTED_AP_PASSWORD>\0` + zeros |
| `f3151` (`P08`) | R <- `0x0040` `DevConnStatus` | 32 -> 20B | OK | `02 02` + 18×`00` (`conn_type=02` transient, `rhost=02`) |
| `f3152` (`P09`) | R <- `0x0034` `ClientIpAddress` | 32 -> 20B | OK | `00 00 00 00 01` + 15×`00` (`0.0.0.0`, `status=01` invalid) |
| `f3220` (`P19`) | R <- `0x0034` `ClientIpAddress` | 32 -> 20B | OK | `<REDACTED 4B BE RFC1918 IPv4>` + `00` (`status=0` valid) + 15×`00` (`+7.30s` after creds) |
| `f3221` (`P03`) | R <- `0x0040` `DevConnStatus` | 32 -> 20B | OK | `01 02` + 18×`00` (`conn_type=01` CLIENT) |
| `f3160` (`P23`) | R <- `0x0028` `AvailableNetworks` | 144 -> 133B | OK | Scan chunk 1 (first): 7 entries, no leading `\n`, trailing `\n`, RSSIs `49/46/46/44/44/42/42` |
| `f3161` (`P24`) | R <- `0x0028` `AvailableNetworks` | 144 -> 131B | OK | Scan chunk 2 (middle): 7 entries, leading `\n`, trailing `\n`, RSSIs `35/35/32/32/31/31/14` |
| `f3162` (`P25`) | R <- `0x0028` `AvailableNetworks` | 80 -> 79B | OK | Scan chunk 3 (last): 4 entries, leading `\n`, no trailing `\n`, RSSIs `13/13/13/5` |
