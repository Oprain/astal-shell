use glib::variant::ToVariant;
use gtk::{gio, glib, prelude::*};
use gtk4_layer_shell::{Edge, LayerShell};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    rc::Rc,
};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const XML: &str = r#"<node><interface name="org.kde.StatusNotifierWatcher">
 <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
 <method name="RegisterStatusNotifierHost"><arg type="s" direction="in"/></method>
 <property name="RegisteredStatusNotifierItems" type="as" access="read"/>
 <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
 <property name="ProtocolVersion" type="i" access="read"/>
 <signal name="StatusNotifierItemRegistered"><arg type="s"/></signal>
 <signal name="StatusNotifierItemUnregistered"><arg type="s"/></signal>
 <signal name="StatusNotifierHostRegistered"/>
</interface></node>"#;

#[derive(Clone)]
pub struct TrayItem {
    pub address: String,
    pub props: HashMap<String, glib::Variant>,
}

struct ItemView {
    button: gtk::Button,
    item: Rc<RefCell<TrayItem>>,
}

#[derive(Default)]
pub struct View {
    buttons: BTreeMap<String, ItemView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Click {
    Activate,
    PreferMenu,
    MenuOnly,
}

impl TrayItem {
    fn string(&self, key: &str) -> &str {
        self.props.get(key).and_then(|v| v.str()).unwrap_or("")
    }

    fn menu_path(&self) -> Option<&str> {
        let path = self.string("Menu");
        (!matches!(path, "" | "/" | "/NO_DBUSMENU") && glib::Variant::is_object_path(path))
            .then_some(path)
    }

