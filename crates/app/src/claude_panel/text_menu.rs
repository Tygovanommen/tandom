//! The right-click menu for text in the panel: Cut, Copy, Paste and Select All, in the
//! conversation and in the input, drawn like the editor's ([`ClaudePanel::render_text_menu`]).

use gpui_kit::base::input::InputContextMenuCapabilities;
use gpui_kit::base::{ElementExt as _, TextSelection};

use super::*;

/// Where a right-click menu for text was opened.
pub(super) enum TextMenu {
    /// In the conversation, which can only be read. `copy` is what was selected when the menu
    /// opened (a click on the menu could clear it); `block` is the answer clicked, which Select
    /// All selects; `link` the web address right-clicked in it.
    Chat { at: Point<Pixels>, copy: String, block: Option<Entity<TextViewState>>, link: Option<String> },
    /// In the input: the commands run on it as its own menu ran them.
    Input { input: Entity<TextareaState>, at: Point<Pixels>, can: InputContextMenuCapabilities },
}

impl ui::MenuOwner for ClaudePanel {
    fn close_menu(&mut self) {
        self.text_menu = None;
    }
}

impl ClaudePanel {
    /// A right-click in the conversation, on the answer `block` when one was clicked, on the
    /// web address `link` in it when it was one.
    pub(super) fn open_chat_menu(
        &mut self,
        at: Point<Pixels>,
        block: Option<Entity<TextViewState>>,
        link: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut copy = TextSelection::selected_text(window, cx);
        if copy.is_empty() {
            // a selection of the answer's own, such as its Select All
            copy = block.as_ref().map(|block| block.read(cx).selected_text()).unwrap_or_default();
        }
        self.text_menu = Some(TextMenu::Chat { at, copy, block, link });
        cx.notify();
    }

    /// The input's right-click: our menu in place of the platform's.
    pub(super) fn open_input_menu(&mut self, input: Entity<TextareaState>, at: Point<Pixels>, cx: &mut Context<Self>) {
        let can = input.read(cx).context_menu_capabilities();
        self.text_menu = Some(TextMenu::Input { input, at, can });
        cx.notify();
    }

    pub(super) fn render_text_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.text_menu.as_ref()?;
        let row = |id: &'static str, label: &'static str, key: &str, enabled: bool| {
            if enabled {
                ui::menu_row(id, false)
            } else {
                ui::menu_row_disabled(id)
            }
            .child(div().flex_1().child(label))
            .child(ui::menu_hint(ui::shortcut(key)))
        };
        let mut link_rows = Vec::new();
        let (at, cut, copy, paste, select_all) = match menu {
            TextMenu::Chat { at, copy, block, link } => {
                if let Some(url) = link {
                    let open = url.clone();
                    link_rows = ui::link_menu_rows("claude-link-menu", url, cx, Box::new(move |_, _, cx| cx.emit(ClaudePanelEvent::OpenLink(open.clone()))));
                }
                let text = copy.clone();
                let block = block.clone();
                let copy = row("claude-text-menu-copy", "Copy", "C", !text.is_empty()).when(!text.is_empty(), |row| {
                    row.on_click(cx.listener(move |this, _, _, cx| {
                        this.text_menu = None;
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        cx.notify();
                    }))
                });
                let select_all = row("claude-text-menu-select-all", "Select All", "A", block.is_some()).when_some(block, |row, block| {
                    row.on_click(cx.listener(move |this, _, _, cx| {
                        this.text_menu = None;
                        block.update(cx, |block, cx| block.select_all(cx));
                        cx.notify();
                    }))
                });
                // (the conversation can not be edited: Cut and Paste are there, dimmed, as in a
                // read-only editor)
                (*at, row("claude-text-menu-cut", "Cut", "X", false), copy, row("claude-text-menu-paste", "Paste", "V", false), select_all)
            }
            TextMenu::Input { input, at, can } => {
                let run = |id: &'static str, label: &'static str, key: &str, enabled: bool, action: fn() -> Box<dyn Action>| {
                    let input = input.clone();
                    row(id, label, key, enabled).when(enabled, |row| {
                        row.on_click(cx.listener(move |this, _, window, cx| {
                            this.text_menu = None;
                            // The action goes to what has focus; make sure that is the input.
                            let focus = input.read(cx).focus_handle(cx);
                            window.focus(&focus, cx);
                            window.dispatch_action(action(), cx);
                            cx.notify();
                        }))
                    })
                };
                let editable = can.is_editable();
                (
                    *at,
                    run("claude-text-menu-cut", "Cut", "X", editable && can.is_copyable(), || Box::new(input::Cut)),
                    run("claude-text-menu-copy", "Copy", "C", can.is_copyable(), || Box::new(input::Copy)),
                    run("claude-text-menu-paste", "Paste", "V", editable, || Box::new(input::Paste)),
                    run("claude-text-menu-select-all", "Select All", "A", true, || Box::new(input::SelectAll)),
                )
            }
        };
        let popup = ui::menu_popup(px(220.), cx)
            .id("claude-text-menu")
            // a press on the menu leaves the selection it acts on as it is
            .keep_text_selection("claude-text-menu-keep")
            .when(!link_rows.is_empty(), |popup| popup.children(link_rows).child(ui::menu_separator()))
            .child(cut)
            .child(copy)
            .child(paste)
            .child(ui::menu_separator())
            .child(select_all);
        Some(ui::context_menu(at, 1, popup).into_any_element())
    }
}
