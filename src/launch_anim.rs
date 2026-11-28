//! macOS-style GPU-composited Genie (Magic Lamp) window transitions when
//! minimizing or restoring windows from the Dock.
//!
//! Architecture (zero DLL injection, zero per-frame HWND resize, zero idle polling):
//! - Captures the real window pixels into an `ID2D1Bitmap1` via `PrintWindow`
//!   (`PW_RENDERFULLCONTENT`) with screen `BitBlt` fallback, preserving Windows 11
//!   rounded corners on non-maximized windows and caching the snapshot in a bounded LRU
//!   cache (`MAX_CACHED_SNAPSHOTS = 6`) for crisp, instant Restore transitions.
//! - Uses a single reusable unowned monitor-sized transparent `DirectComposition` +
//!   Direct2D surface (`Glass`) stacked immediately beneath the Dock (`WS_EX_TOPMOST`,
//!   `WS_EX_NOREDIRECTIONBITMAP`, `WS_EX_TRANSPARENT`, `WS_EX_NOACTIVATE`).
//! - Projects the snapshot onto 56 adjoining trapezoids along the cosine S-curve.
//!   Integer scanline joins avoid seams during fades. Uses `DwmFlush()` sync and
//!   RAII `DWMWA_TRANSITIONS_FORCEDISABLED` / in-memory `SPI_SETANIMATION` suppression
//!   around the native `ShowWindow` handoff so Windows' stock animation never collides or
//!   flashes.

