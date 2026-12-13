//! Local, not upstream. What the layer was waiting for while a frame of the title's ran long.
//!
//! `LARP_LURCH_MS` (default 90; `0`: off; 40 at least): a thread of ours looks every 10 ms at
//! how long the title's frame has been open (`crate::frame::current`). Once it is open that
//! long the thread notes, at that moment: what the submitting thread is doing
//! (`crate::host::submitting_now`), the submissions started and not finished, and every wait a
//! thread of ours has noted (`crate::stall`: a fence, the line of flights, a pipeline, the
//! guards' and the journal's locks, a host copy being made, the heap's pass). When the frame
//! ends, one line says its length beside the usual one, the processors the process used while
//! it ran beside the usual figure (near it: the frame was long with work; far under it: threads
//! stood), the threads that ran most in it with their time ([`Threads`]: one busy for the whole
//! frame is a single thread's work; none busy: all stood), and the note. At most one line a
//! second, 2,000 a run. Nothing changes for the title: the thread reads counters, the threads'
//! times (`GetThreadTimes`; no thread is suspended) and, when a frame is long, the slots of
//! `crate::stall`.
//!
//! Why: a session's log named the cause of 5 of 13 frames of 110-220 ms (the heap's pass); the
//! other 8 had none in any line.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// `LARP_LURCH_MS`'s value: the age in ms at which a frame is noted (0: never).
fn parse(value: Option<&str>) -> u64 {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(0) => 0,
        Some(ms) => ms.clamp(40, 5000),
        None => 90,
    }
}

fn after_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| parse(std::env::var("LARP_LURCH_MS").ok().as_deref()))
}

/// The process's time on processors so far (user and kernel), in ms.
fn process_cpu_ms() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut made, mut ended, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: a plain query of this process with four places to write.
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut made, &mut ended, &mut kernel, &mut user) } == 0 {
        return 0;
    }
    let ticks = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    (ticks(&kernel) + ticks(&user)) / 10_000
}

/// The process's threads, each with its time on processors when the frame now open was first
/// seen. Their ids come from a ToolHelp snapshot every 5 s, their times from `GetThreadTimes`:
/// reads only.
struct Threads {
    known: std::collections::HashMap<u32, (windows_sys::Win32::Foundation::HANDLE, u64)>,
    listed: Option<Instant>,
}

impl Threads {
    fn new() -> Self {
        Self { known: std::collections::HashMap::new(), listed: None }
    }

    /// A thread's time on processors so far (user and kernel) in microseconds; none: no answer.
    fn micros(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetThreadTimes;
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut made, mut ended, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: a handle this struct opened and holds, and four places to write.
        if unsafe { GetThreadTimes(handle, &mut made, &mut ended, &mut kernel, &mut user) } == 0 {
            return None;
        }
        let ticks = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        Some((ticks(&kernel) + ticks(&user)) / 10)
    }

    /// Lists the process's threads anew. Every handle is let go and each thread opened again,
    /// rather than kept by its id: the system gives an ended thread's id to a new one, and a kept
    /// handle would go on reading the thread that ended.
    fn list(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
        self.listed = Some(Instant::now());
        // SAFETY: a snapshot read entry by entry and closed; each thread of ours opened with the
        // right to read its times and name only; the handles let go are those this struct opened, each
        // closed once.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return;
            }
            for (_, (handle, _)) in self.known.drain() {
                CloseHandle(handle);
            }
            let process = GetCurrentProcessId();
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == process {
                    let id = entry.th32ThreadID;
                    if !self.known.contains_key(&id) && self.known.len() < 1024 {
                        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id);
                        if !handle.is_null() {
                            self.known.insert(id, (handle, Self::micros(handle).unwrap_or(0)));
                        }
                    }
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
    }

    /// A frame begins: every thread's time is taken (the list first, when it is 5 s old).
    fn mark(&mut self) {
        if self.listed.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
            self.list();
        }
        for (handle, began) in self.known.values_mut() {
            if let Some(now) = Self::micros(*handle) {
                *began = now;
            }
        }
    }

    /// The threads that ran most since the frame began, in words.
    fn busiest(&self) -> String {
        let mut ran: Vec<(u64, u32, windows_sys::Win32::Foundation::HANDLE)> = self
            .known
            .iter()
            .filter_map(|(&id, &(handle, began))| Some((Self::micros(handle)?.saturating_sub(began), id, handle)))
            .filter(|&(us, ..)| us >= 1000)
            .collect();
        ran.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        let all: u64 = ran.iter().map(|r| r.0).sum();
        let named: Vec<String> = ran
            .iter()
            .take(6)
            .map(|&(us, id, handle)| format!("{id} \"{}\" {:.0} ms", thread_name(handle), us as f64 / 1000.0))
            .collect();
        format!(
            "{} threads ran 1 ms or more, {:.0} ms in all; the busiest: {}",
            ran.len(),
            all as f64 / 1000.0,
            if named.is_empty() { "none".to_owned() } else { named.join(", ") }
        )
    }
}

