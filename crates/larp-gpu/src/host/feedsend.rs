//! Ported from Bandaid 1.0.7 (`efa018b`, `crates/larp-gpu/src/host.rs`: `FeedCopy`, `FeedLists`,
//! `Host::feed_copy_prepare`, `Host::feed_copy_execute`), GPL-3.0-or-later as larp; adapted to
//! LarpCity's copy path ([`Host::copy_send_refs`]).
//!
//! bandaid, `LARP_FEED_SEND=prepared` (`crate::heapfeed::ahead`): the fed heap's copies are
//! recorded into lists of the copy queue's by the feed's own thread, with no submission lock
//! ([`Host::feed_copy_prepare`]), and executed by the submission that sends them, under the
//! submission lock, where the copies were sent before ([`Host::feed_copy_execute`]).
//!
//! Recorded as [`Host::copy_send_refs`] records the same copies: the runs worked out the same way
//! (`copy_stream`, [`copy_runs`]); with copy batching on, all runs in one list, a global
//! copy-to-copy barrier between runs, else a list per run.
//!
//! Where LarpCity differs from Bandaid on purpose: Bandaid executed all lists of a send in one
//! `ExecuteCommandLists` call, its runs a list each. D3D12 lets the lists of one call overlap on
//! the queue (only separate calls are ordered), and a run holds copies that write bytes an
//! earlier run writes, so the later bytes could lose. Here each list goes to the queue in a call
//! of its own: the runs inside a list are ordered by its barriers, the lists by the calls.

use super::*;

/// One copy of the fed heap's for [`Host::feed_copy_prepare`], borrowed from the feed's queue:
/// `len` bytes from `offset` of upload buffer `from` to offset `at` of the card buffer.
pub(crate) struct FeedCopy<'a> {
    pub(crate) from: &'a ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) at: u64,
    pub(crate) len: u64,
    /// Local (`LARP_INPLACE_BRIDGE`): `crate::heapfeed::Queued::bridge`.
    pub(crate) bridge: bool,
}

/// Copy lists recorded and closed by [`Host::feed_copy_prepare`] and not yet on the copy queue,
/// in the order to execute them ([`Host::feed_copy_execute`]), with how many copies they hold
/// and of how many bytes (counted as recorded: joined copies count once).
pub(crate) struct FeedLists {
    kept: Vec<Small>,
    pub(crate) copies: u64,
    pub(crate) bytes: u64,
    /// The lists are on the copy queue already ([`Host::feed_copy_ahead`]).
    sent: bool,
}

impl FeedLists {
    /// How many lists.
    pub(crate) fn lists(&self) -> u64 {
        self.kept.len() as u64
    }
}

