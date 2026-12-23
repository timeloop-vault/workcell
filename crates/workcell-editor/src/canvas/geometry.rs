//! Points, sizes and axis-aligned rectangles.

/// A position, or a displacement between two positions.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// This point moved by `delta`.
    #[must_use]
    pub fn translate(self, delta: Point) -> Self {
        Self::new(self.x + delta.x, self.y + delta.y)
    }
}

/// A width and a height.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

impl Size {
    #[must_use]
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }
}

/// An axis-aligned rectangle: its top-left corner and its size.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

impl Rect {
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            origin: Point::new(x, y),
            size: Size::new(width, height),
        }
    }

    #[must_use]
    pub const fn left(self) -> f32 {
        self.origin.x
    }

    #[must_use]
    pub const fn top(self) -> f32 {
        self.origin.y
    }

    #[must_use]
    pub fn right(self) -> f32 {
        self.origin.x + self.size.width
    }

    #[must_use]
    pub fn bottom(self) -> f32 {
        self.origin.y + self.size.height
    }

    /// Whether `point` is inside. The left and top edges are inside, the right and bottom edges
    /// are not, so two touching rectangles never both contain a point.
    #[must_use]
    pub fn contains(self, point: Point) -> bool {
        point.x >= self.left()
            && point.x < self.right()
            && point.y >= self.top()
            && point.y < self.bottom()
    }

    /// This rectangle moved by `delta`.
    #[must_use]
    pub fn translate(self, delta: Point) -> Self {
        Self {
            origin: self.origin.translate(delta),
            size: self.size,
        }
    }

    /// This rectangle shrunk by `amount` on all four sides. The size never goes below zero.
    #[must_use]
    pub fn inset(self, amount: f32) -> Self {
        Self::new(
            self.origin.x + amount,
            self.origin.y + amount,
            (self.size.width - 2.0 * amount).max(0.0),
            (self.size.height - 2.0 * amount).max(0.0),
        )
    }

    /// The smallest rectangle that covers both.
    #[must_use]
    pub fn union(self, other: Rect) -> Self {
        let left = self.left().min(other.left());
        let top = self.top().min(other.top());
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Self::new(left, top, right - left, bottom - top)
    }

    #[must_use]
    pub fn centre(self) -> Point {
        Point::new(
            self.origin.x + self.size.width / 2.0,
            self.origin.y + self.size.height / 2.0,
        )
    }

    /// This rectangle moved, without resizing, so that it lies inside `outer`. On an axis where it
    /// is larger than `outer`, it is aligned to the left or top edge of `outer`.
    #[must_use]
    pub fn clamp_inside(self, outer: Rect) -> Self {
        // Not `f32::clamp`: it panics when the upper bound is below the lower one.
        let x = self.left().min(outer.right() - self.size.width);
        let y = self.top().min(outer.bottom() - self.size.height);
        Self {
            origin: Point::new(x.max(outer.left()), y.max(outer.top())),
            size: self.size,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTER: Rect = Rect::new(0.0, 0.0, 100.0, 50.0);

    #[test]
    fn contains_takes_left_and_top_edges_only() {
        assert!(OUTER.contains(Point::new(0.0, 0.0)));
        assert!(OUTER.contains(Point::new(99.0, 49.0)));
        assert!(!OUTER.contains(Point::new(100.0, 10.0)));
        assert!(!OUTER.contains(Point::new(10.0, 50.0)));
    }

    #[test]
    fn inset_union_and_centre() {
        assert_eq!(OUTER.inset(10.0), Rect::new(10.0, 10.0, 80.0, 30.0));
        assert_eq!(OUTER.inset(40.0).size, Size::new(20.0, 0.0));
        let other = Rect::new(-10.0, 20.0, 20.0, 60.0);
        assert_eq!(OUTER.union(other), Rect::new(-10.0, 0.0, 110.0, 80.0));
        assert_eq!(OUTER.centre(), Point::new(50.0, 25.0));
    }

    #[test]
    fn clamp_inside_moves_without_resizing() {
        let inner = Rect::new(95.0, -5.0, 20.0, 10.0);
        assert_eq!(inner.clamp_inside(OUTER), Rect::new(80.0, 0.0, 20.0, 10.0));
        let too_big = Rect::new(30.0, 30.0, 200.0, 80.0);
        assert_eq!(
            too_big.clamp_inside(OUTER),
            Rect::new(0.0, 0.0, 200.0, 80.0)
        );
    }
}
