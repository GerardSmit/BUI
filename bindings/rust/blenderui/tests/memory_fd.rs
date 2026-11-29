//! Images in GPU memory another renderer exported (`Image::from_memory_fd`):
//! a Vulkan image cleared to a colour, its memory exported as an opaque fd,
//! imported by a headless GPU window (`GL_EXT_memory_object_fd`) and read
//! back; and the same image on the software raster, which can't show it.
//!
//! The import needs Vulkan and OpenGL on one GPU. Headless OpenGL comes from
//! EGL (`BUI_GPU_EGL=default` picks the default display's driver, else the
//! surfaceless platform's): every Vulkan device is tried, and the test says
//! what it skipped.
#![cfg(unix)]

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;

use ash::vk;
use blenderui::prelude::*;
use blenderui::{Image, MemoryState};

const W: u32 = 256;
const H: u32 = 128;

/// Times a view rendered; read inside `Application::run`, which one test holds at a time.
static RENDERS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

struct Shows(Arc<Image>);
impl Render for Shows {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        div().child(img().id("frame").image(self.0.clone()).w(px(W as f32)).h(px(H as f32)))
    }
}

/// Opens a headless window on `image` (on the GPU or not), draws it, and
/// hands the window to `then`.
fn show(image: &Arc<Image>, gpu: bool, then: impl FnOnce(&mut App, WindowHandle<Shows>)) {
    let image = image.clone();
    Application::headless().run(|cx| {
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.0), px(0.0)), size: size(px(400.0), px(300.0)) })),
            gpu: Some(gpu),
            ..Default::default()
        };
        let win = cx.open_window(opts, move |_, cx| cx.new(|_| Shows(image))).unwrap();
        cx.draw(win.id);
        then(cx, win);
    });
}

/// 0x00RRGGBB at the middle and in the last pixel of the shown image.
fn shown(cx: &mut App, win: &WindowHandle<Shows>) -> [u32; 2] {
    let b = cx.element_bounds(win.id, "frame").unwrap();
    let scale = win.update(cx, |_, w, _| w.scale_factor()).unwrap();
    let (pw, _, px) = cx.draw(win.id);
    let at = |x: f32, y: f32| px[((b.origin.y + y) * scale) as usize * pw + ((b.origin.x + x) * scale) as usize] & 0xffffff;
    [at(W as f32 / 2.0, H as f32 / 2.0), at(W as f32 - 1.0, H as f32 - 1.0)]
}

#[test]
fn the_software_raster_cannot_show_gpu_memory() {
    let fd = OwnedFd::from(std::fs::File::open("/dev/null").unwrap());
    assert!(Image::from_memory_fd(fd.try_clone().unwrap(), u64::from(W * H * 4) - 1, true, W, H, [7; 16]).is_none(),
            "an allocation smaller than the image is rejected");
    let image = Arc::new(Image::from_memory_fd(fd, u64::from(W * H * 4), true, W, H, [7; 16]).unwrap());
    assert_eq!((image.width, image.height), (W, H));
    assert_eq!(image.memory_state(), MemoryState::Pending, "not drawn yet");
    assert!(!image.write_rgba(&vec![0; (W * H * 4) as usize]), "its pixels are not BUI's to write");
    show(&image, false, |cx, win| {
        assert!(!win.update(cx, |_, w, _| w.is_gpu()).unwrap());
        assert_eq!(image.memory_state(), MemoryState::Unsupported);
        let (_, _, with) = cx.draw(win.id);
        assert!(with.iter().all(|&p| p == with[0]), "nothing is drawn for it");
    });
    let still = Image::from_rgba(1, 1, &[0; 4]).unwrap();
    assert_eq!(still.memory_state(), MemoryState::Unsupported, "an image of pixels is not GPU memory");
}

