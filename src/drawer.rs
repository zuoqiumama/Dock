//! The app drawer: a frosted-glass popup, GPU-composited to match the dock, summoned
//! by the dock's "app grid" button. It lists every program sitting on the desktop
//! (the current user's Desktop plus the shared Public Desktop) as an icon grid — a
//! launcher you can use *instead* of desktop icons, so the desktop itself can be kept
//! clean. The desktop scan is cached and invalidated by a short TTL / desktop signature
//! so opening the drawer stays cheap without a background watcher.
//!
//! Like the control center it is its own top-level window (single-instance via
//! `PANEL_HWND`): it activates on open and closes on click-away, on Esc, on launching
//! an item, or when its toggle button is hit again. Long desktops scroll with the wheel.

use core::ffi::c_void;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use windows::core::*;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, ReleaseCapture, SetCapture, VK_ESCAPE, VK_LEFT, VK_RIGHT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::categories::{self, Categories};
use crate::content::fallback_visual;
use crate::desktop_scan::{self, Pidl};
use crate::drawer_layout::{self, Layout, Section, SectionKind};
use crate::glass::Glass;
use crate::menu_style::MenuIcon;
use crate::theme::SurfaceTheme;

/// Cursor travel (device px) before a press turns into a drag rather than a click.
const DRAG_THRESHOLD: f32 = 6.0;

#[derive(Clone, Copy, PartialEq)]
enum HeaderAction {
    Rename,
    Delete,
}

/// In-flight drag of a program tile between categories.
struct DragState {
    entry: usize, // index into `entries`; its source tile is dimmed
    start_x: f32,
    start_y: f32,
    cur_x: f32,
    cur_y: f32,
    active: bool, // crossed the movement threshold
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PanelMotion {
    alpha: f32,
    e: f32,
}

impl PanelMotion {
    const HIDDEN: Self = Self { alpha: 0.0, e: 0.0 };
    const VISIBLE: Self = Self { alpha: 1.0, e: 1.0 };
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ReopenGuard {
    owner: isize,
    tick: u32,
}

// --- layout, in logical px @96dpi (multiplied by dpi for device px) ---
const LPAD: f32 = 16.0; // left/right padding
const BPAD: f32 = 10.0; // bottom padding below the fixed footer
const HEADER_H: f32 = 90.0; // title and search above the grid
const COLS: usize = 5;
const CELL_W: f32 = 86.0;
const CELL_H: f32 = 69.0;
const ICON: f32 = 34.0;
const ICON_TOP: f32 = 8.0;
const LABEL_TOP: f32 = ICON_TOP + ICON + 4.0;
const LABEL_INSET: f32 = 2.0;
const LABEL_BOTTOM_PAD: f32 = 4.0;
const GAP_X: f32 = 4.0;
const GAP_Y: f32 = 2.0;
const OPEN_ANIM_SECS: f32 = 0.26;
const CLOSE_ANIM_SECS: f32 = 0.13;
/// How far (device px @96dpi) the panel rises into place as it pops open.
const RISE: f32 = 12.0;
const SECTION_H: f32 = 26.0; // per-category header row height
const SECTION_GAP: f32 = 6.0; // vertical gap between category sections
const ADD_H: f32 = 34.0; // fixed footer with the "new category" button
/// Ignore a re-open landing right after a click-away close (avoids button-toggle flicker).
const REOPEN_GUARD_MS: u32 = 220;

/// How many cached BMPs are decoded into GPU bitmaps per timer tick while the
/// drawer is open, so icons stream in without stalling the first frame.
const ICON_DECODE_BATCH: usize = 6;
const TIMER_ICON_LOAD: usize = 3;
const TIMER_ICON_LOAD_MS: u32 = 16;
const TIMER_ICON_REVEAL: usize = 4;
const ICON_REVEAL_GRACE: Duration = Duration::from_millis(240);
/// Posted by the background extraction thread once its batch is on disk.
pub(crate) const WM_APP_ICONS_READY: u32 = WM_APP + 0x25;

const ID_CTX_OPEN: usize = 3101;
const ID_CTX_PIN: usize = 3102;
const ID_CTX_HIDE: usize = 3103;
const ID_CTX_UNCATEGORIZED: usize = 3104;
const ID_CTX_NEW_CATEGORY: usize = 3105;
const ID_CTX_RESTORE: usize = 3106;
const ID_CTX_REFRESH: usize = 3107;
const ID_CTX_CATEGORIES: usize = 3108;
const ID_CTX_BACK: usize = 3109;
const ID_CTX_CATEGORY_BASE: usize = 3200;

static PANEL_HWND: AtomicIsize = AtomicIsize::new(0);
static RENDER_ERROR_POSTED: AtomicBool = AtomicBool::new(false);

pub fn owns_window(hwnd: HWND) -> bool {
    PANEL_HWND.load(Ordering::Relaxed) == hwnd.0 as isize && unsafe { IsWindow(hwnd).as_bool() }
}

thread_local! {
    // Across opens keep only heights; the drawer owns the font while it is open.
    static LABEL_HEIGHTS: RefCell<LabelHeights> = RefCell::new(LabelHeights::default());
    static CLICK_AWAY_GUARD: RefCell<Option<ReopenGuard>> = const { RefCell::new(None) };
    // Extracted icon BMPs, keyed by entry key. Filled by the helper-process
    // extraction (`drawer_icons`); decoded into GPU bitmaps when the drawer opens.
    // The BMPs live in a persistent per-dock cache directory, so the paths stay
    // valid across open/close cycles (deleting them on close was what made every
    // icon fall back to its glyph tile on the second open).
    static PRELOADED_ICONS: RefCell<HashMap<String, PathBuf>> = RefCell::new(HashMap::new());
    // Decoded GPU bitmaps, keyed by entry key. Decoded once on the dock's shared
    // Direct2D device, then reused by every drawer open — opening the drawer uploads
    // nothing for entries already in this cache.
    static BITMAP_CACHE: RefCell<HashMap<String, ID2D1Bitmap1>> = RefCell::new(HashMap::new());
    // Entry keys whose icon extraction failed (helper crash, timeout, or the
    // shell returned no icon). Skipped on later opens so a broken `.lnk` target
    // never spawns a fresh extraction batch on every open; cleared by an
    // explicit "刷新程序列表".
    static FAILED_EXTRACT: RefCell<std::collections::HashSet<String>> =
        RefCell::new(std::collections::HashSet::new());
}

struct Entry {
    label: String,
    tile_height: f32,
    key: String,          // stable id for category assignment
    path: Option<String>, // filesystem path, when it is one
    pidl: Option<Pidl>,   // absolute PIDL, for virtual items (此电脑 / 回收站 / …)
    icon: Option<ID2D1Bitmap1>,
    preloaded_icon: Option<PathBuf>,
    glyph: &'static str,    // fallback glyph if the icon can't be extracted
    color: (f32, f32, f32), // fallback tile color
}

struct LaunchTarget {
    path: Option<String>,
    pidl: Option<Pidl>,
    key: String,
}

impl Entry {
    fn icon_source(&self) -> Option<&str> {
        self.path
            .as_deref()
            .or_else(|| desktop_scan::virtual_icon_source(&self.key))
    }

    fn launch_target(&self) -> LaunchTarget {
        LaunchTarget {
            path: self.path.clone(),
            pidl: self.pidl.as_ref().and_then(Pidl::try_clone),
            key: self.key.clone(),
        }
    }
}

enum DrawerAction {
    None,
    Rename(usize),
    CreateCategory(Option<String>),
    Launch(LaunchTarget),
}

/// Weak identity survives a nested message loop without keeping a destroyed
/// Drawer alive. HWND reuse cannot resume an operation against another drawer.
struct DrawerSession {
    hwnd: HWND,
    lifetime: Weak<()>,
}

impl DrawerSession {
    fn identifies(&self, lifetime: &Rc<()>) -> bool {
        Weak::ptr_eq(&self.lifetime, &Rc::downgrade(lifetime))
    }

    unsafe fn capture(hwnd: HWND) -> Option<Self> {
        if PANEL_HWND.load(Ordering::Relaxed) != hwnd.0 as isize {
            return None;
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Drawer;
        ptr.as_ref().map(|panel| Self {
            hwnd,
            lifetime: Rc::downgrade(&panel.lifetime),
        })
    }

    // Callers must end this borrow before a menu, input dialog or shell launch.
    unsafe fn state(&mut self) -> Option<&mut Drawer> {
        self.lifetime.upgrade()?;
        if PANEL_HWND.load(Ordering::Relaxed) != self.hwnd.0 as isize {
            return None;
        }
        let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut Drawer;
        ptr.as_mut()
            .filter(|panel| self.identifies(&panel.lifetime))
    }
}

struct Drawer {
    lifetime: Rc<()>,
    owner: HWND,
    material: SurfaceTheme,
    glass: Glass,
    brush: ID2D1SolidColorBrush,
    title: IDWriteTextFormat,
    section: IDWriteTextFormat,
    count: IDWriteTextFormat,
    icons: IDWriteTextFormat,
    dwrite: IDWriteFactory,
    label: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
    entries: Vec<Entry>,
    categories: Categories,
    saved_categories: Categories,
    notice: Option<String>,
    query: String,
    pending_high_surrogate: Option<u16>,
    ime_composing: bool,
    focused: Option<usize>,
    sections: Vec<Section>,
    layout: Layout,
    dpi: f32,
    width: f32,
    height: f32,
    anchor_x: f32, // dock-button centre in client px → the pop's horizontal scale origin
    viewport_h: f32, // device px of the scrollable area (below the fixed title)
    scroll: f32,
    max_scroll: f32,
    hovered: i32, // hovered cell index (into layout.cells), -1 = none
    add_hovered: bool,
    drag: Option<DragState>,
    editing: bool, // a rename/new-category popup is open → don't dismiss on deactivate
    menu_open: bool,
    closing: bool,
    desktop_refresh_pending: bool,
    reduced_motion: bool,
    animating: bool,
    anim_start: Instant,
    motion_from: PanelMotion,
    pending_icons: Vec<usize>, // entry indices still waiting for a GPU bitmap
    icon_timer_armed: bool,
    icon_reveal: IconReveal,
    icon_view_keys: Vec<String>,
    icon_results: Option<std::sync::mpsc::Receiver<Vec<(String, PathBuf)>>>,
    extraction_keys: Vec<String>, // keys sent to the background batch (failed ones are skipped later)
}

/// Normally the visible grid changes from placeholders to real icons in one present.
/// A slow Shell provider may hold up one tile. Show the ready set once after a grace
/// period, then wait for the rest; the timer is never armed while nothing is ready.
#[derive(Default)]
struct IconReveal {
    deadline: Option<Instant>,
    partial_shown: bool,
}

impl IconReveal {
    fn should_present(&mut self, now: Instant, ready: bool, unfinished: bool) -> bool {
        if !unfinished {
            *self = Self::default();
            return ready;
        }
        if !ready {
            self.deadline = None;
            return false;
        }
        if self.partial_shown {
            return false;
        }
        if now < *self.deadline.get_or_insert(now + ICON_REVEAL_GRACE) {
            return false;
        }
        self.deadline = None;
        self.partial_shown = true;
        true
    }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn material_color(rgb: (f32, f32, f32), alpha: f32) -> D2D1_COLOR_F {
    rgba(rgb.0, rgb.1, rgb.2, alpha)
}

fn in_rect(rc: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ease_in_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * t
}

/// Snappy onset with a long, gentle settle — reads as more "premium" than cubic and,
/// unlike a back-ease, never overshoots past 1.0 (the window is sized to the panel, so
/// an overshoot would clip).
fn ease_out_quint(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(5)
}

fn transition_from(from: PanelMotion, closing: bool, elapsed: f32) -> PanelMotion {
    if closing {
        let t = (elapsed / CLOSE_ANIM_SECS).clamp(0.0, 1.0);
        PanelMotion {
            alpha: from.alpha * (1.0 - smoothstep(t)),
            e: from.e * (1.0 - ease_in_cubic(t)),
        }
    } else {
        let t = (elapsed / OPEN_ANIM_SECS).clamp(0.0, 1.0);
        PanelMotion {
            alpha: from.alpha + (1.0 - from.alpha) * smoothstep(t),
            e: from.e + (1.0 - from.e) * ease_out_quint(t),
        }
    }
}

fn click_away_guard(owner: isize, activated: isize, tick: u32) -> Option<ReopenGuard> {
    (owner != 0 && activated == owner).then_some(ReopenGuard { owner, tick })
}

fn take_reopen_guard(slot: &mut Option<ReopenGuard>, owner: isize, now: u32) -> bool {
    slot.take()
        .is_some_and(|guard| guard.owner == owner && now.wrapping_sub(guard.tick) < REOPEN_GUARD_MS)
}

fn reopen_closing_with_toggle(slot: &mut Option<ReopenGuard>, owner: isize, now: u32) -> bool {
    !take_reopen_guard(slot, owner, now)
}

fn record_click_away_guard(owner: HWND, activated: HWND, tick: u32) {
    let guard = click_away_guard(owner.0 as isize, activated.0 as isize, tick);
    if guard.is_some() {
        CLICK_AWAY_GUARD.with(|slot| *slot.borrow_mut() = guard);
    }
}

fn consume_reopen_guard(owner: HWND, now: u32) -> bool {
    CLICK_AWAY_GUARD.with(|slot| take_reopen_guard(&mut slot.borrow_mut(), owner.0 as isize, now))
}

fn clear_reopen_guard() {
    CLICK_AWAY_GUARD.with(|slot| *slot.borrow_mut() = None);
}

/// Matrix product `a * b` (apply `a`, then `b`) — composes the scroll + open transforms.
fn mul(a: Matrix3x2, b: Matrix3x2) -> Matrix3x2 {
    Matrix3x2 {
        M11: a.M11 * b.M11 + a.M12 * b.M21,
        M12: a.M11 * b.M12 + a.M12 * b.M22,
        M21: a.M21 * b.M11 + a.M22 * b.M21,
        M22: a.M21 * b.M12 + a.M22 * b.M22,
        M31: a.M31 * b.M11 + a.M32 * b.M21 + b.M31,
        M32: a.M31 * b.M12 + a.M32 * b.M22 + b.M32,
    }
}

/// Uniform scale `s` about anchor (ax, ay), plus a vertical offset `dy`.
fn scale_about(s: f32, ax: f32, ay: f32, dy: f32) -> Matrix3x2 {
    Matrix3x2 {
        M11: s,
        M12: 0.0,
        M21: 0.0,
        M22: s,
        M31: ax * (1.0 - s),
        M32: ay * (1.0 - s) + dy,
    }
}

fn panel_transform(motion: PanelMotion, anchor_x: f32, height: f32, dpi: f32) -> Matrix3x2 {
    let scale = 0.96 + 0.04 * motion.e;
    let dy = (1.0 - motion.e) * RISE * dpi;
    scale_about(scale, anchor_x, height, dy)
}

#[cfg(test)]
fn transform_point(m: Matrix3x2, x: f32, y: f32) -> (f32, f32) {
    (x * m.M11 + y * m.M21 + m.M31, x * m.M12 + y * m.M22 + m.M32)
}

fn inverse_transform_point(m: Matrix3x2, x: f32, y: f32) -> Option<(f32, f32)> {
    let det = m.M11 * m.M22 - m.M12 * m.M21;
    if det.abs() <= f32::EPSILON {
        return None;
    }
    let x = x - m.M31;
    let y = y - m.M32;
    Some(((x * m.M22 - y * m.M21) / det, (y * m.M11 - x * m.M12) / det))
}

fn content_point_from_client(
    base: Matrix3x2,
    grid_top: f32,
    viewport_h: f32,
    scroll: f32,
    x: f32,
    y: f32,
) -> Option<(f32, f32)> {
    let (x, y) = inverse_transform_point(base, x, y)?;
    if y < grid_top || y > grid_top + viewport_h {
        return None;
    }
    Some((x, y - grid_top + scroll))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn translate(dx: f32, dy: f32) -> Matrix3x2 {
    Matrix3x2 {
        M11: 1.0,
        M12: 0.0,
        M21: 0.0,
        M22: 1.0,
        M31: dx,
        M32: dy,
    }
}

/// Pixel metrics for the layout module, derived from the panel width + DPI.
fn metrics(width: f32, dpi: f32) -> drawer_layout::Metrics {
    let s = |v: f32| v * dpi;
    drawer_layout::Metrics {
        width,
        cols: crate::geometry::columns(width, s(LPAD), s(CELL_W), s(GAP_X), COLS),
        lpad: s(LPAD),
        cell_w: s(CELL_W).min((width - s(LPAD) * 2.0).max(1.0)),
        cell_h: s(CELL_H),
        gap_x: s(GAP_X),
        gap_y: s(GAP_Y),
        header_h: s(SECTION_H),
        section_gap: s(SECTION_GAP),
    }
}

unsafe fn app_label_format(factory: &IDWriteFactory, dpi: f32) -> Result<IDWriteTextFormat> {
    let format = factory.CreateTextFormat(
        w!("Microsoft YaHei UI"),
        None,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        11.5 * dpi,
        w!(""),
    )?;
    format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
    format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
    format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
    Ok(format)
}

#[derive(Default)]
struct LabelHeights {
    width: f32,
    dpi: f32,
    by_name: HashMap<String, f32>,
}

impl LabelHeights {
    unsafe fn measure(
        &mut self,
        entries: &mut [Entry],
        factory: &IDWriteFactory,
        format: &IDWriteTextFormat,
        cell_width: f32,
        dpi: f32,
    ) -> Result<()> {
        // Rounding down also covers subpixel differences between grid columns.
        let width = (cell_width - 2.0 * LABEL_INSET * dpi).floor().max(1.0);
        if self.width != width || self.dpi != dpi {
            self.by_name.clear();
            self.width = width;
            self.dpi = dpi;
        }
        // Keep only this desktop snapshot. A rename is a cache miss even if its key survives.
        let mut current = HashMap::with_capacity(entries.len());
        for entry in entries {
            if let Some(&tile_height) = current.get(&entry.label) {
                entry.tile_height = tile_height;
                continue;
            }
            let (name, tile_height) = match self.by_name.remove_entry(&entry.label) {
                Some(cached) => cached,
                None => {
                    let layout =
                        factory.CreateTextLayout(&wide(&entry.label), format, width, f32::MAX)?;
                    let mut measured = DWRITE_TEXT_METRICS::default();
                    layout.GetMetrics(&mut measured)?;
                    let tile_height = (LABEL_TOP + LABEL_BOTTOM_PAD) * dpi + measured.height.ceil();
                    (entry.label.clone(), tile_height)
                }
            };
            entry.tile_height = tile_height;
            current.insert(name, tile_height);
        }
        self.by_name = current;
        Ok(())
    }
}

fn to_d2d(r: drawer_layout::Rect) -> D2D_RECT_F {
    rect(r.left, r.top, r.right, r.bottom)
}

fn focused_cell_key<'a>(
    entry_keys: &'a [String],
    cells: &[drawer_layout::Cell],
    focused: Option<usize>,
) -> Option<&'a str> {
    let entry = cells.get(focused?)?.entry;
    entry_keys.get(entry).map(String::as_str)
}

fn focused_cell_for_key(
    entry_keys: &[String],
    cells: &[drawer_layout::Cell],
    focused_key: Option<&str>,
) -> Option<usize> {
    let focused_key = focused_key?;
    cells.iter().position(|cell| {
        entry_keys
            .get(cell.entry)
            .is_some_and(|key| key.as_str() == focused_key)
    })
}

const MAX_QUERY_CHARS: usize = 128;

fn append_query_char(query: &mut String, ch: char) -> bool {
    if query.chars().count() >= MAX_QUERY_CHARS {
        return false;
    }
    query.push(ch);
    true
}

fn push_query_utf16(query: &mut String, pending_high: &mut Option<u16>, unit: u16) -> bool {
    match unit {
        0xD800..=0xDBFF => {
            let previous = pending_high.replace(unit);
            if previous.is_some() {
                append_query_char(query, '\u{FFFD}')
            } else {
                false
            }
        }
        0xDC00..=0xDFFF => {
            if let Some(high) = pending_high.take() {
                let code = 0x10000 + (((high as u32 - 0xD800) << 10) | (unit as u32 - 0xDC00));
                append_query_char(query, char::from_u32(code).unwrap_or('\u{FFFD}'))
            } else {
                append_query_char(query, '\u{FFFD}')
            }
        }
        _ => {
            let mut changed = false;
            if pending_high.take().is_some() {
                changed |= append_query_char(query, '\u{FFFD}');
            }
            changed |= append_query_char(query, char::from_u32(unit as u32).unwrap_or('\u{FFFD}'));
            changed
        }
    }
}

fn ime_owns_key(composing: bool, key: u32) -> bool {
    composing && matches!(key, 0x08 | 0x0d | 0x1b | 0x25..=0x28)
}

impl Drawer {
    fn grid_top(&self) -> f32 {
        HEADER_H * self.dpi
    }

