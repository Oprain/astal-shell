use super::updates::Event;
use super::{
    Bars, Frame, actions,
    buttons::{Buttons, Flags},
    dock, layer_window,
    osd::Osd,
    volume::VolumeControl,
};
use crate::{icons::AppIcons, media, meter::Meter, tray, workspaces::WorkspaceIndicator};
use astal_shell::{
    config::Config,
    ipc,
    model::State,
    system::{self, Metrics},
    weather::WeatherDisplay,
};
use futures_channel::mpsc::UnboundedSender;
use gtk::{gdk, gio, prelude::*};
use gtk4_layer_shell::Edge;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

pub(super) fn reconcile(
    app: &gtk::Application,
    monitors: &gio::ListModel,
    model: &Rc<RefCell<State>>,
    bars: &mut BTreeMap<String, Bars>,
    notify: &UnboundedSender<Event>,
) -> bool {
    let mut connected = BTreeSet::new();
    let mut added = false;
    for index in 0..monitors.n_items() {
        let Some(monitor) = monitors.item(index).and_downcast::<gdk::Monitor>() else {
            continue;
        };
        let Some(connector) = monitor.connector() else {
            continue;
        };
        let name = connector.to_string();
        if let Some(old) = bars.get(&name)
            && old.monitor != monitor
        {
            old.close();
            bars.remove(&name);
        }
        bars.entry(name.clone()).or_insert_with(|| {
            added = true;
            Bars::new(app, &monitor, &name, model.clone(), notify.clone())
        });
        connected.insert(name);
    }
    bars.retain(|name, bar| {
        let keep = connected.contains(name);
        if !keep {
            bar.close();
        }
        keep
    });
    added
}

impl Bars {
    fn new(
        app: &gtk::Application,
        monitor: &gdk::Monitor,
        output: &str,
        model: Rc<RefCell<State>>,
        notify: UnboundedSender<Event>,
    ) -> Self {
        let top = layer_window(app, monitor, "top", &[Edge::Top, Edge::Left, Edge::Right]);
        let top_content = gtk::CenterBox::new();
        top_content.add_css_class("panel");
        let media = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        top_content.set_start_widget(Some(&media));
        let center = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let clock = gtk::Label::new(None);
        clock.add_css_class("clock");
        clock.set_justify(gtk::Justification::Center);
        let date = gtk::Button::new();
        date.set_child(Some(&clock));
        date.connect_clicked(|_| system::execute(vec!["gnome-calendar".into()]));
        center.append(&date);
        let weather = gtk::Button::new();
        weather.add_css_class("weather");
        weather.set_visible(false);
        weather.connect_clicked(|_| system::execute(vec!["gnome-weather".into()]));
        center.append(&weather);
        top_content.set_center_widget(Some(&center));
        let right = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let network = gtk::Label::new(None);
        network.add_css_class("network");
        let metrics = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let hardware = gtk::GestureClick::new();
        hardware.connect_pressed(|_, _, _, _| system::execute(vec!["mission-center".into()]));
        metrics.add_controller(hardware);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let volume_control = VolumeControl::new();
        let tray = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let notification_view =
            super::notifications::View::new(app, monitor, output, notify.clone());
        right.append(&network);
        right.append(&metrics);
        right.append(volume_control.button());
        right.append(&actions);
        right.append(notification_view.bell());
        right.append(&tray);
        top_content.set_end_widget(Some(&right));
        top.set_child(Some(&top_content));

        let left = layer_window(app, monitor, "left", &[Edge::Left, Edge::Top, Edge::Bottom]);
        let workspaces = gtk::Box::new(gtk::Orientation::Vertical, 6);
        workspaces.set_halign(gtk::Align::Center);
        workspaces.set_valign(gtk::Align::Center);
        let workspace_indicator = Rc::new(WorkspaceIndicator::new(&workspaces));
        let workspace_scroll = gtk::ScrolledWindow::new();
        workspace_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::External);
        workspace_scroll.set_child(Some(&workspace_indicator.overlay));
        left.set_child(Some(&workspace_scroll));

