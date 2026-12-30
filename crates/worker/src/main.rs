//! Headless NVIDIA worker. The daemon keeps PipeWire alive if this process exits.
mod rumble;
use anyhow::{Context, Result, ensure};
use broadcast_afx::{Config, Effect, Processor, detect_gpu, sdk_root};
use broadcast_transport::{MAX, Mapping};
use std::{env, fs::File, os::fd::AsFd, sync::atomic::Ordering::*, time::Instant};
fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let parent: u32 = args
        .next()
        .context("Launched by linux-broadcastd only")?
        .parse()?;
    // SAFETY: PR_SET_PDEATHSIG takes an integer signal. Check for the fork/exec race.
    unsafe {
        ensure!(
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == 0
                && libc::getppid() as u32 == parent,
            "Worker parent disappeared"
        );
    }
    let file = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    // SAFETY: stdin is the private mapping inherited from Worker::launch.
    let shared = unsafe { Mapping::open(&file)? };
    let gpu = detect_gpu(args.next().context("GPU index")?.parse()?)?;
    let mut intensity = f32::from_bits(shared.intensity.load(Acquire));
    let config = Config {
        effect: args.next().context("effect")?.parse()?,
        frame_ms: args.next().context("frame")?.parse()?,
        vad: args.next().context("VAD")?.parse()?,
        intensity,
    };
    let n = config.frame_samples();
    ensure!(matches!(n, 480 | 960), "Invalid frame size");
    let _driver = broadcast_afx::configure_cuda().ok();
    let mut proc = Processor::load(&sdk_root()?, &gpu, config)?;
    let mut rumble = matches!(
        config.effect,
        Effect::Noise | Effect::Bnr2 | Effect::NoiseRoomEcho
    )
    .then(rumble::RumbleFilter::new);
    let mut input = [0f32; MAX];
    let mut output = [0f32; MAX];
    proc.process(&input[..n], &mut output[..n])?;
    let mut last_epoch = None;
    shared.ready.store(true, Release);
    loop {
        let Some(epoch) = shared.input.pop(&mut input[..n]) else {
            shared.input.wait();
            continue;
        };
        if last_epoch != Some(epoch) {
            proc.reset()?;
            if let Some(filter) = &mut rumble {
                filter.reset();
            }
            last_epoch = Some(epoch);
        }
        let next = f32::from_bits(shared.intensity.load(Acquire));
        if intensity != next {
            proc.set_intensity(next)?;
            intensity = next;
        }
        if let Some(filter) = &mut rumble {
            filter.process(&mut input[..n], intensity);
        }
        let t = Instant::now();
        proc.process(&input[..n], &mut output[..n])?;
        ensure!(
            output[..n].iter().all(|v| v.is_finite()),
            "AFX returned invalid samples"
        );
        shared
            .inference_us
            .store(t.elapsed().as_micros() as u64, Relaxed);
        let mask = shared.consumers.load(Acquire);
        for (bit, q) in [(1, &shared.output), (2, &shared.monitor)] {
            if mask & bit != 0 && !q.push(epoch, &output[..n]) {
                shared.dropped.fetch_add(1, Relaxed);
            }
        }
        shared.completed.fetch_add(1, Release);
        shared.signal_done();
    }
}
