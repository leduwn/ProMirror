use std::collections::HashSet;
use std::ffi::c_void;

use windows::core::{Interface, Result, GUID};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11VideoDevice,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIDevice1, IDXGIFactory2, IDXGIFactory5,
    IDXGIFactory6, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_FEATURE_PRESENT_ALLOW_TEARING,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIDeviceManager, MFCreateDXGIDeviceManager, MFShutdown, MFStartup, MF_VERSION,
    MFSTARTUP_NOSOCKET,
};

/// Lets a thread issue a whole draw on the shared immediate context without another thread
/// changing the pipeline state halfway. Single calls need no gate: the device is
/// multithread-protected.
pub struct GpuGate(Option<ID3D11Multithread>);

impl GpuGate {
    pub fn new(device: &ID3D11Device) -> Self {
        Self(device.cast().ok())
    }

    pub fn enter(&self) -> GpuGateGuard<'_> {
        if let Some(mt) = &self.0 {
            unsafe { mt.Enter() };
        }
        GpuGateGuard(self.0.as_ref())
    }
}

pub struct GpuGateGuard<'a>(Option<&'a ID3D11Multithread>);

impl Drop for GpuGateGuard<'_> {
    fn drop(&mut self) {
        if let Some(mt) = self.0 {
            unsafe { mt.Leave() };
        }
    }
}

// D3D11_DECODER_PROFILE_H264_VLD_NOFGT = {1B81BE68-A0C7-11D3-B984-00C04F2E73C5}
const D3D11_DECODER_PROFILE_H264_VLD_NOFGT: GUID =
    GUID::from_u128(0x1B81BE68_A0C7_11D3_B984_00C04F2E73C5);
// D3D11_DECODER_PROFILE_H264_VLD_FGT   = {1B81BE69-A0C7-11D3-B984-00C04F2E73C5}
const D3D11_DECODER_PROFILE_H264_VLD_FGT: GUID =
    GUID::from_u128(0x1B81BE69_A0C7_11D3_B984_00C04F2E73C5);

pub const VENDOR_NVIDIA: u32 = 0x10DE;
pub const VENDOR_AMD: u32 = 0x1002;
pub const VENDOR_INTEL: u32 = 0x8086;

/// Dedicated VRAM threshold distinguishing real discrete GPUs (NVIDIA GTX/RTX, AMD RX, Intel Arc)
/// from shared-memory integrated GPUs (typically 128 MB dummy dedicated VRAM on Windows).
const DISCRETE_VRAM_THRESHOLD_MB: u64 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Other(u32),
}

impl GpuVendor {
    pub fn from_pci_id(id: u32) -> Self {
        match id {
            VENDOR_NVIDIA => Self::Nvidia,
            VENDOR_AMD => Self::Amd,
            VENDOR_INTEL => Self::Intel,
            other => Self::Other(other),
        }
    }
}

pub struct D3d11Context {
    pub factory: IDXGIFactory2,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub mf_dxgi_manager: Option<IMFDXGIDeviceManager>,
    pub adapter_name: String,
    pub vendor: GpuVendor,
    pub vram_mb: u64,
    pub is_discrete: bool,
    pub hw_h264_vld: bool,
    pub is_hardware: bool,
    pub allow_tearing: bool,
    mf_started: bool,
}

// The device, factory and MF device manager are free-threaded, and the immediate context is
// multithread-protected.
unsafe impl Send for D3d11Context {}
unsafe impl Sync for D3d11Context {}

impl D3d11Context {
    /// The driver was reset, updated or removed, and nothing made from this device works again.
    pub fn is_lost(&self) -> bool {
        unsafe { self.device.GetDeviceRemovedReason() }.is_err()
    }

    /// How many presented frames may wait for the GPU. The limit covers every window that shares
    /// the device, so one frame per window is the smallest value that does not make one window
    /// wait for another.
    pub fn set_frames_in_flight(&self, frames: u32) {
        if let Ok(dxgi) = self.device.cast::<IDXGIDevice1>() {
            let _ = unsafe { dxgi.SetMaximumFrameLatency(frames.clamp(1, 16)) };
        }
    }

