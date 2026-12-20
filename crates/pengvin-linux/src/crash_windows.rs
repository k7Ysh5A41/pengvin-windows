use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::winapi;

static LOG_PENDING_FLAG: std::sync::OnceLock<&'static AtomicBool> = std::sync::OnceLock::new();
static LOG_PENDING_BYTES: std::sync::OnceLock<&'static AtomicUsize> = std::sync::OnceLock::new();

pub fn register_log_pending(flag: &'static AtomicBool, queued_bytes: &'static AtomicUsize) {
    let _ = LOG_PENDING_FLAG.set(flag);
    let _ = LOG_PENDING_BYTES.set(queued_bytes);
}

pub fn install(_log_path: Option<&Path>) -> Result<(), String> {
    crate::fault::register(
        crate::fault::Order::Crash,
        &[winapi::EXCEPTION_ACCESS_VIOLATION, winapi::EXCEPTION_ILLEGAL_INSTRUCTION],
        note_exception,
    )
}

// Last in our VEH chain, still before Windows' own structured handlers.
// Record only addresses and protection flags, then leave dispatch untouched.
unsafe fn note_exception(code: u32, record: &winapi::EXCEPTION_RECORD, ctx: &mut winapi::CONTEXT) -> bool {
    use std::io::Write;

    static SEEN: AtomicUsize = AtomicUsize::new(0);
    let n = SEEN.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if n > 16 && !n.is_power_of_two() {
        return false;
    }
    let (op, address) = if code == winapi::EXCEPTION_ACCESS_VIOLATION && record.NumberParameters >= 2 {
        let op = match record.ExceptionInformation[0] {
            0 => "read",
            1 => "write",
            8 => "execute",
            _ => "access",
        };
        (op, record.ExceptionInformation[1])
    } else {
        ("instruction", ctx.Rip as usize)
    };
    // SAFETY: VirtualQuery only inspects the address. No dereference of faulting memory.
    let (saved, thread) = unsafe { (winapi::GetLastError(), winapi::GetCurrentThreadId()) };
    let region = |at: usize| {
        let mut info = winapi::MEMORY_BASIC_INFORMATION::default();
        unsafe {
            winapi::VirtualQuery(at as *const _, &mut info, size_of::<winapi::MEMORY_BASIC_INFORMATION>());
        }
        info
    };
    let ip = region(ctx.Rip as usize);
    let target = region(address);
    let mut buf = [0u8; 512];
    let capacity = buf.len();
    let mut out = &mut buf[..];
    let _ = writeln!(out,
        "Windows exception (first chance) #{n} code={code:#x} tid={thread} rip={:#x} ip_base={:#x} rsp={:#x} {op}={address:#x} base={:#x} state={:#x} protect={:#x} type={:#x}",
        ctx.Rip, ip.AllocationBase as usize, ctx.Rsp, target.AllocationBase as usize,
        target.State, target.Protect, target.Type);
    let used = capacity - out.len();
    winapi::write_stderr_raw(&buf[..used]);
    // SAFETY: preserve the interrupted thread's last-error value.
    unsafe { winapi::SetLastError(saved) };
    false
}

pub fn instruction_bytes_in_page(at: usize) -> Vec<u8> {
    let mut buf = [0u8; 16];
    if crate::fault::read(at, &mut buf) {
        buf.to_vec()
    } else {
        Vec::new()
    }
}

pub struct MapRegion<'a> {
    pub start: usize,
    pub end: usize,
    pub perms: &'a str,
    pub path: &'a str,
}

pub fn parse_maps_line(_line: &str) -> Option<MapRegion<'_>> {
    None
}

pub fn describe_address_in_maps(address: usize, _maps: &str) -> String {
    format!("{address:#x}")
}

pub fn describe_address(address: usize) -> String {
    let mut mbi = winapi::MEMORY_BASIC_INFORMATION::default();
    // SAFETY: valid out-pointer.
    let got = unsafe {
        winapi::VirtualQuery(
            address as *const _,
            &mut mbi,
            size_of::<winapi::MEMORY_BASIC_INFORMATION>(),
        )
    };
    if got == 0 {
        return format!("{address:#x} (unmapped)");
    }
    let pending = LOG_PENDING_FLAG
        .get()
        .is_some_and(|f| f.load(Ordering::Relaxed));
    format!(
        "{address:#x} (base={:#x}, size={:#x}, state={:#x}, protect={:#x}{})",
        mbi.BaseAddress as usize,
        mbi.RegionSize,
        mbi.State,
        mbi.Protect,
        if pending { ", log pending" } else { "" }
    )
}

pub fn leave_shared_memory_out_of_cores() -> Result<(), String> {
    Ok(())
}
