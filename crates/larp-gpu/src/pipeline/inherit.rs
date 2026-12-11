//! Priority for the threads a title thread's wait for a pipeline may hang on.
//!
//! A draw or dispatch whose pipeline is not made waits for it in play
//! (`super::make::wait_for`): in the host driver's creation call on its own
//! thread, or for the worker that makes it. The creations that froze the
//! picture for seconds took the driver 3.8 to 7.5 s with the pipeline's blob
//! at hand (2 ms for most), on several title threads for the same stretch,
//! on a PC whose processor was busy throughout: time waited, not computed.
//! What the driver waits for there runs on threads of the process that are
//! below the title's: Direct3D's background threads (the driver's own
//! compiles, at idle priority) and the pipeline workers (below normal), any
//! of which may hold what the creation needs while the title's threads keep
//! it off the processor.
//!
//! So, if asked (`LARP_PIPELINE_WAIT_BOOST=1`), a wait in play that lasts
//! raises those threads to normal priority until no wait is under way:
//! Direct3D's by their name, set back to what they had; the workers through
//! their own marks (`super::make::raise_workers`), which set themselves back.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A wait shorter than this is over before a raise could matter.
const GRACE: Duration = Duration::from_millis(15);

/// The name Direct3D gives its background threads, a number after it.
const BACKGROUND: &str = "D3D Background Thread";

/// Waits in play under way.
static WAITS: Mutex<u64> = Mutex::new(0);
static CHANGED: Condvar = Condvar::new();

/// Stretches of waits the threads were raised for, since the start.
static RAISES: AtomicU64 = AtomicU64::new(0);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PIPELINE_WAIT_BOOST").as_deref() == Ok("1");
        if on {
            tracing::info!(
                "pipelines: a wait in play raises Direct3D's background threads and the workers to normal priority \
                 (LARP_PIPELINE_WAIT_BOOST)"
            );
        }
        on
    })
}

/// A wait in play, from [`begin`] until it is dropped.
pub(super) struct Waiting(bool);

/// Notes a wait for a pipeline as under way, if it is in play (`in_play`)
/// and the raise is asked for.
pub(super) fn begin(in_play: bool) -> Waiting {
    if !in_play {
        return Waiting(false);
    }
    // Either use counts the wait: the raise (its watcher) or the hold
    // (its keeper lets the background threads go while a draw waits).
    let raise = on() && watcher();
    let held = keep_cpus() != 0 && KEEPING.load(Ordering::Relaxed);
    if !raise && !held {
        return Waiting(false);
    }
    *WAITS.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    CHANGED.notify_all();
    Waiting(true)
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.0 {
            let mut waits = WAITS.lock().unwrap_or_else(|e| e.into_inner());
            *waits = waits.saturating_sub(1);
            CHANGED.notify_all();
        }
    }
}

/// Starts the thread that raises and sets back, once: whether it runs.
fn watcher() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        std::thread::Builder::new()
            .name("larp-pipeline-waits".into())
            .spawn(|| {
                loop {
                    until(|waits| waits != 0);
                    std::thread::sleep(GRACE);
                    if *WAITS.lock().unwrap_or_else(|e| e.into_inner()) == 0 {
                        continue;
                    }
                    let began = Instant::now();
                    let raised = raise_background();
                    let workers = super::make::raise_workers();
                    until(|waits| waits == 0);
                    let background = raised.len();
                    set_back(raised);
                    let nth = RAISES.fetch_add(1, Ordering::Relaxed) + 1;
                    if nth <= 16 || nth.is_power_of_two() {
                        tracing::info!(
                            nth,
                            background_threads = background,
                            workers,
                            ms = began.elapsed().as_millis() as u64,
                            "pipelines: threads raised to normal priority while draws waited for pipelines in play"
                        );
                    }
                }
            })
            .is_ok()
    })
}

/// Blocks until the count of waits under way satisfies `done`.
fn until(done: impl Fn(u64) -> bool) {
    let mut waits = WAITS.lock().unwrap_or_else(|e| e.into_inner());
    while !done(*waits) {
        waits = CHANGED.wait(waits).unwrap_or_else(|e| e.into_inner());
    }
}

/// Whether a thread of this description is one of Direct3D's background threads.
fn is_background(description: &str) -> bool {
    description.starts_with(BACKGROUND)
}

