use crate::artwork::ArtworkCache;
use futures_channel::mpsc::{UnboundedReceiver, unbounded};
use glib::variant::ToVariant;
use gtk::{gdk, gio, glib, graphene, prelude::*};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI32, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PREFIX: &str = "org.mpris.MediaPlayer2.";

#[derive(Clone, Debug, PartialEq)]
pub struct Player {
    pub bus_name: String,
    pub artist: String,
    pub title: String,
    pub artwork: String,
    pub cover: Option<PathBuf>,
    pub playing: bool,
    pub toggle_method: Option<&'static str>,
    pub can_previous: bool,
    pub can_next: bool,
}

pub struct Monitor {
    size: Arc<AtomicI32>,
    notify: SyncSender<()>,
    _subscriptions: Vec<gio::SignalSubscription>,
}

impl Monitor {
    pub fn set_size(&self, side: i32) {
        if self.size.swap(side, Ordering::Relaxed) != side {
            let _ = self.notify.try_send(());
        }
    }
}

#[derive(Default)]
struct Changes {
    owners: HashMap<String, String>,
    senders: HashSet<String>,
}

fn subscribe(
    notify: &SyncSender<()>,
    changes: &Arc<Mutex<Changes>>,
) -> Vec<gio::SignalSubscription> {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return Vec::new();
    };
    let names = notify.clone();
    let pending = changes.clone();
    let owners = bus.subscribe_to_signal(
        Some("org.freedesktop.DBus"),
        Some("org.freedesktop.DBus"),
        Some("NameOwnerChanged"),
        Some("/org/freedesktop/DBus"),
        None,
        gio::DBusSignalFlags::NONE,
        move |signal| {
            if let Some((name, _, owner)) = signal.parameters.get::<(String, String, String)>()
                && name.starts_with(PREFIX)
            {
                pending.lock().unwrap().owners.insert(name, owner);
                let _ = names.try_send(());
            }
        },
    );
    let changed = notify.clone();
    let pending = changes.clone();
    let properties = bus.subscribe_to_signal(
        None,
        Some("org.freedesktop.DBus.Properties"),
        Some("PropertiesChanged"),
        Some(PATH),
        Some(PLAYER),
        gio::DBusSignalFlags::NONE,
        move |signal| {
            if let Some((_, values, invalidated)) =
                signal
                    .parameters
                    .get::<(String, HashMap<String, glib::Variant>, Vec<String>)>()
                && values.keys().chain(&invalidated).any(|key| {
                    matches!(
                        key.as_str(),
                        "Metadata"
                            | "PlaybackStatus"
                            | "CanControl"
                            | "CanPause"
                            | "CanPlay"
                            | "CanGoPrevious"
                            | "CanGoNext"
                    )
                })
            {
                pending
                    .lock()
                    .unwrap()
                    .senders
                    .insert(signal.sender_name.to_owned());
                let _ = changed.try_send(());
            }
        },
    );
    vec![owners, properties]
}

fn player_names(bus: &gio::DBusConnection) -> Option<HashSet<String>> {
    let (names,) = bus
        .call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "ListNames",
            None,
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
        )
        .ok()?
        .get::<(Vec<String>,)>()?;
    Some(
        names
            .into_iter()
            .filter(|name| name.starts_with(PREFIX))
            .collect(),
    )
}

#[derive(Default)]
struct PlayerSet {
    owners: HashMap<String, String>,
    players: Vec<Player>,
}

impl PlayerSet {
    fn affected(&mut self, changes: Changes) -> HashSet<String> {
        let mut names = HashSet::new();
        for (name, owner) in changes.owners {
            self.players.retain(|player| player.bus_name != name);
            if owner.is_empty() {
                self.owners.remove(&name);
            } else {
                self.owners.insert(name.clone(), owner);
                names.insert(name);
            }
        }
        for (name, owner) in &self.owners {
            if changes.senders.contains(owner) {
                names.insert(name.clone());
            }
        }
        names
    }

    fn refresh(&mut self, changes: Changes, full: bool) -> bool {
        if !full && changes.owners.is_empty() && changes.senders.is_empty() {
            return true;
        }
        let mut names = self.affected(changes);
        if !full && names.is_empty() {
            return true;
        }
        let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
            return false;
        };
        if full {
            let Some(snapshot) = player_names(&bus) else {
                return false;
            };
            names = snapshot;
            self.owners.retain(|name, _| names.contains(name));
            self.players.clear();
        } else {
            self.players
                .retain(|player| !names.contains(&player.bus_name));
        }
        for name in names {
            if let Some((owner, player)) = read_player(&bus, &name) {
                self.owners.insert(name, owner);
                self.players.extend(player);
            }
        }
        self.players.sort_by(|left, right| {
            right
                .playing
                .cmp(&left.playing)
                .then(left.bus_name.cmp(&right.bus_name))
        });
        true
    }
}