use core::ffi::c_void;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::{
    DwmFlush, DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS,
    DWMWA_TRANSITIONS_FORCEDISABLED,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    MonitorFromRect, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::glass::Glass;
use crate::theme::ThemePreset;
use crate::windows_list;

pub(crate) mod panel;
pub(crate) use panel::PanelGenie;

#[link(name = "user32")]
extern "system" {
    fn PrintWindow(hwnd: HWND, hdcblt: HDC, nflags: u32) -> BOOL;
}

const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
pub(crate) const GENIE_DURATION: Duration = Duration::from_millis(320);
const SETTLE_DURATION: Duration = Duration::from_millis(64);
const GENIE_STRIPS: usize = 56;
const MAX_CACHED_SNAPSHOTS: usize = 6;
const WIN11_SHADOW_INSET_LOGICAL: f32 = 7.0;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    pub fn from_rect(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }

    pub fn to_rect(self) -> RECT {
        RECT {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }

    pub fn width(self) -> i32 {
        (self.right - self.left).max(1)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(1)
    }

    pub fn is_valid_window_size(self) -> bool {
        self.right - self.left >= 80 && self.bottom - self.top >= 60
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TransitionKind {
    MinimizeToDock,
    RestoreFromDock,
}

#[derive(Clone, Copy)]
struct GenieMotion {
    kind: TransitionKind,
    started_at: Instant,
    from: f32,
    presented: f32,
}

impl GenieMotion {
    fn new(kind: TransitionKind, from: f32, now: Instant) -> Self {
        Self {
            kind,
            started_at: now,
            from,
            presented: from,
        }
    }

    fn sample(&self, now: Instant) -> (f32, bool) {
        let (to, distance) = match self.kind {
            TransitionKind::MinimizeToDock => (1.0, 1.0 - self.from),
            TransitionKind::RestoreFromDock => (0.0, self.from),
        };
        let elapsed = (now - self.started_at).as_secs_f32();
        let duration = GENIE_DURATION.as_secs_f32() * distance;
        if elapsed >= duration {
            return (to, true);
        }
        let t = elapsed / duration;
        let progress = match self.kind {
            TransitionKind::MinimizeToDock => self.from + distance * ease_in_out_sine(t),
            TransitionKind::RestoreFromDock => self.from * restore_progress(t),
        };
        (progress, false)
    }

    fn click(&mut self, toggle: bool, now: Instant) {
        let kind = match (self.kind, toggle) {
            (TransitionKind::RestoreFromDock, true) => TransitionKind::MinimizeToDock,
            (TransitionKind::MinimizeToDock, _) => TransitionKind::RestoreFromDock,
            (TransitionKind::RestoreFromDock, false) => return,
        };
        *self = Self::new(kind, self.presented, now);
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Animating(GenieMotion),
    Settling(Instant),
}

struct ActiveTransition {
    owner: HWND,
    phase: Phase,
    target_raw: isize,
    window_rect: ScreenRect,
    icon_rect: ScreenRect,
    bitmap: ID2D1Bitmap1,
}

impl ActiveTransition {
    fn pending_restore(&self) -> Option<isize> {
        matches!(self.phase, Phase::Animating(m) if m.kind == TransitionKind::RestoreFromDock)
            .then_some(self.target_raw)
    }
}

struct WindowSnapshot {
    hwnd: isize,
    bitmap: ID2D1Bitmap1,
    bounds: ScreenRect,
    maximized: bool,
}

struct OverlaySurface {
    hwnd: HWND,
    monitor_rect: ScreenRect,
    glass: Glass,
    brush: ID2D1SolidColorBrush,
}

#[derive(Default)]
struct LaunchAnimManager {
    surface: Option<OverlaySurface>,
    active: Option<ActiveTransition>,
    snapshots: Vec<WindowSnapshot>,
}

thread_local! {
    static MANAGER: RefCell<LaunchAnimManager> = RefCell::new(LaunchAnimManager::default());
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn smoothstep(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

pub fn ease_in_out_sine(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    0.5 * (1.0 - (std::f32::consts::PI * u).cos())
}

pub fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

pub fn ease_in_out_cubic(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    if u < 0.5 {
        4.0 * u * u * u
    } else {
        let f = -2.0 * u + 2.0;
        1.0 - (f * f * f) * 0.5
    }
}

pub(crate) fn restore_progress(raw_t: f32) -> f32 {
    1.0 - ease_out_cubic(raw_t)
}

pub fn genie_opacity(progress: f32) -> f32 {
    let p = progress.clamp(0.0, 1.0);
    if p <= 0.86 {
        1.0
    } else {
        (1.0 - smoothstep((p - 0.86) / 0.14)).clamp(0.0, 1.0)
    }
}

pub fn settle_opacity(raw_t: f32) -> f32 {
    let t = raw_t.clamp(0.0, 1.0);
    if t <= 0.25 {
        1.0
    } else {
        (1.0 - smoothstep((t - 0.25) / 0.75)).clamp(0.0, 1.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StripEdge {
    left: f32,
    right: f32,
    y: f32,
}

/// A strip's bottom edge is also the next strip's top edge, including both X coordinates.
fn genie_edges(win: ScreenRect, icon: ScreenRect, progress: f32) -> [StripEdge; GENIE_STRIPS + 1] {
    let p = progress.clamp(0.0, 1.0);

    let w_left = win.left as f32;
    let w_top = win.top as f32;
    let w_right = win.right as f32;
    let w_bottom = win.bottom as f32;
    let w_width = (w_right - w_left).max(1.0);
    let w_cx = (w_left + w_right) * 0.5;

    let dock_cx = (icon.left + icon.right) as f32 * 0.5;
    let dock_w = (icon.width() as f32 * 0.68).max(12.0);
    let dock_y = icon.top as f32 + icon.height() as f32 * 0.28;

    // Fallback to clean uniform scale if the icon sits above/inside the window top.
    if dock_y <= w_top + 16.0 {
        let i_cx = (icon.left + icon.right) as f32 * 0.5;
        let i_cy = (icon.top + icon.bottom) as f32 * 0.5;
        let i_w = icon.width() as f32;
        let i_h = icon.height() as f32;
        let w_cy = (w_top + w_bottom) * 0.5;
        let w_h = (w_bottom - w_top).max(1.0);
        let cx = w_cx + (i_cx - w_cx) * p;
        let cy = w_cy + (i_cy - w_cy) * p;
        let cur_w = w_width + (i_w - w_width) * p;
        let cur_h = w_h + (i_h - w_h) * p;
        let cur_top = cy - cur_h * 0.5;
        return std::array::from_fn(|i| StripEdge {
            left: cx - cur_w * 0.5,
            right: cx + cur_w * 0.5,
            y: (cur_top + cur_h * (i as f32 / GENIE_STRIPS as f32)).round(),
        });
    }

    let p_funnel = smoothstep(p / 0.42);
    let bottom_t = ease_out_cubic(p / 0.55);
    let top_t = ease_in_out_cubic((p - 0.16) / 0.84);

    let cur_top = w_top + (dock_y - w_top) * top_t;
    let cur_bottom = (w_bottom + (dock_y - w_bottom) * bottom_t).max(cur_top);

    std::array::from_fn(|i| {
        let y = (cur_top + (cur_bottom - cur_top) * (i as f32 / GENIE_STRIPS as f32)).round();
        let u = ((y - w_top) / (dock_y - w_top)).clamp(0.0, 1.0);
        let factor = p_funnel * ease_in_out_sine(u);
        let cx = w_cx + (dock_cx - w_cx) * factor;
        let half_w = (w_width + (dock_w - w_width) * factor) * 0.5;
        StripEdge {
            left: cx - half_w,
            right: cx + half_w,
            y,
        }
    })
}

/// Project a unit square onto the two edges in monitor-local coordinates. Direct2D
/// divides by W after transformation: W is 1 at the top and the width ratio at the bottom.
fn strip_projection(top: StripEdge, bottom: StripEdge, ox: f32, oy: f32) -> D2D_MATRIX_4X4_F {
    let width = (top.right - top.left).max(1.0);
    let bottom_width = (bottom.right - bottom.left).max(1.0);
    let ratio = width / bottom_width;
    let x = top.left - ox;
    let y = top.y - oy;
    D2D_MATRIX_4X4_F {
        Anonymous: D2D_MATRIX_4X4_F_0 {
            Anonymous: D2D_MATRIX_4X4_F_0_0 {
                _11: width,
                _21: ratio * (bottom.left - ox) - x,
                _22: ratio * (bottom.y - oy) - y,
                _24: ratio - 1.0,
                _33: 1.0,
                _41: x,
                _42: y,
                _44: 1.0,
                ..Default::default()
            },
        },
    }
}

/// Convert `GetWindowPlacement.rcNormalPosition` (workspace coordinates) to screen coords.
fn workspace_rect_to_screen(normal: RECT, rc_monitor: RECT, rc_work: RECT) -> ScreenRect {
    let dx = rc_work.left - rc_monitor.left;
    let dy = rc_work.top - rc_monitor.top;
    ScreenRect {
        left: normal.left + dx,
        top: normal.top + dy,
        right: normal.right + dx,
        bottom: normal.bottom + dy,
    }
}

fn inset_normal_placement_rect(sr: ScreenRect, has_thickframe: bool, dpi: f32) -> ScreenRect {
    if !has_thickframe {
        return sr;
    }
    let inset = (WIN11_SHADOW_INSET_LOGICAL * dpi.max(1.0)).round() as i32;
    if sr.width() <= inset * 2 + 32 || sr.height() <= inset + 32 {
        return sr;
    }
    ScreenRect {
        left: sr.left + inset,
        top: sr.top,
        right: sr.right - inset,
        bottom: sr.bottom - inset,
    }
}

/// Compute `(src_x, src_y, copy_w, copy_h)` for cropping `ext_rect` inside `win_rect`.
fn compute_crop_rect(win_rect: ScreenRect, ext_rect: ScreenRect) -> Option<(i32, i32, i32, i32)> {
    let win_w = win_rect.right - win_rect.left;
    let win_h = win_rect.bottom - win_rect.top;
    if win_w <= 0 || win_h <= 0 {
        return None;
    }
    let src_x = (ext_rect.left - win_rect.left).clamp(0, win_w);
    let src_y = (ext_rect.top - win_rect.top).clamp(0, win_h);
    let max_w = (win_w - src_x).max(0);
    let max_h = (win_h - src_y).max(0);
    let copy_w = (ext_rect.right - ext_rect.left).min(max_w);
    let copy_h = (ext_rect.bottom - ext_rect.top).min(max_h);
    (copy_w >= 16 && copy_h >= 16).then_some((src_x, src_y, copy_w, copy_h))
}

/// Sample a 12x12 grid across a BGRA buffer to detect completely empty/all-black captures.
fn has_visible_pixels(bgra: &[u8], width: usize, height: usize) -> bool {
    if width == 0 || height == 0 || bgra.len() < width * height * 4 {
        return false;
    }
    let cols = width.min(12);
    let rows = height.min(12);
    for r in 0..rows {
        let y = (r * height) / rows;
        for c in 0..cols {
            let x = (c * width) / cols;
            let idx = (y * width + x) * 4;
            if bgra[idx] != 0 || bgra[idx + 1] != 0 || bgra[idx + 2] != 0 {
                return true;
            }
        }
    }
    false
}

/// Force interior alpha to 0xFF (GDI `PrintWindow`/`BitBlt` often leaves alpha zeroed) and
/// apply anti-aliased rounded corners (`radius` in px) with premultiplied RGB.
fn normalize_and_round_corners(bgra: &mut [u8], width: usize, height: usize, corner_radius: f32) {
    if width == 0 || height == 0 || bgra.len() < width * height * 4 {
        return;
    }
    for px in bgra[..width * height * 4].as_chunks_mut::<4>().0 {
        px[3] = 0xFF;
    }
    if corner_radius <= 0.5 {
        return;
    }
    let r = (corner_radius.ceil() as usize)
        .min(width / 2)
        .min(height / 2);
    if r == 0 {
        return;
    }
    let rf = corner_radius.min(r as f32);
    let apply_corner = |px_row: &mut [u8], x: usize, dx: f32, dy: f32| {
        let dist = dx.hypot(dy);
        let coverage = (rf + 0.5 - dist).clamp(0.0, 1.0);
        if coverage >= 0.999 {
            return;
        }
        let idx = x * 4;
        let a = (coverage * 255.0).round() as u8;
        px_row[idx] = (px_row[idx] as f32 * coverage).round() as u8;
        px_row[idx + 1] = (px_row[idx + 1] as f32 * coverage).round() as u8;
        px_row[idx + 2] = (px_row[idx + 2] as f32 * coverage).round() as u8;
        px_row[idx + 3] = a;
    };

    let stride = width * 4;
    for y in 0..r {
        let dy_top = rf - (y as f32 + 0.5);
        let row_top = &mut bgra[y * stride..(y + 1) * stride];
        for x in 0..r {
            let dx_left = rf - (x as f32 + 0.5);
            apply_corner(row_top, x, dx_left, dy_top);
            let rx = width - 1 - x;
            let dx_right = (rx as f32 + 0.5) - (width as f32 - rf);
            apply_corner(row_top, rx, dx_right, dy_top);
        }

        let by = height - 1 - y;
        let dy_bot = (by as f32 + 0.5) - (height as f32 - rf);
        let row_bot = &mut bgra[by * stride..(by + 1) * stride];
        for x in 0..r {
            let dx_left = rf - (x as f32 + 0.5);
            apply_corner(row_bot, x, dx_left, dy_bot);
            let rx = width - 1 - x;
            let dx_right = (rx as f32 + 0.5) - (width as f32 - rf);
            apply_corner(row_bot, rx, dx_right, dy_bot);
        }
    }
}

struct DibSurface {
    hdc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    width: usize,
    height: usize,
}

impl DibSurface {
    unsafe fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 || width > 16_384 || height > 16_384 {
            return None;
        }
        let hdc = CreateCompatibleDC(HDC::default());
        if hdc.is_invalid() {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(bitmap) = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(hdc);
            return None;
        };
        if bitmap.is_invalid() || bits.is_null() {
            let _ = DeleteDC(hdc);
            return None;
        }
        let old = SelectObject(hdc, HGDIOBJ(bitmap.0));
        Some(Self {
            hdc,
            bitmap,
            old,
            bits: bits.cast::<u8>(),
            width: width as usize,
            height: height as usize,
        })
    }

    unsafe fn slice(&self) -> &[u8] {
        std::slice::from_raw_parts(self.bits, self.width * self.height * 4)
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.old.is_invalid() {
                let _ = SelectObject(self.hdc, self.old);
            }
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.hdc);
        }
    }
}

struct SuppressNativeWindowAnimation {
    target: HWND,
    orig_min_animate: Option<i32>,
    disabled_dwm: bool,
}

impl SuppressNativeWindowAnimation {
    unsafe fn enter(target: HWND) -> Self {
        let mut disabled_dwm = false;
        if IsWindow(target).as_bool() {
            let force = BOOL(1);
            disabled_dwm = DwmSetWindowAttribute(
                target,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                &force as *const BOOL as *const c_void,
                std::mem::size_of::<BOOL>() as u32,
            )
            .is_ok();
        }
        let mut orig_min_animate = None;
        let mut ai = ANIMATIONINFO {
            cbSize: std::mem::size_of::<ANIMATIONINFO>() as u32,
            iMinAnimate: 0,
        };
        if SystemParametersInfoW(
            SPI_GETANIMATION,
            ai.cbSize,
            Some((&mut ai as *mut ANIMATIONINFO).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && ai.iMinAnimate != 0
        {
            let prev = ai.iMinAnimate;
            ai.iMinAnimate = 0;
            if SystemParametersInfoW(
                SPI_SETANIMATION,
                ai.cbSize,
                Some((&mut ai as *mut ANIMATIONINFO).cast::<c_void>()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
            {
                orig_min_animate = Some(prev);
            }
        }
        Self {
            target,
            orig_min_animate,
            disabled_dwm,
        }
    }
}

impl Drop for SuppressNativeWindowAnimation {
    fn drop(&mut self) {
        unsafe {
            if let Some(prev) = self.orig_min_animate.take() {
                let mut ai = ANIMATIONINFO {
                    cbSize: std::mem::size_of::<ANIMATIONINFO>() as u32,
                    iMinAnimate: prev,
                };
                let _ = SystemParametersInfoW(
                    SPI_SETANIMATION,
                    ai.cbSize,
                    Some((&mut ai as *mut ANIMATIONINFO).cast::<c_void>()),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                );
            }
            if self.disabled_dwm && IsWindow(self.target).as_bool() {
                let force = BOOL(0);
                let _ = DwmSetWindowAttribute(
                    self.target,
                    DWMWA_TRANSITIONS_FORCEDISABLED,
                    &force as *const BOOL as *const c_void,
                    std::mem::size_of::<BOOL>() as u32,
                );
            }
        }
    }
}

unsafe fn monitor_bounds_for_rect(rect: ScreenRect) -> Option<(ScreenRect, ScreenRect)> {
    let r = rect.to_rect();
    let monitor = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    GetMonitorInfoW(monitor, &mut info).as_bool().then_some((
        ScreenRect::from_rect(info.rcMonitor),
        ScreenRect::from_rect(info.rcWork),
    ))
}

unsafe fn window_extended_bounds(hwnd: HWND) -> Option<ScreenRect> {
    let mut rect = RECT::default();
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut rect as *mut RECT as *mut c_void,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok()
    {
        let sr = ScreenRect::from_rect(rect);
        if sr.is_valid_window_size() {
            return Some(sr);
        }
    }
    if GetWindowRect(hwnd, &mut rect).is_ok() {
        let sr = ScreenRect::from_rect(rect);
        if sr.is_valid_window_size() {
            return Some(sr);
        }
    }
    None
}

unsafe fn placement_info(hwnd: HWND) -> Option<(ScreenRect, ScreenRect, bool)> {
    let mut wp = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    if GetWindowPlacement(hwnd, &mut wp).is_err() {
        return None;
    }
    let monitor = MonitorFromRect(&wp.rcNormalPosition, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let has_info = GetMonitorInfoW(monitor, &mut info).as_bool();
    let maximized = (wp.flags & WPF_RESTORETOMAXIMIZED).0 != 0;
    if maximized && has_info {
        let sr = ScreenRect::from_rect(info.rcWork);
        return sr
            .is_valid_window_size()
            .then_some((sr, ScreenRect::from_rect(info.rcWork), true));
    }
    let sr = if has_info {
        workspace_rect_to_screen(wp.rcNormalPosition, info.rcMonitor, info.rcWork)
    } else {
        ScreenRect::from_rect(wp.rcNormalPosition)
    };
    let work = if has_info {
        ScreenRect::from_rect(info.rcWork)
    } else {
        sr
    };
    sr.is_valid_window_size().then_some((sr, work, false))
}

unsafe fn target_destination_rect(hwnd: HWND, dpi: f32) -> Option<ScreenRect> {
    if !IsWindow(hwnd).as_bool() {
        return None;
    }
    if !IsIconic(hwnd).as_bool() {
        return window_extended_bounds(hwnd);
    }
    let (sr, _, maximized) = placement_info(hwnd)?;
    if maximized {
        return Some(sr);
    }
    let has_thickframe = (GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME.0) != 0;
    Some(inset_normal_placement_rect(sr, has_thickframe, dpi))
}

unsafe fn capture_window_snapshot(
    dc: &ID2D1DeviceContext,
    target: HWND,
    ext_rect: ScreenRect,
    dpi: f32,
) -> Option<ID2D1Bitmap1> {
    let ext_w = ext_rect.width();
    let ext_h = ext_rect.height();
    let mut win_rect_raw = RECT::default();
    let mut cropped: Option<(Vec<u8>, usize, usize)> = None;

    if !IsHungAppWindow(target).as_bool() && GetWindowRect(target, &mut win_rect_raw).is_ok() {
        let win_rect = ScreenRect::from_rect(win_rect_raw);
        if let Some((sx, sy, cw, ch)) = compute_crop_rect(win_rect, ext_rect) {
            if let Some(dib) = DibSurface::new(win_rect.width(), win_rect.height()) {
                if PrintWindow(target, dib.hdc, PW_RENDERFULLCONTENT).as_bool() {
                    let src = dib.slice();
                    let cw_u = cw as usize;
                    let ch_u = ch as usize;
                    let sx_u = sx as usize;
                    let sy_u = sy as usize;
                    let mut out = vec![0u8; cw_u * ch_u * 4];
                    let src_stride = dib.width * 4;
                    let dst_stride = cw_u * 4;
                    for row in 0..ch_u {
                        let s_off = (sy_u + row) * src_stride + sx_u * 4;
                        let d_off = row * dst_stride;
                        out[d_off..d_off + dst_stride]
                            .copy_from_slice(&src[s_off..s_off + dst_stride]);
                    }
                    if has_visible_pixels(&out, cw_u, ch_u) {
                        cropped = Some((out, cw_u, ch_u));
                    }
                }
            }
        }
    }

    let (mut pixels, w, h) = match cropped {
        Some(v) => v,
        None => {
            let dib = DibSurface::new(ext_w, ext_h)?;
            let screen_dc = GetDC(HWND::default());
            if screen_dc.is_invalid() {
                return None;
            }
            let ok = BitBlt(
                dib.hdc,
                0,
                0,
                ext_w,
                ext_h,
                screen_dc,
                ext_rect.left,
                ext_rect.top,
                SRCCOPY,
            )
            .is_ok();
            let _ = ReleaseDC(HWND::default(), screen_dc);
            if !ok {
                return None;
            }
            (dib.slice().to_vec(), ext_w as usize, ext_h as usize)
        }
    };

    let corner_radius = if IsZoomed(target).as_bool() {
        0.0
    } else {
        (8.0 * dpi.max(1.0)).round().clamp(4.0, 24.0)
    };
    normalize_and_round_corners(&mut pixels, w, h, corner_radius);

    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        ..Default::default()
    };
    dc.CreateBitmap(
        D2D_SIZE_U {
            width: w as u32,
            height: h as u32,
        },
        Some(pixels.as_ptr().cast()),
        (w * 4) as u32,
        &props,
    )
    .ok()
}

fn rgba(rgb: (f32, f32, f32), a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: rgb.0,
        g: rgb.1,
        b: rgb.2,
        a: a.clamp(0.0, 1.0),
    }
}

/// Build an offscreen fallback window card bitmap for cache-miss restores (e.g. a window
/// minimized from its own titlebar button) or restricted capture targets.
unsafe fn render_fallback_card_bitmap(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    dest: ScreenRect,
    icon: Option<&ID2D1Bitmap1>,
    theme: ThemePreset,
    dpi: f32,
) -> Option<ID2D1Bitmap1> {
    let dest_w = dest.width() as f32;
    let dest_h = dest.height() as f32;
    let scale = (640.0 / dest_w.max(dest_h)).min(1.0);
    let bw = (dest_w * scale).round().max(64.0) as u32;
    let bh = (dest_h * scale).round().max(64.0) as u32;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
        ..Default::default()
    };
    let bmp = dc
        .CreateBitmap(
            D2D_SIZE_U {
                width: bw,
                height: bh,
            },
            None,
            0,
            &props,
        )
        .ok()?;
    let prev_target = dc.GetTarget().ok();
    dc.SetTarget(&bmp);
    dc.BeginDraw();
    dc.Clear(Some(&D2D1_COLOR_F {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    }));

    let w = bw as f32;
    let h = bh as f32;
    let radius = (8.0 * dpi.max(1.0) * scale).clamp(4.0, 18.0);
    let light = theme.is_light();
    let card = D2D_RECT_F {
        left: 0.5,
        top: 0.5,
        right: w - 0.5,
        bottom: h - 0.5,
    };
    let rr = D2D1_ROUNDED_RECT {
        rect: card,
        radiusX: radius,
        radiusY: radius,
    };
    let body_rgb = match theme {
        ThemePreset::Contrast => (0.04, 0.04, 0.04),
        ThemePreset::Glass => (0.985, 0.972, 0.950),
        ThemePreset::Macos => (0.945, 0.955, 0.975),
        ThemePreset::MacosDark => (0.13, 0.145, 0.18),
        ThemePreset::Compact | ThemePreset::Solid => (0.12, 0.125, 0.14),
    };
    brush.SetColor(&rgba(
        body_rgb,
        if theme == ThemePreset::Contrast {
            0.96
        } else {
            0.92
        },
    ));
    dc.FillRoundedRectangle(&rr, brush);

    if h > 64.0 && theme != ThemePreset::Contrast {
        let bar_h = (28.0 * dpi.max(1.0) * scale).min(h * 0.18);
        let bar = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 1.5,
                top: 1.5,
                right: w - 1.5,
                bottom: bar_h,
            },
            radiusX: (radius - 1.0).max(1.0),
            radiusY: (radius - 1.0).max(1.0),
        };
        let sheen_rgb = if light {
            (1.0, 1.0, 1.0)
        } else {
            (0.85, 0.90, 1.0)
        };
        brush.SetColor(&rgba(sheen_rgb, if light { 0.36 } else { 0.08 }));
        dc.FillRoundedRectangle(&bar, brush);
    }

    if theme == ThemePreset::Contrast {
        brush.SetColor(&rgba((1.0, 0.86, 0.18), 0.95));
        dc.DrawRoundedRectangle(&rr, brush, 1.5, None);
    } else {
        brush.SetColor(&rgba((0.0, 0.0, 0.0), if light { 0.14 } else { 0.34 }));
        dc.DrawRoundedRectangle(&rr, brush, 1.0, None);
        let inner = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 1.5,
                top: 1.5,
                right: w - 1.5,
                bottom: h - 1.5,
            },
            radiusX: (radius - 1.0).max(1.0),
            radiusY: (radius - 1.0).max(1.0),
        };
        brush.SetColor(&rgba((1.0, 1.0, 1.0), if light { 0.72 } else { 0.22 }));
        dc.DrawRoundedRectangle(&inner, brush, 1.0, None);
    }

    if let Some(bmp_icon) = icon {
        let side = (w.min(h) * 0.28).clamp(36.0, 96.0);
        let cx = w * 0.5;
        let cy = h * 0.5;
        let src = bmp_icon.GetSize();
        let dest_icon = if src.width > 0.0 && src.height > 0.0 {
            let s = (side / src.width).min(side / src.height);
            let fw = src.width * s;
            let fh = src.height * s;
            D2D_RECT_F {
                left: cx - fw * 0.5,
                top: cy - fh * 0.5,
                right: cx + fw * 0.5,
                bottom: cy + fh * 0.5,
            }
        } else {
            D2D_RECT_F {
                left: cx - side * 0.5,
                top: cy - side * 0.5,
                right: cx + side * 0.5,
                bottom: cy + side * 0.5,
            }
        };
        dc.DrawBitmap(
            bmp_icon,
            Some(&dest_icon),
            1.0,
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            None,
            None,
        );
    }

    let ok = dc.EndDraw(None, None).is_ok();
    dc.SetTarget(prev_target.as_ref());
    ok.then_some(bmp)
}

unsafe fn ensure_surface(owner: HWND, monitor_rect: ScreenRect) -> bool {
    let w = monitor_rect.width() as u32;
    let h = monitor_rect.height() as u32;
    if w == 0 || h == 0 {
        return false;
    }
    MANAGER.with(|cell| {
        let mut mgr = cell.borrow_mut();
        if let Some(surface) = mgr.surface.as_mut() {
            if IsWindow(surface.hwnd).as_bool() {
                if surface.monitor_rect == monitor_rect {
                    return true;
                }
                let insert_after = if IsWindow(owner).as_bool() {
                    owner
                } else {
                    HWND_TOPMOST
                };
                if SetWindowPos(
                    surface.hwnd,
                    insert_after,
                    monitor_rect.left,
                    monitor_rect.top,
                    w as i32,
                    h as i32,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                )
                .is_ok()
                    && surface.glass.resize(w, h).is_ok()
                {
                    surface.monitor_rect = monitor_rect;
                    return true;
                }
            }
            if IsWindow(surface.hwnd).as_bool() {
                let _ = DestroyWindow(surface.hwnd);
            }
            mgr.surface = None;
        }

        let Some(instance) = GetModuleHandleW(None).ok().map(HINSTANCE::from) else {
            return false;
        };
        if !CLASS_REGISTERED.swap(true, Ordering::Relaxed) {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(overlay_wndproc),
                hInstance: instance,
                lpszClassName: w!("FeatherDockLaunchAnim"),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
        }
        // Unowned popup (`HWND::default()`) so Win32 does not force the overlay above the
        // Dock owner window; `SetWindowPos` places it directly beneath `owner` in TOPMOST.
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_TRANSPARENT
                | WS_EX_NOREDIRECTIONBITMAP,
            w!("FeatherDockLaunchAnim"),
            w!("FeatherDockLaunchAnim"),
            WS_POPUP,
            monitor_rect.left,
            monitor_rect.top,
            w as i32,
            h as i32,
            HWND::default(),
            None,
            instance,
            None,
        ) else {
            return false;
        };
        let shared = crate::dock_shared_gpu(owner);
        let shared_ref = shared.as_ref().map(|(d3d, d2d)| (d3d, d2d));
        let Ok(glass) = Glass::new(hwnd, w, h, shared_ref, false) else {
            let _ = DestroyWindow(hwnd);
            return false;
        };
        let Ok(brush) = glass.dc().CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            },
            None,
        ) else {
            let _ = DestroyWindow(hwnd);
            return false;
        };
        mgr.surface = Some(OverlaySurface {
            hwnd,
            monitor_rect,
            glass,
            brush,
        });
        true
    })
}

unsafe fn reveal_overlay_below_dock(overlay: HWND, dock_owner: HWND, monitor_rect: ScreenRect) {
    let insert_after = if IsWindow(dock_owner).as_bool() {
        dock_owner
    } else {
        HWND_TOPMOST
    };
    let _ = SetWindowPos(
        overlay,
        insert_after,
        monitor_rect.left,
        monitor_rect.top,
        monitor_rect.width(),
        monitor_rect.height(),
        SWP_SHOWWINDOW | SWP_NOACTIVATE,
    );
}

unsafe fn reassert_overlay_below_dock(overlay: HWND, dock_owner: HWND) {
    if !IsWindow(overlay).as_bool() {
        return;
    }
    let insert_after = if IsWindow(dock_owner).as_bool() {
        dock_owner
    } else {
        HWND_TOPMOST
    };
    let _ = SetWindowPos(
        overlay,
        insert_after,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
    );
}

unsafe fn render_genie_frame(
    surface: &OverlaySurface,
    bitmap: &ID2D1Bitmap1,
    window_rect: ScreenRect,
    icon_rect: ScreenRect,
    progress: f32,
    opacity: f32,
) -> bool {
    let dc = surface.glass.dc();
    dc.BeginDraw();
    draw_genie_bitmap(
        dc,
        surface.monitor_rect,
        bitmap,
        window_rect,
        icon_rect,
        progress,
        opacity,
    );
    surface.glass.present().is_ok()
}

unsafe fn draw_genie_bitmap(
    dc: &ID2D1DeviceContext,
    monitor_rect: ScreenRect,
    bitmap: &ID2D1Bitmap1,
    window_rect: ScreenRect,
    icon_rect: ScreenRect,
    progress: f32,
    opacity: f32,
) {
    let ox = monitor_rect.left as f32;
    let oy = monitor_rect.top as f32;
    dc.Clear(Some(&D2D1_COLOR_F {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    }));

    let alpha = opacity.clamp(0.0, 1.0);
    if alpha > 0.004 {
        let bmp_size = bitmap.GetSize();
        let src_w = bmp_size.width.max(1.0);
        let src_h = bmp_size.height.max(1.0);
        let p = progress.clamp(0.0, 1.0);

        if p <= 0.0005 {
            let dest = D2D_RECT_F {
                left: window_rect.left as f32 - ox,
                top: window_rect.top as f32 - oy,
                right: window_rect.right as f32 - ox,
                bottom: window_rect.bottom as f32 - oy,
            };
            dc.DrawBitmap(
                bitmap,
                Some(&dest),
                alpha,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            );
        } else {
            let unit = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: 1.0,
                bottom: 1.0,
            };
            let edges = genie_edges(window_rect, icon_rect, p);
            // As the funnel collapses, several edges can snap to one scanline. Map the
            // remaining rows over the whole source so no bands of window content drop out.
            let height = (edges[GENIE_STRIPS].y - edges[0].y).max(1.0);
            for pair in edges.windows(2) {
                let (top, bottom) = (pair[0], pair[1]);
                if bottom.y <= top.y {
                    continue;
                }
                let src = D2D_RECT_F {
                    left: 0.0,
                    top: src_h * ((top.y - edges[0].y) / height),
                    right: src_w,
                    bottom: src_h * ((bottom.y - edges[0].y) / height),
                };
                let transform = strip_projection(top, bottom, ox, oy);
                dc.DrawBitmap(
                    bitmap,
                    Some(&unit),
                    alpha,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    Some(&src),
                    Some(&transform),
                );
            }
        }
    }
}

