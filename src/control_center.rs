//! The macOS-inspired Control Center: a GPU-composited frosted card summoned by
//! the dock's Control button. It keeps common controls in-process (volume, brightness,
//! audio devices, Wi-Fi, Bluetooth, input methods, Focus/DND, desktop cleanliness,
//! mic mute, screenshot, display projection, power actions) and hands credential/deep
//! OS flows to Settings when needed.

use core::ffi::c_void;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::core::*;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_BACK, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::brightness::{BrightnessControl, BrightnessState};
use crate::glass::Glass;
use crate::launch_anim::panel::{transition_from, CLOSE_ANIM_SECS};
use crate::launch_anim::{PanelGenie, GENIE_DURATION};
use crate::media::{MediaCommand, MediaController, MediaSnapshot};
use crate::panel_chrome::{
    color_alpha, draw_badge_circle, draw_glass_shell, draw_hairline, draw_macos_slider,
    draw_module_card, fill_round, rect, rgba, stroke_round,
};
use crate::sysctl::{self, AudioControl};
use crate::system_status::{StatusDotKind, SystemStatus};
use crate::theme::PanelPalette;

pub(crate) const WM_CC_BRIGHTNESS_READY: u32 = WM_APP + 0x62;
pub(crate) const WM_CC_MEDIA_READY: u32 = WM_APP + 0x63;

// --- layout, in logical px @96dpi (multiplied by dpi for device px) ---
const PANEL_W: f32 = 356.0;
const PANEL_H: f32 = 352.0;
const MAX_PANEL_H: f32 = 560.0;
const PANEL_BATTERY_H: f32 = 298.0;
const WORK_MARGIN: f32 = 8.0;
const PAD: f32 = 14.0;
const BOTTOM_PAD: f32 = 12.0;
const HEADER_TOP: f32 = 10.0;
const HEADER_H: f32 = 30.0;
const ALERT_H: f32 = 28.0;
const ALERT_GAP: f32 = 8.0;
const BENTO_GAP: f32 = 8.0;
const BENTO_H: f32 = 132.0;
const BENTO_ROW_H: f32 = 44.0;
const DND_H: f32 = 62.0;
const MINI_CARD_H: f32 = 62.0;
const SLIDER_CARD_H: f32 = 58.0;
const UTIL_TILE_H: f32 = 58.0;
const MEDIA_CARD_H: f32 = 58.0;
const STATUS_H: f32 = 26.0;
const STATUS_VALUE_FONT_SIZE: f32 = crate::panel_chrome::FONT_CAPTION;
const CLOCK_TEXT_INSET: f32 = 8.0;
const SECTION_H: f32 = 22.0;
const ROW_H: f32 = 44.0;
const ROW_GAP: f32 = 2.0;
const CONTENT_TOP: f32 = 50.0;
const AUDIO_SECTION_GAP: f32 = 9.0;
const AUDIO_SETTINGS_GAP: f32 = 12.0;
const AUDIO_MAX_ROWS: usize = 3;
const NETWORK_MAX_ROWS: usize = 5;
const BLUETOOTH_MAX_ROWS: usize = 5;
const INPUT_MAX_ROWS: usize = 5;
const LIST_GAP: f32 = 10.0;
const ANIM_SECS: f32 = 0.13;
const WIFI_REFRESH_TIMER: usize = 2;
const WIFI_REFRESH_INTERVAL_MS: u32 = 450;
const WIFI_REFRESH_TICKS: u8 = 8;
/// Ignore a re-open that lands right after a click-away close (avoids flicker when
/// the Control button is clicked to dismiss).
const REOPEN_GUARD_MS: u32 = 220;

const BUTTON_LABELS: [&str; 3] = ["Wi-Fi", "蓝牙", "输入法"];

static PANEL_HWND: AtomicIsize = AtomicIsize::new(0);
static CLICK_AWAY_CLOSED_TICK: AtomicU32 = AtomicU32::new(0);
static RENDER_ERROR_POSTED: AtomicBool = AtomicBool::new(false);

