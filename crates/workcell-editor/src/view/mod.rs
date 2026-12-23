//! The GPUI side of the editor. Everything here draws what [`crate::canvas`] describes.

mod canvas_view;
mod fields;
mod paint;
pub mod theme;

pub use canvas_view::{CanvasView, bind_keys};
