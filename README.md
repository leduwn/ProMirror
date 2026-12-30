# ProMirror

> **Ứng dụng phản chiếu màn hình iPhone / iPad sang Windows siêu mượt 60 FPS — Pure Rust 64-bit • Direct3D 11 • D3D11VA Hardware Zero-Copy.**

[![Release](https://img.shields.io/github/v/release/leduwn/ProMirror?style=flat-square&color=0d83fb)](https://github.com/leduwn/ProMirror/releases/latest)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078d4?style=flat-square)](#)
[![Engine](https://img.shields.io/badge/Engine-Pure%20Rust%2064--bit%20%2B%20D3D11-orange?style=flat-square)](#)

**ProMirror** được xây dựng chuyên biệt cho **livestream game (OBS Studio, TikTok LIVE Studio, Discord)** và trình chiếu độ trễ cực thấp từ **iPhone & iPad** qua cả **Wi-Fi (AirPlay)** lẫn **Cáp USB** — không yêu cầu bật Chế độ Nhà phát triển (Developer Mode) trên iOS.

---

## Tính năng chính

- **Kết nối kép linh hoạt cho iPhone & iPad**:
  - **AirPlay Wi-Fi (60 FPS)**: Hỗ trợ chọn độ phân giải **720P / 1080P / 2K / 4K Gốc** (khung vuông cân đối cho cả dọc & ngang trên mọi đời iPhone và iPad).
  - **Phát hiện AirPlay 2 tầng tự phục hồi (Dual-Engine Discovery)**: Ưu tiên **Apple Bonjour Service** chính chủ (bản Setup tự cài `Bonjour64.msi` offline và tự bật `Automatic`), tự động chuyển sang **Pure-Rust Multi-NIC mDNS (RFC 6762/6763)** có hỗ trợ phản hồi unicast `QU` trên toàn bộ card Wi-Fi / LAN / Hotspot nếu máy chưa cài Bonjour (kể cả bản Portable trên máy trắng) hoặc khi dịch vụ Bonjour bị tắt giữa chừng.
  - **Cắm dây USB trực tiếp (CMIO Pure Rust)**: Tự động nhận thiết bị qua cáp Lightning / USB-C với độ trễ cực thấp, hỗ trợ chuyển tiếp tức thì từ AirPlay sang USB khi cắm sạc cùng máy.
  - **Đa thiết bị đồng thời**: Chiếu tối đa **4 thiết bị** cùng lúc, tự động sắp xếp bố cục cửa sổ và cấp phát Camera ảo độc lập.
- **Cửa sổ Output chuyên biệt cho Livestream (nét căng & đúng tỉ lệ gốc)**:
  - Tách riêng hoàn toàn cửa sổ **Preview có khung viền** (iPhone X / Classic / iPad 9-slice) và cửa sổ **Output thuần video** (`ProMirror Output - <Tên thiết bị>`) không viền, không thanh công cụ, không viền đen.
  - **Shader GPU Direct3D 11 chuyên dụng**: Bộ lọc thu nhỏ **4×4 Separable Lanczos-2 + Anti-Ringing**, phóng to **5-tap Catmull-Rom**, bù chuẩn **H.264 Left Chroma Siting** và tăng nét thích ứng **CAS**.
  - **Khoá tỉ lệ gốc theo cặp pixel chẵn**: Tự động chọn kích thước vật lý chẵn (`w % 2 == 0, h % 2 == 0`) khớp tỉ lệ gốc iPhone/iPad (`< 0.15%`), giúp encoder NV12/YUV420 của OBS & TikTok LIVE Studio bắt nét 1:1.
- **Giải mã phần cứng Zero-Copy tự động nhận GPU**:
  - Ưu tiên card rời **NVIDIA NVDEC / AMD** (và hỗ trợ tối đa **Intel QuickSync** trên máy chỉ có iGPU), giữ khung hình hoàn toàn trên VRAM từ bộ giải mã H.264 tới SwapChain.
- **Tùy chỉnh màu GPU thời gian thực**:
  - Chế độ màu **Tiêu chuẩn / Rực rỡ**, 3 bộ màu sẵn (**Gốc / PUBG Mobile / Dịu mắt**) và 5 thanh kéo GPU (**Độ sáng, Độ bão hòa, Độ tương phản, Nhiệt độ màu Lạnh ↔ Ấm, Độ nét CAS**) — áp dụng đồng bộ tức thì lên **Output, Preview, Camera ảo và Chụp ảnh**.
- **Âm thanh WASAPI siêu ổn định & trễ cực thấp**:
  - Khởi chạy trên **MMCSS `Pro Audio` (`AVRT_PRIORITY_CRITICAL`)** với chu kỳ `IAudioClient3` thấp tới `2.67 ms`, tự hồi phục sau Sleep/Wake.
  - Bộ đệm **Jitter 2 tầng** (khởi động an toàn 3 giây đầu → tự hạ sàn khi mạng Wi-Fi/USB ổn định), **Catmull-Rom Adaptive Resampler** hồi trễ mượt không méo tiếng, và bộ hook xử lý gói mất UDP/RTCP với crossfade không tách/lụp bụp.
  - Hỗ trợ chọn trực tiếp thiết bị phát âm thanh (Loa, Tai nghe, **VB-Cable `CABLE Input`**).
- **Tự động kiểm tra & cập nhật từ GitHub Releases**:
  - Mặc định tự kiểm tra phiên bản mới mỗi khi mở ứng dụng (có tuỳ chọn bật/tắt trong *Cài đặt chung* và nút *Kiểm tra cập nhật ngay*).
  - Khi có phiên bản mới sẽ **hỏi xác nhận người dùng trước** (hiển thị ghi chú bản cập nhật, các nút *Cập nhật ngay / Để sau / Bỏ qua bản này*), tải trực tiếp bộ cài `.exe` bằng WinHTTP có thanh tiến trình và tự khởi chạy trình cài đặt cập nhật.
- **4 Camera ảo độc lập (`ProMirror Video 1..4`)**:
  - Xuất trực tiếp NV12/YUY2 trên GPU không mất màu qua RGB trung gian; có công tắc **Bật / Tắt** trong Cài đặt để giải phóng 100% tài nguyên khi không dùng.

---

## Tải về & Cài đặt

Tải bản phát hành mới nhất tại trang [**Releases**](https://github.com/leduwn/ProMirror/releases/latest):

| Gói phát hành | Mô tả |
| :--- | :--- |
| **`ProMirror_Setup_v2.5.10.exe`** | Bộ cài đặt hoàn chỉnh (tự cài Bonjour + bật Automatic, VC++ Runtime, đăng ký 4 Camera ảo & luật Firewall). |
| **`ProMirror-Portable-v2.5.10.zip`** | Bản nén giải nén là chạy ngay (`ProMirror.exe`), chạy được AirPlay ngay cả trên máy chưa cài Bonjour nhờ Pure-Rust Multi-NIC mDNS. |

### Phím tắt nhanh
| Phím tắt | Chức năng |
| :--- | :--- |
| `F11` / Nhấp đúp màn hình | Bật / Tắt Toàn màn hình |
| `Esc` | Thoát Toàn màn hình |
| `Ctrl + R` | Xoay màn hình 90° |
| `Ctrl + S` | Chụp ảnh màn hình gốc (PNG / JPG từ GPU) |
| `Ctrl + W` | Bật / Tắt Bảng vẽ (Whiteboard) |
| `Ctrl + M` | Tắt / Bật tiếng nhanh |

---

## Thiết lập tối ưu cho OBS Studio & TikTok LIVE Studio

1. **Bắt cửa sổ Output (khuyến nghị — nét nhất, độ trễ thấp nhất)**:
   - Thêm nguồn **Window Capture (Quay cửa sổ)** → chọn cửa sổ **`ProMirror Output - <Tên iPhone/iPad>`**.
   - Nếu gặp màn hình đen trên một số phiên bản OBS/TikTok cũ, giữ mục *"Hiển thị độ trễ thấp"* ở trạng thái **Tắt** (mặc định).
   - Mẹo: Bật **"Ẩn khung viền điện thoại (tối ưu quay OBS / TikTok)"** trong *Cài đặt chung* để cửa sổ Output bung tối đa độ phân giải gốc trên màn hình.
2. **Dùng Camera ảo (khi cần đưa vào Zoom / Discord / app không hỗ trợ Window Capture)**:
   - Vào *Cài đặt phản chiếu điện thoại* → **Bật Camera ảo** (bấm *Đăng ký 4 Camera ảo* 1 lần duy nhất nếu dùng bản Portable).
   - Chọn **`ProMirror Video`** (hoặc `2..4` khi chiếu nhiều máy) trong phần mềm nhận nguồn.

---

## Kiến trúc & Cấu trúc mã nguồn

```text
ProMirror/
├── rust-engine/
│   ├── shaders/
│   │   ├── nv12_to_bgra_bt709.hlsl     # Lanczos-2 + Anti-Ringing + Catmull-Rom + CAS + BT.709 Color Grading (Output/Preview)
│   │   └── nv12_to_yuy2_bt709.hlsl     # Xuất NV12 / YUY2 trực tiếp trên GPU cho Camera ảo
│   └── crates/
│       ├── promirror-app/              # Ứng dụng 64-bit chính (UI egui/D3D11, Preview + Output, AirPlay Video, USB)
│       ├── promirror-media/            # D3D11Context, giải mã H.264 D3D11VA Zero-Copy, GPU Processor & VCam Exporter
│       ├── promirror-audio/            # WASAPI IAudioClient3 độ trễ thấp, theo dõi đổi thiết bị nóng, MMCSS Pro Audio
│       ├── promirror-core/             # JitterTarget 2 tầng, AdaptiveResampler, Frame Pacer, AudioRouter, Recovery
│       ├── promirror-usb-ios/          # Bộ thu hình & âm thanh iOS cắm dây CMIO Pure Rust 64-bit (libusb0)
│       ├── promirror-airplay/          # Giao thức AirPlay RTSP / FairPlay / Mirror / RTP Audio Pure Rust
│       ├── promirror-airplay-bridge/   # Bridge 32-bit tối giản cho FairPlay & RAOP AAC-ELD (hooks IAT & dequeue PLC)
│       ├── promirror-vcam/             # DirectShow / Media Foundation 4-slot Virtual Camera DLL (promirror_vcam.dll)
│       ├── promirror-ipc/              # Shared Memory Ring Buffer không khoá & H.264 SPS Zero-Reorder Patcher
│       └── promirror-engine-x64/       # Engine giải mã/hiển thị độc lập cho kiểm thử
└── installer/
    └── ProMirror_Rust_Setup.iss        # Script đóng gói Inno Setup 6
```

---

## Tự biên dịch từ mã nguồn

### Yêu cầu
- **Rust toolchain** (MSVC) với cả 2 target:
  ```powershell
  rustup target add x86_64-pc-windows-msvc i686-pc-windows-msvc
  ```
- **Visual Studio Build Tools** (C++ Desktop / Windows SDK).
- **Inno Setup 6** (nếu cần build file cài đặt `ProMirror_Setup_*.exe`).

### Lệnh kiểm thử & biên dịch
```powershell
Set-Location rust-engine

# 1. Chạy toàn bộ bộ kiểm thử tự động (113 tests, bao gồm shader HLSL D3D11, RFC 6762 mDNS & GitHub Updater)
cargo test --workspace --exclude promirror-airplay-bridge

# 2. Biên dịch ứng dụng chính 64-bit (Release)
cargo build --release -p promirror-app

# 3. Biên dịch Bridge 32-bit cho FairPlay/RAOP (Release)
cargo build --release --target i686-pc-windows-msvc -p promirror-airplay-bridge --bin promirror-bridge-x86

# 4. Biên dịch DLL Camera ảo 64-bit (khi cần cập nhật VCam)
cargo build --release -p promirror-vcam
```

---

## Nhật ký phiên bản gần đây

- **`v2.5.10`**: Chuyển chế độ **Hiển thị độ trễ cực thấp** từ `DXGI_PRESENT_ALLOW_TEARING` (vốn gây xé hình / sọc nhiễu khi xoay nhanh dưới lớp phủ DirectComposition) sang chuẩn **DWM Mailbox Mode (`DXGI_SWAP_EFFECT_FLIP_DISCARD` + `Present(0, 0)`)** — giữ nguyên độ trễ `~1 ms` nhưng hình ảnh ổn định tuyệt đối, **0 xé hình, 0 nhấp nháy**.
- **`v2.5.9`**: Tích hợp tính năng **tự động kiểm tra & cập nhật trực tiếp từ GitHub Releases** bằng WinHTTP native (mặc định bật, tuỳ chọn bật/tắt trong *Cài đặt chung*, luôn **hỏi xác nhận người dùng trước** kèm ghi chú phiên bản, thanh tiến trình tải trực tiếp & tự khởi chạy bộ cài nâng cấp).
- **`v2.5.8`**: Nâng cấp hệ thống phát hiện AirPlay 2 tầng tự phục hồi (ưu tiên Apple Bonjour + kiểm tra socket `DNSServiceRefSockFD` sống/chết + tự động fallback sang **Pure-Rust Multi-NIC mDNS RFC 6762/6763** hỗ trợ truy vấn unicast `QU` & đa card Wi-Fi/LAN/Hotspot); thêm `sc config "Bonjour Service" start= auto` trong bộ cài.
- **`v2.5.7`**: Nâng cấp toàn diện luồng âm thanh (sửa bộ đếm overdue + crossfade PLC 1,1 ms, đệm UDP 1 MiB, WASAPI `AVRT_PRIORITY_CRITICAL` + chu kỳ `2 ms`, tự hạ trễ sau Sleep/Wake, Jitter 2 tầng & hồi trễ nhanh gấp đôi).
- **`v2.5.6`**: Kết nối trực tiếp chế độ màu `Rực rỡ / Tiêu chuẩn` và đủ 5 thanh kéo GPU (thêm Nhiệt độ màu & Độ nét CAS) vào Output & VCam; đồng nhất toán học màu BT.709; khoá cửa sổ Output đúng tỉ lệ gốc pixel chẵn (`exact_native_even_bounds`) và gỡ thu nhỏ 2 lần.
- **`v2.5.5`**: Nâng cấp shader GPU lên **4×4 Lanczos-2 + Anti-Ringing + H.264 Left Chroma Siting**; dựng lại chuẩn khung Preview iPad 9-slice tích hợp camera, nút Home và cụm điều khiển trên viền trắng.
- **`v2.5.4`**: Phân tích nhị phân `libshairplay-1.dll`, loại bỏ vòng lặp spin 100% CPU và tình trạng khựng 348 ms khi rớt gói UDP âm thanh.
- **`v2.5.3`**: Đóng cửa sổ tức thì khi ngắt AirPlay chuẩn (clean EOF) và chuyển mượt từ AirPlay sang USB khi cắm cáp cùng một máy iPhone.
- **`v2.5.0`**: Hợp nhất nhánh Pure Rust 64-bit, tự nhận diện ưu tiên GPU rời (NVIDIA/AMD/Intel) và giải mã H.264 D3D11VA Zero-Copy.
