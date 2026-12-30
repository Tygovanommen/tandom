//! Mermaid diagrams in rendered Markdown: the chat, the preview of a file, pull requests. A
//! ```` ```mermaid ```` block becomes a picture, with buttons for its source and to copy it; a
//! click shows it large. One that can not be drawn stays a code block that says why.
//!
//! `tandom_core::mermaid` makes the SVG; GPUI's own SVG renderer draws it, and also measures the
//! texts for it, so that they fit in their boxes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::base::SelectableText;
use gpui_kit::component::scroll::ScrollableMask;
use gpui_kit::component::text::{markdown_ast, MarkdownNode, MarkdownParseContext, TextView};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;
use tandom_core::api::ColourTheme;
use tandom_core::mermaid::{self, Look};

use crate::access::Explained as _;
use crate::theme::px;
use crate::{image_view, theme, ui};

/// The name of our blocks in the Markdown view.
const BLOCK: &str = "mermaid";
/// The tallest a diagram gets between text; a click shows it larger.
const MAX_HEIGHT: f32 = 560.;
/// How far a wide one shrinks to fit; past that its texts can not be read, and it scrolls sideways.
const MIN_SHRINK: f32 = 0.65;
/// How much sharper than on the page the picture of the large view is.
const LARGE_SCALE: f32 = 2.;
/// How many diagrams are kept drawn.
const KEPT: usize = 24;

fn look() -> Look {
    Look {
        light: theme::is_light(),
        // the background of a code block
        background: theme::INPUT_BG.value(),
        node: theme::RAISED.value(),
        group: theme::PANEL.value(),
        border: theme::SCROLL_THUMB_HOVER.value(),
        line: theme::MUTED.value(),
        text: theme::TEXT.value(),
        text_soft: theme::TEXT_SOFT.value(),
        accent: theme::AMBER.value(),
        font: "Inter",
        mono_font: "Menlo",
        font_size: 13.,
    }
}

/// A picture and how large it is on the page, in pixels at the zoom it was drawn for.
#[derive(Clone)]
struct Picture {
    image: Arc<RenderImage>,
    size: Size<f32>,
}

enum Drawn {
    /// Being drawn: the source shows until then, as while the block came in.
    Not,
    Picture(Picture),
    Failed(SharedString),
}

/// One diagram, shared by every place that shows the same source.
struct Diagram {
    drawn: Drawn,
    /// The interface zoom it is (being) drawn for, and in which theme.
    zoom: f32,
    theme: ColourTheme,
    shows_source: bool,
    /// Counts up with every frame it is in, over all diagrams: the lowest was seen longest ago.
    seen: u64,
    draw: Option<Task<()>>,
}

#[derive(Default)]
struct Diagrams {
    by_source: HashMap<SharedString, Entity<Diagram>>,
    seen: u64,
}

impl Global for Diagrams {}

impl Diagram {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| {
            if let Drawn::Picture(picture) = &this.drawn {
                cx.drop_image(picture.image.clone(), None);
            }
        })
        .detach();
        Diagram { drawn: Drawn::Not, zoom: 0., theme: ColourTheme::Dark, shows_source: false, seen: 0, draw: None }
    }

    /// Draws it for `zoom`; the earlier picture stays until the new one is there.
    fn draw(&mut self, source: SharedString, zoom: f32, cx: &mut Context<Self>) {
        self.zoom = zoom;
        self.theme = theme::on_screen();
        let renderer = cx.svg_renderer();
        self.draw = Some(cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { on_own_thread(move || draw(&source, zoom, renderer)) }).await;
            this.update(cx, |this, cx| {
                let drawn = match result {
                    Ok(picture) => Drawn::Picture(picture),
                    Err(error) => Drawn::Failed(error.into()),
                };
                if let Drawn::Picture(old) = std::mem::replace(&mut this.drawn, drawn) {
                    cx.drop_image(old.image, None);
                }
                cx.notify();
            })
            .ok();
        }));
    }
}

fn on_own_thread<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    mermaid::on_own_thread(work).unwrap_or_else(|| Err("the renderer failed on it".to_string()))
}

