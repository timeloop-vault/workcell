//! What the pointer does on the canvas: panning, dragging boxes, selecting and zooming.
//!
//! All positions given here are screen positions relative to the canvas's top-left corner, as
//! [`Viewport`] expects them.

use super::geometry::Point;
use super::scene::{NodeId, Region, Scene};
use super::viewport::Viewport;

/// Zoom factor of one scrolled line. A wheel notch is usually three lines.
const ZOOM_PER_LINE: f32 = 1.05;

/// Zoom factor of one scrolled pixel, for devices with precise deltas.
const ZOOM_PER_PIXEL: f32 = 1.002;

/// The most lines one scroll event counts for, as a system can be set to scroll a page per notch.
const MAX_LINES_PER_EVENT: f32 = 6.0;

/// A pointer button that does something on the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
}

/// A vertical scroll distance. Positive values zoom in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scroll {
    /// From a wheel that steps in lines.
    Lines(f32),
    /// From a device with precise deltas.
    Pixels(f32),
}

impl Scroll {
    /// The factor to multiply the zoom by.
    #[must_use]
    pub fn zoom_factor(self) -> f32 {
        match self {
            Self::Lines(lines) => {
                ZOOM_PER_LINE.powf(lines.clamp(-MAX_LINES_PER_EVENT, MAX_LINES_PER_EVENT))
            }
            Self::Pixels(pixels) => ZOOM_PER_PIXEL.powf(pixels),
        }
    }
}

/// What a held button is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Gesture {
    #[default]
    Idle,
    /// Moving the canvas; `last` is the pointer's latest screen position.
    Panning { button: Button, last: Point },
    /// Moving a box with the left button; `grab` is the pressed point in world units, relative to
    /// the box's origin.
    DraggingNode { id: NodeId, grab: Point },
}

/// The pointer state of the canvas: the gesture under way and the selected box.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Interaction {
    gesture: Gesture,
    selected: Option<NodeId>,
}

impl Interaction {
    #[must_use]
    pub const fn gesture(&self) -> Gesture {
        self.gesture
    }

    /// The box pressed last, unless empty canvas was pressed since.
    #[must_use]
    pub const fn selected(&self) -> Option<NodeId> {
        self.selected
    }

    /// A button went down at `screen`. It is ignored while another button's gesture is under way.
    pub fn pointer_down(
        &mut self,
        button: Button,
        screen: Point,
        viewport: Viewport,
        scene: &Scene,
    ) {
        // The same button again means its release never arrived, so start over.
        if self.held_button().is_some_and(|held| held != button) {
            return;
        }
        let panning = Gesture::Panning {
            button,
            last: screen,
        };
        if button == Button::Middle {
            self.gesture = panning;
            return;
        }
        let world = viewport.screen_to_world(screen);
        let Some(hit) = scene.hit_test(world) else {
            self.selected = None;
            self.gesture = panning;
            return;
        };
        self.gesture = Gesture::Idle;
        // The text field is left alone: it is for the text area.
        if hit.region == Region::Field {
            return;
        }
        if let Some(rect) = scene.absolute_rect(hit.id) {
            self.selected = Some(hit.id);
            self.gesture = Gesture::DraggingNode {
                id: hit.id,
                grab: Point::new(world.x - rect.origin.x, world.y - rect.origin.y),
            };
        }
    }

    /// The pointer moved to `screen`. `button_held` is false if no button is down any more, which
    /// ends a gesture whose release never arrived.
    pub fn pointer_move(
        &mut self,
        screen: Point,
        button_held: bool,
        viewport: &mut Viewport,
        scene: &mut Scene,
    ) {
        if !button_held {
            self.gesture = Gesture::Idle;
            return;
        }
        match &mut self.gesture {
            Gesture::Idle => {}
            Gesture::Panning { last, .. } => {
                viewport.pan_by(Point::new(screen.x - last.x, screen.y - last.y));
                *last = screen;
            }
            Gesture::DraggingNode { id, grab } => {
                let world = viewport.screen_to_world(screen);
                let origin = Point::new(world.x - grab.x, world.y - grab.y);
                // The id came from this scene's hit test, so it is known.
                let _ = scene.place_at_absolute(*id, origin);
            }
        }
    }

    /// A button went up. Only the button that started the gesture ends it.
    pub fn pointer_up(&mut self, button: Button) {
        if self.held_button() == Some(button) {
            self.gesture = Gesture::Idle;
        }
    }

    fn held_button(&self) -> Option<Button> {
        match self.gesture {
            Gesture::Idle => None,
            Gesture::Panning { button, .. } => Some(button),
            Gesture::DraggingNode { .. } => Some(Button::Left),
        }
    }
}

