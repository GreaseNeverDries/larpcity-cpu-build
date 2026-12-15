//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, or AMD's FSR frame
//! generation ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one to five: 2x to 6x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to five, FSR one); off until
//! asked. Unless one is named, DLSS generates where NGX offers frame
//! generation, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! DittoSR's generator ([`Generator::Ditto`]) is the FSR path
//! ([`crate::fsrfg`]) on DittoSR's runtime ([`crate::ffx::Library::Ditto`]),
//! one frame to each of the title's. It is named, never the default.
//!
//! DLSS's feature is NGX's frame generation, made and evaluated through the
//! same core the upscaler uses ([`crate::dlss`]); nothing of NVIDIA's is
//! linked. FSR's context is made and driven through AMD's runtime
//! ([`crate::ffx`]). Both write into the same pictures of ours, and need
//! the same three things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/larp` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! At a present the frames between the last picture and this one are
//! generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! The title's present call never waits for any of it.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - on: the presenting side ([`Presenting`]) is made there and the pacer
//!   started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the feature is
//!   made at the first frame with inputs;
//! - off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the feature, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - from one count to another: the feature stays, since the count is
//!   given to it with each evaluation (`DLSSG.MultiFrameCount`), not at its
//!   making; our pictures are made again for the new count and its next
//!   evaluation starts anew;
//! - from one generator to the other: the other's feature is made at the
//!   next frame with inputs, and the one before goes once the lists that
//!   named it have run; the generation starts anew.
//!
//! A generator given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why; unless one is named, the other generates if it
//! can. A feature a generator refuses to make is not asked of it again
//! for the same picture, render size and flags; it steps aside meanwhile,
//! and the other does not take over.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject};
use windows::core::Interface;

use crate::dlss::{Map, Params, init_result_text, result_text, succeeded};
use crate::host::{Host, HostList, transition};
use crate::object::This;
use crate::reflex::Presentation;

/// Local: `LARP_NR_QUEUE`, frame generation's post-processing on a compute queue of ours.
mod queue;

/// Local: at each line of the pictures on screen (`crate::screenpace::line`), what `LARP_NR_QUEUE` did.
pub(crate) fn queue_line() {
    queue::line();
}

/// `NVSDK_NGX_Feature_FrameGeneration`.
const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

/// `NVSDK_NGX_Result_FAIL_InvalidParameter`.
const NGX_INVALID_PARAMETER: u32 = 0xBAD0_0005;

/// The most frames generated to one of the title's (a 6x rate).
const MOST_GENERATED: u32 = 5;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Resting state of the separate UI target registered with AMD's proxy swap
/// chain (`ffx::STATE_PIXEL_COMPUTE_READ`, matching AMD's FidelityFX SDK
/// sample so `uiResourceCopyList` and our command list agree on both 3.1.x
/// and 4.0.x providers).
const PROXY_UI_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0,
);

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through NGX.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
    /// The layer's own, from the title's motion vectors ([`crate::mvfg`]).
    Mvfg,
    /// DittoSR's, through its runtime, on the same path as AMD's.
    Ditto,
}

impl Generator {
    const ALL: [Generator; 4] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg, Generator::Ditto];

    // MVFG scatters one key per motion texel. The vendor contexts take the depth grid.
    fn input_size(self, render: [u32; 2], vectors_size: [u32; 2]) -> [u32; 2] {
        match self {
            Generator::Mvfg => vectors_size,
            Generator::Dlss | Generator::Fsr | Generator::Ditto => render,
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Mvfg => "MVFG",
            Generator::Ditto => "DittoSR",
        }
    }

    /// What the card's time in its generation goes under
    /// (`crate::cardzones`).
    fn card_name(self) -> &'static str {
        match self {
            Generator::Dlss => "layer: DLSS frame generation",
            Generator::Fsr => "layer: FSR frame generation",
            Generator::Mvfg => "layer: MVFG frame generation",
            Generator::Ditto => "layer: DittoSR frame generation",
        }
    }

    /// The FidelityFX runtime of a generator on the FSR path.
    fn library(self) -> crate::ffx::Library {
        match self {
            Generator::Ditto => crate::ffx::Library::Ditto,
            _ => crate::ffx::Library::Amd,
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 MVFG,
/// 4 DittoSR, 0 the default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the raw hardware/driver most frames
/// each generates to one of the title's, or why it is not there.
/// (`crate::mfg::effective_max_generated` is applied dynamically so late
/// `nvngx_dlssg.dll` loads on Ada/Blackwell are never frozen at 2x.)
static OFFERED: [OnceLock<Result<u32, String>>; 4] = [const { OnceLock::new() }; 4];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 4] = [const { OnceLock::new() }; 4];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// Why `generator` has no answer of [`prepare`]'s: the layer does not answer
/// the title's upscaler. Where that is because the generator's own runtime
/// is not there (no `fsr\` or `dlss\` folder, as with an UPDATE package
/// extracted alone), that is what is said: it is what the user can mend.
fn not_prepared(generator: Generator) -> String {
    let upscaler = match generator {
        Generator::Dlss => Some(crate::dlss::DLSS),
        Generator::Fsr => Some(crate::dlss::FSR),
        Generator::Ditto => Some(crate::dlss::DITTO),
        Generator::Mvfg => None,
    };
    no_upscaler(upscaler.and_then(crate::dlss::why_missing))
}

/// [`not_prepared`]'s words, by why the generator's runtime is not there.
fn no_upscaler(runtime: Option<&str>) -> String {
    match runtime {
        Some(why) => format!("its runtime is not there ({why}), so the layer does not answer the title's upscaler"),
        None => NO_UPSCALER.to_owned(),
    }
}

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    let raw = OFFERED[generator.index()].get().cloned().unwrap_or_else(|| Err(not_prepared(generator)))?;
    Ok(match generator {
        Generator::Dlss => crate::mfg::effective_max_generated(raw).clamp(1, MOST_GENERATED),
        _ => raw,
    })
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        3 => Generator::Mvfg,
        4 => Generator::Ditto,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, an old driver, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    ASKED.store(count.min(MOST_GENERATED), Relaxed);
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR, 3 MVFG, 4 DittoSR; `None`: the
/// default, DLSS where it can generate, else FSR), from any thread at any
/// time; taken at the title's next present.
pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=4)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    if let Some(said) = crate::slfg::status() {
        return said;
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return larp_core::i18n::format("status.not_there", &[&why]),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return larp_core::i18n::text("status.fg_needs_upscaler").to_owned();
    }
    let count = asked.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        larp_core::i18n::format("status.fg_next_present", &[&generator.name()])
    } else {
        match generator {
            Generator::Dlss => larp_core::i18n::format("status.fg_dlss_active", &[&count, &(count + 1)]),
            Generator::Fsr => larp_core::i18n::format("status.fg_fsr_active", &[&count, &(count + 1), &fsr_version()]),
            Generator::Mvfg => larp_core::i18n::format("status.fg_mvfg_active", &[&count, &(count + 1)]),
            Generator::Ditto => larp_core::i18n::format("status.fg_ditto_active", &[&count, &(count + 1)]),
        }
    };
    if asked > most {
        said.push(' ');
        said.push_str(&larp_core::i18n::format("status.fg_most", &[&(most + 1)]));
    }
    if generator == Generator::Dlss
        && let Some(note) = crate::mfg::status_note()
    {
        said.push(' ');
        said.push_str(&note);
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
fn wanted() -> (Generator, u32) {
    let generator = chosen();
    match offered_by(generator) {
        Ok(most) if can(generator) => (generator, asked().min(most)),
        _ => (generator, 0),
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::ALL.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: NGX, once [`crate::dlss::prepare`] made it ready, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::ALL {
        let _ = OFFERED[generator.index()].get_or_init(|| match generator {
            Generator::Dlss => available_dlss(),
            Generator::Fsr => available_fsr(),
            Generator::Mvfg => available_mvfg(),
            Generator::Ditto => available_ditto(),
        });
        let found = offered_by(generator);
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss | Generator::Mvfg | Generator::Ditto => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

/// The most frames NGX's feature generates to one of the title's, or why
/// it is not there.
fn available_dlss() -> Result<u32, String> {
    let ngx = crate::dlss::ngx().ok_or("NGX is not ready (DLSS's line says why)")?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let _held = crate::dlss::lock();
    let mut caps = std::ptr::null_mut();
    // SAFETY: the core's export; it writes the map's pointer.
    let result = unsafe { (ngx.capability)(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!(
            "NGX gave no capability parameters ({})",
            result_text(result)
        ));
    }
    let map = Map { params: caps, layout: ngx.layout };
    let available = map.get_i32(c"FrameGeneration.Available");
    let old_driver = map.get_i32(c"FrameGeneration.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"FrameGeneration.FeatureInitResult");
    let driver = (map.get_u32(c"FrameGeneration.MinDriverVersionMajor"), map.get_u32(c"FrameGeneration.MinDriverVersionMinor"));
    let most = map.get_u32(c"DLSSG.MultiFrameCountMax");
    // SAFETY: a map from the capability call, which the caller destroys.
    unsafe { (ngx.destroy)(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err(format!("frame generation needs a newer driver (at least {:?}.{:?})", driver.0, driver.1));
    }
    if available != Some(1) {
        return Err(format!(
            "frame generation is not available (FrameGeneration.Available {available:?}, FeatureInitResult \
             {}; the model nvngx_dlssg.dll is looked for in {})",
            init_result_text(init_result),
            models_place(crate::dlss::model_folder().is_some())
        ));
    }
    if let Some(note) = count_note(most, crate::dlss::model_folder().is_some(), dlssg_version) {
        tracing::info!("{note}");
    }
    crate::mfg::try_unlock_loaded_providers();
    Ok(most.unwrap_or(1).clamp(1, MOST_GENERATED))
}

/// Where NGX looks for the model `nvngx_dlssg.dll`, as a message says it:
/// `folder_named` is whether `LARP_DLSS_PATH` names a model folder
/// (`crate::dlss::model_folder`); without one NGX has the program's own.
fn models_place(folder_named: bool) -> &'static str {
    let named = folder_named;
    if named {
        "the model folder LARP_DLSS_PATH"
    } else {
        "larp.exe's folder, as LARP_DLSS_PATH names no model folder"
    }
}

/// What is said where NGX reports no maximum of generated frames and 1 is
/// taken: `most` is its `DLSSG.MultiFrameCountMax`, none where it has none.
/// Nothing where it reports one. `folder_named` is as for [`models_place`];
/// `dlssg_version` gives what is said of the model's version
/// ([`dlssg_version`]), and is asked only for a note.
fn count_note(
    most: Option<u32>,
    folder_named: bool,
    dlssg_version: impl FnOnce() -> String,
) -> Option<String> {
    most.is_none().then(|| {
        format!(
            "frame generation by DLSS: NGX reports no maximum number of generated frames \
             (DLSSG.MultiFrameCountMax), so at most 1 is generated to each frame of the title (2x)\n  3x and 4x may \
             need a newer nvngx_dlssg.dll in {}; {}",
            models_place(folder_named),
            dlssg_version()
        )
    })
}

/// The file version of a program file (a DLL), as its version resource
/// holds it: major, minor, build and revision. Read from the resource's
/// `VS_FIXEDFILEINFO`, found by its signature with the structure version
/// 1.0 behind it (`verrsrc.h`); the signature alone is also in the code of
/// a file that reads version resources itself.
fn file_version(file: &[u8]) -> Option<[u16; 4]> {
    // The signature, then the structure's version where the whole is sought.
    let start = [0xFEEF_04BD_u32.to_le_bytes(), 0x0001_0000_u32.to_le_bytes()].concat();
    let at = file.windows(start.len()).position(|w| w == start)?;
    let u32_at = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?));
    let (most, least) = (u32_at(at + 8)?, u32_at(at + 12)?);
    Some([
        (most >> 16) as u16,
        most as u16,
        (least >> 16) as u16,
        least as u16,
    ])
}

/// Formats a 4-part DLL file version (`VS_FIXEDFILEINFO`) as
/// `major.minor.build.revision`.
fn format_version(version: [u16; 4]) -> String {
    format!("{}.{}.{}.{}", version[0], version[1], version[2], version[3])
}

/// A DLL loaded in this process: its full path and its `VS_FIXEDFILEINFO` file
/// version.
#[cfg_attr(test, derive(Clone))]
struct LoadedDll {
    path: String,
    version: [u16; 4],
}

/// Queries the loaded module `name` for its on-disk path and `VS_FIXEDFILEINFO`
/// version, pinning the module handle with `GetModuleHandleExW` while reading
/// its path. Returns `None` if the module is not loaded, its path is truncated,
/// or its version resource cannot be read.
fn loaded_dll_path_and_version(name: &str) -> Option<(std::ffi::OsString, [u16; 4])> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW};
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut module = std::ptr::null_mut();
    // SAFETY: null-terminated module name and valid out-pointer; increments refcount on success.
    if unsafe { GetModuleHandleExW(0, wide.as_ptr(), &mut module) } == 0 || module.is_null() {
        return None;
    }
    let mut path = [0u16; 1024];
    // SAFETY: pinned module handle and buffer of the length given.
    let length =
        unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
    // SAFETY: releases the reference acquired by GetModuleHandleExW above.
    unsafe { FreeLibrary(module) };
    // The whole buffer: a path cut short.
    let path = path
        .get(..length)
        .filter(|p| !p.is_empty() && p.len() < 1024)?;
    let os_path = std::ffi::OsString::from_wide(path);
    let version = file_version(&std::fs::read(&os_path).ok()?)?;
    Some((os_path, version))
}

/// Queries the loaded module `name` for its display path and version (used only
/// on `0xbad00005` failure diagnostics).
fn loaded_dll_info(name: &str) -> Option<LoadedDll> {
    let (os_path, version) = loaded_dll_path_and_version(name)?;
    Some(LoadedDll {
        path: os_path.to_string_lossy().into_owned(),
        version,
    })
}

/// Whether the loaded `nvngx_dlss.dll` and `nvngx_dlssg.dll` 4-part file
/// versions differ.
fn version_mismatch(sr_ver: [u16; 4], fg_ver: [u16; 4]) -> bool {
    sr_ver != fg_ver
}

/// Warning text when loaded `nvngx_dlss.dll` and `nvngx_dlssg.dll` versions
/// disagree after `0xbad00005` (`InvalidParameter`); `None` when all four
/// version components match.
fn version_mismatch_warning(
    sr: &LoadedDll,
    fg: &LoadedDll,
    model_folder: Option<&str>,
    on_wine: bool,
) -> Option<String> {
    if !version_mismatch(sr.version, fg.version) {
        return None;
    }
    let place = match model_folder {
        Some(folder) => format!("the DLSS model folder ({folder}) or larp.exe's folder"),
        None => "larp.exe's folder (or a folder named by LARP_DLSS_PATH)".to_owned(),
    };
    let wine_note = if on_wine {
        "; under Wine/Proton, the host NVIDIA driver's Wine copy of nvngx_dlssg.dll can shadow or mismatch a bundled nvngx_dlss.dll"
    } else {
        ""
    };
    Some(format!(
        "DLSS frame generation: nvngx_dlss.dll ({sr_ver} at {sr_path}) and nvngx_dlssg.dll \
         ({fg_ver} at {fg_path}) have mismatched versions; mismatched DLSS / DLSS-G DLLs can \
         fail evaluation with 0xbad00005 (InvalidParameter); place a matching pair in {place} \
         (NGX searches larp.exe's folder before the model folder; if 0xbad00005 recurs after \
         restarting, re-check the loaded paths reported here{wine_note})",
        sr_ver = format_version(sr.version),
        sr_path = sr.path,
        fg_ver = format_version(fg.version),
        fg_path = fg.path,
    ))
}

/// State for the one-shot `0xbad00005` DLL version mismatch check.
///
/// Retains already-read metadata for either DLL across retries so a loaded DLL
/// is not re-read from disk on repeated `0xbad00005` failures while the
/// companion DLL is absent, and stops all probing once both DLLs have been
/// compared.
struct VersionMismatchCheck {
    done: bool,
    sr: Option<LoadedDll>,
    fg: Option<LoadedDll>,
}

impl VersionMismatchCheck {
    const fn new() -> Self {
        Self {
            done: false,
            sr: None,
            fg: None,
        }
    }

    fn evaluate<F, M>(
        &mut self,
        mut lookup: F,
        model_folder: M,
        on_wine: bool,
    ) -> Option<([u16; 4], [u16; 4], String)>
    where
        F: FnMut(&str) -> Option<LoadedDll>,
        M: FnOnce() -> Option<String>,
    {
        if self.done {
            return None;
        }
        if self.sr.is_none() {
            self.sr = lookup("nvngx_dlss.dll");
        }
        if self.fg.is_none() {
            self.fg = lookup("nvngx_dlssg.dll");
        }
        let (Some(sr), Some(fg)) = (&self.sr, &self.fg) else {
            return None;
        };
        self.done = true;
        let sr_ver = sr.version;
        let fg_ver = fg.version;
        let folder = model_folder();
        let message = version_mismatch_warning(sr, fg, folder.as_deref(), on_wine);
        self.sr = None;
        self.fg = None;
        message.map(|msg| (sr_ver, fg_ver, msg))
    }
}

/// Checks once (only after an `InvalidParameter` / `0xbad00005` evaluation
/// failure) whether loaded `nvngx_dlss.dll` and `nvngx_dlssg.dll` have
/// mismatched versions, emitting at most one warning per run. Caches
/// already-read per-module metadata across retries if only one DLL is loaded,
/// and does zero work on healthy runs.
fn warn_if_dlss_version_mismatch() {
    static CHECKED: AtomicBool = AtomicBool::new(false);
    static STATE: Mutex<VersionMismatchCheck> = Mutex::new(VersionMismatchCheck::new());
    if CHECKED.load(Acquire) {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let warning = state.evaluate(loaded_dll_info, crate::dlss::model_folder, crate::host::on_wine());
    if state.done {
        CHECKED.store(true, Release);
    }
    drop(state);
    if let Some((sr_ver, fg_ver, message)) = warning {
        tracing::warn!(
            sr_version = %format_version(sr_ver),
            fg_version = %format_version(fg_ver),
            "{message}"
        );
    }
}

/// What a message says of the version of DLSS frame generation's model,
/// `nvngx_dlssg.dll`: `loaded` is the version of the file the process has
/// loaded by that name, `in_folder` that of the file in the model folder.
/// NGX may load a model from elsewhere (one it downloaded, under a name of
/// its own), so only a loaded file's version is said to be the one in use.
fn dlssg_version_said(loaded: Option<[u16; 4]>, in_folder: Option<[u16; 4]>) -> String {
    match (loaded, in_folder) {
        (Some(version), _) => {
            format!("the nvngx_dlssg.dll loaded is version {}", format_version(version))
        }
        (None, Some(version)) => format!(
            "the nvngx_dlssg.dll in the model folder is version {}; NGX may have loaded another",
            format_version(version)
        ),
        (None, None) => {
            "no nvngx_dlssg.dll is loaded by that name or in the model folder: its version is not known".to_owned()
        }
    }
}

/// [`dlssg_version_said`] of this process and its model folder; the
/// folder's file is read only where none is loaded.
fn dlssg_version() -> String {
    const FILE: &str = "nvngx_dlssg.dll";
    let in_folder = || {
        let folder = crate::dlss::model_folder()?;
        file_version(&std::fs::read(std::path::Path::new(&folder).join(FILE)).ok()?)
    };
    let loaded = loaded_dll_path_and_version(FILE).map(|(_, version)| version);
    let in_folder = if loaded.is_none() { in_folder() } else { None };
    dlssg_version_said(loaded, in_folder)
}

#[cfg(test)]
mod dlssg_version_tests {
    use super::{
        LoadedDll, NO_UPSCALER, VersionMismatchCheck, count_note, dlssg_version,
        dlssg_version_said, file_version, format_version, models_place, no_upscaler,
        version_mismatch, version_mismatch_warning,
    };

    /// A `VS_FIXEDFILEINFO` up to its file version.
    fn fixed(structure: u32, version: [u16; 4]) -> Vec<u8> {
        let [major, minor, build, revision] = version.map(u32::from);
        [
            0xFEEF_04BD,
            structure,
            (major << 16) | minor,
            (build << 16) | revision,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()
    }

    /// #4191: with no `fsr\` folder the menu said only that the layer does
    /// not answer the title's upscaler, not that the runtime is missing.
    #[test]
    fn a_generator_not_prepared_says_why_its_runtime_is_not_there() {
        let said = no_upscaler(Some("no fsr/amd_fidelityfx_loader_dx12.dll"));
        assert!(said.starts_with("its runtime is not there (no fsr/amd_fidelityfx_loader_dx12.dll)"), "{said}");
        assert_eq!(no_upscaler(None), NO_UPSCALER);
    }

    #[test]
    fn a_file_version_is_read_from_the_version_resource() {
        let mut file = vec![0x4D, 0x5A, 0x90, 0x00, 0x03];
        file.extend(fixed(0x0001_0000, [310, 2, 1, 0]));
        file.extend([0u8; 16]);
        assert_eq!(file_version(&file), Some([310, 2, 1, 0]));
    }

    /// The driver's `nvngx_dlssg.dll` 310.2.1 has the signature three times
    /// in its code before its resource, each with other bytes behind it.
    #[test]
    fn the_signature_in_code_before_the_resource_is_passed_over() {
        let mut file = fixed(0x00D8_850F, [442, 0, 18432, 0]);
        file.extend([0xCC; 3]);
        file.extend(fixed(0x0001_0000, [310, 9, 16, 0]));
        assert_eq!(file_version(&file), Some([310, 9, 16, 0]));
    }

    #[test]
    fn a_file_without_a_version_resource_has_no_version() {
        assert_eq!(file_version(b"MZ, and nothing of a version"), None);
        assert_eq!(file_version(&fixed(0x00D8_850F, [442, 0, 18432, 0])), None);
        // The resource cut short of its version.
        assert_eq!(
            file_version(&fixed(0x0001_0000, [310, 2, 1, 0])[..12]),
            None
        );
        assert_eq!(file_version(&[]), None);
    }

    #[test]
    fn the_loaded_file_is_the_one_whose_version_is_said_to_be_in_use() {
        let said = dlssg_version_said(Some([310, 2, 1, 0]), Some([310, 9, 16, 0]));
        assert_eq!(said, "the nvngx_dlssg.dll loaded is version 310.2.1.0");
    }

    #[test]
    fn the_folders_file_is_not_said_to_be_the_one_in_use() {
        let said = dlssg_version_said(None, Some([310, 9, 16, 0]));
        assert_eq!(
            said,
            "the nvngx_dlssg.dll in the model folder is version 310.9.16.0; NGX may have loaded another"
        );
    }

    #[test]
    fn no_file_found_is_said_so() {
        let said = dlssg_version_said(None, None);
        assert_eq!(
            said,
            "no nvngx_dlssg.dll is loaded by that name or in the model folder: its version is not known"
        );
    }

    /// Whatever this process and its environment have, one of the three is said.
    #[test]
    fn something_is_said_of_this_process() {
        let said = dlssg_version();
        assert!(said.contains("nvngx_dlssg.dll"), "{said}");
    }

    #[test]
    fn a_missing_most_count_is_noted_with_the_models_version() {
        let note = count_note(None, true, || {
            "the nvngx_dlssg.dll loaded is version 310.2.1.0".to_owned()
        })
        .expect("a note");
        assert!(
            note.contains("at most 1 is generated to each frame of the title (2x)"),
            "{note}"
        );
        assert!(note.starts_with("frame generation by DLSS: "), "{note}");
        assert!(note.contains("DLSSG.MultiFrameCountMax"), "{note}");
        assert!(
            note.contains("3x and 4x may need a newer nvngx_dlssg.dll"),
            "{note}"
        );
        assert!(
            note.ends_with(
                "in the model folder LARP_DLSS_PATH; the nvngx_dlssg.dll loaded is version 310.2.1.0"
            ),
            "{note}"
        );
    }

    #[test]
    fn without_a_model_folder_the_note_names_the_programs_own() {
        let note =
            count_note(None, false, || "its version is not known".to_owned()).expect("a note");
        assert!(
            note.ends_with(
                "nvngx_dlssg.dll in larp.exe's folder, as LARP_DLSS_PATH names no model folder; its version is not known"
            ),
            "{note}"
        );
        assert!(!note.contains("the model folder LARP_DLSS_PATH"), "{note}");
    }

    #[test]
    fn the_models_place_is_the_folder_named_or_the_programs_own() {
        assert_eq!(models_place(true), "the model folder LARP_DLSS_PATH");
        assert_eq!(
            models_place(false),
            "larp.exe's folder, as LARP_DLSS_PATH names no model folder"
        );
    }

    #[test]
    fn a_most_count_ngx_reports_is_not_noted_and_no_file_is_read() {
        for most in [1, 3] {
            assert_eq!(
                count_note(Some(most), true, || panic!("the version was asked for")),
                None
            );
            assert_eq!(
                count_note(Some(most), false, || panic!("the version was asked for")),
                None
            );
        }
    }

    #[test]
    fn format_version_joins_all_four_parts() {
        assert_eq!(format_version([310, 9, 16, 0]), "310.9.16.0");
        assert_eq!(format_version([310, 2, 1, 0]), "310.2.1.0");
        assert_eq!(format_version([3, 7, 20, 4]), "3.7.20.4");
    }

    #[test]
    fn matching_dlss_versions_are_not_mismatched() {
        assert!(!version_mismatch([310, 9, 16, 0], [310, 9, 16, 0]));
        assert!(!version_mismatch([3, 7, 20, 4], [3, 7, 20, 4]));
    }

    #[test]
    fn differing_dlss_and_dlssg_versions_are_mismatched() {
        assert!(version_mismatch([310, 9, 16, 0], [310, 2, 1, 0]));
        assert!(version_mismatch([310, 9, 16, 0], [310, 9, 15, 0]));
        assert!(version_mismatch([310, 9, 16, 0], [310, 9, 16, 1]));
        assert!(version_mismatch([3, 7, 20, 0], [310, 2, 1, 0]));
    }

    #[test]
    fn version_mismatch_warning_names_both_paths_versions_and_remediation() {
        let sr = LoadedDll {
            path: r"Z:\larp\dlss\nvngx_dlss.dll".to_owned(),
            version: [310, 9, 16, 0],
        };
        let fg_old = LoadedDll {
            path: r"C:\windows\system32\nvngx_dlssg.dll".to_owned(),
            version: [310, 2, 1, 0],
        };
        let fg_same = LoadedDll {
            path: r"Z:\larp\dlss\nvngx_dlssg.dll".to_owned(),
            version: [310, 9, 16, 0],
        };

        assert_eq!(
            version_mismatch_warning(&sr, &fg_same, Some(r"Z:\larp\dlss"), true),
            None
        );

        let warned_wine = version_mismatch_warning(&sr, &fg_old, Some(r"Z:\larp\dlss"), true)
            .expect("mismatch warning on Wine");
        assert!(warned_wine.contains("310.9.16.0"), "{warned_wine}");
        assert!(warned_wine.contains("310.2.1.0"), "{warned_wine}");
        assert!(warned_wine.contains(&sr.path), "{warned_wine}");
        assert!(warned_wine.contains(&fg_old.path), "{warned_wine}");
        assert!(warned_wine.contains("0xbad00005"), "{warned_wine}");
        assert!(warned_wine.contains(r"Z:\larp\dlss"), "{warned_wine}");
        assert!(warned_wine.contains("Wine/Proton"), "{warned_wine}");

        let warned_win = version_mismatch_warning(&sr, &fg_old, None, false)
            .expect("mismatch warning on native Windows");
        assert!(warned_win.contains("larp.exe's folder"), "{warned_win}");
        assert!(warned_win.contains("LARP_DLSS_PATH"), "{warned_win}");
        assert!(!warned_win.contains("Wine/Proton"), "{warned_win}");
    }

    #[test]
    fn mismatch_check_caches_present_dll_across_retries_until_companion_loads() {
        use std::cell::Cell;

        let sr = LoadedDll {
            path: r"Z:\larp\dlss\nvngx_dlss.dll".to_owned(),
            version: [310, 9, 16, 0],
        };
        let fg = LoadedDll {
            path: r"C:\windows\system32\nvngx_dlssg.dll".to_owned(),
            version: [310, 2, 1, 0],
        };

        let mut check = VersionMismatchCheck::new();
        let sr_lookups = Cell::new(0usize);
        let fg_lookups = Cell::new(0usize);
        let fg_loaded = Cell::new(false);

        let lookup = |name: &str| match name {
            "nvngx_dlss.dll" => {
                sr_lookups.set(sr_lookups.get() + 1);
                Some(sr.clone())
            }
            "nvngx_dlssg.dll" => {
                fg_lookups.set(fg_lookups.get() + 1);
                fg_loaded.get().then(|| fg.clone())
            }
            other => panic!("unexpected module query: {other}"),
        };

        // First two retries: only nvngx_dlss.dll is loaded. It must be read once and cached.
        assert!(check.evaluate(lookup, || panic!("folder queried early"), true).is_none());
        assert!(check.evaluate(lookup, || panic!("folder queried early"), true).is_none());
        assert!(!check.done);
        assert_eq!(sr_lookups.get(), 1);
        assert_eq!(fg_lookups.get(), 2);

        // Third retry: companion DLL loads; cached SR metadata is reused and warning fires once.
        fg_loaded.set(true);
        let (sr_ver, fg_ver, msg) = check
            .evaluate(lookup, || Some(r"Z:\larp\dlss".to_owned()), true)
            .expect("mismatch warning once both DLLs are loaded");
        assert_eq!(sr_ver, [310, 9, 16, 0]);
        assert_eq!(fg_ver, [310, 2, 1, 0]);
        assert!(msg.contains("310.9.16.0") && msg.contains("310.2.1.0"), "{msg}");
        assert!(check.done);
        assert_eq!(sr_lookups.get(), 1);
        assert_eq!(fg_lookups.get(), 3);

        // Subsequent retries after completion must perform zero lookups.
        assert!(check.evaluate(lookup, || panic!("folder queried after done"), true).is_none());
        assert_eq!(sr_lookups.get(), 1);
        assert_eq!(fg_lookups.get(), 3);
    }

    #[test]
    fn mismatch_check_does_not_reread_fg_dll_when_sr_is_never_loaded() {
        let fg = LoadedDll {
            path: r"C:\windows\system32\nvngx_dlssg.dll".to_owned(),
            version: [310, 2, 1, 0],
        };

        let mut check = VersionMismatchCheck::new();
        let mut sr_lookups = 0usize;
        let mut fg_lookups = 0usize;

        for _ in 0..8 {
            let res = check.evaluate(
                |name| match name {
                    "nvngx_dlss.dll" => {
                        sr_lookups += 1;
                        None
                    }
                    "nvngx_dlssg.dll" => {
                        fg_lookups += 1;
                        Some(fg.clone())
                    }
                    other => panic!("unexpected module query: {other}"),
                },
                || panic!("folder queried while SR absent"),
                false,
            );
            assert!(res.is_none());
        }

        // Only nvngx_dlss.dll (not loaded) is probed on retries; loaded nvngx_dlssg.dll is read once.
        assert_eq!(sr_lookups, 8);
        assert_eq!(fg_lookups, 1);
        assert!(!check.done);
    }
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
/// The layer's own generator needs only the frame's inputs, which come with the title's upscaler dispatch.
fn available_mvfg() -> Result<u32, String> {
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    Ok(crate::mvfg::MOST)
}

fn available_fsr() -> Result<u32, String> {
    let amd = crate::ffx::Library::Amd;
    crate::ffx::prepare(amd).map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> =
        crate::ffx::versions(amd, crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// The most frames DittoSR generates to one of the title's, or why it is
/// not there: its runtime. It lists no frame generation versions; whether
/// it makes a context (its ini's `frame_gen=1`) is found when one is made.
fn available_ditto() -> Result<u32, String> {
    crate::ffx::prepare(crate::ffx::Library::Ditto).map_err(|why| format!("DittoSR is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
pub(crate) struct InputCopies {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    /// Width, height and format of the title's two textures.
    made_for: [(u64, u32, i32); 2],
}

fn input_sizes_fit(render: [u32; 2], vectors: [u32; 2], made_for: [(u64, u32, i32); 2]) -> bool {
    [render, vectors].into_iter().zip(made_for).all(|(size, (width, height, _))| {
        !size.contains(&0) && u64::from(size[0]) <= width && size[1] <= height
    })
}

/// A frame's inputs, from its dispatch to its present. Cloning one shares the
/// depth and motion-vector textures (an `Arc`), so Neural Rendering's read
/// ([`submitted_inputs_for_nr`]) and Streamline's take ([`for_streamline`]) read
/// the same copies.
#[derive(Clone)]
pub(crate) struct Inputs {
    pub(crate) copies: Arc<InputCopies>,
    pub(crate) render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    jitter: [f32; 2],
    pub(crate) reset: bool,
    planes: [f32; 2],
    fov: f32,
    pub(crate) depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
}

/// The most recently submitted upscaler inputs, for DLSS 5 Neural Rendering
/// at the present: with Streamline's frame generation live a clone, left for
/// Streamline to take this present ([`for_streamline`]; the clone shares the
/// depth and motion-vector textures, so both read the same copies), else
/// taken.
pub(crate) fn submitted_inputs_for_nr(streamline: bool) -> Option<Inputs> {
    read_for_nr(&mut held(&SUBMITTED), streamline)
}

/// [`submitted_inputs_for_nr`] on `slot`.
fn read_for_nr<T: Clone>(slot: &mut Option<T>, streamline: bool) -> Option<T> {
    if streamline { slot.clone() } else { slot.take() }
}

#[cfg(test)]
#[test]
fn neural_rendering_leaves_the_inputs_for_streamline() {
    // Streamline live: NR reads them, and Streamline's take still finds them
    // (taking them here left its frame generation without inputs).
    let mut slot = Some("frame 1");
    assert_eq!(read_for_nr(&mut slot, true), Some("frame 1"));
    assert_eq!(slot.take(), Some("frame 1"));
    // larp presents the frame itself: NR takes them, as before.
    let mut slot = Some("frame 2");
    assert_eq!(read_for_nr(&mut slot, false), Some("frame 2"));
    assert_eq!(slot, None);
}

static COPIES: Mutex<Option<Arc<InputCopies>>> = Mutex::new(None);

/// Inputs by the title list their dispatch was recorded into, until that
/// list is submitted; and whether there are any.
static PENDING: Mutex<Vec<(usize, Inputs)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The inputs of the dispatch last submitted, until a present takes them.
static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
pub(crate) fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| {
            crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t);
            crate::residency::set_resource(&host.device, t, crate::residency::Priority::Critical);
        }),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Our copies for a depth and a motion vector texture of the title: the
/// ones there are if they fit, else new ones.
fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    let mut slot = held(&COPIES);
    if let Some(copies) = slot.as_ref().filter(|c| c.made_for == [depth_key, vectors_key]) {
        return Some(copies.clone());
    }
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let made = Arc::new(InputCopies {
        depth: texture(&like(depth_desc), INPUT_REST)?,
        vectors: texture(&like(vectors_desc), INPUT_REST)?,
        made_for: [depth_key, vectors_key],
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    *slot = Some(made.clone());
    Some(made)
}

/// What the card's time in [`dispatched`]'s copies goes under
/// (`crate::cardzones`).
pub(crate) const CARD_INPUTS: &str = "layer: frame generation's copies of depth and motion vectors";

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    // Streamline's frame generation (`crate::slfg`) and DLSS 5 (`crate::dlssnr`)
    // share the same captured depth and motion vectors.
    if generated_each() == 0 && !(crate::slfg::live() && asked() != 0) && !crate::dlssnr::active() {
        return;
    }
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_resource(d.depth), crate::resource::host_resource(d.vectors)) else {
        return;
    };
    let Some(copies) = input_copies(depth, vectors) else { return };
    const COPY_SOURCE: u32 = 0x800;
    crate::list::uses(list, d.depth, COPY_SOURCE);
    crate::list::uses(list, d.vectors, COPY_SOURCE);
    crate::cardzones::own(list, CARD_INPUTS);
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(&copies.depth, depth);
        list.list.CopyResource(&copies.vectors, vectors);
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
    };
    let key = title_list as usize;
    let mut pending = held(&PENDING);
    // A list may record another upscaler dispatch before it is submitted.
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, inputs));
    PENDING_ANY.store(true, Relaxed);
}

/// Remove only the dispatch recorded on this list.
pub(super) fn take_pending<T>(pending: &mut Vec<(usize, T)>, list: usize) -> Option<T> {
    let index = pending.iter().position(|(key, _)| *key == list)?;
    Some(pending.remove(index).1)
}

/// The title discards this recording on list reset or destruction. Inputs
/// already moved to SUBMITTED still belong to the upcoming present.
pub(crate) fn discard_recording(list: This) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    let _ = take_pending(&mut pending, list as usize);
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue until its waits are met
/// or that queue presents.
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    for &list in lists {
        if let Some(mut inputs) = take_pending(&mut pending, list as usize) {
            let mut submitted = held(&SUBMITTED);
            // A dispatch no present took: its reset still counts.
            inputs.reset |= submitted.as_ref().is_some_and(|earlier| earlier.reset);
            *submitted = Some(inputs);
        }
    }
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

#[cfg(test)]
#[test]
fn a_discarded_recording_has_no_inputs_when_its_list_is_reused() {
    let mut pending = vec![(1, "discarded recording"), (2, "another list")];
    assert_eq!(take_pending(&mut pending, 1), Some("discarded recording"));
    assert_eq!(take_pending(&mut pending, 1), None);
    assert_eq!(take_pending(&mut pending, 2), Some("another list"));
}

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy)]
struct View {
    /// Camera space to the world, and back.
    to_world: M4,
    from_world: M4,
    /// Camera space to clip space without jitter, and back.
    to_clip: M4,
    from_clip: M4,
    near: f32,
    far: f32,
    /// Radians.
    fov: f32,
    aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        View::of_dispatch(camera, inputs.planes, inputs.fov, inputs.depth_inverted)
    }

    /// [`View::of`], from what it reads of the dispatch: its two planes, its
    /// field of view in radians and whether its depth is inverted.
    fn of_dispatch(camera: &Camera, planes: [f32; 2], dispatch_fov: f32, depth_inverted: bool) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(dispatch_fov))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// A list of ours and its allocator, our fence's value behind its last
