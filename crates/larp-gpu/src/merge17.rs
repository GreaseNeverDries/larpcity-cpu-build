//! Local (merge 17, 2026-12-13): upstream changes to what reaches the card that this rig keeps as they were
//! before the merge until an on-card proof, each behind a switch, and counts of how often each would act.
//!
//! Why: the first start of the merged build (`2f48c856`, everything as upstream ships it) ended in a removed
//! graphics device after 8 minutes of gameplay (the card stopped finishing work; Windows nvlddmkm 153 and
//! LiveKernelEvent 141). Which command hung was not found. These are the merged changes that alter what the
//! card is given, all landed upstream on the day of the merge:
//!
//! - `LARP_HEAP_TAKEN_SKIP` (#5071; `1` is upstream's way): the heap pass leaves a slot it was told to look at
//!   alone, and lets the pick's copy go, when its watched range touches memory the card took, the title did
//!   not write the slot and no registered buffer covers it (`crate::draw`). Unset: every named slot is looked
//!   at, as before the merge; one pass in [`SAMPLE`] counts how many slots upstream's way would have left.
//! - `LARP_PIECE_BOUND` (#5071; `1` is upstream's way): a lookup that meets the pieces' reservation answers
//!   only if the piece's buffer reaches the lookup's end, and one that starts below the reservation is
//!   answered by the piece too (`crate::shadow::found`). Unset: as before the merge; both cases are counted.
//! - `LARP_FOOTPRINTS` (#6494; `new` is upstream's way): `GetCopyableFootprints` places subresources relative
//!   to the caller's base, answers the depth and stencil planes of a depth format (R32 / R8, 512-byte rows)
//!   and the packed 2x1 formats by their block (`crate::resource`). Unset: the answers as before the merge;
//!   calls where the two differ are counted.
//!
//! - `LARP_GRAPHICS_TURN` (#6189; `turn` is upstream's way): calls on the graphics queue and the Present take
//!   turns through a flag and a condition variable, no lock held across the driver's call
//!   (`crate::host::GraphicsTurn`). Unset: one lock held across the call, as before the merge. This is the one
//!   merged change on the path of every submission and Present that the first start's counts did not clear
//!   (`ef9c6f92`, 12-13 16:24: none of the three above had acted once in 76,000 sampled slots, and the title
//!   had not called `GetCopyableFootprints` at all).
//! - With `LARP_HEAP_TAKEN_SKIP` unset, the release of a taken buffer tells the heap pass each let-go copy's
//!   own range as before the merge, not upstream's whole released range (`crate::shadow::let_go_taken`);
//!   releases where the two differ are counted.
//! - `LARP_FG_FLIGHT` (#6189; `flight` is upstream's way; ON unless `off` again since 2026-12-14, see
//!   [`fg_flight`]; it was OFF unless asked from 2026-12-13 22:45 to then (`fcfa2b6d` to `d31a5b9b`), and on
//!   unless `off` before. Why it was turned off, which the shader heap at 512 MiB explains better: both sessions that ended in a removed device with no hang, `bed1e5d9` 17:52 and
//!   `9585afef` 22:04, ran with it on, and `53e2483b`, which has no such removal on record, sends these lists
//!   the old way): our frame generation's lists (`Host::run_own_after`, which
//!   upstream does not have) go to the card as numbered submissions the way upstream's `Host::run_own` does
//!   since #6189, so nothing given to `crate::host::retire` is let go while one of them still runs. Before, they
//!   were no submissions: with none of the title's in the air, `retire` let its object go at once, under a
//!   list of ours that might still read it (the title's planes and presented texture). The hang of 12-09,
//!   12-10, 12-13 12:12, 15:27 and 16:26 (always nvlddmkm 153, the same event data) is the kind of failure
//!   that gives; whether it is that failure is not proven. Counted: our lists sent this way, and the objects
//!   kept only because one of them was still in the air (each would have been let go at once before), with
//!   their kinds.
//!
//! - `LARP_MIP_WAVES` (#4404; `waves` is upstream's way): the mip sends' independent barriers are grouped
//!   into waves (`crate::host::emit_mips_waves`). Unset: each upload or copy is a wave of its own, which is
//!   the order of barriers and copies before the merge. It came in with merge 17 without a switch; it is a
//!   change to what the card is given and stays off until an on-card proof.
//!
//! The tests of this crate run upstream's ways (they are upstream's tests).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Slots the heap pass left alone (upstream's way), or would have (a sampled pass of ours).
pub(crate) const HEAP_SKIPS: usize = 0;
/// Of them, those whose pick held a copy (upstream's way lets it go).
pub(crate) const HEAP_SKIP_COPIES: usize = 1;
/// Passes sampled, and the slots they looked at.
pub(crate) const HEAP_SAMPLED: usize = 2;
pub(crate) const HEAP_SAMPLED_SLOTS: usize = 3;
/// Lookups of a piece's address that reach past the piece's buffer (upstream's way: no answer).
pub(crate) const PIECE_SHORT: usize = 4;
/// Lookups that start below the pieces' reservation and reach into it (upstream's way: the piece or nothing).
pub(crate) const PIECE_BELOW: usize = 5;
/// `GetCopyableFootprints` calls; with a base that is no multiple of 512; subresources asked of a depth
/// format; of a plane past the first; of a packed 2x1 format.
pub(crate) const FOOT_CALLS: usize = 6;
pub(crate) const FOOT_UNALIGNED: usize = 7;
pub(crate) const FOOT_DEPTH: usize = 8;
pub(crate) const FOOT_PLANE: usize = 9;
pub(crate) const FOOT_PACKED: usize = 10;
/// Releases of a taken buffer where upstream's way names a range ours does not.
pub(crate) const TAKEN_WIDER: usize = 11;
/// Frame generation's lists sent as numbered submissions.
pub(crate) const FG_FLIGHTS: usize = 12;
/// Objects kept only because such a list was still in the air.
pub(crate) const FG_HELD: usize = 13;
/// Microseconds such lists waited for the submission lock (the title's submission going out).
pub(crate) const FG_WAIT_US: usize = 14;