    fn primary_click(&self) -> Click {
        match self
            .props
            .get("ItemIsMenu")
            .and_then(|value| value.get::<bool>())
        {
            Some(true) => Click::MenuOnly,
            None if self.menu_path().is_some() => Click::PreferMenu,
            _ => Click::Activate,
        }
    }
}

struct WatchedItem {
    current: TrayItem,
    _subscriptions: [gio::SignalSubscription; 2],
    pending: bool,
    dirty: bool,
}

struct Inner {
    bus: gio::DBusConnection,
    items: RefCell<BTreeMap<String, WatchedItem>>,
    changed: Box<dyn Fn()>,
    own_watcher: Cell<bool>,
    registered: Cell<bool>,
    watcher_revision: Cell<u64>,
}

pub struct Tray {
    inner: Rc<Inner>,
    _owner: gio::OwnerId,
    _registration: gio::RegistrationId,
    _subscriptions: Vec<gio::SignalSubscription>,
}

fn address_parts(address: &str) -> (&str, &str) {
    address
        .split_once('/')
        .map(|(name, _)| (name, &address[name.len()..]))
        .unwrap_or((address, "/StatusNotifierItem"))
}

impl Tray {
    pub fn new(changed: impl Fn() + 'static) -> Result<Self, glib::Error> {
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let inner = Rc::new(Inner {
            bus: bus.clone(),
            items: RefCell::new(BTreeMap::new()),
            changed: Box::new(changed),
            own_watcher: Cell::new(false),
            registered: Cell::new(false),
            watcher_revision: Cell::new(0),
        });
        let info = gio::DBusNodeInfo::for_xml(XML)?
            .lookup_interface(WATCHER)
            .unwrap();
        let state = inner.clone();
        let props = inner.clone();
        let registration = bus
            .register_object(WATCHER_PATH, &info)
            .method_call(move |bus, sender, _, _, method, params, invocation| {
                match method {
                    "RegisterStatusNotifierItem" => {
                        if let Some((service,)) = params.get::<(String,)>() {
                            let address = if service.starts_with('/') {
                                format!("{}{}", sender.unwrap_or(""), service)
                            } else {
                                format!("{service}/StatusNotifierItem")
                            };
                            add_item(&state, &address);
                            let _ = bus.emit_signal(
                                None,
                                WATCHER_PATH,
                                WATCHER,
                                "StatusNotifierItemRegistered",
                                Some(&(address,).to_variant()),
                            );
                        }
                    }
                    "RegisterStatusNotifierHost" => {
                        let _ = bus.emit_signal(
                            None,
                            WATCHER_PATH,
                            WATCHER,
                            "StatusNotifierHostRegistered",
                            None,
                        );
                    }
                    _ => {
                        invocation.return_dbus_error(
                            "org.freedesktop.DBus.Error.UnknownMethod",
                            "Unknown watcher method",
                        );
                        return;
                    }
                }
                invocation.return_value(Some(&().to_variant()));
            })
            .property(move |_, _, _, _, key| match key {
                "RegisteredStatusNotifierItems" => props
                    .items
                    .borrow()
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .to_variant(),
                "IsStatusNotifierHostRegistered" => true.to_variant(),
                _ => 0_i32.to_variant(),
            })
            .build()?;
        let acquired = inner.clone();
        let lost = inner.clone();
        let owner = gio::bus_own_name_on_connection(
            &bus,
            WATCHER,
            gio::BusNameOwnerFlags::NONE,
            move |_, _| {
                acquired.own_watcher.set(true);
                let _ = acquired.bus.emit_signal(
                    None,
                    WATCHER_PATH,
                    WATCHER,
                    "StatusNotifierHostRegistered",
                    None,
                );
            },
            move |_, _| {
                lost.own_watcher.set(false);
                sync_external_host(&lost);
            },
        );
        let state = inner.clone();
        let owners = bus.subscribe_to_signal(
            Some("org.freedesktop.DBus"),
            Some("org.freedesktop.DBus"),
            Some("NameOwnerChanged"),
            Some("/org/freedesktop/DBus"),
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                let Some((name, old, new)) = signal.parameters.get::<(String, String, String)>()
                else {
                    return;
                };
                if name == WATCHER {
                    state.registered.set(false);
                    state
                        .watcher_revision
                        .set(state.watcher_revision.get().wrapping_add(1));
                    if !new.is_empty() && state.bus.unique_name().as_deref() != Some(new.as_str()) {
                        sync_external_host(&state);
                    }
                }
                if !old.is_empty() && new.is_empty() {
                    let addresses: Vec<_> = state
                        .items
                        .borrow()
                        .keys()
                        .filter(|a| address_parts(a).0 == name)
                        .cloned()
                        .collect();
                    for address in addresses {
                        state.items.borrow_mut().remove(&address);
                        (state.changed)();
                        if state.own_watcher.get() {
                            let _ = state.bus.emit_signal(
                                None,
                                WATCHER_PATH,
                                WATCHER,
                                "StatusNotifierItemUnregistered",
                                Some(&(address,).to_variant()),
                            );
                        }
                    }
                }
            },
        );
        let state = inner.clone();
        let watcher = bus.subscribe_to_signal(
            Some(WATCHER),
            Some(WATCHER),
            None,
            Some(WATCHER_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |event| {
                if !state.own_watcher.get()
                    && let Some((address,)) = event.parameters.get::<(String,)>()
                {
                    if event.signal_name == "StatusNotifierItemRegistered" {
                        add_item(&state, &address);
                    }
                    if event.signal_name == "StatusNotifierItemUnregistered" {
                        state.items.borrow_mut().remove(&address);
                        (state.changed)();
                    }
                }
            },
        );
        Ok(Self {
            inner,
            _owner: owner,
            _registration: registration,
            _subscriptions: vec![owners, watcher],
        })
    }

    pub fn refresh(&self) {
        let addresses: Vec<_> = self.inner.items.borrow().keys().cloned().collect();
        for address in addresses {
            refresh_item(&self.inner, address);
        }
        if !self.inner.own_watcher.get() {
            sync_external_host(&self.inner);
        }
    }

