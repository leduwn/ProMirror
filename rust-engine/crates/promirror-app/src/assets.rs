use egui::{
    ColorImage, Context, FontData, FontDefinitions, FontFamily, TextureHandle, TextureId,
    TextureOptions,
};

use crate::ui::{bezel_inner_ratios, DeviceBezel};

/// Icon pair (normal + hover) loaded from embedded `@2x` HiDPI PNGs.
pub struct IconPair {
    pub normal: TextureHandle,
    pub hover: TextureHandle,
}

impl IconPair {
    pub fn id(&self, hovered: bool) -> TextureId {
        if hovered {
            self.hover.id()
        } else {
            self.normal.id()
        }
    }
}

pub struct UiAssets {
    // Lazily loaded full-resolution phone bezels (only the active one stays in GPU VRAM!)
    active_bezel_key: Option<(DeviceBezel, bool)>,
    active_bezel_tex: Option<TextureHandle>,

    // Home / Guide graphics
    pub card_wifi: TextureHandle,
    pub card_wifi_hover: TextureHandle,
    pub card_usb: TextureHandle,
    pub card_usb_hover: TextureHandle,
    pub logo: TextureHandle,
    pub ornament: TextureHandle,
    pub usb_connecting: TextureHandle,

    // Main window header icons (light theme)
    pub hdr_home: IconPair,
    pub hdr_menu: IconPair,
    pub hdr_min: IconPair,
    pub hdr_close: IconPair,

    // Floating Toolbar icons (@2x PNGs)
    pub tb_fullscreen: IconPair,
    pub tb_restore: IconPair,
    pub tb_screenshot: IconPair,
    pub tb_whiteboard: IconPair,
    pub tb_whiteboard_down: TextureHandle,
    pub tb_vcam: IconPair,
    pub tb_vcam_down: TextureHandle,
    pub tb_rotate: IconPair,
    pub tb_simple: IconPair,
    pub tb_settings: IconPair,
    pub tb_grip_close: IconPair,
    pub tb_grip_open: IconPair,

    // Floating Dark Top Pill icons (@2x PNGs)
    pub pill_pause: IconPair,
    pub pill_play: IconPair,
    pub pill_pin_on: IconPair,
    pub pill_pin_off: IconPair,
    pub pill_rotate: IconPair,
    pub pill_min: IconPair,
    pub pill_close: IconPair,

    // Settings panel icons (@2x PNGs)
    pub set_back: IconPair,
    pub set_arrow: IconPair,
    pub set_general: IconPair,
    pub set_mobile: IconPair,
    pub set_capture: IconPair,
    pub set_hotkey: IconPair,
    pub set_about: IconPair,
}

