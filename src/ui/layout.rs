use super::{Bars, Frame};
use astal_shell::{
    config::Config,
    geometry::{OutputSize, Overview},
};
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, LayerShell};

impl Bars {
    pub(super) fn output_size(&mut self, output: &str, frame: &Frame) -> (OutputSize, bool) {
        let state = frame.state;
        let geo = self.monitor.geometry();
        let scale = self.monitor.scale_factor();
        let logical = state.outputs.get(output).and_then(|output| output.logical);
        let geometry = (geo.width(), geo.height(), scale, logical);
        if geometry != self.last_geometry {
            self.panel_dirty = true;
            self.last_geometry = geometry;
            self.waiting_for_outputs = Some(state.output_revision);
            let _ = frame.refresh.send(());
        }
        if self
            .waiting_for_outputs
            .is_some_and(|revision| revision != state.output_revision)
        {
            self.waiting_for_outputs = None;
        }
        let ready = state.connected && self.waiting_for_outputs.is_none() && logical.is_some();
        let size = logical
            .map(|logical| OutputSize {
                width: logical.width as f64,
                height: logical.height as f64,
                scale: logical.scale,
            })
            .unwrap_or(OutputSize {
                width: geo.width() as f64,
                height: geo.height() as f64,
                scale: scale as f64,
            });
        (size, ready)
    }

    fn fit_panel(&self, width: i32) {
        let optional: [&gtk::Widget; 3] = [
            self.metrics.upcast_ref(),
            self.network.upcast_ref(),
            self.media.upcast_ref(),
        ];
        for widget in optional {
            widget.set_visible(true);
        }
        for widget in optional {
            if self.top_content.measure(gtk::Orientation::Horizontal, -1).0 <= width {
                break;
            }
            widget.set_visible(false);
        }
    }

    pub(super) fn layout(
        &mut self,
        output: &str,
        config: &Config,
        size: OutputSize,
        debug: bool,
        connected: bool,
    ) {
        let overview = Overview::new(size, config.overview_zoom);
        let width = overview.card_width;
        if self.panel_dirty {
            self.fit_panel(width);
            self.panel_dirty = false;
        }
        let top_height = self
            .top_content
            .measure(gtk::Orientation::Vertical, width)
            .1;
        let bottom_height = self.dock.measure(gtk::Orientation::Vertical, -1).1;
        let left_width = self
            .workspaces
            .measure(gtk::Orientation::Horizontal, -1)
            .1
            .max(20);
        let placement = overview.place(
            top_height,
            bottom_height,
            left_width,
            config.settings.clearance,
        );
        let margins = (placement, config.settings.clearance);
        if self.margins != Some(margins) {
            self.margins = Some(margins);
            for window in [&self.top, &self.bottom] {
                window.set_margin(Edge::Left, placement.horizontal);
                window.set_margin(Edge::Right, placement.horizontal);
            }
            self.top.set_margin(Edge::Top, placement.vertical);
            self.bottom
                .set_margin(Edge::Bottom, placement.bottom_vertical);
            self.bottom_content.set_max_content_width(width);
            self.left.set_margin(Edge::Left, placement.left);
            self.left.set_default_size(left_width, -1);
            self.left
                .set_margin(Edge::Top, config.settings.clearance + 2);
            self.left
                .set_margin(Edge::Bottom, config.settings.clearance + 2);
        }
        let top_fits = self.top_content.measure(gtk::Orientation::Horizontal, -1).0 <= width;
        self.top
            .set_visible(self.shown && placement.top_visible && top_fits);
        self.bottom
            .set_visible(self.shown && placement.bottom_visible);
        self.left.set_visible(self.shown && placement.left_visible);
        self.workspace_indicator.update(
            self.active_workspace
                .and_then(|id| self.workspace_buttons.get(id)),
        );
        if debug {
            self.log_layout(output, config, connected, &placement, size);
        }
    }
}
