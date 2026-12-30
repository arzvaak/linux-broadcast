//! Offline, process-isolated comparison. Raw samples only travel over a pipe.
mod legacy;
use anyhow::{Context, Result, ensure};
use broadcast_afx::{Config, Effect, Processor, detect_gpu, library_path, sdk_root};
use nvml_wrapper::{Nvml, enums::device::UsedGpuMemory};
use std::env;
use std::io::{self, Write};
use std::path::Path;
use std::process::{self, Command};
use std::time::Instant;

const SAMPLE: &str = "samples/input_files/denoiser/48k/Typing_48k.wav";
const SAMPLES: usize = 48_000 * 6;

fn main() -> Result<()> {
    let plugin = env::args_os()
        .nth(1)
        .context("Pass the v0.2.1 LADSPA plugin path")?;
    if let Some(kind) = env::args_os().nth(2) {
        return bench(
            Path::new(&plugin),
            kind.to_str().context("Invalid backend name")?,
        );
    }
    let index = env::var("LINUX_BROADCAST_GPU_INDEX")
        .unwrap_or_else(|_| "0".into())
        .parse()?;
    let gpu = detect_gpu(index)?;
    let sdk = sdk_root()?;
    eprintln!(
        "{} {} {}",
        gpu.name,
        gpu.architecture,
        Nvml::init()?.sys_driver_version()?
    );
    let reset_only = plugin == "--reset";
    if reset_only {
        println!("effect,ms,fresh_peak,last_speech_peak,reset_peak,max_diff");
    } else {
        println!(
            "effect,ms,backend,load_ms,first_us,p50_us,p95_us,p99_us,max_us,mean_us,over_budget,peak_rss_kib,gpu_mib,rms,max_abs_diff,rmse,unequal_samples"
        );
    }
    let mut matches = true;
    for effect in Effect::ALL {
        for ms in [10, 20] {
            if effect == Effect::StudioVoice && ms == 20 {
                continue;
            }
            let mut baseline = Vec::new();
            let kinds: &[&str] = if reset_only {
                &["reset"]
            } else {
                &["ladspa", "rust"]
            };
            for &kind in kinds {
                let out = Command::new(env::current_exe()?)
                    .arg(&plugin)
                    .arg(kind)
                    .env("LD_LIBRARY_PATH", library_path(&sdk)?)
                    .env("AFX_SDK_ROOT", &sdk)
                    .env("CUDA_VISIBLE_DEVICES", &gpu.uuid)
                    .env("LINUX_BROADCAST_GPU_INDEX", index.to_string())
                    .env("LINUX_BROADCAST_EFFECT", effect.as_str())
                    .env("LINUX_BROADCAST_FRAME_MS", ms.to_string())
                    .env(
                        "LINUX_BROADCAST_VAD",
                        if effect == Effect::Bnr2 { "1" } else { "0" },
                    )
                    .output()?;
                ensure!(
                    out.status.success(),
                    "{kind} {effect} {ms} ms failed ({}): {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr)
                );
                if reset_only {
                    print!("{}", std::str::from_utf8(&out.stdout)?);
                    continue;
                }
                let start = out
                    .stdout
                    .len()
                    .checked_sub(SAMPLES * 4)
                    .context("Truncated audio")?;
                let (header, audio) = out.stdout.split_at(start);
                let stats = std::str::from_utf8(header)?
                    .rsplit_once("METRICS ")
                    .context("Missing metrics")?
                    .1
                    .trim();
                let values: Vec<_> = audio
                    .chunks_exact(4)
                    .map(|b| f32::from_le_bytes(b.try_into().unwrap()) as f64)
                    .collect();
                let rms = (values.iter().map(|x| x * x).sum::<f64>() / SAMPLES as f64).sqrt();
                ensure!(
                    rms.is_finite() && rms > 0.00001,
                    "Invalid output from {kind}"
                );
                print!("{effect},{ms},{kind},{stats},{rms:.9}");
                if kind == "ladspa" {
                    baseline = values;
                    println!(",,,");
                } else {
                    let mut max_diff = 0f64;
                    let mut sum = 0.;
                    let mut unequal = 0;
                    for (a, b) in baseline.iter().zip(values) {
                        let d = (a - b).abs();
                        max_diff = max_diff.max(d);
                        sum += d * d;
                        unequal += usize::from(d != 0.);
                    }
                    let rmse = (sum / SAMPLES as f64).sqrt();
                    println!(",{max_diff:.9},{rmse:.9},{unequal}");
                    matches &= max_diff <= 1e-5;
                }
            }
        }
    }
    ensure!(matches, "Output difference exceeds 1e-5");
    Ok(())
}

