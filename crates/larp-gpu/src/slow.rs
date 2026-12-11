//! Local, not upstream; measuring only, never for play. Makes chosen places
//! take longer, to learn which of them the frame's length follows (a causal
//! profile: a place off the critical path can take longer and the frame
//! stays as it is).
//!
//! `LARP_SLOW_FILE=<path>`: a thread reads the file four times a second.
//! Its words: `present=<us>` (each title present), `execute=<us>` (each
//! title ExecuteCommandLists, on the calling thread, before anything else),
//! `submit=<us>` (each `Host::submit`, whichever thread makes it),
//! `draw=<ns>` (each draw or dispatch recorded). A missing file or word is
//! 0. Each change is said in the log, which dates the phases.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(crate) const PRESENT: usize = 0;
pub(crate) const SUBMIT: usize = 1;
pub(crate) const EXECUTE: usize = 2;
pub(crate) const DRAW: usize = 3;

static NS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let Some(path) = std::env::var_os("LARP_SLOW_FILE") else {
            return false;
        };
        let path = std::path::PathBuf::from(path);
        tracing::warn!(?path, "slow places: measuring only, never for play (LARP_SLOW_FILE)");
        std::thread::Builder::new()
            .name("larp-slow".into())
            .spawn(move || {
                let mut last = [u64::MAX; 4];
                loop {
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    let mut now = [0u64; 4];
                    for word in text.split_whitespace() {
                        let Some((key, value)) = word.split_once('=') else {
                            continue;
                        };
                        let Ok(value) = value.parse::<u64>() else {
                            continue;
                        };
                        match key {
                            "present" => now[PRESENT] = value * 1000,
                            "submit" => now[SUBMIT] = value * 1000,
                            "execute" => now[EXECUTE] = value * 1000,
                            "draw" => now[DRAW] = value,
                            _ => {}
                        }
                    }
                    if now != last {
                        for (i, ns) in now.iter().enumerate() {
                            NS[i].store(*ns, Relaxed);
                        }
                        tracing::info!(
                            present_us = now[PRESENT] / 1000,
                            submit_us = now[SUBMIT] / 1000,
                            execute_us = now[EXECUTE] / 1000,
                            draw_ns = now[DRAW],
                            "slow places: set"
                        );
                        last = now;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            })
            .is_ok()
    })
}

/// The parts of a recorded draw or dispatch that [`lap`] times (`LARP_SUBMIT_STAGES=1`).
pub(crate) const GAP: usize = 0;
pub(crate) const PIPELINE: usize = 1;
pub(crate) const BIND_START: usize = 2;
pub(crate) const TABLES: usize = 3;
pub(crate) const MEMORY: usize = 4;
pub(crate) const USER: usize = 5;
pub(crate) const VIEWS: usize = 6;
pub(crate) const INPUT: usize = 7;
pub(crate) const TARGETS: usize = 8;
pub(crate) const BEFORE_CALL: usize = 9;
pub(crate) const CALL: usize = 10;
pub(crate) const AFTER: usize = 11;
pub(crate) const SAMPLERS: usize = 12;
pub(crate) const VIEW_OURS: usize = 13;
pub(crate) const VIEW_STRIDES: usize = 14;
pub(crate) const VIEW_SHIFTS: usize = 15;
pub(crate) const VIEW_SRV: usize = 16;
pub(crate) const VIEW_CBV: usize = 17;
pub(crate) const LISTS_COUNTS: usize = 18;
pub(crate) const LISTS_STAND: usize = 19;
pub(crate) const LISTS_OWN: usize = 20;
pub(crate) const LISTS_PUT: usize = 21;
const LAPS: usize = 22;
const LAP_NAMES: [&str; LAPS] = [
    "between two records (under 100 us: the title's code and its other calls)",
    "pipeline found",
    "bind: heaps, root, pipeline",
    "lists: the rest (the view found)",
    "bind: memory",
    "bind: user data",
    "bind: root views written and the rest",
    "input buffers",
    "targets",
    "before the card's call",
    "the card's call",
    "after it",
    "bind: sampler tables (a stage without lists)",
    "root views: the layer's own and unset ones",
    "root views: the heap buffers' table",
    "root views: the view shifts",
    "root views: read views",
    "root views: constant buffers",
    "lists: live, seen, counts",
    "lists: a table's list stood or built",
    "lists: twins, byte views, own words",
    "lists: put, copied into one chunk",
];

