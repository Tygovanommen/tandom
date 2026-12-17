//! Step 0 spike: one window that proves the pieces the real UI needs.
//! Left: file tree. Centre: tabs + code editor. Right: changes list, chat log, prompt box.
//! The patterns here are the ones described in docs/GPUI_NOTES.md; the real views replace this file.

use std::path::{Path, PathBuf};

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    dialog::{DialogClose, DialogFooter},
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState},
    label::Label,
    list::ListItem,
    notification::Notification,
    resizable::{h_resizable, resizable_panel},
    tab::{Tab, TabBar},
    tree::{tree, TreeItem, TreeState},
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use ws_core::api::{self, ClaudeEvent, ClaudeOptions, ClaudeSession, FileEntry, RepoStatus};

use crate::{assets, theme, Save};

/// A folder read on a background thread. Plain data, so it can cross threads.
struct FileNode {
    entry: FileEntry,
    children: Vec<FileNode>,
}

fn read_tree(dir: &Path, depth: usize) -> Vec<FileNode> {
    api::list_dir(dir)
        .into_iter()
        .filter(|e| e.name != "target")
        .map(|entry| {
            let children = if entry.is_dir && depth < 4 { read_tree(&entry.path, depth + 1) } else { Vec::new() };
            FileNode { entry, children }
        })
        .collect()
}

fn to_tree_items(nodes: Vec<FileNode>, depth: usize) -> Vec<TreeItem> {
    nodes
        .into_iter()
        .map(|n| {
            // The id is what comes back in click handlers; we use the full path.
            let item = TreeItem::new(n.entry.path.to_string_lossy().into_owned(), n.entry.name);
            if n.entry.is_dir {
                item.folder(true).expanded(depth == 0).children(to_tree_items(n.children, depth + 1))
            } else {
                item
            }
        })
        .collect()
}

/// The highlighter language for a file, by extension. Unknown names fall back to plain text.
/// There is no Vue grammar in gpui-kit 1.0.0; "html" is the closest that is built in.
fn language_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "php" | "phtml" => "php",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "json" | "jsonc" => "json",
        "md" | "markdown" => "markdown",
        "css" | "scss" => "css",
        "html" | "htm" | "vue" => "html",
        _ => "text",
    }
}

enum ChatLine {
    User(SharedString),
    Assistant(SharedString),
    Tool(SharedString),
    Info(SharedString),
}

pub struct Spike {
    root: PathBuf,
    status: Option<RepoStatus>,
    tree: Entity<TreeState>,
    editor: Entity<EditorState>,
    prompt: Entity<TextareaState>,
    ticket_name: Entity<InputState>,
    tabs: Vec<PathBuf>,
    active_tab: Option<usize>,
    dirty: bool,
    chat: Vec<ChatLine>,
    chat_scroll: ScrollHandle,
    busy: bool,
    claude: Option<ClaudeSession>,
    /// Dropping a Task cancels it, so long-running ones are kept here.
    _claude_events: Option<Task<()>>,
    /// Dropping a Subscription unsubscribes, so they are kept here.
    _subscriptions: Vec<Subscription>,
}