    /// Human-friendly hardware decode engine label (e.g., `"NVIDIA NVDEC"`, `"AMD VCN"`, `"Intel QuickSync"`).
    pub fn hw_engine_name(&self) -> &'static str {
        if !self.is_hardware || !self.hw_h264_vld {
            return "Software";
        }
        match (self.vendor, self.is_discrete) {
            (GpuVendor::Nvidia, _) => "NVIDIA NVDEC",
            (GpuVendor::Amd, true) => "AMD VCN (dGPU)",
            (GpuVendor::Amd, false) => "AMD VCN (iGPU)",
            (GpuVendor::Intel, true) => "Intel Arc QSV",
            (GpuVendor::Intel, false) => "Intel QuickSync",
            (GpuVendor::Other(_), _) => "D3D11VA HW",
        }
    }

    /// Creates a universal Direct3D 11 device automatically optimized for every PC:
    /// - Probes all hardware DXGI adapters for real `ID3D11VideoDevice` H.264 VLD (`NOFGT`) support.
    /// - Automatically selects the strongest discrete GPU with hardware H.264 decode (NVIDIA NVDEC,
    ///   AMD Radeon VCN, Intel Arc QSV) even if Windows Graphics Settings defaulted to Power Saving.
    /// - Falls back seamlessly to integrated GPU (Intel QuickSync / AMD Vega VCN) on laptops without
    ///   a discrete GPU, or if a headless compute card lacks H.264 VLD video hardware.
    /// - Falls back to Microsoft WARP software adapter only when no hardware DX11 GPU exists.
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory1()?;

            let allow_tearing = factory
                .cast::<IDXGIFactory5>()
                .ok()
                .map(|f5| {
                    let mut tearing: i32 = 0;
                    let ok = f5
                        .CheckFeatureSupport(
                            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                            &mut tearing as *mut i32 as *mut c_void,
                            std::mem::size_of::<i32>() as u32,
                        )
                        .is_ok();
                    ok && tearing != 0
                })
                .unwrap_or(false);

            let gpu_pref = std::env::var("PROMIRROR_GPU").ok();
            let chosen = pick_and_create_best_device(&factory, gpu_pref.as_deref());

            let (
                device,
                context,
                adapter_name,
                vendor,
                vram_mb,
                is_discrete,
                hw_h264_vld,
                is_hardware,
            ) = match chosen {
                Some(c) => (
                    c.device,
                    c.context,
                    c.name,
                    c.vendor,
                    c.vram_mb,
                    c.is_discrete,
                    c.hw_h264_vld,
                    true,
                ),
                None => {
                    tracing::warn!("Hardware D3D11 device creation failed; falling back to WARP");
                    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
                    let mut device: Option<ID3D11Device> = None;
                    let mut context: Option<ID3D11DeviceContext> = None;
                    D3D11CreateDevice(
                        None,
                        D3D_DRIVER_TYPE_WARP,
                        None,
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        Some(&feature_levels),
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )?;
                    (
                        device.unwrap(),
                        context.unwrap(),
                        String::from("Microsoft WARP (Software Fallback)"),
                        GpuVendor::Other(0),
                        0,
                        false,
                        false,
                        false,
                    )
                }
            };

            // Required for safe concurrent access between Media Foundation D3D11VA decode and D3D11 rendering.
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            // Maximize DXGI GPU responsiveness on BOTH discrete GPUs (NVIDIA/AMD) and iGPUs:
            // - SetMaximumFrameLatency(1): keeps GPU command queue ultra-tight (lowest latency).
            //   Programs with several windows raise it through `set_frames_in_flight`.
            // - SetGPUThreadPriority(7): highest DXGI GPU scheduling priority so OBS / TikTok Studio
            //   / games sharing the same GPU cannot preempt ProMirror's 60fps decode & render!
            if let Ok(dxgi_dev1) = device.cast::<IDXGIDevice1>() {
                let _ = dxgi_dev1.SetMaximumFrameLatency(1);
            }
            if let Ok(dxgi_dev) = device.cast::<IDXGIDevice>() {
                let _ = dxgi_dev.SetGPUThreadPriority(7);
            }

            let mut mf_started = false;
            let mf_dxgi_manager = if is_hardware {
                if MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok() {
                    mf_started = true;
                }
                let mut reset_token = 0u32;
                let mut mgr: Option<IMFDXGIDeviceManager> = None;
                if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr).is_ok() {
                    if let Some(m) = mgr {
                        if m.ResetDevice(&device, reset_token).is_ok() {
                            Some(m)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            let ctx = Self {
                factory,
                device,
                context,
                mf_dxgi_manager,
                adapter_name,
                vendor,
                vram_mb,
                is_discrete,
                hw_h264_vld,
                is_hardware,
                allow_tearing,
                mf_started,
            };

            tracing::info!(
                adapter = %ctx.adapter_name,
                engine = ctx.hw_engine_name(),
                vram_mb = ctx.vram_mb,
                is_discrete = ctx.is_discrete,
                hw_h264_vld = ctx.hw_h264_vld,
                is_hardware = ctx.is_hardware,
                d3d11va_mgr = ctx.mf_dxgi_manager.is_some(),
                allow_tearing = ctx.allow_tearing,
                "D3D11Context initialized"
            );

            Ok(ctx)
        }
    }
}

