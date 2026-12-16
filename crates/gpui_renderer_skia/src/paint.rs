//! Replay GPUI's ordered batches. All geometry and masks here are in device pixels.
use crate::atlas::Atlas;
use anyhow::{Context as _, Result};
use gpui::{
    AtlasTile, Background, BorderStyle, Bounds, CanvasFill, ColorSpace, Corners, Hsla,
    PaintSurface, PaintedPath, PrimitiveBatch, Quad, ScaledPixels, Scene, Shadow,
    TransformationMatrix, Underline,
};
use skia_safe::{
    BlurStyle, Canvas, ClipOp, Color, Color4f, Data, FilterMode, MaskFilter, Matrix, MipmapMode,
    Paint, PathBuilder, PathEffect, PathFillType, RRect, Rect, RuntimeEffect, SamplingOptions,
    Surface, TileMode, Vector, canvas::SrcRectConstraint, color_filters, gradient, image_filters,
};

fn rect(bounds: Bounds<ScaledPixels>) -> Rect {
    Rect::from_xywh(
        bounds.origin.x.0,
        bounds.origin.y.0,
        bounds.size.width.0,
        bounds.size.height.0,
    )
}

fn rounded(bounds: Rect, corners: Corners<ScaledPixels>) -> RRect {
    let radii = [
        corners.top_left,
        corners.top_right,
        corners.bottom_right,
        corners.bottom_left,
    ]
    .map(|r| Vector::new(r.0.max(0.), r.0.max(0.)));
    RRect::new_rect_radii(bounds, &radii)
}

fn rgba(color: Hsla) -> Color4f {
    let c = color.to_rgb();
    Color4f::new(c.r, c.g, c.b, c.a)
}

fn solid(color: Hsla) -> Paint {
    let mut paint = Paint::new(rgba(color), None);
    paint.set_anti_alias(true);
    paint
}

fn clipped(canvas: &Canvas, bounds: Bounds<ScaledPixels>, draw: impl FnOnce()) {
    let count = canvas.save();
    canvas.clip_rect(rect(bounds), ClipOp::Intersect, false);
    if !canvas.is_clip_empty() {
        draw();
    }
    canvas.restore_to_count(count);
}

// Coordinates match the shader backgrounds in gpui_renderer_wgpu. Both effects
// are compiled once per renderer, never as a side effect of each animation frame.
const PATTERN: &str = r#"
uniform float4 color;
uniform float2 origin;
uniform float width;
uniform float period;
half4 main(float2 xy) {
    float2 p = xy - origin;
    float coverage;
    if (period == 0) {
        coverage = mod(floor(p.x / width) + floor(p.y / width), 2.0);
    } else {
        float distance = abs(mod(p.x + p.y + period * 0.5, period) - period * 0.5);
        coverage = clamp(0.5 - 0.70710678 * (distance - width * 0.5), 0.0, 1.0);
    }
    return half4(color.rgb, 1) * half(coverage * color.a);
}"#;

// The child texture is a bounded snapshot, never the image currently being painted.
const GLASS: &str = r#"
uniform shader backdrop;
uniform float2 offset;
uniform float2 center;
uniform float2 extent;
uniform float strength;
half4 main(float2 p) {
    float2 q = (p - center) / extent;
    float r = min(1.0, max(abs(q.x), abs(q.y)));
    float2 bend = strength * q * smoothstep(0.35, 1.0, r);
    return backdrop.eval(p - offset - bend);
}"#;

pub(crate) struct Painter {
    pattern: RuntimeEffect,
    glass: RuntimeEffect,
}

impl Painter {
    pub fn new() -> Result<Self> {
        let compile =
            |src: &str| RuntimeEffect::make_for_shader(src, None).map_err(anyhow::Error::msg);
        Ok(Self {
            pattern: compile(PATTERN)?,
            glass: compile(GLASS)?,
        })
    }

