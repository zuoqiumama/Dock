use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail,
    DwmUnregisterThumbnail, DwmUpdateThumbnailProperties, DWMWA_CLOAKED, DWM_THUMBNAIL_PROPERTIES,
    DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteObject,
    DrawTextW, Ellipse, EndPaint, FillRect, GetMonitorInfoW, GetStockObject, InvalidateRect,
    LineTo, MonitorFromPoint, MoveToEx, PtInRect, RoundRect, ScreenToClient, SelectObject,
    SetBkMode, SetTextColor, SetWindowRgn, UpdateWindow, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, HBRUSH, HDC, HFONT, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    NULL_BRUSH, NULL_PEN, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::dock::RunningWindowRef;
use crate::theme::SurfaceTheme;
use crate::windows_list;

const MAX_COLUMNS: usize = 4;
/// Cap on how many live DWM thumbnails we register at once. An app with dozens of windows
/// would otherwise spin up a giant panel and that many `DwmRegisterThumbnail`s on a single
/// hover — heavy on DWM/GDI. Beyond this we show the first N and a "+M more" footer; the
/// extra windows are still reachable (they slide into view as visible ones are closed, or
/// via the system switcher). 12 = three full rows of four.
const MAX_THUMBS: usize = 12;
const FOOTER_H: i32 = 22; // overflow "+N more windows" strip, only when capped
const THUMB_W: i32 = 220;
const THUMB_H: i32 = 124;
const HEADER_H: i32 = 24; // top strip per card: title (left) + close button (right)
const CLOSE_D: i32 = 16; // diameter of the red close button
const PAD: i32 = 10;
const GAP: i32 = 10;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// Posted to the owner dock when the preview is dismissed by the user (cursor left it, or
/// a window was activated). Lets an auto-hide dock retract: its own WM_MOUSELEAVE already
/// fired when the cursor crossed onto the preview, so without this it would stay revealed.
pub const WM_PREVIEW_CLOSED: u32 = WM_APP + 0x24;

static PREVIEW_HWND: AtomicIsize = AtomicIsize::new(0);
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone)]
struct PreviewLayout {
    columns: usize,
    rows: usize,
    width: i32,
    height: i32,
    items: Vec<RECT>,
}

struct PreviewState {
    owner: HWND, // the dock that summoned us, notified on user dismissal
    material: SurfaceTheme,
    key: String,
    windows: Vec<RunningWindowRef>,
    layout: PreviewLayout,
    thumbnails: Vec<isize>,
    visuals: Vec<PreviewVisual>,
    font: HFONT,
    bg: HBRUSH,
    card: HBRUSH,
    hover: HBRUSH,
    hovered: Option<usize>,
    hovered_close: Option<usize>, // index whose close button the cursor is over
    tracking: bool,
    base_dpi: f32,
    dpi: f32,
    anchor_x: i32, // dock-icon center the preview is anchored above (for in-place rebuild)
    anchor_y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewVisual {
    LiveThumbnail,
    IconFallback,
}

const fn preview_visual(
    is_window: bool,
    is_visible: bool,
    is_iconic: bool,
    is_cloaked: bool,
) -> PreviewVisual {
    if is_window && is_visible && !is_iconic && !is_cloaked {
        PreviewVisual::LiveThumbnail
    } else {
        PreviewVisual::IconFallback
    }
}

fn scaled(value: i32, dpi: f32) -> i32 {
    ((value as f32) * dpi).round() as i32
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | ((g as u32) << 8) | ((b as u32) << 16))
}

fn material_color(value: (f32, f32, f32)) -> COLORREF {
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    rgb(byte(value.0), byte(value.1), byte(value.2))
}

fn mix_color(base: (f32, f32, f32), overlay: (f32, f32, f32), alpha: f32) -> COLORREF {
    material_color((
        base.0 + (overlay.0 - base.0) * alpha,
        base.1 + (overlay.1 - base.1) * alpha,
        base.2 + (overlay.2 - base.2) * alpha,
    ))
}

