//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono 1024-sample convolution streams are computed on the CPU using
//! partitioned frequency-domain convolution ([`convolution`]) with a 1024-point
//! real-to-complex and complex-to-real FFT ([`fft`]). Unsupported stream kinds,
//! channel counts, or block sizes output silence.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{Ordering, fence};
use std::sync::{Mutex, OnceLock};

mod convolution;
mod fft;

use convolution::ConvolutionState;

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

const BLOCK_SIZE: usize = 1024;

/// Whether the CPU convolution reverb is enabled. Read once so the audio
/// command path does not query the process environment for every block.
/// On unless an off word turns it off ([`larp_core::switch::asked`]).
fn reverb_enabled_value(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in("LARP_DSP_REVERB", value).unwrap_or(true)
}

fn reverb_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let enabled = reverb_enabled_value(std::env::var_os("LARP_DSP_REVERB").as_deref());
        if !enabled {
            tracing::info!("audio DSP: CPU convolution reverb disabled; passing dry input through");
        }
        enabled
    })
}

/// Dry bypass for a convolution stream, preserving the DSP command's gain ramp.
fn dry_passthrough(input: &[f32], output: &mut [f32], gains: [f32; 2]) {
    let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
    for i in 0..BLOCK_SIZE {
        output[i] = input[i] * (gains[0] + gain_step * i as f32);
    }
}

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: u32,
    completed: u32,
    reserved: u32,
    result: HRESULT,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<Status>,
    convolution: Option<ConvolutionState>,
    /// `LARP_DSP_AHEAD=1` (convolution streams only, [`ahead`]): the convolution and the one block submitted and not
    /// computed yet are in `inner`, computed by a thread of ours after the submit; `convolution` is `None` then.
    /// Otherwise `inner` is empty and unused.
    ahead: bool,
    inner: Mutex<(Option<ConvolutionState>, Option<ahead::Job>)>,
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    let convolution = ConvolutionState::from_desc(desc);
    // (`LARP_DSP_AHEAD` read for convolution streams only.)
    let ahead = convolution.is_some() && ahead::on();
    let (convolution, inner) = if ahead { (None, convolution) } else { (convolution, None) };
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        }),
        convolution,
        ahead,
        inner: Mutex::new((inner, None)),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(&*new.status);
        let raw = Box::into_raw(new);
        if ahead {
            ahead::listed(raw as usize, true);
        }
        stream.write(raw);
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // `LARP_DSP_AHEAD=1`: no thread of ours computes for it from here on; one that took it before it left the list
    // holds its `inner` lock, so that is waited for before the stream goes (a block not computed yet is dropped).
    // SAFETY: made by `XDspActivate`, not deactivated yet.
    let s = unsafe { &*stream };
    if s.ahead {
        ahead::listed(stream as usize, false);
        drop(s.inner.lock().unwrap_or_else(|e| e.into_inner()));
    }
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Processes one block and publishes completion: mono 1024-sample convolution
/// runs on the CPU; unsupported modes write silence.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // `LARP_DSP_AHEAD=1`: a convolution stream's block is computed after the submit by a thread of ours.
    // SAFETY: a stream from `XDspActivate`, the title's command (shared: the thread may hold the stream too).
    let (s, c) = unsafe { (&*stream, &*command) };
    if s.ahead {
        let next = ahead::submit(s, stream as usize, c);
        if !ticket.is_null() {
            // SAFETY: optional out parameter.
            unsafe { ticket.write(next) };
        }
        return S_OK;
    }
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (stream, command) = unsafe { (&mut *stream, &*command) };
    if !command.output.is_null() {
        if let Some(conv) = stream.convolution.as_mut()
            && !command.input.is_null()
        {
            // SAFETY: mono 1024-sample convolution stream; title provides one
            // `BLOCK_SIZE` input block and one `BLOCK_SIZE` output block.
            let (input, output) = unsafe {
                (
                    std::slice::from_raw_parts(command.input, BLOCK_SIZE),
                    std::slice::from_raw_parts_mut(command.output, BLOCK_SIZE),
                )
            };
            if reverb_enabled() {
                conv.process(input, output, command.gains);
            } else {
                dry_passthrough(input, output, command.gains);
            }
        } else {
            let samples = (stream.frames * stream.channels) as usize;
            // SAFETY: the title's output buffer holds one block of the stream.
            unsafe { std::ptr::write_bytes(command.output, 0, samples) };
        }
    }
    let status = &mut *stream.status;
    let next = status.submitted.wrapping_add(1);
    // SAFETY: the status block is read by title code on other threads; the
    // release fence ensures output samples are visible before `completed`.
    unsafe {
        std::ptr::write_volatile(&mut status.submitted, next);
        std::ptr::write_volatile(&mut status.result, S_OK);
        fence(Ordering::Release);
        std::ptr::write_volatile(&mut status.completed, next);
    }
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    S_OK
}

