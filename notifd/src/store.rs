use crate::protocol::{
    CLOSED_CALL, CLOSED_DISMISSED, CLOSED_EXPIRED, IMAGE_EXTENSION, NotifdSnapshot,
    NotificationAction, NotificationRecord, Urgency,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewNotification {
    pub replaces_id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<NotificationAction>,
    pub urgency: Urgency,
    pub category: Option<String>,
    pub desktop_entry: Option<String>,
    pub image_path: Option<String>,
    pub transient: bool,
    pub resident: bool,
    pub expire_timeout_ms: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreConfig {
    pub default_timeout_ms: u64,
    pub max_history: usize,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            default_timeout_ms: 5000,
            max_history: 100,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifyOutcome {
    pub id: u32,
    pub popup_expires_at_ms: Option<u64>,
    pub evicted: Vec<(u32, Option<String>)>,
    pub replaced_image: Option<String>,
    pub closed: Option<ClosedEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedEvent {
    pub id: u32,
    pub reason: u32,
    pub image_path: Option<String>,
}

struct Entry {
    record: NotificationRecord,
    expires_at: Option<u64>,
}

pub struct Store {
    config: StoreConfig,
    entries: Vec<Entry>,
    next_id: u32,
    dnd: bool,
}

fn is_cached_image(path: Option<&str>) -> bool {
    path.is_some_and(|path| path.ends_with(&format!(".{IMAGE_EXTENSION}")))
}

impl Store {
    pub fn new(config: StoreConfig) -> Self {
        Self {
            config,
            entries: Vec::new(),
            next_id: 1,
            dnd: false,
        }
    }

    fn position(&self, id: u32) -> Option<usize> {
        self.entries.iter().position(|entry| entry.record.id == id)
    }

    fn candidate(&self) -> (u32, u32) {
        let mut id = self.next_id.max(1);
        loop {
            let next = if id == u32::MAX { 1 } else { id + 1 };
            if self.position(id).is_none() {
                return (id, next);
            }
            id = next;
        }
    }

    pub fn peek_id(&self, replaces_id: u32) -> u32 {
        if replaces_id != 0 && self.position(replaces_id).is_some() {
            replaces_id
        } else {
            self.candidate().0
        }
    }

    fn deadline(&self, record: &NotificationRecord, now_ms: u64) -> Option<u64> {
        if !record.popped_up {
            return None;
        }
        match record.expire_timeout_ms {
            0 => None,
            timeout if timeout > 0 => Some(now_ms.saturating_add(timeout as u64)),
            _ if record.urgency == Urgency::Critical || self.config.default_timeout_ms == 0 => None,
            _ => Some(now_ms.saturating_add(self.config.default_timeout_ms)),
        }
    }

    pub fn notify(
        &mut self,
        incoming: NewNotification,
        now_unix_ms: u64,
        now_mono_ms: u64,
    ) -> NotifyOutcome {
        let existing = self
            .position(incoming.replaces_id)
            .map(|index| self.entries.remove(index));
        let id = match &existing {
            Some(entry) => entry.record.id,
            None => {
                let (id, next) = self.candidate();
                self.next_id = next;
                id
            }
        };
        let replaced_image = existing
            .map(|entry| entry.record.image_path)
            .filter(|old| {
                is_cached_image(old.as_deref()) && old.as_deref() != incoming.image_path.as_deref()
            })
            .flatten();
        let suppressed = self.dnd && incoming.urgency != Urgency::Critical;
        let record = NotificationRecord {
            id,
            app_name: incoming.app_name,
            app_icon: incoming.app_icon,
            summary: incoming.summary,
            body: incoming.body,
            actions: incoming.actions,
            urgency: incoming.urgency,
            category: incoming.category,
            desktop_entry: incoming.desktop_entry,
            image_path: incoming.image_path,
            transient: incoming.transient,
            resident: incoming.resident,
            expire_timeout_ms: incoming.expire_timeout_ms,
            created_at_unix_ms: now_unix_ms,
            popped_up: !suppressed,
        };
        if suppressed && record.transient {
            return NotifyOutcome {
                id,
                popup_expires_at_ms: None,
                evicted: Vec::new(),
                replaced_image,
                closed: Some(ClosedEvent {
                    id,
                    reason: CLOSED_EXPIRED,
                    image_path: record.image_path,
                }),
            };
        }
        let expires_at = self.deadline(&record, now_mono_ms);
        self.entries.insert(0, Entry { record, expires_at });
        let mut evicted = Vec::new();
        while self.entries.len() > self.config.max_history.max(1) {
            let index = (1..self.entries.len())
                .rev()
                .find(|index| self.entries[*index].record.urgency != Urgency::Critical)
                .unwrap_or(self.entries.len() - 1);
            let entry = self.entries.remove(index);
            evicted.push((entry.record.id, entry.record.image_path));
        }
        NotifyOutcome {
            id,
            popup_expires_at_ms: expires_at,
            evicted,
            replaced_image,
            closed: None,
        }
    }

    fn remove(&mut self, id: u32, reason: u32) -> Option<ClosedEvent> {
        let entry = self.entries.remove(self.position(id)?);
        Some(ClosedEvent {
            id,
            reason,
            image_path: entry.record.image_path,
        })
    }

    pub fn close_by_call(&mut self, id: u32) -> Option<ClosedEvent> {
        self.remove(id, CLOSED_CALL)
    }

    pub fn dismiss(&mut self, id: u32) -> Option<ClosedEvent> {
        self.remove(id, CLOSED_DISMISSED)
    }

    pub fn dismiss_all(&mut self) -> Vec<ClosedEvent> {
        self.entries
            .drain(..)
            .map(|entry| ClosedEvent {
                id: entry.record.id,
                reason: CLOSED_DISMISSED,
                image_path: entry.record.image_path,
            })
            .collect()
    }

    pub fn expire_popup(&mut self, id: u32) -> (bool, Option<ClosedEvent>) {
        let Some(index) = self.position(id) else {
            return (false, None);
        };
        if self.entries[index].record.transient {
            return (true, self.remove(id, CLOSED_EXPIRED));
        }
        let entry = &mut self.entries[index];
        let changed = entry.record.popped_up || entry.expires_at.is_some();
        entry.record.popped_up = false;
        entry.expires_at = None;
        (changed, None)
    }

    pub fn expire_due(&mut self, now_mono_ms: u64) -> (bool, Vec<ClosedEvent>) {
        let due: Vec<u32> = self
            .entries
            .iter()
            .filter(|entry| entry.expires_at.is_some_and(|at| at <= now_mono_ms))
            .map(|entry| entry.record.id)
            .collect();
        let mut changed = false;
        let mut closed = Vec::new();
        for id in due {
            let (modified, event) = self.expire_popup(id);
            changed |= modified;
            closed.extend(event);
        }
        (changed, closed)
    }

    pub fn next_expiry_ms(&self) -> Option<u64> {
        self.entries
            .iter()
            .filter_map(|entry| entry.expires_at)
            .min()
    }

    pub fn invoke_action(
        &mut self,
        id: u32,
        action_key: &str,
    ) -> Option<(bool, Option<ClosedEvent>)> {
        let index = self.position(id)?;
        let entry = &mut self.entries[index];
        if !entry
            .record
            .actions
            .iter()
            .any(|action| action.key == action_key)
        {
            return None;
        }
        if entry.record.resident {
            entry.record.popped_up = false;
            entry.expires_at = None;
            return Some((true, None));
        }
        Some((true, self.remove(id, CLOSED_DISMISSED)))
    }

    pub fn set_dnd(&mut self, enabled: bool) -> bool {
        if self.dnd == enabled {
            return false;
        }
        self.dnd = enabled;
        if enabled {
            for entry in &mut self.entries {
                if entry.record.popped_up && entry.record.urgency != Urgency::Critical {
                    entry.record.popped_up = false;
                    entry.expires_at = None;
                }
            }
        }
        true
    }

    pub fn toggle_dnd(&mut self) -> bool {
        self.set_dnd(!self.dnd);
        self.dnd
    }

    pub fn dnd(&self) -> bool {
        self.dnd
    }

    pub fn count(&self) -> usize {
        self.entries.len()
    }

    pub fn active_popup_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.record.popped_up)
            .count()
    }

    pub fn snapshot(&self) -> NotifdSnapshot {
        NotifdSnapshot {
            dnd: self.dnd,
            notifications: self
                .entries
                .iter()
                .map(|entry| entry.record.clone())
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(max_history: usize) -> Store {
        Store::new(StoreConfig {
            default_timeout_ms: 5000,
            max_history,
        })
    }

    fn note(summary: &str) -> NewNotification {
        NewNotification {
            summary: summary.into(),
            expire_timeout_ms: -1,
            ..NewNotification::default()
        }
    }

    fn action(key: &str) -> NotificationAction {
        NotificationAction {
            key: key.into(),
            label: key.into(),
        }
    }

    #[test]
    fn ids_are_monotonic_wrap_and_skip_live_ids() {
        let mut store = store(10);
        assert_eq!(store.notify(note("a"), 0, 0).id, 1);
        assert_eq!(store.peek_id(0), 2);
        assert_eq!(store.notify(note("b"), 0, 0).id, 2);
        store.next_id = u32::MAX;
        assert_eq!(store.notify(note("c"), 0, 0).id, u32::MAX);
        assert_eq!(store.notify(note("d"), 0, 0).id, 3);
        assert_eq!(store.peek_id(1), 1);
        assert_eq!(store.peek_id(99), 4);
    }

    #[test]
    fn replaces_in_place_moves_to_front_and_reports_stale_cached_image() {
        let mut store = store(10);
        let first = store.notify(
            NewNotification {
                image_path: Some("/run/x/1.astalrgba".into()),
                ..note("old")
            },
            0,
            0,
        );
        store.notify(note("other"), 0, 0);
        let replaced = store.notify(
            NewNotification {
                replaces_id: first.id,
                ..note("new")
            },
            10,
            10,
        );
        assert_eq!(replaced.id, first.id);
        assert_eq!(
            replaced.replaced_image.as_deref(),
            Some("/run/x/1.astalrgba")
        );
        assert!(replaced.evicted.is_empty());
        let snapshot = store.snapshot();
        assert_eq!(snapshot.notifications.len(), 2);
        assert_eq!(snapshot.notifications[0].summary, "new");
        assert_eq!(snapshot.notifications[0].id, first.id);
        let same = store.notify(
            NewNotification {
                replaces_id: first.id,
                image_path: Some("/run/x/1.astalrgba".into()),
                ..note("again")
            },
            20,
            20,
        );
        assert_eq!(same.replaced_image, None);
        let fresh = store.notify(
            NewNotification {
                replaces_id: 77,
                ..note("fresh")
            },
            20,
            20,
        );
        assert_eq!(fresh.id, 3);
    }

    #[test]
    fn timeouts_follow_the_specification() {
        let mut store = store(10);
        assert_eq!(
            store.notify(note("default"), 100, 100).popup_expires_at_ms,
            Some(5100)
        );
        let explicit = NewNotification {
            expire_timeout_ms: 250,
            ..note("explicit")
        };
        assert_eq!(
            store.notify(explicit, 100, 100).popup_expires_at_ms,
            Some(350)
        );
        let sticky = NewNotification {
            expire_timeout_ms: 0,
            ..note("sticky")
        };
        assert_eq!(store.notify(sticky, 100, 100).popup_expires_at_ms, None);
        let critical = NewNotification {
            urgency: Urgency::Critical,
            ..note("battery")
        };
        assert_eq!(store.notify(critical, 100, 100).popup_expires_at_ms, None);
        let mut never = Store::new(StoreConfig {
            default_timeout_ms: 0,
            max_history: 10,
        });
        assert_eq!(never.notify(note("never"), 0, 0).popup_expires_at_ms, None);
    }

    #[test]
    fn transient_expiry_removes_while_persistent_stays_in_history() {
        let mut store = store(10);
        let persistent = store.notify(note("persistent"), 0, 0).id;
        let transient = store
            .notify(
                NewNotification {
                    transient: true,
                    expire_timeout_ms: 1000,
                    ..note("transient")
                },
                0,
                0,
            )
            .id;
        assert_eq!(store.next_expiry_ms(), Some(1000));
        assert_eq!(store.expire_due(999), (false, vec![]));
        let (changed, closed) = store.expire_due(1000);
        assert!(changed);
        assert_eq!(
            closed,
            vec![ClosedEvent {
                id: transient,
                reason: CLOSED_EXPIRED,
                image_path: None
            }]
        );
        assert_eq!(store.next_expiry_ms(), Some(5000));
        assert_eq!(store.expire_due(5000), (true, vec![]));
        assert_eq!(store.count(), 1);
        assert_eq!(store.active_popup_count(), 0);
        assert_eq!(store.snapshot().notifications[0].id, persistent);
        assert_eq!(store.next_expiry_ms(), None);
        assert_eq!(store.expire_popup(persistent), (false, None));
        assert_eq!(store.expire_popup(404), (false, None));
    }

    #[test]
    fn actions_respect_resident_hint() {
        let mut store = store(10);
        let resident = store
            .notify(
                NewNotification {
                    resident: true,
                    actions: vec![action("default")],
                    ..note("resident")
                },
                0,
                0,
            )
            .id;
        let normal = store
            .notify(
                NewNotification {
                    actions: vec![action("open")],
                    ..note("normal")
                },
                0,
                0,
            )
            .id;
        assert_eq!(store.invoke_action(resident, "missing"), None);
        assert_eq!(store.invoke_action(404, "default"), None);
        assert_eq!(store.invoke_action(resident, "default"), Some((true, None)));
        assert_eq!(store.count(), 2);
        assert_eq!(
            store.invoke_action(normal, "open"),
            Some((
                true,
                Some(ClosedEvent {
                    id: normal,
                    reason: CLOSED_DISMISSED,
                    image_path: None
                })
            ))
        );
        assert_eq!(store.count(), 1);
        assert!(!store.snapshot().notifications[0].popped_up);
    }

    #[test]
    fn dnd_suppresses_non_critical_popups() {
        let mut store = store(10);
        store.notify(note("before"), 0, 0);
        assert!(store.set_dnd(true));
        assert!(!store.set_dnd(true));
        assert_eq!(store.active_popup_count(), 0);
        assert_eq!(store.next_expiry_ms(), None);
        let quiet = store.notify(note("quiet"), 0, 0);
        assert_eq!(quiet.popup_expires_at_ms, None);
        let transient = store.notify(
            NewNotification {
                transient: true,
                image_path: Some("/run/x/9.astalrgba".into()),
                ..note("gone")
            },
            0,
            0,
        );
        assert_eq!(
            transient.closed,
            Some(ClosedEvent {
                id: transient.id,
                reason: CLOSED_EXPIRED,
                image_path: Some("/run/x/9.astalrgba".into())
            })
        );
        store.notify(
            NewNotification {
                urgency: Urgency::Critical,
                ..note("critical")
            },
            0,
            0,
        );
        assert_eq!(store.count(), 3);
        assert_eq!(store.active_popup_count(), 1);
        assert!(!store.toggle_dnd());
        assert!(store.toggle_dnd());
        assert!(store.dnd());
    }

    #[test]
    fn history_eviction_prefers_oldest_non_critical() {
        let mut store = store(2);
        let critical = store
            .notify(
                NewNotification {
                    urgency: Urgency::Critical,
                    ..note("critical")
                },
                0,
                0,
            )
            .id;
        let normal = store
            .notify(
                NewNotification {
                    image_path: Some("/run/x/2.astalrgba".into()),
                    ..note("normal")
                },
                0,
                0,
            )
            .id;
        let outcome = store.notify(note("newest"), 0, 0);
        assert_eq!(
            outcome.evicted,
            vec![(normal, Some("/run/x/2.astalrgba".into()))]
        );
        let ids: Vec<_> = store
            .snapshot()
            .notifications
            .iter()
            .map(|n| n.id)
            .collect();
        assert_eq!(ids, vec![outcome.id, critical]);
        let mut all_critical = Store::new(StoreConfig {
            default_timeout_ms: 0,
            max_history: 0,
        });
        let critical = NewNotification {
            urgency: Urgency::Critical,
            ..note("c")
        };
        let first = all_critical.notify(critical.clone(), 0, 0).id;
        assert_eq!(
            all_critical.notify(critical, 0, 0).evicted,
            vec![(first, None)]
        );
    }

    #[test]
    fn close_reasons_match_the_call_site() {
        let mut store = store(10);
        let a = store.notify(note("a"), 0, 0).id;
        let b = store.notify(note("b"), 0, 0).id;
        let c = store.notify(note("c"), 0, 0).id;
        assert_eq!(store.close_by_call(a).unwrap().reason, CLOSED_CALL);
        assert_eq!(store.close_by_call(a), None);
        assert_eq!(store.dismiss(b).unwrap().reason, CLOSED_DISMISSED);
        let all = store.dismiss_all();
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].id, all[0].reason), (c, CLOSED_DISMISSED));
        assert_eq!(store.count(), 0);
    }
}
