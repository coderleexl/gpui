//! Ganesh renders directly into the acquired WSI image. Queue dependencies
//! order acquisition, Skia submission and presentation without a CPU readback.
use anyhow::{Context as _, Result, ensure};
use ash::{
    Entry, khr,
    vk::{self, Handle as _},
};
use gpui::{DevicePixels, GpuSpecs, Size};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use skia_safe::{
    ColorType, Surface,
    gpu::{self, vk as sk},
};

const API: u32 = vk::API_VERSION_1_1;

struct Instance {
    entry: Entry,
    handle: ash::Instance,
    wsi: khr::surface::Instance,
    surface: vk::SurfaceKHR,
}

impl Instance {
    fn new<W: HasDisplayHandle + HasWindowHandle>(window: &W) -> Result<Self> {
        let display = window.display_handle()?.as_raw();
        let window = window.window_handle()?.as_raw();
        // SAFETY: Keep the system loader in Instance until after every Vulkan object.
        let entry = unsafe { Entry::load()? };
        let extensions = ash_window::enumerate_required_extensions(display)?;
        let app = vk::ApplicationInfo::default()
            .api_version(API)
            .application_name(c"GPUI Skia");
        let info = vk::InstanceCreateInfo::default()
            .application_info(&app)
            .enabled_extension_names(extensions);
        // SAFETY: The extension array and application info live through the creation call.
        let handle = unsafe { entry.create_instance(&info, None)? };
        let wsi = khr::surface::Instance::new(&entry, &handle);
        let mut instance = Self {
            entry,
            handle,
            wsi,
            surface: vk::SurfaceKHR::null(),
        };
        // SAFETY: Both handles describe one live window. Target retains its owner.
        instance.surface = unsafe {
            ash_window::create_surface(&instance.entry, &instance.handle, display, window, None)?
        };
        Ok(instance)
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: The device and all swapchains are destroyed first.
        unsafe {
            if self.surface != vk::SurfaceKHR::null() {
                self.wsi.destroy_surface(self.surface, None);
            }
            self.handle.destroy_instance(None);
        }
    }
}

struct Device {
    instance: Instance,
    physical: vk::PhysicalDevice,
    handle: ash::Device,
    swap: khr::swapchain::Device,
    family: u32,
    queue: vk::Queue,
    specs: GpuSpecs,
}