/// Raises Direct3D's background threads that run below normal priority to
/// normal: each one's handle and the priority it had.
#[cfg(windows)]
fn raise_background() -> Vec<(usize, i32)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetThreadDescription, GetThreadPriority, OpenThread, SetThreadPriority,
        THREAD_PRIORITY_NORMAL, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SET_LIMITED_INFORMATION,
    };
    /// What `GetThreadPriority` returns when it fails.
    const NO_PRIORITY: i32 = 0x7fff_ffff;
    let mut raised = Vec::new();
    // SAFETY: a snapshot of the system's threads, read entry by entry into a
    // local of the size it is told and closed below; each thread of ours is
    // opened with the rights to read and set its priority only, its
    // description freed as Windows says, and its handle closed unless kept
    // for `set_back`.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return raised;
        }
        let process = GetCurrentProcessId();
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == process {
                let handle = OpenThread(
                    THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_LIMITED_INFORMATION,
                    0,
                    entry.th32ThreadID,
                );
                if !handle.is_null() {
                    let mut name: *mut u16 = std::ptr::null_mut();
                    let mut keep = false;
                    if GetThreadDescription(handle, &mut name) >= 0 && !name.is_null() {
                        let len = (0..256).take_while(|&i| *name.add(i) != 0).count();
                        let description = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
                        LocalFree(name.cast());
                        if is_background(&description) {
                            let had = GetThreadPriority(handle);
                            if had != NO_PRIORITY
                                && had < THREAD_PRIORITY_NORMAL
                                && SetThreadPriority(handle, THREAD_PRIORITY_NORMAL) != 0
                            {
                                raised.push((handle as usize, had));
                                keep = true;
                            }
                        }
                    }
                    if !keep {
                        CloseHandle(handle);
                    }
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    raised
}

#[cfg(not(windows))]
fn raise_background() -> Vec<(usize, i32)> {
    Vec::new()
}

/// Gives the threads [`raise_background`] raised the priority they had.
#[cfg(windows)]
fn set_back(raised: Vec<(usize, i32)>) {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::SetThreadPriority;
    for (handle, had) in raised {
        // SAFETY: a handle `raise_background` opened and kept, closed here.
        unsafe {
            SetThreadPriority(handle as HANDLE, had);
            CloseHandle(handle as HANDLE);
        }
    }
}

#[cfg(not(windows))]
fn set_back(_raised: Vec<(usize, i32)>) {}

// ---------------------------------------------------------------- local: the background threads held in play
//
// Measured 2026-12-10 on an i9-9900K (8 cores, 16 logical): in play the
// driver's recompiles on Direct3D's eight background threads took 0.7
// logical CPUs in a session at 22-24 fps and 3.6 in sessions at 12-19 fps
// (frame preparation 16-20 ms against 8-9, the card 60-75% busy against
// 88%). They run at idle priority, which keeps them off a logical CPU a
// title thread wants but not off the other half of its core. So, if asked
// (`LARP_D3D_BACKGROUND_CPUS=<n>`, 1 to 8), from the moment the title's
// render phases are built they may run on the process's last `n` logical
// CPUs only, and on all of them again while a draw waits for a pipeline in
// play (what the creation waits for may be on one of them).

/// Whether the keeper runs ([`keep_start`]).
static KEEPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `LARP_D3D_BACKGROUND_CPUS`: the logical CPUs the background threads keep in play (0: all, the switch off).
fn keep_cpus() -> u32 {
    static CPUS: OnceLock<u32> = OnceLock::new();
    *CPUS.get_or_init(|| parse_keep(std::env::var("LARP_D3D_BACKGROUND_CPUS").ok().as_deref()))
}

fn parse_keep(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().parse::<u32>().ok()).filter(|n| (1..=8).contains(n)).unwrap_or(0)
}

/// The highest `n` set bits of `all`, or `all` if it has no more than `n`.
fn last_cpus(all: usize, n: u32) -> usize {
    let mut kept = 0usize;
    let mut left = n;
    for bit in (0..usize::BITS).rev() {
        if left == 0 {
            break;
        }
        if all & (1 << bit) != 0 {
            kept |= 1 << bit;
            left -= 1;
        }
    }
    if kept == 0 { all } else { kept }
}

/// Local (`crate::lurch`): a frame of the title's standing long, counted as a wait while this
/// lives, so the keeper lets the background threads onto every logical CPU until the frame ends
/// (what the frame stands for may be theirs to compute: in a session's log every frame of 160 ms
/// or more had them running flat out while the title's threads stood). Nothing unless the keeper
/// runs (`LARP_D3D_BACKGROUND_CPUS`).
pub(crate) struct Stalled(bool);

/// Notes a long frame as under way ([`Stalled`]).
pub(crate) fn stalled() -> Stalled {
    if keep_cpus() == 0 || !KEEPING.load(Ordering::Relaxed) {
        return Stalled(false);
    }
    *WAITS.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    CHANGED.notify_all();
    STALLS.fetch_add(1, Ordering::Relaxed);
    Stalled(true)
}

impl Drop for Stalled {
    fn drop(&mut self) {
        if self.0 {
            let mut waits = WAITS.lock().unwrap_or_else(|e| e.into_inner());
            *waits = waits.saturating_sub(1);
            CHANGED.notify_all();
        }
    }
}

/// Long frames the background threads were let go for, since the start.
static STALLS: AtomicU64 = AtomicU64::new(0);

/// [`STALLS`], for the long frame's line.
pub(crate) fn stalls() -> u64 {
    STALLS.load(Ordering::Relaxed)
}

