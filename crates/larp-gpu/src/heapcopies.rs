//! Ported from Bandaid 1.0.7 (`efa018b`, `crates/larp-gpu/src/heapcopies.rs`, and the switch and
//! the chunks' use from its `host.rs`: `heap_copy_compact`, `compact_feed`), GPL-3.0-or-later as larp.
//! LarpCity: its sends record `crate::host::CopyRef`s ([`push_refs`], at the fed heap's three
//! sends: `Host::small_and_heap_send`, `crate::heapfeed::send`, `Host::feed_copy_prepare`); the
//! chunks are disjoint, so the copy queue's runs (`host::copy_runs`) make them one run, recorded
//! with no barrier between them.
//!
//! `LARP_HEAP_COPY_COMPACT=1` (off by default): a batch of the fed heap's copies, all into one card
//! buffer, cut to the last writer of each byte ([`plan`]). The chunks that are left are disjoint, so
//! they go in one list, and bytes a later copy of the batch writes again are not copied. Every byte ends
//! as the batch's last writer left it, as with the runs (`host::copy_runs_one`); the test
//! `every_byte_comes_from_the_last_writer` checks that exhaustively over small batches.

use std::collections::BinaryHeap;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{CopyClass, CopyRef};

/// `LARP_HEAP_COPY_COMPACT=1` (off by default): a send's fed-heap copies cut to the last writer of each
/// byte ([`plan`]), in place of the copy queue's runs over them. The card buffer ends with the same bytes.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_HEAP_COPY_COMPACT").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("fed heap: a send's copies cut to the last writer of each byte, one run (LARP_HEAP_COPY_COMPACT=1)");
        }
        on
    })
}

/// Pushes the fed heap's `n` copies of one send, all into card buffer `to`, onto `out`: `get(i)` is copy
/// `i`'s (upload buffer, offset in it, offset in `to`, bytes), in the order they were queued. With
/// [`on`] and more than one copy, the disjoint chunks of [`plan`] in order of their place in `to`, each
/// byte from its last writer (`compact_feed` in Bandaid); else (and where `plan` declines: a copy of no
/// bytes, or one whose end overflows) every copy as queued, as before.
pub(crate) fn push_refs<'a>(
    out: &mut Vec<CopyRef<'a>>,
    to: &'a ID3D12Resource,
    n: usize,
    get: impl Fn(usize) -> (&'a ID3D12Resource, u64, u64, u64),
) {
    if n > 1
        && on()
        && (0..n).all(|i| {
            let (_, offset, _, len) = get(i);
            offset.checked_add(len).is_some()
        })
        && let Some(chunks) = plan(n, |i| {
            let (_, _, at, len) = get(i);
            (at, len)
        })
    {
        out.extend(chunks.into_iter().map(|chunk| {
            let (from, offset, at, _) = get(chunk.copy);
            CopyRef { class: CopyClass::Heap, to, from, offset: offset + chunk.skip, at: at + chunk.skip, len: chunk.len }
        }));
        return;
    }
    out.extend((0..n).map(|i| {
        let (from, offset, at, len) = get(i);
        CopyRef { class: CopyClass::Heap, to, from, offset, at, len }
    }));
}

/// A disjoint part of a queued upload, with `skip` bytes taken off its front.
pub(crate) struct Chunk {
    pub(crate) copy: usize,
    pub(crate) skip: u64,
    pub(crate) len: u64,
}

/// For one destination buffer, keep the last queued writer of each byte.
/// Sweep by destination offset, with the most recent live writer on top.
pub(crate) fn plan(count: usize, range: impl Fn(usize) -> (u64, u64)) -> Option<Vec<Chunk>> {
    if count == 0 {
        return Some(Vec::new());
    }
    let first = range(0);
    let last = count - 1;
    if first == range(last) && (1..last).all(|copy| range(copy) == first) {
        let (start, len) = first;
        if len == 0 {
            return None;
        }
        start.checked_add(len)?;
        return Some(vec![Chunk {
            copy: last,
            skip: 0,
            len,
        }]);
    }

    let mut uploads = Vec::with_capacity(count);
    for copy in 0..count {
        let (start, len) = range(copy);
        if len == 0 {
            return None;
        }
        uploads.push((start, copy, start.checked_add(len)?));
    }
    uploads.sort_unstable_by_key(|&(start, _, _)| start);
    let mut uploads = uploads.into_iter().peekable();
    let mut active = BinaryHeap::new();
    let mut chunks: Vec<Chunk> = Vec::with_capacity(count);
    let mut at = 0;

    loop {
        while uploads.peek().is_some_and(|&(start, _, _)| start <= at) {
            let (start, copy, end) = uploads.next().unwrap();
            active.push((copy, start, end));
        }
        while active.peek().is_some_and(|&(_, _, end)| end <= at) {
            active.pop();
        }
        let Some(&(copy, start, end)) = active.peek() else {
            let Some(&(next, _, _)) = uploads.peek() else {
                break;
            };
            at = next;
            continue;
        };
        let until = uploads.peek().map_or(end, |&(next, _, _)| end.min(next));
        let skip = at - start;
        let len = until - at;
        if let Some(last) = chunks.last_mut()
            && last.copy == copy
            && last.skip + last.len == skip
        {
            last.len += len;
        } else {
            chunks.push(Chunk { copy, skip, len });
        }
        at = until;
    }
    Some(chunks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(uploads: &[(u64, u64)]) {
        let mut expected = [None; 32];
        for (copy, &(start, len)) in uploads.iter().enumerate() {
            for skip in 0..len {
                expected[(start + skip) as usize] = Some((copy, skip));
            }
        }

        let mut actual = [None; 32];
        let mut end = 0;
        for chunk in plan(uploads.len(), |copy| uploads[copy]).unwrap() {
            let (start, len) = uploads[chunk.copy];
            let at = start + chunk.skip;
            assert!(at >= end && chunk.len > 0 && chunk.skip + chunk.len <= len);
            end = at + chunk.len;
            for i in 0..chunk.len {
                actual[(at + i) as usize] = Some((chunk.copy, chunk.skip + i));
            }
        }
        assert_eq!(actual, expected, "{uploads:?}");
    }

    #[test]
    fn every_byte_comes_from_the_last_writer() {
        check(&[]);
        let ranges: Vec<_> = (0..6)
            .flat_map(|start| (1..=6 - start).map(move |len| (start, len)))
            .collect();
        for &a in &ranges {
            for &b in &ranges {
                for &c in &ranges {
                    check(&[a, b, c, (12, 5), (10, 2)]);
                }
            }
        }
    }

    #[test]
    fn fully_shadowed_uploads_do_not_split_the_winner() {
        let uploads = [(3, 2), (8, 2), (0, 32)];
        let chunks = plan(uploads.len(), |copy| uploads[copy]).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!((chunks[0].copy, chunks[0].skip, chunks[0].len), (2, 0, 32));
    }

    #[test]
    fn identical_uploads_keep_only_the_last_copy() {
        let chunks = plan(512, |_| (12, 16)).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(
            (chunks[0].copy, chunks[0].skip, chunks[0].len),
            (511, 0, 16)
        );
    }

    #[test]
    fn invalid_ranges_use_the_original_planner() {
        assert!(plan(1, |_| (8, 0)).is_none());
        assert!(plan(1, |_| (u64::MAX, 1)).is_none());
    }
}
