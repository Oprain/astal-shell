use super::{Bars, Frame, layer_window};
use astal_shell::{
    geometry::{OutputSize, Overview},
    system::Volume,
};
use gtk::{gdk, prelude::*};
use gtk4_layer_shell::{Edge, LayerShell};
use std::time::{Duration, Instant};

pub(super) struct Osd {
    pub window: gtk::ApplicationWindow,
    image: gtk::Image,
    pub progress: gtk::ProgressBar,
    pub label: gtk::Label,
    until: Option<Instant>,
}

impl Osd {
    pub fn new(app: &gtk::Application, monitor: &gdk::Monitor, kind: &str) -> Self {
        let window = layer_window(app, monitor, kind, &[Edge::Right]);
        window.set_margin(Edge::Right, 16);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.add_css_class("panel");
        content.add_css_class("osd");
        let progress = gtk::ProgressBar::new();
        progress.set_orientation(gtk::Orientation::Vertical);
        progress.set_inverted(true);
        progress.set_size_request(10, 100);
        progress.set_halign(gtk::Align::Center);
        let image = gtk::Image::new();
        image.set_pixel_size(24);
        let label = gtk::Label::new(None);
        content.append(&progress);
        content.append(&image);
        content.append(&label);
        window.set_child(Some(&content));
        Self {
            window,
            image,
            progress,
            label,
            until: None,
        }
    }

    fn show(&mut self, value: f64, icon: &str) {
        let value = if value.is_finite() { value.max(0.) } else { 0. };
        self.image.set_icon_name(Some(icon));
        self.progress.set_fraction(value.clamp(0., 1.));
        self.label.set_label(&format!("{:.0}%", value * 100.));
        self.until = Some(Instant::now() + Duration::from_secs(1));
    }

    fn show_volume(&mut self, volume: &Volume) {
        let icon = if volume.muted {
            "audio-volume-muted-symbolic"
        } else if volume.level < 0.33 {
            "audio-volume-low-symbolic"
        } else if volume.level < 0.66 {
            "audio-volume-medium-symbolic"
        } else {
            "audio-volume-high-symbolic"
        };
        self.show(volume.level, icon);
        if volume.muted {
            self.label
                .set_label(&format!("Muted\n{:.0}%", volume.level * 100.));
        }
    }

    fn tick(&mut self, ready: bool, margin: Option<i32>) {
        let Some(until) = self.until else { return };
        if until <= Instant::now() {
            self.until = None;
        }
        let visible = ready
            && self.until.is_some()
            && margin.is_none_or(|space| {
                let width = self
                    .window
                    .child()
                    .map(|widget| widget.measure(gtk::Orientation::Horizontal, -1).1)
                    .unwrap_or(64);
                space > width + 20
            });
        self.window.set_visible(visible);
    }
}

impl Bars {
    pub(super) fn osd_deadline(&self) -> Option<Instant> {
        self.volume
            .until
            .into_iter()
            .chain(self.brightness.until)
            .min()
    }

    pub(super) fn update_osds(&mut self, name: &str, frame: &Frame, size: OutputSize, ready: bool) {
        if frame.focused_output == Some(name) {
            if let Some(volume) = frame.volume_event {
                self.volume.show_volume(volume);
            }
            if let Some(brightness) = frame.brightness_event {
                self.brightness
                    .show(brightness, "display-brightness-symbolic");
            }
        }
        if self.volume.until.is_none() && self.brightness.until.is_none() {
            return;
        }
        let margin = frame
            .state
            .overview_open
            .then(|| Overview::new(size, frame.config.overview_zoom).horizontal);
        self.volume.tick(ready, margin);
        self.brightness.tick(ready, margin);
    }
}
