//! The tree of boxes on the canvas.
//!
//! A node's rectangle is relative to its parent's origin, in world units, so moving a container
//! moves everything in it. A child is kept inside its parent's content area: the parent's rectangle
//! without the header and [`CONTENT_PADDING`]. A child too large for that area keeps its size and
//! is pinned to the area's top-left corner, so it sticks out to the right or at the bottom.
//! Top-level nodes may be anywhere.
//!
//! Lookups that take a [`NodeId`] return `None` for an id the scene does not know.

use thiserror::Error;

use super::geometry::{Point, Rect};

/// Height of the strip at the top of every box that holds the title and acts as drag handle.
pub const HEADER_HEIGHT: f32 = 28.0;

/// Free space between a container's edges (and header) and its children.
pub const CONTENT_PADDING: f32 = 12.0;

/// Identifies a node of one [`Scene`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(usize);

impl NodeId {
    /// A number unique within the scene, for use as a GUI element id.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// Why a box cannot be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SceneError {
    /// The scene has no node with the parent's id.
    #[error("unknown parent node {index}", index = .0.index())]
    UnknownParent(NodeId),
    /// The parent is a leaf, which cannot hold other boxes.
    #[error("parent node {index} is a leaf", index = .0.index())]
    ParentIsLeaf(NodeId),
}

/// What a box is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// A box that holds other boxes, such as a `for` loop.
    Container,
    /// A box without children, such as an agent step.
    Leaf,
}

/// One box. Created through [`Scene::add_container`] and [`Scene::add_leaf`].
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    id: NodeId,
    kind: NodeKind,
    title: String,
    parent: Option<NodeId>,
    rect: Rect,
    field: Option<Rect>,
}

impl Node {
    #[must_use]
    pub const fn id(&self) -> NodeId {
        self.id
    }

    #[must_use]
    pub const fn kind(&self) -> NodeKind {
        self.kind
    }

    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    #[must_use]
    pub const fn parent(&self) -> Option<NodeId> {
        self.parent
    }

    /// The box, relative to the parent's origin (world coordinates for a top-level node).
    #[must_use]
    pub const fn rect(&self) -> Rect {
        self.rect
    }

    /// The text field of a leaf, relative to this node's origin.
    #[must_use]
    pub const fn field(&self) -> Option<Rect> {
        self.field
    }
}

/// The part of a box under a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    /// The drag handle strip at the top.
    Header,
    /// Anywhere else that is not the text field.
    Body,
    /// The text field of a leaf.
    Field,
}

/// The result of [`Scene::hit_test`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub id: NodeId,
    pub region: Region,
}

/// A tree of boxes. Later siblings are drawn above earlier ones, and children above their parent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scene {
    /// Indexed by [`NodeId`]. A parent always comes before its children.
    nodes: Vec<Node>,
}

impl Scene {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a container. `rect` is relative to the parent and is placed in its content area as the
    /// [module](self) describes. A title is one line: each line break character in `title` becomes
    /// a space.
    ///
    /// # Errors
    ///
    /// [`SceneError`] if `parent` is unknown or is not a container.
    pub fn add_container(
        &mut self,
        parent: Option<NodeId>,
        title: impl Into<String>,
        rect: Rect,
    ) -> Result<NodeId, SceneError> {
        self.add(NodeKind::Container, parent, &title.into(), rect, None)
    }

    /// Adds a leaf, with an optional text field given relative to the leaf's origin. Otherwise like
    /// [`Scene::add_container`]. The field should lie within the leaf: a part outside it is not hit.
    ///
    /// # Errors
    ///
    /// As [`Scene::add_container`].
    pub fn add_leaf(
        &mut self,
        parent: Option<NodeId>,
        title: impl Into<String>,
        rect: Rect,
        field: Option<Rect>,
    ) -> Result<NodeId, SceneError> {
        self.add(NodeKind::Leaf, parent, &title.into(), rect, field)
    }

    fn add(
        &mut self,
        kind: NodeKind,
        parent: Option<NodeId>,
        title: &str,
        rect: Rect,
        field: Option<Rect>,
    ) -> Result<NodeId, SceneError> {
        let rect = self.confine(parent, rect)?;
        // Text shaping takes a single line only.
        let title = title.replace(is_line_break, " ");
        let id = NodeId(self.nodes.len());
        self.nodes.push(Node {
            id,
            kind,
            title,
            parent,
            rect,
            field,
        });
        Ok(id)
    }

