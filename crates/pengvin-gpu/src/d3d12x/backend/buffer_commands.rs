//! Compatibility for Windows drivers without KHR_device_address_commands.
//! Keep the normal shader BDA path. Only Vulkan command arguments change.
//! All pointers below are internal recording calls with the original ABI.
use super::*;

type Index = unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, u32);
type Draw = unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, u32, u32);
type Count = unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, VkBuffer, u64, u32, u32);
type Dispatch = unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64);
enum Marker {
    Sync2(unsafe extern "system" fn(VkCommandBuffer, u64, VkBuffer, u64, u32)),
    Original(unsafe extern "system" fn(VkCommandBuffer, u32, VkBuffer, u64, u32)),
}

pub(super) struct Commands {
    bind: Index,
    draw: [Draw; 2],
    count: [Count; 2],
    dispatch: Dispatch,
    marker: Marker,
}

impl Commands {
    pub(super) fn load(dev: VkDevice, proc: crate::vk::ffi::PFN_vkGetDeviceProcAddr, device_name: &str)
        -> Result<Self, crate::vk::host::Refusal>
    {
        macro_rules! require {
            ($name:literal => $provider:literal) => {
                unsafe { load_opt(dev, proc, $name) }.ok_or_else(|| crate::vk::host::Refusal::NoEntry {
                    device: device_name.to_owned(), entry: $name, provider: $provider,
                })?
            };
        }
        Ok(Self {
            bind: require!(c"vkCmdBindIndexBuffer" => "Vulkan 1.0"),
            draw: [
                require!(c"vkCmdDrawIndirect" => "Vulkan 1.0"),
                require!(c"vkCmdDrawIndexedIndirect" => "Vulkan 1.0"),
            ],
            count: [
                require!(c"vkCmdDrawIndirectCount" => "Vulkan 1.2"),
                require!(c"vkCmdDrawIndexedIndirectCount" => "Vulkan 1.2"),
            ],
            dispatch: require!(c"vkCmdDispatchIndirect" => "Vulkan 1.0"),
            marker: match unsafe { load_opt(dev, proc, c"vkCmdWriteBufferMarker2AMD") } {
                Some(write) => Marker::Sync2(write),
                None => Marker::Original(require!(c"vkCmdWriteBufferMarkerAMD" => "VK_AMD_buffer_marker")),
            },
        })
    }
}

fn record(label: &'static str, f: impl FnOnce(&VkBackend, &Commands) -> Option<()>) {
    if let Some(vk) = initialized()
        && let Some(commands) = &vk.fns.buffer_commands
        && f(vk, commands).is_some()
    {
        return;
    }
    tracing::error!(command = label, "Windows Vulkan buffer command cannot represent the requested range");
    crate::d3d12x::report_failure("Unsupported Windows Vulkan buffer range (see launch log)", false);
}

fn part(vk: &VkBackend, address: u64) -> Option<(VkBuffer, u64, u64)> {
    let hit = vk.ctx.windows_buffer(address);
    if hit.is_none() {
        tracing::error!("Windows Vulkan has no live buffer at GPU address {address:#x}");
    }
    hit
}

fn single(vk: &VkBackend, address: u64, len: u64) -> Option<(VkBuffer, u64)> {
    let (buffer, offset, available) = part(vk, address)?;
    if len > available || len == 0 {
        tracing::error!(address, len, available, "Vulkan operation requires one contiguous buffer");
        return None;
    }
    Some((buffer, offset))
}

pub(super) unsafe extern "system" fn cmd_bind_index_buffer3(cmd: VkCommandBuffer, info: *const VkBindIndexBuffer3Info) {
    record("bind index", |vk, core| {
        let i = unsafe { &*info };
        let (b, off) = single(vk, i.range.address, i.range.size)?;
        if let Some(bind) = vk.ctx.dev.cmd_bind_index_buffer2_khr {
            unsafe { bind(cmd, b, off, i.range.size, i.index_type) };
        } else {
            unsafe { (core.bind)(cmd, b, off, i.index_type) };
        }
        Some(())
    });
}

macro_rules! indirect {
    ($draw:ident, $count:ident, $index:literal) => {
        pub(super) unsafe extern "system" fn $draw(cmd: VkCommandBuffer, info: *const VkDrawIndirect2Info) {
            record(stringify!($draw), |vk, core| {
                let i = unsafe { &*info };
                if i.draw_count == 0 { return Some(()); }
                let (b, off) = single(vk, i.range.address, i.range.size)?;
                let stride = u32::try_from(i.range.stride).ok()?;
                unsafe { (core.draw[$index])(cmd, b, off, i.draw_count, stride) };
                Some(())
            });
        }

        pub(super) unsafe extern "system" fn $count(cmd: VkCommandBuffer, info: *const VkDrawIndirectCount2Info) {
            record(stringify!($count), |vk, core| {
                let i = unsafe { &*info };
                if i.max_draw_count == 0 { return Some(()); }
                let (b, off) = single(vk, i.range.address, i.range.size)?;
                let (n, at) = single(vk, i.count_range.address, 4)?;
                let stride = u32::try_from(i.range.stride).ok()?;
                unsafe { (core.count[$index])(cmd, b, off, n, at, i.max_draw_count, stride) };
                Some(())
            });
        }
    };
}
indirect!(cmd_draw_indirect2, cmd_draw_indirect_count2, 0);
indirect!(cmd_draw_indexed_indirect2, cmd_draw_indexed_indirect_count2, 1);