fn svg(source: &str, renderer: &SvgRenderer) -> Result<String, String> {
    let measuring = renderer.clone();
    mermaid::svg(source, &look(), move |text, font| {
        let font = SvgTextFont { family: font.family, size: font.size, weight: font.weight, style: font.style };
        measuring.measure_text_width(text, &font).ok()
    })
}

/// *blocking*
fn draw(source: &str, zoom: f32, renderer: SvgRenderer) -> Result<Picture, String> {
    let svg = svg(source, &renderer)?;
    let image = renderer.render_single_frame(svg.as_bytes(), zoom).map_err(|error| error.to_string())?;
    let pixels = image.size(0);
    let size = size(pixels.width.0 as f32 / SMOOTH_SVG_SCALE_FACTOR, pixels.height.0 as f32 / SMOOTH_SVG_SCALE_FACTOR);
    Ok(Picture { image, size })
}

/// *blocking*. Writes a large picture of the diagram for the image viewer, the same file for the
/// same source and theme.
fn large_picture(source: &str, renderer: SvgRenderer) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (source, theme::on_screen()).hash(&mut hasher);
    let dir = std::env::temp_dir().join("tandom-diagrams");
    let path = dir.join(format!("diagram-{:016x}.png", hasher.finish()));
    if path.is_file() {
        return Ok(path);
    }
    let svg = svg(source, &renderer)?;
    let picture = renderer.render_single_frame(svg.as_bytes(), LARGE_SCALE).map_err(|error| error.to_string())?;
    let (pixels, mut bytes) = (picture.size(0), picture.as_bytes(0).unwrap_or_default().to_vec());
    // GPUI keeps blue first
    bytes.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| pixel.swap(0, 2));
    let mut png = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut png);
    image::ImageEncoder::write_image(encoder, &bytes, pixels.width.0 as u32, pixels.height.0 as u32, image::ExtendedColorType::Rgba8)
        .map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    tandom_core::files::write_bytes(&path, &png)?;
    Ok(path)
}

/// The diagram of `source`, being drawn when it is new or the zoom or theme changed.
fn diagram(source: &SharedString, cx: &mut App) -> Entity<Diagram> {
    let zoom = theme::zoom();
    let diagrams = cx.default_global::<Diagrams>();
    diagrams.seen += 1;
    let seen = diagrams.seen;
    let known = diagrams.by_source.get(source).cloned();
    let diagram = known.unwrap_or_else(|| {
        forget_oldest(cx);
        let diagram = cx.new(Diagram::new);
        cx.global_mut::<Diagrams>().by_source.insert(source.clone(), diagram.clone());
        diagram
    });
    diagram.update(cx, |this, cx| {
        this.seen = seen;
        if this.zoom != zoom || this.theme != theme::on_screen() {
            this.draw(source.clone(), zoom, cx);
        }
    });
    diagram
}

fn forget_oldest(cx: &mut App) {
    let diagrams = &cx.global::<Diagrams>().by_source;
    if diagrams.len() < KEPT {
        return;
    }
    let oldest = diagrams.iter().min_by_key(|(_, diagram)| diagram.read(cx).seen).map(|(source, _)| source.clone());
    if let Some(oldest) = oldest {
        cx.global_mut::<Diagrams>().by_source.remove(&oldest);
    }
}

/// `view` with its Mermaid blocks drawn. `scope` tells the views of a window apart.
pub fn with_diagrams(view: TextView, scope: impl Into<SharedString>) -> TextView {
    let scope = scope.into();
    view.markdown_block_parser(parse).markdown_block_renderer(BLOCK, move |node, window, cx| render(node, &scope, window, cx))
}

fn parse(node: &markdown_ast::Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
    let markdown_ast::Node::Code(code) = node else {
        return None;
    };
    if !mermaid::is_mermaid(code.lang.as_deref()?) {
        return None;
    }
    let fenced = cx.node_source(node)?;
    if !mermaid::is_closed(fenced) {
        return None;
    }
    let source = SharedString::from(code.value.clone());
    Some(MarkdownNode::new(BLOCK, source.clone()).text(source).markdown(fenced.to_string()).accessibility_label("Mermaid diagram"))
}

