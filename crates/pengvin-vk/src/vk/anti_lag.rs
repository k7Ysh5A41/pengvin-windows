//! AMD Anti-Lag 2 (`VK_AMD_anti_lag`) and NVIDIA Reflex (`VK_NV_low_latency2`), chosen by
//! `display.frame_start = "anti_lag"`. The extensions are enabled whenever the card offers them,
//! so the menu switches low-latency pacing on and off while the title runs.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::context::VkContext;
use super::ffi::{
    VK_ANTI_LAG_MODE_OFF_AMD, VK_ANTI_LAG_MODE_ON_AMD, VK_ANTI_LAG_STAGE_INPUT_AMD,
    VK_ANTI_LAG_STAGE_PRESENT_AMD, VK_LATENCY_MARKER_PRESENT_END_NV,
    VK_LATENCY_MARKER_PRESENT_START_NV, VK_LATENCY_MARKER_SIMULATION_START_NV,
    VK_STRUCTURE_TYPE_ANTI_LAG_DATA_AMD, VK_STRUCTURE_TYPE_ANTI_LAG_PRESENTATION_INFO_AMD,
    VK_STRUCTURE_TYPE_LATENCY_SLEEP_INFO_NV, VK_STRUCTURE_TYPE_LATENCY_SLEEP_MODE_INFO_NV,
    VK_STRUCTURE_TYPE_SET_LATENCY_MARKER_INFO_NV, VK_SUCCESS, VkAntiLagDataAMD,
    VkAntiLagPresentationInfoAMD, VkLatencySleepInfoNV, VkLatencySleepModeInfoNV, VkSemaphore,
    VkSetLatencyMarkerInfoNV,
};
use crate::settings::FrameStart;

/// Whether the card offers Anti-Lag 2 (`VK_AMD_anti_lag`) or NVIDIA Reflex (`VK_NV_low_latency2`).
pub fn offered() -> bool {
    device().is_some() || reflex_device().is_some()
}

fn device() -> Option<&'static VkContext> {
    let ctx = crate::console_side::context()?;
    (ctx.extensions.anti_lag && ctx.dev.anti_lag_update_amd.is_some()).then_some(ctx)
}

fn reflex_device() -> Option<&'static VkContext> {
    let ctx = crate::console_side::context()?;
    (ctx.extensions.low_latency2
        && ctx.dev.set_latency_sleep_mode_nv.is_some()
        && ctx.dev.latency_sleep_nv.is_some()
        && ctx.dev.set_latency_marker_nv.is_some())
    .then_some(ctx)
}

/// Whether PengVIn's title-frame GPU pacer is currently active (fast atomic check for submit paths).
#[inline]
pub fn pacer_active() -> bool {
    super::frame_pacer::is_active()
}

/// Whether RADV's native pacer was last turned on by an update of ours.
static RADV_PACING: AtomicBool = AtomicBool::new(false);
/// Whether NVIDIA Reflex (`VK_NV_low_latency2`) was last turned on by us.
static REFLEX_PACING: AtomicBool = AtomicBool::new(false);
static REFLEX_SEMAPHORE: OnceLock<Option<VkSemaphore>> = OnceLock::new();
static REFLEX_VALUE: AtomicU64 = AtomicU64::new(0);
static REFLEX_INTERVAL_US: AtomicU64 = AtomicU64::new(u64::MAX);

fn reflex_semaphore(ctx: &VkContext) -> Option<VkSemaphore> {
    *REFLEX_SEMAPHORE.get_or_init(|| ctx.create_timeline_semaphore(0).ok())
}

fn turn_off_reflex(ctx: &VkContext, reason: &'static str) {
    if !REFLEX_PACING.swap(false, Ordering::AcqRel) {
        return;
    }
    REFLEX_INTERVAL_US.store(u64::MAX, Ordering::Relaxed);
    let swapchain = super::swapchain::active_swapchain();
    if swapchain == 0 {
        return;
    }
    let Some(set_mode) = ctx.dev.set_latency_sleep_mode_nv else {
        return;
    };
    let mode = VkLatencySleepModeInfoNV {
        sType: VK_STRUCTURE_TYPE_LATENCY_SLEEP_MODE_INFO_NV,
        pNext: std::ptr::null(),
        lowLatencyMode: 0,
        lowLatencyBoost: 0,
        minimumIntervalUs: 0,
    };
    // SAFETY: device is live, swapchain is active while not destroyed, and `mode` outlives the call.
    unsafe { set_mode(ctx.device, swapchain, &mode) };
    tracing::info!("{reason}");
}

