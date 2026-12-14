//! `LARP_PRESENT_QUEUE=own` (off unless set): the swap chain is made on a queue of its own, a direct
//! queue of high priority, instead of the title's graphics queue, and frame generation's lists that show
//! a picture run there (`crate::dlssfg`), each behind a wait for what it shows.
//!
//! Why: a Present reaches the screen when the queue it was made on reaches it. On the graphics queue that
//! is behind every list of the title's next frame already sent, anything from nothing to most of a frame
//! (the card is about three quarters busy in play on the PC this was measured on), so the pictures the
//! pacer shows at even times reached the screen unevenly. On a queue of its own a picture's copy waits
//! only for that picture.
//!
//! Order between the queues:
//! - a list here waits for the graphics-queue fence value of what it reads ([`Own::run`]);
//! - the host's own present (frames frame generation does not show: menus, loading) draws into a stand-in
//!   of the back buffer on the graphics queue, and a list here copies that into the back buffer behind a
//!   wait for the graphics queue ([`Own::stand_in`], [`Own::copy_to_back`]): the system makes a back buffer
//!   wait for the screen to let it go only on the swap chain's own queue, and a write to one still shown
//!   from another queue removes the device ("a shared resource with read-only access", 0x887A002B, seen in
//!   the first try of this switch). The host's next draw into the stand-in waits for that copy
//!   (`crate::host::Host::graphics_wait`);
//! - frame generation's next generation waits for every list here, since it writes the pictures they
//!   read (`crate::dlssfg`);
//! - before the swap chain's buffers are made again or it goes, everything here has run ([`flush`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
    D3D12_COMMAND_QUEUE_PRIORITY_HIGH, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT, ID3D12CommandAllocator, ID3D12CommandQueue,
    ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::core::{Interface, w};

/// Our queue and the fence signalled behind what is sent to it.
pub(crate) struct Own {
    pub(crate) queue: ID3D12CommandQueue,
    pub(crate) fence: ID3D12Fence,
    /// The value last signalled here; held while sending, so the values go up in the order sent.
    sent: Mutex<u64>,
    /// The host's present's stand-in and the lists that copy it into the back buffer.
    copies: Mutex<Copies>,
}

#[derive(Default)]
struct Copies {
    stand_in: Option<ID3D12Resource>,
    /// Stand-ins replaced (another size or format), each until our fence passes its value.
    retired: Vec<(u64, ID3D12Resource)>,
    /// Lists of ours, each with our fence's value behind its last run.
    lists: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u64)>,
}

// SAFETY: D3D12 queues and fences are free-threaded; the value is behind its lock.
unsafe impl Send for Own {}
// SAFETY: as above.
unsafe impl Sync for Own {}

static OWN: OnceLock<Option<Own>> = OnceLock::new();

/// The swap chain in use was made on our queue.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// `LARP_PRESENT_QUEUE=own`.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PRESENT_QUEUE").is_ok_and(|v| v.trim().eq_ignore_ascii_case("own")))
}

/// The queue to make a swap chain on: ours with the switch (made at the first call), else `graphics`;
/// and whether it is ours. Tell [`made`] whether the swap chain was made on it.
pub(crate) fn for_swap_chain(device: &ID3D12Device, graphics: &ID3D12CommandQueue) -> (ID3D12CommandQueue, bool) {
    if wanted()
        && let Some(own) = OWN.get_or_init(|| make(device)).as_ref()
    {
        (own.queue.clone(), true)
    } else {
        (graphics.clone(), false)
    }
}

/// A swap chain was made: on our queue (`ours`) or not.
pub(crate) fn made(ours: bool) {
    let was = ACTIVE.swap(ours, Ordering::AcqRel);
    if ours && !was {
        tracing::info!("present queue: the swap chain is on a queue of its own (LARP_PRESENT_QUEUE=own)");
    }
}

/// Ours, while the swap chain in use is on it.
pub(crate) fn active() -> Option<&'static Own> {
    if ACTIVE.load(Ordering::Acquire) { OWN.get().and_then(Option::as_ref) } else { None }
}

/// The value our fence has reached (0 without our queue).
pub(crate) fn completed() -> u64 {
    OWN.get().and_then(Option::as_ref).map_or(0, Own::completed)
}

fn make(device: &ID3D12Device) -> Option<Own> {
    let desc = D3D12_COMMAND_QUEUE_DESC {
        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
        Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
        Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
        NodeMask: 0,
    };
    // SAFETY: plain object creation.
    let made = unsafe {
        device.CreateCommandQueue::<ID3D12CommandQueue>(&desc).and_then(|queue| {
            let fence = device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE)?;
            let _ = queue.SetName(w!("larp present queue"));
            Ok((queue, fence))
        })
    };
    match made {
        Ok((queue, fence)) => Some(Own { queue, fence, sent: Mutex::new(0), copies: Mutex::new(Copies::default()) }),
        Err(e) => {
            tracing::warn!(error = %e, "present queue: not made; the swap chain stays on the graphics queue");
            None
        }
    }
}