unsafe fn clear_and_hide_locked(mgr: &mut LaunchAnimManager) {
    mgr.active = None;
    if let Some(surface) = mgr.surface.as_ref() {
        let dc = surface.glass.dc();
        dc.BeginDraw();
        dc.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));
        let _ = surface.glass.present();
        if IsWindow(surface.hwnd).as_bool() {
            let _ = ShowWindow(surface.hwnd, SW_HIDE);
        }
    }
    ACTIVE.store(false, Ordering::Relaxed);
}

fn cache_snapshot_locked(
    mgr: &mut LaunchAnimManager,
    hwnd: isize,
    bitmap: ID2D1Bitmap1,
    bounds: ScreenRect,
    maximized: bool,
) {
    mgr.snapshots.retain(|s| s.hwnd != hwnd);
    if mgr.snapshots.len() >= MAX_CACHED_SNAPSHOTS {
        mgr.snapshots.remove(0);
    }
    mgr.snapshots.push(WindowSnapshot {
        hwnd,
        bitmap,
        bounds,
        maximized,
    });
}

/// Remove cached snapshots whose underlying HWNDs have been closed.
pub unsafe fn prune_closed_snapshots() {
    MANAGER.with(|cell| {
        let mut mgr = cell.borrow_mut();
        mgr.snapshots
            .retain(|s| IsWindow(HWND(s.hwnd as *mut c_void)).as_bool());
    });
}

