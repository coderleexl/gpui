//! A GPUI scene renderer backed by Skia Ganesh or the Skia raster engine.
#![cfg(any(target_os = "linux", target_os = "freebsd"))]

mod atlas;
mod gl;
#[cfg(feature = "headless-renderer")]
mod headless;
mod paint;
mod raster;
mod vulkan;

#[cfg(feature = "headless-renderer")]
pub use headless::Headless;
pub use raster::{RasterFactory, RasterPresenter};

use anyhow::{Result, bail};
use atlas::Atlas;
use gpui::{DevicePixels, GpuSpecs, PlatformAtlas, Scene, Size};
use paint::Painter;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use std::{
    fs::OpenOptions,
    io::{BufWriter, Write as _},
    str::FromStr,
    sync::{Arc, Mutex, OnceLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

static PERF_TRACE: OnceLock<Option<Mutex<BufWriter<std::fs::File>>>> = OnceLock::new();

fn perf_trace() -> Option<&'static Mutex<BufWriter<std::fs::File>>> {
    PERF_TRACE
        .get_or_init(|| {
            let path = std::env::var_os("GPUI_PERF_TRACE")?;
            if path.is_empty() {
                return None;
            }
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()?;
            Some(Mutex::new(BufWriter::new(file)))
        })
        .as_ref()
}

/// Presentation device. Explicit modes never silently switch APIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// Prefer Vulkan, then EGL, then the software rasterizer.
    Auto,
    /// Skia's software renderer and shared memory window buffers.
    Cpu,
    /// Ganesh with OpenGL via EGL.
    Gl,
    /// Ganesh with Vulkan.
    Vulkan,
}

impl FromStr for Backend {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        match value {
            "auto" => Ok(Self::Auto),
            "cpu" => Ok(Self::Cpu),
            "gl" => Ok(Self::Gl),
            "vulkan" => Ok(Self::Vulkan),
            _ => bail!("Unknown GPUI_SKIA_BACKEND={value:?}. Choose auto, vulkan, gl or cpu"),
        }
    }
}

enum Target<W: HasDisplayHandle + HasWindowHandle> {
    Vulkan(Box<vulkan::Vulkan>, W),
    Gl(Box<gl::Gl>, W),
    Cpu(Box<dyn RasterPresenter>),
}

impl<W: HasDisplayHandle + HasWindowHandle + Clone + 'static> Target<W> {
    fn new(
        window: W,
        size: Size<DevicePixels>,
        transparent: bool,
        backend: Backend,
        preferred: Option<(u32, u32)>,
        raster: Option<&RasterFactory>,
    ) -> Result<Self> {
        if matches!(backend, Backend::Auto | Backend::Vulkan) {
            match vulkan::Vulkan::new(&window, size, transparent, preferred) {
                Ok(vk) => return Ok(Self::Vulkan(Box::new(vk), window)),
                Err(e) if backend == Backend::Vulkan => return Err(e),
                Err(e) => log::warn!("Skia Vulkan unavailable: {e:#}"),
            }
        }
        if matches!(backend, Backend::Auto | Backend::Gl) {
            match gl::Gl::new(&window, size) {
                Ok(gl) => return Ok(Self::Gl(Box::new(gl), window)),
                Err(e) if backend == Backend::Gl => return Err(e),
                Err(e) => log::warn!("Skia EGL unavailable: {e:#}"),
            }
        }
        let surface: Box<dyn RasterPresenter> = match raster {
            Some(make) => make(),
            None => Box::new(raster::Raster::new(window)?),
        };
        Ok(Self::Cpu(surface))
    }
}

/// One renderer per native window. The atlas and painter survive device loss.
pub struct SkiaRenderer<W: HasDisplayHandle + HasWindowHandle> {
    target: Option<Target<W>>,
    painter: Painter,
    atlas: Arc<Atlas>,
    backend: Backend,
    preferred: Option<(u32, u32)>,
    size: Size<DevicePixels>,
    transparent: bool,
    redraw: bool,
    raster: Option<RasterFactory>,
    last_frame: Option<Instant>,
}