/// run, and that run's marks for the card's time.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
    zones: crate::cardzones::OwnerLanded,
    /// The picture its last run put into the window ([`Presenting::show`]);
    /// none for its other work.
    shown: Option<Shown>,
}

/// What the card's time goes under (`crate::cardzones`) in the list that
/// generates, before the generation; and in a list that shows a picture.
const CARD_KEPT: &str = "layer: frame generation's copies of the title's picture";
const CARD_SHOWN: &str = "layer: frame generation's pictures into the window";

/// Of lists whose last runs our fence was signalled `sent` behind (0: never
/// run), the places of those that have run by the fence's value `finished`,
/// in the order they ran.
fn ran_in_order(sent: impl Iterator<Item = u64>, finished: u64) -> Vec<usize> {
    let mut ran: Vec<(u64, usize)> = sent
        .enumerate()
        .filter(|&(_, sent)| sent != 0 && sent <= finished)
        .map(|(place, sent)| (sent, place))
        .collect();
    ran.sort_unstable();
    ran.into_iter().map(|(_, place)| place).collect()
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

/// What a generator's feature is made for: one is made again when any of
/// it changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    generator: Generator,
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]); 0 for DLSS.
    flags: u32,
}

#[cfg(test)]
#[test]
fn mvfg_context_matches_the_motion_grid_for_both_vector_resolutions() {
    let render = [1280, 720];
    let display = [1920, 1080];
    assert_eq!(Generator::Mvfg.input_size(render, render), render);
    assert_eq!(Generator::Mvfg.input_size(render, display), display);
    for generator in [Generator::Dlss, Generator::Fsr, Generator::Ditto] {
        assert_eq!(generator.input_size(render, display), render);
    }
    let copies = [(1280, 720, 0), (1920, 1080, 0)];
    assert!(input_sizes_fit(render, display, copies));
    assert!(!input_sizes_fit(display, display, copies));
    assert!(!input_sizes_fit(render, [1920, 1081], copies));
    assert!(!input_sizes_fit(render, [0, 1080], copies));
}

/// A generator's feature: NGX's, or AMD's context.
struct Feature {
    of: Of,
    made_for: Made,
}

enum Of {
    Ngx(NgxFeature),
    Fsr(crate::fsrfg::Context),
    Mvfg(crate::mvfg::Context),
}

/// NGX's feature and the map it is evaluated with.
struct NgxFeature {
    handle: usize,
    params: usize,
}

impl Drop for NgxFeature {
    fn drop(&mut self) {
        let Some(ngx) = crate::dlss::ngx() else { return };
        let _held = crate::dlss::lock();
        // SAFETY: a handle and a map from the core; every list of ours that
        // evaluated the feature has run ([`Presenting::retire`], or waited
        // for when frame generation goes off: [`switch`]).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = %result_text(result), "DLSS frame generation: the feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
    }
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

/// A late pacer cannot display pictures at deadlines already passed.
/// Keep the newest one due, but never skip the title's own picture.
fn take_due<T: Copy>(waiting: &mut VecDeque<(Instant, Shown, T)>, now: Instant) -> Option<(Shown, T, u64)> {
    let mut skipped = 0;
    while let Some(&(at, shown, set)) = waiting.front() {
        if at > now { break; }
        waiting.pop_front();
        if shown == Shown::Kept || waiting.front().is_none_or(|&(next, _, _)| next > now) {
            return Some((shown, set, skipped));
        }
        skipped += 1;
    }
    None
}

/// From 4× up (three or more pictures waiting), shifting every pending
/// deadline can consume the entire gap before the next render. Fit them
/// between the first generated frame and the original title-frame deadline
/// instead. The title frame never moves later: when the first generated frame
/// is ready only after its deadline, the generated ones are clamped to it and
/// `take_due` skips them. 2× and 3× keep the uniform shift.
fn anchor_deadlines<T>(waiting: &mut VecDeque<(Instant, Shown, T)>, start: Instant, shift: Duration) {
    let n = waiting.len() as u32;
    if n >= 3 {
        let last = waiting.back().unwrap().0;
        let first = (start + shift).min(last);
        let span = last.saturating_duration_since(first);
        for (i, (at, _, _)) in waiting.iter_mut().enumerate() {
            *at = first + span * (i as u32 + 1) / n;
        }
    } else {
        for (at, _, _) in waiting {
            *at += shift;
        }
    }
}

#[cfg(test)]
#[test]
fn four_x_anchor_preserves_the_title_deadline() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let times = |q: &VecDeque<(Instant, Shown, ())>| q.iter().map(|(at, _, _)| *at).collect::<Vec<_>>();
    let mut pending = VecDeque::from([
        (at(8), Shown::Generated(1), ()),
        (at(16), Shown::Generated(2), ()),
        (at(24), Shown::Kept, ()),
    ]);
    anchor_deadlines(&mut pending, start, Duration::from_millis(6));
    assert_eq!(times(&pending), [at(12), at(18), at(24)]);

    // 5× and 6×: the title's own deadline stays, the generated ones are fitted before it.
    let mut five_x = VecDeque::from([
        (at(10), Shown::Generated(1), ()),
        (at(20), Shown::Generated(2), ()),
        (at(30), Shown::Generated(3), ()),
        (at(40), Shown::Kept, ()),
    ]);
    anchor_deadlines(&mut five_x, start, Duration::from_millis(8));
    assert_eq!(times(&five_x), [at(16), at(24), at(32), at(40)]);
    let mut six_x = VecDeque::from([
        (at(8), Shown::Generated(1), ()),
        (at(16), Shown::Generated(2), ()),
        (at(24), Shown::Generated(3), ()),
        (at(32), Shown::Generated(4), ()),
        (at(40), Shown::Kept, ()),
    ]);
    anchor_deadlines(&mut six_x, start, Duration::from_millis(5));
    assert_eq!(times(&six_x), [at(12), at(19), at(26), at(33), at(40)]);

    // 2× and 3× keep the uniform shift.
    let mut two_x = VecDeque::from([(at(16), Shown::Kept, ())]);
    anchor_deadlines(&mut two_x, start, Duration::from_millis(6));
    assert_eq!(times(&two_x), [at(22)]);
    let mut three_x = VecDeque::from([(at(10), Shown::Generated(1), ()), (at(20), Shown::Kept, ())]);
    anchor_deadlines(&mut three_x, start, Duration::from_millis(6));
    assert_eq!(times(&three_x), [at(16), at(26)]);

    // A first frame made after the title's deadline keeps the title at 24 ms;
    // the late generated frames are clamped to it and skipped.
    let mut late = VecDeque::from([
        (at(8), Shown::Generated(1), ()),
        (at(16), Shown::Generated(2), ()),
        (at(24), Shown::Kept, ()),
    ]);
    anchor_deadlines(&mut late, start, Duration::from_millis(30));
    assert_eq!(times(&late), [at(24), at(24), at(24)]);
    assert!(take_due(&mut late, at(24)) == Some((Shown::Kept, (), 2)));
    assert!(late.is_empty());
}

#[cfg(test)]
#[test]
fn four_x_wake_past_the_cap_keeps_the_title_deadline() {
    // The pacer's own path at 4x: a 32 ms title interval, a fence wake at
    // 25 ms, the shift capped by `anchor_wait_cap` (7 ms).
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let most = anchor_wait_cap(Duration::from_millis(32), 3);
    assert_eq!(most, Duration::from_millis(7));
    let took = Duration::from_millis(25);
    let mut pending = VecDeque::from([
        (at(8), Shown::Generated(1), ()),
        (at(16), Shown::Generated(2), ()),
        (at(24), Shown::Kept, ()),
    ]);
    anchor_deadlines(&mut pending, start, took.min(most));
    assert_eq!(pending.back().map(|&(at, _, _)| at), Some(at(24)));
    // A uniform shift would leave `Kept` due at 31 ms and show `Generated(2)` at 25.
    assert!(take_due(&mut pending, start + took) == Some((Shown::Kept, (), 2)));
    assert!(pending.is_empty());
}

#[cfg(test)]
#[test]
fn late_pacer_skips_only_superseded_generated_pictures() {
    let t = Instant::now();
    let at = |ms| t + Duration::from_millis(ms);
    let batch = || VecDeque::from([(at(8), Shown::Generated(1), 0), (at(16), Shown::Generated(2), 0), (at(24), Shown::Kept, 0)]);
    let mut q = batch();
    assert!(take_due(&mut q, at(7)).is_none());
    for (ms, want) in [(8, Shown::Generated(1)), (16, Shown::Generated(2)), (24, Shown::Kept)] {
        assert!(take_due(&mut q, at(ms)) == Some((want, 0, 0)));
    }
    let mut q = batch();
    assert!(take_due(&mut q, at(17)) == Some((Shown::Generated(2), 0, 1)));
    assert!(take_due(&mut q, at(24)) == Some((Shown::Kept, 0, 0)));
    let mut q = batch();
    assert!(take_due(&mut q, at(40)) == Some((Shown::Kept, 0, 2)));
    assert!(q.is_empty());
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    /// Auto-reset Win32 event signalled when `fence` reaches `sent`.
    event: HANDLE,
    lists: Vec<OwnList>,
    /// Our pictures: one set, or two in turn when a frame's pictures may still be shown after the
    /// title's next present ([`trail_pace`]); `set` is the one the title's last frame wrote, and
    /// `made` our fence's value behind the list that wrote each.
    pictures: [Option<Arc<Pictures>>; 2],
    set: usize,
    made: [u64; 2],
    /// The title's last frame was queued to trail ([`trail_pace`]).
    trail: bool,
    /// When a picture of ours was last shown.
    last_show_at: Option<Instant>,
    /// Local, `LARP_FG_HOLD` ([`hold_setting`]): the last picture shown (what, from which set, that
    /// set's `made` and its pictures then, and when), which [`Self::show_again`] presents again;
    /// and when a present of ours was last made, of a picture or a repeat of it.
    last_picture: Option<(Shown, usize, u64, usize, Instant)>,
    last_present_at: Option<Instant>,
    /// Local: `LARP_FG_GRID` ([`grid_mode`]), the steady times of trailing frames.
    grid: Grid,
    /// Local: `LARP_FG_GRID=true` ([`Playout`]), the times of trailing frames by their content.
    playout: Playout,
    /// Local ([`pace_line`]): of the frame each set of pictures holds, the title's present, the
    /// time since the one before and the number of pictures; and the last picture shown, when
    /// and its content's time.
    content: [Option<(Instant, Duration, u32)>; 2],
    shown_content: Option<(Instant, Instant)>,
    /// Window-sized premultiplied-alpha UI target registered with AMD's proxy
    /// swap chain (`PROXY_UI_REST` between uses) when separate UI planes are present.
    proxy_ui: Option<(ID3D12Resource, [u32; 2], i32)>,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The pictures still to show of the title's last frame (and, trailing, of the one before),
    /// with their times and the set of pictures each is shown from.
    waiting: VecDeque<(Instant, Shown, usize)>,
    /// The title's last present, and the time between its presents.
    last: Option<Instant>,
    /// When a generated picture was last successfully shown.
    #[cfg(feature = "diagnostics")]
    last_generated_shown: Option<Instant>,
    /// Whether the current gap in shown generated pictures has been logged.
    #[cfg(feature = "diagnostics")]
    generated_gap_reported: bool,
    /// Whether the current long-present interval has been logged.
    #[cfg(feature = "diagnostics")]
    long_interval_reported: bool,
    interval: Duration,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
    /// The first generated picture of the title's last frame, until the card
    /// has made it: our fence's value behind it, and the title's present.
    /// The pictures that wait are shown at their steps from when it is made
    /// ([`pacer`]), not from the present: it is shown the moment it is made,
    /// a generation's time after the present, and the title's own picture,
    /// ready long before its time, would otherwise follow it by that much
    /// less than a step (short and long steps in turn). The flag: the value
    /// is of the present queue's fence (`crate::presentqueue`), not ours.
    anchor: Option<(u64, Instant, bool)>,
    /// With the swap chain on its own queue (`crate::presentqueue`): the lists
    /// that show a picture, which run there, and what they name, each until
    /// that queue's fence passes its value.
    show_lists: Vec<OwnList>,
    show_retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The fence value behind the last picture shown, and whether it is the
    /// present queue's.
    last_shown: (u64, bool),
    /// Closed-loop GPU-work-midpoint pacer for single-queue 2x FG (`LARP_FG_MIDFRAME`).
    mid: Midframe,
    /// Every picture [`Self::show`] presents, from the title's present (the first generated
    /// one, and the title's own when generation fails) and from [`pacer`] (the rest).
    meter: ShownMeter,
    /// Local (`LARP_NR_QUEUE`, [`queue`]): the frame generation feature made on a list of our compute
    /// queue, and what one could not be made for.
    queue_feature: Option<Arc<Feature>>,
    queue_refused: Option<Made>,
    /// Local ([`queue`]): `fence`'s last value was signalled by our compute queue: the next list of ours on
    /// the graphics queue waits for it first (it writes what that queue's list reads and writes).
    chained: bool,
    /// Local ([`queue`]): for each set of pictures our compute queue wrote, until something of ours puts
    /// them back in `PICTURE_REST`: the state its generated pictures are in (the kept one is in
    /// `NON_PIXEL_SHADER_RESOURCE`).
    unsettled: [Option<D3D12_RESOURCE_STATES>; 2],
    /// The picture the next [`Self::run`] puts into the window, set by [`Self::show`].
    showing: Option<Shown>,
}

static MIDFRAME_LISTS: AtomicUsize = AtomicUsize::new(0);
static MIDFRAME_TARGET: AtomicUsize = AtomicUsize::new(0);

/// Whether single-queue GPU-work-midpoint pacing is enabled for 2x FG
/// ([`midframe_decide`] of `LARP_FG_MIDFRAME` and the driver's graphics
/// queue count, [`Host::graphics_queues`]). Decided once, and said once.
fn midframe_on(host: &Host) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let queues = host.graphics_queues();
        let asked = larp_core::switch::asked("LARP_FG_MIDFRAME");
        let on = midframe_decide(asked, queues.ok().map(|q| q.count));
        let state = if on { "on" } else { "off" };
        let why = if asked.is_some() { "set by LARP_FG_MIDFRAME" } else { "the default" };
        match queues {
            Ok(q) => tracing::info!(
                graphics_queues = q.count,
                source = q.from.name(),
                "frame generation: midframe pacing {state} ({why}; Vulkan graphics queues: {}, from {})",
                q.count,
                q.from.name()
            ),
            // Under Wine the device is vkd3d-proton's, so the count is expected.
            Err(e) if crate::host::on_wine() => tracing::warn!(
                error = e,
                "frame generation: midframe pacing {state} ({why}; Vulkan graphics queues not known)"
            ),
            Err(e) => tracing::info!(
                error = e,
                "frame generation: midframe pacing {state} ({why}; graphics queues not known)"
            ),
        }
        on
    })
}

/// Midframe pacing from `LARP_FG_MIDFRAME` (`asked`: on or off wins) and,
/// when it is unset, [`midframe_default`] of the graphics queue count.
fn midframe_decide(asked: Option<bool>, queue_count: Option<u32>) -> bool {
    asked.unwrap_or_else(|| midframe_default(queue_count))
}

/// Midframe pacing's default: on wherever the driver's graphics queue count
/// (its queue family's `queueCount`) is known, which is under vkd3d-proton
/// ([`Host::graphics_queues`]), whatever the count; off where it is not (a
/// native D3D12 driver, not measured).
///
/// The count does not decide whether the pictures need it: the title's
/// graphics work and the lists that put our pictures into the window both
/// run on host queue [`crate::queues::GRAPHICS`], one D3D12 queue and so
/// one Vulkan queue, with 1 graphics queue in the family or 16. A picture
/// timed from the CPU lands on the card behind whatever of the title's
/// next frame was sent before it. On an RTX 4090 under Proton with 16
/// queues (`LARP_CARD_TIMES` steps on the card's clock, `ShownMeter`),
/// without it the title's picture reached the window a median 7-10 ms
/// before the next generated one and 21-23 ms after the one before it,
/// with a quarter of the steps under a quarter of the average; with it,
/// 15-16 ms each way and none.
fn midframe_default(queue_count: Option<u32>) -> bool {
    queue_count.is_some()
}

struct Midframe {
    prev_lists: f64,
    split_frac: f64,
    /// Pending GPU fence observations: `(fence_value, is_generated, was_injected)`.
    observe: VecDeque<(u64, bool, bool)>,
    last_gpu_gen: Option<Instant>,
    last_gpu_kept: Option<Instant>,
    last_dt_gen_to_kept: Option<(f64, bool)>,
}

impl Midframe {
    fn new() -> Self {
        Self {
            prev_lists: 0.0,
            split_frac: 0.50,
            observe: VecDeque::new(),
            last_gpu_gen: None,
            last_gpu_kept: None,
            last_dt_gen_to_kept: None,
        }
    }

    /// Updates smoothed command-list count from the completed frame and returns
    /// the next frame's injection threshold (0 when midframe pacing should not arm).
    fn arm_for_next_frame(&mut self, prev: usize, each: u32) -> usize {
        if prev > 0 {
            self.prev_lists = if self.prev_lists == 0.0 {
                prev as f64
            } else {
                self.prev_lists * 0.85 + prev as f64 * 0.15
            };
        }
        if each == 1 && self.prev_lists >= 4.0 {
            (self.prev_lists * self.split_frac).round().clamp(1.0, self.prev_lists) as usize
        } else {
            0
        }
    }

    fn push_observe(&mut self, fence: u64, is_gen: bool, injected: bool) {
        if self.observe.len() >= 12 {
            self.observe.pop_front();
        }
        self.observe.push_back((fence, is_gen, injected));
    }

    /// Records one completed GPU present timestamp and nudges `split_frac` so
    /// `Gen -> Kept` and `Kept -> Gen` converge to an equal 50/50 split.
    fn record_gpu_completion(&mut self, now: Instant, is_gen: bool, injected: bool) {
        if is_gen {
            if let Some(t_kept) = self.last_gpu_kept {
                let dt2 = now.saturating_duration_since(t_kept).as_secs_f64() * 1e3;
                if (0.1..=150.0).contains(&dt2)
                    && let Some((dt1, was_injected)) = self.last_dt_gen_to_kept.take()
                    && was_injected
                {
                    let total = dt1 + dt2;
                    if (4.0..=150.0).contains(&total) {
                        let ratio = dt1 / total;
                        let err = (ratio - 0.50).clamp(-0.20, 0.20);
                        self.split_frac = (self.split_frac - 0.10 * err).clamp(0.10, 0.90);
                    }
                }
            }
            self.last_gpu_gen = Some(now);
        } else {
            if let Some(t_gen) = self.last_gpu_gen {
                let dt1 = now.saturating_duration_since(t_gen).as_secs_f64() * 1e3;
                if (0.1..=150.0).contains(&dt1) {
                    self.last_dt_gen_to_kept = Some((dt1, injected));
                }
            }
            self.last_gpu_kept = Some(now);
        }
    }

    fn drain_completed(&mut self, fence: &ID3D12Fence) {
        // SAFETY: our fence.
        let done = unsafe { fence.GetCompletedValue() };
        let now = Instant::now();
        while let Some(&(val, is_gen, injected)) = self.observe.front() {
            if done < val {
                break;
            }
            self.observe.pop_front();
            self.record_gpu_completion(now, is_gen, injected);
        }
    }
}

/// Called on the graphics submission thread right after a batch of `n_lists`
/// command lists has been sent to `GRAPHICS` (with no `Host` lock held).
/// When `LARP_FG_MIDFRAME` is active and `Kept(N)` is still waiting while Frame N+1
/// crosses the self-calibrated GPU-work midpoint, injects `Kept(N)` directly
/// onto `GRAPHICS` so `Gen(N) -> Kept(N)` and `Kept(N) -> Gen(N+1)` split the
/// GPU frame evenly on a single graphics queue.
pub(crate) fn graphics_submitted(host: &Host, n_lists: usize) {
    if !midframe_on(host) || n_lists == 0 {
        return;
    }
    let total = MIDFRAME_LISTS.fetch_add(n_lists, Relaxed) + n_lists;
    let target = MIDFRAME_TARGET.load(Acquire);
    if target == 0 || total < target {
        return;
    }
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else {
        MIDFRAME_TARGET.store(0, Release);
        return;
    };
    let target = MIDFRAME_TARGET.load(Acquire);
    if target == 0 || total < target {
        return;
    }
    MIDFRAME_TARGET.store(0, Release);
    if let Some((_, shown, set)) = p.waiting.pop_front() {
        p.let_go_of_anchor();
        let before = p.sent;
        p.show(host, shown, set, None);
        if p.sent > before {
            p.mid.push_observe(p.sent, false, true);
        }
        drop(presenting);
        wake_pacer();
    }
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock), an event handle (usable from any thread),
// and plain values.
unsafe impl Send for Presenting {}
// SAFETY: two integers that name NGX objects, used under `crate::dlss::lock`.
unsafe impl Send for NgxFeature {}
// SAFETY: as above.
unsafe impl Sync for NgxFeature {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();

/// Auto-reset Win32 event handle stored as `usize`, signalled when a new present arrives
/// so [`pacer`] wakes immediately from fence-event waits too.
fn pacer_wake_event() -> Option<HANDLE> {
    static WAKE: OnceLock<Option<usize>> = OnceLock::new();
    (*WAKE.get_or_init(|| {
        // SAFETY: plain auto-reset event creation.
        unsafe { CreateEventW(None, false, false, None) }
            .ok()
            .map(|h| h.0 as usize)
    }))
    .map(|raw| HANDLE(raw as *mut c_void))
}

/// The event the title's presenting thread waits on for the last frame's pictures
/// ([`follow_pace`]): auto-reset, made once, kept as `usize` as [`pacer_wake_event`]'s is.
fn follow_event() -> Option<HANDLE> {
    static EVENT: OnceLock<Option<usize>> = OnceLock::new();
    (*EVENT.get_or_init(|| {
        // SAFETY: plain auto-reset event creation.
        unsafe { CreateEventW(None, false, false, None) }
            .ok()
            .map(|h| h.0 as usize)
    }))
    .map(|raw| HANDLE(raw as *mut c_void))
}

fn wake_pacer() {
    if let Some(wake) = pacer_wake_event() {
        // SAFETY: live Win32 event handle created by `pacer_wake_event`.
        unsafe {
            let _ = SetEvent(wake);
        }
    }
    WAITING.notify_one();
}

impl Drop for Presenting {
    fn drop(&mut self) {
        MIDFRAME_TARGET.store(0, Release);
        // A wait that gave up may have left the fence to signal the event
        // later: then the handle is left open, so the fence never signals a
        // closed (or reused) handle value. That happens only after a 2 s
        // timeout (`switch` waits before it drops one).
        // SAFETY: our fence.
        if !self.event.is_invalid() && unsafe { self.fence.GetCompletedValue() } >= self.sent {
            // SAFETY: `self.event` is owned by `Presenting` and unused after drop.
            unsafe {
                let _ = CloseHandle(self.event);
            }
        }
    }
}

/// What frame generation's presenting side could not be made without, and
/// the error that said so.
#[derive(Debug, PartialEq)]
enum NotMade<E> {
    /// The fence its pictures signal.
    Fence(E),
    /// The event a wait for its pictures sleeps on.
    Event(E),
}

impl<E: std::fmt::Display> std::fmt::Display for NotMade<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotMade::Fence(e) => write!(f, "no fence for its pictures: {e}"),
            NotMade::Event(e) => write!(f, "no event to wait for its pictures on: {e}"),
        }
    }
}

/// The fence, then the event (made only once there is a fence), or the
/// first of them that could not be made.
fn fence_and_event<F, V, E>(
    fence: Result<F, E>,
    event: impl FnOnce() -> Result<V, E>,
) -> Result<(F, V), NotMade<E>> {
    let fence = fence.map_err(NotMade::Fence)?;
    let event = event().map_err(NotMade::Event)?;
    Ok((fence, event))
}

/// A give-up names the object that could not be made, and the event is not
/// made without a fence.
#[cfg(test)]
#[test]
fn the_presenting_side_names_what_it_could_not_make() {
    let not_asked = || -> Result<(), u32> { panic!("the event is made without a fence") };
    assert_eq!(
        fence_and_event(Err::<(), u32>(1), not_asked),
        Err(NotMade::Fence(1))
    );
    assert_eq!(
        fence_and_event(Ok::<_, u32>('f'), || Err::<(), _>(2)),
        Err(NotMade::Event(2))
    );
    assert_eq!(
        fence_and_event(Ok::<_, u32>('f'), || Ok::<_, u32>('e')),
        Ok(('f', 'e'))
    );
}