/// A thread's description, if it has one.
fn thread_name(handle: windows_sys::Win32::Foundation::HANDLE) -> String {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::System::Threading::GetThreadDescription;
    let mut name: *mut u16 = std::ptr::null_mut();
    // SAFETY: a handle opened with the right to read the description, which is freed here.
    unsafe {
        if GetThreadDescription(handle, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..256).take_while(|&i| *name.add(i) != 0).count();
        let description = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast());
        description
    }
}

/// What the layer's threads are doing at this moment, in words.
fn note() -> String {
    let waits = crate::stall::waits();
    format!(
        "{}, {} submissions started and not finished; {}",
        crate::host::submitting_now(),
        crate::host::open_submissions(),
        if waits.is_empty() {
            "no thread of ours had noted a wait".to_owned()
        } else {
            format!("waits noted: {}", waits.join("; "))
        }
    )
}

/// Starts the thread that watches for long frames, once.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let after = after_ms();
        if after == 0 {
            return;
        }
        let watch = move || {
            let mut frame = crate::frame::current();
            let mut began = Instant::now();
            let mut cpu_began = process_cpu_ms();
            let mut threads = Threads::new();
            threads.mark();
            // What streamed in the frame now open (`crate::streamnote`).
            let mut streamed = crate::streamnote::mark();
            // The note of the frame now open, with the frame's age when it was made.
            let mut noted: Option<(u64, String)> = None;
            // While a frame stands long, Direct3D's background threads are let onto every logical
            // CPU, if they are held on a few (`LARP_D3D_BACKGROUND_CPUS`, `crate::pipeline`).
            let mut _stalled = None;
            // Frames not noted: their length and processors, smoothed.
            let (mut usual_ms, mut usual_cpus) = (0.0_f64, 0.0_f64);
            let mut last_said: Option<Instant> = None;
            let mut said = 0u32;
            loop {
                std::thread::sleep(Duration::from_millis(10));
                crate::stall::coarse_tick();
                let now = crate::frame::current();
                if now != frame {
                    let ms = began.elapsed().as_secs_f64() * 1000.0;
                    let cpu = process_cpu_ms();
                    let cpus = cpu.saturating_sub(cpu_began) as f64 / ms.max(1.0);
                    match noted.take() {
                        Some((at, note)) => {
                            if said < 2000 && last_said.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                                said += 1;
                                last_said = Some(Instant::now());
                                tracing::info!(
                                    "long frame (LARP_LURCH_MS={after}): {ms:.0} ms, usual {usual_ms:.0}; the process on \
                                     {cpus:.1} processors while it ran, usual {usual_cpus:.1}; {}; {} frames began at its \
                                     end; when it was {at} ms old: {note}{}{}",
                                    threads.busiest(),
                                    now.wrapping_sub(frame),
                                    crate::streamnote::since(&streamed),
                                    match crate::pipeline::frames_stalled() {
                                        0 => String::new(),
                                        n => format!("; Direct3D's background threads let onto every CPU for {n} long frames so far"),
                                    }
                                );
                            }
                        }
                        None if usual_ms == 0.0 => (usual_ms, usual_cpus) = (ms, cpus),
                        None => {
                            usual_ms = usual_ms * 0.95 + ms * 0.05;
                            usual_cpus = usual_cpus * 0.95 + cpus * 0.05;
                        }
                    }
                    (frame, began, cpu_began) = (now, Instant::now(), cpu);
                    threads.mark();
                    streamed = crate::streamnote::mark();
                    _stalled = None;
                    continue;
                }
                if noted.is_none() {
                    let age = began.elapsed().as_millis() as u64;
                    if age >= after {
                        noted = Some((age, note()));
                        _stalled = Some(crate::pipeline::frame_stalled());
                    }
                }
            }
        };
        match std::thread::Builder::new().name("larp-lurch".into()).spawn(watch) {
            Ok(_) => tracing::info!(
                "long frames: a frame of the title's open for {after} ms or more is said with what the layer's threads \
                 waited for then (LARP_LURCH_MS; 0 for none)"
            ),
            Err(e) => tracing::warn!(error = %e, "LARP_LURCH_MS: no thread to watch for long frames"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn parse_reads_zero_as_off_and_bounds_the_rest() {
        assert_eq!(parse(None), 90);
        assert_eq!(parse(Some("0")), 0);
        assert_eq!(parse(Some(" 120 ")), 120);
        assert_eq!(parse(Some("5")), 40);
        assert_eq!(parse(Some("soon")), 90);
    }
}
