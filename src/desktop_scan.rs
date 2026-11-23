//! Enumerate the Windows desktop *shell namespace* — everything the desktop shows:
//! the file shortcuts sitting on the user + public Desktop AND the virtual items
//! (此电脑 / 回收站 / 网络 / 控制面板 / the user's folder…). The old scan only walked
//! the Desktop *folders*, so it missed the namespace junctions; enumerating the
//! desktop `IShellFolder` instead picks up both in one pass.
//!
//! Each entry carries a stable `key` (so a category assignment survives rescans and
//! reboots), an optional filesystem `path`, and — for the virtual items, which have
//! no path — its absolute `Pidl`, so we can still fetch its icon and launch it.

use core::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::config::path_key;
use crate::content::{classify_path, ContentKind};

const CACHE_TTL_SECS: u64 = 300;

#[derive(PartialEq, Eq)]
struct SnapshotEntry {
    label: String,
    key: String,
    path: Option<String>,
    kind: ContentKind,
    launch_key: Option<String>,
}
#[derive(Default, PartialEq, Eq)]
struct ScanContents {
    entries: Vec<SnapshotEntry>,
    pins: Option<crate::config::Config>,
    pinned_targets: Vec<(String, String)>,
}
#[derive(Default)]
struct Snapshot {
    contents: Option<ScanContents>,
    active: bool,
    notification_pending: bool,
    generation: u64,
    updated: Option<std::time::Instant>,
}

impl Snapshot {
    // A ready message rebuilds the Dock's window groups as well as the open drawer.
    // A shortcut can be retargeted while its desktop label and path remain identical.
    fn publish(&mut self, contents: ScanContents, force: bool) -> bool {
        if !force && self.contents.as_ref() == Some(&contents) {
            return false;
        }
        self.contents = Some(contents);
        true
    }
}
static SNAPSHOT: OnceLock<Mutex<Snapshot>> = OnceLock::new();
pub const WM_DESKTOP_READY: u32 = 0x8037;

/// Never calls COM, filesystem or an external window on the UI thread.
pub fn snapshot() -> Vec<DesktopEntry> {
    let state = SNAPSHOT
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let entries = state
        .contents
        .as_ref()
        .map_or(&[][..], |c| c.entries.as_slice());
    if entries.is_empty() {
        return [
            ("knownfolder:computer", "此电脑"),
            ("knownfolder:recycle-bin", "回收站"),
            ("knownfolder:control-panel", "控制面板"),
        ]
        .into_iter()
        .map(|(key, label)| DesktopEntry {
            label: label.into(),
            key: key.into(),
            path: None,
            pidl: None,
            kind: ContentKind::Folder,
        })
        .collect();
    }
    entries
        .iter()
        .map(|e| DesktopEntry {
            label: e.label.clone(),
            key: e.key.clone(),
            path: e.path.clone(),
            pidl: None,
            kind: e.kind,
        })
        .collect()
}

pub fn refresh_async(owner: windows::Win32::Foundation::HWND, force: bool) {
    let shared = SNAPSHOT.get_or_init(Default::default);
    let mut generation = {
        let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
        if force {
            state.generation = state.generation.wrapping_add(1);
        }
        if state.active || (!force && state.updated.is_some_and(|t| t.elapsed().as_secs() < 2)) {
            return;
        }
        state.active = true;
        state.generation
    };
    let owner = owner.0 as isize;
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
        };
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let mut forced = force;
        loop {
            if forced {
                invalidate_cache();
            }
            let result = std::panic::catch_unwind(|| {
                let pins = crate::config::load().ok().flatten();
                let pinned_targets = pins
                    .iter()
                    .flat_map(|config| &config.items)
                    .filter_map(crate::apps::resolve_launch_path)
                    .map(|path| {
                        let key = crate::app_identity::resolve_launch_key(&path);
                        (path, key)
                    })
                    .collect();
                let entries = scan_programs_cached()
                    .into_iter()
                    .map(|e| {
                        let launch_key = e
                            .path
                            .as_deref()
                            .map(|path| crate::app_identity::resolve_launch_key(path));
                        let key = canonical_virtual_key(&e.key).unwrap_or(&e.key).to_string();
                        SnapshotEntry {
                            label: e.label,
                            key,
                            path: e.path,
                            kind: e.kind,
                            launch_key,
                        }
                    })
                    .collect();
                ScanContents {
                    entries,
                    pins,
                    pinned_targets,
                }
            });
            let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
            if state.generation != generation {
                generation = state.generation;
                forced = true;
                continue;
            }
            let changed = result.is_ok_and(|contents| state.publish(contents, forced));
            state.updated = Some(std::time::Instant::now());
            state.active = false;
            if changed || state.notification_pending {
                state.notification_pending = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    HWND(owner as *mut c_void),
                    WM_DESKTOP_READY,
                    WPARAM(0),
                    LPARAM(0),
                )
                .is_err();
            }
            break;
        }
        if initialized {
            CoUninitialize();
        }
    });
}

