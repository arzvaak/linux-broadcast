use adw::{gtk, prelude::*};
use std::{cell::Cell, rc::Rc};

pub struct Meter {
    pub widget: gtk::Box,
    track: gtk::DrawingArea,
    readout: gtk::Label,
    level: Rc<Cell<Option<i32>>>,
}

fn decibels(peak: f32) -> i32 {
    (20.0 * peak.max(0.001).log10()).round().clamp(-60., 0.) as i32
}

impl Meter {
    pub fn new(name: &str) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let title = gtk::Label::builder()
            .label(name)
            .width_chars(7)
            .xalign(0.)
            .build();
        let track = gtk::DrawingArea::builder()
            .hexpand(true)
            .content_height(10)
            .valign(gtk::Align::Center)
            .build();
        let readout = gtk::Label::builder()
            .label("— dB")
            .width_chars(7)
            .xalign(1.)
            .build();
        readout.add_css_class("numeric");
        widget.add_css_class("meter");
        widget.append(&title);
        widget.append(&track);
        widget.append(&readout);
        let level = Rc::new(Cell::new(None::<i32>));
        let value = level.clone();
        track.set_draw_func(move |_, context, width, height| {
            let count = (width / 7).max(1);
            let step = f64::from(width) / f64::from(count);
            let lit = ((value.get().unwrap_or(-60) + 60) * count + 59) / 60;
            for index in 0..count {
                let color = if index >= lit {
                    (0.21, 0.29, 0.30)
                } else if index == count - 1 {
                    (1., 0.45, 0.38)
                } else if (count - index) * 10 <= count {
                    (1., 0.79, 0.37)
                } else {
                    (0.35, 0.94, 0.74)
                };
                context.set_source_rgb(color.0, color.1, color.2);
                let x = (f64::from(index) * step).round();
                context.rectangle(
                    x,
                    0.,
                    (f64::from(index + 1) * step).round() - x - 2.,
                    height.into(),
                );
                let _ = context.fill();
            }
        });
        Self {
            widget,
            track,
            readout,
            level,
        }
    }

    pub fn update(&self, peak: Option<f32>) {
        let value = peak.map(decibels);
        if self.level.replace(value) != value {
            let text = match value {
                None => "— dB".to_owned(),
                Some(-60) => "≤−60 dB".to_owned(),
                Some(db) => format!("{db} dB"),
            };
            self.readout.set_label(&text);
            self.track.queue_draw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn amplitude_scale_has_finite_limits() {
        assert_eq!(decibels(0.), -60);
        assert_eq!(decibels(0.5), -6);
        assert_eq!(decibels(1.5), 0);
        assert_eq!(decibels(f32::NAN), -60);
    }
}
