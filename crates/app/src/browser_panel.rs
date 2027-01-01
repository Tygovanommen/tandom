//! The in-app browser: an embedded `WKWebView`, so a server under test can be opened without
//! leaving the ticket. Each browser tab of the editor is one panel with its own history.
//!
//! macOS only: GPUI composites a native platform view into its window on macOS alone
//! (`gpui::NativeView`); the shell does not offer this panel on other platforms.
//!
//! Most of the toolbar (back/forward/reload/`isLoading`/address) still polls the handful of
//! `WKWebView` properties it needs a few times a second, as before. What polling cannot see —
//! load failures, a navigation turning into a download, which link the mouse is over, a find
//! match — needs a real `WKNavigationDelegate`/`WKDownloadDelegate`/`WKScriptMessageHandler`
//! (`BrowserDelegate` below). Its callbacks run on the main thread but outside any GPUI
//! `Context`, so they only ever push a [`NativeEvent`] onto a channel; a task spawned in
//! [`BrowserPanel::new`] is the only thing that turns those into panel state, same shape as
//! `gpui-fast-macos`'s own `NotificationResponseDelegate`.

#![cfg(target_os = "macos")]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use futures::channel::{mpsc, oneshot};
use futures::StreamExt as _;

use gpui_kit::base::motion::{transition, Transition};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::Icon;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::runtime::Bool;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly, Message as _};
use objc2_core_foundation::CGRect;
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSBitmapImageFileType, NSBitmapImageRep, NSEvent, NSImage, NSMenu, NSMenuItem, NSModalResponse,
    NSModalResponseOK, NSOpenPanel, NSResponder, NSTextField, NSUserInterfaceItemIdentification as _, NSView, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSData, NSPoint, NSRect, NSSize, NSDate, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSOperatingSystemVersion, NSProcessInfo, NSSet,
    NSString, NSURLRequest, NSURLResponse, NSURL,
};
use objc2_web_kit::{
    WKDownload, WKDownloadDelegate, WKFindConfiguration, WKFindResult, WKNavigation, WKNavigationAction,
    WKFrameInfo, WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse, WKNavigationResponsePolicy, WKOpenPanelParameters, WKScriptMessage, WKUIDelegate, WKWindowFeatures,
    WKContentWorld, WKScriptMessageHandler, WKSnapshotConfiguration, WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore, WKWebsiteDataTypeDiskCache, WKWebsiteDataTypeMemoryCache,
    WKWebsiteDataTypeOfflineWebApplicationCache, WKWebExtensionContext, WKWebExtensionTab, WKWebExtensionWindow,
};

use tandom_core::browser_history;
use tandom_core::checks::PageCheck;

use crate::access::Explained as _;
use crate::claude_contract::Capture;
use crate::theme::px;
use tandom_core::extensions::Extension;
use crate::page_history::{self, PageHistory};
use crate::page_recorder::{self, Pointer, Recorder};
use crate::{assets, extensions, theme, ui};

actions!(
    browser,
    [Reload, HardReload, GoBack, GoForward, FocusAddress, ZoomIn, ZoomOut, ZoomReset, FindOnPage, FindNext, FindPrevious, ShowDevTools, FillForm, StopPointing]
);

/// The key context of the panel while the user points at an element, besides "Browser".
const POINTING: &str = "BrowserPointing";

/// Escape ends pointing at an element, also from the address bar. At any other time it is the page's.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([POINTING, "BrowserPointing > Input"].map(|context| KeyBinding::new("escape", StopPointing, Some(context))));
}

/// How often the toolbar re-reads the webview's loading/back/forward/URL/progress state.
const POLL: Duration = Duration::from_millis(200);
/// How often a browser that is not on screen (another tab, another ticket) looks whether it is
/// shown again; it reads nothing else meanwhile.
const HIDDEN_POLL: Duration = Duration::from_secs(1);
/// How long a "Cache cleared" (or a failed clear) notice stays up, in [`POLL`] ticks.
const NOTICE: Duration = Duration::from_secs(3);
/// Standard browser zoom steps (Safari's and Chrome's), as a fraction of 100%.
const ZOOM_STEPS: &[f64] = &[0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0];
/// Pages of the history a tab without a page offers.
const OFFERED_PAGES: usize = 10;

/// Download rows shown at once (most recent first); older ones just fall off.
const MAX_DOWNLOADS: usize = 5;
/// Secondary text: hover status, download filenames, notices.
fn small_size() -> Pixels { px(12.) }
/// The name JS posts link hovers to (`window.webkit.messageHandlers.<name>.postMessage`).
const HOVER_HANDLER: &str = "tandomHover";

/// Delegated to every page: on `mouseover`, walks up to the nearest `<a href>` (if any) and posts
/// its address; posts `null` once the pointer leaves the document entirely. Only posts on change,
/// so hovering around inside the same link does not spam the bridge.
const HOVER_SCRIPT: &str = r#"
(function () {
    var last = null;
    function linkHref(el) {
        while (el && el.nodeType === 1) {
            if (el.tagName === 'A' && el.href) return el.href;
            el = el.parentElement;
        }
        return null;
    }
    document.addEventListener('mouseover', function (e) {
        var href = linkHref(e.target);
        if (href !== last) {
            last = href;
            window.webkit.messageHandlers.HOVER_HANDLER.postMessage(href);
        }
    }, true);
    document.addEventListener('mouseleave', function () {
        if (last !== null) {
            last = null;
            window.webkit.messageHandlers.HOVER_HANDLER.postMessage(null);
        }
    });
})();
"#;

/// WebKit starts a video file as soon as it is opened, whatever the configuration says about
/// autoplay. This stops it before its first frame, so a tab that opens or comes back is silent.
const PAUSED_VIDEO_SCRIPT: &str = r#"
(function () {
    var watch = new MutationObserver(function () {
        var video = document.querySelector('video');
        if (!video) return;
        watch.disconnect();
        video.removeAttribute('autoplay');
        video.pause();
    });
    watch.observe(document, { childList: true, subtree: true });
})();
"#;

/// Tells when a login is filled in ([`BrowserPanel::holds_a_login`]). Runs in [`guard_world`].
const GUARD_SCRIPT: &str = include_str!("browser_guard.js");
const GUARD_HANDLER: &str = "tandomGuard";

/// The JavaScript world of [`GUARD_SCRIPT`], which pages and agents can not reach.
fn guard_world(mtm: MainThreadMarker) -> Retained<WKContentWorld> {
    // SAFETY: on the main thread.
    unsafe { WKContentWorld::worldWithName(&NSString::from_str(GUARD_HANDLER), mtm) }
}

/// The JavaScript world of [`FILL_SCRIPT`]. Not the page's: React puts a `value` of its own on a field
/// there, and would not notice what a script sets.
fn fill_world(mtm: MainThreadMarker) -> Retained<WKContentWorld> {
    // SAFETY: on the main thread.
    unsafe { WKContentWorld::worldWithName(&NSString::from_str("tandomFill"), mtm) }
}

/// Delegated to every page before its own scripts run: keeps what the page logs and which
/// requests fail, for "Add to Claude" ([`PAGE_STATE_SCRIPT`] reads it). The page's own console
/// keeps working: every call goes on to the original. The last [`MAX_LOG`] entries are kept, a
/// repeated one is counted instead of listed again, and a long one is cut.
///
/// It also keeps the last fetch and XHR calls with what they sent and got, for the agent's
/// `browser_network` (`__tandomRequests`). Values that look like a password, a token or another
/// secret are replaced before they are kept: that tool runs without asking.
const CONSOLE_SCRIPT: &str = r#"
(function () {
    if (window.__tandomLog) return;
    var log = [], dropped = 0, seq = 0, MAX = MAX_LOG, MAX_TEXT = 2000;
    // `clear`: empty the list after reading it (the agent's browser_console). `seq` counts
    // every entry and repeat, so the agent's tools can tell what came after an action.
    Object.defineProperty(window, '__tandomLog', { value: function (clear) {
        var kept = { entries: log, dropped: dropped, seq: seq };
        if (clear) { log = []; dropped = 0; }
        return kept;
    } });
    function show(value) {
        try {
            if (typeof value === 'string') return value;
            if (value instanceof Error) return value.name + ': ' + value.message + (value.stack ? '\n' + value.stack : '');
            if (value instanceof Element) return '<' + value.tagName.toLowerCase() + (value.id ? '#' + value.id : '') + '>';
            if (value !== null && typeof value === 'object') return JSON.stringify(value);
            return String(value);
        } catch (e) {
            return String(value);
        }
    }
    function add(kind, text) {
        text = String(text);
        if (text.length > MAX_TEXT) text = text.slice(0, MAX_TEXT) + '…';
        text = hide(text);
        seq += 1;
        var last = log[log.length - 1];
        if (last && last.kind === kind && last.text === text) { last.count += 1; last.seq = seq; return; }
        log.push({ kind: kind, text: text, count: 1, seq: seq, at: new Date().toTimeString().slice(0, 8) });
        if (log.length > MAX) { log.shift(); dropped += 1; }
    }
    ['debug', 'log', 'info', 'warn', 'error'].forEach(function (level) {
        var original = console[level];
        console[level] = function () {
            try { add(level, Array.prototype.map.call(arguments, show).join(' ')); } catch (e) {}
            return original.apply(console, arguments);
        };
    });
    window.addEventListener('error', function (event) {
        var target = event.target;
        if (target && target !== window && target.tagName) {
            add('network', 'Could not load <' + target.tagName.toLowerCase() + '> ' + (target.src || target.href || ''));
            return;
        }
        var where = event.filename ? ' (' + event.filename + ':' + event.lineno + ':' + event.colno + ')' : '';
        var stack = event.error && event.error.stack ? '\n' + event.error.stack : '';
        add('error', 'Uncaught ' + event.message + where + stack);
    }, true);
    window.addEventListener('unhandledrejection', function (event) {
        add('error', 'Unhandled promise rejection: ' + show(event.reason));
    });
    var requests = [], droppedRequests = 0, lastRequest = 0, MAX_REQUESTS = 100, MAX_BODY = 20000;
    Object.defineProperty(window, '__tandomRequests', { value: function (clear) {
        var kept = { entries: requests, dropped: droppedRequests };
        if (clear) { requests = []; droppedRequests = 0; }
        return kept;
    } });
    var SECRET = '(?:passw|passphrase|passcode|pass(?![a-z])|pwd|jwt|secret|token|otp|api[_-]?key|private[_-]?key|credential|authorization|card[_-]?number|cvc|cvv)';
    // also a value the cut went through, which has no closing quote
    var SECRET_JSON = new RegExp('("[^"\\\\]{0,60}' + SECRET + '[^"\\\\]{0,60}"\\s*:\\s*)(?:"(?:[^"\\\\]|\\\\[^])*(?:"|\\\\?$)|-?[0-9][0-9.]*)', 'gi');
    var SECRET_FORM = new RegExp('((?:^|[?&\\n])[^=&?\\s]{0,60}' + SECRET + '[^=&?\\s]{0,60}=)[^&#\\n]*', 'gi');
    // What is filled in as a password is hidden under any name it is sent as.
    function hideFilledIn(text) {
        document.querySelectorAll('input[type=password]').forEach(function (field) {
            if (!field.value) return;
            text = text.split(':' + JSON.stringify(field.value)).join(':"[hidden]"');
            [field.value, encodeURIComponent(field.value), new URLSearchParams({ v: field.value }).toString().slice(2)].forEach(function (value) {
                text = text.split(/([&\n])/).map(function (part) {
                    return part.endsWith('=' + value) ? part.slice(0, -value.length) + '[hidden]' : part;
                }).join('');
            });
        });
        return text;
    }
    function hide(text) {
        try { text = hideFilledIn(text); } catch (e) {}
        return text.replace(SECRET_JSON, '$1"[hidden]"').replace(SECRET_FORM, '$1[hidden]');
    }
    function cut(text) {
        var long = text.length > MAX_BODY;
        return hide(long ? text.slice(0, MAX_BODY) : text) + (long ? '\n… (cut here)' : '');
    }
    function readable(type) { return /json|text|xml|javascript|urlencoded|graphql/i.test(type || '') && !/event-stream/i.test(type); }
    // what a request sends, as text
    function sent(body) {
        if (body == null) return '';
        if (typeof body === 'string') return cut(body);
        if (body instanceof URLSearchParams) return cut(body.toString());
        if (body instanceof FormData) {
            var lines = [];
            body.forEach(function (value, name) {
                lines.push(name + '=' + (typeof value === 'string' ? value.replace(/&/g, '%26').replace(/\n/g, '%0A') : '(file ' + value.name + ', ' + value.size + ' bytes)'));
            });
            return cut(lines.join('\n'));
        }
        return '(' + (Object.prototype.toString.call(body).slice(8, -1)) + ')';
    }
    // None of this may break the page's own request: whatever fails here is left out.
    function asked(method, url, body) {
        var request = { id: ++lastRequest, at: new Date().toTimeString().slice(0, 8), method: method, url: '', started: performance.now(), status: 0, sent: '', got: '' };
        try {
            request.url = hide(String(url));
            request.sent = sent(body);
        } catch (e) {}
        requests.push(request);
        if (requests.length > MAX_REQUESTS) { requests.shift(); droppedRequests += 1; }
        return request;
    }
    function answered(request, status, statusText, type) {
        request.ms = Math.round(performance.now() - request.started);
        request.status = status;
        request.statusText = statusText;
        request.type = String(type || '').split(';')[0];
    }
    // Reads a copy of the answer, and lets go of it once there is enough or it takes long: a
    // page that cancels a stream halfway waits until the copy is let go as well. An answer that
    // says how long it is, is no such stream.
    function readAnswer(request, response) {
        try {
            if (!response.body) return;
            if (!readable(request.type)) { request.got = '(' + (request.type || 'no type') + ', not kept)'; return; }
            var reader = response.clone().body.getReader(), decoder = new TextDecoder(), text = '', done = false;
            var finish = function (whole) {
                if (done) return;
                done = true;
                clearTimeout(timer);
                request.got = cut(text) + (whole || text.length > MAX_BODY ? '' : '\n… (the rest was not kept)');
                if (!whole) reader.cancel().catch(function () {});
            };
            var timer = setTimeout(function () { finish(false); }, response.headers.has('content-length') ? 5000 : 800);
            var next = function () {
                reader.read().then(function (part) {
                    if (done) return;
                    if (part.value) text += decoder.decode(part.value, { stream: true });
                    if (part.done || text.length > MAX_BODY) finish(!!part.done);
                    else next();
                }).catch(function () { finish(false); });
            };
            next();
        } catch (e) {}
    }
    var fetch0 = window.fetch;
    if (fetch0) {
        window.fetch = function (input, init) {
            var method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
            var url = typeof input === 'string' ? input : (input && input.url) || String(input);
            var body = init && init.body;
            var request = asked(method, url, body);
            if (body == null && input instanceof Request && method !== 'GET' && method !== 'HEAD') {
                try {
                    if (readable(input.headers.get('content-type'))) input.clone().text().then(function (text) { request.sent = cut(text); }, function () {});
                    else request.sent = '(not kept)';
                } catch (e) {}
            }
            return fetch0.apply(this, arguments).then(function (response) {
                answered(request, response.status, response.statusText, response.headers.get('content-type'));
                readAnswer(request, response);
                if (!response.ok) add('network', method + ' ' + url + ' → ' + response.status + ' ' + response.statusText);
                return response;
            }, function (error) {
                answered(request, 0, '', '');
                request.failed = String(error && error.message ? error.message : error);
                add('network', method + ' ' + url + ' failed: ' + (error && error.message ? error.message : error));
                throw error;
            });
        };
    }
    var open0 = XMLHttpRequest.prototype.open;
    var opened = new WeakMap();
    XMLHttpRequest.prototype.open = function (method, url) {
        opened.set(this, { method: String(method).toUpperCase(), url: url });
        this.addEventListener('loadend', function () {
            if (this.status === 0) add('network', String(method).toUpperCase() + ' ' + url + ' failed');
            else if (this.status >= 400) add('network', String(method).toUpperCase() + ' ' + url + ' → ' + this.status + ' ' + this.statusText);
        });
        return open0.apply(this, arguments);
    };
    var send0 = XMLHttpRequest.prototype.send;
    XMLHttpRequest.prototype.send = function (body) {
        var to = opened.get(this);
        if (to) {
            var request = asked(to.method, to.url, body);
            this.addEventListener('loadend', function (event) {
                try {
                    answered(request, this.status, this.statusText, this.status ? this.getResponseHeader('content-type') : '');
                    if (!this.status) request.failed = 'no answer (network error, CORS, or aborted)';
                    else if (this.responseType === '' || this.responseType === 'text') request.got = cut(this.responseText);
                    else if (this.responseType === 'json' && event.loaded < 1e6) request.got = this.response == null ? '' : cut(JSON.stringify(this.response));
                    else request.got = '(' + (request.type || this.responseType) + ', not kept)';
                } catch (e) {}
            }, { once: true });
        }
        return send0.apply(this, arguments);
    };
})();
"#;
/// How many console entries of a page are kept ([`CONSOLE_SCRIPT`]).
const MAX_LOG: usize = 200;

/// Run for "Add to Claude": what the page is and what [`CONSOLE_SCRIPT`] kept, as JSON
/// ([`PageState`]).
const PAGE_STATE_SCRIPT: &str = r#"
(function () {
    var kept = window.__tandomLog ? window.__tandomLog() : null;
    return JSON.stringify({
        url: location.href,
        title: document.title,
        width: window.innerWidth,
        height: window.innerHeight,
        scrolled: Math.round(window.scrollY),
        pageHeight: document.documentElement ? document.documentElement.scrollHeight : 0,
        selection: String(window.getSelection() || '').slice(0, 5000),
        console: kept !== null,
        entries: kept ? kept.entries : [],
        dropped: kept ? kept.dropped : 0
    });
})()
"#;
/// The screenshot for "Add to Claude" is at most this wide, in pixels: sharp enough to read,
/// and no more than a model looks at anyway.
const SNAPSHOT_MAX_WIDTH: f64 = 1600.;
/// "Add to Claude" on a page that is still loading waits this long for it at most, then this
/// much more for it to draw.
const CAPTURE_WAIT: Duration = Duration::from_secs(10);
const CAPTURE_SETTLE: Duration = Duration::from_millis(600);
/// A blank screenshot (the page had not drawn yet) is taken once more after this.
const CAPTURE_RETRY: Duration = Duration::from_millis(1200);
/// A screenshot larger than this as a PNG is sent as a JPEG (an image may be 5 MB).
const SNAPSHOT_MAX_BYTES: usize = 4 << 20;

