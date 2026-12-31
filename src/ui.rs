//! 玻璃拟态 UI：控制条 + 设置面板（同一主窗口）+ 独立置顶透明字幕悬浮窗 + 托盘图标。
use crate::audio::list_render_devices;
use crate::config::*;
use crate::pipeline::{PipelineHandle, UiEvent};
use crate::translator::{fetch_models, test_connection};
use crossbeam_channel::{unbounded, Receiver, Sender};
use eframe::egui;
use egui::{Align, Color32, CornerRadius, FontFamily, FontId, Layout, Pos2, Rect, RichText, Stroke, StrokeKind, Ui, Vec2};
use std::collections::HashMap;
use std::sync::mpsc::{self, Sender as StdSender};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton as TrayMouseButton, MouseButtonState as TrayMouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

const ICON128: &[u8] = include_bytes!("../assets/icon_128.rgba");
const ICON64: &[u8] = include_bytes!("../assets/icon_64.rgba");

const BAR_W: f32 = 860.0;
/// 控制条收起（精简模式）时的窗口宽度：紧凑贴合「● 实时字幕 正在监听系统声音 [展开]」，不留多余空白
const BAR_COLLAPSED_W: f32 = 254.0;
const BAR_H: f32 = 40.0;
const BAR_BG: Color32 = Color32::from_rgb(15, 20, 31);
const OVERLAY_BG: Color32 = Color32::from_rgb(9, 13, 22);
const DIALOG_BG: Color32 = Color32::from_rgb(18, 24, 38); // #121826
const TEXT: Color32 = Color32::from_rgb(220, 229, 242); // #DCE5F2
const HINT: Color32 = Color32::from_rgb(147, 163, 188); // #93A3BC
const FIELD_BG: Color32 = Color32::from_rgb(27, 35, 51); // #1B2333
/// 透明模式使用的 color key 颜色（接近黑色，文字抗锯齿边缘几乎无杂色）
// 透明模式背景色：纯黑 (0,0,0) 作为 color key。纯黑在 egui 着色器抖动量化后仍严格是 0，不会出现 ±1 噪点；文字用 (1,1,1) 近黑，视觉纯黑且与 key 区分
const TRANSPARENT_KEY: (u8, u8, u8) = (0, 0, 0);

fn color(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, a)
}
fn white(a: u8) -> Color32 {
    color(255, 255, 255, a)
}

/// 设置页「字幕颜色」常用色号圆点，点击即可填入对应色号。
fn color_dot(ui: &mut Ui, name: &str, hex: &str, selected: bool) -> bool {
    let rgb = parse_hex_color(hex).unwrap_or((255, 255, 255));
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(20.0, 20.0), egui::Sense::click());
    let c = rect.center();
    ui.painter().circle_filled(c, 7.5, Color32::from_rgb(rgb.0, rgb.1, rgb.2));
    let ring = if selected { Color32::from_rgb(59, 130, 246) } else { white(80) };
    ui.painter().circle_stroke(c, 8.5, Stroke::new(if selected { 1.8 } else { 1.0 }, ring));
    resp.on_hover_text(format!("{} {}", name, hex)).clicked()
}

/// GitHub 版编译特性：本地 Basalt 大模型不随软件启动，由控制条按钮手动启动/停止
fn is_github_edition() -> bool {
    cfg!(feature = "github_edition")
}

/// 给无边框窗口设置 Win32 圆角裁剪区域，避免 OpenGL 窗口在四角露出黑色方块。
/// radius_logical 为逻辑像素圆角半径（<=0 表示取消裁剪，恢复完整矩形，例如设置页/透明模式）。
fn apply_round_region(title: &str, radius_logical: f32, ppp: f32) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::Graphics::Gdi::{CreateRoundRectRgn, SetWindowRgn};
        use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, GetClientRect};
        static CACHE: OnceLock<StdMutex<HashMap<isize, (i32, i32, i32)>>> = OnceLock::new();
        let mut tw: Vec<u16> = title.encode_utf16().collect();
        tw.push(0);
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), tw.as_ptr());
            if hwnd.is_null() {
                return;
            }
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if GetClientRect(hwnd, &mut rc) == 0 {
                return;
            }
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            if w <= 1 || h <= 1 {
                return;
            }
            // CreateRoundRectRgn 的椭圆宽高是直径：直径 = 2 * 圆角半径
            let d_px = if radius_logical > 0.0 { (radius_logical * ppp * 2.0).round() as i32 } else { 0 };
            let key = hwnd as isize;
            let cache = CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
            let mut guard = match cache.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if guard.get(&key) == Some(&(w, h, d_px)) {
                return;
            }
            if d_px <= 2 {
                SetWindowRgn(hwnd, std::ptr::null_mut(), 1);
            } else {
                let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, d_px, d_px);
                if !rgn.is_null() {
                    SetWindowRgn(hwnd, rgn, 1);
                }
            }
            guard.insert(key, (w, h, d_px));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (title, radius_logical, ppp);
    }
}

/// Windows 分层窗口：透明模式下用 ColorKey 把背景抠成真正透明，文字保持黑色；
/// 普通模式下切回完全不透明。
fn set_overlay_layered(enabled: bool) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            FindWindowW, GetWindowLongPtrW, SetLayeredWindowAttributes, SetWindowLongPtrW, GWL_EXSTYLE, LWA_ALPHA,
            LWA_COLORKEY, WS_EX_LAYERED,
        };
        static CACHE: OnceLock<StdMutex<HashMap<isize, bool>>> = OnceLock::new();
        let mut tw: Vec<u16> = "实时字幕".encode_utf16().collect();
        tw.push(0);
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), tw.as_ptr());
            if hwnd.is_null() {
                return;
            }
            let key = hwnd as isize;
            let cache = CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
            let mut guard = match cache.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if guard.get(&key) == Some(&enabled) {
                return;
            }
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if (ex & WS_EX_LAYERED as isize) == 0 {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED as isize);
            }
            if enabled {
                let (r, g, b) = TRANSPARENT_KEY;
                let colorref = (r as u32) | ((g as u32) << 8) | ((b as u32) << 16);
                SetLayeredWindowAttributes(hwnd, colorref, 0, LWA_COLORKEY);
            } else {
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            }
            guard.insert(key, enabled);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
    }
}

#[derive(Clone, Copy)]
struct OverlayResize {
    start_mx: i32,
    start_my: i32,
    start_x: f32,
    start_y: f32,
    start_w: f32,
    start_h: f32,
    left: bool,
    right: bool,
    top: bool,
    bottom: bool,
}

fn cursor_phys() -> (i32, i32) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut p = POINT { x: 0, y: 0 };
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        (p.x, p.y)
    }
    #[cfg(not(windows))]
    {
        (0, 0)
    }
}

fn left_button_down_phys() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
        unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn resize_cursor(l: bool, r: bool, t: bool, b: bool) -> egui::CursorIcon {
    if (l && t) || (r && b) {
        egui::CursorIcon::ResizeNwSe
    } else if (r && t) || (l && b) {
        egui::CursorIcon::ResizeNeSw
    } else if l || r {
        egui::CursorIcon::ResizeHorizontal
    } else {
        egui::CursorIcon::ResizeVertical
    }
}

pub fn setup_fonts_and_style(ctx: &egui::Context) {
    // 加载 Windows 自带微软雅黑，保证中文显示清晰
    let mut fonts = egui::FontDefinitions::default();
    for (name, path) in [("msyh", r"C:\Windows\Fonts\msyh.ttc"), ("msyhbd", r"C:\Windows\Fonts\msyhbd.ttc")] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(name.to_owned(), egui::FontData::from_owned(bytes).into());
            if name == "msyh" {
                fonts.families.entry(FontFamily::Proportional).or_default().insert(0, name.to_owned());
                fonts.families.entry(FontFamily::Monospace).or_default().push(name.to_owned());
            }
        }
    }
    ctx.set_fonts(fonts);

    // 旧版界面配色（深蓝灰 #121826 / #1B2333 / #2563EB），不再使用夸张的霓虹光斑
    ctx.set_theme(egui::Theme::Dark);
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::dark();
    let v = &mut style.visuals;
    v.override_text_color = Some(TEXT);
    v.panel_fill = DIALOG_BG;
    v.window_fill = FIELD_BG;
    v.window_stroke = Stroke::new(1.0, color(255, 255, 255, 48));
    v.extreme_bg_color = FIELD_BG;
    v.faint_bg_color = color(255, 255, 255, 6);
    v.widgets.noninteractive.bg_fill = color(255, 255, 255, 8);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.inactive.bg_fill = FIELD_BG;
    v.widgets.inactive.weak_bg_fill = color(35, 45, 64, 255); // #232D40
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, color(255, 255, 255, 34));
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.hovered.bg_fill = color(46, 59, 84, 255); // #2E3B54
    v.widgets.hovered.weak_bg_fill = color(46, 59, 84, 255);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, color(96, 165, 250, 170));
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.active.bg_fill = color(58, 74, 104, 255);
    v.widgets.active.weak_bg_fill = color(58, 74, 104, 255);
    v.widgets.active.bg_stroke = Stroke::new(1.0, color(96, 165, 250, 255));
    v.widgets.active.fg_stroke = Stroke::new(1.0, TEXT);
    v.selection.bg_fill = color(37, 99, 235, 255); // #2563EB
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(8);
    v.widgets.inactive.corner_radius = CornerRadius::same(7);
    v.widgets.hovered.corner_radius = CornerRadius::same(7);
    v.widgets.active.corner_radius = CornerRadius::same(7);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(7);
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    // 深色滚动条
    style.spacing.scroll.bar_width = 8.0;
    style.spacing.scroll.bar_inner_margin = 2.0;
    style.spacing.scroll.bar_outer_margin = 2.0;
    style.spacing.slider_width = 240.0;
    // 同时写入深色/浅色两套主题，避免系统切换浅色主题后控件（下拉框、复选框、滑块）变成白底
    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style_of(egui::Theme::Light, style.clone());
    ctx.set_style(style);
    ctx.set_theme(egui::Theme::Dark);
}

/// 控制条专用的无边框扁平小按钮（复刻旧版控制条：半透明圆角底、悬停变亮、退出悬停变红）
fn flat_button(ui: &mut Ui, label: &str, hover_red: bool) -> bool {
    flat_button_enabled(ui, label, true, hover_red)
}

/// 可禁用版的扁平小按钮（禁用时灰显、不响应点击）
fn flat_button_enabled(ui: &mut Ui, label: &str, enabled: bool, hover_red: bool) -> bool {
    let font = FontId::new(12.0, FontFamily::Proportional);
    let text_col = if enabled { Color32::from_rgb(234, 241, 251) } else { white(95) };
    let galley = ui.fonts(|f| f.layout_no_wrap(label.to_string(), font, text_col));
    let size = Vec2::new(galley.size().x + 22.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { egui::Sense::click() } else { egui::Sense::hover() });
    if ui.is_rect_visible(rect) {
        let fill = if !enabled {
            white(10)
        } else if resp.is_pointer_button_down_on() {
            if hover_red { color(190, 52, 52, 230) } else { white(70) }
        } else if resp.hovered() {
            if hover_red { color(225, 68, 68, 210) } else { white(46) }
        } else {
            white(22)
        };
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, text_col);
    }
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    enabled && resp.clicked()
}

