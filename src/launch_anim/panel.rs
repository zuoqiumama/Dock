//! Project a popup's own content onto the same Genie strips used for window restore.
use std::cell::{Cell, RefCell};

use super::*;

pub(crate) const OPEN_ANIM_SECS: f32 = GENIE_DURATION.as_secs_f32();
pub(crate) const CLOSE_ANIM_SECS: f32 = 0.13;

pub(crate) fn transition_from(from: f32, closing: bool, elapsed: f32) -> f32 {
    if closing {
        from + (1.0 - from) * ease_in_out_sine(elapsed / CLOSE_ANIM_SECS)
    } else {
        from * restore_progress(elapsed / OPEN_ANIM_SECS)
    }
}

pub(crate) struct PanelGenie {
    bounds: ScreenRect,
    icon: ScreenRect,
    snapshot: RefCell<Option<ID2D1Bitmap1>>,
    presented: Cell<f32>,
}

impl PanelGenie {
    pub(crate) fn new(width: i32, height: i32, anchor_x: i32, button_width: i32) -> Self {
        let left = anchor_x - button_width / 2;
        // The popup's client area ends just above the Dock. Put the mouth of the
        // funnel on that edge, aligned with the button even on a clamped popup.
        Self {
            bounds: ScreenRect {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            icon: ScreenRect {
                left,
                top: height,
                right: left + button_width,
                bottom: height + 1,
            },
            snapshot: RefCell::default(),
            presented: Cell::new(1.0),
        }
    }

    pub(crate) fn presented(&self) -> f32 {
        self.presented.get()
    }

    /// Control-center pages share their width and button anchor but can change height.
    pub(crate) fn resize(&mut self, width: i32, height: i32) {
        self.bounds.right = width;
        self.bounds.bottom = height;
        self.icon.top = height;
        self.icon.bottom = height + 1;
        self.snapshot.take();
    }

    /// Sample the renderer's forward matrix for hit-testing regressions.
    #[cfg(test)]
    pub(crate) fn project_test_point(&self, p: f32, x: f32, y: f32) -> (f32, f32) {
        self.presented.set(p);
        let edges = genie_edges(self.bounds, self.icon, p);
        let frame_height = edges[GENIE_STRIPS].y - edges[0].y;
        let source_y = edges[0].y + frame_height * y / self.bounds.height() as f32;
        let i = edges.partition_point(|edge| edge.y <= source_y) - 1;
        let u = x / self.bounds.width() as f32;
        let v = (source_y - edges[i].y) / (edges[i + 1].y - edges[i].y);
        let m = unsafe {
            strip_projection(edges[i], edges[i + 1], 0.0, 0.0)
                .Anonymous
                .m
        };
        let w = v * m[7] + m[15];
        ((u * m[0] + v * m[4] + m[12]) / w, (v * m[5] + m[13]) / w)
    }

    /// Return texture coordinates for the last frame actually presented. X may
    /// extend outside the card so a captured slider can clamp to either endpoint.
    pub(crate) fn source_point(&self, x: f32, y: f32) -> Option<(f32, f32)> {
        let p = self.presented();
        if p <= 0.0005 {
            return Some((x, y));
        }
        if genie_opacity(p) <= 0.004 {
            return None;
        }
        let edges = genie_edges(self.bounds, self.icon, p);
        let index = edges.partition_point(|edge| edge.y <= y).checked_sub(1)?;
        let top = edges[index];
        let bottom = *edges.get(index + 1)?;
        let t = (y - top.y) / (bottom.y - top.y);
        let top_width = top.right - top.left;
        let bottom_width = bottom.right - bottom.left;
        let width = top_width + (bottom_width - top_width) * t;
        let left = top.left + (bottom.left - top.left) * t;
        // Invert the homogeneous divide in strip_projection, including texture Y.
        let v = t * bottom_width / width;
        let src_y =
            (top.y - edges[0].y + (bottom.y - top.y) * v) / (edges[GENIE_STRIPS].y - edges[0].y);
        Some((
            (x - left) / width * self.bounds.width() as f32,
            src_y * self.bounds.height() as f32,
        ))
    }

    /// Repaint the snapshot on content changes, reuse it on animation-only ticks,
    /// and return to drawing directly into the swap chain at rest.
    pub(crate) unsafe fn present(
        &self,
        glass: &Glass,
        collapse: f32,
        content_changed: bool,
        paint: impl FnOnce(),
    ) -> Result<()> {
        self.draw(glass.dc(), collapse, content_changed, paint)?;
        glass.present()?;
        self.presented.set(collapse);
        Ok(())
    }

    /// Leave the frame open for the caller to present.
    unsafe fn draw(
        &self,
        dc: &ID2D1DeviceContext,
        collapse: f32,
        content_changed: bool,
        paint: impl FnOnce(),
    ) -> Result<()> {
        if genie_opacity(collapse) <= 0.004 {
            self.snapshot.take();
            dc.BeginDraw();
            dc.Clear(Some(&D2D1_COLOR_F::default()));
        } else if collapse <= 0.0005 {
            self.snapshot.take();
            dc.BeginDraw();
            paint();
        } else {
            let mut snapshot = self.snapshot.borrow_mut();
            let needs_paint = content_changed || snapshot.is_none();
            if snapshot.is_none() {
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                    ..Default::default()
                };
                *snapshot = Some(dc.CreateBitmap(
                    D2D_SIZE_U {
                        width: self.bounds.width() as u32,
                        height: self.bounds.height() as u32,
                    },
                    None,
                    0,
                    &props,
                )?);
            }
            let bitmap = snapshot.as_ref().unwrap();
            if needs_paint {
                let target = dc.GetTarget()?;
                dc.SetTarget(bitmap);
                dc.BeginDraw();
                paint();
                let result = dc.EndDraw(None, None);
                dc.SetTarget(&target);
                result?;
            }
            dc.BeginDraw();
            draw_genie_bitmap(
                dc,
                self.bounds,
                bitmap,
                self.bounds,
                self.icon,
                collapse,
                genie_opacity(collapse),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::{Direct3D::D3D_DRIVER_TYPE_WARP, Dxgi::IDXGIDevice};

    #[test]
    fn popup_frames_expand_refresh_content_and_release_the_snapshot() -> Result<()> {
        unsafe {
            let dxgi: IDXGIDevice = crate::glass::create_device(D3D_DRIVER_TYPE_WARP)?.cast()?;
            let dc = D2D1CreateDevice(&dxgi, None)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetDpi(96.0, 96.0);
            let size = D2D_SIZE_U {
                width: 320,
                height: 240,
            };
            let mut props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                ..Default::default()
            };
            let target = dc.CreateBitmap(size, None, 0, &props)?;
            props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let readback = dc.CreateBitmap(size, None, 0, &props)?;
            let card = PanelGenie::new(size.width as i32, size.height as i32, 280, 40);
            let paints = Cell::new(0);
            let frame = |collapse, dirty, red| -> Result<(usize, usize)> {
                dc.SetTarget(&target);
                card.draw(&dc, collapse, dirty, || {
                    paints.set(paints.get() + 1);
                    dc.Clear(Some(&D2D1_COLOR_F {
                        r: red,
                        g: 0.0,
                        b: 1.0 - red,
                        a: 1.0,
                    }));
                })?;
                dc.EndDraw(None, None)?;
                dc.SetTarget(None::<&ID2D1Image>);
                readback.CopyFromBitmap(None, &target, None)?;
                let map = readback.Map(D2D1_MAP_OPTIONS_READ)?;
                let (mut visible, mut reds) = (0, 0);
                for y in 0..size.height as usize {
                    let row = std::slice::from_raw_parts(
                        map.bits.add(y * map.pitch as usize).cast::<[u8; 4]>(),
                        size.width as usize,
                    );
                    visible += row.iter().filter(|pixel| pixel[3] > 127).count();
                    reds += row.iter().filter(|pixel| pixel[2] > 127).count();
                }
                readback.Unmap()?;
                Ok((visible, reds))
            };
            assert_eq!(frame(1.0, true, 0.0)?, (0, 0));
            assert_eq!(paints.get(), 0);
            let (first, red) = frame(0.6, false, 0.0)?;
            assert!(first > 0 && red == 0);
            let (next, red) = frame(0.4, false, 1.0)?;
            assert!(next > first && red == 0);
            assert_eq!(paints.get(), 1);
            assert_eq!(frame(0.4, true, 1.0)?, (next, next));
            let area = (size.width * size.height) as usize;
            assert!(next < area);
            assert_eq!(frame(0.0, false, 0.0)?, (area, 0));
            assert_eq!(paints.get(), 3);
            assert!(card.snapshot.borrow().is_none());
            Ok(())
        }
    }
}
