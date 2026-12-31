<div align="center">

<img src="rust-engine/crates/promirror-app/assets/logo.png" width="112" height="112" alt="ProMirror Logo" />

# ProMirror

**Ultra-low-latency 60 FPS iPhone & iPad screen mirroring for Windows — built for Livestreaming & Gaming.**

*Pure Rust 64-bit • Direct3D 11 • D3D11VA Hardware Zero-Copy • AirPlay Wi-Fi & USB*

<p>
  <b>English</b> •
  <a href="README.vi.md">Tiếng Việt</a>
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
  <a href="#key-features">Features</a> •
  <a href="#download--installation">Download</a> •
  <a href="#obs--tiktok-live-studio-setup">OBS &amp; TikTok</a> •
  <a href="#architecture">Architecture</a> •
  <a href="#building-from-source">Build</a> •
  <a href="#license">License</a>
</p>

</div>

---

## Overview

**ProMirror** is a 64-bit **Pure Rust** iOS screen mirroring receiver for Windows, engineered for **native-aspect sharpness**, **~1 ms GPU pipeline latency**, and **rock-solid WASAPI audio** in **OBS Studio**, **TikTok LIVE Studio**, and **Discord**.

No iOS *Developer Mode* required. Automatically prioritizes hardware H.264 decoding on **NVIDIA NVDEC / AMD / Intel QuickSync**, supports up to **4 simultaneous iOS devices**, and exposes **4 independent Virtual Cameras**.

---

## Key Features

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>Dual AirPlay &amp; Wired USB iOS</h3>
      <ul>
        <li><b>AirPlay Wi-Fi (60 FPS)</b>: Selectable 720P / 1080P / 2K / 4K Native resolutions with balanced square virtual displays for both portrait &amp; landscape on iPhone and iPad.</li>
        <li><b>Pure-Rust Wired USB (CMIO)</b>: Ultra-low-latency Lightning / USB-C mirroring with zero Developer Mode requirement and seamless AirPlay → USB handover when plugging in the same device.</li>
        <li><b>Self-Healing Dual-Engine Discovery</b>: Prefers official Apple Bonjour Service and automatically fails over to a <b>Pure-Rust Multi-NIC mDNS responder (RFC 6762)</b> supporting unicast <code>QU</code> queries across Wi-Fi, Ethernet &amp; Mobile Hotspot.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>Razor-Sharp Native-Aspect Output Window</h3>
      <ul>
        <li><b>Dedicated Preview &amp; Output Split</b>: A clean borderless <code>ProMirror Output</code> window with zero toolbars or chrome, cleanly separated from the iPhone / 9-slice iPad Preview bezel.</li>
        <li><b>Custom Direct3D 11 HLSL Pipeline</b>: <b>4×4 Separable Lanczos-2 + Anti-Ringing</b> downscaling, 5-tap Catmull-Rom upscaling, accurate <b>H.264 Left Chroma Siting</b>, and adaptive <b>CAS</b> sharpening.</li>
        <li><b>Even-Pixel Native Aspect Lock</b>: Keeps aspect ratio error &lt; 0.15% with even physical pixels, tear-free <b>DWM Mailbox Mode (~1 ms)</b>, and zero black borders in OBS / TikTok.</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>Ultra-Low-Latency WASAPI Audio</h3>
      <ul>
        <li><b>Real-Time Priority</b>: Runs on Windows MMCSS <code>Pro Audio</code> (<code>AVRT_PRIORITY_CRITICAL</code>) with <code>IAudioClient3</code> periods down to <code>2.67 ms</code> and automatic latency recovery after Sleep/Wake.</li>
        <li><b>Glitch-Free Adaptive Buffering</b>: Two-stage jitter floor, drift-tracking Catmull-Rom resampler, 1 MiB UDP audio buffer, and click-free 1.1 ms crossfade PLC on Wi-Fi packet loss.</li>
        <li><b>Flexible Output Routing</b>: Direct selection of Speakers, Headsets, or <b>VB-Cable (<code>CABLE Input</code>)</b>, instant mute, and 0–200% gain control.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>Streamer-Ready Tools</h3>
      <ul>
        <li><b>Real-Time GPU Color Grading</b>: <i>Standard / Vivid</i> modes, 3 presets (<i>Original / PUBG Mobile / Eye Care</i>), and 5 GPU sliders (Brightness, Saturation, Contrast, Warmth, CAS Sharpness) applied identically across Output, Preview, Virtual Camera &amp; Screenshots.</li>
        <li><b>4 Independent Virtual Cameras</b>: <code>ProMirror Video 1..4</code> with direct GPU NV12/YUY2 export and an On/Off toggle to eliminate idle overhead.</li>
        <li><b>GitHub Releases Auto-Updater</b>: Lightweight native WinHTTP update checker (enabled by default, always prompts for confirmation before downloading &amp; installing).</li>
      </ul>
    </td>
  </tr>
</table>

---

## Download & Installation

