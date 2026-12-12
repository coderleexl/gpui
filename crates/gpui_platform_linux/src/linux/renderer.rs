//! The window owns presentation and drops the renderer before its native handles.
use anyhow::{Result, bail};
use gpui::{DevicePixels, GpuSpecs, PlatformAtlas, Scene, Size};
use gpui_renderer_wgpu::{CompositorGpuHint, GpuContext, WgpuRenderer, WgpuSurfaceConfig};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use std::{fmt::Debug, sync::Arc};

pub(super) trait Renderer<W> {
    #[cfg(all(feature = "x11", feature = "skia"))]
    fn needs_x11_flush(&self) -> bool {
        false
    }
    fn draw(&mut self, scene: &Scene) -> bool;
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas>;
    fn update_drawable_size(&mut self, size: Size<DevicePixels>);
    fn update_transparency(&mut self, transparent: bool);
    fn set_subpixel_layout(&mut self, is_bgr: bool);
    fn device_lost(&self) -> bool;
    fn needs_redraw(&mut self) -> bool;
    fn recover(&mut self, window: &W) -> Result<()>;
    fn gpu_specs(&self) -> Option<GpuSpecs>;
    fn max_texture_size(&self) -> u32;
}

pub(super) fn create_renderer<W>(
    context: GpuContext,
    window: &W,
    config: WgpuSurfaceConfig,
    compositor: Option<CompositorGpuHint>,
    #[cfg(feature = "skia")] raster: Option<gpui_renderer_skia::RasterFactory>,
) -> Result<Box<dyn Renderer<W>>>
where
    W: HasWindowHandle + HasDisplayHandle + Clone + Send + Sync + Debug + 'static,
{
    let name = std::env::var("GPUI_RENDERER")
        .or_else(|_| std::env::var("WACOS_RENDERER"))
        .unwrap_or_default();
    match name.as_str() {
        "" | "wgpu" => {
            log::info!("GPUI renderer: wgpu");
            Ok(Box::new(WgpuRenderer::new(
                context, window, config, compositor,
            )?))
        }
        #[cfg(feature = "skia")]
        "skia" => {
            let backend = std::env::var("GPUI_SKIA_BACKEND").unwrap_or_else(|_| "auto".into());
            let skia = gpui_renderer_skia::SkiaRenderer::new(
                window.clone(),
                config.size,
                config.transparent,
                backend.parse()?,
                compositor.map(|hint| (hint.vendor_id, hint.device_id)),
                raster,
            )?;
            log::info!("GPUI renderer: Skia {:?}", skia.gpu_specs());
            Ok(Box::new(skia))
        }
        #[cfg(not(feature = "skia"))]
        "skia" => bail!("GPUI_RENDERER=skia requires the gpui_platform/skia Cargo feature"),
        other => bail!("Unknown GPUI_RENDERER={other:?}. Choose skia or wgpu"),
    }
}

impl<W> Renderer<W> for WgpuRenderer
where
    W: HasWindowHandle + HasDisplayHandle + Clone + Send + Sync + Debug + 'static,
{
    fn draw(&mut self, scene: &Scene) -> bool {
        self.draw(scene)
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.sprite_atlas().clone()
    }
    fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        self.update_drawable_size(size)
    }
    fn update_transparency(&mut self, transparent: bool) {
        self.update_transparency(transparent)
    }
    fn set_subpixel_layout(&mut self, is_bgr: bool) {
        self.set_subpixel_layout(is_bgr)
    }
    fn device_lost(&self) -> bool {
        self.device_lost()
    }
    fn needs_redraw(&mut self) -> bool {
        self.needs_redraw()
    }
    fn recover(&mut self, window: &W) -> Result<()> {
        self.recover(window)
    }
    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.gpu_specs()
    }
    fn max_texture_size(&self) -> u32 {
        self.max_texture_size()
    }
}

#[cfg(feature = "skia")]
impl<W> Renderer<W> for gpui_renderer_skia::SkiaRenderer<W>
where
    W: HasWindowHandle + HasDisplayHandle + Clone + 'static,
{
    #[cfg(feature = "x11")]
    fn needs_x11_flush(&self) -> bool {
        self.is_raster()
    }
    fn draw(&mut self, scene: &Scene) -> bool {
        self.draw(scene)
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.sprite_atlas()
    }
    fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        self.resize(size)
    }
    fn update_transparency(&mut self, transparent: bool) {
        self.set_transparent(transparent)
    }
    // The Skia backend requests grayscale masks. The wgpu context stays uninitialized.
    fn set_subpixel_layout(&mut self, _is_bgr: bool) {}
    fn device_lost(&self) -> bool {
        self.device_lost()
    }
    fn needs_redraw(&mut self) -> bool {
        self.needs_redraw()
    }
    fn recover(&mut self, window: &W) -> Result<()> {
        self.recover(window.clone())
    }
    fn gpu_specs(&self) -> Option<GpuSpecs> {
        Some(self.gpu_specs())
    }
    fn max_texture_size(&self) -> u32 {
        self.max_texture_size()
    }
}
