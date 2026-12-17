//! The in-app browser: an embedded `WKWebView`, so a server under test can be opened without
//! leaving the ticket. Each browser tab of the editor is one panel with its own history.
//!
//! macOS only: GPUI composites a native platform view into its window on macOS alone
//! (`gpui::NativeView`); the shell does not offer this panel on other platforms.
//!
//! `WKWebView`'s own navigation delegate would need an Objective-C class of our own (a
//! `define_class!`), so the toolbar instead polls the handful of properties it needs
//! (`isLoading`, `canGoBack`, `canGoForward`, `URL`) a few times a second.

#![cfg(target_os = "macos")]

use std::ffi::c_void;
use std::ptr::NonNull;
use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly as _};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSString, NSURLRequest, NSURL};
use objc2_web_kit::{WKWebView, WKWebViewConfiguration};

use gpui_kit::component::tooltip::Tooltip;

use crate::{assets, theme, ui};

/// How often the toolbar re-reads the webview's loading/back/forward/URL state.
const POLL: Duration = Duration::from_millis(200);

/// What a browser tab asks of the editor pane that holds it.
pub enum BrowserEvent {
    /// Open another browser tab, optionally with this URL.
    NewTab(Option<String>),
}

pub struct BrowserPanel {
    webview: Retained<WKWebView>,
    focus: FocusHandle,
    /// The page's `<title>`, for the tab.
    page_title: Option<String>,
    /// The host of the page, for the tab while there is no title.
    host: Option<String>,
    native: NativeView,
    address: Entity<InputState>,
    /// The webview is mounted (shown in place of the empty state) once a URL has been requested.
    loaded: bool,
    is_loading: bool,
    can_go_back: bool,
    can_go_forward: bool,
    _subscriptions: Vec<Subscription>,
    _poll: Task<()>,
}

impl BrowserPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mtm = MainThreadMarker::new().expect("the UI runs on the main thread");
        // SAFETY: the view is freshly allocated and initialized here, and is not yet in any view
        // hierarchy; `NativeView::new` below is the only thing that attaches it to a window.
        let webview = unsafe {
            let configuration = WKWebViewConfiguration::new(mtm);
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), CGRect::default(), &configuration)
        };
        // SAFETY: `webview` is a live `NSView` owned by `self` for at least as long as the
        // `NativeView` handle below (both are dropped together), and is attached to no other
        // window.
        let native = unsafe {
            let ptr = Retained::as_ptr(&webview) as *mut c_void;
            NativeView::new(NonNull::new(ptr).expect("WKWebView is never null"), window, cx)
                .expect("macOS composites native views")
        };

        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Open a URL, e.g. localhost:3000"));
        let subscriptions = vec![cx.subscribe_in(&address, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.navigate(window, cx);
            }
        })];

        let poll = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(POLL).await;
            let alive = this.update_in(cx, |this, window, cx| this.sync_from_webview(window, cx));
            if alive.is_err() {
                break;
            }
        });

        BrowserPanel {
            webview,
            focus: cx.focus_handle(),
            page_title: None,
            host: None,
            native,
            address,
            loaded: false,
            is_loading: false,
            can_go_back: false,
            can_go_forward: false,
            _subscriptions: subscriptions,
            _poll: poll,
        }
    }

    /// What the tab shows: the page title, else the host, else "Browser".
    pub fn tab_title(&self) -> SharedString {
        self.page_title.clone().or_else(|| self.host.clone()).unwrap_or_else(|| "Browser".into()).into()
    }

    /// The address of the page shown, else the one typed; `None` before anything was opened.
    pub fn url(&self, cx: &App) -> Option<String> {
        // SAFETY: see `navigate`.
        let shown = unsafe { self.webview.URL() }
            .and_then(|url| url.absoluteString())
            .map(|s| s.to_string());
        let typed =
            || Some(self.address.read(cx).value().trim().to_string()).filter(|t| !t.is_empty());
        shown
            .filter(|s| !s.is_empty())
            .or_else(typed)
            .filter(|_| self.loaded)
    }

    /// Puts `url` in the address bar and loads it.
    pub fn open_url(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |input, cx| input.set_value(url.to_string(), window, cx));
        self.navigate(window, cx);
    }

    fn navigate(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.address.read(cx).value().trim().to_string();
        if typed.is_empty() {
            return;
        }
        // Local servers rarely have TLS: localhost and plain IP addresses default to http.
        let local = typed.starts_with("localhost")
            || typed.starts_with("127.")
            || typed.starts_with("0.0.0.0")
            || typed.split(['/', ':']).next().is_some_and(|host| host.ends_with(".test") || host.parse::<std::net::Ipv4Addr>().is_ok());
        let with_scheme = if typed.contains("://") {
            typed
        } else if local {
            format!("http://{typed}")
        } else {
            format!("https://{typed}")
        };
        // SAFETY: `webview` is a live, uniquely-owned `WKWebView`; the arguments are freshly
        // built Foundation objects used only for this call.
        unsafe {
            let Some(url) = NSURL::URLWithString(&NSString::from_str(&with_scheme)) else {
                return;
            };
            self.webview.loadRequest(&NSURLRequest::requestWithURL(&url));
        }
        self.loaded = true;
        cx.notify();
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        // SAFETY: see `navigate`.
        unsafe { self.webview.goBack() };
        cx.notify();
    }

    fn go_forward(&mut self, cx: &mut Context<Self>) {
        // SAFETY: see `navigate`.
        unsafe { self.webview.goForward() };
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        // SAFETY: see `navigate`.
        unsafe { self.webview.reload() };
        cx.notify();
    }

    /// Re-reads the webview's own state. The address bar is only overwritten while it is not
    /// focused, so a redirect does not clobber what the user is typing.
    fn sync_from_webview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // SAFETY: see `navigate`.
        let (is_loading, can_go_back, can_go_forward, url, title) = unsafe {
            (self.webview.isLoading(), self.webview.canGoBack(), self.webview.canGoForward(), self.webview.URL(), self.webview.title())
        };
        let mut changed = false;
        let title = title.map(|t| t.to_string()).filter(|t| !t.trim().is_empty());
        if self.page_title != title {
            self.page_title = title;
            changed = true;
        }
        let host = url.as_ref().and_then(|url| url.host()).map(|h| h.to_string());
        if self.host != host {
            self.host = host;
            changed = true;
        }
        if self.is_loading != is_loading {
            self.is_loading = is_loading;
            changed = true;
        }
        if self.can_go_back != can_go_back {
            self.can_go_back = can_go_back;
            changed = true;
        }
        if self.can_go_forward != can_go_forward {
            self.can_go_forward = can_go_forward;
            changed = true;
        }
        if !self.address.read(cx).focus_handle(cx).is_focused(window) {
            // SAFETY: see `navigate`.
            let text = url.and_then(|url| url.absoluteString()).map(|s| s.to_string()).unwrap_or_default();
            if self.address.read(cx).value().as_ref() != text {
                self.address.update(cx, |input, cx| input.set_value(text, window, cx));
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }
}

