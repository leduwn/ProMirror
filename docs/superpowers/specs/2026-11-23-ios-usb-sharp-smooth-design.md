# iOS USB — nét và mượt

Mục tiêu: cắm dây iPhone, hình hiện **nét hơn** và **mượt hơn** (không khựng khi cắm dây, xoay máy,
đổi kích thước), chỉ bằng cách sửa cách gọi DLL sẵn có. Không sửa DLL, không đổi protocol, **giữ
nguyên khung viền điện thoại**.

## Vì sao

Bản gốc chạy tốt. Độ nét không bị giới hạn bởi DPI awareness hay codec mà bởi **phần khung viền**:
cửa sổ mirror lớn hơn vùng ảnh đúng bằng bề dày viền, và trần bề ngang `WorkingArea × 19/20` chặn
thêm ở chế độ ngang. Độ mượt bị giới hạn ở **cách marshalling callback native → UI**: `Control.Invoke`
chặn chính thread nhận/giải mã frame.

## Hiện trạng (đã kiểm chứng)

### Đường đi

SetupAPI kiểm tra driver → Lockdown pairing → usbmux/lockdownd → TCP `127.0.0.1:27019` (ausPort) →
Annex-B H.264 → `WXH264Dec*` → `WXVideoRenderDisplay` vào HWND lấy từ callback → `WXSoundPlayer*`.

`libwxaus.dll` chỉ có 7 export (`initUsbScreen`, `startUsbScreen`, `setPort`, `getDriverState`,
`destroyUsbScreen`, `getDevTrustState`, `setLog`). Không có knob FPS / resolution / renderer.

### Callback

Struct 9 slot (`[StructLayout(Sequential, Size = 556)]`). `GetHwnd` / `GetRenderMode` gọi **một lần**
lúc tạo renderer; `GetDisplayMode` / `GetRotateAngle` / `GetRecordStatus` gọi **mỗi frame** nhưng chỉ
đọc một field tĩnh — không chặn, không cấp phát. `GetDecodeMode` không bao giờ được gọi. `WndState`
chỉ bắn khi W/H giải mã **đổi**.

### Renderer

Tự `ReOpen` (tạo lại device D3D, ~124 ms đo từ log) khi **kích thước frame giải mã** khác kích thước
đã lưu — không phải khi cửa sổ đổi. Mỗi lần đổi kích thước chỉ có **một** lần teardown. Native đã có
throttle: WM_SIZE → backend chặn `0x12c` (300) đơn vị; vòng render chặn ~`0x64` (100) đơn vị.
Managed **không** giảm được số lần ReOpen — nó không điều khiển được kích thước frame giải mã.

### Chuỗi kích thước — đường đi thật của iPhone notch