pub fn owns_window(hwnd: HWND) -> bool {
    PANEL_HWND.load(Ordering::Relaxed) == hwnd.0 as isize && unsafe { IsWindow(hwnd).as_bool() }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PanelView {
    Main,
    Audio,
    Battery,
    Network,
    Bluetooth,
    Input,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeepAwakeStatus {
    pub mode: sysctl::KeepAwakeMode,
    pub active: bool,
    pub running_agents: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DragTarget {
    Volume,
    Brightness,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PanelAction {
    None,
    OpenSystemAlert,
    ToggleMute,
    StartVolumeDrag,
    StartBrightnessDrag,
    ShowAudioPanel,
    ShowNetworkPanel,
    ShowBluetoothPanel,
    ShowInputPanel,
    ToggleSystemTheme,
    ToggleDoNotDisturb,
    ToggleDesktopIcons,
    CycleKeepAwake,
    ToggleMicMute,
    OpenScreenshot,
    OpenDisplayProject,
    OpenDockSettings,
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    ShowBatteryPanel,
    LockScreen,
    TurnOffDisplay,
    RefreshWifi,
    RefreshBluetooth,
    ConnectWifi {
        index: usize,
    },
    SelectWifiForPassword {
        index: usize,
    },
    FocusWifiPassword,
    ConnectSelectedWifi,
    OpenBluetoothDevice {
        index: usize,
    },
    SelectInputMethod {
        index: usize,
    },
    CycleInputMethod,
    OpenDateTimeSettings,
    OpenNetworkSettings,
    OpenBluetoothSettings,
    OpenInputSettings,
    BackToMain,
    OpenSoundSettings,
    OpenBatterySaverSettings,
    OpenPowerSettings,
    SelectAudioDevice {
        flow: sysctl::AudioFlow,
        index: usize,
    },
}

struct Panel {
    owner: HWND,
    palette: PanelPalette,
    glass: Glass,
    brush: ID2D1SolidColorBrush,
    icons: IDWriteTextFormat,
    badge_icons: IDWriteTextFormat,
    title: IDWriteTextFormat,
    label: IDWriteTextFormat,
    small: IDWriteTextFormat,
    micro: IDWriteTextFormat,
    status_right: IDWriteTextFormat,
    centered: IDWriteTextFormat,
    view: PanelView,
    audio: Option<AudioControl>,
    audio_devices: sysctl::AudioDevices,
    wifi_networks: sysctl::WifiNetworks,
    wifi_summary: sysctl::WifiSummary,
    bluetooth_devices: sysctl::BluetoothDevices,
    input_methods: sysctl::InputMethods,
    selected_wifi: Option<usize>,
    wifi_password: String,
    wifi_password_active: bool,
    wifi_message: Option<String>,
    wifi_pending_refreshes: u8,
    bluetooth_message: Option<String>,
    input_message: Option<String>,
    vol_level: f32,
    vol_muted: bool,
    mic_muted: Option<bool>,
    brightness: Option<BrightnessControl>,
    brightness_state: BrightnessState,
    media: Option<MediaController>,
    media_state: MediaSnapshot,
    media_bitmap: Option<ID2D1Bitmap1>,
    media_bitmap_rev: u64,
    system_light: bool,
    do_not_disturb: bool,
    hide_desktop_icons: bool,
    system_status: SystemStatus,
    keep_awake: KeepAwakeStatus,
    battery: sysctl::Battery,
    clock: (String, String),
    dpi: f32,
    width: f32,
    height: f32,
    anchor_bottom: i32,
    hovered: PanelAction,
    drag_target: Option<DragTarget>,
    reduced_motion: bool,
    genie: PanelGenie,
    animate_visibility: bool,
    closing: bool,
    collapse_from: f32,
    animating: bool,
    presented_view_offset: Cell<f32>,
    presented_frosted: Cell<bool>,
    anim_start: Instant,
    view_anim_start: Instant,
    view_direction: f32,
}

struct Layout {
    alert_banner: Option<D2D_RECT_F>,
    connectivity_card: D2D_RECT_F,
    buttons: [D2D_RECT_F; 3],
    dnd_button: D2D_RECT_F,
    theme_button: D2D_RECT_F,
    desktop_button: D2D_RECT_F,
    bright_card: Option<D2D_RECT_F>,
    bright_glyph: Option<D2D_RECT_F>,
    bright_row: Option<D2D_RECT_F>,
    bright_bar: Option<D2D_RECT_F>,
    bright_value: Option<D2D_RECT_F>,
    sound_card: D2D_RECT_F,
    audio_button: D2D_RECT_F,
    vol_glyph: D2D_RECT_F,
    vol_row: D2D_RECT_F,
    vol_bar: D2D_RECT_F,
    vol_value: D2D_RECT_F,
    util_buttons: [D2D_RECT_F; 4],
    media_card: Option<D2D_RECT_F>,
    media_prev: Option<D2D_RECT_F>,
    media_play: Option<D2D_RECT_F>,
    media_next: Option<D2D_RECT_F>,
    status: D2D_RECT_F,
    battery_status: D2D_RECT_F,
    clock_status: D2D_RECT_F,
    clock_text: D2D_RECT_F,
    settings_button: D2D_RECT_F,
    back: D2D_RECT_F,
    battery_summary: D2D_RECT_F,
    power_lock: D2D_RECT_F,
    power_display_off: D2D_RECT_F,
    battery_saver: D2D_RECT_F,
    power_settings: D2D_RECT_F,
}

struct AudioPanelLayout {
    output_title: D2D_RECT_F,
    output_rows: Vec<D2D_RECT_F>,
    input_title: D2D_RECT_F,
    input_rows: Vec<D2D_RECT_F>,
    sound_settings: D2D_RECT_F,
}

struct NetworkPanelLayout {
    rows: Vec<D2D_RECT_F>,
    password: D2D_RECT_F,
    password_label: D2D_RECT_F,
    connect: D2D_RECT_F,
    refresh: D2D_RECT_F,
    status: D2D_RECT_F,
    network_settings: D2D_RECT_F,
}

struct BluetoothPanelLayout {
    rows: Vec<D2D_RECT_F>,
    refresh: D2D_RECT_F,
    status: D2D_RECT_F,
    bluetooth_settings: D2D_RECT_F,
}

struct InputPanelLayout {
    rows: Vec<D2D_RECT_F>,
    status: D2D_RECT_F,
    system_switch: D2D_RECT_F,
    input_settings: D2D_RECT_F,
}

fn in_rect(rc: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
fn panel_size(view: PanelView, dpi: f32) -> (f32, f32) {
    let h = match view {
        PanelView::Main => PANEL_H,
        PanelView::Audio => audio_panel_height(&sysctl::AudioDevices::default()),
        PanelView::Battery => PANEL_BATTERY_H,
        PanelView::Network => network_panel_height(&sysctl::WifiNetworks::default()),
        PanelView::Bluetooth => bluetooth_panel_height(&sysctl::BluetoothDevices::default()),
        PanelView::Input => input_panel_height(&sysctl::InputMethods::default()),
    };
    (PANEL_W * dpi, h * dpi)
}

fn panel_scale(native_dpi: f32, work_width: i32, work_height: i32) -> f32 {
    native_dpi
        .min(work_width.max(1) as f32 / (PANEL_W + WORK_MARGIN * 2.0))
        .min(work_height.max(1) as f32 / (MAX_PANEL_H + WORK_MARGIN * 2.0))
}

fn panel_size_for_view(
    view: PanelView,
    dpi: f32,
    audio_devices: &sysctl::AudioDevices,
    wifi_networks: &sysctl::WifiNetworks,
    selected_wifi: Option<usize>,
    bluetooth_devices: &sysctl::BluetoothDevices,
    input_methods: &sysctl::InputMethods,
) -> (f32, f32) {
    let h = match view {
        PanelView::Main => PANEL_H,
        PanelView::Audio => audio_panel_height(audio_devices),
        PanelView::Battery => PANEL_BATTERY_H,
        PanelView::Network => network_panel_height_for_selection(wifi_networks, selected_wifi),
        PanelView::Bluetooth => bluetooth_panel_height(bluetooth_devices),
        PanelView::Input => input_panel_height(input_methods),
    };
    (PANEL_W * dpi, h * dpi)
}

fn main_panel_height(has_alert: bool, has_brightness: bool, has_media: bool) -> f32 {
    PANEL_H
        + if has_alert { ALERT_H + ALERT_GAP } else { 0.0 }
        + if has_brightness {
            SLIDER_CARD_H + BENTO_GAP
        } else {
            0.0
        }
        + if has_media {
            MEDIA_CARD_H + BENTO_GAP
        } else {
            0.0
        }
}

fn slider_card_parts(
    card: D2D_RECT_F,
    dpi: f32,
    has_mute_btn: bool,
) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
    let s = |v: f32| v * dpi;
    let bar_top = card.bottom - s(30.0);
    let bar_bottom = card.bottom - s(8.0);
    let value = rect(
        card.right - s(46.0),
        card.top + s(6.0),
        card.right - s(10.0),
        card.top + s(24.0),
    );
    let glyph = if has_mute_btn {
        rect(card.left + s(9.0), bar_top, card.left + s(35.0), bar_bottom)
    } else {
        rect(
            card.left + s(10.0),
            bar_top,
            card.left + s(32.0),
            bar_bottom,
        )
    };
    let bar = rect(
        glyph.right + s(4.0),
        bar_top,
        card.right - s(10.0),
        bar_bottom,
    );
    let row = rect(
        glyph.right,
        bar_top - s(2.0),
        card.right - s(6.0),
        bar_bottom + s(2.0),
    );
    (glyph, row, bar, value)
}

#[cfg(test)]
fn layout(width: f32, height: f32, dpi: f32) -> Layout {
    main_layout_for(width, height, dpi, false, false, false)
}

fn main_layout_for_panel(panel: &Panel) -> Layout {
    main_layout_for(
        panel.width,
        panel.height,
        panel.dpi,
        panel.system_status.is_active(),
        panel.brightness_state.available,
        panel.media_state.active,
    )
}

fn main_layout_for(
    width: f32,
    height: f32,
    dpi: f32,
    has_alert: bool,
    has_brightness: bool,
    has_media: bool,
) -> Layout {
    let s = |v: f32| v * dpi;
    let cl = s(PAD);
    let cr = width - s(PAD);
    let content_w = cr - cl;
    let mut y = s(HEADER_TOP + HEADER_H);

    let alert_banner = if has_alert {
        let rc = rect(cl, y, cr, y + s(ALERT_H));
        y = rc.bottom + s(ALERT_GAP);
        Some(rc)
    } else {
        None
    };

    let gap = s(BENTO_GAP);
    let left_w = ((content_w - gap) * 0.49).round();
    let connectivity_card = rect(cl, y, cl + left_w, y + s(BENTO_H));
    let buttons = [0usize, 1, 2].map(|i| {
        let row_top = connectivity_card.top + i as f32 * s(BENTO_ROW_H);
        rect(
            connectivity_card.left,
            row_top,
            connectivity_card.right,
            row_top + s(BENTO_ROW_H),
        )
    });

    let right_l = connectivity_card.right + gap;
    let right_w = cr - right_l;
    let dnd_button = rect(right_l, y, cr, y + s(DND_H));
    let mini_top = dnd_button.bottom + gap;
    let mini_w = (right_w - gap) * 0.5;
    let theme_button = rect(
        right_l,
        mini_top,
        right_l + mini_w,
        mini_top + s(MINI_CARD_H),
    );
    let desktop_button = rect(
        theme_button.right + gap,
        mini_top,
        cr,
        mini_top + s(MINI_CARD_H),
    );
    y = connectivity_card.bottom;

    let (bright_card, bright_glyph, bright_row, bright_bar, bright_value) = if has_brightness {
        let top = y + gap;
        let card = rect(cl, top, cr, top + s(SLIDER_CARD_H));
        let (g, r, b, v) = slider_card_parts(card, dpi, false);
        y = card.bottom;
        (Some(card), Some(g), Some(r), Some(b), Some(v))
    } else {
        (None, None, None, None, None)
    };

    let sound_top = y + gap;
    let sound_card = rect(cl, sound_top, cr, sound_top + s(SLIDER_CARD_H));
    let (vol_glyph, vol_row, vol_bar, vol_value) = slider_card_parts(sound_card, dpi, true);
    let audio_button = rect(
        sound_card.left + s(48.0),
        sound_card.top + s(4.0),
        vol_value.left - s(4.0),
        sound_card.top + s(26.0),
    );
    y = sound_card.bottom + gap;

    let util_w = (content_w - 3.0 * gap) / 4.0;
    let util_buttons = [0usize, 1, 2, 3].map(|i| {
        let left = cl + i as f32 * (util_w + gap);
        rect(left, y, left + util_w, y + s(UTIL_TILE_H))
    });
    y = util_buttons[0].bottom;

    let (media_card, media_prev, media_play, media_next) = if has_media {
        let top = y + gap;
        let card = rect(cl, top, cr, top + s(MEDIA_CARD_H));
        let btn_sz = s(28.0);
        let btn_y = (card.top + card.bottom - btn_sz) * 0.5;
        let next_r = card.right - s(8.0);
        let next = rect(next_r - btn_sz, btn_y, next_r, btn_y + btn_sz);
        let play = rect(
            next.left - s(2.0) - btn_sz,
            btn_y,
            next.left - s(2.0),
            btn_y + btn_sz,
        );
        let prev = rect(
            play.left - s(2.0) - btn_sz,
            btn_y,
            play.left - s(2.0),
            btn_y + btn_sz,
        );
        (Some(card), Some(prev), Some(play), Some(next))
    } else {
        (None, None, None, None)
    };

    let stop = height - s(BOTTOM_PAD) - s(STATUS_H);
    let status = rect(cl, stop, cr, stop + s(STATUS_H));
    let gear_sz = s(STATUS_H);
    let settings_button = rect(cr - gear_sz, stop, cr, stop + gear_sz);
    let clock_right = settings_button.left - s(4.0);
    let clock_w = s(112.0).min((clock_right - status.left).max(0.0));
    let clock_status = rect(clock_right - clock_w, stop, clock_right, stop + gear_sz);
    let clock_text = rect(
        clock_status.left + s(CLOCK_TEXT_INSET),
        clock_status.top,
        clock_status.right - s(CLOCK_TEXT_INSET),
        clock_status.bottom,
    );
    let battery_status = rect(
        status.left,
        stop,
        (clock_status.left - s(6.0)).max(status.left),
        stop + gear_sz,
    );

    let back = rect(cl, s(HEADER_TOP), cl + s(30.0), s(HEADER_TOP) + s(HEADER_H));
    let battery_summary = rect(cl, s(CONTENT_TOP), cr, s(CONTENT_TOP + ROW_H));
    let p_top = battery_summary.bottom + s(10.0);
    let power_lock = rect(cl, p_top, cr, p_top + s(ROW_H));
    let power_display_off = rect(
        cl,
        power_lock.bottom + s(ROW_GAP),
        cr,
        power_lock.bottom + s(ROW_GAP + ROW_H),
    );
    let battery_saver = rect(
        cl,
        power_display_off.bottom + s(ROW_GAP),
        cr,
        power_display_off.bottom + s(ROW_GAP + ROW_H),
    );
    let power_settings = rect(
        cl,
        battery_saver.bottom + s(ROW_GAP),
        cr,
        battery_saver.bottom + s(ROW_GAP + ROW_H),
    );
    Layout {
        alert_banner,
        connectivity_card,
        buttons,
        dnd_button,
        theme_button,
        desktop_button,
        bright_card,
        bright_glyph,
        bright_row,
        bright_bar,
        bright_value,
        sound_card,
        audio_button,
        vol_glyph,
        vol_row,
        vol_bar,
        vol_value,
        util_buttons,
        media_card,
        media_prev,
        media_play,
        media_next,
        status,
        battery_status,
        clock_status,
        clock_text,
        settings_button,
        back,
        battery_summary,
        power_lock,
        power_display_off,
        battery_saver,
        power_settings,
    }
}

fn view_switch_initial_animation_elapsed_secs() -> f32 {
    0.0
}

fn panel_view_depth(view: PanelView) -> i32 {
    match view {
        PanelView::Main => 0,
        PanelView::Audio
        | PanelView::Battery
        | PanelView::Network
        | PanelView::Bluetooth
        | PanelView::Input => 1,
    }
}

fn view_switch_direction(from: PanelView, to: PanelView) -> f32 {
    match panel_view_depth(to).cmp(&panel_view_depth(from)) {
        std::cmp::Ordering::Greater => 1.0,
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.45,
    }
}

fn view_content_alpha(elapsed_secs: f32) -> f32 {
    smoothstep(elapsed_secs / ANIM_SECS)
}

fn view_content_offset_y(elapsed_secs: f32, direction: f32, dpi: f32) -> f32 {
    (1.0 - view_content_alpha(elapsed_secs)) * 8.0 * direction * dpi
}

fn click_away_targets_dock(inactive: bool, owner: HWND, next: HWND) -> bool {
    inactive && !owner.is_invalid() && next == owner
}

fn suppress_dock_toggle(closed_tick: u32, now: u32) -> bool {
    closed_tick != 0 && now.wrapping_sub(closed_tick) < REOPEN_GUARD_MS
}

fn visible_audio_row_count(count: usize) -> usize {
    count.clamp(1, AUDIO_MAX_ROWS)
}

fn audio_row_rect(top: f32, width: f32, dpi: f32) -> D2D_RECT_F {
    rect(PAD * dpi, top, width - PAD * dpi, top + ROW_H * dpi)
}

fn list_rows(start_top: f32, count: usize, width: f32, dpi: f32) -> Vec<D2D_RECT_F> {
    (0..count)
        .map(|index| {
            audio_row_rect(
                start_top + index as f32 * (ROW_H + ROW_GAP) * dpi,
                width,
                dpi,
            )
        })
        .collect()
}

fn rows_bottom(rows: &[D2D_RECT_F]) -> f32 {
    rows.last().map(|row| row.bottom).unwrap_or(0.0)
}

fn audio_panel_layout(devices: &sysctl::AudioDevices, width: f32, dpi: f32) -> AudioPanelLayout {
    let content_top = CONTENT_TOP * dpi;
    let section_h = SECTION_H * dpi;
    let section_gap = AUDIO_SECTION_GAP * dpi;
    let settings_gap = AUDIO_SETTINGS_GAP * dpi;

    let output_title = rect(
        PAD * dpi,
        content_top,
        width - PAD * dpi,
        content_top + section_h,
    );
    let output_rows = list_rows(
        output_title.bottom,
        visible_audio_row_count(devices.outputs.len()),
        width,
        dpi,
    );
    let input_title_top = rows_bottom(&output_rows) + section_gap;
    let input_title = rect(
        PAD * dpi,
        input_title_top,
        width - PAD * dpi,
        input_title_top + section_h,
    );
    let input_rows = list_rows(
        input_title.bottom,
        visible_audio_row_count(devices.inputs.len()),
        width,
        dpi,
    );
    let settings_top = rows_bottom(&input_rows) + settings_gap;
    let sound_settings = audio_row_rect(settings_top, width, dpi);

    AudioPanelLayout {
        output_title,
        output_rows,
        input_title,
        input_rows,
        sound_settings,
    }
}

fn audio_panel_height(devices: &sysctl::AudioDevices) -> f32 {
    let layout = audio_panel_layout(devices, PANEL_W, 1.0);
    layout.sound_settings.bottom + PAD
}

fn visible_network_row_count(networks: &sysctl::WifiNetworks) -> usize {
    if networks.networks.is_empty() {
        1
    } else {
        networks.networks.len().min(NETWORK_MAX_ROWS)
    }
}

#[cfg(test)]
fn network_panel_layout(
    networks: &sysctl::WifiNetworks,
    width: f32,
    dpi: f32,
) -> NetworkPanelLayout {
    network_panel_layout_for_selection(networks, None, width, dpi)
}

fn network_panel_layout_for_selection(
    networks: &sysctl::WifiNetworks,
    selected: Option<usize>,
    width: f32,
    dpi: f32,
) -> NetworkPanelLayout {
    let s = |v: f32| v * dpi;
    let rows = list_rows(
        s(CONTENT_TOP + SECTION_H),
        visible_network_row_count(networks),
        width,
        dpi,
    );
    let mut top = rows_bottom(&rows) + s(LIST_GAP);
    let mut password = D2D_RECT_F::default();
    let mut password_label = D2D_RECT_F::default();
    let mut connect = D2D_RECT_F::default();

    if selected.is_some() {
        let right = width - s(PAD);
        password_label = rect(s(PAD + 2.0), top, right, top + s(19.0));
        let entry_top = password_label.bottom + s(2.0);
        connect = rect(right - s(60.0), entry_top, right, entry_top + s(32.0));
        password = rect(s(PAD), entry_top, connect.left - s(6.0), connect.bottom);
        top = connect.bottom + s(5.0);
    }

    let status = rect(PAD * dpi, top, width - PAD * dpi, top + STATUS_H * dpi);
    top = status.bottom + ROW_GAP * dpi;
    let network_settings = audio_row_rect(top, width, dpi);
    let refresh = header_refresh_rect(width, dpi);

    NetworkPanelLayout {
        rows,
        password,
        password_label,
        connect,
        refresh,
        status,
        network_settings,
    }
}

#[cfg(test)]
fn network_panel_height(networks: &sysctl::WifiNetworks) -> f32 {
    network_panel_height_for_selection(networks, None)
}

fn network_panel_height_for_selection(
    networks: &sysctl::WifiNetworks,
    selected: Option<usize>,
) -> f32 {
    let layout = network_panel_layout_for_selection(networks, selected, PANEL_W, 1.0);
    layout.network_settings.bottom + PAD
}

fn masked_password(password: &str) -> String {
    "\u{2022}".repeat(password.chars().count())
}

fn simple_visible_row_count(count: usize, max_rows: usize) -> usize {
    if count == 0 {
        1
    } else {
        count.min(max_rows)
    }
}

fn header_refresh_rect(width: f32, dpi: f32) -> D2D_RECT_F {
    rect(
        width - (PAD + 68.0) * dpi,
        HEADER_TOP * dpi,
        width - PAD * dpi,
        (HEADER_TOP + HEADER_H) * dpi,
    )
}

fn bluetooth_panel_layout(
    devices: &sysctl::BluetoothDevices,
    width: f32,
    dpi: f32,
) -> BluetoothPanelLayout {
    let rows = list_rows(
        (CONTENT_TOP + SECTION_H) * dpi,
        simple_visible_row_count(devices.devices.len(), BLUETOOTH_MAX_ROWS),
        width,
        dpi,
    );
    let mut top = rows_bottom(&rows) + LIST_GAP * dpi;
    let status = rect(PAD * dpi, top, width - PAD * dpi, top + STATUS_H * dpi);
    top = status.bottom + ROW_GAP * dpi;
    let bluetooth_settings = audio_row_rect(top, width, dpi);

    BluetoothPanelLayout {
        rows,
        refresh: header_refresh_rect(width, dpi),
        status,
        bluetooth_settings,
    }
}

fn bluetooth_panel_height(devices: &sysctl::BluetoothDevices) -> f32 {
    let layout = bluetooth_panel_layout(devices, PANEL_W, 1.0);
    layout.bluetooth_settings.bottom + PAD
}

fn input_panel_layout(methods: &sysctl::InputMethods, width: f32, dpi: f32) -> InputPanelLayout {
    let rows = list_rows(
        (CONTENT_TOP + SECTION_H) * dpi,
        simple_visible_row_count(methods.methods.len(), INPUT_MAX_ROWS),
        width,
        dpi,
    );
    let mut top = rows_bottom(&rows) + LIST_GAP * dpi;
    let status = rect(PAD * dpi, top, width - PAD * dpi, top + STATUS_H * dpi);
    top = status.bottom + ROW_GAP * dpi;
    let system_switch = audio_row_rect(top, width, dpi);
    top = system_switch.bottom + ROW_GAP * dpi;
    let input_settings = audio_row_rect(top, width, dpi);

    InputPanelLayout {
        rows,
        status,
        system_switch,
        input_settings,
    }
}

fn input_panel_height(methods: &sysctl::InputMethods) -> f32 {
    let layout = input_panel_layout(methods, PANEL_W, 1.0);
    layout.input_settings.bottom + PAD
}

fn main_action_at(lay: &Layout, x: f32, y: f32) -> PanelAction {
    if lay.alert_banner.is_some_and(|rc| in_rect(&rc, x, y)) {
        return PanelAction::OpenSystemAlert;
    }
    for (i, rc) in lay.buttons.iter().enumerate() {
        if in_rect(rc, x, y) {
            return match i {
                0 => PanelAction::ShowNetworkPanel,
                1 => PanelAction::ShowBluetoothPanel,
                _ => PanelAction::ShowInputPanel,
            };
        }
    }
    if in_rect(&lay.dnd_button, x, y) {
        return PanelAction::ToggleDoNotDisturb;
    }
    if in_rect(&lay.theme_button, x, y) {
        return PanelAction::ToggleSystemTheme;
    }
    if in_rect(&lay.desktop_button, x, y) {
        return PanelAction::ToggleDesktopIcons;
    }
    if lay.bright_row.is_some_and(|rc| in_rect(&rc, x, y)) {
        return PanelAction::StartBrightnessDrag;
    }
    if in_rect(&lay.vol_glyph, x, y) {
        return PanelAction::ToggleMute;
    }
    if in_rect(&lay.vol_row, x, y) {
        return PanelAction::StartVolumeDrag;
    }
    if in_rect(&lay.audio_button, x, y) || in_rect(&lay.sound_card, x, y) {
        return PanelAction::ShowAudioPanel;
    }
    for (i, rc) in lay.util_buttons.iter().enumerate() {
        if in_rect(rc, x, y) {
            return match i {
                0 => PanelAction::CycleKeepAwake,
                1 => PanelAction::ToggleMicMute,
                2 => PanelAction::OpenScreenshot,
                _ => PanelAction::OpenDisplayProject,
            };
        }
    }
    if lay.media_prev.is_some_and(|rc| in_rect(&rc, x, y)) {
        return PanelAction::MediaPrev;
    }
    if lay.media_play.is_some_and(|rc| in_rect(&rc, x, y)) {
        return PanelAction::MediaPlayPause;
    }
    if lay.media_next.is_some_and(|rc| in_rect(&rc, x, y)) {
        return PanelAction::MediaNext;
    }
    if in_rect(&lay.settings_button, x, y) {
        return PanelAction::OpenDockSettings;
    }
    if in_rect(&lay.battery_status, x, y) {
        return PanelAction::ShowBatteryPanel;
    }
    if in_rect(&lay.clock_status, x, y) {
        return PanelAction::OpenDateTimeSettings;
    }
    PanelAction::None
}

fn audio_action_at(
    devices: &sysctl::AudioDevices,
    width: f32,
    height: f32,
    dpi: f32,
    x: f32,
    y: f32,
) -> PanelAction {
    let lay = main_layout_for(width, height, dpi, false, false, false);
    let audio_lay = audio_panel_layout(devices, width, dpi);
    if in_rect(&lay.back, x, y) {
        return PanelAction::BackToMain;
    }
    for (index, _) in devices.outputs.iter().take(AUDIO_MAX_ROWS).enumerate() {
        if in_rect(&audio_lay.output_rows[index], x, y) {
            return PanelAction::SelectAudioDevice {
                flow: sysctl::AudioFlow::Output,
                index,
            };
        }
    }
    for (index, _) in devices.inputs.iter().take(AUDIO_MAX_ROWS).enumerate() {
        if in_rect(&audio_lay.input_rows[index], x, y) {
            return PanelAction::SelectAudioDevice {
                flow: sysctl::AudioFlow::Input,
                index,
            };
        }
    }
    if in_rect(&audio_lay.sound_settings, x, y) {
        return PanelAction::OpenSoundSettings;
    }
    PanelAction::None
}

fn battery_action_at(lay: &Layout, x: f32, y: f32) -> PanelAction {
    if in_rect(&lay.back, x, y) {
        return PanelAction::BackToMain;
    }
    if in_rect(&lay.power_lock, x, y) {
        return PanelAction::LockScreen;
    }
    if in_rect(&lay.power_display_off, x, y) {
        return PanelAction::TurnOffDisplay;
    }
    if in_rect(&lay.battery_saver, x, y) {
        return PanelAction::OpenBatterySaverSettings;
    }
    if in_rect(&lay.power_settings, x, y) {
        return PanelAction::OpenPowerSettings;
    }
    PanelAction::None
}

#[cfg(test)]
fn network_action_at(
    networks: &sysctl::WifiNetworks,
    width: f32,
    height: f32,
    dpi: f32,
    x: f32,
    y: f32,
) -> PanelAction {
    network_action_at_for_selection(networks, None, width, height, dpi, x, y)
}

fn network_action_at_for_selection(
    networks: &sysctl::WifiNetworks,
    selected: Option<usize>,
    width: f32,
    height: f32,
    dpi: f32,
    x: f32,
    y: f32,
) -> PanelAction {
    let lay = main_layout_for(width, height, dpi, false, false, false);
    let network_lay = network_panel_layout_for_selection(networks, selected, width, dpi);
    if in_rect(&lay.back, x, y) {
        return PanelAction::BackToMain;
    }
    if in_rect(&network_lay.refresh, x, y) {
        return PanelAction::RefreshWifi;
    }
    for (index, network) in networks.networks.iter().take(NETWORK_MAX_ROWS).enumerate() {
        if in_rect(&network_lay.rows[index], x, y) {
            return wifi_row_action(network, index);
        }
    }
    if selected.is_some() && in_rect(&network_lay.password, x, y) {
        return PanelAction::FocusWifiPassword;
    }
    if selected.is_some() && in_rect(&network_lay.connect, x, y) {
        return PanelAction::ConnectSelectedWifi;
    }
    if in_rect(&network_lay.network_settings, x, y) {
        return PanelAction::OpenNetworkSettings;
    }
    PanelAction::None
}

fn wifi_row_action(network: &sysctl::WifiNetworkInfo, index: usize) -> PanelAction {
    if !network.connectable {
        PanelAction::OpenNetworkSettings
    } else if network.secure && !network.has_profile {
        PanelAction::SelectWifiForPassword { index }
    } else {
        PanelAction::ConnectWifi { index }
    }
}

fn bluetooth_action_at(
    devices: &sysctl::BluetoothDevices,
    width: f32,
    height: f32,
    dpi: f32,
    x: f32,
    y: f32,
) -> PanelAction {
    let lay = main_layout_for(width, height, dpi, false, false, false);
    let bluetooth_lay = bluetooth_panel_layout(devices, width, dpi);
    if in_rect(&lay.back, x, y) {
        return PanelAction::BackToMain;
    }
    if in_rect(&bluetooth_lay.refresh, x, y) {
        return PanelAction::RefreshBluetooth;
    }
    for (index, _) in devices.devices.iter().take(BLUETOOTH_MAX_ROWS).enumerate() {
        if in_rect(&bluetooth_lay.rows[index], x, y) {
            return PanelAction::OpenBluetoothDevice { index };
        }
    }
    if in_rect(&bluetooth_lay.bluetooth_settings, x, y) {
        return PanelAction::OpenBluetoothSettings;
    }
    PanelAction::None
}

fn input_action_at(
    methods: &sysctl::InputMethods,
    width: f32,
    height: f32,
    dpi: f32,
    x: f32,
    y: f32,
) -> PanelAction {
    let lay = main_layout_for(width, height, dpi, false, false, false);
    let input_lay = input_panel_layout(methods, width, dpi);
    if in_rect(&lay.back, x, y) {
        return PanelAction::BackToMain;
    }
    for (index, _) in methods.methods.iter().take(INPUT_MAX_ROWS).enumerate() {
        if in_rect(&input_lay.rows[index], x, y) {
            return PanelAction::SelectInputMethod { index };
        }
    }
    if in_rect(&input_lay.system_switch, x, y) {
        return PanelAction::CycleInputMethod;
    }
    if in_rect(&input_lay.input_settings, x, y) {
        return PanelAction::OpenInputSettings;
    }
    PanelAction::None
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

const WIFI_ICON: &str = "\u{E701}";
const BLUETOOTH_ICON: &str = "\u{E702}";
const KEYBOARD_ICON: &str = "\u{E765}";
const SPEAKER_ICON: &str = "\u{E767}";
const MIC_ICON: &str = "\u{E720}";
const MIC_MUTE_ICON: &str = "\u{E1D6}";
const BATTERY_ICON: &str = "\u{E850}";
const SETTINGS_ICON: &str = "\u{E713}";
const SUN_ICON: &str = "\u{E706}";
const MOON_ICON: &str = "\u{E708}";
const DESKTOP_ICON: &str = "\u{E7F4}";
const SNIP_ICON: &str = "\u{E8C6}";
const PROJECT_ICON: &str = "\u{E7F8}";
const LOCK_ICON: &str = "\u{E72E}";
const POWER_ICON: &str = "\u{E7E8}";

#[derive(Clone, Copy)]
enum RowEnd<'a> {
    Plain,
    External,
    Choice(bool),
    Label(&'a str),
}

struct Row<'a> {
    icon: &'a str,
    title: &'a str,
    detail: Option<&'a str>,
    end: RowEnd<'a>,
}

impl Panel {
    unsafe fn text(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        rc: D2D_RECT_F,
        color: D2D1_COLOR_F,
    ) {
        if rc.right <= rc.left || rc.bottom <= rc.top {
            return;
        }
        self.brush.SetColor(&color);
        self.glass.dc().DrawText(
            &wide(text),
            format,
            &rc,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }

    unsafe fn icon(&self, icon: &str, rc: D2D_RECT_F, color: D2D1_COLOR_F) {
        self.text(icon, &self.icons, rc, color);
    }

    unsafe fn badge_icon(
        &self,
        cx: f32,
        cy: f32,
        radius: f32,
        glyph: &str,
        active_rgb: Option<(f32, f32, f32)>,
        a: f32,
    ) {
        let dc = self.glass.dc();
        if let Some(rgb) = active_rgb {
            draw_badge_circle(dc, &self.brush, cx, cy, radius, rgb, a);
            self.text(
                glyph,
                &self.badge_icons,
                rect(cx - radius, cy - radius, cx + radius, cy + radius),
                rgba(1.0, 1.0, 1.0, 0.98 * a),
            );
        } else {
            draw_badge_circle(
                dc,
                &self.brush,
                cx,
                cy,
                radius,
                self.palette.badge_off_rgb,
                self.palette.badge_off_alpha * a,
            );
            self.text(
                glyph,
                &self.badge_icons,
                rect(cx - radius, cy - radius, cx + radius, cy + radius),
                color_alpha(self.palette.text_rgb, 0.85 * a),
            );
        }
    }

    unsafe fn module_card(
        &self,
        rc: D2D_RECT_F,
        hovered: bool,
        tint: Option<(f32, f32, f32)>,
        a: f32,
    ) {
        let _ = a;
        draw_module_card(
            self.glass.dc(),
            &self.brush,
            rc,
            13.0 * self.dpi,
            self.dpi,
            &self.palette,
            hovered,
            tint,
        );
    }

    unsafe fn field(&self, rc: D2D_RECT_F, a: f32) {
        let _ = a;
        draw_module_card(
            self.glass.dc(),
            &self.brush,
            rc,
            12.0 * self.dpi,
            self.dpi,
            &self.palette,
            false,
            None,
        );
    }

    unsafe fn highlight(&self, rc: D2D_RECT_F, a: f32) {
        fill_round(
            self.glass.dc(),
            &self.brush,
            rc,
            9.0 * self.dpi,
            color_alpha(self.palette.accent_rgb, 0.14 * a),
        );
    }

    unsafe fn divider(&self, left: f32, right: f32, y: f32, a: f32) {
        draw_hairline(
            self.glass.dc(),
            &self.brush,
            (left, right),
            y,
            self.dpi,
            &self.palette,
            a,
        );
    }
}

fn default_output_name(panel: &Panel) -> &str {
    panel
        .audio_devices
        .outputs
        .iter()
        .find(|device| device.is_default)
        .or_else(|| panel.audio_devices.outputs.first())
        .map_or("选择设备", |device| device.name.as_str())
}

fn battery_text(battery: sysctl::Battery) -> String {
    if !battery.present {
        "接通电源".to_string()
    } else if battery.charging {
        format!("充电中 {}%", battery.percent)
    } else {
        format!("电池 {}%", battery.percent)
    }
}

unsafe fn draw_panel_background(panel: &Panel, frosted: bool) {
    draw_glass_shell(
        panel.glass.dc(),
        &panel.brush,
        panel.width,
        panel.height,
        panel.dpi,
        &panel.palette,
        frosted,
    );
}

unsafe fn draw_header(panel: &Panel, lay: &Layout, title: &str, a: f32) {
    let s = |v: f32| v * panel.dpi;
    let left = if panel.view == PanelView::Main {
        s(PAD + 2.0)
    } else {
        let back = lay.back;
        let cx = (back.left + back.right) * 0.5;
        let cy = (back.top + back.bottom) * 0.5;
        let br = s(12.5);
        draw_badge_circle(
            panel.glass.dc(),
            &panel.brush,
            cx,
            cy,
            br,
            panel.palette.badge_off_rgb,
            if panel.hovered == PanelAction::BackToMain {
                (panel.palette.badge_off_alpha * 1.9).min(0.32) * a
            } else {
                panel.palette.badge_off_alpha * a
            },
        );
        panel.icon("\u{E76B}", back, color_alpha(panel.palette.text_rgb, a));
        back.right + s(6.0)
    };
    let right = if matches!(panel.view, PanelView::Network | PanelView::Bluetooth) {
        header_refresh_rect(panel.width, panel.dpi).left - s(4.0)
    } else {
        panel.width - s(PAD)
    };
    panel.text(
        title,
        &panel.title,
        rect(left, lay.back.top, right, lay.back.bottom),
        color_alpha(panel.palette.text_rgb, a),
    );
}

unsafe fn draw_refresh(panel: &Panel, rc: D2D_RECT_F, action: PanelAction, a: f32) {
    let pill = rect(
        rc.left + 4.0 * panel.dpi,
        rc.top + 3.0 * panel.dpi,
        rc.right,
        rc.bottom - 3.0 * panel.dpi,
    );
    if panel.hovered == action {
        fill_round(
            panel.glass.dc(),
            &panel.brush,
            pill,
            8.0 * panel.dpi,
            color_alpha(
                panel.palette.badge_off_rgb,
                panel.palette.badge_off_alpha * 1.4 * a,
            ),
        );
    }
    let ink = color_alpha(panel.palette.muted_rgb, a);
    let icon = rect(
        pill.left + 6.0 * panel.dpi,
        pill.top,
        pill.left + 26.0 * panel.dpi,
        pill.bottom,
    );
    panel.icon("\u{E72C}", icon, ink);
    panel.text(
        "刷新",
        &panel.small,
        rect(
            icon.right + 2.0 * panel.dpi,
            pill.top,
            pill.right,
            pill.bottom,
        ),
        ink,
    );
}

unsafe fn draw_row(panel: &Panel, rc: D2D_RECT_F, row: Row<'_>, hot: bool, a: f32) {
    let s = |v: f32| v * panel.dpi;
    let selected = matches!(row.end, RowEnd::Choice(true));
    let accent = color_alpha(panel.palette.accent_rgb, a);
    let muted = color_alpha(panel.palette.muted_rgb, a);
    let ink = color_alpha(panel.palette.text_rgb, a);
    let inner = rect(
        rc.left + s(4.0),
        rc.top + s(3.0),
        rc.right - s(4.0),
        rc.bottom - s(3.0),
    );
    if hot {
        fill_round(
            panel.glass.dc(),
            &panel.brush,
            inner,
            s(9.0),
            color_alpha(
                panel.palette.module_hover_rgb,
                panel.palette.module_hover_alpha * 1.5 * a,
            ),
        );
    }
    let cx = rc.left + s(21.0);
    let cy = (rc.top + rc.bottom) * 0.5;
    panel.badge_icon(
        cx,
        cy,
        s(12.5),
        row.icon,
        selected.then_some(panel.palette.blue),
        a,
    );

    let right = rc.right
        - s(match row.end {
            RowEnd::Label(_) => 106.0,
            RowEnd::Plain => 10.0,
            _ => 34.0,
        });
    let left = rc.left + s(42.0);
    if let Some(detail) = row.detail {
        let mid = (rc.top + rc.bottom) * 0.5;
        panel.text(
            row.title,
            &panel.label,
            rect(left, rc.top + s(4.0), right, mid + s(2.0)),
            ink,
        );
        panel.text(
            detail,
            &panel.small,
            rect(left, mid, right, rc.bottom - s(4.0)),
            muted,
        );
    } else {
        panel.text(
            row.title,
            &panel.label,
            rect(left, rc.top, right, rc.bottom),
            ink,
        );
    }

    let trailing = rect(rc.right - s(31.0), rc.top, rc.right - s(7.0), rc.bottom);
    match row.end {
        RowEnd::Plain | RowEnd::Choice(false) => {}
        RowEnd::External => panel.icon("\u{E8A7}", trailing, muted),
        RowEnd::Choice(true) => panel.icon("\u{E73E}", trailing, accent),
        RowEnd::Label(label) => {
            let mid = (rc.top + rc.bottom) * 0.5;
            let width = if label.is_ascii() { 80.0 } else { 88.0 };
            let pill = rect(
                rc.right - s(width + 9.0),
                mid - s(10.0),
                rc.right - s(9.0),
                mid + s(10.0),
            );
            panel.highlight(pill, a);
            panel.text(label, &panel.centered, pill, accent);
        }
    }
}

unsafe fn draw_setting(
    panel: &Panel,
    rc: D2D_RECT_F,
    title: &str,
    icon: &str,
    action: PanelAction,
    a: f32,
) {
    panel.field(rc, a);
    draw_row(
        panel,
        rc,
        Row {
            icon,
            title,
            detail: None,
            end: RowEnd::External,
        },
        panel.hovered == action,
        a,
    );
}

unsafe fn draw_section_title_rect(panel: &Panel, text: &str, mut rc: D2D_RECT_F, a: f32) {
    rc.left += panel.dpi * 3.0;
    panel.text(
        text,
        &panel.small,
        rc,
        color_alpha(panel.palette.muted_rgb, a),
    );
}

unsafe fn draw_list(panel: &Panel, rows: &[D2D_RECT_F], a: f32) {
    if let (Some(first), Some(last)) = (rows.first(), rows.last()) {
        panel.field(rect(first.left, first.top, first.right, last.bottom), a);
        for pair in rows.windows(2) {
            panel.divider(
                pair[0].left + 42.0 * panel.dpi,
                pair[0].right - 10.0 * panel.dpi,
                (pair[0].bottom + pair[1].top) * 0.5,
                a * 0.85,
            );
        }
    }
}

unsafe fn draw_empty_row(panel: &Panel, mut rc: D2D_RECT_F, text: &str, a: f32) {
    rc.left += 12.0 * panel.dpi;
    rc.right -= 12.0 * panel.dpi;
    panel.text(
        text,
        &panel.small,
        rc,
        color_alpha(panel.palette.muted_rgb, a),
    );
}

#[cfg(test)]
fn keep_awake_copy(status: KeepAwakeStatus) -> (&'static str, String) {
    match status.mode {
        sysctl::KeepAwakeMode::FollowAgent => (
            "跟随 Agent",
            if status.active {
                format!("{} 个任务运行中", status.running_agents.max(1))
            } else {
                "空闲".to_string()
            },
        ),
        sysctl::KeepAwakeMode::Manual => ("常亮", "保持唤醒".to_string()),
        sysctl::KeepAwakeMode::Off => ("已关闭", "关闭".to_string()),
    }
}

struct SliderCardSpec<'a> {
    rects: (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F),
    heading: &'a str,
    badge_text: Option<&'a str>,
    badge_hot: bool,
    icon: &'a str,
    level: f32,
    glyph_hot: bool,
    a: f32,
}

unsafe fn draw_slider_card(panel: &Panel, card: D2D_RECT_F, spec: SliderCardSpec<'_>) {
    let s = |v: f32| v * panel.dpi;
    let (glyph_rc, bar, val_rc) = spec.rects;
    let shown = spec.level.clamp(0.0, 1.0);
    let ink = color_alpha(panel.palette.text_rgb, spec.a);
    let muted = color_alpha(panel.palette.muted_rgb, spec.a);

    panel.module_card(card, false, None, spec.a);
    panel.text(
        spec.heading,
        &panel.label,
        rect(
            card.left + s(12.0),
            card.top + s(5.0),
            card.left + s(60.0),
            card.top + s(24.0),
        ),
        ink,
    );
    if let Some(device_label) = spec.badge_text {
        let pill_l = card.left + s(52.0);
        let pill_r = val_rc.left - s(4.0);
        if pill_r > pill_l + s(20.0) {
            let pill = rect(pill_l, card.top + s(5.0), pill_r, card.top + s(24.0));
            if spec.badge_hot {
                fill_round(
                    panel.glass.dc(),
                    &panel.brush,
                    pill,
                    s(6.0),
                    color_alpha(
                        panel.palette.module_hover_rgb,
                        panel.palette.module_hover_alpha * 1.6 * spec.a,
                    ),
                );
            }
            panel.text(
                &format!("{device_label} ›"),
                &panel.micro,
                rect(
                    pill.left + s(4.0),
                    pill.top,
                    pill.right - s(4.0),
                    pill.bottom,
                ),
                color_alpha(panel.palette.accent_rgb, spec.a),
            );
        }
    }
    panel.text(
        &format!("{}%", (shown * 100.0).round() as u8),
        &panel.status_right,
        val_rc,
        muted,
    );

    if spec.glyph_hot {
        fill_round(
            panel.glass.dc(),
            &panel.brush,
            glyph_rc,
            s(8.0),
            color_alpha(
                panel.palette.badge_off_rgb,
                panel.palette.badge_off_alpha * 1.5 * spec.a,
            ),
        );
    }
    panel.icon(spec.icon, glyph_rc, ink);
    draw_macos_slider(
        panel.glass.dc(),
        &panel.brush,
        bar,
        shown,
        panel.dpi,
        &panel.palette,
        spec.a,
    );
}

fn alert_dot_rgb(kind: StatusDotKind, palette: &PanelPalette) -> (f32, f32, f32) {
    match kind {
        StatusDotKind::Camera => palette.green,
        StatusDotKind::Microphone => palette.orange,
        StatusDotKind::LowBattery => palette.red,
        StatusDotKind::NetworkOffline => palette.orange,
    }
}

unsafe fn draw_main(panel: &Panel, lay: &Layout, a: f32) {
    let s = |v: f32| v * panel.dpi;
    let muted = color_alpha(panel.palette.muted_rgb, a);
    let ink = color_alpha(panel.palette.text_rgb, a);
    draw_header(panel, lay, "控制中心", a);

    if let (Some(rc), Some(kind), Some(text)) = (
        lay.alert_banner,
        panel.system_status.dot_kind(),
        panel.system_status.summary_text(),
    ) {
        let dot_rgb = alert_dot_rgb(kind, &panel.palette);
        panel.module_card(
            rc,
            panel.hovered == PanelAction::OpenSystemAlert,
            Some(dot_rgb),
            a,
        );
        panel.brush.SetColor(&color_alpha(dot_rgb, a));
        panel.glass.dc().FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: rc.left + s(13.0),
                    y: (rc.top + rc.bottom) * 0.5,
                },
                radiusX: s(3.8),
                radiusY: s(3.8),
            },
            &panel.brush,
        );
        panel.text(
            &text,
            &panel.small,
            rect(rc.left + s(24.0), rc.top, rc.right - s(22.0), rc.bottom),
            ink,
        );
        panel.icon(
            "\u{E76C}",
            rect(rc.right - s(22.0), rc.top, rc.right - s(6.0), rc.bottom),
            muted,
        );
    }

    // --- Row 1 Left: 3-row Connectivity bento module ---
    panel.module_card(lay.connectivity_card, false, None, a);
    let wifi_on = panel.wifi_summary.connected;
    let wifi_sub = if wifi_on {
        panel
            .wifi_summary
            .ssid
            .as_deref()
            .unwrap_or("已连接")
            .to_string()
    } else if panel.wifi_summary.available {
        "未连接".to_string()
    } else {
        "无适配器".to_string()
    };
    let bt_connected = panel
        .bluetooth_devices
        .devices
        .iter()
        .filter(|device| device.connected)
        .count();
    let bt_on = panel.bluetooth_devices.available;
    let bt_sub = if bt_connected > 0 {
        format!("{bt_connected} 台已连接")
    } else if bt_on {
        "开启".to_string()
    } else {
        "无适配器".to_string()
    };
    let active_input = panel
        .input_methods
        .methods
        .iter()
        .find(|method| method.active)
        .map_or("切换输入法", |method| method.label.as_str());

    let conn_rows = [
        (
            WIFI_ICON,
            wifi_sub.as_str(),
            wifi_on.then_some(panel.palette.blue),
            PanelAction::ShowNetworkPanel,
        ),
        (
            BLUETOOTH_ICON,
            bt_sub.as_str(),
            (bt_connected > 0 || bt_on).then_some(panel.palette.blue),
            PanelAction::ShowBluetoothPanel,
        ),
        (
            KEYBOARD_ICON,
            active_input,
            Some(panel.palette.teal),
            PanelAction::ShowInputPanel,
        ),
    ];
    for (i, (&rc, (icon, sub, badge_rgb, action))) in lay.buttons.iter().zip(conn_rows).enumerate()
    {
        if i > 0 {
            panel.divider(rc.left + s(44.0), rc.right - s(10.0), rc.top, a * 0.75);
        }
        if panel.hovered == action {
            let hl = rect(
                rc.left + s(3.0),
                rc.top + s(2.0),
                rc.right - s(3.0),
                rc.bottom - s(2.0),
            );
            fill_round(
                panel.glass.dc(),
                &panel.brush,
                hl,
                s(10.0),
                color_alpha(
                    panel.palette.module_hover_rgb,
                    panel.palette.module_hover_alpha * 1.5 * a,
                ),
            );
        }
        let cx = rc.left + s(22.0);
        let cy = (rc.top + rc.bottom) * 0.5;
        panel.badge_icon(cx, cy, s(13.0), icon, badge_rgb, a);
        let tx = rc.left + s(42.0);
        let tr = rc.right - s(8.0);
        let mid = (rc.top + rc.bottom) * 0.5;
        panel.text(
            BUTTON_LABELS[i],
            &panel.label,
            rect(tx, rc.top + s(4.0), tr, mid + s(2.0)),
            ink,
        );
        panel.text(
            sub,
            &panel.micro,
            rect(tx, mid, tr, rc.bottom - s(4.0)),
            muted,
        );
    }

    // --- Row 1 Right Top: Focus / DND module ---
    let dnd = lay.dnd_button;
    panel.module_card(
        dnd,
        panel.hovered == PanelAction::ToggleDoNotDisturb,
        panel.do_not_disturb.then_some(panel.palette.indigo),
        a,
    );
    panel.badge_icon(
        dnd.left + s(24.0),
        (dnd.top + dnd.bottom) * 0.5,
        s(14.0),
        MOON_ICON,
        panel.do_not_disturb.then_some(panel.palette.indigo),
        a,
    );
    let dnd_tx = dnd.left + s(46.0);
    let dnd_mid = (dnd.top + dnd.bottom) * 0.5;
    panel.text(
        "勿扰模式",
        &panel.label,
        rect(
            dnd_tx,
            dnd.top + s(10.0),
            dnd.right - s(8.0),
            dnd_mid + s(2.0),
        ),
        ink,
    );
    panel.text(
        if panel.do_not_disturb {
            "已开启"
        } else {
            "允许提醒"
        },
        &panel.micro,
        rect(dnd_tx, dnd_mid, dnd.right - s(8.0), dnd.bottom - s(10.0)),
        muted,
    );

    // --- Row 1 Right Bottom: Appearance & Clean Desktop split ---
    let theme_rc = lay.theme_button;
    let theme_tint = if panel.system_light {
        panel.palette.orange
    } else {
        panel.palette.indigo
    };
    panel.module_card(
        theme_rc,
        panel.hovered == PanelAction::ToggleSystemTheme,
        Some(theme_tint),
        a,
    );
    panel.badge_icon(
        (theme_rc.left + theme_rc.right) * 0.5,
        theme_rc.top + s(22.0),
        s(12.5),
        if panel.system_light {
            SUN_ICON
        } else {
            MOON_ICON
        },
        Some(theme_tint),
        a,
    );
    panel.text(
        if panel.system_light {
            "浅色"
        } else {
            "深色"
        },
        &panel.centered,
        rect(
            theme_rc.left + s(4.0),
            theme_rc.top + s(37.0),
            theme_rc.right - s(4.0),
            theme_rc.bottom - s(4.0),
        ),
        ink,
    );

    let desk_rc = lay.desktop_button;
    panel.module_card(
        desk_rc,
        panel.hovered == PanelAction::ToggleDesktopIcons,
        panel.hide_desktop_icons.then_some(panel.palette.teal),
        a,
    );
    panel.badge_icon(
        (desk_rc.left + desk_rc.right) * 0.5,
        desk_rc.top + s(22.0),
        s(12.5),
        DESKTOP_ICON,
        panel.hide_desktop_icons.then_some(panel.palette.teal),
        a,
    );
    panel.text(
        if panel.hide_desktop_icons {
            "纯净桌面"
        } else {
            "桌面图标"
        },
        &panel.centered,
        rect(
            desk_rc.left + s(4.0),
            desk_rc.top + s(37.0),
            desk_rc.right - s(4.0),
            desk_rc.bottom - s(4.0),
        ),
        ink,
    );

    // --- Row 2: Optional Display Brightness module ---
    if let (Some(card), Some(g), Some(b), Some(v)) = (
        lay.bright_card,
        lay.bright_glyph,
        lay.bright_bar,
        lay.bright_value,
    ) {
        draw_slider_card(
            panel,
            card,
            SliderCardSpec {
                rects: (g, b, v),
                heading: "显示器",
                badge_text: None,
                badge_hot: false,
                icon: SUN_ICON,
                level: f32::from(panel.brightness_state.level) / 100.0,
                glyph_hot: false,
                a,
            },
        );
    }

    // --- Row 3: Sound module ---
    let vol_shown = if panel.vol_muted {
        0.0
    } else {
        panel.vol_level.clamp(0.0, 1.0)
    };
    draw_slider_card(
        panel,
        lay.sound_card,
        SliderCardSpec {
            rects: (lay.vol_glyph, lay.vol_bar, lay.vol_value),
            heading: "声音",
            badge_text: Some(default_output_name(panel)),
            badge_hot: panel.hovered == PanelAction::ShowAudioPanel,
            icon: if panel.vol_muted || vol_shown == 0.0 {
                "\u{E74F}"
            } else {
                SPEAKER_ICON
            },
            level: vol_shown,
            glyph_hot: panel.hovered == PanelAction::ToggleMute,
            a,
        },
    );

    // --- Row 4: 4-Tile Quick Utility Strip ---
    let awake_on = panel.keep_awake.mode != sysctl::KeepAwakeMode::Off;
    let awake_short = match panel.keep_awake.mode {
        sysctl::KeepAwakeMode::FollowAgent => {
            if panel.keep_awake.active {
                "唤醒中"
            } else {
                "防休眠"
            }
        }
        sysctl::KeepAwakeMode::Manual => "常亮",
        sysctl::KeepAwakeMode::Off => "未启用",
    };
    let awake_tint =
        if panel.keep_awake.active || panel.keep_awake.mode == sysctl::KeepAwakeMode::Manual {
            Some(panel.palette.orange)
        } else if awake_on {
            Some(panel.palette.teal)
        } else {
            None
        };

    let (mic_glyph, mic_label, mic_tint) = match panel.mic_muted {
        Some(true) => (MIC_MUTE_ICON, "已静音", Some(panel.palette.red)),
        Some(false) => (MIC_ICON, "麦克风", Some(panel.palette.green)),
        None => (MIC_MUTE_ICON, "无麦克风", None),
    };

    let utils = [
        (
            "\u{E823}",
            awake_short,
            awake_tint,
            PanelAction::CycleKeepAwake,
        ),
        (mic_glyph, mic_label, mic_tint, PanelAction::ToggleMicMute),
        (SNIP_ICON, "截图", None, PanelAction::OpenScreenshot),
        (PROJECT_ICON, "投屏", None, PanelAction::OpenDisplayProject),
    ];
    for (&rc, (glyph, text_label, tint, action)) in lay.util_buttons.iter().zip(utils) {
        panel.module_card(rc, panel.hovered == action, tint, a);
        panel.badge_icon(
            (rc.left + rc.right) * 0.5,
            rc.top + s(21.0),
            s(12.0),
            glyph,
            tint,
            a,
        );
        panel.text(
            text_label,
            &panel.centered,
            rect(
                rc.left + s(3.0),
                rc.top + s(36.0),
                rc.right - s(3.0),
                rc.bottom - s(4.0),
            ),
            ink,
        );
    }

    // --- Row 5: Optional SMTC Now Playing module ---
    if let (Some(card), Some(prev_rc), Some(play_rc), Some(next_rc)) = (
        lay.media_card,
        lay.media_prev,
        lay.media_play,
        lay.media_next,
    ) {
        panel.module_card(card, false, None, a);
        let art_sz = s(40.0);
        let art_top = (card.top + card.bottom - art_sz) * 0.5;
        let art_rc = rect(
            card.left + s(9.0),
            art_top,
            card.left + s(9.0) + art_sz,
            art_top + art_sz,
        );
        if let Some(bmp) = &panel.media_bitmap {
            panel.glass.dc().DrawBitmap(
                bmp,
                Some(&art_rc),
                a,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                None,
                None,
            );
        } else {
            fill_round(
                panel.glass.dc(),
                &panel.brush,
                art_rc,
                s(8.0),
                color_alpha(panel.palette.accent_rgb, 0.16 * a),
            );
            panel.icon("\u{E8D6}", art_rc, color_alpha(panel.palette.accent_rgb, a));
        }
        let text_left = art_rc.right + s(10.0);
        let text_right = prev_rc.left - s(6.0);
        let mid = (card.top + card.bottom) * 0.5;
        panel.text(
            &panel.media_state.title,
            &panel.label,
            rect(text_left, card.top + s(7.0), text_right, mid + s(2.0)),
            ink,
        );
        let sub = if panel.media_state.artist.is_empty() {
            "正在播放"
        } else {
            panel.media_state.artist.as_str()
        };
        panel.text(
            sub,
            &panel.small,
            rect(text_left, mid + s(1.0), text_right, card.bottom - s(7.0)),
            muted,
        );
        for (rc, glyph, act) in [
            (prev_rc, "\u{E892}", PanelAction::MediaPrev),
            (
                play_rc,
                if panel.media_state.playing {
                    "\u{E769}"
                } else {
                    "\u{E768}"
                },
                PanelAction::MediaPlayPause,
            ),
            (next_rc, "\u{E893}", PanelAction::MediaNext),
        ] {
            if panel.hovered == act {
                fill_round(
                    panel.glass.dc(),
                    &panel.brush,
                    rc,
                    s(8.0),
                    color_alpha(
                        panel.palette.module_hover_rgb,
                        panel.palette.module_hover_alpha * 1.8 * a,
                    ),
                );
            }
            panel.icon(glyph, rc, ink);
        }
    }

    // --- Row 6: Bottom Footer Bar ---
    panel.divider(
        lay.status.left,
        lay.status.right,
        lay.status.top - s(5.0),
        a,
    );
    if panel.hovered == PanelAction::ShowBatteryPanel {
        panel.highlight(lay.battery_status, a);
    }
    if panel.hovered == PanelAction::OpenDateTimeSettings {
        panel.highlight(lay.clock_status, a);
    }
    let battery = lay.battery_status;
    panel.icon(
        BATTERY_ICON,
        rect(
            battery.left,
            battery.top,
            battery.left + s(20.0),
            battery.bottom,
        ),
        muted,
    );
    panel.text(
        &battery_text(panel.battery),
        &panel.small,
        rect(
            battery.left + s(22.0),
            battery.top,
            battery.right,
            battery.bottom,
        ),
        muted,
    );
    let (hm, md) = &panel.clock;
    panel.text(
        &format!("{md}  {hm}"),
        &panel.status_right,
        lay.clock_text,
        muted,
    );
    let gear = lay.settings_button;
    draw_badge_circle(
        panel.glass.dc(),
        &panel.brush,
        (gear.left + gear.right) * 0.5,
        (gear.top + gear.bottom) * 0.5,
        s(12.0),
        panel.palette.badge_off_rgb,
        if panel.hovered == PanelAction::OpenDockSettings {
            (panel.palette.badge_off_alpha * 1.9).min(0.32) * a
        } else {
            panel.palette.badge_off_alpha * a
        },
    );
    panel.icon(SETTINGS_ICON, gear, ink);
}

unsafe fn draw_audio(panel: &Panel, lay: &Layout, a: f32) {
    let page = audio_panel_layout(&panel.audio_devices, panel.width, panel.dpi);
    draw_header(panel, lay, "声音", a);
    for (title, label, rows, devices, flow, icon) in [
        (
            "输出设备",
            page.output_title,
            &page.output_rows,
            &panel.audio_devices.outputs,
            sysctl::AudioFlow::Output,
            SPEAKER_ICON,
        ),
        (
            "输入设备",
            page.input_title,
            &page.input_rows,
            &panel.audio_devices.inputs,
            sysctl::AudioFlow::Input,
            MIC_ICON,
        ),
    ] {
        draw_section_title_rect(panel, title, label, a);
        draw_list(panel, rows, a);
        if devices.is_empty() {
            draw_empty_row(
                panel,
                rows[0],
                if flow == sysctl::AudioFlow::Output {
                    "没有可用输出设备"
                } else {
                    "没有可用输入设备"
                },
                a,
            );
        }
        for (index, (device, &rc)) in devices.iter().zip(rows).enumerate() {
            draw_row(
                panel,
                rc,
                Row {
                    icon,
                    title: &device.name,
                    detail: None,
                    end: RowEnd::Choice(device.is_default),
                },
                panel.hovered == (PanelAction::SelectAudioDevice { flow, index }),
                a,
            );
        }
    }
    draw_setting(
        panel,
        page.sound_settings,
        "更多声音设置",
        SETTINGS_ICON,
        PanelAction::OpenSoundSettings,
        a,
    );
}

fn wifi_subtitle(network: &sysctl::WifiNetworkInfo) -> String {
    let state = if network.connected {
        "已连接"
    } else if !network.connectable {
        "不可连接"
    } else if network.has_profile {
        "已保存"
    } else if network.secure {
        "需要密码"
    } else {
        "开放网络"
    };
    format!("{} · 信号 {}%", state, network.signal)
}

unsafe fn draw_network(panel: &Panel, lay: &Layout, a: f32) {
    let page = network_panel_layout_for_selection(
        &panel.wifi_networks,
        panel.selected_wifi,
        panel.width,
        panel.dpi,
    );
    let s = |v: f32| v * panel.dpi;
    draw_header(panel, lay, "Wi-Fi", a);
    draw_refresh(panel, page.refresh, PanelAction::RefreshWifi, a);
    draw_section_title_rect(
        panel,
        "可用网络",
        rect(
            s(PAD),
            s(CONTENT_TOP),
            panel.width - s(PAD),
            page.rows[0].top,
        ),
        a,
    );
    draw_list(panel, &page.rows, a);
    if !panel.wifi_networks.available {
        draw_empty_row(panel, page.rows[0], "未检测到 Wi-Fi 适配器", a);
    } else if panel.wifi_networks.networks.is_empty() {
        draw_empty_row(panel, page.rows[0], "未找到可用网络", a);
    }
    for (index, (network, &rc)) in panel
        .wifi_networks
        .networks
        .iter()
        .zip(&page.rows)
        .enumerate()
    {
        let action = wifi_row_action(network, index);
        let detail = wifi_subtitle(network);
        draw_row(
            panel,
            rc,
            Row {
                icon: if network.secure && !network.connected && !network.has_profile {
                    LOCK_ICON
                } else {
                    WIFI_ICON
                },
                title: &network.ssid,
                detail: Some(&detail),
                end: RowEnd::Choice(network.connected),
            },
            panel.hovered == action || panel.selected_wifi == Some(index),
            a,
        );
    }

    if let Some(network) = panel
        .selected_wifi
        .and_then(|index| panel.wifi_networks.networks.get(index))
    {
        let muted = color_alpha(panel.palette.muted_rgb, a);
        let active = panel.wifi_password_active || panel.hovered == PanelAction::FocusWifiPassword;
        panel.text(
            &format!("{} 的密码", network.ssid),
            &panel.small,
            page.password_label,
            muted,
        );
        fill_round(
            panel.glass.dc(),
            &panel.brush,
            page.password,
            s(9.0),
            color_alpha(panel.palette.input_rgb, panel.palette.input_alpha * a),
        );
        stroke_round(
            panel.glass.dc(),
            &panel.brush,
            page.password,
            s(9.0),
            s(1.0),
            if active {
                color_alpha(panel.palette.accent_rgb, a)
            } else {
                color_alpha(
                    panel.palette.input_border_rgb,
                    panel.palette.input_border_alpha * a,
                )
            },
        );
        let shown = if panel.wifi_password.is_empty() {
            "输入网络密码".to_string()
        } else {
            masked_password(&panel.wifi_password)
        };
        panel.text(
            &shown,
            &panel.small,
            rect(
                page.password.left + s(9.0),
                page.password.top,
                page.password.right - s(9.0),
                page.password.bottom,
            ),
            color_alpha(
                if panel.wifi_password.is_empty() {
                    panel.palette.muted_rgb
                } else {
                    panel.palette.text_rgb
                },
                a,
            ),
        );

        let hot = panel.hovered == PanelAction::ConnectSelectedWifi;
        let background = color_alpha(panel.palette.selection_rgb, if hot { 0.85 * a } else { a });
        fill_round(
            panel.glass.dc(),
            &panel.brush,
            page.connect,
            s(9.0),
            background,
        );
        panel.text(
            "连接",
            &panel.centered,
            page.connect,
            color_alpha(panel.palette.selection_text_rgb, a),
        );
    }
    let status = panel
        .wifi_message
        .as_deref()
        .or(panel.wifi_networks.status.as_deref())
        .or_else(|| {
            (panel.wifi_networks.networks.len() > NETWORK_MAX_ROWS)
                .then_some("打开设置查看更多网络")
        });
    if let Some(status) = status {
        draw_section_title_rect(panel, status, page.status, a);
    }
    draw_setting(
        panel,
        page.network_settings,
        "更多网络设置",
        SETTINGS_ICON,
        PanelAction::OpenNetworkSettings,
        a,
    );
}

fn bluetooth_subtitle(device: &sysctl::BluetoothDeviceInfo) -> &'static str {
    if device.connected {
        "已连接"
    } else if device.authenticated {
        "已配对"
    } else if device.remembered {
        "已保存"
    } else {
        "已发现"
    }
}

