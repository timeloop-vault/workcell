//! Named items of a check body, folded into one verdict.

use crate::verdict::Verdict;

/// The state of one item. A later variant outranks an earlier one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemState {
    Ok,
    /// What the item looks for was not seen, so it says nothing.
    NotObserved,
    /// The positive control failed, so a match of this item would prove nothing.
    ControlFailed,
    Failed,
}

impl ItemState {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "PASS",
            Self::Failed => "FAIL",
            Self::ControlFailed => "CONTROL FAILED",
            Self::NotObserved => "NOT RUN",
        }
    }
}

/// The items of one check. Recording a name again keeps the higher ranked state, so a later success
/// clears nothing. Only [`Items::settle`] lets a retried observation replace "not observed", and
/// nothing clears a failure.
#[derive(Debug, Default)]
pub struct Items {
    items: Vec<(String, ItemState)>,
}

impl Items {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a state and returns the evidence line that says so.
    pub fn record(&mut self, name: &str, state: ItemState, detail: &str) -> String {
        match self.items.iter_mut().find(|(n, _)| n == name) {
            Some((_, held)) => *held = state.max(*held),
            None => self.items.push((name.to_owned(), state)),
        }
        format!("{name}. {}: {detail}", state.label())
    }

    /// Records what a retried observation saw. It replaces [`ItemState::NotObserved`]; against any
    /// other state it counts as [`Items::record`] does, so it never clears a failure or a failed
    /// control.
    pub fn settle(&mut self, name: &str, state: ItemState, detail: &str) -> String {
        if let Some((_, held)) = self.items.iter_mut().find(|(n, _)| n == name)
            && *held == ItemState::NotObserved
        {
            *held = state;
        }
        self.record(name, state, detail)
    }

    /// One verdict: any failed item gives FAIL; else a failed control or an item not observed
    /// gives NOT RUN; else PASS with `pass_sentence`. No items at all is a FAIL.
    #[must_use]
    pub fn verdict(&self, pass_sentence: &str) -> Verdict {
        let named = |state: ItemState| {
            let names: Vec<&str> = self
                .items
                .iter()
                .filter(|(_, s)| *s == state)
                .map(|(n, _)| n.as_str())
                .collect();
            (!names.is_empty()).then(|| names.join(", "))
        };
        let failed = named(ItemState::Failed);
        let control = named(ItemState::ControlFailed);
        let unseen = named(ItemState::NotObserved);
        if self.items.is_empty() {
            return Verdict::fail("the check judged no item");
        }
        if let Some(failed) = failed {
            let mut sentence = format!("failed items: {failed}");
            if let Some(control) = control {
                sentence = format!("{sentence}; controls also failed: {control}");
            }
            if let Some(unseen) = unseen {
                sentence = format!("{sentence}; not observed: {unseen}");
            }
            return Verdict::fail(sentence);
        }
        match (control, unseen) {
            (Some(control), _) => Verdict::not_run(format!(
                "controls failed for {control}, so the matching items prove nothing"
            )),
            (None, Some(unseen)) => Verdict::not_run(format!("not observed: {unseen}")),
            (None, None) => Verdict::pass(pass_sentence),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verdict::Status;
    use ItemState::{ControlFailed, Failed, NotObserved, Ok};

    fn fold(records: &[(&str, ItemState)]) -> Status {
        let mut items = Items::new();
        for (name, state) in records {
            items.record(name, *state, "detail");
        }
        items.verdict("all hold").status
    }

    #[test]
    fn folding() {
        assert_eq!(fold(&[]), Status::Fail);
        assert_eq!(fold(&[("A", Ok), ("B", Ok)]), Status::Pass);
        assert_eq!(fold(&[("A", Ok), ("B", NotObserved)]), Status::NotRun);
        assert_eq!(fold(&[("A", Ok), ("B", ControlFailed)]), Status::NotRun);
        assert_eq!(fold(&[("A", ControlFailed), ("B", Failed)]), Status::Fail);
    }

    #[test]
    fn repeats_never_clear_a_failure() {
        assert_eq!(fold(&[("A", Failed), ("A", Ok)]), Status::Fail);
        assert_eq!(fold(&[("A", Failed), ("A", NotObserved)]), Status::Fail);
        assert_eq!(fold(&[("A", ControlFailed), ("A", Ok)]), Status::NotRun);
        assert_eq!(fold(&[("A", NotObserved), ("A", Ok)]), Status::NotRun);
        assert_eq!(fold(&[("A", Ok), ("A", NotObserved)]), Status::NotRun);
        assert_eq!(fold(&[("A", Ok), ("A", Failed)]), Status::Fail);
    }

    #[test]
    fn settling_clears_only_what_was_not_observed() {
        let settled = |first, then| {
            let mut items = Items::new();
            items.record("A", first, "detail");
            items.settle("A", then, "detail");
            items.verdict("all hold").status
        };
        assert_eq!(settled(NotObserved, Ok), Status::Pass);
        assert_eq!(settled(NotObserved, Failed), Status::Fail);
        assert_eq!(settled(NotObserved, NotObserved), Status::NotRun);
        assert_eq!(settled(Failed, Ok), Status::Fail);
        assert_eq!(settled(Failed, NotObserved), Status::Fail);
        assert_eq!(settled(ControlFailed, Ok), Status::NotRun);
        assert_eq!(settled(Ok, NotObserved), Status::NotRun);
    }
}
