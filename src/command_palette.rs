//! Glass Spotlight command palette: GPU-composited `HostBackdrop` launcher,
//! window switcher, Agent attention queue, and pure-memory calculator.
//! Keeps a native Win32 child `EDIT` for rock-solid Chinese IME input while
//! Direct2D renders the glass card, icons, category pills, selection, and caret.

use core::ffi::c_void;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::Receiver;

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext, ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_HIT_TEST_METRICS,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VK_DOWN, VK_ESCAPE, VK_NEXT, VK_PRIOR, VK_RETURN, VK_UP,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::agent_state::{self, AgentSession, AgentState, SessionSource};
use crate::glass::Glass;
use crate::panel_chrome::{color_alpha, draw_glass_shell, draw_hairline};
use crate::theme::{AgentTheme, PanelPalette, SurfaceTheme};

const MAX_RESULTS: usize = 24;
const MAX_VISIBLE_ROWS: usize = 8;
const MAX_ICON_BATCH: usize = 8;
const PALETTE_SUBCLASS_ID: usize = 1;

const SPOTLIGHT_W: f32 = 620.0;
const HEADER_H: f32 = 58.0;
const ROW_H: f32 = 52.0;
const ROW_GAP: f32 = 3.0;
const ROWS_PAD_Y: f32 = 8.0;
const FOOTER_H: f32 = 30.0;
const PAD_X: f32 = 16.0;
const ICON_BOX: f32 = 32.0;
const WORK_MARGIN: i32 = 10;

const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const ID_EDIT: usize = 4301;

pub(crate) const WM_ENTRIES_READY: u32 = WM_APP + 0x40;
pub const WM_AGENT_PALETTE_ACTION: u32 = WM_APP + 0x54;
pub(crate) const WM_PALETTE_ICONS_READY: u32 = WM_APP + 0x60;
pub(crate) const WM_PALETTE_SYNC_CARET: u32 = WM_APP + 0x61;

static PALETTE_HWND: AtomicIsize = AtomicIsize::new(0);
static RENDER_ERROR_POSTED: AtomicBool = AtomicBool::new(false);
static PENDING_AGENT_ACTION: std::sync::Mutex<Option<AgentPaletteRequest>> =
    std::sync::Mutex::new(None);

