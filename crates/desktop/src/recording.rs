//! Five seconds of processed mono audio, scoped to a single test window.
//! No recording session exists until the user presses Record.
use adw::{gio, glib, gtk, prelude::*};
use anyhow::{Context, Result, ensure};
use broadcast_protocol::Status;
use pipewire::{
    self as pw,
    properties::properties,
    spa,
    stream::{StreamFlags, StreamRc, StreamState},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

const RATE: usize = 48000;
const LIMIT: usize = 5 * RATE * 4;
const SOURCE: &str = "linux_broadcast_next.source";

#[derive(Default)]
struct Progress {
    bytes: AtomicUsize,
    cancel: AtomicBool,
}

enum Job {
    Record,
    Play { target: String, audio: Arc<Vec<u8>> },
}

fn transfer(job: Job, progress: &Progress) -> Result<Option<Vec<u8>>> {
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_rc(None)?;
    let (target, category, direction) = match &job {
        Job::Record => (SOURCE, "Capture", spa::utils::Direction::Input),
        Job::Play { target, .. } => (target.as_str(), "Playback", spa::utils::Direction::Output),
    };
    ensure!(!target.is_empty(), "No audio device selected");
    let stream = StreamRc::new(
        core,
        "Linux Broadcast microphone test",
        properties! {
            "node.name"=>"linux_broadcast_next.test",
            "media.type"=>"Audio", "media.category"=>category, "media.role"=>"Production",
            "audio.channels"=>"1", "audio.position"=>"[ MONO ]", "audio.rate"=>"48000",
            "target.object"=>target,"node.dont-fallback"=>"true","node.dont-move"=>"true",
            "node.dont-reconnect"=>"true"
        },
    )?;
    // Without RT_PROCESS the callback runs on this private PipeWire loop.
    // GTK only reads atomic progress and never touches the in-flight buffer.
    let captured = Rc::new(RefCell::new(Vec::with_capacity(
        if matches!(job, Job::Record) { LIMIT } else { 0 },
    )));
    let audio = captured.clone();
    let position = Rc::new(Cell::new(0usize));
    let cursor = position.clone();
    let done = Rc::new(Cell::new(false));
    let drained = done.clone();
    let playing = matches!(job, Job::Play { .. });
    let _listener = stream
        .add_local_listener::<()>()
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let requested = buffer.requested() as usize;
            let Some(data) = buffer.datas_mut().first_mut() else {
                return;
            };
            let at = cursor.get();
            match &job {
                Job::Record => {
                    let start = data.chunk().offset() as usize;
                    let size = (data.chunk().size() as usize).min(LIMIT - at) & !3;
                    if let Some(samples) = data
                        .data()
                        .and_then(|d| d.get(start..start.saturating_add(size)))
                    {
                        audio.borrow_mut().extend_from_slice(samples);
                        cursor.set(at + size);
                    }
                }
                Job::Play { audio, .. } => {
                    let Some(bytes) = data.data() else { return };
                    let wanted = if requested == 0 {
                        1024
                    } else {
                        requested.saturating_mul(4)
                    };
                    let count = wanted.min(bytes.len()).min(audio.len() - at) & !3;
                    bytes[..count].copy_from_slice(&audio[at..at + count]);
                    let chunk = data.chunk_mut();
                    *chunk.offset_mut() = 0;
                    *chunk.stride_mut() = 4;
                    *chunk.size_mut() = count as u32;
                    cursor.set(at + count);
                }
            }
        })
        .drained(move |_, _| drained.set(true))
        .register()?;
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(RATE as u32);
    info.set_channels(1);
    let mut positions = [0; spa::param::audio::MAX_CHANNELS];
    positions[0] = spa_sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(positions);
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
        direction,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
        &mut [spa::pod::Pod::from_bytes(&bytes).context("Invalid test audio format")?],
    )?;
    let started = Instant::now();
    let mut draining = false;
    while !progress.cancel.load(Relaxed) {
        main.loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(30)));
        ensure!(
            !matches!(
                stream.state(),
                StreamState::Error(_) | StreamState::Unconnected
            ),
            "Audio device disconnected"
        );
        ensure!(
            started.elapsed() < Duration::from_secs(10),
            "No audio from the selected device. Check your routing and try again."
        );
        progress.bytes.store(position.get(), Relaxed);
        if position.get() == LIMIT {
            if !playing || done.get() {
                break;
            }
            if !draining {
                stream.flush(true)?;
                draining = true;
            }
        }
    }
    stream.disconnect()?;
    if playing || progress.cancel.load(Relaxed) {
        return Ok(None);
    }
    Ok(Some(captured.take()))
}

struct Panel {
    record: gtk::Button,
    play: gtk::Button,
    status: gtk::Label,
    bar: gtk::ProgressBar,
    output: String,
    clip: RefCell<Option<Arc<Vec<u8>>>>,
    active: RefCell<Option<Arc<Progress>>>,
    closed: Cell<bool>,
}