/// Run once a page has loaded: the address of its icon for the tab. The best `<link rel=icon>`
/// (an SVG, else the smallest bitmap of at least 32px, the tab's 16pt at 2x), an Apple touch
/// icon only when there is nothing else, and `/favicon.ico` of the site when the page names none.
const FAVICON_SCRIPT: &str = r#"
(function () {
    var best = null, bestScore = -1;
    var links = document.querySelectorAll('link[rel][href]');
    for (var i = 0; i < links.length; i++) {
        var link = links[i];
        var rel = ' ' + link.rel.toLowerCase() + ' ';
        var touch = rel.indexOf('apple-touch-icon') >= 0;
        if (rel.indexOf(' icon ') < 0 && !touch) continue;
        if (link.media && !window.matchMedia(link.media).matches) continue;
        var sizes = (link.getAttribute('sizes') || '').toLowerCase();
        var score;
        if (sizes === 'any' || /svg/.test(link.type || '') || /\.svg([?#]|$)/i.test(link.href)) {
            score = 1000;
        } else {
            var size = 0, found = sizes.match(/\d+/g) || [];
            for (var j = 0; j < found.length; j++) size = Math.max(size, parseInt(found[j], 10));
            score = size === 0 ? 600 : size >= 32 ? 900 - Math.min(size, 800) / 10 : 500 + size;
        }
        if (touch) score -= 400;
        if (score > bestScore) { best = link.href; bestScore = score; }
    }
    if (best) return best;
    return /^https?:$/.test(location.protocol) ? location.origin + '/favicon.ico' : null;
})()
"#;
/// See the file: gives the element the user clicks, as JSON for [`Picked`].
const PICK_SCRIPT: &str = include_str!("browser_pick.js");
/// Takes the outline away, and ends pointing when the user still is.
const PICK_END: &str = "if (window.__tandomPick) window.__tandomPick.end();";
/// Fills in the form on the page ([`BrowserPanel::fill_form`]).
const FILL_SCRIPT: &str = include_str!("browser_fill.js");
/// Between two fields while an agent records the page, so the video shows them one by one.
const FILL_PAUSE: Duration = Duration::from_millis(150);

/// A favicon larger than this is not one; it is not read further.
const MAX_FAVICON_BYTES: usize = 1 << 20;

/// What a browser tab asks of the editor pane that holds it.
pub enum BrowserEvent {
    /// Open another browser tab, optionally with this URL.
    NewTab(Option<String>),
    /// "Add to Claude" in the menu of the toolbar: attach these (a screenshot of the page, and a report
    /// with its address, console and failed requests) to the Claude input.
    AddToClaude(Vec<Capture>),
    /// The page opened a window: show it in a new tab ([`BrowserPanel::popup`]). Taken out of
    /// the cell by whoever opens the tab.
    Popup(Rc<RefCell<Option<WebViewParts>>>),
    /// The page closed its window (`window.close()`): close the tab.
    Close,
    /// Bring this tab to the front.
    Activate,
    /// A recording of the page is ready: show it.
    Recorded(PathBuf),
    /// "Add to pull request…" above a recording.
    ShareVideo(PathBuf),
}

/// One finished or running download, most recent first; see [`BrowserPanel::downloads`].
struct Download {
    /// The `WKDownload` object's address: stable for its lifetime, good enough to correlate the
    /// delegate callbacks of one download (there is no public identifier on `WKDownload` itself).
    id: usize,
    filename: String,
    path: PathBuf,
    state: DownloadState,
}

enum DownloadState {
    InProgress,
    Done,
    Failed(String),
}

/// What [`BrowserDelegate`]'s callbacks hand to [`BrowserPanel`], since they run outside any GPUI
/// `Context`. `window.update_in` on the receiving end is the only thing that can touch the panel.
enum NativeEvent {
    NavigationStarted,
    /// The new page took the place of the old one, which is there until now.
    NavigationCommitted,
    /// A frame in the page can be asked for logins ([`GUARD_SCRIPT`]).
    Frame(Retained<WKFrameInfo>),
    /// The user went to a password field.
    LoginField,
    NavigationFinished,
    /// A real failure (a cancelled or download-redirected navigation is filtered out already).
    NavigationFailed(String),
    /// A link is hovered (`Some(href)`), or the pointer left the page (`None`).
    Hover(Option<String>),
    FindResult { found: bool },
    /// The page was clicked, at this part of its width and height from the top left.
    Clicked(f64, f64),
    /// The address of the loaded page's icon, if it has one ([`FAVICON_SCRIPT`]).
    Favicon(Option<String>),
    DownloadStarted { id: usize, filename: String, path: PathBuf },
    DownloadFinished { id: usize },
    DownloadFailed { id: usize, message: String },
    CacheCleared,
    /// What [`PAGE_STATE_SCRIPT`] returned, for "Add to Claude"; `None` when the page ran no
    /// script (nothing loaded, a PDF).
    PageState(Option<String>),
    /// The screenshot for "Add to Claude", as a media type and the file's bytes; `None` when
    /// none could be taken.
    Snapshot(Option<(&'static str, Vec<u8>)>),
    /// The page or an extension opened a window, already loading in this webview.
    Popup(WebViewParts),
    /// The page called `window.close()`, or an extension closes the tab.
    Closed,
    /// An extension brings the tab to the front.
    Activated,
}

/// A webview with its delegate and the channel the delegate reports on, before a panel owns it.
pub struct WebViewParts {
    webview: Retained<TandomWebView>,
    delegate: Retained<BrowserDelegate>,
    sender: mpsc::UnboundedSender<NativeEvent>,
    receiver: mpsc::UnboundedReceiver<NativeEvent>,
}

impl WebViewParts {
    /// A new webview on `configuration` (WebKit's own for a window a page opens) with its own
    /// delegate.
    fn new(mtm: MainThreadMarker, configuration: &WKWebViewConfiguration) -> Self {
        let (sender, receiver) = mpsc::unbounded();
        let delegate = BrowserDelegate::new(mtm, sender.clone());
        let webview = TandomWebView::new(mtm, configuration, sender.clone());
        extensions::tab_opened(&webview);
        // SAFETY: the view is freshly made and in no view hierarchy yet; the delegate is kept
        // alive by the panel for as long as the webview (the properties are weak).
        unsafe {
            webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            webview.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            // Safari's Develop menu can attach to it too (macOS 13.3+).
            if NSProcessInfo::processInfo()
                .isOperatingSystemAtLeastVersion(NSOperatingSystemVersion { majorVersion: 13, minorVersion: 3, patchVersion: 0 })
            {
                webview.setInspectable(true);
            }
        }
        WebViewParts { webview, delegate, sender, receiver }
    }
}

/// What the user was about to do when the warning about an agent's script came.
enum ScriptWarning {
    Field,
    /// Clicked the icon of a password manager, at this place in the window.
    Extension(&'static Extension, Pixels),
}

pub struct BrowserPanel {
    webview: Retained<TandomWebView>,
    /// Kept alive for as long as the webview: its delegate properties are weak, and the user
    /// content controller's script handler would otherwise be the only other owner.
    _delegate: Retained<BrowserDelegate>,
    /// Consumes `BrowserDelegate`'s channel and turns each event into panel state. Also cloned
    /// for one-off completion handlers built outside the delegate (`clear_cache`, `find`): their
    /// callback may not run on the main thread, so, like the delegate's own callbacks, it only
    /// ever pushes onto this channel instead of touching the panel directly.
    sender: mpsc::UnboundedSender<NativeEvent>,
    _bridge: Task<()>,
    focus: FocusHandle,
    /// The page's `<title>`, for the tab.
    page_title: Option<String>,
    /// The host of the page, for the tab while there is no title.
    host: Option<String>,
    /// The page's icon, for the tab; the globe while there is none (or it is still loading).
    favicon: Option<Arc<Image>>,
    /// Where [`Self::favicon`] comes from, so another page of the site with the same icon
    /// does not fetch it again.
    favicon_url: Option<String>,
    /// The host the icon belongs to: going to another site drops it at once.
    favicon_host: Option<String>,
    _favicon_fetch: Option<Task<()>>,
    /// The workspace folder and the worktree whose history the tab notes and offers.
    place: Option<(PathBuf, PathBuf)>,
    /// The address and title last noted in the history.
    noted: Option<(String, String)>,
    native: NativeView,
    address: Entity<InputState>,
    /// The webview is mounted (shown in place of the empty state) once a URL has been requested.
    loaded: bool,
    /// A tab from the last run whose page is not loaded yet: its address, loaded when the tab is
    /// first shown or an agent uses it ([`Self::load_waiting`]).
    waiting: Option<String>,
    is_loading: bool,
    /// Counts the loads, so the progress bar of each starts at its own beginning.
    loads: usize,
    /// The reload icon turning while a page loads.
    spin: ui::Spin,
    /// 0 to 1; shown as a thin bar under the toolbar while `is_loading`.
    progress: f64,
    can_go_back: bool,
    can_go_forward: bool,
    /// A real load failure, shown as a dismissable banner over the page (not instead of it: the
    /// webview may already show WebKit's own, blanker, failure state underneath).
    error: Option<String>,
    /// The href the mouse is over, bottom-left over the page, as most browsers show it.
    hovered_link: Option<String>,
    /// `WKWebView.pageZoom`; shown in the toolbar when not 100%, and in the "More" menu.
    zoom: f64,
    /// Whether the toolbar shows it. Kept as it is while the "More" menu is open, so that the
    /// toolbar does not move under the menu while its zoom is clicked.
    zoom_in_toolbar: bool,
    /// The page is this many CSS pixels wide instead of the whole tab (the agent's
    /// `browser_resize`); shown in the toolbar, where a click ends it.
    page_width: Option<u32>,
    /// How wide the room for the page is, as last drawn.
    room: Rc<Cell<Pixels>>,
    downloads: Vec<Download>,
    /// A one-line result of the last "Clear cache" or "Fill in the form", or why a recording failed: shown briefly next to the "More" button.
    cache_notice: Option<(SharedString, Instant)>,
    clearing_cache: bool,
    /// The "More" dropdown is open (its button stays highlighted).
    menu_open: bool,
    /// "Add to Claude" is reading the page: its report is here until the screenshot is in.
    capturing: Option<PageReport>,
    /// The user is pointing at an element of the page for Claude ([`Self::pick_element`]).
    picking: Option<Task<()>>,
    /// What had the keyboard focus before, and gets it back when nothing is pointed at.
    focus_before_picking: Option<FocusHandle>,
    /// The form on the page is being filled in ([`Self::fill_form`]).
    filling: Option<Task<()>>,
    /// Where that runs. Kept: WebKit forgets a world nobody holds, and what was filled in with it.
    fill_world: Retained<WKContentWorld>,
    /// The page is being recorded ([`Self::record`]).
    recorder: Option<Recorder>,
    /// Takes the pictures, and then waits for the video.
    _recording: Option<Task<()>>,
    /// The agent makes the recording, and gets the video here once it asked for it.
    demo: Option<Option<oneshot::Sender<Result<PathBuf, String>>>>,
    /// The agent's video when it ended without being asked to (2 minutes, or the user stopped it).
    demo_ended: Option<Result<PathBuf, String>>,
    /// The seconds the toolbar shows while recording.
    recorded_seconds: u64,
    /// This tab plays a recording: its file, for the bar above it.
    recording_file: Option<PathBuf>,
    /// The first screenshot of this capture was blank and another one was asked for.
    snapshot_retried: bool,
    find_open: bool,
    find_query: Entity<InputState>,
    /// The last search (forward or backward) found nothing.
    find_no_match: bool,
    /// `WKWebView.find` needs macOS 13.3+; the action is a no-op otherwise (Cmd+F still reaches
    /// the page itself, which likely has nothing bound to it).
    can_find: bool,
    find_forward: Retained<WKFindConfiguration>,
    find_backward: Retained<WKFindConfiguration>,
    /// The text on the extensions' icons for this page, by id.
    badges: Vec<(&'static str, String)>,
    /// The page a password manager was opened on: agents are kept off it (see
    /// [`Self::holds_a_login`]).
    login_page: Option<String>,
    /// The frames in the page, each with a [`GUARD_SCRIPT`] of its own; some may be gone.
    frames: Rc<RefCell<Vec<Retained<WKFrameInfo>>>>,
    /// The user is about to log in on a page an agent ran a script in, which could listen along.
    script_warning: Option<ScriptWarning>,
    _subscriptions: Vec<Subscription>,
    _poll: Task<()>,
}

impl Drop for BrowserPanel {
    fn drop(&mut self) {
        extensions::tab_closed(&self.webview);
    }
}

impl BrowserPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mtm = MainThreadMarker::new().expect("the UI runs on the main thread");
        // The hover messages of every webview on this configuration (windows the page opens
        // share it) go to the webview that sent them (see `script_message`), so any delegate
        // can take them: this one reports nowhere else.
        let hover_handler = BrowserDelegate::new(mtm, mpsc::unbounded().0);
        // SAFETY: a fresh configuration, set up before any webview uses it.
        let configuration = unsafe {
            let configuration = WKWebViewConfiguration::new(mtm);
            // Already exists on a fresh configuration (`WKWebViewConfiguration` always carries
            // one); adding to it is enough, no `setUserContentController:` needed.
            let controller = configuration.userContentController();
            controller.addScriptMessageHandler_name(
                ProtocolObject::from_ref(&*hover_handler),
                &NSString::from_str(HOVER_HANDLER),
            );
            let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm),
                &NSString::from_str(&HOVER_SCRIPT.replace("HOVER_HANDLER", HOVER_HANDLER)),
                WKUserScriptInjectionTime::AtDocumentStart,
                true,
            );
            controller.addUserScript(&script);
            let console = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm),
                &NSString::from_str(&CONSOLE_SCRIPT.replace("MAX_LOG", &MAX_LOG.to_string())),
                WKUserScriptInjectionTime::AtDocumentStart,
                true,
            );
            controller.addUserScript(&console);
            let world = guard_world(mtm);
            controller.addScriptMessageHandler_contentWorld_name(ProtocolObject::from_ref(&*hover_handler), &world, &NSString::from_str(GUARD_HANDLER));
            let guard = WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
                WKUserScript::alloc(mtm),
                &NSString::from_str(GUARD_SCRIPT),
                WKUserScriptInjectionTime::AtDocumentStart,
                false,
                &world,
            );
            controller.addUserScript(&guard);
            extensions::attach(&configuration);
            // "Inspect Element" in the page's right-click menu, and the Web Inspector
            // (`show_inspector`). Not in the public API; Safari's Develop menu sets the same.
            let preferences = configuration.preferences();
            let _: () = msg_send![&*preferences, setValue: &*NSNumber::new_bool(true), forKey: &*NSString::from_str("developerExtrasEnabled")];
            configuration
        };
        let parts = WebViewParts::new(mtm, &configuration);
        Self::with_parts(parts, window, cx)
    }

    /// A tab for a window the page opened (`target="_blank"`, `window.open`, "Open Link in New
    /// Tab"): WebKit is already loading it.
    pub fn popup(parts: WebViewParts, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut panel = Self::with_parts(parts, window, cx);
        panel.loaded = true;
        panel
    }

    fn with_parts(parts: WebViewParts, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let WebViewParts { webview, delegate, sender, receiver: mut native_rx } = parts;
        let mtm = MainThreadMarker::from(&*webview);
        // SAFETY: `webview` is a live `NSView` owned by `self` for at least as long as the
        // `NativeView` handle below (both are dropped together), and is attached to no other
        // window.
        let native = unsafe {
            let ptr = Retained::as_ptr(&webview) as *mut c_void;
            NativeView::new(NonNull::new(ptr).expect("WKWebView is never null"), window, cx)
                .expect("macOS composites native views")
        };

        // A page could keep these keys for itself.
        native.reserve_action::<StopPointing>();
        native.reserve_action::<crate::PointAtElement>();
        native.reserve_action::<FillForm>();

        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Open a URL, e.g. localhost:3000"));
        let find_query = cx.new(|cx| InputState::new(window, cx).placeholder("Find on page"));
        let mut subscriptions = vec![cx.subscribe_in(&address, window, |this, _, event: &InputEvent, _window, cx| {
            match event {
                InputEvent::PressEnter { .. } => this.navigate(cx),
                // what is typed filters the pages offered
                InputEvent::Change if !this.loaded => cx.notify(),
                _ => {}
            }
        })];
        subscriptions.push(cx.observe_global::<PageHistory>(|this, cx| {
            if !this.loaded {
                cx.notify();
            }
        }));
        subscriptions.push(cx.subscribe_in(&find_query, window, |this, _, event: &InputEvent, _window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.find(false, cx);
            }
        }));

        let poll = cx.spawn_in(window, async move |this, cx| {
            let mut wait = POLL;
            loop {
                cx.background_executor().timer(wait).await;
                let shown = this.update_in(cx, |this, window, cx| {
                    // Who goes on elsewhere in the app is done pointing, and Escape means something
                    // else there. (A focus-out event does not come when the click that moves the
                    // focus also brings the window back to the front.)
                    if this.picking.is_some() && !this.native.focus_handle(cx).is_focused(window) && !this.focus.contains_focused(window, cx) {
                        this.stop_picking(false, window, cx);
                    }
                    // GPUI hides the view's container while it is not painted.
                    let shown = this.on_screen();
                    if shown {
                        crate::web_access::reachable(&this.webview);
                        this.sync_from_webview(window, cx);
                    }
                    shown
                });
                match shown {
                    Ok(shown) => wait = if shown { POLL } else { HIDDEN_POLL },
                    Err(_) => break,
                }
            }
        });
        let bridge = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = native_rx.next().await {
                if this.update_in(cx, |this, window, cx| this.handle_native_event(event, window, cx)).is_err() {
                    break;
                }
            }
        });

        let can_find = NSProcessInfo::processInfo()
            .isOperatingSystemAtLeastVersion(NSOperatingSystemVersion { majorVersion: 13, minorVersion: 3, patchVersion: 0 });
        // SAFETY: fresh, uniquely-owned configuration objects.
        let (find_forward, find_backward) = unsafe {
            let forward = WKFindConfiguration::new(mtm);
            forward.setWraps(true);
            let backward = WKFindConfiguration::new(mtm);
            backward.setWraps(true);
            backward.setBackwards(true);
            (forward, backward)
        };

        BrowserPanel {
            webview,
            badges: Vec::new(),
            login_page: None,
            frames: Rc::default(),
            script_warning: None,
            _delegate: delegate,
            sender,
            _bridge: bridge,
            focus: cx.focus_handle(),
            page_title: None,
            host: None,
            favicon: None,
            favicon_url: None,
            favicon_host: None,
            _favicon_fetch: None,
            place: None,
            noted: None,
            native,
            address,
            loaded: false,
            waiting: None,
            is_loading: false,
            loads: 0,
            spin: ui::Spin::default(),
            progress: 0.,
            can_go_back: false,
            can_go_forward: false,
            error: None,
            hovered_link: None,
            zoom: 1.0,
            zoom_in_toolbar: false,
            page_width: None,
            room: Rc::default(),
            downloads: Vec::new(),
            cache_notice: None,
            clearing_cache: false,
            menu_open: false,
            capturing: None,
            picking: None,
            focus_before_picking: None,
            filling: None,
            fill_world: fill_world(mtm),
            recorder: None,
            _recording: None,
            demo: None,
            demo_ended: None,
            recorded_seconds: 0,
            recording_file: None,
            snapshot_retried: false,
            find_open: false,
            find_query,
            find_no_match: false,
            can_find,
            find_forward,
            find_backward,
            _subscriptions: subscriptions,
            _poll: poll,
        }
    }

    /// A tab from the last run: shows its address, and loads it once the tab is looked at. A start
    /// with many tabs would load them all at once otherwise.
    pub fn restore(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |input, cx| input.set_value(url.clone(), window, cx));
        // SAFETY: a freshly built Foundation object used only for this call.
        self.host = NSURL::URLWithString(&NSString::from_str(&url)).and_then(|url| url.host()).map(|host| host.to_string());
        self.waiting = Some(url);
        cx.notify();
    }

    /// From here on the pages are noted for the workspace at `root`.
    pub fn keep_history(&mut self, root: PathBuf, worktree: PathBuf) {
        self.place = Some((root, worktree));
    }

    /// Notes the page shown in the history once it is in. Not only when WebKit has loaded one: many
    /// sites, and most of a CMS, go to the next page by script.
    fn note_page(&mut self, url: Option<&str>, cx: &mut Context<Self>) {
        let (Some(url), Some((root, worktree))) = (url, &self.place) else {
            return;
        };
        if self.is_loading || self.error.is_some() || !cx.has_global::<PageHistory>() {
            return;
        }
        let title = self.page_title.clone().unwrap_or_default();
        if self.noted.as_ref().is_some_and(|(known, name)| known == url && *name == title) {
            return;
        }
        page_history::visit(root, worktree, url, &title, cx);
        self.noted = Some((url.to_string(), title));
    }

    /// Loads the page of a restored tab, when that did not happen yet; whether it does now.
    pub fn load_waiting(&mut self, cx: &mut Context<Self>) -> bool {
        let waits = self.waiting.is_some();
        if waits {
            self.navigate(cx);
        }
        waits
    }

    /// The address to open this tab with at the next start; `None` for a tab without a page, and
    /// for one that only exists in this run (`about:blank`, `blob:`, an extension's own page).
    pub fn url_to_keep(&self, cx: &App) -> Option<String> {
        self.url(cx).filter(|url| can_keep(url))
    }

    /// What the tab shows: the page title, else the host, else "Browser".
    pub fn tab_title(&self) -> SharedString {
        self.page_title.clone().or_else(|| self.host.clone()).unwrap_or_else(|| "Browser".into()).into()
    }

    /// The page's icon for the tab; `None` shows the globe.
    pub fn favicon(&self) -> Option<Arc<Image>> {
        self.favicon.clone()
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
            .filter(|_| self.loaded || self.waiting.is_some())
    }

    /// The page shown, without the part after `#`.
    fn page(&self, cx: &App) -> Option<String> {
        self.url(cx).map(|url| url.split('#').next().unwrap_or_default().to_string())
    }

    /// A click on an extension's icon, at `x` in the window. A password manager first warns on a
    /// page an agent ran a script in.
    fn open_extension(&mut self, extension: &'static Extension, x: Pixels, cx: &mut Context<Self>) {
        if !extension.fills_logins {
            return self.show_extension(extension, x, cx);
        }
        // from now on, also while the warning is there
        self.login_page = self.page(cx);
        let scripted = self.ask_guard("return String(tandomGuard.scripted())", None);
        cx.spawn(async move |this, cx| {
            let scripted = matches!(scripted.await, Ok(Ok(answer)) if answer == "true");
            this.update(cx, |this, cx| {
                if scripted {
                    this.script_warning = Some(ScriptWarning::Extension(extension, x));
                    cx.notify();
                } else {
                    this.show_extension(extension, x, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn show_extension(&mut self, extension: &'static Extension, x: Pixels, cx: &mut Context<Self>) {
        extensions::click(extension, &self.webview, f64::from(f32::from(x)), cx);
    }

    /// The user goes on without loading the page again.
    fn ignore_script_warning(&mut self, cx: &mut Context<Self>) {
        if let Some(ScriptWarning::Extension(extension, x)) = self.script_warning.take() {
            self.show_extension(extension, x, cx);
        }
        cx.notify();
    }

    /// Runs `body` where [`GUARD_SCRIPT`] is, in the page itself or in one of its frames.
    fn ask_guard(&self, body: &str, frame: Option<&WKFrameInfo>) -> oneshot::Receiver<Result<String, String>> {
        let mtm = MainThreadMarker::new().expect("the UI runs on the main thread");
        call_js_in(&self.webview, &format!("{GUARD_SCRIPT}\n{body}"), frame, &guard_world(mtm))
    }

    /// An agent typed `text`, or pressed a key (then it is empty unless the key gives text): what
    /// is in the password fields now is its own.
    pub fn agent_typed(&self, text: &str) -> impl std::future::Future<Output = ()> + 'static {
        let told = self.ask_guard(&format!("tandomGuard.agentTyped({})", serde_json::Value::from(text)), None);
        async move {
            told.await.ok();
        }
    }

    /// An agent is about to run a script of its own in the page. It may stay there and listen, so
    /// the user is warned before logging in.
    pub fn agent_scripts(&self) -> impl std::future::Future<Output = ()> + 'static {
        let told = self.ask_guard("tandomGuard.script()", None);
        async move {
            told.await.ok();
        }
    }

    /// Whether a login may be filled in on this page: a password manager was opened here, or a
    /// password is filled in that no agent typed, also in a frame. An agent could read it out of
    /// the page. Also for the password manager's own pages.
    pub fn holds_a_login(&self, cx: &App) -> impl std::future::Future<Output = bool> + 'static {
        let page = self.page(cx);
        let opened = page.is_some() && self.login_page == page || page.as_deref().is_some_and(extensions::is_own_page);
        // without a password manager, only the user fills in a password that is not the page's own
        let any = extensions::running().iter().any(|extension| extension.fills_logins);
        let body = format!("return tandomGuard.id + ' ' + tandomGuard.holds({any})");
        let main = (!opened).then(|| self.ask_guard(&body, None));
        let asked: Vec<_> = if opened { Vec::new() } else { self.frames.borrow().iter().map(|frame| (frame.clone(), self.ask_guard(&body, Some(frame)))).collect() };
        let frames = self.frames.clone();
        async move {
            let Some(main) = main else { return true };
            let mut held = matches!(main.await, Ok(Ok(answer)) if answer.ends_with(" true"));
            // a frame that is gone does not answer, and one that loaded again is there twice
            let mut seen = std::collections::HashSet::new();
            for (frame, answer) in asked {
                let keep = match answer.await {
                    Ok(Ok(answer)) => {
                        held |= answer.ends_with(" true");
                        seen.insert(answer.split(' ').next().unwrap_or_default().to_string())
                    }
                    _ => false,
                };
                if !keep {
                    frames.borrow_mut().retain(|other| !std::ptr::eq(&**other, &*frame));
                }
            }
            held
        }
    }

    /// Puts `url` in the address bar and loads it.
    pub fn open_url(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |input, cx| input.set_value(url.to_string(), window, cx));
        self.navigate(cx);
    }

    /// Shows a local file (a PDF opened from the files panel): WebKit renders it with its own
    /// viewer.
    pub fn open_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy())).absoluteString() else {
            return;
        };
        self.open_url(&url.to_string(), window, cx);
    }

    /// Shows a local video in WebKit's own player, paused.
    pub fn open_video(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let mtm = MainThreadMarker::from(&*self.webview);
        // SAFETY: on the main thread, with freshly built objects; the configuration's controller is
        // this tab's own.
        unsafe {
            let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm),
                &NSString::from_str(PAUSED_VIDEO_SCRIPT),
                WKUserScriptInjectionTime::AtDocumentStart,
                true,
            );
            self.webview.configuration().userContentController().addUserScript(&script);
        }
        self.recording_file = tandom_core::recordings::is_recording(path).then(|| path.to_path_buf());
        self.open_file(path, window, cx);
    }

    fn navigate(&mut self, cx: &mut Context<Self>) {
        self.waiting = None;
        let typed = self.address.read(cx).value().trim().to_string();
        if typed.is_empty() {
            return;
        }
        if !typed.starts_with("file://") {
            self.recording_file = None;
        }
        // A file URL goes through `loadFileURL`: a plain request for one is refused by WebKit.
        // Read access is limited to that one file.
        if typed.starts_with("file://") {
            // SAFETY: see below.
            unsafe {
                let Some(url) = NSURL::URLWithString(&NSString::from_str(&typed)) else {
                    return;
                };
                self.webview.loadFileURL_allowingReadAccessToURL(&url, &url);
            }
            self.loaded = true;
            self.error = None;
            cx.notify();
            return;
        }
        // Local servers rarely have TLS: localhost and plain IP addresses default to http.
        let local = typed.starts_with("localhost")
            || typed.starts_with("127.")
            || typed.starts_with("0.0.0.0")
            || typed.split(['/', ':']).next().is_some_and(|host| host.ends_with(".test") || host.parse::<std::net::Ipv4Addr>().is_ok());
        let with_scheme = if tandom_core::dev_server::split_scheme(&typed).is_some() {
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
        self.error = None;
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
        self.load_again(false, cx);
    }

    /// Loads the page again; `fresh` asks the server for everything instead of using the cache.
    fn load_again(&mut self, fresh: bool, cx: &mut Context<Self>) {
        // SAFETY: see `navigate`.
        if unsafe { self.webview.URL() }.is_none() {
            // the first page never showed (nothing was listening): there is nothing to reload,
            // so ask for the address again
            self.navigate(cx);
        } else {
            // SAFETY: see `navigate`.
            unsafe {
                if fresh {
                    self.webview.reloadFromOrigin();
                } else {
                    self.webview.reload();
                }
            }
        }
        // Turns at once, before the next look at the webview says it is loading.
        self.spin.start();
        self.spin.stop(cx, |this| &mut this.spin);
        cx.notify();
    }

    /// The Web Inspector (console, elements, network), in a window of its own.
    /// WebKit has no public call for it; without one, "Inspect Element" in the page's
    /// right-click menu opens it too.
    fn show_inspector(&mut self, _: &ShowDevTools, _window: &mut Window, _cx: &mut Context<Self>) {
        // SAFETY: `_inspector` is only sent after the webview says it answers it; `show` is
        // the inspector's own method.
        unsafe {
            let answers: bool = msg_send![&*self.webview, respondsToSelector: sel!(_inspector)];
            if !answers {
                return;
            }
            let inspector: Option<Retained<AnyObject>> = msg_send![&*self.webview, _inspector];
            if let Some(inspector) = inspector {
                let _: () = msg_send![&*inspector, show];
            }
        }
    }

    fn zoom_in(&mut self, cx: &mut Context<Self>) {
        if let Some(&next) = ZOOM_STEPS.iter().find(|&&step| step > self.zoom + 1e-9) {
            self.set_zoom(next, cx);
        }
    }

    fn zoom_out(&mut self, cx: &mut Context<Self>) {
        if let Some(&next) = ZOOM_STEPS.iter().rev().find(|&&step| step < self.zoom - 1e-9) {
            self.set_zoom(next, cx);
        }
    }

    fn zoom_reset(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(1.0, cx);
    }

    fn set_zoom(&mut self, zoom: f64, cx: &mut Context<Self>) {
        self.zoom = zoom;
        // SAFETY: see `navigate`.
        unsafe { self.webview.setPageZoom(zoom) };
        cx.notify();
    }

    /// The "Clear cache" button: disk and memory caches only (not cookies or local storage, so a
    /// logged-in session survives it), then reloads so the effect is visible right away.
    /// Disk and memory caches only (not cookies or local storage, so a logged-in session
    /// survives it). The completion handler's thread is not documented, so, like the delegate's
    /// own callbacks, it only pushes a [`NativeEvent`] rather than touching `self` directly.
    fn clear_cache(&mut self, cx: &mut Context<Self>) {
        if self.clearing_cache {
            return;
        }
        self.clearing_cache = true;
        self.cache_notice = None;
        cx.notify();
        let mtm = MainThreadMarker::new().expect("the UI runs on the main thread");
        let sender = self.sender.clone();
        let completion = RcBlock::new(move || {
            sender.unbounded_send(NativeEvent::CacheCleared).ok();
        });
        // SAFETY: fresh Foundation objects and the default, already-live `WKWebsiteDataStore`.
        unsafe {
            let types = NSSet::from_slice(&[
                WKWebsiteDataTypeDiskCache,
                WKWebsiteDataTypeMemoryCache,
                WKWebsiteDataTypeOfflineWebApplicationCache,
            ]);
            WKWebsiteDataStore::defaultDataStore(mtm).removeDataOfTypes_modifiedSince_completionHandler(
                &types,
                &NSDate::distantPast(),
                &completion,
            );
        }
    }

    /// The cursor in the address bar with the address selected, to type another one over it.
    pub fn focus_address(&mut self, _: &FocusAddress, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.address.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.address.update(cx, |input, cx| input.select_all(window, cx));
    }

    /// The next or previous match; opens the find bar when there is nothing to look for yet.
    fn find_again(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_open || self.find_query.read(cx).value().trim().is_empty() {
            self.open_find(&FindOnPage, window, cx);
        }
        if self.find_open {
            self.find(backwards, cx);
        }
    }

    fn open_find(&mut self, _: &FindOnPage, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_find || !self.loaded {
            return;
        }
        self.find_open = true;
        self.find_no_match = false;
        let focus = self.find_query.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = false;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn find(&mut self, backwards: bool, cx: &mut Context<Self>) {
        let query = self.find_query.read(cx).value().trim().to_string();
        if query.is_empty() {
            return;
        }
        let config: &WKFindConfiguration = if backwards { &self.find_backward } else { &self.find_forward };
        let sender = self.sender.clone();
        let completion = RcBlock::new(move |result: NonNull<WKFindResult>| {
            // SAFETY: WebKit hands us a valid, live `WKFindResult` for the duration of this call.
            let found = unsafe { result.as_ref().matchFound() };
            sender.unbounded_send(NativeEvent::FindResult { found }).ok();
        });
        // SAFETY: `webview` is a live, uniquely-owned `WKWebView`; `config` outlives this call.
        unsafe {
            self.webview.findString_withConfiguration_completionHandler(&NSString::from_str(&query), Some(config), &completion);
        }
    }

    /// Re-reads the webview's own state. The address bar is only overwritten while it is not
    /// focused, so a redirect does not clobber what the user is typing.
    fn sync_from_webview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // SAFETY: see `navigate`.
        let (is_loading, can_go_back, can_go_forward, url, title, progress) = unsafe {
            (
                self.webview.isLoading(),
                self.webview.canGoBack(),
                self.webview.canGoForward(),
                self.webview.URL(),
                self.webview.title(),
                self.webview.estimatedProgress(),
            )
        };
        let mut changed = false;
        let title = title.map(|t| t.to_string()).filter(|t| !t.trim().is_empty());
        if self.page_title != title {
            self.page_title = title;
            changed = true;
        }
        let host = url.as_ref().and_then(|url| url.host()).map(|h| h.to_string());
        if self.host != host {
            if self.favicon_host != host {
                self.clear_favicon();
            }
            self.host = host;
            changed = true;
        }
        if self.is_loading != is_loading {
            self.is_loading = is_loading;
            if is_loading {
                self.loads += 1;
                self.spin.start();
            } else {
                self.spin.stop(cx, |this| &mut this.spin);
            }
            changed = true;
        }
        if (self.progress - progress).abs() > f64::EPSILON {
            self.progress = progress;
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
        // No URL yet: the first page is still on its way, or failed before it showed (nothing
        // listening there). The address asked for stays in the bar, so it can be read and retried.
        let text = url.and_then(|url| url.absoluteString()).map(|s| s.to_string()).filter(|s| !s.is_empty());
        self.note_page(text.as_deref(), cx);
        if let Some(text) = text.filter(|_| !self.address.read(cx).focus_handle(cx).is_focused(window)) {
            if self.address.read(cx).value().as_ref() != text {
                self.address.update(cx, |input, cx| input.set_value(text, window, cx));
                changed = true;
            }
        }
        let badges: Vec<_> = extensions::running().into_iter().map(|extension| (extension.id, extensions::badge(extension, &self.webview))).collect();
        if self.badges != badges {
            self.badges = badges;
            changed = true;
        }
        if self.cache_notice.as_ref().is_some_and(|(_, at)| at.elapsed() > NOTICE) {
            self.cache_notice = None;
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    fn handle_native_event(&mut self, event: NativeEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match event {
            NativeEvent::NavigationStarted => {
                self.error = None;
                if let Some(recorder) = &mut self.recorder {
                    recorder.load_started();
                }
                // the page that was pointed at is gone, and its script with it
                self.picking = None;
                self.focus_before_picking = None;
            }
            NativeEvent::NavigationCommitted => {
                self.login_page = None;
                self.script_warning = None;
                self.frames.borrow_mut().clear();
            }
            NativeEvent::Frame(frame) => self.frames.borrow_mut().push(frame),
            NativeEvent::LoginField => {
                if self.script_warning.is_none() {
                    let scripted = self.ask_guard("return String(tandomGuard.scripted())", None);
                    cx.spawn(async move |this, cx| {
                        if matches!(scripted.await, Ok(Ok(answer)) if answer == "true") {
                            this.update(cx, |this, cx| {
                                this.script_warning = Some(ScriptWarning::Field);
                                cx.notify();
                            })
                            .ok();
                        }
                    })
                    .detach();
                }
            }
            NativeEvent::NavigationFinished => {
                self.error = None;
                self.look_for_favicon();
            }
            NativeEvent::Favicon(href) => self.load_favicon(href, cx),
            NativeEvent::NavigationFailed(message) => self.error = Some(message),
            NativeEvent::Hover(href) => self.hovered_link = href,
            NativeEvent::Popup(parts) => cx.emit(BrowserEvent::Popup(Rc::new(RefCell::new(Some(parts))))),
            NativeEvent::Closed => cx.emit(BrowserEvent::Close),
            NativeEvent::Clicked(x, y) => {
                if let Some(recorder) = &mut self.recorder {
                    recorder.clicked(x, y);
                }
                return;
            }
            NativeEvent::Activated => cx.emit(BrowserEvent::Activate),
            NativeEvent::FindResult { found } => self.find_no_match = !found,
            NativeEvent::DownloadStarted { id, filename, path } => {
                self.downloads.insert(0, Download { id, filename, path, state: DownloadState::InProgress });
                self.downloads.truncate(MAX_DOWNLOADS);
            }
            NativeEvent::DownloadFinished { id } => {
                if let Some(download) = self.downloads.iter_mut().find(|d| d.id == id) {
                    download.state = DownloadState::Done;
                    quarantine(&download.path);
                }
            }
            NativeEvent::DownloadFailed { id, message } => {
                if let Some(download) = self.downloads.iter_mut().find(|d| d.id == id) {
                    download.state = DownloadState::Failed(message);
                }
            }
            NativeEvent::CacheCleared => {
                self.clearing_cache = false;
                self.cache_notice = Some(("Cache cleared".into(), Instant::now()));
            }
            NativeEvent::PageState(state) => {
                if self.capturing.is_some() {
                    self.capturing = Some(self.page_report(state.as_deref(), cx));
                    self.take_snapshot();
                }
            }
            NativeEvent::Snapshot(picture) => {
                // One flat colour (a PNG of it is tiny): most likely the page had not drawn
                // yet. Look once more a moment later; a page that really is blank stays so.
                let blank = picture.as_ref().is_some_and(|(_, data)| is_flat_png(data));
                if blank && self.capturing.is_some() && !self.snapshot_retried {
                    self.snapshot_retried = true;
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(CAPTURE_RETRY).await;
                        this.update(cx, |this, _| this.take_snapshot()).ok();
                    })
                    .detach();
                    return;
                }
                if let Some(report) = self.capturing.take() {
                    let mut captures = Vec::new();
                    if let Some((media_type, data)) = picture {
                        let extension = media_type.rsplit('/').next().unwrap_or("png");
                        captures.push(Capture::Image { name: format!("{}.{extension}", report.name), media_type: media_type.to_string(), data });
                    }
                    captures.push(Capture::Text { name: format!("{} page.md", report.name), text: report.text });
                    cx.emit(BrowserEvent::AddToClaude(captures));
                }
            }
        }
        cx.notify();
    }

    /// "Add to Claude": reads the page (its address, console and failed requests), takes a
    /// screenshot of what is in view and hands both to the Claude input ([`BrowserEvent`]).
    /// The answers come back as [`NativeEvent::PageState`], then [`NativeEvent::Snapshot`].
    fn add_to_claude(&mut self, cx: &mut Context<Self>) {
        if !self.loaded || self.capturing.is_some() {
            return;
        }
        self.capturing = Some(PageReport::default());
        self.snapshot_retried = false;
        cx.notify();
        // SAFETY: see `navigate`.
        if !unsafe { self.webview.isLoading() } {
            self.read_page();
            return;
        }
        // Still loading: a picture taken now would be of an empty page. Wait until it is in
        // (not forever: a page that keeps loading is captured as it is), and a moment more for
        // it to draw.
        cx.spawn(async move |this, cx| {
            for _ in 0..(CAPTURE_WAIT.as_millis() / POLL.as_millis()) {
                cx.background_executor().timer(POLL).await;
                // SAFETY: see `navigate`.
                if !this.update(cx, |this, _| unsafe { this.webview.isLoading() }).unwrap_or(false) {
                    break;
                }
            }
            cx.background_executor().timer(CAPTURE_SETTLE).await;
            this.update(cx, |this, _| this.read_page()).ok();
        })
        .detach();
    }

    /// "Point at an element": outlines what is under the mouse, and hands the element that is clicked
    /// to the Claude input, with a screenshot in which it is outlined. Again, or Escape: never mind;
    /// the keyboard focus then goes back to where it was, if `focus_back`.
    pub fn pick_element(&mut self, focus_back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking.is_some() {
            self.stop_picking(true, window, cx);
            return;
        }
        if !self.can_pick() {
            return;
        }
        let answer = self.call_js(PICK_SCRIPT);
        // The page gets the keys. Through GPUI: it does not let AppKit give them to a webview that
        // is not focused here as well.
        self.focus_before_picking = window.focused(cx).filter(|_| focus_back);
        window.focus(&self.native.focus_handle(cx), cx);
        self.picking = Some(cx.spawn_in(window, async move |this, cx| {
            let picked = answer.await.ok().and_then(Result::ok).and_then(|json| Picked::from_json(&json));
            let Some(picked) = picked else {
                this.update_in(cx, |this, window, cx| this.stop_picking(true, window, cx)).ok();
                return;
            };
            let Ok(picture) = this.update(cx, |this, _| this.screenshot()) else {
                return;
            };
            let picture = picture.await.ok().flatten();
            this.update(cx, |this, cx| {
                drop(this.call_js(PICK_END));
                this.picking = None;
                this.focus_before_picking = None;
                let name = format!("{} {}", page_name(&picked.url), picked.file_name());
                let mut captures = Vec::new();
                if let Some((media_type, data)) = picture {
                    let extension = media_type.rsplit('/').next().unwrap_or("png");
                    captures.push(Capture::Image { name: format!("{name}.{extension}"), media_type: media_type.to_string(), data });
                }
                captures.push(Capture::Text { name: format!("{name}.md"), text: picked.report() });
                cx.emit(BrowserEvent::AddToClaude(captures));
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Whether there is a page to point at an element of.
    pub fn can_pick(&self) -> bool {
        self.loaded && self.capturing.is_none()
    }

    /// Ends pointing at an element without one; with `focus_back` the keyboard focus goes back to
    /// where it was before, unless the user moved it since.
    fn stop_picking(&mut self, focus_back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking.take().is_none() {
            return;
        }
        drop(self.call_js(PICK_END));
        let before = self.focus_before_picking.take().filter(|_| focus_back);
        if let Some(before) = before.filter(|_| self.native.focus_handle(cx).is_focused(window)) {
            window.focus(&before, cx);
        }
        cx.notify();
    }

    /// "Fill in the form": puts made-up data in the fields of the form on the page ([`FILL_SCRIPT`]).
    /// Again: other data. What the user filled in stays. An agent can name the form with a CSS
    /// `selector`, and gets what was filled in; `None` when it can not be done now.
    pub fn fill_form(&mut self, selector: Option<&str>, cx: &mut Context<Self>) -> Option<oneshot::Receiver<Result<Filled, String>>> {
        if !self.can_fill() {
            return None;
        }
        let pause = if self.is_recording_demo() { FILL_PAUSE.as_millis() as u64 } else { 0 };
        let ask = serde_json::json!({ "selector": selector, "pause": pause });
        let answer = call_js_in(&self.webview, &format!("var ask = {ask};\n{FILL_SCRIPT}"), None, &self.fill_world);
        let (sender, receiver) = oneshot::channel();
        self.filling = Some(cx.spawn(async move |this, cx| {
            let filled = match answer.await {
                Ok(Ok(json)) => Filled::from_json(&json),
                _ => Err("The page went away while the form was filled in.".to_string()),
            };
            // The password is no secret: agents may go on using the page.
            if let Some(password) = filled.as_ref().ok().map(|filled| filled.password.clone()).filter(|password| !password.is_empty()) {
                if let Ok(told) = this.update(cx, |this, _| this.agent_typed(&password)) {
                    told.await;
                }
            }
            this.update(cx, |this, cx| {
                this.filling = None;
                let notice = filled.as_ref().map_or_else(|_| "The form could not be filled in".to_string(), |filled| filled.notice());
                this.cache_notice = Some((notice.into(), Instant::now()));
                cx.notify();
            })
            .ok();
            sender.send(filled).ok();
        }));
        cx.notify();
        Some(receiver)
    }

    fn can_fill(&self) -> bool {
        self.loaded && self.filling.is_none() && self.picking.is_none()
    }

    /// Asks the page what it is and what it logged ([`PAGE_STATE_SCRIPT`]).
    fn read_page(&self) {
        let sender = self.sender.clone();
        let completion = RcBlock::new(move |result: *mut AnyObject, _error: *mut NSError| {
            // SAFETY: WebKit hands a valid object, or nil, for the duration of this call.
            let state = unsafe { result.as_ref() }.and_then(|result| result.downcast_ref::<NSString>()).map(|state| state.to_string());
            sender.unbounded_send(NativeEvent::PageState(state)).ok();
        });
        // SAFETY: see `look_for_favicon`.
        unsafe { self.webview.evaluateJavaScript_completionHandler(&NSString::from_str(PAGE_STATE_SCRIPT), Some(&completion)) };
    }

    /// The report of the page for "Add to Claude", from what [`PAGE_STATE_SCRIPT`] said; the
    /// address and title come from the webview when the page ran no script.
    fn page_report(&self, state: Option<&str>, cx: &App) -> PageReport {
        let mut state = state.and_then(PageState::from_json).unwrap_or_default();
        if state.url.is_empty() {
            state.url = self.url(cx).unwrap_or_default();
        }
        if state.title.is_empty() {
            state.title = self.page_title.clone().unwrap_or_default();
        }
        page_report(&state, self.error.as_deref())
    }

    /// Takes a picture of the part of the page that is in view, at most [`SNAPSHOT_MAX_WIDTH`]
    /// pixels wide; it arrives as [`NativeEvent::Snapshot`].
    fn take_snapshot(&self) {
        let sender = self.sender.clone();
        self.snapshot_then(move |picture| {
            sender.unbounded_send(NativeEvent::Snapshot(picture)).ok();
        });
    }

    /// Takes a picture of the part of the page that is in view (see [`Self::take_snapshot`])
    /// and hands it to `done`, once.
    fn snapshot_then(&self, done: impl Fn(Option<(&'static str, Vec<u8>)>) + 'static) {
        let completion = RcBlock::new(move |image: *mut NSImage, _error: *mut NSError| {
            // SAFETY: WebKit hands a valid image, or nil, for the duration of this call.
            let picture = unsafe { image.as_ref() }.and_then(encode_snapshot);
            done(picture);
        });
        let mtm = MainThreadMarker::new().expect("the UI runs on the main thread");
        // SAFETY: `webview` is a live, uniquely-owned `WKWebView` in a window; the configuration
        // is fresh; the block outlives the call (WebKit retains it until it has run).
        #[allow(unused_unsafe)]
        unsafe {
            let configuration = WKSnapshotConfiguration::new(mtm);
            // The picture has the window's pixel density: a width in points that gives at most
            // the pixels wanted.
            let scale = self.webview.window().map(|window| window.backingScaleFactor()).unwrap_or(2.);
            let width = self.webview.bounds().size.width;
            if width * scale > SNAPSHOT_MAX_WIDTH {
                configuration.setSnapshotWidth(Some(&NSNumber::new_f64(SNAPSHOT_MAX_WIDTH / scale)));
            }
            self.webview.takeSnapshotWithConfiguration_completionHandler(Some(&configuration), &completion);
        }
    }

    /// Asks the page which icon it has; the answer comes back as [`NativeEvent::Favicon`].
    fn look_for_favicon(&self) {
        let sender = self.sender.clone();
        let completion = RcBlock::new(move |result: *mut AnyObject, _error: *mut NSError| {
            // SAFETY: WebKit hands a valid object, or nil, for the duration of this call.
            let href = unsafe { result.as_ref() }
                .and_then(|result| result.downcast_ref::<NSString>())
                .map(|href| href.to_string())
                .filter(|href| !href.is_empty());
            sender.unbounded_send(NativeEvent::Favicon(href)).ok();
        });
        // SAFETY: `webview` is a live, uniquely-owned `WKWebView`; the block outlives the call
        // (WebKit retains it until it has run).
        unsafe { self.webview.evaluateJavaScript_completionHandler(&NSString::from_str(FAVICON_SCRIPT), Some(&completion)) };
    }

    /// Fetches the icon at `href` off the main thread and shows it in the tab. The icon of the
    /// previous page stays up until the new one is in (most pages of a site share it).
    fn load_favicon(&mut self, href: Option<String>, cx: &mut Context<Self>) {
        // SAFETY: see `navigate`.
        self.favicon_host = unsafe { self.webview.URL() }.and_then(|url| url.host()).map(|h| h.to_string());
        if href == self.favicon_url {
            return;
        }
        self.favicon_url = href.clone();
        let Some(href) = href else {
            self.favicon = None;
            self._favicon_fetch = None;
            return;
        };
        let fetch = cx.background_executor().spawn(async move { fetch_favicon(&href) });
        self._favicon_fetch = Some(cx.spawn(async move |this, cx| {
            let favicon = fetch.await;
            this.update(cx, |this, cx| {
                this.favicon = favicon;
                cx.notify();
            })
            .ok();
        }));
    }

    fn clear_favicon(&mut self) {
        self.favicon = None;
        self.favicon_url = None;
        self.favicon_host = None;
        self._favicon_fetch = None;
    }

    fn dismiss_download(&mut self, id: usize, cx: &mut Context<Self>) {
        self.downloads.retain(|d| d.id != id);
        cx.notify();
    }

    // ----- for the agent's tools (`app_tools.rs`) ----------------------------------------

    /// Runs `body` in the page as the body of an async function (`return` gives the value,
    /// `await` works) and hands back the string it returned (empty for anything else), or
    /// what went wrong: a syntax error, an exception outside the body's own `try`.
    pub fn call_js(&self, body: &str) -> oneshot::Receiver<Result<String, String>> {
        let mtm = MainThreadMarker::new().expect("the UI runs on the main thread");
        // SAFETY: on the main thread.
        let world = unsafe { WKContentWorld::pageWorld(mtm) };
        call_js_in(&self.webview, body, None, &world)
    }

    /// A picture of the part of the page in view, as for "Add to Claude"; `None` when none
    /// could be taken.
    pub fn screenshot(&self) -> oneshot::Receiver<Option<(&'static str, Vec<u8>)>> {
        let (sender, receiver) = oneshot::channel();
        let sender = std::cell::Cell::new(Some(sender));
        self.snapshot_then(move |picture| {
            if let Some(sender) = sender.take() {
                let _ = sender.send(picture);
            }
        });
        receiver
    }

    /// What the page is like for the Checks tab: its address, whether it loaded, its console errors
    /// and failed requests since then.
    pub fn page_check(&self, cx: &App) -> impl std::future::Future<Output = PageCheck> + 'static {
        let state = self.call_js(&format!("return {}", PAGE_STATE_SCRIPT.trim_start()));
        let (url, load_error) = (self.url(cx).unwrap_or_default(), self.error.clone());
        async move {
            let state = state.await.ok().and_then(Result::ok).and_then(|json| PageState::from_json(&json)).unwrap_or_default();
            let of_kind = |kind: &str| state.entries.iter().filter(|entry| entry.kind == kind).map(|entry| entry.text.clone()).collect();
            PageCheck {
                errors: of_kind("error"),
                failed_requests: of_kind("network"),
                console: state.console,
                url: if state.url.is_empty() { url } else { state.url },
                title: state.title,
                load_error,
            }
        }
    }

    /// The webview is loading a page now (not as last polled).
    pub fn loading_now(&self) -> bool {
        // SAFETY: see `navigate`.
        unsafe { self.webview.isLoading() }
    }

    /// The failure the banner over the page shows, if any.
    pub fn load_error(&self) -> Option<String> {
        self.error.clone()
    }

    /// The page's title now; `None` when it has none.
    pub fn title_now(&self) -> Option<String> {
        // SAFETY: see `navigate`.
        unsafe { self.webview.title() }.map(|t| t.to_string()).filter(|t| !t.trim().is_empty())
    }

    /// The tab is drawn: GPUI hides the view while its tab or worktree is not shown.
    pub fn on_screen(&self) -> bool {
        match &self.recorder {
            // the page may be elsewhere meanwhile
            Some(recorder) => recorder.home_shown(),
            None => !self.webview.isHiddenOrHasHiddenAncestor(),
        }
    }

    // ----- recording ---------------------------------------------------------------------

    /// "Record this page" in the menu: the video opens in a tab once it is stopped.
    fn record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = tandom_core::api::local_time(tandom_core::api::history_now()).replace([' ', ':'], "-");
        if let Err(error) = self.start_recording(&format!("{name}.mp4"), Pointer::Mouse, window, cx) {
            self.recording_failed(&error);
        }
    }

    fn start_recording(&mut self, name: &str, pointer: Pointer, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let folder = self.place.as_ref().and_then(|(root, worktree)| tandom_core::recordings::folder(root, worktree)).ok_or("There is no Movies folder.")?;
        let (recorder, video) = Recorder::start(&self.webview, folder.join(name), pointer)?;
        self.recorder = Some(recorder);
        self.recorded_seconds = 0;
        self._recording = Some(cx.spawn_in(window, async move |this, cx| {
            while this.update_in(cx, |this, window, cx| this.record_picture(window, cx)).unwrap_or(false) {
                cx.background_executor().timer(page_recorder::FRAME).await;
            }
            let video = video.await.unwrap_or_else(|_| Err("The video could not be written.".into()));
            this.update(cx, |this, cx| {
                match (this.demo.take(), video) {
                    (Some(Some(agent)), video) => drop(agent.send(video)),
                    // it ended by itself: the agent hears of it when it stops it
                    (Some(None), video) => this.demo_ended = Some(video),
                    (None, Ok(path)) => cx.emit(BrowserEvent::Recorded(path)),
                    (None, Err(error)) => this.recording_failed(&error),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
        Ok(())
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self.recorder = None;
        cx.notify();
    }

    /// The agent's `browser_record`: starts its demo.
    pub fn record_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        if self.recorder.is_some() || self.demo.is_some() {
            return Err("This tab is being recorded already.".into());
        }
        self.start_recording(tandom_core::recordings::DEMO, Pointer::Agent, window, cx)?;
        self.demo = Some(None);
        self.demo_ended = None;
        Ok(())
    }

    /// Stops the agent's demo; the receiver gets the video. `None` when there is none.
    pub fn stop_demo(&mut self, cx: &mut Context<Self>) -> Option<oneshot::Receiver<Result<PathBuf, String>>> {
        let (sender, video) = oneshot::channel();
        if let Some(ended) = self.demo_ended.take() {
            sender.send(ended).ok();
        } else {
            *self.demo.as_mut()? = Some(sender);
            self.stop_recording(cx);
        }
        Some(video)
    }

    pub fn is_recording_demo(&self) -> bool {
        self.demo.is_some() && self.recorder.is_some()
    }

    /// The pointer in the agent's demo goes to this part of the page's width and height.
    pub fn point_demo(&mut self, x: f64, y: f64) {
        if let Some(recorder) = &mut self.recorder {
            recorder.point_at(x, y);
        }
    }

    /// The agent clicks there.
    pub fn click_demo(&mut self, x: f64, y: f64) {
        if let Some(recorder) = &mut self.recorder {
            recorder.clicked(x, y);
        }
    }

    fn recording_failed(&mut self, error: &str) {
        tandom_core::log::warn(&format!("recording a page: {error}"));
        self.cache_notice = Some((error.to_string().into(), Instant::now()));
    }

    /// Takes the next picture; false once the recording is over.
    fn record_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.recorder.as_ref().is_some_and(Recorder::is_over) {
            self.recorder = None;
            cx.notify();
        }
        let Some(recorder) = &mut self.recorder else {
            return false;
        };
        let came_back = recorder.tick();
        let seconds = recorder.elapsed().as_secs();
        if self.recorded_seconds != seconds {
            self.recorded_seconds = seconds;
            cx.notify();
        }
        if came_back && self.native.focus_handle(cx).is_focused(window) {
            if let Some(native_window) = self.webview.window() {
                native_window.makeFirstResponder(Some(&self.webview));
            }
        }
        true
    }

    /// Makes the page `width` CSS pixels wide, at most the tab; `None` for the whole tab.
    pub fn set_page_width(&mut self, width: Option<u32>, cx: &mut Context<Self>) {
        self.page_width = width;
        // The next frame lays the page out, but there is none while the window is covered or
        // minimized: the page gets its size at once. It stays in the middle.
        let room = f64::from(f32::from(self.room.get()));
        if room > 0. {
            let mut frame = self.webview.frame();
            let wide = width.map_or(room, |width| (f64::from(width) * self.zoom).min(room));
            frame.origin.x += (frame.size.width - wide) / 2.;
            frame.size.width = wide;
            self.webview.setFrame(frame);
        }
        cx.notify();
    }

    /// `back`, `forward` or `reload`; false when there is nowhere to go.
    pub fn go(&mut self, action: &str, cx: &mut Context<Self>) -> bool {
        // SAFETY: see `navigate`.
        match action {
            "back" if unsafe { self.webview.canGoBack() } => self.go_back(cx),
            "forward" if unsafe { self.webview.canGoForward() } => self.go_forward(cx),
            "reload" if self.loaded => self.reload(cx),
            _ => return false,
        }
        true
    }
}

impl BrowserPanel {
    /// Pages of the workspace to open again: address and title.
    fn offered(&self, query: &str, max: usize, cx: &App) -> Vec<(String, String)> {
        let (Some((root, worktree)), Some(history)) = (&self.place, cx.try_global::<PageHistory>()) else {
            return Vec::new();
        };
        history.pages.offer(root, worktree, query, max).into_iter().map(|page| (page.url.clone(), page.title.clone())).collect()
    }

    fn clear_history(&mut self, cx: &mut Context<Self>) {
        if let Some((root, _)) = &self.place {
            page_history::change(cx, |pages| {
                pages.clear(root);
                true
            });
            cx.notify();
        }
    }

    /// What a tab without a page shows: the pages opened in this workspace, filtered by what is
    /// typed in the address bar.
    fn render_history(&self, cx: &mut Context<Self>) -> AnyElement {
        let query = self.address.read(cx).value().trim().to_string();
        let pages = self.offered(&query, OFFERED_PAGES, cx);
        let none = pages.is_empty();
        let rows = pages.into_iter().enumerate().map(|(ix, (url, title))| {
            let short = SharedString::from(browser_history::short_address(&url).to_string());
            let name = if title.is_empty() { short.clone() } else { title.into() };
            let group = SharedString::from(format!("browser-page-{ix}"));
            let gone = url.clone();
            ui::clickable(ui::eid("browser-page", ix))
                .aria_label(format!("{name}, {short}"))
                .group(group.clone())
                .flex()
                .items_center()
                .gap(px(10.))
                .h(px(32.))
                .px(px(10.))
                .rounded(theme::radius())
                .cursor_pointer()
                .hover(|s| s.bg(theme::raised()))
                .child(ui::glyph(assets::ICON_GLOBE, theme::icon_size(), theme::muted()))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(div().max_w(relative(0.5)).min_w_0().truncate().text_size(small_size()).text_color(theme::muted()).child(short))
                .child(
                    ui::clickable(ui::eid("browser-page-remove", ix))
                        .aria_label("Remove from history")
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(18.))
                        .rounded(px(4.))
                        .invisible()
                        .group_hover(group, |s| s.visible())
                        .hover(|s| s.bg(theme::border_input()))
                        .explain("Remove from history")
                        .child(ui::glyph(assets::ICON_CLOSE, px(12.), theme::muted()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some((root, _)) = &this.place {
                                page_history::change(cx, |pages| {
                                    pages.remove(root, &gone);
                                    true
                                });
                            }
                        })),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_url(&url, window, cx);
                    // out of the address bar, which would keep this address while the page moves on
                    window.focus(&this.focus, cx);
                }))
        });
        div()
            .id("browser-history")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(640.))
                    .mx_auto()
                    .px(px(16.))
                    .py(px(24.))
                    .gap(px(2.))
                    .child(div().px(px(10.)).pb(px(6.)).text_size(small_size()).text_color(theme::muted()).child("Opened in this workspace"))
                    .children(rows)
                    .when(none, |list| {
                        list.child(div().px(px(10.)).text_color(theme::muted()).child("No page here matches. Press Return to open the address."))
                    }),
            )
            .into_any_element()
    }
}

/// Whether a tab with this address can be opened again in another run.
fn can_keep(url: &str) -> bool {
    match tandom_core::dev_server::split_scheme(url) {
        Some((scheme, _)) => ["http", "https", "file"].iter().any(|kept| scheme.eq_ignore_ascii_case(kept)),
        // typed without one ("localhost:3000"), and not loaded far enough to have got it
        None => !["about:", "data:", "blob:", "javascript:"].iter().any(|scheme| url.starts_with(scheme)),
    }
}

/// [`BrowserPanel::call_js`] in a frame (`None`: the page itself) and a JavaScript world.
fn call_js_in(webview: &WKWebView, body: &str, frame: Option<&WKFrameInfo>, world: &WKContentWorld) -> oneshot::Receiver<Result<String, String>> {
    let (sender, receiver) = oneshot::channel();
    let sender = std::cell::Cell::new(Some(sender));
    let completion = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
        let Some(sender) = sender.take() else {
            return;
        };
        // SAFETY: WebKit hands valid objects, or nil, for the duration of this call.
        let answer = match unsafe { error.as_ref() } {
            Some(error) => Err(script_error(error)),
            None => Ok(unsafe { result.as_ref() }
                .and_then(|result| result.downcast_ref::<NSString>())
                .map(|text| text.to_string())
                .unwrap_or_default()),
        };
        let _ = sender.send(answer);
    });
    // SAFETY: `webview` is a live `WKWebView`; the arguments are fresh Foundation objects;
    // the block outlives the call (WebKit retains it until it has run).
    unsafe {
        webview.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
            &NSString::from_str(body),
            None,
            frame,
            world,
            Some(&completion),
        );
    }
    receiver
}

/// What a script that failed in the page says: WebKit's message of the exception, else the
/// error's own description.
fn script_error(error: &NSError) -> String {
    let info = error.userInfo();
    let message = info
        .objectForKey(&NSString::from_str("WKJavaScriptExceptionMessage"))
        .and_then(|message| message.downcast::<NSString>().ok())
        .map(|message| message.to_string());
    message.unwrap_or_else(|| error.localizedDescription().to_string())
}

impl EventEmitter<BrowserEvent> for BrowserPanel {}

impl Focusable for BrowserPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// A screenshot as a file to attach: a PNG, or a JPEG when the PNG is over
/// [`SNAPSHOT_MAX_BYTES`] (a photo-heavy page). `None` when it could not be made.
fn encode_snapshot(image: &NSImage) -> Option<(&'static str, Vec<u8>)> {
    let bitmap = NSBitmapImageRep::imageRepWithData(&*image.TIFFRepresentation()?)?;
    let properties = NSDictionary::new();
    // SAFETY: an empty properties dictionary is valid for every file type.
    let png = unsafe { bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &properties) }?;
    if png.length() <= SNAPSHOT_MAX_BYTES {
        return Some(("image/png", png.to_vec()));
    }
    // SAFETY: as above.
    let jpeg = unsafe { bitmap.representationUsingType_properties(NSBitmapImageFileType::JPEG, &properties) }?;
    (jpeg.length() <= SNAPSHOT_MAX_BYTES).then(|| ("image/jpeg", jpeg.to_vec()))
}

/// Whether a PNG is (nearly) one flat colour, told from how small it is for its size: such a
/// picture packs to a thousandth of its pixels, a page with anything on it to far more.
pub fn is_flat_png(data: &[u8]) -> bool {
    // width and height follow the signature and the IHDR chunk's length and name
    let (Some(width), Some(height)) = (data.get(16..20), data.get(20..24)) else {
        return false;
    };
    let pixels = u64::from(u32::from_be_bytes([width[0], width[1], width[2], width[3]]))
        * u64::from(u32::from_be_bytes([height[0], height[1], height[2], height[3]]));
    pixels > 0 && (data.len() as u64) * 150 < pixels
}

/// What [`PAGE_STATE_SCRIPT`] says about the page.
#[derive(Debug, Default)]
struct PageState {
    url: String,
    title: String,
    width: f64,
    height: f64,
    scrolled: f64,
    page_height: f64,
    selection: String,
    /// The page ran [`CONSOLE_SCRIPT`], so `entries` is all it logged.
    console: bool,
    entries: Vec<LogEntry>,
    /// Older entries that fell out of the last [`MAX_LOG`].
    dropped: u64,
}

/// One line of a page's console, or a request of it that failed.
#[derive(Debug, Default)]
struct LogEntry {
    /// `debug`, `log`, `info`, `warn`, `error` or `network`.
    kind: String,
    text: String,
    /// How often in a row.
    count: u64,
    /// The time of day, `HH:MM:SS`.
    at: String,
}

impl PageState {
    /// Reads the JSON of [`PAGE_STATE_SCRIPT`]; what is missing or of another type is left empty.
    fn from_json(json: &str) -> Option<PageState> {
        let value: serde_json::Value = serde_json::from_str(json).ok()?;
        let text = |of: &serde_json::Value, key: &str| of.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let number = |key: &str| value.get(key).and_then(|v| v.as_f64()).unwrap_or_default();
        let entries = value.get("entries").and_then(|v| v.as_array()).map(Vec::as_slice).unwrap_or_default();
        Some(PageState {
            url: text(&value, "url"),
            title: text(&value, "title"),
            width: number("width"),
            height: number("height"),
            scrolled: number("scrolled"),
            page_height: number("pageHeight"),
            selection: text(&value, "selection"),
            console: value.get("console").and_then(|v| v.as_bool()).unwrap_or_default(),
            entries: entries
                .iter()
                .map(|entry| LogEntry {
                    kind: text(entry, "kind"),
                    text: text(entry, "text"),
                    count: entry.get("count").and_then(|v| v.as_u64()).unwrap_or(1),
                    at: text(entry, "at"),
                })
                .collect(),
            dropped: value.get("dropped").and_then(|v| v.as_u64()).unwrap_or_default(),
        })
    }
}

/// What "Add to Claude" says about a page.
#[derive(Debug, Default, PartialEq)]
struct PageReport {
    /// What its attachments are called: the site ("localhost:5173"), or the file.
    name: String,
    /// Markdown: the address, title and size of the page, its console and failed requests, and
    /// the text selected on it.
    text: String,
}

/// The report of a page: see [`PageReport`]. `load_error` is the failure the browser shows
/// over the page, if any.
fn page_report(state: &PageState, load_error: Option<&str>) -> PageReport {
    use std::fmt::Write as _;
    let mut text = String::from("# Page in Tandom's browser\n\nWhat the user is looking at. A screenshot of the part in view comes with it.\n\n");
    let _ = writeln!(text, "- URL: {}", if state.url.is_empty() { "(none)" } else { &state.url });
    if !state.title.trim().is_empty() {
        let _ = writeln!(text, "- Title: {}", state.title.trim());
    }
    if state.width > 0. && state.height > 0. {
        let _ = write!(text, "- In view: {} × {} px", state.width.round(), state.height.round());
        if state.page_height > state.height + 1. {
            let _ = write!(text, ", scrolled to {} of a page {} px high", state.scrolled.round(), state.page_height.round());
        }
        text.push('\n');
    }
    if let Some(error) = load_error {
        let _ = writeln!(text, "- The page failed to load: {error}");
    }
    text.push_str("\n## Console and failed requests\n\n");
    if !state.console {
        text.push_str("The page's console could not be read.\n");
    } else if state.entries.is_empty() {
        text.push_str("Nothing was logged and no request failed since the page loaded.\n");
    } else {
        let count = state.entries.len();
        let _ = write!(text, "{count} {} since the page loaded, oldest first", if count == 1 { "entry" } else { "entries" });
        if state.dropped > 0 {
            let _ = write!(text, " ({} older ones are not kept)", state.dropped);
        }
        text.push_str(".\n\n```text\n");
        for entry in &state.entries {
            let times = if entry.count > 1 { format!("  (×{})", entry.count) } else { String::new() };
            // a fence in the text must not end the block
            let line = entry.text.replace("```", "'''");
            let _ = writeln!(text, "{} {:<7} {}{times}", entry.at, entry.kind, line.trim_end());
        }
        text.push_str("```\n");
    }
    let selection = state.selection.trim();
    if !selection.is_empty() {
        text.push_str("\n## Selected on the page\n\n");
        for line in selection.lines() {
            let _ = writeln!(text, "> {line}");
        }
    }
    PageReport { name: page_name(&state.url), text }
}

/// What [`FILL_SCRIPT`] did.
pub struct Filled {
    filled: usize,
    /// The password it filled in, empty without one.
    password: String,
    /// The names of the required fields that are still empty or not right.
    left: Vec<String>,
    /// The name of each field and what it got.
    fields: Vec<(String, String)>,
}

impl Filled {
    fn from_json(json: &str) -> Result<Filled, String> {
        let value: serde_json::Value = serde_json::from_str(json).map_err(|_| "The page gave no answer.")?;
        if let Some(error) = value["error"].as_str() {
            return Err(error.to_string());
        }
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
        let list = |name: &str| value[name].as_array().cloned().unwrap_or_default();
        Ok(Filled {
            filled: value["filled"].as_u64().unwrap_or_default() as usize,
            password: text(&value["password"]),
            left: list("left").iter().map(text).collect(),
            fields: list("fields").iter().map(|field| (text(&field[0]), text(&field[1]))).collect(),
        })
    }

    /// What an agent is told.
    pub fn report(&self) -> String {
        let mut text = match self.filled {
            0 => "There was no empty field to fill in.".to_string(),
            1 => "Filled in 1 field. The form is not sent yet.".to_string(),
            n => format!("Filled in {n} fields. The form is not sent yet."),
        };
        for (name, value) in &self.fields {
            let value = if value.is_empty() { "(empty)".to_string() } else { value.replace('\n', " ") };
            text.push_str(&format!("\n- {name}: {value}"));
        }
        if !self.left.is_empty() {
            text.push_str(&format!("\nRequired, and still empty or not right: {}.", self.left.join(", ")));
        }
        text
    }

    fn notice(&self) -> String {
        let fields = |n: usize| format!("{n} field{}", if n == 1 { "" } else { "s" });
        match (self.filled, self.left.len()) {
            (0, 0) => "No empty fields to fill in".to_string(),
            (0, left) => format!("{} left for you", fields(left)),
            (filled, 0) => format!("Filled in {}", fields(filled)),
            (filled, left) => format!("Filled in {}, {left} left for you", fields(filled)),
        }
    }
}

/// The element the user pointed at, as `browser_pick.js` describes it.
#[derive(Debug, Default)]
struct Picked {
    url: String,
    /// `button#save`, `div.card`.
    name: String,
    selector: String,
    /// The web component whose shadow root it is in.
    inside: String,
    /// Its source file or component, when a development build tells.
    component: String,
    text: String,
    /// Left, top, width, height, and the size of the view.
    place: [i64; 6],
    styles: Vec<(String, String)>,
    html: String,
}

impl Picked {
    /// `None` for the empty answer of a user who thought better of it.
    fn from_json(json: &str) -> Option<Picked> {
        let value: serde_json::Value = serde_json::from_str(json).ok()?;
        let text = |key: &str| value.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let number = |key: &str| value.get(key).and_then(|v| v.as_f64()).unwrap_or_default().round() as i64;
        let styles = value.get("styles").and_then(|v| v.as_object());
        Some(Picked {
            url: text("url"),
            name: text("name"),
            selector: Some(text("selector")).filter(|selector| !selector.is_empty())?,
            inside: text("inside"),
            component: text("component"),
            text: text("text"),
            place: ["x", "y", "width", "height", "viewWidth", "viewHeight"].map(number),
            styles: styles.into_iter().flatten().filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_string()))).collect(),
            html: text("html"),
        })
    }

    /// Its name, for a file.
    fn file_name(&self) -> String {
        let name: String = self.name.chars().map(|c| if c.is_alphanumeric() || "#.-_".contains(c) { c } else { '-' }).take(40).collect();
        if name.is_empty() { "element".into() } else { name }
    }

    fn report(&self) -> String {
        use std::fmt::Write as _;
        // from the page: on one line, and never the end of a block
        let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ").replace('`', "'");
        let mut text = String::from("# Element the user points at in Tandom's browser\n\nThe question is about this element. It is outlined in orange in the screenshot that comes with it; the outline is not part of the page.\n\n");
        let _ = writeln!(text, "- Element: `{}`", line(&self.name));
        let _ = writeln!(text, "- Selector: `{}`", line(&self.selector));
        if !self.inside.is_empty() {
            let _ = writeln!(text, "- In the shadow root of: `{}`", line(&self.inside));
        }
        if !self.component.is_empty() {
            let _ = writeln!(text, "- Comes from: `{}`", line(&self.component));
        }
        let _ = writeln!(text, "- Page: {}", line(&self.url));
        let [x, y, width, height, view_width, view_height] = self.place;
        let _ = writeln!(text, "- Place: {width} × {height} px at {x}, {y} in a view of {view_width} × {view_height}");
        if !self.text.is_empty() {
            let _ = writeln!(text, "- Text: {}", line(&self.text));
        }
        if !self.styles.is_empty() {
            text.push_str("\n## Computed style\n\n```css\n");
            for (name, value) in &self.styles {
                let _ = writeln!(text, "{}: {};", line(name), line(value));
            }
            text.push_str("```\n");
        }
        let _ = writeln!(text, "\n## HTML\n\n```html\n{}\n```", self.html.replace("```", "'''"));
        text
    }
}