/// 控制条开关按钮（透明模式）：开启时蓝色高亮
fn flat_toggle_button(ui: &mut Ui, label: &str, active: bool) -> bool {
    let font = FontId::new(12.0, FontFamily::Proportional);
    let text_col = Color32::from_rgb(234, 241, 251);
    let galley = ui.fonts(|f| f.layout_no_wrap(label.to_string(), font, text_col));
    let size = Vec2::new(galley.size().x + 22.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if resp.is_pointer_button_down_on() {
            if active { color(29, 78, 216, 240) } else { white(70) }
        } else if resp.hovered() {
            if active { color(59, 130, 246, 235) } else { white(46) }
        } else if active {
            color(37, 99, 235, 225)
        } else {
            white(22)
        };
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, text_col);
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// 设置页按钮：普通按钮 #232D40，主按钮 #2563EB
fn btn(label: &str, primary: bool) -> egui::Button<'static> {
    let text = RichText::new(label.to_string()).size(13.0).strong().color(Color32::from_rgb(234, 241, 251));
    let b = egui::Button::new(text).corner_radius(CornerRadius::same(8)).min_size(Vec2::new(0.0, 30.0));
    if primary {
        b.fill(Color32::from_rgb(37, 99, 235)).stroke(Stroke::new(1.0, Color32::from_rgb(59, 130, 246)))
    } else {
        b.fill(Color32::from_rgb(35, 45, 64)).stroke(Stroke::new(1.0, color(255, 255, 255, 34)))
    }
}

fn small_btn(label: &str) -> egui::Button<'static> {
    btn(label, false)
}

// =================================================================================== 设置状态
struct OpResult {
    kind: String,
    ok: bool,
    msg: String,
    models: Vec<String>,
}
struct SettingsState {
    draft: AppConfig,
    basalt_packs: Vec<(String, String)>,
    devices: Vec<(i32, String)>,
    show_key: bool,
    cloud_models: Vec<String>,
    local_models: Vec<String>,
    cloud_status: (u8, String), // 0 hint, 1 ok, 2 error
    local_status: (u8, String),
    pending: usize,
    error: String,
    loaded_source: String,
    loaded_target: String,
    loaded_backend: String,
    loaded_cloud_preset: String,
    loaded_local_preset: String,
    loaded_basalt: String,
}

impl SettingsState {
    fn new(cfg: &AppConfig) -> Self {
        let devices = list_render_devices();
        let packs = basalt_models(&cfg.basalt_dir, &cfg.basalt_model);
        Self {
            draft: cfg.clone(),
            basalt_packs: packs,
            devices,
            show_key: false,
            cloud_models: vec![cfg.cloud_model.clone()],
            local_models: vec![cfg.local_model.clone()],
            cloud_status: (0, "填好 API Key 后可点“测试连接”确认是否可用。".into()),
            local_status: (0, "先在本地启动 Ollama / LM Studio / vLLM，再点“获取模型列表”或“测试连接”。".into()),
            pending: 0,
            error: String::new(),
            loaded_source: cfg.source_language.clone(),
            loaded_target: cfg.target_language.clone(),
            loaded_backend: cfg.translation_backend.clone(),
            loaded_cloud_preset: cfg.cloud_preset.clone(),
            loaded_local_preset: cfg.local_preset.clone(),
            loaded_basalt: cfg.basalt_model.clone(),
        }
    }
}

// =================================================================================== App
pub struct TranslatorApp {
    cfg: AppConfig,
    ui_rx: Receiver<UiEvent>,
    pipeline: Option<PipelineHandle>,
    state: String,
    status: String,
    progress: f32,
    engine_info: String,
    paused: bool,
    error_detail: String,
    last_progress_text: String,
    notice_title: Option<String>,
    notice_detail: String,
    subtitles_visible: bool,
    // 字幕
    cur_id: i64,
    src_text: String,
    dst_text: String,
    hide_deadline: Option<Instant>,
    // 设置
    show_settings: bool,
    last_show_settings: bool,
    last_bar_collapsed: bool,
    settings: SettingsState,
    op_tx: StdSender<OpResult>,
    op_rx: mpsc::Receiver<OpResult>,
    // 托盘
    _tray: Option<TrayIcon>,
    _tray_menu: Option<Menu>,
    _tray_items: Vec<MenuItem>,
    tray_hint_shown: bool,
    quitting: bool,
    tray_quit_pending: bool,
    suppress_bar_save_frames: u8,
    bar_user_moving: bool,
    overlay_user_moving: bool,
    overlay_resizing: Option<OverlayResize>,
    // 翻译引擎状态（stopped / starting / running / stopping / error）与控制条收进托盘
    engine_state: String,
    engine_detail: String,
    bar_hidden: bool,
    restore_visible: bool,
}

