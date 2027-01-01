//! Notification cards: small panels at the top right of the window that say what happened
//! while the user was looking elsewhere (Claude finished in another ticket, a push ended, git
//! refused something). A card is at most a title and two lines; clicking it goes to what it is
//! about (the Claude session, else the ticket). An error can carry one action button. Plain
//! cards hide after a few seconds, which do not count while the mouse is over the card or the window
//! is in the background; errors stay until closed. The window's notifications (`toast.rs`) come in
//! the same corner: the cards are below them.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::access::Explained as _;
use super::rail::small_badge;
use super::Shell;
use crate::theme::px;
use crate::file_tree::RepoRoot;
use crate::theme::{self, WorkspaceAccent};
use crate::toast::{shown_until, LONG, SHORT};
use crate::{assets, ui};

/// How often a card looks whether its time is over.
const CARD_TICK: Duration = Duration::from_millis(250);
/// More cards than this push out the oldest that would hide by itself.
const MAX_CARDS: usize = 3;
/// More cards than this push out the oldest, also when it waits for the user.
const MAX_STAYING: usize = 6;
/// Longer texts (git output) are cut. The card shows two lines; the rest is in its tooltip.
const MAX_BODY: usize = 600;
/// A body longer than this may not fit in the card's two lines, so it gets a tooltip.
const LONG_BODY: usize = 80;
fn card_width() -> Pixels { px(300.) }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tone {
    Info,
    Error,
}

/// What a card does besides going to its ticket.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum CardAction {
    /// Clicking the card shows this Claude session (the card's ticket is its folder).
    Session(u64),
    /// Clicking the card shows the Commit view of the card's ticket.
    Commit,
    /// A "Resolve…" button that opens the Conflicts dialog.
    Conflicts,
    /// An "Open" button for a web page (a pull request just made), shown in a browser tab of
    /// the card's ticket.
    #[allow(dead_code)] // for pages that are no pull request
    OpenUrl(String),
    /// An "Open" button for the tab of a pull request (its checkout and number); clicking the
    /// card does the same.
    Pull(RepoRoot, u64),
    /// A "Finish…" button: every pull request of the card's ticket is merged.
    Finish,
}

impl CardAction {
    /// The label of its button; `None` when only clicking the card does it.
    fn button(&self) -> Option<&'static str> {
        match self {
            CardAction::Conflicts => Some("Resolve…"),
            CardAction::OpenUrl(_) | CardAction::Pull(..) => Some("Open"),
            CardAction::Finish => Some("Finish…"),
            CardAction::Session(_) | CardAction::Commit => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Card {
    pub id: u64,
    /// The ticket folder the card is about; clicking the card goes there.
    pub dir: Option<PathBuf>,
    /// The workspace the card is about: its name and colour, for the badge.
    pub badge: Option<(SharedString, WorkspaceAccent)>,
    pub title: SharedString,
    pub body: SharedString,
    pub tone: Tone,
    pub action: Option<CardAction>,
    /// The text may take two lines (git's answer, the reason Claude is stuck); otherwise it is
    /// one line with an ellipsis.
    pub wrap: bool,
    /// Stays until closed (an error, Claude needs the user).
    pub sticky: bool,
}

/// Which card goes now that the last one was added, by whether each is sticky.
fn pushed_out(sticky: &[bool]) -> Option<usize> {
    let older = &sticky[..sticky.len().saturating_sub(1)];
    let passing = (sticky.len() > MAX_CARDS).then(|| older.iter().position(|sticky| !sticky)).flatten();
    passing.or((sticky.len() > MAX_STAYING).then_some(0))
}

/// Cuts a long text (git can be chatty) at a character boundary.
pub(super) fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max).collect();
    cut.push('…');
    cut
}

impl Shell {
    /// Shows a card. Errors stay until closed; everything else hides after
    /// [`SHORT`], or [`LONG`] with a button.
    /// `about` is the ticket folder the card is about: it gives the badge and where a click goes.
    pub(super) fn push_card(
        &mut self,
        about: Option<&Path>,
        title: impl Into<SharedString>,
        body: &str,
        tone: Tone,
        action: Option<CardAction>,
        cx: &mut Context<Self>,
    ) {
        let title = title.into();
        if tone == Tone::Error {
            // what the user saw, for a bug report (Settings → About → Copy diagnostics)
            tandom_core::log::error(&format!("{title}: {body}"));
        }
        self.add_card(about, title, body, tone, action, tone == Tone::Error, cx);
    }

