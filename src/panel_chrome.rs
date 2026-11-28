//! DirectWrite formats and macOS-style Direct2D primitives shared by Dock panels.

use std::sync::OnceLock;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, ID2D1SolidColorBrush, D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::*;

use crate::theme::PanelPalette;

/// Unified 4-tier project typography scale (DIP, scaled by window DPI).
/// L1 Title (16.0) -> L2 Body (13.0) -> L3 Caption (11.5) -> L4 Micro (10.0).
pub const FONT_TITLE: f32 = 16.0;
pub const FONT_BODY: f32 = 13.0;
pub const FONT_CAPTION: f32 = 11.5;
pub const FONT_MICRO: f32 = 10.0;

static HAS_FLUENT_ICONS: OnceLock<bool> = OnceLock::new();

pub fn prefers_fluent_icons() -> bool {
    *HAS_FLUENT_ICONS.get_or_init(|| unsafe {
        let Ok(factory) = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) else {
            return false;
        };
        let mut collection = None;
        if factory
            .GetSystemFontCollection(&mut collection, false)
            .is_err()
        {
            return false;
        }
        let Some(collection) = collection else {
            return false;
        };
        let mut index = 0u32;
        let mut exists = BOOL(0);
        collection
            .FindFamilyName(w!("Segoe Fluent Icons"), &mut index, &mut exists)
            .is_ok()
            && exists.as_bool()
    })
}

pub fn icon_font_family() -> PCWSTR {
    if prefers_fluent_icons() {
        w!("Segoe Fluent Icons")
    } else {
        w!("Segoe MDL2 Assets")
    }
}

pub unsafe fn text_format(
    factory: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
) -> Result<IDWriteTextFormat> {
    let format = factory.CreateTextFormat(
        w!("Microsoft YaHei UI"),
        None,
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!(""),
    )?;
    format.SetTextAlignment(align)?;
    format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
    format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    let trimming = DWRITE_TRIMMING {
        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        delimiter: 0,
        delimiterCount: 0,
    };
    let sign = factory.CreateEllipsisTrimmingSign(&format)?;
    format.SetTrimming(&trimming, &sign)?;
    Ok(format)
}

pub unsafe fn icon_format(factory: &IDWriteFactory, size: f32) -> Result<IDWriteTextFormat> {
    let format = factory.CreateTextFormat(
        icon_font_family(),
        None,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!(""),
    )?;
    format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
    format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
    format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    Ok(format)
}

#[inline]
pub fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

#[inline]
pub fn color_alpha(rgb: (f32, f32, f32), alpha: f32) -> D2D1_COLOR_F {
    rgba(rgb.0, rgb.1, rgb.2, alpha)
}

#[inline]
pub fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

pub unsafe fn fill_round(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    rc: D2D_RECT_F,
    radius: f32,
    color: D2D1_COLOR_F,
) {
    if rc.right <= rc.left || rc.bottom <= rc.top {
        return;
    }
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

pub unsafe fn stroke_round(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    rc: D2D_RECT_F,
    radius: f32,
    stroke: f32,
    color: D2D1_COLOR_F,
) {
    if rc.right <= rc.left || rc.bottom <= rc.top {
        return;
    }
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

/// Draw a macOS-style frosted or solid shell with an outer hairline border and
/// an inset 1px specular glass rim so panels stay crisp on any wallpaper.
pub unsafe fn draw_glass_shell(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    width: f32,
    height: f32,
    dpi: f32,
    palette: &PanelPalette,
    frosted: bool,
) {
    let stroke = dpi.max(1.0);
    let half = 0.5 * stroke;
    let outer = rect(half, half, width - half, height - half);
    let radius = (palette.radius * dpi).min((width.min(height) * 0.5).max(1.0));
    let bg_alpha = if frosted {
        palette.shell_alpha_blur
    } else {
        palette.shell_alpha_solid
    };
    fill_round(
        dc,
        brush,
        outer,
        radius,
        color_alpha(palette.shell_rgb, bg_alpha),
    );
    stroke_round(
        dc,
        brush,
        outer,
        radius,
        stroke,
        color_alpha(palette.outer_border_rgb, palette.outer_border_alpha),
    );
    let inset = half + stroke;
    let inner = rect(inset, inset, width - inset, height - inset);
    if inner.right > inner.left && inner.bottom > inner.top {
        stroke_round(
            dc,
            brush,
            inner,
            (radius - stroke).max(0.0),
            stroke,
            color_alpha(palette.inner_rim_rgb, palette.inner_rim_alpha),
        );
    }
}

/// Draw an elevated macOS bento module card with subtle hairline framing and hover/tint states.
#[allow(clippy::too_many_arguments)]
pub unsafe fn draw_module_card(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    rc: D2D_RECT_F,
    radius: f32,
    dpi: f32,
    palette: &PanelPalette,
    hovered: bool,
    active_tint: Option<(f32, f32, f32)>,
) {
    fill_round(
        dc,
        brush,
        rc,
        radius,
        color_alpha(palette.module_rgb, palette.module_alpha),
    );
    if let Some(tint) = active_tint {
        fill_round(
            dc,
            brush,
            rc,
            radius,
            color_alpha(tint, if palette.is_light { 0.13 } else { 0.22 }),
        );
    }
    if hovered {
        fill_round(
            dc,
            brush,
            rc,
            radius,
            color_alpha(palette.module_hover_rgb, palette.module_hover_alpha),
        );
    }
    let border_color = match active_tint {
        Some(tint) => color_alpha(tint, if palette.is_light { 0.30 } else { 0.42 }),
        None => color_alpha(palette.module_border_rgb, palette.module_border_alpha),
    };
    stroke_round(dc, brush, rc, radius, dpi.max(1.0), border_color);
}

/// Draw a circular macOS status icon backing badge.
pub unsafe fn draw_badge_circle(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    radius: f32,
    rgb: (f32, f32, f32),
    alpha: f32,
) {
    brush.SetColor(&color_alpha(rgb, alpha));
    dc.FillEllipse(
        &D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: cx, y: cy },
            radiusX: radius,
            radiusY: radius,
        },
        brush,
    );
}

