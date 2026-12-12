#![cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux;
mod renderer_config;

pub use linux::{current_platform, linux_platform};
#[cfg(feature = "skia")]
pub use renderer_config::SkiaBackend;
pub use renderer_config::{Renderer, selected_renderer, set_renderer};
