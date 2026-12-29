//! Updates in the app, on top of `tandom_core::update`.
//!
//! An installed Tandom looks for a newer release a little after it starts, then every hour and
//! when the user comes back to a window that did not look for that long (the "Check for updates"
//! setting), and on request (menu, Settings). A newer version is told in a notification in the
//! window, once per version, which stays until the user answers or closes it:
//!
//! 1. "Tandom 0.2.0 is available" with **Update**: downloads it in the background (on macOS
//!    the app is taken out of the disk image), puts it in place of the installed app, quits and
//!    starts the new version, all from that one click.
//! 2. "Tandom 0.2.0 is ready" with **Restart**, only when it could not restart right away: files
//!    have unsaved changes, or an agent or a command in a terminal is at work (it asks first) and
//!    the user chose Later.
//!
//! A build that can not replace itself (`cargo run`), or a release without a file for this
//! system, offers **Download** instead, which opens the release's page. So does a failed
//! download or install.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use crate::toast::{working, Countdown as _, LONG, SHORT};
use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use tandom_core::update::{self, Release};

/// The first automatic check, after the start has settled.
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(20);
/// Between automatic checks.
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// How often is looked whether it is time for one: a timer of an hour stands still while the
/// computer sleeps.
const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);

/// The id of the update notification: a newer one replaces it.
struct UpdateNote;

struct Updater {
    /// The "Check for updates" setting.
    enabled: bool,
    /// When the last check started. The wall clock: it goes on while the computer sleeps.
    checked: Option<SystemTime>,
    /// Checking or downloading.
    busy: bool,
    /// The version being downloaded.
    downloading: Option<String>,
    /// The version the user was told about, so the automatic check does not repeat it.
    offered: Option<String>,
    /// Downloaded and unpacked: what to install.
    ready: Option<(Release, PathBuf)>,
    /// Being put in place of the installed app; Tandom quits when that is done.
    installing: bool,
    /// Installed: start this once the app has quit.
    relaunch: Option<PathBuf>,
}

impl Global for Updater {}

/// Sets up the updater: removes what an earlier update left and starts the automatic checks
/// (off until [`set_enabled`]). Call once at start.
pub fn init(cx: &mut App) {
    cx.set_global(Updater { enabled: false, checked: None, busy: false, downloading: None, offered: None, ready: None, installing: false, relaunch: None });
    cx.background_spawn(async { update::cleanup() }).detach();
    cx.on_app_quit(|cx| {
        if let Some(app) = cx.try_global::<Updater>().and_then(|u| u.relaunch.clone()) {
            if let Err(error) = update::relaunch_after_exit(&app) {
                tandom_core::log::error(&error);
            }
        }
        async {}
    })
    .detach();
    // A build that is not installed can not update itself; it only checks on request.
    if update::installed_path().is_none() {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(FIRST_CHECK_AFTER).await;
        loop {
            cx.update(|cx| {
                if cx.try_global::<Updater>().is_some_and(|u| u.enabled && is_due(u.checked, SystemTime::now())) {
                    check(false, cx);
                }
            });
            cx.background_executor().timer(LOOK_EVERY).await;
        }
    })
    .detach();
}

/// Whether an automatic check is due when the last one was at `checked`. A clock that was set back
/// counts as due.
fn is_due(checked: Option<SystemTime>, now: SystemTime) -> bool {
    checked.is_none_or(|at| now.duration_since(at).map_or(true, |ago| ago >= CHECK_EVERY))
}

/// The user came back to the window: checks when the last check is too long ago. Not before the
/// first one, which waits until the start has settled.
pub fn window_activated(cx: &mut App) {
    let due = cx.try_global::<Updater>().is_some_and(|u| u.enabled && u.checked.is_some() && is_due(u.checked, SystemTime::now()));
    if due && update::installed_path().is_some() {
        check(false, cx);
    }
}

/// The "Check for updates" setting changed (or was loaded).
pub fn set_enabled(enabled: bool, cx: &mut App) {
    if cx.has_global::<Updater>() {
        cx.global_mut::<Updater>().enabled = enabled;
    }
}

/// "Check for updates…": like the automatic check, but also says when there is nothing new or
/// the check failed.
pub fn check_now(cx: &mut App) {
    check(true, cx);
}

