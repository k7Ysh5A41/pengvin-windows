//! Windows virtual memory, placeholder reservations, section views, and hybrid dirty-page tracking.
//!
//! - Pure anonymous reservations use `VirtualAlloc2(MEM_RESERVE | MEM_WRITE_WATCH)` when possible
//!   so dirty-page draining reads kernel PTE dirty bits via `GetWriteWatch` with **zero page faults**.
//! - Reservations supporting shared `Store` views (`GRAIN = 2 MiB`) use `VirtualAlloc2(MEM_RESERVE |
//!   MEM_RESERVE_PLACEHOLDER)` + `MapViewOfFile3(MEM_REPLACE_PLACEHOLDER)` + `UnmapViewOfFile2`,
//!   tracked by a lock-free `PAGE_READONLY` + VEH `Order::Dirty` atomic dirty bitmap.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fmt;
use std::io;
use std::ops::Range;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use pengvin_probe::{Mutex, MutexGuard};

use crate::winapi;

pub const PAGE: usize = 4096;
pub const ALLOC_GRANULARITY: usize = 64 << 10;
pub const SPACE: Range<usize> = (4 << 20)..(1 << 37);

pub use crate::sys::page_size;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    None,
    Read,
    ReadWrite,
    ReadExecute,
    ReadWriteExecute,
}

impl Access {
    pub fn bits(self) -> u32 {
        match self {
            Access::None => winapi::PAGE_NOACCESS,
            Access::Read => winapi::PAGE_READONLY,
            Access::ReadWrite => winapi::PAGE_READWRITE,
            Access::ReadExecute => winapi::PAGE_EXECUTE_READ,
            Access::ReadWriteExecute => winapi::PAGE_EXECUTE_READWRITE,
        }
    }

