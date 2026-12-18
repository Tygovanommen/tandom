//! Claude's questions (its `AskUserQuestion` tool, [`ClaudeEvent::Questions`]): a card above the
//! input that walks through them one at a time, as PhpStorm's Claude plugin does. Each question
//! shows Claude's options (one pick, or any number for a multi-select question) and a last row
//! to answer in your own words. Back and Next move between them; the last one sends the answers.
//! Skip tells Claude the user did not answer. The number keys pick an option and Enter moves on
//! while the card has focus. There is no time limit: the CLI waits as long as it takes.
//!
//! The tool row of the call says "Waiting for you" meanwhile, and shows the answers afterwards.
//!
//! [`ClaudeEvent::Questions`]: tandom_core::api::ClaudeEvent::Questions

use gpui_kit::component::{
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    v_flex, Icon, IconName, Sizable as _,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use serde_json::Value;
use tandom_core::api::{Provider, Question};

use super::tokens::*;
use super::{motion, on_raised, tip, ClaudePanel, Item};
use crate::theme::{self, px};

/// The questions Claude is waiting on, kept on the session until they are answered.
pub(super) struct Asking {
    request_id: String,
    /// The tool's raw input, sent back with the answers.
    input: Value,
    questions: Vec<Question>,
    /// The question shown.
    page: usize,
    /// Per question: the options picked, in the order of the options.
    picks: Vec<Vec<usize>>,
    /// Per question: the own-words row is chosen.
    own: Vec<bool>,
    /// Per question: the own words.
    texts: Vec<Entity<TextareaState>>,
    /// Folded down to its header, to read the conversation behind it.
    folded: bool,
    focus: FocusHandle,
    _events: Vec<Subscription>,
}

impl Asking {
    pub(super) fn new(
        key: u64,
        request_id: String,
        questions: Vec<Question>,
        input: Value,
        window: &mut Window,
        cx: &mut Context<ClaudePanel>,
    ) -> Self {
        let mut texts = Vec::with_capacity(questions.len());
        let mut events = Vec::with_capacity(questions.len());
        for _ in &questions {
            let text = cx.new(|cx| {
                TextareaState::new(window, cx).placeholder("Type your answer").auto_grow(1, 6).submit_on_enter(true)
            });
            events.push(cx.subscribe_in(&text, window, move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.question_next(key, window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }));
            texts.push(text);
        }
        Asking {
            request_id,
            input,
            picks: vec![Vec::new(); questions.len()],
            own: vec![false; questions.len()],
            questions,
            page: 0,
            texts,
            folded: false,
            focus: cx.focus_handle(),
            _events: events,
        }
    }

    /// The answer to question `ix` as it stands; `None` while it has none.
    fn answer(&self, ix: usize, cx: &App) -> Option<String> {
        let text = self.texts[ix].read(cx).value();
        answer(&self.questions[ix], &self.picks[ix], self.own[ix].then_some(text.as_ref()))
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }
}

/// The answer Claude gets for `question`: the labels of the picked options, then the own words
/// (`own`, when that row is chosen), joined with ", ". For a one-pick question the own words
/// stand alone. `None` when there is nothing to send yet.
pub fn answer(question: &Question, picks: &[usize], own: Option<&str>) -> Option<String> {
    let own = own.map(str::trim).filter(|text| !text.is_empty());
    let mut parts: Vec<&str> = picks.iter().filter_map(|&ix| question.options.get(ix)).map(|o| o.label.as_str()).collect();
    match own {
        Some(own) if question.multi_select => parts.push(own),
        Some(own) => parts = vec![own],
        None => {}
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// Picks option `ix`: a multi-select question toggles it, a one-pick question takes only it
/// (and leaves the own-words row).
pub fn pick(picks: &mut Vec<usize>, own: &mut bool, ix: usize, multi: bool) {
    if !multi {
        *picks = vec![ix];
        *own = false;
    } else if let Some(at) = picks.iter().position(|&p| p == ix) {
        picks.remove(at);
    } else {
        picks.push(ix);
        picks.sort_unstable();
    }
}

/// Chooses the own-words row: a multi-select question toggles it next to the picks, a one-pick
/// question takes it instead of them.
pub fn pick_own(picks: &mut Vec<usize>, own: &mut bool, multi: bool) {
    if multi {
        *own = !*own;
    } else {
        picks.clear();
        *own = true;
    }
}

/// What the tool row says once answered: each answer after its short label.
pub fn summary(answers: &[(&Question, String)]) -> String {
    answers
        .iter()
        .map(|(question, answer)| match question.header.as_str() {
            "" => answer.clone(),
            header => format!("{header}: {answer}"),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

impl ClaudePanel {
    fn asking_mut(&mut self, key: u64) -> Option<&mut Asking> {
        self.session_mut(key).and_then(|session| session.asking.as_mut())
    }

    fn question_pick(&mut self, key: u64, ix: usize, cx: &mut Context<Self>) {
        let Some(asking) = self.asking_mut(key) else {
            return;
        };
        let page = asking.page;
        if ix < asking.questions[page].options.len() {
            pick(&mut asking.picks[page], &mut asking.own[page], ix, asking.questions[page].multi_select);
            cx.notify();
        }
    }

    fn question_own(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(asking) = self.asking_mut(key) else {
            return;
        };
        let page = asking.page;
        pick_own(&mut asking.picks[page], &mut asking.own[page], asking.questions[page].multi_select);
        if asking.own[page] {
            asking.texts[page].update(cx, |text, cx| text.focus(window, cx));
        } else {
            asking.focus(window, cx);
        }
        cx.notify();
    }

    fn question_back(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(asking) = self.asking_mut(key) else {
            return;
        };
        asking.page = asking.page.saturating_sub(1);
        asking.focus(window, cx);
        cx.notify();
    }

    /// Next, or on the last question, Send. Does nothing while the shown question has no answer.
    fn question_next(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(asking) = self.asking_mut(key) else {
            return;
        };
        if asking.answer(asking.page, cx).is_none() {
            return;
        }
        if asking.page + 1 < asking.questions.len() {
            asking.page += 1;
            asking.focus(window, cx);
            cx.notify();
        } else {
            self.answer_questions(key, true, window, cx);
        }
    }

    /// Sends the answers (`send`), or tells Claude the user did not answer. The questions' tool
    /// row shows the answers, or "skipped".
    fn answer_questions(&mut self, key: u64, send: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let Some(asking) = session.asking.take() else {
            return;
        };
        let answers: Option<Vec<(String, String)>> = send.then(|| {
            (0..asking.questions.len())
                .filter_map(|ix| asking.answer(ix, cx).map(|answer| (asking.questions[ix].question.clone(), answer)))
                .collect()
        });
        if let Some(claude) = &session.claude {
            claude.answer_questions(&asking.request_id, &asking.input, answers.as_deref());
        }
        let shown = match &answers {
            Some(answers) => summary(
                &asking
                    .questions
                    .iter()
                    .filter_map(|q| answers.iter().find(|(text, _)| *text == q.question).map(|(_, a)| (q, a.clone())))
                    .collect::<Vec<_>>(),
            ),
            None => String::new(),
        };
        for item in session.items.iter_mut().rev() {
            if let Item::Tools(group) = item {
                if let Some(row) = group.rows.iter_mut().rev().find(|row| row.asking) {
                    row.asking = false;
                    row.declined = !send;
                    if send {
                        row.line.detail = shown;
                    }
                    break;
                }
            }
        }
        session.input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// The card of the shown session's questions, if Claude is waiting on any.
    pub(super) fn render_questions(&mut self, accent: Hsla, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.sessions.get(self.active)?;
        let asking = session.asking.as_ref()?;
        let key = session.key;
        let provider: Provider = session.info.provider;
        let page = asking.page.min(asking.questions.len() - 1);
        let question = &asking.questions[page];
        let count = asking.questions.len();
        let answered = asking.answer(page, cx).is_some();
        let last = page + 1 == count;
        let typing = asking.texts[page].read(cx).focus_handle(cx).is_focused(window);

        // -- the header: who asks, where we are, fold
        let fold_id = format!("claude-ask-fold-{key}");
        let fold = on_raised(
            h_flex().id(SharedString::from(fold_id.clone())).size(px(22.)).justify_center().rounded(px(5.)).cursor_pointer(),
            &fold_id,
            window,
            cx,
        )
        .child(Icon::new(if asking.folded { IconName::ChevronUp } else { IconName::ChevronDown }).xsmall())
        .tooltip(tip(if asking.folded { "Show the question" } else { "Fold away to read the conversation" }))
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(asking) = this.asking_mut(key) {
                asking.folded = !asking.folded;
                cx.notify();
            }
        }));
        let dot = div().flex_none().size(px(6.)).rounded_full().bg(hex(AMBER_TEXT));
        let header = h_flex()
            .gap_2()
            .min_w_0()
            .child(motion::pulse(dot, SharedString::from(format!("claude-ask-dot-{key}")), 0., cx))
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{} needs your answer", provider.name())),
            )
            .when(asking.folded, |row| {
                row.child(div().flex_1().min_w_0().truncate().text_color(theme::muted()).child(question.question.clone()))
            })
            .when(!asking.folded, |row| row.child(div().flex_1()))
            .when(count > 1, |row| {
                row.child(div().flex_none().text_size(small_size()).text_color(theme::muted()).child(format!("{} of {count}", page + 1)))
            })
            .child(fold);
        let header = h_flex()
            .id(SharedString::from(format!("claude-ask-header-{key}")))
            .when(asking.folded, |row| {
                row.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(asking) = this.asking_mut(key) {
                        asking.folded = false;
                        cx.notify();
                    }
                }))
            })
            .child(header.flex_1());

        let mut card = v_flex()
            .id(SharedString::from(format!("claude-ask-{key}")))
            .track_focus(&asking.focus)
            .flex_none()
            .mx_2()
            .mb_2()
            .p(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(hex(AMBER_TEXT).opacity(0.55))
            .bg(theme::raised())
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let pressed = event.keystroke.key.as_str();
                // typing the own words: the text field has the keys
                if typing && pressed != "escape" {
                    return;
                }
                match pressed {
                    "enter" => this.question_next(key, window, cx),
                    "escape" if typing => {
                        if let Some(asking) = this.asking_mut(key) {
                            asking.focus(window, cx);
                        }
                    }
                    digit if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() && digit != "0" => {
                        let ix = (digit.as_bytes()[0] - b'1') as usize;
                        let own_row = this.asking_mut(key).map(|a| a.questions[a.page].options.len());
                        if own_row == Some(ix) {
                            this.question_own(key, window, cx);
                        } else {
                            this.question_pick(key, ix, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(header);
        if asking.folded {
            return Some(motion::enter(card, SharedString::from(format!("claude-ask-card-{key}")), item_rise(), cx));
        }

        // -- the question
        card = card.child(
            v_flex()
                .gap(px(4.))
                .when(!question.header.is_empty(), |col| {
                    col.child(
                        div()
                            .flex_none()
                            .self_start()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(accent.opacity(0.16))
                            .text_color(accent)
                            .text_size(small_size())
                            .child(question.header.clone()),
                    )
                })
                .child(div().font_weight(FontWeight::MEDIUM).child(question.question.clone()))
                .when(question.multi_select, |col| {
                    col.child(div().text_size(small_size()).text_color(theme::muted()).child("Pick as many as you like"))
                }),
        );

        // -- the options, then the own-words row
        let multi = question.multi_select;
        let marker = move |on: bool| {
            let shape = div().flex_none().size(px(14.)).mt(px(2.)).border_1().flex().items_center().justify_center();
            let shape = if multi { shape.rounded(px(3.)) } else { shape.rounded_full() };
            if on {
                shape.border_color(accent).bg(accent).child(if multi {
                    Icon::new(IconName::Check).xsmall().text_color(hex(ON_ACCENT)).into_any_element()
                } else {
                    div().size(px(6.)).rounded_full().bg(hex(ON_ACCENT)).into_any_element()
                })
            } else {
                shape.border_color(hex(POPOVER_BORDER))
            }
        };
        let row = |id: String, number: usize, on: bool, label: SharedString, description: Option<SharedString>, window: &mut Window, cx: &mut App| {
            let base = h_flex()
                .id(SharedString::from(id.clone()))
                .items_start()
                .gap(px(8.))
                .px(px(8.))
                .py(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(if on { accent.opacity(0.7) } else { gpui_kit::transparent_black() })
                .cursor_pointer();
            let base = if on { base.bg(accent.opacity(0.10)) } else { on_raised(base, &id, window, cx) };
            base.child(marker(on))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().child(label))
                        .children(description.map(|d| div().text_size(small_size()).text_color(theme::muted()).child(d))),
                )
                .when(number <= 9, |row| {
                    row.child(div().flex_none().text_size(small_size()).text_color(theme::muted()).child(number.to_string()))
                })
        };
        let picks = &asking.picks[page];
        let mut options = v_flex().gap(px(2.));
        for (ix, option) in question.options.iter().enumerate() {
            let description = Some(option.description.clone()).filter(|d| !d.is_empty()).map(SharedString::from);
            let element = row(format!("claude-ask-option-{key}-{page}-{ix}"), ix + 1, picks.contains(&ix), option.label.clone().into(), description, window, cx)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.question_pick(key, ix, cx);
                    if let Some(asking) = this.asking_mut(key) {
                        asking.focus(window, cx);
                    }
                }));
            options = options.child(element);
        }
        let own = asking.own[page];
        let own_row = row(
            format!("claude-ask-own-{key}-{page}"),
            question.options.len() + 1,
            own,
            "Something else".into(),
            Some("Answer in your own words".into()),
            window,
            cx,
        )
        .on_click(cx.listener(move |this, _, window, cx| this.question_own(key, window, cx)));
        options = options.child(own_row);
        card = card.child(options);
        if own {
            card = card.child(
                div()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(hex(INPUT_BORDER))
                    .bg(hex(INPUT_BG))
                    .child(Textarea::new(&asking.texts[page]).appearance(false).bordered(false)),
            );
        }

        // -- Skip, Back, Next / Send
        let skip_id = format!("claude-ask-skip-{key}");
        let skip = on_raised(
            h_flex().id(SharedString::from(skip_id.clone())).h(control_size()).px_2().rounded(px(5.)).cursor_pointer(),
            &skip_id,
            window,
            cx,
        )
        .text_color(theme::muted())
        .child("Skip")
        .tooltip(tip(format!("Don't answer: {} goes on without it", provider.name())))
        .on_click(cx.listener(move |this, _, window, cx| this.answer_questions(key, false, window, cx)));
        let back = (page > 0).then(|| {
            crate::ui::small_button(SharedString::from(format!("claude-ask-back-{key}")), "Back")
                .on_click(cx.listener(move |this, _, window, cx| this.question_back(key, window, cx)))
        });
        let next_id = format!("claude-ask-next-{key}");
        let next = h_flex()
            .id(SharedString::from(next_id.clone()))
            .h(control_size())
            .px_3()
            .rounded(px(5.))
            .text_color(hex(ON_ACCENT))
            .font_weight(FontWeight::SEMIBOLD)
            .child(match () {
                _ if !last => "Next",
                _ if count > 1 => "Send answers",
                _ => "Send answer",
            });
        let next = if answered {
            let lit = |by: f32| Hsla { l: (accent.l + by).clamp(0., 1.), ..accent };
            motion::interactive(next.cursor_pointer(), &next_id, accent, lit(0.06), lit(-0.05), window, cx)
                .on_click(cx.listener(move |this, _, window, cx| this.question_next(key, window, cx)))
                .into_any_element()
        } else {
            next.bg(accent).opacity(0.45).tooltip(tip("Pick an answer first")).into_any_element()
        };
        card = card.child(
            h_flex()
                .gap(px(6.))
                .text_size(small_size())
                .child(skip)
                .child(div().flex_1())
                .children(back)
                .child(next),
        );
        Some(motion::enter(card, SharedString::from(format!("claude-ask-card-{key}")), item_rise(), cx))
    }
}

#[cfg(test)]
mod tests {
    use tandom_core::api::{Question, QuestionOption};

    use super::{answer, pick, pick_own, summary};

    fn question(multi: bool) -> Question {
        Question {
            question: "Which pets?".into(),
            header: "Pets".into(),
            options: ["Cats", "Dogs", "Fish"]
                .into_iter()
                .map(|label| QuestionOption { label: label.into(), description: String::new() })
                .collect(),
            multi_select: multi,
        }
    }

    #[test]
    fn one_pick_takes_the_last_choice() {
        let q = question(false);
        let (mut picks, mut own) = (Vec::new(), false);
        assert_eq!(answer(&q, &picks, None), None);
        pick(&mut picks, &mut own, 0, false);
        pick(&mut picks, &mut own, 2, false);
        assert_eq!(answer(&q, &picks, None).as_deref(), Some("Fish"));
        pick_own(&mut picks, &mut own, false);
        assert!(own && picks.is_empty());
        assert_eq!(answer(&q, &picks, Some("  ")), None, "blank own words are no answer");
        assert_eq!(answer(&q, &picks, Some(" A parrot ")).as_deref(), Some("A parrot"));
        pick(&mut picks, &mut own, 1, false);
        assert!(!own);
    }

    #[test]
    fn many_picks_join_in_option_order_with_the_own_words_last() {
        let q = question(true);
        let (mut picks, mut own) = (Vec::new(), false);
        pick(&mut picks, &mut own, 2, true);
        pick(&mut picks, &mut own, 0, true);
        pick_own(&mut picks, &mut own, true);
        assert_eq!(answer(&q, &picks, own.then_some("Parrot")).as_deref(), Some("Cats, Fish, Parrot"));
        pick(&mut picks, &mut own, 0, true);
        pick_own(&mut picks, &mut own, true);
        assert_eq!(answer(&q, &picks, own.then_some("Parrot")).as_deref(), Some("Fish"));
    }

    #[test]
    fn the_summary_names_each_answer() {
        let pets = question(true);
        let plain = Question { header: String::new(), ..question(false) };
        assert_eq!(summary(&[(&pets, "Cats".into()), (&plain, "Yes".into())]), "Pets: Cats · Yes");
    }
}
