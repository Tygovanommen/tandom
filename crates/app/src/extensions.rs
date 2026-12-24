//! Extensions in the in-app browser, run by WebKit's own support for web extensions
//! (`WKWebExtension`, macOS 15.4+). Which there are and their files: `tandom_core::extensions`;
//! the page to install them from: `extensions_page.rs`.
//!
//! WebKit runs an extension, shows its popup and injects its scripts; here it is only told
//! which webviews are the tabs. Permissions a manifest lists as optional (such as Bitwarden's
//! connection to its desktop app) are not given.

#![cfg(target_os = "macos")]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use block2::RcBlock;
use gpui_kit::{App, AppContext as _, AsyncApp, BorrowAppContext as _, Global, SharedString};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::NSPopover;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSError, NSNumber, NSOperatingSystemVersion, NSProcessInfo, NSRectEdge, NSString, NSURLRequest, NSURL};
use objc2_web_kit::{
    WKUserScript, WKUserScriptInjectionTime, WKWebExtension, WKWebExtensionAction, WKWebExtensionContext, WKWebExtensionContextPermissionStatus, WKWebExtensionController,
    WKWebExtensionControllerConfiguration, WKWebExtensionControllerDelegate, WKWebExtensionMatchPattern, WKWebExtensionTab, WKWebExtensionTabConfiguration,
    WKWebExtensionWindow, WKWebView, WKWebViewConfiguration,
};

use tandom_core::extensions::{Extension, CATALOG};

use crate::browser_panel::TandomWebView;

/// Extensions pick their code paths by the browser's name (Bitwarden breaks without one). Only
/// the extensions' own pages say this; websites see the browser's normal name.
const USER_AGENT: &str = "Firefox/140.0";

/// The scheme of the extensions' own pages, Firefox's too: Bitwarden's menu in a login field
/// stays empty on WebKit's own `webkit-extension`, which it does not know.
const SCHEME: &str = "moz-extension";

/// What the extensions' pages use and WebKit does not have yet.
const POLYFILL: &str = include_str!("extension_polyfill.js");

/// Whether a popup shows something, and the message when it does not ([`watch`]).
const POPUP_SCRIPT: &str = include_str!("extension_popup.js");
/// How long after a click on its icon a popup may take to open.
const POPUP_OPENS: Duration = Duration::from_secs(15);

/// How long after launch updates are looked for, and how often after that.
const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// What a trial watches ([`trial`]), how long at least, and how long it waits for an answer.
const TRIAL_SCRIPT: &str = include_str!("extension_trial.js");
const TRIAL: Duration = Duration::from_secs(10);
const TRIAL_LIMIT: Duration = Duration::from_secs(40);

/// WebKit takes what is loaded in a controller's first five seconds for part of a browser that
/// starts, and does not tell an extension then that it was just installed. Bitwarden turns on
/// its menu in login fields when it hears that, so the first time an extension waits this long.
const STARTING: Duration = Duration::from_secs(6);

type Tab = ProtocolObject<dyn WKWebExtensionTab>;
type ExtensionWindow = ProtocolObject<dyn WKWebExtensionWindow>;

thread_local! {
    static HOST: RefCell<Option<Retained<Host>>> = const { RefCell::new(None) };
}

/// Whether `url` is a page of an extension, which may show what is in a vault.
pub fn is_own_page(url: &str) -> bool {
    url.starts_with(SCHEME) && url[SCHEME.len()..].starts_with(':')
}

pub fn supported() -> bool {
    NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion { majorVersion: 15, minorVersion: 4, patchVersion: 0 })
}

/// What the installs are doing, for the Extensions page. It outlives the dialog, so closing it
/// does not lose a download.
#[derive(Default)]
struct Jobs {
    busy: HashSet<&'static str>,
    errors: HashMap<&'static str, SharedString>,
}

impl Global for Jobs {}