    fn motion_at(&self, elapsed: f32) -> PanelMotion {
        if self.reduced_motion {
            if self.closing {
                PanelMotion::HIDDEN
            } else {
                PanelMotion::VISIBLE
            }
        } else {
            transition_from(self.motion_from, self.closing, elapsed)
        }
    }

    fn motion(&self) -> PanelMotion {
        self.motion_at(self.anim_start.elapsed().as_secs_f32())
    }

    fn base_transform(&self, motion: PanelMotion) -> Matrix3x2 {
        panel_transform(motion, self.anchor_x, self.height, self.dpi)
    }

    /// Recompute the sections + geometry from the current entries and categories,
    /// keeping the scroll position and the focused entry's stable key valid.
    fn relayout(&mut self) {
        let keys: Vec<String> = self.entries.iter().map(|e| e.key.clone()).collect();
        let focused_key =
            focused_cell_key(&keys, &self.layout.cells, self.focused).map(str::to_owned);
        self.relayout_with_focus(keys, focused_key);
    }

    fn relayout_with_focus(&mut self, keys: Vec<String>, focused_key: Option<String>) {
        self.sections = drawer_layout::sectionize(&keys, &self.categories);
        if !self.query.is_empty() {
            for section in &mut self.sections {
                section.entries.retain(|index| {
                    crate::search::matches(&self.entries[*index].label, "", &self.query)
                });
            }
            self.sections.retain(|section| !section.entries.is_empty());
        }
        self.layout = drawer_layout::compute(&self.sections, &metrics(self.width, self.dpi), |i| {
            self.entries[i].tile_height
        });
        self.focused = focused_cell_for_key(&keys, &self.layout.cells, focused_key.as_deref());
        self.max_scroll = (self.layout.content_h - self.viewport_h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);
        self.icon_viewport_changed();
    }

    /// Map a client point through the inverse panel transform into un-scrolled content.
    fn content_point(&self, x: f32, y: f32, motion: PanelMotion) -> Option<(f32, f32)> {
        content_point_from_client(
            self.base_transform(motion),
            self.grid_top(),
            self.viewport_h,
            self.scroll,
            x,
            y,
        )
    }

    /// The layout cell index under a client-space point, at its current animated pose.
    fn hit_cell(&self, x: f32, y: f32, motion: PanelMotion) -> Option<usize> {
        let (cx, cy) = self.content_point(x, y, motion)?;
        self.layout
            .cells
            .iter()
            .position(|cell| in_rect(&to_d2d(cell.rect), cx, cy))
    }

    /// True if a client-space point is over the "new category" button.
    fn hit_add_button(&self, x: f32, y: f32, motion: PanelMotion) -> bool {
        inverse_transform_point(self.base_transform(motion), x, y).is_some_and(|(cx, cy)| {
            in_rect(&footer_button(self.width, self.height, self.dpi), cx, cy)
        })
    }

    /// A custom category's rename/delete button under a client-space point, returned as
    /// `(category index, action)`. Only custom sections carry these controls.
    fn hit_header_action(
        &self,
        x: f32,
        y: f32,
        motion: PanelMotion,
    ) -> Option<(usize, HeaderAction)> {
        let (cx, cy) = self.content_point(x, y, motion)?;
        for band in &self.layout.bands {
            if let SectionKind::Custom(ci) = self.sections[band.section].kind {
                let (rename, delete) = header_action_rects(to_d2d(band.header), self.dpi);
                if in_rect(&delete, cx, cy) {
                    return Some((ci, HeaderAction::Delete));
                }
                if in_rect(&rename, cx, cy) {
                    return Some((ci, HeaderAction::Rename));
                }
            }
        }
        None
    }
}

fn footer_button(width: f32, height: f32, dpi: f32) -> D2D_RECT_F {
    let left = LPAD * dpi;
    let bottom = height - BPAD * dpi;
    rect(
        left,
        bottom - ADD_H * dpi,
        (left + 108.0 * dpi).min(width - left),
        bottom,
    )
}

/// The (rename, delete) button rectangles at the right edge of a section header.
fn header_action_rects(header: D2D_RECT_F, dpi: f32) -> (D2D_RECT_F, D2D_RECT_F) {
    let sz = 22.0 * dpi;
    let gap = 4.0 * dpi;
    let pad = 6.0 * dpi;
    let mid = (header.top + header.bottom) / 2.0;
    let del = rect(
        header.right - pad - sz,
        mid - sz / 2.0,
        header.right - pad,
        mid + sz / 2.0,
    );
    let ren = rect(
        del.left - gap - sz,
        mid - sz / 2.0,
        del.left - gap,
        mid + sz / 2.0,
    );
    (ren, del)
}

/// Build the drawer's entries from the cached desktop-program scan, attaching a fallback
/// glyph/color for entries whose real icon cannot be extracted.
unsafe fn build_entries(categories: &Categories, previous: &[Entry]) -> Vec<Entry> {
    // A scan can finish between two decode batches. Carry over the bitmap actually
    // on screen; a staged cache hit must still wait for the rest of its viewport.
    let displayed: HashMap<_, _> = previous.iter().map(|e| (e.key.as_str(), &e.icon)).collect();
    let mut entries: Vec<Entry> = desktop_scan::snapshot()
        .into_iter()
        .filter(|d| !categories.is_hidden(&d.key))
        .map(|d| {
            let (glyph, color) = fallback_visual(d.kind);
            Entry {
                label: d.label,
                tile_height: 0.0,
                icon: match displayed.get(d.key.as_str()) {
                    Some(icon) => (*icon).clone(),
                    None => cached_icon(&d.key),
                },
                key: d.key,
                path: d.path,
                pidl: d.pidl,
                preloaded_icon: None,
                glyph,
                color,
            }
        })
        .collect();
    BITMAP_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .retain(|key, _| entries.iter().any(|entry| &entry.key == key))
    });
    PRELOADED_ICONS.with(|cache| {
        cache
            .borrow_mut()
            .retain(|key, _| entries.iter().any(|entry| &entry.key == key))
    });
    attach_preloaded_icons(&mut entries);
    entries
}

fn attach_preloaded_icons(entries: &mut [Entry]) {
    PRELOADED_ICONS.with(|cache| {
        let cache = cache.borrow();
        for entry in entries {
            entry.preloaded_icon = cache.get(&entry.key).cloned();
        }
    });
}

fn icons_to_decode(entries: &[Entry]) -> Vec<usize> {
    BITMAP_CACHE.with_borrow(|cache| {
        entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.icon.is_none()
                    && entry.preloaded_icon.is_some()
                    && !cache.contains_key(&entry.key)
            })
            .map(|(i, _)| i)
            .collect()
    })
}

fn visible_tile_indices(
    cells: &[drawer_layout::Cell],
    scroll: f32,
    viewport_h: f32,
) -> impl Iterator<Item = usize> + '_ {
    cells
        .iter()
        .filter(move |cell| cell.rect.bottom >= scroll && cell.rect.top <= scroll + viewport_h)
        .map(|cell| cell.entry)
}

/// Return a small batch for visible tiles first. Once they have all been attempted,
/// extract the remaining tiles together so scrolling can reuse their bitmaps.
fn missing_extraction_jobs(
    entries: &[Entry],
    cells: &[drawer_layout::Cell],
    scroll: f32,
    viewport_h: f32,
) -> Vec<(String, String)> {
    FAILED_EXTRACT.with(|failed| {
        let failed = failed.borrow();
        let job = |index: usize| {
            let entry = &entries[index];
            if entry.preloaded_icon.is_some() || failed.contains(&entry.key) {
                return None;
            }
            entry
                .icon_source()
                .map(|source| (entry.key.clone(), source.to_owned()))
        };
        let visible: Vec<_> = visible_tile_indices(cells, scroll, viewport_h)
            .filter_map(job)
            .take(ICON_DECODE_BATCH)
            .collect();
        if visible.is_empty() {
            (0..entries.len()).filter_map(job).collect()
        } else {
            visible
        }
    })
}