    fn fill(&self, bg: Background, bounds: Rect) -> Paint {
        let mut paint = Paint::default();
        paint.set_anti_alias(true);
        let mut pattern = |color: Hsla, width: f32, period: f32| {
            let c = rgba(color);
            let args = [
                c.r,
                c.g,
                c.b,
                c.a,
                bounds.left,
                bounds.top,
                width.max(0.001),
                period.max(0.),
            ];
            let shader =
                self.pattern
                    .make_shader(Data::new_copy(bytemuck::bytes_of(&args)), &[], None);
            paint.set_shader(shader);
        };
        match bg.canvas_fill() {
            CanvasFill::Solid(c) => return solid(c),
            CanvasFill::Checkerboard(c, size) => pattern(c, size, 0.),
            CanvasFill::Stripes(c, width, gap) => pattern(c, width, width + gap),
            CanvasFill::Gradient(angle, stops, space) => {
                let (w, h) = (bounds.width(), bounds.height());
                let (sin, cos) = (angle - 90.).to_radians().sin_cos();
                let (x, y) = (cos * w, sin * h);
                let extent = if x.abs() > y.abs() { w } else { h };
                let factor = extent / x.hypot(y).max(f32::EPSILON);
                let at = |t: f32| {
                    (
                        bounds.center_x() + x * factor * (t - 0.5),
                        bounds.center_y() + y * factor * (t - 0.5),
                    )
                };
                let colors = stops.map(|s| rgba(s.color));
                let a = stops[0].percentage;
                let b = stops[1].percentage;
                let endpoints = if a == b {
                    (at(a - 0.00001), at(b + 0.00001))
                } else {
                    (at(a), at(b))
                };
                let colors = gradient::Colors::new(&colors, None, TileMode::Clamp, None);
                let interpolation = gradient::Interpolation {
                    color_space: match space {
                        ColorSpace::Srgb => gradient::interpolation::ColorSpace::Destination,
                        ColorSpace::Oklab => gradient::interpolation::ColorSpace::OKLab,
                    },
                    ..Default::default()
                };
                let grad = gradient::Gradient::new(colors, interpolation);
                paint
                    .set_dither(true)
                    .set_shader(gradient::shaders::linear_gradient(endpoints, &grad, None));
            }
        }
        paint
    }

    pub fn render(
        &self,
        surface: &mut Surface,
        scene: &Scene,
        atlas: &Atlas,
        transparent: bool,
    ) -> Result<()> {
        surface.canvas().clear(if transparent {
            Color::TRANSPARENT
        } else {
            Color::BLACK
        });
        for batch in scene.batches() {
            let canvas = surface.canvas();
            match batch {
                PrimitiveBatch::Quads(range) => {
                    for q in &scene.quads[range] {
                        clipped(canvas, q.content_mask.bounds, || self.quad(canvas, q));
                    }
                }
                PrimitiveBatch::Shadows(range) => {
                    for s in &scene.shadows[range] {
                        clipped(canvas, s.content_mask.bounds, || shadow(canvas, s));
                    }
                }
                PrimitiveBatch::Paths(range) => {
                    for p in &scene.paths[range] {
                        self.path(canvas, p);
                    }
                }
                PrimitiveBatch::Underlines(range) => {
                    for u in &scene.underlines[range] {
                        clipped(canvas, u.content_mask.bounds, || underline(canvas, u));
                    }
                }
                PrimitiveBatch::MonochromeSprites { range, .. } => {
                    for s in &scene.monochrome_sprites[range] {
                        clipped(canvas, s.content_mask.bounds, || {
                            mask(
                                canvas,
                                atlas,
                                &s.tile,
                                rect(s.bounds),
                                s.color,
                                s.transformation,
                            )
                        });
                    }
                }
                PrimitiveBatch::SubpixelSprites { range, .. } => {
                    for s in &scene.subpixel_sprites[range] {
                        clipped(canvas, s.content_mask.bounds, || {
                            mask(
                                canvas,
                                atlas,
                                &s.tile,
                                rect(s.bounds),
                                s.color,
                                s.transformation,
                            )
                        });
                    }
                }
                PrimitiveBatch::PolychromeSprites { range, .. } => {
                    for s in &scene.polychrome_sprites[range] {
                        clipped(canvas, s.content_mask.bounds, || {
                            let dst = rect(s.bounds);
                            canvas.clip_rrect(
                                rounded(dst, s.corner_radii),
                                ClipOp::Intersect,
                                true,
                            );
                            let mut paint = Paint::default();
                            paint.set_anti_alias(true);
                            paint.set_alpha_f(s.opacity);
                            if s.grayscale.as_bool() {
                                let mut matrix = [0.; 20];
                                for i in [0, 5, 10] {
                                    matrix[i..i + 3].copy_from_slice(&[0.2126, 0.7152, 0.0722]);
                                }
                                matrix[18] = 1.;
                                paint.set_color_filter(color_filters::matrix_row_major(
                                    &matrix, None,
                                ));
                            }
                            sprite(canvas, atlas, &s.tile, dst, &paint);
                        });
                    }
                }
                PrimitiveBatch::Surfaces(range) => {
                    for layer in &scene.surfaces[range] {
                        self.backdrop(surface, layer)?;
                    }
                }
                // Native child views are composited by the window system.
                PrimitiveBatch::NativeViews(_) => {}
            }
        }
        Ok(())
    }

