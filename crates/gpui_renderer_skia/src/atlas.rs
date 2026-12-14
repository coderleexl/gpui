use anyhow::{Context as _, Result, ensure};
use etagere::{AllocId, AtlasAllocator, size2};
use gpui::{
    AtlasBackend, AtlasKey, AtlasState, AtlasTextureId, AtlasTextureKind, AtlasTile, Bounds,
    DevicePixels, PlatformAtlas, Size, TileId, point,
};
use parking_lot::Mutex;
use skia_safe::{AlphaType, ColorType, Data, Image, ImageInfo, images};
use std::{borrow::Cow, collections::HashMap, sync::Arc};

#[derive(Default)]
pub(crate) struct Atlas(Mutex<AtlasState<Images>>);

#[derive(Default)]
struct Images {
    next: u32,
    pages: HashMap<AtlasTextureId, Page>,
}

// Keep raster data across context loss. Skia uploads immutable snapshots on
// demand. A write uses copy-on-write if a previous frame still owns the image.
struct Page {
    allocator: AtlasAllocator,
    live: HashMap<u32, AllocId>,
    pixels: Arc<[u8]>,
    info: ImageInfo,
    snapshot: Option<Image>,
    dedicated: bool,
    is_image: bool,
}

impl Page {
    fn new(size: etagere::Size, kind: AtlasTextureKind, is_image: bool, dedicated: bool) -> Self {
        let (format, alpha) = match kind {
            AtlasTextureKind::Polychrome => (ColorType::BGRA8888, AlphaType::Premul),
            AtlasTextureKind::Monochrome | AtlasTextureKind::Subpixel => {
                (ColorType::Alpha8, AlphaType::Premul)
            }
        };
        let info = ImageInfo::new((size.width, size.height), format, alpha, None);
        let pixels = vec![0; info.min_row_bytes() * size.height as usize].into();
        Self {
            allocator: AtlasAllocator::new(size),
            live: HashMap::new(),
            pixels,
            info,
            snapshot: None,
            dedicated,
            is_image,
        }
    }
    fn write(&mut self, tile: AtlasTile, bytes: &[u8]) {
        self.snapshot.take();
        let stride = self.info.min_row_bytes();
        let pixels = Arc::make_mut(&mut self.pixels);
        let x = tile.bounds.origin.x.0 as usize;
        let y = tile.bounds.origin.y.0 as usize;
        let width = tile.bounds.size.width.0 as usize;
        let bpp = self.info.bytes_per_pixel();
        let input_stride = bytes.len() / tile.bounds.size.height.0 as usize;
        for (row, src) in bytes.chunks_exact(input_stride).enumerate() {
            let start = (y + row) * stride + x * bpp;
            let dst = &mut pixels[start..start + width * bpp];
            if tile.texture_id.kind == AtlasTextureKind::Subpixel {
                // Collapse a replayed LCD mask to grayscale on the Skia canvas.
                for (v, p) in dst.iter_mut().zip(src.chunks_exact(4)) {
                    *v = ((p[0] as u16 + p[1] as u16 * 2 + p[2] as u16) / 4) as u8;
                }
            } else if tile.texture_id.kind == AtlasTextureKind::Polychrome {
                // Premultiply incoming straight-alpha BGRA8888 so Skia mipmap generation
                // and GPU filtering never bleed transparent edge RGB into curved corners.
                for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    let a = s[3] as u16;
                    if a == 255 {
                        d.copy_from_slice(s);
                    } else if a == 0 {
                        d.fill(0);
                    } else {
                        d[0] = ((s[0] as u16 * a + 127) / 255) as u8;
                        d[1] = ((s[1] as u16 * a + 127) / 255) as u8;
                        d[2] = ((s[2] as u16 * a + 127) / 255) as u8;
                        d[3] = a as u8;
                    }
                }
            } else {
                dst.copy_from_slice(src);
            }
        }
    }
}