#[test]
fn a_dmabuf_image_shows_only_on_a_compositor() {
    let fd = || OwnedFd::from(std::fs::File::open("/dev/null").unwrap());
    let ab24 = u32::from_le_bytes(*b"AB24");
    let plane = blenderui::DmaBufPlane { offset: 0, stride: u64::from(W * 4) };
    assert!(Image::from_dmabufs(vec![fd()], vec![], ab24, 0, W, H).is_none(), "a plane is needed");
    assert!(Image::from_dmabufs(vec![fd()], vec![plane; 5], ab24, 0, W, H).is_none(), "four at most");
    assert!(Image::from_dmabufs(vec![fd()], vec![blenderui::DmaBufPlane { offset: 0, stride: u64::from(W * 4) - 1 }],
                                ab24, 0, W, H).is_none(), "rows hold the width");
    assert!(Image::from_dmabufs(vec![fd()], vec![plane], 0, 0, W, H).is_none(), "a fourcc is needed");
    assert!(Image::from_dmabufs(Vec::new(), vec![plane], ab24, 0, W, H).is_none(), "no memory, no image");
    let image = Arc::new(Image::from_dmabufs(vec![fd(), fd()], vec![plane], ab24, 0, W, H).unwrap());
    assert_eq!(image.memory_state(), MemoryState::Pending);
    show(&image, false, |_, _| assert_eq!(image.memory_state(), MemoryState::Unsupported, "a CPU window can't"));
    assert!(image.show_memory(1));
    assert_eq!(image.take_released(), vec![0], "nothing reads the memory shown before");
    assert!(image.take_released().is_empty(), "reported once");
    assert!(blenderui::dmabuf_feedback().is_none(), "no compositor here");
}

/// One Vulkan image as a game would export a frame: R8G8B8A8_UNORM, optimal
/// tiling, one mip, a dedicated exportable allocation, left in the GENERAL
/// layout with its writes complete.
struct Exported {
    instance: ash::Instance,
    device: ash::Device,
    queue: vk::Queue,
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    memory: vk::DeviceMemory,
    allocation_size: u64,
    device_uuid: [u8; 16],
    name: String,
}

impl Exported {
    /// `None` (with the reason on stderr) when `pd` can't export such an image.
    fn new(entry: &ash::Entry, pd_index: usize) -> Option<Self> {
        // SAFETY: plain Vulkan calls on objects this function creates; every
        // slice outlives the call that reads it.
        unsafe {
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
            let instance = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None).ok()?;
            let pd = *instance.enumerate_physical_devices().ok()?.get(pd_index)?;
            let mut id = vk::PhysicalDeviceIDProperties::default();
            let name = {
                let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
                instance.get_physical_device_properties2(pd, &mut props);
                props.properties.device_name_as_c_str().map_or_else(|_| "?".into(), |n| n.to_string_lossy().into_owned())
            };
            let fd_ext = ash::khr::external_memory_fd::NAME;
            let exports = instance.enumerate_device_extension_properties(pd).ok()?
                .iter().any(|e| e.extension_name_as_c_str() == Ok(fd_ext));
            let family = instance.get_physical_device_queue_family_properties(pd)
                .iter().position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS));
            let (true, Some(family)) = (exports, family) else {
                eprintln!("skip {name}: no VK_KHR_external_memory_fd or no graphics queue");
                instance.destroy_instance(None);
                return None;
            };
            let family = family as u32;
            let priorities = [1.0];
            let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&priorities)];
            let extensions = [fd_ext.as_ptr()];
            let device = instance.create_device(pd, &vk::DeviceCreateInfo::default().queue_create_infos(&queues)
                .enabled_extension_names(&extensions), None).ok()?;
            let queue = device.get_device_queue(family, 0);

            let handle = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
            let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(handle);
            let image = device.create_image(&vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D).format(vk::Format::R8G8B8A8_UNORM)
                .extent(vk::Extent3D { width: W, height: H, depth: 1 }).mip_levels(1).array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1).tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC
                       | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::COLOR_ATTACHMENT)
                .sharing_mode(vk::SharingMode::EXCLUSIVE).initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(&mut external), None).ok()?;
            let needs = device.get_image_memory_requirements(image);
            let types = instance.get_physical_device_memory_properties(pd);
            let memory_type = (0..types.memory_type_count).find(|&i| {
                needs.memory_type_bits & (1 << i) != 0
                    && types.memory_types[i as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            })?;
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(handle);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let memory = device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(needs.size)
                .memory_type_index(memory_type).push_next(&mut export).push_next(&mut dedicated), None).ok()?;
            device.bind_image_memory(image, memory, 0).ok()?;

            let pool = device.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(family)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None).ok()?;
            let cmd = device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool)
                .level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1)).ok()?[0];
            Some(Self { instance, device, queue, pool, cmd, image, memory, allocation_size: needs.size,
                        device_uuid: id.device_uuid, name })
        }
    }

    /// Fills the image with straight RGBA and waits until the GPU has written it.
    fn clear(&self, rgba: [u8; 4]) {
        let d = &self.device;
        let all = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
        let to_general = vk::ImageMemoryBarrier::default()
            .old_layout(vk::ImageLayout::UNDEFINED).new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED).dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(self.image).subresource_range(all).dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
        let color = vk::ClearColorValue { float32: rgba.map(|c| f32::from(c) / 255.0) };
        // SAFETY: this device's own command buffer, image and queue.
        unsafe {
            d.begin_command_buffer(self.cmd, &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).unwrap();
            d.cmd_pipeline_barrier(self.cmd, vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::TRANSFER,
                                   vk::DependencyFlags::empty(), &[], &[], &[to_general]);
            d.cmd_clear_color_image(self.cmd, self.image, vk::ImageLayout::GENERAL, &color, &[all]);
            d.end_command_buffer(self.cmd).unwrap();
            let cmds = [self.cmd];
            d.queue_submit(self.queue, &[vk::SubmitInfo::default().command_buffers(&cmds)], vk::Fence::null()).unwrap();
            d.queue_wait_idle(self.queue).unwrap();
        }
    }

    /// The memory as an opaque fd: each call is a new reference to it.
    fn export(&self) -> OwnedFd {
        let api = ash::khr::external_memory_fd::Device::new(&self.instance, &self.device);
        let info = vk::MemoryGetFdInfoKHR::default().memory(self.memory)
            .handle_type(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        // SAFETY: the memory was allocated exportable as an opaque fd, and the
        // fd returned is ours.
        unsafe { OwnedFd::from_raw_fd(api.get_memory_fd(&info).unwrap()) }
    }
}

