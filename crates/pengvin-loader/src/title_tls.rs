static INDEX: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// # Safety
/// `base` is the title's image `info` describes, mapped, with its TLS set up (`finish`).
pub unsafe fn remember(base: usize, info: &pengvin_pe::ImageInfo) {
    let Some(tls) = &info.tls else {
        return;
    };
    let dir = (base + tls.directory_rva as usize) as *const u64;
    // SAFETY: the TLS directory is inside the mapped image (the caller's promise); its third
    // field is the address of the title's index, which the native loader wrote.
    let index = unsafe { dir.add(2).read_unaligned() } as usize;
    if index != 0 {
        // SAFETY: the index's address, inside the mapped image.
        let value = unsafe { (index as *const u32).read_unaligned() };
        INDEX.store(value, std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn index() -> Option<u32> {
    let index = INDEX.load(std::sync::atomic::Ordering::Relaxed);
    (index != u32::MAX).then_some(index)
}

pub fn title_block() -> Option<usize> {
    let index = index()?;
    let array = vector();
    if array == 0 {
        return None;
    }
    // SAFETY: the loader allocated the array with a slot for every module's index.
    let block = unsafe { (array as *const usize).add(index as usize).read() };
    (block != 0).then_some(block)
}

#[cfg(windows)]
pub(crate) use crate::windows_tls::{matches_code, vector};

#[cfg(unix)]
pub(crate) fn matches_code(actual: &[u8], expected: &[u8]) -> bool {
    actual == expected
}

#[cfg(unix)]
pub(crate) fn vector() -> usize {
    let array: usize;
    // SAFETY: called on a title thread with the emulated TEB in GS.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    array
}
