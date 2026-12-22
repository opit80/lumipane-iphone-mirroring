//! A bounded single-producer/single-consumer stereo FIFO. Only the audio
//! worker writes; only the CPAL callback peeks/consumes. Packed atomic frames
//! avoid unsafe shared storage and keep the callback free of locks.
use super::CH;
use std::{
    collections::VecDeque,
    sync::atomic::{
        AtomicU64, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release},
    },
};

pub(super) struct StereoQueue {
    frames: Box<[AtomicU64]>,
    read: AtomicUsize,
    write: AtomicUsize,
}

impl StereoQueue {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            frames: (0..=capacity).map(|_| AtomicU64::new(0)).collect(),
            read: AtomicUsize::new(0),
            write: AtomicUsize::new(0),
        }
    }

    pub(super) fn capacity(&self) -> usize {
        self.frames.len() - 1
    }

    pub(super) fn len(&self) -> usize {
        let read = self.read.load(Acquire);
        let write = self.write.load(Acquire);
        (write + self.frames.len() - read) % self.frames.len()
    }

    /// Called only by the producer. Publishes complete stereo frames together.
    pub(super) fn write(&self, source: &mut VecDeque<f32>, frames: usize) -> usize {
        let count = frames
            .min(source.len() / CH)
            .min(self.capacity() - self.len());
        let mut write = self.write.load(Relaxed);
        for _ in 0..count {
            let left = source.pop_front().unwrap().to_bits() as u64;
            let right = source.pop_front().unwrap().to_bits() as u64;
            self.frames[write].store(left | (right << 32), Relaxed);
            write = (write + 1) % self.frames.len();
        }
        self.write.store(write, Release);
        count
    }

    /// Called only by the consumer; storage remains owned until consume().
    pub(super) fn peek(&self, offset: usize) -> Option<[f32; CH]> {
        if offset >= self.len() {
            return None;
        }
        let read = (self.read.load(Relaxed) + offset) % self.frames.len();
        let frame = self.frames[read].load(Relaxed);
        Some([
            f32::from_bits(frame as u32),
            f32::from_bits((frame >> 32) as u32),
        ])
    }

    pub(super) fn consume(&self) -> bool {
        let read = self.read.load(Relaxed);
        if read == self.write.load(Acquire) {
            return false;
        }
        self.read.store((read + 1) % self.frames.len(), Release);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn bounded_fifo_wraps_without_splitting_stereo_frames() {
        let queue = StereoQueue::new(2);
        let mut source = VecDeque::from([1.0, -1.0, 2.0, -2.0, 3.0, -3.0]);
        assert_eq!(queue.write(&mut source, 3), 2);
        assert_eq!(source, [3.0, -3.0]);
        assert_eq!(queue.peek(0), Some([1.0, -1.0]));
        assert_eq!(queue.peek(1), Some([2.0, -2.0]));
        assert!(queue.consume());
        assert_eq!(queue.write(&mut source, 1), 1);
        assert_eq!(queue.peek(1), Some([3.0, -3.0]));
        assert!(queue.consume());
        assert_eq!(queue.peek(0), Some([3.0, -3.0]));
        assert!(queue.consume());
        assert!(!queue.consume());
        assert_eq!(queue.peek(0), None);
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn producer_and_callback_keep_frame_order_under_contention() {
        let queue = Arc::new(StereoQueue::new(17));
        let producer = queue.clone();
        let worker = std::thread::spawn(move || {
            for i in 0..20_000 {
                let mut pcm = VecDeque::from([i as f32, -(i as f32)]);
                while producer.write(&mut pcm, 1) == 0 {
                    std::thread::yield_now();
                }
            }
        });
        for i in 0..20_000 {
            let frame = loop {
                if let Some(frame) = queue.peek(0) {
                    break frame;
                }
                std::thread::yield_now();
            };
            assert_eq!(frame, [i as f32, -(i as f32)]);
            assert!(queue.consume());
        }
        worker.join().unwrap();
        assert_eq!(queue.len(), 0);
    }
}
