//! PipeWire owns the scheduling. The callbacks only touch bounded buffers and
//! atomics. Neither the SDK nor the control socket runs on a real-time thread.
use anyhow::{Context, Result};
use arc_swap::ArcSwapOption;
use broadcast_policy::{publish_processed, studio_reserve};
use broadcast_transport::{MAX, Mapping};
use pipewire::{
    self as pw,
    core::CoreRc,
    properties::properties,
    spa,
    stream::{StreamFlags, StreamListener, StreamRc, StreamState},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*},
};

pub const SOURCE: &str = "linux_broadcast_next.source";

pub struct Session {
    pub map: Mapping,
    pub n: usize,
    pub studio: bool,
}
#[derive(Default)]
pub struct Bus {
    pub session: ArcSwapOption<Session>,
    pub epoch: AtomicU64,
    pub input: AtomicU32,
    pub output: AtomicU32,
    pub xruns: AtomicU64,
    pub enabled: AtomicBool,
    rendered_quantum: AtomicU32,
}
impl Bus {
    pub fn invalidate(&self) {
        self.epoch.fetch_add(1, AcqRel);
        self.rendered_quantum.store(0, Release);
        self.input.store(0, Relaxed);
        self.output.store(0, Relaxed);
    }
}
#[derive(Copy, Clone)]
pub enum Role {
    Capture,
    Virtual,
    Monitor,
}
struct Frame {
    bus: Arc<Bus>,
    role: Role,
    samples: [f32; MAX],
    pos: usize,
    epoch: u64,
    started: bool,
    lead: Option<usize>,
    quantum: usize,
}
impl Frame {
    fn needs_wait(&self, s: &Session) -> bool {
        // Reuse a completed virtual cycle only once. With no prior render,
        // or a changing graph quantum, keep the original wait behavior.
        let previous = self.bus.rendered_quantum.swap(0, AcqRel);
        let quantum = self.quantum as u32;
        broadcast_policy::output_wait_required(
            s.studio,
            quantum,
            s.map.done.load(Acquire),
            s.map.input.count(),
        ) && (previous == 0
            || previous != quantum
            || self.bus.epoch.load(Acquire) != self.epoch
            || !self.bus.enabled.load(Acquire)
            || !s.map.ready.load(Acquire)
            // The virtual callback owns the partial frame. Only count
            // whole frames that are still in the queue.
            || broadcast_policy::result_needed(
                s.map.output.ready_frames(self.epoch), 0, s.n as u32, quantum,
            ))
    }
    fn record(&mut self, bytes: &[u8], s: &Session) {
        let n = s.n;
        let mut peak = 0f32;
        for chunk in bytes.chunks_exact(4) {
            let v = f32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let v = if v.is_finite() { v } else { 0.0 };
            peak = peak.max(v.abs());
            self.samples[self.pos] = v;
            self.pos += 1;
            if self.pos == n {
                self.pos = 0;
                if s.map.input.push(self.epoch, &self.samples[..n]) {
                    s.map.input.wake();
                } else {
                    self.bus.xruns.fetch_add(1, Relaxed);
                }
            }
        }
        self.bus.input.fetch_max(peak.to_bits(), Relaxed);
    }
    fn render(&mut self, bytes: &mut [u8], s: &Session) {
        let q = if matches!(self.role, Role::Monitor) {
            &s.map.monitor
        } else {
            &s.map.output
        };
        let mut peak = 0f32;
        let mut stale = 0;
        let mut offset = 0;
        // A quantum may straddle a frame. Pad once by the largest possible
        // remainder, rather than inserting gaps before each partial frame.
        let lead = self.lead.get_or_insert_with(|| {
            let (mut a, mut b) = (s.n, bytes.len() / 4);
            while b > 0 {
                (a, b) = (b, a % b);
            }
            let normal = broadcast_policy::priming_samples(s.n as u32, a as u32) as usize;
            // Studio Voice batches internally and periodically takes longer than
            // one frame. Reserve two frames for those bursts instead of stalling
            // the capture graph. A free-running monitor needs one extra quantum.
            normal
                + if studio_reserve(s.studio, (bytes.len() / 4) as u32) {
                    2 * s.n
                } else {
                    0
                }
                + if matches!(self.role, Role::Monitor) {
                    bytes.len() / 4
                } else {
                    0
                }
        });
        if *lead > 0 {
            offset = bytes.len().min(*lead * 4);
            bytes[..offset].fill(0);
            *lead -= offset / 4;
        }

        while offset < bytes.len() {
            if self.pos == 0 {
                let Some(generation) = q.pop(&mut self.samples[..s.n]) else {
                    if self.started {
                        self.bus.xruns.fetch_add(1, Relaxed);
                    }
                    break;
                };
                if !publish_processed(
                    self.bus.enabled.load(Acquire),
                    s.map.ready.load(Acquire),
                    self.epoch,
                    generation,
                ) {
                    stale += 1;
                    if stale >= 4 {
                        break;
                    }
                    continue;
                }
                self.started = true;
            }
            let count = (s.n - self.pos).min((bytes.len() - offset) / 4);
            for (chunk, &v) in bytes[offset..offset + count * 4]
                .chunks_exact_mut(4)
                .zip(&self.samples[self.pos..self.pos + count])
            {
                chunk.copy_from_slice(&v.to_ne_bytes());
                peak = peak.max(v.abs());
            }
            offset += count * 4;
            self.pos = (self.pos + count) % s.n;
        }
        bytes[offset..].fill(0);
        self.bus.output.fetch_max(peak.to_bits(), Relaxed);
    }
    fn process(&mut self, stream: &pw::stream::Stream) {
        let Some(mut buffer) = stream.dequeue_buffer() else {
            return;
        };
        let requested = buffer.requested() as usize;
        let Some(data) = buffer.datas_mut().first_mut() else {
            return;
        };
        let bus = self.bus.clone();
        let epoch = bus.epoch.load(Acquire);
        let session = bus.session.load();
        if self.epoch != epoch {
            self.epoch = epoch;
            self.pos = 0;
            self.started = false;
            self.lead = None;
        }
        let session = session.as_ref().filter(|s| s.map.ready.load(Acquire));
        if matches!(self.role, Role::Capture) {
            let off = data.chunk().offset() as usize;
            let len = data.chunk().size() as usize;
            if let (Some(s), Some(bytes)) = (
                session,
                data.data()
                    .and_then(|b| b.get(off..off.saturating_add(len))),
            ) {
                self.quantum = bytes.len() / 4;
                self.record(bytes, s)
            }
        } else {
            let size = if let Some(b) = data.data() {
                let n = if requested == 0 { 128 } else { requested }.min(b.len() / 4);
                let bytes = &mut b[..n * 4];
                if let Some(s) = session {
                    self.render(bytes, s)
                } else {
                    bytes.fill(0)
                }
                if bus.epoch.load(Acquire) != epoch {
                    bytes.fill(0)
                } else if matches!(self.role, Role::Virtual) && self.started && session.is_some() {
                    bus.rendered_quantum.store(n as u32, Release);
                }
                n * 4
            } else {
                0
            };
            let c = data.chunk_mut();
            *c.offset_mut() = 0;
            *c.stride_mut() = 4;
            *c.size_mut() = size as u32;
        }
    }
}
pub struct Port {
    _listener: StreamListener<Frame>,
    stream: StreamRc,
    pub target: String,
}
impl Drop for Port {
    fn drop(&mut self) {
        let _ = self.stream.disconnect();
    }
}
impl Port {
    pub fn id(&self) -> u32 {
        self.stream.node_id()
    }
    pub fn running(&self) -> bool {
        self.stream.state() == StreamState::Streaming
    }
    pub fn failed(&self) -> bool {
        matches!(
            self.stream.state(),
            StreamState::Error(_) | StreamState::Unconnected
        )
    }
    pub fn new(
        core: &CoreRc,
        bus: &Arc<Bus>,
        role: Role,
        target: &str,
        trigger: Option<&Port>,
    ) -> Result<Self> {
        let mut props = properties! {
           "media.type"=>"Audio","media.role"=>"Communication","audio.channels"=>"1",
           "audio.position"=>"[ MONO ]","audio.rate"=>"48000","node.latency"=>"480/48000",
           "node.group"=>"linux-broadcast-next","node.link-group"=>"linux-broadcast-next",
        };
        let mut flags = StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
        let (name, dir) = match role {
            Role::Virtual => {
                flags |= StreamFlags::TRIGGER;
                props.insert("media.class", "Audio/Source");
                props.insert("node.virtual", "true");
                props.insert("node.description", "Linux Broadcast Next Microphone");
                props.insert("priority.session", "0");
                (SOURCE, spa::utils::Direction::Output)
            }
            Role::Capture | Role::Monitor => {
                props.insert("target.object", target);
                props.insert("node.dont-fallback", "true");
                props.insert("node.dont-move", "true");
                props.insert("node.linger", "true");
                props.insert("node.dont-reconnect", "false");
                flags |= StreamFlags::AUTOCONNECT;
                if matches!(role, Role::Capture) {
                    props.insert("media.category", "Capture");
                    ("linux_broadcast_next.capture", spa::utils::Direction::Input)
                } else {
                    props.insert("media.category", "Playback");
                    (
                        "linux_broadcast_next.monitor",
                        spa::utils::Direction::Output,
                    )
                }
            }
        };
        props.insert("node.name", name);
        let stream = StreamRc::new(core.clone(), name, props)?;
        let frame = Frame {
            bus: bus.clone(),
            role,
            samples: [0.; MAX],
            pos: 0,
            epoch: 0,
            started: false,
            lead: None,
            quantum: 128,
        };
        let trigger = trigger.map(|p| Trigger::new(p.stream.clone(), bus.clone()));
        let listener = stream
            .add_local_listener_with_user_data(frame)
            .process(move |stream, frame| {
                frame.process(stream);
                if let Some(t) = &trigger {
                    let session = frame.bus.session.load();
                    if let Some(s) = session.as_ref() {
                        if s.map.consumers.load(Acquire) & 1 == 0 {
                            return;
                        }
                        if frame.needs_wait(s) {
                            t.submit(frame.quantum, s.studio);
                            return;
                        }
                    }
                    let _ = t.stream.trigger_process();
                }
            })
            .register()?;
        let mut info = spa::param::audio::AudioInfoRaw::new();
        info.set_format(spa::param::audio::AudioFormat::F32LE);
        info.set_rate(48000);
        info.set_channels(1);
        let mut pos = [0; spa::param::audio::MAX_CHANNELS];
        pos[0] = spa_sys::SPA_AUDIO_CHANNEL_MONO;
        info.set_position(pos);
        let bytes = spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &spa::pod::Value::Object(spa::pod::Object {
                type_: spa_sys::SPA_TYPE_OBJECT_Format,
                id: spa_sys::SPA_PARAM_EnumFormat,
                properties: info.into(),
            }),
        )
        .map_err(|e| anyhow::anyhow!("Audio format: {e:?}"))?
        .0
        .into_inner();
        stream.connect(
            dir,
            None,
            flags,
            &mut [spa::pod::Pod::from_bytes(&bytes).context("Invalid audio format")?],
        )?;
        Ok(Self {
            stream,
            _listener: listener,
            target: target.into(),
        })
    }
}

