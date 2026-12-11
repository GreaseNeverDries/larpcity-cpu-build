//! bandaid, stage 1: a title list's calls are only written down on the
//! title's thread and translated by threads of ours (`LARP_DEFER=1`, off
//! by default).
//!
//! Ported to LarpCity from Bandaid 1.0.7 (commit `efa018b`,
//! `crates/larp-gpu/src/defer.rs`, GPL-3.0-or-later like larp). Left out
//! here: Bandaid's diagnostics-only counts (`LARP_PAR_WAITS`, its tail
//! forecast `LARP_PAR_TAIL`), and its thread placement (`crate::front`,
//! `LARP_PLACE`, `LARP_XLATE_PRIO`, `LARP_XLATE_LEVEL`, ...): the
//! translating threads run unplaced at normal priority unless
//! `LARP_DEFER_CORES` says otherwise. Their count without
//! `LARP_DEFER_WORKERS` is Bandaid's rule from the process's processors
//! (half of them, 2 to 8), without its cap by the title's recording threads.
//!
//! The same idea runs in the sibling forks (`jaxe-gpu` and `darner-gpu`,
//! `list\thin.rs`, read for this: a stream of the calls' arguments run
//! through the list methods there were before, target and depth views
//! copied at the call, a waiting submission hurrying its lists); nothing
//! was copied from them, since larp's lists, hooks and submitting path
//! differ.
//!
//! From its reset a list is *noting*: each call that can be put off
//! appends a [`Note`] (its arguments, copies of what they point at, and
//! what the call would have read from the thread's own notes or from
//! descriptors that may be written again right after: `crate::tablefill`'s
//! fill note, the target and depth view records). At the list's close the
//! notes go to the threads of [`start`], which run them in order through
//! the methods there were before (`crate::list::replay`) on the list's own
//! host list and state. Whoever needs the list translated ([`settle`]: the
//! title's execute, a reset, a release, any call that is not written down)
//! takes the translation over if no thread has begun it, or waits for the
//! one that has. A call that is not written down while the list is noting
//! makes the calling thread run the notes so far itself; the rest of that
//! list is then recorded directly, as without the switch.
//!
//! What is read later than before: all that the console's card reads when
//! the list runs (table records, layouts, constants, vertex and index
//! bytes, indirect arguments). Pipelines named are held from the note to
//! the end of the translation (the title may release one before it submits
//! the list, `crate::draw` `bind`). Other objects a note names by address
//! (the resources of copies and of barrier groups, an indirect execution's
//! signature and buffers, descriptor heaps) are not held: they are looked
//! up when the note runs, as in Bandaid.
//!
//! The switches (all off by default): `LARP_DEFER=1`; `LARP_DEFER_WORKERS=<n>`
//! (1-16); `LARP_DEFER_CORES=free|fast|mask:<hex>`; `LARP_DEFER_PIECE=<draws>`;
//! `LARP_DEFER_TABLES=off` (only counts; the wait is on by default);
//! `LARP_DEFER_STICKY=1`, `LARP_DEFER_EAGER=1` (test switches);
//! `LARP_EXEC_HELP=1`, `LARP_EXEC_ORDER=1`, `LARP_EXEC_AGE=<ms>` (with
//! `LARP_DEFER=1` only).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};

/// A list's phases ([`Slot::phase`]).
pub(crate) const DIRECT: u8 = 0;
pub(crate) const NOTING: u8 = 1;
pub(crate) const QUEUED: u8 = 2;
pub(crate) const RUNNING: u8 = 3;

/// A call written down. Places (`at`) are into the vectors of [`Notes`].
#[derive(Clone, Copy, Debug)]
#[cfg_attr(test, derive(PartialEq))]
pub(crate) enum Note {
    Reset(usize),
    Close,
    Pipeline(usize),
    Topology(u32),
    Viewports { at: u32, count: u32 },
    Scissors { at: u32, count: u32 },
    BlendFactor(Option<[f32; 4]>),
    StencilRef(u32),
    DepthBounds(f32, f32),
    QuadMask(u64),
    Heaps { at: u32, count: u32 },
    Table { compute: bool, slot: u32, handle: u64, noted: Option<u64> },
    Constants { compute: bool, slot: u32, offset: u32, at: u32, count: u32 },
    View { compute: bool, slot: u32, address: u64, size: u64 },
    IndexBuffer(Option<IndexView>),
    VertexBuffers { start: u32, count: u32, at: u32, clear: bool },
    Targets(u32),
    Draw([u32; 4]),
    DrawIndexed([u32; 5]),
    Dispatch { x: u32, y: u32, z: u32, threads: bool },
    DispatchMesh(u32),
    ExecuteIndirect { signature: usize, max: u32, arguments: usize, offset: u64, count: usize, count_offset: u64 },
    BarrierGroups { at: u32, count: u32 },
    Clear(u32),
    CopyBufferRegion { dst: usize, dst_offset: u64, src: usize, src_offset: u64, len: u64 },
    CopyResource { dst: usize, src: usize },
    UploadBlock { at: u64, size: u64 },
    /// A bottom-of-pipe write that ends no host list: a 32-bit value (kind 0), a 64-bit one
    /// (1), the card's clock (2), the system's (3).
    Write { address: u64, value: u64, kind: u8 },
}

/// The targets of a call, with the view records read at the call.
#[derive(Clone)]
pub(crate) struct Targets {
    pub(crate) handles: Vec<u64>,
    pub(crate) depth: u64,
    pub(crate) views: Vec<Option<RtvRecord>>,
    pub(crate) depth_view: Option<RtvRecord>,
}

/// A clear, with the view record read at the call.
pub(crate) struct Clear {
    pub(crate) record: Option<RtvRecord>,
    pub(crate) depth_clear: bool,
    pub(crate) color: Option<[f32; 4]>,
    pub(crate) flags: u32,
    pub(crate) depth: f32,
    pub(crate) stencil: u8,
    pub(crate) rects: Vec<[i32; 4]>,
}

/// The calls of a list written down, in order.
#[derive(Default)]
pub(crate) struct Notes {
    pub(crate) notes: Vec<Note>,
    /// Root constants' words.
    pub(crate) words: Vec<u32>,
    /// Heaps; barrier groups (per call: the groups' two words each with the
    /// records' place in this vector for their address, then the records).
    pub(crate) wide: Vec<u64>,
    pub(crate) vertex: Vec<VertexView>,
    pub(crate) viewports: Vec<windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT>,
    pub(crate) rects: Vec<windows::Win32::Foundation::RECT>,
    pub(crate) targets: Vec<Targets>,
    pub(crate) clears: Vec<Clear>,
    /// Pipelines held until the notes have run.
    pub(crate) pins: Vec<usize>,
    /// Draws written down since the list's reset or its last cut ([`cut`]).
    pub(crate) draws: u32,
    /// The persistent tables bound now (`crate::tablefill`): graphics or compute, root slot,
    /// the table's index.
    bound: Vec<(bool, u32, u32)>,
    /// One of `bound` came since the last draw, dispatch or indirect execution.
    bound_new: bool,
    /// The persistent tables a draw, dispatch or indirect execution of these notes was written
    /// down with bound: counted in [`TABLE_PENDING`] until the notes have run.
    pending: Vec<u32>,
}

impl Notes {
    pub(crate) fn clear(&mut self) {
        self.notes.clear();
        self.words.clear();
        self.wide.clear();
        self.vertex.clear();
        self.viewports.clear();
        self.rects.clear();
        self.targets.clear();
        self.clears.clear();
        self.draws = 0;
        self.ran();
        self.bound.clear();
        self.bound_new = false;
    }

