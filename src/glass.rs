//! A standalone translucent GPU surface for popup panels — the same
//! D3D11 + DXGI-composition + DirectComposition + Direct2D stack the dock uses, so
//! a panel composites without CPU copies or a repaint timer. On supported systems
//! a clipped DWM host backdrop below this surface supplies actual background blur;
//! otherwise the panel keeps its ordinary alpha fill. Kept separate from
//! `graphics::Gpu` (which owns the dock's icon pipeline) so
//! the panel can be built and torn down on demand without touching the dock.

use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub unsafe fn report_present_error(
    owner: HWND,
    source: HWND,
    context: &str,
    error: Error,
    reported: &AtomicBool,
) {
    if reported.swap(true, Ordering::Relaxed) {
        return;
    }
    crate::error_log::write(context, &error);
    if owner.is_invalid() {
        reported.store(false, Ordering::Relaxed);
        return;
    }
    if PostMessageW(
        owner,
        crate::WM_POPUP_RENDER_FAILED,
        WPARAM(source.0 as usize),
        LPARAM(0),
    )
    .is_err()
    {
        reported.store(false, Ordering::Relaxed);
    }
}

const POPUP_PRESENT_SYNC_INTERVAL: u32 = 0;

/// Owns the composition surface for one popup window. Draw between `begin()` and
/// `present()`; both operate in device pixels (1 unit = 1px).
///
/// `_d3d` is kept alive because the swapchain (and any shared device) must outlive
/// the surface; the name keeps rustc quiet about the otherwise-unused field.
pub struct Glass {
    backdrop: Option<crate::backdrop::Backdrop>,
    _d3d: ID3D11Device,
    dc: ID2D1DeviceContext,
    swapchain: IDXGISwapChain1,
    _dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
}

impl Glass {
    /// Create a translucent GPU surface for `hwnd`. When `shared` is given, reuse the
    /// dock's D3D11 + Direct2D devices instead of creating fresh ones — bitmaps decoded
    /// on the dock (e.g. the drawer's startup icon cache) then work on this surface
    /// directly, so the drawer opens without re-uploading any icons.
    pub unsafe fn new(
        hwnd: HWND,
        width: u32,
        height: u32,
        shared: Option<(&ID3D11Device, &ID2D1Device)>,
        backdrop: bool,
    ) -> Result<Glass> {
        let (d3d, d2device) = match shared {
            Some((d3d, d2device)) => (d3d.clone(), d2device.clone()),
            None => {
                let d3d = create_device(D3D_DRIVER_TYPE_HARDWARE)
                    .or_else(|_| create_device(D3D_DRIVER_TYPE_WARP))?;
                let dxdevice: IDXGIDevice = d3d.cast()?;
                let factory: ID2D1Factory1 =
                    D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
                let d2device = factory.CreateDevice(&dxdevice)?;
                (d3d, d2device)
            }
        };
        let dxdevice: IDXGIDevice = d3d.cast()?;
        if let Ok(dxdevice1) = d3d.cast::<IDXGIDevice1>() {
            let _ = dxdevice1.SetMaximumFrameLatency(1);
        }

        let dc = d2device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        dc.SetDpi(96.0, 96.0);

        let adapter = dxdevice.GetAdapter()?;
        let dxfactory: IDXGIFactory2 = adapter.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width.max(1),
            Height: height.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        let swapchain = dxfactory.CreateSwapChainForComposition(&d3d, &desc, None)?;

        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxdevice)?;
        let target = dcomp.CreateTargetForHwnd(hwnd, BOOL(1))?;
        let visual = dcomp.CreateVisual()?;
        visual.SetContent(&swapchain)?;
        target.SetRoot(&visual)?;
        dcomp.Commit()?;

        bind_target(&dc, &swapchain)?;

        Ok(Glass {
            backdrop: backdrop
                .then(|| crate::backdrop::Backdrop::try_new(hwnd))
                .flatten(),
            _d3d: d3d,
            dc,
            swapchain,
            _dcomp: dcomp,
            _target: target,
            _visual: visual,
        })
    }

    /// The Direct2D context to draw into. Call `BeginDraw` on it, draw, then
    /// `present()`.
    pub fn dc(&self) -> &ID2D1DeviceContext {
        &self.dc
    }

    pub fn has_backdrop(&self) -> bool {
        self.backdrop
            .as_ref()
            .is_some_and(crate::backdrop::Backdrop::is_usable)
    }

    /// Keep the backdrop inside the material's animated bounds and fade it with
    /// the foreground. Bounds are left/top/right/bottom in device pixels.
    pub fn update_backdrop(
        &self,
        bounds: (f32, f32, f32, f32),
        radius: f32,
        opacity: f32,
    ) -> Result<()> {
        if let Some(backdrop) = &self.backdrop {
            backdrop.update(bounds, radius, opacity)?;
        }
        Ok(())
    }

    #[allow(dead_code)] // reusable surface API; the fixed-size panel doesn't resize
    pub unsafe fn resize(&self, width: u32, height: u32) -> Result<()> {
        self.dc.SetTarget(None::<&ID2D1Image>);
        self.swapchain.ResizeBuffers(
            0,
            width.max(1),
            height.max(1),
            DXGI_FORMAT_UNKNOWN,
            DXGI_SWAP_CHAIN_FLAG(0),
        )?;
        bind_target(&self.dc, &self.swapchain)
    }

    /// Finish the frame without adding another vsync wait. Popup animations are paced by
    /// the Dock's shared frame loop, whose swap chain is the single display-rate clock.
    pub unsafe fn present(&self) -> Result<()> {
        self.dc.EndDraw(None, None)?;
        self.swapchain
            .Present(POPUP_PRESENT_SYNC_INTERVAL, DXGI_PRESENT(0))
            .ok()?;
        Ok(())
    }
}

pub(crate) unsafe fn create_device(driver_type: D3D_DRIVER_TYPE) -> Result<ID3D11Device> {
    let mut device = None;
    D3D11CreateDevice(
        None,
        driver_type,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        None,
    )?;
    device.ok_or_else(|| Error::new(E_FAIL, "D3D11 did not return a device"))
}

unsafe fn bind_target(dc: &ID2D1DeviceContext, swapchain: &IDXGISwapChain1) -> Result<()> {
    let backbuffer: IDXGISurface = swapchain.GetBuffer(0)?;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        ..Default::default()
    };
    let bitmap = dc.CreateBitmapFromDxgiSurface(&backbuffer, Some(&props))?;
    dc.SetTarget(&bitmap);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_surfaces_do_not_add_a_second_vsync_wait() {
        assert_eq!(POPUP_PRESENT_SYNC_INTERVAL, 0);
    }
}
