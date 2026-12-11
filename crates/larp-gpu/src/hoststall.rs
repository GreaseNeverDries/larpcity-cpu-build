//! Ported from Bandaid 1.0.7 (`efa018b`, `crates/larp-gpu/src/hoststall.rs`), GPL-3.0-or-later as larp.
//!
//! Thread roles for `crate::copyslab` and `crate::bufahead` (ported from larp-dilih 1.2.3's
//! `hoststall`): whether the calling thread is one of the title's, or a worker of those modules.

use std::cell::Cell;

/// The copy-slab worker (`crate::copyslab`).
pub(crate) const C_SLAB_WORKER: u8 = 4;
/// The buffer-ahead worker (`crate::bufahead`).
pub(crate) const C_AHEAD_WORKER: u8 = 7;

thread_local! {
    /// A role this thread said it has ([`set_role`]); `u8::MAX` none.
    static ROLE: Cell<u8> = const { Cell::new(u8::MAX) };
}

/// Whether the calling thread is `crate::bufahead`'s worker.
pub(crate) fn ahead_worker() -> bool {
    ROLE.get() == C_AHEAD_WORKER
}

/// Whether the calling thread is one of the title's (they carry no Rust name; the layer's threads
/// are all named), with no role of ours.
pub(crate) fn frame_thread() -> bool {
    ROLE.get() == u8::MAX && std::thread::current().name().is_none()
}

/// The calling thread is the slab worker or the buffer-ahead worker (`C_*`).
pub(crate) fn set_role(class: u8) {
    ROLE.set(class);
}

/// An end-of-run summary. This layer has no exit summaries: the modules' 5 s report lines carry
/// the same counts, so nothing is kept.
pub(crate) fn on_exit(_summary: fn()) {}
