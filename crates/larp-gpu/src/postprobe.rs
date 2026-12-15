//! Local, measuring only: `LARP_POST_PROBE` (off unless set; `1` on, `ab` on and off at each line of the
//! pictures on screen, `crate::screenpace::line`). A second DLSS 5 neural rendering evaluation of each frame,
//! on a queue of type COMPUTE of its own, into textures nobody shows (`crate::dlssnr::apply_probe`, its own
//! features and surfaces).
//!
//! Why: the layer's post-processing (neural rendering 5.1 ms of card time a frame, frame generation ~2.4) runs
//! on the graphics queue after the title's frame, one after the other with everything else (ledger OPEN 9). A
//! compute queue may run beside the graphics queue; whether NVIDIA's NGX takes a compute list for neural
//! rendering (feature 18, undocumented) and how much of its time the card then hides behind the title's next
//! frame decide whether moving it there is worth building. This answers both without touching the picture:
//! - taken or not: an error from NGX (said, the probe stops), or the device removed (the start ends);
//! - hidden or not: with `ab`, the frame time with the probe against without it. Without overlap the frame
//!   grows by the evaluation's whole time (as on the graphics queue, ~4-5 ms); what it grows by less is hidden.
//!
//! Order: the frame's picture without the interface, its depth and its motion vectors are copied into ours at
//! the start of frame generation's list on the graphics queue ([`capture`]); our compute list waits on the
//! graphics queue for that list's fence value and evaluates ([`send`]). A frame is left out while our last
//! evaluation still runs (its inputs are being read). Only pictures of ours are written on our queue.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
    D3D12_COMMAND_QUEUE_PRIORITY_NORMAL, D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, ID3D12CommandAllocator,
    ID3D12CommandList, ID3D12CommandQueue, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::{Interface, w};

use crate::host::{Host, transition};

/// `LARP_POST_PROBE`: 0 off, 1 on, 2 on and off in turn ([`line`]).
fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var_os("LARP_POST_PROBE");
        let mode = match larp_core::switch::word_in("LARP_POST_PROBE", value.as_deref(), &["0", "off", "1", "on", "ab"]) {
            Some("1" | "on") => 1,
            Some("ab") => 2,
            _ => 0,
        };
        if mode != 0 {
            tracing::info!(
                mode = if mode == 1 { "on" } else { "ab" },
                "post-processing probe (LARP_POST_PROBE): a second neural rendering evaluation of each frame on a \
                 compute queue of its own, into textures nobody shows (measuring only; ab: on and off at each line of \
                 the pictures on screen)"
            );
        }
        mode
    })
}

/// `ab`: whether the probe runs for the frames until the next line.
static PHASE: AtomicBool = AtomicBool::new(true);
/// The probe gave up for the run (a queue, list or texture not made, or NGX refused).
static BROKEN: AtomicBool = AtomicBool::new(false);
/// Since the last line: evaluations sent, frames left out (the last still running), frames not captured.
static SENT: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);

fn on() -> bool {
    !BROKEN.load(Relaxed)
        && match mode() {
            0 => false,
            1 => true,
            _ => PHASE.load(Relaxed),
        }
}

/// Our copies of a frame's inputs (each at rest in `NON_PIXEL_SHADER_RESOURCE`).
struct Inputs {
    size: [u32; 2],
    format: DXGI_FORMAT,
    color: ID3D12Resource,
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    descs: [(u64, u32, i32); 3],
}

/// What the evaluation needs of a frame besides our copies.
#[derive(Clone, Copy)]
struct Meta {
    render: [u32; 2],
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    depth_inverted: bool,
    reset: bool,
}

struct Slot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// Our fence's value behind its last run.
    value: u64,
    keep: Option<Box<dyn Any + Send>>,
}

struct Probe {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    sent: u64,
    slots: Vec<Slot>,
    inputs: Option<Inputs>,
    /// Captured this frame and not yet sent: what [`send`] evaluates.
    captured: Option<Meta>,
    /// Inputs replaced (another size), each until our fence passes its value.
    retired: Vec<(u64, Box<dyn Any + Send>)>,
    /// Our fence's value of the first evaluation, until it is seen finished (said once).
    first: Option<u64>,
}

// SAFETY: D3D12 objects are free-threaded; the rest is behind the lock.
unsafe impl Send for Probe {}

static PROBE: Mutex<Option<Probe>> = Mutex::new(None);

/// Textures kept until our fence passes a value.
struct Kept(#[allow(dead_code)] Vec<ID3D12Resource>);
// SAFETY: D3D12 resources are free-threaded; only held, then dropped.
unsafe impl Send for Kept {}

fn held() -> MutexGuard<'static, Option<Probe>> {
    PROBE.lock().unwrap_or_else(|e| e.into_inner())
}

