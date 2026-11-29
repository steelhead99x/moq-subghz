//! Fixed-size single-producer single-consumer event ring: SDK callbacks push (they run on the
//! driver's task and must not block or allocate), one application task pops. Full ring: the new
//! event is dropped and counted, never blocks the driver.
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

pub struct EventRing<T: Copy, const N: usize> {
    buf: [UnsafeCell<MaybeUninit<T>>; N],
    /// Next slot to write (producer owns it).
    head: AtomicUsize,
    /// Next slot to read (consumer owns it).
    tail: AtomicUsize,
    dropped: AtomicU32,
    /// Producer lock of [`EventRing::push_shared`].
    producer: AtomicBool,
}

// SAFETY: a slot is written only by the producer while it is outside [tail, head) and read only by
// the consumer while it is inside; head and tail are published with release and read with acquire,
// so a slot's write happens-before its read. Correct for one consumer and either one producer
// using `push` or any number using `push_shared` (whose lock admits one producer at a time).
unsafe impl<T: Copy + Send, const N: usize> Sync for EventRing<T, N> {}

impl<T: Copy, const N: usize> EventRing<T, N> {
    const OK: () = assert!(N >= 2, "ring needs at least 2 slots (one stays empty)");

    pub const fn new() -> Self {
        #[allow(clippy::let_unit_value)]
        let _ = Self::OK;
        Self {
            buf: [const { UnsafeCell::new(MaybeUninit::uninit()) }; N],
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU32::new(0),
            producer: AtomicBool::new(false),
        }
    }

    /// Producer side. Returns `false` (and counts a drop) when full.
    pub fn push(&self, v: T) -> bool {
        let h = self.head.load(Ordering::Relaxed);
        let next = (h + 1) % N;
        if next == self.tail.load(Ordering::Acquire) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        // SAFETY: slot h is outside [tail, head), so the consumer does not touch it (see Sync impl).
        unsafe { (*self.buf[h].get()).write(v) };
        self.head.store(next, Ordering::Release);
        true
    }

    /// Producer side for several producers (SDK callbacks that may run on different tasks): a
    /// try-lock serialises them, and a push that finds the lock taken is dropped and counted
    /// instead of spinning (a spinning higher-priority task could starve the holder on the same core).
    /// Do not mix with [`push`](Self::push) on the same ring.
    pub fn push_shared(&self, v: T) -> bool {
        if self.producer.swap(true, Ordering::Acquire) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let ok = self.push(v);
        self.producer.store(false, Ordering::Release);
        ok
    }

    /// Consumer side.
    pub fn pop(&self) -> Option<T> {
        let t = self.tail.load(Ordering::Relaxed);
        if t == self.head.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: slot t is inside [tail, head), so it was fully written and published by push.
        let v = unsafe { (*self.buf[t].get()).assume_init() };
        self.tail.store((t + 1) % N, Ordering::Release);
        Some(v)
    }

    pub fn dropped(&self) -> u32 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub const fn capacity(&self) -> usize {
        N - 1
    }
}

impl<T: Copy, const N: usize> Default for EventRing<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::event::StaEvent;

    #[test]
    fn fifo_order_and_drop_when_full() {
        let r: EventRing<StaEvent, 4> = EventRing::new();
        assert_eq!(r.capacity(), 3);
        assert!(r.push(StaEvent::ScanRequest));
        assert!(r.push(StaEvent::ScanComplete));
        assert!(r.push(StaEvent::LinkUp));
        assert!(!r.push(StaEvent::LinkDown));
        assert_eq!(r.dropped(), 1);
        assert_eq!(r.pop(), Some(StaEvent::ScanRequest));
        assert!(r.push(StaEvent::LinkDown));
        assert_eq!(r.pop(), Some(StaEvent::ScanComplete));
        assert_eq!(r.pop(), Some(StaEvent::LinkUp));
        assert_eq!(r.pop(), Some(StaEvent::LinkDown));
        assert_eq!(r.pop(), None);
    }

    #[test]
    fn one_producer_one_consumer_threads() {
        static R: EventRing<u32, 8> = EventRing::new();
        const COUNT: u32 = 100_000;
        let p = std::thread::spawn(|| {
            let mut i = 0;
            while i < COUNT {
                if R.push(i) {
                    i += 1;
                }
            }
        });
        let mut want = 0;
        while want < COUNT {
            if let Some(v) = R.pop() {
                assert_eq!(v, want);
                want += 1;
            }
        }
        p.join().unwrap();
        assert_eq!(R.pop(), None);
    }

    #[test]
    fn several_producers_never_corrupt_order_per_producer() {
        static R: EventRing<(u8, u32), 64> = EventRing::new();
        const COUNT: u32 = 20_000;
        let ps: std::vec::Vec<_> = (0..3u8)
            .map(|id| {
                std::thread::spawn(move || {
                    let mut i = 0;
                    while i < COUNT {
                        if R.push_shared((id, i)) {
                            i += 1;
                        }
                    }
                })
            })
            .collect();
        let mut next = [0u32; 3];
        let mut got = 0;
        while got < 3 * COUNT {
            if let Some((id, v)) = R.pop() {
                assert_eq!(v, next[id as usize], "producer {id} out of order");
                next[id as usize] += 1;
                got += 1;
            }
        }
        for p in ps {
            p.join().unwrap();
        }
    }
}
