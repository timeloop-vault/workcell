//! The hard-coded scene of the stage 2 prototype.

use super::geometry::Rect;
use super::scene::{NodeId, Scene, SceneError};
use super::wire::Wire;

/// The prototype's scene and the ids of what is in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Demo {
    pub scene: Scene,
    /// The `for` container.
    pub each_item: NodeId,
    /// The agent box inside the container, with the prompt field.
    pub review: NodeId,
    /// The box outside the container.
    pub collect: NodeId,
    /// From `review` to `collect`.
    pub wire: Wire,
}

/// Builds the demo scene.
///
/// # Errors
///
/// Passes on the errors of the scene's constructors. The demo's boxes cause none.
pub fn demo() -> Result<Demo, SceneError> {
    let mut scene = Scene::new();
    let each_item =
        scene.add_container(None, "for: each item", Rect::new(40.0, 40.0, 320.0, 220.0))?;
    let review = scene.add_leaf(
        Some(each_item),
        "agent: review",
        Rect::new(30.0, 60.0, 260.0, 130.0),
        Some(Rect::new(12.0, 40.0, 236.0, 78.0)),
    )?;
    let collect = scene.add_leaf(
        None,
        "do: collect",
        Rect::new(440.0, 110.0, 180.0, 80.0),
        None,
    )?;
    Ok(Demo {
        scene,
        each_item,
        review,
        collect,
        wire: Wire {
            from: review,
            to: collect,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::geometry::Point;

    #[test]
    fn demo_scene_is_well_formed() {
        let mut demo = demo().unwrap();
        let outer = demo.scene.absolute_rect(demo.each_item).unwrap();
        let inner = demo.scene.absolute_rect(demo.review).unwrap();
        let collect = demo.scene.absolute_rect(demo.collect).unwrap();
        assert_eq!(outer.union(inner), outer);
        assert!(collect.left() > outer.right());
        assert!(demo.wire.path(&demo.scene).is_some());

        // The child already lies inside the content area, so adding it did not move it.
        let placed = demo.scene.node(demo.review).unwrap().rect();
        demo.scene.move_by(demo.review, Point::default()).unwrap();
        assert_eq!(placed.origin, Point::new(30.0, 60.0));
        assert_eq!(demo.scene.node(demo.review).unwrap().rect(), placed);

        let field = demo.scene.absolute_field_rect(demo.review).unwrap();
        assert_eq!(inner.union(field), inner);
    }
}