    /// Where a box with `rect` goes in `parent`: moved, never resized, into the content area, and
    /// pinned to the area's left or top edge on an axis where it is larger than the area. Without
    /// a parent `rect` is unchanged. Adding and moving both place boxes through this.
    fn confine(&self, parent: Option<NodeId>, rect: Rect) -> Result<Rect, SceneError> {
        let Some(id) = parent else {
            return Ok(rect);
        };
        let parent = self.node(id).ok_or(SceneError::UnknownParent(id))?;
        if parent.kind != NodeKind::Container {
            return Err(SceneError::ParentIsLeaf(id));
        }
        let size = parent.rect.size;
        let below_header = Rect::new(
            0.0,
            HEADER_HEIGHT,
            size.width,
            (size.height - HEADER_HEIGHT).max(0.0),
        );
        Ok(rect.clamp_inside(below_header.inset(CONTENT_PADDING)))
    }

    #[must_use]
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id.0)
    }

    /// The children of `parent`, or the top-level nodes for `None`, in drawing order.
    pub fn children(&self, parent: Option<NodeId>) -> impl DoubleEndedIterator<Item = &Node> {
        self.nodes.iter().filter(move |node| node.parent == parent)
    }

    /// All nodes from bottom to top: each node is followed by its subtree. A GUI that draws each
    /// box whole, unclipped by its parent, in this order shows on top at any point the box that
    /// [`Scene::hit_test`] returns there.
    #[must_use]
    pub fn paint_order(&self) -> Vec<NodeId> {
        let mut order = Vec::with_capacity(self.nodes.len());
        self.push_subtrees(None, &mut order);
        order
    }

    fn push_subtrees(&self, parent: Option<NodeId>, order: &mut Vec<NodeId>) {
        for node in self.children(parent) {
            order.push(node.id);
            self.push_subtrees(Some(node.id), order);
        }
    }

    /// The node's box in world coordinates.
    #[must_use]
    pub fn absolute_rect(&self, id: NodeId) -> Option<Rect> {
        let node = self.node(id)?;
        match node.parent {
            Some(parent) => Some(node.rect.translate(self.absolute_rect(parent)?.origin)),
            None => Some(node.rect),
        }
    }

    /// The node's text field in world coordinates. `None` also for a node without a field.
    #[must_use]
    pub fn absolute_field_rect(&self, id: NodeId) -> Option<Rect> {
        let field = self.node(id)?.field?;
        Some(field.translate(self.absolute_rect(id)?.origin))
    }

    /// The topmost, deepest node under `world_point`: a child wins over its container and a later
    /// sibling (with its subtree) over an earlier one. A child too large for its parent is also hit
    /// where it sticks out of it.
    #[must_use]
    pub fn hit_test(&self, world_point: Point) -> Option<Hit> {
        self.hit_among(None, world_point)
    }

    fn hit_among(&self, parent: Option<NodeId>, point: Point) -> Option<Hit> {
        self.children(parent).rev().find_map(|node| {
            // The subtree first, also outside this box: an oversized child sticks out of it.
            self.hit_among(Some(node.id), point).or_else(|| {
                let rect = self.absolute_rect(node.id)?;
                if !rect.contains(point) {
                    return None;
                }
                let region = if point.y < rect.top() + HEADER_HEIGHT {
                    Region::Header
                } else if self
                    .absolute_field_rect(node.id)
                    .is_some_and(|field| field.contains(point))
                {
                    Region::Field
                } else {
                    Region::Body
                };
                Some(Hit {
                    id: node.id,
                    region,
                })
            })
        })
    }

    /// Moves a node, and so its subtree, by a displacement in world units. A child stops at the
    /// edges of its parent's content area. Returns `None` if `id` is unknown.
    pub fn move_by(&mut self, id: NodeId, world_delta: Point) -> Option<()> {
        let node = self.node(id)?;
        // The parent of a node in the scene is a known container, so this does not fail.
        let rect = self
            .confine(node.parent, node.rect.translate(world_delta))
            .ok()?;
        self.nodes.get_mut(id.0)?.rect = rect;
        Some(())
    }

    /// Moves a node so that its top-left corner is at `world_origin`, clamped like
    /// [`Scene::move_by`]. Returns `None` if `id` is unknown.
    pub fn place_at_absolute(&mut self, id: NodeId, world_origin: Point) -> Option<()> {
        let current = self.absolute_rect(id)?.origin;
        let delta = Point::new(world_origin.x - current.x, world_origin.y - current.y);
        self.move_by(id, delta)
    }
}