/// Per thread: the draws and dispatches it recorded, and the processor ticks of each part; `seen`
/// is the line's own (what it had read at the last line). One writer, so plain loads and stores.
struct Mine {
    count: AtomicU64,
    ticks: [AtomicU64; LAPS],
    seen: [AtomicU64; LAPS],
    since: std::cell::Cell<u64>,
    thread: u32,
}

// SAFETY: `since` is read and written by the owning thread only ([`begin`], [`lap`]).
unsafe impl Sync for Mine {}

#[inline]
#[allow(unused_unsafe)]
fn ticks_now() -> u64 {
    // SAFETY: the instruction is there on every x86-64 processor.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// A draw or dispatch begins on this thread: the time since the last one ended is the gap.
#[inline]
pub(crate) fn begin() {
    if !crate::submitzones::times::counting() {
        return;
    }
    let _ = MINE.try_with(|mine| {
        let now = ticks_now();
        let since = mine.since.replace(now);
        let gap = now.wrapping_sub(since);
        // (About 100 us at 3.6 GHz: longer, and the thread was doing something else.)
        if since != 0 && gap < 360_000 {
            let a = &mine.ticks[GAP];
            a.store(a.load(Relaxed).wrapping_add(gap), Relaxed);
        }
    });
}

/// The time since the last [`begin`] or [`lap`] on this thread is `part`'s.
#[inline]
pub(crate) fn lap(part: usize) {
    if !crate::submitzones::times::counting() {
        return;
    }
    let _ = MINE.try_with(|mine| {
        let now = ticks_now();
        let since = mine.since.replace(now);
        if since != 0 {
            let a = &mine.ticks[part];
            a.store(a.load(Relaxed).wrapping_add(now.wrapping_sub(since)), Relaxed);
        }
    });
}

/// Counts for the line (`LARP_SUBMIT_STAGES=1`), a second: see [`COUNT_NAMES`].
pub(crate) const GUARD_FAULTS: usize = 0;
pub(crate) const GUARD_FAULT_NS: usize = 1;
pub(crate) const PROTECTS: usize = 2;
pub(crate) const OPENS: usize = 3;
pub(crate) const ASKS: usize = 4;
pub(crate) const MAP_CALLS: usize = 5;
pub(crate) const MAP_PAGES: usize = 6;
pub(crate) const MAP_NS: usize = 7;
pub(crate) const REMAP_NOTES: usize = 8;
pub(crate) const REMAP_NOTE_NS: usize = 9;
pub(crate) const MIP_UPLOADS: usize = 10;
pub(crate) const MIP_REGIONS: usize = 11;
pub(crate) const MIP_TEXTURES: usize = 12;
pub(crate) const MIP_SLOTS: usize = 13;
pub(crate) const HEAP_PASSES: usize = 14;
pub(crate) const HEAP_PASS_NS: usize = 15;
pub(crate) const HEAP_PASS_SLOTS: usize = 16;
pub(crate) const HEAP_PASS_SPANS: usize = 17;
pub(crate) const COPY_ASKED: usize = 18;
pub(crate) const COPY_RUNS: usize = 19;
pub(crate) const COPY_REGIONS: usize = 20;
pub(crate) const COPY_BYTES: usize = 21;
const COUNT_NAMES: [&str; 22] = [
    "write-guard faults",
    "ns in their handler",
    "runs of blocks made read-only",
    "runs of blocks opened",
    "askings of the kernel's write watch",
    "XMemMapPhysicalPages calls",
    "their 64 KiB pages",
    "ns in them",
    "remappings told to the card's side",
    "ns in its bookkeeping for them",
    "mip uploads sent",
    "their copy regions",
    "mip textures looked up or made for them",
    "slots made again after them",
    "heap passes",
    "ns in them",
    "buffer view slots they looked at",
    "spans of memory they asked to be brought up to date",
    "buffer copies asked of the copy queue",
    "their runs",
    "copy regions recorded for them",
    "bytes of them",
];
static COUNTS: [AtomicU64; 22] = [const { AtomicU64::new(0) }; 22];

/// The runtime's `XMemMapPhysicalPages` of `pages` pages took `ns` (`LARP_SUBMIT_STAGES=1` counts them).
pub fn mapping_took(pages: u64, ns: u64) {
    count(MAP_CALLS, 1);
    count(MAP_PAGES, pages);
    count(MAP_NS, ns);
}

/// Whether the line's counts are kept (the runtime asks before it reads the clock).
pub fn counting() -> bool {
    crate::submitzones::times::counting()
}

/// Adds `n` to count `i`, with the line on.
#[inline]
pub(crate) fn count(i: usize, n: u64) {
    if crate::submitzones::times::counting() {
        COUNTS[i].fetch_add(n, Relaxed);
    }
}

static THREADS: std::sync::Mutex<Vec<std::sync::Arc<Mine>>> = std::sync::Mutex::new(Vec::new());
static HITS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SPUN_NS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

thread_local! {
    static MINE: std::sync::Arc<Mine> = {
        // SAFETY: no arguments, no failure.
        let thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let mine = std::sync::Arc::new(Mine {
            count: AtomicU64::new(0),
            ticks: [const { AtomicU64::new(0) }; LAPS],
            seen: [const { AtomicU64::new(0) }; LAPS],
            since: std::cell::Cell::new(0),
            thread,
        });
        THREADS.lock().unwrap_or_else(|e| e.into_inner()).push(mine.clone());
        mine
    };
}

/// A draw or dispatch was recorded on this thread (`LARP_SUBMIT_STAGES=1` counts them by thread).
#[inline]
fn drew() {
    if !crate::submitzones::times::counting() {
        return;
    }
    let _ = MINE.try_with(|mine| mine.count.fetch_add(1, Relaxed));
}

/// For the stages' line: the threads that recorded draws since the last line, the most first:
/// each one's share of the records; and the slow places' hits and ms a present.
pub(crate) fn line(presents: f64) -> String {
    use std::fmt::Write;
    let mut rows: Vec<(u64, u32)> = Vec::new();
    let mut laps = [0u64; LAPS];
    {
        let threads = THREADS.lock().unwrap_or_else(|e| e.into_inner());
        for mine in threads.iter() {
            let n = mine.count.swap(0, Relaxed);
            if n > 0 {
                rows.push((n, mine.thread));
            }
            for (i, lap) in laps.iter_mut().enumerate() {
                let now = mine.ticks[i].load(Relaxed);
                *lap += now.wrapping_sub(mine.seen[i].swap(now, Relaxed));
            }
        }
    }
    // The processor's ticks a ms, from the time since the last line.
    static LAST: std::sync::Mutex<Option<(u64, std::time::Instant)>> = std::sync::Mutex::new(None);
    let (per_ms, secs) = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let now = (ticks_now(), std::time::Instant::now());
        let secs = last.map_or(5.0, |(_, at)| now.1.duration_since(at).as_secs_f64().max(1e-3));
        let per_ms = last.map(|(ticks, _)| now.0.wrapping_sub(ticks) as f64 / (secs * 1e3)).unwrap_or(3.6e6);
        *last = Some(now);
        (per_ms, secs)
    };
    rows.sort_unstable_by(|a, b| b.cmp(a));
    let total: u64 = rows.iter().map(|r| r.0).sum();
    let mut text = format!("draws+dispatches recorded {:.0} a frame on {} threads, shares:", total as f64 / presents, rows.len());
    for (n, thread) in rows.iter().take(12) {
        let _ = write!(text, " {thread}:{:.1}%", *n as f64 * 100.0 / total.max(1) as f64);
    }
    let _ = write!(text, "; a record's parts, thread-ms a frame:");
    for (i, name) in LAP_NAMES.iter().enumerate() {
        let _ = write!(text, " {name} {:.2};", laps[i] as f64 / per_ms / presents);
    }
    let _ = write!(text, " a second:");
    for (i, name) in COUNT_NAMES.iter().enumerate() {
        let _ = write!(text, " {name} {:.0};", COUNTS[i].swap(0, Relaxed) as f64 / secs);
    }
    let _ = write!(text, " slow places a frame (hits, ms):");
    for (i, name) in ["present", "submit", "execute", "draw"].iter().enumerate() {
        let _ = write!(text, " {name} {:.1} {:.2}", HITS[i].swap(0, Relaxed) as f64 / presents, SPUN_NS[i].swap(0, Relaxed) as f64 / 1e6 / presents);
    }
    text
}

/// The place's delay, if any: the calling thread spins for it.
#[inline]
pub(crate) fn at(place: usize) {
    if place == DRAW {
        drew();
    }
    if !on() {
        return;
    }
    let ns = NS[place].load(Relaxed);
    if ns == 0 {
        return;
    }
    let started = std::time::Instant::now();
    let mut spun = 0;
    while spun < ns {
        std::hint::spin_loop();
        spun = started.elapsed().as_nanos() as u64;
    }
    HITS[place].fetch_add(1, Relaxed);
    SPUN_NS[place].fetch_add(spun, Relaxed);
}
