//! Ported from Bandaid 1.0.7 (`efa018b`, `crates/larp-gpu/src/heapahead.rs`), GPL-3.0-or-later as larp.
//! Left out: `LARP_HEAP_AHEAD=order` (not a default of Bandaid's), the thread placement calls
//! (`crate::front`), and the `crate::parwaits` hook of the report (the report is said with the fed
//! heap's line here, `crate::heapfeed::line`).
//!
//! bandaid: the once-a-frame pass over the view heap's buffer views made ahead of the frame,
//! by a thread of ours, into a host list of its own (`LARP_HEAP_AHEAD=1`, off by default;
//! needs submissions sent ahead, `crate::host::late`).
//!
//! Why: the pass (`crate::draw::State::heap_pass`: 750 slots looked at, 6,700 spans of memory
//! asked to be brought up to date, 8 to 11 ms) ran inside the first list of a frame that drew
//! with a shader picking buffers by index: on a recording thread of the title's (in one trace:
//! begun 7.1 ms after the present, 10.7 ms long) or, with deferred translation, on a translating
//! thread (begun at 7.9 ms, 8.4 ms long), and the title's second
//! ExecuteCommandLists, the first with real work, waited for that list (called 20.9 ms after
//! the present with deferral off; with it, called at 12.5 and stood 3.7 ms more). And what the
//! pass asks hangs on the list it ran in, to be done when that list is submitted: with
//! deferral that is the list translated first, which need not be the one submitted first, so
//! a list submitted before it could draw from buffers not yet brought up to date.
//!
//! The arrangement is the sibling forks' "list ahead of the frame" (`jaxe-gpu`'s
//! `queue.rs`, `ahead_of_frame`), in larp's form; nothing of their code is taken. At the
//! title's present the pass for the next frame begins on the thread here, with a host list
//! that holds nothing but the pass's asks. The first submission of the title's that holds a
//! list which asked for the heap's table of strides (`crate::draw::State::heap_buffers`) sends
//! that list first, in the title's order (`crate::queue::submit_first`), so the asks are done
//! before any list that reads the buffers runs, whichever list was translated first. If the
//! pass is not finished then, the submitting thread stands for it (counted); a frame that asks
//! nothing drops the list unsent at the next present.
//!
//! What changes for the picture: the pass looks at the slots the title wrote up to the
//! present before the frame, not up to the moment its first such draw was translated (about a
//! fifth of a frame's 13,500 slot records were written by then; the rest were seen a frame
//! late already). The memory itself is read when the pass's list is submitted, as before.
//!
//! A heap first seen, or a frame the thread here did not begin a pass for, takes the pass
//! inside the list as before.
//!
//! Every submission path that sends title lists which may have asked must go through
//! [`before`] (the title's `ExecuteCommandLists`, `crate::queue`); one that sends such lists
//! another way must first ask [`wants`] and not take them if it says so (Bandaid's batched
//! executes, `LARP_EXEC_BATCH`, do).
//!
//! Locks: [`STATE`] guards what the pass's thread and the title's threads tell each other. It
//! is not held while the pass runs or while a list is sent; the pass itself takes the locks
//! it took before (`crate::draw`'s kept picks), which serialize it against a pass made inside
//! a list.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use crate::list::Detached;
use crate::object::This;

/// The key under which a host list notes that it asked for the heap's strides
/// (`crate::host::HostList::first_use`): no title resource is there.
pub(crate) const ASKED: usize = usize::MAX - 0x5e;

struct State {
    /// The title's view heap the passes are made for (held with a reference), 0: none yet.
    heap: usize,
    /// A pass is asked for and not begun.
    asked: bool,
    /// A pass is being made.
    running: bool,
    /// The frame under way has a pass of the thread here: asked, being made, ready or sent.
    covered: bool,
    /// The pass made and not sent: its host list.
    ready: Option<Detached>,
}

// SAFETY: D3D12 objects are free-threaded; the host list in `ready` is touched by the thread
// that takes it out, alone.
unsafe impl Send for State {}

