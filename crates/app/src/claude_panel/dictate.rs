//! Dictating a prompt (`dictation.rs` listens): the microphone button next to Send, and what takes the place of the row under the
//! input while the user talks. What is heard goes into the input at the cursor: dimmed while it may still change, then for good. When
//! the user stops, Claude repairs the text; the words it changed are underlined, and what was really said stays one click away.
//! While the microphone is on everything about it is red, also the tab of its session and, when that is not in view, a pill in the
//! title bar (`shell/title_bar.rs`).

use std::ops::Range;

use gpui_kit::component::input::TextDecoration;
use gpui_kit::component::plot::shape::{Arc as Ring, ArcData};
use tandom_core::commit_message::WritingTask;
use tandom_core::dictation as texts;

use super::*;
use crate::access::Explained as _;
use crate::dictation::{Dictation, DictationEvent, Model, PRIVACY_SETTINGS};

/// How often the level is drawn.
const TICK: Duration = Duration::from_millis(80);
/// How much of the sound the waveform shows, in ticks.
const WAVE: usize = 64;
/// The microphone does not stay on for someone who walked away.
const FORGOTTEN: Duration = Duration::from_secs(90);
/// How long the microphone may give nothing at all before the user is told.
const SILENT: Duration = Duration::from_secs(4);
/// The level that counts as sound: a microphone that is off, or the wrong one, stays under it.
const SOUND: f32 = 0.1;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    /// The microphone is not on yet.
    Starting,
    Listening,
    /// The user stopped; the last words are being written down.
    Writing,
    /// Claude repairs the text. The input can be used.
    Cleaning,
}

/// The recording of one session's input.
struct Now {
    session: u64,
    id: u64,
    phase: Phase,
    microphone: SharedString,
    began: Option<Instant>,
    /// When something was last heard.
    heard: Instant,
    /// Since when this microphone is on, until it gave any sound.
    silent: Option<Instant>,
    pieces: Vec<String>,
    /// Where the dictated text is in the input.
    at: Range<usize>,
    /// Where the words being said are in the input, behind that: they may still change.
    draft: Range<usize>,
    /// We put a space behind it, for the text that was there.
    spaced: bool,
    /// The input after we last wrote in it; when it is another, the user typed.
    value: String,
    edited: bool,
    wave: Vec<f32>,
}

/// Why dictating in a session stopped.
struct Problem {
    session: u64,
    why: SharedString,
    /// macOS does not let Tandom use the microphone.
    refused: bool,
}

/// The recording that runs, for the shell.
pub struct Talking {
    pub session: u64,
    pub title: String,
    pub seconds: u64,
}

/// Text that Claude repaired, and what was said: one of them is in the input.
struct Repaired {
    session: u64,
    at: usize,
    said: String,
    repaired: String,
    shows_repaired: bool,
    value: String,
}

#[derive(Default)]
pub(super) struct Dictate {
    now: Option<Now>,
    repaired: Option<Repaired>,
    /// The card that offers to download the model is shown.
    setup: bool,
    problem: Option<Problem>,
    service: Option<(Entity<Dictation>, [Subscription; 3])>,
    _tick: Option<Task<()>>,
    /// Replaced, and so dropped, when its answer is not wanted any more.
    _repair: Option<Task<()>>,
}

impl ClaudePanel {
    fn dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<Dictation> {
        if let Some((service, _)) = &self.dictate.service {
            return service.clone();
        }
        let service = Dictation::shared(cx);
        let events = cx.subscribe_in(&service, window, |this, _, event, window, cx| this.dictation_event(event, window, cx));
        let changes = cx.observe(&service, |_, _, cx| cx.notify());
        // the panel goes with its worktree: nobody is left to turn the microphone off
        let gone = cx.on_release(|this, cx| {
            if let (Some(now), Some((service, _))) = (this.dictate.now.take(), &this.dictate.service) {
                service.clone().update(cx, |service, cx| service.cancel(now.id, cx));
            }
        });
        self.dictate.service = Some((service.clone(), [events, changes, gone]));
        service
    }

