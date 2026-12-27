//! A sign-in to a code host while it runs: the code to type in the browser, for Bitbucket the field
//! for an API token, and what went wrong.
//! Settings → Git accounts and the Clone repository dialog each hold one per host. It draws
//! nothing until [`SignInView::start`] is called; the button that does so is the parent's.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, Forge};

use crate::theme::px;
use crate::{theme, ui};

pub enum SignInEvent {
    SignedIn,
    /// It was cancelled or its error dismissed: back to the button.
    Closed,
}

enum State {
    Idle,
    Starting,
    /// The code and the page to type it on; `None` when the CLI opened a page that needs none.
    Waiting(Option<(SharedString, String)>),
    /// Bitbucket: an API token is asked for.
    Token { input: Entity<InputState>, checking: bool, error: Option<SharedString>, _enter: Subscription },
    Failed(SharedString),
}

pub struct SignInView {
    forge: Forge,
    state: State,
    /// Ends the sign-in that runs now; each has its own.
    cancel: Arc<AtomicBool>,
}

impl EventEmitter<SignInEvent> for SignInView {}

impl Drop for SignInView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl SignInView {
    pub fn new(forge: Forge) -> Self {
        SignInView { forge, state: State::Idle, cancel: Arc::default() }
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.state, State::Idle)
    }

    /// Opens the host's page in the browser and waits for the user there; for Bitbucket, asks for
    /// an API token.
    pub fn start(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        let forge = self.forge;
        cx.notify();
        if forge == Forge::Bitbucket {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("API token").masked(true));
            input.update(cx, |input, cx| input.focus(window, cx));
            let enter = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.save_token(cx);
                }
            });
            self.state = State::Token { input, checking: false, error: None, _enter: enter };
            return;
        }
        self.state = State::Starting;
        cx.spawn(async move |this, cx| {
            let started = cx.background_spawn(async move { api::start_sign_in(forge, &host) }).await;
            let gone = |cancel: &AtomicBool| cancel.load(Ordering::Relaxed);
            if gone(&cancel) {
                return;
            }
            let sign_in = match started {
                Ok(sign_in) => sign_in,
                Err(why) => {
                    this.update(cx, |this, cx| this.fail(why, cx)).ok();
                    return;
                }
            };
            let shown = this.update(cx, |this, cx| {
                let page = sign_in.page().map(|(code, url)| (SharedString::from(code.to_string()), url.to_string()));
                if let Some((code, url)) = &page {
                    cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
                    cx.open_url(url);
                }
                this.state = State::Waiting(page);
                cx.notify();
            });
            if shown.is_err() {
                return;
            }
            // A thread of its own: it waits for minutes, and the background pool is small.
            let (tx, rx) = async_channel::bounded(1);
            let stop = cancel.clone();
            std::thread::spawn(move || {
                let _ = tx.send_blocking(sign_in.finish(&stop));
            });
            let Ok(result) = rx.recv().await else {
                return;
            };
            this.update(cx, |this, cx| match result {
                // also when Cancel came just too late: the account is there
                Ok(()) => {
                    if !gone(&cancel) {
                        this.state = State::Idle;
                    }
                    cx.emit(SignInEvent::SignedIn);
                    cx.notify();
                }
                Err(_) if gone(&cancel) => {}
                Err(why) => this.fail(why, cx),
            })
            .ok();
        })
        .detach();
    }

    fn save_token(&mut self, cx: &mut Context<Self>) {
        let State::Token { input, checking, error, .. } = &mut self.state else {
            return;
        };
        let token = input.read(cx).value().trim().to_string();
        if *checking || token.is_empty() {
            return;
        }
        (*checking, *error) = (true, None);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { api::save_bitbucket_token(&token) }).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.state = State::Idle;
                        cx.emit(SignInEvent::SignedIn);
                    }
                    Err(why) => {
                        if let State::Token { checking, error, .. } = &mut this.state {
                            (*checking, *error) = (false, Some(why.into()));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn fail(&mut self, why: String, cx: &mut Context<Self>) {
        self.state = State::Failed(why.into());
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.state = State::Idle;
        cx.emit(SignInEvent::Closed);
        cx.notify();
    }
}

impl Render for SignInView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self.forge.label();
        let line = |text: String, colour: Hsla| div().text_size(theme::font_small()).text_color(colour).child(text);
        let cancel = |text: &'static str, cx: &mut Context<Self>| {
            ui::small_button("sign-in-cancel", text).on_click(cx.listener(|this, _, _, cx| this.close(cx)))
        };
        let column = div().flex().flex_col().gap(px(8.));
        match &self.state {
            State::Idle => column,
            State::Starting => column.child(ui::loading_small(format!("Asking {label} for a sign-in…"))),
            State::Failed(why) => column.child(line(why.to_string(), theme::red_text())).child(div().flex().child(cancel("OK", cx))),
            State::Waiting(None) => column
                .child(line(format!("Allow access on the {label} page that opened in your browser."), theme::text()))
                .child(div().flex().items_center().gap(px(8.)).child(cancel("Cancel", cx)).child(ui::loading_small("Waiting for you in the browser…"))),
            State::Waiting(Some((code, url))) => {
                let (copy, url) = (code.to_string(), url.clone());
                column
                    .child(line(format!("Enter this code on the {label} page that opened in your browser. It is on your clipboard already."), theme::text()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(code.clone()))
                            .child(
                                ui::small_button("sign-in-copy", "Copy")
                                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(ui::small_button("sign-in-open", "Open the page again").on_click(move |_, _, cx| cx.open_url(&url)))
                            .child(cancel("Cancel", cx))
                            .child(ui::loading_small("Waiting for you in the browser…")),
                    )
            }
            State::Token { input, checking, error, .. } => {
                let checking = *checking;
                column
                    .child(line(
                        "Create an API token with scopes for Bitbucket: read:user, read:repository, write:repository, read:pullrequest and write:pullrequest. Then paste it here.".into(),
                        theme::text(),
                    ))
                    .child(div().flex().child(
                        ui::small_button("sign-in-token-page", "Create API token").on_click(|_, _, cx| cx.open_url(tandom_core::forge::bitbucket::TOKEN_PAGE)),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_1().min_w_0().child(Input::new(input).text_size(theme::font_size()).bg(theme::input_bg()).id("sign-in-token").aria_label("API token").small()))
                            .child(if checking {
                                ui::busy_small_button("sign-in-save", "Checking…")
                            } else {
                                ui::small_button("sign-in-save", "Sign in").on_click(cx.listener(|this, _, _, cx| this.save_token(cx)))
                            })
                            .child(cancel("Cancel", cx)),
                    )
                    .when_some(error.clone(), |d, why| d.child(line(why.to_string(), theme::red_text())))
            }
        }
    }
}
