//! Local: `LARP_NR_QUEUE` (`graphics` unless set: everything as before). Frame generation's post-processing,
//! DLSS 5 neural rendering and DLSS frame generation's evaluations, on a queue of type COMPUTE of ours, beside
//! the title's next frame on the graphics queue, where it ran after the title's frame and before its next one.
//!
//! Why (ledger OPEN 9, PROBED 12-12): neural rendering takes ~4.4 ms and frame generation ~2.4 ms of the
//! graphics queue a frame, where the card binds. The probe (`crate::postprobe`) ran a second neural rendering
//! evaluation of each frame on a compute queue and the frame took no longer (-0.4 ms over 43 pairs): the card
//! ran it in the graphics queue's idle gaps.
//!
//! Order, one timeline on frame generation's fence ([`Presenting::fence`]):
//! - our list on the graphics queue copies the title's picture into ours as before, and our copies of what the
//!   title writes again next frame (its depth, its motion vectors, its picture without the interface: [`Prepared::capture`])
//!   and signals value `n`; the pictures are left for our queue (the kept one `NON_PIXEL_SHADER_RESOURCE`, the
//!   generated ones `UNORDERED_ACCESS`);
//! - our queue waits for `n`, evaluates neural rendering (its own session, `crate::dlssnr::apply_queue`) and
//!   frame generation (its own feature, made on its list) into those pictures, and signals `n + 1`; the pictures
//!   are left in `NON_PIXEL_SHADER_RESOURCE`, to be put in their state of rest by what next uses them
//!   ([`Presenting::unsettled`]);
//! - what shows them waits for `n + 1` (as for any value of that fence), and our next list on the graphics
//!   queue waits for it before it writes them or our copies ([`Presenting::chained`]).
//!
//! The ways:
//! - `compute`: as above;
//! - `ab`: compute and graphics in turn at each line of the pictures on screen (`crate::screenpace::line`; the
//!   features taking over start anew);
//! - `check`: as `compute`, and the graphics queue's way as before in the same list into pictures of ours nobody
//!   shows (the live neural rendering session and frame generation feature, made anew in the same frame as
//!   ours); every [`COMPARE_EVERY`] frames both ways' pictures are read back and compared texel by texel
//!   ([`line`] says how many differ, and by how much); every [`PULSE_EVERY`] paired frames both ways start anew
//!   (neural rendering and frame generation reset) and that frame is compared: with the same inputs and no
//!   history it must come out equal texel for texel, while differences that grow with the frames since are the
//!   two histories drifting apart; the hidden pictures come in two sets like the shown ones;
//! - `control`: as `check`, with our queue the graphics queue (two features of each on the same queue): what
//!   differs there is the evaluations' own, not the queue's.
//!
//! The picture on screen comes from our queue in `compute`, `ab` (its turns), `check` and `control`: none of
//! these is on by default (the rule for a change to the bytes that reach the card: on only after `check` showed
//! zero unexplained differences).

use std::any::Any;
use std::sync::atomic::AtomicBool;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::w;

use super::*;

/// Every this many frames of `check` and `control`, both ways' pictures are read back and compared.
const COMPARE_EVERY: u64 = 8;
/// `check`, `control`: every this many paired frames both ways start anew, and that frame is compared.
const PULSE_EVERY: u64 = 150;
/// `check`, `control`: frames that went one way only (neural rendering, frame generation).
static ONE_SIDED_NR: AtomicU64 = AtomicU64::new(0);
static ONE_SIDED_FG: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Graphics,
    Compute,
    Ab,
    Check,
    Control,
}

const WORDS: &[&str] = &["graphics", "0", "off", "compute", "1", "on", "ab", "check", "control"];

fn mode_of(word: Option<&str>) -> Mode {
    match word {
        Some("compute" | "1" | "on") => Mode::Compute,
        Some("ab") => Mode::Ab,
        Some("check") => Mode::Check,
        Some("control") => Mode::Control,
        _ => Mode::Graphics,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var_os("LARP_NR_QUEUE");
        let mode = mode_of(larp_core::switch::word_in("LARP_NR_QUEUE", value.as_deref(), WORDS));
        if mode != Mode::Graphics {
            tracing::info!(
                mode = ?mode,
                "frame generation's post-processing (LARP_NR_QUEUE): neural rendering and frame generation's \
                 evaluations on a compute queue of ours (ab: compute and graphics in turn at each line of the \
                 pictures on screen; check: also the graphics queue's way into pictures nobody shows, compared; \
                 control: as check, on the graphics queue)"
            );
        }
        mode
    })
}

/// `ab`: whether our queue takes the frames until the next line.
static PHASE: AtomicBool = AtomicBool::new(true);
/// Our queue gave up for the run (a queue, list, texture or feature not made, or an evaluation refused).
static BROKEN: AtomicBool = AtomicBool::new(false);
/// The last frame's way.
static WAS_QUEUE: AtomicBool = AtomicBool::new(false);
/// `check`, `control`: both ways started from the same state.
static STARTED: AtomicBool = AtomicBool::new(false);
/// Frames of `check` and `control` since the start (which of them are compared).
static PAIRED_FRAMES: AtomicU64 = AtomicU64::new(0);
/// Since the last line: frames on our queue, frames on the graphics queue.
static ON_QUEUE: AtomicU64 = AtomicU64::new(0);
static ON_GRAPHICS: AtomicU64 = AtomicU64::new(0);
/// A comparison runs (the read-back buffers are its).
static COMPARING: AtomicBool = AtomicBool::new(false);