impl Own {
    fn held(&self) -> MutexGuard<'_, u64> {
        self.sent.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Signals our fence behind what was sent here: the value.
    fn signal(sent: &mut u64, queue: &ID3D12CommandQueue, fence: &ID3D12Fence) -> windows::core::Result<u64> {
        // SAFETY: our queue and fence.
        unsafe { queue.Signal(fence, *sent + 1) }?;
        *sent += 1;
        Ok(*sent)
    }

    /// Runs `list` (closed) here behind a wait for `after` (another queue's fence and value), and signals
    /// our fence behind it: the value.
    pub(crate) fn run(&self, list: &ID3D12GraphicsCommandList, after: (&ID3D12Fence, u64)) -> windows::core::Result<u64> {
        let mut sent = self.held();
        // SAFETY: our queue; a closed list; the caller's fence.
        unsafe {
            if after.1 != 0 {
                self.queue.Wait(after.0, after.1)?;
            }
            self.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
        }
        // Local (removal hunt): `crate::host::Host::seen_removed`.
        if let Some(host) = crate::host::host() {
            host.seen_removed("a list on the present queue", std::panic::Location::caller());
        }
        Self::signal(&mut sent, &self.queue, &self.fence)
    }

    /// A Present was made here: our fence is signalled behind it (`crate::host::presented`), so the
    /// graphics queue can wait for it ([`sent`](Self::sent)).
    pub(crate) fn presented(&self) {
        let mut sent = self.held();
        let _ = Self::signal(&mut sent, &self.queue, &self.fence);
    }

    /// The value last signalled here.
    pub(crate) fn sent(&self) -> u64 {
        *self.held()
    }

    /// The value our fence has reached.
    pub(crate) fn completed(&self) -> u64 {
        // SAFETY: our fence.
        unsafe { self.fence.GetCompletedValue() }
    }

    /// The host's present draws into this instead of the swap chain's buffer `back` (its size, format and
    /// flags), on the graphics queue; at rest in the present (common) state. Made at the first call and
    /// again for another size or format.
    pub(crate) fn stand_in(&self, device: &ID3D12Device, back: &ID3D12Resource) -> Option<ID3D12Resource> {
        let mut copies = self.copies.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: plain queries of live resources.
        let want = unsafe { back.GetDesc() };
        if let Some(have) = copies.stand_in.as_ref() {
            // SAFETY: as above.
            let had = unsafe { have.GetDesc() };
            if (had.Width, had.Height, had.Format) == (want.Width, want.Height, want.Format) {
                return Some(have.clone());
            }
        }
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture like the back buffer.
        let result = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &want, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
        };
        match (result, made) {
            (Ok(()), Some(made)) => {
                // SAFETY: plain naming.
                let _ = unsafe { made.SetName(w!("larp present stand-in")) };
                let sent = self.sent();
                if let Some(old) = copies.stand_in.replace(made.clone()) {
                    copies.retired.push((sent, old));
                }
                Some(made)
            }
            (result, _) => {
                tracing::warn!(error = ?result.err(), "present queue: no stand-in of the back buffer; the frame is not shown");
                None
            }
        }
    }

    /// Copies `from` (the stand-in, written on the graphics queue up to `after`) into the swap chain's
    /// buffer `back`, here: the value of our fence behind the copy.
    pub(crate) fn copy_to_back(
        &self,
        device: &ID3D12Device,
        from: &ID3D12Resource,
        back: &ID3D12Resource,
        after: (&ID3D12Fence, u64),
    ) -> windows::core::Result<u64> {
        let mut copies = self.copies.lock().unwrap_or_else(|e| e.into_inner());
        let finished = self.completed();
        copies.retired.retain(|(value, _)| *value > finished);
        let index = match copies.lists.iter().position(|(_, _, sent)| *sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let (allocator, list) = unsafe {
                    let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                    let list: ID3D12GraphicsCommandList =
                        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                    crate::host::name(&list, || "larp present queue list".into());
                    list.Close()?;
                    (allocator, list)
                };
                copies.lists.push((allocator, list, 0));
                copies.lists.len() - 1
            }
        };
        let (allocator, list, _) = &copies.lists[index];
        // SAFETY: the list's last run has finished; live resources in the states named (both at rest in
        // the present state, the back buffer by the system, the stand-in by the host's present).
        unsafe {
            allocator.Reset()?;
            list.Reset(allocator, None)?;
            use crate::host::transition;
            list.ResourceBarrier(&[
                transition(from, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE),
                transition(back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            list.CopyResource(back, from);
            list.ResourceBarrier(&[
                transition(from, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT),
                transition(back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT),
            ]);
            list.Close()?;
        }
        let value = self.run(list, after)?;
        copies.lists[index].2 = value;
        Ok(value)
    }

    /// Waits until everything sent here has run (at most two seconds: a removed device never signals).
    fn settle(&self) {
        let value = {
            let mut sent = self.held();
            match Self::signal(&mut sent, &self.queue, &self.fence) {
                Ok(value) => value,
                Err(_) => return,
            }
        };
        let until = Instant::now() + Duration::from_secs(2);
        while self.completed() < value && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

/// Before the swap chain's buffers are made again, or it goes, or frame generation's lists are let go:
/// everything sent to our queue has run. Nothing without our queue.
pub(crate) fn flush() {
    if let Some(own) = OWN.get().and_then(Option::as_ref) {
        own.settle();
    }
}