static STATE: Mutex<State> = Mutex::new(State { heap: 0, asked: false, running: false, covered: false, ready: None });
/// A pass is asked for.
static WORK: Condvar = Condvar::new();
/// A pass was made.
static MADE: Condvar = Condvar::new();

/// Since the last report: passes made, their microseconds, lists sent, lists dropped unsent,
/// times a submitting thread stood for a pass and their microseconds (and the longest), asks
/// served by a pass of ours, asks that took the pass inside their list.
static STATS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
const PASSES: usize = 0;
const PASS_US: usize = 1;
const SENT: usize = 2;
const DROPPED: usize = 3;
const STOOD: usize = 4;
const STOOD_US: usize = 5;
const STOOD_MOST: usize = 6;
const SERVED: usize = 7;
const INSIDE: usize = 8;
/// (Local.) The parts of the passes since the last report ([`note`]): microseconds looking at
/// slots and asking spans to be brought up to date, slots looked at, passes over all slots (the
/// logs of changes or releases no longer had them all), spans asked; the pass's thread's
/// processor microseconds; the longest pass.
const LOOK_US: usize = 9;
const REFRESH_US: usize = 10;
const SLOTS: usize = 11;
const ALL: usize = 12;
const SPANS: usize = 13;
const CPU_US: usize = 14;
const PASS_MOST: usize = 15;

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the switch asks for the pass ahead of the frame (`LARP_HEAP_AHEAD=1`).
fn asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Whether the pass is made ahead of the frame (`LARP_HEAP_AHEAD=1`; off by default).
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| asked(std::env::var("LARP_HEAP_AHEAD").ok().as_deref()) && started())
}

fn started() -> bool {
    if !crate::host::late() {
        tracing::warn!("LARP_HEAP_AHEAD=1 needs submissions sent ahead: the pass over the heap's buffer views stays inside a list");
        return false;
    }
    let worker = || {
        crate::host::frame_thread();
        raise();
        let ended = std::panic::catch_unwind(serve);
        if ended.is_err() {
            // A submitting thread would stand for the pass for good.
            crate::host::fail(format_args!("the thread that makes the pass over the heap's buffer views ahead of the frame panicked"));
        }
    };
    if let Err(e) = std::thread::Builder::new().name("larp-heap-ahead".into()).spawn(worker) {
        tracing::warn!(error = %e, "LARP_HEAP_AHEAD=1: no thread for the pass: it stays inside a list");
        return false;
    }
    tracing::info!(
        "the pass over the heap's buffer views is made ahead of the frame by a thread of ours, into a list of its own sent \
         before the first list that reads them (LARP_HEAP_AHEAD=1)"
    );
    true
}

/// (Local.) The pass's thread at the priority of the title's recording threads' upper half
/// (`THREAD_PRIORITY_HIGHEST`): a frame's first submission that reads the buffers stands for
/// this thread ([`before`]), so it is the last one to be kept from a processor while the game
/// streams (in one burst the pass took 30 to 59 ms against 12 to 17, and submitting threads
/// stood up to 158 ms). `LARP_HEAP_AHEAD_PRIORITY=0`: left as it starts.
fn raise() {
    if std::env::var("LARP_HEAP_AHEAD_PRIORITY").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    // SAFETY: a plain call on our own thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

/// This thread's processor time so far (user and kernel), in microseconds.
fn thread_micros() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own thread and four valid out pointers.
    unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user) };
    let micros = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) / 10;
    micros(user) + micros(kernel)
}

/// (Local.) A pass over the heap's buffer views ended (`crate::draw::State::heap_pass`, ahead of
/// the frame or inside a list): its two parts' microseconds, the slots it looked at (`all`: every
/// slot of the heap, the logs no longer having what named them) and the spans it asked for.
pub(crate) fn note(look_us: u64, refresh_us: u64, slots: u64, all: bool, spans: u64) {
    STATS[LOOK_US].fetch_add(look_us, Relaxed);
    STATS[REFRESH_US].fetch_add(refresh_us, Relaxed);
    STATS[SLOTS].fetch_add(slots, Relaxed);
    STATS[ALL].fetch_add(u64::from(all), Relaxed);
    STATS[SPANS].fetch_add(spans, Relaxed);
}

