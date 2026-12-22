/// A rectangle in desktop coordinates: top-left origin, y down, in the unit the system reports
/// window positions in.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }

    /// Whether this is a real place on screen. A rectangle that isn't means the position is
    /// unknown, so the caller must cover something larger.
    pub fn is_usable(&self) -> bool {
        [self.x, self.y, self.w, self.h]
            .iter()
            .all(|v| v.is_finite())
            && self.w > 0.0
            && self.h > 0.0
    }

    pub fn intersection(&self, other: &Rect) -> Option<Rect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let overlap = Rect::new(
            x,
            y,
            self.right().min(other.right()) - x,
            self.bottom().min(other.bottom()) - y,
        );
        overlap.is_usable().then_some(overlap)
    }

    /// Whether all of the other rectangle is inside this one.
    pub fn holds(&self, inner: &Rect) -> bool {
        self.is_usable()
            && inner.is_usable()
            && inner.x >= self.x
            && inner.y >= self.y
            && inner.right() <= self.right()
            && inner.bottom() <= self.bottom()
    }

    /// The smallest rectangle that contains both.
    pub fn hull(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect::new(
            x,
            y,
            self.right().max(other.right()) - x,
            self.bottom().max(other.bottom()) - y,
        )
    }

    pub fn moved(&self, right: f64, down: f64) -> Rect {
        Rect::new(self.x + right, self.y + down, self.w, self.h)
    }

    pub fn inflated(&self, by: f64) -> Rect {
        Rect::new(
            self.x - by,
            self.y - by,
            self.w + 2.0 * by,
            self.h + 2.0 * by,
        )
    }

    /// The parts of this rectangle that `cut` leaves visible.
    pub fn minus(&self, cut: &Rect) -> Vec<Rect> {
        let Some(hole) = self.intersection(cut) else {
            return vec![*self];
        };
        [
            Rect::new(self.x, self.y, self.w, hole.y - self.y),
            Rect::new(self.x, hole.bottom(), self.w, self.bottom() - hole.bottom()),
            Rect::new(self.x, hole.y, hole.x - self.x, hole.h),
            Rect::new(hole.right(), hole.y, self.right() - hole.right(), hole.h),
        ]
        .into_iter()
        .filter(Rect::is_usable)
        .collect()
    }
}
