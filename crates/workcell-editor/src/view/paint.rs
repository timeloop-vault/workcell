//! Low-level painting of the canvas. GPUI cannot scale a subtree, so every position, size, stroke
//! width, corner radius and font size is multiplied by the zoom here.

use gpui::{
    App, BorderStyle, Bounds, ContentMask, FontWeight, PathBuilder, Pixels, TextAlign, TextRun,
    Window, fill, font, point, px, quad, rgb, size, transparent_black,
};

use super::theme;
use crate::canvas::geometry::{Point, Rect};
use crate::canvas::scene::{HEADER_HEIGHT, Node, NodeId, NodeKind, Scene};
use crate::canvas::viewport::Viewport;
use crate::canvas::wire::{Wire, WirePath};

/// Paints the background into `bounds`.
pub(super) fn paint_background(bounds: Bounds<Pixels>, window: &mut Window) {
    window.paint_quad(fill(bounds, rgb(theme::BACKGROUND)));
}

/// The window pixels of one box, on a canvas at `bounds`.
pub(super) fn box_bounds(
    scene: &Scene,
    viewport: Viewport,
    id: NodeId,
    bounds: Bounds<Pixels>,
) -> Option<Bounds<Pixels>> {
    let mapping = Mapping {
        viewport,
        origin: bounds.origin,
    };
    scene.absolute_rect(id).map(|rect| mapping.bounds(rect))
}

/// Paints one box, without its children and its text field, on a canvas at `bounds`.
pub(super) fn paint_box(
    scene: &Scene,
    viewport: Viewport,
    id: NodeId,
    selected: bool,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let mapping = Mapping {
        viewport,
        origin: bounds.origin,
    };
    if let (Some(node), Some(rect)) = (scene.node(id), scene.absolute_rect(id)) {
        paint_node(node, rect, mapping, window, cx);
        if selected {
            paint_selection(node.kind(), rect, mapping, window);
        }
    }
}

/// Paints the wires on a canvas at `bounds`.
pub(super) fn paint_wires(
    scene: &Scene,
    viewport: Viewport,
    wires: &[Wire],
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let mapping = Mapping {
        viewport,
        origin: bounds.origin,
    };
    for wire in wires {
        if let Some(path) = wire.path(scene) {
            paint_wire(path, mapping, window);
        }
    }
}

/// From world coordinates to window pixels: the viewport, then the canvas element's position.
#[derive(Clone, Copy)]
struct Mapping {
    viewport: Viewport,
    origin: gpui::Point<Pixels>,
}

impl Mapping {
    fn point(self, world: Point) -> gpui::Point<Pixels> {
        let screen = self.viewport.world_to_screen(world);
        self.origin + point(px(screen.x), px(screen.y))
    }

    fn bounds(self, world: Rect) -> Bounds<Pixels> {
        Bounds {
            origin: self.point(world.origin),
            size: size(
                self.length(world.size.width),
                self.length(world.size.height),
            ),
        }
    }

    fn length(self, world: f32) -> Pixels {
        px(world * self.viewport.zoom())
    }
}

fn paint_node(node: &Node, rect: Rect, mapping: Mapping, window: &mut Window, cx: &mut App) {
    let (background, radius, style) = match node.kind() {
        NodeKind::Container => (
            transparent_black(),
            theme::CONTAINER_RADIUS,
            BorderStyle::Dashed,
        ),
        NodeKind::Leaf => (
            rgb(theme::SURFACE).into(),
            theme::LEAF_RADIUS,
            BorderStyle::Solid,
        ),
    };
    window.paint_quad(quad(
        mapping.bounds(rect),
        mapping.length(radius),
        background,
        mapping.length(theme::STROKE),
        rgb(theme::ACCENT),
        style,
    ));
    paint_title(node.title(), rect, mapping, window, cx);
}

/// A second outline around the selected box.
fn paint_selection(kind: NodeKind, rect: Rect, mapping: Mapping, window: &mut Window) {
    let radius = match kind {
        NodeKind::Container => theme::CONTAINER_RADIUS,
        NodeKind::Leaf => theme::LEAF_RADIUS,
    };
    window.paint_quad(quad(
        mapping.bounds(rect.inset(-theme::SELECTION_OFFSET)),
        mapping.length(radius + theme::SELECTION_OFFSET),
        transparent_black(),
        mapping.length(theme::SELECTION_STROKE),
        rgb(theme::ACCENT),
        BorderStyle::Solid,
    ));
}

