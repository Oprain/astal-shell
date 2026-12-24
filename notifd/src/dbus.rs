use crate::protocol::{
    ASTAL_BUS, ASTAL_IFACE, ASTAL_PATH, CLOSED_EXPIRED, FDO_BUS, FDO_IFACE, FDO_PATH,
    IMAGE_EXTENSION, MAX_IMAGE_SIDE, NotificationAction, Urgency,
};
use crate::store::{ClosedEvent, NewNotification, NotifyOutcome, Store, StoreConfig};
use glib::variant::ToVariant;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const FDO_XML: &str = r#"<node><interface name="org.freedesktop.Notifications">
  <method name="GetCapabilities"><arg type="as" direction="out"/></method>
  <method name="GetServerInformation"><arg type="s" direction="out"/><arg type="s" direction="out"/><arg type="s" direction="out"/><arg type="s" direction="out"/></method>
  <method name="Notify">
    <arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/>
    <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/>
    <arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/>
  </method>
  <method name="CloseNotification"><arg type="u" direction="in"/></method>
  <signal name="NotificationClosed"><arg type="u"/><arg type="u"/></signal>
  <signal name="ActionInvoked"><arg type="u"/><arg type="s"/></signal>
</interface></node>"#;

const ASTAL_XML: &str = r#"<node><interface name="dev.astal.Notifd">
  <method name="GetSnapshot"><arg type="s" direction="out"/></method>
  <method name="Dismiss"><arg type="u" direction="in"/></method>
  <method name="DismissAll"/>
  <method name="ExpirePopup"><arg type="u" direction="in"/></method>
  <method name="InvokeAction"><arg type="u" direction="in"/><arg type="s" direction="in"/></method>
  <method name="SetDnd"><arg type="b" direction="in"/></method>
  <method name="ToggleDnd"><arg type="b" direction="out"/></method>
  <method name="ToggleCenter"/>
  <property name="Dnd" type="b" access="read"/>
  <property name="Count" type="u" access="read"/>
  <signal name="Changed"/>
  <signal name="CenterToggleRequested"/>
</interface></node>"#;

