//! The Markdown preview of an editor tab: the library's rich text view over the editor's text,
//! with a Run button on shell code blocks, links that open in a browser tab (or, for other files
//! of the repo, in an editor tab), and images found next to the file.
//!
//! The preview's callbacks must be `Send + Sync`, so they do not touch the pane: they put a
//! [`PreviewAction`] on a channel that the pane reads.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::text::CodeBlock;
use gpui_kit::component::text::{TextView, TextViewState, TextViewStyle};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::markdown::{self, FencedBlock};

use crate::theme::px;
use crate::{assets, theme, ui};

/// How long typing must pause before the preview is parsed again.
pub const PREVIEW_DELAY: Duration = Duration::from_millis(150);

/// The widest the text gets, narrow enough to read, and the least room on either side of it.
const COLUMN_WIDTH: f32 = 620.;
const COLUMN_MARGIN: f32 = 20.;

/// How long a code block's Copy button reads "Copied" after a click.
const COPIED_FOR: Duration = Duration::from_millis(1500);

/// The "Copied" feedback of one code block's Copy button.
#[derive(Default)]
struct CopyFeedback {
    shown: bool,
    /// Counts clicks, so the clear of an earlier click does not cut a later one short.
    click: u64,
}

/// How a Markdown tab is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MdMode {
    Editor,
    Split,
    Preview,
}

impl MdMode {
    pub const ALL: [MdMode; 3] = [MdMode::Editor, MdMode::Split, MdMode::Preview];

    pub fn label(self) -> &'static str {
        match self {
            MdMode::Editor => "Editor",
            MdMode::Split => "Split",
            MdMode::Preview => "Preview",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            MdMode::Editor => "md-mode-editor",
            MdMode::Split => "md-mode-split",
            MdMode::Preview => "md-mode-preview",
        }
    }

    pub fn shows_editor(self) -> bool {
        self != MdMode::Preview
    }

    pub fn shows_preview(self) -> bool {
        self != MdMode::Editor
    }
}

/// What a click in a preview asks the pane to do.
pub enum PreviewAction {
    /// Run commands in a new terminal tab in the folder of `file`.
    Run { file: PathBuf, title: String, commands: String },
    /// Open another file of the repo in a tab.
    Open(PathBuf),
    /// Open a web link (`http://`, `https://`) in a browser tab.
    OpenUrl(String),
    /// A right-click on a web link: show its menu at `at`.
    LinkMenu { url: String, at: Point<Pixels> },
}

/// The preview side of a Markdown tab.
pub struct MarkdownDoc {
    pub state: Entity<TextViewState>,
    pub mode: MdMode,
    /// The fenced blocks of the text as last parsed, for headings and Run all.
    pub blocks: Arc<Vec<FencedBlock>>,
    /// The pending re-parse after an edit.
    pub update: Option<Task<()>>,
}

impl MarkdownDoc {
    pub fn new(mode: MdMode, cx: &mut App) -> Self {
        MarkdownDoc {
            state: cx.new(|cx| TextViewState::markdown("", cx).scrollable(true)),
            mode,
            blocks: Arc::default(),
            update: None,
        }
    }

    /// Shows `text` in the preview.
    pub fn set_text(&mut self, text: &str, cx: &mut App) {
        let blocks = markdown::fenced_blocks(text);
        // The view scrolls its own list, which has no padding to give, so an empty paragraph
        // keeps the last block off the bottom edge. Not when the text ends in an unclosed fence:
        // there it would show as a line of code.
        let spaced = format!("{}\n\n&nbsp;\n", text.trim_end());
        let shown = if markdown::fenced_blocks(&spaced).last().map(|b| &b.code) == blocks.last().map(|b| &b.code) { spaced } else { text.to_string() };
        // Centered logos and links; this adds characters, so the blocks' offsets come from what is shown.
        let shown = markdown::fix_aligned_html(&shown);
        self.blocks = Arc::new(markdown::fenced_blocks(&shown));
        self.state.update(cx, |state, cx| state.set_text(&shown, cx));
    }

    /// The blocks with a Run button.
    pub fn runnable(&self) -> Vec<&FencedBlock> {
        self.blocks.iter().filter(|block| block.is_runnable()).collect()
    }