impl Drop for D3d11Context {
    fn drop(&mut self) {
        // Release Media Foundation objects BEFORE MFShutdown!
        self.mf_dxgi_manager = None;
        if self.mf_started {
            unsafe {
                let _ = MFShutdown();
            }
        }
    }
}

struct ProbedDevice {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    name: String,
    vendor: GpuVendor,
    vram_mb: u64,
    is_discrete: bool,
    hw_h264_vld: bool,
    score: i64,
}

#[derive(Debug, Clone, Copy)]
struct AdapterTraits {
    vendor: GpuVendor,
    vram_mb: u64,
    is_discrete: bool,
    hw_h264_vld: bool,
    is_win_high_perf_first: bool,
}

fn score_adapter(t: AdapterTraits, name_lower: &str, pref: Option<&str>) -> i64 {
    let mut score = 0i64;
    // 1. Real hardware H.264 VLD decode (NVDEC / VCN / QuickSync) is the #1 priority.
    if t.hw_h264_vld {
        score += 10_000;
    }
    // 2. Discrete GPU automatically wins over shared-memory iGPU (even if Windows Graphics
    //    Settings defaulted the process to Power Saving).
    if t.is_discrete {
        score += 2_000;
        if matches!(t.vendor, GpuVendor::Nvidia | GpuVendor::Amd) {
            score += 250;
        }
    }
    // 3. Respect Windows DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE tie-breaker.
    if t.is_win_high_perf_first {
        score += 150;
    }
    // 4. Dedicated VRAM tie-breaker for multi-dGPU workstations (up to +240 for 24 GB).
    let vram_gb = (t.vram_mb / 1024).min(24) as i64;
    score += vram_gb * 10;

    // Optional power-user override via `PROMIRROR_GPU=discrete|igpu|<substring>`.
    if let Some(p) = pref.map(|s| s.trim().to_ascii_lowercase()) {
        if !p.is_empty() && p != "auto" {
            match p.as_str() {
                "discrete" | "dgpu" => {
                    if t.is_discrete {
                        score += 50_000;
                    }
                }
                "igpu" | "integrated" => {
                    if !t.is_discrete {
                        score += 50_000;
                    }
                }
                substr => {
                    if name_lower.contains(substr) {
                        score += 50_000;
                    }
                }
            }
        }
    }
    score
}

unsafe fn supports_h264_vld(device: &ID3D11Device) -> bool {
    let Ok(vdev) = device.cast::<ID3D11VideoDevice>() else {
        return false;
    };
    let count = vdev.GetVideoDecoderProfileCount();
    for i in 0..count {
        if let Ok(profile) = vdev.GetVideoDecoderProfile(i) {
            if profile == D3D11_DECODER_PROFILE_H264_VLD_NOFGT
                || profile == D3D11_DECODER_PROFILE_H264_VLD_FGT
            {
                return true;
            }
        }
    }
    false
}

