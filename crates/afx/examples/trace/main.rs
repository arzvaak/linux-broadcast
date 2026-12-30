//! Run from repository root with a full SDK and the CUDA 12.8 CUPTI wheel:
//! cargo run --release -p broadcast-afx --example trace -- noise 10 1
//! Append --tuned for a single CUDA connection and blocking sync.
//! With --tuned, BROADCAST_TRACE_WORKER may point to the staged
//! linux-broadcast-afx to enable its sibling workspace module in the trace child.
//! Arguments: effect, frame milliseconds, VAD (0 or 1). CUPTI_LIBRARY can
//! override the trusted libcupti.so.12 path. Profiling adds overhead and GPU
//! buffers. Allocation events are logical device bytes, not NVML residency.
use anyhow::{Context, Result, ensure};
use broadcast_afx::{Config, Processor, detect_gpu, library_path, sdk_root};
use libloading::Library;
use std::{
    collections::BTreeMap,
    env,
    ffi::c_void,
    process::Command,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const COPY: u32 = 1;
const KERNEL: u32 = 10;
const MEMORY: u32 = 49;
type Next = unsafe extern "C" fn(*mut u8, usize, *mut *const u32) -> u32;
type Dropped = unsafe extern "C" fn(*mut c_void, u32, *mut usize) -> u32;
type Request = unsafe extern "C" fn(*mut *mut u8, *mut usize, *mut usize);
type Complete = unsafe extern "C" fn(*mut c_void, u32, *mut u8, usize, usize);
type Register = unsafe extern "C" fn(Request, Complete) -> u32;
type Control = unsafe extern "C" fn(u32) -> u32;
type Clock = unsafe extern "C" fn(*mut u64) -> u32;
type Version = unsafe extern "C" fn(*mut u32) -> u32;
static API: OnceLock<(Next, Dropped)> = OnceLock::new();
type Span = (u64, u64);
#[derive(Default)]
struct Records {
    kernels: Vec<Span>,
    copies: Vec<Span>,
    memory: Vec<Allocation>,
    dropped: usize,
    error: u32,
}
static DATA: Mutex<Option<Records>> = Mutex::new(None);

// Prefixes from CUDA 12.8 cupti_activity.h. Kernel9 and Memcpy6 both
// place the start and end timestamps at offsets 16 and 24 respectively.
#[repr(C)]
#[derive(Clone, Copy)]
struct Allocation {
    kind: u32,
    op: u32,
    space: u32,
    correlation: u32,
    address: u64,
    bytes: u64,
    time: u64,
}
#[repr(C)]
struct Timed {
    prefix: [u32; 4],
    start: u64,
    end: u64,
}
type Buffer = [u64; 131072];
unsafe extern "C" fn request(buf: *mut *mut u8, size: *mut usize, max: *mut usize) {
    // SAFETY: CUPTI supplies writable outputs. The completion callback
    // recovers this exact aligned allocation and releases it.
    unsafe {
        *buf = Box::into_raw(Box::<Buffer>::new_uninit()).cast();
        *size = size_of::<Buffer>();
        *max = 0;
    }
}
unsafe extern "C" fn complete(
    ctx: *mut c_void,
    stream: u32,
    buf: *mut u8,
    _size: usize,
    valid: usize,
) {
    // SAFETY: CUPTI returns our buffer and valid records until status 12.
    // Only read the prefix selected by the record tag, while the buffer lives.
    unsafe {
        let _owned = Box::from_raw(buf.cast::<std::mem::MaybeUninit<Buffer>>());
        let Some(&(next, dropped)) = API.get() else {
            return;
        };
        let mut guard = DATA.lock().unwrap_or_else(|e| e.into_inner());
        let Some(data) = guard.as_mut() else { return };
        let mut record = std::ptr::null();
        if valid > 0 {
            loop {
                match next(buf, valid, &mut record) {
                    12 => break,
                    0 => {}
                    code => {
                        data.error = code;
                        break;
                    }
                }
                match *record {
                    MEMORY => {
                        let m = record.cast::<Allocation>().read_unaligned();
                        if matches!(m.space, 3 | 5 | 6 | 7) {
                            data.memory.push(m)
                        }
                    }
                    kind @ (KERNEL | COPY) => {
                        let t = record.cast::<Timed>().read_unaligned();
                        if t.start == 0 || t.end < t.start {
                            data.error = u32::MAX;
                            continue;
                        }
                        let spans = if kind == COPY {
                            &mut data.copies
                        } else {
                            &mut data.kernels
                        };
                        spans.push((t.start, t.end));
                    }
                    _ => {}
                }
            }
        }
        let mut count = 0;
        let code = dropped(ctx, stream, &mut count);
        if code != 0 {
            data.error = code
        }
        data.dropped += count;
    }
}
fn check(code: u32) -> Result<()> {
    ensure!(code == 0, "CUPTI returned status {code}");
    Ok(())
}
struct Trace {
    clock: Clock,
    flush: Control,
    disable: Control,
}
impl Trace {
    fn start() -> Result<Self> {
        let path = env::var_os("CUPTI_LIBRARY").unwrap_or_else(|| {
            "build/active/profiling/nvidia/cuda_cupti/lib/libcupti.so.12".into()
        });
        // SAFETY: trusted NVIDIA library, API 26 signatures from cupti.h.
        // Keep it loaded for any late callbacks during CUDA teardown.
        unsafe {
            let lib = Box::leak(Box::new(Library::new(path)?));
            let mut version = 0;
            check(lib.get::<Version>(b"cuptiGetVersion")?(&mut version))?;
            ensure!(version == 26, "Expected CUPTI API 26, found {version}");
            let trace = Self {
                clock: *lib.get(b"cuptiGetTimestamp")?,
                flush: *lib.get(b"cuptiActivityFlushAll")?,
                disable: *lib.get(b"cuptiActivityDisable")?,
            };
            API.set((
                *lib.get(b"cuptiActivityGetNextRecord")?,
                *lib.get(b"cuptiActivityGetNumDroppedRecords")?,
            ))
            .map_err(|_| anyhow::anyhow!("Already tracing"))?;
            *DATA.lock().unwrap() = Some(Records::default());
            check(lib.get::<Register>(b"cuptiActivityRegisterCallbacks")?(
                request, complete,
            ))?;
            for kind in [MEMORY, COPY, KERNEL] {
                check(lib.get::<Control>(b"cuptiActivityEnable")?(kind))
                    .with_context(|| format!("Enable activity {kind}"))?;
            }
            Ok(trace)
        }
    }
    fn now(&self) -> Result<u64> {
        let mut t = 0;
        // SAFETY: live library and valid timestamp output.
        check(unsafe { (self.clock)(&mut t) })?;
        Ok(t)
    }
    fn finish(self) -> Result<Records> {
        // SAFETY: all selected activities were enabled before model creation.
        unsafe {
            for kind in [KERNEL, COPY, MEMORY] {
                check((self.disable)(kind))?;
            }
            check((self.flush)(1))?;
        }
        let data = DATA.lock().unwrap().take().unwrap();
        ensure!(
            data.error == 0 && data.dropped == 0,
            "CUPTI callback error={} dropped={}",
            data.error,
            data.dropped
        );
        Ok(data)
    }
}
fn union(mut spans: Vec<Span>) -> u64 {
    spans.sort_unstable();
    let mut end = 0;
    let mut ns = 0;
    for (a, b) in spans {
        ns += b.saturating_sub(a.max(end));
        end = end.max(b);
    }
    ns
}
fn report(mut data: Records, ready: u64, start: u64, end: u64) -> Result<()> {
    data.memory.sort_by_key(|m| m.time);
    let mut live = BTreeMap::new();
    let mut sizes = BTreeMap::<u64, (usize, usize)>::new();
    let mut bytes = 0u64;
    let mut peak = 0;
    let mut managed = 0;
    for m in data.memory.iter().take_while(|m| m.time <= ready) {
        let entry = sizes.entry(m.bytes).or_default();
        if m.op == 1 {
            ensure!(
                live.insert(m.address, m.bytes).is_none(),
                "Duplicate allocation"
            );
            if matches!(m.space, 5 | 7) {
                managed += m.bytes;
            }
            bytes += m.bytes;
            peak = peak.max(bytes);
            entry.0 += 1;
            entry.1 += 1;
        } else {
            ensure!(
                m.op == 2 && live.remove(&m.address) == Some(m.bytes),
                "Unmatched device free"
            );
            if matches!(m.space, 5 | 7) {
                managed -= m.bytes;
            }
            bytes -= m.bytes;
            entry.1 -= 1;
        }
    }
    ensure!(bytes > 0, "No live allocations at ready");
    if env::var_os("BROADCAST_TRACE_WORKER").is_some() {
        ensure!(managed > 0, "requested workspace missing from CUPTI trace");
    }
    println!(
        "ready_live_bytes={bytes} load_peak_bytes={peak} managed_live_bytes={managed} dropped={}",
        data.dropped
    );
    println!("size_bytes,allocated_count,ready_count");
    for (size, (allocated, resident)) in sizes.iter().rev() {
        println!("{size},{allocated},{resident}");
    }
    for v in [&mut data.kernels, &mut data.copies] {
        v.retain(|&(a, b)| a < end && b > start);
        for (a, b) in v {
            *a = (*a).max(start);
            *b = (*b).min(end);
        }
    }
    ensure!(!data.kernels.is_empty(), "No kernels");
    let both = data.kernels.iter().chain(&data.copies).copied().collect();
    println!(
        "kernels={} copies={} wall_ms={:.3} kernel_ms_per_audio_s={:.4} copy_ms_per_audio_s={:.4} union_ms_per_audio_s={:.4}",
        data.kernels.len(),
        data.copies.len(),
        (end - start) as f64 / 1e6,
        union(data.kernels) as f64 / 3e6,
        union(data.copies) as f64 / 3e6,
        union(both) as f64 / 3e6
    );
    Ok(())
}
fn main() -> Result<()> {
    let mut args: Vec<_> = env::args().skip(1).collect();
    let tuned = args.last().is_some_and(|a| a == "--tuned");
    if tuned {
        args.pop();
    }
    ensure!(
        args.len() == 3 && matches!(args[2].as_str(), "0" | "1"),
        "trace EFFECT FRAME_MS VAD_0_OR_1 [--tuned]"
    );
    let cfg = Config {
        effect: args[0].parse()?,
        frame_ms: args[1].parse()?,
        vad: args[2] == "1",
        intensity: 1.0,
    };
    cfg.validate()?;
    ensure!(!cfg.vad || cfg.effect.supports_vad(), "VAD unsupported");
    let gpu = detect_gpu(
        env::var("LINUX_BROADCAST_GPU_INDEX")
            .unwrap_or_else(|_| "0".into())
            .parse()?,
    )?;
    let root = sdk_root()?;
    if env::var_os("AFX_TRACE_CHILD").is_none() {
        let mut child = Command::new(env::current_exe()?);
        child
            .args(args)
            .env("AFX_TRACE_CHILD", "1")
            .env("CUDA_VISIBLE_DEVICES", &gpu.uuid)
            .env("LD_LIBRARY_PATH", library_path(&root)?);
        if tuned {
            child.arg("--tuned").env("CUDA_DEVICE_MAX_CONNECTIONS", "1");
        }
        if let Some(worker) = env::var_os("BROADCAST_TRACE_WORKER") {
            ensure!(
                tuned
                    && broadcast_afx::configure_workspace(
                        &mut child,
                        std::path::Path::new(&worker),
                        &root,
                        &gpu,
                        cfg.effect.as_str()
                    ),
                "workspace trace unavailable"
            );
        }
        let status = child.status()?;
        ensure!(status.success(), "Trace failed: {status}");
        return Ok(());
    }
    let mut wav =
        hound::WavReader::open(root.join("samples/input_files/denoiser/48k/Typing_48k.wav"))?;
    let spec = wav.spec();
    ensure!(
        spec.sample_rate == 48000 && spec.channels == 1 && spec.bits_per_sample == 16,
        "Expected 48 kHz mono PCM16"
    );
    let input = wav
        .samples::<i16>()
        .take(192000)
        .map(|s| s.map(|v| v as f32 / 32768.))
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(input.len() == 192000, "Sample too short");
    let mut output = vec![0.; cfg.frame_samples()];
    eprintln!(
        "{} {cfg:?} tuned={tuned}, CUPTI instrumentation adds overhead and GPU buffers",
        gpu.name
    );
    let trace = Trace::start()?;
    let _driver = tuned.then(broadcast_afx::configure_cuda).transpose()?;
    let mut processor = Processor::load(&root, &gpu, cfg)?;
    let ready = trace.now()?;
    let mut run = |samples: &[f32]| -> Result<()> {
        let base = Instant::now();
        for (i, frame) in samples.chunks_exact(cfg.frame_samples()).enumerate() {
            processor.process(frame, &mut output)?;
            let deadline = base + Duration::from_millis((i as u64 + 1) * u64::from(cfg.frame_ms));
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
        Ok(())
    };
    run(&input[..48000])?;
    let start = trace.now()?;
    run(&input[48000..])?;
    let end = trace.now()?;
    report(trace.finish()?, ready, start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_overlapping_work_once() {
        assert_eq!(union(vec![(20, 30), (2, 7), (3, 6), (5, 12), (12, 14)]), 22);
        assert_eq!(union(vec![]), 0);
    }

    #[test]
    fn matches_cupti_12_8_prefixes() {
        assert_eq!(std::mem::offset_of!(Timed, start), 16);
        assert_eq!(std::mem::offset_of!(Timed, end), 24);
        assert_eq!(std::mem::offset_of!(Allocation, address), 16);
        assert_eq!(std::mem::offset_of!(Allocation, bytes), 24);
        assert_eq!(std::mem::offset_of!(Allocation, time), 32);
    }
}
