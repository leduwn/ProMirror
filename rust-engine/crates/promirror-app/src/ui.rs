use std::time::{Duration, Instant};

use egui::{
    Align, Align2, Color32, Context, FontId, Frame, Layout, Pos2, Rect, RichText, Rounding, Sense,
    Stroke, TextureId, Ui, Vec2,
};
use promirror_audio::wasapi::AudioDeviceInfo;

use crate::assets::{IconPair, UiAssets};
use crate::config::{AppConfig, ColorPreset};
use crate::egui_d3d11::VIDEO_TEXTURE_ID;
use crate::updater::ReleaseInfo;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenPage {
    Home,
    WifiGuide,
    UsbGuide,
    Mirroring,
    Settings(SettingsSubPage),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsSubPage {
    Main,
    General,
    Mobile,
    Capture,
    HotKey,
    About,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceBezel {
    IPhoneX,
    Classic,
    IPad,
}

#[derive(Clone, Debug)]
pub struct WhiteboardStroke {
    pub color: Color32,
    pub width: f32,
    pub points_norm: Vec<[f32; 2]>,
}

/// Full 9-state USB connection & driver wizard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsbGuideStage {
    WaitingCable,
    NeedDriver,
    InstallingDriver { started_ms: u64 },
    InstallSuccess { finished_ms: u64 },
    InstallFailed(String),
    DriverConflict,
    NeedTrust { show_help_tips: bool },
    Connecting { percent: u8, started_ms: u64 },
    ConnectFailed(String),
}

#[derive(Default)]
pub struct UiActions {
    pub drag_window: bool,
    pub minimize: bool,
    pub close_or_disconnect: bool,
    pub toggle_fullscreen: bool,
    pub rotate_cw: bool,
    pub take_screenshot: bool,
    pub open_output_folder: bool,
    pub config_changed: bool,
    pub vcam_toggled: Option<bool>,
    pub airplay_restart_requested: bool,
    pub install_usb_driver: bool,
    pub restart_usb_service: bool,
    pub check_usb_trust_now: bool,
    pub register_vcam_admin: bool,
    pub quality_changed: Option<i32>,
    pub audio_device_changed: Option<String>,
    pub topmost_changed: Option<bool>,
    pub resize_for_mirror: bool,
    pub check_update_manual: bool,
    pub start_update_download: Option<ReleaseInfo>,
    pub skip_update_version: Option<String>,
    pub open_update_url: Option<String>,
}

pub struct AppState {
    pub page: ScreenPage,
    pub prev_page_before_settings: ScreenPage,
    /// When mirroring, clicking Settings opens Settings INSIDE the phone bezel (just like original ProMirror!).
    pub mirror_settings_sub: Option<SettingsSubPage>,
    pub config: AppConfig,
    pub airplay_name_draft: String,

    // Connection & stream state
    pub bridge_ready: bool,
    pub airplay_ok: bool,
    pub airplay_err_code: i32,
    pub usb_service_ok: bool,
    pub mirroring: bool,
    pub via_usb: bool,
    pub usb_state_code: i32,
    pub usb_driver_ok: bool,
    pub usb_trusted: bool,
    pub usb_stage: UsbGuideStage,
    pub uptime_ms: u64,
    pub device_name: String,
    pub device_model: String,
    pub bezel: DeviceBezel,
    /// Dedicated Virtual Camera slot (0..3 -> "ProMirror Video" .. "ProMirror Video 4")
    pub vcam_slot: usize,
    pub active_device_count: usize,

    // Video & view state
    pub video_w: u32,
    pub video_h: u32,
    pub user_rotation: i32,
    pub stream_rotation: i32,
    pub paused: bool,
    pub fullscreen: bool,
    pub simple_mode: bool,
    pub toolbar_open: bool,

    // Display options
    pub fast_decode_mode: bool,
    // Live physical pixel size of the dedicated Output window (`w × h`)
    pub output_px_size: (u32, u32),

    // Whiteboard state
    pub whiteboard_on: bool,
    pub wb_color: Color32,
    pub wb_width: f32,
    pub wb_strokes: Vec<WhiteboardStroke>,

    // Audio devices
    pub audio_devices: Vec<AudioDeviceInfo>,

    // Telemetry
    #[allow(dead_code)]
    pub adapter_name: String,
    pub hw_decode: bool,
    pub vcam_active: bool,

    // Toast notification
    pub toast_text: Option<(String, Instant)>,

    // GitHub Releases Auto-Update UI state
    pub update_checking: bool,
    pub update_status_text: Option<String>,
    pub update_prompt: Option<ReleaseInfo>,
    pub update_downloading: Option<(u64, u64)>,
    pub update_error: Option<String>,

    // Transparent DirectComposition mode active
    pub transparent_window: bool,
    // Dedicated borderless opaque Output window active underneath Preview (exact original ProMirror!)
    pub using_output_window: bool,
}

impl AppState {
    pub fn new(
        config: AppConfig,
        adapter_name: String,
        hw_decode: bool,
        transparent_window: bool,
    ) -> Self {
        let airplay_name_draft = config.airplay_name.clone();
        let audio_devices = promirror_audio::wasapi::list_output_devices().unwrap_or_default();
        Self {
            page: ScreenPage::Home,
            prev_page_before_settings: ScreenPage::Home,
            mirror_settings_sub: None,
            config,
            airplay_name_draft,
            bridge_ready: false,
            airplay_ok: false,
            airplay_err_code: 0,
            usb_service_ok: false,
            mirroring: false,
            via_usb: false,
            usb_state_code: 0,
            usb_driver_ok: false,
            usb_trusted: false,
            usb_stage: UsbGuideStage::WaitingCable,
            uptime_ms: 0,
            device_name: String::new(),
            device_model: String::new(),
            bezel: DeviceBezel::IPhoneX,
            vcam_slot: 0,
            active_device_count: 0,
            video_w: 0,
            video_h: 0,
            user_rotation: 0,
            stream_rotation: 0,
            paused: false,
            fullscreen: false,
            simple_mode: false,
            toolbar_open: true,
            fast_decode_mode: true,
            output_px_size: (0, 0),
            whiteboard_on: false,
            wb_color: Color32::from_rgb(239, 68, 68),
            wb_width: 3.5,
            wb_strokes: Vec::new(),
            audio_devices,
            adapter_name,
            hw_decode,
            vcam_active: false,
            toast_text: None,
            update_checking: false,
            update_status_text: None,
            update_prompt: None,
            update_downloading: None,
            update_error: None,
            transparent_window,
            using_output_window: false,
        }
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast_text = Some((msg.into(), Instant::now() + Duration::from_secs(3)));
    }

    pub fn vcam_name(&self) -> &'static str {
        match self.vcam_slot {
            0 => "ProMirror Video",
            1 => "ProMirror Video 2",
            2 => "ProMirror Video 3",
            _ => "ProMirror Video 4",
        }
    }

    pub fn total_rotation(&self) -> i32 {
        (self.user_rotation + self.stream_rotation).rem_euclid(4)
    }

    pub fn effective_video_size(&self) -> (u32, u32) {
        if self.video_w == 0 || self.video_h == 0 {
            return (0, 0);
        }
        if self.total_rotation() % 2 == 1 {
            (self.video_h, self.video_w)
        } else {
            (self.video_w, self.video_h)
        }
    }

    pub fn is_landscape(&self) -> bool {
        let (w, h) = self.effective_video_size();
        w > h
    }

    pub fn open_settings(&mut self) {
        if self.mirroring && self.page == ScreenPage::Mirroring {
            if self.mirror_settings_sub.is_some() {
                self.mirror_settings_sub = None;
            } else {
                self.mirror_settings_sub = Some(SettingsSubPage::Main);
            }
            return;
        }
        if !matches!(self.page, ScreenPage::Settings(_)) {
            self.prev_page_before_settings = self.page;
            self.page = ScreenPage::Settings(SettingsSubPage::Main);
        } else {
            self.page = self.prev_page_before_settings;
        }
    }
}

// Original ProMirror Palette (extracted verbatim from SettingPanel.cs, SettingItem.cs, MirrorForm.cs)
const BG_WHITE: Color32 = Color32::WHITE;
const BG_LIGHT: Color32 = Color32::from_rgb(250, 250, 250);
const HEADER_BG: Color32 = Color32::from_rgb(244, 244, 244);
const ROW_HOVER_BG: Color32 = Color32::from_rgb(239, 246, 250);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(224, 228, 234);
const DIVIDER_LINE: Color32 = Color32::from_rgb(232, 235, 240);
const BLUE_ACCENT: Color32 = Color32::from_rgb(13, 131, 251);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(51, 51, 51);
const TEXT_HEADER: Color32 = Color32::from_rgb(68, 68, 68);
const TEXT_SECTION: Color32 = Color32::from_rgb(153, 153, 153);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(112, 120, 132);
const PILL_BG: Color32 = Color32::from_rgba_premultiplied(18, 20, 24, 224);

/// Dedicated transparent top band ABOVE the portrait phone bezel for the dark control pill
/// so `[⏸][📌][⟳][—][✕]` NEVER overlaps the iPhone status bar (Wi-Fi / battery)!
pub const TOP_PILL_BAND_H: f32 = 34.0;
/// Outer transparent shadow margin around disconnected rounded window card.
pub const CARD_SHADOW_PAD: f32 = 8.0;
/// Toolbar width reserved on the right of portrait phone bezel (50px bar + 12px gripper + 10px margin).
pub const TOOLBAR_PORTRAIT_OPEN_W: f32 = 72.0;
pub const TOOLBAR_PORTRAIT_CLOSED_W: f32 = 22.0;
/// Toolbar height reserved above landscape phone bezel (48px bar + 12px gripper/margin).
pub const TOOLBAR_LANDSCAPE_OPEN_H: f32 = 62.0;
#[allow(dead_code)]
pub const TOOLBAR_LANDSCAPE_CLOSED_H: f32 = 22.0;

pub fn configure_light_theme(ctx: &Context) {
    let mut visuals = egui::Visuals::light();
    // Solid crisp white fill for Tooltips & ComboBox popups (NEVER transparent unreadable text!)
    visuals.window_fill = Color32::WHITE;
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.window_rounding = Rounding::same(8.0);
    visuals.window_shadow = egui::epaint::Shadow {
        offset: Vec2::new(0.0, 2.0),
        blur: 8.0,
        spread: 0.0,
        color: Color32::from_rgba_unmultiplied(0, 0, 0, 42),
    };
    visuals.popup_shadow = visuals.window_shadow;
    // Panels stay transparent so DirectComposition reveals desktop around the rounded card & phone bezel!
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.selection.bg_fill = BLUE_ACCENT;
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(242, 244, 248);
    visuals.widgets.inactive.rounding = Rounding::same(6.0);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(230, 238, 249);
    visuals.widgets.hovered.rounding = Rounding::same(6.0);
    visuals.widgets.active.bg_fill = BLUE_ACCENT;
    visuals.widgets.active.rounding = Rounding::same(6.0);
    ctx.set_visuals(visuals);
}

pub fn render_ui(ctx: &Context, state: &mut AppState, assets: &mut UiAssets) -> UiActions {
    let mut actions = UiActions::default();

    if let Some((_, exp)) = &state.toast_text {
        if Instant::now() >= *exp {
            state.toast_text = None;
        }
    }

    match state.page {
        ScreenPage::Mirroring => {
            render_mirroring_form(ctx, state, assets, &mut actions);
        }
        _ => {
            render_disconnected_window(ctx, state, assets, &mut actions);
        }
    }

    // Interactive Update Confirmation Dialog (asks user BEFORE downloading/installing!)
    if !state.fullscreen && state.update_prompt.is_some() {
        render_update_prompt_modal(ctx, state, &mut actions);
    }

    // Floating Toast (e.g. "Đã lưu ảnh chụp màn hình")
    if let Some((ref msg, _)) = state.toast_text {
        egui::Area::new(egui::Id::new("pm_toast"))
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 20.0))
            .interactable(false)
            .show(ctx, |ui| {
                Frame::none()
                    .fill(Color32::from_rgba_unmultiplied(24, 30, 42, 235))
                    .rounding(Rounding::same(18.0))
                    .inner_margin(egui::Margin::symmetric(14.0, 7.0))
                    .show(ui, |ui| {
                        ui.label(RichText::new(msg).color(Color32::WHITE).size(12.5));
                    });
            });
    }

    actions
}

// ============================================================================
// 1. DISCONNECTED WINDOW (Home / Wi-Fi Guide / USB Guide / Settings)
//    Faithful to original `MirrorForm` + `ConnectContentPanel` + `SettingPanel`
//    Floating rounded card on transparent DirectComposition canvas!
// ============================================================================

fn render_disconnected_window(
    ctx: &Context,
    state: &mut AppState,
    assets: &UiAssets,
    actions: &mut UiActions,
) {
    let screen = ctx.screen_rect();
    let pad = if state.transparent_window {
        CARD_SHADOW_PAD
    } else {
        0.0
    };
    let card_rect = screen.shrink(pad);
    let rounding = if state.transparent_window { 12.0 } else { 0.0 };

    egui::CentralPanel::default()
        .frame(Frame::none().fill(Color32::TRANSPARENT))
        .show(ctx, |ui| {
            let painter = ui.painter();

            // Soft layered outer shadow when running on DirectComposition transparent window
            if state.transparent_window {
                for (expand, alpha) in [(6.0, 10u8), (4.0, 16u8), (2.0, 22u8)] {
                    painter.rect_filled(
                        card_rect.expand(expand).translate(Vec2::new(0.0, 1.5)),
                        Rounding::same(rounding + expand * 0.5),
                        Color32::from_rgba_unmultiplied(0, 0, 0, alpha),
                    );
                }
            }

            // Main rounded white card background
            painter.rect(
                card_rect,
                Rounding::same(rounding),
                BG_LIGHT,
                Stroke::new(1.0_f32, BORDER_SUBTLE),
            );

            let header_h = 48.0;
            let header_rect = Rect::from_min_max(
                card_rect.min,
                Pos2::new(card_rect.right(), card_rect.top() + header_h),
            );
            let body_rect = Rect::from_min_max(
                Pos2::new(card_rect.left(), header_rect.bottom()),
                card_rect.max,
            );

            // Header background (#F4F4F4 with rounded top corners)
            painter.rect_filled(
                header_rect,
                Rounding {
                    nw: rounding,
                    ne: rounding,
                    sw: 0.0,
                    se: 0.0,
                },
                HEADER_BG,
            );
            painter.line_segment(
                [
                    Pos2::new(header_rect.left(), header_rect.bottom()),
                    Pos2::new(header_rect.right(), header_rect.bottom()),
                ],
                Stroke::new(1.0_f32, DIVIDER_LINE),
            );

            // Drag region over header (allocated BEFORE buttons? No — use interact with sense drag on empty space!)
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(header_rect), |ui| {
                render_disconnected_header(ui, header_rect, state, assets, actions);
            });

            // Body content clipped inside card
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(body_rect), |ui| {
                ui.set_clip_rect(body_rect.shrink(1.0));
                match state.page {
                    ScreenPage::Home => render_home_panel(ui, body_rect, state, assets),
                    ScreenPage::WifiGuide => render_wifi_guide_panel(ui, state, actions),
                    ScreenPage::UsbGuide => render_usb_guide_panel(ui, state, assets, actions),
                    ScreenPage::Settings(sub) => {
                        render_settings_body(ui, state, assets, sub, false, actions);
                    }
                    ScreenPage::Mirroring => {}
                }
            });
        });
}