/// Remember which job keys produced no BMP, so they are not retried every open.
fn mark_failed_jobs(job_keys: &[String], results: &[(String, PathBuf)]) {
    let failed: Vec<String> = job_keys
        .iter()
        .filter(|key| !results.iter().any(|(result_key, _)| result_key == *key))
        .cloned()
        .collect();
    if !failed.is_empty() {
        FAILED_EXTRACT.with(|set| set.borrow_mut().extend(failed));
    }
}

/// The entry's GPU bitmap from the shared-device cache, if one was decoded earlier.
/// Cloning a COM interface is an AddRef — the drawer and the cache share it.
fn cached_icon(key: &str) -> Option<ID2D1Bitmap1> {
    BITMAP_CACHE.with(|c| c.borrow().get(key).cloned())
}

/// Drop every cached GPU bitmap. Called when the dock's GPU is rebuilt (device
/// lost): bitmaps belong to the old device and must not be drawn on the new one.
pub fn invalidate_icon_cache() {
    BITMAP_CACHE.with(|c| c.borrow_mut().clear());
}

fn take_desktop_refresh_pending(
    pending: &mut bool,
    editing: bool,
    menu_open: bool,
    dragging: bool,
    closing: bool,
) -> bool {
    if !*pending || editing || menu_open || dragging || closing {
        return false;
    }
    *pending = false;
    true
}

unsafe fn apply_pending_desktop_refresh(hwnd: HWND, panel: &mut Drawer) {
    if take_desktop_refresh_pending(
        &mut panel.desktop_refresh_pending,
        panel.editing,
        panel.menu_open,
        panel.drag.is_some(),
        panel.closing,
    ) {
        reload_entries(hwnd, panel, false);
    }
}

pub unsafe fn desktop_ready() {
    let hwnd = HWND(PANEL_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
    if IsWindow(hwnd).as_bool() {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Drawer;
        if !ptr.is_null() {
            (*ptr).desktop_refresh_pending = true;
            apply_pending_desktop_refresh(hwnd, &mut *ptr);
        }
    }
}

/// Decode one small batch of pending cached BMPs into GPU bitmaps. The drawer is
/// already visible — glyph tiles hold the place — so this runs on a short timer
/// instead of blocking the open. Returns true while more icons remain pending.
/// Successfully decoded bitmaps join `BITMAP_CACHE` so later opens reuse them.
unsafe fn decode_pending_batch(
    dc: &ID2D1DeviceContext,
    entries: &[Entry],
    pending: &mut Vec<usize>,
) -> bool {
    let take = pending.len().min(ICON_DECODE_BATCH);
    for _ in 0..take {
        let Some(idx) = pending.pop() else { break };
        let Some(entry) = entries.get(idx) else {
            continue;
        };
        if let Some(bmp) = entry.preloaded_icon.as_deref() {
            if let Some(icon) = unsafe { crate::drawer_icons::load_icon_bitmap(dc, bmp) } {
                let key = entry.key.clone();
                BITMAP_CACHE.with(|c| c.borrow_mut().insert(key, icon));
            }
        }
    }
    !pending.is_empty()
}

impl Drawer {
    /// Entry.icon is the presented bitmap. Decoders only populate BITMAP_CACHE;
    /// hover, input and opening-animation frames must never expose half a batch.
    fn update_visible_icons(&mut self, hwnd: HWND) -> bool {
        if self.closing {
            return false;
        }
        let visible = || visible_tile_indices(&self.layout.cells, self.scroll, self.viewport_h);
        BITMAP_CACHE.with_borrow(|cache| {
            let mut ready = false;
            let mut unfinished = false;
            FAILED_EXTRACT.with_borrow(|failed| {
                for index in visible() {
                    let entry = &self.entries[index];
                    if entry.icon.is_some() {
                        continue;
                    }
                    if cache.contains_key(&entry.key) {
                        ready = true;
                    } else if entry.preloaded_icon.is_some() {
                        unfinished |= self.pending_icons.contains(&index);
                    } else {
                        unfinished |= entry.icon_source().is_some() && !failed.contains(&entry.key);
                    }
                    if ready && unfinished {
                        break;
                    }
                }
            });
            let previous = self.icon_reveal.deadline;
            let mut present = self
                .icon_reveal
                .should_present(Instant::now(), ready, unfinished);
            if previous != self.icon_reveal.deadline {
                unsafe {
                    if self.icon_reveal.deadline.is_some() {
                        if SetTimer(
                            hwnd,
                            TIMER_ICON_REVEAL,
                            ICON_REVEAL_GRACE.as_millis() as u32,
                            None,
                        ) == 0
                        {
                            self.icon_reveal.deadline = None;
                            self.icon_reveal.partial_shown = true;
                            present = ready;
                        }
                    } else {
                        let _ = KillTimer(hwnd, TIMER_ICON_REVEAL);
                    }
                }
            }
            if present {
                for index in visible() {
                    let entry = &mut self.entries[index];
                    if entry.icon.is_none() {
                        entry.icon = cache.get(&entry.key).cloned();
                    }
                }
            }
            present
        })
    }

    fn icon_viewport_changed(&mut self) {
        let hwnd = HWND(PANEL_HWND.load(Ordering::Relaxed) as *mut c_void);
        let keys = || {
            visible_tile_indices(&self.layout.cells, self.scroll, self.viewport_h)
                .map(|index| self.entries[index].key.as_str())
        };
        if keys().ne(self.icon_view_keys.iter().map(String::as_str)) {
            if self.icon_reveal.deadline.is_some() {
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_ICON_REVEAL);
                }
            }
            self.icon_reveal = IconReveal::default();
            self.icon_view_keys = keys().map(str::to_owned).collect();
        }
        prioritize_visible_icons(
            &mut self.pending_icons,
            &self.layout.cells,
            self.scroll,
            self.viewport_h,
        );
        self.update_visible_icons(hwnd);
    }
}

/// Decode uses pop(), so put the visible cells at the end in reverse display order.
fn prioritize_visible_icons(
    pending: &mut [usize],
    cells: &[drawer_layout::Cell],
    scroll: f32,
    viewport_h: f32,
) {
    if pending.len() < 2 {
        return;
    }
    let visible_rank: HashMap<usize, usize> = visible_tile_indices(cells, scroll, viewport_h)
        .enumerate()
        .map(|(rank, entry)| (entry, rank))
        .collect();
    pending.sort_unstable_by_key(|index| {
        std::cmp::Reverse((
            visible_rank.get(index).copied().unwrap_or(usize::MAX),
            *index,
        ))
    });
}

