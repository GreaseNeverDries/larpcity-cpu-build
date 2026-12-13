//! Local, `LARP_INPLACE_BRIDGE=proof` (`crate::heapcopies`): the proof that a bridge would give the
//! card the bytes it holds already, taken on the card itself, in play, with nothing merged.
//!
//! A bridge (`crate::heapcopies::groups`) would write the title's bytes between two neighbouring
//! in-place copies of a send into the fed heap's card buffer. Whether that can change what a shader
//! reads is one question: do those bytes differ from what the card buffer holds there? With `proof`
//! every gap a bridge would write is read back from the card buffer (a copy on the copy queue in a
//! list of its own behind the send's copies, none of which writes a gap; into a read-back buffer of
//! this module's) and compared, once the submission has finished, with the title's bytes as they
//! were when the send looked ([`Proof`]).
//!
//! What a difference is, by what happens next ([`Proof::drop`], [`line`]):
//! - the title's bytes there have changed again since the send: the title was writing them (bytes no
//!   list sent yet may depend on; a bridge would have carried a state the title had not finished);
//! - the title's bytes stand and the card's differ: kept by the gap's place, and when the same gap
//!   is read again, either the card has caught up (an announcement came after the send: the bridge
//!   would only have been early), or the card's bytes changed while the title's did not, or the card
//!   kept its own bytes: on the third time in a row that is a place where the card buffer is not
//!   title memory, the one kind a bridge would break. Its first cases are logged with their bytes.
//!
//! What passes (all three, over driving, a cutscene and an interior, with the switches that ship):
//! 1. no gap stood: the title's bytes standing and the card's differing ("STOOD" in the line);
//! 2. no gap outside the transient pool was being written by the title, differing ("the title was
//!    writing again") or not ("the same but written since": a bridge reads title memory when its copy
//!    runs, later than the send looked, so it would have carried other bytes than the card held);
//! 3. the gaps read back are the gaps the census counts (none dropped past the buffer, and the line
//!    of `crate::heapcopies` beside this one shows as many).
//! Then every bridge would have written what the card held already. Where gaps did stand, the first
//! are logged with their bytes, and the line says how many lie in the transient pool (pages a context
//! is still recording, announced when it lets go). It proves the scenes it ran in, no others.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

/// The bytes of a read-back buffer: a send's gaps are at most `crate::heapcopies`' `BRIDGE_SEND`.
pub(crate) const BUFFER: u64 = 1 << 20;

/// Read-back buffers not in use, each with where it is mapped.
static POOL: Mutex<Vec<(ID3D12Resource, usize)>> = Mutex::new(Vec::new());

const GAPS: usize = 0;
const BYTES: usize = 1;
const DIFFERENT: usize = 2;
const DIFFERENT_BYTES: usize = 3;
const MOVING: usize = 4;
const STANDING: usize = 5;
const NO_BUFFER: usize = 6;
const STANDING_TRANSIENT: usize = 7;
const MOVING_TRANSIENT: usize = 8;
const SAME_MOVED: usize = 9;
const SAME_MOVED_TRANSIENT: usize = 10;
const DROPPED: usize = 11;
/// Since the last line.
static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
const CAUGHT_UP: usize = 0;
const CARD_MOVED: usize = 1;
const KEPT: usize = 2;
const KEPT_BYTES: usize = 3;
const STOOD_EVER: usize = 4;
const STOOD_BYTES: usize = 5;
const READ_EVER: usize = 6;
const MOVING_EVER: usize = 7;
const SAME_MOVED_EVER: usize = 8;
const DROPPED_EVER: usize = 9;
/// Since the start (the two of the title writing: outside the transient pool only).
static TOTALS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// A gap whose bytes stood in title memory and differed on the card: the card's bytes then (a hash),
/// and how many times in a row the card was found with them.
struct Standing {
    card: u64,
    times: u32,
}
/// By the gap's place in the heap and its bytes.
static STOOD: Mutex<Option<HashMap<(u64, u32), Standing>>> = Mutex::new(None);
/// The most gaps kept ([`STOOD`]).
const STOOD_MOST: usize = 1 << 16;
/// How many times in a row the card keeps its own bytes before the gap is counted as not title memory.
const KEPT_AT: u32 = 3;