/// The pass's thread.
fn serve() {
    loop {
        let heap = {
            let mut st = state();
            while !st.asked {
                st = WORK.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            st.asked = false;
            st.running = true;
            st.heap
        };
        let began = Instant::now();
        let on_processor = thread_micros();
        // Local (`crate::lurch`): noted while the pass is made.
        let making = crate::stall::doing(crate::stall::Doing::PassMake, 0);
        let made = make(heap as This);
        drop(making);
        let us = began.elapsed().as_micros() as u64;
        STATS[PASSES].fetch_add(1, Relaxed);
        STATS[PASS_US].fetch_add(us, Relaxed);
        STATS[PASS_MOST].fetch_max(us, Relaxed);
        STATS[CPU_US].fetch_add(thread_micros().saturating_sub(on_processor), Relaxed);
        {
            let mut st = state();
            st.running = false;
            st.ready = made;
            if st.ready.is_none() {
                st.covered = false;
            }
        }
        MADE.notify_all();
    }
}

/// One pass for `heap`, into a host list of its own: the list, closed.
fn make(heap: This) -> Option<Detached> {
    if heap.is_null() {
        return None;
    }
    // (Alive: a reference is held, [`serves`].)
    let heap = crate::descriptor::heap(heap);
    let host = heap.host()?;
    let list = crate::list::spare_list()?;
    list.reset();
    list.first_use(ASKED);
    if let Some(buffer) = host.strides_buffer() {
        list.keep(buffer);
    }
    // Upstream #6873: our list holds the heap's buffers too, as a list that makes the pass itself.
    let Some(buffers) = host.hold_buffers(&list) else {
        list.close();
        return None;
    };
    {
        // Not beside a pass made inside a list (a frame this thread does not cover).
        let _whole = crate::draw::HEAP_WHOLE_PASS.lock().unwrap_or_else(|e| e.into_inner());
        crate::draw::State::heap_pass(heap, host, &list, &buffers);
    }
    drop(buffers);
    list.close();
    Some(Detached::own(list))
}

/// A list asked for the strides of `heap` (the title's heap object): whether a pass of the
/// thread here covers the frame, so that the list makes none itself.
pub(crate) fn serves(heap: usize) -> bool {
    if !on() {
        return false;
    }
    let mut st = state();
    if st.heap != heap {
        // Another heap than the passes were made for (or the first): held from here on; this
        // frame's pass is made inside the list.
        crate::object::add_ref(heap as This);
        let before = std::mem::replace(&mut st.heap, heap);
        st.covered = false;
        drop(st);
        if before != 0 {
            // SAFETY: an object of the layer's the reference above was taken on: its function
            // table begins as IUnknown's, Release third.
            unsafe {
                let table = *(before as *const *const [usize; 3]);
                let release: extern "system" fn(This) -> u32 = std::mem::transmute((*table)[2]);
                release(before as This);
            }
        }
        STATS[INSIDE].fetch_add(1, Relaxed);
        return false;
    }
    let covered = st.covered;
    drop(st);
    STATS[if covered { SERVED } else { INSIDE }].fetch_add(1, Relaxed);
    covered
}

/// The title's present begins: the pass for the frame after it begins. One made for the frame
/// that ends and never asked for is dropped.
pub(crate) fn kick() {
    if !on() {
        return;
    }
    let unsent = {
        let mut st = state();
        let unsent = st.ready.take();
        if st.heap == 0 {
            st.covered = false;
        } else if st.running || st.asked {
            // (A pass longer than a frame: it is this frame's.)
            st.covered = true;
        } else {
            st.asked = true;
            st.covered = true;
        }
        unsent
    };
    WORK.notify_one();
    if let Some(list) = unsent {
        STATS[DROPPED].fetch_add(1, Relaxed);
        // Never submitted: nothing of the card's reads it.
        crate::list::recycle(vec![list], &[]);
    }
}

/// Whether the frame's pass is still to be sent (asked, being made or ready) and one of the
/// title's `lists` asked for the heap's strides.
fn asks(lists: &[This]) -> bool {
    {
        let st = state();
        if !st.covered || (st.ready.is_none() && !st.running && !st.asked) {
            return false;
        }
    }
    lists.iter().flat_map(|&l| crate::list::host_lists_of(l)).any(|h| h.used(ASKED))
}

/// Whether [`before`] would put a pass's list ahead of `lists` (nothing waited for or taken):
/// for a path that sends the title's lists without [`before`] (it must not take them then).
#[allow(dead_code)]
pub(crate) fn wants(lists: &[This]) -> bool {
    on() && asks(lists)
}

/// On the thread that submits the title's `lists` (translated, closed), before they are
/// taken: if one of them asked for the heap's strides and the frame's pass is not sent yet,
/// its list, to be sent first (the thread stands for a pass still being made).
pub(crate) fn before(lists: &[This]) -> Option<Detached> {
    if !on() || !asks(lists) {
        return None;
    }
    let mut st = state();
    if st.running || st.asked {
        let began = Instant::now();
        // Local (`crate::lurch`): noted while this thread stands for the pass.
        let _standing = crate::stall::doing(crate::stall::Doing::PassWait, 0);
        while st.running || st.asked {
            st = MADE.wait_timeout(st, std::time::Duration::from_millis(20)).unwrap_or_else(|e| e.into_inner()).0;
        }
        let us = began.elapsed().as_micros() as u64;
        STATS[STOOD].fetch_add(1, Relaxed);
        STATS[STOOD_US].fetch_add(us, Relaxed);
        STATS[STOOD_MOST].fetch_max(us, Relaxed);
    }
    let list = st.ready.take();
    if list.is_some() {
        STATS[SENT].fetch_add(1, Relaxed);
    }
    list
}

/// With the frame line: over `frames` frames since the last.
pub(crate) fn report(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let v: Vec<f64> = STATS.iter().map(|a| a.swap(0, Relaxed) as f64).collect();
    tracing::info!(
        "bandaid heap ahead (LARP_HEAP_AHEAD), a frame: {:.2} passes made into a list of their own, {:.2} ms each; {:.2} of their \
         lists sent ahead of the first list that asked, {:.2} dropped unsent; submitting threads stood for a pass {:.2} times, \
         {:.2} ms (longest {:.1}); lists that asked: {:.1} served by a pass made elsewhere, {:.1} made the pass themselves; \
         a pass's parts: {:.2} ms looking at {:.0} slots, {:.2} ms asking {:.0} spans to be brought up to date; passes over \
         every slot of the heap since the last line: {:.0}; the pass's thread on a processor {:.2} ms of each pass; the \
         longest pass {:.1} ms",
        v[PASSES] / frames,
        if v[PASSES] > 0.0 { v[PASS_US] / 1000.0 / v[PASSES] } else { 0.0 },
        v[SENT] / frames,
        v[DROPPED] / frames,
        v[STOOD] / frames,
        v[STOOD_US] / 1000.0 / frames,
        v[STOOD_MOST] / 1000.0,
        v[SERVED] / frames,
        v[INSIDE] / frames,
        v[LOOK_US] / 1000.0 / v[PASSES].max(1.0),
        v[SLOTS] / v[PASSES].max(1.0),
        v[REFRESH_US] / 1000.0 / v[PASSES].max(1.0),
        v[SPANS] / v[PASSES].max(1.0),
        v[ALL],
        v[CPU_US] / 1000.0 / v[PASSES].max(1.0),
        v[PASS_MOST] / 1000.0,
    );
}

#[cfg(test)]
mod tests {
    use super::asked;

    #[test]
    fn only_one_turns_the_pass_ahead_on() {
        assert!(!asked(None));
        assert!(asked(Some("1")));
        assert!(asked(Some(" 1\r\n")));
        for v in ["", "0", "off", "order", "yes", "2"] {
            assert!(!asked(Some(v)), "{v:?}");
        }
    }

    #[test]
    fn the_key_is_the_one_the_draw_state_uses() {
        // `crate::draw::State::heap_buffers` notes its once-a-list ask under this key.
        assert_eq!(super::ASKED, usize::MAX - 0x5e);
    }
}
