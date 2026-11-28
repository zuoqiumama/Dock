//! Native Recycle Bin (Trash) integration for the Dock's right-side Trash slot.
//!
//! Zero polling: state changes arrive from Windows Shell via `SHChangeNotifyRegister`,
//! and `SHQueryRecycleBinW` only reads filesystem metadata on startup and notifications.

use core::ffi::c_void;

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_RecycleBinFolder, SHCNRF_InterruptLevel, SHCNRF_ShellLevel, SHChangeNotifyDeregister,
    SHChangeNotifyEntry, SHChangeNotifyRegister, SHEmptyRecycleBinW, SHFileOperationW,
    SHGetKnownFolderIDList, SHQueryRecycleBinW, ShellExecuteW, FOF_ALLOWUNDO, FO_DELETE,
    SHCNE_CREATE, SHCNE_DELETE, SHCNE_RENAMEITEM, SHCNE_RMDIR, SHCNE_UPDATEDIR, SHCNE_UPDATEIMAGE,
    SHFILEOPSTRUCTW, SHQUERYRBINFO,
};
use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNORMAL, WM_APP};

/// Posted to the dock window when the Recycle Bin contents change.
pub const WM_TRASH_CHANGED: u32 = WM_APP + 0x58;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TrashState {
    pub item_count: u64,
    pub byte_size: u64,
}

#[cfg(test)]
impl TrashState {
    pub fn is_empty(self) -> bool {
        self.item_count == 0
    }
}

/// Query total item count and byte size across all Recycle Bins.
pub unsafe fn query() -> TrashState {
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    if SHQueryRecycleBinW(PCWSTR::null(), &mut info).is_ok() {
        TrashState {
            item_count: info.i64NumItems.max(0) as u64,
            byte_size: info.i64Size.max(0) as u64,
        }
    } else {
        TrashState::default()
    }
}

/// Event-driven Shell watcher for the Recycle Bin folder (no polling thread).
pub struct TrashWatcher {
    registration_id: u32,
}

impl TrashWatcher {
    pub unsafe fn register(hwnd: HWND) -> Option<Self> {
        let pidl = SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, HANDLE::default()).ok()?;
        let entry = SHChangeNotifyEntry {
            pidl,
            fRecursive: BOOL(0),
        };
        let events = SHCNE_UPDATEIMAGE
            | SHCNE_DELETE
            | SHCNE_RMDIR
            | SHCNE_RENAMEITEM
            | SHCNE_UPDATEDIR
            | SHCNE_CREATE;
        let id = SHChangeNotifyRegister(
            hwnd,
            SHCNRF_ShellLevel | SHCNRF_InterruptLevel,
            events.0 as i32,
            WM_TRASH_CHANGED,
            1,
            &entry,
        );
        CoTaskMemFree(Some(pidl as *const c_void));
        (id != 0).then_some(Self {
            registration_id: id,
        })
    }
}

impl Drop for TrashWatcher {
    fn drop(&mut self) {
        if self.registration_id != 0 {
            unsafe {
                let _ = SHChangeNotifyDeregister(self.registration_id);
            }
            self.registration_id = 0;
        }
    }
}

/// True when `title` represents Windows Recycle Bin (including Win11 Explorer tabs).
pub fn is_recycle_bin_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed == "回收站"
        || trimmed.starts_with("回收站 - ")
        || trimmed.starts_with("回收站 — ")
        || trimmed.starts_with("回收站(")
        || trimmed.starts_with("回收站（")
    {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower == "recycle bin"
        || lower.starts_with("recycle bin - ")
        || lower.starts_with("recycle bin — ")
        || lower.starts_with("recycle bin(")
}

/// True when an open window is a Windows Explorer window currently showing Recycle Bin.
pub fn is_recycle_bin_window(exe_path: Option<&str>, title: &str) -> bool {
    let is_explorer = exe_path.is_some_and(|path| {
        std::path::Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
    });
    is_explorer && is_recycle_bin_title(title)
}

/// Open the Windows Recycle Bin window via Explorer.
pub unsafe fn open() -> Result<()> {
    let target = w!("shell:RecycleBinFolder");
    let res = ShellExecuteW(
        HWND::default(),
        w!("open"),
        target,
        PCWSTR::null(),
        PCWSTR::null(),
        SW_SHOWNORMAL,
    );
    if res.0 as isize <= 32 {
        Err(Error::new(
            E_FAIL,
            format!("无法打开废纸篓（ShellExecute={}）", res.0 as isize),
        ))
    } else {
        Ok(())
    }
}

/// Empty the Recycle Bin using Windows' standard confirmation dialog.
pub unsafe fn empty(owner: HWND) -> bool {
    SHEmptyRecycleBinW(owner, PCWSTR::null(), 0).is_ok()
}

/// Encode file paths as a double-NUL-terminated UTF-16 list for `SHFileOperationW`.
pub fn encode_double_null_paths(paths: &[String]) -> Vec<u16> {
    let mut wide = Vec::new();
    for path in paths {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            continue;
        }
        wide.extend(trimmed.encode_utf16());
        wide.push(0);
    }
    wide.push(0);
    wide
}

/// Move dropped files/folders safely into the Recycle Bin (undoable, never permanent delete).
pub unsafe fn recycle_paths(owner: HWND, paths: &[String]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let from = encode_double_null_paths(paths);
    if from.len() <= 1 {
        return false;
    }
    let mut op = SHFILEOPSTRUCTW {
        hwnd: owner,
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: FOF_ALLOWUNDO.0 as u16,
        fAnyOperationsAborted: BOOL(0),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };
    SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_double_null_terminated_path_list() {
        let encoded = encode_double_null_paths(&[
            r"C:\Temp\a.txt".to_string(),
            String::new(),
            "  ".to_string(),
            r"C:\Temp\b folder".to_string(),
        ]);
        let expected: Vec<u16> = r"C:\Temp\a.txt"
            .encode_utf16()
            .chain(std::iter::once(0))
            .chain(r"C:\Temp\b folder".encode_utf16())
            .chain(std::iter::once(0))
            .chain(std::iter::once(0))
            .collect();
        assert_eq!(encoded, expected);
    }

    #[test]
    fn empty_state_reports_correctly() {
        assert!(TrashState::default().is_empty());
        assert!(!TrashState {
            item_count: 2,
            byte_size: 4096
        }
        .is_empty());
    }

    #[test]
    fn identifies_recycle_bin_explorer_windows_in_chinese_and_english() {
        assert!(is_recycle_bin_window(
            Some(r"C:\Windows\explorer.exe"),
            "回收站"
        ));
        assert!(is_recycle_bin_window(
            Some(r"C:\Windows\EXPLORER.EXE"),
            "回收站 - 文件资源管理器"
        ));
        assert!(is_recycle_bin_window(
            Some(r"C:\Windows\explorer.exe"),
            "Recycle Bin - File Explorer"
        ));
        assert!(!is_recycle_bin_window(
            Some(r"C:\Windows\explorer.exe"),
            "此电脑"
        ));
        assert!(!is_recycle_bin_window(
            Some(r"C:\Apps\Code.exe"),
            "回收站 - README.md"
        ));
    }
}