    fn from_win(prot: u32) -> Access {
        match prot & 0xFF {
            winapi::PAGE_EXECUTE_READWRITE | winapi::PAGE_EXECUTE_WRITECOPY => {
                Access::ReadWriteExecute
            }
            winapi::PAGE_EXECUTE_READ | winapi::PAGE_EXECUTE => Access::ReadExecute,
            winapi::PAGE_READWRITE | winapi::PAGE_WRITECOPY => Access::ReadWrite,
            winapi::PAGE_READONLY => Access::Read,
            _ => Access::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Reserved,
    Committed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Nothing,
    Anonymous,
    Store { store: Store, offset: u64 },
}

impl Source {
    pub fn shown(self) -> bool {
        matches!(self, Source::Store { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Title,
    Image,
    Ours,
}

#[derive(Clone, Copy, Debug)]
pub enum Place {
    Anywhere,
    At(usize),
    Within { lowest: usize, highest: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Asked,
    Taken,
    NoRoom,
    NotReserved,
    NotCommitted,
    Stores,
    Gone,
    Shape,
    Pinned,
    Kernel(i32),
}

impl Refused {
    pub fn errno(self) -> i32 {
        match self {
            Refused::Taken => 17,
            Refused::NoRoom => 12,
            Refused::Pinned => 16,
            Refused::Kernel(e) => e,
            _ => 22,
        }
    }

    fn kernel() -> Refused {
        Refused::Kernel(
            io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(5),
        )
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Asked => write!(f, "not a range of whole pages, or not aligned as asked"),
            Refused::Taken => write!(f, "something is mapped there"),
            Refused::NoRoom => write!(f, "no room of that size and alignment"),
            Refused::NotReserved => write!(f, "not inside one reservation of the table"),
            Refused::NotCommitted => write!(f, "a page there is not committed"),
            Refused::Stores => write!(f, "pages of a store are shown there"),
            Refused::Gone => write!(f, "a page of the store was given back"),
            Refused::Shape => write!(f, "the reservations do not have the shape the call needs"),
            Refused::Pinned => write!(f, "a pin holds the pages there"),
            Refused::Kernel(e) => write!(f, "{}", io::Error::from_raw_os_error(*e)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Released {
    Now,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub range: Range<usize>,
    pub owner: Owner,
    pub shell: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub reservation: Reservation,
    pub run: Range<usize>,
    pub state: State,
    pub access: Access,
    pub source: Source,
    pub method: dirty::Method,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Anonymous {
    pub title: usize,
    pub image: usize,
    pub ours: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub range: Range<usize>,
    pub state: State,
    pub access: Access,
    pub source: Source,
    pub method: dirty::Method,
    pub owner: Owner,
    pub shell: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Store(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ram,
    Card,
}

#[derive(Clone, Debug)]
pub struct Pages {
    pub kind: Kind,
    pub fd: crate::BackingHandle,
    pub ours: bool,
    pub bytes: usize,
    pub grain: usize,
    pub offsets: Vec<Option<u64>>,
    pub whole: bool,
    pub window: bool,
}

#[derive(Debug)]
pub struct Mapping {
    at: usize,
    len: usize,
    readable: bool,
    writable: bool,
}

impl Mapping {
    pub fn anonymous(len: usize, access: Access) -> io::Result<Mapping> {
        let len = len
            .checked_next_multiple_of(page_size())
            .filter(|&l| l > 0)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: fresh anonymous VirtualAlloc allocation.
        let at = unsafe {
            winapi::VirtualAlloc(
                std::ptr::null_mut(),
                len,
                winapi::MEM_RESERVE | winapi::MEM_COMMIT,
                access.bits(),
            )
        };
        if at.is_null() {
            return Err(io::Error::last_os_error());
        }
        let readable = matches!(access, Access::Read | Access::ReadWrite);
        let writable = access == Access::ReadWrite;
        Ok(Mapping {
            at: at as usize,
            len,
            readable,
            writable,
        })
    }

    pub fn protect(&mut self, range: Range<usize>, access: Access) -> io::Result<()> {
        if range.start > range.end || range.end > self.len {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut old = 0u32;
        // SAFETY: range lies inside our owned VirtualAlloc mapping.
        let ok = unsafe {
            winapi::VirtualProtect(
                (self.at + range.start) as *mut c_void,
                range.len(),
                access.bits(),
                &mut old,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if matches!(access, Access::ReadExecute | Access::ReadWriteExecute) {
            // SAFETY: ensures I-cache coherency on modified/executable pages.
            unsafe {
                winapi::FlushInstructionCache(
                    winapi::GetCurrentProcess(),
                    (self.at + range.start) as *const c_void,
                    range.len(),
                );
            }
        }
        let (r, w) = (
            matches!(access, Access::Read | Access::ReadWrite),
            access == Access::ReadWrite,
        );
        if range == (0..self.len) {
            (self.readable, self.writable) = (r, w);
        } else {
            self.readable &= r;
            self.writable &= w;
        }
        Ok(())
    }

    pub fn addr(&self) -> usize {
        self.at
    }

    pub fn as_slice(&self) -> Option<&[u8]> {
        self.readable
            .then(|| unsafe { std::slice::from_raw_parts(self.at as *const u8, self.len) })
    }

    pub fn as_mut_slice(&mut self) -> Option<&mut [u8]> {
        self.writable
            .then(|| unsafe { std::slice::from_raw_parts_mut(self.at as *mut u8, self.len) })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: releases our exact VirtualAlloc region.
        unsafe { winapi::VirtualFree(self.at as *mut c_void, 0, winapi::MEM_RELEASE) };
    }
}

pub type Left = Vec<(Range<usize>, i32)>;

pub fn reprotect(parts: &[(Range<usize>, i32)]) -> Result<(), (io::Error, Left)> {
    let mut first = None;
    let mut refused = Vec::new();
    for (range, prot) in parts {
        let mut old = 0u32;
        // SAFETY: restores previously queried page protection.
        let ok = unsafe {
            winapi::VirtualProtect(
                range.start as *mut c_void,
                range.len(),
                *prot as u32,
                &mut old,
            )
        };
        if ok == 0 {
            first.get_or_insert_with(io::Error::last_os_error);
            refused.push((range.clone(), *prot));
        }
    }
    first.map_or(Ok(()), |e| Err((e, refused)))
}

#[derive(Debug)]
pub struct PatchError {
    pub source: io::Error,
    pub written: bool,
    pub left: Left,
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.source)?;
        if self.written {
            f.write_str(", after the bytes went in")?;
        }
        Ok(())
    }
}

impl std::error::Error for PatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn query_protections(pages: &Range<usize>) -> io::Result<Vec<(Range<usize>, i32)>> {
    let mut out = Vec::new();
    let mut at = pages.start;
    while at < pages.end {
        let mut mbi = winapi::MEMORY_BASIC_INFORMATION::default();
        // SAFETY: valid out-pointer.
        if unsafe {
            winapi::VirtualQuery(
                at as *const c_void,
                &mut mbi,
                size_of::<winapi::MEMORY_BASIC_INFORMATION>(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let end = (mbi.BaseAddress as usize)
            .saturating_add(mbi.RegionSize)
            .min(pages.end);
        if end <= at {
            break;
        }
        out.push((at..end, mbi.Protect as i32));
        at = end;
    }
    Ok(out)
}

/// # Safety
/// Caller guarantees exclusive mutation rights to the bytes during `f`.
pub unsafe fn patch<R>(at: usize, len: usize, f: impl FnOnce(&mut [u8]) -> R) -> io::Result<R> {
    unsafe { patch_reporting(at, len, f) }.map_err(|e| e.source)
}

/// # Safety
/// As [`patch`].
pub unsafe fn patch_reporting<R>(
    at: usize,
    len: usize,
    f: impl FnOnce(&mut [u8]) -> R,
) -> Result<R, PatchError> {
    let refused = |source| PatchError {
        source,
        written: false,
        left: Vec::new(),
    };
    if len == 0 {
        return Ok(f(unsafe {
            std::slice::from_raw_parts_mut(NonNull::dangling().as_ptr(), 0)
        }));
    }
    let page = page_size();
    let end = at
        .checked_add(len)
        .ok_or_else(|| refused(io::Error::from(io::ErrorKind::InvalidInput)))?;
    let pages = (at & !(page - 1))..end.div_ceil(page) * page;
    let before = query_protections(&pages).map_err(refused)?;
    let mut old = 0u32;
    // SAFETY: temporarily grants RWX to perform the code/data patch.
    if unsafe {
        winapi::VirtualProtect(
            pages.start as *mut c_void,
            pages.len(),
            winapi::PAGE_EXECUTE_READWRITE,
            &mut old,
        )
    } == 0
    {
        return Err(refused(io::Error::last_os_error()));
    }
    let out = f(unsafe { std::slice::from_raw_parts_mut(at as *mut u8, len) });
    // SAFETY: flush Intel instruction cache after patching executable code.
    unsafe {
        winapi::FlushInstructionCache(winapi::GetCurrentProcess(), at as *const c_void, len);
    }
    reprotect(&before).map_err(|(source, left)| PatchError {
        source,
        written: true,
        left,
    })?;
    Ok(out)
}

pub fn code(bytes: &[u8]) -> io::Result<NonNull<u8>> {
    code_with_data(bytes, 0).map(|(c, _)| c)
}

pub fn code_with_data(bytes: &[u8], data: usize) -> io::Result<(NonNull<u8>, NonNull<u8>)> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    if bytes.is_empty() {
        return Err(invalid());
    }
    let page = page_size();
    let code_len = bytes.len().next_multiple_of(page);
    let total = code_len
        .checked_add(data.next_multiple_of(page))
        .ok_or_else(invalid)?;
    let mut mapping = Mapping::anonymous(total, Access::ReadWrite)?;
    mapping.as_mut_slice().ok_or_else(invalid)?[..bytes.len()].copy_from_slice(bytes);
    mapping.protect(0..code_len, Access::ReadExecute)?;
    let addr = std::mem::ManuallyDrop::new(mapping).addr();
    Ok((
        NonNull::new(addr as *mut u8).ok_or_else(invalid)?,
        NonNull::new((addr + code_len) as *mut u8).ok_or_else(invalid)?,
    ))
}

const REACH: usize = 1 << 31;

pub fn near(range: Range<usize>, len: usize) -> io::Result<NonNull<u8>> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    let len = len
        .checked_next_multiple_of(PAGE)
        .filter(|&l| l > 0 && range.start <= range.end)
        .ok_or_else(invalid)?;
    let lowest = range.end.saturating_sub(REACH).max(ALLOC_GRANULARITY);
    let highest = range.start.checked_add(REACH).ok_or_else(invalid)?;
    let refused = |r: Refused| io::Error::from_raw_os_error(r.errno());
    let base = reserve(
        Place::Within { lowest, highest },
        len,
        ALLOC_GRANULARITY,
        Owner::Ours,
    )
    .map_err(refused)?;
    if let Err(e) = commit(base, len, Access::ReadWrite) {
        let _ = release(base);
        return Err(refused(e));
    }
    NonNull::new(base as *mut u8).ok_or_else(invalid)
}

pub fn seal(at: NonNull<u8>, len: usize) -> io::Result<()> {
    // Match near's allocation even when the caller supplies the emitted byte count.
    let len = len.checked_next_multiple_of(PAGE).filter(|&n| n != 0)
        .ok_or(io::ErrorKind::InvalidInput)?;
    protect(at.as_ptr() as usize, len, Access::ReadExecute)
        .map(|_| ())
        .map_err(|r| io::Error::from_raw_os_error(r.errno()))
}

pub fn unmap_near(at: NonNull<u8>) {
    let _ = release(at.as_ptr() as usize);
}

// ============================================================================
// Reservation table, placeholders, and store views
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    end: usize,
    state: State,
    access: Access,
    source: Source,
    method: dirty::Method,
    published: bool,
}

struct ResEntry {
    end: usize,
    owner: Owner,
    shell: u64,
    uses_placeholder: bool,
    write_watch: bool,
    watched: Option<dirty::Faults>,
    runs: BTreeMap<usize, Run>,
}

struct Stored {
    pages: Pages,
    window: Vec<WindowSlot>,
    shown: Vec<usize>,
}

#[derive(Default)]
pub struct Table {
    reservations: BTreeMap<usize, ResEntry>,
    stores: BTreeMap<u32, Stored>,
    next_store: u32,
    pins: BTreeMap<usize, u32>,
    next_shell: u64,
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);
static STORE_GENERATION: AtomicU64 = AtomicU64::new(0);

fn lock_table() -> MutexGuard<'static, Option<Table>> {
    let mut g = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        *g = Some(Table::default());
    }
    g
}

pub fn transact<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    let mut g = lock_table();
    f(g.as_mut().unwrap())
}

fn alloc_placeholder(place: Place, len: usize, align: usize) -> Result<usize, Refused> {
    let align = align.max(ALLOC_GRANULARITY).next_power_of_two();
    let len = len.next_multiple_of(ALLOC_GRANULARITY);
    let (lowest, highest, exact) = match place {
        Place::Anywhere => (SPACE.start, SPACE.end - 1, None),
        Place::At(addr) => {
            if addr == 0 || addr % ALLOC_GRANULARITY != 0 {
                return Err(Refused::Asked);
            }
            (addr, addr.saturating_add(len).saturating_sub(1), Some(addr))
        }
        Place::Within { lowest, highest } => {
            // Near-image allocations can start at any byte. VirtualAlloc2 takes
            // a granularity-aligned interval with an inclusive upper bound.
            let low = lowest.max(ALLOC_GRANULARITY).checked_next_multiple_of(align)
                .ok_or(Refused::NoRoom)?;
            let end = highest & !(ALLOC_GRANULARITY - 1);
            if end.saturating_sub(low) < len {
                return Err(Refused::NoRoom);
            }
            (low, end - 1, None)
        }
    };
    if let Some(va2) = winapi::virtual_alloc2() {
        if let Some(addr) = exact {
            // SAFETY: tries exact placeholder reservation at requested VA.
            let p = unsafe {
                va2(
                    winapi::GetCurrentProcess(),
                    addr as *mut c_void,
                    len,
                    winapi::MEM_RESERVE | winapi::MEM_RESERVE_PLACEHOLDER,
                    winapi::PAGE_NOACCESS,
                    std::ptr::null_mut(),
                    0,
                )
            };
            return if !p.is_null() && p as usize == addr {
                Ok(addr)
            } else {
                Err(Refused::Taken)
            };
        }
        let mut req = winapi::MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: lowest.next_multiple_of(align) as *mut c_void,
            HighestEndingAddress: highest as *mut c_void,
            Alignment: align,
        };
        let mut param = winapi::MEM_EXTENDED_PARAMETER {
            Type: winapi::MEM_EXTENDED_PARAMETER_ADDRESS_REQUIREMENTS,
            Value: (&mut req as *mut winapi::MEM_ADDRESS_REQUIREMENTS) as u64,
        };
        // SAFETY: asks Windows kernel for an aligned placeholder inside `[lowest, highest]`.
        let p = unsafe {
            va2(
                winapi::GetCurrentProcess(),
                std::ptr::null_mut(),
                len,
                winapi::MEM_RESERVE | winapi::MEM_RESERVE_PLACEHOLDER,
                winapi::PAGE_NOACCESS,
                &mut param,
                1,
            )
        };
        if !p.is_null() {
            return Ok(p as usize);
        }
        return Err(Refused::NoRoom);
    }
    // Fallback without VirtualAlloc2 (standard VirtualAlloc).
    let hint = exact.unwrap_or(0) as *mut c_void;
    // SAFETY: standard reservation fallback.
    let p = unsafe { winapi::VirtualAlloc(hint, len, winapi::MEM_RESERVE, winapi::PAGE_NOACCESS) };
    if p.is_null() {
        Err(Refused::NoRoom)
    } else if (p as usize) < lowest
        || (p as usize).saturating_add(len - 1) > highest
        || (exact.is_none() && (p as usize) % align != 0)
    {
        unsafe { winapi::VirtualFree(p, 0, winapi::MEM_RELEASE) };
        Err(if exact.is_some() { Refused::Taken } else { Refused::NoRoom })
    } else {
        Ok(p as usize)
    }
}

fn alloc_write_watch(place: Place, len: usize) -> Result<usize, Refused> {
    let len = len.next_multiple_of(ALLOC_GRANULARITY);
    let hint = match place {
        Place::At(addr) => {
            if addr % ALLOC_GRANULARITY != 0 {
                return Err(Refused::Asked);
            }
            addr as *mut c_void
        }
        _ => std::ptr::null_mut(),
    };
    // SAFETY: pure anonymous reservation with kernel hardware PTE dirty tracking (`MEM_WRITE_WATCH`).
    let p = unsafe {
        winapi::VirtualAlloc(
            hint,
            len,
            winapi::MEM_RESERVE | winapi::MEM_WRITE_WATCH,
            winapi::PAGE_NOACCESS,
        )
    };
    if p.is_null() {
        return Err(Refused::NoRoom);
    }
    if let Place::At(addr) = place
        && p as usize != addr
    {
        unsafe { winapi::VirtualFree(p, 0, winapi::MEM_RELEASE) };
        return Err(Refused::Taken);
    }
    Ok(p as usize)
}

impl Table {
    pub fn reservation(&self, at: usize) -> Option<Reservation> {
        let (&base, entry) = self.reservations.range(..=at).next_back()?;
        (at < entry.end).then_some(Reservation {
            range: base..entry.end,
            owner: entry.owner,
            shell: entry.shell,
        })
    }

    pub fn store_generation() -> u64 {
        STORE_GENERATION.load(Ordering::Acquire)
    }

    pub fn next_reservation(&self, at: usize) -> Option<usize> {
        self.reservations
            .range(at..)
            .next()
            .map(|(&base, _)| base)
    }

    pub fn watched(&self, at: usize) -> Option<(Range<usize>, dirty::Faults)> {
        let (&base, entry) = self.reservations.range(..=at).next_back()?;
        if at >= entry.end {
            return None;
        }
        entry.watched.map(|f| (base..entry.end, f))
    }

    pub fn holds(&self) -> Vec<Range<usize>> {
        vec![SPACE]
    }

    pub fn anonymous(&self, range: Range<usize>) -> Anonymous {
        let mut out = Anonymous::default();
        for (&_base, entry) in self.reservations.range(..range.end) {
            if entry.end <= range.start {
                continue;
            }
            for (&s, r) in entry.runs.range(..range.end) {
                if r.end <= range.start {
                    continue;
                }
                if r.state == State::Committed && r.source == Source::Anonymous {
                    let n = r.end.min(range.end) - s.max(range.start);
                    match entry.owner {
                        Owner::Title => out.title += n,
                        Owner::Image => out.image += n,
                        Owner::Ours => out.ours += n,
                    }
                }
            }
        }
        out
    }

    pub fn over(&self, range: Range<usize>) -> Vec<Row> {
        let mut out = Vec::new();
        for (&_base, entry) in self.reservations.range(..range.end) {
            if entry.end <= range.start {
                continue;
            }
            for (&start, run) in entry.runs.range(..range.end) {
                if run.end <= range.start {
                    continue;
                }
                out.push(Row {
                    range: start.max(range.start)..run.end.min(range.end),
                    state: run.state,
                    access: run.access,
                    source: run.source,
                    method: run.method,
                    owner: entry.owner,
                    shell: entry.shell,
                });
            }
        }
        out
    }

    pub fn reserve(
        &mut self,
        place: Place,
        len: usize,
        align: usize,
        owner: Owner,
        shell: u64,
    ) -> Result<usize, Refused> {
        if len == 0 || len % PAGE != 0 {
            return Err(Refused::Asked);
        }
        let aligned_len = len.next_multiple_of(ALLOC_GRANULARITY);
        let base = alloc_placeholder(place, aligned_len, align)?;
        let uses_placeholder = winapi::virtual_alloc2().is_some();
        let mut runs = BTreeMap::new();
        runs.insert(
            base,
            Run {
                end: base + aligned_len,
                state: State::Reserved,
                access: Access::None,
                source: Source::Nothing,
                method: dirty::Method::Faults,
                published: true,
            },
        );
        self.reservations.insert(
            base,
            ResEntry {
                end: base + aligned_len,
                owner,
                shell,
                uses_placeholder,
                write_watch: false,
                watched: None,
                runs,
            },
        );
        Ok(base)
    }

    pub fn reserve_write_watch(
        &mut self,
        place: Place,
        len: usize,
        owner: Owner,
        shell: u64,
    ) -> Result<usize, Refused> {
        if len == 0 || len % PAGE != 0 {
            return Err(Refused::Asked);
        }
        let aligned_len = len.next_multiple_of(ALLOC_GRANULARITY);
        let base = alloc_write_watch(place, aligned_len)?;
        let mut runs = BTreeMap::new();
        runs.insert(
            base,
            Run {
                end: base + aligned_len,
                state: State::Reserved,
                access: Access::None,
                source: Source::Nothing,
                method: dirty::Method::Kernel,
                published: true,
            },
        );
        self.reservations.insert(
            base,
            ResEntry {
                end: base + aligned_len,
                owner,
                shell,
                uses_placeholder: false,
                write_watch: true,
                watched: None,
                runs,
            },
        );
        Ok(base)
    }

    pub fn split(&mut self, range: Range<usize>) -> Result<(), Refused> {
        let Some((&base, entry)) = self.reservations.range(..=range.start).next_back() else {
            return Err(Refused::NotReserved);
        };
        if range.start >= range.end || range.end > entry.end {
            return Err(Refused::Shape);
        }
        if range.start == base && range.end == entry.end {
            return Ok(());
        }
        let old = self.reservations.remove(&base).unwrap();
        if old.watched.is_some() {
            dirty::forget_range(base, old.end);
        }
        if old.uses_placeholder && winapi::virtual_alloc2().is_some() {
            let g_start = range.start;
            let g_len = range.end - range.start;
            if g_start % ALLOC_GRANULARITY == 0 && g_len % ALLOC_GRANULARITY == 0 {
                // SAFETY: splits an existing free placeholder into sub-placeholders.
                unsafe {
                    winapi::VirtualFree(
                        g_start as *mut c_void,
                        g_len,
                        winapi::MEM_RELEASE | winapi::MEM_PRESERVE_PLACEHOLDER,
                    );
                }
            }
        }
        let mut pieces = Vec::new();
        if base < range.start {
            pieces.push(base..range.start);
        }
        pieces.push(range.clone());
        if range.end < old.end {
            pieces.push(range.end..old.end);
        }
        let method = if old.write_watch {
            dirty::Method::Kernel
        } else {
            dirty::Method::Faults
        };
        for piece in pieces {
            let mut runs = BTreeMap::new();
            runs.insert(
                piece.start,
                Run {
                    end: piece.end,
                    state: State::Reserved,
                    access: Access::None,
                    source: Source::Nothing,
                    method,
                    published: true,
                },
            );
            self.reservations.insert(
                piece.start,
                ResEntry {
                    end: piece.end,
                    owner: old.owner,
                    shell: old.shell,
                    uses_placeholder: old.uses_placeholder,
                    write_watch: old.write_watch,
                    watched: None,
                    runs,
                },
            );
        }
        Ok(())
    }

    pub fn join(&mut self, range: Range<usize>) -> Result<(), Refused> {
        if range.start >= range.end {
            return Err(Refused::Asked);
        }
        let keys: Vec<usize> = self
            .reservations
            .range(range.start..range.end)
            .map(|(&k, _)| k)
            .collect();
        if keys.is_empty() {
            return Err(Refused::NotReserved);
        }
        let first_base = keys[0];
        let last_end = self.reservations[keys.last().unwrap()].end;
        if first_base != range.start || last_end != range.end {
            return Err(Refused::Shape);
        }
        let first = self.reservations.get(&first_base).unwrap();
        let owner = first.owner;
        let shell = first.shell;
        let uses_placeholder = first.uses_placeholder;
        let write_watch = first.write_watch;
        for &k in &keys {
            let old = self.reservations.remove(&k).unwrap();
            if old.watched.is_some() {
                dirty::forget_range(k, old.end);
            }
        }
        if uses_placeholder && winapi::virtual_alloc2().is_some() {
            // SAFETY: coalesces adjacent free placeholders back into one.
            unsafe {
                winapi::VirtualFree(
                    range.start as *mut c_void,
                    range.end - range.start,
                    winapi::MEM_RELEASE | winapi::MEM_COALESCE_PLACEHOLDERS,
                );
            }
        }
        let mut runs = BTreeMap::new();
        runs.insert(
            range.start,
            Run {
                end: range.end,
                state: State::Reserved,
                access: Access::None,
                source: Source::Nothing,
                method: if write_watch {
                    dirty::Method::Kernel
                } else {
                    dirty::Method::Faults
                },
                published: true,
            },
        );
        self.reservations.insert(
            range.start,
            ResEntry {
                end: range.end,
                owner,
                shell,
                uses_placeholder,
                write_watch,
                watched: None,
                runs,
            },
        );
        Ok(())
    }

    pub fn mark(&mut self, base: usize, shell: u64) -> Result<(), Refused> {
        let entry = self
            .reservations
            .get_mut(&base)
            .ok_or(Refused::NotReserved)?;
        entry.shell = shell;
        Ok(())
    }

    pub fn commit(&mut self, at: usize, len: usize, access: Access) -> Result<(), Refused> {
        if len == 0 || at % PAGE != 0 || len % PAGE != 0 {
            return Err(Refused::Asked);
        }
        let end = at.checked_add(len).ok_or(Refused::Asked)?;
        let Some((&base, entry)) = self.reservations.range(..=at).next_back() else {
            return Err(Refused::NotReserved);
        };
        if end > entry.end {
            return Err(Refused::NotReserved);
        }
        let uses_placeholder = entry.uses_placeholder;
        let write_watch = entry.write_watch;
        if uses_placeholder && let Some(va2) = winapi::virtual_alloc2() {
            let g_start = at & !(ALLOC_GRANULARITY - 1);
            let g_end = end.next_multiple_of(ALLOC_GRANULARITY).min(entry.end);
            let mut mbi = winapi::MEMORY_BASIC_INFORMATION::default();
            // SAFETY: checks whether this chunk is still a placeholder.
            unsafe {
                winapi::VirtualQuery(
                    g_start as *const c_void,
                    &mut mbi,
                    size_of::<winapi::MEMORY_BASIC_INFORMATION>(),
                );
            }
            if mbi.State == winapi::MEM_RESERVE && mbi.RegionSize > g_end - g_start {
                // SAFETY: splits placeholder boundary.
                unsafe {
                    winapi::VirtualFree(
                        g_start as *mut c_void,
                        g_end - g_start,
                        winapi::MEM_RELEASE | winapi::MEM_PRESERVE_PLACEHOLDER,
                    );
                }
            }
            if mbi.State == winapi::MEM_RESERVE {
                // SAFETY: converts placeholder to private MEM_RESERVE so VirtualAlloc(MEM_COMMIT) works.
                let _ = unsafe {
                    va2(
                        winapi::GetCurrentProcess(),
                        g_start as *mut c_void,
                        g_end - g_start,
                        winapi::MEM_RESERVE | winapi::MEM_REPLACE_PLACEHOLDER,
                        winapi::PAGE_NOACCESS,
                        std::ptr::null_mut(),
                        0,
                    )
                };
            }
        }
        // SAFETY: commits the requested 4 KiB pages inside our reservation.
        let p = unsafe {
            winapi::VirtualAlloc(
                at as *mut c_void,
                len,
                winapi::MEM_COMMIT,
                access.bits(),
            )
        };
        if p.is_null() {
            return Err(Refused::kernel());
        }
        self.set_run(
            base,
            at,
            end,
            Run {
                end,
                state: State::Committed,
                access,
                source: Source::Anonymous,
                method: if write_watch {
                    dirty::Method::Kernel
                } else {
                    dirty::Method::Faults
                },
                published: true,
            },
        );
        Ok(())
    }

    pub fn decommit(&mut self, at: usize, len: usize) -> Result<(), Refused> {
        if len == 0 || at % PAGE != 0 || len % PAGE != 0 {
            return Err(Refused::Asked);
        }
        let end = at.checked_add(len).ok_or(Refused::Asked)?;
        let Some((&base, entry)) = self.reservations.range(..=at).next_back() else {
            return Err(Refused::NotReserved);
        };
        if end > entry.end {
            return Err(Refused::NotReserved);
        }
        let method = if entry.write_watch {
            dirty::Method::Kernel
        } else {
            dirty::Method::Faults
        };
        // SAFETY: decommits pages inside our owned reservation.
        if unsafe { winapi::VirtualFree(at as *mut c_void, len, winapi::MEM_DECOMMIT) } == 0 {
            return Err(Refused::kernel());
        }
        self.set_run(
            base,
            at,
            end,
            Run {
                end,
                state: State::Reserved,
                access: Access::None,
                source: Source::Nothing,
                method,
                published: true,
            },
        );
        Ok(())
    }

    fn set_run(&mut self, base: usize, start: usize, end: usize, new_run: Run) {
        let Some(entry) = self.reservations.get_mut(&base) else {
            return;
        };
        let overlapping: Vec<(usize, Run)> = entry
            .runs
            .range(..end)
            .filter(|(_, r)| r.end > start)
            .map(|(&s, &r)| (s, r))
            .collect();
        for (s, r) in overlapping {
            entry.runs.remove(&s);
            if s < start {
                entry.runs.insert(s, Run { end: start, ..r });
            }
            if r.end > end {
                let mut right = r;
                if let Source::Store { offset, .. } = &mut right.source {
                    *offset += (end - s) as u64;
                }
                entry.runs.insert(end, right);
            }
        }
        entry.runs.insert(start, Run { end, ..new_run });
        if entry.watched.is_some() && !entry.write_watch {
            dirty::changed(base, start, end, new_run);
        }
    }
}

pub fn reserve(place: Place, len: usize, align: usize, owner: Owner) -> Result<usize, Refused> {
    transact(|t| {
        t.next_shell += 1;
        let shell = t.next_shell;
        t.reserve(place, len, align, owner, shell)
    })
}

/// Reserves pure anonymous memory backed by Windows `MEM_WRITE_WATCH` so dirty-page
/// queries use kernel PTE dirty bits via `GetWriteWatch` with zero page faults.
pub fn reserve_write_watch(place: Place, len: usize, owner: Owner) -> Result<usize, Refused> {
    transact(|t| {
        t.next_shell += 1;
        let shell = t.next_shell;
        t.reserve_write_watch(place, len, owner, shell)
    })
}

pub fn commit(at: usize, len: usize, access: Access) -> Result<(), Refused> {
    transact(|t| t.commit(at, len, access))
}

pub fn decommit(at: usize, len: usize) -> Result<(), Refused> {
    transact(|t| t.decommit(at, len))
}

pub fn protect(at: usize, len: usize, access: Access) -> Result<Access, Refused> {
    if len == 0 || at % PAGE != 0 || len % PAGE != 0 {
        return Err(Refused::Asked);
    }
    let mut old = 0u32;
    // SAFETY: updates protection on valid pages.
    if unsafe { winapi::VirtualProtect(at as *mut c_void, len, access.bits(), &mut old) } == 0 {
        return Err(Refused::kernel());
    }
    if matches!(access, Access::ReadExecute | Access::ReadWriteExecute) {
        // SAFETY: flush I-cache when granting execute permission.
        unsafe { winapi::FlushInstructionCache(winapi::GetCurrentProcess(), at as *const _, len) };
    }
    let end = at + len;
    transact(|t| {
        if let Some((&base, entry)) = t.reservations.range(..=at).next_back()
            && end <= entry.end
            && let Some((_, &run)) = entry.runs.range(..=at).next_back()
        {
            t.set_run(base, at, end, Run { end, access, ..run });
        }
    });
    Ok(Access::from_win(old))
}

impl Table {
    pub fn release(&mut self, base: usize) -> Result<Released, Refused> {
        let Some(entry) = self.reservations.get(&base) else {
            return Err(Refused::NotReserved);
        };
        if entry.runs.values().any(|r| r.source.shown()) {
            return Err(Refused::Stores);
        }
        // A 4 MiB-aligned reservation can end in padding after its last
        // section view. MEM_RELEASE at the base releases only the first
        // placeholder, so rejoin the unused tail before giving it back.
        if entry.uses_placeholder && entry.runs.values().all(|r| r.state == State::Reserved) {
            join_placeholders(base, entry.end - base)?;
        }
        // SAFETY: no live section views remain at this owned allocation.
        if unsafe { winapi::VirtualFree(base as *mut c_void, 0, winapi::MEM_RELEASE) } == 0 {
            return Err(Refused::kernel());
        }
        let entry = self.reservations.remove(&base).unwrap();
        dirty::forget_range(base, entry.end);
        Ok(Released::Now)
    }
}

pub fn release(base: usize) -> Result<Released, Refused> {
    transact(|t| t.release(base))
}

pub fn hold(_space: Range<usize>) -> Result<(), String> {
    Ok(())
}

pub fn holds() -> Vec<Range<usize>> {
    transact(|t| t.holds())
}

pub fn query(at: usize) -> Option<Info> {
    transact(|t| {
        let (&base, entry) = t.reservations.range(..=at).next_back()?;
        if at >= entry.end {
            return None;
        }
        let (&start, &run) = entry.runs.range(..=at).next_back()?;
        Some(Info {
            reservation: Reservation {
                range: base..entry.end,
                owner: entry.owner,
                shell: entry.shell,
            },
            run: start..run.end,
            state: run.state,
            access: run.access,
            source: run.source,
            method: run.method,
        })
    })
}

pub fn reservation(at: usize) -> Option<Reservation> {
    transact(|t| t.reservation(at))
}

pub fn next_reservation(at: usize) -> Option<usize> {
    transact(|t| t.next_reservation(at))
}

pub fn rows() -> Vec<Row> {
    transact(|t| t.over(0..usize::MAX))
}

pub fn ram() -> Anonymous {
    transact(|t| {
        let mut out = Anonymous::default();
        for entry in t.reservations.values() {
            for (&s, r) in &entry.runs {
                if r.state == State::Committed && r.source == Source::Anonymous {
                    let n = r.end - s;
                    match entry.owner {
                        Owner::Title => out.title += n,
                        Owner::Image => out.image += n,
                        Owner::Ours => out.ours += n,
                    }
                }
            }
        }
        out
    })
}

// A section view must replace one entire placeholder. Keep ownership of
// every split (including the unsplit tail) while constructing the window.
struct WindowSlot {
    at: usize,
    len: usize,
    mapped: bool,
}

impl Drop for WindowSlot {
    fn drop(&mut self) {
        // SAFETY: each slot owns either a whole section view or a placeholder.
        let released = unsafe {
            if self.mapped {
                winapi::UnmapViewOfFile(self.at as *const c_void)
            } else {
                winapi::VirtualFree(self.at as *mut c_void, 0, winapi::MEM_RELEASE)
            }
        };
        if released == 0 {
            tracing::warn!(error = %Refused::kernel(), "cannot release CPU pool window");
        }
    }
}

fn replace_view(fd: crate::BackingHandle, at: usize, offset: u64, len: usize, access: Access) -> Result<(), Refused> {
    let map = winapi::map_view_of_file3().ok_or(Refused::Kernel(127))?;
    let dst = at as *mut c_void;
    // SAFETY: MEM_REPLACE_PLACEHOLDER only accepts an exact placeholder.
    // The section belongs to the pool and remains live during the call.
    let view = unsafe {
        map(fd as winapi::HANDLE, winapi::GetCurrentProcess(), dst, offset, len,
            winapi::MEM_REPLACE_PLACEHOLDER, access.bits(), std::ptr::null_mut(), 0)
    };
    if view.is_null() {
        return Err(Refused::kernel());
    }
    if view != dst {
        // SAFETY: only the view just returned belongs to this failed operation.
        unsafe { winapi::UnmapViewOfFile(view) };
        return Err(Refused::Shape);
    }
    Ok(())
}

fn preserve_view(at: usize) -> Result<(), Refused> {
    let unmap = winapi::unmap_view_of_file2().ok_or(Refused::Kernel(127))?;
    // SAFETY: this is the start of a section view owned by the mapping table.
    if unsafe { unmap(winapi::GetCurrentProcess(), at as *mut c_void, winapi::MEM_PRESERVE_PLACEHOLDER) } == 0 {
        return Err(Refused::kernel());
    }
    Ok(())
}

fn preserve_placeholder(at: usize, len: usize) -> Result<(), Refused> {
    // SAFETY: split an owned placeholder or restore the original one
    // over a whole private replacement. Both operations require a size.
    debug_assert_ne!(len, 0);
    let flags = winapi::MEM_RELEASE | winapi::MEM_PRESERVE_PLACEHOLDER;
    if unsafe { winapi::VirtualFree(at as *mut c_void, len, flags) } == 0 {
        return Err(Refused::kernel());
    }
    Ok(())
}

fn join_placeholders(at: usize, len: usize) -> Result<(), Refused> {
    let first = view_region(at)?;
    if first.AllocationBase as usize != at || first.RegionSize > len {
        return Err(Refused::Shape);
    }
    if first.RegionSize < len {
        let flags = winapi::MEM_RELEASE | winapi::MEM_COALESCE_PLACEHOLDERS;
        // SAFETY: the table owns this entire span and all its views are gone.
        if unsafe { winapi::VirtualFree(at as *mut c_void, len, flags) } == 0 {
            return Err(Refused::kernel());
        }
    }
    Ok(())
}

fn pool_window(pages: &Pages) -> Result<Vec<WindowSlot>, Refused> {
    if !pages.window || pages.bytes == 0 {
        return Ok(Vec::new());
    }
    if !pages.grain.is_multiple_of(ALLOC_GRANULARITY) {
        return Err(Refused::Shape);
    }
    let reserve = winapi::virtual_alloc2().ok_or(Refused::Kernel(127))?;
    let span = pages.bytes.checked_next_multiple_of(ALLOC_GRANULARITY).ok_or(Refused::Asked)?;
    let mut slots = Vec::with_capacity(pages.offsets.len());
    // SAFETY: a fresh, inaccessible reservation for the host window. It does
    // not need to occupy the low address range reserved for the title.
    let base = unsafe {
        reserve(winapi::GetCurrentProcess(), std::ptr::null_mut(), span,
            winapi::MEM_RESERVE | winapi::MEM_RESERVE_PLACEHOLDER, winapi::PAGE_NOACCESS,
            std::ptr::null_mut(), 0)
    };
    if base.is_null() {
        return Err(Refused::kernel());
    }
    slots.push(WindowSlot { at: base as usize, len: span, mapped: false });
    for (i, &offset) in pages.offsets.iter().enumerate() {
        let at = slots[i].at;
        let rest = slots[i].len;
        if rest > pages.grain {
            preserve_placeholder(at, pages.grain)?;
            slots[i].len = pages.grain;
            slots.push(WindowSlot { at: at + pages.grain, len: rest - pages.grain, mapped: false });
        }
        if let Some(off) = offset {
            replace_view(pages.fd, at, off, slots[i].len, Access::ReadWrite)?;
            slots[i].mapped = true;
        }
    }
    Ok(slots)
}

pub fn store(pages: Pages) -> Result<Store, Refused> {
    if pages.grain == 0 || pages.bytes.div_ceil(pages.grain) != pages.offsets.len() {
        return Err(Refused::Shape);
    }
    let window = pool_window(&pages)?;
    let n = pages.offsets.len();
    let s = transact(|t| {
        t.next_store += 1;
        let id = t.next_store;
        t.stores.insert(
            id,
            Stored {
                pages,
                window,
                shown: vec![0; n],
            },
        );
        Store(id)
    });
    STORE_GENERATION.fetch_add(1, Ordering::Release);
    Ok(s)
}

pub fn close(store: Store) -> Result<(), Refused> {
    let removed = transact(|t| {
        if let Some(s) = t.stores.get(&store.0)
            && s.shown.iter().any(|&c| c > 0)
        {
            return Err(Refused::Stores);
        }
        Ok(t.stores.remove(&store.0))
    })?;
    drop(removed);
    STORE_GENERATION.fetch_add(1, Ordering::Release);
    Ok(())
}

pub fn window(store: Store) -> Option<usize> {
    transact(|t| t.stores.get(&store.0)?.window.first().map(|slot| slot.at))
}

pub fn showing(store: Store, offset: u64, len: usize) -> Result<Vec<Range<usize>>, Refused> {
    let end = offset.saturating_add(len as u64);
    transact(|t| {
        if !t.stores.contains_key(&store.0) {
            return Err(Refused::Gone);
        }
        let mut out = Vec::new();
        for entry in t.reservations.values() {
            for (&run_start, run) in &entry.runs {
                if let Source::Store {
                    store: s,
                    offset: run_off,
                } = run.source
                    && s == store
                {
                    let run_len = (run.end - run_start) as u64;
                    let run_end = run_off.saturating_add(run_len);
                    let lo = run_off.max(offset);
                    let hi = run_end.min(end);
                    if lo < hi {
                        let va_lo = run_start + (lo - run_off) as usize;
                        let va_hi = run_start + (hi - run_off) as usize;
                        out.push(va_lo..va_hi);
                    }
                }
            }
        }
        Ok(out)
    })
}

pub fn shown_bytes(store: Store) -> usize {
    transact(|t| {
        t.stores
            .get(&store.0)
            .map_or(0, |s| s.shown.iter().sum())
    })
}

pub fn page_back(store: Store, page: usize, offset: u64) -> Result<(), Refused> {
    transact(|t| {
        let Some(s) = t.stores.get_mut(&store.0) else {
            return Err(Refused::Gone);
        };
        if page >= s.pages.offsets.len() {
            return Err(Refused::Asked);
        }
        if let Some(slot) = s.window.get_mut(page) {
            if slot.mapped {
                return if s.pages.offsets[page] == Some(offset) { Ok(()) } else { Err(Refused::Taken) };
            }
            replace_view(s.pages.fd, slot.at, offset, slot.len, Access::ReadWrite)?;
            slot.mapped = true;
        }
        s.pages.offsets[page] = Some(offset);
        Ok(())
    })
}

pub fn page_gone(store: Store, page: usize) -> Result<(), Refused> {
    transact(|t| {
        let Some(s) = t.stores.get_mut(&store.0) else {
            return Err(Refused::Gone);
        };
        if page >= s.pages.offsets.len() {
            return Err(Refused::Asked);
        }
        if s.shown[page] != 0 {
            return Err(Refused::Stores);
        }
        if let Some(slot) = s.window.get_mut(page) && slot.mapped {
            preserve_view(slot.at)?;
            slot.mapped = false;
        }
        s.pages.offsets[page] = None;
        Ok(())
    })
}

pub fn map(at: usize, len: usize, store: Store, offset: u64, access: Access) -> Result<(), Refused> {
    map_inner(at, len, store, offset, access, true)
}

pub fn map_unpublished(
    at: usize,
    len: usize,
    store: Store,
    offset: u64,
    access: Access,
) -> Result<(), Refused> {
    map_inner(at, len, store, offset, access, false)
}

fn view_region(at: usize) -> Result<winapi::MEMORY_BASIC_INFORMATION, Refused> {
    let mut info = winapi::MEMORY_BASIC_INFORMATION::default();
    // SAFETY: VirtualQuery inspects the address without dereferencing it.
    if unsafe { winapi::VirtualQuery(at as *const c_void, &mut info, size_of::<winapi::MEMORY_BASIC_INFORMATION>()) } == 0 {
        return Err(Refused::kernel());
    }
    Ok(info)
}

// Restoring a private replacement requires its exact allocation size.
// A remaining placeholder needs a split only for a subrange.
fn prepare_view(at: usize, len: usize) -> Result<(), Refused> {
    let info = view_region(at)?;
    if info.RegionSize < len {
        return Err(Refused::Shape);
    }
    let exact = info.AllocationBase as usize == at && info.RegionSize == len;
    match info.State {
        winapi::MEM_RESERVE if exact => Ok(()),
        winapi::MEM_RESERVE => preserve_placeholder(at, len),
        winapi::MEM_COMMIT if exact && info.Type == winapi::MEM_PRIVATE
            && view_region(at + len)?.AllocationBase != info.AllocationBase => preserve_placeholder(at, len),
        _ => Err(Refused::Taken),
    }
}

fn map_inner(
    at: usize,
    len: usize,
    store: Store,
    offset: u64,
    access: Access,
    published: bool,
) -> Result<(), Refused> {
    if len == 0 || at % ALLOC_GRANULARITY != 0 || len % ALLOC_GRANULARITY != 0 {
        return Err(Refused::Asked);
    }
    let end = at.checked_add(len).ok_or(Refused::Asked)?;
    transact(|t| {
        let Some((&base, entry)) = t.reservations.range(..=at).next_back() else {
            return Err(Refused::NotReserved);
        };
        if end > entry.end {
            return Err(Refused::NotReserved);
        }
        let Some(s) = t.stores.get_mut(&store.0) else {
            return Err(Refused::Gone);
        };
        if !entry.uses_placeholder || offset.checked_add(len as u64).is_none_or(|n| n > s.pages.bytes as u64) {
            return Err(Refused::Shape);
        }
        let mut views = Vec::new();
        let mut done = 0;
        while done < len {
            let from = offset as usize + done;
            let (page, within) = (from / s.pages.grain, from % s.pages.grain);
            let n = (s.pages.grain - within).min(len - done);
            let off = s.pages.offsets[page].ok_or(Refused::Gone)?;
            let file_offset = off.checked_add(within as u64).ok_or(Refused::Asked)?;
            views.push((at + done, page, file_offset, n));
            done += n;
        }
        let fresh = at == base && entry.runs.len() == 1 && entry.runs[&base].state == State::Reserved;
        for (i, &(dst, _, off, n)) in views.iter().enumerate() {
            if let Err(why) = prepare_view(dst, n)
                .and_then(|()| replace_view(s.pages.fd, dst, off, n, access))
            {
                for &(made, ..) in &views[..i] {
                    preserve_view(made)?;
                }
                if fresh {
                    // Allow one private commit over the original span on fallback.
                    join_placeholders(base, entry.end - base)?;
                }
                return Err(why);
            }
        }
        for &(_, page, _, n) in &views {
            s.shown[page] += n;
        }
        t.set_run(
            base,
            at,
            end,
            Run {
                end,
                state: State::Committed,
                access,
                source: Source::Store { store, offset },
                method: dirty::Method::Faults,
                published,
            },
        );
        STORE_GENERATION.fetch_add(1, Ordering::Release);
        Ok(())
    })
}

pub fn publish(at: usize, len: usize) -> Result<(), Refused> {
    let end = at.checked_add(len).ok_or(Refused::Asked)?;
    transact(|t| {
        if let Some((&base, entry)) = t.reservations.range(..=at).next_back()
            && end <= entry.end
            && let Some((_, &run)) = entry.runs.range(..=at).next_back()
        {
            t.set_run(base, at, end, Run { published: true, ..run });
        }
        Ok(())
    })
}

pub fn unmap(at: usize, len: usize) -> Result<(), Refused> {
    let end = at.checked_add(len).ok_or(Refused::Asked)?;
    transact(|t| {
        let Some((&base, entry)) = t.reservations.range(..=at).next_back() else {
            return Err(Refused::NotReserved);
        };
        if end > entry.end {
            return Err(Refused::NotReserved);
        }
        // One logical range may span multiple section views. Validate all
        // boundaries before touching any of them, then account for each one.
        let mut views = Vec::new();
        let first = entry.runs.range(..=at).next_back().map_or(at, |(&k, _)| k);
        for (&start, run) in entry.runs.range(first..end) {
            let Source::Store { store, offset } = run.source else { continue };
            if run.end <= at {
                continue;
            }
            let s = t.stores.get(&store.0).ok_or(Refused::Gone)?;
            let mut dst = at.max(start);
            let stop = end.min(run.end);
            while dst < stop {
                let info = view_region(dst)?;
                if info.Type != winapi::MEM_MAPPED || info.AllocationBase as usize != dst {
                    return Err(Refused::Shape);
                }
                // The write watch changes protection per page. VirtualQuery
                // splits a single section view at each protection change.
                let from = offset as usize + (dst - start);
                let limit = (stop - dst).min(s.pages.grain - from % s.pages.grain);
                let mut n = info.RegionSize;
                loop {
                    if n == 0 || n > limit {
                        return Err(Refused::Shape);
                    }
                    let next = view_region(dst + n)?;
                    if next.AllocationBase != info.AllocationBase {
                        break;
                    }
                    if next.RegionSize == 0 || next.Type != winapi::MEM_MAPPED {
                        return Err(Refused::Shape);
                    }
                    n = n.checked_add(next.RegionSize).ok_or(Refused::Shape)?;
                }
                views.push((dst, n, store, from / s.pages.grain));
                dst += n;
            }
        }
        // Include the unused alignment tail of a fresh graphics allocation.
        // Future fallback commits or remaps can then cover the entire span.
        let padded = base == at && entry.end > end
            && entry.runs.get(&end).is_some_and(|r| r.end == entry.end && r.state == State::Reserved);
        let coalesce = (views.len() > 1 || padded) && views.iter().map(|v| v.1).sum::<usize>() == len;
        let span = if padded { entry.end - at } else { len };
        for (dst, n, store, page) in views {
            let s = t.stores.get_mut(&store.0).ok_or(Refused::Gone)?;
            let shown = s.shown.get_mut(page).ok_or(Refused::Shape)?;
            let remaining = shown.checked_sub(n).ok_or(Refused::Shape)?;
            preserve_view(dst)?;
            *shown = remaining;
            t.set_run(base, dst, dst + n, Run {
                end: dst + n,
                state: State::Reserved,
                access: Access::None,
                source: Source::Nothing,
                method: dirty::Method::Faults,
                published: true,
            });
        }
        if coalesce && let Err(error) = join_placeholders(at, span) {
            tracing::warn!(%error, "cannot coalesce unmapped section views");
        }
        STORE_GENERATION.fetch_add(1, Ordering::Release);
        Ok(())
    })
}

pub struct Pin {
    ranges: Vec<Range<usize>>,
}

impl Drop for Pin {
    fn drop(&mut self) {
        transact(|t| {
            for r in &self.ranges {
                if let Some(c) = t.pins.get_mut(&r.start) {
                    *c = c.saturating_sub(1);
                    if *c == 0 {
                        t.pins.remove(&r.start);
                    }
                }
            }
        });
    }
}

pub struct Claim {
    _ranges: Vec<Range<usize>>,
}

pub fn pin(at: usize, len: usize, _access: Access) -> Result<Pin, Refused> {
    let end = at.checked_add(len).ok_or(Refused::Asked)?;
    transact(|t| {
        *t.pins.entry(at).or_insert(0) += 1;
    });
    Ok(Pin {
        ranges: vec![at..end],
    })
}

pub fn claim(ranges: &[Range<usize>]) -> Claim {
    Claim {
        _ranges: ranges.to_vec(),
    }
}

// ============================================================================
// read, own, host
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unmapped {
    pub at: usize,
    pub len: usize,
}

impl fmt::Display for Unmapped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unmapped memory at {:#x} ({} bytes)", self.at, self.len)
    }
}

impl std::error::Error for Unmapped {}

pub fn read(at: usize, out: &mut [u8]) -> Result<(), Unmapped> {
    if crate::fault::read(at, out) {
        Ok(())
    } else {
        Err(Unmapped { at, len: out.len() })
    }
}

pub fn read_slots32(at: usize, offsets: &[u32], out: &mut [u8]) -> Result<(), Unmapped> {
    if crate::fault::read_slots32(at, offsets, out) {
        Ok(())
    } else {
        Err(Unmapped { at, len: out.len() })
    }
}

pub fn read_words(at: usize, out: &mut [u64]) -> Result<(), Unmapped> {
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u8>(), size_of_val(out))
    };
    read(at, bytes)
}

pub(crate) fn title(at: usize, len: usize) -> bool {
    let Some(end) = at.checked_add(len) else {
        return false;
    };
    at >= SPACE.start && end <= SPACE.end
}

pub fn readable(at: usize, len: usize) -> bool {
    let Some(end) = at.checked_add(len) else { return false };
    let mut cursor = at;
    while cursor < end {
        let Ok(info) = view_region(cursor) else { return false };
        if info.State != winapi::MEM_COMMIT || info.Protect & (winapi::PAGE_NOACCESS | winapi::PAGE_GUARD) != 0 {
            return false;
        }
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= cursor {
            return false;
        }
        cursor = next;
    }
    true
}

pub fn shown(at: usize, len: usize) -> bool {
    let Some(end) = at.checked_add(len) else {
        return false;
    };
    transact(|t| {
        let over = t.over(at..end);
        !over.is_empty() && over.iter().all(|r| r.source.shown())
    })
}

pub fn shown_runs() -> Vec<Range<usize>> {
    transact(|t| {
        let mut out = Vec::new();
        for entry in t.reservations.values() {
            for (&s, r) in &entry.runs {
                if r.source.shown() && r.published {
                    out.push(s..r.end);
                }
            }
        }
        out
    })
}

pub fn shown_any(at: usize, len: usize) -> bool {
    let Some(end) = at.checked_add(len) else {
        return false;
    };
    transact(|t| t.over(at..end).iter().any(|r| r.source.shown()))
}

pub fn copy_from(at: usize, into: &mut [u8]) -> usize {
    if let Ok(n) = crate::sys::read_own(at, into) {
        return n;
    }
    if crate::fault::read(at, into) {
        into.len()
    } else {
        0
    }
}

/// # Safety
/// Destination bytes must not alias live Rust references.
pub unsafe fn copy_to(at: usize, bytes: &[u8]) -> usize {
    if unsafe { crate::fault::write(at, bytes) } {
        bytes.len()
    } else {
        0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRun {
    pub image: Range<usize>,
    pub run: Range<usize>,
    pub access: Access,
}

pub fn host_run(at: usize) -> Option<HostRun> {
    let mut mbi = winapi::MEMORY_BASIC_INFORMATION::default();
    // SAFETY: valid out-pointer.
    if unsafe {
        winapi::VirtualQuery(
            at as *const c_void,
            &mut mbi,
            size_of::<winapi::MEMORY_BASIC_INFORMATION>(),
        )
    } == 0
    {
        return None;
    }
    if mbi.State != winapi::MEM_COMMIT || mbi.Type != winapi::MEM_IMAGE {
        return None;
    }
    let start = at & !(PAGE - 1);
    let end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
    let img_base = mbi.AllocationBase as usize;
    Some(HostRun {
        image: img_base..end,
        run: start..end,
        access: Access::from_win(mbi.Protect),
    })
}

pub fn next_host_segment(at: usize) -> Option<usize> {
    let mut cur = at;
    for _ in 0..4096 {
        let mut mbi = winapi::MEMORY_BASIC_INFORMATION::default();
        if unsafe {
            winapi::VirtualQuery(
                cur as *const c_void,
                &mut mbi,
                size_of::<winapi::MEMORY_BASIC_INFORMATION>(),
            )
        } == 0
        {
            return None;
        }
        if mbi.State == winapi::MEM_COMMIT && mbi.Type == winapi::MEM_IMAGE {
            return Some(mbi.BaseAddress as usize);
        }
        let next = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if next <= cur {
            return None;
        }
        cur = next;
    }
    None
}

pub fn protect_host(at: usize, len: usize, access: Access) -> Result<Access, Refused> {
    protect(at, len, access)
}

// ============================================================================
// Hybrid dirty-page tracker (VEH PAGE_READONLY atomic bitmap)
// ============================================================================

pub mod dirty {
    use super::*;
    use crate::fault::{self, Order};
    use crate::winapi::{CONTEXT, EXCEPTION_ACCESS_VIOLATION, EXCEPTION_RECORD};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Faults {
        Afforded,
        NotAfforded,
        Every,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Method {
        Kernel,
        Faults,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Refusal {
        Asked,
        NotWatched,
        Kernel(i32),
        Router(String),
        NotAfforded { at: usize },
        Watched(Faults),
    }

    impl fmt::Display for Refusal {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Refusal::Asked => write!(f, "not a range of whole pages in one reservation"),
                Refusal::NotWatched => write!(f, "no watched reservation holds the range"),
                Refusal::Kernel(e) => write!(f, "{}", io::Error::from_raw_os_error(*e)),
                Refusal::Router(s) => write!(f, "the fault router: {s}"),
                Refusal::NotAfforded { at } => write!(f, "{at:#x} requires write-fault watching"),
                Refusal::Watched(w) => write!(f, "already watched as {w:?}"),
            }
        }
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Written {
        pub pages: Vec<usize>,
        pub stopped: usize,
        pub blind: usize,
    }

    #[derive(Debug)]
    pub enum DrainItem {
        Ok { pages: Vec<usize>, every: bool },
        Fallback,
    }

    struct WatchRegion {
        base: usize,
        end: usize,
        write_watch: bool,
        bitmap: Vec<AtomicU64>,
        // One bit per bitmap word. A zero summary skips 16 MiB of clean
        // mappings without touching any of their page bits.
        pending: Vec<AtomicU64>,
        // Only committed, logically read-write pages may be opened by the VEH.
        writable: Vec<AtomicU64>,
    }

    impl WatchRegion {
        fn mark(&self, word: usize, bits: u64) {
            if bits != 0 {
                self.bitmap[word].fetch_or(bits, Ordering::Release);
                self.pending[word / 64].fetch_or(1 << (word % 64), Ordering::Release);
            }
        }

        fn take(&self, word: usize, mask: u64) -> u64 {
            // Remove the hint first. A concurrent VEH marks the bits before
            // publishing its hint, so it can leave a redundant hint but never
            // a dirty page without one. Keep bits outside a partial drain.
            let summary = &self.pending[word / 64];
            let bit = 1 << (word % 64);
            summary.fetch_and(!bit, Ordering::AcqRel);
            let was = self.bitmap[word].fetch_and(!mask, Ordering::AcqRel);
            if was & !mask != 0 {
                summary.fetch_or(bit, Ordering::Release);
            }
            was & mask
        }

        fn next_word(&self, mut word: usize, end: usize) -> Option<usize> {
            while word < end {
                let index = word / 64;
                let set = self.pending[index].load(Ordering::Acquire) & (!0u64 << (word % 64));
                if set != 0 {
                    let next = index * 64 + set.trailing_zeros() as usize;
                    return (next < end).then_some(next);
                }
                word = (index + 1) * 64;
            }
            None
        }

        fn changed(&self, start: usize, end: usize, run: Run) {
            let lo = (start - self.base) / PAGE;
            let hi = (end - self.base) / PAGE;
            for word in lo / 64..hi.div_ceil(64) {
                let first = lo.saturating_sub(word * 64);
                let last = (hi - word * 64).min(64);
                let mask = (!0u64 << first) & (!0u64 >> (64 - last));
                if run.state == State::Committed && run.access == Access::ReadWrite {
                    self.writable[word].fetch_or(mask, Ordering::Release);
                    // The first drain must include writes made before the watch
                    // was installed, including a new view at an old address.
                    self.mark(word, mask);
                } else {
                    self.writable[word].fetch_and(!mask, Ordering::Release);
                    if run.state != State::Committed {
                        self.take(word, mask);
                    }
                }
            }
        }

        // New mappings can be gigabytes long. Group their consecutive
        // writable pages, splitting at actual Win32 view boundaries instead
        // of issuing one VirtualProtect for every 64 KiB of a large view.
        fn rearm(&self, pages: &[usize]) -> Result<(), Refusal> {
            if pages.is_empty() {
                return Ok(());
            }
            // A kernel write into a read-only buffer fails without raising
            // a user-mode fault. While an I/O guard is live, keep reporting
            // overlapping pages until a drain can see the completed write.
            let open = OPEN_RANGES.lock().unwrap_or_else(|e| e.into_inner());
            let can_arm = |page: usize| {
                let index = (page - self.base) / PAGE;
                let bit = 1 << (index % 64);
                if self.writable[index / 64].load(Ordering::Acquire) & bit == 0 {
                    return false;
                }
                if open.iter().any(|range| range.contains(&page)) {
                    self.mark(index / 64, bit);
                    return false;
                }
                true
            };
            let mut i = 0;
            while i < pages.len() {
                let mut at = pages[i];
                i += 1;
                if !can_arm(at) {
                    continue;
                }
                let mut end = at + PAGE;
                while i < pages.len() && pages[i] == end && can_arm(end) {
                    end += PAGE;
                    i += 1;
                }
                while at < end {
                    let mut stop = end;
                    if at / ALLOC_GRANULARITY != (end - 1) / ALLOC_GRANULARITY {
                        let info = view_region(at).map_err(|_| Refusal::NotWatched)?;
                        stop = end.min(info.BaseAddress as usize + info.RegionSize);
                        if stop <= at || info.State != winapi::MEM_COMMIT {
                            return Err(Refusal::NotWatched);
                        }
                    }
                    let mut old = 0;
                    // SAFETY: contiguous committed writable pages in one view.
                    if unsafe { winapi::VirtualProtect(at as *mut c_void, stop - at, winapi::PAGE_READONLY, &mut old) } == 0 {
                        return Err(Refusal::Kernel(io::Error::last_os_error().raw_os_error().unwrap_or(0)));
                    }
                    at = stop;
                }
            }
            Ok(())
        }

        // Section views can be adjacent but VirtualProtect may not span two
        // views. A 64 KiB allocation-granularity block lies within one view.
        fn protect_bits(&self, word: usize, mut bits: u64, protection: u32) -> Result<(), Refusal> {
            bits &= self.writable[word].load(Ordering::Acquire);
            if bits != 0 && protection == winapi::PAGE_READONLY {
                // ResetWriteWatch must honour the same I/O guards as a feed drain.
                let mut pages = [0usize; 64];
                let count = bits.count_ones() as usize;
                for page in &mut pages[..count] {
                    *page = self.base + (word * 64 + bits.trailing_zeros() as usize) * PAGE;
                    bits &= bits - 1;
                }
                return self.rearm(&pages[..count]);
            }
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let at = self.base + (word * 64 + bit) * PAGE;
                let left = (ALLOC_GRANULARITY - at % ALLOC_GRANULARITY) / PAGE;
                let count = ((bits >> bit).trailing_ones() as usize).min(left);
                let mut old = 0;
                // SAFETY: only the committed writable pages in this view.
                if unsafe { winapi::VirtualProtect(at as *mut c_void, count * PAGE, protection, &mut old) } == 0 {
                    return Err(Refusal::Kernel(io::Error::last_os_error().raw_os_error().unwrap_or(0)));
                }
                bits &= !(((1u64 << count) - 1) << bit);
            }
            Ok(())
        }
    }

    pub(super) fn changed(base: usize, start: usize, end: usize, run: Run) {
        let g = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reg) = g.iter().find(|reg| reg.base == base) {
            reg.changed(start, end, run);
        }
    }

    static WATCHES: Mutex<Vec<std::sync::Arc<WatchRegion>>> = Mutex::new(Vec::new());
    /// Keeps removed regions alive so lock-free VEH readers of `FAST_SLOTS` never dereference freed memory.
    static RETIRED: Mutex<Vec<std::sync::Arc<WatchRegion>>> = Mutex::new(Vec::new());
    static WATCH_COUNT: AtomicU64 = AtomicU64::new(0);
    static FAULTS_TAKEN: AtomicU64 = AtomicU64::new(0);
    static INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();
    static UNPROTECTED: AtomicBool = AtomicBool::new(false);

    // Only scan slots that have been used. Each graphics pool can own a watch.
    const MAX_FAST: usize = 4096;
    static USED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static FAST_SLOTS: [std::sync::atomic::AtomicUsize; MAX_FAST] =
        [const { std::sync::atomic::AtomicUsize::new(0) }; MAX_FAST];

    unsafe fn on_write_fault(code: u32, record: &EXCEPTION_RECORD, _ctx: &mut CONTEXT) -> bool {
        if code != EXCEPTION_ACCESS_VIOLATION
            || record.NumberParameters < 2
            || record.ExceptionInformation[0] != 1
        {
            return false;
        }
        let addr = record.ExceptionInformation[1];
        let page = addr & !(PAGE - 1);
        for slot in &FAST_SLOTS[..USED.load(Ordering::Acquire)] {
            let ptr = slot.load(Ordering::Acquire);
            if ptr == 0 {
                continue;
            }
            // SAFETY: region stays pinned in `WATCHES` or `RETIRED` for process lifetime.
            let reg = unsafe { &*(ptr as *const WatchRegion) };
            if !reg.write_watch && page >= reg.base && page < reg.end {
                let idx = (page - reg.base) / PAGE;
                let bit = 1u64 << (idx % 64);
                if reg.writable[idx / 64].load(Ordering::Acquire) & bit == 0 {
                    return false;
                }
                let mut old = 0u32;
                // SAFETY: the page was writable before we armed the watch.
                if unsafe { winapi::VirtualProtect(page as *mut c_void, PAGE, winapi::PAGE_READWRITE, &mut old) } == 0 {
                    return false;
                }
                reg.mark(idx / 64, bit);
                FAULTS_TAKEN.fetch_add(1, Ordering::Relaxed);
                return true;
            }
        }
        false
    }

    fn ensure_installed() -> Result<(), String> {
        INSTALLED
            .get_or_init(|| fault::register(Order::Dirty, &[EXCEPTION_ACCESS_VIOLATION], on_write_fault))
            .clone()
    }

    pub fn forget_range(base: usize, end: usize) {
        let mut g = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
        for slot in &FAST_SLOTS[..USED.load(Ordering::Acquire)] {
            let ptr = slot.load(Ordering::Acquire);
            if ptr != 0 {
                // SAFETY: region is pinned in `WATCHES`/`RETIRED`.
                let reg = unsafe { &*(ptr as *const WatchRegion) };
                if reg.base == base && reg.end == end {
                    slot.store(0, Ordering::Release);
                }
            }
        }
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < g.len() {
            if g[i].base == base && g[i].end == end {
                retired.push(g.remove(i));
                WATCH_COUNT.fetch_add(1, Ordering::Release);
            } else {
                i += 1;
            }
        }
    }

    pub fn watch(base: usize, faults: Faults) -> Result<(), Refusal> {
        transact(|t| {
            let entry = t.reservations.get_mut(&base).ok_or(Refusal::NotWatched)?;
            if let Some(existing) = entry.watched {
                return if existing == faults { Ok(()) } else { Err(Refusal::Watched(existing)) };
            }
            let write_watch = entry.write_watch;
            if !write_watch {
                ensure_installed().map_err(Refusal::Router)?;
            }
            let mut g = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
            let words = if write_watch { 0 } else { (entry.end - base).div_ceil(PAGE * 64) };
            let reg = std::sync::Arc::new(WatchRegion {
                base,
                end: entry.end,
                write_watch,
                bitmap: (0..words).map(|_| AtomicU64::new(0)).collect(),
                pending: (0..words.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
                writable: (0..words).map(|_| AtomicU64::new(0)).collect(),
            });
            if !write_watch {
                let slot = FAST_SLOTS.iter().position(|s| s.load(Ordering::Acquire) == 0)
                    .ok_or(Refusal::NotAfforded { at: base })?;
                for (&start, &run) in &entry.runs {
                    if run.state == State::Committed {
                        reg.changed(start, run.end, run);
                    }
                }
                FAST_SLOTS[slot].store(std::sync::Arc::as_ptr(&reg) as usize, Ordering::Release);
                USED.fetch_max(slot + 1, Ordering::Release);
            }
            // The feed consumes pages in ascending VA order even if the
            // reservations were watched or recycled in a different order.
            let pos = g.partition_point(|r| r.base < base);
            g.insert(pos, reg);
            entry.watched = Some(faults);
            WATCH_COUNT.fetch_add(1, Ordering::Release);
            Ok(())
        })
    }

    pub fn method(at: usize) -> Option<Method> {
        let info = query(at)?;
        (info.state == State::Committed).then_some(info.method)
    }

    pub fn drain_many(
        requests: &[(usize, usize)],
        accept: impl Fn(usize, u64) -> bool,
    ) -> Vec<DrainItem> {
        if requests.is_empty() {
            return Vec::new();
        }
        // Validate the entire run before consuming any bits. The feed uses
        // Fallback to install new watches and to leave title-owned ones alone.
        transact(|table| requests.iter().map(|&(at, end)| {
            if at >= end || at % PAGE != 0 || end % PAGE != 0 {
                return DrainItem::Fallback;
            }
            let mut cur = at;
            while cur < end {
                let Some((&base, entry)) = table.reservations.range(..=cur).next_back() else {
                    return DrainItem::Fallback;
                };
                if entry.end <= cur || entry.watched != Some(Faults::Every) || !accept(base, entry.shell) {
                    return DrainItem::Fallback;
                }
                cur = entry.end;
            }
            match drain(at, end - at) {
                Ok((w, every)) => DrainItem::Ok { pages: w.pages, every },
                Err(_) => DrainItem::Fallback,
            }
        }).collect())
    }

    pub fn written(at: usize, len: usize, do_reset: bool, max: usize) -> Result<Written, Refusal> {
        if len == 0 {
            return Err(Refusal::Asked);
        }
        let start = at & !(PAGE - 1);
        let end = at.saturating_add(len).next_multiple_of(PAGE);
        let g = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Written::default();
        let mut covered = 0;
        let first = g.partition_point(|r| r.end <= start);
        for reg in g[first..].iter().take_while(|r| r.base < end) {
            let r_start = start.max(reg.base);
            let r_end = end.min(reg.end);
            covered += r_end - r_start;
            if reg.write_watch {
                let mut cur = r_start;
                let flags = if do_reset {
                    winapi::WRITE_WATCH_FLAG_RESET
                } else {
                    0
                };
                let mut addrs = [std::ptr::null_mut(); 512];
                while cur < r_end {
                    let rem_pages = (r_end - cur) / PAGE;
                    let want = if max != 0 {
                        let left = max.saturating_sub(out.pages.len());
                        if left == 0 {
                            out.stopped = cur;
                            return Ok(out);
                        }
                        left.min(addrs.len()).min(rem_pages)
                    } else {
                        addrs.len().min(rem_pages)
                    };
                    let mut count = want;
                    let mut gran = 0u32;
                    // SAFETY: queries kernel hardware PTE dirty bits with zero page faults.
                    let rc = unsafe {
                        winapi::GetWriteWatch(
                            flags,
                            cur as *mut c_void,
                            rem_pages * PAGE,
                            addrs.as_mut_ptr(),
                            &mut count,
                            &mut gran,
                        )
                    };
                    if rc != 0 {
                        return Err(Refusal::Kernel(rc as i32));
                    }
                    if count == 0 {
                        break;
                    }
                    let mut last_va = cur;
                    for &ptr in &addrs[..count] {
                        let va = ptr as usize;
                        out.pages.push(va);
                        if va >= last_va {
                            last_va = va;
                        }
                    }
                    if count < want {
                        break;
                    }
                    cur = last_va.saturating_add(PAGE);
                }
                continue;
            }

            let first_page = out.pages.len();
            let lo = (r_start - reg.base) / PAGE;
            let hi = (r_end - reg.base) / PAGE;
            let mut next = lo / 64;
            while let Some(w_idx) = reg.next_word(next, hi.div_ceil(64)) {
                let first_bit = lo.saturating_sub(w_idx * 64);
                let last_bit = (hi - w_idx * 64).min(64);
                let mask = (!0u64 << first_bit) & (!0u64 >> (64 - last_bit));
                let mut bits = if do_reset {
                    reg.take(w_idx, mask)
                } else {
                    reg.bitmap[w_idx].load(Ordering::Acquire) & mask
                };
                while bits != 0 && (max == 0 || out.pages.len() < max) {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    out.pages.push(reg.base + (w_idx * 64 + bit) * PAGE);
                }
                if bits != 0 {
                    if do_reset {
                        reg.mark(w_idx, bits);
                    }
                    out.stopped = reg.base + (w_idx * 64 + bits.trailing_zeros() as usize) * PAGE;
                    break;
                }
                next = w_idx + 1;
            }
            if do_reset && let Err(why) = reg.rearm(&out.pages[first_page..]) {
                for &page in &out.pages[first_page..] {
                    let index = (page - reg.base) / PAGE;
                    reg.mark(index / 64, 1 << (index % 64));
                }
                return Err(why);
            }
            if out.stopped != 0 {
                return Ok(out);
            }
        }
        if covered != end - start {
            return Err(Refusal::NotWatched);
        }
        Ok(out)
    }

    pub fn drain(at: usize, len: usize) -> Result<(Written, bool), Refusal> {
        Ok((written(at, len, true, 0)?, true))
    }

    pub fn maybe_written(at: usize, len: usize) -> bool {
        // Called for every cached view before every submission. Do not
        // allocate a page list or reset bits merely to decide whether to drain.
        let Some(end) = at.checked_add(len) else { return true };
        let g = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
        let mut cursor = at;
        for reg in &g[g.partition_point(|r| r.end <= at)..] {
            if cursor >= end {
                break;
            }
            if reg.base > cursor || reg.write_watch {
                return true;
            }
            let lo = (cursor - reg.base) / PAGE;
            cursor = reg.end.min(end);
            let hi = (cursor - reg.base).div_ceil(PAGE);
            let mut next = lo / 64;
            while let Some(word) = reg.next_word(next, hi.div_ceil(64)) {
                let first = lo.saturating_sub(word * 64);
                let last = (hi - word * 64).min(64);
                let mask = (!0u64 << first) & (!0u64 >> (64 - last));
                if reg.bitmap[word].load(Ordering::Acquire) & mask != 0 {
                    return true;
                }
                next = word + 1;
            }
        }
        cursor != end
    }

    pub fn watches() -> u64 {
        WATCH_COUNT.load(Ordering::Acquire)
    }

    pub fn faults_taken() -> u64 {
        FAULTS_TAKEN.load(Ordering::Relaxed)
    }

    pub fn reset(at: usize, len: usize) -> Result<(), Refusal> {
        let start = at & !(PAGE - 1);
        let end = at.saturating_add(len).next_multiple_of(PAGE);
        let g = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
        for reg in g.iter() {
            if reg.end <= start || reg.base >= end {
                continue;
            }
            let r_start = start.max(reg.base);
            let r_end = end.min(reg.end);
            if reg.write_watch {
                // SAFETY: resets hardware dirty tracking bits without changing page protections.
                unsafe {
                    winapi::ResetWriteWatch(r_start as *mut c_void, r_end - r_start);
                }
                continue;
            }
            let lo = (r_start - reg.base) / PAGE;
            let hi = (r_end - reg.base) / PAGE;
            let mut w_idx = lo / 64;
            let w_end = hi.div_ceil(64);
            while w_idx < w_end {
                let first_bit = if w_idx == lo / 64 { lo % 64 } else { 0 };
                let last_bit = if w_idx + 1 == w_end {
                    let rem = hi % 64;
                    if rem == 0 { 64 } else { rem }
                } else {
                    64
                };
                let mask = (!0u64 << first_bit)
                    & if last_bit == 64 {
                        !0u64
                    } else {
                        (1u64 << last_bit) - 1
                    };
                let pending = reg.take(w_idx, mask);
                if let Err(why) = reg.protect_bits(w_idx, pending, winapi::PAGE_READONLY) {
                    reg.mark(w_idx, pending);
                    return Err(why);
                }
                w_idx += 1;
            }
        }
        Ok(())
    }

    // Order: WATCHES, then OPEN_RANGES. Do not hold either across I/O.
    // Track each writer separately, even when two buffers share a page or
    // a watch is installed only after the system call has started.
    static OPEN_RANGES: Mutex<Vec<Range<usize>>> = Mutex::new(Vec::new());

    #[must_use = "hold the guard until the system call has finished writing"]
    pub struct Opened(Option<Range<usize>>);

    impl Drop for Opened {
        fn drop(&mut self) {
            let Some(range) = &self.0 else { return };
            let mut open = OPEN_RANGES.lock().unwrap_or_else(|e| e.into_inner());
            let pos = open.iter().position(|r| r == range).expect("registered I/O buffer");
            open.swap_remove(pos);
        }
    }

    pub fn open(at: usize, len: usize) -> Opened {
        let start = at & !(PAGE - 1);
        let Some(end) = at.checked_add(len).and_then(|n| n.checked_next_multiple_of(PAGE)) else {
            return Opened(None);
        };
        if len == 0 {
            return Opened(None);
        }
        let g = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
        OPEN_RANGES.lock().unwrap_or_else(|e| e.into_inner()).push(start..end);
        let guard = Opened(Some(start..end));
        let first = g.partition_point(|r| r.end <= start);
        for reg in g[first..].iter().take_while(|r| r.base < end) {
            if reg.write_watch {
                continue;
            }
            let lo = (start.max(reg.base) - reg.base) / PAGE;
            let hi = (end.min(reg.end) - reg.base) / PAGE;
            let mut w_idx = lo / 64;
            let w_end = hi.div_ceil(64);
            while w_idx < w_end {
                let first_bit = if w_idx == lo / 64 { lo % 64 } else { 0 };
                let last_bit = if w_idx + 1 == w_end {
                    let rem = hi % 64;
                    if rem == 0 { 64 } else { rem }
                } else {
                    64
                };
                let mask = (!0u64 << first_bit)
                    & if last_bit == 64 {
                        !0u64
                    } else {
                        (1u64 << last_bit) - 1
                    };
                let mask = mask & reg.writable[w_idx].load(Ordering::Acquire);
                let _ = reg.protect_bits(w_idx, mask, winapi::PAGE_READWRITE);
                reg.mark(w_idx, mask);
                w_idx += 1;
            }
        }
        guard
    }

    // Table::set_run already marks the new view in the mapping transaction.
    pub fn remapped(_at: usize, _len: usize) {}

    pub fn unprotected() -> bool {
        UNPROTECTED.load(Ordering::Relaxed)
    }

    pub fn unprotected_why() -> Option<&'static str> {
        None
    }
}
