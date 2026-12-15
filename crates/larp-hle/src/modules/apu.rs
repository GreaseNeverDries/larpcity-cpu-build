//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out,
//! and its sample-rate converter (Opus decoded then converted, or float PCM
//! converted), driven by a pitch that ramps toward a target.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. We decode each command when it is queued, so its result is ready
//! at once; the order of results is the order of commands.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Mutex;

use opus_pure::OpusDecoder;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds (`XApuProcessType`).
const DECODE_OPUS: u32 = 1;
const DECODE_CONVERT_OPUS: u32 = 2;
const CONVERT_PCM: u32 = 3;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command options: signal the connection's event when the result is ready;
/// give out converted frames without waiting for a whole output; (with a
/// reset) reset the decoder only.
const SIGNAL: u32 = 1;
const FLUSH: u32 = 2;
const RESET_DECODER: u32 = 4;
/// Connect options.
const DEINTERLEAVED_INPUT: u32 = 2;
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    event: HANDLE,
    options: u32,
    per_stream: u32,
    /// `XApuProcessType`, and the frames of each converted output.
    process: u32,
    chunk: usize,
    state: Mutex<State>,
    /// `LARP_APU_AHEAD=1` (decoding connections only, [`ahead`]): commands run off the title's thread, and the
    /// streams and the decode scratch are in `work`, behind a lock of their own that whoever runs commands holds
    /// (taken before `state`, never while `state` is held). Otherwise `work` is empty and unused.
    ahead: bool,
    work: Mutex<Work>,
}

struct State {
    streams: Vec<Option<Box<Stream>>>,
    /// At most one connection's worth of streams per channel count.
    /// Boxes keep decoder storage stable and avoid reserving inline (~10 KiB)
    /// decoders for every unused slot in all three vectors. Buckets never grow
    /// on deactivate and avoid a linear search on activate.
    spare: [Vec<Box<Stream>>; 2],
    /// Results not yet dequeued, per stream.
    queued: Vec<u32>,
    results: VecDeque<ApuResult>,
    commands: u32,
    dequeued: u32,
    /// Reusable Opus decode scratch buffer shared across commands on this connection.
    pcm_scratch: Vec<f32>,
    /// `LARP_APU_AHEAD=1`: commands queued and not run yet, in order, after `results`; and whether one is being
    /// run now (taken off `pending`, its result not in `results` yet). Always empty and false otherwise.
    pending: VecDeque<(Cmd, ApuResult)>,
    running: bool,
}

fn lock(c: &Connection) -> std::sync::MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- LARP_OPUS
//
// Ported from Bandaid 1.0.7 (efa018b, `crates/larp-hle/src/modules/apu.rs`; GPL-3.0-or-later).

/// A stream's Opus decoder, by `LARP_OPUS` (unset: opus-pure, as before). `lib` decodes with the reference library
/// (libopus 1.5.2, `larp_opus`, built from `third-party/` with its own x86 fast paths chosen at run time); `check`
/// decodes every packet with both, gives the title opus-pure's samples, and counts the packets whose samples differ
/// by more than a small tolerance (two float decoders need not agree bit for bit), by packet size, the first few
/// said. With either value, decoders of deactivated streams are reset and kept for the next activations
/// ([`decoder_for`]), and every 5 s a line says the decodes a second and the microseconds a decode of each path.
enum Dec {
    Pure(OpusDecoder),
    Lib(larp_opus::Decoder),
    Check(OpusDecoder, larp_opus::Decoder, Vec<f32>),
}

/// `LARP_OPUS`, read once: 0 opus-pure (unset), 1 lib, 2 check.
fn opus_mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let m = match larp_core::switch::word("LARP_OPUS", &["lib", "check"]) {
            Some("lib") => 1,
            Some(_) => 2,
            None => 0,
        };
        if m != 0 {
            tracing::info!(
                mode = if m == 1 { "lib" } else { "check" },
                "audio decoder: Opus packets decoded with libopus 1.5.2 (LARP_OPUS)"
            );
        }
        m
    })
}

/// Decodes and their nanoseconds, by path (0 opus-pure, 1 libopus); packets compared; differing, by size class
/// (under 64 bytes, under 256, more).
static DECODES: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
static COMPARED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DIFFER: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

impl Dec {
    /// A decoder of `LARP_OPUS`'s kind.
    fn new(rate: u32, channels: usize) -> Result<Dec, String> {
        let pure = || OpusDecoder::new(rate as i32, channels).map_err(|e| format!("{e:?}"));
        let lib = || larp_opus::Decoder::new(rate, channels).map_err(|e| format!("libopus {}", e.0));
        Ok(match opus_mode() {
            1 => Dec::Lib(lib()?),
            2 => Dec::Check(pure()?, lib()?, Vec::new()),
            _ => Dec::Pure(pure()?),
        })
    }

    fn channels(&self) -> usize {
        match self {
            Dec::Pure(d) | Dec::Check(d, ..) => d.channels(),
            Dec::Lib(d) => d.channels(),
        }
    }

    fn reset_state(&mut self) {
        match self {
            Dec::Pure(d) => {
                let _ = d.reset_state();
            }
            Dec::Lib(d) => {
                let _ = d.reset_state();
            }
            Dec::Check(a, b, _) => {
                let _ = a.reset_state();
                let _ = b.reset_state();
            }
        }
    }

    /// Decodes `packet` into `pcm` (interleaved, room for `max` frames of every channel): the frames decoded per
    /// channel.
    fn decode(&mut self, packet: &[u8], max: usize, pcm: &mut [f32]) -> Result<usize, String> {
        use std::sync::atomic::Ordering::Relaxed;
        if let Dec::Pure(d) = self
            && opus_mode() == 0
        {
            // `LARP_OPUS` unset: the decode as before, nothing counted.
            return d.decode(packet, max, pcm).map_err(|e| format!("{e:?}"));
        }
        let timed = |path: usize, began: std::time::Instant| {
            DECODES[path * 2].fetch_add(1, Relaxed);
            DECODES[path * 2 + 1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        };
        let r = match self {
            Dec::Pure(d) => {
                let began = std::time::Instant::now();
                let r = d.decode(packet, max, pcm).map_err(|e| format!("{e:?}"));
                timed(0, began);
                r
            }
            Dec::Lib(d) => {
                let began = std::time::Instant::now();
                let r = d.decode(packet, max, pcm).map_err(|e| format!("libopus {}", e.0));
                timed(1, began);
                r
            }
            Dec::Check(a, b, other) => {
                let began = std::time::Instant::now();
                let r = a.decode(packet, max, pcm).map_err(|e| format!("{e:?}"));
                timed(0, began);
                other.resize(pcm.len(), 0.0);
                let began = std::time::Instant::now();
                let s = b.decode(packet, max, other);
                timed(1, began);
                let channels = a.channels();
                COMPARED.fetch_add(1, Relaxed);
                let worst = match (&r, &s) {
                    (Ok(n), Ok(m)) if n == m => {
                        let k = n * channels;
                        Some(pcm[..k].iter().zip(&other[..k]).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max))
                    }
                    (Err(_), Err(_)) => Some(0.0),
                    _ => None,
                };
                if worst.is_none_or(|w| w > 1e-3) {
                    let class = if packet.len() < 64 {
                        0
                    } else if packet.len() < 256 {
                        1
                    } else {
                        2
                    };
                    if DIFFER[class].fetch_add(1, Relaxed) < 4 {
                        tracing::warn!(
                            bytes = packet.len(),
                            pure = ?r.as_ref().ok(),
                            lib = ?s.as_ref().ok(),
                            worst = worst.unwrap_or(f32::NAN),
                            "audio decoder (LARP_OPUS=check): libopus and opus-pure differ on a packet (the first 4 of each size class said)"
                        );
                    }
                }
                r
            }
        };
        opus_report();
        r
    }
}

/// Every 5 s, with `LARP_OPUS` set: the decodes a second and their microseconds, by path, and the check's counts.
fn opus_report() {
    use std::sync::atomic::Ordering::Relaxed;
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else { return };
    let now = std::time::Instant::now();
    let Some(then) = *last else {
        *last = Some(now);
        return;
    };
    let secs = now.duration_since(then).as_secs_f64();
    if secs < 5.0 {
        return;
    }
    *last = Some(now);
    let d: [f64; 4] = std::array::from_fn(|i| DECODES[i].swap(0, Relaxed) as f64);
    let per = |n: f64, ns: f64| if n > 0.0 { ns / n / 1e3 } else { 0.0 };
    tracing::info!(
        "opus (LARP_OPUS): opus-pure {:.0} decodes a second, {:.1} us each; libopus {:.0} a second, {:.1} us each; \
         compared since the start {}, differing {} / {} / {} (under 64 bytes / under 256 / more)",
        d[0] / secs,
        per(d[0], d[1]),
        d[2] / secs,
        per(d[2], d[3]),
        COMPARED.load(Relaxed),
        DIFFER[0].load(Relaxed),
        DIFFER[1].load(Relaxed),
        DIFFER[2].load(Relaxed),
    );
}

/// A decoder for `channels` (upstream #1955 keeps deactivated streams for reuse, which retired our pool of spare
/// decoders).
fn decoder_for(channels: usize) -> Result<Dec, String> {
    Dec::new(48_000, channels)
}

// ------------------------------------------------- running a command, LARP_APU_AHEAD
//
// `Cmd`, `execute` and the `ahead` module: ported from Bandaid 1.0.7 (efa018b,
// `crates/larp-hle/src/modules/apu.rs`; GPL-3.0-or-later), fitted to LarpCity's streams (decoder and converter)
// and its per-connection decode scratch.

/// A command as queued, copied from the title's. Its packet and output stay in the connection memory, which the
/// title keeps for the command until it has dequeued the result.
#[derive(Clone, Copy)]
enum Cmd {
    Activate { channels: u32, start_pitch: f32 },
    Deactivate,
    Reset,
    Notify,
    Process(Process),
}

impl Cmd {
    /// The title's command at `command`, of kind `kind`; `None` for a kind not known.
    fn read(command: *const CommandId, kind: u32) -> Option<Cmd> {
        Some(match kind {
            ACTIVATE => {
                // SAFETY: an activate command is this struct.
                let activate = unsafe { command.cast::<Activate>().read_unaligned() };
                Cmd::Activate { channels: activate.channels, start_pitch: activate.start_pitch }
            }
            DEACTIVATE => Cmd::Deactivate,
            RESET => Cmd::Reset,
            NOTIFY => Cmd::Notify,
            // SAFETY: a process command is this struct.
            PROCESS => Cmd::Process(unsafe { command.cast::<Process>().read_unaligned() }),
            _ => return None,
        })
    }
}