// PipeWire schedules the virtual source explicitly. Wait for fresh inference
// on a separate thread, never on the graph thread. If a worker stalls the
// deadline expires and the source renders silence instead of hanging.
struct Trigger {
    stream: StreamRc,
    budget: Arc<AtomicU64>,
    join: Option<std::thread::JoinHandle<()>>,
}
impl Trigger {
    fn new(stream: StreamRc, bus: Arc<Bus>) -> Self {
        let raw = stream.as_raw_ptr().expose_provenance();
        let budget = Arc::new(AtomicU64::new(0));
        let pending = budget.clone();
        let join = std::thread::spawn(move || {
            loop {
                std::thread::park();
                let nanos = pending.swap(0, AcqRel);
                if nanos == u64::MAX {
                    break;
                }
                if nanos == 0 {
                    continue;
                }
                if let Some(s) = bus
                    .session
                    .load()
                    .as_ref()
                    .filter(|s| s.map.ready.load(Acquire))
                {
                    s.map.wait_for_output(nanos as i64);
                }
                // SAFETY: the owning StreamRc is retained until this helper is joined.
                // pw_stream_trigger_process is explicitly RT-safe.
                unsafe {
                    pw::sys::pw_stream_trigger_process(std::ptr::with_exposed_provenance_mut(raw));
                }
            }
        });
        Self {
            stream,
            budget,
            join: Some(join),
        }
    }
    fn submit(&self, quantum: usize, studio: bool) {
        // Large Studio Voice cycles can absorb a ~14 ms burst. Leave time
        // for delivery to the client, even when the worker misses its budget.
        let budget = if studio {
            17_000_000
        } else {
            (quantum as u64 * 15000).clamp(100_000, 8_000_000)
        };
        self.budget.store(budget, Release);
        if let Some(h) = &self.join {
            h.thread().unpark();
        }
    }
}
impl Drop for Trigger {
    fn drop(&mut self) {
        self.budget.store(u64::MAX, Release);
        if let Some(h) = self.join.take() {
            h.thread().unpark();
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pair(n: usize) -> (Session, Frame) {
        let (_, map) = Mapping::create().unwrap();
        map.ready.store(true, Release);
        let bus = Arc::new(Bus::default());
        bus.enabled.store(true, Release);
        (
            Session {
                map,
                n,
                studio: false,
            },
            Frame {
                bus,
                role: Role::Virtual,
                samples: [0.; MAX],
                pos: 0,
                epoch: 33,
                started: false,
                lead: None,
                quantum: 128,
            },
        )
    }
    #[test]
    fn waits_through_startup_reconnect_and_quantum_changes() {
        let (s, mut capture) = pair(480);
        capture.role = Role::Capture;
        capture.quantum = 960;
        capture.bus.epoch.store(33, Release);
        assert!(s.map.input.push(33, &[0.; 480]));
        assert!(s.map.output.push(32, &[0.; 480]));
        assert!(s.map.output.push(33, &[0.; 480]));
        assert!(s.map.output.push(33, &[0.; 480]));
        let rendered = &capture.bus.rendered_quantum;
        rendered.store(960, Release);
        assert!(capture.needs_wait(&s)); // stale head
        assert_eq!(s.map.output.pop(&mut [0.; 480]), Some(32));
        assert!(capture.needs_wait(&s)); // no completed virtual cycle
        rendered.store(256, Release);
        assert!(capture.needs_wait(&s)); // quantum changed
        rendered.store(960, Release);
        assert!(!capture.needs_wait(&s));
        assert!(capture.needs_wait(&s)); // cannot reuse the same snapshot
        assert_eq!(s.map.output.pop(&mut [0.; 480]), Some(33));
        rendered.store(960, Release);
        assert!(capture.needs_wait(&s)); // only one of two frames
        capture.quantum = 256;
        rendered.store(256, Release);
        capture.bus.invalidate();
        capture.epoch = 34;
        assert!(capture.needs_wait(&s));
        rendered.store(256, Release);
        assert!(capture.needs_wait(&s)); // previous connection's frame
    }
    #[test]
    fn ignores_stale_audio_and_fails_closed() {
        let (s, mut out) = pair(480);
        assert!(s.map.output.push(32, &[1.; 480]));
        assert!(s.map.output.push(33, &[0.5; 480]));
        let mut block = [1; 480 * 4];
        out.render(&mut block, &s);
        assert!(
            block
                .chunks_exact(4)
                .all(|sample| sample == 0.5f32.to_ne_bytes())
        );
        for (enabled, ready) in [(false, true), (true, false)] {
            out.bus.enabled.store(enabled, Release);
            s.map.ready.store(ready, Release);
            assert!(s.map.output.push(33, &[1.; 480]));
            out.render(&mut block, &s);
            assert_eq!(block, [0; 480 * 4]);
        }
    }
    #[test]
    fn frame_assembly_handles_unaligned_quanta_without_dropping_samples() {
        for n in [480, 960] {
            for q in [64, 96, 128, 160, 240, 256, 480, 512, 960, 1024] {
                let (s, mut out) = pair(n);
                let mut capture = Frame {
                    role: Role::Capture,
                    bus: out.bus.clone(),
                    samples: [0.; MAX],
                    pos: 0,
                    epoch: 33,
                    started: false,
                    lead: None,
                    quantum: q,
                };
                let mut bytes = vec![0; q * 4];
                let mut next = 1usize;
                for i in 0..60 {
                    for (j, b) in bytes.chunks_exact_mut(4).enumerate() {
                        b.copy_from_slice(&((i * q + j + 1) as f32).to_ne_bytes());
                    }
                    capture.record(&bytes, &s);
                    let mut buf = [0.; MAX];
                    while let Some(epoch) = s.map.input.pop(&mut buf[..n]) {
                        assert!(s.map.output.push(epoch, &buf[..n]));
                    }
                    out.render(&mut bytes, &s);
                    for b in bytes.chunks_exact(4) {
                        let v = f32::from_ne_bytes(b.try_into().unwrap());
                        if next == 1 && v == 0.0 {
                            continue;
                        }
                        assert_eq!(v, next as f32, "n={n} q={q}");
                        next += 1;
                    }
                }
                assert!(next > 60 * q - n);
                assert_eq!(out.bus.xruns.load(Relaxed), 0);
            }
        }
    }
}
