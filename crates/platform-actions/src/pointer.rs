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