/// Capture the real window into a GPU bitmap and run a macOS Genie minimize into the Dock
/// icon while silently minimizing the underlying window behind the synchronized overlay.
pub unsafe fn start_minimize_to_dock(
    owner: HWND,
    target_raw: isize,
    icon_rect: ScreenRect,
    icon: Option<ID2D1Bitmap1>,
    theme: ThemePreset,
    dpi: f32,
) -> bool {
    let target = HWND(target_raw as *mut c_void);
    if !IsWindow(target).as_bool() || IsIconic(target).as_bool() {
        return false;
    }
    let Some(src_rect) = window_extended_bounds(target) else {
        return false;
    };
    let Some((monitor_rect, _)) =
        monitor_bounds_for_rect(src_rect).or_else(|| monitor_bounds_for_rect(icon_rect))
    else {
        return false;
    };

    if !ensure_surface(owner, monitor_rect) {
        return false;
    }

    let maximized = IsZoomed(target).as_bool();
    let prep = MANAGER.with(|cell| {
        let mut mgr = cell.borrow_mut();
        let (bitmap, real_capture) = {
            let surface = mgr.surface.as_ref()?;
            let dc = surface.glass.dc();
            let captured = capture_window_snapshot(dc, target, src_rect, dpi);
            let real_capture = captured.is_some();
            let bitmap = captured.or_else(|| {
                render_fallback_card_bitmap(dc, &surface.brush, src_rect, icon.as_ref(), theme, dpi)
            })?;
            let ok = render_genie_frame(surface, &bitmap, src_rect, icon_rect, 0.0, 1.0);
            if !ok {
                return None;
            }
            let _ = DwmFlush();
            reveal_overlay_below_dock(surface.hwnd, owner, surface.monitor_rect);
            let _ = DwmFlush();
            (bitmap, real_capture)
        };
        if real_capture {
            cache_snapshot_locked(&mut mgr, target_raw, bitmap.clone(), src_rect, maximized);
        }
        Some(bitmap)
    });
    let Some(bitmap) = prep else {
        return false;
    };

    {
        let _guard = SuppressNativeWindowAnimation::enter(target);
        windows_list::minimize_window_reliable(target_raw);
        let _ = DwmFlush();
    }

    MANAGER.with(|cell| {
        let mut mgr = cell.borrow_mut();
        mgr.active = Some(ActiveTransition {
            owner,
            phase: Phase::Animating(GenieMotion::new(
                TransitionKind::MinimizeToDock,
                0.0,
                Instant::now(),
            )),
            target_raw,
            window_rect: src_rect,
            icon_rect,
            bitmap,
        });
    });
    ACTIVE.store(true, Ordering::Relaxed);
    true
}

