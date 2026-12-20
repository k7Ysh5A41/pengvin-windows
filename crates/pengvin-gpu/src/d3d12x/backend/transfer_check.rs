//! Exercise the same transfer entry points as the command list, with no title.
use super::*;
use crate::vk::ffi::{
    VK_ACCESS_2_HOST_READ_BIT, VK_BUFFER_USAGE_TRANSFER_DST_BIT, VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
    VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
    VK_PIPELINE_STAGE_2_HOST_BIT,
};
use std::ptr::null;

pub(crate) fn run() -> Result<(), String> {
    let vk = initialized().ok_or("backend is not initialized")?;
    let ctx = vk.ctx;
    let allocation = ctx.create_buffer(
        64,
        VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
        true,
    ).map_err(|e| format!("test buffer: {e:?}"))?;
    let check = || -> Result<(), String> {
        let base = allocation.device_address;
        if base == 0 || allocation.mapped.is_null() {
            return Err("test buffer has no GPU or host address".into());
        }
        if vk.fns.buffer_commands.is_some()
            && ctx.windows_buffer(base + 16) != Some((allocation.buffer, 16, 48))
        {
            return Err("staging GPU address translation failed".into());
        }
        const A: u32 = 0x1a2b3c4d;
        const B: u32 = 0x0badcafe;
        let range = |offset: u64, size| VkDeviceAddressRange { address: base + offset, size };
        // The mapped buffer is coherent and the fence is waited before reading.
        unsafe { std::ptr::write_bytes(allocation.mapped, 0, 64) };
        ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            let barrier = |dst_stage_mask, dst_access_mask| {
                let memory = VkMemoryBarrier2 {
                    s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                    p_next: null(),
                    src_stage_mask: VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                    src_access_mask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                    dst_stage_mask,
                    dst_access_mask,
                };
                let dependency = VkDependencyInfo {
                    s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                    p_next: null(),
                    dependency_flags: 0,
                    memory_barrier_count: 1,
                    p_memory_barriers: &memory,
                    buffer_memory_barrier_count: 0,
                    p_buffer_memory_barriers: null(),
                    image_memory_barrier_count: 0,
                    p_image_memory_barriers: null(),
                };
                unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dependency) };
            };
            let word = B;
            unsafe {
                (vk.fns.cmd_fill_memory)(cmd, &range(0, 8), 0, A);
                (vk.fns.cmd_update_memory)(cmd, &range(8, 4), 0, 4, (&raw const word).cast());
            }
            barrier(VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT, VK_ACCESS_2_TRANSFER_READ_BIT);
            let copy = VkDeviceMemoryCopy {
                s_type: VK_STRUCTURE_TYPE_DEVICE_MEMORY_COPY_KHR,
                p_next: null(),
                src: range(0, 12),
                src_flags: 0,
                dst: range(16, 12),
                dst_flags: 0,
            };
            let info = VkCopyDeviceMemoryInfo {
                s_type: VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_INFO_KHR,
                p_next: null(),
                region_count: 1,
                regions: &copy,
            };
            unsafe { (vk.fns.cmd_copy_memory)(cmd, &info) };
            barrier(VK_PIPELINE_STAGE_2_HOST_BIT, VK_ACCESS_2_HOST_READ_BIT);
            Ok(())
        }).map_err(|e| format!("transfer submission: {e:?}"))?;
        let got = unsafe { allocation.mapped.cast::<[u32; 8]>().read_unaligned() };
        if got != [A, A, B, 0, A, A, B, 0] {
            return Err(format!("GPU readback mismatch: {got:08x?}"));
        }
        eprintln!("GPU fill / update / copy / readback OK");
        Ok(())
    };
    let result = check();
    ctx.destroy_buffer_alloc(allocation);
    result
}