/// Runs one command on its stream's slot, filling in its result: on the title's thread inside the enqueue, or with
/// `LARP_APU_AHEAD=1` on whichever thread runs it later.
fn execute(
    connection: &Connection,
    slot: &mut Option<Box<Stream>>,
    spare: &mut [Vec<Box<Stream>>; 2],
    pcm: &mut Vec<f32>,
    cmd: &Cmd,
    result: &mut ApuResult,
) {
    let id = result.id;
    let stream = id.stream as usize;
    match *cmd {
        Cmd::Activate { channels, start_pitch } => {
            tracing::debug!(stream, channels, process = connection.process, "audio stream activated");
            result.error = if slot.is_some() {
                ALREADY_ACTIVE
            } else if !(1..=2).contains(&channels) {
                E_INVALIDARG
            } else if let Some(mut kept) = spare[channels as usize - 1].pop() {
                // Upstream #1955: a deactivated stream of these channels, its decoder and converter reset.
                kept.restart(start_pitch);
                *slot = Some(kept);
                S_OK
            } else {
                match Stream::new(connection.process, channels, start_pitch) {
                    Some(s) => {
                        *slot = Some(Box::new(s));
                        S_OK
                    }
                    None => {
                        tracing::warn!(stream, channels, process = connection.process, "audio decoder: a stream of these channels is not taken");
                        E_INVALIDARG
                    }
                }
            };
        }
        Cmd::Deactivate => {
            // Upstream #1955: the stream is kept for the next activation of its channels (this retired our own
            // `LARP_OPUS` pool of spare decoders).
            if let Some(kept) = slot.take() {
                let bucket = &mut spare[kept.channels() - 1];
                // Every stream originates in one of the connection's slots.
                debug_assert!(bucket.len() < bucket.capacity());
                bucket.push(kept);
            }
            #[cfg(feature = "diagnostics")]
            opus_log(connection, stream, None);
        }
        Cmd::Reset => {
            if let Some(s) = slot {
                s.reset(id.options & RESET_DECODER != 0);
            }
        }
        Cmd::Notify => {}
        Cmd::Process(command) => {
            match slot.as_deref_mut() {
                Some(Stream { decoder: Some(d), converter: None, .. }) => {
                    process(d, connection.options, &command, pcm, result);
                }
                Some(s) => s.convert(connection, &command, pcm, result),
                None => result.error = INVALID_STREAM,
            }
            #[cfg(feature = "diagnostics")]
            opus_log(connection, stream, Some(result.frames));
        }
    }
    report(&id, connection.process, result);
}

/// The streams and the decode scratch of a connection whose commands run ahead ([`Connection::work`]).
struct Work {
    streams: Vec<Option<Box<Stream>>>,
    /// Deactivated streams kept for reuse, as [`State::spare`] for a connection that does not run ahead.
    spare: [Vec<Box<Stream>>; 2],
    pcm: Vec<f32>,
}

/// `LARP_AUDIO_HELPER=fast` (off by default; ported from Bandaid): the layer's audio helper threads
/// (`LARP_APU_AHEAD`'s Opus decodes, `LARP_DSP_AHEAD`'s reverb) run as the multimedia scheduler's "Pro Audio" task
/// instead of below normal priority, and the Opus helper lets each connection's lock go after every command. The
/// title's mixer waits on them; at below normal on a busy processor Bandaid saw them not run in time (some 50 waits
/// a second) and the sound crackle. The same work. Nothing changes without one of the two `_AHEAD` switches.
pub(crate) fn helper_fast() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::switch::word("LARP_AUDIO_HELPER", &["fast"]).is_some();
        if on {
            tracing::info!(
                "audio: the layer's audio helper threads (LARP_APU_AHEAD, LARP_DSP_AHEAD) run as \"Pro Audio\" \
                 (multimedia scheduler), one command at a time (LARP_AUDIO_HELPER=fast)"
            );
        }
        on
    })
}

/// Sets up the calling thread as an audio helper under `LARP_AUDIO_HELPER=fast`: the multimedia scheduler's
/// "Pro Audio" task, or the highest normal priority if that is refused. (No processor placement: that is left to
/// Windows here.)
pub(crate) fn helper_thread() {
    use windows_sys::Win32::System::Threading::{
        AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
    let mut index = 0u32;
    // SAFETY: a nul-terminated task name and an output index.
    let h = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) };
    if h.is_null() {
        // SAFETY: this thread's pseudo handle and a documented priority.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
        tracing::warn!("audio helper: the multimedia scheduler refused \"Pro Audio\"; highest priority instead");
    }
}