unsafe fn apply_window_shape(hwnd: HWND, layout: &PreviewLayout, material: SurfaceTheme, dpi: f32) {
    let diameter = (material.radius * dpi * 2.0).round() as i32;
    let region = CreateRoundRectRgn(
        0,
        0,
        layout.width + 1,
        layout.height + 1,
        diameter,
        diameter,
    );
    if region.is_invalid() {
        return;
    }
    if SetWindowRgn(hwnd, region, BOOL(1)) == 0 {
        let _ = DeleteObject(HGDIOBJ(region.0));
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Lay out `count` thumbnail cells (already capped to `MAX_THUMBS` by the caller). When
/// `overflow` > 0 the panel is made one strip taller for the "+N more" footer.
#[cfg(test)]
fn preview_layout(count: usize, overflow: usize, dpi: f32) -> PreviewLayout {
    preview_layout_columns(count, overflow, dpi, MAX_COLUMNS)
}

fn preview_layout_columns(
    count: usize,
    overflow: usize,
    dpi: f32,
    max_columns: usize,
) -> PreviewLayout {
    let count = count.max(1);
    let columns = count.min(max_columns.max(1));
    let rows = count.div_ceil(columns);
    let thumb_w = scaled(THUMB_W, dpi);
    let thumb_h = scaled(THUMB_H, dpi);
    let header_h = scaled(HEADER_H, dpi);
    let pad = scaled(PAD, dpi);
    let gap = scaled(GAP, dpi);
    let width = pad * 2 + columns as i32 * thumb_w + (columns.saturating_sub(1) as i32) * gap;
    let cell_h = header_h + thumb_h;
    let mut height = pad * 2 + rows as i32 * cell_h + (rows.saturating_sub(1) as i32) * gap;
    if overflow > 0 {
        height += scaled(FOOTER_H, dpi);
    }
    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        let col = i % columns;
        let row = i / columns;
        let left = pad + col as i32 * (thumb_w + gap);
        let cell_top = pad + row as i32 * (cell_h + gap);
        // `items[i]` is the live-thumbnail (DWM) area; the header strip sits above it.
        let top = cell_top + header_h;
        items.push(RECT {
            left,
            top,
            right: left + thumb_w,
            bottom: top + thumb_h,
        });
    }
    PreviewLayout {
        columns,
        rows,
        width,
        height,
        items,
    }
}

/// Whole card (header strip + thumbnail) — used for hover highlight + activate hit.
fn card_rect(layout: &PreviewLayout, index: usize, dpi: f32) -> RECT {
    let item = layout.items[index];
    RECT {
        left: item.left,
        top: item.top - scaled(HEADER_H, dpi),
        right: item.right,
        bottom: item.bottom,
    }
}

/// The window title, drawn in the header strip left of the close button.
fn title_rect(layout: &PreviewLayout, index: usize, dpi: f32) -> RECT {
    let item = layout.items[index];
    let close = close_rect(layout, index, dpi);
    RECT {
        left: item.left + scaled(8, dpi),
        top: item.top - scaled(HEADER_H, dpi),
        right: close.left - scaled(6, dpi),
        bottom: item.top,
    }
}

/// The red close button, in the top-right corner of the card's header strip — drawn
/// in the header (NOT over the live thumbnail, which the DWM composites on top of us).
fn close_rect(layout: &PreviewLayout, index: usize, dpi: f32) -> RECT {
    let item = layout.items[index];
    let d = scaled(CLOSE_D, dpi);
    let margin = scaled(4, dpi);
    let header_top = item.top - scaled(HEADER_H, dpi);
    let top = header_top + (scaled(HEADER_H, dpi) - d) / 2;
    RECT {
        left: item.right - d - margin,
        top,
        right: item.right - margin,
        bottom: top + d,
    }
}

fn same_windows(a: &[RunningWindowRef], b: &[RunningWindowRef]) -> bool {
    a.iter()
        .map(|window| window.hwnd)
        .eq(b.iter().map(|window| window.hwnd))
}

unsafe fn state(hwnd: HWND) -> Option<&'static mut PreviewState> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PreviewState;
    (!ptr.is_null()).then(|| &mut *ptr)
}

