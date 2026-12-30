//! Worker transport. Exactly one writer and reader per queue. Each worker
//! receives a fresh, anonymous mapping, never a path or a shared global name.
use anyhow::{Result, ensure};
use memmap2::MmapMut;
use std::{
    fs::File,
    ops::Deref,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*},
};
pub const MAX: usize = 960;
const CAP: usize = 4;
#[repr(C)]
struct Slot {
    epoch: AtomicU64,
    samples: [AtomicU32; MAX],
}
#[repr(C, align(64))]
pub struct Queue {
    read: AtomicU32,
    written: AtomicU32,
    slots: [Slot; CAP],
}
impl Queue {
    pub fn push(&self, epoch: u64, frame: &[f32]) -> bool {
        let w = self.written.load(Relaxed);
        if !broadcast_policy::queue_has_space(w, self.read.load(Acquire), CAP as u32) {
            return false;
        }
        let s = &self.slots[w as usize % CAP];
        s.epoch.store(epoch, Relaxed);
        for (a, v) in s.samples.iter().zip(frame) {
            a.store(v.to_bits(), Relaxed);
        }
        self.written.store(w.wrapping_add(1), Release);
        true
    }
    pub fn pop(&self, frame: &mut [f32]) -> Option<u64> {
        let r = self.read.load(Relaxed);
        if self.written.load(Acquire) == r {
            return None;
        }
        let s = &self.slots[r as usize % CAP];
        let epoch = s.epoch.load(Relaxed);
        for (a, v) in s.samples.iter().zip(frame) {
            *v = f32::from_bits(a.load(Relaxed));
        }
        self.read.store(r.wrapping_add(1), Release);
        Some(epoch)
    }
    /// Only call on the reader side while its stream is disconnected.
    pub fn discard_pending(&self) {
        self.read.store(self.written.load(Acquire), Release);
    }
    pub fn count(&self) -> u32 {
        self.written.load(Acquire)
    }
    /// Count the contiguous prefix of published frames from this generation.
    /// A concurrent drain invalidates the snapshot. Never advance the reader.
    pub fn ready_frames(&self, epoch: u64) -> u32 {
        let read = self.read.load(Acquire);
        let queued = self.written.load(Acquire).wrapping_sub(read);
        if queued > CAP as u32 {
            return 0;
        }
        let mut frames = 0;
        while frames < queued {
            let slot = &self.slots[read.wrapping_add(frames) as usize % CAP];
            if slot.epoch.load(Relaxed) != epoch {
                break;
            }
            frames += 1;
        }
        if self.read.load(Acquire) == read {
            frames
        } else {
            0
        }
    }
    pub fn wake(&self) {
        // SAFETY: address is a live aligned shared futex word, no timeout.
        unsafe {
            libc::syscall(libc::SYS_futex, self.written.as_ptr(), libc::FUTEX_WAKE, 1);
        }
    }
    pub fn wait(&self) {
        let seen = self.written.load(Acquire);
        if seen == self.read.load(Relaxed) {
            // Kernel checks 'seen' before sleeping, so a racing push cannot be missed.
            unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    self.written.as_ptr(),
                    libc::FUTEX_WAIT,
                    seen,
                    std::ptr::null::<libc::timespec>(),
                );
            }
        }
    }
}
#[repr(C)]
pub struct Shared {
    pub done: AtomicU32,
    pub ready: AtomicBool,
    pub intensity: AtomicU32,
    pub inference_us: AtomicU64,
    pub completed: AtomicU64,
    pub dropped: AtomicU64,
    pub input: Queue,
    pub output: Queue,
    pub monitor: Queue,
    pub consumers: AtomicU32,
}
pub struct Mapping(MmapMut);
impl Mapping {
    pub fn create() -> Result<(File, Self)> {
        let f = tempfile::tempfile()?;
        f.set_len(size_of::<Shared>() as u64)?;
        // SAFETY: only the worker and daemon receive this private file.
        let map = unsafe { Self::open(&f)? };
        Ok((f, map))
    }
    /// # Safety
    /// The backing file must be zero initialized, never truncated and accessed
    /// only as the agreed atomic Shared layout for the mapping's lifetime.
    pub unsafe fn open(f: &File) -> Result<Self> {
        ensure!(
            f.metadata()?.len() == size_of::<Shared>() as u64,
            "Unexpected shared memory length"
        );
        // SAFETY: private, zero-filled anonymous regular file, shared exclusively
        // by this service and its child, never resized. All access is atomic.
        let map = unsafe { MmapMut::map_mut(f)? };
        ensure!(
            map.as_ptr().align_offset(align_of::<Shared>()) == 0,
            "Misaligned worker mapping"
        );
        Ok(Self(map))
    }
}
impl Deref for Mapping {
    type Target = Shared;
    fn deref(&self) -> &Shared {
        // SAFETY: open checks size/alignment. Zero initializes all atomic fields.
        unsafe { &*self.0.as_ptr().cast::<Shared>() }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_fifo_wraps_and_never_overwrites() {
        let (file, a) = Mapping::create().unwrap();
        let b = unsafe { Mapping::open(&file).unwrap() };
        for n in 0..30 {
            for i in 0..CAP {
                assert!(a.input.push(n, &[i as f32; MAX]));
            }
            assert!(!a.input.push(999, &[0.; MAX]));
            for i in 0..CAP {
                let mut buf = [0.; MAX];
                assert_eq!(b.input.pop(&mut buf), Some(n));
                assert_eq!(buf, [i as f32; MAX]);
            }
            assert_eq!(b.input.pop(&mut [0.; MAX]), None);
        }
    }
}

impl Shared {
    pub fn signal_done(&self) {
        self.done.fetch_add(1, Release);
        // SAFETY: same shared aligned word as wait_for_output.
        unsafe {
            libc::syscall(libc::SYS_futex, self.done.as_ptr(), libc::FUTEX_WAKE, 1);
        }
    }
    fn pending_counter(&self, wanted: u32) -> Option<u32> {
        let done = self.done.load(Acquire);
        // At most CAP queued plus one in inference. A later completion may
        // already have passed this snapshot before the waiter resumes.
        broadcast_policy::completion_pending(wanted, done, CAP as u32).then_some(done)
    }
    pub fn wait_for_output(&self, nanos: i64) {
        let t = std::time::Instant::now();
        let wanted = self.input.count();
        while let Some(done) = self.pending_counter(wanted) {
            let remaining = nanos - t.elapsed().as_nanos() as i64;
            if remaining <= 0 {
                return;
            }
            let timeout = libc::timespec {
                tv_sec: 0,
                tv_nsec: remaining,
            };
            // SAFETY: address is a live, aligned shared atomic and timeout lives through the syscall.
            unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    self.done.as_ptr(),
                    libc::FUTEX_WAIT,
                    done,
                    &timeout,
                );
            }
        }
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    #[test]
    fn completion_snapshot_handles_overshoot_and_rollover() {
        let (_, map) = Mapping::create().unwrap();
        map.done.store(u32::MAX, Release);
        assert_eq!(map.pending_counter(0), Some(u32::MAX));
        assert_eq!(map.pending_counter(CAP as u32), Some(u32::MAX));
        map.signal_done();
        assert_eq!(map.pending_counter(0), None);
        assert_eq!(map.pending_counter(u32::MAX), None);
        map.signal_done();
        assert_eq!(map.pending_counter(0), None);
    }
    #[test]
    fn crosses_u32_boundary_in_order() {
        let (f, a) = Mapping::create().unwrap();
        // SAFETY: the live file is the same anonymous, fixed-size mapping.
        let b = unsafe { Mapping::open(&f).unwrap() };
        a.input.written.store(u32::MAX - 1, Relaxed);
        a.input.read.store(u32::MAX - 1, Relaxed);
        for i in 0..4 {
            assert!(a.input.push(i, &[1.; 480]));
            assert_eq!(b.input.ready_frames(0), 1);
        }
        for i in 0..4 {
            assert_eq!(b.input.ready_frames(i), 1);
            assert_eq!(b.input.pop(&mut [0.; 480]), Some(i));
        }
        assert_eq!(a.input.read.load(Acquire), 2);
    }
}