    /// A table is bound at a root slot: remembered if it is a persistent one (bound with no
    /// fill note at a persistent table's address).
    pub(crate) fn table_bound(&mut self, compute: bool, slot: u32, handle: u64, noted: Option<u64>) {
        if let Some(k) = self.bound.iter().position(|b| b.0 == compute && b.1 == slot) {
            self.bound.swap_remove(k);
        }
        if noted.is_none()
            && let Some(i) = crate::tablefill::persistent_at(handle)
            && (i as usize) < TABLES
        {
            self.bound.push((compute, slot, i));
            self.bound_new = true;
        }
    }

    /// A draw, dispatch or indirect execution was written down: it reads the persistent tables
    /// bound now as they are now, so a write into one of them waits for these notes
    /// ([`before_table_write`]).
    #[inline]
    pub(crate) fn worked(&mut self) {
        if self.bound_new {
            self.bound_new = false;
            for &(_, _, i) in &self.bound {
                if !self.pending.contains(&i) {
                    self.pending.push(i);
                    TABLE_PENDING[i as usize].fetch_add(1, Ordering::AcqRel);
                }
            }
        }
    }

    /// The notes have run (or are dropped): no write waits for them any more.
    fn ran(&mut self) {
        for i in self.pending.drain(..) {
            TABLE_PENDING[i as usize].fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Holds `pipeline` until the notes have run.
    pub(crate) fn pin(&mut self, pipeline: crate::object::This) -> usize {
        if !pipeline.is_null() {
            crate::object::add_ref(pipeline);
            self.pins.push(pipeline as usize);
        }
        pipeline as usize
    }

    /// Lets go of the pipelines [`Notes::pin`] held.
    fn unpin_all(&mut self) {
        for pin in self.pins.drain(..) {
            crate::pipeline::unpin(pin as crate::object::This);
        }
    }
}

/// The most persistent tables counted each on its own ([`TABLE_PENDING`]); one past them is
/// not tracked (none is: the title has a few hundred).
const TABLES: usize = 4096;
/// Per persistent table: the stretches of notes not yet run that hold a draw written down with
/// the table bound.
static TABLE_PENDING: [AtomicU32; TABLES] = [const { AtomicU32::new(0) }; TABLES];
/// The lists whose calls are written down, with what they keep for this: for a write into a
/// persistent table, which cuts the lists that drew with it ([`before_table_write`]).
static LISTS: Mutex<Vec<(usize, Arc<Slot>)>> = Mutex::new(Vec::new());

/// What a list keeps for this.
pub(crate) struct Slot {
    /// In [`LISTS`].
    listed: AtomicBool,
    pub(crate) phase: AtomicU8,
    pub(crate) notes: Mutex<Notes>,
    /// The pieces cut off the recording so far ([`cut`]), in order, until the list's thread
    /// takes their host lists ([`take_pieces`]).
    pieces: Mutex<Vec<Arc<Piece>>>,
    /// How many those are (read on every call of the list's, so not behind the lock).
    pub(crate) pieces_out: AtomicU32,
    /// When the list was closed (us since the first ask), for `LARP_EXEC_AGE` ([`next_job`]).
    t_close: AtomicU64,
}

/// bandaid (`LARP_EXEC_AGE=<ms>`, off by default): a translating thread takes first the list that has
/// waited longest in the line once it has waited more than this since its close (the executes stood for lists that
/// waited 3-5 ms in the line); otherwise the line's order.
fn exec_age_us() -> u64 {
    static AGE: OnceLock<u64> = OnceLock::new();
    *AGE.get_or_init(|| {
        let ms = std::env::var("LARP_EXEC_AGE").ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.0);
        if ms > 0.0 {
            tracing::info!("deferred lists: a list waiting more than {ms} ms since its close is taken first (LARP_EXEC_AGE)");
        }
        (ms * 1000.0) as u64
    })
}

/// Since the last report: jobs taken by age.
static AGED: AtomicU64 = AtomicU64::new(0);

/// The next job off `ready`: by [`exec_age_us`] if on, else the first.
fn next_job(ready: &mut VecDeque<Job>) -> Option<Job> {
    let age = exec_age_us();
    if age > 0 && ready.len() > 1 {
        let now = now_us();
        let oldest = ready
            .iter()
            .enumerate()
            .filter_map(|(i, j)| match j {
                Job::List(_, s) => {
                    let closed = s.t_close.load(Ordering::Relaxed);
                    (closed != 0 && now.saturating_sub(closed) > age).then_some((closed, i))
                }
                Job::Piece(..) => None,
            })
            .min();
        if let Some((_, i)) = oldest
            && i != 0
        {
            AGED.fetch_add(1, Ordering::Relaxed);
            return ready.remove(i);
        }
    }
    ready.pop_front()
}

/// bandaid: us since the first ask (for [`Slot`]'s times).
fn now_us() -> u64 {
    static BASE: OnceLock<std::time::Instant> = OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

impl Slot {
    pub(crate) fn new() -> Arc<Slot> {
        Arc::new(Slot {
            listed: AtomicBool::new(false),
            phase: AtomicU8::new(DIRECT),
            notes: Mutex::new(Notes::default()),
            pieces: Mutex::new(Vec::new()),
            pieces_out: AtomicU32::new(0),
            t_close: AtomicU64::new(0),
        })
    }
}

/// A stretch of a list's calls cut off while the title still records the list
/// (`LARP_DEFER_PIECE=<draws>`, or a write into a persistent table it drew with,
/// [`before_table_write`]): translated on its own, into a host list and a draw state of
/// its own, so that the stretches of one long list are translated side by side. Its notes
/// begin with what the title had set when the stretch began ([`cut`]), so the state needs
/// nothing from the stretch before. The host list becomes a part of the title's list ahead
/// of the one the list ends in (`crate::list`'s `Part`, as the parts after a wait for a
/// memory value are), and its state goes with it to the submission.
pub(crate) struct Piece {
    phase: AtomicU8,
    notes: Mutex<Notes>,
    /// The host list and state it was translated into, once it is ([`DIRECT`]).
    made: Mutex<Option<(crate::host::HostList, crate::draw::State)>>,
}

// SAFETY: D3D12 objects are free-threaded (as `crate::list`'s idle lists say); a piece's host
// list is used by the one thread that runs the piece, then put behind `made`'s lock and taken
// out once, by the list's thread.
unsafe impl Send for Piece {}
// SAFETY: as above; everything in it is behind a lock or atomic.
unsafe impl Sync for Piece {}

/// Whether a switch's value turns it on: `1`.
fn switch_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Whether lists are written down (`LARP_DEFER=1`).
#[inline]
pub(crate) fn on() -> bool {
    static ON: AtomicU8 = AtomicU8::new(0);
    match ON.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = switch_on(std::env::var("LARP_DEFER").ok().as_deref());
            if on {
                // (Once, however many threads ask first at the same time.)
                static STARTED: std::sync::Once = std::sync::Once::new();
                STARTED.call_once(start);
            }
            ON.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

thread_local! {
    /// The list whose notes this thread runs.
    static REPLAYING: Cell<usize> = const { Cell::new(0) };
    /// With [`REPLAYING`], for a piece: the host list and state its notes run on, in place of
    /// the list's own.
    static PIECE: Cell<(*const crate::host::HostList, *const Mutex<crate::draw::State>)> =
        const { Cell::new((std::ptr::null(), std::ptr::null())) };
}

/// Whether this thread runs notes of `list` now.
#[inline]
pub(crate) fn replaying_list(list: usize) -> bool {
    REPLAYING.get() == list
}

/// If this thread runs a piece of `list` now: the host list its calls go to.
#[inline]
pub(crate) fn piece_host<'a>(list: usize) -> Option<&'a crate::host::HostList> {
    if REPLAYING.get() != list {
        return None;
    }
    // SAFETY: set by `run_piece` for the time it runs the notes, to a host list it owns.
    unsafe { PIECE.get().0.as_ref() }
}

/// If this thread runs a piece of `list` now: the state its calls go to.
#[inline]
pub(crate) fn piece_state<'a>(list: usize) -> Option<&'a Mutex<crate::draw::State>> {
    if REPLAYING.get() != list {
        return None;
    }
    // SAFETY: as in `piece_host`.
    unsafe { PIECE.get().1.as_ref() }
}

/// `LARP_DEFER_PIECE`'s value: after how many draws a list's recording is cut (0: never).
fn piece_draws(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0).min(1 << 20)
}

/// After how many draws a list's recording is cut (`LARP_DEFER_PIECE`; 0, the default: never).
#[inline]
pub(crate) fn piece() -> u32 {
    static N: AtomicU32 = AtomicU32::new(u32::MAX);
    match N.load(Ordering::Relaxed) {
        u32::MAX => {
            let n = piece_draws(std::env::var("LARP_DEFER_PIECE").ok().as_deref());
            N.store(n, Ordering::Relaxed);
            n
        }
        n => n,
    }
}

/// Whether this thread runs a list's notes now.
#[inline]
pub(crate) fn replaying() -> bool {
    REPLAYING.get() != 0
}

/// Work for the translating threads: a list's notes after its close, or a piece of one.
enum Job {
    List(usize, Arc<Slot>),
    Piece(usize, Arc<Piece>),
}

impl Job {
    /// Runs it, if no thread has begun it; `worker`: on a translating thread (for the counts).
    fn run(self, worker: bool) {
        match self {
            Job::List(list, slot) => {
                if slot.phase.compare_exchange(QUEUED, RUNNING, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    add(if worker { C_BY_WORKER } else { C_BY_WAITER }, 1);
                    run(list, &slot);
                }
            }
            Job::Piece(list, piece) => {
                if piece.phase.compare_exchange(QUEUED, RUNNING, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    if worker {
                        add(C_PIECE_BY_WORKER, 1);
                    }
                    run_piece(list, &piece);
                }
            }
        }
    }
}

struct Pool {
    ready: Mutex<VecDeque<Job>>,
    work: Condvar,
    /// bandaid, `LARP_DEFER_STICKY=1` (a test switch): a line per translating thread in place of
    /// the one they share; empty without the switch.
    own: Vec<(Mutex<VecDeque<Job>>, Condvar)>,
}
static POOL: OnceLock<Pool> = OnceLock::new();

/// The calling title thread's number among the threads that gave work, for `LARP_DEFER_STICKY=1`:
/// all its lists go to the translating thread of that number (modulo their count).
fn mine() -> usize {
    thread_local! {
        static MINE: Cell<usize> = const { Cell::new(usize::MAX) };
    }
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let mut i = MINE.get();
    if i == usize::MAX {
        i = NEXT.fetch_add(1, Ordering::Relaxed) as usize;
        MINE.set(i);
    }
    i
}

/// Hands `job` to the translating threads: to the line they share, or with `LARP_DEFER_STICKY=1`
/// to the one thread that takes everything the calling thread gives. (Why the switch: with the
/// shared line any of our threads records any of the title's lists into its host list, a list
/// of one title thread by another of ours each frame; with it, the host lists of one title
/// thread are always recorded by the same thread of ours, as they are without deferral. It
/// tests whether that is what sets the driver's background threads working.)
fn give(pool: &Pool, job: Job) {
    if pool.own.is_empty() {
        locked(&pool.ready, L_READY).push_back(job);
        pool.work.notify_one();
    } else if let Some((line, work)) = pool.own.get(mine() % pool.own.len()) {
        locked(line, L_READY).push_back(job);
        work.notify_one();
    }
}

/// A job off the line, for a title thread that helps while it waits: the shared line's first,
/// or with `LARP_DEFER_STICKY=1` the first of the calling thread's own translating thread.
fn take(pool: &Pool) -> Option<Job> {
    if pool.own.is_empty() {
        locked(&pool.ready, L_READY).pop_front()
    } else {
        pool.own.get(mine() % pool.own.len()).and_then(|(line, _)| locked(line, L_READY).pop_front())
    }
}
/// Signalled whenever a list's notes have run.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

const C_QUEUED: usize = 0;
const C_BY_WORKER: usize = 1;
const C_BY_WAITER: usize = 2;
const C_CAUGHT_UP: usize = 3;
const C_WAITS: usize = 4;
const C_WAIT_NS: usize = 5;
const C_NOTES: usize = 6;
const C_RUN_NS: usize = 7;
const C_CAUGHT_NOTES: usize = 8;
const C_MOST_RUN_NS: usize = 9;
const C_EXEC_WAIT_NS: usize = 10;
const C_PIECES: usize = 11;
const C_PIECE_BY_WORKER: usize = 12;
const C_PIECE_NS: usize = 13;
const C_PIECE_WAIT_NS: usize = 14;
const C_CUT_NS: usize = 15;
const C_TABLE_WRITES: usize = 16;
const C_TABLE_FOUND: usize = 17;
const C_TABLE_CUTS: usize = 18;
const C_TABLE_WAIT_NS: usize = 19;
const C_SLOT_WRITES: usize = 20;
const C_SLOT_REWRITES: usize = 21;
const C_TABLE_HELPED: usize = 22;
/// bandaid (`LARP_EXEC_HELP=1`): later lists of a submission its waiting thread translated, the time
/// it spent on them, and waits that ended with no sleep (the help outlasted the list awaited).
const C_HELP_LISTS: usize = 23;
const C_HELP_NS: usize = 24;
const C_HELP_NO_WAIT: usize = 25;
/// bandaid (`LARP_EXEC_ORDER=1`): lists moved to the front of the line at their execute.
const C_FRONTED: usize = 26;
static COUNTS: [AtomicU64; 27] = [const { AtomicU64::new(0) }; 27];

/// The title wrote a descriptor slot's record (a view made in it); `again`: the slot named
/// another view before. Counted.
#[inline]
pub(crate) fn slot_written(again: bool) {
    add(C_SLOT_WRITES, 1);
    if again {
        add(C_SLOT_REWRITES, 1);
    }
}

/// A list's calls begin to be written down: it is listed, once ([`LISTS`]).
pub(crate) fn listed(list: usize, slot: &Arc<Slot>) {
    if !slot.listed.swap(true, Ordering::AcqRel) {
        locked(&LISTS, L_LISTS).push((list, slot.clone()));
    }
}

/// The title releases the list.
pub(crate) fn unlisted(list: usize, slot: &Slot) {
    if slot.listed.swap(false, Ordering::AcqRel) {
        locked(&LISTS, L_LISTS).retain(|l| l.0 != list);
    }
}

/// `LARP_DEFER_TABLES`'s value: whether a write into a persistent table waits (anything but
/// `off`, and unset).
fn tables_wait_value(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "off")
}

/// Whether a write into a persistent table waits for the draws written down with it bound
/// (`LARP_DEFER_TABLES`: `wait`, the default; `off` only counts the writes that would wait).
fn tables_wait() -> bool {
    static WAIT: OnceLock<bool> = OnceLock::new();
    *WAIT.get_or_init(|| tables_wait_value(std::env::var("LARP_DEFER_TABLES").ok().as_deref()))
}

/// The title is about to write view descriptors into persistent table `i` (the device's
/// descriptor copy, the only writer of these tables; `crate::descriptor`).
///
/// A bind reads a persistent table when it translates a draw, and the console reads it when
/// the title records the draw: the title writes such a table again for a later pass while
/// lists that drew with its earlier content are closed or still recorded elsewhere. With the
/// draws only written down, their translation would read the later content (seen as hair
/// and cloth lit wrongly). So the write waits here until every stretch of notes that holds a
/// draw written down with the table bound has run: the lists still being written down that
/// drew with it are cut at this point (the stretch so far becomes a piece, which the
/// translating threads take; what the list's thread writes down from here on reads the new
/// content, as it would have), and this thread takes work off the translating threads' line
/// while it waits. Nothing a translating thread does waits for this thread.
pub(crate) fn before_table_write(i: u32) {
    if (i as usize) >= TABLES || replaying() {
        return;
    }
    add(C_TABLE_WRITES, 1);
    if TABLE_PENDING[i as usize].load(Ordering::Acquire) == 0 {
        return;
    }
    add(C_TABLE_FOUND, 1);
    let Some(pool) = POOL.get() else {
        return;
    };
    if !tables_wait() {
        return;
    }
    let since = std::time::Instant::now();
    loop {
        let lists: Vec<(usize, Arc<Slot>)> = locked(&LISTS, L_LISTS).clone();
        for (list, slot) in &lists {
            if slot.phase.load(Ordering::Acquire) != NOTING {
                continue;
            }
            let mut n = locked(&slot.notes, L_NOTES);
            // (Not a list at its close: its notes are complete and go to the line whole.)
            if slot.phase.load(Ordering::Acquire) == NOTING
                && n.pending.contains(&i)
                && !matches!(n.notes.last(), Some(Note::Close))
            {
                cut(*list, slot, &mut n);
                add(C_TABLE_CUTS, 1);
            }
        }
        if TABLE_PENDING[i as usize].load(Ordering::Acquire) == 0 {
            break;
        }
        let job = take(pool);
        match job {
            Some(job) => {
                add(C_TABLE_HELPED, 1);
                job.run(false);
            }
            None => {
                let done = locked(&DONE.0, L_DONE);
                if TABLE_PENDING[i as usize].load(Ordering::Acquire) != 0 {
                    drop(DONE.1.wait_timeout(done, std::time::Duration::from_micros(500)).unwrap_or_else(|e| e.into_inner()));
                }
            }
        }
    }
    add(C_TABLE_WAIT_NS, since.elapsed().as_nanos() as u64);
}
/// The locks of this module, for the count of the times one was not free ([`locked`]).
pub(crate) const L_NOTES: usize = 0;
const L_LISTS: usize = 1;
const L_READY: usize = 2;
const L_DONE: usize = 3;
const L_PIECES: usize = 4;
const LOCK_NAMES: [&str; 5] = ["a list's notes", "the table of lists", "the translating threads' line", "the done signal", "a list's pieces"];
/// Per lock: times a thread of the title's found it held and the nanoseconds it stood for it,
/// then the same for the translating threads.
static LOCK_HELD: [[AtomicU64; 4]; 5] = [const { [const { AtomicU64::new(0) }; 4] }; 5];

thread_local! {
    /// This is a translating thread.
    static XLATE: Cell<bool> = const { Cell::new(false) };
}

/// `lock`, taken; counted and timed when it was not free at once (a kernel trace had
/// the recording threads waking one another 34 times a frame: this says whether
/// a lock of this module is where). The free case costs what a plain lock does.
#[inline]
pub(crate) fn locked<T>(lock: &Mutex<T>, which: usize) -> std::sync::MutexGuard<'_, T> {
    match lock.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => stood(lock, which),
    }
}

