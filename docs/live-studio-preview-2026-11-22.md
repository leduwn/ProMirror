# Live Studio preview mờ/lag — nguyên nhân đã xác minh (2026-11-22)

Triệu chứng: preview trong live studio mờ hơn và lag hơn; OBS thì nét và mượt; khi live thật thì
chấp nhận được.

## Nguyên nhân gốc: cửa sổ mirror dùng lớp alpha per-pixel

Chuỗi kế thừa:

```
MirrorForm : DirectDrawForm : LayeredForm : BaseForm
LayeredForm.CreateParams  → ExStyle |= 524288          (0x80000 = WS_EX_LAYERED)
LayeredForm.UpdateLayeredWindow(...)                    ← vẽ overlay bằng alpha per-pixel
```

Ba tổ hợp được đo trong một tiến trình riêng, cửa sổ cùng kích thước, cùng nền xanh lá
`0xFF00FF00`, capture bằng `GetWindowDC` + `BitBlt` (đường mà recorder/studio thường dùng):

| Tổ hợp | `UpdateLayeredWindow` | `BitBlt(GetWindowDC)` |
|---|---|---|
| **Layered + `UpdateLayeredWindow`** (app hiện tại) | `ok=True` | **`0xFF000000` ĐEN** |
| Không layered + `UpdateLayeredWindow` | `ok=False` (Win32Error 87) | `0xFF00FF00` OK |
| Layered + `SetLayeredWindowAttributes` | — | `0xFF00FF00` OK |

Hai kết luận:

1. Chính **`UpdateLayeredWindow`** là thứ làm window DC trả về màu đen, không đơn thuần là cờ
   `WS_EX_LAYERED` (dòng 3 vẫn layered nhưng đọc được).
2. Không thể vừa đọc được bằng BitBlt **vừa** giữ overlay alpha: bỏ cờ thì `UpdateLayeredWindow`
   fail với lỗi 87.

Điều này khớp chính xác triệu chứng:

- **OBS** dùng Windows Graphics Capture / `PrintWindow` → đọc được nội dung → **nét**.
- **Live studio** dùng `BitBlt`/`GetWindowDC` → nhận màu đen → chuyển sang đường dự phòng
  (capture màn hình rồi crop/scale, hoặc hạ resolution) → **vừa mờ vừa lag**.
- **Bản live thật** lấy frame từ nguồn khác → chấp nhận được.

Đây là lỗi thiết kế có sẵn trong bản gốc, không phải do dịch ngược.

## Đã sửa: `CleanCaptureMode` (opt-in, mặc định tắt)

```ini
[Main]
CaptureFriendlyWindow=True
```

Khi bật:

- `LayeredForm.CreateParams` **không** thêm `WS_EX_LAYERED`.
- `LayeredForm.UpdateLayeredWindow` **return sớm** thay vì gọi API rồi fail với lỗi 87.
- `DirectDrawForm.UpdateBitmapBuffer` **không cấp phát** `backImage` — không có bề mặt layered để
  cập nhật nên bitmap overlay chỉ tốn bộ nhớ và CPU vô ích.

Cái mất khi bật: overlay khung điện thoại, bo góc, khung khi hover, watermark, `SimpleModeEnable`
(Ctrl+S). Đây là đánh đổi bắt buộc — đã chứng minh không thể giữ cả hai.

## Vì sao mặc định tắt

Yêu cầu: không làm app tệ hơn bản gốc. Mất overlay là thay đổi giao diện thấy rõ, nên chỉ bật khi
người dùng thực sự cần capture bằng studio. Ai không dùng studio thì giữ nguyên hành vi gốc.

## Cách kiểm chứng

1. Đặt `CaptureFriendlyWindow=True`, khởi động lại app, mirror iPhone.
2. Mở live studio → preview phải nét và mượt như OBS.
3. Kiểm tra: cửa sổ mirror sẽ **không còn** khung/bo góc — đó là dấu hiệu switch đã có tác dụng.
4. Nếu muốn quay lại như cũ → đặt `False`.

Xác nhận bằng code (không cần mở studio):