/// Play a macOS Genie restore from the Dock icon up to the window's destination bounds
/// (using the cached live window snapshot if available), then silently restore the real
/// window behind the pixel-exact overlay and dissolve cleanly.
pub unsafe fn start_restore_from_dock(
    owner: HWND,
    target_raw: isize,
    icon_rect: ScreenRect,
    icon: Option<ID2D1Bitmap1>,
    theme: ThemePreset,
    dpi: f32,
) -> bool {
    let target = HWND(target_raw as *mut c_void);
    if !IsWindow(target).as_bool() || !IsIconic(target).as_bool() {
        return false;
    }
    let Some(fallback_dest) = target_destination_rect(target, dpi) else {
        return false;
    };
    let placement = placement_info(target);
    let Some((monitor_rect, _)) =
        monitor_bounds_for_rect(fallback_dest).or_else(|| monitor_bounds_for_rect(icon_rect))
    else {
        return false;
    };

    if !ensure_surface(owner, monitor_rect) {
        return false;
    }

    let ok = MANAGER.with(|cell| {
        let mut mgr = cell.borrow_mut();
        let cached = mgr
            .snapshots
            .iter()
            .position(|s| s.hwnd == target_raw)
            .map(|idx| {
                let s = mgr.snapshots.remove(idx);
                mgr.snapshots.push(WindowSnapshot {
                    hwnd: s.hwnd,
                    bitmap: s.bitmap.clone(),
                    bounds: s.bounds,
                    maximized: s.maximized,
                });
                (s.bitmap, s.bounds, s.maximized)
            });

        let (bitmap, dest) = if let Some((bmp, cached_bounds, cached_max)) = cached {
            let same_placement = placement.is_some_and(|(_, work, is_max)| {
                is_max == cached_max
                    && monitor_bounds_for_rect(cached_bounds)
                        .is_some_and(|(_, cwork)| cwork == work)
            });
            (
                bmp,
                if same_placement {
                    cached_bounds
                } else {
                    fallback_dest
                },
            )
        } else {
            let Some(surface) = mgr.surface.as_ref() else {
                return false;
            };
            let Some(bmp) = render_fallback_card_bitmap(
                surface.glass.dc(),
                &surface.brush,
                fallback_dest,
                icon.as_ref(),
                theme,
                dpi,
            ) else {
                return false;
            };
            (bmp, fallback_dest)
        };

        let Some(surface) = mgr.surface.as_ref() else {
            return false;
        };
        if !render_genie_frame(surface, &bitmap, dest, icon_rect, 1.0, genie_opacity(1.0)) {
            return false;
        }
        let _ = DwmFlush();
        reveal_overlay_below_dock(surface.hwnd, owner, surface.monitor_rect);
        mgr.active = Some(ActiveTransition {
            owner,
            phase: Phase::Animating(GenieMotion::new(
                TransitionKind::RestoreFromDock,
                1.0,
                Instant::now(),
            )),
            target_raw,
            window_rect: dest,
            icon_rect,
            bitmap,
        });
        true
    });
    if ok {
        ACTIVE.store(true, Ordering::Relaxed);
    }
    ok
}

