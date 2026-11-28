//! macOS Sonoma/Sequoia-inspired System Settings window: GPU-composited frosted
//! sidebar + grouped content cards, live theme & dock-style visual pickers,
//! layout preview/save/revert, pinned-app management, and Agent/Focus controls.

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_ESCAPE,
    VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_MOUSELEAVE: u32 = 0x02A3;

use crate::glass::Glass;
use crate::panel_chrome::{
    color_alpha, draw_glass_shell, draw_hairline, draw_macos_slider, draw_module_card,
    draw_toggle_switch, fill_round, rect, rgba, stroke_round, text_format, FONT_BODY, FONT_CAPTION,
    FONT_TITLE,
};
use crate::settings::{self, DockMode, Settings, TaskbarMode};
use crate::theme::{rgb8, DockStyle, PanelPalette, ThemePreset};
use crate::{apps, autostart, config, error_log, taskbar};

/// Posted to the dock when mode/fullscreen settings change (cheap re-rest).
pub const WM_SETTINGS_CHANGED: u32 = WM_APP + 0x22;
/// Posted to the dock when the pinned apps change (full dock rebuild).
pub const WM_PINS_CHANGED: u32 = WM_APP + 0x23;
pub(crate) const WM_HOTKEY_STATUS: u32 = WM_APP + 0x43;

static HOTKEY_CONFLICT: AtomicBool = AtomicBool::new(false);
static SETTINGS_HWND: AtomicIsize = AtomicIsize::new(0);
static RENDER_ERROR_POSTED: AtomicBool = AtomicBool::new(false);