#[cold]
fn stood<T>(lock: &Mutex<T>, which: usize) -> std::sync::MutexGuard<'_, T> {
    let since = std::time::Instant::now();
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let k = if XLATE.get() { 2 } else { 0 };
    LOCK_HELD[which][k].fetch_add(1, Ordering::Relaxed);
    LOCK_HELD[which][k + 1].fetch_add(since.elapsed().as_nanos() as u64, Ordering::Relaxed);
    guard
}

/// Why lists were caught up (the call that is not written down), counted.
static WHY: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

fn add(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Ordering::Relaxed);
}

/// The translating threads Bandaid's rule gives a process with `processors` processors:
/// half of them, at least 2 and at most 8; 1 below four processors. (Bandaid's `larp-hle`
/// `placement::defer_plan` also caps them at the title's recording threads, which LarpCity
/// does not count.)
fn workers_for(processors: usize) -> usize {
    if processors < 4 { 1 } else { (processors / 2).clamp(2, 8) }
}

/// `LARP_DEFER_WORKERS`'s value, if it is a count.
fn workers_asked(value: Option<&str>) -> Option<usize> {
    value.and_then(|v| v.trim().parse::<usize>().ok())
}

/// Starts the translating threads: `LARP_DEFER_WORKERS` of them (else [`workers_for`] the
/// process's processors), each placed by `LARP_DEFER_CORES`: `free` (nowhere in particular, the
/// default), `fast` (where the title's threads run: the layer's frame
/// threads' placement), or `mask:<hex>` (those logical processors).
fn start() {
    let asked = workers_asked(std::env::var("LARP_DEFER_WORKERS").ok().as_deref());
    let processors = std::thread::available_parallelism().map_or(0, |n| n.get());
    let planned = workers_for(processors);
    let n = asked.unwrap_or(planned).clamp(1, 16);
    tracing::info!(
        "deferred lists: {n} translating threads: {}; from the host: {planned} ({processors} processors; half of them, 2 to 8)",
        if asked.is_some() { "as LARP_DEFER_WORKERS says" } else { "from the host's processors" },
    );
    let sticky = switch_on(std::env::var("LARP_DEFER_STICKY").ok().as_deref());
    let pool = POOL.get_or_init(|| Pool {
        ready: Mutex::new(VecDeque::new()),
        work: Condvar::new(),
        own: (0..if sticky { n } else { 0 }).map(|_| (Mutex::new(VecDeque::new()), Condvar::new())).collect(),
    });
    if sticky {
        tracing::info!(
            "deferred lists: each title thread's lists go to one translating thread, always the same (LARP_DEFER_STICKY=1, a test switch)"
        );
    }
    let cores = std::env::var("LARP_DEFER_CORES").unwrap_or_else(|_| "free".into());
    let cores = cores.trim().to_owned();
    tracing::info!("deferred lists: on (LARP_DEFER=1), {n} translating threads, placed {cores} (LARP_DEFER_WORKERS, LARP_DEFER_CORES)");
    for i in 0..n {
        let cores = cores.clone();
        let made = std::thread::Builder::new().name(format!("larp-xlate-{i}")).spawn(move || {
            place(&cores);
            XLATE.set(true);
            loop {
                let (line, work) = pool.own.get(i).map_or((&pool.ready, &pool.work), |(line, work)| (line, work));
                let job = {
                    let mut ready = locked(line, L_READY);
                    loop {
                        if let Some(next) = next_job(&mut ready) {
                            break next;
                        }
                        ready = work.wait(ready).unwrap_or_else(|e| e.into_inner());
                    }
                };
                job.run(true);
            }
        });
        if let Err(e) = made {
            tracing::warn!(error = %e, "deferred lists: a translating thread could not be started");
        }
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> isize;
    fn SetThreadAffinityMask(thread: isize, mask: usize) -> usize;
}

fn place(cores: &str) {
    if cores == "fast" {
        crate::host::frame_thread();
    } else if let Some(mask) = cores.strip_prefix("mask:").and_then(|m| usize::from_str_radix(m.trim_start_matches("0x"), 16).ok()) {
        // SAFETY: this thread's pseudo handle and a mask of processors.
        if unsafe { SetThreadAffinityMask(GetCurrentThread(), mask) } == 0 {
            tracing::warn!("deferred lists: a translating thread could not be bound to mask {mask:#x}");
        }
    }
}

/// The list's notes are complete (its close): to the translating threads.
pub(crate) fn queue(list: usize, slot: &Arc<Slot>) {
    if exec_age_us() > 0 {
        slot.t_close.store(now_us(), Ordering::Relaxed);
    }
    slot.phase.store(QUEUED, Ordering::Release);
    add(C_QUEUED, 1);
    // `LARP_DEFER_EAGER=1` (to tell faults of the notes from faults of their lateness): the
    // list's own thread runs the notes at the close.
    static EAGER: OnceLock<bool> = OnceLock::new();
    if *EAGER.get_or_init(|| switch_on(std::env::var("LARP_DEFER_EAGER").ok().as_deref())) {
        if slot.phase.compare_exchange(QUEUED, RUNNING, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            add(C_BY_WAITER, 1);
            run(list, slot);
        }
        return;
    }
    if let Some(pool) = POOL.get() {
        give(pool, Job::List(list, slot.clone()));
    }
}

/// What the title has set, gathered from a stretch of notes that begins at a reset or at such
/// a gathering: the last value of each thing. `crate::draw::State`'s setters keep exactly the
/// last value of each (a pipeline set clears the quad mask and nothing else; a table bound
/// again with no fill note keeps what described it while its address is the same), so a
/// state given these in any order is the state the stretch left.
#[derive(Default)]
struct Set {
    pipeline: usize,
    heaps: Option<(u32, u32)>,
    roots: [Vec<Arg>; 2],
    index: Option<Option<IndexView>>,
    vertex: Vec<VertexView>,
    topology: Option<u32>,
    targets: Option<u32>,
    viewports: Option<(u32, u32)>,
    scissors: Option<(u32, u32)>,
    blend: Option<Option<[f32; 4]>>,
    stencil: Option<u32>,
    depth_bounds: Option<(f32, f32)>,
    quad: Option<u64>,
    uploads: Vec<(u64, u64)>,
}

/// A root argument as the title set it last.
#[derive(Default, Clone)]
enum Arg {
    #[default]
    None,
    Table(u64, Option<u64>),
    View(u64, u64),
    Constants(Vec<u32>),
}

/// The most vertex buffer slots gathered (a state has fewer).
const VERTEX_SLOTS: usize = 64;

impl Set {
    fn arg(&mut self, compute: bool, slot: u32) -> Option<&mut Arg> {
        let roots = &mut self.roots[usize::from(compute)];
        let slot = slot as usize;
        if slot >= 256 {
            return None;
        }
        if roots.len() <= slot {
            roots.resize(slot + 1, Arg::None);
        }
        Some(&mut roots[slot])
    }

    fn gather(old: &Notes) -> Set {
        let mut set = Set::default();
        for note in &old.notes {
            match *note {
                Note::Reset(p) => set.pipeline = p,
                Note::Pipeline(p) => {
                    set.pipeline = p;
                    set.quad = None;
                }
                Note::Topology(t) => set.topology = Some(t),
                Note::Viewports { at, count } => set.viewports = Some((at, count)),
                Note::Scissors { at, count } => set.scissors = Some((at, count)),
                Note::BlendFactor(f) => set.blend = Some(f),
                Note::StencilRef(r) => set.stencil = Some(r),
                Note::DepthBounds(a, b) => set.depth_bounds = Some((a, b)),
                Note::QuadMask(m) => set.quad = Some(m),
                Note::Heaps { at, count } => set.heaps = Some((at, count)),
                Note::Table { compute, slot, handle, noted } => {
                    if let Some(arg) = set.arg(compute, slot) {
                        let noted = match (noted, &*arg) {
                            (Some(layout), _) => Some(layout),
                            (None, Arg::Table(had, layout)) if *had == handle => *layout,
                            _ => None,
                        };
                        *arg = Arg::Table(handle, noted);
                    }
                }
                Note::View { compute, slot, address, size } => {
                    if let Some(arg) = set.arg(compute, slot) {
                        *arg = Arg::View(address, size);
                    }
                }
                Note::Constants { compute, slot, offset, at, count } => {
                    if let Some(arg) = set.arg(compute, slot) {
                        if !matches!(arg, Arg::Constants(_)) {
                            *arg = Arg::Constants(Vec::new());
                        }
                        if let Arg::Constants(c) = arg {
                            let end = offset as usize + count as usize;
                            if c.len() < end {
                                c.resize(end, 0);
                            }
                            c[offset as usize..end].copy_from_slice(&old.words[at as usize..(at + count) as usize]);
                        }
                    }
                }
                Note::IndexBuffer(v) => set.index = Some(v),
                Note::VertexBuffers { start, count, at, clear } => {
                    let end = (start as usize + count as usize).min(VERTEX_SLOTS);
                    if set.vertex.len() < end {
                        set.vertex.resize(end, VertexView::default());
                    }
                    for i in start as usize..end {
                        set.vertex[i] =
                            if clear { VertexView::default() } else { old.vertex[at as usize + (i - start as usize)] };
                    }
                }
                Note::Targets(at) => set.targets = Some(at),
                Note::UploadBlock { at, size } => set.uploads.push((at, size)),
                Note::Close
                | Note::Draw(_)
                | Note::DrawIndexed(_)
                | Note::Dispatch { .. }
                | Note::DispatchMesh(_)
                | Note::ExecuteIndirect { .. }
                | Note::BarrierGroups { .. }
                | Note::Clear(_)
                | Note::CopyBufferRegion { .. }
                | Note::CopyResource { .. }
                | Note::Write { .. } => {}
            }
        }
        set
    }

    /// Writes the set down as the beginning of `new` (empty), from `old`'s vectors.
    fn write(self, old: &Notes, new: &mut Notes) {
        let pipeline = new.pin(self.pipeline as crate::object::This);
        new.notes.push(Note::Reset(pipeline));
        for (at, size) in self.uploads {
            new.notes.push(Note::UploadBlock { at, size });
        }
        if let Some((at, count)) = self.heaps {
            let to = new.wide.len() as u32;
            new.wide.extend_from_slice(&old.wide[at as usize..(at + count) as usize]);
            new.notes.push(Note::Heaps { at: to, count });
        }
        for (compute, roots) in self.roots.into_iter().enumerate() {
            let compute = compute == 1;
            for (slot, arg) in roots.into_iter().enumerate() {
                let slot = slot as u32;
                match arg {
                    Arg::None => {}
                    Arg::Table(handle, noted) => {
                        new.table_bound(compute, slot, handle, noted);
                        new.notes.push(Note::Table { compute, slot, handle, noted });
                    }
                    Arg::View(address, size) => new.notes.push(Note::View { compute, slot, address, size }),
                    Arg::Constants(words) => {
                        let at = new.words.len() as u32;
                        new.words.extend_from_slice(&words);
                        new.notes.push(Note::Constants { compute, slot, offset: 0, at, count: words.len() as u32 });
                    }
                }
            }
        }
        if let Some(v) = self.index {
            new.notes.push(Note::IndexBuffer(v));
        }
        if !self.vertex.is_empty() {
            let at = new.vertex.len() as u32;
            new.vertex.extend_from_slice(&self.vertex);
            new.notes.push(Note::VertexBuffers { start: 0, count: self.vertex.len() as u32, at, clear: false });
        }
        if let Some(t) = self.topology {
            new.notes.push(Note::Topology(t));
        }
        if let Some(at) = self.targets {
            new.targets.push(old.targets[at as usize].clone());
            new.notes.push(Note::Targets(new.targets.len() as u32 - 1));
        }
        if let Some((at, count)) = self.viewports {
            let to = new.viewports.len() as u32;
            new.viewports.extend_from_slice(&old.viewports[at as usize..(at + count) as usize]);
            new.notes.push(Note::Viewports { at: to, count });
        }
        if let Some((at, count)) = self.scissors {
            let to = new.rects.len() as u32;
            new.rects.extend_from_slice(&old.rects[at as usize..(at + count) as usize]);
            new.notes.push(Note::Scissors { at: to, count });
        }
        if let Some(f) = self.blend {
            new.notes.push(Note::BlendFactor(f));
        }
        if let Some(r) = self.stencil {
            new.notes.push(Note::StencilRef(r));
        }
        if let Some((a, b)) = self.depth_bounds {
            new.notes.push(Note::DepthBounds(a, b));
        }
        if let Some(m) = self.quad {
            new.notes.push(Note::QuadMask(m));
        }
    }
}

/// The title's thread, with the list's notes locked, after a draw: the notes so far go to the
/// translating threads as a piece ([`Piece`]), and the list's notes begin again with what the
/// title has set ([`Set`]).
pub(crate) fn cut(list: usize, slot: &Slot, notes: &mut Notes) {
    let Some(pool) = POOL.get() else {
        return;
    };
    let since = std::time::Instant::now();
    let mut new = Notes::default();
    Set::gather(notes).write(notes, &mut new);
    let old = std::mem::replace(notes, new);
    let piece = Arc::new(Piece { phase: AtomicU8::new(QUEUED), notes: Mutex::new(old), made: Mutex::new(None) });
    locked(&slot.pieces, L_PIECES).push(piece.clone());
    slot.pieces_out.fetch_add(1, Ordering::Release);
    add(C_PIECES, 1);
    add(C_CUT_NS, since.elapsed().as_nanos() as u64);
    give(pool, Job::Piece(list, piece));
}

/// Runs the notes of a piece of `list`, whose phase the caller set to [`RUNNING`], into a host
/// list and a state of its own, and closes the host list.
fn run_piece(list: usize, piece: &Piece) {
    let mut notes = std::mem::take(&mut *piece.notes.lock().unwrap_or_else(|e| e.into_inner()));
    let since = std::time::Instant::now();
    if let Some(host) = crate::list::spare_list() {
        let state = Mutex::new(crate::list::spare_state());
        let before = (REPLAYING.replace(list), PIECE.replace((&raw const host, &raw const state)));
        crate::list::replay(list as crate::object::This, &notes);
        host.close();
        REPLAYING.set(before.0);
        PIECE.set(before.1);
        *piece.made.lock().unwrap_or_else(|e| e.into_inner()) = Some((host, state.into_inner().unwrap_or_else(|e| e.into_inner())));
    } else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("deferred lists: no host list for a piece of a list; its calls are lost (said once)"));
    }
    let ns = since.elapsed().as_nanos() as u64;
    add(C_NOTES, notes.notes.len() as u64);
    add(C_PIECE_NS, ns);
    COUNTS[C_MOST_RUN_NS].fetch_max(ns, Ordering::Relaxed);
    notes.unpin_all();
    notes.ran();
    drop(notes);
    piece.phase.store(DIRECT, Ordering::Release);
    drop(locked(&DONE.0, L_DONE));
    DONE.1.notify_all();
}