impl<W: HasDisplayHandle + HasWindowHandle + Clone + 'static> SkiaRenderer<W> {
    /// Create a renderer. The owner must drop it before destroying the native window.
    pub fn new(
        window: W,
        size: Size<DevicePixels>,
        transparent: bool,
        backend: Backend,
        preferred: Option<(u32, u32)>,
        raster: Option<RasterFactory>,
    ) -> Result<Self> {
        Ok(Self {
            painter: Painter::new()?,
            target: Some(Target::new(
                window,
                size,
                transparent,
                backend,
                preferred,
                raster.as_ref(),
            )?),
            atlas: Arc::default(),
            backend,
            preferred,
            size,
            transparent,
            redraw: false,
            raster,
            last_frame: None,
        })
    }

    /// Draw the current scene and present it.
    pub fn draw(&mut self, scene: &Scene) -> bool {
        if self.size.width.0 <= 0 || self.size.height.0 <= 0 {
            return false;
        }
        let Some(target) = self.target.as_mut() else {
            return false;
        };
        let trace = perf_trace();
        let frame_start = trace.map(|_| Instant::now());
        let mut paint_us: u128 = 0;
        let paint = |surface: &mut skia_safe::Surface| {
            let p0 = frame_start.map(|_| Instant::now());
            let r = self
                .painter
                .render(surface, scene, &self.atlas, self.transparent);
            if let Some(p0) = p0 {
                paint_us = p0.elapsed().as_micros();
            }
            r
        };
        let backend_tag = match target {
            Target::Vulkan(_, _) => "vulkan",
            Target::Gl(_, _) => "gl",
            Target::Cpu(_) => "cpu",
        };
        let result = match target {
            Target::Vulkan(vk, _) => vk.draw(self.size, self.transparent, paint),
            Target::Gl(gl, _) => gl.draw(self.size, paint).map(|()| true),
            Target::Cpu(cpu) => raster::draw(cpu.as_mut(), self.size, paint),
        };
        match result {
            Ok(presented) => {
                if presented
                    && let (Some(trace), Some(start)) = (trace, frame_start)
                {
                    let total_us = start.elapsed().as_micros();
                    let now = Instant::now();
                    let interval_us = self
                        .last_frame
                        .replace(now)
                        .map_or(0, |prev| now.duration_since(prev).as_micros());
                    let ts_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis());
                    if let Ok(mut out) = trace.lock() {
                        let _ = writeln!(
                            out,
                            "{{\"ts_ms\":{ts_ms},\"backend\":\"{backend_tag}\",\"w\":{},\"h\":{},\"paint_us\":{paint_us},\"total_us\":{total_us},\"interval_us\":{interval_us}}}",
                            self.size.width.0, self.size.height.0
                        );
                        let _ = out.flush();
                    }
                }
                self.redraw = !presented;
                presented
            }
            Err(error) => {
                log::error!("Skia presentation failed: {error:#}");
                self.target = None;
                self.redraw = true;
                false
            }
        }
    }
    /// The GPUI image and glyph cache.
    pub fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.atlas.clone()
    }
    /// Apply the new physical size at the next draw.
    pub fn resize(&mut self, size: Size<DevicePixels>) {
        self.size = size;
    }
    /// Change the clear color and presentation alpha mode.
    pub fn set_transparent(&mut self, transparent: bool) {
        self.transparent = transparent;
    }
    /// Whether the platform should recreate the presentation device.
    pub fn device_lost(&self) -> bool {
        self.target.is_none()
    }
    /// Consume the pending redraw request.
    pub fn needs_redraw(&mut self) -> bool {
        std::mem::take(&mut self.redraw)
    }
    /// Recreate the presentation device without changing the atlas identity.
    pub fn recover(&mut self, window: W) -> Result<()> {
        self.target.take();
        self.target = Some(Target::new(
            window,
            self.size,
            self.transparent,
            self.backend,
            self.preferred,
            self.raster.as_ref(),
        )?);
        Ok(())
    }
    /// Whether presentation uses native CPU buffers.
    pub fn is_raster(&self) -> bool {
        matches!(self.target, Some(Target::Cpu(_)))
    }
    /// Active rendering API and device.
    pub fn gpu_specs(&self) -> GpuSpecs {
        match &self.target {
            Some(Target::Vulkan(vk, _)) => vk.specs(),
            Some(Target::Gl(gl, _)) => gl.specs.clone(),
            Some(Target::Cpu(_)) => GpuSpecs {
                device_name: "CPU".into(),
                driver_name: "Skia raster".into(),
                is_software_emulated: true,
                ..Default::default()
            },
            None => GpuSpecs::default(),
        }
    }
    /// Maximum texture dimension in device pixels.
    pub fn max_texture_size(&self) -> u32 {
        match &self.target {
            Some(Target::Vulkan(vk, _)) => vk.max_size(),
            Some(Target::Gl(gl, _)) => gl.max_size(),
            Some(Target::Cpu(_)) | None => 16384,
        }
    }
}
