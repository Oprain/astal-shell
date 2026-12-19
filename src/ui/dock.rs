use super::{Bars, buttons::Flags};
use crate::icons::AppIcons;
use astal_shell::{
    ipc,
    model::{State, Workspace},
};
use gtk::{glib, prelude::*};
use serde_json::json;
use std::{cell::RefCell, rc::Rc};

pub(super) fn create(model: Rc<RefCell<State>>, output: String) -> (gtk::Box, gtk::ScrolledWindow) {
    let dock = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    dock.add_css_class("panel");
    dock.add_css_class("dock");
    dock.set_halign(gtk::Align::Center);
    dock.set_size_request(-1, 48);
    let content = gtk::ScrolledWindow::new();
    content.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
    content.set_propagate_natural_height(true);
    content.set_child(Some(&dock));
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    scroll.connect_scroll(move |_, _, dy| {
        let state = model.borrow();
        let Some(workspace) = state.active_on(&output) else {
            return glib::Propagation::Proceed;
        };
        let windows = state.windows_for(workspace.id);
        if windows.is_empty() || dy == 0. {
            return glib::Propagation::Proceed;
        }
        let current = windows
            .iter()
            .position(|window| workspace.active_window_id == Some(window.id))
            .or_else(|| windows.iter().position(|window| window.is_focused))
            .unwrap_or(0);
        let next = if dy > 0. {
            (current + 1) % windows.len()
        } else {
            (current + windows.len() - 1) % windows.len()
        };
        ipc::action(json!({"FocusWindow":{"id":windows[next].id}}));
        glib::Propagation::Stop
    });
    content.add_controller(scroll);
    (dock, content)
}

impl Bars {
    pub(super) fn update_dock(
        &mut self,
        state: &State,
        workspace: Option<&Workspace>,
        icons: &AppIcons,
    ) {
        let windows = workspace
            .map(|workspace| state.windows_for(workspace.id))
            .unwrap_or_default();
        let active = workspace.and_then(|workspace| workspace.active_window_id);
        self.dock
            .set_opacity(if windows.is_empty() { 0. } else { 1. });
        self.dock_buttons.reconcile(
            &self.dock,
            windows.iter().map(|window| window.id),
            dock_button,
        );
        for window in windows {
            let row = self.dock_buttons.row(window.id);
            let app_id = window.app_id.as_deref().unwrap_or("");
            if row.icon.as_deref() != Some(app_id) {
                row.button.set_child(Some(&icons.image(app_id, 36)));
                row.icon = Some(app_id.to_owned());
            }
            row.update(
                window.title.as_deref().or(window.app_id.as_deref()),
                Flags {
                    focused: active == Some(window.id),
                    urgent: window.is_urgent,
                    ..Flags::default()
                },
            );
        }
    }
}

fn focus(id: u64) {
    ipc::actions(vec![
        json!({"FocusWindow":{"id":id}}),
        json!({"CenterColumn":{}}),
    ]);
}

fn dock_button(id: u64) -> gtk::Button {
    let button = gtk::Button::new();
    button.connect_clicked(move |_| focus(id));
    for mouse_button in [1, 3] {
        let click = gtk::GestureClick::new();
        click.set_button(mouse_button);
        click.connect_pressed(move |gesture, presses, _, _| {
            match mouse_button {
                1 if presses == 2 => ipc::actions(vec![
                    json!({"FocusWindow":{"id":id}}),
                    json!({"MaximizeColumn":{}}),
                    json!({"CenterWindow":{"id":id}}),
                ]),
                1 => focus(id),
                _ => ipc::action(json!({"CloseWindow":{"id":id}})),
            }
            gesture.set_state(gtk::EventSequenceState::Claimed);
        });
        button.add_controller(click);
    }
    let long = gtk::GestureLongPress::new();
    long.connect_pressed(move |_, _, _| ipc::action(json!({"CloseWindow":{"id":id}})));
    button.add_controller(long);
    button
}
