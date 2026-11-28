//! Zero-polling system micro-status monitor for the Dock's Control button and Control Center.
//! Tracks microphone & camera ConsentStore registry notifications (`RegNotifyChangeKeyValue`)
//! and IP routing table changes (`NotifyIpInterfaceChange`), plus unplugged low battery.

use core::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE, HMODULE, HWND, LPARAM, WPARAM,
};
use windows::Win32::System::LibraryLoader::{FreeLibrary, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
    RRF_RT_REG_QWORD,
};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
    WAIT_OBJECT_0,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_SYSTEM_STATUS_CHANGED: u32 = WM_APP + 0x64;

const LOW_BATTERY_PERCENT: u8 = 20;
const MIC_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone";
const WEBCAM_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\webcam";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StatusDotKind {
    Camera,
    Microphone,
    LowBattery,
    NetworkOffline,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SystemStatus {
    pub camera_active: bool,
    pub mic_active: bool,
    pub low_battery: bool,
    pub low_battery_percent: u8,
    pub network_offline: bool,
}

impl SystemStatus {
    pub fn dot_kind(self) -> Option<StatusDotKind> {
        if self.camera_active {
            Some(StatusDotKind::Camera)
        } else if self.mic_active {
            Some(StatusDotKind::Microphone)
        } else if self.low_battery {
            Some(StatusDotKind::LowBattery)
        } else if self.network_offline {
            Some(StatusDotKind::NetworkOffline)
        } else {
            None
        }
    }

    pub fn is_active(self) -> bool {
        self.dot_kind().is_some()
    }

