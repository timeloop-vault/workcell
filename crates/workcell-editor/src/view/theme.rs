//! Colours and metrics of the light theme. Colours are `0xRRGGBB`; metrics are in world units, so
//! they are multiplied by the zoom before painting.

/// Window background.
pub const BACKGROUND: u32 = 0x00fb_faf7;
pub const TEXT: u32 = 0x001f_2328;
pub const MUTED_TEXT: u32 = 0x0057_606a;
/// Box outlines.
pub const ACCENT: u32 = 0x000b_5fc4;
/// Wires.
pub const ACCENT_2: u32 = 0x00b3_5900;
/// Fill of leaves and text fields.
pub const SURFACE: u32 = 0x00ff_ffff;
/// Outline of text fields.
pub const BORDER: u32 = 0x00c9_ced6;

/// Width of box outlines and wires.
pub const STROKE: f32 = 2.5;
pub const CONTAINER_RADIUS: f32 = 14.0;
pub const LEAF_RADIUS: f32 = 10.0;
/// Width of the second outline around the selected box.
pub const SELECTION_STROKE: f32 = 3.0;
/// How far outside a selected box its second outline runs.
pub const SELECTION_OFFSET: f32 = 5.0;
/// Text size of the status line. It is not zoomed.
pub const STATUS_SIZE: f32 = 12.0;
/// Space between the status line and the window's edges.
pub const STATUS_INSET: f32 = 8.0;
pub const FIELD_BORDER: f32 = 1.0;
pub const FIELD_RADIUS: f32 = 6.0;
pub const FIELD_TEXT_SIZE: f32 = 13.0;
pub const FIELD_LINE_HEIGHT: f32 = 16.25;
/// Space between a text field's border and its text.
pub const FIELD_PAD_LEFT: f32 = 8.0;
/// Space between the wrap edge of a text field and its right border; the scrollbar lies in it.
pub const FIELD_PAD_RIGHT: f32 = 20.0;
pub const FIELD_PAD_Y: f32 = 4.0;
pub const TITLE_SIZE: f32 = 13.0;
/// Space between a box's left edge and its title.
pub const TITLE_INSET: f32 = 12.0;
/// Length of a wire's arrowhead, along the wire.
pub const ARROW_LENGTH: f32 = 10.0;
/// Half the width of the arrowhead's base.
pub const ARROW_HALF_WIDTH: f32 = 5.0;
