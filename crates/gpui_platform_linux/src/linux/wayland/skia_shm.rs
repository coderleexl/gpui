//! Native ARGB buffers keep alpha in the raster fallback. Reuse the existing
//! Wayland connection and event queue instead of doing a registry round trip.
use super::{Globals, WaylandClientStatePtr};
use anyhow::{Context as _, Result};
use gpui::{DevicePixels, Size};
use gpui_renderer_skia::{RasterFactory, RasterPresenter};
use memmap2::MmapMut;
use std::{
    os::fd::AsFd as _,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use wayland_client::{
    Connection, Dispatch, Proxy as _, QueueHandle,
    protocol::{wl_buffer, wl_shm, wl_surface::WlSurface},
};

struct Buffer {
    handle: wl_buffer::WlBuffer,
    busy: Arc<AtomicBool>,
    pixels: MmapMut,
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.handle.destroy();
    }
}

impl Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        busy: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_buffer::Event::Release) {
            busy.store(false, Ordering::Release);
        }
    }
}

struct Shm {
    surface: WlSurface,
    shm: wl_shm::WlShm,
    qh: QueueHandle<WaylandClientStatePtr>,
    buffers: Vec<Buffer>,
    size: Size<DevicePixels>,
}

pub(super) fn factory(globals: &Globals, surface: &WlSurface) -> RasterFactory {
    let surface = surface.clone();
    let shm = globals.shm.clone();
    let qh = globals.qh.clone();
    Box::new(move || {
        Box::new(Shm {
            surface: surface.clone(),
            shm: shm.clone(),
            qh: qh.clone(),
            buffers: Vec::new(),
            size: Size::default(),
        })
    })
}

impl Shm {
    fn allocate(&self) -> Result<Buffer> {
        let (w, h) = (self.size.width.0, self.size.height.0);
        let stride = w.checked_mul(4).context("Invalid Wayland stride")?;
        let len = stride
            .checked_mul(h)
            .filter(|n| *n > 0)
            .context("Invalid Wayland allocation")?;
        let fd = tempfile::tempfile()?;
        fd.set_len(len as u64)?;
        // SAFETY: Private, unlinked, fixed-length file. The compositor is a reader
        // only. No writes until wl_buffer.release has returned ownership to us.
        let pixels = unsafe { MmapMut::map_mut(&fd)? };
        let busy = Arc::new(AtomicBool::new(false));
        let pool = self.shm.create_pool(fd.as_fd(), len, &self.qh, ());
        let handle = pool.create_buffer(
            0,
            w,
            h,
            stride,
            wl_shm::Format::Argb8888,
            &self.qh,
            busy.clone(),
        );
        pool.destroy();
        Ok(Buffer {
            handle,
            pixels,
            busy,
        })
    }
}

impl RasterPresenter for Shm {
    fn present(
        &mut self,
        size: Size<DevicePixels>,
        paint: &mut dyn FnMut(&mut [u8]) -> Result<()>,
    ) -> Result<bool> {
        if size != self.size {
            self.buffers.clear();
            self.size = size;
        }
        let available = self
            .buffers
            .iter()
            .position(|b| !b.busy.load(Ordering::Acquire));
        let index = if let Some(index) = available {
            index
        } else {
            if self.buffers.len() >= 3 {
                return Ok(false);
            }
            self.buffers.push(self.allocate()?);
            self.buffers.len() - 1
        };
        let buffer = &mut self.buffers[index];
        paint(&mut buffer.pixels)?;
        buffer.busy.store(true, Ordering::Release);
        self.surface.attach(Some(&buffer.handle), 0, 0);
        if self.surface.version() >= 4 {
            self.surface
                .damage_buffer(0, 0, size.width.0, size.height.0);
        } else {
            self.surface.damage(0, 0, i32::MAX, i32::MAX);
        }
        self.surface.commit();
        Ok(true)
    }
}
