//! A small scene shared by the Linux window renderers.
//! Use --animate for motion, --transparent for an alpha window, and
//! --no-glass to compare the same primitives on Skia and wgpu.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn main() -> anyhow::Result<()> {
    use gpui_platform::{Renderer, SkiaBackend, set_renderer};

    // A choice in main applies to every window. With no flag, keep the
    // application's normal environment-based selection.
    for arg in std::env::args().skip(1) {
        if arg == "--wgpu" {
            set_renderer(Renderer::Wgpu)?;
        } else if arg == "--skia" {
            set_renderer(Renderer::Skia(SkiaBackend::Auto))?;
        } else if let Some(value) = arg.strip_prefix("--skia=") {
            set_renderer(Renderer::Skia(value.parse()?))?;
        }
    }
    demo::run();
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
fn main() {
    eprintln!("The Skia window backend is available on Linux.");
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod demo {
    use gpui::{
        App, BorderStyle, Bounds, BoxShadow, Context, FontWeight, PathBuilder, RenderImage, Window,
        WindowBounds, WindowOptions, canvas, div, fill, linear_color_stop, linear_gradient, point,
        prelude::*, px, quad, rgb, rgba, size,
    };
    use std::{borrow::Cow, sync::Arc, time::Instant};

    struct Demo {
        image: Arc<RenderImage>,
        start: Instant,
        animate: bool,
        logged: bool,
        transparent: bool,
        glass: bool,
    }

    impl Render for Demo {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if !self.logged {
                eprintln!("{} {:?}", cx.compositor_name(), window.gpu_specs());
                self.logged = true;
            }
            let phase = if self.animate {
                window.request_animation_frame();
                self.start.elapsed().as_secs_f32().sin()
            } else {
                0.
            };
            let image = self.image.clone();
            let transparent = self.transparent;
            let glass = self.glass;
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .font_family("IBM Plex Sans")
                .text_color(rgb(0xffffff))
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let width = f32::from(bounds.size.width);
                            let height = f32::from(bounds.size.height);
                            let at = |x: f32, y: f32| point(px(x), px(y));
                            let region = |x, y, w, h| Bounds::new(at(x, y), size(px(w), px(h)));
                            let backdrop = linear_gradient(
                                122.,
                                linear_color_stop(rgb(0x13234b), 0.),
                                linear_color_stop(rgb(0x6041c1), 1.),
                            );
                            if !transparent {
                                window.paint_quad(fill(bounds, backdrop));
                            }
                            let orbit =
                                region(width * 0.64 + phase * 55., height * 0.08, 140., 140.);
                            window.paint_quad(fill(orbit, rgb(0xffb863)).corner_radii(px(70.)));
                            let wave = |dy: f32| {
                                let mut path = PathBuilder::fill();
                                path.move_to(at(0., height * 0.57 + dy));
                                path.cubic_bezier_to(
                                    at(width, height * 0.38 + dy),
                                    at(width * 0.34, dy - 30.),
                                    at(width * 0.6, height + dy),
                                );
                                path.line_to(at(width, height));
                                path.line_to(at(0., height));
                                path.close();
                                path.build()
                            };
                            for (offset, from, to) in [
                                (0., 0x9673ff, 0xee6fb2),
                                (52., 0x229ac4, 0x314ab8),
                                (96., 0x142864, 0x171940),
                            ] {
                                if let Ok(path) = wave(offset + phase * 19.) {
                                    window.paint_path(
                                        path,
                                        linear_gradient(
                                            105.,
                                            linear_color_stop(rgb(from), 0.),
                                            linear_color_stop(rgb(to), 1.),
                                        ),
                                    );
                                }
                            }

                            let card = region(width * 0.5 - 186., height * 0.5 - 99., 372., 198.);
                            let radii = px(30.).into();
                            window.paint_drop_shadows(
                                card,
                                radii,
                                &[BoxShadow::new(px(0.), px(14.), rgba(0x0a0c3066).into())
                                    .blur_radius(px(18.))],
                            );
                            if glass {
                                window.paint_glass(card, radii, px(8.), px(24.));
                            }
                            window.paint_quad(quad(
                                card,
                                radii,
                                rgba(0x1016304a),
                                px(1.),
                                rgba(0xffffff9a),
                                BorderStyle::Solid,
                            ));
                            window.paint_inset_shadows(
                                card,
                                radii,
                                &[BoxShadow::new(px(0.), px(1.), rgba(0xffffff55).into())
                                    .blur_radius(px(3.))
                                    .inset()],
                            );
                            let tile = region(width * 0.5 - 19., height * 0.5 - 70., 38., 38.);
                            if let Err(err) =
                                window.paint_image(tile, tile, px(11.).into(), image, 0, false)
                            {
                                eprintln!("Sprite error: {err:#}");
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .pt(px(42.))
                        .gap(px(5.))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(32.))
                                .child("GPUI Glass"),
                        )
                        .child(
                            div()
                                .text_size(px(15.))
                                .child("Paths, layers and live refraction"),
                        ),
                )
        }
    }

    pub fn run() {
        let animate = std::env::args().any(|a| a == "--animate");
        let transparent = std::env::args().any(|a| a == "--transparent");
        let glass = !std::env::args().any(|a| a == "--no-glass");
        gpui_platform::application().run(move |cx: &mut App| {
            let regular =
                include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");
            let semibold =
                include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBold.ttf");
            if let Err(e) = cx.text_system().add_fonts(vec![
                Cow::Borrowed(regular.as_slice()),
                Cow::Borrowed(semibold.as_slice()),
            ]) {
                eprintln!("Font setup: {e:#}");
            }
            let bounds = Bounds::centered(None, size(px(720.), px(450.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: if transparent {
                    gpui::WindowBackgroundAppearance::Transparent
                } else {
                    gpui::WindowBackgroundAppearance::Opaque
                },
                ..Default::default()
            };
            let pixels = image::RgbaImage::from_fn(64, 64, |x, y| {
                // RenderImage consumes BGRA rows.
                if (x.abs_diff(32) + y.abs_diff(32)) < 18 {
                    image::Rgba([255, 255, 255, 255])
                } else {
                    image::Rgba([255, (220 - y * 2) as u8, (40 + x * 2) as u8, 255])
                }
            });
            let image = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
            cx.open_window(options, move |_, cx| {
                cx.new(|_| Demo {
                    image,
                    start: Instant::now(),
                    animate,
                    logged: false,
                    transparent,
                    glass,
                })
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    }
}