    /// The microphone button or its key: start, or stop when it runs in this session. One that runs in another session ends there.
    pub fn toggle_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = self.dictate.now.as_ref().filter(|now| now.phase != Phase::Cleaning).map(|now| now.session) {
            if self.active_session_key() == Some(session) {
                return self.finish_dictation(cx);
            }
            self.settle_dictation(cx);
        }
        self.dictate.problem = None;
        let service = self.dictation(window, cx);
        if service.read(cx).model != Model::Here {
            self.dictate.setup = !self.dictate.setup;
            cx.notify();
            return;
        }
        let Some(session) = self.sessions.get(self.active) else { return };
        let (key, input) = (session.key, session.input.clone());
        input.update(cx, |input, cx| input.focus(window, cx));
        let (value, cursor) = (input.read(cx).value().to_string(), input.read(cx).cursor());
        (self.dictate.setup, self.dictate.repaired, self.dictate._repair) = (false, None, None);
        input.update(cx, |input, cx| {
            input.set_decorations(Vec::new(), cx);
            // one step for undo, however often the words change; `end_writing` closes it
            input.begin_undo_group();
        });
        let settings = self.settings.dictation.clone();
        let id = service.update(cx, |service, cx| service.start(&settings, cx));
        self.dictate.now = Some(Now {
            session: key,
            id,
            phase: Phase::Starting,
            microphone: "".into(),
            began: None,
            heard: Instant::now(),
            silent: None,
            pieces: Vec::new(),
            at: cursor..cursor,
            draft: cursor..cursor,
            spaced: false,
            value,
            edited: false,
            wave: Vec::new(),
        });
        self.dictate._tick = Some(cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            if !this.update_in(cx, |this, _, cx| this.dictation_tick(cx)).unwrap_or(false) {
                return;
            }
        }));
        cx.notify();
    }

    /// Draws the level; false once nobody talks any more.
    fn dictation_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((service, _)) = &self.dictate.service else { return false };
        let level = service.read(cx).level();
        let Some(now) = &mut self.dictate.now else { return false };
        if now.phase == Phase::Cleaning {
            return false;
        }
        // its session was closed
        if !self.sessions.iter().any(|session| session.key == now.session) {
            self.cancel_dictation(cx);
            return false;
        }
        if now.phase == Phase::Listening {
            if level > SOUND {
                now.silent = None;
            }
            now.wave.push(level);
            if now.wave.len() > WAVE {
                now.wave.remove(0);
            }
            if now.heard.elapsed() > FORGOTTEN {
                self.finish_dictation(cx);
            }
        }
        cx.notify();
        true
    }

    /// The user is done talking.
    pub fn finish_dictation(&mut self, cx: &mut Context<Self>) {
        let Some(now) = self.dictate.now.as_mut().filter(|now| matches!(now.phase, Phase::Starting | Phase::Listening)) else { return };
        now.phase = Phase::Writing;
        let id = now.id;
        if let Some((service, _)) = &self.dictate.service {
            service.clone().update(cx, |service, cx| service.finish(id, cx));
        }
        cx.notify();
    }

    /// Whether Enter in session `key`'s input is about its recording: it ends that, and the text is not sent yet.
    pub(super) fn enter_ends_dictation(&mut self, key: u64, cx: &mut Context<Self>) -> bool {
        let Some(phase) = self.dictate.now.as_ref().filter(|now| now.session == key).map(|now| now.phase) else {
            self.dictate.repaired = None;
            return false;
        };
        if phase == Phase::Cleaning {
            // sent as it was said
            (self.dictate.now, self.dictate._repair) = (None, None);
            return false;
        }
        self.finish_dictation(cx);
        true
    }

    /// Throws the recording away, with the text it wrote so far. False when there is none.
    pub(super) fn drop_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.dictate.now.as_ref().is_none_or(|now| now.phase == Phase::Cleaning) {
            return false;
        }
        let Some(mut now) = self.cancel_dictation(cx) else { return false };
        if let Some(input) = self.input_of(now.session) {
            now.follow(&input, cx);
            // next to what the user typed only the words that were not finished go
            let gone = if now.edited { now.draft.clone() } else { now.at.start..now.draft.end.max(now.at.end) + usize::from(now.spaced) };
            write(&input, gone, "", window, cx);
            end_writing(&input, cx);
        }
        true
    }

    /// Ends the recording at once and leaves the text as it is, for one that starts in another session.
    fn settle_dictation(&mut self, cx: &mut Context<Self>) {
        let Some(now) = self.cancel_dictation(cx) else { return };
        if let Some(input) = self.input_of(now.session) {
            end_writing(&input, cx);
        }
    }

    /// The recording that runs, if any.
    pub fn talking(&self) -> Option<Talking> {
        let now = self.dictate.now.as_ref().filter(|now| matches!(now.phase, Phase::Starting | Phase::Listening))?;
        let session = self.sessions.iter().find(|session| session.key == now.session)?;
        Some(Talking { session: now.session, title: tab_title(&session.info).to_string(), seconds: now.seconds() })
    }

    /// Whether the microphone is on for session `key`.
    pub(super) fn hears(&self, key: u64) -> bool {
        self.dictate.now.as_ref().is_some_and(|now| now.session == key && now.phase == Phase::Listening)
    }

    fn cancel_dictation(&mut self, cx: &mut Context<Self>) -> Option<Now> {
        let now = self.dictate.now.take()?;
        if let Some((service, _)) = &self.dictate.service {
            service.clone().update(cx, |service, cx| service.cancel(now.id, cx));
        }
        cx.notify();
        Some(now)
    }

    fn input_of(&self, key: u64) -> Option<Entity<TextareaState>> {
        self.sessions.iter().find(|session| session.key == key).map(|session| session.input.clone())
    }

    fn dictation_event(&mut self, event: &DictationEvent, window: &mut Window, cx: &mut Context<Self>) {
        let of = match event {
            DictationEvent::Installed => return cx.notify(),
            DictationEvent::Listening { id, .. }
            | DictationEvent::Draft { id, .. }
            | DictationEvent::Text { id, .. }
            | DictationEvent::Done { id }
            | DictationEvent::Failed { id, .. } => *id,
        };
        let Some(now) = self.dictate.now.as_mut().filter(|now| now.id == of && now.phase != Phase::Cleaning) else { return };
        match event {
            DictationEvent::Listening { microphone, .. } => {
                now.microphone = microphone.clone().into();
                now.began.get_or_insert_with(Instant::now);
                now.heard = Instant::now();
                // also when the user took another one
                now.silent = Some(Instant::now());
                if now.phase == Phase::Starting {
                    now.phase = Phase::Listening;
                }
            }
            DictationEvent::Draft { text, .. } => {
                now.heard = Instant::now();
                self.hear(text, false, window, cx);
            }
            DictationEvent::Text { text, .. } => {
                if !text.is_empty() {
                    now.heard = Instant::now();
                }
                self.hear(text, true, window, cx);
            }
            DictationEvent::Done { .. } => self.dictated(window, cx),
            DictationEvent::Failed { why, refused, .. } => {
                // what was written stays
                let session = now.session;
                self.dictate.now = None;
                if let Some(input) = self.input_of(session) {
                    end_writing(&input, cx);
                }
                self.dictate.problem = Some(Problem { session, why: why.clone().into(), refused: *refused });
            }
            DictationEvent::Installed => {}
        }
        cx.notify();
    }

    /// Writes what was heard in the input, in the place of the last draft: the next draft, or the text that `stays`.
    fn hear(&mut self, text: &str, stays: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.dictate.now.as_ref().and_then(|now| self.input_of(now.session)) else { return };
        let Some(now) = &mut self.dictate.now else { return };
        now.follow(&input, cx);
        let (value, cursor, old) = (input.read(cx).value().to_string(), input.read(cx).cursor(), now.draft.clone());
        let space = !text.is_empty() && value[..old.start].chars().next_back().is_some_and(|last| !last.is_whitespace());
        let added = if space { format!(" {text}") } else { text.to_string() };
        let new = old.start..old.start + added.len();
        if !text.is_empty() && value[old.end..].chars().next().is_some_and(char::is_alphanumeric) {
            write(&input, old.end..old.end, " ", window, cx);
            now.spaced = true;
        }
        if value[old.clone()] != added {
            write(&input, old.clone(), &added, window, cx);
            // the cursor goes along with the text, unless the user put it somewhere else
            let back = match cursor {
                cursor if cursor < old.start => Some(cursor),
                cursor if cursor > old.end => Some(cursor - old.len() + added.len()),
                _ => None,
            };
            if let Some(back) = back {
                input.update(cx, |input, cx| input.set_selected_range(back..back, cx));
            }
        }
        now.value = input.read(cx).value().to_string();
        if !stays {
            now.draft = new.clone();
        } else {
            if !text.is_empty() {
                now.keep(new.clone(), space, text);
            }
            now.draft = new.end..new.end;
        }
        let dimmed = HighlightStyle { color: Some(theme::muted()), ..Default::default() };
        let marks = if stays || new.is_empty() { Vec::new() } else { vec![TextDecoration::new(new, dimmed)] };
        input.update(cx, |input, cx| input.set_decorations(marks, cx));
    }

    /// All of it is in the input. Claude may repair it.
    fn dictated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.dictate.now.as_ref().and_then(|now| self.input_of(now.session)) else {
            self.dictate.now = None;
            return;
        };
        let Some(now) = &mut self.dictate.now else { return };
        now.follow(&input, cx);
        // another recording began before the last words were certain: they stay as they are
        let draft = now.value[now.draft.clone()].to_string();
        if !draft.trim().is_empty() {
            now.keep(now.draft.clone(), draft.starts_with(' '), draft.trim());
        }
        end_writing(&input, cx);
        // stopped before the microphone was on
        if now.began.is_none() {
            self.dictate.now = None;
            return;
        }
        if now.pieces.is_empty() {
            let text = match now.microphone.is_empty() {
                true => "Nothing was heard.".to_string(),
                false => format!("Nothing was heard. Is {} the right microphone?", now.microphone),
            };
            self.dictate.problem = Some(Problem { session: now.session, why: text.into(), refused: false });
            self.dictate.now = None;
            return;
        }
        if now.edited || !self.settings.dictation.clean_up || !texts::worth_cleaning(&now.pieces) {
            self.dictate.now = None;
            return;
        }
        now.phase = Phase::Cleaning;
        let (pieces, settings, claude) = (now.pieces.clone(), self.settings.dictation.clone(), self.settings.writer(WritingTask::Dictation));
        let repaired = cx.background_spawn(async move { texts::clean_up(&pieces, &settings, &claude) });
        self.dictate._repair = Some(cx.spawn_in(window, async move |this, cx| {
            let repaired = repaired.await;
            this.update_in(cx, |this, window, cx| this.put_repaired(repaired, window, cx)).ok();
        }));
    }

    fn put_repaired(&mut self, repaired: Result<String, String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(now) = self.dictate.now.take() else { return };
        cx.notify();
        let Some(input) = self.input_of(now.session) else { return };
        let value = input.read(cx).value().to_string();
        // the user went on with it: it is theirs now
        if value != now.value {
            return;
        }
        match repaired {
            Ok(repaired) => {
                let said = value[now.at.clone()].to_string();
                if repaired == said {
                    return;
                }
                let at = now.at.start;
                write(&input, now.at, &repaired, window, cx);
                let value = input.read(cx).value().to_string();
                let text = Repaired { session: now.session, at, said, repaired, shows_repaired: true, value };
                text.mark(&input, cx);
                self.dictate.repaired = Some(text);
            }
            Err(why) => {
                tandom_core::log::warn(&format!("dictation: {why}"));
                let why = format!("Not cleaned up, this is what was heard. {why}").into();
                self.dictate.problem = Some(Problem { session: now.session, why, refused: false });
            }
        }
    }

    /// Between what Claude made of it and what was said.
    fn swap_repaired(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.dictate.repaired.as_ref().and_then(|text| self.input_of(text.session)) else { return };
        let Some(text) = &mut self.dictate.repaired else { return };
        let (old, new) = if text.shows_repaired { (&text.repaired, &text.said) } else { (&text.said, &text.repaired) };
        write(&input, text.at..text.at + old.len(), new, window, cx);
        text.shows_repaired = !text.shows_repaired;
        text.value = input.read(cx).value().to_string();
        text.mark(&input, cx);
        cx.notify();
    }

    /// Does not wait for Claude: the text stays as it was said.
    fn keep_as_said(&mut self, cx: &mut Context<Self>) {
        if self.dictate.now.take_if(|now| now.phase == Phase::Cleaning).is_some() {
            self.dictate._repair = None;
            cx.notify();
        }
    }

    /// The input of session `key` changed: what was offered about its old text goes.
    pub(super) fn dictation_typed(&mut self, key: u64, cx: &mut Context<Self>) {
        self.dictate.problem.take_if(|problem| problem.session == key);
        let Some(input) = self.input_of(key) else { return };
        let value = input.read(cx).value().to_string();
        if self.dictate.repaired.take_if(|text| text.session == key && text.value != value).is_some() {
            input.update(cx, |input, cx| input.set_decorations(Vec::new(), cx));
        }
    }

    fn pick_microphone(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if let Some((service, _)) = &self.dictate.service {
            service.clone().update(cx, |service, cx| service.switch_microphone(name.clone(), cx));
        }
        cx.emit(ClaudePanelEvent::Microphone(name));
    }

    // -- drawing -------------------------------------------------------------------------------

    /// The microphone next to Send. While the speech model comes in, with its card hidden, a ring around it says how far that is.
    pub(super) fn render_dictate_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let setup = self.dictate.setup;
        let downloading = self.dictate.service.as_ref().filter(|_| !setup).and_then(|(service, _)| match service.read(cx).model {
            Model::Downloading(part) => Some(part),
            _ => None,
        });
        let about = match (downloading, dictate_key(cx)) {
            (Some(part), _) => format!("Downloading the speech model: {:.0}%", part * 100.),
            (_, Some(key)) => format!("Dictate ({key})"),
            _ => "Dictate".to_string(),
        };
        let accent = hex(self.ctx.accent);
        ghost("claude-dictate", px(28.), setup)
            .relative()
            .w(px(28.))
            .mr(px(4.))
            .px_0()
            .justify_center()
            .aria_label(about.clone())
            .children(downloading.map(|part| ring(part, accent).absolute().inset_0()))
            .child(ui::glyph(assets::ICON_MIC, px(if downloading.is_some() { 12. } else { 15. }), theme::text_soft()))
            .when(!setup, |button| button.explain(about))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_dictation(window, cx)))
            .into_any_element()
    }

    /// What an empty input says: `usual`, with the key to talk, or what to do while the user talks.
    pub(super) fn dictation_placeholder(&self, key: u64, usual: String, begun: bool, cx: &App) -> String {
        let Some(now) = self.dictate.now.as_ref().filter(|now| now.session == key) else {
            return match dictate_key(cx).filter(|_| begun) {
                Some(key) => format!("{usual}, or talk ({key})"),
                None => usual,
            };
        };
        match now.phase {
            Phase::Starting => "One moment…".to_string(),
            Phase::Listening if !self.model_ready(cx) => "Keep talking, the text follows".to_string(),
            Phase::Listening => "Talk, and the text appears here".to_string(),
            Phase::Writing | Phase::Cleaning => usual,
        }
    }

    fn model_ready(&self, cx: &App) -> bool {
        self.dictate.service.as_ref().is_some_and(|(service, _)| service.read(cx).ready)
    }

    /// What is between the text and the row under it, when there is something to say about it.
    pub(super) fn render_dictation(&self, key: u64, accent: Hsla, cx: &mut Context<Self>) -> Option<AnyElement> {
        let strip = || h_flex().pl(px(12.)).pr(px(8.)).pt(px(6.)).gap(px(6.)).min_w_0().text_size(theme::font_small()).text_color(theme::muted());
        let small = |id: &'static str, label: &'static str| {
            on_raised(h_flex().id(id).flex_none().h(px(22.)).px(px(6.)).gap(px(5.)).rounded(px(5.)).cursor_pointer(), id).text_color(theme::text_soft()).child(label)
        };
        let fill = || div().flex_1().min_w_0();
        if self.dictate.setup {
            return self.render_dictation_setup(accent, cx);
        }
        if let Some(now) = self.dictate.now.as_ref().filter(|now| now.session == key) {
            if now.phase == Phase::Cleaning {
                let keep = small("claude-dictate-keep", "Keep as said").on_click(cx.listener(|this, _, _, cx| this.keep_as_said(cx)));
                return Some(strip().child(fill().child(ui::working_line("Cleaning up…", theme::muted()))).child(keep).into_any_element());
            }
            let silent = now.phase == Phase::Listening && now.pieces.is_empty() && now.silent.is_some_and(|since| since.elapsed() > SILENT);
            return silent.then(|| {
                let other = ui::small_button("claude-dictate-other", "Change microphone").text_color(theme::text());
                let other = self.microphone_menu(other, Anchor::BottomRight, cx);
                strip().text_color(theme::amber_text()).child(fill().truncate().child(format!("No sound from {}", now.microphone))).child(other).into_any_element()
            });
        }
        if let Some(problem) = self.dictate.problem.as_ref().filter(|problem| problem.session == key) {
            let open = problem.refused.then(|| {
                ui::small_button("claude-dictate-privacy", "Open System Settings").text_color(theme::text()).on_click(|_, _, cx| cx.open_url(PRIVACY_SETTINGS))
            });
            let why = if problem.refused { "Microphone access is off".into() } else { problem.why.clone() };
            return Some(strip().text_color(theme::amber_text()).child(fill().child(why)).children(open).into_any_element());
        }
        let text = self.dictate.repaired.as_ref().filter(|text| text.session == key)?;
        let (state, other) = if text.shows_repaired { ("Cleaned up", "Show what I said") } else { ("As you said it", "Show cleaned up") };
        let swap = on_raised(h_flex().id("claude-dictate-swap").flex_none().h(px(22.)).px(px(6.)).gap(px(5.)).rounded(px(5.)).cursor_pointer(), "claude-dictate-swap")
            .text_color(theme::text_soft())
            .child(ui::glyph(assets::ICON_UNDO, px(11.), theme::muted()))
            .child(other)
            .on_click(cx.listener(|this, _, window, cx| this.swap_repaired(window, cx)));
        let mark = text.shows_repaired.then(|| ui::glyph(assets::ICON_SPARKLES, px(12.), theme::muted()));
        Some(strip().children(mark).child(fill().child(state)).child(swap).into_any_element())
    }

    /// The row under the input while the user talks; `None` leaves the usual one. `stop` ends the turn of an agent that works.
    pub(super) fn render_dictation_bar(&self, key: u64, stop: Option<AnyElement>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let now = self.dictate.now.as_ref().filter(|now| now.session == key && now.phase != Phase::Cleaning)?;
        let busy = |text: &'static str| div().flex_1().min_w_0().overflow_hidden().child(ui::working_line(text, theme::muted())).into_any_element();
        let state = match now.phase {
            Phase::Starting => busy("Turning the microphone on…"),
            Phase::Writing | Phase::Cleaning => busy("Writing the last words…"),
            Phase::Listening => {
                // the newest sound at the right; what does not fit falls off at the left
                let quiet = WAVE.saturating_sub(now.wave.len());
                let bars = std::iter::repeat_n(0., quiet).chain(now.wave.iter().copied()).map(|level| {
                    div().flex_none().w(px(2.)).h(px(2. + 16. * level)).rounded_full().bg(theme::red().opacity(0.35 + 0.65 * level))
                });
                let wave = h_flex().flex_1().min_w_0().h(px(20.)).gap(px(2.)).justify_end().overflow_hidden().children(bars);
                let seconds = now.seconds();
                let clock = div().flex_none().font_family(theme::MONO_FONT).text_color(theme::text()).child(clock(seconds));
                h_flex().flex_1().min_w_0().gap(px(8.)).child(h_flex().flex_none().gap(px(6.)).child(red_dot()).child(clock)).child(wave).into_any_element()
            }
        };
        let microphone = (now.phase != Phase::Writing).then(|| self.render_microphone_menu(now, cx));
        let off = now.phase == Phase::Writing;
        let done = h_flex()
            .id("claude-dictate-done")
            .flex_none()
            .h(px(28.))
            .px(px(10.))
            .gap(px(6.))
            .rounded(px(7.))
            .font_weight(FontWeight::MEDIUM)
            .when(!off, |done| done.cursor_pointer());
        let (rest, hover, ink) = match off {
            true => (hex(CONTROL_BG), hex(CONTROL_BG), theme::muted()),
            false => (theme::text(), theme::text().opacity(0.88), theme::input_bg()),
        };
        let done = ui::fade_on(done, "claude-dictate-done", rest, hover)
            .text_color(ink)
            .aria_label("Done")
            .unusable(off)
            .child("Done")
            .child(div().text_size(theme::font_tiny()).child("↵"))
            .explain("Stop and keep the text (Enter)\nEsc throws it away")
            .on_click(cx.listener(|this, _, _, cx| this.finish_dictation(cx)));
        Some(
            h_flex()
                .relative()
                .min_w_0()
                .pt(px(6.))
                .pl(px(12.))
                .pr(px(7.))
                .pb(px(7.))
                .gap(px(8.))
                .text_size(theme::font_small())
                .text_color(theme::text_soft())
                .child(state)
                .children(microphone)
                .child(done)
                .children(stop)
                .child(self.measure_composer(cx))
                .into_any_element(),
        )
    }

    /// The microphone in use; a click chooses another, also while talking.
    fn render_microphone_menu(&self, now: &Now, cx: &mut Context<Self>) -> AnyElement {
        let name = now.microphone.clone();
        let button = ghost("claude-dictate-microphone", control_size(), false)
            .aria_label(format!("Microphone: {name}"))
            .child(ui::glyph(assets::ICON_MIC, px(13.), theme::muted()))
            .child(ui::glyph(assets::ICON_CHEVRON_DOWN, theme::chevron_size(), theme::muted()))
            .when(!name.is_empty(), |button| button.explain(name));
        self.microphone_menu(button, Anchor::BottomRight, cx)
    }

    /// `button` with the menu of microphones.
    fn microphone_menu(&self, button: ui::Fade, anchor: Anchor, cx: &mut Context<Self>) -> AnyElement {
        let (names, usual) = match &self.dictate.service {
            Some((service, _)) => (service.read(cx).microphones.clone(), service.read(cx).usual.clone()),
            None => (Vec::new(), None),
        };
        let chosen = self.settings.dictation.microphone.clone();
        let view = cx.entity();
        ui::MenuTrigger(button)
            .dropdown_menu_with_anchor(anchor, move |menu, window, _| {
                let menu = microphone_choices(&names, usual.as_deref(), chosen.as_deref()).into_iter().fold(menu, |menu, (label, name, checked)| {
                    menu.item(PopupMenuItem::new(label).checked(checked).on_click(window.listener_for(&view, move |this: &mut ClaudePanel, _, _, cx| {
                        this.pick_microphone(name.clone(), cx)
                    })))
                });
                menu.separator().item(PopupMenuItem::new("Dictation settings…").on_click(window.listener_for(&view, |this: &mut ClaudePanel, _, _, cx| {
                    this.finish_dictation(cx);
                    cx.emit(ClaudePanelEvent::DictationSettings);
                })))
            })
            .into_any_element()
    }

    /// The first time: what it is, and the download.
    fn render_dictation_setup(&self, accent: Hsla, cx: &mut Context<Self>) -> Option<AnyElement> {
        let service = self.dictate.service.as_ref()?.0.clone();
        let model = service.read(cx).model.clone();
        let (title, about) = match &model {
            Model::Here => ("Ready to dictate", "Click the microphone when you want to talk. When you stop, Claude cleans up the text; Settings has a switch for that."),
            _ => ("Talk instead of type", "Your voice is turned into text on this Mac and never leaves it. That needs one download."),
        };
        let close = |label: &'static str| {
            ui::button("claude-dictate-later", label, ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, _, cx| {
                this.dictate.setup = false;
                cx.notify();
            }))
        };
        let download = |label: String| {
            let service = service.clone();
            ui::button("claude-dictate-download", label, ui::ButtonKind::Primary(accent), false).on_click(move |_, _, cx| service.update(cx, |service, cx| service.download(cx)))
        };
        let size = texts::DOWNLOAD_SIZE;
        let action = match &model {
            Model::Missing => h_flex().gap(px(8.)).child(download(format!("Download ({size})"))).child(close("Not now")),
            Model::Failed(_) => h_flex().gap(px(8.)).child(download("Try again".into())).child(close("Not now")),
            Model::Downloading(part) => h_flex().gap(px(10.)).child(progress_bar(*part, accent)).child(close("Hide")),
            Model::Here => h_flex().gap(px(8.)).child(
                ui::button("claude-dictate-start", "Start talking", ui::ButtonKind::Primary(accent), false)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_dictation(window, cx))),
            ).child(close("Later")),
        };
        let wrong = match model {
            Model::Failed(why) => Some(div().text_color(theme::red_text()).child(why)),
            _ => None,
        };
        let card = h_flex()
            .mx(px(10.))
            .mt(px(8.))
            .p(px(12.))
            .gap(px(12.))
            .items_start()
            .rounded(px(8.))
            .bg(theme::raised())
            .text_size(theme::font_small())
            .child(h_flex().flex_none().size(px(28.)).justify_center().rounded_full().bg(accent.opacity(0.16)).child(ui::glyph(assets::ICON_MIC, px(14.), accent)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(div().text_size(theme::font_size()).font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(div().text_color(theme::muted()).child(about))
                    .children(wrong)
                    .child(div().pt(px(8.)).child(action)),
            );
        Some(ui::fade_in("claude-dictate-setup", div().child(card)).into_any_element())
    }
}