impl Atlas {
    pub(crate) fn image(&self, tile: &AtlasTile) -> Option<Image> {
        let mut state = self.0.lock();
        let page = state.backend.pages.get_mut(&tile.texture_id)?;
        page.live.get(&tile.tile_id.0)?;
        if page.snapshot.is_none() {
            let base = images::raster_from_data(
                &page.info,
                Data::new_with_owner(page.pixels.clone()),
                page.info.min_row_bytes(),
            );
            page.snapshot =
                if page.dedicated && page.is_image && page.info.width() >= 64 && page.info.height() >= 64 {
                    base.map(|img| img.with_default_mipmaps().unwrap_or(img))
                } else {
                    base
                };
        }
        page.snapshot.clone()
    }
}

impl PlatformAtlas for Atlas {
    fn get_or_insert_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        self.0.lock().get_or_insert_with(key, build)
    }
    fn remove(&self, key: &AtlasKey) {
        self.0.lock().remove(key);
    }
    fn remove_where(&self, predicate: &mut dyn FnMut(&AtlasKey) -> bool) {
        self.0.lock().remove_where(predicate);
    }
    fn texture_bytes(&self, id: AtlasTextureId) -> usize {
        self.0.lock().backend.texture_bytes(id)
    }
    fn take_glyphs_invalidated(&self) -> bool {
        self.0.lock().glyphs_invalidated_flag().take()
    }
}

impl AtlasBackend for Images {
    fn insert(
        &mut self,
        kind: AtlasTextureKind,
        is_image: bool,
        size: Size<DevicePixels>,
        bytes: &[u8],
    ) -> Result<AtlasTile> {
        let (width, height) = (size.width.0, size.height.0);
        ensure!(
            (1..=16384).contains(&width) && (1..=16384).contains(&height),
            "Invalid Skia atlas dimensions {size:?}"
        );
        let stride = if kind == AtlasTextureKind::Monochrome {
            1
        } else {
            4
        };
        ensure!(
            width as usize * height as usize * stride == bytes.len(),
            "Incorrect Skia tile byte count for {size:?}"
        );
        let requested = size2(width, height);
        let dedicated =
            (kind == AtlasTextureKind::Polychrome && is_image) || width > 512 || height > 512;
        let tile_id = TileId(self.next);
        self.next = self.next.checked_add(1).context("Out of Skia tile IDs")?;
        let existing = self.pages.iter_mut().find_map(|(&id, page)| {
            if dedicated
                || id.kind != kind
                || page.dedicated
                || page.is_image != is_image
                || page.live.len() >= 16384
            {
                return None;
            }
            let allocation = page.allocator.allocate(requested)?;
            Some((id, allocation))
        });
        let (texture_id, allocation) = if let Some(found) = existing {
            found
        } else {
            let id = AtlasTextureId {
                index: tile_id.0,
                kind,
            };
            let mut page = Page::new(
                if dedicated {
                    requested
                } else {
                    size2(1024, 1024)
                },
                kind,
                is_image,
                dedicated,
            );
            let allocation = page
                .allocator
                .allocate(requested)
                .context("Allocating Skia atlas rectangle")?;
            self.pages.insert(id, page);
            (id, allocation)
        };
        let pos = allocation.rectangle.min;
        let origin = point(DevicePixels(pos.x), DevicePixels(pos.y));
        let tile = AtlasTile {
            texture_id,
            tile_id,
            padding: 0,
            bounds: Bounds { origin, size },
        };
        let page = self
            .pages
            .get_mut(&texture_id)
            .context("Missing new Skia texture")?;
        page.live.insert(tile_id.0, allocation.id);
        page.write(tile, bytes);
        Ok(tile)
    }
    fn remove(&mut self, tile: AtlasTile) {
        let Some(page) = self.pages.get_mut(&tile.texture_id) else {
            return;
        };
        if let Some(id) = page.live.remove(&tile.tile_id.0) {
            page.allocator.deallocate(id);
        }
        if page.live.is_empty() {
            self.pages.remove(&tile.texture_id);
        }
    }
    fn texture_bytes(&self, id: AtlasTextureId) -> usize {
        self.pages.get(&id).map_or(0, |page| page.pixels.len())
    }
}
