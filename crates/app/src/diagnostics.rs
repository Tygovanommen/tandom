//! The log and crash report in the app (on top of `tandom_core::log`): a notification when the
//! last run crashed, and "Copy diagnostics" / "Report a problem" for Settings.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use crate::toast::{Countdown as _, LONG, SHORT};
use gpui_kit::*;
use tandom_core::log;

/// Where "Report a problem" goes.
pub const ISSUES_URL: &str = "https://github.com/Tygovanommen/tandom/issues/new";

#[cfg(target_os = "macos")]
const WHISPER: &str = tandom_whisper::WHISPER_CPP;
#[cfg(not(target_os = "macos"))]
const WHISPER: &str = "not in this build";

/// macOS writes its crash report a few seconds after the crash, which can be after the app was
/// opened again: it is looked for once more after this long.
const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_secs(10);

/// The id of the crash notification.
struct CrashNote;

/// Tells the user, once, that the last run ended in a crash, with a button that copies the
/// report. Call once the main window is open.
pub fn report_last_crash(cx: &mut App) {
    cx.spawn(async move |cx| {
        let look = || cx.background_spawn(async { log::take_crash_report() });
        if look().await.is_none() {
            cx.background_executor().timer(LOOK_AGAIN).await;
            if look().await.is_none() {
                return;
            }
        }
        cx.update(|cx| {
            let note = Notification::warning(
                "Copy the report into an issue on GitHub so it can be fixed. Settings → About has it too.",
            )
            .title("Tandom quit unexpectedly last time")
            .id::<CrashNote>()
            .action(|_, _, _| Button::new("crash-copy-report").primary().label("Copy report").cursor_pointer().on_click(|_, _, cx| copy(cx)))
            .closes_after(LONG);
            crate::updater::notify(note, cx);
        });
    })
    .detach();
}

/// Puts the diagnostics (version, system, tools, last crash, end of the log) on the clipboard.
pub fn copy(cx: &mut App) {
    let text = cx.background_spawn(async { log::diagnostics(WHISPER) });
    cx.spawn(async move |cx| {
        let text = text.await;
        cx.update(|cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            crate::updater::notify(Notification::success("Diagnostics copied. Paste them into the issue.").id::<CrashNote>().closes_after(SHORT), cx);
        });
    })
    .detach();
}

/// Opens a new GitHub issue.
pub fn open_issue(cx: &mut App) {
    cx.open_url(ISSUES_URL);
}
