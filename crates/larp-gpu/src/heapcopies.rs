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
//!
//! Local, `LARP_INPLACE_BRIDGE=<bytes>` (off by default; needs the cut above and `LARP_INPLACE=1`): after
//! the cut, two chunks next to each other in the card buffer that both read title memory in place
//! (`crate::inplace`, a cache write-back's) become one copy that writes the bytes between them too
//! ([`bridges`]). Why: a frame's ~6,800 write-backs lie in ~125 dense blocks with a few hundred bytes
//! between neighbours, and each is a `CopyBufferRegion` of its own to record and for the card to run.
//!
//! What the copy puts between two chunks is title memory as it lies when the copy runs, as for the
//! chunks themselves (`crate::inplace`: the card reads bytes at least as new as an announcement's
//! snapshot, none newer than the title could have written before its own work ran). That is right
//! wherever title memory is the truth of the card buffer; it is wrong only where the card writes
//! itself, so a gap that meets one of the card's own ranges (`crate::heapfeed::cards_own`) is never
//! bridged, and nothing is while those ranges are not known yet (upstream's coalescer keeps the same
//! two rules for its gaps, `heapfeed.rs`); nor a gap that meets a range a list declared the card writes
//! outside them (`crate::heapfeed::card_wrote`: the lists' own word, heard as they are recorded). With
//! `LARP_INPLACE_BRIDGE=census` all of it is counted and nothing merged; with `=proof` every gap that
//! would be bridged is also read back from the card and compared with the title's bytes
//! (`crate::bridgeproof`): whether a bridge would change any byte the card holds, measured in play
//! before one does. The other limits, each for a stated reason:
//! - both chunks read the same placed buffer, and the second's source lies as far behind the first's
//!   as its destination does: one straight piece of one section;
//! - the gap is under a page of the title's (at most [`BRIDGE_MOST`] bytes): every byte of it is then
//!   in a page one of the two chunks has bytes in, whose view the chunk's own source was worked out
//!   from, so no page of the section is read that no announcement named;
//! - no other copy of the send writes the gap (the chunks are disjoint and in order; what upstream's
//!   coalescer buffered is queued ahead of a send's take on the sends' own path, and where it is not,
//!   `LARP_FEED_SEND`'s prepared batches, its copy follows on the copy queue and ends the same);
//! - a send bridges at most [`BRIDGE_SEND`] bytes.

use std::collections::BinaryHeap;
use std::sync::OnceLock;

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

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

/// The longest gap a bridge may write, in bytes: under a page of the title's (see the module's text).
const BRIDGE_MOST: u64 = 4095;
/// The most bytes of gaps one send bridges.
const BRIDGE_SEND: u64 = 1 << 20;

/// `LARP_INPLACE_BRIDGE` as asked ([`asked`]).
#[derive(Clone, Copy)]
struct Asked {
    /// The longest gap between two in-place chunks that is bridged ([`bridges`]); 0: off.
    gap: u64,
    /// Whether gaps are bridged at all (not with `census` or `proof`).
    merging: bool,
    /// `proof`: every gap that would be bridged is read back from the card (`crate::bridgeproof`).
    proof: bool,
}

/// `LARP_INPLACE_BRIDGE=<bytes>`: neighbouring in-place chunks of a send become one copy over gaps of
/// up to so many bytes, at most [`BRIDGE_MOST`]. Unset or 0: off. `census`: every gap that would be
/// bridged is counted with the longest limit and NOTHING is merged: the card gets what it gets today.
/// `proof`: the census, and every such gap is read back from the card and compared with the title's
/// bytes (`crate::bridgeproof`): whether a bridge would change anything the card holds, measured
/// before any byte changes.
fn asked() -> Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let value = std::env::var("LARP_INPLACE_BRIDGE").unwrap_or_default();
        let value = value.trim();
        let asked = match value {
            "census" => Asked { gap: BRIDGE_MOST, merging: false, proof: false },
            "proof" => Asked { gap: BRIDGE_MOST, merging: false, proof: true },
            bytes => Asked { gap: bytes.parse::<u64>().unwrap_or(0).min(BRIDGE_MOST), merging: true, proof: false },
        };
        if asked.gap != 0 {
            let gap = asked.gap;
            let needs = if on() { "" } else { "; NOT at work: it needs LARP_HEAP_COPY_COMPACT=1" };
            if asked.merging {
                tracing::info!(
                    "fed heap: neighbouring in-place copies of a send become one copy over gaps of up to {gap} bytes, never over \
                     a range the card writes (LARP_INPLACE_BRIDGE={value}{needs})"
                );
            } else {
                tracing::info!(
                    "fed heap: the gaps of up to {gap} bytes between neighbouring in-place copies of a send are counted{}, and \
                     nothing is merged (LARP_INPLACE_BRIDGE={value}{needs})",
                    if asked.proof { " and read back from the card to compare with the title's bytes" } else { "" }
                );
            }
        }
        asked
    })
}

