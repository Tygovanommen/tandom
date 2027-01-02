//! The colours, sizes and durations only the Claude panel uses. Everything the rest of the app
//! shares (text, borders, input background, status colours, font sizes) comes from `theme.rs`.

use std::time::Duration;

use gpui_kit::Pixels;

pub use crate::theme::hsla as hex;
use crate::theme::{px, tone, Tone, BORDER_INPUT, BORDER_POPOVER, SELECTED};

pub const CONTROL_BG: Tone = BORDER_INPUT; // a button or hovered row on a raised surface
pub const CONTROL_PRESSED: Tone = BORDER_POPOVER; // the same while pressed
pub const PRESSED: Tone = SELECTED; // a ghost button or row on the panel while pressed
pub const ERROR_BG: Tone = tone(0x3a2224, 0xfdeceb); // error row background
pub const ERROR_BORDER: Tone = tone(0x6b3338, 0xf0b9b4); // error row border

pub fn control_size() -> Pixels { px(26.) } // buttons in the input box, attachment chips
/// A row of a run of tool calls, its top border included.
pub fn tool_row_height() -> Pixels { px(28.) }
/// How many of its latest calls a run shows while it goes on by itself.
pub const LIVE_TOOL_ROWS: usize = 6;
pub fn session_tab_max() -> Pixels { px(180.) }
/// How far a chevron at the side of the session tabs scrolls them.
pub fn tab_scroll_step() -> Pixels { px(120.) }
/// Below this width of the row under the input the pickers there drop their details; below
/// [`composer_narrow()`] effort and permissions show only their icon.
pub fn composer_roomy() -> Pixels { px(430.) }
/// From this width how full the context is has its bar too, next to the percentage.
pub fn composer_metered() -> Pixels { px(390.) }
pub fn composer_narrow() -> Pixels { px(330.) }

/// Hover and press colours (point 10 of round 2: 120 ms ease).
pub const HOVER_TIME: Duration = Duration::from_millis(120);
/// Popovers, new messages and tool rows fading and rising in; the tab underline sliding.
pub const ENTER_TIME: Duration = Duration::from_millis(160);
/// A run of tool calls folding open or shut, and its latest calls sliding up as more come in.
pub const FOLD_TIME: Duration = Duration::from_millis(200);
/// How far a popover rises while it fades in.
pub fn popover_rise() -> Pixels { px(6.) }
/// How far a new message or tool row rises while it fades in.
pub fn item_rise() -> Pixels { px(4.) }
