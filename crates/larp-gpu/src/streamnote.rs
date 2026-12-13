//! Local, not upstream. What streaming cost, in every build: beside a long frame's line
//! (`crate::lurch`) and in one line with each report while anything streamed.
//!
//! Why: the user sees short freezes and late textures while driving fast, and the long-frame lines
//! of a session named no wait of ours for most of them: one title thread ran for the whole frame.
//! Three things of ours run on a title thread while it streams and were timed in diagnostics builds
//! only: a loaded texture's detile at its hand-out (`crate::mips::hand_out_loaded`), its pages given
//! back at the place (`crate::streamed`), and the arena's commits under the pager's lock
//! (`crate::pager`); a fourth is a making thread's wait for upload room (`crate::pieces`). How late a
//! storage request is served (from the title's Submit to a worker, and to the status entry it
//! polls) was in no release line at all.
//!
//! Cost: per event two `Instant`s and a few relaxed adds; events are per loaded texture, per arena
//! commit and per storage request (hundreds a second in a burst).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// What is timed.
#[derive(Clone, Copy)]
pub enum Kind {
    /// A loaded texture detiled on the title's thread that places it; bytes: the texture's.
    Detile,
    /// Loaded textures' pages given back to the system at a place, on the title's thread; bytes: theirs.
    GivenUp,
    /// Arena pages committed or decommitted under the pager's lock, on the title's thread.
    Pages,
    /// A thread waiting for upload room (256 MiB wait for a submission).
    Room,
    /// A storage request, from the title's Submit of its queue to a worker taking it.
    Queued,
    /// A storage request run by a worker: read, decode and landing; bytes: its destination's.
    Served,
    /// The landing alone (a mip buffer's detile and its texture, on the worker).
    Landed,
    /// A storage status entry, from the title's Submit to its being written.
    Status,
    /// Upload memory got for a texture's bytes (`crate::texevents::upload_then`), on the asking
    /// thread: the wait for the queue's lock and, when the arena is used up, the making of a new
    /// one; bytes: memory made on the asking thread (none where the spare made ahead was taken).
    Upload,
}

const KINDS: usize = 9;
/// From here a time counts as late.
const LATE: Duration = Duration::from_millis(100);
const VERY_LATE: Duration = Duration::from_millis(500);

struct Counter {
    calls: AtomicU64,
    ns: AtomicU64,
    bytes: AtomicU64,
    late: AtomicU64,
    very_late: AtomicU64,
    /// The longest since the frame's mark, and the thread it ran on.
    frame: AtomicU64,
    thread: AtomicU64,
    /// The longest since the last line.
    line: AtomicU64,
}

impl Counter {
    const fn new() -> Self {
        Self {
            calls: AtomicU64::new(0),
            ns: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            late: AtomicU64::new(0),
            very_late: AtomicU64::new(0),
            frame: AtomicU64::new(0),
            thread: AtomicU64::new(0),
            line: AtomicU64::new(0),
        }
    }
}

static COUNTERS: [Counter; KINDS] = [const { Counter::new() }; KINDS];
/// Starts of a storage request that found the staging buffer full.
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// The most requests waiting for a worker after a submission, since the last line.
static DEPTH: AtomicU64 = AtomicU64::new(0);
/// Upload arenas taken from the spare made ahead (`crate::texevents`), since the last line.
static SPARES: AtomicU64 = AtomicU64::new(0);

/// An upload arena made ahead was taken in place of one made on the asking thread.
pub fn spare_taken() {
    SPARES.fetch_add(1, Relaxed);
}

#[cfg(windows)]
fn thread_id() -> u64 {
    // SAFETY: no arguments, no failure.
    u64::from(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() })
}

#[cfg(not(windows))]
fn thread_id() -> u64 {
    0
}

/// Counts one event of `kind` that took `took` over `bytes` bytes.
pub fn add(kind: Kind, took: Duration, bytes: u64) {
    let c = &COUNTERS[kind as usize];
    let ns = took.as_nanos().min(u128::from(u64::MAX)) as u64;
    c.calls.fetch_add(1, Relaxed);
    c.ns.fetch_add(ns, Relaxed);
    c.bytes.fetch_add(bytes, Relaxed);
    if took >= LATE {
        c.late.fetch_add(1, Relaxed);
        if took >= VERY_LATE {
            c.very_late.fetch_add(1, Relaxed);
        }
    }
    if c.frame.fetch_max(ns, Relaxed) < ns {
        c.thread.store(thread_id(), Relaxed);
    }
    c.line.fetch_max(ns, Relaxed);
}