pub fn virtual_icon_source(key: &str) -> Option<&'static str> {
    match key {
        "knownfolder:computer" => Some("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
        "knownfolder:recycle-bin" => Some("::{645FF040-5081-101B-9F08-00AA002F954E}"),
        "knownfolder:control-panel" => Some("::{26EE0668-A00A-44D7-9371-BEB064C98683}"),
        _ => None,
    }
}

pub(crate) fn canonical_virtual_key(key: &str) -> Option<&'static str> {
    if !key.starts_with("::{") && !key.starts_with("knownfolder:") {
        return None;
    }
    let lower = key.to_ascii_lowercase();
    if lower.contains("20d04fe0-3aea-1069-a2d8-08002b30309d") || key == "knownfolder:computer" {
        Some("knownfolder:computer")
    } else if lower.contains("645ff040-5081-101b-9f08-00aa002f954e")
        || key == "knownfolder:recycle-bin"
    {
        Some("knownfolder:recycle-bin")
    } else if lower.contains("26ee0668-a00a-44d7-9371-beb064c98683")
        || lower.contains("21ec2020-3aea-1069-a2dd-08002b30309d")
        || key == "knownfolder:control-panel"
    {
        Some("knownfolder:control-panel")
    } else {
        None
    }
}

/// An absolute PIDL we own; freed on drop. Held only for virtual (non-file) items.
pub struct Pidl(*mut ITEMIDLIST);

impl Pidl {
    pub fn as_ptr(&self) -> *const ITEMIDLIST {
        self.0
    }

    pub fn try_clone(&self) -> Option<Self> {
        let copy = unsafe { ILClone(self.0) };
        (!copy.is_null()).then_some(Self(copy))
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) }
    }
}

/// One thing shown on the desktop.
pub struct DesktopEntry {
    pub label: String,
    pub key: String,
    pub path: Option<String>, // filesystem path, when it is one
    pub pidl: Option<Pidl>,   // absolute PIDL, for virtual items
    pub kind: ContentKind,
}

/// Drawer-facing scan: only program-like filesystem items, backed by a small cache.
/// The cache avoids a full Shell namespace walk on every drawer open, while the short
/// TTL plus a cheap Desktop directory signature keeps normal shortcut changes visible.
pub unsafe fn scan_programs_cached() -> Vec<DesktopEntry> {
    let signature = desktop_signature();
    let now = SystemTime::now();
    if let Some(mut entries) = load_cache(now, &signature) {
        append_required_virtual_entries(&mut entries);
        sort_entries(&mut entries);
        return entries;
    }

    let mut entries: Vec<DesktopEntry> = scan().into_iter().filter(is_drawer_program).collect();
    append_required_virtual_entries(&mut entries);
    sort_entries(&mut entries);
    let _ = save_cache(now, &signature, &entries);
    entries
}

pub fn invalidate_cache() {
    let _ = fs::remove_file(cache_path());
}