impl Device {
    fn new(instance: Instance, preferred: Option<(u32, u32)>) -> Result<Self> {
        let mut candidates = Vec::new();
        // SAFETY: Query handles from this instance only, for its own presentation surface.
        unsafe {
            for physical in instance.handle.enumerate_physical_devices()? {
                let props = instance.handle.get_physical_device_properties(physical);
                if props.api_version < API {
                    continue;
                }
                let families = instance
                    .handle
                    .get_physical_device_queue_family_properties(physical);
                for (index, queue) in families.iter().enumerate() {
                    let family = index as u32;
                    if queue.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                        && instance.wsi.get_physical_device_surface_support(
                            physical,
                            family,
                            instance.surface,
                        )?
                    {
                        candidates.push((physical, family, props));
                        break;
                    }
                }
            }
        }
        let (physical, family, props) = candidates
            .into_iter()
            .min_by_key(|(_, _, p)| {
                (
                    preferred != Some((p.vendor_id, p.device_id)),
                    p.device_type == vk::PhysicalDeviceType::CPU,
                    p.device_type != vk::PhysicalDeviceType::DISCRETE_GPU,
                )
            })
            .context("No Vulkan 1.1 graphics queue can present to this window")?;
        let specs = GpuSpecs {
            is_software_emulated: props.device_type == vk::PhysicalDeviceType::CPU,
            device_name: props.device_name_as_c_str()?.to_string_lossy().into_owned(),
            driver_name: "Skia Ganesh / Vulkan".into(),
            driver_info: format!(
                "driver {:#x}, PCI {:04x}:{:04x}",
                props.driver_version, props.vendor_id, props.device_id
            ),
        };
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&[1.])];
        let extensions = [khr::swapchain::NAME.as_ptr()];
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&extensions);
        // SAFETY: Request queue zero from the selected graphics family.
        let (handle, queue) = unsafe {
            let handle = instance.handle.create_device(physical, &info, None)?;
            let queue = handle.get_device_queue(family, 0);
            (handle, queue)
        };
        let swap = khr::swapchain::Device::new(&instance.handle, &handle);
        Ok(Self {
            instance,
            physical,
            handle,
            swap,
            family,
            queue,
            specs,
        })
    }

    fn context(&self) -> Result<gpu::DirectContext> {
        let instance = &self.instance;
        let get_proc = |request| {
            // SAFETY: Skia requests Vulkan entry points during context creation using
            // NUL-terminated names and the handles provided to the builder below.
            let address = unsafe {
                match request {
                    sk::GetProcOf::Instance(handle, name) => instance
                        .entry
                        .get_instance_proc_addr(vk::Instance::from_raw(handle as _), name),
                    sk::GetProcOf::Device(handle, name) => instance
                        .handle
                        .get_device_proc_addr(vk::Device::from_raw(handle as _), name),
                }
            };
            address.map_or(std::ptr::null(), |f| f as *const _)
        };
        let builder = sk::BackendContext::new_builder(
            instance.handle.handle().as_raw() as _,
            self.physical.as_raw() as _,
            self.handle.handle().as_raw() as _,
            (self.queue.as_raw() as _, self.family as usize),
            &get_proc,
            Some(API.into()),
        )
        .with_extensions(&["VK_KHR_surface"], &["VK_KHR_swapchain"]);
        // SAFETY: Device outlives Ganesh and all its surfaces. Skia resolves the functions now.
        let backend = unsafe { builder.build() };
        gpu::direct_contexts::make_vulkan(&backend, None).context("Creating Skia Vulkan device")
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: Skia and swapchain are already released, Instance is still alive.
        unsafe {
            self.handle.destroy_device(None);
        }
    }
}

struct Acquired {
    available: vk::Semaphore,
    submitted: vk::Fence,
}

struct Swapchain {
    device: ash::Device,
    swap: khr::swapchain::Device,
    handle: vk::SwapchainKHR,
    targets: Vec<Surface>,
    // One semaphore per image, reused only after reacquiring that image.
    finished: Vec<vk::Semaphore>,
    slots: Vec<Acquired>,
    frame: usize,
    size: Size<DevicePixels>,
    transparent: bool,
}

