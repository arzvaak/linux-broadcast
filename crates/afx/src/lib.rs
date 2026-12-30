//! NVIDIA Audio Effects for a single 48 kHz mono stream.
//!
//! Choose a GPU before launching the worker. Set its CUDA_VISIBLE_DEVICES to
//! the GPU UUID and LD_LIBRARY_PATH to [library_path] in the child environment.
//! Only load trusted SDK directories. The driver and SDK are runtime dependencies.
mod cuda;
mod processor;
pub use cuda::{configure_cuda, configure_workspace};

use anyhow::{Context, Result, bail, ensure};
use nvml_wrapper::Nvml;
use std::{
    env,
    ffi::{CStr, OsString},
    fmt,
    path::{Path, PathBuf},
    str::FromStr,
};

pub use processor::Processor;

pub const SAMPLE_RATE: u32 = 48_000;
const SDK_LIB: &str = "nvafx/lib/libnv_audiofx.so";

pub fn sdk_root() -> Result<PathBuf> {
    if let Some(root) = env::var_os("AFX_SDK_ROOT").filter(|p| !p.is_empty()) {
        return Ok(root.into());
    }
    let bundled = env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("nvidia"));
    let system = PathBuf::from("/usr/lib/linux-broadcast/nvidia");
    if let Some(root) = env::var_os("LINUX_BROADCAST_BUNDLED_SDK")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .into_iter()
        .chain(bundled)
        .chain([system])
        .find(|root| root.join(SDK_LIB).is_file())
    {
        return Ok(root);
    }
    let home = env::var_os("HOME")
        .filter(|p| !p.is_empty())
        .context("Set HOME or AFX_SDK_ROOT")?;
    Ok(PathBuf::from(home).join(".local/share/linux-broadcast/nvidia/current"))
}

pub fn library_path(root: &Path) -> Result<OsString> {
    let mut paths: Vec<_> = [
        "nvafx/lib",
        "features/denoiser/lib",
        "features/dereverb/lib",
        "features/dereverb_denoiser/lib",
        "features/studio_voice/lib",
        "external/cuda/lib",
    ]
    .map(|path| root.join(path))
    .into_iter()
    .filter(|p| p.is_dir())
    .collect();
    if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
        paths.extend(env::split_paths(&path).filter(|p| !p.as_os_str().is_empty()));
    }
    Ok(env::join_paths(paths)?)
}

#[derive(Clone, Debug)]
pub struct Gpu {
    pub index: u32,
    pub name: String,
    pub uuid: String,
    pub compute_capability: String,
    pub architecture: &'static str,
}

fn architecture(major: i32, minor: i32) -> Result<&'static str> {
    Ok(match (major, minor) {
        (7, 5) => "sm_75",
        (8, 6) => "sm_86",
        (8, 9) => "sm_89",
        (12, 0) => "sm_120",
        _ => bail!("Unsupported NVIDIA compute capability {major}.{minor}"),
    })
}

fn gpu(nvml: &Nvml, index: u32) -> Result<Gpu> {
    let device = nvml.device_by_index(index)?;
    let name = device.name()?;
    ensure!(
        name.to_ascii_uppercase().contains("RTX"),
        "GPU {index} ({name}) is not RTX"
    );
    let cap = device.cuda_compute_capability()?;
    Ok(Gpu {
        index,
        name,
        uuid: device.uuid()?,
        compute_capability: format!("{}.{}", cap.major, cap.minor),
        architecture: architecture(cap.major, cap.minor)?,
    })
}

pub fn detect_gpu(index: u32) -> Result<Gpu> {
    gpu(
        &Nvml::init().context("Initialize NVIDIA Management Library")?,
        index,
    )
}