type NotifyParams = (
    String,
    u32,
    String,
    String,
    String,
    Vec<String>,
    HashMap<String, glib::Variant>,
    i32,
);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DaemonOptions {
    pub default_timeout_ms: u64,
    pub max_history: usize,
    pub replace: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ParsedHints {
    urgency: Option<Urgency>,
    category: Option<String>,
    desktop_entry: Option<String>,
    image_path: Option<String>,
    transient: bool,
    resident: bool,
}

struct Inner {
    bus: gio::DBusConnection,
    store: RefCell<Store>,
    images_dir: PathBuf,
    created_files: RefCell<BTreeSet<PathBuf>>,
    timer: Cell<Option<glib::SourceId>>,
    owns_fdo: Cell<bool>,
    main_loop: glib::MainLoop,
    exit_code: Cell<i32>,
}

impl Inner {
    fn new(
        bus: gio::DBusConnection,
        options: &DaemonOptions,
        main_loop: glib::MainLoop,
    ) -> Rc<Self> {
        Rc::new(Self {
            bus,
            store: RefCell::new(Store::new(StoreConfig {
                default_timeout_ms: options.default_timeout_ms,
                max_history: options.max_history,
            })),
            images_dir: image_cache_dir(),
            created_files: RefCell::new(BTreeSet::new()),
            timer: Cell::new(None),
            owns_fdo: Cell::new(false),
            main_loop,
            exit_code: Cell::new(1),
        })
    }

    fn image_path(&self, id: u32) -> PathBuf {
        cached_image_path(&self.images_dir, id)
    }

    fn write_cached_image(&self, id: u32, bytes: &[u8]) -> bool {
        match write_cached_file(&self.images_dir, id, bytes) {
            Some(path) => {
                self.created_files.borrow_mut().insert(path);
                true
            }
            None => false,
        }
    }

    fn forget_cached_image(&self, path: &str) {
        if !is_our_cached_image(path, &self.images_dir) {
            return;
        }
        self.created_files.borrow_mut().remove(Path::new(path));
        let _ = fs::remove_file(path);
    }

    fn cleanup_images(&self) {
        let files = self.created_files.replace(BTreeSet::new());
        for path in files {
            let _ = fs::remove_file(&path);
        }
        let _ = fs::remove_dir(&self.images_dir);
        let _ = fs::remove_dir(self.images_dir.parent().unwrap_or(Path::new("/")));
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis() as u64)
    }

    fn mono_ms() -> u64 {
        (glib::monotonic_time().max(0) / 1000) as u64
    }

    fn apply_outcome(&self, outcome: &NotifyOutcome) {
        for (id, image) in &outcome.evicted {
            if let Some(image) = image {
                self.forget_cached_image(image);
            }
            self.emit_closed(ClosedEvent {
                id: *id,
                reason: CLOSED_EXPIRED,
                image_path: None,
            });
        }
        if let Some(image) = &outcome.replaced_image {
            self.forget_cached_image(image);
        }
        if let Some(event) = &outcome.closed {
            if let Some(image) = &event.image_path {
                self.forget_cached_image(image);
            }
            self.emit_closed(event.clone());
        }
    }

    fn notify(self: &Rc<Self>, params: &glib::Variant) -> Result<u32, String> {
        let notify_params: NotifyParams = params
            .get()
            .ok_or_else(|| "invalid Notify arguments".to_owned())?;
        let (app_name, replaces_id, app_icon, summary, body, actions, hints, expire_timeout_ms) =
            notify_params;
        let parsed_actions = parse_actions(&actions);
        let id = self.store.borrow().peek_id(replaces_id);
        let (mut parsed, image_data) = parse_hints(&hints);
        if let Some((width, height, rgba)) = image_data {
            let cache = crate::protocol::encode_rgba_cache(width, height, &rgba);
            if self.write_cached_image(id, &cache) {
                parsed.image_path = Some(self.image_path(id).to_string_lossy().into_owned());
            } else {
                eprintln!("Notification {id}: failed to cache image-data");
            }
        }
        let incoming = NewNotification {
            replaces_id,
            app_name,
            app_icon,
            summary,
            body,
            actions: parsed_actions,
            urgency: parsed.urgency.unwrap_or_default(),
            category: parsed.category,
            desktop_entry: parsed.desktop_entry,
            image_path: parsed.image_path,
            transient: parsed.transient,
            resident: parsed.resident,
            expire_timeout_ms,
        };
        let outcome = self
            .store
            .borrow_mut()
            .notify(incoming, Self::now_ms(), Self::mono_ms());
        self.apply_outcome(&outcome);
        self.reschedule();
        self.changed();
        Ok(outcome.id)
    }

    fn close_notification(self: &Rc<Self>, id: u32) {
        if let Some(event) = self.store.borrow_mut().close_by_call(id) {
            self.report_closed(event);
            self.reschedule();
            self.changed();
        }
    }

    fn dismiss(self: &Rc<Self>, id: u32) {
        if let Some(event) = self.store.borrow_mut().dismiss(id) {
            self.report_closed(event);
            self.reschedule();
            self.changed();
        }
    }

    fn dismiss_all(self: &Rc<Self>) {
        let events = self.store.borrow_mut().dismiss_all();
        for event in events {
            self.report_closed(event);
        }
        self.reschedule();
        self.changed();
    }

    fn expire_popup(self: &Rc<Self>, id: u32) {
        let (changed, event) = self.store.borrow_mut().expire_popup(id);
        if changed {
            if let Some(event) = event {
                self.report_closed(event);
            }
            self.reschedule();
            self.changed();
        }
    }

    fn invoke_action(self: &Rc<Self>, id: u32, key: &str) {
        let result = self.store.borrow_mut().invoke_action(id, key);
        if let Some((_, closed)) = result {
            self.emit_action_invoked(id, key);
            if let Some(event) = closed {
                self.report_closed(event);
            }
            self.reschedule();
            self.changed();
        }
    }

    fn set_dnd(self: &Rc<Self>, enabled: bool) {
        if self.store.borrow_mut().set_dnd(enabled) {
            self.reschedule();
            self.changed();
        }
    }

    fn toggle_dnd(self: &Rc<Self>) -> bool {
        let enabled = self.store.borrow_mut().toggle_dnd();
        self.reschedule();
        self.changed();
        enabled
    }

    fn report_closed(&self, event: ClosedEvent) {
        if let Some(image) = &event.image_path {
            self.forget_cached_image(image);
        }
        self.emit_closed(event);
    }

    fn emit_closed(&self, event: ClosedEvent) {
        let _ = self.bus.emit_signal(
            None,
            FDO_PATH,
            FDO_IFACE,
            "NotificationClosed",
            Some(&(event.id, event.reason).to_variant()),
        );
    }

    fn emit_action_invoked(&self, id: u32, key: &str) {
        let _ = self.bus.emit_signal(
            None,
            FDO_PATH,
            FDO_IFACE,
            "ActionInvoked",
            Some(&(id, key).to_variant()),
        );
    }

    fn changed(&self) {
        let (dnd, count) = {
            let store = self.store.borrow();
            (store.dnd(), store.count())
        };
        let _ = self
            .bus
            .emit_signal(None, ASTAL_PATH, ASTAL_IFACE, "Changed", None);
        let changed: HashMap<&str, glib::Variant> = [
            ("Dnd", dnd.to_variant()),
            ("Count", (count as u32).to_variant()),
        ]
        .into_iter()
        .collect();
        let invalidated: Vec<&str> = Vec::new();
        let _ = self.bus.emit_signal(
            None,
            ASTAL_PATH,
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
            Some(&(ASTAL_IFACE, changed, invalidated).to_variant()),
        );
    }

    fn cancel_timer(&self) {
        if let Some(source) = self.timer.take() {
            source.remove();
        }
    }

    fn reschedule(self: &Rc<Self>) {
        self.cancel_timer();
        let Some(at) = self.store.borrow().next_expiry_ms() else {
            return;
        };
        let delay_ms = at.saturating_sub(Self::mono_ms()).min(u32::MAX as u64) as u32;
        let this = Rc::downgrade(self);
        self.timer.set(Some(glib::timeout_add_local_once(
            Duration::from_millis(delay_ms as u64),
            move || {
                if let Some(this) = this.upgrade() {
                    this.tick();
                }
            },
        )));
    }

    fn tick(self: &Rc<Self>) {
        self.timer.set(None);
        let (changed, events) = self.store.borrow_mut().expire_due(Self::mono_ms());
        for event in events {
            self.report_closed(event);
        }
        self.reschedule();
        if changed {
            self.changed();
        }
    }

    fn shutdown(&self) {
        self.exit_code.set(if self.owns_fdo.get() { 0 } else { 1 });
        self.stop();
    }

    fn terminate(&self) {
        self.exit_code.set(0);
        self.stop();
    }

    fn stop(&self) {
        self.cancel_timer();
        self.cleanup_images();
        self.main_loop.quit();
    }

    fn name_lost(&self, name: &str) {
        if name == FDO_BUS {
            if self.owns_fdo.get() {
                eprintln!("Lost org.freedesktop.Notifications ownership, exiting");
            } else {
                eprintln!(
                    "org.freedesktop.Notifications is already owned by another notification daemon"
                );
            }
            self.shutdown();
        } else {
            eprintln!("Lost {ASTAL_BUS} ownership");
        }
    }
}

