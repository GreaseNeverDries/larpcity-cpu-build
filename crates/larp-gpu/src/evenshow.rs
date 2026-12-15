//! Local, `LARP_EVEN_SHOW=1` (off unless set; needs `LARP_PRESENT_QUEUE=own`): with frame generation
//! off, each of the title's frames is shown at its own time plus one delay, as frame generation's
//! true pacing shows its pictures (`crate::dlssfg` `Playout`), instead of the moment the card has
//! finished it.
//!
//! Why (2026-12-15, the user: "when i take frame generation off, its a choppy ~30fps, its not the
//! smooth ~30fps of the ps5"; PresentMon at 29.6 fps with DLSS 5 off, `logs\pm-fgoff-f11off-1426.csv`):
//! the title starts its frames on the beat of our frame clock (`crate::frame`) and presents them
//! fairly evenly (33.5 ms apart at the median, 2.9 ms standard deviation), but a Present on the
//! swap chain's queue reaches the screen when the card has finished the frame, and the card's time
//! for a frame went from 26.7 to 41.5 ms (5th to 95th percentile, 4.5 ms standard deviation). Under
//! G-SYNC the screen shows each picture when it comes, so the pictures came 27.8 to 40.7 ms apart
//! (47 % of neighbours 5 ms or more apart) while their content was made on an even beat: judder
//! when the camera turns. A console shows each frame at the display's own beat. Here the frame's
//! Present is held by a thread of ours until the card has finished it and its time has come: its
//! title's present plus a delay held at the least that left a margin over the last frames (raised
//! at once when a frame comes late, lowered a little at a time). A frame that comes later than that
//! is shown when it is made. The title's next present shows a frame still held at once, so nothing
//! waits on it.
//!
//! `LARP_EVEN_SHOW=ab` (for a measurement): on and off in turn, five seconds each by the title's
//! presents, and a line at the end of each window of how evenly its frames reached the screen (with
//! it on: our Present, made once the card has made the frame; off: when the card had made the frame,
//! which with the tearing flag is when it is flipped) against how evenly the title presented them.
//!
//! Costs: the delay (the card's time after the title's present, about 14-20 ms in the frames
//! above, plus a margin) is added to what the player sees; Reflex's present markers are put at the
//! title's present, where it made the call, not at our later Present.

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    On,
    /// On and off in turn ([`AB_WINDOW`] each).
    Ab,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let ab = std::env::var("LARP_EVEN_SHOW").is_ok_and(|v| v.trim().eq_ignore_ascii_case("ab"));
        let mode = if ab {
            Mode::Ab
        } else if larp_core::switch::on("LARP_EVEN_SHOW") {
            Mode::On
        } else {
            Mode::Off
        };
        if mode != Mode::Off {
            tracing::info!(
                ?mode,
                "even show (LARP_EVEN_SHOW): without frame generation each frame is shown at its title's present \
                 plus one delay, once the card has made it, not the moment it is made{}",
                if mode == Mode::Ab { "; on and off in turn, 5 s each, a line for each window" } else { "" }
            );
        }
        mode
    })
}

/// `LARP_EVEN_SHOW` is on (or `ab`): frames without frame generation go through [`hand`].
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// How many of the title's frame times the median is taken over.
const FRAMES: usize = 32;
/// The least time between two of our Presents.
const LEAST: Duration = Duration::from_micros(4500);
/// The most a frame waits for the card before it is shown all the same (a removed device never
/// signals).
const CARD_MOST: Duration = Duration::from_millis(150);
/// The last part of a wait for a frame's time is spent spinning, for a Present on time to well
/// under a millisecond.
const SPIN: Duration = Duration::from_micros(700);
/// `ab`: how long each window lasts.
const AB_WINDOW: Duration = Duration::from_secs(5);

struct Held {
    chain: IDXGISwapChain3,
    /// Our present queue's fence value behind the copy into the back buffer.
    value: u64,
    /// The title's present.
    present: Instant,
    /// Its time after the title's present before.
    frame: Duration,
    /// The median frame time then.
    interval: Duration,
    /// Counts the frames handed over, so that the thread knows the one it looked at is still held.
    number: u64,
    /// `ab`, a window off: the caller presented it; the thread only takes the time the card made it.
    timed_only: bool,
}

