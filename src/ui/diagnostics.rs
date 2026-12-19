use super::Bars;
use astal_shell::{
    config::Config,
    geometry::{OutputSize, Placement},
};
use gtk::prelude::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn widget_bounds(
    widget: &impl IsA<gtk::Widget>,
    window: &gtk::ApplicationWindow,
    origin: (f64, f64),
) -> Option<[f64; 4]> {
    let rect = widget.as_ref().compute_bounds(window)?;
    Some([
        origin.0 + f64::from(rect.x()),
        origin.1 + f64::from(rect.y()),
        f64::from(rect.width()),
        f64::from(rect.height()),
    ])
}

fn child_bounds(
    container: &gtk::Box,
    window: &gtk::ApplicationWindow,
    origin: (f64, f64),
    ids: impl Iterator<Item = u64>,
) -> Vec<Value> {
    let mut child = container.first_child();
    ids.map_while(|id| {
        let widget = child.take()?;
        child = widget.next_sibling();
        Some(json!({
            "id": id,
            "bounds": widget_bounds(&widget, window, origin),
            "active": widget.has_css_class("active"),
            "focused": widget.has_css_class("focused"),
        }))
    })
    .collect()
}

fn named_bounds(
    widget: &gtk::Widget,
    window: &gtk::ApplicationWindow,
    origin: (f64, f64),
) -> BTreeMap<String, Option<[f64; 4]>> {
    let mut bounds = BTreeMap::new();
    let name = widget.widget_name();
    if name.starts_with("media-") {
        bounds.insert(name.to_string(), widget_bounds(widget, window, origin));
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        bounds.extend(named_bounds(&widget, window, origin));
    }
    bounds
}

impl Bars {
    pub(super) fn log_layout(
        &mut self,
        output: &str,
        config: &Config,
        connected: bool,
        placement: &Placement,
        size: OutputSize,
    ) {
        let left_origin = (
            f64::from(placement.left),
            f64::from(config.settings.clearance + 2),
        );
        let top_origin = (
            f64::from(placement.horizontal),
            f64::from(placement.vertical),
        );
        let bottom_origin = (
            f64::from(placement.horizontal),
            size.height - f64::from(placement.bottom_vertical + self.bottom.height()),
        );
        let snapshot = json!({
            "output": output,
            "top": [self.top.width(), self.top.height()],
            "panel": [self.top_content.width(), self.top_content.height()],
            "bottom": [self.bottom.width(), self.bottom.height()],
            "left": [self.left.width(), self.left.height()],
            "placement": placement,
            "shown": self.shown,
            "connected": connected,
            "revealDelayMs": config.settings.reveal_delay_ms,
            "clock": self.clock.text().to_string(),
            "workspaceIndicator": {
                "bounds": widget_bounds(&self.workspace_indicator.marker, &self.left, left_origin),
                "visible": self.workspace_indicator.marker.is_visible(),
                "animating": self.workspace_indicator.is_animating(),
            },
            "targets": {
                "workspaces": child_bounds(&self.workspaces, &self.left, left_origin, self.workspace_buttons.ids()),
                "dock": child_bounds(&self.dock, &self.bottom, bottom_origin, self.dock_buttons.ids()),
                "media": named_bounds(self.media.upcast_ref(), &self.top, top_origin),
                "tray": self.tray.first_child().and_then(|widget| widget_bounds(&widget, &self.top, top_origin)),
            },
            "volume": {
                "visible": self.volume.window.is_visible(),
                "label": self.volume.label.text().to_string(),
                "fraction": self.volume.progress.fraction(),
            },
        });
        if snapshot != self.debug_layout {
            eprintln!("layout: {snapshot}");
            self.debug_layout = snapshot;
        }
    }
}