/// The list's thread: the host lists and states of the pieces cut off the list, in order, each
/// translated (by this thread if no thread had begun it, else waited for).
pub(crate) fn take_pieces(list: usize, slot: &Slot) -> Vec<(crate::host::HostList, crate::draw::State)> {
    let pieces = std::mem::take(&mut *locked(&slot.pieces, L_PIECES));
    let since = std::time::Instant::now();
    // Those no thread has begun, from the last back (the translating threads take the first).
    for piece in pieces.iter().rev() {
        if piece.phase.compare_exchange(QUEUED, RUNNING, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            run_piece(list, piece);
        }
    }
    let mut made = Vec::with_capacity(pieces.len());
    for piece in &pieces {
        let mut done = locked(&DONE.0, L_DONE);
        while piece.phase.load(Ordering::Acquire) != DIRECT {
            done = DONE.1.wait_timeout(done, std::time::Duration::from_millis(2)).unwrap_or_else(|e| e.into_inner()).0;
        }
        drop(done);
        made.extend(piece.made.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
    // Not before: while this thread runs a piece itself (above), the list's calls find the
    // piece's host list only while the count says pieces are out (`crate::list::host_list`).
    // Without that order: with the count at 0 and the list caught up, a piece's notes
    // went into the list's own open host list (which then "did not reset"), and the piece's
    // host list was closed unopened ("did not close").
    slot.pieces_out.store(0, Ordering::Release);
    add(C_PIECE_WAIT_NS, since.elapsed().as_nanos() as u64);
    made
}

/// Runs the notes of `list`, whose phase the caller set to [`RUNNING`].
fn run(list: usize, slot: &Slot) {
    let mut notes = std::mem::take(&mut *locked(&slot.notes, L_NOTES));
    let before = REPLAYING.replace(list);
    let since = std::time::Instant::now();
    crate::list::replay(list as crate::object::This, &notes);
    let ns = since.elapsed().as_nanos() as u64;
    REPLAYING.set(before);
    add(C_NOTES, notes.notes.len() as u64);
    add(C_RUN_NS, ns);
    COUNTS[C_MOST_RUN_NS].fetch_max(ns, Ordering::Relaxed);
    notes.unpin_all();
    notes.clear();
    {
        // (Its vectors' memory goes back to the list for its next notes.)
        let mut kept = locked(&slot.notes, L_NOTES);
        if kept.notes.is_empty() && kept.pins.is_empty() {
            *kept = notes;
        }
    }
    slot.phase.store(DIRECT, Ordering::Release);
    drop(locked(&DONE.0, L_DONE));
    DONE.1.notify_all();
}

/// Returns when `list` is translated as far as it was written down: runs
/// its notes on this thread if no thread has begun them, or waits for the
/// thread that has. `why`: the caller, for the counts; `execute`: the
/// title's submission waits.
pub(crate) fn settle(list: usize, slot: &Slot, why: &'static str, execute: bool) {
    // A thread that runs notes of the list (a piece's, while the title writes down more) has
    // nothing to wait for.
    if REPLAYING.get() == list {
        return;
    }
    loop {
        match slot.phase.load(Ordering::Acquire) {
            DIRECT => return,
            RUNNING => {
                if REPLAYING.get() == list {
                    return;
                }
                let since = std::time::Instant::now();
                let mut done = locked(&DONE.0, L_DONE);
                while slot.phase.load(Ordering::Acquire) == RUNNING {
                    done = DONE.1.wait_timeout(done, std::time::Duration::from_millis(2)).unwrap_or_else(|e| e.into_inner()).0;
                }
                drop(done);
                let ns = since.elapsed().as_nanos() as u64;
                add(C_WAITS, 1);
                add(C_WAIT_NS, ns);
                if execute {
                    add(C_EXEC_WAIT_NS, ns);
                }
            }
            phase => {
                if slot.phase.compare_exchange(phase, RUNNING, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    let since = std::time::Instant::now();
                    if phase == NOTING {
                        add(C_CAUGHT_UP, 1);
                        add(C_CAUGHT_NOTES, locked(&slot.notes, L_NOTES).notes.len() as u64);
                        let mut whys = WHY.lock().unwrap_or_else(|e| e.into_inner());
                        match whys.iter_mut().find(|w| w.0 == why) {
                            Some(w) => w.1 += 1,
                            None => whys.push((why, 1)),
                        }
                    } else {
                        add(C_BY_WAITER, 1);
                    }
                    run(list, slot);
                    if execute {
                        add(C_EXEC_WAIT_NS, since.elapsed().as_nanos() as u64);
                    }
                    return;
                }
            }
        }
    }
}

/// bandaid (`LARP_EXEC_ORDER=1`, off by default): at the title's execute, its lists still waiting for
/// a translating thread go to the front of the line, in the execute's order: the lists the frame waits for now are
/// translated before lists closed earlier that a later execute submits.
pub(crate) fn exec_order_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = on() && switch_on(std::env::var("LARP_EXEC_ORDER").ok().as_deref());
        if on {
            tracing::info!("deferred lists: an execute's lists not begun go to the front of the translators' line (LARP_EXEC_ORDER=1)");
        }
        on
    })
}