pub fn set_hotkey_conflict(conflict: bool) {
    HOTKEY_CONFLICT.store(conflict, Ordering::Relaxed);
    let hwnd = HWND(SETTINGS_HWND.load(Ordering::Relaxed) as *mut c_void);
    if !hwnd.is_invalid() {
        unsafe {
            let _ = PostMessageW(hwnd, WM_HOTKEY_STATUS, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn hotkey_conflict() -> bool {
    HOTKEY_CONFLICT.load(Ordering::Relaxed)
}

const WIN_W: f32 = 680.0;
const WIN_H: f32 = 568.0;
const SIDEBAR_W: f32 = 178.0;
const HEADER_H: f32 = 50.0;
const FOOTER_H: f32 = 50.0;
const PAD: f32 = 20.0;
const ROW_H: f32 = 40.0;
const CARD_GAP: f32 = 12.0;
const WORK_MARGIN: i32 = 12;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettingsTab {
    General,
    Appearance,
    Layout,
    Pins,
    Agent,
}

impl SettingsTab {
    const ALL: [SettingsTab; 5] = [
        SettingsTab::General,
        SettingsTab::Appearance,
        SettingsTab::Layout,
        SettingsTab::Pins,
        SettingsTab::Agent,
    ];

    fn title(self) -> &'static str {
        match self {
            SettingsTab::General => "通用",
            SettingsTab::Appearance => "外观",
            SettingsTab::Layout => "布局与快捷键",
            SettingsTab::Pins => "常驻应用",
            SettingsTab::Agent => "Agent 与勿扰",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            SettingsTab::General => "\u{E713}",
            SettingsTab::Appearance => "\u{E790}",
            SettingsTab::Layout => "\u{E71D}",
            SettingsTab::Pins => "\u{E8FD}",
            SettingsTab::Agent => "\u{E99A}",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SliderId {
    IconSize,
    Magnification,
    BottomGap,
    Opacity,
    PreviewDelay,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HitAction {
    None,
    CloseWindow,
    MinimizeWindow,
    DragWindow,
    SelectTab(SettingsTab),
    SetTaskbarMode(TaskbarMode),
    SetDockMode(DockMode),
    ToggleHideFullscreen,
    ToggleHideMaximized,
    ToggleIntellihide,
    ToggleDrawerEnabled,
    ToggleHideDesktopIcons,
    ToggleTrashEnabled,
    ToggleAutostart,
    SelectTheme(ThemePreset),
    SelectDockStyle(DockStyle),
    ToggleFollowSystem,
    ToggleUniformTiles,
    ToggleLaunchAnimation,
    ToggleReduceMotion,
    DragSlider(SliderId),
    CycleMonitor,
    SetSearchHotkey(u32),
    ResetLayoutDefaults,
    PreviewLayout,
    CancelLayoutPreview,
    SaveLayout,
    RemovePin(usize),
    AddPinFile,
    AddPinFolder,
    ToggleAgentZone,
    ToggleAgentShimmer,
    ToggleAgentBounce,
    ToggleAgentKeepAwake,
    ToggleDoNotDisturb,
    SetAgentHistory(u32),
}

#[derive(Clone, Debug)]
struct PinRow {
    label: String,
    detail: String,
    spec_index: usize,
}

#[derive(Clone, Debug)]
struct HitZone {
    rect: D2D_RECT_F,
    action: HitAction,
    scrollable: bool,
}

struct SettingsState {
    dock_hwnd: HWND,
    settings: Settings,
    layout_draft: Settings,
    layout_previewed: bool,
    layout_notice: Option<String>,
    autostart_on: bool,
    displays: Vec<(u32, String)>,
    pins: Vec<PinRow>,
    tab: SettingsTab,
    scroll: f32,
    max_scroll: f32,
    dpi: f32,
    width: f32,
    height: f32,
    glass: Glass,
    brush: ID2D1SolidColorBrush,
    badge_icons: IDWriteTextFormat,
    title_fmt: IDWriteTextFormat,
    section_fmt: IDWriteTextFormat,
    label_fmt: IDWriteTextFormat,
    label_bold_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    center_regular_fmt: IDWriteTextFormat,
    right_fmt: IDWriteTextFormat,
    hovered: HitAction,
    pressed: HitAction,
    tracking_leave: bool,
    active_slider: Option<SliderId>,
    hits: Vec<HitZone>,
}

fn save_or_restore(
    current: &mut Settings,
    previous: Settings,
    save: impl FnOnce(&Settings) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let result = save(current);
    if result.is_err() {
        *current = previous;
    }
    result
}

fn wide_vec(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Keep an already-open settings window in sync with Dock/tray theme changes.
pub unsafe fn sync_theme(theme: ThemePreset) {
    let value = SETTINGS_HWND.load(Ordering::Relaxed);
    if value == 0 {
        return;
    }
    let hwnd = HWND(value as *mut c_void);
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsState;
    if ptr.is_null() {
        return;
    }
    let state = &mut *ptr;
    if !state.settings.follow_system && state.settings.theme != theme {
        state.settings.theme = theme;
        state.layout_draft.theme = theme;
    }
    render(hwnd, state);
}

fn pin_label(path: &str) -> String {
    let p = std::path::Path::new(path);
    p.file_stem()
        .or_else(|| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "应用".to_string())
}

fn load_pins() -> Vec<PinRow> {
    let specs = config::load()
        .ok()
        .flatten()
        .map(|cfg| cfg.items)
        .unwrap_or_default();
    let mut rows = Vec::new();
    for (index, spec) in specs.iter().enumerate() {
        let Some(path) = apps::resolve_launch_path(spec) else {
            continue;
        };
        let label = spec.label.clone().unwrap_or_else(|| pin_label(&path));
        rows.push(PinRow {
            label,
            detail: path,
            spec_index: index,
        });
    }
    rows
}

fn load_displays() -> Vec<(u32, String)> {
    let mut list = vec![(0, "跟随主显示器".to_string())];
    list.extend(
        unsafe { crate::geometry::displays() }
            .into_iter()
            .map(|d| (d.id, d.label)),
    );
    list
}

unsafe fn notify(state: &SettingsState, message: u32) {
    if !state.dock_hwnd.is_invalid() {
        let _ = PostMessageW(state.dock_hwnd, message, WPARAM(0), LPARAM(0));
    }
}

unsafe fn send_preview(state: &SettingsState, settings: Settings) {
    if !state.dock_hwnd.is_invalid() {
        SendMessageW(
            state.dock_hwnd,
            crate::preferences::WM_PREVIEW_SETTINGS,
            WPARAM(0),
            LPARAM(Box::into_raw(Box::new(settings)) as isize),
        );
    }
}

unsafe fn monitor_work_area(dock_hwnd: HWND) -> (i32, i32, i32, i32) {
    let monitor = MonitorFromWindow(dock_hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut info).as_bool() {
        let w = info.rcWork.right - info.rcWork.left;
        let h = info.rcWork.bottom - info.rcWork.top;
        (info.rcWork.left, info.rcWork.top, w, h)
    } else {
        (
            0,
            0,
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN),
        )
    }
}

pub unsafe fn close() {
    let value = SETTINGS_HWND.load(Ordering::Relaxed);
    if value != 0 {
        let hwnd = HWND(value as *mut c_void);
        if IsWindow(hwnd).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
}

pub unsafe fn open(dock_hwnd: HWND) {
    let existing = SETTINGS_HWND.load(Ordering::Relaxed);
    if existing != 0 {
        let hwnd = HWND(existing as *mut c_void);
        if IsWindow(hwnd).as_bool() {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            sync_theme(settings::load().theme);
            let _ = SetForegroundWindow(hwnd);
            return;
        }
    }

    let instance: HINSTANCE = match GetModuleHandleW(None) {
        Ok(module) => module.into(),
        Err(_) => return,
    };
    let class_name = w!("FeatherDockSettings");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassExW(&wc);

    let (area_x, area_y, available_w, available_h) = monitor_work_area(dock_hwnd);
    let dpi = ((GetDpiForWindow(dock_hwnd).max(96) as f32) / 96.0)
        .min((available_w - WORK_MARGIN * 2).max(320) as f32 / WIN_W)
        .min((available_h - WORK_MARGIN * 2).max(300) as f32 / WIN_H);
    let win_w = (WIN_W * dpi).round() as i32;
    let win_h = (WIN_H * dpi).round() as i32;
    let x = area_x + (available_w - win_w) / 2;
    let y = area_y + (available_h - win_h) / 2;

    let Ok(hwnd) = CreateWindowExW(
        WS_EX_NOREDIRECTIONBITMAP,
        class_name,
        w!("FeatherDock 系统设置"),
        WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX,
        x,
        y,
        win_w,
        win_h,
        None,
        None,
        instance,
        None,
    ) else {
        return;
    };

    let current = settings::load();
    let shared = crate::dock_shared_gpu(dock_hwnd);
    let glass = match Glass::new(
        hwnd,
        win_w as u32,
        win_h as u32,
        shared.as_ref().map(|(d3d, d2d)| (d3d, d2d)),
        true,
    ) {
        Ok(glass) => glass,
        Err(error) => {
            error_log::write("设置窗口 GPU 初始化失败", &error);
            let _ = DestroyWindow(hwnd);
            return;
        }
    };

    let Ok(brush) = glass
        .dc()
        .CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)
    else {
        let _ = DestroyWindow(hwnd);
        return;
    };
    let Ok(dwrite) = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) else {
        let _ = DestroyWindow(hwnd);
        return;
    };
    let make = |size, weight, align| text_format(&dwrite, size * dpi, weight, align);
    let (
        Ok(badge_icons),
        Ok(title_fmt),
        Ok(section_fmt),
        Ok(label_fmt),
        Ok(label_bold_fmt),
        Ok(small_fmt),
        Ok(center_fmt),
        Ok(center_regular_fmt),
        Ok(right_fmt),
    ) = (
        crate::panel_chrome::icon_format(&dwrite, 12.0 * dpi),
        make(
            FONT_TITLE,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        ),
        make(
            FONT_CAPTION,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        ),
        make(
            FONT_BODY,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        ),
        make(
            FONT_BODY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        ),
        make(
            FONT_CAPTION,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        ),
        make(
            FONT_CAPTION,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        ),
        make(
            FONT_CAPTION,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        ),
        make(
            FONT_CAPTION,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        ),
    )
    else {
        let _ = DestroyWindow(hwnd);
        return;
    };

    let state = Box::new(SettingsState {
        dock_hwnd,
        settings: current,
        layout_draft: current,
        layout_previewed: false,
        layout_notice: None,
        autostart_on: autostart::is_enabled(),
        displays: load_displays(),
        pins: load_pins(),
        tab: SettingsTab::General,
        scroll: 0.0,
        max_scroll: 0.0,
        dpi,
        width: win_w as f32,
        height: win_h as f32,
        glass,
        brush,
        badge_icons,
        title_fmt,
        section_fmt,
        label_fmt,
        label_bold_fmt,
        small_fmt,
        center_fmt,
        center_regular_fmt,
        right_fmt,
        hovered: HitAction::None,
        pressed: HitAction::None,
        tracking_leave: false,
        active_slider: None,
        hits: Vec::new(),
    });
    let ptr = Box::into_raw(state);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
    SETTINGS_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    render(hwnd, &mut *ptr);

    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
}

fn slider_bounds(id: SliderId) -> (u32, u32, u32) {
    match id {
        SliderId::IconSize => (24, 80, 2),
        SliderId::Magnification => (100, 220, 5),
        SliderId::BottomGap => (0, 32, 2),
        SliderId::Opacity => (10, 100, 2),
        SliderId::PreviewDelay => (0, 1500, 50),
    }
}

fn slider_value(draft: &Settings, id: SliderId) -> u32 {
    match id {
        SliderId::IconSize => draft.layout.icon_size,
        SliderId::Magnification => draft.layout.magnification,
        SliderId::BottomGap => draft.layout.bottom_gap,
        SliderId::Opacity => draft.layout.opacity,
        SliderId::PreviewDelay => draft.layout.preview_delay_ms,
    }
}

fn set_slider_value(draft: &mut Settings, id: SliderId, value: u32) {
    let (min, max, _) = slider_bounds(id);
    let clamped = value.clamp(min, max);
    match id {
        SliderId::IconSize => draft.layout.icon_size = clamped,
        SliderId::Magnification => draft.layout.magnification = clamped,
        SliderId::BottomGap => draft.layout.bottom_gap = clamped,
        SliderId::Opacity => draft.layout.opacity = clamped,
        SliderId::PreviewDelay => draft.layout.preview_delay_ms = clamped,
    }
}

fn slider_fraction_to_value(id: SliderId, frac: f32) -> u32 {
    let (min, max, step) = slider_bounds(id);
    let raw = min as f32 + frac.clamp(0.0, 1.0) * (max - min) as f32;
    let snapped = ((raw - min as f32) / step as f32).round() as u32 * step + min;
    snapped.clamp(min, max)
}

fn tab_badge_rgb(tab: SettingsTab, pal: &PanelPalette) -> (f32, f32, f32) {
    match tab {
        SettingsTab::General => pal.muted_rgb,
        SettingsTab::Appearance => pal.blue,
        SettingsTab::Layout => pal.indigo,
        SettingsTab::Pins => pal.orange,
        SettingsTab::Agent => pal.teal,
    }
}

fn content_bg_rgb(pal: &PanelPalette) -> (f32, f32, f32) {
    if pal.is_light {
        rgb8(245, 245, 247)
    } else if pal.shell_rgb.0 < 0.02 {
        (0.0, 0.0, 0.0)
    } else {
        rgb8(28, 29, 34)
    }
}

fn card_bg_rgb(pal: &PanelPalette) -> (f32, f32, f32) {
    if pal.is_light {
        (1.0, 1.0, 1.0)
    } else if pal.shell_rgb.0 < 0.02 {
        rgb8(18, 18, 18)
    } else {
        rgb8(42, 44, 51)
    }
}

fn in_rect(rc: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
}

unsafe fn draw_text(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    text: &str,
    fmt: &IDWriteTextFormat,
    rc: D2D_RECT_F,
    color: D2D1_COLOR_F,
) {
    if rc.right <= rc.left || rc.bottom <= rc.top {
        return;
    }
    brush.SetColor(&color);
    dc.DrawText(
        &wide_vec(text),
        fmt,
        &rc,
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
}

unsafe fn render(hwnd: HWND, state: &mut SettingsState) {
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    let pal = state.settings.effective_theme().panel_palette();
    let frosted = pal.uses_backdrop && state.glass.has_backdrop();
    let _ = state.glass.update_backdrop(
        (0.0, 0.0, state.width, state.height),
        pal.radius * dpi,
        if frosted { 1.0 } else { 0.0 },
    );

    let dc = state.glass.dc();
    let brush = &state.brush;
    dc.BeginDraw();
    dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

    draw_glass_shell(dc, brush, state.width, state.height, dpi, &pal, frosted);

    let sidebar_w = s(SIDEBAR_W);
    let radius = (pal.radius * dpi).min(state.width.min(state.height) * 0.5);
    let content_bg = content_bg_rgb(&pal);
    dc.PushAxisAlignedClip(
        &rect(sidebar_w, 0.0, state.width, state.height),
        D2D1_ANTIALIAS_MODE_ALIASED,
    );
    fill_round(
        dc,
        brush,
        rect(
            sidebar_w - radius,
            0.5 * dpi,
            state.width - 0.5 * dpi,
            state.height - 0.5 * dpi,
        ),
        radius,
        color_alpha(content_bg, 1.0),
    );
    dc.PopAxisAlignedClip();

    // Vertical sidebar separator
    brush.SetColor(&color_alpha(pal.divider_rgb, pal.divider_alpha));
    dc.FillRectangle(
        &rect(
            sidebar_w,
            0.5 * dpi,
            sidebar_w + dpi.max(1.0),
            state.height - 0.5 * dpi,
        ),
        brush,
    );

    let mut hits = Vec::with_capacity(state.hits.len());
    let ink = color_alpha(pal.text_rgb, 1.0);
    let muted = color_alpha(pal.muted_rgb, 1.0);

    // --- Traffic lights (macOS window controls) ---
    let light_y = s(22.0);
    let light_r = s(6.2);
    let close_rc = rect(s(14.0), s(12.0), s(30.0), s(32.0));
    let min_rc = rect(s(34.0), s(12.0), s(50.0), s(32.0));
    hits.push(HitZone {
        rect: close_rc,
        action: HitAction::CloseWindow,
        scrollable: false,
    });
    hits.push(HitZone {
        rect: min_rc,
        action: HitAction::MinimizeWindow,
        scrollable: false,
    });

    let close_rgb = if state.hovered == HitAction::CloseWindow {
        rgb8(255, 59, 48)
    } else {
        rgb8(255, 95, 86)
    };
    let min_rgb = if state.hovered == HitAction::MinimizeWindow {
        rgb8(229, 164, 23)
    } else {
        rgb8(255, 189, 46)
    };
    for (cx, rgb_val) in [
        (s(22.0), close_rgb),
        (s(42.0), min_rgb),
        (s(62.0), rgb8(40, 200, 64)),
    ] {
        brush.SetColor(&color_alpha(rgb_val, if cx > s(55.0) { 0.45 } else { 1.0 }));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: light_y },
                radiusX: light_r,
                radiusY: light_r,
            },
            brush,
        );
    }
    if state.hovered == HitAction::CloseWindow {
        draw_text(
            dc,
            brush,
            "×",
            &state.center_fmt,
            close_rc,
            rgba(0.28, 0.0, 0.0, 0.9),
        );
    } else if state.hovered == HitAction::MinimizeWindow {
        draw_text(
            dc,
            brush,
            "−",
            &state.center_fmt,
            min_rc,
            rgba(0.32, 0.20, 0.0, 0.9),
        );
    }

    // Sidebar title
    draw_text(
        dc,
        brush,
        "FeatherDock",
        &state.section_fmt,
        rect(s(16.0), s(40.0), sidebar_w - s(12.0), s(62.0)),
        muted,
    );

    // Sidebar tabs
    for (idx, tab) in SettingsTab::ALL.iter().enumerate() {
        let top = s(68.0) + idx as f32 * s(38.0);
        let rc = rect(s(10.0), top, sidebar_w - s(10.0), top + s(32.0));
        let active = state.tab == *tab;
        let hovered = state.hovered == HitAction::SelectTab(*tab);
        if active {
            fill_round(dc, brush, rc, s(8.0), color_alpha(pal.selection_rgb, 0.96));
        } else if hovered {
            fill_round(
                dc,
                brush,
                rc,
                s(8.0),
                color_alpha(pal.module_hover_rgb, pal.module_hover_alpha * 1.4),
            );
        }
        let badge_rc = rect(
            rc.left + s(7.0),
            rc.top + s(5.0),
            rc.left + s(29.0),
            rc.bottom - s(5.0),
        );
        let badge_rgb = tab_badge_rgb(*tab, &pal);
        fill_round(
            dc,
            brush,
            badge_rc,
            s(6.0),
            if active {
                color_alpha(pal.selection_text_rgb, 0.24)
            } else {
                color_alpha(badge_rgb, 0.92)
            },
        );
        draw_text(
            dc,
            brush,
            tab.icon(),
            &state.badge_icons,
            badge_rc,
            rgba(1.0, 1.0, 1.0, 0.98),
        );
        draw_text(
            dc,
            brush,
            tab.title(),
            if active {
                &state.label_bold_fmt
            } else {
                &state.label_fmt
            },
            rect(
                badge_rc.right + s(9.0),
                rc.top,
                rc.right - s(6.0),
                rc.bottom,
            ),
            if active {
                color_alpha(pal.selection_text_rgb, 1.0)
            } else {
                ink
            },
        );
        hits.push(HitZone {
            rect: rc,
            action: HitAction::SelectTab(*tab),
            scrollable: false,
        });
    }

    // --- Right header ---
    let cl = sidebar_w + s(PAD);
    let cr = state.width - s(PAD);
    let header_rc = rect(cl, s(8.0), cr, s(HEADER_H));
    draw_text(
        dc,
        brush,
        state.tab.title(),
        &state.title_fmt,
        header_rc,
        ink,
    );
    draw_hairline(
        dc,
        brush,
        (sidebar_w, state.width),
        s(HEADER_H),
        dpi,
        &pal,
        1.0,
    );

    // Drag zone covers top header across both panes (traffic lights & tabs sit before it in reverse hit-order)
    hits.push(HitZone {
        rect: rect(s(74.0), 0.0, state.width, s(HEADER_H)),
        action: HitAction::DragWindow,
        scrollable: false,
    });

    // --- Scrollable page viewport ---
    let has_footer = matches!(state.tab, SettingsTab::Layout | SettingsTab::Pins);
    let footer_h = if has_footer { s(FOOTER_H) } else { s(10.0) };
    let view_top = s(HEADER_H);
    let view_bottom = state.height - footer_h;
    let view_h = (view_bottom - view_top).max(40.0);

    dc.PushAxisAlignedClip(
        &rect(sidebar_w + dpi, view_top, state.width, view_bottom),
        D2D1_ANTIALIAS_MODE_ALIASED,
    );
    let tx = windows::Foundation::Numerics::Matrix3x2 {
        M11: 1.0,
        M12: 0.0,
        M21: 0.0,
        M22: 1.0,
        M31: 0.0,
        M32: -state.scroll,
    };
    dc.SetTransform(&tx);

    let mut y = view_top + s(14.0);
    let card_bg = card_bg_rgb(&pal);
    match state.tab {
        SettingsTab::General => {
            y = paint_general_tab(state, &mut hits, &pal, card_bg, cl, cr, y);
        }
        SettingsTab::Appearance => {
            y = paint_appearance_tab(state, &mut hits, &pal, card_bg, cl, cr, y);
        }
        SettingsTab::Layout => {
            y = paint_layout_tab(state, &mut hits, &pal, card_bg, cl, cr, y);
        }
        SettingsTab::Pins => {
            y = paint_pins_tab(state, &mut hits, &pal, card_bg, cl, cr, y);
        }
        SettingsTab::Agent => {
            y = paint_agent_tab(state, &mut hits, &pal, card_bg, cl, cr, y);
        }
    }
    let content_h = (y + s(12.0) - view_top).max(0.0);
    let max_scroll = (content_h - view_h).max(0.0);
    let scroll = state.scroll.clamp(0.0, max_scroll);

    dc.SetTransform(&windows::Foundation::Numerics::Matrix3x2::identity());
    dc.PopAxisAlignedClip();

    // Slim scrollbar if page overflows
    if max_scroll > 0.5 {
        let frac = (view_h / (view_h + max_scroll)).clamp(0.12, 1.0);
        let thumb_h = view_h * frac;
        let thumb_y = view_top + (view_h - thumb_h) * (scroll / max_scroll);
        let sx = state.width - s(6.0);
        fill_round(
            dc,
            brush,
            rect(sx, thumb_y, sx + s(3.0), thumb_y + thumb_h),
            s(1.5),
            color_alpha(pal.muted_rgb, 0.32),
        );
    }

    // --- Fixed bottom bar for Layout or Pins ---
    if state.tab == SettingsTab::Layout {
        paint_layout_footer(state, &mut hits, &pal, cl, cr, view_bottom);
    } else if state.tab == SettingsTab::Pins {
        paint_pins_footer(state, &mut hits, &pal, cl, cr, view_bottom);
    }

    // Re-stroke outer hairline rim on top so split-pane edge stays razor sharp
    let half = 0.5 * dpi.max(1.0);
    stroke_round(
        dc,
        brush,
        rect(half, half, state.width - half, state.height - half),
        radius,
        dpi.max(1.0),
        color_alpha(pal.outer_border_rgb, pal.outer_border_alpha),
    );

    state.max_scroll = max_scroll;
    state.scroll = scroll;
    state.hits = hits;

    if let Err(error) = state.glass.present() {
        crate::glass::report_present_error(
            state.dock_hwnd,
            hwnd,
            "设置窗口 GPU 呈现失败",
            error,
            &RENDER_ERROR_POSTED,
        );
    }
}

unsafe fn paint_card_group(
    state: &SettingsState,
    pal: &PanelPalette,
    card_bg: (f32, f32, f32),
    cl: f32,
    cr: f32,
    top: f32,
    height: f32,
) {
    let dc = state.glass.dc();
    let brush = &state.brush;
    let r = 11.0 * state.dpi;
    let rc = rect(cl, top, cr, top + height);
    fill_round(dc, brush, rc, r, color_alpha(card_bg, 1.0));
    stroke_round(
        dc,
        brush,
        rc,
        r,
        state.dpi.max(1.0),
        color_alpha(pal.module_border_rgb, pal.module_border_alpha),
    );
}

unsafe fn paint_toggle_row(
    state: &SettingsState,
    hits: &mut Vec<HitZone>,
    pal: &PanelPalette,
    bounds: (f32, f32, f32),
    row: (&str, bool, HitAction, bool),
) -> f32 {
    let (cl, cr, top) = bounds;
    let (title, on, action, divider) = row;
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    let row_rc = rect(cl, top, cr, top + s(ROW_H));
    if state.hovered == action {
        fill_round(
            state.glass.dc(),
            &state.brush,
            rect(
                row_rc.left + s(4.0),
                row_rc.top + s(3.0),
                row_rc.right - s(4.0),
                row_rc.bottom - s(3.0),
            ),
            s(7.0),
            color_alpha(pal.module_hover_rgb, pal.module_hover_alpha),
        );
    }
    let sw_w = s(36.0);
    let sw_h = s(20.0);
    let sw_top = top + (s(ROW_H) - sw_h) * 0.5;
    let sw_rc = rect(cr - s(14.0) - sw_w, sw_top, cr - s(14.0), sw_top + sw_h);
    draw_text(
        state.glass.dc(),
        &state.brush,
        title,
        &state.label_fmt,
        rect(cl + s(14.0), top, sw_rc.left - s(10.0), top + s(ROW_H)),
        color_alpha(pal.text_rgb, 1.0),
    );
    draw_toggle_switch(
        state.glass.dc(),
        &state.brush,
        sw_rc,
        on,
        dpi,
        pal.accent_rgb,
        pal,
    );
    if divider {
        draw_hairline(
            state.glass.dc(),
            &state.brush,
            (cl + s(14.0), cr - s(14.0)),
            row_rc.bottom,
            dpi,
            pal,
            0.85,
        );
    }
    hits.push(HitZone {
        rect: row_rc,
        action,
        scrollable: true,
    });
    row_rc.bottom
}

unsafe fn paint_segmented_control<T: Copy + Eq>(
    state: &SettingsState,
    hits: &mut Vec<HitZone>,
    pal: &PanelPalette,
    bounds: (f32, f32, f32),
    options: &[(T, &str, HitAction)],
    current: T,
) -> f32 {
    let (cl, cr, top) = bounds;
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    let track = rect(cl + s(12.0), top + s(7.0), cr - s(12.0), top + s(39.0));
    fill_round(
        state.glass.dc(),
        &state.brush,
        track,
        s(8.0),
        color_alpha(pal.input_rgb, pal.input_alpha * 1.25),
    );
    let count = options.len().max(1) as f32;
    let inner_pad = s(2.5);
    let seg_w = (track.right - track.left - inner_pad * 2.0) / count;
    for (idx, (val, label, action)) in options.iter().enumerate() {
        let seg = rect(
            track.left + inner_pad + idx as f32 * seg_w,
            track.top + inner_pad,
            track.left + inner_pad + (idx + 1) as f32 * seg_w,
            track.bottom - inner_pad,
        );
        let active = *val == current;
        if active {
            fill_round(
                state.glass.dc(),
                &state.brush,
                seg,
                s(6.5),
                color_alpha(pal.selection_rgb, 0.96),
            );
        } else if state.hovered == *action {
            fill_round(
                state.glass.dc(),
                &state.brush,
                seg,
                s(6.5),
                color_alpha(pal.module_hover_rgb, pal.module_hover_alpha * 1.5),
            );
        }
        draw_text(
            state.glass.dc(),
            &state.brush,
            label,
            if active {
                &state.center_fmt
            } else {
                &state.center_regular_fmt
            },
            rect(seg.left + s(6.0), seg.top, seg.right - s(6.0), seg.bottom),
            if active {
                color_alpha(pal.selection_text_rgb, 1.0)
            } else {
                color_alpha(pal.text_rgb, 0.90)
            },
        );
        hits.push(HitZone {
            rect: seg,
            action: *action,
            scrollable: true,
        });
    }
    track.bottom + s(7.0)
}

unsafe fn paint_general_tab(
    state: &SettingsState,
    hits: &mut Vec<HitZone>,
    pal: &PanelPalette,
    card_bg: (f32, f32, f32),
    cl: f32,
    cr: f32,
    mut y: f32,
) -> f32 {
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    draw_text(
        state.glass.dc(),
        &state.brush,
        "系统任务栏",
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);
    paint_card_group(state, pal, card_bg, cl, cr, y, s(46.0));
    y = paint_segmented_control(
        state,
        hits,
        pal,
        (cl, cr, y),
        &[
            (
                TaskbarMode::Show,
                "保留任务栏",
                HitAction::SetTaskbarMode(TaskbarMode::Show),
            ),
            (
                TaskbarMode::AutoHide,
                "自动隐藏",
                HitAction::SetTaskbarMode(TaskbarMode::AutoHide),
            ),
            (
                TaskbarMode::Hidden,
                "完全隐藏",
                HitAction::SetTaskbarMode(TaskbarMode::Hidden),
            ),
        ],
        state.settings.taskbar_mode,
    );
    y += s(CARD_GAP);

    draw_text(
        state.glass.dc(),
        &state.brush,
        "Dock 显示与避让",
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);
    paint_card_group(state, pal, card_bg, cl, cr, y, s(46.0 + ROW_H * 3.0));
    y = paint_segmented_control(
        state,
        hits,
        pal,
        (cl, cr, y),
        &[
            (
                DockMode::Always,
                "常驻屏幕底部",
                HitAction::SetDockMode(DockMode::Always),
            ),
            (
                DockMode::AutoHide,
                "自动隐藏（底部唤出）",
                HitAction::SetDockMode(DockMode::AutoHide),
            ),
        ],
        state.settings.dock_mode,
    );
    draw_hairline(
        state.glass.dc(),
        &state.brush,
        (cl + s(14.0), cr - s(14.0)),
        y,
        dpi,
        pal,
        0.85,
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "出现全屏应用时自动隐藏",
            state.settings.hide_on_fullscreen,
            HitAction::ToggleHideFullscreen,
            true,
        ),
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "出现最大化窗口时收起到边缘",
            state.settings.hide_on_maximized,
            HitAction::ToggleHideMaximized,
            true,
        ),
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "仅在窗口重叠时自动避让",
            state.settings.intellihide,
            HitAction::ToggleIntellihide,
            false,
        ),
    );
    y += s(CARD_GAP);

    draw_text(
        state.glass.dc(),
        &state.brush,
        "桌面与启动",
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);
    paint_card_group(state, pal, card_bg, cl, cr, y, s(ROW_H * 4.0));
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "启用程序抽屉（应用网格按钮）",
            state.settings.drawer_enabled,
            HitAction::ToggleDrawerEnabled,
            true,
        ),
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "隐藏 Windows 桌面图标（退出自动恢复）",
            state.settings.hide_desktop_icons,
            HitAction::ToggleHideDesktopIcons,
            true,
        ),
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "在 Dock 右侧显示废纸篓",
            state.settings.trash_enabled,
            HitAction::ToggleTrashEnabled,
            true,
        ),
    );
    paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "开机自动启动 FeatherDock",
            state.autostart_on,
            HitAction::ToggleAutostart,
            false,
        ),
    )
}

