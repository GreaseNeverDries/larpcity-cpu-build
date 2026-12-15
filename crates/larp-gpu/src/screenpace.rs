//! How evenly pictures reach the screen: the time between every swap chain
//! Present of ours (the title's own pictures and the generated ones alike),
//! logged beside the line of the title's own presents (`crate::host`
//! `Meter::intervals_line`).
//!
//! The title's line says how even the game's frames are; with frame
//! generation the screen shows two or three pictures for each of them, spaced
//! by the pacer (`crate::dlssfg` `pacer`), and what the player sees as uneven
//! motion is the spacing of those. "Hitches" are intervals over one and a
//! half times the median: a picture held visibly longer than its neighbours.
//!
//! A Present's call is not its picture's arrival: the copy into the back buffer
//! and the Present run on a queue of the card, behind what was sent to it
//! before. So frame generation also tells each picture it shows ([`shown`]): a
//! thread of ours waits for the card to finish that picture's copy and takes
//! the time ("ready on the card"). With tearing allowed the flip follows at
//! once; that line is the closest to what the screen shows.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::Graphics::Direct3D12::ID3D12Fence;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

struct Pace {
    last: Option<Instant>,
    /// Microseconds between consecutive Presents since the last line.
    intervals: Vec<u32>,
}

static PACE: Mutex<Pace> = Mutex::new(Pace { last: None, intervals: Vec::new() });

/// Since the last line: frame generation's swap chain Presents (count, summed and longest
/// microseconds inside the call), and the title's waits for the pacer's lock at its present
/// (count, summed and longest microseconds).
static CALLS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn add(at: usize, took: Duration) {
    let us = took.as_micros().min(u128::from(u64::MAX)) as u64;
    CALLS[at].fetch_add(1, Ordering::Relaxed);
    CALLS[at + 1].fetch_add(us, Ordering::Relaxed);
    CALLS[at + 2].fetch_max(us, Ordering::Relaxed);
}

/// A swap chain Present of frame generation's took `took` (`crate::dlssfg`).
pub(crate) fn present_took(took: Duration) {
    add(0, took);
}

/// The title waited `took` for the pacer's lock at its present (`crate::dlssfg`).
pub(crate) fn title_waited(took: Duration) {
    add(3, took);
}

/// The kinds of pictures frame generation shows ([`shown`]): a frame's first generated one, its
/// other generated ones, the title's own.
pub(crate) const FIRST: u8 = 0;
pub(crate) const GENERATED: u8 = 1;
pub(crate) const KEPT: u8 = 2;
const KINDS: [&str; 3] = ["the first generated", "the other generated", "the title's own"];

struct Watched {
    fence: ID3D12Fence,
    value: u64,
    kind: u8,
    called: Instant,
}

// SAFETY: a D3D12 fence is free-threaded.
unsafe impl Send for Watched {}

static TO_WATCH: Mutex<Option<std::sync::mpsc::Sender<Watched>>> = Mutex::new(None);

/// Since the last line: microseconds between pictures ready on the card, all of them and by the kind of
/// the later one; and from each picture's show to its being ready, by kind.
struct Ready {
    last: Option<Instant>,
    intervals: Vec<u32>,
    before: [Vec<u32>; 3],
    lag: [Vec<u32>; 3],
}

static READY: Mutex<Ready> = Mutex::new(Ready {
    last: None,
    intervals: Vec::new(),
    before: [Vec::new(), Vec::new(), Vec::new()],
    lag: [Vec::new(), Vec::new(), Vec::new()],
});

/// Frame generation sent the copy of a picture of `kind` and its Present; the card has finished the copy
/// when `fence` reaches `value`.
pub(crate) fn shown(kind: u8, fence: &ID3D12Fence, value: u64) {
    let mut to = TO_WATCH.lock().unwrap_or_else(|e| e.into_inner());
    if to.is_none() {
        let (send, take) = std::sync::mpsc::channel();
        if std::thread::Builder::new().name("larp-screen-watch".into()).spawn(move || watch(take)).is_err() {
            return;
        }
        *to = Some(send);
    }
    if let Some(send) = to.as_ref() {
        let _ = send.send(Watched { fence: fence.clone(), value, kind, called: Instant::now() });
    }
}