const N: usize = 15;

/// The longest such wait since the last line, microseconds.
static FG_WAIT_MAX: AtomicU64 = AtomicU64::new(0);

/// A frame generation list waited `d` for the submission lock.
pub(crate) fn fg_waited(d: std::time::Duration) {
    let us = d.as_micros() as u64;
    count(FG_WAIT_US, us);
    FG_WAIT_MAX.fetch_max(us, Relaxed);
}

/// The number of the newest frame generation list sent, and of the first of the unbroken run of them it ends.
static FG_LAST: AtomicU64 = AtomicU64::new(0);
static FG_RUN: AtomicU64 = AtomicU64::new(0);
/// The kinds of the objects counted under [`FG_HELD`], the first sixteen, with how many of each.
static FG_KINDS: std::sync::Mutex<Vec<(&'static str, u64)>> = std::sync::Mutex::new(Vec::new());

/// A frame generation list went out as submission `number` (under the submission lock).
pub(crate) fn fg_sent(number: u64) {
    if FG_LAST.swap(number, Relaxed) + 1 != number {
        FG_RUN.store(number, Relaxed);
    }
    count(FG_FLIGHTS, 1);
}

/// An object of kind `kind` is kept for submission `started`, the newest started, of which `finished` is the
/// last finished: counted if all that is still in the air are lists of frame generation.
#[inline]
pub(crate) fn kept(started: u64, finished: u64, kind: &'static str) {
    if started != FG_LAST.load(Relaxed) || finished + 1 < FG_RUN.load(Relaxed) {
        return;
    }
    count(FG_HELD, 1);
    let mut kinds = FG_KINDS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = kinds.iter_mut().find(|k| std::ptr::eq(k.0, kind)) {
        k.1 += 1;
    } else if kinds.len() < 16 {
        kinds.push((kind, 1));
    }
}
static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
static SAID: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

/// One heap pass in this many is sampled while `LARP_HEAP_TAKEN_SKIP` is unset.
pub(crate) const SAMPLE: u64 = 64;

#[inline]
pub(crate) fn count(what: usize, n: u64) {
    COUNTS[what].fetch_add(n, Relaxed);
}

fn asked(name: &str, word: &str) -> bool {
    std::env::var(name).is_ok_and(|v| {
        let v = v.trim();
        v == word || v == "1" || v.eq_ignore_ascii_case("on")
    })
}

/// Whether the heap pass leaves slots over taken memory alone (upstream #5071).
pub(crate) fn heap_taken_skip() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    cfg!(test) || *ON.get_or_init(|| asked("LARP_HEAP_TAKEN_SKIP", "skip"))
}

/// Whether a piece's answer is bounded by its buffer (upstream #5071).
pub(crate) fn piece_bound() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    cfg!(test) || *ON.get_or_init(|| asked("LARP_PIECE_BOUND", "bound"))
}

/// Whether `GetCopyableFootprints` answers upstream's new way (#6494).
pub(crate) fn footprints_new() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    cfg!(test) || *ON.get_or_init(|| asked("LARP_FOOTPRINTS", "new"))
}

/// Whether the graphics queue's calls take turns without a lock across the driver's call (upstream #6189).
pub(crate) fn graphics_turn() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    cfg!(test) || *ON.get_or_init(|| asked("LARP_GRAPHICS_TURN", "turn"))
}

