use crate::meter::Meter;
use adw::{
    gtk::{
        self,
        Orientation::{Horizontal, Vertical},
    },
    prelude::*,
};

pub struct View {
    pub window: adw::ApplicationWindow,
    pub overlay: adw::ToastOverlay,
    pub power: gtk::Button,
    pub test: gtk::Button,
    pub phase: gtk::Label,
    pub notice: gtk::Label,
    pub input_meter: Meter,
    pub output_meter: Meter,
    pub input: adw::ComboRow,
    pub output: adw::ComboRow,
    pub effect: adw::ComboRow,
    pub intensity: gtk::Scale,
    pub percent: gtk::Label,
    pub advanced: adw::ExpanderRow,
    pub vad: adw::SwitchRow,
    pub frame: adw::ComboRow,
    pub reset: gtk::Button,
    pub monitor: adw::SwitchRow,
    pub policy: adw::ComboRow,
    pub make_default: adw::SwitchRow,
    pub login: adw::SwitchRow,
    pub background: adw::SwitchRow,
    pub gpu: gtk::Label,
    pub stats: gtk::Label,
    pub quit: gtk::Button,
}

fn page(stack: &gtk::Stack, name: &str) -> gtk::Box {
    let content = gtk::Box::builder()
        .orientation(Vertical)
        .spacing(16)
        .margin_top(6)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    let clamp = adw::Clamp::builder()
        .maximum_size(700)
        .child(&content)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&clamp)
        .build();
    stack.add_named(&scroll, Some(name));
    content
}

fn group(parent: &gtk::Box) -> gtk::ListBox {
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    parent.append(&list);
    list
}

fn combo(title: &str, options: &[&str]) -> adw::ComboRow {
    adw::ComboRow::builder()
        .title(title)
        .use_markup(false)
        .model(&gtk::StringList::new(options))
        .build()
}

fn toggle(title: &str, subtitle: &str) -> adw::SwitchRow {
    adw::SwitchRow::builder()
        .title(title)
        .subtitle(subtitle)
        .use_markup(false)
        .build()
}

fn caption() -> gtk::Label {
    let label = gtk::Label::builder()
        .wrap(true)
        .justify(gtk::Justification::Center)
        .build();
    label.add_css_class("caption");
    label.add_css_class("footer-text");
    label
}

