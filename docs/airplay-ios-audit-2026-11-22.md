# iOS AirPlay — audit và chỉnh sửa (2026-11-22)

Phạm vi: luồng iOS AirPlay mirroring. Đối chiếu source hiện tại với bản dịch ngược gốc
`D:\REA\rea-apowermirror\reconstructed\NETZ-Core`, header ABI `libairplay_abi.h`, export/import
table thật của `libairplay.dll`, và log runtime của máy đã mirror iPhone thật.

## 1. Kết quả đối chiếu ABI

Đo bằng `Marshal.SizeOf` / `Marshal.OffsetOf` trên assembly đã build:

| Struct | Size | Kỳ vọng | Offset |
|---|---|---|---|
| `AirplayManagerStruct` | 880 | 880 (0x370) | `m_uid`=0x30C, cb1=0x34C, cb9=0x36C |
| `WindowShowStruct` | 64 | 64 | — |
| `ConnectStatusStruct` | 520 | 520 | — |

Khớp tuyệt đối với `libairplay_abi.h:134-150`. `AirPlayLib.cs` khai báo 18 P/Invoke, cả 18 đều
có trong 40 export của DLL. Không có sai lệch ABI.

Bằng chứng runtime (máy đã mirror iPhone thật):

```
AirPlay window state: id 537045184, LANDSCAPE, width 1920, height 888, iPad 2
iOS device: iPhone14,2 iOS size: {Width=390, Height=844}, iosVersion:1
Start airplay ret: 0 ,port:46666
```

`iosVersion:1` **không phải** số phiên bản iOS. `VirtualHidService.InitiliazeAsync` dùng nó như cờ
boolean: `if (version == 1) ISIOS16 = true;`. Giá trị 1 là đúng với iOS 16+.

## 2. Sai lệch so với bản gốc (chấp nhận được)

| File | Khác biệt | Đánh giá |
|---|---|---|
| `AirPlayServiceMgr.cs` | Chỉ retry lỗi 2/3 thay vì mọi lỗi; task chaining; guard exception quanh callback native | Cải thiện đúng |
| `AirPlayLib.cs` | Thêm `AirPlayNativeFix` (IAT hook) | Hợp lệ, xem mục 3 |
| `AirPlayHelper.cs` | `"Apowersoft["` → `"ProMirror["` | Đổi tên Bonjour, hợp lệ |
| `AirplayManagerStruct.cs` | `SizeConst` 31 → 32 cho `m_uid` | Không đổi layout (vẫn 880B), đúng hơn |

Các file lõi xử lý thiết bị giống hệt bản gốc: `AppleMirrorContentForm.cs`, `AppleMirrorForm.cs`,
`AppleDeviceHelper.cs` (trước khi sửa), `WindowShowStruct.cs`, `WindowPixel.cs`, `Retcode_Airplay.cs`,
`AusLib\WindowStatus.cs`.

## 3. IAT hook — đã kiểm chứng slot

Parse import table của `libairplay.dll`:

| API | IAT slot RVA | Ghi chú |
|---|---|---|
| `KERNEL32!LoadLibraryExW` | 0xB2070 | khớp code |
| `WS2_32` ordinal #52 | 0xB22F4 | `gethostbyname` (base=1; #52 = gethostbyname, #53 = getprotobyname) |
| `IPHLPAPI!SendARP` | 0xB2040 | khớp code |

Cả 3 slot đúng. Rủi ro còn lại: RVA hardcode cho đúng bản build này. Đã thêm
`PatchIatIfMatches` — chỉ ghi khi `Marshal.ReadIntPtr(slot) == GetProcAddress(api)`, nếu không thì
bỏ qua và ghi log. Trước đây thay DLL khác sẽ ghi đè `.rdata` và hỏng process.

`ResolveNativeCoreDir` đã bỏ fallback cứng `E:\ProMirror\native-core`, thay bằng walk-up tương đối.

## 4. `libairplay.dll` bị patch 3 byte — CHƯA khôi phục

| File | SHA-256 |
|---|---|
| `native-core\libairplay.dll` (đang dùng) | `DCCE03C8…A46A96` |
| `native-core\libairplay.dll.bak` | `E8787369…B3134A` |
| `REA\…\libairplay\libairplay.dll` | `E8787369…B3134A` (khớp header ABI dòng 6) |
| `installer\app\libairplay.dll` | `DCCE03C8…A46A96` |

Diff: đúng 3 byte tại RVA `0x585A5`.

```
Gốc     : 68 04 01 00 00   push 0x104          (MAX_PATH)
Đã sửa  : E9 39 03 00 00   jmp 0x588E3         (bỏ qua 0x33E byte)
```

Vùng bị bỏ qua bắt đầu ngay sau `call [WXH264DecSetHw]` (WXMedia IAT idx 26) và gồm
`memset(buf, 0, 0x104)` + `GetModuleFileNameW(NULL, buf, 260)`. Đích nhảy `0x588E3` là **giữa**
một hàm khác (`mov edx,[ebp-0x10]; cmp edx,8; jb …`), không phải đầu hàm.

Không có tài liệu trong repo giải thích mục đích. App đang chạy tốt với bản này nên **không tự
động khôi phục**. Nếu cần kiểm chứng:

