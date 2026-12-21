//! The Finish ticket dialog. Finishing removes the ticket's worktrees and its folder, so the
//! dialog first shows what would be lost, finishes without force, and only discards uncommitted
//! work after a second, explicit confirmation.

use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, FinishResult, Problem, ProblemKind, Ticket};

use crate::theme::px;
use crate::{theme, ui};

pub enum FinishEvent {
    /// A finish ran (fully or partly): reload the workspace; `removed` = the folder is gone.
    Finished { ticket: Ticket, removed: bool },
}

enum Phase {
    /// Reading what a finish would lose.
    Checking,
    /// Showing the problems (possibly none) and waiting for "Finish".
    Ready,
    Finishing,
    /// `finish_ticket(force = false)` said no; nothing was removed.
    Refused(SharedString),
    /// The user asked to discard changes; waiting for the second confirmation.
    ConfirmDiscard,
    Done(FinishResult),
}

pub struct FinishDialog {
    ticket: Ticket,
    problems: Vec<Problem>,
    delete_merged: bool,
    phase: Phase,
}

impl EventEmitter<FinishEvent> for FinishDialog {}

impl FinishDialog {
    pub fn new(ticket: Ticket, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let this = FinishDialog { ticket, problems: Vec::new(), delete_merged: true, phase: Phase::Checking };
        this.check(None, window, cx);
        this
    }

