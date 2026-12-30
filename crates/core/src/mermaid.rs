//! Mermaid diagrams: the source of a ```` ```mermaid ```` block to an SVG, in Tandom's colours. The
//! app draws the SVG (`mermaid.rs` there). Nothing leaves the computer and no browser is needed:
//! the `merman` crate does the work.
//!
//! The source comes from an agent, a README or a pull request, so it is not trusted: a diagram has
//! limits on its size and time, and the SVG refers to no files or addresses.

use std::time::Duration;

use merman::svg::SvgPipeline;
use merman::theme::{Appearance, ThemeCompiler, ThemeSelection};
use merman::{
    MermaidEngine, OperationControl, RenderError, RenderOutput, RenderRequest, Renderer, SourcePresentationConfig, SvgEnvironment, SvgRequest,
};
use serde_json::json;

/// How long one diagram may take. Usual ones take some tens of milliseconds.
const TIME_LIMIT: Duration = Duration::from_secs(4);
/// Longer sources are not drawn. The renderer has limits of its own, on nodes and lines.
const MAX_SOURCE: usize = 64 * 1024;
/// The longest reason shown under a diagram that can not be drawn.
const MAX_REASON: usize = 160;

/// The name of the threads of [`on_own_thread`].
pub(crate) const THREAD: &str = "mermaid";
const STACK: usize = 32 * 1024 * 1024;

/// The colours and fonts of diagrams. Colours are 0xRRGGBB.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    /// Dark on light: what the colours below do not name is made to fit.
    pub light: bool,
    pub background: u32,
    pub node: u32,
    pub group: u32,
    pub border: u32,
    pub line: u32,
    pub text: u32,
    pub text_soft: u32,
    pub accent: u32,
    pub font: &'static str,
    pub mono_font: &'static str,
    pub font_size: f32,
}

/// The font of a text to measure, as SVG attributes have it.
pub struct TextFont<'a> {
    pub family: &'a str,
    pub size: f32,
    pub weight: &'a str,
    pub style: &'a str,
}

/// Whether a fence's language is Mermaid.
pub fn is_mermaid(lang: &str) -> bool {
    lang.trim().eq_ignore_ascii_case("mermaid")
}

/// Whether a fenced block, given with its fences, is closed. While an answer is still coming in,
/// half a diagram is no diagram yet.
pub fn is_closed(fenced: &str) -> bool {
    let mut lines = fenced.trim_end().lines();
    let (Some(first), Some(last)) = (lines.next(), lines.next_back()) else {
        return false;
    };
    let fence = |line: &str| {
        // the fence of a block in a quote comes after its `>`
        let line = line.trim_start_matches([' ', '\t', '>']);
        let kind = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let len = line.chars().take_while(|c| *c == kind).count();
        Some((kind, len, line[len..].trim().is_empty()))
    };
    match (fence(first), fence(last)) {
        (Some((kind, len, _)), Some((end_kind, end_len, bare))) => kind == end_kind && end_len >= len && bare,
        _ => false,
    }
}

/// Runs `work`, the drawing of a diagram, on a thread of its own and waits for it; `None` when it
/// panicked. A mistake in the renderer must cost a diagram, not the app: such a panic is logged but
/// is no crash (see [`crate::log::init`]), and deeply nested diagrams get a stack that is larger
/// than that of the background threads.
pub fn on_own_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    std::thread::Builder::new().name(THREAD.to_string()).stack_size(STACK).spawn(work).ok()?.join().ok()
}

/// The SVG of a diagram, or why it can not be drawn, to show to the user. `measure` gives the width
/// of a line of text as the SVG will be drawn, so that texts fit in their boxes. Blocks.
pub fn svg(source: &str, look: &Look, measure: impl Fn(&str, &TextFont) -> Option<f32> + Send + Sync + 'static) -> Result<String, String> {
    if source.len() > MAX_SOURCE {
        return Err("it is too large".to_string());
    }
    let font = look.font;
    let environment = SvgEnvironment::deterministic().with_line_width_measurer(move |text, style| {
        let font = TextFont {
            family: style.font_family.as_deref().unwrap_or(font),
            size: style.font_size as f32,
            weight: style.font_weight.as_deref().unwrap_or("400"),
            style: style.font_style.as_deref().unwrap_or("normal"),
        };
        measure(text, &font).map(f64::from)
    });
    // The theme goes in after the environment, which brings one of its own.
    let mut request = SvgRequest::default().with_environment(environment).with_native_theme(theme(look)?);
    // Turns HTML labels into SVG text, and takes out what refers to something outside the SVG.
    request.pipeline = Some(SvgPipeline::resvg_safe());
    let config = SourcePresentationConfig::from_value(json!({ "look": "classic", "fontFamily": look.font }));
    let control = OperationControl::new().with_deadline(TIME_LIMIT);
    let output = Renderer::new()
        .with_presentation_engine(MermaidEngine::new().with_site_config(config))
        .render(RenderRequest::svg(source, control, request))
        .map_err(|error| reason(&error))?;
    match output {
        RenderOutput::Svg(Some(svg)) => Ok(svg.svg().to_string()),
        _ => Err("it is not a kind of diagram Tandom knows".to_string()),
    }
}