    /// The commands of every runnable block, top to bottom, for Run all; `None` when there are
    /// none.
    pub fn all_commands(&self) -> Option<String> {
        let commands: Vec<String> = self.runnable().iter().map(|block| block.commands()).filter(|c| !c.trim().is_empty()).collect();
        (!commands.is_empty()).then(|| commands.join("\n"))
    }
}

/// The row above a Markdown tab: Run all (`on_run_all`), and the Editor / Split / Preview switch
/// (`on_mode`).
pub fn toolbar(
    doc: &MarkdownDoc,
    on_mode: impl Fn(MdMode, &mut Window, &mut App) + Clone + 'static,
    on_run_all: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let runnable = doc.runnable().len();
    let segment = |mode: MdMode| {
        let active = doc.mode == mode;
        ui::clickable(mode.id())
            .role(Role::RadioButton)
            .aria_toggled(active.into())
            .flex()
            .items_center()
            .h(px(24.))
            .px(px(12.))
            .rounded(theme::radius_row())
            .cursor_pointer()
            .font_weight(FontWeight::MEDIUM)
            .text_size(theme::font_small())
            .map(|el| if active { el.bg(theme::raised()).text_color(theme::text()) } else { el.text_color(theme::muted()).hover(|s| s.text_color(theme::text())) })
            .child(mode.label())
            .on_click({
                let on_mode = on_mode.clone();
                move |_, window, cx| on_mode(mode, window, cx)
            })
    };
    div()
        .h(px(43.))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(10.))
        .border_b_1()
        .border_color(theme::border())
        .child(div().flex_1())
        .when(runnable > 0 && doc.mode.shows_preview(), |row| {
            row.child(
                ui::clickable("md-run-all")
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(theme::radius_row())
                    .cursor_pointer()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_soft())
                    .hover(|s| s.bg(theme::raised()).text_color(theme::text()))
                    .child(ui::glyph(assets::ICON_PLAY, px(11.), theme::muted()))
                    .child(if runnable == 1 { "Run block".to_string() } else { format!("Run all {runnable} blocks") })
                    .on_click(move |_, window, cx| on_run_all(window, cx)),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(2.))
                .rounded(theme::radius())
                .bg(theme::switcher_bg())
                .children(MdMode::ALL.map(segment)),
        )
}

/// The tab title of a run: the file, and the heading the block is under.
pub fn run_title(file: &Path, heading: Option<&str>) -> String {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match heading {
        Some(heading) => format!("{name} · {heading}"),
        None => name,
    }
}

/// The parsed block a rendered code block came from: the one whose source holds the rendered
/// block's start, else the first with the same code.
fn source_block<'a>(blocks: &'a [FencedBlock], block: &CodeBlock) -> Option<(usize, &'a FencedBlock)> {
    let code = block.code();
    block
        .span
        .and_then(|span| blocks.iter().enumerate().find(|(_, b)| b.start <= span.start && span.start < b.end.max(b.start + 1)))
        .or_else(|| blocks.iter().enumerate().find(|(_, b)| b.code.trim_end() == code.trim_end()))
}