/// Draw a thick macOS capsule slider with a recessed translucent track, pure-white
/// rounded fill bar, and crisp circular knob at the active end.
pub unsafe fn draw_macos_slider(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    bar: D2D_RECT_F,
    level: f32,
    dpi: f32,
    palette: &PanelPalette,
    alpha: f32,
) {
    let h = (bar.bottom - bar.top).max(2.0);
    let w = (bar.right - bar.left).max(h);
    let radius = h * 0.5;
    let shown = level.clamp(0.0, 1.0);

    fill_round(
        dc,
        brush,
        bar,
        radius,
        color_alpha(palette.slider_track_rgb, palette.slider_track_alpha * alpha),
    );
    stroke_round(
        dc,
        brush,
        bar,
        radius,
        dpi.max(1.0),
        color_alpha(
            palette.module_border_rgb,
            palette.module_border_alpha * alpha,
        ),
    );

    let fill_w = (h + (w - h) * shown).clamp(h, w);
    let fill_rc = rect(bar.left, bar.top, bar.left + fill_w, bar.bottom);
    fill_round(
        dc,
        brush,
        fill_rc,
        radius,
        color_alpha(palette.slider_fill_rgb, 0.96 * alpha),
    );

    // Subtle circular knob outline inside the right cap of the white capsule.
    let knob_cx = bar.left + fill_w - radius;
    let knob_cy = (bar.top + bar.bottom) * 0.5;
    let knob_r = (radius - 1.5 * dpi).max(2.0);
    brush.SetColor(&color_alpha(
        palette.slider_knob_shadow_rgb,
        palette.slider_knob_shadow_alpha * alpha,
    ));
    dc.DrawEllipse(
        &D2D1_ELLIPSE {
            point: D2D_POINT_2F {
                x: knob_cx,
                y: knob_cy,
            },
            radiusX: knob_r,
            radiusY: knob_r,
        },
        brush,
        dpi.max(1.0),
        None,
    );
    brush.SetColor(&color_alpha(palette.slider_fill_rgb, alpha));
    dc.FillEllipse(
        &D2D1_ELLIPSE {
            point: D2D_POINT_2F {
                x: knob_cx,
                y: knob_cy,
            },
            radiusX: (knob_r - 0.5 * dpi).max(1.5),
            radiusY: (knob_r - 0.5 * dpi).max(1.5),
        },
        brush,
    );
}

/// Draw an authentic macOS pill toggle switch (`38 x 22` proportion).
pub unsafe fn draw_toggle_switch(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    rc: D2D_RECT_F,
    on: bool,
    dpi: f32,
    active_rgb: (f32, f32, f32),
    palette: &PanelPalette,
) {
    let h = (rc.bottom - rc.top).max(4.0);
    let w = (rc.right - rc.left).max(h);
    let radius = h * 0.5;
    let track_color = if on {
        color_alpha(active_rgb, 1.0)
    } else {
        color_alpha(
            palette.badge_off_rgb,
            (palette.badge_off_alpha * 1.4).min(0.42),
        )
    };
    fill_round(dc, brush, rc, radius, track_color);
    if !on {
        stroke_round(
            dc,
            brush,
            rc,
            radius,
            dpi.max(1.0),
            color_alpha(palette.module_border_rgb, palette.module_border_alpha * 1.3),
        );
    }
    let inset = (2.0 * dpi).min(h * 0.2);
    let knob_r = (h * 0.5 - inset).max(2.0);
    let knob_cx = if on {
        rc.left + w - inset - knob_r
    } else {
        rc.left + inset + knob_r
    };
    let knob_cy = (rc.top + rc.bottom) * 0.5;
    brush.SetColor(&color_alpha(
        palette.slider_knob_shadow_rgb,
        palette.slider_knob_shadow_alpha,
    ));
    dc.DrawEllipse(
        &D2D1_ELLIPSE {
            point: D2D_POINT_2F {
                x: knob_cx,
                y: knob_cy + 0.5 * dpi,
            },
            radiusX: knob_r,
            radiusY: knob_r,
        },
        brush,
        dpi.max(1.0),
        None,
    );
    brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.98));
    dc.FillEllipse(
        &D2D1_ELLIPSE {
            point: D2D_POINT_2F {
                x: knob_cx,
                y: knob_cy,
            },
            radiusX: knob_r,
            radiusY: knob_r,
        },
        brush,
    );
}

pub unsafe fn draw_hairline(
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    x_range: (f32, f32),
    y: f32,
    dpi: f32,
    palette: &PanelPalette,
    alpha_scale: f32,
) {
    let (left, right) = x_range;
    if right <= left {
        return;
    }
    brush.SetColor(&color_alpha(
        palette.divider_rgb,
        palette.divider_alpha * alpha_scale,
    ));
    dc.FillRectangle(&rect(left, y, right, y + dpi.max(1.0)), brush);
}

#[cfg(test)]
mod tests {
    use super::{FONT_BODY, FONT_CAPTION, FONT_MICRO, FONT_TITLE};

    #[test]
    fn typography_scale_is_four_strictly_descending_tiers() {
        let tiers = [FONT_TITLE, FONT_BODY, FONT_CAPTION, FONT_MICRO];
        assert!(tiers.windows(2).all(|pair| pair[0] > pair[1]));
        assert!(tiers.iter().all(|&size| size > 0.0));
    }
}