pub struct Daemon {
    inner: Rc<Inner>,
    _registrations: [gio::RegistrationId; 2],
    _owners: [gio::OwnerId; 2],
}

impl Daemon {
    pub fn new(options: DaemonOptions, main_loop: glib::MainLoop) -> Result<Self, glib::Error> {
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let inner = Inner::new(bus.clone(), &options, main_loop);
        let fdo_info = gio::DBusNodeInfo::for_xml(FDO_XML)?
            .lookup_interface(FDO_IFACE)
            .unwrap();
        let astal_info = gio::DBusNodeInfo::for_xml(ASTAL_XML)?
            .lookup_interface(ASTAL_IFACE)
            .unwrap();
        let fdo = inner.clone();
        let fdo_registration = bus
            .register_object(FDO_PATH, &fdo_info)
            .method_call(move |_, _, _, _, method, params, invocation| match method {
                "GetCapabilities" => {
                    let capabilities = vec!["actions", "body", "icon-static", "persistence"];
                    invocation.return_value(Some(&(capabilities,).to_variant()));
                }
                "GetServerInformation" => invocation.return_value(Some(
                    &("astal-notifd", "Oprain", env!("CARGO_PKG_VERSION"), "1.2").to_variant(),
                )),
                "Notify" => match fdo.notify(&params) {
                    Ok(id) => invocation.return_value(Some(&(id,).to_variant())),
                    Err(error) => invocation
                        .return_dbus_error("org.freedesktop.DBus.Error.InvalidArgs", &error),
                },
                "CloseNotification" => match params.get::<(u32,)>() {
                    Some((id,)) => {
                        fdo.close_notification(id);
                        invocation.return_value(None);
                    }
                    None => invocation.return_dbus_error(
                        "org.freedesktop.DBus.Error.InvalidArgs",
                        "expected a notification id",
                    ),
                },
                _ => invocation.return_dbus_error(
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "Unknown notification method",
                ),
            })
            .build()?;
        let state = inner.clone();
        let props = inner.clone();
        let astal_registration = bus
            .register_object(ASTAL_PATH, &astal_info)
            .method_call(move |_, _, _, _, method, params, invocation| match method {
                "GetSnapshot" => {
                    let json = serde_json::to_string(&state.store.borrow().snapshot())
                        .unwrap_or_else(|_| "{}".into());
                    invocation.return_value(Some(&(json,).to_variant()));
                }
                "Dismiss" => {
                    if let Some((id,)) = params.get::<(u32,)>() {
                        state.dismiss(id);
                    }
                    invocation.return_value(None);
                }
                "DismissAll" => {
                    state.dismiss_all();
                    invocation.return_value(None);
                }
                "ExpirePopup" => {
                    if let Some((id,)) = params.get::<(u32,)>() {
                        state.expire_popup(id);
                    }
                    invocation.return_value(None);
                }
                "InvokeAction" => {
                    if let Some((id, key)) = params.get::<(u32, String)>() {
                        state.invoke_action(id, &key);
                    }
                    invocation.return_value(None);
                }
                "SetDnd" => {
                    if let Some((enabled,)) = params.get::<(bool,)>() {
                        state.set_dnd(enabled);
                    }
                    invocation.return_value(None);
                }
                "ToggleDnd" => {
                    let enabled = state.toggle_dnd();
                    invocation.return_value(Some(&(enabled,).to_variant()));
                }
                "ToggleCenter" => {
                    let _ = state.bus.emit_signal(
                        None,
                        ASTAL_PATH,
                        ASTAL_IFACE,
                        "CenterToggleRequested",
                        None,
                    );
                    invocation.return_value(None);
                }
                _ => invocation.return_dbus_error(
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "Unknown astal-notifd method",
                ),
            })
            .property(move |_, _, _, _, key| match key {
                "Dnd" => props.store.borrow().dnd().to_variant(),
                "Count" => (props.store.borrow().count() as u32).to_variant(),
                _ => 0_u32.to_variant(),
            })
            .build()?;
        let owners = [FDO_BUS, ASTAL_BUS].map(|name| {
            let flags = if options.replace {
                gio::BusNameOwnerFlags::REPLACE | gio::BusNameOwnerFlags::ALLOW_REPLACEMENT
            } else {
                gio::BusNameOwnerFlags::NONE
            };
            let acquired = inner.clone();
            let lost = inner.clone();
            let lost_name = name;
            gio::bus_own_name_on_connection(
                &bus,
                name,
                flags,
                move |_, _| {
                    if lost_name == FDO_BUS {
                        acquired.owns_fdo.set(true);
                    }
                },
                move |_, _| lost.name_lost(lost_name),
            )
        });
        inner.changed();
        inner.reschedule();
        for signum in [libc_signal::SIGTERM, libc_signal::SIGINT] {
            let weak = Rc::downgrade(&inner);
            glib::unix_signal_add_local(signum, move || {
                if let Some(inner) = weak.upgrade() {
                    inner.terminate();
                }
                glib::ControlFlow::Break
            });
        }
        Ok(Self {
            inner,
            _registrations: [fdo_registration, astal_registration],
            _owners: owners,
        })
    }