unsafe fn draw_bluetooth(panel: &Panel, lay: &Layout, a: f32) {
    let page = bluetooth_panel_layout(&panel.bluetooth_devices, panel.width, panel.dpi);
    let s = |v: f32| v * panel.dpi;
    draw_header(panel, lay, "蓝牙", a);
    draw_refresh(panel, page.refresh, PanelAction::RefreshBluetooth, a);
    draw_section_title_rect(
        panel,
        "设备",
        rect(
            s(PAD),
            s(CONTENT_TOP),
            panel.width - s(PAD),
            page.rows[0].top,
        ),
        a,
    );
    draw_list(panel, &page.rows, a);
    if !panel.bluetooth_devices.available {
        draw_empty_row(panel, page.rows[0], "未检测到蓝牙适配器", a);
    } else if panel.bluetooth_devices.devices.is_empty() {
        draw_empty_row(panel, page.rows[0], "暂无已配对设备", a);
    }
    for (index, (device, &rc)) in panel
        .bluetooth_devices
        .devices
        .iter()
        .zip(&page.rows)
        .enumerate()
    {
        draw_row(
            panel,
            rc,
            Row {
                icon: BLUETOOTH_ICON,
                title: &device.name,
                detail: Some(bluetooth_subtitle(device)),
                end: if device.connected {
                    RowEnd::Choice(true)
                } else {
                    RowEnd::External
                },
            },
            panel.hovered == (PanelAction::OpenBluetoothDevice { index }),
            a,
        );
    }
    let status = panel
        .bluetooth_message
        .as_deref()
        .or(panel.bluetooth_devices.radio_name.as_deref())
        .or_else(|| {
            (panel.bluetooth_devices.devices.len() > BLUETOOTH_MAX_ROWS)
                .then_some("打开设置查看更多设备")
        });
    if let Some(status) = status {
        draw_section_title_rect(panel, status, page.status, a);
    }
    draw_setting(
        panel,
        page.bluetooth_settings,
        "更多蓝牙设置",
        SETTINGS_ICON,
        PanelAction::OpenBluetoothSettings,
        a,
    );
}

