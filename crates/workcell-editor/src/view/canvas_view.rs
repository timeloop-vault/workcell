//! The view that shows one scene through a viewport and feeds it pointer input.

use std::rc::Rc;

use gpui::{
    App, Bounds, Canvas, Context, CursorStyle, DispatchPhase, Entity, FocusHandle, Hitbox,
    HitboxBehavior, InteractiveElement, IntoElement, KeyBinding, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render, ScrollDelta, ScrollEvent, Styled,
    Window, actions, canvas, div, px, rgb,
};

use super::fields::Fields;
use super::{paint, theme};
use crate::canvas::geometry::Point;
use crate::canvas::interaction::{Button, Interaction, Scroll, zoom_by_scroll};
use crate::canvas::scene::{NodeId, Region, Scene};
use crate::canvas::viewport::Viewport;
use crate::canvas::wire::Wire;

/// The key context of the canvas.
const KEY_CONTEXT: &str = "CanvasView";

actions!(workcell_editor, [ResetView]);

/// Registers the canvas's key bindings.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("ctrl-0", ResetView, Some(KEY_CONTEXT))]);
}

/// The canvas: a scene, the wires between its boxes, and the viewport they are seen through.
///
/// The viewport's screen coordinates are relative to the top-left corner of this view's element,
/// which is not necessarily the window's.
#[derive(Debug, Clone)]
pub struct CanvasView {
    scene: Scene,
    viewport: Viewport,
    start_viewport: Viewport,
    wires: Vec<Wire>,
    interaction: Interaction,
    /// The latest pointer position, relative to the canvas.
    pointer: Option<Point>,
    focus: Option<FocusHandle>,
    /// The text areas. Empty until [`CanvasView::create_fields`].
    fields: Fields,
}

impl CanvasView {
    #[must_use]
    pub fn new(scene: Scene, viewport: Viewport, wires: Vec<Wire>) -> Self {
        Self {
            scene,
            viewport,
            start_viewport: viewport,
            wires,
            interaction: Interaction::default(),
            pointer: None,
            focus: None,
            fields: Fields::default(),
        }
    }

    /// Creates a text area for every box that has a field.
    pub fn create_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fields = Fields::new(&self.scene, window, cx);
    }

    /// Gives the canvas the keyboard focus, so that its key bindings work.
    pub fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.focus = Some(focus);
    }

    fn reset_view(&mut self, _: &ResetView, _: &mut Window, cx: &mut Context<Self>) {
        self.viewport = self.start_viewport;
        cx.notify();
    }

    fn pointer_down(&mut self, button: Button, at: Point) {
        self.pointer = Some(at);
        self.interaction
            .pointer_down(button, at, self.viewport, &self.scene);
    }

    fn pointer_move(&mut self, at: Point, button_held: bool) {
        self.pointer = Some(at);
        self.interaction
            .pointer_move(at, button_held, &mut self.viewport, &mut self.scene);
    }

    fn scroll(&mut self, at: Point, scroll: Scroll) {
        self.pointer = Some(at);
        zoom_by_scroll(&mut self.viewport, at, scroll);
    }

    /// The box whose text field is the topmost thing at `at`.
    fn field_at(&self, at: Point) -> Option<NodeId> {
        self.scene
            .hit_test(self.viewport.screen_to_world(at))
            .filter(|hit| hit.region == Region::Field)
            .map(|hit| hit.id)
    }

    /// The zoom, and the world position under the pointer.
    fn status(&self) -> String {
        let zoom = self.viewport.zoom() * 100.0;
        match self.pointer {
            Some(at) => {
                let world = self.viewport.screen_to_world(at);
                format!("zoom {zoom:.0}%   world {:.0}, {:.0}", world.x, world.y)
            }
            None => format!("zoom {zoom:.0}%   world -"),
        }
    }
}

/// What the paint callbacks of one frame draw. They outlive the borrow of the view.
struct Frame {
    scene: Scene,
    viewport: Viewport,
    wires: Vec<Wire>,
}

/// A canvas element that covers its parent and only paints.
fn layer(paint: impl 'static + FnOnce(Bounds<Pixels>, &mut Window, &mut App)) -> Canvas<()> {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| paint(bounds, window, cx),
    )
}

/// The layer of one box. Its hitbox shows the arrow over the box, so that the text cursor of a
/// field underneath does not show through. A normal hitbox blocks nothing, so presses and scrolls
/// are routed as without it.
fn box_layer(frame: Rc<Frame>, id: NodeId, selected: bool) -> Canvas<Option<Hitbox>> {
    let placed = Rc::clone(&frame);
    canvas(
        move |bounds, window, _| {
            paint::box_bounds(&placed.scene, placed.viewport, id, bounds)
                .map(|area| window.insert_hitbox(area, HitboxBehavior::Normal))
        },
        move |bounds, hitbox, window, cx| {
            // The cursor asked for last wins, so a field painted after this box keeps its own.
            if let Some(hitbox) = hitbox {
                window.set_cursor_style(CursorStyle::Arrow, &hitbox);
            }
            paint::paint_box(
                &frame.scene,
                frame.viewport,
                id,
                selected,
                bounds,
                window,
                cx,
            );
        },
    )
}

