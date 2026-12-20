//! Exercise the command list's real transfer and indirect compute paths, with no title.
use super::*;
use crate::d3d12x::{barriers, objects};
use crate::vk::ffi::{
    VK_ACCESS_2_HOST_READ_BIT, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
    VK_BUFFER_USAGE_TRANSFER_DST_BIT, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, VK_PIPELINE_STAGE_2_HOST_BIT,
};
use std::ptr::null;

const A: u32 = 0x1a2b3c4d;
const B: u32 = 0x0badcafe;

fn range(address: u64, size: u64) -> VkDeviceAddressRange {
    VkDeviceAddressRange { address, size }
}

fn copy(vk: &VkBackend, cmd: VkCommandBuffer, src: u64, dst: u64, size: u64) {
    let region = VkDeviceMemoryCopy {
        s_type: VK_STRUCTURE_TYPE_DEVICE_MEMORY_COPY_KHR,
        p_next: null(),
        src: range(src, size),
        src_flags: 0,
        dst: range(dst, size),
        dst_flags: 0,
    };
    let info = VkCopyDeviceMemoryInfo {
        s_type: VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_INFO_KHR,
        p_next: null(),
        region_count: 1,
        regions: &region,
    };
    unsafe { (vk.fns.cmd_copy_memory)(cmd, &info) };
}

fn transfer_barrier(cmd: VkCommandBuffer, stage: u64, access: u64) {
    barriers::emit(cmd, VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT, stage, access);
}

pub(crate) fn run() -> Result<(), String> {
    let vk = initialized().ok_or("backend is not initialized")?;
    let ctx = vk.ctx;
    let arena = ctx.title_provider().map_err(|e| e.to_string())?.arena();
    let edges = arena.map_or(0, |a| a.segments().handles().len() - 1);
    // First 32 bytes: staging test. Next 32: indirect dispatch arguments.
    // Per boundary: one transfer result and one independent shader result.
    let size = 64 + 32 * edges as u64;
    let allocation = ctx.create_buffer(
        size,
        VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT
            | VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
        true,
    ).map_err(|e| format!("test buffer: {e:?}"))?;
    let check = || -> Result<(), String> {
        let base = allocation.device_address;
        if base == 0 || !base.is_multiple_of(16) || allocation.mapped.is_null() {
            return Err("test buffer has no aligned GPU or host address".into());
        }
        if vk.fns.buffer_commands.is_some()
            && ctx.windows_buffer(base + 16) != Some((allocation.buffer, 16, size - 16))
        {
            return Err("staging GPU address translation failed".into());
        }
        // Host coherent. The same compute queue owns this allocation throughout.
        unsafe { std::ptr::write_bytes(allocation.mapped, 0, size as usize) };
        ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
            let word = B;
            unsafe {
                (vk.fns.cmd_fill_memory)(cmd, &range(base, 8), 0, A);
                (vk.fns.cmd_update_memory)(cmd, &range(base + 8, 4), 0, 4, (&raw const word).cast());
            }
            transfer_barrier(cmd, VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT, VK_ACCESS_2_TRANSFER_READ_BIT);
            copy(vk, cmd, base, base + 16, 12);
            transfer_barrier(cmd, VK_PIPELINE_STAGE_2_HOST_BIT, VK_ACCESS_2_HOST_READ_BIT);
            Ok(())
        }).map_err(|e| format!("transfer submission: {e:?}"))?;
        let got = unsafe { allocation.mapped.cast::<[u32; 8]>().read_unaligned() };
        if got != [A, A, B, 0, A, A, B, 0] {
            return Err(format!("GPU readback mismatch: {got:08x?}"));
        }
        eprintln!("GPU fill / update / copy / readback OK");
        if let Some(arena) = arena {
            arena.with_segment_probe(|boundaries| {
                check_boundaries(vk, &allocation, arena.segments(), boundaries)
            })?;
        }
        Ok(())
    };
    let result = check();
    ctx.destroy_buffer_alloc(allocation);
    result
}

fn pattern(i: usize) -> [u32; 4] {
    let tag = i as u32 + 1;
    [A ^ tag, B ^ tag, !B ^ tag, A ^ tag]
}