/// Waits for each picture in turn and notes when it was ready.
fn watch(take: std::sync::mpsc::Receiver<Watched>) {
    // SAFETY: plain object creation (auto-reset, unsignalled).
    let event = unsafe { CreateEventW(None, false, false, None) }.ok();
    for w in take {
        // SAFETY: the fence is live (held here); the event is ours.
        unsafe {
            if w.fence.GetCompletedValue() < w.value {
                let waited = event.is_some_and(|e| {
                    w.fence.SetEventOnCompletion(w.value, e).is_ok() && WaitForSingleObject(e, 1000) == WAIT_OBJECT_0
                });
                if !waited {
                    let until = Instant::now() + Duration::from_secs(1);
                    while w.fence.GetCompletedValue() < w.value && Instant::now() < until {
                        std::thread::sleep(Duration::from_micros(200));
                    }
                }
            }
        }
        let now = Instant::now();
        let us = |d: Duration| d.as_micros().min(u128::from(u32::MAX)) as u32;
        let kind = usize::from(w.kind.min(KEPT));
        let mut ready = READY.lock().unwrap_or_else(|e| e.into_inner());
        if ready.intervals.len() >= 1 << 16 {
            continue;
        }
        let lag = us(now.duration_since(w.called));
        ready.lag[kind].push(lag);
        if let Some(last) = ready.last.replace(now) {
            let between = us(now.duration_since(last));
            if between < 1_000_000 {
                ready.intervals.push(between);
                ready.before[kind].push(between);
            }
        }
    }
}

/// The median and 95th percentile of `values` (microseconds) in ms; zeros for none.
fn median_p95(values: &mut [u32]) -> (f64, f64) {
    if values.is_empty() {
        return (0.0, 0.0);
    }
    values.sort_unstable();
    let at = |share: f64| f64::from(values[((values.len() - 1) as f64 * share).round() as usize]) / 1e3;
    (at(0.5), at(0.95))
}

/// A swap chain Present of ours returned (`crate::host::presented`).
pub(crate) fn presented() {
    let now = Instant::now();
    let mut pace = PACE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(last) = pace.last.replace(now) {
        let us = now.duration_since(last).as_micros().min(u128::from(u32::MAX)) as u32;
        // (A pause, a load or a minimised window is not a picture's interval.)
        if us < 1_000_000 && pace.intervals.len() < 1 << 16 {
            pace.intervals.push(us);
        }
    }
}

/// The figures of a stretch: (count, median, 95th, 99th, longest, change median, change 95th, largest change,
/// hitches), the times in ms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Figures {
    pub(crate) count: usize,
    pub(crate) median: f64,
    pub(crate) p95: f64,
    pub(crate) p99: f64,
    pub(crate) longest: f64,
    pub(crate) change_median: f64,
    pub(crate) change_p95: f64,
    pub(crate) change_largest: f64,
    pub(crate) hitches: usize,
}

/// Figures of `intervals` (microseconds, in the order they came), or `None` for fewer than two.
pub(crate) fn figures(intervals: &[u32]) -> Option<Figures> {
    if intervals.len() < 2 {
        return None;
    }
    let mut changes: Vec<u32> = intervals.windows(2).map(|w| w[0].abs_diff(w[1])).collect();
    let mut sorted = intervals.to_vec();
    sorted.sort_unstable();
    changes.sort_unstable();
    let at = |s: &[u32], share: f64| f64::from(s[((s.len() - 1) as f64 * share).round() as usize]) / 1e3;
    let median = at(&sorted, 0.5);
    let hitches = intervals.iter().filter(|&&us| f64::from(us) / 1e3 > median * 1.5).count();
    Some(Figures {
        count: intervals.len(),
        median,
        p95: at(&sorted, 0.95),
        p99: at(&sorted, 0.99),
        longest: at(&sorted, 1.0),
        change_median: at(&changes, 0.5),
        change_p95: at(&changes, 0.95),
        change_largest: at(&changes, 1.0),
        hitches,
    })
}