/// [`exec_order_on`]: the queued jobs of `lists` (in this order) to the front of the shared line; counted.
pub(crate) fn to_front(lists: &[usize]) {
    let Some(pool) = POOL.get() else { return };
    if !pool.own.is_empty() {
        return;
    }
    let mut ready = locked(&pool.ready, L_READY);
    if ready.is_empty() {
        return;
    }
    let mut mine: Vec<Job> = Vec::new();
    let mut rest: VecDeque<Job> = VecDeque::with_capacity(ready.len());
    for job in ready.drain(..) {
        match &job {
            Job::List(l, _) if lists.contains(l) => mine.push(job),
            _ => rest.push_back(job),
        }
    }
    if mine.is_empty() {
        *ready = rest;
        return;
    }
    add(C_FRONTED, mine.len() as u64);
    // (In the execute's order.)
    mine.sort_by_key(|j| match j {
        Job::List(l, _) => lists.iter().position(|x| x == l).unwrap_or(usize::MAX),
        Job::Piece(..) => usize::MAX,
    });
    for job in mine.into_iter().rev() {
        rest.push_front(job);
    }
    *ready = rest;
}

/// bandaid (`LARP_EXEC_HELP=1`, off by default): whether the title's thread that submits, while it
/// waits for a list of its submission that a translating thread runs, translates the submission's later lists
/// that no thread has begun (they are needed before the submission returns anyway).
pub(crate) fn help_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = on() && switch_on(std::env::var("LARP_EXEC_HELP").ok().as_deref());
        if on {
            tracing::info!(
                "deferred lists: an execute that waits for a list under translation translates its later lists no thread \
                 has begun meanwhile (LARP_EXEC_HELP=1)"
            );
        }
        on
    })
}

