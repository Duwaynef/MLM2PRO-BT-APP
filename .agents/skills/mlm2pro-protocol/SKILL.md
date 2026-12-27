---
name: mlm2pro-protocol
description: >-
  Rapsodo MLM2PRO Native Wi-Fi, FW 4.x, RDC, BLE provisioning, 3rd-party BLE, CurveZMQ,
  53560, 32501, APIAuthenticate, session/arm state machine, ShotParameters, ZMQFileTransfer,
  OpenConnect, Putting, and wire command IDs 10001-10029, 4029, 6000.
---

# MLM2PRO Protocol Router

Wire-protocol & Rust connector specification (FW `4.1.19`). Load only the matching file:

| Reference | Scope |
|---|---|
| [01-constants-and-schemas.md](./references/01-constants-and-schemas.md) | 128-bit UUIDs, FW `4.1.19` GATT map, 3rd-party BLE, OpenConnect (`921/999/951`), Putting (`8888`), crypto, command/event IDs, ports (`53560/32501/64646/64660`), timings, legacy `6023/6024`, schemas. |
| [02-prereqs-ble-and-wifi-join.md](./references/02-prereqs-ble-and-wifi-join.md) | KMS/CoAP prerequisites, BLE handshake (`"rapsodo\0"`, 33B key, `serial2_`), Wi-Fi join (`"scan1\0"`, 113B `ConnectNetwork`, `200ms`, `CLIENT`/`0x0e`), IP acquisition (`192.168.35.1`). |
| [03-lan-curvezmq-and-auth.md](./references/03-lan-curvezmq-and-auth.md) | mDNS, CurveZMQ `:53560`/`:32501`, `PIPIPI_DR`/`POPOPO`, `6000`/`4029`, `10001` authorization, CoAP repair, live FW tests & Rust map. |
| [04-session-arm-shots-and-files.md](./references/04-session-arm-shots-and-files.md) | Session (`10008/10021/10002/10003`), arm/disarm, camera `10009/10010`, sleep `10011/10012`, `ShotParameters`, radar `10028`, chunked file transfer. |
| [05-teardown-index-and-gaps.md](./references/05-teardown-index-and-gaps.md) | Teardown (`10003`/`1003`, `EndSession` before `POPOPO`), reconnection, open questions. |
| [06-alignment-wizard-and-video.md](./references/06-alignment-wizard-and-video.md) | Alignment wizard, level gauge, `9053` overlay geometry, RTSP streams. |
