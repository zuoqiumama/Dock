//! Event-driven Windows SMTC (System Media Transport Controls) adapter.
//! Runs only while the Control Center is open; zero background polling when closed.

use core::ffi::c_void;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::core::{Interface, Result};
use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::{DataReader, InputStreamOptions};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeMedianCut,
    WICDecodeMetadataCacheOnLoad, WICRect,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

const MAX_THUMBNAIL_BYTES: usize = 2 * 1024 * 1024;
const THUMB_TARGET_PX: u32 = 96;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThumbnailPixels {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaSnapshot {
    pub active: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub thumb_revision: u64,
    pub thumbnail: Option<ThumbnailPixels>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaCommand {
    TogglePlayPause,
    Next,
    Previous,
}

pub fn should_show_media(
    title: &str,
    status: GlobalSystemMediaTransportControlsSessionPlaybackStatus,
) -> bool {
    !title.trim().is_empty()
        && matches!(
            status,
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing
                | GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused
        )
}

pub struct MediaController {
    stop_event: HANDLE,
    cmd_event: HANDLE,
    cmds: Arc<Mutex<VecDeque<MediaCommand>>>,
    snapshot: Arc<Mutex<MediaSnapshot>>,
    worker: Option<JoinHandle<()>>,
}

impl MediaController {
    pub unsafe fn start(panel_hwnd: HWND, ready_msg: u32) -> Self {
        let stop_event = CreateEventW(None, true, false, None).unwrap_or_default();
        let cmd_event = CreateEventW(None, false, false, None).unwrap_or_default();
        let cmds = Arc::new(Mutex::new(VecDeque::new()));
        let snapshot = Arc::new(Mutex::new(MediaSnapshot::default()));
        if stop_event.is_invalid() || cmd_event.is_invalid() {
            if !stop_event.is_invalid() {
                let _ = CloseHandle(stop_event);
            }
            if !cmd_event.is_invalid() {
                let _ = CloseHandle(cmd_event);
            }
            return Self {
                stop_event: HANDLE::default(),
                cmd_event: HANDLE::default(),
                cmds,
                snapshot,
                worker: None,
            };
        }
        let stop_raw = stop_event.0 as isize;
        let cmd_raw = cmd_event.0 as isize;
        let hwnd_raw = panel_hwnd.0 as isize;
        let cmds_bg = Arc::clone(&cmds);
        let snap_bg = Arc::clone(&snapshot);
        let worker = std::thread::Builder::new()
            .name("cc-media".into())
            .spawn(move || {
                run_worker(
                    HWND(hwnd_raw as *mut c_void),
                    ready_msg,
                    HANDLE(stop_raw as *mut c_void),
                    HANDLE(cmd_raw as *mut c_void),
                    cmds_bg,
                    snap_bg,
                );
            })
            .ok();
        Self {
            stop_event,
            cmd_event,
            cmds,
            snapshot,
            worker,
        }
    }

    pub fn snapshot(&self) -> MediaSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn send(&self, cmd: MediaCommand) {
        if self.cmd_event.is_invalid() {
            return;
        }
        {
            let mut guard = self.cmds.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() < 8 {
                guard.push_back(cmd);
            }
        }
        unsafe {
            let _ = SetEvent(self.cmd_event);
        }
    }
}

impl Drop for MediaController {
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
            if !self.cmd_event.is_invalid() {
                let _ = CloseHandle(self.cmd_event);
                self.cmd_event = HANDLE::default();
            }
        }
    }
}

struct SessionWatch {
    session: GlobalSystemMediaTransportControlsSession,
    props_token: EventRegistrationToken,
    playback_token: EventRegistrationToken,
}

impl Drop for SessionWatch {
    fn drop(&mut self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.props_token);
        let _ = self.session.RemovePlaybackInfoChanged(self.playback_token);
    }
}

fn attach_session(
    session: &GlobalSystemMediaTransportControlsSession,
    wake_raw: isize,
) -> Option<SessionWatch> {
    let wake_a = wake_raw;
    let props_token = session
        .MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            unsafe {
                let _ = SetEvent(HANDLE(wake_a as *mut c_void));
            }
            Ok(())
        }))
        .ok()?;
    let wake_b = wake_raw;
    let playback_token = match session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
        unsafe {
            let _ = SetEvent(HANDLE(wake_b as *mut c_void));
        }
        Ok(())
    })) {
        Ok(tok) => tok,
        Err(_) => {
            let _ = session.RemoveMediaPropertiesChanged(props_token);
            return None;
        }
    };
    Some(SessionWatch {
        session: session.clone(),
        props_token,
        playback_token,
    })
}

