use anyhow::{Context, Result, ensure};
use broadcast_protocol::{Settings, Tuning};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, env, fs, io::Write, path::PathBuf};

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Prefs {
    pub settings: Settings,
    pub tunings: HashMap<String, Tuning>,
}
fn dir() -> Result<PathBuf> {
    Ok(env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .context("Missing home directory")?)
}
fn write(name: &str, bytes: &[u8]) -> Result<()> {
    let path = dir()?.join(name);
    let parent = path.parent().context("No settings directory")?;
    fs::create_dir_all(parent)?;
    let mut f = tempfile::NamedTempFile::new_in(parent)?;
    f.write_all(bytes)?;
    f.persist(path)?;
    Ok(())
}
const CONFIG: &str = "linux-broadcast-next/settings.json";
const LOGIN: &str = "autostart/io.github.arzvaak.LinuxBroadcastNext.desktop";
impl Prefs {
    pub fn read() -> Result<Self> {
        let mut p: Self = match fs::read(dir()?.join(CONFIG)) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("Read Next preferences")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e.into()),
        };
        p.settings.monitor = false;
        Ok(p)
    }
    pub fn update(&mut self, mut settings: Settings) -> Result<()> {
        if settings.start_at_login {
            settings.background = true;
        }
        if settings.start_at_login != self.settings.start_at_login {
            if settings.start_at_login {
                let exe = env::current_exe()?;
                let path = exe.to_str().context("Autostart requires a UTF-8 path")?;
                ensure!(
                    !path.contains(['\n', '\r', '"', '`', '$', '\\']),
                    "Unsupported autostart path"
                );
                write(LOGIN,format!("[Desktop Entry]\nType=Application\nName=Linux Broadcast Next\nExec=\"{}\"\nTerminal=false\n",path.replace('%',"%%")).as_bytes())?;
            } else {
                let path = dir()?.join(LOGIN);
                if path.exists() {
                    fs::remove_file(path)?;
                }
            }
        }
        let mut next = self.clone();
        next.tunings.insert(
            settings.effect.clone(),
            Tuning {
                intensity: settings.intensity,
                vad: settings.vad,
                frame_ms: settings.frame_ms,
            },
        );
        next.settings = settings;
        write(CONFIG, &serde_json::to_vec_pretty(&next)?)?;
        *self = next;
        Ok(())
    }
}
