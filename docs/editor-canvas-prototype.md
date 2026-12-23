# Editor canvas prototype: results

Stage 2 of [ADR-0029](adr/0029-visual-workflow-editor.md): does a GPUI canvas work for the visual
workflow editor? **Verdict: yes, go on with GPUI.** This was shown on Windows only. Clipboard,
selection and IME are not yet checked. For a picture of how it works, see the
[explainer](explainers/editor-canvas.html). The dependency decisions are in
[ADR-0031](adr/0031-editor-crate-outside-the-workspace.md).

## What was built

A small desktop app in [`crates/workcell-editor`](../crates/workcell-editor). It shows one
hard-coded scene: a `for` container, an agent box inside it with a multi-line prompt field, a
second box outside, and a wire between the two boxes. It does not read or write workflow YAML.
The crate has two halves:

- `canvas/`: logic with no GUI toolkit. It holds geometry, the viewport, the scene (the tree of
  boxes), the wire, pointer interaction and the demo scene.
- `view/`: the GPUI side. It holds the theme, the canvas view, painting and the text fields.

All of it is written to be kept, as the start of the stage 3 editor.

## How to run it

```
just editor         # cargo run --manifest-path crates/workcell-editor/Cargo.toml
just editor-check   # build, test, fmt check and clippy
```

The crate is outside the workspace, so `just check` does not build it. A separate CI job,
`editor`, does. Set `WORKCELL_EDITOR_ZOOM` (for example `2.5`) to choose the start zoom. The zoom
range is 25% to 400%.

| Action | Control |
| --- | --- |
| Move a box | Drag its header or body with the left button |
| Move the container | Drag it; the box inside moves with it |
| Pan | Left-drag empty canvas, or middle-drag |
| Zoom about the pointer | Wheel |
| Reset the view to the start view | Ctrl+0 |
| Edit the prompt | Click the prompt field |

## Platform and method

Windows 11, x86_64 MSVC, Rust 1.100.1 stable, debug build, Direct3D 11 renderer, display scaling
100% (96 DPI).

Live checks were done by an agent. It posted synthetic pointer and key input to the app's own
window and read screenshots. No person used a physical mouse.

## Results

| Requirement | Result | How it was checked |
| --- | --- | --- |
| GPUI builds under `unsafe_code = "forbid"` in our code | Works | Build |
| Boxes, borders, wire and titles painted by us | Works; dashed rounded borders exist, but the dash length cannot be set | Live |
| Sharp text at 50%, 100% and 250% | Works | Live |
| Nested hit testing | The inner box drags alone; the container drags with its child | Live and unit tests |
| Child stays inside the container | Clamped to the content area; no drift from the pointer afterwards | Live and unit tests |
| Zoom about the pointer | The world point under the pointer stays put (seen at 155%) | Live and unit tests |
| Status line | Shows zoom and world coordinates | Live and unit test |
| Wire follows its boxes | Works | Live |
| Multi-line text | Three lines with Swedish, accented, euro and Japanese characters show | Live |
| Caret placed by click | Lands where clicked at 50%, 100% and 250% | Live |
| Typing | ASCII, Enter and `0` work | Live |
| Wrapping | The start text wraps the same at 50%, 100% and 250% (see limits) | Live; unit test from 70% up |
| Field follows its box | Under drag and zoom | Live |
| Drag inside the field | Moves no box and does not pan | Live and unit test |
| Ctrl+0 with the field focused | Works | Live |
| Wheel | Scrolls a focused, overflowing field; otherwise zooms the canvas | Live |
| Focus | A field press focuses; a left or right press outside blurs | Live |
| Pan by left-drag and middle-drag | Works in tests; not tried in a live window | Unit tests only |

## What was measured

- Tests: 43 library unit tests and 1 binary unit test pass. Fmt and pedantic clippy are clean
  (`just editor-check`). `just check` is not affected.
