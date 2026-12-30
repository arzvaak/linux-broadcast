//! Control plane shared by the GTK client, CLI, and per-user audio service.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    env,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Device {
    pub name: String,
    pub description: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Tuning {
    pub intensity: f32,
    pub vad: bool,
    pub frame_ms: u32,
}
pub fn defaults(effect: &str) -> Tuning {
    Tuning {
        intensity: match effect {
            "studio_voice" => 1.0,
            "room_echo" => 0.65,
            "noise_room_echo" => 0.7,
            _ => 0.75,
        },
        vad: effect == "bnr2",
        frame_ms: if effect == "studio_voice" { 10 } else { 20 },
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub input: String,
    pub output: String,
    pub effect: String,
    pub intensity: f32,
    pub vad: bool,
    pub frame_ms: u32,
    pub monitor: bool,
    pub policy: u8,
    pub make_default: bool,
    pub start_at_login: bool,
    pub background: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            effect: "noise_room_echo".into(),
            intensity: 0.7,
            vad: false,
            frame_ms: 20,
            monitor: false,
            policy: 0,
            make_default: false,
            start_at_login: false,
            background: true,
        }
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Status {
    pub settings: Settings,
    pub inputs: Vec<Device>,
    pub outputs: Vec<Device>,
    pub effects: Vec<String>,
    pub gpu: String,
    pub enabled: bool,
    pub state: String,
    pub error: Option<String>,
    pub input_peak: f32,
    pub output_peak: f32,
    pub xruns: u64,
    pub latency_us: u64,
    pub tunings: HashMap<String, Tuning>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Request {
    Status,
    Configure(Settings),
    Start(Settings),
    Stop,
    Quit,
}
pub type Reply = Result<Status, String>;
pub fn socket_path() -> Result<PathBuf, String> {
    env::var_os("XDG_RUNTIME_DIR")
        .map(|s| PathBuf::from(s).join("linux-broadcast-next.sock"))
        .ok_or("Set XDG_RUNTIME_DIR to your private session directory".to_string())
}
pub fn request(req: Request) -> Reply {
    let path = socket_path()?;
    let call = || -> std::io::Result<Reply> {
        let mut c = UnixStream::connect(path)?;
        c.set_read_timeout(Some(Duration::from_secs(3)))?;
        c.set_write_timeout(Some(Duration::from_secs(1)))?;
        let mut msg = serde_json::to_vec(&req)?;
        msg.push(b'\n');
        c.write_all(&msg)?;
        let mut line = String::new();
        BufReader::new(c).take(1 << 20).read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    };
    call().map_err(|e| format!("Audio service: {e}"))?
}
pub fn ensure_service() -> Result<(), String> {
    let path = socket_path()?;
    if UnixStream::connect(&path).is_ok() {
        return Ok(());
    }
    let bin = env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("linux-broadcastd");
    let mut child = Command::new(bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not launch linux-broadcastd: {e}"))?;
    for _ in 0..120 {
        if UnixStream::connect(&path).is_ok() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        if let Ok(Some(exit)) = child.try_wait() {
            return Err(format!("Audio service exited: {exit}"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err("Audio service did not start".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_are_opt_in_and_roundtrip() {
        let s = Settings::default();
        assert!(!s.make_default && !s.monitor && !s.start_at_login);
        assert_eq!(s, serde_json::from_str("{}").unwrap());
        let r = Request::Start(s);
        let parsed: Request = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
        assert_eq!(r, parsed);
    }
}
