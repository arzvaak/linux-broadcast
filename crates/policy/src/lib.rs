//! Pure decisions shared by the runtime and the Aeneas verification target.
#![forbid(unsafe_code)]

/// Whether current demand warrants running the enabled processor.
/// An existing worker may still be in its idle grace period.
pub fn worker_needed(enabled: bool, recording: bool, monitoring: bool, keep_warm: bool) -> bool {
    enabled && (recording || monitoring || keep_warm)
}

/// Low power (1), always warm (2), or balanced (0 and unknown IDs).
/// The caller treats the maximum value as a sentinel for no expiry.
pub fn idle_timeout_ms(policy: u8) -> u32 {
    match policy {
        1 => 1_000,
        2 => 0xffff_ffff, // u32::MAX as a literal keeps extraction self-contained.
        _ => 20_000,
    }
}

/// Studio Voice requires 10 ms frames. Other modes also allow 20 ms.
pub fn frame_valid(studio_voice: bool, frame_ms: u32) -> bool {
    frame_ms == 10 || (!studio_voice && frame_ms == 20)
}

/// Reject disabled, unhealthy, or out-of-generation processing results.
pub fn publish_processed(
    enabled: bool,
    healthy: bool,
    generation: u64,
    result_generation: u64,
) -> bool {
    enabled && healthy && generation == result_generation
}

/// Prefill the part of a frame outside the common scheduling interval.
/// A malformed interval must never cause the unsigned subtraction to wrap.
#[allow(clippy::implicit_saturating_sub)]
pub fn priming_samples(frame: u32, gcd: u32) -> u32 {
    if gcd <= frame { frame - gcd } else { 0 }
}

/// At 48 kHz a 20 ms graph cycle can accommodate a Studio Voice burst.
/// Shorter cycles need queued audio so that a burst cannot block the graph.
pub fn studio_reserve(studio_voice: bool, quantum: u32) -> bool {
    studio_voice && quantum < 960
}

/// The single writer may claim a slot when the modular distance to the
/// reader is below capacity. The counters can roll over independently.
#[inline]
pub fn queue_has_space(written: u32, read: u32, capacity: u32) -> bool {
    written.wrapping_sub(read) < capacity
}

/// A reserved Studio Voice cycle plays queued audio. Otherwise wait only
/// while the worker completion counter differs from the submission count.
#[inline]
pub fn output_wait_required(studio_voice: bool, quantum: u32, done: u32, submitted: u32) -> bool {
    !studio_reserve(studio_voice, quantum) && done != submitted
}

/// Whether the requested output needs another processed result.
/// Count only full, usable frames and the unconsumed part of the current frame.
#[inline]
pub fn result_needed(
    queued_frames: u32,
    remaining_samples: u32,
    frame_samples: u32,
    requested_samples: u32,
) -> bool {
    let available = queued_frames as u64 * frame_samples as u64 + remaining_samples as u64;
    available < requested_samples as u64
}

/// A target is pending if it lies within the queue plus one in-flight frame.
/// Subtract one from the nonzero distance so even maximum capacity is safe.
#[inline]
pub fn completion_pending(wanted: u32, done: u32, capacity: u32) -> bool {
    let distance = wanted.wrapping_sub(done);
    distance != 0 && distance - 1 <= capacity
}

/// Bytes eligible for managed memory after a 64 MiB device prefix.
/// The caller must separately gate the worker version, GPU and opt-in.
pub fn workspace_tail(bytes: u64) -> u64 {
    match bytes {
        847_708_160 | 458_756_096 | 480_542_720 => bytes - 67_108_864,
        _ => 0,
    }
}