/// `settle(list, slot, "execute", true)` for the `i`-th of a submission's `lists`, with help
/// ([`help_on`]): while a translating thread runs the list, this thread runs the later lists of the
/// submission that are queued and not begun, one at a time, and looks again after each.
pub(crate) fn settle_helped(lists: &[(usize, &Slot)], i: usize) {
    let (list, slot) = lists[i];
    if REPLAYING.get() == list {
        return;
    }
    loop {
        match slot.phase.load(Ordering::Acquire) {
            DIRECT => return,
            RUNNING => {
                let since = std::time::Instant::now();
                let mut waited = false;
                while slot.phase.load(Ordering::Acquire) == RUNNING {
                    // A later list of the submission that nothing has begun: run here.
                    let later = lists[i + 1..].iter().find(|(_, s)| {
                        s.phase.load(Ordering::Acquire) == QUEUED
                            && s.phase.compare_exchange(QUEUED, RUNNING, Ordering::AcqRel, Ordering::Acquire).is_ok()
                    });
                    if let Some(&(other, other_slot)) = later {
                        add(C_HELP_LISTS, 1);
                        let at = std::time::Instant::now();
                        run(other, other_slot);
                        add(C_HELP_NS, at.elapsed().as_nanos() as u64);
                        continue;
                    }
                    waited = true;
                    let done = locked(&DONE.0, L_DONE);
                    if slot.phase.load(Ordering::Acquire) == RUNNING {
                        drop(DONE.1.wait_timeout(done, std::time::Duration::from_micros(500)).unwrap_or_else(|e| e.into_inner()));
                    }
                }
                let ns = since.elapsed().as_nanos() as u64;
                add(C_WAITS, 1);
                add(C_WAIT_NS, ns);
                add(C_EXEC_WAIT_NS, ns);
                if !waited {
                    add(C_HELP_NO_WAIT, 1);
                }
            }
            _ => return settle(list, slot, "execute", true),
        }
    }
}