pub unsafe fn active_key() -> Option<String> {
    let raw = PREVIEW_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return None;
    }
    let hwnd = HWND(raw as *mut c_void);
    if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
        return None;
    }
    state(hwnd).map(|s| s.key.clone())
}

pub unsafe fn refresh_if_open(
    group_key: &str,
    windows: &[RunningWindowRef],
    anchor_x: i32,
    anchor_y: i32,
) -> bool {
    let raw = PREVIEW_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    let hwnd = HWND(raw as *mut c_void);
    if !IsWindow(hwnd).as_bool() {
        return false;
    }
    let Some(state) = state(hwnd) else {
        return false;
    };
    if state.key != group_key {
        return false;
    }
    state.anchor_x = anchor_x;
    state.anchor_y = anchor_y;
    if same_windows(&state.windows, windows) {
        if state.windows != windows {
            state.windows = windows.to_vec();
            let _ = InvalidateRect(hwnd, None, BOOL(0));
        }
        return true;
    }
    state.windows = windows.to_vec();
    rebuild_in_place(hwnd, state);
    true
}

pub unsafe fn update_titles(group_key: &str, windows: &[RunningWindowRef]) -> bool {
    let raw = PREVIEW_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    let hwnd = HWND(raw as *mut c_void);
    if !IsWindow(hwnd).as_bool() {
        return false;
    }
    let Some(state) = state(hwnd) else {
        return false;
    };
    if state.key != group_key || !same_windows(&state.windows, windows) {
        return false;
    }
    if state.windows != windows {
        state.windows = windows.to_vec();
        let _ = InvalidateRect(hwnd, None, BOOL(0));
    }
    true
}

unsafe fn register_class() -> Option<HINSTANCE> {
    let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
    if !CLASS_REGISTERED.swap(true, Ordering::Relaxed) {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: w!("FeatherDockPreview"),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            CLASS_REGISTERED.store(false, Ordering::Relaxed);
            return None;
        }
    }
    Some(instance)
}

unsafe fn layout_for_monitor(
    count: usize,
    anchor_x: i32,
    anchor_y: i32,
    dpi: f32,
) -> (PreviewLayout, f32) {
    let area = crate::geometry::work_area(anchor_x, anchor_y);
    let width = (area.right - area.left - 16).max(1) as f32;
    let height = (area.bottom - area.top - 32).max(1) as f32;
    let columns = crate::geometry::columns(
        width,
        scaled(PAD, dpi) as f32,
        scaled(THUMB_W, dpi) as f32,
        scaled(GAP, dpi) as f32,
        MAX_COLUMNS,
    );
    let initial = preview_layout_columns(
        count.min(MAX_THUMBS),
        count.saturating_sub(MAX_THUMBS),
        dpi,
        columns,
    );
    let effective = dpi
        * (width / initial.width as f32)
            .min(height / initial.height as f32)
            .min(1.0);
    (
        preview_layout_columns(
            count.min(MAX_THUMBS),
            count.saturating_sub(MAX_THUMBS),
            effective,
            columns,
        ),
        effective,
    )
}

unsafe fn preview_origin(anchor_x: i32, anchor_y: i32, layout: &PreviewLayout) -> (i32, i32) {
    let point = POINT {
        x: anchor_x,
        y: anchor_y,
    };
    let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let margin = 8;
    let mut x = anchor_x - layout.width / 2;
    let mut y = anchor_y - layout.height - 12;
    if GetMonitorInfoW(monitor, &mut info).as_bool() {
        x = crate::geometry::fit_axis(x, layout.width, info.rcWork.left, info.rcWork.right, margin);
        if y < info.rcWork.top + margin {
            y = anchor_y + 12;
        }
    }
    y = crate::geometry::fit_axis(
        y,
        layout.height,
        info.rcWork.top,
        info.rcWork.bottom,
        margin,
    );
    (x, y)
}

