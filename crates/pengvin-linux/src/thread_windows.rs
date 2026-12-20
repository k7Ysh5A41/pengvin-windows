//! Windows thread registry, spawning, scheduling, and lightweight unwind/collect modules.

pub mod collect {
    use std::time::Duration;

    #[derive(Clone, Debug, Default)]
    pub struct Frame {
        pub ip: usize,
        pub sp: usize,
    }

    #[derive(Clone, Debug, Default)]
    pub struct Snapshot {
        pub tid: u32,
        pub name: String,
        pub frames: Vec<Frame>,
        pub state: String,
    }

    pub fn install() -> Result<(), String> {
        Ok(())
    }

    pub fn collect(_tids: &[u32], _timeout: Duration) -> Vec<Snapshot> {
        Vec::new()
    }

    pub fn report(reason: Option<&str>) -> String {
        reason
            .map(|r| format!("{r}: thread stack collection uses Windows ETW/WER\n"))
            .unwrap_or_default()
    }
}

pub mod unwind {
    use std::sync::OnceLock;

    use crate::winapi;

    pub const RSP: usize = 4;
    pub const RBP: usize = 5;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Registers {
        pub gpr: [u64; 16],
        pub rip: u64,
    }

    impl Registers {
        #[inline]
        pub fn rsp(&self) -> u64 {
            self.gpr[RSP]
        }
    }

    pub trait Stack {
        fn read(&self, at: u64) -> Option<u64>;
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Step {
        Stepped,
        NotMine,
        End(&'static str),
    }

    pub struct Foreign {
        pub step: fn(&mut Registers, &dyn Stack) -> Step,
        pub name: fn(u64) -> Option<String>,
    }

    static FOREIGN: OnceLock<&'static Foreign> = OnceLock::new();

    pub fn set_foreign(foreign: &'static Foreign) {
        let _ = FOREIGN.set(foreign);
    }

    pub fn foreign() -> Option<&'static Foreign> {
        FOREIGN.get().copied()
    }

    pub fn capture(skip: u32, out: &mut [usize]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let max = out.len().min(62) as u32;
        // SAFETY: `out` is writable for `max` pointer slots.
        let n = unsafe {
            winapi::CaptureStackBackTrace(skip, max, out.as_mut_ptr().cast(), std::ptr::null_mut())
        };
        n as usize
    }
}

use std::cell::RefCell;
use std::ffi::CString;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence,
};
use std::time::Duration;

use crate::{clock, sys};

pub const NAME_MAX: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Title { priority: i32 },
    TitleRecording,
    Present,
    Audio,
    Io,
    Compile,
    Background,
}

impl Class {
    fn code(self) -> (u8, i32) {
        match self {
            Class::Title { priority } => (0, priority),
            Class::TitleRecording => (1, 0),
            Class::Present => (2, 0),
            Class::Audio => (3, 0),
            Class::Io => (4, 0),
            Class::Compile => (5, 0),
            Class::Background => (6, 0),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Class::Title { .. } => "title",
            Class::TitleRecording => "title-recording",
            Class::Present => "present",
            Class::Audio => "audio",
            Class::Io => "io",
            Class::Compile => "compile",
            Class::Background => "background",
        }
    }