/// The longest gap a bridge may write, or 0 with `LARP_INPLACE_BRIDGE` off (the counts of what the
/// card writes in the fed heap, `crate::heapfeed::card_wrote`, are kept whenever this is not 0).
pub(crate) fn bridge() -> u64 {
    asked().gap
}

/// Sends looked at, chunks in them, gaps bridged and their bytes; gaps left for one of the card's own
/// ranges, and for a send's most bytes.
static BRIDGED: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// The line of the bridges, a frame (with the fed heap's line), when [`bridge`] is on.
pub(crate) fn line(frames: f64) {
    if bridge() == 0 {
        return;
    }
    let c = BRIDGED.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    if c[0] == 0.0 {
        return;
    }
    tracing::info!(
        "in-place bridges (LARP_INPLACE_BRIDGE), a frame: {:.1} sends of {:.1} copies after the last-writer cut; {:.1} gaps \
         {} ({:.1} KB of title memory between copies), {:.1} copies {}; gaps left alone: {:.2} for a range the card writes, \
         {:.2} past a send's {} KB",
        c[0],
        c[1],
        c[2],
        if asked().merging { "bridged" } else { "WOULD be bridged, none is" },
        c[3] / 1e3,
        c[1] - c[2],
        if asked().merging { "left" } else { "would be left" },
        c[4],
        c[5],
        BRIDGE_SEND >> 10
    );
    if asked().proof {
        crate::bridgeproof::line(frames);
    }
}

/// The bytes between a copy that ends at `end_at` of the card buffer and `end_offset` of its source,
/// and the next one of the same source at `at` and `offset`, if one copy can write both and what
/// lies between: the next begins behind the first by a gap of 1 to `most` bytes, and its source by
/// the same.
fn bridges(end_at: u64, end_offset: u64, at: u64, offset: u64, most: u64) -> Option<u64> {
    let gap = at.checked_sub(end_at)?;
    (gap != 0 && gap <= most && offset.checked_sub(end_offset) == Some(gap)).then_some(gap)
}

/// Whether title range `[from, to)` meets one of `own` (sorted and apart).
fn meets(own: &[(usize, usize)], from: usize, to: usize) -> bool {
    debug_assert!(own.windows(2).all(|w| w[0].1 <= w[1].0), "sorted and apart");
    // The first range that ends behind `from`: the only one that can begin before `to` and meet it.
    let i = own.partition_point(|&(_, end)| end <= from);
    own.get(i).is_some_and(|&(start, _)| start < to)
}

/// A chunk of a send for [`groups`]: where it goes in the card buffer, its source (the buffer's
/// identity and the offset in it), its bytes, and whether it reads title memory in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    at: u64,
    from: usize,
    offset: u64,
    len: u64,
    in_place: bool,
}

/// The gaps the copies `copies` of [`groups`] write between their `spans`, as (place in the card
/// buffer, bytes): what a bridge adds to what the chunks carry.
fn gaps_of(spans: &[Span], copies: &[(usize, u64)]) -> Vec<(u64, u64)> {
    let mut gaps = Vec::new();
    for (k, &(first, _)) in copies.iter().enumerate() {
        let next = copies.get(k + 1).map_or(spans.len(), |&(i, _)| i);
        for pair in spans[first..next].windows(2) {
            let end = pair[0].at + pair[0].len;
            gaps.push((end, pair[1].at - end));
        }
    }
    gaps
}

/// The copies that carry `spans` (a send's chunks: disjoint, in order of `at`), as (the index of the
/// copy's first span, the copy's bytes): a span goes into the copy before it when both read the same
/// source in place, [`bridges`] says one copy can write both, the title bytes between them (the heap
/// begins at `start` of title memory) meet none of the card's own ranges `own`, and the send has
/// bridged no more than [`BRIDGE_SEND`] bytes with it; else it begins a copy. `counts`: [`BRIDGED`]'s.
fn groups(spans: &[Span], most: u64, start: usize, own: &[(usize, usize)], counts: &mut [u64; 6]) -> Vec<(usize, u64)> {
    let mut out: Vec<(usize, u64)> = Vec::with_capacity(spans.len());
    for (i, s) in spans.iter().enumerate() {
        if let Some(&mut (first, ref mut len)) = out.last_mut()
            && s.in_place
            && spans[first].in_place
            && spans[first].from == s.from
            && let Some(gap) = bridges(spans[first].at + *len, spans[first].offset + *len, s.at, s.offset, most)
        {
            let gap_at = start + (spans[first].at + *len) as usize;
            if meets(own, gap_at, gap_at + gap as usize) {
                counts[4] += 1;
            } else if counts[3] + gap > BRIDGE_SEND {
                counts[5] += 1;
            } else {
                *len += gap + s.len;
                counts[2] += 1;
                counts[3] += gap;
                continue;
            }
        }
        out.push((i, s.len));
    }
    out
}

