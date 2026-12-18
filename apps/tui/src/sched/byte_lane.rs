//! A lane bounded by bytes, `NeverDrop` (RFC-0038 B4): a language server's reader queues each parsed
//! message with its frame's byte count, and waits while the lane holds its bound, so a server that floods
//! the editor is back-pressured (its stdout pipe fills) and nothing is dropped. The loop takes one message
//! per slice. An empty lane takes one item of any size, so the reader never waits on an item that could
//! never fit.

use std::sync::atomic::{AtomicU64, Ordering};

use super::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Pump, VecDeque};

struct Queue<T> {
    items: VecDeque<(T, usize)>,
    /// The sum of the queued items' byte counts.
    bytes: usize,
    /// The receiving half is gone: the sender stops.
    closed: bool,
    /// Producers waiting for room (a test seam, #2297: a test sees a held producer, not a quiet period).
    #[cfg(test)]
    waiting: usize,
}

struct Shared<T> {
    queue: Mutex<Queue<T>>,
    /// Signalled when the loop takes an item or drops its half.
    space: Condvar,
    bound: usize,
    /// How many items were ever queued, raised under the queue's lock as each is queued: the k-th item
    /// taken (FIFO, from 0) was the k-th queued, so a consumer that counts what it takes knows each
    /// item's place in arrival order, and another thread can read the count at a moment of its own
    /// ([`LaneRx::counter`], #2432, #2526).
    pushed: Arc<AtomicU64>,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, Queue<T>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The producer's half: held by the pump thread.
pub(crate) struct LaneTx<T> {
    shared: Arc<Shared<T>>,
    pump: Pump,
}

/// The loop's half: held by the lane's consumer.
pub(crate) struct LaneRx<T> {
    shared: Arc<Shared<T>>,
}

/// The receiving half is gone, or the lane's token tripped: the producer stops.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Closed;

/// A lane of at most `bound` bytes whose producer wakes the loop through `pump` after each send.
pub(crate) fn byte_lane<T>(bound: usize, pump: Pump) -> (LaneTx<T>, LaneRx<T>) {
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue {
            items: VecDeque::new(),
            bytes: 0,
            closed: false,
            #[cfg(test)]
            waiting: 0,
        }),
        space: Condvar::new(),
        bound,
        pushed: Arc::new(AtomicU64::new(0)),
    });
    let rx = LaneRx {
        shared: Arc::clone(&shared),
    };
    (LaneTx { shared, pump }, rx)
}

impl<T> LaneTx<T> {
    /// The lane's pump: the handle its producer thread is started with ([`Pump::spawn`]).
    pub(crate) fn pump(&self) -> &Pump {
        &self.pump
    }

    /// Queue `item`, which stands for `bytes` bytes, then wake the loop. Waits while the lane is not empty
    /// and `item` would take it past its bound (`NeverDrop`); `Err` once the loop's half is gone or the
    /// lane's token tripped.
    pub(crate) fn send(&self, item: T, bytes: usize) -> Result<(), Closed> {
        let mut q = self.shared.lock();
        loop {
            if q.closed || self.pump.cancelled() {
                return Err(Closed);
            }
            if q.items.is_empty() || q.bytes.saturating_add(bytes) <= self.shared.bound {
                break;
            }
            #[cfg(test)]
            {
                q.waiting += 1;
            }
            q = self
                .shared
                .space
                .wait(q)
                .unwrap_or_else(PoisonError::into_inner);
            #[cfg(test)]
            {
                q.waiting -= 1;
            }
        }
        q.bytes += bytes;
        self.shared.pushed.fetch_add(1, Ordering::SeqCst);
        q.items.push_back((item, bytes));
        drop(q);
        self.pump.wake();
        Ok(())
    }

    /// Wake the loop with nothing queued (the producer ended: the loop's next pass sees why). Once the
    /// loop's half closed the lane its consumer is gone, and nobody is woken.
    pub(crate) fn wake(&self) {
        if !self.shared.lock().closed {
            self.pump.wake();
        }
    }
}

impl<T> LaneRx<T> {
    /// How many producers are waiting for room (a test).
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.shared.lock().waiting
    }

    /// Take the oldest item, if any, making room for the producer.
    pub(crate) fn try_recv(&self) -> Option<T> {
        let mut q = self.shared.lock();
        let (item, bytes) = q.items.pop_front()?;
        q.bytes -= bytes;
        drop(q);
        self.shared.space.notify_one();
        Some(item)
    }

    /// The count of items the producer has queued so far, taken or not, shared (#2432, #2526): an item
    /// whose arrival index is below the count read at some moment was queued before that moment.
    pub(crate) fn counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.shared.pushed)
    }

    /// The bytes queued now (`:checkhealth`).
    pub(crate) fn queued_bytes(&self) -> usize {
        self.shared.lock().bytes
    }

    /// Close the lane: drop what is queued and refuse every later send, so a producer blocked on a full
    /// lane returns at once (its `send` is `Err`). Dropping this half does the same.
    pub(crate) fn close(&self) {
        let mut q = self.shared.lock();
        q.closed = true;
        q.items.clear();
        q.bytes = 0;
        drop(q);
        self.shared.space.notify_all();
    }
}

impl<T> Drop for LaneRx<T> {
    fn drop(&mut self) {
        self.close();
    }
}