unsafe fn paint_appearance_tab(
    state: &SettingsState,
    hits: &mut Vec<HitZone>,
    pal: &PanelPalette,
    card_bg: (f32, f32, f32),
    cl: f32,
    cr: f32,
    mut y: f32,
) -> f32 {
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    draw_text(
        state.glass.dc(),
        &state.brush,
        "主题配色",
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);

    let cols = 3usize;
    let gap = s(10.0);
    let tile_w = ((cr - cl - s(24.0) - gap * (cols as f32 - 1.0)) / cols as f32).floor();
    let tile_h = s(64.0);
    let grid_h = s(12.0) * 2.0 + tile_h * 2.0 + gap;
    paint_card_group(state, pal, card_bg, cl, cr, y, grid_h);

    for (idx, preset) in ThemePreset::ALL.iter().enumerate() {
        let row = idx / cols;
        let col = idx % cols;
        let left = cl + s(12.0) + col as f32 * (tile_w + gap);
        let top = y + s(12.0) + row as f32 * (tile_h + gap);
        let rc = rect(left, top, left + tile_w, top + tile_h);
        let active = state.settings.theme == *preset;
        let action = HitAction::SelectTheme(*preset);
        let p_pal = preset.panel_palette();
        fill_round(
            state.glass.dc(),
            &state.brush,
            rc,
            s(9.0),
            color_alpha(p_pal.shell_rgb, 0.98),
        );
        stroke_round(
            state.glass.dc(),
            &state.brush,
            rc,
            s(9.0),
            if active { s(2.2) } else { state.dpi.max(1.0) },
            if active {
                color_alpha(pal.selection_rgb, 1.0)
            } else {
                color_alpha(p_pal.outer_border_rgb, p_pal.outer_border_alpha.max(0.18))
            },
        );
        // Mini pill + accent dot inside swatch
        let pill = rect(
            rc.left + s(10.0),
            rc.top + s(11.0),
            rc.right - s(10.0),
            rc.top + s(29.0),
        );
        fill_round(
            state.glass.dc(),
            &state.brush,
            pill,
            s(7.0),
            color_alpha(p_pal.module_rgb, p_pal.module_alpha.max(0.22)),
        );
        for d in 0..3 {
            let dot_rgb = match d {
                0 => p_pal.blue,
                1 => p_pal.accent_rgb,
                _ => p_pal.orange,
            };
            state.brush.SetColor(&color_alpha(dot_rgb, 0.95));
            state.glass.dc().FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: pill.left + s(12.0) + d as f32 * s(14.0),
                        y: (pill.top + pill.bottom) * 0.5,
                    },
                    radiusX: s(3.8),
                    radiusY: s(3.8),
                },
                &state.brush,
            );
        }
        draw_text(
            state.glass.dc(),
            &state.brush,
            preset.label(),
            if active {
                &state.center_fmt
            } else {
                &state.center_regular_fmt
            },
            rect(
                rc.left + s(6.0),
                rc.top + s(34.0),
                rc.right - s(6.0),
                rc.bottom - s(4.0),
            ),
            color_alpha(p_pal.text_rgb, 1.0),
        );
        hits.push(HitZone {
            rect: rc,
            action,
            scrollable: true,
        });
    }
    y += grid_h + s(CARD_GAP);

    draw_text(
        state.glass.dc(),
        &state.brush,
        "Dock 形态样式",
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);
    let style_h = s(52.0);
    let style_grid_h = s(12.0) * 2.0 + style_h * 2.0 + gap;
    paint_card_group(state, pal, card_bg, cl, cr, y, style_grid_h);

    for (idx, dock_style) in DockStyle::ALL.iter().enumerate() {
        let row = idx / cols;
        let col = idx % cols;
        let left = cl + s(12.0) + col as f32 * (tile_w + gap);
        let top = y + s(12.0) + row as f32 * (style_h + gap);
        let rc = rect(left, top, left + tile_w, top + style_h);
        let active = state.settings.dock_style == *dock_style;
        let action = HitAction::SelectDockStyle(*dock_style);
        let hovered = state.hovered == action;
        draw_module_card(
            state.glass.dc(),
            &state.brush,
            rc,
            s(8.0),
            state.dpi,
            pal,
            hovered,
            active.then_some(pal.selection_rgb),
        );
        if active {
            stroke_round(
                state.glass.dc(),
                &state.brush,
                rc,
                s(8.0),
                s(1.8),
                color_alpha(pal.selection_rgb, 1.0),
            );
        }
        // Mini glyph representation of dock style
        let preview = rect(
            rc.left + s(16.0),
            rc.top + s(10.0),
            rc.right - s(16.0),
            rc.top + s(22.0),
        );
        match dock_style {
            DockStyle::Pill => fill_round(
                state.glass.dc(),
                &state.brush,
                preview,
                s(6.0),
                color_alpha(pal.accent_rgb, 0.45),
            ),
            DockStyle::Hairline => draw_hairline(
                state.glass.dc(),
                &state.brush,
                (preview.left, preview.right),
                preview.top + s(2.0),
                dpi,
                pal,
                1.8,
            ),
            DockStyle::Islands => {
                let mid = (preview.left + preview.right) * 0.5;
                fill_round(
                    state.glass.dc(),
                    &state.brush,
                    rect(preview.left, preview.top, mid - s(3.0), preview.bottom),
                    s(4.0),
                    color_alpha(pal.accent_rgb, 0.45),
                );
                fill_round(
                    state.glass.dc(),
                    &state.brush,
                    rect(mid + s(3.0), preview.top, preview.right, preview.bottom),
                    s(4.0),
                    color_alpha(pal.teal, 0.55),
                );
            }
            DockStyle::Shelf => fill_round(
                state.glass.dc(),
                &state.brush,
                rect(
                    preview.left - s(4.0),
                    preview.top + s(3.0),
                    preview.right + s(4.0),
                    preview.bottom + s(2.0),
                ),
                s(3.0),
                color_alpha(pal.accent_rgb, 0.40),
            ),
            DockStyle::Tiles => {
                let tw = (preview.right - preview.left - s(8.0)) / 3.0;
                for k in 0..3 {
                    let tl = preview.left + k as f32 * (tw + s(4.0));
                    fill_round(
                        state.glass.dc(),
                        &state.brush,
                        rect(tl, preview.top, tl + tw, preview.bottom),
                        s(3.0),
                        color_alpha(pal.accent_rgb, 0.48),
                    );
                }
            }
            DockStyle::Fluent => fill_round(
                state.glass.dc(),
                &state.brush,
                preview,
                s(3.0),
                color_alpha(pal.muted_rgb, 0.45),
            ),
        }
        draw_text(
            state.glass.dc(),
            &state.brush,
            dock_style.label(),
            if active {
                &state.center_fmt
            } else {
                &state.center_regular_fmt
            },
            rect(
                rc.left + s(6.0),
                rc.top + s(25.0),
                rc.right - s(6.0),
                rc.bottom - s(4.0),
            ),
            if active {
                color_alpha(pal.accent_rgb, 1.0)
            } else {
                color_alpha(pal.text_rgb, 1.0)
            },
        );
        hits.push(HitZone {
            rect: rc,
            action,
            scrollable: true,
        });
    }
    y += style_grid_h + s(CARD_GAP);

    draw_text(
        state.glass.dc(),
        &state.brush,
        "质感与动画",
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);
    paint_card_group(state, pal, card_bg, cl, cr, y, s(ROW_H * 4.0));
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "跟随 Windows 系统深浅色",
            state.settings.follow_system,
            HitAction::ToggleFollowSystem,
            true,
        ),
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "统一 macOS 圆角方砖图标底板",
            state.settings.uniform_icon_tiles,
            HitAction::ToggleUniformTiles,
            true,
        ),
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "应用打开弹跳与 Genie 最小化动画",
            state.settings.launch_animation,
            HitAction::ToggleLaunchAnimation,
            true,
        ),
    );
    paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "减少动画（开启后直接切显弹层与窗口）",
            state.settings.layout.reduce_motion,
            HitAction::ToggleReduceMotion,
            false,
        ),
    )
}