/// Whether `c` ends a line: the mandatory breaks of the Unicode line breaking algorithm.
fn is_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::viewport::Viewport;

    /// A container at (100, 100) with one leaf that has a field.
    fn nested() -> (Scene, NodeId, NodeId) {
        let mut scene = Scene::new();
        let outer = scene
            .add_container(None, "outer", Rect::new(100.0, 100.0, 300.0, 200.0))
            .unwrap();
        let inner = scene
            .add_leaf(
                Some(outer),
                "inner",
                Rect::new(20.0, 50.0, 200.0, 100.0),
                Some(Rect::new(10.0, 40.0, 180.0, 50.0)),
            )
            .unwrap();
        (scene, outer, inner)
    }

    fn hit(id: NodeId, region: Region) -> Hit {
        Hit { id, region }
    }

    #[test]
    fn child_rect_is_relative_to_its_parent() {
        let (scene, _, inner) = nested();
        assert_eq!(
            scene.absolute_rect(inner),
            Some(Rect::new(120.0, 150.0, 200.0, 100.0))
        );
        assert_eq!(
            scene.absolute_field_rect(inner),
            Some(Rect::new(130.0, 190.0, 180.0, 50.0))
        );
    }

    #[test]
    fn hit_test_picks_node_and_region() {
        let (scene, outer, inner) = nested();
        let at = |x, y| scene.hit_test(Point::new(x, y));
        assert_eq!(at(110.0, 110.0), Some(hit(outer, Region::Header)));
        assert_eq!(at(110.0, 200.0), Some(hit(outer, Region::Body)));
        assert_eq!(at(125.0, 155.0), Some(hit(inner, Region::Header)));
        assert_eq!(at(125.0, 182.0), Some(hit(inner, Region::Body)));
        assert_eq!(at(150.0, 200.0), Some(hit(inner, Region::Field)));
        assert_eq!(at(50.0, 50.0), None);
        assert_eq!(at(400.0, 200.0), None);
    }

    #[test]
    fn hit_test_after_pan_and_zoom() {
        let (scene, outer, inner) = nested();
        let view = Viewport::new(Point::new(-50.0, 30.0), 2.0);
        // On screen the container spans (150, 230) to (750, 630) and the leaf (190, 330) to
        // (590, 530), its header down to y 386 and its field from (210, 410) to (570, 510).
        for (x, y, expected) in [
            (160.0, 240.0, Some(hit(outer, Region::Header))),
            (160.0, 500.0, Some(hit(outer, Region::Body))),
            (200.0, 340.0, Some(hit(inner, Region::Header))),
            (200.0, 390.0, Some(hit(inner, Region::Body))),
            (300.0, 450.0, Some(hit(inner, Region::Field))),
            (100.0, 100.0, None),
        ] {
            let world = view.screen_to_world(Point::new(x, y));
            assert_eq!(scene.hit_test(world), expected, "screen {x}, {y}");
        }
    }

    #[test]
    fn later_sibling_covers_an_earlier_one_and_its_children() {
        let (mut scene, outer, inner) = nested();
        let cover = scene
            .add_leaf(None, "cover", Rect::new(120.0, 150.0, 50.0, 50.0), None)
            .unwrap();
        assert_eq!(
            scene.hit_test(Point::new(130.0, 190.0)),
            Some(hit(cover, Region::Body))
        );
        assert_eq!(scene.paint_order(), [outer, inner, cover]);
    }

    #[test]
    fn paint_order_keeps_a_subtree_together() {
        let (mut scene, outer, inner) = nested();
        let top = scene
            .add_leaf(None, "top", Rect::new(0.0, 0.0, 10.0, 10.0), None)
            .unwrap();
        let late = scene
            .add_leaf(Some(outer), "late", Rect::new(0.0, 0.0, 10.0, 10.0), None)
            .unwrap();
        assert_eq!(scene.paint_order(), [outer, inner, late, top]);
    }

    #[test]
    fn moving_a_container_moves_its_child() {
        let (mut scene, outer, inner) = nested();
        let before = scene.absolute_rect(inner).unwrap();
        let delta = Point::new(-500.0, 40.0);
        scene.move_by(outer, delta).unwrap();
        assert_eq!(scene.absolute_rect(inner), Some(before.translate(delta)));
    }

    #[test]
    fn moving_a_child_stops_at_the_content_edges() {
        let (mut scene, _, inner) = nested();
        scene.move_by(inner, Point::new(-1000.0, -1000.0)).unwrap();
        assert_eq!(
            scene.node(inner).unwrap().rect().origin,
            Point::new(CONTENT_PADDING, HEADER_HEIGHT + CONTENT_PADDING)
        );
        scene.move_by(inner, Point::new(1000.0, 1000.0)).unwrap();
        let rect = scene.node(inner).unwrap().rect();
        assert_eq!(
            Point::new(rect.right(), rect.bottom()),
            Point::new(300.0 - CONTENT_PADDING, 200.0 - CONTENT_PADDING)
        );
    }

    #[test]
    fn place_at_absolute_takes_world_coordinates_and_clamps() {
        let (mut scene, outer, inner) = nested();
        scene
            .place_at_absolute(inner, Point::new(130.0, 160.0))
            .unwrap();
        assert_eq!(
            scene.node(inner).unwrap().rect().origin,
            Point::new(30.0, 60.0)
        );
        scene.place_at_absolute(inner, Point::default()).unwrap();
        assert_eq!(
            scene.node(inner).unwrap().rect().origin,
            Point::new(CONTENT_PADDING, HEADER_HEIGHT + CONTENT_PADDING)
        );
        scene
            .place_at_absolute(outer, Point::new(-5.0, 7.0))
            .unwrap();
        assert_eq!(
            scene.absolute_rect(outer).unwrap().origin,
            Point::new(-5.0, 7.0)
        );
        assert_eq!(scene.place_at_absolute(NodeId(99), Point::default()), None);
    }

    #[test]
    fn rejects_unknown_ids_and_leaf_parents() {
        let (mut scene, _, inner) = nested();
        let unknown = NodeId(99);
        let rect = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert_eq!(scene.node(unknown), None);
        assert_eq!(scene.absolute_rect(unknown), None);
        assert_eq!(scene.move_by(unknown, Point::default()), None);
        assert_eq!(
            scene.add_leaf(Some(unknown), "x", rect, None),
            Err(SceneError::UnknownParent(unknown))
        );
        assert_eq!(
            scene.add_container(Some(inner), "x", rect),
            Err(SceneError::ParentIsLeaf(inner))
        );
    }

    #[test]
    fn line_breaks_in_a_title_become_spaces() {
        let mut scene = Scene::new();
        let id = scene
            .add_container(None, "a\nb\r\nc\u{2028}d", Rect::default())
            .unwrap();
        assert_eq!(scene.node(id).unwrap().title(), "a b  c d");
    }

    #[test]
    fn three_levels_nest_hit_move_and_clamp() {
        let mut scene = Scene::new();
        let top = scene
            .add_container(None, "top", Rect::new(100.0, 100.0, 400.0, 300.0))
            .unwrap();
        let middle = scene
            .add_container(Some(top), "middle", Rect::new(20.0, 50.0, 300.0, 200.0))
            .unwrap();
        let leaf = scene
            .add_leaf(
                Some(middle),
                "leaf",
                Rect::new(30.0, 60.0, 100.0, 80.0),
                None,
            )
            .unwrap();
        assert_eq!(
            scene.absolute_rect(leaf),
            Some(Rect::new(150.0, 210.0, 100.0, 80.0))
        );
        assert_eq!(
            scene.hit_test(Point::new(160.0, 250.0)),
            Some(hit(leaf, Region::Body))
        );
        assert_eq!(
            scene.hit_test(Point::new(130.0, 200.0)),
            Some(hit(middle, Region::Body))
        );

        scene.move_by(top, Point::new(10.0, -20.0)).unwrap();
        assert_eq!(
            scene.absolute_rect(leaf),
            Some(Rect::new(160.0, 190.0, 100.0, 80.0))
        );
        assert_eq!(
            scene.hit_test(Point::new(170.0, 230.0)),
            Some(hit(leaf, Region::Body))
        );

        // The middle box's content area ends at (288, 188) relative to it.
        scene.move_by(leaf, Point::new(1000.0, 1000.0)).unwrap();
        assert_eq!(
            scene.node(leaf).unwrap().rect(),
            Rect::new(188.0, 108.0, 100.0, 80.0)
        );
        assert_eq!(
            scene.absolute_rect(leaf),
            Some(Rect::new(318.0, 238.0, 100.0, 80.0))
        );
    }

    #[test]
    fn an_oversized_child_keeps_its_size_and_is_hit_where_it_sticks_out() {
        let mut scene = Scene::new();
        let outer = scene
            .add_container(None, "outer", Rect::new(100.0, 100.0, 100.0, 100.0))
            .unwrap();
        let child = scene
            .add_leaf(
                Some(outer),
                "big",
                Rect::new(50.0, 70.0, 300.0, 200.0),
                None,
            )
            .unwrap();
        let pinned = Rect::new(12.0, 40.0, 300.0, 200.0);
        assert_eq!(scene.node(child).unwrap().rect(), pinned);
        scene.move_by(child, Point::new(25.0, -25.0)).unwrap();
        scene
            .place_at_absolute(child, Point::new(500.0, 0.0))
            .unwrap();
        assert_eq!(scene.node(child).unwrap().rect(), pinned);
        assert_eq!(
            scene.hit_test(Point::new(400.0, 300.0)),
            Some(hit(child, Region::Body))
        );
        assert_eq!(
            scene.hit_test(Point::new(105.0, 150.0)),
            Some(hit(outer, Region::Body))
        );
    }
}
