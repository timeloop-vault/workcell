//! The visual workflow editor of Workcell
//! (docs/adr/0029-visual-workflow-editor.md).
//!
//! This crate holds the stage 2 prototype. The [`canvas`] module is the logic: geometry, the
//! viewport, the tree of boxes and the wires. It uses no GUI toolkit, so it can be tested on its
//! own. The [`view`] module draws it with GPUI.

pub mod canvas;
pub mod view;