impl Presenting {
    /// The presenting side, or what it could not be made without.
    fn new(
        host: &Host,
        swap_chain: &IDXGISwapChain3,
        window: ([u32; 2], DXGI_FORMAT),
    ) -> Result<Presenting, NotMade<windows::core::Error>> {
        let (fence, event) = fence_and_event(
            // SAFETY: plain object creation.
            unsafe {
                host.device
                    .CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE)
            },
            // SAFETY: plain auto-reset event creation.
            || unsafe { CreateEventW(None, false, false, None) },
        )?;
        Ok(Presenting {
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            event,
            lists: Vec::new(),
            pictures: [None, None],
            set: 0,
            made: [0, 0],
            queue_feature: None,
            queue_refused: None,
            chained: false,
            unsettled: [None, None],
            trail: false,
            last_show_at: None,
            last_picture: None,
            last_present_at: None,
            grid: Grid::default(),
            playout: Playout::default(),
            content: [None, None],
            shown_content: None,
            proxy_ui: None,
            feature: None,
            refused: None,
            retiring: Vec::new(),
            waiting: VecDeque::new(),
            last: None,
            #[cfg(feature = "diagnostics")]
            last_generated_shown: None,
            #[cfg(feature = "diagnostics")]
            generated_gap_reported: false,
            #[cfg(feature = "diagnostics")]
            long_interval_reported: false,
            interval: Duration::from_micros(33_333),
            earlier: None,
            anew: true,
            step: Duration::from_micros(33_333),
            failures: 0,
            anchor: None,
            show_lists: Vec::new(),
            show_retiring: Vec::new(),
            last_shown: (0, false),
            mid: Midframe::new(),
            meter: ShownMeter::new(),
            showing: None,
        })
    }

    /// With the card's time summed (`crate::cardzones::times`): every list
    /// of ours that has run lands its marks, in the order the lists ran.
    /// (A list landed already lands nothing.)
    fn land(&mut self) {
        if !crate::cardzones::times() {
            return;
        }
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        for place in ran_in_order(self.lists.iter().map(|l| l.sent), finished) {
            let own = &mut self.lists[place];
            let end = own.zones.landed();
            if let (Some(end), Some(shown)) = (end, own.shown.take()) {
                self.meter.on_card(shown, end);
            }
        }
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run. The card's time in the list goes under `name` up to where
    /// `record` marks another (`crate::cardzones::OwnerLanded::mark`).
    /// Only a complete display list returns the current frame from `record`.
    fn run<'a, 'frame: 'a>(
        &mut self,
        host: &Host,
        name: &'static str,
        record: impl FnOnce(&ID3D12GraphicsCommandList, &crate::cardzones::OwnerLanded) -> Option<&'a mut Presentation<'frame>>,
    ) -> bool {
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        self.retiring.retain(|(value, _)| *value > finished);
        // (Behind the fence's reading: the list taken below has landed.)
        self.land();
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        crate::host::name(&list, || "larp frame generation list".into());
                        list.Close()?;
                        Ok(OwnList {
                            allocator,
                            list,
                            sent: 0,
                            zones: Default::default(),
                            shown: None,
                        })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        own.shown = self.showing.take();
        // SAFETY: the list's last run has finished; `record` records into
        // an open list; the list is closed before it runs.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                own.zones.begin(&own.list, name);
                let reflex = record(&own.list, &own.zones);
                own.zones.close(host, &own.list);
                own.list.Close()?;
                // Local ([`queue`]): behind our compute queue's last list, where it signalled last.
                let after = if self.chained { self.sent } else { 0 };
                host.run_own_after(&own.list, &self.fence, self.sent + 1, (&self.fence, after), reflex)
            })()
        };
        match ran {
            Ok(()) => {
                self.sent += 1;
                own.sent = self.sent;
                self.chained = false;
                true
            }
            Err(e) => {
                own.zones.not_sent();
                tracing::warn!(error = %e, "frame generation: a list of ours did not run");
                false
            }
        }
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Shows one of our pictures: put into the swap chain's buffer on a
    /// list of ours, with the planes over it, then presented. Returns `true`
    /// when `Present()` ran.
    /// Upstream #6864: `reflex`, the title frame's Reflex presentation, for the picture that ends the frame's
    /// submission (the first of a frame's pictures, or its own picture); none for the pacer's later ones.
    fn show(&mut self, host: &Host, shown: Shown, set: usize, reflex: Option<&mut Presentation<'_>>) -> bool {
        self.show_as(host, shown, set, false, reflex)
    }

    /// Local, `LARP_FG_HOLD` ([`hold_setting`]): presents the last picture shown again, if its set
    /// of pictures still holds it (no frame of the title's has been written into that set since).
    /// Not a picture: not counted as one shown, nor its time taken as a picture's.
    fn show_again(&mut self, host: &Host) -> bool {
        let Some((shown, set, made, pictures, _)) = self.last_picture else { return false };
        let holds = self.made[set] == made
            && self.pictures[set].as_ref().is_some_and(|p| Arc::as_ptr(p) as usize == pictures);
        let ran = holds && self.show_as(host, shown, set, true, None);
        if !ran {
            self.last_picture = None;
        }
        ran
    }

    /// Shows picture `shown` of set `set` (`again`: the picture already on screen, [`Self::show_again`]).
    fn show_as(
        &mut self,
        host: &Host,
        shown: Shown,
        set: usize,
        again: bool,
        mut reflex: Option<&mut Presentation<'_>>,
    ) -> bool {
        // Upstream #3103 (diagnostics builds only): whether the picture is a generated one.
        let generated = matches!(&shown, Shown::Generated(_));
        let Some(pictures) = self.pictures[set].clone() else { return false };
        let pictures_at = Arc::as_ptr(&pictures) as usize;
        // Behind the list that wrote those pictures; trailing, a later frame's list may have been
        // sent since, into the other set, and is not waited for.
        let after = if self.trail { self.made[set] } else { self.sent };
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        // SAFETY: our swap chain.
        let back = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return false };
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let whole = [pictures.made_for.0, pictures.made_for.1] == size
            && !crate::planes::exposure_active()
            && crate::planes::aspect_viewport(size).is_none();
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        // Local ([`queue`]): pictures our compute queue wrote, put back in their state of rest first.
        let settle = self.unsettled[set].take();
        // Upstream #6864: the list that puts the picture into the window ends the frame's submission.
        let display = reflex.as_deref_mut();
        let record = |list: &ID3D12GraphicsCommandList, _: &crate::cardzones::OwnerLanded| {
            if let Some(from) = settle {
                let mut back = vec![transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)];
                back.extend(pictures.generated.iter().map(|g| transition(g, from, PICTURE_REST)));
                // SAFETY: an open list of ours; the pictures in the states our compute queue's list left them in,
                // which this list runs behind (its wait for `after`).
                unsafe { list.ResourceBarrier(&back) };
            }
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                if whole {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, source);
                }
                if !whole || !pictures.over.is_empty() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole {
                        crate::planes::record(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false);
                    }
                    for (plane, viewed) in &pictures.over {
                        crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                    }
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
            display
        };
        let kind = match shown {
            Shown::Generated(0) => crate::screenpace::FIRST,
            Shown::Generated(_) => crate::screenpace::GENERATED,
            Shown::Kept => crate::screenpace::KEPT,
        };
        if let Some(own) = crate::presentqueue::active() {
            // On the swap chain's own queue, behind what it shows (`crate::presentqueue`).
            let value = self.run_show(host, own, after, record);
            if value.is_none() {
                self.unsettled[set] = settle;
            }
            if let Some(value) = value {
                // The pictures and the panel until that list has run.
                self.show_retiring.push((value, Box::new((pictures, panel))));
                self.last_shown = (value, true);
                if !again {
                    self.last_show_at = Some(Instant::now());
                    crate::screenpace::shown(kind, &own.fence, value);
                }
                self.present_as(host, again, generated, reflex);
                self.presented_now(shown, set, pictures_at, again);
                if !again && self.trail {
                    self.note_content(shown, set);
                }
                if !again && (!(shown == Shown::Generated(0) && pace_from_made()) || self.trail) {
                    self.meter.shown(shown, 0, Instant::now());
                }
            } else if let Some(panel) = panel {
                self.retire(Box::new(panel));
            }
            // (Upstream #3624: whether `Present()` ran.)
            return value.is_some();
        }
        // (Upstream #6554: the picture this list puts into the window, for the card-clock steps.)
        self.showing = Some(shown);
        let ran = self.run(host, CARD_SHOWN, record);
        if !ran {
            self.unsettled[set] = settle;
        }
        if let Some(panel) = panel {
            // Until that list has run (or at once, if it did not).
            self.retire(Box::new(panel));
        }
        if ran {
            self.last_shown = (self.sent, false);
            if !again {
                self.last_show_at = Some(Instant::now());
                crate::screenpace::shown(kind, &self.fence, self.sent);
            }
            self.present_as(host, again, generated, reflex);
            self.presented_now(shown, set, pictures_at, again);
            // The first generated picture is counted when the card has made it
            // (`ShownMeter::anchored`), where the pacer waits for that.
            if !again && (!(shown == Shown::Generated(0) && pace_from_made()) || self.trail) {
                self.meter.shown(shown, 0, Instant::now());
            }
        }
        ran
    }

    /// Local ([`pace_line`]): picture `shown` of set `set` was just presented; the time since the
    /// last picture's present against the time between their content.
    fn note_content(&mut self, shown: Shown, set: usize) {
        let Some((present, frame, n)) = self.content[set] else {
            self.shown_content = None;
            return;
        };
        let k = match shown {
            Shown::Generated(i) => (i as u32 + 1).min(n),
            Shown::Kept => n,
        };
        let Some(content) = present.checked_sub(frame * (n - k) / n.max(1)) else { return };
        let now = Instant::now();
        if let Some((last_at, last_content)) = self.shown_content.replace((now, content)) {
            let content_gap = micros_between(last_content, content);
            // (Not across a pause, a hitch or frames presented as they are.)
            if (1..200_000).contains(&content_gap) {
                let error = micros_between(last_at, now) - content_gap;
                let mut errors = held(&PACE_ERRORS);
                if errors.len() < 4096 {
                    errors.push(error.clamp(-1_000_000, 1_000_000) as i32);
                }
            }
        }
    }

    /// Local, `LARP_FG_HOLD`: a present of ours was just made, of picture `shown` of set `set`
    /// (whose pictures are at `pictures_at`), or of it again.
    fn presented_now(&mut self, shown: Shown, set: usize, pictures_at: usize, again: bool) {
        let now = Instant::now();
        hold_note(self.last_present_at.replace(now), now, again);
        if !again {
            self.last_picture = Some((shown, set, self.made[set], pictures_at, now));
        }
    }

    /// Local, `LARP_FG_HOLD` ([`hold_setting`]): when the picture on screen is next presented
    /// again ([`hold_at`]), if it is.
    fn hold_due(&self, now: Instant) -> Option<Instant> {
        let most = hold_most()?;
        let each = generated_each();
        if each == 0 {
            return None;
        }
        let (_, _, _, _, real) = self.last_picture?;
        let last = self.last_present_at.unwrap_or(real);
        let unset = now + UNSET / 2;
        let next = self.waiting.front().map(|w| w.0).filter(|&at| at < unset);
        hold_at(now, real, last, next, self.interval / (each + 1), most)
    }

    fn proxy_ui_for(&mut self, size: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
        if let Some((tex, s, f)) = self.proxy_ui.as_ref() && *s == size && *f == format.0 {
            return Some(tex.clone());
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: u64::from(size[0]), Height: size[1],
            DepthOrArraySize: 1, MipLevels: 1, Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default()
        };
        let tex = texture(&desc, PROXY_UI_REST)?;
        if let Some((old, _, _)) = self.proxy_ui.replace((tex.clone(), size, format.0)) {
            self.retire(Box::new(old));
        }
        Some(tex)
    }

    /// Presents `Shown::Kept` through AMD's proxy swap chain, compositing separate
    /// overlay planes (+ F9/F10 overlay) via `RegisterUiResource` when enabled.
    ///
    /// Returns [`ProxyShow::Failed`] without calling `Present()` whenever no
    /// presentation ran (`pictures` missing, `GetBuffer` failure, command-list
    /// `run` failure, blended `show()` failure) or when recording an overlay
    /// plane into `ui_tex` fails, so the caller disables the proxy and lets the
    /// host's manual composition path present the complete frame.
    fn show_proxy(&mut self, host: &Host, proxy: &mut crate::fsrfg::Proxy, reflex: &mut Presentation<'_>) -> ProxyShow {
        let Some(pictures) = self.pictures[self.set].clone() else { return ProxyShow::Failed };
        let (size, format) = self.window;
        let whole = [pictures.made_for.0, pictures.made_for.1] == size
            && !crate::planes::exposure_active()
            && crate::planes::aspect_viewport(size).is_none();
        struct LiveProxyShow<'a, 'frame> {
            presenting: &'a mut Presenting,
            reflex: &'a mut Presentation<'frame>,
            host: &'a Host,
            proxy: &'a mut crate::fsrfg::Proxy,
            pictures: Arc<Pictures>,
            size: [u32; 2],
            format: DXGI_FORMAT,
            whole: bool,
            ui_tex: Option<ID3D12Resource>,
        }
        impl ProxyShowOps for LiveProxyShow<'_, '_> {
            type BackBuffer = ID3D12Resource;

            fn has_pictures(&self) -> bool {
                true
            }

            fn register_separate_ui(&mut self) -> bool {
                let ui_tex = (!self.pictures.over.is_empty() && crate::fsrfg::proxy_ui_enabled() && self.whole)
                    .then(|| self.presenting.proxy_ui_for(self.size, self.format))
                    .flatten()
                    .filter(|t| self.proxy.register_ui(Some(t)));
                self.ui_tex = ui_tex;
                self.ui_tex.is_some()
            }

            fn clear_ui(&mut self) {
                self.proxy.register_ui(None);
            }

            fn show_blended(&mut self) -> bool {
                let set = self.presenting.set;
                self.presenting.show(self.host, Shown::Kept, set, Some(self.reflex))
            }

            fn get_buffer(&mut self) -> Option<ID3D12Resource> {
                // SAFETY: our proxy swap chain (`GetBuffer` initializes replacement back buffers).
                unsafe {
                    let idx = self.presenting.swap_chain.GetCurrentBackBufferIndex();
                    self.presenting.swap_chain.GetBuffer::<ID3D12Resource>(idx).ok()
                }
            }

            fn run_separate(&mut self, back: ID3D12Resource) -> Option<bool> {
                let ui_tex = self.ui_tex.as_ref()?.clone();
                let (size, format) = (self.size, self.format);
                let mut panel = None;
                let mut drew_ui = false;
                let reflex = &mut *self.reflex;
                let host = self.host;
                let pictures = &self.pictures;
                let ran = self.presenting.run(host, CARD_SHOWN, |list, _| unsafe {
                    // SAFETY: open host list, live textures in their documented resting states.
                    list.ResourceBarrier(&[
                        transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
                        transition(&ui_tex, PROXY_UI_REST, D3D12_RESOURCE_STATE_RENDER_TARGET),
                    ]);
                    list.CopyResource(&back, &pictures.kept);
                    list.ResourceBarrier(&[transition(
                        &back,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_PRESENT,
                    )]);
                    let display = record_proxy_planes(reflex, &pictures.over, |i, (plane, viewed)| {
                        crate::planes::record(host, list, &ui_tex, size, format, plane, *viewed, i > 0)
                    });
                    drew_ui = display.is_some();
                    let mut ui_state = D3D12_RESOURCE_STATE_RENDER_TARGET;
                    if drew_ui && crate::overlay::shown() {
                        list.ResourceBarrier(&[transition(&ui_tex, ui_state, D3D12_RESOURCE_STATE_COPY_DEST)]);
                        ui_state = D3D12_RESOURCE_STATE_COPY_DEST;
                        panel = crate::overlay::record(host, list, &ui_tex, format, size[0], size[1]);
                    }
                    list.ResourceBarrier(&[transition(&ui_tex, ui_state, PROXY_UI_REST)]);
                    display
                });
                if let Some(panel) = panel {
                    self.presenting.retire(Box::new(panel));
                }
                ran.then_some(drew_ui)
            }

            fn present(&mut self) {
                self.presenting.present_as(self.host, false, false, Some(self.reflex));
            }
        }
        drive_proxy_show(&mut LiveProxyShow {
            presenting: self,
            reflex,
            host,
            proxy,
            pictures,
            size,
            format,
            whole,
            ui_tex: None,
        })
    }

    /// Records with `record` into a list of the present queue's whose last run
    /// has finished (a new one if none has) and runs it there behind a wait for
    /// the list of ours whose value on our fence is `after` (`crate::presentqueue`).
    /// The present queue's fence value behind it; none if it did not run.
    fn run_show<'a, 'frame: 'a>(
        &mut self,
        host: &Host,
        own: &crate::presentqueue::Own,
        after: u64,
        record: impl FnOnce(&ID3D12GraphicsCommandList, &crate::cardzones::OwnerLanded) -> Option<&'a mut Presentation<'frame>>,
    ) -> Option<u64> {
        let finished = own.completed();
        self.show_retiring.retain(|(value, _)| *value > finished);
        let index = match self.show_lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        crate::host::name(&list, || "larp show list (present queue)".into());
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0, zones: Default::default(), shown: None })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.show_lists.push(list);
                        self.show_lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list for the present queue");
                        return None;
                    }
                }
            }
        };
        let after = (&self.fence, after);
        let own_list = &mut self.show_lists[index];
        // SAFETY: the list's last run has finished; `record` records into an
        // open list; the list is closed before it runs. (No card times here:
        // they are summed for the graphics queue's lists.)
        let mut display = None;
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                own_list.allocator.Reset()?;
                own_list.list.Reset(&own_list.allocator, None)?;
                display = record(&own_list.list, &own_list.zones);
                own_list.list.Close()?;
                own.run(&own_list.list, after)
            })()
        };
        match ran {
            Ok(value) => {
                own_list.sent = value;
                // Upstream #6864: the list bound for display ran (its signal is in): the frame's submission ends.
                if let Some(frame) = display {
                    frame.submitted();
                }
                Some(value)
            }
            Err(e) => {
                tracing::warn!(error = %e, "frame generation: a list of ours did not run on the present queue");
                None
            }
        }
    }

    /// Presents the swap chain's current buffer (`again`: a repeat of the picture on screen,
    /// [`Self::show_again`], not counted as presented by frame generation).
    fn present_as(
        &mut self,
        host: &Host,
        again: bool,
        #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))] generated: bool,
        reflex: Option<&mut Presentation<'_>>,
    ) {
        let _zone = larp_tracy::zone!("frame generation: swap chain Present");
        let called = Instant::now();
        // Serialize Present against concurrent GRAPHICS queue submissions
        // (`Host::graphics_turn`, upstream #6189) to avoid driver-internal queue races
        // (`nvwgf2umx.dll` crash #4785 / #2568). (Upstream #5673; our present time is taken around it.)
        let inside = crate::stall::doing(crate::stall::Doing::ScreenPresent, 0);
        let result = host.present_swap_chain(&self.swap_chain, reflex);
        drop(inside);
        crate::screenpace::present_took(called.elapsed());
        if crate::host::presented(result) && !again {
            PRESENTED.fetch_add(1, Relaxed);
            #[cfg(feature = "diagnostics")]
            if generated {
                self.last_generated_shown = Some(Instant::now());
                self.generated_gap_reported = false;
            }
        }
    }

    /// Stops waiting for the first generated picture to be made, if the pacer
    /// still does ([`Self::anchor`]): that picture was presented with the
    /// title's and is counted as shown now ([`ShownMeter`]; [`Self::show`]
    /// leaves it to the anchor). The anchor is `Some` exactly while that
    /// picture is not counted yet; the pacer, which saw the wait end, counts
    /// it itself ([`ShownMeter::anchored`]).
    fn let_go_of_anchor(&mut self) {
        if self.trail {
            self.anchor = None;
            return;
        }
        let_go_of(&mut self.anchor, &mut self.meter, Instant::now());
    }

    /// The title's next frame is here: of what still waits, the generated
    /// pictures are let go and the title's own picture is shown now.
    fn catch_up(&mut self, host: &Host) {
        MIDFRAME_TARGET.store(0, Release);
        self.let_go_of_anchor();
        let waiting = std::mem::take(&mut self.waiting);
        for (_, shown, set) in waiting {
            match shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    self.show(host, Shown::Kept, set, None);
                }
            }
        }
    }

    /// As [`Self::catch_up`], for what is shown from the set of pictures `set` only (which the
    /// title's next frame is about to write); the rest keeps waiting.
    fn catch_up_set(&mut self, host: &Host, set: usize) {
        let waiting = std::mem::take(&mut self.waiting);
        for (at, shown, from) in waiting {
            if from != set {
                self.waiting.push_back((at, shown, from));
                continue;
            }
            match shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    self.show(host, Shown::Kept, from, None);
                }
            }
        }
    }

    /// `LARP_FG_PACE=follow` ([`follow_pace`]), at the title's present: the fence and value of the
    /// last frame's pictures and how long to wait for them at most, if they trail
    /// ([`trail_pace`]), their times are not set yet (the card has not made them, as far as the
    /// pacer has seen) and the card has in fact not made them.
    fn to_follow(&self) -> Option<(ID3D12Fence, u64, Duration)> {
        if !(self.trail && follow_pace()) {
            return None;
        }
        let (value, _, false) = self.anchor? else { return None };
        // SAFETY: our fence.
        if unsafe { self.fence.GetCompletedValue() } >= value {
            return None;
        }
        Some((self.fence.clone(), value, FOLLOW_MOST.min(self.interval / 2)))
    }

    /// The times of all that waits, the title's last frame's first generated picture having been
    /// made at `now` ([`trail_times`]).
    fn retime_trailing(&mut self, now: Instant) {
        let each = generated_each().max(1);
        if true_pace() {
            // Local, `LARP_FG_GRID=true` ([`Playout`]): this frame's pictures, which wait unset,
            // evenly from its first generated one's time to its own picture's; what still waits
            // of the last frame keeps its times. (`last` and `step` are this frame's: the next
            // present sets these times before it takes them, `present`.)
            let unset = now + UNSET / 2;
            let n = self.waiting.iter().filter(|w| w.0 >= unset).count() as u32;
            if n == 0 {
                return;
            }
            let after = self.waiting.iter().map(|w| w.0).filter(|&at| at < unset).max().or(self.last_show_at);
            let not_before = after.map_or(now, |at| at + TRUE_LEAST);
            let present = self.last.unwrap_or(now);
            let (first, kept) = self.playout.times(now, present, self.step, self.interval, n, not_before);
            let step = if n > 1 { kept.saturating_duration_since(first) / (n - 1) } else { Duration::ZERO };
            let mut k = 0;
            for (at, _, _) in self.waiting.iter_mut() {
                if *at >= unset {
                    *at = first + step * k;
                    k += 1;
                }
            }
            return;
        }
        if grid_pace() {
            // Local, `LARP_FG_GRID`: this frame's pictures, which wait unset, a share of the frame
            // time apart from its first generated one's time on the grid ([`Grid::first`]); what
            // still waits of the last frame keeps its times.
            let unset = now + UNSET / 2;
            let after = self.waiting.iter().map(|w| w.0).filter(|&at| at < unset).max().or(self.last_show_at);
            let not_before = after.map_or(now, |at| at + BALANCE_LEAST);
            let first = self.grid.first(now, self.interval, not_before);
            let share = self.interval / (each + 1);
            let mut k = 0;
            for (at, _, _) in self.waiting.iter_mut() {
                if *at >= unset {
                    *at = first + share * k;
                    k += 1;
                }
            }
            return;
        }
        let times = trail_times(self.last_show_at.unwrap_or(now), now, self.interval, each, self.waiting.len());
        for ((at, _, _), time) in self.waiting.iter_mut().zip(times) {
            *at = time;
        }
    }

    /// Waits until every list of ours has run (bounded: a removed device
    /// never signals).
    fn wait(&self) {
        // SAFETY: our fence.
        if unsafe { self.fence.GetCompletedValue() } >= self.sent {
            return;
        }
        let until = Instant::now() + Duration::from_secs(2);
        // The event may still be signalled by a completion an earlier wait
        // gave up on: cleared first, and the fence read again after the wait
        // (the loop below), so a stale signal never ends this wait early.
        // SAFETY: our fence and event; wait at most 2 seconds.
        if !self.event.is_invalid()
            && unsafe {
                let _ = ResetEvent(self.event);
                self.fence.SetEventOnCompletion(self.sent, self.event)
            }
            .is_ok()
        {
            // SAFETY: live event handle with finite timeout.
            unsafe { WaitForSingleObject(self.event, 2000) };
        }
        // SAFETY: our fence.
        while unsafe { self.fence.GetCompletedValue() } < self.sent && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
        // And our lists on the swap chain's own queue (`crate::presentqueue`).
        if !self.show_lists.is_empty() {
            crate::presentqueue::flush();
        }
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    fn pictures_for(&mut self, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(p) =
            self.pictures[self.set].as_ref().filter(|p| p.made_for == key && p.generated.len() == count && p.over_for == over_for)
        {
            return Some(p.clone());
        }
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
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures[self.set].replace(made.clone()) {
            self.retire(Box::new(old));
        }
        // (New pictures are at rest: what the old ones were left in no longer matters.)
        self.unsettled[self.set] = None;
        Some(made)
    }
}

/// Outcome of [`Presenting::show_proxy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProxyShow {
    /// Proxy `Present()` ran; `ui_separate` tells whether separate overlay
    /// planes were composited via `RegisterUiResource` (`true`) or blended
    /// onto the back buffer (`false`).
    Presented { ui_separate: bool },
    /// No `Present()` ran (missing `pictures`, `GetBuffer` failure, command
    /// list `run` failure, blended `show()` failure, or failed overlay plane
    /// recording); caller must disable the proxy and fall back to manual
    /// presentation so the title frame and overlays are not dropped.
    Failed,
}

trait ProxyShowOps {
    type BackBuffer;
    fn has_pictures(&self) -> bool;
    fn register_separate_ui(&mut self) -> bool;
    fn clear_ui(&mut self);
    fn show_blended(&mut self) -> bool;
    fn get_buffer(&mut self) -> Option<Self::BackBuffer>;
    /// Records and submits the copy + separate UI passes. Returns `None` if the
    /// command list did not run, `Some(false)` if an overlay plane failed to
    /// record, or `Some(true)` if all overlay planes recorded cleanly.
    fn run_separate(&mut self, back: Self::BackBuffer) -> Option<bool>;
    fn present(&mut self);
}

// A partial UI list still runs to restore resource states. Only a complete
// one may end submission, since otherwise the host sends its own copy.
fn record_proxy_planes<'a, 'frame, T>(
    frame: &'a mut Presentation<'frame>,
    planes: &[T],
    mut record: impl FnMut(usize, &T) -> bool,
) -> Option<&'a mut Presentation<'frame>> {
    planes.iter().enumerate().all(|(i, plane)| record(i, plane)).then_some(frame)
}

fn drive_proxy_show<O: ProxyShowOps>(ops: &mut O) -> ProxyShow {
    if !ops.has_pictures() {
        return ProxyShow::Failed;
    }
    if !ops.register_separate_ui() {
        ops.clear_ui();
        return if ops.show_blended() {
            ProxyShow::Presented { ui_separate: false }
        } else {
            ProxyShow::Failed
        };
    }
    let Some(back) = ops.get_buffer() else {
        ops.clear_ui();
        return ProxyShow::Failed;
    };
    match ops.run_separate(back) {
        Some(true) => {
            ops.present();
            ProxyShow::Presented { ui_separate: true }
        }
        Some(false) | None => {
            // Pre-present `run` failure or failed overlay plane recording:
            // never call `present()` with a UI-less frame; unregister UI and
            // let the caller disable the proxy and fall back to manual
            // composition.
            ops.clear_ui();
            ProxyShow::Failed
        }
    }
}

/// Applies the caller's post-[`Presenting::show_proxy`] contract: returns
/// `true` only when the proxy presented the frame, or runs `on_failed` and
/// returns `false` so the host presents manually.
fn finish_proxy_show<S>(
    outcome: ProxyShow,
    state: &mut S,
    on_presented: impl FnOnce(&mut S, bool),
    on_failed: impl FnOnce(&mut S),
) -> bool {
    match outcome {
        ProxyShow::Presented { ui_separate } => {
            on_presented(state, ui_separate);
            true
        }
        ProxyShow::Failed => {
            on_failed(state);
            false
        }
    }
}

/// Makes the feature `made` names (NGX's on `list`).
fn make_feature(list: &ID3D12GraphicsCommandList, made: Made) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let of = match made.generator {
        Generator::Dlss => make_ngx(list, picture, render).map(Of::Ngx),
        generator @ (Generator::Fsr | Generator::Ditto) => match crate::fsrfg::Context::make(
            generator.library(),
            [picture.0, picture.1],
            DXGI_FORMAT(picture.2),
            render,
            made.flags,
        ) {
            Ok(context) => Some(Of::Fsr(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    flags = format_args!("{:#x}", made.flags),
                    "{} frame generation: {why}; the title's frames are presented as they are",
                    generator.name()
                );
                None
            }
        },
        Generator::Mvfg => match crate::mvfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render) {
            Ok(context) => Some(Of::Mvfg(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    "MVFG frame generation: {why}; the title's frames are presented as they are"
                );
                None
            }
        },
    };
    memory("right after the frame generation feature is made");
    let of = of?;
    FEATURES[made.generator.index()].fetch_add(1, Relaxed);
    match &of {
        Of::Ngx(_) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            generated_each = generated_each(),
            "DLSS frame generation: feature made"
        ),
        Of::Fsr(context) => {
            if made.generator == Generator::Fsr {
                *held(&FSR_RUNS) = Some(context.provider.clone());
            }
            tracing::info!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                version = %context.provider,
                card_memory_mb = context.memory / (1 << 20),
                "{} frame generation: context made",
                made.generator.name()
            );
        }
        // MVFG can allocate depth on its first generation. Report its memory after recording.
        Of::Mvfg(_) => {}
    }
    Some(Feature { of, made_for: made })
}

/// Makes NGX's feature on `list` for pictures of `picture` and inputs of
/// `render`.
fn make_ngx(list: &ID3D12GraphicsCommandList, picture: (u32, u32, i32), render: [u32; 2]) -> Option<NgxFeature> {
    let ngx = crate::dlss::ngx()?;
    let _held = crate::dlss::lock();
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        tracing::error!(result = %result_text(result), "DLSS frame generation: no parameter map");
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
            "DLSS frame generation: the feature could not be made; the title's frames are presented as they are"
        );
        if refused_at_any_size(result) {
            give_up(
                Generator::Dlss,
                format_args!("NGX would not make the feature ({})", result_text(result)),
                || {
                    to_try(
                        Generator::Dlss,
                        crate::dlss::model_folder().is_some(),
                        dlssg_version,
                    )
                },
            );
        }
        return None;
    }
    Some(NgxFeature { handle: handle as usize, params: params as usize })
}

/// Whether NGX's `result` for making the frame generation feature says this
/// system cannot run it at any size or format (`FeatureNotSupported`,
/// `FeatureNotFound`): then it is given up for the run, where other refusals
/// are kept for the pictures they were for, as other ones may be made.
fn refused_at_any_size(result: u32) -> bool {
    matches!(result, 0xBAD0_0001 | 0xBAD0_0004)
}

/// What one of NGX's evaluations is told, besides its index.
struct Evaluation<'a> {
    feature: &'a NgxFeature,
    pictures: &'a Pictures,
    inputs: &'a Inputs,
    view: &'a View,
    clip_to_earlier: [[f32; 4]; 4],
    earlier_to_clip: [[f32; 4]; 4],
    reset: bool,
    count: u32,
    /// The colour without the interface (`crate::hudless`), read as
    /// `DLSSG.HUDLess`; none: the input stays empty.
    hudless: Option<&'a ID3D12Resource>,
}

