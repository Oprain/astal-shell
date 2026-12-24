use super::{Frame, layer_window};
use crate::icons::AppIcons;
use astal_notifd::{
    dbus::image_cache_dir,
    protocol::{
        IMAGE_EXTENSION, NotificationAction, NotificationRecord, RawImageHeader, decode_rgba_cache,
    },
};
use astal_shell::config::NotificationPosition;
use futures_channel::mpsc::UnboundedSender;
use gtk::{gdk, glib, pango::EllipsizeMode, prelude::*};
use gtk4_layer_shell::{Edge, KeyboardMode, LayerShell};
use std::cell::Cell;

use super::updates::Event;

type RenderKey = (u64, u64, NotificationPosition, bool, bool, bool);

pub(super) struct View {
    bell: gtk::Button,
    bell_icon: gtk::Image,
    badge: gtk::Label,
    popup: gtk::ApplicationWindow,
    popup_content: gtk::Box,
    center: gtk::ApplicationWindow,
    center_list: gtk::Box,
    dnd_toggle: gtk::Button,
    output: String,
    position: NotificationPosition,
    last_key: Cell<Option<RenderKey>>,
    bell_dnd: Cell<bool>,
}

impl View {
    pub(super) fn new(
        app: &gtk::Application,
        monitor: &gdk::Monitor,
        output: &str,
        notify: UnboundedSender<Event>,
    ) -> Self {
        let position = NotificationPosition::TopRight;
        let bell = gtk::Button::new();
        bell.add_css_class("notification-bell");
        bell.set_tooltip_text(Some("Notifications"));
        let bell_icon = gtk::Image::new();
        bell_icon.set_icon_name(Some("preferences-system-notifications-symbolic"));
        bell_icon.set_pixel_size(18);
        let badge = gtk::Label::new(None);
        badge.add_css_class("notification-badge");
        badge.set_halign(gtk::Align::End);
        badge.set_valign(gtk::Align::Start);
        badge.set_visible(false);
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&bell_icon));
        overlay.add_overlay(&badge);
        bell.set_child(Some(&overlay));

        let popup = layer_window(app, monitor, "notifications", &anchors(position));
        popup.set_keyboard_mode(KeyboardMode::None);
        popup.set_margin(Edge::Top, 16);
        popup.set_margin(Edge::Right, 16);
        let popup_content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        popup_content.add_css_class("notification-stack");
        popup_content.set_size_request(340, -1);
        popup_content.set_halign(gtk::Align::End);
        popup_content.set_valign(gtk::Align::Start);
        popup.set_child(Some(&popup_content));
        popup.set_visible(false);

        let center = layer_window(
            app,
            monitor,
            "notification-center",
            &[Edge::Top, horizontal_edge(position)],
        );
        center.set_keyboard_mode(KeyboardMode::OnDemand);
        center.set_margin(Edge::Right, 16);
        center.set_margin(Edge::Left, 16);
        center.set_margin(Edge::Top, 16);
        center.set_margin(Edge::Bottom, 16);
        let center_content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        center_content.add_css_class("panel");
        center_content.add_css_class("notification-center");
        center_content.set_size_request(380, -1);
        center_content.set_halign(gtk::Align::End);
        center_content.set_valign(gtk::Align::Start);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.add_css_class("notification-center-header");
        let title = gtk::Label::new(Some("Notifications"));
        title.set_xalign(0.);
        title.set_hexpand(true);
        let dnd_toggle = gtk::Button::new();
        dnd_toggle.add_css_class("notification-bell");
        dnd_toggle.set_tooltip_text(Some("Do Not Disturb"));
        let dnd_icon = gtk::Image::new();
        dnd_icon.set_icon_name(Some("notification-disabled-symbolic"));
        dnd_icon.set_pixel_size(16);
        dnd_toggle.set_child(Some(&dnd_icon));
        let clear = gtk::Button::from_icon_name("edit-clear-all-symbolic");
        clear.set_tooltip_text(Some("Clear all"));
        header.append(&title);
        header.append(&dnd_toggle);
        header.append(&clear);
        let list = gtk::ScrolledWindow::new();
        list.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        list.set_propagate_natural_height(true);
        let center_list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        list.set_child(Some(&center_list));
        center_content.append(&header);
        center_content.append(&list);
        center.set_child(Some(&center_content));
        center.set_visible(false);

        let notify_toggle = notify.clone();
        let toggle_output = output.to_owned();
        bell.connect_clicked(move |_| {
            let _ = notify_toggle.unbounded_send(Event::NotificationsToggleCenter(Some(
                toggle_output.clone(),
            )));
        });
        let notify_dnd = notify.clone();
        dnd_toggle.connect_clicked(move |_| {
            let _ = notify_dnd.unbounded_send(Event::NotificationsToggleDnd);
        });
        let bell_dnd_click = gtk::GestureClick::new();
        bell_dnd_click.set_button(0);
        let notify_bell_dnd = notify.clone();
        bell_dnd_click.connect_pressed(move |gesture, _, _, _| {
            if matches!(
                gesture.current_button(),
                gdk::BUTTON_SECONDARY | gdk::BUTTON_MIDDLE
            ) {
                let _ = notify_bell_dnd.unbounded_send(Event::NotificationsToggleDnd);
            }
        });
        bell.add_controller(bell_dnd_click);
        let notify_clear = notify.clone();
        clear.connect_clicked(move |_| {
            let _ = notify_clear.unbounded_send(Event::NotificationsClear);
        });
        let key = gtk::EventControllerKey::new();
        let notify_close = notify;
        key.connect_key_pressed(move |_, pressed, _, _| {
            if pressed == gdk::Key::Escape {
                let _ = notify_close.unbounded_send(Event::NotificationsCloseCenter);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        center.add_controller(key);

        Self {
            bell,
            bell_icon,
            badge,
            popup,
            popup_content,
            center,
            center_list,
            dnd_toggle,
            output: output.to_owned(),
            position,
            last_key: Cell::new(None),
            bell_dnd: Cell::new(false),
        }
    }

    pub(super) fn bell(&self) -> &gtk::Button {
        &self.bell
    }

    pub(super) fn close(&self) {
        self.popup.close();
        self.center.close();
    }

    pub(super) fn render(&mut self, _name: &str, _monitor: &gdk::Monitor, frame: &Frame) -> bool {
        let settings = &frame.config.settings.notifications;
        let connected = frame.notifd_connected;
        let snapshot = frame.notifd_snapshot;
        let popup_visible = connected
            && settings.enable
            && frame.notif_popup_output == Some(self.output.as_str())
            && snapshot.notifications.iter().any(|record| record.popped_up)
            && (!frame.state.overview_open || settings.show_in_overview)
            && frame.notif_center_output != Some(self.output.as_str());
        let center_visible =
            settings.enable && connected && frame.notif_center_output == Some(self.output.as_str());

        let bell_visible = settings.enable && connected;
        let badge_text = if snapshot.notifications.is_empty() {
            None
        } else if snapshot.notifications.len() > 99 {
            Some("99+".to_owned())
        } else {
            Some(snapshot.notifications.len().to_string())
        };
        let dnd = snapshot.dnd;
        let changed_bell = self.bell.is_visible() != bell_visible
            || self.badge.text() != badge_text.clone().unwrap_or_default()
            || self.bell_dnd.get() != dnd;
        self.bell.set_visible(bell_visible);
        self.badge.set_visible(badge_text.is_some());
        if let Some(text) = badge_text {
            self.badge.set_label(&text);
        }
        if dnd {
            self.bell.add_css_class("dnd");
            self.bell_icon
                .set_icon_name(Some("notifications-disabled-symbolic"));
        } else {
            self.bell.remove_css_class("dnd");
            self.bell_icon
                .set_icon_name(Some("preferences-system-notifications-symbolic"));
        }
        let tooltip = format!(
            "Notifications ({}){}",
            snapshot.notifications.len(),
            if dnd { " \u{2014} Do Not Disturb" } else { "" }
        );
        self.bell.set_tooltip_text(Some(&tooltip));
        self.bell_dnd.set(dnd);

        if self.position != settings.position {
            self.position = settings.position;
            for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
                self.popup.set_anchor(edge, false);
            }
            for edge in anchors(self.position) {
                self.popup.set_anchor(edge, true);
            }
            for edge in [Edge::Left, Edge::Right] {
                self.center.set_anchor(edge, false);
            }
            self.center.set_anchor(horizontal_edge(self.position), true);
            self.popup.set_margin(Edge::Left, 16);
            self.popup.set_margin(Edge::Right, 16);
            self.popup.set_margin(Edge::Top, 16);
            self.popup.set_margin(Edge::Bottom, 16);
            self.popup_content
                .set_halign(horizontal_align(self.position));
            self.popup_content.set_valign(vertical_align(self.position));
        }

        let key = (
            frame.revisions.notifications,
            frame.revisions.icons,
            settings.position,
            connected,
            popup_visible,
            center_visible,
        );
        if self.last_key.get() != Some(key) {
            self.last_key.set(Some(key));
            self.popup_content
                .set_size_request(settings.popup_width, -1);
            self.rebuild(frame);
        }

        self.popup.set_visible(popup_visible);
        let center_was_visible = self.center.is_visible();
        self.center.set_visible(center_visible);
        if center_visible && !center_was_visible {
            self.center.present();
        }
        changed_bell
    }

    fn rebuild(&mut self, frame: &Frame) {
        while let Some(child) = self.popup_content.first_child() {
            self.popup_content.remove(&child);
        }
        let max_popups = frame.config.settings.notifications.max_popups;
        for record in frame
            .notifd_snapshot
            .notifications
            .iter()
            .filter(|record| record.popped_up)
            .take(max_popups)
        {
            let card = toast_card(record, frame);
            self.popup_content.append(&card);
        }

        while let Some(child) = self.center_list.first_child() {
            self.center_list.remove(&child);
        }
        if frame.notifd_snapshot.notifications.is_empty() {
            let empty = gtk::Label::new(Some("No notifications"));
            empty.add_css_class("notification-empty");
            self.center_list.append(&empty);
        } else {
            for record in &frame.notifd_snapshot.notifications {
                self.center_list.append(&center_item(record, frame));
            }
        }
        if frame.notifd_snapshot.dnd {
            self.dnd_toggle.add_css_class("dnd");
        } else {
            self.dnd_toggle.remove_css_class("dnd");
        }
    }
}