impl UiAssets {
    pub fn load(ctx: &Context) -> Self {
        setup_vietnamese_fonts(ctx);
        Self {
            active_bezel_key: None,
            active_bezel_tex: None,

            card_wifi: load_png(ctx, "card_wifi", include_bytes!("../assets/card_wifi.png")),
            card_wifi_hover: load_png(
                ctx,
                "card_wifi_hover",
                include_bytes!("../assets/card_wifi_hover.png"),
            ),
            card_usb: load_png(ctx, "card_usb", include_bytes!("../assets/card_usb.png")),
            card_usb_hover: load_png(
                ctx,
                "card_usb_hover",
                include_bytes!("../assets/card_usb_hover.png"),
            ),
            logo: load_png(ctx, "logo", include_bytes!("../assets/logo.png")),
            ornament: load_png(ctx, "ornament", include_bytes!("../assets/ornament.png")),
            usb_connecting: load_png(
                ctx,
                "usb_connecting",
                include_bytes!("../assets/icons/usb_connecting.png"),
            ),

            hdr_home: pair(
                ctx,
                "hdr_home",
                include_bytes!("../assets/icons/hdr_home.png"),
                include_bytes!("../assets/icons/hdr_home_hover.png"),
            ),
            hdr_menu: pair(
                ctx,
                "hdr_menu",
                include_bytes!("../assets/icons/hdr_menu.png"),
                include_bytes!("../assets/icons/hdr_menu_hover.png"),
            ),
            hdr_min: pair(
                ctx,
                "hdr_min",
                include_bytes!("../assets/icons/hdr_min.png"),
                include_bytes!("../assets/icons/pill_min_hover.png"),
            ),
            hdr_close: pair(
                ctx,
                "hdr_close",
                include_bytes!("../assets/icons/hdr_close.png"),
                include_bytes!("../assets/icons/pill_close_hover.png"),
            ),

            tb_fullscreen: pair(
                ctx,
                "tb_fullscreen",
                include_bytes!("../assets/icons/tb_fullscreen.png"),
                include_bytes!("../assets/icons/tb_fullscreen_hover.png"),
            ),
            tb_restore: pair(
                ctx,
                "tb_restore",
                include_bytes!("../assets/icons/tb_restore.png"),
                include_bytes!("../assets/icons/tb_restore_hover.png"),
            ),
            tb_screenshot: pair(
                ctx,
                "tb_screenshot",
                include_bytes!("../assets/icons/tb_screenshot.png"),
                include_bytes!("../assets/icons/tb_screenshot_hover.png"),
            ),
            tb_whiteboard: pair(
                ctx,
                "tb_whiteboard",
                include_bytes!("../assets/icons/tb_whiteboard.png"),
                include_bytes!("../assets/icons/tb_whiteboard_hover.png"),
            ),
            tb_whiteboard_down: load_png(
                ctx,
                "tb_whiteboard_down",
                include_bytes!("../assets/icons/tb_whiteboard_down.png"),
            ),
            tb_vcam: pair(
                ctx,
                "tb_vcam",
                include_bytes!("../assets/icons/tb_vcam.png"),
                include_bytes!("../assets/icons/tb_vcam_hover.png"),
            ),
            tb_vcam_down: load_png(
                ctx,
                "tb_vcam_down",
                include_bytes!("../assets/icons/tb_vcam_down.png"),
            ),
            tb_rotate: pair(
                ctx,
                "tb_rotate",
                include_bytes!("../assets/icons/tb_rotate.png"),
                include_bytes!("../assets/icons/tb_rotate_hover.png"),
            ),
            tb_simple: pair(
                ctx,
                "tb_simple",
                include_bytes!("../assets/icons/tb_simple.png"),
                include_bytes!("../assets/icons/tb_simple_hover.png"),
            ),
            tb_settings: pair(
                ctx,
                "tb_settings",
                include_bytes!("../assets/icons/tb_settings.png"),
                include_bytes!("../assets/icons/tb_settings_hover.png"),
            ),
            tb_grip_close: pair(
                ctx,
                "tb_grip_close",
                include_bytes!("../assets/icons/tb_grip_close.png"),
                include_bytes!("../assets/icons/tb_grip_close_hover.png"),
            ),
            tb_grip_open: pair(
                ctx,
                "tb_grip_open",
                include_bytes!("../assets/icons/tb_grip_open.png"),
                include_bytes!("../assets/icons/tb_grip_open_hover.png"),
            ),

            pill_pause: pair(
                ctx,
                "pill_pause",
                include_bytes!("../assets/icons/pill_pause.png"),
                include_bytes!("../assets/icons/pill_pause_hover.png"),
            ),
            pill_play: pair(
                ctx,
                "pill_play",
                include_bytes!("../assets/icons/pill_play.png"),
                include_bytes!("../assets/icons/pill_play_hover.png"),
            ),
            pill_pin_on: pair(
                ctx,
                "pill_pin_on",
                include_bytes!("../assets/icons/pill_pin_on.png"),
                include_bytes!("../assets/icons/pill_pin_on_hover.png"),
            ),
            pill_pin_off: pair(
                ctx,
                "pill_pin_off",
                include_bytes!("../assets/icons/pill_pin_off.png"),
                include_bytes!("../assets/icons/pill_pin_off_hover.png"),
            ),
            pill_rotate: pair(
                ctx,
                "pill_rotate",
                include_bytes!("../assets/icons/pill_rotate.png"),
                include_bytes!("../assets/icons/pill_rotate_hover.png"),
            ),
            pill_min: pair(
                ctx,
                "pill_min",
                include_bytes!("../assets/icons/pill_min.png"),
                include_bytes!("../assets/icons/pill_min_hover.png"),
            ),
            pill_close: pair(
                ctx,
                "pill_close",
                include_bytes!("../assets/icons/pill_close.png"),
                include_bytes!("../assets/icons/pill_close_hover.png"),
            ),

            set_back: pair(
                ctx,
                "set_back",
                include_bytes!("../assets/icons/set_back.png"),
                include_bytes!("../assets/icons/set_back_hover.png"),
            ),
            set_arrow: pair(
                ctx,
                "set_arrow",
                include_bytes!("../assets/icons/set_arrow.png"),
                include_bytes!("../assets/icons/set_arrow_hover.png"),
            ),
            set_general: pair(
                ctx,
                "set_general",
                include_bytes!("../assets/icons/set_general.png"),
                include_bytes!("../assets/icons/set_general_hover.png"),
            ),
            set_mobile: pair(
                ctx,
                "set_mobile",
                include_bytes!("../assets/icons/set_mobile.png"),
                include_bytes!("../assets/icons/set_mobile_hover.png"),
            ),
            set_capture: pair(
                ctx,
                "set_capture",
                include_bytes!("../assets/icons/set_capture.png"),
                include_bytes!("../assets/icons/set_capture_hover.png"),
            ),
            set_hotkey: pair(
                ctx,
                "set_hotkey",
                include_bytes!("../assets/icons/set_hotkey.png"),
                include_bytes!("../assets/icons/set_hotkey_hover.png"),
            ),
            set_about: pair(
                ctx,
                "set_about",
                include_bytes!("../assets/icons/set_about.png"),
                include_bytes!("../assets/icons/set_about_hover.png"),
            ),
        }
    }