impl Swapchain {
    fn new(
        device: &Device,
        context: &mut gpu::DirectContext,
        size: Size<DevicePixels>,
        transparent: bool,
    ) -> Result<Self> {
        let instance = &device.instance;
        let surface = instance.surface;
        let physical = device.physical;
        // SAFETY: This physical device and surface belong to the same instance.
        let (caps, formats, modes) = unsafe {
            (
                instance
                    .wsi
                    .get_physical_device_surface_capabilities(physical, surface)?,
                instance
                    .wsi
                    .get_physical_device_surface_formats(physical, surface)?,
                instance
                    .wsi
                    .get_physical_device_surface_present_modes(physical, surface)?,
            )
        };
        let format = formats
            .into_iter()
            .find(|f| {
                matches!(
                    f.format,
                    vk::Format::B8G8R8A8_UNORM | vk::Format::R8G8B8A8_UNORM
                ) && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
            })
            .context("No 8-bit UNORM swapchain format")?;
        let extent = if caps.current_extent.width == u32::MAX {
            vk::Extent2D {
                width: (size.width.0.max(1) as u32)
                    .clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                height: (size.height.0.max(1) as u32)
                    .clamp(caps.min_image_extent.height, caps.max_image_extent.height),
            }
        } else {
            caps.current_extent
        };
        ensure!(
            extent.width > 0 && extent.height > 0,
            "Empty Vulkan surface"
        );
        let mut count = caps.min_image_count.max(3);
        if caps.max_image_count != 0 {
            count = count.min(caps.max_image_count);
        }
        let mode = if modes.contains(&vk::PresentModeKHR::MAILBOX) {
            vk::PresentModeKHR::MAILBOX
        } else {
            vk::PresentModeKHR::FIFO
        };
        use vk::CompositeAlphaFlagsKHR as Alpha;
        let mut alpha = [Alpha::PRE_MULTIPLIED, Alpha::INHERIT, Alpha::OPAQUE];
        if !transparent {
            alpha.reverse();
        }
        let alpha = alpha
            .into_iter()
            .find(|a| caps.supported_composite_alpha.contains(*a))
            .context("No premultiplied or opaque presentation mode")?;
        let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST;
        ensure!(
            caps.supported_usage_flags.contains(usage),
            "Vulkan surface lacks transfer support"
        );
        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(surface)
            .min_image_count(count)
            .image_extent(extent)
            .image_format(format.format)
            .image_color_space(format.color_space)
            .image_array_layers(1)
            .image_usage(usage)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(caps.current_transform)
            .composite_alpha(alpha)
            .present_mode(mode)
            .clipped(true);
        // SAFETY: Creation uses supported formats and extents and a single graphics/present family.
        let handle = unsafe { device.swap.create_swapchain(&info, None)? };
        let mut chain = Self {
            device: device.handle.clone(),
            swap: device.swap.clone(),
            handle,
            targets: Vec::new(),
            finished: Vec::new(),
            slots: Vec::new(),
            frame: 0,
            size,
            transparent,
        };
        let (format, color) = if format.format == vk::Format::B8G8R8A8_UNORM {
            (sk::Format::B8G8R8A8_UNORM, ColorType::BGRA8888)
        } else {
            (sk::Format::R8G8B8A8_UNORM, ColorType::RGBA8888)
        };
        // SAFETY: Swapchain images live until the chain is dropped. Only wrap them here.
        // All actual rendering waits for acquisition on the graphics queue.
        for image in unsafe { device.swap.get_swapchain_images(handle)? } {
            // SAFETY: WSI owns the allocation, the Skia surface is released before the swapchain.
            let mut image_info = unsafe {
                sk::ImageInfo::new(
                    image.as_raw() as _,
                    sk::Alloc::default(),
                    sk::ImageTiling::OPTIMAL,
                    sk::ImageLayout::UNDEFINED,
                    format,
                    1,
                    device.family,
                    None,
                    None,
                    None,
                )
            };
            image_info.image_usage_flags = usage.as_raw();
            let target = gpu::backend_render_targets::make_vk(
                (extent.width as i32, extent.height as i32),
                &image_info,
            );
            let surface = gpu::surfaces::wrap_backend_render_target(
                context,
                &target,
                gpu::SurfaceOrigin::TopLeft,
                color,
                None,
                None,
            )
            .context("Wrapping Vulkan swapchain image")?;
            chain.targets.push(surface);
            chain.finished.push(chain.semaphore()?);
            let slot = Acquired {
                available: chain.semaphore()?,
                submitted: vk::Fence::null(),
            };
            chain.slots.push(slot);
            let fence_info = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
            // SAFETY: This fence belongs to this slot, initially available for reuse.
            chain
                .slots
                .last_mut()
                .context("Missing frame slot")?
                .submitted = unsafe { device.handle.create_fence(&fence_info, None)? };
        }
        ensure!(!chain.targets.is_empty(), "Vulkan swapchain has no images");
        Ok(chain)
    }

    fn semaphore(&self) -> Result<vk::Semaphore> {
        // SAFETY: Binary semaphore is owned by this chain until the queue is idle.
        Ok(unsafe {
            self.device
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?
        })
    }
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        // SAFETY: Wait only on resize/teardown. Views, synchronization objects and
        // swapchain all belong to this device. Partial construction is also valid.
        unsafe {
            let _ = self.device.device_wait_idle();
            self.targets.clear();
            for s in &self.slots {
                self.device.destroy_fence(s.submitted, None);
                self.device.destroy_semaphore(s.available, None);
            }
            for &s in &self.finished {
                self.device.destroy_semaphore(s, None);
            }
            self.swap.destroy_swapchain(self.handle, None);
        }
    }
}

pub(super) struct Vulkan {
    // Drop order is significant. Release Skia surfaces before the context, then device.
    chain: Option<Swapchain>,
    context: gpu::DirectContext,
    device: Device,
}