    pub fn exit_code(&self) -> i32 {
        self.inner.exit_code.get()
    }
}

fn parse_actions(actions: &[String]) -> Vec<NotificationAction> {
    actions
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| NotificationAction {
            key: pair[0].clone(),
            label: pair[1].clone(),
        })
        .collect()
}

fn parse_hints(
    hints: &HashMap<String, glib::Variant>,
) -> (ParsedHints, Option<(u32, u32, Vec<u8>)>) {
    let mut parsed = ParsedHints::default();
    if let Some(urgency) = hints.get("urgency") {
        parsed.urgency = if let Some(byte) = urgency.get::<u8>() {
            Some(Urgency::from_byte(byte))
        } else {
            urgency
                .get::<i32>()
                .map(|value| Urgency::from_byte(value.clamp(0, 255) as u8))
                .or_else(|| {
                    urgency
                        .get::<u32>()
                        .map(|value| Urgency::from_byte(value.min(255) as u8))
                })
        };
    }
    if let Some(category) = hints.get("category").and_then(|variant| variant.str()) {
        parsed.category = Some(category.to_owned());
    }
    if let Some(entry) = hints.get("desktop-entry").and_then(|variant| variant.str()) {
        parsed.desktop_entry = Some(entry.to_owned());
    }
    if let Some(value) = hints
        .get("transient")
        .and_then(|variant| variant.get::<bool>())
    {
        parsed.transient = value;
    }
    if let Some(value) = hints
        .get("resident")
        .and_then(|variant| variant.get::<bool>())
    {
        parsed.resident = value;
    }
    if let Some(path) = hints
        .get("image-path")
        .or_else(|| hints.get("image_path"))
        .and_then(|variant| variant.str())
        .filter(|path| !path.is_empty())
    {
        parsed.image_path = Some(path.to_owned());
    }
    let image_data = hints
        .get("image-data")
        .or_else(|| hints.get("image_data"))
        .or_else(|| hints.get("icon_data"))
        .and_then(parse_image_data);
    (parsed, image_data)
}