    /// Reads the problems again; `then` is the phase to show afterwards (default: Ready).
    fn check(&self, then: Option<Phase>, window: &mut Window, cx: &mut Context<Self>) {
        let ticket = self.ticket.clone();
        cx.spawn_in(window, async move |this, cx| {
            let problems = cx.background_spawn(async move { api::check_before_finish(&ticket) }).await;
            this.update(cx, |this, cx| {
                this.problems = problems;
                this.phase = then.unwrap_or(Phase::Ready);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Runs the finish. `force` discards uncommitted work and is only ever passed from the
    /// second confirmation ([`Phase::ConfirmDiscard`]); the main folder is never finished.
    fn finish(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.ticket.is_main {
            self.phase = Phase::Refused("The main folder can not be finished.".into());
            cx.notify();
            return;
        }
        if force && !matches!(self.phase, Phase::ConfirmDiscard) {
            return;
        }
        if !force && !matches!(self.phase, Phase::Ready) {
            return;
        }
        self.phase = Phase::Finishing;
        cx.notify();
        let ticket = self.ticket.clone();
        let delete_merged = self.delete_merged;
        cx.spawn_in(window, async move |this, cx| {
            let job_ticket = ticket.clone();
            let result = cx.background_spawn(async move { api::finish_ticket(&job_ticket, force, delete_merged) }).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(result) => {
                    cx.emit(FinishEvent::Finished { ticket, removed: result.removed });
                    this.phase = Phase::Done(result);
                    cx.notify();
                }
                Err(message) => {
                    // Nothing was removed. Read the state again so the reasons shown are current.
                    this.check(Some(Phase::Refused(message.into())), window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn problem_rows(&self) -> impl IntoElement {
        div().flex().flex_col().gap(px(6.)).children(self.problems.iter().map(|problem| {
            // amber: work that is lost or stops the finish (ignored files are deleted with it)
            let blocking = matches!(problem.kind, ProblemKind::Uncommitted | ProblemKind::Error | ProblemKind::Ignored);
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .child(div().mt(px(5.)).child(ui::dot(if blocking { theme::amber_text() } else { theme::muted() })))
                .when(!problem.repo.is_empty(), |row| {
                    row.child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(problem.repo.clone()))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(if blocking { theme::amber_text() } else { theme::text_soft() })
                        .child(problem.message.clone()),
                )
        }))
    }

    fn uncommitted(&self) -> Vec<&Problem> {
        self.problems.iter().filter(|p| matches!(p.kind, ProblemKind::Uncommitted | ProblemKind::Ignored)).collect()
    }
}

impl Render for FinishDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let mono = cx.theme().mono_font_family.clone();
        let name = self.ticket.name.clone();
        let soft = |text: String| div().text_color(theme::text_soft()).child(text);
        let cancel = |label: &'static str| {
            ui::button("finish-cancel", label, ui::ButtonKind::Secondary, false).on_click(|_, window, cx| window.close_dialog(cx))
        };
        let buttons = || div().flex().justify_end().gap(px(8.)).pt(px(4.));
        let body = div().flex().flex_col().gap(px(12.));

        match &self.phase {
            Phase::Checking => body.child(soft(format!("Checking {name} for work that is not committed or pushed…"))).child(buttons().child(cancel("Cancel"))),
            Phase::Ready => body
                .child(soft(format!(
                    "Removes the worktrees of {name} and its folder. The clones in main are not touched."
                )))
                .map(|body| {
                    if self.problems.is_empty() {
                        body.child(div().flex().items_center().gap(px(8.)).child(ui::dot(theme::green())).child("Everything is committed and pushed."))
                    } else {
                        body.child(self.problem_rows())
                    }
                })
                .child(
                    ui::checkbox("finish-delete-merged", self.delete_merged, accent, div().child("Also delete the branch where it is fully merged"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.delete_merged = !this.delete_merged;
                            cx.notify();
                        })),
                )
                .child(
                    buttons().child(cancel("Cancel")).child(
                        ui::button("finish-confirm", "Finish", ui::ButtonKind::Primary(accent), false)
                            .on_click(cx.listener(|this, _, window, cx| this.finish(false, window, cx))),
                    ),
                ),
            Phase::Finishing => body.child(soft(format!("Finishing {name}…"))),
            Phase::Refused(message) => body
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Not finished. Nothing was removed."))
                .child(div().text_color(theme::amber_text()).child(message.clone()))
                .child(
                    buttons()
                        .child(
                            ui::button("finish-discard", "Discard changes and finish…", ui::ButtonKind::Danger, false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.phase = Phase::ConfirmDiscard;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(cancel("Keep worktree")),
                ),
            Phase::ConfirmDiscard => {
                let lost = self.uncommitted();
                body.child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::red_text()).child(format!(
                    "Discard the uncommitted changes in {name}?"
                )))
                .child(soft(
                    "They are deleted for good: there is no undo and they are not in git. Commits already made stay on the branch in main."
                        .to_string(),
                ))
                .when(!lost.is_empty(), |body| {
                    body.child(div().flex().flex_col().gap(px(4.)).children(lost.iter().map(|problem| {
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(problem.repo.clone()))
                            .child(div().text_color(theme::amber_text()).child(problem.message.clone()))
                    })))
                })
                .child(
                    buttons()
                        .child(
                            ui::button("finish-discard-confirm", "Yes, discard and finish", ui::ButtonKind::Danger, false)
                                .on_click(cx.listener(|this, _, window, cx| this.finish(true, window, cx))),
                        )
                        .child(cancel("Keep worktree")),
                )
            }
            Phase::Done(result) => body
                .child(div().font_weight(FontWeight::SEMIBOLD).child(if result.removed {
                    format!("{name} is finished.")
                } else {
                    format!("{name} is partly finished: its folder is still there.")
                }))
                .when(!result.kept.is_empty(), |body| {
                    body.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .text_color(theme::amber_text())
                            .children(result.kept.iter().map(|line| div().child(line.clone()))),
                    )
                })
                .child(
                    div()
                        .id("finish-log")
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .max_h(px(200.))
                        .overflow_y_scroll()
                        .p(px(8.))
                        .rounded(theme::radius())
                        .bg(theme::input_bg())
                        .font_family(mono)
                        .text_size(theme::font_small())
                        .text_color(theme::text_soft())
                        .children(result.messages.iter().map(|line| div().child(line.clone()))),
                )
                .child(buttons().child(
                    ui::button("finish-close", "Close", ui::ButtonKind::Primary(accent), false)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )),
        }
    }
}