unsafe fn draw_input(panel: &Panel, lay: &Layout, a: f32) {
    let page = input_panel_layout(&panel.input_methods, panel.width, panel.dpi);
    let s = |v: f32| v * panel.dpi;
    draw_header(panel, lay, "输入法", a);
    draw_section_title_rect(
        panel,
        "已安装的输入法",
        rect(
            s(PAD),
            s(CONTENT_TOP),
            panel.width - s(PAD),
            page.rows[0].top,
        ),
        a,
    );
    draw_list(panel, &page.rows, a);
    if panel.input_methods.methods.is_empty() {
        draw_empty_row(panel, page.rows[0], "未检测到可切换的输入法", a);
    }
    for (index, (method, &rc)) in panel
        .input_methods
        .methods
        .iter()
        .zip(&page.rows)
        .enumerate()
    {
        draw_row(
            panel,
            rc,
            Row {
                icon: KEYBOARD_ICON,
                title: &method.label,
                detail: None,
                end: RowEnd::Choice(method.active),
            },
            panel.hovered == (PanelAction::SelectInputMethod { index }),
            a,
        );
    }
    let status = panel
        .input_message
        .as_deref()
        .or(panel.input_methods.status.as_deref())
        .or_else(|| {
            (panel.input_methods.methods.len() > INPUT_MAX_ROWS).then_some("打开设置查看更多输入法")
        });
    if let Some(status) = status {
        draw_section_title_rect(panel, status, page.status, a);
    }
    panel.field(page.system_switch, a);
    draw_row(
        panel,
        page.system_switch,
        Row {
            icon: "\u{E8AB}",
            title: "系统输入法切换",
            detail: None,
            end: RowEnd::Label("Win + Space"),
        },
        panel.hovered == PanelAction::CycleInputMethod,
        a,
    );
    draw_setting(
        panel,
        page.input_settings,
        "更多输入法设置",
        SETTINGS_ICON,
        PanelAction::OpenInputSettings,
        a,
    );
}