    fn quad(&self, canvas: &Canvas, q: &Quad) {
        let bounds = rect(q.bounds);
        let outer = rounded(bounds, q.corner_radii);
        if !q.background.is_transparent() {
            canvas.draw_rrect(outer, &self.fill(q.background, bounds));
        }
        let edges = q.border_widths;
        let [l, t, r, b] = [edges.left, edges.top, edges.right, edges.bottom].map(|w| w.0.max(0.));
        let width = l.max(t).max(r).max(b);
        if width <= 0. || q.border_color.is_transparent() {
            return;
        }
        let mut paint = solid(q.border_color);
        let inner = Rect::new(
            bounds.left + l,
            bounds.top + t,
            bounds.right - r,
            bounds.bottom - b,
        );
        let mut radii = *outer.radii_ref();
        for (radius, (x, y)) in radii.iter_mut().zip([(l, t), (r, t), (r, b), (l, b)]) {
            radius.x = (radius.x - x).max(0.);
            radius.y = (radius.y - y).max(0.);
        }
        match q.border_style {
            BorderStyle::Solid => {
                if !inner.is_empty() {
                    let inner_rrect = RRect::new_rect_radii(inner, &radii);
                    canvas.draw_drrect(outer, inner_rrect, &paint);
                } else {
                    canvas.draw_rrect(outer, &paint);
                }
            }
            BorderStyle::Dashed => {
                canvas.clip_rrect(outer, ClipOp::Intersect, true);
                if !inner.is_empty() {
                    canvas.clip_rrect(
                        RRect::new_rect_radii(inner, &radii),
                        ClipOp::Difference,
                        true,
                    );
                }
                let mut center = outer;
                center.inset((width * 0.5, width * 0.5));
                paint
                    .set_stroke(true)
                    .set_stroke_width(width)
                    .set_path_effect(PathEffect::dash(&[width * 3., width * 3.], 0.));
                canvas.draw_rrect(center, &paint);
            }
        }
    }

    fn path(&self, canvas: &Canvas, path: &PaintedPath) {
        let (curves, scale, fill) = path.outline();
        clipped(canvas, fill.content_mask.bounds, || {
            let mut builder = PathBuilder::new_with_fill_type(if fill.even_odd.as_bool() {
                PathFillType::EvenOdd
            } else {
                PathFillType::Winding
            });
            let mut current = None;
            for c in curves {
                let (start, end) = if c.sign < 0. {
                    (c.p1, c.p0)
                } else {
                    (c.p0, c.p1)
                };
                if current != Some(start) {
                    if current.is_some() {
                        builder.close();
                    }
                    builder.move_to((start.x * scale, start.y * scale));
                }
                let to = (end.x * scale, end.y * scale);
                if c.a.x == 0. && c.a.y == 0. {
                    builder.line_to(to);
                } else {
                    // Curves are stored top-to-bottom as p0 + b*t + a*t².
                    let ctrl = (
                        (c.p0.x + c.b.x * 0.5) * scale,
                        (c.p0.y + c.b.y * 0.5) * scale,
                    );
                    builder.quad_to(ctrl, to);
                }
                current = Some(end);
            }
            builder.close();
            canvas.draw_path(&builder.detach(), &self.fill(fill.color, rect(fill.bounds)));
        });
    }

    fn backdrop(&self, surface: &mut Surface, layer: &PaintSurface) -> Result<()> {
        let bounds = rect(layer.bounds);
        let glass = &layer.glass;
        if bounds.is_empty() || glass.opacity <= 0. {
            return Ok(());
        }
        let sigma = glass.sigma.min(128.);
        let margin = (3. * sigma + glass.refraction + 1.).ceil();
        // Align the offscreen backdrop capture rectangle outward to a 64px grid so
        // animated glass panels reuse cached Skia/GL scratch surfaces instead of
        // allocating a distinct texture size on every animation frame.
        const ALIGN: i32 = 64;
        let left = ((bounds.left - margin).floor().max(0.) as i32) & !(ALIGN - 1);
        let top = ((bounds.top - margin).floor().max(0.) as i32) & !(ALIGN - 1);
        let right = ((((bounds.right + margin).ceil() as i32) + ALIGN - 1) & !(ALIGN - 1))
            .min(surface.width());
        let bottom = ((((bounds.bottom + margin).ceil() as i32) + ALIGN - 1) & !(ALIGN - 1))
            .min(surface.height());
        let region = skia_safe::IRect::new(left, top, right, bottom);
        if region.is_empty() {
            return Ok(());
        }
        let snapshot = surface
            .image_snapshot_with_bounds(region)
            .context("Capturing Skia backdrop")?;
        let source = snapshot
            .to_shader(None, FilterMode::Linear, None)
            .context("Creating backdrop sampler")?;
        let args = [
            region.left as f32,
            region.top as f32,
            bounds.center_x(),
            bounds.center_y(),
            bounds.width() * 0.5,
            bounds.height() * 0.5,
            glass.refraction,
        ];
        let shader = self
            .glass
            .make_shader(
                Data::new_copy(bytemuck::bytes_of(&args)),
                &[source.into()],
                None,
            )
            .context("Creating Skia glass effect")?;
        let mut paint = Paint::default();
        paint.set_shader(shader).set_alpha_f(glass.opacity);
        if sigma > 0. {
            paint.set_image_filter(image_filters::blur(
                (sigma, sigma),
                TileMode::Clamp,
                None,
                None,
            ));
        }
        let canvas = surface.canvas();
        clipped(canvas, layer.content_mask.bounds, || {
            canvas.clip_rrect(rounded(bounds, glass.radii), ClipOp::Intersect, true);
            canvas.draw_rect(Rect::from_irect(region), &paint);
        });
        Ok(())
    }
}