pub unsafe fn show(
    owner: HWND,
    group_key: &str,
    windows: &[RunningWindowRef],
    anchor_x: i32,
    anchor_y: i32,
    dpi: f32,
) {
    if windows.is_empty() {
        hide();
        return;
    }
    let material = crate::dock_theme(owner).surface();

    let existing_raw = PREVIEW_HWND.load(Ordering::Relaxed);
    if existing_raw != 0 {
        let existing = HWND(existing_raw as *mut c_void);
        if IsWindow(existing).as_bool() {
            if let Some(state) = state(existing) {
                if state.key == group_key
                    && same_windows(&state.windows, windows)
                    && state.material.rgb == material.rgb
                {
                    return;
                }
            }
        }
        hide();
    }

    let Some(instance) = register_class() else {
        return;
    };
    // Cap the live thumbnails; the full window set is still kept in state so the rest slide
    // into view as visible ones are closed.
    let base_dpi = dpi;
    let (layout, dpi) = layout_for_monitor(windows.len(), anchor_x, anchor_y, base_dpi);
    let (x, y) = preview_origin(anchor_x, anchor_y, &layout);
    let Ok(hwnd) = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        w!("FeatherDockPreview"),
        w!("FeatherDockPreview"),
        WS_POPUP,
        x,
        y,
        layout.width,
        layout.height,
        owner,
        None,
        instance,
        None,
    ) else {
        return;
    };

    let face = wide("Microsoft YaHei UI");
    let font = CreateFontW(
        -scaled(crate::panel_chrome::FONT_BODY as i32, dpi),
        0,
        0,
        0,
        500,
        0,
        0,
        0,
        1,
        0,
        0,
        0,
        0,
        PCWSTR(face.as_ptr()),
    );
    let state_ptr = Box::into_raw(Box::new(PreviewState {
        owner,
        material,
        key: group_key.to_string(),
        windows: windows.to_vec(),
        layout,
        thumbnails: Vec::new(),
        visuals: Vec::new(),
        font,
        // DWM thumbnails are native GDI windows. Use the popup palette's opaque
        // surface here so titles remain readable without capturing the desktop.
        bg: CreateSolidBrush(material_color(material.rgb)),
        card: CreateSolidBrush(mix_color(
            material.rgb,
            material.hover_rgb,
            material.hover_alpha * 0.25,
        )),
        hover: CreateSolidBrush(mix_color(
            material.rgb,
            material.accent_rgb,
            material.selected_alpha,
        )),
        hovered: None,
        hovered_close: None,
        tracking: false,
        base_dpi,
        dpi,
        anchor_x,
        anchor_y,
    }));
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
    PREVIEW_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    apply_window_shape(hwnd, &(*state_ptr).layout, material, dpi);
    register_thumbnails(hwnd, &mut *state_ptr);
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    let _ = UpdateWindow(hwnd);
}

