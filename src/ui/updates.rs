use super::{Revisions, apply_theme, session_icon_theme};
use crate::{media::Player, notifications::NotifdEvent};
use astal_shell::{
    config::{Config, ConfigWatcher, WeatherSettings},
    ipc::Message,
    model::State,
    system::{Metrics, Update, Volume},
    weather::WeatherDisplay,
};
use futures_channel::mpsc::UnboundedSender;
use futures_util::{
    Stream, StreamExt,
    future::{Either, select},
};
use gtk::{gdk, gio, glib, prelude::*};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub(super) enum Event {
    Ipc(Message),
    System(Update),
    Players(Vec<Player>),
    Config(Box<Result<Config, String>>),
    Monitors,
    Icons,
    Tray,
    Notifications(NotifdEvent),
    NotificationsToggleCenter(Option<String>),
    NotificationsCloseCenter,
    NotificationsToggleDnd,
    NotificationsClear,
}

pub(super) fn watch_monitors(monitors: &gio::ListModel, notify: UnboundedSender<Event>) {
    let watch = move |monitors: &gio::ListModel, start, _, added| {
        for index in start..start + added {
            if let Some(monitor) = monitors.item(index).and_downcast::<gdk::Monitor>() {
                let changed = notify.clone();
                monitor.connect_notify_local(None, move |_, property| {
                    if matches!(
                        property.name(),
                        "geometry" | "scale-factor" | "scale" | "connector"
                    ) {
                        let _ = changed.unbounded_send(Event::Monitors);
                    }
                });
            }
        }
        let _ = notify.unbounded_send(Event::Monitors);
    };
    watch(monitors, 0, 0, monitors.n_items());
    monitors.connect_items_changed(watch);
}

pub(super) fn run(
    events: impl Stream<Item = Event> + Unpin + 'static,
    mut render: impl FnMut(Vec<Event>) -> Option<Instant> + 'static,
) {
    const BATCH: usize = 64;
    glib::spawn_future_local(async move {
        let mut batches = events.ready_chunks(BATCH);
        let mut deadline: Option<Instant> = None;
        loop {
            let batch = if let Some(next) = deadline {
                let remaining = next.saturating_duration_since(Instant::now());
                let delay =
                    Duration::from_millis(remaining.as_nanos().div_ceil(1_000_000).max(1) as u64);
                match select(batches.next(), glib::timeout_future(delay)).await {
                    Either::Left((batch, _)) => batch,
                    Either::Right(_) => Some(Vec::new()),
                }
            } else {
                batches.next().await
            };
            let Some(batch) = batch else { return };
            let full = batch.len() == BATCH;
            deadline = render(batch);
            if full {
                glib::timeout_future(Duration::from_millis(1)).await;
            }
        }
    });
}

pub(super) fn apply_ipc(
    message: Message,
    state: &mut State,
    overview_since: &mut Option<Instant>,
    refresh: &mpsc::Sender<()>,
) {
    match message {
        Message::Connection(connected) => {
            state.revision = state.revision.wrapping_add(1);
            state.connected = connected;
            if connected {
                let _ = refresh.send(());
            } else {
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

pub(super) struct LiveConfig {
    pub current: Config,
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
        notify: UnboundedSender<Event>,
    ) -> Result<Self, String> {
        let mut watcher = ConfigWatcher::default();
        let current = watcher.load()?;
        apply_theme(&provider, &current, None);
        let _ = weather.send(current.settings.weather.clone());
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_secs(1));
                if watcher.changed()
                    && notify
                        .unbounded_send(Event::Config(Box::new(watcher.load())))
                        .is_err()
                {
                    return;
                }
            }
        });
        Ok(Self {
            current,
            last_error: String::new(),
            inherited_icon_theme,
            provider,
            weather,
        })
    }

    pub fn apply(
        &mut self,
        result: Result<Config, String>,
        revisions: &mut Revisions,
        system: &mut SystemData,
    ) {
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
                return;
            }
        };
        let old = &self.current;
        if next.theme != old.theme {
            let reset = (old.icon_theme().is_some() && next.icon_theme().is_none())
                .then(|| session_icon_theme().unwrap_or_else(|| self.inherited_icon_theme.clone()));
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
        if old.settings.notifications != next.settings.notifications {
            revisions.notifications = revisions.notifications.wrapping_add(1);
        }
        self.current = next;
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
    pub fn volume(&self) -> Option<&Volume> {
        self.last_volume.as_ref()
    }

    pub fn apply(&mut self, update: Update, revisions: &mut Revisions, events: &mut OsdEvents) {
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
                revisions.volume = revisions.volume.wrapping_add(1);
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_channel::{mpsc::unbounded, oneshot};

    #[test]
    fn idle_deadline_wakes_the_ui_without_another_message() {
        let context = glib::MainContext::new();
        context.block_on(async {
            let (notify, events) = unbounded();
            let (finished, result) = oneshot::channel();
            let mut finished = Some(finished);
            notify.unbounded_send(Event::Monitors).unwrap();
            run(events, move |batch| {
                if batch.is_empty() {
                    let _ = finished.take().unwrap().send(());
                    None
                } else {
                    Some(Instant::now() + Duration::from_millis(5))
                }
            });
            assert!(matches!(
                select(result, glib::timeout_future(Duration::from_secs(1))).await,
                Either::Left((Ok(()), _))
            ));
            drop(notify);
        });
    }
}