/// Logs the line of the pictures on screen since the last line, and starts a new stretch.
pub(crate) fn line() {
    lines();
    // Local: `LARP_FG_GRID=ab` switches here, after the lines of the stretch it had.
    crate::dlssfg::grid_line();
    // Local: frame generation's resets and their causes, every build (`crate::dlssfg::reset_line`).
    crate::dlssfg::reset_line();
    // Local: `LARP_FG_HOLD` (`crate::dlssfg::hold_setting`), our presents as the screen sees them.
    crate::dlssfg::hold_line();
    // Local: `LARP_POST_PROBE` (`crate::postprobe`), the same way.
    crate::postprobe::line();
    // Local: `LARP_NR_QUEUE` (`crate::dlssfg` `queue`), the same way.
    crate::dlssfg::queue_line();
}

fn lines() {
    let c: [u64; 6] = std::array::from_fn(|i| CALLS[i].swap(0, Ordering::Relaxed));
    if c[0] != 0 || c[3] != 0 {
        let mean = |n: u64, sum: u64| if n == 0 { 0.0 } else { sum as f64 / n as f64 / 1e3 };
        tracing::info!(
            "frame generation's swap chain Presents {}: inside the call {:.2} ms on average, longest {:.1}; the title's waits for the pacer's lock at its present {}: {:.2} ms on average, longest {:.1}",
            c[0],
            mean(c[0], c[1]),
            c[2] as f64 / 1e3,
            c[3],
            mean(c[3], c[4]),
            c[5] as f64 / 1e3,
        );
    }
    ready_line();
    let intervals = std::mem::take(&mut PACE.lock().unwrap_or_else(|e| e.into_inner()).intervals);
    let Some(f) = figures(&intervals) else { return };
    tracing::info!(
        "Presents of ours (when called) over {}: between them median {:.1} ms, 95th percentile {:.1}, 99th {:.1}, longest {:.1}; \
         change from one to the next: median {:.1} ms, 95th percentile {:.1}, largest {:.1}; hitches (over 1.5x the \
         median) {} ({:.1}%)",
        f.count,
        f.median,
        f.p95,
        f.p99,
        f.longest,
        f.change_median,
        f.change_p95,
        f.change_largest,
        f.hitches,
        f.hitches as f64 * 100.0 / f.count as f64,
    );
}

/// The line of the pictures ready on the card since the last line ([`shown`]).
fn ready_line() {
    let mut ready = READY.lock().unwrap_or_else(|e| e.into_inner());
    let intervals = std::mem::take(&mut ready.intervals);
    let mut before = std::mem::take(&mut ready.before);
    let mut lag = std::mem::take(&mut ready.lag);
    drop(ready);
    let Some(f) = figures(&intervals) else { return };
    let by = |values: &mut [Vec<u32>; 3]| {
        (0..3)
            .map(|k| {
                let (m, p) = median_p95(&mut values[k]);
                format!("{} {m:.1} ms ({p:.1})", KINDS[k])
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    tracing::info!(
        "pictures ready on the card over {}: between them median {:.1} ms, 95th percentile {:.1}, 99th {:.1}, longest \
         {:.1}; change from one to the next: median {:.1} ms, 95th percentile {:.1}, largest {:.1}; hitches (over 1.5x \
         the median) {} ({:.1}%); before each, by its kind, median (95th): {}; from its show to ready: {}",
        f.count,
        f.median,
        f.p95,
        f.p99,
        f.longest,
        f.change_median,
        f.change_p95,
        f.change_largest,
        f.hitches,
        f.hitches as f64 * 100.0 / f.count as f64,
        by(&mut before),
        by(&mut lag),
    );
}

#[cfg(test)]
mod tests {
    use super::figures;

    #[test]
    fn even_pictures_have_no_change_and_no_hitch() {
        let f = figures(&[11_111; 90]).unwrap();
        assert_eq!(f.count, 90);
        assert!((f.median - 11.111).abs() < 1e-9);
        assert_eq!(f.change_median, 0.0);
        assert_eq!(f.change_largest, 0.0);
        assert_eq!(f.hitches, 0);
    }

    #[test]
    fn a_held_picture_is_one_hitch_and_two_large_changes() {
        let mut v = vec![16_667u32; 30];
        v[10] = 33_333;
        let f = figures(&v).unwrap();
        assert_eq!(f.hitches, 1);
        assert!((f.change_largest - 16.666).abs() < 1e-9);
        assert!((f.longest - 33.333).abs() < 1e-9);
    }

    #[test]
    fn fewer_than_two_intervals_say_nothing() {
        assert!(figures(&[]).is_none());
        assert!(figures(&[5_000]).is_none());
    }
}