impl Host {
    /// bandaid, `LARP_FEED_SEND=prepared` (`crate::heapfeed::prepare`, the feed's own thread, no
    /// submission lock): the recording half of [`Host::copy_send_refs`] for the fed heap's
    /// copies, all into the card buffer `to`. The runs of `copies` (in the order they were
    /// queued) are worked out and recorded, and the lists closed; nothing goes to the copy queue.
    /// The upload buffers and the card buffer are the caller's to keep until the submission that
    /// executes the lists has finished.
    pub(crate) fn feed_copy_prepare(&self, to: &ID3D12Resource, copies: &[FeedCopy<'_>]) -> FeedLists {
        let _zone = larp_tracy::zone!("feed_copy_prepare");
        let mut out = FeedLists { kept: Vec::new(), copies: 0, bytes: 0, sent: false };
        if copies.is_empty() {
            return out;
        }
        // (bandaid `LARP_HEAP_COPY_COMPACT=1`: cut to the last writer of each byte, `crate::heapcopies`.)
        let mut refs: Vec<CopyRef<'_>> = Vec::with_capacity(copies.len());
        crate::heapcopies::push_refs(&mut refs, to, copies.len(), |i| {
            let c = &copies[i];
            (c.from, c.offset, c.at, c.len, c.bridge)
        });
        let opt = crate::perf_flags::opt_copy_batch();
        let info = |i: usize| {
            let c = &refs[i];
            (c.to.as_raw() as usize, c.from.as_raw() as usize, c.at, c.offset, c.len, c.class as usize)
        };
        let mut runs = copy_stream::prepare(refs.len(), info, || copy_runs(&refs));
        let count = runs.len();
        if count == 0 {
            return out;
        }
        let (mut recorded, mut bytes) = (0u64, 0u64);
        let mut emit_run = |list: &ID3D12GraphicsCommandList, k: usize| {
            runs.emit(k, info, opt, |i, len| {
                let c = &refs[i];
                // SAFETY: the list is open and the caller keeps both buffers alive.
                // Emission joins only contiguous ranges in the same pair of buffers.
                unsafe { list.CopyBufferRegion(c.to, c.at, c.from, c.offset, len) };
                recorded += 1;
                bytes += len;
            });
        };
        let mut first_list: Option<Small> = None;
        if opt && count > 1 {
            let Some((lease, list)) = self.copy_list() else {
                fail(format_args!("no list for the copy queue"));
            };
            if let Ok(list7) = list.cast::<ID3D12GraphicsCommandList7>() {
                let global = D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_COPY,
                    SyncAfter: D3D12_BARRIER_SYNC_COPY,
                    AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
                    AccessAfter: D3D12_BARRIER_ACCESS_COPY_DEST,
                };
                let group = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global },
                };
                // SAFETY: `list` is open on this thread's copy allocator; buffers stay live
                // until the executing submission finishes; the global COPY_DEST->COPY_DEST
                // barrier orders overlapping runs on the copy queue.
                let closed = unsafe {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        for k in 0..count {
                            if k > 0 {
                                list7.Barrier(&[group]);
                            }
                            emit_run(&list, k);
                        }
                        list.Close()
                    })
                };
                if let Err(e) = closed {
                    fail(format_args!("copies could not be recorded for the copy queue ({e})"));
                }
                // Recording is done: the allocator may take this thread's next list.
                lease.closed();
                out.kept.push((lease, list));
                out.copies = recorded;
                out.bytes = bytes;
                return out;
            }
            // Reuse the already-open base list for the first fallback run.
            first_list = Some((lease, list));
        }
        for k in 0..count {
            let Some((lease, list)) = first_list.take().or_else(|| self.copy_list()) else {
                fail(format_args!("no list for the copy queue"));
            };
            // SAFETY: the list's last submission finished; live buffers (the caller keeps them
            // until the executing submission has finished).
            let closed = unsafe {
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    emit_run(&list, k);
                    list.Close()
                })
            };
            if let Err(e) = closed {
                fail(format_args!("copies could not be recorded for the copy queue ({e})"));
            }
            lease.closed();
            out.kept.push((lease, list));
        }
        out.copies = recorded;
        out.bytes = bytes;
        out
    }

    /// `LARP_FEED_SEND=sent` (`crate::heapfeed::prepare`, the feed's own thread, no submission
    /// lock): the lists just recorded ([`Host::feed_copy_prepare`]) go to the copy queue now, in
    /// order, each in an `ExecuteCommandLists` call of its own (see the module's note). Nothing
    /// else is done here: the submission that takes the batch keeps the lists under its number
    /// and signals the copy queue's fence behind them ([`Host::feed_copy_execute`], which sends
    /// nothing for them), so the lists, their allocators and the buffers they read stay until
    /// that submission, whose queue waited for the fence, has finished. The caller keeps the
    /// order against the fed heap's other copies (`crate::heapfeed::SENT_AHEAD`); copies of the
    /// other classes write other buffers.
    pub(crate) fn feed_copy_ahead(&self, lists: &mut FeedLists) {
        let _zone = larp_tracy::zone!("feed_copy_ahead");
        for (_, list) in &lists.kept {
            let executed = crate::submitzones::host(|| -> windows::core::Result<()> {
                let closed: ID3D12CommandList = list.cast()?;
                // SAFETY: a closed list of the copy queue's; the queue is free-threaded.
                unsafe { self.copy_queue.ExecuteCommandLists(&[Some(closed)]) };
                self.seen_removed("fed-heap copies on the copy queue", std::panic::Location::caller());
                Ok(())
            });
            if let Err(e) = executed {
                fail(format_args!("copies could not be sent ahead on the copy queue ({e})"));
            }
        }
        lists.sent = true;
    }

    /// bandaid, `LARP_FEED_SEND=prepared` (`crate::heapfeed::take_tail`, under the submission
    /// lock, ahead of submission `number`'s lists): the executing half of
    /// [`Host::copy_send_refs`]. The lists of `batches` ([`Host::feed_copy_prepare`]) go to the copy
    /// queue in the order given, each in an `ExecuteCommandLists` call of its own (see the module's
    /// note), and are kept under `number` as [`Host::copy_send_refs`] keeps its lists; the copy
    /// queue's fence is signalled behind them with the submission's other copies.
    pub(crate) fn feed_copy_execute(&self, number: u64, batches: Vec<FeedLists>) {
        let _zone = larp_tracy::zone!("feed_copy_execute");
        let (mut lists, mut sent, mut bytes) = (0u64, 0u64, 0u64);
        for batch in batches {
            sent += batch.copies;
            bytes += batch.bytes;
            let ahead = batch.sent;
            for (lease, list) in batch.kept {
                // (`LARP_FEED_SEND=sent`: on the queue already, [`Host::feed_copy_ahead`].)
                if !ahead {
                    let executed = crate::submitzones::host(|| -> windows::core::Result<()> {
                        let closed: ID3D12CommandList = list.cast()?;
                        // SAFETY: a closed list of the copy queue's, in the order its copies were queued.
                        unsafe { self.copy_queue.ExecuteCommandLists(&[Some(closed)]) };
                        self.seen_removed("fed-heap copies on the copy queue", std::panic::Location::caller());
                        Ok(())
                    });
                    if let Err(e) = executed {
                        fail(format_args!("copies could not be sent on the copy queue ({e})"));
                    }
                }
                keep_copy(number, (lease, list));
                lists += 1;
                COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
            }
        }
        COPY_COUNTS[2 * CopyClass::Heap as usize].fetch_add(sent, Ordering::Relaxed);
        COPY_COUNTS[2 * CopyClass::Heap as usize + 1].fetch_add(bytes, Ordering::Relaxed);
        COPY_COUNTS[COPY_LIST_COUNT].fetch_add(lists, Ordering::Relaxed);
    }
}