impl View {
    pub fn new(app: &adw::Application) -> Self {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Linux Broadcast")
            .icon_name("linux-broadcast")
            .default_width(646)
            .default_height(660)
            .width_request(420)
            .height_request(340)
            .build();
        let overlay = adw::ToastOverlay::new();
        window.set_content(Some(&overlay));
        let toolbar = adw::ToolbarView::new();
        overlay.set_child(Some(&toolbar));
        let header = adw::HeaderBar::new();
        let heading = adw::WindowTitle::new("Linux Broadcast", "");
        header.set_title_widget(Some(&heading));
        toolbar.add_top_bar(&header);
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        let main = page(&stack, "main");
        let settings = page(&stack, "settings");
        let notice = gtk::Label::builder()
            .accessible_role(gtk::AccessibleRole::Alert)
            .wrap(true)
            .visible(false)
            .margin_start(16)
            .margin_end(16)
            .margin_bottom(8)
            .selectable(true)
            .build();
        notice.add_css_class("notice");
        toolbar.add_top_bar(&notice);
        toolbar.set_content(Some(&stack));
        let preferences = gtk::Button::from_icon_name("emblem-system-symbolic");
        preferences.set_tooltip_text(Some("Settings"));
        preferences.update_property(&[gtk::accessible::Property::Label("Settings")]);
        let back = gtk::Button::from_icon_name("go-previous-symbolic");
        back.set_tooltip_text(Some("Back"));
        back.update_property(&[gtk::accessible::Property::Label(
            "Back to microphone controls",
        )]);
        back.set_visible(false);
        let test = gtk::Button::with_label("Test recording");
        test.update_property(&[gtk::accessible::Property::Label("Test recording")]);
        test.set_sensitive(false);
        header.pack_start(&test);
        header.pack_start(&back);
        header.pack_end(&preferences);
        for (button, show_settings) in [(&preferences, true), (&back, false)] {
            let (stack, heading, back, preferences) = (
                stack.clone(),
                heading.clone(),
                back.clone(),
                preferences.clone(),
            );
            let test = test.clone();
            button.connect_clicked(move |_| {
                test.set_visible(!show_settings);
                heading.set_title(if show_settings {
                    "Settings"
                } else {
                    "Linux Broadcast"
                });
                stack.set_visible_child_name(if show_settings { "settings" } else { "main" });
                back.set_visible(show_settings);
                preferences.set_visible(!show_settings);
                if show_settings {
                    back.grab_focus();
                } else {
                    preferences.grab_focus();
                }
            });
        }

        let console = gtk::Box::new(Vertical, 6);
        console.add_css_class("console");
        main.append(&console);
        let bar = gtk::Box::new(Horizontal, 12);
        bar.set_margin_bottom(10);
        let titles = gtk::Box::new(Vertical, 4);
        titles.set_hexpand(true);
        let phase = gtk::Label::builder()
            .accessible_role(gtk::AccessibleRole::Status)
            .label("Connecting…")
            .xalign(0.)
            .build();
        phase.add_css_class("phase");
        let title = gtk::Label::builder()
            .label("Linux Broadcast Next Microphone")
            .xalign(0.)
            .wrap(true)
            .build();
        title.add_css_class("output-title");
        title.set_tooltip_text(Some("Select this microphone in your call or recording app"));
        titles.append(&phase);
        titles.append(&title);
        let wave = gtk::DrawingArea::builder()
            .accessible_role(gtk::AccessibleRole::Presentation)
            .content_width(34)
            .content_height(38)
            .valign(gtk::Align::Center)
            .build();
        wave.set_draw_func(|_, cr, _, h| {
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            cr.set_line_width(4.);
            cr.set_source_rgb(0.42, 0.94, 0.74);
            for (i, radius) in [3., 10., 16., 7., 3.].iter().enumerate() {
                let x = 3. + 7. * i as f64;
                let y = f64::from(h) / 2.;
                cr.move_to(x, y - radius);
                cr.line_to(x, y + radius);
                let _ = cr.stroke();
            }
        });
        bar.append(&wave);
        bar.append(&titles);
        let power = gtk::Button::builder()
            .label("Start")
            .sensitive(false)
            .valign(gtk::Align::Center)
            .build();
        power.add_css_class("power");
        bar.append(&power);
        console.append(&bar);
        let input_meter = Meter::new("Input");
        let output_meter = Meter::new("Output");
        console.append(&input_meter.widget);
        console.append(&output_meter.widget);

        let controls = group(&main);
        let input = combo("Microphone", &["Checking inputs…"]);
        input.set_use_subtitle(true);
        input.add_prefix(&gtk::Image::from_icon_name(
            "audio-input-microphone-symbolic",
        ));
        controls.append(&input);
        let effect = combo("NVIDIA AFX", &["Checking effects…"]);
        effect.add_prefix(&gtk::Image::from_icon_name("audio-x-generic-symbolic"));
        controls.append(&effect);
        let tuning = gtk::Box::new(Vertical, 1);
        tuning.add_css_class("tuning");
        let strength = gtk::Label::builder()
            .label("Intensity")
            .hexpand(true)
            .xalign(0.)
            .build();
        let percent = gtk::Label::new(None);
        percent.add_css_class("numeric");
        let row = gtk::Box::new(Horizontal, 8);
        row.append(&strength);
        row.append(&percent);
        tuning.append(&row);
        let intensity = gtk::Scale::with_range(Horizontal, 0., 100., 1.);
        intensity.set_round_digits(0);
        intensity.update_property(&[gtk::accessible::Property::Label("Effect intensity")]);
        tuning.append(&intensity);
        let tuning_row = gtk::ListBoxRow::builder()
            .activatable(false)
            .selectable(false)
            .child(&tuning)
            .build();
        controls.append(&tuning_row);
        let advanced = adw::ExpanderRow::builder().title("Advanced tuning").build();
        let vad = toggle("Voice gate", "Suppress quiet sounds between words");
        let frame = combo(
            "Processing frame",
            &["10 ms · Responsive", "20 ms · Buffered"],
        );
        let reset = gtk::Button::builder()
            .label("Restore defaults")
            .halign(gtk::Align::Center)
            .margin_top(8)
            .margin_bottom(8)
            .build();
        reset.add_css_class("flat");
        advanced.add_row(&vad);
        advanced.add_row(&frame);
        advanced.add_row(&reset);
        controls.append(&advanced);
        let playback = group(&main);
        let monitor = toggle("Hear myself", "Use headphones to avoid feedback");
        monitor.add_prefix(&gtk::Image::from_icon_name("audio-headphones-symbolic"));
        playback.append(&monitor);
        let output = combo("Playback device", &["Checking outputs…"]);
        output.set_use_subtitle(true);
        output.add_prefix(&gtk::Image::from_icon_name("audio-speakers-symbolic"));
        playback.append(&output);
        let footer = gtk::Box::new(Vertical, 3);
        let gpu = caption();
        let stats = caption();
        stats.set_tooltip_text(Some("Inference measures time inside the audio model. Xruns count audio buffer interruptions."));
        footer.append(&gpu);
        footer.append(&stats);
        main.append(&footer);

        let routing = group(&settings);
        let make_default = toggle(
            "Use as default microphone",
            "Switch to Linux Broadcast while enabled and restore the previous input on stop",
        );
        let policy = combo("GPU usage", &["Balanced", "Low power", "Always ready"]);
        routing.append(&make_default);
        routing.append(&policy);
        let startup = group(&settings);
        let background = toggle(
            "Run in background",
            "Keep the service running when the window closes",
        );
        let login = toggle(
            "Start at login",
            "Start the service in the background with processing off",
        );
        startup.append(&background);
        startup.append(&login);
        let quit = gtk::Button::builder()
            .label("Quit Linux Broadcast")
            .halign(gtk::Align::Center)
            .build();
        quit.add_css_class("pill");
        quit.set_tooltip_text(Some("Stop processing and exit the background service"));
        settings.append(&quit);
        let version = caption();
        version.set_label(concat!("Linux Broadcast ", env!("CARGO_PKG_VERSION")));
        settings.append(&version);
        Self {
            window,
            overlay,
            power,
            test,
            phase,
            notice,
            input_meter,
            output_meter,
            input,
            output,
            effect,
            intensity,
            percent,
            advanced,
            vad,
            frame,
            reset,
            monitor,
            policy,
            make_default,
            login,
            background,
            gpu,
            stats,
            quit,
        }
    }
}