impl Drop for Exported {
    fn drop(&mut self) {
        // SAFETY: nothing of this device is in use: `clear` waits for the queue.
        unsafe {
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

#[test]
fn a_gpu_window_draws_vulkan_memory_in_place() {
    // SAFETY: loads the system's Vulkan loader, nothing else.
    let Ok(entry) = (unsafe { ash::Entry::load() }) else {
        eprintln!("skip: no Vulkan loader");
        return;
    };
    let mut drawn = Vec::new();
    for pd in 0..8 {
        let Some(vulkan) = Exported::new(&entry, pd) else { continue };
        // straight RGBA: alpha 0 must still draw opaque, and red must not swap with blue
        vulkan.clear([0x33, 0x99, 0xff, 0x00]);
        let image = Arc::new(Image::from_memory_fd(vulkan.export(), vulkan.allocation_size, true, W, H,
                                                   vulkan.device_uuid).unwrap());
        show(&image, true, |cx, win| {
            if !win.update(cx, |_, w, _| w.is_gpu()).unwrap() {
                eprintln!("skip {}: no headless OpenGL here (the window draws on the CPU)", vulkan.name);
                assert_eq!(image.memory_state(), MemoryState::Unsupported);
                return;
            }
            if image.memory_state() == MemoryState::Unsupported {
                eprintln!("skip {}: this OpenGL has no GL_EXT_memory_object_fd, or is another GPU", vulkan.name);
                return;
            }
            assert_eq!(image.memory_state(), MemoryState::Ready);
            assert_eq!(shown(cx, &win), [0x3399ff; 2], "{}: the window shows Vulkan's pixels", vulkan.name);
            let made = blenderui::image_stats().textures;

            // the next frame: Vulkan writes, BUI repaints the image's box
            for (rgba, want) in [([0xff, 0x80, 0x00, 0xff], 0xff8000), ([0x00, 0xcc, 0x44, 0xff], 0x00cc44)] {
                vulkan.clear(rgba);
                image.memory_changed();
                win.update(cx, |_, w, _| w.repaint());
                let damage = cx.draw_damage(win.id);
                let b = cx.element_bounds(win.id, "frame").unwrap();
                let scale = win.update(cx, |_, w, _| w.scale_factor()).unwrap();
                let (x0, y0) = ((b.origin.x * scale).floor() as i32, (b.origin.y * scale).floor() as i32);
                let (x1, y1) = (((b.origin.x + b.size.width) * scale).ceil() as i32,
                                ((b.origin.y + b.size.height) * scale).ceil() as i32);
                assert_eq!(damage, vec![[x0, y0, x1 - x0, y1 - y0]], "exactly the image is redrawn");
                assert_eq!(shown(cx, &win), [want; 2], "{}: the repaint shows the new frame", vulkan.name);
            }
            assert_eq!(blenderui::image_stats().textures, made, "one import, no texture per frame");
            assert_eq!(image.memory_state(), MemoryState::Ready);
            drawn.push(vulkan.name.clone());
        });
        drop(image);
    }
    if drawn.is_empty() {
        eprintln!("skip: no GPU here has both Vulkan export and OpenGL import; nothing was imported");
    } else {
        eprintln!("imported and drawn from: {}", drawn.join(", "));
    }
}

#[test]
fn one_image_cycles_through_vulkan_memories_by_repaint_alone() {
    // SAFETY: loads the system's Vulkan loader, nothing else.
    let Ok(entry) = (unsafe { ash::Entry::load() }) else {
        eprintln!("skip: no Vulkan loader");
        return;
    };
    let mut drawn = Vec::new();
    for pd in 0..8 {
        let (Some(first), Some(second)) = (Exported::new(&entry, pd), Exported::new(&entry, pd)) else { continue };
        first.clear([0xff, 0x00, 0x00, 0xff]);
        second.clear([0x00, 0x00, 0xff, 0xff]);
        assert!(Image::from_memory_fds(Vec::new(), W, H, first.device_uuid).is_none(), "no memory, no image");
        let image = Arc::new(Image::from_memory_fds(
            vec![(first.export(), first.allocation_size, true), (second.export(), second.allocation_size, true)],
            W, H, first.device_uuid).unwrap());
        show(&image, true, |cx, win| {
            if !win.update(cx, |_, w, _| w.is_gpu()).unwrap() || image.memory_state() == MemoryState::Unsupported {
                eprintln!("skip {}: no OpenGL here that imports its memory", first.name);
                return;
            }
            assert_eq!(shown(cx, &win), [0xff0000; 2], "{}: the first memory shows first", first.name);
            let renders = RENDERS.load(std::sync::atomic::Ordering::Relaxed);
            let made = blenderui::image_stats().textures;
            assert_eq!(cx.draw_damage(win.id), Vec::<[i32; 4]>::new());
            let b = cx.element_bounds(win.id, "frame").unwrap();
            let scale = win.update(cx, |_, w, _| w.scale_factor()).unwrap();
            let (x0, y0) = ((b.origin.x * scale).floor() as i32, (b.origin.y * scale).floor() as i32);
            let (x1, y1) = (((b.origin.x + b.size.width) * scale).ceil() as i32,
                            ((b.origin.y + b.size.height) * scale).ceil() as i32);
            for (index, want) in [(1, 0x0000ff), (0, 0xff0000), (1, 0x0000ff)] {
                assert!(image.show_memory(index));
                win.update(cx, |_, w, _| {
                    w.repaint();
                    assert!(!w.needs_render(), "showing another memory is not a render");
                });
                assert_eq!(cx.draw_damage(win.id), vec![[x0, y0, x1 - x0, y1 - y0]], "exactly the image is redrawn");
                assert_eq!(shown(cx, &win), [want; 2], "{}: memory {index} shows", first.name);
            }
            let mut released = image.take_released();
            for _ in 0..8 {
                if !released.is_empty() {
                    break;
                }
                image.memory_changed();
                win.update(cx, |_, w, _| w.repaint());
                cx.draw_damage(win.id);
                released.extend(image.take_released());
            }
            assert_eq!(released, vec![0], "memory 0 comes back once the GPU finished the frames that sampled it");
            assert!(image.take_released().is_empty(), "and only once");
            // a memory written again while it shows
            second.clear([0x00, 0xcc, 0x44, 0xff]);
            image.memory_changed();
            win.update(cx, |_, w, _| w.repaint());
            assert_eq!(cx.draw_damage(win.id), vec![[x0, y0, x1 - x0, y1 - y0]]);
            assert_eq!(shown(cx, &win), [0x00cc44; 2]);

            assert!(!image.show_memory(2), "it has two");
            win.update(cx, |_, w, _| w.repaint());
            assert_eq!(cx.draw_damage(win.id), Vec::<[i32; 4]>::new(), "nothing changed");
            assert_eq!(RENDERS.load(std::sync::atomic::Ordering::Relaxed), renders, "the view never rendered again");
            assert_eq!(blenderui::image_stats().textures, made + 1, "the second memory was imported once");
            assert_eq!(image.memory_state(), MemoryState::Ready);
            drawn.push(first.name.clone());
        });
        drop(image);
    }
    if drawn.is_empty() {
        eprintln!("skip: no GPU here has both Vulkan export and OpenGL import; nothing was imported");
    } else {
        eprintln!("cycled two memories on: {}", drawn.join(", "));
    }
}
