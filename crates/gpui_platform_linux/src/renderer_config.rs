use anyhow::{Result, bail};
use std::sync::OnceLock;

#[cfg(feature = "skia")]
pub use gpui_renderer_skia::Backend as SkiaBackend;

/// Process-wide rendering engine for Linux windows and offscreen rendering.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Renderer {
    /// Use the default wgpu renderer.
    #[default]
    Wgpu,
    /// Use Skia with the specified window backend. Offscreen Skia uses raster.
    #[cfg(feature = "skia")]
    Skia(SkiaBackend),
}

static RENDERER: OnceLock<Renderer> = OnceLock::new();

/// Select the renderer at startup, before opening a window or requesting an
/// offscreen renderer. This overrides both renderer and backend environment
/// variables. Repeating the same selection is harmless. A conflicting
/// selection returns an error and leaves the original choice in effect.
pub fn set_renderer(renderer: Renderer) -> Result<()> {
    let selected = *RENDERER.get_or_init(|| renderer);
    if selected != renderer {
        bail!(
            "GPUI renderer is already {selected:?}. Call set_renderer before creating a renderer"
        );
    }
    Ok(())
}

/// Get the process-wide renderer choice, resolving it on first use.
///
/// With no explicit choice, read `GPUI_RENDERER`, then `WACOS_RENDERER`,
/// defaulting to wgpu. Skia reads `GPUI_SKIA_BACKEND` and defaults to auto.
/// Each window still creates its own presentation target.
pub fn selected_renderer() -> Result<Renderer> {
    if let Some(renderer) = RENDERER.get() {
        return Ok(*renderer);
    }
    let renderer = from_environment(|key| std::env::var(key).ok())?;
    Ok(*RENDERER.get_or_init(|| renderer))
}

fn from_environment(get: impl Fn(&str) -> Option<String>) -> Result<Renderer> {
    let name = get("GPUI_RENDERER")
        .or_else(|| get("WACOS_RENDERER"))
        .unwrap_or_default();
    let renderer = match name.as_str() {
        "" | "wgpu" => Renderer::Wgpu,
        #[cfg(feature = "skia")]
        "skia" => {
            let backend = get("GPUI_SKIA_BACKEND").unwrap_or_else(|| "auto".into());
            Renderer::Skia(backend.parse()?)
        }
        #[cfg(not(feature = "skia"))]
        "skia" => bail!("GPUI_RENDERER=skia requires the gpui_platform/skia Cargo feature"),
        other => bail!("Unknown GPUI_RENDERER={other:?}. Choose skia or wgpu"),
    };
    Ok(renderer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(vars: &[(&str, &str)]) -> Result<Renderer> {
        from_environment(|name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn wgpu_default_and_environment_precedence() -> Result<()> {
        assert_eq!(resolve(&[])?, Renderer::Wgpu);
        assert_eq!(
            resolve(&[
                ("GPUI_RENDERER", "wgpu"),
                ("WACOS_RENDERER", "skia"),
                ("GPUI_SKIA_BACKEND", "invalid")
            ])?,
            Renderer::Wgpu
        );
        assert!(resolve(&[("GPUI_RENDERER", "invalid")]).is_err());
        Ok(())
    }

    #[cfg(feature = "skia")]
    #[test]
    fn skia_backend_selection() -> Result<()> {
        assert_eq!(
            resolve(&[("WACOS_RENDERER", "skia")])?,
            Renderer::Skia(SkiaBackend::Auto)
        );
        for (name, backend) in [
            ("auto", SkiaBackend::Auto),
            ("cpu", SkiaBackend::Cpu),
            ("gl", SkiaBackend::Gl),
            ("vulkan", SkiaBackend::Vulkan),
        ] {
            assert_eq!(
                resolve(&[("GPUI_RENDERER", "skia"), ("GPUI_SKIA_BACKEND", name)])?,
                Renderer::Skia(backend)
            );
        }
        assert!(resolve(&[("GPUI_RENDERER", "skia"), ("GPUI_SKIA_BACKEND", "invalid")]).is_err());
        Ok(())
    }

    #[cfg(not(feature = "skia"))]
    #[test]
    fn skia_requires_the_cargo_feature() {
        let error = resolve(&[("GPUI_RENDERER", "skia")]).unwrap_err();
        assert!(error.to_string().contains("gpui_platform/skia"));
    }
}