/// Start loading icons without blocking the open:
///
/// * Entries that already have a cached BMP are queued for batched decode on a short
///   timer, so the first frame is cheap and icons pop in over a few ticks instead of
///   stalling the `ShowWindow`.
/// * Entries with no cached BMP yet are extracted in a background helper process;
///   when its results arrive (`WM_APP_ICONS_READY`) they join the same decode
///   queue. A hung/crashed helper costs icons, never the open.
unsafe fn schedule_icon_load(hwnd: HWND, panel: &mut Drawer) {
    if panel.closing {
        return;
    }
    if !panel.pending_icons.is_empty() {
        prioritize_visible_icons(
            &mut panel.pending_icons,
            &panel.layout.cells,
            panel.scroll,
            panel.viewport_h,
        );
        // Re-arming a Win32 timer resets its deadline. Keep the first batch on time
        // even when several cached Shell batches finish before the next decode.
        if !panel.icon_timer_armed {
            panel.icon_timer_armed = SetTimer(hwnd, TIMER_ICON_LOAD, TIMER_ICON_LOAD_MS, None) != 0;
        }
    }
    if panel.icon_results.is_some() {
        return;
    }
    let jobs = missing_extraction_jobs(
        &panel.entries,
        &panel.layout.cells,
        panel.scroll,
        panel.viewport_h,
    );
    if jobs.is_empty() {
        return;
    }
    panel.extraction_keys = jobs.iter().map(|(key, _)| key.clone()).collect();
    let (send, receive) = std::sync::mpsc::channel();
    panel.icon_results = Some(receive);
    let owner = hwnd.0 as isize;
    std::thread::spawn(move || {
        let results = crate::drawer_icons::extract(&jobs);
        if send.send(results).is_ok() {
            unsafe {
                let _ = PostMessageW(
                    HWND(owner as *mut c_void),
                    WM_APP_ICONS_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    });
}

unsafe fn reload_entries(hwnd: HWND, panel: &mut Drawer, refresh_scan: bool) {
    if refresh_scan {
        desktop_scan::refresh_async(panel.owner, true);
        // Keep successes from the in-flight batch, but let a manual refresh retry
        // failures even when that older batch returns after this click.
        FAILED_EXTRACT.with(|set| set.borrow_mut().clear());
        panel.extraction_keys.clear();
    }
    let old_keys: Vec<String> = panel
        .entries
        .iter()
        .map(|entry| entry.key.clone())
        .collect();
    let focused_key =
        focused_cell_key(&old_keys, &panel.layout.cells, panel.focused).map(str::to_owned);
    let mut entries = build_entries(&panel.categories, &panel.entries);
    if let Err(error) = LABEL_HEIGHTS.with_borrow_mut(|cache| {
        cache.measure(
            &mut entries,
            &panel.dwrite,
            &panel.label,
            metrics(panel.width, panel.dpi).cell_w,
            panel.dpi,
        )
    }) {
        crate::error_log::write("应用抽屉名称排版失败", &error);
        return;
    }
    panel.entries = entries;
    let keys: Vec<String> = panel
        .entries
        .iter()
        .map(|entry| entry.key.clone())
        .collect();
    panel.desktop_refresh_pending = false;
    panel.pending_icons = icons_to_decode(&panel.entries);
    panel.hovered = -1;
    panel.drag = None;
    panel.relayout_with_focus(keys, focused_key);
    render(panel);
    schedule_icon_load(hwnd, panel);
}

unsafe fn fill_round(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    rc: D2D_RECT_F,
    radius: f32,
    color: D2D1_COLOR_F,
) {
    brush.SetColor(&color);
    dc.FillRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: rc,
            radiusX: radius,
            radiusY: radius,
        },
        brush,
    );
}

unsafe fn draw_text(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    text: &str,
    format: &IDWriteTextFormat,
    rc: D2D_RECT_F,
    color: D2D1_COLOR_F,
    emoji: bool,
) {
    brush.SetColor(&color);
    let chars = wide(text);
    let options = if emoji {
        D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP
    } else {
        D2D1_DRAW_TEXT_OPTIONS_CLIP
    };
    dc.DrawText(
        &chars,
        format,
        &rc,
        brush,
        options,
        DWRITE_MEASURING_MODE_NATURAL,
    );
}

fn fit_icon(container: D2D_RECT_F, size: D2D_SIZE_F) -> D2D_RECT_F {
    if size.width <= 0.0 || size.height <= 0.0 {
        return container;
    }
    let cw = container.right - container.left;
    let ch = container.bottom - container.top;
    // Shell fallbacks can be only 16/32px. Fit them to the same visual slot as
    // high-resolution icons instead of leaving them at their source pixel size.
    let scale = (cw / size.width).min(ch / size.height);
    let w = size.width * scale;
    let h = size.height * scale;
    let left = container.left + (cw - w) / 2.0;
    let top = container.top + (ch - h) / 2.0;
    rect(left, top, left + w, top + h)
}

fn app_label_box(cell: D2D_RECT_F, dpi: f32) -> D2D_RECT_F {
    rect(
        cell.left + LABEL_INSET * dpi,
        cell.top + LABEL_TOP * dpi,
        cell.right - LABEL_INSET * dpi,
        cell.bottom,
    )
}

/// Draw one program tile (icon + label) into its content-space `cell` rectangle.
/// `dragging` dims the source tile while it's being dragged elsewhere.
unsafe fn draw_cell(
    panel: &Drawer,
    cell: D2D_RECT_F,
    entry: &Entry,
    a: f32,
    hovered: bool,
    dragging: bool,
) {
    // The swap chain is 8-bit. Tiles below half an alpha step are still invisible
    // at the start of the panel fade; avoid laying out their labels and fallback glyphs.
    if a < 0.5 / 255.0 {
        return;
    }
    let dc = panel.glass.dc();
    let dpi = panel.dpi;
    let s = |v: f32| v * dpi;
    let alpha = if dragging { a * 0.3 } else { a };
    if hovered && !dragging {
        fill_round(
            dc,
            &panel.brush,
            cell,
            8.0 * dpi,
            material_color(panel.material.hover_rgb, panel.material.hover_alpha * a),
        );
    }
    let icon_w = s(ICON).min((cell.right - cell.left).max(0.0));
    let center = (cell.left + cell.right) * 0.5;
    let icon_box = rect(
        center - icon_w / 2.0,
        cell.top + s(ICON_TOP),
        center + icon_w / 2.0,
        cell.top + s(ICON_TOP + ICON),
    );
    match &entry.icon {
        Some(bmp) => {
            let dest = fit_icon(icon_box, bmp.GetSize());
            dc.DrawBitmap(
                bmp,
                Some(&dest),
                alpha,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                None,
                None,
            );
        }
        None => {
            let (r, g, b) = entry.color;
            fill_round(
                dc,
                &panel.brush,
                icon_box,
                s(ICON) * 0.22,
                rgba(r, g, b, alpha),
            );
            draw_text(
                dc,
                &panel.brush,
                entry.glyph,
                &panel.glyph,
                icon_box,
                rgba(1.0, 1.0, 1.0, 0.97 * alpha),
                true,
            );
        }
    }
    draw_text(
        dc,
        &panel.brush,
        &entry.label,
        &panel.label,
        app_label_box(cell, dpi),
        material_color(panel.material.text_rgb, 0.98 * alpha),
        false,
    );
}

unsafe fn render(panel: &Drawer) {
    let motion = panel.motion();
    let a = motion.alpha;
    let dpi = panel.dpi;
    let s = |v: f32| v * dpi;
    let dc = panel.glass.dc();

    // The whole panel subtly scales and rises from the dock button. We anchor the scale
    // at the button's X (not the panel centre) so a panel clamped to a monitor edge still
    // appears to grow *out of the button that summoned it*. Close reverses the same
    // transform, keeping the motion spatial instead of snapping away.
    let base = panel.base_transform(motion);

    dc.BeginDraw();
    dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
    dc.SetTransform(&base);

    // The card is opaque at rest. The opening animation still fades the whole panel.
    let bg = rect(
        0.5 * dpi,
        0.5 * dpi,
        panel.width - 0.5 * dpi,
        panel.height - 0.5 * dpi,
    );
    fill_round(
        dc,
        &panel.brush,
        bg,
        panel.material.radius * dpi,
        material_color(panel.material.rgb, panel.material.alpha * a),
    );
    panel.brush.SetColor(&material_color(
        panel.material.border_rgb,
        panel.material.border_alpha * a,
    ));
    dc.DrawRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: bg,
            radiusX: panel.material.radius * dpi,
            radiusY: panel.material.radius * dpi,
        },
        &panel.brush,
        1.0 * dpi,
        None,
    );

    // --- header title ---
    let right = panel.width - s(LPAD);
    let split = (right - s(84.0)).max(panel.width * 0.52);
    let header = rect(s(LPAD), s(13.0), split, s(42.0));
    draw_text(
        dc,
        &panel.brush,
        panel.notice.as_deref().unwrap_or("程序抽屉"),
        &panel.title,
        header,
        material_color(panel.material.text_rgb, a),
        false,
    );
    let count = if panel.query.is_empty() {
        format!("{} 个程序", panel.entries.len())
    } else {
        format!("{} 项结果", panel.layout.cells.len())
    };
    if panel.notice.is_none() {
        draw_text(
            dc,
            &panel.brush,
            &count,
            &panel.count,
            rect(split, header.top, right, header.bottom),
            material_color(panel.material.muted_rgb, a),
            false,
        );
    }

    let query_rect = rect(s(LPAD), s(48.0), right, s(81.0));
    let search_text = if panel.query.is_empty() {
        "搜索应用，支持拼音和首字母"
    } else {
        &panel.query
    };
    panel
        .brush
        .SetColor(&material_color(panel.material.muted_rgb, 0.075 * a));
    dc.FillRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: query_rect,
            radiusX: s(8.0),
            radiusY: s(8.0),
        },
        &panel.brush,
    );
    panel
        .brush
        .SetColor(&material_color(panel.material.muted_rgb, 0.18 * a));
    dc.DrawRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: query_rect,
            radiusX: s(8.0),
            radiusY: s(8.0),
        },
        &panel.brush,
        s(1.0),
        None,
    );
    let search_icon = rect(
        s(LPAD + 6.0),
        query_rect.top,
        s(LPAD + 29.0),
        query_rect.bottom,
    );
    draw_text(
        dc,
        &panel.brush,
        "\u{E721}",
        &panel.icons,
        search_icon,
        material_color(panel.material.muted_rgb, a),
        false,
    );
    draw_text(
        dc,
        &panel.brush,
        search_text,
        &panel.section,
        rect(
            search_icon.right + s(4.0),
            query_rect.top,
            right - s(8.0),
            query_rect.bottom,
        ),
        material_color(
            if panel.query.is_empty() {
                panel.material.muted_rgb
            } else {
                panel.material.text_rgb
            },
            a,
        ),
        false,
    );
    if panel.layout.cells.is_empty() && (!panel.query.is_empty() || panel.sections.is_empty()) {
        let empty = rect(
            s(LPAD),
            panel.grid_top() + s(4.0),
            right,
            panel.grid_top() + panel.viewport_h,
        );
        draw_text(
            dc,
            &panel.brush,
            if panel.query.is_empty() {
                "桌面上没有程序"
            } else {
                "没有匹配的应用"
            },
            &panel.section,
            empty,
            material_color(panel.material.muted_rgb, a),
            false,
        );
    }

    // --- scrollable categorized content (clipped to the viewport, translated by scroll) ---
    let grid_top = panel.grid_top();
    let viewport = rect(0.0, grid_top, panel.width, grid_top + panel.viewport_h);
    dc.PushAxisAlignedClip(&viewport, D2D1_ANTIALIAS_MODE_ALIASED);
    dc.SetTransform(&mul(translate(0.0, grid_top - panel.scroll), base));

    let vis_top = panel.scroll;
    let vis_bot = panel.scroll + panel.viewport_h;

    // highlight the section a dragged tile would drop into (drawn under everything else)
    if let Some(drag) = panel.drag.as_ref().filter(|d| d.active) {
        if let Some((cx, cy)) = panel.content_point(drag.cur_x, drag.cur_y, motion) {
            let m = metrics(panel.width, panel.dpi);
            if let Some((sec_idx, _)) =
                drawer_layout::drop_target(&panel.sections, &panel.layout, &m, cx, cy)
            {
                if let Some(band) = panel.layout.bands.iter().find(|b| b.section == sec_idx) {
                    let hl = rect(
                        s(LPAD) * 0.5,
                        band.header.top,
                        panel.width - s(LPAD) * 0.5,
                        band.grid_bottom,
                    );
                    fill_round(
                        dc,
                        &panel.brush,
                        hl,
                        s(10.0),
                        material_color(
                            panel.material.accent_rgb,
                            panel.material.selected_alpha * a,
                        ),
                    );
                }
            }
        }
    }

    // section headers (category name + count, hairline divider, and edit buttons)
    for band in &panel.layout.bands {
        if band.grid_bottom < vis_top || band.header.top > vis_bot {
            continue;
        }
        let sec = &panel.sections[band.section];
        let hdr = to_d2d(band.header);
        let is_custom = matches!(sec.kind, SectionKind::Custom(_));
        let name = if sec.entries.is_empty() {
            sec.name.clone()
        } else {
            format!("{} · {}", sec.name, sec.entries.len())
        };
        let right = if is_custom {
            hdr.right - s(58.0)
        } else {
            hdr.right - s(4.0)
        };
        let label_rc = rect(hdr.left + s(4.0), hdr.top, right, hdr.bottom);
        draw_text(
            dc,
            &panel.brush,
            &name,
            &panel.section,
            label_rc,
            material_color(panel.material.muted_rgb, a),
            false,
        );
        panel.brush.SetColor(&material_color(
            panel.material.muted_rgb,
            panel.material.divider_alpha * a,
        ));
        let ly = hdr.bottom - s(1.0);
        dc.FillRectangle(&rect(hdr.left, ly, hdr.right, ly + s(1.0)), &panel.brush);
        if is_custom {
            let (ren, del) = header_action_rects(hdr, dpi);
            draw_text(
                dc,
                &panel.brush,
                "\u{E70F}",
                &panel.icons,
                ren,
                material_color(panel.material.muted_rgb, 0.9 * a),
                false,
            );
            draw_text(
                dc,
                &panel.brush,
                "\u{E74D}",
                &panel.icons,
                del,
                material_color(panel.material.muted_rgb, a),
                false,
            );
        }
    }

    // program tiles (the one being dragged is dimmed at its source)
    for (i, cell) in panel.layout.cells.iter().enumerate() {
        if cell.rect.bottom < vis_top || cell.rect.top > vis_bot {
            continue;
        }
        let drag_src = panel
            .drag
            .as_ref()
            .is_some_and(|d| d.active && d.entry == cell.entry);
        let hovered =
            (panel.hovered == i as i32 || panel.focused == Some(i)) && panel.drag.is_none();
        draw_cell(
            panel,
            to_d2d(cell.rect),
            &panel.entries[cell.entry],
            a,
            hovered,
            drag_src,
        );
    }

    dc.SetTransform(&base);
    dc.PopAxisAlignedClip();

    let footer = footer_button(panel.width, panel.height, dpi);
    panel.brush.SetColor(&material_color(
        panel.material.muted_rgb,
        panel.material.divider_alpha * a,
    ));
    dc.FillRectangle(
        &rect(s(LPAD), footer.top - s(4.0), right, footer.top - s(3.0)),
        &panel.brush,
    );
    if panel.add_hovered {
        fill_round(
            dc,
            &panel.brush,
            footer,
            s(8.0),
            material_color(panel.material.hover_rgb, panel.material.hover_alpha * a),
        );
    }
    let plus = rect(
        footer.left + s(3.0),
        footer.top,
        footer.left + s(26.0),
        footer.bottom,
    );
    let ink = material_color(panel.material.accent_rgb, a);
    draw_text(dc, &panel.brush, "\u{E710}", &panel.icons, plus, ink, false);
    draw_text(
        dc,
        &panel.brush,
        "新建分类",
        &panel.section,
        rect(plus.right + s(3.0), footer.top, footer.right, footer.bottom),
        ink,
        false,
    );

    // --- slim scrollbar indicator (only when there's overflow) ---
    if panel.max_scroll > 0.5 {
        let track_h = panel.viewport_h;
        let frac = (panel.viewport_h / (panel.viewport_h + panel.max_scroll)).clamp(0.1, 1.0);
        let thumb_h = track_h * frac;
        let travel = track_h - thumb_h;
        let thumb_top = grid_top + travel * (panel.scroll / panel.max_scroll);
        let x = panel.width - s(5.0);
        let bar = rect(x, thumb_top, x + s(3.0), thumb_top + thumb_h);
        fill_round(
            dc,
            &panel.brush,
            bar,
            s(1.5),
            material_color(panel.material.muted_rgb, 0.32 * a),
        );
    }

    // --- drag ghost: keep the raw client pointer centred under the base transform ---
    if let Some(drag) = panel.drag.as_ref().filter(|d| d.active) {
        if let Some((px, py)) = inverse_transform_point(base, drag.cur_x, drag.cur_y) {
            let grid = metrics(panel.width, dpi);
            let cw = grid.cell_w;
            let ch = grid.cell_h.max(panel.entries[drag.entry].tile_height);
            let gx = px - cw / 2.0;
            let gy = py - ch / 2.0;
            let gcell = rect(gx, gy, gx + cw, gy + ch);
            fill_round(
                dc,
                &panel.brush,
                gcell,
                12.0 * dpi,
                material_color(
                    panel.material.rgb,
                    (panel.material.alpha + 0.08).min(1.0) * a,
                ),
            );
            panel.brush.SetColor(&material_color(
                panel.material.border_rgb,
                panel.material.border_alpha * a,
            ));
            dc.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: gcell,
                    radiusX: 12.0 * dpi,
                    radiusY: 12.0 * dpi,
                },
                &panel.brush,
                s(1.0),
                None,
            );
            draw_cell(panel, gcell, &panel.entries[drag.entry], a, false, false);
        }
    }

    dc.SetTransform(&Matrix3x2::identity());
    if let Err(error) = panel.glass.present() {
        let source = HWND(PANEL_HWND.load(Ordering::Relaxed) as *mut c_void);
        crate::glass::report_present_error(
            panel.owner,
            source,
            "应用抽屉 GPU 呈现失败",
            error,
            &RENDER_ERROR_POSTED,
        );
    }
}

unsafe fn wake_owner(panel: &Drawer) {
    if !panel.owner.is_invalid() {
        let _ = PostMessageW(panel.owner, crate::WM_ANIMATION_WAKE, WPARAM(0), LPARAM(0));
    }
}

/// Drive the open/close fade. Returns false once settled so the caller stops re-posting.
unsafe fn animate(hwnd: HWND, panel: &mut Drawer) -> bool {
    if !panel.animating {
        return false;
    }
    // Sample before drawing so a frame that straddles the end still gets its final pose.
    let elapsed = panel.anim_start.elapsed().as_secs_f32();
    render(panel);
    if panel.closing && elapsed >= CLOSE_ANIM_SECS {
        let _ = DestroyWindow(hwnd);
        return false;
    }
    panel.animating = elapsed
        < if panel.closing {
            CLOSE_ANIM_SECS
        } else {
            OPEN_ANIM_SECS
        };
    panel.animating
}

unsafe fn start_close(hwnd: HWND, panel: &mut Drawer) {
    if panel.closing {
        return;
    }
    panel.motion_from = panel.motion();
    panel.closing = true;
    let _ = KillTimer(hwnd, TIMER_ICON_REVEAL);
    panel.icon_reveal = IconReveal::default();
    panel.animating = true;
    panel.hovered = -1;
    panel.drag = None;
    let _ = ReleaseCapture();
    panel.anim_start = if panel.reduced_motion {
        Instant::now() - std::time::Duration::from_secs(1)
    } else {
        Instant::now()
    };
    render(panel);
    wake_owner(panel);
}

unsafe fn reopen(hwnd: HWND, panel: &mut Drawer) {
    if !panel.closing {
        return;
    }
    panel.motion_from = panel.motion();
    panel.closing = false;
    panel.animating = !panel.reduced_motion;
    panel.anim_start = if panel.reduced_motion {
        Instant::now() - std::time::Duration::from_secs(1)
    } else {
        Instant::now()
    };
    apply_pending_desktop_refresh(hwnd, panel);
    panel.icon_viewport_changed();
    schedule_icon_load(hwnd, panel);
    render(panel);
    let _ = SetForegroundWindow(hwnd);
    wake_owner(panel);
}

/// Render one drawer frame from the Dock's shared, vsync-paced animation loop.
pub unsafe fn animate_frame() -> bool {
    let raw = PANEL_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }

    let hwnd = HWND(raw as *mut c_void);
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Drawer;
    if ptr.is_null() {
        return false;
    }

    animate(hwnd, &mut *ptr)
}

/// Press on a tile arms a potential drag (it becomes a plain click if it never moves
/// past the threshold). We grab the mouse so the drag tracks outside the tile.
unsafe fn on_down(hwnd: HWND, panel: &mut Drawer, x: f32, y: f32) {
    if panel.closing {
        return;
    }
    if let Some(ci) = panel.hit_cell(x, y, panel.motion()) {
        panel.drag = Some(DragState {
            entry: panel.layout.cells[ci].entry,
            start_x: x,
            start_y: y,
            cur_x: x,
            cur_y: y,
            active: false,
        });
        SetCapture(hwnd);
    }
}

unsafe fn on_move(panel: &mut Drawer, x: f32, y: f32) {
    if panel.closing {
        return;
    }
    if let Some(drag) = panel.drag.as_mut() {
        drag.cur_x = x;
        drag.cur_y = y;
        if !drag.active && panel.query.is_empty() {
            let (dx, dy) = (x - drag.start_x, y - drag.start_y);
            if (dx * dx + dy * dy).sqrt() > DRAG_THRESHOLD * panel.dpi {
                drag.active = true;
            }
        }
        if drag.active {
            render(panel);
        }
        return;
    }
    let motion = panel.motion();
    let hovered = panel.hit_cell(x, y, motion).map(|i| i as i32).unwrap_or(-1);
    let add_hovered = panel.hit_add_button(x, y, motion);
    if hovered != panel.hovered || add_hovered != panel.add_hovered {
        panel.hovered = hovered;
        panel.add_hovered = add_hovered;
        render(panel);
    }
}

