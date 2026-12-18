//! Every colour, size and duration the Claude panel uses that `theme.rs` does not hand out as a
//! function. They live here, in one place, so that the shell's theme can absorb them: each line
//! names the `theme.rs` constant it equals today, or says that there is none yet.

use std::time::Duration;

use gpui_kit::{rgb, Hsla, Pixels};
use crate::theme::px;

pub const INPUT_BG: u32 = 0x17181a; // theme::INPUT_BG
pub const INPUT_BORDER: u32 = 0x393b40; // theme::BORDER_INPUT
pub const POPOVER_BORDER: u32 = 0x43454a; // theme::BORDER_POPOVER
pub const CONTROL_BG: u32 = 0x393b40; // none yet: a button or hovered row on a raised surface
pub const CONTROL_PRESSED: u32 = 0x43454a; // none yet: the same while pressed
pub const HOVER: u32 = 0x26282c; // theme::HOVER
pub const PRESSED: u32 = 0x303236; // none yet: a ghost button or row on the panel while pressed
pub const TEXT_SOFT: u32 = 0xb4b8bf; // theme::TEXT_SOFT
pub const ON_ACCENT: u32 = 0x1a1305; // theme::ON_ACCENT
pub const AMBER_TEXT: u32 = 0xf0b95a; // theme::AMBER_TEXT (modified; a denied tool)
pub const GREEN_TEXT: u32 = 0x73bd79; // theme::GREEN_TEXT (added)
pub const ERROR_TEXT: u32 = 0xf08a8a; // close to theme::RED_TEXT (0xf08a80); not in the brief
pub const ERROR_BG: u32 = 0x3a2224; // none yet: error row background
pub const ERROR_BORDER: u32 = 0x6b3338; // none yet: error row border
/// The status dots on the session tabs (PhpStorm's tool window tab dots).
pub const STATUS_RUNNING: u32 = 0x3574f0; // none yet: PhpStorm's blue
pub const STATUS_DONE: u32 = 0x57a55a; // theme::GREEN
pub const STATUS_ATTENTION: u32 = 0xe2a53a; // theme::AMBER
pub const STATUS_ERROR: u32 = 0xd9695f; // theme::RED

pub fn ui_size() -> Pixels { px(13.) } // theme::font_size()
pub fn small_size() -> Pixels { px(12.) } // theme::font_small()
pub fn row_size() -> Pixels { px(26.) } // theme::tab_height(): session tabs and header buttons
pub fn control_size() -> Pixels { px(24.) } // none yet: buttons in the input box, attachment chips
/// A row of a run of tool calls, its top border included.
pub fn tool_row_height() -> Pixels { px(28.) }
/// How many of its latest calls a run shows while it goes on by itself.
pub const LIVE_TOOL_ROWS: usize = 6;
pub fn session_tab_max() -> Pixels { px(150.) }
/// How far a chevron at the side of the session tabs scrolls them.
pub fn tab_scroll_step() -> Pixels { px(120.) }
/// Below this width of the row under the input the pickers there drop their details; below
/// [`composer_narrow()`] effort and permissions show only their icon.
pub fn composer_roomy() -> Pixels { px(430.) }
pub fn composer_narrow() -> Pixels { px(330.) }

/// Hover and press colours (point 10 of round 2: 120 ms ease).
pub const HOVER_TIME: Duration = Duration::from_millis(120);
/// Popovers, new messages and tool rows fading and rising in; the tab underline sliding.
pub const ENTER_TIME: Duration = Duration::from_millis(160);
/// A run of tool calls folding open or shut, and its latest calls sliding up as more come in.
pub const FOLD_TIME: Duration = Duration::from_millis(200);
/// One beat of the "Claude is working" dots.
pub const PULSE_TIME: Duration = Duration::from_millis(1200);
/// One breath of the input's accent border while a turn runs.
pub const RING_TIME: Duration = Duration::from_millis(2400);
/// How far a popover rises while it fades in.
pub fn popover_rise() -> Pixels { px(6.) }
/// How far a new message or tool row rises while it fades in.
pub fn item_rise() -> Pixels { px(4.) }

pub fn hex(value: u32) -> Hsla {
    rgb(value).into()
}
