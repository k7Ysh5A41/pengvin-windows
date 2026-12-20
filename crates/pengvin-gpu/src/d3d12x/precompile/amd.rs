//! Reserve driver capacity before taking a pipe. Waiting for one particular
//! pipe would leave the other idle when two shaders take very different times.
use std::sync::{Condvar, Mutex};

pub(super) const LARGE: usize = 64 * 1024;
const EXTRA_LARGE: usize = 2 * 1024 * 1024;
const HEADROOM: u64 = 8 << 30;
pub(super) const MAX: usize = 8;

// Allow four GiB of *available* physical and commit capacity per lane.
// Cut back as soon as headroom falls; ramp up only after successful work.
pub(super) fn ceiling(workers: usize, available: Option<u64>) -> usize {
    let lanes = match available.map(|n| n >> 30) {
        Some(32..) => MAX,
        Some(24..) => 6,
        Some(16..) => 4,
        Some(8..) => 2,
        _ => 1,
    };
    lanes.min(workers.max(1))
}

pub(super) fn next_limit(current: usize, cap: usize, imports: usize, queued: usize) -> usize {
    let grow = imports > 0 && queued > 0;
    (current + if grow { 2 } else { 0 }).min(cap)
}

// Temporary memory pressure in auto mode belongs to the shared limit. An
// exclusive waiter blocks every other request until its own compile ends.
fn exclusive(words: usize, large_limit: usize, headroom: impl Fn() -> Option<u64>) -> bool {
    words >= EXTRA_LARGE
        || (words >= LARGE
            && match large_limit {
                0 | 1 => true,
                2 => headroom().is_none_or(|n| n < HEADROOM),
                _ => false,
            })
}

struct State {
    busy: [bool; MAX],
    limit: usize,
    waiting_exclusive: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            busy: [false; MAX],
            limit: 2,
            waiting_exclusive: 0,
        }
    }
}

impl State {
    fn full(&self) -> bool {
        // A previous, wider window can still have work in the upper slots.
        self.busy.iter().filter(|b| **b).count() >= self.limit
    }

    fn reserve(&mut self, alone: bool) -> Option<usize> {
        if alone {
            if self.busy.iter().any(|b| *b) {
                return None;
            }
            self.busy.fill(true);
            return Some(0);
        }
        if self.waiting_exclusive != 0 || self.full() {
            return None;
        }
        let slot = self.busy[..self.limit].iter().position(|b| !*b)?;
        self.busy[slot] = true;
        Some(slot)
    }
}

#[derive(Default)]
pub(super) struct Slots {
    state: Mutex<State>,
    ready: Condvar,
}

pub(super) struct Permit<'a> {
    pool: &'a Slots,
    pub slot: usize,
    alone: bool,
}

impl Slots {
    pub fn acquire(
        &self,
        words: usize,
        large_limit: usize,
        headroom: impl Fn() -> Option<u64>,
    ) -> Permit<'_> {
        let alone = exclusive(words, large_limit, &headroom);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.waiting_exclusive += usize::from(alone);
        loop {
            // A queued request can outlive several memory swings. Recheck
            // on wake under the same lock as the reservation. Only the
            // progress meter can increase the shared limit again.
            if large_limit > 2 && !state.full() {
                state.limit = state.limit.min(ceiling(large_limit, headroom()));
            }
            if let Some(slot) = state.reserve(alone) {
                state.waiting_exclusive -= usize::from(alone);
                return Permit {
                    pool: self,
                    slot,
                    alone,
                };
            }
            state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn full(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).full()
    }

