//! Toolkit-free canvas logic. All coordinates are `f32`, with x growing right and y growing down.
//!
//! Boxes live in world coordinates ([`scene`]). A [`viewport`] maps world coordinates to screen
//! coordinates, so a GUI converts pointer positions to world coordinates before it asks the scene
//! anything.

pub mod demo;
pub mod geometry;
pub mod interaction;
pub mod scene;
pub mod viewport;
pub mod wire;