pub unsafe fn hide() {
    let raw = PREVIEW_HWND.swap(0, Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    if IsWindow(hwnd).as_bool() {
        let _ = DestroyWindow(hwnd);
    }
}

/// Tell the owner dock the preview was dismissed by the user, so an auto-hide dock can
/// retract. Programmatic `hide()` (dock leave, reload) deliberately does NOT call this —
/// only the user-driven mouse-leave / activate paths in the wndproc do.
unsafe fn notify_owner_closed(owner: HWND) {
    if !owner.is_invalid() {
        let _ = PostMessageW(owner, WM_PREVIEW_CLOSED, WPARAM(0), LPARAM(0));
    }
}

pub unsafe fn contains_cursor() -> bool {
    let raw = PREVIEW_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    let hwnd = HWND(raw as *mut c_void);
    if !IsWindow(hwnd).as_bool() {
        return false;
    }
    let mut pt = POINT::default();
    let mut rect = RECT::default();
    GetCursorPos(&mut pt).is_ok()
        && GetWindowRect(hwnd, &mut rect).is_ok()
        && PtInRect(&rect, pt).as_bool()
}

unsafe fn register_thumbnails(hwnd: HWND, state: &mut PreviewState) {
    // Only the visible (capped) cells get a live thumbnail.
    state.visuals = vec![PreviewVisual::IconFallback; state.layout.items.len()];
    for index in 0..state.layout.items.len() {
        let window = &state.windows[index];
        let source = HWND(window.hwnd as *mut c_void);
        let is_window = IsWindow(source).as_bool();
        let is_visible = is_window && IsWindowVisible(source).as_bool();
        let is_iconic = is_window && IsIconic(source).as_bool();
        let is_cloaked = is_window && window_is_cloaked(source);
        if preview_visual(is_window, is_visible, is_iconic, is_cloaked)
            != PreviewVisual::LiveThumbnail
        {
            continue;
        }
        let Ok(thumbnail) = DwmRegisterThumbnail(hwnd, source) else {
            continue;
        };
        let source_size = DwmQueryThumbnailSourceSize(thumbnail).unwrap_or(SIZE { cx: 16, cy: 9 });
        let dest = fit_thumbnail_rect(state.layout.items[index], source_size);
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_VISIBLE
                | DWM_TNP_OPACITY
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: dest,
            opacity: 255,
            fVisible: BOOL(1),
            fSourceClientAreaOnly: BOOL(1),
            ..Default::default()
        };
        if DwmUpdateThumbnailProperties(thumbnail, &props).is_ok() {
            state.thumbnails.push(thumbnail);
            state.visuals[index] = PreviewVisual::LiveThumbnail;
        } else {
            let _ = DwmUnregisterThumbnail(thumbnail);
        }
    }
}

unsafe fn window_is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        (&mut cloaked as *mut u32).cast(),
        std::mem::size_of_val(&cloaked) as u32,
    )
    .is_ok()
        && cloaked != 0
}