unsafe fn paint_layout_tab(
    state: &SettingsState,
    hits: &mut Vec<HitZone>,
    pal: &PanelPalette,
    card_bg: (f32, f32, f32),
    cl: f32,
    cr: f32,
    mut y: f32,
) -> f32 {
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    draw_text(
        state.glass.dc(),
        &state.brush,
        "尺寸与动效参数",
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);
    let sliders = [
        (SliderId::IconSize, "图标大小", "px"),
        (SliderId::Magnification, "悬停放大", "%"),
        (SliderId::BottomGap, "底部距离", "px"),
        (SliderId::Opacity, "玻璃底色不透明度", "%"),
        (SliderId::PreviewDelay, "窗口预览延迟", "ms"),
    ];
    let slider_row_h = s(46.0);
    paint_card_group(
        state,
        pal,
        card_bg,
        cl,
        cr,
        y,
        slider_row_h * sliders.len() as f32,
    );

    for (idx, (id, label, unit)) in sliders.iter().enumerate() {
        let top = y + idx as f32 * slider_row_h;
        let val = slider_value(&state.layout_draft, *id);
        let (min, max, _) = slider_bounds(*id);
        let frac = (val - min) as f32 / (max - min).max(1) as f32;
        draw_text(
            state.glass.dc(),
            &state.brush,
            label,
            &state.label_fmt,
            rect(cl + s(14.0), top, cl + s(156.0), top + slider_row_h),
            color_alpha(pal.text_rgb, 1.0),
        );
        let val_rc = rect(cr - s(64.0), top, cr - s(14.0), top + slider_row_h);
        draw_text(
            state.glass.dc(),
            &state.brush,
            &format!("{val} {unit}"),
            &state.right_fmt,
            val_rc,
            color_alpha(pal.muted_rgb, 1.0),
        );
        let bar = rect(
            cl + s(162.0),
            top + (slider_row_h - s(16.0)) * 0.5,
            val_rc.left - s(10.0),
            top + (slider_row_h + s(16.0)) * 0.5,
        );
        draw_macos_slider(
            state.glass.dc(),
            &state.brush,
            bar,
            frac,
            state.dpi,
            pal,
            1.0,
        );
        hits.push(HitZone {
            rect: rect(
                bar.left - s(6.0),
                top,
                bar.right + s(6.0),
                top + slider_row_h,
            ),
            action: HitAction::DragSlider(*id),
            scrollable: true,
        });
        if idx + 1 < sliders.len() {
            draw_hairline(
                state.glass.dc(),
                &state.brush,
                (cl + s(14.0), cr - s(14.0)),
                top + slider_row_h,
                dpi,
                pal,
                0.85,
            );
        }
    }
    y += slider_row_h * sliders.len() as f32 + s(CARD_GAP);

    draw_text(
        state.glass.dc(),
        &state.brush,
        "显示屏幕与 Spotlight 快捷键",
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);
    paint_card_group(state, pal, card_bg, cl, cr, y, s(ROW_H + 46.0));

    let mon_rc = rect(cl, y, cr, y + s(ROW_H));
    if state.hovered == HitAction::CycleMonitor {
        fill_round(
            state.glass.dc(),
            &state.brush,
            rect(
                mon_rc.left + s(4.0),
                mon_rc.top + s(3.0),
                mon_rc.right - s(4.0),
                mon_rc.bottom - s(3.0),
            ),
            s(7.0),
            color_alpha(pal.module_hover_rgb, pal.module_hover_alpha),
        );
    }
    let mon_label = state
        .displays
        .iter()
        .find(|(id, _)| *id == state.layout_draft.monitor)
        .map(|(_, label)| label.as_str())
        .unwrap_or("自定义屏幕");
    draw_text(
        state.glass.dc(),
        &state.brush,
        "Dock 所在屏幕",
        &state.label_fmt,
        rect(cl + s(14.0), y, cl + s(160.0), y + s(ROW_H)),
        color_alpha(pal.text_rgb, 1.0),
    );
    draw_text(
        state.glass.dc(),
        &state.brush,
        &format!("{mon_label}  ›"),
        &state.right_fmt,
        rect(cl + s(164.0), y, cr - s(14.0), y + s(ROW_H)),
        color_alpha(pal.accent_rgb, 1.0),
    );
    hits.push(HitZone {
        rect: mon_rc,
        action: HitAction::CycleMonitor,
        scrollable: true,
    });
    y += s(ROW_H);
    draw_hairline(
        state.glass.dc(),
        &state.brush,
        (cl + s(14.0), cr - s(14.0)),
        y,
        dpi,
        pal,
        0.85,
    );
    y = paint_segmented_control(
        state,
        hits,
        pal,
        (cl, cr, y),
        &[
            (0, "禁用", HitAction::SetSearchHotkey(0)),
            (1, "Ctrl+Alt+Space", HitAction::SetSearchHotkey(1)),
            (2, "Alt+Space", HitAction::SetSearchHotkey(2)),
            (3, "Ctrl+Alt+Q", HitAction::SetSearchHotkey(3)),
        ],
        state.layout_draft.search_hotkey,
    );
    y
}

