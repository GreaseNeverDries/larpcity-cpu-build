//! The submit path's zones in the profiler (builds that are its client,
//! `larp_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use larp_tracy::Zone;

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    /// Local (`LARP_SUBMIT_STAGES=1`): this guard pushed a timed place.
    timed: bool,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    let timed = times::push(place);
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, timed };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, timed }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let timed = times::push(Place::Sweep);
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, timed };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, timed }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.timed {
            times::pop();
        }
        if !larp_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    times::to(place);
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

/// Local, not upstream: the same places and stages as wall time in the log
/// (`LARP_SUBMIT_STAGES=1`, off unless set), with no profiler. A thread's
/// time goes to the place on top of its stack: a place entered inside a
/// stage stops that stage's clock until its guard goes. [`line`] says the
/// sums since the last line, per title present, beside the frame-rate line.
pub(crate) mod times {
    use super::Place;
    use std::cell::RefCell;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Instant;

    const NAMES: [&str; 26] = [
        "lock", "plan", "blocked", "sweep", "begin", "ask", "steps", "preludes", "flush", "snapshots", "pieces",
        "textures", "small+feed", "card_before", "execute", "after", "sync", "title's execute (rest)", "join", "most",
        "land", "release", "present", "signal", "wait", "frame wait",
    ];
    static NS: [AtomicU64; 26] = [const { AtomicU64::new(0) }; 26];
    static ENTERED: [AtomicU64; 26] = [const { AtomicU64::new(0) }; 26];

    /// 0: off. 1 (`LARP_SUBMIT_STAGES=stages`): the stages and parts alone, a few clock reads a
    /// submission, cheap enough for every session. 2 (`=1`): with `crate::slow`'s laps of every
    /// recorded draw and its counts, which cost clock reads a draw (measuring starts only).
    fn level() -> u8 {
        static LEVEL: OnceLock<u8> = OnceLock::new();
        *LEVEL.get_or_init(|| {
            let level = match std::env::var("LARP_SUBMIT_STAGES").ok().as_deref().map(str::trim) {
                Some("1") => 2,
                Some("stages") => 1,
                _ => 0,
            };
            match level {
                2 => tracing::info!("submit stages: wall time by stage of a submission in the log (LARP_SUBMIT_STAGES=1)"),
                1 => tracing::info!(
                    "submit stages: wall time by stage of a submission in the log, without the laps of each draw \
                     (LARP_SUBMIT_STAGES=stages)"
                ),
                _ => {}
            }
            level
        })
    }

    fn on() -> bool {
        level() != 0
    }

    thread_local! {
        static STACK: RefCell<Vec<(usize, Instant)>> = const { RefCell::new(Vec::new()) };
    }

    fn close(top: &mut (usize, Instant), now: Instant) {
        NS[top.0].fetch_add(now.duration_since(top.1).as_nanos() as u64, Relaxed);
        top.1 = now;
    }

    pub(super) fn push(place: Place) -> bool {
        if !on() {
            return false;
        }
        let now = Instant::now();
        STACK.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(top) = s.last_mut() {
                close(top, now);
            }
            s.push((place as usize, now));
        });
        ENTERED[place as usize].fetch_add(1, Relaxed);
        true
    }

    pub(super) fn pop() {
        let now = Instant::now();
        STACK.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(mut top) = s.pop() {
                close(&mut top, now);
            }
            if let Some(top) = s.last_mut() {
                top.1 = now;
            }
        });
    }

    pub(super) fn to(place: Place) {
        if !on() {
            return;
        }
        let now = Instant::now();
        STACK.with(|s| {
            if let Some(top) = s.borrow_mut().last_mut() {
                close(top, now);
                top.0 = place as usize;
            }
        });
        ENTERED[place as usize].fetch_add(1, Relaxed);
    }

    /// Parts of a stage, timed by hand where the stage is long ([`start`], [`part`]).
    const PARTS: [&str; 14] = [
        "owned sends taken",
        "fed heap taken",
        "copies sent",
        "of it runs planned",
        "texture uploads",
        "texture slots",
        "mips: kept store trimmed and taken",
        "mips: textures made",
        "mips: copies recorded",
        "mips: list sent",
        "mips: handles and slots after",
        "copies: regions recorded",
        "copies: list closed",
        "copies: list executed",
    ];
    static PART_NS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];
    /// Added to a part from a span measured elsewhere.
    pub(crate) fn add(i: usize, ns: u64) {
        if on() {
            PART_NS[i].fetch_add(ns, Relaxed);
        }
    }

    /// Whether the per-thread draw laps and counts of `crate::slow` are kept (`LARP_SUBMIT_STAGES=1`;
    /// not with `=stages`).
    pub(crate) fn counting() -> bool {
        level() == 2
    }

    /// The clock for [`part`], if the line is on.
    pub(crate) fn start() -> Option<Instant> {
        on().then(Instant::now)
    }

    /// Adds the time since `started` to part `i`; the clock for the next part.
    pub(crate) fn part(i: usize, started: Option<Instant>) -> Option<Instant> {
        let started = started?;
        let now = Instant::now();
        PART_NS[i].fetch_add(now.duration_since(started).as_nanos() as u64, Relaxed);
        Some(now)
    }

    /// The line, beside the frame-rate line: ms and entries per present.
    pub(crate) fn line() {
        if !on() {
            return;
        }
        let presents = ENTERED[Place::Present as usize].load(Relaxed).max(1) as f64;
        let mut text = String::new();
        let mut submit = 0.0;
        for (i, name) in NAMES.iter().enumerate() {
            let ms = NS[i].swap(0, Relaxed) as f64 / 1e6 / presents;
            let n = ENTERED[i].swap(0, Relaxed) as f64 / presents;
            if i <= Place::Sync as usize {
                submit += ms;
            }
            if ms >= 0.05 || n >= 0.5 {
                use std::fmt::Write;
                let _ = write!(text, "{name} {ms:.2} ({n:.1}); ");
            }
        }
        let mut parts = String::new();
        for (i, name) in PARTS.iter().enumerate() {
            use std::fmt::Write;
            let _ = write!(parts, "{name} {:.2}; ", PART_NS[i].swap(0, Relaxed) as f64 / 1e6 / presents);
        }
        let slow = if counting() { crate::slow::line(presents) } else { String::new() };
        tracing::info!("submit stages, ms a frame (entries): {text}submissions' stages in all {submit:.2}; parts: {parts}{slow}");
    }
}
