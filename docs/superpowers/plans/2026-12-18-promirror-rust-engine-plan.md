# ProMirror Rust Engine — Kế hoạch Thực thi & Sổ Tay Nối Tiếp

- **Ngày lập**: 2026-12-18
- **Tài liệu kiến trúc bắt buộc đọc trước**: [2026-12-18-promirror-rust-engine-architecture.md](../specs/2026-12-18-promirror-rust-engine-architecture.md)
- **Thư mục đích của dự án Rust mới**: `D:\App\ProMirror\rust-engine\` *(độc lập với `src\Core` C#, không làm hỏng bản ProMirror C# đang chạy)*

---

## 0. Quy trình Nối Tiếp giữa các Phiên (Session Handover Protocol)

> [!IMPORTANT]
> Nếu bạn là một phiên làm việc mới (sau khi phiên trước hết token):
> 1. Đọc mục **Progress Ledger** ở ngay bên dưới để xác định đúng **Task đầu tiên chưa đánh dấu `[x]`**.
> 2. Đọc lại mục **3 (Verified ABI & IAT)** và mục **7 (Pitfalls)** trong file kiến trúc đi kèm.
> 3. **KHÔNG** sửa đổi bất kỳ DLL gốc nào trong `D:\App\ProMirror\native-core\`.
> 4. Sau mỗi Task hoàn thành: chạy đúng lệnh **Kiểm chứng (Verify)** của Task đó, ghi kết quả đo thực tế vào mục **Progress Ledger**, rồi mới chuyển Task tiếp theo.
> 5. Lưu ý Shell máy này là **Windows PowerShell 5.1** (dùng `;`, không dùng `&&`, không ghi UTF-8 BOM bằng `Set-Content -Encoding UTF8`).

### Progress Ledger (Cập nhật tại đây sau mỗi bước)
- [x] **Pha 0** *(2026-12-18 — DONE)*: Đã cài `i686-pc-windows-msvc`, dựng Cargo workspace tại `D:\App\ProMirror\rust-engine\`, viết xong `promirror-ipc` (Shared Memory SPSC RingBuf + `PacketHeader` + H.264 SPS & AVCC→Annex-B parser). Verify: `cargo test -p promirror-ipc` PASS **3/3** trên **cả `x86_64-pc-windows-msvc` và `i686-pc-windows-msvc`** (bao gồm test trên 37 byte `avcC` thật của iPhone 13 Pro ra đúng `648x1400`).
- [x] **Pha 1** *(2026-12-18 — DONE & VERIFIED ON REAL iPhone14,2)*:
  - [x] Task 1.1–1.2: `promirror-airplay-bridge` (`i686`) với compile-time ABI assertions (`880`/`0x30C`/`0x34C`/`0x36C`/`64`/`520`), 5/5 network IAT hooks + 10/10 `WXMedia.dll` IAT hooks, `PreserveTimerResolution`, `HighFPS=1`, GUID 31 ký tự mới mỗi phiên, `on_connect_info -> 1`, `CheckWindowExist` động, Win32 message loop + `Ctrl+C` gọi `StopAirplay()`.
  - [x] Task 1.3 (real iPhone test): Đã kết nối thật với **iPhone 13 Pro (`iPhone14,2`, iOS 27.2)** qua Bonjour (đã mở Firewall cho `promirror-airplay-bridge.exe` và `mDNSResponder.exe` trên `Profile Any`). Hút thành công **9.6 MB** raw H.264 vào `D:\App\ProMirror\rust-engine\sample_live.h264` mà **không dùng `WXMedia.dll` decode/render**. Đã xác nhận bitstream AirPlay là **`avcC` (37B, profile High L4.0) + AVCC 4-byte length-prefixed NALUs**, và đã bổ sung bộ chuẩn hóa **AVCC → Annex-B** vào `promirror-ipc` + `media_hooks.rs` (lưu ý: chỉ cần dừng cửa sổ bridge đang mở rồi `cargo build -p promirror-airplay-bridge --target i686-pc-windows-msvc` để cập nhật `.exe`).
- [x] **Pha 2** *(2026-12-18 — DONE & BENCHMARKED ON INTEL iGPU)*:
  - Đã dựng xong `promirror-media` (`x86_64`): `d3d11_ctx.rs` (tự chọn GPU tối ưu qua `IDXGIFactory6` cho cả máy có card rời GTX/RTX lẫn máy chỉ có iGPU, có fallback WARP), `mf_decoder.rs` (Media Foundation D3D11VA zero-copy + `MF_LOW_LATENCY` + `MF_MT_MINIMUM_DISPLAY_APERTURE` + tự fallback CPU NV12), `gpu_processor.rs` + `shaders/nv12_to_bgra_bt709.hlsl` (BT.709, xoay GPU 0/90/180/270°), `preview.rs` (DXGI Flip-Model `FLIP_DISCARD` + `ALLOW_TEARING`, không dùng `WS_EX_LAYERED`), `scheduling.rs` (`PreserveTimerResolution` + MMCSS `"Games"`), và binary `promirror-preview.exe`.
  - **Verify thực tế trên 170.8 MB bitstream iPhone 13 Pro (`sample_live.h264`, 1743 frames `648x1400`, máy dev chỉ có Intel iGPU)**:
    - **Luồng Hardware Zero-Copy (mặc định)**: `1743/1743` frames D3D11VA (`cpu_fallback=0`), **`1534.4 FPS`**, `avg_decode_ms=0.62 ms`, `avg_gpu_shader_ms=0.01 ms`, `EXIT_CODE=0`.
    - **Luồng Software Decode + GPU Shader Fallback (`--sw-decode`)**: `1743/1743` frames (`cpu_fallback=1743`), **`197.1 FPS`**, `avg_decode_ms=4.20 ms`, `avg_gpu_shader_ms=0.73 ms`, `EXIT_CODE=0`.
  - Đã build xong `--release` cho cả `promirror-airplay-bridge.exe` (`i686`), `promirror-probe.exe` (`x64`), `promirror-preview.exe` (`x64`).
- [x] **Pha 3** *(2026-12-18 — BUILT & BENCHMARKED; sẵn sàng đăng ký VCam test vào OBS / TikTok LIVE Studio)*:
  - [x] Task 3.1: `promirror-ipc/src/vcam_shm.rs` — Triple-buffer lock-free seqlock Shared Memory hỗ trợ song song `Global\ProMirror_VCam_Frames` (SDDL cho `LOCAL SERVICE` + `ALL APPLICATION PACKAGES`) và fallback tự động sang file-backed coherent shared memory `C:\ProgramData\ProMirror\vcam_frames.shm` cho user thường không cần Admin lúc chạy. Verify: `cargo test -p promirror-ipc` PASS **4/4** trên cả `x86_64` và `i686`.
  - [x] Task 3.2: `promirror-vcam` (`promirror_vcam.dll`, 186 KB, `x64` COM DLL cho Windows 11 `MFCreateVirtualCamera`) triển khai `DllGetClassObject`, `IClassFactory`, `IMFActivate`, `IMFMediaSourceEx`, `IMFMediaStream2` hỗ trợ `NV12` & `YUY2` chuẩn `BT.709` ở `60/90/120 FPS` (`1920x1080`, `1728x1080`, `1080x1920`, `1280x720`), tự động letterbox/convert khi iPhone xoay máy và phát khung standby mượt khi chưa kết nối; kèm `promirror-vcam-host.exe` + `scripts\register-vcam.ps1` / `unregister-vcam.ps1`.
  - [x] GPU Direct YUV Exporter (`promirror-media/src/vcam_export.rs` + `shaders/nv12_to_yuy2_bt709.hlsl`): xuất thẳng `NV12` / `YUY2` trên GPU không qua trung gian RGB (tránh suy hao màu). **Benchmark thực tế trên Intel iGPU (1743 frames iPhone thật)**:
    - Full pipeline + **VCam `YUY2 1920x1080`**: **`500.6 FPS`** (`decode=0.47 ms`, `preview=0.02 ms`, `vcam_export=1.49 ms` → tổng **1.98 ms/frame**).
    - Full pipeline + **VCam `NV12 1920x1080`**: **`376.5 FPS`** (`decode=0.48 ms`, `preview=0.02 ms`, `vcam_export=2.14 ms` → tổng **2.64 ms/frame**).
  - [x] Task 3.3: `promirror-audio` (`x64`) — WASAPI event-driven low-latency (`MMCSS("Pro Audio")`), bộ resample Hermite 4 điểm `44.1→48kHz` chống trôi tiếng ±0.25%, tự nhận diện Loa mặc định và `VB-Cable (CABLE Input)`. Verify: `cargo test -p promirror-audio` PASS + `promirror-audio-cli.exe --list` liệt kê chuẩn `[0] Speakers (Realtek(R) Audio)`.
  - *(Chờ user chạy 1 lần `scripts\register-vcam.ps1` bằng PowerShell Admin để đăng ký CLSID vào HKLM và test chọn `ProMirror Video` trong OBS / TikTok LIVE Studio).*
- [x] **Pha 4** *(2026-12-18 — HYBRID ARCHITECTURE DONE & SMOKE-TESTED)*:
  - Theo yêu cầu giữ nguyên **100% giao diện ProMirror hiện tại** nhưng đẩy toàn bộ phần lõi nặng sang Rust 64-bit:
  - Đã build `promirror_airplay_hook.dll` (`i686`, 131 KB) nạp in-process trong `ProMirror.exe`, chặn 10/10 IAT `WXMedia.dll` trên `libairplay.dll` và truyền `HWND` + góc xoay + cài đặt qua `control.rs` (`Local\ProMirror_Ctrl_<session>`, 128B lock-free).
  - Đã build `promirror-engine-x64.exe` (`x86_64`, 887 KB) chạy ngầm gắn Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), tự nhúng cửa sổ con DXGI Flip-Model (`WS_CHILD | WS_CLIPSIBLINGS`, `WM_NCHITTEST -> HTTRANSPARENT` xuyên chuột/kéo thả/toolbar) vào đúng `DisplayCtrliOS.Handle` của UI ProMirror, đồng thời giải mã D3D11VA Zero-Copy, xuất Windows 11 Virtual Camera (`ProMirror Video`) và WASAPI Audio 44.1→48kHz.
  - Đã nối `RustEngineBridge.cs` vào `AirPlayLib.cs`, `AirPlayServiceMgr.cs`, `AppMainForm.cs`, `AppleMirrorContentForm.cs`, `AppSettings.cs` (`HighFPS=1` mặc định, `SO_RCVBUF=4 MiB`, tự fallback nếu thiếu file Rust).
  - Đã đóng gói bản hoàn chỉnh tại `D:\App\ProMirror\dist\ProMirror-Rust-Hybrid\` (qua `scripts\stage-hybrid-promirror.ps1`, không chạm vào `ProMirror-1.0.4` hay `native-core\`).
  - **Smoke-test & Bugfix thực tế với iPhone thật (2026-12-18)**:
    - Chạy `D:\App\ProMirror\dist\ProMirror-Rust-Hybrid\ProMirror.exe` → `Start airplay ret: 0, port:46666`, `promirror-engine-x64.exe` tự bật sạch (64 MB RAM), tắt `ProMirror.exe` → Job Object tự dọn sạch **0 zombie process**.
    - **Fix 1 (59% AVCC P-frame bug)**: Đã loại bỏ việc gọi 3-byte `is_annexb()` trên luồng `avcC` (vốn trùng với header độ dài `00 00 01 xx` của các gói P-frame `256..511` byte) và bổ sung `feed_annexb_and_drain` retry trên `MF_E_NOTACCEPTING`.
    - **Fix 2 (xoay dọc ↔ ngang — verified tại `libairplay.dll @ 0x1005613A`)**: Khi xoay iPhone, `libairplay.dll` truyền thẳng gói `avcC` 37 byte mới vào `WXH264DecSendPacket`. Đã bắt chính xác `avcC` giữa luồng → gửi `KIND_STREAM_RESET` + `KIND_H264_EXTRADATA` mới → ghép `[SPS][PPS]` vào đầu IDR mới → tự bắn `VideoSizeChanged(w, h)` về `AppleMirrorContentForm.OnAirplayReportWindowChange` để khung iPhone tự xoay ngang/dọc tức thì.
    - **Fix 3 (chống giật, lag & mờ — `ProMirror-Rust-Hybrid-v2`)**:
      - Cắt hoàn toàn việc chạy `GpuVcamExporter` + `Map(READ)` stall + ghi 250 MB/s ra `vcam_frames.shm` khi chưa mở Virtual Camera; nâng cấp `GpuVcamExporter` sang ping-pong double-buffered staging khi VCam hoạt động.
      - Đổi `EmbeddedDxgiView` sang **Triple-Buffer `FLIP_DISCARD` (`BufferCount=3`, `SetMaximumFrameLatency(1)`) + `Present(1,0)` đồng bộ VSync DWM** và đồng bộ `SetParent` trước khi tạo SwapChain.
      - Nâng cấp `shaders/nv12_to_bgra_bt709.hlsl` từ bilinear lên **Fast 5-tap Catmull-Rom Bicubic + CAS micro-sharpening** (`BT.709 Full Range`, mặc định `full_range=true` khớp VUI SPS iPhone 13 Pro). Benchmark Intel iGPU: **`1595.4 FPS`** (`0.59 ms` decode + `0.02 ms` shader) và **`524.1 FPS`** khi xuất kèm VCam `YUY2 1080p`.
      - Ép `HighFPS=1` cả trong `AirPlayServiceMgr.cs` lẫn `Config.ini` (không BOM), cấp timestamp đơn điệu cho MFT và ghi telemetry thực tế ra `%APPDATA%\ProMirror\ProMirror\log\rust-engine.log`.
  - *(Bước tiếp theo chờ user test: kết nối iPhone thật vào bản `ProMirror-Rust-Hybrid\ProMirror.exe`, chạy 1 lần `register-vcam.ps1` Admin để test `ProMirror Video` trong OBS / TikTok LIVE Studio, và copy thư mục sang máy GTX 1660 test thực chiến).*
- [ ] **Pha 5**: Thay hẳn `libwxaus.dll` bằng `promirror-ios-usb` (iOS USB QuickTime CMIO 100% Rust x64) + mở cổng Custom LAN Ingest 90/120fps

---

## 1. Cấu trúc Cargo Workspace chuẩn (`D:\App\ProMirror\rust-engine\`)

```text
D:\App\ProMirror\rust-engine\
├── Cargo.toml                         # Workspace root (resolver = "2")
├── crates\
│   ├── promirror-ipc\                 # (x86 + x64) #[repr(C)] RingBuffer Shared Memory, PacketHeader, Events, SpsParser
│   ├── promirror-airplay-bridge\      # (i686 ONLY) Nạp libairplay.dll, IAT hooks (mạng + WXMedia), đẩy raw H.264/PCM vào IPC
│   ├── promirror-media\               # (x64) D3D11Device, D3D11VA MF MFT Decoder, HLSL BT.709/Scale/Rotate, DXGI Flip Preview
│   ├── promirror-audio\               # (x64) SPSC ringbuf, rubato 44.1->48kHz adaptive drift, WASAPI output (Loa / VB-Cable)
│   ├── promirror-vcam\                # (x64 cdylib) COM DLL cho Windows 11 MFCreateVirtualCamera (NV12/YUY2 BT.709 60/90/120fps)
│   ├── promirror-ios-usb\             # (x64, Pha 5) iOS USB QuickTime CMIO (usbmuxd/Valeria) thuần Rust
│   └── promirror-app\                 # (x64 bin) App chính: egui UI + Telemetry + quản lý vòng đời bridge + VCam + Audio
├── scripts\
│   ├── build-all.ps1                  # Build cả i686 bridge + x64 vcam DLL + x64 app, copy vào dist\
│   ├── register-vcam.ps1              # (Admin) Đăng ký CLSID promirror_vcam.dll vào HKLM
│   └── unregister-vcam.ps1            # (Admin) Gỡ đăng ký COM DLL sạch sẽ
└── shaders\
    ├── nv12_to_bgra_bt709.hlsl        # Preview + Rotate 0/90/180/270 + Bicubic/Lanczos
    └── nv12_to_yuy2_bt709.hlsl        # Compute Shader đóng gói NV12 -> YUY2 4:2:2 cho Virtual Camera