fn decode_thumbnail_bytes(wic: &IWICImagingFactory, encoded: &[u8]) -> Option<ThumbnailPixels> {
    if encoded.is_empty() || encoded.len() > MAX_THUMBNAIL_BYTES {
        return None;
    }
    unsafe {
        let stream = wic.CreateStream().ok()?;
        stream.InitializeFromMemory(encoded).ok()?;
        let decoder = wic
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let scale = (THUMB_TARGET_PX as f64 / w as f64)
            .min(THUMB_TARGET_PX as f64 / h as f64)
            .min(1.0);
        let target_w = ((w as f64 * scale).round() as u32).max(1);
        let target_h = ((h as f64 * scale).round() as u32).max(1);
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(&frame, target_w, target_h, WICBitmapInterpolationModeFant)
            .ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeMedianCut,
        )
        .ok()?;
        let stride = target_w * 4;
        let mut bgra = vec![0u8; (stride * target_h) as usize];
        let rc = WICRect {
            X: 0,
            Y: 0,
            Width: target_w as i32,
            Height: target_h as i32,
        };
        conv.CopyPixels(&rc, stride, &mut bgra).ok()?;
        Some(ThumbnailPixels {
            width: target_w,
            height: target_h,
            bgra,
        })
    }
}

fn read_thumbnail_bytes(
    session_props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties,
) -> Option<Vec<u8>> {
    let thumb_ref = session_props.Thumbnail().ok()?;
    let stream = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > MAX_THUMBNAIL_BYTES as u64 {
        return None;
    }
    let count = size as u32;
    let buf = windows::Storage::Streams::Buffer::Create(count).ok()?;
    let ibuf: windows::Storage::Streams::IBuffer = buf.cast().ok()?;
    let read_buf = stream
        .ReadAsync(&ibuf, count, InputStreamOptions::None)
        .ok()?
        .get()
        .ok()?;
    let len = read_buf.Length().ok()? as usize;
    if len == 0 || len > MAX_THUMBNAIL_BYTES {
        return None;
    }
    let reader = DataReader::FromBuffer(&read_buf).ok()?;
    let mut bytes = vec![0u8; len];
    reader.ReadBytes(&mut bytes).ok()?;
    Some(bytes)
}

fn read_session(
    session: &GlobalSystemMediaTransportControlsSession,
    wic: Option<&IWICImagingFactory>,
    prev_track: &(String, String),
    prev_thumb: Option<&ThumbnailPixels>,
    prev_rev: u64,
) -> MediaSnapshot {
    let playback = session
        .GetPlaybackInfo()
        .and_then(|info| info.PlaybackStatus())
        .unwrap_or(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed);
    let Ok(props) = session.TryGetMediaPropertiesAsync().and_then(|op| op.get()) else {
        return MediaSnapshot {
            thumb_revision: prev_rev,
            ..MediaSnapshot::default()
        };
    };
    let title = props
        .Title()
        .map(|s| s.to_string_lossy().trim().to_string())
        .unwrap_or_default();
    let artist = props
        .Artist()
        .map(|s| s.to_string_lossy().trim().to_string())
        .unwrap_or_default();
    if !should_show_media(&title, playback) {
        return MediaSnapshot {
            thumb_revision: prev_rev,
            ..MediaSnapshot::default()
        };
    }
    let playing = playback == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    let same_track = prev_track.0 == title && prev_track.1 == artist;
    let (thumbnail, thumb_revision) = if same_track && prev_thumb.is_some() {
        (prev_thumb.cloned(), prev_rev)
    } else {
        let decoded = wic.and_then(|factory| {
            read_thumbnail_bytes(&props).and_then(|b| decode_thumbnail_bytes(factory, &b))
        });
        let next_rev = if decoded.as_ref() != prev_thumb {
            prev_rev.wrapping_add(1)
        } else {
            prev_rev
        };
        (decoded, next_rev)
    };
    MediaSnapshot {
        active: true,
        playing,
        title,
        artist,
        thumb_revision,
        thumbnail,
    }
}