fn render_disconnected_header(
    ui: &mut Ui,
    header_rect: Rect,
    state: &mut AppState,
    assets: &UiAssets,
    actions: &mut UiActions,
) {
    // Left side: Home or Back or Brand Logo
    let left_y = header_rect.center().y;
    match state.page {
        ScreenPage::Home => {
            let logo_r = Rect::from_center_size(Pos2::new(header_rect.left() + 26.0, left_y), Vec2::splat(20.0));
            ui.painter().image(
                assets.logo.id(),
                logo_r,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
            ui.painter().text(
                Pos2::new(logo_r.right() + 8.0, left_y),
                Align2::LEFT_CENTER,
                "ProMirror",
                FontId::proportional(14.5),
                TEXT_PRIMARY,
            );
        }
        ScreenPage::WifiGuide | ScreenPage::UsbGuide => {
            let home_r = Rect::from_center_size(Pos2::new(header_rect.left() + 24.0, left_y), Vec2::splat(26.0));
            if img_btn_at(ui, home_r, &assets.hdr_home, Vec2::new(18.0, 16.0), "Trang chủ", false) {
                state.page = ScreenPage::Home;
            }
            let title = if state.page == ScreenPage::WifiGuide {
                "Kết nối không dây Wi-Fi"
            } else {
                "Kết nối có dây USB"
            };
            ui.painter().text(
                header_rect.center(),
                Align2::CENTER_CENTER,
                title,
                FontId::proportional(14.0),
                TEXT_HEADER,
            );
        }
        ScreenPage::Settings(sub) => {
            let back_r = Rect::from_center_size(Pos2::new(header_rect.left() + 24.0, left_y), Vec2::splat(28.0));
            if img_btn_at(ui, back_r, &assets.set_back, Vec2::splat(16.0), "Quay lại", false) {
                if sub != SettingsSubPage::Main {
                    state.page = ScreenPage::Settings(SettingsSubPage::Main);
                } else {
                    state.page = state.prev_page_before_settings;
                }
            }
            ui.painter().text(
                header_rect.center(),
                Align2::CENTER_CENTER,
                settings_title(sub),
                FontId::proportional(14.0),
                TEXT_HEADER,
            );
        }
        ScreenPage::Mirroring => {}
    }

    // Right side buttons: [Menu/Settings]  [Minimize]  [Close] (exact order & spacing from MirrorForm.cs!)
    let close_r = Rect::from_center_size(Pos2::new(header_rect.right() - 22.0, left_y), Vec2::splat(26.0));
    let min_r = Rect::from_center_size(Pos2::new(header_rect.right() - 52.0, left_y), Vec2::splat(26.0));
    let menu_r = Rect::from_center_size(Pos2::new(header_rect.right() - 82.0, left_y), Vec2::splat(26.0));

    if img_btn_at(ui, close_r, &assets.hdr_close, Vec2::splat(12.0), "Đóng", false) {
        actions.close_or_disconnect = true;
    }
    if img_btn_at(ui, min_r, &assets.hdr_min, Vec2::splat(12.0), "Thu nhỏ", false) {
        actions.minimize = true;
    }
    let show_menu = !matches!(state.page, ScreenPage::Settings(_));
    if show_menu && img_btn_at(ui, menu_r, &assets.hdr_menu, Vec2::new(13.0, 12.0), "Cài đặt", false) {
        state.open_settings();
    }

    // Drag region between left and right buttons
    let drag_left = header_rect.left() + 44.0;
    let drag_right = if show_menu { menu_r.left() - 4.0 } else { min_r.left() - 4.0 };
    if drag_right > drag_left {
        let drag_rect = Rect::from_min_max(
            Pos2::new(drag_left, header_rect.top()),
            Pos2::new(drag_right, header_rect.bottom()),
        );
        let resp = ui.interact(drag_rect, egui::Id::new("pm_hdr_drag"), Sense::drag());
        if resp.drag_started() {
            actions.drag_window = true;
        }
    }
}

/// Clean Home panel with Wi-Fi & USB mirroring cards and subtle decorative dots.
fn render_home_panel(ui: &mut Ui, rect: Rect, state: &mut AppState, assets: &UiAssets) {
    let painter = ui.painter();
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));

    let orn_sz = Vec2::new(48.0, 52.0);
    let top_orn = Rect::from_min_size(Pos2::new(rect.right() - 60.0, rect.top() + 10.0), orn_sz);
    let bot_orn = Rect::from_min_size(Pos2::new(rect.left() + 14.0, rect.bottom() - 62.0), orn_sz);
    painter.image(assets.ornament.id(), top_orn, uv, Color32::from_white_alpha(170));
    painter.image(assets.ornament.id(), bot_orn, uv, Color32::from_white_alpha(150));

    ui.vertical_centered(|ui| {
        ui.add_space(22.0);
        ui.label(
            RichText::new("Vui lòng chọn phương thức phản chiếu")
                .size(16.0)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.add_space(22.0);

        let card_w = (rect.width() * 0.78).clamp(260.0, 326.0);
        let card_h = card_w * (167.0 / 291.0);

        if render_mode_card(
            ui,
            Vec2::new(card_w, card_h),
            assets.card_wifi.id(),
            assets.card_wifi_hover.id(),
            "Kết nối Wi-Fi",
            "Phản chiếu AirPlay iPhone/iPad siêu mượt 60 FPS",
            if state.airplay_ok {
                format!("● Sẵn sàng: {}", state.config.airplay_name)
            } else {
                "○ Đang khởi động AirPlay...".to_string()
            },
        ) {
            state.page = ScreenPage::WifiGuide;
        }

        ui.add_space(18.0);

        if render_mode_card(
            ui,
            Vec2::new(card_w, card_h),
            assets.card_usb.id(),
            assets.card_usb_hover.id(),
            "Kết nối USB",
            "Cắm dây độ trễ cực thấp (<5ms) cho game & live",
            if state.usb_service_ok {
                "● Cắm cáp iPhone để tự động chiếu".to_string()
            } else {
                "○ Đang khởi tạo dịch vụ USB...".to_string()
            },
        ) {
            state.page = ScreenPage::UsbGuide;
        }

        ui.add_space(20.0);

        Frame::none()
            .fill(Color32::from_rgba_unmultiplied(245, 248, 255, 238))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(219, 232, 254)))
            .rounding(Rounding::same(14.0))
            .inner_margin(egui::Margin::symmetric(16.0, 6.0))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("ProMirror v2.0 Rust")
                        .size(12.0)
                        .strong()
                        .color(Color32::from_rgb(47, 111, 237)),
                );
            });
    });
}

/// Places title, wrapped description, and status strictly in the right half (`x >= 41%` of card width)
/// so text NEVER overlaps the left 5G/USB icons.
fn render_mode_card(
    ui: &mut Ui,
    size: Vec2,
    normal_tex: TextureId,
    hover_tex: TextureId,
    title: &str,
    desc: &str,
    badge: String,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hovered = resp.hovered();
    let tex = if hovered { hover_tex } else { normal_tex };
    ui.painter().image(
        tex,
        rect,
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        Color32::WHITE,
    );

    let text_x = rect.left() + rect.width() * 0.42;
    let max_text_w = (rect.right() - text_x - 14.0).max(80.0);

    let title_galley = ui.painter().layout(
        title.to_string(),
        FontId::proportional(16.0),
        Color32::WHITE,
        max_text_w,
    );
    let title_y = rect.top() + rect.height() * 0.22;
    ui.painter()
        .galley(Pos2::new(text_x, title_y), title_galley, Color32::WHITE);

    let desc_galley = ui.painter().layout(
        desc.to_string(),
        FontId::proportional(12.0),
        Color32::from_rgba_unmultiplied(255, 255, 255, 232),
        max_text_w,
    );
    let desc_y = rect.top() + rect.height() * 0.43;
    ui.painter().galley(
        Pos2::new(text_x, desc_y),
        desc_galley,
        Color32::from_rgba_unmultiplied(255, 255, 255, 232),
    );

    let badge_galley = ui.painter().layout(
        badge,
        FontId::proportional(10.5),
        Color32::from_rgba_unmultiplied(232, 246, 255, 245),
        max_text_w,
    );
    let badge_y = rect.bottom() - badge_galley.size().y - 12.0;
    ui.painter().galley(
        Pos2::new(text_x, badge_y),
        badge_galley,
        Color32::from_rgba_unmultiplied(232, 246, 255, 245),
    );

    resp.clicked()
}

fn render_wifi_guide_panel(ui: &mut Ui, state: &mut AppState, actions: &mut UiActions) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        Frame::none()
            .inner_margin(egui::Margin::symmetric(18.0, 16.0))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("Đảm bảo iPhone / iPad và máy tính kết nối cùng một mạng Wi-Fi")
                                .size(12.5)
                                .color(TEXT_SECONDARY),
                        )
                        .wrap(),
                    );
                    ui.add_space(12.0);

                    usb_card(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Tên thiết bị:").strong().size(13.0).color(TEXT_PRIMARY));
                                ui.label(RichText::new(&state.config.airplay_name).strong().size(13.0).color(BLUE_ACCENT));
                            });
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Dịch vụ AirPlay:").strong().size(13.0).color(TEXT_PRIMARY));
                                if state.airplay_ok {
                                    ui.label(
                                        RichText::new("● Sẵn sàng (60 FPS)")
                                            .size(12.5)
                                            .color(Color32::from_rgb(22, 163, 74)),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new(format!("● Lỗi khởi tạo (mã {})", state.airplay_err_code))
                                            .size(12.5)
                                            .color(Color32::from_rgb(220, 38, 38)),
                                    );
                                }
                            });
                        });
                    });

                    ui.add_space(14.0);
                    usb_card(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("Hướng dẫn phản chiếu iPhone / iPad")
                                    .strong()
                                    .size(13.5)
                                    .color(TEXT_PRIMARY),
                            );
                            ui.add_space(10.0);
                            step_row(ui, "1", "Vuốt từ góc trên bên phải màn hình iPhone xuống để mở Trung tâm điều khiển.");
                            ui.add_space(8.0);
                            step_row(ui, "2", "Nhấn vào biểu tượng Phản chiếu màn hình (Screen Mirroring).");
                            ui.add_space(8.0);
                            step_row(
                                ui,
                                "3",
                                &format!("Chọn \"{}\" trong danh sách thiết bị để bắt đầu chiếu.", state.config.airplay_name),
                            );
                        });
                    });

                    ui.add_space(18.0);
                    ui.vertical_centered(|ui| {
                        if blue_primary_btn(ui, "Làm mới dịch vụ AirPlay", 220.0) {
                            actions.airplay_restart_requested = true;
                            state.set_toast("Đang khởi động lại dịch vụ AirPlay...");
                        }
                    });
                });
            });
    });
}