iPhone X trở lên qua USB bị native phân loại `iIPad == 2`
([AppleMirrorContentForm.cs:298](../../../src/Core/Apowersoft/ApowerMirror/AppleMirrorContentForm.cs#L298)),
đặt `IsiPhoneX = true` → `ParentMirrorForm.IsFullScreenPhone = true`
([AppleMirrorContentForm.cs:668](../../../src/Core/Apowersoft/ApowerMirror/AppleMirrorContentForm.cs#L668)).
Vì vậy `AppleMirrorForm.CalcSizeForShow` **rẽ ngay** sang `CalcSizeForShowiPhoneX`
([AppleMirrorForm.cs:824-827](../../../src/Core/Apowersoft/ApowerMirror/AppleMirrorForm.cs#L824-L827));
nhánh `ContentPadThis:166-172` mà bản nháp trước nhắm tới **không bao giờ chạy** trên máy đích.

Đường X dùng:
- đệm `ContentPadThis` nhánh `IsFullScreenPhone`
  ([AppleMirrorForm.cs:158-166](../../../src/Core/Apowersoft/ApowerMirror/AppleMirrorForm.cs#L158-L166)):
  dọc `GetPaddingWithFactor(40,65,37,65,factor)`, ngang `(65,36,65,40,factor)`, với
  `factor = Height / (IsLandscape ? FrameImageActualSize.Width : FrameImageActualSize.Height)`,
  `FrameImageActualSize = 577×1212` — **factor nhân theo Height** nên viền phình khi cửa sổ cao hơn art;
- trần ngang riêng `size.Width * 19 / 20` tại
  [AppleMirrorForm.cs:860](../../../src/Core/Apowersoft/ApowerMirror/AppleMirrorForm.cs#L860)
  (không phải `MirrorForm.cs:2036` — dòng đó bị bỏ qua trên đường X);
- sàn `MinHeight` 560 (fullscreen phone).

Khung viền được vẽ bằng `ImageHelper.FullStretch(FrameImage, bitmap)` — **kéo giãn toàn bộ** ảnh
viền cho khớp cửa sổ ([AppleMirrorForm.cs:1002-1004](../../../src/Core/Apowersoft/ApowerMirror/AppleMirrorForm.cs#L1002-L1004)).
Nên tỉ lệ `ContentPad` / art được giữ đúng khi cửa sổ đổi **theo tỉ lệ art**; chỉ cần không phá tỉ lệ
là khung không lệch. Đó là lý do phương án "giảm đệm" có rủi ro còn "nới trần ngang" thì không.

### Số đo thật (log máy này, 96 DPI, màn 1920×1080, WorkingArea 1920×1080)

`%APPDATA%\ProMirror\ProMirror\log\Mirror.log`:

```
portrait  stream 500x1080 -> window 512x1080
landscape stream 1920x888 -> window 1824x868
```

Đúng khớp công thức: portrait `1080 × 577/1212 = 514` → làm tròn `/4*4` = **512**; landscape bị chặn
bởi `1920 × 19/20 = 1824`, cao `1824 × 1002/2105 = 868`.

Vùng ảnh = cửa sổ − `ContentPad`. `factor = Height / 1212`, nên đệm co giãn theo chiều cao cửa sổ:

| | cửa sổ | factor | ContentPad H×V | vùng ảnh | tỉ lệ |
|---|---|---|---|---|---|
| portrait | 514×1080 | 0.891 | 67 × 114 | 447×966 | 0.894× |
| landscape | 1824×868 | 0.716 | 92 × 53 | 1732×815 | 0.902× |

Portrait bị chặn bởi **chiều cao màn** (1080), landscape bị chặn bởi **trần 19/20**. Phần còn lại
mất vào viền — và anh đã chọn giữ viền. Điểm mất nét ở landscape vì vậy nằm chủ yếu ở trần, không
ở viền: đệm ngang chỉ 92 px trong khi trần lấy mất 96 px.

### Nghẽn thread frame

`OnAusReportMsg` và `OnAusWindowState`
([AppMainForm.cs:750-779](../../../src/Core/Apowersoft/ApowerMirror/AppMainForm.cs#L750-L779)) bọc trong
`SafeInvokeCallback`, mà hàm này là `ctrl.Invoke(...)` **đồng bộ, chặn**
([ControlExtensions.cs:10-30](../../../src/Core/Apowersoft/ApowerMirror/ControlExtensions.cs#L10-L30)).
Handler `WndState` làm việc thật trên UI thread: ghi INI `LiveModeSize`, log, `AirPlayLib.LockSDL()`,
rồi `UpdateMirrorFormForShowSize` → `Size = …`. UI thread bận (layout, ReOpen 124 ms) thì độ trễ đó
cộng thẳng vào thread nhận frame ⇒ khựng lúc xoay / lúc vừa cắm dây.

### Port retry

`ERROR_PORT_ALREADY_BIND` handler
([AppleMirrorContentForm.cs:257-262](../../../src/Core/Apowersoft/ApowerMirror/AppleMirrorContentForm.cs#L257-L262))
hiện là **code chết**: `AusServiceMgr.OnCallBackReportMsg` nuốt mọi `-2`
([AusServiceMgr.cs:155-158](../../../src/Core/Apowersoft/ApowerMirror/AusLib/AusServiceMgr.cs#L155-L158))
vì `ausStateCode` mặc định `0` và **không bao giờ được reset**. Trong handler cũng không có
`StopAusService()` trước `StartAusService()`, không có giới hạn số lần thử, `ausPort` chỉ tăng.
Đường USB là **singleton toàn process** (một port, một session id), nên retry chỉ ảnh hưởng phiên
duy nhất đó.

## Goals

1. Vùng ảnh ngang tiến gần 1:1 ở chế độ **ngang** (chỗ trần `19/20` đang chặn), giữ nguyên khung viền.
2. Không còn khựng do chặn thread frame ở các mốc chuyển trạng thái (cắm dây, xoay, đổi resolution).
3. Port bị chiếm tự phục hồi, có giới hạn, không chồng worker vô hạn.

## Non-goals

- **Không giảm `ContentPad`** — anh chọn giữ khung viền. Giới hạn độ nét: portrait ở lại ~0.89×
  (chặn bởi chiều cao màn), landscape ~0.90× → ~0.93× khi nới trần. Muốn hơn nữa phải giảm đệm hoặc
  fullscreen; cả hai đã bị loại.
- Không đổi sang PerMonitorV2 / sửa DPI awareness (DpiHelper tĩnh, màn chính, không có `WM_DPICHANGED`;
  157 class `AutoScaleMode.Dpi`; và cỡ client do chuỗi clamp/đệm quyết định).
- Không chặn trần phép nhân DPI: máy này 96 DPI nên là no-op — không thêm code chết.
- Không đổi `RenderMode` khỏi D3DX; không bật `H264DecodeHwMode=1` (máy không có HW H.264).
- Không sửa code per-frame callback (`GetDisplayMode` / `GetRotateAngle` / `GetRecordStatus`).
- Không patch DLL, không thêm hysteresis cho `ReOpen`.
- Không hứa giảm **số lần** `ReOpen`; không khẳng định resize cửa sổ gây `ReOpen` (đã bị bác).
- Không làm lại thứ đã có: dedupe `ShowScreenSize`, dedupe ghi INI `LiveModeSize`, resize-tại-chỗ
  trong `UpdateForShowSize`, inflate `+2` trong `AppleMirrorForm.ContentFormBounds`.

## Anti-goals

- Đạt nét bằng phóng to bitmap trong app (thêm resample, chỉ mờ thêm).
- Đổi kích thước cửa sổ mỗi frame, đụng hot path.
- Hạ chất lượng codec để "mượt".

## Ràng buộc

- .NET Framework 4.7.2, x86, WinForms + WPF, build bằng `dotnet build`.
- DLL là binary đóng; chỉ đổi tham số truyền vào.
- `OnAusWindowState` **phải** trả `int` đồng bộ (native dùng ngay).
- Native cập nhật W/H đã lưu **sau khi** callback `WndState` trả về, và chỉ bắn lại khi W/H **đổi** —
  nên bỏ/ghi đè một thay đổi kích thước đang chờ là an toàn.
- Cả hai callback phải marshal về **cùng một control** (`AppMainForm`) để `BeginInvoke` giữ FIFO.

## Các hướng đã cân nhắc

**Hướng 1 — PerMonitorV2.** Loại. DpiHelper tính factor một lần từ màn chính; không có
`WM_DPICHANGED` trong `src/`; manifest chỉ `dpiAware=True`; 157 class có kích thước cứng + cache pixel
static. Phải thêm manifest + app.config + handler + audit layout để **vẫn về đúng cỡ hiện tại**.

**Hướng 2 — Giảm `ContentPad`.** Loại (anh chọn). `ContentPad` chính là bề dày viền và khoá với
`FrameWindowPad`; giảm nửa sẽ cho video tràn lên mặt viền và đè `FrameMicrophoneTop` +
`HomeButtonRect`. Nét hơn nhưng mất khung. Đo trên khung art thật (`iphoneMobile1_2x`, 783×1581):
insets vùng ảnh hiện `(14,98,18,104)` trùng khít lỗ màn của art `(13,98,17,105)`, sai ±1 px.

**Hướng 3 — Nới trần + gọi lib không chặn.** Chọn. Chỉ chạm số học trần ngang và cách marshalling.
Giữ nguyên DLL, giữ nguyên khung viền, giữ đúng tỉ lệ art nên khung không lệch.

**Hướng 4 — Patch native thêm hysteresis cho `ReOpen`.** Loại. Binary đóng, native đã có throttle,
lợi ích nhỏ so với rủi ro.

## Thiết kế A — nét (chỉ nới trần)

Trong `CalcSizeForShowiPhoneX`, thay `size.Width = size.Width * 19 / 20`
([AppleMirrorForm.cs:860](../../../src/Core/Apowersoft/ApowerMirror/AppleMirrorForm.cs#L860)) bằng
`size.Width = size.Width - DpiHelper.GetScaledValue(40, ScaleXY.X)`.

- Lề 40 px = bề rộng một tay nắm resize góc (~50 px) và đủ chỗ cho toolbar neo ở `Right` không tràn
  mép màn. Không dùng 24 px: sát tay nắm.
- Chỉ đổi **một dòng**. Cùng thay đổi áp cho `MirrorForm.cs:2036` (đường non-X/iPad) và
  `AndroidMirrorForm.cs:905` / `WindowMirrorForm.cs:905` cho nhất quán — hoặc để riêng nếu muốn diff
  tối thiểu; builder quyết, nhưng đường X là bắt buộc.
- Landscape: trần `1880` → cửa sổ `1880×895`, vùng ảnh `1786×840` = **0.930×** (từ 0.902×).
- Portrait: **không đổi** (bị chặn bởi chiều cao màn, không phải trần ngang) = 0.894×.
- Tỉ lệ art giữ nguyên vì cửa sổ vẫn dựng theo `FrameImageActualSize`; `FullStretch` chỉ kéo giãn,
  không lệch khung.

## Thiết kế B — mượt

1. **`OnAusReportMsg` không chặn** —
   [AppMainForm.cs:750-765](../../../src/Core/Apowersoft/ApowerMirror/AppMainForm.cs#L750-L765): native
   bỏ qua giá trị trả về, nên đổi `SafeInvokeCallback` → `SafeBeginInvokeCallback` (đã có sẵn, 65 chỗ
   dùng trong `src/`).
2. **`OnAusWindowState` tính đồng bộ, thi hành bất đồng bộ + gộp** —
   [AppMainForm.cs:767-779](../../../src/Core/Apowersoft/ApowerMirror/AppMainForm.cs#L767-L779): tính
   `status` ngay từ state đã cache (`ViewRotate`) rồi trả về; phần `OnAusWindowStateChange` đẩy qua
   `SafeBeginInvokeCallback`. Gộp sao cho **một** thay đổi kích thước đang chờ: thay cái cũ, không xếp
   hàng.
   - An toàn vì: native phát `PROGRESS_100` (đặt `IsAusStartMirror` / `Mirroring`) **trước** mọi
     `WndState` trên cùng một worker thread, và cả hai posted vào cùng `AppMainForm` nên FIFO giữ
     thứ tự — guard `if (Mirroring && IsAusStartMirror)` không bị bỏ qua.
   - **Điều kiện**: không đổi control đích của hai callback, không dời việc set hai cờ đó ra khỏi
     handler `PROGRESS_100`, không gộp nó đi.
3. **Port retry chạy đúng** — sửa ở hai chỗ:
   - [AusServiceMgr.cs:155-158](../../../src/Core/Apowersoft/ApowerMirror/AusLib/AusServiceMgr.cs#L155-L158):
     bỏ điều kiện nuốt `-2` khi `ausStateCode == 0`, để `ERROR_PORT_ALREADY_BIND` thật sự chạy được.
   - [AppleMirrorContentForm.cs:257-262](../../../src/Core/Apowersoft/ApowerMirror/AppleMirrorContentForm.cs#L257-L262):
     cap số lần thử (3), `AusServiceMgr.StopAusService()` trước `SetAusPort` + `StartAusService()`,
     reset `ausPort = 27019` khi kết nối thành công.
   - Rủi ro còn lại: `destroyUsbScreen` chỉ set cờ dừng, **không join** thread; `startUsbScreen` tạo
     thread mới mỗi lần. Cap 3 lần là chốt chặn để không chạy chồng vô hạn. Nếu 3 lần vẫn trùng cổng,
     báo lỗi thay vì tiếp tục.

Không thêm debounce resize managed: native đã throttle WM_SIZE 300 đơn vị và vòng render 100 đơn vị.

## Kiểm chứng

Hai file log, đều luôn bật, không cần cấu hình:

| File | Cho biết |
|---|---|
| `%APPDATA%\ProMirror\ProMirror\log\Mirror.log` | app **xin** cỡ nào — mỗi resize 2 dòng `Calculating for show size:` + 1 `Calculated new size:` |
| `%APPDATA%\ProMirror\ProMirror\log\ProMirror.WXMedia32.1.8.33.275.log` | renderer **nhận** cỡ nào — `CreateDeviceEx Win    Size` (4 dấu cách, grep `Win Size` ra 0), `Buffer Size`, `Screen Size`, `WXVideoRender ReOpen` |

Quy trình: ghi mốc thời gian cuối file → chạy một phiên mirror → diff theo timestamp.
- A: `Calculated new size` ở chế độ ngang phải tăng (1824 → ~1880), `Win Size` gần `Buffer Size` hơn.
- B: xoay liên tục + rút/cắm; không còn dồn dòng `Size =` liên tiếp, không khựng.
- B3: chiếm cổng 27019 trước khi mirror, xác nhận có log/thông báo retry và cap 3 lần.

## Thứ tự làm

1. A (một dòng) → kiểm chứng bằng log kích thước.
2. B1 → B2 → B3.
3. Build, chạy, cắm iPhone thật, xoay, rút/cắm, thử chiếm cổng.

## Còn lại cho builder

- Số lề (40 px) và việc có áp cho `AndroidMirrorForm` / `WindowMirrorForm` hay không.
- Cách gộp cụ thể trong B2 (một `bool` pending + size mới nhất, hoặc `Timer` một lần) — miễn không
  xếp hàng nhiều hơn một.
- Chỗ reset `ausStateCode` và `ausPort`.
- Không có test tự động cho đường native này; kiểm chứng là log + chạy thật.
