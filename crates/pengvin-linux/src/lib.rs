#![warn(clippy::undocumented_unsafe_blocks)]

#[cfg(unix)]
pub type BackingHandle = std::os::fd::RawFd;
#[cfg(windows)]
pub type BackingHandle = isize;

#[cfg(windows)]
pub mod winapi;

#[cfg(not(windows))]
pub mod clock;
#[cfg(windows)]
#[path = "clock_windows.rs"]
pub mod clock;

#[cfg(not(windows))]
pub mod cpu;
#[cfg(windows)]
#[path = "cpu_windows.rs"]
pub mod cpu;

#[cfg(not(windows))]
pub mod crash;
#[cfg(windows)]
#[path = "crash_windows.rs"]
pub mod crash;

#[cfg(not(windows))]
pub mod drm;
#[cfg(windows)]
#[path = "drm_windows.rs"]
pub mod drm;

#[cfg(not(windows))]
pub mod fault;
#[cfg(windows)]
#[path = "fault_windows.rs"]
pub mod fault;

#[cfg(not(windows))]
pub mod futex;
#[cfg(windows)]
#[path = "futex_windows.rs"]
pub mod futex;

#[cfg(not(windows))]
pub mod input;
#[cfg(windows)]
#[path = "input_windows.rs"]
pub mod input;

#[cfg(not(windows))]
pub mod mem;
#[cfg(windows)]
#[path = "mem_windows.rs"]
pub mod mem;

#[cfg(not(windows))]
pub mod net;
#[cfg(windows)]
#[path = "net_windows.rs"]
pub mod net;

#[cfg(not(windows))]
pub mod programs;
#[cfg(windows)]
#[path = "programs_windows.rs"]
pub mod programs;

#[cfg(not(windows))]
pub mod sys;
#[cfg(windows)]
#[path = "sys_windows.rs"]
pub mod sys;

#[cfg(not(windows))]
pub mod thread;
#[cfg(windows)]
#[path = "thread_windows.rs"]
pub mod thread;

pub mod title;

#[cfg(not(windows))]
pub mod wait;
#[cfg(windows)]
#[path = "wait_windows.rs"]
pub mod wait;

#[cfg(not(windows))]
pub mod watchpoint;
#[cfg(windows)]
#[path = "watchpoint_windows.rs"]
pub mod watchpoint;

pub mod work_pool;