fn render_usb_guide_panel(
    ui: &mut Ui,
    state: &mut AppState,
    assets: &UiAssets,
    actions: &mut UiActions,
) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        Frame::none()
            .inner_margin(egui::Margin::symmetric(18.0, 14.0))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    let stage_clone = state.usb_stage.clone();
                    match stage_clone {
                        // 1. InstallingDriver (`InstallDriverPanel.cs` 1:1)
                        UsbGuideStage::InstallingDriver { started_ms } => {
                            let elapsed_s = state.uptime_ms.saturating_sub(started_ms) as f32 / 1000.0;
                            let prog = (0.15 + elapsed_s * 0.08).min(0.95);
                            usb_card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.image((assets.usb_connecting.id(), Vec2::new(86.0, 86.0)));
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new("Đang tự động cài đặt driver USB iPhone...")
                                            .strong()
                                            .size(14.5)
                                            .color(BLUE_ACCENT),
                                    );
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Vui lòng bấm \"Yes\" khi Windows hỏi quyền Admin (ProMirror-Driver.exe). Quá trình chỉ mất vài giây.")
                                                .size(12.0)
                                                .color(TEXT_SECONDARY),
                                        )
                                        .wrap(),
                                    );
                                    ui.add_space(14.0);
                                    ui.add(egui::ProgressBar::new(prog).show_percentage());
                                });
                            });
                        }

                        // 2. InstallSuccess (`InstallSuccessPanel.cs` 1:1)
                        UsbGuideStage::InstallSuccess { .. } => {
                            usb_card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.image((assets.usb_connecting.id(), Vec2::new(84.0, 84.0)));
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new("Cài đặt driver USB thành công!")
                                            .strong()
                                            .size(15.0)
                                            .color(Color32::from_rgb(22, 163, 74)),
                                    );
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Đang tự động kiểm tra quyền Tin cậy (Trust) trên iPhone để bắt đầu chiếu...")
                                                .size(12.0)
                                                .color(TEXT_SECONDARY),
                                        )
                                        .wrap(),
                                    );
                                    ui.add_space(14.0);
                                    if blue_primary_btn(ui, "Tiếp tục ngay", 220.0) {
                                        actions.check_usb_trust_now = true;
                                        state.usb_stage = if state.usb_trusted {
                                            UsbGuideStage::Connecting {
                                                percent: 30,
                                                started_ms: state.uptime_ms,
                                            }
                                        } else {
                                            UsbGuideStage::NeedTrust { show_help_tips: false }
                                        };
                                    }
                                });
                            });
                        }

                        // 3. InstallFailed (`InstallFailedPanel.cs` 1:1)
                        UsbGuideStage::InstallFailed(err_txt) => {
                            usb_card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.image((assets.usb_connecting.id(), Vec2::new(80.0, 80.0)));
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new("Cài đặt driver USB chưa hoàn tất")
                                            .strong()
                                            .size(14.5)
                                            .color(Color32::from_rgb(220, 38, 38)),
                                    );
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(RichText::new(err_txt).size(12.0).color(TEXT_SECONDARY))
                                            .wrap(),
                                    );
                                    ui.add_space(14.0);
                                    if blue_primary_btn(ui, "Thử cài đặt lại driver", 230.0) {
                                        actions.install_usb_driver = true;
                                    }
                                    ui.add_space(8.0);
                                    if gray_secondary_btn(ui, "Chuyển sang kết nối Wi-Fi", 230.0) {
                                        state.page = ScreenPage::WifiGuide;
                                    }
                                });
                            });
                        }

                        // 4. DriverConflict (`DriverConflictPanel.cs` 1:1)
                        UsbGuideStage::DriverConflict => {
                            usb_card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.image((assets.usb_connecting.id(), Vec2::new(74.0, 74.0)));
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new("Phát hiện xung đột driver iTunes")
                                            .strong()
                                            .size(14.5)
                                            .color(Color32::from_rgb(220, 38, 38)),
                                    );
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Máy đang dùng driver Apple/iTunes khác xung đột với chế độ chiếu USB.")
                                                .size(12.0)
                                                .color(TEXT_SECONDARY),
                                        )
                                        .wrap(),
                                    );
                                });
                                ui.add_space(10.0);
                                Frame::none()
                                    .fill(Color32::from_rgb(247, 248, 250))
                                    .rounding(Rounding::same(10.0))
                                    .inner_margin(egui::Margin::symmetric(12.0, 10.0))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.vertical(|ui| {
                                            ui.label(RichText::new("Phương án 1 (Khuyên dùng):").strong().size(12.5).color(TEXT_PRIMARY));
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new("Cài tự động driver USB ProMirror (ProMirror-Driver.exe) để chiếu có dây siêu mượt.")
                                                        .size(12.0)
                                                        .color(TEXT_SECONDARY),
                                                )
                                                .wrap(),
                                            );
                                            ui.add_space(8.0);
                                            ui.label(RichText::new("Phương án 2:").strong().size(12.5).color(TEXT_PRIMARY));
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new("Giữ nguyên iTunes và chuyển sang chiếu không dây AirPlay Wi-Fi.")
                                                        .size(12.0)
                                                        .color(TEXT_SECONDARY),
                                                )
                                                .wrap(),
                                            );
                                        });
                                    });
                                ui.add_space(12.0);
                                ui.vertical_centered(|ui| {
                                    if blue_primary_btn(ui, "Cài đặt driver & Tiếp tục chiếu", 240.0) {
                                        actions.install_usb_driver = true;
                                    }
                                    ui.add_space(8.0);
                                    if gray_secondary_btn(ui, "Chuyển sang phản chiếu Wi-Fi", 240.0) {
                                        state.page = ScreenPage::WifiGuide;
                                    }
                                });
                            });
                        }

                        // 5. NeedDriver (`CheckDriverPanel.cs` 1:1)
                        UsbGuideStage::NeedDriver => {
                            usb_card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.image((assets.usb_connecting.id(), Vec2::new(82.0, 82.0)));
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new("Chưa cài driver USB cho iPhone")
                                            .strong()
                                            .size(14.5)
                                            .color(Color32::from_rgb(220, 38, 38)),
                                    );
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Cần cài đặt Apple USB Driver (ProMirror-Driver.exe) để máy tính nhận hình ảnh từ iPhone.")
                                                .size(12.0)
                                                .color(TEXT_SECONDARY),
                                        )
                                        .wrap(),
                                    );
                                    ui.add_space(14.0);
                                    if blue_primary_btn(ui, "Cài đặt driver ngay", 230.0) {
                                        actions.install_usb_driver = true;
                                    }
                                    ui.add_space(8.0);
                                    if gray_secondary_btn(ui, "Dùng kết nối không dây Wi-Fi", 230.0) {
                                        state.page = ScreenPage::WifiGuide;
                                    }
                                });
                            });
                        }

                        // 6. NeedTrust (`TrustScreenPanel.cs` + `AusNotPopTrustTipForm.cs` 1:1!)
                        UsbGuideStage::NeedTrust { show_help_tips } => {
                            usb_card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("Vui lòng chọn \"Tin cậy\" trên iPhone")
                                            .strong()
                                            .size(15.0)
                                            .color(Color32::from_rgb(234, 88, 12)),
                                    );
                                    ui.add_space(10.0);

                                    // Visual mini iOS Trust alert mockup (matches TrustScreenPanel.cs)
                                    Frame::none()
                                        .fill(Color32::from_rgb(245, 246, 248))
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .rounding(Rounding::same(12.0))
                                        .inner_margin(egui::Margin::symmetric(14.0, 12.0))
                                        .show(ui, |ui| {
                                            ui.set_width(240.0);
                                            ui.vertical_centered(|ui| {
                                                ui.label(RichText::new("Tin cậy máy tính này?").strong().size(13.5).color(TEXT_PRIMARY));
                                                ui.add_space(4.0);
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new("Cài đặt và dữ liệu của bạn sẽ có thể truy cập từ máy tính này khi được kết nối.")
                                                            .size(11.0)
                                                            .color(TEXT_SECONDARY),
                                                    )
                                                    .wrap(),
                                                );
                                                ui.add_space(8.0);
                                                section_divider(ui);
                                                ui.horizontal(|ui| {
                                                    ui.add_space(28.0);
                                                    ui.label(RichText::new("Tin cậy").strong().size(13.0).color(BLUE_ACCENT));
                                                    ui.add_space(36.0);
                                                    ui.label(RichText::new("Không tin cậy").size(12.5).color(TEXT_SECTION));
                                                });
                                            });
                                        });

                                    ui.add_space(12.0);
                                    if blue_primary_btn(ui, "Đã bấm Tin cậy — Tiếp tục", 230.0) {
                                        actions.check_usb_trust_now = true;
                                        state.usb_stage = UsbGuideStage::Connecting {
                                            percent: 40,
                                            started_ms: state.uptime_ms,
                                        };
                                    }
                                    ui.add_space(8.0);
                                    if ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(if show_help_tips {
                                                    "Ẩn hướng dẫn khi không hiện cửa sổ Tin cậy"
                                                } else {
                                                    "Không hiện cửa sổ \"Tin cậy\" trên iPhone?"
                                                })
                                                .size(12.0)
                                                .underline()
                                                .color(BLUE_ACCENT),
                                            )
                                            .sense(Sense::click()),
                                        )
                                        .clicked()
                                    {
                                        state.usb_stage = UsbGuideStage::NeedTrust {
                                            show_help_tips: !show_help_tips,
                                        };
                                    }
                                });

                                if show_help_tips {
                                    ui.add_space(10.0);
                                    Frame::none()
                                        .fill(Color32::from_rgb(247, 249, 252))
                                        .rounding(Rounding::same(8.0))
                                        .inner_margin(egui::Margin::symmetric(10.0, 10.0))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.vertical(|ui| {
                                                step_row(ui, "1", "Mở khóa màn hình iPhone rồi rút cáp cắm lại cổng USB phía sau máy tính.");
                                                ui.add_space(5.0);
                                                step_row(ui, "2", "Nếu vẫn không hiện: vào Cài đặt iPhone → Cài đặt chung → Chuyển hoặc đặt lại iPhone → Đặt lại → Đặt lại vị trí & quyền riêng tư.");
                                                ui.add_space(5.0);
                                                step_row(ui, "3", "Bấm \"Khởi động lại dịch vụ USB\" ở cuối màn hình nếu máy vừa đổi driver.");
                                            });
                                        });
                                }
                            });
                        }

                        // 7. Connecting (`LoadingPanel.cs` 1:1 with live percentage & 15s watchdog!)
                        UsbGuideStage::Connecting { percent, .. } => {
                            let pct = percent.clamp(10, 99);
                            usb_card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.image((assets.usb_connecting.id(), Vec2::new(86.0, 86.0)));
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new(format!("Đang kết nối iPhone qua USB ({pct}%)"))
                                            .strong()
                                            .size(14.5)
                                            .color(BLUE_ACCENT),
                                    );
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Đang thiết lập kênh hình ảnh tốc độ cao — giữ nguyên cáp kết nối...")
                                                .size(12.0)
                                                .color(TEXT_SECONDARY),
                                        )
                                        .wrap(),
                                    );
                                    ui.add_space(12.0);
                                    ui.add(egui::ProgressBar::new((pct as f32) / 100.0).show_percentage());
                                });
                            });
                        }

                        // 8. ConnectFailed (`MirrorFailedPanel.cs` 1:1 with 3 instant recovery options!)
                        UsbGuideStage::ConnectFailed(reason) => {
                            usb_card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.image((assets.usb_connecting.id(), Vec2::new(76.0, 76.0)));
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new("Kết nối USB không thành công")
                                            .strong()
                                            .size(14.5)
                                            .color(Color32::from_rgb(220, 38, 38)),
                                    );
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(RichText::new(reason).size(12.0).color(TEXT_SECONDARY))
                                            .wrap(),
                                    );
                                    ui.add_space(12.0);
                                    if blue_primary_btn(ui, "Thử kết nối lại USB", 230.0) {
                                        actions.restart_usb_service = true;
                                    }
                                    ui.add_space(8.0);
                                    if gray_secondary_btn(ui, "Cài đặt lại driver (ProMirror-Driver)", 230.0) {
                                        actions.install_usb_driver = true;
                                    }
                                    ui.add_space(6.0);
                                    if gray_secondary_btn(ui, "Chuyển sang kết nối Wi-Fi", 230.0) {
                                        state.page = ScreenPage::WifiGuide;
                                    }
                                });
                            });
                        }

                        // 9. WaitingCable (Default clean USB guide)
                        UsbGuideStage::WaitingCable => {
                            usb_card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.image((assets.usb_connecting.id(), Vec2::new(86.0, 86.0)));
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new("Cắm cáp Lightning / USB-C vào iPhone")
                                            .strong()
                                            .size(14.5)
                                            .color(BLUE_ACCENT),
                                    );
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("ProMirror tự động phát hiện thiết bị, kiểm tra driver và phản chiếu ngay khi cắm dây.")
                                                .size(12.0)
                                                .color(TEXT_SECONDARY),
                                        )
                                        .wrap(),
                                    );
                                });
                            });

                            ui.add_space(14.0);
                            usb_card(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.label(RichText::new("Mẹo kết nối USB ổn định:").strong().size(13.0).color(TEXT_PRIMARY));
                                    ui.add_space(8.0);
                                    step_row(ui, "1", "Dùng cáp USB chính hãng hoặc hỗ trợ truyền dữ liệu tốc độ cao.");
                                    ui.add_space(6.0);
                                    step_row(ui, "2", "Cắm trực tiếp vào cổng USB trên mainboard PC (hạn chế qua hub chia).");
                                    ui.add_space(6.0);
                                    step_row(ui, "3", "Mở khóa màn hình iPhone và bấm \"Tin cậy\" nếu có thông báo.");
                                });
                            });
                        }
                    }

                    // Always-available quick USB troubleshooting links at bottom
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| {
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Label::new(
                                        RichText::new("Cài / Sửa driver (ProMirror-Driver)")
                                            .size(12.0)
                                            .underline()
                                            .color(BLUE_ACCENT),
                                    )
                                    .sense(Sense::click()),
                                )
                                .clicked()
                            {
                                actions.install_usb_driver = true;
                            }
                            ui.label(RichText::new("•").color(TEXT_SECTION));
                            if ui
                                .add(
                                    egui::Label::new(
                                        RichText::new("Khởi động lại USB")
                                            .size(12.0)
                                            .underline()
                                            .color(TEXT_SECONDARY),
                                    )
                                    .sense(Sense::click()),
                                )
                                .clicked()
                            {
                                actions.restart_usb_service = true;
                            }
                        });
                    });
                });
            });
    });
}

