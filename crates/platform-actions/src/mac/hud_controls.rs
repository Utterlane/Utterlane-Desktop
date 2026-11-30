/// A HUD press has a fixed meaning. In particular, dispatch Stop as Stop even if the take ends before the workspace receives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudAction {
    Record,
    Stop,
    Recents,
    Settings,
    Restore,
    Hide,
    StepScale(bool),
}

/// Set from the controller's current snapshot; the panel never infers a recording state from a click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudCaptureState {
    Unavailable,
    Idle,
    Recording,
}

impl HudCaptureState {
    pub(super) fn allows(self, action: HudAction) -> bool {
        match action {
            HudAction::Record => self == Self::Idle,
            HudAction::Stop => self == Self::Recording,
            _ => true,
        }
    }
}

/// AppKit points, positive y upwards. Assign a shared edge to the display whose top or left edge it is, including the very top row of the desktop.
pub(super) fn contains_pointer([left, bottom, width, height]: [f64; 4], x: f64, y: f64) -> bool {
    left <= x && x < left + width && bottom < y && y <= bottom + height
}

pub(super) const GAP: f64 = 6.0;

pub(super) struct PanelLayout {
    pub frame: [f64; 4],
    pub buttons: Vec<[f64; 2]>,
}

impl PanelLayout {
    /// Apply the preferred scale to AppKit points while keeping child positions in unscaled content coordinates.
    pub(super) fn scaled(
        area: [f64; 4],
        top_left: [f64; 2],
        sizes: &[[f64; 2]],
        status_height: f64,
        preferred: f64,
    ) -> Option<(Self, f64)> {
        let fit = |scale: f64| {
            if !scale.is_finite() || scale <= 0.0 {
                return None;
            }
            let mut layout = Self::fit(
                area.map(|point| point / scale),
                top_left.map(|point| point / scale),
                sizes.iter().copied(),
                status_height,
            )?;
            layout.frame = layout.frame.map(|point| point * scale);
            Some((layout, scale))
        };
        fit(preferred).or_else(|| {
            // A narrow display may need one button per row. Shrink only when wrapping alone cannot fit.
            let width = sizes.iter().map(|size| size[0]).fold(0.0, f64::max) + 2.0 * GAP;
            let height = sizes.iter().map(|size| size[1] + GAP).sum::<f64>() + status_height + 2.0 * GAP;
            fit(preferred.min(area[2] / width).min(area[3] / height) * 0.999)
        })
    }

    /// Lay out controls in reading order in Cocoa points. Reject an unusable work area before moving even the first control.
    pub(super) fn fit(
        area: [f64; 4],
        top_left: [f64; 2],
        sizes: impl IntoIterator<Item = [f64; 2]>,
        status_height: f64,
    ) -> Option<Self> {
        let [left, bottom, available_width, available_height] = area;
        if !area.into_iter().chain(top_left).all(f64::is_finite) || !(status_height > 0.0) {
            return None;
        }
        let mut x = GAP;
        let mut depth = GAP;
        let mut width: f64 = 0.0;
        let mut row_height: f64 = 0.0;
        let mut buttons = Vec::new();
        for [w, h] in sizes {
            if !(w > 0.0 && h > 0.0 && w + 2.0 * GAP <= available_width) {
                return None;
            }
            if x + w + GAP > available_width {
                x = GAP;
                depth += row_height + GAP;
                row_height = 0.0;
            }
            buttons.push([x, depth + h]);
            x += w + GAP;
            width = width.max(x);
            row_height = row_height.max(h);
        }
        let height = depth + row_height + GAP + status_height + GAP;
        if buttons.is_empty() || height > available_height {
            return None;
        }
        for [_, y] in &mut buttons {
            *y = height - *y;
        }
        let x = top_left[0].clamp(left, left + (available_width - width));
        let y = (top_left[1] - height).clamp(bottom, bottom + (available_height - height));
        Some(Self {
            frame: [x, y, width, height],
            buttons,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_or_disabled_controls_cannot_turn_a_late_stop_into_start() {
        assert!(!HudCaptureState::Idle.allows(HudAction::Stop));
        assert!(HudCaptureState::Recording.allows(HudAction::Stop));
        assert!(!HudCaptureState::Recording.allows(HudAction::Record));
        assert!(!HudCaptureState::Unavailable.allows(HudAction::Record));
        assert!(!HudCaptureState::Unavailable.allows(HudAction::Stop));
        assert!(HudCaptureState::Idle.allows(HudAction::Record));
        for action in [
            HudAction::Hide,
            HudAction::Restore,
            HudAction::Recents,
            HudAction::Settings,
            HudAction::StepScale(true),
            HudAction::StepScale(false),
        ] {
            assert!(HudCaptureState::Recording.allows(action));
            assert!(HudCaptureState::Unavailable.allows(action));
        }
    }

    #[test]
    fn scaled_panel_grows_at_its_anchor_and_stays_reachable_on_a_small_monitor() {
        let buttons = [[85.0, 24.0], [75.0, 24.0]];
        let (big, scale) = PanelLayout::scaled(
            [-800., 0., 800., 600.], [-750., 400.], &buttons, 18., 2.,
        ).unwrap();
        assert_eq!(scale, 2.);
        assert_eq!(big.frame, [-750., 280., 356., 120.]);
        assert_eq!(big.buttons, [[6., 30.], [97., 30.]]);
        let (small, scale) = PanelLayout::scaled(
            [-100., 12., 100., 80.], [-20., 13.], &buttons, 18., 3.,
        ).unwrap();
        assert!(scale < 1.);
        let [x, y, width, height] = small.frame;
        assert!(x >= -100. && y >= 12. && x + width <= 0.01 && y + height <= 92.01);
    }

    #[test]
    fn cocoa_monitor_hits_include_top_left_and_exclude_bottom_right() {
        let left = [-1440.0, -120.0, 1440.0, 900.0];
        let main = [0.0, 0.0, 1920.0, 1080.0];
        let above = [0.0, 1080.0, 1600.0, 900.0];
        assert!(contains_pointer(main, 0.0, 1080.0));
        assert!(!contains_pointer(above, 0.0, 1080.0));
        assert!(contains_pointer(above, 0.0, 1980.0));
        assert!(contains_pointer(left, -1440.0, 780.0));
        assert!(!contains_pointer(left, 0.0, 300.0));
        assert!(!contains_pointer(left, -100.0, -120.0));
    }

    #[test]
    fn panel_wraps_at_the_work_area_edge_and_keeps_the_last_button_reachable() {
        let area = [-1200.0, 150.0, 150.0, 950.0];
        let buttons = [[85.0, 24.0], [75.0, 24.0]];
        let layout = PanelLayout::fit(area, [-1055.0, 152.0], buttons, 18.0).unwrap();
        assert_eq!(layout.frame, [-1147.0, 150.0, 97.0, 90.0]);
        assert_eq!(layout.buttons, [[6.0, 60.0], [6.0, 30.0]]);
        assert!(PanelLayout::fit([0.0, 0.0, 96.0, 900.0], [0.0; 2], buttons, 18.0).is_none());
        assert!(PanelLayout::fit([0.0, 0.0, 150.0, 89.0], [0.0; 2], buttons, 18.0).is_none());
    }
}
