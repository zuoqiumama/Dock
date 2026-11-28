#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DockStyle {
    #[default]
    Pill,
    Hairline,
    Islands,
    Shelf,
    Tiles,
    Fluent,
}

impl DockStyle {
    pub const ALL: [DockStyle; 6] = [
        DockStyle::Pill,
        DockStyle::Hairline,
        DockStyle::Islands,
        DockStyle::Shelf,
        DockStyle::Tiles,
        DockStyle::Fluent,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DockStyle::Pill => "pill",
            DockStyle::Hairline => "hairline",
            DockStyle::Islands => "islands",
            DockStyle::Shelf => "shelf",
            DockStyle::Tiles => "tiles",
            DockStyle::Fluent => "fluent",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            DockStyle::Pill => "悬浮胶囊",
            DockStyle::Hairline => "极简顶线",
            DockStyle::Islands => "分段浮岛",
            DockStyle::Shelf => "底部托台",
            DockStyle::Tiles => "独立键帽",
            DockStyle::Fluent => "Win11 流体",
        }
    }

    pub fn parse(value: &str) -> Option<DockStyle> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pill" | "default" | "capsule" => Some(DockStyle::Pill),
            "hairline" | "line" | "transparent" | "minimal-line" => Some(DockStyle::Hairline),
            "islands" | "island" | "segmented" => Some(DockStyle::Islands),
            "shelf" | "stage" | "tray" => Some(DockStyle::Shelf),
            "tiles" | "tile" | "keycap" | "keycaps" => Some(DockStyle::Tiles),
            "fluent" | "win11" | "taskbar" => Some(DockStyle::Fluent),
            _ => None,
        }
    }

    /// Whether the main dock window should enable Windows 11 HostBackdrop blur.
    /// `Pill` enables true blur on Glass, macOS light, and macOS dark presets.
    pub fn uses_backdrop(self, theme: ThemePreset) -> bool {
        match self {
            DockStyle::Pill => matches!(
                theme,
                ThemePreset::Glass | ThemePreset::Macos | ThemePreset::MacosDark
            ),
            DockStyle::Hairline | DockStyle::Islands | DockStyle::Tiles => false,
            DockStyle::Shelf | DockStyle::Fluent => {
                !matches!(theme, ThemePreset::Solid | ThemePreset::Contrast)
            }
        }
    }

    pub fn corner_radius(self, visual: &VisualTheme) -> f32 {
        match self {
            DockStyle::Pill | DockStyle::Hairline => visual.pill_radius,
            DockStyle::Islands => visual.pill_radius.min(26.0),
            DockStyle::Shelf => 18.0,
            DockStyle::Tiles => 14.0,
            DockStyle::Fluent => 12.0,
        }
    }

    pub fn effective_bottom_gap(self, configured_bottom_gap: u32) -> f32 {
        if self == DockStyle::Shelf {
            0.0
        } else {
            configured_bottom_gap as f32
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ThemePreset {
    #[default]
    Glass,
    Compact,
    Solid,
    Macos,
    MacosDark,
    Contrast,
}

#[derive(Clone, Copy, Debug)]
pub struct VisualTheme {
    pub pill_rgb: (f32, f32, f32),
    pub pill_alpha: f32,
    pub border_alpha: f32,
    pub divider_alpha: f32,
    pub dot_rgb: (f32, f32, f32),
    pub dot_alpha: f32,
    pub control_rgb: (f32, f32, f32),
    pub divider_rgb: (f32, f32, f32),
    pub pill_radius: f32,
}

/// Shared material for the drawer, control center, settings and native menus.
/// Values are straight RGB; the composition pipeline handles premultiplication.
#[derive(Clone, Copy, Debug)]
pub struct SurfaceTheme {
    pub backdrop: bool,
    pub rgb: (f32, f32, f32),
    pub alpha: f32,
    pub text_rgb: (f32, f32, f32),
    pub muted_rgb: (f32, f32, f32),
    pub accent_rgb: (f32, f32, f32),
    pub border_rgb: (f32, f32, f32),
    pub border_alpha: f32,
    pub hover_rgb: (f32, f32, f32),
    pub hover_alpha: f32,
    pub selected_alpha: f32,
    pub divider_alpha: f32,
    pub radius: f32,
}

/// Colors for macOS-style frosted glass shells, elevated bento modules, sliders,
/// switches, and selection pills across every panel and native popup menu.
#[derive(Clone, Copy, Debug)]
pub struct PanelPalette {
    pub is_light: bool,
    pub uses_backdrop: bool,
    pub shell_rgb: (f32, f32, f32),
    pub shell_alpha_blur: f32,
    pub shell_alpha_solid: f32,
    pub radius: f32,
    pub outer_border_rgb: (f32, f32, f32),
    pub outer_border_alpha: f32,
    pub inner_rim_rgb: (f32, f32, f32),
    pub inner_rim_alpha: f32,
    pub module_rgb: (f32, f32, f32),
    pub module_alpha: f32,
    pub module_border_rgb: (f32, f32, f32),
    pub module_border_alpha: f32,
    pub module_hover_rgb: (f32, f32, f32),
    pub module_hover_alpha: f32,
    pub input_rgb: (f32, f32, f32),
    pub input_alpha: f32,
    pub input_border_rgb: (f32, f32, f32),
    pub input_border_alpha: f32,
    pub slider_track_rgb: (f32, f32, f32),
    pub slider_track_alpha: f32,
    pub slider_fill_rgb: (f32, f32, f32),
    pub slider_knob_shadow_rgb: (f32, f32, f32),
    pub slider_knob_shadow_alpha: f32,
    pub text_rgb: (f32, f32, f32),
    pub muted_rgb: (f32, f32, f32),
    pub accent_rgb: (f32, f32, f32),
    pub selection_rgb: (f32, f32, f32),
    pub selection_text_rgb: (f32, f32, f32),
    pub divider_rgb: (f32, f32, f32),
    pub divider_alpha: f32,
    pub badge_off_rgb: (f32, f32, f32),
    pub badge_off_alpha: f32,
    pub blue: (f32, f32, f32),
    pub indigo: (f32, f32, f32),
    pub orange: (f32, f32, f32),
    pub green: (f32, f32, f32),
    pub teal: (f32, f32, f32),
    pub red: (f32, f32, f32),
}

/// Colors for the Agent zone capsule, status lights, shimmer wash, and waiting badges.
#[derive(Clone, Copy, Debug)]
pub struct AgentTheme {
    pub capsule_rgb: (f32, f32, f32),
    pub capsule_alpha: f32,
    pub capsule_border_alpha: f32,
    pub shimmer_rgb: (f32, f32, f32),
    pub running_rgb: (f32, f32, f32),
    pub waiting_rgb: (f32, f32, f32),
    pub error_rgb: (f32, f32, f32),
    pub done_rgb: (f32, f32, f32),
    pub badge_text_rgb: (f32, f32, f32),
    pub alert_text_rgb: (f32, f32, f32),
}

pub const fn rgb8(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
}

impl ThemePreset {
    pub const ALL: [ThemePreset; 6] = [
        ThemePreset::Glass,
        ThemePreset::Compact,
        ThemePreset::Solid,
        ThemePreset::Macos,
        ThemePreset::MacosDark,
        ThemePreset::Contrast,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ThemePreset::Glass => "glass",
            ThemePreset::Compact => "compact",
            ThemePreset::Solid => "solid",
            ThemePreset::Macos => "macos",
            ThemePreset::MacosDark => "macos-dark",
            ThemePreset::Contrast => "contrast",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemePreset::Glass => "暖瓷玻璃",
            ThemePreset::Compact => "紧凑",
            ThemePreset::Solid => "纯色",
            ThemePreset::Macos => "macOS 浅色",
            ThemePreset::MacosDark => "macOS 深色",
            ThemePreset::Contrast => "高对比",
        }
    }

    pub fn parse(value: &str) -> Option<ThemePreset> {
        match value.trim().to_ascii_lowercase().as_str() {
            "glass" | "default" | "warm-glass" => Some(ThemePreset::Glass),
            "compact" => Some(ThemePreset::Compact),
            "solid" => Some(ThemePreset::Solid),
            "macos" | "mac" | "macos-light" | "macos_light" => Some(ThemePreset::Macos),
            "macos-dark" | "macos_dark" | "mac-dark" | "mac_dark" => Some(ThemePreset::MacosDark),
            "contrast" | "high-contrast" | "high_contrast" => Some(ThemePreset::Contrast),
            _ => None,
        }
    }

    pub fn visual(self) -> VisualTheme {
        match self {
            ThemePreset::Glass => VisualTheme {
                pill_rgb: rgb8(255, 251, 246),
                pill_alpha: 0.48,
                border_alpha: 0.74,
                divider_alpha: 0.16,
                dot_rgb: rgb8(56, 84, 68),
                dot_alpha: 1.0,
                control_rgb: rgb8(56, 54, 51),
                divider_rgb: rgb8(107, 102, 94),
                pill_radius: 32.0,
            },
            ThemePreset::Compact => VisualTheme {
                pill_rgb: (0.02, 0.02, 0.03),
                pill_alpha: 0.90,
                border_alpha: 0.08,
                divider_alpha: 0.12,
                dot_rgb: (0.58, 0.96, 0.72),
                dot_alpha: 0.92,
                control_rgb: (0.92, 0.94, 0.98),
                divider_rgb: (1.0, 1.0, 1.0),
                pill_radius: 22.0,
            },
            ThemePreset::Solid => VisualTheme {
                pill_rgb: (0.18, 0.18, 0.17),
                pill_alpha: 1.0,
                border_alpha: 0.16,
                divider_alpha: 0.22,
                dot_rgb: (0.98, 0.72, 0.44),
                dot_alpha: 0.95,
                control_rgb: (0.92, 0.94, 0.98),
                divider_rgb: (1.0, 1.0, 1.0),
                pill_radius: 22.0,
            },
            ThemePreset::Macos => VisualTheme {
                pill_rgb: rgb8(238, 241, 247),
                pill_alpha: 0.44,
                border_alpha: 0.62,
                divider_alpha: 0.24,
                dot_rgb: rgb8(28, 32, 38),
                dot_alpha: 0.86,
                control_rgb: rgb8(32, 36, 42),
                divider_rgb: rgb8(32, 36, 42),
                pill_radius: 22.0,
            },
            ThemePreset::MacosDark => VisualTheme {
                pill_rgb: rgb8(28, 32, 40),
                pill_alpha: 0.50,
                border_alpha: 0.24,
                divider_alpha: 0.22,
                dot_rgb: rgb8(242, 246, 252),
                dot_alpha: 0.90,
                control_rgb: rgb8(236, 240, 248),
                divider_rgb: (1.0, 1.0, 1.0),
                pill_radius: 22.0,
            },
            ThemePreset::Contrast => VisualTheme {
                pill_rgb: (0.0, 0.0, 0.0),
                pill_alpha: 1.0,
                border_alpha: 0.70,
                divider_alpha: 0.58,
                dot_rgb: (1.0, 0.86, 0.18),
                dot_alpha: 1.0,
                control_rgb: (1.0, 1.0, 1.0),
                divider_rgb: (1.0, 1.0, 1.0),
                pill_radius: 22.0,
            },
        }
    }

    pub fn is_light(self) -> bool {
        matches!(self, Self::Glass | Self::Macos)
    }

    pub fn is_glassy(self) -> bool {
        matches!(self, Self::Glass | Self::Macos | Self::MacosDark)
    }

    pub fn dock_alpha(self, backdrop_enabled: bool) -> f32 {
        if backdrop_enabled {
            return self.visual().pill_alpha;
        }
        match self {
            Self::Glass => 0.92,
            Self::Macos => 0.86,
            Self::MacosDark => 0.88,
            _ => self.visual().pill_alpha,
        }
    }

    pub fn surface(self) -> SurfaceTheme {
        let visual = self.visual();
        let light = self.is_light();
        SurfaceTheme {
            backdrop: self.is_glassy(),
            rgb: visual.pill_rgb,
            alpha: if self == Self::Glass {
                0.88
            } else if matches!(self, Self::Macos | Self::MacosDark) {
                0.90
            } else {
                0.97
            },
            text_rgb: if light {
                rgb8(56, 54, 51)
            } else {
                rgb8(242, 242, 242)
            },
            muted_rgb: if light {
                rgb8(107, 102, 94)
            } else {
                rgb8(190, 192, 196)
            },
            accent_rgb: if self == Self::Glass {
                rgb8(104, 136, 121)
            } else if self == Self::MacosDark {
                rgb8(10, 132, 255)
            } else if light {
                rgb8(0, 122, 255)
            } else {
                visual.dot_rgb
            },
            border_rgb: (1.0, 1.0, 1.0),
            border_alpha: visual.border_alpha,
            hover_rgb: if light {
                (1.0, 1.0, 1.0)
            } else {
                rgb8(150, 161, 176)
            },
            hover_alpha: if light { 0.42 } else { 0.16 },
            selected_alpha: if light { 0.14 } else { 0.26 },
            divider_alpha: if light { 0.12 } else { 0.18 },
            radius: if self == Self::Glass { 32.0 } else { 18.0 },
        }
    }

    /// The drawer and control center need a solid reading surface at rest.
    pub fn panel_card(self) -> SurfaceTheme {
        let mut surface = self.surface();
        surface.alpha = 1.0;
        surface.backdrop = false;
        if self == Self::Glass {
            surface.rgb = rgb8(251, 248, 241);
            surface.text_rgb = rgb8(39, 41, 35);
            surface.muted_rgb = rgb8(97, 99, 89);
            surface.accent_rgb = rgb8(55, 93, 74);
            surface.border_rgb = rgb8(225, 221, 210);
            surface.border_alpha = 0.95;
            surface.hover_rgb = rgb8(55, 93, 74);
            surface.hover_alpha = 0.10;
            surface.selected_alpha = 0.15;
            surface.radius = 22.0;
        }
        surface
    }

    pub fn panel_palette(self) -> PanelPalette {
        match self {
            Self::Macos => PanelPalette {
                is_light: true,
                uses_backdrop: true,
                shell_rgb: rgb8(236, 238, 243),
                shell_alpha_blur: 0.74,
                shell_alpha_solid: 0.96,
                radius: 18.0,
                outer_border_rgb: (0.0, 0.0, 0.0),
                outer_border_alpha: 0.12,
                inner_rim_rgb: (1.0, 1.0, 1.0),
                inner_rim_alpha: 0.72,
                module_rgb: (1.0, 1.0, 1.0),
                module_alpha: 0.74,
                module_border_rgb: (0.0, 0.0, 0.0),
                module_border_alpha: 0.07,
                module_hover_rgb: (0.0, 0.0, 0.0),
                module_hover_alpha: 0.045,
                input_rgb: (0.0, 0.0, 0.0),
                input_alpha: 0.055,
                input_border_rgb: (0.0, 0.0, 0.0),
                input_border_alpha: 0.10,
                slider_track_rgb: (0.0, 0.0, 0.0),
                slider_track_alpha: 0.11,
                slider_fill_rgb: (1.0, 1.0, 1.0),
                slider_knob_shadow_rgb: (0.0, 0.0, 0.0),
                slider_knob_shadow_alpha: 0.16,
                text_rgb: rgb8(28, 28, 30),
                muted_rgb: rgb8(99, 99, 102),
                accent_rgb: rgb8(0, 122, 255),
                selection_rgb: rgb8(0, 122, 255),
                selection_text_rgb: (1.0, 1.0, 1.0),
                divider_rgb: (0.0, 0.0, 0.0),
                divider_alpha: 0.09,
                badge_off_rgb: (0.0, 0.0, 0.0),
                badge_off_alpha: 0.09,
                blue: rgb8(0, 122, 255),
                indigo: rgb8(88, 86, 214),
                orange: rgb8(255, 149, 0),
                green: rgb8(40, 205, 65),
                teal: rgb8(48, 176, 199),
                red: rgb8(255, 59, 48),
            },
            Self::MacosDark => PanelPalette {
                is_light: false,
                uses_backdrop: true,
                shell_rgb: rgb8(30, 32, 38),
                shell_alpha_blur: 0.76,
                shell_alpha_solid: 0.96,
                radius: 18.0,
                outer_border_rgb: (0.0, 0.0, 0.0),
                outer_border_alpha: 0.52,
                inner_rim_rgb: (1.0, 1.0, 1.0),
                inner_rim_alpha: 0.16,
                module_rgb: (1.0, 1.0, 1.0),
                module_alpha: 0.09,
                module_border_rgb: (1.0, 1.0, 1.0),
                module_border_alpha: 0.11,
                module_hover_rgb: (1.0, 1.0, 1.0),
                module_hover_alpha: 0.07,
                input_rgb: (1.0, 1.0, 1.0),
                input_alpha: 0.08,
                input_border_rgb: (1.0, 1.0, 1.0),
                input_border_alpha: 0.12,
                slider_track_rgb: (1.0, 1.0, 1.0),
                slider_track_alpha: 0.18,
                slider_fill_rgb: (1.0, 1.0, 1.0),
                slider_knob_shadow_rgb: (0.0, 0.0, 0.0),
                slider_knob_shadow_alpha: 0.30,
                text_rgb: rgb8(245, 245, 247),
                muted_rgb: rgb8(174, 174, 178),
                accent_rgb: rgb8(10, 132, 255),
                selection_rgb: rgb8(10, 132, 255),
                selection_text_rgb: (1.0, 1.0, 1.0),
                divider_rgb: (1.0, 1.0, 1.0),
                divider_alpha: 0.12,
                badge_off_rgb: (1.0, 1.0, 1.0),
                badge_off_alpha: 0.12,
                blue: rgb8(10, 132, 255),
                indigo: rgb8(94, 92, 230),
                orange: rgb8(255, 159, 10),
                green: rgb8(48, 209, 88),
                teal: rgb8(64, 200, 224),
                red: rgb8(255, 69, 58),
            },
            Self::Glass => PanelPalette {
                is_light: true,
                uses_backdrop: true,
                shell_rgb: rgb8(250, 247, 240),
                shell_alpha_blur: 0.80,
                shell_alpha_solid: 0.97,
                radius: 22.0,
                outer_border_rgb: rgb8(120, 114, 102),
                outer_border_alpha: 0.22,
                inner_rim_rgb: (1.0, 1.0, 1.0),
                inner_rim_alpha: 0.82,
                module_rgb: rgb8(255, 253, 249),
                module_alpha: 0.82,
                module_border_rgb: rgb8(168, 160, 146),
                module_border_alpha: 0.18,
                module_hover_rgb: rgb8(55, 93, 74),
                module_hover_alpha: 0.08,
                input_rgb: rgb8(97, 99, 89),
                input_alpha: 0.07,
                input_border_rgb: rgb8(140, 134, 122),
                input_border_alpha: 0.18,
                slider_track_rgb: rgb8(97, 99, 89),
                slider_track_alpha: 0.14,
                slider_fill_rgb: (1.0, 1.0, 1.0),
                slider_knob_shadow_rgb: (0.0, 0.0, 0.0),
                slider_knob_shadow_alpha: 0.16,
                text_rgb: rgb8(39, 41, 35),
                muted_rgb: rgb8(97, 99, 89),
                accent_rgb: rgb8(55, 93, 74),
                selection_rgb: rgb8(55, 93, 74),
                selection_text_rgb: (1.0, 1.0, 1.0),
                divider_rgb: rgb8(107, 102, 94),
                divider_alpha: 0.14,
                badge_off_rgb: rgb8(97, 99, 89),
                badge_off_alpha: 0.12,
                blue: rgb8(48, 112, 168),
                indigo: rgb8(88, 94, 178),
                orange: rgb8(217, 119, 6),
                green: rgb8(55, 136, 94),
                teal: rgb8(46, 138, 138),
                red: rgb8(204, 68, 62),
            },
            Self::Compact => PanelPalette {
                is_light: false,
                uses_backdrop: false,
                shell_rgb: rgb8(20, 22, 26),
                shell_alpha_blur: 0.96,
                shell_alpha_solid: 0.97,
                radius: 16.0,
                outer_border_rgb: (0.0, 0.0, 0.0),
                outer_border_alpha: 0.55,
                inner_rim_rgb: (1.0, 1.0, 1.0),
                inner_rim_alpha: 0.10,
                module_rgb: rgb8(34, 37, 44),
                module_alpha: 0.94,
                module_border_rgb: (1.0, 1.0, 1.0),
                module_border_alpha: 0.09,
                module_hover_rgb: (1.0, 1.0, 1.0),
                module_hover_alpha: 0.07,
                input_rgb: (1.0, 1.0, 1.0),
                input_alpha: 0.07,
                input_border_rgb: (1.0, 1.0, 1.0),
                input_border_alpha: 0.12,
                slider_track_rgb: (1.0, 1.0, 1.0),
                slider_track_alpha: 0.16,
                slider_fill_rgb: (1.0, 1.0, 1.0),
                slider_knob_shadow_rgb: (0.0, 0.0, 0.0),
                slider_knob_shadow_alpha: 0.30,
                text_rgb: rgb8(242, 244, 248),
                muted_rgb: rgb8(168, 174, 184),
                accent_rgb: (0.42, 0.88, 0.65),
                selection_rgb: rgb8(46, 146, 102),
                selection_text_rgb: (1.0, 1.0, 1.0),
                divider_rgb: (1.0, 1.0, 1.0),
                divider_alpha: 0.11,
                badge_off_rgb: (1.0, 1.0, 1.0),
                badge_off_alpha: 0.11,
                blue: rgb8(56, 152, 255),
                indigo: rgb8(108, 106, 236),
                orange: rgb8(255, 168, 38),
                green: rgb8(78, 224, 144),
                teal: rgb8(64, 204, 212),
                red: rgb8(255, 82, 74),
            },
            Self::Solid => PanelPalette {
                is_light: false,
                uses_backdrop: false,
                shell_rgb: rgb8(42, 42, 40),
                shell_alpha_blur: 1.0,
                shell_alpha_solid: 1.0,
                radius: 16.0,
                outer_border_rgb: (0.0, 0.0, 0.0),
                outer_border_alpha: 0.48,
                inner_rim_rgb: (1.0, 1.0, 1.0),
                inner_rim_alpha: 0.12,
                module_rgb: rgb8(56, 56, 54),
                module_alpha: 1.0,
                module_border_rgb: (1.0, 1.0, 1.0),
                module_border_alpha: 0.11,
                module_hover_rgb: (1.0, 1.0, 1.0),
                module_hover_alpha: 0.08,
                input_rgb: (1.0, 1.0, 1.0),
                input_alpha: 0.08,
                input_border_rgb: (1.0, 1.0, 1.0),
                input_border_alpha: 0.14,
                slider_track_rgb: (1.0, 1.0, 1.0),
                slider_track_alpha: 0.18,
                slider_fill_rgb: (1.0, 1.0, 1.0),
                slider_knob_shadow_rgb: (0.0, 0.0, 0.0),
                slider_knob_shadow_alpha: 0.28,
                text_rgb: rgb8(244, 242, 238),
                muted_rgb: rgb8(186, 184, 178),
                accent_rgb: rgb8(245, 172, 92),
                selection_rgb: rgb8(212, 130, 44),
                selection_text_rgb: (1.0, 1.0, 1.0),
                divider_rgb: (1.0, 1.0, 1.0),
                divider_alpha: 0.14,
                badge_off_rgb: (1.0, 1.0, 1.0),
                badge_off_alpha: 0.12,
                blue: rgb8(76, 162, 255),
                indigo: rgb8(120, 118, 240),
                orange: rgb8(248, 174, 84),
                green: rgb8(88, 212, 132),
                teal: rgb8(82, 206, 214),
                red: rgb8(255, 92, 82),
            },
            Self::Contrast => PanelPalette {
                is_light: false,
                uses_backdrop: false,
                shell_rgb: (0.0, 0.0, 0.0),
                shell_alpha_blur: 1.0,
                shell_alpha_solid: 1.0,
                radius: 14.0,
                outer_border_rgb: (1.0, 1.0, 1.0),
                outer_border_alpha: 0.85,
                inner_rim_rgb: (1.0, 1.0, 1.0),
                inner_rim_alpha: 0.45,
                module_rgb: rgb8(18, 18, 18),
                module_alpha: 1.0,
                module_border_rgb: (1.0, 1.0, 1.0),
                module_border_alpha: 0.65,
                module_hover_rgb: (1.0, 1.0, 1.0),
                module_hover_alpha: 0.18,
                input_rgb: rgb8(20, 20, 20),
                input_alpha: 1.0,
                input_border_rgb: (1.0, 1.0, 1.0),
                input_border_alpha: 0.78,
                slider_track_rgb: (1.0, 1.0, 1.0),
                slider_track_alpha: 0.35,
                slider_fill_rgb: (1.0, 0.86, 0.18),
                slider_knob_shadow_rgb: (0.0, 0.0, 0.0),
                slider_knob_shadow_alpha: 0.65,
                text_rgb: (1.0, 1.0, 1.0),
                muted_rgb: rgb8(224, 224, 224),
                accent_rgb: (1.0, 0.86, 0.18),
                selection_rgb: (1.0, 0.86, 0.18),
                selection_text_rgb: (0.0, 0.0, 0.0),
                divider_rgb: (1.0, 1.0, 1.0),
                divider_alpha: 0.42,
                badge_off_rgb: (1.0, 1.0, 1.0),
                badge_off_alpha: 0.20,
                blue: (0.35, 0.78, 1.0),
                indigo: (0.62, 0.62, 1.0),
                orange: (1.0, 0.76, 0.15),
                green: (0.35, 1.0, 0.58),
                teal: (0.35, 0.92, 0.96),
                red: (1.0, 0.36, 0.36),
            },
        }
    }

    pub fn agent_palette(self) -> AgentTheme {
        match self {
            ThemePreset::Glass => AgentTheme {
                capsule_rgb: rgb8(104, 136, 121),
                capsule_alpha: 0.11,
                capsule_border_alpha: 0.18,
                shimmer_rgb: rgb8(186, 224, 206),
                running_rgb: rgb8(78, 146, 114),
                waiting_rgb: rgb8(217, 119, 6),
                error_rgb: rgb8(210, 68, 62),
                done_rgb: rgb8(56, 142, 108),
                badge_text_rgb: rgb8(42, 68, 56),
                alert_text_rgb: (1.0, 1.0, 1.0),
            },
            ThemePreset::Macos => AgentTheme {
                capsule_rgb: rgb8(52, 89, 116),
                capsule_alpha: 0.10,
                capsule_border_alpha: 0.16,
                shimmer_rgb: rgb8(230, 240, 248),
                running_rgb: rgb8(48, 132, 98),
                waiting_rgb: rgb8(212, 112, 10),
                error_rgb: rgb8(204, 58, 54),
                done_rgb: rgb8(46, 128, 92),
                badge_text_rgb: rgb8(28, 40, 52),
                alert_text_rgb: (1.0, 1.0, 1.0),
            },
            ThemePreset::MacosDark => AgentTheme {
                capsule_rgb: rgb8(146, 192, 242),
                capsule_alpha: 0.11,
                capsule_border_alpha: 0.20,
                shimmer_rgb: rgb8(196, 224, 255),
                running_rgb: rgb8(94, 218, 162),
                waiting_rgb: rgb8(255, 190, 58),
                error_rgb: rgb8(255, 106, 102),
                done_rgb: rgb8(108, 228, 180),
                badge_text_rgb: rgb8(236, 242, 250),
                alert_text_rgb: rgb8(24, 20, 14),
            },
            ThemePreset::Compact | ThemePreset::Solid => AgentTheme {
                capsule_rgb: rgb8(116, 232, 168),
                capsule_alpha: 0.08,
                capsule_border_alpha: 0.14,
                shimmer_rgb: rgb8(170, 244, 206),
                running_rgb: rgb8(116, 232, 168),
                waiting_rgb: rgb8(251, 191, 36),
                error_rgb: rgb8(248, 113, 113),
                done_rgb: rgb8(110, 231, 183),
                badge_text_rgb: rgb8(226, 244, 235),
                alert_text_rgb: rgb8(28, 22, 12),
            },
            ThemePreset::Contrast => AgentTheme {
                capsule_rgb: rgb8(255, 220, 46),
                capsule_alpha: 0.12,
                capsule_border_alpha: 0.36,
                shimmer_rgb: rgb8(255, 255, 255),
                running_rgb: rgb8(96, 255, 168),
                waiting_rgb: rgb8(255, 214, 10),
                error_rgb: rgb8(255, 92, 92),
                done_rgb: rgb8(120, 255, 190),
                badge_text_rgb: (1.0, 1.0, 1.0),
                alert_text_rgb: (0.0, 0.0, 0.0),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_theme_names_case_insensitively() {
        assert_eq!(ThemePreset::parse("glass"), Some(ThemePreset::Glass));
        assert_eq!(ThemePreset::parse("COMPACT"), Some(ThemePreset::Compact));
        assert_eq!(ThemePreset::parse("solid"), Some(ThemePreset::Solid));
        assert_eq!(ThemePreset::parse("macos"), Some(ThemePreset::Macos));
        assert_eq!(
            ThemePreset::parse("MACOS-DARK"),
            Some(ThemePreset::MacosDark)
        );
        assert_eq!(ThemePreset::parse("contrast"), Some(ThemePreset::Contrast));
        assert_eq!(ThemePreset::parse("unknown"), None);
    }

    #[test]
    fn compact_theme_has_smaller_visual_density_than_glass() {
        let glass = ThemePreset::Glass.visual();
        let compact = ThemePreset::Compact.visual();
        assert!(compact.pill_alpha >= glass.pill_alpha);
        assert!(compact.border_alpha <= glass.border_alpha);
    }

    #[test]
    fn glass_dock_is_more_transparent_without_weakening_fallbacks() {
        let glass = ThemePreset::Glass;
        assert_eq!(glass.visual().pill_alpha, 0.48);
        assert_eq!(glass.dock_alpha(true), 0.48);
        assert_eq!(glass.dock_alpha(false), 0.92);
        assert_eq!(glass.surface().alpha, 0.88);
        assert_eq!(ThemePreset::Macos.dock_alpha(true), 0.44);
        assert_eq!(ThemePreset::Macos.dock_alpha(false), 0.86);
        assert_eq!(ThemePreset::MacosDark.dock_alpha(true), 0.50);
        assert_eq!(ThemePreset::MacosDark.dock_alpha(false), 0.88);
        for preset in ThemePreset::ALL.into_iter().filter(|p| !p.is_glassy()) {
            assert_eq!(preset.dock_alpha(false), preset.visual().pill_alpha);
        }
    }

    #[test]
    fn adjacent_theme_pills_are_obviously_distinct() {
        for pair in ThemePreset::ALL.windows(2) {
            let a = pair[0].visual();
            let b = pair[1].visual();
            let rgb_delta = (a.pill_rgb.0 - b.pill_rgb.0).abs()
                + (a.pill_rgb.1 - b.pill_rgb.1).abs()
                + (a.pill_rgb.2 - b.pill_rgb.2).abs();
            let alpha_delta = (a.pill_alpha - b.pill_alpha).abs();
            assert!(
                rgb_delta >= 0.18 || alpha_delta >= 0.25,
                "{:?} and {:?} are too similar: rgb_delta={rgb_delta:.3}, alpha_delta={alpha_delta:.3}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn agent_palette_distinguishes_running_waiting_and_error_for_all_themes() {
        for preset in ThemePreset::ALL {
            let p = preset.agent_palette();
            let rw = (p.running_rgb.0 - p.waiting_rgb.0).abs()
                + (p.running_rgb.1 - p.waiting_rgb.1).abs()
                + (p.running_rgb.2 - p.waiting_rgb.2).abs();
            let we = (p.waiting_rgb.0 - p.error_rgb.0).abs()
                + (p.waiting_rgb.1 - p.error_rgb.1).abs()
                + (p.waiting_rgb.2 - p.error_rgb.2).abs();
            assert!(
                rw >= 0.4 && we >= 0.25,
                "{preset:?} agent palette lacks state contrast: rw={rw:.2}, we={we:.2}"
            );
        }
    }

    #[test]
    fn parses_known_dock_styles_case_insensitively() {
        assert_eq!(DockStyle::parse("pill"), Some(DockStyle::Pill));
        assert_eq!(DockStyle::parse("HAIRLINE"), Some(DockStyle::Hairline));
        assert_eq!(DockStyle::parse("islands"), Some(DockStyle::Islands));
        assert_eq!(DockStyle::parse("shelf"), Some(DockStyle::Shelf));
        assert_eq!(DockStyle::parse("tiles"), Some(DockStyle::Tiles));
        assert_eq!(DockStyle::parse("fluent"), Some(DockStyle::Fluent));
        assert_eq!(DockStyle::parse("unknown"), None);
    }

    #[test]
    fn dock_style_backdrop_and_bottom_gap_policies_preserve_legacy_pill() {
        assert!(DockStyle::Pill.uses_backdrop(ThemePreset::Glass));
        assert!(DockStyle::Pill.uses_backdrop(ThemePreset::Macos));
        assert!(DockStyle::Pill.uses_backdrop(ThemePreset::MacosDark));
        assert!(!DockStyle::Pill.uses_backdrop(ThemePreset::Compact));
        assert!(!DockStyle::Hairline.uses_backdrop(ThemePreset::Glass));
        assert!(!DockStyle::Islands.uses_backdrop(ThemePreset::Glass));
        assert!(!DockStyle::Tiles.uses_backdrop(ThemePreset::Glass));
        assert!(DockStyle::Shelf.uses_backdrop(ThemePreset::Macos));
        assert!(DockStyle::Shelf.uses_backdrop(ThemePreset::MacosDark));
        assert!(DockStyle::Fluent.uses_backdrop(ThemePreset::Compact));
        assert!(!DockStyle::Fluent.uses_backdrop(ThemePreset::Contrast));

        assert_eq!(DockStyle::Shelf.effective_bottom_gap(8), 0.0);
        for style in DockStyle::ALL
            .into_iter()
            .filter(|s| *s != DockStyle::Shelf)
        {
            assert_eq!(style.effective_bottom_gap(8), 8.0);
        }
    }

    #[test]
    fn panel_palette_has_macos_apple_blue_and_high_contrast_selections() {
        assert_eq!(
            ThemePreset::Macos.panel_palette().accent_rgb,
            rgb8(0, 122, 255)
        );
        assert_eq!(
            ThemePreset::MacosDark.panel_palette().accent_rgb,
            rgb8(10, 132, 255)
        );
        for preset in ThemePreset::ALL {
            let p = preset.panel_palette();
            let text_delta = (p.text_rgb.0 - p.shell_rgb.0).abs()
                + (p.text_rgb.1 - p.shell_rgb.1).abs()
                + (p.text_rgb.2 - p.shell_rgb.2).abs();
            let sel_delta = (p.selection_text_rgb.0 - p.selection_rgb.0).abs()
                + (p.selection_text_rgb.1 - p.selection_rgb.1).abs()
                + (p.selection_text_rgb.2 - p.selection_rgb.2).abs();
            assert!(text_delta >= 1.5, "{preset:?} text contrast too low");
            assert!(sel_delta >= 0.7, "{preset:?} selection contrast too low");
            assert_eq!(p.is_light, preset.is_light());
        }
    }
}