/// The preview element of a Markdown file.
pub fn preview(doc: &MarkdownDoc, file: &Path, actions: async_channel::Sender<PreviewAction>) -> impl IntoElement {
    let base = file.parent().map(Path::to_path_buf).unwrap_or_default();
    let blocks = doc.blocks.clone();
    let run_file = file.to_path_buf();
    let run_actions = actions.clone();
    let copy_scope = file.to_string_lossy().into_owned();
    let link_base = base.clone();
    let image_base = base;
    // Room above the code for the language, Copy and Run, which otherwise cover the end of the
    // first line in a narrow preview.
    let style = TextViewStyle { code_block: StyleRefinement::default().pt(px(34.)).bg(theme::input_bg()).border_1().border_color(theme::border()).rounded(px(7.)), ..TextViewStyle::default() };
    let view = TextView::new(&doc.state)
        .style(style)
        .scrollable(true)
        .selectable(true)
        .code_block_actions(move |block, window, cx| {
            let lang = block.lang().map(|l| l.to_string()).unwrap_or_default();
            let found = source_block(&blocks, block);
            let ix = found.map(|(ix, _)| ix).unwrap_or(0);
            let heading = found.and_then(|(_, b)| b.heading.clone());
            let code = block.code().to_string();
            let hidden = markdown::is_runnable(&lang) && markdown::has_hidden_characters(&code);
            let runnable = markdown::is_runnable(&lang) && !hidden;
            let copy_code = code.clone();
            let action_button = |id: ElementId| {
                ui::clickable(id)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .h(px(22.))
                    .px(px(6.))
                    .rounded(theme::radius_row())
                    .cursor_pointer()
                    .text_size(theme::font_tiny())
                    .text_color(theme::text_soft())
                    .hover(|s| s.bg(theme::border_input()).text_color(theme::text()))
            };
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .when(!lang.is_empty(), |row| row.child(div().px(px(4.)).text_size(theme::font_tiny()).text_color(theme::muted()).child(lang.clone())))
                .child({
                    // Keyed by file and block, so blocks (and the same block in other tabs) each
                    // keep their own; an unmatched block falls back to its place in the text.
                    let key = match (found, block.span) {
                        (Some((ix, _)), _) => format!("md-copied:{copy_scope}:{ix}"),
                        (None, span) => format!("md-copied:{copy_scope}:@{}", span.map(|s| s.start).unwrap_or(0)),
                    };
                    let feedback = window.use_keyed_state(SharedString::from(key), cx, |_, _| CopyFeedback::default());
                    let (copied, clicks) = (feedback.read(cx).shown, feedback.read(cx).click);
                    let button = action_button(ui::eid("md-copy", ix)).aria_label("Copy this block").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_code.clone()));
                        feedback.update(cx, |state, cx| {
                            state.shown = true;
                            state.click += 1;
                            let click = state.click;
                            cx.notify();
                            cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(COPIED_FOR).await;
                                let _ = this.update(cx, |state, cx| {
                                    if state.click == click {
                                        state.shown = false;
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        });
                    });
                    if copied {
                        button.child(ui::pop_in(
                            // A new id per click replays the animation on a repeat click.
                            ui::eid("md-copied", clicks as usize),
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .text_color(theme::green_text())
                                .child(ui::glyph(assets::ICON_CHECK, px(12.), theme::green_text()))
                                .child("Copied"),
                        ))
                    } else {
                        button.child(ui::glyph(assets::ICON_COPY, px(12.), theme::muted()))
                    }
                })
                // A shell block that holds characters the preview does not show: no Run button.
                .when(hidden, |row| {
                    row.child(div().px(px(4.)).text_size(theme::font_tiny()).text_color(theme::orange()).child("Hidden characters, not run"))
                })
                .when(runnable, |row| {
                    let actions = run_actions.clone();
                    let file = run_file.clone();
                    let title = run_title(&file, heading.as_deref());
                    let commands = markdown::commands(&lang, &code);
                    row.child(
                        action_button(ui::eid("md-run", ix))
                            .px(px(10.))
                            .bg(theme::border_input())
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(theme::font_small())
                            .text_color(theme::text())
                            .child(ui::glyph(assets::ICON_PLAY, px(11.), theme::muted()))
                            .child("Run")
                            .on_click(move |_, _, _| {
                                let _ = actions.try_send(PreviewAction::Run {
                                    file: file.clone(),
                                    title: title.clone(),
                                    commands: commands.clone(),
                                });
                            }),
                    )
                })
        })
        .on_link_click(move |url, event, window, cx| {
            let url = url.to_string();
            if url.starts_with('#') {
                return; // an anchor in the same file: not handled
            }
            let web = url.starts_with("http://") || url.starts_with("https://");
            // a right-click opens nothing; on a web link it shows the link's menu
            if let ClickEvent::Mouse(click) = event {
                if click.up.button == MouseButton::Right {
                    if web {
                        let _ = actions.try_send(PreviewAction::LinkMenu { url, at: click.up.position });
                    }
                    return;
                }
            }
            if web {
                let _ = actions.try_send(PreviewAction::OpenUrl(url));
                return;
            }
            if url.contains("://") || url.starts_with("mailto:") {
                ui::open_external(&url, window, cx);
                return;
            }
            let path = url.split(['#', '?']).next().unwrap_or("").to_string();
            if path.is_empty() {
                return;
            }
            let target = link_base.join(percent_decode(&path));
            let _ = actions.try_send(PreviewAction::Open(target));
        })
        .image_source(move |uri| {
            let text = uri.to_string();
            if text.contains("://") || text.starts_with("data:") {
                ImageSource::from(uri.clone())
            } else {
                let path = text.split(['#', '?']).next().unwrap_or("").to_string();
                ImageSource::from(image_base.join(percent_decode(&path)))
            }
        })
        .size_full();
    // The view fills the tab and centers its text with padding, not a narrower box around it: the
    // library draws the scrollbar on the view's own edge, which is then the edge of the tab.
    container_query(move |size, _, _| {
        let side = ((size.width - px(COLUMN_WIDTH)) / 2.).max(px(COLUMN_MARGIN));
        view.px(side)
    })
    .size_full()
}