/// What a frame does.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Plan {
    /// Neural rendering and frame generation's evaluations on our queue.
    pub(super) queue: bool,
    /// The graphics queue's way too, into our pictures nobody shows (`check`, `control`).
    pub(super) shadow: bool,
    /// Our queue is the graphics queue (`control`).
    pub(super) control: bool,
    /// Both ways' pictures are read back and compared.
    pub(super) compare: bool,
    /// The way changed since the last frame (`ab`): the features taking over start anew.
    pub(super) switched: bool,
    /// `check`, `control`: the first frame; both ways' features are made anew in it.
    pub(super) fresh: bool,
    /// `check`, `control`: both ways start anew in this frame ([`PULSE_EVERY`]).
    pub(super) pulse: bool,
    /// `check`, `control`: paired frames since both ways last started anew (0: this one).
    pub(super) since_reset: u64,
}

/// The plan of a frame that could go to our queue (`eligible`: DLSS frame generation by NGX, and the swap chain
/// on its own queue, `crate::presentqueue`).
pub(super) fn plan(eligible: bool) -> Plan {
    let m = mode();
    if m == Mode::Graphics {
        return Plan::default();
    }
    let queue = eligible
        && !BROKEN.load(Relaxed)
        && !crate::dlssnr::queue_tripped()
        && match m {
            Mode::Graphics => false,
            Mode::Compute | Mode::Check | Mode::Control => true,
            Mode::Ab => PHASE.load(Relaxed),
        };
    let was = WAS_QUEUE.swap(queue, Relaxed);
    let shadow = queue && matches!(m, Mode::Check | Mode::Control);
    let fresh = shadow && !STARTED.swap(true, Relaxed);
    let (pulse, compare, since_reset) = if shadow && !fresh {
        let since = (PAIRED_FRAMES.fetch_add(1, Relaxed) + 1) % PULSE_EVERY;
        (since == 0, since % COMPARE_EVERY == 0, since)
    } else {
        (false, false, 0)
    };
    if eligible {
        (if queue { &ON_QUEUE } else { &ON_GRAPHICS }).fetch_add(1, Relaxed);
    }
    Plan { queue, shadow, control: queue && m == Mode::Control, compare, switched: m == Mode::Ab && was != queue, fresh, pulse, since_reset }
}

fn give_up(why: &str) {
    if !BROKEN.swap(true, Relaxed) {
        tracing::warn!(
            "frame generation's post-processing (LARP_NR_QUEUE): {why}; back on the graphics queue for the run"
        );
    }
}

/// D3D12 objects, free-threaded; only held, then dropped.
struct Held<T>(T);
// SAFETY: D3D12 objects are free-threaded; the wrapper only carries them to the comparing thread or holds them.
unsafe impl<T> Send for Held<T> {}

struct Slot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// Frame generation's fence value behind its last run.
    value: u64,
}

/// Our copies of what the title writes again next frame, each at rest in `NON_PIXEL_SHADER_RESOURCE`.
struct Privates {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    bare: Option<ID3D12Resource>,
    descs: [(u64, u32, i32); 3],
}

/// One read-back buffer and where the texture's texels are in it.
struct Readback {
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}

/// The read-back buffers of one compared frame: the kept picture, then the generated ones; the graphics
/// queue's way's, then ours.
struct Pool {
    key: (u32, u32, i32, usize),
    shadow: Vec<Readback>,
    ours: Vec<Readback>,
}

struct State {
    /// Ours (`None` with `control`: the graphics queue).
    queue: Option<ID3D12CommandQueue>,
    slots: Vec<Slot>,
    /// The fence the slots' values are of (its address).
    fence: usize,
    privates: Option<Privates>,
    /// `check`, `control`: the graphics queue's way's pictures, one set for each set of the shown ones.
    shadow: [Option<Arc<Pictures>>; 2],
    /// Things replaced, each until frame generation's fence passes its value.
    retired: Vec<(u64, Box<dyn Any + Send>)>,
    /// The value of our first list, until it is seen finished (said once).
    first: Option<u64>,
}

// SAFETY: D3D12 objects are free-threaded; the rest is behind the lock.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// The read-back buffers, while no comparison has them.
static POOL: Mutex<Option<Held<Pool>>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn key(desc: &D3D12_RESOURCE_DESC) -> (u64, u32, i32) {
    (desc.Width, desc.Height, desc.Format.0)
}

/// A texture like `of` (its description), at rest in `NON_PIXEL_SHADER_RESOURCE`.
fn like(of: &ID3D12Resource) -> Option<ID3D12Resource> {
    // SAFETY: a live resource.
    let mut desc = unsafe { of.GetDesc() };
    desc.Alignment = 0;
    texture(&desc, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)
}

/// A frame's textures of ours for [`send`] (each a reference of the state's).
pub(super) struct Prepared {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    bare: Option<ID3D12Resource>,
    /// `check`, `control`: the graphics queue's way's pictures, at rest in `PICTURE_REST`.
    pub(super) shadow: Option<Arc<Pictures>>,
    /// Compared frames: the read-back buffers.
    pool: Option<Pool>,
}

