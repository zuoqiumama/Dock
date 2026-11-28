//! Shared preview state helpers for the Settings window's Layout tab.
//! (Legacy standalone Win32 GDI preferences dialog was folded into
//! `crate::settings_window::SettingsTab::Layout`.)

use crate::settings::Settings;
use windows::Win32::UI::WindowsAndMessaging::{MSG, WM_APP};

pub const WM_PREVIEW_SETTINGS: u32 = WM_APP + 0x41;
pub const WM_SAVED: u32 = WM_APP + 0x42;

pub fn merge_preview(mut committed: Settings, preview: Settings) -> Settings {
    committed.layout = preview.layout;
    committed.monitor = preview.monitor;
    committed.search_hotkey = preview.search_hotkey;
    committed.follow_system = preview.follow_system;
    committed.intellihide = preview.intellihide;
    committed.agent_history_minutes = preview.agent_history_minutes;
    committed.uniform_icon_tiles = preview.uniform_icon_tiles;
    committed.trash_enabled = preview.trash_enabled;
    committed.launch_animation = preview.launch_animation;
    committed
}

pub unsafe fn route_dialog(_msg: &MSG) -> bool {
    false
}

pub unsafe fn close() {}

#[cfg(test)]
fn current(settings: Settings) -> [u32; 14] {
    [
        settings.layout.icon_size,
        settings.layout.magnification,
        settings.layout.bottom_gap,
        settings.layout.opacity,
        settings.layout.preview_delay_ms,
        settings.monitor,
        settings.search_hotkey,
        u32::from(settings.follow_system),
        u32::from(settings.layout.reduce_motion),
        u32::from(settings.intellihide),
        settings.agent_history_minutes,
        u32::from(settings.uniform_icon_tiles),
        u32::from(settings.trash_enabled),
        u32::from(settings.launch_animation),
    ]
}

#[cfg(test)]
fn apply(mut settings: Settings, values: [u32; 14]) -> Settings {
    settings.layout.icon_size = values[0];
    settings.layout.magnification = values[1];
    settings.layout.bottom_gap = values[2];
    settings.layout.opacity = values[3];
    settings.layout.preview_delay_ms = values[4];
    settings.monitor = values[5];
    settings.search_hotkey = values[6];
    settings.follow_system = values[7] != 0;
    settings.layout.reduce_motion = values[8] != 0;
    settings.intellihide = values[9] != 0;
    settings.agent_history_minutes = values[10];
    settings.uniform_icon_tiles = values[11] != 0;
    settings.trash_enabled = values[12] != 0;
    settings.launch_animation = values[13] != 0;
    settings
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_draft_preserves_system_policy_and_can_be_discarded() {
        let original = Settings {
            hide_desktop_icons: true,
            ..Default::default()
        };
        let mut values = current(original);
        values[0] = 64;
        values[6] = 0;
        values[10] = 1440;
        values[11] = 1;
        values[12] = 0;
        values[13] = 0;
        let draft = apply(original, values);
        assert_eq!(draft.layout.icon_size, 64);
        assert_eq!(draft.search_hotkey, 0);
        assert_eq!(draft.agent_history_minutes, 1440);
        assert!(draft.uniform_icon_tiles);
        assert!(!draft.trash_enabled);
        assert!(!draft.launch_animation);
        assert!(draft.hide_desktop_icons);
        assert_eq!(original.layout.icon_size, 50);
        assert_eq!(original.agent_history_minutes, 30);
        assert!(!original.uniform_icon_tiles);
        assert!(original.trash_enabled);
        assert!(original.launch_animation);
    }

    #[test]
    fn cancel_preview_preserves_committed_tray_changes() {
        let original = Settings::default();
        let preview = Settings {
            dock_mode: crate::settings::DockMode::AutoHide,
            ..original
        };
        let mut values = current(preview);
        values[0] = 72;
        values[10] = 60;
        let preview = apply(preview, values);
        let committed = Settings {
            dock_mode: crate::settings::DockMode::AutoHide,
            ..original
        };

        let effective = merge_preview(committed, preview);
        assert_eq!(effective.layout.icon_size, 72);
        assert_eq!(effective.agent_history_minutes, 60);
        assert_eq!(effective.dock_mode, crate::settings::DockMode::AutoHide);

        let canceled = merge_preview(committed, original);
        assert_eq!(canceled.layout.icon_size, 50);
        assert_eq!(canceled.agent_history_minutes, 30);
        assert_eq!(canceled.dock_mode, crate::settings::DockMode::AutoHide);
    }
}