pub(super) unsafe extern "system" fn cmd_dispatch_indirect2(cmd: VkCommandBuffer, info: *const VkDispatchIndirect2Info) {
    record("dispatch indirect", |vk, core| {
        let (b, off) = single(vk, unsafe { (*info).range.address }, 12)?;
        unsafe { (core.dispatch)(cmd, b, off) };
        Some(())
    });
}

pub(super) unsafe extern "system" fn cmd_copy_memory(cmd: VkCommandBuffer, info: *const VkCopyDeviceMemoryInfo) {
    record("copy buffer", |vk, _| {
        let i = unsafe { &*info };
        for k in 0..i.region_count {
            let r = unsafe { &*i.regions.add(k as usize) };
            if r.src.size != r.dst.size { return None; }
            let mut done = 0;
            while done < r.src.size {
                let (src, src_offset, a) = part(vk, r.src.address.checked_add(done)?)?;
                let (dst, dst_offset, b) = part(vk, r.dst.address.checked_add(done)?)?;
                let size = (r.src.size - done).min(a).min(b);
                let copy = VkBufferCopy { src_offset, dst_offset, size };
                unsafe { (vk.fns.cmd_copy_buffer)(cmd, src, dst, 1, &copy) };
                done += size;
            }
        }
        Some(())
    });
}

fn image_copy(cmd: VkCommandBuffer, i: &VkCopyDeviceMemoryImageInfo, upload: bool) {
    record("buffer/image copy", |vk, _| {
        for k in 0..i.region_count {
            let r = unsafe { &*i.regions.add(k as usize) };
            let (b, buffer_offset) = single(vk, r.range.address, r.range.size)?;
            let copy = VkBufferImageCopy {
                buffer_offset,
                buffer_row_length: r.row_length,
                buffer_image_height: r.image_height,
                image_subresource: r.subresource,
                image_offset: r.offset,
                image_extent: r.extent,
            };
            unsafe {
                if upload {
                    (vk.fns.cmd_copy_buffer_to_image)(cmd, b, i.image, r.layout, 1, &copy);
                } else {
                    (vk.fns.cmd_copy_image_to_buffer)(cmd, i.image, r.layout, b, 1, &copy);
                }
            }
        }
        Some(())
    });
}

pub(super) unsafe extern "system" fn cmd_copy_memory_to_image(cmd: VkCommandBuffer, info: *const VkCopyDeviceMemoryImageInfo) {
    image_copy(cmd, unsafe { &*info }, true)
}

pub(super) unsafe extern "system" fn cmd_copy_image_to_memory(cmd: VkCommandBuffer, info: *const VkCopyDeviceMemoryImageInfo) {
    image_copy(cmd, unsafe { &*info }, false)
}

pub(super) unsafe extern "system" fn cmd_update_memory(cmd: VkCommandBuffer, dst: *const VkDeviceAddressRange, _: u32, bytes: u64, data: *const c_void) {
    record("update buffer", |vk, _| {
        let r = unsafe { &*dst };
        if bytes > r.size || bytes % 4 != 0 { return None; }
        let mut done = 0;
        while done < bytes {
            let (b, off, available) = part(vk, r.address.checked_add(done)?)?;
            let n = (bytes - done).min(available).min(65536);
            if (off | n) % 4 != 0 { return None; }
            unsafe { (vk.ctx.dev.cmd_update_buffer)(cmd, b, off, n, data.cast::<u8>().add(done as usize).cast()) };
            done += n;
        }
        Some(())
    });
}

pub(super) unsafe extern "system" fn cmd_fill_memory(cmd: VkCommandBuffer, dst: *const VkDeviceAddressRange, _: u32, value: u32) {
    record("fill buffer", |vk, _| {
        let r = unsafe { &*dst };
        let mut done = 0;
        while done < r.size {
            let (b, off, available) = part(vk, r.address.checked_add(done)?)?;
            let n = (r.size - done).min(available);
            if (off | n) % 4 != 0 { return None; }
            unsafe { (vk.fns.cmd_fill_buffer)(cmd, b, off, n, value) };
            done += n;
        }
        Some(())
    });
}

pub(super) unsafe extern "system" fn cmd_write_marker(cmd: VkCommandBuffer, info: *const VkMemoryMarkerInfo) {
    record("write marker", |vk, core| {
        let i = unsafe { &*info };
        let (b, off) = single(vk, i.dst.address, 4)?;
        // Our marker sites use TOP_OF_PIPE or ALL_COMMANDS, both of
        // which have identical bit values in the original stage masks.
        match &core.marker {
            Marker::Sync2(write) => unsafe { write(cmd, i.stage, b, off, i.marker) },
            Marker::Original(write) => {
                let stage = u32::try_from(i.stage).ok()?;
                unsafe { write(cmd, stage, b, off, i.marker) };
            }
        }
        Some(())
    });
}

pub(super) unsafe extern "system" fn cmd_copy_query_results(cmd: VkCommandBuffer, pool: VkQueryPool, first: u32, count: u32,
    dst: *const VkStridedDeviceAddressRange, _: u32, flags: u32) {
    record("copy query results", |vk, _| {
        let r = unsafe { &*dst };
        if count == 0 { return Some(()); }
        let (b, off) = single(vk, r.address, r.size)?;
        unsafe { (vk.ctx.dev.cmd_copy_query_pool_results)(cmd, pool, first, count, b, off, r.stride, flags) };
        Some(())
    });
}