/// The title in bold in the header strip, cut off at the box's right edge.
fn paint_title(title: &str, rect: Rect, mapping: Mapping, window: &mut Window, cx: &mut App) {
    let mut title_font = font(".SystemUIFont");
    title_font.weight = FontWeight::BOLD;
    let run = TextRun {
        len: title.len(),
        font: title_font,
        color: rgb(theme::TEXT).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(
        title.to_owned().into(),
        mapping.length(theme::TITLE_SIZE),
        &[run],
        None,
    );
    let header = Rect::new(
        rect.left(),
        rect.top(),
        rect.size.width - theme::STROKE,
        HEADER_HEIGHT,
    );
    let mask = ContentMask {
        bounds: mapping.bounds(header),
    };
    let origin = mapping.point(Point::new(rect.left() + theme::TITLE_INSET, rect.top()));
    window.with_content_mask(Some(mask), |window| {
        let painted = line.paint(
            origin,
            mapping.length(HEADER_HEIGHT),
            TextAlign::Left,
            None,
            window,
            cx,
        );
        if let Err(error) = painted {
            eprintln!("workcell-editor: cannot paint a title: {error}");
        }
    });
}

/// The curve, stopping at the base of the arrowhead, and the arrowhead with its tip at the end.
fn paint_wire(path: WirePath, mapping: Mapping, window: &mut Window) {
    let [tip, left, right] = arrowhead(path.control2, path.end);
    let base = Point::new(
        f32::midpoint(left.x, right.x),
        f32::midpoint(left.y, right.y),
    );

    let mut curve = PathBuilder::stroke(mapping.length(theme::STROKE));
    curve.move_to(mapping.point(path.start));
    curve.cubic_bezier_to(
        mapping.point(base),
        mapping.point(path.control1),
        mapping.point(path.control2),
    );

    let mut head = PathBuilder::fill();
    head.move_to(mapping.point(tip));
    head.line_to(mapping.point(left));
    head.line_to(mapping.point(right));
    head.close();

    for builder in [curve, head] {
        match builder.build() {
            Ok(built) => window.paint_path(built, rgb(theme::ACCENT_2)),
            Err(error) => eprintln!("workcell-editor: cannot paint a wire: {error}"),
        }
    }
}

/// The corners of an arrowhead pointing from `from` to `tip`: the tip and the two base corners.
/// It points to the right if the two points are the same.
fn arrowhead(from: Point, tip: Point) -> [Point; 3] {
    let (dx, dy) = (tip.x - from.x, tip.y - from.y);
    let length = dx.hypot(dy);
    let (ux, uy) = if length > 0.0 {
        (dx / length, dy / length)
    } else {
        (1.0, 0.0)
    };
    let base = Point::new(
        tip.x - ux * theme::ARROW_LENGTH,
        tip.y - uy * theme::ARROW_LENGTH,
    );
    let side = Point::new(-uy * theme::ARROW_HALF_WIDTH, ux * theme::ARROW_HALF_WIDTH);
    [
        tip,
        base.translate(side),
        base.translate(Point::new(-side.x, -side.y)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrowhead_points_along_the_wire() {
        let tip = Point::new(100.0, 50.0);
        let back = tip.x - theme::ARROW_LENGTH;
        let half = theme::ARROW_HALF_WIDTH;
        let expected = [
            tip,
            Point::new(back, tip.y + half),
            Point::new(back, tip.y - half),
        ];
        assert_eq!(arrowhead(Point::new(60.0, 50.0), tip), expected);
        assert_eq!(arrowhead(tip, tip), expected);
    }

    #[test]
    fn mapping_adds_the_element_origin_after_the_viewport() {
        let mapping = Mapping {
            viewport: Viewport::new(Point::new(10.0, 20.0), 2.0),
            origin: point(px(5.0), px(7.0)),
        };
        let bounds = mapping.bounds(Rect::new(1.0, 2.0, 3.0, 4.0));
        assert_eq!(bounds.origin, point(px(17.0), px(31.0)));
        assert_eq!(bounds.size, size(px(6.0), px(8.0)));
    }
}
