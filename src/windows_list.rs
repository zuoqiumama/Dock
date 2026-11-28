//! Live list of "alt-tab" windows — the apps currently open on the taskbar.
//!
//! Updated ENTIRELY via WinEvent hooks (create/destroy/show/hide/foreground/
//! name-change), never by polling. Idle = no hooks fire = 0% CPU, preserving the
//! project's core promise. On a real change we post one message to the dock and
//! it re-enumerates + re-renders a single frame.

use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::PWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::*;

#[link(name = "user32")]
extern "system" {
    fn SwitchToThisWindow(hwnd: HWND, fAltTab: BOOL);
}

/// Posted to the dock window whenever the set of open windows may have changed.
pub const WM_WINDOWS_CHANGED: u32 = WM_APP + 0x21;

const VK_LWIN: VIRTUAL_KEY = VIRTUAL_KEY(0x5B);
const OBJID_WINDOW: i32 = 0;
const GCLP_HICON: i32 = -14;
const SC_MINIMIZE_COMMAND: usize = 0xF020;

/// Target dock window the hook callback posts to (set in `install_hooks`).
static DOCK_HWND: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningWindow {
    pub hwnd: isize,
    pub title: String,
    pub exe_path: Option<String>,
    pub app_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningGroup {
    pub key: String,
    pub label: String,
    pub icon_path: Option<String>,
    pub windows: Vec<RunningWindow>,
}

fn hwnd_from(raw: isize) -> HWND {
    HWND(raw as *mut c_void)
}

/// Per-enumeration scratch: the windows we collect, plus a PID→exe-path memo so a
/// multi-window app (a browser with a dozen tabs-as-windows) costs one `OpenProcess` +
/// path query per process instead of one per window. The memo is scoped to a single
/// `enumerate_sorted` call and thrown away after — never persisted, so a PID reused by a
/// different process after this call can't return a stale path.
struct EnumCtx {
    list: Vec<RunningWindow>,
    exe_by_pid: HashMap<u32, Option<String>>,
}

/// Enumerate open windows, sorted by handle for a stable left-to-right order
/// (so icons don't reshuffle every time focus changes).
pub unsafe fn enumerate_sorted() -> Vec<RunningWindow> {
    let mut ctx = EnumCtx {
        list: Vec::new(),
        exe_by_pid: HashMap::new(),
    };
    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    ctx.list.sort_by_key(|w| w.hwnd);
    ctx.list
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    if is_alt_tab_window(hwnd) {
        let title = window_title(hwnd);
        if !title.is_empty() {
            let exe_path = exe_path_for_window_cached(hwnd, &mut ctx.exe_by_pid);
            ctx.list.push(RunningWindow {
                hwnd: hwnd.0 as isize,
                title,
                exe_path,
                app_id: crate::app_identity::window_id(hwnd),
            });
        }
    }
    BOOL(1)
}

/// Resolve a window's process image path, memoized by PID for this enumeration.
unsafe fn exe_path_for_window_cached(
    hwnd: HWND,
    cache: &mut HashMap<u32, Option<String>>,
) -> Option<String> {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return None;
    }
    cache
        .entry(pid)
        .or_insert_with(|| process_exe_path_by_pid(pid))
        .clone()
}

pub fn group_by_application(running: &[RunningWindow]) -> Vec<RunningGroup> {
    let mut groups: Vec<RunningGroup> = Vec::new();
    for window in running {
        let key = crate::app_identity::application_key(
            window.exe_path.as_deref(),
            window.app_id.as_deref(),
        )
        .unwrap_or_else(|| format!("hwnd:{}", window.hwnd));
        if let Some(group) = groups.iter_mut().find(|group| group.key == key) {
            group.windows.push(window.clone());
            continue;
        }

        let label = window
            .exe_path
            .as_deref()
            .map(app_label_from_path)
            .unwrap_or_else(|| {
                if key == crate::app_identity::CODEX_APP_KEY {
                    "ChatGPT".to_string()
                } else {
                    window.title.clone()
                }
            });
        groups.push(RunningGroup {
            key,
            label,
            icon_path: window.exe_path.clone(),
            windows: vec![window.clone()],
        });
    }

    for group in &mut groups {
        group.windows.sort_by_key(|window| window.hwnd);
    }
    groups.sort_by_key(|group| group.windows.first().map(|window| window.hwnd).unwrap_or(0));
    groups
}

