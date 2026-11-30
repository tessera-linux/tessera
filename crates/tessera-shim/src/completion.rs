//! Work whose completion comes later: the fences a queue `Signal` sets and the bottom-of-pipe values an `Execute` writes, kept
//! by the serial of the batch that carries them until the native renderer says the batch has finished.

use std::collections::VecDeque;
use crate::ledger::{LockId, Tracked};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::object::Retained;
use crate::queue::BottomWrite;

/// What waits for a serial.
pub(crate) enum Item {
    /// A fence that reaches `value` (the fence is kept alive until then).
    Fence { fence: Retained, value: u64 },
    /// The bottom-of-pipe writes of an `Execute`.
    Writes(Vec<BottomWrite>),
}

// SAFETY: a `Retained` holds a pointer to a shim object whose reference count is atomic and whose methods are called from any
// thread by the COM contract; the item is used by one thread at a time.
unsafe impl Send for Item {}

/// The items by serial and how far the completion has come.
pub(crate) struct Completions {
    waiting: Tracked<VecDeque<(u64, Item)>>,
    completed: AtomicU64,
}

impl Completions {
    pub(crate) const fn new() -> Self {
        Self { waiting: Tracked::new(LockId::Completions, VecDeque::new()), completed: AtomicU64::new(0) }
    }

    /// Items waiting for their serial.
    pub(crate) fn waiting(&self) -> usize {
        self.waiting.lock().len()
    }

    /// Keeps `item` for `serial`; when that serial has completed already the item is applied now, by `apply`.
    pub(crate) fn register(&self, serial: u64, item: Item, mut apply: impl FnMut(Item)) {
        let mut q = self.waiting.lock();
        if serial <= self.completed.load(Ordering::Acquire) {
            drop(q);
            apply(item);
        } else {
            q.push_back((serial, item));
        }
    }

    /// Everything up to `upto` has finished: applies the items of those serials in the order they were registered.
    /// `u64::MAX` completes everything, now and for the future (a lost renderer).
    pub(crate) fn complete(&self, upto: u64, mut apply: impl FnMut(Item)) {
        let ready: Vec<Item> = {
            let mut q = self.waiting.lock();
            if upto <= self.completed.load(Ordering::Acquire) {
                return;
            }
            self.completed.store(upto, Ordering::Release);
            let mut ready = Vec::new();
            let mut keep = VecDeque::with_capacity(q.len());
            while let Some((serial, item)) = q.pop_front() {
                if serial <= upto {
                    ready.push(item);
                } else {
                    keep.push_back((serial, item));
                }
            }
            *q = keep;
            ready
        };
        for item in ready {
            apply(item);
        }
    }

    /// Forgets the waiting items without releasing them (the device they belong to is going away).
    pub(crate) fn leak(&self) {
        let mut q = self.waiting.lock();
        for (_, item) in q.drain(..) {
            std::mem::forget(item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn writes(n: u64) -> Item {
        Item::Writes(vec![BottomWrite { address: n, value: n, bytes: 8, timestamp: 0 }])
    }

    fn tag(item: &Item) -> u64 {
        match item {
            Item::Writes(w) => w[0].address,
            Item::Fence { .. } => 0,
        }
    }

    #[test]
    fn items_are_applied_in_order_when_their_serial_completes() {
        let c = Completions::new();
        let mut applied = Vec::new();
        c.register(2, writes(20), |i| applied.push(tag(&i)));
        c.register(1, writes(10), |i| applied.push(tag(&i)));
        c.register(5, writes(50), |i| applied.push(tag(&i)));
        assert!(applied.is_empty());
        assert_eq!(c.waiting(), 3);
        c.complete(2, |i| applied.push(tag(&i)));
        assert_eq!(applied, [20, 10], "registration order, the serials that completed");
        c.complete(1, |i| applied.push(tag(&i)));
        assert_eq!(applied.len(), 2, "a smaller serial changes nothing");
        c.complete(9, |i| applied.push(tag(&i)));
        assert_eq!(applied, [20, 10, 50]);
        assert_eq!(c.waiting(), 0);
    }

    #[test]
    fn an_item_for_a_serial_that_is_done_is_applied_at_once_and_a_loss_completes_the_future() {
        let c = Completions::new();
        c.complete(4, |_| {});
        let mut applied = Vec::new();
        c.register(3, writes(1), |i| applied.push(tag(&i)));
        assert_eq!(applied, [1]);
        c.register(9, writes(2), |i| applied.push(tag(&i)));
        assert_eq!(applied.len(), 1);
        c.complete(u64::MAX, |i| applied.push(tag(&i)));
        c.register(1_000_000, writes(3), |i| applied.push(tag(&i)));
        assert_eq!(applied, [1, 2, 3]);
    }
}