use crate::model::{connected, device_options, effect_info, supports_gate};
use broadcast_protocol::Status;

// Replacing a ComboRow model dismisses its popup. Leave unchanged lists alone.
fn choose(row: &adw::ComboRow, options: &[String], index: u32) {
    let labels: Vec<_> = options.iter().map(String::as_str).collect();
    let same = row
        .model()
        .and_downcast::<gtk::StringList>()
        .is_some_and(|list| {
            labels.len() == list.n_items() as usize
                && labels
                    .iter()
                    .enumerate()
                    .all(|(i, s)| list.string(i as u32).as_deref() == Some(*s))
        });
    if !same {
        row.set_model(Some(&gtk::StringList::new(&labels)));
    }
    row.set_selected(index);
}

impl View {
    pub fn controls(&self, status: &Status, available: bool) {
        let s = &status.settings;
        let active = status.enabled;
        let mic = connected(&status.inputs, &s.input);
        let sink = connected(&status.outputs, &s.output);
        self.test.set_sensitive(available && active && mic && sink);
        self.test.set_tooltip_text(Some(if !active {
            "Start processing before testing"
        } else if !sink {
            "Select a playback device"
        } else {
            "Record and play a five-second processed clip"
        }));
        let supported = status.effects.contains(&s.effect);
        let fixed = s.effect == "studio_voice";
        self.power
            .set_sensitive(available && (active || (mic && supported)));
        self.input
            .set_sensitive(available && !status.inputs.is_empty());
        self.output
            .set_sensitive(available && !status.outputs.is_empty());
        self.effect
            .set_sensitive(available && !status.effects.is_empty());
        self.monitor
            .set_sensitive(available && active && (sink || s.monitor));
        self.intensity
            .set_sensitive(available && supported && !fixed);
        self.advanced
            .set_sensitive(available && supported && !fixed);
        self.vad
            .set_sensitive(available && supports_gate(&s.effect));
        self.policy.set_sensitive(available);
        self.make_default.set_sensitive(available);
        self.background
            .set_sensitive(available && !s.start_at_login);
        self.login.set_sensitive(available);
    }

    pub fn warning(&self, warning: Option<&str>) {
        self.notice.set_label(warning.unwrap_or_default());
        self.notice.set_visible(warning.is_some());
    }

    pub fn levels(&self, status: &Status) {
        let live = status.state == "processing";
        self.input_meter.update(live.then_some(status.input_peak));
        self.output_meter.update(live.then_some(status.output_peak));
        let text = if live {
            format!(
                "Inference {:.1} ms   ·   {} xruns",
                status.latency_us as f64 / 1000.,
                status.xruns
            )
        } else if !status.enabled {
            "Click Start to turn on your processed microphone".to_owned()
        } else {
            "Select Linux Broadcast Next Microphone in your audio app".to_owned()
        };
        if self.stats.label() != text {
            self.stats.set_label(&text);
        }
    }