/// Before frame generation's list on the graphics queue: our queue, our copies of the inputs and (`check`,
/// `control`) the graphics queue's way's pictures, made where missing or of another size. `None`: our queue
/// gave up (said), and the frame goes the graphics queue's way. A frame to be compared whose read-back
/// buffers are still being compared is not compared (`plan.compare` cleared).
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare(
    host: &Host,
    plan: &mut Plan,
    fence: &ID3D12Fence,
    sent: u64,
    size: [u32; 2],
    format: DXGI_FORMAT,
    count: usize,
    set: usize,
    copies: &InputCopies,
    hudless: Option<&ID3D12Resource>,
) -> Option<Prepared> {
    let mut guard = state();
    if guard.is_none() {
        *guard = Some(State {
            queue: None,
            slots: Vec::new(),
            fence: 0,
            privates: None,
            shadow: [None, None],
            retired: Vec::new(),
            first: None,
        });
    }
    let s = guard.as_mut()?;
    if s.queue.is_none() && !plan.control {
        let desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: plain object creation.
        match unsafe { host.device.CreateCommandQueue::<ID3D12CommandQueue>(&desc) } {
            Ok(queue) => {
                // SAFETY: a live queue.
                let _ = unsafe { queue.SetName(w!("larp frame generation's post-processing (compute)")) };
                tracing::info!("frame generation's post-processing (LARP_NR_QUEUE): a queue of type COMPUTE made");
                s.queue = Some(queue);
            }
            Err(e) => {
                give_up(&format!("no compute queue ({e})"));
                return None;
            }
        }
    }
    let at = fence.as_raw() as usize;
    if s.fence != at {
        // Another presenting side (its fence starts anew): the last one's lists all ran before it was let go.
        s.fence = at;
        for slot in &mut s.slots {
            slot.value = 0;
        }
        s.retired.clear();
    }
    // SAFETY: a live fence.
    let finished = unsafe { fence.GetCompletedValue() };
    s.retired.retain(|(value, _)| *value > finished);
    // SAFETY: live resources.
    let descs = unsafe {
        [hudless.map_or((0, 0, 0), |h| key(&h.GetDesc())), key(&copies.depth.GetDesc()), key(&copies.vectors.GetDesc())]
    };
    if s.privates.as_ref().is_none_or(|p| p.descs != descs) {
        let made = (|| {
            Some(Privates {
                depth: like(&copies.depth)?,
                vectors: like(&copies.vectors)?,
                bare: match hudless {
                    Some(h) => Some(like(h)?),
                    None => None,
                },
                descs,
            })
        })();
        let Some(made) = made else {
            give_up("our copies of the inputs could not be made");
            return None;
        };
        if let Some(old) = s.privates.replace(made) {
            s.retired.push((sent, Box::new(Held(old))));
        }
    }
    if plan.shadow {
        let key = (size[0], size[1], format.0);
        if s.shadow[set & 1].as_ref().is_none_or(|p| p.made_for != key || p.generated.len() != count) {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(size[0]),
                Height: size[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let made = (|| {
                let kept = texture(&desc, PICTURE_REST)?;
                let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
                Some(Arc::new(Pictures { kept, generated, over: Vec::new(), made_for: key, over_for: Vec::new() }))
            })();
            let Some(made) = made else {
                give_up("the pictures of the graphics queue's way could not be made");
                return None;
            };
            if let Some(old) = s.shadow[set & 1].replace(made) {
                s.retired.push((sent, Box::new(old)));
            }
        }
    }
    let p = s.privates.as_ref()?;
    let mut prepared = Prepared {
        depth: p.depth.clone(),
        vectors: p.vectors.clone(),
        bare: p.bare.clone(),
        shadow: if plan.shadow { s.shadow[set & 1].clone() } else { None },
        pool: None,
    };
    drop(guard);
    if plan.compare {
        prepared.pool = take_pool(host, (size[0], size[1], format.0, count + 1), prepared.shadow.as_deref());
        plan.compare = prepared.pool.is_some();
    }
    Some(prepared)
}

/// The read-back buffers for a frame of `key` (width, height, format, pictures), unless a comparison has them.
fn take_pool(host: &Host, key: (u32, u32, i32, usize), like: Option<&Pictures>) -> Option<Pool> {
    if COMPARING.load(Acquire) {
        return None;
    }
    let mut held = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Held(pool)) = held.take()
        && pool.key == key
    {
        return Some(pool);
    }
    drop(held);
    let picture = &like?.kept;
    // SAFETY: a live texture.
    let desc = unsafe { picture.GetDesc() };
    let one = || -> Option<Readback> {
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        // SAFETY: a description of a live texture; outputs for one subresource.
        unsafe { host.device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total)) };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let buffer_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: total,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation.
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut buffer)
                .ok()?;
        }
        let buffer = buffer?;
        crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
        Some(Readback { buffer, footprint })
    };
    let made = (|| {
        let shadow = (0..key.3).map(|_| one()).collect::<Option<Vec<_>>>()?;
        let ours = (0..key.3).map(|_| one()).collect::<Option<Vec<_>>>()?;
        Some(Pool { key, shadow, ours })
    })();
    if made.is_none() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("frame generation's post-processing (LARP_NR_QUEUE): no read-back buffers; frames not compared");
        }
    }
    made
}

/// Records a copy of `texture` (in a state that holds a copy's read) into `to`.
///
/// # Safety
/// `list` is open; `texture` is in a copy-source state on it; `to` was made for a texture of its description.
unsafe fn read_into(list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource, to: &Readback) {
    let dst = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the location only borrows the buffer for the call (no reference taken or dropped).
        pResource: unsafe { std::mem::transmute_copy(&to.buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: to.footprint },
    };
    let src = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    // SAFETY: the caller's.
    unsafe { list.CopyTextureRegion(&dst, 0, 0, 0, &src, None) };
}

impl Prepared {
    /// In frame generation's list on the graphics queue, after the pictures were copied and before anything
    /// reads them: the title's depth and motion vectors (our copies of them, at rest in `INPUT_REST`) and its
    /// picture without the interface (in `NON_PIXEL_SHADER_RESOURCE` here) copied into ours, left as found.
    pub(super) fn capture(&self, list: &ID3D12GraphicsCommandList, copies: &InputCopies, hudless: Option<&ID3D12Resource>) {
        let mut pairs: Vec<(&ID3D12Resource, &ID3D12Resource)> = vec![(&copies.depth, &self.depth), (&copies.vectors, &self.vectors)];
        if let (Some(from), Some(ours)) = (hudless, self.bare.as_ref()) {
            pairs.push((from, ours));
        }
        // SAFETY: an open list; the sources in `NON_PIXEL_SHADER_RESOURCE` (`INPUT_REST` is that), left so; ours
        // at rest there; same descriptions.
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
    }

