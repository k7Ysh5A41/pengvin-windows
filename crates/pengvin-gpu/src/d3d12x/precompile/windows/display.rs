//! Only watch new Display 4101 notifications during this pass. No history
//! is queried. A blocked System channel does not disable Vulkan error checks.
use pengvin_linux::winapi::{DWORD, HANDLE, LPCWSTR};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

static RESET: AtomicBool = AtomicBool::new(false);

#[link(name = "wevtapi")]
unsafe extern "system" {
    fn EvtSubscribe(
        session: HANDLE,
        signal: HANDLE,
        channel: LPCWSTR,
        query: LPCWSTR,
        bookmark: HANDLE,
        context: HANDLE,
        callback: extern "system" fn(DWORD, HANDLE, HANDLE) -> DWORD,
        flags: DWORD,
    ) -> HANDLE;
    fn EvtClose(handle: HANDLE) -> i32;
}

extern "system" fn notify(action: DWORD, _: HANDLE, _: HANDLE) -> DWORD {
    // EvtSubscribeActionDeliver. The event handle belongs to Windows.
    if action == 1 {
        RESET.store(true, Ordering::Release);
    }
    0
}

pub(super) struct Watch(HANDLE);

impl Watch {
    pub(super) fn start() -> std::io::Result<Self> {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
        let channel = wide("System");
        let query = wide("*[System[Provider[@Name='Display'] and (EventID=4101)]]");
        // SAFETY: both strings live through EvtSubscribe. The callback
        // only uses a static atomic. 1 = EvtSubscribeToFutureEvents.
        let handle = unsafe {
            EvtSubscribe(
                null_mut(),
                null_mut(),
                channel.as_ptr(),
                query.as_ptr(),
                null_mut(),
                null_mut(),
                notify,
                1,
            )
        };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: a Watch exclusively owns a successful subscription.
        unsafe { EvtClose(self.0) };
    }
}

pub(super) fn reset() -> bool {
    RESET.load(Ordering::Acquire)
}

pub(super) fn check() -> Result<(), String> {
    // This is a separate CPU-only process. Simulate the callback, without
    // inducing a real reset or publishing any system events.
    notify(0, null_mut(), null_mut());
    if reset() {
        return Err("an event subscription error was mistaken for a display reset".into());
    }
    notify(1, null_mut(), null_mut());
    if !RESET.swap(false, Ordering::AcqRel) {
        return Err("display recovery notification missed".into());
    }
    Ok(())
}