/// Puts `text` in the place of `at`, with the cursor behind it.
fn write(input: &Entity<TextareaState>, at: Range<usize>, text: &str, window: &mut Window, cx: &mut Context<ClaudePanel>) {
    input.update(cx, |input, cx| {
        input.set_selected_range(at, cx);
        input.replace(text.to_string(), window, cx);
    });
}

/// The recording is over: what it wrote is ordinary text, and one step for undo.
fn end_writing(input: &Entity<TextareaState>, cx: &mut Context<ClaudePanel>) {
    input.update(cx, |input, cx| {
        input.set_decorations(Vec::new(), cx);
        input.end_undo_group();
    });
}

impl Now {
    /// Keeps up with what the user typed meanwhile: go on where they are, and leave the text as it is afterwards.
    fn follow(&mut self, input: &Entity<TextareaState>, cx: &App) {
        let input = input.read(cx);
        if *input.value() == *self.value {
            return;
        }
        // the input moves the dimmed words along with the text around them
        let cursor = input.cursor();
        self.draft = input.decorations().first().filter(|_| !self.draft.is_empty()).map_or(cursor..cursor, |draft| draft.range.clone());
        self.at = self.draft.start..self.draft.start;
        self.edited = true;
        self.value = input.value().to_string();
    }

    /// What is `at` that place stays; `space`: it starts with one, which is not part of it.
    fn keep(&mut self, at: Range<usize>, space: bool, text: &str) {
        if self.at.is_empty() {
            self.at.start = at.start + usize::from(space);
        }
        self.at.end = at.end;
        self.draft = at.end..at.end;
        self.pieces.push(text.to_string());
    }