/// Scan the desktop namespace. Returns entries sorted case-insensitively by label.
/// On any COM failure it returns whatever it gathered (possibly empty) — never panics.
pub unsafe fn scan() -> Vec<DesktopEntry> {
    let mut out: Vec<DesktopEntry> = Vec::new();
    let Ok(desktop) = SHGetDesktopFolder() else {
        return out;
    };
    let Ok(desktop_abs) = SHGetKnownFolderIDList(&FOLDERID_Desktop, 0, HANDLE::default()) else {
        return out;
    };

    let mut enumr: Option<IEnumIDList> = None;
    let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0) as u32;
    let hr = desktop.EnumObjects(HWND::default(), flags, &mut enumr);
    if hr.is_ok() {
        if let Some(enumr) = enumr {
            let mut one: [*mut ITEMIDLIST; 1] = [std::ptr::null_mut()];
            let mut fetched = 0u32;
            // Next returns S_OK per item, S_FALSE (with fetched == 0) at the end.
            while enumr.Next(&mut one, Some(&mut fetched)) == S_OK && fetched == 1 {
                let child = one[0];
                if child.is_null() {
                    continue;
                }
                let abs = ILCombine(Some(desktop_abs as *const _), Some(child as *const _));
                ILFree(Some(child));
                if abs.is_null() {
                    continue;
                }
                match entry_from_pidl(abs) {
                    Some(entry) => out.push(entry),
                    None => ILFree(Some(abs)),
                }
            }
        }
    }
    ILFree(Some(desktop_abs));
    out.sort_by_key(|a| a.label.to_lowercase());
    out
}

fn is_drawer_program(entry: &DesktopEntry) -> bool {
    entry.path.is_some() && matches!(entry.kind, ContentKind::Application | ContentKind::Shortcut)
}

fn sort_entries(entries: &mut [DesktopEntry]) {
    entries.sort_by_key(|a| a.label.to_lowercase());
}

unsafe fn append_required_virtual_entries(entries: &mut Vec<DesktopEntry>) {
    append_missing_entries(entries, required_virtual_entries());
}

fn append_missing_entries(entries: &mut Vec<DesktopEntry>, additions: Vec<DesktopEntry>) {
    for entry in additions {
        if !entries.iter().any(|existing| existing.key == entry.key) {
            entries.push(entry);
        }
    }
}

unsafe fn required_virtual_entries() -> Vec<DesktopEntry> {
    [
        (&FOLDERID_ComputerFolder, "knownfolder:computer", "此电脑"),
        (
            &FOLDERID_RecycleBinFolder,
            "knownfolder:recycle-bin",
            "回收站",
        ),
        (
            &FOLDERID_ControlPanelFolder,
            "knownfolder:control-panel",
            "控制面板",
        ),
    ]
    .into_iter()
    .filter_map(|(folder_id, fallback_key, fallback_label)| {
        required_virtual_entry(folder_id, fallback_key, fallback_label)
    })
    .collect()
}

unsafe fn required_virtual_entry(
    folder_id: &GUID,
    fallback_key: &str,
    fallback_label: &str,
) -> Option<DesktopEntry> {
    let abs = SHGetKnownFolderIDList(folder_id, 0, HANDLE::default()).ok()?;
    if abs.is_null() {
        return None;
    }
    let label = name_of(abs, SIGDN_NORMALDISPLAY).unwrap_or_else(|| fallback_label.to_string());
    let key =
        name_of(abs, SIGDN_DESKTOPABSOLUTEPARSING).unwrap_or_else(|| fallback_key.to_string());
    Some(DesktopEntry {
        label,
        key,
        path: None,
        pidl: Some(Pidl(abs)),
        kind: ContentKind::Folder,
    })
}

fn cache_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("FeatherDock")
        .join("drawer-cache.tsv")
}

fn load_cache(now: SystemTime, current_signature: &str) -> Option<Vec<DesktopEntry>> {
    let text = fs::read_to_string(cache_path()).ok()?;
    parse_cached_entries(&text, now, current_signature, |path| {
        Path::new(path).exists()
    })
}

fn parse_cached_entries(
    text: &str,
    now: SystemTime,
    current_signature: &str,
    mut path_exists: impl FnMut(&str) -> bool,
) -> Option<Vec<DesktopEntry>> {
    let mut written: Option<SystemTime> = None;
    let mut signature: Option<String> = None;
    let mut entries = Vec::new();

    for line in text.lines() {
        let mut parts = line.split('\t');
        match parts.next() {
            Some("written") => {
                let secs = parts.next()?.parse::<u64>().ok()?;
                written = Some(UNIX_EPOCH + Duration::from_secs(secs));
            }
            Some("signature") => {
                signature = parts.next().map(unescape);
            }
            Some("entry") => {
                let label = parts.next().map(unescape)?;
                let key = parts.next().map(unescape)?;
                let path = parts.next().map(unescape)?;
                let kind = parts.next().and_then(kind_from_code)?;
                entries.push(DesktopEntry {
                    label,
                    key,
                    path: Some(path),
                    pidl: None,
                    kind,
                });
            }
            _ => {}
        }
    }

    if !cache_is_fresh(written?, now, signature.as_deref()?, current_signature) {
        return None;
    }
    entries.retain(|entry| entry.path.as_deref().is_some_and(&mut path_exists));
    Some(entries)
}