fn anchors(position: NotificationPosition) -> Vec<Edge> {
    match position {
        NotificationPosition::TopRight => vec![Edge::Top, Edge::Right],
        NotificationPosition::TopLeft => vec![Edge::Top, Edge::Left],
        NotificationPosition::BottomRight => vec![Edge::Bottom, Edge::Right],
        NotificationPosition::BottomLeft => vec![Edge::Bottom, Edge::Left],
    }
}

fn horizontal_edge(position: NotificationPosition) -> Edge {
    match position {
        NotificationPosition::TopRight | NotificationPosition::BottomRight => Edge::Right,
        NotificationPosition::TopLeft | NotificationPosition::BottomLeft => Edge::Left,
    }
}

fn horizontal_align(position: NotificationPosition) -> gtk::Align {
    match position {
        NotificationPosition::TopRight | NotificationPosition::BottomRight => gtk::Align::End,
        NotificationPosition::TopLeft | NotificationPosition::BottomLeft => gtk::Align::Start,
    }
}

fn vertical_align(position: NotificationPosition) -> gtk::Align {
    match position {
        NotificationPosition::TopRight | NotificationPosition::TopLeft => gtk::Align::Start,
        NotificationPosition::BottomRight | NotificationPosition::BottomLeft => gtk::Align::End,
    }
}