    fn seconds(&self) -> u64 {
        self.began.map_or(0, |began| began.elapsed().as_secs())
    }
}

impl Repaired {
    /// Underlines the words Claude changed, while those are shown.
    fn mark(&self, input: &Entity<TextareaState>, cx: &mut Context<ClaudePanel>) {
        let line = UnderlineStyle { thickness: px(1.), color: Some(theme::muted()), wavy: false };
        let style = HighlightStyle { underline: Some(line), ..Default::default() };
        let changed = if self.shows_repaired { texts::changed_words(&self.said, &self.repaired) } else { Vec::new() };
        let marks = changed.into_iter().map(|word| TextDecoration::new(self.at + word.start..self.at + word.end, style)).collect();
        input.update(cx, |input, cx| input.set_decorations(marks, cx));
    }
}

/// The keys that start dictating, when there are any.
fn dictate_key(cx: &App) -> Option<SharedString> {
    cx.try_global::<crate::dictation::Key>().map(|key| key.0.clone()).filter(|key| !key.is_empty())
}

/// The sign that the microphone is on.
pub(crate) fn red_dot() -> Div {
    div().flex_none().size(px(8.)).rounded_full().bg(theme::red())
}

/// "0:07"
pub(crate) fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// A thin circle, filled clockwise to `part`.
fn ring(part: f32, colour: Hsla) -> Div {
    let draw = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            use std::f32::consts::TAU;
            let radius = bounds.size.width.as_f32() / 2.;
            let ring = Ring::new().inner_radius(radius - 3.).outer_radius(radius - 1.);
            ring.paint(&ArcData::new(&(), 0, 1., 0., TAU), theme::border_input(), &bounds, window);
            if part > 0. {
                ring.paint(&ArcData::new(&(), 1, part, 0., part.min(1.) * TAU), colour, &bounds, window);
            }
        },
    );
    div().child(draw.size_full())
}