fn app_label_from_path(path: &str) -> String {
    let stem = std::path::Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "App".to_string());
    match stem.to_ascii_lowercase().as_str() {
        "msedge" => "Edge".to_string(),
        "chrome" => "Chrome".to_string(),
        "code" => "VS Code".to_string(),
        "explorer" => "Explorer".to_string(),
        _ => title_case_identifier(&stem),
    }
}

fn title_case_identifier(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut new_word = true;
    for ch in value.chars() {
        if matches!(ch, '-' | '_' | '.') {
            out.push(' ');
            new_word = true;
        } else if new_word {
            out.extend(ch.to_uppercase());
            new_word = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Practical "does this belong on the taskbar?" filter: visible, top-level
/// (unowned unless APPWINDOW), not a tool window, not cloaked, has a title, and
/// not a known shell surface (desktop, tray, our own dock).
unsafe fn is_alt_tab_window(hwnd: HWND) -> bool {
    if !IsWindowVisible(hwnd).as_bool() {
        return false;
    }
    let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
    let is_app = (ex & WS_EX_APPWINDOW).0 != 0;
    let is_tool = (ex & WS_EX_TOOLWINDOW).0 != 0;
    // Owned windows (dialogs/popups) stay off the bar unless they force APPWINDOW.
    let has_owner = GetWindow(hwnd, GW_OWNER)
        .map(|owner| !owner.0.is_null())
        .unwrap_or(false);
    if !is_app && has_owner {
        return false;
    }
    if is_tool && !is_app {
        return false;
    }
    if GetWindowTextLengthW(hwnd) == 0 {
        return false;
    }
    if is_shell_class(hwnd) {
        return false;
    }
    // DwmGetWindowAttribute is the priciest check — do it last, only on survivors.
    !is_cloaked(hwnd)
}

pub unsafe fn is_running_window(raw: isize) -> bool {
    let hwnd = hwnd_from(raw);
    IsWindow(hwnd).as_bool() && is_alt_tab_window(hwnd)
}

unsafe fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let ok = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut c_void,
        std::mem::size_of::<u32>() as u32,
    );
    ok.is_ok() && cloaked != 0
}

unsafe fn is_shell_class(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut buf);
    if len == 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buf[..len as usize]);
    matches!(
        class.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "FeatherDockWindow"
            | "Windows.UI.Core.CoreWindow"
    )
}

unsafe fn window_title(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let written = GetWindowTextW(hwnd, &mut buf);
    String::from_utf16_lossy(&buf[..written as usize])
}

/// Non-blocking window-class icon. The returned HICON belongs to the target app;
/// do not free it or send a synchronous WM_GETICON while painting.
pub unsafe fn window_icon(hwnd: HWND) -> Option<HICON> {
    // Window-class metadata is local; never send a synchronous WM_GETICON to
    // another application from a decode or paint callback.
    let icon = GetClassLongPtrW(hwnd, GET_CLASS_LONG_INDEX(GCLP_HICON));
    if icon == 0 {
        None
    } else {
        Some(HICON(icon as *mut c_void))
    }
}

/// Full path to the executable backing a window's process, so we can extract a
/// crisp full-resolution app icon (sharper than the window's own small HICON).
pub unsafe fn process_exe_path(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return None;
    }
    process_exe_path_by_pid(pid)
}

unsafe fn process_exe_path_by_pid(pid: u32) -> Option<String> {
    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let path = query_full_process_path(process);
    let _ = CloseHandle(process);
    path
}

/// Read a process image path, growing the buffer until it fits. A fixed 512-unit buffer
/// would truncate (or fail) on long paths — Windows allows paths up to ~32767 UTF-16
/// units. We start at 512 (covers virtually every real path in one call) and double on
/// `ERROR_INSUFFICIENT_BUFFER`, giving up at the long-path ceiling.
unsafe fn query_full_process_path(process: HANDLE) -> Option<String> {
    let mut cap = 512usize;
    loop {
        let mut buf = vec![0u16; cap];
        let mut len = buf.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        if result.is_ok() {
            return (len != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]));
        }
        if GetLastError() != ERROR_INSUFFICIENT_BUFFER || cap >= 32_768 {
            return None;
        }
        cap *= 2;
    }
}