/// What a page's attachments are called: the host with its port ("localhost:5173"), the name
/// of a local file, else "page".
fn page_name(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let path_start = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let name = if scheme == "file" {
        let path = rest.split(['?', '#']).next().unwrap_or_default();
        path.trim_end_matches('/').rsplit('/').next().unwrap_or_default()
    } else {
        // without `user:password@`
        rest[..path_start].rsplit('@').next().unwrap_or_default()
    };
    if name.is_empty() { "page".to_string() } else { name.to_string() }
}

/// Reads the icon at `href` (http, https or data URL; a page must not have us read a file). `None` when it cannot be read or
/// is not an image (a server's 404 page for a missing `/favicon.ico`). Blocks: run it off the
/// main thread.
fn fetch_favicon(href: &str) -> Option<Arc<Image>> {
    let url = NSURL::URLWithString(&NSString::from_str(href))?;
    let scheme = url.scheme()?.to_string().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "data") {
        return None;
    }
    let data = NSData::dataWithContentsOfURL(&url)?;
    if data.length() > MAX_FAVICON_BYTES {
        return None;
    }
    let bytes = data.to_vec();
    let format = sniff_image_format(&bytes)?;
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

/// The image format of `bytes` by their first bytes, as a server's content type for an icon
/// is often wrong or missing.
fn sniff_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    let format = match bytes {
        [0x89, b'P', b'N', b'G', ..] => ImageFormat::Png,
        [0xFF, 0xD8, 0xFF, ..] => ImageFormat::Jpeg,
        [b'G', b'I', b'F', b'8', ..] => ImageFormat::Gif,
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => ImageFormat::Webp,
        [0, 0, 1, 0, ..] => ImageFormat::Ico,
        [b'B', b'M', ..] => ImageFormat::Bmp,
        _ => {
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_ascii_lowercase();
            let head = head.trim_start_matches('\u{feff}').trim_start();
            if (head.starts_with("<svg") || head.starts_with("<?xml") || head.starts_with("<!--")) && head.contains("<svg") {
                ImageFormat::Svg
            } else {
                return None;
            }
        }
    };
    Some(format)
}