    pub fn render(&self, container: &gtk::Box, view: &mut View) {
        let items = self.inner.items.borrow();
        view.buttons.retain(|address, view| {
            let keep = items
                .get(address)
                .is_some_and(|item| item.current.string("Status") != "Passive");
            if !keep {
                container.remove(&view.button);
            }
            keep
        });
        let mut previous: Option<gtk::Widget> = None;
        for item in items.values().map(|watched| &watched.current) {
            if item.string("Status") == "Passive" {
                continue;
            }
            if let Some(view) = view.buttons.get(&item.address) {
                update_button(&view.button, item, Some(&view.item.borrow()));
                *view.item.borrow_mut() = item.clone();
                container.reorder_child_after(&view.button, previous.as_ref());
                previous = Some(view.button.clone().upcast());
                continue;
            }
            let button = gtk::Button::new();
            update_button(&button, item, None);
            let current_item = Rc::new(RefCell::new(item.clone()));
            let popup = Rc::new(Popup::default());
            let primary = popup.clone();
            let bus = self.inner.bus.clone();
            let item_copy = current_item.clone();
            button.connect_clicked(move |button| {
                let item = item_copy.borrow();
                primary.dispatch(&bus, &item, button, item.primary_click());
            });
            for mouse_button in [2, 3] {
                let click = gtk::GestureClick::new();
                click.set_button(mouse_button);
                let bus = self.inner.bus.clone();
                let item_copy = current_item.clone();
                let popup = popup.clone();
                let weak_button = button.downgrade();
                click.connect_pressed(move |gesture, _, _, _| {
                    let Some(button) = weak_button.upgrade() else {
                        return;
                    };
                    let item_copy = item_copy.borrow();
                    if mouse_button == 2 {
                        item_call(
                            &bus,
                            &item_copy.address,
                            "SecondaryActivate",
                            &button_position(&button).to_variant(),
                        );
                    } else {
                        popup.dispatch(&bus, &item_copy, &button, Click::MenuOnly);
                    }
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                });
                button.add_controller(click);
            }
            let scroll =
                gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
            let bus = self.inner.bus.clone();
            let address = item.address.clone();
            scroll.connect_scroll(move |_, dx, dy| {
                let (amount, orientation) = if dy.abs() >= dx.abs() {
                    (-dy * 120., "vertical")
                } else {
                    (-dx * 120., "horizontal")
                };
                item_call(
                    &bus,
                    &address,
                    "Scroll",
                    &(amount as i32, orientation).to_variant(),
                );
                glib::Propagation::Stop
            });
            button.add_controller(scroll);
            button.connect_unmap(move |_| {
                popup.dismiss();
            });
            container.append(&button);
            container.reorder_child_after(&button, previous.as_ref());
            previous = Some(button.clone().upcast());
            view.buttons.insert(
                item.address.clone(),
                ItemView {
                    button,
                    item: current_item,
                },
            );
        }
    }
}

fn update_button(button: &gtk::Button, item: &TrayItem, previous: Option<&TrayItem>) {
    let icon_changed = previous.is_none_or(|previous| {
        [
            "Status",
            "IconName",
            "IconPixmap",
            "AttentionIconName",
            "AttentionIconPixmap",
            "IconThemePath",
        ]
        .iter()
        .any(|key| previous.props.get(*key) != item.props.get(*key))
    });
    if icon_changed {
        button.set_child(Some(&item_image(item)));
    }
    let title = if let Some(tooltip) = item.props.get("ToolTip")
        && tooltip.is_container()
        && tooltip.n_children() == 4
    {
        format!(
            "{}\n{}",
            tooltip.child_value(2).str().unwrap_or(""),
            tooltip.child_value(3).str().unwrap_or("")
        )
    } else {
        item.string("Title").into()
    };
    button.set_tooltip_text(Some(&title));
}

fn add_item(state: &Rc<Inner>, address: &str) {
    if state.items.borrow().contains_key(address) {
        return;
    }
    let (name, path) = address_parts(address);
    let subscribe = |interface: &str, member: Option<&str>, arg: Option<&str>| {
        let weak = Rc::downgrade(state);
        let address = address.to_owned();
        state.bus.subscribe_to_signal(
            Some(name),
            Some(interface),
            member,
            Some(path),
            arg,
            gio::DBusSignalFlags::NONE,
            move |_| {
                if let Some(state) = weak.upgrade() {
                    refresh_item(&state, address.clone());
                }
            },
        )
    };
    state.items.borrow_mut().insert(
        address.into(),
        WatchedItem {
            current: TrayItem {
                address: address.into(),
                props: HashMap::new(),
            },
            _subscriptions: [
                subscribe(ITEM, None, None),
                subscribe(
                    "org.freedesktop.DBus.Properties",
                    Some("PropertiesChanged"),
                    Some(ITEM),
                ),
            ],
            pending: false,
            dirty: false,
        },
    );
    (state.changed)();
    refresh_item(state, address.into());
}

fn refresh_item(state: &Rc<Inner>, address: String) {
    {
        let mut items = state.items.borrow_mut();
        let Some(item) = items.get_mut(&address) else {
            return;
        };
        if item.pending {
            item.dirty = true;
            return;
        }
        item.pending = true;
    }
    let (name, path) = address_parts(&address);
    let name = name.to_owned();
    let path = path.to_owned();
    let state_copy = state.clone();
    state.bus.call(
        Some(&name),
        &path,
        "org.freedesktop.DBus.Properties",
        "GetAll",
        Some(&(ITEM,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        1000,
        gio::Cancellable::NONE,
        move |result| {
            let mut items = state_copy.items.borrow_mut();
            let Some(item) = items.get_mut(&address) else {
                return;
            };
            item.pending = false;
            if let Ok(reply) = result
                && let Some((props,)) = reply.get::<(HashMap<String, glib::Variant>,)>()
                && item.current.props != props
            {
                item.current.props = props;
                (state_copy.changed)();
            }
            if std::mem::take(&mut item.dirty) {
                drop(items);
                refresh_item(&state_copy, address);
            }
        },
    );
}

fn sync_external_host(state: &Rc<Inner>) {
    let revision = state.watcher_revision.get();
    if let Some(name) = state.bus.unique_name()
        && !state.registered.replace(true)
    {
        let registered = state.clone();
        state.bus.call(
            Some(WATCHER),
            WATCHER_PATH,
            WATCHER,
            "RegisterStatusNotifierHost",
            Some(&(name.as_str(),).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            move |reply| {
                if reply.is_err() && registered.watcher_revision.get() == revision {
                    registered.registered.set(false);
                }
            },
        );
    }
    let state_copy = state.clone();
    state.bus.call(
        Some(WATCHER),
        WATCHER_PATH,
        "org.freedesktop.DBus.Properties",
        "Get",
        Some(&(WATCHER, "RegisteredStatusNotifierItems").to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        1000,
        gio::Cancellable::NONE,
        move |result| {
            if !state_copy.own_watcher.get()
                && state_copy.watcher_revision.get() == revision
                && let Ok(reply) = result
                && let Some((value,)) = reply.get::<(glib::Variant,)>()
                && let Some(addresses) = value.get::<Vec<String>>()
            {
                let mut items = state_copy.items.borrow_mut();
                let count = items.len();
                items.retain(|address, _| addresses.contains(address));
                if items.len() != count {
                    (state_copy.changed)();
                }
                drop(items);
                for address in addresses {
                    add_item(&state_copy, &address);
                }
            }
        },
    );
}

fn item_call(bus: &gio::DBusConnection, address: &str, method: &str, params: &glib::Variant) {
    let (name, path) = address_parts(address);
    bus.call(
        Some(name),
        path,
        ITEM,
        method,
        Some(params),
        None,
        gio::DBusCallFlags::NONE,
        1000,
        gio::Cancellable::NONE,
        |result| {
            if let Err(e) = result {
                eprintln!("Tray action: {e}");
            }
        },
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum IconSource {
    File(std::path::PathBuf),
    Themed(String),
    Pixmap(i32, i32, Vec<u8>),
    Fallback,
}

fn resolve_icon_file(name: &str, theme_path: &str) -> Option<std::path::PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with("file://") {
        let (path, _) = glib::filename_from_uri(name).ok()?;
        return path.is_file().then_some(path);
    }
    let direct = std::path::Path::new(name);
    if direct.is_absolute() {
        return direct.is_file().then(|| direct.to_path_buf());
    }
    if !theme_path.is_empty() && !name.contains('/') && !name.contains("..") {
        let base = std::path::Path::new(theme_path);
        for candidate in [
            base.join(name),
            base.join(format!("{name}.svg")),
            base.join(format!("{name}.png")),
            base.join(format!("{name}.xpm")),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn select_pixmap(pixmaps: Vec<(i32, i32, Vec<u8>)>, target_px: i32) -> Option<(i32, i32, Vec<u8>)> {
    let valid: Vec<_> = pixmaps
        .into_iter()
        .filter(|(w, h, bytes)| {
            *w > 0
                && *h > 0
                && *w <= 1024
                && *h <= 1024
                && bytes.len() == (*w as usize) * (*h as usize) * 4
        })
        .collect();
    if let Some(best) = valid
        .iter()
        .enumerate()
        .filter(|(_, (w, _, _))| *w >= target_px)
        .min_by_key(|(_, (w, _, _))| *w)
        .map(|(idx, _)| idx)
    {
        return Some(valid.into_iter().nth(best).unwrap());
    }
    valid.into_iter().max_by_key(|(w, _, _)| *w)
}

fn resolve_icon_source(
    item: &TrayItem,
    mut theme_has_icon: impl FnMut(&str, &str) -> bool,
) -> IconSource {
    let attention = item.string("Status") == "NeedsAttention";
    let candidates: &[(&str, &str)] = if attention {
        &[
            ("AttentionIconName", "AttentionIconPixmap"),
            ("IconName", "IconPixmap"),
        ]
    } else {
        &[("IconName", "IconPixmap")]
    };
    let extra = item.string("IconThemePath");
    for &(name_key, pixmap_key) in candidates {
        let name = item.string(name_key);
        if !name.is_empty() {
            if let Some(path) = resolve_icon_file(name, extra) {
                return IconSource::File(path);
            }
            if !name.starts_with("file://")
                && !std::path::Path::new(name).is_absolute()
                && theme_has_icon(name, extra)
            {
                return IconSource::Themed(name.to_owned());
            }
        }
        if let Some(pixmaps) = item
            .props
            .get(pixmap_key)
            .and_then(|v| v.get::<Vec<(i32, i32, Vec<u8>)>>())
            && let Some((w, h, bytes)) = select_pixmap(pixmaps, 48)
        {
            return IconSource::Pixmap(w, h, bytes);
        }
    }
    IconSource::Fallback
}

fn item_image(item: &TrayItem) -> gtk::Image {
    let source = resolve_icon_source(item, |name, extra| {
        let Some(display) = gtk::gdk::Display::default() else {
            return false;
        };
        let theme = gtk::IconTheme::for_display(&display);
        if !extra.is_empty()
            && std::path::Path::new(extra).is_dir()
            && !theme
                .search_path()
                .iter()
                .any(|path| path == std::path::Path::new(extra))
        {
            theme.add_search_path(extra);
        }
        theme.has_icon(name)
    });
    let image = gtk::Image::new();
    match source {
        IconSource::File(path) => image.set_from_file(Some(&path)),
        IconSource::Themed(name) => image.set_icon_name(Some(&name)),
        IconSource::Pixmap(w, h, bytes) => {
            let rgba: Vec<u8> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[1], p[2], p[3], p[0]])
                .collect();
            let texture = gtk::gdk::MemoryTexture::new(
                w,
                h,
                gtk::gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(rgba),
                w as usize * 4,
            );
            image.set_paintable(Some(&texture));
        }
        IconSource::Fallback => image.set_icon_name(Some("application-x-executable")),
    }
    image.set_pixel_size(24);
    image
}

fn button_position(button: &gtk::Button) -> (i32, i32) {
    let Some(window) = button.root().and_downcast::<gtk::Window>() else {
        return (0, 0);
    };
    let Some(bounds) = button.compute_bounds(&window) else {
        return (0, 0);
    };
    let mut position = (
        (bounds.x() + bounds.width() / 2.).round() as i32,
        (bounds.y() + bounds.height() / 2.).round() as i32,
    );
    if window.is_layer_window()
        && let Some(monitor) = window.monitor()
    {
        let geometry = monitor.geometry();
        position.0 += geometry.x() + window.margin(Edge::Left);
        position.1 += geometry.y() + window.margin(Edge::Top);
    }
    position
}

#[derive(Default)]
struct Popup {
    request: RefCell<Option<glib::JoinHandle<()>>>,
    visible: glib::WeakRef<gtk::Popover>,
}

impl Popup {
    fn dismiss(&self) -> bool {
        if let Some(request) = self.request.take() {
            request.abort();
        }
        if let Some(popover) = self.visible.upgrade() {
            self.visible.set(None);
            popover.popdown();
            if popover.parent().is_some() {
                popover.unparent();
            }
            return true;
        }
        false
    }

    fn dispatch(
        self: &Rc<Self>,
        bus: &gio::DBusConnection,
        item: &TrayItem,
        button: &gtk::Button,
        click: Click,
    ) {
        if self.dismiss() {
            return;
        }
        let position = button_position(button).to_variant();
        let address = item.address.clone();
        let menu = item.menu_path().map(str::to_owned);
        let bus = bus.clone();
        let weak_button = button.downgrade();
        let weak_popup = Rc::downgrade(self);
        let request = glib::spawn_future_local(async move {
            let (name, path) = address_parts(&address);
            if click == Click::Activate {
                match bus
                    .call_future(
                        Some(name),
                        path,
                        ITEM,
                        "Activate",
                        Some(&position),
                        None,
                        gio::DBusCallFlags::NONE,
                        1000,
                    )
                    .await
                {
                    Ok(_) => return,
                    Err(error)
                        if error.matches(gio::DBusError::UnknownMethod)
                            || error.matches(gio::DBusError::NotSupported) => {}
                    Err(error) => {
                        eprintln!("Tray activation: {error}");
                        return;
                    }
                }
            }
            let rows = match menu {
                Some(path) => load_menu(&bus, name, &path).await,
                None => None,
            };
            let Some(button) = weak_button.upgrade().filter(|button| button.is_mapped()) else {
                return;
            };
            let Some(rows) = rows else {
                let method = if click == Click::PreferMenu {
                    "Activate"
                } else {
                    "ContextMenu"
                };
                item_call(&bus, &address, method, &position);
                return;
            };
            let Some(popup) = weak_popup.upgrade() else {
                return;
            };
            let popover = gtk::Popover::new();
            popup.visible.set(Some(&popover));
            popover.set_position(gtk::PositionType::Bottom);
            popover.set_parent(&button);
            popover.set_child(Some(&rows));
            popover.connect_closed(move |popover| {
                if let Some(popup) = weak_popup.upgrade()
                    && popup.visible.upgrade().as_ref() == Some(popover)
                {
                    popup.visible.set(None);
                }
                if popover.parent().is_some() {
                    popover.unparent();
                }
            });
            popover.popup();
        });
        self.request.replace(Some(request));
    }
}

async fn load_menu(bus: &gio::DBusConnection, name: &str, path: &str) -> Option<gtk::Box> {
    let _ = bus
        .call_future(
            Some(name),
            path,
            "com.canonical.dbusmenu",
            "AboutToShow",
            Some(&(0_i32,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            700,
        )
        .await;
    let reply = bus
        .call_future(
            Some(name),
            path,
            "com.canonical.dbusmenu",
            "GetLayout",
            Some(&(0_i32, -1_i32, Vec::<String>::new()).to_variant()),
            Some(glib::VariantTy::new("(u(ia{sv}av))").unwrap()),
            gio::DBusCallFlags::NONE,
            1000,
        )
        .await
        .ok()?;
    let rows = menu_rows(bus, name, path, &reply.child_value(1), 0);
    rows.first_child().map(|_| rows)
}

fn menu_rows(
    bus: &gio::DBusConnection,
    name: &str,
    path: &str,
    node: &glib::Variant,
    depth: u32,
) -> gtk::Box {
    let rows = gtk::Box::new(gtk::Orientation::Vertical, 2);
    if depth > 12 || node.n_children() != 3 {
        return rows;
    }
    let children = node.child_value(2);
    for index in 0..children.n_children().min(200) {
        let Some(child) = children.child_value(index).as_variant() else {
            continue;
        };
        if child.type_().as_str() != "(ia{sv}av)" {
            continue;
        }
        let id = child.child_value(0).get::<i32>().unwrap_or(0);
        let props = child
            .child_value(1)
            .get::<HashMap<String, glib::Variant>>()
            .unwrap_or_default();
        if props.get("visible").and_then(|v| v.get::<bool>()) == Some(false) {
            continue;
        }
        if props.get("type").and_then(|v| v.str()) == Some("separator") {
            rows.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            continue;
        }
        let label = props
            .get("label")
            .and_then(|v| v.str())
            .unwrap_or("")
            .replace('_', "");
        if child.child_value(2).n_children() > 0 {
            let expander = gtk::Expander::new(Some(&label));
            expander.set_sensitive(
                props
                    .get("enabled")
                    .and_then(|v| v.get::<bool>())
                    .unwrap_or(true),
            );
            expander.set_child(Some(&menu_rows(bus, name, path, &child, depth + 1)));
            rows.append(&expander);
        } else {
            let label = if props.get("toggle-state").and_then(|v| v.get::<i32>()) == Some(1) {
                format!("[x] {label}")
            } else {
                label
            };
            let button = gtk::Button::with_label(&label);
            button.set_sensitive(
                props
                    .get("enabled")
                    .and_then(|v| v.get::<bool>())
                    .unwrap_or(true),
            );
            let bus = bus.clone();
            let name = name.to_owned();
            let path = path.to_owned();
            button.connect_clicked(move |button| {
                bus.call(
                    Some(&name),
                    &path,
                    "com.canonical.dbusmenu",
                    "Event",
                    Some(&(id, "clicked", 0_i32.to_variant(), 0_u32).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    1000,
                    gio::Cancellable::NONE,
                    |_| {},
                );
                if let Some(popover) = button
                    .ancestor(gtk::Popover::static_type())
                    .and_downcast::<gtk::Popover>()
                {
                    popover.popdown();
                }
            });
            rows.append(&button);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_click_honors_menu_flags_and_unavailable_menu_paths() {
        let mut item = TrayItem {
            address: "org.example.Tray/StatusNotifierItem".into(),
            props: HashMap::new(),
        };
        assert_eq!(item.primary_click(), Click::Activate);
        for path in ["/", "/NO_DBUSMENU", "invalid"] {
            item.props.insert("Menu".into(), path.to_variant());
            assert_eq!(item.primary_click(), Click::Activate);
        }
        let menu = glib::variant::ObjectPath::try_from("/Menu").unwrap();
        item.props.insert("Menu".into(), menu.to_variant());
        assert_eq!(item.primary_click(), Click::PreferMenu);
        item.props.insert("ItemIsMenu".into(), false.to_variant());
        assert_eq!(item.primary_click(), Click::Activate);
        item.props.insert("ItemIsMenu".into(), true.to_variant());
        assert_eq!(item.primary_click(), Click::MenuOnly);
        item.props.remove("Menu");
        assert_eq!(item.primary_click(), Click::MenuOnly);
    }

    fn pixmap(side: i32, fill: u8) -> (i32, i32, Vec<u8>) {
        (side, side, vec![fill; (side * side * 4) as usize])
    }

    #[test]
    fn unthemed_icon_name_falls_back_to_hidpi_icon_pixmap() {
        let mut item = TrayItem {
            address: "org.nextcloud.Nextcloud/StatusNotifierItem".into(),
            props: HashMap::new(),
        };
        item.props
            .insert("IconName".into(), "Nextcloud_ok".to_variant());
        item.props.insert(
            "IconPixmap".into(),
            vec![pixmap(16, 1), pixmap(22, 2), pixmap(48, 3), pixmap(64, 4)].to_variant(),
        );
        assert_eq!(
            resolve_icon_source(&item, |_, _| false),
            IconSource::Pixmap(48, 48, vec![3; 48 * 48 * 4])
        );
        assert_eq!(
            resolve_icon_source(&item, |name, _| name == "Nextcloud_ok"),
            IconSource::Themed("Nextcloud_ok".into())
        );
    }

    #[test]
    fn resolves_flat_icon_theme_path_files_and_falls_back_from_missing_paths() {
        let dir = std::env::temp_dir().join(format!("astal-tray-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("nextcloud-state-ok.png");
        std::fs::write(&file, b"png").unwrap();

        let mut item = TrayItem {
            address: "org.nextcloud.Nextcloud/StatusNotifierItem".into(),
            props: HashMap::new(),
        };
        item.props
            .insert("IconName".into(), "nextcloud-state-ok".to_variant());
        item.props.insert(
            "IconThemePath".into(),
            dir.to_string_lossy().as_ref().to_variant(),
        );
        assert_eq!(
            resolve_icon_source(&item, |_, _| false),
            IconSource::File(file.clone())
        );

        item.props
            .insert("IconName".into(), "/nonexistent/nextcloud.png".to_variant());
        item.props
            .insert("IconPixmap".into(), vec![pixmap(24, 9)].to_variant());
        assert_eq!(
            resolve_icon_source(&item, |_, _| true),
            IconSource::Pixmap(24, 24, vec![9; 24 * 24 * 4])
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn needs_attention_falls_back_to_regular_icon_when_attention_icon_missing() {
        let mut item = TrayItem {
            address: "org.example.App/StatusNotifierItem".into(),
            props: HashMap::new(),
        };
        item.props
            .insert("Status".into(), "NeedsAttention".to_variant());
        item.props
            .insert("AttentionIconName".into(), "missing-attention".to_variant());
        item.props
            .insert("IconName".into(), "regular-icon".to_variant());
        assert_eq!(
            resolve_icon_source(&item, |name, _| name == "regular-icon"),
            IconSource::Themed("regular-icon".into())
        );
    }
}
