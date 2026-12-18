//! What the right-click menu of the file tree needs besides the panel itself: the "New File…" /
//! "New Directory…" dialog, the clipboard of copied files (shared with Finder on macOS), moving
//! to the Trash. "Show Git History" opens the Git panel (`git_panel.rs`).

use std::path::{Path, PathBuf};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api;

use crate::theme::px;
use crate::{theme, ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewKind {
    File,
    Directory,
}

impl NewKind {
    pub fn title(self) -> &'static str {
        match self {
            NewKind::File => "New File",
            NewKind::Directory => "New Directory",
        }
    }
}

pub enum NameEvent {
    /// The file or folder was made.
    Created(PathBuf),
}

/// Asks for a name and makes the file or folder in `dir`. A name may hold folders
/// ("Http/Kernel.php"), as in PhpStorm.
pub struct NameDialog {
    kind: NewKind,
    dir: PathBuf,
    input: Entity<InputState>,
    busy: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<NameEvent> for NameDialog {}

impl NameDialog {
    pub fn new(kind: NewKind, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = match kind {
            NewKind::File => "name.php, or folder/name.php",
            NewKind::Directory => "name, or a/b/c",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscriptions = vec![cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.confirm(window, cx),
            _ => {}
        })];
        NameDialog { kind, dir, input, busy: false, error: None, _subscriptions: subscriptions }
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.input.read(cx).value().to_string();
        if self.busy || name.trim().is_empty() {
            return;
        }
        self.busy = true;
        cx.notify();
        let (kind, dir) = (self.kind, self.dir.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    match kind {
                        NewKind::File => api::create_file(&dir, &name),
                        NewKind::Directory => api::create_dir(&dir, &name),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(path) => cx.emit(NameEvent::Created(path)),
                    Err(message) => this.error = Some(message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for NameDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let busy = self.busy;
        let typed = !self.input.read(cx).value().trim().is_empty();
        let disabled = busy || !typed;
        let content = div()
            .flex()
            .flex_col()
            .pt(px(6.))
            .gap(px(12.))
            .child(Input::new(&self.input).id("new-entry-input").disabled(busy))
            .child(div().text_size(theme::font_small()).text_color(theme::muted()).truncate().child(format!("In {}", self.dir.display())))
            .when_some(self.error.clone(), |col, error| {
                col.child(div().id("new-entry-error").text_size(theme::font_small()).text_color(theme::red_text()).child(error))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        ui::button("new-entry-cancel", "Cancel", ui::ButtonKind::Secondary, busy)
                            .when(!busy, |b| b.on_click(|_, window, cx| window.close_dialog(cx))),
                    )
                    .child(
                        ui::button("new-entry-create", if busy { "Creating…" } else { "Create" }, ui::ButtonKind::Primary(accent), disabled)
                            .when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx)))),
                    ),
            );
        ui::fade_in("new-entry-dialog", content)
    }
}

// ----- clipboard -----------------------------------------------------------------------------

/// Puts files on the clipboard: as files (Finder can paste them) and as their paths (a text
/// field gets the path, one per line).
pub fn copy_files(paths: &[PathBuf], cx: &mut App) {
    #[cfg(target_os = "macos")]
    if mac::write_files(paths) {
        return;
    }
    cx.write_to_clipboard(ClipboardItem::new_string(paths_text(paths)));
}

/// The files on the clipboard that still exist: copied here, in Finder, or paths as text.
pub fn files_on_clipboard(cx: &mut App) -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let files = mac::read_files();
        if !files.is_empty() {
            return files.into_iter().filter(|path| path.exists()).collect();
        }
    }
    let Some(item) = cx.read_from_clipboard() else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in item.entries() {
        if let ClipboardEntry::ExternalPaths(external) = entry {
            paths.extend(external.paths().iter().filter(|path| path.exists()).cloned());
        }
    }
    if paths.is_empty() {
        if let Some(found) = item.text().and_then(|text| crate::claude_panel::logic::pasted_paths(&text, |path| path.exists())) {
            paths = found;
        }
    }
    paths
}

pub fn paths_text(paths: &[PathBuf]) -> String {
    paths.iter().map(|path| path.display().to_string()).collect::<Vec<_>>().join("\n")
}

/// Moves a file or folder to the Trash (macOS); elsewhere it is deleted for good.
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return mac::trash(path);
    #[cfg(not(target_os = "macos"))]
    api::delete_path(path)
}

/// Whether [`move_to_trash`] can be undone.
pub const TRASH: bool = cfg!(target_os = "macos");

#[cfg(target_os = "macos")]
mod mac {
    use std::path::{Path, PathBuf};

    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeString, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSFileManager, NSString, NSURL};

    pub fn trash(path: &Path) -> Result<(), String> {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|error| format!("Could not move {} to the Trash: {}", path.display(), error.localizedDescription()))
    }

    /// One pasteboard item per file, each with its file URL and its path as text.
    pub fn write_files(paths: &[PathBuf]) -> bool {
        let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = paths
            .iter()
            .filter_map(|path| {
                let text = path.to_string_lossy();
                let url = NSURL::fileURLWithPath(&NSString::from_str(&text)).absoluteString()?;
                let item = NSPasteboardItem::new();
                let ok = unsafe {
                    item.setString_forType(&url, NSPasteboardTypeFileURL) && item.setString_forType(&NSString::from_str(&text), NSPasteboardTypeString)
                };
                ok.then(|| ProtocolObject::from_retained(item))
            })
            .collect();
        if items.is_empty() {
            return false;
        }
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        board.writeObjects(&NSArray::from_retained_slice(&items))
    }

    /// The file URLs on the clipboard, as paths.
    pub fn read_files() -> Vec<PathBuf> {
        let board = NSPasteboard::generalPasteboard();
        let Some(items) = board.pasteboardItems() else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|item| {
                let url = unsafe { item.stringForType(NSPasteboardTypeFileURL) }?;
                let path = NSURL::URLWithString(&url)?.path()?;
                Some(PathBuf::from(path.to_string()))
            })
            .collect()
    }
}