/// Persist a category edit or restore the last saved state on failure.
unsafe fn persist_categories(panel: &mut Drawer) -> bool {
    match categories::save(&panel.categories) {
        Ok(()) => {
            panel.saved_categories = panel.categories.clone();
            panel.notice = None;
            true
        }
        Err(error) => {
            panel.categories = panel.saved_categories.clone();
            panel.notice = Some("保存失败，已恢复上次分类".into());
            crate::error_log::write("保存抽屉分类失败", &error);
            false
        }
    }
}

unsafe fn append_menu_item(menu: HMENU, id: usize, text: &str, enabled: bool) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let flags = if enabled {
        MF_STRING
    } else {
        MF_STRING | MF_GRAYED
    };
    let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
}

fn path_is_pinned(path: &str) -> bool {
    let target = crate::config::path_key(Path::new(path));
    crate::config::load().ok().flatten().is_some_and(|cfg| {
        cfg.items.iter().any(|spec| {
            spec.path
                .as_deref()
                .or(spec.exe.as_deref())
                .is_some_and(|value| crate::config::path_key(Path::new(value)) == target)
        })
    })
}

unsafe fn pin_entry_to_dock(panel: &Drawer, entry: usize) {
    let Some(item) = panel.entries.get(entry) else {
        return;
    };
    let Some(path) = item.path.as_deref() else {
        return;
    };
    match crate::config::add_item(&item.label, path) {
        Ok(true) => {
            let _ = PostMessageW(
                panel.owner,
                crate::settings_window::WM_PINS_CHANGED,
                WPARAM(0),
                LPARAM(0),
            );
        }
        Ok(false) => {}
        Err(error) => crate::error_log::write("固定抽屉程序失败", &error),
    }
}

unsafe fn hide_entry(panel: &mut Drawer, entry: usize) {
    let Some(item) = panel.entries.get(entry) else {
        return;
    };
    let key = item.key.clone();
    panel.categories.hide_item(&key);
    if !persist_categories(panel) {
        panel.relayout();
        render(panel);
        return;
    }
    let old_keys: Vec<String> = panel
        .entries
        .iter()
        .map(|entry| entry.key.clone())
        .collect();
    let focused_key =
        focused_cell_key(&old_keys, &panel.layout.cells, panel.focused).map(str::to_owned);
    panel.entries.remove(entry);
    let keys: Vec<String> = panel
        .entries
        .iter()
        .map(|entry| entry.key.clone())
        .collect();
    panel.relayout_with_focus(keys, focused_key);
    render(panel);
}

unsafe fn move_entry_to_category(panel: &mut Drawer, entry: usize, target: Option<usize>) {
    let Some(item) = panel.entries.get(entry) else {
        return;
    };
    let key = item.key.clone();
    panel.categories.move_item(&key, target, usize::MAX);
    if !persist_categories(panel) {
        panel.relayout();
        render(panel);
        return;
    }
    panel.relayout();
    render(panel);
}

