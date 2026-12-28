//! The Checks tab (`checks_view.rs`) in the shell: opening it, looking at the page in the
//! ticket's browser tab for it, and putting its results on the ticket's pull requests.

use std::path::Path;
use std::time::Duration;

use gpui_kit::*;
use tandom_core::api::{self, PullAction};
use tandom_core::checks;

use super::cards::Tone;
use super::Shell;
use crate::checks_view::{self, ChecksEvent, ChecksView, PageShot};
use crate::editor_pane::{EditorPane, TabIcon};
use crate::{assets, theme, ui};

/// A browser tab that comes to the front needs a moment to draw.
const DRAW: Duration = Duration::from_millis(500);
/// A page that is still loading is waited for this long.
const LOAD: Duration = Duration::from_secs(10);

impl Shell {
    pub(super) fn open_checks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let (Some((_, workspace)), Some(dir)) = (self.active_workspace(), self.active.clone()) else {
            return;
        };
        let (workspace, repos) = (workspace.clone(), self.active_repos());
        let Some(editor) = self.active_view().map(|view| view.editor.clone()) else {
            return;
        };
        if self.state.agentic_mode {
            self.agentic_review = true;
        }
        if editor.update(cx, |editor, cx| editor.activate_view(checks_view::KEY, window, cx)) {
            cx.notify();
            return;
        }
        let view = cx.new(|cx| ChecksView::new(workspace, repos, window, cx));
        cx.subscribe_in(&view, window, move |this, view, event: &ChecksEvent, window, cx| match event {
            ChecksEvent::CheckPage => this.check_page(&dir, view, window, cx),
            ChecksEvent::AddToClaude(captures) => this.add_to_claude(&dir, captures.clone(), window, cx),
            ChecksEvent::AddToPulls => this.checks_to_pulls(&dir, view, window, cx),
        })
        .detach();
        let focus = view.read(cx).focus_handle();
        editor.update(cx, |editor, cx| {
            editor.open_view(checks_view::KEY, TabIcon::Glyph(assets::ICON_CHECKS), view, |_, _| "Checks".into(), Some(focus), window, cx)
        });
        cx.notify();
    }

    /// The files of ticket `dir` may be different: its results can be about older ones.
    pub(super) fn recheck(&self, dir: &Path, cx: &mut Context<Self>) {
        if let Some(checks) = self.views.get(dir).and_then(|view| view.editor.read(cx).view::<ChecksView>(checks_view::KEY)) {
            checks.update(cx, |checks, cx| checks.files_changed(cx));
        }
    }

    /// The same for the active ticket on every git poll, only while its Checks tab is in front.
    pub(super) fn recheck_shown(&self, cx: &mut Context<Self>) {
        let editor = self.active.as_ref().and_then(|dir| self.views.get(dir)).map(|view| view.editor.read(cx));
        let shown = editor.filter(|editor| editor.shows_view(checks_view::KEY)).and_then(|editor| editor.view::<ChecksView>(checks_view::KEY));
        if let Some(checks) = shown {
            checks.update(cx, |checks, cx| {
                if !checks.looking() {
                    checks.files_changed(cx);
                }
            });
        }
    }

    fn check_page(&mut self, dir: &Path, checks: &Entity<ChecksView>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.views.get(dir).map(|view| view.editor.clone()) else {
            return;
        };
        checks.update(cx, |checks, cx| checks.page_checking(cx));
        let checks = checks.clone();
        cx.spawn_in(window, async move |_, cx| {
            let result = look_at_page(&editor, cx).await;
            checks.update(cx, |checks, cx| checks.page_checked(result, cx));
        })
        .detach();
    }

    /// Asks, then comments each repo's results on its open pull request.
    fn checks_to_pulls(&mut self, dir: &Path, checks: &Entity<ChecksView>, window: &mut Window, cx: &mut Context<Self>) {
        let (runs, page) = checks.read(cx).results();
        let pulls = self.find_ticket(dir).map(|(_, ticket)| self.ticket_pulls(ticket)).unwrap_or_default();
        // a repo without a test run still gets the page, when that is all there is
        let targets: Vec<_> = self
            .active_repos()
            .into_iter()
            .filter_map(|repo| {
                let (_, pull) = pulls.iter().find(|(name, pull)| *name == repo.name && pull.is_open())?;
                let own: Vec<_> = runs.iter().filter(|(of, _)| of.name == repo.name).map(|(of, run)| (of.name.clone(), run.clone())).collect();
                (!own.is_empty() || page.is_some()).then(|| (repo, pull.number, pull.reference(), own))
            })
            .collect();
        if targets.is_empty() {
            self.push_card(Some(dir), "Checks", "None of the repos with a result has an open pull request.", Tone::Info, None, cx);
            return;
        }
        let names: Vec<String> = targets.iter().map(|(repo, _, reference, _)| format!("{} {reference}", repo.name)).collect();
        let text = format!(
            "Adds a comment to {} with which tests ran, how they ended and what the page was like. Their output and the screenshot are not posted.",
            names.join(" and ")
        );
        let (shell, dir) = (cx.entity().downgrade(), dir.to_path_buf());
        ui::confirm("Add the checks to the pull request?", text, "checks-cancel")
            .action("checks-post", "Add comment", ui::ButtonKind::Primary(theme::active_accent(cx).color()), move |window, cx| {
                let (targets, page, dir) = (targets.clone(), page.clone(), dir.clone());
                shell
                    .update(cx, |_, cx| {
                        cx.spawn_in(window, async move |this, cx| {
                            let results = cx
                                .background_spawn(async move {
                                    targets
                                        .into_iter()
                                        .map(|(repo, number, reference, own)| {
                                            let text = checks::report(&own, page.as_ref(), &checks::tested_commit(&repo.dir));
                                            let posted = api::pull_details(&repo.dir, number)
                                                .and_then(|of| api::pull_act(&repo.dir, &of, &PullAction::Comment(text)));
                                            (format!("{} {reference}", repo.name), posted)
                                        })
                                        .collect::<Vec<_>>()
                                })
                                .await;
                            this.update(cx, |this, cx| {
                                let mut added = Vec::new();
                                for (name, posted) in results {
                                    match posted {
                                        Ok(_) => added.push(name),
                                        Err(message) => this.push_card(Some(&dir), format!("Checks · {name}"), &message, Tone::Error, None, cx),
                                    }
                                }
                                if !added.is_empty() {
                                    this.push_card(Some(&dir), "Checks", &format!("Added to {}.", added.join(" and ")), Tone::Info, None, cx);
                                    this.reload_pull_tabs(&dir, cx);
                                }
                            })
                            .ok();
                        })
                        .detach();
                    })
                    .ok();
            })
            .open(window, cx);
    }
}