impl Render for CanvasView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = Rc::new(Frame {
            scene: self.scene.clone(),
            viewport: self.viewport,
            wires: self.wires.clone(),
        });
        let entity = cx.entity();
        let surface = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, _| {
                paint::paint_background(bounds, window);
                listen(&entity, bounds, &hitbox, window);
            },
        )
        .size_full();

        let mut root = div()
            .size_full()
            .relative()
            .overflow_hidden()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(Self::reset_view))
            .child(surface);

        // Boxes and their text areas are separate elements in paint order, so that a box covers
        // the text areas below it.
        for id in self.scene.paint_order() {
            let selected = self.interaction.selected() == Some(id);
            root = root.child(
                box_layer(Rc::clone(&frame), id, selected)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
            );
            if let Some(field) = self.scene.absolute_field_rect(id) {
                let screen = self.viewport.world_rect_to_screen(field);
                root = root.children(self.fields.element(
                    id,
                    screen,
                    self.viewport.zoom(),
                    window,
                    cx,
                ));
            }
        }

        let wires = layer(move |bounds, window, _| {
            paint::paint_wires(&frame.scene, frame.viewport, &frame.wires, bounds, window);
        })
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        let status = div()
            .absolute()
            .left(px(theme::STATUS_INSET))
            .bottom(px(theme::STATUS_INSET))
            .text_size(px(theme::STATUS_SIZE))
            .text_color(rgb(theme::MUTED_TEXT))
            .child(self.status());

        let root = root.child(wires).child(status);
        match &self.focus {
            Some(focus) => root.track_focus(focus),
            None => root,
        }
    }
}

/// Registers the pointer listeners for the next frame. A press or scroll must be over the canvas;
/// moves and releases are taken from anywhere, so a drag follows the pointer wherever it goes.
///
/// The text areas lie above the canvas, so presses and scrolls are first seen in the capture
/// phase. The scene's hit test decides whose they are; what is the canvas's is stopped there, so
/// that a text area under a covering box never gets it.
fn listen(
    entity: &Entity<CanvasView>,
    bounds: Bounds<Pixels>,
    hitbox: &Hitbox,
    window: &mut Window,
) {
    let origin = bounds.origin;
    let local = move |position: gpui::Point<Pixels>| {
        let relative = position - origin;
        Point::new(f32::from(relative.x), f32::from(relative.y))
    };

    let view = entity.clone();
    let over = hitbox.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture || !over.is_hovered(window) {
            return;
        }
        let at = local(event.position);
        let on_field = view.read(cx).field_at(at).is_some();
        let button = button(event.button);
        if let Some(button) = button {
            view.update(cx, |view, cx| {
                view.pointer_down(button, at);
                cx.notify();
            });
        }
        // A middle press pans from anywhere and leaves the focus where it is.
        if button != Some(Button::Middle) {
            if on_field {
                return;
            }
            if let Some(focus) = view.read(cx).focus.clone() {
                window.focus(&focus, cx);
            }
            window.prevent_default();
        }
        cx.stop_propagation();
    });

    let view = entity.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
        if phase == DispatchPhase::Bubble {
            view.update(cx, |view, cx| {
                view.pointer_move(local(event.position), event.pressed_button.is_some());
                cx.notify();
            });
        }
    });

    let view = entity.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
        if phase != DispatchPhase::Bubble {
            return;
        }
        if let Some(button) = button(event.button) {
            view.update(cx, |view, cx| {
                view.interaction.pointer_up(button);
                cx.notify();
            });
        }
    });

    listen_for_scroll(entity, local, hitbox.clone(), window);
}

/// The wheel zooms, except over a focused text area with more text than fits: the wheel is left
/// to that one, also at the ends of its text, where it does nothing.
fn listen_for_scroll(
    entity: &Entity<CanvasView>,
    local: impl Fn(gpui::Point<Pixels>) -> Point + 'static,
    hitbox: Hitbox,
    window: &mut Window,
) {
    let view = entity.clone();
    window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
            return;
        }
        let at = local(event.position);
        let canvas = view.read(cx);
        let kept = canvas
            .field_at(at)
            .is_some_and(|id| canvas.fields.keeps_wheel(id, window, cx));
        if kept {
            return;
        }
        let scroll = match event.delta {
            ScrollDelta::Lines(delta) => Scroll::Lines(delta.y),
            ScrollDelta::Pixels(delta) => Scroll::Pixels(f32::from(delta.y)),
        };
        view.update(cx, |view, cx| {
            view.scroll(at, scroll);
            cx.notify();
        });
        cx.stop_propagation();
    });
}

/// The canvas's name for a mouse button, if it uses that button.
fn button(button: MouseButton) -> Option<Button> {
    match button {
        MouseButton::Left => Some(Button::Left),
        MouseButton::Middle => Some(Button::Middle),
        MouseButton::Right | MouseButton::Navigate(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_shows_zoom_and_the_world_point_under_the_pointer() {
        let viewport = Viewport::new(Point::new(80.0, 80.0), 2.0);
        let mut view = CanvasView::new(Scene::new(), viewport, Vec::new());
        assert_eq!(view.status(), "zoom 200%   world -");
        view.pointer_move(Point::new(100.0, 140.0), false);
        assert_eq!(view.status(), "zoom 200%   world 10, 30");
    }
}