fn record_icon(record: &NotificationRecord, icons: &AppIcons) -> gtk::Image {
    if let Some(path) = record.image_path.as_deref() {
        let cached = std::path::Path::new(path);
        let is_cache_file = path.ends_with(&format!(".{IMAGE_EXTENSION}"));
        let max_len = RawImageHeader::LEN as u64 + 1024 * 1024 * 4;
        if is_cache_file
            && cached.parent() == Some(image_cache_dir().as_path())
            && std::fs::metadata(cached).is_ok_and(|meta| meta.is_file() && meta.len() <= max_len)
            && let Ok(bytes) = std::fs::read(cached)
            && let Some((width, height, rgba)) = decode_rgba_cache(&bytes)
        {
            let image = gtk::Image::new();
            let owned: Vec<u8> = rgba.to_vec();
            let texture = gdk::MemoryTexture::new(
                width as i32,
                height as i32,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(owned),
                width as usize * 4,
            );
            image.set_paintable(Some(&texture));
            image.set_pixel_size(32);
            return image;
        }
        let file = if path.starts_with("file://") {
            glib::filename_from_uri(path).ok().map(|(file, _)| file)
        } else {
            Some(std::path::PathBuf::from(path))
        };
        if !is_cache_file
            && let Some(file) = file
            && file.is_file()
        {
            let image = gtk::Image::new();
            image.set_from_file(Some(&file));
            image.set_pixel_size(32);
            return image;
        }
        if is_cache_file {
            let fallback = gtk::Image::new();
            fallback.set_icon_name(Some("dialog-information-symbolic"));
            fallback.set_pixel_size(32);
            return fallback;
        }
        return icons.image(path, 32);
    }
    let name = if record.app_icon.is_empty() {
        record.app_name.as_str()
    } else {
        record.app_icon.as_str()
    };
    let image = icons.image(name, 32);
    if image
        .icon_name()
        .is_some_and(|icon| icon == "application-x-executable")
    {
        let fallback = gtk::Image::new();
        fallback.set_icon_name(Some("dialog-information-symbolic"));
        fallback.set_pixel_size(32);
        return fallback;
    }
    image
}

fn time_label(record: &NotificationRecord) -> gtk::Label {
    let text = glib::DateTime::from_unix_local(record.created_at_unix_ms as i64 / 1000)
        .map(|time| time.format("%H:%M").unwrap_or_default().to_string())
        .unwrap_or_default();
    let label = gtk::Label::new(Some(&text));
    label.add_css_class("notification-time");
    label.set_xalign(1.);
    label
}