fn save_cache(now: SystemTime, signature: &str, entries: &[DesktopEntry]) -> std::io::Result<()> {
    let path = cache_path();
    let mut body = String::new();
    body.push_str("# FeatherDock drawer scan cache\n");
    body.push_str(&format!("written\t{}\n", secs_since_epoch(now)));
    body.push_str(&format!("signature\t{}\n", escape(signature)));
    for entry in entries {
        let Some(path) = &entry.path else {
            continue;
        };
        body.push_str(&format!(
            "entry\t{}\t{}\t{}\t{}\n",
            escape(&entry.label),
            escape(&entry.key),
            escape(path),
            kind_code(entry.kind)
        ));
    }
    crate::atomic::write(&path, body.as_bytes())
}

fn cache_is_fresh(
    written: SystemTime,
    now: SystemTime,
    cached_signature: &str,
    current_signature: &str,
) -> bool {
    cached_signature == current_signature
        && now
            .duration_since(written)
            .is_ok_and(|age| age <= Duration::from_secs(CACHE_TTL_SECS))
}

/// A cheap change signal for the desktop folders, computed on every drawer open to
/// validate the cache. We deliberately stamp ONLY each desktop directory's own
/// modified-time + size — NOT every entry inside it. NTFS bumps a directory's
/// modified-time when an item is added, removed, or renamed within it, so this still
/// catches the changes a user actually makes to their desktop, while avoiding a
/// per-entry `fs::metadata` storm. That per-entry walk was the expensive part: on a
/// OneDrive desktop full of cloud-placeholder files, each stat can hydrate/block, so a
/// hot cache hit could still stall the drawer open. (Trade-off: an in-place content edit
/// of an existing shortcut won't bump the dir time and is only picked up when the TTL
/// lapses — acceptable, since that doesn't change how the entry looks in the drawer.)
fn desktop_signature() -> String {
    desktop_dirs()
        .iter()
        .map(|dir| {
            let dir_key = dir.to_string_lossy().to_ascii_lowercase();
            format!("dir:{dir_key}:{}", metadata_stamp(dir))
        })
        .collect::<Vec<_>>()
        .join("|")
}

