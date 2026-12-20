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
    fn rejects_gaps_and_overlaps() {
        for second in [GB, 2*GB - 65536, 2*GB + 65536] {
            assert!(Segments::linear(GB, &mut [(GB, 1), (second, 2)]).is_none());
        }
    }
}