/// The choices of a microphone menu: what it says, what it sets, and whether it is the one now.
pub(crate) fn microphone_choices(names: &[String], usual: Option<&str>, chosen: Option<&str>) -> Vec<(String, Option<String>, bool)> {
    let usual = usual.map_or("Same as the Mac".to_string(), |name| format!("Same as the Mac ({name})"));
    let mut choices = vec![(usual, None, chosen.is_none())];
    choices.extend(names.iter().map(|name| (name.clone(), Some(name.clone()), chosen == Some(name))));
    if let Some(gone) = chosen.filter(|chosen| !names.iter().any(|name| name == chosen)) {
        choices.push((format!("{gone} (not connected)"), Some(gone.to_string()), true));
    }
    choices
}

/// How far a download is.
pub(crate) fn progress_bar(part: f32, accent: Hsla) -> Div {
    h_flex()
        .gap(px(10.))
        .child(div().w(px(150.)).h(px(5.)).rounded_full().overflow_hidden().bg(theme::border_input()).child(div().h_full().w(relative(part.clamp(0., 1.))).rounded_full().bg(accent)))
        .child(div().w(px(34.)).text_color(theme::muted()).child(format!("{:.0}%", part * 100.)))
}

#[cfg(test)]
mod tests {
    use super::{clock, microphone_choices};

    #[test]
    fn the_menu_keeps_a_microphone_that_is_not_plugged_in() {
        let names = ["Brio 105".to_string(), "MacBook Pro Microphone".to_string()];
        let choices = microphone_choices(&names, Some("Brio 105"), Some("Astro A50 Voice"));
        assert_eq!(choices[0], ("Same as the Mac (Brio 105)".into(), None, false));
        assert_eq!(choices[3], ("Astro A50 Voice (not connected)".into(), Some("Astro A50 Voice".into()), true));
        assert!(microphone_choices(&names, None, None)[0].2);
        assert_eq!(microphone_choices(&names, None, Some("Brio 105")).iter().filter(|choice| choice.2).count(), 1);
    }

    #[test]
    fn the_clock_has_two_digits_for_the_seconds() {
        assert_eq!(clock(7), "0:07");
        assert_eq!(clock(83), "1:23");
    }
}