/// Loads the installed extensions at launch.
pub fn init(cx: &mut App) {
    cx.set_global(Jobs::default());
    if !supported() {
        return;
    }
    for extension in CATALOG {
        if let Err(e) = extension.use_update() {
            tandom_core::log::warn(&format!("The {} extension: {e}", extension.name));
        }
        if extension.installed().is_some_and(|installed| installed.enabled) {
            cx.spawn(async move |cx| {
                let result = run(extension, cx).await;
                cx.update(|cx| finished(extension, result, cx));
            })
            .detach();
        }
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(FIRST_CHECK).await;
        loop {
            for extension in CATALOG {
                if extension.installed().is_some_and(|installed| installed.enabled) {
                    if let Err(e) = stage(extension, cx).await {
                        tandom_core::log::warn(&format!("The {} extension: {e}", extension.name));
                    }
                    cx.update(|cx| cx.refresh_windows());
                }
            }
            cx.background_executor().timer(CHECK_EVERY).await;
        }
    })
    .detach();
}

pub fn busy(extension: &Extension, cx: &App) -> bool {
    cx.global::<Jobs>().busy.contains(extension.id)
}

/// Why the last thing asked of it failed.
pub fn error(extension: &Extension, cx: &App) -> Option<SharedString> {
    cx.global::<Jobs>().errors.get(extension.id).cloned()
}

fn finished(extension: &'static Extension, result: Result<(), String>, cx: &mut App) {
    cx.update_global::<Jobs, _>(|jobs, _| {
        jobs.busy.remove(extension.id);
        jobs.errors.remove(extension.id);
        if let Err(e) = result {
            tandom_core::log::warn(&format!("The {} extension: {e}", extension.name));
            jobs.errors.insert(extension.id, e.into());
        }
    });
    cx.refresh_windows();
}

/// Downloads and starts it: the version tried by hand, or the newest when that works too.
pub fn install(extension: &'static Extension, cx: &mut App) {
    job(extension, cx, async move |cx| {
        host(); // `STARTING` passes during the download
        cx.background_spawn(async move {
            // gone from the store: the newest is all there is
            let file = extension.download(&extension.tried()).or_else(|_| extension.download(&extension.latest()?))?;
            extension.keep(&file)
        })
        .await?;
        // nobody is logged in yet, so the update need not wait
        if let Err(e) = stage(extension, cx).await {
            tandom_core::log::warn(&format!("The {} extension: {e}", extension.name));
        }
        extension.use_update()?;
        run(extension, cx).await
    });
}

/// Starts the update that waits now, not at the next launch (a password manager may lock).
pub fn update(extension: &'static Extension, cx: &mut App) {
    job(extension, cx, async move |cx| {
        unload(extension, false)?;
        let updated = extension.use_update();
        run(extension, cx).await.and(updated)
    });
}

/// Does something to an extension, one at a time.
fn job(extension: &'static Extension, cx: &mut App, work: impl AsyncFnOnce(&mut AsyncApp) -> Result<(), String> + 'static) {
    if !cx.update_global::<Jobs, _>(|jobs, _| jobs.busy.insert(extension.id)) {
        return;
    }
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        let result = work(cx).await;
        cx.update(|cx| finished(extension, result, cx));
    })
    .detach();
}

/// Looks for a newer version, and lets it wait for the next launch when it works at least as well
/// as the installed one. One that does not is skipped.
async fn stage(extension: &'static Extension, cx: &AsyncApp) -> Result<(), String> {
    let found = cx.background_spawn(async move {
        let release = extension.latest()?;
        if !extension.wants(&release) {
            return Ok(None);
        }
        let file = extension.download(&release)?;
        Ok::<_, String>(Some((release, file)))
    });
    let Some((release, file)) = found.await? else { return Ok(()) };
    let installed = extension.installed().ok_or("it was removed")?;
    let (new, old) = (trial(extension, &file, cx).await, trial(extension, &installed.file, cx).await);
    let problem = match (new, old) {
        (Err(e), Ok(_)) => Some(e),
        (Ok(new), Ok(old)) if new > old => Some(format!("{new} errors while starting, {old} before")),
        // the trial itself does not work now: look again tomorrow
        (_, Err(e)) => return Err(format!("could not try version {}: {e}", release.version)),
        _ => None,
    };
    match problem {
        Some(problem) => {
            extension.skip(&release);
            Err(format!("version {} is skipped: {problem}", release.version))
        }
        None => extension.stage(&file),
    }
}

