# 0031. Editor crate outside the workspace build, with gpui-component for text input

- Status: Accepted
- Date: 2026-12-23

## Context

[ADR-0029](0029-visual-workflow-editor.md) makes the visual editor its own binary crate on GPUI.
Stage 2 is a canvas prototype with a multi-line prompt field.

GPUI brings a large dependency tree (the editor's `Cargo.lock` has 709 packages). On Linux it also
needs system libraries. `just check`, the pre-commit clippy and the CI job `check` all build the
whole workspace, and that job does not install those libraries.

GPUI 0.3.0 ships no text input element, only the hook for keyboard and IME input. The
`gpui-component` crate provides a multi-line text area with wrap, selection, clipboard, undo and
IME.

## Decision

The owner decided this on 2026-12-23.

- We will keep the crate at `crates/workcell-editor`, but leave it out of the workspace with
  `exclude` in the root `Cargo.toml`. It has its own `Cargo.lock` and a copy of the workspace
  lints.
- `just check` and the git hooks will not build it. `just editor-check` builds, tests,
  format-checks and lints it, and a change to the crate must pass it.
- A separate CI job, `editor`, will cover it on Linux. It installs GPUI's Ubuntu system libraries
  with `apt-get`, and runs the build, tests, format check and clippy. Build, test and clippy use
  `--locked`; `cargo fmt` has no such flag. It compiles and runs unit tests only. It opens no
  window, since the runner has no display. The `check` and `leaks` jobs are unchanged.
- We will keep all of the prototype's code, as the start of the stage 3 editor.
- We will pin these from crates.io. All three are Apache-2.0; this repo is MIT.
  - `gpui =0.3.0`: the toolkit chosen in ADR-0029.
  - `gpui_platform =0.3.0` (features `font-kit`, `wayland`, `x11`): GPUI's OS backend.
  - `gpui-component =1.1.0`: used for the multi-line prompt field only.
- We will also depend on `thiserror = "2"`, for typed errors in library code, as AGENTS.md asks.

What the prototype showed is in the [results document](../editor-canvas-prototype.md).

## Alternatives considered

- A normal workspace member. The `check` job would need an `apt-get` step, every check would
  compile GPUI, and sibling branches would share a large `Cargo.lock`.
- Leave Linux unverified until stage 3. The owner turned this down.
- A one-off local container build for Linux. The owner turned this down.
- Throwaway code under `spikes/`. The owner wants the prototype to be the start of the editor.
- A text field of our own on GPUI's input hook. It is a large and risky piece of work.
- GPUI pinned to a git revision. It clashes with gpui-component's exact pin of GPUI.

## Consequences

- The workspace build, the hooks and the `check` job stay as fast and as portable as before.
- The hooks and `just check` do not check the editor. The CI job `editor` does, on pushes to
  `main` and on pull requests. It does not check Windows.
- The lint and package values are copied, so they can drift from the workspace's.
- There are two lock files. Dependency versions can differ between them.
- GPUI and gpui-component are pre-1.0. gpui-component releases about weekly and pins GPUI
  exactly, so the two must be upgraded together.
- The full tree of transitive licences has not been audited. Follow-up work.
- Opening a window on Linux is unverified. The CI job only compiles and runs unit tests.
- When the editor starts to use `workcell-workflow`, it will depend on it by path, from outside
  the workspace.

## Open questions

- When should the crate join the workspace?
