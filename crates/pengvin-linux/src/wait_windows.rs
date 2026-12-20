//! Windows waitable object implementation (`Event`, `Semaphore`, `Mutex`, `wait`, `wait_any`).

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex as StdMutex};
use std::time::Duration;

use crate::clock::{self, Deadline};

#[path = "wait/standing.rs"]
mod standing;
pub use standing::{lost, standing};

static WAITER_LOCK: StdMutex<u64> = StdMutex::new(0);
static WAITER_CV: Condvar = Condvar::new();

fn notify_waiters() {
    if let Ok(mut g) = WAITER_LOCK.lock() {
        *g = g.wrapping_add(1);
        WAITER_CV.notify_all();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    No,
    Yes,
    Abandoned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Other,
    AutoEvent,
    ManualEvent,
    Semaphore,
    Mutex,
}

pub trait Waitable: Sync {
    fn word(&self) -> &AtomicU32;
    fn kind(&self) -> Kind {
        Kind::Other
    }
    fn take(&self) -> Taken;
    fn ready(&self) -> bool {
        self.ready_at(self.word().load(Ordering::Acquire))
    }
    fn ready_at(&self, _word: u32) -> bool {
        false
    }
    fn untake(&self, _taken: Taken) {}
    fn by(&self) -> u32 {
        0
    }
}

#[derive(Debug)]
pub struct Event {
    set: AtomicU32,
    manual: bool,
    by: pengvin_probe::By,
}

impl Event {
    pub const fn new(manual: bool, set: bool) -> Self {
        Self {
            set: AtomicU32::new(set as u32),
            manual,
            by: pengvin_probe::By::new(),
        }
    }

    pub fn set(&self) {
        self.by.note();
        if self.set.swap(1, Ordering::Release) == 0 {
            crate::futex::wake(&self.set, if self.manual { u32::MAX } else { 1 });
            notify_waiters();
        }
    }

    pub fn reset(&self) {
        self.set.store(0, Ordering::Release);
    }

    pub fn is_set(&self) -> bool {
        self.set.load(Ordering::Acquire) != 0
    }

    pub fn is_manual_reset(&self) -> bool {
        self.manual
    }

    pub fn wait(&self, timeout: Option<Duration>) -> bool {
        wait_any(&[self], timeout).is_some()
    }
}

impl Waitable for Event {
    fn word(&self) -> &AtomicU32 {
        &self.set
    }

    fn kind(&self) -> Kind {
        if self.manual {
            Kind::ManualEvent
        } else {
            Kind::AutoEvent
        }
    }

    fn take(&self) -> Taken {
        let took = if self.manual {
            self.is_set()
        } else {
            self.set
                .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        };
        if took { Taken::Yes } else { Taken::No }
    }

    fn ready_at(&self, word: u32) -> bool {
        word != 0
    }

    fn untake(&self, _: Taken) {
        if !self.manual {
            self.set();
        }
    }

    fn by(&self) -> u32 {
        self.by.get()
    }
}

#[derive(Debug)]
pub struct Semaphore {
    count: AtomicU32,
    max: u32,
    by: pengvin_probe::By,
}

impl Semaphore {
    pub const fn new(count: u32, max: u32) -> Self {
        Self {
            count: AtomicU32::new(count),
            max,
            by: pengvin_probe::By::new(),
        }
    }

    pub fn release(&self, n: u32) -> Option<u32> {
        let before = self
            .count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |c| {
                c.checked_add(n).filter(|&after| after <= self.max)
            })
            .ok()?;
        if n > 0 {
            self.by.note();
            crate::futex::wake(&self.count, n);
            notify_waiters();
        }
        Some(before)
    }

    pub fn count(&self) -> u32 {
        self.count.load(Ordering::Acquire)
    }

    pub fn acquire(&self, timeout: Option<Duration>) -> bool {
        wait_any(&[self], timeout).is_some()
    }
}

impl Waitable for Semaphore {
    fn word(&self) -> &AtomicU32 {
        &self.count
    }

    fn kind(&self) -> Kind {
        Kind::Semaphore
    }

    fn take(&self) -> Taken {
        let took = self
            .count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |c| c.checked_sub(1))
            .is_ok();
        if took { Taken::Yes } else { Taken::No }
    }

    fn ready_at(&self, word: u32) -> bool {
        word != 0
    }

    fn untake(&self, _: Taken) {
        let max = self.max;
        let _ = self
            .count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |c| {
                (c < max).then_some(c + 1)
            });
        crate::futex::wake(&self.count, 1);
        notify_waiters();
    }

    fn by(&self) -> u32 {
        self.by.get()
    }
}

