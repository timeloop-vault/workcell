//! The text areas in the prompt fields: one editable state per box that has a field, and the
//! element that shows it over the field's place on screen.
//!
//! GPUI cannot scale a subtree, so the element is given sizes already multiplied by the zoom. Some
//! sizes inside the component are constants in screen pixels and cannot be scaled: the caret is
//! 1 px wide, the text wraps 10 px before the right edge, and the scrollbar keeps its size.

use std::collections::HashMap;

use gpui::{
    App, AppContext, Entity, Focusable, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Styled, Window, div, px, relative, rgb,
};
use gpui_component::Sizable;
use gpui_component::input::{Textarea, TextareaState};

use super::theme;
use crate::canvas::geometry::Rect;
use crate::canvas::scene::{NodeId, Scene};

/// What every text area holds at start. It is not ASCII only, to check shaping and caret places.
const START_TEXT: &str =
    "Review the change in {{ item }}.\nSvara kort: åäö, naïve, €.\n日本語のテスト ✓";

/// The horizontal padding the component's extra small size puts around its text. It is in screen
/// pixels and cannot be set.
const COMPONENT_PAD_X: f32 = 4.0;

/// How far before its right edge the component wraps the text. It is in screen pixels and cannot
/// be set.
const COMPONENT_WRAP_MARGIN: f32 = 10.0;

/// The sizes of a text area at one zoom, in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Metrics {
    text: f32,
    line: f32,
    border: f32,
    radius: f32,
    /// Padding added around the component. The component's own fixed spacing counts towards the
    /// zoomed space on each side, so that text wraps at the same places at every zoom. That holds
    /// from a zoom of 0.7: below it the fixed spacing on the right is the wider of the two.
    pad_left: f32,
    pad_right: f32,
    pad_y: f32,
}

impl Metrics {
    fn at(zoom: f32) -> Self {
        Self {
            text: theme::FIELD_TEXT_SIZE * zoom,
            line: theme::FIELD_LINE_HEIGHT * zoom,
            border: theme::FIELD_BORDER * zoom,
            radius: theme::FIELD_RADIUS * zoom,
            pad_left: (theme::FIELD_PAD_LEFT * zoom - COMPONENT_PAD_X).max(0.0),
            pad_right: (theme::FIELD_PAD_RIGHT * zoom - COMPONENT_PAD_X - COMPONENT_WRAP_MARGIN)
                .max(0.0),
            pad_y: theme::FIELD_PAD_Y * zoom,
        }
    }
}

/// The text area states, by the box they belong to.
#[derive(Debug, Clone, Default)]
pub(super) struct Fields {
    states: HashMap<NodeId, Entity<TextareaState>>,
}

impl Fields {
    /// A state with the start text for every box of `scene` that has a field.
    pub(super) fn new(scene: &Scene, window: &mut Window, cx: &mut App) -> Self {
        let states = scene
            .paint_order()
            .into_iter()
            .filter(|&id| scene.absolute_field_rect(id).is_some())
            .map(|id| {
                let state = cx.new(|cx| TextareaState::new(window, cx).default_value(START_TEXT));
                (id, state)
            })
            .collect();
        Self { states }
    }

    /// Whether the text area of `id` has the keyboard focus.
    pub(super) fn is_focused(&self, id: NodeId, window: &Window, cx: &App) -> bool {
        self.states
            .get(&id)
            .is_some_and(|state| state.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Whether the wheel over the text area of `id` is for its text: it has the focus and more
    /// text than fits.
    pub(super) fn keeps_wheel(&self, id: NodeId, window: &Window, cx: &App) -> bool {
        self.is_focused(id, window, cx)
            && self.states.get(&id).is_some_and(|state| {
                let state = state.read(cx);
                state.content_height_f64() > f64::from(f32::from(state.input_bounds().size.height))
            })
    }

    /// The text area of `id`, filling `screen`, which is relative to the parent element. `None`
    /// for a box without a state.
    pub(super) fn element(
        &self,
        id: NodeId,
        screen: Rect,
        zoom: f32,
        window: &Window,
        cx: &App,
    ) -> Option<impl IntoElement + use<>> {
        let state = self.states.get(&id)?.clone();
        let metrics = Metrics::at(zoom);
        let outline = if self.is_focused(id, window, cx) {
            theme::ACCENT
        } else {
            theme::BORDER
        };
        // Without its own appearance the component has no frame, so the frame here can be zoomed.
        let area = Textarea::new(&state)
            .appearance(false)
            .xsmall()
            .h(relative(1.0))
            .text_size(px(metrics.text))
            .line_height(px(metrics.line));
        Some(
            div()
                .absolute()
                .left(px(screen.left()))
                .top(px(screen.top()))
                .w(px(screen.size.width))
                .h(px(screen.size.height))
                .overflow_hidden()
                .bg(rgb(theme::SURFACE))
                .border(px(metrics.border))
                .border_color(rgb(outline))
                .rounded(px(metrics.radius))
                .pl(px(metrics.pad_left))
                .pr(px(metrics.pad_right))
                .py(px(metrics.pad_y))
                .cursor_text()
                // A press on the padding, outside the component, focuses the text too.
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    if !window.default_prevented() {
                        state.update(cx, |state, cx| state.focus(window, cx));
                        window.prevent_default();
                    }
                })
                .child(area),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_follow_the_zoom() {
        let zoomed = Metrics::at(2.0);
        let expected = Metrics {
            text: 26.0,
            line: 32.5,
            border: 2.0,
            radius: 12.0,
            pad_left: 12.0,
            pad_right: 26.0,
            pad_y: 8.0,
        };
        assert_eq!(zoomed, expected);
    }

    #[test]
    fn wrap_width_scales_with_the_zoom() {
        // The width the text wraps at, in world units, for a field 200 units wide.
        let wrap = |zoom: f32| {
            let m = Metrics::at(zoom);
            let fixed = 2.0 * COMPONENT_PAD_X + COMPONENT_WRAP_MARGIN;
            (200.0 * zoom - 2.0 * m.border - m.pad_left - m.pad_right - fixed) / zoom
        };
        for zoom in [0.7, 1.0, 2.5, 4.0] {
            assert!((wrap(zoom) - wrap(1.0)).abs() < 0.001, "{zoom}");
        }
    }

    #[test]
    fn padding_is_never_negative() {
        let smallest = Metrics::at(0.25);
        assert!(smallest.pad_left.abs() < f32::EPSILON);
        assert!(smallest.pad_right.abs() < f32::EPSILON);
    }
}
