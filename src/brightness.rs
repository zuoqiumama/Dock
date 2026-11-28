//! On-demand screen brightness control (only active while Control Center is open).
//! Probes the internal panel (`\\.\LCD`) first, then falls back to DDC/CI via `dxva2.dll`.

use core::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use windows::core::w;
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, BOOL, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, LPARAM, WPARAM,
};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

const IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS: u32 = 0x0023_0494;
const IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS: u32 = 0x0023_0498;
const IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS: u32 = 0x0023_049C;

#[repr(C)]
#[derive(Default)]
struct DisplayBrightness {
    display_policy: u8,
    ac_brightness: u8,
    dc_brightness: u8,
}

#[repr(C)]
struct PhysicalMonitor {
    handle: HANDLE,
    description: [u16; 128],
}

impl Default for PhysicalMonitor {
    fn default() -> Self {
        Self {
            handle: HANDLE::default(),
            description: [0; 128],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BrightnessState {
    pub available: bool,
    pub level: u8,
}

#[derive(Default)]
struct WorkerCmd {
    pending_level: Option<u8>,
    stopped: bool,
}

pub fn normalize_brightness(cur: u32, min: u32, max: u32) -> u8 {
    if max <= min {
        return 100;
    }
    let clamped = cur.clamp(min, max) - min;
    let span = max - min;
    ((clamped * 100 + span / 2) / span).min(100) as u8
}

pub fn denormalize_brightness(percent: u8, min: u32, max: u32) -> u32 {
    if max <= min {
        return min;
    }
    let p = u32::from(percent.min(100));
    let span = max - min;
    min + (p * span + 50) / 100
}

pub struct BrightnessControl {
    state: Arc<Mutex<BrightnessState>>,
    cmd: Arc<(Mutex<WorkerCmd>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl BrightnessControl {
    pub fn start(panel_hwnd: HWND, monitor: HMONITOR, ready_msg: u32) -> Self {
        let state = Arc::new(Mutex::new(BrightnessState::default()));
        let cmd = Arc::new((Mutex::new(WorkerCmd::default()), Condvar::new()));
        let state_bg = Arc::clone(&state);
        let cmd_bg = Arc::clone(&cmd);
        let hwnd_raw = panel_hwnd.0 as isize;
        let mon_raw = monitor.0 as isize;
        let worker = std::thread::Builder::new()
            .name("cc-brightness".into())
            .spawn(move || unsafe {
                run_worker(
                    HWND(hwnd_raw as *mut c_void),
                    HMONITOR(mon_raw as *mut c_void),
                    ready_msg,
                    state_bg,
                    cmd_bg,
                );
            })
            .ok();
        Self { state, cmd, worker }
    }

    pub fn snapshot(&self) -> BrightnessState {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_level(&self, percent: u8) {
        let clamped = percent.min(100);
        if let Ok(mut s) = self.state.lock() {
            s.level = clamped;
        }
        let (lock, cv) = &*self.cmd;
        if let Ok(mut guard) = lock.lock() {
            guard.pending_level = Some(clamped);
            cv.notify_one();
        }
    }
}

impl Drop for BrightnessControl {
    fn drop(&mut self) {
        let (lock, cv) = &*self.cmd;
        if let Ok(mut guard) = lock.lock() {
            guard.stopped = true;
            cv.notify_one();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

enum Backend {
    Lcd {
        handle: HANDLE,
        supported: Vec<u8>,
    },
    Ddc {
        lib: windows::Win32::Foundation::HMODULE,
        monitors: Vec<PhysicalMonitor>,
        min: u32,
        max: u32,
        set_fn: unsafe extern "system" fn(HANDLE, u32) -> BOOL,
        destroy_fn: unsafe extern "system" fn(u32, *const PhysicalMonitor) -> BOOL,
    },
}

impl Backend {
    unsafe fn probe(monitor: HMONITOR) -> Option<(Self, u8)> {
        if let Some(lcd) = Self::probe_lcd() {
            return Some(lcd);
        }
        Self::probe_ddc(monitor)
    }

    unsafe fn probe_lcd() -> Option<(Self, u8)> {
        let handle = CreateFileW(
            w!("\\\\.\\LCD"),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?;

        let mut levels = [0u8; 256];
        let mut bytes = 0u32;
        let ok_sup = DeviceIoControl(
            handle,
            IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS,
            None,
            0,
            Some(levels.as_mut_ptr().cast()),
            levels.len() as u32,
            Some(&mut bytes),
            None,
        )
        .is_ok();
        let mut cur = DisplayBrightness::default();
        let mut cur_bytes = 0u32;
        let ok_cur = DeviceIoControl(
            handle,
            IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            None,
            0,
            Some((&mut cur as *mut DisplayBrightness).cast()),
            std::mem::size_of::<DisplayBrightness>() as u32,
            Some(&mut cur_bytes),
            None,
        )
        .is_ok();

        if !ok_sup || !ok_cur || bytes == 0 {
            let _ = CloseHandle(handle);
            return None;
        }
        let mut supported: Vec<u8> = levels[..(bytes as usize).min(levels.len())].to_vec();
        supported.sort_unstable();
        supported.dedup();
        if supported.is_empty() {
            let _ = CloseHandle(handle);
            return None;
        }
        let raw_level = if cur.display_policy == 2 {
            cur.dc_brightness
        } else {
            cur.ac_brightness
        };
        let min = *supported.first().unwrap_or(&0) as u32;
        let max = *supported.last().unwrap_or(&100) as u32;
        let percent = normalize_brightness(u32::from(raw_level), min, max);
        Some((Backend::Lcd { handle, supported }, percent))
    }

    unsafe fn probe_ddc(monitor: HMONITOR) -> Option<(Self, u8)> {
        if monitor.is_invalid() {
            return None;
        }
        let Ok(lib) = LoadLibraryW(w!("dxva2.dll")) else {
            return None;
        };
        type GetCountFn = unsafe extern "system" fn(HMONITOR, *mut u32) -> BOOL;
        type GetMonitorsFn = unsafe extern "system" fn(HMONITOR, u32, *mut PhysicalMonitor) -> BOOL;
        type GetBrightnessFn =
            unsafe extern "system" fn(HANDLE, *mut u32, *mut u32, *mut u32) -> BOOL;
        type SetBrightnessFn = unsafe extern "system" fn(HANDLE, u32) -> BOOL;
        type DestroyFn = unsafe extern "system" fn(u32, *const PhysicalMonitor) -> BOOL;

        let get_count: Option<GetCountFn> = GetProcAddress(
            lib,
            windows::core::s!("GetNumberOfPhysicalMonitorsFromHMONITOR"),
        )
        .map(|f| std::mem::transmute::<_, GetCountFn>(f));
        let get_monitors: Option<GetMonitorsFn> =
            GetProcAddress(lib, windows::core::s!("GetPhysicalMonitorsFromHMONITOR"))
                .map(|f| std::mem::transmute::<_, GetMonitorsFn>(f));
        let get_brightness: Option<GetBrightnessFn> =
            GetProcAddress(lib, windows::core::s!("GetMonitorBrightness"))
                .map(|f| std::mem::transmute::<_, GetBrightnessFn>(f));
        let set_brightness: Option<SetBrightnessFn> =
            GetProcAddress(lib, windows::core::s!("SetMonitorBrightness"))
                .map(|f| std::mem::transmute::<_, SetBrightnessFn>(f));
        let destroy_monitors: Option<DestroyFn> =
            GetProcAddress(lib, windows::core::s!("DestroyPhysicalMonitors"))
                .map(|f| std::mem::transmute::<_, DestroyFn>(f));

        let (Some(get_count), Some(get_monitors), Some(get_b), Some(set_b), Some(destroy)) = (
            get_count,
            get_monitors,
            get_brightness,
            set_brightness,
            destroy_monitors,
        ) else {
            let _ = FreeLibrary(lib);
            return None;
        };

        let mut count = 0u32;
        if !get_count(monitor, &mut count).as_bool() || count == 0 || count > 8 {
            let _ = FreeLibrary(lib);
            return None;
        }
        let mut monitors: Vec<PhysicalMonitor> =
            (0..count).map(|_| PhysicalMonitor::default()).collect();
        if !get_monitors(monitor, count, monitors.as_mut_ptr()).as_bool() {
            let _ = FreeLibrary(lib);
            return None;
        }
        let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
        if !get_b(monitors[0].handle, &mut min, &mut cur, &mut max).as_bool() || max <= min {
            let _ = destroy(monitors.len() as u32, monitors.as_ptr());
            let _ = FreeLibrary(lib);
            return None;
        }
        let percent = normalize_brightness(cur, min, max);
        Some((
            Backend::Ddc {
                lib,
                monitors,
                min,
                max,
                set_fn: set_b,
                destroy_fn: destroy,
            },
            percent,
        ))
    }

    unsafe fn set(&self, percent: u8) {
        match self {
            Backend::Lcd { handle, supported } => {
                let min = *supported.first().unwrap_or(&0) as u32;
                let max = *supported.last().unwrap_or(&100) as u32;
                let desired = denormalize_brightness(percent, min, max) as u8;
                let snapped = supported
                    .iter()
                    .copied()
                    .min_by_key(|&v| v.abs_diff(desired))
                    .unwrap_or(desired);
                let mut payload = DisplayBrightness {
                    display_policy: 3, // apply to both AC and DC
                    ac_brightness: snapped,
                    dc_brightness: snapped,
                };
                let mut bytes = 0u32;
                let _ = DeviceIoControl(
                    *handle,
                    IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
                    Some((&mut payload as *mut DisplayBrightness).cast()),
                    std::mem::size_of::<DisplayBrightness>() as u32,
                    None,
                    0,
                    Some(&mut bytes),
                    None,
                );
            }
            Backend::Ddc {
                monitors,
                min,
                max,
                set_fn,
                ..
            } => {
                let raw = denormalize_brightness(percent, *min, *max);
                for m in monitors {
                    let _ = set_fn(m.handle, raw);
                }
            }
        }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        unsafe {
            match self {
                Backend::Lcd { handle, .. } => {
                    let _ = CloseHandle(*handle);
                }
                Backend::Ddc {
                    lib,
                    monitors,
                    destroy_fn,
                    ..
                } => {
                    let _ = destroy_fn(monitors.len() as u32, monitors.as_ptr());
                    let _ = FreeLibrary(*lib);
                }
            }
        }
    }
}

unsafe fn run_worker(
    panel_hwnd: HWND,
    monitor: HMONITOR,
    ready_msg: u32,
    state: Arc<Mutex<BrightnessState>>,
    cmd: Arc<(Mutex<WorkerCmd>, Condvar)>,
) {
    let Some((backend, initial)) = Backend::probe(monitor) else {
        if let Ok(mut s) = state.lock() {
            *s = BrightnessState {
                available: false,
                level: 0,
            };
        }
        let _ = PostMessageW(panel_hwnd, ready_msg, WPARAM(0), LPARAM(0));
        return;
    };

    if let Ok(mut s) = state.lock() {
        *s = BrightnessState {
            available: true,
            level: initial,
        };
    }
    let _ = PostMessageW(panel_hwnd, ready_msg, WPARAM(0), LPARAM(0));

    let (lock, cv) = &*cmd;
    loop {
        let next = {
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            while guard.pending_level.is_none() && !guard.stopped {
                guard = match cv.wait(guard) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
            if guard.stopped {
                break;
            }
            guard.pending_level.take()
        };
        if let Some(level) = next {
            backend.set(level);
        }
    }
    drop(backend);
}

#[cfg(test)]
mod tests {
    use super::{denormalize_brightness, normalize_brightness};

    #[test]
    fn normalizes_and_denormalizes_brightness_ranges() {
        assert_eq!(normalize_brightness(50, 0, 100), 50);
        assert_eq!(normalize_brightness(128, 0, 255), 50);
        assert_eq!(normalize_brightness(10, 20, 80), 0);
        assert_eq!(normalize_brightness(90, 20, 80), 100);
        assert_eq!(normalize_brightness(50, 50, 50), 100);

        assert_eq!(denormalize_brightness(0, 20, 80), 20);
        assert_eq!(denormalize_brightness(50, 20, 80), 50);
        assert_eq!(denormalize_brightness(100, 20, 80), 80);
        assert_eq!(denormalize_brightness(150, 0, 255), 255);
    }
}
