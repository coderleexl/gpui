# GPUI on Skia for Linux

Build one Linux application and choose how it paints at launch. X11 and Wayland
share a Skia scene painter. Window creation, input, layout, text shaping and
frame scheduling stay in GPUI. Each window uses a single presentation backend.

![The GPUI Glass example rendered on X11 using Skia Ganesh and Vulkan](glass.png)

## Run the example

From the repository root in a graphical session, run the following commands.

```sh
cargo build --locked -p gpui_platform --features skia,x11,wayland --example skia
target/debug/examples/skia --skia --animate
target/debug/examples/skia --skia=cpu --transparent
target/debug/examples/skia --wgpu --animate --no-glass
```

The example prints the window system, renderer and driver to stderr. Use
`--no-glass` on both renderers when comparing the same workload. Leave out
`--animate` to stop requesting frames after the view settles.

For an application using this checkout, add `skia` to the features of its
`gpui_platform` dependency alongside `wayland`, `x11` or both. Build all GPUI
crates from the same checkout. An existing GPUI example can also use Skia.

```sh
GPUI_RENDERER=skia cargo run --locked -p gpui --features gpui_platform/skia --example hello_world
```

The Skia crate uses `skia-safe` with the Ganesh GL and Vulkan features. The
first build needs the matching rust-skia binary cache download or the native
Skia build toolchain. The Linux platform still uses the text system from
`gpui_renderer_wgpu`. Selecting Skia does not create a wgpu device for the window.

## Select the renderer in main

Enable the `skia` feature on `gpui_platform` and call `set_renderer` before
creating the first window or offscreen renderer. This example uses the
application's existing `open_windows` startup function.

```rust
use gpui_platform::{Renderer, SkiaBackend, set_renderer};

fn main() -> gpui::Result<()> {
    set_renderer(Renderer::Skia(SkiaBackend::Auto))?;
    gpui_platform::application().run(open_windows);
    Ok(())
}
```

| Choice in Rust | Glass demo flag | Behavior |
| --- | --- | --- |
| `Renderer::Skia(SkiaBackend::Auto)` | `--skia` | Try Vulkan, EGL OpenGL, then CPU. |
| `Renderer::Skia(SkiaBackend::Vulkan)` | `--skia=vulkan` | Require Vulkan. |
| `Renderer::Skia(SkiaBackend::Gl)` | `--skia=gl` | Require EGL OpenGL. |
| `Renderer::Skia(SkiaBackend::Cpu)` | `--skia=cpu` | Use CPU rasterization. |
| `Renderer::Wgpu` | `--wgpu` | Use wgpu. |

The choice applies to all windows in this process, including windows opened
after a display switch. Calling `set_renderer` again with the same value succeeds.
Changing it returns an error. To switch engines, restart the application with
a different choice. The demo uses the same API in its [main function](../gpui_platform/examples/skia.rs).

## Environment defaults

An explicit selection takes precedence over all three environment variables.
Without one, the first window, offscreen renderer or call to
`gpui_platform::selected_renderer()?` resolves and stores the choice.
Check `window.gpu_specs()` to identify the device actually in use.

| Variable | Values | Behavior |
| --- | --- | --- |
| `GPUI_RENDERER` | `wgpu` (default), `skia` | Select the window renderer. Requesting Skia in a build without the feature returns an error. |
| `WACOS_RENDERER` | Same | Compatibility alias used only when `GPUI_RENDERER` is unset. |
| `GPUI_SKIA_BACKEND` | `auto` (default) | Try Vulkan, EGL and then CPU, in order, when initializing a window. Software Vulkan drivers may also succeed. |
| `GPUI_SKIA_BACKEND` | `vulkan`, `gl`, `cpu` | Require that backend. Initialization errors are returned to the caller. |

Vulkan needs a Vulkan 1.1 device and a graphics queue that can present to the
window surface. Ganesh renders into the swapchain images, with acquisition and
presentation synchronized on the same queue. OpenGL uses the window's EGL
framebuffer. CPU rendering uses shared memory on Wayland and softbuffer on
X11. Offscreen tests with `headless-renderer` always use Skia raster when Skia
is selected, independently of the window backend setting.

## Scene and effects

The renderer replays GPUI batches in drawing order, clips to each content mask
and caches images and glyph masks in reusable pages. The Skia feature retains
the original path contours along with GPUI's tiles so canvas winding and
even-odd holes survive. Linux text uses grayscale antialiasing in this backend.
Edges and glyph coverage may differ from wgpu.

Call `window.paint_glass(bounds, radii, px(8.), px(24.))` during painting, after
drawing the background and before drawing the tint, border and foreground.
The last two values are blur sigma and edge displacement in logical pixels.
The painter samples an expanded snapshot of earlier content in the same window.
It cannot read other applications' windows. The wgpu backend skips this effect,
so provide a tint that remains legible on its own.

## Verification

Run the shared pixel tests against both renderers and the Skia-specific tests.

```sh
GPUI_RENDERER=skia cargo test --locked -p gpui_platform --features skia,x11,wayland --test renderer --test skia
GPUI_RENDERER=wgpu cargo test --locked -p gpui_platform --features skia,x11,wayland --test renderer
cargo check --locked -p gpui_platform_linux --no-default-features --features x11,skia
cargo check --locked -p gpui_platform_linux --no-default-features --features wayland,skia
```

In a Wayland session, the smoke test below opens and closes a native window.
For X11 run it in an X11 session with `GPUI_SMOKE_COMPOSITOR=X11` and
`WAYLAND_DISPLAY` unset.

```sh
cargo build --locked -p gpui_platform --features skia,x11,wayland --example platform_smoke
for backend in vulkan gl cpu auto; do
    GPUI_SMOKE_COMPOSITOR=Wayland GPUI_RENDERER=skia GPUI_SKIA_BACKEND="$backend" \
        target/debug/examples/platform_smoke
done
```

The example screenshot was captured from an Ubuntu 24.04 VM using Mesa
llvmpipe. A software Vulkan or EGL run verifies those API paths. Hardware
performance, physical GPU loss and non-Linux targets need separate validation.