    pub fn summary_text(self) -> Option<String> {
        let mut parts = Vec::new();
        if self.camera_active {
            parts.push("摄像头使用中".to_string());
        }
        if self.mic_active {
            parts.push("麦克风使用中".to_string());
        }
        if self.low_battery {
            parts.push(format!("电量偏低 {}%", self.low_battery_percent));
        }
        if self.network_offline {
            parts.push("网络未连接".to_string());
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    pub fn with_battery(mut self, battery: crate::sysctl::Battery) -> Self {
        self.low_battery = is_low_battery_unplugged(battery);
        self.low_battery_percent = if self.low_battery { battery.percent } else { 0 };
        self
    }
}

pub fn is_low_battery_unplugged(battery: crate::sysctl::Battery) -> bool {
    battery.present && !battery.charging && battery.percent <= LOW_BATTERY_PERCENT
}

pub fn consent_timestamps_active(start: u64, stop: u64) -> bool {
    start > 0 && stop == 0
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct WatcherState {
    camera_active: bool,
    mic_active: bool,
    network_offline: bool,
}

pub struct SystemStatusWatcher {
    stop_event: HANDLE,
    shared: Arc<Mutex<WatcherState>>,
    worker: Option<JoinHandle<()>>,
}

impl SystemStatusWatcher {
    pub unsafe fn start(dock_hwnd: HWND) -> Self {
        let stop_event = CreateEventW(None, true, false, None).unwrap_or_default();
        let initial = WatcherState {
            camera_active: is_consent_store_active(WEBCAM_KEY),
            mic_active: is_consent_store_active(MIC_KEY),
            network_offline: !has_network_route(),
        };
        let shared = Arc::new(Mutex::new(initial));
        if stop_event.is_invalid() {
            return Self {
                stop_event,
                shared,
                worker: None,
            };
        }
        let shared_bg = Arc::clone(&shared);
        let hwnd_raw = dock_hwnd.0 as isize;
        let stop_raw = stop_event.0 as isize;
        let worker = std::thread::Builder::new()
            .name("system-status-watcher".into())
            .spawn(move || {
                run_watcher(
                    HWND(hwnd_raw as *mut c_void),
                    HANDLE(stop_raw as *mut c_void),
                    shared_bg,
                );
            })
            .ok();
        Self {
            stop_event,
            shared,
            worker,
        }
    }

    pub fn snapshot(&self, battery: crate::sysctl::Battery) -> SystemStatus {
        let state = *self.shared.lock().unwrap_or_else(|e| e.into_inner());
        SystemStatus {
            camera_active: state.camera_active,
            mic_active: state.mic_active,
            low_battery: false,
            low_battery_percent: 0,
            network_offline: state.network_offline,
        }
        .with_battery(battery)
    }
}

impl Drop for SystemStatusWatcher {
    fn drop(&mut self) {
        unsafe {
            if !self.stop_event.is_invalid() {
                let _ = SetEvent(self.stop_event);
            }
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        unsafe {
            if !self.stop_event.is_invalid() {
                let _ = CloseHandle(self.stop_event);
                self.stop_event = HANDLE::default();
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn read_qword(key: HKEY, value: &str) -> u64 {
    let val = wide(value);
    let mut data = 0u64;
    let mut bytes = std::mem::size_of_val(&data) as u32;
    if RegGetValueW(
        key,
        PCWSTR::null(),
        PCWSTR(val.as_ptr()),
        RRF_RT_REG_QWORD,
        None,
        Some(&mut data as *mut _ as *mut c_void),
        Some(&mut bytes),
    ) == ERROR_SUCCESS
    {
        data
    } else {
        0
    }
}

unsafe fn key_has_active_session(key: HKEY) -> bool {
    let start = read_qword(key, "LastUsedTimeStart");
    let stop = read_qword(key, "LastUsedTimeStop");
    consent_timestamps_active(start, stop)
}

unsafe fn scan_consent_key(key: HKEY, depth: u8) -> bool {
    if key_has_active_session(key) {
        return true;
    }
    if depth >= 2 {
        return false;
    }
    let mut index = 0u32;
    loop {
        let mut name = [0u16; 260];
        let mut len = name.len() as u32;
        let status = RegEnumKeyExW(
            key,
            index,
            PWSTR(name.as_mut_ptr()),
            &mut len,
            None,
            PWSTR::null(),
            None,
            None,
        );
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        index += 1;
        if status != ERROR_SUCCESS {
            continue;
        }
        let mut child = HKEY::default();
        if RegOpenKeyExW(key, PCWSTR(name.as_ptr()), 0, KEY_READ, &mut child) == ERROR_SUCCESS {
            let active = scan_consent_key(child, depth + 1);
            let _ = RegCloseKey(child);
            if active {
                return true;
            }
        }
    }
    false
}

unsafe fn is_consent_store_active(subkey: &str) -> bool {
    let sub = wide(subkey);
    let mut root = HKEY::default();
    if RegOpenKeyExW(
        HKEY_CURRENT_USER,
        PCWSTR(sub.as_ptr()),
        0,
        KEY_READ,
        &mut root,
    ) != ERROR_SUCCESS
    {
        return false;
    }
    let active = scan_consent_key(root, 0);
    let _ = RegCloseKey(root);
    active
}

unsafe fn open_consent_watch_key(subkey: &str) -> Option<HKEY> {
    let sub = wide(subkey);
    let mut key = HKEY::default();
    if RegOpenKeyExW(
        HKEY_CURRENT_USER,
        PCWSTR(sub.as_ptr()),
        0,
        KEY_READ,
        &mut key,
    ) == ERROR_SUCCESS
    {
        Some(key)
    } else {
        None
    }
}

unsafe fn arm_registry_watch(key: HKEY, event: HANDLE) -> bool {
    RegNotifyChangeKeyValue(
        key,
        true,
        REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
        event,
        true,
    ) == ERROR_SUCCESS
}

type IpNotifyCallback = unsafe extern "system" fn(*mut c_void, *mut c_void, u32);
type NotifyIpInterfaceChangeFn = unsafe extern "system" fn(
    u16,
    IpNotifyCallback,
    *const c_void,
    u8,
    *mut HANDLE,
) -> u32;
type CancelMibChangeNotify2Fn = unsafe extern "system" fn(HANDLE) -> u32;
type GetBestInterfaceFn = unsafe extern "system" fn(u32, *mut u32) -> u32;
type GetBestInterfaceExFn = unsafe extern "system" fn(*const c_void, *mut u32) -> u32;

unsafe extern "system" fn ip_interface_changed(
    context: *mut c_void,
    _row: *mut c_void,
    _notification_type: u32,
) {
    if !context.is_null() {
        let _ = SetEvent(HANDLE(context));
    }
}

struct IpApi {
    lib: HMODULE,
    notify_handle: HANDLE,
    cancel_fn: Option<CancelMibChangeNotify2Fn>,
    best_v4: Option<GetBestInterfaceFn>,
    best_v6: Option<GetBestInterfaceExFn>,
}

impl IpApi {
    unsafe fn load(net_event: HANDLE) -> Option<Self> {
        let lib = LoadLibraryW(w!("iphlpapi.dll")).ok()?;
        let notify_fn = GetProcAddress(lib, windows::core::s!("NotifyIpInterfaceChange"))
            .map(|f| std::mem::transmute::<_, NotifyIpInterfaceChangeFn>(f));
        let cancel_fn = GetProcAddress(lib, windows::core::s!("CancelMibChangeNotify2"))
            .map(|f| std::mem::transmute::<_, CancelMibChangeNotify2Fn>(f));
        let best_v4 = GetProcAddress(lib, windows::core::s!("GetBestInterface"))
            .map(|f| std::mem::transmute::<_, GetBestInterfaceFn>(f));
        let best_v6 = GetProcAddress(lib, windows::core::s!("GetBestInterfaceEx"))
            .map(|f| std::mem::transmute::<_, GetBestInterfaceExFn>(f));

        let mut notify_handle = HANDLE::default();
        if let Some(notify) = notify_fn {
            if notify(0, ip_interface_changed, net_event.0, 0, &mut notify_handle) != 0 {
                notify_handle = HANDLE::default();
            }
        }
        Some(Self {
            lib,
            notify_handle,
            cancel_fn,
            best_v4,
            best_v6,
        })
    }

    unsafe fn has_route(&self) -> bool {
        let mut idx = 0u32;
        if let Some(best_v4) = self.best_v4 {
            let dest = u32::from_ne_bytes([1, 1, 1, 1]);
            if best_v4(dest, &mut idx) == 0 {
                return true;
            }
        }
        if let Some(best_v6) = self.best_v6 {
            // SOCKADDR_IN6: sin6_family=23 (AF_INET6), sin6_addr=2606:4700:4700::1111
            let mut addr6 = [0u8; 28];
            addr6[0..2].copy_from_slice(&23u16.to_ne_bytes());
            addr6[8..24].copy_from_slice(&[
                0x26, 0x06, 0x47, 0x00, 0x47, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x11,
            ]);
            if best_v6(addr6.as_ptr().cast(), &mut idx) == 0 {
                return true;
            }
        }
        self.best_v4.is_none() && self.best_v6.is_none()
    }
}

impl Drop for IpApi {
    fn drop(&mut self) {
        unsafe {
            if !self.notify_handle.is_invalid() {
                if let Some(cancel) = self.cancel_fn {
                    let _ = cancel(self.notify_handle);
                }
                self.notify_handle = HANDLE::default();
            }
            let _ = FreeLibrary(self.lib);
        }
    }
}

unsafe fn has_network_route() -> bool {
    let Ok(lib) = LoadLibraryW(w!("iphlpapi.dll")) else {
        return true;
    };
    let best_v4 = GetProcAddress(lib, windows::core::s!("GetBestInterface"))
        .map(|f| std::mem::transmute::<_, GetBestInterfaceFn>(f));
    let best_v6 = GetProcAddress(lib, windows::core::s!("GetBestInterfaceEx"))
        .map(|f| std::mem::transmute::<_, GetBestInterfaceExFn>(f));
    let mut idx = 0u32;
    let mut online = best_v4.is_some_and(|f| f(u32::from_ne_bytes([1, 1, 1, 1]), &mut idx) == 0);
    if !online {
        if let Some(f) = best_v6 {
            let mut addr6 = [0u8; 28];
            addr6[0..2].copy_from_slice(&23u16.to_ne_bytes());
            addr6[8..24].copy_from_slice(&[
                0x26, 0x06, 0x47, 0x00, 0x47, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x11,
            ]);
            online = f(addr6.as_ptr().cast(), &mut idx) == 0;
        }
    }
    let _ = FreeLibrary(lib);
    online || (best_v4.is_none() && best_v6.is_none())
}

unsafe fn run_watcher(dock_hwnd: HWND, stop_event: HANDLE, shared: Arc<Mutex<WatcherState>>) {
    let Ok(mic_event) = CreateEventW(None, false, false, None) else {
        return;
    };
    let Ok(cam_event) = CreateEventW(None, false, false, None) else {
        let _ = CloseHandle(mic_event);
        return;
    };
    let Ok(net_event) = CreateEventW(None, true, false, None) else {
        let _ = CloseHandle(mic_event);
        let _ = CloseHandle(cam_event);
        return;
    };

    let mut mic_key = open_consent_watch_key(MIC_KEY);
    let mut cam_key = open_consent_watch_key(WEBCAM_KEY);
    if let Some(k) = mic_key {
        let _ = arm_registry_watch(k, mic_event);
    }
    if let Some(k) = cam_key {
        let _ = arm_registry_watch(k, cam_event);
    }
    let ip_api = IpApi::load(net_event);

    let handles = [stop_event, mic_event, cam_event, net_event];
    loop {
        let wait = WaitForMultipleObjects(&handles, false, INFINITE);
        if wait == WAIT_OBJECT_0 {
            break;
        }
        let idx = wait.0.saturating_sub(WAIT_OBJECT_0.0);
        match idx {
            1 => {
                if let Some(k) = mic_key {
                    if !arm_registry_watch(k, mic_event) {
                        let _ = RegCloseKey(k);
                        mic_key = open_consent_watch_key(MIC_KEY);
                        if let Some(nk) = mic_key {
                            let _ = arm_registry_watch(nk, mic_event);
                        }
                    }
                }
            }
            2 => {
                if let Some(k) = cam_key {
                    if !arm_registry_watch(k, cam_event) {
                        let _ = RegCloseKey(k);
                        cam_key = open_consent_watch_key(WEBCAM_KEY);
                        if let Some(nk) = cam_key {
                            let _ = arm_registry_watch(nk, cam_event);
                        }
                    }
                }
            }
            3 => {
                // Coalesce rapid interface transitions without sleeping blindly.
                if WaitForSingleObject(stop_event, 120) == WAIT_OBJECT_0 {
                    break;
                }
                let _ = ResetEvent(net_event);
            }
            _ => break,
        }

        let next = WatcherState {
            camera_active: is_consent_store_active(WEBCAM_KEY),
            mic_active: is_consent_store_active(MIC_KEY),
            network_offline: ip_api.as_ref().is_some_and(|api| !api.has_route()),
        };
        let changed = {
            let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            if *guard != next {
                *guard = next;
                true
            } else {
                false
            }
        };
        if changed && !dock_hwnd.is_invalid() {
            let _ = PostMessageW(dock_hwnd, WM_SYSTEM_STATUS_CHANGED, WPARAM(0), LPARAM(0));
        }
    }

    drop(ip_api);
    if let Some(k) = mic_key {
        let _ = RegCloseKey(k);
    }
    if let Some(k) = cam_key {
        let _ = RegCloseKey(k);
    }
    let _ = CloseHandle(mic_event);
    let _ = CloseHandle(cam_event);
    let _ = CloseHandle(net_event);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_priority_and_summary_respect_privacy_battery_and_network() {
        let mut s = SystemStatus {
            camera_active: true,
            mic_active: true,
            low_battery: true,
            low_battery_percent: 15,
            network_offline: true,
        };
        assert_eq!(s.dot_kind(), Some(StatusDotKind::Camera));
        assert!(s.summary_text().unwrap().contains("摄像头使用中"));

        s.camera_active = false;
        assert_eq!(s.dot_kind(), Some(StatusDotKind::Microphone));

        s.mic_active = false;
        assert_eq!(s.dot_kind(), Some(StatusDotKind::LowBattery));

        s.low_battery = false;
        assert_eq!(s.dot_kind(), Some(StatusDotKind::NetworkOffline));

        s.network_offline = false;
        assert_eq!(s.dot_kind(), None);
        assert!(s.summary_text().is_none());
    }

    #[test]
    fn low_battery_requires_present_unplugged_under_threshold() {
        let unplugged_low = crate::sysctl::Battery {
            present: true,
            charging: false,
            percent: 20,
        };
        let charging_low = crate::sysctl::Battery {
            present: true,
            charging: true,
            percent: 10,
        };
        let desktop = crate::sysctl::Battery {
            present: false,
            charging: false,
            percent: 0,
        };
        assert!(is_low_battery_unplugged(unplugged_low));
        assert!(!is_low_battery_unplugged(charging_low));
        assert!(!is_low_battery_unplugged(desktop));
        assert!(consent_timestamps_active(12345, 0));
        assert!(!consent_timestamps_active(12345, 12346));
        assert!(!consent_timestamps_active(0, 0));
    }
}
