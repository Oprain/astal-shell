mod actions;
mod bars;
mod buttons;
mod diagnostics;
mod dock;
mod layout;
mod osd;
mod updates;

use crate::{
    icons::AppIcons,
    media,
    meter::Meter,
    tray::{self, Tray},
    workspaces::WorkspaceIndicator,
};
use astal_shell::{
    config::Config,
    geometry::Placement,
    ipc,
    model::{LogicalOutput, State},
    system::{self, Metrics},
    weather::WeatherDisplay,
};
use buttons::Buttons;
use gtk::{gdk, gio, glib, prelude::*};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use osd::Osd;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use updates::{LiveConfig, SystemData};

struct Bars {
    monitor: gdk::Monitor,
    top: gtk::ApplicationWindow,
    top_content: gtk::CenterBox,
    left: gtk::ApplicationWindow,
    bottom: gtk::ApplicationWindow,
    bottom_content: gtk::ScrolledWindow,
    workspaces: gtk::Box,
    workspace_indicator: WorkspaceIndicator,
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
    tray: u64,
    metrics: u64,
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
    let mut live = match LiveConfig::start(provider, inherited_icon_theme, weather_settings_tx) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("Configuration: {error}");
            app.quit();
            return false;
        }
    };
    let monitors = display.monitors();
    let monitors_changed = Rc::new(Cell::new(true));
    let changed = monitors_changed.clone();
    monitors.connect_items_changed(move |_, _, _, _| changed.set(true));
    let debug = std::env::var_os("ASTAL_SHELL_DEBUG_LAYOUT").is_some();
    let model = Rc::new(RefCell::new(State::default()));
    let (ipc, refresh_outputs) = ipc::start();
    let system = system::start();
    let (weather_tx, weather_rx) = mpsc::channel();
    system::start_weather(weather_tx, weather_settings_rx);
    let (media, media_monitor) = media::start();
    let mut media_textures = media::Textures::default();
    let tray = match Tray::new() {
        Ok(tray) => Some(tray),
        Err(error) => {
            eprintln!("Tray unavailable: {error}");
            None
        }
    };
    let mut icons = AppIcons::new();
    let icon_dirty = Rc::new(Cell::new(false));
    let changed = icon_dirty.clone();
    gio::AppInfoMonitor::get().connect_changed(move |_| changed.set(true));
    let mut bars = BTreeMap::new();
    let mut last_tray = Instant::now();
    let mut players = Vec::new();
    let mut data = SystemData::default();
    let mut revisions = Revisions::default();
    let mut overview_since = None;
    let mut clock_second = None;
    let mut clock = String::new();
    glib::timeout_add_local(Duration::from_millis(50), move || {
        let _hold = &hold;
        updates::drain_ipc(&ipc, &mut model.borrow_mut(), &mut overview_since);
        let events = data.drain(
            system.try_iter().chain(weather_rx.try_iter()),
            &mut revisions,
        );
        live.drain(&mut revisions, &mut data);
        let config = &live.current;
        if icon_dirty.replace(false) {
            icons.refresh();
            revisions.icons = revisions.icons.wrapping_add(1);
        }
        if (monitors_changed.replace(false) || bars.len() != monitors.n_items() as usize)
            && bars::reconcile(&app, &monitors, &model, &mut bars)
        {
            let _ = refresh_outputs.send(());
        }
        if let Some(next) = media.try_iter().last() {
            players = next;
            revisions.media = revisions.media.wrapping_add(1);
            media_textures.retain(&players);
        }
        if let Some(tray) = &tray {
            if last_tray.elapsed() >= Duration::from_secs(30) {
                tray.refresh();
                last_tray = Instant::now();
            }
            revisions.tray = tray.revision();
        }
        let state = model.borrow();
        revisions.model = state.revision;
        let focused_output = if events.volume.is_some() || events.brightness.is_some() {
            state
                .workspaces
                .values()
                .find(|workspace| workspace.is_focused)
                .and_then(|workspace| workspace.output.as_deref())
        } else {
            None
        };
        let shown = state.connected
            && state.overview_open
            && overview_since.is_some_and(|since| {
                since.elapsed() >= Duration::from_millis(config.settings.reveal_delay_ms)
            });
        if shown {
            let second = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|time| time.as_secs());
            if clock_second != second || clock.is_empty() {
                clock = glib::DateTime::now_local()
                    .ok()
                    .and_then(|date| date.format("%a %d %b\n%H:%M:%S").ok())
                    .unwrap_or_default()
                    .to_string();
                clock_second = second;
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
            volume_event: events.volume.as_ref(),
            brightness_event: events.brightness,
            metrics: &data.metrics,
            clock: &clock,
            focused_output,
            refresh: &refresh_outputs,
            debug,
            shown,
            revisions,
            icons: &icons,
        };
        let mut scale = 1;
        for (name, bar) in &mut bars {
            bar.render_frame(name, &frame, &mut media_textures);
            scale = scale.max(bar.last_geometry.2);
        }
        media_monitor.set_size(scale.clamp(1, 8) * 36);
        glib::ControlFlow::Continue
    });
    true
}
