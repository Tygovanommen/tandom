//! The Finish ticket dialog. Finishing removes the ticket's worktrees and its folder, so the
//! dialog first shows what would be lost, finishes without force, and only discards uncommitted
//! work after a second, explicit confirmation.

use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, FinishPlan, FinishResult, Problem, ProblemKind, Ticket};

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
    /// The databases made for it, and the commands that run first.
    plan: FinishPlan,
    drop_databases: bool,
    phase: Phase,
}

impl EventEmitter<FinishEvent> for FinishDialog {}

impl FinishDialog {
    pub fn new(ticket: Ticket, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let this = FinishDialog { ticket, problems: Vec::new(), delete_merged: true, plan: FinishPlan::default(), drop_databases: true, phase: Phase::Checking };
        this.check(None, window, cx);
        this
    }

    /// Reads the problems again; `then` is the phase to show afterwards (default: Ready).
    fn check(&self, then: Option<Phase>, window: &mut Window, cx: &mut Context<Self>) {
        let ticket = self.ticket.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (problems, plan) = cx.background_spawn(async move { (api::check_before_finish(&ticket), api::finish_plan(&ticket)) }).await;
            this.update(cx, |this, cx| {
                this.problems = problems;
                this.plan = plan;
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
        let (delete_merged, drop_databases) = (self.delete_merged, self.drop_databases);
        cx.spawn_in(window, async move |this, cx| {
            let job_ticket = ticket.clone();
            let result = cx.background_spawn(async move { api::finish_ticket(&job_ticket, force, delete_merged, drop_databases) }).await;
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
        ui::rows_box(self.problems.iter().map(|problem| {
            // amber: work that is lost or stops the finish (ignored files are deleted with it)
            let blocking = matches!(problem.kind, ProblemKind::Uncommitted | ProblemKind::Error | ProblemKind::Ignored);
            ui::box_row()
                .child(ui::status(if blocking { ui::Status::NeedsYou } else { ui::Status::Idle }, px(14.)))
                .when(!problem.repo.is_empty(), |row| {
                    row.child(div().flex_none().font_weight(FontWeight::MEDIUM).child(problem.repo.clone()))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(!problem.repo.is_empty(), |text| text.text_right())
                        .text_color(if blocking { theme::amber_text() } else { theme::text_soft() })
                        .child(problem.message.clone()),
                )
                .into_any_element()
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
            ui::cancel_button("finish-cancel", label, false)
        };
        let buttons = || ui::dialog_footer(div());
        let body = ui::dialog_body();

        match &self.phase {
            Phase::Checking => body.child(ui::loading(format!("Checking {name} for work that is not committed or pushed…"))).child(buttons().child(cancel("Cancel"))),
            Phase::Ready => body
                .child(soft(format!(
                    "Removes the worktrees of {name} and its folder. Your clones in main stay as they are."
                )))
                .map(|body| {
                    if self.problems.is_empty() {
                        body.child(div().flex().items_center().gap(px(8.)).child(ui::status(ui::Status::Done, px(13.))).child("Everything is committed and pushed."))
                    } else {
                        body.child(self.problem_rows())
                    }
                })
                .child(
                    ui::checkbox("finish-delete-merged", self.delete_merged, "Also delete the branch where it is fully merged", div().child("Also delete the branch where it is fully merged"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.delete_merged = !this.delete_merged;
                            cx.notify();
                        })),
                )
                .when(!self.plan.databases.is_empty(), |body| {
                    let names: Vec<&str> = self.plan.databases.iter().map(|made| made.name.as_str()).collect();
                    let label = format!("Also delete {} {}", if names.len() == 1 { "its database" } else { "its databases" }, names.join(", "));
                    body.child(
                        ui::checkbox("finish-drop-databases", self.drop_databases, label.clone(), div().min_w_0().truncate().child(label)).on_click(cx.listener(|this, _, _, cx| {
                            this.drop_databases = !this.drop_databases;
                            cx.notify();
                        })),
                    )
                })
                .children(self.plan.teardowns.iter().enumerate().map(|(ix, (repo, command))| {
                    div()
                        .id(ui::eid("finish-teardown", ix))
                        .text_size(theme::font_small())
                        .text_color(theme::muted())
                        .child(format!("First runs in {repo}: {}", command.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join("; ")))
                }))
                .child(
                    buttons().child(cancel("Cancel")).child(
                        ui::button("finish-confirm", "Finish", ui::ButtonKind::Primary(accent), false)
                            .on_click(cx.listener(|this, _, window, cx| this.finish(false, window, cx))),
                    ),
                ),
            Phase::Finishing => body.child(ui::working_line(format!("Finishing {name}…"), theme::text_soft())),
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
