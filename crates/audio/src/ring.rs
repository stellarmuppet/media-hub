//! Lock-free SPSC sample ring (for real-time audio callbacks) and a
//! non-real-time history ring (taps / pre-roll).

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Single-producer/single-consumer lock-free ring of `f32` samples.
///
/// Real-time safe on both sides: no allocation, no locks, no syscalls.
/// At most one thread may call push methods and at most one (different)
/// thread may call pop methods; that contract is what makes interior
/// mutability sound without a lock.
pub struct SpscRing {
    buf: Box<[UnsafeCell<f32>]>,
    capacity: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
}

// Safety: SPSC discipline (documented above) plus atomic head/tail
// publication (Release/Acquire) guarantees the producer and consumer never
// access the same slot concurrently.
unsafe impl Send for SpscRing {}
unsafe impl Sync for SpscRing {}

impl SpscRing {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "ring capacity must be > 0");
        let buf: Vec<UnsafeCell<f32>> = (0..capacity).map(|_| UnsafeCell::new(0.0)).collect();
        Self {
            buf: buf.into_boxed_slice(),
            capacity,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Samples currently stored (approximate snapshot under concurrency).
    pub fn len(&self) -> usize {
        let tail = self.tail.load(Ordering::Acquire);
        let head = self.head.load(Ordering::Acquire);
        tail.saturating_sub(head)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Free slots available to the producer.
    pub fn available(&self) -> usize {
        self.capacity.saturating_sub(self.len())
    }

    /// Producer side: push one sample. Returns false if the ring is full.
    pub fn try_push(&self, sample: f32) -> bool {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= self.capacity {
            return false;
        }
        let slot = tail % self.capacity;
        unsafe {
            *self.buf[slot].get() = sample;
        }
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    /// Consumer side: pop one sample. Returns None if the ring is empty.
    pub fn try_pop(&self) -> Option<f32> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let slot = head % self.capacity;
        let sample = unsafe { *self.buf[slot].get() };
        self.head.store(head.wrapping_add(1), Ordering::Release);
        Some(sample)
    }

    /// Producer side: push as many samples as fit; returns count pushed.
    pub fn push_slice(&self, input: &[f32]) -> usize {
        let mut pushed = 0;
        for &sample in input {
            if !self.try_push(sample) {
                break;
            }
            pushed += 1;
        }
        pushed
    }

    /// Consumer side: pop into `out`; returns count popped.
    pub fn pop_slice(&self, out: &mut [f32]) -> usize {
        let mut popped = 0;
        for slot in out.iter_mut() {
            match self.try_pop() {
                Some(sample) => {
                    *slot = sample;
                    popped += 1;
                }
                None => break,
            }
        }
        popped
    }

    /// Drop all unread samples (consumer side / reset).
    pub fn clear(&self) {
        self.head.store(0, Ordering::Relaxed);
        self.tail.store(0, Ordering::Release);
    }
}

/// Non-real-time history ring keeping the most recent `capacity_frames`
/// interleaved frames for taps, pre-roll, and last-N recording.
#[derive(Debug, Clone)]
pub struct AudioHistory {
    channels: u16,
    capacity_frames: usize,
    data: Vec<f32>,
    write_frame: u64,
}

impl AudioHistory {
    pub fn new(channels: u16, capacity_frames: usize) -> Self {
        let channels = channels.max(1);
        let capacity_frames = capacity_frames.max(1);
        Self {
            channels,
            capacity_frames,
            data: vec![0.0; channels as usize * capacity_frames],
            write_frame: 0,
        }
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn capacity_frames(&self) -> usize {
        self.capacity_frames
    }

    pub fn retained_frames(&self) -> u64 {
        self.write_frame.min(self.capacity_frames as u64)
    }

    pub fn clear(&mut self) {
        self.write_frame = 0;
    }

    /// Append interleaved frames (a trailing partial frame is ignored).
    pub fn push_interleaved(&mut self, frames: &[f32]) {
        let ch = self.channels as usize;
        for frame in frames.chunks_exact(ch) {
            let slot = (self.write_frame % self.capacity_frames as u64) as usize;
            self.data[slot * ch..(slot + 1) * ch].copy_from_slice(frame);
            self.write_frame += 1;
        }
    }

    /// Copy the most recent `max_frames` frames (oldest first) into `out`.
    pub fn snapshot_last(&self, max_frames: usize, out: &mut Vec<f32>) -> usize {
        let ch = self.channels as usize;
        let retained = self.retained_frames() as usize;
        let count = max_frames.min(retained);
        let start = self.write_frame - count as u64;
        for seq in start..self.write_frame {
            let slot = (seq % self.capacity_frames as u64) as usize;
            out.extend_from_slice(&self.data[slot * ch..(slot + 1) * ch]);
        }
        count
    }

    pub fn last_frames(&self, max_frames: usize) -> Vec<f32> {
        let mut out = Vec::new();
        self.snapshot_last(max_frames, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn spsc_wraps_and_preserves_order() {
        let ring = SpscRing::new(4);
        assert!(ring.is_empty());
        for i in 0..4 {
            assert!(ring.try_push(i as f32));
        }
        assert!(!ring.try_push(99.0));
        assert_eq!(ring.len(), 4);
        assert_eq!(ring.available(), 0);
        for i in 0..4 {
            assert_eq!(ring.try_pop(), Some(i as f32));
        }
        assert_eq!(ring.try_pop(), None);
        // Wrap around.
        for i in 100..300 {
            assert!(ring.try_push(i as f32));
            assert_eq!(ring.try_pop(), Some(i as f32));
        }
        let pushed = ring.push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(pushed, 4);
        let mut out = [0.0; 6];
        let popped = ring.pop_slice(&mut out);
        assert_eq!(popped, 4);
        assert_eq!(&out[..4], &[1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn spsc_threaded_stress() {
        const TOTAL: usize = 200_000;
        let ring = Arc::new(SpscRing::new(64));
        let producer_ring = ring.clone();
        let producer = std::thread::spawn(move || {
            let mut produced = 0;
            let mut next = 0.0_f32;
            while produced < TOTAL {
                if producer_ring.try_push(next) {
                    next += 1.0;
                    produced += 1;
                } else {
                    std::hint::spin_loop();
                }
            }
        });
        let mut received = 0usize;
        let mut expect = 0.0_f32;
        while received < TOTAL {
            if let Some(v) = ring.try_pop() {
                assert_eq!(v, expect);
                expect += 1.0;
                received += 1;
            } else {
                std::hint::spin_loop();
            }
        }
        producer.join().unwrap();
        assert!(ring.is_empty());
    }

    #[test]
    fn history_keeps_last_frames_in_order() {
        let mut hist = AudioHistory::new(2, 5);
        // Push 8 stereo frames: [0,0] .. [7,7].
        for i in 0..8 {
            hist.push_interleaved(&[i as f32, (i * 10) as f32]);
        }
        assert_eq!(hist.retained_frames(), 5);
        let last = hist.last_frames(3);
        assert_eq!(
            last,
            vec![5.0, 50.0, 6.0, 60.0, 7.0, 70.0],
            "last 3 of 8 in a 5-frame ring"
        );
        let all = hist.last_frames(10);
        assert_eq!(all.len(), 10);
        assert_eq!(&all[..2], &[3.0, 30.0]);
        assert_eq!(&all[8..], &[7.0, 70.0]);

        let mut mono = AudioHistory::new(1, 4);
        mono.push_interleaved(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(mono.last_frames(4), vec![3.0, 4.0, 5.0, 6.0]);
    }
}