fn action_row(record: &NotificationRecord, frame: &Frame) -> Option<gtk::Box> {
    let actions: Vec<&NotificationAction> = record
        .actions
        .iter()
        .filter(|action| !action.label.is_empty())
        .collect();
    if actions.is_empty() {
        return None;
    }
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.add_css_class("notification-actions");
    for action in actions {
        let button = gtk::Button::with_label(&action.label);
        let client = frame.notifd_client.clone();
        let id = record.id;
        let key = action.key.clone();
        button.connect_clicked(move |_| {
            if let Some(client) = &client {
                client.invoke_action(id, &key);
            }
        });
        row.append(&button);
    }
    Some(row)
}

fn toast_card(record: &NotificationRecord, frame: &Frame) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    card.add_css_class("panel");
    card.add_css_class("notification-card");
    card.add_css_class(urgency_class(record));
    let icon = record_icon(record, frame.icons);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
    content.set_hexpand(true);
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let app = gtk::Label::new(Some(&record.app_name));
    app.add_css_class("notification-app");
    app.set_xalign(0.);
    let time = time_label(record);
    header.append(&app);
    header.append(&time);
    content.append(&header);
    let summary = gtk::Label::new(Some(&record.summary));
    summary.add_css_class("notification-summary");
    summary.set_xalign(0.);
    summary.set_wrap(true);
    content.append(&summary);
    if !record.body.is_empty() {
        let body = gtk::Label::new(Some(&record.body));
        body.add_css_class("notification-body");
        body.set_xalign(0.);
        body.set_wrap(true);
        body.set_lines(4);
        body.set_ellipsize(EllipsizeMode::End);
        content.append(&body);
    }
    if let Some(actions) = action_row(record, frame) {
        content.append(&actions);
    }
    let client = frame.notifd_client.clone();
    let id = record.id;
    let has_default = record.actions.iter().any(|action| action.key == "default");
    let activate = gtk::GestureClick::new();
    activate.set_button(gdk::BUTTON_PRIMARY);
    activate.connect_released(move |_, _, _, _| {
        if let Some(client) = &client {
            if has_default {
                client.invoke_action(id, "default");
            } else {
                client.expire_popup(id);
            }
        }
    });
    content.add_controller(activate);
    let close = gtk::Button::from_icon_name("window-close-symbolic");
    close.add_css_class("notification-close");
    let client = frame.notifd_client.clone();
    let id = record.id;
    close.connect_clicked(move |_| {
        if let Some(client) = &client {
            client.expire_popup(id);
        }
    });
    card.append(&icon);
    card.append(&content);
    card.append(&close);
    let client = frame.notifd_client.clone();
    let gesture = gtk::GestureClick::new();
    gesture.set_button(gtk::gdk::BUTTON_SECONDARY);
    gesture.connect_pressed(move |_, _, _, _| {
        if let Some(client) = &client {
            client.dismiss(id);
        }
    });
    card.add_controller(gesture);
    card
}

fn center_item(record: &NotificationRecord, frame: &Frame) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    card.add_css_class("panel");
    card.add_css_class("notification-card");
    card.add_css_class(urgency_class(record));
    let icon = record_icon(record, frame.icons);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
    content.set_hexpand(true);
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let app = gtk::Label::new(Some(&record.app_name));
    app.add_css_class("notification-app");
    app.set_xalign(0.);
    let time = time_label(record);
    header.append(&app);
    header.append(&time);
    content.append(&header);
    let summary = gtk::Label::new(Some(&record.summary));
    summary.add_css_class("notification-summary");
    summary.set_xalign(0.);
    summary.set_wrap(true);
    content.append(&summary);
    if !record.body.is_empty() {
        let body = gtk::Label::new(Some(&record.body));
        body.add_css_class("notification-body");
        body.set_xalign(0.);
        body.set_wrap(true);
        body.set_lines(4);
        body.set_ellipsize(EllipsizeMode::End);
        content.append(&body);
    }
    if let Some(actions) = action_row(record, frame) {
        content.append(&actions);
    }
    let close = gtk::Button::from_icon_name("window-close-symbolic");
    close.add_css_class("notification-close");
    let client = frame.notifd_client.clone();
    let id = record.id;
    close.connect_clicked(move |_| {
        if let Some(client) = &client {
            client.dismiss(id);
        }
    });
    card.append(&icon);
    card.append(&content);
    card.append(&close);
    card
}

fn urgency_class(record: &NotificationRecord) -> &'static str {
    use astal_notifd::protocol::Urgency;
    match record.urgency {
        Urgency::Low => "urgency-low",
        Urgency::Critical => "urgency-critical",
        Urgency::Normal => "urgency-normal",
    }
}