/// `LARP_APU_AHEAD=1` (off by default; ported from Bandaid): the commands of decoding connections (`DECODE_OPUS`:
/// the Opus decodes the title makes inside `XApuEnqueueCommand` on its busiest worker) are queued at the enqueue and
/// run by a thread of ours, in queue order per connection; a dequeue that finds the next result's command not run
/// yet runs it on the title's thread as before, or waits for the thread if it is running it. The thread runs below
/// normal priority (raised to normal while a dequeue waits for it), or with `LARP_AUDIO_HELPER=fast` as "Pro Audio",
/// one command at a time. The title keeps a command's packet and output in the connection memory until it has
/// dequeued its result (the console's decoder runs commands after the enqueue too), so the results, their order and
/// what they hold are as before. The converting kinds (`DECODE_CONVERT_OPUS`, `CONVERT_PCM`) stay on the title's
/// thread. Every 5 s a line says who ran the commands and how long dequeues waited.
mod ahead {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
    use std::sync::{OnceLock, mpsc};
    use std::time::Instant;
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, OpenThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        THREAD_PRIORITY_NORMAL, THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION,
    };

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = larp_core::switch::on("LARP_APU_AHEAD");
            if on {
                tracing::info!(
                    "audio decoder: Opus commands run after the enqueue on a thread of the layer's; a dequeue that \
                     finds one not run runs it (LARP_APU_AHEAD=1)"
                );
            }
            on
        })
    }

    /// Live connections (their addresses), and the line to the thread.
    static LIVE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    static LINE: OnceLock<mpsc::Sender<usize>> = OnceLock::new();
    /// Commands run by the thread and by dequeues, and the thread's nanoseconds.
    static RUN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    /// Dequeues that waited for the thread, their nanoseconds, and the longest.
    static WAIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    /// The thread's handle (below normal: raised while a dequeue waits for it; 0 with `fast`), and the dequeues
    /// waiting now.
    static WORKER: AtomicUsize = AtomicUsize::new(0);
    static WAITERS: AtomicU32 = AtomicU32::new(0);

    pub(super) fn listed(connection: usize, live: bool) {
        let mut l = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if live {
            l.push(connection);
        } else {
            l.retain(|&c| c != connection);
        }
    }

    /// A command of `connection` was queued: the thread runs what it has queued. (If the thread cannot be started
    /// the commands wait for the dequeues, which run them.)
    pub(super) fn give(connection: usize) {
        let line = LINE.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<usize>();
            if let Err(e) = std::thread::Builder::new().name("larp-apu-ahead".into()).spawn(move || helper(&rx)) {
                tracing::error!("audio decoder (LARP_APU_AHEAD): no helper thread ({e}); the dequeues run the commands");
            }
            tx
        });
        let _ = line.send(connection);
    }

    fn helper(rx: &mpsc::Receiver<usize>) {
        let fast = helper_fast();
        if fast {
            helper_thread();
        } else {
            // SAFETY: this thread's pseudo handle and a documented priority; then a handle of this thread, kept for
            // the process, to raise it while a dequeue waits for it.
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                let h = OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_INFORMATION, 0, GetCurrentThreadId());
                WORKER.store(h as usize, Relaxed);
            }
        }
        while let Ok(c) = rx.recv() {
            let began = Instant::now();
            loop {
                let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
                if !live.contains(&c) {
                    break;
                }
                // SAFETY: a live connection: its disconnect takes it off `LIVE`, then waits for its `work` lock, which
                // is taken here before `LIVE` is let go (and taken again, `LIVE` checked again, for each command
                // with `fast`).
                let connection = unsafe { &*(c as *const Connection) };
                let mut work = connection.work.lock().unwrap_or_else(|e| e.into_inner());
                drop(live);
                if fast {
                    // One command at a time, the `work` lock let go after each: a dequeue waiting for its result
                    // waits for one decode, not the batch.
                    if !run_next(connection, &mut work, true) {
                        break;
                    }
                } else {
                    while run_next(connection, &mut work, true) {}
                    break;
                }
            }
            RUN[2].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            report(fast);
        }
    }

    /// A dequeue (the title's thread) waits for the thread: raised to normal priority meanwhile (not with `fast`).
    fn waiting(up: bool) {
        let h = WORKER.load(Relaxed);
        if h == 0 {
            return;
        }
        let prio = if up {
            if WAITERS.fetch_add(1, Relaxed) != 0 {
                return;
            }
            THREAD_PRIORITY_NORMAL
        } else {
            if WAITERS.fetch_sub(1, Relaxed) != 1 {
                return;
            }
            THREAD_PRIORITY_BELOW_NORMAL
        };
        // SAFETY: the thread's handle, opened with THREAD_SET_INFORMATION and kept.
        unsafe { SetThreadPriority(h as HANDLE, prio) };
    }

    fn waited_for(began: Instant) {
        let ns = began.elapsed().as_nanos() as u64;
        WAIT[0].fetch_add(1, Relaxed);
        WAIT[1].fetch_add(ns, Relaxed);
        WAIT[2].fetch_max(ns, Relaxed);
    }

    /// A dequeue of `c` found the next result's command not run yet: runs it here, or waits for the thread running
    /// it (`fast`: the thread's way, `LARP_AUDIO_HELPER=fast`).
    pub(super) fn catch_up(c: &Connection, fast: bool) {
        let began = Instant::now();
        if fast {
            // The helper lets the `work` lock go after each command; while it holds it, the command it runs is the
            // next result (queue order), so this waits for that result alone.
            let mut waited = false;
            loop {
                if !lock(c).results.is_empty() {
                    break;
                }
                let work = match c.work.try_lock() {
                    Ok(g) => Some(g),
                    Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
                    Err(std::sync::TryLockError::WouldBlock) => None,
                };
                if let Some(mut work) = work {
                    if lock(c).results.is_empty() {
                        run_next(c, &mut work, false);
                    }
                    break;
                }
                waited = true;
                std::thread::yield_now();
            }
            if waited {
                waited_for(began);
            }
            return;
        }
        let mut work = match c.work.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                // The thread runs this connection's commands now: raised while this waits for it.
                waiting(true);
                let g = c.work.lock().unwrap_or_else(|e| e.into_inner());
                waiting(false);
                waited_for(began);
                g
            }
        };
        if lock(c).results.is_empty() {
            run_next(c, &mut work, false);
        }
    }

    /// Runs the first command of `c` not run yet (the caller holds `work`, the connection's `work` lock); false if
    /// none was waiting.
    pub(super) fn run_next(c: &Connection, work: &mut Work, worker: bool) -> bool {
        let Some((cmd, mut result)) = ({
            let mut st = lock(c);
            let next = st.pending.pop_front();
            st.running = next.is_some();
            next
        }) else {
            return false;
        };
        let stream = result.id.stream as usize;
        let Work { streams, spare, pcm } = work;
        // (The stream was checked at the enqueue; `work` has as many as `state`.)
        if let Some(slot) = streams.get_mut(stream) {
            execute(c, slot, spare, pcm, &cmd, &mut result);
        }
        RUN[usize::from(!worker)].fetch_add(1, Relaxed);
        let mut st = lock(c);
        st.results.push_back(result);
        st.running = false;
        true
    }

    /// Every 5 s: the commands run by the thread and by the title's dequeues, and the dequeues' waits.
    fn report(fast: bool) {
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let Ok(mut last) = LAST.try_lock() else { return };
        let now = Instant::now();
        let Some(then) = *last else {
            *last = Some(now);
            return;
        };
        let secs = now.duration_since(then).as_secs_f64();
        if secs < 5.0 {
            return;
        }
        *last = Some(now);
        let run: [u64; 3] = std::array::from_fn(|i| RUN[i].swap(0, Relaxed));
        let wait: [u64; 3] = std::array::from_fn(|i| WAIT[i].swap(0, Relaxed));
        tracing::info!(
            "audio decoder (LARP_APU_AHEAD; helper {}): commands a second run by the helper {:.0}, by the title's \
             dequeues {:.0}; the helper's ms a second {:.1}; dequeues that waited for it {} ({:.3} ms on average, the \
             longest {:.3} ms)",
            if fast { "Pro Audio" } else { "below normal" },
            run[0] as f64 / secs,
            run[1] as f64 / secs,
            run[2] as f64 / 1e6 / secs,
            wait[0],
            if wait[0] > 0 { wait[1] as f64 / wait[0] as f64 / 1e6 } else { 0.0 },
            wait[2] as f64 / 1e6,
        );
    }
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    // Converted outputs come in one of these sizes; decoding alone has none.
    match (input.process, input.frames_per_output) {
        (DECODE_OPUS, 0) => {}
        (DECODE_CONVERT_OPUS | CONVERT_PCM, 256 | 480 | 512 | 960 | 1024) => {}
        (DECODE_OPUS | DECODE_CONVERT_OPUS | CONVERT_PCM, _) => return E_INVALIDARG,
        (process, _) => {
            tracing::warn!(process, "audio decoder: unknown processing kind");
            return E_NOTIMPL;
        }
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // SAFETY: plain auto-reset event, no name.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            // SAFETY: allocated above with `layout`.
            unsafe { std::alloc::dealloc(memory, layout) };
            return E_OUTOFMEMORY;
        }
        event
    } else {
        std::ptr::null_mut()
    };
    let streams = input.streams as usize;
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder connected"
    );
    // (`LARP_APU_AHEAD` read for decoding connections only.)
    let ahead = input.process == DECODE_OPUS && ahead::on();
    let connection = Box::new(Connection {
        memory,
        layout,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        process: input.process,
        chunk: input.frames_per_output as usize,
        state: Mutex::new(State {
            streams: (0..streams).map(|_| None).collect(),
            spare: std::array::from_fn(|_| Vec::with_capacity(streams)),
            queued: vec![0; streams],
            results: VecDeque::with_capacity(streams * input.commands_per_stream as usize),
            commands: 0,
            dequeued: 0,
            pcm_scratch: vec![0.0; MAX_FRAMES * 2],
            pending: VecDeque::new(),
            running: false,
        }),
        ahead,
        work: Mutex::new(Work {
            streams: if ahead { (0..streams).map(|_| None).collect() } else { Vec::new() },
            spare: std::array::from_fn(|_| Vec::with_capacity(if ahead { streams } else { 0 })),
            pcm: if ahead { vec![0.0; MAX_FRAMES * 2] } else { Vec::new() },
        }),
    });
    if ahead {
        ahead::listed(std::ptr::from_ref(&*connection) as usize, true);
    }
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(Box::into_raw(connection));
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // `LARP_APU_AHEAD=1`: no thread of ours runs its commands from here on; one that took the connection before it
    // left the list holds its `work` lock, so that is waited for before the connection goes.
    // SAFETY: made by `XApuConnect`, not disconnected yet.
    let c = unsafe { &*handle };
    if c.ahead {
        ahead::listed(handle as usize, false);
        drop(c.work.lock().unwrap_or_else(|e| e.into_inner()));
    }
    // SAFETY: made by `XApuConnect`; disconnected once.
    let connection = unsafe { Box::from_raw(handle) };
    if !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { CloseHandle(connection.event) };
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let mut state = lock(connection);
    let stream = id.stream as usize;
    if stream >= state.streams.len() {
        return INVALID_STREAM;
    }
    if state.queued[stream] >= connection.per_stream {
        return QUEUE_FULL;
    }
    let mut result = ApuResult {
        id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    };
    let Some(cmd) = Cmd::read(command, id.kind) else {
        return INVALID_COMMAND;
    };
    // `LARP_APU_AHEAD=1`: queued to run off this thread, in order; a dequeue that finds it not run yet runs it.
    if connection.ahead {
        state.pending.push_back((cmd, result));
        state.queued[stream] += 1;
        state.commands = state.commands.wrapping_add(1);
        if !total.is_null() {
            // SAFETY: optional out parameter.
            unsafe { total.write(state.commands) };
        }
        drop(state);
        ahead::give(handle as usize);
        if id.options & SIGNAL != 0 && !connection.event.is_null() {
            // SAFETY: our event.
            unsafe { SetEvent(connection.event) };
        }
        return S_OK;
    }
    let state_ref = &mut *state;
    execute(connection, &mut state_ref.streams[stream], &mut state_ref.spare, &mut state_ref.pcm_scratch, &cmd, &mut result);
    state.queued[stream] += 1;
    state.commands = state.commands.wrapping_add(1);
    state.results.push_back(result);
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.commands) };
    }
    if id.options & SIGNAL != 0 && !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { SetEvent(connection.event) };
    }
    S_OK
}

/// The first commands of each outcome are logged (CodeFloe #243: music silent while voices and
/// effects play, with nothing in the log): the first packet decoded, and the first 16 refused
/// with what they were.
fn report(id: &CommandId, process: u32, result: &ApuResult) {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    static DECODED: AtomicBool = AtomicBool::new(false);
    static REFUSED: AtomicU32 = AtomicU32::new(0);
    let (kind, stream, error) = (id.kind, id.stream, result.error);
    let (frames, bytes, input) = (result.frames, result.input_length, result.input);
    if error == S_OK {
        if kind == PROCESS && frames > 0 && !DECODED.swap(true, Ordering::Relaxed) {
            tracing::info!(process, frames, bytes, "audio decoder: first packet decoded");
        }
        return;
    }
    if REFUSED.fetch_add(1, Ordering::Relaxed) >= 16 {
        return;
    }
    let head: Vec<u8> = if input.is_null() || bytes == 0 {
        Vec::new()
    } else {
        // SAFETY: the title's input in its connection memory, as decoded above.
        unsafe { std::slice::from_raw_parts(input, (bytes as usize).min(8)) }.to_vec()
    };
    tracing::warn!(
        kind,
        stream,
        process,
        error = format_args!("{error:#x}"),
        bytes,
        head = format_args!("{head:02x?}"),
        "audio decoder: command refused (the first 16 are logged)"
    );
}

/// An active stream: its Opus decoder (decoding kinds) and its converter
/// (converting kinds).
struct Stream {
    decoder: Option<Dec>,
    converter: Option<Converter>,
}

impl Stream {
    fn new(process: u32, channels: u32, start_pitch: f32) -> Option<Stream> {
        if !(1..=2).contains(&channels) {
            return None;
        }
        let channels = channels as usize;
        let decoder = match process {
            CONVERT_PCM => None,
            _ => Some(decoder_for(channels).ok()?),
        };
        let converter = (process != DECODE_OPUS).then(|| Converter::new(channels, start_pitch));
        Some(Stream { decoder, converter })
    }

    fn channels(&self) -> usize {
        match (&self.decoder, &self.converter) {
            (Some(decoder), _) => decoder.channels(),
            (_, Some(converter)) => converter.channels,
            _ => unreachable!("a stream has a decoder or converter"),
        }
    }

    /// A new activation, with no decoded history or queued converted samples.
    fn restart(&mut self, start_pitch: f32) {
        if let Some(converter) = &mut self.converter {
            converter.start_pitch = Converter::initial_pitch(start_pitch);
        }
        self.reset(false);
    }

    /// Back to as activated: the decoder and the converter, or with
    /// `XApuCommandOptions::Decoder` the decoder only.
    fn reset(&mut self, decoder_only: bool) {
        if let Some(d) = &mut self.decoder {
            d.reset_state();
        }
        if let Some(c) = &mut self.converter
            && !decoder_only
        {
            c.reset();
        }
    }