    /// At the end of frame generation's list on the graphics queue, in a compared frame: the graphics queue's
    /// way's pictures (at rest in `PICTURE_REST`, which holds a copy's read) read back.
    pub(super) fn read_shadow(&self, list: &ID3D12GraphicsCommandList) {
        let (Some(pool), Some(shadow)) = (self.pool.as_ref(), self.shadow.as_ref()) else { return };
        let pictures = std::iter::once(&shadow.kept).chain(shadow.generated.iter());
        for (picture, to) in pictures.zip(&pool.shadow) {
            // SAFETY: an open list; the picture in `PICTURE_REST`; the buffer made for its description.
            unsafe { read_into(list, picture, to) };
        }
    }
}

/// What [`send`] needs of the frame besides [`Prepared`].
pub(super) struct Job<'a> {
    pub(super) size: [u32; 2],
    pub(super) format: DXGI_FORMAT,
    /// The frame's pictures: the kept one in `NON_PIXEL_SHADER_RESOURCE` (the title's picture in it), the
    /// generated ones in `UNORDERED_ACCESS`, as frame generation's list on the graphics queue left them.
    pub(super) pictures: &'a Arc<Pictures>,
    /// The frame has a picture without the interface (our copy of it is in [`Prepared`]).
    pub(super) hudless: bool,
    pub(super) inputs: &'a Inputs,
    pub(super) view: &'a View,
    pub(super) earlier: &'a View,
    pub(super) reset: bool,
    pub(super) each: u32,
    pub(super) wanted: Made,
    pub(super) plan: Plan,
    /// `check`, `control`: the graphics queue's way evaluated frame generation without a failure, and whether it
    /// applied neural rendering (a frame is compared only where both ways did the same).
    pub(super) shadow_ok: bool,
    pub(super) shadow_nr: bool,
}

/// What [`send`] did.
#[derive(Default)]
pub(super) struct Sent {
    /// Our list ran, behind frame generation's fence's next value ([`Presenting::sent`]).
    pub(super) ran: bool,
    /// Frame generation had a feature on our queue.
    pub(super) featured: bool,
    pub(super) failure: Option<String>,
    pub(super) invalid_parameter: bool,
    /// What our list names, until it has run.
    pub(super) keep: Option<Box<dyn Any + Send>>,
}

/// The frame generation feature for our queue: as [`make_ngx`], made on our list, without giving the generator
/// up when it is refused (our queue gives up instead).
fn make_queue_feature(list: &ID3D12GraphicsCommandList, made: Made) -> Option<Feature> {
    let (picture, render) = (made.picture, made.render);
    let ngx = crate::dlss::ngx()?;
    let _held = crate::dlss::lock();
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        tracing::error!(result = %result_text(result), "DLSS frame generation (compute queue): no parameter map");
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", picture.0);
    map.set_u32(c"Height", picture.1);
    map.set_u32(c"DLSSG.BackbufferFormat", picture.2 as u32);
    map.set_u32(c"DLSSG.InternalWidth", render[0]);
    map.set_u32(c"DLSSG.InternalHeight", render[1]);
    map.set_u32(c"DLSSG.DynamicResolution", 0);
    crate::mfg::try_unlock_loaded_providers();
    let mut handle = std::ptr::null_mut();
    // SAFETY: an open list of ours, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_FRAME_GENERATION, params, &mut handle) };
    crate::mfg::try_unlock_loaded_providers();
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        tracing::error!(
            result = %result_text(result),
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            "DLSS frame generation (compute queue): the feature could not be made"
        );
        return None;
    }
    FEATURES[made.generator.index()].fetch_add(1, Relaxed);
    tracing::info!(
        picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
        render = format_args!("{}x{}", render[0], render[1]),
        generated_each = generated_each(),
        "DLSS frame generation: feature made on a list of the compute queue (LARP_NR_QUEUE)"
    );
    Some(Feature { of: Of::Ngx(NgxFeature { handle: handle as usize, params: params as usize }), made_for: made })
}