```

> [!NOTE]
> Vì `promirror-airplay-bridge` biên dịch cho `i686-pc-windows-msvc` còn phần còn lại biên dịch cho `x86_64-pc-windows-msvc`, `Cargo.toml` ở root để `default-members` là các crate `x64`, và luôn build bridge bằng `--target i686-pc-windows-msvc -p promirror-airplay-bridge`.

---

## 2. Chi tiết Thực thi Từng Pha

### Pha 0 — Chuẩn bị Toolchain, Workspace & `promirror-ipc` (100% test không cần iPhone)

#### Task 0.1: Bổ sung target Rust 32-bit (`i686-pc-windows-msvc`)
- **Lệnh chạy**:
  ```powershell
  rustup target add i686-pc-windows-msvc
  rustup target list --installed
  ```
- **Verify**: Danh sách có cả `x86_64-pc-windows-msvc` và `i686-pc-windows-msvc`.

#### Task 0.2: Khởi tạo Cargo Workspace và crate `promirror-ipc`
- **Tạo files**:
  - `rust-engine\Cargo.toml`
  - `rust-engine\crates\promirror-ipc\Cargo.toml`
  - `rust-engine\crates\promirror-ipc\src\lib.rs` (gồm `ring.rs`, `protocol.rs`, `sps.rs`, `win_sec.rs`)
- **Yêu cầu kỹ thuật bắt buộc**:
  1. `RingHeader` căn lề 64 byte (`#[repr(C, align(64))]`), `PacketHeader` 40 byte (`#[repr(C)]`), **không dùng `usize`**.
  2. Unit test khẳng định `size_of::<RingHeader>() == 128`, `size_of::<PacketHeader>() == 40` khớp nhau trên **cả 2 target** (`i686` và `x86_64`).
  3. Cài đặt SPSC lock-free ring buffer trên Windows Shared Memory (`CreateFileMappingW` / `OpenFileMappingW` + `MapViewOfFile` + `AutoResetEvent` wake-up) xử lý đúng trường hợp wrap-around cuối buffer (ghi 1 marker padding nếu gói không đủ chỗ ở đuôi, rồi ghi từ offset 0 để tránh chia đôi payload).
  4. Cài đặt module `sps.rs`: parser Exp-Golomb đọc `width`, `height`, `crop` (`frame_crop_*_offset`), `video_full_range_flag`, `matrix_coefficients` từ H.264 SPS NALU (và chuẩn hóa AVCC ↔ Annex-B).