impl EventEmitter<BrowserEvent> for BrowserPanel {}

impl Focusable for BrowserPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for BrowserPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let nav = |id: &'static str, icon: &'static str, enabled: bool| {
            ui::clickable(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(theme::RADIUS)
                .map(|b| {
                    if enabled {
                        b.cursor_pointer().hover(|s| s.bg(theme::raised()))
                    } else {
                        b.opacity(0.4)
                    }
                })
                .child(ui::glyph(icon, theme::ICON_SIZE, theme::muted()))
        };

        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .h(px(36.))
                    .px(px(8.))
                    .border_b_1()
                    .border_color(theme::border())
                    .child(nav("browser-back", assets::ICON_ARROW_LEFT, self.can_go_back).when(self.can_go_back, |b| {
                        b.on_click(cx.listener(|this, _, _, cx| this.go_back(cx)))
                    }))
                    .child(nav("browser-forward", assets::ICON_ARROW_RIGHT, self.can_go_forward).when(self.can_go_forward, |b| {
                        b.on_click(cx.listener(|this, _, _, cx| this.go_forward(cx)))
                    }))
                    .child(
                        nav("browser-reload", assets::ICON_REFRESH, true)
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    )
                    .child(div().flex_1().min_w_0().child(Input::new(&self.address).id("browser-address")))
                    .when(self.is_loading, |bar| {
                        bar.child(div().flex_none().pr(px(4.)).child(gpui_kit::component::spinner::Spinner::new()))
                    })
                    .child(
                        nav("browser-new-tab", assets::ICON_PLUS, true)
                            .tooltip(|window, cx| Tooltip::new("New browser tab").build(window, cx))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(BrowserEvent::NewTab(None)))),
                    ),
            )
            .child(if self.loaded {
                div().flex_1().min_h_0().child(self.native.clone()).into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme::muted())
                    .child(div().flex().flex_col().items_center().gap(px(8.)).child(ui::glyph(assets::ICON_GLOBE, px(28.), theme::muted())).child(
                        "Open a URL above to preview a running app here",
                    ))
                    .into_any_element()
            })
    }
}