fn usb_card(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    Frame::none()
        .fill(BG_WHITE)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .rounding(Rounding::same(12.0))
        .inner_margin(egui::Margin::symmetric(16.0, 16.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

fn blue_primary_btn(ui: &mut Ui, label: &str, width: f32) -> bool {
    ui.add(
        egui::Button::new(RichText::new(label).color(Color32::WHITE).size(13.0))
            .fill(BLUE_ACCENT)
            .rounding(Rounding::same(8.0))
            .min_size(Vec2::new(width, 36.0)),
    )
    .clicked()
}

fn gray_secondary_btn(ui: &mut Ui, label: &str, width: f32) -> bool {
    ui.add(
        egui::Button::new(RichText::new(label).color(TEXT_PRIMARY).size(12.5))
            .fill(Color32::from_rgb(242, 244, 248))
            .rounding(Rounding::same(8.0))
            .min_size(Vec2::new(width, 32.0)),
    )
    .clicked()
}

// ============================================================================
// 2. MIRRORING WINDOW (Preview Bezel + Floating Toolbar + Dedicated Output)
// ============================================================================

/// Shared exact layout calculation for the Mirroring Preview window AND its dedicated Output window.
/// Returns `(phone_rect, video_rect, toolbar_anchor)` in logical coordinates of `screen`.
/// Because BOTH Preview and Output call this exact function, the cutout aligns to 0px error!
pub fn compute_mirror_layout(screen: Rect, state: &AppState) -> (Rect, Rect, Pos2) {
    let landscape = state.is_landscape();
    let show_bezel = !state.fullscreen && !state.config.borderless_video;

    let ipad_embedded_chrome = show_bezel && state.bezel == DeviceBezel::IPad;

    let (phone_rect, toolbar_anchor) = if state.fullscreen {
        (screen, Pos2::ZERO)
    } else if !landscape {
        // Reserve dedicated transparent TOP_PILL_BAND_H ABOVE iPhone bezels so the dark control pill
        // NEVER overlaps the iPhone status bar. For iPad, controls live directly inside the white
        // top bezel (exact original ApowerMirror `AppleMirrorForm.cs`), so top band is 0!
        let top_band = if ipad_embedded_chrome { 0.0 } else { TOP_PILL_BAND_H };
        let tb_res = if state.simple_mode {
            0.0
        } else if state.toolbar_open {
            TOOLBAR_PORTRAIT_OPEN_W
        } else {
            TOOLBAR_PORTRAIT_CLOSED_W
        };
        let p = Rect::from_min_max(
            Pos2::new(screen.left(), screen.top() + top_band),
            Pos2::new((screen.right() - tb_res).max(80.0), screen.bottom()),
        );
        // Attach toolbar right against the outer visual edge of the phone/iPad bezel!
        let outer_inset_r = if show_bezel {
            match state.bezel {
                DeviceBezel::IPhoneX => p.width() * (12.0 / 577.0),
                DeviceBezel::IPad => 11.0,
                DeviceBezel::Classic => 0.0,
            }
        } else {
            0.0
        };
        let top_offset = if show_bezel {
            match state.bezel {
                DeviceBezel::IPhoneX => p.height() * (68.0 / 1212.0),
                DeviceBezel::IPad => 64.0,
                DeviceBezel::Classic => 28.0,
            }
        } else {
            28.0
        };
        (p, Pos2::new(p.right() - outer_inset_r, p.top() + top_offset))
    } else {
        let tb_res = if state.simple_mode {
            if ipad_embedded_chrome { 0.0 } else { TOP_PILL_BAND_H }
        } else if state.toolbar_open {
            TOOLBAR_LANDSCAPE_OPEN_H
        } else if ipad_embedded_chrome {
            22.0
        } else {
            TOP_PILL_BAND_H
        };
        let p = Rect::from_min_max(
            Pos2::new(screen.left(), screen.top() + tb_res),
            screen.max,
        );
        let left_offset = if show_bezel {
            match state.bezel {
                DeviceBezel::IPhoneX => p.width() * (68.0 / 1212.0),
                DeviceBezel::IPad => 64.0,
                DeviceBezel::Classic => 36.0,
            }
        } else {
            36.0
        };
        let outer_inset_t = if show_bezel {
            match state.bezel {
                DeviceBezel::IPhoneX => p.height() * (11.0 / 576.0),
                DeviceBezel::IPad => 11.0,
                DeviceBezel::Classic => 0.0,
            }
        } else {
            0.0
        };
        (p, Pos2::new(p.left() + left_offset, p.top() + outer_inset_t))
    };

    let video_rect = if show_bezel {
        let inner = compute_bezel_inner_rect(phone_rect, state.bezel, landscape);
        fit_aspect_rect(inner, state.effective_video_size(), false)
    } else {
        fit_aspect_rect(
            phone_rect,
            state.effective_video_size(),
            state.fullscreen && state.config.fullscreen_stretch,
        )
    };

    (phone_rect, video_rect, toolbar_anchor)
}

fn render_mirroring_form(
    ctx: &Context,
    state: &mut AppState,
    assets: &mut UiAssets,
    actions: &mut UiActions,
) {
    let screen = ctx.screen_rect();
    let landscape = state.is_landscape();
    let show_bezel = !state.fullscreen && !state.config.borderless_video;
    let (phone_rect, video_rect, toolbar_anchor) = compute_mirror_layout(screen, state);

    let bezel_tex_opt = if show_bezel {
        Some(assets.bezel_texture(ctx, state.bezel, landscape))
    } else {
        None
    };

    // When using the dedicated Output window underneath, keep the CentralPanel transparent even in
    // Fullscreen (we paint 4 black letterbox strips AROUND video_rect instead of covering it!).
    let bg_fill = if state.fullscreen && !state.using_output_window {
        Color32::BLACK
    } else if state.transparent_window {
        Color32::TRANSPARENT
    } else {
        Color32::from_rgb(18, 20, 24)
    };

    egui::CentralPanel::default()
        .frame(Frame::none().fill(bg_fill))
        .show(ctx, |ui| {
            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            let iphonex_overlay_bezel = show_bezel && state.bezel == DeviceBezel::IPhoneX;

            // Fullscreen with dedicated Output window: paint 4 black letterbox bars AROUND video_rect
            // so the dedicated Output window in the middle shines cleanly at 60/120 FPS!
            if state.fullscreen && state.using_output_window {
                let p = ui.painter();
                if video_rect.top() > screen.top() {
                    p.rect_filled(
                        Rect::from_min_max(screen.min, Pos2::new(screen.right(), video_rect.top())),
                        Rounding::ZERO,
                        Color32::BLACK,
                    );
                }
                if video_rect.bottom() < screen.bottom() {
                    p.rect_filled(
                        Rect::from_min_max(Pos2::new(screen.left(), video_rect.bottom()), screen.max),
                        Rounding::ZERO,
                        Color32::BLACK,
                    );
                }
                if video_rect.left() > screen.left() {
                    p.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(screen.left(), video_rect.top()),
                            Pos2::new(video_rect.left(), video_rect.bottom()),
                        ),
                        Rounding::ZERO,
                        Color32::BLACK,
                    );
                }
                if video_rect.right() < screen.right() {
                    p.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(video_rect.right(), video_rect.top()),
                            Pos2::new(screen.right(), video_rect.bottom()),
                        ),
                        Rounding::ZERO,
                        Color32::BLACK,
                    );
                }
            }

            // Video OR Embedded Settings inside the phone screen!
            if let Some(sub) = state.mirror_settings_sub {
                // Embedded Settings inside the phone bezel (Output window underneath keeps streaming
                // clean 60 FPS gameplay to OBS / TikTok LIVE Studio while user tweaks settings!)
                let corner_r = if iphonex_overlay_bezel { 24.0 } else { 0.0 };
                ui.painter().rect_filled(video_rect, Rounding::same(corner_r), BG_WHITE);
                let inset_top = if iphonex_overlay_bezel && !landscape { 10.0 } else { 0.0 };
                let inner_set_rect = Rect::from_min_max(
                    Pos2::new(video_rect.left() + 2.0, video_rect.top() + inset_top),
                    Pos2::new(video_rect.right() - 2.0, video_rect.bottom() - 4.0),
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner_set_rect), |ui| {
                    ui.set_clip_rect(inner_set_rect);
                    render_embedded_settings(ui, inner_set_rect, state, assets, sub, actions);
                });
            } else {
                if !state.using_output_window {
                    // Fallback single-window mode (when DirectComposition transparency unavailable)
                    let video_round = if iphonex_overlay_bezel { 24.0 } else { 0.0 };
                    ui.painter().rect_filled(video_rect, Rounding::same(video_round), Color32::BLACK);
                    ui.painter().image(VIDEO_TEXTURE_ID, video_rect, uv, Color32::WHITE);
                } else if state.whiteboard_on {
                    // Almost-invisible alpha=1 hit-test film so whiteboard strokes capture mouse smoothly
                    ui.painter().rect_filled(
                        video_rect,
                        Rounding::ZERO,
                        Color32::from_rgba_unmultiplied(0, 0, 0, 1),
                    );
                }

                // Whiteboard strokes over live video
                for stroke in &state.wb_strokes {
                    if stroke.points_norm.len() >= 2 {
                        let pts: Vec<Pos2> = stroke
                            .points_norm
                            .iter()
                            .map(|&[nx, ny]| {
                                Pos2::new(
                                    video_rect.left() + nx * video_rect.width(),
                                    video_rect.top() + ny * video_rect.height(),
                                )
                            })
                            .collect();
                        ui.painter()
                            .add(egui::Shape::line(pts, Stroke::new(stroke.width, stroke.color)));
                    }
                }

                // Drag window / Whiteboard draw / Double-click fullscreen on phone surface
                let interact_resp = ui.interact(
                    phone_rect,
                    egui::Id::new("pm_phone_surface"),
                    Sense::click_and_drag(),
                );
                if state.whiteboard_on {
                    if let Some(pos) = interact_resp.interact_pointer_pos() {
                        if video_rect.contains(pos) {
                            let nx = ((pos.x - video_rect.left()) / video_rect.width().max(1.0))
                                .clamp(0.0, 1.0);
                            let ny = ((pos.y - video_rect.top()) / video_rect.height().max(1.0))
                                .clamp(0.0, 1.0);
                            if interact_resp.drag_started() {
                                state.wb_strokes.push(WhiteboardStroke {
                                    color: state.wb_color,
                                    width: state.wb_width,
                                    points_norm: vec![[nx, ny]],
                                });
                            } else if interact_resp.dragged() {
                                if let Some(last) = state.wb_strokes.last_mut() {
                                    last.points_norm.push([nx, ny]);
                                }
                            }
                        }
                    }
                } else if interact_resp.drag_started() && !state.fullscreen {
                    actions.drag_window = true;
                }
                if interact_resp.double_clicked() && !state.whiteboard_on {
                    actions.toggle_fullscreen = true;
                }
            }

            // ALL 3 bezels now have transparent inner cutouts -> draw bezel cleanly OVER video/settings!
            let ipad_embedded_chrome = show_bezel && state.bezel == DeviceBezel::IPad;
            if let Some(btex) = bezel_tex_opt {
                if state.bezel == DeviceBezel::IPad {
                    draw_ipad_nine_slice_bezel(ui.painter(), btex, phone_rect, landscape);
                } else {
                    ui.painter().image(btex, phone_rect, uv, Color32::WHITE);
                }
            }

            // Authentic ApowerMirror iPad chrome embedded directly inside the white iPad frame:
            // camera dot, Home button ring, device title (portrait), and integrated dark-on-white
            // window controls (no awkward floating black pill above the white iPad frame!).
            if ipad_embedded_chrome {
                render_ipad_frame_chrome(ui, phone_rect, landscape, state, assets, actions);
            }

            // 3. FLOATING DARK TOP PILL (iPhone / Borderless / Fullscreen hover)
            let show_pill = if state.fullscreen {
                ctx.pointer_hover_pos()
                    .map(|p| p.y < 52.0)
                    .unwrap_or(false)
                    || state.paused
            } else {
                !ipad_embedded_chrome
            };

            if show_pill {
                let pill_w = 152.0;
                let pill_h = 28.0;
                let pill_pos = if state.fullscreen {
                    Pos2::new(screen.right() - pill_w - 20.0, 12.0)
                } else if !landscape {
                    // Always cleanly ABOVE the phone bezel inside the dedicated TOP_PILL_BAND_H!
                    Pos2::new(
                        (phone_rect.right() - pill_w - 14.0).max(phone_rect.left() + 8.0),
                        screen.top() + (TOP_PILL_BAND_H - pill_h) * 0.5,
                    )
                } else {
                    // Landscape: right side of top strip above landscape bezel!
                    Pos2::new(
                        (phone_rect.right() - pill_w - 28.0).max(phone_rect.left() + 340.0),
                        (phone_rect.top() - pill_h - 6.0).max(screen.top() + 4.0),
                    )
                };

                let pill_rect = Rect::from_min_size(pill_pos, Vec2::new(pill_w, pill_h));
                ui.painter().rect_filled(pill_rect, Rounding::same(14.0), PILL_BG);
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(pill_rect), |ui| {
                    render_top_pill_buttons(ui, pill_rect, state, assets, actions);
                });
            }

            // 4. Whiteboard floating color bar at bottom when Whiteboard is active
            if state.whiteboard_on && state.mirror_settings_sub.is_none() {
                let wb_w = 246.0;
                let wb_h = 34.0;
                let wb_rect = Rect::from_center_size(
                    Pos2::new(video_rect.center().x, video_rect.bottom() - 28.0),
                    Vec2::new(wb_w, wb_h),
                );
                ui.painter().rect_filled(wb_rect, Rounding::same(17.0), PILL_BG);
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(wb_rect), |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.add_space(10.0);
                        for c in [
                            Color32::from_rgb(239, 68, 68),
                            Color32::from_rgb(250, 204, 21),
                            Color32::from_rgb(34, 197, 94),
                            Color32::from_rgb(59, 130, 246),
                            Color32::WHITE,
                        ] {
                            let sel = state.wb_color == c;
                            let (r, resp) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                            ui.painter().circle_filled(r.center(), if sel { 8.0 } else { 6.5 }, c);
                            if sel {
                                ui.painter().circle_stroke(
                                    r.center(),
                                    9.0,
                                    Stroke::new(1.5_f32, Color32::WHITE),
                                );
                            }
                            if resp.clicked() {
                                state.wb_color = c;
                            }
                        }
                        ui.add_space(6.0);
                        if text_pill_btn(ui, "Hoàn tác", false) {
                            state.wb_strokes.pop();
                        }
                        if text_pill_btn(ui, "Xóa", false) {
                            state.wb_strokes.clear();
                        }
                        if text_pill_btn(ui, "Xong", true) {
                            state.whiteboard_on = false;
                        }
                    });
                });
            }

            // 5. FLOATING WHITE ROUNDED TOOLBAR
            if !state.fullscreen && !state.simple_mode {
                render_floating_toolbar(ui, toolbar_anchor, landscape, state, assets, actions);
            } else if state.simple_mode && !state.fullscreen {
                // Subtle expand tab on bezel right edge to exit Simple Mode
                let tab_r = Rect::from_min_size(
                    Pos2::new(phone_rect.right() - 18.0, phone_rect.center().y - 26.0),
                    Vec2::new(14.0, 52.0),
                );
                if img_btn_at(ui, tab_r, &assets.tb_grip_open, Vec2::new(12.0, 50.0), "Hiện thanh công cụ", false) {
                    state.simple_mode = false;
                    actions.resize_for_mirror = true;
                }
            }
        });
}

fn render_top_pill_buttons(
    ui: &mut Ui,
    pill_rect: Rect,
    state: &mut AppState,
    assets: &UiAssets,
    actions: &mut UiActions,
) {
    let cy = pill_rect.center().y;
    let step = 28.0;
    let x0 = pill_rect.left() + 20.0;

    // 1. Pause / Play
    let r0 = Rect::from_center_size(Pos2::new(x0, cy), Vec2::splat(24.0));
    let pp_icon = if state.paused {
        &assets.pill_play
    } else {
        &assets.pill_pause
    };
    if img_btn_at(ui, r0, pp_icon, Vec2::splat(14.0), if state.paused { "Tiếp tục" } else { "Tạm dừng" }, false) {
        state.paused = !state.paused;
    }

    // 2. Pin Topmost
    let r1 = Rect::from_center_size(Pos2::new(x0 + step, cy), Vec2::splat(24.0));
    let pin_icon = if state.config.topmost {
        &assets.pill_pin_on
    } else {
        &assets.pill_pin_off
    };
    if img_btn_at(ui, r1, pin_icon, Vec2::splat(14.0), "Ghim luôn nổi trên cùng", false) {
        state.config.topmost = !state.config.topmost;
        actions.topmost_changed = Some(state.config.topmost);
        actions.config_changed = true;
    }

    // 3. Rotate 90°
    let r2 = Rect::from_center_size(Pos2::new(x0 + step * 2.0, cy), Vec2::splat(24.0));
    if img_btn_at(ui, r2, &assets.pill_rotate, Vec2::splat(14.0), "Xoay màn hình 90° (Ctrl+R)", false) {
        actions.rotate_cw = true;
    }

    // 4. Minimize
    let r3 = Rect::from_center_size(Pos2::new(x0 + step * 3.0, cy), Vec2::splat(24.0));
    if img_btn_at(ui, r3, &assets.pill_min, Vec2::splat(12.0), "Thu nhỏ", false) {
        actions.minimize = true;
    }

    // 5. Close / Disconnect
    let r4 = Rect::from_center_size(Pos2::new(x0 + step * 4.0, cy), Vec2::splat(24.0));
    if img_btn_at(ui, r4, &assets.pill_close, Vec2::splat(12.0), "Đóng / Ngắt kết nối", false) {
        actions.close_or_disconnect = true;
    }
}

/// 9-slice renderer for `bezel_ipad_portrait.png` / `bezel_ipad_landscape.png`.
/// Keeps the rounded iPad corners, outer shadow, and sleek fixed border thickness completely
/// distortion-free across ALL iPad screen ratios (4:3, 11"/Air 1.43:1, Mini 6/7 1.52:1).
fn draw_ipad_nine_slice_bezel(
    painter: &egui::Painter,
    tex: TextureId,
    rect: Rect,
    landscape: bool,
) {
    let (ul, ut, ur, ub) = bezel_inner_ratios(DeviceBezel::IPad, landscape);
    let (pl, pt, pr, pb) = ipad_bezel_padding_clamped(rect, landscape);

    let xs = [rect.left(), rect.left() + pl, rect.right() - pr, rect.right()];
    let ys = [rect.top(), rect.top() + pt, rect.bottom() - pb, rect.bottom()];
    let us = [0.0, ul, 1.0 - ur, 1.0];
    let vs = [0.0, ut, 1.0 - ub, 1.0];

    for row in 0..3 {
        for col in 0..3 {
            // Skip center screen cutout so dedicated Output window underneath shines at 100% alpha!
            if row == 1 && col == 1 {
                continue;
            }
            let dst = Rect::from_min_max(Pos2::new(xs[col], ys[row]), Pos2::new(xs[col + 1], ys[row + 1]));
            let uv = Rect::from_min_max(Pos2::new(us[col], vs[row]), Pos2::new(us[col + 1], vs[row + 1]));
            if dst.width() > 0.5 && dst.height() > 0.5 {
                painter.image(tex, dst, uv, Color32::WHITE);
            }
        }
    }
}