- **Verify**:
  ```powershell
  cargo test -p promirror-ipc --target x86_64-pc-windows-msvc
  cargo test -p promirror-ipc --target i686-pc-windows-msvc
  ```
- **Definition of Done**: 100% test pass trên cả `x86_64` và `i686`; test ghi/đọc vòng lặp 10.000 gói H.264 giả lập qua Shared Memory với 0 gói sai lệch, độ trễ median < 0.2 ms.

---

### Pha 1 — `promirror-airplay-bridge` (Rust `i686`) & Hút Raw H.264/PCM từ iPhone thật

#### Task 1.1: Định nghĩa ABI `libairplay.dll` & Compile-time Assertions
- **Tạo files**:
  - `rust-engine\crates\promirror-airplay-bridge\src\abi.rs`
- **Yêu cầu kỹ thuật**:
  - Khai báo đúng `AirplayManagerStruct`, `WindowShowStruct`, `ConnectStatusStruct`, `WindowPixel` theo Mục 3.3 của Spec.
  - Bắt buộc có `const` assert kiểm tra kích thước & offset lúc biên dịch:
    - `size_of::<AirplayManagerStruct>() == 880`
    - `offset_of!(AirplayManagerStruct, m_uid) == 0x30C`
    - `offset_of!(AirplayManagerStruct, cb_window_status) == 0x34C`
    - `offset_of!(AirplayManagerStruct, cb_check_window_exist) == 0x36C`
    - `size_of::<WindowShowStruct>() == 64`
    - `size_of::<ConnectStatusStruct>() == 520`
  - **Verify**: `cargo check -p promirror-airplay-bridge --target i686-pc-windows-msvc` biên dịch sạch 0 lỗi.