/// Runs the extension in `file` apart from everything, with nothing stored and no tabs, and gives
/// how many errors in its code that shows (WebKit lacking something it uses is one). Fails when it
/// does not start, or its pages can not reach its background.
async fn trial(extension: &'static Extension, file: &Path, cx: &AsyncApp) -> Result<usize, String> {
    let loaded = open(file).await?;
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    // SAFETY: on the main thread, with live objects.
    let (controller, context, page) = unsafe {
        let controller = controller(&WKWebExtensionControllerConfiguration::nonPersistentConfiguration(mtm), &[POLYFILL, TRIAL_SCRIPT], mtm);
        let context = context(extension.id, &loaded)?;
        controller.loadExtensionContext_error(&context).map_err(|e| message(&e))?;
        let configuration = context.webViewConfiguration().ok_or("WebKit gave it no pages")?;
        let page = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), CGRect::default(), &configuration);
        let address = context.baseURL().URLByAppendingPathComponent(&NSString::from_str("manifest.json")).ok_or("WebKit gave it no address")?;
        page.loadRequest(&NSURLRequest::requestWithURL(&address));
        // its popup starts too
        context.actionForTab(None).and_then(|action| action.popupWebView());
        (controller, context, page)
    };
    let began = Instant::now();
    let mut answered = false;
    while began.elapsed() < TRIAL || (!answered && began.elapsed() < TRIAL_LIMIT) {
        cx.background_executor().timer(Duration::from_secs(1)).await;
        if !answered {
            answered = is_true(&page, "globalThis.tandomTrial === true").await;
        }
    }
    // SAFETY: as above.
    let errors = unsafe { context.errors() }.iter().map(|e| message(&e)).filter(|e| ["TypeError", "ReferenceError", "SyntaxError"].iter().any(|kind| e.contains(kind))).count();
    unsafe { controller.unloadExtensionContext_error(&context).ok() };
    if answered { Ok(errors) } else { Err("its pages can not reach its background".into()) }
}

async fn is_true(page: &WKWebView, script: &str) -> bool {
    evaluate(page, script, |result| result.downcast_ref::<NSNumber>().map(|result| result.boolValue())).await.unwrap_or(false)
}

/// What `script` gives in `page`, as `read` takes it; `None` when that is nothing, or it fails.
async fn evaluate<T: 'static>(page: &WKWebView, script: &str, read: fn(&AnyObject) -> Option<T>) -> Option<T> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    let sender = Cell::new(Some(sender));
    let done = RcBlock::new(move |result: *mut AnyObject, _: *mut NSError| {
        // SAFETY: WebKit passes a live object or null.
        let result = unsafe { result.as_ref() }.and_then(read);
        if let Some(sender) = sender.take() {
            sender.send(result).ok();
        }
    });
    // SAFETY: on the main thread, with a live webview.
    unsafe { page.evaluateJavaScript_completionHandler(&NSString::from_str(script), Some(&done)) };
    receiver.await.ok().flatten()
}

/// Turns an installed extension on or off; off, it keeps what it stored.
pub fn set_enabled(extension: &'static Extension, on: bool, cx: &mut App) {
    if let Err(e) = extension.set_enabled(on) {
        return finished(extension, Err(e), cx);
    }
    if !on {
        return finished(extension, unload(extension, false), cx);
    }
    cx.spawn(async move |cx| {
        let result = run(extension, cx).await;
        cx.update(|cx| finished(extension, result, cx));
    })
    .detach();
}

/// Deletes it with everything it stored.
pub fn remove(extension: &'static Extension, cx: &mut App) {
    finished(extension, unload(extension, true).and_then(|()| extension.remove()), cx);
}