fn run_worker(
    panel_hwnd: HWND,
    ready_msg: u32,
    stop_event: HANDLE,
    cmd_event: HANDLE,
    cmds: Arc<Mutex<VecDeque<MediaCommand>>>,
    snapshot: Arc<Mutex<MediaSnapshot>>,
) {
    unsafe {
        if RoInitialize(RO_INIT_MULTITHREADED).is_err() {
            return;
        }
    }
    let _ = run_worker_inner(panel_hwnd, ready_msg, stop_event, cmd_event, cmds, snapshot);
    unsafe {
        RoUninitialize();
    }
}

fn run_worker_inner(
    panel_hwnd: HWND,
    ready_msg: u32,
    stop_event: HANDLE,
    cmd_event: HANDLE,
    cmds: Arc<Mutex<VecDeque<MediaCommand>>>,
    snapshot: Arc<Mutex<MediaSnapshot>>,
) -> Result<()> {
    let wake_event = unsafe { CreateEventW(None, false, false, None)? };
    let wake_raw = wake_event.0 as isize;
    let wic: Option<IWICImagingFactory> =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.get()?;
    let mgr_token = manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        unsafe {
            let _ = SetEvent(HANDLE(wake_raw as *mut c_void));
        }
        Ok(())
    }))?;

    let mut current_session: Option<GlobalSystemMediaTransportControlsSession> = None;
    let mut watch: Option<SessionWatch> = None;
    let mut prev_track = (String::new(), String::new());
    let mut prev_rev = 0u64;

    let handles = [stop_event, wake_event, cmd_event];
    let mut initial = true;
    loop {
        if initial {
            initial = false;
        } else {
            let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            if wait == WAIT_OBJECT_0 {
                break;
            }
            if wait.0 == WAIT_OBJECT_0.0 + 2 {
                let queued: Vec<MediaCommand> = {
                    let mut guard = cmds.lock().unwrap_or_else(|e| e.into_inner());
                    guard.drain(..).collect()
                };
                if let Some(session) = current_session.as_ref() {
                    for cmd in queued {
                        let _ = match cmd {
                            MediaCommand::TogglePlayPause => {
                                session.TryTogglePlayPauseAsync().and_then(|op| op.get())
                            }
                            MediaCommand::Next => {
                                session.TrySkipNextAsync().and_then(|op| op.get())
                            }
                            MediaCommand::Previous => {
                                session.TrySkipPreviousAsync().and_then(|op| op.get())
                            }
                        };
                    }
                }
                continue;
            }
            if wait.0 != WAIT_OBJECT_0.0 + 1 {
                break;
            }
        }

        let next_session = manager.GetCurrentSession().ok();
        let session_changed = match (&current_session, &next_session) {
            (None, None) => false,
            (Some(a), Some(b)) => a.SourceAppUserModelId().ok() != b.SourceAppUserModelId().ok(),
            _ => true,
        };
        if session_changed {
            watch = None;
            current_session = next_session;
            if let Some(session) = current_session.as_ref() {
                watch = attach_session(session, wake_raw);
            }
        }

        let next_snap = {
            let prev_guard = snapshot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(session) = current_session.as_ref() {
                read_session(
                    session,
                    wic.as_ref(),
                    &prev_track,
                    prev_guard.thumbnail.as_ref(),
                    prev_rev,
                )
            } else {
                MediaSnapshot {
                    thumb_revision: prev_rev,
                    ..MediaSnapshot::default()
                }
            }
        };
        prev_track = (next_snap.title.clone(), next_snap.artist.clone());
        prev_rev = next_snap.thumb_revision;

        let changed = {
            let mut guard = snapshot.lock().unwrap_or_else(|e| e.into_inner());
            if *guard != next_snap {
                *guard = next_snap;
                true
            } else {
                false
            }
        };
        if changed && !panel_hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(panel_hwnd, ready_msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    drop(watch);
    let _ = manager.RemoveCurrentSessionChanged(mgr_token);
    unsafe {
        let _ = CloseHandle(wake_event);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_visibility_requires_non_empty_title_and_playing_or_paused() {
        use GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status;
        assert!(should_show_media("Bohemian Rhapsody", Status::Playing));
        assert!(should_show_media("Bohemian Rhapsody", Status::Paused));
        assert!(!should_show_media("   ", Status::Playing));
        assert!(!should_show_media("Bohemian Rhapsody", Status::Stopped));
        assert!(!should_show_media("Bohemian Rhapsody", Status::Closed));
    }
}
