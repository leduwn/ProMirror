# ProMirror iOS USB QuickTime CoreMedia (CMIO) Wire Specification

Verified byte-for-byte against `libwxaus.dll` (`SHA-256: cced5e84...`, Ghidra decompilation) and Apple's CoreMedia USB screen-capture protocol. Every offset, FourCC, type tag, and endianness rule below is directly verified — zero speculation.

## 1. USB Device Discovery & Hidden QuickTime Configuration
- **Apple Vendor ID**: `0x05AC`
- **iOS Product ID range**: `0x1290..=0x12AF` (`FUN_10031520` / line 38022)
- **Activate Hidden QuickTime Configuration** (`FUN_10034e10` / line 39935):
  - USB Control Transfer:
    - `bmRequestType = 0x40` (Host-to-Device | Vendor | Device)
    - `bRequest = 0x52`
    - `wValue = 0x0000`
    - `wIndex = 0x0002`
    - `data = []`, `timeout = 1000 ms`
  - Active configuration switches to expose the QuickTime CMIO interface (`bInterfaceClass = 0xFF`, `bInterfaceSubClass = 0x2A`) alongside the `usbmux` interface (`0xFF / 0xFE / 0x02`).
  - Bulk IN (`(addr & 0x80) != 0`) and Bulk OUT (`(addr & 0x80) == 0`) endpoints carry the CMIO packet stream (read chunks up to `65536` bytes).

## 2. Endianness Rules
1. **ALL CMIO framing, atom lengths, FourCC magics, `CMTime`, `asbd`, `dict`, `SYNC`, `ASYN`, `PING`, `rply` fields are LITTLE-ENDIAN** (`FUN_1001f350`, `FUN_1001f400`, `FUN_1001f430`, `FUN_1001f450`).
   - Example: FourCC `0x70696E67` (`'ping'`) appears on the wire as `67 6E 69 70`.
   - Generic atom header: `[total_len: u32 LE][magic: u32 LE][payload: total_len - 8 bytes]`.
2. **ONLY H.264 AVCC NAL unit lengths inside `sdat` payload** (and `avcC` SPS/PPS lengths) are **BIG-ENDIAN** (`FUN_10029670` / line 32312).

## 3. Top-Level Packet Envelopes (`FUN_10029b70`, `FUN_1002dbc0`, `FUN_1002dc30`)
Every top-level USB message starts with `[total_len: u32 LE][type_magic: u32 LE]`:

| Packet | Magic (u32 LE) | Header Size | Layout |
|---|---|---|---|
| `PING` | `0x70696E67` | 16 B | `[0x10][0x70696E67][0u32][1u32]` (`DAT_1005df88..97`, `FUN_1002cd80`) |
| `ASYN` | `0x6173796E` | 20 B | `[len][0x6173796E][clock_ref: u64 LE][sub_magic: u32 LE][body...]` |
| `SYNC` | `0x73796E63` | 28 B | `[len][0x73796E63][clock_ref: u64 LE][sub_magic: u32 LE][corr_id: u64 LE][body...]` |
| `rply` | `0x72706C79` | 20 B | `[len][0x72706C79][corr_id: u64 LE][status: u32 LE = 0][payload...]` |

### Verified `SYNC` Requests & Replies (`FUN_1002ad20`)
- `go! ` (`0x676F2120`): Reply 24 B `[0x18][rply][corr_id][0u32][0u32]`.
- `cwpa` (`0x63777061`): Creates local audio clock `dev_clock + 1000`. Outbound order:
  1. `ASYN/hpd1` (`clock_ref = 1`)
  2. 28 B `rply` with `local_clock_ref: u64 LE`
  3. `ASYN/hpd1` (`clock_ref = 1`)
  4. `ASYN/hpa1` (`clock_ref = dev_clock`)
- `clok` (`0x636C6F6B`): Creates local clock `dev_clock + 0x10000`. Reply 28 B `rply` with `local_clock_ref: u64 LE`.
- `cvrp` (`0x63767270`): Sends 20 B `ASYN/need` (`clock_ref = dev_clock`), then 28 B `rply` with `dev_clock + 0x1000AF`.
- `afmt` (`0x61666D74`): Reply `rply` + binary `dict {"Error": i32(0)}` (`FUN_10029700`, `FUN_1002a640`).
- `time` (`0x74696D65`): Reply 44 B `rply` + 24 B `CMTime` (`FUN_10029ac0`, `FUN_100241f0`).
- `skew` (`0x736B6577`): Reply 28 B `rply` + `f64 LE` clock skew (`FUN_10029980`).
- `stop` (`0x73746F70`): Reply 24 B `rply` + `0u32` (`FUN_10029a20`).