unsafe fn pick_and_create_best_device(
    factory: &IDXGIFactory2,
    gpu_pref: Option<&str>,
) -> Option<ProbedDevice> {
    let mut adapters: Vec<(IDXGIAdapter1, bool)> = Vec::new();
    let mut seen_luids: HashSet<(i32, u32)> = HashSet::new();

    // 1. Collect adapters in Windows High-Performance order first so we know rank 0.
    if let Ok(f6) = factory.cast::<IDXGIFactory6>() {
        let mut idx = 0u32;
        while let Ok(adapter) =
            f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(idx, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
        {
            if let Ok(desc) = adapter.GetDesc1() {
                let is_sw = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
                let luid = (desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart);
                if !is_sw && seen_luids.insert(luid) {
                    adapters.push((adapter, idx == 0));
                }
            }
            idx += 1;
        }
    }

    // 2. Also scan standard EnumAdapters1 in case any discrete adapter was missed.
    let mut idx = 0u32;
    while let Ok(adapter) = factory.EnumAdapters1(idx) {
        if let Ok(desc) = adapter.GetDesc1() {
            let is_sw = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
            let luid = (desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart);
            if !is_sw && seen_luids.insert(luid) {
                adapters.push((adapter, false));
            }
        }
        idx += 1;
    }

    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let flags_video = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;

    let mut best: Option<ProbedDevice> = None;

    for (adapter, is_win_high_perf_first) in adapters {
        let Ok(desc) = adapter.GetDesc1() else {
            continue;
        };
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        let vendor = GpuVendor::from_pci_id(desc.VendorId);
        let vram_mb = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
        let is_discrete = vram_mb >= DISCRETE_VRAM_THRESHOLD_MB;

        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let created = D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            None,
            flags_video,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .or_else(|_| {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        });

        let (Some(dev), Some(ctx)) = (device, context) else {
            tracing::debug!(adapter = %name, err = ?created.err(), "skipping adapter: D3D11CreateDevice failed");
            continue;
        };
        if created.is_err() {
            continue;
        }

        let hw_h264_vld = supports_h264_vld(&dev);
        let traits = AdapterTraits {
            vendor,
            vram_mb,
            is_discrete,
            hw_h264_vld,
            is_win_high_perf_first,
        };
        let score = score_adapter(traits, &name.to_ascii_lowercase(), gpu_pref);

        tracing::info!(
            adapter = %name,
            vram_mb,
            is_discrete,
            hw_h264_vld,
            is_win_high_perf_first,
            score,
            "probed DXGI hardware adapter"
        );

        let replace = best.as_ref().map(|b| score > b.score).unwrap_or(true);
        if replace {
            best = Some(ProbedDevice {
                device: dev,
                context: ctx,
                name,
                vendor,
                vram_mb,
                is_discrete,
                hw_h264_vld,
                score,
            });
        }
    }

    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_discrete_nvidia_nvdec_over_igpu_even_if_igpu_is_index_0() {
        let igpu = AdapterTraits {
            vendor: GpuVendor::Intel,
            vram_mb: 128,
            is_discrete: false,
            hw_h264_vld: true,
            is_win_high_perf_first: true,
        };
        let rtx = AdapterTraits {
            vendor: GpuVendor::Nvidia,
            vram_mb: 8192,
            is_discrete: true,
            hw_h264_vld: true,
            is_win_high_perf_first: false,
        };
        assert!(score_adapter(rtx, "nvidia geforce rtx 4060", None) > score_adapter(igpu, "intel uhd graphics", None));
    }

    #[test]
    fn prefers_hw_h264_igpu_over_headless_compute_gpu_without_vld() {
        let igpu = AdapterTraits {
            vendor: GpuVendor::Intel,
            vram_mb: 128,
            is_discrete: false,
            hw_h264_vld: true,
            is_win_high_perf_first: false,
        };
        let compute_only = AdapterTraits {
            vendor: GpuVendor::Nvidia,
            vram_mb: 16384,
            is_discrete: true,
            hw_h264_vld: false,
            is_win_high_perf_first: true,
        };
        assert!(score_adapter(igpu, "intel iris xe", None) > score_adapter(compute_only, "nvidia tesla p100", None));
    }
}