/// A destination in the user's Downloads folder for `filename`, de-duplicated like Finder
/// ("site (2).zip", "site (3).zip", ...). `None` when there is nowhere to put it.
fn unique_download_path(filename: &str) -> Option<PathBuf> {
    let dir = dirs::download_dir().or_else(dirs::home_dir)?;
    let filename = &download_name(filename);
    let path = Path::new(filename);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("download");
    let ext = path.extension().and_then(|s| s.to_str());
    let mut candidate = dir.join(filename);
    let mut attempt = 1;
    // also a link that points nowhere: writing would follow it
    while candidate.symlink_metadata().is_ok() {
        attempt += 1;
        let name = match ext {
            Some(ext) => format!("{stem} ({attempt}).{ext}"),
            None => format!("{stem} ({attempt})"),
        };
        candidate = dir.join(name);
    }
    Some(candidate)
}

/// The name a server suggests as one plain, visible file name: no folders in it, not hidden.
fn download_name(suggested: &str) -> String {
    let last = suggested.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = last.chars().filter(|c| !c.is_control()).map(|c| if c == ':' { '-' } else { c }).collect();
    let name = name.trim().trim_start_matches('.').trim();
    if name.is_empty() { "download".into() } else { name.into() }
}

/// Marks a downloaded file as coming from the internet, as every browser does, so macOS checks an
/// app or script in it before it runs. WebKit leaves that to the app. A mark that is there stays.
fn quarantine(path: &Path) {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let value = format!("0081;{now:08x};Tandom;");
    // SAFETY: both names are NUL-terminated and `value` is valid for its length.
    unsafe {
        libc::setxattr(path.as_ptr(), c"com.apple.quarantine".as_ptr(), value.as_ptr().cast(), value.len(), 0, libc::XATTR_CREATE);
    }
}