### Verified `ASYN` Packets (`FUN_1002a7d0`, `FUN_1002b8f0`, `FUN_1002b990`, `FUN_1002bf90`)
- Inbound `feed` (`0x66656564`): Video `sbuf`. Host immediately replies with 20 B `ASYN/need`.
- Inbound `eat!` (`0x65617421`): Audio `sbuf` (48 kHz 16-bit stereo LPCM).
- Inbound `sprp` (`0x73707270`), `rels` (`0x72656C73`), `srat` (`0x73726174`), `tbas` (`0x74626173`), `tjmp` (`0x746A6D70`): Clock/stream notifications.
- Outbound `need` (`0x6E656564`): 20 B `[0x14][0x6173796E][clock_ref: u64 LE][0x6E656564]`.
- Outbound `hpd1` (`0x68706431`, `clock_ref = 1`): `dict { "Valeria": bool(false), "DisplaySize": { "Width": f64(2560.0), "Height": f64(1440.0) } }`.
- Outbound `hpa1` (`0x68706131`, `clock_ref = dev_audio_clock`): `dict { "BufferAheadInterval": f64(0.073), "deviceUID": "Valeria", "ScreenLatency": f64(0.04), "formats": datv(56B ASRD @ 48000 Hz LPCM16), "EDIDAC3Support": i32(0), "deviceName": "Valeria" }`.
- Outbound teardown (`FUN_10029420`): `hpa0` (`0x68706130`) on audio clock, then `hpd0` (`0x68706430`, `clock_ref = 1`) twice.

## 4. Binary Dictionary & Value Atoms (`FUN_10024b00`, `FUN_10025890`, `FUN_10025c20`)
- Container: `dict` (`0x64696374`) or `extn` (`0x6578746E`) containing repeated `keyv` (`0x6B657976`) atoms.
- Keys: `strk` (`0x7374726B`, UTF-8 bytes without NUL) or `idxk` (`0x6964786B`, `u16 LE`).
- Values:
  - `dict` (`0x64696374`): nested dictionary
  - `strv` (`0x73747276`): UTF-8 string bytes
  - `datv` (`0x64617476`): raw binary blob
  - `bulv` (`0x62756C76`): 1-byte boolean (`0x00` / `0x01`)
  - `nmbv` (`0x6E6D6276`): `[tag: u8][LE scalar]` (`FUN_1001edd0`):
    - `tag = 3` (5 B): `i32 LE`
    - `tag = 4` (9 B): `i64 LE`
    - `tag = 5` (5 B): `u32 LE`
    - `tag = 6` (9 B): `f64 LE`
  - `fdsc` (`0x66647363`): nested FormatDescription

## 5. `sbuf` (`CMSampleBuffer`) & Rotation (`FUN_100232f0`, `FUN_1002a7d0`)
Sub-atoms inside `sbuf` (`0x73627566`):
- `opts` (`0x6F707473`): 24 B `CMTime` (`value: i64 LE`, `timescale: u32 LE`, `flags: u32 LE`, `epoch: i64 LE`).
- `nsmp` (`0x6E736D70`): `u32 LE` sample count.
- `fdsc` (`0x66647363`): FormatDescription (`mdia` = `vide` → `vdim` + `codc` + `extn[0x31][0x69]` `avcC`; `mdia` = `soun` → `asbd`).
- `sdat` (`0x73646174`): Raw media payload (4 B BE AVCC NALUs for video; 48 kHz LPCM16 for audio).
- `ssiz` (`0x7373697A`), `stia` (`0x73746961`), `sary` (`0x73617279`), `free` (`0x66726565`).
- `satt` (`0x73617474`): Sample attachments dict. Index key `1` (`u16`) holds rotation code (`FUN_1002a7d0`):
  - `0` → `0°`
  - `4` → `90°`
  - `3` → `180°`
  - `7` → `270°`
