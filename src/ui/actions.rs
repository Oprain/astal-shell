use super::layer_window;
use astal_shell::{config::QuickSetting, system};
use gtk::{gdk, glib, prelude::*};
use gtk4_layer_shell::{Edge, KeyboardMode, LayerShell};

pub(super) fn populate(
    actions: &gtk::Box,
    app: &gtk::Application,
    monitor: &gdk::Monitor,
    entries: &[QuickSetting],
) {
    while let Some(child) = actions.first_child() {
        actions.remove(&child);
    }
    for entry in entries {
        let button = gtk::Button::from_icon_name(&entry.icon);
        button.add_css_class("quick-action");
        button.set_tooltip_text(Some(&entry.label));
        let entry = entry.clone();
        let app = app.clone();
        let monitor = monitor.clone();
        button.connect_clicked(move |_| {
            if entry.confirm {
                confirm(&app, &monitor, &entry);
            } else if let Ok(argv) = entry.command.argv() {
                system::execute(argv);
            }
        });
        actions.append(&button);
    }
}

fn confirm(app: &gtk::Application, monitor: &gdk::Monitor, entry: &QuickSetting) {
    let window = layer_window(
        app,
        monitor,
        "confirm",
        &[Edge::Left, Edge::Right, Edge::Top, Edge::Bottom],
    );
    window.set_keyboard_mode(KeyboardMode::OnDemand);
    let container = gtk::Box::new(gtk::Orientation::Vertical, 12);
    container.add_css_class("panel");
    container.add_css_class("confirm");
    container.set_halign(gtk::Align::Center);
    container.set_valign(gtk::Align::Center);
    let title = gtk::Label::new(Some(&format!("{}?", entry.label)));
    title.add_css_class("confirm-title");
    container.append(&title);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let cancel = gtk::Button::with_label("Cancel");
    cancel.set_widget_name("confirm-cancel");
    let weak = window.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            window.close();
        }
    });
    let accept = gtk::Button::with_label("Confirm");
    accept.set_widget_name("confirm-accept");
    accept.add_css_class("danger");
    let entry = entry.clone();
    let weak = window.downgrade();
    accept.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            window.close();
        }
        if let Ok(argv) = entry.command.argv() {
            system::execute(argv);
        }
    });
    buttons.append(&cancel);
    buttons.append(&accept);
    container.append(&buttons);
    window.set_child(Some(&container));
    let key = gtk::EventControllerKey::new();
    let weak = window.downgrade();
    key.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            if let Some(window) = weak.upgrade() {
                window.close();
            }
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    window.add_controller(key);
    window.present();
    cancel.grab_focus();
}