/// Evaluates NGX's generated frame `index` (from 1) on `list`; the result
/// code.
fn evaluate(list: &ID3D12GraphicsCommandList, e: &Evaluation, index: u32) -> u32 {
    let Some(ngx) = crate::dlss::ngx() else { return 0xBAD0_0000 };
    let map = Map { params: e.feature.params as *mut Params, layout: ngx.layout };
    let (inputs, view) = (e.inputs, e.view);
    let to_clip = single(&view.to_clip);
    let from_clip = single(&view.from_clip);
    let identity = single(&[[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]);
    let [right, up, forward, at] = view.axes();
    let (width, height) = (inputs.render[0].max(1) as f32, inputs.render[1].max(1) as f32);
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let _held = crate::dlss::lock();
    map.set_resource(c"DLSSG.Backbuffer", e.pictures.kept.as_raw());
    map.set_resource(c"DLSSG.MVecs", inputs.copies.vectors.as_raw());
    map.set_resource(c"DLSSG.Depth", inputs.copies.depth.as_raw());
    map.set_resource(
        c"DLSSG.HUDLess",
        e.hudless.map_or(std::ptr::null_mut(), |t| t.as_raw() as *mut c_void),
    );
    map.set_resource(c"DLSSG.UI", std::ptr::null_mut());
    map.set_resource(c"DLSSG.UIAlpha", std::ptr::null_mut());
    map.set_resource(c"DLSSG.BidirectionalDistortionField", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputInterpolated", e.pictures.generated[index as usize - 1].as_raw());
    map.set_resource(c"DLSSG.OutputReal", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputDisableInterpolation", std::ptr::null_mut());
    map.set_u32(c"DLSSG.MultiFrameCount", e.count);
    map.set_u32(c"DLSSG.MultiFrameIndex", index);
    map.set_pointer(c"DLSSG.CameraViewToClip", to_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToCameraView", from_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToLensClip", identity.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToPrevClip", e.clip_to_earlier.as_ptr().cast());
    map.set_pointer(c"DLSSG.PrevClipToClip", e.earlier_to_clip.as_ptr().cast());
    // The upscaler's jitter is in render pixels; in clip space as the title
    // gives it to its shaders: twice it, with y down, over the size.
    map.set_f32(c"DLSSG.JitterOffsetX", 2.0 * inputs.jitter[0] / width);
    map.set_f32(c"DLSSG.JitterOffsetY", -2.0 * inputs.jitter[1] / height);
    map.set_f32(c"DLSSG.MvecScaleX", scale(inputs.vectors_scale[0]));
    map.set_f32(c"DLSSG.MvecScaleY", scale(inputs.vectors_scale[1]));
    map.set_f32(c"DLSSG.CameraPinholeOffsetX", 0.0);
    map.set_f32(c"DLSSG.CameraPinholeOffsetY", 0.0);
    for (names, v) in [
        ([c"DLSSG.CameraPosX", c"DLSSG.CameraPosY", c"DLSSG.CameraPosZ"], at),
        ([c"DLSSG.CameraUpX", c"DLSSG.CameraUpY", c"DLSSG.CameraUpZ"], up),
        ([c"DLSSG.CameraRightX", c"DLSSG.CameraRightY", c"DLSSG.CameraRightZ"], right),
        ([c"DLSSG.CameraFwdX", c"DLSSG.CameraFwdY", c"DLSSG.CameraFwdZ"], forward),
    ] {
        for (name, value) in names.into_iter().zip(v) {
            map.set_f32(name, value);
        }
    }
    map.set_f32(c"DLSSG.CameraNear", view.near);
    map.set_f32(c"DLSSG.CameraFar", view.far);
    map.set_f32(c"DLSSG.CameraFOV", view.fov);
    map.set_f32(c"DLSSG.CameraAspectRatio", view.aspect);
    map.set_u32(c"DLSSG.ColorBuffersHDR", u32::from(e.pictures.made_for.2 == DXGI_FORMAT_R16G16B16A16_FLOAT.0));
    map.set_u32(c"DLSSG.DepthInverted", u32::from(inputs.depth_inverted));
    map.set_u32(c"DLSSG.CameraMotionIncluded", 1);
    map.set_u32(c"DLSSG.Reset", u32::from(e.reset && index == 1));
    map.set_u32(c"DLSSG.NotRenderingGameFrames", 0);
    map.set_u32(c"DLSSG.OrthoProjection", 0);
    map.set_u32(c"DLSSG.MvecDilated", 0);
    map.set_u32(c"DLSSG.MvecJittered", u32::from(inputs.vectors_jittered));
    map.set_u32(c"DLSSG.MenuDetectionEnabled", 0);
    // The title's textures may be larger than the part a frame uses.
    for (base, size, used) in [
        ([c"DLSSG.MVecsSubrectBaseX", c"DLSSG.MVecsSubrectBaseY"], [c"DLSSG.MVecsSubrectWidth", c"DLSSG.MVecsSubrectHeight"], inputs.vectors_size),
        ([c"DLSSG.DepthSubrectBaseX", c"DLSSG.DepthSubrectBaseY"], [c"DLSSG.DepthSubrectWidth", c"DLSSG.DepthSubrectHeight"], inputs.render),
    ] {
        map.set_u32(base[0], 0);
        map.set_u32(base[1], 0);
        map.set_u32(size[0], used[0]);
        map.set_u32(size[1], used[1]);
    }
    // SAFETY: an open list of ours, a live feature and its map; the
    // matrices the map points to live until the call returns.
    unsafe { (ngx.evaluate)(list.as_raw(), e.feature.handle as *const c_void, map.params, std::ptr::null()) }
}

/// Why a generation failed where NGX's evaluation returned the failure
/// `result`.
fn evaluation_failure(result: u32) -> String {
    format!("an evaluation returned {}", result_text(result))
}

#[cfg(test)]
#[test]
fn a_failed_evaluation_names_its_result() {
    assert!(
        evaluation_failure(0xBAD0_0005)
            .starts_with("an evaluation returned 0xbad00005 (InvalidParameter: ")
    );
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
///
/// `to_try` gives what the player can do about it, if anything; it is asked
/// only where this is the call that gives the generator up.
fn give_up(
    generator: Generator,
    why: std::fmt::Arguments,
    to_try: impl FnOnce() -> Option<String>,
) {
    let why = why.to_string();
    if GAVE_UP[generator.index()].set(why.clone()).is_ok() {
        let named = ASKED_GENERATOR.load(Relaxed) != 0;
        tracing::error!(
            "{}",
            give_up_line(generator, &why, named, to_try().as_deref())
        );
    }
}

/// The line that says `generator` is given up for the run: why, what
/// follows (`named`: a generator was asked for by name, so no other takes
/// over) and, on a line of its own, what to try.
fn give_up_line(generator: Generator, why: &str, named: bool, to_try: Option<&str>) -> String {
    let after = if named {
        "the title's frames are presented as they are"
    } else {
        "the other generator takes over where it can"
    };
    let to_try = to_try.map_or(String::new(), |what| format!("\n  to try: {what}"));
    format!(
        "{} frame generation is off for the rest of the run: {why}; {after}{to_try}",
        generator.name()
    )
}

/// Whether a generator is given up for the run, now that `failures` of its
/// generations failed in a row.
fn gives_up(failures: u32) -> bool {
    failures >= FAILURES_TO_GIVE_UP
}

/// Why a generator is given up after failures in a row, the last of them
/// for `why`.
fn failures_in_a_row(why: &str) -> String {
    format!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}")
}

/// What a player can try once `generator` is given up after failed
/// generations: for DLSS, whose failures are NGX's refusals, another model
/// or another generator. `folder_named` is as for [`models_place`];
/// `dlssg_version` gives what is said of the model's version
/// ([`dlssg_version`]), and is asked only for DLSS.
fn to_try(
    generator: Generator,
    folder_named: bool,
    dlssg_version: impl FnOnce() -> String,
) -> Option<String> {
    (generator == Generator::Dlss).then(|| {
        format!(
            "another version of nvngx_dlssg.dll in {} ({}), or another generator: \
             LARP_FRAME_GENERATOR=fsr, mvfg or ditto, or the layer's menu (with none named, FSR takes over where it \
             can)",
            models_place(folder_named),
            dlssg_version()
        )
    })
}

#[cfg(test)]
mod give_up_tests {
    use super::{
        FAILURES_TO_GIVE_UP, Generator, failures_in_a_row, give_up_line, gives_up,
        refused_at_any_size, result_text, to_try,
    };

    #[test]
    fn dlss_is_given_up_only_where_ngx_refuses_the_feature_at_any_size() {
        for (result, name) in [
            (0xBAD0_0001, "FeatureNotSupported"),
            (0xBAD0_0004, "FeatureNotFound"),
        ] {
            assert!(refused_at_any_size(result), "{name}");
            assert!(
                result_text(result).contains(&format!("({name}: ")),
                "{name}"
            );
        }
        // A success, and refusals of a picture's size, format or memory.
        for result in [0x1, 0xBAD0_0000, 0xBAD0_0005, 0xBAD0_000D, 0xBAD0_000E] {
            assert!(!refused_at_any_size(result), "{}", result_text(result));
        }
    }

    #[test]
    fn a_generator_is_given_up_at_the_eighth_failure_in_a_row() {
        assert_eq!(FAILURES_TO_GIVE_UP, 8);
        assert!((0..8).all(|failures| !gives_up(failures)));
        assert!(gives_up(8) && gives_up(9));
    }

    #[test]
    fn the_reason_names_the_count_and_the_last_failure() {
        let why =
            failures_in_a_row("an evaluation returned 0xbad00005 (InvalidParameter: a parameter)");
        assert_eq!(
            why,
            "8 generations failed in a row, the last: an evaluation returned 0xbad00005 (InvalidParameter: a parameter)"
        );
    }

    #[test]
    fn what_to_try_is_said_for_dlss_with_the_models_version_and_the_other_generators() {
        let said = to_try(Generator::Dlss, true, || {
            "the nvngx_dlssg.dll loaded is version 310.2.1.0".to_owned()
        })
        .expect("advice");
        assert!(
            said.starts_with(
                "another version of nvngx_dlssg.dll in the model folder LARP_DLSS_PATH (the nvngx_dlssg.dll loaded \
                 is version 310.2.1.0), or another generator"
            ),
            "{said}"
        );
        assert!(
            said.contains("with none named, FSR takes over where it can"),
            "{said}"
        );
        assert!(
            said.contains("LARP_FRAME_GENERATOR=fsr, mvfg or ditto"),
            "{said}"
        );
    }

    #[test]
    fn without_a_model_folder_what_to_try_names_the_programs_own() {
        let said = to_try(Generator::Dlss, false, || {
            "its version is not known".to_owned()
        })
        .expect("advice");
        assert!(
            said.starts_with(
                "another version of nvngx_dlssg.dll in larp.exe's folder, as LARP_DLSS_PATH names no model folder (its \
                 version is not known), or another generator"
            ),
            "{said}"
        );
    }

    #[test]
    fn nothing_to_try_is_said_for_the_other_generators_and_no_file_is_read() {
        for generator in [Generator::Fsr, Generator::Mvfg, Generator::Ditto] {
            assert_eq!(
                to_try(generator, true, || panic!("the version was asked for")),
                None,
                "{generator:?}"
            );
        }
    }

    #[test]
    fn the_line_says_the_generator_why_and_what_follows() {
        assert_eq!(
            give_up_line(Generator::Fsr, "no fence", false, None),
            "FSR frame generation is off for the rest of the run: no fence; the other generator takes over where it can"
        );
        assert_eq!(
            give_up_line(Generator::Dlss, "no fence", true, None),
            "DLSS frame generation is off for the rest of the run: no fence; the title's frames are presented as they are"
        );
    }

    #[test]
    fn what_to_try_is_on_a_second_indented_line() {
        let line = give_up_line(
            Generator::Dlss,
            "8 failed, the last: 0xbad00005",
            true,
            Some("another model"),
        );
        let lines: Vec<&str> = line.lines().collect();
        assert_eq!(lines.len(), 2, "{line}");
        assert!(
            lines[0].contains("0xbad00005") && lines[0].ends_with("presented as they are"),
            "{line}"
        );
        assert_eq!(lines[1], "  to try: another model");
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    {
        let mut pending = held(&PENDING);
        pending.clear();
        PENDING_ANY.store(false, Relaxed);
    }
    *held(&SUBMITTED) = None;
    *held(&COPIES) = None;
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        if let Some(mut p) = presenting.take() {
            // The last frame's own picture before the caller presents this
            // one; then nothing of ours runs when all of it is released.
            p.catch_up(host);
            p.wait();
            p.land();
        }
        forget_inputs();
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            p.anew = true;
            p.earlier = None;
            p.failures = 0;
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            let made = match Presenting::new(host, swap_chain, window) {
                Ok(made) => made,
                Err(why) => {
                    give_up(generator, format_args!("{why}"), || None);
                    return 0;
                }
            };
            *presenting = Some(made);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = std::thread::Builder::new().name("larp-frame-pacer".into()).spawn(pacer);
            });
        }
    }
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    hudless: Option<ID3D12Resource>,
    mut proxy: Option<&mut crate::fsrfg::Proxy>,
    reflex: &mut Presentation<'_>,
) -> bool {
    let target = wanted();
    if target.1 == 0 {
        if let Some(proxy) = proxy.as_deref_mut() {
            proxy.disable(swap_chain.as_raw());
        }
        if generated_each() == 0 {
            // Off, and nothing of ours is left.
            return false;
        }
    }
    // (The title's wait for the pacer's lock, which the pacer holds through its swap chain Present:
    // `crate::screenpace`.)
    let waited = Instant::now();
    let standing = crate::stall::doing(crate::stall::Doing::PacerLock, 0);
    let mut presenting = held(&PRESENTING);
    drop(standing);
    crate::screenpace::title_waited(waited.elapsed());
    // `LARP_FG_PACE=follow`: the last frame's pictures not yet made, the title waits here for
    // them ([`follow_pace`]), the pacer's lock let go meanwhile (what is due is shown).
    if let Some((fence, value, most)) = presenting.as_ref().and_then(|p| p.to_follow()) {
        drop(presenting);
        let since = Instant::now();
        // As upstream's pacer waits for a picture since its fence-event waits (c3af160e): on the
        // fence's event for that value, where this looked every 100 us; by time only for a rest
        // under a millisecond, or if the event cannot be armed.
        // SAFETY: our fence and an event only this thread (the title's presenting one) waits on.
        let event = follow_event().filter(|&event| unsafe {
            let _ = ResetEvent(event);
            fence.SetEventOnCompletion(value, event).is_ok()
        });
        let made = loop {
            // SAFETY: our fence.
            if unsafe { fence.GetCompletedValue() } >= value {
                break true;
            }
            let left = most.saturating_sub(since.elapsed());
            if left.is_zero() {
                break false;
            }
            match (event, pacer_wait_ms(left)) {
                // SAFETY: a live event handle and a finite wait. (An event left armed by a wait
                // that ran out wakes a later wait once: the value is looked at again above.)
                (Some(event), Some(ms)) => unsafe {
                    WaitForSingleObject(event, ms);
                },
                _ => std::thread::sleep(Duration::from_micros(100)),
            }
        };
        followed(since.elapsed(), made);
        presenting = held(&PRESENTING);
    }
    let _zone = larp_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        if let Some(proxy) = proxy.as_deref_mut() {
            proxy.disable(swap_chain.as_raw());
        }
        return false;
    }
    let generator = target.0;
    let Some(p) = presenting.as_mut() else { return false };
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
    }
    // (A frame that steps aside below records no list of ours.)
    p.land();
    // What still waits is shown in the window as it was when it was made. Trailing
    // ([`trail_pace`]), the last frame's pictures keep their times: this frame writes the other
    // set of pictures, and only what is still to be shown from that one is shown now.
    let trail = trail_pace();
    if trail && p.trail {
        if p.anchor.take().is_some() {
            // Its first generated picture still not made: the times as if it were now (its show
            // waits on the card for it).
            p.retime_trailing(Instant::now());
        }
        let next = p.set ^ 1;
        p.catch_up_set(host, next);
        p.set = next;
    } else {
        p.catch_up(host);
    }
    p.trail = trail;
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    followed_line();
    crate::statecount::frame();
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        #[cfg(feature = "diagnostics")]
        if p.step <= Duration::from_millis(100) {
            p.long_interval_reported = false;
        }
        // Half the last step and half the one before: one long frame does
        // not double the next frame's steps.
        let step = clamp_step(p.step);
        p.interval = if steady_pace() { steady_interval(step) } else { (p.interval + step) / 2 };
    }
    let inputs = held(&SUBMITTED).take();
    // Why this frame is presented as it is, if it is.
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        // The caller presents this frame: nothing of ours may follow it.
        p.catch_up(host);
        p.anew = true;
        p.earlier = None;
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
    if generator == Generator::Mvfg && !input_sizes_fit(inputs.render, inputs.vectors_size, inputs.copies.made_for) {
        return aside(p, &NO_INPUTS);
    }
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(p, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let use_proxy = proxy.is_some()
        && generator == Generator::Fsr
        && each == 1
        && format == DXGI_FORMAT_R8G8B8A8_UNORM
        && window == size
        && !crate::planes::exposure_active()
        && crate::planes::aspect_viewport(window).is_none();
    if let Some(proxy) = proxy.as_deref_mut().filter(|_| !use_proxy) {
        if generator == Generator::Fsr {
            static LOGGED_FALLBACK: AtomicBool = AtomicBool::new(false);
            if !LOGGED_FALLBACK.swap(true, Relaxed) {
                tracing::info!(
                    window = format_args!("{}x{}", window[0], window[1]),
                    size = format_args!("{}x{}", size[0], size[1]),
                    format = format.0,
                    over_planes = over.len(),
                    "FSR proxy: using manual pacer for this frame state (said once)"
                );
            }
        }
        proxy.disable(p.swap_chain.as_raw());
    }
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        generator,
        picture,
        render: generator.input_size(inputs.render, inputs.vectors_size),
        flags: match generator {
            Generator::Dlss | Generator::Mvfg => 0,
            Generator::Fsr | Generator::Ditto => {
                crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format)
            }
        },
    };
    if p.refused == Some(wanted) {
        return aside(p, failed);
    }
    let generated_count = if use_proxy { 0 } else { each as usize };
    let Some(pictures) = p.pictures_for(size, format, generated_count, over) else {
        give_up(
            generator,
            format_args!("no textures for the generated frames"),
            || None,
        );
        return aside(p, failed);
    };
    let reset = p.anew || inputs.reset || p.earlier.is_none();
    let earlier = p.earlier.unwrap_or(view);
    let mut feature = if use_proxy { None } else { p.feature.clone().filter(|f| f.made_for == wanted) };
    let mut made = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let mut eval_invalid_param = false;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    #[cfg(feature = "diagnostics")]
    if let Some(gap) = p
        .last_generated_shown
        .map(|last| now.saturating_duration_since(last))
        && gap > Duration::from_millis(100)
        && !p.generated_gap_reported
    {
        tracing::info!(
            shown_gap_ms = gap.as_secs_f32() * 1000.0,
            frame_ms,
            reset,
            anew = p.anew,
            inputs_reset = inputs.reset,
            has_earlier = p.earlier.is_some(),
            "frame generation: first dispatch after a gap in shown generated pictures"
        );
        p.generated_gap_reported = true;
    }
    #[cfg(feature = "diagnostics")]
    if p.step > Duration::from_millis(100) && !p.long_interval_reported {
        tracing::info!(
            frame_ms,
            reset,
            anew = p.anew,
            inputs_reset = inputs.reset,
            has_earlier = p.earlier.is_some(),
            "frame generation: long present interval before generation"
        );
        p.long_interval_reported = true;
    }
    if let Some(proxy) = proxy.as_deref_mut().filter(|_| use_proxy)
        && proxy.needs_generator(size, inputs.render, format, wanted.flags)
    {
        // Drain any in-flight `PREPARE_V2` command list before replacing the generator context.
        p.wait();
        match proxy.ensure_generator(size, inputs.render, format, wanted.flags, swap_chain) {
            Ok(Some((provider, memory))) => {
                FEATURES[generator.index()].fetch_add(1, Relaxed);
                *held(&FSR_RUNS) = Some(provider.clone());
                tracing::info!(
                    picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                    render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                    flags = format_args!("{:#x}", wanted.flags), version = %provider,
                    card_memory_mb = memory / (1 << 20), "FSR frame generation (proxy): context made"
                );
            }
            Ok(None) => {}
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                    render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                    flags = format_args!("{:#x}", wanted.flags),
                    "FSR frame generation (proxy): {why}; the title's frames are presented as they are"
                );
                p.refused = Some(wanted);
                return aside(p, failed);
            }
        }
    }
    // The colour without the interface is only wanted where the interface is no
    // plane of the present ([`crate::hudless`]).
    let hudless = if over.is_empty() && !use_proxy { hudless } else { None };
    let mut nr_keep_alive: Option<Box<dyn std::any::Any + Send>> = None;
    // Local (`LARP_NR_QUEUE`, [`queue`]): neural rendering and frame generation's evaluations of this frame on
    // our compute queue, behind the list below?
    let eligible = generator == Generator::Dlss
        && !use_proxy
        && generated_count > 0
        && crate::presentqueue::active().is_some()
        && feature.as_ref().is_none_or(|f| matches!(f.of, Of::Ngx(_)));
    let mut plan = queue::plan(eligible);
    let prepared = if plan.queue {
        queue::first_finished(&p.fence);
        queue::prepare(host, &mut plan, &p.fence, p.sent, size, format, generated_count, p.set, &inputs.copies, hudless.as_ref())
    } else {
        None
    };
    if prepared.is_none() {
        plan = queue::Plan::default();
    }
    if plan.fresh {
        // `check`, `control`: both ways' features made anew in this frame, so both start from the same state.
        if let Some(old) = p.feature.take() {
            p.retire(Box::new(old));
        }
        feature = None;
        crate::dlssnr::rebuild_live();
    }
    let reset = reset || plan.switched || plan.fresh || plan.pulse;
    // The graphics queue's way: as before, or (`check`, `control`) into pictures of ours nobody shows.
    let on_graphics = !plan.queue || plan.shadow;
    let settle = p.unsettled[p.set].take();
    let mut queue_sent: Option<queue::Sent> = None;
    if let Some(own) = crate::presentqueue::active() {
        // This list writes the pictures that lists on the swap chain's own queue read: after them.
        host.graphics_wait(&own.fence, own.sent());
    }
    let mut replaced_history = None;
    let ran = p.run(host, CARD_KEPT, |list, zones| {
        if on_graphics && !use_proxy && feature.is_none() {
            made = Some(make_feature(list, wanted).map(Arc::new));
            feature = made.clone().flatten();
        }
        if let Some(from) = settle {
            // Local ([`queue`]): the pictures our compute queue wrote last, back in their state of rest.
            let mut back = vec![transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)];
            back.extend(pictures.generated.iter().map(|g| transition(g, from, PICTURE_REST)));
            // SAFETY: an open list of ours; the pictures in the states that queue's list left them in, which
            // this list runs behind (`Presenting::chained`).
            unsafe { list.ResourceBarrier(&back) };
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            if let Some(proxy) = proxy.as_deref_mut().filter(|_| use_proxy) {
                list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_COPY_DEST, PICTURE_REST)]);
                zones.mark(list, Generator::Fsr.card_name());
                let [right, up, forward, position] = view.axes();
                let frame = crate::fsrfg::Frame {
                    swap_chain, depth: &inputs.copies.depth, vectors: &inputs.copies.vectors,
                    picture: &pictures.kept, output: None, size, format, render: inputs.render,
                    jitter: inputs.jitter, vectors_scale: inputs.vectors_scale, planes: inputs.planes,
                    fov: inputs.fov, frame_ms, reset, position, up, right, forward, hudless: None,
                };
                failure = proxy.prepare(list, &frame, wanted.flags).err();
                return None;
            }
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            // The colour without the interface (ours, a copy's destination at rest).
            if let Some(hudless) = &hudless {
                list.ResourceBarrier(&[transition(
                    hudless,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }
            // Local ([`queue`]): our copies of what the title writes again next frame, for our compute queue.
            if let Some(q) = &prepared {
                q.capture(list, &inputs.copies, hudless.as_ref());
            }
            // Where the graphics queue's way writes: our pictures, or (`check`, `control`) pictures nobody
            // shows, the kept one first given the title's picture as ours has it.
            let shadow = prepared.as_ref().and_then(|q| q.shadow.as_ref()).filter(|_| plan.shadow);
            let target: &Pictures = shadow.map_or(&*pictures, |s| &**s);
            if let Some(s) = shadow {
                list.ResourceBarrier(&[
                    transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(&s.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                list.CopyResource(&s.kept, &pictures.kept);
                list.ResourceBarrier(&[
                    transition(&pictures.kept, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition(&s.kept, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                ]);
            }
            // Optional DLSS 5 Neural Rendering pass: runs once per real frame on
            // the pre-HUD SDR picture BEFORE frame generation, so both real and
            // interpolated frames inherit neural lighting/detail with crisp HUD.
            let mut nr_hudless: Option<ID3D12Resource> = None;
            if on_graphics && crate::dlssnr::active() {
                let guides = crate::dlssnr::Guides {
                    depth: &inputs.copies.depth,
                    vectors: &inputs.copies.vectors,
                    render: inputs.render,
                    vectors_size: inputs.vectors_size,
                    vectors_scale: inputs.vectors_scale,
                    depth_inverted: inputs.depth_inverted,
                    reset,
                };
                let (bare_in, with_hud_in) = match &hudless {
                    Some(h) => (h, Some(&pictures.kept)),
                    None => (&pictures.kept, None),
                };
                // Local, measuring only (`LARP_POST_PROBE`): the same inputs copied for a second evaluation on a
                // compute queue, sent after this list (`crate::postprobe`).
                crate::postprobe::capture(
                    host,
                    list,
                    size,
                    format,
                    bare_in,
                    &inputs.copies.depth,
                    &inputs.copies.vectors,
                    inputs.render,
                    inputs.vectors_size,
                    inputs.vectors_scale,
                    inputs.depth_inverted,
                    reset,
                );
                if let Some(applied) = crate::dlssnr::apply(host, list, size, format, bare_in, with_hud_in, Some(&guides)) {
                    let enhanced_kept = applied.with_hud.as_ref().unwrap_or(&applied.bare);
                    list.ResourceBarrier(&[
                        transition(enhanced_kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
                        transition(&target.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
                    ]);
                    list.CopyResource(&target.kept, enhanced_kept);
                    list.ResourceBarrier(&[
                        transition(enhanced_kept, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                        transition(&target.kept, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    ]);
                    if hudless.is_some() {
                        nr_hudless = Some(applied.bare);
                    }
                    nr_keep_alive = Some(applied.keep_alive);
                }
            }
            let fg_hudless = nr_hudless.as_ref().or(hudless.as_ref());
            if let Some(feature) = feature.as_ref().filter(|_| on_graphics) {
                let to_write: Vec<_> = target
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                zones.mark(list, feature.made_for.generator.card_name());
                match &feature.of {
                    Of::Ngx(ngx) => {
                        let evaluation = Evaluation {
                            feature: ngx,
                            pictures: target,
                            inputs: &inputs,
                            view: &view,
                            clip_to_earlier: single(&view.clip_to_clip_of(&earlier)),
                            earlier_to_clip: single(&earlier.clip_to_clip_of(&view)),
                            reset,
                            count: each,
                            hudless: fg_hudless,
                        };
                        for index in 1..=each {
                            let result = evaluate(list, &evaluation, index);
                            if !succeeded(result) {
                                eval_invalid_param = result == NGX_INVALID_PARAMETER;
                                failure = Some(evaluation_failure(result));
                                break;
                            }
                        }
                    }
                    Of::Fsr(context) => {
                        // DittoSR's generation ignores the picture without the
                        // interface its configuration names, and moves all it is
                        // given: it is given that picture, and the interface is
                        // put back over its frame, unmoved ([`crate::mvfg::interface`]).
                        let bare = fg_hudless.filter(|h| {
                            context.library() == crate::ffx::Library::Ditto && crate::mvfg::interface_ready() && {
                                let (a, b) = (h.GetDesc(), pictures.kept.GetDesc());
                                (a.Width, a.Height, a.Format) == (b.Width, b.Height, b.Format)
                            }
                        });
                        let [right, up, forward, position] = view.axes();
                        let frame = crate::fsrfg::Frame {
                            swap_chain,
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: bare.unwrap_or(&pictures.kept),
                            output: Some(&pictures.generated[0]),
                            size,
                            format,
                            render: inputs.render,
                            jitter: inputs.jitter,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            fov: inputs.fov,
                            frame_ms,
                            reset,
                            position,
                            up,
                            right,
                            forward,
                            hudless: fg_hudless,
                        };
                        failure = context.generate(list, &frame).err();
                        if let (None, Some(bare)) = (&failure, bare) {
                            let generated = &pictures.generated[..1];
                            if let Err(why) = crate::mvfg::interface(list, &pictures.kept, bare, generated, size, format) {
                                static SAID: AtomicBool = AtomicBool::new(false);
                                if !SAID.swap(true, Relaxed) {
                                    tracing::warn!("DittoSR frame generation: the interface not put back ({why})");
                                }
                            }
                        }
                    }
                    Of::Mvfg(context) => {
                        let frame = crate::mvfg::Frame {
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: &pictures.kept,
                            outputs: &pictures.generated,
                            size,
                            format,
                            render: feature.made_for.render,
                            depth_size: inputs.render,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            depth_inverted: inputs.depth_inverted,
                            reset,
                        };
                        match context.generate(list, &frame) {
                            Ok(old) => replaced_history = old,
                            Err(why) => failure = Some(why),
                        }
                    }
                }
                let to_show: Vec<_> = target
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
            }
            if let Some(hudless) = &hudless {
                list.ResourceBarrier(&[transition(
                    hudless,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
            }
            if let Some(s) = shadow {
                list.ResourceBarrier(&[transition(&s.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
                if let Some(q) = &prepared {
                    q.read_shadow(list);
                }
            }
            if plan.queue {
                // Local ([`queue`]): for our compute queue, the kept picture where it is read, the generated
                // ones where they are written.
                let to: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to);
            } else {
                list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
            }
        }
        None
    });
    if ran {
        // Local ([`queue`]): neural rendering and frame generation on our compute queue, behind this list.
        if let Some(q) = prepared {
            let job = queue::Job {
                size,
                format,
                pictures: &pictures,
                hudless: hudless.is_some(),
                inputs: &inputs,
                view: &view,
                earlier: &earlier,
                reset,
                each,
                wanted,
                plan,
                shadow_ok: feature.is_some() && failure.is_none(),
                shadow_nr: nr_keep_alive.is_some(),
            };
            let sent = queue::send(host, p, q, &job);
            p.unsettled[p.set] = Some(if sent.ran {
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            } else {
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS
            });
            queue_sent = Some(sent);
        }
        // What shows these pictures runs behind this list.
        p.made[p.set] = p.sent;
        // Local, measuring only: the probe's evaluation behind this list (`crate::postprobe`).
        crate::postprobe::send(host, &p.fence, p.sent);
    }
    if !ran {
        // (The list did not run: the pictures are as they were.)
        p.unsettled[p.set] = settle;
    }
    let queue_keep = queue_sent.as_mut().and_then(|s| s.keep.take());
    if let Some(sent) = &queue_sent
        && let Some(why) = &sent.failure
    {
        failure = failure.or(Some(why.clone()));
        eval_invalid_param |= sent.invalid_parameter;
    }
    // What the list names, until it has run.
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), hudless.clone(), nr_keep_alive, queue_keep)));
    // Earlier lists can still name these even though the same MVFG context now owns new copies.
    if let Some(old) = replaced_history {
        p.retire(Box::new(old));
    }
    match made {
        Some(Some(new)) => {
            if let Of::Mvfg(context) = &new.of {
                let [w, h] = new.made_for.render;
                tracing::info!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{w}x{h}"),
                    card_memory_mb = context.memory() / (1 << 20),
                    generated_each = generated_each(),
                    "MVFG frame generation: context made"
                );
            }
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if !ran {
        if let Some(proxy) = proxy.as_deref_mut() {
            proxy.disable(swap_chain);
        }
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(
            generator,
            format_args!("a list of ours did not run"),
            || None,
        );
        return aside(p, failed);
    }
    let featureless = if plan.queue {
        !queue_sent.as_ref().is_some_and(|s| s.ran && s.featured)
    } else {
        !use_proxy && feature.is_none()
    };
    if featureless || failure.is_some() {
        if let Some(proxy) = proxy.as_deref_mut() {
            proxy.disable(swap_chain);
        }
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            if eval_invalid_param {
                warn_if_dlss_version_mismatch();
            }
            static SAID: [AtomicBool; 4] = [const { AtomicBool::new(false) }; 4];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if gives_up(p.failures) {
                give_up(
                    generator,
                    format_args!("{}", failures_in_a_row(&why)),
                    || {
                        to_try(
                            generator,
                            crate::dlss::model_folder().is_some(),
                            dlssg_version,
                        )
                    },
                );
            }
        }
        // The title's picture is in ours: shown from there, once (after what still waits).
        p.anew = true;
        p.earlier = None;
        p.catch_up(host);
        let set = p.set;
        p.show(host, Shown::Kept, set, Some(reflex));
        return true;
    }
    if let Some(proxy) = proxy.as_deref_mut().filter(|_| use_proxy) {
        let outcome = p.show_proxy(host, proxy, reflex);
        return finish_proxy_show(
            outcome,
            p,
            |p, ui_separate| {
                p.failures = 0;
                p.anew = false;
                p.earlier = Some(view);
                RESETS.fetch_add(u64::from(reset), Relaxed);
                crate::host::frames_generated();
                log_fsr_status(true, over.len(), ui_separate, &p.swap_chain);
            },
            |p| {
                proxy.disable(swap_chain);
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!(
                        "FSR frame generation (proxy): present failed; disabling proxy and falling back to manual presentation (said once; counted)"
                    );
                }
                p.failures += 1;
                if gives_up(p.failures) {
                    give_up(
                        generator,
                        format_args!("{}", failures_in_a_row("proxy present failed")),
                        || {
                            to_try(
                                generator,
                                crate::dlss::model_folder().is_some(),
                                dlssg_version,
                            )
                        },
                    );
                }
                aside(p, failed);
            },
        );
    }
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    crate::host::frames_generated();
    let set = p.set;
    if p.trail {
        // All of this frame's pictures wait, the first generated one too: their times are set
        // when the card has made it (`pacer`, [`trail_times`]).
        let unset = now + UNSET;
        for k in 0..each {
            p.waiting.push_back((unset, Shown::Generated(k as usize), set));
        }
        p.waiting.push_back((unset, Shown::Kept, set));
        p.content[set] = Some((now, p.step, each + 1));
        p.anchor = Some((p.made[set], now, false));
        drop(presenting);
        wake_pacer();
        return true;
    }
    // The first generated frame now; the others and the title's own at
    // even steps of its frame time.
    let before = p.sent;
    let last = p.last_shown;
    p.show(host, Shown::Generated(0), set, Some(reflex));
    if midframe_on(host) {
        let prev = MIDFRAME_LISTS.swap(0, Relaxed);
        let target = p.mid.arm_for_next_frame(prev, each);
        if p.sent > before {
            p.mid.push_observe(p.sent, true, false);
            MIDFRAME_TARGET.store(target, Release);
        } else {
            MIDFRAME_TARGET.store(0, Release);
        }
    }
    if generator == Generator::Fsr {
        log_fsr_status(false, over.len(), false, &p.swap_chain);
    }
    // The steps start when the card has made that picture (`pacer`), if one was presented
    // (on our queue or on the swap chain's own: `last_shown` moved).
    p.let_go_of_anchor();
    p.anchor = (pace_from_made() && p.last_shown != last).then_some((p.last_shown.0, now, p.last_shown.1));
    let step = p.interval / (each + 1);
    for k in 1..each {
        p.waiting.push_back((now + step * k, Shown::Generated(k as usize), set));
    }
    p.waiting.push_back((now + step * each, Shown::Kept, set));
    drop(presenting);
    wake_pacer();
    true
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
pub(crate) fn before_resize() {
    // Presents on the swap chain's own queue hold back buffers until they have run.
    crate::presentqueue::flush();
    MIDFRAME_TARGET.store(0, Release);
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else { return };
    p.mid.observe.clear();
    DROPPED.fetch_add(p.waiting.len() as u64, Relaxed);
    p.waiting.clear();
    p.let_go_of_anchor();
    p.anew = true;
    p.earlier = None;
    p.wait();
    crate::dlssnr::before_resize();
}

/// Whether the steps between shown pictures start when the card has made
/// the first generated one (`LARP_FG_PACE_MADE`, on unless an off word turns
/// it off) or at the title's present, as before.
fn pace_from_made() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| pace_from_made_value(std::env::var_os("LARP_FG_PACE_MADE").as_deref()))
}

/// [`pace_from_made`] of a value already read.
fn pace_from_made_value(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in("LARP_FG_PACE_MADE", value).unwrap_or(true)
}

#[cfg(test)]
#[test]
fn pacing_from_the_made_picture_is_on_until_an_off_word_turns_it_off() {
    let on = |value: Option<&str>| pace_from_made_value(value.map(std::ffi::OsStr::new));
    assert!(on(None), "unset");
    assert!(on(Some("")), "empty keeps the default");
    assert!(on(Some("sometimes")), "no switch word keeps the default");
    assert!(on(Some("1")));
    for off in ["0", "0 ", "off", "False", "no", "\"0\""] {
        assert!(!on(Some(off)), "{off:?} turns it off");
    }
}

/// `LARP_FG_PACE`: words separated by `,` or `+`, each off unless named: `steady`
/// ([`steady_pace`]) and `balanced` ([`balanced_pace`]).
fn pace_words() -> (bool, bool, bool) {
    static WORDS: std::sync::OnceLock<(bool, bool, bool)> = std::sync::OnceLock::new();
    *WORDS.get_or_init(|| {
        let value = std::env::var("LARP_FG_PACE").unwrap_or_default().to_ascii_lowercase();
        let has = |word: &str| value.split([',', '+']).any(|w| w.trim() == word);
        let words = (has("steady"), has("balanced"), has("trail"));
        if words.0 || words.1 || words.2 {
            tracing::info!(
                steady = words.0,
                balanced = words.1,
                trail = words.2,
                frames = STEADY_FRAMES,
                "frame generation pacing (LARP_FG_PACE): steady = the title's frame time taken as the median of its \
                 recent ones; balanced = a frame's other pictures spread evenly from its first generated one to the \
                 next present expected; trail = two sets of pictures, every picture shown when made at even steps, \
                 a frame's last ones after the title's next present if need be (with the swap chain on its own \
                 queue, LARP_PRESENT_QUEUE=own)"
            );
        }
        words
    })
}

/// `LARP_FG_PACE=...,follow` (off unless named; with `trail`): the title's present waits, at most
/// [`FOLLOW_MOST`] or half a frame, until the card has made the last frame's pictures.
///
/// Why: trailing, a frame's pictures get their times when the card has made its first generated
/// one. Where the card takes longer over a frame than the processor (the title's lists
/// translated in pieces on other threads, `LARP_DEFER_PIECE`: card 99 % busy), the card runs
/// more than a frame behind, the title's next present comes first, and the pictures were timed
/// from that present with their shows left to wait on the card: on the card the first generated
/// picture came 8.9 ms after its show and the gaps were 20.8, 8.5 and 12.0 ms (23 % hitches)
/// where they are 15.2, 14.6 and 14.8 with the card ahead. Waiting here, the pictures are timed
/// from when they are made, a step apart, and the next frame's are made one card frame later; the
/// title runs at the card's pace by this wait instead of by its own wait for the card further
/// behind, so the card is never left idle by it and the picture is on the screen sooner. With the
/// card ahead of the title (pictures made before the next present) nothing waits.
fn follow_pace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("LARP_FG_PACE").unwrap_or_default().to_ascii_lowercase();
        let on = value.split([',', '+']).any(|w| w.trim() == "follow");
        if on {
            tracing::info!(
                most_ms = FOLLOW_MOST.as_millis() as u64,
                "frame generation pacing (LARP_FG_PACE): follow = the title's present waits for the card to have \
                 made the last frame's pictures (with trail)"
            );
        }
        on
    })
}

/// The longest the title's present waits for the last frame's pictures ([`follow_pace`]).
const FOLLOW_MOST: Duration = Duration::from_millis(20);

/// Since the last line: presents that waited ([`follow_pace`]), of them those the wait ran out
/// on, the microseconds waited and the longest wait.
static FOLLOWED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A present waited `took` for the last frame's pictures, `made` or not ([`follow_pace`]); a
/// line every 512 title frames says how many did and for how long.
fn followed(took: Duration, made: bool) {
    let us = took.as_micros() as u64;
    FOLLOWED[0].fetch_add(1, Relaxed);
    FOLLOWED[1].fetch_add(u64::from(!made), Relaxed);
    FOLLOWED[2].fetch_add(us, Relaxed);
    FOLLOWED[3].fetch_max(us, Relaxed);
}

/// The line of [`followed`], every 512 title frames while it is on.
fn followed_line() {
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    if !follow_pace() || (FRAMES.fetch_add(1, Relaxed) + 1) % 512 != 0 {
        return;
    }
    let c = FOLLOWED.each_ref().map(|c| c.swap(0, Relaxed));
    tracing::info!(
        "frame generation pacing (follow), over 512 title frames: {} presents waited for the last frame's pictures, \
         {:.2} ms on average, {:.1} at most; the wait ran out on {}",
        c[0],
        c[2] as f64 / 1e3 / c[0].max(1) as f64,
        c[3] as f64 / 1e3,
        c[1]
    );
}

/// Local: `LARP_FG_GRID` (off unless set; with `trail`, [`trail_pace`]): `1`/`on` times a frame's
/// first generated picture on a steady grid ([`Grid`]) instead of the moment the card has made it;
/// `ab` turns that on and off at each line of the pictures on screen (`crate::screenpace::line`),
/// for a table of both in one start ([`grid_line`]).
///
/// Why (2026-12-12, the user's session of 041e2aa7, card 100 % busy, 30 cap, 3x): the gap before
/// a frame's first generated picture was 13.0 ms median against 10.8 for the other, and the change
/// from one picture to the next 2.2 ms median, 6.6 at the 95th percentile. The card makes that
/// picture a few ms earlier or later each frame and it was shown the moment it was made, so each
/// frame's card time reached the screen. On the grid it is due a frame time after the last one's;
/// shown at that time if made by then, moved at most [`GRID_STEP`] a frame towards a margin after
/// when it is made (twice the mean of how far from a frame time after the last one it is made,
/// [`GRID_LEAST`] to [`GRID_MOST`]); one made after its time is shown when made, as before. Costs
/// that margin in latency.
///
/// Local (2026-12-13, patch 09), more words of the same variable, comma-separated (it is one of
/// `pipeline::manifest`'s runtime-only names, so a new word keeps the warm manifest where a new
/// variable would not):
///
/// - `true`: [`Playout`], each picture at its content's time plus one delay, instead of the grid;
///   `trueab`: that and the grid in turn, four lines of the pictures on screen each.
/// - `free`: [`present_free`]. `vsync`: [`present_vsync`].
fn grid_mode() -> u8 {
    grid_words().0
}

/// `LARP_FG_GRID`'s words: the pacing (0 off, 1 the grid, 2 the grid and off in turn, 3 true, 4
/// true and the grid in turn), `free` and `vsync`.
fn grid_words() -> (u8, bool, bool) {
    static WORDS: OnceLock<(u8, bool, bool)> = OnceLock::new();
    *WORDS.get_or_init(|| {
        let value = std::env::var("LARP_FG_GRID").unwrap_or_default();
        let (mut mode, mut free, mut vsync) = (0, false, false);
        for word in value.split(',').map(str::trim).filter(|w| !w.is_empty()) {
            match word.to_ascii_lowercase().as_str() {
                "0" | "off" => mode = 0,
                "1" | "on" => mode = 1,
                "ab" => mode = 2,
                "true" => mode = 3,
                "trueab" => mode = 4,
                "free" => free = true,
                "vsync" => vsync = true,
                other => tracing::warn!("LARP_FG_GRID: {other:?} is none of 0, off, 1, on, ab, true, trueab, free, vsync; ignored"),
            }
        }
        if matches!(mode, 1 | 2 | 4) {
            tracing::info!(
                mode = match mode {
                    1 => "on",
                    2 => "ab",
                    _ => "trueab",
                },
                least_ms = GRID_LEAST.as_secs_f64() * 1e3,
                most_ms = GRID_MOST.as_secs_f64() * 1e3,
                step_ms = GRID_STEP.as_secs_f64() * 1e3,
                "frame generation pacing (LARP_FG_GRID): a trailing frame's first generated picture shown on a steady \
                 grid, a margin after it is expected, not the moment it is made (ab: on and off at each line of the \
                 pictures on screen)"
            );
        }
        if matches!(mode, 3 | 4) {
            tracing::info!(
                mode = if mode == 3 { "true" } else { "trueab" },
                margin_ms = TRUE_MARGIN.as_secs_f64() * 1e3,
                step_ms = TRUE_STEP.as_secs_f64() * 1e3,
                least_ms = TRUE_LEAST.as_secs_f64() * 1e3,
                "frame generation pacing (LARP_FG_GRID=true): each picture of a trailing frame at its content's time \
                 plus one delay (the title's own picture that delay after its present, the generated ones at even \
                 shares of the frame's own time before it); the delay follows the card and the frame times slowly \
                 (trueab: that and the grid in turn, four lines each)"
            );
        }
        if free || vsync {
            tracing::info!(
                free,
                vsync,
                "swap chain Present (LARP_FG_GRID): free = not under the graphics queue's lock while the swap chain is \
                 on a queue of its own; vsync = at sync interval 1 without the tearing flag"
            );
        }
        (mode, free, vsync)
    })
}

/// Local, `LARP_FG_GRID=...,free`: the swap chain's Present is not made under the graphics
/// queue's lock while the swap chain is on a queue of its own (`crate::presentqueue`).
///
/// Why (the user's session of 2026-12-13 12:28, 3x): our Presents took 2.0-2.2 ms inside the call
/// on average and up to 16.3 ms, each picture that much later than its time. The lock is
/// upstream's (#5673), against a driver crash when Present and the graphics queue's submissions
/// meet on one queue; with the swap chain on its own queue Present is on another queue than the
/// title's submissions, as a compute queue's are, which were never under that lock. How much of
/// the time is the wait for the lock is on the animation line ([`pace_line`]).
pub(crate) fn present_free() -> bool {
    grid_words().1
}

/// Local, `LARP_FG_GRID=...,vsync`: Present at sync interval 1 without the tearing flag, in place
/// of interval 0 with it. Not tried on the card yet: the way to a tear-free picture under G-SYNC
/// is the driver's own Vertical sync setting (the user's), and this is for when that does not take.
pub(crate) fn present_vsync() -> bool {
    grid_words().2
}

/// The wait for the graphics queue's lock at a swap chain Present (`Host::present_swap_chain`),
/// for [`pace_line`]: how many, their sum and the longest, in microseconds.
static PRESENT_LOCK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn present_lock_waited(waited: Duration) {
    let us = waited.as_micros() as u64;
    PRESENT_LOCK[0].fetch_add(1, Relaxed);
    PRESENT_LOCK[1].fetch_add(us, Relaxed);
    PRESENT_LOCK[2].fetch_max(us, Relaxed);
}

/// `LARP_FG_GRID=ab`: whether the grid is on for the frames until the next line ([`grid_line`]).
static GRID_PHASE: AtomicBool = AtomicBool::new(true);

/// Whether trailing frames are timed on the grid now ([`grid_mode`]).
fn grid_pace() -> bool {
    match grid_mode() {
        1 => true,
        2 => GRID_PHASE.load(Relaxed),
        4 => !GRID_PHASE.load(Relaxed),
        _ => false,
    }
}

/// Whether trailing frames are timed by their content now ([`Playout`], [`grid_mode`]).
fn true_pace() -> bool {
    match grid_mode() {
        3 => true,
        4 => GRID_PHASE.load(Relaxed),
        _ => false,
    }
}

/// Local, every build except a diagnostics one (whose report says the same): frame generation's history resets
/// since the last pacing line and why, at info level (`blips.py` reads it). The counters are only read here (the FSR
/// line reads them too), against the values of the line before.
pub(crate) fn reset_line() {
    #[cfg(not(feature = "diagnostics"))]
    {
        static LAST: Mutex<Option<(Instant, [u64; 9])>> = Mutex::new(None);
        let dlss = Generator::Dlss.index();
        let now = Instant::now();
        let cur = [
            GENERATED[dlss].load(Relaxed),
            PRESENTED.load(Relaxed),
            TITLE_FRAMES.load(Relaxed),
            COPIED.load(Relaxed),
            NO_INPUTS.load(Relaxed),
            NO_CAMERA.load(Relaxed),
            STEPPED_ASIDE.load(Relaxed),
            FAILED[dlss].load(Relaxed),
            RESETS.load(Relaxed),
        ];
        let Some((then, prev)) = held(&LAST).replace((now, cur)) else {
            return;
        };
        let d = |i: usize| cur[i].saturating_sub(prev[i]) as f64;
        let seconds = now.duration_since(then).as_secs_f64();
        let title = d(2);
        if seconds <= 0.5 || (generated_each() == 0 && d(8) == 0.0) || title == 0.0 {
            return;
        }
        tracing::info!(
            "frame generation {}: per second {:.1} frames generated by DLSS, {:.1} presented by it, {:.1} of the title's \
             frames; per frame of the title {:.2} input copies, {:.2} presented as they are for no submitted dispatch, \
             {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS (generation, feature or list), {:.2} \
             resets (every build: reset_line)",
            match (running(), generated_each()) {
                (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
                _ => "off".to_owned(),
            },
            d(0) / seconds,
            d(1) / seconds,
            title / seconds,
            d(3) / title,
            d(4) / title,
            d(5) / title,
            d(6) / title,
            d(7) / title,
            d(8) / title,
        );
    }
}

/// At each line of the pictures on screen (`crate::screenpace::line`): with `LARP_FG_GRID=ab`,
/// says which pacing the lines above had and switches for the frames after (what already waits
/// keeps its times).
pub(crate) fn grid_line() {
    pace_line();
    match grid_mode() {
        2 => {
            let was = GRID_PHASE.fetch_xor(true, Relaxed);
            tracing::info!(
                "frame generation grid pacing (LARP_FG_GRID=ab): {} over the lines above, {} from now",
                if was { "on" } else { "off" },
                if was { "off" } else { "on" },
            );
        }
        4 => {
            // Four lines each: the delay of the true pacing settles within the first.
            static LINES: AtomicU64 = AtomicU64::new(0);
            if (LINES.fetch_add(1, Relaxed) + 1) % 4 == 0 {
                let was = GRID_PHASE.fetch_xor(true, Relaxed);
                tracing::info!(
                    "frame generation pacing (LARP_FG_GRID=trueab): {} over the four lines above, {} from now",
                    if was { "true" } else { "the grid" },
                    if was { "the grid" } else { "true" },
                );
            }
        }
        _ => {}
    }
}

/// [`Playout`]'s margin (the least time a frame's first generated picture is made before its
/// time that the delay is held at), the most the delay is lowered in a frame, and the least time
/// between two pictures (a refresh of a 240 Hz screen is 4.17 ms: a picture sooner than that
/// behind the last one tears or waits for the scan to end).
const TRUE_MARGIN: Duration = Duration::from_micros(1500);
const TRUE_STEP: Duration = Duration::from_micros(250);
const TRUE_LEAST: Duration = Duration::from_micros(4500);
/// How many frames [`Playout`] looks back over before it lowers the delay.
const TRUE_FRAMES: usize = 32;
/// The most [`Playout`]'s delay may be: this many quarters of the median frame time.
const TRUE_MOST: u32 = 7;

/// Local, `LARP_FG_GRID=true` ([`grid_mode`]; with `trail`, [`trail_pace`]): the times of a
/// trailing frame's pictures by their content.
///
/// A frame generated between the title's presents at `t0` and `t1` holds pictures of the times
/// `t0 + (t1 - t0) * k / n` (`n` pictures, the title's own the last). A screen that refreshes when
/// a picture comes (G-SYNC) shows motion as it was made only if every picture is shown at its
/// content's time plus one and the same delay: then a long frame's pictures are further apart and
/// a short one's closer, by exactly as much as their content is. The steady paces space a frame's
/// pictures by the median frame time instead: after a long frame the screen first holds the last
/// picture, then shows the long frame's content at the median's speed, faster than it was made
/// (2026-12-13, 3x at 22-24 fps: our Presents 13.8 ms apart at the median, 21 at the 95th
/// percentile, the change from one to the next 4.2 ms at the median and 13 at the 95th).
///
/// The delay has to cover the frame's own time less a share (its first generated picture's
/// content is that much older than the present) and the time the card takes to make the
/// pictures; both change, so it is held at the least that left [`TRUE_MARGIN`] over the last
/// [`TRUE_FRAMES`] frames: raised at once when a frame's first picture is made after its time (all
/// of the frame's pictures and every later one move, a single step on screen), lowered at most
/// [`TRUE_STEP`] a frame, and never over [`TRUE_MOST`] (one and three quarter frame times: the two
/// sets of pictures hold two frames, and the title's frame after the next lets go of what still
/// waits of this one, [`Presenting::catch_up_set`]). A frame over one and a half median frame times
/// (a hitch) raises nothing. A frame whose first picture is made after its time all the same (a
/// hitch, or the delay at its most) is shown from when it is made, its pictures as far apart as
/// their content while its own picture stays within [`TRUE_MOST`] of its present.
///
/// Why one and three quarters (2026-12-13, 23914196's first start, standing at 28 fps with the
/// card as the limit): there the card makes a frame's first picture a whole frame time after its
/// present, so the delay has to be that plus two thirds of a frame time at 3x. At one and a half
/// the delay sat at its most (53.8-59.1 ms) for 20 s, 462 of 576 frames were made after their time
/// and their pictures were pressed together: median 3.7-4.7 ms off, 95th 9-10 (1.4 and 5.2 where
/// the delay had room).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Playout {
    delay: Duration,
    /// How long before its time each of the last frames' first generated picture was made
    /// (negative: after), in microseconds, at the delay as it is now.
    slack: [i64; TRUE_FRAMES],
    filled: usize,
    next: usize,
}

impl Default for Playout {
    fn default() -> Self {
        Playout {
            delay: Duration::ZERO,
            slack: [0; TRUE_FRAMES],
            filled: 0,
            next: 0,
        }
    }
}

/// `later - earlier` in microseconds, negative if `later` is the earlier one.
fn micros_between(earlier: Instant, later: Instant) -> i64 {
    if later >= earlier {
        later.duration_since(earlier).as_micros() as i64
    } else {
        -(earlier.duration_since(later).as_micros() as i64)
    }
}

/// Since the last [`pace_line`]: [`Playout`]'s frames, those whose first picture was made after
/// its time, the raises and their sum in microseconds, and the frames whose pictures were shown
/// closer than their content (a hitch, or the delay at its most).
static PLAYOUT: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// The delay and the least slack of the frames looked back over, in microseconds, as last set.
static PLAYOUT_NOW: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Playout {
    /// The times of the first and the last (the title's own) of a frame's `n` pictures, the
    /// first generated one having been made at `made`, the frame presented by the title at
    /// `present`, `frame` after the one before, the median frame time being `interval`; never
    /// before `not_before`. The pictures between are spread evenly.
    /// Local (`crate::evenshow`): the delay as it is now.
    pub(crate) fn delay(&self) -> Duration {
        self.delay
    }

    pub(crate) fn times(&mut self, made: Instant, present: Instant, frame: Duration, interval: Duration, n: u32, not_before: Instant) -> (Instant, Instant) {
        let n = n.max(1);
        let ordinary = frame <= interval * 3 / 2;
        let span = frame.min(interval * 2) * (n - 1) / n;
        let most = interval * TRUE_MOST / 4;
        let floor = made.max(not_before);
        // Lowered while every frame looked back over left more than twice the margin.
        if self.filled == TRUE_FRAMES {
            let least = self.slack.iter().copied().min().unwrap_or(0);
            let spare = least - 2 * TRUE_MARGIN.as_micros() as i64;
            if spare > 0 {
                let by = (spare / 4).clamp(1, TRUE_STEP.as_micros() as i64).min(self.delay.as_micros() as i64);
                self.delay -= Duration::from_micros(by as u64);
                for s in &mut self.slack {
                    *s -= by;
                }
            }
        }
        let mut kept = present + self.delay;
        let mut first = kept.checked_sub(span).unwrap_or(present);
        let short = -micros_between(floor, first);
        PLAYOUT[0].fetch_add(1, Relaxed);
        if short > 0 {
            PLAYOUT[1].fetch_add(1, Relaxed);
            if ordinary {
                let raise = (Duration::from_micros(short as u64) + TRUE_MARGIN).min(most.saturating_sub(self.delay));
                if !raise.is_zero() {
                    self.delay += raise;
                    kept += raise;
                    first += raise;
                    for s in &mut self.slack {
                        *s += raise.as_micros() as i64;
                    }
                    PLAYOUT[2].fetch_add(1, Relaxed);
                    PLAYOUT[3].fetch_add(raise.as_micros() as u64, Relaxed);
                }
            }
        }
        if ordinary {
            self.slack[self.next] = micros_between(floor, first);
            self.next = (self.next + 1) % TRUE_FRAMES;
            self.filled = (self.filled + 1).min(TRUE_FRAMES);
        }
        let late = first < floor;
        if late {
            // Later by as much as its first picture is, as far as the two sets of pictures allow.
            kept = kept.max((kept + floor.duration_since(first)).min(present + most));
            first = floor;
        }
        let closest = first + TRUE_LEAST * (n - 1);
        if late || kept < closest {
            PLAYOUT[4].fetch_add(1, Relaxed);
        }
        let kept = kept.max(closest);
        PLAYOUT_NOW[0].store(self.delay.as_micros() as u64, Relaxed);
        let least = self.slack[..self.filled].iter().copied().min().unwrap_or(0);
        PLAYOUT_NOW[1].store(least.max(0) as u64, Relaxed);
        (first, kept)
    }
}

#[cfg(test)]
#[test]
fn true_pacing_shows_each_picture_at_its_content_time_plus_one_delay() {
    let ms = Duration::from_millis;
    let start = Instant::now() + Duration::from_secs(10);
    let interval = ms(36);
    let mut playout = Playout::default();
    // Frames of 30, 42 and 36 ms in turn at 3x, the card making each frame's first generated
    // picture 20 ms after its present.
    let frames = [30u64, 42, 36, 30, 42, 36, 30, 42, 36, 30, 42, 36];
    let mut present = start;
    let mut last_shown: Option<(Instant, Instant)> = None;
    let mut delays = Vec::new();
    for (i, &frame) in frames.iter().enumerate() {
        let before = present;
        present += ms(frame);
        let made = present + ms(20);
        let not_before = last_shown.map_or(made, |(at, _)| at + TRUE_LEAST);
        let (first, kept) = playout.times(made, present, ms(frame), interval, 3, not_before);
        assert!(first >= made, "frame {i}: no picture before it is made");
        delays.push(playout.delay);
        let step = (kept - first) / 2;
        for k in 0..3u32 {
            let shown = first + step * k;
            let content = before + ms(frame) * (k + 1) / 3;
            // Once the delay has settled (the longest frame has been seen), the time between two
            // pictures is the time between their content.
            if let Some((last_at, last_content)) = last_shown
                && i >= 3
            {
                let gap = micros_between(last_at, shown);
                let content_gap = micros_between(last_content, content);
                assert!((gap - content_gap).abs() <= 1, "frame {i} picture {k}: {gap} us on screen for {content_gap} us of content");
            }
            last_shown = Some((shown, content));
        }
    }
    // The delay covers the longest frame's two shares and the card's 20 ms, and the margin.
    assert_eq!(*delays.last().unwrap(), ms(28) + ms(20) + TRUE_MARGIN);
    // A hitch raises nothing: its pictures are shown from when they are made.
    let delay = playout.delay;
    present += ms(200);
    let made = present + ms(20);
    let (first, kept) = playout.times(made, present, ms(200), interval, 3, made);
    assert_eq!(playout.delay, delay);
    assert_eq!(first, made);
    assert!(kept >= first + TRUE_LEAST * 2);
    assert!(kept <= present + interval * TRUE_MOST / 4);
}

#[cfg(test)]
#[test]
fn true_pacing_covers_a_card_that_makes_the_pictures_a_frame_after_the_present() {
    let ms = Duration::from_millis;
    let interval = ms(36);
    let mut present = Instant::now() + Duration::from_secs(10);
    let mut playout = Playout::default();
    let mut last: Option<Instant> = None;
    // The card as the limit: a frame's first generated picture made a whole frame after its present.
    for i in 0..8 {
        present += interval;
        let made = present + interval;
        let not_before = last.map_or(made, |at| at + TRUE_LEAST);
        let (first, kept) = playout.times(made, present, interval, interval, 3, not_before);
        assert!(first >= made);
        if i > 0 {
            // The delay holds a frame and two thirds, and the margin: under its most.
            assert_eq!(playout.delay, ms(36) + ms(24) + TRUE_MARGIN);
            assert_eq!(kept.duration_since(first), ms(24), "frame {i}: the pictures as far apart as their content");
            assert_eq!(first.duration_since(last.unwrap()), ms(12));
        }
        last = Some(kept);
    }
    // A card slower than the delay may cover: the pictures from when they are made, the frame's
    // own one no later than the most after its present.
    present += interval;
    let made = present + ms(50);
    let (first, kept) = playout.times(made, present, interval, interval, 3, made);
    assert_eq!(playout.delay, ms(63));
    assert_eq!(first, made);
    assert_eq!(kept, present + ms(63));
}

/// Since the last [`pace_line`], of the pictures shown trailing: the time between two of them at
/// our Presents less the time between their content, in microseconds ([`Presenting::content`]).
static PACE_ERRORS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// At each line of the pictures on screen: how far the time between two pictures at our Presents
/// was from the time between their content (the screen's own times are PresentMon's), the wait for
/// the graphics queue's lock at our Presents, and [`Playout`]'s state. Every pacing has the line, so
/// that two of them can be told apart by it.
fn pace_line() {
    let mut errors = std::mem::take(&mut *held(&PACE_ERRORS));
    let lock = PRESENT_LOCK.each_ref().map(|c| c.swap(0, Relaxed));
    let playout = PLAYOUT.each_ref().map(|c| c.swap(0, Relaxed));
    if errors.len() < 8 {
        return;
    }
    let n = errors.len();
    for e in &mut errors {
        *e = e.abs();
    }
    errors.sort_unstable();
    let at = |q: f64| errors[((n - 1) as f64 * q).round() as usize] as f64 / 1e3;
    tracing::info!(
        "frame generation pacing (animation, {}): over {} pictures, the time between two at our Presents less the time \
         between their content: median {:.1} ms, 95th percentile {:.1}, 99th {:.1}, largest {:.1}; over 2 ms {:.1}%; \
         waits for the graphics queue's lock at our Presents {}: {:.2} ms on average, longest {:.1}; true pacing: \
         {} frames, the delay {:.1} ms, least made {:.1} ms before its time, {} made after it, raised {} times by \
         {:.1} ms in all, {} shown closer than their content",
        if true_pace() {
            "true"
        } else if grid_pace() {
            "the grid"
        } else {
            "steady"
        },
        n,
        at(0.5),
        at(0.95),
        at(0.99),
        at(1.0),
        errors.iter().filter(|&&e| e > 2000).count() as f64 * 100.0 / n as f64,
        lock[0],
        lock[1] as f64 / 1e3 / lock[0].max(1) as f64,
        lock[2] as f64 / 1e3,
        playout[0],
        PLAYOUT_NOW[0].load(Relaxed) as f64 / 1e3,
        PLAYOUT_NOW[1].load(Relaxed) as f64 / 1e3,
        playout[1],
        playout[2],
        playout[3] as f64 / 1e3,
        playout[4],
    );
}

/// [`Grid`]'s least and most margin, and the most its time moves in a frame.
const GRID_LEAST: Duration = Duration::from_millis(1);
const GRID_MOST: Duration = Duration::from_millis(6);
const GRID_STEP: Duration = Duration::from_micros(500);

/// `LARP_FG_GRID` ([`grid_mode`]): when the last trailing frame's first generated picture was made
/// and its time, and how far from a frame time after the one before such pictures are made, on
/// average.
#[derive(Clone, Copy, Debug, Default)]
struct Grid {
    made: Option<Instant>,
    shown: Option<Instant>,
    jitter: Duration,
}

impl Grid {
    /// The time of a trailing frame's first generated picture made at `now`, the title's frame time
    /// being `interval`, never before `not_before`: due a frame time after the last one's; that if
    /// it is no earlier than now, moved at most [`GRID_STEP`] towards the margin after now; now if
    /// it has passed; the margin after now for the first frame or one far from its time.
    fn first(&mut self, now: Instant, interval: Duration, not_before: Instant) -> Instant {
        if let Some(made) = self.made.filter(|&made| now.saturating_duration_since(made) < interval * 2) {
            let expected = made + interval;
            let off = if now > expected { now - expected } else { expected - now };
            self.jitter = (self.jitter * 7 + off.min(interval / 2)) / 8;
        }
        self.made = Some(now);
        let margin = (self.jitter * 2).clamp(GRID_LEAST, GRID_MOST);
        let want = now + margin;
        let at = match self.shown.map(|shown| shown + interval) {
            Some(due) if due + interval < now || due > now + interval => want,
            None => want,
            Some(due) if due < now => now,
            Some(due) if due > want => due - (due - want).min(GRID_STEP),
            Some(due) => due + (want - due).min(GRID_STEP),
        };
        let at = at.max(not_before).max(now);
        self.shown = Some(at);
        at
    }
}

/// `LARP_FG_PACE=trail` with the swap chain on a queue of its own (`crate::presentqueue`): two
/// sets of pictures in turn, so that a frame's pictures can still be shown after the title's next
/// present, while the next frame's are made into the other set; every picture, the first
/// generated one too, is shown by [`pacer`] at a time set when the card has made the frame's
/// first generated one ([`trail_times`]).
///
/// Why: at 3x on this PC a frame's first generated picture is made about 23 ms after the title's
/// present, more than a third of a frame (19 ms at 57 ms frames). With one set, all of a frame's
/// pictures must be shown before the next frame is written into it, so they are squeezed before
/// the next present and the gap behind the title's own picture is a generation's time: 16, 16
/// and 25 ms, or with the old shift 14, 17 and 27. Trailing, the gaps are a third of a frame
/// each, less only the title's own frame-time changes. Costs a second set of pictures on the card
/// (three of the window's size at 3x) and up to a few ms more before the title's own picture is
/// seen; the generated ones are seen when made, as before.
fn trail_pace() -> bool {
    pace_words().2 && crate::presentqueue::active().is_some()
}

/// The time of what waits before its time is set ([`trail_pace`]): far ahead.
const UNSET: Duration = Duration::from_secs(3600);

/// The times of the `n` pictures that wait, a frame's first generated one having just been made
/// at `now`, the last picture having been shown at `last`, the title's frame time being
/// `interval` with `each` generated pictures to a frame ([`trail_pace`]): a step apart, the
/// step a share of the frame time (`interval / (each + 1)`), or less when more than a frame's
/// pictures wait, so that they are all shown by the next frame's first generated picture,
/// expected `interval` from now. The first a step after `last`, or now if that has passed: never
/// before it is made.
fn trail_times(last: Instant, now: Instant, interval: Duration, each: u32, n: usize) -> Vec<Instant> {
    let count = n.max(1) as u32;
    let share = interval / (each.max(1) + 1);
    let next = now + interval;
    let mut step = (next.saturating_duration_since(last) / (count + 1)).clamp(BALANCE_LEAST.min(share), share);
    let mut first = last + step;
    if first < now {
        first = now;
        step = (interval / count).clamp(BALANCE_LEAST.min(share), share);
    }
    (0..n as u32).map(|k| first + step * k).collect()
}

/// `LARP_FG_PACE=steady`: the title's frame time, which the pacer spreads a frame's pictures
/// over, is the median of its last [`STEADY_FRAMES`] ([`steady_interval`]) instead of half the
/// last one and half the estimate before.
///
/// Why: the next frame comes when it comes, and the pacer's miss lands on one gap between
/// pictures: under the estimate (early) the title's own picture is shown at once
/// ([`Presenting::catch_up`]), over it (late) it stays up longer. The median makes the miss
/// smallest on average; half the last frame and half the estimate before follows each long
/// frame into the next (this PC: 41-67 ms frames, the change from one to the next 4 ms median
/// and 25 ms at the 95th percentile).
fn steady_pace() -> bool {
    pace_words().0
}

/// `LARP_FG_PACE=balanced`: once a frame's first generated picture is made ([`pacer`]), the
/// pictures behind it are spread evenly from then to the title's next present expected (less
/// [`BALANCE_MARGIN`]), at most the frame time over the number of pictures apart
/// ([`balanced_times`]).
///
/// Why: the first generated picture reaches the screen a generation's time after the title's
/// present (on this PC about 20 ms, more than a step of 18 ms at 3x), since the card makes it
/// behind the rest of the frame and DLSS 5's pass. The steps behind it were a fixed step each,
/// with the wait for it capped at a step: gaps of about 15.7, 18.3 and 21 ms at 55 ms frames.
/// Spread evenly to the next present they are about 17.5, 17.5 and 20.
fn balanced_pace() -> bool {
    pace_words().1
}

/// How far ahead of the next present expected a balanced frame's last picture is shown.
const BALANCE_MARGIN: Duration = Duration::from_millis(1);

/// The least time between balanced pictures (a frame made late is still shown picture by picture).
const BALANCE_LEAST: Duration = Duration::from_millis(3);

/// The times of the `n` pictures behind a frame's first generated one, which was made at
/// `made`, the title's present having been at `present` and its next expected `interval`
/// after it ([`balanced_pace`]).
fn balanced_times(present: Instant, made: Instant, interval: Duration, n: usize) -> impl Iterator<Item = Instant> {
    let count = n.max(1) as u32;
    let deadline = present + interval.saturating_sub(BALANCE_MARGIN);
    let left = deadline.saturating_duration_since(made);
    let step = (interval / (count + 1)).min(left / count).max(BALANCE_LEAST);
    (1..=n as u32).map(move |k| made + step * k)
}

/// Local, `LARP_FG_HOLD` (off unless set): the most time between two presents of ours while
/// frame generation runs. A picture that would stay up longer is presented again, the gap to the
/// next one split evenly ([`hold_at`]). `on`: [`HOLD_TWO`] at 2x, [`HOLD_MORE`] from 3x up; a
/// number: that many milliseconds (5 to 20).
///
/// Why (2026-12-13, G-SYNC on the user's XG27AQDMES, an OLED with a 48-240 Hz range): with G-SYNC
/// the screen refreshes when a picture comes, and the user saw flicker that stops with G-SYNC off.
/// At 2x of a 22-30 fps frame, 25-28 % of the gaps between our presents were over 20.8 ms
/// (PresentMon, two 20 s captures while driving), under the screen's 48 a second, where
/// the driver shows a picture twice; the gaps crossed that line 25 times a second. Over the user's
/// whole 2x session, 61 % of the 5 s lines had a 95th percentile gap over 20.8 ms; at 3x (the
/// night before) 22 %. Presented again halfway, a gap of 17-25 ms is two of 8.5-12.5 ms: the
/// screen stays well over its floor, so the driver never switches showing twice on and off.
/// Costs a copy of the picture and a Present for each repeat (about 0.9 ms of the pacer thread,
/// under the graphics queue's lock).
fn hold_setting() -> u32 {
    static SETTING: OnceLock<u32> = OnceLock::new();
    *SETTING.get_or_init(|| {
        let value = std::env::var("LARP_FG_HOLD").unwrap_or_default().trim().to_ascii_lowercase();
        let setting = match value.as_str() {
            "" | "0" | "off" => 0,
            "1" | "on" => HOLD_AUTO,
            other => match other.parse::<f64>() {
                Ok(ms) if (5.0..=20.0).contains(&ms) => (ms * 1000.0) as u32,
                _ => {
                    tracing::warn!(value = other, "LARP_FG_HOLD: not off, on or 5 to 20 (ms): off");
                    0
                }
            },
        };
        if setting != 0 {
            tracing::info!(
                setting = value.as_str(),
                two_ms = HOLD_TWO.as_secs_f64() * 1e3,
                more_ms = HOLD_MORE.as_secs_f64() * 1e3,
                least_ms = HOLD_LEAST.as_secs_f64() * 1e3,
                "frame generation screen hold (LARP_FG_HOLD): a picture that would stay up longer than the most time \
                 between our presents is presented again, the gap to the next split evenly (on: two_ms at 2x, \
                 more_ms from 3x up), so a G-SYNC screen never falls under its lowest refresh rate"
            );
        }
        setting
    })
}

/// [`hold_setting`] `on`.
const HOLD_AUTO: u32 = u32::MAX;
/// `LARP_FG_HOLD=on`: the most time between presents at 2x (pictures 15-25 ms apart: each one twice).
const HOLD_TWO: Duration = Duration::from_micros(12_500);
/// `LARP_FG_HOLD=on`: the most from 3x up (pictures 11-15 ms apart: only longer gaps split, under
/// 20.8 ms, a screen's 48 a second).
const HOLD_MORE: Duration = Duration::from_millis(19);
/// The least time between two presents of ours with the hold on: more than one refresh at the
/// screen's fastest (240 a second).
const HOLD_LEAST: Duration = Duration::from_micros(4_500);
/// No repeats once the last picture is this old (a loading screen or a stall: the driver's own then).
const HOLD_STALE: Duration = Duration::from_millis(100);

/// The most time between presents of ours now ([`hold_setting`]); none when off.
fn hold_most() -> Option<Duration> {
    match hold_setting() {
        0 => None,
        HOLD_AUTO => Some(if generated_each() <= 1 { HOLD_TWO } else { HOLD_MORE }),
        us => Some(Duration::from_micros(u64::from(us))),
    }
}

/// When the picture on screen is next presented again ([`hold_setting`]), it having been shown at
/// `real` and our last present (of it or of it again) made at `last`, the next picture due at `next`
/// (its time set) or expected a `step` after `real`, presents at most `most` apart: the gap from
/// `real` to the next picture split in as many even parts as that takes, the first part's end not
/// yet presented, each at least [`HOLD_LEAST`] from our last present and from the next picture.
/// None if the next picture comes first or the one on screen is stale ([`HOLD_STALE`]); `most`
/// after our last present while the next picture, expected by now, is not made.
fn hold_at(now: Instant, real: Instant, last: Instant, next: Option<Instant>, step: Duration, most: Duration) -> Option<Instant> {
    if now.saturating_duration_since(real) > HOLD_STALE {
        return None;
    }
    let next = match next {
        Some(at) => at,
        None if real + step > now + HOLD_LEAST => real + step,
        None => return Some((last + most).max(now)),
    };
    let gap = next.saturating_duration_since(real);
    let parts = gap.as_nanos().div_ceil(most.as_nanos().max(1)).min(16) as u32;
    (1..parts)
        .map(|k| real + gap * k / parts)
        .find(|&at| at >= last + HOLD_LEAST && at.max(now) + HOLD_LEAST <= next)
        .map(|at| at.max(now))
}

/// Local, `LARP_FG_HOLD`: the gaps between presents of ours since the last line (pictures and
/// repeats, in microseconds, in order) and the repeats among them ([`hold_line`]).
static HOLD_GAPS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static HOLD_REPEATS: AtomicU64 = AtomicU64::new(0);

/// A present of ours at `now`, the one before at `before` (`again`: a repeat).
fn hold_note(before: Option<Instant>, now: Instant, again: bool) {
    if hold_setting() == 0 {
        return;
    }
    if again {
        HOLD_REPEATS.fetch_add(1, Relaxed);
    }
    if let Some(before) = before {
        let us = now.saturating_duration_since(before).as_micros();
        if us < 1_000_000 {
            held(&HOLD_GAPS).push(us as u32);
        }
    }
}

/// At each line of the pictures on screen (`crate::screenpace::line`), with `LARP_FG_HOLD` on: our
/// presents since the last line, the repeats among them and the time between them, as the screen
/// sees it.
pub(crate) fn hold_line() {
    if hold_setting() == 0 {
        return;
    }
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    let gaps = std::mem::take(&mut *held(&HOLD_GAPS));
    let repeats = HOLD_REPEATS.swap(0, Relaxed);
    let Some(then) = held(&LAST).replace(now) else { return };
    let seconds = now.duration_since(then).as_secs_f64();
    if gaps.len() < 2 || seconds <= 0.5 {
        return;
    }
    let mut changes: Vec<u32> = gaps.windows(2).map(|w| w[0].abs_diff(w[1])).collect();
    let mut sorted = gaps.clone();
    sorted.sort_unstable();
    changes.sort_unstable();
    let at = |v: &[u32], q: f64| v[((v.len() - 1) as f64 * q).round() as usize] as f64 / 1e3;
    let over = sorted.iter().filter(|&&g| g > 20_833).count();
    tracing::info!(
        "frame generation screen hold (LARP_FG_HOLD, most {:.1} ms now): {:.1} presents of ours a second, {:.1} of \
         them repeats; between presents median {:.1} ms, 95th percentile {:.1}, 99th {:.1}, longest {:.1}; over 20.8 \
         ms (under 48 a second) {} ({:.1} %); change from one to the next: median {:.1} ms, 95th percentile {:.1}",
        hold_most().map_or(0.0, |d| d.as_secs_f64() * 1e3),
        (gaps.len() + 1) as f64 / seconds,
        repeats as f64 / seconds,
        at(&sorted[..], 0.5),
        at(&sorted[..], 0.95),
        at(&sorted[..], 0.99),
        at(&sorted[..], 1.0),
        over,
        over as f64 * 100.0 / sorted.len() as f64,
        at(&changes[..], 0.5),
        at(&changes[..], 0.95),
    );
}

#[cfg(test)]
mod hold_tests {
    use super::*;

    fn ms(v: f64) -> Duration {
        Duration::from_micros((v * 1e3).round() as u64)
    }

    #[test]
    fn a_two_x_gap_is_split_halfway_once() {
        let t = Instant::now();
        // Shown at 0, next due at 17.4: again at 8.7.
        assert_eq!(hold_at(t + ms(1.0), t, t, Some(t + ms(17.4)), ms(17.4), ms(12.5)), Some(t + ms(8.7)));
        // After that repeat, none until the next picture.
        assert_eq!(hold_at(t + ms(9.0), t, t + ms(8.7), Some(t + ms(17.4)), ms(17.4), ms(12.5)), None);
        // A 30 ms gap: three parts.
        assert_eq!(hold_at(t + ms(1.0), t, t, Some(t + ms(30.0)), ms(17.4), ms(12.5)), Some(t + ms(10.0)));
        assert_eq!(hold_at(t + ms(11.0), t, t + ms(10.0), Some(t + ms(30.0)), ms(17.4), ms(12.5)), Some(t + ms(20.0)));
    }

    #[test]
    fn three_x_gaps_under_the_most_are_left_alone() {
        let t = Instant::now();
        assert_eq!(hold_at(t + ms(1.0), t, t, Some(t + ms(13.0)), ms(13.0), ms(19.0)), None);
        assert_eq!(hold_at(t + ms(1.0), t, t, Some(t + ms(25.0)), ms(13.0), ms(19.0)), Some(t + ms(12.5)));
    }

    #[test]
    fn an_unset_next_picture_is_expected_a_step_after() {
        let t = Instant::now();
        assert_eq!(hold_at(t + ms(1.0), t, t, None, ms(17.4), ms(12.5)), Some(t + ms(8.7)));
        // Expected by now and not made: `most` after our last present, or now.
        assert_eq!(hold_at(t + ms(30.0), t, t + ms(21.0), None, ms(17.4), ms(12.5)), Some(t + ms(33.5)));
        assert_eq!(hold_at(t + ms(40.0), t, t + ms(21.0), None, ms(17.4), ms(12.5)), Some(t + ms(40.0)));
    }

    #[test]
    fn never_right_before_the_next_picture_nor_for_a_stale_one() {
        let t = Instant::now();
        // The halfway time passed while the next picture is under HOLD_LEAST away: none.
        assert_eq!(hold_at(t + ms(14.0), t, t, Some(t + ms(17.0)), ms(17.0), ms(12.5)), None);
        // Passed, with room still: now.
        assert_eq!(hold_at(t + ms(10.0), t, t, Some(t + ms(17.0)), ms(17.0), ms(12.5)), Some(t + ms(10.0)));
        assert_eq!(hold_at(t + ms(150.0), t, t + ms(140.0), None, ms(17.0), ms(12.5)), None);
    }
}

/// How many of the title's last frame times the steady estimate looks at.
const STEADY_FRAMES: usize = 12;

/// The share of them the estimate sits at, from the shortest (0.5: the median).
const STEADY_SHARE: f64 = 0.5;

/// The title's last frame times, for [`steady_interval`].
static RECENT_STEPS: Mutex<Recent> = Mutex::new(Recent { steps: [Duration::ZERO; STEADY_FRAMES], len: 0, next: 0 });

struct Recent {
    steps: [Duration; STEADY_FRAMES],
    len: usize,
    next: usize,
}

impl Recent {
    /// Adds `step` and gives the estimate: the step [`STEADY_SHARE`] of the way from the
    /// shortest to the longest of those kept.
    fn add(&mut self, step: Duration) -> Duration {
        self.steps[self.next] = step;
        self.next = (self.next + 1) % STEADY_FRAMES;
        self.len = (self.len + 1).min(STEADY_FRAMES);
        let mut sorted = self.steps;
        let sorted = &mut sorted[..self.len];
        sorted.sort_unstable();
        sorted[((self.len - 1) as f64 * STEADY_SHARE).round() as usize]
    }
}

/// The steady estimate after a frame of `step` ([`steady_pace`]).
fn steady_interval(step: Duration) -> Duration {
    held(&RECENT_STEPS).add(step)
}

/// Whole-millisecond timeout for the event-driven pacer wait, capped at 250 ms.
/// Returns `None` for sub-millisecond remainders (< 1 ms) so we never force a
/// >= 1 ms blocking kernel wait that overshoots the quarter-frame deadline.
fn pacer_wait_ms(remaining: Duration) -> Option<u32> {
    let ms = remaining.as_millis();
    if ms == 0 {
        None
    } else {
        Some(ms.min(250) as u32)
    }
}

/// [`Presenting::let_go_of_anchor`] on its parts: the picture an `anchor`
/// waits for is counted once, as shown `now`; none without an anchor.
fn let_go_of<T>(anchor: &mut Option<T>, meter: &mut ShownMeter, now: Instant) {
    if anchor.take().is_some() {
        meter.shown(Shown::Generated(0), 0, now);
    }
}

/// How [`pacer`] waits, `took` into a wait for the first generated picture
/// capped at `most`.
#[derive(Debug, PartialEq, Eq)]
enum AnchorWait {
    /// On the fence's event `fence` and the wake event `wake`, at most `ms`
    /// milliseconds (on the condvar if the fence cannot be armed).
    Event {
        ms: u32,
        fence: HANDLE,
        wake: HANDLE,
    },
    /// On the fence by polling, until `most` (under a millisecond is left),
    /// and on the wake event `wake`.
    Spin { wake: HANDLE },
    /// On the condvar ([`anchor_poll`]; Windows rounds its timeout up to a
    /// whole millisecond).
    Poll,
}

/// [`AnchorWait`] for a wait `took` into its cap `most`: on the `events`
/// (the fence's and the wake event, where both were made) while the cap is
/// ahead and the midframe pacer times no completions (`observing`), polling
/// the fence for a last fraction of a millisecond, and on the condvar
/// otherwise.
fn anchor_wait(
    took: Duration,
    most: Duration,
    observing: bool,
    events: Option<(HANDLE, HANDLE)>,
) -> AnchorWait {
    let Some((fence, wake)) = events.filter(|_| took < most && !observing) else {
        return AnchorWait::Poll;
    };
    match pacer_wait_ms(most - took) {
        Some(ms) => AnchorWait::Event { ms, fence, wake },
        None => AnchorWait::Spin { wake },
    }
}

/// How long [`pacer`] sleeps before it looks at the first generated picture
/// again when no fence event can wake it: the time left under `most`, at
/// most half a millisecond, and half a millisecond once `most` has passed
/// (a wait armed for the midframe pacer goes on past it).
fn anchor_poll(most: Duration, took: Duration) -> Duration {
    let half_ms = Duration::from_micros(500);
    match most.checked_sub(took) {
        Some(left) if !left.is_zero() => left.min(half_ms),
        _ => half_ms,
    }
}

/// Clamps a measured title frame step before smoothing into `Presenting::interval`.
fn clamp_step(step: Duration) -> Duration {
    step.clamp(Duration::from_millis(4), Duration::from_millis(160))
}

/// Maximum fence-wait / schedule-shift budget for `pacer()`'s anchor.
///
/// `present()` queues `Shown::Kept` at `interval * each / (each + 1)` after the
/// title's present, and `pacer()` adds the anchor shift to every waiting entry.
/// Capping the shift at `interval / (each + 1)` minus a small margin keeps
/// `Kept` strictly ahead of the next title present at 2x, 3x, and 4x.
fn anchor_wait_cap(interval: Duration, each: u32) -> Duration {
    let slot = interval / (each.max(1) + 1);
    let margin = Duration::from_millis(1).min(slot / 4);
    slot.saturating_sub(margin)
}

/// Safety fallback deadline for midframe-paced `Kept(N)` once `Gen(N)` completes
/// on the GPU at `since + took` (`took >= step / 2`).
///
/// While GPU-bound, `graphics_submitted()` normally injects `Kept(N)` earlier at
/// the 50% command-list mark of frame N+1. If the CPU stalls before reaching that
/// mark, holding `Kept(N)` past `Gen_completed + step` (`since + took + step`)
/// cannot improve pacing and only leaves the GPU idle until the stall clears.
fn midframe_safety_deadline(since: Instant, took: Duration, step: Duration) -> Instant {
    since + took + step
}

/// What frame generation showed ([`Presenting::show`]), for a line every 5 s (release builds
/// too): how even the pictures reach the screen with frame generation on, which the title's
/// present times (the host's line) do not say. Kept in [`Presenting`], under the lock both
/// showing paths already hold: no lock of its own.
struct ShownMeter {
    since: Instant,
    last: Option<Instant>,
    /// Microseconds from the picture shown before, ending on a generated picture / on the
    /// title's own. Kept apart: short steps into one kind and long into the other are the
    /// uneven pacing players see (#1479, #607), which one list of all steps hides.
    into_generated: Vec<u32>,
    into_kept: Vec<u32>,
    skipped: u64,
    /// Microseconds from the title's present until the card had made the first generated
    /// picture ([`pacer`]'s anchor), and how many waits for it ended at the cap instead.
    made_after: Vec<u32>,
    capped: u32,
    /// With the card's time summed (`LARP_CARD_TIMES`): where each picture
    /// put into the window ended on the card's clock, and whether it was a
    /// generated one ([`Presenting::land`]). The steps between them are how
    /// evenly the pictures reached the window on the card, which the times
    /// on our side above guess at only (a wait at the cap counts its
    /// picture as shown at the cap).
    on_card: Vec<(u64, bool)>,
}

impl ShownMeter {
    const EVERY: Duration = Duration::from_secs(5);

    fn new() -> Self {
        ShownMeter {
            since: Instant::now(),
            last: None,
            into_generated: Vec::new(),
            into_kept: Vec::new(),
            skipped: 0,
            made_after: Vec::new(),
            capped: 0,
            on_card: Vec::new(),
        }
    }

    /// The list that put `shown` into the window ended at `end` on the
    /// card's clock (the graphics queue's).
    fn on_card(&mut self, shown: Shown, end: u64) {
        self.on_card.push((end, matches!(shown, Shown::Generated(_))));
    }

    /// The steps between the pictures put into the window, on the card's
    /// clock at `hz`: their median, 95th percentile, median into a generated
    /// one and into the title's, and how many were under a quarter of the
    /// average step (two pictures reaching the window almost together; the
    /// median would hide them when every other step is one). None with fewer
    /// than two.
    fn on_card_summary(&mut self, hz: u64) -> Option<String> {
        if self.on_card.len() < 2 || hz == 0 {
            return None;
        }
        let us = |ticks: u64| (u128::from(ticks) * 1_000_000 / u128::from(hz)).min(u128::from(u32::MAX)) as u32;
        let (mut all, mut into_gen, mut into_kept) = (Vec::new(), Vec::new(), Vec::new());
        for pair in self.on_card.windows(2) {
            let ((before, _), (end, generated)) = (pair[0], pair[1]);
            let step = us(end.saturating_sub(before));
            all.push(step);
            if generated { into_gen.push(step) } else { into_kept.push(step) }
        }
        let average = all.iter().map(|&u| f64::from(u)).sum::<f64>() / all.len() as f64;
        let short = all.iter().filter(|&&u| f64::from(u) < average / 4.0).count();
        let median = percentile(&mut all, 0.5);
        Some(format!(
            "; on the card's clock, {} pictures into the window: between them median {median:.1} ms, 95th percentile {:.1}, \
             median into a generated one {:.1} ms, into the title's {:.1} ms, {short} of {} steps under a quarter of the average",
            self.on_card.len(),
            percentile(&mut all, 0.95),
            percentile(&mut into_gen, 0.5),
            percentile(&mut into_kept, 0.5),
            all.len()
        ))
    }

    /// [`pacer`]'s wait for the first generated picture, from the title's present at `since`,
    /// ended after `took`: made, or at the cap. That picture's Present call was made at the
    /// title's present, but it can reach the screen only once made: it is counted as shown
    /// then (at the cap, when the wait gave up), not at its call. Taken at its call instead,
    /// it looks shown right after the title's picture before it, and the title's picture
    /// long after it, however evenly the screen shows them.
    fn anchored(&mut self, made: bool, since: Instant, took: Duration) {
        if made {
            self.made_after.push(took.as_micros().min(u128::from(u32::MAX)) as u32);
        } else {
            self.capped += 1;
        }
        self.shown(Shown::Generated(0), 0, since + took);
    }

    /// One picture shown at `now`, after `skipped` that were late and left out.
    fn shown(&mut self, shown: Shown, skipped: u64, now: Instant) {
        self.skipped += skipped;
        if let Some(before) = self.last.replace(now) {
            // A made time can fall before a late picture counted at its call: no panic, 0.
            let us = now.saturating_duration_since(before).as_micros().min(u128::from(u32::MAX)) as u32;
            match shown {
                Shown::Generated(_) => self.into_generated.push(us),
                Shown::Kept => self.into_kept.push(us),
            }
        }
        if now.duration_since(self.since) >= Self::EVERY {
            if let Some(line) = self.summary(now.duration_since(self.since)) {
                tracing::info!("{line}");
            }
            self.since = now;
            self.into_generated.clear();
            self.into_kept.clear();
            self.skipped = 0;
            self.made_after.clear();
            self.capped = 0;
            // The last one is the first step's start in the next line.
            let last = self.on_card.last().copied();
            self.on_card.clear();
            self.on_card.extend(last);
        }
    }

    /// The line for what was counted over `over`; none when nothing generated was shown.
    fn summary(&mut self, over: Duration) -> Option<String> {
        if self.into_generated.is_empty() {
            return None;
        }
        let (g, k) = (self.into_generated.len(), self.into_kept.len());
        let shown = (g + k) as f64 / over.as_secs_f64().max(1e-3);
        let gen_median = percentile(&mut self.into_generated, 0.5);
        let kept_median = percentile(&mut self.into_kept, 0.5);
        let mut all: Vec<u32> = self.into_generated.iter().chain(&self.into_kept).copied().collect();
        let (median, p95, p99, longest) =
            (percentile(&mut all, 0.5), percentile(&mut all, 0.95), percentile(&mut all, 0.99), percentile(&mut all, 1.0));
        let waits = self.made_after.len() as u32 + self.capped;
        let made = if waits == 0 {
            String::new()
        } else if self.made_after.is_empty() {
            // No wait completed within the cap, so there is no completion to
            // median: reporting the empty percentile's 0 would read as the
            // fastest window instead of the most capped one.
            format!(
                "; no first generated picture was made within the cap: {} of {waits} waits for it ended at the cap, \
                 so there is no completion median",
                self.capped
            )
        } else {
            format!(
                "; the first generated picture made {:.1} ms after the title's present (median of {} completed waits), {} of {waits} waits for it \
                 ended at the cap",
                percentile(&mut self.made_after, 0.5),
                self.made_after.len(),
                self.capped
            )
        };
        let hz = crate::host::host_if_initialized()
            .and_then(|h| h.queue_clock(crate::queues::GRAPHICS))
            .map_or(0, |(_, hz)| hz);
        let card = self.on_card_summary(hz).unwrap_or_default();
        Some(format!(
            "frame generation shown: {shown:.1} pictures/s ({g} generated, {k} the title's, {} late and left out); \
             between shown pictures median {median:.1} ms, 95th percentile {p95:.1}, 99th {p99:.1}, longest {longest:.1}; \
             median into a generated one {gen_median:.1} ms, into the title's {kept_median:.1} ms{made}{card}",
            self.skipped
        ))
    }
}

/// The `share` (0..=1) percentile of `v` in ms, in O(n) (`select_nth_unstable`, no sort);
/// reorders `v`. 0 for none.
fn percentile(v: &mut [u32], share: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let at = ((v.len() - 1) as f64 * share.clamp(0.0, 1.0)).round() as usize;
    f64::from(*v.select_nth_unstable(at).1) / 1e3
}

#[cfg(test)]
#[test]
fn the_card_clock_steps_tell_even_pictures_from_pairs() {
    // 1 MHz card clock: ticks are microseconds.
    let even = |meter: &mut ShownMeter| {
        for i in 0..8u64 {
            meter.on_card(if i % 2 == 0 { Shown::Generated(0) } else { Shown::Kept }, i * 16_000);
        }
    };
    let mut meter = ShownMeter::new();
    even(&mut meter);
    let line = meter.on_card_summary(1_000_000).unwrap();
    assert!(line.contains("median 16.0 ms"), "{line}");
    assert!(line.contains("0 of 7 steps under a quarter of the average"), "{line}");

    // The title's picture 2 ms after the generated one, then 30 ms to the next.
    let mut meter = ShownMeter::new();
    let mut t = 0;
    for i in 0..8u64 {
        let (shown, step) = if i % 2 == 0 { (Shown::Generated(0), 2_000) } else { (Shown::Kept, 30_000) };
        meter.on_card(shown, t);
        t += step;
    }
    let line = meter.on_card_summary(1_000_000).unwrap();
    assert!(line.contains("median into a generated one 30.0 ms, into the title's 2.0 ms"), "{line}");
    assert!(line.contains("4 of 7 steps under a quarter of the average"), "{line}");

    // Fewer than two pictures, or no clock: nothing to say.
    let mut meter = ShownMeter::new();
    meter.on_card(Shown::Kept, 5);
    assert!(meter.on_card_summary(1_000_000).is_none());
    assert!(meter.on_card_summary(0).is_none());
}

#[cfg(test)]
#[test]
fn a_picture_let_go_of_is_counted_once() {
    let t = Instant::now();
    let mut meter = ShownMeter::new();
    meter.shown(Shown::Kept, 0, t);
    let mut anchor = Some((1, t));
    let_go_of(&mut anchor, &mut meter, t + Duration::from_millis(5));
    assert_eq!((anchor, meter.into_generated.len()), (None, 1));
    // No anchor: nothing to count.
    let_go_of(&mut anchor, &mut meter, t + Duration::from_millis(9));
    assert_eq!(meter.into_generated.len(), 1);
}

#[cfg(test)]
#[test]
fn the_anchor_wait_is_on_the_events_only_while_the_cap_is_ahead_and_nothing_is_timed() {
    let ms = Duration::from_millis;
    let us = Duration::from_micros;
    let (fence, wake) = (HANDLE(1 as *mut c_void), HANDLE(2 as *mut c_void));
    let events = Some((fence, wake));
    assert_eq!(
        anchor_wait(ms(1), ms(10), false, events),
        AnchorWait::Event { ms: 9, fence, wake }
    );
    assert_eq!(
        anchor_wait(us(9_500), ms(10), false, events),
        AnchorWait::Spin { wake }
    );
    // Past the cap (a midframe-armed wait), while the midframe pacer times
    // completions, or without events: the condvar.
    assert_eq!(anchor_wait(ms(10), ms(10), false, events), AnchorWait::Poll);
    assert_eq!(anchor_wait(ms(12), ms(10), false, events), AnchorWait::Poll);
    assert_eq!(anchor_wait(ms(1), ms(10), true, events), AnchorWait::Poll);
    assert_eq!(anchor_wait(ms(1), ms(10), false, None), AnchorWait::Poll);
}

#[cfg(test)]
#[test]
fn the_anchor_poll_never_underflows_or_spins() {
    let ms = Duration::from_millis;
    let us = Duration::from_micros;
    assert_eq!(anchor_poll(ms(10), ms(1)), us(500));
    assert_eq!(anchor_poll(ms(10), us(9_800)), us(200));
    // At and past the cap (a midframe-armed wait): a real sleep, no panic.
    assert_eq!(anchor_poll(ms(10), ms(10)), us(500));
    assert_eq!(anchor_poll(ms(10), ms(12)), us(500));
}

#[cfg(test)]
#[test]
fn shown_meter_tells_uneven_pacing_from_even() {
    let t = Instant::now();
    let ms = |n: u64| Duration::from_millis(n);
    // Even 2x at 40 fps shown: 12.5 ms each way.
    let mut even = ShownMeter::new();
    even.since = t;
    let mut at = t;
    for i in 0..40 {
        at += Duration::from_micros(12_500);
        even.shown(if i % 2 == 0 { Shown::Generated(0) } else { Shown::Kept }, 0, at);
    }
    let line = even.summary(ms(500)).unwrap();
    assert!(line.contains("median into a generated one 12.5 ms, into the title's 12.5 ms"), "{line}");
    // The #1479 pattern: the generated picture 2 ms after the title's, then 23 ms to the next.
    let mut uneven = ShownMeter::new();
    uneven.since = t;
    let mut at = t;
    for _ in 0..20 {
        at += ms(23);
        uneven.shown(Shown::Kept, 0, at);
        at += ms(2);
        uneven.shown(Shown::Generated(0), 0, at);
    }
    let line = uneven.summary(ms(500)).unwrap();
    assert!(line.contains("median into a generated one 2.0 ms, into the title's 23.0 ms"), "{line}");
    // What this machine showed (FSR 2x, title frames 30 ms apart): the generated picture's
    // Present call right at the title's present, 1 ms after the title's picture before it, but
    // made 14 ms later. Counted when made, the steps are 15 and 15 ms, not 1 and 29.
    let mut made = ShownMeter::new();
    made.since = t;
    let mut present = t;
    for _ in 0..20 {
        made.anchored(true, present, ms(14));
        made.shown(Shown::Kept, 0, present + ms(29));
        present += ms(30);
    }
    let line = made.summary(ms(600)).unwrap();
    assert!(line.contains("median into a generated one 15.0 ms, into the title's 15.0 ms"), "{line}");
    assert!(line.contains("made 14.0 ms after the title's present (median of 20 completed waits), 0 of 20 waits"), "{line}");
    // Every wait ended at the cap: no completed wait behind a median, so the
    // line says there is none instead of reporting 0.0 ms for it.
    let mut all_capped = ShownMeter::new();
    all_capped.since = t;
    let mut at = t;
    all_capped.shown(Shown::Kept, 0, at);
    for _ in 0..2 {
        all_capped.anchored(false, at, ms(24));
        at += ms(50);
        all_capped.shown(Shown::Kept, 0, at);
    }
    let line = all_capped.summary(ms(100)).unwrap();
    assert!(line.contains("no completion median"), "{line}");
    assert!(line.contains("2 of 2 waits for it ended at the cap"), "{line}");
    assert!(!line.contains("made 0.0 ms"), "{line}");
    // One completion behind the median, one wait at the cap: the line names both counts.
    let mut mixed = ShownMeter::new();
    mixed.since = t;
    mixed.shown(Shown::Kept, 0, t);
    mixed.anchored(true, t, ms(14));
    mixed.anchored(false, t + ms(50), ms(24));
    mixed.shown(Shown::Kept, 0, t + ms(100));
    let line = mixed.summary(ms(100)).unwrap();
    assert!(line.contains("made 14.0 ms after the title's present (median of 1 completed waits), 1 of 2 waits"), "{line}");
    // Nothing generated: no line.
    let mut off = ShownMeter::new();
    off.shown(Shown::Kept, 0, t + ms(16));
    off.shown(Shown::Kept, 0, t + ms(33));
    assert!(off.summary(ms(33)).is_none());
    // Percentiles without sorting.
    let mut v = vec![5000, 1000, 3000, 2000, 4000];
    assert_eq!(percentile(&mut v, 0.0), 1.0);
    assert_eq!(percentile(&mut v, 0.5), 3.0);
    assert_eq!(percentile(&mut v, 1.0), 5.0);
}

/// The thread that shows the pictures that wait, each at its time.
fn pacer() {
    crate::host::frame_thread();
    let Some(host) = crate::host::host() else { return };
    // SAFETY: per-thread auto-reset event for fence completion waits.
    let fence_event = unsafe { CreateEventW(None, false, false, None) }.ok();
    let wake_event = pacer_wake_event();
    let mut presenting = held(&PRESENTING);
    loop {
        if let Some(p) = presenting.as_mut() {
            p.land();
            if midframe_on(host) {
                p.mid.drain_completed(&p.fence);
            }
        }
        // A trailing frame not yet made: what waits before it keeps its times, and this is looked
        // at again when our fence reaches it (`trail_wait`: its value and the wait's cap), or in
        // half a millisecond where no event serves.
        let mut look_again = false;
        let mut trail_wait: Option<(u64, Instant)> = None;
        // The first generated picture not yet made: once the card has made
        // it, the pictures that wait move by the time that took, so that
        // each follows the one before by a whole step. Waits via GPU fence
        // completion event (falling back to 500 us wait only if unavailable);
        // waited for and shifted by at most `anchor_wait_cap`
        // (`interval / (each + 1) - margin`), so the title's own picture
        // (`Kept`, queued at `interval * each / (each + 1)`) always stays
        // strictly ahead of its next present across 2x, 3x, and 4x.
        // From 4x up, `anchor_deadlines` keeps `Kept` at its own time
        // and fits the generated pictures before it.
        if let Some(p) = presenting.as_mut()
            && let Some((value, since, on_present_queue)) = p.anchor
        {
            let made = if on_present_queue {
                crate::presentqueue::completed() >= value
            } else {
                // SAFETY: our fence.
                (unsafe { p.fence.GetCompletedValue() }) >= value
            };
            let took = since.elapsed();
            let each = (p.waiting.len() as u32).max(generated_each()).max(1);
            // Balanced: waited for up to the next present expected, then spread to it. Trailing:
            // up to a frame (its shows wait on the card for it after that).
            let most = if p.trail {
                // (`follow`: the title's present waits for it that much longer, and sets the times then.)
                if follow_pace() { p.interval + FOLLOW_MOST } else { p.interval }
            } else if balanced_pace() {
                p.interval.saturating_sub(BALANCE_MARGIN)
            } else {
                anchor_wait_cap(p.interval, each)
            };
            let mid_armed = midframe_on(host) && MIDFRAME_TARGET.load(Acquire) != 0;
            if made || (!mid_armed && took >= most) {
                p.anchor = None;
                if !p.trail {
                    p.meter.anchored(made, since, took);
                }
                if mid_armed {
                    let step = p.interval / (each + 1);
                    if took < step / 2 {
                        // Shallow GPU queue (CPU-bound / capped / menu): let the CPU timer pace it.
                        MIDFRAME_TARGET.store(0, Release);
                        for (at, _, _) in p.waiting.iter_mut() {
                            *at += took;
                        }
                    } else {
                        // Deep GPU queue (GPU-bound): keep midframe injection armed (upstream #5629).
                        let safety = midframe_safety_deadline(since, took, step);
                        for (at, _, _) in p.waiting.iter_mut() {
                            *at = safety;
                        }
                    }
                } else if p.trail {
                    p.retime_trailing(Instant::now());
                } else if balanced_pace() {
                    let times = balanced_times(since, Instant::now(), p.interval, p.waiting.len());
                    for ((at, _, _), time) in p.waiting.iter_mut().zip(times) {
                        *at = time;
                    }
                } else {
                    anchor_deadlines(&mut p.waiting, since, took.min(most));
                }
            } else if p.trail {
                look_again = true;
                if !on_present_queue {
                    trail_wait = Some((value, since + most));
                }
            } else {
                // Not on the events while the midframe pacer times completions
                // it observes (`Midframe::drain_completed`, at the top of this
                // loop): it looks at every condvar timeout then.
                let observing = midframe_on(host) && !p.mid.observe.is_empty();
                // Local: a picture presented on the swap chain's own queue (`crate::presentqueue`) is made
                // on that queue's fence, not ours: no event of our fence for it, looked at by time.
                let events = if on_present_queue { None } else { fence_event.zip(wake_event) };
                match anchor_wait(took, most, observing, events) {
                    AnchorWait::Event {
                        ms: wait_ms,
                        fence: fe,
                        wake: we,
                    } => {
                        let fence = p.fence.clone();
                        // SAFETY: live fence and event handles; reset any stale signal and drop lock before blocking.
                        let armed = unsafe {
                            let _ = ResetEvent(fe);
                            fence.SetEventOnCompletion(value, fe)
                        }
                        .is_ok();
                        if armed {
                            drop(presenting);
                            let handles = [fe, we];
                            // SAFETY: valid event handles with finite wait.
                            unsafe { WaitForMultipleObjects(&handles, false, wait_ms) };
                            presenting = held(&PRESENTING);
                        } else {
                            presenting = WAITING
                                .wait_timeout(presenting, anchor_poll(most, took))
                                .unwrap_or_else(|e| e.into_inner())
                                .0;
                        }
                    }
                    AnchorWait::Spin { wake: we } => {
                        // Sub-millisecond remainder (< 1 ms): avoid forcing a >= 1 ms blocking wait
                        // past `most`; poll with a zero-timeout wake check + bounded cooperative yield.
                        let fence = p.fence.clone();
                        let deadline = since + most;
                        drop(presenting);
                        while Instant::now() < deadline {
                            // SAFETY: our fence and live wake event handle; 0 ms timeout never blocks.
                            if unsafe { fence.GetCompletedValue() } >= value
                                || unsafe { WaitForSingleObject(we, 0) } == WAIT_OBJECT_0
                            {
                                break;
                            }
                            std::thread::yield_now();
                        }
                        presenting = held(&PRESENTING);
                    }
                    AnchorWait::Poll => {
                        presenting = WAITING
                            .wait_timeout(presenting, anchor_poll(most, took))
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                    }
                }
                continue;
            }
        }
        let due = presenting.as_ref().and_then(|p| p.waiting.front().map(|(at, _, _)| *at));
        // Local, `LARP_FG_HOLD` ([`hold_setting`]): a picture no sooner than `HOLD_LEAST` after our
        // last present, and the picture on screen presented again when that is due first.
        let now = Instant::now();
        let held_back = presenting.as_ref().filter(|_| hold_most().is_some()).and_then(|p| p.last_present_at);
        let due = due.map(|at| held_back.map_or(at, |last| at.max(last + HOLD_LEAST)));
        let due = match (due, presenting.as_ref().and_then(|p| p.hold_due(now))) {
            (Some(at), Some(again)) => Some(at.min(again)),
            (at, again) => at.or(again),
        };
        let half = Duration::from_micros(500);
        let observing = midframe_on(host) && presenting.as_ref().is_some_and(|p| !p.mid.observe.is_empty());
        // Trailing, the frame not yet made (as upstream's own wait above, c3af160e): on our fence's
        // event for it and on the wake event, until what waits before it is due or the wait's cap,
        // in whole milliseconds, where this looked every half millisecond; a rest under a
        // millisecond is waited by time below, as before.
        if let Some((value, cap)) = trail_wait
            && !observing
            && let Some((fe, we)) = fence_event.zip(wake_event)
            && let Some(p) = presenting.as_ref()
        {
            let until = due.map_or(cap, |at| at.min(cap));
            if let Some(ms) = pacer_wait_ms(until.saturating_duration_since(Instant::now())) {
                let fence = p.fence.clone();
                // SAFETY: live fence and event handles; a stale signal is reset before arming.
                let armed = unsafe {
                    let _ = ResetEvent(fe);
                    fence.SetEventOnCompletion(value, fe)
                }
                .is_ok();
                if armed {
                    drop(presenting);
                    // SAFETY: valid event handles with a finite wait.
                    unsafe { WaitForMultipleObjects(&[fe, we], false, ms) };
                    presenting = held(&PRESENTING);
                    continue;
                }
            }
        }
        presenting = match due {
            None if look_again || observing => WAITING.wait_timeout(presenting, half).unwrap_or_else(|e| e.into_inner()).0,
            None => WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner()),
            Some(at) => {
                let now = Instant::now();
                if at > now {
                    let wait = if look_again || observing { (at - now).min(half) } else { at - now };
                    WAITING.wait_timeout(presenting, wait).unwrap_or_else(|e| e.into_inner()).0
                } else {
                    if let Some(p) = presenting.as_mut()
                        && held_back.is_none_or(|last| last + HOLD_LEAST <= now)
                        && let Some((shown, set, skipped)) = take_due(&mut p.waiting, now)
                    {
                        if skipped != 0 { DROPPED.fetch_add(skipped, Relaxed); }
                        let _zone = larp_tracy::zone!("frame generation: show a waiting picture");
                        let before = p.sent;
                        p.meter.skipped += skipped;
                        p.show(host, shown, set, None);
                        if midframe_on(host) {
                            MIDFRAME_TARGET.store(0, Release);
                            if p.sent > before {
                                p.mid.push_observe(p.sent, false, false);
                            }
                        }
                    } else if let Some(p) = presenting.as_mut()
                        && p.hold_due(now).is_some_and(|at| at <= now)
                    {
                        let _zone = larp_tracy::zone!("frame generation: show the picture on screen again");
                        p.show_again(host);
                    }
                    presenting
                }
            }
        };
    }
}

/// Logs a 10 s FSR frame-generation heartbeat without clearing `diagnostics` counters.
fn log_fsr_status(proxy: bool, over_planes: usize, ui_separate: bool, swap_chain: &IDXGISwapChain3) {
    // `(at, proxy, title, generated, presented, dxgi_presents, late, dropped, no_inputs, no_camera, failed)`.
    static LAST: Mutex<Option<(Instant, bool, [u64; 8], Option<u32>)>> = Mutex::new(None);
    let mut slot = held(&LAST);
    let now = Instant::now();
    if slot.as_ref().is_some_and(|s| s.1 == proxy && now.duration_since(s.0) < Duration::from_secs(10)) {
        return;
    }
    let idx = Generator::Fsr.index();
    let (proxy_gen, proxy_fail) = crate::fsrfg::proxy_stats();
    let cur = [
        TITLE_FRAMES.load(Relaxed),
        if proxy { proxy_gen } else { GENERATED[idx].load(Relaxed) },
        PRESENTED.load(Relaxed),
        LATE.load(Relaxed),
        DROPPED.load(Relaxed),
        NO_INPUTS.load(Relaxed),
        NO_CAMERA.load(Relaxed),
        FAILED[idx].load(Relaxed).saturating_add(proxy_fail),
    ];
    // SAFETY: live swap chain under the presenter lock.
    let dxgi = unsafe { swap_chain.GetLastPresentCount() }.ok();
    if let Some((t0, was_proxy, prev, prev_dxgi)) = slot.replace((now, proxy, cur, dxgi))
        && was_proxy == proxy
    {
        let secs = now.duration_since(t0).as_secs_f64();
        if secs <= 0.5 {
            return;
        }
        let d = |i: usize| cur[i].saturating_sub(prev[i]);
        let pres_d = match (proxy, dxgi, prev_dxgi) {
            (true, Some(c), Some(p)) if c.wrapping_sub(p) <= i32::MAX as u32 => u64::from(c.wrapping_sub(p)),
            _ => d(2),
        };
        tracing::info!(
            mode = if proxy { "proxy" } else { "pacer" }, over_planes, ui_separate,
            title_fps = format_args!("{:.1}", d(0) as f64 / secs),
            generated_fps = format_args!("{:.1}", d(1) as f64 / secs),
            presented_fps = format_args!("{:.1}", pres_d as f64 / secs),
            late = d(3), dropped = d(4), no_inputs = d(5), no_camera = d(6), failed = d(7),
            "FSR frame generation: running"
        );
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr, mvfg, ditto] = Generator::ALL.map(|g| g.index());
    for (name, index) in [("MVFG", mvfg), ("DittoSR", ditto)] {
        tracing::debug!(
            "  frame generation by {name}: per second {:.1} frames generated; per frame of the title {:.2} failed; \
             since the start {} contexts made",
            per_second(take(&GENERATED[index])),
            take(&FAILED[index]) / frames,
            FEATURES[index].load(Relaxed),
        );
    }
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} DLSS features and {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES[dlss].load(Relaxed),
        FEATURES[fsr].load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}


/// The frames asked to be generated to each of the title's (0 off, up to
/// five), as asked, whether or not a generator can make them: Streamline's
/// frame generation (`crate::slfg`) says itself what the card gives, and
/// the swap chain's back buffers count frame generation that is asked for.
pub(crate) fn asked_count() -> u32 {
    asked()
}

/// A frame's inputs for Streamline's frame generation: the copies of its
/// depth and motion vectors and what its constants are made of.
pub(crate) struct ForStreamline {
    pub depth: ID3D12Resource,
    pub vectors: ID3D12Resource,
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    projection: StreamlineProjection,
    /// The title's camera of the frame and of the frame before it, when the
    /// viewport record is the camera of the dispatch (#3838).
    camera: Option<StreamlineCamera>,
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    reset: bool,
    depth_inverted: bool,
    vectors_jittered: bool,
    /// Held until a later present (the copies the tags name).
    pub keep: Box<dyn std::any::Any + Send>,
}

/// The title's camera of a frame given to Streamline, and of the frame given
/// before it (`None`: none was, or that one had no camera).
#[derive(Clone, Copy)]
struct StreamlineCamera {
    view: View,
    earlier: Option<View>,
}

/// The camera of the last frame given to Streamline: `None` when the present
/// before had no usable frame, `Some(None)` when its frame had no camera.
static SL_EARLIER: Mutex<Option<Option<View>>> = Mutex::new(None);

/// `LARP_SLFG_NO_CAMERA=1`: Streamline's frame generation is given identity
/// clip-to-clip transforms and a camera at the origin, as from #590 to
/// v1.3.0-rc.1, whatever the title's camera is.
fn streamline_without_camera() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::switch::on("LARP_SLFG_NO_CAMERA");
        if on {
            tracing::info!("Streamline: the title's camera is not given to frame generation (LARP_SLFG_NO_CAMERA)");
        }
        on
    })
}