fn check(manual: bool, cx: &mut App) {
    let Some(updater) = cx.try_global::<Updater>() else {
        return;
    };
    // Its notification is on screen, and the app is about to quit.
    if updater.installing {
        return;
    }
    if let Some((release, _)) = updater.ready.clone() {
        if manual {
            notify_ready(&release, None, cx);
        }
        return;
    }
    if updater.busy {
        if manual {
            match updater.downloading.clone() {
                Some(version) => notify_downloading(&version, cx),
                None => notify(Notification::info("Tandom is already checking for an update.").id::<UpdateNote>().closes_after(SHORT), cx),
            }
        }
        return;
    }
    let updater = cx.global_mut::<Updater>();
    updater.busy = true;
    updater.checked = Some(SystemTime::now());
    if manual {
        notify(working("Checking for updates…").id::<UpdateNote>(), cx);
    }
    let checked = cx.background_spawn(async { update::check() });
    cx.spawn(async move |cx| {
        let result = checked.await;
        cx.update(|cx| {
            cx.global_mut::<Updater>().busy = false;
            match result {
                Ok(Some(release)) => {
                    let updater = cx.global_mut::<Updater>();
                    let told = updater.offered.as_deref() == Some(release.version.as_str());
                    if manual || !told {
                        updater.offered = Some(release.version.clone());
                        notify_available(release, cx);
                    }
                }
                Ok(None) if manual => notify(
                    Notification::success(format!("Tandom {} is the latest version.", update::CURRENT)).id::<UpdateNote>().closes_after(SHORT),
                    cx,
                ),
                Err(error) if manual => notify(Notification::error(error).title("Could not check for updates").id::<UpdateNote>().closes_after(LONG), cx),
                Err(error) => tandom_core::log::warn(&format!("update check: {error}")),
                Ok(None) => {}
            }
        });
    })
    .detach();
}

/// "Tandom x is available", with Update (or Download when it can not install itself).
fn notify_available(release: Release, cx: &mut App) {
    let installable = release.asset.is_some() && update::installed_path().is_some();
    let title = format!("Tandom {} is available", release.version);
    let note = if installable {
        Notification::info(format!("You have {}. Update downloads it and restarts Tandom.", update::CURRENT))
            .action(move |_, _, _| {
                let release = release.clone();
                Button::new("update-install").primary().label("Update").cursor_pointer().on_click(move |_, _, cx| download(release.clone(), cx))
            })
    } else {
        Notification::info(format!("You have {}. Download opens the release page.", update::CURRENT)).action(download_button(release.page))
    };
    notify(note.title(title).id::<UpdateNote>().stays(), cx);
}

fn download(release: Release, cx: &mut App) {
    let updater = cx.global_mut::<Updater>();
    if updater.busy {
        return;
    }
    updater.busy = true;
    updater.downloading = Some(release.version.clone());
    notify_downloading(&release.version, cx);
    let downloaded = cx.background_spawn({
        let release = release.clone();
        async move { update::download(&release) }
    });
    cx.spawn(async move |cx| {
        let result = downloaded.await;
        cx.update(|cx| {
            let updater = cx.global_mut::<Updater>();
            updater.busy = false;
            updater.downloading = None;
            match result {
                Ok(prepared) => {
                    updater.ready = Some((release.clone(), prepared));
                    // Stays when the restart has to wait; otherwise "Installing…" replaces it.
                    notify_ready(&release, None, cx);
                    restart(cx);
                }
                Err(error) => failed("The update could not be downloaded", error, release.page, cx),
            }
        });
    })
    .detach();
}

/// "Downloading Tandom x…", until the download is ready or failed.
fn notify_downloading(version: &str, cx: &mut App) {
    notify(working(format!("Downloading Tandom {version}…")).id::<UpdateNote>(), cx);
}

/// "Tandom x is ready", with Restart. `warning` replaces the usual text.
fn notify_ready(release: &Release, warning: Option<String>, cx: &mut App) {
    let title = format!("Tandom {} is ready", release.version);
    let note = match warning {
        Some(text) => Notification::warning(text),
        None => Notification::success("Restart Tandom to finish the update."),
    };
    let note = note
        .title(title)
        .id::<UpdateNote>()
        .action(|_, _, _| Button::new("update-restart").primary().label("Restart").cursor_pointer().on_click(|_, _, cx| restart(cx)))
        .stays();
    notify(note, cx);
}

