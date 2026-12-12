use anyhow::{Context as _, Result, anyhow};
use gpui::{DevicePixels, Size};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use skia_safe::{ImageInfo, Surface, surfaces};
use std::num::NonZeroU32;

/// A window-system target for native-endian, premultiplied ARGB pixels.
/// The callback borrows only an available buffer and returns before the commit.
pub trait RasterPresenter {
    /// Paint and submit a frame, or return false if all buffers are in use.
    fn present(
        &mut self,
        size: Size<DevicePixels>,
        paint: &mut dyn FnMut(&mut [u8]) -> Result<()>,
    ) -> Result<bool>;
}

/// Construct a native raster target on first use and after surface loss.
pub type RasterFactory = Box<dyn Fn() -> Box<dyn RasterPresenter>>;

pub(super) struct Raster<W: HasDisplayHandle + HasWindowHandle> {
    surface: softbuffer::Surface<W, W>,
}

impl<W: HasDisplayHandle + HasWindowHandle + Clone> Raster<W> {
    pub fn new(window: W) -> Result<Self> {
        let context = softbuffer::Context::new(window.clone()).map_err(|e| anyhow!("{e}"))?;
        let surface = softbuffer::Surface::new(&context, window).map_err(|e| anyhow!("{e}"))?;
        Ok(Self { surface })
    }
}

impl<W: HasDisplayHandle + HasWindowHandle> RasterPresenter for Raster<W> {
    fn present(
        &mut self,
        size: Size<DevicePixels>,
        paint: &mut dyn FnMut(&mut [u8]) -> Result<()>,
    ) -> Result<bool> {
        self.surface
            .resize(
                NonZeroU32::new(size.width.0 as u32).context("Zero width")?,
                NonZeroU32::new(size.height.0 as u32).context("Zero height")?,
            )
            .map_err(|e| anyhow!("{e}"))?;
        let mut buffer = self.surface.buffer_mut().map_err(|e| anyhow!("{e}"))?;
        paint(bytemuck::cast_slice_mut(&mut buffer))?;
        buffer.present().map_err(|e| anyhow!("{e}"))?;
        Ok(true)
    }
}

pub(super) fn draw(
    presenter: &mut dyn RasterPresenter,
    size: Size<DevicePixels>,
    mut paint: impl FnMut(&mut Surface) -> Result<()>,
) -> Result<bool> {
    let info = ImageInfo::new_n32_premul((size.width.0, size.height.0), None);
    presenter.present(size, &mut |bytes| {
        let mut surface = surfaces::wrap_pixels(&info, bytes, None, None)
            .context("Wrapping shared memory buffer for Skia")?;
        paint(&mut surface)
    })
}
