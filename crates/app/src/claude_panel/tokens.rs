//! The colours, sizes and durations only the Claude panel uses. Everything the rest of the app
//! shares (text, borders, input background, status colours, font sizes) comes from `theme.rs`.

use std::time::Duration;

use gpui_kit::{rgb, Hsla, Pixels};
use crate::theme::px;

pub const CONTROL_BG: u32 = 0x393b40; // a button or hovered row on a raised surface (the value of theme::BORDER_INPUT)
pub const CONTROL_PRESSED: u32 = 0x43454a; // the same while pressed (the value of theme::BORDER_POPOVER)
pub const PRESSED: u32 = 0x303236; // a ghost button or row on the panel while pressed
pub const ERROR_BG: u32 = 0x3a2224; // error row background
pub const ERROR_BORDER: u32 = 0x6b3338; // error row border
/// The running dot on the session tabs (PhpStorm's tool window tab dots); done, attention and
/// error use `theme::GREEN`, `theme::AMBER` and `theme::RED`.
pub const STATUS_RUNNING: u32 = 0x3574f0; // PhpStorm's blue

pub fn control_size() -> Pixels { px(24.) } // buttons in the input box, attachment chips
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