/// Zooms about the pointer at `screen`, so the world point under it stays there.
pub fn zoom_by_scroll(viewport: &mut Viewport, screen: Point, scroll: Scroll) {
    viewport.zoom_about(screen, scroll.zoom_factor());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::geometry::Rect;

    /// A container at (100, 100) with one leaf that has a field.
    struct Canvas {
        scene: Scene,
        viewport: Viewport,
        interaction: Interaction,
        outer: NodeId,
        inner: NodeId,
    }

    impl Canvas {
        fn new(zoom: f32, pan: Point) -> Self {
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
            Self {
                scene,
                viewport: Viewport::new(pan, zoom),
                interaction: Interaction::default(),
                outer,
                inner,
            }
        }

        fn down(&mut self, button: Button, world: Point) {
            let screen = self.viewport.world_to_screen(world);
            self.interaction
                .pointer_down(button, screen, self.viewport, &self.scene);
        }

        fn move_screen(&mut self, screen: Point) {
            self.interaction
                .pointer_move(screen, true, &mut self.viewport, &mut self.scene);
        }

        fn move_to(&mut self, world: Point) {
            self.move_screen(self.viewport.world_to_screen(world));
        }

        fn origin(&self, id: NodeId) -> Point {
            self.scene.absolute_rect(id).unwrap().origin
        }
    }

    fn plain() -> Canvas {
        Canvas::new(1.0, Point::default())
    }

    fn close(a: Point, b: Point) -> bool {
        (a.x - b.x).abs() < 1e-3 && (a.y - b.y).abs() < 1e-3
    }

    #[test]
    fn pressing_the_inner_box_drags_it_and_not_the_container() {
        let mut canvas = plain();
        canvas.down(Button::Left, Point::new(125.0, 155.0));
        assert_eq!(
            canvas.interaction.gesture(),
            Gesture::DraggingNode {
                id: canvas.inner,
                grab: Point::new(5.0, 5.0)
            }
        );
        canvas.move_to(Point::new(135.0, 165.0));
        assert_eq!(canvas.origin(canvas.inner), Point::new(130.0, 160.0));
        assert_eq!(canvas.origin(canvas.outer), Point::new(100.0, 100.0));
    }

    #[test]
    fn dragging_the_container_body_moves_its_child_with_it() {
        let mut canvas = plain();
        canvas.down(Button::Left, Point::new(105.0, 200.0));
        canvas.move_to(Point::new(55.0, 230.0));
        assert_eq!(canvas.origin(canvas.outer), Point::new(50.0, 130.0));
        assert_eq!(canvas.origin(canvas.inner), Point::new(70.0, 180.0));
        assert_eq!(canvas.interaction.selected(), Some(canvas.outer));
    }

    #[test]
    fn pressing_the_field_starts_nothing() {
        let mut canvas = plain();
        let before = canvas.scene.clone();
        canvas.down(Button::Left, Point::new(150.0, 200.0));
        assert_eq!(canvas.interaction.gesture(), Gesture::Idle);
        assert_eq!(canvas.interaction.selected(), None);
        canvas.move_to(Point::new(300.0, 300.0));
        assert_eq!(canvas.scene, before);
        assert_eq!(canvas.viewport, Viewport::default());
    }

    #[test]
    fn pressing_empty_canvas_pans() {
        let mut canvas = plain();
        let before = canvas.scene.clone();
        canvas.down(Button::Left, Point::new(10.0, 10.0));
        canvas.move_screen(Point::new(40.0, 5.0));
        canvas.move_screen(Point::new(50.0, 25.0));
        assert_eq!(canvas.viewport.pan(), Point::new(40.0, 15.0));
        assert_eq!(canvas.scene, before);
        canvas.interaction.pointer_up(Button::Left);
        assert_eq!(canvas.interaction.gesture(), Gesture::Idle);
    }

    #[test]
    fn middle_button_pans_even_over_a_box() {
        let mut canvas = plain();
        let before = canvas.scene.clone();
        canvas.down(Button::Middle, Point::new(125.0, 155.0));
        canvas.move_screen(Point::new(135.0, 150.0));
        assert_eq!(canvas.viewport.pan(), Point::new(10.0, -5.0));
        assert_eq!(canvas.scene, before);
        assert_eq!(canvas.interaction.selected(), None);
    }

    #[test]
    fn drag_keeps_the_grab_point_under_the_pointer_when_zoomed_and_panned() {
        for zoom in [0.5, 2.5] {
            let mut canvas = Canvas::new(zoom, Point::new(-37.0, 91.0));
            canvas.down(Button::Left, Point::new(110.0, 110.0));
            let screen = canvas.viewport.world_to_screen(Point::new(110.0, 110.0));
            let moved = Point::new(screen.x + 75.0, screen.y - 40.0);
            canvas.move_screen(moved);
            let grabbed = canvas
                .origin(canvas.outer)
                .translate(Point::new(10.0, 10.0));
            let on_screen = canvas.viewport.world_to_screen(grabbed);
            assert!(close(on_screen, moved), "zoom {zoom}: {on_screen:?}");
        }
    }

    #[test]
    fn clamped_drag_comes_back_without_drift() {
        let mut canvas = plain();
        let start = Point::new(125.0, 155.0);
        canvas.down(Button::Left, start);
        canvas.move_to(Point::new(2000.0, 2000.0));
        let clamped = canvas.scene.absolute_rect(canvas.inner).unwrap();
        assert_eq!(
            Point::new(clamped.right(), clamped.bottom()),
            Point::new(388.0, 288.0)
        );
        canvas.move_to(Point::new(-2000.0, -2000.0));
        canvas.move_to(start);
        assert_eq!(canvas.origin(canvas.inner), Point::new(120.0, 150.0));
    }

    #[test]
    fn a_lost_release_ends_the_gesture() {
        let mut canvas = plain();
        canvas.down(Button::Left, Point::new(105.0, 200.0));
        canvas.interaction.pointer_move(
            Point::new(500.0, 500.0),
            false,
            &mut canvas.viewport,
            &mut canvas.scene,
        );
        assert_eq!(canvas.interaction.gesture(), Gesture::Idle);
        assert_eq!(canvas.origin(canvas.outer), Point::new(100.0, 100.0));
    }

    #[test]
    fn another_button_does_not_disturb_a_drag() {
        let mut canvas = plain();
        canvas.down(Button::Left, Point::new(105.0, 200.0));
        let dragging = canvas.interaction.gesture();
        canvas.down(Button::Middle, Point::new(10.0, 10.0));
        canvas.interaction.pointer_up(Button::Middle);
        assert_eq!(canvas.interaction.gesture(), dragging);
    }

    #[test]
    fn scrolling_zooms_about_the_pointer() {
        let anchor = Point::new(220.0, 130.0);
        let mut viewport = Viewport::new(Point::new(15.0, -25.0), 1.0);
        let world = viewport.screen_to_world(anchor);
        for (scroll, grows) in [
            (Scroll::Lines(3.0), true),
            (Scroll::Pixels(40.0), true),
            (Scroll::Lines(-3.0), false),
            (Scroll::Pixels(-40.0), false),
        ] {
            let zoom = viewport.zoom();
            zoom_by_scroll(&mut viewport, anchor, scroll);
            assert_eq!(viewport.zoom() > zoom, grows, "{scroll:?}");
            assert!(close(viewport.screen_to_world(anchor), world), "{scroll:?}");
        }
        assert!((viewport.zoom() - 1.0).abs() < 1e-3);
        assert!(
            (Scroll::Lines(1000.0).zoom_factor() - Scroll::Lines(6.0).zoom_factor()).abs()
                < f32::EPSILON
        );
    }

    #[test]
    fn the_same_button_again_restarts_the_gesture() {
        let mut canvas = plain();
        canvas.down(Button::Left, Point::new(105.0, 200.0));
        canvas.down(Button::Left, Point::new(125.0, 155.0));
        assert_eq!(
            canvas.interaction.gesture(),
            Gesture::DraggingNode {
                id: canvas.inner,
                grab: Point::new(5.0, 5.0)
            }
        );
        assert_eq!(canvas.interaction.selected(), Some(canvas.inner));
        canvas.down(Button::Left, Point::new(10.0, 10.0));
        canvas.move_screen(Point::new(20.0, 15.0));
        assert_eq!(canvas.viewport.pan(), Point::new(10.0, 5.0));
        assert_eq!(canvas.origin(canvas.outer), Point::new(100.0, 100.0));
        assert_eq!(canvas.origin(canvas.inner), Point::new(120.0, 150.0));
    }

    #[test]
    fn a_field_press_leaves_another_selection_alone() {
        let mut canvas = plain();
        canvas.down(Button::Left, Point::new(105.0, 200.0));
        canvas.interaction.pointer_up(Button::Left);
        canvas.down(Button::Left, Point::new(150.0, 200.0));
        assert_eq!(canvas.interaction.gesture(), Gesture::Idle);
        assert_eq!(canvas.interaction.selected(), Some(canvas.outer));
    }

    #[test]
    fn selection_follows_presses() {
        let mut canvas = plain();
        canvas.down(Button::Left, Point::new(125.0, 155.0));
        canvas.interaction.pointer_up(Button::Left);
        assert_eq!(canvas.interaction.selected(), Some(canvas.inner));
        canvas.down(Button::Left, Point::new(10.0, 10.0));
        assert_eq!(canvas.interaction.selected(), None);
    }
}
