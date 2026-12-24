mod actions;
mod bars;
mod buttons;
mod diagnostics;
mod dock;
mod layout;
mod notifications;
mod osd;
mod updates;
mod volume;

use crate::{
    icons::AppIcons,
    media,
    meter::Meter,
    notifications::{NotifdClient, NotifdEvent},
    tray::{self, Tray},
    workspaces::WorkspaceIndicator,
};
use astal_notifd::protocol::NotifdSnapshot;
use astal_shell::{
    config::Config,
    geometry::Placement,
    ipc,
    model::{LogicalOutput, State},
    system::{self, Metrics},
    weather::WeatherDisplay,
};
use buttons::Buttons;
use futures_channel::mpsc::unbounded;
use futures_util::{StreamExt, stream::select_all};
use gtk::{gdk, gio, glib, prelude::*};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use osd::Osd;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use updates::{Event, LiveConfig, OsdEvents, SystemData};

struct Bars {
    monitor: gdk::Monitor,
    top: gtk::ApplicationWindow,
    top_content: gtk::CenterBox,
    left: gtk::ApplicationWindow,
    bottom: gtk::ApplicationWindow,
    bottom_content: gtk::ScrolledWindow,
    workspaces: gtk::Box,
    workspace_indicator: Rc<WorkspaceIndicator>,
    workspace_buttons: Buttons,
    active_workspace: Option<u64>,
    dock: gtk::Box,
    dock_buttons: Buttons,
    clock: gtk::Label,
    weather: gtk::Button,
    network: gtk::Label,
    metrics: gtk::Box,
    meters: BTreeMap<&'static str, Meter>,
    media: gtk::Box,
    media_view: media::View,
    tray: gtk::Box,
    tray_view: tray::View,
    actions: gtk::Box,
    volume_control: volume::VolumeControl,
    notification_view: notifications::View,
    volume: Osd,
    brightness: Osd,
    debug_layout: serde_json::Value,
    last_geometry: (i32, i32, i32, Option<LogicalOutput>),
    waiting_for_outputs: Option<u64>,
    panel_dirty: bool,
    margins: Option<(Placement, i32)>,
    shown: bool,
    rendered: Option<Revisions>,
}

#[derive(Default, Clone, Copy)]
struct Revisions {
    actions: u64,
    theme: u64,
    layout: u64,
    icons: u64,
    media: u64,
    notifications: u64,
    tray: u64,
    metrics: u64,
    volume: u64,
    weather: u64,
    model: u64,
}

struct Frame<'a> {
    app: &'a gtk::Application,
    config: &'a Config,
    state: &'a State,
    tray: Option<&'a Tray>,
    players: &'a [media::Player],
    weather: Option<&'a WeatherDisplay>,
    volume: Option<&'a system::Volume>,
    volume_event: Option<&'a system::Volume>,
    brightness_event: Option<f64>,
    metrics: &'a Metrics,
    clock: &'a str,
    focused_output: Option<&'a str>,
    refresh: &'a mpsc::Sender<()>,
    debug: bool,
    shown: bool,
    revisions: Revisions,
    icons: &'a AppIcons,
    notifd_client: Option<Rc<NotifdClient>>,
    notifd_connected: bool,
    notifd_snapshot: &'a NotifdSnapshot,
    notif_center_output: Option<&'a str>,
    notif_popup_output: Option<&'a str>,
}

fn layer_window(
    app: &gtk::Application,
    monitor: &gdk::Monitor,
    kind: &str,
    edges: &[Edge],
) -> gtk::ApplicationWindow {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .decorated(false)
        .resizable(true)
        .build();
    window.add_css_class("astal-shell");
    window.init_layer_shell();
    window.set_namespace(Some(&format!("astal-shell-{kind}")));
    window.set_layer(Layer::Overlay);
    window.set_monitor(Some(monitor));
    window.set_exclusive_zone(-1);
    window.set_keyboard_mode(KeyboardMode::None);
    for edge in edges {
        window.set_anchor(*edge, true);
    }
    window
}

fn apply_theme(provider: &gtk::CssProvider, config: &Config, reset_icon: Option<&str>) {
    provider.load_from_string(&config.css());
    if let Some(icon) = config.icon_theme().or(reset_icon)
        && let Some(settings) = gtk::Settings::default()
    {
        settings.set_gtk_icon_theme_name(Some(icon));
    }
}

