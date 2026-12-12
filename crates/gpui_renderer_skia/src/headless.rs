use crate::{Atlas, Painter};
use anyhow::{Context as _, Result, ensure};
use gpui::{DevicePixels, PlatformAtlas, PlatformHeadlessRenderer, Scene, Size};
use skia_safe::{AlphaType, ColorType, ImageInfo, Surface, surfaces};
use std::sync::Arc;

/// Skia raster target for deterministic rendering without a display server.
pub struct Headless {
    atlas: Arc<Atlas>,
    painter: Painter,
    surface: Option<Surface>,
}

impl Headless {
    /// Prepare the same scene painter used by native windows.
    pub fn new() -> Result<Self> {
        Ok(Self {
            atlas: Arc::default(),
            painter: Painter::new()?,
            surface: None,
        })
    }
}

impl PlatformHeadlessRenderer for Headless {
    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<()> {
        let (w, h) = (size.width.0, size.height.0);
        ensure!(
            (1..=16384).contains(&w) && (1..=16384).contains(&h),
            "Unsupported Skia target size {w} x {h}"
        );
        if self
            .surface
            .as_ref()
            .is_none_or(|s| (s.width(), s.height()) != (w, h))
        {
            self.surface = surfaces::raster_n32_premul((w, h));
        }
        self.painter.render(
            self.surface.as_mut().context("Allocating Skia surface")?,
            scene,
            &self.atlas,
            false,
        )
    }

    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> Result<image::RgbaImage> {
        self.render_scene(scene, size)?;
        let surface = self.surface.as_mut().context("Missing Skia surface")?;
        let info = ImageInfo::new(
            (surface.width(), surface.height()),
            ColorType::RGBA8888,
            AlphaType::Unpremul,
            None,
        );
        let mut image = image::RgbaImage::new(info.width() as u32, info.height() as u32);
        ensure!(
            surface.read_pixels(&info, image.as_mut(), info.min_row_bytes(), (0, 0)),
            "Unable to read Skia pixels"
        );
        Ok(image)
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.atlas.clone()
    }
}
