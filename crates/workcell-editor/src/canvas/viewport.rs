//! The mapping between world and screen coordinates: `screen = world * zoom + pan`.

use super::geometry::{Point, Rect, Size};

/// The smallest zoom factor: a quarter of world size.
pub const MIN_ZOOM: f32 = 0.25;

/// The largest zoom factor: four times world size.
pub const MAX_ZOOM: f32 = 4.0;

/// Pan and zoom of the canvas. The zoom always lies in [`MIN_ZOOM`]..=[`MAX_ZOOM`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pan: Point,
    zoom: f32,
}

impl Default for Viewport {
    /// No pan, zoom 1: screen and world coordinates are the same.
    fn default() -> Self {
        Self {
            pan: Point::default(),
            zoom: 1.0,
        }
    }
}

impl Viewport {
    /// A viewport with the screen offset `pan` and the given zoom. The zoom is clamped to the
    /// allowed range, and a NaN zoom becomes 1.
    #[must_use]
    pub fn new(pan: Point, zoom: f32) -> Self {
        let zoom = if zoom.is_nan() { 1.0 } else { zoom };
        Self {
            pan,
            zoom: zoom.clamp(MIN_ZOOM, MAX_ZOOM),
        }
    }

    /// The screen position of the world origin.
    #[must_use]
    pub const fn pan(self) -> Point {
        self.pan
    }

    /// Screen units per world unit.
    #[must_use]
    pub const fn zoom(self) -> f32 {
        self.zoom
    }

    #[must_use]
    pub fn world_to_screen(self, world: Point) -> Point {
        Point::new(
            world.x * self.zoom + self.pan.x,
            world.y * self.zoom + self.pan.y,
        )
    }

    #[must_use]
    pub fn screen_to_world(self, screen: Point) -> Point {
        self.screen_delta_to_world(Point::new(screen.x - self.pan.x, screen.y - self.pan.y))
    }

    #[must_use]
    pub fn world_rect_to_screen(self, world: Rect) -> Rect {
        Rect {
            origin: self.world_to_screen(world.origin),
            size: Size::new(world.size.width * self.zoom, world.size.height * self.zoom),
        }
    }

    #[must_use]
    pub fn screen_rect_to_world(self, screen: Rect) -> Rect {
        Rect {
            origin: self.screen_to_world(screen.origin),
            size: Size::new(
                screen.size.width / self.zoom,
                screen.size.height / self.zoom,
            ),
        }
    }

    /// A displacement on screen, such as a pointer drag, in world units.
    #[must_use]
    pub fn screen_delta_to_world(self, delta: Point) -> Point {
        Point::new(delta.x / self.zoom, delta.y / self.zoom)
    }

    /// Moves the canvas by a displacement in screen units.
    pub fn pan_by(&mut self, screen_delta: Point) {
        self.pan = self.pan.translate(screen_delta);
    }

    /// Multiplies the zoom by `factor`, clamped to the allowed range, and adjusts the pan so that
    /// the world point under `screen_anchor` stays there. A factor that is not a positive finite
    /// number is ignored.
    pub fn zoom_about(&mut self, screen_anchor: Point, factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let anchored = self.screen_to_world(screen_anchor);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan = Point::new(
            screen_anchor.x - anchored.x * self.zoom,
            screen_anchor.y - anchored.y * self.zoom,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Point, b: Point) -> bool {
        (a.x - b.x).abs() < 1e-3 && (a.y - b.y).abs() < 1e-3
    }

    #[test]
    fn maps_world_to_screen() {
        let view = Viewport::new(Point::new(10.0, -20.0), 2.0);
        let screen = view.world_rect_to_screen(Rect::new(5.0, 5.0, 30.0, 40.0));
        assert_eq!(screen, Rect::new(20.0, -10.0, 60.0, 80.0));
        assert_eq!(
            view.screen_rect_to_world(screen),
            Rect::new(5.0, 5.0, 30.0, 40.0)
        );
        assert_eq!(
            view.screen_delta_to_world(Point::new(8.0, 4.0)),
            Point::new(4.0, 2.0)
        );
    }

    #[test]
    fn round_trips_at_several_zooms_and_pans() {
        let world = Point::new(123.5, -47.25);
        for zoom in [MIN_ZOOM, 0.8, 1.0, 1.7, MAX_ZOOM] {
            for pan in [Point::new(0.0, 0.0), Point::new(-300.0, 145.5)] {
                let view = Viewport::new(pan, zoom);
                let back = view.screen_to_world(view.world_to_screen(world));
                assert!(close(back, world), "zoom {zoom}, pan {pan:?}: {back:?}");
            }
        }
    }

    #[test]
    fn pan_by_is_in_screen_units() {
        let mut view = Viewport::new(Point::new(1.0, 2.0), 2.0);
        view.pan_by(Point::new(10.0, -10.0));
        assert_eq!(view.pan(), Point::new(11.0, -8.0));
    }

    #[test]
    fn zoom_about_keeps_the_anchor_fixed() {
        let anchor = Point::new(200.0, 150.0);
        let mut view = Viewport::new(Point::new(30.0, -40.0), 1.0);
        let before = view.screen_to_world(anchor);
        for factor in [1.25, 1.25, 0.5, 100.0, 0.001] {
            view.zoom_about(anchor, factor);
            assert!(close(view.screen_to_world(anchor), before), "{factor}");
        }
    }

    #[test]
    fn zoom_is_clamped() {
        let mut view = Viewport::default();
        view.zoom_about(Point::default(), 100.0);
        assert!((view.zoom() - MAX_ZOOM).abs() < f32::EPSILON);
        view.zoom_about(Point::default(), 0.001);
        assert!((view.zoom() - MIN_ZOOM).abs() < f32::EPSILON);
        assert!((Viewport::new(Point::default(), 9.0).zoom() - MAX_ZOOM).abs() < f32::EPSILON);
        assert!((Viewport::new(Point::default(), f32::NAN).zoom() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn zoom_about_ignores_a_bad_factor() {
        let mut view = Viewport::default();
        for factor in [0.0, -2.0, f32::NAN, f32::INFINITY] {
            view.zoom_about(Point::new(5.0, 5.0), factor);
        }
        assert_eq!(view, Viewport::default());
    }
}