/// The extensions that run, in the catalog's order.
pub fn running() -> Vec<&'static Extension> {
    HOST.with_borrow(|host| {
        let Some(host) = host else { return Vec::new() };
        let contexts = host.ivars().contexts.borrow();
        CATALOG.iter().filter(|extension| contexts.contains_key(extension.id)).collect()
    })
}

/// The text on an extension's icon for the page in `webview` (Bitwarden: how many logins it has).
pub fn badge(extension: &Extension, webview: &TandomWebView) -> String {
    let context = host().and_then(|host| host.ivars().contexts.borrow().get(extension.id).cloned());
    // SAFETY: the context is loaded and `webview` is a live tab of its controller.
    let action = context.and_then(|context| unsafe { context.actionForTab(Some(ProtocolObject::from_ref(webview))) });
    action.map(|action| unsafe { action.badgeText() }.to_string()).unwrap_or_default()
}

fn host() -> Option<Retained<Host>> {
    if !supported() {
        return None;
    }
    let mtm = MainThreadMarker::new()?;
    Some(HOST.with_borrow_mut(|host| host.get_or_insert_with(|| Host::new(mtm)).clone()))
}

/// Lets extensions work in the webviews made with `configuration`. Also when none is installed:
/// it can not be added to a webview later.
pub fn attach(configuration: &WKWebViewConfiguration) {
    if let Some(host) = host() {
        // SAFETY: a fresh configuration, before any webview uses it.
        unsafe { configuration.setWebExtensionController(Some(&host.ivars().controller)) };
    }
}

pub fn tab_opened(webview: &Retained<TandomWebView>) {
    if let Some(host) = host() {
        host.ivars().tabs.borrow_mut().push(Weak::from_retained(webview));
        // SAFETY: `webview` is live and was just added to the window's tabs.
        unsafe { host.ivars().controller.didOpenTab(ProtocolObject::from_ref(&**webview)) };
    }
}

pub fn tab_closed(webview: &Retained<TandomWebView>) {
    if let Some(host) = host() {
        host.ivars().tabs.borrow_mut().retain(|tab| tab.load().is_some_and(|tab| !std::ptr::eq(&*tab, &**webview)));
        // SAFETY: `webview` is still live here.
        unsafe { host.ivars().controller.didCloseTab_windowIsClosing(ProtocolObject::from_ref(&**webview), false) };
    }
}

/// The window all tabs are in, for `TandomWebView`.
pub fn window() -> Option<Retained<ExtensionWindow>> {
    host().map(ProtocolObject::from_retained)
}

/// Clicks an extension's icon, for the page in `webview`: its popup opens at the top of the page,
/// under `x` in the window.
pub fn click(extension: &'static Extension, webview: &TandomWebView, x: f64, cx: &App) {
    let Some(host) = host() else { return };
    host.ivars().popup_x.set(webview.convertPoint_fromView(CGPoint::new(x, 0.), None).x);
    let context = host.ivars().contexts.borrow().get(extension.id).cloned();
    if let Some(context) = context {
        // SAFETY: the context is loaded and `webview` is a live tab of its controller.
        unsafe { context.performActionForTab(Some(ProtocolObject::from_ref(webview))) };
        cx.spawn(async move |cx| watch(extension, cx).await).detach();
    }
}

/// Says so in the popup that opens now, and in the log, when it stays empty: an extension that
/// stops while starting shows nothing by itself.
async fn watch(extension: &'static Extension, cx: &AsyncApp) {
    let clicked = Instant::now();
    let script = format!("({POPUP_SCRIPT})({})", serde_json::Value::from(extension.name));
    let mut popup = None;
    loop {
        cx.background_executor().timer(Duration::from_secs(1)).await;
        if popup.is_none() {
            popup = host().and_then(|host| host.ivars().popup.borrow_mut().take_if(|popup| popup.id == extension.id));
        }
        let Some(popup) = &popup else {
            if clicked.elapsed() > POPUP_OPENS {
                return;
            }
            continue;
        };
        if !popup.popover.isShown() {
            return;
        }
        match evaluate(&popup.page, &script, |result| result.downcast_ref::<NSString>().map(|text| text.to_string())).await {
            Some(errors) if errors.is_empty() => return,
            // "Try again" may fail too, so it is still watched
            Some(errors) => tandom_core::log::warn(&format!("The {} extension: its popup stayed empty: {errors}", extension.name)),
            None => {}
        }
    }
}