/// What one gap read back from the card was found to be ([`judge`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    /// The card holds the title's bytes: a bridge would change nothing.
    Same,
    /// The same, of a gap kept before as differing: a later copy brought the title's bytes.
    CaughtUp,
    /// They differ and the title has written the gap again since the send looked.
    Moving,
    /// They differ and the title's bytes stand: so many times in a row with these bytes on the card.
    Stood(u32),
    /// They differ, the title's bytes stand, and the card's are not those it held the time before.
    CardMoved,
}

/// Judges the gap `key` (its place in the heap, its bytes): `card` as read back, `then` the title's
/// bytes when the send looked, `stands` whether the title's bytes are still those now (asked only
/// where the two differ). `stood` keeps the gaps found differing with the title's bytes standing.
fn judge(stood: &mut HashMap<(u64, u32), Standing>, key: (u64, u32), card: &[u8], then: &[u8], stands: impl FnOnce() -> bool) -> Found {
    if card == then {
        return if stood.remove(&key).is_some() { Found::CaughtUp } else { Found::Same };
    }
    if !stands() {
        return Found::Moving;
    }
    let now = hash(card);
    match stood.get_mut(&key) {
        Some(s) if s.card == now => {
            s.times += 1;
            Found::Stood(s.times)
        }
        Some(s) => {
            *s = Standing { card: now, times: 1 };
            Found::CardMoved
        }
        None => {
            if stood.len() < STOOD_MOST {
                stood.insert(key, Standing { card: now, times: 1 });
            }
            Found::Stood(1)
        }
    }
}

fn hash(bytes: &[u8]) -> u64 {
    // FNV-1a: only to tell two readings of a few hundred bytes apart.
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Title bytes at `src` into `into`; zeros where neither read reaches them.
fn read(src: usize, into: &mut [u8]) {
    if !crate::safecopy::copy_known(src as *const u8, into.as_mut_ptr(), into.len())
        && !crate::host::read_title(src as *const u8, into)
    {
        into.fill(0);
    }
}

/// A read-back buffer of [`BUFFER`] bytes, mapped for its life.
fn buffer(device: &ID3D12Device) -> Option<(ID3D12Resource, usize)> {
    if let Some(kept) = POOL.lock().unwrap_or_else(|e| e.into_inner()).pop() {
        return Some(kept);
    }
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: BUFFER,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a read-back buffer.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut made) }
        .ok()?;
    let made = made?;
    let mut data = std::ptr::null_mut();
    // SAFETY: our read-back buffer, mapped for its life: read only once the copy into it has run.
    if unsafe { made.Map(0, None, Some(&mut data)) }.is_err() || data.is_null() {
        return None;
    }
    Some((made, data as usize))
}

/// Of `gaps` (place in the heap, bytes), those a read-back buffer holds together, their bytes, and
/// how many it does not hold (none while a send bridges no more than the buffer's bytes).
fn fitting(gaps: Vec<(u64, u64)>) -> (Vec<(u64, u32)>, u64, u64) {
    let mut kept: Vec<(u64, u32)> = Vec::with_capacity(gaps.len());
    let (mut bytes, mut dropped) = (0u64, 0u64);
    for (at, len) in gaps {
        if len == 0 {
            continue;
        }
        if bytes + len > BUFFER {
            dropped += 1;
            continue;
        }
        bytes += len;
        kept.push((at, len as u32));
    }
    (kept, bytes, dropped)
}

/// The gaps of one send that a bridge would write, on their way back from the card.
pub(crate) struct Proof {
    buffer: Option<(ID3D12Resource, usize)>,
    /// The heap's start in title memory.
    start: usize,
    /// (Place in the heap, bytes), in the order their bytes lie in `title` and in the buffer.
    gaps: Vec<(u64, u32)>,
    /// The title's bytes of the gaps when the send looked.
    title: Vec<u8>,
}

