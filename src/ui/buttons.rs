use gtk::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Buttons {
    order: Vec<u64>,
    rows: BTreeMap<u64, Row>,
}

pub(super) struct Row {
    pub button: gtk::Button,
    pub icon: Option<String>,
    tooltip: Option<String>,
    flags: Flags,
}

#[derive(Default, PartialEq)]
pub(super) struct Flags {
    pub active: bool,
    pub focused: bool,
    pub urgent: bool,
}

impl Row {
    pub fn update(&mut self, tooltip: Option<&str>, flags: Flags) {
        if self.tooltip.as_deref() != tooltip {
            self.button.set_tooltip_text(tooltip);
            self.tooltip = tooltip.map(str::to_owned);
        }
        if self.flags != flags {
            for (class, previous, next) in [
                ("active", self.flags.active, flags.active),
                ("focused", self.flags.focused, flags.focused),
                ("urgent", self.flags.urgent, flags.urgent),
            ] {
                if previous != next {
                    if next {
                        self.button.add_css_class(class);
                    } else {
                        self.button.remove_css_class(class);
                    }
                }
            }
            self.flags = flags;
        }
    }
}

impl Buttons {
    pub fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.order.iter().copied()
    }

    pub fn get(&self, id: u64) -> Option<&gtk::Button> {
        self.rows.get(&id).map(|row| &row.button)
    }

    pub fn row(&mut self, id: u64) -> &mut Row {
        self.rows.get_mut(&id).expect("button was reconciled")
    }

    pub fn invalidate_icons(&mut self) {
        for row in self.rows.values_mut() {
            row.icon = None;
        }
    }

    pub fn reconcile(
        &mut self,
        parent: &gtk::Box,
        ids: impl Iterator<Item = u64> + Clone,
        create: fn(u64) -> gtk::Button,
    ) {
        if ids.clone().eq(self.ids()) {
            return;
        }
        self.order.clear();
        self.order.extend(ids);
        let live: BTreeSet<_> = self.ids().collect();
        self.rows.retain(|id, row| {
            if live.contains(id) {
                return true;
            }
            parent.remove(&row.button);
            false
        });
        let mut previous: Option<gtk::Widget> = None;
        for &id in &self.order {
            let row = self.rows.entry(id).or_insert_with(|| {
                let button = create(id);
                parent.append(&button);
                Row {
                    button,
                    icon: None,
                    tooltip: None,
                    flags: Flags::default(),
                }
            });
            parent.reorder_child_after(&row.button, previous.as_ref());
            previous = Some(row.button.clone().upcast());
        }
    }
}