/// Runs an extension, unless it is turned off (an update of one that is off leaves it off).
async fn run(extension: &'static Extension, cx: &AsyncApp) -> Result<(), String> {
    let created = host().ok_or("it needs macOS 15.4 or later")?.ivars().created;
    if extension.installed().is_some_and(|installed| !installed.started) {
        cx.background_executor().timer(STARTING.saturating_sub(created.elapsed())).await;
    }
    let enabled = || extension.installed().filter(|installed| installed.enabled);
    let Some(installed) = enabled() else { return Ok(()) };
    start(extension.id, &*open(&installed.file).await?)?;
    // turned off or removed while it was loading
    if enabled().is_none() {
        return unload(extension, false);
    }
    extension.set_started()
}

/// Reads the extension in `file`.
async fn open(file: &Path) -> Result<Retained<WKWebExtension>, String> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        let sender = Cell::new(Some(sender));
        let done = RcBlock::new(move |loaded: *mut WKWebExtension, error: *mut NSError| {
            // SAFETY: WebKit passes a live extension or a live error (or null).
            let result = match unsafe { (Retained::retain(loaded), error.as_ref()) } {
                (Some(loaded), _) => Ok(loaded),
                (None, Some(error)) => Err(message(error)),
                (None, None) => Err("WebKit gave no reason".to_string()),
            };
            if let Some(sender) = sender.take() {
                sender.send(result).ok();
            }
        });
        let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
        // SAFETY: called on the main thread, where WebKit also calls the block.
        unsafe { WKWebExtension::extensionWithResourceBaseURL_completionHandler(&url, &done, mtm) };
    }
    receiver.await.unwrap_or_else(|_| Err("WebKit did not answer".into()))
}

/// WebKit's own errors are stand-ins that forward `localizedDescription`, which objc2's checks in
/// debug builds take for a missing method; `description` they have themselves.
fn message(error: &NSError) -> String {
    // SAFETY: every object has `description`, which gives a string.
    let text: Retained<NSString> = unsafe { msg_send![error, description] };
    text.to_string()
}

/// Runs an extension, in the tabs that are open too.
fn start(id: &'static str, extension: &WKWebExtension) -> Result<(), String> {
    let host = host().ok_or("it needs macOS 15.4 or later")?;
    if host.ivars().contexts.borrow().contains_key(id) {
        return Ok(());
    }
    let context = context(id, extension)?;
    // SAFETY: on the main thread, with live objects.
    unsafe { host.ivars().controller.loadExtensionContext_error(&context) }.map_err(|e| message(&e))?;
    host.ivars().contexts.borrow_mut().insert(id, context);
    Ok(())
}

/// An extension with its address and permissions, ready to load.
fn context(id: &str, extension: &WKWebExtension) -> Result<Retained<WKWebExtensionContext>, String> {
    // SAFETY: on the main thread (extensions only live there), with live objects.
    unsafe {
        let context = WKWebExtensionContext::contextForExtension(extension);
        // its storage is kept under this name
        context.setUniqueIdentifier(&NSString::from_str(id));
        // WebKit's random address, with the other scheme
        let address = context.baseURL().host().and_then(|host| NSURL::URLWithString(&NSString::from_str(&format!("{SCHEME}://{host}"))));
        context.setBaseURL(&*address.ok_or("WebKit gave it no address")?);
        // Installing it was the consent; what its manifest lists as optional is not granted.
        let granted = WKWebExtensionContextPermissionStatus::GrantedExplicitly;
        for permission in extension.requestedPermissions().iter() {
            context.setPermissionStatus_forPermission(granted, &permission);
        }
        for pattern in extension.allRequestedMatchPatterns().iter() {
            context.setPermissionStatus_forMatchPattern(granted, &pattern);
        }
        Ok(context)
    }
}

