//! The harness permission policy: pure functions over the agent ceiling and the step's
//! narrowing. See docs/adr/0013-harness-permission-policy.md.
//!
//! The order is `deny < ask < allow`. A kind missing from the ceiling is denied, and so is a
//! request with no kind.

use std::collections::BTreeMap;

use serde::Serialize;
use thiserror::Error;

use crate::model::{PermissionAction, PermissionKind};

/// Which layer fixed the effective action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetBy {
    /// The step narrowed the agent's action.
    Step,
    /// The agent's ceiling decided.
    Agent,
    /// Nothing listed the kind, so the default deny applies.
    Default,
}

/// The effective action for one tool call and who set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Decision {
    /// What to do.
    pub action: PermissionAction,
    /// Which layer decided.
    pub set_by: SetBy,
}

/// A step tried to widen the agent's ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error(
    "step permission `{kind:?}: {step:?}` widens the agent ceiling `{ceiling:?}`; a step may only narrow"
)]
pub struct PolicyError {
    /// The kind the step widened.
    pub kind: PermissionKind,
    /// The agent's action for it (`Deny` when the agent does not list the kind).
    pub ceiling: PermissionAction,
    /// The step's higher action.
    pub step: PermissionAction,
}

/// The action for a tool call of `kind`: the lower of the agent ceiling and the step entry.
#[must_use]
pub fn effective(
    ceiling: &BTreeMap<PermissionKind, PermissionAction>,
    step: &BTreeMap<PermissionKind, PermissionAction>,
    kind: Option<&PermissionKind>,
) -> Decision {
    let denied = Decision {
        action: PermissionAction::Deny,
        set_by: SetBy::Default,
    };
    let Some(kind) = kind else {
        return denied;
    };
    let Some(&agent) = ceiling.get(kind) else {
        return denied;
    };
    match step.get(kind) {
        Some(&narrowed) if narrowed < agent => Decision {
            action: narrowed,
            set_by: SetBy::Step,
        },
        _ => Decision {
            action: agent,
            set_by: SetBy::Agent,
        },
    }
}

/// Reject the first step entry (in map order) that is higher than the agent ceiling. A kind the
/// ceiling does not list counts as `Deny`.
///
/// # Errors
///
/// Returns a [`PolicyError`] for the first step entry above the ceiling.
pub fn check_narrowing(
    ceiling: &BTreeMap<PermissionKind, PermissionAction>,
    step: &BTreeMap<PermissionKind, PermissionAction>,
) -> Result<(), PolicyError> {
    for (&kind, &requested) in step {
        let allowed = ceiling
            .get(&kind)
            .copied()
            .unwrap_or(PermissionAction::Deny);
        if requested > allowed {
            return Err(PolicyError {
                kind,
                ceiling: allowed,
                step: requested,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use PermissionAction::{Allow, Ask, Deny};
    use PermissionKind::{Edit, Execute, Read};

    type Map = BTreeMap<PermissionKind, PermissionAction>;

    fn map(entries: &[(PermissionKind, PermissionAction)]) -> Map {
        entries.iter().copied().collect()
    }

    fn decide(ceiling: PermissionAction, step: Option<PermissionAction>) -> Decision {
        let step = step.map_or_else(Map::default, |a| map(&[(Edit, a)]));
        effective(&map(&[(Edit, ceiling)]), &step, Some(&Edit))
    }

    #[test]
    fn lower_of_ceiling_and_step_for_every_pair() {
        let all = [Deny, Ask, Allow];
        for ceiling in all {
            for step in all {
                assert_eq!(
                    decide(ceiling, Some(step)).action,
                    ceiling.min(step),
                    "{ceiling:?} vs {step:?}"
                );
            }
        }
    }

    #[test]
    fn set_by_step_only_when_strictly_lower() {
        assert_eq!(decide(Allow, Some(Ask)).set_by, SetBy::Step);
        assert_eq!(decide(Allow, Some(Deny)).set_by, SetBy::Step);
        assert_eq!(decide(Ask, Some(Deny)).set_by, SetBy::Step);
        assert_eq!(decide(Ask, Some(Ask)).set_by, SetBy::Agent);
        assert_eq!(decide(Allow, Some(Allow)).set_by, SetBy::Agent);
        assert_eq!(decide(Deny, Some(Deny)).set_by, SetBy::Agent);
        assert_eq!(decide(Ask, Some(Allow)).set_by, SetBy::Agent);
        assert_eq!(decide(Allow, None).set_by, SetBy::Agent);
        assert_eq!(decide(Allow, None).action, Allow);
    }

    #[test]
    fn kind_missing_from_ceiling_is_denied_by_default() {
        let ceiling = map(&[(Read, Allow)]);
        let expected = Decision {
            action: Deny,
            set_by: SetBy::Default,
        };
        assert_eq!(effective(&ceiling, &Map::new(), Some(&Edit)), expected);
        // A step cannot grant what the agent does not list.
        let step = map(&[(Edit, Allow)]);
        assert_eq!(effective(&ceiling, &step, Some(&Edit)), expected);
        assert_eq!(effective(&Map::new(), &Map::new(), Some(&Read)), expected);
    }

    #[test]
    fn request_without_kind_is_denied_by_default() {
        let ceiling = map(&[(Read, Allow)]);
        assert_eq!(
            effective(&ceiling, &Map::new(), None),
            Decision {
                action: Deny,
                set_by: SetBy::Default
            }
        );
    }

    #[test]
    fn set_by_serializes_snake_case() {
        let json = serde_json::to_value(Decision {
            action: Ask,
            set_by: SetBy::Default,
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({"action": "ask", "set_by": "default"})
        );
        assert_eq!(serde_json::to_value(SetBy::Step).unwrap(), "step");
        assert_eq!(serde_json::to_value(SetBy::Agent).unwrap(), "agent");
    }

    #[test]
    fn widening_is_rejected_with_details() {
        let ceiling = map(&[(Edit, Ask), (Read, Allow)]);
        let err = check_narrowing(&ceiling, &map(&[(Edit, Allow)])).unwrap_err();
        assert_eq!(
            err,
            PolicyError {
                kind: Edit,
                ceiling: Ask,
                step: Allow
            }
        );
        let err = check_narrowing(&ceiling, &map(&[(Edit, Ask), (Execute, Ask)])).unwrap_err();
        assert_eq!(
            err,
            PolicyError {
                kind: Execute,
                ceiling: Deny,
                step: Ask
            }
        );
        assert!(err.to_string().contains("Execute"));
    }

    #[test]
    fn first_widening_in_map_order_is_reported() {
        let ceiling = map(&[(Read, Ask), (Edit, Ask)]);
        let step = map(&[(Edit, Allow), (Read, Allow)]);
        // `Read` sorts before `Edit`.
        assert_eq!(check_narrowing(&ceiling, &step).unwrap_err().kind, Read);
    }

    #[test]
    fn equal_and_narrower_are_accepted() {
        let ceiling = map(&[(Edit, Ask), (Read, Allow)]);
        assert!(check_narrowing(&ceiling, &Map::new()).is_ok());
        assert!(check_narrowing(&ceiling, &map(&[(Edit, Ask), (Read, Allow)])).is_ok());
        assert!(check_narrowing(&ceiling, &map(&[(Edit, Deny), (Read, Ask)])).is_ok());
        // An unlisted kind may appear only as deny.
        assert!(check_narrowing(&ceiling, &map(&[(Execute, Deny)])).is_ok());
    }
}