/// Pushes the fed heap's `n` copies of one send, all into card buffer `to`, onto `out`: `get(i)` is copy
/// `i`'s (upload buffer, offset in it, offset in `to`, bytes, whether it reads title memory in place and
/// may be bridged), in the order they were queued. With
/// [`on`] and more than one copy, the disjoint chunks of [`plan`] in order of their place in `to`, each
/// byte from its last writer (`compact_feed` in Bandaid), neighbours bridged where [`bridge`] allows; else
/// (and where `plan` declines: a copy of no bytes, or one whose end overflows) every copy as queued, as before.
pub(crate) fn push_refs<'a>(
    out: &mut Vec<CopyRef<'a>>,
    to: &'a ID3D12Resource,
    n: usize,
    get: impl Fn(usize) -> (&'a ID3D12Resource, u64, u64, u64, bool),
) -> Option<(usize, Vec<(u64, u64)>)> {
    if n > 1
        && on()
        && (0..n).all(|i| {
            let (_, offset, _, len, _) = get(i);
            offset.checked_add(len).is_some()
        })
        && let Some(chunks) = plan(n, |i| {
            let (_, _, at, len, _) = get(i);
            (at, len)
        })
    {
        // The card's own ranges and the heap's start, if gaps may be bridged in this send.
        let most = bridge();
        let guard = if most != 0 { crate::heapfeed::bridge_guard() } else { None };
        let Some((start, own)) = guard else {
            out.extend(chunks.into_iter().map(|chunk| {
                let (from, offset, at, _, _) = get(chunk.copy);
                CopyRef { class: CopyClass::Heap, to, from, offset: offset + chunk.skip, at: at + chunk.skip, len: chunk.len }
            }));
            return None;
        };
        let spans: Vec<Span> = chunks
            .iter()
            .map(|chunk| {
                let (from, offset, at, _, in_place) = get(chunk.copy);
                Span { at: at + chunk.skip, from: from.as_raw() as usize, offset: offset + chunk.skip, len: chunk.len, in_place }
            })
            .collect();
        let mut counts = [1, spans.len() as u64, 0, 0, 0, 0];
        let copies = groups(&spans, most, start, &own, &mut counts);
        for (sum, n) in BRIDGED.iter().zip(counts) {
            sum.fetch_add(n, Relaxed);
        }
        if asked().merging {
            for (first, len) in copies {
                let (from, ..) = get(chunks[first].copy);
                out.push(CopyRef { class: CopyClass::Heap, to, from, offset: spans[first].offset, at: spans[first].at, len });
            }
            return None;
        }
        // The census: counted, and every chunk goes as it is. With the proof, the gaps a bridge would
        // have written go back to the caller, to be read from the card (`crate::bridgeproof`).
        for (span, chunk) in spans.iter().zip(&chunks) {
            let (from, ..) = get(chunk.copy);
            out.push(CopyRef { class: CopyClass::Heap, to, from, offset: span.offset, at: span.at, len: span.len });
        }
        return asked().proof.then(|| (start, gaps_of(&spans, &copies))).filter(|(_, gaps)| !gaps.is_empty());
    }
    out.extend((0..n).map(|i| {
        let (from, offset, at, len, _) = get(i);
        CopyRef { class: CopyClass::Heap, to, from, offset, at, len }
    }));
    None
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
    fn a_bridge_needs_a_gap_the_source_shares() {
        // Ends at 100 of the card buffer and 1100 of the source.
        assert_eq!(bridges(100, 1100, 164, 1164, 4095), Some(64));
        assert_eq!(bridges(100, 1100, 4195, 5195, 4095), Some(4095));
        // Touching copies are the emission's to join; a longer gap, a source that lies elsewhere, a
        // copy that begins before the first ends: none is a bridge.
        assert_eq!(bridges(100, 1100, 100, 1100, 4095), None);
        assert_eq!(bridges(100, 1100, 4196, 5196, 4095), None);
        assert_eq!(bridges(100, 1100, 164, 1165, 4095), None);
        assert_eq!(bridges(100, 1100, 164, 64, 4095), None);
        assert_eq!(bridges(100, 1100, 99, 1099, 4095), None);
        assert_eq!(bridges(100, 1100, 164, 1164, 63), None);
        assert_eq!(bridges(u64::MAX - 1, 5, u64::MAX, 6, 4095), Some(1));
    }

    fn span(at: u64, from: usize, offset: u64, len: u64, in_place: bool) -> Span {
        Span { at, from, offset, len, in_place }
    }

    #[test]
    fn neighbours_in_place_become_one_copy() {
        // Three write-backs of one section, 36 and 200 bytes apart; the source lies 1000 further on.
        let spans = [span(0, 7, 1000, 28, true), span(64, 7, 1064, 100, true), span(364, 7, 1364, 36, true)];
        let mut counts = [0; 6];
        assert_eq!(groups(&spans, 4095, 0x10_0000, &[(0x90_0000, 0xa0_0000)], &mut counts), [(0, 400)]);
        assert_eq!(counts, [0, 0, 2, 236, 0, 0]);
        // With a limit of 64 bytes only the first two.
        let mut counts = [0; 6];
        assert_eq!(groups(&spans, 64, 0x10_0000, &[(0x90_0000, 0xa0_0000)], &mut counts), [(0, 164), (2, 36)]);
        assert_eq!(counts, [0, 0, 1, 36, 0, 0]);
    }

    #[test]
    fn the_gaps_of_the_copies_are_what_lies_between_their_chunks() {
        let spans = [span(0, 7, 1000, 28, true), span(64, 7, 1064, 100, true), span(364, 7, 1364, 36, true), span(9000, 7, 10000, 8, true)];
        let mut counts = [0; 6];
        let copies = groups(&spans, 4095, 0x10_0000, &[(0x90_0000, 0xa0_0000)], &mut counts);
        assert_eq!(copies, [(0, 400), (3, 8)]);
        let gaps = gaps_of(&spans, &copies);
        assert_eq!(gaps, [(28, 36), (164, 200)]);
        assert_eq!((gaps.len() as u64, gaps.iter().map(|g| g.1).sum::<u64>()), (counts[2], counts[3]));
        // Nothing bridged: no gap.
        let mut counts = [0; 6];
        let copies = groups(&spans, 16, 0x10_0000, &[(0x90_0000, 0xa0_0000)], &mut counts);
        assert!(gaps_of(&spans, &copies).is_empty());
        assert!(gaps_of(&[], &[]).is_empty());
    }

    #[test]
    fn what_is_not_title_memory_in_one_piece_is_left_apart() {
        let own = [(0x90_0000usize, 0xa0_0000usize)];
        let run = |spans: &[Span]| {
            let mut counts = [0; 6];
            (groups(spans, 4095, 0x10_0000, &own, &mut counts).len(), counts)
        };
        // Bytes taken into upload memory on either side.
        assert_eq!(run(&[span(0, 7, 1000, 28, false), span(64, 7, 1064, 100, true)]).0, 2);
        assert_eq!(run(&[span(0, 7, 1000, 28, true), span(64, 7, 1064, 100, false)]).0, 2);
        // A copy of upload memory between two in place.
        assert_eq!(run(&[span(0, 7, 1000, 28, true), span(30, 9, 0, 10, false), span(64, 7, 1064, 100, true)]).0, 3);
        // Another placed buffer; the same buffer where the source is not as far on as the destination.
        assert_eq!(run(&[span(0, 7, 1000, 28, true), span(64, 8, 1064, 100, true)]).0, 2);
        assert_eq!(run(&[span(0, 7, 1000, 28, true), span(64, 7, 1068, 100, true)]).0, 2);
        assert_eq!(run(&[span(0, 7, 1000, 28, true), span(64, 7, 0, 100, true)]).0, 2);
    }

    #[test]
    fn the_cards_own_ranges_are_never_written() {
        // The heap begins at 0x10_0000; the card's own range begins 0x1000 into it.
        let own = [(0x10_1000usize, 0x10_2000usize)];
        // An announcement cut around the card's range (`heapfeed::outside`): its two parts stay two.
        let around = [span(0xf00, 7, 0xf00, 0x100, true), span(0x2000, 7, 0x2000, 0x100, true)];
        let mut counts = [0; 6];
        assert_eq!(groups(&around, 4095, 0x10_0000, &own, &mut counts).len(), 2);
        // (Its gap is a page: longer than any bridge. A range of the card's under a page long:)
        let own = [(0x10_1000usize, 0x10_1010usize)];
        let around = [span(0xf00, 7, 0xf00, 0x100, true), span(0x1010, 7, 0x1010, 0x100, true)];
        let mut counts = [0; 6];
        assert_eq!(groups(&around, 4095, 0x10_0000, &own, &mut counts), [(0, 0x100), (1, 0x100)]);
        assert_eq!(counts[4], 1);
        // A gap that only touches the card's range on either side is bridged.
        let beside = [span(0xe00, 7, 0xe00, 0x100, true), span(0xf80, 7, 0xf80, 0x80, true)];
        let mut counts = [0; 6];
        assert_eq!(groups(&beside, 4095, 0x10_0000, &own, &mut counts), [(0, 0x200)]);
        let beside = [span(0x1010, 7, 0x1010, 0x10, true), span(0x1040, 7, 0x1040, 0x10, true)];
        let mut counts = [0; 6];
        assert_eq!(groups(&beside, 4095, 0x10_0000, &own, &mut counts), [(0, 0x40)]);
    }

    #[test]
    fn a_send_bridges_no_more_than_its_most() {
        // 400 copies 4000 bytes apart: 1 MiB of gaps is 262 of them.
        let spans: Vec<Span> = (0..400).map(|i| span(i * 4096, 7, i * 4096, 96, true)).collect();
        let mut counts = [0; 6];
        let out = groups(&spans, 4095, 0x10_0000, &[(0x9000_0000, 0xa000_0000)], &mut counts);
        assert_eq!(counts[2], BRIDGE_SEND / 4000);
        assert!(counts[3] <= BRIDGE_SEND);
        assert_eq!(counts[5], 399 - counts[2]);
        assert_eq!(out.len() as u64, 400 - counts[2]);
    }

    /// Every byte a span carried is still carried from the same place of the same source; what the
    /// copies write beyond the spans is gaps between in-place neighbours of one source, each within
    /// the limit and outside the card's own ranges; the copies are apart and in order.
    #[test]
    fn bridged_copies_carry_the_same_bytes_and_only_allowed_gaps() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let start = 0x40_0000usize;
        for round in 0..4000 {
            let most = [0, 1, 64, 512, 4095][round % 5];
            let mut spans = Vec::new();
            let mut at = next(64);
            for _ in 0..next(24) + 1 {
                let len = next(300) + 1;
                let from = 1 + next(3) as usize;
                // Mostly a section seen straight through one view; sometimes a source elsewhere.
                let offset = if next(8) == 0 { next(1 << 20) } else { at + 0x10_0000 * from as u64 };
                spans.push(span(at, from, offset, len, next(6) != 0));
                at += len + [0, 1, 17, 64, 300, 4095, 4096, 9000][next(8) as usize];
            }
            let own: Vec<(usize, usize)> = (0..next(3))
                .map(|k| {
                    let a = start + (next(at.max(1)) as usize / 3) * (k as usize + 1);
                    (a, a + 1 + next(600) as usize)
                })
                .collect();
            let mut own = own;
            own.sort_unstable();
            own.dedup_by(|b, a| b.0 < a.1);
            let mut counts = [0; 6];
            let out = groups(&spans, most, start, &own, &mut counts);
            let (mut end, mut gaps, mut bridged) = (0u64, 0u64, 0u64);
            for (k, &(first, len)) in out.iter().enumerate() {
                let last = out.get(k + 1).map_or(spans.len(), |next| next.0);
                let head = spans[first];
                assert!(head.at >= end && first < last, "round {round}");
                assert_eq!(head.at + len, spans[last - 1].at + spans[last - 1].len, "round {round}");
                end = head.at + len;
                for pair in spans[first..last].windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    let gap = b.at - (a.at + a.len);
                    assert!(a.in_place && b.in_place && a.from == b.from, "round {round}");
                    assert!(gap >= 1 && gap <= most, "round {round}");
                    let gap_at = start + (a.at + a.len) as usize;
                    assert!(!own.iter().any(|&(x, y)| x < gap_at + gap as usize && gap_at < y), "round {round}");
                    gaps += gap;
                    bridged += 1;
                }
                for s in &spans[first..last] {
                    assert_eq!((s.from, s.offset), (head.from, head.offset + (s.at - head.at)), "round {round}");
                }
            }
            assert_eq!((counts[2], counts[3]), (bridged, gaps), "round {round}");
            assert_eq!(out.len() as u64 + bridged, spans.len() as u64, "round {round}");
        }
    }

    #[test]
    fn invalid_ranges_use_the_original_planner() {
        assert!(plan(1, |_| (8, 0)).is_none());
        assert!(plan(1, |_| (u64::MAX, 1)).is_none());
    }
}