/// `LARP_DSP_AHEAD=1` (off by default; ported from Bandaid 1.0.7, efa018b, `crates/larp-hle/src/modules/dsp.rs`;
/// GPL-3.0-or-later): the convolution of a submitted block (the title's reverb, about 2 ms a frame on its mixer
/// thread in Bandaid's measure) is computed by a thread of ours after the submit. Its input is copied at the submit
/// and the status says submitted; the thread writes the output and then (after a release fence) the status's
/// completed ticket. The title looks at the status one block later, as at the console's coprocessor. A block still
/// not computed when the stream's next one is submitted is computed there first, on the title's thread (counted as
/// late); so is it before a block without input or output, which is done at once as before. Streams that are not
/// a convolution are done at once as before. The thread runs below normal priority, or with
/// `LARP_AUDIO_HELPER=fast` as the multimedia scheduler's "Pro Audio" task. Every 5 s a line counts the blocks.
mod ahead {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::mpsc;
    use std::time::Instant;

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = larp_core::switch::on("LARP_DSP_AHEAD");
            if on {
                tracing::info!(
                    "audio DSP: convolutions computed after the submit on a thread of the layer's; a block not done by \
                     the stream's next submit is done there (LARP_DSP_AHEAD=1)"
                );
            }
            on
        })
    }

    /// A submitted block not computed yet.
    pub(crate) struct Job {
        input: Box<[f32; BLOCK_SIZE]>,
        gains: [f32; 2],
        output: usize,
        ticket: u32,
    }

    /// Live streams (their addresses), and the line to the thread.
    static LIVE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    static LINE: OnceLock<mpsc::Sender<usize>> = OnceLock::new();
    /// Blocks computed by the thread, late ones computed at a submit, the thread's nanoseconds.
    static N: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

    pub(super) fn listed(stream: usize, live: bool) {
        let mut l = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if live {
            l.push(stream);
        } else {
            l.retain(|&s| s != stream);
        }
    }

    /// Computes `job` with `conv` as the submit would have (the reverb, or with `LARP_DSP_REVERB=0` the dry input),
    /// then completes it in `status`, the output written before the ticket.
    fn run(conv: &mut ConvolutionState, job: Job, status: *mut Status) {
        // SAFETY: the title keeps a command's output block until it has seen the command complete.
        let output = unsafe { std::slice::from_raw_parts_mut(job.output as *mut f32, BLOCK_SIZE) };
        if reverb_enabled() {
            conv.process(&job.input[..], output, job.gains);
        } else {
            dry_passthrough(&job.input[..], output, job.gains);
        }
        fence(Ordering::Release);
        // SAFETY: the stream's status block, read by title code on other threads.
        unsafe { std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).completed), job.ticket) };
    }

    /// The submit of `command` to `s` (at `addr`), a convolution stream: its ticket.
    pub(super) fn submit(s: &Stream, addr: usize, command: &Command) -> u32 {
        let status = std::ptr::from_ref(&*s.status).cast_mut();
        let mut inner = s.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (conv, pending) = &mut *inner;
        if let (Some(conv), Some(late)) = (conv.as_mut(), pending.take()) {
            N[1].fetch_add(1, Relaxed);
            run(conv, late, status);
        }
        // SAFETY: the status block, read by title code on other threads.
        let next = unsafe { std::ptr::read_volatile(std::ptr::addr_of!((*status).submitted)) }.wrapping_add(1);
        if conv.is_none() || command.input.is_null() || command.output.is_null() {
            // Done at once, as the submit does it inline: silence for an output without an input, nothing without
            // an output.
            if !command.output.is_null() {
                // SAFETY: the title's output buffer holds one block of the stream.
                unsafe { std::ptr::write_bytes(command.output, 0, (s.frames * s.channels) as usize) };
            }
            // SAFETY: as above.
            unsafe {
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).submitted), next);
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).result), S_OK);
                fence(Ordering::Release);
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).completed), next);
            }
            return next;
        }
        let mut input = Box::new([0f32; BLOCK_SIZE]);
        // SAFETY: the title's input buffer holds one block of the stream (1024 mono frames); copied now.
        input.copy_from_slice(unsafe { std::slice::from_raw_parts(command.input, BLOCK_SIZE) });
        *pending = Some(Job { input, gains: command.gains, output: command.output as usize, ticket: next });
        // SAFETY: as above.
        unsafe {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).submitted), next);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).result), S_OK);
        }
        drop(inner);
        let line = LINE.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<usize>();
            if let Err(e) = std::thread::Builder::new().name("larp-dsp-ahead".into()).spawn(move || helper(&rx)) {
                tracing::error!("audio DSP (LARP_DSP_AHEAD): no helper thread ({e}); blocks are computed at the next submit");
            }
            tx
        });
        let _ = line.send(addr);
        next
    }

    fn helper(rx: &mpsc::Receiver<usize>) {
        if super::super::apu::helper_fast() {
            super::super::apu::helper_thread();
        } else {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            // SAFETY: this thread's pseudo handle and a documented priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        }
        while let Ok(a) = rx.recv() {
            let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            if !live.contains(&a) {
                continue;
            }
            // SAFETY: a live stream: its deactivation takes it off `LIVE` and then waits for its `inner` lock, taken
            // here before `LIVE` is let go.
            let stream = unsafe { &*(a as *const Stream) };
            let mut inner = stream.inner.lock().unwrap_or_else(|e| e.into_inner());
            drop(live);
            let (conv, pending) = &mut *inner;
            if let (Some(c), Some(job)) = (conv.as_mut(), pending.take()) {
                let began = Instant::now();
                run(c, job, std::ptr::from_ref(&*stream.status).cast_mut());
                N[0].fetch_add(1, Relaxed);
                N[2].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            }
            drop(inner);
            report();
        }
    }

    /// Every 5 s: the blocks computed ahead and late.
    fn report() {
        static SINCE: Mutex<Option<Instant>> = Mutex::new(None);
        let Ok(mut since) = SINCE.try_lock() else { return };
        let now = Instant::now();
        let then = *since.get_or_insert(now);
        let secs = now.duration_since(then).as_secs_f64();
        if secs < 5.0 {
            return;
        }
        *since = Some(now);
        let v: [f64; 3] = std::array::from_fn(|i| N[i].swap(0, Relaxed) as f64);
        tracing::info!(
            "audio DSP (LARP_DSP_AHEAD): {:.0} blocks a second computed by the layer's thread ({:.1} us each), {:.1} a \
             second late (computed at the stream's next submit)",
            v[0] / secs,
            if v[0] > 0.0 { v[2] / v[0] / 1e3 } else { 0.0 },
            v[1] / secs,
        );
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
pub(super) fn test_desc(kind: u32, frames: u32, channels: u32, ir: &[f32]) -> StreamDesc {
    StreamDesc {
        kind,
        options: 0,
        frames,
        channels,
        ir_floats: ir.len() as u32,
        ir: if ir.is_empty() {
            std::ptr::null()
        } else {
            ir.as_ptr()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::fft::{FFT_SIZE, IFFT_SCALE};
    use super::*;

    #[test]
    fn reverb_switch_defaults_on_and_accepts_off_values() {
        let enabled = |value: Option<&str>| reverb_enabled_value(value.map(std::ffi::OsStr::new));
        assert!(enabled(None));
        assert!(enabled(Some("1")));
        assert!(enabled(Some("true")));
        assert!(!enabled(Some("0")));
        assert!(!enabled(Some("off")));
        assert!(!enabled(Some(" false ")));
        assert!(!enabled(Some("NO")));
        // `set LARP_DSP_REVERB="0"` in cmd stores the quotes.
        assert!(!enabled(Some("\"0\"")));
        // A default-on switch keeps its default for an empty value or a
        // value that is no switch word.
        assert!(enabled(Some("")));
        assert!(enabled(Some("disabled")));
    }

    #[test]
    fn dry_bypass_preserves_input_and_gain_ramp() {
        let input = vec![1.0f32; BLOCK_SIZE];
        let mut output = vec![0.0f32; BLOCK_SIZE];
        dry_passthrough(&input, &mut output, [0.25, 0.75]);
        assert!((output[0] - 0.25).abs() < 1e-6);
        assert!((output[BLOCK_SIZE - 1] - (0.25 + 0.5 * 1023.0 / 1024.0)).abs() < 1e-6);
    }

    #[test]
    fn unsupported_modes_output_silence_and_publish_completion() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(
            dsp_mem.as_mut_ptr().cast(),
            dsp_mem.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(hr, S_OK);
        assert!(!dsp.is_null());

        let dummy_ir = vec![1.0f32; FFT_SIZE];
        for (kind, frames, channels, ir) in [
            (CONVOLUTION, BLOCK_SIZE as u32, 2, &[][..]),
            (CONVOLUTION, 0x200, 1, dummy_ir.as_slice()),
            (2, BLOCK_SIZE as u32, 1, &[][..]),
        ] {
            let desc = test_desc(kind, frames, channels, ir);
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);
            assert!(!status_ptr.is_null());
            assert!(!stream.is_null());

            let samples = (frames * channels) as usize;
            let input = vec![1.0f32; samples];
            let mut output = vec![1.0f32; samples + 16];
            let cmd = Command {
                gains: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, 1);
            assert!(output[..samples].iter().all(|&s| s == 0.0));
            assert!(output[samples..].iter().all(|&s| s == 1.0));

            // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
            let status = unsafe { &*status_ptr };
            assert_eq!(status.submitted, 1);
            assert_eq!(status.completed, 1);
            assert_eq!(status.result, S_OK);

            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn active_mono_convolution_runs_through_submit_command() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                dsp_mem.as_mut_ptr().cast(),
                dsp_mem.len() as u32,
                1,
                4,
                2,
                &mut dsp,
            ),
            S_OK
        );

        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut status_ptr = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let mut output = vec![0.0f32; BLOCK_SIZE];
        let cmd = Command {
            gains: [0.25, 0.75],
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0u32;
        assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
        assert_eq!(ticket, 1);

        // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
        let status = unsafe { &*status_ptr };
        assert_eq!(
            (status.submitted, status.completed, status.result),
            (1, 1, S_OK)
        );

        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let gain = 0.25 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
            let expected = 2.0
                * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                * IFFT_SCALE
                * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {i}: {sample} vs {expected}"
            );
        }

        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}

/// `LARP_DSP_AHEAD=1` (ported from Bandaid 1.0.7): a convolution computed by the helper, or late at the next
/// submit, writes the samples the submit computes inline, and the status ends where it would; a block without
/// input is done at once, after the late one. Bandaid has no such test.
#[cfg(test)]
mod ahead_tests {
    use super::fft::FFT_SIZE;
    use super::*;

    /// A stream of `desc` on `dsp`; with `ahead` as `XDspActivate` makes it under `LARP_DSP_AHEAD=1` (read once a
    /// process, so set here by hand).
    fn activate(dsp: *mut Dsp, desc: &StreamDesc, ahead: bool) -> (*mut Stream, *const Status) {
        let mut status = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, desc, &mut status, &mut stream), S_OK);
        // SAFETY: just made, not shared yet.
        let s = unsafe { &mut *stream };
        if ahead && !s.ahead {
            s.ahead = true;
            s.inner.get_mut().unwrap().0 = s.convolution.take();
            ahead::listed(stream as usize, true);
        }
        (stream, status)
    }

    fn completed(status: *const Status) -> u32 {
        // SAFETY: the stream's live status block.
        unsafe { std::ptr::read_volatile(std::ptr::addr_of!((*status).completed)) }
    }

    fn wait_for(status: *const Status, ticket: u32) {
        let began = std::time::Instant::now();
        while completed(status) != ticket {
            assert!(began.elapsed().as_secs() < 30, "block {ticket} not computed");
            std::thread::yield_now();
        }
    }

    fn noise(seed: u32, n: usize, scale: f32) -> Vec<f32> {
        let mut x = seed | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as f32 / u32::MAX as f32 - 0.5) * scale
            })
            .collect()
    }

    #[test]
    fn ahead_convolution_writes_what_the_submit_writes() {
        let mut memory = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(XDspConnectWithMaximumStreamLimit(memory.as_mut_ptr().cast(), memory.len() as u32, 1, 8, 2, &mut dsp), S_OK);
        // Three partitions of response.
        let ir = noise(7, 3 * FFT_SIZE, 0.02);
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        const BLOCKS: usize = 12;
        let inputs: Vec<Vec<f32>> = (0..BLOCKS).map(|k| noise(100 + k as u32, BLOCK_SIZE, 1.0)).collect();
        let gains = |k: usize| [0.5 + k as f32 * 0.03, 0.6 + k as f32 * 0.02];
        // Block 5 has no input: silence, done at once.
        let input_of = |k: usize| if k == 5 { std::ptr::null() } else { inputs[k].as_ptr() };

        // Inline, as before.
        let (stream, status) = activate(dsp, &desc, false);
        let mut want = vec![vec![1.0f32; BLOCK_SIZE]; BLOCKS];
        for (k, out) in want.iter_mut().enumerate() {
            let cmd = Command { gains: gains(k), input: input_of(k), output: out.as_mut_ptr(), reserved: 0 };
            let mut ticket = 0;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!((ticket, completed(status)), (k as u32 + 1, k as u32 + 1));
        }
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert!(want[5].iter().all(|&v| v == 0.0));
        assert!(want[6].iter().any(|&v| v != 0.0));

        // Ahead: 0 each block waited for, 1 never waited for (late ones computed at the next submit, or by the
        // helper meanwhile), 2 every other block waited for.
        for mode in 0..3 {
            for round in 0..3 {
                let (stream, status) = activate(dsp, &desc, true);
                let mut got = vec![vec![1.0f32; BLOCK_SIZE]; BLOCKS];
                for (k, out) in got.iter_mut().enumerate() {
                    let cmd = Command { gains: gains(k), input: input_of(k), output: out.as_mut_ptr(), reserved: 0 };
                    let mut ticket = 0;
                    assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
                    assert_eq!(ticket, k as u32 + 1);
                    if k == 5 {
                        // No input: done at once, and the block before it first.
                        assert_eq!(completed(status), 6);
                    } else {
                        // At least the block before is done.
                        assert!(completed(status) >= k as u32, "mode {mode}: block {k}");
                    }
                    if mode == 0 || (mode == 2 && k % 2 == 0) {
                        wait_for(status, ticket);
                    }
                }
                wait_for(status, BLOCKS as u32);
                // SAFETY: the stream's live status block.
                let (submitted, result) = unsafe { ((*status).submitted, (*status).result) };
                assert_eq!((submitted, result), (BLOCKS as u32, S_OK));
                assert_eq!(XDspDeactivate(stream), S_OK);
                for (k, (a, b)) in want.iter().zip(&got).enumerate() {
                    let same = a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits());
                    assert!(same, "mode {mode} round {round}: block {k} differs");
                }
            }
        }
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn an_ahead_stream_deactivated_with_a_block_pending_goes_safely() {
        let mut memory = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(XDspConnectWithMaximumStreamLimit(memory.as_mut_ptr().cast(), memory.len() as u32, 1, 8, 2, &mut dsp), S_OK);
        let ir = noise(9, 2 * FFT_SIZE, 0.02);
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let input = noise(3, BLOCK_SIZE, 1.0);
        let mut output = vec![0f32; BLOCK_SIZE];
        for round in 0..20 {
            let (stream, _) = activate(dsp, &desc, true);
            let cmd = Command { gains: [1.0, 1.0], input: input.as_ptr(), output: output.as_mut_ptr(), reserved: 0 };
            assert_eq!(XDspSubmitCommand(stream, &cmd, std::ptr::null_mut()), S_OK);
            if round % 2 == 1 {
                std::thread::yield_now();
            }
            assert_eq!(XDspDeactivate(stream), S_OK);
        }
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    /// With `LARP_DSP_AHEAD` unset, convolution streams compute inside the submit.
    #[test]
    fn the_dsp_ahead_switch_is_off_unless_set() {
        if std::env::var_os("LARP_DSP_AHEAD").is_none() {
            assert!(!ahead::on());
        }
    }
}

/// Sizes and offsets matching GDK `xdspaudio.h`.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(StreamDesc, 28, {
            kind: 0,
            options: 4,
            frames: 8,
            channels: 12,
            ir_floats: 16,
            ir: 20,
        });
        assert_layout!(Status, 16, {
            submitted: 0,
            completed: 4,
            reserved: 8,
            result: 12,
        });
        assert_layout!(Command, 32, {
            gains: 0,
            input: 8,
            output: 16,
            reserved: 24,
        });
    }
}