        let bottom = layer_window(
            app,
            monitor,
            "bottom",
            &[Edge::Bottom, Edge::Left, Edge::Right],
        );
        let (dock, bottom_content) = dock::create(model.clone(), output.to_owned());
        bottom.set_child(Some(&bottom_content));
        let geometry = monitor.geometry();
        let state = model.borrow();
        Self {
            monitor: monitor.clone(),
            top,
            top_content,
            left,
            bottom,
            bottom_content,
            workspaces,
            workspace_indicator,
            workspace_buttons: Buttons::default(),
            active_workspace: None,
            dock,
            dock_buttons: Buttons::default(),
            clock,
            weather,
            network,
            metrics,
            meters: BTreeMap::new(),
            media,
            media_view: media::View::default(),
            tray,
            tray_view: tray::View::default(),
            actions,
            volume_control,
            notification_view,
            volume: Osd::new(app, monitor, "volume"),
            brightness: Osd::new(app, monitor, "brightness"),
            debug_layout: Value::Null,
            last_geometry: (
                geometry.width(),
                geometry.height(),
                monitor.scale_factor(),
                state.outputs.get(output).and_then(|output| output.logical),
            ),
            waiting_for_outputs: Some(state.output_revision),
            panel_dirty: true,
            margins: None,
            shown: false,
            rendered: None,
        }
    }

    fn close(&self) {
        for window in [
            &self.top,
            &self.left,
            &self.bottom,
            &self.volume.window,
            &self.brightness.window,
        ] {
            window.close();
        }
        self.volume_control.close();
        self.notification_view.close();
    }

    fn update_model(&mut self, output: &str, state: &State, icons: &AppIcons) {
        let workspaces = state.workspaces_on(output);
        let active = workspaces
            .iter()
            .copied()
            .find(|workspace| workspace.is_active);
        self.active_workspace = active.map(|workspace| workspace.id);
        self.workspace_buttons.reconcile(
            &self.workspaces,
            workspaces.iter().map(|workspace| workspace.id),
            |id| {
                let button = gtk::Button::new();
                button.add_css_class("workspace");
                button.set_size_request(12, 24);
                button.connect_clicked(move |_| {
                    ipc::action(json!({"FocusWorkspace":{"reference":{"Id":id}}}))
                });
                button
            },
        );
        for workspace in workspaces {
            let tooltip = format!(
                "{}: {}",
                workspace.idx,
                workspace.name.as_deref().unwrap_or(output)
            );
            self.workspace_buttons.row(workspace.id).update(
                Some(&tooltip),
                Flags {
                    active: workspace.is_active,
                    focused: workspace.is_focused,
                    urgent: workspace.is_urgent,
                },
            );
        }
        self.update_dock(state, active, icons);
    }

    fn update_metrics(&mut self, metrics: &Metrics, config: &Config) {
        let mut values = vec![
            (
                "CPU",
                metrics.cpu,
                format!("CPU: {:.0}%", metrics.cpu * 100.),
            ),
            (
                "RAM",
                metrics.memory,
                format!("RAM: {:.0}%", metrics.memory * 100.),
            ),
            (
                "HDD",
                metrics.disk,
                format!("Disk: {:.0}%", metrics.disk * 100.),
            ),
        ];
        if let Some((gpu, vram, temp)) = metrics.gpu {
            values.push((
                "GPU",
                gpu,
                format!("GPU: {:.0}%\nTemperature: {temp:.0} C", gpu * 100.),
            ));
            values.push(("VRAM", vram, format!("VRAM: {:.0}%", vram * 100.)));
        }
        if let Some((capacity, details)) = &metrics.battery {
            values.push(("BAT", *capacity, details.clone()));
        }
        for (name, value, tooltip) in &values {
            let meter = self.meters.entry(name).or_insert_with(|| {
                let meter = Meter::new(name, *name == "BAT", config);
                self.metrics.append(&meter.row);
                meter
            });
            meter.set(*value, tooltip);
        }
        for (name, meter) in &self.meters {
            meter
                .row
                .set_visible(values.iter().any(|value| &value.0 == name));
        }
        if metrics.upload >= 1024. || metrics.download >= 1024. {
            self.network.set_label(&format!(
                "\u{25b2} {}\n\u{25bc} {}",
                system::format_rate(metrics.upload),
                system::format_rate(metrics.download)
            ));
        } else {
            self.network.set_label("");
        }
    }

    fn set_weather(&self, display: Option<&WeatherDisplay>) {
        let Some(display) = display else {
            self.weather.set_visible(false);
            return;
        };
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        if let Some(icon) = display.icon {
            let image = gtk::Image::from_icon_name(icon);
            image.set_pixel_size(14);
            row.append(&image);
        }
        row.append(&gtk::Label::new(Some(&display.text)));
        self.weather.set_child(Some(&row));
        self.weather.set_tooltip_text(Some(&display.tooltip));
        self.weather.set_visible(true);
    }

    pub(super) fn render_frame(
        &mut self,
        name: &str,
        frame: &Frame,
        textures: &mut media::Textures,
    ) {
        let (size, ready) = self.output_size(name, frame);
        self.update_osds(name, frame, size, ready);
        if self.notification_view.render(name, &self.monitor, frame) {
            self.panel_dirty = true;
        }
        let was_shown = self.shown;
        self.shown = frame.shown && ready;
        if !self.shown && !frame.debug {
            if was_shown {
                self.top.set_visible(false);
                self.bottom.set_visible(false);
                self.left.set_visible(false);
            }
            return;
        }
        let next = frame.revisions;
        let last = self.rendered.replace(next);
        if last.is_none_or(|old| old.actions != next.actions) {
            actions::populate(
                &self.actions,
                frame.app,
                &self.monitor,
                &frame.config.quick_settings,
            );
            self.panel_dirty = true;
        }
        if last.is_none_or(|old| old.theme != next.theme) {
            for meter in self.meters.values() {
                meter.configure(frame.config);
            }
            self.panel_dirty = true;
        }
        let refresh_icons = last.is_none_or(|old| old.icons != next.icons);
        if refresh_icons {
            self.dock_buttons.invalidate_icons();
            self.panel_dirty = true;
        }
        if last.is_none_or(|old| old.media != next.media) {
            self.media_view.render(&self.media, frame.players, textures);
            self.panel_dirty = true;
        }
        if last.is_none_or(|old| old.tray != next.tray)
            && let Some(tray) = frame.tray
        {
            tray.render(&self.tray, &mut self.tray_view);
            self.panel_dirty = true;
        }
        if self.clock.text() != frame.clock {
            self.clock.set_label(frame.clock);
            self.panel_dirty = true;
        }
        if last.is_none_or(|old| old.metrics != next.metrics) {
            self.update_metrics(frame.metrics, frame.config);
            self.panel_dirty = true;
        }
        if last.is_none_or(|old| old.volume != next.volume)
            && self.volume_control.update(frame.volume)
        {
            self.panel_dirty = true;
        }
        if last.is_none_or(|old| old.weather != next.weather) {
            self.set_weather(frame.weather);
            self.panel_dirty = true;
        }
        let model_changed = refresh_icons || last.is_none_or(|old| old.model != next.model);
        if model_changed {
            self.update_model(name, frame.state, frame.icons);
        }
        self.panel_dirty |=
            !was_shown && self.shown || last.is_none_or(|old| old.layout != next.layout);
        self.layout(name, frame.config, size, frame.debug, frame.state.connected);
        if self.shown
            && (!was_shown
                || model_changed
                || last.is_none_or(|old| old.layout != next.layout || old.theme != next.theme))
        {
            self.workspace_indicator.update(
                self.active_workspace
                    .and_then(|id| self.workspace_buttons.get(id)),
            );
        }
    }
}
