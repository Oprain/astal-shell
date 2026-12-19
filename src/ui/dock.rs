use super::{Bars, buttons::Flags};
use crate::icons::AppIcons;
use astal_shell::{
    ipc,
    model::{State, Workspace},
};
use gtk::{glib, prelude::*};
use serde_json::json;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Wheel {
    workspace: Option<u64>,
    steps: i64,
    focus_path: Vec<u64>,
    expires: Option<Instant>,
    timer: Option<glib::SourceId>,
}

impl Wheel {
    fn reset(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        *self = Self::default();
    }

    fn add(&mut self, workspace: u64, steps: i64) {
        if self.workspace != Some(workspace) {
            self.reset();
            self.workspace = Some(workspace);
        }
        self.steps = self.steps.saturating_add(steps);
    }

    fn target(&mut self, state: &State, output: &str, now: Instant) -> Option<u64> {
        let steps = std::mem::take(&mut self.steps);
        let workspace = state
            .active_on(output)
            .filter(|workspace| Some(workspace.id) == self.workspace)?;
        let windows = state.windows_for(workspace.id);
        if windows.len() < 2 {
            self.reset();
            return None;
        }
        let current = windows
            .iter()
            .position(|window| workspace.active_window_id == Some(window.id))
            .or_else(|| windows.iter().position(|window| window.is_focused))
            .unwrap_or(0);
        let active = windows[current].id;
        let from = if self.expires.is_some_and(|expiry| now < expiry)
            && let Some(confirmed) = self.focus_path.iter().rposition(|id| *id == active)
            && let Some(target) = self.focus_path.last()
            && let Some(index) = windows.iter().position(|window| window.id == *target)
        {
            self.focus_path.drain(..confirmed);
            index
        } else {
            self.focus_path.clear();
            self.focus_path.push(active);
            current
        };
        let offset = steps.rem_euclid(windows.len() as i64) as usize;
        if offset == 0 {
            return None;
        }
        let target = windows[(from + offset) % windows.len()].id;
        self.focus_path.push(target);
        self.expires = Some(now + Duration::from_millis(250));
        Some(target)
    }
}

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
    let wheel = Rc::new(RefCell::new(Wheel::default()));
    let pending = wheel.clone();
    content.connect_unmap(move |_| pending.borrow_mut().reset());
    let click = gtk::GestureClick::new();
    click.set_button(0);
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    let pending = wheel.clone();
    click.connect_pressed(move |_, _, _, _| pending.borrow_mut().reset());
    content.add_controller(click);
    let scroll = gtk::EventControllerScroll::new(
        gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
    );
    scroll.connect_scroll(move |_, _, dy| {
        let Some(workspace) = model
            .borrow()
            .active_on(&output)
            .map(|workspace| workspace.id)
        else {
            return glib::Propagation::Proceed;
        };
        let steps = dy as i64;
        if steps == 0 {
            return glib::Propagation::Proceed;
        }
        let mut pending = wheel.borrow_mut();
        pending.add(workspace, steps);
        if pending.timer.is_none() {
            let model = model.clone();
            let output = output.clone();
            let wheel = wheel.clone();
            pending.timer = Some(glib::timeout_add_local_once(
                Duration::from_millis(12),
                move || {
                    let mut wheel = wheel.borrow_mut();
                    wheel.timer = None;
                    if let Some(id) = wheel.target(&model.borrow(), &output, Instant::now()) {
                        ipc::action(json!({"FocusWindow":{"id":id}}));
                    }
                },
            ));
        }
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
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        click.connect_pressed(move |gesture, presses, _, _| {
            match mouse_button {
                1 if presses == 2 => ipc::actions(vec![
                    json!({"FocusWindow":{"id":id}}),
                    json!({"MaximizeColumn":{}}),
                    json!({"CenterWindow":{"id":id}}),
                ]),
                1 => return,
                _ => ipc::action(json!({"CloseWindow":{"id":id}})),
            }
            gesture.set_state(gtk::EventSequenceState::Claimed);
        });
        button.add_controller(click);
    }
    let long = gtk::GestureLongPress::new();
    long.set_propagation_phase(gtk::PropagationPhase::Capture);
    long.connect_pressed(move |gesture, _, _| {
        gesture.set_state(gtk::EventSequenceState::Claimed);
        ipc::action(json!({"CloseWindow":{"id":id}}));
    });
    button.add_controller(long);
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_batches_steps_and_tracks_unconfirmed_focus() {
        let mut state = State::default();
        state
            .apply(json!({"WorkspacesChanged":{"workspaces":[
                {"id":7,"idx":1,"output":"DP-1","is_active":true,"active_window_id":1}
            ]}}))
            .unwrap();
        state
            .apply(json!({"WindowsChanged":{"windows":[
                {"id":1,"workspace_id":7},{"id":2,"workspace_id":7},
                {"id":3,"workspace_id":7},{"id":4,"workspace_id":7}
            ]}}))
            .unwrap();
        let now = Instant::now();
        let mut wheel = Wheel::default();
        wheel.add(7, 1);
        wheel.add(7, -1);
        assert_eq!(wheel.target(&state, "DP-1", now), None);
        wheel.add(7, 2);
        assert_eq!(wheel.target(&state, "DP-1", now), Some(3));
        wheel.add(7, 1);
        assert_eq!(wheel.target(&state, "DP-1", now), Some(4));
        state.workspaces.get_mut(&7).unwrap().active_window_id = Some(3);
        wheel.add(7, -1);
        assert_eq!(wheel.target(&state, "DP-1", now), Some(3));
        state.workspaces.get_mut(&7).unwrap().active_window_id = Some(2);
        wheel.add(7, -1);
        assert_eq!(wheel.target(&state, "DP-1", now), Some(1));
        wheel.add(7, 1);
        assert_eq!(
            wheel.target(&state, "DP-1", now + Duration::from_secs(1)),
            Some(3)
        );
        wheel.add(8, 1);
        assert_eq!(wheel.target(&state, "DP-1", now), None);
    }
}