    pub fn render(&self, status: &Status) {
        let s = &status.settings;
        let (inputs, i) = device_options(&status.inputs, &s.input);
        choose(&self.input, &inputs, i);
        let (outputs, i) = device_options(&status.outputs, &s.output);
        choose(&self.output, &outputs, i);
        let mut effects = status
            .effects
            .iter()
            .map(|id| effect_info(id).0.to_owned())
            .collect::<Vec<_>>();
        let index = status
            .effects
            .iter()
            .position(|id| *id == s.effect)
            .unwrap_or_else(|| {
                effects.push(format!("{} · unavailable", effect_info(&s.effect).0));
                effects.len() - 1
            });
        choose(&self.effect, &effects, index as u32);
        self.effect.set_subtitle(if status.effects.is_empty() {
            "No effects installed"
        } else {
            effect_info(&s.effect).1
        });
        self.intensity
            .set_value((s.intensity as f64 * 100.).round());
        let studio = s.effect == "studio_voice";
        self.percent.set_label(&if studio {
            "Auto".to_string()
        } else {
            format!("{:.0}%", self.intensity.value())
        });
        self.advanced.set_subtitle(if studio {
            "Studio Voice uses fixed 10 ms frames"
        } else {
            ""
        });
        self.frame.set_selected(u32::from(s.frame_ms == 20));
        self.vad.set_active(s.vad);
        self.monitor.set_active(s.monitor);
        self.make_default.set_active(s.make_default);
        self.policy.set_selected(s.policy.into());
        self.policy.set_subtitle(match s.policy {
            1 => "Release GPU memory after 1 second of inactivity",
            2 => "Keep the model loaded while enabled",
            _ => "Release GPU memory after 20 seconds of inactivity",
        });
        self.background.set_active(s.background);
        self.background.set_subtitle(if s.start_at_login {
            "Turn off Start at login to change this setting"
        } else {
            "Keep the service running when the window closes"
        });
        self.login.set_active(s.start_at_login);
        self.power
            .set_label(if status.enabled { "Stop" } else { "Start" });
        self.power
            .update_property(&[gtk::accessible::Property::Label(if status.enabled {
                "Stop voice processing"
            } else {
                "Start voice processing"
            })]);
        if status.enabled {
            self.power.add_css_class("stop");
            self.phase.add_css_class("live");
        } else {
            self.power.remove_css_class("stop");
            self.phase.remove_css_class("live");
        }
        self.phase.set_label(match status.state.as_str() {
            "waiting" if !connected(&status.inputs, &s.input) => "Waiting for microphone",
            "waiting" => "Waiting for an audio app",
            "loading" => "Loading effect…",
            "ready" => "Ready for audio",
            "processing" => "●  Live",
            "recovering" => "Reconnecting…",
            "error" => "Processing error",
            _ => "Off",
        });
        self.gpu.set_label(&if status.gpu.is_empty() {
            "NVIDIA GPU unavailable".into()
        } else {
            format!(
                "{}   ·   {} AFX effect{}",
                status.gpu,
                status.effects.len(),
                if status.effects.len() == 1 { "" } else { "s" }
            )
        });
        self.warning(status.error.as_deref().or_else(|| {
            if status.effects.is_empty() {
                Some("No NVIDIA AFX effects found. Check the installed audio models.")
            } else if status.inputs.is_empty() {
                Some("Connect a microphone to start processing.")
            } else if !connected(&status.inputs, &s.input) {
                Some("Reconnect your microphone or select another input.")
            } else {
                None
            }
        }));
        self.controls(status, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model;
    use adw::gio;
    use broadcast_protocol::Device;

    // Run under Xvfb with an isolated session bus. No daemon is started.
    #[test]
    #[ignore = "needs a GTK display and private D-Bus session"]
    fn native_controls_follow_service_state() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("io.github.arzvaak.LinuxBroadcastNext.UiTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let view = View::new(&app);
        let mut state = Status {
            inputs: vec![Device {
                name: "usb".into(),
                description: "USB & DAC".into(),
                is_default: true,
            }],
            outputs: vec![Device {
                name: "headphones".into(),
                description: "Headphones".into(),
                is_default: true,
            }],
            effects: vec!["noise".into(), "studio_voice".into()],
            ..Default::default()
        };
        model::resolve(&mut state);
        view.render(&state);
        assert!(view.power.is_sensitive());
        assert!(!view.monitor.is_sensitive());
        assert!(!view.test.is_sensitive());
        assert!(view.intensity.is_sensitive());
        let model = view.input.model().unwrap();
        state.enabled = true;
        state.state = "processing".into();
        state.settings.start_at_login = true;
        model::select_effect(&mut state, "studio_voice");
        view.render(&state);
        assert_eq!(view.input.model(), Some(model));
        assert!(view.monitor.is_sensitive());
        assert!(view.test.is_sensitive());
        assert!(!view.intensity.is_sensitive());
        assert!(!view.background.is_sensitive());
        assert_eq!(view.percent.label(), "Auto");
        assert_eq!(view.frame.selected(), 0);
        state.inputs.clear();
        view.render(&state);
        assert!(view.power.is_sensitive(), "Stop must remain available");
        assert!(view.notice.get_visible());
        assert!(!view.test.is_sensitive());
        state.enabled = false;
        view.render(&state);
        assert!(
            !view.power.is_sensitive(),
            "Cannot start on a disconnected device"
        );
        view.window.destroy();
    }
}