/// After the download, and the Restart button: restarts, after asking when that stops something.
fn restart(cx: &mut App) {
    let running = main_shell(cx).map(|shell| shell.read(cx).running_work(cx)).unwrap_or_default();
    if running.is_empty() || has_unsaved_files(cx) {
        install_and_restart(cx);
        return;
    }
    // Deferred, as in [`notify`].
    cx.defer(move |cx| {
        let Some(window) = cx.try_global::<crate::MainShell>().map(|main| main.1) else {
            return;
        };
        let _ = window.update(cx, |_, window, cx| {
            crate::ui::confirm("Restart while work is running?", crate::shell::stops_text("Restarting", &running), "restart-cancel")
                .cancel_label("Later")
                .action("restart-stop", "Stop and restart", crate::ui::ButtonKind::Danger, |_, cx| install_and_restart(cx))
                .open(window, cx);
            window.refresh();
        });
    });
}

/// Installs the downloaded version, quits and starts it. Says so meanwhile: it can take a few
/// seconds, and a second install must not start over the first one.
fn install_and_restart(cx: &mut App) {
    let Some((release, prepared)) = cx.try_global::<Updater>().and_then(|u| u.ready.clone()) else {
        return;
    };
    if has_unsaved_files(cx) {
        let text = "Save or close the files with unsaved changes first, then restart.".to_string();
        notify_ready(&release, Some(text), cx);
        return;
    }
    let updater = cx.global_mut::<Updater>();
    updater.ready = None;
    updater.installing = true;
    notify(working(format!("Installing Tandom {}… It restarts by itself.", release.version)).id::<UpdateNote>(), cx);
    let installed = cx.background_spawn(async move { update::install(&prepared) });
    cx.spawn(async move |cx| {
        let result = installed.await;
        cx.update(|cx| match result {
            Ok(app) => {
                cx.global_mut::<Updater>().relaunch = Some(app);
                cx.quit();
            }
            Err(error) => {
                cx.global_mut::<Updater>().installing = false;
                failed("The update could not be installed", error, release.page, cx);
            }
        });
    })
    .detach();
}

fn failed(title: &str, error: String, page: String, cx: &mut App) {
    let note = Notification::error(error).title(title.to_string()).id::<UpdateNote>();
    let note = if page.is_empty() { note } else { note.action(download_button(page)) };
    notify(note.closes_after(LONG), cx);
}

/// A button that opens the release's page and closes its notification.
fn download_button(page: String) -> impl Fn(&mut Notification, &mut Window, &mut Context<Notification>) -> Button + 'static {
    move |_, _, cx| {
        let page = page.clone();
        Button::new("update-download").primary().label("Download").cursor_pointer().on_click(cx.listener(move |note, _, window, cx| {
            cx.open_url(&page);
            note.dismiss(window, cx);
        }))
    }
}

fn has_unsaved_files(cx: &App) -> bool {
    main_shell(cx).is_some_and(|shell| shell.read(cx).has_unsaved_files(cx))
}

fn main_shell(cx: &App) -> Option<Entity<crate::shell::Shell>> {
    cx.try_global::<crate::MainShell>().and_then(|main| main.0.upgrade())
}

/// Shows `note` in the main window. Deferred: a button in a notification runs while its window
/// is being updated.
pub(crate) fn notify(note: Notification, cx: &mut App) {
    cx.defer(move |cx| {
        let Some(window) = cx.try_global::<crate::MainShell>().map(|main| main.1) else {
            return;
        };
        let _ = window.update(cx, |_, window, cx| {
            window.push_notification(note, cx);
            // A window in the background does not draw until something changes in it.
            window.refresh();
        });
    });
}

#[cfg(test)]
mod tests {
    use super::{is_due, CHECK_EVERY};
    use std::time::{Duration, SystemTime};

    #[test]
    fn a_check_is_due_after_an_hour() {
        let at = SystemTime::now();
        assert!(is_due(None, at));
        assert!(!is_due(Some(at), at + CHECK_EVERY - Duration::from_secs(1)));
        assert!(is_due(Some(at), at + CHECK_EVERY));
        // the clock was set back
        assert!(is_due(Some(at), at - Duration::from_secs(60)));
    }
}
