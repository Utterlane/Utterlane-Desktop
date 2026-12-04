/// Signed desktop coordinates in pixels, with right and bottom exclusive. Negative origins are normal for monitors left of or above the primary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerAnchor {
    pub x: i32,
    pub y: i32,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PointerAnchor {
    /// Prefer the open space above or below the HUD. Pass coordinates and lengths in the same units as the work area.
    pub(crate) fn adjacent_to(mut self, left: i32, top: i32, bottom: i32, gap: i32, height: i32) -> Self {
        let below = bottom.saturating_add(gap);
        let above = top.saturating_sub(gap);
        let room_below = self.bottom.saturating_sub(below);
        let room_above = above.saturating_sub(self.top);
        self.x = left.max(self.left).min(self.right.saturating_sub(1));
        self.y = if room_below >= height || room_below >= room_above {
            below
        } else {
            above.saturating_sub(height)
        }.max(self.top).min(self.bottom.saturating_sub(1));
        self
    }

    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn appkit_frame(
        &self,
        scale: f64,
        primary_top: f64,
        width: u32,
        height: u32,
    ) -> Option<(f64, f64, f64, f64)> {
        if !scale.is_finite() || scale <= 0.0 || !primary_top.is_finite() {
            return None;
        }
        let (x, y, w, h) = self.placement(
            (f64::from(width) * scale).ceil() as u32,
            (f64::from(height) * scale).ceil() as u32,
        )?;
        // Native frame origins are bottom-left in points; the anchor and its exclusive bounds are top-left in backing pixels.
        Some((
            f64::from(x) / scale,
            primary_top - (f64::from(y) + f64::from(h)) / scale,
            f64::from(w) / scale,
            f64::from(h) / scale,
        ))
    }

    /// Return (x, y, width, height), fitting an undecorated popup into the work area even when its requested size exceeds the monitor. Use the same units for both sizes.
    pub fn placement(self, width: u32, height: u32) -> Option<(i32, i32, u32, u32)> {
        fn fit(point: i32, lo: i32, hi: i32, size: u32) -> Option<(i32, u32)> {
            let extent = u32::try_from(i64::from(hi) - i64::from(lo)).ok()?;
            let size = size.min(extent);
            if size == 0 {
                return None;
            }
            let last = (i64::from(hi) - i64::from(size)) as i32;
            Some((point.clamp(lo, last), size))
        }
        let (x, width) = fit(self.x, self.left, self.right, width)?;
        let (y, height) = fit(self.y, self.top, self.bottom, height)?;
        Some((x, y, width, height))
    }
}