Grab the latest build from [**GitHub Releases**](https://github.com/leduwn/ProMirror/releases/latest):

| Package | Best For | Included |
| :--- | :--- | :--- |
| **`ProMirror_Setup_v*.exe`** *(Recommended)* | Everyday Users &amp; Streamers | One-click offline installer: Apple Bonjour (auto-start), VC++ Runtime, 4 Virtual Camera slots &amp; Windows Firewall rules. |
| **`ProMirror-Portable-v*.zip`** | Zero-Install / Portable Use | Extract and run `ProMirror.exe`; works over AirPlay even on fresh Windows machines without Bonjour via Pure-Rust mDNS. |

### System Requirements
- **OS**: Windows 10 / Windows 11 (64-bit).
- **Device**: iPhone or iPad (iOS / iPadOS AirPlay Screen Mirroring or Lightning / USB-C cable).
- **Graphics**: Direct3D 11 GPU (automatically prefers discrete NVIDIA NVDEC / AMD GPUs; optimized for Intel QuickSync iGPUs).

---

## OBS & TikTok LIVE Studio Setup

### 1. Output Window Capture *(Recommended — Sharpest & Lowest Latency)*
1. Add a **Window Capture** source in OBS Studio or TikTok LIVE Studio.
2. Select **`ProMirror Output - <Your iPhone/iPad>`**.
3. In ProMirror *General Settings*:
   - Enable **Hide phone bezel (Borderless)** to maximize the Output window's physical resolution.
   - Enable **Ultra-low-latency display (~1ms, tear-free Mailbox)** for fastest response *(disable only if an older capture tool shows a black screen)*.

### 2. Virtual Camera *(Zoom, Discord, Camera Sources)*
1. Open **Phone Mirroring Settings** → toggle **Virtual Camera ON** *(click **Register 4 Virtual Cameras** once if running Portable)*.
2. Select **`ProMirror Video`** (or `ProMirror Video 2..4` for multi-device setups) in your streaming/meeting app.

### Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `F11` / Double-Click | Toggle Fullscreen |
| `Esc` | Exit Fullscreen / Close Settings |
| `Ctrl + R` | Rotate 90° |
| `Ctrl + S` | Capture Native-Resolution GPU Screenshot (PNG / JPG) |
| `Ctrl + W` | Toggle Annotation Whiteboard |
| `Ctrl + M` | Mute / Unmute WASAPI Audio |

---

## Architecture

```mermaid
flowchart LR
    subgraph iOS["iPhone / iPad"]
        AP["AirPlay Wi-Fi\n(H.264 + RAOP Audio)"]
        USB["USB Cable\n(CMIO H.264 + 48kHz LPCM)"]
    end

    subgraph Capture["Ingest & Hardware Decode"]
        BR["Discovery & RAOP\n(Bonjour + Pure-Rust mDNS)"]
        DEC["D3D11VA Hardware Zero-Copy\n(NVDEC / AMD / QuickSync)"]
        AUD["WASAPI Engine\n(2-Stage Jitter + Catmull-Rom)"]
    end

    subgraph Render["Direct3D 11 GPU Pipeline"]
        SH["HLSL Shader\nLanczos-2 + AR + CAS + BT.709"]
        OUT["ProMirror Output\n(Mailbox ~1ms, Native Ratio)"]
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

### Repository Structure

```text
ProMirror/
├── rust-engine/
│   ├── shaders/
│   │   ├── nv12_to_bgra_bt709.hlsl      # Lanczos-2 + Anti-Ringing + Catmull-Rom + CAS + BT.709 Color Grading
│   │   └── nv12_to_yuy2_bt709.hlsl      # Direct GPU NV12 / YUY2 exporter for Virtual Camera
│   └── crates/
│       ├── promirror-app/               # Main 64-bit app (egui/D3D11 UI, Output/Preview, WinHTTP Updater)
│       ├── promirror-media/             # D3D11Context, D3D11VA Zero-Copy H.264 decoder, GPU Processor & VCam Exporter
│       ├── promirror-audio/             # Low-latency WASAPI IAudioClient3 engine, hot-plug monitor, MMCSS Pro Audio
│       ├── promirror-core/              # RFC 6762 mDNS codec, 2-stage JitterTarget, AdaptiveResampler, Pacer, Recovery
│       ├── promirror-usb-ios/           # Pure-Rust 64-bit wired iOS CMIO video/audio receiver (libusb0)
│       ├── promirror-airplay/           # Pure-Rust AirPlay RTSP / FairPlay / Mirror / RTP Audio protocol crate
│       ├── promirror-airplay-bridge/    # Minimal 32-bit FairPlay & RAOP AAC-ELD bridge (IAT hooks + Multi-NIC mDNS)
│       ├── promirror-vcam/              # 4-slot DirectShow / Media Foundation Virtual Camera DLL
│       └── promirror-ipc/               # Lock-free Shared Memory Ring Buffer & H.264 SPS Zero-Reorder Patcher
├── installer/
│   └── ProMirror_Rust_Setup.iss         # Inno Setup 6 installer script
└── LICENSE                              # MIT License
```

---

## Building from Source

### Prerequisites
- **Rust** (MSVC toolchain) with both Windows targets:
  ```powershell
  rustup target add x86_64-pc-windows-msvc i686-pc-windows-msvc
  ```
- **Visual Studio Build Tools** (Desktop development with C++ & Windows 10/11 SDK).
- **Inno Setup 6** *(optional, for building `ProMirror_Setup_*.exe`)*.

### Test & Build Commands

```powershell
Set-Location rust-engine

# Run the full automated test suite (D3D11 HLSL shaders, RFC 6762 mDNS, Jitter, Resampler & Updater)
cargo test --workspace --exclude promirror-airplay-bridge

# Build the 64-bit main application (Release)
cargo build --release -p promirror-app

# Build the 32-bit AirPlay FairPlay & RAOP bridge (Release)
cargo build --release --target i686-pc-windows-msvc -p promirror-airplay-bridge --bin promirror-bridge-x86

# Build the 64-bit Virtual Camera DLL (when updating promirror_vcam.dll)
cargo build --release -p promirror-vcam
```

---

## License

The source code in this repository is licensed under the [**MIT License**](LICENSE) — `Copyright (c) 2026 leduwn`.

> **Third-Party Notices**: Prebuilt installer/portable bundles distributed via *Releases* may package third-party runtime components (such as Apple Bonjour, Microsoft Visual C++ Redistributable, `libshairplay-1` / LGPLv2.1, and accompanying audio codec libraries); each third-party component remains governed by its respective upstream license.