pub fn owns_window(hwnd: HWND) -> bool {
    PALETTE_HWND.load(Ordering::Relaxed) == hwnd.0 as isize && unsafe { IsWindow(hwnd).as_bool() }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentPaletteRequest {
    Session {
        agent_id: String,
        session_id: String,
    },
    NextAttention,
}

pub fn take_agent_action() -> Option<AgentPaletteRequest> {
    PENDING_AGENT_ACTION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandAction {
    OpenPath(String),
    ActivateWindow(isize),
    ActivateAgentSession {
        agent_id: String,
        session_id: String,
    },
    ActivateNextAgentAttention,
    CopyCalculatorResult(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct AgentEntryMeta {
    state: AgentState,
    updated_at: u64,
    next_attention: bool,
    agent_name: String,
    project: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandEntry {
    pub label: String,
    pub detail: String,
    action: CommandAction,
    action_id: String,
    history_key: String,
    aliases: Vec<String>,
    used: u64,
    agent: Option<AgentEntryMeta>,
    icon_source: Option<String>,
    icon_key: Option<String>,
    category: String,
}

fn path_category(path: &str) -> &'static str {
    match crate::content::classify_path(Path::new(path)) {
        crate::content::ContentKind::Application => "应用",
        crate::content::ContentKind::Shortcut => "快捷方式",
        crate::content::ContentKind::Folder => "文件夹",
        crate::content::ContentKind::Image => "图片",
        crate::content::ContentKind::File => "文件",
    }
}

impl CommandEntry {
    pub fn open_path(label: impl Into<String>, path: impl Into<String>) -> CommandEntry {
        let path = path.into();
        let category = path_category(&path).to_string();
        let icon_key = crate::config::path_key(Path::new(&path));
        CommandEntry {
            label: label.into(),
            detail: path.clone(),
            action_id: crate::app_identity::command_action_id(&path),
            history_key: crate::app_identity::cached_launch_key(&path),
            aliases: Vec::new(),
            used: 0,
            agent: None,
            icon_source: Some(path.clone()),
            icon_key: Some(icon_key),
            category,
            action: CommandAction::OpenPath(path),
        }
    }

    fn activate_window_with_exe(
        label: impl Into<String>,
        hwnd: isize,
        exe_path: Option<String>,
    ) -> CommandEntry {
        let icon_key = exe_path
            .as_deref()
            .map(|p| crate::config::path_key(Path::new(p)));
        CommandEntry {
            label: label.into(),
            detail: exe_path
                .as_deref()
                .and_then(|p| Path::new(p).file_stem())
                .map(|s| format!("{} · 运行窗口", s.to_string_lossy()))
                .unwrap_or_else(|| "运行中的窗口".to_string()),
            action: CommandAction::ActivateWindow(hwnd),
            action_id: format!("window:{hwnd}"),
            history_key: String::new(),
            aliases: Vec::new(),
            used: 0,
            agent: None,
            icon_source: exe_path,
            icon_key,
            category: "运行窗口".to_string(),
        }
    }

    #[cfg(test)]
    fn activate_window(label: impl Into<String>, hwnd: isize) -> CommandEntry {
        Self::activate_window_with_exe(label, hwnd, None)
    }

    fn agent_session(session: &AgentSession) -> CommandEntry {
        let state = session.state;
        let mut aliases = agent_session_aliases(session);
        aliases.push(format!("agent {}", session.agent));
        let agent_name = agent_state::display_name(&session.agent);
        CommandEntry {
            label: session.title.clone(),
            detail: format!(
                "{} · {} · {}",
                agent_name,
                state.label_en(),
                session.cwd.as_deref().unwrap_or("")
            ),
            action: CommandAction::ActivateAgentSession {
                agent_id: session.agent.clone(),
                session_id: session.session_id.clone(),
            },
            action_id: format!("agent-session:{}:{}", session.agent, session.session_id),
            history_key: String::new(),
            aliases,
            used: 0,
            category: format!("{agent_name} · {}", state.label_en()),
            agent: Some(AgentEntryMeta {
                state,
                updated_at: session.updated_at,
                next_attention: false,
                agent_name,
                project: session.cwd.as_deref().and_then(project_name),
            }),
            icon_source: None,
            icon_key: None,
        }
    }

    fn next_agent_attention(target: &AgentSession, count: usize) -> CommandEntry {
        let mut entry = CommandEntry::agent_session(target);
        entry.label = format!("处理下一个待办 · {}", target.title);
        entry.detail = format!("{count} 项待处理 · 跳转到最高优先级会话");
        entry.action = CommandAction::ActivateNextAgentAttention;
        entry.action_id = "agent-attention-next".to_string();
        entry.category = "Agent · 待办".to_string();
        entry.aliases.extend(
            ["待处理", "待我处理", "下一个待办", "next", "attention"]
                .into_iter()
                .map(str::to_string),
        );
        if let Some(meta) = entry.agent.as_mut() {
            meta.next_attention = true;
        }
        entry
    }

    fn calculator(expr: &str, result: &str) -> CommandEntry {
        CommandEntry {
            label: format!("= {result}"),
            detail: format!("{expr} · 回车复制计算结果"),
            action: CommandAction::CopyCalculatorResult(result.to_string()),
            action_id: format!("calc:{result}"),
            history_key: String::new(),
            aliases: Vec::new(),
            used: 0,
            agent: None,
            icon_source: None,
            icon_key: None,
            category: "计算结果".to_string(),
        }
    }
}

fn project_name(cwd: &str) -> Option<String> {
    agent_state::project_name(cwd)
}

fn agent_session_aliases(session: &AgentSession) -> Vec<String> {
    let mut aliases = vec![
        session.agent.clone(),
        agent_state::display_name(&session.agent),
        session.state.label_en().to_string(),
        session.state.label_zh().to_string(),
    ];
    if agent_state::attention_rank(session.state).is_some() {
        aliases.extend(["待处理", "待我处理", "attention"].map(str::to_string));
    }
    if session.state == AgentState::Running {
        aliases.push("正在运行".to_string());
    }
    if let Some(cwd) = session.cwd.as_deref() {
        aliases.push(cwd.to_string());
        if let Some(project) = std::path::Path::new(cwd)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        {
            aliases.push(project);
        }
    }
    aliases
}

/// Build a bounded, presentation-only snapshot. Actions carry only stable
/// session identity; main re-resolves the live target before activation.
fn agent_command_entries(sessions: &[AgentSession]) -> Vec<CommandEntry> {
    let mut sessions: Vec<&AgentSession> = sessions
        .iter()
        .filter(|session| session.source != SessionSource::Window)
        .collect();
    sessions.sort_by(|a, b| agent_state::compare_attention_sessions(a, b));
    let attention_count = sessions
        .iter()
        .filter(|session| agent_state::is_attention_state(session.state))
        .count();
    let mut entries = Vec::with_capacity(sessions.len() + usize::from(attention_count > 0));
    if let Some(target) = sessions.first().filter(|_| attention_count > 0) {
        entries.push(CommandEntry::next_agent_attention(target, attention_count));
    }
    entries.extend(sessions.into_iter().map(CommandEntry::agent_session));
    entries
}

fn empty_query_rank(entry: &CommandEntry) -> u8 {
    entry.agent.as_ref().map_or(10, |meta| {
        if meta.next_attention {
            0
        } else {
            agent_state::attention_rank(meta.state).map_or(10, |rank| rank.saturating_add(1))
        }
    })
}

pub fn matches_query(entry: &CommandEntry, query: &str) -> bool {
    crate::search::matches_names(
        std::iter::once(entry.label.as_str()).chain(entry.aliases.iter().map(String::as_str)),
        &entry.detail,
        query,
    )
}

fn score(entry: &CommandEntry, query: &str) -> i32 {
    crate::search::score_names(
        std::iter::once(entry.label.as_str()).chain(entry.aliases.iter().map(String::as_str)),
        query,
    )
}

pub fn filter_entries(entries: &[CommandEntry], query: &str, limit: usize) -> Vec<CommandEntry> {
    let empty_query = query.trim().is_empty();
    let mut matches: Vec<CommandEntry> = entries
        .iter()
        .filter(|entry| {
            matches_query(entry, query)
                && (!empty_query
                    || entry
                        .agent
                        .as_ref()
                        .is_none_or(|meta| agent_state::attention_rank(meta.state).is_some()))
        })
        .cloned()
        .collect();
    matches.sort_by(|a, b| {
        let priority = if empty_query {
            empty_query_rank(a).cmp(&empty_query_rank(b)).then_with(|| {
                let a_time = a.agent.as_ref().map_or(0, |meta| meta.updated_at);
                let b_time = b.agent.as_ref().map_or(0, |meta| meta.updated_at);
                b_time.cmp(&a_time)
            })
        } else {
            std::cmp::Ordering::Equal
        };
        priority
            .then_with(|| score(a, query).cmp(&score(b, query)))
            .then_with(|| b.used.cmp(&a.used))
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    if limit > 0 {
        if let Some(result) = crate::calc::evaluate(query) {
            matches.insert(0, CommandEntry::calculator(query.trim(), &result));
        }
    }
    matches.truncate(limit);
    matches
}

#[derive(Clone, Debug)]
struct SpotlightLayout {
    width: f32,
    height: f32,
    radius: f32,
    search_icon: D2D_RECT_F,
    query_box: D2D_RECT_F,
    count_box: D2D_RECT_F,
    divider_y: f32,
    rows: Vec<D2D_RECT_F>,
    empty_box: D2D_RECT_F,
    footer: D2D_RECT_F,
}

fn spotlight_scale(native_dpi: f32, work_w: i32, work_h: i32) -> f32 {
    let max_h =
        HEADER_H + ROWS_PAD_Y * 2.0 + MAX_VISIBLE_ROWS as f32 * (ROW_H + ROW_GAP) + FOOTER_H;
    native_dpi
        .max(0.5)
        .min((work_w - WORK_MARGIN * 2).max(200) as f32 / SPOTLIGHT_W)
        .min((work_h - WORK_MARGIN * 2).max(160) as f32 / max_h)
}

fn spotlight_layout(visible_rows: usize, dpi: f32, radius: f32) -> SpotlightLayout {
    let s = |v: f32| (v * dpi).round();
    let width = s(SPOTLIGHT_W);
    let header_h = s(HEADER_H);
    let pad_x = s(PAD_X);
    let clamped = visible_rows.min(MAX_VISIBLE_ROWS);
    let rows_count = clamped.max(1);
    let row_h = s(ROW_H);
    let row_gap = s(ROW_GAP);
    let rows_pad_y = s(ROWS_PAD_Y);
    let footer_h = s(FOOTER_H);

    let search_icon = rect(pad_x, s(8.0), pad_x + s(28.0), header_h - s(8.0));
    let count_box = rect(
        width - pad_x - s(76.0),
        s(8.0),
        width - pad_x,
        header_h - s(8.0),
    );
    let query_box = rect(
        search_icon.right + s(6.0),
        s(10.0),
        count_box.left - s(8.0),
        header_h - s(10.0),
    );
    let divider_y = header_h;

    let mut rows = Vec::with_capacity(clamped);
    let mut y = divider_y + rows_pad_y;
    for _ in 0..clamped {
        rows.push(rect(pad_x * 0.65, y, width - pad_x * 0.65, y + row_h));
        y += row_h + row_gap;
    }

    let content_h = rows_count as f32 * row_h + rows_count.saturating_sub(1) as f32 * row_gap;
    let empty_box = rect(
        pad_x,
        divider_y + rows_pad_y,
        width - pad_x,
        divider_y + rows_pad_y + content_h,
    );
    let footer_top = divider_y + rows_pad_y * 2.0 + content_h;
    let footer = rect(pad_x, footer_top, width - pad_x, footer_top + footer_h);
    let height = footer.bottom;

    SpotlightLayout {
        width,
        height,
        radius: (radius * dpi).min(24.0 * dpi),
        search_icon,
        query_box,
        count_box,
        divider_y,
        rows,
        empty_box,
        footer,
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

fn in_rect(rc: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
}

fn wide_nul(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().collect()
}

struct Palette {
    owner: HWND,
    edit: HWND,
    glass: Glass,
    brush: ID2D1SolidColorBrush,
    dwrite: IDWriteFactory,
    icons_fmt: IDWriteTextFormat,
    query_fmt: IDWriteTextFormat,
    title_fmt: IDWriteTextFormat,
    detail_fmt: IDWriteTextFormat,
    tag_fmt: IDWriteTextFormat,
    hint_fmt: IDWriteTextFormat,
    glyph_fmt: IDWriteTextFormat,
    material: SurfaceTheme,
    palette: PanelPalette,
    agent_palette: AgentTheme,
    dpi: f32,
    anchor_x: i32,
    anchor_y: i32,
    work_area: RECT,
    layout: SpotlightLayout,
    entries: Vec<CommandEntry>,
    agent_entries: Vec<CommandEntry>,
    filtered: Vec<CommandEntry>,
    selected: usize,
    scroll: usize,
    hovered: Option<usize>,
    pending: Option<Receiver<Vec<CommandEntry>>>,
    icons: HashMap<String, ID2D1Bitmap1>,
    icon_requested: HashSet<String>,
    icon_rx: Option<Receiver<Vec<(String, PathBuf)>>>,
}

unsafe fn window_launch_history_key(
    entries: &[CommandEntry],
    app_id: Option<&str>,
    exe_path: Option<&str>,
    running: &[crate::windows_list::RunningWindow],
) -> Option<String> {
    if let (Some(app_id), Some(exe_path)) = (app_id, exe_path) {
        let exe_path = crate::app_identity::normalize(exe_path);
        let ids: std::collections::BTreeSet<&str> = running
            .iter()
            .filter(|window| {
                window
                    .exe_path
                    .as_deref()
                    .map(crate::app_identity::normalize)
                    .as_deref()
                    == Some(exe_path.as_str())
            })
            .filter_map(|window| window.app_id.as_deref())
            .collect();
        if ids.len() != 1 || ids.iter().next().copied() != Some(app_id) {
            return None;
        }
    }
    let exe_path = exe_path.map(crate::app_identity::normalize);
    let mut keys = std::collections::BTreeSet::new();
    for entry in entries.iter().filter(|entry| {
        matches!(entry.action, CommandAction::OpenPath(_))
            && (app_id.is_some_and(|id| id == entry.history_key)
                || exe_path
                    .as_ref()
                    .is_some_and(|path| path == &entry.history_key))
    }) {
        keys.insert(entry.history_key.clone());
    }
    if keys.len() == 1 {
        keys.into_iter().next()
    } else {
        None
    }
}

fn unify_history_keys(
    entries: &mut [CommandEntry],
    running: &[crate::windows_list::RunningWindow],
) {
    let mappings: Vec<(isize, String)> = running
        .iter()
        .filter_map(|window| {
            unsafe {
                window_launch_history_key(
                    entries,
                    window.app_id.as_deref(),
                    window.exe_path.as_deref(),
                    running,
                )
            }
            .map(|key| (window.hwnd, key))
        })
        .collect();
    for entry in entries.iter_mut() {
        let hwnd = match &entry.action {
            CommandAction::ActivateWindow(hwnd) => *hwnd,
            _ => continue,
        };
        if let Some((_, key)) = mappings.iter().find(|(candidate, _)| candidate == &hwnd) {
            entry.history_key = key.clone();
        }
    }
}

fn unified_history(
    history: &[(String, u64)],
    entries: &[CommandEntry],
    running: &[crate::windows_list::RunningWindow],
) -> Vec<(String, u64)> {
    let launch_keys: std::collections::BTreeSet<String> = entries
        .iter()
        .filter(|entry| matches!(entry.action, CommandAction::OpenPath(_)))
        .map(|entry| entry.history_key.clone())
        .collect();
    let mut unified: Vec<(String, u64)> = Vec::new();
    for (key, time) in history {
        let key = if launch_keys.contains(key) {
            key.clone()
        } else {
            running
                .iter()
                .find_map(|window| {
                    if window.app_id.as_deref() != Some(key.as_str())
                        && window
                            .exe_path
                            .as_deref()
                            .map(crate::app_identity::normalize)
                            .as_deref()
                            != Some(key.as_str())
                    {
                        return None;
                    }
                    unsafe {
                        window_launch_history_key(
                            entries,
                            window.app_id.as_deref(),
                            window.exe_path.as_deref(),
                            running,
                        )
                    }
                })
                .unwrap_or_else(|| key.clone())
        };
        if let Some(existing) = unified.iter_mut().find(|(old, _)| old == &key) {
            existing.1 = existing.1.max(*time);
        } else {
            unified.push((key, *time));
        }
    }
    unified.sort_by_key(|(_, time)| std::cmp::Reverse(*time));
    unified.truncate(128);
    unified
}

fn collect_entries() -> Vec<CommandEntry> {
    let mut entries = Vec::new();
    if let Ok(Some(cfg)) = crate::config::load() {
        for spec in cfg.items {
            if let Some(path) = crate::apps::resolve_launch_path(&spec) {
                let label = spec.label.unwrap_or_else(|| {
                    std::path::Path::new(&path)
                        .file_stem()
                        .or_else(|| std::path::Path::new(&path).file_name())
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Item".to_string())
                });
                let mut entry = CommandEntry::open_path(label, path.clone());
                entry.history_key = unsafe { crate::app_identity::resolve_launch_key(&path) };
                entries.push(entry);
            }
        }
    }
    let running = unsafe { crate::windows_list::enumerate_sorted() };
    for window in &running {
        let mut entry = CommandEntry::activate_window_with_exe(
            window.title.clone(),
            window.hwnd,
            window.exe_path.clone(),
        );
        entry.history_key = window
            .app_id
            .clone()
            .or_else(|| {
                window
                    .exe_path
                    .as_deref()
                    .map(crate::app_identity::normalize)
            })
            .unwrap_or_default();
        entries.push(entry);
    }
    for entry in crate::desktop_scan::snapshot() {
        if let Some(path) = entry.path {
            let mut entry = CommandEntry::open_path(entry.label, path.clone());
            entry.history_key = unsafe { crate::app_identity::resolve_launch_key(&path) };
            entries.push(entry);
        }
    }
    unify_history_keys(&mut entries, &running);
    let history = unified_history(&load_history(), &entries, &running);
    merge_entries(entries, &history)
}

fn add_alias(entry: &mut CommandEntry, alias: String) {
    if !entry.label.eq_ignore_ascii_case(&alias)
        && !entry
            .aliases
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&alias))
    {
        entry.aliases.push(alias);
    }
}

fn merge_entries(entries: Vec<CommandEntry>, history: &[(String, u64)]) -> Vec<CommandEntry> {
    let mut merged: Vec<CommandEntry> = Vec::new();
    for mut entry in entries {
        entry.used = if entry.history_key.is_empty() {
            0
        } else {
            history
                .iter()
                .find(|(key, _)| key == &entry.history_key)
                .map_or(0, |(_, time)| *time)
        };
        if matches!(entry.action, CommandAction::OpenPath(_)) {
            if let Some(existing) = merged.iter_mut().find(|existing| {
                existing.action_id == entry.action_id
                    && matches!(existing.action, CommandAction::OpenPath(_))
            }) {
                add_alias(existing, entry.label.clone());
                for alias in entry.aliases {
                    add_alias(existing, alias);
                }
                existing.used = existing.used.max(entry.used);
                continue;
            }
        }
        merged.push(entry);
    }
    merged
}

fn history_path() -> PathBuf {
    crate::config::config_path().with_file_name("search-history.tsv")
}

fn load_history() -> Vec<(String, u64)> {
    std::fs::read_to_string(history_path())
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (time, key) = line.split_once('\t')?;
            Some((key.to_string(), time.parse().ok()?))
        })
        .take(128)
        .collect()
}

static HISTORY_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn remember(key: String) {
    if key.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let _guard = HISTORY_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let mut history = load_history();
        history.retain(|(old, _)| old != &key);
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        history.insert(0, (key, time));
        history.truncate(128);
        let data: String = history
            .iter()
            .map(|(key, time)| format!("{time}\t{}\n", key.replace(['\n', '\r', '\t'], " ")))
            .collect();
        if let Err(error) = crate::atomic::write(&history_path(), data.as_bytes()) {
            crate::error_log::write("保存搜索历史失败", &error);
        }
    });
}

unsafe fn read_text(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = GetWindowTextW(hwnd, &mut buf);
    String::from_utf16_lossy(&buf[..n as usize])
}

unsafe fn read_edit_selection(edit: HWND) -> (u32, u32) {
    let mut start = 0u32;
    let mut end = 0u32;
    SendMessageW(
        edit,
        EM_GETSEL,
        WPARAM(&mut start as *mut u32 as usize),
        LPARAM(&mut end as *mut u32 as isize),
    );
    (start, end)
}

fn refreshed_selection(
    previous: &[CommandEntry],
    selected: isize,
    current: &[CommandEntry],
    preserve: bool,
) -> Option<usize> {
    if current.is_empty() {
        return None;
    }
    if preserve && selected >= 0 {
        if let Some(selected) = previous.get(selected as usize) {
            if let Some(index) = current
                .iter()
                .position(|entry| entry.action_id == selected.action_id)
            {
                return Some(index);
            }
        }
    }
    Some(0)
}

unsafe fn refresh_list(hwnd: HWND, state: &mut Palette, preserve_selection: bool) {
    let query = read_text(state.edit);
    let filtered = filter_entries(&state.entries, &query, MAX_RESULTS);
    let prev_sel = if state.filtered.is_empty() {
        -1
    } else {
        state.selected as isize
    };
    let next_sel = refreshed_selection(&state.filtered, prev_sel, &filtered, preserve_selection);
    state.filtered = filtered;
    state.selected = next_sel.unwrap_or(0);
    state.scroll = 0;
    clamp_scroll(state);
    state.hovered = None;
    resize_to_content(hwnd, state);
    request_visible_icons(hwnd, state);
    render(hwnd, state);
}

fn clamp_scroll(state: &mut Palette) {
    let visible = state.filtered.len().min(MAX_VISIBLE_ROWS);
    if visible == 0 {
        state.scroll = 0;
        return;
    }
    let max_scroll = state.filtered.len().saturating_sub(visible);
    state.scroll = state.scroll.min(max_scroll);
    if state.selected < state.scroll {
        state.scroll = state.selected;
    } else if state.selected >= state.scroll + visible {
        state.scroll = state.selected + 1 - visible;
    }
}

unsafe fn resize_to_content(hwnd: HWND, state: &mut Palette) {
    let visible = state.filtered.len().min(MAX_VISIBLE_ROWS);
    let next = spotlight_layout(visible, state.dpi, state.palette.radius);
    let w_i = next.width.round() as i32;
    let h_i = next.height.round() as i32;
    let prev_w = state.layout.width.round() as i32;
    let prev_h = state.layout.height.round() as i32;
    state.layout = next;
    if w_i == prev_w && h_i == prev_h {
        return;
    }
    let margin = (WORK_MARGIN as f32 * state.dpi).round() as i32;
    let x = crate::geometry::fit_axis(
        state.anchor_x - w_i / 2,
        w_i,
        state.work_area.left,
        state.work_area.right,
        margin,
    );
    let y = crate::geometry::fit_axis(
        state.anchor_y,
        h_i,
        state.work_area.top,
        state.work_area.bottom,
        margin,
    );
    let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w_i, h_i, SWP_NOACTIVATE);
    if let Err(error) = state.glass.resize(w_i as u32, h_i as u32) {
        crate::glass::report_present_error(
            state.owner,
            hwnd,
            "命令面板 GPU 调整尺寸失败",
            error,
            &RENDER_ERROR_POSTED,
        );
        return;
    }
    let _ =
        state
            .glass
            .update_backdrop((0.0, 0.0, w_i as f32, h_i as f32), state.layout.radius, 1.0);
}

unsafe fn request_visible_icons(hwnd: HWND, state: &mut Palette) {
    let dc = state.glass.dc();
    let visible = state.filtered.len().min(MAX_VISIBLE_ROWS);
    let mut missing = Vec::new();
    for entry in state.filtered.iter().skip(state.scroll).take(visible) {
        let (Some(key), Some(source)) = (&entry.icon_key, &entry.icon_source) else {
            continue;
        };
        if state.icons.contains_key(key) {
            continue;
        }
        if let Some(bmp_path) = crate::drawer_icons::cached_bmp_path(key) {
            if let Some(bmp) = crate::drawer_icons::load_icon_bitmap(dc, &bmp_path) {
                state.icons.insert(key.clone(), bmp);
                continue;
            }
        }
        if state.icon_rx.is_none()
            && !state.icon_requested.contains(key)
            && missing.len() < MAX_ICON_BATCH
        {
            state.icon_requested.insert(key.clone());
            missing.push((key.clone(), source.clone()));
        }
    }
    if missing.is_empty() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    state.icon_rx = Some(rx);
    let hwnd_raw = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("spotlight-icons".into())
        .spawn(move || {
            let results = crate::drawer_icons::extract(&missing);
            if tx.send(results).is_ok() {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut c_void),
                    WM_PALETTE_ICONS_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        })
        .ok();
}

unsafe fn sync_ime_anchor(state: &Palette, caret_x: f32) {
    if !IsWindow(state.edit).as_bool() {
        return;
    }
    let qb = state.layout.query_box;
    let x = (caret_x.round() as i32).clamp(qb.left as i32, (qb.right as i32 - 2).max(0));
    let y = qb.top.round() as i32;
    let h = ((qb.bottom - qb.top).round() as i32).max(2);
    let _ = SetWindowPos(state.edit, None, x, y, 2, h, SWP_NOZORDER | SWP_NOACTIVATE);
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

unsafe fn stroke_round(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    rc: D2D_RECT_F,
    radius: f32,
    stroke: f32,
    color: D2D1_COLOR_F,
) {
    brush.SetColor(&color);
    dc.DrawRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: rc,
            radiusX: radius,
            radiusY: radius,
        },
        brush,
        stroke,
        None,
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
    if rc.right <= rc.left || rc.bottom <= rc.top {
        return;
    }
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
    let scale = (cw / size.width).min(ch / size.height);
    let w = size.width * scale;
    let h = size.height * scale;
    let left = container.left + (cw - w) / 2.0;
    let top = container.top + (ch - h) / 2.0;
    rect(left, top, left + w, top + h)
}

fn agent_state_color(palette: &AgentTheme, state: AgentState) -> (f32, f32, f32) {
    match state {
        AgentState::Waiting => palette.waiting_rgb,
        AgentState::Error => palette.error_rgb,
        AgentState::Running => palette.running_rgb,
        AgentState::Done => palette.done_rgb,
        AgentState::Idle => palette.capsule_rgb,
    }
}

unsafe fn render(hwnd: HWND, state: &mut Palette) {
    let dc = state.glass.dc();
    let dpi = state.dpi;
    let s = |v: f32| v * dpi;
    let pal = state.palette;
    let has_backdrop = pal.uses_backdrop && state.glass.has_backdrop();

    dc.BeginDraw();
    dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

    draw_glass_shell(
        dc,
        &state.brush,
        state.layout.width,
        state.layout.height,
        dpi,
        &pal,
        has_backdrop,
    );

    let ink = color_alpha(pal.text_rgb, 1.0);
    let muted = color_alpha(pal.muted_rgb, 0.94);
    let accent = color_alpha(pal.accent_rgb, 1.0);
    let sel_ink = color_alpha(pal.selection_text_rgb, 1.0);
    let sel_sub = color_alpha(pal.selection_text_rgb, 0.84);

    // Header: search icon, live query + selection + caret, result counter
    draw_text(
        dc,
        &state.brush,
        "\u{E721}",
        &state.icons_fmt,
        state.layout.search_icon,
        accent,
        false,
    );

    let query = read_text(state.edit);
    let qb = state.layout.query_box;
    let mut caret_x = qb.left;
    if query.is_empty() {
        draw_text(
            dc,
            &state.brush,
            "搜索应用、窗口、Agent 或输入算式…",
            &state.query_fmt,
            qb,
            color_alpha(pal.muted_rgb, 0.72),
            false,
        );
    } else {
        let chars = wide(&query);
        let q_w = (qb.right - qb.left).max(1.0);
        let q_h = (qb.bottom - qb.top).max(1.0);
        if let Ok(layout) = state
            .dwrite
            .CreateTextLayout(&chars, &state.query_fmt, q_w, q_h)
        {
            let (sel_start, sel_end) = read_edit_selection(state.edit);
            let len = chars.len() as u32;
            let s0 = sel_start.min(len);
            let s1 = sel_end.min(len);
            let (mut x0, mut y0, mut m0) = (0.0f32, 0.0f32, DWRITE_HIT_TEST_METRICS::default());
            let (mut x1, mut y1, mut m1) = (0.0f32, 0.0f32, DWRITE_HIT_TEST_METRICS::default());
            let _ = layout.HitTestTextPosition(s0, false, &mut x0, &mut y0, &mut m0);
            let _ = layout.HitTestTextPosition(s1, false, &mut x1, &mut y1, &mut m1);
            if s0 != s1 {
                let lo = x0.min(x1);
                let hi = x0.max(x1);
                let sel_rc = rect(
                    (qb.left + lo).max(qb.left),
                    qb.top + s(4.0),
                    (qb.left + hi).min(qb.right),
                    qb.bottom - s(4.0),
                );
                fill_round(
                    dc,
                    &state.brush,
                    sel_rc,
                    s(4.0),
                    color_alpha(pal.accent_rgb, 0.28),
                );
            }
            caret_x = (qb.left + x1).clamp(qb.left, qb.right - s(2.0));
        }
        draw_text(dc, &state.brush, &query, &state.query_fmt, qb, ink, false);
    }

    if windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == state.edit {
        state.brush.SetColor(&accent);
        dc.FillRectangle(
            &rect(
                caret_x,
                qb.top + s(6.0),
                caret_x + s(1.6),
                qb.bottom - s(6.0),
            ),
            &state.brush,
        );
    }
    sync_ime_anchor(state, caret_x);

    if !state.filtered.is_empty() {
        let count_text = format!("{} 项", state.filtered.len());
        let cb = state.layout.count_box;
        let pill = rect(
            cb.right - s(54.0),
            cb.top + s(9.0),
            cb.right,
            cb.bottom - s(9.0),
        );
        fill_round(
            dc,
            &state.brush,
            pill,
            s(10.0),
            color_alpha(pal.badge_off_rgb, pal.badge_off_alpha),
        );
        draw_text(
            dc,
            &state.brush,
            &count_text,
            &state.tag_fmt,
            pill,
            muted,
            false,
        );
    }

    draw_hairline(
        dc,
        &state.brush,
        (s(PAD_X), state.layout.width - s(PAD_X)),
        state.layout.divider_y,
        dpi,
        &pal,
        1.0,
    );

    if state.filtered.is_empty() {
        let msg = if state.pending.is_some() {
            "正在索引应用与窗口…"
        } else {
            "没有匹配的应用、窗口或会话"
        };
        draw_text(
            dc,
            &state.brush,
            msg,
            &state.hint_fmt,
            state.layout.empty_box,
            muted,
            false,
        );
    } else {
        for (vis_idx, row_rc) in state.layout.rows.iter().enumerate() {
            let entry_idx = state.scroll + vis_idx;
            let Some(entry) = state.filtered.get(entry_idx) else {
                break;
            };
            let is_selected = entry_idx == state.selected;
            let is_hovered = state.hovered == Some(entry_idx);
            if is_selected {
                fill_round(
                    dc,
                    &state.brush,
                    *row_rc,
                    s(10.5),
                    color_alpha(pal.selection_rgb, 0.96),
                );
            } else if is_hovered {
                fill_round(
                    dc,
                    &state.brush,
                    *row_rc,
                    s(10.5),
                    color_alpha(pal.module_rgb, pal.module_alpha * 0.85),
                );
                stroke_round(
                    dc,
                    &state.brush,
                    *row_rc,
                    s(10.5),
                    dpi.max(1.0),
                    color_alpha(pal.module_border_rgb, pal.module_border_alpha),
                );
            }

            let icon_sz = s(ICON_BOX);
            let icon_top = row_rc.top + ((row_rc.bottom - row_rc.top) - icon_sz) * 0.5;
            let icon_box = rect(
                row_rc.left + s(10.0),
                icon_top,
                row_rc.left + s(10.0) + icon_sz,
                icon_top + icon_sz,
            );

            draw_entry_icon(dc, state, entry, icon_box);

            let tag_w = s(if entry.category.chars().count() > 6 {
                104.0
            } else {
                78.0
            });
            let tag_rc = rect(
                row_rc.right - s(10.0) - tag_w,
                row_rc.top + ((row_rc.bottom - row_rc.top) - s(22.0)) * 0.5,
                row_rc.right - s(10.0),
                row_rc.top + ((row_rc.bottom - row_rc.top) + s(22.0)) * 0.5,
            );
            let is_accent_tag = matches!(entry.action, CommandAction::CopyCalculatorResult(_))
                || entry.agent.as_ref().is_some_and(|m| m.next_attention);
            fill_round(
                dc,
                &state.brush,
                tag_rc,
                s(7.5),
                if is_selected {
                    color_alpha(pal.selection_text_rgb, 0.20)
                } else if is_accent_tag {
                    color_alpha(pal.accent_rgb, 0.16)
                } else {
                    color_alpha(pal.badge_off_rgb, pal.badge_off_alpha)
                },
            );
            draw_text(
                dc,
                &state.brush,
                &entry.category,
                &state.tag_fmt,
                tag_rc,
                if is_selected {
                    color_alpha(pal.selection_text_rgb, 0.96)
                } else if is_accent_tag {
                    accent
                } else {
                    muted
                },
                false,
            );

            let text_left = icon_box.right + s(12.0);
            let text_right = tag_rc.left - s(10.0);
            let mid = (row_rc.top + row_rc.bottom) * 0.5;
            draw_text(
                dc,
                &state.brush,
                &entry.label,
                &state.title_fmt,
                rect(text_left, row_rc.top + s(6.0), text_right, mid + s(2.0)),
                if is_selected { sel_ink } else { ink },
                false,
            );
            draw_text(
                dc,
                &state.brush,
                &entry.detail,
                &state.detail_fmt,
                rect(text_left, mid + s(1.0), text_right, row_rc.bottom - s(5.0)),
                if is_selected { sel_sub } else { muted },
                false,
            );
        }

        // Slim scroll indicator when results exceed visible rows
        if state.filtered.len() > MAX_VISIBLE_ROWS {
            if let (Some(first), Some(last)) = (state.layout.rows.first(), state.layout.rows.last())
            {
                let track_top = first.top + s(2.0);
                let track_h = (last.bottom - s(2.0) - track_top).max(16.0);
                let total = state.filtered.len() as f32;
                let frac = (MAX_VISIBLE_ROWS as f32 / total).clamp(0.12, 1.0);
                let thumb_h = track_h * frac;
                let max_scroll =
                    state.filtered.len().saturating_sub(MAX_VISIBLE_ROWS).max(1) as f32;
                let thumb_top =
                    track_top + (track_h - thumb_h) * (state.scroll as f32 / max_scroll);
                let sx = state.layout.width - s(5.5);
                fill_round(
                    dc,
                    &state.brush,
                    rect(sx, thumb_top, sx + s(3.0), thumb_top + thumb_h),
                    s(1.5),
                    color_alpha(pal.muted_rgb, 0.35),
                );
            }
        }
    }

    draw_hairline(
        dc,
        &state.brush,
        (s(PAD_X), state.layout.width - s(PAD_X)),
        state.layout.footer.top,
        dpi,
        &pal,
        0.8,
    );
    let hint = if state
        .filtered
        .get(state.selected)
        .is_some_and(|e| matches!(e.action, CommandAction::CopyCalculatorResult(_)))
    {
        "↑↓ 选择  ·  ↵ 复制计算结果  ·  Esc 关闭"
    } else {
        "↑↓ 选择  ·  ↵ 打开 / 切换  ·  Esc 关闭"
    };
    draw_text(
        dc,
        &state.brush,
        hint,
        &state.hint_fmt,
        state.layout.footer,
        color_alpha(pal.muted_rgb, 0.80),
        false,
    );

    if let Err(error) = state.glass.present() {
        crate::glass::report_present_error(
            state.owner,
            hwnd,
            "命令面板 GPU 呈现失败",
            error,
            &RENDER_ERROR_POSTED,
        );
    }
}

unsafe fn draw_entry_icon(
    dc: &ID2D1DeviceContext,
    state: &Palette,
    entry: &CommandEntry,
    icon_box: D2D_RECT_F,
) {
    let r = 8.0 * state.dpi;
    if matches!(entry.action, CommandAction::CopyCalculatorResult(_)) {
        fill_round(
            dc,
            &state.brush,
            icon_box,
            r,
            rgba(
                state.material.accent_rgb.0,
                state.material.accent_rgb.1,
                state.material.accent_rgb.2,
                0.24,
            ),
        );
        draw_text(
            dc,
            &state.brush,
            "\u{E8EF}",
            &state.icons_fmt,
            icon_box,
            rgba(
                state.material.accent_rgb.0,
                state.material.accent_rgb.1,
                state.material.accent_rgb.2,
                1.0,
            ),
            false,
        );
        return;
    }

    if let Some(meta) = &entry.agent {
        let dot_rgb = agent_state_color(&state.agent_palette, meta.state);
        fill_round(
            dc,
            &state.brush,
            icon_box,
            r,
            rgba(dot_rgb.0, dot_rgb.1, dot_rgb.2, 0.22),
        );
        let initial = meta
            .agent_name
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase().to_string())
            .unwrap_or_else(|| "A".to_string());
        draw_text(
            dc,
            &state.brush,
            &initial,
            &state.title_fmt,
            icon_box,
            rgba(dot_rgb.0, dot_rgb.1, dot_rgb.2, 1.0),
            false,
        );
        // Tiny state dot on bottom-right corner
        let dot_r = 3.5 * state.dpi;
        state
            .brush
            .SetColor(&rgba(dot_rgb.0, dot_rgb.1, dot_rgb.2, 1.0));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: icon_box.right - dot_r,
                    y: icon_box.bottom - dot_r,
                },
                radiusX: dot_r,
                radiusY: dot_r,
            },
            &state.brush,
        );
        return;
    }

    if let Some(bmp) = entry.icon_key.as_ref().and_then(|k| state.icons.get(k)) {
        let dest = fit_icon(icon_box, bmp.GetSize());
        dc.DrawBitmap(
            bmp,
            Some(&dest),
            1.0,
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            None,
            None,
        );
        return;
    }

    let (glyph, color_rgb) = entry
        .icon_source
        .as_deref()
        .map(|p| crate::content::fallback_visual(crate::content::classify_path(Path::new(p))))
        .unwrap_or(("\u{25A3}", (0.28, 0.52, 0.84)));
    fill_round(
        dc,
        &state.brush,
        icon_box,
        r,
        rgba(color_rgb.0, color_rgb.1, color_rgb.2, 0.90),
    );
    draw_text(
        dc,
        &state.brush,
        glyph,
        &state.glyph_fmt,
        icon_box,
        rgba(1.0, 1.0, 1.0, 0.97),
        true,
    );
}

