# Cửa sổ Live Stream và các nguồn hiển thị — audit (2026-11-22)

Phạm vi: cửa sổ mirror, panel hiển thị, ba nguồn (iOS / Android / Window), luồng Live Mode.
Đối chiếu với bản dịch ngược gốc `D:\REA\rea-apowermirror\reconstructed\NETZ-Core`.

## 1. Kiến trúc hiện tại

`MirrorContentForm` tạo một `MirrorShowPanel` (`MirrorContentForm.cs:1648`). Panel đó tạo sẵn
**cả ba** control hiển thị ngay ở khai báo field (`MirrorShowPanel.cs:14-18`):

| Control | Nguồn | Chọn khi |
|---|---|---|
| `DisplayCtrlAndroidOperatable` | Android (WebSocket/TCP) | `OwnerContentForm is AndroidMirrorContentForm` |
| `DisplayCtrliOS` | iOS (AirPlay / USB) | `OwnerContentForm is AppleMirrorContentForm` |
| `DisplayCtrlWindow` | PC window / VNC | mọi trường hợp còn lại |

`OnLoad` chỉ `Controls.Add` **một** control và gán `displayCtrl`. Hai control còn lại **không được
parent** nhưng vẫn tồn tại với HWND, IME context và đăng ký clipboard chain của riêng chúng.

Native vẽ trực tiếp vào HWND của control đang chọn
(`MirrorContentForm.cs:1430-1433` → `MirrorShowPanel.GetImageRenderWindow`), nên control không được
parent là đối tượng chết nhưng vẫn giữ tài nguyên.

## 2. Lỗi nghiêm trọng đã tìm thấy: StackOverflow khi clipboard thay đổi

`DisplayCtrlWindow.cs` (trước khi sửa):

```csharp
HandleCreated += (object sender, EventArgs e) =>
{
    if (!DesignMode) { nextClipboardViewer = SetClipboardViewer(Handle); }
};
nextClipboardViewer = SetClipboardViewer(Handle);   // <-- lần thứ hai
```

Đọc `Handle` trong constructor **buộc tạo handle ngay**, nên handler `HandleCreated` chạy trước.
Lần gọi `SetClipboardViewer` thứ hai vì vậy trả về **chính handle của cửa sổ này**, khiến
`nextClipboardViewer == Handle`.

Khi đó `WndProc` xử lý `WM_DRAWCLIPBOARD (776)` gọi
`SendMessage(nextClipboardViewer, ...)` → gửi vào chính mình → `WndProc` chạy lại đồng bộ → đệ quy
vô hạn.

### Bằng chứng thực nghiệm

Dựng lại đúng chuỗi lệnh trong một tiến trình riêng, đặt text vào clipboard:

```
setting clipboard text...

Process is terminated due to StackOverflowException.
EXIT: -1073741571   (0xC00000FD = STATUS_STACK_OVERFLOW)
```

`StackOverflowException` trong .NET không bắt được bằng `try/catch` — tiến trình chết ngay. Người
dùng chỉ thấy app tự đóng khi copy/paste.

Trạng thái field sau lần gọi thứ hai:

```
Handle=0x1406B8  next=0x1406B8  SELF=True
```

### Đã sửa

- Bỏ lần gọi `SetClipboardViewer` thứ hai; chỉ đăng ký trong `HandleCreated`.
- `HandleCreated` xoá liên kết cũ trước khi đăng ký lại, để handle recreation không tái tạo
  self-reference.
- `HandleDestroyed` đặt `nextClipboardViewer = IntPtr.Zero`.
- Thêm `ForwardClipboardMessage`: coi `IntPtr.Zero` hoặc `next == Handle` là cuối chuỗi và không
  gửi tiếp. Đây là hàng rào thứ hai nếu chuỗi bị hỏng vì lý do khác.

### Kiểm chứng trên class production thật

Nạp `ProMirror.exe`, tạo `DisplayCtrlWindow` bằng reflection, gắn vào form, đọc field private:

```
Loaded: Apowersoft.ApowerMirror.Controls.DisplayCtrlWindow
Handle              = 0x60286
nextClipboardViewer = 0x0
SELF-REFERENCE       = False
PASS: chain does not point at itself
changing clipboard (this used to crash)...
PASS: clipboard changed without StackOverflow
EXIT: 0
```

`next = 0x0` là đúng: `SetClipboardViewer` trả 0 khi chưa có viewer nào trước đó (cuối chuỗi).

## 3. Rò rỉ tài nguyên khi đóng cửa sổ

`MirrorShowPanel.Dispose` (trước khi sửa) chỉ dispose `components`. Ba vấn đề:

| Vấn đề | Hệ quả |
|---|---|
| `AppSettings.PropertyChanged +=` không bao giờ `-=` | `AppSettings` là static → mỗi cửa sổ đã đóng vẫn được giữ trong delegate, rò rỉ cả control tree |
| `WebServiceMgr.WebMiraMessageCastTime +=` không `-=` | Như trên |
| Chỉ control được chọn được parent nên được dispose | Hai control còn lại giữ HWND, `hImc` (IME context) và đăng ký clipboard viewer suốt phiên |

Đã sửa trong `MirrorShowPanel.Dispose`: huỷ đăng ký hai event static và dispose hai control không
dùng (`DisposeUnusedDisplayCtrl`, bỏ qua control đang là `displayCtrl`).

Tương tự, `DisplayCtrlAndroidOperatable` đăng ký `MirrorControl.GetClipboardTextHandle +=` (event
static) mà không `-=`; đã thêm vào `Dispose`.

`DisplayCtrlWindow` đăng ký `RemoteServiceMgr.SendCutTextHandle` (static); đã thêm `-=` vào `Dispose`.

## 4. I/O đĩa trên hot path của Live Mode

`AppSettings.LiveModeSize` setter ghi INI **mỗi lần gán**:

```csharp
ini.Write("Main", "LiveModeStr", LiveModeStr);
```

`Ini.Write` → `WriteINI` → `WritePrivateProfileString` (kernel32), tức **ghi lại toàn bộ file**.
Setter này được gán từ callback trạng thái cửa sổ AirPlay
(`AppleMirrorContentForm.cs:175, 301, 1269, 1322`) — mỗi lần đổi độ phân giải hoặc xoay máy.

Đường gọi là đồng bộ: native callback → `AppMainForm.SafeInvokeCallback` → `Control.Invoke`
(**blocking**) → UI thread chạy `OnAirplayReportWindowChange` → ghi đĩa. Nghĩa là **thread callback
native bị chặn trong lúc UI thread đang ghi file**. Trên máy có `%APPDATA%` được redirect/sync
(OneDrive, roaming profile, ổ mạng) đây là điểm có thể gây khựng hoặc rớt khung.

Đã sửa: chỉ ghi khi giá trị thực sự thay đổi.

```csharp
string text = liveModeSize.Width + "," + liveModeSize.Height;
if (liveModeStr == text) { return; }
LiveModeStr = text;
ini.Write("Main", "LiveModeStr", LiveModeStr);
```

Hành vi không đổi, chỉ bỏ các lần ghi trùng.

## 5. Đã đối chiếu với bản gốc

| File | Trạng thái |
|---|---|
| `Controls\MirrorShowPanel.cs` | IDENTICAL với gốc (trước khi sửa) |
| `Controls\DisplayCtrlWindow.cs` | IDENTICAL với gốc (trước khi sửa) |
| `Controls\DisplayCtrlAndroidOperatable.cs` | IDENTICAL với gốc (trước khi sửa) |
| `Controls\DisplayCtrliOS.cs` | IDENTICAL với gốc |
| `WindowMirrorForm.cs`, `WindowMirrorContentForm.cs` | IDENTICAL với gốc |
| `MirrorFormsMgr.cs` | CHANGED (khác bản gốc, phần trial/tip form) |

Ba lỗi ở mục 2-4 **có sẵn trong bản gốc**, không phải do quá trình dịch ngược sinh ra. Bản gốc
cũng bị crash clipboard và rò rỉ tương tự.

## 6. Build và kiểm chứng

```
Core Debug    : 0 lỗi, 201 cảnh báo
Core Release  : 0 lỗi, 201 cảnh báo
AirPlayHarness: ABI OK, StartAirplay returned 0, exit 0
LiveCheck     : PASS (không self-reference, không StackOverflow), exit 0
```

## 7. Chưa xử lý

- **`LandScapeLiveMode = false` đặt `liveModeStr = "0,0"`** (`AppSettings.cs:689`). Khi bật lại,
  setter dùng `LiveModeSize` đang là `(0,0)` để gọi `SetAirplaySetBroadcastSize(0, 0)`. Trong thực
  tế `OnAirplayReportWindowChange` đã gán lại giá trị thật trước đó nên khó tái hiện, và sửa chỗ này
  sẽ đổi hành vi native. Chưa đụng tới, cần thiết bị thật để xác nhận.
- **`liveModeSize` field là dead code**: getter parse `liveModeStr` chứ không đọc field. Giữ nguyên
  để không lệch bản gốc.
- **Chưa test với thiết bị thật**: clipboard, xoay màn hình, Live Mode bật/tắt nhiều lần, nhiều cửa
  sổ mirror đồng thời.