/// Runs `f`, counted as one event of `kind` over `bytes` bytes.
pub fn timed<T>(kind: Kind, bytes: u64, f: impl FnOnce() -> T) -> T {
    let began = Instant::now();
    let out = f();
    add(kind, began.elapsed(), bytes);
    out
}

/// A storage request's start found the staging buffer full.
pub fn refused() {
    REFUSED.fetch_add(1, Relaxed);
}

/// `waiting` storage requests wait for a worker after a submission.
pub fn depth(waiting: usize) {
    DEPTH.fetch_max(waiting as u64, Relaxed);
}

/// A storage request's phases on its worker, in the order of `larp-hle`'s `dstorage::stats::Phase`.
pub const PHASES: usize = 5;
const PHASE_NAMES: [&str; PHASES] = ["reading", "inflating", "unpacking BCPack", "writing the destination", "the store"];
/// How a request was served, in the order of `dstorage::stats::Served`.
const SERVED_AS: [&str; 4] = ["plain", "decoded", "from the store", "failed"];
/// Workers' nanoseconds by phase, and requests and destination bytes by how they were served,
/// since the last line.
static PHASE_NS: [AtomicU64; PHASES] = [const { AtomicU64::new(0) }; PHASES];
static SERVED: [[AtomicU64; 2]; 4] = [const { [const { AtomicU64::new(0) }; 2] }; 4];
/// The request with the most time in its phases since the last line: that time (also in
/// `LONGEST_NS`, read without the lock), its phases, its destination bytes, how it was served.
static LONGEST: Mutex<(u64, [u64; PHASES], u64, usize)> = Mutex::new((0, [0; PHASES], 0, 0));
static LONGEST_NS: AtomicU64 = AtomicU64::new(0);

/// A storage request is done on its worker: served in way `served_as` (an index of
/// `dstorage::stats::Served`), `bytes` of destination, `spent` nanoseconds in each phase.
pub fn request(served_as: usize, bytes: u64, spent: [u64; PHASES]) {
    for (to, ns) in PHASE_NS.iter().zip(spent) {
        to.fetch_add(ns, Relaxed);
    }
    let served_as = served_as.min(SERVED_AS.len() - 1);
    SERVED[served_as][0].fetch_add(1, Relaxed);
    SERVED[served_as][1].fetch_add(bytes, Relaxed);
    let total: u64 = spent.iter().sum();
    if total > LONGEST_NS.load(Relaxed) {
        let mut longest = LONGEST.lock().unwrap_or_else(|e| e.into_inner());
        if total > longest.0 {
            *longest = (total, spent, bytes, served_as);
            LONGEST_NS.store(total, Relaxed);
        }
    }
}

/// The workers' line: where their time went and how the requests were served, since the last one.
fn report_workers() {
    let spent: [u64; PHASES] = std::array::from_fn(|i| PHASE_NS[i].swap(0, Relaxed));
    let served: [[u64; 2]; 4] = std::array::from_fn(|i| [SERVED[i][0].swap(0, Relaxed), SERVED[i][1].swap(0, Relaxed)]);
    let longest = {
        let mut longest = LONGEST.lock().unwrap_or_else(|e| e.into_inner());
        LONGEST_NS.store(0, Relaxed);
        std::mem::replace(&mut *longest, (0, [0; PHASES], 0, 0))
    };
    if served.iter().all(|s| s[0] == 0) {
        return;
    }
    let phases = |spent: &[u64; PHASES]| {
        PHASE_NAMES.iter().zip(spent).map(|(name, &ns)| format!("{name} {:.0}", ms(ns))).collect::<Vec<_>>().join(", ")
    };
    let ways = SERVED_AS
        .iter()
        .zip(&served)
        .map(|(name, s)| format!("{} {name} ({:.1} MB)", s[0], mb(s[1])))
        .collect::<Vec<_>>()
        .join(", ");
    tracing::info!(
        "storage workers since the last line (times in ms): {}; requests served: {ways}; the request longest in its \
         phases, {:.0}: {} ({:.1} MB, {})",
        phases(&spent),
        ms(longest.0),
        phases(&longest.1),
        mb(longest.2),
        SERVED_AS[longest.3],
    );
}

/// The counts at one moment: calls, nanoseconds and bytes by kind, and the refusals.
#[derive(Clone, Copy, Default)]
pub(crate) struct Mark {
    counts: [[u64; 3]; KINDS],
    refused: u64,
}

