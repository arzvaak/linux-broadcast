use broadcast_protocol::{Request, request};
use ksni::{blocking::TrayMethods, menu::StandardItem};
use std::{process::Command, thread};
struct Tray;
fn open() {
    thread::spawn(|| {
        if let Ok(exe) = std::env::current_exe() {
            let _ = Command::new(exe.with_file_name("linux-broadcast-gtk")).status();
        }
    });
}
impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "linux-broadcast-next".into()
    }
    fn icon_name(&self) -> String {
        "audio-input-microphone".into()
    }
    fn title(&self) -> String {
        "Linux Broadcast Next".into()
    }
    fn activate(&mut self, _: i32, _: i32) {
        open();
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Open Linux Broadcast Next".into(),
                activate: Box::new(|_| open()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Stop processing".into(),
                activate: Box::new(|_| {
                    let _ = request(Request::Stop);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|_| {
                    let _ = Command::new("gapplication")
                        .args([
                            "action",
                            "io.github.arzvaak.LinuxBroadcastNext",
                            "exit-window",
                        ])
                        .status();
                    let _ = request(Request::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}
pub fn spawn() {
    if std::env::var_os("LINUX_BROADCAST_NO_TRAY").is_some() {
        return;
    }
    thread::spawn(|| match Tray.spawn() {
        Ok(_handle) => loop {
            thread::park()
        },
        Err(e) => eprintln!("Tray unavailable: {e}"),
    });
}
