//! Which file-type icon a file gets, by well-known name and by extension. The icons are the
//! "Symbols" set (MIT, `assets/file-icons/`); the mapping follows that theme's own
//! (`src/symbol-icon-theme.json`), cut down to what we bundle. Folders use Lucide outline icons
//! (`assets::ICON_FOLDER`, `ICON_FOLDER_OPEN`), drawn in one colour.

use crate::assets;

/// The asset path of the icon for a file called `name`.
pub fn for_file(name: &str) -> &'static str {
    assets::file_icon_path(icon_name(name))
}

/// The asset path of the (single-colour) folder glyph. Draw it with `ui::glyph`.
pub fn for_folder(open: bool) -> &'static str {
    if open {
        assets::ICON_FOLDER_OPEN
    } else {
        assets::ICON_FOLDER
    }
}

fn icon_name(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    if let Some(icon) = by_name(&lower) {
        return icon;
    }
    // Longest extension first: "login.blade.php" is Blade, not PHP.
    let mut rest = lower.as_str();
    while let Some((_, ext)) = rest.split_once('.') {
        if let Some(icon) = by_extension(ext) {
            return icon;
        }
        rest = ext;
    }
    "document"
}

fn by_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "composer.json" => "brackets-yellow",
        "composer.lock" => "lock",
        "package.json" | "package-lock.json" | ".nvmrc" | ".node-version" | ".npmrc" => "node",
        "bun.lockb" | "bun.lock" | "bunfig.toml" => "bun",
        "artisan" => "laravel",
        "dockerfile" | "docker-compose.yml" | "docker-compose.yaml" | "compose.yml" | "compose.yaml" | ".dockerignore" => {
            "docker"
        }
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitkeep" => "git",
        ".env" | ".env.example" | ".env.local" | ".env.testing" | ".env.production" | ".env.development" => "gear",
        ".editorconfig" => "editorconfig",
        "readme.md" | "readme" | "readme.txt" => "readme",
        "license" | "license.md" | "license.txt" => "license",
        "yarn.lock" | ".yarnrc" | ".yarnrc.yml" => "yarn",
        "pnpm-lock.yaml" | "pnpm-workspace.yaml" => "pnpm",
        "tsconfig.json" | "jsconfig.json" => "tsconfig",
        "phpunit.xml" | "phpunit.xml.dist" => "xml",
        ".prettierrc" | ".prettierrc.json" | ".prettierrc.js" | ".prettierignore" | "prettier.config.js" => "prettier",
        ".eslintrc" | ".eslintrc.js" | ".eslintrc.cjs" | ".eslintrc.json" | ".eslintignore" | "eslint.config.js"
        | "eslint.config.mjs" | "eslint.config.ts" => "eslint",
        "makefile" => "gear",
        _ if name.starts_with("nuxt.config.") => "nuxt",
        _ if name.starts_with("vitest.config.") => "vitest",
        _ if name.starts_with("vite.config.") => "vite",
        _ if name.starts_with("tailwind.config.") => "tailwind",
        _ if name.starts_with("tsconfig.") && name.ends_with(".json") => "tsconfig",
        _ if name.starts_with(".env.") => "gear",
        _ if name.ends_with("ignore") && name.starts_with('.') => "ignore",
        _ => return None,
    })
}

fn by_extension(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "blade.php" => "laravel",
        "php" | "phtml" => "php",
        "d.ts" | "d.mts" | "d.cts" => "ts-types",
        "test.ts" | "spec.ts" => "ts-test",
        "test.js" | "spec.js" => "js-test",
        "js" | "mjs" | "cjs" => "js",
        "ts" | "mts" | "cts" => "ts",
        "jsx" => "react",
        "tsx" => "react-ts",
        "vue" => "vue",
        "json" | "jsonc" | "json5" => "brackets-yellow",
        "md" | "markdown" | "mdx" => "markdown",
        "css" => "brackets-purple",
        "scss" | "sass" => "sass",
        "less" => "brackets-sky",
        "html" | "htm" => "code-orange",
        "twig" => "twig",
        "yaml" | "yml" => "yaml",
        "env" => "gear",
        "lock" => "lock",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp" | "avif" => "image",
        "svg" => "svg",
        "xml" => "xml",
        "sh" | "bash" | "zsh" | "bat" | "cmd" | "ps1" => "shell",
        "sql" | "sqlite" | "db" => "database",
        "toml" | "ini" | "conf" | "cfg" => "gear",
        "txt" | "log" => "text",
        "csv" | "tsv" => "csv",
        "pdf" => "pdf",
        "zip" | "gz" | "tar" | "tgz" | "rar" | "7z" => "compressed",
        "woff" | "woff2" | "ttf" | "otf" | "eot" => "font",
        "py" => "python",
        "go" => "go",
        "rs" => "rust",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::icon_name;

    #[test]
    fn maps_names_before_extensions_and_long_extensions_first() {
        assert_eq!(icon_name("LoginController.php"), "php");
        assert_eq!(icon_name("login.blade.php"), "laravel");
        assert_eq!(icon_name("nuxt.config.ts"), "nuxt");
        assert_eq!(icon_name("package.json"), "node");
        assert_eq!(icon_name("composer.json"), "brackets-yellow");
        assert_eq!(icon_name("artisan"), "laravel");
        assert_eq!(icon_name("Dockerfile"), "docker");
        assert_eq!(icon_name(".gitignore"), "git");
        assert_eq!(icon_name(".env"), "gear");
        assert_eq!(icon_name(".env.staging"), "gear");
        assert_eq!(icon_name("types.d.ts"), "ts-types");
        assert_eq!(icon_name("login.vue"), "vue");
        assert_eq!(icon_name("logo.PNG"), "image");
        assert_eq!(icon_name("Makefile"), "gear");
        assert_eq!(icon_name(".vercelignore"), "ignore");
        assert_eq!(icon_name("weird.name.xyz"), "document");
    }

    #[test]
    fn every_mapped_icon_is_bundled() {
        for name in [
            "a.php", "a.blade.php", "a.js", "a.ts", "a.d.ts", "a.test.ts", "a.test.js", "a.jsx", "a.tsx", "a.vue",
            "a.json", "a.md", "a.css", "a.scss", "a.less", "a.html", "a.twig", "a.yml", "a.env", "a.lock", "a.png",
            "a.svg", "a.xml", "a.sh", "a.sql", "a.toml", "a.ini", "a.txt", "a.log", "a.pdf", "a.zip", "a.woff2",
            "a.csv", "a.py", "a.go", "a.rs", "package.json", "artisan", "Dockerfile", ".gitignore", "README.md",
            "LICENSE", "yarn.lock", "pnpm-lock.yaml", "tsconfig.json", "phpunit.xml", ".prettierrc", ".eslintrc",
            "nuxt.config.ts", "vite.config.ts", "vitest.config.ts", "tailwind.config.js", ".editorconfig", "bun.lockb",
            ".npmignore", "unknown.xyz",
        ] {
            let icon = icon_name(name);
            assert_eq!(crate::assets::file_icon_path(icon), format!("file-icons/{icon}.svg"), "{name}");
        }
    }
}