/// With the frame line: the counts since the last, over `frames` frames.
pub(crate) fn report(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let aged = AGED.swap(0, Ordering::Relaxed);
    if exec_age_us() > 0 {
        tracing::info!("bandaid exec age (LARP_EXEC_AGE), a frame: {:.2} lists taken ahead of the line by their age", aged as f64 / frames);
    }
    {
        let said: Vec<String> = LOCK_HELD
            .iter()
            .zip(LOCK_NAMES)
            .map(|(l, name)| {
                let v: Vec<f64> = l.iter().map(|a| a.swap(0, Ordering::Relaxed) as f64).collect();
                format!("{name} {:.1} ({:.3} ms) / {:.1} ({:.3} ms)", v[0] / frames, v[1] / 1e6 / frames, v[2] / frames, v[3] / 1e6 / frames)
            })
            .collect();
        tracing::info!(
            "deferred lists: locks found held, a frame, by the title's threads (ms stood) / by the translating threads: {}",
            said.join("; ")
        );
    }
    let c: Vec<f64> = COUNTS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64).collect();
    let mut whys = std::mem::take(&mut *WHY.lock().unwrap_or_else(|e| e.into_inner()));
    whys.sort_by(|a, b| b.1.cmp(&a.1));
    let whys: Vec<String> = whys.iter().take(8).map(|(w, n)| format!("{w} {:.1}", *n as f64 / frames)).collect();
    tracing::info!(
        "deferred lists: a frame: {:.1} lists written down to their close ({:.1} translated by our threads, {:.1} by the \
         thread that needed them), {:.0} notes, translation {:.2} ms summed (longest list {:.2} ms); {:.1} lists caught \
         up on the title's thread at a call not written down ({:.0} notes; by call: {}); waits for a translation under \
         way {:.1}, {:.2} ms; the title's executes stood for translations {:.2} ms; pieces cut off lists (LARP_DEFER_PIECE={}) \
         {:.1} ({:.1} translated by our threads), their translation {:.2} ms summed, the cuts {:.3} ms, the lists' threads \
         stood or translated for their pieces {:.2} ms; writes into persistent tables {:.1}, of them {:.1} found draws written \
         down with the table bound and not yet translated (LARP_DEFER_TABLES={}): {:.1} lists cut for them, {:.1} pieces or \
         lists translated by the writing thread, {:.2} ms stood; records of view slots written {:.1}, {:.1} of them over \
         another view's record",
        c[C_QUEUED] / frames,
        c[C_BY_WORKER] / frames,
        c[C_BY_WAITER] / frames,
        c[C_NOTES] / frames,
        c[C_RUN_NS] / 1e6 / frames,
        c[C_MOST_RUN_NS] / 1e6,
        c[C_CAUGHT_UP] / frames,
        c[C_CAUGHT_NOTES] / frames,
        if whys.is_empty() { "none".to_owned() } else { whys.join(", ") },
        c[C_WAITS] / frames,
        c[C_WAIT_NS] / 1e6 / frames,
        c[C_EXEC_WAIT_NS] / 1e6 / frames,
        piece(),
        c[C_PIECES] / frames,
        c[C_PIECE_BY_WORKER] / frames,
        c[C_PIECE_NS] / 1e6 / frames,
        c[C_CUT_NS] / 1e6 / frames,
        c[C_PIECE_WAIT_NS] / 1e6 / frames,
        c[C_TABLE_WRITES] / frames,
        c[C_TABLE_FOUND] / frames,
        if tables_wait() { "wait" } else { "off" },
        c[C_TABLE_CUTS] / frames,
        c[C_TABLE_HELPED] / frames,
        c[C_TABLE_WAIT_NS] / 1e6 / frames,
        c[C_SLOT_WRITES] / frames,
        c[C_SLOT_REWRITES] / frames,
    );
    if exec_order_on() {
        tracing::info!("bandaid execute order (LARP_EXEC_ORDER=1), a frame: {:.1} lists moved to the front of the line at their execute", c[C_FRONTED] / frames);
    }
    if help_on() {
        tracing::info!(
            "bandaid execute help (LARP_EXEC_HELP=1), a frame: {:.1} later lists of a submission translated by its thread \
             while it waited for an earlier one, {:.2} ms; {:.1} waits that ended with no sleep",
            c[C_HELP_LISTS] / frames,
            c[C_HELP_NS] / 1e6 / frames,
            c[C_HELP_NO_WAIT] / frames,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_are_off_unless_set_to_one() {
        assert!(!switch_on(None));
        assert!(!switch_on(Some("")));
        assert!(!switch_on(Some("0")));
        assert!(!switch_on(Some("on")));
        assert!(switch_on(Some("1")));
        assert!(switch_on(Some(" 1 ")));
    }

    #[test]
    fn translating_threads_follow_bandaids_rule() {
        assert_eq!(workers_for(0), 1);
        assert_eq!(workers_for(3), 1);
        assert_eq!(workers_for(4), 2);
        assert_eq!(workers_for(6), 3);
        assert_eq!(workers_for(16), 8, "an 8-core, 16-thread host");
        assert_eq!(workers_for(32), 8);
        assert_eq!(workers_asked(None), None);
        assert_eq!(workers_asked(Some("x")), None);
        assert_eq!(workers_asked(Some(" 6")), Some(6));
    }

    #[test]
    fn piece_and_table_switches_parse() {
        assert_eq!(piece_draws(None), 0);
        assert_eq!(piece_draws(Some("abc")), 0);
        assert_eq!(piece_draws(Some("300")), 300);
        assert_eq!(piece_draws(Some("99999999")), 1 << 20);
        assert!(tables_wait_value(None));
        assert!(tables_wait_value(Some("wait")));
        assert!(!tables_wait_value(Some(" off")));
    }

    /// What `Set::gather` keeps of a stretch of notes and how `Set::write` writes it down
    /// again: the last value of each thing, a pipeline clearing the quad mask, a table bound
    /// again at its address keeping its fill note, constants merged by offset.
    #[test]
    fn a_cut_begins_with_the_last_of_everything_set() {
        let mut old = Notes::default();
        old.notes.push(Note::Reset(0));
        old.notes.push(Note::UploadBlock { at: 0x1000, size: 64 });
        old.notes.push(Note::Topology(4));
        old.notes.push(Note::QuadMask(0xF));
        old.notes.push(Note::Pipeline(0));
        old.notes.push(Note::Topology(5));
        old.words.extend_from_slice(&[1, 2, 3, 9]);
        old.notes.push(Note::Constants { compute: false, slot: 2, offset: 0, at: 0, count: 3 });
        old.notes.push(Note::Constants { compute: false, slot: 2, offset: 1, at: 3, count: 1 });
        old.notes.push(Note::Table { compute: true, slot: 1, handle: 0x40, noted: Some(0x77) });
        old.notes.push(Note::Draw([3, 1, 0, 0]));
        old.notes.push(Note::Table { compute: true, slot: 1, handle: 0x40, noted: None });
        old.notes.push(Note::Table { compute: true, slot: 3, handle: 0x80, noted: Some(0x55) });
        old.notes.push(Note::Table { compute: true, slot: 3, handle: 0x90, noted: None });
        old.notes.push(Note::View { compute: false, slot: 0, address: 0xA0, size: 16 });
        old.vertex.push(VertexView::default());
        old.vertex.push(VertexView::default());
        old.notes.push(Note::VertexBuffers { start: 1, count: 2, at: 0, clear: false });
        old.notes.push(Note::VertexBuffers { start: 2, count: 1, at: 0, clear: true });
        old.notes.push(Note::IndexBuffer(None));
        old.notes.push(Note::StencilRef(7));
        old.notes.push(Note::StencilRef(8));
        old.notes.push(Note::BlendFactor(Some([0.5; 4])));
        old.notes.push(Note::DepthBounds(0.0, 1.0));
        old.wide.extend_from_slice(&[0xAAAA, 0xBBBB]);
        old.notes.push(Note::Heaps { at: 0, count: 2 });
        old.notes.push(Note::Close);

        let mut new = Notes::default();
        Set::gather(&old).write(&old, &mut new);
        assert_eq!(
            new.notes,
            vec![
                Note::Reset(0),
                Note::UploadBlock { at: 0x1000, size: 64 },
                Note::Heaps { at: 0, count: 2 },
                Note::View { compute: false, slot: 0, address: 0xA0, size: 16 },
                Note::Constants { compute: false, slot: 2, offset: 0, at: 0, count: 3 },
                Note::Table { compute: true, slot: 1, handle: 0x40, noted: Some(0x77) },
                Note::Table { compute: true, slot: 3, handle: 0x90, noted: None },
                Note::IndexBuffer(None),
                Note::VertexBuffers { start: 0, count: 3, at: 0, clear: false },
                Note::Topology(5),
                Note::BlendFactor(Some([0.5; 4])),
                Note::StencilRef(8),
                Note::DepthBounds(0.0, 1.0),
            ],
            "the quad mask went with the pipeline set after it"
        );
        assert_eq!(new.words, vec![1, 9, 3]);
        assert_eq!(new.wide, vec![0xAAAA, 0xBBBB]);
        assert_eq!(new.vertex.len(), 3);
        assert!(new.pins.is_empty(), "no pipeline named, none held");
        assert_eq!(new.draws, 0);
    }

    #[test]
    fn notes_cleared_keep_nothing_pending() {
        let mut n = Notes::default();
        // (A persistent table's index no other test binds.)
        n.bound.push((false, 0, 7));
        n.bound_new = true;
        n.worked();
        assert_eq!(n.pending, vec![7]);
        assert_eq!(TABLE_PENDING[7].load(Ordering::Acquire), 1);
        n.notes.push(Note::Close);
        n.clear();
        assert!(n.pending.is_empty() && n.notes.is_empty() && n.bound.is_empty());
        assert_eq!(TABLE_PENDING[7].load(Ordering::Acquire), 0);
    }
}