pub unsafe fn process_exe_path_for_window(raw: isize) -> Option<String> {
    process_exe_path(hwnd_from(raw))
}

/// True if a genuinely fullscreen app (covering the whole monitor, not just the
/// work area) is in front on the dock's monitor — the cue to retract the dock.
/// A merely *maximized* window covers only the work area, so it doesn't count.
pub unsafe fn is_fullscreen_present(dock_monitor: HMONITOR) -> bool {
    let foreground = GetForegroundWindow();
    if foreground.is_invalid() || is_shell_class(foreground) {
        return false;
    }
    let fg_monitor = MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST);
    if fg_monitor != dock_monitor {
        return false; // fullscreen on another screen shouldn't hide our dock
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(fg_monitor, &mut info).as_bool() {
        return false;
    }
    let mut rect = RECT::default();
    if GetWindowRect(foreground, &mut rect).is_err() {
        return false;
    }
    // Hiding the taskbar frees the work area, so a normal *maximized* window now spans
    // the whole monitor too — but it isn't fullscreen and must NOT retract an always-
    // resident dock. A maximized window keeps its title-bar caption; true fullscreen
    // apps (games, video) are borderless. Only borderless monitor-fillers count.
    let style = GetWindowLongPtrW(foreground, GWL_STYLE) as u32;
    let has_caption = (style & WS_CAPTION.0) == WS_CAPTION.0;
    fullscreen_should_retract_dock(&rect, &info.rcMonitor, has_caption)
}

/// A foreground window retracts an always-resident dock only when it is *true*
/// fullscreen: it fills the monitor AND is borderless (no title-bar caption). A normal
/// maximized window fills the monitor now that the work area is freed, but keeps its
/// caption, so it must not hide the dock.
fn fullscreen_should_retract_dock(rect: &RECT, monitor: &RECT, has_caption: bool) -> bool {
    // Steam Big Picture's SDL window can leave a single physical pixel at the bottom
    // (observed: 3840x2159 on a 3840x2160 monitor). Exact coverage misses it. Keep this
    // tolerance in physical pixels, independent of DPI, so ordinary work-area windows
    // still fail the fullscreen check. Captioned maximized windows remain excluded.
    const EDGE_TOLERANCE: i32 = 1;
    !has_caption
        && rect.right > rect.left
        && rect.bottom > rect.top
        && monitor.right > monitor.left
        && monitor.bottom > monitor.top
        && rect.left <= monitor.left.saturating_add(EDGE_TOLERANCE)
        && rect.top <= monitor.top.saturating_add(EDGE_TOLERANCE)
        && rect.right >= monitor.right.saturating_sub(EDGE_TOLERANCE)
        && rect.bottom >= monitor.bottom.saturating_sub(EDGE_TOLERANCE)
}

/// True if a normal *maximized* window — zoomed AND with a title-bar caption — is in
/// front on the dock's monitor. This is the cue to retract the dock to its reveal strip
/// (so it doesn't cover the window) while STILL letting a bottom-edge hover summon it.
/// Distinct from `is_fullscreen_present`: a borderless monitor-filler (game/video) is
/// fullscreen — caption-less — and gets fully hidden with no hover, not merely retracted.
pub unsafe fn is_maximized_present(dock_monitor: HMONITOR) -> bool {
    let foreground = GetForegroundWindow();
    if foreground.is_invalid() || is_shell_class(foreground) {
        return false;
    }
    let fg_monitor = MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST);
    if fg_monitor != dock_monitor {
        return false;
    }
    if !IsZoomed(foreground).as_bool() {
        return false; // not maximized
    }
    // A genuine maximized app window keeps its caption; a borderless zoomed monitor-filler
    // is fullscreen (handled above) and must NOT be downgraded to "maximized", or a hover
    // could summon the dock over a game.
    let style = GetWindowLongPtrW(foreground, GWL_STYLE) as u32;
    maximized_should_retract_dock((style & WS_CAPTION.0) == WS_CAPTION.0)
}