/// Renders authentic ApowerMirror iPad frame chrome directly inside the white iPad bezel:
/// - Front camera dot (`iPadFrameMicrophone`)
/// - Home button ring (`HomeButtonRect`)
/// - App icon + device title on top-left (portrait)
/// - Crisp dark-on-white `[Pause][Pin][Rotate][Min][Close]` buttons integrated in the bezel.
fn render_ipad_frame_chrome(
    ui: &mut Ui,
    phone_rect: Rect,
    landscape: bool,
    state: &mut AppState,
    assets: &UiAssets,
    actions: &mut UiActions,
) {
    let (pl, pt, pr, pb) = ipad_bezel_padding_clamped(phone_rect, landscape);
    let p = ui.painter();
    let shadow_inset = 10.0;

    if !landscape {
        // 1. Front camera dot centered in top white bezel
        let cam_center = Pos2::new(
            phone_rect.center().x,
            phone_rect.top() + shadow_inset + (pt - shadow_inset) * 0.5,
        );
        p.circle_filled(cam_center, 4.5, Color32::from_rgb(44, 48, 56));
        p.circle_stroke(cam_center, 4.5, Stroke::new(1.0_f32, Color32::from_rgb(175, 180, 188)));
        p.circle_filled(cam_center + Vec2::new(-1.0, -1.0), 1.3, Color32::from_rgb(120, 138, 170));

        // 2. Authentic iPad Home button ring centered in bottom white bezel
        let home_center = Pos2::new(
            phone_rect.center().x,
            phone_rect.bottom() - shadow_inset - (pb - shadow_inset) * 0.5,
        );
        p.circle_filled(home_center, 13.0, Color32::from_rgb(249, 250, 252));
        p.circle_stroke(home_center, 13.0, Stroke::new(1.5_f32, Color32::from_rgb(192, 198, 206)));
        p.circle_stroke(home_center, 11.2, Stroke::new(0.8_f32, Color32::from_rgb(225, 229, 234)));

        // 3. App icon + Device Name in top-left of white bezel (matching `AppleMirrorForm.cs`)
        let bar_cy = phone_rect.top() + shadow_inset + (pt - shadow_inset) * 0.5;
        let icon_rect = Rect::from_center_size(
            Pos2::new(phone_rect.left() + pl + 8.0, bar_cy),
            Vec2::splat(18.0),
        );
        p.image(
            assets.logo.id(),
            icon_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        let title_str = if state.device_name.is_empty() {
            "iPad".to_string()
        } else {
            state.device_name.clone()
        };
        let title_x = icon_rect.right() + 7.0;
        let max_title_w = (cam_center.x - title_x - 16.0).max(40.0);
        let galley = p.layout(
            title_str,
            FontId::proportional(12.5),
            TEXT_PRIMARY,
            max_title_w,
        );
        p.galley(
            Pos2::new(title_x, bar_cy - galley.size().y * 0.5),
            galley,
            TEXT_PRIMARY,
        );

        // 4. Integrated crisp dark-on-white controls in top-right of white bezel
        let step = 26.0;
        let right_x = phone_rect.right() - pr - 8.0;
        let centers = [
            Pos2::new(right_x - step * 4.0, bar_cy), // Pause
            Pos2::new(right_x - step * 3.0, bar_cy), // Pin
            Pos2::new(right_x - step * 2.0, bar_cy), // Rotate
            Pos2::new(right_x - step * 1.0, bar_cy), // Min
            Pos2::new(right_x, bar_cy),              // Close
        ];
        render_ipad_bezel_buttons(ui, centers, state, actions);
    } else {
        // Landscape iPad: rotated 90° CCW matching original `AppleMirrorForm.cs`:
        // - Left white bezel: top vertical controls + centered camera dot
        // - Right white bezel: centered Home button ring
        let left_cx = phone_rect.left() + shadow_inset + (pl - shadow_inset) * 0.5;
        let right_cx = phone_rect.right() - shadow_inset - (pr - shadow_inset) * 0.5;

        // 1. Camera dot centered vertically on left white bezel
        let cam_center = Pos2::new(left_cx, phone_rect.center().y);
        p.circle_filled(cam_center, 4.5, Color32::from_rgb(44, 48, 56));
        p.circle_stroke(cam_center, 4.5, Stroke::new(1.0_f32, Color32::from_rgb(175, 180, 188)));
        p.circle_filled(cam_center + Vec2::new(-1.0, -1.0), 1.3, Color32::from_rgb(120, 138, 170));

        // 2. Authentic iPad Home button ring centered vertically on right white bezel
        let home_center = Pos2::new(right_cx, phone_rect.center().y);
        p.circle_filled(home_center, 13.0, Color32::from_rgb(249, 250, 252));
        p.circle_stroke(home_center, 13.0, Stroke::new(1.5_f32, Color32::from_rgb(192, 198, 206)));
        p.circle_stroke(home_center, 11.2, Stroke::new(0.8_f32, Color32::from_rgb(225, 229, 234)));

        // 3. Vertical controls stacked on upper-left white bezel (`AppleMirrorForm.cs`: Close, Min, Rotate, Pin, Pause)
        let step = 26.0;
        let top_y = phone_rect.top() + pt + 12.0;
        let centers = [
            Pos2::new(left_cx, top_y + step * 4.0), // Pause
            Pos2::new(left_cx, top_y + step * 3.0), // Pin
            Pos2::new(left_cx, top_y + step * 2.0), // Rotate
            Pos2::new(left_cx, top_y + step * 1.0), // Min
            Pos2::new(left_cx, top_y),              // Close
        ];
        render_ipad_bezel_buttons(ui, centers, state, actions);
    }
}

fn render_ipad_bezel_buttons(
    ui: &mut Ui,
    centers: [Pos2; 5],
    state: &mut AppState,
    actions: &mut UiActions,
) {
    let specs: [(&str, &str, bool); 5] = [
        ("ipad_pause", if state.paused { "Tiếp tục" } else { "Tạm dừng" }, state.paused),
        ("ipad_pin", "Ghim luôn nổi trên cùng", state.config.topmost),
        ("ipad_rot", "Xoay màn hình 90° (Ctrl+R)", false),
        ("ipad_min", "Thu nhỏ", false),
        ("ipad_close", "Đóng / Ngắt kết nối", false),
    ];

    for (idx, ((id, tip, active), c)) in specs.into_iter().zip(centers).enumerate() {
        let r = Rect::from_center_size(c, Vec2::splat(22.0));
        let resp = ui.interact(r, egui::Id::new(id), Sense::click());
        let hovered = resp.hovered();
        if hovered || active {
            let bg = if idx == 4 && hovered {
                Color32::from_rgb(239, 68, 68)
            } else if active {
                Color32::from_rgb(224, 240, 255)
            } else {
                Color32::from_rgb(235, 238, 244)
            };
            ui.painter().rect_filled(r, Rounding::same(6.0), bg);
        }
        let fg = if idx == 4 && hovered {
            Color32::WHITE
        } else if active || hovered {
            BLUE_ACCENT
        } else {
            Color32::from_rgb(88, 94, 104)
        };
        let p = ui.painter();
        match idx {
            0 => {
                // Pause / Play
                if state.paused {
                    let pts = vec![
                        c + Vec2::new(-3.0, -4.5),
                        c + Vec2::new(4.5, 0.0),
                        c + Vec2::new(-3.0, 4.5),
                    ];
                    p.add(egui::Shape::convex_polygon(pts, fg, Stroke::NONE));
                } else {
                    p.rect_filled(Rect::from_center_size(c + Vec2::new(-2.4, 0.0), Vec2::new(2.2, 9.0)), Rounding::same(0.8), fg);
                    p.rect_filled(Rect::from_center_size(c + Vec2::new(2.4, 0.0), Vec2::new(2.2, 9.0)), Rounding::same(0.8), fg);
                }
            }
            1 => {
                // Pin dot/thumbtack
                p.circle_stroke(c + Vec2::new(0.0, -1.5), 3.4, Stroke::new(1.5_f32, fg));
                p.line_segment([c + Vec2::new(0.0, 2.0), c + Vec2::new(0.0, 5.5)], Stroke::new(1.5_f32, fg));
            }
            2 => {
                // Rotate CCW arc
                let mut pts = Vec::with_capacity(14);
                for k in 0..=12 {
                    let a = -0.3 + (k as f32 / 12.0) * 4.7;
                    pts.push(c + Vec2::new(a.cos() * 4.8, a.sin() * 4.8));
                }
                p.add(egui::Shape::line(pts, Stroke::new(1.5_f32, fg)));
                p.line_segment([c + Vec2::new(4.6, -1.4), c + Vec2::new(2.0, -3.5)], Stroke::new(1.4_f32, fg));
                p.line_segment([c + Vec2::new(4.6, -1.4), c + Vec2::new(6.2, -3.9)], Stroke::new(1.4_f32, fg));
            }
            3 => {
                // Minimize bar
                p.line_segment([c + Vec2::new(-4.5, 0.5), c + Vec2::new(4.5, 0.5)], Stroke::new(1.6_f32, fg));
            }
            _ => {
                // Close X
                p.line_segment([c + Vec2::new(-4.0, -4.0), c + Vec2::new(4.0, 4.0)], Stroke::new(1.6_f32, fg));
                p.line_segment([c + Vec2::new(4.0, -4.0), c + Vec2::new(-4.0, 4.0)], Stroke::new(1.6_f32, fg));
            }
        }
        if resp.on_hover_text(tip).clicked() {
            match idx {
                0 => state.paused = !state.paused,
                1 => {
                    state.config.topmost = !state.config.topmost;
                    actions.topmost_changed = Some(state.config.topmost);
                    actions.config_changed = true;
                }
                2 => actions.rotate_cw = true,
                3 => actions.minimize = true,
                _ => actions.close_or_disconnect = true,
            }
        }
    }
}

/// Compact floating white rounded toolbar with @2x PNG icons and collapse/expand controls.
fn render_floating_toolbar(
    ui: &mut Ui,
    anchor: Pos2,
    landscape: bool,
    state: &mut AppState,
    assets: &UiAssets,
    actions: &mut UiActions,
) {
    if !landscape {
        // Portrait: vertical floating rounded card on the RIGHT of the iPhone bezel
        if !state.toolbar_open {
            let tab_r = Rect::from_min_size(Pos2::new(anchor.x, anchor.y + 42.0), Vec2::new(14.0, 56.0));
            if img_btn_at(ui, tab_r, &assets.tb_grip_open, Vec2::new(12.0, 54.0), "Mở thanh công cụ", false) {
                state.toolbar_open = true;
                actions.resize_for_mirror = true;
            }
            return;
        }

        let bar_w = 50.0;
        let btn_step = 42.0;
        let btn_count = 7;
        let bar_h = 16.0 + (btn_count as f32) * btn_step;
        let bar_rect = Rect::from_min_size(anchor, Vec2::new(bar_w, bar_h));
        let bar_round = Rounding {
            nw: 0.0,
            ne: 10.0,
            se: 10.0,
            sw: 0.0,
        };

        // Soft floating shadow
        for (ex, al) in [(4.0, 12u8), (2.0, 20u8)] {
            ui.painter().rect_filled(
                bar_rect.expand(ex).translate(Vec2::new(1.5, 1.5)),
                bar_round,
                Color32::from_rgba_unmultiplied(0, 0, 0, al),
            );
        }
        ui.painter().rect(
            bar_rect,
            bar_round,
            Color32::from_rgb(252, 252, 253),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 20)),
        );

        // `<` Collapse tab attached directly to the right edge of the white bar
        let grip_r = Rect::from_min_size(
            Pos2::new(bar_rect.right() - 1.0, bar_rect.top() + 42.0),
            Vec2::new(13.0, 56.0),
        );
        if img_btn_at(ui, grip_r, &assets.tb_grip_close, Vec2::new(12.0, 54.0), "Thu gọn thanh công cụ", false) {
            state.toolbar_open = false;
            actions.resize_for_mirror = true;
        }

        let cx = bar_rect.center().x;
        let mut cy = bar_rect.top() + 28.0;
        render_toolbar_icon_items(ui, assets, state, actions, |idx| {
            let p = Pos2::new(cx, cy + (idx as f32) * btn_step);
            let _ = &mut cy;
            p
        });
    } else {
        // Landscape: horizontal floating rounded card ABOVE the top-left of the landscape bezel!
        if !state.toolbar_open {
            let tab_r = Rect::from_min_size(Pos2::new(anchor.x + 28.0, anchor.y - 18.0), Vec2::new(56.0, 16.0));
            let resp = ui.interact(tab_r, egui::Id::new("pm_land_tb_open"), Sense::click());
            let bg = if resp.hovered() { ROW_HOVER_BG } else { BG_WHITE };
            ui.painter().rect(
                tab_r,
                Rounding { nw: 7.0, ne: 7.0, sw: 0.0, se: 0.0 },
                bg,
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 22)),
            );
            draw_chevron(
                ui.painter(),
                tab_r.center(),
                ChevronDir::Up,
                4.5,
                if resp.hovered() { BLUE_ACCENT } else { TEXT_SECONDARY },
            );
            if resp.on_hover_text("Mở thanh công cụ").clicked() {
                state.toolbar_open = true;
                actions.resize_for_mirror = true;
            }
            return;
        }

        let bar_h = 46.0;
        let btn_step = 42.0;
        let btn_count = 7;
        let bar_w = 18.0 + (btn_count as f32) * btn_step + 28.0;
        let bar_rect = Rect::from_min_size(
            Pos2::new(anchor.x, (anchor.y - bar_h).max(4.0)),
            Vec2::new(bar_w, bar_h),
        );
        let bar_round = Rounding {
            nw: 10.0,
            ne: 10.0,
            se: 0.0,
            sw: 0.0,
        };

        for (ex, al) in [(4.0, 12u8), (2.0, 20u8)] {
            ui.painter().rect_filled(
                bar_rect.expand(ex).translate(Vec2::new(0.0, -1.0)),
                bar_round,
                Color32::from_rgba_unmultiplied(0, 0, 0, al),
            );
        }
        ui.painter().rect(
            bar_rect,
            bar_round,
            Color32::from_rgb(252, 252, 253),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 20)),
        );

        let x0 = bar_rect.left() + 28.0;
        let cy = bar_rect.center().y;
        render_toolbar_icon_items(ui, assets, state, actions, |idx| {
            Pos2::new(x0 + (idx as f32) * btn_step, cy)
        });

        // Crisp vector collapse chevron at right end of horizontal bar (never missing-glyph box!)
        let close_r = Rect::from_center_size(Pos2::new(bar_rect.right() - 16.0, cy), Vec2::splat(24.0));
        let resp = ui.interact(close_r, egui::Id::new("pm_land_tb_close"), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(close_r, Rounding::same(6.0), ROW_HOVER_BG);
        }
        draw_chevron(
            ui.painter(),
            close_r.center(),
            ChevronDir::Down,
            4.5,
            if resp.hovered() { BLUE_ACCENT } else { TEXT_SECONDARY },
        );
        if resp.on_hover_text("Thu gọn thanh công cụ").clicked() {
            state.toolbar_open = false;
            actions.resize_for_mirror = true;
        }
    }
}

fn render_toolbar_icon_items(
    ui: &mut Ui,
    assets: &UiAssets,
    state: &mut AppState,
    actions: &mut UiActions,
    mut pos_at: impl FnMut(usize) -> Pos2,
) {
    let hit = Vec2::splat(34.0);
    let ico = Vec2::splat(22.0);

    // 0. Fullscreen (F11)
    let r0 = Rect::from_center_size(pos_at(0), hit);
    let fs_pair = if state.fullscreen {
        &assets.tb_restore
    } else {
        &assets.tb_fullscreen
    };
    if img_btn_at(ui, r0, fs_pair, ico, "Toàn màn hình (F11)", state.fullscreen) {
        actions.toggle_fullscreen = true;
    }

    // 1. Screenshot (Ctrl+S)
    let r1 = Rect::from_center_size(pos_at(1), hit);
    if img_btn_at(ui, r1, &assets.tb_screenshot, ico, "Chụp ảnh màn hình (Ctrl+S)", false) {
        actions.take_screenshot = true;
    }

    // 2. Whiteboard (Ctrl+W)
    let r2 = Rect::from_center_size(pos_at(2), hit);
    if img_btn_stateful(
        ui,
        r2,
        &assets.tb_whiteboard,
        assets.tb_whiteboard_down.id(),
        ico,
        "Bảng trắng vẽ chú thích (Ctrl+W)",
        state.whiteboard_on,
    ) {
        state.whiteboard_on = !state.whiteboard_on;
        if state.whiteboard_on {
            state.mirror_settings_sub = None;
        }
    }

    // 3. Dedicated Virtual Camera per Device (`ProMirror Video` #1 .. `ProMirror Video 4` #4)
    let r3 = Rect::from_center_size(pos_at(3), hit);
    let vcam_lit = state.config.vcam_enabled && state.vcam_active;
    let cam_name = state.vcam_name();
    let vcam_tip = if vcam_lit {
        format!("Camera ảo #{}: Đang phát vào \"{cam_name}\" (Nhấn để tắt)", state.vcam_slot + 1)
    } else if state.config.vcam_enabled {
        format!("Camera ảo #{} ({cam_name}) chưa đăng ký trên Windows", state.vcam_slot + 1)
    } else {
        format!("Camera ảo: Đang tắt (Nhấn để bật \"{cam_name}\")")
    };
    if img_btn_stateful(
        ui,
        r3,
        &assets.tb_vcam,
        assets.tb_vcam_down.id(),
        ico,
        &vcam_tip,
        vcam_lit,
    ) {
        state.config.vcam_enabled = !state.config.vcam_enabled;
        actions.vcam_toggled = Some(state.config.vcam_enabled);
        actions.config_changed = true;
        state.set_toast(if state.config.vcam_enabled {
            format!("Đã bật Camera ảo (tự phân luồng {cam_name})")
        } else {
            "Đã tắt Camera ảo để tối ưu FPS".to_string()
        });
    }

    // 4. Rotate 90° (Ctrl+R)
    let r4 = Rect::from_center_size(pos_at(4), hit);
    if img_btn_at(ui, r4, &assets.tb_rotate, ico, "Xoay màn hình 90° (Ctrl+R)", false) {
        actions.rotate_cw = true;
    }

    // 5. Simple Mode (hide toolbar)
    let r5 = Rect::from_center_size(pos_at(5), hit);
    if img_btn_at(ui, r5, &assets.tb_simple, ico, "Chế độ gọn nhẹ (ẩn thanh công cụ)", state.simple_mode) {
        state.simple_mode = true;
        actions.resize_for_mirror = true;
    }

    // 6. Settings (opens directly INSIDE the phone bezel!)
    let r6 = Rect::from_center_size(pos_at(6), hit);
    let set_open = state.mirror_settings_sub.is_some();
    if img_btn_at(ui, r6, &assets.tb_settings, ico, "Cài đặt", set_open) {
        if set_open {
            state.mirror_settings_sub = None;
        } else {
            state.mirror_settings_sub = Some(SettingsSubPage::Main);
        }
    }
}

// ============================================================================
// 3. SETTINGS UI (Standalone + Embedded Inside Mirror Bezel)
//    Works identically inside the phone bezel (during mirroring) AND in main window.
// ============================================================================

