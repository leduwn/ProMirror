# Tối ưu AirPlay — kết quả đo thật (2026-11-22)

Thiết bị test: **iPhone 13 Pro Max (`iPhone14,3`), native 1284×2778 = 3,57 Mpx**
Máy PC: Intel Core 5 120U, Intel Graphics, 1920×1080, DPI 100 %

## 1. Lỗi nghiêm trọng đã tìm ra và sửa: BOM trong Config.ini

`Config.ini` có **UTF-8 BOM** (`EF BB BF`) ở đầu file. App đọc INI bằng
`GetPrivateProfileStringA` (API ANSI) nên section header thành `\xEF\xBB\xBF[Main]` — **không khớp
`[Main]`**.

Hệ quả đo được — mọi key trong `[Main]` trả về mặc định:

| Key | Có BOM | Không BOM |
|---|---|---|
| `AirplayQuality` | `<<mặc định>>` | `1080P` |
| `H264DecodeHwMode` | `<<mặc định>>` | `1` |
| `Language` | `<<mặc định>>` | `Vietnamese` |

Nghĩa là **mọi cài đặt trong `[Main]` đều bị bỏ qua**, gồm cả `H264DecodeHwMode=1` → app chạy
**decode phần mềm** dù file ghi 1. Đây là nguyên nhân CPU cao và có thể gây giật.

Nguyên nhân: chính các lệnh `Set-Content -Encoding UTF8` của tôi khi sửa config (PowerShell 5.1
thêm BOM). Không phải lỗi của app — app ghi bằng `WritePrivateProfileString` nên không có BOM.

**Đã sửa:** xoá BOM khỏi `Config.ini`, và sửa `tools\install-1.0.3.ps1` để ghi bằng
`[IO.File]::WriteAllText(..., UTF8Encoding($false))`.

## 2. Decode cứng: đã bật và đã xác nhận chạy

```
WXH264DecSetHw mode=1
TamH264Decoder::CreateHW size=36
Dxva_TamH264Decoder::Open dxva2_init OK hw_pix_fmt: 53
Dxva_TamH264Decoder::Open avcodec_open2 OK
TamH264Decoder::CreateHW size=36 OK
```

`CreateHW` (không phải `CreateSW`) + `dxva2_init OK` = **DXVA2 đang giải mã trên GPU**.
`hw_pix_fmt: 53` = `AV_PIX_FMT_DXVA2_VLD`.

Lưu ý: probe `WXSupportHarewareCodec Check sSupportH264HW=0` báo 0 trên máy này **nhưng** đặt
`mode=1` vẫn tạo được decoder cứng. Probe không đáng tin, phải xem `CreateHW`/`CreateSW`.

## 3. Độ phân giải thực tế đo được (preset 2K)

| Hướng | Stream nhận | % native | Ghi chú |
|---|---|---|---|
| **Ngang** | **2560×1184** | **85,0 %** | tốt nhất có thể |
| **Dọc** | **648×1400** | **25,4 %** | bị chặn bởi buffer native |

Log xác nhận:

```
LANDSCAPE: CreateDeviceEx Buffer Size = 2560x1184 → stream 2560x1184
PORTRAIT : CreateDeviceEx Buffer Size = 1920x1400 → stream 648x1400
```

### Vì sao dọc chỉ 25 %

Có **hai tầng chặn**:

1. **Preset box** — `2K` = 2560×1440 (ngang). Máy dọc fit vào box ngang → 666×1440.
2. **Buffer height = 1400** — native cấp buffer cao 1400, nên 1440 bị kéo xuống:
   `666 × 1400/1440 = 647,5` → **648×1400**. Khớp chính xác log.

Buffer 1400 là **giới hạn nội bộ của `WXMedia.dll`**, không có trong mã C#, không sửa được an toàn.

`IPHONE6PLUS` (box dọc 1080×1920) cũng bị cùng buffer → **647×1400**, bằng `2K`. Vậy với máy này
`2K` không tệ hơn preset nào khi dọc, và tốt nhất khi ngang.

## 4. Chi phí CPU đo được (đang mirror 2K)

```
37,5 % / 37,5 % / 39,1 % của 1 core     (ổn định, ±1,6 %)
RAM 511 MB
```

Uớc tính theo số pixel (tuyến tính, đã khớp với mốc 2K đo được):

| Preset | Stream (ngang) | Pixel/frame | CPU ~ |
|---|---|---|---|
| 720P | 1280×591 | 756.480 | ~9,4 % |
| 1080P | 1920×888 | 1.704.960 | ~21 % |
| **2K** | **2560×1184** | **3.031.040** | **37,5 % (đo)** |

Chi phí này chủ yếu là **convert YUV→RGB trên CPU**: 90,9 triệu pixel/giây ở 2K@30fps.

**Không giảm được trên máy này**: log ghi `WXD3dRender::Open Not Support YV12 Mode, check Display
Driver` — driver Intel không nhận YV12 trực tiếp, nên `AirplayConvertData` **buộc phải `True`**.
Đặt `False` sẽ sai màu hoặc đen.

## 5. Thay đổi mã

### `MirrorForm.OnLoad` — nền đen cho clean capture mode

Khi `CaptureFriendlyWindow=True`, overlay khung điện thoại bị bỏ. Không có nền đen thì vùng quanh
video sẽ hiện **xám nhạt** (màu mặc định của Form) thay vì đen.

```csharp
if (CleanCaptureMode)
{
    BackColor = Color.Black;
}
```

### `tools\install-1.0.3.ps1` — không ghi BOM

## 6. Kết luận về "preview nét, live mờ"

App **đã giao đúng 2560×1184** cho studio (85 % native). Nếu preview nét mà bản live mờ hơn, phần
mất mát nằm **trong studio**, không phải trong app:

1. **Output resolution của studio** — nếu đặt thấp hơn 2560×1184 thì bị downscale.
2. **Bitrate** — ở 2560×1184 cần **8–12 Mbps** mới không nhoè.
3. **Capture method** — nếu studio dùng BitBlt, bật `CaptureFriendlyWindow=True` (đã đo: cửa sổ
   layered + `UpdateLayeredWindow` trả **màu đen** cho `GetWindowDC`; bỏ layered thì đọc được).

## 7. Việc cần làm để áp dụng

App đang chạy là bản **trước** khi sửa `BackColor`. Cần:

1. Thoát hẳn app (menu tray → Exit, **không** bấm X)
2. Chép `src\Core\bin\Release\net472\ProMirror.exe` đè lên `C:\Program Files\ProMirror\ProMirror.exe`
   (hoặc chạy lại bộ cài)
3. Mở app → lần này `H264DecodeHwMode=1` sẽ được đọc đúng (BOM đã xoá)
4. Mirror lại, xác nhận log có `CreateHW` + `dxva2_init OK`

## 8. Chưa làm

- **Buffer 1400 cho máy dọc**: cần reverse `WXMedia.dll` để biết nguồn gốc. Có thể thử
  `WXAirplaySetBroadcastSize` nhưng đó là đổi hành vi native, cần test riêng.
- **Giảm chi phí convert**: chỉ khả thi nếu thay driver/GPU hỗ trợ YV12.
- **Chưa đo** CPU ở 1080P/720P trực tiếp (bảng trên là ngoại suy từ số pixel, đã khớp mốc 2K).