/// A single-window click toggles its intended destination. A grouped app click only
/// activates. Keep the same pixels and anchor until the native restore has happened.
pub unsafe fn handle_window_click(target_raw: isize, toggle: bool, iconic: bool) -> bool {
    if !is_active() {
        return false;
    }
    MANAGER.with(|cell| {
        let mut mgr = cell.borrow_mut();
        if let Some(active) = mgr.active.as_mut() {
            if active.target_raw == target_raw && iconic {
                if let Phase::Animating(motion) = &mut active.phase {
                    motion.click(toggle, Instant::now());
                    return true;
                }
            }
        }
        clear_and_hide_locked(&mut mgr);
        false
    })
}

/// Advance the active Genie transition by one VSync frame. Returns `true` while still active.
pub unsafe fn animate_frame() -> bool {
    if !is_active() {
        return false;
    }

    enum StepOutcome {
        Done,
        Continue,
        Activate(isize),
        CommitRestore {
            target_raw: isize,
            overlay: HWND,
            owner: HWND,
        },
    }

    let outcome = MANAGER.with(|cell| {
        let mut mgr = cell.borrow_mut();
        let LaunchAnimManager {
            surface,
            active,
            snapshots,
        } = &mut *mgr;
        let (Some(active), Some(surface)) = (active.as_mut(), surface.as_ref()) else {
            clear_and_hide_locked(&mut mgr);
            return StepOutcome::Done;
        };
        let now = Instant::now();
        let (progress, opacity, commit_restore) = match active.phase {
            Phase::Animating(motion) => {
                let (progress, finished) = motion.sample(now);
                if finished && motion.kind == TransitionKind::MinimizeToDock {
                    clear_and_hide_locked(&mut mgr);
                    return StepOutcome::Done;
                }
                (progress, genie_opacity(progress), finished)
            }
            Phase::Settling(started_at) => {
                let elapsed = now - started_at;
                if elapsed >= SETTLE_DURATION {
                    clear_and_hide_locked(&mut mgr);
                    return StepOutcome::Done;
                }
                (
                    0.0,
                    settle_opacity(elapsed.as_secs_f32() / SETTLE_DURATION.as_secs_f32()),
                    false,
                )
            }
        };

        if !render_genie_frame(
            surface,
            &active.bitmap,
            active.window_rect,
            active.icon_rect,
            progress,
            opacity,
        ) {
            let pending = active.pending_restore();
            clear_and_hide_locked(&mut mgr);
            return pending.map_or(StepOutcome::Done, StepOutcome::Activate);
        }
        if commit_restore {
            let _ = DwmFlush();
            active.phase = Phase::Settling(Instant::now());
            snapshots.retain(|s| s.hwnd != active.target_raw);
            return StepOutcome::CommitRestore {
                target_raw: active.target_raw,
                overlay: surface.hwnd,
                owner: active.owner,
            };
        }
        if let Phase::Animating(motion) = &mut active.phase {
            motion.presented = progress;
        }
        StepOutcome::Continue
    });

    match outcome {
        StepOutcome::Done => false,
        StepOutcome::Continue => true,
        StepOutcome::Activate(raw) => {
            windows_list::activate_from_dock(raw);
            false
        }
        StepOutcome::CommitRestore {
            target_raw,
            overlay,
            owner,
        } => {
            let target = HWND(target_raw as *mut c_void);
            let _guard = SuppressNativeWindowAnimation::enter(target);
            windows_list::restore_behind_overlay(target_raw, overlay);
            reassert_overlay_below_dock(overlay, owner);
            let _ = DwmFlush();
            true
        }
    }
}

/// Finish the requested native action immediately when animations are disabled.
pub unsafe fn cancel_and_flush() {
    if !is_active() {
        return;
    }
    let pending = MANAGER.with(|cell| {
        let mut mgr = cell.borrow_mut();
        let pending = mgr
            .active
            .as_ref()
            .and_then(ActiveTransition::pending_restore);
        if let Some(target_raw) = pending {
            mgr.snapshots.retain(|s| s.hwnd != target_raw);
        }
        clear_and_hide_locked(&mut mgr);
        pending
    });
    if let Some(target_raw) = pending {
        windows_list::activate_from_dock(target_raw);
    }
}

/// A superseding click or fullscreen app owns focus. Leave an uncommitted target minimized.
pub unsafe fn discard() {
    if is_active() {
        MANAGER.with(|cell| clear_and_hide_locked(&mut cell.borrow_mut()));
    }
}

/// Release shared GPU resources and destroy the overlay window (called on shutdown and
/// before GPU device recovery).
pub unsafe fn shutdown() {
    let pending = MANAGER.with(|cell| {
        let mut mgr = cell.borrow_mut();
        let pending = mgr
            .active
            .as_ref()
            .and_then(ActiveTransition::pending_restore);
        mgr.active = None;
        // Drop cached `ID2D1Bitmap1` handles before tearing down the shared D2D device.
        mgr.snapshots.clear();
        if let Some(surface) = mgr.surface.take() {
            let hwnd = surface.hwnd;
            drop(surface);
            if IsWindow(hwnd).as_bool() {
                let _ = DestroyWindow(hwnd);
            }
        }
        ACTIVE.store(false, Ordering::Relaxed);
        pending
    });
    if let Some(target_raw) = pending {
        windows_list::activate_from_dock(target_raw);
    }
}

extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_window() -> ScreenRect {
        ScreenRect {
            left: 200,
            top: 120,
            right: 1200,
            bottom: 820,
        }
    }

    fn sample_icon() -> ScreenRect {
        ScreenRect {
            left: 880,
            top: 980,
            right: 940,
            bottom: 1040,
        }
    }

    #[test]
    fn rapid_toggles_reverse_from_the_last_presented_frame() {
        use TransitionKind::*;
        let start = Instant::now();
        for (initial, from) in [(MinimizeToDock, 0.0), (RestoreFromDock, 1.0)] {
            let mut motion = GenieMotion::new(initial, from, start);
            let mut now = start;
            for delay in [128, 12, 24, 9, 16] {
                let frame_at = now + Duration::from_millis(delay);
                let (presented, finished) = motion.sample(frame_at);
                assert!(!finished);
                motion.presented = presented;
                let old_kind = motion.kind;
                now = frame_at + Duration::from_millis(9);
                motion.click(true, now);
                assert_ne!(motion.kind, old_kind);
                assert_eq!(motion.sample(now), (presented, false));
                let next = motion.sample(now + Duration::from_millis(1)).0;
                assert_eq!(next > presented, motion.kind == MinimizeToDock);
            }
            let endpoint = if initial == MinimizeToDock { 0.0 } else { 1.0 };
            assert_eq!(motion.sample(now + GENIE_DURATION), (endpoint, true));
        }
        // Multiple input messages can be dispatched before the next frame.
        let mut motion = GenieMotion::new(RestoreFromDock, 1.0, start);
        motion.click(true, start);
        assert_eq!(motion.sample(start), (1.0, true));
        motion.click(true, start);
        assert_eq!(motion.sample(start), (1.0, false));
    }

    #[test]
    fn superseding_click_drops_the_old_restore_and_group_activation_keeps_its_clock() -> Result<()>
    {
        use windows::Win32::Graphics::{Direct3D::D3D_DRIVER_TYPE_WARP, Dxgi::IDXGIDevice};
        unsafe {
            let dxgi: IDXGIDevice = crate::glass::create_device(D3D_DRIVER_TYPE_WARP)?.cast()?;
            let dc = D2D1CreateDevice(&dxgi, None)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let bitmap = dc.CreateBitmap(
                D2D_SIZE_U {
                    width: 1,
                    height: 1,
                },
                None,
                0,
                &D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    ..Default::default()
                },
            )?;
            let start = Instant::now();
            let seed = |phase| {
                MANAGER.with(|cell| {
                    cell.borrow_mut().active = Some(ActiveTransition {
                        owner: HWND::default(),
                        phase,
                        target_raw: 42,
                        window_rect: sample_window(),
                        icon_rect: sample_icon(),
                        bitmap: bitmap.clone(),
                    })
                });
                ACTIVE.store(true, Ordering::Relaxed);
            };
            let pending = || {
                MANAGER.with(|cell| {
                    cell.borrow()
                        .active
                        .as_ref()
                        .and_then(ActiveTransition::pending_restore)
                })
            };
            seed(Phase::Animating(GenieMotion::new(
                TransitionKind::RestoreFromDock,
                1.0,
                start,
            )));
            assert!(handle_window_click(42, false, true));
            MANAGER.with(|cell| {
                let mgr = cell.borrow();
                let Phase::Animating(motion) = mgr.active.as_ref().unwrap().phase else {
                    panic!()
                };
                assert_eq!(motion.started_at, start);
            });
            assert!(handle_window_click(42, true, true));
            assert_eq!(pending(), None);
            assert!(handle_window_click(42, false, true));
            assert_eq!(pending(), Some(42));
            assert!(!handle_window_click(43, true, false));
            assert_eq!(pending(), None);
            assert!(!animate_frame());

            seed(Phase::Settling(start));
            assert_eq!(pending(), None);
            assert!(!handle_window_click(42, true, false));
            assert!(!animate_frame());
        }
        Ok(())
    }

    #[test]
    fn genie_render_has_smooth_sides_and_no_translucent_seams() -> Result<()> {
        use windows::Win32::Graphics::{Direct3D::D3D_DRIVER_TYPE_WARP, Dxgi::IDXGIDevice};

        unsafe {
            let d3d = crate::glass::create_device(D3D_DRIVER_TYPE_WARP)?;
            let dxgi: IDXGIDevice = d3d.cast()?;
            let dc = D2D1CreateDevice(&dxgi, None)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetDpi(96.0, 96.0);
            let mut props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            // Red encodes source X and blue encodes Y, so the readback also detects
            // a correctly shaped funnel with a flipped, cropped or repeated texture.
            let gradient: Vec<_> = (0..=255u8)
                .flat_map(|y| (0..=255u8).map(move |x| [y, 255, x, 255]))
                .collect();
            let source = dc.CreateBitmap(
                D2D_SIZE_U {
                    width: 256,
                    height: 256,
                },
                Some(gradient.as_ptr().cast()),
                1024,
                &props,
            )?;
            let size = D2D_SIZE_U {
                width: 1100,
                height: 930,
            };
            props.bitmapOptions = D2D1_BITMAP_OPTIONS_TARGET;
            let target = dc.CreateBitmap(size, None, 0, &props)?;
            props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let readback = dc.CreateBitmap(size, None, 0, &props)?;
            let monitor = ScreenRect {
                left: 180,
                top: 110,
                right: 1280,
                bottom: 1040,
            };
            dc.SetTarget(&target);
            dc.BeginDraw();
            draw_genie_bitmap(
                &dc,
                monitor,
                &source,
                sample_window(),
                sample_icon(),
                0.45,
                0.5,
            );
            dc.EndDraw(None, None)?;
            dc.SetTarget(None::<&ID2D1Image>);
            readback.CopyFromBitmap(None, &target, None)?;
            let map = readback.Map(D2D1_MAP_OPTIONS_READ)?;
            let mut previous = None;
            let mut max_step = 0;
            let mut antialiased_rows = 0;
            let mut seams = 0;
            let edges = genie_edges(sample_window(), sample_icon(), 0.45);
            let height = edges[GENIE_STRIPS].y - edges[0].y;
            for y in 360..710 {
                let row = std::slice::from_raw_parts(
                    map.bits.add(y * map.pitch as usize).cast::<[u8; 4]>(),
                    size.width as usize,
                );
                let mut alpha = row.iter().map(|p| p[3]);
                let left = alpha.clone().position(|a| a >= 64).expect("left side");
                let right = alpha.clone().rposition(|a| a >= 64).expect("right side");
                if let Some((l, r)) = previous {
                    max_step = max_step.max(left.abs_diff(l)).max(right.abs_diff(r));
                }
                previous = Some((left, right));
                antialiased_rows += usize::from(alpha.any(|a| (4..=123).contains(&a)));
                seams += usize::from(
                    row[left + 2..right - 1]
                        .iter()
                        .any(|p| !(127..=129).contains(&p[3])),
                );
                let expected_blue = ((y as f32 + 0.5 + monitor.top as f32 - edges[0].y) / height
                    * 127.5)
                    .round() as u8;
                for quarter in 1..=3 {
                    let x = left + (right - left) * quarter / 4;
                    assert!(
                        row[x][0].abs_diff(expected_blue) <= 2,
                        "source Y at row {y}"
                    );
                    assert!(
                        row[x][2].abs_diff(32 * quarter as u8) <= 2,
                        "source X at column {x}"
                    );
                }
            }
            readback.Unmap()?;
            eprintln!("maximum side step {max_step}px, antialiased rows {antialiased_rows}/350, rows with seams {seams}");
            assert!(max_step <= 2 && antialiased_rows >= 250 && seams == 0);
            Ok(())
        }
    }

    #[test]
    fn genie_boundary_exactness_and_icon_convergence() {
        let win = sample_window();
        let icon = sample_icon();

        let edges = genie_edges(win, icon, 0.0);
        let top0 = edges[0];
        let bot0 = edges[GENIE_STRIPS];
        assert_eq!(top0.left, win.left as f32);
        assert_eq!(top0.right, win.right as f32);
        assert_eq!(top0.y, win.top as f32);
        assert_eq!(bot0.y, win.bottom as f32);

        let dock_cx = (icon.left + icon.right) as f32 * 0.5;
        let dock_y = (icon.top as f32 + icon.height() as f32 * 0.28).round();
        let expected_half_w = (icon.width() as f32 * 0.68) * 0.5;
        let mid1 = genie_edges(win, icon, 1.0)[GENIE_STRIPS / 2];
        assert!(((mid1.left + mid1.right) * 0.5 - dock_cx).abs() < 0.05);
        assert!(((mid1.right - mid1.left) * 0.5 - expected_half_w).abs() < 0.05);
        assert!((mid1.y - dock_y).abs() <= 1.0);
    }

    #[test]
    fn genie_s_curve_narrows_smoothly_toward_dock() {
        let win = sample_window();
        let icon = sample_icon();
        let mut prev_width = f32::MAX;
        for (i, q) in genie_edges(win, icon, 0.45).iter().enumerate() {
            let w = q.right - q.left;
            assert!(
                w <= prev_width + 1e-3,
                "strip {i} widened ({w} > {prev_width}) down the funnel"
            );
            prev_width = w;
        }
        assert!(prev_width < (win.width() as f32) * 0.5);
    }

    #[test]
    fn genie_strips_share_exact_integer_edges_with_zero_gaps() {
        let win = sample_window();
        let icon = sample_icon();
        for p in [0.0, 0.15, 0.35, 0.65, 0.9] {
            for pair in genie_edges(win, icon, p).windows(2) {
                assert_eq!(pair[0].y.fract(), 0.0);
                assert!(pair[1].y >= pair[0].y);
                assert!(pair[0].right > pair[0].left);
            }
        }
    }

    #[test]
    fn genie_falls_back_cleanly_when_icon_is_above_window_top() {
        let win = ScreenRect {
            left: 300,
            top: 400,
            right: 1100,
            bottom: 900,
        };
        let top_icon = ScreenRect {
            left: 600,
            top: 40,
            right: 650,
            bottom: 90,
        };
        let mid = genie_edges(win, top_icon, 0.5)[GENIE_STRIPS / 2];
        assert!(mid.right > mid.left);
        assert!(mid.right - mid.left < win.width() as f32);
    }

    #[test]
    fn genie_and_settle_opacities_hold_and_dissolve_cleanly() {
        assert_eq!(genie_opacity(0.0), 1.0);
        assert_eq!(genie_opacity(0.86), 1.0);
        assert!(genie_opacity(0.93) > 0.1 && genie_opacity(0.93) < 0.9);
        assert!(genie_opacity(1.0) <= 0.001);

        assert_eq!(settle_opacity(0.0), 1.0);
        assert_eq!(settle_opacity(0.25), 1.0);
        assert!(settle_opacity(0.6) > 0.1 && settle_opacity(0.6) < 0.9);
        assert!(settle_opacity(1.0) <= 0.001);
    }

    #[test]
    fn crop_rect_handles_invisible_frame_shadow_offsets() {
        let win_rect = ScreenRect {
            left: 93,
            top: 100,
            right: 1107,
            bottom: 807,
        };
        let ext_rect = ScreenRect {
            left: 100,
            top: 100,
            right: 1100,
            bottom: 800,
        };
        assert_eq!(
            compute_crop_rect(win_rect, ext_rect),
            Some((7, 0, 1000, 700))
        );
        assert_eq!(
            compute_crop_rect(
                ScreenRect {
                    left: 0,
                    top: 0,
                    right: 10,
                    bottom: 10
                },
                ext_rect
            ),
            None
        );
    }

    #[test]
    fn has_visible_pixels_detects_non_zero_and_rejects_all_black() {
        let mut buf = vec![0u8; 24 * 24 * 4];
        assert!(!has_visible_pixels(&buf, 24, 24));
        buf[(12 * 24 + 12) * 4 + 2] = 12; // dark-mode pixel
        assert!(has_visible_pixels(&buf, 24, 24));
    }

    #[test]
    fn normalize_and_round_corners_sets_interior_alpha_and_transparent_tips() {
        let (w, h) = (32usize, 32usize);
        let mut buf = vec![0u8; w * h * 4];
        for px in buf.as_chunks_mut::<4>().0 {
            px[0] = 200;
            px[1] = 150;
            px[2] = 100;
            px[3] = 0;
        }
        normalize_and_round_corners(&mut buf, w, h, 8.0);
        // Center pixel becomes fully opaque while preserving color.
        let center = (16 * w + 16) * 4;
        assert_eq!(buf[center + 3], 255);
        assert_eq!(buf[center], 200);
        // Very outer corner tip (0, 0) is clipped transparent and premultiplied.
        assert_eq!(buf[3], 0);
        assert_eq!(buf[0], 0);
        assert_eq!(buf[((h - 1) * w + (w - 1)) * 4 + 3], 0);
    }

    #[test]
    fn workspace_coordinates_and_thickframe_inset_adjust_properly() {
        let normal = RECT {
            left: 40,
            top: 20,
            right: 840,
            bottom: 620,
        };
        let monitor = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let work = RECT {
            left: 60,
            top: 30,
            right: 1920,
            bottom: 1080,
        };
        let screen = workspace_rect_to_screen(normal, monitor, work);
        assert_eq!(
            screen,
            ScreenRect {
                left: 100,
                top: 50,
                right: 900,
                bottom: 650,
            }
        );
        let inset = inset_normal_placement_rect(screen, true, 1.0);
        assert_eq!(
            inset,
            ScreenRect {
                left: 107,
                top: 50,
                right: 893,
                bottom: 643,
            }
        );
    }

    #[test]
    fn strip_projection_stays_finite_and_maps_trapezoid_corners() {
        let top = StripEdge {
            left: 200.0,
            right: 800.0,
            y: 300.0,
        };
        let bottom = StripEdge {
            left: 350.0,
            right: 650.0,
            y: 320.0,
        };
        let ox = 100.0;
        let oy = 50.0;
        let m = strip_projection(top, bottom, ox, oy);
        let project = |u: f32, v: f32| -> (f32, f32) {
            let mm = unsafe { &m.Anonymous.Anonymous };
            let px = u * mm._11 + v * mm._21 + mm._41;
            let py = u * mm._12 + v * mm._22 + mm._42;
            let pw = u * mm._14 + v * mm._24 + mm._44;
            (px / pw, py / pw)
        };
        for ((u, v), (ex, ey)) in [
            ((0.0, 0.0), (top.left - ox, top.y - oy)),
            ((1.0, 0.0), (top.right - ox, top.y - oy)),
            ((0.0, 1.0), (bottom.left - ox, bottom.y - oy)),
            ((1.0, 1.0), (bottom.right - ox, bottom.y - oy)),
        ] {
            let (ax, ay) = project(u, v);
            assert!((ax - ex).abs() < 1e-3, "u={u}, v={v}: x {ax} != {ex}");
            assert!((ay - ey).abs() < 1e-3, "u={u}, v={v}: y {ay} != {ey}");
        }

        let zero_bottom = StripEdge {
            left: 500.0,
            right: 500.0,
            y: 340.0,
        };
        let deg = strip_projection(top, zero_bottom, ox, oy);
        let mm = unsafe { &deg.Anonymous.Anonymous };
        for val in [
            mm._11, mm._21, mm._22, mm._24, mm._33, mm._41, mm._42, mm._44,
        ] {
            assert!(val.is_finite(), "non-finite matrix entry: {val}");
        }
    }
}