    /// One command of a converting kind: its frames (an Opus packet decoded,
    /// from `first_frame` on and at most `frame_count`, or the title's float
    /// PCM) go into the converter, and a whole output of converted frames
    /// comes out once there is one (all there is, with `Flush`).
    fn convert(
        &mut self,
        connection: &Connection,
        command: &Process,
        pcm: &mut Vec<f32>,
        result: &mut ApuResult,
    ) {
        let Some(converter) = &mut self.converter else {
            result.error = INVALID_STREAM;
            return;
        };
        let channels = converter.channels;
        let (input, input_length) = (command.input, command.input_length);
        let (output, output_length) = (command.output, command.output_length);
        (result.input, result.input_length, result.output) = (input, input_length, output);
        if output.is_null() || (input_length > 0 && input.is_null()) {
            result.error = E_INVALIDARG;
            return;
        }
        if input_length > 0 {
            // SAFETY: non-null `input` in the title's connection memory with `input_length > 0`.
            let bytes = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
            match &mut self.decoder {
                Some(decoder) => {
                    let Some(kept) = decode_into_scratch(
                        decoder,
                        bytes,
                        pcm,
                        command.first_frame,
                        command.frame_count as usize,
                    ) else {
                        result.error = BAD_PACKET;
                        return;
                    };
                    converter.input.extend_from_slice(kept);
                }
                None => {
                    let chunks = bytes.as_chunks::<4>().0;
                    let count = chunks.len() / channels;
                    converter.input.reserve(count * channels);
                    if connection.options & DEINTERLEAVED_INPUT != 0 && channels == 2 {
                        for i in 0..count {
                            converter.input.push(f32::from_le_bytes(chunks[i]));
                            converter.input.push(f32::from_le_bytes(chunks[count + i]));
                        }
                    } else {
                        converter.input.extend(
                            chunks[..count * channels]
                                .iter()
                                .map(|b| f32::from_le_bytes(*b)),
                        );
                    }
                }
            }
        }
        let total_input_frames = converter.input_frames();
        let used = converter.run(command.target_pitch, command.pitch_ramp);
        let used_here = used.min(total_input_frames);

        let chunk = connection.chunk;
        let deinterleaved = connection.options & DEINTERLEAVED_OUTPUT != 0 && channels == 2;
        let ready = converter.output.len() / channels;
        let flush = command.id.options & FLUSH != 0;
        let mut give = if ready >= chunk { chunk } else if flush { ready } else { 0 };
        // Room: a deinterleaved output has its second channel at `chunk`.
        let room = output_length as usize / 4;
        give = give.min(if deinterleaved { room.saturating_sub(chunk).min(chunk) } else { room / channels });
        // SAFETY: inside the title's output buffer of `output_length` bytes
        // (checked against `room` above), written as bytes: it need not be
        // aligned.
        let write = |at: usize, v: f32| unsafe { output.add(at * 4).cast::<[u8; 4]>().write_unaligned(v.to_le_bytes()) };
        // Visit the contiguous spans before removing the whole prefix at once.
        let samples = give * channels;
        let values = converter.output.range(..samples).enumerate();
        if deinterleaved {
            values.for_each(|(i, &v)| write(i / 2 + (i % 2) * chunk, v));
        } else {
            values.for_each(|(i, &v)| write(i, v));
        }
        converter.output.drain(..samples);
        let left = converter.output.len() / channels;
        result.frames = give as u32;
        result.output_length = match (give, deinterleaved) {
            (0, _) => 0,
            (_, true) => ((chunk + give) * 4) as u32,
            _ => (give * channels * 4) as u32,
        };
        result.pitch = converter.pitch;
        result.state = (u32::from(give > 0) * OUTPUT_READY)
            | if left >= chunk { MORE_OUTPUT_AVAILABLE } else { NEED_MORE_INPUT };
        // As u16s: converted frames kept, input frames converted by this
        // command, an internal value, input frames kept unconverted.
        let kept = converter.input_frames() as u64;
        result.state_data = (left as u64).min(0xffff) | (used_here as u64).min(0xffff) << 16 | kept.min(0xffff) << 48;
    }
}

/// `XApuStateOptions`.
const OUTPUT_READY: u32 = 1;
const NEED_MORE_INPUT: u32 = 2;
const MORE_OUTPUT_AVAILABLE: u32 = 4;

/// The pitches the converter takes (1/8 to 8/1).
const PITCHES: std::ops::RangeInclusive<f32> = 0.125..=8.0;

/// A stream's sample-rate converter: `pitch` input frames per output frame,
/// read between neighbouring input frames (linear), the pitch moving toward
/// each command's target by its ramp rate per output frame.
struct Converter {
    channels: usize,
    start_pitch: f32,
    pitch: f32,
    /// Input frames not used up yet (interleaved, starting at `input_head`),
    /// and where in them the next output frame is read.
    input: Vec<f32>,
    input_head: usize,
    pos: f64,
    /// Converted frames not given out yet (interleaved).
    output: VecDeque<f32>,
}

impl Converter {
    fn initial_pitch(pitch: f32) -> f32 {
        if pitch.is_finite() { pitch.clamp(*PITCHES.start(), *PITCHES.end()) } else { 1.0 }
    }

    fn new(channels: usize, start_pitch: f32) -> Converter {
        let start_pitch = Self::initial_pitch(start_pitch);
        Converter {
            channels,
            start_pitch,
            pitch: start_pitch,
            input: Vec::new(),
            input_head: 0,
            pos: 0.0,
            output: VecDeque::new(),
        }
    }

    fn reset(&mut self) {
        self.pitch = self.start_pitch;
        self.input.clear();
        self.input_head = 0;
        self.pos = 0.0;
        self.output.clear();
    }

    fn input_frames(&self) -> usize {
        (self.input.len() - self.input_head) / self.channels
    }

    /// Converts as far as the input reaches (an output frame needs the
    /// input frame after its position); the input frames used up.
    // shortcut: linear interpolation, not the hardware's filter.
    fn run(&mut self, target: f32, ramp: f32) -> usize {
        let channels = self.channels;
        let active = &self.input[self.input_head..];
        let frames = active.len() / channels;
        let target = if target.is_finite() { target.clamp(*PITCHES.start(), *PITCHES.end()) } else { self.pitch };
        let ramp = ramp.abs();
        // The zero-phase 1:1 span needs no per-frame pitch/cursor updates.
        // Keep its iterator expansion out of the general loop's codegen.
        if self.pitch == 1.0 && target == 1.0 && ramp == 0.0 && self.pos.to_bits() == 0 && frames > 1 {
            let used = frames - 1;
            Self::append_unity(&mut self.output, active, used * channels, channels);
            self.input_head += used * channels;
            self.compact_input();
            return used;
        }
        while (self.pos as usize) + 1 < frames {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..channels {
                let (a, b) = (active[i * channels + c], active[(i + 1) * channels + c]);
                self.output.push_back(a + (b - a) * t);
            }
            self.pos += f64::from(self.pitch);
            // No ramp: straight to the target.
            self.pitch = if ramp == 0.0 {
                target
            } else if self.pitch < target {
                (self.pitch + ramp).min(target)
            } else {
                (self.pitch - ramp).max(target)
            };
        }
        let used = (self.pos as usize).min(frames);
        self.input_head += used * channels;
        self.pos -= used as f64;
        self.compact_input();
        used
    }

    /// Retain the original interpolation expression, including its NaN and
    /// signed-zero behavior, while appending a whole span at once.
    #[inline(never)]
    fn append_unity(output: &mut VecDeque<f32>, active: &[f32], samples: usize, channels: usize) {
        output.extend(
            active[..samples]
                .iter()
                .zip(&active[channels..])
                .map(|(&a, &b)| a + (b - a) * 0.0),
        );
    }

    /// Reclaims consumed prefix without shifting on every command: clears
    /// immediately when empty, or compacts once at least half of `input` has
    /// been consumed.
    fn compact_input(&mut self) {
        if self.input_head == 0 {
            return;
        }
        let remaining = self.input.len() - self.input_head;
        if remaining == 0 {
            self.input.clear();
            self.input_head = 0;
        } else if self.input_head * 2 >= self.input.len() {
            self.input.copy_within(self.input_head.., 0);
            self.input.truncate(remaining);
            self.input_head = 0;
        }
    }
}

/// `LARP_VOICE_LOG=<ms>`: every `ms`, a line per active stream with the
/// frames decoded for it since it was activated (`None`: deactivated).
#[cfg(feature = "diagnostics")]
fn opus_log(connection: *const Connection, stream: usize, frames: Option<u32>) {
    use std::collections::BTreeMap;
    use std::time::Instant;
    type Log = (Option<Instant>, BTreeMap<(usize, usize), u64>);
    static LOG: Mutex<Log> = Mutex::new((None, BTreeMap::new()));
    let Some(ms) = super::audio::voice_log_ms() else {
        return;
    };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let key = (connection as usize, stream);
    let Some(frames) = frames else {
        log.1.remove(&key);
        return;
    };
    *log.1.entry(key).or_default() += u64::from(frames);
    if log.0.is_some_and(|t| t.elapsed().as_millis() < ms) {
        return;
    }
    log.0 = Some(Instant::now());
    for (&(connection, stream), &frames) in &log.1 {
        tracing::info!(
            connection = format_args!("{connection:#x}"),
            stream,
            frames,
            "Opus stream position"
        );
    }
}

/// Decodes one Opus packet into `pcm`, returning the requested frame slice
/// (`first_frame..`, at most `max_frames` frames), or `None` on a bad packet.
fn decode_into_scratch<'a>(
    decoder: &mut Dec,
    packet: &[u8],
    pcm: &'a mut Vec<f32>,
    first_frame: u32,
    max_frames: usize,
) -> Option<&'a [f32]> {
    let channels = decoder.channels();
    let needed = MAX_FRAMES * channels;
    if pcm.len() < needed {
        pcm.resize(needed, 0.0);
    }
    let decoded = decoder.decode(packet, MAX_FRAMES, &mut pcm[..needed]).ok()?;
    let first = (first_frame as usize).min(decoded);
    let count = (decoded - first).min(max_frames);
    Some(&pcm[first * channels..(first + count) * channels])
}

