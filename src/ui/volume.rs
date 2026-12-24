use astal_shell::system::{self, Volume};
use gtk::{glib, prelude::*};
use std::{cell::Cell, rc::Rc, time::Duration};

pub(super) struct VolumeControl {
    button: gtk::Button,
    icon: gtk::Image,
    label: gtk::Label,
    popover: gtk::Popover,
    mute_button: gtk::Button,
    mute_icon: gtk::Image,
    scale: gtk::Scale,
    value_label: gtk::Label,
    updating: Rc<Cell<bool>>,
    muted: Cell<bool>,
}

impl VolumeControl {
    pub(super) fn new() -> Self {
        let button = gtk::Button::new();
        button.add_css_class("volume-control");
        button.set_visible(false);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let icon = gtk::Image::from_icon_name("audio-volume-medium-symbolic");
        icon.set_pixel_size(16);
        let label = gtk::Label::new(None);
        row.append(&icon);
        row.append(&label);
        button.set_child(Some(&row));

        let popover = gtk::Popover::new();
        popover.set_position(gtk::PositionType::Bottom);
        popover.set_parent(&button);

        let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        content.add_css_class("volume-popover");
        let mute_button = gtk::Button::new();
        mute_button.set_tooltip_text(Some("Toggle mute"));
        let mute_icon = gtk::Image::from_icon_name("audio-volume-medium-symbolic");
        mute_icon.set_pixel_size(16);
        mute_button.set_child(Some(&mute_icon));
        mute_button.connect_clicked(|_| system::toggle_mute());

        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0., 150., 5.);
        scale.add_css_class("volume-scale");
        scale.set_draw_value(false);
        scale.set_increments(5., 10.);
        scale.add_mark(100., gtk::PositionType::Bottom, None);

        let value_label = gtk::Label::new(Some("0%"));
        value_label.set_width_chars(4);
        value_label.set_xalign(1.);

        let mixer = gtk::Button::from_icon_name("multimedia-volume-control-symbolic");
        mixer.set_tooltip_text(Some("Open audio mixer"));
        let weak_popover = popover.downgrade();
        mixer.connect_clicked(move |_| {
            if let Some(popover) = weak_popover.upgrade() {
                popover.popdown();
            }
            system::execute(vec!["pavucontrol".into()]);
        });

        content.append(&mute_button);
        content.append(&scale);
        content.append(&value_label);
        content.append(&mixer);
        popover.set_child(Some(&content));

        let updating = Rc::new(Cell::new(false));
        let pending_value: Rc<Cell<Option<f64>>> = Rc::new(Cell::new(None));
        let timer_active = Rc::new(Cell::new(false));
        let updating_drag = updating.clone();
        let pending_drag = pending_value.clone();
        let active_drag = timer_active.clone();
        let label_drag = value_label.clone();
        scale.connect_value_changed(move |scale| {
            let pct = scale.value().round().clamp(0., 150.);
            label_drag.set_label(&format!("{pct:.0}%"));
            if updating_drag.get() {
                return;
            }
            pending_drag.set(Some(pct / 100.));
            if !active_drag.replace(true) {
                let pending = pending_drag.clone();
                let active = active_drag.clone();
                glib::timeout_add_local_once(Duration::from_millis(40), move || {
                    active.set(false);
                    if let Some(fraction) = pending.take() {
                        system::set_volume(fraction);
                    }
                });
            }
        });

        let weak_popover = popover.downgrade();
        button.connect_clicked(move |_| {
            let Some(popover) = weak_popover.upgrade() else {
                return;
            };
            if popover.is_visible() {
                popover.popdown();
            } else {
                popover.popup();
            }
        });

        let middle = gtk::GestureClick::new();
        middle.set_button(2);
        middle.connect_pressed(|gesture, _, _, _| {
            system::toggle_mute();
            gesture.set_state(gtk::EventSequenceState::Claimed);
        });
        button.add_controller(middle);

        let right = gtk::GestureClick::new();
        right.set_button(3);
        let weak_popover = popover.downgrade();
        right.connect_pressed(move |gesture, _, _, _| {
            if let Some(popover) = weak_popover.upgrade() {
                popover.popdown();
            }
            system::execute(vec!["pavucontrol".into()]);
            gesture.set_state(gtk::EventSequenceState::Claimed);
        });
        button.add_controller(right);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        scroll.connect_scroll(|_, dx, dy| {
            let delta = if dy.abs() >= dx.abs() { dy } else { dx };
            if delta < 0. {
                system::step_volume(5);
            } else if delta > 0. {
                system::step_volume(-5);
            }
            glib::Propagation::Stop
        });
        button.add_controller(scroll);

        let weak_popover = popover.downgrade();
        button.connect_unmap(move |_| {
            if let Some(popover) = weak_popover.upgrade() {
                popover.popdown();
            }
        });

        Self {
            button,
            icon,
            label,
            popover,
            mute_button,
            mute_icon,
            scale,
            value_label,
            updating,
            muted: Cell::new(false),
        }
    }

    pub(super) fn button(&self) -> &gtk::Button {
        &self.button
    }

    pub(super) fn close(&self) {
        self.popover.popdown();
        if self.popover.parent().is_some() {
            self.popover.unparent();
        }
    }

    pub(super) fn update(&self, volume: Option<&Volume>) -> bool {
        let Some(volume) = volume else {
            let changed = self.button.is_visible();
            self.button.set_visible(false);
            self.popover.popdown();
            return changed;
        };
        let level = if volume.level.is_finite() {
            volume.level.max(0.)
        } else {
            0.
        };
        let percent = (level * 100.).round();
        let text = format!("{percent:.0}%");
        let icon_name = system::volume_icon_name(volume);
        let changed = !self.button.is_visible()
            || self.label.text() != text
            || self.muted.get() != volume.muted;
        self.button.set_visible(true);
        self.icon.set_icon_name(Some(icon_name));
        self.label.set_label(&text);
        self.muted.set(volume.muted);
        if volume.muted {
            self.button.add_css_class("muted");
            self.mute_button.add_css_class("muted");
        } else {
            self.button.remove_css_class("muted");
            self.mute_button.remove_css_class("muted");
        }
        let tooltip = if volume.muted {
            format!(
                "Volume: {text} (Muted)\nLeft-click: slider • Scroll: ±5% • Middle-click: mute • Right-click: mixer"
            )
        } else {
            format!(
                "Volume: {text}\nLeft-click: slider • Scroll: ±5% • Middle-click: mute • Right-click: mixer"
            )
        };
        self.button.set_tooltip_text(Some(&tooltip));
        self.mute_icon.set_icon_name(Some(icon_name));
        self.updating.set(true);
        self.scale.set_value(percent.clamp(0., 150.));
        self.value_label.set_label(&text);
        self.updating.set(false);
        changed
    }
}