    /// Lazily decodes and caches ONLY the currently displayed phone bezel PNG (saves ~25 MB RAM at idle!).
    pub fn bezel_texture(&mut self, ctx: &Context, bezel: DeviceBezel, landscape: bool) -> TextureId {
        let key = (bezel, landscape);
        if self.active_bezel_key != Some(key) {
            let (name, bytes): (&str, &[u8]) = match key {
                (DeviceBezel::IPhoneX, false) => (
                    "bezel_iphonex_portrait",
                    include_bytes!("../assets/bezel_iphonex_portrait.png"),
                ),
                (DeviceBezel::IPhoneX, true) => (
                    "bezel_iphonex_landscape",
                    include_bytes!("../assets/bezel_iphonex_landscape.png"),
                ),
                (DeviceBezel::Classic, false) => (
                    "bezel_classic_portrait",
                    include_bytes!("../assets/bezel_classic_portrait.png"),
                ),
                (DeviceBezel::Classic, true) => (
                    "bezel_classic_landscape",
                    include_bytes!("../assets/bezel_classic_landscape.png"),
                ),
                (DeviceBezel::IPad, false) => (
                    "bezel_ipad_portrait",
                    include_bytes!("../assets/bezel_ipad_portrait.png"),
                ),
                (DeviceBezel::IPad, true) => (
                    "bezel_ipad_landscape",
                    include_bytes!("../assets/bezel_ipad_landscape.png"),
                ),
            };
            let tex = if bezel == DeviceBezel::IPhoneX {
                load_png(ctx, name, bytes)
            } else {
                // Classic & iPad bezels ship with an opaque center in the source PNG; punch out the
                // exact measured inner screen cutout to alpha=0 so the dedicated Output window
                // underneath shines cleanly through ALL 3 iOS bezels!
                let ratios = bezel_inner_ratios(bezel, landscape);
                load_png_with_cutout(ctx, name, bytes, ratios)
            };
            self.active_bezel_tex = Some(tex);
            self.active_bezel_key = Some(key);
        }
        self.active_bezel_tex.as_ref().unwrap().id()
    }

    pub fn release_bezel(&mut self) {
        self.active_bezel_key = None;
        self.active_bezel_tex = None;
    }
}

fn pair(ctx: &Context, name: &str, normal: &[u8], hover: &[u8]) -> IconPair {
    IconPair {
        normal: load_png(ctx, name, normal),
        hover: load_png(ctx, &format!("{name}_hover"), hover),
    }
}

fn load_png(ctx: &Context, name: &str, bytes: &[u8]) -> TextureHandle {
    let img = image::load_from_memory(bytes)
        .expect("embedded PNG asset decode failed")
        .to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color_img = ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    ctx.load_texture(name, color_img, TextureOptions::LINEAR)
}

fn load_png_with_cutout(
    ctx: &Context,
    name: &str,
    bytes: &[u8],
    ratios: (f32, f32, f32, f32),
) -> TextureHandle {
    let mut img = image::load_from_memory(bytes)
        .expect("embedded PNG asset decode failed")
        .to_rgba8();
    let w = img.width();
    let h = img.height();
    let x0 = ((w as f32 * ratios.0).floor() as u32).min(w);
    let y0 = ((h as f32 * ratios.1).floor() as u32).min(h);
    let x1 = (w.saturating_sub((w as f32 * ratios.2).floor() as u32)).min(w);
    let y1 = (h.saturating_sub((h as f32 * ratios.3).floor() as u32)).min(h);
    // Clear the inner screen region to transparent, and strip any 1-3px dark `#333333` inner
    // fringe on the iPad/Classic bezel PNG so linear sampling never bleeds a gray halo.
    let bx0 = x0.saturating_sub(3);
    let by0 = y0.saturating_sub(3);
    let bx1 = (x1 + 3).min(w);
    let by1 = (y1 + 3).min(h);
    for y in by0..by1 {
        for x in bx0..bx1 {
            let inside = x >= x0 && x < x1 && y >= y0 && y < y1;
            let p = img.get_pixel_mut(x, y);
            if inside || (p[0] < 100 && p[1] < 100 && p[2] < 100) {
                p[3] = 0;
            }
        }
    }
    let size = [w as usize, h as usize];
    let color_img = ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    ctx.load_texture(name, color_img, TextureOptions::LINEAR)
}

fn setup_vietnamese_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        r"C:\Windows\Fonts\tahoma.ttf",
    ];
    for p in candidates {
        if let Ok(bytes) = std::fs::read(p) {
            fonts
                .font_data
                .insert("win_ui".into(), FontData::from_owned(bytes));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "win_ui".into());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("win_ui".into());
            break;
        }
    }
    ctx.set_fonts(fonts);
}
