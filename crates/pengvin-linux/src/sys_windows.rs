use std::ffi::CStr;
use std::io;
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::winapi;

/// The calling thread's Windows thread ID.
pub fn tid() -> u32 {
    // SAFETY: GetCurrentThreadId takes no arguments and cannot fail.
    unsafe { winapi::GetCurrentThreadId() }
}

pub fn page_size() -> usize {
    static PAGE: OnceLock<usize> = OnceLock::new();
    *PAGE.get_or_init(|| {
        let mut info = winapi::SYSTEM_INFO::default();
        // SAFETY: info is a valid writable local.
        unsafe { winapi::GetSystemInfo(&mut info) };
        (info.dwPageSize as usize).max(4096)
    })
}

pub fn uid() -> u32 {
    0
}

pub fn euid() -> u32 {
    0
}

pub fn egid() -> u32 {
    0
}

/// A 1024-bit CPU mask matching `cpu::MAX_CPUS`.
pub type CpuMask = [u64; 16];

fn with_thread_handle<T>(
    tid: i32,
    access: u32,
    f: impl FnOnce(winapi::HANDLE) -> io::Result<T>,
) -> io::Result<T> {
    if tid == 0 {
        // SAFETY: pseudo-handle for current thread does not need closing.
        let h = unsafe { winapi::GetCurrentThread() };
        return f(h);
    }
    // SAFETY: opening a thread by numeric ID and closing it after `f`.
    let h = unsafe { winapi::OpenThread(access, winapi::FALSE, tid as u32) };
    if h.is_null() {
        return Err(io::Error::last_os_error());
    }
    let res = f(h);
    // SAFETY: handle opened above.
    unsafe { winapi::CloseHandle(h) };
    res
}