unsafe fn paint_layout_footer(
    state: &SettingsState,
    hits: &mut Vec<HitZone>,
    pal: &PanelPalette,
    cl: f32,
    cr: f32,
    top: f32,
) {
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    draw_hairline(
        state.glass.dc(),
        &state.brush,
        (cl - s(PAD), cr + s(PAD)),
        top,
        dpi,
        pal,
        1.0,
    );
    let btn_h = s(28.0);
    let btn_y = top + (s(FOOTER_H) - btn_h) * 0.5;
    let status = if hotkey_conflict() {
        "快捷键已被占用，请更换"
    } else if let Some(msg) = state.layout_notice.as_deref() {
        msg
    } else if state.layout_previewed {
        "正在预览；取消可恢复原布局"
    } else {
        "调整后可先预览再保存"
    };
    let status_color = if hotkey_conflict() {
        color_alpha(pal.red, 1.0)
    } else {
        color_alpha(pal.muted_rgb, 1.0)
    };
    let save_w = s(56.0);
    let cancel_w = s(56.0);
    let preview_w = s(56.0);
    let reset_w = s(72.0);
    let gap = s(6.0);
    let save_rc = rect(cr - save_w, btn_y, cr, btn_y + btn_h);
    let cancel_rc = rect(
        save_rc.left - gap - cancel_w,
        btn_y,
        save_rc.left - gap,
        btn_y + btn_h,
    );
    let preview_rc = rect(
        cancel_rc.left - gap - preview_w,
        btn_y,
        cancel_rc.left - gap,
        btn_y + btn_h,
    );
    let reset_rc = rect(
        preview_rc.left - gap - reset_w,
        btn_y,
        preview_rc.left - gap,
        btn_y + btn_h,
    );

    draw_text(
        state.glass.dc(),
        &state.brush,
        status,
        &state.small_fmt,
        rect(cl, btn_y, reset_rc.left - s(8.0), btn_y + btn_h),
        status_color,
    );
    for (rc, label, action, primary) in [
        (reset_rc, "恢复默认", HitAction::ResetLayoutDefaults, false),
        (preview_rc, "预览", HitAction::PreviewLayout, false),
        (cancel_rc, "取消", HitAction::CancelLayoutPreview, false),
        (save_rc, "保存", HitAction::SaveLayout, true),
    ] {
        let hot = state.hovered == action;
        fill_round(
            state.glass.dc(),
            &state.brush,
            rc,
            s(7.0),
            if primary {
                color_alpha(pal.selection_rgb, if hot { 0.86 } else { 1.0 })
            } else {
                color_alpha(
                    pal.badge_off_rgb,
                    if hot {
                        pal.badge_off_alpha * 1.8
                    } else {
                        pal.badge_off_alpha
                    },
                )
            },
        );
        draw_text(
            state.glass.dc(),
            &state.brush,
            label,
            &state.center_fmt,
            rc,
            if primary {
                color_alpha(pal.selection_text_rgb, 1.0)
            } else {
                color_alpha(pal.text_rgb, 1.0)
            },
        );
        hits.push(HitZone {
            rect: rc,
            action,
            scrollable: false,
        });
    }
}