fn entry_index_for_key(entries: &[Entry], key: &str) -> Option<usize> {
    entries.iter().position(|entry| entry.key == key)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryMenuPage {
    Actions,
    Categories,
}

impl EntryMenuPage {
    fn navigation_key(self, key: usize, categories_selected: bool) -> usize {
        match self {
            Self::Actions if key == VK_RIGHT.0 as usize && categories_selected => ID_CTX_CATEGORIES,
            Self::Categories if key == VK_LEFT.0 as usize || key == VK_ESCAPE.0 as usize => {
                ID_CTX_BACK
            }
            _ => 0,
        }
    }
}

#[derive(Clone, Copy)]
struct EntryMenuKeys {
    menu: HMENU,
    page: EntryMenuPage,
    command: usize,
}

thread_local! {
    static ENTRY_MENU_KEYS: std::cell::Cell<Option<EntryMenuKeys>> = const { std::cell::Cell::new(None) };
}

// Win32 owns the modal loop. Intercept only the keys that switch drawer menu pages.
unsafe extern "system" fn entry_menu_filter(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == MSGF_MENU as i32 && lparam.0 != 0 {
        let msg = &*(lparam.0 as *const MSG);
        if msg.message == WM_KEYDOWN {
            if let Some(mut keys) = ENTRY_MENU_KEYS.get().filter(|keys| keys.command == 0) {
                let selected =
                    keys.page == EntryMenuPage::Actions && msg.wParam.0 == VK_RIGHT.0 as usize && {
                        let state = GetMenuState(keys.menu, ID_CTX_CATEGORIES as u32, MF_BYCOMMAND);
                        state != u32::MAX && state & MF_HILITE.0 != 0
                    };
                let command = keys.page.navigation_key(msg.wParam.0, selected);
                if command != 0 && EndMenu().is_ok() {
                    keys.command = command;
                    ENTRY_MENU_KEYS.set(Some(keys));
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

fn entry_menu_icon(id: u32) -> Option<MenuIcon> {
    match id as usize {
        ID_CTX_OPEN => Some(MenuIcon::Open),
        ID_CTX_PIN => Some(MenuIcon::Pin),
        ID_CTX_HIDE => Some(MenuIcon::Remove),
        ID_CTX_BACK => Some(MenuIcon::Back),
        ID_CTX_NEW_CATEGORY => Some(MenuIcon::Add),
        ID_CTX_CATEGORIES | ID_CTX_UNCATEGORIZED | ID_CTX_CATEGORY_BASE.. => Some(MenuIcon::Folder),
        _ => None,
    }
}

unsafe fn build_entry_menu(
    page: EntryMenuPage,
    item: &Entry,
    categories: &Categories,
) -> Result<HMENU> {
    let menu = CreatePopupMenu()?;
    if page == EntryMenuPage::Actions {
        let can_pin_path = item.path.as_deref();
        let already_pinned = can_pin_path.is_some_and(path_is_pinned);
        append_menu_item(menu, ID_CTX_OPEN, "打开", true);
        append_menu_item(
            menu,
            ID_CTX_PIN,
            if already_pinned {
                "已固定到 Dock"
            } else {
                "固定到 Dock"
            },
            can_pin_path.is_some() && !already_pinned,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_menu_item(menu, ID_CTX_CATEGORIES, "放入分类\t›", true);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_menu_item(menu, ID_CTX_HIDE, "移除该程序", true);
        return Ok(menu);
    }
    append_menu_item(menu, ID_CTX_BACK, "返回上一级", true);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append_menu_item(menu, ID_CTX_UNCATEGORIZED, "未分类", true);
    for (index, category) in categories.categories.iter().enumerate() {
        let label = category
            .name
            .replace(['\t', '\n', '\r'], " ")
            .replace('&', "&&");
        append_menu_item(menu, ID_CTX_CATEGORY_BASE + index, &label, true);
    }
    let current = categories
        .category_of(&item.key)
        .map_or(ID_CTX_UNCATEGORIZED, |index| ID_CTX_CATEGORY_BASE + index);
    CheckMenuItem(menu, current as u32, MF_BYCOMMAND.0 | MF_CHECKED.0);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append_menu_item(menu, ID_CTX_NEW_CATEGORY, "新建分类…", true);
    Ok(menu)
}

unsafe fn track_entry_menu(menu: HMENU, page: EntryMenuPage, hwnd: HWND, pt: POINT) -> usize {
    let previous = ENTRY_MENU_KEYS.replace(Some(EntryMenuKeys {
        menu,
        page,
        command: 0,
    }));
    let hook = SetWindowsHookExW(
        WH_MSGFILTER,
        Some(entry_menu_filter),
        HINSTANCE::default(),
        GetCurrentThreadId(),
    );
    let cmd = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NOANIMATION,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    if let Ok(hook) = hook {
        let _ = UnhookWindowsHookEx(hook);
    }
    let keyboard_command = ENTRY_MENU_KEYS
        .replace(previous)
        .map_or(0, |keys| keys.command);
    if keyboard_command == 0 {
        cmd.0 as usize
    } else {
        keyboard_command
    }
}

unsafe fn show_entry_menu(session: &mut DrawerSession, entry_key: &str) {
    let hwnd = session.hwnd;
    let mut pt = POINT::default();
    if GetCursorPos(&mut pt).is_err() {
        return;
    }
    let Some(panel) = session
        .state()
        .filter(|panel| !panel.closing && !panel.menu_open)
    else {
        return;
    };
    panel.menu_open = true;
    let _ = SetForegroundWindow(hwnd);

    let mut page = EntryMenuPage::Actions;
    let cmd = loop {
        let Some(panel) = session.state().filter(|panel| !panel.closing) else {
            break 0;
        };
        let Some(entry) = entry_index_for_key(&panel.entries, entry_key) else {
            break 0;
        };
        let owner = panel.owner;
        let Ok(menu) = build_entry_menu(page, &panel.entries[entry], &panel.categories) else {
            break 0;
        };
        let menu_style =
            crate::menu_style::style_drawer(menu, crate::dock_theme(owner), hwnd, entry_menu_icon);
        let cmd = track_entry_menu(menu, page, hwnd, pt);
        drop(menu_style);
        let _ = DestroyMenu(menu);
        page = match (page, cmd) {
            (EntryMenuPage::Actions, ID_CTX_CATEGORIES) => EntryMenuPage::Categories,
            (EntryMenuPage::Categories, ID_CTX_BACK) => EntryMenuPage::Actions,
            _ => break cmd,
        };
    };

    let action = {
        let Some(panel) = session.state() else { return };
        panel.menu_open = false;
        if panel.closing {
            return;
        }
        let Some(entry) = entry_index_for_key(&panel.entries, entry_key) else {
            apply_pending_desktop_refresh(hwnd, panel);
            return;
        };
        match cmd {
            ID_CTX_OPEN => DrawerAction::Launch(panel.entries[entry].launch_target()),
            ID_CTX_PIN => {
                pin_entry_to_dock(panel, entry);
                DrawerAction::None
            }
            ID_CTX_HIDE => {
                hide_entry(panel, entry);
                DrawerAction::None
            }
            ID_CTX_UNCATEGORIZED => {
                if panel.categories.category_of(entry_key).is_some() {
                    move_entry_to_category(panel, entry, None);
                }
                DrawerAction::None
            }
            ID_CTX_NEW_CATEGORY => DrawerAction::CreateCategory(Some(entry_key.to_owned())),
            id if id >= ID_CTX_CATEGORY_BASE => {
                let category = id - ID_CTX_CATEGORY_BASE;
                if category < panel.categories.categories.len()
                    && panel.categories.category_of(entry_key) != Some(category)
                {
                    move_entry_to_category(panel, entry, Some(category));
                }
                DrawerAction::None
            }
            _ => DrawerAction::None,
        }
    };
    dispatch_action(session, action);
}

unsafe fn show_background_menu(session: &mut DrawerSession) {
    let hwnd = session.hwnd;
    let (menu, owner) = {
        let Some(panel) = session
            .state()
            .filter(|panel| !panel.closing && !panel.menu_open)
        else {
            return;
        };
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        append_menu_item(menu, ID_CTX_NEW_CATEGORY, "新建分类", true);
        append_menu_item(
            menu,
            ID_CTX_RESTORE,
            "恢复已移除项目",
            !panel.categories.hidden.is_empty(),
        );
        append_menu_item(menu, ID_CTX_REFRESH, "刷新程序列表", true);
        panel.menu_open = true;
        (menu, panel.owner)
    };

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let menu_style = crate::menu_style::style(menu, crate::dock_theme(owner), hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_RETURNCMD,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    drop(menu_style);
    let _ = DestroyMenu(menu);

    let action = {
        let Some(panel) = session.state() else { return };
        panel.menu_open = false;
        if panel.closing {
            return;
        }
        match cmd.0 as usize {
            ID_CTX_NEW_CATEGORY => DrawerAction::CreateCategory(None),
            ID_CTX_RESTORE => {
                panel.categories.restore_hidden();
                if !persist_categories(panel) {
                    panel.relayout();
                    render(panel);
                } else {
                    reload_entries(hwnd, panel, false);
                }
                DrawerAction::None
            }
            ID_CTX_REFRESH => {
                reload_entries(hwnd, panel, true);
                DrawerAction::None
            }
            _ => DrawerAction::None,
        }
    };
    dispatch_action(session, action);
}

/// Commit a dropped tile into the section + slot under the cursor (None = uncategorized).
unsafe fn commit_drop(panel: &mut Drawer, entry: usize, x: f32, y: f32) {
    if panel.closing {
        return;
    }
    let motion = panel.motion();
    let Some((cx, cy)) = panel.content_point(x, y, motion) else {
        return;
    };
    let m = metrics(panel.width, panel.dpi);
    let Some((sec_idx, index)) =
        drawer_layout::drop_target(&panel.sections, &panel.layout, &m, cx, cy)
    else {
        return;
    };
    let key = panel.entries[entry].key.clone();
    let target = match panel.sections[sec_idx].kind {
        SectionKind::Custom(ci) => Some(ci),
        SectionKind::Uncategorized => None,
    };
    panel.categories.move_item(&key, target, index);
    if !persist_categories(panel) {
        panel.relayout();
        render(panel);
        return;
    }
    panel.relayout();
}

/// Delete a category; its members fall back to "未分类" (non-destructive).
unsafe fn delete_category(panel: &mut Drawer, category: usize) {
    panel.categories.remove(category);
    if !persist_categories(panel) {
        panel.relayout();
        render(panel);
        return;
    }
    panel.relayout();
    render(panel);
}

/// Open the category name prompt. The drawer is disabled (truly modal) and
/// flagged `editing` so it won't dismiss itself while the popup has focus. Only a
/// weak session identity crosses the popup's nested message loop.
unsafe fn name_category(
    session: &mut DrawerSession,
    category: Option<usize>,
    entry_key: Option<&str>,
) {
    let hwnd = session.hwnd;
    // Short-lived borrow to read the current name + flag editing — released before the
    // popup's modal loop runs, so no `&mut Drawer` is held across it.
    let (title, initial, material) = {
        let Some(panel) = session.state().filter(|panel| !panel.closing) else {
            return;
        };
        let (title, initial) = if let Some(index) = category {
            let Some(existing) = panel.categories.categories.get(index) else {
                return;
            };
            ("重命名分类", existing.name.clone())
        } else {
            ("新建分类", String::new())
        };
        panel.editing = true;
        (title, initial, panel.material)
    };
    let _ = EnableWindow(hwnd, false);

    let result = crate::drawer_input::prompt(hwnd, title, &initial, material);

    // The nested loop may have destroyed the owner or even reused its HWND.
    if session.state().is_none() {
        return;
    }
    let _ = EnableWindow(hwnd, true);
    let Some(panel) = session.state() else { return };
    panel.editing = false;
    if let Some(name) = result.filter(|name| !name.is_empty()) {
        if let Some(index) = category {
            panel.categories.rename(index, &name);
        } else {
            let index = panel.categories.add(&name);
            if let Some(key) =
                entry_key.filter(|key| entry_index_for_key(&panel.entries, key).is_some())
            {
                panel.categories.move_item(key, Some(index), 0);
            }
        }
        let _ = persist_categories(panel);
        panel.relayout();
    }
    apply_pending_desktop_refresh(hwnd, panel);
    let _ = SetForegroundWindow(hwnd);
    render(panel);
}

/// Invoke modal/system code only after the originating Drawer borrow ended.
/// Every continuation obtains the original live state again through the session.
unsafe fn dispatch_action(session: &mut DrawerSession, action: DrawerAction) {
    let hwnd = session.hwnd;
    if session.state().is_none() {
        return;
    }
    match action {
        DrawerAction::None => {}
        DrawerAction::Rename(category) => name_category(session, Some(category), None),
        DrawerAction::CreateCategory(key) => name_category(session, None, key.as_deref()),
        DrawerAction::Launch(target) => {
            desktop_scan::launch(
                target.path.as_deref(),
                target.pidl.as_ref().map(Pidl::as_ptr),
                Some(&target.key),
            );
            if let Some(panel) = session.state() {
                start_close(hwnd, panel);
            }
        }
    }
    if let Some(panel) = session.state() {
        apply_pending_desktop_refresh(hwnd, panel);
    }
}

unsafe fn handle_scroll(panel: &mut Drawer, delta: f32) {
    if panel.closing || panel.max_scroll <= 0.0 {
        return;
    }
    let step = (CELL_H + GAP_Y) * panel.dpi;
    let scroll = (panel.scroll - (delta / 120.0) * step).clamp(0.0, panel.max_scroll);
    if scroll != panel.scroll {
        panel.scroll = scroll;
        panel.icon_viewport_changed();
    }
    render(panel);
}

unsafe fn on_up(hwnd: HWND, panel: &mut Drawer, x: f32, y: f32) -> DrawerAction {
    if panel.closing {
        return DrawerAction::None;
    }
    if let Some(drag) = panel.drag.take() {
        let _ = ReleaseCapture();
        if drag.active {
            commit_drop(panel, drag.entry, x, y);
            panel.hovered = -1;
            render(panel);
        } else {
            // Never moved → a plain click: launch the tile and dismiss.
            return DrawerAction::Launch(panel.entries[drag.entry].launch_target());
        }
    } else {
        let motion = panel.motion();
        // Not a tile press: category rename/delete controls, then the "new category" button.
        if let Some((ci, action)) = panel.hit_header_action(x, y, motion) {
            match action {
                HeaderAction::Delete => delete_category(panel, ci),
                HeaderAction::Rename => return DrawerAction::Rename(ci),
            }
        } else if panel.hit_add_button(x, y, motion) {
            return DrawerAction::CreateCategory(None);
        }
    }
    apply_pending_desktop_refresh(hwnd, panel);
    DrawerAction::None
}

/// Open the drawer anchored above the dock button, sized to fit the desktop programs
/// and clamped to the work area above the dock (rows scroll if there are too many).
unsafe fn open(dock_hwnd: HWND, anchor_cx: i32, anchor_top: i32) {
    RENDER_ERROR_POSTED.store(false, Ordering::Relaxed);
    let instance: HINSTANCE = match GetModuleHandleW(None) {
        Ok(module) => module.into(),
        Err(_) => return,
    };
    let class_name = w!("FeatherDockDrawer");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassExW(&wc); // ignore "already registered"

    let work = crate::geometry::work_area(anchor_cx, anchor_top);
    let dpi = (GetDpiForWindow(dock_hwnd).max(96) as f32 / 96.0)
        .min((work.right - work.left - 16).max(1) as f32 / 180.0)
        .min((work.bottom - work.top - 16).max(1) as f32 / 200.0);
    let s = |v: f32| v * dpi;

    desktop_scan::refresh_async(dock_hwnd, false);
    let categories = categories::load();
    let available = (work.right - work.left - (16.0 * dpi) as i32).max(1) as f32;
    let cols = crate::geometry::columns(available, s(LPAD), s(CELL_W), s(GAP_X), COLS);
    let width =
        (s(LPAD) * 2.0 + cols as f32 * s(CELL_W) + cols.saturating_sub(1) as f32 * s(GAP_X))
            .min(available);

    // Use the drawing font and final column width before sizing the popup.
    let grid = metrics(width, dpi);
    let mut entries = build_entries(&categories, &[]);
    let fonts = (|| -> Result<_> {
        let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let label = app_label_format(&factory, dpi)?;
        LABEL_HEIGHTS.with_borrow_mut(|cache| {
            cache.measure(&mut entries, &factory, &label, grid.cell_w, dpi)
        })?;
        Ok((factory, label))
    })();
    let (dwrite, label) = match fonts {
        Ok(fonts) => fonts,
        Err(error) => {
            crate::error_log::write("应用抽屉名称排版失败", &error);
            return;
        }
    };
    let keys: Vec<String> = entries.iter().map(|e| e.key.clone()).collect();
    let sections = drawer_layout::sectionize(&keys, &categories);
    let layout = drawer_layout::compute(&sections, &grid, |i| entries[i].tile_height);
    let content_h = layout.content_h;

    // Clamp the height to what fits above the dock on this monitor.
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = MonitorFromPoint(
        POINT {
            x: anchor_cx,
            y: anchor_top,
        },
        MONITOR_DEFAULTTONEAREST,
    );
    let margin = s(8.0);
    let work_top = if GetMonitorInfoW(monitor, &mut info).as_bool() {
        info.rcWork.top as f32
    } else {
        0.0
    };
    let avail_above = (anchor_top as f32 - work_top - margin - s(10.0)).max(s(200.0));

    let grid_top = s(HEADER_H);
    let available_height = (work.bottom - work.top - margin as i32 * 2).max(1) as f32;
    let footer_height = s(BPAD + ADD_H + 7.0);
    let max_view = (avail_above.min(available_height) - grid_top - footer_height).max(1.0);
    let viewport_h = content_h.max(s(46.0)).min(max_view);
    let max_scroll = (content_h - viewport_h).max(0.0);
    let height = (grid_top + viewport_h + footer_height).min(available_height);

    // Place above the anchor, centered, clamped to the monitor work area.
    let mut x = anchor_cx - (width / 2.0) as i32;
    let mut y = anchor_top - height as i32 - s(10.0) as i32;
    if GetMonitorInfoW(monitor, &mut info).as_bool() {
        let m = margin as i32;
        x = crate::geometry::fit_axis(x, width as i32, info.rcWork.left, info.rcWork.right, m);
        y = crate::geometry::fit_axis(y, height as i32, info.rcWork.top, info.rcWork.bottom, m);
    }

    // The dock button's centre expressed in the panel's own client space (device px). The
    // panel may have been clamped sideways, so this is where the pop should grow *from*.
    let anchor_x = ((anchor_cx - x) as f32).clamp(0.0, width);

    let Ok(hwnd) = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
        class_name,
        w!("FeatherDock 应用抽屉"),
        WS_POPUP,
        x,
        y,
        width as i32,
        height as i32,
        None,
        None,
        instance,
        None,
    ) else {
        return;
    };

    // Share the dock's D3D11 + Direct2D devices so the startup-decoded icon
    // bitmaps can be drawn on this surface directly (no per-open upload).
    let shared = crate::dock_shared_gpu(dock_hwnd);
    let glass = match Glass::new(
        hwnd,
        width as u32,
        height as u32,
        shared.as_ref().map(|(d3d, d2d)| (d3d, d2d)),
        false,
    ) {
        Ok(glass) => glass,
        Err(error) => {
            crate::error_log::write("应用抽屉 GPU 初始化失败", &error);
            let _ = DestroyWindow(hwnd);
            return;
        }
    };

    let (brush, title, section, count, icons, glyph) = match resources(glass.dc(), &dwrite, dpi) {
        Ok(resources) => resources,
        Err(error) => {
            crate::error_log::write("应用抽屉字体初始化失败", &error);
            let _ = DestroyWindow(hwnd);
            return;
        }
    };

    // The drawer shares the dock's Direct2D device, so cached bitmaps are reused
    // directly — nothing to upload. Only entries without a cached bitmap fall through
    // to the batched decode timer.
    let pending_icons = icons_to_decode(&entries);
    let icon_view_keys = visible_tile_indices(&layout.cells, 0.0, viewport_h)
        .map(|index| entries[index].key.clone())
        .collect();
    let reduced_motion = crate::dock_layout(dock_hwnd).reduce_motion;

    let panel = Box::into_raw(Box::new(Drawer {
        lifetime: Rc::new(()),
        owner: dock_hwnd,
        material: crate::dock_theme(dock_hwnd).panel_card(),
        glass,
        brush,
        title,
        section,
        count,
        icons,
        dwrite,
        label,
        glyph,
        entries,
        saved_categories: categories.clone(),
        categories,
        notice: None,
        query: String::new(),
        pending_high_surrogate: None,
        ime_composing: false,
        focused: None,
        sections,
        layout,
        dpi,
        width,
        height,
        anchor_x,
        viewport_h,
        scroll: 0.0,
        max_scroll,
        hovered: -1,
        add_hovered: false,
        drag: None,
        editing: false,
        menu_open: false,
        closing: false,
        desktop_refresh_pending: false,
        reduced_motion,
        animating: !reduced_motion,
        anim_start: if reduced_motion {
            Instant::now() - std::time::Duration::from_secs(1)
        } else {
            Instant::now()
        },
        motion_from: PanelMotion::HIDDEN,
        pending_icons,
        icon_timer_armed: false,
        icon_reveal: IconReveal::default(),
        icon_view_keys,
        icon_results: None,
        extraction_keys: Vec::new(),
    }));
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, panel as isize);
    PANEL_HWND.store(hwnd.0 as isize, Ordering::Relaxed);

    render(&*panel);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    schedule_icon_load(hwnd, &mut *panel);
    wake_owner(&*panel);
}

/// Build the brush and text formats for the drawer.
unsafe fn resources(
    dc: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    dpi: f32,
) -> Result<(
    ID2D1SolidColorBrush,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
)> {
    let brush = dc.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)?;

    let make = |family: PCWSTR, size: f32| -> Result<IDWriteTextFormat> {
        dwrite.CreateTextFormat(
            family,
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!(""),
        )
    };

    let title = crate::panel_chrome::text_format(
        dwrite,
        17.0 * dpi,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        DWRITE_TEXT_ALIGNMENT_LEADING,
    )?;
    let section = crate::panel_chrome::text_format(
        dwrite,
        12.0 * dpi,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_TEXT_ALIGNMENT_LEADING,
    )?;
    let count = crate::panel_chrome::text_format(
        dwrite,
        11.5 * dpi,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_TEXT_ALIGNMENT_TRAILING,
    )?;
    let icons = crate::panel_chrome::icon_format(dwrite, 13.0 * dpi)?;

    let glyph = make(w!("Segoe UI Emoji"), ICON * 0.5 * dpi)?;
    glyph.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
    glyph.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

    Ok((brush, title, section, count, icons, glyph))
}

/// Close through the normal animated path, including when its theme changes.
pub unsafe fn hide() {
    let raw = PANEL_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        let hwnd = HWND(raw as *mut c_void);
        if IsWindow(hwnd).as_bool() {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Destroy the GPU popup synchronously before its owner's devices are dropped.
/// Exit must not enqueue the normal close animation or another owner frame.
pub unsafe fn shutdown() {
    RENDER_ERROR_POSTED.store(false, Ordering::Relaxed);
    let raw = PANEL_HWND.swap(0, Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    if IsWindow(hwnd).as_bool() {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Drawer;
        if !ptr.is_null() {
            (*ptr).closing = true;
            (*ptr).owner = HWND::default();
        }
        let _ = DestroyWindow(hwnd);
    }
}

/// Toggle the drawer anchored above a dock button. The click that dismisses through
/// click-away stays consumed even while the close animation is still running; only a
/// separate toggle reverses that closing window in place.
pub unsafe fn toggle(dock_hwnd: HWND, anchor_cx: i32, anchor_top: i32) {
    let existing = PANEL_HWND.load(Ordering::Relaxed);
    if existing != 0 {
        let hwnd = HWND(existing as *mut c_void);
        if IsWindow(hwnd).as_bool() {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Drawer;
            if ptr.is_null() {
                clear_reopen_guard();
                let _ = SendMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            } else if (*ptr).closing {
                let should_reopen = CLICK_AWAY_GUARD.with(|slot| {
                    reopen_closing_with_toggle(
                        &mut slot.borrow_mut(),
                        dock_hwnd.0 as isize,
                        GetTickCount(),
                    )
                });
                if should_reopen {
                    reopen(hwnd, &mut *ptr);
                }
            } else {
                clear_reopen_guard();
                start_close(hwnd, &mut *ptr);
            }
            return;
        }
    }
    if consume_reopen_guard(dock_hwnd, GetTickCount()) {
        return;
    }
    open(dock_hwnd, anchor_cx, anchor_top);
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if let Some(result) = crate::menu_style::handle_message(hwnd, msg, wparam, lparam) {
            return result;
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Drawer;
        if msg == WM_KEYDOWN
            && !ptr.is_null()
            && ime_owns_key((*ptr).ime_composing, wparam.0 as u32)
        {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        match msg {
            WM_IME_STARTCOMPOSITION if !ptr.is_null() => {
                (*ptr).ime_composing = true;
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_IME_ENDCOMPOSITION if !ptr.is_null() => {
                (*ptr).ime_composing = false;
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_LBUTTONDOWN if !ptr.is_null() => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                on_down(hwnd, &mut *ptr, x, y);
                LRESULT(0)
            }
            WM_MOUSEMOVE if !ptr.is_null() => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                on_move(&mut *ptr, x, y);
                LRESULT(0)
            }
            WM_MOUSEWHEEL if !ptr.is_null() => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
                handle_scroll(&mut *ptr, delta);
                LRESULT(0)
            }
            WM_LBUTTONUP if !ptr.is_null() => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                if let Some(mut session) = DrawerSession::capture(hwnd) {
                    let action = on_up(hwnd, &mut *ptr, x, y);
                    dispatch_action(&mut session, action);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP if !ptr.is_null() => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let Some(mut session) = DrawerSession::capture(hwnd) else {
                    return LRESULT(0);
                };
                let entry_key = {
                    let panel = &*ptr;
                    if panel.closing {
                        return LRESULT(0);
                    }
                    panel
                        .hit_cell(x, y, panel.motion())
                        .map(|ci| panel.entries[panel.layout.cells[ci].entry].key.clone())
                };
                if let Some(key) = entry_key {
                    show_entry_menu(&mut session, &key);
                } else {
                    show_background_menu(&mut session);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                // Lost activation (clicked another window) -> dismiss. WA_INACTIVE == 0.
                // But never while a rename popup is up (it steals focus on purpose).
                let editing = !ptr.is_null() && (*ptr).editing;
                if (wparam.0 & 0xFFFF) == 0 && !editing {
                    if !ptr.is_null() {
                        let panel = &mut *ptr;
                        if !panel.closing {
                            let activated = HWND(lparam.0 as *mut c_void);
                            record_click_away_guard(panel.owner, activated, GetTickCount());
                        }
                        start_close(hwnd, panel);
                    } else {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_ICON_LOAD && !ptr.is_null() => {
                let panel = &mut *ptr;
                if panel.closing
                    || !decode_pending_batch(
                        panel.glass.dc(),
                        &panel.entries,
                        &mut panel.pending_icons,
                    )
                {
                    let _ = KillTimer(hwnd, TIMER_ICON_LOAD);
                    panel.icon_timer_armed = false;
                }
                if panel.update_visible_icons(hwnd) {
                    render(panel);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_ICON_REVEAL && !ptr.is_null() => {
                let panel = &mut *ptr;
                if panel.update_visible_icons(hwnd) {
                    render(panel);
                }
                LRESULT(0)
            }
            WM_APP_ICONS_READY if !ptr.is_null() => {
                // The background extraction finished: merge its BMPs into the cache,
                // queue the newly-covered entries for decode, and remember which
                // keys failed so we don't re-extract them every open.
                let panel = &mut *ptr;
                let Some(results) = panel
                    .icon_results
                    .as_ref()
                    .and_then(|rx| rx.try_recv().ok())
                else {
                    return LRESULT(0);
                };
                panel.icon_results = None;
                mark_failed_jobs(&panel.extraction_keys, &results);
                panel.extraction_keys.clear();
                PRELOADED_ICONS.with(|cache| {
                    let mut cache = cache.borrow_mut();
                    cache.extend(results);
                    for (i, entry) in panel.entries.iter_mut().enumerate() {
                        if entry.preloaded_icon.is_none() {
                            entry.preloaded_icon = cache.get(&entry.key).cloned();
                            if entry.preloaded_icon.is_some() && entry.icon.is_none() {
                                panel.pending_icons.push(i);
                            }
                        }
                    }
                });
                schedule_icon_load(hwnd, panel);
                // An unsuccessful extraction can be the last outstanding visible tile.
                if panel.update_visible_icons(hwnd) {
                    render(panel);
                }
                LRESULT(0)
            }
            WM_CHAR if !ptr.is_null() && wparam.0 >= 0x20 && wparam.0 != 0x7f => {
                let panel = &mut *ptr;
                if push_query_utf16(
                    &mut panel.query,
                    &mut panel.pending_high_surrogate,
                    wparam.0 as u16,
                ) {
                    panel.scroll = 0.0;
                    panel.relayout();
                    render(panel);
                }
                LRESULT(0)
            }
            WM_KEYDOWN
                if !ptr.is_null()
                    && matches!(wparam.0 as u32, 0x08 | 0x09 | 0x0d | 0x25..=0x28) =>
            {
                if wparam.0 == 0x0d {
                    let action = {
                        let panel = &*ptr;
                        panel
                            .focused
                            .and_then(|i| panel.layout.cells.get(i))
                            .map(|cell| {
                                DrawerAction::Launch(panel.entries[cell.entry].launch_target())
                            })
                            .unwrap_or(DrawerAction::None)
                    };
                    if let Some(mut session) = DrawerSession::capture(hwnd) {
                        dispatch_action(&mut session, action);
                    }
                    return LRESULT(0);
                }
                let panel = &mut *ptr;
                let key = wparam.0 as u32;
                if key == 0x08 {
                    if panel.pending_high_surrogate.take().is_none() {
                        panel.query.pop();
                    }
                    panel.scroll = 0.0;
                    panel.relayout();
                    render(panel);
                    return LRESULT(0);
                }
                let count = panel.layout.cells.len();
                if count > 0 {
                    let cols = metrics(panel.width, panel.dpi).cols;
                    let current = panel.focused.unwrap_or(0);
                    let index = if panel.focused.is_none() {
                        0
                    } else {
                        match key {
                            0x25 => current.saturating_sub(1),
                            0x26 => current.saturating_sub(cols),
                            0x28 => (current + cols).min(count - 1),
                            _ => (current + 1).min(count - 1),
                        }
                    };
                    panel.focused = Some(index);
                    let cell = &panel.layout.cells[index];
                    let previous_scroll = panel.scroll;
                    if cell.rect.bottom - cell.rect.top >= panel.viewport_h
                        || cell.rect.top < panel.scroll
                    {
                        panel.scroll = cell.rect.top;
                    } else if cell.rect.bottom > panel.scroll + panel.viewport_h {
                        panel.scroll = (cell.rect.bottom - panel.viewport_h).min(panel.max_scroll);
                    }
                    if previous_scroll != panel.scroll {
                        panel.icon_viewport_changed();
                    }
                    render(panel);
                }
                LRESULT(0)
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
                if let Some(panel) = ptr.as_mut().filter(|panel| {
                    !panel.query.is_empty() || panel.pending_high_surrogate.is_some()
                }) {
                    panel.query.clear();
                    panel.pending_high_surrogate = None;
                    panel.scroll = 0.0;
                    panel.relayout();
                    render(panel);
                    return LRESULT(0);
                }
                // Esc cancels an in-flight drag; otherwise it closes the drawer.
                if ptr.is_null() {
                    let _ = DestroyWindow(hwnd);
                } else {
                    let panel = &mut *ptr;
                    if panel.drag.is_some() {
                        panel.drag = None;
                        let _ = ReleaseCapture();
                        apply_pending_desktop_refresh(hwnd, panel);
                        render(panel);
                    } else {
                        start_close(hwnd, panel);
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                if ptr.is_null() {
                    let _ = DestroyWindow(hwnd);
                } else {
                    start_close(hwnd, &mut *ptr);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = KillTimer(hwnd, TIMER_ICON_LOAD);
                let _ = KillTimer(hwnd, TIMER_ICON_REVEAL);
                PANEL_HWND.store(0, Ordering::Relaxed);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                RENDER_ERROR_POSTED.store(false, Ordering::Relaxed);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                if !ptr.is_null() {
                    drop(Box::from_raw(ptr));
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_entry_menu, entry_index_for_key, Categories, DrawerSession, Entry, EntryMenuPage,
        ID_CTX_BACK, ID_CTX_CATEGORIES, ID_CTX_CATEGORY_BASE, ID_CTX_NEW_CATEGORY,
        ID_CTX_UNCATEGORIZED, VK_ESCAPE, VK_LEFT, VK_RIGHT,
    };
    use super::{
        click_away_guard, content_point_from_client, fit_icon, focused_cell_for_key,
        focused_cell_key, ime_owns_key, in_rect, mul, panel_transform, push_query_utf16, rect,
        reopen_closing_with_toggle, take_desktop_refresh_pending, take_reopen_guard,
        transform_point, transition_from, translate, PanelMotion, CLOSE_ANIM_SECS, D2D_SIZE_F,
        MAX_QUERY_CHARS, OPEN_ANIM_SECS, REOPEN_GUARD_MS,
    };
    use std::rc::Rc;
    use windows::Win32::Foundation::HWND;

    fn cells(entries: &[usize]) -> Vec<crate::drawer_layout::Cell> {
        entries
            .iter()
            .map(|&entry| crate::drawer_layout::Cell {
                entry,
                rect: crate::drawer_layout::Rect {
                    left: 0.0,
                    top: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                },
            })
            .collect()
    }

    #[test]
    fn wrapped_app_names_fit_the_drawn_cells_at_each_scale_and_width() {
        use super::*;
        let names = [
            "Steam",
            "Visual Studio Code",
            "Epic Games Launcher",
            "英雄联盟 WeGame版",
            "Microsoft Edge",
            "Wallpaper Engine：壁纸引擎 桌面动态壁纸编辑器",
            "ThisIsOneVeryLongUnbrokenApplicationName",
            "Steam",
        ];
        let mut entries: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(i, name)| Entry {
                label: (*name).into(),
                key: i.to_string(),
                path: None,
                pidl: None,
                icon: None,
                preloaded_icon: None,
                glyph: "",
                color: (0.0, 0.0, 0.0),
                tile_height: 0.0,
            })
            .collect();
        let keys: Vec<_> = entries.iter().map(|entry| entry.key.clone()).collect();
        let sections = drawer_layout::sectionize(&keys, &Categories::default());
        let mut cache = LabelHeights::default();
        unsafe {
            let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            for dpi in [0.75, 1.0, 1.25, 1.5, 2.0, 2.5] {
                let format = app_label_format(&factory, dpi).unwrap();
                for cell_width in [CELL_W, 68.0, CELL_W] {
                    let grid = metrics((2.0 * LPAD + cell_width) * dpi, dpi);
                    cache
                        .measure(&mut entries, &factory, &format, grid.cell_w, dpi)
                        .unwrap();
                    let layout =
                        drawer_layout::compute(&sections, &grid, |i| entries[i].tile_height);
                    for cell in &layout.cells {
                        let name = &entries[cell.entry].label;
                        let bounds = app_label_box(to_d2d(cell.rect), dpi);
                        let text = factory
                            .CreateTextLayout(
                                &wide(name),
                                &format,
                                bounds.right - bounds.left,
                                f32::MAX,
                            )
                            .unwrap();
                        let mut measured = DWRITE_TEXT_METRICS::default();
                        text.GetMetrics(&mut measured).unwrap();
                        assert!(
                            bounds.bottom - bounds.top >= measured.height,
                            "{name} at {dpi}x"
                        );
                        if name == "Steam" {
                            assert!((cell.rect.bottom - cell.rect.top - grid.cell_h).abs() < 0.01);
                        } else if cell.entry == 5 || cell.entry == 6 {
                            assert!(measured.lineCount >= 3, "{name}");
                        } else {
                            assert!(measured.lineCount >= 2, "{name}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn viewport_icons_commit_together_and_slow_shell_allows_one_preview() {
        use super::{IconReveal, ICON_REVEAL_GRACE};
        let start = std::time::Instant::now();
        let mut reveal = IconReveal::default();
        assert!(!reveal.should_present(start, true, true));
        assert!(!reveal.should_present(start + ICON_REVEAL_GRACE / 2, true, true));
        assert!(reveal.should_present(start + ICON_REVEAL_GRACE / 2, true, false));
        assert!(reveal.deadline.is_none());

        let mut slow = IconReveal::default();
        assert!(!slow.should_present(start, false, true));
        assert!(slow.deadline.is_none());
        assert!(!slow.should_present(start, true, true));
        assert!(slow.should_present(start + ICON_REVEAL_GRACE, true, true));
        assert!(!slow.should_present(start + ICON_REVEAL_GRACE * 2, true, true));
        assert!(slow.should_present(start + ICON_REVEAL_GRACE * 3, true, false));
    }

    #[test]
    fn icon_queue_decodes_visible_tiles_in_layout_order_first() {
        let mut layout = cells(&[3, 4, 1, 0]);
        for (row, cell) in layout.iter_mut().enumerate() {
            cell.rect.top = row as f32 * 60.0;
            cell.rect.bottom = cell.rect.top + 50.0;
        }
        let mut pending = vec![0, 1, 2, 3, 4];
        super::prioritize_visible_icons(&mut pending, &layout, 65.0, 95.0);
        assert_eq!(pending.pop(), Some(4));
        assert_eq!(pending.pop(), Some(1));
        pending.sort_unstable();
        assert_eq!(pending, [0, 2, 3]);
    }

    #[test]
    fn extraction_serves_visible_batches_before_offscreen_and_skips_completed_attempts() {
        let mut entries: Vec<_> = (0..12)
            .map(|i| Entry {
                key: format!("batch-test-{i}"),
                label: String::new(),
                tile_height: 0.0,
                path: Some(format!("app{i}.exe")),
                pidl: None,
                icon: None,
                preloaded_icon: None,
                glyph: "",
                color: (0.0, 0.0, 0.0),
            })
            .collect();
        let layout = cells(&[11, 7, 6, 0, 3, 4, 8]);
        let jobs = |entries: &[Entry]| super::missing_extraction_jobs(entries, &layout, 0.0, 100.0);
        let first = jobs(&entries);
        let first_keys: Vec<_> = first.into_iter().map(|(key, _)| key).collect();
        assert_eq!(
            first_keys,
            [11, 7, 6, 0, 3, 4].map(|i| format!("batch-test-{i}"))
        );
        // One tile failed and the other five now have BMPs. Neither should be extracted again.
        super::mark_failed_jobs(&first_keys[..1], &[]);
        for i in [7, 6, 0, 3, 4] {
            entries[i].preloaded_icon = Some("ready.bmp".into());
        }
        assert_eq!(jobs(&entries), [("batch-test-8".into(), "app8.exe".into())]);
        entries[8].preloaded_icon = Some("ready.bmp".into());
        let remaining: Vec<_> = jobs(&entries).into_iter().map(|(key, _)| key).collect();
        assert_eq!(
            remaining,
            [1, 2, 5, 9, 10].map(|i| format!("batch-test-{i}"))
        );
        super::FAILED_EXTRACT.with(|failed| failed.borrow_mut().remove("batch-test-11"));
    }

    #[test]
    fn deferred_desktop_refresh_is_coalesced_and_applied_once() {
        let mut pending = false;
        assert!(!take_desktop_refresh_pending(
            &mut pending,
            false,
            false,
            false,
            false
        ));
        for (editing, menu, dragging, closing) in [
            (true, false, false, false),
            (false, true, false, false),
            (false, false, true, false),
            (false, false, false, true),
        ] {
            pending = true;
            assert!(!take_desktop_refresh_pending(
                &mut pending,
                editing,
                menu,
                dragging,
                closing
            ));
            // More scan completions while busy remain one pending refresh.
            pending = true;
            assert!(!take_desktop_refresh_pending(
                &mut pending,
                editing,
                menu,
                dragging,
                closing
            ));
            assert!(pending);
            assert!(take_desktop_refresh_pending(
                &mut pending,
                false,
                false,
                false,
                false
            ));
        }
        assert!(!pending);
        assert!(!take_desktop_refresh_pending(
            &mut pending,
            false,
            false,
            false,
            false
        ));
    }

    #[test]
    fn modal_return_rejects_a_destroyed_or_replaced_drawer() {
        let lifetime = Rc::new(());
        let mut session = DrawerSession {
            hwnd: HWND::default(),
            lifetime: Rc::downgrade(&lifetime),
        };
        assert!(session.identifies(&lifetime));
        let replacement = Rc::new(());
        assert!(!session.identifies(&replacement));
        // A nested callback destroys the old drawer before its caller resumes.
        drop(lifetime);
        assert!(session.lifetime.upgrade().is_none());
        assert!(unsafe { session.state() }.is_none());
        assert!(!session.identifies(&replacement));
    }

    #[test]
    fn menu_target_and_launch_snapshot_survive_reordered_or_removed_entries() {
        let entry = |key: &str| Entry {
            label: key.into(),
            tile_height: 0.0,
            key: key.into(),
            path: Some(format!(r"C:\{key}.exe")),
            pidl: None,
            icon: None,
            preloaded_icon: None,
            glyph: "",
            color: (0.0, 0.0, 0.0),
        };
        let mut entries = vec![entry("a"), entry("target"), entry("b")];
        let key = entries[1].key.clone();
        entries.insert(0, entry("new"));
        entries.swap(0, 2);
        let index = entry_index_for_key(&entries, &key).unwrap();
        assert_eq!(entries[index].label, "target");
        let launch = entries[index].launch_target();
        entries.remove(index);
        assert_eq!(entry_index_for_key(&entries, &key), None);
        drop(entries);
        assert_eq!(launch.key, "target");
        assert_eq!(launch.path.as_deref(), Some(r"C:\target.exe"));
    }

    #[test]
    fn only_the_category_page_intercepts_escape_and_left() {
        let actions = EntryMenuPage::Actions;
        let categories = EntryMenuPage::Categories;
        assert_eq!(
            actions.navigation_key(VK_RIGHT.0.into(), true),
            ID_CTX_CATEGORIES
        );
        assert_eq!(actions.navigation_key(VK_RIGHT.0.into(), false), 0);
        for key in [VK_ESCAPE, VK_LEFT] {
            assert_eq!(actions.navigation_key(key.0.into(), true), 0);
            assert_eq!(categories.navigation_key(key.0.into(), false), ID_CTX_BACK);
        }
    }

    #[test]
    fn category_page_checks_the_current_assignment_and_has_a_back_command() {
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyMenu, GetMenuItemID, GetMenuState, GetSubMenu, MF_BYCOMMAND, MF_CHECKED,
        };

        let item = Entry {
            label: "Terminal".into(),
            tile_height: 0.0,
            key: "terminal".into(),
            path: None,
            pidl: None,
            icon: None,
            preloaded_icon: None,
            glyph: "",
            color: (0.0, 0.0, 0.0),
        };
        let mut categories = Categories::default();
        categories.add("Tools & Work");
        unsafe {
            let actions = build_entry_menu(EntryMenuPage::Actions, &item, &categories).unwrap();
            assert_eq!(GetMenuItemID(actions, 3), ID_CTX_CATEGORIES as u32);
            assert!(GetSubMenu(actions, 3).0.is_null());
            DestroyMenu(actions).unwrap();
            for assignment in [None, Some(0)] {
                categories.move_item(&item.key, assignment, 0);
                let menu = build_entry_menu(EntryMenuPage::Categories, &item, &categories).unwrap();
                assert_eq!(GetMenuItemID(menu, 0), ID_CTX_BACK as u32);
                assert_eq!(GetMenuItemID(menu, 5), ID_CTX_NEW_CATEGORY as u32);
                for (id, expected) in [
                    (ID_CTX_UNCATEGORIZED, None),
                    (ID_CTX_CATEGORY_BASE, Some(0)),
                ] {
                    let state = GetMenuState(menu, id as u32, MF_BYCOMMAND);
                    assert_ne!(state, u32::MAX);
                    assert_eq!(state & MF_CHECKED.0 != 0, assignment == expected);
                }
                DestroyMenu(menu).unwrap();
            }
        }
    }

    #[test]
    fn focus_follows_entry_key_across_reload_and_query_fallback() {
        let old_keys = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let old_cells = cells(&[0, 2, 1]);
        let focused_key = focused_cell_key(&old_keys, &old_cells, Some(1)).map(str::to_owned);
        assert_eq!(focused_key.as_deref(), Some("c"));

        let new_keys = vec!["x".to_string(), "c".to_string(), "a".to_string()];
        let new_cells = cells(&[2, 0, 1]);
        assert_eq!(
            focused_cell_for_key(&new_keys, &new_cells, focused_key.as_deref()),
            Some(2)
        );
        assert_eq!(
            focused_cell_for_key(&new_keys, &cells(&[2, 0]), focused_key.as_deref()),
            None
        );
        assert_eq!(focused_cell_key(&new_keys, &new_cells, Some(99)), None);
    }

    #[test]
    fn wm_char_decodes_surrogate_pairs_as_one_query_char() {
        let mut query = String::new();
        let mut pending_high = None;
        for unit in "A😀B".encode_utf16() {
            push_query_utf16(&mut query, &mut pending_high, unit);
        }
        assert_eq!(query, "A😀B");
        assert_eq!(pending_high, None);
    }

    #[test]
    fn unmatched_surrogates_do_not_drop_neighbouring_input() {
        let mut query = String::new();
        let mut pending_high = None;
        push_query_utf16(&mut query, &mut pending_high, 0xD83D);
        push_query_utf16(&mut query, &mut pending_high, 'x' as u16);
        push_query_utf16(&mut query, &mut pending_high, 0xDC00);
        assert_eq!(query, "�x�");
        assert_eq!(pending_high, None);

        query.clear();
        push_query_utf16(&mut query, &mut pending_high, 0xD800);
        push_query_utf16(&mut query, &mut pending_high, 0xD801);
        push_query_utf16(&mut query, &mut pending_high, 'z' as u16);
        assert_eq!(query, "��z");
        assert_eq!(pending_high, None);
    }

    #[test]
    fn surrogate_pairs_and_full_queries_obey_the_scalar_limit() {
        let mut query = "a".repeat(MAX_QUERY_CHARS - 1);
        let mut pending_high = None;
        assert!(!push_query_utf16(&mut query, &mut pending_high, 0xD83D));
        assert!(push_query_utf16(&mut query, &mut pending_high, 0xDE00));
        assert_eq!(query.chars().count(), MAX_QUERY_CHARS);
        assert!(query.ends_with('😀'));
        assert!(!push_query_utf16(&mut query, &mut pending_high, 'b' as u16));
        assert_eq!(query.chars().count(), MAX_QUERY_CHARS);

        assert!(!push_query_utf16(&mut query, &mut pending_high, 0xD83D));
        assert!(!push_query_utf16(&mut query, &mut pending_high, 0xDE00));
        assert_eq!(pending_high, None);
        assert_eq!(query.chars().count(), MAX_QUERY_CHARS);
    }

    #[test]
    fn composing_ime_owns_navigation_commit_cancel_and_delete_keys() {
        for key in [0x08, 0x0d, 0x1b, 0x25, 0x26, 0x27, 0x28] {
            assert!(ime_owns_key(true, key));
            assert!(!ime_owns_key(false, key));
        }
        assert!(!ime_owns_key(true, 0x09));
        assert!(!ime_owns_key(true, 'A' as u32));
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.0001,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_motion(actual: PanelMotion, expected: PanelMotion) {
        assert_close(actual.alpha, expected.alpha);
        assert_close(actual.e, expected.e);
    }

    #[test]
    fn small_shell_icons_fill_the_drawer_slot() {
        let dest = fit_icon(
            rect(10.0, 20.0, 66.0, 76.0),
            D2D_SIZE_F {
                width: 16.0,
                height: 16.0,
            },
        );
        assert_eq!(
            (dest.left, dest.top, dest.right, dest.bottom),
            (10.0, 20.0, 66.0, 76.0)
        );
    }

    #[test]
    fn fitting_icons_preserves_aspect_ratio_and_centers_them() {
        let dest = fit_icon(
            rect(0.0, 0.0, 56.0, 56.0),
            D2D_SIZE_F {
                width: 32.0,
                height: 16.0,
            },
        );
        assert_eq!(
            (dest.left, dest.top, dest.right, dest.bottom),
            (0.0, 14.0, 56.0, 42.0)
        );
        let dest = fit_icon(
            rect(0.0, 0.0, 56.0, 56.0),
            D2D_SIZE_F {
                width: 256.0,
                height: 256.0,
            },
        );
        assert_eq!(
            (dest.left, dest.top, dest.right, dest.bottom),
            (0.0, 0.0, 56.0, 56.0)
        );
    }

    #[test]
    fn middle_frame_render_point_inverts_to_the_same_content_hit() {
        let motion = transition_from(PanelMotion::HIDDEN, false, OPEN_ANIM_SECS * 0.43);
        assert!(motion.e > 0.0 && motion.e < 1.0);
        let base = panel_transform(motion, 117.0, 420.0, 1.5);
        let grid_top = 48.0;
        let viewport_h = 280.0;
        let scroll = 73.0;
        let content = (88.0, 146.0);
        let content_to_client = mul(translate(0.0, grid_top - scroll), base);
        let client = transform_point(content_to_client, content.0, content.1);

        let hit = content_point_from_client(base, grid_top, viewport_h, scroll, client.0, client.1)
            .expect("rendered content point must remain inside the viewport");
        assert_close(hit.0, content.0);
        assert_close(hit.1, content.1);
        assert!(in_rect(&rect(40.0, 120.0, 140.0, 200.0), hit.0, hit.1));

        let title = transform_point(base, 88.0, grid_top - 0.5);
        assert!(
            content_point_from_client(base, grid_top, viewport_h, scroll, title.0, title.1,)
                .is_none()
        );
    }

    #[test]
    fn scrolled_header_actions_share_the_grid_transform_during_open_and_close() {
        let (rename, delete) = super::header_action_rects(rect(12.0, 120.0, 300.0, 150.0), 1.0);
        let grid_top = 72.0;
        let viewport_h = 240.0;
        let scroll = 90.0;
        for motion in [
            transition_from(PanelMotion::HIDDEN, false, OPEN_ANIM_SECS * 0.1),
            transition_from(PanelMotion::VISIBLE, true, CLOSE_ANIM_SECS * 0.6),
        ] {
            let base = panel_transform(motion, 70.0, 420.0, 1.0);
            let drawing = mul(translate(0.0, grid_top - scroll), base);
            for (button, other) in [(rename, delete), (delete, rename)] {
                let client = transform_point(drawing, button.left + 1.0, button.top + 1.0);
                let hit = content_point_from_client(
                    base, grid_top, viewport_h, scroll, client.0, client.1,
                )
                .unwrap();
                assert!(in_rect(&button, hit.0, hit.1));
                assert!(!in_rect(&other, hit.0, hit.1));
            }
        }
    }

    #[test]
    fn only_dock_click_away_arms_a_one_shot_reopen_guard() {
        let owner = 42;
        assert_eq!(click_away_guard(owner, 77, 1_000), None);
        assert_eq!(click_away_guard(0, 0, 1_000), None);

        let mut guard = click_away_guard(owner, owner, 1_000);
        assert!(take_reopen_guard(
            &mut guard,
            owner,
            1_000 + REOPEN_GUARD_MS - 1,
        ));
        assert!(!take_reopen_guard(&mut guard, owner, 1_000));

        let mut expired = click_away_guard(owner, owner, 1_000);
        assert!(!take_reopen_guard(
            &mut expired,
            owner,
            1_000 + REOPEN_GUARD_MS,
        ));

        let mut other_owner = click_away_guard(owner, owner, 1_000);
        assert!(!take_reopen_guard(&mut other_owner, 99, 1_001));
        assert_eq!(other_owner, None);
    }

    #[test]
    fn click_away_close_consumes_only_the_original_dock_toggle() {
        let owner = 42;
        let mut click_away = click_away_guard(owner, owner, 1_000);
        assert!(!reopen_closing_with_toggle(&mut click_away, owner, 1_005));
        assert_eq!(click_away, None);

        let mut independent_toggle = None;
        assert!(reopen_closing_with_toggle(
            &mut independent_toggle,
            owner,
            1_006
        ));
    }

    #[test]
    fn reopen_guard_age_handles_get_tick_count_wrap() {
        let owner = 42;
        let tick = u32::MAX - 99;
        let mut fresh = click_away_guard(owner, owner, tick);
        assert!(take_reopen_guard(&mut fresh, owner, 50));

        let mut expired = click_away_guard(owner, owner, tick);
        assert!(!take_reopen_guard(&mut expired, owner, 150));
    }

    #[test]
    fn close_reopen_is_continuous_and_preserves_normal_curves() {
        let opening = transition_from(PanelMotion::HIDDEN, false, OPEN_ANIM_SECS * 0.5);
        assert_close(opening.alpha, 0.5);
        assert_close(opening.e, 0.96875);
        let closing = transition_from(PanelMotion::VISIBLE, true, CLOSE_ANIM_SECS * 0.5);
        assert_close(closing.alpha, 0.5);
        assert_close(closing.e, 0.875);

        let sampled = transition_from(PanelMotion::VISIBLE, true, CLOSE_ANIM_SECS * 0.37);
        assert!(sampled.alpha > 0.0 && sampled.alpha < 1.0);
        assert!(sampled.e > 0.0 && sampled.e < 1.0);
        assert_motion(transition_from(sampled, false, 0.0), sampled);
        assert_motion(
            transition_from(sampled, false, OPEN_ANIM_SECS),
            PanelMotion::VISIBLE,
        );
    }

    #[test]
    fn drawer_uses_shared_frame_loop_instead_of_self_posting() {
        let source = include_str!("drawer.rs");
        let production = source
            .rsplit_once("#[cfg(test)]")
            .map(|(production, _)| production)
            .expect("drawer production source");

        assert!(production.contains("pub unsafe fn animate_frame()"));
        assert!(!production.contains("const WM_ANIM"));
        assert!(!production.contains("schedule_frame("));
    }
}
