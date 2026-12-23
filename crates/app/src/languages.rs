//! The editor's languages beyond what gpui-kit colours well by itself. Which file gets which
//! language is `language_for` in core.
//!
//! - Dockerfiles, INI (and `.env`) and XML have no grammar in gpui-kit: added here.
//! - The grammars come from many authors, whose highlight queries use names our theme does not
//!   have (`@conditional`, `@escape`, ...). Those would stay plain, so they are renamed.
//!
//! Vue is in `vue.rs`.

use gpui_kit::component::highlighter::{LanguageConfig, LanguageRegistry};

/// Capture names of the grammars' queries, and the name in our theme (`SYNTAX_THEME`).
const RENAMES: &[(&str, &str)] = &[
    ("conditional", "keyword"),
    ("repeat", "keyword"),
    ("include", "keyword"),
    ("exception", "keyword"),
    ("storageclass", "keyword"),
    ("type.qualifier", "keyword"),
    ("type.builtin", "keyword"), // `int`, `u32`, `varchar`
    ("constant.builtin", "keyword"), // `None`, `nil`, `true`
    ("variable.builtin", "variable.special"), // `self`
    ("float", "number"),
    ("escape", "string.escape"),
    ("field", "property"),
];

/// The languages whose query is adapted: the ones that came with this file.
const ADAPTED: &[&str] = &[
    "bash", "yaml", "toml", "sql", "graphql", "diff", "make", "cmake", "rust", "go", "python", "ruby", "java", "kotlin",
    "swift", "c", "cpp", "csharp", "lua", "proto", "svelte", "astro",
];

/// Rules a language's own query lacks. They go first: for the same text the first rule wins.
fn extra_rules(language: &str) -> &'static str {
    match language {
        "bash" => r#"["declare" "typeset" "readonly" "local"] @keyword"#,
        "rust" => "[(integer_literal) (float_literal)] @number\n(boolean_literal) @boolean",
        "toml" => "(table (bare_key) @keyword)\n(table (dotted_key (bare_key) @keyword))\n(table_array_element (bare_key) @keyword)\n(table_array_element (dotted_key (bare_key) @keyword))",
        "sql" => "[(keyword_asc) (keyword_desc) (keyword_default) (keyword_auto_increment) (keyword_unsigned) (keyword_collate) (keyword_engine)] @keyword",
        "make" => "(variable_assignment name: (word) @constant)",
        "javascript" => "(jsx_opening_element name: (identifier) @tag)\n(jsx_closing_element name: (identifier) @tag)\n(jsx_self_closing_element name: (identifier) @tag)",
        "ini" => "(section_name (text) @keyword)\n(setting_value) @string",
        _ => "",
    }
}

/// The query with our theme's names. `@spell` marks text for a spell checker; it would take the
/// colour away from the comment it is on.
fn adapt(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut rest = query;
    while let Some(at) = rest.find('@') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let end = after.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))).unwrap_or(after.len());
        let name = &after[..end];
        if name != "spell" {
            out.push('@');
            out.push_str(RENAMES.iter().find(|(from, _)| *from == name).map_or(name, |(_, to)| to));
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn highlights(language: &str, query: &str) -> String {
    format!("{}\n{}", extra_rules(language), adapt(query))
}

/// Adds and adapts the languages. Call once, after `gpui_kit::init`.
pub fn register() {
    let registry = LanguageRegistry::singleton();
    for name in ADAPTED {
        let Some(mut config) = registry.language(name) else {
            continue;
        };
        // TOML calls every key a type, which is plain in our theme.
        let query = config.highlights.replace("(bare_key) @type", "(bare_key) @property");
        config.highlights = highlights(name, &query).into();
        registry.register(name, &config);
    }

    // JSX tags; the rest of JavaScript is fine as it is.
    if let Some(mut config) = registry.language("javascript") {
        config.highlights = format!("{}\n{}", extra_rules("javascript"), config.highlights).into();
        registry.register("javascript", &config);
    }

    let add = |name: &'static str, grammar, query: &str, injects: &[&'static str], injections: &str| {
        let injects = injects.iter().map(|&language| language.into()).collect();
        registry.register(name, &LanguageConfig::new(name, grammar, injects, query, injections, ""));
    };
    let docker = highlights("dockerfile", tree_sitter_containerfile::HIGHLIGHTS_QUERY);
    add("dockerfile", tree_sitter_containerfile::LANGUAGE.into(), &docker, &["bash"], tree_sitter_containerfile::INJECTIONS_QUERY);
    let ini = highlights("ini", tree_sitter_ini::HIGHLIGHTS_QUERY);
    add("ini", tree_sitter_ini::LANGUAGE.into(), &ini, &[], "");
    add("env", tree_sitter_ini::LANGUAGE.into(), &ini, &[], "");
    let xml = highlights("xml", tree_sitter_xml::XML_HIGHLIGHT_QUERY);
    add("xml", tree_sitter_xml::LANGUAGE_XML.into(), &xml, &[], "");
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::highlighter::SyntaxHighlighter;

    #[test]
    fn renames_whole_capture_names_only() {
        assert_eq!(adapt("\"if\" @conditional"), "\"if\" @keyword");
        assert_eq!(adapt("(comment) @comment @spell\n(x) @y"), "(comment) @comment \n(x) @y");
        assert_eq!(adapt("(a) @type.builtin (#eq? @type.builtin \"@\")"), "(a) @keyword (#eq? @keyword \"@\")");
        assert_eq!(adapt("(a) @fields @escape"), "(a) @fields @string.escape");
    }

    /// A query that does not fit its grammar makes the library fall back to plain text silently.
    #[test]
    fn every_language_of_a_file_has_a_working_highlighter() {
        register();
        crate::vue::register();
        for language in tandom_core::files::LANGUAGES {
            assert_eq!(SyntaxHighlighter::new(language).language().as_ref(), *language);
            assert!(LanguageRegistry::singleton().language(language).is_some_and(|config| config.has_grammar()), "{language}");
        }
    }
}
