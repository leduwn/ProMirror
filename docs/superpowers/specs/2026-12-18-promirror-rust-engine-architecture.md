# ProMirror Rust Engine — Tài liệu Kiến trúc & Cơ sở Kiến thức Kỹ thuật

- **Ngày lập**: 2026-12-18
- **Phạm vi**: Thiết kế lại tối đa tầng engine, giải mã, xử lý màu, hiển thị, Virtual Camera và USB của **ProMirror** (`D:\App\ProMirror`) bằng **Rust**, tận dụng tối thiểu những binary lõi bắt buộc để hỗ trợ **iPhone thường (không jailbreak)** mượt, nét và tối ưu cho **TikTok LIVE Studio / OBS** trong mạng **local**.
- **Mục đích tài liệu**: Làm nguồn chân lý kỹ thuật (*source of truth*) đã kiểm chứng trực tiếp từ binary và mã nguồn. Mọi phiên làm việc sau có thể đọc file này cùng bản kế hoạch thực thi đi kèm để code nối tiếp mà không phải rà soát hay dịch ngược lại từ đầu.
- **Kế hoạch thực thi đi kèm**: [2026-12-18-promirror-rust-engine-plan.md](../plans/2026-12-18-promirror-rust-engine-plan.md)

---

## 1. Bối cảnh, Mục tiêu & Giới hạn Vật lý đã kiểm chứng

### 1.1. Phần cứng & Môi trường thực tế
| Máy | Vai trò | Cấu hình đã xác minh | Ghi chú kỹ thuật |
|---|---|---|---|
| **Máy Dev (hiện tại)** | Code, build, test pipeline | Intel Core 5 120U, `Intel(R) Graphics` (driver `32.0.101.7085`), màn `1920×1080 @ 60Hz` (`MaxRefreshRate=60`), Windows 11 Build `26300` | Đã cài `rustc 1.99.1`, `cargo 1.99.1`, Visual Studio 18 (VC++), Windows SDK `10.0.26100.0`. Hỗ trợ đầy đủ `MFCreateVirtualCamera` và D3D11VA Intel QuickSync. |
| **Máy Live (thực chiến)** | Chạy ProMirror + TikTok LIVE Studio / OBS | **NVIDIA GTX 1660 (Turing TU116)** | **NVDEC thế hệ 4** giải mã H.264/HEVC 1080p–2K >200fps (~1–2 ms/frame); **NVENC thế hệ 7** encode livestream mượt không ăn CPU. |

### 1.2. Giới hạn thật của iPhone thường (không jailbreak) — KHÔNG ĐƯỢC NHẦM LẪN
1. **AirPlay Screen Mirroring** (Control Center iPhone):
   - **Trần FPS do chính iOS áp đặt: ≤ 60 FPS** (kể cả trên iPhone ProMotion 120Hz và kể cả khi receiver khai báo `maxFPS=120` trong plist `/info`).
   - **Bắt buộc FairPlay SAP v3 Mode 2 (`POST /fp-setup`)**: đã chứng minh tại `D:\REA\rea-apowermirror\airplay-native-rebuild\reports\FAIRPLAY-FAILURE-ROOT-CAUSE.md`. Không thể tự giả lập FairPlay handshake ở receiver thuần sạch vì iOS xác thực chữ ký theo Apple FairPlay Root CA.
2. **iOS USB QuickTime CMIO (`usbmuxd` + `Valeria`)**:
   - **Trần FPS do iOS áp đặt: 60 FPS**.
   - **KHÔNG có FairPlay DRM**, không cần cài app lên iPhone (chỉ bấm *Trust*), băng thông ổn định hơn Wi-Fi, chất lượng nét nhất cho iPhone thường và **không bị giới hạn bounding box dọc 1400px**.
3. **Nguồn 90 / 120 FPS trong tương lai** (Android app tự viết kiểu VStreaming/scrcpy, iOS jailbreak/sender tùy biến, hoặc Capture Card 120fps):
   - Lõi **Rust x64 Media Engine + Windows 11 Virtual Camera** được thiết kế sẵn băng thông và thời gian xử lý dưới **8.33 ms/frame** (hỗ trợ **60 / 90 / 120 FPS**) ngay từ đầu. Chỉ cần cắm thêm module ingest LAN/USB là nhận đủ 90/120fps mà không phải viết lại tầng decode/render/camera ảo.

### 1.3. Tại sao phải thay `WXMedia.dll` và tầng C# WinForms của ProMirror hiện tại?
Các nút thắt đã đo thực tế trên ProMirror hiện tại:
1. **CPU convert màu YUV→RGB (`AirplayConvertData=True`)**: `WXD3dRender` báo `Not Support YV12 Mode` trên Intel Graphics → buộc convert trên CPU, ăn **37.5% của 1 core ở 2K (2560×1184) @ 30fps** (~75% ở 60fps; >112% ở 90fps; ~150% ở 120fps).
2. **Trần chiều cao buffer dọc 1400px trong `WXMedia.dll`**: máy dọc bị ép xuống `648×1400` (~25.4% số pixel gốc của iPhone 13 Pro Max).
3. **DXVA2 cũ + 32-bit x86**: log `ProMirror.WXMedia32.1.8.33.275.log` ghi `Failed to get HW surface format.`; mỗi lần xoay máy `ReOpen` D3D9Ex mất ~124 ms.
4. **Cửa sổ `WS_EX_LAYERED` + `UpdateLayeredWindow`**: tốn 9.2–13.5 ms/frame vẽ overlay và làm `BitBlt` của TikTok LIVE Studio nhận **màn hình đen**; khung viền điện thoại (`ContentPad`) làm giảm độ nét xuống `0.89×–0.93×`.
5. **Config/polling cũ**: `Config.ini` đang để `HighFPS=0` (= 30fps), `WebMiraData.cs`/`VncMiraData.cs` dùng `Thread.Sleep(10)`, `AppleMirrorContentForm.cs` gọi `Control.Invoke` blocking từng frame.

