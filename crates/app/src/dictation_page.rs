//! Settings → Dictation: the model, the microphone with a test, the languages and the user's own words. The card about cleaning up
//! is the dialog's own, since it shares its switches and model pickers.

use std::time::Duration;

use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::dictation::{self as texts, DictationSettings, LANGUAGES};

use crate::claude_panel::{microphone_choices, progress_bar};
use crate::dictation::{self, Dictation, Microphone, Model, PRIVACY_SETTINGS};
use crate::settings_dialog::{hint, line, picker, setting_row, titled};
use crate::theme::px;
use crate::{theme, ui};

const TICK: Duration = Duration::from_millis(80);
/// The bars of the meter.
const BARS: usize = 24;

pub enum DictationPageEvent {
    Changed(DictationSettings),
}

pub struct DictationPage {
    settings: DictationSettings,
    service: Entity<Dictation>,
    words: Entity<TextareaState>,
    /// The microphone is being tried.
    test: Option<Test>,
    /// Why that did not work, and whether macOS refused it.
    problem: Option<(SharedString, bool)>,
    /// All languages are shown, not only the chosen ones.
    all_languages: bool,
    _subscriptions: [Subscription; 2],
}

struct Test {
    microphone: Option<Microphone>,
    /// What it heard last, from 0 to 1; falls slowly, so that it can be read.
    level: f32,
    _run: Task<()>,
}

impl EventEmitter<DictationPageEvent> for DictationPage {}

