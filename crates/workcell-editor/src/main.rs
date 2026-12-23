//! The editor binary: one window that shows the demo scene of the stage 2 prototype.
//!
//! `WORKCELL_EDITOR_ZOOM` overrides the start zoom, to check a zoomed picture.

use std::process::ExitCode;

use gpui::{App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_component::{Root, Theme, ThemeMode};
use workcell_editor::canvas::demo::{Demo, demo};
use workcell_editor::canvas::geometry::Point;
use workcell_editor::canvas::viewport::Viewport;
use workcell_editor::view::{CanvasView, bind_keys};

const WINDOW_TITLE: &str = "Workcell editor (canvas prototype)";
const WINDOW_WIDTH: f32 = 1100.0;
const WINDOW_HEIGHT: f32 = 700.0;

/// Where the world origin starts on screen; leaves a margin around the demo scene.
const START_PAN: Point = Point::new(80.0, 80.0);

fn main() -> ExitCode {
    let Demo { scene, wire, .. } = match demo() {
        Ok(demo) => demo,
        Err(error) => {
            eprintln!("workcell-editor: cannot build the demo scene: {error}");
            return ExitCode::FAILURE;
        }
    };
    let zoom = start_zoom(std::env::var("WORKCELL_EDITOR_ZOOM").ok().as_deref());
    let view = CanvasView::new(scene, Viewport::new(START_PAN, zoom), vec![wire]);
    gpui_platform::application().run(move |cx| open_window(view, cx));
    ExitCode::SUCCESS
}

/// Opens the editor's window, and quits if that fails.
fn open_window(mut view: CanvasView, cx: &mut App) {
    gpui_component::init(cx);
    // The editor's colours are a light theme, whatever the system is set to.
    Theme::change(ThemeMode::Light, None, cx);
    bind_keys(cx);
    let window_size = size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            window_size,
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some(WINDOW_TITLE.into()),
            ..TitlebarOptions::default()
        }),
        ..WindowOptions::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| {
            view.create_fields(window, cx);
            view.take_focus(window, cx);
            view
        });
        // The component library's inputs expect its `Root` as the window's root view.
        cx.new(|cx| Root::new(view, window, cx))
    });
    cx.spawn(async move |cx| {
        if let Err(error) = opened.await {
            eprintln!("workcell-editor: cannot open the window: {error:#}");
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
    cx.activate(true);
}

/// The zoom to start with: `value` as a number, or 1 if it is absent or not one. The viewport
/// clamps it to its range.
fn start_zoom(value: Option<&str>) -> f32 {
    value
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_zoom_falls_back_to_one() {
        for (value, expected) in [
            (None, 1.0),
            (Some(""), 1.0),
            (Some("large"), 1.0),
            (Some(" 2.5 "), 2.5),
        ] {
            assert!(
                (start_zoom(value) - expected).abs() < f32::EPSILON,
                "{value:?}"
            );
        }
    }
}
