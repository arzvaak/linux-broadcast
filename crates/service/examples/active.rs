//! Paced A/B test of two real worker executables, sharing no host audio devices.
//! The worker transport layout must match both binaries.
use anyhow::{Context, Result, ensure};
use broadcast_afx::{Effect, detect_gpu, library_path, sdk_root};
use broadcast_transport::{MAX, Mapping};
use nvml_wrapper::{Nvml, enums::device::UsedGpuMemory};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::Ordering::*,
    thread::sleep,
    time::{Duration, Instant},
};

struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn cpu_ns(pid: u32) -> Result<u64> {
    let mut clock = 0;
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: this is our own live child, both outputs are writable.
    unsafe {
        ensure!(
            libc::clock_getcpuclockid(pid as i32, &mut clock) == 0,
            "process clock"
        );
        ensure!(libc::clock_gettime(clock, &mut time) == 0, "cpu time");
    }
    Ok(time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64)
}
fn stats(mut samples: Vec<u64>, budget: u64) -> Value {
    samples.sort_unstable();
    let pct = |n: usize| samples[(samples.len() * n).div_ceil(100) - 1];
    json!({"p50":pct(50),"p95":pct(95),"p99":pct(99),"max":pct(100),
        "mean":samples.iter().sum::<u64>() as f64/samples.len() as f64,
        "over_frame":samples.iter().filter(|n|**n>budget).count()})
}

fn host_available() -> Result<u64> {
    Ok(fs::read_to_string("/proc/meminfo")?
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|value| value.split_whitespace().next())
        .context("missing MemAvailable")?
        .parse::<u64>()?
        * 1024)
}

// The sampler always collects eleven points. Report positive deltas for
// consumption, including when the underlying metric measures free memory.
fn memory_stats(before: u64, samples: Vec<u64>, after: u64, available: bool) -> Value {
    let mib = |bytes: u64| bytes as f64 / 1048576.;
    let mut sorted = samples.clone();
    sorted.sort_unstable();
    let median = mib(sorted[sorted.len() / 2]);
    let midpoint = (mib(before) + mib(after)) / 2.;
    json!({
        "before_mib": mib(before), "after_mib": mib(after),
        "active_mib": samples.into_iter().map(mib).collect::<Vec<_>>(),
        "median_mib": median, "drift_mib": mib(after) - mib(before),
        "used_delta_mib": if available { midpoint - median } else { median - midpoint }
    })
}

