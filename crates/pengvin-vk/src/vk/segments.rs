//! The shader ABI adds one base to each title address. Separate sparse buffers
//! can be used only when the actual addresses form a single linear interval.
//! No arithmetic on handles and no assumption about driver allocation order.
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Segments {
    handles: Arc<[u64]>,
    width: u64,
}

pub const fn width(span: u64, limit: u64) -> Option<u64> {
    if limit >= span && span != 0 {
        return Some(span);
    }
    // Keep a bounded number of equally sized, 64 KiB aligned segments.
    let mut shift = 1;
    while shift <= 8 {
        let n = span >> shift;
        if n >= 65536 && n <= limit && n % 65536 == 0 && span % n == 0 {
            return Some(n);
        }
        shift += 1;
    }
    None
}

/// Keep early, isolated allocations alive while looking for a full run. Freeing
/// them up front can make the driver's allocator hand back the same holes.
/// Only virtual space is reserved. No physical pages are bound here.
pub(super) fn reserve(
    width: u64,
    needed: usize,
    sparse_space: u64,
    mut create: impl FnMut() -> Result<(u64, u64), super::host::ArenaMissing>,
    destroy: impl Fn(u64),
) -> Result<(u64, Segments), super::host::ArenaMissing> {
    use super::host::ArenaMissing;
    use super::ffi::VK_ERROR_INITIALIZATION_FAILED;

    let invalid = ArenaMissing::Made {
        call: "invalid sparse buffer device address",
        result: VK_ERROR_INITIALIZATION_FAILED,
    };
    if width == 0 || needed == 0 {
        return Err(invalid);
    }
    let budget = (sparse_space / width).min(2 * needed as u64) as usize;
    if budget < needed {
        return Err(ArenaMissing::AddressSpace { has: sparse_space, needs: width.saturating_mul(needed as u64) });
    }
    let mut parts = Vec::with_capacity(needed);
    let result = (|| {
        loop {
            let (address, handle) = create()?;
            parts.push((address, handle));
            if address == 0 || address % 16 != 0 || address.checked_add(width).is_none() || handle == 0 {
                return Err(invalid);
            }
            if parts.len() < needed {
                continue;
            }
            parts.sort_unstable_by_key(|p| p.0);
            let mut start = 0;
            let mut best = 0..1;
            let mut gap = None;
            for (i, pair) in parts.windows(2).enumerate() {
                let spacing = pair[1].0 - pair[0].0;
                if spacing < width {
                    return Err(invalid);
                }
                if spacing > width {
                    gap.get_or_insert(spacing);
                    start = i + 1;
                } else if i + 2 - start > best.len() {
                    best = start..i + 2;
                }
            }
            if best.len() >= needed {
                let keep = best.start..best.start + needed;
                let layout = Segments::linear(width, &mut parts[keep.clone()]).ok_or(invalid)?;
                let base = parts[keep.start].0;
                if parts.len() > needed {
                    tracing::info!(extra = parts.len() - needed, needed, "recovered a linear sparse address range");
                }
                // Transfer ownership of only the selected handles to the arena.
                drop(parts.drain(keep));
                return Ok((base, layout));
            }
            // Uniform padding between every pair is not a stray allocation.
            // Stop if even a perfect continuation could not fill the run.
            if best.len() == 1 || budget.saturating_sub(parts.len()) < needed - best.len() {
                return Err(ArenaMissing::Fragmented {
                    width, needed, allocated: parts.len(), longest: best.len(), spacing: gap.unwrap_or(0),
                });
            }
        }
    })();
    for (_, handle) in parts {
        destroy(handle);
    }
    result
}

impl Segments {
    pub fn linear(width: u64, buffers: &mut [(u64, u64)]) -> Option<Self> {
        buffers.sort_unstable_by_key(|&(address, _)| address);
        let base = buffers.first()?.0;
        if width == 0 || base == 0 || base % 16 != 0 {
            return None;
        }
        for (i, &(address, handle)) in buffers.iter().enumerate() {
            if handle == 0 || address != base.checked_add(width.checked_mul(i as u64)?)? {
                return None;
            }
        }
        base.checked_add(width.checked_mul(buffers.len() as u64)?)?;
        Some(Self { width, handles: buffers.iter().map(|&(_, h)| h).collect() })
    }

    pub fn handles(&self) -> &[u64] {
        &self.handles
    }