fn render_embedded_settings(
    ui: &mut Ui,
    rect: Rect,
    state: &mut AppState,
    assets: &UiAssets,
    sub: SettingsSubPage,
    actions: &mut UiActions,
) {
    let hdr_h = 44.0;
    let hdr_rect = Rect::from_min_max(rect.min, Pos2::new(rect.right(), rect.top() + hdr_h));
    let body_rect = Rect::from_min_max(Pos2::new(rect.left(), hdr_rect.bottom()), rect.max);

    ui.painter().rect_filled(hdr_rect, Rounding::ZERO, HEADER_BG);
    ui.painter().line_segment(
        [
            Pos2::new(hdr_rect.left(), hdr_rect.bottom()),
            Pos2::new(hdr_rect.right(), hdr_rect.bottom()),
        ],
        Stroke::new(1.0_f32, DIVIDER_LINE),
    );

    let back_r = Rect::from_center_size(
        Pos2::new(hdr_rect.left() + 24.0, hdr_rect.center().y),
        Vec2::splat(28.0),
    );
    if img_btn_at(ui, back_r, &assets.set_back, Vec2::splat(16.0), "Quay lại", false) {
        if sub != SettingsSubPage::Main {
            state.mirror_settings_sub = Some(SettingsSubPage::Main);
        } else {
            state.mirror_settings_sub = None;
        }
    }

    ui.painter().text(
        hdr_rect.center(),
        Align2::CENTER_CENTER,
        settings_title(sub),
        FontId::proportional(13.5),
        TEXT_HEADER,
    );

    // Drag header to move phone window even while Settings is open!
    let drag_r = Rect::from_min_max(
        Pos2::new(back_r.right() + 4.0, hdr_rect.top()),
        hdr_rect.max,
    );
    if ui
        .interact(drag_r, egui::Id::new("pm_embed_set_drag"), Sense::drag())
        .drag_started()
    {
        actions.drag_window = true;
    }

    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(body_rect), |ui| {
        ui.set_clip_rect(body_rect);
        render_settings_body(ui, state, assets, sub, true, actions);
    });
}

fn settings_title(sub: SettingsSubPage) -> &'static str {
    match sub {
        SettingsSubPage::Main => "Cài đặt",
        SettingsSubPage::General => "Cài đặt chung",
        SettingsSubPage::Mobile => "Cài đặt phản chiếu điện thoại",
        SettingsSubPage::Capture => "Cài đặt chụp & lưu ảnh",
        SettingsSubPage::HotKey => "Cài đặt phím tắt",
        SettingsSubPage::About => "Giới thiệu",
    }
}

fn render_settings_body(
    ui: &mut Ui,
    state: &mut AppState,
    assets: &UiAssets,
    sub: SettingsSubPage,
    embedded: bool,
    actions: &mut UiActions,
) {
    let set_target = |state: &mut AppState, target: SettingsSubPage| {
        if embedded {
            state.mirror_settings_sub = Some(target);
        } else {
            state.page = ScreenPage::Settings(target);
        }
    };

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let full_w = ui.available_width();
            match sub {
                SettingsSubPage::Main => {
                    // Exact `SettingPanel` + `SettingItem` rows with official icons & right arrows!
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        if setting_item_row(ui, full_w, &assets.set_general, &assets.set_arrow, "Cài đặt chung") {
                            set_target(state, SettingsSubPage::General);
                        }
                        if setting_item_row(ui, full_w, &assets.set_mobile, &assets.set_arrow, "Cài đặt phản chiếu điện thoại") {
                            set_target(state, SettingsSubPage::Mobile);
                        }
                        if setting_item_row(ui, full_w, &assets.set_capture, &assets.set_arrow, "Cài đặt chụp & lưu ảnh") {
                            set_target(state, SettingsSubPage::Capture);
                        }
                        if setting_item_row(ui, full_w, &assets.set_hotkey, &assets.set_arrow, "Cài đặt phím tắt") {
                            set_target(state, SettingsSubPage::HotKey);
                        }
                        if setting_item_row(ui, full_w, &assets.set_about, &assets.set_arrow, "Giới thiệu") {
                            set_target(state, SettingsSubPage::About);
                        }
                    });
                }

                SettingsSubPage::Mobile => {
                    // 100% VERTICAL, pixel-faithful to original `SettingSubPanelMobile` (media_1798370626672_76a9b53e.png)!
                    Frame::none()
                        .fill(BG_WHITE)
                        .inner_margin(egui::Margin::symmetric(18.0, 14.0))
                        .show(ui, |ui| {
                            ui.set_width((full_w - 36.0).max(200.0));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 8.0;

                                // 1. Độ phân giải AirPlay
                                section_heading(ui, "Cài đặt độ phân giải AirPlay (iPhone & iPad • 60 FPS)");
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 16.0;
                                    for (val, label) in [(0, "720P"), (1, "1080P"), (4, "2K"), (5, "4K / Gốc")] {
                                        if pro_radio(ui, state.config.airplay_resolution == val, label) {
                                            state.config.airplay_resolution = val;
                                            actions.quality_changed = Some(val);
                                            actions.config_changed = true;
                                        }
                                    }
                                });

                                section_divider(ui);

                                // 2. Cài đặt hiển thị (matches original screenshot!)
                                section_heading(ui, "Cài đặt hiển thị");
                                ui.label(RichText::new("Màu sắc hình ảnh (áp dụng trực tiếp lên Output & Camera ảo)").size(12.0).color(TEXT_PRIMARY));
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 24.0;
                                    if pro_radio(ui, state.config.vivid_color, "Rực rỡ") {
                                        if !state.config.vivid_color {
                                            state.config.vivid_color = true;
                                            actions.config_changed = true;
                                        }
                                    }
                                    if pro_radio(ui, !state.config.vivid_color, "Tiêu chuẩn") {
                                        if state.config.vivid_color {
                                            state.config.vivid_color = false;
                                            actions.config_changed = true;
                                        }
                                    }
                                });
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new("Chế độ giải mã (khi màn hình đen vui lòng dùng chế độ tương thích)")
                                        .size(12.0)
                                        .color(TEXT_PRIMARY),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 16.0;
                                    if pro_radio(ui, state.fast_decode_mode, "Chế độ tốc độ cao") {
                                        state.fast_decode_mode = true;
                                    }
                                    if pro_radio(ui, !state.fast_decode_mode, "Chế độ tương thích") {
                                        state.fast_decode_mode = false;
                                    }
                                });

                                section_divider(ui);

                                // 3. Cài đặt chất lượng hình ảnh + Bộ màu (Gốc / PUBG Mobile / Dịu mắt)
                                section_heading(ui, "Cài đặt chất lượng hình ảnh");

                                ui.label(RichText::new("Bộ màu (áp dụng trực tiếp trên GPU)").size(12.0).color(TEXT_PRIMARY));
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let btn_w = ((ui.available_width() - 12.0) / 3.0).max(70.0);
                                    for (preset, label) in [
                                        (ColorPreset::Original, "Gốc"),
                                        (ColorPreset::PubgMobile, "PUBG Mobile"),
                                        (ColorPreset::EyeCare, "Dịu mắt"),
                                    ] {
                                        let active = state.config.color_preset == preset;
                                        if segment_pill_btn(ui, label, btn_w, active) {
                                            state.config.apply_preset(preset);
                                            actions.config_changed = true;
                                        }
                                    }
                                });

                                ui.add_space(4.0);
                                if pro_slider(ui, "Độ sáng", &mut state.config.light_value, 0, 100, "") {
                                    actions.config_changed = true;
                                }
                                if pro_slider(ui, "Độ bão hòa", &mut state.config.saturation_value, 0, 100, "") {
                                    actions.config_changed = true;
                                }
                                if pro_slider(ui, "Độ tương phản", &mut state.config.contrast_value, 0, 100, "") {
                                    actions.config_changed = true;
                                }
                                if pro_slider(ui, "Nhiệt độ màu (Lạnh ↔ Ấm)", &mut state.config.warmth_value, -50, 50, "") {
                                    actions.config_changed = true;
                                }
                                if pro_slider(ui, "Độ nét (CAS)", &mut state.config.sharpness_value, 0, 100, "%") {
                                    actions.config_changed = true;
                                }
                                let (eff_w, eff_h) = state.effective_video_size();
                                let color_status = if state.output_px_size.0 > 0 && eff_w > 0 {
                                    format!(
                                        "● Output đang xuất: {}×{} (tỉ lệ gốc {}×{} • đồng bộ màu GPU)",
                                        state.output_px_size.0, state.output_px_size.1, eff_w, eff_h
                                    )
                                } else {
                                    "● Mọi tinh chỉnh màu & độ nét áp dụng trực tiếp trên GPU cho cửa sổ Output và Camera ảo.".to_string()
                                };
                                ui.add(egui::Label::new(RichText::new(color_status).size(11.5).color(TEXT_SECONDARY)).wrap());

                                section_divider(ui);

                                // 4. Camera ảo (ProMirror Video)
                                section_heading(ui, "Hiển thị trong Virtual Camera");
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    let btn_w = ((ui.available_width() - 8.0) / 2.0).max(90.0);
                                    if segment_pill_btn(ui, "Tắt (Tối ưu FPS)", btn_w, !state.config.vcam_enabled) {
                                        if state.config.vcam_enabled {
                                            state.config.vcam_enabled = false;
                                            actions.vcam_toggled = Some(false);
                                            actions.config_changed = true;
                                        }
                                    }
                                    if segment_pill_btn(ui, "Bật Camera ảo", btn_w, state.config.vcam_enabled) {
                                        if !state.config.vcam_enabled {
                                            state.config.vcam_enabled = true;
                                            actions.vcam_toggled = Some(true);
                                            actions.config_changed = true;
                                        }
                                    }
                                });
                                let vcam_hint = if state.config.vcam_enabled {
                                    if state.vcam_active {
                                        format!(
                                            "● Máy này đang phát vào \"{}\" (Camera ảo #{} / hỗ trợ 4 camera độc lập)",
                                            state.vcam_name(),
                                            state.vcam_slot + 1
                                        )
                                    } else {
                                        "○ Chưa đăng ký 4 Camera ảo trên Windows — bấm nút bên dưới để đăng ký 1 chạm".to_string()
                                    }
                                } else {
                                    "Đang tắt — bật để mỗi máy chiếu tự phát vào 1 Camera ảo riêng (ProMirror Video 1..4).".to_string()
                                };
                                ui.add(egui::Label::new(RichText::new(vcam_hint).size(11.5).color(TEXT_SECONDARY)).wrap());
                                ui.add_space(6.0);
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Đăng ký 4 Camera ảo (ProMirror Video 1..4)")
                                                .size(11.5)
                                                .color(BLUE_ACCENT),
                                        )
                                        .fill(Color32::from_rgb(239, 246, 255))
                                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(191, 219, 254)))
                                        .rounding(Rounding::same(6.0))
                                        .min_size(Vec2::new(ui.available_width(), 28.0)),
                                    )
                                    .clicked()
                                {
                                    actions.register_vcam_admin = true;
                                }

                                section_divider(ui);

                                // 5. Âm thanh WASAPI độ trễ thấp
                                section_heading(ui, "Âm thanh phản chiếu (WASAPI)");
                                if pro_checkbox(ui, &mut state.config.audio_muted, "Tắt tiếng (Mute)") {
                                    actions.config_changed = true;
                                }
                                let mut vol_pct = (state.config.audio_volume * 100.0).round() as i32;
                                if pro_slider(ui, "Âm lượng", &mut vol_pct, 0, 200, "%") {
                                    state.config.audio_volume = (vol_pct as f32) / 100.0;
                                    actions.config_changed = true;
                                }
                                ui.label(RichText::new("Thiết bị phát âm thanh").size(12.0).color(TEXT_PRIMARY));
                                let cur_label = if state.config.audio_device.is_empty() {
                                    "Mặc định hệ thống".to_string()
                                } else {
                                    state.config.audio_device.clone()
                                };
                                egui::ComboBox::from_id_salt("pm_audio_dev_combo")
                                    .width(ui.available_width())
                                    .selected_text(cur_label)
                                    .show_ui(ui, |ui| {
                                        if ui
                                            .selectable_label(state.config.audio_device.is_empty(), "Mặc định hệ thống")
                                            .clicked()
                                        {
                                            state.config.audio_device.clear();
                                            actions.audio_device_changed = Some(String::new());
                                            actions.config_changed = true;
                                        }
                                        for dev in &state.audio_devices {
                                            let label = if dev.is_vb_cable {
                                                format!("{} (VB-Cable)", dev.name)
                                            } else {
                                                dev.name.clone()
                                            };
                                            if ui
                                                .selectable_label(state.config.audio_device == dev.name, label)
                                                .clicked()
                                            {
                                                state.config.audio_device = dev.name.clone();
                                                actions.audio_device_changed = Some(dev.name.clone());
                                                actions.config_changed = true;
                                            }
                                        }
                                    });

                                section_divider(ui);

                                // 6. Chức năng toàn màn hình (matches bottom of media_1798370626672_76a9b53e.png!)
                                section_heading(ui, "Chức năng toàn màn hình");
                                if pro_checkbox(
                                    ui,
                                    &mut state.config.auto_fullscreen,
                                    "Hiển thị toàn màn hình khi phản chiếu điện thoại",
                                ) {
                                    actions.config_changed = true;
                                }
                                if pro_checkbox(
                                    ui,
                                    &mut state.config.fullscreen_stretch,
                                    "Toàn màn hình xóa viền đen",
                                ) {
                                    actions.config_changed = true;
                                }

                                ui.add_space(10.0);
                                let reset_resp = ui.add(
                                    egui::Label::new(
                                        RichText::new("Khôi phục cài đặt mặc định")
                                            .size(12.0)
                                            .underline()
                                            .color(TEXT_SECTION),
                                    )
                                    .sense(Sense::click()),
                                );
                                if reset_resp.clicked() {
                                    state.config.apply_preset(ColorPreset::Original);
                                    state.config.vivid_color = false;
                                    state.config.vcam_enabled = false;
                                    state.config.auto_fullscreen = false;
                                    state.config.fullscreen_stretch = false;
                                    state.config.audio_muted = false;
                                    state.config.audio_volume = 1.0;
                                    actions.vcam_toggled = Some(false);
                                    actions.config_changed = true;
                                    state.set_toast("Đã khôi phục cài đặt mặc định");
                                }
                                ui.add_space(12.0);
                            });
                        });
                }

                SettingsSubPage::General => {
                    Frame::none()
                        .fill(BG_WHITE)
                        .inner_margin(egui::Margin::symmetric(18.0, 14.0))
                        .show(ui, |ui| {
                            ui.set_width((full_w - 36.0).max(200.0));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 10.0;
                                section_heading(ui, "Cài đặt chung");
                                if pro_checkbox(ui, &mut state.config.topmost, "Luôn ghim cửa sổ trên cùng (Topmost)") {
                                    actions.topmost_changed = Some(state.config.topmost);
                                    actions.config_changed = true;
                                }
                                if pro_checkbox(
                                    ui,
                                    &mut state.config.borderless_video,
                                    "Ẩn khung viền điện thoại (tối ưu quay OBS / TikTok)",
                                ) {
                                    actions.config_changed = true;
                                    actions.resize_for_mirror = true;
                                }
                                if pro_checkbox(
                                    ui,
                                    &mut state.config.low_latency_display,
                                    "Hiển thị độ trễ cực thấp (~1ms, Mailbox chống xé hình — tắt nếu OBS/TikTok cũ quay bị đen)",
                                ) {
                                    actions.config_changed = true;
                                }

                                section_divider(ui);
                                section_heading(ui, "Dịch vụ phản chiếu AirPlay");
                                if pro_checkbox(ui, &mut state.config.airplay_enabled, "Bật máy chủ AirPlay khi khởi động") {
                                    actions.config_changed = true;
                                    actions.airplay_restart_requested = true;
                                }
                                ui.label(RichText::new("Tên hiển thị AirPlay trên iPhone:").size(12.5).color(TEXT_PRIMARY));
                                ui.horizontal(|ui| {
                                    let edit_w = (ui.available_width() - 84.0).max(120.0);
                                    ui.add_sized(
                                        Vec2::new(edit_w, 30.0),
                                        egui::TextEdit::singleline(&mut state.airplay_name_draft),
                                    );
                                    if ui
                                        .add(
                                            egui::Button::new(RichText::new("Áp dụng").color(Color32::WHITE).size(12.5))
                                                .fill(BLUE_ACCENT)
                                                .rounding(Rounding::same(6.0))
                                                .min_size(Vec2::new(76.0, 30.0)),
                                        )
                                        .clicked()
                                    {
                                        let trimmed = state.airplay_name_draft.trim();
                                        if !trimmed.is_empty() {
                                            state.config.airplay_name = trimmed.to_string();
                                            actions.config_changed = true;
                                            actions.airplay_restart_requested = true;
                                            state.set_toast("Đã cập nhật tên AirPlay!");
                                        }
                                    }
                                });

                                section_divider(ui);
                                section_heading(ui, "Cập nhật phần mềm (GitHub Releases)");
                                if pro_checkbox(
                                    ui,
                                    &mut state.config.auto_check_update,
                                    "Tự động kiểm tra bản cập nhật mới khi mở ứng dụng",
                                ) {
                                    actions.config_changed = true;
                                }
                                ui.add_space(2.0);
                                ui.horizontal(|ui| {
                                    let btn_lbl = if state.update_checking {
                                        "Đang kiểm tra..."
                                    } else {
                                        "Kiểm tra cập nhật ngay"
                                    };
                                    let btn = ui.add_enabled(
                                        !state.update_checking && state.update_downloading.is_none(),
                                        egui::Button::new(
                                            RichText::new(btn_lbl).size(12.0).color(BLUE_ACCENT),
                                        )
                                        .fill(Color32::from_rgb(239, 246, 255))
                                        .stroke(Stroke::new(
                                            1.0_f32,
                                            Color32::from_rgb(191, 219, 254),
                                        ))
                                        .rounding(Rounding::same(6.0))
                                        .min_size(Vec2::new(155.0, 28.0)),
                                    );
                                    if btn.clicked() {
                                        actions.check_update_manual = true;
                                    }
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(format!("Hiện tại: v{APP_VERSION}"))
                                            .size(11.5)
                                            .color(TEXT_SECONDARY),
                                    );
                                });
                                if let Some(ref st_msg) = state.update_status_text {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(st_msg).size(11.5).color(TEXT_SECONDARY),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                        });
                }

                SettingsSubPage::Capture => {
                    Frame::none()
                        .fill(BG_WHITE)
                        .inner_margin(egui::Margin::symmetric(18.0, 14.0))
                        .show(ui, |ui| {
                            ui.set_width((full_w - 36.0).max(200.0));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 10.0;
                                section_heading(ui, "Định dạng ảnh chụp màn hình");
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 24.0;
                                    if pro_radio(ui, state.config.screenshot_png, "PNG (Nét nhất)") {
                                        state.config.screenshot_png = true;
                                        actions.config_changed = true;
                                    }
                                    if pro_radio(ui, !state.config.screenshot_png, "JPG (Nhẹ hơn)") {
                                        state.config.screenshot_png = false;
                                        actions.config_changed = true;
                                    }
                                });

                                section_divider(ui);
                                section_heading(ui, "Thư mục đầu ra");
                                Frame::none()
                                    .fill(BG_LIGHT)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .rounding(Rounding::same(6.0))
                                    .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new(state.config.output_dir.to_string_lossy().to_string())
                                                .size(12.0)
                                                .color(TEXT_PRIMARY),
                                        );
                                    });
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new("Mở thư mục lưu ảnh").color(Color32::WHITE).size(12.5))
                                            .fill(BLUE_ACCENT)
                                            .rounding(Rounding::same(6.0))
                                            .min_size(Vec2::new(160.0, 32.0)),
                                    )
                                    .clicked()
                                {
                                    actions.open_output_folder = true;
                                }
                            });
                        });
                }

                SettingsSubPage::HotKey => {
                    Frame::none()
                        .fill(BG_WHITE)
                        .inner_margin(egui::Margin::symmetric(18.0, 14.0))
                        .show(ui, |ui| {
                            ui.set_width((full_w - 36.0).max(200.0));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 8.0;
                                section_heading(ui, "Phím tắt chung");
                                for (action_lbl, key_lbl) in [
                                    ("Toàn màn hình", "F11 / Double-Click"),
                                    ("Thoát toàn màn hình / Đóng cài đặt", "Esc"),
                                    ("Chụp ảnh màn hình GPU", "Ctrl + S"),
                                    ("Xoay màn hình 90°", "Ctrl + R"),
                                    ("Bảng trắng vẽ chú thích", "Ctrl + W"),
                                    ("Tắt / Mở tiếng WASAPI", "Ctrl + M"),
                                ] {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(action_lbl).size(12.5).color(TEXT_PRIMARY));
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            Frame::none()
                                                .fill(BG_LIGHT)
                                                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                                .rounding(Rounding::same(4.0))
                                                .inner_margin(egui::Margin::symmetric(8.0, 3.0))
                                                .show(ui, |ui| {
                                                    ui.label(RichText::new(key_lbl).size(11.5).strong().color(BLUE_ACCENT));
                                                });
                                        });
                                    });
                                    section_divider(ui);
                                }
                            });
                        });
                }

                SettingsSubPage::About => {
                    let avail_h = ui.available_height().max(260.0);
                    let top_pad = ((avail_h - 230.0) * 0.42).clamp(20.0, 140.0);
                    Frame::none()
                        .fill(BG_WHITE)
                        .inner_margin(egui::Margin::symmetric(24.0, 16.0))
                        .show(ui, |ui| {
                            ui.set_width((full_w - 48.0).max(200.0));
                            ui.vertical_centered(|ui| {
                                ui.add_space(top_pad);

                                // Soft ambient glow behind Liquid Glass app icon
                                let (icon_box, _) =
                                    ui.allocate_exact_size(Vec2::splat(92.0), Sense::hover());
                                ui.painter().circle_filled(
                                    icon_box.center() + Vec2::new(0.0, 4.0),
                                    44.0,
                                    Color32::from_rgba_unmultiplied(46, 134, 255, 26),
                                );
                                ui.painter().image(
                                    assets.logo.id(),
                                    Rect::from_center_size(icon_box.center(), Vec2::splat(82.0)),
                                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                    Color32::WHITE,
                                );

                                ui.add_space(16.0);
                                ui.label(
                                    RichText::new("ProMirror")
                                        .strong()
                                        .size(22.0)
                                        .color(TEXT_PRIMARY),
                                );

                                ui.add_space(10.0);
                                Frame::none()
                                    .fill(Color32::from_rgb(239, 246, 255))
                                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(191, 219, 254)))
                                    .rounding(Rounding::same(16.0))
                                    .inner_margin(egui::Margin::symmetric(16.0, 6.0))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new("ProMirror v2.0 Rust")
                                                .strong()
                                                .size(13.0)
                                                .color(BLUE_ACCENT),
                                        );
                                    });

                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new(format!("Phiên bản {APP_VERSION}"))
                                        .size(12.0)
                                        .color(TEXT_SECONDARY),
                                );

                                ui.add_space(18.0);
                                ui.label(
                                    RichText::new("Phản chiếu màn hình iOS siêu mượt qua Wi-Fi & USB")
                                        .size(12.0)
                                        .color(TEXT_SECTION),
                                );

                                ui.add_space(14.0);
                                let check_lbl = if state.update_checking {
                                    "Đang kiểm tra bản cập nhật..."
                                } else {
                                    "Kiểm tra cập nhật (GitHub)"
                                };
                                if ui
                                    .add_enabled(
                                        !state.update_checking && state.update_downloading.is_none(),
                                        egui::Button::new(
                                            RichText::new(check_lbl).size(12.0).color(BLUE_ACCENT),
                                        )
                                        .fill(Color32::from_rgb(239, 246, 255))
                                        .stroke(Stroke::new(
                                            1.0_f32,
                                            Color32::from_rgb(191, 219, 254),
                                        ))
                                        .rounding(Rounding::same(16.0))
                                        .min_size(Vec2::new(186.0, 30.0)),
                                    )
                                    .clicked()
                                {
                                    actions.check_update_manual = true;
                                }
                                if let Some(ref st_msg) = state.update_status_text {
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(st_msg).size(11.5).color(TEXT_SECONDARY),
                                    );
                                }
                            });
                        });
                }
            }
        });
}