pub fn thread_id() -> u32 {
    thread_local! {
        static TID: Cell<u32> = const { Cell::new(0) };
    }
    TID.with(|tid| {
        if tid.get() == 0 {
            tid.set(crate::thread::tid());
        }
        tid.get()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotOwner;

#[derive(Debug)]
pub struct Mutex {
    owner: AtomicU32,
    recursion: AtomicU32,
    abandoned: AtomicBool,
}

impl Mutex {
    pub fn new(owned: bool) -> Self {
        Self {
            owner: AtomicU32::new(if owned { thread_id() } else { 0 }),
            recursion: AtomicU32::new(owned as u32),
            abandoned: AtomicBool::new(false),
        }
    }

    pub fn owner(&self) -> u32 {
        self.owner.load(Ordering::Acquire)
    }

    pub fn release(&self) -> Result<bool, NotOwner> {
        if self.owner() != thread_id() {
            return Err(NotOwner);
        }
        if self.recursion.fetch_sub(1, Ordering::AcqRel) > 1 {
            return Ok(false);
        }
        self.owner.store(0, Ordering::Release);
        crate::futex::wake(&self.owner, 1);
        notify_waiters();
        Ok(true)
    }

    pub fn abandon(&self, tid: u32) -> bool {
        if self.owner() != tid {
            return false;
        }
        self.recursion.store(0, Ordering::Release);
        self.abandoned.store(true, Ordering::Release);
        self.owner.store(0, Ordering::Release);
        crate::futex::wake(&self.owner, 1);
        notify_waiters();
        true
    }
}

impl Waitable for Mutex {
    fn word(&self) -> &AtomicU32 {
        &self.owner
    }

    fn kind(&self) -> Kind {
        Kind::Mutex
    }

    fn take(&self) -> Taken {
        let me = thread_id();
        if self.owner() == me {
            self.recursion.fetch_add(1, Ordering::AcqRel);
            return Taken::Yes;
        }
        if self
            .owner
            .compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Taken::No;
        }
        self.recursion.store(1, Ordering::Release);
        if self.abandoned.swap(false, Ordering::AcqRel) {
            Taken::Abandoned
        } else {
            Taken::Yes
        }
    }

    fn ready_at(&self, word: u32) -> bool {
        word == 0 || word == thread_id()
    }

    fn untake(&self, taken: Taken) {
        if taken == Taken::Abandoned {
            self.abandoned.store(true, Ordering::Release);
        }
        let _ = self.release();
    }
}

pub const MAX_OBJECTS: usize = crate::futex::MAX_WORDS;

pub fn supported() -> Result<(), String> {
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Object { index: usize, abandoned: bool },
    All { abandoned: bool },
    Alert,
    TimedOut,
}

fn try_take(objects: &[&dyn Waitable], all: bool, alert: Option<&dyn Waitable>) -> Option<Ended> {
    if !all {
        for (i, obj) in objects.iter().enumerate() {
            match obj.take() {
                Taken::Yes => {
                    return Some(Ended::Object {
                        index: i,
                        abandoned: false,
                    });
                }
                Taken::Abandoned => {
                    return Some(Ended::Object {
                        index: i,
                        abandoned: true,
                    });
                }
                Taken::No => {}
            }
        }
    } else if objects.iter().all(|o| o.ready()) {
        // Avoid taking and returning the same signal on every retry.
        // A racing waiter can still win, so keep the rollback below.
        let mut taken = [Taken::No; MAX_OBJECTS];
        let mut abandoned = false;
        let mut ok = true;
        for (i, obj) in objects.iter().enumerate() {
            let t = obj.take();
            if t == Taken::No {
                ok = false;
                for j in (0..i).rev() {
                    objects[j].untake(taken[j]);
                }
                break;
            }
            taken[i] = t;
            abandoned |= t == Taken::Abandoned;
        }
        if ok {
            return Some(Ended::All { abandoned });
        }
    }
    if let Some(a) = alert
        && a.ready()
    {
        return Some(Ended::Alert);
    }
    None
}

pub fn wait(
    objects: &[&dyn Waitable],
    all: bool,
    alert: Option<&dyn Waitable>,
    timeout: Option<Duration>,
) -> Ended {
    wait_named(objects, &[], all, alert, timeout)
}

pub fn wait_named(
    objects: &[&dyn Waitable],
    names: &[u64],
    all: bool,
    alert: Option<&dyn Waitable>,
    timeout: Option<Duration>,
) -> Ended {
    assert!(!objects.is_empty() && objects.len() <= MAX_OBJECTS);
    if let Some(ended) = try_take(objects, all, alert) {
        return ended;
    }
    if timeout == Some(Duration::ZERO) {
        return Ended::TimedOut;
    }
    let now = clock::monotonic();
    let deadline = timeout.map(|d| now.saturating_add(d));
    let _asleep = standing::enter(objects, names, all, alert.is_some(), now);
    // Fast single-object wait via WaitOnAddress.
    if objects.len() == 1 && alert.is_none() {
        let obj = objects[0];
        loop {
            let seen = obj.word().load(Ordering::Acquire);
            if obj.ready_at(seen) {
                if let Some(ended) = try_take(objects, all, None) {
                    return ended;
                }
                continue;
            }
            let dl = deadline.map_or(Deadline::Never, Deadline::Monotonic);
            let woke = crate::futex::wait(obj.word(), seen, dl);
            if let Some(ended) = try_take(objects, all, None) {
                return ended;
            }
            if woke == crate::futex::Woke::TimedOut
                && deadline.is_some_and(|d| clock::monotonic() >= d)
            {
                return Ended::TimedOut;
            }
        }
    }

    loop {
        // Never hold WAITER_LOCK while taking objects. A failed wait-all
        // rolls back earlier takes, and notify_waiters locks it again.
        // Sample the epoch first so a signal between the check and the
        // sleep makes wait_timeout_while skip sleeping.
        let epoch = *WAITER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ended) = try_take(objects, all, alert) {
            return ended;
        }
        let step = match deadline {
            None => Duration::from_millis(2),
            Some(dl) => {
                let now = clock::monotonic();
                if now >= dl {
                    break Ended::TimedOut;
                }
                (dl - now).min(Duration::from_millis(2))
            }
        };
        let guard = WAITER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = WAITER_CV
            .wait_timeout_while(guard, step, |g| *g == epoch)
            .unwrap_or_else(|e| e.into_inner());
        drop(guard);
    }
}

pub fn wait_any(objects: &[&dyn Waitable], timeout: Option<Duration>) -> Option<usize> {
    match wait(objects, false, None, timeout) {
        Ended::Object { index, .. } => Some(index),
        _ => None,
    }
}