pub fn parse_image_data(value: &glib::Variant) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height, rowstride, has_alpha, bits, channels, data): (
        i32,
        i32,
        i32,
        bool,
        i32,
        i32,
        Vec<u8>,
    ) = value.get()?;
    if !(1..=MAX_IMAGE_SIDE as i32).contains(&width)
        || !(1..=MAX_IMAGE_SIDE as i32).contains(&height)
        || bits != 8
        || !matches!(channels, 3 | 4)
        || has_alpha != (channels == 4)
        || rowstride < width * channels
    {
        return None;
    }
    let stride = rowstride as usize;
    let line = (width * channels) as usize;
    let expected = line.saturating_add((height as usize).saturating_sub(1).saturating_mul(stride));
    let max_bytes = stride.checked_mul(height as usize)?;
    if data.len() < expected || data.len() > max_bytes {
        return None;
    }
    let channels = channels as usize;
    let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for row in 0..height as usize {
        let start = row * stride;
        for column in 0..width as usize {
            let pixel = &data[start + column * channels..start + column * channels + channels];
            rgba.extend_from_slice(&[
                pixel[0],
                pixel[1],
                pixel[2],
                if channels == 4 { pixel[3] } else { 255 },
            ]);
        }
    }
    Some((width as u32, height as u32, rgba))
}

pub fn image_cache_dir() -> PathBuf {
    glib::user_runtime_dir().join("astal-notifd").join("images")
}

mod libc_signal {
    pub const SIGINT: i32 = 2;
    pub const SIGTERM: i32 = 15;
}

fn cached_image_path(images_dir: &Path, id: u32) -> PathBuf {
    images_dir.join(format!("{id}.{IMAGE_EXTENSION}"))
}

fn ensure_images_dir(images_dir: &Path) -> bool {
    if !images_dir.is_dir() {
        let parent = images_dir.parent().unwrap_or(Path::new("/"));
        if !parent.is_dir() && fs::create_dir_all(parent).is_err() {
            return false;
        }
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        let _ = fs::create_dir(images_dir);
    }
    images_dir.is_dir()
        && fs::set_permissions(images_dir, fs::Permissions::from_mode(0o700)).is_ok()
}

fn write_cached_file(images_dir: &Path, id: u32, bytes: &[u8]) -> Option<PathBuf> {
    if !ensure_images_dir(images_dir) {
        return None;
    }
    let path = cached_image_path(images_dir, id);
    let temporary = images_dir.join(format!(".{id}.{IMAGE_EXTENSION}.tmp"));
    let stored = fs::write(&temporary, bytes).is_ok()
        && fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)).is_ok()
        && fs::rename(&temporary, &path).is_ok();
    if stored {
        Some(path)
    } else {
        let _ = fs::remove_file(&temporary);
        None
    }
}

