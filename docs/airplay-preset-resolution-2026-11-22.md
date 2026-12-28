# Đính chính + báo cáo đúng: preset AirPlay và độ nét bản live

Ngày 2026-11-22. Tài liệu này **đính chính** kết luận sai trong
`live-blur-root-cause-2026-11-22.md` (đã xoá).

## Đính chính

Báo cáo trước kết luận "kích thước cửa sổ quyết định độ phân giải stream". **Sai.** Tôi đã suy ra từ
2 mẫu log mà không kiểm chứng công thức. Khi tính lại, cả hai mẫu đều khớp với **cùng một preset
(1080P)** — khác nhau chỉ vì điện thoại **xoay dọc vs xoay ngang**.

Đúng là: **preset `AirplayQuality` quyết định, và preset là một bounding box.**

## Công thức đã xác minh

AirPlay nhận frame native của iPhone rồi **fit vừa vào một bounding box**, giữ tỉ lệ:

```
scale   = min(boxWidth / nativeWidth, boxHeight / nativeHeight)
output  = nativeSize x scale
```

`libairplay.dll` không chứa số `2560` hay `1440`, nên box không hardcode trong DLL. Nó do app chọn
qua callback `GetWindowPixel` (`AirPlayServiceMgr.cs:322-341`), trả về một enum `WindowPixel`.

Kiểm chứng bằng log thật, cùng iPhone 13 Pro (native 1170×2532):

| Lần chạy | Hướng | Box | Tính ra | Log ghi | Khớp |
|---|---|---|---|---|---|
| 11-11 | ngang (2532×1170) | 1920×1080 | 1920×887 | 1920×888 | ✓ |
| 22-11 | dọc (1170×2532) | 1920×1080 | 499×1080 | 500×1080 | ✓ |
| (cấu hình 2K) | ngang | 2560×1440 | 2560×1183 | 2560×1184 | ✓ |

Cả ba khớp trong sai số 1 px do làm tròn. Box `2K = 2560×1440` được xác nhận.

## Bảng độ phân giải nhận được — iPhone 13 Pro (1170×2532, 2,96 Mpx)

### Điện thoại DỌC

| Preset | Box | Nhận được | % pixel native |
|---|---|---|---|
| 720P | 1280×720 | 333×720 | 8,1 % |
| 1080P | 1920×1080 | 499×1080 | 18,2 % |
| IPHONE6 | 720×1280 | 591×1280 | 25,5 % |
| **IPHONE6PLUS** | **1080×1920** | **887×1920** | **57,5 %** ← tốt nhất |
| 2K | 2560×1440 | 665×1440 | 32,3 % |

### Điện thoại NGANG

| Preset | Box | Nhận được | % pixel native |
|---|---|---|---|
| 720P | 1280×720 | 1280×591 | 25,5 % |
| 1080P | 1920×1080 | 1920×887 | 57,5 % |
| IPHONE6 | 720×1280 | 720×333 | 8,1 % |
| IPHONE6PLUS | 1080×1920 | 1080×499 | 18,2 % |
| **2K** | **2560×1440** | **2532×1170** | **100 %** ← tốt nhất, bằng native |

## Trả lời câu hỏi: "2K thì sao?"

`2K` là box **2560×1440**, và nó **không tự động tốt nhất**:

- **Máy ngang:** 2K cho **2532×1170 = 100 % native**, tốt nhất tuyệt đối. Các preset khác chỉ 18–58 %.
- **Máy dọc:** 2K chỉ **665×1440 = 32 %**, còn **IPHONE6PLUS cho 887×1920 = 58 %** — gần gấp đôi.

Lý do: box 2560×1440 là **ngang**. Điện thoại dọc fit vào box ngang thì bị chiều cao kéo xuống.
Preset `IPHONE6PLUS` là box **dọc** 1080×1920 nên hợp với điện thoại dọc.

Nói cách khác: **preset phải cùng hướng với điện thoại.** Không có preset nào thắng cả hai hướng,
vì AirPlay không cho đặt box tuỳ ý — chỉ 5 enum cố định.

## Muốn "xuất video gần như gốc, nét nhất"

### Nếu live nội dung NGANG (chơi game, quay phim ngang)

```ini
AirplayQuality=2K
```

Kết quả: **2532×1170 — đúng bằng native của iPhone 13 Pro**, không mất pixel nào (100 %).
Với iPhone 15 Pro: 2560×1181 ≈ 100 %.

Đây là mức cao nhất đạt được. Không thể hơn vì đó là giới hạn độ phân giải màn hình iPhone.

### Nếu live nội dung DỌC (TikTok, Reels, livestream dọc)

```ini
AirplayQuality=IPHONE6PLUS
```

Kết quả: 887×1920 = 58 % native. Các lựa chọn khác đều tệ hơn (2K được 32 %).

Đáng chú ý: ngay cả lựa chọn tốt nhất cho máy dọc cũng chỉ 58 %. Đây là **hạn chế thật của engine**:
không preset nào có box dọc đủ cao (cần 1440×2560 mới đạt 100 % cho máy dọc).

### Nếu vừa live dọc vừa live ngang

Phải đổi preset theo hướng. App **không tự đổi**, và đổi preset giữa chừng sẽ ngắt phiên (UI hiện
`DisplayQualityReconnect` — hỏi có ngắt để áp dụng không).

### Cấu hình phụ trợ để nét nhất

```ini
[Main]
AirplayQuality=2K            ; hoặc IPHONE6PLUS nếu live dọc
H264DecodeHwMode=1           ; decode cứng
RenderMode=3                 ; D3DX
HighFPS=1                    ; 60 fps (tăng tải, chỉ bật nếu máy đủ khoẻ)
AirplayConvertData=False     ; thử - bỏ convert màu CPU; nếu hình sai màu thì trả True
CaptureFriendlyWindow=True   ; để studio đọc pixel thật, không fallback scale
```

`AirplayConvertData=False` chỉ nên thử sau cùng và kiểm tra màu ngay, vì driver không hỗ trợ YV12
sẽ cho hình sai màu.

## Về "bản live mờ hơn preview"

Với preset đúng, preview và bản live **cùng độ phân giải nguồn**. Nếu bản live vẫn mờ hơn:

1. **Studio scale thêm.** Kiểm tra Output Resolution của studio — phải bằng đúng kích thước stream
   (ví dụ 2532×1170), không để studio phóng lên canvas lớn hơn.
2. **`CaptureFriendlyWindow=True` chưa bật.** Không bật thì studio nhận màu đen từ `BitBlt` và
   chuyển sang đường dự phòng có scale.
3. **Bitrate encoder của studio quá thấp.** Ở 2532×1170 cần ít nhất 8–12 Mbps để không bị nhoè.

## Chưa kiểm chứng

- Chưa đo trực tiếp bằng cách chạy từng preset trên máy này và đọc log. Bảng trên là **tính từ công
  thức đã khớp 3/3 mẫu log**, chưa phải 5/5 phép đo trực tiếp.
- Chưa xác nhận `IPHONE6PLUS` trên máy dọc thật cho đúng 887×1920.
- Chưa test việc đổi preset khi đang live (app yêu cầu ngắt phiên).
- Chưa biết studio anh dùng có cho đặt Output Resolution thủ công không.