unsafe fn paint_pins_tab(
    state: &SettingsState,
    hits: &mut Vec<HitZone>,
    pal: &PanelPalette,
    card_bg: (f32, f32, f32),
    cl: f32,
    cr: f32,
    mut y: f32,
) -> f32 {
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    draw_text(
        state.glass.dc(),
        &state.brush,
        &format!("Dock 左侧常驻应用（{} 项）", state.pins.len()),
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);

    if state.pins.is_empty() {
        paint_card_group(state, pal, card_bg, cl, cr, y, s(60.0));
        draw_text(
            state.glass.dc(),
            &state.brush,
            "暂无固定项，点击下方按钮添加应用或文件夹",
            &state.center_regular_fmt,
            rect(cl + s(16.0), y, cr - s(16.0), y + s(60.0)),
            color_alpha(pal.muted_rgb, 1.0),
        );
        return y + s(60.0);
    }

    let row_h = s(48.0);
    paint_card_group(
        state,
        pal,
        card_bg,
        cl,
        cr,
        y,
        row_h * state.pins.len() as f32,
    );
    for (idx, pin) in state.pins.iter().enumerate() {
        let top = y + idx as f32 * row_h;
        let rem_rc = rect(
            cr - s(62.0),
            top + s(11.0),
            cr - s(12.0),
            top + row_h - s(11.0),
        );
        let action = HitAction::RemovePin(idx);
        let hot = state.hovered == action;
        let mid = top + row_h * 0.5;
        draw_text(
            state.glass.dc(),
            &state.brush,
            &pin.label,
            &state.label_fmt,
            rect(
                cl + s(14.0),
                top + s(5.0),
                rem_rc.left - s(10.0),
                mid + s(2.0),
            ),
            color_alpha(pal.text_rgb, 1.0),
        );
        draw_text(
            state.glass.dc(),
            &state.brush,
            &pin.detail,
            &state.small_fmt,
            rect(
                cl + s(14.0),
                mid,
                rem_rc.left - s(10.0),
                top + row_h - s(5.0),
            ),
            color_alpha(pal.muted_rgb, 1.0),
        );
        fill_round(
            state.glass.dc(),
            &state.brush,
            rem_rc,
            s(6.0),
            color_alpha(pal.red, if hot { 0.22 } else { 0.12 }),
        );
        draw_text(
            state.glass.dc(),
            &state.brush,
            "移除",
            &state.center_fmt,
            rem_rc,
            color_alpha(pal.red, 1.0),
        );
        hits.push(HitZone {
            rect: rem_rc,
            action,
            scrollable: true,
        });
        if idx + 1 < state.pins.len() {
            draw_hairline(
                state.glass.dc(),
                &state.brush,
                (cl + s(14.0), cr - s(14.0)),
                top + row_h,
                dpi,
                pal,
                0.85,
            );
        }
    }
    y + row_h * state.pins.len() as f32
}

unsafe fn paint_pins_footer(
    state: &SettingsState,
    hits: &mut Vec<HitZone>,
    pal: &PanelPalette,
    cl: f32,
    cr: f32,
    top: f32,
) {
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    draw_hairline(
        state.glass.dc(),
        &state.brush,
        (cl - s(PAD), cr + s(PAD)),
        top,
        dpi,
        pal,
        1.0,
    );
    let btn_h = s(30.0);
    let btn_y = top + (s(FOOTER_H) - btn_h) * 0.5;
    let folder_rc = rect(cr - s(116.0), btn_y, cr, btn_y + btn_h);
    let file_rc = rect(
        folder_rc.left - s(10.0) - s(134.0),
        btn_y,
        folder_rc.left - s(10.0),
        btn_y + btn_h,
    );
    for (rc, label, action, primary) in [
        (file_rc, "+ 添加应用或文件…", HitAction::AddPinFile, true),
        (folder_rc, "+ 添加文件夹…", HitAction::AddPinFolder, false),
    ] {
        let hot = state.hovered == action;
        fill_round(
            state.glass.dc(),
            &state.brush,
            rc,
            s(7.5),
            if primary {
                color_alpha(pal.selection_rgb, if hot { 0.86 } else { 1.0 })
            } else {
                color_alpha(
                    pal.badge_off_rgb,
                    if hot {
                        pal.badge_off_alpha * 1.8
                    } else {
                        pal.badge_off_alpha
                    },
                )
            },
        );
        draw_text(
            state.glass.dc(),
            &state.brush,
            label,
            &state.center_fmt,
            rc,
            if primary {
                color_alpha(pal.selection_text_rgb, 1.0)
            } else {
                color_alpha(pal.text_rgb, 1.0)
            },
        );
        hits.push(HitZone {
            rect: rc,
            action,
            scrollable: false,
        });
    }
}