/// List supported RTX devices, tolerating an inaccessible secondary GPU.
pub fn gpus() -> Result<Vec<Gpu>> {
    let nvml = Nvml::init().context("Initialize NVIDIA Management Library")?;
    let mut devices = Vec::new();
    let mut last_error = None;
    for index in 0..nvml.device_count()? {
        match gpu(&nvml, index) {
            Ok(device) => devices.push(device),
            Err(error) => last_error = Some(error),
        }
    }
    if devices.is_empty()
        && let Some(error) = last_error
    {
        return Err(error.context("No supported RTX GPU available"));
    }
    Ok(devices)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effect {
    Noise,
    Bnr2,
    RoomEcho,
    NoiseRoomEcho,
    StudioVoice,
}

impl Effect {
    pub const ALL: [Self; 5] = [
        Self::Noise,
        Self::Bnr2,
        Self::RoomEcho,
        Self::NoiseRoomEcho,
        Self::StudioVoice,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Noise => "noise",
            Self::Bnr2 => "bnr2",
            Self::RoomEcho => "room_echo",
            Self::NoiseRoomEcho => "noise_room_echo",
            Self::StudioVoice => "studio_voice",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Noise => "Noise Removal",
            Self::Bnr2 => "BNR 2.0",
            Self::RoomEcho => "Room Echo Removal",
            Self::NoiseRoomEcho => "Noise + Room Echo",
            Self::StudioVoice => "Studio Voice",
        }
    }

    pub fn supports_vad(self) -> bool {
        matches!(self, Self::Noise | Self::Bnr2 | Self::NoiseRoomEcho)
    }

    pub fn supports_intensity(self) -> bool {
        self != Self::StudioVoice
    }

    fn selector(self) -> &'static CStr {
        match self {
            Self::Noise | Self::Bnr2 => c"denoiser",
            Self::RoomEcho => c"dereverb",
            Self::NoiseRoomEcho => c"dereverb_denoiser",
            Self::StudioVoice => c"studio_voice_low_latency",
        }
    }

    pub fn model_path(&self, root: &Path, architecture: &str) -> PathBuf {
        let (feature, file) = match self {
            Self::Noise => ("denoiser", "denoiser_48k.trtpkg"),
            Self::Bnr2 => ("denoiser", "denoiser_v2_48k.trtpkg"),
            Self::RoomEcho => ("dereverb", "dereverb_48k.trtpkg"),
            Self::NoiseRoomEcho => ("dereverb_denoiser", "dereverb_denoiser_48k.trtpkg"),
            Self::StudioVoice => ("studio_voice", "studio_voice_low_latency_48k.trtpkg"),
        };
        root.join("features")
            .join(feature)
            .join("models")
            .join(architecture)
            .join(file)
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Effect {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|e| e.as_str().eq_ignore_ascii_case(value))
            .with_context(|| format!("Unknown NVIDIA AFX effect {value:?}"))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub effect: Effect,
    pub frame_ms: u32,
    pub vad: bool,
    pub intensity: f32,
}

fn validate_intensity(value: f32) -> Result<()> {
    ensure!(
        (0.0..=1.0).contains(&value),
        "AFX intensity must be between 0 and 1"
    );
    Ok(())
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.frame_ms == 10 || (self.frame_ms == 20 && self.effect != Effect::StudioVoice),
            "Unsupported frame size {} ms for {}",
            self.frame_ms,
            self.effect
        );
        validate_intensity(self.intensity)
    }

    pub fn frame_samples(&self) -> usize {
        self.frame_ms as usize * (SAMPLE_RATE / 1000) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_targets_are_exact() {
        for (major, minor, name) in [
            (7, 5, "sm_75"),
            (8, 6, "sm_86"),
            (8, 9, "sm_89"),
            (12, 0, "sm_120"),
        ] {
            assert_eq!(architecture(major, minor).unwrap(), name);
        }
        assert!(architecture(8, 0).is_err());
    }

    #[test]
    fn only_supported_frames() {
        for effect in Effect::ALL {
            assert_eq!(effect.to_string().parse::<Effect>().unwrap(), effect);
            for frame_ms in [0, 5, 10, 20, 40, u32::MAX] {
                let config = Config {
                    effect,
                    frame_ms,
                    vad: true,
                    intensity: 0.5,
                };
                assert_eq!(
                    config.validate().is_ok(),
                    frame_ms == 10 || (frame_ms == 20 && effect != Effect::StudioVoice)
                );
                if config.validate().is_ok() {
                    assert_eq!(config.frame_samples(), frame_ms as usize * 48);
                }
            }
        }
        assert!("".parse::<Effect>().is_err());
    }

    #[test]
    fn supported_controls_match_sdk() {
        for effect in Effect::ALL {
            assert_eq!(
                effect.supports_vad(),
                !matches!(effect, Effect::RoomEcho | Effect::StudioVoice)
            );
            assert_eq!(effect.supports_intensity(), effect != Effect::StudioVoice);
        }
        let models = Path::new("/sdk");
        assert_eq!(
            Effect::Bnr2.model_path(models, "sm_89"),
            Path::new("/sdk/features/denoiser/models/sm_89/denoiser_v2_48k.trtpkg")
        );
        assert_eq!(
            Effect::StudioVoice.model_path(models, "sm_89"),
            Path::new(
                "/sdk/features/studio_voice/models/sm_89/studio_voice_low_latency_48k.trtpkg"
            )
        );
    }

    #[test]
    fn invalid_intensity_rejected() {
        for value in [f32::NAN, f32::INFINITY, -0.01, 1.01] {
            assert!(validate_intensity(value).is_err());
        }
        for value in [0., 0.5, 1.] {
            assert!(validate_intensity(value).is_ok());
        }
    }
}
