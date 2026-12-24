//! Lets a screen reader into the web pages of the browser panel.
//!
//! AccessKit gives the window's content view a class of its own at run time, which answers "what
//! is in this view" with GPUI's elements only: a `WKWebView` in it can not be found. Here that
//! class learns to add the web views that show, to the children, the focus and "what is at this
//! point". Without assistive technology none of these are ever called.

use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{msg_send, sel, ClassType};
use objc2_app_kit::NSView;
use objc2_foundation::{NSArray, NSObjectProtocol as _, NSPoint, NSRect, NSSize};
use objc2_web_kit::WKWebView;

type Object = unsafe extern "C-unwind" fn(&NSView, Sel) -> *mut AnyObject;
type ObjectAt = unsafe extern "C-unwind" fn(&NSView, Sel, NSPoint) -> *mut AnyObject;

/// What AccessKit's class did before.
struct Before {
    children: Object,
    focus: Object,
    hit_test: ObjectAt,
}
static BEFORE: OnceLock<Before> = OnceLock::new();

/// Call this with a web view that is in its window. Does its work once.
pub fn reachable(web_view: &WKWebView) {
    if BEFORE.get().is_some() {
        return;
    }
    let Some(content) = web_view.window().and_then(|window| window.contentView()) else {
        return;
    };
    // SAFETY: every object has a class; `object_getClass` gives the one made at run time.
    let class = unsafe { objc2::ffi::object_getClass(Retained::as_ptr(&content).cast()) };
    // SAFETY: classes are never freed.
    let Some(known) = (unsafe { class.as_ref() }) else { return };
    if !known.name().to_string_lossy().starts_with("AccessKitSubclassOf") {
        return;
    }
    let class = class.cast_mut();
    // SAFETY: AccessKit adds these three methods to its class with exactly these signatures
    // (`subclass.rs`); the replacements have the same. All of it happens on the main thread.
    unsafe {
        let imp = |sel: Sel| known.instance_method(sel).map(|method| method.implementation());
        let (Some(old_children), Some(old_focus), Some(old_hit_test)) =
            (imp(sel!(accessibilityChildren)), imp(sel!(accessibilityFocusedUIElement)), imp(sel!(accessibilityHitTest:)))
        else {
            return;
        };
        let before = Before {
            children: std::mem::transmute::<Imp, Object>(old_children),
            focus: std::mem::transmute::<Imp, Object>(old_focus),
            hit_test: std::mem::transmute::<Imp, ObjectAt>(old_hit_test),
        };
        if BEFORE.set(before).is_err() {
            return;
        }
        let replace = |sel: Sel, imp: Imp| {
            let types = known.instance_method(sel).map_or(std::ptr::null(), |method| objc2::ffi::method_getTypeEncoding(method));
            objc2::ffi::class_replaceMethod(class, sel, imp, types);
        };
        replace(sel!(accessibilityChildren), std::mem::transmute::<Object, Imp>(children));
        replace(sel!(accessibilityFocusedUIElement), std::mem::transmute::<Object, Imp>(focus));
        replace(sel!(accessibilityHitTest:), std::mem::transmute::<ObjectAt, Imp>(hit_test));
    }
}

/// The pages in the window's content view that can be reached: none behind an open dialog.
fn pages(content: &NSView) -> Vec<Retained<NSView>> {
    if crate::access::dialog_open() { Vec::new() } else { web_views(content) }
}

/// The web views under `view` that show.
fn web_views(view: &NSView) -> Vec<Retained<NSView>> {
    let mut found = Vec::new();
    for child in view.subviews() {
        if child.isHidden() {
            continue;
        }
        if child.isKindOfClass(WKWebView::class()) {
            found.push(child);
        } else {
            found.extend(web_views(&child));
        }
    }
    found
}

unsafe extern "C-unwind" fn children(this: &NSView, sel: Sel) -> *mut AnyObject {
    let Some(before) = BEFORE.get() else { return std::ptr::null_mut() };
    // SAFETY: the method that was there, called as the runtime would.
    let own = unsafe { (before.children)(this, sel) };
    let pages = pages(this);
    if pages.is_empty() {
        return own;
    }
    // SAFETY: AccessKit's method gives an array, or nil.
    let own = unsafe { own.cast::<NSArray<AnyObject>>().as_ref() };
    let all: Vec<Retained<AnyObject>> =
        own.into_iter().flat_map(|own| own.iter()).chain(pages.into_iter().map(|page| page.into_super().into_super().into_super())).collect();
    Retained::autorelease_return(NSArray::from_retained_slice(&all)).cast()
}

unsafe extern "C-unwind" fn focus(this: &NSView, sel: Sel) -> *mut AnyObject {
    let Some(before) = BEFORE.get() else { return std::ptr::null_mut() };
    if let Some(responder) = this.window().and_then(|window| window.firstResponder()) {
        if let Ok(view) = responder.downcast::<NSView>() {
            if let Some(page) = pages(this).into_iter().find(|page| view.isDescendantOf(page)) {
                // SAFETY: a method every view has.
                return unsafe { msg_send![&page, accessibilityFocusedUIElement] };
            }
        }
    }
    // SAFETY: see `children`.
    unsafe { (before.focus)(this, sel) }
}

unsafe extern "C-unwind" fn hit_test(this: &NSView, sel: Sel, point: NSPoint) -> *mut AnyObject {
    let Some(before) = BEFORE.get() else { return std::ptr::null_mut() };
    if let Some(window) = this.window() {
        let at = window.convertRectFromScreen(NSRect::new(point, NSSize::new(0., 0.))).origin;
        for page in pages(this) {
            let inside = page.convertPoint_fromView(at, None);
            let bounds = page.bounds();
            let (x, y) = (inside.x - bounds.origin.x, inside.y - bounds.origin.y);
            if x >= 0. && y >= 0. && x < bounds.size.width && y < bounds.size.height {
                // SAFETY: a method every view has.
                return unsafe { msg_send![&page, accessibilityHitTest: point] };
            }
        }
    }
    // SAFETY: see `children`.
    unsafe { (before.hit_test)(this, sel, point) }
}

/// Test hook (`Shell::debug_inject`): asks for the window's elements as a screen reader does, so
/// that GPUI starts to keep them.
#[cfg(debug_assertions)]
pub fn wake(window: &gpui_kit::Window) -> String {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(RawWindowHandle::AppKit(handle)) = HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) else {
        return "no window".into();
    };
    // SAFETY: the handle is of a live window, on the main thread; its content view gives an array.
    let children: Option<Retained<NSArray<AnyObject>>> = unsafe {
        let view: &NSView = handle.ns_view.cast().as_ref();
        view.window().and_then(|window| window.contentView()).and_then(|view| objc2::msg_send![&view, accessibilityChildren])
    };
    children.map_or("nil".to_string(), |children| children.iter().map(|child| child.class().name().to_string_lossy().into_owned()).collect::<Vec<_>>().join(", "))
}