impl Spike {
    pub fn new(root: PathBuf, initial_file: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx));
        let editor = cx.new(|cx| {
            EditorState::new(window, cx).language("text").line_number(true).soft_wrap(false).indent_guides(true)
        });
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask Claude… (Enter sends, Shift+Enter adds a line)")
                .auto_grow(3, 8)
                .submit_on_enter(true)
        });
        let ticket_name = cx.new(|cx| InputState::new(window, cx).placeholder("LOGIN-42"));

        let subscriptions = vec![
            // Editor text changed by the user (set_value does not emit Change).
            cx.subscribe(&editor, |this, _editor, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && !this.dirty {
                    this.dirty = true;
                    cx.notify();
                }
            }),
            // Enter in the prompt box. subscribe_in gives us the window too.
            cx.subscribe_in(&prompt, window, |this, _prompt, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                    this.send_prompt(window, cx);
                }
            }),
        ];

        let mut this = Spike {
            root,
            status: None,
            tree,
            editor,
            prompt,
            ticket_name,
            tabs: Vec::new(),
            active_tab: None,
            dirty: false,
            chat: vec![ChatLine::Info("Stub Claude session. Type a prompt below.".into())],
            chat_scroll: ScrollHandle::new(),
            busy: false,
            claude: None,
            _claude_events: None,
            _subscriptions: subscriptions,
        };
        this.load_tree(cx);
        this.load_status(cx);
        if let Some(file) = initial_file {
            this.open_file(file, window, cx);
        }
        this
    }

    /// Background work, then update another entity on the main thread.
    fn load_tree(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let tree = self.tree.clone();
        cx.spawn(async move |_this, cx| {
            let nodes = cx.background_spawn(async move { read_tree(&root, 0) }).await;
            tree.update(cx, |tree, cx| tree.set_items(to_tree_items(nodes, 0), cx));
        })
        .detach();
    }

    /// Background work, then update this view. `this` is a WeakEntity: the update fails quietly
    /// if the view is gone.
    fn load_status(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        cx.spawn(async move |this, cx| {
            let status = cx.background_spawn(async move { api::repo_status(&root) }).await;
            this.update(cx, |this, cx| {
                this.status = Some(status);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.tabs.iter().position(|p| *p == path).unwrap_or_else(|| {
            self.tabs.push(path.clone());
            self.tabs.len() - 1
        });
        self.active_tab = Some(ix);
        cx.notify();

        // spawn_in: like spawn, but the task can reach the window (needed for set_value).
        cx.spawn_in(window, async move |this, cx| {
            let read_path = path.clone();
            let result = cx.background_spawn(async move { api::read_text(&read_path) }).await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(text) => {
                        this.editor.update(cx, |editor, cx| {
                            editor.set_highlighter(language_for(&path), cx);
                            editor.set_value(text, window, cx);
                        });
                        this.dirty = false;
                    }
                    Err(message) => window.push_notification(Notification::error(message), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.tabs.remove(ix);
        self.active_tab = if self.tabs.is_empty() { None } else { Some(ix.min(self.tabs.len() - 1)) };
        match self.active_tab {
            Some(ix) => self.open_file(self.tabs[ix].clone(), window, cx),
            None => {
                self.editor.update(cx, |editor, cx| editor.set_value("", window, cx));
                self.dirty = false;
            }
        }
        cx.notify();
    }

    /// Action handler (Cmd/Ctrl+S). Registered with `.on_action(cx.listener(Self::save))`.
    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.active_tab.and_then(|ix| self.tabs.get(ix)).cloned() else {
            return;
        };
        let text = self.editor.read(cx).value().to_string();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { api::write_text(&path, &text) }).await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        this.dirty = false;
                        window.push_notification(Notification::success("Saved"), cx);
                        this.load_status(cx);
                    }
                    Err(message) => window.push_notification(Notification::error(message), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn send_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.prompt.read(cx).value().trim().to_string();
        if text.is_empty() || self.busy {
            return;
        }
        self.prompt.update(cx, |prompt, cx| prompt.set_value("", window, cx));
        if self.claude.is_none() {
            self.start_claude(cx);
        }
        self.chat.push(ChatLine::User(text.clone().into()));
        if let Some(session) = &self.claude {
            match session.send(&text, &[]) {
                Ok(()) => self.busy = true,
                Err(message) => self.chat.push(ChatLine::Info(message.into())),
            }
        }
        self.chat_scroll.scroll_to_bottom();
        cx.notify();
    }

    /// A callback from another thread reaches the UI through a channel that a foreground task reads.
    fn start_claude(&mut self, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::unbounded::<ClaudeEvent>();
        let started = ClaudeSession::start(&self.root, &ClaudeOptions::default(), move |event| {
            let _ = tx.send_blocking(event);
        });
        match started {
            Ok(session) => self.claude = Some(session),
            Err(message) => self.chat.push(ChatLine::Info(message.into())),
        }
        self._claude_events = Some(cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let alive = this.update(cx, |this, cx| {
                    this.on_claude_event(event);
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    fn on_claude_event(&mut self, event: ClaudeEvent) {
        match event {
            ClaudeEvent::SessionStarted { session_id } => {
                self.chat.push(ChatLine::Info(format!("session {session_id}").into()))
            }
            ClaudeEvent::TextDelta(_) => {}
            ClaudeEvent::Text(text) => self.chat.push(ChatLine::Assistant(text.into())),
            ClaudeEvent::ToolUse { name, summary } => self.chat.push(ChatLine::Tool(format!("{name}  {summary}").into())),
            ClaudeEvent::ToolResult { .. } => {}
            ClaudeEvent::Done { cost_usd, .. } => {
                self.busy = false;
                if let Some(cost) = cost_usd {
                    self.chat.push(ChatLine::Info(format!("done, ${cost:.4}").into()));
                }
            }
            ClaudeEvent::Error(message) => {
                self.busy = false;
                self.chat.push(ChatLine::Info(message.into()));
            }
        }
        self.chat_scroll.scroll_to_bottom();
    }

    /// A modal dialog with an input. State that must survive re-renders (the input) is created
    /// in `new`, not inside the builder: the builder runs on every render of the dialog.
    fn open_new_ticket_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ticket_name.clone();
        let view = cx.entity();
        input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let input = input.clone();
            let view = view.clone();
            dialog
                .title("New ticket")
                .w(px(420.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(Label::new("Ticket key").text_color(theme::muted()))
                        .child(Input::new(&input)),
                )
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        .child(DialogClose::new().child(Button::new("cancel").label("Cancel")))
                        .child(Button::new("create").primary().label("Create").on_click(move |_, window, cx| {
                            let key = input.read(cx).value();
                            view.update(cx, |this, cx| {
                                this.chat.push(ChatLine::Info(format!("New ticket: {key}").into()));
                                cx.notify();
                            });
                            window.close_dialog(cx);
                        })),
                )
        });
    }

    // ----- rendering ---------------------------------------------------------------------

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let branch: SharedString = match &self.status {
            None => "…".into(),
            Some(s) => match (&s.error, &s.branch) {
                (Some(_), _) => "not a git repo".into(),
                (None, Some(b)) => format!("{b}  ·  {} changed", s.changed).into(),
                (None, None) => "no branch".into(),
            },
        };
        h_flex()
            .h(theme::BAR_HEIGHT)
            .flex_none()
            .px_3()
            .gap_3()
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Workspaces"))
            .child(
                h_flex()
                    .gap_1()
                    .text_color(theme::green())
                    // our own SVG, from crates/app/assets/icons
                    .child(Icon::default().path(assets::ICON_GIT_BRANCH).small())
                    .child(div().text_sm().text_color(theme::muted()).child(branch)),
            )
            .child(div().flex_1())
            .child(
                Button::new("new-ticket")
                    .small()
                    .icon(IconName::Plus)
                    .label("New ticket")
                    .on_click(cx.listener(|this, _, window, cx| this.open_new_ticket_dialog(window, cx))),
            )
            .child(
                Button::new("save")
                    .small()
                    .primary()
                    .label("Save")
                    .disabled(!self.dirty)
                    // a button can also just dispatch an action
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(Save), cx)),
            )
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        v_flex()
            .size_full()
            .bg(theme::panel())
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child("FILES"),
            )
            .child(
                tree(&self.tree, move |ix, entry, selected, _window, _cx| {
                    let item = entry.item();
                    let is_folder = entry.is_folder();
                    let icon = if !is_folder {
                        IconName::File
                    } else if entry.is_expanded() {
                        IconName::FolderOpen
                    } else {
                        IconName::Folder
                    };
                    let path = PathBuf::from(item.id.as_str());
                    let view = view.clone();
                    ListItem::new(ix)
                        .selected(selected)
                        .py_0p5()
                        .pl(px(16.) * entry.depth() + px(8.))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(Icon::new(icon).small().text_color(if is_folder {
                                    theme::accent()
                                } else {
                                    theme::muted()
                                }))
                                .child(item.label.clone()),
                        )
                        // The tree itself expands/collapses folders; we only handle files.
                        .on_click(move |_, window, cx| {
                            if !is_folder {
                                view.update(cx, |this, cx| this.open_file(path.clone(), window, cx));
                            }
                        })
                })
                .flex_1()
                .px_1()
                .text_sm(),
            )
    }

    fn render_centre(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.tabs.iter().enumerate().map(|(ix, path)| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let dirty = self.dirty && self.active_tab == Some(ix);
            Tab::new().label(name).when(dirty, |tab| tab.prefix(div().ml_2().text_color(theme::orange()).child("●"))).suffix(
                Button::new(("close-tab", ix))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_tab(ix, window, cx);
                    })),
            )
        });
        v_flex()
            .size_full()
            .bg(theme::background())
            .child(
                TabBar::new("tabs")
                    .children(tabs)
                    .when_some(self.active_tab, |bar, ix| bar.selected_index(ix))
                    .on_click(cx.listener(|this, ix: &usize, window, cx| {
                        if let Some(path) = this.tabs.get(*ix).cloned() {
                            this.open_file(path, window, cx);
                        }
                    })),
            )
            .child(if self.tabs.is_empty() {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme::muted())
                    .child("Pick a file on the left")
                    .into_any_element()
            } else {
                Editor::new(&self.editor)
                    .bordered(false)
                    .p_0()
                    .h_full()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(cx.theme().mono_font_size)
                    .into_any_element()
            })
    }

    fn render_right(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let files = self.status.as_ref().map(|s| s.files.clone()).unwrap_or_default();
        let file_count = files.len();
        v_flex()
            .size_full()
            .bg(theme::panel())
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child(format!("CHANGES ({file_count})")),
            )
            // uniform_list: virtualised, every row the same height. For long lists (changed files).
            .child(
                uniform_list("changes", file_count, move |range, _window, _cx| {
                    range
                        .map(|ix| {
                            let file = &files[ix];
                            let colour = match file.kind.as_str() {
                                "?" | "A" => theme::green(),
                                "D" => theme::orange(),
                                _ => theme::accent(),
                            };
                            h_flex()
                                .h(px(24.))
                                .px_3()
                                .gap_2()
                                .text_sm()
                                .child(div().w(px(12.)).text_color(colour).child(file.kind.clone()))
                                .child(div().truncate().child(file.path.clone()))
                        })
                        .collect::<Vec<_>>()
                })
                .h(px(120.))
                .flex_none(),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme::border())
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child("CLAUDE"),
            )
            // A plain scrolling column: needs an id, a bounded height (flex_1 + min_h_0) and overflow.
            .child(
                div()
                    .id("chat")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.chat_scroll)
                    .px_3()
                    .child(v_flex().gap_2().pb_2().children(self.chat.iter().map(|line| match line {
                        ChatLine::User(text) => div()
                            .px_2()
                            .py_1()
                            .rounded(theme::RADIUS)
                            .bg(theme::selected())
                            .child(text.clone())
                            .into_any_element(),
                        ChatLine::Assistant(text) => div().child(text.clone()).into_any_element(),
                        ChatLine::Tool(text) => h_flex()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded(theme::RADIUS)
                            .border_1()
                            .border_color(theme::border())
                            .text_sm()
                            .text_color(theme::muted())
                            .child(Icon::new(IconName::SquareTerminal).small())
                            .child(text.clone())
                            .into_any_element(),
                        ChatLine::Info(text) => {
                            div().text_xs().text_color(theme::muted()).child(text.clone()).into_any_element()
                        }
                    }))),
            )
            .child(
                v_flex()
                    .flex_none()
                    .p_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(Textarea::new(&self.prompt))
                    .child(
                        h_flex().justify_end().child(
                            Button::new("send")
                                .primary()
                                .small()
                                .label(if self.busy { "Working…" } else { "Send" })
                                .loading(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| this.send_prompt(window, cx))),
                        ),
                    ),
            )
    }
}

impl Render for Spike {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("spike")
            .size_full()
            .bg(theme::background())
            .text_color(theme::text())
            .font_family(cx.theme().font_family.clone())
            .text_size(theme::FONT_SIZE)
            // Key bindings only reach on_action handlers on the focus path, see main.rs.
            .key_context("Workspaces")
            .on_action(cx.listener(Self::save))
            .child(self.render_top_bar(cx))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("columns")
                        .child(resizable_panel().size(px(260.)).size_range(px(160.)..px(480.)).child(self.render_tree(cx)))
                        .child(resizable_panel().child(self.render_centre(cx)))
                        .child(resizable_panel().size(px(340.)).size_range(px(240.)..px(640.)).child(self.render_right(cx))),
                ),
            )
    }
}