unsafe fn paint_agent_tab(
    state: &SettingsState,
    hits: &mut Vec<HitZone>,
    pal: &PanelPalette,
    card_bg: (f32, f32, f32),
    cl: f32,
    cr: f32,
    mut y: f32,
) -> f32 {
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    draw_text(
        state.glass.dc(),
        &state.brush,
        "Agent 专区与注意力提示",
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);
    paint_card_group(state, pal, card_bg, cl, cr, y, s(ROW_H * 5.0));
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "启用右侧 Agent 专区",
            state.settings.agent_zone_enabled,
            HitAction::ToggleAgentZone,
            true,
        ),
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "运行中薄荷流光（遵循减少动画）",
            state.settings.agent_shimmer,
            HitAction::ToggleAgentShimmer,
            true,
        ),
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "待确认（Waiting）轻弹提醒",
            state.settings.agent_bounce_waiting,
            HitAction::ToggleAgentBounce,
            true,
        ),
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "Track B 运行期间自动防止系统休眠",
            state.settings.agent_keep_awake,
            HitAction::ToggleAgentKeepAwake,
            true,
        ),
    );
    y = paint_toggle_row(
        state,
        hits,
        pal,
        (cl, cr, y),
        (
            "勿扰模式（静音弹跳与隐藏微光）",
            state.settings.do_not_disturb,
            HitAction::ToggleDoNotDisturb,
            false,
        ),
    );
    y += s(CARD_GAP);

    draw_text(
        state.glass.dc(),
        &state.brush,
        "空闲历史保留时长",
        &state.section_fmt,
        rect(cl + s(4.0), y, cr, y + s(20.0)),
        color_alpha(pal.muted_rgb, 1.0),
    );
    y += s(24.0);
    paint_card_group(state, pal, card_bg, cl, cr, y, s(46.0));
    paint_segmented_control(
        state,
        hits,
        pal,
        (cl, cr, y),
        &[
            (30, "30 分钟", HitAction::SetAgentHistory(30)),
            (60, "1 小时", HitAction::SetAgentHistory(60)),
            (360, "6 小时", HitAction::SetAgentHistory(360)),
            (1440, "24 小时", HitAction::SetAgentHistory(1440)),
            (0, "全部", HitAction::SetAgentHistory(0)),
        ],
        state.settings.agent_history_minutes,
    )
}

fn hit_at(state: &SettingsState, x: f32, y: f32) -> HitAction {
    let view_top = HEADER_H * state.dpi;
    let footer_h = if matches!(state.tab, SettingsTab::Layout | SettingsTab::Pins) {
        FOOTER_H * state.dpi
    } else {
        10.0 * state.dpi
    };
    let view_bottom = state.height - footer_h;
    for zone in state.hits.iter().rev() {
        let hit = if zone.scrollable {
            y >= view_top && y <= view_bottom && in_rect(&zone.rect, x, y + state.scroll)
        } else {
            in_rect(&zone.rect, x, y)
        };
        if hit {
            return zone.action;
        }
    }
    HitAction::None
}