impl DictationPage {
    pub fn new(settings: DictationSettings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let service = Dictation::shared(cx);
        let words = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).placeholder("Your projects, clients, packages…").auto_grow(2, 6);
            state.set_value(settings.words.clone(), window, cx);
            state
        });
        let subscriptions = [
            cx.observe(&service, |_, _, cx| cx.notify()),
            cx.subscribe_in(&words, window, |this, words, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    let text = words.read(cx).value().to_string();
                    this.change(|settings| settings.words = text, cx);
                }
            }),
        ];
        DictationPage { settings, service, words, test: None, problem: None, all_languages: false, _subscriptions: subscriptions }
    }

    /// The page is shown.
    pub fn shown(&mut self, cx: &mut Context<Self>) {
        self.service.update(cx, |service, cx| service.find_microphones(cx));
    }

    /// Another page is shown: the microphone goes off.
    pub fn hidden(&mut self) {
        self.test = None;
    }

    fn change(&mut self, edit: impl FnOnce(&mut DictationSettings), cx: &mut Context<Self>) {
        edit(&mut self.settings);
        cx.emit(DictationPageEvent::Changed(self.settings.clone()));
        cx.notify();
    }

    fn pick(&mut self, microphone: Option<String>, cx: &mut Context<Self>) {
        let testing = self.test.is_some();
        self.change(|settings| settings.microphone = microphone, cx);
        if testing {
            self.start_test(cx);
        }
    }

    fn start_test(&mut self, cx: &mut Context<Self>) {
        self.problem = None;
        let name = self.settings.microphone.clone();
        let run = cx.spawn(async move |this, cx| {
            if let Err((why, refused)) = dictation::allowed().await {
                this.update(cx, |this, cx| this.test_failed(why, refused, cx)).ok();
                return;
            }
            let (microphone, news) = Microphone::open(name, |_| {});
            if this.update(cx, |this, _| this.test.as_mut().map(|test| test.microphone = Some(microphone))).is_err() {
                return;
            }
            loop {
                cx.background_executor().timer(TICK).await;
                let wrong = news.try_recv().ok().and_then(Result::err);
                let goes_on = this.update(cx, |this, cx| {
                    if let Some(why) = wrong {
                        this.test_failed(why, false, cx);
                    }
                    let Some(test) = &mut this.test else { return false };
                    let now = test.microphone.as_ref().map_or(0., Microphone::level);
                    test.level = now.max(test.level - 0.08);
                    cx.notify();
                    true
                });
                if !goes_on.unwrap_or(false) {
                    return;
                }
            }
        });
        self.test = Some(Test { microphone: None, level: 0., _run: run });
        cx.notify();
    }

    fn test_failed(&mut self, why: String, refused: bool, cx: &mut Context<Self>) {
        self.test = None;
        self.problem = Some((why.into(), refused));
        cx.notify();
    }

    /// The model with its download, and whether it is there: then the page starts with the microphone.
    pub fn model_card(&self, accent: Hsla, cx: &mut Context<Self>) -> (Div, bool) {
        (titled("On this Mac", vec![self.model_row(accent, cx)]), self.service.read(cx).model == Model::Here)
    }

    /// The rest of the page, drawn by Settings.
    pub fn view(&self, accent: Hsla, cx: &mut Context<Self>) -> Vec<Div> {
        vec![titled("Microphone", self.microphone_rows(accent, cx)), titled("What you say", vec![self.languages_row(accent, cx), self.words_row()])]
    }

    fn model_row(&self, accent: Hsla, cx: &mut Context<Self>) -> AnyElement {
        let service = self.service.clone();
        let size = texts::DOWNLOAD_SIZE;
        let download = |label: String| {
            let service = service.clone();
            ui::button("dictation-download", label, ui::ButtonKind::Primary(accent), false).on_click(move |_, _, cx| service.update(cx, |service, cx| service.download(cx)))
        };
        let model = self.service.read(cx).model.clone();
        let about = |text: String| hint(text, theme::muted());
        match model {
            Model::Missing => line("Speech model", about("Turns your voice into text on this Mac. Your voice never leaves it.".into()), download(format!("Download ({size})"))),
            Model::Failed(why) => line("Speech model", hint(why, theme::red_text()), download("Try again".into())),
            Model::Downloading(part) => {
                let stop = ui::small_button("dictation-stop-download", "Stop").on_click(move |_, _, cx| service.update(cx, |service, _| service.stop_download()));
                line("Downloading the speech model", about("You can close Settings meanwhile.".into()), div().flex().items_center().gap(px(10.)).child(progress_bar(part, accent)).child(stop))
            }
            Model::Here => {
                let remove = ui::button("dictation-remove", "Remove", ui::ButtonKind::Secondary, false).on_click(move |_, _, cx| service.update(cx, |service, cx| service.remove(cx)));
                let about = format!("{} with whisper.cpp {}. Takes {size} on the disk, and 800 MB of memory until 3 minutes after you dictate.", texts::MODEL, tandom_whisper::WHISPER_CPP);
                line("Speech model", hint(about, theme::muted()), remove)
            }
        }
    }

    fn microphone_rows(&self, accent: Hsla, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (names, usual) = (self.service.read(cx).microphones.clone(), self.service.read(cx).usual.clone());
        let chosen = self.settings.microphone.clone();
        let label = chosen.clone().unwrap_or_else(|| "Same as the Mac".into());
        let about = match (&chosen, &usual) {
            (None, Some(usual)) => format!("Now: {usual}"),
            (Some(name), _) if !names.is_empty() && !names.contains(name) => "Not connected: the one of the Mac is used until it is.".into(),
            _ => "A headset hears you best, a webcam the least.".into(),
        };
        let view = cx.entity();
        let choice = picker("dictation-microphone", "Microphone", label).dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
            microphone_choices(&names, usual.as_deref(), chosen.as_deref()).into_iter().fold(menu, |menu, (label, name, checked)| {
                menu.item(PopupMenuItem::new(label).checked(checked).on_click(window.listener_for(&view, move |this: &mut DictationPage, _, _, cx| this.pick(name.clone(), cx))))
            })
        });
        let level = self.test.as_ref().map(|test| test.level);
        let meter = level.map(|level| {
            let bars = (0..BARS).map(|ix| {
                let lit = (ix as f32) < level * BARS as f32;
                div().w(px(3.)).h(px(14.)).rounded_full().bg(if lit { accent } else { theme::border_input() })
            });
            div().flex().items_center().gap(px(2.)).children(bars)
        });
        let about_test = match (&self.problem, level) {
            (Some((why, _)), _) => hint(why.clone(), theme::amber_text()),
            (None, Some(_)) => hint("Say something: the bars should move.", theme::muted()),
            (None, None) => hint("See whether it hears you. Nothing is kept.", theme::muted()),
        };
        let button = match (&self.problem, level) {
            (Some((_, true)), _) => ui::button("dictation-privacy", "Open System Settings", ui::ButtonKind::Secondary, false).on_click(|_, _, cx| cx.open_url(PRIVACY_SETTINGS)),
            (_, Some(_)) => ui::button("dictation-test", "Stop", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, _, cx| {
                this.test = None;
                cx.notify();
            })),
            _ => ui::button("dictation-test", "Test", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, _, cx| this.start_test(cx))),
        };
        vec![setting_row("Microphone", about, choice), line("Try it", about_test, div().flex().items_center().gap(px(14.)).children(meter).child(button))]
    }

    fn languages_row(&self, accent: Hsla, cx: &mut Context<Self>) -> AnyElement {
        let system = dictation::system_languages();
        let spoken = self.settings.spoken(&system);
        let shown = LANGUAGES.iter().filter(|(code, _)| self.all_languages || spoken.iter().any(|on| on == code));
        let chips = shown.map(|(code, name)| {
            let on = spoken.iter().any(|on| on == code);
            let system = system.clone();
            ui::press(SharedString::from(format!("dictation-language-{code}")), chip(on, accent))
                .cursor_pointer()
                .aria_label(*name)
                .aria_selected(on)
                .child(*name)
                .on_click(cx.listener(move |this, _, _, cx| this.change(|settings| settings.toggle_language(code, &system), cx)))
        });
        let more = ui::press("dictation-languages", chip(false, accent).text_color(theme::muted()))
            .cursor_pointer()
            .child(if self.all_languages { "Show fewer" } else { "Add a language…" })
            .on_click(cx.listener(|this, _, _, cx| {
                this.all_languages = !this.all_languages;
                cx.notify();
            }));
        block("Languages you speak", "You can mix them, also within a sentence. With only the ones you use it guesses wrong less often.")
            .child(div().flex().flex_wrap().gap(px(6.)).children(chips).child(more))
            .into_any_element()
    }

    fn words_row(&self) -> AnyElement {
        block("Names and terms", "Words it gets wrong, with a comma between them. Common developer terms are in already.")
            .child(Textarea::new(&self.words).aria_label("Names and terms").text_size(theme::font_size()))
            .into_any_element()
    }
}

fn chip(on: bool, accent: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .h(px(26.))
        .px(px(11.))
        .rounded_full()
        .border_1()
        .border_color(if on { accent } else { theme::border_input() })
        .when(on, |chip| chip.bg(accent.opacity(0.14)))
}

/// A row with its control below the text.
fn block(title: &'static str, about: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .px(px(14.))
        .py(px(12.))
        .child(div().flex().flex_col().gap(px(2.)).child(div().font_weight(FontWeight::MEDIUM).child(title)).child(hint(about, theme::muted())))
}