impl TranslatorApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts_and_style(&cc.egui_ctx);
        // 创建上下文后立刻关闭 OpenGL 抖动，保证透明模式的 color key 清屏色在首帧就是精确的 (2,1,3)
        if let Some(gl) = &cc.gl {
            unsafe {
                use eframe::glow::HasContext as _;
                gl.disable(eframe::glow::DITHER);
            }
        }
        let cfg = AppConfig::load();
        let (_tx, rx) = unbounded();
        let (op_tx, op_rx) = mpsc::channel();
        let settings = SettingsState::new(&cfg);
        let mut app = Self {
            cfg: cfg.clone(),
            ui_rx: rx,
            pipeline: None,
            state: "idle".into(),
            status: "正在启动…".into(),
            progress: 0.0,
            engine_info: String::new(),
            paused: false,
            error_detail: String::new(),
            last_progress_text: String::new(),
            notice_title: None,
            notice_detail: String::new(),
            subtitles_visible: true,
            cur_id: -1,
            src_text: String::new(),
            dst_text: String::new(),
            hide_deadline: None,
            show_settings: false,
            last_show_settings: false,
            last_bar_collapsed: cfg.bar_collapsed,
            settings,
            op_tx,
            op_rx,
            _tray: None,
            _tray_menu: None,
            _tray_items: Vec::new(),
            tray_hint_shown: false,
            quitting: false,
            tray_quit_pending: false,
            suppress_bar_save_frames: 0,
            bar_user_moving: false,
            overlay_user_moving: false,
            overlay_resizing: None,
            engine_state: "stopped".into(),
            engine_detail: String::new(),
            bar_hidden: false,
            restore_visible: false,
        };
        app.setup_tray();
        if app.needs_setup() {
            app.open_settings();
        } else {
            app.start_pipeline(false);
        }
        app
    }

    fn setup_tray(&mut self) {
        let icon = match Icon::from_rgba(ICON64.to_vec(), 64, 64) {
            Ok(i) => i,
            Err(_) => return,
        };
        let menu = Menu::new();
        let show = MenuItem::with_id("show", "显示控制条与字幕", true, None);
        let pause = MenuItem::with_id("pause", "暂停 / 继续", true, None);
        let settings = MenuItem::with_id("settings", "设置…", true, None);
        let quit = MenuItem::with_id("quit", "退出（关闭本地模型/翻译连接）", true, None);
        let sep = PredefinedMenuItem::separator();
        if menu.append_items(&[&show, &pause, &settings, &sep, &quit]).is_err() {
            return;
        }
        let tray = TrayIconBuilder::new()
            .with_tooltip("EarLingo 实时字幕翻译（左键收起/放出控制条，右键菜单）")
            .with_icon(icon)
            .with_menu(Box::new(menu.clone()))
            .with_menu_on_left_click(false)
            .build();
        if let Ok(t) = tray {
            self._tray = Some(t);
            self._tray_menu = Some(menu);
            self._tray_items = vec![show, pause, settings, quit];
        }
    }

    fn needs_setup(&self) -> bool {
        match self.cfg.translation_backend.as_str() {
            "cloud" => {
                let (key, _) = resolve_cloud_api_key(&self.cfg);
                self.cfg.cloud_base_url.trim().is_empty() || self.cfg.cloud_model.trim().is_empty() || key.is_empty()
            }
            "local_api" => self.cfg.local_base_url.trim().is_empty() || self.cfg.local_model.trim().is_empty(),
            _ => false,
        }
    }

    fn open_settings(&mut self) {
        self.settings = SettingsState::new(&self.cfg);
        self.show_settings = true;
    }

    fn start_pipeline(&mut self, preserve_pause: bool) {
        self.error_detail.clear();
        self.last_progress_text.clear();
        self.engine_info.clear();
        self.notice_title = None;
        self.notice_detail.clear();
        self.state = "preparing".into();
        self.status = "正在检查模型与翻译服务…".into();
        self.progress = 0.0;
        self.paused = preserve_pause;
        self.cur_id = -1;
        self.src_text.clear();
        self.dst_text.clear();
        self.hide_deadline = None;
        let lazy = self.lazy_basalt();
        if lazy {
            self.engine_state = "not_started".into();
            self.engine_detail = "点击控制条「启动引擎」加载本地翻译大模型（约 5~35 秒，首次加载较慢）。".into();
        } else {
            self.engine_state = "starting".into();
            self.engine_detail = "正在加载翻译引擎…".into();
        }
        let (tx, rx) = unbounded::<UiEvent>();
        self.ui_rx = rx;
        self.pipeline = Some(PipelineHandle::start(self.cfg.clone(), tx, lazy));
        if preserve_pause {
            if let Some(p) = self.pipeline.as_mut() {
                p.set_paused(true);
            }
            self.state = "paused".into();
            self.status = "已暂停（点击“继续”恢复监听）".into();
        }
    }

    fn lazy_basalt(&self) -> bool {
        is_github_edition()
            && (self.cfg.translation_backend == "basalt"
                || (self.cfg.translation_backend == "local_api"
                    && self.cfg.local_auto_start
                    && !self.cfg.local_server_exe.trim().is_empty()
                    && !self.cfg.local_model_path.trim().is_empty()))
    }

    fn engine_notice(&self) -> Option<(String, String)> {
        match self.engine_state.as_str() {
            "starting" => Some((
                "正在启动翻译引擎".into(),
                if self.engine_detail.is_empty() { "正在加载本地翻译大模型（约 5~35 秒，首次加载较慢）…".into() } else { self.engine_detail.clone() },
            )),
            "stopping" => Some(("正在停止翻译引擎".into(), "正在关闭本地模型并释放显存/内存…".into())),
            "not_started" => Some((
                "翻译引擎未启动".into(),
                if self.engine_detail.is_empty() { "点击控制条「启动引擎」加载本地翻译大模型。".into() } else { self.engine_detail.clone() },
            )),
            "stopped" => Some((
                "翻译引擎已停止".into(),
                if self.engine_detail.is_empty() { "点击控制条「启动引擎」可重新加载本地大模型。".into() } else { self.engine_detail.clone() },
            )),
            "error" => Some(("翻译引擎启动失败".into(), self.engine_detail.clone())),
            _ => None,
        }
    }

    /// 主流程正在监听时才显示引擎相关提示（启动/停止/未启动/失败）；监听中且引擎正常时清除提示
    fn refresh_engine_notice(&mut self) {
        if self.state != "running" {
            return;
        }
        match self.engine_notice() {
            Some((title, detail)) => {
                self.notice_title = Some(title);
                self.notice_detail = detail;
            }
            None => {
                self.notice_title = None;
                self.notice_detail.clear();
            }
        }
    }

    fn start_engine(&mut self) {
        if self.pipeline.is_none() || !matches!(self.state.as_str(), "running" | "paused") {
            return;
        }
        if matches!(self.engine_state.as_str(), "running" | "starting" | "stopping") {
            return;
        }
        if let Some(p) = self.pipeline.as_ref() {
            p.start_engine();
        }
        self.engine_state = "starting".into();
        self.engine_detail = "正在加载本地翻译大模型（约 5~35 秒，首次加载较慢）…".into();
        log_line("用户点击「启动引擎」");
        self.refresh_engine_notice();
    }

    fn stop_engine(&mut self) {
        if self.pipeline.is_none() || self.engine_state != "running" {
            return;
        }
        if let Some(p) = self.pipeline.as_ref() {
            p.stop_engine();
        }
        self.engine_state = "stopping".into();
        self.engine_detail = "正在关闭并释放显存/内存…".into();
        log_line("用户点击「停止引擎」");
        self.refresh_engine_notice();
    }

    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        if self.bar_hidden {
            return;
        }
        self.bar_hidden = true;
        // 不能真正隐藏主窗口（全部窗口隐藏后 eframe 不再刷新，托盘事件收不到），
        // 因此把控制条窗口移到屏幕外，保持可见以维持事件循环；任务栏按钮已在窗口创建时关闭。
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(Pos2::new(-12000.0, -12000.0)));
        log_line("控制条已收进托盘（左键点击托盘图标可放出/收起）");
    }

    fn show_bar_from_tray(&mut self) {
        self.bar_hidden = false;
        self.restore_visible = true;
    }

    /// 原地收起控制条：只保留「● 实时字幕 正在监听系统声音」和「展开」按钮，不隐藏窗口
    fn collapse_bar(&mut self, ctx: &egui::Context) {
        if self.cfg.bar_collapsed {
            return;
        }
        if let Some(r) = ctx.input(|i| i.viewport().outer_rect) {
            let (x, y) = (r.left().round() as i32, r.top().round() as i32);
            if x >= 0 && y >= 0 && x < 10000 && y < 10000 {
                self.cfg.bar_x = x;
                self.cfg.bar_y = y;
            }
        }
        self.cfg.bar_collapsed = true;
        self.cfg.save();
        self.suppress_bar_save_frames = 40;
        log_line("控制条已收起（仅保留监听状态与「展开」按钮）");
    }

    /// 从收起模式展开回完整控制条
    fn expand_bar(&mut self, ctx: &egui::Context) {
        if !self.cfg.bar_collapsed {
            return;
        }
        if let Some(r) = ctx.input(|i| i.viewport().outer_rect) {
            let (x, y) = (r.left().round() as i32, r.top().round() as i32);
            if x >= 0 && y >= 0 && x < 10000 && y < 10000 {
                self.cfg.bar_x = x;
                self.cfg.bar_y = y;
            }
        }
        self.cfg.bar_collapsed = false;
        self.cfg.save();
        self.suppress_bar_save_frames = 40;
        log_line("控制条已展开");
    }

    fn restart_pipeline(&mut self, preserve_pause: bool) {
        if let Some(mut old) = self.pipeline.take() {
            old.shutdown();
        }
        self.start_pipeline(preserve_pause);
    }

    fn begin_quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        log_line("收到退出请求：停止捕获并关闭本地模型/翻译连接");
        self.status = "正在关闭本地模型与连接…".into();
        self.state = "preparing".into();
        if let Some(mut p) = self.pipeline.take() {
            p.shutdown();
        }
        self._tray = None;
        log_line("本地模型/翻译连接已关闭，程序退出");
    }

    fn toggle_pause(&mut self) {
        if self.state == "error" {
            self.restart_pipeline(false);
            return;
        }
        if self.state != "running" && self.state != "paused" {
            return;
        }
        self.paused = !self.paused;
        if let Some(p) = self.pipeline.as_mut() {
            p.set_paused(self.paused);
        }
        if self.paused {
            self.state = "paused".into();
            self.status = "已暂停（点击“继续”恢复监听）".into();
            self.notice_title = None;
        } else {
            self.state = "running".into();
            self.status = "正在监听系统声音".into();
            self.refresh_engine_notice();
        }
    }

    fn handle_event(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::State(state, msg) => {
                self.state = state.clone();
                self.status = msg.clone();
                match state.as_str() {
                    "preparing" | "loading" | "downloading" => {
                        self.notice_title = Some(match state.as_str() {
                            "preparing" => "正在检查本地模型",
                            "downloading" => "正在自动部署语音识别模型",
                            _ => "正在加载模型 / 连接翻译服务",
                        }.into());
                        self.notice_detail = if self.last_progress_text.is_empty() { msg } else { self.last_progress_text.clone() };
                    }
                    "running" => {
                        self.paused = false;
                        match self.engine_notice() {
                            Some((title, detail)) => {
                                self.notice_title = Some(title);
                                self.notice_detail = detail;
                            }
                            None => {
                                self.notice_title = None;
                                self.notice_detail.clear();
                            }
                        }
                    }
                    "paused" => {
                        self.paused = true;
                        self.notice_title = None;
                    }
                    "error" => {
                        self.paused = false;
                        self.notice_title = Some("启动遇到问题".into());
                        self.notice_detail = if self.error_detail.is_empty() { msg } else { self.error_detail.clone() };
                    }
                    _ => {}
                }
            }
            UiEvent::Progress(frac, text) => {
                self.progress = frac;
                self.status = text.clone();
                self.last_progress_text = text.clone();
                if matches!(self.state.as_str(), "preparing" | "loading" | "downloading") && self.notice_title.is_some() {
                    self.notice_detail = text;
                }
            }
            UiEvent::EngineInfo(info) => {
                self.engine_info = info;
            }
            UiEvent::Engine { state, detail } => {
                self.engine_state = state;
                self.engine_detail = detail;
                self.refresh_engine_notice();
            }
            UiEvent::Error(detail) => {
                self.error_detail = detail.clone();
                self.notice_title = Some("启动遇到问题".into());
                self.notice_detail = detail;
            }
            UiEvent::Source { id, text, lang: _ } => {
                if id >= self.cur_id {
                    self.cur_id = id;
                    self.src_text = text;
                    self.dst_text = "翻译中…".into();
                    self.hide_deadline = None;
                }
            }
            UiEvent::Translation { id, source, translation, lang: _, is_final } => {
                if is_final {
                    if id == self.cur_id || self.cur_id < 0 {
                        self.cur_id = id;
                        self.src_text = source;
                        self.dst_text = if translation.is_empty() { "（翻译失败，请查看日志）".into() } else { translation };
                        self.hide_deadline = if self.cfg.hide_delay > 0 {
                            Some(Instant::now() + Duration::from_secs(self.cfg.hide_delay as u64))
                        } else {
                            None
                        };
                    }
                } else if id >= self.cur_id && !translation.is_empty() {
                    self.cur_id = id;
                    self.src_text = source;
                    self.dst_text = translation;
                    self.hide_deadline = None;
                }
            }
        }
    }

    fn poll_ops(&mut self) {
        while let Ok(r) = self.op_rx.try_recv() {
            self.settings.pending = self.settings.pending.saturating_sub(1);
            match r.kind.as_str() {
                "cloud_test" => self.settings.cloud_status = (if r.ok { 1 } else { 2 }, r.msg),
                "local_test" => self.settings.local_status = (if r.ok { 1 } else { 2 }, r.msg),
                "cloud_fetch" => {
                    if r.ok {
                        if r.models.is_empty() {
                            self.settings.cloud_status = (2, "服务返回了空的模型列表，请手动填写模型名。".into());
                        } else {
                            self.settings.cloud_models = r.models.clone();
                            self.settings.cloud_status = (1, format!("已获取 {} 个模型，可在模型下拉框中选择。", r.models.len()));
                        }
                    } else {
                        self.settings.cloud_status = (2, r.msg);
                    }
                }
                "local_fetch" => {
                    if r.ok {
                        if r.models.is_empty() {
                            self.settings.local_status = (2, "服务返回了空的模型列表，请确认已加载模型。".into());
                        } else {
                            self.settings.local_models = r.models.clone();
                            self.settings.local_status = (1, format!("已获取 {} 个模型，可在模型下拉框中选择。", r.models.len()));
                        }
                    } else {
                        self.settings.local_status = (2, r.msg);
                    }
                }
                _ => {}
            }
        }
    }

    fn poll_tray(&mut self, ctx: &egui::Context) -> bool {
        let mut want_quit = false;
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            match ev.id.0.as_str() {
                "quit" => want_quit = true,
                "pause" => self.toggle_pause(),
                "settings" => {
                    self.show_bar_from_tray();
                    self.open_settings();
                }
                "show" => {
                    self.subtitles_visible = true;
                    if self.cfg.bar_collapsed {
                        self.cfg.bar_collapsed = false;
                        self.cfg.save();
                    }
                    self.show_bar_from_tray();
                }
                _ => {}
            }
        }
        // 托盘图标：左键单击 = 收起为精简控制条 / 展开完整控制条（右键才弹出菜单）
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: TrayMouseButton::Left,
                button_state: TrayMouseButtonState::Up,
                ..
            } = ev
            {
                if self.bar_hidden {
                    self.show_bar_from_tray();
                } else if self.cfg.bar_collapsed {
                    self.expand_bar(ctx);
                } else {
                    self.collapse_bar(ctx);
                }
            }
        }
        want_quit
    }
    fn open_settings_if_none(&mut self) {}

    // ------------------------------------------------------------------ 设置界面（复刻旧版 #121826 深色对话框）
    fn settings_panel(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let full = ui.max_rect();
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(full, CornerRadius::ZERO, DIALOG_BG);
        let err_h = if self.settings.error.is_empty() { 0.0 } else { 24.0 };
        let header_h = 46.0;
        let footer_h = 52.0 + err_h;
        let header_rect = Rect::from_min_max(full.min, Pos2::new(full.right(), full.top() + header_h));
        let footer_rect = Rect::from_min_max(Pos2::new(full.left(), full.bottom() - footer_h), full.max);
        let mut do_close = false;
        let mut do_save = false;
        let mut do_reset = false;

        // 标题栏（可拖动）
        let h_inner = header_rect.shrink2(Vec2::new(20.0, 10.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(h_inner).layout(Layout::left_to_right(Align::Center)), |ui| {
            let title = ui.add(egui::Label::new(RichText::new("EarLingo · 设置").size(18.0).strong().color(Color32::from_rgb(230, 237, 247))).sense(egui::Sense::click_and_drag()));
            if title.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if flat_button(ui, "×", false) {
                    do_close = true;
                }
            });
        });

        // 底部固定操作栏（顶部一条分隔线）
        let f_inner = Rect::from_min_max(Pos2::new(footer_rect.left() + 20.0, footer_rect.top() + 8.0), Pos2::new(footer_rect.right() - 16.0, footer_rect.bottom() - 8.0));
        ui.painter().line_segment([Pos2::new(footer_rect.left(), footer_rect.top()), Pos2::new(footer_rect.right(), footer_rect.top())], Stroke::new(1.0, white(22)));
        ui.scope_builder(egui::UiBuilder::new().max_rect(f_inner).layout(Layout::top_down(Align::LEFT)), |ui| {
            if !self.settings.error.is_empty() {
                ui.label(RichText::new(format!("⚠ {}", self.settings.error)).size(12.5).color(Color32::from_rgb(248, 113, 113)));
            }
            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                ui.horizontal(|ui| {
                    if ui.add(btn("恢复默认设置", false)).clicked() {
                        do_reset = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(btn("保存并应用", true)).clicked() {
                            do_save = true;
                        }
                        if ui.add(btn("取消", false)).clicked() {
                            do_close = true;
                        }
                    });
                });
            });
        });

        // 中间可滚动设置内容（显式限定宽度，长提示自动换行）
        let body_rect = Rect::from_min_max(Pos2::new(full.left() + 20.0, header_rect.bottom() + 6.0), Pos2::new(full.right() - 8.0, footer_rect.top() - 6.0));
        let content_w = (body_rect.width() - 14.0).max(300.0);
        ui.scope_builder(egui::UiBuilder::new().max_rect(body_rect).layout(Layout::top_down(Align::LEFT)), |ui| {
            ui.set_max_width(body_rect.width());
            egui::ScrollArea::vertical().max_width(body_rect.width()).auto_shrink([false, false]).show(ui, |ui| {
                ui.set_min_width(content_w);
                ui.set_max_width(content_w);
                self.settings_content(ui);
                ui.add_space(12.0);
            });
        });

        if do_reset {
            let mut d = AppConfig::default();
            d.model_dir = self.settings.draft.model_dir.clone();
            d.basalt_dir = self.settings.draft.basalt_dir.clone();
            d.cloud_api_key = self.settings.draft.cloud_api_key.clone();
            d.overlay_x = -1;
            d.overlay_y = -1;
            self.settings.draft = d;
            self.settings.loaded_source.clear();
            self.settings.loaded_target.clear();
            self.settings.loaded_backend.clear();
            self.settings.loaded_cloud_preset.clear();
            self.settings.loaded_local_preset.clear();
            self.settings.loaded_basalt.clear();
            self.settings.error.clear();
        }
        if do_save {
            self.save_settings(frame);
        } else if do_close {
            self.close_settings(frame);
        }
    }

    fn close_settings(&mut self, _frame: &mut eframe::Frame) {
        self.show_settings = false;
        if self.pipeline.is_none() && self.state != "error" {
            self.start_pipeline(false);
        }
    }

    fn save_settings(&mut self, _frame: &mut eframe::Frame) {
        self.settings.error.clear();
        let d = &self.settings.draft;
        let color_trim = d.subtitle_color.trim();
        if !color_trim.is_empty() && parse_hex_color(color_trim).is_none() {
            self.settings.error = "字幕颜色色号格式不对，请填写 #RRGGBB（如 #FFD84D）或 #RGB；留空表示使用默认颜色。".into();
            return;
        }
        let mut cfg = d.clone().sanitize();
        match cfg.translation_backend.as_str() {
            "cloud" => {
                if cfg.cloud_base_url.is_empty() || cfg.cloud_model.is_empty() {
                    self.settings.error = "请填写云端 API 地址和模型名。".into();
                    return;
                }
                let (key, _) = resolve_cloud_api_key(&cfg);
                if key.is_empty() {
                    let env = cloud_preset(&cfg.cloud_preset).env;
                    self.settings.error = format!("请填写 API Key，或先设置环境变量 {} / RT_API_KEY / OPENAI_API_KEY。", env);
                    return;
                }
            }
            "local_api" => {
                if cfg.local_base_url.is_empty() || cfg.local_model.is_empty() {
                    self.settings.error = "请填写本地服务地址和模型名（可点击“获取模型列表”选择）。".into();
                    return;
                }
            }
            _ => {
                if cfg.basalt_model.is_empty() {
                    self.settings.error = "请选择 Basalt 模型。".into();
                    return;
                }
            }
        }
        let old = self.cfg.clone();
        let restart_keys = [
            "target_language", "translation_backend", "device_mode", "audio_device_index", "vad_aggressiveness",
            "basalt_model", "basalt_dir", "basalt_port", "cloud_preset", "cloud_base_url", "cloud_api_key",
            "cloud_model", "local_preset", "local_base_url", "local_model",
        ];
        let need_restart = restart_keys.iter().any(|k| {
            let get = |c: &AppConfig| match *k {
                "target_language" => c.target_language.clone(),
                "translation_backend" => c.translation_backend.clone(),
                "device_mode" => c.device_mode.clone(),
                "audio_device_index" => c.audio_device_index.to_string(),
                "vad_aggressiveness" => c.vad_aggressiveness.to_string(),
                "basalt_model" => c.basalt_model.clone(),
                "basalt_dir" => c.basalt_dir.clone(),
                "basalt_port" => c.basalt_port.to_string(),
                "cloud_preset" => c.cloud_preset.clone(),
                "cloud_base_url" => c.cloud_base_url.clone(),
                "cloud_api_key" => c.cloud_api_key.clone(),
                "cloud_model" => c.cloud_model.clone(),
                "local_preset" => c.local_preset.clone(),
                "local_base_url" => c.local_base_url.clone(),
                "local_model" => c.local_model.clone(),
                _ => String::new(),
            };
            get(&old) != get(&cfg)
        });
        // 保留窗口位置
        cfg.overlay_x = old.overlay_x;
        cfg.overlay_y = old.overlay_y;
        cfg.bar_x = old.bar_x;
        cfg.bar_y = old.bar_y;
        self.cfg = cfg.clone();
        self.cfg.save();
        if let Some(p) = self.pipeline.as_ref() {
            p.set_source_language(&cfg.source_language);
        }
        if need_restart {
            self.show_settings = false;
            let pause_flag = self.paused;
            self.restart_pipeline(pause_flag);
        } else {
            self.show_settings = false;
        }
    }

    /// 旧版 QGroupBox 风格：圆角 10、白色 28 透明边框、标题压在左上边框上
    fn section(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
        // 直接用窗口逻辑宽度算出稳定的内容宽度，避免 ScrollArea 内 available_width 被内容反向撑大
        let page_w = ui.ctx().input(|i| i.viewport().inner_rect.map(|r| r.width()).unwrap_or(800.0));
        let outer_w = (page_w - 42.0).clamp(300.0, 1000.0);
        let inner_w = (outer_w - 24.0).max(200.0);
        let frame = egui::Frame::new()
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0, white(28)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin { left: 12, right: 12, top: 16, bottom: 10 })
            .outer_margin(egui::Margin { top: 12, bottom: 6, left: 0, right: 0 });
        let resp = frame.show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            add(ui);
        });
        let r = resp.response.rect;
        let w = title.chars().count() as f32 * 13.0 + 16.0;
        let tr = Rect::from_min_size(Pos2::new(r.left() + 12.0, r.top() - 7.0), Vec2::new(w, 14.0));
        let p = ui.painter();
        p.rect_filled(tr, CornerRadius::ZERO, DIALOG_BG);
        p.text(Pos2::new(tr.left() + 7.0, tr.center().y), egui::Align2::LEFT_CENTER, title, FontId::new(13.0, FontFamily::Proportional), Color32::from_rgb(191, 211, 242));
    }

    fn hint(ui: &mut Ui, text: &str) {
        // 用字体布局强制在设置页内容宽度内折行（不依赖父布局的 available_width），长提示不会把窗口撑爆
        let page_w = ui.ctx().input(|i| i.viewport().inner_rect.map(|r| r.width()).unwrap_or(800.0));
        let wrap_w = (page_w - 42.0 - 24.0).clamp(200.0, 980.0);
        let galley = ui.fonts(|f| f.layout(text.to_owned(), FontId::new(12.0, FontFamily::Proportional), HINT, wrap_w));
        ui.add(egui::Label::new(galley));
    }

    /// 表单右侧对齐标签（近似旧版 QFormLayout 的 96px 标签列）
    fn form_label(ui: &mut Ui, text: &str) {
        ui.allocate_ui_with_layout(Vec2::new(96.0, 22.0), Layout::right_to_left(Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(13.0).color(TEXT)).wrap());
        });
    }

    fn settings_content(&mut self, ui: &mut Ui) {
        let st = &mut self.settings;
        ui.add_space(4.0);
        // ---------------- 语音识别与译文语言
        Self::section(ui, "语音识别与译文语言", |ui| {
            egui::Grid::new("g_lang").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                Self::form_label(ui, "音源语言");
                let cur = SOURCE_LANGUAGES.iter().find(|(k, _)| *k == st.draft.source_language).map(|(_, v)| *v).unwrap_or("自动检测");
                egui::ComboBox::from_id_salt("src_lang").selected_text(cur).truncate().width(460.0).show_ui(ui, |ui| {
                    for (k, v) in SOURCE_LANGUAGES {
                        ui.selectable_value(&mut st.draft.source_language, k.to_string(), *v);
                    }
                });
                ui.end_row();
                Self::form_label(ui, "译文语言");
                let cur = TARGET_LANGUAGES.iter().find(|(k, _)| *k == st.draft.target_language).map(|(_, v)| *v).unwrap_or("跟随系统设置");
                egui::ComboBox::from_id_salt("dst_lang").selected_text(cur).truncate().width(460.0).show_ui(ui, |ui| {
                    for (k, v) in TARGET_LANGUAGES {
                        ui.selectable_value(&mut st.draft.target_language, k.to_string(), *v);
                    }
                    if st.draft.target_language == "system" {
                        ui.label(format!("当前系统语言：{} → 自动翻译成【{}】", system_locale_name(), target_language_prompt_name("system")));
                    } else {
                        ui.label(format!("将把识别出的文字翻译成【{}】", target_language_prompt_name(&st.draft.target_language)));
                    }
                });
                ui.end_row();
                Self::form_label(ui, "语音识别设备");
                let cur = DEVICE_MODES.iter().find(|(k, _)| *k == st.draft.device_mode).map(|(_, v)| *v).unwrap_or("自动");
                egui::ComboBox::from_id_salt("dev_mode").selected_text(cur).truncate().width(460.0).show_ui(ui, |ui| {
                    for (k, v) in DEVICE_MODES {
                        ui.selectable_value(&mut st.draft.device_mode, k.to_string(), *v);
                    }
                });
                ui.end_row();
                Self::form_label(ui, "监听声音来源");
                let cur_label = st.devices.iter().find(|(i, _)| *i == st.draft.audio_device_index).map(|(_, n)| n.clone())
                    .unwrap_or_else(|| "系统默认播放设备（自动跟随）".into());
                egui::ComboBox::from_id_salt("audio_dev").selected_text(cur_label).truncate().width(460.0).show_ui(ui, |ui| {
                    ui.selectable_value(&mut st.draft.audio_device_index, -1, "系统默认播放设备（自动跟随）");
                    for (i, n) in &st.devices {
                        ui.selectable_value(&mut st.draft.audio_device_index, *i, n);
                    }
                });
                ui.end_row();
            });
            Self::hint(ui, "音源语言默认自动检测；语音识别使用本机 whisper.cpp CUDA（large-v3-turbo-q5_0），首次加载后每次识别约 0.2~0.5 秒。");
        });
        // ---------------- 翻译引擎
        Self::section(ui, "翻译引擎（云端 API / 本地模型，自选）", |ui| {
            ui.horizontal(|ui| {
                Self::form_label(ui, "翻译引擎");
                let cur = TRANSLATION_BACKENDS.iter().find(|(k, _)| *k == st.draft.translation_backend).map(|(_, v)| *v).unwrap_or("本地 Basalt");
                egui::ComboBox::from_id_salt("backend").selected_text(cur).width(520.0).show_ui(ui, |ui| {
                    for (k, v) in TRANSLATION_BACKENDS {
                        ui.selectable_value(&mut st.draft.translation_backend, k.to_string(), *v);
                    }
                });
            });
            ui.add_space(4.0);
            match st.draft.translation_backend.as_str() {
                "basalt" => {
                    ui.horizontal(|ui| {
                        Self::form_label(ui, "Basalt 模型");
                        let cur_label = st.basalt_packs.iter().find(|(p, _)| *p == st.draft.basalt_model).map(|(_, l)| l.clone()).unwrap_or_else(|| st.draft.basalt_model.clone());
                        egui::ComboBox::from_id_salt("basalt_model").selected_text(cur_label).truncate().width(460.0).show_ui(ui, |ui| {
                            for (path, label) in &st.basalt_packs {
                                ui.selectable_value(&mut st.draft.basalt_model, path.clone(), label);
                            }
                        });
                    });
                    Self::hint(ui, "本地 Basalt：软件会自动启动 D:\\ComputerTools\\LocalAI\\basalt 并加载所选 .basalt 大模型（约 15~25 秒），退出或切换引擎时连同 Basalt 进程一起关闭释放显存/内存。检测到外部已运行的 Basalt 且内存充足（≥4.4 GB）时会复用（退出不关闭它）。");
                }
                "cloud" => {
                    ui.horizontal(|ui| {
                        Self::form_label(ui, "服务商");
                        let cur = cloud_preset(&st.draft.cloud_preset).label;
                        let prev = st.loaded_cloud_preset.clone();
                        egui::ComboBox::from_id_salt("cloud_preset").selected_text(cur).truncate().width(460.0).show_ui(ui, |ui| {
                            for p in CLOUD_PRESETS {
                                ui.selectable_value(&mut st.draft.cloud_preset, p.key.to_string(), p.label);
                            }
                        });
                        if st.draft.cloud_preset != prev {
                            let p = cloud_preset(&st.draft.cloud_preset);
                            st.draft.cloud_base_url = p.base_url.to_string();
                            st.draft.cloud_model = p.model.to_string();
                            st.cloud_models = if p.model.is_empty() { vec![] } else { vec![p.model.to_string()] };
                            st.cloud_status = (0, "已切换服务商，填好 API Key 后点击“测试连接”。".into());
                            st.loaded_cloud_preset = st.draft.cloud_preset.clone();
                        }
                    });
                    ui.horizontal(|ui| {
                        Self::form_label(ui, "API 地址");
                        ui.add(egui::TextEdit::singleline(&mut st.draft.cloud_base_url).desired_width(460.0).hint_text("https://api.deepseek.com/v1"));
                    });
                    ui.horizontal(|ui| {
                        Self::form_label(ui, "API Key");
                        ui.add(egui::TextEdit::singleline(&mut st.draft.cloud_api_key).password(!st.show_key).desired_width(300.0).hint_text("粘贴你的 API Key"));
                        ui.checkbox(&mut st.show_key, "显示");
                    });
                    let p = cloud_preset(&st.draft.cloud_preset);
                    let key_nonempty = !st.draft.cloud_api_key.trim().is_empty();
                    let env_found: Option<&'static str> = [p.env, "RT_API_KEY", "OPENAI_API_KEY"].into_iter().find(|n| !n.is_empty() && std::env::var(n).map(|v| !v.trim().is_empty()).unwrap_or(false));
                    let key_hint = if key_nonempty {
                        "使用上面填写的 API Key（只保存在本机 config.json，不会提交到 GitHub）。".to_string()
                    } else if let Some(e) = env_found {
                        format!("API Key 留空：将使用环境变量 {}。", e)
                    } else {
                        format!("API Key 留空时会尝试读取环境变量 {}（以及 RT_API_KEY / OPENAI_API_KEY）；都没有则无法启动云端翻译。", p.env)
                    };
                    Self::hint(ui, &key_hint);
                    ui.horizontal(|ui| {
                        Self::form_label(ui, "模型");
                        if !st.cloud_models.is_empty() {
                            egui::ComboBox::from_id_salt("cloud_model_combo").selected_text(if st.draft.cloud_model.is_empty() { "选择模型" } else { st.draft.cloud_model.as_str() }).truncate().width(180.0).show_ui(ui, |ui| {
                                for m in st.cloud_models.clone() {
                                    ui.selectable_value(&mut st.draft.cloud_model, m.clone(), m);
                                }
                            });
                        }
                        ui.add(egui::TextEdit::singleline(&mut st.draft.cloud_model).desired_width(200.0).hint_text("模型名，如 deepseek-chat"));
                    });
                    ui.horizontal(|ui| {
                        let busy = st.pending > 0;
                        if ui.add_enabled(!busy, small_btn("获取模型列表")).clicked() {
                            let local = false;
                            let base = st.draft.cloud_base_url.clone();
                            let (key, _) = resolve_cloud_api_key(&st.draft);
                            let tx = self.op_tx.clone();
                            let kind = "cloud_fetch".to_string();
                            st.pending += 1;
                            st.cloud_status = (0, "正在获取模型列表…".into());
                            thread::spawn(move || {
                                let res = fetch_models(local, &base, &key);
                                let out = match res {
                                    Ok(models) => OpResult { kind, ok: true, msg: String::new(), models },
                                    Err(e) => OpResult { kind, ok: false, msg: e, models: vec![] },
                                };
                                let _ = tx.send(out);
                            });
                        }
                        if ui.add_enabled(!busy, small_btn("测试连接")).clicked() {
                            if st.draft.cloud_base_url.trim().is_empty() || st.draft.cloud_model.trim().is_empty() {
                                st.cloud_status = (2, "请先填写 API 地址和模型名。".into());
                            } else {
                                let (key, env) = resolve_cloud_api_key(&st.draft);
                                if key.is_empty() {
                                    st.cloud_status = (2, format!("请填写 API Key，或先设置环境变量 {}。", env));
                                } else {
                                    let base = st.draft.cloud_base_url.clone();
                                    let model = st.draft.cloud_model.clone();
                                    let target = st.draft.target_language.clone();
                                    let tx = self.op_tx.clone();
                                    st.pending += 1;
                                    st.cloud_status = (0, "正在连接云端 API 并试译一句…".into());
                                    thread::spawn(move || {
                                        let (ok, msg) = test_connection(false, &base, &key, &model, &target);
                                        let _ = tx.send(OpResult { kind: "cloud_test".into(), ok, msg, models: vec![] });
                                    });
                                }
                            }
                        }
                    });
                    let col = match st.cloud_status.0 { 1 => color(74, 222, 128, 255), 2 => color(248, 113, 113, 255), _ => color(150, 165, 190, 255) };
                    ui.label(RichText::new(&st.cloud_status.1).size(12.5).color(col));
                    Self::hint(ui, "云端 API 使用 OpenAI 兼容 /chat/completions 接口：只把识别出的文字发送给你填写的服务商，不发送音频；软件本身不经过任何第三方中转。");
                }
                _ => {
                    ui.horizontal(|ui| {
                        Self::form_label(ui, "本地服务");
                        let cur = local_preset(&st.draft.local_preset).label;
                        let prev = st.loaded_local_preset.clone();
                        egui::ComboBox::from_id_salt("local_preset").selected_text(cur).truncate().width(460.0).show_ui(ui, |ui| {
                            for p in LOCAL_PRESETS {
                                ui.selectable_value(&mut st.draft.local_preset, p.key.to_string(), p.label);
                            }
                        });
                        if st.draft.local_preset != prev {
                            let p = local_preset(&st.draft.local_preset);
                            st.draft.local_base_url = p.base_url.to_string();
                            st.draft.local_model = p.model.to_string();
                            st.local_models = if p.model.is_empty() { vec![] } else { vec![p.model.to_string()] };
                            st.local_status = (0, "已切换本地服务，点击“获取模型列表”或“测试连接”。".into());
                            st.loaded_local_preset = st.draft.local_preset.clone();
                        }
                    });
                    ui.horizontal(|ui| {
                        Self::form_label(ui, "API 地址");
                        ui.add(egui::TextEdit::singleline(&mut st.draft.local_base_url).desired_width(460.0).hint_text("http://127.0.0.1:11434/v1"));
                    });
                    ui.horizontal(|ui| {
                        Self::form_label(ui, "模型");
                        if !st.local_models.is_empty() {
                            egui::ComboBox::from_id_salt("local_model_combo").selected_text(if st.draft.local_model.is_empty() { "选择模型" } else { st.draft.local_model.as_str() }).truncate().width(180.0).show_ui(ui, |ui| {
                                for m in st.local_models.clone() {
                                    ui.selectable_value(&mut st.draft.local_model, m.clone(), m);
                                }
                            });
                        }
                        ui.add(egui::TextEdit::singleline(&mut st.draft.local_model).desired_width(200.0).hint_text("模型名，如 qwen3:8b"));
                    });
                    ui.horizontal(|ui| {
                        let busy = st.pending > 0;
                        if ui.add_enabled(!busy, small_btn("获取模型列表")).clicked() {
                            let base = st.draft.local_base_url.clone();
                            let tx = self.op_tx.clone();
                            st.pending += 1;
                            st.local_status = (0, "正在获取模型列表…".into());
                            thread::spawn(move || {
                                let out = match fetch_models(true, &base, "") {
                                    Ok(models) => OpResult { kind: "local_fetch".into(), ok: true, msg: String::new(), models },
                                    Err(e) => OpResult { kind: "local_fetch".into(), ok: false, msg: e, models: vec![] },
                                };
                                let _ = tx.send(out);
                            });
                        }
                        if ui.add_enabled(!busy, small_btn("测试连接")).clicked() {
                            if st.draft.local_base_url.trim().is_empty() || st.draft.local_model.trim().is_empty() {
                                st.local_status = (2, "请先填写本地服务地址和模型名（可点“获取模型列表”选择）。".into());
                            } else {
                                let base = st.draft.local_base_url.clone();
                                let model = st.draft.local_model.clone();
                                let target = st.draft.target_language.clone();
                                let tx = self.op_tx.clone();
                                st.pending += 1;
                                st.local_status = (0, "正在连接本地模型服务并试译一句…".into());
                                thread::spawn(move || {
                                    let (ok, msg) = test_connection(true, &base, "", &model, &target);
                                    let _ = tx.send(OpResult { kind: "local_test".into(), ok, msg, models: vec![] });
                                });
                            }
                        }
                    });
                    let col = match st.local_status.0 { 1 => color(74, 222, 128, 255), 2 => color(248, 113, 113, 255), _ => color(150, 165, 190, 255) };
                    ui.label(RichText::new(&st.local_status.1).size(12.5).color(col));
                    Self::hint(ui, "本地 OpenAI 兼容服务：适合已用 Ollama、LM Studio、vLLM、llama.cpp server 等在本机提供 /v1/chat/completions 接口的情况。这类服务由你自己启动和关闭，本软件只负责连接。例如 Ollama：运行 “ollama serve” → “ollama pull qwen3:8b” → 这里点“获取模型列表”。");
                }
            }
        });
        // ---------------- 字幕显示
        Self::section(ui, "字幕显示", |ui| {
            ui.checkbox(&mut st.draft.show_original, "在译文上方显示原文（自动检测到的语言）");
            ui.checkbox(&mut st.draft.click_through, "鼠标穿透（字幕窗不拦截鼠标点击，适合玩游戏 / 全屏视频）");
            egui::Grid::new("g_sub").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
                Self::form_label(ui, "字幕颜色");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut st.draft.subtitle_color).desired_width(92.0).hint_text("#RRGGBB"));
                    let trimmed = st.draft.subtitle_color.trim().to_string();
                    let parsed = parse_hex_color(&trimmed);
                    let invalid = !trimmed.is_empty() && parsed.is_none();
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(22.0, 22.0), egui::Sense::hover());
                    if let Some((r, g, b)) = parsed {
                        ui.painter().rect_filled(rect, CornerRadius::same(4), Color32::from_rgb(r, g, b));
                        ui.painter().rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, white(90)), StrokeKind::Inside);
                    } else if invalid {
                        ui.painter().rect_filled(rect, CornerRadius::same(4), Color32::from_rgb(70, 28, 32));
                        ui.painter().rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, Color32::from_rgb(248, 113, 113)), StrokeKind::Inside);
                        ui.label(RichText::new("格式 #RRGGBB").size(12.0).color(Color32::from_rgb(248, 113, 113)));
                    } else {
                        // 默认：左上白色 / 右下近黑，表示普通模式白色、透明模式黑色
                        let (tl, tr, bl, br) = (rect.left_top(), rect.right_top(), rect.left_bottom(), rect.right_bottom());
                        ui.painter().rect_filled(rect, CornerRadius::same(4), Color32::from_rgb(1, 1, 1));
                        ui.painter().add(egui::Shape::convex_polygon(vec![tl, tr, bl], Color32::WHITE, Stroke::NONE));
                        ui.painter().rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, white(80)), StrokeKind::Inside);
                    }
                    if ui.add(small_btn("默认")).on_hover_text("留空 = 普通模式白色 / 透明模式黑色").clicked() {
                        st.draft.subtitle_color.clear();
                    }
                    for (name, hex) in [
                        ("白色", "#FFFFFF"),
                        ("明黄", "#FFE14D"),
                        ("金色", "#FFC83D"),
                        ("青色", "#6EE7FF"),
                        ("绿色", "#8CF2A6"),
                        ("粉色", "#FF9AD5"),
                    ] {
                        let selected = parsed.is_some() && parsed == parse_hex_color(hex);
                        if color_dot(ui, name, hex, selected) {
                            st.draft.subtitle_color = hex.to_string();
                        }
                    }
                });
                ui.end_row();
                Self::form_label(ui, "译文字号");
                ui.add(egui::Slider::new(&mut st.draft.font_size, 14..=64).suffix(" px"));
                ui.end_row();
                Self::form_label(ui, "字幕窗宽度");
                ui.add(egui::Slider::new(&mut st.draft.overlay_width, 520..=2600).suffix(" px"));
                ui.end_row();
                Self::form_label(ui, "背景不透明度");
                ui.add(egui::Slider::new(&mut st.draft.opacity, 20..=95).suffix(" %"));
                ui.end_row();
                Self::form_label(ui, "字幕停留时间");
                ui.add(egui::Slider::new(&mut st.draft.hide_delay, 0..=300).suffix(" 秒"));
                ui.end_row();
            });
            Self::hint(ui, "字幕颜色：填色号 #RRGGBB 或 #RGB（如 #FFD84D），也可点右侧色点快速选择；留空/默认 = 普通模式白色、透明模式黑色。自定义色号在透明模式下同样生效（若填纯黑会显示为近黑，避免被透明色键抠掉；系统提示文字仍保持默认）。\n停留时间设为 0 表示不自动隐藏（保留到下一句）。关闭“鼠标穿透”后：按住字幕窗可拖动位置，拖动四条边/四角可像 Windows 窗口一样自由改大小，位置和尺寸自动保存。自定字幕颜色和停留时间等设置生效。控制条可按住任意非按钮区域拖动位置；点「收起」后只保留「● 实时字幕 正在监听系统声音」和「展开」按钮，点「展开」即可拉回完整控制条（桌面右下角托盘图标左键单击也可切换收起/展开，右键弹出菜单）。控制条「透明模式」开启后字幕窗无背景。");
        });
        // ---------------- 本地模型与数据
        Self::section(ui, "本地模型与数据", |ui| {
            Self::hint(ui, &format!("语音识别模型目录：{}\n程序目录：{}\n关闭本软件时：语音识别 whisper-server 随进程退出释放显存；本软件启动的 Basalt 会一起关闭；云端 API 与外部 Ollama / LM Studio 等服务不受影响。", default_model_dir(), base_dir().display()));
            if is_github_edition() {
                Self::hint(ui, "GitHub 版：本地翻译大模型不会随软件启动；点击控制条「启动引擎」加载，「停止引擎」可随时停止并释放显存/内存。");
            }
            Self::hint(ui, "旧版设置保持不变：配置文件为同目录 config.json，原有字段全部兼容。");
        });
    }

    // ------------------------------------------------------------------ 控制条（旧版紧凑深色条；圆角由 Win32 窗口区域裁剪）
    fn control_bar(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let full = ui.max_rect();
        let radius = CornerRadius::same(14);
        ui.painter().rect_filled(full, CornerRadius::ZERO, BAR_BG);
        ui.painter().rect_stroke(full, radius, Stroke::new(1.0, white(34)), StrokeKind::Inside);
        // 整条控制条（空白/标题/状态文字区域）按住即可拖动；后面添加的按钮优先响应点击，不会误触拖动
        let bg_resp = ui.interact(full, egui::Id::new("rt_bar_drag"), egui::Sense::click_and_drag());
        if bg_resp.drag_started() {
            self.bar_user_moving = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        let inner = full.shrink2(Vec2::new(12.0, 6.0));
        let inner = Rect::from_min_max(inner.min, Pos2::new(full.right() - 8.0, full.bottom() - 6.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
                let dot_col = match self.state.as_str() {
                    "running" => Color32::from_rgb(61, 220, 132),
                    "paused" => Color32::from_rgb(154, 167, 186),
                    "error" => Color32::from_rgb(255, 90, 90),
                    _ => Color32::from_rgb(245, 185, 66),
                };
                let (drect, _) = ui.allocate_exact_size(Vec2::new(10.0, 18.0), egui::Sense::hover());
                ui.painter().circle_filled(drect.center(), 4.0, dot_col);
                let title_resp = ui.add(
                    egui::Label::new(RichText::new("实时字幕").size(13.0).strong().color(Color32::from_rgb(234, 241, 251)))
                        .sense(egui::Sense::click_and_drag()),
                );
                if title_resp.drag_started() {
                    self.bar_user_moving = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                let status_short: String = if self.cfg.bar_collapsed {
                    // 收起模式固定紧凑宽度：只保留 8 个汉字宽度（正好完整显示「正在监听系统声音」）
                    if self.status.chars().count() > 8 {
                        format!("{}…", self.status.chars().take(8).collect::<String>())
                    } else {
                        self.status.clone()
                    }
                } else if self.status.chars().count() > 14 {
                    format!("{}…", self.status.chars().take(14).collect::<String>())
                } else {
                    self.status.clone()
                };
                let status_resp = ui
                    .add(
                        egui::Label::new(RichText::new(status_short).size(12.0).color(Color32::from_rgb(201, 212, 230)))
                            .truncate()
                            .sense(egui::Sense::click_and_drag()),
                    )
                    .on_hover_text(format!("{}\n状态：{}\n按住空白处/标题/状态文字可拖动控制条", self.status, if self.engine_info.is_empty() { "启动中…" } else { self.engine_info.as_str() }));
                if status_resp.drag_started() {
                    self.bar_user_moving = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if self.cfg.bar_collapsed {
                    // 收起模式：只保留「● 实时字幕 + 当前状态」和右侧「展开」拉回按钮
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if flat_button(ui, "展开", false) {
                            self.expand_bar(ctx);
                        }
                    });
                    return;
                }
                ui.add_space(2.0);
                // 「收起」放在最左侧（「暂停」左边）
                if flat_button(ui, "收起", false) {
                    self.collapse_bar(ctx);
                }
                let (pause_label, pause_enabled) = match self.state.as_str() {
                    "running" => ("暂停", true),
                    "paused" => ("继续", true),
                    "error" => ("重试", true),
                    _ => ("加载中", false),
                };
                if flat_button_enabled(ui, pause_label, pause_enabled, false) {
                    self.toggle_pause();
                }
                if flat_button(ui, "设置", false) {
                    self.open_settings();
                }
                if flat_button(ui, if self.subtitles_visible { "隐藏字幕" } else { "显示字幕" }, false) {
                    self.subtitles_visible = !self.subtitles_visible;
                }
                let can_control = matches!(self.state.as_str(), "running" | "paused");
                let start_enabled = can_control && matches!(self.engine_state.as_str(), "not_started" | "stopped" | "error");
                let stop_enabled = can_control && self.engine_state == "running";
                if flat_button_enabled(ui, "启动引擎", start_enabled, false) {
                    self.start_engine();
                }
                if flat_button_enabled(ui, "停止引擎", stop_enabled, false) {
                    self.stop_engine();
                }
                if flat_toggle_button(ui, "透明模式", self.cfg.overlay_transparent) {
                    self.cfg.overlay_transparent = !self.cfg.overlay_transparent;
                    self.cfg.save();
                    log_line(&format!("字幕透明模式：{}", if self.cfg.overlay_transparent { "开启（无背景黑字）" } else { "关闭" }));
                }
                if flat_button(ui, "退出", true) {
                    self.begin_quit();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
    }

    // ------------------------------------------------------------------ 字幕悬浮窗（旧版：深色圆角半透明面板）
    fn overlay_content_estimate(&self) -> Option<(String, String, String, bool, f32)> {
        let notice_visible = self.notice_title.is_some() && self.subtitles_visible && !self.paused;
        let sub_visible = self.cur_id >= 0 && !self.dst_text.is_empty() && self.subtitles_visible && !self.paused
            && self.hide_deadline.map(|d| Instant::now() < d).unwrap_or(true);
        let fs = self.cfg.font_size as f32;
        if notice_visible {
            let title = self.notice_title.clone().unwrap_or_default();
            let detail = self.notice_detail.clone();
            let width = 760.0f32.min(self.cfg.overlay_width as f32).max(300.0);
            let inner_w = (width - 60.0).max(100.0);
            let title_px = (fs * 0.78).round().max(16.0);
            let detail_px = (fs * 0.64).round().max(15.0);
            let layout_h = |text: &str, px: f32| -> f32 {
                let per_line = (inner_w / px).floor().max(4.0);
                let lines = (text.chars().count() as f32 / per_line).ceil().max(1.0);
                lines * px * 1.38 + 8.0
            };
            let mut h = 14.0 + 18.0 + 2.0 + layout_h(&title, title_px);
            if !detail.is_empty() {
                h += 6.0 + layout_h(&detail, detail_px);
            }
            return Some((title, String::new(), detail, true, h.max(40.0)));
        }
        if sub_visible {
            let width = self.cfg.overlay_width as f32;
            let inner_w = (width - 60.0).max(100.0);
            let src_px = (fs * 0.55).round().max(13.0);
            let pending = self.dst_text == "翻译中…";
            let dst_px = if pending { (fs * 0.70).round().max(14.0) } else { fs };
            let layout_h = |text: &str, px: f32| -> f32 {
                if text.is_empty() {
                    return 0.0;
                }
                let per_line = (inner_w / px).floor().max(4.0);
                let lines = (text.chars().count() as f32 / per_line).ceil().max(1.0);
                lines * px * 1.38 + 8.0
            };
            let mut h = 14.0 + 18.0 + 2.0;
            let mut n = 0;
            if self.cfg.show_original && !self.src_text.is_empty() {
                h += layout_h(&self.src_text, src_px);
                n += 1;
            }
            if !self.dst_text.is_empty() {
                h += layout_h(&self.dst_text, dst_px);
                n += 1;
            }
            if n > 1 {
                h += 6.0 * (n - 1) as f32;
            }
            return Some((self.src_text.clone(), self.dst_text.clone(), String::new(), false, h.max(40.0)));
        }
        None
    }

    fn show_overlay(&mut self, ctx: &egui::Context) {
        let Some((src, dst, detail, is_notice, est_h)) = self.overlay_content_estimate() else {
            return;
        };
        let cfg = self.cfg.clone();
        let (mon_w, mon_h) = ctx.input(|i| i.viewport().monitor_size.unwrap_or(Vec2::new(1920.0, 1080.0))).into();
        let width = if is_notice { 760.0f32.min(cfg.overlay_width as f32).max(300.0) } else { cfg.overlay_width as f32 }
            .clamp(300.0, (mon_w - 16.0).max(300.0));
        // 字幕窗高度：用户拖动调整过则用固定高度，否则按内容自动高度；提示窗始终自动高度
        let cur_h = if !is_notice && cfg.overlay_height > 0 { (cfg.overlay_height as f32).max(40.0) } else { est_h };
        let cur_h = cur_h.clamp(40.0, (mon_h - 16.0).max(40.0));
        let x = if cfg.overlay_x >= 0 {
            (cfg.overlay_x as f32).clamp(-width + 80.0, (mon_w - 80.0).max(0.0))
        } else {
            ((mon_w - width) / 2.0).max(0.0)
        };
        let y = if cfg.overlay_y >= 0 {
            (cfg.overlay_y as f32).clamp(-cur_h + 40.0, (mon_h - 40.0).max(0.0))
        } else {
            (mon_h - cur_h - 76.0).max(0.0)
        };
        let builder = egui::ViewportBuilder::default()
            .with_title("实时字幕")
            .with_decorations(false)
            .with_transparent(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(false)
            .with_active(false)
            .with_mouse_passthrough(cfg.click_through)
            .with_inner_size(Vec2::new(width, cur_h))
            .with_position(Pos2::new(x, y));
        let mut new_pos: Option<(i32, i32)> = None;
        let mut drag_started_now = false;
        let allow_save = self.overlay_user_moving;
        let mut resize_state = self.overlay_resizing;
        let mut resize_update: Option<(f32, f32, f32, f32)> = None;
        let mut resize_finished = false;
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("rt-overlay"), builder, |ctx, _class| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                let rect = ui.max_rect();
                let ppp = ctx.pixels_per_point().max(0.1);

                // ---------- 像 Windows 窗口一样拖动四条边 / 四个角改变字幕窗大小 ----------
                let mut edge_l = false;
                let mut edge_r = false;
                let mut edge_t = false;
                let mut edge_b = false;
                let mut edge_any = false;
                if !is_notice && !cfg.click_through {
                    if let Some(p) = ctx.input(|i| i.pointer.hover_pos()) {
                        if resize_state.is_none() {
                            let m = 12.0;
                            edge_l = p.x <= m;
                            edge_r = p.x >= rect.width() - m;
                            edge_t = p.y <= m;
                            edge_b = p.y >= rect.height() - m;
                            edge_any = edge_l || edge_r || edge_t || edge_b;
                        }
                    }
                    let pressed = ctx.input(|i| i.pointer.primary_pressed());
                    if resize_state.is_none() && pressed && edge_any {
                        let (outer, inner) = ctx.input(|i| {
                            let vp = i.viewport();
                            (vp.outer_rect, vp.inner_rect)
                        });
                        let pos = outer.map(|r| (r.left(), r.top())).unwrap_or((x, y));
                        let sz = inner.map(|r| (r.width(), r.height())).unwrap_or((rect.width(), rect.height()));
                        let (mx, my) = cursor_phys();
                        resize_state = Some(OverlayResize {
                            start_mx: mx,
                            start_my: my,
                            start_x: pos.0,
                            start_y: pos.1,
                            start_w: sz.0,
                            start_h: sz.1,
                            left: edge_l,
                            right: edge_r,
                            top: edge_t,
                            bottom: edge_b,
                        });
                    }
                    if let Some(st) = resize_state {
                        let (mx, my) = cursor_phys();
                        let dx = (mx - st.start_mx) as f32 / ppp;
                        let dy = (my - st.start_my) as f32 / ppp;
                        let mut nw = st.start_w;
                        let mut nh = st.start_h;
                        if st.right {
                            nw = st.start_w + dx;
                        }
                        if st.left {
                            nw = st.start_w - dx;
                        }
                        if st.bottom {
                            nh = st.start_h + dy;
                        }
                        if st.top {
                            nh = st.start_h - dy;
                        }
                        nw = nw.clamp(300.0, (mon_w - 16.0).max(300.0));
                        nh = nh.clamp(40.0, (mon_h - 16.0).max(40.0));
                        let mut nx = st.start_x;
                        let mut ny = st.start_y;
                        if st.left {
                            nx = st.start_x + (st.start_w - nw);
                        }
                        if st.top {
                            ny = st.start_y + (st.start_h - nh);
                        }
                        // 用 Win32 真实按键状态判断左键是否仍按住：光标拖出字幕窗边界后 egui 的 pointer.primary_down 会失效
                        let down = left_button_down_phys();
                        if down {
                            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(nw, nh)));
                            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(Pos2::new(nx, ny)));
                            resize_update = Some((nx, ny, nw, nh));
                            ctx.set_cursor_icon(resize_cursor(st.left, st.right, st.top, st.bottom));
                        } else {
                            resize_update = Some((nx, ny, nw, nh));
                            resize_finished = true;
                            resize_state = None;
                        }
                    } else if edge_any {
                        ctx.set_cursor_icon(resize_cursor(edge_l, edge_r, edge_t, edge_b));
                    }
                }
                let allow_move_drag = !cfg.click_through && resize_state.is_none() && !edge_any;

                // ---------- 背景：透明模式铺满纯黑 (0,0,0) color key 底（纯黑量化严格为 0，不会产生 ±1 噪点黑点），文字用 (1,1,1) 近黑；普通模式深蓝圆角面板 ----------
                if cfg.overlay_transparent {
                    let key = Color32::from_rgb(TRANSPARENT_KEY.0, TRANSPARENT_KEY.1, TRANSPARENT_KEY.2);
                    ui.painter().rect_filled(rect, CornerRadius::ZERO, key);
                } else {
                    let alpha = ((cfg.opacity as f32 / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8;
                    ui.painter().rect_filled(rect, CornerRadius::ZERO, Color32::from_rgba_unmultiplied(9, 13, 22, alpha));
                    ui.painter().rect_stroke(rect, CornerRadius::same(18), Stroke::new(1.0, white(30)), StrokeKind::Inside);
                }

                let inner = Rect::from_min_max(
                    Pos2::new(rect.left() + 30.0, rect.top() + 14.0),
                    Pos2::new((rect.right() - 30.0).max(rect.left() + 60.0), (rect.bottom() - 18.0).max(rect.top() + 14.0)),
                );
                // 用户把窗口拉高后，内容在窗口内垂直居中
                let content_h = (est_h - 32.0).max(20.0);
                let content_top = inner.top() + ((inner.height() - content_h) * 0.5).max(0.0);
                let content_rect = Rect::from_min_size(Pos2::new(inner.left(), content_top), Vec2::new(inner.width(), content_h.min(inner.height()).max(20.0)));
                let c_title = if cfg.overlay_transparent { Color32::from_rgb(1, 1, 1) } else { Color32::WHITE };
                let c_detail = if cfg.overlay_transparent { Color32::from_rgb(1, 1, 1) } else { color(222, 232, 246, 242) };
                // 字幕色号：留空 = 默认（普通模式白 / 透明模式黑）；自定义色号作用于原文、翻译中、译文（透明模式也会生效）
                let custom_rgb = parse_hex_color(&cfg.subtitle_color);
                let transparent_ink = |rgb: (u8, u8, u8)| -> Color32 {
                    // 透明模式以纯黑为 color key：用户若选纯黑，用 (1,1,1) 近黑代替避免文字被抠掉
                    if rgb == (0, 0, 0) { Color32::from_rgb(1, 1, 1) } else { Color32::from_rgb(rgb.0, rgb.1, rgb.2) }
                };
                let c_dst = if cfg.overlay_transparent {
                    transparent_ink(custom_rgb.unwrap_or((1, 1, 1)))
                } else {
                    custom_rgb.map(|(r, g, b)| Color32::from_rgb(r, g, b)).unwrap_or(Color32::WHITE)
                };
                let c_src = if cfg.overlay_transparent {
                    c_dst
                } else {
                    match custom_rgb {
                        Some((r, g, b)) => color(r, g, b, 215),
                        None => color(198, 210, 228, 238),
                    }
                };
                let c_pending = if cfg.overlay_transparent {
                    c_dst
                } else {
                    match custom_rgb {
                        Some((r, g, b)) => color(r, g, b, 225),
                        None => color(200, 212, 230, 215),
                    }
                };
                ui.scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
                    ui.vertical_centered(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(0.0, 6.0);
                        let fs = cfg.font_size as f32;
                        if is_notice {
                            let title_px = (fs * 0.78).round().max(16.0);
                            let detail_px = (fs * 0.64).round().max(15.0);
                            ui.label(RichText::new(&src).size(title_px).strong().color(c_title));
                            if !detail.is_empty() {
                                ui.label(RichText::new(&detail).size(detail_px).color(c_detail));
                            }
                        } else {
                            if cfg.show_original && !src.is_empty() {
                                let ssize = (fs * 0.55).round().max(13.0);
                                ui.label(RichText::new(&src).size(ssize).color(c_src));
                            }
                            let pending = dst == "翻译中…";
                            if pending {
                                let dsize = (fs * 0.70).round().max(14.0);
                                ui.label(RichText::new(&dst).size(dsize).color(c_pending));
                            } else {
                                ui.label(RichText::new(&dst).size(fs).strong().color(c_dst));
                            }
                        }
                    });
                    // 按住字幕窗拖动（关闭鼠标穿透、且不在边缘缩放时）
                    if allow_move_drag {
                        let drag_rect = ui.max_rect();
                        let resp = ui.interact(drag_rect, egui::Id::new("rt_overlay_drag"), egui::Sense::click_and_drag());
                        if resp.drag_started() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                            drag_started_now = true;
                        }
                    }
                });
                // 仅在用户真正拖动字幕后记录新位置；默认居中/自动高度时不被自动写死
                if !cfg.click_through && allow_move_drag && (allow_save || drag_started_now) && !ctx.input(|i| i.pointer.any_down()) && resize_update.is_none() {
                    if let Some(r) = ctx.input(|i| i.viewport().outer_rect) {
                        let (nx, ny) = (r.left() as i32, r.top() as i32);
                        if nx.abs() < 10000 && ny.abs() < 10000 && (nx != cfg.overlay_x || ny != cfg.overlay_y) {
                            new_pos = Some((nx, ny));
                        }
                    }
                }
                // 透明模式：Win32 分层 ColorKey 抠透明 + 取消窗口圆角区域；普通模式恢复圆角裁剪
                if cfg.overlay_transparent {
                    set_overlay_layered(true);
                    apply_round_region("实时字幕", 0.0, ppp);
                } else {
                    set_overlay_layered(false);
                    apply_round_region("实时字幕", 18.0, ppp);
                }
            });
        });
        self.overlay_resizing = resize_state;
        if let Some((nx, ny, nw, nh)) = resize_update {
            self.cfg.overlay_x = nx.round() as i32;
            self.cfg.overlay_y = ny.round() as i32;
            self.cfg.overlay_width = nw.round() as i32;
            self.cfg.overlay_height = nh.round() as i32;
        }
        if resize_finished {
            self.overlay_resizing = None;
            self.overlay_user_moving = false;
            self.cfg.save();
            log_line(&format!(
                "字幕窗大小已保存：{}×{}，位置 ({}, {})",
                self.cfg.overlay_width, self.cfg.overlay_height, self.cfg.overlay_x, self.cfg.overlay_y
            ));
        }
        if drag_started_now {
            self.overlay_user_moving = true;
        }
        if let Some((nx, ny)) = new_pos {
            self.cfg.overlay_x = nx;
            self.cfg.overlay_y = ny;
            self.cfg.save();
            self.overlay_user_moving = false;
        } else if self.overlay_user_moving && !ctx.input(|i| i.pointer.any_down()) {
            // 用户点击字幕窗但未移动：不改变位置
            self.overlay_user_moving = false;
        }
    }
}