fn render(node: &MarkdownNode, scope: &SharedString, window: &mut Window, cx: &mut App) -> AnyElement {
    let Some(source) = node.data::<SharedString>().cloned() else {
        return div().into_any_element();
    };
    let at = node.source_range().map_or(0, |range| range.start);
    let id = |name: &str| ElementId::Name(format!("mermaid-{name}:{scope}:{at}").into());
    let diagram = diagram(&source, cx);
    let Diagram { drawn, shows_source, .. } = diagram.read(cx);
    let (picture, failed) = match drawn {
        Drawn::Picture(picture) => (Some(picture.clone()), None),
        Drawn::Failed(why) => (None, Some(why.clone())),
        Drawn::Not => (None, None),
    };
    let shows_source = *shows_source;

    let toggle = picture.is_some().then(|| {
        let (label, about) = if shows_source { ("Diagram", "Show the diagram") } else { ("Source", "Show the source of this diagram") };
        let diagram = diagram.clone();
        ui::block_button(id("source")).aria_label(about).child(label).on_click(move |_, _, cx| {
            diagram.update(cx, |this, cx| {
                this.shows_source = !this.shows_source;
                cx.notify();
            })
        })
    });
    let copy = ui::copy_block_button(id("copy"), format!("mermaid-copied:{scope}:{at}"), source.to_string(), window, cx);
    let buttons = div()
        .absolute()
        .top(px(6.))
        .right(px(6.))
        .flex()
        .items_center()
        .gap(px(2.))
        .child(div().px(px(4.)).text_size(theme::font_tiny()).text_color(theme::muted()).child("mermaid"))
        .children(toggle)
        .child(copy);

    let body = match picture.filter(|_| !shows_source) {
        Some(picture) => {
            let shrink = (f32::from(px(MAX_HEIGHT)) / picture.size.height).min(1.);
            let (width, ratio) = (picture.size.width * shrink, picture.size.width / picture.size.height);
            let picture = ui::clickable(id("picture"))
                .flex_none()
                .mx_auto()
                .w(theme::raw_px(width))
                .max_w_full()
                .min_w(theme::raw_px(width * MIN_SHRINK))
                .aspect_ratio(ratio)
                .cursor_pointer()
                .explain("Show this diagram large")
                .child(img(picture.image).size_full().object_fit(ObjectFit::Contain))
                .on_click(move |_, window, cx| show_large(source.clone(), window, cx));
            // Clipped, with the scrolling left to the mask: `overflow_x_scroll` would also take the
            // vertical wheel from the conversation around it.
            let scroll = window.use_keyed_state(id("scroll"), cx, |_, _| ScrollHandle::default()).read(cx).clone();
            div()
                .relative()
                .w_full()
                .min_w_0()
                .child(div().id(id("scrolled")).w_full().flex().overflow_x_hidden().track_scroll(&scroll).child(picture))
                .child(ScrollableMask::new(Axis::Horizontal, &scroll).id(id("mask")))
                .into_any_element()
        }
        None => div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::mono_font_size())
                    .line_height(relative(1.6))
                    .child(SelectableText::new(id("text"), source)),
            )
            .children(failed.map(|why| {
                div().text_size(theme::font_small()).text_color(theme::muted()).child(format!("This diagram can not be drawn: {why}"))
            }))
            .into_any_element(),
    };
    div()
        .id(id("block"))
        .test_support()
        .relative()
        .w_full()
        .min_w_0()
        .px(px(16.))
        .pt(px(34.))
        .pb(px(14.))
        .bg(theme::input_bg())
        .border_1()
        .border_color(theme::border())
        .rounded(px(7.))
        .overflow_hidden()
        .child(body)
        .child(buttons)
        .into_any_element()
}

/// Shows the diagram in the image viewer, over the window.
fn show_large(source: SharedString, window: &mut Window, cx: &mut App) {
    let renderer = cx.svg_renderer();
    window
        .spawn(cx, async move |cx| {
            let written = cx.background_spawn(async move { on_own_thread(move || large_picture(&source, renderer)) }).await;
            cx.update(|window, cx| match written {
                Ok(path) => image_view::open_dialog(path, "Diagram".into(), window, cx),
                Err(error) => tandom_core::log::warn(&format!("could not show a diagram large: {error}")),
            })
            .ok();
        })
        .detach();
}
