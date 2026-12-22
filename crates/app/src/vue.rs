//! Vue single-file components (`.vue`) in the editor and diffs. gpui-kit has no Vue grammar, so
//! "vue" is the HTML grammar with Vue's own rules on top:
//!
//! - `<script>` is JavaScript, `<script lang="ts">` (also with `setup`) TypeScript;
//! - `<style>` is CSS (SCSS mostly reads fine as CSS);
//! - the values of directives (`:prop="…"`, `@click="…"`, `v-if="…"`, `#slot="…"`) are
//!   JavaScript, and the directive names stand out as keywords.
//!
//! Text interpolation (`{{ … }}`) stays plain: the HTML grammar sees it as text.

use gpui_kit::component::highlighter::{LanguageConfig, LanguageRegistry};

const HIGHLIGHTS: &str = r#"
((attribute_name) @keyword
 (#match? @keyword "^(v-|:|@|#)"))
"#;

const INJECTIONS: &str = r#"
((script_element
  (start_tag) @_tag
  (raw_text) @injection.content)
 (#match? @_tag "lang=[\"']?tsx?[\"' >]")
 (#set! injection.language "typescript"))

((script_element
  (start_tag) @_tag
  (raw_text) @injection.content)
 (#not-match? @_tag "lang=[\"']?tsx?[\"' >]")
 (#set! injection.language "javascript"))

((style_element
  (raw_text) @injection.content)
 (#set! injection.language "css"))

((attribute
  (attribute_name) @_name
  (quoted_attribute_value (attribute_value) @injection.content))
 (#match? @_name "^(v-|:|@|#)")
 (#set! injection.language "javascript"))
"#;

/// `<?php` in the colour of a keyword instead of an HTML tag, as PhpStorm has it.
fn php_tag_as_keyword(registry: &LanguageRegistry) {
    let Some(mut php) = registry.language("php") else {
        return;
    };
    php.highlights = php.highlights.replacen("] @tag", "] @keyword", 1).into();
    registry.register("php", &php);
}

/// Adds "vue" to the editor's languages. Call once, after `gpui_kit::init`.
pub fn register() {
    let registry = LanguageRegistry::singleton();
    php_tag_as_keyword(registry);
    let Some(html) = registry.language("html") else {
        return;
    };
    let Some(grammar) = html.language.clone() else {
        return;
    };
    let highlights = format!("{HIGHLIGHTS}\n{}", html.highlights);
    let config = LanguageConfig::new(
        "vue",
        grammar,
        vec!["javascript".into(), "typescript".into(), "css".into()],
        &highlights,
        INJECTIONS,
        &html.locals,
    );
    registry.register("vue", &config);
}
