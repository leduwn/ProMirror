# Trạng thái tối ưu — 2026-11-22

Tổng hợp toàn bộ thay đổi đã làm và những gì còn lại. Đối chiếu với `AUDIT-2026-11-19.md`.

## Đã sửa xong

| # | Vấn đề | File | Mức | Kiểm chứng |
|---|---|---|---|---|
| 1 | iOS USB không gọi `initUsbScreen`/`startUsbScreen` | `AusServiceMgr.cs` | P1 | `AusLib.cs:8,11` được gọi từ `AusServiceMgr.cs:73,94` |
| 2 | GIF 3 FPS bị ghi đè | `Recorder.cs:137,233` | P2 | `? 3f : RecSettings.RecHighFPS` |
| 3 | Installer trỏ `E:\` chết | `ProMirror_Setup.iss` | P2 | `Source: "app\*"` tương đối |
| 4 | Thiếu VC++ runtime trong installer | `ProMirror_Setup.iss:43` | P1 | `vc_redist.x86.exe` + `NeedsVisualCpp` |
| 5 | Bảng thiết bị dừng ở iPhone 13 | `AppleDeviceHelper.cs` | P1 | reflection: iPhone14,7→390x844, 17,1→402x874 |
| 6 | IAT hook ghi mù vào `.rdata` | `AirPlayLib.cs` | P1 | `PatchIatIfMatches` xác minh slot |
| 7 | `ResolveNativeCoreDir` fallback `E:\` | `AirPlayLib.cs` | P2 | walk-up tương đối |
| 8 | Harness sai 3 struct + sai convention | `AirPlayHarness/Program.cs` | P1 | `VerifyAbi` 880/64/520, offset khớp |
| 9 | **StackOverflow khi clipboard thay đổi** | `DisplayCtrlWindow.cs` | **P1 crash** | tái hiện 0xC00000FD → sau sửa PASS |
| 10 | Rò rỉ event static + control không dispose | `MirrorShowPanel.cs` | P1 | `-=` + `DisposeUnusedDisplayCtrl` |
| 11 | Rò rỉ `MirrorControl`/`RemoteServiceMgr` event | `DisplayCtrl*.cs` | P2 | `-=` trong `Dispose` |
| 12 | Ghi INI mỗi lần đổi resolution | `AppSettings.cs` | P2 | chỉ ghi khi giá trị đổi |
| 13 | **Frame TCP không validate** | `VncMiraData.cs` | **P1** | header/payload/length guard |
| 14 | Polling 5 ms khi idle ở touch worker | `DisplayCtrlAndroidOperatable.cs` | P2 | `AutoResetEvent`, 7/7 check PASS |

## Vừa sửa (lượt này)

### Frame TCP — `VncMiraData.cs`

Trước: `array = new byte[BitConverter.ToInt32(array, 0)]` không kiểm tra gì.

- Header đọc dở (1–3 byte) vẫn dùng làm length → đọc ra số rác từ byte 0
- `frameLength` âm → `OverflowException`; cực lớn → `OutOfMemoryException`
- Payload đọc dở vẫn `Enqueue` → decoder nhận rác, lệch stream các frame sau

Sau: kiểm tra `i < 4` → đóng kết nối; `frameLength <= 0 || > 32 MiB` → đóng; `j < array.Length`
→ không enqueue.

### Touch worker — `DisplayCtrlAndroidOperatable.cs`

Trước: `Thread.Sleep(5)` mỗi vòng lặp khi không có sự kiện → trễ tới 5 ms mỗi lần chạm, và thread
thức 200 lần/giây khi rảnh.

Sau: `AutoResetEvent` được `Set()` trong `AddTouchEvent`, worker `WaitOne(100)`.

Kiểm chứng trên class production (reflection, `ProMirror.exe` thật):

```
1. touchEventSignal exists           = True
2. signal initially unsignalled      = True
3. signal set after AddTouchEvent    = True
4. queued event retrievable          = True
5. queue empty after dequeue         = True
6. no event -> signal stays clear    = True
7. disposed cleanly                  = True
RESULT: PASS
```

## Còn lại — chưa sửa

### Cần quyết định (đổi hành vi)

| Vấn đề | Vị trí | Vì sao chưa sửa |
|---|---|---|
| DLNA + Remote/VNC service bị comment | `AppMainForm.cs:1335-1378` | Bật lại có thể mở cổng mạng và đổi luồng khởi động; cần test thiết bị thật |
| `SetFPointsEx` không tồn tại trong DLL | `AndroidMirrorContentForm.cs:754` | `libmirrorcontrol.dll` chỉ có 194 export, không có hàm này; phải ẩn tính năng hoặc tìm API thay thế đã xác minh |
| `iPhoneOffset` chỉ có 2 nhóm | `AppleDeviceHelper.cs` | Không có thiết bị thật để hiệu chuẩn offset BLE; đoán bừa sẽ lệch chạm |
| `LandScapeLiveMode=false` → `liveModeStr="0,0"` | `AppSettings.cs:689` | Cần xác nhận trên máy thật trước khi đổi |
| Patch 3 byte trong `libairplay.dll` | `native-core` | App đang chạy tốt; quy trình A/B test ghi ở `airplay-ios-audit-2026-11-22.md` mục 4 |

### Tối ưu còn tiềm năng (chưa đụng)

| Vấn đề | Vị trí | Ước lượng lợi ích |
|---|---|---|
| Encoder cứng bị tắt trong `WXMedia.ini` | `%APPDATA%\...\WXMedia.ini` | NVENC/QSV/AMF đều `= 0`; bật giúp cast PC→điện thoại và ghi hình |
| Polling 10 ms ở `H264ParseProc` | `VncMiraData.cs:375` | Trễ tới 10 ms/frame ở nguồn VNC/TCP |
| Polling 10 ms ở `WebMiraData.cs:672,783` | nguồn Android WebSocket | Như trên |
| `Thread.Sleep` + `Application.DoEvents` trong `HandleMouseWheelWifi3` | `DisplayCtrlAndroidOperatable.cs:536` | 21 vòng × 8 ms = ~170 ms chặn UI mỗi lần cuộn chuột |
| `AirplayQuality=2K` | runtime config | 3.03 M pixel vs 2.07 M (1080P) — chi phí CPU lớn nhất |
| `AirplayConvertData=True` | runtime config | Ép convert màu trên CPU dù driver nhận YV12 |

## Đo lại sau khi sửa

```
Core Debug     : 0 lỗi, 201 cảnh báo
Core Release   : 0 lỗi, 201 cảnh báo
AirPlayHarness : exit 0, ABI OK, StartAirplay 0
LiveCheck      : exit 0, không self-reference, không StackOverflow
TouchCheck     : exit 0, 7/7 PASS
```
