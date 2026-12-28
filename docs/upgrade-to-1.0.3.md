# Gỡ bản cũ và cài 1.0.3 — hướng dẫn

## Trả lời ngắn

**Không cần xoá `Config.ini`.** Chỉ cần gỡ bản cũ rồi cài bản 1.0.3. Cấu hình cũ được giữ nguyên.

Dòng `CaptureFriendlyWindow` chưa xuất hiện vì hai lý do, cả hai đều bình thường:

1. Bản đang cài là **1.8.32.1**, không phải dòng 1.0.x — code ghi dòng đó chưa tồn tại trong bản ấy.
2. `AppSettings.Save()` là hàm duy nhất ghi dòng này, và nó **chỉ chạy khi app thoát bình thường**
   (`Program.cs:142`, sau khi `Application.Run` trả về). Bấm X chỉ thu xuống tray, không thoát.

Sau khi cài 1.0.3, chạy app rồi **thoát hẳn** (chuột phải icon tray → Exit) là dòng sẽ tự xuất hiện
với giá trị `False`.

## Cách nhanh nhất: dùng script

```powershell
# chuột phải tools\install-1.0.3.ps1 -> Run with PowerShell (cần Administrator)
```

Script làm tuần tự: kiểm tra bộ cài → dừng app → chạy `unins000.exe` → xoá phần còn lại → backup
`Config.ini` → cài 1.0.3 → thêm `CaptureFriendlyWindow=True` vào `[Main]`.

## Cách thủ công

```powershell
# 1. dừng app
Get-Process -Name ProMirror -ErrorAction SilentlyContinue | Stop-Process -Force

# 2. gỡ bản cũ
& 'C:\Program Files\ProMirror\unins000.exe' /VERYSILENT /SUPPRESSMSGBOXES /NORESTART

# 3. nếu thư mục còn sót
Remove-Item 'C:\Program Files\ProMirror' -Recurse -Force -ErrorAction SilentlyContinue

# 4. cài 1.0.3
& 'D:\App\ProMirror\installer\output\ProMirror_Setup_v1.0.3.exe' /VERYSILENT /SUPPRESSMSGBOXES /NORESTART

# 5. mở app, thoát hẳn (icon tray -> Exit), rồi kiểm tra
Get-Content "$env:APPDATA\ProMirror\ProMirror\Config.ini" | Select-String CaptureFriendlyWindow
```

## Đã kiểm chứng trên máy này

```
Gỡ 1.8.32.1     : uninstall exit 0, thư mục xoá sạch
Cài 1.0.3       : install exit 0, FileVersion 1.0.3.0
Shortcut        : Start Menu\ProMirror\ProMirror.lnk + Uninstall ProMirror.lnk + Desktop
Config.ini      : backup giữ, dữ liệu cũ nguyên vẹn
Chạy app        : cửa sổ "ProMirror" tạo được
Thoát hẳn       : dòng "CaptureFriendlyWindow=False" xuất hiện ở dòng 51, ngay sau
                  AdapterGarbWindowConfirm trong section [Main]
```

Kiểm chứng logic switch trên assembly đã cài (reflection, không đoán):

```
CaptureFriendlyWindow=True  ->  CleanCaptureMode=True   PASS
CaptureFriendlyWindow=False ->  CleanCaptureMode=False  PASS
```

## Bật clean capture mode

Sau khi app đã thoát hẳn và dòng đã xuất hiện:

```ini
# %APPDATA%\ProMirror\ProMirror\Config.ini
[Main]
CaptureFriendlyWindow=True
```

Mở app lại → mirror iPhone → mở live studio.

**Dấu hiệu switch có tác dụng:** cửa sổ mirror **không còn khung điện thoại/bo góc**.

Nếu chưa thấy dòng trong file, có thể thêm tay — app đọc key này lúc khởi động
(`AppSettings.cs:1601`), thiếu thì mặc định `false`.

## File ở đâu

```
%APPDATA%\ProMirror\ProMirror\Config.ini      ← cấu hình, GIỮ LẠI khi cài lại
C:\Program Files\ProMirror\                   ← thư mục cài đặt
installer\output\ProMirror_Setup_v1.0.3.exe   ← bộ cài
```

Chỉ có **một** `Config.ini` trên máy, không có xung đột giữa bản cũ và mới.

## Lưu ý

- Script cần quyền Administrator (ghi vào `C:\Program Files` và registry).
- Nếu `C:\Program Files\ProMirror` còn file sau khi gỡ, script xoá nốt — thường là file đang bị
  khoá bởi tiến trình chưa tắt hẳn.
- Bản 1.8.32.1 cũ có 159 file / 228.7 MB; bản 1.0.3 có 156 file / 223.7 MB. Native DLL giống hệt
  nhau (đã so hash `libairplay.dll`), khác biệt nằm ở `ProMirror.exe`.
