use super::{Revisions, apply_theme, session_icon_theme};
use astal_shell::{
    config::{Config, ConfigWatcher, WeatherSettings},
    ipc::Message,
    model::State,
    system::{Metrics, Update, Volume},
    weather::WeatherDisplay,
};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub(super) fn drain_ipc(
    ipc: &mpsc::Receiver<Message>,
    state: &mut State,
    overview_since: &mut Option<Instant>,
) {
    for message in ipc.try_iter().take(1000) {
        match message {
            Message::Connection(connected) => {
                state.revision = state.revision.wrapping_add(1);
                state.connected = connected;
                if !connected {
                    state.overview_open = false;
                    *overview_since = None;
                    state.workspaces.clear();
                    state.windows.clear();
                    state.outputs.clear();
                }
            }
            Message::Outputs(outputs) => {
                state.outputs = outputs;
                state.output_revision = state.output_revision.wrapping_add(1);
            }
            Message::Event(event) => {
                let was_open = state.overview_open;
                if let Err(error) = state.apply(event) {
                    eprintln!("Niri event: {error}");
                }
                if state.overview_open != was_open {
                    *overview_since = state.overview_open.then(Instant::now);
                }
            }
        }
    }
}

pub(super) struct LiveConfig {
    pub current: Config,
    updates: mpsc::Receiver<Result<Config, String>>,
    last_error: String,
    inherited_icon_theme: String,
    provider: gtk::CssProvider,
    weather: mpsc::Sender<WeatherSettings>,
}

impl LiveConfig {
    pub fn start(
        provider: gtk::CssProvider,
        inherited_icon_theme: String,
        weather: mpsc::Sender<WeatherSettings>,
    ) -> Result<Self, String> {
        let mut watcher = ConfigWatcher::default();
        let current = watcher.load()?;
        apply_theme(&provider, &current, None);
        let _ = weather.send(current.settings.weather.clone());
        let (send, updates) = mpsc::sync_channel(1);
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_secs(1));
                if watcher.changed() && send.send(watcher.load()).is_err() {
                    return;
                }
            }
        });
        Ok(Self {
            current,
            updates,
            last_error: String::new(),
            inherited_icon_theme,
            provider,
            weather,
        })
    }

    pub fn drain(&mut self, revisions: &mut Revisions, system: &mut SystemData) {
        for result in self.updates.try_iter() {
            let next = match result {
                Ok(next) => {
                    self.last_error.clear();
                    next
                }
                Err(error) => {
                    if error != self.last_error {
                        eprintln!("Keeping previous configuration: {error}");
                        self.last_error = error;
                    }
                    continue;
                }
            };
            let old = &self.current;
            if next.theme != old.theme {
                let reset =
                    (old.icon_theme().is_some() && next.icon_theme().is_none()).then(|| {
                        session_icon_theme().unwrap_or_else(|| self.inherited_icon_theme.clone())
                    });
                apply_theme(&self.provider, &next, reset.as_deref());
                revisions.theme = revisions.theme.wrapping_add(1);
                if old.icon_theme() != next.icon_theme() {
                    revisions.icons = revisions.icons.wrapping_add(1);
                }
            }
            if old.quick_settings != next.quick_settings {
                revisions.actions = revisions.actions.wrapping_add(1);
            }
            if old.overview_zoom != next.overview_zoom
                || old.settings.clearance != next.settings.clearance
            {
                revisions.layout = revisions.layout.wrapping_add(1);
            }
            if old.settings.weather != next.settings.weather {
                system.weather = None;
                revisions.weather = revisions.weather.wrapping_add(1);
                let _ = self.weather.send(next.settings.weather.clone());
            }
            self.current = next;
        }
    }
}

#[derive(Default)]
pub(super) struct SystemData {
    pub metrics: Metrics,
    pub weather: Option<WeatherDisplay>,
    last_volume: Option<Volume>,
    last_brightness: Option<f64>,
}

#[derive(Default)]
pub(super) struct OsdEvents {
    pub volume: Option<Volume>,
    pub brightness: Option<f64>,
}

impl SystemData {
    pub fn drain(
        &mut self,
        updates: impl Iterator<Item = Update>,
        revisions: &mut Revisions,
    ) -> OsdEvents {
        let mut events = OsdEvents::default();
        for update in updates {
            match update {
                Update::Metrics(next) => {
                    self.metrics = next;
                    revisions.metrics = revisions.metrics.wrapping_add(1);
                }
                Update::Volume(next) => {
                    if self.last_volume.is_some() {
                        events.volume = Some(next.clone());
                    }
                    self.last_volume = Some(next);
                }
                Update::Brightness(next) => {
                    if self.last_brightness.replace(next).is_some() {
                        events.brightness = Some(next);
                    }
                }
                Update::Weather(display) => {
                    if self.weather.as_ref() != Some(&display) {
                        self.weather = Some(display);
                        revisions.weather = revisions.weather.wrapping_add(1);
                    }
                }
            }
        }
        events
    }
}
