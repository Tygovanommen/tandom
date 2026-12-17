//! Which Material Icon Theme icon a file gets, by well-known name and by extension.
//! The mapping follows the theme's own (`dist/material-icons.json`), cut down to what we bundle.

use crate::assets;

/// The asset path of the icon for a file called `name`.
pub fn for_file(name: &str) -> &'static str {
    assets::file_icon_path(icon_name(name))
}

/// The asset path of the folder icon.
pub fn for_folder(open: bool) -> &'static str {
    assets::file_icon_path(if open { "folder-open" } else { "folder" })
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
    "file"
}

fn by_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "composer.json" => "json",
        "composer.lock" | "package-lock.json" | "bun.lockb" => "lock",
        "package.json" | ".nvmrc" | ".node-version" => "nodejs",
        "artisan" => "laravel",
        "dockerfile" | "docker-compose.yml" | "docker-compose.yaml" | "compose.yml" | "compose.yaml" | ".dockerignore" => {
            "docker"
        }
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitkeep" => "git",
        ".env" | ".env.example" | ".env.local" | ".env.testing" | ".env.production" | ".env.development" => "tune",
        ".editorconfig" => "settings",
        "readme.md" | "readme" | "readme.txt" => "readme",
        "license" | "license.md" | "license.txt" => "license",
        "yarn.lock" | ".yarnrc" | ".yarnrc.yml" => "yarn",
        "pnpm-lock.yaml" | "pnpm-workspace.yaml" => "pnpm",
        "tsconfig.json" | "jsconfig.json" => "tsconfig",
        "phpunit.xml" | "phpunit.xml.dist" => "phpunit",
        ".prettierrc" | ".prettierrc.json" | ".prettierrc.js" | ".prettierignore" | "prettier.config.js" => "prettier",
        ".eslintrc" | ".eslintrc.js" | ".eslintrc.cjs" | ".eslintrc.json" | ".eslintignore" | "eslint.config.js"
        | "eslint.config.mjs" | "eslint.config.ts" => "eslint",
        _ if name.starts_with("nuxt.config.") => "nuxt",
        _ if name.starts_with("vite.config.") || name.starts_with("vitest.config.") => "vite",
        _ if name.starts_with("tailwind.config.") => "tailwindcss",
        _ if name.starts_with("tsconfig.") && name.ends_with(".json") => "tsconfig",
        _ if name.starts_with(".env.") => "tune",
        _ => return None,
    })
}

fn by_extension(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "blade.php" => "laravel",
        "php" | "phtml" => "php",
        "d.ts" | "d.mts" | "d.cts" => "typescript-def",
        "test.ts" | "spec.ts" => "test-ts",
        "test.js" | "spec.js" => "test-js",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "jsx" => "react",
        "tsx" => "react_ts",
        "vue" => "vue",
        "json" | "jsonc" | "json5" => "json",
        "md" | "markdown" | "mdx" => "markdown",
        "css" => "css",
        "scss" | "sass" => "sass",
        "less" => "less",
        "html" | "htm" => "html",
        "twig" => "twig",
        "yaml" | "yml" => "yaml",
        "env" => "tune",
        "lock" => "lock",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp" | "avif" => "image",
        "svg" => "svg",
        "xml" => "xml",
        "sh" | "bash" | "zsh" | "bat" | "cmd" | "ps1" => "console",
        "sql" | "sqlite" | "db" => "database",
        "toml" => "toml",
        "ini" | "conf" | "cfg" => "settings",
        "txt" => "document",
        "log" => "log",
        "pdf" => "pdf",
        "zip" | "gz" | "tar" | "tgz" | "rar" | "7z" => "zip",
        "woff" | "woff2" | "ttf" | "otf" | "eot" => "font",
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
        assert_eq!(icon_name("package.json"), "nodejs");
        assert_eq!(icon_name("composer.json"), "json");
        assert_eq!(icon_name("artisan"), "laravel");
        assert_eq!(icon_name("Dockerfile"), "docker");
        assert_eq!(icon_name(".gitignore"), "git");
        assert_eq!(icon_name(".env"), "tune");
        assert_eq!(icon_name(".env.staging"), "tune");
        assert_eq!(icon_name("types.d.ts"), "typescript-def");
        assert_eq!(icon_name("login.vue"), "vue");
        assert_eq!(icon_name("logo.PNG"), "image");
        assert_eq!(icon_name("Makefile"), "file");
        assert_eq!(icon_name("weird.name.xyz"), "file");
    }

    #[test]
    fn every_mapped_icon_is_bundled() {
        for name in [
            "a.php", "a.blade.php", "a.js", "a.ts", "a.d.ts", "a.test.ts", "a.test.js", "a.jsx", "a.tsx", "a.vue",
            "a.json", "a.md", "a.css", "a.scss", "a.less", "a.html", "a.twig", "a.yml", "a.env", "a.lock", "a.png",
            "a.svg", "a.xml", "a.sh", "a.sql", "a.toml", "a.ini", "a.txt", "a.log", "a.pdf", "a.zip", "a.woff2",
            "package.json", "artisan", "Dockerfile", ".gitignore", "README.md", "LICENSE", "yarn.lock", "pnpm-lock.yaml",
            "tsconfig.json", "phpunit.xml", ".prettierrc", ".eslintrc", "nuxt.config.ts", "vite.config.ts",
            "tailwind.config.js", ".editorconfig",
        ] {
            let icon = icon_name(name);
            assert_eq!(crate::assets::file_icon_path(icon), format!("file-icons/{icon}.svg"), "{name}");
        }
    }
}