/// The page in the browser tab on screen, else in the last one: that tab comes to the front to be
/// drawn, and the Checks tab after it.
#[cfg(target_os = "macos")]
async fn look_at_page(editor: &Entity<EditorPane>, cx: &mut AsyncWindowContext) -> Result<PageShot, String> {
    let gone = |_| "Tandom's window is closed.".to_string();
    // a tab without a page yet has nothing to look at
    let tab = editor.read_with(cx, |editor, cx| editor.browser_tabs().into_iter().rfind(|(_, browser, _)| browser.read(cx).url(cx).is_some()));
    let Some((number, browser, _)) = tab else {
        return Err("Open the page in a browser tab first.".into());
    };
    cx.update(|window, cx| editor.update(cx, |editor, cx| editor.show_browser_tab(number, window, cx))).map_err(gone)?;
    // a tab from the last run that nobody looked at yet, in a worktree that is not on screen
    browser.update(cx, |browser, cx| browser.load_waiting(cx));
    let timer = cx.background_executor().clone();
    timer.timer(DRAW).await;
    let mut waited = Duration::ZERO;
    while waited < LOAD && browser.read_with(cx, |browser, _| browser.loading_now()) {
        timer.timer(DRAW).await;
        waited += DRAW;
    }
    let check = browser.read_with(cx, |browser, cx| browser.page_check(cx)).await;
    let mut picture = None;
    for _ in 0..2 {
        let taken = browser.read_with(cx, |browser, _| browser.screenshot()).await.ok().flatten();
        let blank = taken.as_ref().is_none_or(|(_, data)| crate::browser_panel::is_flat_png(data));
        picture = taken.or(picture);
        if !blank {
            break;
        }
        // one flat colour: most likely it had not drawn yet
        timer.timer(DRAW * 2).await;
    }
    cx.update(|window, cx| editor.update(cx, |editor, cx| editor.show_view(checks_view::KEY, false, window, cx))).map_err(gone)?;
    Ok(PageShot { check, picture })
}

#[cfg(not(target_os = "macos"))]
async fn look_at_page(_: &Entity<EditorPane>, _: &mut AsyncWindowContext) -> Result<PageShot, String> {
    Err("The in-app browser is macOS only.".into())
}