impl Vulkan {
    pub fn new<W: HasDisplayHandle + HasWindowHandle>(
        window: &W,
        size: Size<DevicePixels>,
        transparent: bool,
        preferred: Option<(u32, u32)>,
    ) -> Result<Self> {
        let device = Device::new(Instance::new(window)?, preferred)?;
        let mut context = device.context()?;
        let chain = Some(Swapchain::new(&device, &mut context, size, transparent)?);
        Ok(Self {
            chain,
            context,
            device,
        })
    }
    pub fn max_size(&self) -> u32 {
        self.context.max_texture_size() as u32
    }
    pub fn specs(&self) -> GpuSpecs {
        self.device.specs.clone()
    }

    fn drop_chain(&mut self) {
        // Flush and synchronize Ganesh before dropping the swapchain, then release
        // cached GPU textures so Intel/Vulkan drivers never alias stale memory on resize.
        let _ = self.context.flush_submit_and_sync_cpu();
        self.chain.take();
        self.context.free_gpu_resources();
    }

    pub fn draw(
        &mut self,
        size: Size<DevicePixels>,
        transparent: bool,
        paint: impl FnOnce(&mut Surface) -> Result<()>,
    ) -> Result<bool> {
        if self
            .chain
            .as_ref()
            .is_none_or(|s| s.size != size || s.transparent != transparent)
        {
            self.drop_chain();
            self.chain = Some(Swapchain::new(
                &self.device,
                &mut self.context,
                size,
                transparent,
            )?);
        }
        let chain = self.chain.as_mut().context("Missing swapchain")?;
        let slot = &chain.slots[chain.frame];
        let queue = self.device.queue;
        // SAFETY: The fence covers the previous use of this slot's acquire semaphore.
        // Never wait for a hidden/minimized window on the UI thread.
        let acquired = unsafe {
            if !chain.device.get_fence_status(slot.submitted)? {
                return Ok(false);
            }
            chain
                .swap
                .acquire_next_image(chain.handle, 0, slot.available, vk::Fence::null())
        };
        let (index, suboptimal) = match acquired {
            Ok(value) => value,
            Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) => return Ok(false),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.drop_chain();
                return Ok(false);
            }
            Err(e) => return Err(e.into()),
        };
        let available = [slot.available];
        let wait = vk::SubmitInfo::default()
            .wait_semaphores(&available)
            .wait_dst_stage_mask(&[vk::PipelineStageFlags::ALL_COMMANDS]);
        // SAFETY: The same queue is used for Skia and presentation. This wait
        // precedes all writes, including the initial layout transition.
        unsafe {
            chain
                .device
                .queue_submit(queue, &[wait], vk::Fence::null())?;
        }
        let target = &mut chain.targets[index as usize];
        paint(target)?;
        let present = sk::mutable_texture_states::new_vulkan(
            sk::ImageLayout::PRESENT_SRC_KHR,
            self.device.family,
        );
        self.context
            .flush_surface_with_texture_state(target, &gpu::FlushInfo::default(), Some(&present))
            .map_err(|e| anyhow::anyhow!("Vulkan flush: {e:?}"))?;
        ensure!(
            self.context.submit(gpu::SyncCpu::No),
            "Ganesh queue submission failed"
        );

        let finished = [chain.finished[index as usize]];
        let signal = vk::SubmitInfo::default().signal_semaphores(&finished);
        let swaps = [chain.handle];
        let indices = [index];
        let info = vk::PresentInfoKHR::default()
            .wait_semaphores(&finished)
            .swapchains(&swaps)
            .image_indices(&indices);
        // SAFETY: Signal after Skia's submit on the same queue. The fence guards
        // slot reuse. WSI's wait on 'finished' guards use of the acquired image.
        let result = unsafe {
            chain.device.reset_fences(&[slot.submitted])?;
            chain
                .device
                .queue_submit(queue, &[signal], slot.submitted)?;
            chain.swap.queue_present(queue, &info)
        };
        chain.frame = (chain.frame + 1) % chain.slots.len();
        match result {
            Ok(changed) => {
                if suboptimal || changed {
                    self.drop_chain();
                }
                Ok(true)
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.drop_chain();
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }
}