/// The zoom of the page in the menu: a row like the others, with a minus and a plus at its end. A
/// click on the percentage between them goes back to 100%. The menu stays open and nothing in it
/// moves. The row itself can not be chosen, only what is in it, so it counts as disabled.
fn zoom_item(view: Entity<BrowserPanel>) -> PopupMenuItem {
    PopupMenuItem::element(move |window, cx| {
        // read here and not when the menu opens, so that it follows the clicks
        let zoom = view.read(cx).zoom;
        let can_zoom_in = zoom < ZOOM_STEPS[ZOOM_STEPS.len() - 1] - 1e-9;
        let can_zoom_out = zoom > ZOOM_STEPS[0] + 1e-9;
        let zoomed = (zoom - 1.).abs() > 1e-9;
        // lower than a row of the menu, so that this one is as high as the others
        let button = |id: &'static str, name: &'static str, enabled: bool, run: fn(&mut BrowserPanel, &mut Context<BrowserPanel>)| {
            ui::fade_row(id, theme::selected_raised())
                .aria_label(name)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(theme::radius_row())
                .unusable(!enabled)
                .when(enabled, |b| {
                    b.cursor_pointer().on_click(window.listener_for(&view, move |this: &mut BrowserPanel, _: &ClickEvent, _, cx| run(this, cx)))
                })
        };
        let sign = |icon, enabled: bool| ui::glyph(icon, px(12.), theme::text_soft()).when(!enabled, |icon| icon.opacity(0.4));
        h_flex()
            .flex_1()
            .text_color(theme::text())
            .child(div().flex_1().child("Zoom"))
            .child(
                h_flex()
                    .flex_none()
                    // the plus itself, not the room around it, ends where the shortcuts end
                    .mr(px(-5.))
                    .child(button("browser-menu-zoom-out", "Zoom out", can_zoom_out, BrowserPanel::zoom_out).child(sign(assets::ICON_MINUS, can_zoom_out)))
                    .child(
                        button("browser-menu-zoom-reset", "Reset zoom to 100%", zoomed, BrowserPanel::zoom_reset)
                            .w(px(46.))
                            .text_color(if zoomed { theme::text() } else { theme::muted() })
                            .when(zoomed, |b| b.explain("Reset zoom to 100%"))
                            .child(format!("{:.0}%", zoom * 100.)),
                    )
                    .child(button("browser-menu-zoom-in", "Zoom in", can_zoom_in, BrowserPanel::zoom_in).child(sign(assets::ICON_PLUS, can_zoom_in))),
            )
    })
    .icon(Icon::empty().path(assets::ICON_ZOOM_IN).text_color(theme::text()))
    .accessibility_label("Zoom")
    .disabled(true)
}