fn fit_thumbnail_rect(bounds: RECT, source: SIZE) -> RECT {
    if source.cx <= 0 || source.cy <= 0 {
        return bounds;
    }
    let bw = bounds.right - bounds.left;
    let bh = bounds.bottom - bounds.top;
    let scale = (bw as f32 / source.cx as f32).min(bh as f32 / source.cy as f32);
    let width = (source.cx as f32 * scale).round() as i32;
    let height = (source.cy as f32 * scale).round() as i32;
    let left = bounds.left + (bw - width) / 2;
    let top = bounds.top + (bh - height) / 2;
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

unsafe fn paint(hwnd: HWND, state: &PreviewState) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let outer = RECT {
        left: 0,
        top: 0,
        right: state.layout.width,
        bottom: state.layout.height,
    };
    FillRect(hdc, &outer, state.bg);
    let old = SelectObject(hdc, HGDIOBJ(state.font.0));
    SetTextColor(hdc, material_color(state.material.text_rgb));
    SetBkMode(hdc, TRANSPARENT);
    let dpi = state.dpi;
    for index in 0..state.layout.items.len() {
        let window = &state.windows[index];
        let card = card_rect(&state.layout, index, dpi);
        FillRect(
            hdc,
            &card,
            if state.hovered == Some(index) {
                state.hover
            } else {
                state.card
            },
        );
        let mut title = title_rect(&state.layout, index, dpi);
        let mut text = wide(&window.title);
        DrawTextW(
            hdc,
            &mut text,
            &mut title,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        // Red close button in the header strip — closes just this one window.
        draw_close_button(
            hdc,
            close_rect(&state.layout, index, dpi),
            state.hovered_close == Some(index),
            dpi,
        );
        if state.visuals.get(index).copied() != Some(PreviewVisual::LiveThumbnail) {
            draw_icon_fallback(
                hdc,
                state.layout.items[index],
                HWND(window.hwnd as *mut c_void),
                dpi,
                state.material,
            );
        }
    }
    // Overflow footer: how many windows we didn't give a card to.
    let overflow = state.windows.len().saturating_sub(state.layout.items.len());
    if overflow > 0 {
        let mut footer = RECT {
            left: scaled(PAD + 2, dpi),
            top: state.layout.height - scaled(FOOTER_H, dpi),
            right: state.layout.width - scaled(PAD + 2, dpi),
            bottom: state.layout.height - scaled(2, dpi),
        };
        SetTextColor(hdc, material_color(state.material.muted_rgb));
        let mut text = wide(&format!("还有 {overflow} 个窗口…"));
        DrawTextW(
            hdc,
            &mut text,
            &mut footer,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    }
    let border = CreatePen(
        PS_SOLID,
        (dpi.round() as i32).max(1),
        mix_color(
            state.material.rgb,
            state.material.border_rgb,
            state.material.border_alpha,
        ),
    );
    let old_pen = SelectObject(hdc, HGDIOBJ(border.0));
    let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
    let diameter = (state.material.radius * dpi * 2.0).round() as i32;
    let _ = RoundRect(
        hdc,
        0,
        0,
        state.layout.width,
        state.layout.height,
        diameter,
        diameter,
    );
    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(HGDIOBJ(border.0));
    let _ = SelectObject(hdc, old);
    let _ = EndPaint(hwnd, &ps);
}

unsafe fn draw_icon_fallback(
    hdc: HDC,
    bounds: RECT,
    source: HWND,
    dpi: f32,
    material: SurfaceTheme,
) {
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let icon_size = scaled(56, dpi).min(width).min(height).max(16);
    let icon_x = bounds.left + (width - icon_size) / 2;
    let icon_y = bounds.top + (height - icon_size) / 2 - scaled(8, dpi);
    if IsWindow(source).as_bool() {
        if let Some(icon) = windows_list::window_icon(source) {
            let _ = DrawIconEx(
                hdc,
                icon_x,
                icon_y,
                icon,
                icon_size,
                icon_size,
                0,
                HBRUSH::default(),
                DI_NORMAL,
            );
        }
    }

    SetTextColor(hdc, material_color(material.muted_rgb));
    let mut label = wide("预览暂不可用");
    let mut label_rect = RECT {
        left: bounds.left + scaled(8, dpi),
        top: icon_y + icon_size + scaled(4, dpi),
        right: bounds.right - scaled(8, dpi),
        bottom: bounds.bottom - scaled(4, dpi),
    };
    DrawTextW(
        hdc,
        &mut label,
        &mut label_rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
    SetTextColor(hdc, material_color(material.text_rgb));
}

/// Draw a filled macOS traffic-light red circle with a crisp white "×" — the per-window close button.
unsafe fn draw_close_button(hdc: HDC, rc: RECT, hot: bool, dpi: f32) {
    let fill = if hot {
        rgb(255, 59, 48)
    } else {
        rgb(255, 95, 86)
    };
    let brush = CreateSolidBrush(fill);
    let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN)); // borderless circle
    let _ = Ellipse(hdc, rc.left, rc.top, rc.right, rc.bottom);

    let inset = (((rc.right - rc.left) as f32) * 0.30).round() as i32;
    let pen_w = ((1.4 * dpi).round() as i32).max(1);
    let cross = CreatePen(PS_SOLID, pen_w, rgb(255, 255, 255));
    let old_cross = SelectObject(hdc, HGDIOBJ(cross.0));
    let (l, t, r, b) = (
        rc.left + inset,
        rc.top + inset,
        rc.right - inset,
        rc.bottom - inset,
    );
    let _ = MoveToEx(hdc, l, t, None);
    let _ = LineTo(hdc, r, b);
    let _ = MoveToEx(hdc, r, t, None);
    let _ = LineTo(hdc, l, b);

    SelectObject(hdc, old_cross);
    let _ = DeleteObject(HGDIOBJ(cross.0));
    SelectObject(hdc, old_pen);
    SelectObject(hdc, old_brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

fn in_rect(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
}

fn hit_test(state: &PreviewState, x: i32, y: i32) -> Option<usize> {
    (0..state.layout.items.len())
        .find(|&index| in_rect(&card_rect(&state.layout, index, state.dpi), x, y))
}

/// Which window's close button (if any) the point is over. Checked before `hit_test`
/// so a click on the × closes that window instead of activating it.
fn close_hit_test(state: &PreviewState, x: i32, y: i32) -> Option<usize> {
    (0..state.layout.items.len())
        .find(|&index| in_rect(&close_rect(&state.layout, index, state.dpi), x, y))
}

unsafe fn cleanup(hwnd: HWND) {
    if let Some(state) = state(hwnd) {
        for thumbnail in state.thumbnails.drain(..) {
            let _ = DwmUnregisterThumbnail(thumbnail);
        }
        let _ = DeleteObject(HGDIOBJ(state.font.0));
        let _ = DeleteObject(HGDIOBJ(state.bg.0));
        let _ = DeleteObject(HGDIOBJ(state.card.0));
        let _ = DeleteObject(HGDIOBJ(state.hover.0));
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PreviewState;
    if !ptr.is_null() {
        drop(Box::from_raw(ptr));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
    if PREVIEW_HWND.load(Ordering::Relaxed) == hwnd.0 as isize {
        PREVIEW_HWND.store(0, Ordering::Relaxed);
    }
}

/// Close-button and middle-click handler: drop window `index` from the live preview,
/// re-laying out the remaining cards in place — or hiding the preview if that was the
/// last one. The dock refreshes in place once the window actually closes; this gives
/// instant feedback.
unsafe fn close_card_at(hwnd: HWND, state: &mut PreviewState, index: usize) {
    if let Some(target) = state.windows.get(index).map(|window| window.hwnd) {
        windows_list::close_window(target);
    }
    if index < state.windows.len() {
        state.windows.remove(index);
    }
    rebuild_in_place(hwnd, state);
}

unsafe fn rebuild_in_place(hwnd: HWND, state: &mut PreviewState) {
    for thumbnail in state.thumbnails.drain(..) {
        let _ = DwmUnregisterThumbnail(thumbnail);
    }
    if state.windows.is_empty() {
        let owner = state.owner;
        hide(); // destroys the window; `state` is freed in WM_DESTROY — don't touch it after
        notify_owner_closed(owner);
        return;
    }
    // A hidden overflow window (if any) promotes into the freed cell.
    let (layout, dpi) = layout_for_monitor(
        state.windows.len(),
        state.anchor_x,
        state.anchor_y,
        state.base_dpi,
    );
    state.dpi = dpi;
    let (x, y) = preview_origin(state.anchor_x, state.anchor_y, &layout);
    let _ = SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        x,
        y,
        layout.width,
        layout.height,
        SWP_NOACTIVATE,
    );
    state.layout = layout;
    apply_window_shape(hwnd, &state.layout, state.material, state.dpi);
    let mut pt = POINT::default();
    let (hovered, hovered_close) = if GetCursorPos(&mut pt).is_ok()
        && ScreenToClient(hwnd, &mut pt).as_bool()
        && pt.x >= 0
        && pt.x <= state.layout.width
        && pt.y >= 0
        && pt.y <= state.layout.height
    {
        (
            hit_test(state, pt.x, pt.y),
            close_hit_test(state, pt.x, pt.y),
        )
    } else {
        (None, None)
    };
    state.hovered = hovered;
    state.hovered_close = hovered_close;
    register_thumbnails(hwnd, state);
    let _ = InvalidateRect(hwnd, None, BOOL(1));
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                if let Some(state) = state(hwnd) {
                    paint(hwnd, state);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_MOUSEMOVE => {
                if let Some(state) = state(hwnd) {
                    if !state.tracking {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tme);
                        state.tracking = true;
                    }
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let hovered = hit_test(state, x, y);
                    let hovered_close = close_hit_test(state, x, y);
                    if hovered != state.hovered || hovered_close != state.hovered_close {
                        state.hovered = hovered;
                        state.hovered_close = hovered_close;
                        let _ = InvalidateRect(hwnd, None, BOOL(0));
                    }
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                if let Some(state) = state(hwnd) {
                    notify_owner_closed(state.owner);
                }
                hide();
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if let Some(state) = state(hwnd) {
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    if state.windows.len() > state.layout.items.len()
                        && y >= state.layout.height - scaled(FOOTER_H, state.dpi)
                    {
                        let windows = state.windows.clone();
                        let owner = state.owner;
                        let Ok(menu) = CreatePopupMenu() else {
                            return LRESULT(0);
                        };
                        for (index, window) in windows.iter().enumerate() {
                            let title = wide(&window.title.replace('&', "&&"));
                            let _ = AppendMenuW(menu, MF_STRING, index + 1, PCWSTR(title.as_ptr()));
                        }
                        let mut cursor = POINT::default();
                        let _ = GetCursorPos(&mut cursor);
                        let _ = SetForegroundWindow(owner);
                        let guard = crate::menu_style::style(menu, crate::dock_theme(owner), owner);
                        let selected = TrackPopupMenu(
                            menu,
                            TPM_RETURNCMD | TPM_NONOTIFY,
                            cursor.x,
                            cursor.y,
                            0,
                            owner,
                            None,
                        )
                        .0 as usize;
                        drop(guard);
                        let _ = DestroyMenu(menu);
                        if let Some(window) = selected.checked_sub(1).and_then(|i| windows.get(i)) {
                            windows_list::activate(window.hwnd);
                        }
                        hide();
                        return LRESULT(0);
                    }
                    // A click on a card's red × closes just that window and keeps the
                    // preview open for the rest (the whole row never closes at once).
                    if let Some(index) = close_hit_test(state, x, y) {
                        close_card_at(hwnd, state, index);
                        return LRESULT(0); // `state` may now be freed — stop here
                    }
                    if let Some(index) = hit_test(state, x, y) {
                        if let Some(window) = state.windows.get(index) {
                            windows_list::activate(window.hwnd);
                        }
                    }
                    notify_owner_closed(state.owner);
                }
                hide();
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                if let Some(state) = state(hwnd) {
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    if let Some(index) = (0..state.layout.items.len())
                        .find(|&index| in_rect(&card_rect(&state.layout, index, state.dpi), x, y))
                    {
                        close_card_at(hwnd, state, index);
                        return LRESULT(0); // `state` may now be freed — stop here
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                cleanup(hwnd);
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
    fn preview_layout_wraps_after_four_windows() {
        let layout = preview_layout(5, 0, 1.0);

        assert_eq!(layout.columns, 4);
        assert_eq!(layout.rows, 2);
        assert_eq!(layout.items.len(), 5);
        assert!(layout.width > layout.items[3].right);
        assert!(layout.items[4].top > layout.items[0].top);
    }

    #[test]
    fn preview_layout_adds_a_footer_strip_only_when_capped() {
        let no_overflow = preview_layout(MAX_THUMBS, 0, 1.0);
        let with_overflow = preview_layout(MAX_THUMBS, 3, 1.0);
        // Same grid, but the overflow variant is exactly one footer strip taller.
        assert_eq!(with_overflow.items.len(), no_overflow.items.len());
        assert_eq!(with_overflow.height - no_overflow.height, FOOTER_H);
    }

    #[test]
    fn minimized_hidden_or_cloaked_windows_use_the_designed_fallback() {
        assert_eq!(
            preview_visual(true, true, false, false),
            PreviewVisual::LiveThumbnail
        );
        assert_eq!(
            preview_visual(true, true, true, false),
            PreviewVisual::IconFallback
        );
        assert_eq!(
            preview_visual(true, false, false, false),
            PreviewVisual::IconFallback
        );
        assert_eq!(
            preview_visual(true, true, false, true),
            PreviewVisual::IconFallback
        );
        assert_eq!(
            preview_visual(false, true, false, false),
            PreviewVisual::IconFallback
        );
    }

    #[test]
    fn card_rect_covers_header_and_thumbnail_for_middle_click_close() {
        let layout = preview_layout(2, 0, 1.5);
        let c0 = card_rect(&layout, 0, 1.5);
        let c1 = card_rect(&layout, 1, 1.5);
        // Header strip top is included in card_rect, not only the thumbnail body.
        assert!(c0.top < layout.items[0].top);
        assert!(in_rect(
            &c1,
            (c1.left + c1.right) / 2,
            (c1.top + c1.bottom) / 2
        ));
        assert!(!in_rect(&c0, (c1.left + c1.right) / 2, c1.top + 2));
    }
}