/// After frame generation's list was sent on the graphics queue (behind `p.sent`): neural rendering and frame
/// generation's evaluations of the frame on our queue, behind a wait for that value, and our fence's next value
/// signalled behind them (`p.sent` then names it; `p.chained` set). The pictures are left in
/// `NON_PIXEL_SHADER_RESOURCE` (the caller marks them unsettled). In a compared frame, our pictures are read back
/// and compared with the graphics queue's way's on another thread when both have run.
pub(super) fn send(host: &Host, p: &mut Presenting, prepared: Prepared, job: &Job) -> Sent {
    let mut out = Sent::default();
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return out };
    let kind = if job.plan.control { D3D12_COMMAND_LIST_TYPE_DIRECT } else { D3D12_COMMAND_LIST_TYPE_COMPUTE };
    // SAFETY: our fence.
    let finished = unsafe { p.fence.GetCompletedValue() };
    let index = match s.slots.iter().position(|slot| slot.value <= finished) {
        Some(k) => k,
        None => {
            // SAFETY: plain object creation.
            let made = unsafe {
                (|| -> windows::core::Result<Slot> {
                    let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(kind)?;
                    let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, kind, &allocator, None)?;
                    crate::host::name(&list, || "larp frame generation post-processing list".into());
                    list.Close()?;
                    Ok(Slot { allocator, list, value: 0 })
                })()
            };
            match made {
                Ok(slot) => {
                    s.slots.push(slot);
                    s.slots.len() - 1
                }
                Err(e) => {
                    give_up(&format!("no list for it ({e})"));
                    return out;
                }
            }
        }
    };
    let pictures = job.pictures;
    let (size, format) = (job.size, job.format);
    let mut keep: Vec<Box<dyn Any + Send>> = Vec::new();
    let mut made_feature: Option<Option<Arc<Feature>>> = None;
    let mut queue_nr = false;
    let next = p.sent + 1;
    let slot = &mut s.slots[index];
    // SAFETY: the slot's last run has finished (our fence); the list is closed before it runs; the textures named
    // are ours, in the states the graphics queue's list left them in (above); our queue waits for that list.
    let recorded = unsafe {
        (|| -> windows::core::Result<()> {
            slot.allocator.Reset()?;
            slot.list.Reset(&slot.allocator, None)?;
            let list = &slot.list;
            // Neural rendering: as on the graphics queue (`present`), from our copies of the inputs.
            let mut nr_bare: Option<ID3D12Resource> = None;
            if crate::dlssnr::active() {
                let guides = crate::dlssnr::Guides {
                    depth: &prepared.depth,
                    vectors: &prepared.vectors,
                    render: job.inputs.render,
                    vectors_size: job.inputs.vectors_size,
                    vectors_scale: job.inputs.vectors_scale,
                    depth_inverted: job.inputs.depth_inverted,
                    reset: job.reset,
                };
                let (bare_in, with_hud_in) = match (job.hudless, prepared.bare.as_ref()) {
                    (true, Some(bare)) => (bare, Some(&pictures.kept)),
                    _ => (&pictures.kept, None),
                };
                let paired = job.plan.shadow;
                if let Some(applied) =
                    crate::dlssnr::apply_queue(host, list, size, format, bare_in, with_hud_in, &guides, paired)
                {
                    let enhanced = applied.with_hud.as_ref().unwrap_or(&applied.bare);
                    list.ResourceBarrier(&[
                        transition(enhanced, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
                        transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
                    ]);
                    list.CopyResource(&pictures.kept, enhanced);
                    list.ResourceBarrier(&[
                        transition(enhanced, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                        transition(&pictures.kept, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    ]);
                    if job.hudless {
                        nr_bare = Some(applied.bare);
                    }
                    queue_nr = true;
                    keep.push(applied.keep_alive);
                }
            }
            let fg_hudless = nr_bare.as_ref().or(if job.hudless { prepared.bare.as_ref() } else { None });
            // Frame generation: our feature (made on this list where missing).
            let feature = match p.queue_feature.clone().filter(|f| f.made_for == job.wanted) {
                Some(f) => Some(f),
                None if p.queue_refused == Some(job.wanted) => None,
                None => {
                    let f = make_queue_feature(list, job.wanted).map(Arc::new);
                    made_feature = Some(f.clone());
                    f
                }
            };
            if let Some(feature) = &feature
                && let Of::Ngx(ngx) = &feature.of
            {
                out.featured = true;
                let inputs = Inputs {
                    copies: Arc::new(InputCopies {
                        depth: prepared.depth.clone(),
                        vectors: prepared.vectors.clone(),
                        made_for: job.inputs.copies.made_for,
                    }),
                    ..job.inputs.clone()
                };
                let evaluation = Evaluation {
                    feature: ngx,
                    pictures,
                    inputs: &inputs,
                    view: job.view,
                    clip_to_earlier: single(&job.view.clip_to_clip_of(job.earlier)),
                    earlier_to_clip: single(&job.earlier.clip_to_clip_of(job.view)),
                    reset: job.reset,
                    count: job.each,
                    hudless: fg_hudless,
                };
                for k in 1..=job.each {
                    let result = evaluate(list, &evaluation, k);
                    if !succeeded(result) {
                        out.invalid_parameter = result == NGX_INVALID_PARAMETER;
                        out.failure = Some(format!("{} (on the compute queue)", evaluation_failure(result)));
                        break;
                    }
                }
                keep.push(Box::new(Held(inputs)));
            }
            let rest: Vec<_> = pictures
                .generated
                .iter()
                .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE))
                .collect();
            list.ResourceBarrier(&rest);
            if let Some(pool) = prepared.pool.as_ref() {
                let all: Vec<&ID3D12Resource> = std::iter::once(&pictures.kept).chain(pictures.generated.iter()).collect();
                let to: Vec<_> = all
                    .iter()
                    .map(|t| transition(t, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE))
                    .collect();
                list.ResourceBarrier(&to);
                for (picture, to) in all.iter().zip(&pool.ours) {
                    read_into(list, picture, to);
                }
                let back: Vec<_> = all
                    .iter()
                    .map(|t| transition(t, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE))
                    .collect();
                list.ResourceBarrier(&back);
            }
            list.Close()
        })()
    };
    let ran = recorded.and_then(|()| {
        // SAFETY: a closed list of ours; our queue, frame generation's fence.
        unsafe {
            match &s.queue {
                Some(queue) if !job.plan.control => {
                    queue.Wait(&p.fence, p.sent)?;
                    queue.ExecuteCommandLists(&[Some(slot.list.cast::<ID3D12CommandList>()?)]);
                    queue.Signal(&p.fence, next)
                }
                // `control`: the graphics queue, after frame generation's list in its order.
                _ => host.run_own(&slot.list, &p.fence, next, None),
            }
        }
    });
    match made_feature {
        Some(Some(new)) => {
            if let Some(old) = p.queue_feature.replace(new) {
                keep.push(Box::new(old));
            }
        }
        Some(None) => {
            p.queue_refused = Some(job.wanted);
            give_up("NGX made no frame generation feature on a compute list");
        }
        None => {}
    }
    match ran {
        Ok(()) => {
            slot.value = next;
            p.sent = next;
            p.chained = true;
            out.ran = true;
            if s.first.is_none() {
                s.first = Some(next);
                tracing::info!(
                    queue = if job.plan.control { "graphics (control)" } else { "compute" },
                    neural_rendering = crate::dlssnr::active(),
                    "frame generation's post-processing (LARP_NR_QUEUE): first list recorded and sent"
                );
            }
        }
        Err(e) => give_up(&format!("its list did not run ({e})")),
    }
    if out.failure.is_some() {
        give_up("frame generation's evaluation failed there");
    }
    if job.plan.shadow {
        if job.shadow_nr != queue_nr {
            ONE_SIDED_NR.fetch_add(1, Relaxed);
        }
        if job.shadow_ok != (out.ran && out.failure.is_none() && out.featured) {
            ONE_SIDED_FG.fetch_add(1, Relaxed);
        }
    }
    keep.push(Box::new(Held((prepared.depth, prepared.vectors, prepared.bare, prepared.shadow.clone()))));
    out.keep = Some(Box::new(keep));
    drop(guard);
    if let Some(pool) = prepared.pool {
        if out.ran && out.failure.is_none() && out.featured && job.shadow_ok && job.shadow_nr == queue_nr {
            compare_later(p.fence.clone(), next, pool, format.0, size, job.plan.since_reset);
        } else {
            STATS.lock().unwrap_or_else(|e| e.into_inner()).not_compared += 1;
            *POOL.lock().unwrap_or_else(|e| e.into_inner()) = Some(Held(pool));
        }
    }
    out
}