/// The camera to give Streamline for a frame whose view is `now`, after a
/// frame whose camera was `previous` (see [`SL_EARLIER`]); and whether the
/// history must start anew: the first frame, or a change between the title's
/// camera and none.
fn streamline_camera(previous: Option<Option<View>>, now: Option<View>) -> (Option<StreamlineCamera>, bool) {
    let anew = previous.map(|earlier| earlier.is_some()) != Some(now.is_some());
    (now.map(|view| StreamlineCamera { view, earlier: previous.flatten() }), anew)
}

/// The camera part of Streamline's constants: the projection and its
/// inverse, the two clip-to-clip transforms, the camera in the world, and
/// near, far, field of view and aspect.
struct StreamlineCameraConstants {
    to_clip: [[f32; 4]; 4],
    from_clip: [[f32; 4]; 4],
    clip_to_prev_clip: [[f32; 4]; 4],
    prev_clip_to_clip: [[f32; 4]; 4],
    /// Right, up, forward and position.
    axes: [[f32; 3]; 4],
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

const IDENTITY: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

impl StreamlineCameraConstants {
    /// With the title's camera: its projection and place in the world, and
    /// the transforms between its clip space and the earlier frame's, as
    /// larp's own DLSS frame generation gives NGX (`evaluate`). The title's
    /// vectors include the camera's motion; DLSS-G still reprojects depth
    /// with these, and with identities here every moving camera made what
    /// stands still on screen (a driven car) flicker (#3838). Without a
    /// camera, or without an earlier one: the dispatch's projection and
    /// identities.
    fn of(camera: Option<&StreamlineCamera>, projection: &StreamlineProjection) -> Self {
        let fallback = Self {
            to_clip: projection.to_clip,
            from_clip: projection.from_clip,
            clip_to_prev_clip: IDENTITY,
            prev_clip_to_clip: IDENTITY,
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 0.0]],
            near: projection.near,
            far: projection.far,
            fov: projection.fov,
            aspect: projection.aspect,
        };
        let Some(camera) = camera else { return fallback };
        let view = &camera.view;
        let earlier = camera.earlier.as_ref().unwrap_or(view);
        let with_camera = Self {
            to_clip: single(&view.to_clip),
            from_clip: single(&view.from_clip),
            clip_to_prev_clip: single(&view.clip_to_clip_of(earlier)),
            prev_clip_to_clip: single(&earlier.clip_to_clip_of(view)),
            axes: view.axes(),
            near: view.near,
            far: view.far,
            fov: view.fov,
            aspect: view.aspect,
        };
        let finite = [with_camera.to_clip, with_camera.from_clip, with_camera.clip_to_prev_clip, with_camera.prev_clip_to_clip]
            .iter()
            .flatten()
            .flatten()
            .chain(with_camera.axes.iter().flatten())
            .all(|v| v.is_finite());
        if finite { with_camera } else { fallback }
    }
}