impl Panel {
    fn start(self: &Rc<Self>, job: Job) {
        let recording = matches!(job, Job::Record);
        if recording {
            self.clip.take();
        }
        let progress = Arc::new(Progress::default());
        self.active.replace(Some(progress.clone()));
        self.record
            .set_label(if recording { "Cancel" } else { "Record" });
        self.play.set_label(if recording { "Play" } else { "Stop" });
        self.record.set_sensitive(recording);
        self.play.set_sensitive(!recording);
        self.bar.set_fraction(0.);
        let status = self.status.clone();
        let bar = self.bar.clone();
        let meter = progress.clone();
        let verb = if recording { "Recording" } else { "Playing" };
        status.set_label(if recording {
            "Connecting to microphone…"
        } else {
            "Connecting to output…"
        });
        let timer = glib::timeout_add_local(Duration::from_millis(75), move || {
            let fraction = meter.bytes.load(Relaxed) as f64 / LIMIT as f64;
            bar.set_fraction(fraction);
            if fraction > 0. {
                status.set_label(&format!("{verb}  ·  {:.1} / 5 s", fraction * 5.));
            }
            glib::ControlFlow::Continue
        });
        let this = self.clone();
        glib::spawn_future_local(async move {
            let task = progress.clone();
            let result = gio::spawn_blocking(move || transfer(job, &task)).await;
            timer.remove();
            this.active.take();
            if this.closed.get() {
                return;
            }
            let message = if progress.cancel.load(Relaxed) {
                if recording {
                    "Recording cancelled".to_owned()
                } else {
                    "Playback stopped".to_owned()
                }
            } else {
                match result {
                    Ok(Ok(Some(audio))) => {
                        let silent = audio.chunks_exact(4).all(|sample| {
                            f32::from_le_bytes(sample.try_into().unwrap()).abs() < 0.0001
                        });
                        this.clip.replace(Some(Arc::new(audio)));
                        if silent {
                            "No signal detected. Check your microphone.".to_owned()
                        } else {
                            "Recording ready  ·  5 s".to_owned()
                        }
                    }
                    Ok(Ok(None)) => "Playback finished".to_owned(),
                    Ok(Err(e)) => e.to_string(),
                    Err(_) => "Audio test failed".to_owned(),
                }
            };
            this.status.set_label(&message);
            this.record.set_label("Record");
            this.play.set_label("Play");
            this.record.set_sensitive(true);
            this.play.set_sensitive(this.clip.borrow().is_some());
            this.bar
                .set_fraction(if this.clip.borrow().is_some() { 1. } else { 0. });
        });
    }
    fn discard(&self) {
        self.closed.set(true);
        self.cancel();
        self.clip.take();
    }
    fn cancel(&self) -> bool {
        if let Some(active) = self.active.borrow().as_ref() {
            active.cancel.store(true, Relaxed);
            return true;
        }
        false
    }
}

pub fn present(parent: &adw::ApplicationWindow, status: &Status) {
    let Some(output) = status
        .outputs
        .iter()
        .find(|d| d.name == status.settings.output)
    else {
        return;
    };
    let window = adw::Window::builder()
        .title("Test recording")
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .default_width(400)
        .resizable(false)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .margin_start(24)
        .margin_end(24)
        .margin_bottom(24)
        .margin_top(8)
        .build();
    let text=gtk::Label::builder().label("Record five seconds from the processed microphone. The clip stays in memory and is discarded when you close this window.")
        .wrap(true).max_width_chars(43).xalign(0.).build();
    content.append(&text);
    let sink = gtk::Label::builder()
        .label(format!("Playback on {}", output.description))
        .wrap(true)
        .max_width_chars(43)
        .xalign(0.)
        .build();
    sink.add_css_class("caption");
    content.append(&sink);
    let panel = Rc::new(Panel {
        record: gtk::Button::with_label("Record"),
        play: gtk::Button::with_label("Play"),
        status: gtk::Label::builder()
            .label("Ready to record")
            .wrap(true)
            .max_width_chars(43)
            .accessible_role(gtk::AccessibleRole::Status)
            .build(),
        bar: gtk::ProgressBar::new(),
        output: output.name.clone(),
        clip: RefCell::default(),
        active: RefCell::default(),
        closed: Cell::new(false),
    });
    panel
        .bar
        .update_property(&[gtk::accessible::Property::Label("Audio test progress")]);
    content.append(&panel.bar);
    content.append(&panel.status);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    buttons.set_homogeneous(true);
    panel.record.add_css_class("suggested-action");
    panel.play.set_sensitive(false);
    for button in [&panel.record, &panel.play] {
        button.add_css_class("pill");
        buttons.append(button);
    }
    content.append(&buttons);
    toolbar.set_content(Some(&content));
    window.set_content(Some(&toolbar));
    let weak = Rc::downgrade(&panel);
    panel.record.connect_clicked(move |_| {
        if let Some(panel) = weak.upgrade()
            && !panel.cancel()
        {
            panel.start(Job::Record);
        }
    });
    let weak = Rc::downgrade(&panel);
    panel.play.connect_clicked(move |_| {
        if let Some(panel) = weak.upgrade()
            && !panel.cancel()
            && let Some(audio) = panel.clip.borrow().clone()
        {
            panel.start(Job::Play {
                target: panel.output.clone(),
                audio,
            });
        }
    });
    let closing = panel.clone();
    window.connect_close_request(move |_| {
        closing.discard();
        glib::Propagation::Proceed
    });
    window.connect_unrealize(move |_| panel.discard());
    window.present();
}
