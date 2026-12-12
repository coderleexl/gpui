//! Pixel checks specific to the Skia canvas. Shared tests are in renderer.rs.
#![cfg(all(target_os = "linux", feature = "skia"))]
use anyhow::{Context as _, Result};
use gpui::{
    AtlasKey, BorderStyle, Bounds, ContentMask, Corners, DevicePixels, Edges, GlassEffect, Hsla,
    ImageId, PaintSurface, PaintedPath, PathBuilder, PlatformHeadlessRenderer, PolychromeSprite,
    Quad, RenderImageParams, ScaledPixels, Scene, Shadow, black, blue, point, px, red, size, white,
};
use gpui_renderer_skia::Headless;
use std::borrow::Cow;

fn region(x: f32, y: f32, w: f32, h: f32) -> Bounds<ScaledPixels> {
    Bounds::new(point(x.into(), y.into()), size(w.into(), h.into()))
}

fn quad(bounds: Bounds<ScaledPixels>, color: Hsla) -> Quad {
    Quad {
        order: 0,
        bounds,
        content_mask: ContentMask { bounds },
        background: color.into(),
        border_color: color,
        border_widths: Edges::default(),
        border_style: BorderStyle::Solid,
        corner_radii: Corners::default(),
    }
}

fn draw(scene: &mut Scene) -> Result<image::RgbaImage> {
    scene.finish();
    Headless::new()?.render_scene_to_image(scene, size(DevicePixels(96), DevicePixels(64)))
}

fn glass(sigma: f32, refraction: f32) -> PaintSurface {
    let bounds = region(16., 8., 64., 48.);
    PaintSurface {
        order: 0,
        bounds,
        content_mask: ContentMask { bounds },
        glass: GlassEffect {
            radii: Corners::all(ScaledPixels(12.)),
            sigma,
            refraction,
            opacity: 1.,
        },
    }
}

#[test]
fn startup_selection_controls_offscreen_rendering() -> Result<()> {
    use gpui_platform::{
        Renderer, SkiaBackend, current_headless_renderer, selected_renderer, set_renderer,
    };

    let selection = Renderer::Skia(SkiaBackend::Cpu);
    set_renderer(selection)?;
    set_renderer(selection)?;
    assert!(set_renderer(Renderer::Wgpu).is_err());
    assert_eq!(selected_renderer()?, selection);

    // A Skia-only effect proves the factory used the selected renderer.
    let mut scene = Scene::default();
    scene.insert_primitive(quad(region(0., 0., 48., 64.), red()));
    scene.insert_primitive(quad(region(48., 0., 48., 64.), blue()));
    scene.insert_primitive(glass(4., 0.));
    scene.finish();
    let mut renderer = current_headless_renderer()?.context("missing Linux renderer")?;
    let image = renderer.render_scene_to_image(&scene, size(DevicePixels(96), DevicePixels(64)))?;
    let pixel = image.get_pixel(47, 24).0;
    assert!(pixel[0] > 60 && pixel[2] > 60, "{pixel:?}");
    Ok(())
}

#[test]
fn blur_reads_only_preceding_layers_and_clips_to_the_mask() -> Result<()> {
    let mut scene = Scene::default();
    scene.insert_primitive(quad(region(0., 0., 48., 64.), red()));
    scene.insert_primitive(quad(region(48., 0., 48., 64.), blue()));
    let mut layer = glass(4., 0.);
    layer.content_mask.bounds = region(16., 8., 64., 32.);
    scene.insert_primitive(layer);
    scene.insert_primitive(quad(region(46., 12., 4., 8.), white()));
    let image = draw(&mut scene)?;
    let mixed = image.get_pixel(47, 24).0;
    assert!(mixed[0] > 60 && mixed[2] > 60, "{mixed:?}");
    assert_eq!(image.get_pixel(47, 42).0, [255, 0, 0, 255]);
    assert_eq!(image.get_pixel(46, 16).0, [255; 4]);
    Ok(())
}

