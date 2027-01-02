# GPUI notes

Patterns, pitfalls and API notes collected while building Tandom on GPUI through `gpui-kit`. The
code patterns come from `crates/app/src/` (`main.rs`, `theme.rs`, `assets.rs` and the views); read
those files for the full context. Sections are in the order they were written, so later sections
can refine earlier ones. Do not guess GPUI APIs from memory: they change often. Look them up:

- crate sources: `~/.cargo/registry/src/*/gpui-component-1.2.0/src/` (styled components),
  `gpui-base-1.2.0/src/` (behaviour: `input/`, `tree.rs`, `resizable/`), `gpui-0.3.0/src/` (GPUI)
- the library's own docs (`git clone --depth 1 --branch v1.2.0 https://github.com/longbridge/gpui-kit`):
  `skills/gpui-kit/SKILL.md` (component catalogue with import paths), `skills/gpui-kit/references/`
  (`usage.md`, `gpui/async.md`, `gpui/action.md`, `gpui/layout-style.md`, ...), `examples/editor`,
  `examples/dock`
- per-component pages: `https://gpui-kit.com/component/<name>.md`

## Stack and versions

| Crate | Version | Role |
|---|---|---|
| `gpui-kit` | `=1.2.0` (crates.io) | the only UI dependency; re-exports everything below |
| `gpui` | 0.3.0 (official crates.io release, chosen by gpui-kit's default `gpui-pre` feature) | framework |
| `gpui-component` / `gpui-base` | 1.2.0 | styled components / behaviour |
| `gpui-kit-assets` | 1.2.0 | bundled Lucide icons |
| `tree-sitter` | 0.27.3 | highlighting |

`gpui_platform_apple` and `gpui_platform_macos` come from `vendor/`, with two changes that keep the app
from standing still: while macOS has no drawing buffer free, and when an input method does not answer a click. `vendor/README.md` says what to do with it
when GPUI is updated.
Bugs of GPUI and gpui-kit that are left in: `docs/KNOWN_ISSUES.md`.

The fallback (`gpui` + `gpui-component` by git rev) was not needed. `Cargo.lock` is committed-ready
and pins all 896 packages; do not run `cargo update`.

`crates/app/Cargo.toml`:

```toml
[dependencies]
tandom_core = { path = "../core" }
gpui-kit = { version = "=1.2.0", features = [
    "tree-sitter",              # editor highlighting; includes JSON
    "tree-sitter-php",          # and one feature per language, see the file
] }
async-channel = "2"

[features]
driver = ["gpui-kit/driver"]    # scripted clicks/typing in debug builds, see "Running"
```

Imports: `use gpui_kit::*;` is GPUI itself. Components are under `gpui_kit::component::...`.
Never add `gpui` or `gpui-component` as direct dependencies.

Languages: `language_for` in `crates/core/src/files.rs` maps a file name to a language (its `LANGUAGES`
lists them all); the grammars are the `tree-sitter-*` features in `crates/app/Cargo.toml`.
`crates/app/src/languages.rs` adds what gpui-kit has no grammar for (Dockerfile, INI, `.env`, XML) and
adapts the highlight queries to our theme; `vue.rs` makes "vue" from the HTML grammar. Blade, Twig and
ERB are shown as HTML, SCSS and Less as CSS. Pitfalls:

- For the same text the FIRST rule of a query wins, so own rules go before the grammar's.
- A capture name the theme does not have (`@conditional`, `@spell`) gives plain text, also over a
  colour of a later rule. `languages.rs` renames them.
- A query that does not fit its grammar falls back to plain text silently; a test in `languages.rs`
  builds the highlighter of every language.
- The grammars are big: together they took the release binary from 39 to 79 MB (SQL 13, Kotlin 6, C# 5).

Mermaid diagrams: `crates/core/src/mermaid.rs` makes the SVG (the `merman` crate), `crates/app/src/mermaid.rs`
draws it as a block of the Markdown view (`markdown_block_parser` and `markdown_block_renderer`). Pitfalls:

- GPUI's SVG renderer does not see the fonts given to `add_fonts`. It only loads those of the system and two
  files at fixed asset paths; `SVG_FONTS` in `assets.rs` puts Inter there.
- `SvgRequest::with_environment` replaces the theme, so `with_native_theme` comes after it.
- `merman` needs its `parity-svg` feature: without it, it refuses many usual diagrams.

## Rust toolchain

Use a current stable Rust (`rustup update`). gpui 0.3.0 uses std APIs that older toolchains do not
have yet (`str::trim_prefix`, `mem::DropGuard`); a build that fails with
`E0658 use of unstable library feature` means the toolchain is too old.

## Linux system packages

Known to work on Ubuntu 24.04:

```sh
apt-get update
apt-get install -y build-essential pkg-config cmake clang libssl-dev libfontconfig1-dev \
  libfreetype6-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-dev libx11-xcb-dev libxcb1-dev \
  libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxcb-xkb-dev libwayland-dev \
  libvulkan-dev libasound2-dev libzstd-dev libglib2.0-dev \
  mesa-vulkan-drivers vulkan-tools xvfb imagemagick x11-utils fonts-dejavu-core fonts-liberation
```

The first line of packages is for compiling; the last line is for running headless (lavapipe software
Vulkan, Xvfb, `import` for screenshots, fonts). This is a superset; the minimal set was not worked out.

## Running headless and taking screenshots (Linux)

```sh
scripts/make-fixture.sh                 # projects folder with 14 workspaces (acme: 2 repos + ticket LOGIN-42, chat, kassa with ticket PAY-7, ...), at /tmp/ws-projects
scripts/run-xvfb.sh                     # builds with --features driver, starts the app on :99 with HOME=/tmp/ws-home
scripts/drive.py /tmp/ws.sock 'wait 1500' 'click id:ticket-switcher' 'shot /tmp/menu.png' 'key escape'
scripts/drive.py /tmp/ws.sock 'key ctrl-shift-o' 'type login' 'wait 1200' 'key enter' 'shot /tmp/hit.png'
scripts/drive.py /tmp/ws.sock quit
scripts/verify-ui.sh                    # the whole end-to-end check; writes target/ui-shots/*.png
```

The app reads `TANDOM_PROJECTS_DIR` (overrides the saved projects folder, nothing is written back) and
keeps its state under `$XDG_CONFIG_HOME/tandom/` (`state.json`, `ui-state.txt`), so a temp
`HOME` keeps the real state out of tests.

By hand, without the scripts:

```sh
Xvfb :99 -screen 0 1440x900x24 &
export DISPLAY=:99
cargo build -p tandom
TANDOM_PROJECTS_DIR=/tmp/ws-projects HOME=/tmp/ws-home target/debug/tandom &
sleep 5 && import -window root /tmp/shot.png
```

- `run-xvfb.sh` builds with `--features driver` and starts the app with
  `GPUI_KIT_DRIVER=socket:/tmp/ws.sock`. The driver is part of gpui-kit: it accepts one command per
  line (`click <selector|x y>`, `type <text>`, `key ctrl-s`/`key secondary-s`/`key enter`,
  `find role:button`, `wait <ms>`, `quit`, ...) and answers one JSON line each. Selectors:
  `label:Save`, `label:"New ticket"`, `id:close-tab-0`, `role:button`, `nth=N`. A failed lookup
  lists the visible labels, which is a quick way to see what is on screen. Full protocol:
  `website/docs/driver.md` in the gpui-kit repo.
- The driver's own `screenshot` command fails on Linux/X11 ("render_to_image not implemented for
  this platform"), so `drive.py` has a `shot <file>` pseudo-command that calls ImageMagick `import`.
- The driver's `appearance dark|light` command reloads the library theme and wipes our colour
  overrides. Do not use it.
- Rendering is wgpu on Vulkan via lavapipe (`vulkaninfo --summary` shows `llvmpipe`). The
  `libEGL warning: DRI3 error` lines on stderr are harmless.
- Element ids the scripts use: `workspace-switcher`, `ticket-switcher`, `ticket-item-N`, `new-ticket`,
  `finish-ticket`, `rail-workspace-N`, `tree-row-N`, `repo-menu-N`, `result-N`, `editor-tab-N`,
  `close-tab-N`, `new-ticket-*`, `finish-*`, `close-*`, `open-in-*`. Selectors by `label:` only find
  library components; our own elements are found by id (see "Shell round" below).
- Xvfb has no window manager, so the window never gets focus and `window.is_window_active()` stays
  false (the 5 s git poll then does not run). `xdotool windowfocus $(xdotool search --name Workspaces)`
  gives it focus; `verify-ui.sh` does that.
- Build times here (2 cores, `[profile.dev] debug = 0`): see the end of this file. `target/` is ~5 GB.
  Building with and without `--features driver` keeps both sets of artefacts, switching is fast.

## Patterns

### App and window setup (`main.rs`)

```rust
use gpui_kit::*;

actions!(tandom, [Save, Quit]);     // gpui_kit::actions!, unit structs

fn main() {
    gpui_kit::application().with_assets(assets::AppAssets).run(move |cx: &mut App| {
        gpui_kit::init(cx);             // must be first
        theme::apply(cx);
        // key bindings and cx.on_action: see "Actions and key bindings"
        cx.on_window_closed(|cx, _window_id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(800.)), cx))),
            window_min_size: Some(size(px(800.), px(500.))),
            titlebar: Some(TitlebarOptions { title: Some("Workspaces".into()), ..Default::default() }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| spike::Spike::new(root, initial_file, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
```

Use `gpui_kit::open_window`, not `cx.open_window`: it wraps the view in the library's `Root`, which
draws dialogs, notifications and tooltips (and is what the driver hooks into).

### A view: entity + Render

A view is a struct with `impl Render`. It lives in an `Entity<T>` made by `cx.new(|cx| T::new(..))`.
`render` runs again after `cx.notify()`. Build elements in `render`; keep state in the struct.

```rust
pub struct Spike {
    tree: Entity<TreeState>,            // stateful components: keep their state entity
    editor: Entity<EditorState>,
    tabs: Vec<PathBuf>,
    dirty: bool,
    _claude_events: Option<Task<()>>,   // dropping a Task cancels it
    _subscriptions: Vec<Subscription>,  // dropping a Subscription unsubscribes
    // ...
}

impl Render for Spike {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("spike")
            .size_full()
            .bg(theme::background())
            .text_color(theme::text())
            .font_family(cx.theme().font_family.clone())
            .text_size(theme::font_size())
            .key_context("Workspaces")
            .on_action(cx.listener(Self::save))
            .child(self.render_top_bar(cx))
            .child(/* ... */)
    }
}
```

Sub-parts can be plain methods returning `impl IntoElement` (as in the spike) or their own
entities (`Entity<Sidebar>` as a child: `.child(self.sidebar.clone())`). For the real app, make each
panel its own entity so it re-renders alone.

### State updates and notify

Inside the view's own handlers: change fields, then `cx.notify()`.
From outside: `entity.update(cx, |this, cx| { ...; cx.notify(); })`. Read with `entity.read(cx)`.

```rust
self.editor.update(cx, |editor, cx| editor.set_value("", window, cx));
let text = self.editor.read(cx).value().to_string();
```

### Background work, then update the UI

`tandom_core` calls block; run them with `cx.background_spawn` inside a foreground task.
`this` is a `WeakEntity<Self>`; `.update` returns `Err` if the view is gone, hence `.ok()`.

```rust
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
```

When the follow-up needs the `Window` (setting input text, notifications), use `spawn_in` and
`update_in`:

```rust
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
```

Only `Send` data can cross into `background_spawn`: plain structs, `PathBuf`, `String`. Build
`TreeItem`s and other UI values after the `.await`, on the foreground.

Callbacks from another thread (the Claude session) reach the UI through a channel read by a
foreground task that the view keeps:

```rust
let (tx, rx) = async_channel::unbounded::<ClaudeEvent>();
let started = ClaudeSession::start(&self.root, &[], None, move |event| {
    let _ = tx.send_blocking(event);
});
// ...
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
```

### Click handlers

`cx.listener` turns a method-style closure into a handler with access to the view:

```rust
Button::new("new-ticket")
    .small()
    .icon(IconName::Plus)
    .label("New ticket")
    .on_click(cx.listener(|this, _, window, cx| this.open_new_ticket_dialog(window, cx)))
```

Any `div()` can be clickable, but it needs an id first: `div().id("row-1").on_click(...)`.
Where no `Context<Self>` is at hand (inside tree/list row builders), capture `cx.entity()`:

```rust
let view = cx.entity();
// ...
.on_click(move |_, window, cx| {
    if !is_folder {
        view.update(cx, |this, cx| this.open_file(path.clone(), window, cx));
    }
})
```

`cx.stop_propagation()` inside a handler keeps the click from also reaching the parent (used for
the close button inside a tab).

### Actions and key bindings

```rust
#[cfg(target_os = "macos")]
const MOD: &str = "cmd";
#[cfg(not(target_os = "macos"))]
const MOD: &str = "ctrl";
let key = |k: &str| -> &'static str { Box::leak(format!("{MOD}-{k}").into_boxed_str()) };
cx.bind_keys([
    KeyBinding::new(key("s"), Save, Some("Workspaces")),
    KeyBinding::new(key("q"), Quit, None),
]);
cx.on_action(|_: &Quit, cx| cx.quit());        // app-wide handler
```

View-level handler: `.key_context("Workspaces")` and `.on_action(cx.listener(Self::save))` on the
view's root element, with

```rust
fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) { /* ... */ }
```

A view-level action only fires while keyboard focus is somewhere inside that element (editor,
input, tree). Ctrl+S was checked with focus in the editor. A button can dispatch the same action:
`.on_click(|_, window, cx| window.dispatch_action(Box::new(Save), cx))`.

### Flex layout and theme colours

`h_flex()` = row with centred items, `v_flex()` = column (`gpui_kit::component::{h_flex, v_flex}`).
Tailwind-like methods: `.gap_2() .px_3() .py_1() .p_3() .size_full() .w(px(260.)) .h(px(40.))
.flex_1() .flex_none() .min_h_0() .items_center() .justify_end() .border_b_1() .rounded(px(6.))
.text_sm() .text_xs() .truncate()`.

```rust
h_flex()
    .h(theme::BAR_HEIGHT)
    .flex_none()
    .px_3()
    .gap_3()
    .bg(theme::panel())
    .border_b_1()
    .border_color(theme::border())
    .child(div().font_weight(FontWeight::SEMIBOLD).child("Workspaces"))
    .child(div().flex_1())                       // spacer
    .child(/* buttons */)
```

Conditional pieces: `use gpui_kit::prelude::FluentBuilder as _;` then `.when(cond, |el| ...)` and
`.when_some(option, |el, value| ...)`. Two branches of different element types need
`.into_any_element()` on both.

Three resizable columns:

```rust
div().flex_1().min_h_0().child(
    h_resizable("columns")
        .child(resizable_panel().size(px(260.)).size_range(px(160.)..px(480.)).child(self.render_tree(cx)))
        .child(resizable_panel().child(self.render_centre(cx)))
        .child(resizable_panel().size(px(340.)).size_range(px(240.)..px(640.)).child(self.render_right(cx))),
)
```

The spike uses `h_resizable` rather than the dock (`gpui_kit::component::dock`): our layout is
fixed (files | editor | Claude), and the dock needs every panel to implement its `Panel` trait and
brings draggable tabs we do not want. Dock was not tried.

### Theming (`theme.rs`)

Two layers:

1. Our tokens: `theme::BACKGROUND` etc. (a `Tone`: one hex for the dark and one for the light theme) and `theme::background()` etc. (`Hsla`), plus
   sizes as functions: `radius()`, `font_size()`, `mono_font_size()`, `bar_height()`. Use these on
   our own elements. They are functions because they follow the interface zoom (below).
2. The library theme (a GPUI global): `theme::apply(cx)` and `theme::set_colours(..)` overwrite its
   colour slots with our tokens, so buttons, inputs, tabs, tree rows, dialogs, scrollbars and the
   editor follow. Read it with `cx.theme()` (`use gpui_kit::component::ActiveTheme as _;`), e.g.
   `cx.theme().mono_font_family`.

```rust
Theme::change(mode, None, cx);              // loads the default dark or light theme, replaces all colours
Theme::update(cx, |t| {                     // so overrides go in a second step
    t.radius = RADIUS;
    t.background = background();
    t.foreground = text();
    t.muted_foreground = muted();
    t.primary = accent();
    t.button_primary = accent();
    // ... see theme.rs for the full mapping
    let mut highlight = (*t.highlight_theme).clone();       // editor colours live here
    highlight.style.editor_background = Some(background());
    t.highlight_theme = Arc::new(highlight);
});
```

Naming traps: the library's `muted` and `accent` are **background** colours (subdued surface, hover
surface). Our muted text colour is `muted_foreground`; our accent is `primary`. Buttons have their
own slots (`button_primary`, `button_secondary`, `button`, each with `_hover`, `_active`,
`_foreground`) and ignore `primary`. `t.list` is a settings struct; the list colour is
`t.colors.list`. Syntax colours are in `highlight.style.syntax` (not changed by the spike: the
default dark set is used).

Colours are in the constants of `theme.rs`; new slots of the library go in `paint`.

A theme is a row of backgrounds and lines in `theme::surfaces`, on top of Dark or Light; add its name to
`ColourTheme` in core, and the contrast test covers it. A colour of our own is a `theme::tone(dark, light)`, and becomes a `Hsla` (`theme::hsla(..)`) only while
drawing. Do not keep a `Hsla` in a view: it would stay when the user picks another theme. What is
drawn once and kept (a Mermaid picture) remembers `theme::on_screen()` and is made again when that
changed.

### Text and fonts

Strings are children: `.child("text")`, `.child(format!(...))`, `.child(shared_string.clone())`.
Store display text as `SharedString` (cheap to clone each render). Style on the element or a
parent: `.text_color(..) .text_size(px(14.)) .text_sm() .font_weight(FontWeight::SEMIBOLD)
.font_family(..)`. Text style is inherited by children.

UI font: `cx.theme().font_family`; code font: `cx.theme().mono_font_family` and
`cx.theme().mono_font_size` (set in `theme::apply`). The defaults resolve to system fonts (on Linux, `fonts-dejavu-core` and `fonts-liberation` are known to work;
running without any font package was not tried). `Label::new("Ticket key")` is the library's
text element for form labels.

### Scrolling

Plain scrolling column: needs an **id**, a bounded height, and overflow. `ScrollHandle` lets code
scroll it.

```rust
div()
    .id("chat")
    .flex_1()
    .min_h_0()
    .overflow_y_scroll()
    .track_scroll(&self.chat_scroll)     // chat_scroll: ScrollHandle, created with ScrollHandle::new()
    .px_3()
    .child(v_flex().gap_2().pb_2().children(self.chat.iter().map(|line| /* element */)))
// elsewhere: self.chat_scroll.scroll_to_bottom();
```

Long lists with equal-height rows (changed files, sidebar): `uniform_list` only builds visible rows.

```rust
uniform_list("changes", file_count, move |range, _window, _cx| {
    range
        .map(|ix| {
            let file = &files[ix];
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
.flex_none()
```

The closure is `'static`, so it owns its data (here a cloned `Vec`). Not used in the spike but in
the library: `.overflow_y_scrollbar()` (`gpui_kit::component::scroll::ScrollableElement`, adds a
visible scrollbar), `v_virtual_list` (rows of different heights), `List` with a `ListDelegate`
(search + selection), and `message_scroller::MessageScroller` (auto-scrolling chat list; worth a
look for the Claude panel).

### Tree

```rust
use gpui_kit::component::tree::{tree, TreeItem, TreeState};
use gpui_kit::component::list::ListItem;

let tree = cx.new(|cx| TreeState::new(cx));

// fill (after background loading); id = full path, label = file name
let item = TreeItem::new(n.entry.path.to_string_lossy().into_owned(), n.entry.name);
if n.entry.is_dir {
    item.folder(true).expanded(depth == 0).children(to_tree_items(n.children, depth + 1))
} else {
    item
}
// ...
tree.update(cx, |tree, cx| tree.set_items(to_tree_items(nodes, 0), cx));

// render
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
        .pl(px(16.) * entry.depth() + px(8.))        // indentation is ours to draw
        .child(h_flex().gap_2().child(Icon::new(icon).small()).child(item.label.clone()))
        .on_click(move |_, window, cx| {
            if !is_folder {
                view.update(cx, |this, cx| this.open_file(path.clone(), window, cx));
            }
        })
})
.flex_1()
.px_1()
.text_sm()
```

The tree expands/collapses folders on click itself (our `on_click` is extra) and binds the arrow
keys. It is
virtualised. `set_items` replaces the whole tree (expanded state comes from the items you pass), so
for lazy loading or refresh keep your own set of expanded paths and listen to
`TreeEvent::Expanded(id)` / `Collapsed(id)` via `cx.subscribe(&tree, ...)`. The spike reads four
levels eagerly; the real file tree should load folders on expand. Mark empty folders with
`.folder(true)` or they render as files. `tree(..).context_menu(...)` exists for right-click menus
(not tried).

### Tabs

```rust
use gpui_kit::component::tab::{Tab, TabBar};

let tabs = self.tabs.iter().enumerate().map(|(ix, path)| {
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
TabBar::new("tabs")
    .children(tabs)
    .when_some(self.active_tab, |bar, ix| bar.selected_index(ix))
    .on_click(cx.listener(|this, ix: &usize, window, cx| { /* select tab *ix */ }))
```

`TabBar` only draws the bar; which content shows is our own `active_tab` state. `TabBar::on_click`
replaces per-tab `on_click`. Variants: `.underline() .pill() .segmented() .outline()`;
`.prefix()/.suffix()` put elements at the bar's ends; `.context_menu(...)` gives a per-tab
right-click menu (not tried). Selecting and closing tabs were both checked by script.

### Editor

```rust
use gpui_kit::component::input::{Editor, EditorState, InputEvent};

let editor = cx.new(|cx| {
    EditorState::new(window, cx).language("text").line_number(true).soft_wrap(false).indent_guides(true)
});

// set text + language (does not emit Change)
editor.update(cx, |editor, cx| {
    editor.set_highlighter(language_for(&path), cx);    // "php", "typescript", "json", ... or "text"
    editor.set_value(text, window, cx);
});

// get text
let text = self.editor.read(cx).value().to_string();     // .text() gives the Rope without copying

// change events (keep the Subscription in the view)
cx.subscribe(&editor, |this, _editor, event: &InputEvent, cx| {
    if matches!(event, InputEvent::Change) && !this.dirty {
        this.dirty = true;
        cx.notify();
    }
})

// render
Editor::new(&self.editor)
    .bordered(false)
    .p_0()
    .h_full()
    .font_family(cx.theme().mono_font_family.clone())
    .text_size(cx.theme().mono_font_size)
```

Language names are those accepted by `Language::from_str` in
`gpui-component-1.2.0/src/highlighter/languages.rs` (file extensions like `"ts"`, `"md"` also
work); unknown names give plain text. `Editor::readonly(true)` exists. Undo/redo, selection,
folding, indent guides and line numbers come built in. A find/replace panel exists but is off by
default: `EditorState::new(..).searchable(true)` (not tried).

The spike has **one** `EditorState` and reloads the file when you switch tabs, which drops unsaved
edits and undo history. The real editor needs one `Entity<EditorState>` per open file (create it
when the file is opened, keep it in the tab, render the active one).

### Text input and textarea

```rust
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState, InputEvent};

let ticket_name = cx.new(|cx| InputState::new(window, cx).placeholder("LOGIN-42"));
let prompt = cx.new(|cx| {
    TextareaState::new(window, cx)
        .placeholder("Ask Claude… (Enter sends, Shift+Enter adds a line)")
        .auto_grow(3, 8)                // rows: min, max
        .submit_on_enter(true)          // Enter emits PressEnter, Shift+Enter inserts a newline
});

// submit on Enter; subscribe_in also hands us the window
cx.subscribe_in(&prompt, window, |this, _prompt, event: &InputEvent, window, cx| {
    if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
        this.send_prompt(window, cx);
    }
})

// read, clear, focus
let text = self.prompt.read(cx).value().trim().to_string();
self.prompt.update(cx, |prompt, cx| prompt.set_value("", window, cx));
input.update(cx, |input, cx| input.focus(window, cx));

// render
Input::new(&self.ticket_name)
Textarea::new(&self.prompt)
```

`InputState`, `TextareaState` and `EditorState` are three types (aliases of one generic) with the
same core methods (`value`, `set_value`, `placeholder`, `focus`); mode-specific ones only exist on
the right type (`auto_grow`/`submit_on_enter` on textarea, `line_number`/`language` on editor). A
single-line `Input` emits `PressEnter` without any setting.

### Buttons

```rust
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _};

Button::new("save").small().primary().label("Save").disabled(!self.dirty).on_click(...)
Button::new("send").primary().small().label("Send").loading(self.busy).on_click(...)
Button::new(("close-tab", ix)).ghost().xsmall().icon(IconName::Close).on_click(...)
```

The id must be unique among siblings; `("name", index)` makes ids for rows. Variants: default,
`.primary() .ghost() .danger() .success() .warning() .link()`. Sizes: `.xsmall() .small()
.large()`. The variant, size and `disabled` methods come from traits: without the imports above the
compiler says "private field, not a method".

### Modal dialogs

```rust
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::dialog::{DialogClose, DialogFooter};

fn open_new_ticket_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let input = self.ticket_name.clone();       // state created in new(), not in the builder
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
            .child(v_flex().gap_2().child(Label::new("Ticket key").text_color(theme::muted())).child(Input::new(&input)))
            .footer(
                DialogFooter::new()
                    .gap_2()
                    .child(DialogClose::new().child(Button::new("cancel").label("Cancel")))
                    .child(Button::new("create").primary().label("Create").on_click(move |_, window, cx| {
                        let key = input.read(cx).value();
                        view.update(cx, |this, cx| { /* use key */ cx.notify(); });
                        window.close_dialog(cx);
                    })),
            )
    });
}
```

The builder closure runs on every render of the dialog: create entities before, clone handles
inside. Escape closes it (checked); so do the X and, by default,
a click outside (`.overlay_closable(false)` turns that off). For "are you sure" questions (Finish Ticket)
use `window.open_alert_dialog(cx, |alert, _, _| alert.title(..).description(..).show_cancel(true)
.on_ok(|_, _, _| true))` (from the library docs; not tried in the spike). Toasts:
`window.push_notification(Notification::success("Saved"), cx)` / `Notification::error(msg)`.

In the spike the Cancel button stretches to fill the footer row;
cosmetic, to be fixed when the dialogs are built.

### Icons

Library icons (Lucide): `Icon::new(IconName::Folder).small().text_color(theme::accent())`, or pass
`IconName::Plus` straight to `Button::icon`. `gpui_kit::assets::Assets` bundles only the ~100 icons
in `~/.cargo/registry/src/*/gpui-kit-assets-1.2.0/default-icons.txt`; an `IconName` outside that
list renders blank unless `gpui_kit::assets::AllAssets` (all ~1800, bigger binary) is used instead.

Our own SVGs:

1. put the file in `crates/app/assets/icons/` (stroke/fill `currentColor`; GPUI paints an SVG as a
   single-colour mask in the text colour, multi-colour SVGs do not work as icons)
2. add a line to `ICONS` in `crates/app/src/assets.rs`
   (`("icons/git-branch.svg", include_bytes!("../assets/icons/git-branch.svg"))`)
3. use it: `Icon::default().path(assets::ICON_GIT_BRANCH).small()`

`AppAssets` serves our files and falls back to the library's `Assets`; it is passed to
`application().with_assets(..)` in `main.rs`.

## Pitfalls hit

- **Old Rust**: gpui 0.3.0 does not compile on Rust 1.97 without the wrapper described above.
- **`KeyBinding::new("secondary-s", ..)` panics at startup** (`InvalidKeystrokeError`). `secondary`
  only works in the driver and `KeyBinding::load`. Use `cmd-`/`ctrl-` behind `cfg(target_os)`.
- `Button::disabled`, `.primary()`, `.small()` need `Disableable`, `ButtonVariants`, `Sizable` in
  scope.
- `cx.on_window_closed` takes `|cx, window_id|` and returns a `Subscription` that must be
  `.detach()`ed.
- Buttons ignore `theme.primary`; set `button_primary*` (a white "Send" button was the symptom).
- `theme.list` is settings, not a colour (`theme.colors.list`).
- `Theme::change` and setting `theme.mode` reload the theme and drop colour overrides.
- Subscriptions and tasks stop when dropped: store them in the view (`_subscriptions`, `_task`) or
  `.detach()` tasks.
- A scrolling `div` without `.id(..)` does not compile; without a bounded height (`flex_1()` +
  `min_h_0()` inside a flex column) it does not scroll.
- `uniform_list`, tree row and dialog builders are `'static` closures: clone what they need, use
  `cx.entity()` + `view.update(..)` instead of `cx.listener`.
- The driver's `screenshot` does not work on Linux; use `import`.
- An empty folder in the tree looks like a file unless `.folder(true)` is set.
- `gpui_kit::*` exports a `test` macro only with the `test-support`/`driver` feature; if a test
  module in `crates/app` glob-imports `gpui_kit::*`, `#[test]` may resolve to GPUI's macro. Import
  names explicitly in test modules.
- The first frame takes a few seconds under lavapipe; wait ~1.5 s before the first screenshot.

## Shell round: patterns and pitfalls (ui-shell)

Found while building the real window (`crates/app/src/shell.rs` and friends). All of it ran here.

- **App-wide actions.** Bindings with context `None` plus `cx.on_action(|_: &Save, cx| ..)` fire
  whatever has focus, but the handler runs while the window is being updated: a
  `window_handle.update(cx, ..)` inside it fails silently ("window not found"). Wrap the body in
  `cx.defer(move |cx| ..)` (see `with_shell` in `main.rs`).
- **Own elements and the driver.** `div().id("x").test_support()` (`gpui_kit::TestSupportExt`) makes
  an element findable as `id:x`. Its return type differs with and without the `driver` feature, so
  helpers return `impl Clickable` (a trait alias for the fluent traits, `ui.rs`) instead of naming
  it. Use string ids (`ElementId::Name(format!("row-{ix}").into())`), not `("row", ix)` tuples.
- **Multi-colour SVGs.** `img("file-icons/php.svg")` loads from the asset source and keeps the
  file's colours (the file-type icons). `svg().path(..)` paints a one-colour mask.
- **Fonts.** `cx.text_system().add_fonts(vec![Cow::Borrowed(bytes)])` in `theme::apply`, then
  `t.font_family = "Inter".into()`. JetBrains Mono draws `->` as an arrow unless the element has
  `.font_features(FontFeatures::disable_ligatures())`.
- **Syntax colours.** `ThemeStyle` has private fields and `HighlightTheme` is non-exhaustive: write
  the colours as a small JSON theme, `ThemeRegistry::global_mut(cx).load_themes_from_str(json)`,
  take `registry.themes().get(name)?.highlight` and assign it to a clone of `t.highlight_theme`
  (`theme.rs`).
- **`uniform_list` rows.** A row does not fill the list's width by itself: wrap it in
  `div().w_full().px(..)` and give the inner row `w_full()`; margins on the row itself make
  `flex_1()` children collapse. `flex_shrink` takes a number (`.flex_shrink(1.)`).
- **Menus.** A popup is an `absolute()` child of a `relative()` wrapper around its button, wrapped
  in `deferred(..).with_priority(1)` so it paints above the panels; `.occlude()` plus
  `.on_mouse_down_out(..)` closes it. The click that closes it is also the click on its button:
  remember what was just closed for a moment or the menu reopens (`Shell::toggle_menu`). A context
  menu uses `deferred(anchored().position(point).snap_to_window_with_margin(px(8.)))`.
- **Arrow keys in an `Input`.** They are bound to the library's `MoveUp`/`MoveDown`/`Escape` actions;
  `.capture_action(cx.listener(|this, _: &MoveUp, ..| { ..; cx.stop_propagation() }))` on a parent
  takes them for a result list. `Input::new(&state).appearance(false).bordered(false)` removes the
  library's box so our own search box can hold it. `set_value` does not emit `Change` (checked).
- **Resizable columns with gaps.** `h_resizable(..).with_state(&entity)` keeps sizes across renders;
  `.with_handle_appearance(Rc::new(|_, _, _| None))` hides the hairline; put half of the gap as
  padding inside each `resizable_panel()` so the invisible handle sits in the middle of the gap.
- **Scrollbars.** `ui::scrollbar(&handle, vertical)` (the library's 6 px thumb that grows to 8 px on
  hover; a fixed width in `.styles(..)` for every state stops that animation) as the last child of a
  `relative()` parent; `UniformListScrollHandle` and `ScrollHandle` both work. The code editor draws its own: give it ours with
  `editor_state.set_scrollbar_renderer(Some(ui::editor_scrollbars()))` (type in
  `gpui_kit::base::input`). `t.scrollbar_mode = ScrollbarMode::Always` keeps them visible.
- **Dialogs.** The content is an entity (`dialog.child(entity.clone())`) that draws its own buttons,
  so they can follow its state; `.overlay_closable(false)` for anything that must not be dismissed
  by a stray click. A plain `Dialog` has no default buttons.
- **Window focus.** `cx.observe_window_activation(window, |this, window, cx| ..)` and
  `window.is_window_active()`; `window.set_window_title(..)`.
- **Title bar.** macOS: `TitlebarOptions { appears_transparent: true, traffic_light_position }` and
  `.window_control_area(WindowControlArea::Drag)` on our bar (not run on a Mac yet). Elsewhere the
  system title bar stays and ours is the row below it.

## Round 2: patterns and pitfalls (r2-shell)

Found while building the rail, git menu, settings, notification cards and animations. Ran here
under Xvfb unless a line says otherwise.

- **Animations that cost nothing while idle.** Three tools, all of which stop asking for frames
  when they are done and all of which honour `cx.reduce_motion()`:
  - *Appear* (menus, cards, hover cards): `element.with_animation(id, Animation::new(160ms)
    .with_easing(ease_out_quint()), |el, t| el.opacity(t).top(px(4.) * (1. - t)))`
    (`gpui_kit::AnimationExt`; `ui::pop_in`). It runs once each time the element with that id
    appears; keep the id stable while it is on screen (a card uses its own id, not its index, or
    it fades in again when the card above it closes). The result is an `AnimationElement`, no
    longer a `Div`: apply it last. `top()` on a `relative()` element shifts it without moving its
    neighbours.
  - *Value transitions* (hover colours, the switch knob, the tab underline):
    `gpui_kit::base::motion::transition(id, target, Transition::new(120ms), window, cx) -> T`
    returns the value on its way to `target` and requests frames only while it moves. `T` is
    anything with `Lerp` (`Hsla`, `Pixels`, `f32`). It needs `window` and `cx`, so it lives in a
    `RenderOnce` component (`ui::Fade`, `ui::Toggle`) or in a `render` that has the window.
    Fading from "no background" must go to the same colour with alpha 0 (`hover.opacity(0.)`),
    not to `transparent_black()`, or the colour passes through grey.
  - *Dialogs*: the library's `Dialog` already slides and fades in and out by itself.
  - *Opening and closing* (`collapse.rs`, 180 ms). Side panels in a resizable split: while
    one moves it stays `visible`, `size_range(full..full)` holds it at its full size (the caller's
    range sets `min_w`/`max_w`, which win over the state's `flex_basis`), and a negative margin on
    its outer edge (`ml`/`mr`/`mb`, plain `Styled` on `ResizablePanel`) pushes it out while the
    neighbour flexes into the room; the split's container must `overflow_hidden()`. The
    preferences in `ResizableState` are untouched. A panel hidden when the split was first laid
    out is `resize_panel`ed once, on the frame after it is fully open. Tree folders in a
    `uniform_list` can not change a row's height, so the rows below the folder are drawn offset
    by `-delta * row_height * (1 - t)` with an opaque background, over children fading in (or
    the closed folder's old rows, hung absolutely below it, fading out). In a plain list
    (branch popup) `gpui_kit::base::MotionReveal::new(id, progress, child)` clips a block to
    `progress` of its measured height. Chevrons are one right-pointing svg turned with
    `with_transformation(Transformation::rotate(radians(..)))`.
- **Hover as state.** `.hover(|s| ..)` is applied at paint time and can not be animated. For a
  fade, keep "is hovered" in element state: `window.use_keyed_state(id, cx, |_, _| false)` gives
  an `Entity<bool>` tied to the element id; set it from `.on_hover(..)` and `cx.notify()` on it,
  which re-renders the view the element is in. A `Div` takes one `on_hover` listener, so a
  wrapper that uses it must offer its own callback (`Fade::on_hover_change`).
- **A component that still chains like a div.** `#[derive(IntoElement)] struct Fade { base:
  Stateful<Div>, .. }` plus `impl Styled` (`self.base.style()`), `ParentElement`
  (`self.base.extend(..)`), `InteractiveElement` (`self.base.interactivity()`) and an empty
  `StatefulInteractiveElement` impl: callers keep writing `.flex().child(..).on_click(..)`, and
  `RenderOnce::render` gets the window. Call `.test_support()` on the base at the end of `render`.
- **Reduced motion.** gpui 0.3 has `cx.reduce_motion()` / `cx.set_reduce_motion(bool)` but
  nothing sets it from the operating system (no platform code calls it). The app sets it from the
  "Reduce motion" switch in settings (`Shell::apply_ui_settings`).
- **Title bar double click.** `window.titlebar_double_click()` does what the macOS setting says
  (zoom, minimise or nothing); `window.zoom_window()` toggles maximise on X11. On macOS a window with `WindowOptions::app_owns_titlebar_drag: true` gets neither
  dragging nor the double click from AppKit, so the app does both: `window.start_window_move()`
  on the first mouse move with the left button down, and `click_count() == 2` on the same region
  (this is what the library's own `TitleBar` does). **Not run on a Mac.** `WindowControlArea::Drag`
  is ignored on macOS (no hit test callback); it is still set for Linux. Under Xvfb
  there is no window manager, so maximising can not be seen here either.
- **Enter closes a library dialog.** A `Dialog` handles the `Confirm` action (Enter) by closing,
  also while a text field inside has focus and its own Enter handling. `.on_ok(|_, _, _| false)`
  keeps it open (the handler's result says whether to close).
- **Ctrl+K in inputs.** The library binds `ctrl-k` (delete to end of line), `ctrl-a`, `ctrl-e`
  and other Emacs keys in the `Input` key context on every platform. A binding with a context
  wins over one without, so an app-wide Ctrl+K never fires while an editor has focus unless it is
  bound in `Some("Input")` as well (`main.rs`). On macOS the app uses Cmd and is not affected.
- **Bounds of children.** `div().on_children_prepainted(|bounds: Vec<Bounds<Pixels>>, window, cx|
  ..)` (on `Div`, before `.id(..)`) gives the window bounds of each child after layout. Store
  them and `cx.notify(entity_id)` when they changed; the next frame can then place an
  `absolute()` child (the sliding tab underline) over one of them. An absolute child of a
  scrolling container scrolls with the content.
- **A fade over a scrolling list.** `div().absolute().bottom_0().h(px(36.)).bg(linear_gradient(180.,
  linear_color_stop(color.opacity(0.), 0.), linear_color_stop(color, 1.)))` as a sibling after the
  list; it has no listeners, so clicks go through. `ScrollHandle::offset().y` (0 or negative) and
  `max_offset().y` tell whether there is more above or below; re-render on
  `.on_scroll(..)` so the fades follow.
- **Name before branch in one row** (a row where one text has priority and the other disappears
  when there is no room): a `flex_wrap()` container with a fixed height and `overflow_hidden()`,
  the name with `flex_shrink(1.)`, the branch with `flex_grow(1.)`, `flex_basis(px(0.))` and a
  `min_w`. While both fit on one line the branch takes the rest and truncates; when the branch's
  minimum no longer fits it wraps to a second line that the height cuts off, and only then does
  the name start to shrink.
- **Folder picker.** `cx.prompt_for_paths(PathPromptOptions { files: false, directories: true,
  multiple: false, prompt })` returns a oneshot receiver of `Result<Option<Vec<PathBuf>>>`; await
  it in `cx.spawn_in`. It can fail on Linux without a portal: keep a text field as the other way
  in. Not clicked through here (no portal under Xvfb).
- **Live editor font size.** Editors read `cx.theme().mono_font_size`; `Theme::update(cx, |t|
  t.mono_font_size = px(n))` followed by `cx.refresh_windows()` changes every open editor at once.
- **Driver additions.** `move <target>` hovers, `click <target> right`, `click <target> count=2`,
  `drag x y to x y`, `find id:x` (answers `"count":N`; `scripts/verify-ui.sh` has a `has` helper).
  A plain `div().id("x")` is invisible to the driver: it needs `.test_support()`.
- **Injecting Claude panel events in tests.** Start the app with `WS_DEBUG_INJECT=<file>`; the key
  Ctrl+Alt+Shift+F9 then reads the file and feeds each line to the shell as a panel event
  (`finished<TAB>ticket dir<TAB>session title<TAB>ok|error|stopped`,
  `attention<TAB>ticket dir<TAB>session title<TAB>reason`). Without the variable the key is not
  bound.
- New element ids: `rail-workspace-N` (rail position, newest first), `rail-dot-N`, `rail-card`,
  `rail-close`, `all-ws-item-N` (the workspace switcher's list), `settings`, `settings-*` (the
  Settings dialog's sidebar rows are `settings-page-<name>`, the search field `settings-search`),
  `commit-file-N`, `commit-confirm|push|cancel|toggle-all`, `commit-error`,
  `branch-create|cancel`, `branch-error`, `card-N`, `card-action-N`,
  `card-close-N`, `close-ws-cancel|discard`, `title-bar-left|centre`, `git-running`.
- Merged from the Mac branch: `toggle-claude-panel` (title bar, only while the Claude panel is
  collapsed; `claude-hide` hides it; the Files panel hides with `files-hide` and comes back from
  the active `rail-workspace-N`), `editor-add` (the + after the editor tabs: `editor-add-file`, and
  `editor-add-browser`, macOS only like the browser tabs `editor-tab-browser-N`), `background-tasks`, `background-task-N`.
  The title bar is two layers: the centred label, and above it the switchers and toggles with
  the `title-bar-left|centre` regions between them. `scripts/fake-claude.sh` has a `subagent`
  scenario for the background tasks chip.

### Claude panel: effort, permissions, scrolling tabs (round 3)

- **Pickers under the input.** Model (`claude-model`, with the effort under the models:
  `claude-effort-choice-N`, which keep the popover open) and permissions (`claude-permissions`, `claude-permissions-choice-N`) are library `Popover`s
  with our own surface. Their trigger container is what the row lays out: pass
  `.trigger_style(StyleRefinement::default().min_w_0().flex_shrink(1.))` or the button never
  gets narrower than its text. How much they say depends on the width of the row in the last
  frame (a `canvas` stores it in an `Rc<Cell<Pixels>>` and `cx.notify(entity_id)`s when the
  tier changes): from 430 px everything, below that no "Attach" label and no model detail,
  below 330 px the effort only as an icon on the model button and permissions only as an icon. Labels truncate as a last resort.
- **Session tabs that scroll.** Measured with the driver in the demo and in the app: the strip
  was laid out right (340 px wide in a 380 px panel, ~1500 px of tabs) and synthetic wheel
  events scrolled it. What did not work: (1) gpui 0.3's x-only scroll container moves by
  `delta.x` whenever it is not zero and maps `delta.y` only when `delta.x` is exactly 0; a
  vertical trackpad swipe almost always has a bit of `delta.x`, so the strip crawled. An extra
  `.on_scroll(..)` on the strip adds `dy - dx` for mostly vertical events
  (`logic::tab_strip_scroll_fix`; both listeners add to the same offset, so their order does not
  matter). (2) Nothing showed that more tabs exist: now a fade and a chevron button
  (`claude-tabs-left|right`) appear at a side with hidden tabs. (3) The active tab is scrolled
  into view once per change of the shown session (`scroll_to_item` from `render`, which waits
  until the tab has been laid out). Real macOS input events were not posted (that would move
  the user's cursor); the Mac path (`gpui-fast-macos` `events.rs`) builds the same
  `ScrollEvent` with `ScrollDelta::Pixels` for trackpads and `Lines` for wheels.
- **Icons.** The library's default bundle has `Battery`, `BatteryLow|Medium|Full|Charging`
  (used for effort), `TriangleAlert`, `ChevronLeft|Right`, but no shield or lock: the
  permissions shield is an inline SVG image like the paperclip.

### Core API added in round 2

| Item | What it is |
|---|---|
| `git_fetch(repo_dir) -> Result<String, GitError>` | `git fetch --all --prune`. `Ok` is one line for the user. |
| `git_pull(repo_dir, rebase: bool) -> Result<String, GitError>` | `git pull --ff-only`; with `rebase`, `git pull --rebase` (a conflict aborts the rebase). Never merges. |
| `git_push(repo_dir) -> Result<String, GitError>` | `git push`, or `git push -u origin <branch>` without an upstream. Never forces. |
| `git_commit(repo_dir, paths: &[String], message) -> Result<String, GitError>` | Stages and commits exactly `paths` (`FileChange::path` values, incl. deleted and untracked); other staged changes stay staged. |
| `git_branches(repo_dir) -> Result<BranchList, GitError>` | `BranchList { current, local, remote_only }`. |
| `git_create_branch(repo_dir, name)`, `git_switch_branch(repo_dir, name)` | `git switch -c` / `git switch`; git's refusal (local changes) comes back as `GitErrorKind::LocalChanges`. |
| `GitError { kind, message }`, `GitErrorKind` | `CannotFastForward`, `Credentials` (message ends with a "run it once in a terminal" hint), `NoUpstream`, `LocalChanges`, `Conflict`, `Rejected`, `Invalid`, `Other`. |
| `AppState.ui: UiSettings { editor_font_size, notify_in_app, notify_native, reduce_motion }` | Defaults 13, on, on, off; `ui.font_size()` clamps to 9..28. A missing or malformed `ui` loads as the default. |
| `AppState.rail: Vec<PathBuf>` | Workspace folders on the rail, newest first. Restored at start; with Settings → Workspaces → Reopen workspaces off (`UiSettings.keep_workspaces`) the shell clears it and adds only the workspace it shows. |

## Round 3: view tabs in the editor pane

- `EditorPane::open_view(key, TabIcon, Entity<V>, title_fn, focus, window, cx)` shows any view in
  a tab after the file tabs (browser tabs, Markdown previews, diffs). Opening a key that is open
  shows that tab. `title_fn(&V, &App)` is read on every render and the pane observes the view,
  so a title can follow the view's state. Also `activate_view(key)`, `view::<V>(key)`,
  `active_view_key()`, `view_keys()`, `close_view(key)`. `Cmd+W`, `Ctrl+Tab`, middle click and the
  close button work on them like on files. View tabs are not restored after a restart.
- Ids: a view tab is `editor-tab-<key>` with close button `close-tab-<key>`; file tabs keep
  `editor-tab-N`. Browser keys are `browser-N`.
- Tab overflow: the tab row is `flex_1().min_w_0()` inside a bar with `overflow_hidden()`. Without
  `min_w_0` the row grew to the width of its tabs and was clipped by the island, so it never had
  anything to scroll. GPUI already turns a vertical wheel into horizontal scrolling on an
  x-only scroll container. When the row overflows (`ScrollHandle::max_offset().x > 0`), a chevron
  at its end (`editor-tab-list`) lists every tab.

## Terminal and Markdown round

Found while building the terminal panel (`terminal_view.rs`, `terminal_panel.rs`,
`tandom_core::terminal`) and the Markdown preview (`markdown_preview.rs`, `tandom_core::markdown`). Run
on macOS with the driver.

- **Terminal emulation lives in core.** `alacritty_terminal` 0.26 (no default features) has the
  PTY (`tty::new`), the parser and the grid (`Term`), and no GUI code, so
  `tandom_core::terminal::Terminal` wraps it: `start(TerminalOptions, on_event)`, `key`, `paste`,
  `run`, `resize`, `scroll`, `select_*`, `screen() -> Screen` (styled runs per visible line,
  cursor, selection, colours already resolved against a `Palette`). Its event loop thread reads
  the PTY and calls `on_event` (`Changed` once until `screen()` is read, `Title`, `Copy`,
  `Exited`); the view forwards that over an `async_channel` like the Claude events. Dropping the
  `Terminal` sends `Msg::Shutdown`; the loop thread then drops the PTY, which SIGHUPs the shell.
  Answers to the program's queries (`PtyWrite`, colour and size requests) are written back from
  the listener itself, through the `EventLoopSender` it gets right after the loop is made.
- **Drawing a grid.** A `canvas(prepaint, paint)`: prepaint has the bounds, so it computes
  columns and lines from the cell size (`text_system.advance(font_id, size, 'm')`,
  line height `font_size * 1.3`), calls `terminal.resize` and reads the screen in the same
  frame. Paint draws background quads per run (`window.paint_quad(fill(..))`), the cursor, then
  each run's text with `text_system.shape_line(..).paint(origin, line_height, TextAlign::Left,
  None, window, cx)` at `column * cell_width`, so a glyph that is a little wider never shifts
  the rest of the line. Under a block cursor the character is repainted in the background
  colour. The cell geometry goes into an `Rc<Cell<Layout>>` for mapping the mouse to cells.
- **Key order in GPUI.** Bindings are matched *before* `on_key_down` listeners; a key with a
  matching binding never reaches the listener. Bindings without a context rank like the deepest
  context, and among equal ranks the one bound later wins. So the terminal's bindings (context
  `"Terminal"`, set on the focused element) are bound after the app-wide ones in `main.rs`, and
  keys the shell needs are bound to `NoAction` there: `tab`/`shift-tab` (the library's `Root`
  moves focus with them), `escape`, `ctrl-tab`, and off macOS the Ctrl keys the app uses. A
  `NoAction` suppresses every binding of equal or lower rank; the key then goes to the
  listener. `cx.intercept_keystrokes` would also work but is app-global.
- **Key → bytes** is pure (`tandom_core::terminal::key_bytes`, unit tested): xterm sequences,
  application cursor mode, `\e[1;<mod>X` for modified arrows, Ctrl+letter control bytes, Alt as
  Meta for letters, macOS habits (Option+←/→ word jump, Cmd+←/→ line start/end,
  Cmd+Backspace). Cmd combinations return `None` and stay with the app. No IME: text comes from
  `KeyDownEvent::keystroke.key_char`, so dead keys and input methods do not compose yet.
- **Running commands in a fresh shell** waits until the shell enables bracketed paste (zsh and
  bash 5 do when the prompt is ready), or its output was quiet for 400 ms, or 5 s; then the
  commands go in as one bracketed paste plus Enter, so a multi-line block runs as typed.
- **A panel that starts hidden** (`resizable_panel().visible(false)`) has no size in the
  `ResizableState`; when shown it gets the library's minimum, not `.size(..)`. The shell sets
  the remembered height with `state.resize_panel(ix, size, window, cx)` from
  `window.on_next_frame`, once a frame shows the panel (resizes of hidden panels are ignored).
  `ResizablePanelEvent::Resized` (subscribe to the state entity) reports drags.
- **Markdown preview** is the library's `TextView::new(&Entity<TextViewState>)` with
  `.scrollable(true)` on the **element** (the element writes its own flag, default `false`, into
  the state every render, so `TextViewState::scrollable(true)` alone does not scroll) and
  `set_text` after edits (debounced 150 ms). `code_block_actions(|block: &CodeBlock, window, cx|
  element)` puts our row (language, Copy, Run) in each block's corner; it hides the library's language label, and needs
  `TextViewStyle { code_block: StyleRefinement::default().pt(px(34.)), .. }` so the row does not
  cover code. `CodeBlock::span` (byte range in the source) maps a rendered block to
  `tandom_core::markdown::fenced_blocks` (headings for tab titles). `on_link_click` and
  `image_source` replace link opening and image loading (relative paths resolved next to the
  file). All three callbacks must be `Send + Sync`: they post a `PreviewAction` on an
  `async_channel` that the editor pane reads in a `spawn_in` task. Code block colours need the
  grammar feature (`tree-sitter-bash` was added; `zsh`/`shell`/`console` blocks stay plain).
- **Hidden editor, focus.** In Preview mode the code editor is not rendered, but it could still
  hold focus and take typing. `EditorPane::focus_tab` focuses the preview's
  `TextViewState::focus_handle()` instead.
- New element ids: `toggle-terminal-panel`, `terminal-tab-N`, `close-terminal-tab-N`,
  `terminal-new-tab`, `terminal-hide`, `terminal` (the focused terminal area),
  `md-mode-editor|split|preview`, `md-run-all`, `md-run-N` / `md-copy-N` (N = index of the
  fenced block in the file). The driver's own `screenshot <file>` works on macOS.

| Core item | What it is |
|---|---|
| `terminal::Terminal::start(TerminalOptions { cwd, program, columns, lines, palette }, on_event)` | `program: None` = `$SHELL -l`. Env: `TERM=xterm-256color`, `COLORTERM`, `TERM_PROGRAM=Tandom`, PATH from `env::path()`, `LANG` when unset. |
| `terminal::key_bytes`, `paste_bytes`, `run_bytes` | Pure input encoding (tested). |
| `markdown::fenced_blocks(text) -> Vec<FencedBlock>` | `lang`, `code`, `start..end` bytes, `line`, `heading`. |
| `markdown::is_runnable(lang)`, `markdown::commands(lang, code)` | Only `bash sh zsh shell console`; `console` keeps the `$ ` lines without the prompt. |
| `AppState.terminal_open`, `AppState.terminal_height` / `terminal_height()` | Panel shown, its height (clamped 100..2000, default 260). |
| `AppState.files_width()`, `claude_share()`, `agentic_share()` | The other splits: Files in pixels at 100% zoom (it is `fixed()`), the conversation as a part of its split, which keeps its proportions when the window resizes. |

## Round 3: git workflow

Built and checked on macOS against `scripts/make-fixture.sh /tmp/a-projects` (screenshots via the
driver's own `screenshot <file>`, which works on macOS).

- **gpui-kit has a diff viewer**: `gpui_kit::component::diff::{Diff, DiffState, DiffFile,
  DiffMode, DiffDecoration, DiffLineRange, DiffSide, DiffHunkSeparator, DiffChangeIndicator}`.
  Virtualised, line numbers, syntax colours (its own highlighter, language from
  `DiffFile::with_language`), word-level changes, split or unified (`DiffMode`), one list for
  both sides (so they scroll together), `next_change` / `previous_change`, horizontal
  scrollbar. It reads a unified patch: `DiffFile::parse(patch)`; `--- /dev/null` marks a new file.
  `DiffState::new(files, cx).with_mode(..).with_context_lines(None)` shows every line of the
  patch; `Some(n)` folds unchanged runs. `diff_view.rs` feeds it a patch with the whole file as
  context (`tandom_core::diff::diff_versions`), hides its file header (`header_visible(false)`),
  uses `hunk_separator(Simple)` (no `@@` line) and `change_background(false)` plus
  `decorations(..)` to colour blocks (green added, red deleted, blue modified).
  Decorations are translucent overlays (`absolute().inset_0()` over the code).
- **Default icon bundle.** `gpui_kit::assets::Assets` only serves the ~100 icons in
  `default-icons.txt`; `arrow-down-left`, `arrow-up-right`, `file-diff`, `columns-2`, `rows-2`,
  `fold-vertical`, `git-commit-horizontal`, `tag`, `arrow-down-to-line` are not in it and render
  blank (`star` and `star-fill` are).
  They are copied into `crates/app/assets/icons/` and embedded (`GIT_ICONS` in `assets.rs`).
- **A flyout submenu that a click outside closes.** The popup and its submenu are siblings in one
  `flex().items_start()` row (the submenu moved down with `mt(..)`), inside the element that has
  `on_mouse_down_out`. As an `absolute()` child outside the popup's bounds, a mouse down on the
  submenu counted as "outside" and closed everything before the click landed.
- **Keyboard in a popup with a search field:** `capture_action` for `MoveUp`, `MoveDown`,
  `MoveRight`, `MoveLeft`, `Escape` (all in `gpui_kit::component::input`) on the popup; only
  stop propagation when the popup used the key, so Left/Right still move the text cursor.
- **Tooltips** on our own elements: `.tooltip(move |window, cx| Tooltip::new(text).build(window, cx))`
  (`gpui_kit::component::tooltip::Tooltip`; needs a stateful element, `ui::clickable` is one).
- **Double click in a `uniform_list` row:** `on_click(|event: &ClickEvent, ..| event.click_count() == 2)`.
- **F7 in a view:** `on_key_down` on the view's root, `event.keystroke.key == "f7"`,
  `modifiers.shift` for Shift+F7. The diff tab passes `DiffState`'s focus handle to `open_view`,
  so keys reach it.
- The tool's sandbox refuses shell commands that set `HOME` inline; run the app through a small
  launcher script (`/tmp/a-run.sh`) that exports `HOME`, `XDG_CONFIG_HOME`, `TANDOM_PROJECTS_DIR` and
  `GPUI_KIT_DRIVER`.
- New ids: `vcs-branch` (the update/commit/push icons next to it were removed), `branch-popup`, `branch-search`,
  `branch-action-update|commit|push|new-branch|checkout-revision`, `branch-fetch` (the Fetch
  button next to the search), `branch-row-N`, `branch-group-N` (folders), `branch-star-N` (the
  icon that stars a branch; sections Recent/Local/Remote are `branch-group-N` too), `branch-submenu`,
  `branch-sub-checkout|new-from|checkout-rebase|compare|diff-worktree|rebase|merge|update|push|pull-rebase|pull-merge|rename|delete`,
  `left-view-project|commit`,
  `commit-row-N`, `commit-tick-N`, `commit-repo-tick-N`, `commit-repo-fold-N`, `commit-show-diff`,
  `commit-rollback`, `commit-refresh`, `commit-amend`, `commit-panel-commit|push`,
  `commit-panel-error`, `diff-view`, `diff-prev|next|split|unified|fold|rollback|open|reload`,
  `update-merge|rebase|confirm|cancel`, `push-confirm|cancel`, `compare-file-N`, `compare-close`,
  `rollback-confirm|cancel`, `delete-branch-confirm|cancel`, `change-rollback-N`. Diff tabs are
  `editor-tab-diff:<abs path>` (local changes) and `editor-tab-compare:<branch>:<abs path>`.
  Gone with `commit_dialog.rs`: `commit-file-N`, `commit-confirm|push|cancel|toggle-all`,
  `commit-error`.

### Core API added for the git workflow

| Item | What it is |
|---|---|
| `git_branch_overview(repo) -> Result<BranchOverview, GitError>` | `current`, `local: Vec<LocalBranch { name, upstream, ahead, behind }>`, `remote` (`origin/x`). |
| `git_create_branch_from(repo, name, start)` | `git switch -c name start`; a remote start becomes the upstream. |
| `git_delete_branch(repo, name)` | `git branch -d`; refuses the current branch and unmerged ones (`Invalid`). |
| `git_merge(repo, branch)`, `git_rebase_onto(repo, branch)` | Refuse with uncommitted tracked changes (`LocalChanges`) or with an operation in progress (`Invalid`); on conflicts they stop and stay in progress (`Conflict`): resolve with the conflict calls below, or `git_abort_operation`. |
| `git_in_progress(repo) -> Option<InProgress>` | A merge, rebase, cherry-pick or revert in progress: `operation`, `title`, `ours_label`, `theirs_label`, conflicted `files` (`ConflictFile { path, ours, theirs }`, `SideState`). Also in `RepoStatus::in_progress`. |
| `git_conflict_versions(repo, path)`, `Merge::new(base, ours, theirs)` | The three stages of a conflicted file; `Merge` splits them into chunks (`MergeChunk`) and gives the first result (non-conflicting changes taken). `apply`, `ignore`, `edited`, `take_all`, `aligned_row` keep the chunks in step with the result text. |
| `git_accept_side(repo, path, MergeSide)`, `git_resolve_file(repo, path, text)` | Resolve a file as one side has it (deleted when that side deleted it), or as merged by hand; both `git add` it. |
| `git_finish_operation(repo)`, `git_abort_operation(repo)` | Continue once nothing is conflicted (commits the merge, `--continue` with no editor; steps left empty are skipped); a rebase can stop again (`Conflict`). Abort runs `--abort`. |
| `git_update_fast_forward(repo)` | Update Project's first step: fetch and fast-forward; `CannotFastForward` (nothing changed) when diverged, and only then the UI asks merge or rebase. |
| `git_update(repo, UpdateMethod)` | Update Project: fetch; behind only → `merge --ff-only` (local changes stay); diverged → merge or rebase with the guards above. `NoUpstream` without upstream. |
| `GitPrefs { update_method }`, `GitPrefs::load()`, `.save()` | Remembered in `<config>/tandom/git.json`. |
| `git_outgoing(repo) -> Result<Outgoing, GitError>` | `branch`, `target`, `new_branch`, `commits` (`abc1234 Subject`) for the Push dialog. |
| `git_compare_with(repo, branch) -> Vec<FileChange>` | Files that differ between `branch` and HEAD; kind as seen from `branch`. |
| `git_amend(repo, paths, message)`, `git_last_commit_message(repo)` | Amend refuses when HEAD is on a remote (never rewrites pushed history). |
| `git_file_text(repo, path, &Version)`, `git_file_diff(repo, path, &left, &right) -> FileDiff` | `Version::Rev("HEAD")`, a branch, or `Version::WorkTree`; `None` = not in that version. Binary, non-UTF-8 and > 5 MB are `Invalid`; paths must stay inside the repo. |
| `diff_versions(path, old, new) -> FileDiff` | *instant*-ish pure function: `changes` (blocks: Added/Deleted/Modified with 1-based ranges), `added`, `deleted`, `patch` (full-context unified patch, empty when identical). |
| `GitPrefs { favorite_branches }` | Starred branches by name; defaults to `main`, `master`. Save with load-modify-save so the other fields survive. |
| `git_outgoing_of(repo, branch)`, `git_push_branch(repo, branch)` | Push dialog and push of a branch that is not checked out (`git push <remote> refs/heads/b:refs/heads/<upstream>`, `-u origin` without upstream). Never forces. |
| `git_diff_with_working_tree(repo, branch)` | "Show Diff with Working Tree": `git diff --name-status <branch>`; untracked files left out. |
| `git_checkout_and_rebase(repo, branch)` | `git rebase <current> <branch>`; a remote branch becomes its tracking local branch first. Refuses local changes; a conflict is aborted (the branch is then checked out, as it was). |
| `git_update_branch(repo, branch)` | "Update" of a branch that is not checked out: `git fetch <remote> refs/heads/<up>:refs/heads/<branch>` (fast-forward only, `CannotFastForward` otherwise). |
| `git_rename_branch(repo, old, new)`, `git_checkout_revision(repo, rev)` | `git branch -m` (refuses an existing name); a local branch is switched to, anything else `git switch --detach`. |
| `git_pull_into_current(repo, origin/x, rebase)` | Fetches that one branch, then `git_merge` / `git_rebase_onto` with their guards. |
| `git_rollback(repo, paths)` | **Destroys local changes** after the UI confirmed: tracked files back to HEAD (index and disk), files not in HEAD unstaged and deleted (links removed, never followed), staged renames undone. The whole call is refused when a path is outside the repo, not changed, or conflicted. |

## macOS (for CI)

- Use the current stable Rust toolchain (see "Rust toolchain"). If stable still lacks the two std
  features, the fallback is a nightly pinned by date, as gpui-kit does for its wasm job
  (`nightly-2026-10-31`).
- **macOS**: needs Xcode command line tools (clang for `bindgen`/`cbindgen` build scripts).
  gpui-kit enables gpui's `runtime_shaders` feature, so the Metal shader compiler (full Xcode) is
  not needed. Targets: `aarch64-apple-darwin` and `x86_64-apple-darwin`. A bare binary opens a
  window but has no Dock icon/name; ship a `.app` bundle with an `Info.plist` (e.g. `cargo-bundle`
  or a small script) in step 5. Bind `cmd-q`, and add an app menu with `cx.set_menus` (see
  `skills/gpui-kit/references/gpui/action.md`, "Menu Bar Shortcuts") or Cmd+Q/Cmd+C have no menu items.
- The app must be launched from `tandom_core::env` for PATH handling (already in core).
- Linux CI (if wanted for tests): the apt line above, then `cargo test -p tandom_core`; UI tests can
  use `#[gpui_kit::test]` with the `test-support` feature (headless, no display needed; not tried).

## Core API

Everything the UI needs is in `tandom_core::api` (`crates/core/src/api.rs`). All of it is real
code. All calls block (git, disk, processes): run them with `cx.background_spawn`, except the ones
marked *instant*. Errors are `String`s written for the user. Nothing panics.

### Workspaces

| Item | What it is |
|---|---|
| `discover_workspaces(projects_dir) -> Vec<Workspace>` | Every folder with a `.workspace.json` under the projects folder, sorted by name. File system only, fast. |
| `load_workspace(root) -> Option<Workspace>` | One workspace, fresh from disk (after creating or finishing a ticket). |
| `repo_status(repo_dir) -> RepoStatus` | Branch, upstream, ahead/behind, changed files of one checkout. Runs git. `error` is set on failure. |
| `sync_links(&Workspace) -> Vec<String>` | Makes missing Herd links for main and each ticket's own worktrees, removes dangling ones. Returns warnings. |
| `Workspace { name, root, single_repo, tickets }` | `tickets[0]` is always `main`, then ticket folders by name. |
| `Ticket { name, dir, is_main, repos }` | `dir` is the cwd for Claude. |
| `TicketRepo { name, dir, kind }` | `dir` is where the repo's files are for this ticket (may be in `main`, see `Attached`). |
| `RepoKind` | `Clone` (in main), `Worktree` (the ticket's own checkout), `Attached` (nothing on disk in the ticket; shown from `main/<repo>`, `dir` points there), `Missing` (no checkout anywhere; `dir` does not exist). |
| `RepoStatus`, `FileChange` | Re-exported from `tandom_core::git`. |

### Files

| Item | What it is |
|---|---|
| `list_dir(path) -> Vec<FileEntry>` | One folder, not recursive; folders first, sorted ignoring case; `HIDDEN_NAMES` left out; no `.gitignore` handling. |
| `FileEntry { name, path, is_dir }` | A link to a folder has `is_dir` true. |
| `HIDDEN_NAMES` | `.git`, `node_modules`, `vendor`, `.DS_Store`, `.idea`. |
| `read_text(path) -> Result<String, String>` | UTF-8 text; errors on folders, binary files and files over `MAX_TEXT_BYTES` (5 MB). |
| `write_text(path, text) -> Result<(), String>` | Replaces the file in one step; keeps permissions and symlinks. |
| `language_for(path) -> &'static str` | *instant*. `php`, `javascript`, `typescript`, `tsx`, `json`, `markdown`, `css`, `html` (also Blade), `bash`, `rust`, `yaml`, ... (`files::LANGUAGES`), else `text`. |

### Tickets

| Item | What it is |
|---|---|
| `create_ticket(&Workspace, key, branch, &[RepoChoice]) -> Result<CreateResult, String>` | Creates the folder, worktrees, copies, links, config entry. Fetches, so it can take a while. `Err` = nothing was created. |
| `RepoChoice { repo, worktree, base_branch }` | `worktree: false` (or leaving the repo out) creates nothing for that repo; it shows as `Attached`. `base_branch: None` = configured or default branch. |
| `ticket_checkout(&Workspace, key, repo) -> PathBuf` | *instant*. The folder `create_ticket` gives `repo`. |
| `check_ticket(&Workspace, key, branch, &[RepoChoice]) -> TicketCheck` | What `create_ticket` would run into, without the network: `problem` stops all of it, `repos` has a `RepoOutcome` each (`New`, `Note`, `Problem`). For the preview in New worktree. |
| `CreateResult { ticket, warnings }` | The ticket exists; show `warnings` (a repo that failed, a failed fetch or copy or link). |
| `check_before_finish(&Ticket) -> Vec<Problem>` | What a finish would lose. Empty = safe. |
| `Problem { repo, kind, message }`, `ProblemKind` | `Uncommitted` and `Error` make a finish without `force` refuse; `Unpushed` (commits stay on the branch in main) and `Leftover` (the folder is kept) are warnings. `repo` is empty for folder-level problems. |
| `finish_ticket(&Ticket, force, delete_merged, drop_databases) -> Result<FinishResult, String>` | `Err` = refused, nothing was removed (main, not a ticket folder, or uncommitted changes without `force`). |
| `FinishResult { removed, deleted_branches, kept, messages }` | `removed: true` = the folder is gone. `removed: false` = partly done: show `kept` (what is still there and why) and reload the workspace. `messages` is the full log, one line per step. |

The destructive guards live in `tandom_core::ops` and are not for the UI to second-guess: never pass
anything but a `Ticket` that came from `discover_workspaces` / `load_workspace` / `create_ticket`.

### New workspace

The work is in `tandom_core::workspace_ops`. Fields in `.workspace.json`: `adoptedFrom`, `url`, `baseBranch`, default `copy`.

| Item | What it is |
|---|---|
| `create_workspace(projects_dir, name, &[NewRepo]) -> Result<CreateWorkspaceResult, String>` | Makes `projects_dir/name` with `main/` and `.workspace.json`, then clones or adopts each repo and makes its Herd link. One repo goes in `main/` itself (single-repo workspace), more in `main/<repo>`; none gives an empty `main/`. Clones time out after 10 minutes each. **All or nothing**: `Err` = refused or failed, and what the call made is undone (clones deleted, adopted folders moved back, links, config and the folders it made removed; nothing that was there before is deleted). |
| `create_workspace_with_progress(.., &mut dyn FnMut(&str))` | The same, reporting each step ("Cloning git@…", "Moving shop-api to main/api") on the calling (background) thread; forward it over an `async_channel` (see `new_workspace_dialog.rs`). |
| `NewRepo::Clone { name, url }`, `NewRepo::Adopt { name, path }` | `name` is the folder in `main/` and the key in the config. Adopt **moves** the clone, runs `git worktree repair`, saves its old path as `adoptedFrom`; the link usually lands on the old path. A clone named like the new workspace is renamed aside first (`<name>.moving`). |
| `CreateWorkspaceResult { workspace, warnings }` | The workspace as discovered (`tickets[0]` is main); `warnings`: a link that could not be made, a failed worktree repair. |
| `add_repos(&Workspace, &[NewRepo], progress) -> Result<CreateWorkspaceResult, String>` | Adds repos as `main/<repo>` to an existing workspace, same checks, all or nothing. Refused for a single-repo workspace and for a name it already has. **No UI yet**: open ticket views keep the repo list they were built with, so the shell would have to rebuild them. |
| `parse_repo_source(text) -> Option<RepoSource>` | *instant* (a stat). `Url(..)` for `https://`, `ssh://`, `git@…`, `user@host:path`, a bare repository on disk, or text ending in `.git`; `Folder(abs path)` for an existing absolute folder (`~/` expanded); `None` otherwise. |
| `check_adoptable(path) -> Result<(), String>` | *instant* (a few stats). The refusals of adopt, to show before Create: a link, not a git checkout, a worktree (`.git` is a file), inside a workspace. |
| `suggest_names(source) -> SuggestedNames { workspace, repo }` | *instant*. `…/shop-api.git` gives `shop` + `api` (split at the last `-`/`_`), else both the whole name; empty when nothing usable. |

Refused before anything is touched: an invalid workspace or repo name, two repos with one name
(ignoring case), an existing workspace, a non-empty folder or a link with that name (an empty
folder is used), a folder named the same but in another letter case, a URL starting with `-`,
an adopted folder that is a link, a worktree, not a checkout, part of a workspace (walks up 4
levels for a `.workspace.json`), or the projects folder / a parent of the new workspace.

UI: `new_workspace_dialog.rs`, opened by `Shell::open_new_workspace` from the rail's `+`
(`rail-new-workspace`), and the workspace menu
(`all-ws-new`). Element ids: `new-ws-name`, `new-ws-where`, `new-ws-repo-name-N`, `new-ws-source-N`,
`new-ws-browse-N`, `new-ws-remove-N`, `new-ws-add-repo`, `new-ws-create`, `new-ws-cancel`,
`new-ws-progress`, `new-ws-error`, `new-ws-problem`, `new-ws-warnings`, `new-ws-close`. While it
clones the dialog can not be closed (`keyboard(false)`, no close button; the builder reads
`is_busy()` on each render). On macOS the driver's own `screenshot <file>` works.

### Claude

| Item | What it is |
|---|---|
| `ClaudeSession::start(cwd, &ClaudeOptions, on_event) -> Result<ClaudeSession, String>` | Starts the CLI for one conversation. Errors when the CLI is not installed or `cwd` is gone. Dropping the session stops the process. |
| `ClaudeOptions { model, effort, resume, add_dirs, permission_mode, connection, program }` | `Default` = new conversation, the CLI's default model and effort, `acceptEdits`. `resume` = a session id. `add_dirs` = folders outside `cwd` (the `dir` of `Attached` repos). `effort` outside `claude_efforts()` and an unknown `permission_mode` are not passed on. |
| `session.send(prompt, &[Attachment]) -> Result<(), String>` | *instant*. `Err` = nothing was sent (refused attachment, nothing to send, process gone). |
| `session.stop()` | *instant*. Interrupts the turn; `Done { ok: false }` follows within about 5 s. No-op when idle. |
| `session.set_model(Option<String>)` | *instant*. Takes effect on the next `send` made while no turn runs (the CLI restarts with `--resume` and the new `--model`; same session id). |
| `session.model() -> Option<String>` | *instant*. `None` = the CLI's default. |
| `session.set_effort(Option<String>)`, `session.effort()` | *instant*. Like `set_model`: the next `send` while idle restarts with `--resume` and the new `--effort`. `None` (or an unknown level) = no `--effort`. |
| `session.set_permission_mode(Option<String>)`, `session.permission_mode() -> String` | *instant*. Like `set_model`, for `--permission-mode`. |
| `claude_efforts() -> Vec<EffortChoice { id, label }>` | *instant*. Default (`id: None`), `low`, `medium`, `high`, `xhigh` ("Extra high"), `max`: what `claude --help` (2.1.332) lists. An unknown `--effort` only gives a warning on stderr; the CLI goes on with its default. |
| `claude_permission_modes() -> Vec<PermissionChoice { id, label, hint }>` | *instant*. `acceptEdits`, `plan`, `manual`, `auto`, `bypassPermissions` ("Full access"). Checked with a real CLI: `--permission-mode bypassPermissions` alone is enough in `-p` mode (no `--dangerously-skip-permissions`); `init` reports it and a Bash call `acceptEdits` denied runs. `dontAsk` is not offered (in `-p` it is `manual`). |
| `is_full_access(mode) -> bool` | *instant*. True for `bypassPermissions`; the panel shows that mode in red. |
| `session.session_id() -> Option<String>` | *instant*. `None` until the CLI reported it; prefer the `SessionStarted` event. |
| `claude_models() -> Vec<ModelChoice>` | *instant*. For the picker: the models the installed Claude Code lists ("Opus 5.6"), by full id; a short built-in list until it answered. |
| `refresh_claude_models(&options, force)` | *blocking*, ~0.1 s, no model call. Asks the CLI for that list (at most every 10 min unless `force`) and keeps it in `claude-models.json` for `restore_claude_models()` at the next start. |
| `ModelChoice { id, label }` | `id` goes into `ClaudeOptions::model` / `set_model`. |
| `Attachment::File(path)` | Not inlined: the absolute path is appended to the prompt under "Attached files:". |
| `Attachment::Image { media_type, data, name }` | Sent as a base64 image block. PNG, JPEG, GIF, WebP; at most 5 MB, else `send` errors. |
| `attachment_from_path(path) -> Result<Attachment, String>` | `Image` for png/jpg/jpeg/gif/webp (reads the bytes), else `File`. Use for drag-and-drop and the file picker. |
| `list_past_sessions(cwd) -> Vec<PastSession>` | Conversations Claude Code stored for that folder, newest first. Best effort: reads an undocumented format, may come back empty. |
| `PastSession { id, title, modified_unix }` | `id` goes into `ClaudeOptions::resume`; `title` is the first prompt, at most 60 characters. |
| `ClaudeEvent` | See below. |

`on_event` runs on a background thread, one call at a time, in order. Send the events over an
`async_channel` and read them in a `cx.spawn` task (see `spike.rs`, `start_claude`).

Events of one turn, in order:

- `SessionStarted { session_id, model }`: at once when started with `resume` (then `model` is
  `None`), otherwise when the CLI reports the id, possibly only after the first `send`. `model` is
  the full model id from the CLI's `system`/`init` line; the event comes again with the same id
  when the CLI names a model for the first time or another one. Store the id in `AppState`; the
  panel also stores the model in `SessionInfo::resolved_model` while the session is on "Default".
- `TextDelta(text)` then `Text(text)`: **the replace rule.** Keep one streaming buffer for the
  block being written. Append every `TextDelta` to it. On `Text`, replace the buffer with that
  text and close the block; the next `TextDelta` starts a new one. `ToolUse` and `Done` also close
  it. Never show both the deltas and the `Text` (that doubles the answer).
- `ToolUse { name, summary }`, then `ToolResult { ok }` for the latest call. `summary` can be
  empty. A denied call arrives as `ToolResult { ok: false }`.
- `Done { ok, cost_usd }`: the turn ended; enable the prompt box again.
- `Error(message)`: **when a turn fails, `Error` comes first and `Done { ok: false }` right after
  it**, so show the message and wait for `Done` to unlock. A turn the user stopped gives only
  `Done { ok: false }`. An `Error` with no `Done` after it means the process died: the next `send`
  fails; start a new `ClaudeSession` with `resume`.

Several conversations per ticket: one `ClaudeSession` per conversation, each with its own
`SessionInfo` in `AppState`.

### App state

| Item | What it is |
|---|---|
| `AppState { projects_dir, open_tabs, active_tab, sessions, active_session }` | Stored as JSON. `sessions: BTreeMap<String, Vec<SessionInfo>>` and `active_session: BTreeMap<String, usize>` are keyed by `AppState::key(ticket_dir)`. |
| `SessionInfo { id, title, model, resolved_model, effort, permission_mode }` | One conversation. `id: None` until the CLI reported it. `effort` starts as `ClaudeSettings::default_effort`; `permission_mode: None` follows `ClaudeSettings::permission_mode` (choosing the settings' mode in the composer clears it). Files without the two fields load them as `None`. |
| `ClaudeSettings { connection, default_model, default_effort, permission_mode, sound_done, sound_question, sound_done_name, sound_question_name }` | `permission_mode` is the default for sessions without their own. |
| `AppState::load() -> AppState` | Never fails; a missing or broken file gives the default. Old files (one session id per ticket) are read as a list of one. |
| `state.save() -> Result<(), String>` | Writes `AppState::file()` in one step. |
| `AppState::file() -> PathBuf` | `<OS config dir>/tandom/state.json`. |
| `AppState::key(ticket_dir) -> String` | *instant*. The map key for a ticket folder. |
| `state.sessions_for(ticket_dir) -> &[SessionInfo]` | *instant*. Empty when there are none. |
| `state.active_session_for(ticket_dir) -> Option<usize>` | *instant*. The stored index when in range, else 0; `None` without sessions. |

Not in `api` but public in core, for the New Ticket dialog: `tandom_core::config::WorkspaceConfig::load(&root.join(".workspace.json"))?.branch_for(key)`
(the default branch name for a key) and `tandom_core::git::list_branches(repo_dir)` (base branch picker).

## Build times

On a 2-core Linux machine, debug profile with `debug = 0`, measured:

| Build | Time |
|---|---|
| `cargo build` from an empty target dir (dependencies already downloaded) | 4 min 14 s |
| rebuild after editing `crates/app` | 3 to 6 s |
| first `cargo build --features driver` after a normal build | 1 min 25 s |
| `cargo test -p tandom_core` | under 20 s cold, about 1 s warm |

The debug binary is about 200 MB. A release build was not tried.


## Interface zoom

Settings → Appearance → Zoom (80–200%, View menu, Cmd+= / Cmd+- / Cmd+0) scales the whole app.
GPUI has no window zoom (its scale factor override is test-only), so the app does it itself:

- `theme::px` multiplies by the zoom; every view does `use crate::theme::px;`, which shadows the
  glob-imported GPUI `px`. Sizes are therefore functions, never `const X: Pixels = px(..)` (a const
  can not call it, and would not follow a change anyway).
- `theme::raw_px` is GPUI's `px`, for values that are already zoomed (measured bounds, scroll
  deltas, animation offsets taken from a zoomed size) or must not zoom (window positions in
  `window_state.rs`).
- Library components size in rems: `theme::apply_rem_size(window)` in each window's root render.
- Stored pixel sizes are kept at 100% (the terminal height is divided by the zoom when saved), and
  the resizable splits are rescaled when the zoom changes (`Shell::rescale_side_panels`).

## Undo, checks and symbols

- **Undo of a turn** (`core::checkpoint`, `claude_panel/undo.rs`): a snapshot is a git tree per repo,
  written through a copy of the index, so the real index, refs and stash stay untouched. One is taken
  before the prompt goes to the CLI (`preparing`; Stop then holds the prompt back) and one after the
  turn. A file is only put back while it is still as the turn left it.
  A turn that is cut off (quit, session or worktree closed) leaves a `.cut` file in the undo folder;
  `core::turn_end` reads its changes once the agent has stopped, or at the next start.
- **Checks tab** (`core::checks`, `checks_view.rs`, `shell/checks.rs`): results keep the snapshot they
  are about and are marked when the files differ. The git poll looks again while the tab is in front,
  because a file that was already changed keeps its git status when it changes more.
- **Keyboard shortcuts** (`keys.rs`, `keys_page.rs`): add a command to `COMMANDS` instead of calling
  `bind_keys`; the binding, the settings row and the conflict checks come from that table, and hints ask
  `keys::hint(id, cx)`. Ids are saved in the state file (`ui.keys`), so never rename one. A changed key
  rebuilds the whole keymap, so bindings outside the table must be made before `keys::install`.
- **Symbols** (`core::search::find_definitions`, `symbols.rs`): by text, one set of patterns per
  language family, without a language server. The editor only learns that there is a place (a made-up
  link); `show_document` opens the real one.
- With the driver the window is not active: the git poll does not run, Cmd+click reads the real
  keyboard, and a webview gives no picture and has no size. `GPUI_KIT_DRIVER_FOREGROUND=1` opens a
  real window, in which the webview works.

## Ports and databases, and pointing at an element

- **Format**: the module docs of `core::isolate` explain the keys in `.workspace.json` (`env`,
  `database`, `teardown`, and `ports` and `databases` per worktree) and the places such as `{port}`.
- **Proposal** (`core::isolate_suggest`, `isolate_dialog.rs`): reads the files of the repos and never
  writes. The dialog ("Run worktrees side by side") opens on top of Edit workspace or New worktree,
  which keep what is typed in them; that is why it has its own `isolate_subscription`.
- **Databases** (`core::database`) go through the command line programs of the server, or through
  `docker exec`. Passwords are given in the environment, never as an argument. Only what is recorded
  in `databases` is ever dropped.
- **Variables**: terminals, checks and agents get `TANDOM_*`, and `PORT` when it is configured. They do
  not get the database settings: those would win from a test suite's own, and a test run could then
  empty the worktree's database.
- **Live tests** need servers and are ignored by default. `TANDOM_LIVE_DATABASES` holds the addresses
  of throwaway servers: `cargo test -p tandom_core live_ -- --ignored`.
- **Pointing at an element** (`browser_pick.js`, `BrowserPanel::pick_element`): the script runs in the
  page and holds back all mouse and key events until a click, Return or Escape. A layer over the page
  takes the mouse, so disabled buttons and frames can be pointed at too. Styles are set from script,
  because a page's Content-Security-Policy may forbid a `<style>`.
- **Browser history** (`core::browser_history`, `page_history.rs`): pages are noted per workspace from
  the poll of `BrowserPanel`, not from `didFinishNavigation`, which does not come when a site goes to
  its next page by script. The poll skips a webview that is not painted, so under the driver nothing is
  noted. Pages on a worktree's own port belong to that worktree and are forgotten with it.
- **Agents and logins** (`browser_guard.js`, `BrowserPanel::holds_a_login`): the browser tools refuse a
  page while a password is filled in that no agent typed. The script runs in each frame in its own
  `WKContentWorld`, out of reach of the page; a frame reports itself, since WebKit only runs script in
  a frame whose `WKFrameInfo` it gave. `browser_evaluate` marks the page, and the user is warned on it
  before logging in, as that script may still listen. Claude also gets `--disallowedTools` for the
  files with vaults and cookies. None of this stops an agent that runs its own programs: those run as
  the user.
- **Keys for a webview**: `makeFirstResponder` on it does nothing, since GPUI only lets the view it has
  focused itself take the keys. Focus the `NativeView`'s handle instead. The page sees every key
  first; `NativeView::reserve_action` is for bindings that must win from it. Escape is bound to
  `StopPointing` in the context `BrowserPointing` only, so pages keep it otherwise.

## Accessibility

Rule: nothing may look or act differently for who uses the mouse. `access.rs` holds the shared parts.

- **Controls** come from `ui::press` and the helpers on top of it. They get a role, a name and a
  state, and answer Return and Space. They are Tab stops only after a key press or with a screen
  reader on, and a click never moves the focus to them. An icon button needs a name (its tooltip
  gives one); library `Button`s take `.accessibility_label(..)`, inputs `.aria_label(..)`.
- **Keys**: Tab and Shift+Tab walk the controls, F6 and Shift+F6 the areas of the window, Shift+F10
  opens the context menu. The terminal keeps Tab for itself; F6 leaves it.
- **Dialogs**: a library dialog takes the first Tab stop when it opens, and looks for the next one
  while it fades out. Any extra Tab stop behind it steals the focus from where it was before, so
  `access::kept_out_by_dialog` switches those off, and a list's own handle goes through
  `access::list_focus`. A window with dialogs must call `access::shows_dialogs`.
- **Cached panels**: GPUI leaves a panel it did not draw again out of the accessibility tree.
  `cached` in `shell.rs` therefore draws panels each time while `window.is_a11y_active()`.
- **Ids**: two elements with the same accessibility id panic in a debug build. `access::prose`
  numbers equal lines for that reason.
- **Web pages**: AccessKit answers for the whole window and hides web views. `web_access.rs` adds
  the visible ones, except behind a dialog.
- **Looking at the tree**: with `WS_DEBUG_INJECT` (debug build, macOS) a line `a11y<TAB><file>`
  writes the elements at the top and the whole tree as JSON.

## Dictation

macOS only. `dictation.rs` owns the microphone and a second process of Tandom itself (`--dictation`, `crates/whisper`) that holds the
speech model; `claude_panel/dictate.rs` is the interface in the prompt, `dictation_page.rs` the one in Settings.

- **The words being said are in the input**, not below it: a draft is real text, dimmed with `set_decorations`, and the next one takes its
  place. The input moves that range along when the user types around it. The whole recording is one undo group (`begin_undo_group`), and
  the clean-up after it a step of its own, so each way out of a recording must go through `end_writing`.
- **Red means that the microphone is on**, and nothing else does: the border, the dot, the tab of the session, and the pill in the title
  bar when that session is not in view (`Shell::talking_elsewhere`). Before and after that the input has its usual colour.

- **The microphone needs an app bundle.** macOS ends a program that asks for it without `NSMicrophoneUsageDescription`, and a binary
  started from a terminal counts as the app that terminal is in. `cargo run` therefore shows a message instead of asking. To try the real
  microphone: `scripts/dev-macos.sh`, which builds the debug version, wraps it in an app and opens that.
- **Without a microphone**: `TANDOM_DICTATION_SOUND=<file>` plays a file of raw `f32` samples at 16 kHz as if it were said. Works with
  `cargo run` and the driver, and asks for no permission.
- **The model** is in `dictation/` in the state folder. With a temporary `HOME`, copy it there (`cp -c`) instead of downloading it again.