fn counts() -> Mark {
    let mut m = Mark { refused: REFUSED.load(Relaxed), ..Mark::default() };
    for (to, c) in m.counts.iter_mut().zip(&COUNTERS) {
        *to = [c.calls.load(Relaxed), c.ns.load(Relaxed), c.bytes.load(Relaxed)];
    }
    m
}

/// The counts now, for a frame that begins: its longest times start from zero.
pub(crate) fn mark() -> Mark {
    for c in &COUNTERS {
        c.frame.store(0, Relaxed);
    }
    counts()
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1_048_576.0
}

/// What streamed since `mark` (a frame's begin), for the long frame's line; empty if nothing did.
pub(crate) fn since(mark: &Mark) -> String {
    let now = counts();
    let mut parts = Vec::new();
    let on_title = [
        (Kind::Detile, "loaded textures detiled on the title's thread"),
        (Kind::GivenUp, "places giving their pages back"),
        (Kind::Pages, "arena commits and decommits"),
        (Kind::Room, "waits for upload room"),
        (Kind::Upload, "gets of upload memory"),
    ];
    for (kind, what) in on_title {
        let i = kind as usize;
        let n = now.counts[i][0].wrapping_sub(mark.counts[i][0]);
        if n == 0 {
            continue;
        }
        let c = &COUNTERS[i];
        let bytes = now.counts[i][2].wrapping_sub(mark.counts[i][2]);
        parts.push(format!(
            "{n} {what} {:.1} ms in all{}, the longest {:.1} ms on thread {}",
            ms(now.counts[i][1].wrapping_sub(mark.counts[i][1])),
            if bytes == 0 { String::new() } else { format!(" over {:.1} MB", mb(bytes)) },
            ms(c.frame.load(Relaxed)),
            c.thread.load(Relaxed),
        ));
    }
    let (q, s, t) = (Kind::Queued as usize, Kind::Served as usize, Kind::Status as usize);
    let served = now.counts[s][0].wrapping_sub(mark.counts[s][0]);
    let statuses = now.counts[t][0].wrapping_sub(mark.counts[t][0]);
    if served != 0 || statuses != 0 {
        parts.push(format!(
            "storage served {served} requests ({:.1} MB, {:.0} ms of workers' time, the longest wait for a worker \
             {:.0} ms) and wrote {statuses} status entries (the latest {:.0} ms after Submit), {} starts refused by a \
             full staging buffer",
            mb(now.counts[s][2].wrapping_sub(mark.counts[s][2])),
            ms(now.counts[s][1].wrapping_sub(mark.counts[s][1])),
            ms(COUNTERS[q].frame.load(Relaxed)),
            ms(COUNTERS[t].frame.load(Relaxed)),
            now.refused.wrapping_sub(mark.refused),
        ));
    }
    if parts.is_empty() { String::new() } else { format!("; streaming in it: {}", parts.join("; ")) }
}

/// The counts at the last line, with the late and very late ones by kind.
struct Last {
    mark: Mark,
    late: [[u64; 2]; KINDS],
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);