pub fn affinity(tid: i32) -> io::Result<CpuMask> {
    with_thread_handle(tid, winapi::THREAD_QUERY_LIMITED_INFORMATION, |h| {
        let mut ga = winapi::GROUP_AFFINITY::default();
        // SAFETY: ga is a valid writable local.
        if unsafe { winapi::GetThreadGroupAffinity(h, &mut ga) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut mask = [0u64; 16];
        let g = ga.Group as usize;
        if g < mask.len() {
            mask[g] = ga.Mask as u64;
        }
        Ok(mask)
    })
}

pub fn set_affinity(tid: i32, mask: &CpuMask) -> io::Result<()> {
    let Some((group, bits)) = mask.iter().enumerate().find(|&(_, &w)| w != 0) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    let ga = winapi::GROUP_AFFINITY {
        Mask: *bits as usize,
        Group: group as u16,
        Reserved: [0; 3],
    };
    with_thread_handle(tid, winapi::THREAD_SET_LIMITED_INFORMATION, |h| {
        // SAFETY: ga is a valid read-only GROUP_AFFINITY.
        if unsafe { winapi::SetThreadGroupAffinity(h, &ga, std::ptr::null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })
}

fn nice_to_win_priority(nice: i32) -> i32 {
    match nice {
        i32::MIN..=-15 => winapi::THREAD_PRIORITY_TIME_CRITICAL,
        -14..=-10 => winapi::THREAD_PRIORITY_HIGHEST,
        -9..=-3 => winapi::THREAD_PRIORITY_ABOVE_NORMAL,
        -2..=2 => winapi::THREAD_PRIORITY_NORMAL,
        3..=9 => winapi::THREAD_PRIORITY_BELOW_NORMAL,
        10..=14 => winapi::THREAD_PRIORITY_LOWEST,
        _ => winapi::THREAD_PRIORITY_IDLE,
    }
}

fn win_priority_to_nice(prio: i32) -> i32 {
    match prio {
        p if p >= winapi::THREAD_PRIORITY_TIME_CRITICAL => -15,
        p if p >= winapi::THREAD_PRIORITY_HIGHEST => -10,
        p if p >= winapi::THREAD_PRIORITY_ABOVE_NORMAL => -5,
        p if p <= winapi::THREAD_PRIORITY_IDLE => 19,
        p if p <= winapi::THREAD_PRIORITY_LOWEST => 10,
        p if p <= winapi::THREAD_PRIORITY_BELOW_NORMAL => 5,
        _ => 0,
    }
}

pub fn priority(tid: u32) -> io::Result<i32> {
    with_thread_handle(tid as i32, winapi::THREAD_QUERY_LIMITED_INFORMATION, |h| {
        // SAFETY: valid thread handle.
        let p = unsafe { winapi::GetThreadPriority(h) };
        if p == winapi::THREAD_PRIORITY_ERROR_RETURN {
            return Err(io::Error::last_os_error());
        }
        Ok(win_priority_to_nice(p))
    })
}

pub fn set_priority(tid: u32, nice: i32) -> io::Result<()> {
    with_thread_handle(tid as i32, winapi::THREAD_SET_LIMITED_INFORMATION, |h| {
        // SAFETY: valid thread handle and Windows priority constant.
        if unsafe { winapi::SetThreadPriority(h, nice_to_win_priority(nice)) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })
}

pub fn timer_slack() -> io::Result<u64> {
    Ok(1_000_000)
}

pub fn set_timer_slack(ns: u64) -> io::Result<()> {
    if ns <= 1_000_000 {
        // SAFETY: requests 1 ms system timer resolution for accurate frame pacing.
        unsafe { winapi::timeBeginPeriod(1) };
    }
    Ok(())
}

pub fn set_fair_slice(_tid: u32, _slice_ns: u64) -> io::Result<()> {
    Ok(())
}

pub fn set_thread_name(name: &CStr) -> io::Result<()> {
    let Some(func) = winapi::set_thread_description() else {
        return Ok(());
    };
    let text = name.to_string_lossy();
    let wide = winapi::to_wide(&text);
    // SAFETY: current thread pseudo-handle and NUL-terminated UTF-16 string.
    let hr = unsafe { func(winapi::GetCurrentThread(), wide.as_ptr()) };
    if hr < 0 {
        Err(io::Error::from_raw_os_error(hr))
    } else {
        Ok(())
    }
}

pub fn unshare_user_net() -> io::Result<()> {
    // Loopback isolation on Windows is enforced in `net` + `pengvin-win32::winsock`.
    Ok(())
}

pub fn stack() -> io::Result<Range<usize>> {
    let mut low: usize = 0;
    let mut high: usize = 0;
    // SAFETY: valid out-pointers for stack bounds.
    unsafe { winapi::GetCurrentThreadStackLimits(&mut low, &mut high) };
    if low >= high {
        return Err(io::Error::from(io::ErrorKind::Other));
    }
    Ok(low..high)
}

pub fn read_own(at: usize, into: &mut [u8]) -> io::Result<usize> {
    let mut read = 0usize;
    // SAFETY: kernel validates the source address and writes at most `into.len()` bytes.
    let ok = unsafe {
        winapi::ReadProcessMemory(
            winapi::GetCurrentProcess(),
            at as *const _,
            into.as_mut_ptr().cast(),
            into.len(),
            &mut read,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(read)
}

pub fn write_profile() {}

static EXIT_FLUSH: AtomicUsize = AtomicUsize::new(0);
static ATEXIT_INSTALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn atexit_flush() {
    flush_before_exit();
}

unsafe extern "C" {
    fn atexit(func: extern "C" fn()) -> i32;
}

fn install_atexit() {
    if !ATEXIT_INSTALLED.swap(true, Ordering::AcqRel) {
        // SAFETY: `atexit_flush` is a plain `extern "C" fn()`.
        unsafe { atexit(atexit_flush) };
    }
}

pub(crate) fn ensure_exit_flush() {
    install_atexit();
}

pub fn register_exit_flush(f: fn()) {
    EXIT_FLUSH.store(f as usize, Ordering::Release);
    install_atexit();
}

pub fn flush_before_exit() {
    crate::input::pad::stop_active_hid_rumble();
    let ptr = EXIT_FLUSH.load(Ordering::Acquire);
    if ptr != 0 {
        // SAFETY: `ptr` was stored from a valid `fn()` by `register_exit_flush`.
        let f: fn() = unsafe { std::mem::transmute(ptr) };
        f();
    }
}

pub fn exit_now(code: i32) -> ! {
    crate::crash::note_exit("_exit", Some(code as u32));
    flush_before_exit();
    write_profile();
    // SAFETY: terminates process immediately without returning.
    unsafe { winapi::ExitProcess(code as u32) }
}

pub fn abort_now() -> ! {
    crate::crash::note_exit("abort", None);
    flush_before_exit();
    std::process::abort()
}