/// Decodes one packet into the command's output buffer, keeping the frames
/// from `first_frame` on, at most `frame_count` of them.
fn process(
    decoder: &mut Dec,
    options: u32,
    command: &Process,
    pcm: &mut Vec<f32>,
    result: &mut ApuResult,
) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    // SAFETY: the title's packet in its connection memory.
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
    let max_frames = (command.frame_count as usize).min(output_length as usize / (4 * channels));
    let Some(kept) = decode_into_scratch(decoder, packet, pcm, command.first_frame, max_frames) else {
        result.error = BAD_PACKET;
        return;
    };
    let frames = kept.len() / channels;
    let bytes = kept.len() * 4;
    if bytes > 0 {
        // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
        // writing raw bytes avoids requiring 4-byte alignment on the title's `*mut u8`.
        let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
        if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else {
            for (dst, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(kept) {
                *dst = sample.to_le_bytes();
            }
        }
    }
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let connection = unsafe { &*handle };
    let mut state = lock(connection);
    // `LARP_APU_AHEAD=1`: the next result's command not run yet: run it here, or wait for the thread running it.
    if connection.ahead && state.results.is_empty() && (state.running || !state.pending.is_empty()) {
        drop(state);
        ahead::catch_up(connection, helper_fast());
        state = lock(connection);
    }
    let Some(result) = state.results.pop_front() else {
        return PENDING_RESULTS;
    };
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result.
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: a connection from `XApuConnect`.
    let state = lock(unsafe { &*handle });
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.dequeued) };
    }
    // (`LARP_APU_AHEAD=1`: a queued command's result is there for the dequeue, which runs it if need be.)
    (state.results.len() + state.pending.len() + usize::from(state.running)) as u32
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    fn reference_run(converter: &mut Converter, target: f32, ramp: f32) -> usize {
        let channels = converter.channels;
        let active = &converter.input[converter.input_head..];
        let frames = active.len() / channels;
        let target = if target.is_finite() { target.clamp(*PITCHES.start(), *PITCHES.end()) } else { converter.pitch };
        let ramp = ramp.abs();
        while (converter.pos as usize) + 1 < frames {
            let i = converter.pos as usize;
            let t = (converter.pos - i as f64) as f32;
            for c in 0..channels {
                let (a, b) = (active[i * channels + c], active[(i + 1) * channels + c]);
                converter.output.push_back(a + (b - a) * t);
            }
            converter.pos += f64::from(converter.pitch);
            // No ramp: straight to the target.
            converter.pitch = if ramp == 0.0 {
                target
            } else if converter.pitch < target {
                (converter.pitch + ramp).min(target)
            } else {
                (converter.pitch - ramp).max(target)
            };
        }
        let used = (converter.pos as usize).min(frames);
        converter.input_head += used * channels;
        converter.pos -= used as f64;
        converter.compact_input();
        used
    }


    /// Preserve every output bit and retained cursor across unity/pitched
    /// transitions, short commands, queue wrapping and unusual float inputs.
    #[test]
    fn unity_span_matches_general_conversion_and_retained_state() {
        for channels in [1, 2] {
            for phase in [0.0f64, -0.0, 0.5, 1.25, 7.0] {
                for start_pitch in [0.125, 0.5, 1.0, 8.0] {
                    let mut got = Converter::new(channels, start_pitch);
                    let mut expected = Converter::new(channels, start_pitch);
                    got.pos = phase;
                    expected.pos = phase;
                    let values = [0.0, -0.0, f32::from_bits(1), -f32::from_bits(1),
                        0.25, -0.75, f32::MAX, -f32::MAX, f32::INFINITY,
                        f32::NEG_INFINITY, f32::from_bits(0x7fc01234),
                        f32::from_bits(0x7f801234)];
                    for step in 0..32 {
                        let frames = [0, 1, 2, 256, 960, 1024, 3, 0][step % 8];
                        let input = (0..frames * channels).map(|i| values[(i + step) % values.len()]);
                        got.input.extend(input.clone());
                        expected.input.extend(input);
                        let (target, ramp) = match step % 8 {
                            0..=3 => (1.0, 0.0),
                            4 => (0.5, 0.0),
                            5 => (1.0, 0.125),
                            6 => (f32::NAN, 0.0),
                            _ => (1.0, f32::NAN),
                        };
                        assert_eq!(got.run(target, ramp), reference_run(&mut expected, target, ramp));
                        assert_eq!(got.pitch.to_bits(), expected.pitch.to_bits());
                        assert_eq!(got.pos.to_bits(), expected.pos.to_bits());
                        assert_eq!(got.input_frames(), expected.input_frames());
                        assert!(got.input[got.input_head..].iter().zip(&expected.input[expected.input_head..])
                            .all(|(a,b)| a.to_bits() == b.to_bits()));
                        assert_eq!(got.output.len(), expected.output.len());
                        assert!(got.output.iter().zip(&expected.output).all(|(a,b)| a.to_bits() == b.to_bits()),
                            "channels={channels} phase={phase:?} start_pitch={start_pitch} step={step}");
                        let take = if step % 3 == 0 { got.output.len() / 2 } else { got.output.len() };
                        got.output.drain(..take);
                        expected.output.drain(..take);
                        if step % 13 == 12 {
                            got.reset();
                            expected.reset();
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_converter_follows_its_pitch() {
        // Pitch 1: the input as it is (behind by the one frame it needs).
        let mut c = Converter::new(1, 1.0);
        c.input.extend((0..100).map(|i| i as f32));
        assert_eq!(c.run(1.0, 0.0), 99);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), (0..99).map(|i| i as f32).collect::<Vec<_>>());
        // Pitch 2: every other frame; half as many.
        let mut c = Converter::new(2, 2.0);
        c.input.extend((0..200).flat_map(|i| [i as f32, -(i as f32)]));
        c.run(2.0, 0.0);
        assert_eq!(c.output.len() / 2, 100);
        assert_eq!((c.output[2], c.output[3]), (2.0, -2.0));
        // Pitch 0.5: between frames, twice as many.
        let mut c = Converter::new(1, 0.5);
        c.input.extend([0.0, 1.0, 2.0]);
        c.run(0.5, 0.0);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), [0.0, 0.5, 1.0, 1.5]);
        // A ramp moves the pitch by its rate per output frame, up to the target.
        let mut c = Converter::new(1, 1.0);
        c.input.extend(std::iter::repeat_n(0.0, 50));
        c.run(1.5, 0.01);
        assert!((c.pitch - 1.4).abs() < 0.02 || c.pitch == 1.5, "{}", c.pitch);
        c.input.extend(std::iter::repeat_n(0.0, 500));
        c.run(1.5, 0.01);
        assert_eq!(c.pitch, 1.5);
        // Pitches outside 1/8 to 8 are taken to the nearest.
        assert_eq!(Converter::new(1, 20.0).pitch, 8.0);
    }

    fn connect(process: u32, chunk: u32, options: u32) -> (*mut Connection, *mut u8) {
        let input = ConnectInput { process, streams: 2, commands_per_stream: 4, memory: 0x4_0000, frames_per_output: chunk, options };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        (handle, output.memory.cast())
    }

    fn run(handle: *mut Connection, command: *const CommandId) -> ApuResult {
        assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        unsafe { result.assume_init() }
    }

    fn activate(stream: u32, channels: u32, pitch: f32) -> Activate {
        Activate {
            id: id(ACTIVATE, stream),
            channels,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: pitch,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        }
    }

    /// Float PCM converted at pitch 1 comes out in whole outputs of the
    /// connection's size, the rest kept; `Flush` gives out what there is.
    #[test]
    fn pcm_converts_in_whole_outputs() {
        // A converting kind needs an output size; decoding alone has none.
        let bad = ConnectInput { process: CONVERT_PCM, streams: 1, commands_per_stream: 1, memory: 0x1000, frames_per_output: 300, options: 0 };
        let mut out = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut h = std::ptr::null_mut();
        assert_eq!(XApuConnect(&bad, &mut out, &mut h), E_INVALIDARG);

        for deinterleaved in [false, true] {
            let options = if deinterleaved { DEINTERLEAVED_OUTPUT } else { 0 };
            let (handle, base) = connect(CONVERT_PCM, 256, options);
            let start = activate(0, 2, 1.0);
            let error = run(handle, (&raw const start).cast()).error;
            assert_eq!(error, S_OK);
            // 200 stereo frames: left counts up, right down.
            let frames = 200usize;
            let samples: Vec<f32> = (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect();
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), base, samples.len() * 4) };
            let mut command = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: frames as u32,
                input_length: (samples.len() * 4) as u32,
                input: base,
                output_length: 256 * 2 * 4,
                output: base.wrapping_add(0x1_0000),
            };
            // 199 converted: less than an output, kept.
            let first = run(handle, (&raw const command).cast());
            let (error, given, state, data) = (first.error, first.frames, first.state, first.state_data);
            assert_eq!((error, given, state & NEED_MORE_INPUT), (S_OK, 0, NEED_MORE_INPUT));
            assert_eq!(data & 0xffff, 199, "converted and kept");
            // 399 converted: one output of 256 frames, 143 kept.
            let second = run(handle, (&raw const command).cast());
            let (given, state, data) = (second.frames, second.state, second.state_data);
            assert_eq!((given, state & OUTPUT_READY), (256, OUTPUT_READY));
            assert_eq!(data & 0xffff, 143);
            let frame = |i: usize| {
                // SAFETY: the full output initialized all 512 samples. Borrow only between commands.
                let pcm = unsafe { std::slice::from_raw_parts(base.wrapping_add(0x1_0000).cast::<f32>(), 512) };
                if deinterleaved { (pcm[i], pcm[256 + i]) } else { (pcm[2 * i], pcm[2 * i + 1]) }
            };
            for i in [0, 1, 199, 200, 255] {
                assert_eq!(frame(i), ((i % 200) as f32, -((i % 200) as f32)), "frame {i}");
            }
            // Flush: the 143 kept (and what this command adds) at once.
            command.id.options = FLUSH;
            command.input_length = 0;
            let flushed = run(handle, (&raw const command).cast());
            let (given, bytes) = (flushed.frames, flushed.output_length);
            assert_eq!((given, bytes), (143, 4 * if deinterleaved { 256 + 143 } else { 2 * 143 }));
            assert_eq!(frame(0), (56.0, -56.0));
            assert_eq!(frame(142), (198.0, -198.0));
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// Stereo PCM at unity pitch, including command enqueue and result dequeue.
    /// `cargo test --release -p larp-hle --lib pcm_output_throughput -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark"]
    fn pcm_output_throughput() {
        const FRAMES: u32 = 960;
        const RUNS: u32 = 8192;
        for options in [0, DEINTERLEAVED_OUTPUT] {
            let (handle, base) = connect(CONVERT_PCM, FRAMES, options);
            let start = activate(0, 2, 1.0);
            assert_eq!({ run(handle, (&raw const start).cast()).error }, S_OK);
            // The connection provides zeroed input and a separate output block.
            let command = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: FRAMES,
                input_length: FRAMES * 2 * 4,
                input: base,
                output_length: FRAMES * 2 * 4,
                output: base.wrapping_add(0x1_0000),
            };
            let process = || run(handle, (&raw const command).cast()).frames;
            for _ in 0..64 {
                process();
            }
            let before = std::time::Instant::now();
            let frames: u32 = (0..RUNS).map(|_| process()).sum();
            let elapsed = before.elapsed();
            assert_eq!(frames, RUNS * FRAMES);
            let layout = if options == 0 { "interleaved" } else { "planar" };
            println!("{layout} {FRAMES} frames: {:?} per command", elapsed / RUNS);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// Opus decoded and converted at pitch 2: half the frames, in outputs.
    #[test]
    fn decoded_opus_converts_at_its_pitch() {
        let tone: Vec<f32> = (0..960).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5).collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        let (handle, base) = connect(DECODE_CONVERT_OPUS, 480, 0);
        let start = activate(1, 1, 2.0);
        let error = run(handle, (&raw const start).cast()).error;
        assert_eq!(error, S_OK);
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 2.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 480 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        // 960 frames at pitch 2: 480 out, one whole output.
        let result = run(handle, (&raw const command).cast());
        let (error, frames, pitch) = (result.error, result.frames, result.pitch);
        assert_eq!((error, frames, pitch), (S_OK, 480, 2.0));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decode_convert_opus_drains_and_flushes_empty_input_without_plc() {
        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let (handle, base) = connect(DECODE_CONVERT_OPUS, 256, 0);
        let start = activate(1, 1, 1.0);
        let error = run(handle, (&raw const start).cast()).error;
        assert_eq!(error, S_OK);
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let mut command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 256 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        // First call decodes 960 frames: emits 256, keeps 703 (1 frame held for interpolation).
        let first = run(handle, (&raw const command).cast());
        let (error, frames, state, kept_after_first) = (
            first.error,
            first.frames,
            first.state,
            (first.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_ne!(state & MORE_OUTPUT_AVAILABLE, 0);
        assert!(kept_after_first >= 512, "expected multiple buffered chunks, got {kept_after_first}");

        // Drain with null input and `input_length == 0` must succeed without `E_INVALIDARG` or PLC.
        command.input = std::ptr::null();
        command.input_length = 0;
        let drain_null = run(handle, (&raw const command).cast());
        let (error, frames, kept_after_second) = (
            drain_null.error,
            drain_null.frames,
            (drain_null.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_eq!(kept_after_second, kept_after_first - 256);

        // Drain with non-null input and `input_length == 0` must NOT invoke Opus PLC.
        command.input = base;
        let drain_empty = run(handle, (&raw const command).cast());
        let (error, frames, kept_after_third) = (
            drain_empty.error,
            drain_empty.frames,
            (drain_empty.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_eq!(kept_after_third, kept_after_second - 256);

        // FLUSH with null empty input drains the exact tail and leaves 0 buffered frames.
        command.id.options = FLUSH;
        command.input = std::ptr::null();
        let flushed = run(handle, (&raw const command).cast());
        let (error, frames, left) = (
            flushed.error,
            flushed.frames,
            (flushed.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames, left), (S_OK, kept_after_third, 0));

        // Non-zero length with null input is still rejected.
        command.id.options = 0;
        command.input_length = 4;
        let bad = run(handle, (&raw const command).cast());
        assert_eq!({ bad.error }, E_INVALIDARG);

        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        // 256 mono/stereo streams, two commands each, as the title connects.
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
            S_OK
        );

        // A 20 ms stereo packet of a 440 Hz tone.
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let process = Process {
            id: id(PROCESS, 3),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        assert_eq!(total, 2);
        // Two results queued for stream 3: its queue is full.
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 2);

        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let first = unsafe { result.assume_init() };
        let (kind, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let decoded = unsafe { result.assume_init() };
        let (kind, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
        // SAFETY: the decoder wrote 960 stereo frames there.
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|s| s * s).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(
            XApuDequeueResult(handle, result.as_mut_ptr()),
            PENDING_RESULTS
        );
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        // A process on a stream that was never activated fails in its result.
        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let error = unsafe { result.assume_init() }.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| {
                let phase = (i / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if i % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
            let base = output.memory.cast::<u8>();

            // Invalid channel counts fail cleanly without activating the stream.
            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const bad).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            // Activate two identical stereo decoders so aligned and unaligned outputs match bit-for-bit.
            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, S_OK);
            }

            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001); // 1 mod 4: misaligned for f32

            for (stream, out_ptr, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32), // zero frames at misaligned ptr
            ] {
                let proc_cmd = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_ptr,
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const proc_cmd).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let decoded = unsafe { res.assume_init() };
                let (err, frames, len) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, len), (S_OK, frame_count, frame_count * 8));
            }

            // SAFETY: both output regions are inside connection memory and hold 960 * 8 bytes.
            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    #[test]
    fn reactivation_resets_converter_and_keeps_its_allocations() {
        let (handle, _) = connect(CONVERT_PCM, 256, 0);
        let start = activate(0, 2, 0.5);
        assert_eq!({ run(handle, (&raw const start).cast()).error }, S_OK);
        // SAFETY: the connection remains alive until the final disconnect.
        let connection = unsafe { &*handle };
        let (stream_at, input_at, output_at, input_room, output_room) = {
            let mut state = lock(connection);
            assert_eq!(state.pcm_scratch.len(), MAX_FRAMES * 2);
            assert!(state.results.capacity() >= 8);
            let stream = state.streams[0].as_deref_mut().unwrap();
            let stream_at = stream as *mut Stream;
            let c = stream.converter.as_mut().unwrap();
            c.input.extend([0.25; 32]);
            c.input_head = 8;
            c.output.extend([0.5; 32]);
            c.pos = 0.25;
            c.pitch = 0.25;
            (stream_at, c.input.as_ptr(), c.output.as_slices().0.as_ptr(), c.input.capacity(), c.output.capacity())
        };
        let stop = id(DEACTIVATE, 0);
        assert_eq!({ run(handle, &stop).error }, S_OK);
        assert_eq!(lock(connection).spare[1].len(), 1);
        let start = activate(0, 2, 0.75);
        assert_eq!({ run(handle, (&raw const start).cast()).error }, S_OK);
        {
            let state = lock(connection);
            let stream = state.streams[0].as_deref().unwrap();
            assert_eq!(stream as *const Stream, stream_at.cast_const());
            let c = stream.converter.as_ref().unwrap();
            assert!(c.input.is_empty() && c.output.is_empty());
            assert_eq!(c.input_head, 0, "the #1585 compaction cursor resets too");
            assert_eq!((c.start_pitch, c.pitch, c.pos), (0.75, 0.75, 0.0));
            assert_eq!((c.input.as_ptr(), c.output.as_slices().0.as_ptr()), (input_at, output_at));
            assert_eq!((c.input.capacity(), c.output.capacity()), (input_room, output_room));
        }
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn inactive_streams_are_bounded_and_kept_by_channels() {
        for process in [DECODE_OPUS, DECODE_CONVERT_OPUS, CONVERT_PCM] {
            let (handle, _) = connect(process, if process == DECODE_OPUS { 0 } else { 256 }, 0);
            // SAFETY: a live connection from connect.
            let connection = unsafe { &*handle };
            let rooms = lock(connection).spare.each_ref().map(Vec::capacity);
            let mut first = [[std::ptr::null(); 2]; 2];
            for cycle in 0..8 {
                for channels in 1..=2 {
                    for index in 0..2 {
                        let start = activate(index, channels, 1.0);
                        assert_eq!({ run(handle, (&raw const start).cast()).error }, S_OK);
                        let state = lock(connection);
                        let stream = state.streams[index as usize].as_deref().unwrap();
                        assert_eq!(stream.channels(), channels as usize);
                        if cycle == 0 { first[channels as usize - 1][index as usize] = stream as *const Stream; }
                        else { assert!(first[channels as usize - 1].contains(&(stream as *const Stream))); }
                    }
                    for index in 0..2 {
                        let stop = id(DEACTIVATE, index);
                        assert_eq!({ run(handle, &stop).error }, S_OK);
                        assert_eq!({ run(handle, &stop).error }, S_OK, "a repeated stop adds no duplicate");
                    }
                    let state = lock(connection);
                    assert_eq!(state.spare[channels as usize - 1].len(), 2);
                    assert_eq!(state.spare.each_ref().map(Vec::capacity), rooms);
                }
            }
            let invalid = activate(0, 3, 1.0);
            assert_eq!({ run(handle, (&raw const invalid).cast()).error }, E_INVALIDARG);
            assert_eq!(lock(connection).spare.each_ref().map(Vec::len), [2, 2]);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    #[test]
    fn a_restarted_opus_decoder_matches_a_fresh_stream() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        let mut used = Stream::new(DECODE_CONVERT_OPUS, 2, 0.5).unwrap();
        let mut actual = vec![0.0; MAX_FRAMES * 2];
        used.decoder.as_mut().unwrap().decode(&packet[..n], MAX_FRAMES, &mut actual).unwrap();
        used.restart(2.0);
        let mut fresh = Stream::new(DECODE_CONVERT_OPUS, 2, 2.0).unwrap();
        let mut expected = vec![0.0; MAX_FRAMES * 2];
        let a = used.decoder.as_mut().unwrap().decode(&packet[..n], MAX_FRAMES, &mut actual).unwrap();
        let b = fresh.decoder.as_mut().unwrap().decode(&packet[..n], MAX_FRAMES, &mut expected).unwrap();
        assert_eq!(a, b);
        assert_eq!(&actual[..a * 2], &expected[..b * 2]);
    }

    #[test]
    fn converter_compacts_input_lazily_and_reuses_capacity() {
        let mut conv = Converter::new(2, 1.0);
        for f in 0..8 {
            conv.input.push(f as f32);
            conv.input.push(-(f as f32));
        }
        let cap_before = conv.input.capacity();
        // Advance halfway: input_head < len / 2 until consumed >= len / 2.
        let used = conv.run(1.0, 0.0);
        assert_eq!(used, 7);
        assert_eq!(conv.input_head, 0, ">= half consumed should trigger compaction");
        assert_eq!(conv.input_frames(), 1);
        assert_eq!(&conv.input, &[7.0, -7.0]);
        assert_eq!(conv.input.capacity(), cap_before);

        // Append lots so remaining keeps input_head < half, then check output consistency.
        for f in 8..20 {
            conv.input.push(f as f32);
            conv.input.push(-(f as f32));
        }
        conv.input_head = 0;
        // Consume only 2 of 13 frames by temporarily checking compact_input threshold directly.
        conv.input_head = 4; // 4 < 26 / 2
        conv.compact_input();
        assert_eq!(conv.input_head, 4, "prefix under half stays unshifted");
        assert_eq!(conv.input_frames(), 11);

        conv.reset();
        assert_eq!(conv.input_head, 0);
        assert_eq!(conv.input_frames(), 0);
        assert!(conv.output.is_empty());
    }

    #[test]
    fn decode_into_scratch_reuses_buffer_without_shrinking() {
        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let mut decoder = Dec::Pure(OpusDecoder::new(48_000, 1).unwrap());
        let mut scratch = Vec::new();
        let first_len = decode_into_scratch(&mut decoder, &packet[..n], &mut scratch, 0, 960)
            .expect("first decode")
            .len();
        assert_eq!(first_len, 960);
        let cap = scratch.capacity();
        let ptr = scratch.as_ptr();
        assert!(cap >= MAX_FRAMES);

        let second = decode_into_scratch(&mut decoder, &packet[..n], &mut scratch, 10, 100)
            .expect("second decode");
        assert_eq!(second.len(), 100);
        assert_eq!(scratch.capacity(), cap);
        assert_eq!(scratch.as_ptr(), ptr, "scratch buffer should be reused in place");
    }
}

/// `LARP_OPUS=lib` (ported from Bandaid 1.0.7) must give the title the samples opus-pure gives it. Opus is a
/// bit-exact format only for SILK; CELT is float on both sides, so the CELT and hybrid samples are compared to a
/// tolerance (the one `LARP_OPUS=check` uses, 1e-3, and 60 dB over a whole stream). Bandaid has no such test.
#[cfg(test)]
mod opus_tests {
    use super::*;
    use opus_pure::{Application, Bandwidth, OpusEncoder, Signal};

    /// A second of a signal: tones that move, noise, and a voice-like buzz under an envelope; `channels` apart.
    fn signal(channels: usize, seed: u32) -> Vec<f32> {
        let mut x = seed | 1;
        let mut noise = move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as f32 / u32::MAX as f32 - 0.5
        };
        let tau = std::f32::consts::TAU;
        (0..48_000)
            .flat_map(|i| {
                let t = i as f32 / 48_000.0;
                let tone = (t * 440.0 * tau).sin() * 0.3 + (t * (900.0 + 600.0 * t) * tau).sin() * 0.15;
                let buzz = (1..12).map(|h| (t * 140.0 * h as f32 * tau).sin() / h as f32).sum::<f32>()
                    * 0.2
                    * (0.5 + 0.5 * (t * 3.0 * tau).sin());
                let n = noise() * 0.05;
                (0..channels).map(move |c| if c == 0 { tone + n + buzz * 0.5 } else { tone * 0.5 - n + buzz })
            })
            .collect()
    }

    /// The packets of `signal` coded at `frame` frames each by opus-pure's encoder as asked.
    fn packets(channels: usize, app: Application, bitrate: i32, frame: usize, kind: Option<(Signal, Bandwidth)>) -> Vec<Vec<u8>> {
        let mut encoder = OpusEncoder::new(48_000, channels, app).unwrap();
        encoder.bitrate_bps = bitrate;
        if let Some((s, b)) = kind {
            encoder.signal_type = Some(s);
            encoder.force_bandwidth = Some(b);
        }
        let pcm = signal(channels, bitrate as u32 ^ frame as u32);
        let mut out = vec![0u8; opus_pure::MAX_PACKET_BYTES];
        pcm.chunks_exact(frame * channels)
            .map(|block| {
                let n = encoder.encode(block, frame, &mut out).unwrap();
                out[..n].to_vec()
            })
            .collect()
    }

    fn pure(channels: usize) -> Dec {
        Dec::Pure(OpusDecoder::new(48_000, channels).unwrap())
    }

    fn lib(channels: usize) -> Dec {
        Dec::Lib(larp_opus::Decoder::new(48_000, channels).unwrap())
    }

    /// Each packet of `packets` through `d`: its samples, or none if refused.
    fn run(d: &mut Dec, packets: &[Vec<u8>]) -> Vec<Option<Vec<f32>>> {
        packets
            .iter()
            .map(|p| {
                let mut pcm = vec![0f32; MAX_FRAMES * d.channels()];
                d.decode(p, MAX_FRAMES, &mut pcm).ok().map(|n| pcm[..n * d.channels()].to_vec())
            })
            .collect()
    }

    #[test]
    fn libopus_decodes_as_opus_pure_does() {
        let configs: &[(Application, i32, usize, Option<(Signal, Bandwidth)>)] = &[
            // CELT, fullband, at 20, 10, 5 and 2.5 ms, rich and lean.
            (Application::Audio, 128_000, 960, Some((Signal::Music, Bandwidth::Fullband))),
            (Application::Audio, 64_000, 480, Some((Signal::Music, Bandwidth::Fullband))),
            (Application::Audio, 48_000, 240, Some((Signal::Music, Bandwidth::Fullband))),
            (Application::RestrictedLowDelay, 96_000, 120, None),
            // Multi-frame packets (40 and 60 ms).
            (Application::Audio, 32_000, 1920, Some((Signal::Music, Bandwidth::Fullband))),
            (Application::Audio, 24_000, 2880, None),
            // SILK, narrow- and wideband; hybrid (superwideband speech).
            (Application::Voip, 10_000, 960, Some((Signal::Voice, Bandwidth::Narrowband))),
            (Application::Voip, 20_000, 960, Some((Signal::Voice, Bandwidth::Wideband))),
            (Application::Voip, 24_000, 960, Some((Signal::Voice, Bandwidth::Superwideband))),
            (Application::Voip, 36_000, 960, Some((Signal::Voice, Bandwidth::Fullband))),
            // The encoder's own choices.
            (Application::Audio, 16_000, 960, None),
            (Application::Voip, 48_000, 960, None),
        ];
        for channels in [1usize, 2] {
            for (k, &(app, bitrate, frame, kind)) in configs.iter().enumerate() {
                let packets = packets(channels, app, bitrate, frame, kind);
                let (a, b) = (run(&mut pure(channels), &packets), run(&mut lib(channels), &packets));
                let (mut signal, mut error, mut worst) = (0f64, 0f64, 0f32);
                for (i, (x, y)) in a.iter().zip(&b).enumerate() {
                    let at = format!("{channels} channels, config {k}, packet {i} ({} bytes)", packets[i].len());
                    let (Some(x), Some(y)) = (x, y) else {
                        panic!("{at}: opus-pure {:?}, libopus {:?}", x.as_ref().map(Vec::len), y.as_ref().map(Vec::len));
                    };
                    assert_eq!(x.len(), y.len(), "{at}: frames");
                    for (p, q) in x.iter().zip(y) {
                        assert!(p.is_finite() && q.is_finite(), "{at}");
                        signal += f64::from(*p) * f64::from(*p);
                        error += f64::from(p - q) * f64::from(p - q);
                        worst = worst.max((p - q).abs());
                    }
                }
                let snr = 10.0 * (signal / error.max(1e-30)).log10();
                assert!(worst <= 1e-3, "{channels} channels, config {k}: worst sample apart by {worst}, {snr:.1} dB");
                assert!(snr >= 60.0, "{channels} channels, config {k}: {snr:.1} dB, worst {worst}");
            }
        }
    }

    /// Packets the format forbids are refused by both (RFC 6716 3.4).
    #[test]
    fn libopus_refuses_what_opus_pure_refuses() {
        let bad: &[&[u8]] = &[
            // Code 1 (two frames of equal size) with an odd payload.
            &[0xF9, 1, 2, 3],
            // Code 2 with a first frame longer than the packet.
            &[0xFA, 200, 1, 2],
            // Code 3 with no frame count byte, and with zero frames.
            &[0xFB],
            &[0xFB, 0x00],
            // Code 3, 49 frames of 20 ms (over 120 ms).
            &[0xFB, 49, 0, 0],
        ];
        for channels in [1usize, 2] {
            for p in bad {
                let mut pcm = vec![0f32; MAX_FRAMES * channels];
                let a = pure(channels).decode(p, MAX_FRAMES, &mut pcm);
                let b = lib(channels).decode(p, MAX_FRAMES, &mut pcm);
                assert!(a.is_err() && b.is_err(), "{p:02x?}: opus-pure {a:?}, libopus {b:?}");
            }
        }
    }

    /// A few Opus packets: CELT silence (20 ms) and SILK, hybrid and CELT frames of noise bytes (may be refused);
    /// the decoder's state after them is what a reset has to undo.
    fn odd_packets() -> Vec<Vec<u8>> {
        let mut v = vec![vec![0xF8, 0xFF, 0xFE]];
        let mut x: u32 = 0x1234_5678;
        for toc in [0x08u8, 0x78, 0xF8] {
            let mut p = vec![toc];
            for _ in 0..60 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                p.push(x as u8);
            }
            v.push(p);
        }
        v.extend(packets(2, Application::Audio, 64_000, 960, None).into_iter().take(5));
        v
    }

    /// Bandaid's `a_reset_decoder_decodes_as_a_new_one`, for both decoders: a decoder reset after use decodes as a
    /// new one, bit for bit, so a kept decoder ([`decoder_for`]) is as good as a new one.
    #[test]
    fn a_reset_decoder_decodes_as_a_new_one() {
        for channels in [1usize, 2] {
            for make in [pure, lib] {
                let packets = odd_packets();
                let fresh = run(&mut make(channels), &packets);
                let mut used = make(channels);
                let _ = run(&mut used, &packets);
                let _ = run(&mut used, &packets);
                used.reset_state();
                let second = run(&mut used, &packets);
                assert_eq!(fresh.len(), second.len());
                for (a, b) in fresh.iter().zip(&second) {
                    let same = match (a, b) {
                        (Some(a), Some(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits()),
                        (None, None) => true,
                        _ => false,
                    };
                    assert!(same, "channels {channels}");
                }
            }
        }
    }

    /// `LARP_OPUS` unset: opus-pure, as before, and no decoder is kept.
    #[test]
    fn the_opus_switch_is_off_unless_set() {
        if std::env::var_os("LARP_OPUS").is_none() {
            assert_eq!(opus_mode(), 0);
            assert!(matches!(Dec::new(48_000, 2), Ok(Dec::Pure(_))));
        }
    }
}

/// `LARP_APU_AHEAD=1` (ported from Bandaid 1.0.7): the results the title dequeues, their order and the samples they
/// hold are those of the commands run inside the enqueue, whoever runs them (the helper thread, the dequeue, or
/// both in turn) and with either way of waiting for the helper; and a connection disconnected with commands still
/// queued goes without the helper touching it. Bandaid has no such test.
#[cfg(test)]
mod ahead_tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    const STREAMS: u32 = 3;

    /// A decoding connection; with `ahead` as `XApuConnect` makes it under `LARP_APU_AHEAD=1` (read once a process,
    /// so set here by hand).
    fn connect(ahead: bool) -> (*mut Connection, *mut u8) {
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: STREAMS,
            commands_per_stream: 16,
            memory: 0x20_0000,
            frames_per_output: 0,
            options: DEINTERLEAVED_OUTPUT,
        };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        // SAFETY: just made, not shared yet.
        let c = unsafe { &mut *handle };
        if ahead && !c.ahead {
            c.ahead = true;
            let work = c.work.get_mut().unwrap();
            work.streams = (0..STREAMS).map(|_| None).collect();
            work.spare = std::array::from_fn(|_| Vec::with_capacity(STREAMS as usize));
            work.pcm = vec![0.0; MAX_FRAMES * 2];
            ahead::listed(handle as usize, true);
        }
        (handle, output.memory.cast())
    }

    /// Ten 20 ms stereo packets, ten mono, and one the format forbids (index 20).
    fn packets() -> Vec<Vec<u8>> {
        let mut v = Vec::new();
        for channels in [2usize, 1] {
            let mut encoder = OpusEncoder::new(48_000, channels, Application::Audio).unwrap();
            encoder.bitrate_bps = 64_000;
            let mut out = [0u8; 1500];
            for k in 0..10 {
                let pcm: Vec<f32> = (0..960)
                    .flat_map(|i| {
                        let t = (k * 960 + i) as f32 / 48_000.0;
                        (0..channels).map(move |c| (t * (440.0 + 110.0 * c as f32) * std::f32::consts::TAU).sin() * 0.4)
                    })
                    .collect();
                let n = encoder.encode(&pcm, 960, &mut out).unwrap();
                v.push(out[..n].to_vec());
            }
        }
        v.push(vec![0xFB]);
        v
    }

    #[derive(Clone, Copy)]
    enum C {
        On(u32, u32),
        Run { stream: u32, packet: usize, first: u32, count: u32 },
        Plain(u32, u32, u32),
    }

    /// Activations, decodes on three streams, a decoder reset, a notify, a part of a packet, a decode on a
    /// deactivated stream, a packet refused, activations refused.
    fn script() -> Vec<C> {
        let run = |stream, packet| C::Run { stream, packet, first: 0, count: 960 };
        let mut v = vec![
            C::On(0, 2),
            C::On(1, 1),
            C::On(2, 2),
            run(0, 0),
            run(1, 10),
            run(0, 1),
            run(1, 11),
            run(2, 5),
            C::Plain(RESET, 0, RESET_DECODER),
            run(0, 2),
            C::Plain(NOTIFY, 1, 0),
            C::Run { stream: 1, packet: 12, first: 100, count: 300 },
            C::Plain(DEACTIVATE, 2, 0),
            run(2, 3),
            run(0, 20),
            C::On(0, 2),
            C::On(2, 3),
        ];
        for k in 3..10 {
            v.push(run(0, k));
            v.push(run(1, 10 + k));
        }
        v.push(C::Plain(DEACTIVATE, 0, 0));
        v.push(C::Plain(DEACTIVATE, 1, 0));
        v
    }

    /// Enqueues command `k`, `c`, its packet and output at places of its own in the connection memory at `base`.
    fn enqueue(handle: *mut Connection, base: *mut u8, k: usize, c: C, packets: &[Vec<u8>]) {
        let id = |kind, stream, options| CommandId { kind, stream, sequence: k as u32, options, context: k as u64 };
        let null = std::ptr::null_mut();
        let r = match c {
            C::On(stream, channels) => {
                let a = Activate {
                    id: id(ACTIVATE, stream, 0),
                    channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                XApuEnqueueCommand(handle, (&raw const a).cast(), null)
            }
            C::Run { stream, packet, first, count } => {
                let p = &packets[packet];
                let input = base.wrapping_add(k * 0x1000);
                // SAFETY: inside the connection memory.
                unsafe { std::ptr::copy_nonoverlapping(p.as_ptr(), input, p.len()) };
                let command = Process {
                    id: id(PROCESS, stream, 0),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: first,
                    frame_count: count,
                    input_length: p.len() as u32,
                    input,
                    output_length: 960 * 2 * 4,
                    output: base.wrapping_add(0x8_0000 + k * 0x2000),
                };
                XApuEnqueueCommand(handle, (&raw const command).cast(), null)
            }
            C::Plain(kind, stream, options) => {
                let plain = id(kind, stream, options);
                XApuEnqueueCommand(handle, &raw const plain, null)
            }
        };
        assert_eq!(r, S_OK, "command {k}");
    }

    /// A result as the title sees it: kind, stream, sequence, error, frames, output bytes, state, state data, pitch,
    /// and the output.
    type Seen = (u32, u32, u32, HRESULT, u32, u32, u32, u64, u32, Vec<u8>);

    /// Dequeues one result; `fast`: the dequeue's way of waiting under `LARP_AUDIO_HELPER=fast` first, else the
    /// way the process's switch says.
    fn dequeue(handle: *mut Connection, fast: Option<bool>) -> Seen {
        // SAFETY: a live connection.
        let c = unsafe { &*handle };
        if let Some(fast) = fast
            && c.ahead
            && lock(c).results.is_empty()
        {
            ahead::catch_up(c, fast);
        }
        let mut r = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, r.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let r = unsafe { r.assume_init() };
        let (id, output, length) = (r.id, r.output, r.output_length);
        let bytes = if output.is_null() || length == 0 {
            Vec::new()
        } else {
            // SAFETY: the output the command wrote, in the connection memory.
            unsafe { std::slice::from_raw_parts(output, length as usize) }.to_vec()
        };
        (id.kind, id.stream, id.sequence, r.error, r.frames, length, r.state, r.state_data, r.pitch.to_bits(), bytes)
    }

    /// Waits until the helper has run every queued command of `handle`.
    fn settle(handle: *mut Connection) {
        // SAFETY: a live connection.
        let c = unsafe { &*handle };
        let began = std::time::Instant::now();
        while {
            let st = lock(c);
            !st.pending.is_empty() || st.running
        } {
            assert!(began.elapsed().as_secs() < 30, "the helper did not run the commands");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// The script on a connection: `ahead` or not; mode 0 every command enqueued, then every result dequeued; 1 the
    /// same, the dequeue as `XApuDequeueResult` does it; 2 the dequeue waiting the `fast` way; 3 the helper let run
    /// them all first; 4 each result dequeued after its enqueue.
    fn run(ahead: bool, mode: u8, packets: &[Vec<u8>], script: &[C]) -> Vec<Seen> {
        let (handle, base) = connect(ahead);
        let mut seen = Vec::new();
        if mode == 4 {
            for (k, &c) in script.iter().enumerate() {
                enqueue(handle, base, k, c, packets);
                seen.push(dequeue(handle, None));
            }
        } else {
            for (k, &c) in script.iter().enumerate() {
                enqueue(handle, base, k, c, packets);
            }
            let mut total = 0;
            assert_eq!(XApuGetResultCount(handle, &mut total) as usize, script.len(), "mode {mode}");
            if mode == 3 {
                settle(handle);
            }
            for _ in 0..script.len() {
                seen.push(dequeue(handle, (mode == 2).then_some(true)));
            }
            assert_eq!(XApuGetResultCount(handle, &mut total), 0);
            assert_eq!(total as usize, script.len());
            let mut r = std::mem::MaybeUninit::<ApuResult>::zeroed();
            assert_eq!(XApuDequeueResult(handle, r.as_mut_ptr()), PENDING_RESULTS);
        }
        assert_eq!(XApuDisconnect(handle), S_OK);
        seen
    }

    #[test]
    fn ahead_results_are_those_of_the_enqueue() {
        let (packets, script) = (packets(), script());
        let want = run(false, 0, &packets, &script);
        assert_eq!(want.len(), script.len());
        let errors: Vec<HRESULT> = want.iter().map(|s| s.3).collect();
        for e in [BAD_PACKET, ALREADY_ACTIVE, INVALID_STREAM, E_INVALIDARG] {
            assert!(errors.contains(&e), "the script has a result {e:#x}");
        }
        assert_eq!(want.iter().filter(|s| s.4 == 960).count(), 20, "whole packets decoded");
        assert!(want.iter().any(|s| s.4 == 300), "the part of a packet");
        for (k, s) in want.iter().enumerate() {
            assert_eq!(s.2 as usize, k, "results in command order");
        }
        for mode in 1..=4 {
            for round in 0..3 {
                let got = run(true, mode, &packets, &script);
                assert_eq!(got.len(), want.len());
                for (k, (a, b)) in want.iter().zip(&got).enumerate() {
                    let head = |s: &Seen| (s.0, s.1, s.2, s.3, s.4, s.5, s.6, s.7, s.8, s.9.len());
                    assert!(a == b, "mode {mode} round {round}, result {k}: {:?} against {:?}", head(a), head(b));
                }
            }
        }
    }

    #[test]
    fn a_connection_disconnected_with_commands_queued_goes_safely() {
        let packets = packets();
        for round in 0..20 {
            let (handle, base) = connect(true);
            enqueue(handle, base, 0, C::On(0, 2), &packets);
            for k in 1..16 {
                enqueue(handle, base, k, C::Run { stream: 0, packet: k % 10, first: 0, count: 960 }, &packets);
            }
            if round % 2 == 1 {
                std::thread::yield_now();
            }
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
        // The helper still serves the connections after.
        let (handle, base) = connect(true);
        enqueue(handle, base, 0, C::On(1, 1), &packets);
        enqueue(handle, base, 1, C::Run { stream: 1, packet: 10, first: 0, count: 960 }, &packets);
        assert_eq!(dequeue(handle, None).3, S_OK);
        let decoded = dequeue(handle, None);
        assert_eq!((decoded.3, decoded.4), (S_OK, 960));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    /// With `LARP_APU_AHEAD` and `LARP_AUDIO_HELPER` unset, every connection runs its commands inside the enqueue.
    #[test]
    fn the_ahead_switches_are_off_unless_set() {
        if std::env::var_os("LARP_APU_AHEAD").is_none() {
            assert!(!ahead::on());
            let (handle, _) = connect(false);
            // SAFETY: a live connection.
            assert!(!unsafe { &*handle }.ahead);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
        if std::env::var_os("LARP_AUDIO_HELPER").is_none() {
            assert!(!helper_fast());
        }
    }
}

/// Sizes and offsets as the console lays them out.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ConnectInput, 24, {
            process: 0, streams: 4, commands_per_stream: 8, memory: 12, frames_per_output: 16, options: 20,
        });
        assert_layout!(ConnectOutput, 16, { memory: 0, result_event: 8 });
        assert_layout!(CommandId, 24, { kind: 0, stream: 4, sequence: 8, options: 12, context: 16 });
        assert_layout!(Activate, 56, {
            id: 0, channels: 24, init_length: 28, init: 32, start_pitch: 40, processing_length: 44,
            processing: 48,
        });
        assert_layout!(Process, 64, {
            id: 0, pitch_ramp: 24, target_pitch: 28, first_frame: 32, frame_count: 36,
            input_length: 40, input: 44, output_length: 52, output: 56,
        });
        assert_layout!(ApuResult, 80, {
            id: 0, state: 24, state_data: 28, usec: 36, error: 44, frames: 48, output_length: 52,
            output: 56, pitch: 64, input_length: 68, input: 72,
        });
    }
}