unsafe fn persist_setting(hwnd: HWND, state: &mut SettingsState, previous: Settings, message: u32) {
    let restore_taskbar = previous.taskbar_mode != state.settings.taskbar_mode;
    let restore_desktop = previous.hide_desktop_icons != state.settings.hide_desktop_icons;
    match save_or_restore(&mut state.settings, previous, settings::save) {
        Ok(()) => {
            state.layout_draft =
                crate::preferences::merge_preview(state.settings, state.layout_draft);
            notify(state, message);
        }
        Err(error) => {
            if restore_taskbar {
                taskbar::apply(previous.taskbar_mode);
            }
            if restore_desktop {
                crate::desktop_icons::set_hidden(previous.hide_desktop_icons);
            }
            error_log::write("保存设置失败，已恢复原设置", &error);
            let text = wide_nul(&format!(
                "无法保存设置：{error}\n\n已恢复更改前的设置和系统状态。"
            ));
            let _ = MessageBoxW(
                hwnd,
                PCWSTR(text.as_ptr()),
                w!("FeatherDock 设置"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

unsafe fn revert_layout_preview_if_needed(state: &mut SettingsState) {
    if state.layout_previewed {
        state.layout_previewed = false;
        send_preview(state, state.settings);
    }
}

unsafe fn run_action(hwnd: HWND, state: &mut SettingsState, action: HitAction) {
    let previous = state.settings;
    match action {
        HitAction::None | HitAction::DragWindow | HitAction::DragSlider(_) => {}
        HitAction::CloseWindow => {
            let _ = DestroyWindow(hwnd);
        }
        HitAction::MinimizeWindow => {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
        HitAction::SelectTab(tab) => {
            if state.tab != tab {
                if state.tab == SettingsTab::Layout {
                    revert_layout_preview_if_needed(state);
                    state.layout_draft = state.settings;
                    state.layout_notice = None;
                }
                if tab == SettingsTab::Pins {
                    state.pins = load_pins();
                } else if tab == SettingsTab::Layout {
                    state.displays = load_displays();
                    state.layout_draft = state.settings;
                    state.layout_notice = None;
                }
                state.tab = tab;
                state.scroll = 0.0;
                render(hwnd, state);
            }
        }
        HitAction::SetTaskbarMode(mode) => {
            state.settings.taskbar_mode = mode;
            taskbar::apply(mode);
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::SetDockMode(mode) => {
            state.settings.dock_mode = mode;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleHideFullscreen => {
            state.settings.hide_on_fullscreen = !state.settings.hide_on_fullscreen;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleHideMaximized => {
            state.settings.hide_on_maximized = !state.settings.hide_on_maximized;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleIntellihide => {
            state.settings.intellihide = !state.settings.intellihide;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleDrawerEnabled => {
            state.settings.drawer_enabled = !state.settings.drawer_enabled;
            persist_setting(hwnd, state, previous, WM_PINS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleHideDesktopIcons => {
            state.settings.hide_desktop_icons = !state.settings.hide_desktop_icons;
            crate::desktop_icons::set_hidden(state.settings.hide_desktop_icons);
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleTrashEnabled => {
            state.settings.trash_enabled = !state.settings.trash_enabled;
            persist_setting(hwnd, state, previous, WM_PINS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleAutostart => {
            let next = !state.autostart_on;
            if let Err(error) = autostart::set(next) {
                error_log::write("设置页开机自启失败", &error);
            }
            state.autostart_on = autostart::is_enabled();
            render(hwnd, state);
        }
        HitAction::SelectTheme(theme) => {
            state.settings.theme = theme;
            if state.settings.follow_system && state.settings.effective_theme() != theme {
                state.settings.follow_system = false;
            }
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::SelectDockStyle(dock_style) => {
            state.settings.dock_style = dock_style;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleFollowSystem => {
            state.settings.follow_system = !state.settings.follow_system;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleUniformTiles => {
            state.settings.uniform_icon_tiles = !state.settings.uniform_icon_tiles;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleLaunchAnimation => {
            state.settings.launch_animation = !state.settings.launch_animation;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleReduceMotion => {
            state.settings.layout.reduce_motion = !state.settings.layout.reduce_motion;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::CycleMonitor => {
            let pos = state
                .displays
                .iter()
                .position(|(id, _)| *id == state.layout_draft.monitor)
                .unwrap_or(0);
            let next = (pos + 1) % state.displays.len().max(1);
            if let Some(&(id, _)) = state.displays.get(next) {
                state.layout_draft.monitor = id;
            }
            render(hwnd, state);
        }
        HitAction::SetSearchHotkey(hotkey) => {
            state.layout_draft.search_hotkey = hotkey;
            render(hwnd, state);
        }
        HitAction::ResetLayoutDefaults => {
            let defaults = Settings::default();
            state.layout_draft.layout = defaults.layout;
            state.layout_draft.monitor = defaults.monitor;
            state.layout_draft.search_hotkey = defaults.search_hotkey;
            state.layout_notice = Some("已恢复默认值，点击预览或保存".to_string());
            render(hwnd, state);
        }
        HitAction::PreviewLayout => {
            state.layout_previewed = true;
            state.layout_notice = None;
            let preview = crate::preferences::merge_preview(state.settings, state.layout_draft);
            send_preview(state, preview);
            render(hwnd, state);
        }
        HitAction::CancelLayoutPreview => {
            revert_layout_preview_if_needed(state);
            state.layout_draft = state.settings;
            state.layout_notice = Some("已取消未保存的修改".to_string());
            render(hwnd, state);
        }
        HitAction::SaveLayout => {
            let merged = crate::preferences::merge_preview(settings::load(), state.layout_draft);
            match settings::save(&merged) {
                Ok(()) => {
                    state.settings = merged;
                    state.layout_draft = merged;
                    state.layout_previewed = false;
                    state.layout_notice = Some("已保存布局与快捷键".to_string());
                    notify(state, WM_SETTINGS_CHANGED);
                }
                Err(error) => {
                    error_log::write("保存布局失败", &error);
                    state.layout_notice = Some("保存失败，配置未更改".to_string());
                }
            }
            render(hwnd, state);
        }
        HitAction::RemovePin(idx) => {
            if let Some(pin) = state.pins.get(idx) {
                match config::remove_item_at_index(pin.spec_index) {
                    Ok(_) => {
                        state.pins = load_pins();
                        notify(state, WM_PINS_CHANGED);
                    }
                    Err(error) => error_log::write("移除常驻应用失败", &error),
                }
                render(hwnd, state);
            }
        }
        HitAction::AddPinFile => match crate::pick_content(hwnd, false) {
            Ok(Some(path)) => match config::add_item(&pin_label(&path), &path) {
                Ok(_) => {
                    state.pins = load_pins();
                    notify(state, WM_PINS_CHANGED);
                    render(hwnd, state);
                }
                Err(error) => error_log::write("添加常驻应用失败", &error),
            },
            Ok(None) => {}
            Err(error) => error_log::write("选择应用失败", &error),
        },
        HitAction::AddPinFolder => match crate::pick_content(hwnd, true) {
            Ok(Some(path)) => match config::add_item(&pin_label(&path), &path) {
                Ok(_) => {
                    state.pins = load_pins();
                    notify(state, WM_PINS_CHANGED);
                    render(hwnd, state);
                }
                Err(error) => error_log::write("添加文件夹失败", &error),
            },
            Ok(None) => {}
            Err(error) => error_log::write("选择文件夹失败", &error),
        },
        HitAction::ToggleAgentZone => {
            state.settings.agent_zone_enabled = !state.settings.agent_zone_enabled;
            persist_setting(hwnd, state, previous, WM_PINS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleAgentShimmer => {
            state.settings.agent_shimmer = !state.settings.agent_shimmer;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleAgentBounce => {
            state.settings.agent_bounce_waiting = !state.settings.agent_bounce_waiting;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleAgentKeepAwake => {
            state.settings.agent_keep_awake = !state.settings.agent_keep_awake;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::ToggleDoNotDisturb => {
            state.settings.do_not_disturb = !state.settings.do_not_disturb;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
        HitAction::SetAgentHistory(minutes) => {
            state.settings.agent_history_minutes = minutes;
            persist_setting(hwnd, state, previous, WM_SETTINGS_CHANGED);
            render(hwnd, state);
        }
    }
}

unsafe fn apply_slider_drag(state: &mut SettingsState, id: SliderId, x: f32) {
    let s = |v: f32| v * state.dpi;
    let sidebar_w = s(SIDEBAR_W);
    let cl = sidebar_w + s(PAD);
    let cr = state.width - s(PAD);
    let bar_left = cl + s(162.0);
    let bar_right = cr - s(74.0);
    let frac = (x - bar_left) / (bar_right - bar_left).max(1.0);
    let next = slider_fraction_to_value(id, frac);
    if slider_value(&state.layout_draft, id) != next {
        set_slider_value(&mut state.layout_draft, id, next);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsState;
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_HOTKEY_STATUS if !ptr.is_null() => {
                render(hwnd, &mut *ptr);
                LRESULT(0)
            }
            crate::preferences::WM_SAVED if !ptr.is_null() => {
                let state = &mut *ptr;
                state.settings = settings::load();
                state.layout_draft = state.settings;
                state.layout_previewed = false;
                render(hwnd, state);
                LRESULT(0)
            }
            WM_MOUSEMOVE if !ptr.is_null() => {
                let state = &mut *ptr;
                if !state.tracking_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    state.tracking_leave = TrackMouseEvent(&mut tme).is_ok();
                }
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                if let Some(slider) = state.active_slider {
                    apply_slider_drag(state, slider, x);
                    render(hwnd, state);
                } else {
                    let hovered = hit_at(state, x, y);
                    if hovered != state.hovered {
                        state.hovered = hovered;
                        render(hwnd, state);
                    }
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE if !ptr.is_null() => {
                let state = &mut *ptr;
                state.tracking_leave = false;
                if state.hovered != HitAction::None {
                    state.hovered = HitAction::None;
                    render(hwnd, state);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN if !ptr.is_null() => {
                let state = &mut *ptr;
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                match hit_at(state, x, y) {
                    HitAction::DragWindow => {
                        let _ = ReleaseCapture();
                        SendMessageW(
                            hwnd,
                            WM_NCLBUTTONDOWN,
                            WPARAM(HTCAPTION as usize),
                            LPARAM(0),
                        );
                    }
                    HitAction::DragSlider(slider) => {
                        state.active_slider = Some(slider);
                        let _ = SetCapture(hwnd);
                        apply_slider_drag(state, slider, x);
                        render(hwnd, state);
                    }
                    action => {
                        state.pressed = action;
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP if !ptr.is_null() => {
                let state = &mut *ptr;
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let pressed = std::mem::replace(&mut state.pressed, HitAction::None);
                if let Some(slider) = state.active_slider.take() {
                    let _ = ReleaseCapture();
                    apply_slider_drag(state, slider, x);
                    render(hwnd, state);
                } else {
                    let action = hit_at(state, x, y);
                    if action != HitAction::None && action == pressed {
                        run_action(hwnd, state, action);
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL if !ptr.is_null() => {
                let state = &mut *ptr;
                if state.max_scroll > 0.0 {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    let next = (state.scroll - (delta / 120.0) * 36.0 * state.dpi)
                        .clamp(0.0, state.max_scroll);
                    if (next - state.scroll).abs() > 0.5 {
                        state.scroll = next;
                        render(hwnd, state);
                    }
                }
                LRESULT(0)
            }
            WM_KEYDOWN if !ptr.is_null() => {
                let state = &mut *ptr;
                let key = wparam.0 as u16;
                if key == VK_ESCAPE.0 {
                    let _ = DestroyWindow(hwnd);
                } else if key == VK_UP.0 || key == VK_DOWN.0 {
                    let cur = SettingsTab::ALL
                        .iter()
                        .position(|t| *t == state.tab)
                        .unwrap_or(0);
                    let next = if key == VK_UP.0 {
                        cur.saturating_sub(1)
                    } else {
                        (cur + 1).min(SettingsTab::ALL.len() - 1)
                    };
                    run_action(hwnd, state, HitAction::SelectTab(SettingsTab::ALL[next]));
                }
                LRESULT(0)
            }
            WM_SIZE if !ptr.is_null() && wparam.0 != SIZE_MINIMIZED as usize => {
                render(hwnd, &mut *ptr);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                SETTINGS_HWND.store(0, Ordering::Relaxed);
                RENDER_ERROR_POSTED.store(false, Ordering::Relaxed);
                if !ptr.is_null() {
                    let mut state = Box::from_raw(ptr);
                    revert_layout_preview_if_needed(&mut state);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_save_restores_the_previous_settings() {
        let previous = Settings::default();
        let mut current = Settings {
            taskbar_mode: TaskbarMode::Hidden,
            theme: ThemePreset::Compact,
            dock_style: DockStyle::Hairline,
            ..previous
        };
        let result = save_or_restore(&mut current, previous, |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected save failure",
            ))
        });

        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(current, previous);
    }

    #[test]
    fn successful_save_keeps_the_new_settings() {
        let previous = Settings::default();
        let mut current = Settings {
            drawer_enabled: false,
            ..previous
        };
        save_or_restore(&mut current, previous, |saved| {
            assert!(!saved.drawer_enabled);
            Ok(())
        })
        .expect("injected save succeeds");

        assert!(!current.drawer_enabled);
        let expected = Settings {
            drawer_enabled: false,
            ..previous
        };
        assert_eq!(current, expected);
    }

    #[test]
    fn layout_sliders_snap_and_clamp_within_bounds() {
        assert_eq!(slider_fraction_to_value(SliderId::IconSize, -0.5), 24);
        assert_eq!(slider_fraction_to_value(SliderId::IconSize, 0.5), 52);
        assert_eq!(slider_fraction_to_value(SliderId::IconSize, 2.0), 80);
        assert_eq!(slider_fraction_to_value(SliderId::Opacity, 0.0), 10);
        assert_eq!(slider_fraction_to_value(SliderId::Opacity, 1.0), 100);
        assert_eq!(slider_fraction_to_value(SliderId::PreviewDelay, 0.5), 750);
    }

    #[test]
    fn settings_tabs_cover_all_five_macos_sections() {
        assert_eq!(SettingsTab::ALL.len(), 5);
        assert_eq!(SettingsTab::General.title(), "通用");
        assert_eq!(SettingsTab::Appearance.title(), "外观");
        assert_eq!(SettingsTab::Layout.title(), "布局与快捷键");
        assert_eq!(SettingsTab::Pins.title(), "常驻应用");
        assert_eq!(SettingsTab::Agent.title(), "Agent 与勿扰");
    }

    #[test]
    fn general_tab_fits_without_clipping_bottom_row() {
        let view_h = WIN_H - HEADER_H - 10.0;
        let content_h = 14.0
            + (24.0 + 46.0 + CARD_GAP)
            + (24.0 + 46.0 + ROW_H * 3.0 + CARD_GAP)
            + (24.0 + ROW_H * 4.0)
            + 12.0;
        assert!(
            content_h <= view_h,
            "general tab height {content_h} exceeds viewport {view_h}"
        );
    }
}