- Dependencies: 709 packages in the editor's `Cargo.lock`.
- Build: a clean debug build took about 1 m 56 s after fetch.
- The Windows build needs the Windows SDK shader compiler `fxc.exe`. CMake is not needed.

No frame time or other performance number was measured.

## Limits found

- **Zoom is manual.** GPUI cannot scale a subtree, so every position, size, stroke, radius and
  font size is multiplied by the zoom in our code.
- **The text area does not scale fully.** Text, line height, our border, radius and padding scale.
  The component's own 4 px padding, 10 px wrap margin, 1 px caret and scrollbar width do not.
- **Low zoom is poor.** At 50% the text is barely readable (about 6.5 px). Extra right padding
  keeps the wrap width stable from about 70% zoom up. Below that the wrap width is narrower, so
  some text can wrap differently.
- A press in our padding around the text focuses the field but does not move the caret.
- On Windows, GPUI delivers scroll only as whole-line deltas, also from touchpads. Zoom is
  therefore stepped, 5% per line.
- Any mouse button release ends pointer capture, even during a drag, and the loss is not reported.
  The code ends a gesture when a move arrives with no button held.
- Wires are painted above all boxes and text fields.
- The view clones the whole scene on every repaint, and child lookup scans all nodes. So painting
  and hit testing grow with the square of the node count. This is harmless with the three demo
  boxes. The owner decided on 2026-12-23 to restructure the scene storage at the start of stage 3.
- A known upstream bug, not reproduced here: with gpui-component issue 4181, IME composition does
  not end on blur on Windows.
- GPUI and gpui-component are both pre-1.0. gpui-component releases about weekly and pins GPUI
  exactly, so the two must be upgraded together.

## Not exercised or not verified

- Clipboard copy, cut and paste.
- Selecting text by mouse drag.
- IME input.
- Undo.
- The context menu.
- Panning by left-drag and by middle-drag in a live window.
- A middle press keeping the prompt field focused. The code does this, but no test covers it.
- Releasing a drag outside the window.
- A physical mouse, and a touchpad.
- Display scaling above 100%.
- System dark mode (the app sets a light theme).
- A release build.
- Frame time and performance.
- macOS.
- The arrow cursor, instead of the I-beam, where a box covers a prompt field. This is reasoned
  from GPUI's source and was not seen live.
- Linux. Compile and unit tests are checked by the CI job `editor` from the first push on. That
  job had not run when this document was written. Opening a window on Linux is unverified.
  GPUI's docs list these Ubuntu packages:
  `build-essential pkg-config libfontconfig-dev libwayland-dev libxkbcommon-dev libxcb1-dev
  libxkbcommon-x11-dev libvulkan1`. GPUI's own CI also installs
  `libx11-xcb-dev libxcb-randr0-dev libxcb-xfixes0-dev`.

## Verdict

**Go on with GPUI for the canvas.** No wall was hit, so the egui fallback in ADR-0029 is not
needed. Four conditions carry into stage 3:

1. The owner checks clipboard, selection and IME by hand.
2. The CI job `editor` passes on Linux. A green `editor` job is the minimum before the crate joins
   the workspace; whether and when it joins is left open in
   [ADR-0031](adr/0031-editor-crate-outside-the-workspace.md).
3. Below about 70% zoom, the prompt is shown as plain painted text, not as a live field. This is
   not built yet.
4. The scene storage is restructured, as the first task of stage 3. See the entry on repaint cost
   under [Limits found](#limits-found).

## Try it

For the owner. Run `just editor`, then:

1. Drag the agent box to the edges of the container.
2. Drag the container.
3. Pan, by dragging empty canvas and by middle-drag.
4. Zoom in and out with the pointer over a box corner. The corner should stay under the pointer.
5. Zoom in far, click into the prompt and type. Press Enter.
6. Select text with the mouse, then copy and paste it.
7. Type with an IME or with dead keys (for example `´` then `e`).
8. Add lines until the prompt overflows, and scroll it.
9. Press Ctrl+0.