// SAFETY: DXGI swap chains are free-threaded; a held frame is presented by one thread at a time
// (under `PRESENTING`).
unsafe impl Send for Held {}

/// A window's frames: when the title presented each and when it reached the screen, in microseconds
/// since the window began, and whether it followed the one before without a break.
#[derive(Default)]
struct Window {
    on: bool,
    began: Option<Instant>,
    frames: Vec<(i64, i64, bool)>,
    last_number: u64,
}

impl Window {
    fn add(&mut self, number: u64, present: Instant, screen: Instant) {
        let began = *self.began.get_or_insert(present);
        let us = |at: Instant| {
            if at >= began { at.duration_since(began).as_micros() as i64 } else { -(began.duration_since(at).as_micros() as i64) }
        };
        let follows = self.last_number != 0 && number == self.last_number + 1;
        self.frames.push((us(present), us(screen), follows));
        self.last_number = number;
    }

    /// The line for the window: the time between frames on the screen and between their presents,
    /// and how far the one is from the other (motion shown faster or slower than it was made).
    fn line(&self) {
        let mut screen = Vec::new();
        let mut error = Vec::new();
        let mut change = Vec::new();
        let mut last_gap: Option<i64> = None;
        for w in self.frames.windows(2) {
            let (p0, s0, _) = w[0];
            let (p1, s1, follows) = w[1];
            if !follows {
                last_gap = None;
                continue;
            }
            let gap = s1 - s0;
            screen.push(gap);
            error.push((gap - (p1 - p0)).abs());
            if let Some(g) = last_gap {
                change.push((gap - g).abs());
            }
            last_gap = Some(gap);
        }
        if screen.len() < 10 {
            return;
        }
        let pct = |v: &mut Vec<i64>, p: usize| {
            v.sort_unstable();
            v[(v.len() * p / 100).min(v.len() - 1)] as f64 / 1000.0
        };
        let n = screen.len();
        let apart5 = change.iter().filter(|&&c| c >= 5000).count() as f64 / change.len().max(1) as f64 * 100.0;
        let err4 = error.iter().filter(|&&e| e >= 4000).count() as f64 / n as f64 * 100.0;
        tracing::info!(
            "even show ab: window {}: {n} gaps; on screen median {:.1} ms (5th {:.1}, 95th {:.1}); change from one gap \
             to the next median {:.1} ms, 95th {:.1}, 5 ms or more {apart5:.0} %; screen gap less present gap median \
             {:.1} ms, 95th {:.1}, 4 ms or more {err4:.0} %",
            if self.on { "ON" } else { "off" },
            pct(&mut screen.clone(), 50),
            pct(&mut screen.clone(), 5),
            pct(&mut screen, 95),
            pct(&mut change.clone(), 50),
            pct(&mut change, 95),
            pct(&mut error.clone(), 50),
            pct(&mut error, 95),
        );
    }
}

#[derive(Default)]
struct State {
    held: Option<Held>,
    number: u64,
    last_present: Option<Instant>,
    last_shown: Option<Instant>,
    frames: [u32; FRAMES],
    filled: usize,
    next: usize,
    playout: crate::dlssfg::Playout,
    /// `ab`: the first frame's present, and the window being measured.
    ab_start: Option<Instant>,
    window: Window,
    // Since the last line: shown at their time, shown when made (late), shown at the title's next
    // present (still held), the summed hold after the card made them in microseconds, the longest.
    on_time: u64,
    late: u64,
    at_next: u64,
    held_us: u64,
    held_most_us: u64,
    line_at: Option<Instant>,
}

impl State {
    fn interval(&self) -> Duration {
        if self.filled == 0 {
            return Duration::from_micros(33_333);
        }
        let mut v = self.frames[..self.filled].to_vec();
        v.sort_unstable();
        Duration::from_micros(u64::from(v[v.len() / 2]))
    }