impl Proof {
    /// For `gaps` (place in the heap, bytes) of the heap that begins at `start` of title memory:
    /// their title bytes taken now and a buffer for the card's. `None` with no gap or no buffer.
    pub(crate) fn begin(device: &ID3D12Device, start: usize, gaps: Vec<(u64, u64)>) -> Option<Proof> {
        let (kept, bytes, dropped) = fitting(gaps);
        if dropped != 0 {
            COUNTS[DROPPED].fetch_add(dropped, Relaxed);
            TOTALS[DROPPED_EVER].fetch_add(dropped, Relaxed);
        }
        if kept.is_empty() {
            return None;
        }
        let Some(buffer) = buffer(device) else {
            COUNTS[NO_BUFFER].fetch_add(1, Relaxed);
            return None;
        };
        let mut title = vec![0u8; bytes as usize];
        let mut off = 0;
        for &(at, len) in &kept {
            read(start + at as usize, &mut title[off..off + len as usize]);
            off += len as usize;
        }
        Some(Proof { buffer: Some(buffer), start, gaps: kept, title })
    }

    /// The read-back buffer, and the copies to record into it from the card buffer: (offset in the
    /// read-back buffer, offset in the card buffer, bytes).
    pub(crate) fn copies(&self) -> (&ID3D12Resource, impl Iterator<Item = (u64, u64, u64)> + '_) {
        let mut off = 0u64;
        let copies = self.gaps.iter().map(move |&(at, len)| {
            let copy = (off, at, u64::from(len));
            off += u64::from(len);
            copy
        });
        (&self.buffer.as_ref().expect("held until the drop").0, copies)
    }

    /// The copies did not go: nothing to compare.
    pub(crate) fn abandon(mut self) {
        self.gaps.clear();
    }
}

impl Drop for Proof {
    /// The submission behind the copies has finished (`crate::host::retire`): the card's bytes are
    /// in the buffer.
    fn drop(&mut self) {
        let Some((buffer, data)) = self.buffer.take() else { return };
        if !self.gaps.is_empty() {
            // SAFETY: the buffer is mapped for its life and holds `title.len()` bytes or more; the
            // copies into it ran before the submission this was retired behind finished.
            let card = unsafe { std::slice::from_raw_parts(data as *const u8, self.title.len()) };
            let transient = crate::heapfeed::transient();
            let mut stood = STOOD.lock().unwrap_or_else(|e| e.into_inner());
            let stood = stood.get_or_insert_with(HashMap::new);
            let mut now = Vec::new();
            let mut off = 0;
            for &(at, len) in &self.gaps {
                let n = len as usize;
                let (c, t) = (&card[off..off + n], &self.title[off..off + n]);
                off += n;
                COUNTS[GAPS].fetch_add(1, Relaxed);
                COUNTS[BYTES].fetch_add(u64::from(len), Relaxed);
                TOTALS[READ_EVER].fetch_add(1, Relaxed);
                let address = self.start + at as usize;
                let found = judge(stood, (at, len), c, t, || {
                    now.clear();
                    now.resize(n, 0);
                    read(address, &mut now);
                    now == t
                });
                let in_transient = address < transient.1 && address + n > transient.0;
                if matches!(found, Found::Same | Found::CaughtUp) {
                    if found == Found::CaughtUp {
                        TOTALS[CAUGHT_UP].fetch_add(1, Relaxed);
                    }
                    // The same when the send looked: but a bridge reads title memory when its copy
                    // runs. Written since = it could have carried other bytes than the card held.
                    now.clear();
                    now.resize(n, 0);
                    read(address, &mut now);
                    if now != t {
                        COUNTS[SAME_MOVED].fetch_add(1, Relaxed);
                        COUNTS[SAME_MOVED_TRANSIENT].fetch_add(u64::from(in_transient), Relaxed);
                        TOTALS[SAME_MOVED_EVER].fetch_add(u64::from(!in_transient), Relaxed);
                    }
                    continue;
                }
                let differing = c.iter().zip(t).filter(|(a, b)| a != b).count() as u64;
                COUNTS[DIFFERENT].fetch_add(1, Relaxed);
                COUNTS[DIFFERENT_BYTES].fetch_add(differing, Relaxed);
                let first = c.iter().zip(t).position(|(a, b)| a != b).unwrap_or(0);
                let end = (first + 16).min(n);
                match found {
                    Found::Moving => {
                        COUNTS[MOVING].fetch_add(1, Relaxed);
                        COUNTS[MOVING_TRANSIENT].fetch_add(u64::from(in_transient), Relaxed);
                        TOTALS[MOVING_EVER].fetch_add(u64::from(!in_transient), Relaxed);
                    }
                    Found::CardMoved => {
                        COUNTS[STANDING].fetch_add(1, Relaxed);
                        COUNTS[STANDING_TRANSIENT].fetch_add(u64::from(in_transient), Relaxed);
                        TOTALS[CARD_MOVED].fetch_add(1, Relaxed);
                    }
                    Found::Stood(times) => {
                        COUNTS[STANDING].fetch_add(1, Relaxed);
                        COUNTS[STANDING_TRANSIENT].fetch_add(u64::from(in_transient), Relaxed);
                        if times == 1 {
                            TOTALS[STOOD_BYTES].fetch_add(differing, Relaxed);
                            if TOTALS[STOOD_EVER].fetch_add(1, Relaxed) < 32 {
                                tracing::info!(
                                    "bridge proof: at +{at:#x} of the heap ({len} bytes between two in-place copies{}) the card's \
                                     bytes are not the title's, which stand: {differing} differ; from byte {first}: the card {:02x?}, \
                                     the title {:02x?}",
                                    if in_transient { ", in the transient pool" } else { "" },
                                    &c[first..end],
                                    &t[first..end]
                                );
                            }
                        }
                        if times == KEPT_AT {
                            TOTALS[KEPT_BYTES].fetch_add(differing, Relaxed);
                            if TOTALS[KEPT].fetch_add(1, Relaxed) < 24 {
                                tracing::warn!(
                                    "bridge proof: at +{at:#x} of the heap ({len} bytes between two in-place copies{}) the card kept \
                                     bytes that are not the title's {KEPT_AT} times in a row, {differing} of them differing; from byte \
                                     {first}: the card {:02x?}, the title {:02x?} (a bridge would write the title's over them)",
                                    if in_transient { ", in the transient pool" } else { "" },
                                    &c[first..end],
                                    &t[first..end]
                                );
                            }
                        }
                    }
                    Found::Same | Found::CaughtUp => {}
                }
            }
        }
        POOL.lock().unwrap_or_else(|e| e.into_inner()).push((buffer, data));
    }
}