fn run(
    exe: &Path,
    effect: Effect,
    ms: u32,
    input: &[f32],
    tuned: bool,
) -> Result<(Value, Vec<f32>)> {
    let root = sdk_root()?;
    let gpu = detect_gpu(0)?;
    let n = ms as usize * 48;
    let (f, map) = Mapping::create()?;
    map.consumers.store(1, Release);
    map.intensity.store(0.7_f32.to_bits(), Release);
    let vad = matches!(effect, Effect::Noise | Effect::Bnr2);
    let mut cmd = Command::new(exe);
    cmd.arg(std::process::id().to_string())
        .arg("0")
        .arg(effect.as_str())
        .arg(ms.to_string())
        .arg(vad.to_string())
        .env("LD_LIBRARY_PATH", library_path(&root)?)
        .env("AFX_SDK_ROOT", &root)
        .env("CUDA_VISIBLE_DEVICES", &gpu.uuid)
        .env_remove("CUDA_DEVICE_MAX_CONNECTIONS")
        .stdin(f)
        .stdout(Stdio::null());
    let profile_vram = env::var("BROADCAST_PROFILE_VRAM").as_deref() == Ok("1");
    cmd.env_remove("LINUX_BROADCAST_LOW_VRAM");
    if tuned || profile_vram {
        cmd.env("CUDA_DEVICE_MAX_CONNECTIONS", "1");
    }
    if tuned && profile_vram {
        ensure!(
            broadcast_afx::configure_workspace(&mut cmd, exe, &root, &gpu, effect.as_str()),
            "candidate workspace unavailable"
        );
    }
    let nvml = Nvml::init()?;
    let device = nvml.device_by_index(0)?;
    let host_before = host_available()?;
    let device_before = device.memory_info()?.used;
    let mut worker = Worker(cmd.spawn()?);
    let pid = worker.0.id();
    let start = Instant::now();
    while !map.ready.load(Acquire) {
        ensure!(
            start.elapsed().as_secs() < 20 && worker.0.try_wait()?.is_none(),
            "worker unavailable"
        );
        sleep(Duration::from_millis(5));
    }
    let load_ms = start.elapsed().as_millis();
    let mut buf = [0.; MAX];
    let feed = |frame: &[f32], epoch: u64, buf: &mut [f32]| -> Result<(u64, u64)> {
        let t = Instant::now();
        ensure!(map.input.push(epoch, frame), "input overflow");
        map.input.wake();
        map.wait_for_output(500_000_000);
        ensure!(
            map.done.load(Acquire) == map.input.count(),
            "worker timeout"
        );
        ensure!(
            map.output.pop(&mut buf[..n]) == Some(epoch),
            "missing result"
        );
        let us = t.elapsed().as_micros() as u64;
        Ok((us, map.inference_us.load(Acquire)))
    };
    let frame_time = Duration::from_millis(ms.into());
    let warm = Instant::now();
    for i in 0..1000 / ms {
        feed(&input[..n], 1, &mut buf)?;
        sleep((warm + frame_time * (i + 1)).saturating_duration_since(Instant::now()));
    }
    let pss_kib = fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))?
        .lines()
        .find(|l| l.starts_with("Pss:"))
        .context("PSS")?
        .split_whitespace()
        .nth(1)
        .context("PSS missing")?
        .parse::<u64>()?;
    let vram = device
        .running_compute_processes()?
        .into_iter()
        .find_map(|p| match p.used_gpu_memory {
            UsedGpuMemory::Used(bytes) if p.pid == pid => Some(bytes >> 20),
            _ => None,
        })
        .context("NVML compute process")?;
    // NVML can return only the most recent batch on this driver. Query
    // from a separate thread and keep at most one value per timestamp.
    let metering = std::thread::spawn(move || -> Result<_> {
        let api = Nvml::init()?;
        let card = api.device_by_index(0)?;
        let mut sm = std::collections::BTreeMap::new();
        let mut gpu = Vec::new();
        let mut used = Vec::new();
        let mut available = Vec::new();
        let start = Instant::now();
        for i in 1..=11 {
            sleep(
                (start + Duration::from_millis(500 * i)).saturating_duration_since(Instant::now()),
            );
            gpu.push(card.utilization_rates()?.gpu);
            used.push(card.memory_info()?.used);
            available.push(host_available()?);
            if let Ok(xs) = card.process_utilization_stats(None) {
                for x in xs.into_iter().filter(|x| x.pid == pid) {
                    sm.insert(x.timestamp, x.sm_util);
                }
            }
        }
        Ok((
            sm.into_values().skip(1).collect::<Vec<_>>(),
            gpu,
            used,
            available,
        ))
    });
    let mut output = Vec::with_capacity(input.len());
    let mut roundtrip = Vec::new();
    let mut inference = Vec::new();
    let mut scheduling = Vec::new();
    let cpu = cpu_ns(pid)?;
    let begin = Instant::now();
    for (i, frame) in input.chunks_exact(n).enumerate() {
        let due = begin + frame_time * i as u32;
        sleep(due.saturating_duration_since(Instant::now()));
        scheduling.push(due.elapsed().as_micros() as u64);
        let (rt, inf) = feed(frame, 2, &mut buf)?;
        roundtrip.push(rt);
        inference.push(inf);
        output.extend_from_slice(&buf[..n]);
    }
    sleep((begin + frame_time * inference.len() as u32).saturating_duration_since(Instant::now()));
    let cpu_delta = cpu_ns(pid)? - cpu;
    let elapsed = begin.elapsed().as_secs_f64();
    let (gpu_samples, device_samples, used, available) = metering
        .join()
        .map_err(|_| anyhow::anyhow!("NVML sampler failed"))??;
    drop(worker);
    sleep(Duration::from_millis(300));
    let device_after = device.memory_info()?.used;
    let host_after = host_available()?;
    ensure!(
        output.len() == input.len()
            && output.iter().all(|v| v.is_finite())
            && output.iter().any(|v| v.abs() > 0.001),
        "invalid audio"
    );
    Ok((
        json!({"tuned":tuned,"profile_vram":profile_vram,
        "device_used":memory_stats(device_before, used, device_after, false),
        "host_available":memory_stats(host_before, available, host_after, true),
        "load_ms":load_ms,"pss_kib":pss_kib,"vram_mib":vram,"sm_percent_samples":gpu_samples,"device_gpu_percent":device_samples,"seconds":elapsed,"frames":inference.len(),"cpu_pct_core":cpu_delta as f64/elapsed/1e7,
        "worker_us":stats(roundtrip,ms as u64*1000),"inference_us":stats(inference,ms as u64*1000),"sender_late_us":stats(scheduling,ms as u64*1000)}),
        output,
    ))
}
fn main() -> Result<()> {
    let a: Vec<_> = env::args().collect();
    ensure!(
        (5..=6).contains(&a.len()),
        "active BASE_WORKER TUNED_WORKER EFFECT FRAME_MS [reverse]"
    );
    let effect: Effect = a[3].parse()?;
    let ms = a[4].parse()?;
    ensure!(
        broadcast_policy::frame_valid(effect == Effect::StudioVoice, ms),
        "frame size"
    );
    let mut wav = hound::WavReader::open(
        sdk_root()?.join("samples/input_files/denoiser/48k/Typing_48k.wav"),
    )?;
    ensure!(
        wav.spec().sample_rate == 48000
            && wav.spec().channels == 1
            && wav.spec().bits_per_sample == 16,
        "sample format"
    );
    let audio = wav
        .samples::<i16>()
        .take(288000)
        .map(|x| x.map(|v| v as f32 / 32768.))
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(audio.len() == 288000, "short reference");
    let reverse = a.get(5).is_some_and(|a| a == "reverse");
    let test = |tuned: bool| {
        run(
            Path::new(&a[if tuned { 2 } else { 1 }]),
            effect,
            ms,
            &audio,
            tuned,
        )
    };
    let x = test(reverse)?;
    let y = test(!reverse)?;
    let (base, tuned) = if reverse { (y, x) } else { (x, y) };
    let different = base
        .1
        .iter()
        .zip(&tuned.1)
        .filter(|(l, r)| l.to_bits() != r.to_bits())
        .count();
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"effect":effect.as_str(),"ms":ms,"reverse":reverse,"samples":audio.len(),"different":different,"baseline":base.0,"tuned":tuned.0})
        )?
    );
    ensure!(different == 0, "samples differ");
    if env::var("BROADCAST_PROFILE_VRAM").as_deref() == Ok("1") {
        // An ignored audit module or an SDK fallback leaves per-process
        // allocation accounting unchanged. This is only a sanity check.
        // Physical residency must still be estimated from the board samples.
        ensure!(
            tuned.0["vram_mib"].as_u64().context("candidate memory")?
                < base.0["vram_mib"].as_u64().context("baseline memory")?,
            "no change in device allocation accounting, check workspace activation"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn memory_deltas_allow_background_drift_and_count_used_bytes() {
        let mib = 1 << 20;
        let board = memory_stats(
            100 * mib,
            vec![140 * mib, 130 * mib, 210 * mib],
            120 * mib,
            false,
        );
        assert_eq!(board["used_delta_mib"], 30.0);
        assert_eq!(board["drift_mib"], 20.0);
        let host = memory_stats(
            120 * mib,
            vec![80 * mib, 70 * mib, 95 * mib],
            100 * mib,
            true,
        );
        assert_eq!(host["used_delta_mib"], 30.0);
        assert_eq!(host["drift_mib"], -20.0);
    }
}