fn check_boundaries(
    vk: &VkBackend,
    allocation: &crate::vk::VkBufferAlloc,
    parts: &crate::vk::segments::Segments,
    boundaries: &[u64],
) -> Result<(), String> {
    const SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/segment_check.raw.spv"));
    let code: Vec<_> = SPV.as_chunks::<4>().0.iter().copied().map(u32::from_le_bytes).collect();
    let shader = objects::internal_compute(vk, &code)?;
    let staging = allocation.device_address;
    let groups = [boundaries.len() as u32, 1, 1];
    unsafe { allocation.mapped.add(32).cast::<[u32; 3]>().write_unaligned(groups) };
    eprintln!("Testing {} sparse boundaries, width={:#x}, shader={:?}",
        boundaries.len(), parts.width(), vk.ctx.host().shader_target().map(|t| t.addresses));
    let address = |offset| parts.gpu_address(offset).expect("probe stays inside the arena");
    // The compatibility commands must split a crossing range themselves.
    // A native address command must stay within one buffer.
    let pieces = if vk.fns.buffer_commands.is_some() { 1 } else { 2 };
    vk.ctx.submit_one_shot(vk.ctx.compute_queue(), |cmd| {
        for (i, &at) in boundaries.iter().enumerate() {
            for part in 0..pieces {
                let n = 16 / pieces;
                let dst = range(address(at - 8 + part * n), n);
                unsafe { (vk.fns.cmd_fill_memory)(cmd, &dst, 0, pattern(i)[0]) };
            }
        }
        transfer_barrier(cmd, VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT);
        for (i, &at) in boundaries.iter().enumerate() {
            let data = pattern(i);
            for part in 0..pieces {
                let n = 8 / pieces;
                let dst = range(address(at - 4 + part * n), n);
                let words = &data[1 + part as usize..];
                unsafe { (vk.fns.cmd_update_memory)(cmd, &dst, 0, n, words.as_ptr().cast()) };
            }
        }
        transfer_barrier(cmd, VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            VK_ACCESS_2_TRANSFER_READ_BIT | VK_ACCESS_2_SHADER_STORAGE_READ_BIT);
        for (i, &at) in boundaries.iter().enumerate() {
            for part in 0..pieces {
                let n = 16 / pieces;
                copy(vk, cmd, address(at - 8 + part * n), staging + 64 + i as u64 * 32 + part * n, n);
            }
        }
        shader.bind(vk, cmd);
        vk.descriptors.bind(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, vk.pipeline_layout);
        let push = [parts.width(), staging + 80];
        let info = VkDispatchIndirect2Info {
            s_type: VK_STRUCTURE_TYPE_DISPATCH_INDIRECT_2_INFO_KHR,
            p_next: null(),
            range: range(staging + 32, 12),
            flags: 0,
        };
        unsafe {
            (vk.fns.cmd_push_constants)(cmd, vk.pipeline_layout, VK_SHADER_STAGE_ALL, 0,
                size_of_val(&push) as u32, push.as_ptr().cast());
            (vk.fns.cmd_dispatch_indirect2)(cmd, &info);
        }
        barriers::emit(cmd, VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            VK_ACCESS_2_TRANSFER_WRITE_BIT | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            VK_PIPELINE_STAGE_2_HOST_BIT, VK_ACCESS_2_HOST_READ_BIT);
        Ok(())
    }).map_err(|e| format!("sparse boundary submission: {e:?}"))?;
    for (i, &at) in boundaries.iter().enumerate() {
        // submit_one_shot has waited on the fence for both writes.
        let [copied, shaded] = unsafe {
            allocation.mapped.add(64 + i * 32).cast::<[[u32; 4]; 2]>().read_unaligned()
        };
        let want = pattern(i);
        if copied != want || shaded != want {
            return Err(format!("boundary {at:#x}: expected {want:08x?}, copy {copied:08x?}, shader {shaded:08x?}"));
        }
    }
    eprintln!("GPU sparse bind / cross-buffer transfer / indirect shader readback OK ({} boundaries)", boundaries.len());
    Ok(())
}
