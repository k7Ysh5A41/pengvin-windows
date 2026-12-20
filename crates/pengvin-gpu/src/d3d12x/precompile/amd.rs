//! Reserve driver capacity before taking a pipe. Waiting for one particular
//! pipe would leave the other idle when two shaders take very different times.
use std::sync::{Condvar, Mutex};

pub(super) const LARGE: usize = 64 * 1024;
const EXTRA_LARGE: usize = 2 * 1024 * 1024;
const HEADROOM: u64 = 8 << 30;

pub(super) fn exclusive(words: usize, paired: bool, available: Option<u64>) -> bool {
    words >= EXTRA_LARGE
        || (words >= LARGE && !(paired && available.is_some_and(|n| n >= HEADROOM)))
}

#[derive(Default)]
struct State {
    busy: [bool; 2],
    waiting_exclusive: usize,
}

impl State {
    fn reserve(&mut self, alone: bool) -> Option<usize> {
        if alone {
            if self.busy.iter().any(|b| *b) {
                return None;
            }
            self.busy.fill(true);
            return Some(0);
        }
        if self.waiting_exclusive != 0 {
            return None;
        }
        let slot = self.busy.iter().position(|b| !*b)?;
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
    pub fn acquire(&self, alone: bool) -> Permit<'_> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.waiting_exclusive += usize::from(alone);
        loop {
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
        self.state.lock().unwrap_or_else(|e| e.into_inner()).busy == [true; 2]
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
    fn parallel_mode_allows_the_observed_stages_but_keeps_a_memory_guard() {
        for words in [LARGE, 252_151, 813_614, 878_153] {
            assert!(exclusive(words, false, Some(52 << 30)));
            assert!(!exclusive(words, true, Some(52 << 30)));
            assert!(exclusive(words, true, Some(HEADROOM - 1)));
            assert!(exclusive(words, true, None));
        }
        assert!(exclusive(EXTRA_LARGE, true, Some(52 << 30)));
        assert!(!exclusive(LARGE - 1, false, None));
    }

    #[test]
    fn a_long_stage_does_not_block_reuse_of_the_first_free_pipe() {
        let slots = Slots::default();
        let first = slots.acquire(false);
        let second = slots.acquire(false);
        assert!(slots.full());
        let released = first.slot;
        drop(first);
        assert!(!slots.full());
        let next = slots.acquire(false);
        assert_eq!(next.slot, released);
        assert_ne!(next.slot, second.slot);
        drop((next, second));
        let alone = slots.acquire(true);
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