/// The comparisons of frames a like number of frames after both ways last started anew, since the start.
#[derive(Clone, Copy, Default)]
struct Bucket {
    compared: u64,
    differing: u64,
    most: u32,
    /// The differences added up, the texels differing by more than 4, the texels compared.
    sum: u64,
    over4: u64,
    texels: u64,
}

const NO_BUCKET: Bucket = Bucket { compared: 0, differing: 0, most: 0, sum: 0, over4: 0, texels: 0 };

/// The bucket of a frame compared `since` paired frames after both ways last started anew: the frame of the
/// reset, 1 to 63 frames after, 64 or more.
fn bucket(since: u64) -> usize {
    match since {
        0 => 0,
        1..=63 => 1,
        _ => 2,
    }
}

/// What the comparisons found, since the last line and since the start.
#[derive(Default)]
struct Stats {
    frames: u64,
    kept_differing: u64,
    kept_texels: u64,
    kept_most: u32,
    generated_differing: u64,
    generated_texels: u64,
    generated_most: u32,
    not_compared: u64,
    total_frames: u64,
    total_differing: u64,
    total_most: u32,
    first_said: bool,
    /// Since the start, by [`bucket`].
    after: [Bucket; 3],
    /// A differing frame of a reset was said (once).
    reset_said: bool,
}

static STATS: Mutex<Stats> = Mutex::new(Stats {
    frames: 0,
    kept_differing: 0,
    kept_texels: 0,
    kept_most: 0,
    generated_differing: 0,
    generated_texels: 0,
    generated_most: 0,
    not_compared: 0,
    total_frames: 0,
    total_differing: 0,
    total_most: 0,
    first_said: false,
    after: [NO_BUCKET; 3],
    reset_said: false,
});

/// Bytes a texel of `format` takes, where its channels are known here.
fn texel_bytes(format: i32) -> Option<usize> {
    let f = DXGI_FORMAT(format);
    if f == DXGI_FORMAT_R10G10B10A2_UNORM
        || f == DXGI_FORMAT_R8G8B8A8_UNORM
        || f == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        || f == DXGI_FORMAT_B8G8R8A8_UNORM
        || f == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
    {
        Some(4)
    } else if f == DXGI_FORMAT_R16G16B16A16_FLOAT {
        Some(8)
    } else {
        None
    }
}

fn half(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((h >> 10) & 0x1f);
    let mant = f32::from(h & 0x3ff);
    sign * match exp {
        0 => mant * 2f32.powi(-24),
        31 => f32::INFINITY,
        _ => (1.0 + mant / 1024.0) * 2f32.powi(exp - 15),
    }
}

/// The largest difference between texels `a` and `b` of `format` in any channel: in its steps for the unorm
/// formats, in thousandths for the float one.
fn texel_diff(format: i32, a: &[u8], b: &[u8]) -> u32 {
    let f = DXGI_FORMAT(format);
    if f == DXGI_FORMAT_R10G10B10A2_UNORM {
        let x = u32::from_le_bytes([a[0], a[1], a[2], a[3]]);
        let y = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let channel = |v: u32, shift: u32, bits: u32| (v >> shift) & ((1 << bits) - 1);
        [(0, 10), (10, 10), (20, 10), (30, 2)]
            .iter()
            .map(|&(shift, bits)| channel(x, shift, bits).abs_diff(channel(y, shift, bits)))
            .max()
            .unwrap_or(0)
    } else if f == DXGI_FORMAT_R16G16B16A16_FLOAT {
        (0..4)
            .map(|c| {
                let (u, v) = (u16::from_le_bytes([a[2 * c], a[2 * c + 1]]), u16::from_le_bytes([b[2 * c], b[2 * c + 1]]));
                ((half(u) - half(v)).abs() * 1000.0).min(u32::MAX as f32) as u32
            })
            .max()
            .unwrap_or(0)
    } else {
        a.iter().zip(b).map(|(x, y)| u32::from(x.abs_diff(*y))).max().unwrap_or(0)
    }
}

/// What a comparison of two read-back pictures found.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Found {
    /// Texels that differ, the largest difference, the first differing texel.
    differing: u64,
    most: u32,
    first: Option<(usize, usize)>,
    /// The differences added up, the texels differing by more than 4, the texels compared.
    sum: u64,
    over4: u64,
    texels: u64,
}

/// Two read-back pictures compared texel by texel inside their rows.
fn compare_rows(format: i32, width: usize, rows: usize, pitch: usize, a: &[u8], b: &[u8]) -> Found {
    let bytes = texel_bytes(format).unwrap_or(4);
    let mut f = Found { texels: (width * rows) as u64, ..Found::default() };
    for y in 0..rows {
        let (ra, rb) = (&a[y * pitch..y * pitch + width * bytes], &b[y * pitch..y * pitch + width * bytes]);
        if ra == rb {
            continue;
        }
        for x in 0..width {
            let (ta, tb) = (&ra[x * bytes..(x + 1) * bytes], &rb[x * bytes..(x + 1) * bytes]);
            if ta != tb {
                let d = texel_diff(format, ta, tb);
                f.differing += 1;
                f.most = f.most.max(d);
                f.sum += u64::from(d);
                f.over4 += u64::from(d > 4);
                f.first.get_or_insert((x, y));
            }
        }
    }
    f
}