/// Domains/codes WebKit reports that are not real failures: the user clicked away before a page
/// finished loading (`NSURLErrorCancelled`), or the navigation was handed off to a download
/// (WebKit cancels the "page load" and reports it this way: 102), or a video or audio file went to
/// WebKit's own player (204, also when it plays).
fn is_benign_navigation_error(domain: &str, code: isize) -> bool {
    (domain == "NSURLErrorDomain" && code == -999) || (domain == "WebKitErrorDomain" && matches!(code, 102 | 204))
}

/// The alert for a page's `alert`, `confirm` or `prompt`: the site that asks as the title (a
/// page can not pass itself off as Tandom), its text below, and `buttons`.
fn page_alert(mtm: MainThreadMarker, frame: &WKFrameInfo, message: &NSString, buttons: &[&str]) -> Retained<NSAlert> {
    // SAFETY: `frame` is valid for the duration of the delegate call this runs in.
    let host = unsafe { frame.request() }.URL().and_then(|url| url.host()).map(|host| host.to_string());
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&match host {
        Some(host) if !host.is_empty() => format!("{host} says"),
        _ => "This page says".to_string(),
    }));
    alert.setInformativeText(message);
    for button in buttons {
        alert.addButtonWithTitle(&NSString::from_str(button));
    }
    alert
}

/// Shows `alert` as a sheet on the webview's window (modal when it has none) and hands the
/// button pressed to `done`.
fn run_sheet(web_view: &WKWebView, alert: &NSAlert, done: impl Fn(NSModalResponse) + 'static) {
    match web_view.window() {
        Some(window) => alert.beginSheetModalForWindow_completionHandler(&window, Some(&RcBlock::new(done))),
        None => done(alert.runModal()),
    }
}

pub struct WebViewIvars {
    /// Where the page's hover messages go ([`NativeEvent::Hover`]).
    sender: mpsc::UnboundedSender<NativeEvent>,
    /// The link the mouse is over, for the right-click menu's "Open Link in Default Browser".
    hovered: RefCell<Option<String>>,
}

define_class!(
    // SAFETY: `WKWebView` may be subclassed; `TandomWebView` only adds to the right-click menu,
    // tells of clicks and does not implement `Drop`.
    #[unsafe(super(WKWebView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = WebViewIvars]
    pub struct TandomWebView;

    impl TandomWebView {
        /// WebKit's menu, with "New Window" read as "New Tab" (they open as tabs) and "Open
        /// Link in Default Browser" after the link's Open items.
        #[unsafe(method(willOpenMenu:withEvent:))]
        fn will_open_menu(&self, menu: &NSMenu, event: &NSEvent) {
            // SAFETY: the method WebKit itself implements, with the arguments it was given.
            let _: () = unsafe { msg_send![super(self), willOpenMenu: menu, withEvent: event] };
            self.adjust_menu(menu);
        }

        /// Tells where, for the circle in a recording; the page gets the click as always.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let (at, size) = (self.convertPoint_fromView(event.locationInWindow(), None), self.bounds().size);
            if size.width > 0. && size.height > 0. {
                let y = if self.isFlipped() { at.y } else { size.height - at.y };
                self.ivars().sender.unbounded_send(NativeEvent::Clicked(at.x / size.width, y / size.height)).ok();
            }
            // SAFETY: the method WebKit itself implements, with the argument it was given.
            let _: () = unsafe { msg_send![super(self), mouseDown: event] };
        }

        #[unsafe(method(tandomOpenLinkInDefaultBrowser:))]
        fn open_in_default_browser(&self, item: &NSMenuItem) {
            let url = item.representedObject().and_then(|object| object.downcast::<NSString>().ok());
            if let Some(url) = url.and_then(|url| NSURL::URLWithString(&url)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }
    }

    unsafe impl NSObjectProtocol for TandomWebView {}

    /// A tab, to browser extensions (`extensions.rs`).
    unsafe impl WKWebExtensionTab for TandomWebView {
        #[unsafe(method_id(windowForWebExtensionContext:))]
        fn extension_window(&self, _context: &WKWebExtensionContext) -> Option<Retained<ProtocolObject<dyn WKWebExtensionWindow>>> {
            extensions::window()
        }

        #[unsafe(method_id(webViewForWebExtensionContext:))]
        fn extension_webview(&self, _context: &WKWebExtensionContext) -> Option<Retained<WKWebView>> {
            Some(Retained::into_super(self.retain()))
        }

        #[unsafe(method(activateForWebExtensionContext:completionHandler:))]
        fn extension_activates(&self, _context: &WKWebExtensionContext, done: &block2::DynBlock<dyn Fn(*mut NSError)>) {
            self.ivars().sender.unbounded_send(NativeEvent::Activated).ok();
            done.call((std::ptr::null_mut(),));
        }

        #[unsafe(method(closeForWebExtensionContext:completionHandler:))]
        fn extension_closes(&self, _context: &WKWebExtensionContext, done: &block2::DynBlock<dyn Fn(*mut NSError)>) {
            self.ivars().sender.unbounded_send(NativeEvent::Closed).ok();
            done.call((std::ptr::null_mut(),));
        }
    }
);

impl TandomWebView {
    /// Opens `url` in a new tab, in a webview on `configuration`.
    pub fn open_in_new_tab(&self, url: &NSURL, configuration: &WKWebViewConfiguration) -> Retained<Self> {
        let parts = WebViewParts::new(MainThreadMarker::from(self), configuration);
        let webview = parts.webview.clone();
        // SAFETY: a fresh webview, on the main thread.
        unsafe { webview.loadRequest(&NSURLRequest::requestWithURL(url)) };
        self.ivars().sender.unbounded_send(NativeEvent::Popup(parts)).ok();
        webview
    }

    fn new(mtm: MainThreadMarker, configuration: &WKWebViewConfiguration, sender: mpsc::UnboundedSender<NativeEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(WebViewIvars { sender, hovered: RefCell::new(None) });
        // SAFETY: `WKWebView`'s designated initializer.
        unsafe { msg_send![super(this), initWithFrame: CGRect::default(), configuration: configuration] }
    }

    fn adjust_menu(&self, menu: &NSMenu) {
        let mtm = MainThreadMarker::from(self);
        let mut link_item = None;
        for item in menu.itemArray().iter() {
            let id = item.identifier().map(|id| id.to_string()).unwrap_or_default();
            let renamed = match id.as_str() {
                "WKMenuItemIdentifierOpenLinkInNewWindow" => Some("Open Link in New Tab"),
                "WKMenuItemIdentifierOpenImageInNewWindow" => Some("Open Image in New Tab"),
                "WKMenuItemIdentifierOpenMediaInNewWindow" => Some("Open Video in New Tab"),
                "WKMenuItemIdentifierOpenFrameInNewWindow" => Some("Open Frame in New Tab"),
                _ => None,
            };
            if let Some(title) = renamed {
                item.setTitle(&NSString::from_str(title));
            }
            if id == "WKMenuItemIdentifierOpenLinkInNewWindow" {
                link_item = Some(item.clone());
            }
        }
        let Some(after) = link_item else {
            return;
        };
        let Some(url) = self.ivars().hovered.borrow().clone() else {
            return;
        };
        // SAFETY: a fresh menu item; its target is this view, which outlives the open menu.
        unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Open Link in Default Browser"),
                Some(sel!(tandomOpenLinkInDefaultBrowser:)),
                &NSString::new(),
            );
            item.setTarget(Some(self));
            item.setRepresentedObject(Some(&NSString::from_str(&url)));
            menu.insertItem_atIndex(&item, menu.indexOfItem(&after) + 1);
        }
    }
}

struct DelegateIvars {
    sender: mpsc::UnboundedSender<NativeEvent>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements and `BrowserDelegate` does not
    // implement `Drop`. `WKNavigationDelegate`, `WKUIDelegate`, `WKDownloadDelegate` and
    // `WKScriptMessageHandler` all require `MainThreadOnly`, which this class provides.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    struct BrowserDelegate;

    unsafe impl NSObjectProtocol for BrowserDelegate {}