fn is_our_cached_image(path: &str, images_dir: &Path) -> bool {
    let path = Path::new(path);
    path.parent().is_some_and(|parent| parent == images_dir)
        && path
            .extension()
            .is_some_and(|extension| extension == IMAGE_EXTENSION)
}

pub fn ctl_call(method: &str, params: &glib::Variant) -> Result<glib::Variant, glib::Error> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    bus.call_sync(
        Some(ASTAL_BUS),
        ASTAL_PATH,
        ASTAL_IFACE,
        method,
        Some(params),
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CLOSED_CALL, CLOSED_DISMISSED, CLOSED_UNDEFINED};

    fn image_data_variant(width: i32, height: i32, has_alpha: bool, data: &[u8]) -> glib::Variant {
        let channels = if has_alpha { 4 } else { 3 };
        (
            width,
            height,
            width * channels,
            has_alpha,
            8,
            channels,
            data,
        )
            .to_variant()
    }

    #[test]
    fn parses_rgb_and_rgba_image_data() {
        let rgba = image_data_variant(2, 1, true, &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            parse_image_data(&rgba),
            Some((2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]))
        );
        let rgb = image_data_variant(2, 1, false, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(
            parse_image_data(&rgb),
            Some((2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255]))
        );
    }

    #[test]
    fn rejects_oversized_mismatched_or_zero_image_data() {
        assert_eq!(
            parse_image_data(&image_data_variant(0, 1, false, &[1, 2, 3])),
            None
        );
        assert_eq!(
            parse_image_data(&image_data_variant(1025, 1, false, &vec![0; 1025 * 3])),
            None
        );
        assert_eq!(
            parse_image_data(&image_data_variant(1, 1, false, &[1, 2])),
            None
        );
        assert_eq!(
            parse_image_data(&image_data_variant(1, 1, true, &[1, 2, 3, 4, 5])),
            None
        );
        assert_eq!(
            parse_image_data(&(1, 1, 3, false, 6, 3, vec![1u8, 2, 3]).to_variant()),
            None
        );
    }

    #[test]
    fn hint_parsing_handles_urgency_bytes_ints_and_action_pairing() {
        let mut hints = HashMap::new();
        hints.insert("urgency".into(), 2_u8.to_variant());
        hints.insert("transient".into(), true.to_variant());
        hints.insert("image-path".into(), "/tmp/icon.png".to_variant());
        let (parsed, image) = parse_hints(&hints);
        assert_eq!(parsed.urgency, Some(Urgency::Critical));
        assert!(parsed.transient);
        assert_eq!(parsed.image_path.as_deref(), Some("/tmp/icon.png"));
        assert_eq!(image, None);
        hints.insert("urgency".into(), 7_i32.to_variant());
        assert_eq!(parse_hints(&hints).0.urgency, Some(Urgency::Normal));
        let actions = parse_actions(&["default".into(), "Open".into(), "dangling".into()]);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].key, "default");
    }

    #[test]
    fn rejects_unknown_urgency_variant() {
        let hints = HashMap::from([("urgency".into(), "high".to_variant())]);
        let (parsed, _) = parse_hints(&hints);
        assert_eq!(parsed.urgency, None);
    }

    #[test]
    fn cached_images_are_private_and_unwritable_paths_fail() {
        let root = std::env::temp_dir().join(format!("astal-notifd-test-{}", std::process::id()));
        let images = root.join("images");
        let path = write_cached_file(&images, 7, b"ASTL").unwrap();
        assert_eq!(path, images.join(format!("7.{IMAGE_EXTENSION}")));
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&images), 0o700);
        assert_eq!(fs::read(&path).unwrap(), b"ASTL");
        let blocker = root.join("file");
        fs::write(&blocker, b"").unwrap();
        assert_eq!(write_cached_file(&blocker.join("images"), 1, b"x"), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn closed_reason_constants_are_stable() {
        assert_eq!(
            (
                CLOSED_EXPIRED,
                CLOSED_DISMISSED,
                CLOSED_CALL,
                CLOSED_UNDEFINED
            ),
            (1, 2, 3, 4)
        );
    }
}