fn render_update_prompt_modal(ctx: &Context, state: &mut AppState, actions: &mut UiActions) {
    let Some(info) = state.update_prompt.clone() else {
        return;
    };
    let screen = ctx.screen_rect();
    let pad = if state.transparent_window && !state.mirroring {
        CARD_SHADOW_PAD
    } else {
        0.0
    };
    let backdrop = screen.shrink(pad);

    // Dimmed overlay inside the card bounds so the user clearly sees the update prompt
    egui::Area::new(egui::Id::new("pm_update_backdrop"))
        .order(egui::Order::Foreground)
        .fixed_pos(backdrop.min)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(backdrop.size(), Sense::click());
            ui.painter().rect_filled(
                rect,
                Rounding::same(if state.transparent_window && !state.mirroring {
                    12.0
                } else {
                    0.0
                }),
                Color32::from_rgba_unmultiplied(15, 23, 42, 128),
            );
        });

    let modal_w = (backdrop.width() - 36.0).clamp(260.0, 368.0);
    egui::Area::new(egui::Id::new("pm_update_modal"))
        .order(egui::Order::Foreground)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            Frame::none()
                .fill(BG_WHITE)
                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                .rounding(Rounding::same(12.0))
                .shadow(egui::epaint::Shadow {
                    offset: Vec2::new(0.0, 6.0),
                    blur: 20.0,
                    spread: 0.0,
                    color: Color32::from_rgba_unmultiplied(15, 23, 42, 64),
                })
                .inner_margin(egui::Margin::symmetric(18.0, 16.0))
                .show(ui, |ui| {
                    ui.set_width(modal_w - 36.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 8.0;

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Có bản cập nhật mới")
                                    .strong()
                                    .size(15.5)
                                    .color(TEXT_PRIMARY),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                Frame::none()
                                    .fill(Color32::from_rgb(239, 246, 255))
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgb(191, 219, 254),
                                    ))
                                    .rounding(Rounding::same(10.0))
                                    .inner_margin(egui::Margin::symmetric(8.0, 2.0))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(format!("v{}", info.version))
                                                .strong()
                                                .size(11.5)
                                                .color(BLUE_ACCENT),
                                        );
                                    });
                            });
                        });

                        let size_txt = if info.setup_size > 0 {
                            format!(" • {:.1} MB", info.setup_size as f64 / (1024.0 * 1024.0))
                        } else {
                            String::new()
                        };
                        ui.label(
                            RichText::new(format!(
                                "Hiện tại: v{APP_VERSION}  →  Mới nhất: v{}{size_txt}",
                                info.version
                            ))
                            .size(12.0)
                            .color(TEXT_SECONDARY),
                        );

                        if !info.notes.is_empty() {
                            Frame::none()
                                .fill(BG_LIGHT)
                                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                .rounding(Rounding::same(8.0))
                                .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    egui::ScrollArea::vertical()
                                        .max_height(130.0)
                                        .auto_shrink([false, true])
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&info.notes)
                                                        .size(11.5)
                                                        .color(TEXT_PRIMARY),
                                                )
                                                .wrap(),
                                            );
                                        });
                                });
                        }

                        if let Some((done, total)) = state.update_downloading {
                            let frac = if total > 0 {
                                (done as f32 / total as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            let done_mb = done as f64 / (1024.0 * 1024.0);
                            let total_mb = total as f64 / (1024.0 * 1024.0);
                            let pct = (frac * 100.0).round() as u32;
                            let progress_txt = if total > 0 {
                                format!("Đang tải bộ cài... {done_mb:.1} / {total_mb:.1} MB ({pct}%)")
                            } else {
                                format!("Đang tải bộ cài... {done_mb:.1} MB")
                            };
                            ui.label(
                                RichText::new(progress_txt)
                                    .size(12.0)
                                    .strong()
                                    .color(BLUE_ACCENT),
                            );
                            let (bar_r, _) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 8.0),
                                Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                bar_r,
                                Rounding::same(4.0),
                                Color32::from_rgb(226, 232, 240),
                            );
                            let fill_w = (bar_r.width() * frac).max(8.0);
                            ui.painter().rect_filled(
                                Rect::from_min_size(bar_r.min, Vec2::new(fill_w, bar_r.height())),
                                Rounding::same(4.0),
                                BLUE_ACCENT,
                            );
                            ui.label(
                                RichText::new(
                                    "Tải xong sẽ tự mở trình cài đặt ProMirror (vui lòng bấm Yes nếu Windows hỏi quyền Admin).",
                                )
                                .size(11.0)
                                .color(TEXT_SECTION),
                            );
                        } else {
                            if let Some(ref err) = state.update_error {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(err)
                                            .size(11.5)
                                            .color(Color32::from_rgb(220, 38, 38)),
                                    )
                                    .wrap(),
                                );
                            }

                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                let half_w = ((ui.available_width() - 8.0) * 0.5).max(100.0);
                                let primary_lbl = if info.setup_url.is_some() {
                                    "Cập nhật ngay"
                                } else {
                                    "Tải trên GitHub"
                                };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(primary_lbl)
                                                .strong()
                                                .size(12.5)
                                                .color(Color32::WHITE),
                                        )
                                        .fill(BLUE_ACCENT)
                                        .rounding(Rounding::same(8.0))
                                        .min_size(Vec2::new(half_w, 34.0)),
                                    )
                                    .clicked()
                                {
                                    if info.setup_url.is_some() {
                                        state.update_error = None;
                                        actions.start_update_download = Some(info.clone());
                                    } else {
                                        actions.open_update_url = Some(info.html_url.clone());
                                        state.update_prompt = None;
                                    }
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Để sau")
                                                .size(12.5)
                                                .color(TEXT_PRIMARY),
                                        )
                                        .fill(Color32::from_rgb(241, 245, 249))
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .rounding(Rounding::same(8.0))
                                        .min_size(Vec2::new(half_w, 34.0)),
                                    )
                                    .clicked()
                                {
                                    state.update_prompt = None;
                                    state.update_error = None;
                                }
                            });

                            ui.horizontal(|ui| {
                                let skip_resp = ui.add(
                                    egui::Label::new(
                                        RichText::new("Bỏ qua bản này")
                                            .size(11.5)
                                            .underline()
                                            .color(TEXT_SECTION),
                                    )
                                    .sense(Sense::click()),
                                );
                                if skip_resp.clicked() {
                                    actions.skip_update_version = Some(info.version.clone());
                                    state.update_prompt = None;
                                    state.update_error = None;
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let gh_resp = ui.add(
                                        egui::Label::new(
                                            RichText::new("Xem trên GitHub")
                                                .size(11.5)
                                                .underline()
                                                .color(BLUE_ACCENT),
                                        )
                                        .sense(Sense::click()),
                                    );
                                    if gh_resp.clicked() {
                                        actions.open_update_url = Some(info.html_url.clone());
                                    }
                                });
                            });
                        }
                    });
                });
        });
}

// ============================================================================
// 4. CUSTOM ORIGINAL PROMIRROR WIDGETS
//    (Exact match to CustomCheckBox, CustomSlider, SettingItem, ImageButton)
// ============================================================================

fn setting_item_row(
    ui: &mut Ui,
    width: f32,
    icon: &IconPair,
    arrow: &IconPair,
    title: &str,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 56.0), Sense::click());
    let hov = resp.hovered();
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    ui.painter().rect_filled(
        rect,
        Rounding::ZERO,
        if hov { ROW_HOVER_BG } else { BG_LIGHT },
    );
    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + 18.0, rect.bottom()),
            Pos2::new(rect.right() - 18.0, rect.bottom()),
        ],
        Stroke::new(1.0_f32, Color32::from_rgb(236, 238, 242)),
    );
    let ico_r = Rect::from_center_size(Pos2::new(rect.left() + 28.0, rect.center().y), Vec2::splat(19.0));
    ui.painter().image(icon.id(hov), ico_r, uv, Color32::WHITE);
    ui.painter().text(
        Pos2::new(rect.left() + 50.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(13.5),
        if hov { BLUE_ACCENT } else { TEXT_HEADER },
    );
    let arr_r = Rect::from_center_size(Pos2::new(rect.right() - 24.0, rect.center().y), Vec2::splat(16.0));
    ui.painter().image(arrow.id(hov), arr_r, uv, Color32::WHITE);
    resp.clicked()
}

fn section_heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(12.5).color(TEXT_SECTION));
}

fn section_divider(ui: &mut Ui) {
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().line_segment([r.left_center(), r.right_center()], Stroke::new(1.0_f32, DIVIDER_LINE));
    ui.add_space(2.0);
}

