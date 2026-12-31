<div align="center">

<img src="rust-engine/crates/promirror-app/assets/logo.png" width="112" height="112" alt="ProMirror Logo" />

# ProMirror

**Phản chiếu màn hình iPhone & iPad sang Windows siêu mượt 60 FPS — độ trễ cực thấp cho Livestream & Gaming.**

*Pure Rust 64-bit • Direct3D 11 • D3D11VA Hardware Zero-Copy • AirPlay Wi-Fi & USB*

<p>
  <a href="README.md">English</a> •
  <b>Tiếng Việt</b>
</p>

<p>
  <a href="https://github.com/leduwn/ProMirror/releases/latest">
    <img src="https://img.shields.io/github/v/release/leduwn/ProMirror?style=for-the-badge&logo=github&color=0d83fb" alt="Latest Release" />
  </a>
  <a href="https://github.com/leduwn/ProMirror/releases">
    <img src="https://img.shields.io/github/downloads/leduwn/ProMirror/total?style=for-the-badge&color=22c55e" alt="Downloads" />
  </a>
  <a href="LICENSE">
    <img src="https://img.shields.io/github/license/leduwn/ProMirror?style=for-the-badge&color=f59e0b" alt="MIT License" />
  </a>
  <img src="https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-0078d4?style=for-the-badge&logo=windows" alt="Windows 10/11 x64" />
  <img src="https://img.shields.io/badge/Rust-Direct3D%2011-ea580c?style=for-the-badge&logo=rust" alt="Rust + D3D11" />
</p>

<p>
  <a href="#tính-năng-nổi-bật">Tính năng</a> •
  <a href="#tải-về--cài-đặt">Tải về</a> •
  <a href="#tối-ưu-cho-obs--tiktok-live-studio">OBS &amp; TikTok</a> •
  <a href="#kiến-trúc-hệ-thống">Kiến trúc</a> •
  <a href="#biên-dịch-từ-mã-nguồn">Biên dịch</a> •
  <a href="#giấy-phép">Giấy phép</a>
</p>

</div>

---

## Tổng quan

**ProMirror** là ứng dụng phản chiếu màn hình **iPhone / iPad sang Windows 64-bit** viết bằng Rust, tập trung tối đa vào **độ nét chuẩn tỉ lệ gốc**, **độ trễ siêu thấp (~1 ms pipeline GPU)** và **âm thanh WASAPI ổn định** cho streamer sử dụng **OBS Studio**, **TikTok LIVE Studio** và **Discord**.

Không cần bật *Developer Mode* trên iOS, tự động tận dụng phần cứng giải mã **NVIDIA NVDEC / AMD / Intel QuickSync**, hỗ trợ cùng lúc tối đa **4 thiết bị** và **4 Camera ảo độc lập**.

---

## Tính năng nổi bật

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>Kết nối kép AirPlay &amp; USB iOS</h3>
      <ul>
        <li><b>AirPlay Wi-Fi 60 FPS</b>: Hỗ trợ 720P / 1080P / 2K / 4K Gốc, khung vuông cân đối cho cả dọc &amp; ngang trên iPhone và iPad.</li>
        <li><b>Cắm dây USB CMIO (Pure Rust)</b>: Trễ cực thấp, không cần Developer Mode, tự chuyển tiếp tức thì từ AirPlay sang USB khi cắm cáp cùng máy.</li>
        <li><b>Phát hiện AirPlay 2 tầng tự phục hồi</b>: Ưu tiên Apple Bonjour chính chủ và tự động dự phòng bằng <b>Pure-Rust Multi-NIC mDNS (RFC 6762)</b> hỗ trợ truy vấn unicast <code>QU</code> trên mọi card Wi-Fi / LAN / Hotspot.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>Cửa sổ Output nét căng chuẩn tỉ lệ gốc</h3>
      <ul>
        <li><b>Tách biệt Preview &amp; Output</b>: Cửa sổ <code>ProMirror Output</code> thuần video không viền, không nút bấm, tách riêng hoàn toàn khỏi khung viền iPhone / iPad 9-slice.</li>
        <li><b>Shader GPU Direct3D 11</b>: Bộ lọc <b>4×4 Separable Lanczos-2 + Anti-Ringing</b>, 5-tap Catmull-Rom, chuẩn <b>H.264 Left Chroma Siting</b> và tăng nét <b>CAS</b>.</li>
        <li><b>Khoá pixel chẵn đúng tỉ lệ gốc</b>: Sai số tỉ lệ &lt; 0.15%, DWM Mailbox Mode (~1 ms, 0 xé hình), không viền đen trên OBS / TikTok.</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>Âm thanh WASAPI siêu ổn định</h3>
      <ul>
        <li><b>Ưu tiên thời gian thực</b>: Chạy trên MMCSS <code>Pro Audio</code> (<code>AVRT_PRIORITY_CRITICAL</code>) với <code>IAudioClient3</code> chu kỳ thấp tới <code>2.67 ms</code>, tự hồi phục sau Sleep/Wake.</li>
        <li><b>Chống giật &amp; trễ thấp</b>: Bộ đệm Jitter 2 tầng thông minh, Catmull-Rom Adaptive Resampler và crossfade PLC 1,1 ms khi rớt gói Wi-Fi.</li>
        <li><b>Định tuyến linh hoạt</b>: Chọn trực tiếp Loa, Tai nghe hoặc <b>VB-Cable (<code>CABLE Input</code>)</b>, tắt/mở tiếng &amp; chỉnh âm lượng 0–200%.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>Tiện ích chuyên cho Streamer</h3>
      <ul>
        <li><b>Chỉnh màu GPU thời gian thực</b>: Chế độ <i>Tiêu chuẩn / Rực rỡ</i>, 3 preset (<i>Gốc / PUBG Mobile / Dịu mắt</i>) và 5 thanh kéo (Độ sáng, Bão hòa, Tương phản, Nhiệt độ màu, Độ nét CAS) đồng bộ lên Output, Preview &amp; Camera ảo.</li>
        <li><b>4 Camera ảo độc lập</b>: <code>ProMirror Video 1..4</code> xuất trực tiếp NV12/YUY2 trên GPU, có công tắc Bật/Tắt giải phóng 100% tài nguyên.</li>
        <li><b>Tự động cập nhật GitHub Releases</b>: Kiểm tra bản mới qua WinHTTP native (mặc định bật, luôn hỏi xác nhận trước khi tải &amp; cài).</li>
      </ul>
    </td>
  </tr>
