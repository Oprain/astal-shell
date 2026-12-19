use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputSize {
    pub width: f64,
    pub height: f64,
    pub scale: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Placement {
    pub horizontal: i32,
    pub vertical: i32,
    pub bottom_vertical: i32,
    pub left: i32,
    pub left_width: i32,
    pub card_width: i32,
    pub top_visible: bool,
    pub bottom_visible: bool,
    pub left_visible: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Overview {
    pub horizontal: i32,
    pub card_width: i32,
    side_space: f64,
    gap: f64,
    card_top: f64,
}

impl Overview {
    pub fn new(output: OutputSize, zoom: f64) -> Self {
        let scale = output.scale.max(0.01);
        let zoom = if zoom.is_finite() {
            zoom.clamp(0.0001, 0.75)
        } else {
            0.5
        };
        let rounded = |value: f64| (value * scale).round() / scale;
        let offset = |length: f64| {
            let card = (length * zoom * scale).ceil() / scale;
            rounded((length - card) / 2.)
        };
        let side_space = offset(output.width);
        let horizontal = side_space.ceil() as i32;
        Self {
            horizontal,
            card_width: (output.width - 2. * f64::from(horizontal)).floor().max(0.) as i32,
            side_space,
            gap: rounded(output.height * 0.1 * zoom).max(1. / scale),
            card_top: offset(output.height),
        }
    }

    pub fn place(
        self,
        top_height: i32,
        bottom_height: i32,
        left_width: i32,
        clearance: i32,
    ) -> Placement {
        let edge = f64::from(clearance.max(0));
        let gap_start = self.card_top - self.gap;
        let margin = |height: i32| {
            let height = f64::from(height.max(0));
            let start = (gap_start + (self.gap - height) / 2.).ceil().max(0.);
            let fits = start >= edge
                && start >= gap_start + edge
                && start + height <= self.card_top - edge;
            (start as i32, fits)
        };
        let (top, top_visible) = margin(top_height);
        let (bottom, bottom_visible) = margin(bottom_height);
        Placement {
            horizontal: self.horizontal,
            vertical: top,
            bottom_vertical: bottom,
            left: edge.ceil() as i32,
            left_width,
            card_width: self.card_width,
            top_visible,
            bottom_visible,
            left_visible: f64::from(left_width) + 2. * edge + 1. <= self.side_space,
        }
    }
}

pub fn place(
    output: OutputSize,
    zoom: f64,
    top_height: i32,
    bottom_height: i32,
    left_width: i32,
    clearance: i32,
) -> Placement {
    Overview::new(output, zoom).place(top_height, bottom_height, left_width, clearance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fitting_uses_the_width_between_rounded_margins() {
        let overview = Overview::new(
            OutputSize {
                width: 2256.,
                height: 1504.,
                scale: 1.25,
            },
            0.625,
        );
        let placement = overview.place(48, 52, 20, 3);
        assert_eq!(overview.card_width, 1408);
        assert_eq!(overview.card_width, placement.card_width);
        assert_eq!(placement.card_width + 2 * placement.horizontal, 2256);
    }

    #[test]
    fn bars_never_intersect_workspace_cards_at_mixed_scales() {
        for (w, h, scale) in [
            (1920., 1080., 1.),
            (1536., 864., 1.25),
            (2560., 1440., 1.5),
            (1080., 1920., 2.),
            (800., 600., 1.),
        ] {
            for zoom in [0.1, 0.35, 0.5, 0.6, 0.75, 1.] {
                let p = place(
                    OutputSize {
                        width: w,
                        height: h,
                        scale,
                    },
                    zoom,
                    48,
                    52,
                    20,
                    3,
                );
                let z = zoom.clamp(0.0001, 0.75);
                let card_h = (h * z * scale).ceil() / scale;
                let y = (((h - card_h) / 2.) * scale).round() / scale;
                let gap = ((h * 0.1 * z * scale).round() / scale).max(1. / scale);
                if p.top_visible {
                    assert!(f64::from(p.vertical) >= y - gap + 3. - 1e-6);
                    assert!(f64::from(p.vertical + 48) <= y - 3. + 1e-6);
                }
                if p.bottom_visible {
                    assert!(f64::from(p.bottom_vertical) >= y - gap + 3. - 1e-6);
                    assert!(f64::from(p.bottom_vertical + 52) <= y - 3. + 1e-6);
                }
                if p.left_visible {
                    assert!(f64::from(p.left + p.left_width) < f64::from(p.horizontal));
                }
            }
        }
    }

    #[test]
    fn small_gap_hides_bars_instead_of_overlapping() {
        let p = place(
            OutputSize {
                width: 1280.,
                height: 720.,
                scale: 1.,
            },
            0.5,
            48,
            52,
            20,
            3,
        );
        assert!(!p.top_visible);
        assert!(!p.bottom_visible);
        assert!(p.left_visible);
    }

    #[test]
    fn oversized_content_only_hides_its_own_bar() {
        let output = OutputSize {
            width: 1920.,
            height: 1080.,
            scale: 1.,
        };
        let tall_media = place(output, 0.5, 512, 32, 20, 3);
        assert!(!tall_media.top_visible);
        assert!(tall_media.bottom_visible);
        assert!(tall_media.left_visible);

        let tall_dock = place(output, 0.5, 32, 512, 20, 3);
        assert!(tall_dock.top_visible);
        assert!(!tall_dock.bottom_visible);
    }

    #[test]
    fn uses_niris_zoom_limit_and_handles_nan() {
        let o = OutputSize {
            width: 1920.,
            height: 1080.,
            scale: 1.,
        };
        assert_eq!(place(o, 1., 40, 40, 20, 3), place(o, 0.75, 40, 40, 20, 3));
        assert_eq!(
            place(o, f64::NAN, 40, 40, 20, 3),
            place(o, 0.5, 40, 40, 20, 3)
        );
    }
}