---

## 2. Phân vùng kiến trúc: Giữ gì vs Viết bằng Rust

| Thành phần cũ (`D:\App\ProMirror`) | Chiến lược mới | Vai trò |
|---|---|---|
| `libairplay.dll` + `libshairplay-1.dll` (+ `libplist.dll`, `libeay32.dll`, `libfdk-aac-0.dll`, `dnssd.dll`, `msvcr120/msvcp120`) | **Giữ nguyên binary (chỉ làm tầng bắt tay AirPlay/FairPlay + giải mã AES)** | Chạy trong helper **Rust `i686` (x86)** siêu mỏng; chặn ngay các hàm `WXMedia.dll` qua IAT hook để lấy raw H.264 Annex-B và raw PCM. |
| `WXMedia.dll` (Decode + YUV→RGB + D3D9Ex Render + SoundPlayer) | **Thay 100% bằng Rust `x86_64`** | Thay bằng **D3D11VA + HLSL BT.709 Shader + DXGI Flip-Model + Windows 11 Virtual Camera + WASAPI**. |
| `libwxaus.dll` (iOS USB QuickTime `Valeria`) | **Thay 100% bằng Rust `x86_64`** (Pha 4) | Loại bỏ `BufferAheadInterval=40ms` và `ScreenLatency=73ms` hardcode; bỏ lỗi `destroyUsbScreen` không join thread; hỗ trợ HEVC/H.264 full độ phân giải gốc. |
| `src/Core` (2.900+ file C# WinForms/WPF) + ~60 DLL phụ không cần cho live (`Aliyun`, `MiniBlink`, `Agora`, `SharpVectors`...) | **Thay 100% bằng Rust `x86_64`** | Không GC pause, không `WS_EX_LAYERED`, giao diện gọn (`egui`) hiện telemetry thật theo thời gian thực. |

---

## 3. Sự thật Binary & ABI đã kiểm chứng trực tiếp (Verified Ground Truth)

> [!CAUTION]
> **KHÔNG tin mù các file header cũ trong `D:\REA\rea-apowermirror`** (như `wxmedia_abi.h` hay `libairplay_abi.h`). Quá trình disassembly trực tiếp bằng `objdump` ngày 2026-12-18 đã phát hiện `wxmedia_abi.h` ghi **SAI** chữ ký của `WXH264DecCreate`, `WXH264DecSendPacket` và `WXH264DecGetFrame`. Mọi chữ ký dưới đây đều đã xác minh bằng mã máy thật từ `D:\App\ProMirror\native-core\`.

### 3.1. Định danh Binary ghim cứng (Pinned Binaries)
Mọi IAT RVA trong bảng dưới **bắt buộc phải kiểm tra đối khớp địa chỉ gốc (`PatchIatIfMatches`)** trước khi ghi vào bảng IAT:

| File (`D:\App\ProMirror\native-core\`) | Kiến trúc | Size | ImageBase | SHA-256 |
|---|---|---:|---|---|
| `libairplay.dll` | PE32 (`i686`) | 996,256 B | `0x10000000` | `DCCE03C80D8E24594EE2270AE14FF5074CB3342252A9263AAEE81DDE33A46A96` |
| `libshairplay-1.dll` | PE32 (`i686`) | 400,800 B | `0x10000000` | `5D13A6478ADC2DAB4CC9F69AD7CC3C4E36F19D1F2B169092CDE46D7AA6D9A264` |

*(Ghi chú: `libairplay.dll` có sẵn patch 3 byte ở RVA `0x585A5` so với `.bak`; giữ nguyên bản đang chạy ổn định, không tự ý ghi đè).*

### 3.2. Bảng IAT Slot RVA đã xác minh trong `libairplay.dll` và `libshairplay-1.dll`

#### A. Nhóm Hook Mạng & Loader (port trực tiếp từ `AirPlayLib.cs` sang Rust)
| Module | Import DLL | Hàm / Ordinal | IAT Slot RVA | Mục đích |
|---|---|---|---|---|
| `libairplay.dll` | `KERNEL32.dll` | `LoadLibraryExW` | `0x0B2070` | Fallback tìm DLL phụ thuộc trong `native-core\` |
| `libairplay.dll` | `IPHLPAPI.DLL` | `SendARP` | `0x0B2040` | Fallback MAC adapter LAN thật khi `SendARP` lỗi |
| `libairplay.dll` | `WS2_32.dll` | `gethostbyname` (`ord#52`) | `0x0B22F4` | Đưa IPv4 LAN có gateway lên vị trí 0 (tránh WSL/vEthernet) |
| `libairplay.dll` | `WS2_32.dll` | `setsockopt` (`ord#21`) | `0x0B22A4` | Bơm `SO_RCVBUF = 4 MiB` + `TCP_NODELAY = 1` khi socket đặt `SO_REUSEADDR` |
| `libshairplay-1.dll` | `WS2_32.dll` | `setsockopt` (`ord#21`) | `0x03218C` | Tương tự cho socket RAOP/RTSP |

#### B. Nhóm Hook Media (`WXMedia.dll` trong `libairplay.dll`) — Tách RAW H.264 & RAW PCM
| Hàm import từ `WXMedia.dll` | IAT Slot RVA | Call-site đã xác minh trong `libairplay.dll` | Calling Conv & Chữ ký THẬT (xác minh từ asm) | Hành vi của Rust Shim |
|---|---:|---|---|---|
| `WXH264DecSetHw` | `0x0B236C` | `0x1005859F` | `extern "C" fn(mode: i32)` | No-op (ghi log, không tạo DXVA2 cũ) |
| `WXH264DecCreate` | `0x0B2374` | `0x100565DE` (`add esp, 0x8`) | `extern "C" fn(extra_data: *const u8, extra_size: i32) -> *mut c_void` | Cấp phát struct `ShimDecoder` (trả non-null); lưu + gửi SPS/PPS extradata sang Rust x64 Engine qua IPC |
| `WXH264DecDestroy` | `0x0B2378` | `0x10056810` (`add esp, 0x4`) | `extern "C" fn(h_dec: *mut c_void)` | Gửi event `StreamStopped` sang x64 Engine; giải phóng `ShimDecoder` |
| `WXH264DecSendPacket` | `0x0B2384` | `0x10054960` (`add esp, 0x14` = 5 DWORDs) | `extern "C" fn(h_dec: *mut c_void, data: *const u8, len: i32, pts: i64) -> i32` | **ĐIỂM HÚT VIDEO CHÍNH**: parse SPS (nếu có) để cập nhật `width`/`height` trong `ShimDecoder`; copy raw H.264 payload + `pts` vào Shared Memory Ring Buffer; trả **`1`** (khi có W/H hợp lệ) để `libairplay` tiếp tục kiểm tra đổi kích thước |
| `WXH264DecGetWidth` | `0x0B237C` | `0x10054979` | `extern "C" fn(h_dec: *mut c_void) -> i32` | Trả `ShimDecoder.width` (parse từ SPS hoặc `H264GetSize` gốc) |
| `WXH264DecGetHeight` | `0x0B2380` | `0x10054987` | `extern "C" fn(h_dec: *mut c_void) -> i32` | Trả `ShimDecoder.height` |
| `WXH264DecGetFrame` | `0x0B2388` | `0x10054A82`, `0x100560DC` (`push 0/2; push hDec`) | `extern "C" fn(h_dec: *mut c_void, frame_type: i32) -> *mut c_void` | **Trả `ptr::null_mut()`!** Tại `0x10054AB5` (`test ebx, ebx; je 0x10054c3c`), `libairplay.dll` thoát sạch vòng lặp, **KHÔNG bao giờ gọi `WXVideoRenderCreate`/`WXVideoRenderDisplay`/`SDL`**! |
| `WXSoundPlayerCreate` | `0x0B2324` | `0x10037B38` | `extern "C" fn(sample_rate: i32, channels: i32) -> *mut c_void` | Tạo handle `ShimAudio` (lưu `sample_rate`, thường `44100`, `channels = 2`), báo x64 Engine mở luồng audio, trả non-null |
| `WXSoundPlayerWriteData` | `0x0B2328` | `0x10037BDE`, `0x10037CEE` (`add esp, 0xC`) | `extern "C" fn(h_player: *mut c_void, data: *const u8, len: i32)` | **ĐIỂM HÚT AUDIO CHÍNH**: ghi nguyên khối PCM s16le interleaved (mỗi gói ~4096 bytes) + QPC timestamp vào Audio Shared Memory Ring Buffer |
| `WXSoundPlayerDestroy` | `0x0B232C` | `0x10037AFE` (`add esp, 0x4`) | `extern "C" fn(h_player: *mut c_void)` | Báo x64 Engine đóng luồng audio; giải phóng `ShimAudio` |
| `WXVideoRenderCreate` / `Ex` / `Display` / `Destroy` / `ChangeMode` | `0x0B2358`, `0x0B2354`, `0x0B2368`, `0x0B235C`, `0x0B2360` | — | Stub an toàn phòng hờ (`no-op` / trả non-null giả nếu có nhánh phụ nào chạm tới) | Đảm bảo không bao giờ chạm D3D9/GDI cũ |

> [!IMPORTANT]
> **Xác minh thêm ở Pha 1 (khi chạy thật với iPhone đầu tiên)**:
> Ghi log 32 byte đầu tiên của `extra_data` trong `WXH264DecCreate` và 16 byte đầu tiên của `data` trong `WXH264DecSendPacket` để xác nhận định dạng bitstream là **Annex-B** (`00 00 00 01 ...`) hay **AVCC** (4-byte big-endian length prefix). Nếu là AVCC, Rust bridge chỉ cần chuyển 4-byte length prefix sang `00 00 00 01` (O(1) tại chỗ) trước khi đẩy sang Media Foundation MFT.

### 3.3. Layout `#[repr(C)]` bắt buộc của `libairplay.dll` (biên dịch cho target `i686-pc-windows-msvc`)

Kiểm chứng bằng `const _: () = assert!(...)` ngay trong code Rust:

```rust
// Target: i686-pc-windows-msvc (pointer size = 4 bytes)
#[repr(i32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WindowPixel {
    Type720p = 0,       // box 1280x720
    Type1080p = 1,      // box 1920x1080
    TypeIphone6 = 2,    // box 720x1280 (dọc)
    TypeIphone6Plus = 3,// box 1080x1920 (dọc — nét nhất cho AirPlay dọc!)
    Type2k = 4,         // box 2560x1440 (ngang — nét nhất cho AirPlay ngang, 100% native!)
}

#[repr(C)]
pub struct WindowShowStruct {
    pub e_window_status: i32,
    pub i_screen_w: i32,
    pub i_screen_h: i32,
    pub i_ipad: i32,
    pub i_pro: i32,
    pub i_os_version: i32,
    pub m_wsz_type: [u16; 20],
}
// Bắt buộc: size_of::<WindowShowStruct>() == 64

#[repr(C)]
pub struct ConnectStatusStruct {
    pub e_connect_status: i32,
    pub i_connect_type: i32,
    pub wsz_dev_name: [u16; 256],
}
// Bắt buộc: size_of::<ConnectStatusStruct>() == 520

#[repr(C)]
pub struct AirplayManagerStruct {
    pub m_arc_app_name: [u16; 64],    // offset 0x000
    pub m_arc_log_name: [u16; 256],   // offset 0x080
    pub m_arc_pc_version: [u16; 64],  // offset 0x280
    pub m_i_port: i32,                // offset 0x300 (mặc định 46666, retry tới 46776 khi trả lỗi 2/3)
    pub m_i_data_port: i32,           // offset 0x304 (36001)
    pub m_i_mirror_port: i32,         // offset 0x308 (36000)
    pub m_uid: [u16; 32],             // offset 0x30C (GUID tối đa 31 ký tự + NUL)
    pub cb_window_status: Option<unsafe extern "C" fn(*mut WindowShowStruct, u64)>,       // 0x34C
    pub cb_bmp_data: Option<unsafe extern "C" fn(*const u8, i32)>,                        // 0x350
    pub cb_connect_info: Option<unsafe extern "C" fn(*mut ConnectStatusStruct, u64) -> i32>, // 0x354
    pub cb_window_pixel: Option<unsafe extern "C" fn() -> WindowPixel>,                   // 0x358
    pub cb_report_frame: Option<unsafe extern "C" fn(*const u8, i32, i32, u64) -> i32>,   // 0x35C
    pub cb_need_convert: Option<unsafe extern "C" fn() -> i32>,                           // 0x360 (trả 0)
    pub cb_get_parent_hwnd: Option<unsafe extern "C" fn(u64) -> i32>,                     // 0x364 (trả dummy hidden HWND)
    pub cb_get_max_dev_num: Option<unsafe extern "C" fn() -> i32>,                        // 0x368 (trả 1..4)
    pub cb_check_window_exist: Option<unsafe extern "C" fn(u64) -> i32>,                  // 0x36C (trả 1 khi session đang sống)
}
// Bắt buộc trên i686:
// size_of::<AirplayManagerStruct>() == 880 (0x370)
// offset_of!(m_uid) == 0x30C, offset_of!(cb_window_status) == 0x34C, offset_of!(cb_check_window_exist) == 0x36C
```

#### Trình tự khởi động `libairplay.dll` bắt buộc (đã kiểm chứng từ `AirPlayServiceMgr.cs`)
1. Gọi `ApplyHooks()` (IAT hook 5 slot mạng/loader + các slot `WXMedia.dll`).
2. Gọi `SetDisplayHighFPS(1)` (ép **60fps** thay vì 30fps!), `SetDisplayMode(3)`, `SetH264DecodeHwMode(0)` (vì ta đã intercept nên không cần `WXMedia` tự probe DXVA2), `WXAirplaySetShowJ420(0)`.
3. Gọi `StartAirplay(&mut mgr)`. Nếu trả về `2` (`ErrorCode_StartAirtunesServerFail`) hoặc `3` (`ErrorCode_StartAirplayServerFail`), gọi `StopAirplay()`, tăng `m_i_port += 1` (tới `46776`) và thử lại.
4. Sau khi `StartAirplay` trả `0`, gọi lại `SetDisplayHighFPS(1)`, `WXAirplaySetRefreshTime(300)`, `WXAirplaySetVideoRenderFixed(1)`.

---

## 4. Kiến trúc tổng thể & Luồng dữ liệu

```mermaid
flowchart LR
    subgraph IOS["iPhone thường (Local Wi-Fi / USB)"]
        AP["AirPlay Mirroring (60fps, Wi-Fi)"]
        USB["QuickTime CMIO (60fps, USB)"]
    end

    subgraph X86["promirror-airplay-bridge.exe (Rust i686)"]
        LAP["libairplay.dll + libshairplay-1.dll<br/>(FairPlay + AES Decrypt)"]
        SHIM["Rust IAT Hook Shim<br/>WXH264DecSendPacket -> Raw H.264<br/>WXSoundPlayerWriteData -> Raw PCM<br/>WXH264DecGetFrame -> NULL"]
    end

    subgraph IPC["Windows Shared Memory IPC (< 0.2ms, Lock-Free)"]
        VSHM["Video RingBuf (16 MiB)<br/>Raw H.264/HEVC + PTS + QPC"]
        ASHM["Audio RingBuf (2 MiB)<br/>Raw PCM s16le + SampleRate"]
        CTRL["Control Pipe / Events<br/>Start/Stop/Preset/Stats"]
    end

    subgraph X64["promirror-engine.exe (Rust x86_64)"]
        USBIN["Rust USB QuickTime Ingest<br/>(nusb/rusb + plist, Pha 4)"]
        LANIN["Rust Custom LAN Ingest<br/>(Sẵn sàng 90/120fps tương lai)"]
        DEC["D3D11VA Hardware Decoder<br/>Media Foundation MFT + IMFDXGIDeviceManager<br/>(Intel QuickSync / NVIDIA GTX 1660 NVDEC)"]
        GPU["D3D11 HLSL Compute/Pixel Shader<br/>NV12 -> YUY2 / NV12 / BGRA (BT.709)<br/>Rotate 0/90/180/270 + Bicubic/Lanczos"]
        PREV["DXGI Flip-Model Preview<br/>FLIP_DISCARD + ALLOW_TEARING"]
        AUD["Audio Thread (MMCSS Pro Audio)<br/>ringbuf -> rubato 44.1->48kHz -> WASAPI"]
        UI["egui Control & Telemetry UI<br/>FPS rx/dec/out, decode ms, drops"]
    end

    subgraph VCAM["promirror-vcam.dll (Rust x86_64 COM DLL)"]
        MFVC["Windows 11 MFCreateVirtualCamera<br/>IMFMediaSourceEx + IMFMediaStream2<br/>NV12 / YUY2 · BT.709 · 60/90/120fps"]
    end

    subgraph LIVE["TikTok LIVE Studio / OBS"]
        CAP["Card ghi hình: ProMirror Video (Windows Virtual Camera)"]
        SND["Âm thanh: VB-Cable / Virtual Audio"]
    end

    AP --> LAP --> SHIM --> VSHM & ASHM
    SHIM <--> CTRL
    VSHM --> DEC
    USB --> USBIN --> DEC
    LANIN --> DEC
    DEC -->|"ID3D11Texture2D NV12 (Zero-Copy VRAM)"| GPU
    GPU --> PREV
    GPU -->|"Frame Shared Memory / DXGI Handle"| MFVC --> CAP
    ASHM --> AUD --> SND
    USBIN --> AUD
```

---

## 5. Thiết kế chi tiết từng phân hệ

### 5.1. Giao thức IPC Shared Memory giữa x86 Bridge và x64 Engine (`promirror-ipc`)
**Nguyên tắc vàng**: Mọi struct đều `#[repr(C)]`, chỉ dùng kiểu độ rộng cố định (`u32`, `u64`, `i64`, `AtomicU64`), **tuyệt đối không dùng `usize` hay con trỏ** để x86 và x64 đọc giống hệt nhau từng byte!

- **Tên đối tượng Windows Kernel** (theo PID hoặc session ID để tránh xung đột):
  - `Local\ProMirror_VideoRing_{session}` — kích thước **16 MiB** (đủ chứa >30 Access Unit 2K H.264 mà không ghi đè).
  - `Local\ProMirror_AudioRing_{session}` — kích thước **2 MiB**.
  - `Local\ProMirror_VideoEvent_{session}` & `Local\ProMirror_AudioEvent_{session}` (`AutoResetEvent` để đánh thức thread tiêu thụ ngay lập tức, **0 ms polling sleep**!).
- **Bố cục Header (căn lề 64 byte tránh false sharing)**:
  ```rust
  #[repr(C, align(64))]
  pub struct RingHeader {
      pub magic: u32,          // 0x504D5256 ("PMRV") hoặc 0x504D5241 ("PMRA")
      pub version: u32,        // 1
      pub capacity: u32,       // lũy thừa của 2 (VD: 16 * 1024 * 1024)
      pub flags: u32,          // bit 0: active, bit 1: shutdown
      pub write_pos: AtomicU64,// chỉ producer ghi (Release)
      pub _pad1: [u8; 40],
      pub read_pos: AtomicU64, // chỉ consumer ghi (Release)
      pub dropped_packets: AtomicU64,
      pub _pad2: [u8; 48],
  }

  #[repr(C)]
  pub struct PacketHeader {
      pub kind: u32,           // 1=H264_EXTRADATA, 2=H264_AU, 3=HEVC_AU, 4=PCM_AUDIO, 5=STREAM_RESET, 6=WINDOW_INFO
      pub flags: u32,          // bit 0: keyframe/IDR, bit 1: avcc_format
      pub payload_len: u32,    // độ dài byte payload theo sau (pad lên bội 8 byte)
      pub width_or_rate: u32,  // video: width | audio: sample_rate
      pub height_or_ch: u32,   // video: height | audio: channels
      pub _reserved: u32,
      pub pts_us: i64,         // timestamp nguồn (microsecond)
      pub capture_qpc: i64,    // QueryPerformanceCounter lúc nhận ở bridge (đo độ trễ end-to-end)
  }
  ```
- **Xử lý tràn hàng đợi**: Nếu ring video đầy (engine chậm đột xuất), bridge tăng `dropped_packets` và ghi log — không bao giờ block thread mạng của `libairplay.dll`.

### 5.2. Tầng giải mã GPU Zero-Copy (`promirror-media` — D3D11VA)
- **Tạo thiết bị D3D11 dùng chung**:
  - `D3D11CreateDevice` với cờ `D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT`.
  - Bật `ID3D10Multithread::SetMultithreadProtected(TRUE)`.
  - Gắn vào `IMFDXGIDeviceManager` (`MFCreateDXGIDeviceManager` → `ResetDevice`).
- **Decoder Media Foundation (`IMFTransform`)**:
  - Khởi tạo `CLSID_CMSH264DecoderMFT` (H.264) hoặc `MFTEnumEx` tìm HW HEVC decoder cho Pha 4.
  - Gửi `MFT_MESSAGE_SET_D3D_MANAGER` với `IMFDXGIDeviceManager` → tự động bật **D3D11VA** trên cả **Intel Graphics** lẫn **NVIDIA GTX 1660 NVDEC**.
  - Bật chế độ độ trễ tối thiểu:
    - `CODECAPI_AVLowLatencyMode = TRUE`
    - `MF_LOW_LATENCY = TRUE` trên MFT attributes (bắt buộc để MFT xuất frame ngay lập tức, không gom buffer 4–8 frame!).
  - Đặt output subtype `MFVideoFormat_NV12`.
  - Xử lý động `MF_E_TRANSFORM_STREAM_CHANGE` khi iPhone xoay màn hình dọc ↔ ngang (re-query `GetOutputAvailableType`, cập nhật `width`/`height` ngay lập tức, **không phá/tạo lại D3D11Device** → xoay máy ~2–5 ms thay vì 124 ms của `WXMedia.dll`).
- **Smart Playout Drop (học từ log VStreaming)**:
  - Luôn nạp mọi gói H.264 vào decoder để giữ nguyên chuỗi tham chiếu P-frame (không bị vỡ hình xanh/xám).
  - Sau khi `ProcessOutput` trả `ID3D11Texture2D` (NV12), đẩy vào **1-slot Latest-Frame Mailbox** (nếu tầng xuất chưa kịp lấy frame cũ, ghi đè slot mới nhất và tăng biến đếm `dropped_after_decode`) → độ trễ không bao giờ phình to khi Wi-Fi dồn gói.

### 5.3. Tầng Xử lý Màu & Scale trên GPU (`HLSL Shaders`)
- **Đọc trực tiếp NV12 trong VRAM** bằng 2 `ShaderResourceView` trên cùng `ID3D11Texture2D`:
  - Plane Y: `DXGI_FORMAT_R8_UNORM` (`W × H`)
  - Plane UV: `DXGI_FORMAT_R8G8_UNORM` (`W/2 × H/2`)
- **Chuyển màu chuẩn xác (sửa lỗi BT.601 của bản C++ cũ)**:
  - Mặc định ma trận **ITU-R BT.709** (tự đọc VUI `matrix_coefficients` & `video_full_range_flag` từ SPS của H.264 nếu có, fallback `BT.709 Limited` cho video chuẩn Apple).
  - Xoay 0/90/180/270° bằng biến đổi UV coordinate ngay trong Vertex/Pixel Shader (0 ms overhead).
  - Hỗ trợ 2 đích xuất song song từ cùng 1 texture decoded:
    1. **Preview SwapChain (`BGRA8_UNORM`)**: scale Bicubic/Lanczos (khi cửa sổ nhỏ hơn nguồn) → `Present(0, DXGI_PRESENT_ALLOW_TEARING)` để không bị màn hình laptop 60Hz ghìm pipeline.
    2. **Virtual Camera Output (`NV12` hoặc `YUY2` 4:2:2)**: Compute Shader đóng gói trực tiếp `NV12 → YUY2` (hoặc xuất thẳng `NV12` độ phân giải đích, ví dụ `1920×1080`, `1728×1080`, hoặc native dọc `1080×1920`) rồi đọc ra staging buffer với double-buffer async `CopyResource` + `Map(READ)` (~0.5–1.5 ms, tránh stall GPU!).

### 5.4. Windows 11 Virtual Camera (`promirror-vcam` — Rust x64 COM DLL)
Đây là thành phần mang lại trải nghiệm **giống hệt `VMedia Video (Windows Virtual Camera)` trong TikTok LIVE Studio**:
- **Cơ chế Windows 11 chuẩn (User-mode, KHÔNG cần chứng chỉ ký kernel driver EV)**:
  - Đăng ký COM server In-Proc 64-bit (`promirror_vcam.dll`) tại `HKLM\SOFTWARE\Classes\CLSID\{CLSID_PROMIRROR_VCAM}\InprocServer32` (`ThreadingModel = Both`).
  - App `promirror-engine.exe` gọi `MFCreateVirtualCamera(MFVirtualCameraType_SoftwareCameraSource, MFVirtualCameraLifetime_Session, MFVirtualCameraAccess_CurrentUser, "ProMirror Video", "{CLSID}", ...)` → gọi `Start(None)`.
  - Windows `FrameServer` (`svchost`) nạp `promirror_vcam.dll`, gọi `DllGetClassObject` → `IMFActivate` → `IMFMediaSourceEx` → `IMFMediaStream2`.
- **Media Types khai báo cho TikTok LIVE Studio / OBS**:
  - Hỗ trợ `MFVideoFormat_NV12` và `MFVideoFormat_YUY2`.
  - Metadata chuẩn màu đầy đủ trên `IMFMediaType`:
    - `MF_MT_YUV_MATRIX = MFVideoTransferMatrix_BT709`
    - `MF_MT_VIDEO_NOMINAL_RANGE = MFNominalRange_0_255` (hoặc `16_235` khớp shader)
    - `MF_MT_VIDEO_PRIMARIES = MFVideoPrimaries_BT709`
    - `MF_MT_VIDEO_TRANSFER_FUNCTION = MFVideoTransFunc_709`
  - Các độ phân giải & FPS khai báo:
    - Ngang: `1920×1080`, `2560×1184`, `1728×1080` @ **60 / 90 / 120 FPS**
    - Dọc: `1080×1920`, `888×1920`, `1080×2340` @ **60 / 90 / 120 FPS**
- **Vận chuyển frame từ `promirror-engine.exe` → `FrameServer` (`promirror_vcam.dll`)**:
  - Dùng **Triple-Buffer Named Shared Memory** (`Global\` hoặc `Local\` kèm DACL cho phép `FrameServer` / `AppContainer` đọc — **LƯU Ý BẪY QUAN TRỌNG**: Windows `FrameServer` chạy dưới `LocalService`, nên Shared Memory phải tạo trong `Global\` với Security Descriptor cho phép `NT AUTHORITY\LOCAL SERVICE` và `ALL APPLICATION PACKAGES` quyền `GENERIC_READ` + `SYNCHRONIZE`!).
  - Vòng pacing của Virtual Camera chạy theo đồng hồ `QPC` đều đặn theo FPS được TikTok LIVE Studio yêu cầu; mỗi tick đọc slot mới nhất (zero-tearing nhờ sequence counter kiểu seqlock). Nếu nguồn chưa có frame mới, lặp lại frame cuối để giữ stream ổn định không bị TikTok LIVE Studio báo mất tín hiệu.

### 5.5. Tầng Âm thanh Độ trễ thấp (`promirror-audio`)
- Nhận PCM 16-bit stereo từ AirPlay (`44100 Hz`) hoặc USB QuickTime (`48000 Hz`).
- Đẩy vào **SPSC lock-free ring buffer** (`ringbuf`, giữ mức đệm mục tiêu ~20–30 ms để chống jitter Wi-Fi mà vẫn khít hình).
- Resample 44100 Hz → 48000 Hz (nếu cần) bằng `rubato` (chất lượng cao, không méo tiếng, hỗ trợ điều chỉnh tốc độ cực nhỏ ±0.2% theo độ đầy buffer — *adaptive drift compensation* để chạy live 5 tiếng không bị trôi tiếng!).
- Xuất qua **WASAPI Shared Low-Latency (`IAudioClient3::InitializeSharedAudioStream`)** với `MMCSS("Pro Audio")`:
  - Cho phép người dùng chọn trực tiếp thiết bị xuất trong UI: Loa mặc định **hoặc** `CABLE Input (VB-Audio Virtual Cable)` → trong TikTok LIVE Studio chọn `CABLE Output` ở mục *"Ghi lại âm thanh"* (y hệt `VMedia Audio`, tách sạch tiếng game khỏi tiếng PC).

### 5.6. iOS USB QuickTime CMIO 100% Rust x64 (`promirror-ios-usb` — Pha 4)
Mục tiêu thay hẳn `libwxaus.dll`:
1. Giao tiếp `usbmuxd` (cổng TCP `127.0.0.1:27015` do dịch vụ `Apple Mobile Device Service` mở sẵn khi cài iTunes/Apple Devices) hoặc trực tiếp USB bulk (`nusb`/`rusb`).
2. Gửi lệnh Apple USB control transfer kích hoạt cấu hình ẩn **QuickTime Screen Recording interface** (`bConfigurationValue` có `QTConfig` — interface class `0xFF`, subclass `0x2A`, protocol `0xFF`).
3. Thực hiện giao thức CMIO `Valeria` (tham khảo chuẩn mở `quicktime_video_hack`):
   - `PING` / `SYNC_CWPA` / `SYNC_AFMT` / `SYNC_CVRP` / `SYNC_CLOK` / `SYNC_TIME` / `ASYN_FEED`.
   - Khai báo `DisplaySize` theo độ phân giải thực của máy, giảm `BufferAheadInterval` (thử nghiệm từ `0.016s` thay vì `0.04s` cứng của `libwxaus.dll`) và khai báo `HEVCDecoderSupports444` nếu cần thử HEVC.
   - Nhận gói `ASYN_SBUF` chứa **raw H.264 NALUs** + **raw LPCM 48kHz stereo** → đẩy thẳng vào đúng `D3D11VA Decoder` và `Audio RingBuf` ở mục 5.2 & 5.5!

---

## 6. Bộ Crates Rust đề xuất (Gọn, Nhanh, Không Bloat)

```toml
# Workspace dependencies cốt lõi
windows = { version = "0.58+", features = [
    "Win32_Foundation",
    "Win32_Security",
    "Win32_System_Com",
    "Win32_System_LibraryLoader",
    "Win32_System_Memory",
    "Win32_System_Performance",
    "Win32_System_Threading",
    "Win32_System_Time",
    "Win32_Networking_WinSock",
    "Win32_NetworkManagement_IpHelper",
    "Win32_Graphics_Direct3D",
    "Win32_Graphics_Direct3D11",
    "Win32_Graphics_Direct3D_Fxc",
    "Win32_Graphics_Dxgi",
    "Win32_Graphics_Dxgi_Common",
    "Win32_Media_Audio",
    "Win32_Media_MediaFoundation",
    "Win32_Media_KernelStreaming",
    "Win32_UI_WindowsAndMessaging",
] }
windows-core = "0.58+"
ringbuf = "0.4"
rubato = "0.16"
crossbeam-channel = "0.5"
parking_lot = "0.12"
tracing = "0.1"
tracing-subscriber = "0.3"
serde = { version = "1", features = ["derive"] }
toml = "0.8"
eframe = "0.30"        # UI điều khiển & telemetry gọn nhẹ
# Pha 4 (iOS USB):
nusb = "0.1"           # hoặc rusb = "0.9"
plist = "1.7"
```

---

## 7. Các bẫy kỹ thuật (Pitfalls & Guardrails) PHẢI nhớ khi code

1. **Windows 11 FrameServer ACL cho Virtual Camera**:
   - Tiến trình `promirror_vcam.dll` chạy bên trong service **`Windows Camera Frame Server` (`LocalService`)**, KHÔNG chạy trong process `promirror-engine.exe`!
   - Nếu tạo Shared Memory chỉ với `SECURITY_ATTRIBUTES = NULL` (mặc định), `FrameServer` sẽ nhận `ERROR_ACCESS_DENIED (5)` khi gọi `OpenFileMappingW`! Phải tạo trong namespace `Global\` (hoặc cấu hình explicit DACL cho `S-1-5-19` `LocalService` + `S-1-15-2-1` `ALL APPLICATION PACKAGES`, và chạy bước đăng ký COM bằng quyền Administrator một lần lúc cài).
2. **MFT Hardware Decode trên Windows 11**:
   - Bắt buộc đặt `CODECAPI_AVLowLatencyMode = TRUE` và nạp SPS+PPS ngay trước IDR đầu tiên; nếu không MFT sẽ nuốt 4–8 frame rồi mới nhả frame đầu (gây tăng độ trễ ~100ms).
   - Luôn xử lý `MF_E_TRANSFORM_STREAM_CHANGE` bằng vòng lặp re-negotiate output type (`NV12`), và đọc `MF_MT_MINIMUM_DISPLAY_APERTURE` (tránh hiển thị viền xanh/đen padding macroblock 16px, ví dụ 1088 vs 1080 hoặc 1184 vs 1170!).
3. **Timer Resolution & Background Throttling trên Windows 11**:
   - Bắt buộc gọi `SetProcessInformation(ProcessPowerThrottling)` tắt bit `PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION (0x4)` ngay lúc khởi động (đã kiểm chứng trên máy này giảm `Sleep(1)` nền từ 15.5ms xuống 1.98ms trong [airplay-frame-timing-2026-11-20.md](file:///D:/App/ProMirror/docs/airplay-frame-timing-2026-11-20.md)).
   - Gắn `AvSetMmThreadCharacteristicsW("Games")` cho Decode/Render thread và `"Pro Audio"` cho Audio thread.
4. **Không ghi UTF-8 BOM vào file cấu hình `.ini`/`.toml`**:
   - ProMirror cũ từng mất sạch config do PowerShell 5.1 thêm UTF-8 BOM. Toàn bộ config của engine Rust dùng `.toml` thuần UTF-8 không BOM.
5. **Không bao giờ sửa đổi binary gốc trong `D:\App\ProMirror\native-core\`**:
   - `promirror-airplay-bridge` chỉ load `libairplay.dll` ở chế độ read-only và hook IAT trong bộ nhớ (RAM) sau khi kiểm tra khớp `GetProcAddress` từng slot.
6. **Non-goals (Không làm để tránh phình phạm vi)**:
   - Không viết lại FairPlay DRM từ đầu.
   - Không viết kernel-mode Virtual Audio Driver (dùng WASAPI → VB-Cable).
   - Không giữ khung viền điện thoại `WS_EX_LAYERED` trong luồng livestream.
   - Không kéo toàn bộ `libffmpeg.dll` 30 MB nếu Media Foundation D3D11VA đáp ứng tốt (chỉ cân nhắc FFmpeg làm fallback nếu gặp bitstream lạ mà MF MFT từ chối).