    /// (VkBuffer, byte offset within the buffer, contiguous bytes remaining).
    pub fn at(&self, offset: u64) -> Option<(u64, u64, u64)> {
        let handle = *self.handles.get((offset / self.width) as usize)?;
        let local = offset % self.width;
        Some((handle, local, self.width - local))
    }

    pub fn pieces(&self, offset: u64, bytes: u64, mut record: impl FnMut(u64, u64, u64, u64)) -> Option<()> {
        if offset.checked_add(bytes)? > self.width.checked_mul(self.handles.len() as u64)? {
            return None;
        }
        let mut done = 0;
        while done < bytes {
            let (buffer, local, available) = self.at(offset + done)?;
            let n = available.min(bytes - done);
            record(buffer, local, done, n);
            done += n;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const GB: u64 = 1 << 30;

    #[test]
    fn radeon_limit_and_reverse_allocation() {
        let span = 128 * GB;
        let n = width(span, 2 * GB).unwrap();
        assert_eq!(n, 2 * GB);
        assert_eq!(width(span, 0), None);
        assert_eq!(width(span, span), Some(span));
        let mut entries: Vec<_> = (0..64).rev().map(|i| ((i+3)*n, i+100)).collect();
        let parts = Segments::linear(n, &mut entries).unwrap();
        assert_eq!(parts.handles().len(), 64);
        assert_eq!(parts.at(span-1), Some((163, n-1, 1)));
        assert_eq!(parts.at(span), None);
        let mut copies = vec![];
        parts.pieces(n-4, n+8, |b, off, done, len| copies.push((b,off,done,len))).unwrap();
        assert_eq!(copies, [(100,n-4,0,4), (101,0,4,n), (102,0,n+4,4)]);
        assert_eq!(parts.pieces(span-4, 8, |_,_,_,_| panic!()), None);
        assert_eq!(parts.pieces(u64::MAX, 2, |_,_,_,_| panic!()), None);
    }

    #[test]
    fn skips_isolated_buffers_in_either_allocation_order() {
        use std::cell::RefCell;
        for reverse in [false, true] {
            let step = 2 * GB;
            let mut offered = (0..64).map(|i| {
                let address = if reverse { 100 - i } else { 4 + i };
                (address * step, i + 2)
            });
            let freed = RefCell::new(Vec::new());
            let mut first = Some((step, 1));
            let (base, parts) = reserve(
                step, 64, 65 * step,
                || Ok(first.take().or_else(|| offered.next()).unwrap()),
                |h| freed.borrow_mut().push(h),
            ).unwrap();
            assert_eq!(base, if reverse { 37 * step } else { 4 * step });
            assert_eq!(*freed.borrow(), [1]);
            for i in 0..64 {
                assert_eq!(parts.at(i * step), Some((if reverse { 65 - i } else { 2 + i }, 0, step)));
            }
        }
    }

    #[test]
    fn stays_within_budget_and_releases_every_handle_on_failure() {
        use super::super::host::ArenaMissing;
        use std::cell::RefCell;
        for (addresses, budget, expected) in [
            (vec![1, 3, 4, 5], 4, 3),       // no spare virtual space
            (vec![1, 3, 5, 7], 8, 1),       // driver pads every buffer
            (vec![1, 3, 4, 5], 8, 0),       // extra allocation fails
            (vec![1, 2, 2, 3], 8, 0),       // overlapping addresses
        ] {
            let freed = RefCell::new(Vec::new());
            let mut source = addresses.into_iter().enumerate();
            let error = reserve(
                GB, 4, budget * GB,
                || source.next().map(|(i, a)| (a * GB, i as u64 + 1)).ok_or(ArenaMissing::CardMemory),
                |h| freed.borrow_mut().push(h),
            ).unwrap_err();
            if expected != 0 {
                assert!(matches!(error, ArenaMissing::Fragmented { longest, .. } if longest == expected));
            } else {
                assert!(matches!(error, ArenaMissing::CardMemory | ArenaMissing::Made { .. }));
            }
            freed.borrow_mut().sort_unstable();
            assert_eq!(*freed.borrow(), [1, 2, 3, 4]);
        }
    }

    #[test]
    fn rejects_gaps_and_overlaps() {
        for second in [GB, 2*GB - 65536, 2*GB + 65536] {
            assert!(Segments::linear(GB, &mut [(GB, 1), (second, 2)]).is_none());
        }
    }
}
