//! Per-user native controller. All graph mutations happen on the PipeWire loop.
mod audio;
mod devices;
mod prefs;
mod tray;
mod worker;
use anyhow::{Context, Result, ensure};
use audio::{Bus, Port, Role};
use broadcast_afx::{Effect, Gpu};
use broadcast_policy::{frame_valid, idle_timeout_ms, worker_needed};
use broadcast_protocol::{Reply, Request, Settings, Status, socket_path};
use devices::Devices;
use pipewire as pw;
use prefs::Prefs;
use std::{
    cell::{Cell, RefCell},
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    rc::Rc,
    sync::{Arc, atomic::Ordering::*, mpsc},
    thread,
    time::{Duration, Instant},
};
use worker::Worker;

struct Controller {
    core: pw::core::CoreRc,
    devices: Rc<RefCell<Devices>>,
    bus: Arc<Bus>,
    gpu: Option<Gpu>,
    effects: Vec<String>,
    prefs: Prefs,
    source: Option<Port>,
    capture: Option<Port>,
    monitor: Option<Port>,
    worker: Option<Worker>,
    last_demand: Instant,
    failures: u8,
    workspace_failed: bool,
    retry: Instant,
    mask: u32,
    error: Option<String>,
    gpu_error: Option<String>,
}
fn gpu_info() -> Result<(Gpu, Vec<String>)> {
    let root = broadcast_afx::sdk_root()?;
    let cards = match std::env::var("LINUX_BROADCAST_GPU_INDEX") {
        Ok(index) => vec![broadcast_afx::detect_gpu(index.parse()?)?],
        Err(_) => broadcast_afx::gpus()?,
    };
    let mut valid = cards.into_iter().map(|gpu| {
        let models: Vec<_> = Effect::ALL
            .iter()
            .filter(|e| e.model_path(&root, gpu.architecture).is_file())
            .map(ToString::to_string)
            .collect();
        (gpu, models)
    });
    let pair = valid
        .find(|(_, m)| !m.is_empty())
        .context("No supported RTX GPU with installed AFX models")?;
    Ok(pair)
}
impl Controller {
    fn new(core: pw::core::CoreRc, devices: Rc<RefCell<Devices>>) -> Result<Self> {
        let (gpu, effects, gpu_error) = match gpu_info() {
            Ok((g, e)) => (Some(g), e, None),
            Err(e) => (None, vec![], Some(format!("{e:#}"))),
        };
        let mut prefs = Prefs::read()?;
        if !effects.is_empty() && !effects.contains(&prefs.settings.effect) {
            prefs.settings.effect = effects[0].clone();
            let t = broadcast_protocol::defaults(&effects[0]);
            prefs.settings.frame_ms = t.frame_ms;
            prefs.settings.intensity = t.intensity;
            prefs.settings.vad = t.vad;
        }
        Ok(Self {
            core,
            devices,
            bus: Arc::default(),
            prefs,
            gpu,
            effects,
            gpu_error,
            source: None,
            capture: None,
            monitor: None,
            worker: None,
            mask: 0,
            last_demand: Instant::now(),
            failures: 0,
            workspace_failed: false,
            retry: Instant::now(),
            error: None,
        })
    }
    fn release(&mut self) {
        if let Some(w) = self.worker.as_ref() {
            self.bus
                .xruns
                .fetch_add(w.session.map.dropped.load(Relaxed), Relaxed);
        }
        self.bus.session.store(None);
        self.bus.invalidate();
        self.worker = None;
    }
    fn stop(&mut self) {
        self.bus.enabled.store(false, Release);
        self.devices.borrow_mut().select_default(false);
        self.capture = None;
        self.monitor = None;
        self.source = None;
        self.release();
        self.error = None;
        self.failures = 0;
        self.mask = 0;
        self.prefs.settings.monitor = false;
    }
    fn configure(&mut self, mut s: Settings, start: bool) -> Result<()> {
        let effect: Effect = s.effect.parse()?;
        ensure!(
            frame_valid(effect == Effect::StudioVoice, s.frame_ms),
            "Invalid frame duration"
        );
        ensure!(
            s.policy <= 2 && (0.0..=1.0).contains(&s.intensity),
            "Invalid policy or intensity"
        );
        ensure!(
            !s.input.contains('\0') && !s.output.contains('\0'),
            "Invalid device"
        );
        s.vad &= effect.supports_vad();
        if start || self.source.is_some() {
            ensure!(
                self.effects.contains(&s.effect),
                "Model unavailable for the selected GPU"
            );
            let d = self.devices.borrow();
            if start || self.prefs.settings.input != s.input {
                ensure!(d.has(true, &s.input), "Selected microphone unavailable");
            }
            if s.monitor {
                ensure!(
                    d.has(false, &s.output),
                    "Selected monitor output unavailable"
                );
            }
        } else {
            s.monitor = false;
        }
        let old = &self.prefs.settings;
        let replace = s.effect != old.effect || s.frame_ms != old.frame_ms || s.vad != old.vad;
        let change_input = s.input != old.input;
        let source = if start && self.source.is_none() {
            Some(Port::new(&self.core, &self.bus, Role::Virtual, "", None)?)
        } else {
            None
        };
        self.prefs.update(s)?;
        if source.is_some() {
            self.bus.enabled.store(true, Release);
            self.bus.xruns.store(0, Relaxed);
            self.source = source;
        }
        if start || replace {
            self.retry = Instant::now();
            self.failures = 0;
            self.error = None;
            self.last_demand = Instant::now();
        }
        if change_input {
            self.capture = None;
            self.bus.invalidate();
        }
        if replace {
            self.release();
        }
        if let Some(w) = &self.worker {
            w.session
                .map
                .intensity
                .store(self.prefs.settings.intensity.to_bits(), Release);
        }
        Ok(())
    }
    fn reconcile(&mut self) -> Result<()> {
        let Some(source) = &self.source else {
            return Ok(());
        };
        ensure!(!source.failed(), "PipeWire virtual source disconnected");
        let s = &self.prefs.settings;
        let online = self.devices.borrow().has(true, &s.input);
        self.devices.borrow_mut().select_default(s.make_default);
        let monitoring = s.monitor && self.devices.borrow().has(false, &s.output);
        if self
            .monitor
            .as_ref()
            .is_some_and(|p| p.target != s.output || p.failed() || !monitoring)
        {
            self.monitor = None;
        }
        if monitoring && self.monitor.is_none() {
            if let Some(w) = &self.worker {
                w.session.map.monitor.discard_pending();
            }
            self.monitor = Some(Port::new(
                &self.core,
                &self.bus,
                Role::Monitor,
                &s.output,
                None,
            )?);
        }
        let recording = self.devices.borrow().recording(source.id());
        let mask = (recording as u32) | ((monitoring as u32) << 1);
        let active = mask != 0 && online;
        if self
            .capture
            .as_ref()
            .is_some_and(|p| p.failed() || p.target != s.input || !active)
        {
            self.capture = None;
            self.bus.invalidate();
        }
        if active && self.capture.is_none() {
            self.bus.invalidate();
            self.capture = Some(Port::new(
                &self.core,
                &self.bus,
                Role::Capture,
                &s.input,
                Some(source),
            )?);
        }
        // Starting headphone monitoring must not interrupt a call.
        if self.mask & 1 != mask & 1 {
            self.bus.invalidate();
        }
        self.mask = mask;
        if active {
            self.last_demand = Instant::now();
        }
        let idle = idle_timeout_ms(s.policy);
        let keep = idle == u32::MAX
            || (s.policy == 0 || self.worker.is_some())
                && self.last_demand.elapsed() < Duration::from_millis(idle as u64);
        let need = worker_needed(
            self.source.is_some(),
            online && recording,
            online && monitoring,
            keep,
        );
        if !need {
            if self.worker.is_some() {
                self.release();
            }
            return Ok(());
        }
        if self.worker.is_none() && self.failures < 3 && Instant::now() >= self.retry {
            self.worker = Some(Worker::launch(
                self.gpu.as_ref().context("No RTX GPU")?,
                s,
                &self.bus,
                !self.workspace_failed,
            )?);
        }
        if let Some(w) = self.worker.as_mut() {
            w.session.map.consumers.store(mask, Release);
            if let Err(error) = w.check(active && self.capture.as_ref().is_some_and(Port::running))
            {
                // Retry using ordinary device memory for this daemon's lifetime.
                if w.experimental {
                    self.workspace_failed = true;
                    self.failures = 0;
                }
                return Err(error);
            }
            if w.ready() {
                self.error = None;
                if w.started.elapsed() > Duration::from_secs(30) {
                    self.failures = 0;
                }
            }
        }
        Ok(())
    }
    fn drive(&mut self) {
        if let Err(e) = self.reconcile() {
            self.error = Some(format!("{e:#}"));
            self.release();
            self.failures = self.failures.saturating_add(1);
            self.retry = Instant::now() + Duration::from_millis(250u64 << self.failures.min(3));
        }
    }
    fn status(&self) -> Status {
        let d = self.devices.borrow();
        let mut settings = self.prefs.settings.clone();
        let inputs = d.list(true);
        let outputs = d.list(false);
        for (selected, list) in [
            (&mut settings.input, &inputs),
            (&mut settings.output, &outputs),
        ] {
            if selected.is_empty()
                && let Some(dev) = list.iter().find(|x| x.is_default).or_else(|| list.first())
            {
                *selected = dev.name.clone();
            }
        }
        let enabled = self.source.is_some();
        let state = if !enabled {
            "idle"
        } else if self.failures >= 3 {
            "error"
        } else if self.error.is_some() {
            "recovering"
        } else if !d.has(true, &settings.input) || self.worker.is_none() {
            "waiting"
        } else if !self.worker.as_ref().is_some_and(Worker::ready) {
            "loading"
        } else if self.capture.as_ref().is_some_and(Port::running) {
            "processing"
        } else {
            "ready"
        };
        let meter = |a: &std::sync::atomic::AtomicU32| f32::from_bits(a.swap(0, Relaxed));
        let map = self.worker.as_ref().map(|w| &w.session.map);
        Status {
            settings,
            inputs,
            outputs,
            enabled,
            state: state.into(),
            effects: self.effects.clone(),
            gpu: self
                .gpu
                .as_ref()
                .map(|g| g.name.clone())
                .unwrap_or_default(),
            error: self.error.clone().or_else(|| self.gpu_error.clone()),
            input_peak: meter(&self.bus.input),
            output_peak: meter(&self.bus.output),
            xruns: self.bus.xruns.load(Relaxed) + map.map_or(0, |m| m.dropped.load(Relaxed)),
            latency_us: map.map_or(0, |m| m.inference_us.load(Relaxed)),
            tunings: self.prefs.tunings.clone(),
        }
    }
    fn handle(&mut self, req: Request) -> Result<Status> {
        match req {
            Request::Start(s) => self.configure(s, true)?,
            Request::Configure(s) => self.configure(s, false)?,
            Request::Stop | Request::Quit => self.stop(),
            Request::Status => {}
        }
        self.drive();
        Ok(self.status())
    }
}
type Msg = (Request, mpsc::SyncSender<Reply>);
fn serve(mut socket: UnixStream, tx: &pw::channel::Sender<Msg>) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_millis(500)))?;
    socket.set_write_timeout(Some(Duration::from_millis(500)))?;
    let mut line = String::new();
    if BufReader::new(&socket)
        .take(64 * 1024)
        .read_line(&mut line)?
        == 0
    {
        return Ok(());
    }
    let req = serde_json::from_str(&line)?;
    let (out, rx) = mpsc::sync_channel(1);
    tx.send((req, out))
        .map_err(|_| anyhow::anyhow!("Audio loop ended"))?;
    let response = rx.recv_timeout(Duration::from_secs(3))?;
    let mut bytes = serde_json::to_vec(&response)?;
    bytes.push(b'\n');
    socket.write_all(&bytes)?;
    Ok(())
}
fn main() -> Result<()> {
    let socket = socket_path().map_err(anyhow::Error::msg)?;
    let lock = fs::File::create(socket.with_extension("lock"))?;
    lock.try_lock()
        .context("Linux Broadcast Next already running")?;
    if socket.exists() {
        fs::remove_file(&socket)?;
    }
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let devices = Rc::new(RefCell::new(Devices::default()));
    let registry = core.get_registry_rc()?;
    let _registry = Devices::watch(&registry, &devices);
    let done = Rc::new(Cell::new(false));
    let d = done.clone();
    let _error = core
        .add_listener_local()
        .error(move |id, _, _, msg| {
            if id == 0 {
                eprintln!("PipeWire: {msg}");
                d.set(true);
            }
        })
        .register();
    let mut ctrl = Controller::new(core.clone(), devices)?;
    let l = mainloop.loop_();
    let d = done.clone();
    let _term = l.add_signal_local(pw::loop_::Signal::TERM, move || d.set(true));
    let d = done.clone();
    let _int = l.add_signal_local(pw::loop_::Signal::INT, move || d.set(true));
    let (tx, rx) = pw::channel::channel::<Msg>();
    let pending = Rc::new(RefCell::new(Vec::new()));
    let queue = pending.clone();
    let _source = rx.attach(l, move |msg| queue.borrow_mut().push(msg));
    for _ in 0..8 {
        l.iterate(pw::loop_::Timeout::Finite(Duration::from_millis(5)));
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            let _ = serve(socket, &tx);
        }
    });
    tray::spawn();
    while !done.get() {
        let timeout = if ctrl.worker.is_some() || ctrl.failures > 0 {
            pw::loop_::Timeout::Finite(Duration::from_millis(100))
        } else {
            pw::loop_::Timeout::Infinite
        };
        l.iterate(timeout);
        for (req, reply) in pending.borrow_mut().drain(..) {
            if matches!(req, Request::Quit) {
                done.set(true)
            }
            let _ = reply.send(ctrl.handle(req).map_err(|e| format!("{e:#}")));
        }
        ctrl.drive();
    }
    ctrl.stop();
    for _ in 0..4 {
        l.iterate(pw::loop_::Timeout::Finite(Duration::from_millis(10)));
    }
    let _ = fs::remove_file(socket);
    Ok(())
}