fn theme(look: &Look) -> Result<ThemeSelection, String> {
    let hex = |color: u32| format!("#{color:06x}");
    let (name, appearance) = if look.light { ("light", Appearance::Light) } else { ("dark", Appearance::Dark) };
    let document = json!({
        "schema_version": 2,
        "extends": "studio",
        "typography": { "sans": [look.font, "sans-serif"], "mono": [look.mono_font, "monospace"], "base_size_px": look.font_size },
        "appearances": { name: {
            "seed": { "canvas": hex(look.background), "ink": hex(look.text), "accent": hex(look.accent) },
            "roles": {
                "canvas": hex(look.background),
                "surface.node": hex(look.node),
                "surface.container": hex(look.group),
                "stroke.border": hex(look.border),
                "stroke.connector": hex(look.line),
                "text.primary": hex(look.text),
                "text.muted": hex(look.text_soft),
                "text.title": hex(look.text),
            },
        } },
    });
    let theme = ThemeCompiler::new().compile_json(document.to_string().as_bytes(), Some(appearance)).map_err(|error| error.to_string())?;
    Ok(ThemeSelection::compiled(theme))
}

/// Why a diagram can not be drawn, in one short line.
fn reason(error: &RenderError) -> String {
    match error {
        RenderError::Cancelled(_) => return "it takes too long".to_string(),
        RenderError::ResourceLimitExceeded(_) => return "it is too large".to_string(),
        _ => {}
    }
    let text = error.to_string();
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("it has a mistake");
    // "Diagram parse error (flowchart-v2): Unterminated …"
    let line = line.strip_prefix("Diagram parse error (").and_then(|rest| rest.split_once("): ")).map_or(line, |(_, what)| what);
    if line.chars().count() <= MAX_REASON {
        return line.to_string();
    }
    format!("{}…", line.chars().take(MAX_REASON).collect::<String>().trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOK: Look = Look {
        light: false,
        background: 0x17181a,
        node: 0x2b2d30,
        group: 0x1e1f22,
        border: 0x55585e,
        line: 0x9da2ab,
        text: 0xdfe1e5,
        text_soft: 0xb4b8bf,
        accent: 0xe2a53a,
        font: "Inter",
        mono_font: "Menlo",
        font_size: 13.,
    };

    fn draw(source: &str) -> Result<String, String> {
        svg(source, &LOOK, |text, font| Some(text.chars().count() as f32 * font.size * 0.55))
    }

    #[test]
    fn draws_the_usual_kinds() {
        for (source, shows) in [
            ("flowchart TD\n  A[Log in] --> B{Valid?}\n  B -->|Yes| C[(Sessions)]", "Sessions"),
            ("graph LR\n  A --> B", ">B<"),
            ("sequenceDiagram\n  participant U as User\n  U->>API: POST /login\n  API-->>U: 200", "POST /login"),
            ("classDiagram\n  Animal <|-- Duck\n  Duck : +swim()", "Duck"),
            ("stateDiagram-v2\n  [*] --> Draft\n  Draft --> Merged: approve", "approve"),
            ("erDiagram\n  USER ||--o{ SESSION : has\n  USER {\n    int id PK\n  }", "SESSION"),
            ("gantt\n  dateFormat YYYY-MM-DD\n  section Work\n  Form :a1, 2026-01-01, 5d", "Form"),
            ("pie title Files\n  \"Backend\" : 4\n  \"Frontend\" : 3", "Backend"),
            ("mindmap\n  root((Tandom))\n    Agents", "Agents"),
            ("gitGraph\n  commit\n  branch feature\n  commit", "feature"),
        ] {
            let svg = draw(source).unwrap_or_else(|e| panic!("{source}: {e}"));
            assert!(svg.contains(shows), "{source}: {svg}");
            // the app's SVG renderer shows no HTML
            assert!(!svg.contains("<foreignObject"), "{source}");
        }
    }

    #[test]
    fn has_the_colours_of_the_app() {
        let svg = draw("flowchart TD\n  A --> B").unwrap().to_lowercase();
        for color in ["#17181a", "#2b2d30", "#dfe1e5"] {
            assert!(svg.contains(color), "{color}: {svg}");
        }
    }

    #[test]
    fn has_the_colours_of_the_light_theme() {
        let look = Look { light: true, background: 0xf7f8fa, node: 0xf2f3f5, text: 0x1f2328, ..LOOK };
        let svg = svg("flowchart TD\n  A --> B", &look, |text, font| Some(text.chars().count() as f32 * font.size * 0.55)).unwrap().to_lowercase();
        for color in ["#f7f8fa", "#f2f3f5", "#1f2328"] {
            assert!(svg.contains(color), "{color}: {svg}");
        }
    }

    #[test]
    fn labels_can_have_line_breaks_and_bold() {
        let svg = draw("flowchart LR\n  A[\"One<br/>two <b>three</b>\"]").unwrap();
        assert!(svg.contains("three") && !svg.contains("&lt;b") && !svg.contains("&lt;br"), "{svg}");
    }

    #[test]
    fn says_why_it_can_not() {
        for source in ["", "hello there", "flowchart TD\n  A -->|x B[", "sequenceDiagram\n  A->>"] {
            let error = draw(source).unwrap_err();
            assert!(!error.is_empty() && !error.contains('\n') && error.chars().count() <= MAX_REASON + 1, "{source}: {error}");
        }
        assert_eq!(draw("flowchart TD\n  A -->|x B[").unwrap_err(), "Unterminated flowchart pipe edge label");
        assert_eq!(draw(&"a".repeat(MAX_SOURCE + 1)).unwrap_err(), "it is too large");
    }

    #[test]
    fn a_huge_diagram_ends_in_time() {
        let edges: String = (0..3000).map(|n| format!("  N{n} --> N{}\n", (n * 7 + 1) % 3000)).collect();
        let start = std::time::Instant::now();
        let _ = draw(&format!("flowchart TD\n{edges}"));
        assert!(start.elapsed() < TIME_LIMIT * 4, "{:?}", start.elapsed());
    }

    #[test]
    fn a_panic_or_deep_nesting_costs_only_the_diagram() {
        assert_eq!(on_own_thread(|| -> u8 { panic!("a mistake") }), None);
        let deep: String = (0..2000).map(|n| format!("subgraph S{n}\n")).collect();
        let source = format!("flowchart TD\n{deep}A\n{}", "end\n".repeat(2000));
        assert!(on_own_thread(move || draw(&source)).is_some());
    }

    #[test]
    fn refers_to_nothing_outside() {
        for source in [
            "flowchart TD\n  A@{ img: \"file:///etc/passwd.png\", label: \"x\", w: 60, h: 60 }",
            "flowchart TD\n  A@{ img: \"https://example.com/track.png\", label: \"x\", w: 60, h: 60 }",
            "flowchart TD\n  A[\"<img src='https://example.com/track.png'/> x\"]",
            "%%{init: {\"themeCSS\": \"@import url(https://example.com/track.css);\"}}%%\nflowchart TD\n  A --> B",
        ] {
            if let Ok(svg) = draw(source) {
                assert!(!svg.contains("example.com") && !svg.contains("/etc/passwd"), "{source}: {svg}");
            }
        }
    }

    #[test]
    fn half_a_block_is_not_closed() {
        assert!(is_closed("```mermaid\ngraph TD\n```"));
        assert!(is_closed("~~~~mermaid\ngraph TD\n~~~~\n"));
        assert!(is_closed("```mermaid\n> graph TD\n> ```"));
        assert!(!is_closed("```mermaid"));
        assert!(!is_closed("```mermaid\ngraph TD\n  A --> B"));
        assert!(!is_closed("```mermaid\ngraph TD\n``"));
        assert!(!is_closed("````mermaid\ngraph TD\n```"));
        assert!(!is_closed("```mermaid\ngraph TD\n```js"));
    }

    #[test]
    fn knows_the_language() {
        assert!(is_mermaid("mermaid") && is_mermaid("Mermaid "));
        assert!(!is_mermaid("") && !is_mermaid("js"));
    }
}
