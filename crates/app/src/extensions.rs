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
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSError, NSOperatingSystemVersion, NSProcessInfo, NSRectEdge, NSString, NSURL};
use objc2_web_kit::{
    WKUserScript, WKUserScriptInjectionTime, WKWebExtension, WKWebExtensionAction, WKWebExtensionContext, WKWebExtensionContextPermissionStatus, WKWebExtensionController,
    WKWebExtensionControllerConfiguration, WKWebExtensionControllerDelegate, WKWebExtensionMatchPattern, WKWebExtensionTab, WKWebExtensionTabConfiguration,
    WKWebExtensionWindow, WKWebViewConfiguration,
};

use tandom_core::extensions::{Extension, CATALOG};

use crate::browser_panel::TandomWebView;

/// Extensions pick their code paths by the browser's name (Bitwarden breaks without one). Only
/// the extensions' own pages say this; websites see the browser's normal name.
const USER_AGENT: &str = "Firefox/140.0";

/// The scheme of the extensions' own pages, Firefox's too: Bitwarden's menu in a login field
/// stays empty on WebKit's own `webkit-extension`, which it does not know.
const SCHEME: &str = "moz-extension";

/// What the extensions' pages use and WebKit does not have yet. Without `Symbol.dispose`,
/// Bitwarden's login stops halfway.
const POLYFILL: &str = "for (const name of ['dispose', 'asyncDispose']) {
    if (!Symbol[name]) Object.defineProperty(Symbol, name, { value: Symbol('Symbol.' + name) });
}";

/// WebKit takes what is loaded in a controller's first five seconds for part of a browser that
/// starts, and does not tell an extension then that it was just installed. Bitwarden turns on
/// its menu in login fields when it hears that, so the first time an extension waits this long.
const STARTING: Duration = Duration::from_secs(6);

type Tab = ProtocolObject<dyn WKWebExtensionTab>;
type ExtensionWindow = ProtocolObject<dyn WKWebExtensionWindow>;

thread_local! {
    static HOST: RefCell<Option<Retained<Host>>> = const { RefCell::new(None) };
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
        if extension.installed().is_some_and(|installed| installed.enabled) {
            cx.spawn(async move |cx| {
                let result = run(extension, cx).await;
                cx.update(|cx| finished(extension, result, cx));
            })
            .detach();
        }
    }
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
            tandom_core::log::warn(&format!("Extension {}: {e}", extension.name));
            jobs.errors.insert(extension.id, e.into());
        }
    });
    cx.refresh_windows();
}