/// Whether frame generation's lists are numbered submissions (upstream #6189's way, on our path). ON unless
/// `LARP_FG_FLIGHT` is `off` / `0` (2026-12-14: the one hang at a 2048 MiB shader heap, `fcfa2b6d` 00:35, ran
/// with these lists sent the old way; none in 131 min of the user's play with them numbered. The removals and
/// 8-minute hangs of 12-13 were the NVIDIA shader heap at 512 MiB, whichever way these lists went).
pub(crate) fn fg_flight() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    cfg!(test)
        || *ON.get_or_init(|| {
            !std::env::var("LARP_FG_FLIGHT").is_ok_and(|v| {
                let v = v.trim();
                v == "0" || v.eq_ignore_ascii_case("off")
            })
        })
}

/// Whether the mip sends group independent barriers into waves (upstream #4404).
pub(crate) fn mip_waves() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    cfg!(test) || *ON.get_or_init(|| asked("LARP_MIP_WAVES", "waves"))
}

/// With the frame line: the counts since the last line, while any moved, and the ways once at the first.
pub(crate) fn line() {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        tracing::info!(
            heap_taken_skip = heap_taken_skip(),
            piece_bound = piece_bound(),
            footprints_new = footprints_new(),
            graphics_turn = graphics_turn(),
            fg_flight = fg_flight(),
            mip_waves = mip_waves(),
            "merge 17's switches (false: as before the merge; LARP_HEAP_TAKEN_SKIP, LARP_PIECE_BOUND, LARP_FOOTPRINTS, LARP_GRAPHICS_TURN, LARP_MIP_WAVES; LARP_FG_FLIGHT is true unless off)"
        );
    });
    let mut d = [0u64; N];
    let mut total = [0u64; N];
    for i in 0..N {
        total[i] = COUNTS[i].load(Relaxed);
        d[i] = total[i] - SAID[i].swap(total[i], Relaxed);
    }
    // The sampled passes alone are no news.
    let news = d.iter().enumerate().any(|(i, &n)| n != 0 && i != HEAP_SAMPLED && i != HEAP_SAMPLED_SLOTS && i != FOOT_CALLS && i != FG_FLIGHTS && i != FG_WAIT_US);
    // Without news: once in 60 lines (five minutes), for the totals.
    static LINES: AtomicU64 = AtomicU64::new(0);
    if !news && LINES.fetch_add(1, Relaxed) % 60 != 59 {
        return;
    }
    let kinds = {
        let kinds = FG_KINDS.lock().unwrap_or_else(|e| e.into_inner());
        let mut said: Vec<String> = kinds.iter().map(|(kind, n)| format!("{n} {kind}")).collect();
        if said.is_empty() {
            said.push("none".into());
        }
        said.join(", ")
    };
    tracing::info!(
        "merge 17's counts since the last line (since the start): heap pass slots over taken memory {} ({}), of them \
         holding a copy {} ({}), in {} ({}) passes{} of {} ({}) slots; piece lookups past the piece's buffer {} ({}), \
         from below the reservation {} ({}); GetCopyableFootprints calls {} ({}), base off 512 {} ({}), depth \
         format subresources {} ({}), planes past the first {} ({}), packed 2x1 {} ({}); releases of a taken buffer \
         upstream's way names wider {} ({}); frame generation lists sent as \
         numbered submissions {} ({}), objects kept only for one of them {} ({}) of kinds {}; \
         those lists waited for the submission lock {} us in all ({}), longest {} us",
        d[HEAP_SKIPS],
        total[HEAP_SKIPS],
        d[HEAP_SKIP_COPIES],
        total[HEAP_SKIP_COPIES],
        d[HEAP_SAMPLED],
        total[HEAP_SAMPLED],
        if heap_taken_skip() { "" } else { " sampled (one in 64)" },
        d[HEAP_SAMPLED_SLOTS],
        total[HEAP_SAMPLED_SLOTS],
        d[PIECE_SHORT],
        total[PIECE_SHORT],
        d[PIECE_BELOW],
        total[PIECE_BELOW],
        d[FOOT_CALLS],
        total[FOOT_CALLS],
        d[FOOT_UNALIGNED],
        total[FOOT_UNALIGNED],
        d[FOOT_DEPTH],
        total[FOOT_DEPTH],
        d[FOOT_PLANE],
        total[FOOT_PLANE],
        d[FOOT_PACKED],
        total[FOOT_PACKED],
        d[TAKEN_WIDER],
        total[TAKEN_WIDER],
        d[FG_FLIGHTS],
        total[FG_FLIGHTS],
        d[FG_HELD],
        total[FG_HELD],
        kinds,
        d[FG_WAIT_US],
        total[FG_WAIT_US],
        FG_WAIT_MAX.swap(0, Relaxed),
    );
}