    pub fn limit(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).limit
    }

    pub fn set_limit(&self, limit: usize) {
        self.update_limit(|_| limit);
    }

    pub fn update_limit(&self, update: impl FnOnce(usize) -> usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let old = state.limit;
        state.limit = update(old).clamp(1, MAX);
        if state.limit > old {
            self.ready.notify_all();
        }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut state = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.alone {
            state.busy.fill(false);
        } else {
            state.busy[self.slot] = false;
        }
        self.pool.ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_grows_only_with_demand_and_completed_imports() {
        let cap = ceiling(16, Some(51 << 30));
        let initial = cap.min(4);
        assert_eq!(initial, 4);
        assert_eq!(next_limit(initial, cap, 0, 12), 4);
        assert_eq!(next_limit(initial, cap, 10, 0), 4);
        assert_eq!(next_limit(initial, cap, 10, 12), 6);
        assert_eq!(next_limit(6, cap, 20, 10), 8);
        assert_eq!(next_limit(8, cap, 20, 8), 8);
        assert_eq!(next_limit(8, ceiling(16, Some(14 << 30)), 20, 8), 2);
        assert_eq!(ceiling(16, None), 1);
        assert_eq!(ceiling(16, Some(7 << 30)), 1);
        assert_eq!(ceiling(3, Some(48 << 30)), 3);
    }

    #[test]
    fn a_memory_cutback_does_not_make_a_long_stage_permanently_exclusive() {
        let slots = Slots::default();
        slots.set_limit(MAX);
        let heavy = slots.acquire(869_228, MAX, || Some(7_430 << 20));
        assert_eq!(slots.limit(), 1);
        assert!(slots.full());

        let free = Some(45_334 << 20);
        slots.update_limit(|n| next_limit(n, ceiling(MAX, free), 1, 15));
        assert_eq!(slots.limit(), 3);
        assert!(!slots.full());
        let another = slots.acquire(844_048, MAX, || free);
        assert_ne!(heavy.slot, another.slot);
        drop((heavy, another));
    }

    #[test]
    fn queued_stage_rechecks_pressure_on_wake_and_can_join_after_recovery() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        };
        use std::time::Duration;

        let slots = Slots::default();
        let free = Some(44 << 30);
        let first = slots.acquire(887_779, MAX, || free);
        let recovered = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let timeout = Duration::from_secs(3);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let _second = slots.acquire(892_640, MAX, || {
                    if recovered.load(Ordering::Acquire) {
                        free
                    } else {
                        tx.send(false).unwrap();
                        None
                    }
                });
                tx.send(true).unwrap();
            });
            // The waiting task must clamp the cap both on arrival and
            // again if memory falls before it can use a newly opened slot.
            for retry in 0..2 {
                assert!(!rx.recv_timeout(timeout).unwrap());
                assert_eq!(slots.limit(), 1);
                if retry == 1 {
                    recovered.store(true, Ordering::Release);
                }
                slots.set_limit(3);
            }
            assert!(rx.recv_timeout(timeout).unwrap());
            drop(first);
        });
    }

    #[test]
    fn a_smaller_window_accounts_for_older_requests_in_high_slots() {
        let mut state = State {
            limit: 8,
            ..State::default()
        };
        for i in 0..8 {
            assert_eq!(state.reserve(false), Some(i));
        }
        assert_eq!(state.reserve(false), None);
        state.limit = 2;
        state.busy[..6].fill(false);
        assert_eq!(state.reserve(false), None);
        state.busy[7] = false;
        assert_eq!(state.reserve(false), Some(0));
        assert!(state.full());
    }

    #[test]
    fn eight_permits_are_returned_before_an_exclusive_stage_runs() {
        let slots = Slots::default();
        slots.set_limit(usize::MAX);
        assert_eq!(slots.limit(), MAX);
        let mut active = Vec::new();
        for n in 0..MAX {
            let permit = slots.acquire(1, 1, || None);
            assert_eq!(permit.slot, n);
            active.push(permit);
        }
        assert!(slots.full());
        drop(active);
        let alone = slots.acquire(EXTRA_LARGE, MAX, || Some(52 << 30));
        assert!(slots.full());
        slots.set_limit(4);
        assert!(slots.full());
        drop(alone);
        assert!(!slots.full());
    }

    #[test]
    fn parallel_mode_allows_the_observed_stages_but_keeps_a_memory_guard() {
        for words in [LARGE, 252_151, 813_614, 878_153] {
            assert!(exclusive(words, 1, || Some(52 << 30)));
            assert!(!exclusive(words, 2, || Some(52 << 30)));
            assert!(exclusive(words, 2, || Some(HEADROOM - 1)));
            assert!(exclusive(words, 2, || None));
            assert!(!exclusive(words, MAX, || None));
        }
        assert!(exclusive(EXTRA_LARGE, 2, || Some(52 << 30)));
        assert!(exclusive(EXTRA_LARGE, MAX, || Some(52 << 30)));
        assert!(!exclusive(LARGE - 1, 1, || None));
    }

    #[test]
    fn a_long_stage_does_not_block_reuse_of_the_first_free_pipe() {
        let slots = Slots::default();
        let first = slots.acquire(1, 1, || None);
        let second = slots.acquire(1, 1, || None);
        assert!(slots.full());
        let released = first.slot;
        drop(first);
        assert!(!slots.full());
        let next = slots.acquire(1, 1, || None);
        assert_eq!(next.slot, released);
        assert_ne!(next.slot, second.slot);
        drop((next, second));
        let alone = slots.acquire(EXTRA_LARGE, MAX, || Some(52 << 30));
        assert!(slots.full());
        drop(alone);
        assert!(!slots.full());
    }

    #[test]
    fn a_waiting_exclusive_stage_cannot_be_starved_by_more_small_ones() {
        let mut state = State::default();
        let first = state.reserve(false).unwrap();
        state.waiting_exclusive = 1;
        assert!(state.reserve(true).is_none());
        assert!(state.reserve(false).is_none());
        state.busy[first] = false;
        assert_eq!(state.reserve(true), Some(0));
    }
}