fn session_icon_theme() -> Option<String> {
    let ini = glib::KeyFile::new();
    ini.load_from_file(
        astal_shell::config::config_home().join("gtk-4.0/settings.ini"),
        glib::KeyFileFlags::NONE,
    )
    .ok()?;
    ini.string("Settings", "gtk-icon-theme-name")
        .ok()
        .map(|name| name.to_string())
}

pub fn start(app: &gtk::Application) -> bool {
    let app = app.clone();
    let hold = app.hold();
    let display = gdk::Display::default().unwrap();
    let inherited_icon_theme = gtk::Settings::default()
        .and_then(|settings| settings.gtk_icon_theme_name())
        .unwrap_or_else(|| "Adwaita".into())
        .to_string();
    let provider = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let (weather_settings_tx, weather_settings_rx) = mpsc::channel();
    let (notify, local) = unbounded();
    let mut live = match LiveConfig::start(
        provider,
        inherited_icon_theme,
        weather_settings_tx,
        notify.clone(),
    ) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("Configuration: {error}");
            app.quit();
            return false;
        }
    };
    let monitors = display.monitors();
    updates::watch_monitors(&monitors, notify.clone());
    let debug = std::env::var_os("ASTAL_SHELL_DEBUG_LAYOUT").is_some();
    let model = Rc::new(RefCell::new(State::default()));
    let (ipc, refresh_outputs) = ipc::start();
    let (system, visibility) = system::start(weather_settings_rx);
    let mut sampling = false;
    let (media, media_monitor) = media::start();
    let mut media_textures = media::Textures::default();
    let changed = notify.clone();
    let tray = match Tray::new(move || {
        let _ = changed.unbounded_send(Event::Tray);
    }) {
        Ok(tray) => Some(tray),
        Err(error) => {
            eprintln!("Tray unavailable: {error}");
            None
        }
    };
    let mut icons = AppIcons::new();
    let icon_monitor = gio::AppInfoMonitor::get();
    let icon_notify = notify.clone();
    icon_monitor.connect_changed(move |_| {
        let _ = icon_notify.unbounded_send(Event::Icons);
    });
    let mut bars = BTreeMap::new();
    let mut last_tray = Instant::now();
    let mut players = Vec::new();
    let mut data = SystemData::default();
    let mut revisions = Revisions::default();
    let mut overview_since = None;
    let mut clock_second = None;
    let mut clock = String::new();
    let (notifd_tx, notifd_rx) = unbounded();
    let notifd_client = match NotifdClient::start(notifd_tx) {
        Ok(client) => Some(Rc::new(client)),
        Err(error) => {
            eprintln!("Notifications unavailable: {error}");
            None
        }
    };
    let mut notifd_connected = false;
    let mut notifd_snapshot = NotifdSnapshot::default();
    let mut notif_center_output: Option<String> = None;
    let events = select_all([
        local.boxed_local(),
        ipc.map(Event::Ipc).boxed_local(),
        system.map(Event::System).boxed_local(),
        media.map(Event::Players).boxed_local(),
        notifd_rx.map(Event::Notifications).boxed_local(),
    ]);
    updates::run(events, move |batch| {
        let _keep_alive = (&hold, &icon_monitor);
        let mut events = OsdEvents::default();
        let mut icon_dirty = false;
        let mut monitors_changed = false;
        let mut next_players = None;
        for event in batch {
            match event {
                Event::Ipc(message) => {
                    let was_open = model.borrow().overview_open;
                    updates::apply_ipc(
                        message,
                        &mut model.borrow_mut(),
                        &mut overview_since,
                        &refresh_outputs,
                    );
                    if was_open && !model.borrow().overview_open {
                        notif_center_output = None;
                    }
                }
                Event::System(update) => data.apply(update, &mut revisions, &mut events),
                Event::Config(result) => live.apply(*result, &mut revisions, &mut data),
                Event::Icons => icon_dirty = true,
                Event::Monitors => monitors_changed = true,
                Event::Players(next) => next_players = Some(next),
                Event::Tray => revisions.tray = revisions.tray.wrapping_add(1),
                Event::Notifications(NotifdEvent::Snapshot {
                    connected,
                    snapshot,
                }) => {
                    notifd_connected = connected;
                    notifd_snapshot = snapshot;
                    revisions.notifications = revisions.notifications.wrapping_add(1);
                    if !connected {
                        notif_center_output = None;
                    }
                }
                Event::Notifications(NotifdEvent::ToggleCenter) => {
                    if live.current.settings.notifications.enable && notifd_connected {
                        let focused = model
                            .borrow()
                            .workspaces
                            .values()
                            .find(|workspace| workspace.is_focused)
                            .and_then(|workspace| workspace.output.clone());
                        let target = focused.or_else(|| bars.keys().next().cloned());
                        notif_center_output = if notif_center_output == target {
                            None
                        } else {
                            target
                        };
                    }
                }
                Event::NotificationsToggleCenter(output) => {
                    if live.current.settings.notifications.enable && notifd_connected {
                        notif_center_output = if notif_center_output == output {
                            None
                        } else {
                            output
                        };
                    }
                }
                Event::NotificationsCloseCenter => {
                    notif_center_output = None;
                }
                Event::NotificationsToggleDnd => {
                    if let Some(client) = &notifd_client {
                        client.toggle_dnd();
                    }
                }
                Event::NotificationsClear => {
                    if let Some(client) = &notifd_client {
                        client.dismiss_all();
                    }
                }
            }
        }
        let config = &live.current;
        if icon_dirty {
            icons.refresh();
            revisions.icons = revisions.icons.wrapping_add(1);
        }
        if monitors_changed && bars::reconcile(&app, &monitors, &model, &mut bars, &notify) {
            let _ = refresh_outputs.send(());
        }
        if let Some(next) = next_players {
            players = next;
            revisions.media = revisions.media.wrapping_add(1);
            media_textures.retain(&players);
        }
        let now = Instant::now();
        let mut deadline = debug.then(|| now + Duration::from_millis(50));
        let mut schedule =
            |time| deadline = Some(deadline.map_or(time, |current| current.min(time)));
        if let Some(tray) = &tray {
            let interval = Duration::from_secs(30);
            if now >= last_tray + interval {
                tray.refresh();
                last_tray = now;
            }
            schedule(last_tray + interval);
        }
        let state = model.borrow();
        revisions.model = state.revision;
        let focused_output: Option<String> = state
            .workspaces
            .values()
            .find(|workspace| workspace.is_focused)
            .and_then(|workspace| workspace.output.as_deref())
            .map(str::to_owned);
        let popup_output = focused_output
            .clone()
            .or_else(|| bars.keys().next().cloned());
        let open = state.connected && state.overview_open;
        if sampling != open {
            sampling = open;
            let _ = visibility.send(open);
        }
        let reveal_at = overview_since
            .map(|since| since + Duration::from_millis(config.settings.reveal_delay_ms));
        let shown = open && reveal_at.is_some_and(|time| now >= time);
        if open && let Some(time) = reveal_at.filter(|time| *time > now) {
            schedule(time);
        }
        if shown {
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            schedule(now + Duration::from_nanos(1_000_000_000 - u64::from(time.subsec_nanos())));
            if clock_second != Some(time.as_secs()) || clock.is_empty() {
                clock = glib::DateTime::now_local()
                    .ok()
                    .and_then(|date| date.format("%a %d %b\n%H:%M:%S").ok())
                    .unwrap_or_default()
                    .to_string();
                clock_second = Some(time.as_secs());
            }
        }
        let frame = Frame {
            app: &app,
            config,
            state: &state,
            tray: tray.as_ref(),
            players: &players,
            weather: data
                .weather
                .as_ref()
                .filter(|_| config.settings.weather.enable),
            volume: data.volume(),
            volume_event: events.volume.as_ref(),
            brightness_event: events.brightness,
            metrics: &data.metrics,
            clock: &clock,
            focused_output: focused_output.as_deref(),
            refresh: &refresh_outputs,
            debug,
            shown,
            revisions,
            icons: &icons,
            notifd_client: notifd_client.clone(),
            notifd_connected,
            notifd_snapshot: &notifd_snapshot,
            notif_center_output: notif_center_output.as_deref(),
            notif_popup_output: popup_output.as_deref(),
        };
        let mut scale = 1;
        for (name, bar) in &mut bars {
            bar.render_frame(name, &frame, &mut media_textures);
            if let Some(time) = bar.osd_deadline() {
                schedule(time);
            }
            scale = scale.max(bar.last_geometry.2);
        }
        media_monitor.set_size(scale.clamp(1, 8) * 36);
        deadline
    });
    true
}