/// A controller whose extension pages run `scripts` first.
fn controller(configuration: &WKWebExtensionControllerConfiguration, scripts: &[&str], mtm: MainThreadMarker) -> Retained<WKWebExtensionController> {
    // SAFETY: on the main thread, with a fresh configuration.
    unsafe {
        let pages = configuration.webViewConfiguration();
        pages.setApplicationNameForUserAgent(Some(&NSString::from_str(USER_AGENT)));
        for script in scripts {
            let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm), &NSString::from_str(script), WKUserScriptInjectionTime::AtDocumentStart, false,
            );
            pages.userContentController().addUserScript(&script);
        }
        configuration.setWebViewConfiguration(Some(&pages));
        WKWebExtensionMatchPattern::registerCustomURLScheme(&NSString::from_str(SCHEME), mtm);
        WKWebExtensionController::initWithConfiguration(WKWebExtensionController::alloc(mtm), configuration)
    }
}

/// Stops an extension. With `forget`, what it stored is deleted too.
fn unload(extension: &Extension, forget: bool) -> Result<(), String> {
    let Some(host) = host() else { return Ok(()) };
    let Some(context) = host.ivars().contexts.borrow_mut().remove(extension.id) else { return Ok(()) };
    let controller = host.ivars().controller.clone();
    // SAFETY: on the main thread; the block keeps what it uses alive.
    unsafe {
        let types = WKWebExtensionController::allExtensionDataTypes(MainThreadMarker::from(&*host));
        let (all, on) = (types.clone(), controller.clone());
        let found = RcBlock::new(move |record: *mut objc2_web_kit::WKWebExtensionDataRecord| {
            if let Some(record) = Retained::retain(record) {
                on.removeDataOfTypes_fromDataRecords_completionHandler(&all, &NSArray::from_retained_slice(&[record]), &RcBlock::new(|| {}));
            }
        });
        if forget {
            controller.fetchDataRecordOfTypes_forExtensionContext_completionHandler(&types, &context, &found);
        }
        controller.unloadExtensionContext_error(&context).map_err(|e| message(&e))
    }
}

/// A popup that was opened, until [`watch`] takes it.
struct Popup {
    id: String,
    popover: Retained<NSPopover>,
    page: Retained<WKWebView>,
}

pub struct HostIvars {
    controller: Retained<WKWebExtensionController>,
    created: Instant,
    /// The running extensions, by id.
    contexts: RefCell<HashMap<&'static str, Retained<WKWebExtensionContext>>>,
    /// Where the icon clicked last is, in its webview.
    popup_x: Cell<f64>,
    popup: RefCell<Option<Popup>>,
    tabs: RefCell<Vec<Weak<TandomWebView>>>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and `Host` does not implement `Drop`.
    /// What WebKit asks about the browser: one window with every browser tab in it.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HostIvars]
    pub struct Host;

    unsafe impl NSObjectProtocol for Host {}

    unsafe impl WKWebExtensionWindow for Host {
        #[unsafe(method_id(tabsForWebExtensionContext:))]
        fn tabs(&self, _context: &WKWebExtensionContext) -> Retained<NSArray<Tab>> {
            NSArray::from_retained_slice(&self.live_tabs().into_iter().map(ProtocolObject::from_retained).collect::<Vec<_>>())
        }

        #[unsafe(method_id(activeTabForWebExtensionContext:))]
        fn active_tab(&self, _context: &WKWebExtensionContext) -> Option<Retained<Tab>> {
            self.live_tabs().into_iter().find(|tab| !tab.isHiddenOrHasHiddenAncestor()).map(ProtocolObject::from_retained)
        }
    }

    unsafe impl WKWebExtensionControllerDelegate for Host {
        #[unsafe(method_id(webExtensionController:openWindowsForExtensionContext:))]
        fn open_windows(&self, _controller: &WKWebExtensionController, _context: &WKWebExtensionContext) -> Retained<NSArray<ExtensionWindow>> {
            NSArray::from_slice(&[ProtocolObject::from_ref(self)])
        }