```powershell
Copy-Item 'D:\App\ProMirror\native-core\libairplay.dll' 'D:\App\ProMirror\native-core\libairplay.dll.patched'
Copy-Item 'D:\App\ProMirror\native-core\libairplay.dll.bak' 'D:\App\ProMirror\native-core\libairplay.dll'
# mirror thử iPhone; nếu AirPlay không khởi động được thì đổi lại:
# Copy-Item 'D:\App\ProMirror\native-core\libairplay.dll.patched' 'D:\App\ProMirror\native-core\libairplay.dll'
```

## 5. Đã sửa

### `AppleDeviceHelper.cs` — bổ sung model thiết bị

Bảng cũ dừng ở iPhone 13 nên mọi iPhone 14+ rơi vào fallback `375x667` (tỉ lệ 16:9 thay vì 19.5:9).
`AppleDeviceSize` được truyền vào `LibPhoneCtlManager.IntialMouseProcessServie` để quy đổi toạ độ
chạm, nên lệch size làm lệch toạ độ điều khiển ngược.

Thêm iPhone 14/14 Plus/14 Pro/14 Pro Max/15/15 Plus/15 Pro/15 Pro Max/16/16 Plus/16 Pro/16 Pro Max/
16e/17/17 Pro/17 Pro Max/iPhone Air, và iPad mini 6, iPad 10, iPad Air 5/11"/13", iPad Pro 11"/12.9"
(M1/M2), iPad Pro 11"/13" (M4).

Fallback đổi: iPhone `375x667` → `390x844`, iPad `768x1024` → `820x1180`. Thêm guard cho
`deviceType` null/rỗng.

Kiểm chứng bằng reflection trên `ProMirror.exe` đã build:

```
iPhone13,2 -> 390x844      iPhone16,1 -> 393x852      iPhone18,1 -> 420x912
iPhone14,2 -> 390x844      iPhone17,1 -> 402x874      iPhone19,9 -> 390x844  (fallback)
iPhone14,7 -> 390x844      iPhone17,2 -> 440x956      iPad14,1   -> 744x1133
iPhone14,8 -> 428x926      iPhone17,5 -> 390x844      iPad16,5   -> 1032x1376
iPhone15,2 -> 393x852      iPad13,16  -> 820x1180     iPad99,1   -> 820x1180 (fallback)
```

`iPhone14,2` (13 Pro) vẫn ra `390x844` như trước → không hồi quy.

### `AirPlayLib.cs` — guard IAT + bỏ đường dẫn chết

- Thêm hằng `RvaIatSendArp`/`RvaIatLoadLibraryExW`/`RvaIatGethostbyname`.
- Thêm `PatchIatIfMatches`, log rõ khi bỏ qua.
- `ResolveNativeCoreDir` walk-up tương đối thay cho `E:\ProMirror\native-core`.

### `test\AirPlayHarness\Program.cs` — 3 struct sai

Harness không khớp production nên kết quả test có thể sai:

| Struct | Trước | Sau |
|---|---|---|
| `WindowShowStruct` | 5 int = 20B, `WindowStatus` | 6 int + `wszType[20]` = 64B |
| `ConnectStatusStruct` | `iConnectType` trước, `wszDevName[64]` | `eConnectStatus` trước, `wszDevName[256]`, 520B |
| `WindowPixel` | `2K` ở vị trí 3 | `2K` ở vị trí cuối |
| Delegate | không attribute (StdCall) | `[UnmanagedFunctionPointer(Cdecl)]` |

Thêm `VerifyAbi()` chặn drift, `ResolveNativeDir()` bỏ hardcode `E:\`, log dir lấy từ
`Environment.SpecialFolder.ApplicationData`.

Chạy thật:

```
[ABI] AirplayManagerStruct = 880 (expect 880)
[ABI] WindowShowStruct     = 64 (expect 64)
[ABI] ConnectStatusStruct  = 520 (expect 520)
[ABI] uid=0x30C cb1=0x34C cb9=0x36C (expect 0x30C/0x34C/0x36C)
[ABI] OK
[Harness] native-core: D:\App\ProMirror\native-core
[Harness] StartAirplay returned: 0
```

## 6. Chưa xử lý (cần quyết định)

- **`iPhoneOffset`**: chỉ có nhóm 0 (máy có nút Home) và 3 (iPhone11,8/12,1); máy mới rơi vào
  default `1`. Không có thiết bị thật để hiệu chuẩn offset BLE nên chưa đổi.
- **`libairplay_abi.h`**: offset struct đúng 100%, nhưng signature callback gắn nhãn `[VERIFIED]`
  lại sai so với code đang chạy (header ghi `__stdcall`, code dùng `Cdecl`; cb1 header là
  `void(int32)`, thực tế `void(ref WindowShowStruct, ulong)`). Tin header thay vì code sẽ làm hỏng
  thứ đang chạy tốt.
- **Patch 3 byte trong `libairplay.dll`**: xem mục 4.

## 7. Build

```
Core Debug    : 0 lỗi, 201 cảnh báo
Core Release  : 0 lỗi, 201 cảnh báo
AirPlayHarness: 0 lỗi, 0 cảnh báo
```