fn reflex_input(ctx: &VkContext, frame: u64) -> bool {
    let swapchain = super::swapchain::active_swapchain();
    if swapchain == 0 {
        return false;
    }
    let (Some(set_mode), Some(sleep), Some(set_marker)) = (
        ctx.dev.set_latency_sleep_mode_nv,
        ctx.dev.latency_sleep_nv,
        ctx.dev.set_latency_marker_nv,
    ) else {
        return false;
    };
    let interval_us = (crate::pacing::policy().interval() / 1_000).min(u64::from(u32::MAX));
    let prev = REFLEX_INTERVAL_US.swap(interval_us, Ordering::Relaxed);
    if !REFLEX_PACING.load(Ordering::Acquire) || prev != interval_us {
        let mode = VkLatencySleepModeInfoNV {
            sType: VK_STRUCTURE_TYPE_LATENCY_SLEEP_MODE_INFO_NV,
            pNext: std::ptr::null(),
            lowLatencyMode: 1,
            lowLatencyBoost: 1,
            minimumIntervalUs: interval_us as u32,
        };
        // SAFETY: live device/swapchain and valid struct pointer.
        if unsafe { set_mode(ctx.device, swapchain, &mode) } != VK_SUCCESS {
            return false;
        }
        if !REFLEX_PACING.swap(true, Ordering::AcqRel) {
            tracing::info!("NVIDIA Reflex (VK_NV_low_latency2) on (display.frame_start)");
        }
    }
    if let Some(sem) = reflex_semaphore(ctx) {
        let value = REFLEX_VALUE.fetch_add(1, Ordering::Relaxed) + 1;
        let info = VkLatencySleepInfoNV {
            sType: VK_STRUCTURE_TYPE_LATENCY_SLEEP_INFO_NV,
            pNext: std::ptr::null(),
            signalSemaphore: sem,
            value,
        };
        // SAFETY: live device/swapchain/timeline semaphore.
        let _ = unsafe { sleep(ctx.device, swapchain, &info) };
        let _ = ctx.wait_timeline(sem, value, 100_000_000);
    }
    let marker = VkSetLatencyMarkerInfoNV {
        sType: VK_STRUCTURE_TYPE_SET_LATENCY_MARKER_INFO_NV,
        pNext: std::ptr::null(),
        presentID: frame,
        marker: VK_LATENCY_MARKER_SIMULATION_START_NV,
    };
    // SAFETY: live device/swapchain and valid marker struct pointer.
    unsafe { set_marker(ctx.device, swapchain, &marker) };
    true
}

fn reflex_present(ctx: &VkContext, frame: u64) {
    let swapchain = super::swapchain::active_swapchain();
    if swapchain == 0 {
        return;
    }
    let Some(set_marker) = ctx.dev.set_latency_marker_nv else {
        return;
    };
    let start = VkSetLatencyMarkerInfoNV {
        sType: VK_STRUCTURE_TYPE_SET_LATENCY_MARKER_INFO_NV,
        pNext: std::ptr::null(),
        presentID: frame,
        marker: VK_LATENCY_MARKER_PRESENT_START_NV,
    };
    let end = VkSetLatencyMarkerInfoNV {
        sType: VK_STRUCTURE_TYPE_SET_LATENCY_MARKER_INFO_NV,
        pNext: std::ptr::null(),
        presentID: frame,
        marker: VK_LATENCY_MARKER_PRESENT_END_NV,
    };
    // SAFETY: live device/swapchain and valid marker struct pointers.
    unsafe {
        set_marker(ctx.device, swapchain, &start);
        set_marker(ctx.device, swapchain, &end);
    }
}

fn turn_off_radv(ctx: &VkContext, reason: &'static str) {
    if !RADV_PACING.swap(false, Ordering::AcqRel) {
        return;
    }
    let Some(update) = ctx.dev.anti_lag_update_amd else {
        return;
    };
    let data = VkAntiLagDataAMD {
        sType: VK_STRUCTURE_TYPE_ANTI_LAG_DATA_AMD,
        pNext: std::ptr::null(),
        mode: VK_ANTI_LAG_MODE_OFF_AMD,
        maxFPS: 0,
        pPresentationInfo: std::ptr::null(),
    };
    // SAFETY: the device is live for the process, `data` outlives the call, and RADV locks its own state.
    unsafe { update(ctx.device, &data) };
    tracing::info!("{reason}");
}