/// On a thread of its own: when frame generation's fence reaches `value` (both ways' lists of the frame ran),
/// the pictures in `pool` compared; the buffers then go back for the next compared frame.
fn compare_later(fence: ID3D12Fence, value: u64, pool: Pool, format: i32, size: [u32; 2], since_reset: u64) {
    COMPARING.store(true, Release);
    let job = Held((fence, pool));
    let spawned = std::thread::Builder::new().name("larp nr queue compare".into()).spawn(move || {
        let Held((fence, pool)) = job;
        let until = Instant::now() + Duration::from_secs(3);
        // SAFETY: a live fence.
        while unsafe { fence.GetCompletedValue() } < value && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        // SAFETY: as above.
        let ran = unsafe { fence.GetCompletedValue() } >= value;
        let mut found: Vec<Found> = Vec::new();
        if ran {
            for (a, b) in pool.shadow.iter().zip(&pool.ours) {
                let pitch = a.footprint.Footprint.RowPitch as usize;
                let rows = a.footprint.Footprint.Height as usize;
                let len = pitch * rows;
                let (mut pa, mut pb) = (std::ptr::null_mut(), std::ptr::null_mut());
                // SAFETY: the copies into the buffers ran (the fence); the mappings span their rows and end below.
                unsafe {
                    if a.buffer.Map(0, None, Some(&mut pa)).is_err() {
                        continue;
                    }
                    if b.buffer.Map(0, None, Some(&mut pb)).is_err() {
                        a.buffer.Unmap(0, None);
                        continue;
                    }
                    let (sa, sb) =
                        (std::slice::from_raw_parts(pa.cast::<u8>(), len), std::slice::from_raw_parts(pb.cast::<u8>(), len));
                    found.push(compare_rows(format, size[0] as usize, rows.min(size[1] as usize), pitch, sa, sb));
                    a.buffer.Unmap(0, None);
                    b.buffer.Unmap(0, None);
                }
            }
        }
        {
            let mut st = STATS.lock().unwrap_or_else(|e| e.into_inner());
            if !ran || found.len() != pool.shadow.len() {
                st.not_compared += 1;
            } else {
                st.frames += 1;
                st.total_frames += 1;
                let (kept, generated) = found.split_first().map_or((None, &[][..]), |(k, g)| (Some(*k), g));
                let mut any = false;
                if let Some(k) = kept
                    && k.differing > 0
                {
                    st.kept_differing += 1;
                    st.kept_texels += k.differing;
                    st.kept_most = st.kept_most.max(k.most);
                    any = true;
                }
                let (gn, gmost) = generated.iter().fold((0u64, 0u32), |(n, m), g| (n + g.differing, m.max(g.most)));
                if gn > 0 {
                    st.generated_differing += 1;
                    st.generated_texels += gn;
                    st.generated_most = st.generated_most.max(gmost);
                    any = true;
                }
                if any {
                    st.total_differing += 1;
                    st.total_most = st.total_most.max(kept.map_or(0, |k| k.most)).max(gmost);
                    if !st.first_said {
                        st.first_said = true;
                        let at: Vec<String> = found
                            .iter()
                            .enumerate()
                            .map(|(i, f)| {
                                let name = if i == 0 { "kept".to_string() } else { format!("generated {i}") };
                                match f.first {
                                    Some((x, y)) => format!("{name}: {} texels, largest {}, first at {x},{y}", f.differing, f.most),
                                    None => format!("{name}: equal"),
                                }
                            })
                            .collect();
                        tracing::warn!(
                            format,
                            since_reset,
                            "frame generation's post-processing (LARP_NR_QUEUE): the first compared frame that differs \
                             between the compute queue's way and the graphics queue's: {}",
                            at.join("; ")
                        );
                    }
                }
                let b = &mut st.after[bucket(since_reset)];
                b.compared += 1;
                if any {
                    b.differing += 1;
                    b.most = b.most.max(kept.map_or(0, |k| k.most)).max(gmost);
                }
                for f in &found {
                    b.sum += f.sum;
                    b.over4 += f.over4;
                    b.texels += f.texels;
                }
                if any && since_reset == 0 && !st.reset_said {
                    st.reset_said = true;
                    let at: Vec<String> = found
                        .iter()
                        .enumerate()
                        .map(|(i, f)| {
                            let name = if i == 0 { "kept".to_string() } else { format!("generated {i}") };
                            match f.first {
                                Some((x, y)) => format!("{name}: {} texels, largest {}, first at {x},{y}", f.differing, f.most),
                                None => format!("{name}: equal"),
                            }
                        })
                        .collect();
                    tracing::warn!(
                        format,
                        "frame generation's post-processing (LARP_NR_QUEUE): a frame in which both ways started anew \
                         differs (the same inputs, no history: not the histories drifting apart): {}",
                        at.join("; ")
                    );
                }
            }
        }
        *POOL.lock().unwrap_or_else(|e| e.into_inner()) = Some(Held(pool));
        COMPARING.store(false, Release);
    });
    if spawned.is_err() {
        COMPARING.store(false, Release);
    }
}

