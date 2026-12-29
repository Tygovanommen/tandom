//! The web pages opened per workspace ([`tandom_core::browser_history`]), shared by all browser
//! tabs, and written a moment after a change.

use std::path::Path;
use std::time::Duration;

use gpui_kit::*;

use tandom_core::browser_history::{self, BrowserHistory};

const SAVE_DELAY: Duration = Duration::from_secs(1);

/// Set once the file is read; until then nothing is noted, or it would replace what is in it.
pub struct PageHistory {
    pub pages: BrowserHistory,
    /// The write that waits, when something changed.
    save: Option<Task<()>>,
}

impl Global for PageHistory {}

pub fn start(pages: BrowserHistory, cx: &mut App) {
    cx.set_global(PageHistory { pages, save: None });
}

/// Notes a visit; see [`BrowserHistory::visit`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // the browser panel is macOS only
pub fn visit(root: &Path, worktree: &Path, url: &str, title: &str, cx: &mut App) {
    change(cx, |pages| pages.visit(root, worktree, url, title));
}

/// Changes the history when `run` says it did.
pub fn change(cx: &mut App, run: impl FnOnce(&mut BrowserHistory) -> bool) {
    // looked at first: taking it for a change tells every tab that it did
    let Some(mut pages) = cx.try_global::<PageHistory>().map(|history| history.pages.clone()) else {
        return;
    };
    if !run(&mut pages) {
        return;
    }
    let save = cx.spawn(async move |cx| {
        cx.background_executor().timer(SAVE_DELAY).await;
        let pages = cx.update(|cx| {
            let history = cx.global_mut::<PageHistory>();
            // it is being written from here on; dropping this task must not stop it halfway
            if let Some(task) = history.save.take() {
                task.detach();
            }
            history.pages.clone()
        });
        cx.background_spawn(async move { write(&pages) }).await;
    });
    cx.set_global(PageHistory { pages, save: Some(save) });
}

/// Writes what still waits: the app is about to be gone. Blocks.
pub fn save_now(cx: &mut App) {
    if cx.try_global::<PageHistory>().is_some_and(|history| history.save.is_some()) {
        let history = cx.global_mut::<PageHistory>();
        history.save = None;
        write(&history.pages);
    }
}

fn write(pages: &BrowserHistory) {
    if let Err(message) = browser_history::save(pages) {
        tandom_core::log::error(&format!("saving the browser history: {message}"));
    }
}