/// `%20`-style escapes in a relative link.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut ix = 0;
    while ix < bytes.len() {
        if bytes[ix] == b'%' && ix + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(high), Some(low)) = (hex(bytes[ix + 1]), hex(bytes[ix + 2])) {
                out.push((high * 16 + low) as u8);
                ix += 3;
                continue;
            }
        }
        out.push(bytes[ix]);
        ix += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// GIFs play, here and in an image tab. Needs GPUI's test windows: `cargo test -p tandom --features driver gifs_play`.
#[cfg(all(test, feature = "driver"))]
mod gifs_play {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use gpui_kit::{
        AnyWindowHandle, Context, ImgResourceLoader, IntoElement, ParentElement as _, Render, Resource, Styled as _, TestAppContext,
        VisualTestContext, Window, div,
    };

    use super::{MarkdownDoc, MdMode, preview};
    use crate::image_view::ImageView;
    use crate::theme;

    /// Two frames of one pixel, 20 ms each.
    const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff\
        \x21\xf9\x04\x00\x02\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\
        \x21\xf9\x04\x00\x02\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x4c\x01\x00\x3b";

    struct Preview {
        doc: MarkdownDoc,
        file: PathBuf,
    }

    impl Render for Preview {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (actions, _) = async_channel::unbounded();
            div().size_full().child(preview(&self.doc, &self.file, actions))
        }
    }

    fn gif(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tandom-gif-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dot.gif");
        std::fs::write(&path, GIF).unwrap();
        path
    }

    /// Lets the window draw the frames it asks for itself; whether the second one was painted.
    fn plays(window: AnyWindowHandle, gif: &Path, cx: &mut TestAppContext) -> bool {
        let cx = &mut VisualTestContext::from_window(window, cx);
        cx.update(|window, _| window.activate_window());
        let resource = Resource::from(gif.to_path_buf());
        for _ in 0..40 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
            let second = cx.update(|window, cx| {
                window.simulate_next_frame(cx);
                match cx.fetch_asset::<ImgResourceLoader>(&resource) {
                    Some(Ok(image)) => {
                        assert_eq!(image.frame_count(), 2);
                        window.has_image_frame_atlas_entry(image.id, 1)
                    }
                    _ => false,
                }
            });
            if second {
                return true;
            }
        }
        false
    }

    #[gpui_kit::test]
    fn in_an_image_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            theme::apply(cx);
        });
        let path = gif("tab");
        let window = cx.add_window(|window, cx| ImageView::new(path.clone(), window, cx));
        assert!(plays(window.into(), &path, cx));
    }

    #[gpui_kit::test]
    fn in_a_markdown_preview(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            theme::apply(cx);
        });
        for (name, text) in [("alone", "![dot](dot.gif)"), ("inline", "text ![dot](dot.gif) more"), ("html", "<p align=\"center\"><img src=\"dot.gif\" width=\"40\"></p>")] {
            let path = gif(name);
            let window = cx.add_window(|_, cx| {
                let mut doc = MarkdownDoc::new(MdMode::Preview, cx);
                doc.set_text(text, cx);
                Preview { doc, file: path.with_file_name("README.md") }
            });
            assert!(plays(window.into(), &path, cx), "{name}");
        }
    }
}