struct StreamlineProjection {
    to_clip: [[f32; 4]; 4],
    from_clip: [[f32; 4]; 4],
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

impl StreamlineProjection {
    fn new(planes: [f32; 2], fov: f32, render: [u32; 2], depth_inverted: bool) -> Option<Self> {
        const FAR_LIMIT: f32 = 1e30;
        // The title can list the two planes in reverse order. Keep the
        // far-plane constant finite when the projection extends to infinity.
        let near = planes[0].min(planes[1]);
        let far = planes[0].max(planes[1]);
        if planes.iter().any(|plane| plane.is_nan())
            || !(0.0 < near && near < far.min(FAR_LIMIT) && 0.01 < fov && fov < 3.1)
            || render.contains(&0)
        {
            return None;
        }
        // Left-handed perspective in Streamline's row-vector layout.
        // Keep intermediate calculations in f64 for close or large planes.
        let aspect = f64::from(render[0]) / f64::from(render[1]);
        let y = 1.0 / (f64::from(fov) * 0.5).tan();
        let x = y / aspect;
        let (n, f) = (f64::from(near), f64::from(far));
        let (a, b) = match (far >= FAR_LIMIT, depth_inverted) {
            (false, false) => (f / (f - n), -n * f / (f - n)),
            (false, true) => (-n / (f - n), n * f / (f - n)),
            (true, false) => (1.0, -n),
            (true, true) => (0.0, n),
        };
        let to_clip = single(&[[x, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, a, 1.0], [0.0, 0.0, b, 0.0]]);
        let from_clip = single(&[[1.0 / x, 0.0, 0.0, 0.0], [0.0, 1.0 / y, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, 1.0, -a / b]]);
        if !to_clip.iter().chain(&from_clip).flatten().all(|v| v.is_finite()) {
            return None;
        }
        Some(Self { to_clip, from_clip, near, far: far.min(FAR_LIMIT), fov, aspect: aspect as f32 })
    }
}

#[cfg(test)]
#[test]
fn streamline_projection_maps_depth_and_inverts_clip_space() {
    let near = 0.2;
    for far in [900.0, f32::INFINITY, f32::MAX] {
        for inverted in [false, true] {
            let planes = if inverted { [far, near] } else { [near, far] };
            let projection = StreamlineProjection::new(planes, 1.0, [2560, 1080], inverted).unwrap();
            let m = projection.to_clip;
            let depth = |z: f32| m[2][2] + m[3][2] / z;
            let near_depth = if inverted { 1.0 } else { 0.0 };
            assert!((depth(near) - near_depth).abs() < 1e-6);
            assert!((depth(far) - (1.0 - near_depth)).abs() < 1e-6);
            assert!((m[1][1] / m[0][0] - 2560.0 / 1080.0).abs() < 1e-6);
            assert!(projection.far.is_finite());

            let to_double = |m: [[f32; 4]; 4]| m.map(|row| row.map(f64::from));
            let round_trip = mul(&to_double(m), &to_double(projection.from_clip));
            for (i, row) in round_trip.iter().enumerate() {
                for (j, value) in row.iter().enumerate() {
                    assert!((value - f64::from(i == j)).abs() < 1e-6);
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn streamline_projection_rejects_invalid_inputs() {
    for planes in [[f32::NAN, 20.0], [1.0, f32::NAN], [1.0, 1.0], [0.0, 20.0], [f32::INFINITY; 2]] {
        assert!(StreamlineProjection::new(planes, 1.0, [1280, 720], true).is_none());
    }
    assert!(StreamlineProjection::new([1.0, 20.0], f32::INFINITY, [1280, 720], true).is_none());
    assert!(StreamlineProjection::new([1.0, 20.0], 1.0, [0, 720], true).is_none());
}

/// Why a submitted frame is not given to Streamline ([`for_streamline`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamlineRejected {
    /// The render or motion-vector size is 0 or beyond our copy of the texture.
    Size = 0,
    /// A jitter or motion-vector scale that is not finite.
    NotFinite = 1,
    /// Planes or a field of view no projection is made of.
    Projection = 2,
}

impl StreamlineRejected {
    fn name(self) -> &'static str {
        match self {
            Self::Size => "the render or motion-vector size is 0 or beyond the depth or motion-vector copy",
            Self::NotFinite => "a jitter or motion-vector scale is not finite",
            Self::Projection => "no projection from the dispatch's planes and field of view",
        }
    }
}

/// The checks of [`for_streamline`], in their original order.
fn streamline_rejection(
    render: [u32; 2],
    vectors_size: [u32; 2],
    made_for: [(u64, u32, i32); 2],
    mut scales: impl Iterator<Item = f32>,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
) -> Result<StreamlineProjection, StreamlineRejected> {
    if !input_sizes_fit(render, vectors_size, made_for) {
        return Err(StreamlineRejected::Size);
    }
    if !scales.all(f32::is_finite) {
        return Err(StreamlineRejected::NotFinite);
    }
    StreamlineProjection::new(planes, fov, render, depth_inverted)
        .ok_or(StreamlineRejected::Projection)
}

#[cfg(test)]
#[test]
fn streamline_rejections_are_named_in_check_order() {
    let copies = [(1920, 1080, 0), (1920, 1080, 0)];
    let ok = |s: [f32; 4]| s.into_iter();
    let rejection = |render, vectors, scales: [f32; 4], planes| {
        streamline_rejection(render, vectors, copies, ok(scales), planes, 1.0, true).err()
    };
    let fine = [0.25, -0.25, 1.0, 1.0];
    assert_eq!(rejection([1920, 1080], [1920, 1080], fine, [0.1, 1000.0]), None);
    assert_eq!(
        rejection([0, 1080], [1920, 1080], fine, [0.1, 1000.0]),
        Some(StreamlineRejected::Size)
    );
    assert_eq!(
        rejection([1920, 1080], [1920, 1200], fine, [0.1, 1000.0]),
        Some(StreamlineRejected::Size)
    );
    assert_eq!(
        rejection([2560, 1440], [1920, 1080], fine, [0.1, 1000.0]),
        Some(StreamlineRejected::Size)
    );
    assert_eq!(
        rejection([1920, 1080], [1920, 1080], [f32::NAN, 0.0, 1.0, 1.0], [0.1, 1000.0]),
        Some(StreamlineRejected::NotFinite)
    );
    assert_eq!(
        rejection([1920, 1080], [1920, 1080], fine, [0.0, 1000.0]),
        Some(StreamlineRejected::Projection)
    );
    // A size problem is named before a non-finite scale, as in the original checks.
    assert_eq!(
        rejection([0, 0], [1920, 1080], [f32::NAN; 4], [0.1, 1000.0]),
        Some(StreamlineRejected::Size)
    );
}

/// The inputs of the frame last submitted, taken (each frame's once), for
/// Streamline's frame generation. Consume the frame even with generation off.
pub(crate) fn for_streamline(enabled: bool) -> Option<ForStreamline> {
    take_streamline_frame(enabled, &SUBMITTED, &SL_EARLIER, streamline_frame)
}

/// Take this present's submission once, even if it cannot be tagged.
pub(super) fn take_streamline_frame<I, C, F>(
    enabled: bool,
    submitted: &Mutex<Option<I>>,
    earlier: &Mutex<Option<C>>,
    make_frame: impl FnOnce(I) -> Option<F>,
) -> Option<F> {
    let inputs = held(submitted).take();
    let frame = inputs.filter(|_| enabled).and_then(make_frame);
    if frame.is_none() {
        // No frame given: the next one has no earlier camera.
        *held(earlier) = None;
    }
    frame
}

fn streamline_frame(inputs: Inputs) -> Option<ForStreamline> {
    let projection = match streamline_rejection(
        inputs.render,
        inputs.vectors_size,
        inputs.copies.made_for,
        inputs.jitter.iter().chain(&inputs.vectors_scale).copied(),
        inputs.planes,
        inputs.fov,
        inputs.depth_inverted,
    ) {
        Ok(projection) => projection,
        Err(why) => {
            // A frame not given to Streamline leaves frame generation off, and nothing
            // else in play.log says why (#3280).
            // Each reason is counted; log the first and every 1000th occurrence.
            static REJECTED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
            let count = REJECTED[why as usize].fetch_add(1, Relaxed) + 1;
            if count % 1000 == 1 {
                tracing::warn!(
                    count,
                    render = ?inputs.render,
                    motion_vectors = ?inputs.vectors_size,
                    copies = ?inputs.copies.made_for.map(|(w, h, _)| [w, u64::from(h)]),
                    jitter = ?inputs.jitter,
                    vectors_scale = ?inputs.vectors_scale,
                    planes = ?inputs.planes,
                    fov = inputs.fov,
                    "Streamline: a frame not given to frame generation: {}",
                    why.name()
                );
            }
            if why == StreamlineRejected::Projection {
                NO_CAMERA.fetch_add(1, Relaxed);
            }
            return None;
        }
    };
    let view = if streamline_without_camera() { None } else { inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) };
    let (camera, anew) = streamline_camera(held(&SL_EARLIER).replace(view), view);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    Some(ForStreamline {
        depth: inputs.copies.depth.clone(),
        vectors: inputs.copies.vectors.clone(),
        render: inputs.render,
        vectors_size: inputs.vectors_size,
        projection,
        camera,
        jitter: inputs.jitter,
        vectors_scale: inputs.vectors_scale,
        reset: inputs.reset || anew,
        depth_inverted: inputs.depth_inverted,
        vectors_jittered: inputs.vectors_jittered,
        keep: Box::new(inputs.copies.clone()),
    })
}

impl ForStreamline {
    /// Whether the frame's constants are of the title's camera (else of the
    /// dispatch's projection alone, with identity clip-to-clip transforms).
    pub(crate) fn has_camera(&self) -> bool {
        self.camera.is_some()
    }

    /// Streamline's common constants of the frame. The title's vectors
    /// include the camera's motion (`camera_motion_included`); the camera
    /// itself is the title's when there is one ([`StreamlineCameraConstants::of`]).
    pub(crate) fn constants(&self, reset_history: bool) -> crate::slfg::abi::Constants {
        use crate::slfg::abi;
        let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
        let camera = StreamlineCameraConstants::of(self.camera.as_ref(), &self.projection);
        let [right, up, forward, at] = camera.axes;
        abi::Constants {
            base: abi::BaseStructure::new(abi::CONSTANTS, 2),
            camera_view_to_clip: camera.to_clip,
            clip_to_camera_view: camera.from_clip,
            clip_to_lens_clip: IDENTITY,
            clip_to_prev_clip: camera.clip_to_prev_clip,
            prev_clip_to_clip: camera.prev_clip_to_clip,
            jitter_offset: self.jitter,
            mvec_scale: [0, 1].map(|i| scale(self.vectors_scale[i]) / self.vectors_size[i] as f32),
            camera_pinhole_offset: [0.0, 0.0],
            camera_pos: at,
            camera_up: up,
            camera_right: right,
            camera_fwd: forward,
            camera_near: camera.near,
            camera_far: camera.far,
            camera_fov: camera.fov,
            camera_aspect_ratio: camera.aspect,
            motion_vectors_invalid_value: 0.0,
            depth_inverted: abi::boolean(self.depth_inverted),
            camera_motion_included: abi::TRUE,
            motion_vectors_3d: abi::FALSE,
            reset: abi::boolean(self.reset || reset_history),
            orthographic_projection: abi::FALSE,
            motion_vectors_dilated: abi::FALSE,
            motion_vectors_jittered: abi::boolean(self.vectors_jittered),
            min_relative_linear_depth_object_separation: 40.0,
        }
    }
}

#[cfg(test)]
mod pacer_wait_tests {
    use super::*;

    #[test]
    fn sub_ms_remainder_does_not_round_up_to_one_ms() {
        assert_eq!(pacer_wait_ms(Duration::ZERO), None);
        assert_eq!(pacer_wait_ms(Duration::from_micros(1)), None);
        assert_eq!(pacer_wait_ms(Duration::from_micros(999)), None);
        assert_eq!(pacer_wait_ms(Duration::from_millis(1)), Some(1));
        assert_eq!(pacer_wait_ms(Duration::from_micros(15_900)), Some(15));
        assert_eq!(pacer_wait_ms(Duration::from_millis(500)), Some(250));
    }
}

#[cfg(test)]
mod streamline_camera_tests {
    use super::{Camera, IDENTITY, StreamlineCameraConstants, StreamlineProjection, View, streamline_camera};

    const NEAR: f32 = 0.2;
    const FAR: f32 = 900.0;
    const FOV_DEGREES: f32 = 60.0;

    /// A camera at `at`, turned by `yaw` radians about its up axis; the
    /// dispatch's depth inverted (its two planes swapped), as the title's.
    fn view(at: [f32; 3], yaw: f32) -> View {
        let (s, c) = yaw.sin_cos();
        let camera = Camera {
            matrix: [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [at[0], at[1], at[2], 1.0]],
            near: NEAR,
            far: FAR,
            fov_degrees: FOV_DEGREES,
            aspect: 16.0 / 9.0,
        };
        View::of_dispatch(&camera, [FAR, NEAR], FOV_DEGREES.to_radians(), true).expect("a camera")
    }

    fn projection() -> StreamlineProjection {
        StreamlineProjection::new([FAR, NEAR], FOV_DEGREES.to_radians(), [1280, 720], true).unwrap()
    }

    /// A point of the world in a view's clip space, divided.
    fn seen(view: &View, point: [f64; 3]) -> [f64; 3] {
        let p = [point[0], point[1], point[2], 1.0];
        let through = |m: &[[f64; 4]; 4], v: [f64; 4]| [0, 1, 2, 3].map(|j| (0..4).map(|k| v[k] * m[k][j]).sum::<f64>());
        let clip = through(&view.to_clip, through(&view.from_world, p));
        [clip[0] / clip[3], clip[1] / clip[3], clip[2] / clip[3]]
    }

    fn through(m: &[[f32; 4]; 4], v: [f64; 3]) -> [f64; 3] {
        let p = [v[0], v[1], v[2], 1.0];
        let out = [0, 1, 2, 3].map(|j| (0..4).map(|k| p[k] * f64::from(m[k][j])).sum::<f64>());
        [out[0] / out[3], out[1] / out[3], out[2] / out[3]]
    }

    #[test]
    fn a_moving_camera_gives_streamline_the_transform_between_its_two_frames() {
        // #3838: a point at rest in the world, seen by a camera that moved
        // and turned between two frames.
        let (earlier, now) = (view([10.0, 2.0, 5.0], 0.10), view([10.6, 2.0, 4.1], 0.14));
        let (camera, anew) = streamline_camera(Some(Some(earlier)), Some(now));
        assert!(!anew);
        let constants = StreamlineCameraConstants::of(camera.as_ref(), &projection());
        assert_ne!(constants.clip_to_prev_clip, IDENTITY);
        let point = [12.0, 3.0, -20.0];
        let (was, is) = (seen(&earlier, point), seen(&now, point));
        assert!(is[0].abs() < 1.0 && is[1].abs() < 1.0 && (0.0..1.0).contains(&is[2]), "the point is in view: {is:?}");
        assert!((was[0] - is[0]).abs() > 0.01, "the point moved on screen");
        for (got, want) in through(&constants.clip_to_prev_clip, is).into_iter().zip(was) {
            assert!((got - want).abs() < 1e-3, "clip to earlier clip: {got} for {want}");
        }
        for (got, want) in through(&constants.prev_clip_to_clip, was).into_iter().zip(is) {
            assert!((got - want).abs() < 1e-3, "earlier clip to clip: {got} for {want}");
        }
        // The camera in the world, looking down its negative third axis.
        let [right, up, forward, at] = constants.axes;
        assert_eq!(at, [10.6, 2.0, 4.1]);
        assert_eq!(up, [0.0, 1.0, 0.0]);
        assert!((right[0] - 0.14f32.cos()).abs() < 1e-6 && (forward[2] + 0.14f32.cos()).abs() < 1e-6);
        assert_eq!(constants.to_clip[2][3], -1.0);
        assert_eq!((constants.near, constants.far), (NEAR, FAR));
    }

    #[test]
    fn a_camera_at_rest_gives_streamline_identities() {
        let now = view([1.0, 2.0, 3.0], 0.5);
        let (camera, anew) = streamline_camera(Some(Some(now)), Some(now));
        assert!(!anew);
        let constants = StreamlineCameraConstants::of(camera.as_ref(), &projection());
        for (row, identity) in constants.clip_to_prev_clip.iter().zip(IDENTITY) {
            for (got, want) in row.iter().zip(identity) {
                assert!((got - want).abs() < 1e-4, "{:?}", constants.clip_to_prev_clip);
            }
        }
    }

    #[test]
    fn streamline_history_starts_anew_when_the_camera_comes_or_goes() {
        let now = view([0.0, 0.0, 0.0], 0.0);
        // The first frame after none: no earlier camera, identities, anew.
        let (camera, anew) = streamline_camera(None, Some(now));
        assert!(anew && camera.is_some_and(|c| c.earlier.is_none()));
        let constants = StreamlineCameraConstants::of(camera.as_ref(), &projection());
        assert_eq!(constants.clip_to_prev_clip, IDENTITY);
        assert_eq!(constants.prev_clip_to_clip, IDENTITY);
        // The camera comes, and goes.
        let (camera, anew) = streamline_camera(Some(None), Some(now));
        assert!(anew && camera.is_some_and(|c| c.earlier.is_none()));
        let (camera, anew) = streamline_camera(Some(Some(now)), None);
        assert!(anew && camera.is_none());
        // No camera on either frame: as before, nothing anew.
        let (camera, anew) = streamline_camera(Some(None), None);
        assert!(!anew && camera.is_none());
    }

    #[test]
    fn streamline_without_a_camera_gets_the_dispatch_projection_and_identities() {
        let projection = projection();
        let constants = StreamlineCameraConstants::of(None, &projection);
        assert_eq!(constants.clip_to_prev_clip, IDENTITY);
        assert_eq!(constants.prev_clip_to_clip, IDENTITY);
        assert_eq!(constants.to_clip, projection.to_clip);
        assert_eq!(constants.from_clip, projection.from_clip);
        assert_eq!(constants.axes, [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 0.0]]);
    }
}

#[cfg(test)]
mod pacing_tests {
    use super::{Duration, Instant, anchor_wait_cap, clamp_step, midframe_safety_deadline};

    #[test]
    fn clamp_step_bounds_low_fps_and_spikes() {
        assert_eq!(clamp_step(Duration::from_millis(1)), Duration::from_millis(4));
        assert_eq!(clamp_step(Duration::from_micros(33_333)), Duration::from_micros(33_333));
        assert_eq!(clamp_step(Duration::from_micros(66_667)), Duration::from_micros(66_667));
        assert_eq!(clamp_step(Duration::from_millis(120)), Duration::from_millis(120));
        assert_eq!(clamp_step(Duration::from_millis(250)), Duration::from_millis(160));
    }

    #[test]
    fn anchor_wait_cap_keeps_kept_before_next_present() {
        // 15 FPS (~66.7 ms), 30 FPS (~33.3 ms), 60 FPS (~16.7 ms), and clamped 160 ms.
        for interval in [
            Duration::from_micros(16_667),
            Duration::from_micros(33_333),
            Duration::from_micros(66_667),
            Duration::from_millis(160),
        ] {
            for each in 1..=3 {
                let step = interval / (each + 1);
                let cap = anchor_wait_cap(interval, each);
                let kept_at = step * each + cap;
                assert!(
                    kept_at < interval,
                    "each={each} interval={interval:?}: kept_at={kept_at:?} must stay < interval"
                );
                assert!(cap > Duration::ZERO, "each={each} interval={interval:?}: cap must be positive");
            }
        }
        // Verify concrete 2x caps at 15 FPS and 30 FPS (slot - 1 ms margin).
        assert_eq!(anchor_wait_cap(Duration::from_millis(66), 1), Duration::from_millis(32));
        assert_eq!(anchor_wait_cap(Duration::from_millis(34), 1), Duration::from_millis(16));
        // At 4x (each=3), cap stays below 1/4 interval so 4x never overflows the next present.
        assert_eq!(anchor_wait_cap(Duration::from_millis(64), 3), Duration::from_millis(15));
    }

    #[test]
    fn midframe_safety_deadline_matches_gen_completed_plus_step() {
        let since = Instant::now();
        let interval = Duration::from_millis(30);
        let step = interval / 2; // 15 ms
        // Borderline CPU/GPU case: Gen(N) finishes after 10 ms (took >= step/2).
        // Safety deadline must be Gen_completed + step (25 ms), not 1.5 * interval (45 ms).
        let took = Duration::from_millis(10);
        let deadline = midframe_safety_deadline(since, took, step);
        assert_eq!(deadline.duration_since(since), Duration::from_millis(25));
        assert!(deadline < since + interval.mul_f32(1.5));
    }
}

#[cfg(test)]
mod grid_tests {
    use super::{GRID_STEP, Grid};
    use std::time::{Duration, Instant};

    fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    /// Times in us from a start, of frames made at `made` (us), 33,333 us apart as expected.
    fn times(grid: &mut Grid, t: Instant, made: &[u64]) -> Vec<u64> {
        made.iter().map(|&m| grid.first(t + us(m), us(33_333), t).duration_since(t).as_micros() as u64).collect()
    }

    #[test]
    fn steady_frames_keep_steady_times_a_margin_after_they_are_made() {
        let t = Instant::now();
        let got = times(&mut Grid::default(), t, &[0, 33_333, 66_666, 99_999]);
        assert_eq!(got, [1_000, 34_333, 67_666, 100_999]);
    }

    #[test]
    fn a_frame_made_late_within_the_margin_keeps_the_grid() {
        let t = Instant::now();
        let mut grid = Grid { made: Some(t), shown: Some(t + us(3_000)), jitter: us(1_500) };
        // Due at 36,333; made 2 ms late (35,333) with a margin of about 3.1 ms: the grid moves half a ms.
        let got = times(&mut grid, t, &[35_333]);
        assert_eq!(got, [36_333 + GRID_STEP.as_micros() as u64]);
    }

    #[test]
    fn a_frame_made_after_its_time_is_shown_when_made() {
        let t = Instant::now();
        let mut grid = Grid { made: Some(t), shown: Some(t + us(1_000)), jitter: us(500) };
        assert_eq!(times(&mut grid, t, &[37_000]), [37_000]);
    }

    #[test]
    fn an_early_frame_moves_the_grid_by_a_step_at_most() {
        let t = Instant::now();
        let mut grid = Grid { made: Some(t), shown: Some(t + us(3_000)), jitter: us(500) };
        // Due at 36,333, made at 30,000 with a 1 ms margin: half a ms earlier, not 5.
        assert_eq!(times(&mut grid, t, &[30_000]), [36_333 - GRID_STEP.as_micros() as u64]);
    }

    #[test]
    fn far_from_its_time_it_starts_anew() {
        let t = Instant::now();
        let mut grid = Grid { made: Some(t), shown: Some(t + us(1_000)), jitter: Duration::ZERO };
        // Five seconds on: a margin after it is made.
        assert_eq!(times(&mut grid, t, &[5_000_000]), [5_001_000]);
    }

    #[test]
    fn never_before_what_waits_already() {
        let t = Instant::now();
        let mut grid = Grid { made: Some(t), shown: Some(t + us(1_000)), jitter: Duration::ZERO };
        let at = grid.first(t + us(33_333), us(33_333), t + us(40_000));
        assert_eq!(at.duration_since(t), us(40_000));
    }
}

#[cfg(test)]
mod steady_tests {
    use super::{Recent, STEADY_FRAMES};
    use std::time::Duration;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn steady_frames_give_their_own_time() {
        let mut r = Recent { steps: [Duration::ZERO; STEADY_FRAMES], len: 0, next: 0 };
        for _ in 0..20 {
            assert_eq!(r.add(ms(33)), ms(33));
        }
    }

    #[test]
    fn one_long_frame_does_not_stretch_the_steps() {
        let mut r = Recent { steps: [Duration::ZERO; STEADY_FRAMES], len: 0, next: 0 };
        for _ in 0..STEADY_FRAMES {
            r.add(ms(50));
        }
        // The old estimate would go to (50 + 120) / 2 = 85 ms here.
        assert_eq!(r.add(ms(120)), ms(50));
    }

    #[test]
    fn the_estimate_is_the_median_of_an_uneven_base() {
        let mut r = Recent { steps: [Duration::ZERO; STEADY_FRAMES], len: 0, next: 0 };
        let base = [41, 49, 52, 45, 67, 48, 50, 44, 58, 47, 51, 46];
        let mut last = Duration::ZERO;
        for v in base {
            last = r.add(ms(v));
        }
        let under = base.iter().filter(|&&v| ms(v) < last).count();
        let over = base.iter().filter(|&&v| ms(v) > last).count();
        assert_eq!(last, ms(49));
        assert_eq!((under, over), (6, 5));
    }

    fn times(made_ms: u64, interval_ms: u64) -> Vec<u64> {
        let t = std::time::Instant::now();
        super::balanced_times(t, t + ms(made_ms), ms(interval_ms), 2)
            .map(|at| at.duration_since(t).as_millis() as u64)
            .collect()
    }

    #[test]
    fn a_quick_generation_gets_even_thirds() {
        // Made 5 ms after the present: a third of 54 ms apart, the last well before the next present.
        assert_eq!(times(5, 54), [23, 41]);
    }

    #[test]
    fn a_slow_generation_is_spread_to_the_next_present() {
        // Made 20 ms after the present of a 55 ms frame: 17 ms apart, the last 1 ms before the next.
        assert_eq!(times(20, 55), [37, 54]);
    }

    #[test]
    fn a_late_generation_still_shows_picture_by_picture() {
        assert_eq!(times(60, 55), [63, 66]);
    }

    /// Trailing times in ms from a start: the last shown at `last`, the first generated made at
    /// `now`, 57 ms frames at 3x.
    fn trail(last: u64, now: u64, n: usize) -> Vec<u64> {
        let t = std::time::Instant::now();
        super::trail_times(t + ms(last), t + ms(now), ms(57), 2, n)
            .into_iter()
            .map(|at| at.duration_since(t).as_millis() as u64)
            .collect()
    }

    #[test]
    fn trailing_steady_frames_get_even_thirds_from_when_made() {
        // The last frame made at 0 and its own picture shown at 38: this one's at 57, 76 and 95,
        // its own picture after the title's next present (57) but before the next frame's first (114).
        assert_eq!(trail(38, 57, 3), [57, 76, 95]);
    }

    #[test]
    fn a_late_trailing_frame_is_shown_when_made() {
        assert_eq!(trail(38, 70, 3), [70, 89, 108]);
    }

    #[test]
    fn an_early_trailing_frame_shares_the_shortfall() {
        // 12 ms early: four gaps of 17.25 ms instead of one of 12.
        assert_eq!(trail(38, 50, 3), [55, 72, 89]);
    }

    #[test]
    fn what_still_waits_of_the_last_frame_is_spread_with_this_one() {
        // The title's own picture of the last frame not yet shown: it and this frame's three in
        // five even gaps from the last shown (19) to the next frame's first expected (87).
        assert_eq!(trail(19, 30, 4), [32, 46, 59, 73]);
    }

    #[test]
    fn it_follows_a_lasting_change_within_its_window() {
        let mut r = Recent { steps: [Duration::ZERO; STEADY_FRAMES], len: 0, next: 0 };
        for _ in 0..STEADY_FRAMES {
            r.add(ms(50));
        }
        let mut last = Duration::ZERO;
        for _ in 0..STEADY_FRAMES {
            last = r.add(ms(33));
        }
        assert_eq!(last, ms(33));
    }
}

#[cfg(test)]
mod card_time_tests {
    use super::{CARD_KEPT, CARD_SHOWN, Generator, ran_in_order};

    /// The card's time is summed by a mark's name: two kinds of work under
    /// one name are one row, and a name changed changes the rows a report
    /// is read by.
    #[test]
    fn each_generator_and_each_list_of_ours_has_a_card_name_of_its_own() {
        let mut names: Vec<&str> = Generator::ALL.iter().map(|g| g.card_name()).collect();
        names.extend([CARD_KEPT, CARD_SHOWN]);
        let wanted = [
            "layer: DLSS frame generation",
            "layer: FSR frame generation",
            "layer: MVFG frame generation",
            "layer: DittoSR frame generation",
            "layer: frame generation's copies of the title's picture",
            "layer: frame generation's pictures into the window",
        ];
        assert_eq!(names, wanted);
    }

    /// The profiler's row takes zones in the order the card ran them.
    #[test]
    fn lists_that_have_run_land_in_the_order_they_ran() {
        // By place: run fifth, never run, run third, still to run, run fourth.
        let sent = [5, 0, 3, 7, 4];
        assert_eq!(ran_in_order(sent.into_iter(), 6), [2, 4, 0]);
        assert_eq!(ran_in_order(sent.into_iter(), 7), [2, 4, 0, 3]);
        assert_eq!(ran_in_order(sent.into_iter(), 2), [0usize; 0]);
    }
}

#[cfg(test)]
mod midframe_tests {
    use super::{Duration, Instant, Midframe, midframe_decide, midframe_default};

    #[test]
    fn midframe_converges_when_kept_too_late_or_too_early() {
        let mut mid = Midframe::new();
        let mut t = Instant::now();
        mid.record_gpu_completion(t, true, false);
        // Simulate Kept consistently finishing too late (20 ms after Gen, 5 ms before next Gen).
        for _ in 0..10 {
            t += Duration::from_millis(20);
            mid.record_gpu_completion(t, false, true);
            t += Duration::from_millis(5);
            mid.record_gpu_completion(t, true, false);
        }
        assert!(mid.split_frac < 0.35, "split_frac should move earlier when Kept lands late: {}", mid.split_frac);
        assert!(mid.split_frac >= 0.10, "split_frac must stay clamped >= 0.10");

        // Now simulate Kept consistently finishing too early (4 ms after Gen, 21 ms before next Gen).
        let before = mid.split_frac;
        for _ in 0..40 {
            t += Duration::from_millis(4);
            mid.record_gpu_completion(t, false, true);
            t += Duration::from_millis(21);
            mid.record_gpu_completion(t, true, false);
        }
        assert!(mid.split_frac > before + 0.30, "split_frac should move later when Kept lands early: {}", mid.split_frac);
        assert!(mid.split_frac <= 0.90, "split_frac must stay clamped <= 0.90");
    }

    #[test]
    fn midframe_ignores_timer_frames_for_split_adjustment() {
        let mut mid = Midframe::new();
        let mut t = Instant::now();
        mid.record_gpu_completion(t, true, false);
        for _ in 0..10 {
            t += Duration::from_millis(22);
            mid.record_gpu_completion(t, false, false);
            t += Duration::from_millis(3);
            mid.record_gpu_completion(t, true, false);
        }
        assert_eq!(mid.split_frac, 0.50, "non-injected timer frames must not alter split_frac");
    }

    #[test]
    fn midframe_arms_only_for_2x_with_enough_lists() {
        let mut mid = Midframe::new();
        assert_eq!(mid.arm_for_next_frame(2, 1), 0, "tiny frames should not arm midframe");
        assert_eq!(mid.arm_for_next_frame(200, 2), 0, "3x+ should stay on the existing pacer");
        let target = mid.arm_for_next_frame(200, 1);
        assert!(target > 0 && target <= 200, "2x with enough lists should arm within frame bounds: {target}");
    }

    // A graphics queue family's `queueCount` is at least 1 (Vulkan's
    // `VkQueueFamilyProperties`).
    #[test]
    fn midframe_default_is_on_with_one_graphics_queue() {
        assert!(
            midframe_default(Some(1)),
            "one graphics queue: the pictures share it with the title's work"
        );
    }

    // The pictures share host queue GRAPHICS with the title's work however
    // many queues the family has (NVIDIA under Proton: 16).
    #[test]
    fn midframe_default_is_on_with_several_graphics_queues() {
        for count in [2, 16] {
            assert!(
                midframe_default(Some(count)),
                "{count} graphics queues: the pictures still share one with the title's work"
            );
        }
    }

    #[test]
    fn midframe_default_is_off_when_the_count_is_not_known() {
        assert!(
            !midframe_default(None),
            "unknown count (a native D3D12 driver): pacing stays off"
        );
    }

    #[test]
    fn midframe_switch_wins_over_the_queue_count_both_ways() {
        for count in [Some(1), Some(16), None] {
            assert!(
                midframe_decide(Some(true), count),
                "LARP_FG_MIDFRAME=1 with {count:?}: on"
            );
            assert!(
                !midframe_decide(Some(false), count),
                "LARP_FG_MIDFRAME=0 with {count:?}: off"
            );
        }
        assert!(
            midframe_decide(None, Some(1)),
            "unset with one queue: the default, on"
        );
        assert!(
            midframe_decide(None, Some(16)),
            "unset with 16 queues: the default, on"
        );
        assert!(
            !midframe_decide(None, None),
            "unset with the count unknown: the default, off"
        );
    }
}

#[cfg(test)]
mod proxy_show_tests {
    use super::{ProxyShow, ProxyShowOps, drive_proxy_show, finish_proxy_show};

    struct FakeOps {
        has_pictures: bool,
        separate_ui_ok: bool,
        blended_ok: bool,
        back_buffer_ok: bool,
        run_result: Option<bool>,
        ui_cleared: usize,
        blended_called: usize,
        presented: usize,
    }

    impl FakeOps {
        fn new() -> Self {
            Self {
                has_pictures: true,
                separate_ui_ok: true,
                blended_ok: true,
                back_buffer_ok: true,
                run_result: Some(true),
                ui_cleared: 0,
                blended_called: 0,
                presented: 0,
            }
        }
    }

    impl ProxyShowOps for FakeOps {
        type BackBuffer = ();
        fn has_pictures(&self) -> bool { self.has_pictures }
        fn register_separate_ui(&mut self) -> bool { self.separate_ui_ok }
        fn clear_ui(&mut self) { self.ui_cleared += 1; }
        fn show_blended(&mut self) -> bool {
            self.blended_called += 1;
            self.blended_ok
        }
        fn get_buffer(&mut self) -> Option<()> { self.back_buffer_ok.then_some(()) }
        fn run_separate(&mut self, (): ()) -> Option<bool> { self.run_result }
        fn present(&mut self) { self.presented += 1; }
    }

    fn run_with_caller(ops: &mut FakeOps) -> (ProxyShow, bool, Option<bool>, bool) {
        let outcome = drive_proxy_show(ops);
        let mut state: (Option<bool>, bool) = (None, false);
        let handled = finish_proxy_show(
            outcome,
            &mut state,
            |s, ui_sep| s.0 = Some(ui_sep),
            |s| s.1 = true,
        );
        (outcome, handled, state.0, state.1)
    }

    #[test]
    fn separate_ui_success_presents_and_reports_ui_separate_true() {
        let mut ops = FakeOps::new();
        let (outcome, handled, ui_sep, fell_back) = run_with_caller(&mut ops);
        assert_eq!(outcome, ProxyShow::Presented { ui_separate: true });
        assert!(handled);
        assert_eq!(ui_sep, Some(true));
        assert!(!fell_back);
        assert_eq!((ops.presented, ops.ui_cleared, ops.blended_called), (1, 0, 0));
    }

    #[test]
    fn missing_pictures_fails_and_falls_back() {
        let mut ops = FakeOps::new();
        ops.has_pictures = false;
        let (outcome, handled, ui_sep, fell_back) = run_with_caller(&mut ops);
        assert_eq!(outcome, ProxyShow::Failed);
        assert!(!handled);
        assert_eq!(ui_sep, None);
        assert!(fell_back);
        assert_eq!(ops.presented, 0);
    }

    #[test]
    fn blended_fallback_distinguishes_presented_from_failed() {
        let mut ok_ops = FakeOps::new();
        ok_ops.separate_ui_ok = false;
        let (outcome, handled, ui_sep, fell_back) = run_with_caller(&mut ok_ops);
        assert_eq!(outcome, ProxyShow::Presented { ui_separate: false });
        assert!(handled);
        assert_eq!(ui_sep, Some(false));
        assert!(!fell_back);
        assert_eq!((ok_ops.ui_cleared, ok_ops.blended_called), (1, 1));

        let mut fail_ops = FakeOps::new();
        fail_ops.separate_ui_ok = false;
        fail_ops.blended_ok = false;
        let (outcome, handled, ui_sep, fell_back) = run_with_caller(&mut fail_ops);
        assert_eq!(outcome, ProxyShow::Failed);
        assert!(!handled);
        assert_eq!(ui_sep, None);
        assert!(fell_back);
        assert_eq!((fail_ops.ui_cleared, fail_ops.blended_called), (1, 1));
    }

    #[test]
    fn get_buffer_failure_clears_ui_skips_present_and_falls_back() {
        let mut ops = FakeOps::new();
        ops.back_buffer_ok = false;
        let (outcome, handled, ui_sep, fell_back) = run_with_caller(&mut ops);
        assert_eq!(outcome, ProxyShow::Failed);
        assert!(!handled);
        assert_eq!(ui_sep, None);
        assert!(fell_back);
        assert_eq!((ops.ui_cleared, ops.presented, ops.blended_called), (1, 0, 0));
    }

    #[test]
    fn run_failure_clears_ui_skips_present_and_falls_back() {
        let mut ops = FakeOps::new();
        ops.run_result = None;
        let (outcome, handled, ui_sep, fell_back) = run_with_caller(&mut ops);
        assert_eq!(outcome, ProxyShow::Failed);
        assert!(!handled);
        assert_eq!(ui_sep, None);
        assert!(fell_back);
        assert_eq!((ops.ui_cleared, ops.presented, ops.blended_called), (1, 0, 0));
    }

    #[test]
    fn reflex_proxy_overlay_failure_ends_submission_at_host_copy() {
        use crate::reflex::{before_fence, testing::with_frame};
        for complete in [false, true] {
            let total = with_frame(|frame, ends| {
                let mut ops = FakeOps::new();
                // Preparation signals first. The proxy list runs even if the second plane failed.
                before_fence(Ok::<_, ()>(()), None, |()| Ok(())).unwrap();
                let display = super::record_proxy_planes(frame, &[true, complete], |_, &ok| ok);
                ops.run_result = Some(display.is_some());
                before_fence(Ok::<_, ()>(()), display, |()| {
                    assert_eq!(ends.get(), usize::from(complete), "at proxy wait");
                    Ok(())
                })
                .unwrap();
                let (_, handled, _, fell_back) = run_with_caller(&mut ops);
                assert_eq!((handled, fell_back), (complete, !complete));
                if fell_back {
                    before_fence(Ok::<_, ()>(()), Some(frame), |()| {
                        assert_eq!(ends.get(), 1, "at host copy wait");
                        Ok(())
                    })
                    .unwrap();
                }
            });
            assert_eq!(total, 1);
        }
    }

    #[test]
    fn failed_overlay_plane_does_not_present_ui_less_frame_and_falls_back() {
        let mut ops = FakeOps::new();
        ops.run_result = Some(false);
        let (outcome, handled, ui_sep, fell_back) = run_with_caller(&mut ops);
        assert_eq!(outcome, ProxyShow::Failed);
        assert!(!handled);
        assert_eq!(ui_sep, None);
        assert!(fell_back);
        assert_eq!((ops.ui_cleared, ops.presented, ops.blended_called), (1, 0, 0));
    }
}