/// Exact ProMirror blue radio button (`CustomCheckBox` radio style from `media_1798370626672_76a9b53e.png`).
fn pro_radio(ui: &mut Ui, checked: bool, label: &str) -> bool {
    let resp = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 7.0;
            let (r, hit) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
            let c = r.center();
            if checked {
                ui.painter().circle_filled(c, 7.5, BLUE_ACCENT);
                ui.painter().circle_filled(c, 3.0, Color32::WHITE);
            } else {
                ui.painter().circle_stroke(
                    c,
                    7.0,
                    Stroke::new(1.3_f32, if hit.hovered() { BLUE_ACCENT } else { Color32::from_rgb(176, 184, 196) }),
                );
            }
            let lbl = ui.add(
                egui::Label::new(RichText::new(label).size(12.5).color(TEXT_PRIMARY)).sense(Sense::click()),
            );
            hit.clicked() || lbl.clicked()
        })
        .inner;
    resp
}

/// Exact ProMirror checkbox (`CustomCheckBox` square style).
fn pro_checkbox(ui: &mut Ui, checked: &mut bool, label: &str) -> bool {
    let clicked = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (r, hit) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::click());
            if *checked {
                ui.painter().rect_filled(r, Rounding::same(3.0), BLUE_ACCENT);
                let p = [
                    Pos2::new(r.left() + 3.5, r.center().y + 0.5),
                    Pos2::new(r.center().x - 0.5, r.bottom() - 3.5),
                    Pos2::new(r.right() - 3.0, r.top() + 3.5),
                ];
                ui.painter().add(egui::Shape::line(p.to_vec(), Stroke::new(1.8_f32, Color32::WHITE)));
            } else {
                ui.painter().rect_stroke(
                    r,
                    Rounding::same(3.0),
                    Stroke::new(1.2_f32, if hit.hovered() { BLUE_ACCENT } else { Color32::from_rgb(176, 184, 196) }),
                );
            }
            let lbl = ui.add(
                egui::Label::new(RichText::new(label).size(12.5).color(TEXT_PRIMARY)).sense(Sense::click()),
            );
            hit.clicked() || lbl.clicked()
        })
        .inner;
    if clicked {
        *checked = !*checked;
    }
    clicked
}

/// Exact ProMirror blue slider (`CustomSlider` from `media_1798370626672_76a9b53e.png` — thin blue bar + round thumb + right number!).
fn pro_slider(
    ui: &mut Ui,
    label: &str,
    value: &mut i32,
    min: i32,
    max: i32,
    suffix: &str,
) -> bool {
    let mut changed = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.label(RichText::new(label).size(12.5).color(TEXT_PRIMARY));
        ui.horizontal(|ui| {
            let val_w = 42.0;
            let track_w = (ui.available_width() - val_w - 8.0).max(100.0);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(track_w, 22.0), Sense::click_and_drag());
            let pad = 7.0;
            let x_min = rect.left() + pad;
            let x_max = (rect.right() - pad).max(x_min + 1.0);
            if resp.dragged() || resp.clicked() {
                if let Some(pos) = resp.interact_pointer_pos() {
                    let t = ((pos.x - x_min) / (x_max - x_min)).clamp(0.0, 1.0);
                    let nv = (min as f32 + t * ((max - min) as f32)).round() as i32;
                    if nv != *value {
                        *value = nv;
                        changed = true;
                    }
                }
            }
            let frac = ((*value - min) as f32 / ((max - min).max(1) as f32)).clamp(0.0, 1.0);
            let cy = rect.center().y;
            let knob_x = x_min + frac * (x_max - x_min);

            // Track background
            ui.painter().rect_filled(
                Rect::from_min_max(Pos2::new(x_min, cy - 2.0), Pos2::new(x_max, cy + 2.0)),
                Rounding::same(2.0),
                Color32::from_rgb(220, 226, 236),
            );
            // Active blue fill
            ui.painter().rect_filled(
                Rect::from_min_max(Pos2::new(x_min, cy - 2.0), Pos2::new(knob_x, cy + 2.0)),
                Rounding::same(2.0),
                BLUE_ACCENT,
            );
            // Blue circular thumb
            ui.painter().circle_filled(Pos2::new(knob_x, cy), 6.5, BLUE_ACCENT);
            ui.painter().circle_stroke(
                Pos2::new(knob_x, cy),
                7.0,
                Stroke::new(1.5_f32, Color32::WHITE),
            );

            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("{value}{suffix}"))
                    .size(12.5)
                    .color(TEXT_PRIMARY),
            );
        });
    });
    changed
}

fn segment_pill_btn(ui: &mut Ui, label: &str, width: f32, active: bool) -> bool {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .size(12.0)
                .color(if active { Color32::WHITE } else { TEXT_PRIMARY }),
        )
        .fill(if active {
            BLUE_ACCENT
        } else {
            Color32::from_rgb(242, 244, 248)
        })
        .stroke(Stroke::new(
            1.0_f32,
            if active { BLUE_ACCENT } else { BORDER_SUBTLE },
        ))
        .rounding(Rounding::same(6.0))
        .min_size(Vec2::new(width, 28.0)),
    )
    .clicked()
}

fn img_btn_at(
    ui: &mut Ui,
    hit_rect: Rect,
    pair: &IconPair,
    icon_size: Vec2,
    tip: &str,
    active: bool,
) -> bool {
    let resp = ui.interact(hit_rect, egui::Id::new((tip, hit_rect.min.x as i32, hit_rect.min.y as i32)), Sense::click());
    let hov = resp.hovered();
    if active {
        ui.painter().rect_filled(
            hit_rect,
            Rounding::same(6.0),
            Color32::from_rgba_unmultiplied(13, 131, 251, 26),
        );
    }
    let ico_r = Rect::from_center_size(hit_rect.center(), icon_size);
    ui.painter().image(
        pair.id(hov || active),
        ico_r,
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        Color32::WHITE,
    );
    resp.on_hover_text(tip).clicked()
}

fn img_btn_stateful(
    ui: &mut Ui,
    hit_rect: Rect,
    pair: &IconPair,
    active_tex: TextureId,
    icon_size: Vec2,
    tip: &str,
    active: bool,
) -> bool {
    let resp = ui.interact(hit_rect, egui::Id::new((tip, hit_rect.min.x as i32, hit_rect.min.y as i32)), Sense::click());
    let hov = resp.hovered();
    if active {
        ui.painter().rect_filled(
            hit_rect,
            Rounding::same(6.0),
            Color32::from_rgba_unmultiplied(13, 131, 251, 26),
        );
    }
    let tex = if active { active_tex } else { pair.id(hov) };
    let ico_r = Rect::from_center_size(hit_rect.center(), icon_size);
    ui.painter().image(
        tex,
        ico_r,
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        Color32::WHITE,
    );
    resp.on_hover_text(tip).clicked()
}

fn text_pill_btn(ui: &mut Ui, label: &str, accent: bool) -> bool {
    ui.add(
        egui::Button::new(RichText::new(label).size(11.5).color(Color32::WHITE))
            .fill(if accent {
                BLUE_ACCENT
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 28)
            })
            .rounding(Rounding::same(10.0))
            .min_size(Vec2::new(36.0, 22.0)),
    )
    .clicked()
}

fn step_row(ui: &mut Ui, num: &str, text: &str) {
    let row_w = ui.available_width();
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (r, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 9.5, BLUE_ACCENT);
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            num,
            FontId::proportional(11.5),
            Color32::WHITE,
        );
        let text_w = (row_w - 30.0).max(120.0);
        ui.allocate_ui_with_layout(
            Vec2::new(text_w, 0.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.add(
                    egui::Label::new(RichText::new(text).size(12.5).color(TEXT_PRIMARY)).wrap(),
                );
            },
        );
    });
}

#[derive(Clone, Copy)]
enum ChevronDir {
    Up,
    Down,
}

fn draw_chevron(
    painter: &egui::Painter,
    center: Pos2,
    dir: ChevronDir,
    half_w: f32,
    color: Color32,
) {
    let half_h = half_w * 0.55;
    let pts = match dir {
        ChevronDir::Up => vec![
            Pos2::new(center.x - half_w, center.y + half_h),
            Pos2::new(center.x, center.y - half_h),
            Pos2::new(center.x + half_w, center.y + half_h),
        ],
        ChevronDir::Down => vec![
            Pos2::new(center.x - half_w, center.y - half_h),
            Pos2::new(center.x, center.y + half_h),
            Pos2::new(center.x + half_w, center.y - half_h),
        ],
    };
    painter.add(egui::Shape::line(pts, Stroke::new(1.8_f32, color)));
}

// ============================================================================
// 5. PIXEL-MEASURED BEZEL CUTOUT RATIOS
// ============================================================================

/// Exact measured screen cutout fractions `(left, top, right, bottom)`:
/// - `bezel_iphonex_portrait.png` (577×1212): cutout `(42, 66, 539, 1145)` -> `pad = (42, 66, 37, 66)`
/// - `bezel_iphonex_landscape.png` (1212×576): cutout `(66, 37, 1145, 534)` -> `pad = (66, 37, 66, 41)`
/// - `bezel_classic_portrait.png` (783×1581): `pad = (34, 196, 40, 210)`
/// - `bezel_ipad_portrait.png` (1144×1480): measured screen `(116, 121, 1026, 1335)` -> `pad = (116, 121, 117, 144)`
/// - `bezel_ipad_landscape.png` (1480×1144): measured screen `(121, 117, 1335, 1027)` -> `pad = (121, 117, 144, 116)`
pub fn bezel_inner_ratios(bezel: DeviceBezel, landscape: bool) -> (f32, f32, f32, f32) {
    match (bezel, landscape) {
        (DeviceBezel::IPhoneX, false) => (42.0 / 577.0, 66.0 / 1212.0, 37.0 / 577.0, 66.0 / 1212.0),
        (DeviceBezel::IPhoneX, true) => (66.0 / 1212.0, 37.0 / 576.0, 66.0 / 1212.0, 41.0 / 576.0),
        (DeviceBezel::Classic, false) => (34.0 / 783.0, 196.0 / 1581.0, 40.0 / 783.0, 210.0 / 1581.0),
        (DeviceBezel::Classic, true) => (196.0 / 1581.0, 40.0 / 783.0, 210.0 / 1581.0, 34.0 / 783.0),
        (DeviceBezel::IPad, false) => (116.0 / 1144.0, 121.0 / 1480.0, 117.0 / 1144.0, 144.0 / 1480.0),
        (DeviceBezel::IPad, true) => (121.0 / 1480.0, 117.0 / 1144.0, 144.0 / 1480.0, 116.0 / 1144.0),
    }
}

/// Fixed logical 9-slice padding `(left, top, right, bottom)` for the white iPad frame, matching
/// original ApowerMirror `AppleMirrorForm.cs` (`ContentPadThis`) so the iPad border stays sleek
/// and never bloats or distorts across 4:3, 11", Air, or Mini aspect ratios.
pub fn ipad_bezel_padding(landscape: bool) -> (f32, f32, f32, f32) {
    if landscape {
        (56.0, 44.0, 60.0, 44.0)
    } else {
        (44.0, 56.0, 44.0, 60.0)
    }
}

fn ipad_bezel_padding_clamped(phone_rect: Rect, landscape: bool) -> (f32, f32, f32, f32) {
    let (l, t, r, b) = ipad_bezel_padding(landscape);
    let sx = ((phone_rect.width() * 0.36) / (l + r)).min(1.0);
    let sy = ((phone_rect.height() * 0.36) / (t + b)).min(1.0);
    let s = sx.min(sy);
    (l * s, t * s, r * s, b * s)
}

fn compute_bezel_inner_rect(phone_rect: Rect, bezel: DeviceBezel, landscape: bool) -> Rect {
    if bezel == DeviceBezel::IPad {
        let (l, t, r, b) = ipad_bezel_padding_clamped(phone_rect, landscape);
        return Rect::from_min_max(
            Pos2::new(phone_rect.left() + l, phone_rect.top() + t),
            Pos2::new(phone_rect.right() - r, phone_rect.bottom() - b),
        );
    }
    let (l, t, r, b) = bezel_inner_ratios(bezel, landscape);
    let w = phone_rect.width();
    let h = phone_rect.height();
    // For iPhone X (drawn OVER video), extend 2px under the opaque bezel border so zero seam appears.
    // For Classic (transparent cutout), inset 0px so video fits cleanly inside the bezel border.
    let bleed = if bezel == DeviceBezel::IPhoneX { 2.0 } else { 0.0 };
    Rect::from_min_max(
        Pos2::new(phone_rect.left() + w * l - bleed, phone_rect.top() + h * t - bleed),
        Pos2::new(phone_rect.right() - w * r + bleed, phone_rect.bottom() - h * b + bleed),
    )
}

fn fit_aspect_rect(outer: Rect, video_sz: (u32, u32), stretch: bool) -> Rect {
    if stretch || video_sz.0 == 0 || video_sz.1 == 0 {
        return outer;
    }
    let src_ar = (video_sz.0 as f32) / (video_sz.1 as f32);
    let dst_ar = outer.width() / outer.height().max(1.0);
    if ((dst_ar / src_ar) - 1.0).abs() < 0.004 {
        return outer;
    }
    if dst_ar > src_ar {
        let w = outer.height() * src_ar;
        let dx = (outer.width() - w) * 0.5;
        Rect::from_min_max(
            Pos2::new(outer.left() + dx, outer.top()),
            Pos2::new(outer.right() - dx, outer.bottom()),
        )
    } else {
        let h = outer.width() / src_ar;
        let dy = (outer.height() - h) * 0.5;
        Rect::from_min_max(
            Pos2::new(outer.left(), outer.top() + dy),
            Pos2::new(outer.right(), outer.bottom() - dy),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipad_bezel_ratios_and_fixed_padding_match_apowermirror() {
        let (pl, pt, pr, pb) = bezel_inner_ratios(DeviceBezel::IPad, false);
        assert!(pl > 0.08 && pl < 0.14);
        assert!(pt > 0.06 && pt < 0.12);
        assert!(pr > 0.08 && pr < 0.14);
        assert!(pb > 0.08 && pb < 0.14);

        let (ll, lt, lr, lb) = bezel_inner_ratios(DeviceBezel::IPad, true);
        assert!(ll > 0.06 && ll < 0.12);
        assert!(lt > 0.08 && lt < 0.14);
        assert!(lr > 0.08 && lr < 0.14);
        assert!(lb > 0.08 && lb < 0.14);

        // Portrait iPad layout: no floating black top-pill band; white bezel uses fixed padding.
        let mut st_p = AppState::new(AppConfig::default(), "TestGPU".to_string(), true, true);
        st_p.bezel = DeviceBezel::IPad;
        st_p.video_w = 1536;
        st_p.video_h = 2048;
        let (phone_p, video_p, _tb_p) = compute_mirror_layout(
            Rect::from_min_size(Pos2::ZERO, Vec2::new(720.0, 960.0)),
            &st_p,
        );
        assert!(phone_p.top() <= 1.0, "iPad portrait should have zero top-pill gap");
        let (ip_l, ip_t, ip_r, ip_b) = ipad_bezel_padding(false);
        assert!(video_p.left() >= phone_p.left() + ip_l - 1.0);
        assert!(video_p.top() >= phone_p.top() + ip_t - 1.0);
        assert!(video_p.right() <= phone_p.right() - ip_r + 1.0);
        assert!(video_p.bottom() <= phone_p.bottom() - ip_b + 1.0);

        // Landscape iPad layout: video fits inside fixed landscape bezel padding cleanly.
        let mut st_l = AppState::new(AppConfig::default(), "TestGPU".to_string(), true, true);
        st_l.bezel = DeviceBezel::IPad;
        st_l.video_w = 2048;
        st_l.video_h = 1536;
        let (phone_l, video_l, _tb_l) = compute_mirror_layout(
            Rect::from_min_size(Pos2::ZERO, Vec2::new(1120.0, 840.0)),
            &st_l,
        );
        let (il_l, il_t, il_r, il_b) = ipad_bezel_padding(true);
        assert!(video_l.left() >= phone_l.left() + il_l - 1.0);
        assert!(video_l.top() >= phone_l.top() + il_t - 1.0);
        assert!(video_l.right() <= phone_l.right() - il_r + 1.0);
        assert!(video_l.bottom() <= phone_l.bottom() - il_b + 1.0);
    }
}