unsafe fn draw_battery(panel: &Panel, lay: &Layout, a: f32) {
    draw_header(panel, lay, "电源与电池", a);
    panel.field(lay.battery_summary, a);
    draw_row(
        panel,
        lay.battery_summary,
        Row {
            icon: BATTERY_ICON,
            title: &battery_text(panel.battery),
            detail: None,
            end: RowEnd::Plain,
        },
        false,
        a,
    );
    let power_rows = [
        lay.power_lock,
        lay.power_display_off,
        lay.battery_saver,
        lay.power_settings,
    ];
    draw_list(panel, &power_rows, a);
    draw_row(
        panel,
        lay.power_lock,
        Row {
            icon: LOCK_ICON,
            title: "锁定屏幕",
            detail: None,
            end: RowEnd::Plain,
        },
        panel.hovered == PanelAction::LockScreen,
        a,
    );
    draw_row(
        panel,
        lay.power_display_off,
        Row {
            icon: POWER_ICON,
            title: "关闭显示器",
            detail: None,
            end: RowEnd::Plain,
        },
        panel.hovered == PanelAction::TurnOffDisplay,
        a,
    );
    draw_row(
        panel,
        lay.battery_saver,
        Row {
            icon: "\u{E8BE}",
            title: "节电设置",
            detail: None,
            end: RowEnd::External,
        },
        panel.hovered == PanelAction::OpenBatterySaverSettings,
        a,
    );
    draw_row(
        panel,
        lay.power_settings,
        Row {
            icon: SETTINGS_ICON,
            title: "电源与睡眠设置",
            detail: None,
            end: RowEnd::External,
        },
        panel.hovered == PanelAction::OpenPowerSettings,
        a,
    );
}

unsafe fn render(panel: &Panel) {
    render_frame(panel, true, Instant::now());
}

unsafe fn render_frame(panel: &Panel, content_changed: bool, now: Instant) {
    let collapse = transition_from(
        panel.collapse_from,
        panel.closing,
        (now - panel.anim_start).as_secs_f32(),
    );
    let view_elapsed = (now - panel.view_anim_start).as_secs_f32();
    let offset = view_content_offset_y(view_elapsed, panel.view_direction, panel.dpi);
    let frosted = collapse <= 0.0005 && panel.palette.uses_backdrop && panel.glass.has_backdrop();
    let _ = panel.glass.update_backdrop(
        (0.0, 0.0, panel.width, panel.height),
        panel.palette.radius * panel.dpi,
        if frosted { 1.0 } else { 0.0 },
    );
    let result = panel.genie.present(
        &panel.glass,
        collapse,
        content_changed
            || view_elapsed < ANIM_SECS
            || panel.presented_view_offset.get() != offset
            || panel.presented_frosted.get() != frosted,
        || paint_panel(panel, view_content_alpha(view_elapsed), offset, frosted),
    );
    if let Err(error) = result {
        let source = HWND(PANEL_HWND.load(Ordering::Relaxed) as *mut c_void);
        crate::glass::report_present_error(
            panel.owner,
            source,
            "控制中心 GPU 呈现失败",
            error,
            &RENDER_ERROR_POSTED,
        );
    } else {
        panel.presented_view_offset.set(offset);
        panel.presented_frosted.set(frosted);
    }
}

unsafe fn paint_panel(panel: &Panel, a: f32, content_ty: f32, frosted: bool) {
    let lay = main_layout_for_panel(panel);
    let dc = panel.glass.dc();
    dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
    draw_panel_background(panel, frosted);
    dc.SetTransform(&Matrix3x2 {
        M11: 1.0,
        M12: 0.0,
        M21: 0.0,
        M22: 1.0,
        M31: 0.0,
        M32: content_ty,
    });
    match panel.view {
        PanelView::Main => draw_main(panel, &lay, a),
        PanelView::Audio => draw_audio(panel, &lay, a),
        PanelView::Battery => draw_battery(panel, &lay, a),
        PanelView::Network => draw_network(panel, &lay, a),
        PanelView::Bluetooth => draw_bluetooth(panel, &lay, a),
        PanelView::Input => draw_input(panel, &lay, a),
    }

    dc.SetTransform(&Matrix3x2::identity());
}

unsafe fn wake_owner(panel: &Panel) {
    if !panel.owner.is_invalid() {
        let _ = PostMessageW(panel.owner, crate::WM_ANIMATION_WAKE, WPARAM(0), LPARAM(0));
    }
}

/// Paint the terminal pose once, then stop drawing until the content changes.
unsafe fn animate(hwnd: HWND, panel: &mut Panel, now: Instant) -> bool {
    if panel.animating {
        let elapsed = now - panel.anim_start;
        render_frame(panel, false, now);
        if panel.closing {
            let finished = elapsed.as_secs_f32() >= CLOSE_ANIM_SECS;
            if finished {
                let _ = DestroyWindow(hwnd);
            }
            return !finished;
        }
        panel.animating =
            elapsed < GENIE_DURATION || (now - panel.view_anim_start).as_secs_f32() < ANIM_SECS;
    }
    panel.animating
}

/// Render one control-center frame from the Dock's shared, vsync-paced animation loop.
pub unsafe fn animate_frame() -> bool {
    let raw = PANEL_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }

    let hwnd = HWND(raw as *mut c_void);
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Panel;
    if ptr.is_null() {
        return false;
    }

    animate(hwnd, &mut *ptr, Instant::now())
}

/// Reverse in place from the last presented pose, including a partially opened page.
unsafe fn transition_visibility(hwnd: HWND, panel: &mut Panel, closing: bool) {
    if panel.closing == closing {
        return;
    }
    panel.closing = closing;
    if closing && !panel.animate_visibility {
        let _ = DestroyWindow(hwnd);
        return;
    }
    panel.collapse_from = panel.genie.presented();
    panel.anim_start = if panel.animate_visibility {
        Instant::now()
    } else {
        Instant::now() - GENIE_DURATION
    };
    panel.animating = true;
    if panel.drag_target.is_some() {
        panel.drag_target = None;
        let _ = ReleaseCapture();
    }
    render_frame(panel, false, Instant::now());
    wake_owner(panel);
    if !closing && IsWindowVisible(hwnd).as_bool() {
        let _ = SetForegroundWindow(hwnd);
    }
}

unsafe fn handle_press(hwnd: HWND, panel: &mut Panel, x: f32, y: f32) {
    let lay = main_layout_for_panel(panel);
    match action_at(panel, x, y) {
        PanelAction::ToggleMute => {
            if let Some(muted) = panel.audio.as_ref().map(|audio| {
                let muted = !audio.muted();
                audio.set_muted(muted);
                muted
            }) {
                panel.vol_muted = muted;
            }
            render(panel);
        }
        PanelAction::StartVolumeDrag => {
            panel.drag_target = Some(DragTarget::Volume);
            let _ = SetCapture(hwnd);
            apply_slider(panel, &lay, DragTarget::Volume, x, y);
            render(panel);
        }
        PanelAction::StartBrightnessDrag => {
            panel.drag_target = Some(DragTarget::Brightness);
            let _ = SetCapture(hwnd);
            apply_slider(panel, &lay, DragTarget::Brightness, x, y);
            render(panel);
        }
        _ => {}
    }
}

unsafe fn apply_slider(panel: &mut Panel, lay: &Layout, target: DragTarget, x: f32, y: f32) {
    let Some((x, _)) = panel.genie.source_point(x, y) else {
        return;
    };
    match target {
        DragTarget::Volume => {
            let bar = lay.vol_bar;
            let level = ((x - bar.left) / (bar.right - bar.left)).clamp(0.0, 1.0);
            if let Some(audio) = &panel.audio {
                audio.set_level(level);
                if level > 0.0 {
                    panel.vol_muted = false;
                }
            }
            panel.vol_level = level;
        }
        DragTarget::Brightness => {
            if let Some(bar) = lay.bright_bar {
                let level = ((x - bar.left) / (bar.right - bar.left)).clamp(0.0, 1.0);
                let percent = (level * 100.0).round().clamp(0.0, 100.0) as u8;
                panel.brightness_state.level = percent;
                if let Some(ctrl) = &panel.brightness {
                    ctrl.set_level(percent);
                }
            }
        }
    }
}

unsafe fn handle_release(hwnd: HWND, panel: &mut Panel, x: f32, y: f32) {
    if let Some(target) = panel.drag_target.take() {
        let _ = ReleaseCapture();
        apply_slider(panel, &main_layout_for_panel(panel), target, x, y);
        render(panel);
        return;
    }
    let action = action_at(panel, x, y);
    run_action(hwnd, panel, action);
}

fn action_at(panel: &Panel, x: f32, y: f32) -> PanelAction {
    let lay = main_layout_for_panel(panel);
    let Some((x, y)) = panel.genie.source_point(x, y) else {
        return PanelAction::None;
    };
    let y = y - panel.presented_view_offset.get();
    match panel.view {
        PanelView::Main => main_action_at(&lay, x, y),
        PanelView::Audio => audio_action_at(
            &panel.audio_devices,
            panel.width,
            panel.height,
            panel.dpi,
            x,
            y,
        ),
        PanelView::Battery => battery_action_at(&lay, x, y),
        PanelView::Network => network_action_at_for_selection(
            &panel.wifi_networks,
            panel.selected_wifi,
            panel.width,
            panel.height,
            panel.dpi,
            x,
            y,
        ),
        PanelView::Bluetooth => bluetooth_action_at(
            &panel.bluetooth_devices,
            panel.width,
            panel.height,
            panel.dpi,
            x,
            y,
        ),
        PanelView::Input => input_action_at(
            &panel.input_methods,
            panel.width,
            panel.height,
            panel.dpi,
            x,
            y,
        ),
    }
}

#[cfg(test)]
fn quick_button_count() -> usize {
    BUTTON_LABELS.len()
}

unsafe fn start_wifi_status_refresh(hwnd: HWND, panel: &mut Panel) {
    panel.wifi_pending_refreshes = WIFI_REFRESH_TICKS;
    let _ = SetTimer(hwnd, WIFI_REFRESH_TIMER, WIFI_REFRESH_INTERVAL_MS, None);
}

unsafe fn handle_wifi_status_refresh(hwnd: HWND, panel: &mut Panel) {
    if panel.view != PanelView::Network {
        panel.wifi_pending_refreshes = 0;
        let _ = KillTimer(hwnd, WIFI_REFRESH_TIMER);
        return;
    }
    if panel.wifi_pending_refreshes == 0 {
        let _ = KillTimer(hwnd, WIFI_REFRESH_TIMER);
        return;
    }
    panel.wifi_pending_refreshes -= 1;
    let old_rows = visible_network_row_count(&panel.wifi_networks);
    panel.wifi_networks = sysctl::wifi_networks();
    if panel
        .wifi_networks
        .networks
        .iter()
        .any(|network| network.connected)
    {
        panel.wifi_message = panel.wifi_networks.status.clone();
        panel.wifi_pending_refreshes = 0;
        let _ = KillTimer(hwnd, WIFI_REFRESH_TIMER);
    } else if panel.wifi_pending_refreshes == 0 {
        panel.wifi_message = Some("连接状态仍在更新，稍后可刷新确认".to_string());
        let _ = KillTimer(hwnd, WIFI_REFRESH_TIMER);
    }
    if visible_network_row_count(&panel.wifi_networks) != old_rows {
        set_panel_view(hwnd, panel, PanelView::Network);
    } else {
        render(panel);
    }
}