```powershell
Add-Type -Namespace W -Name U -MemberDefinition '[DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr h,int i);'
[W.U]::GetWindowLong([IntPtr]<HWND_cua_so_mirror>, -20) -band 0x80000
# 0       = CleanCaptureMode đang bật
# 0x80000 = đang là layered như bản gốc
```

## Đã sửa kèm: nhiễu khi đổi resolution

`MirrorForm.UpdateForShowSize` cũ ẩn rồi hiện lại cửa sổ mỗi lần điện thoại xoay/đổi resolution.
Việc này buộc native renderer dựng lại swap chain và buộc compositor lấy mẫu lại — đúng là hiện
tượng "nhòe một nhịp" sau khi xoay máy. Đã đổi thành resize tại chỗ; trạng thái visible không đổi.

## Đã sửa kèm: bỏ `GC.Collect()` mỗi frame overlay

`MirrorForm.DrawOnBitmapBuffer` gọi `GC.Collect()` ở cuối. Đo trên heap 32 MB: **0.03 ms/lần** —
rẻ trên máy này, nhưng là blocking gen2 GC trên UI thread, heap lớn hơn thì tệ hơn, và nó không
giải phóng được buffer native GDI/D3D. Đã bỏ.

## Đo được nhưng chưa sửa

`DirectDrawForm.UpdateBitmapBuffer` (tạo Bitmap → vẽ GDI+ → `GetHbitmap` → `UpdateLayeredWindow`):

| Kích thước | Thời gian/frame |
|---|---|
| 1920×1080 | 9.2 ms |
| 2560×1184 (2K) | 13.5 ms |

Ở 30 fps ngân sách là 33.3 ms → chiếm 28–40%, nhưng chỉ chạy khi overlay cần vẽ lại (hover, resize,
toolbar), không phải mỗi frame video. Tối ưu tiếp cần kiến trúc overlay riêng — rủi ro cao, không
làm lúc này.

**Đáng chú ý:** bật `CleanCaptureMode` cũng loại bỏ luôn chi phí này, vì `UpdateBitmapBuffer`
return sớm. Đây là lợi ích phụ đáng kể cho máy yếu.

## Về phần AirPlay

Các tham số đang là giá trị gốc và đúng: `WXAirplaySetRefreshTime(300)`,
`WXAirplaySetVideoRenderFixed(1)`, `SetDisplayHighFPS(0)`, `SetDisplayMode(3)` = D3DX.
`PreserveTimerResolution()` đã gọi một lần lúc khởi động (`Program.cs:62`), đã kiểm chứng riêng
trong `docs\airplay-frame-timing-2026-11-20.md` (`Sleep(1)` từ 15.5 ms xuống 1.98 ms).

Các nút thắt FPS còn lại đều nằm trong đường render overlay, không nằm trong engine decode. Đường
callback AirPlay (`GetParentWindow`, `GetMaxDevNum`, `GetWindowPixel`, `NeedConvertVideoData`) rất
nhẹ: chỉ đọc `AppSettings` và gọi `?.Invoke`.

## Một sai sót trong quá trình làm (đã khắc phục)

Lần đầu tôi bỏ `WS_EX_LAYERED` mà vẫn để `UpdateLayeredWindow` chạy → sẽ fail với lỗi 87 mỗi lần
vẽ. Đo lại mới phát hiện, đã sửa thành return sớm. Cũng đã xoá một file `BaseForms\DirectDrawForm.cs`
tạo nhầm; file thật `Apowersoft\ApowerMirror\DirectDrawForm.cs` còn nguyên (hash khớp bản gốc).

## Kiểm chứng

```
Core Debug     : 0 lỗi, 201 cảnh báo
Core Release   : 0 lỗi, 201 cảnh báo
AirPlayHarness : exit 0 — ABI 880/64/520, offset 0x30C/0x34C/0x36C, StartAirplay 0
LiveCheck      : exit 0 — clipboard không còn StackOverflow
TouchCheck     : exit 0 — 7/7 PASS
CaptureFriendlyWindow: property tồn tại, default = False
Layer2 (đo 3 tổ hợp): layered+ULW = BLACK, non-layered+ULW = lỗi 87, layered+SELWA = OK
```