    /// `ab`: whether the window `present` falls in is on; a new window ends the last one (its line).
    fn ab_on(&mut self, present: Instant) -> bool {
        let start = *self.ab_start.get_or_insert(present);
        let on = (present.saturating_duration_since(start).as_secs() / AB_WINDOW.as_secs()) % 2 == 0;
        if on != self.window.on || self.window.began.is_none() {
            if self.window.began.is_some() {
                self.window.line();
            }
            self.window = Window { on, ..Window::default() };
        }
        on
    }

    fn line(&mut self, now: Instant) {
        let due = self.line_at.get_or_insert(now + Duration::from_secs(5));
        if now < *due {
            return;
        }
        *due = now + Duration::from_secs(5);
        let shown = self.on_time + self.late + self.at_next;
        if shown == 0 {
            return;
        }
        tracing::info!(
            "even show: {shown} frames, {} at their time, {} late (shown when made), {} at the title's next present; \
             held {:.1} ms on average after the card made them (longest {:.1}); delay after the title's present {:.1} ms, \
             median frame {:.1} ms",
            self.on_time,
            self.late,
            self.at_next,
            self.held_us as f64 / shown as f64 / 1000.0,
            self.held_most_us as f64 / 1000.0,
            self.playout.delay().as_secs_f64() * 1000.0,
            self.interval().as_secs_f64() * 1000.0,
        );
        self.on_time = 0;
        self.late = 0;
        self.at_next = 0;
        self.held_us = 0;
        self.held_most_us = 0;
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();
/// Held from taking a frame to the end of its Present: whoever presents holds it.
static PRESENTING: Mutex<()> = Mutex::new(());

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Presents `held` now (the caller holds `PRESENTING`).
fn show(host: &crate::host::Host, held: &Held) {
    crate::host::presented(host.present_swap_chain(&held.chain, None));
}

/// The title's frame was copied into the swap chain's back buffer on our present queue (behind
/// `value` of its fence); `present` is when the title presented it. True: it is shown at its time
/// by our thread (call [`settle`] before anything else of the swap chain's is done at the next
/// present). False (`ab`, a window off): the caller presents it now; its time on the card is taken
/// for the window's line.
pub(crate) fn hand(chain: &IDXGISwapChain3, value: u64, present: Instant) -> bool {
    static THREAD: OnceLock<bool> = OnceLock::new();
    THREAD.get_or_init(|| std::thread::Builder::new().name("larp-even-show".into()).spawn(run).is_ok());
    let mut guard = state();
    let s = guard.get_or_insert_with(State::default);
    let frame = s.last_present.map_or(Duration::from_micros(33_333), |at| present.saturating_duration_since(at));
    s.last_present = Some(present);
    // A frame over three times the median (a load, a menu) is not one to pace by.
    if frame <= s.interval() * 3 {
        s.frames[s.next] = frame.as_micros().min(u128::from(u32::MAX)) as u32;
        s.next = (s.next + 1) % FRAMES;
        s.filled = (s.filled + 1).min(FRAMES);
    }
    s.number += 1;
    let interval = s.interval();
    let held = mode() != Mode::Ab || s.ab_on(present);
    s.held = Some(Held { chain: chain.clone(), value, present, frame, interval, number: s.number, timed_only: !held });
    drop(guard);
    WAKE.notify_one();
    held
}

/// At the title's present, before the swap chain is touched: a frame still held is shown now.
pub(crate) fn settle() {
    if !on() {
        return;
    }
    let _presenting = PRESENTING.lock().unwrap_or_else(|e| e.into_inner());
    let held = state().as_mut().and_then(|s| s.held.take());
    if let Some(held) = held
        && !held.timed_only
        && let Some(host) = crate::host::host()
    {
        show(host, &held);
        let now = Instant::now();
        if let Some(s) = state().as_mut() {
            s.last_shown = Some(now);
            s.at_next += 1;
            if mode() == Mode::Ab {
                s.window.add(held.number, held.present, now);
            }
        }
    }
}

/// Waits for our present queue's fence to reach `value`, at most [`CARD_MOST`].
fn wait_card(value: u64, event: HANDLE) {
    let Some(own) = crate::presentqueue::active() else { return };
    if own.completed() >= value {
        return;
    }
    // SAFETY: our fence and event; a bounded wait.
    unsafe {
        if !event.is_invalid() && own.fence.SetEventOnCompletion(value, event).is_ok() {
            WaitForSingleObject(event, CARD_MOST.as_millis() as u32);
        }
    }
    let until = Instant::now() + Duration::from_millis(2);
    while own.completed() < value && Instant::now() < until {
        std::thread::sleep(Duration::from_micros(100));
    }
}

/// Sleeps until `at`, the last [`SPIN`] spinning.
fn sleep_until(at: Instant) {
    loop {
        let now = Instant::now();
        if now >= at {
            return;
        }
        let left = at - now;
        if left > SPIN {
            std::thread::sleep(left - SPIN);
        } else {
            std::thread::yield_now();
        }
    }
}

fn run() {
    // SAFETY: an auto-reset event of this thread's (the thread lasts as long as the process).
    let event = unsafe { CreateEventW(None, false, false, None) }.unwrap_or_default();
    loop {
        // The frame held, by its number.
        let (number, value, present, frame, interval, timed_only) = {
            let mut guard = state();
            loop {
                if let Some(h) = guard.as_ref().and_then(|s| s.held.as_ref()) {
                    break (h.number, h.value, h.present, h.frame, h.interval, h.timed_only);
                }
                guard = WAKE.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        };
        wait_card(value, event);
        let made = Instant::now();
        if timed_only {
            // `ab`, a window off: presented by the title's thread; flipped when the card made it.
            let mut guard = state();
            if let Some(s) = guard.as_mut()
                && s.held.as_ref().is_some_and(|h| h.number == number)
            {
                s.held = None;
                s.window.add(number, present, made);
                s.last_shown = Some(made);
            }
            continue;
        }
        // Its time, if it is still held.
        let at = {
            let mut guard = state();
            let Some(s) = guard.as_mut() else { continue };
            if s.held.as_ref().is_none_or(|h| h.number != number) {
                continue;
            }
            let not_before = s.last_shown.map_or(made, |at| at + LEAST);
            let (_, at) = s.playout.times(made, present, frame, interval, 1, not_before);
            at.max(made)
        };
        sleep_until(at);
        let _presenting = PRESENTING.lock().unwrap_or_else(|e| e.into_inner());
        let held = {
            let mut guard = state();
            match guard.as_mut() {
                Some(s) if s.held.as_ref().is_some_and(|h| h.number == number) => s.held.take(),
                _ => None,
            }
        };
        let Some(held) = held else { continue };
        let Some(host) = crate::host::host() else { continue };
        show(host, &held);
        let now = Instant::now();
        if let Some(s) = state().as_mut() {
            s.last_shown = Some(now);
            let hold = now.saturating_duration_since(made).as_micros() as u64;
            s.held_us += hold;
            s.held_most_us = s.held_most_us.max(hold);
            if at > made + Duration::from_micros(200) {
                s.on_time += 1;
            } else {
                s.late += 1;
            }
            if mode() == Mode::Ab {
                s.window.add(number, present, now);
            }
            s.line(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_line_needs_frames_that_follow_each_other() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut w = Window { on: true, ..Window::default() };
        for k in 1..=20u64 {
            w.add(k, t + ms(33 * k), t + ms(33 * k + 20));
        }
        assert_eq!(w.frames.iter().filter(|f| f.2).count(), 19);
        // A break in the numbers starts a new run.
        w.add(30, t + ms(33 * 30), t + ms(33 * 30 + 20));
        assert!(!w.frames.last().unwrap().2);
        w.line();
    }

    #[test]
    fn the_median_frame_time_comes_from_the_last_frames() {
        let mut s = State::default();
        assert_eq!(s.interval(), Duration::from_micros(33_333));
        for (i, us) in [30_000u32, 40_000, 33_000, 34_000, 32_000].into_iter().enumerate() {
            s.frames[i] = us;
            s.filled = i + 1;
        }
        assert_eq!(s.interval(), Duration::from_micros(33_000));
    }
}