unsafe fn run_action(hwnd: HWND, panel: &mut Panel, action: PanelAction) {
    match action {
        PanelAction::None
        | PanelAction::ToggleMute
        | PanelAction::StartVolumeDrag
        | PanelAction::StartBrightnessDrag => {}
        PanelAction::ShowAudioPanel => {
            panel.audio_devices = sysctl::audio_devices();
            set_panel_view(hwnd, panel, PanelView::Audio);
        }
        PanelAction::ShowNetworkPanel => {
            panel.wifi_networks = sysctl::wifi_networks();
            panel.selected_wifi = None;
            panel.wifi_password.clear();
            panel.wifi_password_active = false;
            panel.wifi_message = panel.wifi_networks.status.clone();
            set_panel_view(hwnd, panel, PanelView::Network);
        }
        PanelAction::ShowBluetoothPanel => {
            panel.bluetooth_devices = sysctl::bluetooth_devices();
            panel.bluetooth_message = panel.bluetooth_devices.status.clone();
            set_panel_view(hwnd, panel, PanelView::Bluetooth);
        }
        PanelAction::ShowInputPanel => {
            panel.input_methods = sysctl::input_methods();
            panel.input_message = panel.input_methods.status.clone();
            set_panel_view(hwnd, panel, PanelView::Input);
        }
        PanelAction::OpenSystemAlert => match panel.system_status.dot_kind() {
            Some(StatusDotKind::Camera) => {
                sysctl::open_privacy_camera_settings();
                let _ = DestroyWindow(hwnd);
            }
            Some(StatusDotKind::Microphone) => {
                sysctl::open_privacy_microphone_settings();
                let _ = DestroyWindow(hwnd);
            }
            Some(StatusDotKind::LowBattery) => {
                panel.battery = sysctl::battery();
                set_panel_view(hwnd, panel, PanelView::Battery);
            }
            Some(StatusDotKind::NetworkOffline) => {
                run_action(hwnd, panel, PanelAction::ShowNetworkPanel);
            }
            None => {}
        },
        PanelAction::ToggleSystemTheme => {
            let next = !panel.system_light;
            if sysctl::set_system_light_theme(next) {
                panel.system_light = next;
                render(panel);
            }
        }
        PanelAction::ToggleDoNotDisturb => {
            panel.do_not_disturb = crate::toggle_do_not_disturb(panel.owner);
            render(panel);
        }
        PanelAction::ToggleDesktopIcons => {
            panel.hide_desktop_icons = crate::toggle_hide_desktop_icons(panel.owner);
            render(panel);
        }
        PanelAction::CycleKeepAwake => {
            panel.keep_awake = crate::cycle_keep_awake(panel.owner);
            render(panel);
        }
        PanelAction::ToggleMicMute => {
            if let Some(current) = panel.mic_muted {
                if let Some(next) = sysctl::set_mic_muted(!current) {
                    panel.mic_muted = Some(next);
                    render(panel);
                }
            }
        }
        PanelAction::OpenScreenshot => {
            let _ = DestroyWindow(hwnd);
            sysctl::open_screenshot();
        }
        PanelAction::OpenDisplayProject => {
            let _ = DestroyWindow(hwnd);
            sysctl::open_display_project();
        }
        PanelAction::OpenDockSettings => {
            let owner = panel.owner;
            let _ = DestroyWindow(hwnd);
            if !owner.is_invalid() {
                crate::settings_window::open(owner);
            }
        }
        PanelAction::MediaPrev => {
            if let Some(media) = &panel.media {
                media.send(MediaCommand::Previous);
            }
        }
        PanelAction::MediaPlayPause => {
            if let Some(media) = &panel.media {
                media.send(MediaCommand::TogglePlayPause);
            }
        }
        PanelAction::MediaNext => {
            if let Some(media) = &panel.media {
                media.send(MediaCommand::Next);
            }
        }
        PanelAction::ShowBatteryPanel => {
            panel.battery = sysctl::battery();
            set_panel_view(hwnd, panel, PanelView::Battery);
        }
        PanelAction::LockScreen => {
            let _ = DestroyWindow(hwnd);
            let _ = sysctl::lock_workstation();
        }
        PanelAction::TurnOffDisplay => {
            let _ = DestroyWindow(hwnd);
            sysctl::turn_off_display();
        }
        PanelAction::RefreshWifi => {
            panel.wifi_networks = sysctl::wifi_networks();
            panel.selected_wifi = None;
            panel.wifi_password.clear();
            panel.wifi_password_active = false;
            start_wifi_status_refresh(hwnd, panel);
            panel.wifi_message = panel.wifi_networks.status.clone();
            set_panel_view(hwnd, panel, PanelView::Network);
        }
        PanelAction::RefreshBluetooth => {
            panel.bluetooth_devices = sysctl::bluetooth_devices();
            panel.bluetooth_message = panel.bluetooth_devices.status.clone();
            set_panel_view(hwnd, panel, PanelView::Bluetooth);
        }
        PanelAction::ConnectWifi { index } => {
            let Some(network) = panel.wifi_networks.networks.get(index).cloned() else {
                return;
            };
            match sysctl::connect_wifi(&network, None) {
                Ok(()) => {
                    panel.wifi_message = Some(format!("正在连接 {}", network.ssid));
                    panel.wifi_networks = sysctl::wifi_networks();
                    start_wifi_status_refresh(hwnd, panel);
                }
                Err(error) => panel.wifi_message = Some(error),
            }
            panel.selected_wifi = None;
            panel.wifi_password.clear();
            panel.wifi_password_active = false;
            set_panel_view(hwnd, panel, PanelView::Network);
        }
        PanelAction::SelectWifiForPassword { index } => {
            let Some(network) = panel.wifi_networks.networks.get(index) else {
                return;
            };
            let ssid = network.ssid.clone();
            panel.wifi_pending_refreshes = 0;
            let _ = KillTimer(hwnd, WIFI_REFRESH_TIMER);
            panel.selected_wifi = Some(index);
            panel.wifi_password.clear();
            panel.wifi_password_active = true;
            panel.wifi_message = Some(format!("输入 {} 的密码", ssid));
            set_panel_view(hwnd, panel, PanelView::Network);
        }
        PanelAction::FocusWifiPassword => {
            panel.wifi_password_active = true;
            render(panel);
        }
        PanelAction::ConnectSelectedWifi => {
            let Some(index) = panel.selected_wifi else {
                return;
            };
            let Some(network) = panel.wifi_networks.networks.get(index).cloned() else {
                return;
            };
            if panel.wifi_password.trim().is_empty() {
                panel.wifi_message = Some("请输入网络密码".to_string());
                panel.wifi_password_active = true;
                render(panel);
                return;
            }
            match sysctl::connect_wifi(&network, Some(&panel.wifi_password)) {
                Ok(()) => {
                    panel.wifi_message = Some(format!("正在连接 {}", network.ssid));
                    panel.wifi_networks = sysctl::wifi_networks();
                    panel.selected_wifi = None;
                    panel.wifi_password.clear();
                    panel.wifi_password_active = false;
                    start_wifi_status_refresh(hwnd, panel);
                    set_panel_view(hwnd, panel, PanelView::Network);
                }
                Err(error) => {
                    panel.wifi_message = Some(error);
                    panel.wifi_password_active = true;
                    render(panel);
                }
            }
        }
        PanelAction::OpenBluetoothDevice { index } => {
            let name = panel
                .bluetooth_devices
                .devices
                .get(index)
                .map(|device| device.name.clone());
            if let Some(name) = name {
                panel.bluetooth_message = Some(format!("正在打开 {} 的蓝牙设置", name));
            }
            sysctl::open_bluetooth_settings();
            let _ = DestroyWindow(hwnd);
        }
        PanelAction::SelectInputMethod { index } => {
            let Some(method) = panel.input_methods.methods.get(index).cloned() else {
                return;
            };
            if sysctl::select_input_method(&method) {
                panel.input_methods = sysctl::input_methods();
                panel.input_message = Some(format!("已切换到 {}", method.label));
                set_panel_view(hwnd, panel, PanelView::Input);
            } else {
                panel.input_message = Some("切换失败，请使用 Win + Space".to_string());
                render(panel);
            }
        }
        PanelAction::CycleInputMethod => {
            sysctl::switch_input_method();
            panel.input_methods = sysctl::input_methods();
            panel.input_message = Some("已请求切换输入法".to_string());
            set_panel_view(hwnd, panel, PanelView::Input);
        }
        PanelAction::OpenDateTimeSettings => {
            sysctl::open_date_time_settings();
            let _ = DestroyWindow(hwnd);
        }
        PanelAction::OpenNetworkSettings => {
            panel.wifi_password.clear();
            panel.wifi_password_active = false;
            sysctl::open_uri("ms-settings:network-status");
            let _ = DestroyWindow(hwnd);
        }
        PanelAction::OpenBluetoothSettings => {
            sysctl::open_bluetooth_settings();
            let _ = DestroyWindow(hwnd);
        }
        PanelAction::OpenInputSettings => {
            sysctl::open_input_settings();
            let _ = DestroyWindow(hwnd);
        }
        PanelAction::BackToMain => {
            if panel.view == PanelView::Network {
                panel.wifi_summary = sysctl::wifi_summary();
                panel.wifi_pending_refreshes = 0;
                let _ = KillTimer(hwnd, WIFI_REFRESH_TIMER);
            }
            panel.wifi_password.clear();
            panel.wifi_password_active = false;
            panel.selected_wifi = None;
            set_panel_view(hwnd, panel, PanelView::Main);
        }
        PanelAction::OpenSoundSettings => {
            sysctl::open_sound_settings();
            let _ = DestroyWindow(hwnd);
        }
        PanelAction::OpenBatterySaverSettings => {
            sysctl::open_battery_saver_settings();
            let _ = DestroyWindow(hwnd);
        }
        PanelAction::OpenPowerSettings => {
            sysctl::open_power_settings();
            let _ = DestroyWindow(hwnd);
        }
        PanelAction::SelectAudioDevice { flow, index } => {
            let device = match flow {
                sysctl::AudioFlow::Output => panel.audio_devices.outputs.get(index),
                sysctl::AudioFlow::Input => panel.audio_devices.inputs.get(index),
            };
            let Some(device) = device else {
                return;
            };
            if sysctl::set_default_audio_device(flow, &device.id) {
                panel.audio_devices = sysctl::audio_devices();
                if flow == sysctl::AudioFlow::Output {
                    panel.audio = AudioControl::open();
                    let (vol_level, vol_muted) = panel
                        .audio
                        .as_ref()
                        .map(|audio| (audio.level(), audio.muted()))
                        .unwrap_or((panel.vol_level, panel.vol_muted));
                    panel.vol_level = vol_level;
                    panel.vol_muted = vol_muted;
                } else {
                    panel.mic_muted = sysctl::mic_muted();
                }
                set_panel_view(hwnd, panel, PanelView::Audio);
            } else {
                sysctl::open_sound_settings();
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

unsafe fn main_panel_height_for_panel(panel: &Panel) -> f32 {
    main_panel_height(
        panel.system_status.is_active(),
        panel.brightness_state.available,
        panel.media_state.active,
    )
}

unsafe fn resize_main_panel(hwnd: HWND, panel: &mut Panel) {
    if panel.view != PanelView::Main {
        return;
    }
    let width_i = (PANEL_W * panel.dpi).round() as i32;
    let height_i = (main_panel_height_for_panel(panel) * panel.dpi).round() as i32;
    if width_i as f32 == panel.width && height_i as f32 == panel.height {
        return;
    }
    let mut wr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_ok() {
        let mut x = wr.left;
        let mut y = panel.anchor_bottom - height_i;
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = MonitorFromPoint(
            POINT {
                x: wr.left + (wr.right - wr.left) / 2,
                y: panel.anchor_bottom,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let margin = (WORK_MARGIN * panel.dpi) as i32;
            x = crate::geometry::fit_axis(x, width_i, info.rcWork.left, info.rcWork.right, margin);
            y = crate::geometry::fit_axis(y, height_i, info.rcWork.top, info.rcWork.bottom, margin);
        }
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, width_i, height_i, SWP_NOACTIVATE);
    }
    if let Err(error) = panel.glass.resize(width_i as u32, height_i as u32) {
        crate::glass::report_present_error(
            panel.owner,
            hwnd,
            "控制中心 GPU 调整尺寸失败",
            error,
            &RENDER_ERROR_POSTED,
        );
        return;
    }
    panel.genie.resize(width_i, height_i);
    panel.width = width_i as f32;
    panel.height = height_i as f32;
    let _ = panel.glass.update_backdrop(
        (0.0, 0.0, panel.width, panel.height),
        panel.palette.radius * panel.dpi,
        if panel.palette.uses_backdrop
            && panel.glass.has_backdrop()
            && panel.genie.presented() <= 0.0005
        {
            1.0
        } else {
            0.0
        },
    );
}

unsafe fn set_panel_view(hwnd: HWND, panel: &mut Panel, view: PanelView) {
    let (width, height) = if view == PanelView::Main {
        (
            PANEL_W * panel.dpi,
            main_panel_height_for_panel(panel) * panel.dpi,
        )
    } else {
        panel_size_for_view(
            view,
            panel.dpi,
            &panel.audio_devices,
            &panel.wifi_networks,
            panel.selected_wifi,
            &panel.bluetooth_devices,
            &panel.input_methods,
        )
    };
    let width_i = width.round() as i32;
    let height_i = height.round() as i32;
    let mut wr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_ok() {
        let mut x = wr.left;
        let mut y = panel.anchor_bottom - height_i;
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = MonitorFromPoint(
            POINT {
                x: wr.left + (wr.right - wr.left) / 2,
                y: panel.anchor_bottom,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let margin = (WORK_MARGIN * panel.dpi) as i32;
            x = crate::geometry::fit_axis(x, width_i, info.rcWork.left, info.rcWork.right, margin);
            y = crate::geometry::fit_axis(y, height_i, info.rcWork.top, info.rcWork.bottom, margin);
        }
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, width_i, height_i, SWP_NOACTIVATE);
    } else {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            width_i,
            height_i,
            SWP_NOACTIVATE | SWP_NOMOVE,
        );
    }
    if width_i as f32 != panel.width || height_i as f32 != panel.height {
        if let Err(error) = panel.glass.resize(width_i as u32, height_i as u32) {
            crate::glass::report_present_error(
                panel.owner,
                hwnd,
                "控制中心 GPU 调整尺寸失败",
                error,
                &RENDER_ERROR_POSTED,
            );
            return;
        }
        panel.genie.resize(width_i, height_i);
    }
    let switching_page = panel.view != view;
    if switching_page {
        panel.anim_start = Instant::now() - GENIE_DURATION;
    }
    panel.animating =
        !panel.reduced_motion && (switching_page || panel.anim_start.elapsed() < GENIE_DURATION);
    panel.view_direction = view_switch_direction(panel.view, view);
    panel.view = view;
    panel.width = width_i as f32;
    panel.height = height_i as f32;
    panel.hovered = PanelAction::None;
    panel.drag_target = None;
    panel.view_anim_start = Instant::now()
        - Duration::from_secs_f32(if panel.reduced_motion || !switching_page {
            1.0
        } else {
            view_switch_initial_animation_elapsed_secs()
        });
    render(panel);
    wake_owner(panel);
}

unsafe fn handle_move(panel: &mut Panel, x: f32, y: f32) {
    let lay = main_layout_for_panel(panel);
    if let Some(target) = panel.drag_target {
        apply_slider(panel, &lay, target, x, y);
        render(panel);
        return;
    }
    let hovered = action_at(panel, x, y);
    if hovered != panel.hovered {
        panel.hovered = hovered;
        render(panel);
    }
}

/// Prepare the card and its first frame while its window is still hidden.
unsafe fn create_panel(
    dock_hwnd: HWND,
    anchor_cx: i32,
    anchor_top: i32,
    button_width: i32,
    animate_open: bool,
) -> Option<HWND> {
    RENDER_ERROR_POSTED.store(false, Ordering::Relaxed);
    let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
    let class_name = w!("FeatherDockControlCenter");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassExW(&wc);

    let work = crate::geometry::work_area(anchor_cx, anchor_top);
    let dpi = panel_scale(
        GetDpiForWindow(dock_hwnd).max(96) as f32 / 96.0,
        work.right - work.left,
        work.bottom - work.top,
    );
    let system_status = crate::dock_system_status(dock_hwnd);
    let (logical_w, logical_h) = (
        PANEL_W * dpi,
        main_panel_height(system_status.is_active(), false, false) * dpi,
    );
    let width = logical_w.round() as i32;
    let height = logical_h.round() as i32;

    let mut x = anchor_cx - width / 2;
    let mut y = anchor_top - height - (10.0 * dpi) as i32;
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
    if GetMonitorInfoW(monitor, &mut info).as_bool() {
        let margin = (WORK_MARGIN * dpi) as i32;
        x = crate::geometry::fit_axis(x, width, info.rcWork.left, info.rcWork.right, margin);
        y = crate::geometry::fit_axis(y, height, info.rcWork.top, info.rcWork.bottom, margin);
    }

    let hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
        class_name,
        w!("FeatherDock 控制中心"),
        WS_POPUP,
        x,
        y,
        width,
        height,
        None,
        None,
        instance,
        None,
    )
    .ok()?;

    let theme = crate::dock_theme(dock_hwnd);
    let palette = theme.panel_palette();
    let shared = crate::dock_shared_gpu(dock_hwnd);
    let glass = match Glass::new(
        hwnd,
        width as u32,
        height as u32,
        shared.as_ref().map(|(d3d, d2d)| (d3d, d2d)),
        palette.uses_backdrop,
    ) {
        Ok(glass) => glass,
        Err(error) => {
            crate::error_log::write("控制中心 GPU 初始化失败", &error);
            let _ = DestroyWindow(hwnd);
            return None;
        }
    };

    let (brush, icons, badge_icons, title, label, small, micro, status_right, centered) =
        match resources(glass.dc(), dpi) {
            Ok(resources) => resources,
            Err(error) => {
                crate::error_log::write("控制中心字体初始化失败", &error);
                let _ = DestroyWindow(hwnd);
                return None;
            }
        };

    let audio = AudioControl::open();
    let (vol_level, vol_muted) = audio
        .as_ref()
        .map(|a| (a.level(), a.muted()))
        .unwrap_or((0.0, false));
    let panel = Box::into_raw(Box::new(Panel {
        owner: dock_hwnd,
        palette,
        glass,
        brush,
        icons,
        badge_icons,
        title,
        label,
        small,
        micro,
        status_right,
        centered,
        view: PanelView::Main,
        audio,
        audio_devices: sysctl::audio_devices(),
        wifi_networks: sysctl::WifiNetworks::default(),
        wifi_summary: sysctl::wifi_summary(),
        bluetooth_devices: sysctl::bluetooth_devices(),
        input_methods: sysctl::input_methods(),
        selected_wifi: None,
        wifi_password: String::new(),
        wifi_password_active: false,
        wifi_message: None,
        wifi_pending_refreshes: 0,
        bluetooth_message: None,
        input_message: None,
        vol_level,
        vol_muted,
        mic_muted: sysctl::mic_muted(),
        brightness: None,
        brightness_state: BrightnessState::default(),
        media: None,
        media_state: MediaSnapshot::default(),
        media_bitmap: None,
        media_bitmap_rev: 0,
        system_light: sysctl::system_uses_light_theme(),
        do_not_disturb: crate::dock_do_not_disturb(dock_hwnd),
        hide_desktop_icons: crate::dock_hide_desktop_icons(dock_hwnd),
        system_status,
        keep_awake: crate::dock_keep_awake_status(dock_hwnd),
        battery: sysctl::battery(),
        clock: sysctl::clock(),
        dpi,
        width: width as f32,
        height: height as f32,
        anchor_bottom: y + height,
        hovered: PanelAction::None,
        drag_target: None,
        reduced_motion: crate::dock_layout(dock_hwnd).reduce_motion,
        genie: PanelGenie::new(width, height, anchor_cx - x, button_width),
        animate_visibility: animate_open,
        closing: false,
        collapse_from: 1.0,
        animating: animate_open,
        presented_view_offset: Cell::new(0.0),
        presented_frosted: Cell::new(false),
        anim_start: if animate_open {
            Instant::now()
        } else {
            Instant::now() - GENIE_DURATION
        },
        view_anim_start: Instant::now() - Duration::from_secs(1),
        view_direction: 1.0,
    }));
    (*panel).brightness = Some(BrightnessControl::start(
        hwnd,
        monitor,
        WM_CC_BRIGHTNESS_READY,
    ));
    (*panel).media = Some(MediaController::start(hwnd, WM_CC_MEDIA_READY));
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, panel as isize);
    PANEL_HWND.store(hwnd.0 as isize, Ordering::Relaxed);

    render(&*panel);
    Some(hwnd)
}

#[allow(clippy::type_complexity)]
unsafe fn resources(
    dc: &ID2D1DeviceContext,
    dpi: f32,
) -> Result<(
    ID2D1SolidColorBrush,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
)> {
    let brush = dc.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)?;
    let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

    let make =
        |size, weight, align| crate::panel_chrome::text_format(&dwrite, size * dpi, weight, align);
    let icons = crate::panel_chrome::icon_format(&dwrite, 14.0 * dpi)?;
    let badge_icons = crate::panel_chrome::icon_format(&dwrite, 12.0 * dpi)?;
    let title = make(
        crate::panel_chrome::FONT_TITLE,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        DWRITE_TEXT_ALIGNMENT_LEADING,
    )?;
    let label = make(
        crate::panel_chrome::FONT_BODY,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        DWRITE_TEXT_ALIGNMENT_LEADING,
    )?;
    let small = make(
        crate::panel_chrome::FONT_CAPTION,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_TEXT_ALIGNMENT_LEADING,
    )?;
    let micro = make(
        crate::panel_chrome::FONT_MICRO,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_TEXT_ALIGNMENT_LEADING,
    )?;
    let status_right = make(
        STATUS_VALUE_FONT_SIZE,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_TEXT_ALIGNMENT_TRAILING,
    )?;
    let centered = make(
        crate::panel_chrome::FONT_CAPTION,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        DWRITE_TEXT_ALIGNMENT_CENTER,
    )?;
    Ok((
        brush,
        icons,
        badge_icons,
        title,
        label,
        small,
        micro,
        status_right,
        centered,
    ))
}

