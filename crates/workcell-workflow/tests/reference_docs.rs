//! The workflows in `docs/` that claim to run today pass the parser and the static checks.

use workcell_workflow::check_workflow;

const ROSTER: &str = include_str!("../../../docs/reference-workflow-roster.md");

/// The bodies of the fenced `yaml` blocks of a markdown text.
fn yaml_blocks(markdown: &str) -> Vec<&str> {
    markdown
        .split("\n```yaml\n")
        .skip(1)
        .map(|rest| rest.split_once("\n```").expect("a closed fence").0)
        .collect()
}

#[test]
fn stage_a_of_the_roster_workflow_passes_the_static_checks() {
    let workflows: Vec<&str> = yaml_blocks(ROSTER)
        .into_iter()
        .filter(|block| block.starts_with("document:"))
        .collect();
    assert_eq!(workflows.len(), 1, "one workflow in the document");
    let workflow = check_workflow(workflows[0]).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(workflow.document.name, "roster-stage-a");
}