#[test]
fn refraction_preserves_corner_pixels_and_bends_a_stripe() -> Result<()> {
    let mut scene = Scene::default();
    scene.insert_primitive(quad(region(16., 8., 5., 48.), red()));
    scene.insert_primitive(quad(region(28., 8., 8., 48.), blue()));
    scene.insert_primitive(glass(0., 14.));
    let image = draw(&mut scene)?;
    assert_eq!(image.get_pixel(16, 8).0, [255, 0, 0, 255]);
    assert_eq!(image.get_pixel(18, 32).0, [0, 0, 255, 255]);
    Ok(())
}

#[test]
fn scaled_even_odd_path_keeps_its_hole_and_clip() -> Result<()> {
    let mut path = PathBuilder::fill();
    let p = |x, y| point(px(x), px(y));
    path.move_to(p(2., 2.));
    path.line_to(p(30., 2.));
    path.curve_to(p(30., 30.), p(40., 16.));
    path.line_to(p(2., 30.));
    path.close();
    path.add_polygon(&[p(8., 8.), p(18., 8.), p(18., 18.), p(8., 18.)], true);
    let mask = ContentMask {
        bounds: Bounds::new(p(0., 0.), size(px(48.), px(24.))),
    };
    let mut scene = Scene::default();
    scene.insert_primitive(PaintedPath::new(path.build()?, 2., mask, white().into()));
    let image = draw(&mut scene)?;
    assert_eq!(image.get_pixel(8, 8).0, [255; 4]);
    assert_eq!(image.get_pixel(20, 20).0, [0, 0, 0, 255]);
    assert_eq!(image.get_pixel(66, 32).0, [255; 4]);
    assert_eq!(image.get_pixel(8, 50).0, [0, 0, 0, 255]);
    Ok(())
}

#[test]
fn inset_shadow_is_inside_a_rounded_clip() -> Result<()> {
    let mut scene = Scene::default();
    let bounds = region(10., 10., 60., 32.);
    let mut q = quad(bounds, white());
    q.corner_radii = Corners::all(ScaledPixels(9.));
    scene.insert_primitive(q);
    scene.insert_primitive(Shadow {
        order: 0,
        blur_radius: ScaledPixels(2.),
        bounds,
        corner_radii: Corners::all(ScaledPixels(9.)),
        content_mask: ContentMask { bounds },
        color: black(),
        shape_bounds: region(16., 16., 48., 20.),
        shape_corner_radii: Corners::all(ScaledPixels(4.)),
        inset: true.into(),
        pad: 0,
    });
    let image = draw(&mut scene)?;
    assert!(image.get_pixel(30, 11)[0] < 80);
    assert_eq!(image.get_pixel(35, 25).0, [255; 4]);
    assert_eq!(image.get_pixel(10, 10).0, [0, 0, 0, 255]);
    Ok(())
}

#[test]
fn stale_scene_cannot_sample_a_reallocated_tile() -> Result<()> {
    let mut renderer = Headless::new()?;
    let atlas = renderer.sprite_atlas();
    let key = |id| {
        AtlasKey::Image(RenderImageParams {
            image_id: ImageId(id),
            frame_index: 0,
        })
    };
    let add = |id, color: [u8; 4]| {
        atlas
            .get_or_insert_with(key(id), &mut || {
                Ok(Some((
                    size(DevicePixels(1), DevicePixels(1)),
                    Cow::Borrowed(&color),
                )))
            })
            .and_then(|tile| tile.context("No image tile"))
    };
    let old = add(0, [0, 0, 255, 255])?;
    let _keeper = add(1, [255; 4])?;
    let bounds = region(0., 0., 8., 8.);
    let mut scene = Scene::default();
    scene.insert_primitive(PolychromeSprite {
        order: 0,
        pad: 0,
        tile: old,
        grayscale: false.into(),
        opacity: 1.,
        bounds,
        content_mask: ContentMask { bounds },
        corner_radii: Corners::default(),
    });
    scene.finish();
    let dimensions = size(DevicePixels(8), DevicePixels(8));
    let before = renderer.render_scene_to_image(&scene, dimensions)?;
    assert_eq!(before.get_pixel(4, 4).0, [255, 0, 0, 255]);
    atlas.remove(&key(0));
    let _replacement = add(2, [255, 0, 0, 255])?;
    let after = renderer.render_scene_to_image(&scene, dimensions)?;
    assert_eq!(after.get_pixel(4, 4).0, [0, 0, 0, 255]);
    Ok(())
}
