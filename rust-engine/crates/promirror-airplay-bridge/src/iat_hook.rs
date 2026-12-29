use std::ffi::c_void;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows::Win32::System::Memory::{
    VirtualProtect, PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::GetCurrentProcess;

// Pinned IAT slot RVAs verified against PE import tables on 2026-12-18:
// libairplay.dll SHA-256: DCCE03C80D8E24594EE2270AE14FF5074CB3342252A9263AAEE81DDE33A46A96
// libshairplay-1.dll SHA-256: 5D13A6478ADC2DAB4CC9F69AD7CC3C4E36F19D1F2B169092CDE46D7AA6D9A264

pub const RVA_IAT_SEND_ARP: usize = 0x0B2040;
pub const RVA_IAT_LOAD_LIBRARY_EX_W: usize = 0x0B2070;
pub const RVA_IAT_SETSOCKOPT: usize = 0x0B22A4;
pub const RVA_IAT_SEND: usize = 0x0B22B4;
pub const RVA_IAT_ACCEPT: usize = 0x0B22D8;
pub const RVA_IAT_GETHOSTBYNAME: usize = 0x0B22F4;
pub const RVA_SHAIRPLAY_IAT_SETSOCKOPT: usize = 0x03218C;
pub const RVA_SHAIRPLAY_IAT_SEND: usize = 0x0321A0;
pub const RVA_SHAIRPLAY_IAT_ACCEPT: usize = 0x0321B4;

/// Verified `call raop_buffer_dequeue` inside `libshairplay-1.dll!raop_rtp_thread_audio`
/// (SHA-256 `5D13A647...`): `0x100133E5: E8 56 F5 FF FF` -> `0x10012940`.
pub const RVA_SHAIRPLAY_CALL_DEQUEUE: usize = 0x0133E5;
pub const RVA_SHAIRPLAY_FUNC_DEQUEUE: usize = 0x012940;
pub const BYTES_SHAIRPLAY_CALL_DEQUEUE: [u8; 5] = [0xE8, 0x56, 0xF5, 0xFF, 0xFF];

pub const RVA_IAT_WX_SOUND_CREATE: usize = 0x0B2324;
pub const RVA_IAT_WX_SOUND_WRITE: usize = 0x0B2328;
pub const RVA_IAT_WX_SOUND_DESTROY: usize = 0x0B232C;
pub const RVA_IAT_WX_DEVICE_INIT_MIRROR: usize = 0x0B2330;
pub const RVA_IAT_WX_AIRPLAY_PUSH: usize = 0x0B2350;
pub const RVA_IAT_WX_VIDEO_RENDER_CREATE_EX: usize = 0x0B2354;
pub const RVA_IAT_WX_VIDEO_RENDER_CREATE: usize = 0x0B2358;
pub const RVA_IAT_WX_VIDEO_RENDER_DESTROY: usize = 0x0B235C;
pub const RVA_IAT_WX_VIDEO_RENDER_CHANGE_MODE: usize = 0x0B2360;
pub const RVA_IAT_WX_VIDEO_RENDER_DISPLAY: usize = 0x0B2368;
pub const RVA_IAT_WX_H264_SET_HW: usize = 0x0B236C;
pub const RVA_IAT_WX_H264_CREATE: usize = 0x0B2374;
pub const RVA_IAT_WX_H264_DESTROY: usize = 0x0B2378;
pub const RVA_IAT_WX_H264_GET_WIDTH: usize = 0x0B237C;
pub const RVA_IAT_WX_H264_GET_HEIGHT: usize = 0x0B2380;
pub const RVA_IAT_WX_H264_SEND_PACKET: usize = 0x0B2384;
pub const RVA_IAT_WX_H264_GET_FRAME: usize = 0x0B2388;

// Verified WXMedia.dll IAT slot RVAs in libwxaus.dll (iOS USB, SHA-256: CCED5E84...)
pub const RVA_IAT_AUS_WX_DEVICE_INIT_MIRROR: usize = 0x05D27C;
pub const RVA_IAT_AUS_WX_SOUND_CREATE: usize = 0x05D280;
pub const RVA_IAT_AUS_WX_SOUND_WRITE: usize = 0x05D288;
pub const RVA_IAT_AUS_WX_SOUND_DESTROY: usize = 0x05D28C;
pub const RVA_IAT_AUS_WX_AIRPLAY_PUSH: usize = 0x05D290;
pub const RVA_IAT_AUS_WX_VIDEO_RENDER_CREATE: usize = 0x05D294;
pub const RVA_IAT_AUS_WX_VIDEO_RENDER_DESTROY: usize = 0x05D298;
pub const RVA_IAT_AUS_WX_VIDEO_RENDER_CHANGE_MODE: usize = 0x05D29C;
pub const RVA_IAT_AUS_WX_VIDEO_RENDER_DISPLAY: usize = 0x05D2A0;
pub const RVA_IAT_AUS_WX_H264_CREATE: usize = 0x05D2A4;
pub const RVA_IAT_AUS_WX_H264_DESTROY: usize = 0x05D2A8;
pub const RVA_IAT_AUS_WX_H264_GET_FRAME2: usize = 0x05D2AC;
pub const RVA_IAT_AUS_WX_H264_GET_WIDTH: usize = 0x05D2B0;
pub const RVA_IAT_AUS_WX_H264_GET_HEIGHT: usize = 0x05D2B4;
pub const RVA_IAT_AUS_WX_H264_SEND_PACKET: usize = 0x05D2B8;

/// Offset of the slot through which a 32-bit `module` calls `target`, from its import table.
pub unsafe fn find_iat_slot(module: HMODULE, target: *const c_void) -> Option<usize> {
    const PE32: u16 = 0x010B;
    let base = module.0 as usize;
    let read = |rva: usize| ((base + rva) as *const u32).read_unaligned() as usize;
    let optional_header = read(0x3C) + 24;
    if ((base + optional_header) as *const u16).read_unaligned() != PE32 {
        return None;
    }
    let mut descriptor = read(optional_header + 104);
    if descriptor == 0 {
        return None;
    }
    loop {
        let mut slot = read(descriptor + 16);
        if slot == 0 {
            return None;
        }
        while read(slot) != 0 {
            if read(slot) == target as usize {
                return Some(slot);
            }
            slot += 4;
        }
        descriptor += 20;
    }
}

/// Patches an IAT slot ONLY if its current entry matches `expected_orig`.
/// Prevents corrupting `.rdata` if a different DLL build is loaded.
pub unsafe fn patch_iat_if_matches(
    module: HMODULE,
    rva: usize,
    expected_orig: *const c_void,
    replacement: *const c_void,
    label: &str,
) -> bool {
    let slot = (module.0 as usize + rva) as *mut *const c_void;
    let current = std::ptr::read_volatile(slot);
    if current != expected_orig {
        tracing::warn!(
            label,
            rva = format_args!("0x{rva:X}"),
            current = ?current,
            expected = ?expected_orig,
            "IAT slot mismatch; skipping hook"
        );
        return false;
    }

    let mut old_protect = PAGE_PROTECTION_FLAGS(0);
    if VirtualProtect(
        slot as *const c_void,
        std::mem::size_of::<usize>(),
        PAGE_READWRITE,
        &mut old_protect,
    )
    .is_err()
    {
        tracing::error!(label, "VirtualProtect(PAGE_READWRITE) failed");
        return false;
    }

    std::ptr::write_volatile(slot, replacement);

    let mut tmp = PAGE_PROTECTION_FLAGS(0);
    let _ = VirtualProtect(
        slot as *const c_void,
        std::mem::size_of::<usize>(),
        old_protect,
        &mut tmp,
    );

    tracing::info!(label, rva = format_args!("0x{rva:X}"), "hooked IAT slot");
    true
}

/// Redirects a single verified 5-byte x86 relative `call rel32` instruction (`E8 xx xx xx xx`)
/// to `replacement`, ONLY if the existing 5 bytes match `expected_bytes` verbatim.
pub unsafe fn patch_rel32_call_if_matches(
    module: HMODULE,
    rva: usize,
    expected_bytes: &[u8; 5],
    replacement: *const c_void,
    label: &str,
) -> bool {
    let site = (module.0 as usize + rva) as *mut u8;
    let current = std::slice::from_raw_parts(site, 5);
    if current != expected_bytes {
        tracing::warn!(
            label,
            rva = format_args!("0x{rva:X}"),
            ?current,
            ?expected_bytes,
            "call site bytes mismatch; skipping hook"
        );
        return false;
    }

    let next_ip = (site as usize).wrapping_add(5);
    let rel = (replacement as usize).wrapping_sub(next_ip) as i32;
    let mut patched = [0xE8u8; 5];
    patched[1..5].copy_from_slice(&rel.to_le_bytes());

    let mut old_protect = PAGE_PROTECTION_FLAGS(0);
    if VirtualProtect(
        site as *const c_void,
        5,
        PAGE_EXECUTE_READWRITE,
        &mut old_protect,
    )
    .is_err()
    {
        tracing::error!(label, "VirtualProtect(PAGE_EXECUTE_READWRITE) failed");
        return false;
    }

    std::ptr::copy_nonoverlapping(patched.as_ptr(), site, 5);
    let _ = FlushInstructionCache(GetCurrentProcess(), Some(site as *const c_void), 5);

    let mut tmp = PAGE_PROTECTION_FLAGS(0);
    let _ = VirtualProtect(site as *const c_void, 5, old_protect, &mut tmp);

    tracing::info!(label, rva = format_args!("0x{rva:X}"), "hooked relative call site");
    true
}
