//! Direct EGL window surfaces. A separate context is made current for each window.
use anyhow::{Context as _, Result};
use glow::HasContext as _;
use glutin::{
    config::ConfigTemplateBuilder,
    context::{ContextAttributesBuilder, PossiblyCurrentContext},
    display::{Display, DisplayApiPreference},
    prelude::*,
    surface::{Surface as WindowTarget, SurfaceAttributesBuilder, WindowSurface},
};
use gpui::{DevicePixels, GpuSpecs, Size};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use skia_safe::{
    ColorType, Surface,
    gpu::{self, gl},
};
use std::num::NonZeroU32;

pub(super) struct Gl {
    // Drop Skia resources before their EGL context and native window surface.
    surface: Option<Surface>,
    skia: gpu::DirectContext,
    current: PossiblyCurrentContext,
    target: WindowTarget<WindowSurface>,
    samples: usize,
    stencil: usize,
    pub specs: GpuSpecs,
}

fn extent(value: DevicePixels) -> NonZeroU32 {
    NonZeroU32::new(value.0.max(1) as u32).unwrap_or(NonZeroU32::MIN)
}

impl Gl {
    pub fn new<W: HasDisplayHandle + HasWindowHandle>(
        window: &W,
        size: Size<DevicePixels>,
    ) -> Result<Self> {
        let win = window.window_handle()?.as_raw();
        let display = window.display_handle()?.as_raw();
        // SAFETY: SkiaRenderer keeps the window owner alive through destruction of the EGL display.
        let display = unsafe { Display::new(display, DisplayApiPreference::Egl)? };
        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .compatible_with_native_window(win)
            .build();
        // SAFETY: The template's native window belongs to this display.
        let config = unsafe { display.find_configs(template)? }
            .min_by_key(|c| c.num_samples())
            .context("No compatible EGL config")?;
        let attributes = ContextAttributesBuilder::new().build(Some(win));
        let window_attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            win,
            extent(size.width),
            extent(size.height),
        );
        // SAFETY: The display, config and raw window are compatible and live for the renderer lifetime.
        let (context, target) = unsafe {
            (
                display.create_context(&config, &attributes)?,
                display.create_window_surface(&config, &window_attrs)?,
            )
        };
        let current = context.make_current(&target)?;
        // SAFETY: Resolve the GL entry points only with the new EGL context current.
        let (device_name, driver_info) = unsafe {
            let gl =
                glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name));
            (
                gl.get_parameter_string(glow::RENDERER),
                gl.get_parameter_string(glow::VERSION),
            )
        };
        let specs = GpuSpecs {
            is_software_emulated: [
                "llvmpipe",
                "softpipe",
                "swrast",
                "software rasterizer",
                "swiftshader",
            ]
            .iter()
            .any(|s| device_name.to_lowercase().contains(s)),
            device_name,
            driver_name: "Skia Ganesh / EGL".into(),
            driver_info,
        };
        let interface = gl::Interface::new_load_with_cstr(|name| display.get_proc_address(name))
            .context("Loading Skia GL interface")?;
        let skia =
            gpu::direct_contexts::make_gl(interface, None).context("Creating Skia GL device")?;
        let mut gl = Self {
            surface: None,
            skia,
            current,
            target,
            samples: config.num_samples() as usize,
            stencil: config.stencil_size() as usize,
            specs,
        };
        gl.resize(size)?;
        Ok(gl)
    }
    pub fn max_size(&self) -> u32 {
        self.skia.max_texture_size() as u32
    }

    fn resize(&mut self, size: Size<DevicePixels>) -> Result<()> {
        let width = extent(size.width);
        let height = extent(size.height);
        let dimensions = (width.get() as i32, height.get() as i32);
        if self
            .surface
            .as_ref()
            .is_some_and(|s| (s.width(), s.height()) == dimensions)
        {
            return Ok(());
        }
        self.surface.take();
        self.target.resize(&self.current, width, height);
        // The window's default framebuffer is 0. Skia manages any offscreen FBOs.
        let info = gl::FramebufferInfo {
            fboid: 0,
            format: gl::Format::RGBA8.into(),
            ..Default::default()
        };
        let target =
            gpu::backend_render_targets::make_gl(dimensions, self.samples, self.stencil, info);
        self.surface = Some(
            gpu::surfaces::wrap_backend_render_target(
                &mut self.skia,
                &target,
                gpu::SurfaceOrigin::BottomLeft,
                ColorType::RGBA8888,
                None,
                None,
            )
            .context("Wrapping EGL framebuffer")?,
        );
        Ok(())
    }

    pub fn draw(
        &mut self,
        size: Size<DevicePixels>,
        paint: impl FnOnce(&mut Surface) -> Result<()>,
    ) -> Result<()> {
        self.current.make_current(&self.target)?;
        self.resize(size)?;
        let surface = self.surface.as_mut().context("Missing EGL surface")?;
        paint(surface)?;
        self.skia
            .flush_and_submit_surface(surface, None)
            .map_err(|e| anyhow::anyhow!("GL flush failed: {e:?}"))?;
        self.target.swap_buffers(&self.current)?;
        Ok(())
    }
}

impl Drop for Gl {
    fn drop(&mut self) {
        if self.current.make_current(&self.target).is_ok() {
            self.surface.take();
            self.skia.release_resources_and_abandon();
            let _ = self.current.make_not_current_in_place();
        } else {
            self.skia.abandon();
        }
    }
}