fn shadow(canvas: &Canvas, s: &Shadow) {
    let mut paint = solid(s.color);
    if s.blur_radius.0 > 0. {
        paint.set_mask_filter(MaskFilter::blur(BlurStyle::Normal, s.blur_radius.0, None));
    }
    let shape = rounded(rect(s.shape_bounds), s.shape_corner_radii);
    if s.inset.as_bool() {
        let bounds = rect(s.bounds);
        canvas.clip_rrect(rounded(bounds, s.corner_radii), ClipOp::Intersect, true);
        let mut outer = bounds;
        let pad = 3. * s.blur_radius.0 + 1.;
        outer.outset((pad, pad));
        let mut ring = PathBuilder::new_with_fill_type(PathFillType::EvenOdd);
        ring.add_rect(outer, None, None)
            .add_rrect(shape, None, None);
        canvas.draw_path(&ring.detach(), &paint);
    } else {
        canvas.draw_rrect(shape, &paint);
    }
}

fn underline(canvas: &Canvas, u: &Underline) {
    let r = rect(u.bounds);
    let mut paint = solid(u.color);
    if !u.wavy.as_bool() || r.height() <= 0. {
        canvas.draw_rect(r, &paint);
        return;
    }
    canvas.clip_rect(r, ClipOp::Intersect, false);
    let amplitude = u.wave_thickness.0 * 0.8;
    let frequency = std::f32::consts::TAU * u.wave_thickness.0 / r.height().powi(2);
    paint.set_stroke(true).set_stroke_width(u.thickness.0);
    let mut path = PathBuilder::new();
    let clip = canvas.local_clip_bounds().unwrap_or(r);
    let left = (clip.left - r.left).max(0.).floor() as i32;
    let right = (clip.right - r.left).min(r.width()).ceil() as i32;
    for i in left..=right {
        let x = i as f32;
        let point = (r.left + x, r.center_y() + amplitude * (x * frequency).sin());
        if i == left {
            path.move_to(point);
        } else {
            path.line_to(point);
        }
    }
    canvas.draw_path(&path.detach(), &paint);
}

fn mask(
    canvas: &Canvas,
    atlas: &Atlas,
    tile: &AtlasTile,
    dst: Rect,
    color: Hsla,
    transform: TransformationMatrix,
) {
    let [[a, b], [c, d]] = transform.rotation_scale;
    let [tx, ty] = transform.translation;
    canvas.concat(&Matrix::new_all(a, b, tx, c, d, ty, 0., 0., 1.));
    sprite(canvas, atlas, tile, dst, &solid(color));
}

fn sprite(canvas: &Canvas, atlas: &Atlas, tile: &AtlasTile, dst: Rect, paint: &Paint) {
    let Some(image) = atlas.image(tile) else {
        return;
    };
    let b = tile.bounds;
    let src = Rect::from_xywh(
        b.origin.x.0 as f32,
        b.origin.y.0 as f32,
        b.size.width.0 as f32,
        b.size.height.0 as f32,
    );
    let full_image = src.left == 0.
        && src.top == 0.
        && src.right == image.width() as f32
        && src.bottom == image.height() as f32;
    let sampling = if full_image
        && image.has_mipmaps()
        && (dst.width() < src.width() * 0.99 || dst.height() < src.height() * 0.99)
    {
        SamplingOptions::new(FilterMode::Linear, MipmapMode::Linear)
    } else {
        SamplingOptions::new(FilterMode::Linear, MipmapMode::None)
    };
    canvas.draw_image_rect_with_sampling_options(
        &image,
        if full_image {
            None
        } else {
            Some((&src, SrcRectConstraint::Strict))
        },
        dst,
        sampling,
        paint,
    );
}
