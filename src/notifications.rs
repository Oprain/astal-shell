use astal_notifd::protocol::{ASTAL_BUS, ASTAL_IFACE, ASTAL_PATH, NotifdSnapshot};
use futures_channel::mpsc::UnboundedSender;
use gtk::{gio, glib, prelude::*};
use std::{cell::Cell, rc::Rc};

pub enum NotifdEvent {
    Snapshot {
        connected: bool,
        snapshot: NotifdSnapshot,
    },
    ToggleCenter,
}

struct Inner {
    bus: gio::DBusConnection,
    notify: UnboundedSender<NotifdEvent>,
    connected: Cell<bool>,
    pending: Cell<bool>,
    dirty: Cell<bool>,
}

impl Inner {
    fn refresh(self: &Rc<Self>) {
        if self.pending.replace(true) {
            self.dirty.set(true);
            return;
        }
        self.fetch();
    }

    fn fetch(self: &Rc<Self>) {
        let state = Rc::clone(self);
        self.bus.call(
            Some(ASTAL_BUS),
            ASTAL_PATH,
            ASTAL_IFACE,
            "GetSnapshot",
            Some(&().to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            move |result| {
                state.pending.set(false);
                let snapshot = result
                    .map_err(|error| error.to_string())
                    .and_then(|reply| {
                        reply
                            .get::<(String,)>()
                            .ok_or_else(|| "unexpected GetSnapshot reply".to_owned())
                    })
                    .and_then(|(json,)| {
                        serde_json::from_str::<NotifdSnapshot>(&json)
                            .map_err(|error| format!("invalid snapshot JSON: {error}"))
                    });
                match snapshot {
                    Ok(snapshot) if state.connected.get() => {
                        let _ = state.notify.unbounded_send(NotifdEvent::Snapshot {
                            connected: true,
                            snapshot,
                        });
                    }
                    Ok(_) => {}
                    Err(error) => eprintln!("Notifd GetSnapshot: {error}"),
                }
                if state.dirty.replace(false) {
                    state.refresh();
                }
            },
        );
    }

    fn connect(self: &Rc<Self>) {
        self.connected.set(true);
        self.refresh();
    }

    fn disconnect(&self) {
        self.connected.set(false);
        let _ = self.notify.unbounded_send(NotifdEvent::Snapshot {
            connected: false,
            snapshot: NotifdSnapshot::default(),
        });
    }

    fn call(&self, method: &str, params: &glib::Variant) {
        let method_name = method.to_owned();
        self.bus.call(
            Some(ASTAL_BUS),
            ASTAL_PATH,
            ASTAL_IFACE,
            method,
            Some(params),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            move |result| {
                if let Err(error) = result {
                    eprintln!("Notifd {method_name}: {error}");
                }
            },
        );
    }
}

pub struct NotifdClient {
    inner: Rc<Inner>,
    _subscriptions: Vec<gio::SignalSubscription>,
}

impl NotifdClient {
    pub fn start(notify: UnboundedSender<NotifdEvent>) -> Result<Self, glib::Error> {
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let inner = Rc::new(Inner {
            bus: bus.clone(),
            notify: notify.clone(),
            connected: Cell::new(false),
            pending: Cell::new(false),
            dirty: Cell::new(false),
        });
        let owners_state = inner.clone();
        let owners = bus.subscribe_to_signal(
            Some("org.freedesktop.DBus"),
            Some("org.freedesktop.DBus"),
            Some("NameOwnerChanged"),
            Some("/org/freedesktop/DBus"),
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                let Some((name, _, new_owner)) =
                    signal.parameters.get::<(String, String, String)>()
                else {
                    return;
                };
                if name != ASTAL_BUS {
                    return;
                }
                if new_owner.is_empty() {
                    owners_state.disconnect();
                } else {
                    owners_state.connect();
                }
            },
        );
        let changed_state = inner.clone();
        let changed = bus.subscribe_to_signal(
            Some(ASTAL_BUS),
            Some(ASTAL_IFACE),
            Some("Changed"),
            Some(ASTAL_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |_| changed_state.refresh(),
        );
        let center_state = inner.clone();
        let center = bus.subscribe_to_signal(
            Some(ASTAL_BUS),
            Some(ASTAL_IFACE),
            Some("CenterToggleRequested"),
            Some(ASTAL_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |_| {
                let _ = center_state
                    .notify
                    .unbounded_send(NotifdEvent::ToggleCenter);
            },
        );
        let startup_state = inner.clone();
        bus.call(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            Some(&(ASTAL_BUS,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            move |result| {
                if result.ok().and_then(|reply| reply.get::<(bool,)>()) == Some((true,)) {
                    startup_state.connect();
                }
            },
        );
        Ok(Self {
            inner,
            _subscriptions: vec![owners, changed, center],
        })
    }

    pub fn dismiss(&self, id: u32) {
        self.inner.call("Dismiss", &(id,).to_variant());
    }

    pub fn dismiss_all(&self) {
        self.inner.call("DismissAll", &().to_variant());
    }

    pub fn expire_popup(&self, id: u32) {
        self.inner.call("ExpirePopup", &(id,).to_variant());
    }

    pub fn invoke_action(&self, id: u32, key: &str) {
        self.inner.call("InvokeAction", &(id, key).to_variant());
    }

    pub fn toggle_dnd(&self) {
        self.inner.call("ToggleDnd", &().to_variant());
    }
}
