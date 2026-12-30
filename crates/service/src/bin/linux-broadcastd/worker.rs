use super::audio::{Bus, Session};
use anyhow::{Context, Result, ensure};
use broadcast_afx::{Gpu, library_path, sdk_root};
use broadcast_protocol::Settings;
use broadcast_transport::Mapping;
use std::{
    io::{Read, Seek},
    process::{Child, Command, Stdio},
    sync::{Arc, atomic::Ordering::*},
    time::{Duration, Instant},
};
pub struct Worker {
    child: Child,
    pub experimental: bool,
    pub session: Arc<Session>,
    errors: std::fs::File,
    progress: Instant,
    completed: u64,
    pub started: Instant,
}
impl Worker {
    pub fn launch(gpu: &Gpu, cfg: &Settings, bus: &Bus, allow_workspace: bool) -> Result<Self> {
        let (file, map) = Mapping::create()?;
        let session = Arc::new(Session {
            map,
            n: cfg.frame_ms as usize * 48,
            studio: cfg.effect == "studio_voice",
        });
        let root = sdk_root()?;
        session
            .map
            .intensity
            .store(cfg.intensity.to_bits(), Release);
        let errors = tempfile::tempfile()?;
        let exe = std::env::current_exe()?.with_file_name("linux-broadcast-afx");
        let mut command = Command::new(&exe);
        let requested =
            allow_workspace && std::env::var("LINUX_BROADCAST_LOW_VRAM").as_deref() == Ok("1");
        let experimental = requested
            && broadcast_afx::configure_workspace(&mut command, &exe, &root, gpu, &cfg.effect);
        if requested && !experimental {
            eprintln!("Low VRAM experiment unavailable, using standard AFX allocation");
        }
        let child = command
            .arg(std::process::id().to_string())
            .arg(gpu.index.to_string())
            .arg(&cfg.effect)
            .arg(cfg.frame_ms.to_string())
            .arg(cfg.vad.to_string())
            .env("AFX_SDK_ROOT", &root)
            .env("LD_LIBRARY_PATH", library_path(&root)?)
            .env("CUDA_VISIBLE_DEVICES", &gpu.uuid)
            .env(
                "CUDA_DEVICE_MAX_CONNECTIONS",
                std::env::var_os("CUDA_DEVICE_MAX_CONNECTIONS").unwrap_or_else(|| "1".into()),
            )
            .stdin(file)
            .stderr(errors.try_clone()?)
            .stdout(Stdio::null())
            .spawn()
            .context("Launch NVIDIA worker")?;
        bus.invalidate();
        bus.session.store(Some(session.clone()));
        Ok(Self {
            child,
            experimental,
            session,
            errors,
            progress: Instant::now(),
            completed: 0,
            started: Instant::now(),
        })
    }
    pub fn check(&mut self, active: bool) -> Result<()> {
        if let Some(code) = self.child.try_wait()? {
            self.errors.rewind()?;
            let mut reason = String::new();
            let _ = self.errors.by_ref().take(2048).read_to_string(&mut reason);
            anyhow::bail!("AFX worker exited ({code}): {}", reason.trim())
        }
        let completed = self.session.map.completed.load(Acquire);
        if !self.ready() {
            ensure!(
                self.started.elapsed() < Duration::from_secs(12),
                "AFX model load timed out"
            );
            self.progress = Instant::now();
        } else if !active || self.completed != completed {
            self.progress = Instant::now();
            self.completed = completed;
        } else {
            ensure!(
                self.progress.elapsed() < Duration::from_secs(2),
                "AFX stopped processing frames"
            );
        }
        Ok(())
    }
    pub fn ready(&self) -> bool {
        self.session.map.ready.load(Acquire)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.session.map.ready.store(false, Release);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
