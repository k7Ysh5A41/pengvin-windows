pub mod owner;

pub use owner::{Slice, claims, owner};

pub mod apc;
#[cfg(not(windows))]
pub mod avrt;
#[cfg(windows)]
#[path = "avrt_windows.rs"]
pub mod avrt;
pub mod com;
pub mod crt;
pub mod d2d1;
pub mod dwrite;
pub mod file_hooks;
pub mod fs;
pub mod keys;
#[cfg(not(windows))]
mod keyboard_layout;
pub mod loader;
pub mod media;
pub mod nt;
pub mod printf;
pub mod psm;
pub mod settings;
pub mod stdio;
#[cfg(not(windows))]
pub mod steam_focus;
#[cfg(not(windows))]
pub mod steam_input;
#[cfg(not(windows))]
pub mod steam_overlay;
pub mod stubs;
pub mod sync;
pub mod thread;
pub mod time;
pub mod ucrt;
pub mod version;
pub mod vk_thunk;
pub mod watch;
#[cfg(not(windows))]
pub mod wayland;
pub mod wic;
#[cfg(not(windows))]
pub mod window;
#[cfg(windows)]
#[path = "window_windows.rs"]
pub mod window;
pub mod winmem;
mod winsock_ordinals;
#[cfg(not(windows))]
pub mod winsock;
#[cfg(windows)]
#[path = "winsock_windows.rs"]
pub mod winsock;
#[cfg(not(windows))]
pub mod x11;
pub mod xaudio2;
pub mod xinput;

#[cfg(windows)]
mod unix_stubs_windows;
#[cfg(windows)]
pub use unix_stubs_windows::{steam_focus, steam_input, steam_overlay, wayland, x11};

#[cfg(test)]
pub(crate) mod forks {
    use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

    static FORKS: RwLock<()> = RwLock::new(());

    pub(crate) fn starting() -> RwLockReadGuard<'static, ()> {
        FORKS.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn alone() -> RwLockWriteGuard<'static, ()> {
        FORKS.write().unwrap_or_else(|e| e.into_inner())
    }
}
