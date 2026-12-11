//! Counts, a frame, of what the lists are given that makes the card wait or switch state:
//! the title's barrier calls and what they became, descriptor heap, root signature and
//! pipeline sets (`LARP_STATE_COUNTS=1`: one line every 512 title frames), and the switch
//! `LARP_BUFFER_BARRIER=writes`.
//!
//! Why: on this PC (RTX 5070 Ti, i9-9900K) the card's time a frame is the title's own passes,
//! and rendering 44% fewer pixels took only 9% off it: its cost is by the pass, not by the
//! pixel. A wait for every shader write before each pass is such a cost, so the layer should
//! record no more of them than the title's own calls ask for.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The title's barrier calls.
pub(crate) const BARRIER_CALLS: usize = 0;
/// Of them, calls with a buffer among their barriers.
pub(crate) const BUFFER_CALLS: usize = 1;
/// Of those, calls where no buffer's barrier takes shader writes ([`shader_written`]).
pub(crate) const BUFFER_QUIET: usize = 2;
/// Waits for every shader write recorded for a buffer's barrier.
pub(crate) const BUFFER_WAITS: usize = 3;
/// Transitions of title textures.
pub(crate) const TEXTURE_TRANSITIONS: usize = 4;
/// The title's waits for earlier work (pipeline sync).
pub(crate) const SYNC_WAITS: usize = 5;
/// `SetDescriptorHeaps` on host lists by draws and dispatches.
pub(crate) const HEAP_SETS: usize = 6;
/// Root signatures set by draws and dispatches.
pub(crate) const ROOT_SETS: usize = 7;
/// Pipelines set by draws and dispatches.
pub(crate) const PIPELINE_SETS: usize = 8;
/// The other barriers of the title's passed on (aliasing, unordered access on textures or all).
pub(crate) const OTHER_BARRIERS: usize = 9;

#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);
static COUNTS: [AtomicU64; 10] = [ZERO; 10];

/// `LARP_STATE_COUNTS=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_STATE_COUNTS").is_ok_and(|v| v.trim() == "1"))
}

/// One more of `what`, while the counts are on.
#[inline]
pub(crate) fn add(what: usize, n: u64) {
    if on() {
        COUNTS[what].fetch_add(n, Relaxed);
    }
}

/// `LARP_BUFFER_BARRIER=writes`: a barrier call of the title's with buffers records the wait
/// for every shader write only if one of its buffers' barriers takes shader writes
/// ([`shader_written`]); unset, every such call records it, as before.
///
/// Why it is right: the wait stands in for the buffer's own barrier, which the host cannot
/// name (title buffers are host copies). A transition between two states neither of which
/// lets a shader or the pipeline write the buffer has no shader write to wait for: copies
/// and reads are kept in the list's order by the card without a barrier.
pub(crate) fn quiet_skipped() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_BUFFER_BARRIER").is_ok_and(|v| v.trim().eq_ignore_ascii_case("writes"));
        if on {
            tracing::info!(
                "buffer barriers (LARP_BUFFER_BARRIER=writes): the wait for every shader write is recorded only for \
                 a buffer barrier whose states take shader writes"
            );
        }
        on
    })
}

/// Whether a buffer in legacy states `states` (before and after, or-ed) can be written by a
/// shader or the pipeline: unordered access (0x8), stream out (0x100), or a ray-tracing
/// acceleration structure (0x400000), whose builds and uses the wait also orders.
pub(crate) fn shader_written(states: u32) -> bool {
    states & (0x8 | 0x100 | 0x40_0000) != 0
}

/// The counts' line, every 512 title frames while they are on; called once a title frame.
pub(crate) fn frame() {
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    if !on() || (FRAMES.fetch_add(1, Relaxed) + 1) % 512 != 0 {
        return;
    }
    let c = COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / 512.0);
    tracing::info!(
        "state counts (LARP_STATE_COUNTS), a frame over 512 title frames: {:.1} barrier calls of the title's, {:.1} \
         with a buffer ({:.1} of them with no buffer state a shader writes), {:.1} waits for every shader write \
         recorded for them; {:.1} texture transitions, {:.1} waits for earlier work, {:.1} other barriers passed \
         on; draws and dispatches set {:.1} descriptor heaps, {:.1} root signatures, {:.1} pipelines",
        c[BARRIER_CALLS],
        c[BUFFER_CALLS],
        c[BUFFER_QUIET],
        c[BUFFER_WAITS],
        c[TEXTURE_TRANSITIONS],
        c[SYNC_WAITS],
        c[OTHER_BARRIERS],
        c[HEAP_SETS],
        c[ROOT_SETS],
        c[PIPELINE_SETS]
    );
}

#[cfg(test)]
mod tests {
    use super::shader_written;

    #[test]
    fn only_states_a_shader_writes_need_the_wait() {
        // Unordered access, stream out, an acceleration structure.
        assert!(shader_written(0x8));
        assert!(shader_written(0x100));
        assert!(shader_written(0x40_0000));
        assert!(shader_written(0x8 | 0x40));
        // Common, vertex and constant buffer, index buffer, the shader resource states,
        // indirect argument, copy destination and source.
        for read in [0u32, 0x1, 0x2, 0x40, 0x80, 0x200, 0x400, 0x800, 0x1 | 0x2 | 0x40 | 0x80 | 0x200 | 0x800] {
            assert!(!shader_written(read), "{read:#x}");
        }
    }
}