unsafe fn post_agent_action(owner: HWND, request: AgentPaletteRequest) {
    *PENDING_AGENT_ACTION
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(request);
    if !owner.is_invalid() {
        let _ = PostMessageW(owner, WM_AGENT_PALETTE_ACTION, WPARAM(0), LPARAM(0));
    }
}

unsafe fn run_entry(owner: HWND, entry: &CommandEntry) {
    remember(entry.history_key.clone());
    match &entry.action {
        CommandAction::OpenPath(path) => {
            let target = wide_nul(path);
            let _ = ShellExecuteW(
                HWND::default(),
                w!("open"),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
        CommandAction::ActivateWindow(hwnd) => {
            let _ = crate::windows_list::activate(*hwnd);
        }
        CommandAction::ActivateAgentSession {
            agent_id,
            session_id,
        } => {
            post_agent_action(
                owner,
                AgentPaletteRequest::Session {
                    agent_id: agent_id.clone(),
                    session_id: session_id.clone(),
                },
            );
        }
        CommandAction::ActivateNextAgentAttention => {
            post_agent_action(owner, AgentPaletteRequest::NextAttention);
        }
        CommandAction::CopyCalculatorResult(result) => {
            let _ = crate::copy_text_to_clipboard(owner, result);
        }
    }
}

unsafe fn activate_selection(hwnd: HWND, state: &Palette) {
    if let Some(entry) = state.filtered.get(state.selected) {
        run_entry(state.owner, entry);
        let _ = DestroyWindow(hwnd);
    }
}

unsafe fn install_key_subclass(hwnd: HWND) -> bool {
    SetWindowSubclass(hwnd, Some(key_subclass_proc), PALETTE_SUBCLASS_ID, 0).as_bool()
}

unsafe extern "system" fn key_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    _ref_data: usize,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        let _ = BeginPaint(hwnd, &mut ps);
        let _ = EndPaint(hwnd, &ps);
        return LRESULT(0);
    }
    if msg == WM_IME_STARTCOMPOSITION {
        let _ = SetPropW(
            hwnd,
            w!("FeatherDock.IME"),
            HANDLE(std::ptr::dangling_mut::<c_void>()),
        );
    }
    if msg == WM_IME_ENDCOMPOSITION {
        let _ = RemovePropW(hwnd, w!("FeatherDock.IME"));
    }
    let composing = !GetPropW(hwnd, w!("FeatherDock.IME")).is_invalid();
    if msg == WM_KEYDOWN
        && !composing
        && matches!(
            wparam.0 as u16,
            x if x == VK_RETURN.0
                || x == VK_ESCAPE.0
                || x == VK_UP.0
                || x == VK_DOWN.0
                || x == VK_PRIOR.0
                || x == VK_NEXT.0
        )
    {
        if let Ok(parent) = GetParent(hwnd) {
            SendMessageW(parent, msg, wparam, lparam);
        }
        return LRESULT(0);
    }
    if msg == WM_MOUSEWHEEL {
        if let Ok(parent) = GetParent(hwnd) {
            SendMessageW(parent, msg, wparam, lparam);
        }
        return LRESULT(0);
    }
    if matches!(
        msg,
        WM_KEYUP | WM_LBUTTONUP | WM_SETFOCUS | WM_KILLFOCUS | EM_SETSEL
    ) {
        if let Ok(parent) = GetParent(hwnd) {
            let _ = PostMessageW(parent, WM_PALETTE_SYNC_CARET, WPARAM(0), LPARAM(0));
        }
    }
    if msg == WM_NCDESTROY {
        let _ = RemovePropW(hwnd, w!("FeatherDock.IME"));
        let _ = RemoveWindowSubclass(hwnd, Some(key_subclass_proc), subclass_id);
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

unsafe fn collect_async(hwnd: HWND, state: &mut Palette) {
    let (send, receive) = std::sync::mpsc::channel();
    state.pending = Some(receive);
    let owner = hwnd.0 as isize;
    std::thread::spawn(move || {
        let initialized = unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            )
            .is_ok()
        };
        let entries = std::panic::catch_unwind(collect_entries).unwrap_or_default();
        if initialized {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
        if send.send(entries).is_ok() {
            unsafe {
                let _ = PostMessageW(
                    HWND(owner as *mut c_void),
                    WM_ENTRIES_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    });
}

pub unsafe fn close() {
    let hwnd = HWND(PALETTE_HWND.load(Ordering::Relaxed) as *mut c_void);
    if IsWindow(hwnd).as_bool() {
        let _ = DestroyWindow(hwnd);
    }
}

pub unsafe fn desktop_ready() {
    let hwnd = HWND(PALETTE_HWND.load(Ordering::Relaxed) as *mut c_void);
    if IsWindow(hwnd).as_bool() {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Palette;
        if !ptr.is_null() {
            collect_async(hwnd, &mut *ptr);
        }
    }
}

pub unsafe fn is_open() -> bool {
    let hwnd = HWND(PALETTE_HWND.load(Ordering::Relaxed) as *mut c_void);
    IsWindow(hwnd).as_bool()
}

pub unsafe fn update_agent_sessions(sessions: Vec<AgentSession>) {
    let hwnd = HWND(PALETTE_HWND.load(Ordering::Relaxed) as *mut c_void);
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Palette;
    if ptr.is_null() {
        return;
    }
    let state = &mut *ptr;
    state.agent_entries = agent_command_entries(&sessions);
    state.entries.retain(|entry| entry.agent.is_none());
    state.entries.extend(state.agent_entries.clone());
    refresh_list(hwnd, state, true);
}

pub unsafe fn toggle(owner: HWND, agent_sessions: Vec<AgentSession>) {
    let existing = PALETTE_HWND.load(Ordering::Relaxed);
    if existing != 0 {
        let hwnd = HWND(existing as *mut c_void);
        if IsWindow(hwnd).as_bool() {
            let _ = DestroyWindow(hwnd);
            return;
        }
    }
    open(owner, agent_sessions);
}

unsafe fn open(owner: HWND, agent_sessions: Vec<AgentSession>) {
    RENDER_ERROR_POSTED.store(false, Ordering::Relaxed);
    let instance: HINSTANCE = match GetModuleHandleW(None) {
        Ok(module) => module.into(),
        Err(_) => return,
    };
    let class_name = w!("FeatherDockCommandPalette");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassExW(&wc);

    let mut parent_rect = RECT::default();
    let _ = GetWindowRect(owner, &mut parent_rect);
    let work_area = crate::geometry::work_area(parent_rect.left, parent_rect.top);
    let native_dpi = (GetDpiForWindow(owner).max(96) as f32) / 96.0;
    let dpi = spotlight_scale(
        native_dpi,
        work_area.right - work_area.left,
        work_area.bottom - work_area.top,
    );

    let theme = crate::dock_theme(owner);
    let material = theme.surface();
    let palette = theme.panel_palette();
    let agent_palette = theme.agent_palette();
    let agent_entries = agent_command_entries(&agent_sessions);
    let initial_filtered = filter_entries(&agent_entries, "", MAX_RESULTS);
    let initial_layout = spotlight_layout(
        initial_filtered.len().min(MAX_VISIBLE_ROWS),
        dpi,
        palette.radius,
    );

    let win_w = initial_layout.width.round() as i32;
    let win_h = initial_layout.height.round() as i32;
    let anchor_x = work_area.left + (work_area.right - work_area.left) / 2;
    let anchor_y = work_area.top + ((work_area.bottom - work_area.top) / 4).max(24);
    let margin = (WORK_MARGIN as f32 * dpi).round() as i32;
    let x = crate::geometry::fit_axis(
        anchor_x - win_w / 2,
        win_w,
        work_area.left,
        work_area.right,
        margin,
    );
    let y = crate::geometry::fit_axis(anchor_y, win_h, work_area.top, work_area.bottom, margin);

    let Ok(hwnd) = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
        class_name,
        w!("FeatherDock Spotlight"),
        WS_POPUP,
        x,
        y,
        win_w,
        win_h,
        owner,
        None,
        instance,
        None,
    ) else {
        return;
    };

    let shared = crate::dock_shared_gpu(owner);
    let glass = match Glass::new(
        hwnd,
        win_w as u32,
        win_h as u32,
        shared.as_ref().map(|(d3d, d2d)| (d3d, d2d)),
        material.backdrop,
    ) {
        Ok(glass) => glass,
        Err(error) => {
            crate::error_log::write("命令面板 GPU 初始化失败", &error);
            let _ = DestroyWindow(hwnd);
            return;
        }
    };
    let _ = glass.update_backdrop(
        (0.0, 0.0, win_w as f32, win_h as f32),
        initial_layout.radius,
        1.0,
    );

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
    let make =
        |size, weight, align| crate::panel_chrome::text_format(&dwrite, size * dpi, weight, align);
    let (
        Ok(icons_fmt),
        Ok(query_fmt),
        Ok(title_fmt),
        Ok(detail_fmt),
        Ok(tag_fmt),
        Ok(hint_fmt),
        Ok(glyph_fmt),
    ) = (
        crate::panel_chrome::icon_format(&dwrite, 16.0 * dpi),
        make(
            crate::panel_chrome::FONT_TITLE,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        ),
        make(
            crate::panel_chrome::FONT_BODY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        ),
        make(
            crate::panel_chrome::FONT_CAPTION,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        ),
        make(
            crate::panel_chrome::FONT_MICRO,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        ),
        make(
            crate::panel_chrome::FONT_CAPTION,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        ),
        dwrite.CreateTextFormat(
            w!("Segoe UI Emoji"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            windows::Win32::Graphics::DirectWrite::DWRITE_FONT_STYLE_NORMAL,
            windows::Win32::Graphics::DirectWrite::DWRITE_FONT_STRETCH_NORMAL,
            18.0 * dpi,
            w!(""),
        ),
    )
    else {
        let _ = DestroyWindow(hwnd);
        return;
    };
    let _ = glyph_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
    let _ = glyph_fmt.SetParagraphAlignment(
        windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    );

    let qb = initial_layout.query_box;
    let edit = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("EDIT"),
        w!(""),
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        qb.left.round() as i32,
        qb.top.round() as i32,
        2,
        ((qb.bottom - qb.top).round() as i32).max(2),
        hwnd,
        HMENU(ID_EDIT as *mut c_void),
        instance,
        None,
    )
    .unwrap_or_default();
    let _ = install_key_subclass(edit);

    let mut state = Box::new(Palette {
        owner,
        edit,
        glass,
        brush,
        dwrite,
        icons_fmt,
        query_fmt,
        title_fmt,
        detail_fmt,
        tag_fmt,
        hint_fmt,
        glyph_fmt,
        material,
        palette,
        agent_palette,
        dpi,
        anchor_x,
        anchor_y,
        work_area,
        layout: initial_layout,
        entries: agent_entries.clone(),
        agent_entries,
        filtered: initial_filtered,
        selected: 0,
        scroll: 0,
        hovered: None,
        pending: None,
        icons: HashMap::new(),
        icon_requested: HashSet::new(),
        icon_rx: None,
    });
    collect_async(hwnd, &mut state);
    crate::desktop_scan::refresh_async(owner, false);
    request_visible_icons(hwnd, &mut state);
    render(hwnd, &mut state);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
    PALETTE_HWND.store(hwnd.0 as isize, Ordering::Relaxed);

    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetFocus(edit);
}

unsafe fn row_at_point(state: &Palette, x: f32, y: f32) -> Option<usize> {
    for (vis_idx, rc) in state.layout.rows.iter().enumerate() {
        if in_rect(rc, x, y) {
            let idx = state.scroll + vis_idx;
            if idx < state.filtered.len() {
                return Some(idx);
            }
        }
    }
    None
}

unsafe fn move_selection(hwnd: HWND, state: &mut Palette, delta: isize) {
    if state.filtered.is_empty() {
        return;
    }
    let max_idx = state.filtered.len() - 1;
    let next = (state.selected as isize + delta).clamp(0, max_idx as isize) as usize;
    if next != state.selected {
        state.selected = next;
        clamp_scroll(state);
        request_visible_icons(hwnd, state);
        render(hwnd, state);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Palette;
        match msg {
            WM_ENTRIES_READY if !ptr.is_null() => {
                let state = &mut *ptr;
                if let Some(entries) = state.pending.as_ref().and_then(|rx| rx.try_recv().ok()) {
                    state.entries = entries;
                    state.entries.extend(state.agent_entries.clone());
                    state.pending = None;
                    refresh_list(hwnd, state, true);
                }
                LRESULT(0)
            }
            WM_PALETTE_ICONS_READY if !ptr.is_null() => {
                let state = &mut *ptr;
                if let Some(results) = state.icon_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                    state.icon_rx = None;
                    let dc = state.glass.dc();
                    for (key, path) in results {
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            state.icons.entry(key)
                        {
                            if let Some(bmp) = crate::drawer_icons::load_icon_bitmap(dc, &path) {
                                entry.insert(bmp);
                            }
                        }
                    }
                    request_visible_icons(hwnd, state);
                    render(hwnd, state);
                }
                LRESULT(0)
            }
            WM_PALETTE_SYNC_CARET if !ptr.is_null() => {
                render(hwnd, &mut *ptr);
                LRESULT(0)
            }
            WM_COMMAND if !ptr.is_null() => {
                let id = wparam.0 & 0xFFFF;
                let code = (wparam.0 >> 16) & 0xFFFF;
                if id == ID_EDIT && code == EN_CHANGE as usize {
                    refresh_list(hwnd, &mut *ptr, false);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE if !ptr.is_null() => {
                let state = &mut *ptr;
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let hovered = row_at_point(state, x, y);
                if hovered != state.hovered {
                    state.hovered = hovered;
                    render(hwnd, state);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP if !ptr.is_null() => {
                let state = &mut *ptr;
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                if let Some(idx) = row_at_point(state, x, y) {
                    state.selected = idx;
                    activate_selection(hwnd, state);
                } else {
                    let _ = SetFocus(state.edit);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL if !ptr.is_null() => {
                let state = &mut *ptr;
                let visible = state.filtered.len().min(MAX_VISIBLE_ROWS);
                if state.filtered.len() > visible {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                    let step: isize = if delta > 0 { -1 } else { 1 };
                    let max_scroll = state.filtered.len().saturating_sub(visible);
                    let next_scroll =
                        (state.scroll as isize + step).clamp(0, max_scroll as isize) as usize;
                    if next_scroll != state.scroll {
                        state.scroll = next_scroll;
                        request_visible_icons(hwnd, state);
                        render(hwnd, state);
                    }
                }
                LRESULT(0)
            }
            WM_KEYDOWN if !ptr.is_null() => {
                let state = &mut *ptr;
                match wparam.0 as u16 {
                    x if x == VK_RETURN.0 => activate_selection(hwnd, state),
                    x if x == VK_ESCAPE.0 => {
                        let _ = DestroyWindow(hwnd);
                    }
                    x if x == VK_UP.0 => move_selection(hwnd, state, -1),
                    x if x == VK_DOWN.0 => move_selection(hwnd, state, 1),
                    x if x == VK_PRIOR.0 => {
                        move_selection(hwnd, state, -(MAX_VISIBLE_ROWS as isize));
                    }
                    x if x == VK_NEXT.0 => move_selection(hwnd, state, MAX_VISIBLE_ROWS as isize),
                    _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if (wparam.0 & 0xFFFF) == 0 {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PALETTE_HWND.store(0, Ordering::Relaxed);
                RENDER_ERROR_POSTED.store(false, Ordering::Relaxed);
                if !ptr.is_null() {
                    let state = Box::from_raw(ptr);
                    drop(state);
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
    use std::sync::atomic::AtomicUsize;

    use windows::Win32::UI::Input::KeyboardAndMouse::VK_LEFT;

    use super::*;

    static NEXT_TEST_CLASS_ID: AtomicUsize = AtomicUsize::new(0);

    struct RoutingTestKeys(Vec<(usize, isize)>);

    impl std::ops::Deref for RoutingTestKeys {
        type Target = Vec<(usize, isize)>;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl std::ops::DerefMut for RoutingTestKeys {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }

    extern "system" fn routing_test_parent_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            if msg == WM_KEYDOWN {
                let keys = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RoutingTestKeys;
                if !keys.is_null() {
                    (*keys).0.push((wparam.0, lparam.0));
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }

    struct RoutingTestWindows {
        instance: HINSTANCE,
        class_name: Vec<u16>,
        class_registered: bool,
        parent: HWND,
        edit: HWND,
        keys: Box<RoutingTestKeys>,
    }

    impl RoutingTestWindows {
        fn new() -> Self {
            unsafe {
                let instance: HINSTANCE =
                    GetModuleHandleW(None).expect("test module handle").into();
                let class_name = wide_nul(&format!(
                    "FeatherDockPaletteSubclassTest.{}.{}",
                    std::process::id(),
                    NEXT_TEST_CLASS_ID.fetch_add(1, Ordering::Relaxed)
                ));
                let mut windows = Self {
                    instance,
                    class_name,
                    class_registered: false,
                    parent: HWND::default(),
                    edit: HWND::default(),
                    keys: Box::new(RoutingTestKeys(Vec::new())),
                };
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(routing_test_parent_wndproc),
                    hInstance: instance,
                    lpszClassName: PCWSTR(windows.class_name.as_ptr()),
                    ..Default::default()
                };
                assert_ne!(RegisterClassExW(&wc), 0, "register test parent class");
                windows.class_registered = true;
                windows.parent = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(windows.class_name.as_ptr()),
                    w!(""),
                    WS_OVERLAPPED,
                    0,
                    0,
                    200,
                    120,
                    None,
                    None,
                    instance,
                    None,
                )
                .expect("create hidden test parent");
                let keys = &mut *windows.keys as *mut RoutingTestKeys;
                SetWindowLongPtrW(windows.parent, GWLP_USERDATA, keys as isize);
                windows.edit = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("EDIT"),
                    w!(""),
                    WS_CHILD,
                    0,
                    0,
                    180,
                    24,
                    windows.parent,
                    None,
                    instance,
                    None,
                )
                .expect("create test EDIT");
                assert!(install_key_subclass(windows.edit), "subclass EDIT");
                windows
            }
        }
    }

    impl Drop for RoutingTestWindows {
        fn drop(&mut self) {
            unsafe {
                if IsWindow(self.parent).as_bool() {
                    let _ = DestroyWindow(self.parent);
                }
                if self.class_registered {
                    let _ = UnregisterClassW(PCWSTR(self.class_name.as_ptr()), self.instance);
                }
            }
        }
    }

    #[test]
    fn query_matches_label_words_and_detail() {
        let entry = CommandEntry::open_path("Visual Studio Code", "C:\\Tools\\Code.exe");
        assert!(matches_query(&entry, "code"));
        assert!(matches_query(&entry, "visual code"));
        assert!(matches_query(&entry, "tools code"));
        assert!(!matches_query(&entry, "photos"));
        assert_eq!(entry.category, "应用");
    }

    #[test]
    fn filter_prefers_label_prefixes_then_substrings_and_prepends_calc() {
        let entries = vec![
            CommandEntry::open_path("Chrome", "C:\\Chrome.exe"),
            CommandEntry::open_path("Visual Studio Code", "C:\\Code.exe"),
            CommandEntry::open_path("Code Notes", "C:\\Notes.txt"),
        ];

        let filtered = filter_entries(&entries, "code", 10);
        let labels: Vec<&str> = filtered.iter().map(|entry| entry.label.as_str()).collect();
        assert_eq!(labels, vec!["Code Notes", "Visual Studio Code"]);

        let calc_filtered = filter_entries(&entries, "128 * 1.13", 10);
        assert_eq!(calc_filtered[0].label, "= 144.64");
        assert_eq!(calc_filtered[0].category, "计算结果");
        assert_eq!(
            calc_filtered[0].action,
            CommandAction::CopyCalculatorResult("144.64".to_string())
        );
    }

    #[test]
    fn edit_routes_navigation_and_action_keys_only_when_not_composing() {
        let mut windows = RoutingTestWindows::new();
        unsafe {
            for key in [VK_RETURN, VK_ESCAPE, VK_UP, VK_DOWN] {
                windows.keys.clear();
                let key_flags = 0x0001_0001isize;
                SendMessageW(
                    windows.edit,
                    WM_KEYDOWN,
                    WPARAM(key.0 as usize),
                    LPARAM(key_flags),
                );
                assert_eq!(
                    windows.keys.as_slice(),
                    &[(key.0 as usize, key_flags)],
                    "parent must receive action/navigation key"
                );
            }

            windows.keys.clear();
            SendMessageW(
                windows.edit,
                WM_KEYDOWN,
                WPARAM(VK_LEFT.0 as usize),
                LPARAM(0x004B_0001),
            );
            assert!(
                windows.keys.is_empty(),
                "caret movement keys must stay inside EDIT"
            );

            SendMessageW(windows.edit, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0));
            SendMessageW(
                windows.edit,
                WM_KEYDOWN,
                WPARAM(VK_RETURN.0 as usize),
                LPARAM(0x0001_0001),
            );
            assert!(
                windows.keys.is_empty(),
                "IME composition must keep Enter inside EDIT"
            );
            SendMessageW(windows.edit, WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0));
        }
    }

    #[test]
    fn spotlight_layout_scales_and_clamps_visible_rows() {
        for rows in [0usize, 1, 5, 8, 12] {
            for dpi in [0.75f32, 1.0, 1.5, 2.0] {
                let lay = spotlight_layout(rows, dpi, 20.0);
                assert_eq!(lay.rows.len(), rows.min(MAX_VISIBLE_ROWS));
                assert!(lay.query_box.right > lay.query_box.left);
                assert!(lay.footer.bottom <= lay.height);
                for rc in &lay.rows {
                    assert!(rc.top >= lay.divider_y);
                    assert!(rc.bottom <= lay.footer.top);
                }
            }
        }
    }
}

#[cfg(test)]
mod search_regression_tests {
    use super::*;

    #[test]
    fn chinese_and_english_aliases_match_in_either_order() {
        for (primary, alias) in [("微信", "WeChat"), ("WeChat", "微信")] {
            let merged = merge_entries(
                vec![
                    CommandEntry::open_path(primary, r"C:\WeChat.exe"),
                    CommandEntry::open_path(alias, r"C:\WeChat.exe"),
                ],
                &[],
            );
            assert_eq!(merged.len(), 1);
            for query in ["wx", "weixin", "wechat", alias] {
                assert!(matches_query(&merged[0], query), "query: {query}");
            }
        }
    }

    #[test]
    fn launch_aliases_merge_but_distinct_windows_remain_reachable() {
        let a = CommandEntry::open_path("微信", r"C:\WeChat.exe");
        let b = CommandEntry::open_path("WeChat", r"C:\WeChat.exe");
        let mut first = CommandEntry::activate_window("聊天一", 1);
        first.history_key = a.history_key.clone();
        let mut second = CommandEntry::activate_window("聊天二", 2);
        second.history_key = a.history_key.clone();
        let merged = merge_entries(vec![a, b, first, second], &[]);
        assert_eq!(merged.len(), 3);
        assert!(matches_query(&merged[0], "wechat"));
        assert!(matches_query(&merged[0], "wx"));
        assert_ne!(merged[1].action_id, merged[2].action_id);
        assert_eq!(merged[1].history_key, merged[2].history_key);
    }

    #[test]
    fn links_with_the_same_target_keep_distinct_actions() {
        let mut first = CommandEntry::open_path("微信", r"C:\Links\WeChat.lnk");
        let mut second = CommandEntry::open_path("工作微信", r"C:\Links\WeChat Work.lnk");
        first.history_key = crate::app_identity::normalize(r"C:\Apps\WeChat.exe");
        second.history_key = first.history_key.clone();
        let duplicate = CommandEntry::open_path("WeChat", first.detail.clone());

        let merged = merge_entries(vec![first, second, duplicate], &[]);

        assert_eq!(merged.len(), 2);
        assert_ne!(merged[0].action_id, merged[1].action_id);
        assert_eq!(merged[0].history_key, merged[1].history_key);
        assert!(matches_query(&merged[0], "wechat"));
        assert!(matches_query(&merged[1], "gongzuoweixin"));
    }

    #[test]
    fn history_breaks_equal_match_ties_without_overriding_a_better_match() {
        let mut recent = CommandEntry::open_path("Visual Studio Code", r"C:\Code.exe");
        recent.used = 50;
        let preferred = CommandEntry::open_path("Code Notes", r"C:\Notes.exe");
        assert_eq!(
            filter_entries(&[recent.clone(), preferred], "code", 10)[0].label,
            "Code Notes"
        );
        let mut older = CommandEntry::open_path("Other", r"C:\Other.exe");
        older.used = 1;
        assert_eq!(filter_entries(&[older, recent], "", 10)[0].used, 50);
    }

    #[test]
    fn async_refresh_preserves_the_second_action_but_query_changes_reset() {
        let previous = vec![
            CommandEntry::open_path("Alpha", r"C:\A.exe"),
            CommandEntry::open_path("Beta", r"C:\B.exe"),
            CommandEntry::open_path("Gamma", r"C:\C.exe"),
        ];
        let current = vec![
            previous[2].clone(),
            previous[0].clone(),
            previous[1].clone(),
        ];

        let selected = refreshed_selection(&previous, 1, &current, true);
        assert_eq!(selected, Some(2));
        assert_eq!(current[selected.unwrap()].action_id, previous[1].action_id);
        assert_eq!(refreshed_selection(&previous, 1, &current, false), Some(0));
    }

    #[test]
    fn direct_exe_and_unique_app_id_share_history_without_merging_ambiguous_apps() {
        let exe = r"C:\Tools\App.exe";
        let running = |app_id: &str| crate::windows_list::RunningWindow {
            hwnd: 1,
            title: "App".into(),
            exe_path: Some(exe.into()),
            app_id: Some(app_id.into()),
        };
        let exe_key = crate::app_identity::normalize(exe);
        let running_entry = |app_id: &str, hwnd| {
            let mut entry = CommandEntry::activate_window("App window", hwnd);
            entry.history_key = app_id.into();
            entry
        };
        let mut entries = vec![
            CommandEntry::open_path("App", exe),
            running_entry("aumid:vendor.one", 1),
        ];
        unify_history_keys(&mut entries, &[running("aumid:vendor.one")]);
        assert!(entries.iter().all(|entry| entry.history_key == exe_key));

        let history = unified_history(
            &[("aumid:vendor.one".to_string(), 100)],
            &entries,
            &[running("aumid:vendor.one")],
        );
        assert_eq!(history, vec![(exe_key.clone(), 100)]);
        let launch_entries = vec![CommandEntry::open_path("App", exe)];
        let helper = |hwnd| crate::windows_list::RunningWindow {
            hwnd,
            title: "Helper".into(),
            exe_path: Some(r"C:\Tools\Helper.exe".into()),
            app_id: Some("aumid:vendor.one".into()),
        };
        for windows in [
            vec![helper(0), running("aumid:vendor.one")],
            vec![running("aumid:vendor.one"), helper(2)],
        ] {
            let history = unified_history(
                &[("aumid:vendor.one".to_string(), 100)],
                &launch_entries,
                &windows,
            );
            assert_eq!(history, vec![(exe_key.clone(), 100)]);
        }
        let merged = merge_entries(entries, &history);
        assert!(merged.iter().all(|entry| entry.used == 100));

        let after_exit = vec![CommandEntry::open_path("App", exe)];
        let history = unified_history(&history, &after_exit, &[]);
        let merged = merge_entries(after_exit, &history);
        assert_eq!(merged[0].used, 100);

        let mut entries = vec![
            CommandEntry::open_path("App", exe),
            running_entry("aumid:vendor.one", 1),
            running_entry("aumid:vendor.two", 2),
        ];
        unify_history_keys(
            &mut entries,
            &[running("aumid:vendor.one"), running("aumid:vendor.two")],
        );
        assert_eq!(entries[0].history_key, exe_key);
        assert_eq!(entries[1].history_key, "aumid:vendor.one");
        assert_eq!(entries[2].history_key, "aumid:vendor.two");
    }

    fn agent_entry_session(
        agent: &str,
        session_id: &str,
        title: &str,
        state: AgentState,
        updated_at: u64,
        cwd: Option<&str>,
    ) -> AgentSession {
        AgentSession {
            agent: agent.into(),
            session_id: session_id.into(),
            title: title.into(),
            detail: String::new(),
            cwd: cwd.map(str::to_string),
            state,
            hwnd: Some(42),
            pid: Some(100),
            deep_link: Some(format!("{agent}://session/{session_id}")),
            updated_at,
            source: SessionSource::File,
        }
    }

    #[test]
    fn agent_sessions_search_title_agent_status_project_and_cwd() {
        let session = agent_entry_session(
            "dsh",
            "session-1",
            "整理 Dock 路线",
            AgentState::Waiting,
            100,
            Some(r"C:\work\Dock"),
        );
        let entry = CommandEntry::agent_session(&session);
        for query in [
            "整理",
            "dsh",
            "question",
            "待确认",
            "待处理",
            "Dock",
            r"C:\work\Dock",
        ] {
            assert!(matches_query(&entry, query), "query: {query}");
        }
        assert!(entry.history_key.is_empty());
        assert_eq!(entry.action_id, "agent-session:dsh:session-1");
        assert!(matches!(
            entry.action,
            CommandAction::ActivateAgentSession { .. }
        ));
    }

    #[test]
    fn empty_query_is_an_attention_queue_while_explicit_search_finds_other_states() {
        let sessions = vec![
            agent_entry_session("dsh", "done", "完成项", AgentState::Done, 400, None),
            agent_entry_session("codex", "run", "运行项", AgentState::Running, 500, None),
            agent_entry_session("dsh", "wait", "问题项", AgentState::Waiting, 100, None),
            agent_entry_session("codex", "error", "异常项", AgentState::Error, 300, None),
            agent_entry_session("dsh", "idle", "历史项", AgentState::Idle, 600, None),
        ];
        let mut entries = agent_command_entries(&sessions);
        entries.push(CommandEntry::open_path("Chrome", r"C:\Chrome.exe"));
        assert_eq!(entries[0].action_id, "agent-attention-next");
        assert!(entries[0].label.contains("问题项"));
        assert!(entries[0].detail.contains('3'));

        let empty = filter_entries(&entries, "", 20);
        let labels: Vec<&str> = empty.iter().map(|entry| entry.label.as_str()).collect();
        assert!(labels[0].starts_with("处理下一个待办"));
        assert_eq!(&labels[1..4], &["问题项", "异常项", "完成项"]);
        assert!(!labels.contains(&"运行项"));
        assert!(!labels.contains(&"历史项"));
        assert!(labels.contains(&"Chrome"));

        assert_eq!(filter_entries(&entries, "正在运行", 20)[0].label, "运行项");
        assert_eq!(filter_entries(&entries, "空闲", 20)[0].label, "历史项");
    }

    #[test]
    fn next_attention_command_precedes_ascii_and_numeric_session_titles() {
        for title in ["123", "Fix bug"] {
            let session =
                agent_entry_session("dsh", "waiting", title, AgentState::Waiting, 100, None);
            let entries = agent_command_entries(&[session]);
            let filtered = filter_entries(&entries, "", 10);
            assert_eq!(filtered[0].action_id, "agent-attention-next");
            assert!(filtered[0].label.contains(title));
        }
    }
}