/// Request normal window closure without destroying state inside the caller.
pub unsafe fn hide() {
    let raw = PANEL_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        let hwnd = HWND(raw as *mut c_void);
        if IsWindow(hwnd).as_bool() {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

pub unsafe fn refresh_keep_awake(status: KeepAwakeStatus) {
    let raw = PANEL_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Panel;
    if ptr.is_null() {
        return;
    }
    let panel = &mut *ptr;
    if panel.keep_awake != status {
        panel.keep_awake = status;
        if panel.view == PanelView::Main {
            render(panel);
        }
    }
}

pub unsafe fn sync_volume(level: f32, muted: bool) {
    let raw = PANEL_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Panel;
    if ptr.is_null() {
        return;
    }
    let panel = &mut *ptr;
    if (panel.vol_level - level).abs() > 1e-4 || panel.vol_muted != muted {
        panel.vol_level = level;
        panel.vol_muted = muted;
        if panel.view == PanelView::Main {
            render(panel);
        }
    }
}

pub unsafe fn refresh_do_not_disturb(dnd: bool) {
    let raw = PANEL_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Panel;
    if ptr.is_null() {
        return;
    }
    let panel = &mut *ptr;
    if panel.do_not_disturb != dnd {
        panel.do_not_disturb = dnd;
        if panel.view == PanelView::Main {
            render(panel);
        }
    }
}

pub unsafe fn refresh_hide_desktop_icons(hidden: bool) {
    let raw = PANEL_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Panel;
    if ptr.is_null() {
        return;
    }
    let panel = &mut *ptr;
    if panel.hide_desktop_icons != hidden {
        panel.hide_desktop_icons = hidden;
        if panel.view == PanelView::Main {
            render(panel);
        }
    }
}

pub unsafe fn refresh_system_status(status: SystemStatus) {
    let raw = PANEL_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Panel;
    if ptr.is_null() {
        return;
    }
    let panel = &mut *ptr;
    if panel.system_status != status {
        panel.system_status = status;
        if panel.view == PanelView::Main {
            resize_main_panel(hwnd, panel);
            render(panel);
        }
    }
}

/// Release the popup's GPU resources before the owner enters exit cleanup.
pub unsafe fn shutdown() {
    RENDER_ERROR_POSTED.store(false, Ordering::Relaxed);
    let raw = PANEL_HWND.swap(0, Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    if IsWindow(hwnd).as_bool() {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Panel;
        if !ptr.is_null() {
            (*ptr).owner = HWND::default();
        }
        let _ = DestroyWindow(hwnd);
    }
}

/// Toggle the control center anchored above a dock button. Closes it if open;
/// otherwise opens it (unless we *just* closed it via click-away, to avoid flicker).
pub unsafe fn toggle(
    dock_hwnd: HWND,
    anchor_cx: i32,
    anchor_top: i32,
    button_width: i32,
    animate_open: bool,
) {
    if suppress_dock_toggle(
        CLICK_AWAY_CLOSED_TICK.swap(0, Ordering::Relaxed),
        GetTickCount(),
    ) {
        return;
    }
    let existing = PANEL_HWND.load(Ordering::Relaxed);
    if existing != 0 {
        let hwnd = HWND(existing as *mut c_void);
        if IsWindow(hwnd).as_bool() {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Panel;
            if let Some(panel) = ptr.as_mut() {
                panel.animate_visibility = animate_open;
                transition_visibility(hwnd, panel, !panel.closing);
            }
            return;
        }
    }
    if let Some(hwnd) = create_panel(dock_hwnd, anchor_cx, anchor_top, button_width, animate_open) {
        if crate::fullscreen_app_present(dock_hwnd) {
            let _ = DestroyWindow(hwnd);
            return;
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = PostMessageW(dock_hwnd, crate::WM_ANIMATION_WAKE, WPARAM(0), LPARAM(0));
    }
}

fn handle_wifi_password_char(panel: &mut Panel, ch: u32) -> bool {
    if panel.view != PanelView::Network || !panel.wifi_password_active {
        return false;
    }
    if ch < 0x20 || ch == 0x7f {
        return false;
    }
    let Some(ch) = char::from_u32(ch) else {
        return false;
    };
    if panel.wifi_password.chars().count() < 63 {
        panel.wifi_password.push(ch);
        panel.wifi_message = None;
    }
    true
}

fn handle_wifi_password_backspace(panel: &mut Panel) -> bool {
    if panel.view != PanelView::Network || !panel.wifi_password_active {
        return false;
    }
    panel.wifi_password.pop();
    panel.wifi_message = None;
    true
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Panel;
        match msg {
            WM_NCHITTEST if !ptr.is_null() && (*ptr).closing => LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE if !ptr.is_null() && (*ptr).closing => {
                LRESULT(MA_NOACTIVATEANDEAT as isize)
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_KEYDOWN | WM_CHAR | WM_TIMER
                if !ptr.is_null() && (*ptr).closing =>
            {
                LRESULT(0)
            }
            WM_CC_BRIGHTNESS_READY if !ptr.is_null() => {
                let panel = &mut *ptr;
                if let Some(ctrl) = &panel.brightness {
                    let next = ctrl.snapshot();
                    if panel.brightness_state != next {
                        panel.brightness_state = next;
                        if panel.view == PanelView::Main {
                            resize_main_panel(hwnd, panel);
                            render(panel);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_CC_MEDIA_READY if !ptr.is_null() => {
                let panel = &mut *ptr;
                if let Some(media) = &panel.media {
                    let next = media.snapshot();
                    if next.thumb_revision != panel.media_bitmap_rev {
                        panel.media_bitmap = next.thumbnail.as_ref().and_then(|thumb| {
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
                            panel
                                .glass
                                .dc()
                                .CreateBitmap(
                                    D2D_SIZE_U {
                                        width: thumb.width,
                                        height: thumb.height,
                                    },
                                    Some(thumb.bgra.as_ptr().cast()),
                                    thumb.width * 4,
                                    &props,
                                )
                                .ok()
                        });
                        panel.media_bitmap_rev = next.thumb_revision;
                    }
                    panel.media_state = next;
                    if panel.view == PanelView::Main {
                        resize_main_panel(hwnd, panel);
                        render(panel);
                    }
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == WIFI_REFRESH_TIMER => {
                if !ptr.is_null() {
                    handle_wifi_status_refresh(hwnd, &mut *ptr);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE if !ptr.is_null() => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                handle_move(&mut *ptr, x, y);
                LRESULT(0)
            }
            WM_LBUTTONDOWN if !ptr.is_null() => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                handle_press(hwnd, &mut *ptr, x, y);
                LRESULT(0)
            }
            WM_LBUTTONUP if !ptr.is_null() => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                handle_release(hwnd, &mut *ptr, x, y);
                LRESULT(0)
            }
            WM_ACTIVATE => {
                let inactive = (wparam.0 & 0xFFFF) == 0;
                if inactive {
                    if let Some(panel) =
                        ptr.as_mut().filter(|p| !p.closing && !p.owner.is_invalid())
                    {
                        let next = HWND(lparam.0 as *mut c_void);
                        let to_dock = click_away_targets_dock(inactive, panel.owner, next);
                        let tick = if to_dock { GetTickCount() } else { 0 };
                        CLICK_AWAY_CLOSED_TICK.store(tick, Ordering::Relaxed);
                        if !to_dock && crate::fullscreen_app_present(panel.owner) {
                            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                        } else {
                            transition_visibility(hwnd, panel, true);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_CHAR if !ptr.is_null() => {
                if handle_wifi_password_char(&mut *ptr, wparam.0 as u32) {
                    render(&*ptr);
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_KEYDOWN if !ptr.is_null() && wparam.0 == VK_BACK.0 as usize => {
                if handle_wifi_password_backspace(&mut *ptr) {
                    render(&*ptr);
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_KEYDOWN if !ptr.is_null() && wparam.0 == VK_RETURN.0 as usize => {
                if (*ptr).view == PanelView::Network && (*ptr).wifi_password_active {
                    run_action(hwnd, &mut *ptr, PanelAction::ConnectSelectedWifi);
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
                if let Some(panel) = ptr.as_mut().filter(|panel| panel.view != PanelView::Main) {
                    if panel.view == PanelView::Network && panel.selected_wifi.is_some() {
                        panel.selected_wifi = None;
                        panel.wifi_password.clear();
                        panel.wifi_password_active = false;
                        panel.wifi_message = None;
                        set_panel_view(hwnd, panel, PanelView::Network);
                    } else {
                        run_action(hwnd, panel, PanelAction::BackToMain);
                    }
                } else if let Some(panel) = ptr.as_mut() {
                    transition_visibility(hwnd, panel, true);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = KillTimer(hwnd, WIFI_REFRESH_TIMER);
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
    use super::*;

    #[test]
    fn control_toggle_keeps_the_window_until_the_last_genie_frame() {
        unsafe {
            let owner = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                None,
                WS_OVERLAPPED,
                0,
                0,
                1,
                1,
                HWND_MESSAGE,
                None,
                GetModuleHandleW(None).unwrap(),
                None,
            )
            .unwrap();
            let hwnd = create_panel(owner, 300, 700, 48, false).expect("hidden control center");
            assert!(!IsWindowVisible(hwnd).as_bool());
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Panel;
            set_panel_view(hwnd, &mut *ptr, PanelView::Battery);
            let page_height = (*ptr).height;
            let view_end = (*ptr).view_anim_start + Duration::from_secs(1);
            animate(hwnd, &mut *ptr, view_end);
            assert_eq!((*ptr).genie.presented(), 0.0);

            toggle(owner, 300, 700, 48, true);
            assert!(owns_window(hwnd));
            assert!((*ptr).closing);
            let middle = (*ptr).anim_start + Duration::from_millis(65);
            assert!(animate(hwnd, &mut *ptr, middle));
            let collapse = (*ptr).genie.presented();
            assert!((collapse - 0.5).abs() < 0.001);
            assert!((*ptr)
                .genie
                .source_point(100.0, page_height - 1.0)
                .is_some());
            assert!((*ptr)
                .genie
                .source_point(100.0, page_height + 1.0)
                .is_none());

            toggle(owner, 300, 700, 48, true);
            assert!(owns_window(hwnd));
            assert!(!(*ptr).closing);
            assert_eq!((*ptr).collapse_from, collapse);
            let open_end = (*ptr).anim_start + GENIE_DURATION;
            assert!(!animate(hwnd, &mut *ptr, open_end));
            assert_eq!((*ptr).genie.presented(), 0.0);
            SendMessageW(hwnd, WM_ACTIVATE, WPARAM(0), LPARAM(owner.0 as isize));
            assert!(owns_window(hwnd));
            assert!((*ptr).closing);
            toggle(owner, 300, 700, 48, true);
            assert!(owns_window(hwnd));
            assert!((*ptr).closing);
            let end = (*ptr).anim_start + Duration::from_millis(130);
            assert!(!animate(hwnd, &mut *ptr, end));
            assert!(!IsWindow(hwnd).as_bool());
            assert!(!animate_frame());
            let plain = create_panel(owner, 300, 700, 48, false).unwrap();
            toggle(owner, 300, 700, 48, false);
            assert!(!IsWindow(plain).as_bool());
            DestroyWindow(owner).unwrap();
        }
    }

    #[test]
    fn control_center_uses_shared_frame_loop_instead_of_animation_timer() {
        let source = include_str!("control_center.rs");
        let production = source
            .rsplit_once("#[cfg(test)]")
            .map(|(production, _)| production)
            .expect("control-center production source");

        assert!(production.contains("pub unsafe fn animate_frame()"));
        assert!(!production.contains("SetTimer(hwnd, 1, 16, None)"));
    }

    #[test]
    fn control_center_keeps_only_clear_system_quick_actions() {
        assert_eq!(quick_button_count(), 3);
        assert_eq!(BUTTON_LABELS, ["Wi-Fi", "蓝牙", "输入法"]);
        assert!(!BUTTON_LABELS.contains(&"托盘"));
    }

    #[test]
    fn main_panel_routes_bento_and_utility_targets() {
        let (w, h) = panel_size(PanelView::Main, 1.0);
        let lay = layout(w, h, 1.0);

        assert_eq!(
            main_action_at(&lay, lay.buttons[0].left + 4.0, lay.buttons[0].top + 4.0),
            PanelAction::ShowNetworkPanel
        );
        assert_eq!(
            main_action_at(&lay, lay.buttons[1].left + 4.0, lay.buttons[1].top + 4.0),
            PanelAction::ShowBluetoothPanel
        );
        assert_eq!(
            main_action_at(&lay, lay.buttons[2].left + 4.0, lay.buttons[2].top + 4.0),
            PanelAction::ShowInputPanel
        );
        assert_eq!(
            main_action_at(&lay, lay.dnd_button.left + 4.0, lay.dnd_button.top + 4.0),
            PanelAction::ToggleDoNotDisturb
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.theme_button.left + 4.0,
                lay.theme_button.top + 4.0
            ),
            PanelAction::ToggleSystemTheme
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.desktop_button.left + 4.0,
                lay.desktop_button.top + 4.0
            ),
            PanelAction::ToggleDesktopIcons
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.audio_button.left + 4.0,
                lay.audio_button.top + 4.0
            ),
            PanelAction::ShowAudioPanel
        );
        assert_eq!(
            main_action_at(&lay, lay.vol_glyph.left + 4.0, lay.vol_glyph.top + 4.0),
            PanelAction::ToggleMute
        );
        assert_eq!(
            main_action_at(&lay, lay.vol_bar.left + 4.0, lay.vol_bar.top + 4.0),
            PanelAction::StartVolumeDrag
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.util_buttons[0].left + 4.0,
                lay.util_buttons[0].top + 4.0
            ),
            PanelAction::CycleKeepAwake
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.util_buttons[1].left + 4.0,
                lay.util_buttons[1].top + 4.0
            ),
            PanelAction::ToggleMicMute
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.util_buttons[2].left + 4.0,
                lay.util_buttons[2].top + 4.0
            ),
            PanelAction::OpenScreenshot
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.util_buttons[3].left + 4.0,
                lay.util_buttons[3].top + 4.0
            ),
            PanelAction::OpenDisplayProject
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.battery_status.left + 4.0,
                lay.battery_status.top + 4.0
            ),
            PanelAction::ShowBatteryPanel
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.clock_status.left + 4.0,
                lay.clock_status.top + 4.0
            ),
            PanelAction::OpenDateTimeSettings
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.settings_button.left + 4.0,
                lay.settings_button.top + 4.0
            ),
            PanelAction::OpenDockSettings
        );
        let (follow_idle_title, follow_idle_sub) = keep_awake_copy(KeepAwakeStatus {
            mode: sysctl::KeepAwakeMode::FollowAgent,
            active: false,
            running_agents: 0,
        });
        assert!(follow_idle_title.contains("跟随 Agent"));
        assert!(follow_idle_sub.contains("空闲"));
        let (_, follow_active_sub) = keep_awake_copy(KeepAwakeStatus {
            mode: sysctl::KeepAwakeMode::FollowAgent,
            active: true,
            running_agents: 2,
        });
        assert!(follow_active_sub.contains("2 个任务运行中"));
        let (manual_title, _) = keep_awake_copy(KeepAwakeStatus {
            mode: sysctl::KeepAwakeMode::Manual,
            active: true,
            running_agents: 0,
        });
        assert!(manual_title.contains("常亮"));
        let (off_title, _) = keep_awake_copy(KeepAwakeStatus {
            mode: sysctl::KeepAwakeMode::Off,
            active: false,
            running_agents: 0,
        });
        assert!(off_title.contains("已关闭"));
    }

    #[test]
    fn battery_power_page_routes_lock_and_display_off() {
        let (w, h) = panel_size(PanelView::Battery, 1.0);
        let lay = layout(w, h, 1.0);
        assert_eq!(
            battery_action_at(&lay, lay.power_lock.left + 4.0, lay.power_lock.top + 4.0),
            PanelAction::LockScreen
        );
        assert_eq!(
            battery_action_at(
                &lay,
                lay.power_display_off.left + 4.0,
                lay.power_display_off.top + 4.0
            ),
            PanelAction::TurnOffDisplay
        );
        assert_eq!(
            battery_action_at(
                &lay,
                lay.battery_saver.left + 4.0,
                lay.battery_saver.top + 4.0
            ),
            PanelAction::OpenBatterySaverSettings
        );
        assert_eq!(
            battery_action_at(
                &lay,
                lay.power_settings.left + 4.0,
                lay.power_settings.top + 4.0
            ),
            PanelAction::OpenPowerSettings
        );
    }

    #[test]
    fn clock_text_fits_with_padding_at_each_scale() {
        unsafe {
            let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            for dpi in [0.75, 1.0, 1.5, 2.0, 2.5] {
                let (width, height) = panel_size(PanelView::Main, dpi);
                let lay = layout(width, height, dpi);
                let padding = CLOCK_TEXT_INSET * dpi;
                assert!((lay.clock_text.left - lay.clock_status.left - padding).abs() < 0.01);
                assert!((lay.clock_status.right - lay.clock_text.right - padding).abs() < 0.01);

                let format = crate::panel_chrome::text_format(
                    &factory,
                    STATUS_VALUE_FONT_SIZE * dpi,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                )
                .unwrap();
                let label = factory
                    .CreateTextLayout(&wide("12月31日  23:59"), &format, width, height)
                    .unwrap();
                let mut metrics = DWRITE_TEXT_METRICS::default();
                label.GetMetrics(&mut metrics).unwrap();
                assert!(metrics.width <= lay.clock_text.right - lay.clock_text.left);
                assert_eq!(
                    main_action_at(
                        &lay,
                        lay.clock_status.right - 1.0,
                        lay.clock_status.top + dpi
                    ),
                    PanelAction::OpenDateTimeSettings
                );
            }
        }
    }

    #[test]
    fn short_subpages_fit_their_content_and_keep_the_same_width() {
        let (_, main_h) = panel_size(PanelView::Main, 1.0);
        let (_, audio_h) = panel_size(PanelView::Audio, 1.0);
        let (_, battery_h) = panel_size(PanelView::Battery, 1.0);
        let (_, bluetooth_h) = panel_size(PanelView::Bluetooth, 1.0);
        let (_, input_h) = panel_size(PanelView::Input, 1.0);

        for height in [audio_h, battery_h, bluetooth_h, input_h] {
            assert!(height < main_h);
        }
        assert_eq!(panel_size(PanelView::Main, 1.5).0, PANEL_W * 1.5);
    }

    #[test]
    fn maximum_pages_stay_within_scale_budget() {
        for (width, height) in [(320, 450), (480, 720), (900, 800), (1920, 1080)] {
            let dpi = panel_scale(2.5, width, height);
            let margin = (WORK_MARGIN * dpi) as i32;
            assert!((PANEL_W * dpi).round() as i32 + margin * 2 <= width);
            assert!((MAX_PANEL_H * dpi).round() as i32 + margin * 2 <= height);
        }
        let audio = sysctl::AudioDevices {
            outputs: vec![sysctl::AudioDeviceInfo::test("out", "Speakers", true); AUDIO_MAX_ROWS],
            inputs: vec![sysctl::AudioDeviceInfo::test("in", "Microphone", true); AUDIO_MAX_ROWS],
        };
        let wifi = sysctl::WifiNetworks {
            available: true,
            networks: vec![
                sysctl::WifiNetworkInfo::test("Network", true, false, 88, false);
                NETWORK_MAX_ROWS
            ],
            status: None,
        };
        let bluetooth = sysctl::BluetoothDevices {
            available: true,
            devices: vec![
                sysctl::BluetoothDeviceInfo::test("Keyboard", true, true);
                BLUETOOTH_MAX_ROWS
            ],
            ..Default::default()
        };
        let input = sysctl::InputMethods {
            methods: vec![
                sysctl::InputMethodInfo::test("00000409", "English", true);
                INPUT_MAX_ROWS
            ],
            status: None,
        };
        for scale in [0.75, 1.0, 1.5, 2.0] {
            for view in [
                PanelView::Main,
                PanelView::Audio,
                PanelView::Battery,
                PanelView::Network,
                PanelView::Bluetooth,
                PanelView::Input,
            ] {
                let (width, height) =
                    panel_size_for_view(view, scale, &audio, &wifi, Some(4), &bluetooth, &input);
                assert_eq!(width, PANEL_W * scale);
                assert!(
                    height <= MAX_PANEL_H * scale,
                    "{view:?} exceeds the panel height budget"
                );
            }
            let page = network_panel_layout_for_selection(&wifi, Some(4), PANEL_W * scale, scale);
            assert!(page.password.right < page.connect.left);
            assert!(page.rows[4].bottom < page.password_label.top);
            assert!(page.connect.bottom < page.network_settings.top);
            let home = layout(PANEL_W * scale, PANEL_H * scale, scale);
            assert!(home.vol_bar.right <= home.sound_card.right);
            assert_eq!(
                main_action_at(
                    &home,
                    home.vol_value.right - scale,
                    home.vol_value.top + scale
                ),
                PanelAction::ShowAudioPanel
            );
        }
    }

    #[test]
    fn audio_device_rows_route_by_flow_and_index() {
        let devices = sysctl::AudioDevices {
            outputs: vec![
                sysctl::AudioDeviceInfo::test("out-1", "Speakers", true),
                sysctl::AudioDeviceInfo::test("out-2", "Headphones", false),
            ],
            inputs: vec![sysctl::AudioDeviceInfo::test("in-1", "Microphone", true)],
        };
        let w = PANEL_W;
        let h = audio_panel_height(&devices);
        let lay = audio_panel_layout(&devices, w, 1.0);

        assert_eq!(
            audio_action_at(&devices, w, h, 1.0, 20.0, lay.output_rows[1].top + 2.0),
            PanelAction::SelectAudioDevice {
                flow: sysctl::AudioFlow::Output,
                index: 1
            }
        );
        assert_eq!(
            audio_action_at(&devices, w, h, 1.0, 20.0, lay.input_rows[0].top + 2.0),
            PanelAction::SelectAudioDevice {
                flow: sysctl::AudioFlow::Input,
                index: 0
            }
        );
    }

    #[test]
    fn view_switch_uses_content_motion_without_hiding_panel_background() {
        assert_eq!(view_switch_initial_animation_elapsed_secs(), 0.0);
        assert_eq!(
            view_switch_direction(PanelView::Main, PanelView::Bluetooth),
            1.0
        );
        assert_eq!(
            view_switch_direction(PanelView::Bluetooth, PanelView::Main),
            -1.0
        );
        assert!(view_content_alpha(0.0) < view_content_alpha(ANIM_SECS / 2.0));
        assert_eq!(view_content_alpha(ANIM_SECS), 1.0);
        assert!(view_content_offset_y(0.0, 1.0, 1.0) > view_content_offset_y(ANIM_SECS, 1.0, 1.0));
    }

    #[test]
    fn animated_content_hit_testing_uses_the_rendered_position() {
        let (width, height) = panel_size(PanelView::Main, 1.5);
        let lay = layout(width, height, 1.5);
        let genie = PanelGenie::new(width as i32, height as i32, 30, 56);
        let offset = view_content_offset_y(ANIM_SECS * 0.3, 1.0, 1.5);
        for collapse in [0.0, 0.125, 0.6] {
            let visual = genie.project_test_point(
                collapse,
                lay.audio_button.left + 4.0,
                lay.audio_button.top + 4.0 + offset,
            );
            let (x, y) = genie.source_point(visual.0, visual.1).unwrap();
            assert_eq!(
                main_action_at(&lay, x, y - offset),
                PanelAction::ShowAudioPanel
            );
            let slider_x = (lay.vol_bar.left + lay.vol_bar.right) * 0.5;
            let slider_y = (lay.vol_bar.top + lay.vol_bar.bottom) * 0.5;
            let visual = genie.project_test_point(collapse, slider_x, slider_y + offset);
            let (x, _) = genie.source_point(visual.0, visual.1).unwrap();
            assert!((x - slider_x).abs() < 0.001);
        }
    }

    #[test]
    fn reopen_guard_is_limited_to_dock_click_away_and_handles_tick_wrap() {
        let owner = HWND(std::ptr::dangling_mut::<c_void>());
        let other = HWND(std::ptr::dangling_mut::<c_void>().wrapping_add(1));
        assert!(click_away_targets_dock(true, owner, owner));
        assert!(!click_away_targets_dock(false, owner, owner));
        assert!(!click_away_targets_dock(true, owner, other));
        assert!(suppress_dock_toggle(100, 100 + REOPEN_GUARD_MS - 1));
        assert!(!suppress_dock_toggle(100, 100 + REOPEN_GUARD_MS));
        assert!(!suppress_dock_toggle(0, 1));
        assert!(suppress_dock_toggle(u32::MAX - 10, 20));

        let destroy = include_str!("control_center.rs")
            .split("WM_DESTROY => {")
            .nth(1)
            .and_then(|tail| tail.split("WM_NCDESTROY").next())
            .expect("control-center destroy handler");
        assert!(!destroy.contains("CLICK_AWAY_CLOSED_TICK.store"));
    }

    #[test]
    fn audio_layout_compacts_when_only_one_output_and_input_exist() {
        let devices = sysctl::AudioDevices {
            outputs: vec![sysctl::AudioDeviceInfo::test("out-1", "Speakers", true)],
            inputs: vec![sysctl::AudioDeviceInfo::test("in-1", "Microphone", true)],
        };
        let lay = audio_panel_layout(&devices, PANEL_W, 1.0);
        let output_bottom = lay.output_rows[0].bottom;

        assert!(lay.input_title.top - output_bottom <= 20.0);
        assert!(lay.input_rows[0].bottom + 12.0 <= lay.sound_settings.top);
        assert!(audio_panel_height(&devices) < PANEL_H);
    }

    #[test]
    fn network_rows_route_saved_and_secure_networks_differently() {
        let networks = sysctl::WifiNetworks {
            available: true,
            networks: vec![
                sysctl::WifiNetworkInfo::test("Saved", true, true, 88, true),
                sysctl::WifiNetworkInfo::test("Needs password", true, false, 64, false),
            ],
            status: None,
        };
        let w = PANEL_W;
        let h = network_panel_height(&networks);
        let lay = network_panel_layout(&networks, w, 1.0);

        assert_eq!(
            network_action_at(&networks, w, h, 1.0, 20.0, lay.rows[0].top + 2.0),
            PanelAction::ConnectWifi { index: 0 }
        );
        assert_eq!(
            network_action_at(&networks, w, h, 1.0, 20.0, lay.rows[1].top + 2.0),
            PanelAction::SelectWifiForPassword { index: 1 }
        );
    }

    #[test]
    fn network_password_state_masks_and_routes_connect_button() {
        let networks = sysctl::WifiNetworks {
            available: true,
            networks: vec![sysctl::WifiNetworkInfo::test(
                "Needs password",
                true,
                false,
                64,
                false,
            )],
            status: None,
        };
        let w = PANEL_W;
        let selected = Some(0);
        let lay = network_panel_layout_for_selection(&networks, selected, w, 1.0);

        assert_eq!(masked_password("secret123"), "•••••••••");
        assert_eq!(
            network_action_at_for_selection(
                &networks,
                selected,
                w,
                network_panel_height_for_selection(&networks, selected),
                1.0,
                lay.password.left + 2.0,
                lay.password.top + 2.0,
            ),
            PanelAction::FocusWifiPassword
        );
        assert_eq!(
            network_action_at_for_selection(
                &networks,
                selected,
                w,
                network_panel_height_for_selection(&networks, selected),
                1.0,
                lay.connect.left + 2.0,
                lay.connect.top + 2.0,
            ),
            PanelAction::ConnectSelectedWifi
        );
    }

    #[test]
    fn bluetooth_rows_route_to_device_details_and_settings() {
        let devices = sysctl::BluetoothDevices {
            available: true,
            radio_name: Some("Adapter".to_string()),
            devices: vec![
                sysctl::BluetoothDeviceInfo::test("Keyboard", true, true),
                sysctl::BluetoothDeviceInfo::test("Mouse", false, true),
            ],
            status: None,
        };
        let w = PANEL_W;
        let h = bluetooth_panel_height(&devices);
        let lay = bluetooth_panel_layout(&devices, w, 1.0);

        assert_eq!(
            bluetooth_action_at(&devices, w, h, 1.0, 20.0, lay.rows[0].top + 2.0),
            PanelAction::OpenBluetoothDevice { index: 0 }
        );
        assert_eq!(
            bluetooth_action_at(
                &devices,
                w,
                h,
                1.0,
                lay.bluetooth_settings.left + 2.0,
                lay.bluetooth_settings.top + 2.0,
            ),
            PanelAction::OpenBluetoothSettings
        );
    }

    #[test]
    fn input_rows_route_to_specific_method_and_shortcut_fallback() {
        let methods = sysctl::InputMethods {
            methods: vec![
                sysctl::InputMethodInfo::test("00000804", "中文", true),
                sysctl::InputMethodInfo::test("00000409", "English", false),
            ],
            status: None,
        };
        let w = PANEL_W;
        let h = input_panel_height(&methods);
        let lay = input_panel_layout(&methods, w, 1.0);

        assert_eq!(
            input_action_at(&methods, w, h, 1.0, 20.0, lay.rows[1].top + 2.0),
            PanelAction::SelectInputMethod { index: 1 }
        );
        assert_eq!(
            input_action_at(
                &methods,
                w,
                h,
                1.0,
                lay.system_switch.left + 2.0,
                lay.system_switch.top + 2.0,
            ),
            PanelAction::CycleInputMethod
        );
    }

    #[test]
    fn dynamic_main_layout_fits_alert_brightness_and_media_within_budget() {
        let base_h = main_panel_height(false, false, false);
        let full_h = main_panel_height(true, true, true);
        assert_eq!(base_h, PANEL_H);
        assert!(full_h <= MAX_PANEL_H);
        let lay = main_layout_for(PANEL_W, full_h, 1.0, true, true, true);
        let alert = lay.alert_banner.unwrap();
        let bright = lay.bright_row.unwrap();
        let media = lay.media_card.unwrap();
        let play = lay.media_play.unwrap();
        assert_eq!(
            main_action_at(&lay, alert.left + 4.0, alert.top + 4.0),
            PanelAction::OpenSystemAlert
        );
        assert_eq!(
            main_action_at(&lay, bright.left + 4.0, bright.top + 4.0),
            PanelAction::StartBrightnessDrag
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.theme_button.left + 4.0,
                lay.theme_button.top + 4.0
            ),
            PanelAction::ToggleSystemTheme
        );
        assert_eq!(
            main_action_at(
                &lay,
                lay.desktop_button.left + 4.0,
                lay.desktop_button.top + 4.0
            ),
            PanelAction::ToggleDesktopIcons
        );
        assert_eq!(
            main_action_at(&lay, lay.dnd_button.left + 4.0, lay.dnd_button.top + 4.0),
            PanelAction::ToggleDoNotDisturb
        );
        assert_eq!(
            main_action_at(&lay, play.left + 4.0, play.top + 4.0),
            PanelAction::MediaPlayPause
        );
        assert!(media.bottom < lay.status.top);
    }
}