/// The title's frames no longer begin by low-latency pacing: Anti-Lag 2, Reflex, and GPU pacer are turned off.
pub(crate) fn leave() {
    super::frame_pacer::disable();
    if let Some(ctx) = device() {
        turn_off_radv(ctx, "AMD Anti-Lag 2 off (display.frame_start)");
    }
    if let Some(ctx) = reflex_device() {
        turn_off_reflex(ctx, "NVIDIA Reflex off (display.frame_start)");
    }
}

fn generating() -> bool {
    super::framegen::holds_queue() || super::dlssg::generating()
}

pub(crate) fn input(frame: u64, start: FrameStart) -> bool {
    let Some(ctx) = crate::console_side::context() else {
        return false;
    };
    if start == FrameStart::AntiLag && !generating() {
        if reflex_device().is_some() {
            super::frame_pacer::disable();
            if reflex_input(ctx, frame) {
                return true;
            }
        } else if device().is_some() {
            super::frame_pacer::disable();
            update_radv(ctx, VK_ANTI_LAG_STAGE_INPUT_AMD, frame);
            return true;
        }
    }
    turn_off_radv(ctx, "AMD Anti-Lag 2 off: using the title-frame GPU pacer");
    turn_off_reflex(ctx, "NVIDIA Reflex off: using the title-frame GPU pacer");
    let interval = crate::pacing::policy().interval();
    if start == FrameStart::GpuWait {
        super::frame_pacer::wait_for_gpu(ctx, interval)
    } else {
        super::frame_pacer::input(ctx, interval)
    }
}

pub(crate) fn present(frame: u64) {
    if REFLEX_PACING.load(Ordering::Acquire)
        && let Some(ctx) = reflex_device()
    {
        if generating() || crate::pacing::frame_start_running() != FrameStart::AntiLag {
            turn_off_reflex(ctx, "NVIDIA Reflex off: pacing mode changed");
        } else {
            reflex_present(ctx, frame);
        }
    }
    if !RADV_PACING.load(Ordering::Acquire) {
        return;
    }
    if let Some(ctx) = device() {
        if generating() || crate::pacing::frame_start_running() != FrameStart::AntiLag {
            turn_off_radv(ctx, "AMD Anti-Lag 2 off: pacing mode changed");
        } else {
            update_radv(ctx, VK_ANTI_LAG_STAGE_PRESENT_AMD, frame);
        }
    }
}

pub(crate) fn present_done() {
    if super::frame_pacer::is_active()
        && let Some(ctx) = crate::console_side::context()
    {
        super::frame_pacer::end_frame(ctx);
    }
}

fn update_radv(ctx: &VkContext, stage: u32, frame: u64) {
    let Some(update) = ctx.dev.anti_lag_update_amd else {
        return;
    };
    let info = VkAntiLagPresentationInfoAMD {
        sType: VK_STRUCTURE_TYPE_ANTI_LAG_PRESENTATION_INFO_AMD,
        pNext: std::ptr::null_mut(),
        stage,
        frameIndex: frame,
    };
    let data = VkAntiLagDataAMD {
        sType: VK_STRUCTURE_TYPE_ANTI_LAG_DATA_AMD,
        pNext: std::ptr::null(),
        mode: VK_ANTI_LAG_MODE_ON_AMD,
        maxFPS: max_fps(crate::pacing::policy().interval()),
        pPresentationInfo: &info,
    };
    // SAFETY: the device is live for the process, `data` and `info` outlive the call, and RADV locks its own state.
    unsafe { update(ctx.device, &data) };
    if !RADV_PACING.swap(true, Ordering::AcqRel) {
        tracing::info!("AMD Anti-Lag 2 on (display.frame_start)");
    }
}

/// Anti-Lag 2's cap for a frame interval of `interval` nanoseconds: its rate to the nearest whole frame a second, 0
/// (no cap) for none.
fn max_fps(interval: u64) -> u32 {
    if interval == 0 {
        return 0;
    }
    ((2_000_000_000 + interval) / (2 * interval)).clamp(1, u64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests {
    use super::max_fps;

    #[test]
    fn the_cap_is_the_frame_interval_s_rate_to_the_nearest_whole_frame_a_second() {
        // (case, interval in nanoseconds, maxFPS)
        let cases = [
            (
                "the title's 30 Hz, rounded up to 33,333,334 ns",
                33_333_334,
                30,
            ),
            ("a 33.333 ms setting", 33_333_000, 30),
            ("40 a second", 25_000_000, 40),
            ("7 ms, 142.9 a second", 7_000_000, 143),
            ("no interval: no cap", 0, 0),
        ];
        for (case, interval, want) in cases {
            assert_eq!(max_fps(interval), want, "{case}");
        }
    }
}