fn give_up(why: &str) {
    if !BROKEN.swap(true, Relaxed) {
        tracing::warn!("post-processing probe: {why}; the probe stops for this run (the picture is not affected)");
    }
}

fn make(host: &Host) -> Option<Probe> {
    let desc = D3D12_COMMAND_QUEUE_DESC {
        Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
        Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
        Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
        NodeMask: 0,
    };
    // SAFETY: plain object creation.
    let made = unsafe {
        host.device.CreateCommandQueue::<ID3D12CommandQueue>(&desc).and_then(|queue| {
            let fence = host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE)?;
            let _ = queue.SetName(w!("larp post-processing probe (compute)"));
            Ok((queue, fence))
        })
    };
    match made {
        Ok((queue, fence)) => {
            tracing::info!("post-processing probe: a queue of type COMPUTE made");
            Some(Probe { queue, fence, sent: 0, slots: Vec::new(), inputs: None, captured: None, retired: Vec::new(), first: None })
        }
        Err(e) => {
            give_up(&format!("no compute queue ({e})"));
            None
        }
    }
}

fn key(desc: &D3D12_RESOURCE_DESC) -> (u64, u32, i32) {
    (desc.Width, desc.Height, desc.Format.0)
}

/// A texture like `of` (its description), at rest in `NON_PIXEL_SHADER_RESOURCE`.
fn like(of: &ID3D12Resource) -> Option<(ID3D12Resource, (u64, u32, i32))> {
    // SAFETY: a live resource.
    let mut desc = unsafe { of.GetDesc() };
    desc.Alignment = 0;
    let made = crate::dlssfg::texture(&desc, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)?;
    Some((made, key(&desc)))
}