fn bench(plugin: &Path, kind: &str) -> Result<()> {
    let sdk = sdk_root()?;
    let index: u32 = env::var("LINUX_BROADCAST_GPU_INDEX")?.parse()?;
    let config = Config {
        effect: env::var("LINUX_BROADCAST_EFFECT")?.parse()?,
        frame_ms: env::var("LINUX_BROADCAST_FRAME_MS")?.parse()?,
        intensity: 1.0,
        vad: env::var("LINUX_BROADCAST_VAD")? == "1",
    };
    config.validate()?;
    let n = config.frame_samples();
    let mut wav = hound::WavReader::open(sdk.join(SAMPLE))?;
    ensure!(
        wav.spec().channels == 1
            && wav.spec().sample_rate == 48_000
            && wav.spec().bits_per_sample == 16,
        "Expected mono PCM16 at 48 kHz"
    );
    let mut input = wav
        .samples::<i16>()
        .take(SAMPLES)
        .map(|x| x.map(|s| s as f32 / 32768.))
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(input.len() == SAMPLES, "Short input");
    if kind == "reset" {
        let mut processor = Processor::load(&sdk, &detect_gpu(index)?, config)?;
        return verify_reset(&mut processor, config, &input);
    }
    // Match load and run counts. Flush the last queued LADSPA frame, then
    // discard the direct backend's extra result instead.
    input.resize(SAMPLES + n, 0.);
    let mut output = vec![0f32; input.len()];
    let mut times = Vec::with_capacity(input.len() / n);
    let start = Instant::now();
    let mut direct = None;
    let mut legacy = None;
    if kind == "rust" {
        direct = Some(Processor::load(&sdk, &detect_gpu(index)?, config)?);
    } else {
        legacy = Some(legacy::Legacy::load(plugin)?);
    }
    let load = start.elapsed().as_secs_f64() * 1000.;
    for (i, (src, dst)) in input
        .chunks_exact_mut(n)
        .zip(output.chunks_exact_mut(n))
        .enumerate()
    {
        let intensity = if i < SAMPLES / n / 2 { 1.0 } else { 0.7 };
        let start = Instant::now();
        if let Some(processor) = direct.as_mut() {
            if i == SAMPLES / n / 2 {
                processor.set_intensity(intensity)?;
            }
            processor.process(src, dst)?;
        } else {
            legacy.as_mut().unwrap().process(src, dst, intensity);
        }
        times.push(start.elapsed().as_secs_f64() * 1e6);
    }
    let first = times[0];
    let steady = &mut times[48_000 / n / 2..SAMPLES / n];
    steady.sort_by(f64::total_cmp);
    let percentile = |p: usize| steady[(steady.len() * p).div_ceil(100) - 1];
    let mean = steady.iter().sum::<f64>() / steady.len() as f64;
    let over_budget = steady
        .iter()
        .filter(|&&us| us > f64::from(config.frame_ms) * 1000.)
        .count();
    let status = std::fs::read_to_string("/proc/self/status")?;
    let peak = status
        .lines()
        .find(|s| s.starts_with("VmHWM:"))
        .and_then(|s| s.split_whitespace().nth(1))
        .context("VmHWM")?;
    let gpu = Nvml::init()?
        .device_by_index(index)?
        .running_compute_processes()?
        .into_iter()
        .find_map(|p| {
            if p.pid == process::id()
                && let UsedGpuMemory::Used(bytes) = p.used_gpu_memory
            {
                Some(bytes >> 20)
            } else {
                None
            }
        })
        .map(|x| x.to_string())
        .unwrap_or_default();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    writeln!(
        stdout,
        "METRICS {load:.2},{first:.2},{:.2},{:.2},{:.2},{:.2},{mean:.2},{over_budget},{peak},{gpu}",
        percentile(50),
        percentile(95),
        percentile(99),
        percentile(100)
    )?;
    let offset = if kind == "rust" { 0 } else { n };
    for sample in &output[offset..offset + SAMPLES] {
        stdout.write_all(&sample.to_le_bytes())?;
    }
    stdout.flush()?;
    Ok(())
}

fn verify_reset(processor: &mut Processor, config: Config, input: &[f32]) -> Result<()> {
    let n = config.frame_samples();
    let zero = vec![0.; n];
    let mut fresh = vec![0.; 24_000];
    let mut after = fresh.clone();
    let mut speech = vec![0.; n];
    for frame in fresh.chunks_exact_mut(n) {
        processor.process(&zero, frame)?;
    }
    processor.reset()?;
    for frame in input[..48_000 * 2 + n].chunks_exact(n) {
        processor.process(frame, &mut speech)?;
    }
    processor.reset()?;
    for frame in after.chunks_exact_mut(n) {
        processor.process(&zero, frame)?;
    }
    let peak = |samples: &[f32]| samples.iter().map(|x| x.abs()).fold(0f32, f32::max);
    ensure!(
        fresh
            .iter()
            .chain(&speech)
            .chain(&after)
            .all(|v| v.is_finite()),
        "Non-finite audio"
    );
    let diff = fresh
        .iter()
        .zip(&after)
        .map(|(x, y)| (x - y).abs())
        .fold(0f32, f32::max);
    ensure!(peak(&speech) > 0.001, "No speech immediately before reset");
    ensure!(diff <= 1e-5, "Residual audio after reset: {diff}");
    println!(
        "{},{},{:.9},{:.9},{:.9},{diff:.9}",
        config.effect,
        config.frame_ms,
        peak(&fresh),
        peak(&speech),
        peak(&after)
    );
    Ok(())
}
