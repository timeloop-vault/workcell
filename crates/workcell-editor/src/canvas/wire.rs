//! Wires between boxes. A wire stores only its two nodes; its curve is computed from the scene, so
//! it follows the boxes when they move.

use super::geometry::Point;
use super::scene::{NodeId, Scene};

/// The smallest distance of a control point from its end, so that a wire still leaves and enters
/// horizontally when the target is near or to the left.
pub const MIN_BEND: f32 = 40.0;

/// A connection from one node to another. The nodes may be at different nesting levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Wire {
    pub from: NodeId,
    pub to: NodeId,
}

/// A cubic Bezier curve in world coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WirePath {
    /// Middle of the source box's right edge.
    pub start: Point,
    pub control1: Point,
    pub control2: Point,
    /// Middle of the target box's left edge.
    pub end: Point,
}

impl Wire {
    /// The curve of this wire in `scene`, or `None` if either node is unknown.
    #[must_use]
    pub fn path(self, scene: &Scene) -> Option<WirePath> {
        let source = scene.absolute_rect(self.from)?;
        let target = scene.absolute_rect(self.to)?;
        let start = Point::new(source.right(), source.centre().y);
        let end = Point::new(target.left(), target.centre().y);
        let bend = ((end.x - start.x).abs() / 2.0).max(MIN_BEND);
        Some(WirePath {
            start,
            control1: start.translate(Point::new(bend, 0.0)),
            control2: end.translate(Point::new(-bend, 0.0)),
            end,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::geometry::Rect;

    #[test]
    fn path_follows_moved_boxes_across_levels() {
        let mut scene = Scene::new();
        let outer = scene
            .add_container(None, "outer", Rect::new(0.0, 0.0, 300.0, 200.0))
            .unwrap();
        let from = scene
            .add_leaf(Some(outer), "a", Rect::new(20.0, 50.0, 100.0, 60.0), None)
            .unwrap();
        let to = scene
            .add_leaf(None, "b", Rect::new(420.0, 100.0, 100.0, 60.0), None)
            .unwrap();
        let wire = Wire { from, to };
        assert_eq!(
            wire.path(&scene),
            Some(WirePath {
                start: Point::new(120.0, 80.0),
                control1: Point::new(270.0, 80.0),
                control2: Point::new(270.0, 130.0),
                end: Point::new(420.0, 130.0),
            })
        );

        scene.move_by(outer, Point::new(10.0, 5.0)).unwrap();
        scene.move_by(to, Point::new(-300.0, 100.0)).unwrap();
        let path = wire.path(&scene).unwrap();
        assert_eq!(path.start, Point::new(130.0, 85.0));
        assert_eq!(path.end, Point::new(120.0, 230.0));
        // The target is now to the left, so the minimum bend applies.
        assert_eq!(path.control1, Point::new(130.0 + MIN_BEND, 85.0));
        assert_eq!(path.control2, Point::new(120.0 - MIN_BEND, 230.0));
    }

    #[test]
    fn no_path_for_an_unknown_node() {
        let mut scene = Scene::new();
        let mut other = Scene::new();
        let rect = Rect::new(0.0, 0.0, 10.0, 10.0);
        let from = scene.add_leaf(None, "a", rect, None).unwrap();
        other.add_leaf(None, "a", rect, None).unwrap();
        let to = other.add_leaf(None, "b", rect, None).unwrap();
        assert_eq!(Wire { from, to }.path(&scene), None);
    }
}