#### Task 1.2: Cài đặt IAT Hook An toàn (Mạng + Loader + `WXMedia.dll`)
- **Tạo files**:
  - `rust-engine\crates\promirror-airplay-bridge\src\iat_hook.rs`
  - `rust-engine\crates\promirror-airplay-bridge\src\net_hooks.rs`
  - `rust-engine\crates\promirror-airplay-bridge\src\media_hooks.rs`
- **Yêu cầu kỹ thuật**:
  - Hàm `patch_iat_if_matches(hmodule, rva, expected_proc, replacement, name)`: đọc con trỏ hiện tại ở `hmodule + rva`; chỉ gọi `VirtualProtect(PAGE_READWRITE)` → ghi đè → khôi phục protect nếu `current == expected_proc`. Nếu lệch thì log lỗi rõ ràng và từ chối patch.
  - Port 5 hook mạng/loader từ [AirPlayLib.cs](file:///D:/App/ProMirror/src/Core/Apowersoft/ApowerMirror/AirPlay/AirPlayLib.cs):
    - `LoadLibraryExW` (`0x0B2070`), `SendARP` (`0x0B2040`), `gethostbyname` (`0x0B22F4`), `setsockopt` trên `libairplay.dll` (`0x0B22A4`) và `libshairplay-1.dll` (`0x03218C` — đặt `SO_RCVBUF = 4 MiB`, `TCP_NODELAY = 1`).
  - Cài đặt 10 hook `WXMedia.dll` trên `libairplay.dll` theo bảng Mục 3.2 của Spec:
    - `WXH264DecCreate` (`0x0B2374`): lưu & gửi `H264_EXTRADATA`, in hex 32 byte đầu lần đầu chạy để xác nhận Annex-B vs AVCC.
    - `WXH264DecSendPacket` (`0x0B2384`): tách W/H bằng `sps.rs` (hoặc gọi `H264GetSize` gốc), đẩy raw H.264 + `pts` + `QPC` vào `VideoRing`, trả `1`.
    - `WXH264DecGetWidth` (`0x0B237C`) / `WXH264DecGetHeight` (`0x0B2380`): trả W/H hiện tại.
    - `WXH264DecGetFrame` (`0x0B2388`): trả `ptr::null_mut()` để ngắt sạch đường render D3D9/SDL của `WXMedia.dll`.
    - `WXH264DecDestroy` (`0x0B2378`): gửi `STREAM_RESET` và dọn handle.
    - `WXSoundPlayerCreate` (`0x0B2324`), `WXSoundPlayerWriteData` (`0x0B2328`), `WXSoundPlayerDestroy` (`0x0B232C`): đẩy raw PCM vào `AudioRing`.
    - `WXH264DecSetHw` (`0x0B236C`): no-op.
  - Tạo 1 hidden dummy message-only `HWND` (`HWND_MESSAGE`) trả về cho `cb_get_parent_hwnd` để `libairplay.dll` không bị null handle.
  - Gọi `SetDisplayHighFPS(1)` trước và sau `StartAirplay`.

#### Task 1.3: Binary CLI Smoke Test + Đo kiểm với iPhone thật
- **Tạo files**:
  - `rust-engine\crates\promirror-airplay-bridge\src\main.rs`
  - Một tool CLI nhỏ `promirror-probe` (x64) đọc từ Shared Memory và in telemetry mỗi 1 giây:
    `[IPC] video rx=59.9 FPS | 2560x1184 | bitrate=14.2 Mbps | audio=44100Hz 2ch | ipc_lat=0.14 ms | drop=0`
- **Verify**:
  1. Build: `cargo build --release -p promirror-airplay-bridge --target i686-pc-windows-msvc`
  2. Chạy `promirror-probe` + `promirror-airplay-bridge` trỏ tới `D:\App\ProMirror\native-core\`.
  3. Dùng `dns-sd -B _airplay._tcp` xác nhận dịch vụ `ProMirror-Rust[...]` xuất hiện.
  4. Mở iPhone thường → Screen Mirroring → chọn `ProMirror-Rust[...]`.
- **Definition of Done**:
  - Kết nối iPhone thật thành công, không crash, không tạo cửa sổ D3D9 của `WXMedia.dll`.
  - Nhận liên tục ~60fps H.264 + 44.1kHz PCM qua Shared Memory, CPU của bridge < 2%, xoay dọc/ngang cập nhật đúng kích thước.
  - *(Tùy chọn verify bitstream)*: lưu thử 5 giây raw H.264 ra file `.h264`, mở bằng `ffplay` hoặc `VLC` xem phát rõ nét không lỗi.

---

### Pha 2 — `promirror-media` (Rust `x86_64`): D3D11VA + HLSL BT.709 + DXGI Flip-Model Preview

#### Task 2.1: Khởi tạo D3D11 Device + `IMFDXGIDeviceManager` + Timer/MMCSS
- **Tạo files**:
  - `rust-engine\crates\promirror-media\src\d3d11_ctx.rs`
  - `rust-engine\crates\promirror-media\src\scheduling.rs` (`PreserveTimerResolution` + `AvSetMmThreadCharacteristicsW`)
- **Yêu cầu kỹ thuật**:
  - Hỗ trợ liệt kê adapter DXGI và tự ưu tiên GPU rời (GTX 1660) hoặc GPU mặc định (Intel Graphics).
  - Bật `D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT` + multithread protection.

#### Task 2.2: Media Foundation D3D11VA H.264/HEVC Decoder
- **Tạo files**:
  - `rust-engine\crates\promirror-media\src\mf_decoder.rs`
- **Yêu cầu kỹ thuật**:
  - Nạp `CLSID_CMSH264DecoderMFT`, gắn `IMFDXGIDeviceManager` (`MFT_MESSAGE_SET_D3D_MANAGER`), bật `CODECAPI_AVLowLatencyMode = TRUE` và `MF_LOW_LATENCY = TRUE`.
  - Xử lý đầy đủ `MF_E_TRANSFORM_STREAM_CHANGE` (đổi hướng dọc ↔ ngang không phá `ID3D11Device`), đọc `MF_MT_MINIMUM_DISPLAY_APERTURE` để cắt đúng kích thước hiển thị (không lộ viền padding 16px).
  - Trả thẳng `ID3D11Texture2D` (NV12, nằm trong VRAM) + `subresource_index` + `pts_us` + `capture_qpc`.
  - Cài đặt **Latest-Frame Mailbox** (1 slot) với bộ đếm `dropped_after_decode`.

#### Task 2.3: HLSL Shaders & DXGI Flip-Model Preview
- **Tạo files**:
  - `rust-engine\shaders\nv12_to_bgra_bt709.hlsl`
  - `rust-engine\shaders\nv12_to_yuy2_bt709.hlsl`
  - `rust-engine\crates\promirror-media\src\gpu_processor.rs`
  - `rust-engine\crates\promirror-media\src\preview.rs`
- **Yêu cầu kỹ thuật**:
  - Biên dịch HLSL lúc build (`D3DCompile` hoặc nhúng bytecode `.cso`) để khởi động tức thì.
  - Pixel Shader đọc trực tiếp `R8_UNORM` + `R8G8_UNORM` từ texture NV12 của decoder → chuyển BT.709 (Full/Limited theo VUI) → hỗ trợ xoay 0/90/180/270° + lọc Bicubic/Lanczos.
  - SwapChain dùng `DXGI_SWAP_EFFECT_FLIP_DISCARD` + `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING`, `Present(0, DXGI_PRESENT_ALLOW_TEARING)`.
- **Verify**:
  - Nạp file `.h264` quay từ Pha 1 (hoặc live từ iPhone thật) vào `promirror-media` demo window.
  - Đo telemetry: `decode_ms`, `gpu_shader_ms`, `end_to_end_ms`, CPU usage (Task Manager).
- **Definition of Done**:
  - Máy dev (Intel Graphics): 2K ngang @ 60fps chạy ổn định, `decode + shader < 6 ms`, CPU tổng < 8% (giảm mạnh so với ~75% 1 core của ProMirror cũ!), xoay máy không khựng, không viền xanh/đen padding, màu chuẩn BT.709.

---

### Pha 3 — Windows 11 Virtual Camera (`promirror-vcam`) & Audio (`promirror-audio`)

#### Task 3.1: Shared Frame Transport cho Virtual Camera (Có ACL cho Windows FrameServer)
- **Tạo files**:
  - `rust-engine\crates\promirror-ipc\src\vcam_shm.rs`
- **Yêu cầu kỹ thuật**:
  - Triple-buffer Shared Memory trong namespace `Global\ProMirror_VCam_Frames` kèm explicit Windows DACL (`ConvertStringSecurityDescriptorToSecurityDescriptorW` cho phép `LOCAL SERVICE (S-1-5-19)`, `ALL APPLICATION PACKAGES (S-1-15-2-1)` và user hiện tại đọc/synchronize).
  - Đọc lock-free theo cơ chế seqlock (`seq_before == seq_after && seq % 2 == 0`), chứa metadata (`width`, `height`, `stride`, `format: NV12 | YUY2`, `color_range`, `frame_id`, `pts_100ns`).

#### Task 3.2: COM Media Source DLL x64 (`promirror-vcam.dll`) + Script đăng ký
- **Tạo files**:
  - `rust-engine\crates\promirror-vcam\src\lib.rs` (`DllGetClassObject`, `DllCanUnloadNow`)
  - `rust-engine\crates\promirror-vcam\src\activate.rs` (`IMFActivate`)
  - `rust-engine\crates\promirror-vcam\src\source.rs` (`IMFMediaSourceEx`)
  - `rust-engine\crates\promirror-vcam\src\stream.rs` (`IMFMediaStream2` — pacing theo QPC ở 60/90/120fps, hỗ trợ `NV12` & `YUY2`, khai báo đầy đủ `BT.709`)
  - `rust-engine\scripts\register-vcam.ps1` & `unregister-vcam.ps1`
- **Verify**:
  1. Chạy `register-vcam.ps1` (Admin).
  2. Khởi chạy `MFCreateVirtualCamera` từ app test đẩy test-pattern 120fps (hoặc live iPhone 60fps).
  3. Mở **Windows Camera app**, **OBS Studio**, và **TikTok LIVE Studio** → chọn thiết bị **`ProMirror Video (Windows Virtual Camera)`** → chọn `1920×1080` / `1728×1080` / `1080×1920`, định dạng `YUY2` hoặc `NV12`, `BT.709`, FPS `60` và `120`.
- **Definition of Done**:
  - TikTok LIVE Studio nhận thiết bị như **Card ghi hình (Capture Device)** thật (giống `VMedia Video` trong ảnh VStreaming), hình nét 1:1 không mờ, không màn đen, output latency < 3 ms, CPU TikTok LIVE Studio < 5%.

#### Task 3.3: Tầng Audio (`promirror-audio`) → Loa / VB-Cable
- **Tạo files**:
  - `rust-engine\crates\promirror-audio\src\lib.rs` (liệt kê thiết bị WASAPI, `ringbuf` SPSC, `rubato` resample 44.1→48kHz có adaptive drift ±0.2%, WASAPI low-latency output thread với `MMCSS("Pro Audio")`).
- **Verify**:
  - Chơi video/game có âm thanh trên iPhone 30 phút liên tục → kiểm tra `underrun == 0`, `overrun == 0`, tiếng không trôi so với hình, chọn đầu ra `CABLE Input` nghe/thu chuẩn trong TikTok LIVE Studio.

---

### Pha 4 — App Chính `promirror-app` (`egui` UI) & Benchmark trên máy GTX 1660

#### Task 4.1: Dựng UI gọn nhẹ & Quản lý vòng đời tự động
- **Tạo files**:
  - `rust-engine\crates\promirror-app\src\main.rs`
  - `rust-engine\crates\promirror-app\src\bridge_mgr.rs` (tự spawn `promirror-airplay-bridge.exe` ẩn kèm Job Object để tự dọn khi app tắt, không bao giờ để zombie process!)
  - `rust-engine\crates\promirror-app\src\config.rs` (đọc/ghi `promirror-rust.toml` thuần UTF-8 không BOM)
  - `rust-engine\crates\promirror-app\src\ui.rs`
- **Tính năng UI tối giản & thực dụng (kiểu VStreaming)**:
  - Nút **Bắt đầu / Dừng** (AirPlay + Virtual Camera).
  - Chọn nhanh Preset chất lượng theo hướng live: **`Ngang 2K (2560×1440)`** / **`Dọc Nét Nhất (IPHONE6PLUS 1080×1920)`** / **`1080P`**.
  - Chọn độ phân giải & định dạng xuất Virtual Camera (`Auto 1:1`, `1920×1080`, `1728×1080`, `1080×1920`; `NV12`/`YUY2`; `60/90/120 FPS`).
  - Chọn Audio Output (Loa mặc định / `CABLE Input` VB-Cable) + thanh âm lượng + nút Mute.
  - Khung **Nhật ký & Telemetry thời gian thực**: `rx FPS / dec FPS / vcam FPS`, `decode ms / gpu ms / out ms`, `drop pre/post decode`, `audio underrun/overrun`, `resolution`.
- **Task 4.2: Script đóng gói & Test trên máy Live GTX 1660**:
  - Viết `rust-engine\scripts\build-all.ps1` đóng gói gọn 1 thư mục `dist\` gồm: `promirror-app.exe`, `promirror-airplay-bridge.exe`, `promirror_vcam.dll`, và chỉ ~8 DLL AirPlay bắt buộc từ `native-core\` (bỏ sạch ~90 DLL thừa!).
  - Test chạy live thật 1–2 giờ trên máy **GTX 1660** với TikTok LIVE Studio (NVENC Turing) + iPhone thật.
- **Definition of Done**:
  - Trên GTX 1660: `decode_ms ~1–2 ms`, `out_ms ~1–2 ms`, CPU tổng < 5%, không rớt khung, không trôi tiếng sau 1 giờ, chất lượng hình livestream nét ngang preview.

---

### Pha 5 — Mở rộng Độc lập hoàn toàn: iOS USB QuickTime Rust (`x64`) & Custom LAN 90/120fps

#### Task 5.1: `promirror-ios-usb` (Thay `libwxaus.dll` bằng 100% Rust `x64`)
- Cài đặt giao thức Apple USB QuickTime CMIO (`nusb`/`rusb` + `plist`):
  - Tìm thiết bị Apple VID `0x05AC`, bật cấu hình ẩn `QTConfig`.
  - Bắt tay `PING` / `SYNC_CWPA` / `SYNC_AFMT` / `SYNC_CVRP` / `ASYN_FEED` với `BufferAheadInterval` thấp (16ms thay vì 40ms của `libwxaus.dll`).
  - Đẩy thẳng `ASYN_SBUF` (H.264/HEVC + LPCM 48kHz) vào chính `promirror-media` + `promirror-vcam` + `promirror-audio`.
- **Lợi ích cho iPhone thường**: Không cần cài app trên iPhone, cắm cáp là nhận **100% độ phân giải gốc cả dọc lẫn ngang**, 0% jitter Wi-Fi, độ trễ thấp nhất có thể trên iPhone thường!

#### Task 5.2: `promirror-lan-ingest` (Sẵn sàng 90/120fps không dây kiểu VStreaming)
- Mở 1 cổng TCP/UDP local + mã ghép nối 6 số nhận trực tiếp gói H.264/HEVC Annex-B + PCM 48kHz đẩy vào chính `promirror-media` + `promirror-vcam` ở chế độ **120 FPS**.
- Khi sau này ghép với Android (hoặc nguồn iOS xuất được 90/120fps), toàn bộ tầng PC đã sẵn sàng nhận đủ **90/120fps** ngay lập tức.

---

## 3. Lệnh gợi ý để bắt đầu ngay phiên tiếp theo

Khi mở phiên làm việc kế tiếp để bắt đầu code, chỉ cần gửi câu lệnh ngắn gọn:
> *"Đọc `docs/superpowers/specs/2026-12-18-promirror-rust-engine-architecture.md` và `docs/superpowers/plans/2026-12-18-promirror-rust-engine-plan.md`, kiểm tra Progress Ledger rồi thực hiện tiếp từ Task đầu tiên chưa hoàn thành."*
