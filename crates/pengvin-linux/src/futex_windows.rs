use std::sync::atomic::{AtomicU32, Ordering};

use crate::clock::Deadline;
use crate::winapi;

pub(crate) const MAX_WORDS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Woke {
    Woken,
    Again,
    TimedOut,
    Interrupted,
}

/// Sleeps while `word` holds `expected`, until a [`wake`] or `deadline`.
pub fn wait(word: &AtomicU32, expected: u32, deadline: Deadline) -> Woke {
    let ms = deadline.remaining_ms();
    if let Some(wait_on_addr) = winapi::wait_on_address() {
        let mut compare = expected;
        // SAFETY: `word` is an aligned live u32, `compare` is a local 4-byte value.
        let ok = unsafe {
            wait_on_addr(
                word.as_ptr().cast(),
                (&mut compare as *mut u32).cast(),
                size_of::<u32>(),
                ms,
            )
        };
        if ok != 0 {
            return if word.load(Ordering::Acquire) != expected {
                Woke::Again
            } else {
                Woke::Woken
            };
        }
        // SAFETY: reads thread-local last error.
        let err = unsafe { winapi::GetLastError() };
        if err == winapi::ERROR_TIMEOUT {
            Woke::TimedOut
        } else {
            Woke::Again
        }
    } else {
        // Pre-Win8 fallback (should not occur on Windows 10/11).
        let start = crate::clock::monotonic();
        loop {
            if word.load(Ordering::Acquire) != expected {
                return Woke::Again;
            }
            if ms != winapi::INFINITE
                && crate::clock::monotonic().saturating_sub(start).as_millis() >= u128::from(ms)
            {
                return Woke::TimedOut;
            }
            std::thread::yield_now();
        }
    }
}

/// Wakes at most `n` waiters on `word`; returns how many (at least 1 or `n` as best estimate).
pub fn wake(word: &AtomicU32, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    if n == 1 {
        if let Some(wake_single) = winapi::wake_by_address_single() {
            // SAFETY: `word` is a live aligned u32.
            unsafe { wake_single(word.as_ptr().cast()) };
            return 1;
        }
    }
    if let Some(wake_all) = winapi::wake_by_address_all() {
        // SAFETY: `word` is a live aligned u32.
        unsafe { wake_all(word.as_ptr().cast()) };
        return n;
    }
    0
}

pub(crate) fn has_waitv() -> bool {
    true
}