        #[unsafe(method_id(webExtensionController:focusedWindowForExtensionContext:))]
        fn focused_window(&self, _controller: &WKWebExtensionController, _context: &WKWebExtensionContext) -> Option<Retained<ExtensionWindow>> {
            window()
        }

        /// A page of the extension itself (1Password's welcome) or a site (help, signing in). The
        /// extension gets the tab back: 1Password stops when it doesn't.
        #[unsafe(method(webExtensionController:openNewTabUsingConfiguration:forExtensionContext:completionHandler:))]
        fn open_tab(
            &self,
            _controller: &WKWebExtensionController,
            configuration: &WKWebExtensionTabConfiguration,
            context: &WKWebExtensionContext,
            done: &block2::DynBlock<dyn Fn(*mut Tab, *mut NSError)>,
        ) {
            // SAFETY: the configuration is live; the handler takes nulls for "no tab, no error".
            unsafe {
                let shown = self.live_tabs().into_iter().find(|tab| !tab.isHiddenOrHasHiddenAncestor());
                let opened = configuration.url().zip(shown).and_then(|(url, tab)| {
                    let scheme = url.scheme().map(|scheme| scheme.to_string()).unwrap_or_default();
                    match scheme.as_str() {
                        SCHEME => Some(tab.open_in_new_tab(&url, &*context.webViewConfiguration()?)),
                        "https" => Some(tab.open_in_new_tab(&url, &tab.configuration())),
                        _ => None,
                    }
                });
                let opened = opened.map(ProtocolObject::from_retained);
                done.call((opened.as_ref().map_or(std::ptr::null_mut(), |tab: &Retained<Tab>| Retained::as_ptr(tab).cast_mut()), std::ptr::null_mut()));
            }
        }

        #[unsafe(method(webExtensionController:presentPopupForAction:forExtensionContext:completionHandler:))]
        fn present_popup(
            &self,
            _controller: &WKWebExtensionController,
            action: &WKWebExtensionAction,
            context: &WKWebExtensionContext,
            done: &block2::DynBlock<dyn Fn(*mut NSError)>,
        ) {
            let shown = self.live_tabs().into_iter().find(|tab| !tab.isHiddenOrHasHiddenAncestor());
            // SAFETY: on the main thread, with a live action and a view that is in a window.
            unsafe {
                if let (Some(popover), Some(tab)) = (action.popupPopover(), shown) {
                    // under the toolbar's button; a webview's y axis points down
                    let at = CGRect::new(CGPoint::new(self.ivars().popup_x.get(), 0.), CGSize::new(1., 1.));
                    popover.showRelativeToRect_ofView_preferredEdge(at, &tab, NSRectEdge::MaxY);
                    *self.ivars().popup.borrow_mut() = action.popupWebView().map(|page| Popup { id: context.uniqueIdentifier().to_string(), popover, page });
                }
                done.call((std::ptr::null_mut(),));
            }
        }
    }
);

impl Host {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: fresh objects, set up before use; the delegate and the window are the host,
        // which lives as long as the app.
        unsafe {
            let controller = controller(&WKWebExtensionControllerConfiguration::defaultConfiguration(mtm), &[POLYFILL], mtm);
            let this = Self::alloc(mtm).set_ivars(HostIvars { controller, created: Instant::now(), contexts: RefCell::default(), popup_x: Cell::new(0.), popup: RefCell::default(), tabs: RefCell::new(Vec::new()) });
            let this: Retained<Self> = msg_send![super(this), init];
            this.ivars().controller.setDelegate(Some(ProtocolObject::from_ref(&*this)));
            this
        }
    }

    fn live_tabs(&self) -> Vec<Retained<TandomWebView>> {
        self.ivars().tabs.borrow().iter().filter_map(Weak::load).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_are_kept_off_extension_pages_only() {
        assert!(is_own_page("moz-extension://f52b60ac/app/app.html"));
        assert!(!is_own_page("https://moz-extension.test/"));
        assert!(!is_own_page("moz-extensions://x"));
    }
}
