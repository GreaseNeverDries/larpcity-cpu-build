//! Local: `LARP_DSTORAGE_RAISE` (off unless set; `1` on, `ab` on and off at each frame-rate line of the log).
//! The storage workers (`larp-hle` `dstorage`, 12 on this PC, at `THREAD_PRIORITY_BELOW_NORMAL` by default) run
//! at `THREAD_PRIORITY_HIGHEST`, the priority `LARP_OPT_RECORD_PRIORITY` gives the title's recording threads.
//!
//! Why (ledger OPEN 10, 12-12): the stutters while driving into dense places are streaming bursts (1.1-1.9 GB
//! decoded per 5 s, up to ~1,950 requests queued, a request waiting 40-58 ms for a worker on average and up to
//! ~350 ms) with the drive far from its ceiling; inflate runs at 40 % of its calm speed, so the workers are
//! short of a processor. The raised recording threads push them further back: in the `ab` session of record
//! priority, bursts of 800+ MB per 5 s had requests waiting 9.7 ms on average raised against 4.9 ms not.
//! `NORMAL` would still yield to the raised recorders, hence `HIGHEST`: in a burst both share the processor.
//! What it may cost: frame time in bursts (inflate takes processor time from the title's threads). Judge with
//! `ab` in the user's own driving: requests waiting and long frames against frame time, by streaming load.
//!
//! Each worker follows the setting before its next request ([`wanted`]); one idle across a switch keeps its
//! priority until it next works (it does nothing then).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// 0 off, 1 on, 2 on and off in turn ([`line`]).
fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var_os("LARP_DSTORAGE_RAISE");
        let mode = match larp_core::switch::word_in("LARP_DSTORAGE_RAISE", value.as_deref(), &["0", "off", "1", "on", "ab"]) {
            Some("1" | "on") => 1,
            Some("ab") => 2,
            _ => 0,
        };
        if mode != 0 {
            tracing::info!(
                mode = if mode == 1 { "on" } else { "ab" },
                "storage workers at HIGHEST priority, as the title's recording threads (LARP_DSTORAGE_RAISE; ab: on and \
                 off at each frame-rate line, which says which way the line above ran)"
            );
        }
        mode
    })
}

/// `ab`: whether the workers run raised until the next frame-rate line.
static PHASE: AtomicBool = AtomicBool::new(true);

/// Whether the storage workers are to run raised now.
pub fn wanted() -> bool {
    wanted_in(mode(), PHASE.load(Relaxed))
}

fn wanted_in(mode: u8, phase: bool) -> bool {
    match mode {
        0 => false,
        1 => true,
        _ => phase,
    }
}

/// At each frame-rate line of the log (beside `LARP_OPT_RECORD_PRIORITY`'s): with `ab`, which way the storage
/// workers ran over the line above, and the switch for the frames after. Only one `ab` switch at a time gives a
/// clean reading: they all turn at the same lines.
pub(crate) fn line() {
    if mode() != 2 {
        return;
    }
    let was = PHASE.fetch_xor(true, Relaxed);
    tracing::info!(
        "storage workers (LARP_DSTORAGE_RAISE=ab): {} over the frames of the line above, {} from now",
        if was { "raised" } else { "below normal" },
        if was { "below normal" } else { "raised" },
    );
}

#[cfg(test)]
mod tests {
    use super::wanted_in;

    #[test]
    fn off_never_raises() {
        assert!(!wanted_in(0, true));
        assert!(!wanted_in(0, false));
    }

    #[test]
    fn on_always_raises() {
        assert!(wanted_in(1, true));
        assert!(wanted_in(1, false));
    }

    #[test]
    fn ab_follows_the_phase() {
        assert!(wanted_in(2, true));
        assert!(!wanted_in(2, false));
    }
}