    fn from_code(code: u8, priority: i32) -> Option<Class> {
        Some(match code {
            0 => Class::Title { priority },
            1 => Class::TitleRecording,
            2 => Class::Present,
            3 => Class::Audio,
            4 => Class::Io,
            5 => Class::Compile,
            6 => Class::Background,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub tid: u32,
    pub class: Class,
    name: [u8; NAME_MAX],
    name_len: u8,
    pub stack_low: usize,
    pub stack_high: usize,
    pub start_ns: u64,
}

impl Info {
    pub fn name(&self) -> &str {
        std::str::from_utf8(&self.name[..usize::from(self.name_len)]).unwrap_or("?")
    }

    pub fn has_stack(&self) -> bool {
        self.stack_low != 0 && self.stack_high > self.stack_low
    }
}

const SLOTS: usize = 16_384;
const PROBES: usize = 64;
const RETRIES: usize = 8;
pub const NO_REGISTRATION: u64 = u64::MAX;
const WRITE_WAIT: Duration = Duration::from_millis(20);

struct Slot {
    taken: AtomicBool,
    live: AtomicBool,
    generation: AtomicU64,
    tid: AtomicU32,
    registration: AtomicU64,
    class: AtomicU8,
    priority: AtomicI32,
    name: [AtomicU8; NAME_MAX],
    name_len: AtomicU8,
    stack_low: AtomicUsize,
    stack_high: AtomicUsize,
    start_ns: AtomicU64,
}

impl Slot {
    const fn new() -> Slot {
        Slot {
            taken: AtomicBool::new(false),
            live: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            tid: AtomicU32::new(0),
            registration: AtomicU64::new(NO_REGISTRATION),
            class: AtomicU8::new(0),
            priority: AtomicI32::new(0),
            name: [const { AtomicU8::new(0) }; NAME_MAX],
            name_len: AtomicU8::new(0),
            stack_low: AtomicUsize::new(0),
            stack_high: AtomicUsize::new(0),
            start_ns: AtomicU64::new(0),
        }
    }

    fn begin_write(&self) -> Option<u64> {
        let (mut spins, mut deadline) = (0, None);
        loop {
            let even = self.generation.load(Ordering::Relaxed);
            if even & 1 == 0
                && self
                    .generation
                    .compare_exchange_weak(even, even + 1, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            {
                fence(Ordering::Release);
                return Some(even + 1);
            }
            if spins < 64 {
                spins += 1;
                std::hint::spin_loop();
                continue;
            }
            let now = clock::monotonic();
            if now >= *deadline.get_or_insert(now + WRITE_WAIT) {
                return None;
            }
            std::thread::yield_now();
        }
    }

    fn end_write(&self, odd: u64) {
        self.generation.store(odd + 1, Ordering::Release);
    }

    fn read(&self) -> Option<Info> {
        for _ in 0..RETRIES {
            let g1 = self.generation.load(Ordering::Acquire);
            if g1 & 1 != 0 || !self.live.load(Ordering::Acquire) {
                continue;
            }
            let tid = self.tid.load(Ordering::Relaxed);
            let code = self.class.load(Ordering::Relaxed);
            let prio = self.priority.load(Ordering::Relaxed);
            let name_len = self.name_len.load(Ordering::Relaxed).min(NAME_MAX as u8);
            let mut name = [0u8; NAME_MAX];
            for (dst, src) in name[..usize::from(name_len)]
                .iter_mut()
                .zip(&self.name[..usize::from(name_len)])
            {
                *dst = src.load(Ordering::Relaxed);
            }
            let stack_low = self.stack_low.load(Ordering::Relaxed);
            let stack_high = self.stack_high.load(Ordering::Relaxed);
            let start_ns = self.start_ns.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if self.generation.load(Ordering::Relaxed) == g1 && self.live.load(Ordering::Relaxed) {
                let class = Class::from_code(code, prio)?;
                return Some(Info {
                    tid,
                    class,
                    name,
                    name_len,
                    stack_low,
                    stack_high,
                    start_ns,
                });
            }
        }
        None
    }
}

static TABLE: [Slot; SLOTS] = [const { Slot::new() }; SLOTS];
static STARTED: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static CURRENT: RefCell<Option<(u64, Class, String, usize)>> = const { RefCell::new(None) };
}

fn home(tid: u32) -> usize {
    let hashed = u64::from(tid).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (hashed >> (64 - SLOTS.trailing_zeros())) as usize
}

pub use crate::sys::tid;

pub struct Registration {
    slot: usize,
    tid: u32,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(odd) = TABLE[self.slot].begin_write() {
            TABLE[self.slot].live.store(false, Ordering::Release);
            TABLE[self.slot].tid.store(0, Ordering::Release);
            TABLE[self.slot]
                .registration
                .store(NO_REGISTRATION, Ordering::Release);
            TABLE[self.slot].end_write(odd);
            LIVE.fetch_sub(1, Ordering::Relaxed);
        }
        let _ = CURRENT.try_with(|c| c.borrow_mut().take());
    }
}

pub fn register_current(class: Class, name: &str) -> Result<Registration, String> {
    let tid = sys::tid();
    let id = STARTED.fetch_add(1, Ordering::Relaxed);
    let base = home(tid);
    let mut chosen = None;
    for p in 0..PROBES {
        let idx = (base + p) % SLOTS;
        let slot = &TABLE[idx];
        if slot.tid.load(Ordering::Relaxed) == 0
            && slot
                .tid
                .compare_exchange(0, tid, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            slot.taken.store(true, Ordering::Release);
            chosen = Some(idx);
            break;
        }
    }
    let Some(idx) = chosen else {
        return Err("thread registry full".to_owned());
    };
    let slot = &TABLE[idx];
    let Some(odd) = slot.begin_write() else {
        slot.tid.store(0, Ordering::Release);
        return Err("thread registry slot busy".to_owned());
    };
    let (code, prio) = class.code();
    let bytes = name.as_bytes();
    let len = bytes.len().min(NAME_MAX);
    for i in 0..len {
        slot.name[i].store(bytes[i], Ordering::Relaxed);
    }
    slot.name_len.store(len as u8, Ordering::Relaxed);
    slot.class.store(code, Ordering::Relaxed);
    slot.priority.store(prio, Ordering::Relaxed);
    slot.registration.store(id, Ordering::Relaxed);
    if let Ok(stack) = sys::stack() {
        slot.stack_low.store(stack.start, Ordering::Relaxed);
        slot.stack_high.store(stack.end, Ordering::Relaxed);
    }
    slot.start_ns
        .store(clock::monotonic().as_nanos() as u64, Ordering::Relaxed);
    slot.live.store(true, Ordering::Release);
    slot.end_write(odd);

    let live = LIVE.fetch_add(1, Ordering::Relaxed) + 1;
    let _ = PEAK.fetch_max(live, Ordering::Relaxed);

    if let Ok(cstr) = CString::new(name) {
        let _ = sys::set_thread_name(&cstr);
    }
    CURRENT.with(|c| {
        *c.borrow_mut() = Some((id, class, name.to_owned(), idx));
    });
    Ok(Registration { slot: idx, tid })
}

pub fn forget_current() {
    let taken = CURRENT.try_with(|c| c.borrow_mut().take()).ok().flatten();
    if let Some((_, _, _, idx)) = taken
        && let Some(odd) = TABLE[idx].begin_write()
    {
        TABLE[idx].live.store(false, Ordering::Release);
        TABLE[idx].tid.store(0, Ordering::Release);
        TABLE[idx]
            .registration
            .store(NO_REGISTRATION, Ordering::Release);
        TABLE[idx].end_write(odd);
        LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn current_registration() -> u64 {
    CURRENT
        .try_with(|c| c.borrow().as_ref().map_or(NO_REGISTRATION, |x| x.0))
        .unwrap_or(NO_REGISTRATION)
}

pub fn current_class() -> Option<Class> {
    CURRENT
        .try_with(|c| c.borrow().as_ref().map(|x| x.1))
        .ok()
        .flatten()
}

pub fn spawn<F, T>(
    class: Class,
    name: &str,
    stack_size: usize,
    work: F,
) -> std::io::Result<std::thread::JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let owned_name = name.to_owned();
    let mut builder = std::thread::Builder::new().name(owned_name.clone());
    if stack_size > 0 {
        builder = builder.stack_size(stack_size);
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
    let handle = builder.spawn(move || {
        let _ = crate::cpu::unpin_current();
        let _ = crate::fault::alternate_stack();
        let _reg = register_current(class, &owned_name).ok();
        let _ = tx.send(());
        work()
    })?;
    let _ = rx.recv();
    Ok(handle)
}

pub fn log_to(_path: &std::path::Path) {}

pub fn current_nice() -> i32 {
    sys::priority(0).unwrap_or(0)
}

pub fn nice_floor() -> Option<i32> {
    Some(-15)
}

pub fn lower_current(nice: i32) -> i32 {
    let cur = current_nice();
    if nice > cur {
        let _ = sys::set_priority(0, nice);
    }
    current_nice()
}

pub fn raise_current(nice: i32) -> (bool, i32) {
    let ok = sys::set_priority(0, nice).is_ok();
    (ok, current_nice())
}

pub fn set_timer_slack_ns(ns: u64) -> Option<u64> {
    let before = sys::timer_slack().ok();
    let _ = sys::set_timer_slack(ns);
    before
}

pub fn set_title_priority(tid: u32, registration: u64, priority: i32) {
    let base = home(tid);
    for p in 0..PROBES {
        let idx = (base + p) % SLOTS;
        let slot = &TABLE[idx];
        if !slot.taken.load(Ordering::Acquire) {
            break;
        }
        if slot.tid.load(Ordering::Relaxed) == tid
            && slot.registration.load(Ordering::Relaxed) == registration
            && let Some(odd) = slot.begin_write()
        {
            slot.priority.store(priority, Ordering::Relaxed);
            slot.end_write(odd);
            break;
        }
    }
    let nice = (-priority).clamp(-15, 15);
    let _ = sys::set_priority(tid, nice);
}

pub fn prefer_latency() {
    let _ = sys::set_timer_slack(50_000);
    let _ = sys::set_priority(0, -5);
}

pub fn info(tid: u32) -> Option<Info> {
    let base = home(tid);
    for p in 0..PROBES {
        let idx = (base + p) % SLOTS;
        let slot = &TABLE[idx];
        if !slot.taken.load(Ordering::Acquire) {
            break;
        }
        if slot.tid.load(Ordering::Relaxed) == tid
            && let Some(info) = slot.read()
        {
            return Some(info);
        }
    }
    None
}

pub fn live() -> impl Iterator<Item = Info> {
    TABLE.iter().filter_map(|slot| {
        if slot.live.load(Ordering::Acquire) {
            slot.read()
        } else {
            None
        }
    })
}
