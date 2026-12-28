use std::ffi::c_void;

use windows::core::{Interface, Result};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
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

pub struct D3d11Context {
    pub factory: IDXGIFactory2,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub mf_dxgi_manager: Option<IMFDXGIDeviceManager>,
    pub adapter_name: String,
    pub is_hardware: bool,
    pub allow_tearing: bool,
    mf_started: bool,
}

impl D3d11Context {
    /// Creates a universal Direct3D 11 device suited for all PCs:
    /// - Prefers discrete GPU (e.g. NVIDIA GTX 1660 / AMD RX) if present via `IDXGIFactory6`.
    /// - Uses integrated GPU (Intel UHD/Xe / AMD Vega) cleanly on laptops without dGPU.
    /// - Falls back to WARP software adapter if no hardware DX11 GPU is available.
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

            let selected_adapter = pick_best_adapter(&factory);
            let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;

            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let mut adapter_name = String::from("Unknown GPU");
            let mut vram_mb: u64 = 0;
            let mut is_hardware = true;

            let created = if let Some((adapter, name, vram)) = selected_adapter {
                adapter_name = name;
                vram_mb = vram / (1024 * 1024);
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    flags,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .or_else(|_| {
                    // Retry without VIDEO_SUPPORT if an older iGPU driver rejects it.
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
                })
            } else {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    None,
                    flags,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            };

            if created.is_err() {
                tracing::warn!("Hardware D3D11 device creation failed; falling back to WARP");
                adapter_name = String::from("Microsoft WARP (Software Fallback)");
                is_hardware = false;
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
            }

            let device = device.unwrap();
            let context = context.unwrap();

            // Required for safe concurrent access between Media Foundation D3D11VA decode and D3D11 rendering.
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            // Maximize DXGI GPU responsiveness on BOTH discrete GPUs (NVIDIA/AMD) and iGPUs:
            // - SetMaximumFrameLatency(1): keeps GPU command queue ultra-tight (lowest latency).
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

            tracing::info!(
                adapter = %adapter_name,
                vram_mb,
                is_hardware,
                d3d11va_mgr = mf_dxgi_manager.is_some(),
                allow_tearing,
                "D3D11Context initialized"
            );

            Ok(Self {
                factory,
                device,
                context,
                mf_dxgi_manager,
                adapter_name,
                is_hardware,
                allow_tearing,
                mf_started,
            })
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

unsafe fn pick_best_adapter(factory: &IDXGIFactory2) -> Option<(IDXGIAdapter1, String, u64)> {
    // Prefer IDXGIFactory6 high-performance preference (automatically picks NVIDIA RTX/GTX or
    // AMD Radeon dGPU on desktop/gaming laptops, or Intel/AMD iGPU on ultrabooks without dGPU).
    if let Ok(f6) = factory.cast::<IDXGIFactory6>() {
        let mut idx = 0u32;
        while let Ok(adapter) =
            f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(idx, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
        {
            if let Ok(desc) = adapter.GetDesc1() {
                let is_sw = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
                if !is_sw {
                    let end = desc
                        .Description
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(desc.Description.len());
                    let name = String::from_utf16_lossy(&desc.Description[..end]);
                    return Some((adapter, name, desc.DedicatedVideoMemory as u64));
                }
            }
            idx += 1;
        }
    }

    // Fallback: pick hardware adapter with the largest DedicatedVideoMemory (prefers dGPU).
    let mut best: Option<(IDXGIAdapter1, String, u64)> = None;
    let mut idx = 0u32;
    while let Ok(adapter) = factory.EnumAdapters1(idx) {
        if let Ok(desc) = adapter.GetDesc1() {
            let is_sw = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
            if !is_sw {
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end]);
                let vram = desc.DedicatedVideoMemory as u64;
                let replace = best.as_ref().map(|b| vram > b.2).unwrap_or(true);
                if replace {
                    best = Some((adapter, name, vram));
                }
            }
        }
        idx += 1;
    }

    best
}