    /// Shows a card that is not an error but stays until closed (Claude needs the user).
    pub(super) fn push_sticky_card(
        &mut self,
        about: Option<&Path>,
        title: impl Into<SharedString>,
        body: &str,
        action: Option<CardAction>,
        cx: &mut Context<Self>,
    ) {
        self.add_card(about, title.into(), body, Tone::Info, action, true, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn add_card(
        &mut self,
        about: Option<&Path>,
        title: SharedString,
        body: &str,
        tone: Tone,
        action: Option<CardAction>,
        sticky: bool,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_card;
        self.next_card += 1;
        let wrap = sticky || !matches!(action, Some(CardAction::Session(_)));
        let badge = about.and_then(|dir| self.badge_for(dir));
        let dir = about.map(Path::to_path_buf);
        let button = action.as_ref().is_some_and(|action| action.button().is_some());
        self.cards.push(Card { id, dir, badge, title, body: clip(body, MAX_BODY).into(), tone, action, wrap, sticky });
        let sticky_cards: Vec<bool> = self.cards.iter().map(|card| card.sticky).collect();
        if let Some(ix) = pushed_out(&sticky_cards) {
            self.cards.remove(ix);
        }
        if !sticky {
            // One timer per card, nothing is redrawn while it waits.
            cx.spawn(async move |this, cx| {
                let mut left = if button { LONG } else { SHORT };
                let mut last = Instant::now();
                while !left.is_zero() {
                    cx.background_executor().timer(CARD_TICK).await;
                    let took = last.elapsed();
                    last = Instant::now();
                    let Ok((there, hovered)) =
                        this.read_with(cx, |this, _| (this.cards.iter().any(|card| card.id == id), this.hovered_card == Some(id)))
                    else {
                        return;
                    };
                    if !there {
                        return;
                    }
                    // the card is not told when the mouse leaves the window from it
                    let paused = cx.update(|cx| {
                        let window = cx.try_global::<crate::MainShell>().map(|main| main.1);
                        window.and_then(|window| {
                            window.update(cx, |_, window, _| !window.is_window_active() || (hovered && window.is_window_hovered())).ok()
                        })
                    });
                    if paused != Some(true) {
                        left = left.saturating_sub(took);
                    }
                }
                this.update(cx, |this, cx| this.dismiss_card(id, cx)).ok();
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn dismiss_card(&mut self, id: u64, cx: &mut Context<Self>) {
        let before = self.cards.len();
        self.cards.retain(|card| card.id != id);
        if self.cards.len() != before {
            cx.notify();
        }
    }

    /// The badge of the workspace a ticket folder belongs to.
    pub(super) fn badge_for(&self, ticket_dir: &std::path::Path) -> Option<(SharedString, WorkspaceAccent)> {
        let (ws_ix, _) = self.find_ticket(ticket_dir)?;
        Some((self.workspaces[ws_ix].name.clone().into(), self.workspace_accent(ws_ix)))
    }

    /// The card was clicked: go to the Claude session or ticket it is about, and close it.
    fn open_card(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = self.cards.iter().find(|card| card.id == id).cloned() else {
            return;
        };
        self.dismiss_card(id, cx);
        let Some(dir) = card.dir.filter(|dir| self.find_ticket(dir).is_some() || self.is_chats(dir)) else {
            return;
        };
        match card.action {
            Some(CardAction::Session(session)) => self.show_claude_session(&dir, session, window, cx),
            Some(CardAction::Commit) => self.show_ticket_commit(&dir, window, cx),
            Some(CardAction::Pull(repo, number)) => self.show_pull_in(dir, repo, number, window, cx),
            _ if self.active.as_deref() != Some(dir.as_path()) => self.activate(dir, window, cx),
            _ => {}
        }
    }

    /// The button on a card (Resolve…, Open, Finish…).
    fn card_button(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = self.cards.iter().find(|card| card.id == id).cloned() else {
            return;
        };
        let Some(action) = card.action else {
            return;
        };
        self.dismiss_card(id, cx);
        match action {
            CardAction::Conflicts => self.open_conflicts(window, cx),
            CardAction::OpenUrl(url) => match card.dir.or_else(|| self.active.clone()) {
                Some(dir) => self.open_link(&dir, &url, window, cx),
                None => cx.open_url(&url),
            },
            CardAction::Pull(repo, number) => {
                if let Some(dir) = card.dir.or_else(|| self.active.clone()) {
                    self.show_pull_in(dir, repo, number, window, cx);
                }
            }
            CardAction::Finish => {
                if let Some(dir) = card.dir.filter(|dir| self.find_ticket(dir).is_some()) {
                    if self.active.as_deref() != Some(dir.as_path()) {
                        self.activate(dir, window, cx);
                    }
                    self.open_finish(window, cx);
                }
            }
            _ => {}
        }
    }

    pub(super) fn render_cards(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.cards.is_empty() {
            return None;
        }
        let cards = self.cards.iter().enumerate().map(|(ix, card)| {
            let id = card.id;
            let button = card.action.as_ref().and_then(CardAction::button);
            let tooltip = (card.wrap && card.body.chars().count() > LONG_BODY).then(|| card.body.clone());
            let surface = ui::popup()
                .id(ui::eid("card", ix))
            .role(Role::Alert)
            .aria_label(format!("{}. {}", card.title, card.body))
                .test_support()
                .flex_row()
                .items_start()
                .gap(px(10.))
                .w(card_width())
                .px(px(12.))
                .py(px(9.))
                .cursor_pointer()
                .when(card.tone == Tone::Error, |s| s.border_color(theme::red().opacity(0.7)))
                .on_click(cx.listener(move |this, _, window, cx| this.open_card(id, window, cx)))
                .on_hover(cx.listener(move |this, over: &bool, _, _| {
                    if *over {
                        this.hovered_card = Some(id);
                    } else if this.hovered_card == Some(id) {
                        this.hovered_card = None;
                    }
                }))
                .when_some(tooltip, |s, text| s.explain(text.clone()))
                .when_some(card.badge.clone(), |s, (name, accent)| s.child(small_badge(&name, accent)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(card.title.clone()))
                        .child(
                            div()
                                .text_size(theme::font_small())
                                .text_color(theme::text_soft())
                                // "workspace · ticket · session" is one line with an ellipsis; what
                                // git said takes at most two (all of it is in the tooltip).
                                .map(|body| if card.wrap { body.line_clamp(2).text_ellipsis() } else { body.truncate() })
                                .child(card.body.clone()),
                        )
                        .when_some(button, |col, label| {
                            col.child(
                                div().flex().mt(px(6.)).child(
                                    ui::small_button(ui::eid("card-action", ix), label).on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.card_button(id, window, cx)
                                        },
                                    )),
                                ),
                            )
                        }),
                )
                .child(
                    ui::fade_row(ui::eid("card-close", ix), theme::border_input()).aria_label("Dismiss")
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(18.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .child(ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.dismiss_card(id, cx)
                        })),
                );
            // The id is the card's own, so a card that moves up when another one closes does
            // not fade in again.
            ui::pop_in(ElementId::NamedInteger("card-pop".into(), id), div().child(surface))
        });
        let top = shown_until(window).unwrap_or_default().max(theme::title_bar_height()) + px(8.);
        Some(
            deferred(div().absolute().top(top).right(px(14.)).flex().flex_col().gap(px(8.)).children(cards))
                .with_priority(2),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{clip, pushed_out};

    #[test]
    fn cards_that_wait_for_the_user_are_pushed_out_last() {
        assert_eq!(pushed_out(&[false, false, false]), None);
        assert_eq!(pushed_out(&[false, false, false, false]), Some(0));
        assert_eq!(pushed_out(&[true, false, true, false]), Some(1));
        // never the new one itself
        assert_eq!(pushed_out(&[true, true, true, false]), None);
        assert_eq!(pushed_out(&[true; 6]), None);
        assert_eq!(pushed_out(&[true; 7]), Some(0));
    }

    #[test]
    fn clip_cuts_on_characters() {
        assert_eq!(clip("  short  ", 10), "short");
        assert_eq!(clip("ééééé", 3), "ééé…");
        assert_eq!(clip("abc", 3), "abc");
    }
}