/// At each line of the pictures on screen: the frames of each way since the last line, the comparisons
/// (`check`, `control`), and with `ab` the switch for the frames after.
pub(super) fn line() {
    let m = mode();
    if m == Mode::Graphics {
        return;
    }
    let (queue, graphics) = (ON_QUEUE.swap(0, Relaxed), ON_GRAPHICS.swap(0, Relaxed));
    let state_word = if BROKEN.load(Relaxed) || crate::dlssnr::queue_tripped() { "fell back to the graphics queue" } else { "running" };
    match m {
        Mode::Ab => {
            let was = PHASE.fetch_xor(true, Relaxed);
            tracing::info!(
                "frame generation's post-processing (LARP_NR_QUEUE=ab): {} queue over the lines above ({queue} frames \
                 on the compute queue, {graphics} on the graphics queue; {state_word}), {} queue from now",
                if was { "compute" } else { "graphics" },
                if was { "graphics" } else { "compute" },
            );
        }
        Mode::Compute => tracing::info!(
            "frame generation's post-processing (LARP_NR_QUEUE=compute): {queue} frames on the compute queue, {graphics} \
             on the graphics queue; {state_word}"
        ),
        Mode::Check | Mode::Control => {
            let mut st = STATS.lock().unwrap_or_else(|e| e.into_inner());
            tracing::info!(
                "frame generation's post-processing (LARP_NR_QUEUE={}): {queue} frames on {}, {graphics} on the graphics \
                 queue only; {} frames compared (the kept picture and the generated ones): kept differs in {} ({} texels, \
                 largest difference {}), generated in {} ({} texels, largest {}); {} not compared; since the start {} \
                 compared, {} differing (largest {}); {state_word}",
                if m == Mode::Check { "check" } else { "control" },
                if m == Mode::Check { "the compute queue" } else { "a second graphics list" },
                st.frames,
                st.kept_differing,
                st.kept_texels,
                st.kept_most,
                st.generated_differing,
                st.generated_texels,
                st.generated_most,
                st.not_compared,
                st.total_frames,
                st.total_differing,
                st.total_most,
            );
            let says: Vec<String> = ["in the frame of a reset", "1 to 63 frames after", "64 or more frames after"]
                .iter()
                .zip(&st.after)
                .map(|(name, b)| {
                    let texels = b.texels.max(1) as f64;
                    format!(
                        "{name}: {} compared, {} differing (largest {}, mean {:.4} a texel, {:.4} % of texels over 4)",
                        b.compared,
                        b.differing,
                        b.most,
                        b.sum as f64 / texels,
                        b.over4 as f64 * 100.0 / texels,
                    )
                })
                .collect();
            tracing::info!(
                "frame generation's post-processing (LARP_NR_QUEUE={}): since the start, by frames since both ways last \
                 started anew (every {PULSE_EVERY}): {}; frames that went one way only: neural rendering {}, frame \
                 generation {}",
                if m == Mode::Check { "check" } else { "control" },
                says.join("; "),
                ONE_SIDED_NR.load(Relaxed),
                ONE_SIDED_FG.load(Relaxed),
            );
            st.frames = 0;
            st.kept_differing = 0;
            st.kept_texels = 0;
            st.kept_most = 0;
            st.generated_differing = 0;
            st.generated_texels = 0;
            st.generated_most = 0;
            st.not_compared = 0;
        }
        Mode::Graphics => {}
    }
}

/// With frame generation's presenting side at hand ([`Presenting::fence`]): says once that our queue's first list
/// finished on the card.
pub(super) fn first_finished(fence: &ID3D12Fence) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(first) = s.first.filter(|f| *f != u64::MAX) else { return };
    if s.fence != fence.as_raw() as usize {
        return;
    }
    // SAFETY: a live fence.
    if unsafe { fence.GetCompletedValue() } >= first {
        s.first = Some(u64::MAX);
        tracing::info!("frame generation's post-processing (LARP_NR_QUEUE): the first list on its queue finished on the card");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_name_the_ways() {
        assert_eq!(mode_of(None), Mode::Graphics);
        for word in ["graphics", "0", "off"] {
            assert_eq!(mode_of(Some(word)), Mode::Graphics);
        }
        for word in ["compute", "1", "on"] {
            assert_eq!(mode_of(Some(word)), Mode::Compute);
        }
        assert_eq!(mode_of(Some("ab")), Mode::Ab);
        assert_eq!(mode_of(Some("check")), Mode::Check);
        assert_eq!(mode_of(Some("control")), Mode::Control);
        for word in WORDS {
            assert!(matches!(mode_of(Some(word)), Mode::Graphics | Mode::Compute | Mode::Ab | Mode::Check | Mode::Control));
        }
    }

    #[test]
    fn ten_bit_texels_differ_by_their_largest_channel() {
        let a = (100u32 | (200 << 10) | (300 << 20) | (3 << 30)).to_le_bytes();
        let b = (101u32 | (190 << 10) | (300 << 20) | (3 << 30)).to_le_bytes();
        assert_eq!(texel_diff(DXGI_FORMAT_R10G10B10A2_UNORM.0, &a, &b), 10);
        assert_eq!(texel_diff(DXGI_FORMAT_R10G10B10A2_UNORM.0, &a, &a), 0);
    }

    #[test]
    fn half_floats_differ_in_thousandths() {
        // 1.0 and 1.5 in half precision.
        let a = [0x00u8, 0x3c, 0, 0, 0, 0, 0, 0];
        let b = [0x00u8, 0x3e, 0, 0, 0, 0, 0, 0];
        assert_eq!(texel_diff(DXGI_FORMAT_R16G16B16A16_FLOAT.0, &a, &b), 500);
        assert_eq!(half(0x3c00), 1.0);
    }

    #[test]
    fn rows_are_compared_inside_their_pitch_only() {
        // 2x2 texels of 4 bytes, rows 16 bytes apart; the padding differs and is not counted.
        let mut a = vec![0u8; 32];
        let mut b = vec![0u8; 32];
        a[12] = 9;
        b[12] = 1;
        assert_eq!(compare_rows(DXGI_FORMAT_R8G8B8A8_UNORM.0, 2, 2, 16, &a, &b).differing, 0);
        b[16 + 4] = 7;
        let f = compare_rows(DXGI_FORMAT_R8G8B8A8_UNORM.0, 2, 2, 16, &a, &b);
        assert_eq!((f.differing, f.most, f.first, f.sum, f.over4, f.texels), (1, 7, Some((1, 1)), 7, 1, 4));
    }

    #[test]
    fn compared_frames_fall_in_the_bucket_of_their_frames_since_the_reset() {
        assert_eq!(bucket(0), 0);
        assert_eq!(bucket(8), 1);
        assert_eq!(bucket(63), 1);
        assert_eq!(bucket(64), 2);
        assert_eq!(bucket(PULSE_EVERY - 6), 2);
    }
}