impl eframe::App for TranslatorApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // 普通模式清屏色与字幕面板底色一致；透明模式清屏为 color key 颜色（配合分层窗口抠透明）
        if self.cfg.overlay_transparent {
            [TRANSPARENT_KEY.0 as f32 / 255.0, TRANSPARENT_KEY.1 as f32 / 255.0, TRANSPARENT_KEY.2 as f32 / 255.0, 1.0]
        } else {
            [9.0 / 255.0, 13.0 / 255.0, 22.0 / 255.0, 1.0]
        }
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // 关闭 OpenGL 抖动，保证透明模式的 color key 背景像素值一致（否则会出现棋盘格噪点）
        if let Some(gl) = frame.gl() {
            unsafe {
                use eframe::glow::HasContext as _;
                gl.disable(eframe::glow::DITHER);
            }
        }
        // 处理流水线事件
        while let Ok(ev) = self.ui_rx.try_recv() {
            self.handle_event(ev);
        }
        self.poll_ops();
        if self.poll_tray(ctx) {
            self.tray_quit_pending = true;
        }
        // 重复启动桌面快捷方式/程序时，main 写入 .show_bar 文件通知已有实例恢复控制条
        let show_flag = base_dir().join(".show_bar");
        if show_flag.exists() {
            let _ = std::fs::remove_file(&show_flag);
            self.subtitles_visible = true;
            // 再次双击程序/快捷方式时恢复完整控制条（如果之前是收起状态也一并展开）
            if self.cfg.bar_collapsed {
                self.cfg.bar_collapsed = false;
                self.cfg.save();
            }
            self.show_bar_from_tray();
        }
        if self.restore_visible {
            self.restore_visible = false;
            // 把控制条从屏幕外移回用户保存的位置（设置页由下方模式切换逻辑负责居中）
            if !self.show_settings {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(Pos2::new(self.cfg.bar_x as f32, self.cfg.bar_y as f32)));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if self.tray_quit_pending && !self.quitting {
            self.begin_quit();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // 主窗口关闭（任务栏右键关闭 / Alt+F4）→ 正常退出清理
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            self.begin_quit();
        }

        // 首次启动托盘提示
        if !self.tray_hint_shown && self._tray.is_some() {
            self.tray_hint_shown = true;
            log_line("已显示托盘图标：左键单击收起/放出控制条，右键弹出菜单；控制条带「退出」按钮");
        }

        // 控制条收起/展开时调整主窗口宽度与位置（保持左上角不跳，展开时保证完整条在屏幕内）
        if self.cfg.bar_collapsed != self.last_bar_collapsed {
            self.last_bar_collapsed = self.cfg.bar_collapsed;
            self.suppress_bar_save_frames = 40;
            if !self.show_settings {
                let (mw, mh) = ctx.input(|i| i.viewport().monitor_size.unwrap_or(Vec2::new(1920.0, 1080.0))).into();
                let w = if self.cfg.bar_collapsed { BAR_COLLAPSED_W } else { BAR_W };
                let x = (self.cfg.bar_x as f32).clamp(0.0, (mw - w).max(0.0));
                let y = (self.cfg.bar_y as f32).clamp(0.0, (mh - BAR_H).max(0.0));
                self.cfg.bar_x = x.round() as i32;
                self.cfg.bar_y = y.round() as i32;
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(w, BAR_H)));
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(Pos2::new(self.cfg.bar_x as f32, self.cfg.bar_y as f32)));
                self.cfg.save();
            }
        }

        // 设置/控制条模式切换时调整窗口尺寸与位置
        if self.show_settings != self.last_show_settings {
            self.last_show_settings = self.show_settings;
            self.suppress_bar_save_frames = 40;
            if self.show_settings {
                let (mw, mh) = ctx.input(|i| i.viewport().monitor_size.unwrap_or(Vec2::new(1920.0, 1080.0))).into();
                let w = 800.0f32.min(mw - 40.0).max(640.0);
                let h = 720.0f32.min(mh - 60.0).max(440.0);
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(w, h)));
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(Pos2::new(((mw - w) / 2.0).max(0.0), ((mh - h) / 2.0).max(0.0))));
            } else {
                let bar_w = if self.cfg.bar_collapsed { BAR_COLLAPSED_W } else { BAR_W };
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(bar_w, BAR_H)));
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(Pos2::new(self.cfg.bar_x as f32, self.cfg.bar_y as f32)));
            }
        }
        if self.suppress_bar_save_frames > 0 {
            self.suppress_bar_save_frames -= 1;
        }

        // 主窗口圆角：控制条圆角裁剪；设置页保持完整矩形
        apply_round_region(APP_TITLE, if self.show_settings { 0.0 } else { 14.0 }, ctx.pixels_per_point());

        // 主窗口内容：控制条/设置页；收进托盘后不绘制主窗口
        if !self.bar_hidden {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                if self.show_settings {
                    self.settings_panel(ui, frame);
                } else {
                    self.control_bar(ui, ctx);
                }
            });
        }

        // 浮动字幕窗（收进托盘后字幕仍可继续显示）
        if !self.quitting {
            self.show_overlay(ctx);
        }

        // 仅在用户真正拖动控制条后保存位置（用 Win32 物理鼠标按键状态，OS 拖动期间不会因光标移出窗口而提前结束）
        if self.bar_user_moving && !left_button_down_phys() {
            self.bar_user_moving = false;
            if !self.show_settings && !self.quitting {
                if let Some(rect) = ctx.input(|i| i.viewport().outer_rect) {
                    let x = rect.left() as i32;
                    let y = rect.top() as i32;
                    if x >= 0 && y >= 0 && x < 10000 && y < 10000 && (x != self.cfg.bar_x || y != self.cfg.bar_y) {
                        self.cfg.bar_x = x;
                        self.cfg.bar_y = y;
                        self.cfg.save();
                    }
                }
            }
        }
        ctx.request_repaint_after(Duration::from_millis(60));
    }
}

impl Drop for TranslatorApp {
    fn drop(&mut self) {
        if let Some(mut p) = self.pipeline.take() {
            p.shutdown();
        }
        self._tray = None;
    }
}

/// 创建 NativeOptions（主窗口为无边框透明控制条，带任务栏按钮和图标）
pub fn native_options() -> eframe::NativeOptions {
    let cfg = AppConfig::load();
    let icon = egui::IconData { rgba: ICON128.to_vec(), width: 128, height: 128 };
    let pos = Pos2::new(cfg.bar_x as f32, cfg.bar_y as f32);
    let bar_w = if cfg.bar_collapsed { BAR_COLLAPSED_W } else { BAR_W };
    let viewport = egui::ViewportBuilder::default()
        .with_title(APP_TITLE)
        .with_decorations(false)
        .with_transparent(false)
        .with_always_on_top()
        .with_resizable(false)
        .with_taskbar(false)
        .with_icon(icon)
        .with_inner_size(Vec2::new(bar_w, BAR_H))
        .with_position(pos);
    eframe::NativeOptions {
        viewport,
        vsync: true,
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        ..Default::default()
    }
}