/// A maximized foreground window retracts the dock (to a hover-revealable strip) only
/// when it is a real app window — i.e. it has a caption. (Caption-less zoomed windows are
/// fullscreen, not maximized.)
fn maximized_should_retract_dock(has_caption: bool) -> bool {
    has_caption
}

pub unsafe fn close_window(raw: isize) {
    let _ = PostMessageW(hwnd_from(raw), WM_CLOSE, WPARAM(0), LPARAM(0));
}

pub unsafe fn minimize_window(raw: isize) {
    let _ = ShowWindow(hwnd_from(raw), SW_MINIMIZE);
}

pub unsafe fn toggle_maximize(raw: isize) {
    let hwnd = hwnd_from(raw);
    if IsZoomed(hwnd).as_bool() {
        let _ = ShowWindow(hwnd, SW_RESTORE);
    } else {
        let _ = ShowWindow(hwnd, SW_MAXIMIZE);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SingleWindowClickAction {
    Restore,
    Minimize,
    Focus,
}

pub fn single_window_click_action(is_iconic: bool, is_foreground: bool) -> SingleWindowClickAction {
    if is_iconic {
        SingleWindowClickAction::Restore
    } else if is_foreground {
        SingleWindowClickAction::Minimize
    } else {
        SingleWindowClickAction::Focus
    }
}

pub unsafe fn window_is_foreground_target(hwnd: HWND, fg: HWND) -> bool {
    if fg.is_invalid() || hwnd.is_invalid() {
        return false;
    }
    fg == hwnd
        || GetAncestor(fg, GA_ROOT) == hwnd
        || GetAncestor(fg, GA_ROOTOWNER) == hwnd
        || GetWindow(fg, GW_OWNER) == Ok(hwnd)
        || IsChild(hwnd, fg).as_bool()
}

/// Bring a window to the foreground (restoring it if minimized). Uses
/// AttachThreadInput to defeat the foreground-lock that would otherwise just
/// flash the taskbar button.
pub unsafe fn activate(raw: isize) -> bool {
    let hwnd = hwnd_from(raw);
    if !IsWindow(hwnd).as_bool() {
        return false;
    }
    force_foreground(hwnd, IsIconic(hwnd).as_bool())
}

/// Toggle a single running window from a Dock click: restore if minimized,
/// minimize if currently foreground, otherwise bring it forward.
pub unsafe fn toggle_single_window(raw: isize) -> bool {
    let hwnd = hwnd_from(raw);
    if !IsWindow(hwnd).as_bool() {
        return false;
    }
    let is_iconic = IsIconic(hwnd).as_bool();
    let is_fg = window_is_foreground_target(hwnd, GetForegroundWindow());
    match single_window_click_action(is_iconic, is_fg) {
        SingleWindowClickAction::Restore => force_foreground(hwnd, true),
        SingleWindowClickAction::Minimize => {
            minimize_foreground(hwnd);
            true
        }
        SingleWindowClickAction::Focus => force_foreground(hwnd, false),
    }
}

/// Dock-specific activation uses the native DWM minimize/restore path. Keeping foreign
/// window motion inside the system compositor avoids full-window captures and guarantees
/// this UI thread returns immediately to the Dock's high-refresh render loop.
pub unsafe fn activate_from_dock(raw: isize) -> bool {
    activate(raw)
}

pub unsafe fn minimize_window_reliable(raw: isize) -> bool {
    let hwnd = hwnd_from(raw);
    if !IsWindow(hwnd).as_bool() {
        return false;
    }
    minimize_foreground(hwnd);
    true
}

pub unsafe fn restore_behind_overlay(raw: isize, _overlay: HWND) -> bool {
    let hwnd = hwnd_from(raw);
    if !IsWindow(hwnd).as_bool() {
        return false;
    }
    let foreground = GetForegroundWindow();
    let our_thread = GetCurrentThreadId();
    let foreground_thread = GetWindowThreadProcessId(foreground, None);
    let target_thread = GetWindowThreadProcessId(hwnd, None);
    let attached_foreground = foreground != hwnd
        && foreground_thread != 0
        && foreground_thread != our_thread
        && AttachThreadInput(our_thread, foreground_thread, BOOL(1)).as_bool();
    let attached_target = target_thread != 0
        && target_thread != our_thread
        && AttachThreadInput(our_thread, target_thread, BOOL(1)).as_bool();

    let _ = ShowWindow(hwnd, SW_RESTORE);
    if IsIconic(hwnd).as_bool() {
        // WeGame's CEF top-level window can remain iconic after the usual
        // restore APIs; this is the same fallback path shell taskbar switches use.
        SwitchToThisWindow(hwnd, BOOL(1));
    }
    let _ = BringWindowToTop(hwnd);
    let _ = SetForegroundWindow(hwnd);

    if attached_target {
        let _ = AttachThreadInput(our_thread, target_thread, BOOL(0));
    }
    if attached_foreground {
        let _ = AttachThreadInput(our_thread, foreground_thread, BOOL(0));
    }
    IsWindow(hwnd).as_bool()
}

unsafe fn minimize_foreground(hwnd: HWND) {
    let _ = ShowWindow(hwnd, SW_MINIMIZE);
    if needs_syscommand_minimize_fallback(IsIconic(hwnd).as_bool()) {
        let _ = PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(SC_MINIMIZE_COMMAND), LPARAM(0));
    }
}

fn needs_syscommand_minimize_fallback(iconic_after_show_window: bool) -> bool {
    !iconic_after_show_window
}

unsafe fn force_foreground(hwnd: HWND, restore: bool) -> bool {
    let foreground = GetForegroundWindow();
    let our_thread = GetCurrentThreadId();
    let foreground_thread = GetWindowThreadProcessId(foreground, None);
    let target_thread = GetWindowThreadProcessId(hwnd, None);
    let attached_foreground = foreground != hwnd
        && foreground_thread != 0
        && foreground_thread != our_thread
        && AttachThreadInput(our_thread, foreground_thread, BOOL(1)).as_bool();
    let attached_target = target_thread != 0
        && target_thread != our_thread
        && AttachThreadInput(our_thread, target_thread, BOOL(1)).as_bool();
    if restore {
        let _ = ShowWindow(hwnd, SW_RESTORE);
    } else if !IsWindowVisible(hwnd).as_bool() {
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    let _ = BringWindowToTop(hwnd);
    let fg_ok = SetForegroundWindow(hwnd).as_bool();
    if !fg_ok && GetForegroundWindow() != hwnd {
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(hwnd);
    }
    if restore && IsIconic(hwnd).as_bool() {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
    }
    if restore && IsIconic(hwnd).as_bool() {
        // WeGame's CEF top-level window can remain iconic after the usual
        // restore APIs; this is the same fallback path shell taskbar switches use.
        SwitchToThisWindow(hwnd, BOOL(1));
    }
    if attached_target {
        let _ = AttachThreadInput(our_thread, target_thread, BOOL(0));
    }
    if attached_foreground {
        let _ = AttachThreadInput(our_thread, foreground_thread, BOOL(0));
    }
    // Foreground changes are asynchronous for windows owned by another process. The
    // request was accepted; WinEvent notifications will report the resulting state.
    IsWindow(hwnd).as_bool()
}

/// Open the Windows Start menu by synthesizing a tap of the Win key.
pub unsafe fn open_start_menu() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_LWIN,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let inputs = [key(Default::default()), key(KEYEVENTF_KEYUP)];
    SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
}

/// Install out-of-context WinEvent hooks. They run on our UI thread's message
/// loop, so they fire only while we pump messages and never spin a background
/// thread. SKIPOWNPROCESS keeps our own window's events from looping back.
pub unsafe fn install_hooks(dock: HWND) -> Vec<HWINEVENTHOOK> {
    DOCK_HWND.store(dock.0 as isize, Ordering::Relaxed);
    // Window lifecycle + foreground, top-level name changes that can affect launcher
    // matching, plus a foreground-ONLY location change. We still do not hook unfiltered
    // LOCATIONCHANGE (window drags fire continuously). LOCATIONCHANGE is admitted only for the current
    // foreground window — so a browser/game toggling fullscreen (F11) while already in
    // front, which fires no foreground event, is still caught — and the callback rejects
    // everything else, so a static idle screen produces no events and 0% CPU.
    const RANGES: [(u32, u32); 5] = [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
        (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
    ];
    RANGES
        .iter()
        .filter_map(|&(min, max)| {
            let hook = SetWinEventHook(
                min,
                max,
                HMODULE::default(),
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            (!hook.is_invalid()).then_some(hook)
        })
        .collect()
}

pub unsafe fn remove_hooks(hooks: Vec<HWINEVENTHOOK>) {
    for hook in hooks {
        let _ = UnhookWinEvent(hook);
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Only top-level window events; ignore child controls and caret/cursor noise.
    if id_object != OBJID_WINDOW || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    let target = DOCK_HWND.load(Ordering::Relaxed);
    if target == 0 {
        return;
    }
    // wParam classifies the event: 0 = the window set may have changed (re-scan),
    // 1 = foreground/geometry change (only re-check fullscreen; the set is unchanged).
    let kind = match event {
        EVENT_OBJECT_CREATE
        | EVENT_OBJECT_DESTROY
        | EVENT_OBJECT_SHOW
        | EVENT_OBJECT_HIDE
        | EVENT_OBJECT_CLOAKED
        | EVENT_OBJECT_UNCLOAKED => 0usize,
        EVENT_OBJECT_NAMECHANGE => {
            if !IsWindowVisible(hwnd).as_bool() || GetWindowTextLengthW(hwnd) == 0 {
                return;
            }
            0usize
        }
        EVENT_OBJECT_LOCATIONCHANGE => {
            // A top-level move/resize only matters for fullscreen detection, and only for
            // the window actually in front (a browser/game toggling F11 while already
            // foreground). Drop everything else so dragging a background window — or an
            // idle screen — never wakes the dock.
            if hwnd != GetForegroundWindow() {
                return;
            }
            1usize
        }
        _ => 1usize, // EVENT_SYSTEM_FOREGROUND -> just re-check fullscreen
    };
    let _ = PostMessageW(
        hwnd_from(target),
        WM_WINDOWS_CHANGED,
        WPARAM(kind),
        LPARAM(0),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(hwnd: isize, title: &str, exe_path: Option<&str>) -> RunningWindow {
        RunningWindow {
            hwnd,
            title: title.to_string(),
            exe_path: exe_path.map(str::to_string),
            app_id: None,
        }
    }

    #[test]
    fn dock_activation_never_polls_on_the_ui_thread() {
        let source = include_str!("windows_list.rs");
        let activation = source
            .split("unsafe fn force_foreground")
            .nth(1)
            .and_then(|tail| tail.split("/// Open the Windows Start menu").next())
            .expect("force_foreground body");

        assert!(!activation.contains("wait_until"));
        assert!(!activation.contains("thread::sleep"));
    }

    #[test]
    fn dock_activation_uses_native_dwm_motion_without_snapshot_worker() {
        let source = include_str!("windows_list.rs");
        let activation = source
            .split("pub unsafe fn activate_from_dock")
            .nth(1)
            .and_then(|tail| tail.split("unsafe fn minimize_foreground").next())
            .expect("activate_from_dock body");

        assert!(!activation.contains("window_transition::start"));
    }

    #[test]
    fn only_borderless_monitor_fillers_retract_the_dock() {
        let monitor = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        // Borderless app filling the screen (game / video) -> fullscreen, retract.
        assert!(fullscreen_should_retract_dock(&monitor, &monitor, false));
        // Maximized normal window: fills the monitor (freed work area) but has a
        // caption -> NOT fullscreen, keep the always-resident dock.
        assert!(!fullscreen_should_retract_dock(&monitor, &monitor, true));
        let windowed = RECT {
            right: 1920,
            bottom: 1080,
            ..monitor
        };
        assert!(!fullscreen_should_retract_dock(&windowed, &monitor, false));
        assert!(!fullscreen_should_retract_dock(&windowed, &monitor, true));
    }

    #[test]
    fn steam_big_picture_one_pixel_bottom_gap_retracts_the_dock() {
        // Actual SDL_app geometry from Steam Big Picture at 150% desktop scaling.
        let monitor = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let steam = RECT {
            bottom: 2159,
            ..monitor
        };
        assert!(fullscreen_should_retract_dock(&steam, &monitor, false));
        assert!(!fullscreen_should_retract_dock(&steam, &monitor, true));
    }

    #[test]
    fn fullscreen_tolerates_one_physical_pixel_on_each_monitor_edge() {
        for monitor in [
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            RECT {
                left: -3840,
                top: -2160,
                right: 0,
                bottom: 0,
            },
            RECT {
                left: 1920,
                top: 100,
                right: 4480,
                bottom: 1540,
            },
        ] {
            let inset = RECT {
                left: monitor.left + 1,
                top: monitor.top + 1,
                right: monitor.right - 1,
                bottom: monitor.bottom - 1,
            };
            assert!(fullscreen_should_retract_dock(&inset, &monitor, false));
            let oversized = RECT {
                left: monitor.left - 8,
                top: monitor.top - 8,
                right: monitor.right + 8,
                bottom: monitor.bottom + 8,
            };
            assert!(fullscreen_should_retract_dock(&oversized, &monitor, false));
            assert!(!fullscreen_should_retract_dock(&oversized, &monitor, true));
            // Do not turn a taskbar gap or a nearly maximized window into fullscreen.
            for gap in [2, 48, 72] {
                for window in [
                    RECT {
                        left: monitor.left + gap,
                        ..monitor
                    },
                    RECT {
                        top: monitor.top + gap,
                        ..monitor
                    },
                    RECT {
                        right: monitor.right - gap,
                        ..monitor
                    },
                    RECT {
                        bottom: monitor.bottom - gap,
                        ..monitor
                    },
                ] {
                    assert!(!fullscreen_should_retract_dock(&window, &monitor, false));
                }
            }
        }
    }

    #[test]
    fn fullscreen_rejects_invalid_bounds() {
        let monitor = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert!(!fullscreen_should_retract_dock(
            &RECT::default(),
            &monitor,
            false
        ));
        assert!(!fullscreen_should_retract_dock(
            &monitor,
            &RECT::default(),
            false
        ));
    }

    #[test]
    fn only_captioned_zoomed_windows_count_as_maximized() {
        // A real maximized app window has a caption -> retract to the hover strip.
        assert!(maximized_should_retract_dock(true));
        // A borderless zoomed monitor-filler is fullscreen, NOT "maximized" — it must
        // stay on the fullscreen path (fully hidden, no hover) so it never gets a strip.
        assert!(!maximized_should_retract_dock(false));
    }

    #[test]
    fn running_windows_with_same_exe_are_grouped_for_one_dock_icon() {
        let groups = group_by_application(&[
            running(30, "Inbox - Edge", Some(r"C:\Apps\Edge\msedge.exe")),
            running(10, "Docs - Edge", Some(r"c:\apps\edge\msedge.exe")),
            running(20, "Notes", Some(r"C:\Apps\Notes\notes.exe")),
        ]);

        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].label, "Edge");
        assert_eq!(groups[0].key, r"c:\apps\edge\msedge.exe");
        assert_eq!(
            groups[0]
                .windows
                .iter()
                .map(|window| (window.hwnd, window.title.as_str()))
                .collect::<Vec<_>>(),
            vec![(10, "Docs - Edge"), (30, "Inbox - Edge")]
        );
        assert_eq!(groups[1].label, "Notes");
        assert_eq!(groups[1].windows.len(), 1);
    }

    #[test]
    fn windows_without_process_path_do_not_collapse_together() {
        let groups =
            group_by_application(&[running(1, "Untitled", None), running(2, "Untitled", None)]);

        assert_eq!(groups.len(), 2);
        assert_ne!(groups[0].key, groups[1].key);
    }

    #[test]
    fn foreground_minimize_falls_back_when_showwindow_does_not_iconify() {
        assert!(needs_syscommand_minimize_fallback(false));
        assert!(!needs_syscommand_minimize_fallback(true));
    }

    #[test]
    fn single_window_click_toggles_minimize_and_restore() {
        assert_eq!(
            single_window_click_action(true, false),
            SingleWindowClickAction::Restore
        );
        assert_eq!(
            single_window_click_action(true, true),
            SingleWindowClickAction::Restore
        );
        assert_eq!(
            single_window_click_action(false, true),
            SingleWindowClickAction::Minimize
        );
        assert_eq!(
            single_window_click_action(false, false),
            SingleWindowClickAction::Focus
        );
    }
}