pub fn start() -> (UnboundedReceiver<Vec<Player>>, Monitor) {
    let (tx, rx) = unbounded();
    let (notify, events) = mpsc::sync_channel(1);
    let changes = Arc::new(Mutex::new(Changes::default()));
    let subscriptions = subscribe(&notify, &changes);
    let refresh = Duration::from_secs(if subscriptions.is_empty() { 2 } else { 15 });
    let size = Arc::new(AtomicI32::new(36));
    let monitor = Monitor {
        size: size.clone(),
        notify,
        _subscriptions: subscriptions,
    };
    thread::spawn(move || {
        let mut previous = Vec::new();
        let mut sources = PlayerSet::default();
        let mut artwork = ArtworkCache::new();
        let mut next_refresh = Instant::now();
        loop {
            let pending = std::mem::take(&mut *changes.lock().unwrap());
            let full = Instant::now() >= next_refresh;
            if !sources.refresh(pending, full) {
                next_refresh = Instant::now() + Duration::from_secs(2);
            } else if full {
                next_refresh = Instant::now() + refresh;
            }
            let players = &mut sources.players;
            artwork.begin_update();
            let side = size.load(Ordering::Relaxed);
            for player in players.iter_mut() {
                player.cover = artwork.resolve(&player.artwork, side);
            }
            artwork.end_update();
            if *players != previous {
                previous.clone_from(players);
                if tx.unbounded_send(players.clone()).is_err() {
                    return;
                }
            }
            let mut wait = next_refresh.saturating_duration_since(Instant::now());
            if artwork.pending() {
                wait = wait.min(Duration::from_millis(150));
            } else if !players.is_empty() {
                wait = wait.min(Duration::from_secs(1));
            }
            match events.recv_timeout(wait) {
                Ok(()) => {
                    thread::sleep(Duration::from_millis(30));
                    let _ = events.try_recv();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    (rx, monitor)
}

fn read_player(bus: &gio::DBusConnection, name: &str) -> Option<(String, Option<Player>)> {
    let request = gio::DBusMessage::new_method_call(
        Some(name),
        PATH,
        Some("org.freedesktop.DBus.Properties"),
        "GetAll",
    );
    request.set_body(&(PLAYER,).to_variant());
    let (reply, _) = bus
        .send_message_with_reply_sync(
            &request,
            gio::DBusSendMessageFlags::NONE,
            700,
            gio::Cancellable::NONE,
        )
        .ok()?;
    let (props,) = reply.body()?.get::<(HashMap<String, glib::Variant>,)>()?;
    Some((
        reply.sender()?.to_string(),
        player_from_properties(name.to_owned(), &props),
    ))
}

fn player_from_properties(name: String, props: &HashMap<String, glib::Variant>) -> Option<Player> {
    let metadata = props
        .get("Metadata")?
        .get::<HashMap<String, glib::Variant>>()?;
    let string = |props: &HashMap<String, glib::Variant>, key: &str| {
        props
            .get(key)
            .and_then(|v| v.str())
            .unwrap_or("")
            .to_owned()
    };
    let boolean = |key: &str| {
        props
            .get(key)
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false)
    };
    let playing = string(props, "PlaybackStatus") == "Playing";
    let can_control = boolean("CanControl");
    let can_pause = boolean("CanPause");
    let toggle_method = if !can_control {
        None
    } else if playing {
        can_pause.then_some("PlayPause")
    } else if boolean("CanPlay") {
        Some(if can_pause { "PlayPause" } else { "Play" })
    } else {
        None
    };
    Some(Player {
        bus_name: name,
        artist: metadata
            .get("xesam:artist")
            .and_then(|v| v.get::<Vec<String>>())
            .unwrap_or_default()
            .join(", "),
        title: string(&metadata, "xesam:title"),
        artwork: string(&metadata, "mpris:artUrl"),
        cover: None,
        playing,
        toggle_method,
        can_previous: can_control && boolean("CanGoPrevious"),
        can_next: can_control && boolean("CanGoNext"),
    })
}

pub fn action(bus_name: &str, method: &str) {
    let bus_name = bus_name.to_owned();
    let method = method.to_owned();
    thread::spawn(move || {
        if let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
            && let Err(e) = bus.call_sync(
                Some(&bus_name),
                PATH,
                PLAYER,
                &method,
                None,
                None,
                gio::DBusCallFlags::NONE,
                1000,
                gio::Cancellable::NONE,
            )
        {
            eprintln!("MPRIS: {e}");
        }
    });
}

#[derive(Default)]
pub struct Textures(HashMap<PathBuf, gdk::Paintable>);

impl Textures {
    pub fn retain(&mut self, players: &[Player]) {
        self.0.retain(|path, _| {
            players
                .iter()
                .any(|player| player.cover.as_ref() == Some(path))
        });
    }

    fn get(&mut self, path: &PathBuf) -> Option<gdk::Paintable> {
        if let Some(paintable) = self.0.get(path) {
            return Some(paintable.clone());
        }
        let texture = gdk::Texture::from_filename(path).ok()?;
        let side = 36.;
        let scale = side / texture.width().min(texture.height()).max(1) as f32;
        let width = texture.width() as f32 * scale;
        let height = texture.height() as f32 * scale;
        let snapshot = gtk::Snapshot::new();
        snapshot.push_clip(&graphene::Rect::new(0., 0., side, side));
        snapshot.append_texture(
            &texture,
            &graphene::Rect::new((side - width) / 2., (side - height) / 2., width, height),
        );
        snapshot.pop();
        // A size request is only a minimum; bound the artwork's natural size too.
        let paintable = snapshot.to_paintable(Some(&graphene::Size::new(side, side)));
        let paintable = paintable?;
        self.0.insert(path.clone(), paintable.clone());
        Some(paintable)
    }
}

struct Row {
    row: gtk::Box,
    image: gtk::Picture,
    cover_play: gtk::Button,
    previous: gtk::Button,
    play: gtk::Button,
    next: gtk::Button,
    artist: gtk::Label,
    title: gtk::Label,
    method: Rc<Cell<Option<&'static str>>>,
    last: Option<Player>,
}

fn skip_button(player: &Player, method: &'static str, name: &str, icon: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_widget_name(name);
    button.set_tooltip_text(Some(method));
    let bus_name = player.bus_name.clone();
    button.connect_clicked(move |button| {
        if button.is_sensitive() {
            action(&bus_name, method);
        }
    });
    button
}

impl Row {
    fn new(player: &Player) -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.set_widget_name("media-player");
        row.set_valign(gtk::Align::Center);
        let cover = gtk::Overlay::new();
        cover.set_widget_name("media-cover");
        cover.add_css_class("cover-art");
        cover.set_valign(gtk::Align::Center);
        cover.set_overflow(gtk::Overflow::Hidden);
        let image = gtk::Picture::new();
        image.set_widget_name("media-artwork");
        image.set_size_request(36, 36);
        image.set_content_fit(gtk::ContentFit::Cover);
        cover.set_child(Some(&image));
        let cover_play = gtk::Button::new();
        cover_play.set_widget_name("media-cover-toggle");
        cover_play.add_css_class("cover-control");
        cover_play.set_halign(gtk::Align::Center);
        cover_play.set_valign(gtk::Align::Center);
        cover.add_overlay(&cover_play);
        row.append(&cover);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
        text.add_css_class("media-text");
        text.set_valign(gtk::Align::Center);
        let artist = gtk::Label::new(None);
        artist.set_widget_name("media-artist");
        artist.add_css_class("media-artist");
        artist.set_halign(gtk::Align::Start);
        artist.set_ellipsize(gtk::pango::EllipsizeMode::End);
        artist.set_max_width_chars(20);
        text.append(&artist);
        let label = gtk::Label::new(None);
        label.set_widget_name("media-title");
        label.add_css_class("media-title");
        label.set_halign(gtk::Align::Start);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(16);
        text.append(&label);
        row.append(&text);
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        controls.add_css_class("media-controls");
        controls.set_homogeneous(true);
        controls.set_valign(gtk::Align::Center);
        let previous = skip_button(
            player,
            "Previous",
            "media-previous",
            "media-skip-backward-symbolic",
        );
        let play = gtk::Button::new();
        play.set_widget_name("media-play-pause");
        let method = Rc::new(Cell::new(player.toggle_method));
        for button in [&cover_play, &play] {
            let name = player.bus_name.clone();
            let current_method = method.clone();
            button.connect_clicked(move |_| {
                if let Some(method) = current_method.get() {
                    action(&name, method);
                }
            });
        }
        let next = skip_button(player, "Next", "media-next", "media-skip-forward-symbolic");
        controls.append(&previous);
        controls.append(&play);
        controls.append(&next);
        row.append(&controls);
        Self {
            row,
            image,
            cover_play,
            previous,
            play,
            next,
            artist,
            title: label,
            method,
            last: None,
        }
    }

    fn update(&mut self, player: &Player, textures: &mut Textures) {
        let missing = player.cover.is_some() && self.image.paintable().is_none();
        if !missing && self.last.as_ref() == Some(player) {
            return;
        }
        if missing
            || self
                .last
                .as_ref()
                .is_none_or(|last| last.cover != player.cover)
        {
            let paintable = player.cover.as_ref().and_then(|path| textures.get(path));
            self.image.set_paintable(paintable.as_ref());
        }
        self.last = Some(player.clone());
        self.method.set(player.toggle_method);
        let (icon, label) = if player.playing {
            ("media-playback-pause-symbolic", "Pause")
        } else {
            ("media-playback-start-symbolic", "Play")
        };
        for button in [&self.cover_play, &self.play] {
            button.set_sensitive(player.toggle_method.is_some());
            button.set_icon_name(icon);
            button.set_tooltip_text(Some(label));
        }
        self.previous.set_sensitive(player.can_previous);
        self.next.set_sensitive(player.can_next);
        self.artist.set_label(&player.artist);
        self.artist.set_visible(!player.artist.is_empty());
        self.title.set_label(&player.title);
        self.title
            .set_tooltip_text(Some(&format!("{}\n{}", player.artist, player.title)));
    }
}

#[derive(Default)]
pub struct View {
    rows: HashMap<String, Row>,
}

impl View {
    pub fn render(&mut self, container: &gtk::Box, players: &[Player], textures: &mut Textures) {
        self.rows.retain(|name, row| {
            let keep = players.iter().any(|player| &player.bus_name == name);
            if !keep {
                container.remove(&row.row);
            }
            keep
        });
        let mut previous: Option<gtk::Widget> = None;
        for player in players {
            let row = self.rows.entry(player.bus_name.clone()).or_insert_with(|| {
                let row = Row::new(player);
                container.append(&row.row);
                row
            });
            row.update(player, textures);
            if row.row.prev_sibling() != previous {
                container.reorder_child_after(&row.row, previous.as_ref());
            }
            previous = Some(row.row.clone().upcast());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_updates_follow_owners_across_restarts_and_exits() {
        let mut sources = PlayerSet::default();
        let first = format!("{PREFIX}first");
        let second = format!("{PREFIX}second");
        sources.owners.insert(first.clone(), ":1.1".into());
        sources.owners.insert(second.clone(), ":1.2".into());
        let mut changes = Changes::default();
        changes.senders.insert(":1.1".into());
        assert_eq!(sources.affected(changes), HashSet::from([first.clone()]));
        let changes = Changes {
            owners: HashMap::from([(first.clone(), ":1.3".into()), (second, String::new())]),
            senders: HashSet::from([":1.2".into(), ":1.3".into()]),
        };
        assert_eq!(sources.affected(changes), HashSet::from([first]));
        let mut stale = Changes::default();
        stale.senders.insert(":1.1".into());
        assert!(sources.affected(stale).is_empty());
    }

    #[test]
    fn controls_follow_playback_state_and_mpris_capabilities() {
        let props = HashMap::from([
            (
                "Metadata".into(),
                HashMap::<String, glib::Variant>::new().to_variant(),
            ),
            ("PlaybackStatus".into(), "Playing".to_variant()),
            ("CanControl".into(), true.to_variant()),
            ("CanPlay".into(), true.to_variant()),
            ("CanPause".into(), false.to_variant()),
            ("CanGoNext".into(), true.to_variant()),
        ]);
        let player = |props: &HashMap<String, glib::Variant>| {
            player_from_properties("org.mpris.MediaPlayer2.fixture".into(), props).unwrap()
        };
        assert_eq!(player(&props).toggle_method, None);
        assert!(!player(&props).can_previous);
        assert!(player(&props).can_next);

        let mut paused = props.clone();
        paused.insert("CanGoPrevious".into(), true.to_variant());
        paused.insert("CanGoNext".into(), false.to_variant());
        assert!(player(&paused).can_previous);
        assert!(!player(&paused).can_next);
        paused.insert("PlaybackStatus".into(), "Paused".to_variant());
        assert_eq!(player(&paused).toggle_method, Some("Play"));
        paused.insert("CanPause".into(), true.to_variant());
        assert_eq!(player(&paused).toggle_method, Some("PlayPause"));
        paused.insert("CanPlay".into(), false.to_variant());
        assert_eq!(player(&paused).toggle_method, None);

        let mut playing = paused.clone();
        playing.insert("PlaybackStatus".into(), "Playing".to_variant());
        playing.insert("CanGoNext".into(), true.to_variant());
        assert_eq!(player(&playing).toggle_method, Some("PlayPause"));
        playing.insert("CanControl".into(), false.to_variant());
        assert_eq!(player(&playing).toggle_method, None);
        assert!(!player(&playing).can_previous);
        assert!(!player(&playing).can_next);
    }
}