    unsafe impl WKNavigationDelegate for BrowserDelegate {
        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start_provisional_navigation(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.ivars().sender.unbounded_send(NativeEvent::NavigationStarted).ok();
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit_navigation(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.ivars().sender.unbounded_send(NativeEvent::NavigationCommitted).ok();
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish_navigation(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.ivars().sender.unbounded_send(NativeEvent::NavigationFinished).ok();
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional_navigation(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>, error: &NSError) {
            self.report_failure(error);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail_navigation(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>, error: &NSError) {
            self.report_failure(error);
        }

        /// `<a download>`, "Download Linked File", and similar: WebKit already knows this
        /// navigation should become a download before it ever sees a response.
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_navigation_action(
            &self,
            _web_view: &WKWebView,
            navigation_action: &WKNavigationAction,
            decision_handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // SAFETY: `navigation_action` is valid for the duration of this call.
            let policy =
                if unsafe { navigation_action.shouldPerformDownload() } { WKNavigationActionPolicy::Download } else { WKNavigationActionPolicy::Allow };
            decision_handler.call((policy,));
        }

        /// A direct navigation to a file the webview cannot render itself (a zip, an installer,
        /// ...) becomes a download too, the same as a real browser.
        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_navigation_response(
            &self,
            _web_view: &WKWebView,
            navigation_response: &WKNavigationResponse,
            decision_handler: &block2::DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            // SAFETY: `navigation_response` is valid for the duration of this call.
            let policy = if unsafe { navigation_response.canShowMIMEType() } {
                WKNavigationResponsePolicy::Allow
            } else {
                WKNavigationResponsePolicy::Download
            };
            decision_handler.call((policy,));
        }

        #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
        fn navigation_action_became_download(&self, _web_view: &WKWebView, _navigation_action: &WKNavigationAction, download: &WKDownload) {
            self.own_download(download);
        }

        #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
        fn navigation_response_became_download(&self, _web_view: &WKWebView, _navigation_response: &WKNavigationResponse, download: &WKDownload) {
            self.own_download(download);
        }
    }

    unsafe impl WKDownloadDelegate for BrowserDelegate {
        #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
        fn decide_destination(
            &self,
            download: &WKDownload,
            _response: &NSURLResponse,
            suggested_filename: &NSString,
            completion_handler: &block2::DynBlock<dyn Fn(*mut NSURL)>,
        ) {
            let id = download as *const WKDownload as usize;
            let suggested = suggested_filename.to_string();
            match unique_download_path(&suggested) {
                Some(path) => {
                    self.ivars()
                        .sender
                        .unbounded_send(NativeEvent::DownloadStarted { id, filename: suggested, path: path.clone() })
                        .ok();
                    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
                    completion_handler.call((Retained::autorelease_ptr(url),));
                }
                None => completion_handler.call((std::ptr::null_mut(),)),
            }
        }

        #[unsafe(method(downloadDidFinish:))]
        fn download_did_finish(&self, download: &WKDownload) {
            let id = download as *const WKDownload as usize;
            self.ivars().sender.unbounded_send(NativeEvent::DownloadFinished { id }).ok();
        }

        #[unsafe(method(download:didFailWithError:resumeData:))]
        fn download_did_fail(&self, download: &WKDownload, error: &NSError, _resume_data: Option<&NSData>) {
            let id = download as *const WKDownload as usize;
            let message = error.localizedDescription().to_string();
            self.ivars().sender.unbounded_send(NativeEvent::DownloadFailed { id, message }).ok();
        }
    }

    unsafe impl WKUIDelegate for BrowserDelegate {
        /// `target="_blank"`, `window.open`, "Open Link in New Tab": a webview on WebKit's
        /// configuration (so `window.opener` works, as for sign-in popups), shown in a new tab.
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            _web_view: &WKWebView,
            configuration: &WKWebViewConfiguration,
            _navigation_action: &WKNavigationAction,
            _window_features: &WKWindowFeatures,
        ) -> *mut WKWebView {
            let parts = WebViewParts::new(MainThreadMarker::from(self), configuration);
            let webview: Retained<WKWebView> = Retained::into_super(parts.webview.clone());
            self.ivars().sender.unbounded_send(NativeEvent::Popup(parts)).ok();
            Retained::autorelease_return(webview)
        }

        #[unsafe(method(webViewDidClose:))]
        fn did_close(&self, _web_view: &WKWebView) {
            self.ivars().sender.unbounded_send(NativeEvent::Closed).ok();
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn alert(&self, web_view: &WKWebView, message: &NSString, frame: &WKFrameInfo, completion_handler: &block2::DynBlock<dyn Fn()>) {
            let done = completion_handler.copy();
            let alert = page_alert(MainThreadMarker::from(self), frame, message, &["OK"]);
            run_sheet(web_view, &alert, move |_| done.call(()));
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn confirm(&self, web_view: &WKWebView, message: &NSString, frame: &WKFrameInfo, completion_handler: &block2::DynBlock<dyn Fn(Bool)>) {
            let done = completion_handler.copy();
            let alert = page_alert(MainThreadMarker::from(self), frame, message, &["OK", "Cancel"]);
            run_sheet(web_view, &alert, move |response| done.call((Bool::new(response == NSAlertFirstButtonReturn),)));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn prompt(
            &self,
            web_view: &WKWebView,
            prompt: &NSString,
            default_text: Option<&NSString>,
            frame: &WKFrameInfo,
            completion_handler: &block2::DynBlock<dyn Fn(*mut NSString)>,
        ) {
            let mtm = MainThreadMarker::from(self);
            let done = completion_handler.copy();
            let alert = page_alert(mtm, frame, prompt, &["OK", "Cancel"]);
            let field = NSTextField::initWithFrame(NSTextField::alloc(mtm), NSRect::new(NSPoint::new(0., 0.), NSSize::new(300., 24.)));
            if let Some(text) = default_text {
                field.setStringValue(text);
            }
            alert.setAccessoryView(Some(&field));
            alert.window().setInitialFirstResponder(Some(&field));
            run_sheet(web_view, &alert, move |response| {
                if response == NSAlertFirstButtonReturn {
                    done.call((Retained::autorelease_ptr(field.stringValue()),));
                } else {
                    done.call((std::ptr::null_mut(),));
                }
            });
        }

        /// `<input type="file">`: the system's open panel.
        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn open_panel(
            &self,
            web_view: &WKWebView,
            parameters: &WKOpenPanelParameters,
            _frame: &WKFrameInfo,
            completion_handler: &block2::DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            let done = completion_handler.copy();
            let panel = NSOpenPanel::openPanel(MainThreadMarker::from(self));
            panel.setCanChooseFiles(true);
            // SAFETY: `parameters` is valid for the duration of this call.
            unsafe {
                panel.setCanChooseDirectories(parameters.allowsDirectories());
                panel.setAllowsMultipleSelection(parameters.allowsMultipleSelection());
            }
            let chosen = panel.clone();
            let finish = RcBlock::new(move |response: NSModalResponse| {
                if response == NSModalResponseOK {
                    done.call((Retained::autorelease_ptr(chosen.URLs()),));
                } else {
                    done.call((std::ptr::null_mut(),));
                }
            });
            match web_view.window() {
                Some(window) => panel.beginSheetModalForWindow_completionHandler(&window, &finish),
                None => finish.call((panel.runModal(),)),
            }
        }
    }

    unsafe impl WKScriptMessageHandler for BrowserDelegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn script_message(&self, _user_content_controller: &WKUserContentController, message: &WKScriptMessage) {
            // SAFETY: `message` is valid for the duration of this call.
            let body: Retained<AnyObject> = unsafe { message.body() };
            let href = body.downcast::<NSString>().ok().map(|s| s.to_string()).filter(|s| !s.is_empty());
            // A window the page opened shares its opener's content controller, so its messages
            // come here too: they go to the webview that sent them.
            // SAFETY: as above.
            let view = unsafe { message.webView() }.and_then(|view| view.downcast::<TandomWebView>().ok());
            // SAFETY: as above.
            let (name, frame) = unsafe { (message.name().to_string(), message.frameInfo()) };
            if name == GUARD_HANDLER {
                let event = match href.as_deref() {
                    Some("login") => NativeEvent::LoginField,
                    // SAFETY: as above.
                    Some("frame") if !unsafe { frame.isMainFrame() } => NativeEvent::Frame(frame),
                    _ => return,
                };
                if let Some(view) = view {
                    view.ivars().sender.unbounded_send(event).ok();
                }
                return;
            }
            match view {
                Some(view) => {
                    view.ivars().hovered.replace(href.clone());
                    view.ivars().sender.unbounded_send(NativeEvent::Hover(href)).ok();
                }
                None => {
                    self.ivars().sender.unbounded_send(NativeEvent::Hover(href)).ok();
                }
            }
        }
    }
);

impl BrowserDelegate {
    fn new(mtm: MainThreadMarker, sender: mpsc::UnboundedSender<NativeEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { sender });
        // SAFETY: `NSObject`'s `init` is its designated initializer.
        unsafe { msg_send![super(this), init] }
    }

    /// A navigation (action or response) just became a `WKDownload`: take it over so its own
    /// callbacks (destination, progress, finish/fail) reach us. `setDelegate` is a weak property;
    /// WebKit itself keeps the download alive until it is done.
    fn own_download(&self, download: &WKDownload) {
        // SAFETY: `self` conforms to `WKDownloadDelegate` (above); `download` is live.
        unsafe { download.setDelegate(Some(ProtocolObject::from_ref(self))) };
    }

    fn report_failure(&self, error: &NSError) {
        let domain = error.domain().to_string();
        let code = error.code();
        if is_benign_navigation_error(&domain, code) {
            return;
        }
        let message = error.localizedDescription().to_string();
        self.ivars().sender.unbounded_send(NativeEvent::NavigationFailed(message)).ok();
    }
}

// ---------------------------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------------------------

impl Render for BrowserPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.load_waiting(cx);
        let nav = |id: &'static str, icon: &'static str, enabled: bool| {
            let name = match id {
                "browser-back" => "Back",
                "browser-forward" => "Forward",
                _ => "More",
            };
            ui::clickable(id)
                .aria_label(name)
                .unusable(!enabled)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(theme::radius())
                .map(|b| {
                    if enabled {
                        b.cursor_pointer().hover(|s| s.bg(theme::raised()))
                    } else {
                        b.opacity(0.4)
                    }
                })
                .child(ui::glyph(icon, theme::icon_size(), theme::muted()))
        };

        let zoom_pct = (self.zoom * 100.).round() as i32;
        if !self.menu_open {
            self.zoom_in_toolbar = zoom_pct != 100;
        }

        let view = cx.entity();
        let weak_view = view.downgrade();
        let focus = self.focus.clone();
        let clearing_cache = self.clearing_cache;
        let can_find = self.can_find;
        let has_page = self.url(cx).is_some();
        let has_history = !self.offered("", 1, cx).is_empty();
        let can_capture = self.can_pick();
        let pointing = self.picking.is_some();
        let can_fill = self.can_fill();
        let recording = self.recorder.is_some();
        let recording_file = self.recording_file.clone();
        let more_button = nav("browser-more", assets::ICON_MORE, true)
            .when(!self.menu_open, |b| b.explain("More"))
            .when(self.menu_open, |b| b.bg(theme::raised()));
        let more_menu = ui::MenuTrigger(more_button.opens_popover())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                let item = |text: &str, icon: Option<&'static str>, run: fn(&mut BrowserPanel, &mut Window, &mut Context<BrowserPanel>)| {
                    PopupMenuItem::new(text.to_string())
                        .when_some(icon, |item, icon| item.icon(Icon::empty().path(icon)))
                        .on_click(window.listener_for(&view, move |this: &mut BrowserPanel, _, window, cx| run(this, window, cx)))
                };
                menu.min_w(px(200.))
                    .action_context(focus.clone())
                    .item(item("New tab", Some(assets::ICON_PLUS), |_, _, cx| cx.emit(BrowserEvent::NewTab(None))))
                    .item(
                        item("Open in default browser", None, |this, _, cx| {
                            if let Some(url) = this.url(cx) {
                                cx.open_url(&url);
                            }
                        })
                        .disabled(!has_page),
                    )
                    // a screenshot, the console and the failed requests
                    .item(item("Add this page to Claude", Some(assets::ICON_ADD_TO_CLAUDE), |this, _, cx| this.add_to_claude(cx)).disabled(!can_capture))
                    .item(
                        // once the menu has given the focus back
                        item("Point at an element", Some(assets::ICON_PICK), |_, window, cx| cx.defer_in(window, |this, window, cx| this.pick_element(true, window, cx)))
                            .action(Box::new(crate::PointAtElement))
                            .disabled(!can_capture),
                    )
                    .item(item("Fill in the form", Some(assets::ICON_FILL), |this, _, cx| drop(this.fill_form(None, cx))).action(Box::new(FillForm)).disabled(!can_fill))
                    .map(|menu| match &recording_file {
                        None => menu.item(
                            item(if recording { "Stop recording" } else { "Record this page" }, Some(assets::ICON_VIDEO), |this, window, cx| match this.recorder {
                                Some(_) => this.stop_recording(cx),
                                None => this.record(window, cx),
                            })
                            .disabled(!can_capture && !recording),
                        ),
                        Some(_) => menu
                            .item(item("Add to pull request…", Some(assets::ICON_VIDEO), |this, _, cx| {
                                if let Some(path) = this.recording_file.clone() {
                                    cx.emit(BrowserEvent::ShareVideo(path));
                                }
                            }))
                            .item(item("Show in Finder", None, |this, _, cx| {
                                if let Some(path) = &this.recording_file {
                                    cx.reveal_path(path);
                                }
                            })),
                    })
                    .separator()
                    .item(zoom_item(view.clone()))
                    .separator()
                    .item(item("Find on page", Some(assets::ICON_SEARCH), |this, window, cx| this.open_find(&FindOnPage, window, cx)).action(Box::new(FindOnPage)).disabled(!can_find))
                    .item(item("Clear cache", Some(assets::ICON_TRASH), |this, _, cx| this.clear_cache(cx)).disabled(clearing_cache))
                    .item(item("Clear history of this workspace", None, |this, _, cx| this.clear_history(cx)).disabled(!has_history))
                    .separator()
                    .item(item("Developer tools", None, |this, window, cx| this.show_inspector(&ShowDevTools, window, cx)).action(Box::new(ShowDevTools)).disabled(!has_page))
            })
            .on_open_change({
                let view = weak_view;
                move |open: &bool, _, cx| {
                    let open = *open;
                    view.update(cx, |this, cx| {
                        this.menu_open = open;
                        cx.notify();
                    })
                    .ok();
                }
            });

        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(43.))
            .px(px(10.))
            .border_b_1()
            .border_color(theme::border())
            .child(nav("browser-back", assets::ICON_ARROW_LEFT, self.can_go_back).when(self.can_go_back, |b| {
                b.on_click(cx.listener(|this, _, _, cx| this.go_back(cx)))
            }))
            .child(nav("browser-forward", assets::ICON_ARROW_RIGHT, self.can_go_forward).when(self.can_go_forward, |b| {
                b.on_click(cx.listener(|this, _, _, cx| this.go_forward(cx)))
            }))
            .child(
                ui::clickable("browser-reload")
                    .aria_label("Reload")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(theme::radius())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::raised()))
                    .child(self.spin.icon("browser-reload-spin", ui::glyph(assets::ICON_REFRESH, theme::icon_size(), theme::muted()), cx))
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(div().flex_1().min_w_0().child(Input::new(&self.address).h(px(28.)).text_size(theme::font_size()).bg(theme::input_bg()).id("browser-address").aria_label("Address")))
            .child({
                let (can, on) = (can_capture, pointing);
                let key = crate::keys::hint("point-at-element", cx);
                let tip = match (on, key.is_empty()) {
                    (true, _) => "Click an element, or press Escape to stop".to_string(),
                    (false, true) => "Point at an element for Claude".to_string(),
                    (false, false) => format!("Point at an element for Claude ({key})"),
                };
                ui::clickable("browser-pick")
                    .aria_label("Point at an element for Claude")
                    .aria_toggled(on.into())
                    .unusable(!can)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(theme::radius())
                    .explain(tip)
                    .when(on, |b| b.bg(theme::raised()))
                    .child(ui::glyph(assets::ICON_PICK, theme::icon_size(), if on { theme::accent() } else { theme::muted() }))
                    .when(!can, |b| b.opacity(0.4))
                    .when(can, |b| b.cursor_pointer().hover(|s| s.bg(theme::raised())).on_click(cx.listener(|this, _, window, cx| this.pick_element(true, window, cx))))
            })
            .child({
                let key = crate::keys::hint("browser-fill-form", cx);
                let tip = if key.is_empty() { "Fill in the form with test data".to_string() } else { format!("Fill in the form with test data ({key})") };
                ui::clickable("browser-fill")
                    .aria_label("Fill in the form with test data")
                    .unusable(!can_fill)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(theme::radius())
                    .explain(tip)
                    .child(ui::glyph(assets::ICON_FILL, theme::icon_size(), theme::muted()))
                    .when(!can_fill, |b| b.opacity(0.4))
                    .when(can_fill, |b| b.cursor_pointer().hover(|s| s.bg(theme::raised())).on_click(cx.listener(|this, _, _, cx| drop(this.fill_form(None, cx)))))
            })
            // only while it goes on: starting it is in the menu
            .when(self.recorder.is_some(), |bar| {
                let seconds = self.recorded_seconds;
                bar.child(
                    ui::clickable("browser-record-stop")
                        .aria_label("Stop recording")
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .h(px(24.))
                        .px(px(6.))
                        .rounded(theme::radius())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::raised()))
                        .text_size(small_size())
                        .text_color(theme::muted())
                        .explain("Stop recording")
                        .child(div().flex_none().size(px(8.)).rounded_full().bg(theme::red_text()))
                        .child(format!("{}:{:02}", seconds / 60, seconds % 60))
                        .on_click(cx.listener(|this, _, _, cx| this.stop_recording(cx))),
                )
            })
            .children(extensions::running().into_iter().map(|extension| {
                let badge = self.badges.iter().find(|(id, _)| *id == extension.id).map(|(_, text)| text.clone()).filter(|text| !text.is_empty());
                ui::clickable(SharedString::from(format!("browser-extension-{}", extension.id)))
                    .aria_label(extension.name)
                    .unusable(!self.loaded)
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(theme::radius())
                    .explain(extension.name)
                    .child(img(extension.icon).size(px(18.)).flex_none())
                    .children(badge.map(|text| {
                        div()
                            .absolute()
                            .top(px(-3.))
                            .right(px(-4.))
                            .px(px(3.))
                            .rounded(px(6.))
                            .bg(theme::accent())
                            .text_color(theme::on_accent())
                            .text_size(px(9.))
                            .line_height(px(12.))
                            .child(text)
                    }))
                    // its popup hangs on the page, so there has to be one
                    .when(!self.loaded, |b| b.opacity(0.4))
                    .when(self.loaded, |b| {
                        b.cursor_pointer().hover(|s| s.bg(theme::raised())).on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                            this.open_extension(extension, event.position().x, cx)
                        }))
                    })
            }))
            .when(self.zoom_in_toolbar, |bar| {
                // only shown off 100%, like Safari and Chrome; a click goes back to 100%
                bar.child(
                    ui::clickable("browser-zoom-reset")
                        .flex_none()
                        .h(px(24.))
                        // as wide for 90% as for 110%
                        .min_w(px(46.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::radius())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::raised()))
                        .text_size(small_size())
                        .text_color(theme::muted())
                        .explain("Reset zoom to 100%")
                        .child(format!("{zoom_pct}%"))
                        .on_click(cx.listener(|this, _, _, cx| this.zoom_reset(cx))),
                )
            })
            .children(self.page_width.map(|width| {
                ui::clickable("browser-width-reset")
                    .flex_none()
                    .h(px(24.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .rounded(theme::radius())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::raised()))
                    .text_size(small_size())
                    .text_color(theme::muted())
                    .explain("Back to full width")
                    .child(format!("{width} px"))
                    .on_click(cx.listener(|this, _, _, cx| this.set_page_width(None, cx)))
            }))
            .children(self.cache_notice.as_ref().map(|(text, _)| {
                div().flex_none().text_size(small_size()).text_color(theme::muted()).child(text.clone())
            }))
            .child(more_menu);

        // It glides to where the page is, runs full when the page is in and then fades. Its room
        // stays, so the page under it does not move up and down with each load.
        let progress_bar = {
            let (done, seen) = if self.is_loading { (self.progress.clamp(0., 1.) as f32, 1.) } else { (1., 0.) };
            let done = transition(ui::eid("browser-progress", self.loads), done, Transition::new(Duration::from_millis(200)), window, cx);
            let seen = transition(ui::eid("browser-progress-seen", self.loads), seen, Transition::new(Duration::from_millis(350)), window, cx);
            div().flex_none().w_full().h(px(2.)).overflow_hidden().when(seen > 0., |bar| {
                bar.child(div().size_full().bg(theme::border()).opacity(seen).child(div().h_full().bg(theme::accent()).w(relative(done))))
            })
        };

        let content: AnyElement = if self.loaded {
            let page = div().h_full().max_w_full().map(|page| match self.page_width {
                Some(width) => page.w(px((f64::from(width) * self.zoom) as f32)),
                None => page.w_full(),
            });
            let room = self.room.clone();
            div()
                .size_full()
                .relative()
                .flex()
                .justify_center()
                .child(canvas(move |bounds, _, _| room.set(bounds.size.width), |_, _, _, _| {}).absolute().size_full())
                .child(page.child(self.native.clone()))
                .into_any_element()
        } else if has_history {
            self.render_history(cx)
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::muted())
                .child(div().flex().flex_col().items_center().gap(px(8.)).child(ui::glyph(assets::ICON_GLOBE, px(28.), theme::muted())).child(
                    "Open a URL above to preview a running app here",
                ))
                .into_any_element()
        };

        let error_banner = self.error.clone().map(|message| {
            h_flex()
                .absolute()
                .top(px(8.))
                .left(px(8.))
                .right(px(8.))
                .gap_2()
                .items_center()
                .px_3()
                .py_2()
                .rounded(theme::radius())
                .bg(theme::panel())
                .border_1()
                .border_color(theme::red_text())
                .shadow_md()
                .child(ui::glyph(assets::ICON_ALERT_TRIANGLE, theme::icon_size(), theme::red_text()))
                .child(div().flex_1().min_w_0().text_size(small_size()).child(message))
                .child(
                    ui::small_button("browser-retry", "Try again")
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                )
                .child(
                    nav("browser-dismiss-error", assets::ICON_CLOSE, true)
                        .size(px(18.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.error = None;
                            cx.notify();
                        })),
                )
        });

        let script_warning = self.script_warning.as_ref().map(|warning| {
            let go_on = match warning {
                ScriptWarning::Field => "Ignore".to_string(),
                ScriptWarning::Extension(extension, _) => format!("Open {} anyway", extension.name),
            };
            h_flex()
                .flex_none()
                .w_full()
                .gap_2()
                .items_center()
                .px_3()
                .py_2()
                .bg(theme::panel())
                .border_b_1()
                .border_color(theme::border())
                .child(ui::glyph(assets::ICON_ALERT_TRIANGLE, theme::icon_size(), theme::muted()))
                .child(div().flex_1().min_w_0().text_size(small_size()).child(
                    "An agent ran a script on this page, which could read a password you fill in. Reload the page before you log in.",
                ))
                .child(ui::small_button("browser-script-reload", "Reload").on_click(cx.listener(|this, _, _, cx| this.reload(cx))))
                .child(ui::small_button("browser-script-ignore", go_on).on_click(cx.listener(|this, _, _, cx| this.ignore_script_warning(cx))))
        });

        // what to do with a recording: it opens by itself once it is stopped
        let recording_bar = self.recording_file.is_some().then(|| {
            h_flex()
                .flex_none()
                .w_full()
                .gap_2()
                .items_center()
                .px_3()
                .py_2()
                .bg(theme::panel())
                .border_b_1()
                .border_color(theme::border())
                .child(ui::glyph(assets::ICON_VIDEO, theme::icon_size(), theme::muted()))
                .child(div().flex_1().min_w_0().truncate().text_size(small_size()).child("Recording saved in Movies → Tandom"))
                .child(ui::small_button("browser-recording-reveal", "Show in Finder").on_click(cx.listener(|this, _, _, cx| {
                    if let Some(path) = &this.recording_file {
                        cx.reveal_path(path);
                    }
                })))
                .child(
                    ui::button("browser-recording-share", "Add to pull request…", ui::ButtonKind::Primary(theme::active_accent(cx).color()), false)
                        .h(px(24.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(path) = this.recording_file.clone() {
                                cx.emit(BrowserEvent::ShareVideo(path));
                            }
                        })),
                )
        });

        let hover_status = self.hovered_link.clone().map(|href| {
            div()
                .absolute()
                .bottom(px(6.))
                .left(px(6.))
                .max_w(px(420.))
                .px_2()
                .py(px(2.))
                .rounded(px(4.))
                .bg(theme::panel())
                .border_1()
                .border_color(theme::border())
                .text_size(small_size())
                .text_color(theme::muted())
                .truncate()
                .shadow_md()
                .child(href)
        });

        let find_bar = self.find_open.then(|| {
            h_flex()
                .absolute()
                .top(px(8.))
                .right(px(8.))
                .gap_1()
                .items_center()
                .px_2()
                .py_1()
                .rounded(theme::radius())
                .bg(theme::panel())
                .border_1()
                .border_color(theme::border())
                .shadow_md()
                .child(div().w(px(160.)).child(Input::new(&self.find_query).bg(theme::input_bg()).id("browser-find-query").aria_label("Find on the page")))
                .when(self.find_no_match, |bar| {
                    bar.child(div().flex_none().text_size(small_size()).text_color(theme::red_text()).child("No matches"))
                })
                .child(nav("browser-find-prev", assets::ICON_CHEVRON_UP, true).on_click(cx.listener(|this, _, _, cx| this.find(true, cx))))
                .child(nav("browser-find-next", assets::ICON_CHEVRON_DOWN, true).on_click(cx.listener(|this, _, _, cx| this.find(false, cx))))
                .child(nav("browser-find-close", assets::ICON_CLOSE, true).on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))))
        });

        let downloads = (!self.downloads.is_empty()).then(|| {
            v_flex().absolute().bottom(px(6.)).right(px(6.)).gap_1().items_end().children(
                self.downloads.iter().map(|download| {
                    let (icon, color, tip) = match &download.state {
                        DownloadState::InProgress => (None, theme::muted(), "Downloading…".to_string()),
                        DownloadState::Done => (Some(assets::ICON_DOWNLOAD), theme::muted(), "Click to reveal in Finder".to_string()),
                        DownloadState::Failed(message) => (Some(assets::ICON_ALERT_TRIANGLE), theme::red_text(), message.clone()),
                    };
                    let id = download.id;
                    let path = download.path.clone();
                    let done = matches!(download.state, DownloadState::Done);
                    h_flex()
                        .id(("browser-download", id))
                        .gap_2()
                        .items_center()
                        .px_2()
                        .py_1()
                        .max_w(px(260.))
                        .rounded(px(4.))
                        .bg(theme::panel())
                        .border_1()
                        .border_color(theme::border())
                        .shadow_md()
                        .when(done, |row| row.cursor_pointer().hover(|s| s.bg(theme::raised())))
                        .when(done, |row| {
                            row.on_click(move |_, _, cx| cx.reveal_path(&path))
                        })
                        .explain(tip.clone())
                        .child(match icon {
                            Some(icon) => ui::glyph(icon, theme::icon_size(), color).into_any_element(),
                            None => gpui_kit::component::spinner::Spinner::new().into_any_element(),
                        })
                        .child(div().flex_1().min_w_0().truncate().text_size(small_size()).child(download.filename.clone()))
                        .child(
                            nav("browser-download-dismiss", assets::ICON_CLOSE, true)
                                .size(px(16.))
                                .on_click(cx.listener(move |this, _, _, cx| this.dismiss_download(id, cx))),
                        )
                }),
            )
        });

        div()
            .track_focus(&self.focus)
            .key_context(if pointing { "Browser BrowserPointing" } else { "Browser" })
            .on_action(cx.listener(|this, _: &StopPointing, window, cx| this.stop_picking(true, window, cx)))
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &Reload, _, cx| {
                this.go("reload", cx);
            }))
            .on_action(cx.listener(|this, _: &HardReload, _, cx| {
                if this.loaded {
                    this.load_again(true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &GoBack, _, cx| {
                this.go("back", cx);
            }))
            .on_action(cx.listener(|this, _: &GoForward, _, cx| {
                this.go("forward", cx);
            }))
            .on_action(cx.listener(Self::focus_address))
            .on_action(cx.listener(|this, _: &FindNext, window, cx| this.find_again(false, window, cx)))
            .on_action(cx.listener(|this, _: &FindPrevious, window, cx| this.find_again(true, window, cx)))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom_in(cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom_out(cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom_reset(cx)))
            .on_action(cx.listener(Self::open_find))
            .on_action(cx.listener(Self::show_inspector))
            .on_action(cx.listener(|this, _: &FillForm, _, cx| drop(this.fill_form(None, cx))))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.find_open && event.keystroke.key == "escape" {
                    this.close_find(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(toolbar)
            .child(progress_bar)
            .children(script_warning)
            .children(recording_bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(content)
                    .children(error_banner)
                    .children(find_bar)
                    .children(hover_status)
                    .children(downloads),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{can_keep, download_name, fetch_favicon, is_flat_png, page_name, page_report, Filled, PageState, Picked};

    #[test]
    fn only_pages_that_can_be_opened_again_are_kept() {
        for url in ["http://localhost:3000/a", "https://example.com/?next=blob:x", "localhost:5173", "app.test/login?to=http://x", "file:///t/a.pdf"] {
            assert!(can_keep(url), "{url}");
        }
        for url in ["about:blank", "blob:http://localhost/1-2", "data:text/html,hi", "webkit-extension://abc/popup.html"] {
            assert!(!can_keep(url), "{url}");
        }
    }

    #[test]
    fn a_download_gets_a_plain_visible_name() {
        for (suggested, name) in [
            ("site.zip", "site.zip"),
            ("../../.zshrc", "zshrc"),
            ("a/b\\c.txt", "c.txt"),
            (".hidden", "hidden"),
            ("a:b\n.txt", "a-b.txt"),
            ("..", "download"),
            ("", "download"),
        ] {
            assert_eq!(download_name(suggested), name, "{suggested:?}");
        }
    }

    #[test]
    fn a_page_can_not_have_a_file_read_as_its_icon() {
        let file = std::env::temp_dir().join(format!("tandom-icon-{}.gif", std::process::id()));
        std::fs::write(&file, b"GIF89a").unwrap();
        assert!(fetch_favicon(&format!("file://{}", file.display())).is_none());
        assert!(fetch_favicon("data:image/gif;base64,R0lGODlh").is_some());
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_blank_screenshot_is_told_by_its_size() {
        // the header of a 905 x 662 PNG, then as many bytes as the file has
        let png = |bytes: usize| {
            let mut data = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            data.extend(905u32.to_be_bytes());
            data.extend(662u32.to_be_bytes());
            data.resize(bytes, 0);
            data
        };
        assert!(is_flat_png(&png(3_000)));
        assert!(!is_flat_png(&png(35_000)));
        assert!(!is_flat_png(b"short"));
    }

    #[test]
    fn filling_in_a_form_tells_what_is_left() {
        for (json, notice) in [
            (r#"{"filled":0,"password":"","left":[]}"#, "No empty fields to fill in"),
            (r#"{"filled":1,"password":"","left":[]}"#, "Filled in 1 field"),
            (r#"{"filled":9,"password":"x","left":["Photo"]}"#, "Filled in 9 fields, 1 left for you"),
            (r#"{"filled":0,"password":"","left":["Photo","Code"]}"#, "2 fields left for you"),
        ] {
            assert_eq!(Filled::from_json(json).unwrap().notice(), notice);
        }
        let filled = Filled::from_json(r#"{"filled":2,"password":"","left":["Photo"],"fields":[["City","Utrecht"],["Address","Spui 70\nDen Haag"]]}"#).unwrap();
        assert_eq!(filled.report(), "Filled in 2 fields. The form is not sent yet.\n- City: Utrecht\n- Address: Spui 70 Den Haag\nRequired, and still empty or not right: Photo.");
        assert_eq!(Filled::from_json(r#"{"error":"No form"}"#).err().as_deref(), Some("No form"));
    }

    #[test]
    fn a_page_is_named_after_its_site() {
        assert_eq!(page_name("http://localhost:5173/products?page=2"), "localhost:5173");
        assert_eq!(page_name("https://user:secret@shop.test/#top"), "shop.test");
        assert_eq!(page_name("https://shop.test"), "shop.test");
        assert_eq!(page_name("file:///Users/me/site/index.html#a"), "index.html");
        assert_eq!(page_name(""), "page");
        assert_eq!(page_name("about:blank"), "about:blank");
    }

    #[test]
    fn the_report_lists_the_console_and_failed_requests() {
        let json = r#"{"url":"http://localhost:5173/cart","title":" Cart ","width":1280,"height":800,"scrolled":400,"pageHeight":2400,
            "selection":"Total: 0\nCheckout","console":true,"dropped":3,"entries":[
            {"kind":"warn","text":"slow","count":1,"at":"12:00:01"},
            {"kind":"network","text":"GET /api/cart → 500 Internal Server Error","count":2,"at":"12:00:02"},
            {"kind":"error","text":"Uncaught TypeError: x is undefined\n```","count":1,"at":"12:00:03"}]}"#;
        let state = PageState::from_json(json).unwrap();
        let report = page_report(&state, None);
        assert_eq!(report.name, "localhost:5173");
        let expected = "# Page in Tandom's browser\n\nWhat the user is looking at. A screenshot of the part in view comes with it.\n\n\
            - URL: http://localhost:5173/cart\n- Title: Cart\n- In view: 1280 × 800 px, scrolled to 400 of a page 2400 px high\n\n\
            ## Console and failed requests\n\n3 entries since the page loaded, oldest first (3 older ones are not kept).\n\n\
            ```text\n12:00:01 warn    slow\n12:00:02 network GET /api/cart → 500 Internal Server Error  (×2)\n\
            12:00:03 error   Uncaught TypeError: x is undefined\n\'\'\'\n```\n\n\
            ## Selected on the page\n\n> Total: 0\n> Checkout\n";
        assert_eq!(report.text, expected);
    }

    #[test]
    fn the_report_of_an_element() {
        assert!(Picked::from_json("").is_none(), "Escape");
        assert!(Picked::from_json("{}").is_none());
        let json = r##"{"url":"http://localhost:5173/login","name":"button#save.big","selector":"#save","component":"src/Login.vue","text":"Save\n`now`","x":10,"y":20.4,"width":100,"height":32,"viewWidth":800,"viewHeight":600,"styles":{"color":"red"},"html":"<button>```</button>"}"##;
        let picked = Picked::from_json(json).unwrap();
        assert_eq!(picked.file_name(), "button#save.big");
        let report = picked.report();
        for part in ["- Selector: `#save`", "- Comes from: `src/Login.vue`", "- Place: 100 × 32 px at 10, 20 in a view of 800 × 600", "- Text: Save 'now'", "color: red;", "<button>'''</button>"] {
            assert!(report.contains(part), "{part} in {report}");
        }
        assert!(!report.contains("shadow root"));
        assert_eq!(Picked { name: "a/../b c".into(), ..Picked::default() }.file_name(), "a-..-b-c");
    }

    #[test]
    fn the_report_of_a_quiet_or_unread_page() {
        let quiet = PageState { url: "https://shop.test/".into(), console: true, ..PageState::default() };
        let text = page_report(&quiet, None).text;
        assert!(text.contains("- URL: https://shop.test/\n\n## Console"), "{text}");
        assert!(text.ends_with("Nothing was logged and no request failed since the page loaded.\n"), "{text}");
        // nothing loaded: the failure the browser shows, and no console
        let failed = page_report(&PageState::default(), Some("Could not connect to the server."));
        assert_eq!(failed.name, "page");
        assert!(failed.text.contains("- URL: (none)\n- The page failed to load: Could not connect to the server.\n"), "{}", failed.text);
        assert!(failed.text.ends_with("The page's console could not be read.\n"), "{}", failed.text);
    }
}
