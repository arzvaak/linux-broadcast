mod meter;
mod model;
mod recording;
mod view;

use adw::{gio, glib, gtk, prelude::*};
use broadcast_protocol::{Request, Settings, Status, defaults, ensure_service, request};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use view::View;

const APP_ID: &str = "io.github.arzvaak.LinuxBroadcastNext";

#[derive(Default)]
struct Controller {
    status: RefCell<Status>,
    syncing: Cell<bool>,
    busy: Cell<bool>,
    offline: Cell<bool>,
    generation: Cell<u64>,
    timer: RefCell<Option<glib::SourceId>>,
    close_pending: Cell<bool>,
    pending_tuning: RefCell<Option<Settings>>,
    dragging: Cell<bool>,
}

struct Desktop {
    ui: View,
    state: Controller,
}

impl Desktop {
    fn cancel_timer(&self) {
        if let Some(id) = self.state.timer.take() {
            id.remove();
        }
    }

    fn schedule(self: &Rc<Self>, delay: u64, commit: bool) {
        self.cancel_timer();
        let this = self.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            this.state.timer.take();
            if commit {
                this.apply();
            } else if this.ui.window.is_visible() {
                this.send(Request::Status, false);
            }
        });
        self.state.timer.replace(Some(id));
    }

    fn close(self: &Rc<Self>) {
        if self.state.busy.get() {
            self.state.close_pending.set(true);
        } else if self.state.pending_tuning.borrow().is_some() {
            self.state.close_pending.set(true);
            self.apply();
        } else if self.state.offline.get() || self.state.status.borrow().settings.background {
            self.finish();
        } else {
            self.send(Request::Quit, false);
        }
    }

    fn finish(&self) {
        self.cancel_timer();
        self.state.generation.set(self.state.generation.get() + 1);
        self.ui.window.destroy();
    }

    fn apply(self: &Rc<Self>) {
        let settings = self.state.status.borrow().settings.clone();
        self.send(Request::Configure(settings), false);
    }

    // A UI action supersedes an in-flight meter refresh. Only one mutating
    // request can run at a time, and all socket work stays off the GTK thread.
    fn send(self: &Rc<Self>, req: Request, connect: bool) {
        self.cancel_timer();
        // A fast switch to another effect, Stop or Quit must preserve a
        // slider edit still inside the debounce window.
        let flush = self
            .state
            .pending_tuning
            .take()
            .filter(|tuning| match &req {
                Request::Start(next) | Request::Configure(next) => tuning.effect != next.effect,
                _ => true,
            });
        let quit = matches!(req, Request::Quit);
        let action = !matches!(req, Request::Status) || connect;
        if action {
            self.state.busy.set(true);
            self.ui.controls(&self.state.status.borrow(), false);
            self.ui.quit.set_sensitive(false);
        }
        let generation = self.state.generation.get() + 1;
        self.state.generation.set(generation);
        let this = self.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                if connect {
                    ensure_service()?;
                }
                if let Some(tuning) = flush {
                    let saved = request(Request::Configure(tuning));
                    if !matches!(req, Request::Stop | Request::Quit) {
                        saved?;
                    }
                }
                request(req)
            })
            .await
            .unwrap_or_else(|_| Err("Audio service request failed".into()));
            if this.state.generation.get() != generation {
                return;
            }
            this.state.busy.set(false);
            this.ui.quit.set_sensitive(true);
            match result {
                Ok(_) if quit => {
                    this.finish();
                    return;
                }
                Ok(mut next) => {
                    model::resolve(&mut next);
                    this.ui.levels(&next);
                    let mut prev = this.state.status.borrow_mut();
                    let refresh = this.state.offline.replace(false)
                        || action
                        || prev.settings != next.settings
                        || prev.enabled != next.enabled
                        || prev.state != next.state
                        || prev.gpu != next.gpu
                        || prev.inputs != next.inputs
                        || prev.outputs != next.outputs
                        || prev.effects != next.effects
                        || prev.error != next.error;
                    let delay = match next.state.as_str() {
                        "processing" => 65,
                        "waiting" | "loading" | "recovering" | "ready" => 350,
                        _ => 1400,
                    };
                    if refresh {
                        this.state.syncing.set(true);
                        this.ui.render(&next);
                        this.state.syncing.set(false);
                    }
                    *prev = next;
                    let minimized = this
                        .ui
                        .window
                        .surface()
                        .and_downcast::<gtk::gdk::Toplevel>()
                        .is_some_and(|surface| {
                            surface.state().contains(gtk::gdk::ToplevelState::MINIMIZED)
                        });
                    this.schedule(if minimized { 2000 } else { delay }, false);
                }
                Err(message) if action && !connect => {
                    this.ui
                        .overlay
                        .add_toast(adw::Toast::new(&glib::markup_escape_text(&message)));
                    this.state.offline.set(true);
                    this.schedule(1, false);
                }
                Err(message) => {
                    this.state.offline.set(true);
                    this.ui.controls(&this.state.status.borrow(), false);
                    this.ui.warning(Some(&message));
                    this.ui.phase.set_label("Service unavailable");
                    this.ui.power.set_label("Retry");
                    this.ui
                        .power
                        .update_property(&[gtk::accessible::Property::Label(
                            "Retry service connection",
                        )]);
                    this.ui.power.set_sensitive(true);
                    this.ui.levels(&Status::default());
                    this.schedule(2000, false);
                }
            }
            if this.state.close_pending.replace(false) {
                this.close();
            }
        });
    }

    fn edit(self: &Rc<Self>, change: impl FnOnce(&mut Status)) {
        if self.state.syncing.get() || self.state.busy.get() {
            return;
        }
        {
            let mut status = self.state.status.borrow_mut();
            let previous = status.settings.clone();
            change(&mut status);
            if previous == status.settings {
                return;
            }
        }
        self.apply();
    }

    fn connect(self: &Rc<Self>) {
        let ui = &self.ui;
        macro_rules! callback {
            ($binding:ident, $arg:pat, $body:expr) => {{
                let weak = Rc::downgrade(self);
                move |$arg| {
                    if let Some($binding) = weak.upgrade() {
                        $body;
                    }
                }
            }};
        }
        ui.test.connect_clicked(callback!(
            this,
            _,
            recording::present(&this.ui.window, &this.state.status.borrow())
        ));
        ui.power.connect_clicked(callback!(this, _, {
            if this.state.offline.get() {
                this.send(Request::Status, true);
            } else {
                let status = this.state.status.borrow();
                let req = if status.enabled {
                    Request::Stop
                } else {
                    Request::Start(status.settings.clone())
                };
                drop(status);
                this.send(req, false);
            }
        }));
        ui.input.connect_selected_notify(callback!(
            this,
            row,
            this.edit(|s| {
                if let Some(d) = s.inputs.get(row.selected() as usize) {
                    s.settings.input.clone_from(&d.name);
                }
            })
        ));
        ui.output.connect_selected_notify(callback!(
            this,
            row,
            this.edit(|s| {
                if let Some(d) = s.outputs.get(row.selected() as usize) {
                    s.settings.output.clone_from(&d.name);
                }
            })
        ));
        ui.effect.connect_selected_notify(callback!(
            this,
            row,
            this.edit(|s| {
                if let Some(id) = s.effects.get(row.selected() as usize).cloned() {
                    model::select_effect(s, &id);
                }
            })
        ));
        // A pause while dragging is not the end of a gesture. Observe
        // the events without claiming the scale's own pointer sequence.
        let pointer = gtk::EventControllerLegacy::new();
        pointer.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        pointer.connect_event(move |_, event| {
            use gtk::gdk::EventType::*;
            if let Some(this) = weak.upgrade() {
                match event.event_type() {
                    ButtonPress | TouchBegin => {
                        this.state.dragging.set(true);
                        if this.state.pending_tuning.borrow().is_some() {
                            this.cancel_timer();
                        }
                    }
                    ButtonRelease | TouchEnd | TouchCancel | GrabBroken => {
                        this.state.dragging.set(false);
                        if this.state.pending_tuning.borrow().is_some() {
                            this.schedule(1, true);
                        }
                    }
                    _ => {}
                }
            }
            glib::Propagation::Proceed
        });
        ui.intensity.add_controller(pointer);
        ui.intensity.connect_value_changed(callback!(this, scale, {
            if this.state.syncing.get() || this.state.busy.get() {
                return;
            }
            this.ui.percent.set_label(&format!("{:.0}%", scale.value()));
            this.state.status.borrow_mut().settings.intensity = scale.value() as f32 / 100.;
            this.state.generation.set(this.state.generation.get() + 1);
            this.state
                .pending_tuning
                .replace(Some(this.state.status.borrow().settings.clone()));
            this.cancel_timer();
            if !this.state.dragging.get() {
                this.schedule(200, true);
            }
        }));
        ui.frame.connect_selected_notify(callback!(
            this,
            row,
            this.edit(|s| s.settings.frame_ms = if row.selected() == 0 { 10 } else { 20 })
        ));
        ui.policy.connect_selected_notify(callback!(
            this,
            row,
            this.edit(|s| s.settings.policy = row.selected() as u8)
        ));
        ui.vad.connect_active_notify(callback!(
            this,
            row,
            this.edit(|s| s.settings.vad = row.is_active())
        ));
        ui.monitor.connect_active_notify(callback!(
            this,
            row,
            this.edit(|s| s.settings.monitor = row.is_active())
        ));
        ui.make_default.connect_active_notify(callback!(
            this,
            row,
            this.edit(|s| s.settings.make_default = row.is_active())
        ));
        ui.login.connect_active_notify(callback!(
            this,
            row,
            this.edit(|s| {
                s.settings.start_at_login = row.is_active();
                s.settings.background |= row.is_active();
            })
        ));
        ui.background.connect_active_notify(callback!(
            this,
            row,
            this.edit(|s| s.settings.background = row.is_active())
        ));
        ui.reset.connect_clicked(callback!(
            this,
            _,
            this.edit(|s| {
                let tuning = defaults(&s.settings.effect);
                model::tune(&mut s.settings, tuning);
            })
        ));
        ui.quit
            .connect_clicked(callback!(this, _, this.send(Request::Quit, false)));
        let weak = Rc::downgrade(self);
        ui.window.connect_close_request(move |_| {
            if let Some(this) = weak.upgrade() {
                this.close();
            }
            glib::Propagation::Stop
        });
    }
}

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|app| {
        let css = gtk::CssProvider::new();
        css.load_from_data(include_str!("style.css"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let desktop = Rc::new(Desktop {
            ui: View::new(app),
            state: Controller::default(),
        });
        desktop.connect();
        let exit = gio::SimpleAction::new("exit-window", None);
        let this = desktop.clone();
        exit.connect_activate(move |_, _| this.finish());
        app.add_action(&exit);
        app.connect_activate(move |_| {
            desktop.ui.window.present();
            if desktop.state.generation.get() == 0 {
                desktop.send(Request::Status, true);
            }
        });
        app.set_accels_for_action("window.close", &["<Control>w"]);
    });
    app.run()
}