</table>

---

## Tải về & Cài đặt

Tải bản phát hành mới nhất tại [**GitHub Releases**](https://github.com/leduwn/ProMirror/releases/latest):

| Phiên bản | Phù hợp cho | Bao gồm |
| :--- | :--- | :--- |
| **`ProMirror_Setup_v*.exe`** *(Khuyến nghị)* | Người dùng phổ thông &amp; Streamer | Cài đặt 1 chạm, tự cài Apple Bonjour + bật `Automatic`, VC++ Runtime, đăng ký 4 Camera ảo &amp; mở Firewall. |
| **`ProMirror-Portable-v*.zip`** | Dùng ngay không cần cài đặt | Giải nén và chạy `ProMirror.exe`; vẫn phát sóng AirPlay ngay cả trên máy chưa cài Bonjour nhờ Pure-Rust mDNS. |

### Yêu cầu hệ thống
- **Hệ điều hành**: Windows 10 / Windows 11 (64-bit).
- **Thiết bị**: iPhone / iPad (iOS / iPadOS hỗ trợ Screen Mirroring AirPlay hoặc kết nối cáp Lightning / USB-C).
- **Đồ hoạ**: GPU hỗ trợ Direct3D 11 (tự động ưu tiên NVIDIA NVDEC / AMD GPU rời, tối ưu sẵn cho Intel QuickSync).

---

## Tối ưu cho OBS & TikTok LIVE Studio

### 1. Quay cửa sổ Output *(Khuyến nghị — Nét nhất, độ trễ thấp nhất)*
1. Thêm nguồn **Window Capture (Quay cửa sổ)** trong OBS Studio hoặc TikTok LIVE Studio.
2. Chọn cửa sổ **`ProMirror Output - <Tên iPhone/iPad>`**.
3. Trong *Cài đặt chung* của ProMirror:
   - Bật **Ẩn khung viền điện thoại** để cửa sổ Output đạt độ phân giải vật lý tối đa trên màn hình.
   - Bật **Hiển thị độ trễ cực thấp (~1ms, Mailbox chống xé hình)** để có độ phản hồi nhanh nhất *(chỉ tắt mục này nếu dùng phiên bản OBS/TikTok cũ bị đen màn hình)*.

### 2. Dùng Camera ảo *(Zoom, Discord, TikTok Camera)*
1. Vào **Cài đặt phản chiếu điện thoại** → bật **Camera ảo** *(bấm **Đăng ký 4 Camera ảo** một lần nếu dùng bản Portable)*.
2. Chọn nguồn **`ProMirror Video`** (hoặc `ProMirror Video 2..4` khi chiếu nhiều máy cùng lúc).

### Phím tắt nhanh

| Phím tắt | Thao tác |
| :--- | :--- |
| `F11` / Nhấp đúp màn hình | Bật / Tắt Toàn màn hình |
| `Esc` | Thoát Toàn màn hình / Đóng Cài đặt |
| `Ctrl + R` | Xoay màn hình 90° |
| `Ctrl + S` | Chụp ảnh màn hình gốc từ GPU (PNG / JPG) |
| `Ctrl + W` | Bật / Tắt Bảng vẽ chú thích (Whiteboard) |
| `Ctrl + M` | Tắt / Bật tiếng nhanh |

---

## Kiến trúc hệ thống

```mermaid
flowchart LR
    subgraph iOS["iPhone / iPad"]
        AP["AirPlay Wi-Fi\n(H.264 + RAOP Audio)"]
        USB["USB Cable\n(CMIO H.264 + 48kHz LPCM)"]
    end

    subgraph Capture["Thu nhận & Giải mã"]
        BR["Discovery & RAOP\n(Bonjour + Pure-Rust mDNS)"]
        DEC["D3D11VA Hardware Zero-Copy\n(NVDEC / AMD / QuickSync)"]
        AUD["WASAPI Engine\n(Jitter 2 tầng + Catmull-Rom)"]
    end

    subgraph Render["GPU Direct3D 11"]
        SH["HLSL Shader\nLanczos-2 + AR + CAS + BT.709"]
        OUT["ProMirror Output\n(Mailbox ~1ms, Tỉ lệ gốc)"]
        PRE["Preview Window\n(DirectComposition Bezel)"]
        VCAM["Virtual Camera 1..4\n(NV12 / YUY2 SHM)"]
    end

    AP --> BR
    BR --> DEC
    BR --> AUD
    USB --> DEC
    USB --> AUD
    DEC --> SH
    SH --> OUT
    SH --> PRE
    SH --> VCAM
```

### Cấu trúc mã nguồn

```text
ProMirror/
├── rust-engine/
│   ├── shaders/
│   │   ├── nv12_to_bgra_bt709.hlsl      # Lanczos-2 + Anti-Ringing + Catmull-Rom + CAS + BT.709 Color Grading
│   │   └── nv12_to_yuy2_bt709.hlsl      # Xuất NV12 / YUY2 trực tiếp trên GPU cho Camera ảo
│   └── crates/
│       ├── promirror-app/               # Ứng dụng 64-bit chính (UI egui/D3D11, Output/Preview, WinHTTP Updater)
│       ├── promirror-media/             # D3D11Context, giải mã H.264 D3D11VA Zero-Copy, GPU Processor & VCam Exporter
│       ├── promirror-audio/             # WASAPI IAudioClient3 độ trễ thấp, theo dõi đổi thiết bị nóng, MMCSS Pro Audio
│       ├── promirror-core/              # RFC 6762 mDNS codec, JitterTarget 2 tầng, AdaptiveResampler, Pacer, Recovery
│       ├── promirror-usb-ios/           # Bộ thu hình & âm thanh iOS cắm dây CMIO Pure Rust 64-bit (libusb0)
│       ├── promirror-airplay/           # Giao thức AirPlay RTSP / FairPlay / Mirror / RTP Audio Pure Rust
│       ├── promirror-airplay-bridge/    # Bridge 32-bit tối giản cho FairPlay & RAOP AAC-ELD (IAT hooks + Multi-NIC mDNS)
│       ├── promirror-vcam/              # DirectShow / Media Foundation 4-slot Virtual Camera DLL
│       └── promirror-ipc/               # Shared Memory Ring Buffer không khoá & H.264 SPS Zero-Reorder Patcher
├── installer/
│   └── ProMirror_Rust_Setup.iss         # Script đóng gói Inno Setup 6
└── LICENSE                              # Giấy phép MIT
```

---

## Biên dịch từ mã nguồn

### Yêu cầu môi trường
- **Rust** (MSVC toolchain) với đủ 2 target:
  ```powershell
  rustup target add x86_64-pc-windows-msvc i686-pc-windows-msvc
  ```
- **Visual Studio Build Tools** (Desktop development with C++ & Windows 10/11 SDK).
- **Inno Setup 6** *(tuỳ chọn, để đóng gói bộ cài `ProMirror_Setup_*.exe`)*.

### Kiểm thử & Biên dịch

```powershell
Set-Location rust-engine

# Chạy toàn bộ bộ kiểm thử tự động (bao gồm biên dịch HLSL D3D11, mDNS RFC 6762, Jitter & Updater)
cargo test --workspace --exclude promirror-airplay-bridge

# Build ứng dụng chính 64-bit (Release)
cargo build --release -p promirror-app

# Build Bridge 32-bit cho AirPlay FairPlay & RAOP (Release)
cargo build --release --target i686-pc-windows-msvc -p promirror-airplay-bridge --bin promirror-bridge-x86

# Build DLL Camera ảo 64-bit (khi cần cập nhật promirror_vcam.dll)
cargo build --release -p promirror-vcam
```

---

## Giấy phép

Mã nguồn trong kho lưu trữ này được phát hành theo [**Giấy phép MIT**](LICENSE) — `Copyright (c) 2026 leduwn`.

> **Lưu ý về thành phần bên thứ ba (Third-Party Notices)**: Các gói cài đặt phát hành ở mục *Releases* có thể đính kèm một số thành phần runtime bên thứ ba (như Apple Bonjour, Microsoft Visual C++ Redistributable, `libshairplay-1` / LGPLv2.1 và các thư viện giải mã âm thanh đi kèm); các thành phần này tuân theo giấy phép gốc của từng nhà phát hành tương ứng.