/// The proof's line, a frame, with the bridges' (`crate::heapcopies::line`).
pub(crate) fn line(frames: f64) {
    let c = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    let t = TOTALS.each_ref().map(|c| c.load(Relaxed));
    if c[GAPS] == 0 && c[NO_BUFFER] == 0 && c[DROPPED] == 0 {
        return;
    }
    let waiting = STOOD.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashMap::len);
    let per = |v: u64| v as f64 / frames;
    tracing::info!(
        "bridge proof (LARP_INPLACE_BRIDGE=proof), a frame: {:.1} gaps read back from the card ({:.1} KB; {:.2} not read: past \
         the buffer); the card held the title's bytes in all but {:.2} ({:.1} bytes differing): {:.2} the title was writing \
         again ({:.2} in the transient pool), {:.2} stood ({:.2} in the transient pool); the same but written since {:.2} \
         ({:.2} in the transient pool); SINCE THE START, of {} gaps read: STOOD {} ({} bytes differing), WRITTEN BY THE TITLE \
         MEANWHILE OUTSIDE THE TRANSIENT POOL {} differing + {} the same, NOT READ {} (all 0 = every bridge would have written \
         what the card held); of those that stood: {} caught up by a later copy, {} with the card's bytes changed meanwhile, \
         {} waiting to be read again, the card kept its own bytes {KEPT_AT} times in a row at {} ({} bytes); sends with no \
         read-back buffer {}",
        per(c[GAPS]),
        per(c[BYTES]) / 1e3,
        per(c[DROPPED]),
        per(c[DIFFERENT]),
        per(c[DIFFERENT_BYTES]),
        per(c[MOVING]),
        per(c[MOVING_TRANSIENT]),
        per(c[STANDING]),
        per(c[STANDING_TRANSIENT]),
        per(c[SAME_MOVED]),
        per(c[SAME_MOVED_TRANSIENT]),
        t[READ_EVER],
        t[STOOD_EVER],
        t[STOOD_BYTES],
        t[MOVING_EVER],
        t[SAME_MOVED_EVER],
        t[DROPPED_EVER],
        t[CAUGHT_UP],
        t[CARD_MOVED],
        waiting,
        t[KEPT],
        t[KEPT_BYTES],
        c[NO_BUFFER]
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cards_bytes_are_the_titles() {
        let mut stood = HashMap::new();
        assert_eq!(judge(&mut stood, (64, 4), &[1, 2, 3, 4], &[1, 2, 3, 4], || panic!("not asked")), Found::Same);
        assert!(stood.is_empty());
    }

    #[test]
    fn a_gap_the_title_is_writing_is_not_kept() {
        let mut stood = HashMap::new();
        assert_eq!(judge(&mut stood, (64, 4), &[0; 4], &[1, 2, 3, 4], || false), Found::Moving);
        assert!(stood.is_empty());
    }

    #[test]
    fn a_standing_gap_is_counted_each_time_the_card_keeps_its_bytes() {
        let mut stood = HashMap::new();
        for times in 1..=4 {
            assert_eq!(judge(&mut stood, (64, 4), &[9, 9, 9, 9], &[1, 2, 3, 4], || true), Found::Stood(times));
        }
        // Another gap is its own.
        assert_eq!(judge(&mut stood, (128, 4), &[9, 9, 9, 9], &[1, 2, 3, 4], || true), Found::Stood(1));
        // The same place with other bytes between the copies is another gap too.
        assert_eq!(judge(&mut stood, (64, 3), &[9, 9, 9], &[1, 2, 3], || true), Found::Stood(1));
    }

    #[test]
    fn the_cards_bytes_changing_starts_the_count_again() {
        let mut stood = HashMap::new();
        assert_eq!(judge(&mut stood, (64, 2), &[9, 9], &[1, 2], || true), Found::Stood(1));
        assert_eq!(judge(&mut stood, (64, 2), &[9, 9], &[1, 2], || true), Found::Stood(2));
        assert_eq!(judge(&mut stood, (64, 2), &[8, 8], &[1, 2], || true), Found::CardMoved);
        assert_eq!(judge(&mut stood, (64, 2), &[8, 8], &[1, 2], || true), Found::Stood(2));
    }

    #[test]
    fn a_later_copy_catches_the_card_up() {
        let mut stood = HashMap::new();
        assert_eq!(judge(&mut stood, (64, 2), &[9, 9], &[1, 2], || true), Found::Stood(1));
        assert_eq!(judge(&mut stood, (64, 2), &[1, 2], &[1, 2], || panic!("not asked")), Found::CaughtUp);
        assert!(stood.is_empty());
        assert_eq!(judge(&mut stood, (64, 2), &[1, 2], &[1, 2], || panic!("not asked")), Found::Same);
    }

    #[test]
    fn a_moving_gap_leaves_what_stood_as_it_was() {
        let mut stood = HashMap::new();
        assert_eq!(judge(&mut stood, (64, 2), &[9, 9], &[1, 2], || true), Found::Stood(1));
        assert_eq!(judge(&mut stood, (64, 2), &[9, 9], &[5, 6], || false), Found::Moving);
        assert_eq!(judge(&mut stood, (64, 2), &[9, 9], &[1, 2], || true), Found::Stood(2));
    }

    #[test]
    fn a_proof_keeps_only_the_gaps_its_buffer_holds() {
        assert_eq!(fitting(vec![(0, 0), (16, BUFFER), (4096, 8), (8192, 16)]), (vec![(16, BUFFER as u32)], BUFFER, 2));
        assert_eq!(fitting(vec![(16, BUFFER - 8), (4096, 16), (8192, 8)]), (vec![(16, (BUFFER - 8) as u32), (8192, 8)], BUFFER, 1));
        assert_eq!(fitting(Vec::new()), (Vec::new(), 0, 0));
    }
}