/// Starts the keeper, once, if asked: called when the title's render phases are built.
pub(super) fn keep_start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let n = keep_cpus();
    if n == 0 {
        return;
    }
    STARTED.call_once(|| {
        let started = std::thread::Builder::new().name("larp-background-keep".into()).spawn(move || keeper(n)).is_ok();
        KEEPING.store(started, Ordering::Relaxed);
    });
}

/// Holds the background threads on the last `n` logical CPUs while no draw waits for a pipeline in play.
fn keeper(n: u32) {
    /// The threads are looked for again this often (Direct3D may start more).
    const LOOK: Duration = Duration::from_secs(20);
    let (all, kept) = masks(n);
    if kept == 0 || kept == all {
        tracing::info!("pipelines: Direct3D's background threads are left on every logical CPU (LARP_D3D_BACKGROUND_CPUS: nothing to hold)");
        return;
    }
    let mut held = false;
    let mut looked = Instant::now();
    let mut logged = false;
    loop {
        let hold = {
            // Stands while the threads are where the count of waits wants them. The count is read
            // under its lock before each sleep, so a wait that began while the threads were being
            // set is not slept through (it was, for up to 2 s).
            let mut waits = WAITS.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let hold = *waits == 0;
                if hold != held {
                    break hold;
                }
                waits = if held {
                    let left = LOOK.saturating_sub(looked.elapsed());
                    if left.is_zero() {
                        break hold;
                    }
                    CHANGED.wait_timeout(waits, left).unwrap_or_else(|e| e.into_inner()).0
                } else {
                    CHANGED.wait(waits).unwrap_or_else(|e| e.into_inner())
                };
            }
        };
        if !hold {
            set_affinity(all);
            held = false;
            continue;
        }
        let threads = set_affinity(kept);
        held = true;
        looked = Instant::now();
        if !logged && threads != 0 {
            logged = true;
            tracing::info!(
                threads,
                mask = format_args!("{kept:#x}"),
                of = format_args!("{all:#x}"),
                "pipelines: Direct3D's background threads held on the last logical CPUs in play \
                 (LARP_D3D_BACKGROUND_CPUS); all of them again while a draw waits for a pipeline"
            );
        }
    }
}

/// The process's logical CPUs and the last `n` of them (0, 0 if unknown).
#[cfg(windows)]
fn masks(n: u32) -> (usize, usize) {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: the current process's pseudo handle and two locals to write.
    if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } == 0 || process == 0 {
        return (0, 0);
    }
    (process, last_cpus(process, n))
}

#[cfg(not(windows))]
fn masks(_n: u32) -> (usize, usize) {
    (0, 0)
}

/// Sets the logical CPUs Direct3D's background threads may run on: how many took it.
#[cfg(windows)]
fn set_affinity(mask: usize) -> usize {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetThreadDescription, OpenThread, SetThreadAffinityMask, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SET_INFORMATION,
    };
    let mut set = 0;
    // SAFETY: as in `raise_background`: a snapshot read entry by entry and
    // closed, each thread of ours opened with the rights to read its name
    // and set its affinity, its description freed, its handle closed.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return 0;
        }
        let process = GetCurrentProcessId();
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == process {
                let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_INFORMATION, 0, entry.th32ThreadID);
                if !handle.is_null() {
                    let mut name: *mut u16 = std::ptr::null_mut();
                    if GetThreadDescription(handle, &mut name) >= 0 && !name.is_null() {
                        let len = (0..256).take_while(|&i| *name.add(i) != 0).count();
                        let description = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
                        LocalFree(name.cast());
                        if is_background(&description) && SetThreadAffinityMask(handle, mask) != 0 {
                            set += 1;
                        }
                    }
                    CloseHandle(handle);
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    set
}

#[cfg(not(windows))]
fn set_affinity(_mask: usize) -> usize {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_direct3ds_background_threads_are_raised() {
        assert!(is_background("D3D Background Thread 0"));
        assert!(is_background("D3D Background Thread 11"));
        assert!(!is_background("larp-pipelines-3"));
        assert!(!is_background(""));
    }

    #[test]
    fn the_background_threads_keep_the_last_logical_cpus() {
        assert_eq!(last_cpus(0xffff, 1), 0x8000);
        assert_eq!(last_cpus(0xffff, 2), 0xc000);
        assert_eq!(last_cpus(0x00ff, 2), 0x00c0);
        assert_eq!(last_cpus(0x0005, 4), 0x0005);
        assert_eq!(last_cpus(0, 2), 0);
        assert_eq!(parse_keep(Some(" 2 ")), 2);
        assert_eq!(parse_keep(Some("0")), 0);
        assert_eq!(parse_keep(Some("9")), 0);
        assert_eq!(parse_keep(None), 0);
    }

    #[test]
    fn a_wait_not_in_play_is_not_counted() {
        let _waiting = begin(false);
        assert_eq!(*WAITS.lock().unwrap_or_else(|e| e.into_inner()), 0);
    }
}