/// Inside frame generation's list on the graphics queue, before neural rendering: copies the frame's picture
/// without the interface (`bare`), its depth and its motion vectors (each in `NON_PIXEL_SHADER_RESOURCE`, left
/// so) into ours, for [`send`]. Nothing while the probe is off or our last evaluation still runs.
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    size: [u32; 2],
    format: DXGI_FORMAT,
    bare: &ID3D12Resource,
    depth: &ID3D12Resource,
    vectors: &ID3D12Resource,
    render: [u32; 2],
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    depth_inverted: bool,
    reset: bool,
) {
    if !on() || crate::dlssnr::probe_tripped() {
        return;
    }
    let mut guard = held();
    if guard.is_none() {
        *guard = make(host);
    }
    let Some(p) = guard.as_mut() else { return };
    // SAFETY: our fence.
    let finished = unsafe { p.fence.GetCompletedValue() };
    if finished < p.sent {
        BUSY.fetch_add(1, Relaxed);
        p.captured = None;
        return;
    }
    p.retired.retain(|(value, _)| *value > finished);
    // SAFETY: live resources.
    let descs = unsafe { [key(&bare.GetDesc()), key(&depth.GetDesc()), key(&vectors.GetDesc())] };
    if p.inputs.as_ref().is_none_or(|i| i.descs != descs || i.size != size || i.format != format) {
        let made = (|| {
            let (color, _) = like(bare)?;
            let (d, _) = like(depth)?;
            let (v, _) = like(vectors)?;
            Some(Inputs { size, format, color, depth: d, vectors: v, descs })
        })();
        let Some(made) = made else {
            give_up("its copies of the inputs could not be made");
            return;
        };
        if let Some(old) = p.inputs.replace(made) {
            p.retired.push((p.sent, Box::new(Kept(vec![old.color, old.depth, old.vectors]))));
        }
    }
    let Some(i) = p.inputs.as_ref() else { return };
    let pairs = [(bare, &i.color), (depth, &i.depth), (vectors, &i.vectors)];
    // SAFETY: an open graphics list; the sources in `NON_PIXEL_SHADER_RESOURCE` (left so), ours at rest there.
    unsafe {
        let to: Vec<_> = pairs
            .iter()
            .flat_map(|(from, ours)| {
                [
                    transition(from, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(ours, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
                ]
            })
            .collect();
        list.ResourceBarrier(&to);
        for (from, ours) in &pairs {
            list.CopyResource(*ours, *from);
        }
        let back: Vec<_> = pairs
            .iter()
            .flat_map(|(from, ours)| {
                [
                    transition(from, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                ]
            })
            .collect();
        list.ResourceBarrier(&back);
    }
    p.captured = Some(Meta { render, vectors_size, vectors_scale, depth_inverted, reset });
}

/// After frame generation's list was sent on the graphics queue, `fence` to reach `value` behind it: the
/// evaluation of what [`capture`] copied, on our compute queue behind a wait for that.
pub(crate) fn send(host: &Host, fence: &ID3D12Fence, value: u64) {
    let mut guard = held();
    let Some(p) = guard.as_mut() else { return };
    let Some(meta) = p.captured.take() else { return };
    let Some(i) = p.inputs.as_ref() else { return };
    // SAFETY: our fence.
    let finished = unsafe { p.fence.GetCompletedValue() };
    let index = match p.slots.iter().position(|s| s.value <= finished) {
        Some(k) => k,
        None => {
            // SAFETY: plain object creation.
            let made = unsafe {
                (|| -> windows::core::Result<Slot> {
                    let allocator: ID3D12CommandAllocator =
                        host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
                    let list: ID3D12GraphicsCommandList =
                        host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None)?;
                    list.Close()?;
                    Ok(Slot { allocator, list, value: 0, keep: None })
                })()
            };
            match made {
                Ok(slot) => {
                    p.slots.push(slot);
                    p.slots.len() - 1
                }
                Err(e) => {
                    give_up(&format!("no compute list ({e})"));
                    return;
                }
            }
        }
    };
    let guides = crate::dlssnr::Guides {
        depth: &i.depth,
        vectors: &i.vectors,
        render: meta.render,
        vectors_size: meta.vectors_size,
        vectors_scale: meta.vectors_scale,
        depth_inverted: meta.depth_inverted,
        reset: meta.reset,
    };
    let (size, format) = (i.size, i.format);
    let color = i.color.clone();
    let next = p.sent + 1;
    let slot = &mut p.slots[index];
    slot.keep = None;
    // SAFETY: the slot's last run has finished (our fence); the list is closed before it runs; our queue
    // waits on the graphics queue's fence for the list that wrote our copies.
    let ran = unsafe {
        (|| -> windows::core::Result<Option<Box<dyn Any + Send>>> {
            slot.allocator.Reset()?;
            slot.list.Reset(&slot.allocator, None)?;
            let applied = crate::dlssnr::apply_probe(host, &slot.list, size, format, &color, &guides);
            slot.list.Close()?;
            p.queue.Wait(fence, value)?;
            let lists = [Some(slot.list.cast::<ID3D12CommandList>()?)];
            p.queue.ExecuteCommandLists(&lists);
            p.queue.Signal(&p.fence, next)?;
            Ok(applied.map(|a| a.keep_alive))
        })()
    };
    match ran {
        Ok(keep) => {
            let evaluated = keep.is_some();
            slot.keep = keep;
            slot.value = next;
            p.sent = next;
            if evaluated {
                SENT.fetch_add(1, Relaxed);
                if p.first.is_none() {
                    p.first = Some(next);
                    tracing::info!("post-processing probe: first neural rendering evaluation recorded into a compute list and sent");
                }
            }
        }
        Err(e) => give_up(&format!("its compute list did not run ({e})")),
    }
}

/// Waits until our queue has run all that was sent to it (bounded: a removed device never signals).
pub(crate) fn flush() {
    let guard = held();
    let Some(p) = guard.as_ref() else { return };
    let until = Instant::now() + Duration::from_secs(2);
    // SAFETY: our fence.
    while unsafe { p.fence.GetCompletedValue() } < p.sent && Instant::now() < until {
        std::thread::sleep(Duration::from_micros(200));
    }
}

/// At each line of the pictures on screen: what the probe did since the last line; with `ab`, which way the
/// lines above ran and the switch for the frames after.
pub(crate) fn line() {
    let m = mode();
    if m == 0 {
        return;
    }
    let sent = SENT.swap(0, Relaxed);
    let busy = BUSY.swap(0, Relaxed);
    {
        let mut guard = held();
        if let Some(p) = guard.as_mut()
            && let Some(first) = p.first
            // SAFETY: our fence.
            && unsafe { p.fence.GetCompletedValue() } >= first
        {
            p.first = Some(u64::MAX);
            tracing::info!("post-processing probe: the first evaluation on the compute queue finished on the card");
        }
    }
    let state = if BROKEN.load(Relaxed) || crate::dlssnr::probe_tripped() { "stopped" } else { "running" };
    if m == 2 {
        let was = PHASE.fetch_xor(true, Relaxed);
        tracing::info!(
            "post-processing probe (LARP_POST_PROBE=ab): {} over the lines above ({sent} evaluations sent to the compute \
             queue, {busy} frames left out while the last still ran; {state}), {} from now",
            if was { "on" } else { "off" },
            if was { "off" } else { "on" },
        );
    } else {
        tracing::info!(
            "post-processing probe (LARP_POST_PROBE=1): {sent} evaluations sent to the compute queue, {busy} frames left \
             out while the last still ran; {state}"
        );
    }
}