/// One line with each report (every five seconds) in which anything streamed.
pub(crate) fn report() {
    let now = counts();
    let mut late = [[0u64; 2]; KINDS];
    for (to, c) in late.iter_mut().zip(&COUNTERS) {
        *to = [c.late.load(Relaxed), c.very_late.load(Relaxed)];
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let before = last.replace(Last { mark: now, late });
    let before = before.unwrap_or(Last { mark: Mark::default(), late: [[0; 2]; KINDS] });
    drop(last);
    let d = |kind: Kind, j: usize| now.counts[kind as usize][j].wrapping_sub(before.mark.counts[kind as usize][j]);
    let over = |kind: Kind, j: usize| late[kind as usize][j].wrapping_sub(before.late[kind as usize][j]);
    let longest = |kind: Kind| ms(COUNTERS[kind as usize].line.swap(0, Relaxed));
    let depth = DEPTH.swap(0, Relaxed);
    // (Taken for every kind, so a quiet stretch leaves none behind.)
    let longest = [
        longest(Kind::Detile),
        longest(Kind::GivenUp),
        longest(Kind::Pages),
        longest(Kind::Room),
        longest(Kind::Queued),
        longest(Kind::Served),
        longest(Kind::Landed),
        longest(Kind::Status),
        longest(Kind::Upload),
    ];
    let spares = SPARES.swap(0, Relaxed);
    let any = [Kind::Detile, Kind::GivenUp, Kind::Pages, Kind::Room, Kind::Served, Kind::Status].iter().any(|&k| d(k, 0) != 0);
    if !any {
        return;
    }
    let mean = |kind: Kind| if d(kind, 0) == 0 { 0.0 } else { ms(d(kind, 1)) / d(kind, 0) as f64 };
    tracing::info!(
        "streaming since the last line (times in ms): storage served {} requests, {:.1} MB, in {:.0} of workers' time \
         ({:.0} of it landing, the longest request {:.0}); a request waited for a worker {:.1} on average, {:.0} at most, \
         {} of them 100 or more; {} status entries written {:.1} after Submit on average, {:.0} at most, {} of them 100 \
         or more and {} of those 500 or more; {} starts refused by a full staging buffer, {} requests waiting at most; \
         on the title's threads: {} loaded textures detiled in {:.1} ({:.1} MB, the longest {:.1}), {} places gave pages \
         back in {:.1} (the longest {:.1}), {} arena commits and decommits in {:.1} (the longest {:.1}), {} waits for \
         upload room in {:.0} (the longest {:.0}), {} gets of upload memory in {:.1} (the longest {:.1}; {:.0} MB made \
         on the asking thread, {} arenas taken from the spare made ahead)",
        d(Kind::Served, 0),
        mb(d(Kind::Served, 2)),
        ms(d(Kind::Served, 1)),
        ms(d(Kind::Landed, 1)),
        longest[Kind::Served as usize],
        mean(Kind::Queued),
        longest[Kind::Queued as usize],
        over(Kind::Queued, 0),
        d(Kind::Status, 0),
        mean(Kind::Status),
        longest[Kind::Status as usize],
        over(Kind::Status, 0),
        over(Kind::Status, 1),
        now.refused.wrapping_sub(before.mark.refused),
        depth,
        d(Kind::Detile, 0),
        ms(d(Kind::Detile, 1)),
        mb(d(Kind::Detile, 2)),
        longest[Kind::Detile as usize],
        d(Kind::GivenUp, 0),
        ms(d(Kind::GivenUp, 1)),
        longest[Kind::GivenUp as usize],
        d(Kind::Pages, 0),
        ms(d(Kind::Pages, 1)),
        longest[Kind::Pages as usize],
        d(Kind::Room, 0),
        ms(d(Kind::Room, 1)),
        longest[Kind::Room as usize],
        d(Kind::Upload, 0),
        ms(d(Kind::Upload, 1)),
        longest[Kind::Upload as usize],
        mb(d(Kind::Upload, 2)),
        spares,
    );
    report_workers();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frames_line_names_what_streamed_in_it_and_nothing_else() {
        // (The counters are the process's: other tests of this crate may add to them, so this
        // one only reads what it added itself and what cannot be there.)
        let before = mark();
        add(Kind::Detile, Duration::from_millis(7), 3 << 20);
        add(Kind::Detile, Duration::from_millis(2), 1 << 20);
        let said = since(&before);
        assert!(said.starts_with("; streaming in it: "), "{said}");
        assert!(said.contains("loaded textures detiled on the title's thread"), "{said}");
        let i = Kind::Detile as usize;
        let now = counts();
        assert!(now.counts[i][0] - before.counts[i][0] >= 2);
        assert!(now.counts[i][1] - before.counts[i][1] >= 9_000_000);
        assert!(now.counts[i][2] - before.counts[i][2] >= 4 << 20);
        assert!(COUNTERS[i].frame.load(Relaxed) >= 7_000_000);
    }

    #[test]
    fn the_longest_request_is_kept_with_its_phases() {
        // (More than any other test's or a real request's: an hour in one phase.)
        let spent = [1, 2, 3_600_000_000_000, 4, 5];
        request(1, 8 << 20, spent);
        request(2, 1 << 20, [1; PHASES]);
        let longest = *LONGEST.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(longest, (spent.iter().sum(), spent, 8 << 20, 1));
        // A way past the last one counts as the last (failed).
        let failed = SERVED[3][0].load(Relaxed);
        request(9, 0, [0; PHASES]);
        assert!(SERVED[3][0].load(Relaxed) > failed);
    }

    #[test]
    fn late_events_are_counted_from_100_and_500_ms() {
        let i = Kind::Status as usize;
        let (late, very) = (COUNTERS[i].late.load(Relaxed), COUNTERS[i].very_late.load(Relaxed));
        add(Kind::Status, Duration::from_millis(99), 0);
        add(Kind::Status, Duration::from_millis(100), 0);
        add(Kind::Status, Duration::from_millis(600), 0);
        assert_eq!(COUNTERS[i].late.load(Relaxed) - late, 2);
        assert_eq!(COUNTERS[i].very_late.load(Relaxed) - very, 1);
    }
}