/// Downloads and starts it, or updates it (it keeps what it stored).
pub fn install(extension: &'static Extension, cx: &mut App) {
    if !cx.update_global::<Jobs, _>(|jobs, _| jobs.busy.insert(extension.id)) {
        return;
    }
    cx.refresh_windows();
    host(); // `STARTING` passes during the download
    cx.spawn(async move |cx| {
        let downloaded = cx.background_spawn(async move { extension.install() }).await;
        let result = match downloaded.and_then(|_| unload(extension, false)) {
            Ok(()) => run(extension, cx).await,
            failed => failed,
        };
        cx.update(|cx| finished(extension, result, cx));
    })
    .detach();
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
pub fn click(extension: &Extension, webview: &TandomWebView, x: f64) {
    let Some(host) = host() else { return };
    host.ivars().popup_x.set(webview.convertPoint_fromView(CGPoint::new(x, 0.), None).x);
    let context = host.ivars().contexts.borrow().get(extension.id).cloned();
    if let Some(context) = context {
        // SAFETY: the context is loaded and `webview` is a live tab of its controller.
        unsafe { context.performActionForTab(Some(ProtocolObject::from_ref(webview))) };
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
    load(extension, &installed.file).await?;
    // turned off or removed while it was loading
    if enabled().is_none() {
        return unload(extension, false);
    }
    extension.set_started()
}

/// Runs the extension in `file`, in the tabs that are open too.
async fn load(extension: &'static Extension, file: &Path) -> Result<(), String> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        let sender = Cell::new(Some(sender));
        let done = RcBlock::new(move |loaded: *mut WKWebExtension, error: *mut NSError| {
            // SAFETY: WebKit passes a live extension or a live error (or null).
            let result = match unsafe { (Retained::retain(loaded), error.as_ref()) } {
                (Some(loaded), _) => start(extension.id, &loaded),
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

fn start(id: &'static str, extension: &WKWebExtension) -> Result<(), String> {
    let host = host().ok_or("it needs macOS 15.4 or later")?;
    if host.ivars().contexts.borrow().contains_key(id) {
        return Ok(());
    }
    // SAFETY: on the main thread (WebKit's completion handler), with live objects.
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
        host.ivars().controller.loadExtensionContext_error(&context).map_err(|e| message(&e))?;
        host.ivars().contexts.borrow_mut().insert(id, context);
    }
    Ok(())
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

pub struct HostIvars {
    controller: Retained<WKWebExtensionController>,
    created: Instant,
    /// The running extensions, by id.
    contexts: RefCell<HashMap<&'static str, Retained<WKWebExtensionContext>>>,
    /// Where the icon clicked last is, in its webview.
    popup_x: Cell<f64>,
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

        /// A link in the popup (help, the web vault, signing in with SSO).
        #[unsafe(method(webExtensionController:openNewTabUsingConfiguration:forExtensionContext:completionHandler:))]
        fn open_tab(
            &self,
            _controller: &WKWebExtensionController,
            configuration: &WKWebExtensionTabConfiguration,
            _context: &WKWebExtensionContext,
            done: &block2::DynBlock<dyn Fn(*mut Tab, *mut NSError)>,
        ) {
            // SAFETY: the configuration is live; the handler takes nulls for "no tab, no error".
            unsafe {
                let url = configuration.url().and_then(|url| url.absoluteString()).map(|url| url.to_string());
                let shown = self.live_tabs().into_iter().find(|tab| !tab.isHiddenOrHasHiddenAncestor());
                if let (Some(url), Some(tab)) = (url.filter(|url| url.starts_with("https://")), shown) {
                    tab.open_in_new_tab(url);
                }
                done.call((std::ptr::null_mut(), std::ptr::null_mut()));
            }
        }

        #[unsafe(method(webExtensionController:presentPopupForAction:forExtensionContext:completionHandler:))]
        fn present_popup(
            &self,
            _controller: &WKWebExtensionController,
            action: &WKWebExtensionAction,
            _context: &WKWebExtensionContext,
            done: &block2::DynBlock<dyn Fn(*mut NSError)>,
        ) {
            let shown = self.live_tabs().into_iter().find(|tab| !tab.isHiddenOrHasHiddenAncestor());
            // SAFETY: on the main thread, with a live action and a view that is in a window.
            unsafe {
                if let (Some(popover), Some(tab)) = (action.popupPopover(), shown) {
                    // under the toolbar's button; a webview's y axis points down
                    let at = CGRect::new(CGPoint::new(self.ivars().popup_x.get(), 0.), CGSize::new(1., 1.));
                    popover.showRelativeToRect_ofView_preferredEdge(at, &tab, NSRectEdge::MaxY);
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
            let configuration = WKWebExtensionControllerConfiguration::defaultConfiguration(mtm);
            let pages = configuration.webViewConfiguration();
            pages.setApplicationNameForUserAgent(Some(&NSString::from_str(USER_AGENT)));
            let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm), &NSString::from_str(POLYFILL), WKUserScriptInjectionTime::AtDocumentStart, false,
            );
            pages.userContentController().addUserScript(&script);
            configuration.setWebViewConfiguration(Some(&pages));
            WKWebExtensionMatchPattern::registerCustomURLScheme(&NSString::from_str(SCHEME), mtm);
            let controller = WKWebExtensionController::initWithConfiguration(WKWebExtensionController::alloc(mtm), &configuration);
            let this = Self::alloc(mtm).set_ivars(HostIvars { controller, created: Instant::now(), contexts: RefCell::default(), popup_x: Cell::new(0.), tabs: RefCell::new(Vec::new()) });
            let this: Retained<Self> = msg_send![super(this), init];
            this.ivars().controller.setDelegate(Some(ProtocolObject::from_ref(&*this)));
            this
        }
    }

    fn live_tabs(&self) -> Vec<Retained<TandomWebView>> {
        self.ivars().tabs.borrow().iter().filter_map(Weak::load).collect()
    }
}