fn desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE") {
        dirs.push(PathBuf::from(home).join("Desktop"));
    }
    if let Some(one_drive) = std::env::var_os("OneDrive") {
        dirs.push(PathBuf::from(one_drive).join("Desktop"));
    }
    if let Some(public) = std::env::var_os("PUBLIC") {
        dirs.push(PathBuf::from(public).join("Desktop"));
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

fn metadata_stamp(path: &Path) -> String {
    let Ok(meta) = fs::metadata(path) else {
        return "missing".to_string();
    };
    let modified = meta.modified().map(secs_since_epoch).unwrap_or(0);
    format!("{}:{modified}", meta.len())
}

fn secs_since_epoch(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unescape(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn kind_code(kind: ContentKind) -> &'static str {
    match kind {
        ContentKind::Application => "app",
        ContentKind::Shortcut => "shortcut",
        ContentKind::Folder => "folder",
        ContentKind::Image => "image",
        ContentKind::File => "file",
    }
}

fn kind_from_code(code: &str) -> Option<ContentKind> {
    match code {
        "app" => Some(ContentKind::Application),
        "shortcut" => Some(ContentKind::Shortcut),
        "folder" => Some(ContentKind::Folder),
        "image" => Some(ContentKind::Image),
        "file" => Some(ContentKind::File),
        _ => None,
    }
}

/// Build an entry from an absolute PIDL, taking ownership of it: filesystem items
/// keep their path (and the PIDL is freed); virtual items keep the PIDL.
unsafe fn entry_from_pidl(abs: *mut ITEMIDLIST) -> Option<DesktopEntry> {
    let label = name_of(abs, SIGDN_NORMALDISPLAY)?;
    match path_of(abs) {
        Some(path) => {
            let kind = classify_path(Path::new(&path));
            let key = path_key(Path::new(&path));
            ILFree(Some(abs)); // file items launch + icon straight from the path
            Some(DesktopEntry {
                label,
                key,
                path: Some(path),
                pidl: None,
                kind,
            })
        }
        None => {
            // Virtual item (此电脑 / 回收站 / …): key it by its parsing name so the
            // assignment is stable, and keep the PIDL for icon + launch.
            let key = name_of(abs, SIGDN_DESKTOPABSOLUTEPARSING)
                .unwrap_or_else(|| format!("virt:{label}"));
            Some(DesktopEntry {
                label,
                key,
                path: None,
                pidl: Some(Pidl(abs)),
                kind: ContentKind::Folder,
            })
        }
    }
}

/// Display / parsing name of a shell item; frees the shell-allocated string.
unsafe fn name_of(pidl: *const ITEMIDLIST, sigdn: SIGDN) -> Option<String> {
    let pw = SHGetNameFromIDList(pidl, sigdn).ok()?;
    if pw.is_null() {
        return None;
    }
    let s = pw.to_string().ok();
    CoTaskMemFree(Some(pw.0 as *const c_void));
    s
}

/// The filesystem path of a shell item, or None for a virtual (non-file) item.
/// Uses the shell-allocated `SIGDN_FILESYSPATH` name rather than `SHGetPathFromIDListW`,
/// whose caller-supplied buffer is capped at `MAX_PATH` (260) and would truncate — or
/// fail — on long paths. Virtual (non-filesystem) items return `None` here, as before.
unsafe fn path_of(pidl: *const ITEMIDLIST) -> Option<String> {
    name_of(pidl, SIGDN_FILESYSPATH).filter(|path| !path.is_empty())
}

/// Launch a desktop item: a filesystem item via the shell's "open" (like the rest of
/// the dock); the drawer's known virtual folders through `explorer.exe shell:…` URIs —
/// which never activates the item's context-menu handlers in OUR process; and any
/// other virtual item by invoking its default verb through its PIDL.
pub unsafe fn launch(path: Option<&str>, pidl: Option<*const ITEMIDLIST>, key: Option<&str>) {
    if let Some(path) = path {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    } else if let Some(uri) = key.and_then(known_virtual_shell_uri) {
        let exe: Vec<u16> = "explorer.exe"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let arg: Vec<u16> = uri.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(exe.as_ptr()),
            PCWSTR(arg.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    } else if let Some(pidl) = pidl {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST,
            nShow: SW_SHOWNORMAL.0,
            lpIDList: pidl as *mut c_void,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut info);
    }
}

/// The drawer's virtual desktop entries (此电脑 / 回收站 / 控制面板) map to `explorer.exe`
/// `shell:` URIs. Explorer performs the actual opening, so the shell's per-item
/// context-menu handlers — including buggy third-party ones — are never loaded into
/// FeatherDock's process just to launch a folder.
fn known_virtual_shell_uri(key: &str) -> Option<&'static str> {
    match key {
        "knownfolder:recycle-bin" => Some("shell:RecycleBinFolder"),
        "knownfolder:computer" => Some("shell:MyComputerFolder"),
        "knownfolder:control-panel" => Some("shell:ControlPanelFolder"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn unchanged_scan_skips_ui_rebuild_but_real_changes_and_explicit_refresh_notify() {
        fn contents(label: &str, target: &str) -> ScanContents {
            ScanContents {
                entries: vec![SnapshotEntry {
                    label: label.into(),
                    key: "editor.lnk".into(),
                    path: Some("editor.lnk".into()),
                    kind: ContentKind::Shortcut,
                    launch_key: Some(target.into()),
                }],
                ..Default::default()
            }
        }

        let mut snapshot = Snapshot::default();
        assert!(snapshot.publish(contents("Editor", "a.exe"), false));
        assert!(!snapshot.publish(contents("Editor", "a.exe"), false));
        assert!(snapshot.publish(contents("Editor", "b.exe"), false));
        assert!(snapshot.publish(contents("Renamed", "b.exe"), false));
        let mut changed_pin = contents("Renamed", "b.exe");
        changed_pin
            .pinned_targets
            .push(("app.lnk".into(), "other.exe".into()));
        assert!(snapshot.publish(changed_pin, false));
        let mut edited_label = contents("Renamed", "b.exe");
        edited_label.pins = Some(crate::config::Config {
            items: vec![crate::config::ItemSpec {
                label: Some("New pinned label".into()),
                ..Default::default()
            }],
        });
        assert!(snapshot.publish(contents("Renamed", "b.exe"), false));
        assert!(snapshot.publish(edited_label, false));
        assert!(snapshot.publish(ScanContents::default(), false));
        assert!(!snapshot.publish(ScanContents::default(), false));
        assert!(snapshot.publish(ScanContents::default(), true));
    }

    #[test]
    fn scan_cache_is_reused_only_when_fresh_and_signature_matches() {
        let written = UNIX_EPOCH + Duration::from_secs(1_000);
        let now = UNIX_EPOCH + Duration::from_secs(1_120);

        assert!(cache_is_fresh(written, now, "desktop-a", "desktop-a"));
        assert!(!cache_is_fresh(written, now, "desktop-a", "desktop-b"));
        assert!(!cache_is_fresh(
            written,
            UNIX_EPOCH + Duration::from_secs(1_000 + CACHE_TTL_SECS + 1),
            "desktop-a",
            "desktop-a"
        ));
    }

    #[test]
    fn stale_cache_is_rejected_before_probing_entry_paths() {
        let cache = format!(
            "written\t1000\nsignature\tdesktop-a\nentry\tApp\tapp-key\tC:\\\\Cloud\\\\App.exe\t{}\n",
            kind_code(ContentKind::Application)
        );
        let probes = std::cell::Cell::new(0);
        let stale = UNIX_EPOCH + Duration::from_secs(1_000 + CACHE_TTL_SECS + 1);
        assert!(parse_cached_entries(&cache, stale, "desktop-a", |_| {
            probes.set(probes.get() + 1);
            true
        })
        .is_none());
        assert_eq!(probes.get(), 0);

        let fresh = UNIX_EPOCH + Duration::from_secs(1_001);
        let entries = parse_cached_entries(&cache, fresh, "desktop-a", |path| {
            assert_eq!(path, r"C:\Cloud\App.exe");
            probes.set(probes.get() + 1);
            false
        })
        .expect("fresh cache is parsed before path validation");
        assert!(entries.is_empty());
        assert_eq!(probes.get(), 1);
    }

    #[test]
    fn required_virtual_items_are_appended_without_duplicates() {
        let mut entries = vec![DesktopEntry {
            label: "此电脑".to_string(),
            key: "knownfolder:computer".to_string(),
            path: None,
            pidl: None,
            kind: ContentKind::Folder,
        }];
        let virtuals = vec![
            DesktopEntry {
                label: "此电脑".to_string(),
                key: "knownfolder:computer".to_string(),
                path: None,
                pidl: None,
                kind: ContentKind::Folder,
            },
            DesktopEntry {
                label: "回收站".to_string(),
                key: "knownfolder:recycle-bin".to_string(),
                path: None,
                pidl: None,
                kind: ContentKind::Folder,
            },
            DesktopEntry {
                label: "控制面板".to_string(),
                key: "knownfolder:control-panel".to_string(),
                path: None,
                pidl: None,
                kind: ContentKind::Folder,
            },
        ];

        append_missing_entries(&mut entries, virtuals);

        let keys: Vec<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(keys.len(), 3);
        assert!(keys.contains(&"knownfolder:computer"));
        assert!(keys.contains(&"knownfolder:recycle-bin"));
        assert!(keys.contains(&"knownfolder:control-panel"));
    }
}

#[cfg(test)]
mod virtual_identity_regression_tests {
    use super::*;
    #[test]
    fn legacy_virtual_ids_keep_distinct_launch_and_icon_targets() {
        for key in [
            "knownfolder:computer",
            "knownfolder:recycle-bin",
            "knownfolder:control-panel",
        ] {
            let source = virtual_icon_source(key).unwrap();
            assert_eq!(canonical_virtual_key(source), Some(key));
            assert!(known_virtual_shell_uri(key).is_some());
        }
        assert_ne!(
            virtual_icon_source("knownfolder:computer"),
            virtual_icon_source("knownfolder:recycle-bin")
        );
    }

    #[test]
    fn filesystem_paths_containing_a_known_guid_remain_filesystem_items() {
        assert_eq!(
            canonical_virtual_key(r"C:\Apps\20d04fe0-3aea-1069-a2d8-08002b30309d\app.exe"),
            None
        );
    }
}
