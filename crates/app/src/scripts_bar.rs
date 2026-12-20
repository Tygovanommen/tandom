//! The row above a `package.json` or `composer.json` tab: a Run button per script, which types
//! `npm run <name>` (or pnpm, yarn, bun, `composer run-script`) into the terminal of the repo.

use std::path::Path;

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::*;
use tandom_core::scripts::{self, Manifest, Runner, Script};

use crate::theme::px;
use crate::{assets, theme, ui};

/// The scripts of an open manifest.
pub struct ManifestScripts {
    manifest: Manifest,
    /// The package manager of the lock file found when the tab opened.
    lock_file: Option<Runner>,
    runner: Runner,
    list: Vec<Script>,
    scroll: ScrollHandle,
}

impl ManifestScripts {
    /// For the file at `path`, when it is a manifest. Empty until [`Self::set_text`].
    pub fn of(path: &Path) -> Option<Self> {
        let manifest = Manifest::of(path)?;
        let lock_file = match manifest {
            Manifest::Package => path.parent().and_then(scripts::lock_file_runner),
            Manifest::Composer => None,
        };
        let runner = if manifest == Manifest::Composer { Runner::Composer } else { lock_file.unwrap_or(Runner::Npm) };
        Some(ManifestScripts { manifest, lock_file, runner, list: Vec::new(), scroll: ScrollHandle::new() })
    }

    /// Reads the scripts of `text`. Text that is no JSON (half-typed) keeps the ones there were,
    /// so the row does not come and go while typing.
    pub fn set_text(&mut self, text: &str) {
        let Some(list) = scripts::scripts(self.manifest, text) else {
            return;
        };
        self.list = list;
        if self.manifest == Manifest::Package {
            self.runner = scripts::declared_runner(text).or(self.lock_file).unwrap_or(Runner::Npm);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// What to type to run script `ix`.
    pub fn command(&self, ix: usize) -> Option<String> {
        self.list.get(ix).map(|script| self.runner.command(&script.name))
    }
}

/// The longest tooltip text of a script before it is cut.
const ABOUT_MAX: usize = 140;

/// What a script's button says on hover: the command typed, and what the script does.
fn tip(runner: Runner, script: &Script) -> String {
    let command = runner.command(&script.name);
    let mut lines = script.about.lines().map(str::trim).filter(|line| !line.is_empty());
    let Some(first) = lines.next() else {
        return command;
    };
    let more = lines.next().is_some();
    let mut about: String = first.chars().take(ABOUT_MAX).collect();
    if more || about.len() < first.len() {
        about.push('…');
    }
    format!("{command}  ·  {about}")
}

/// The row of Run buttons; `on_run` gets the index of the clicked script.
pub fn bar(doc: &ManifestScripts, on_run: impl Fn(usize, &mut Window, &mut App) + Clone + 'static) -> impl IntoElement {
    let runner = doc.runner;
    let button = |(ix, script): (usize, &Script)| {
        let tip = SharedString::from(tip(runner, script));
        let on_run = on_run.clone();
        ui::clickable(ui::eid("script-run", ix))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .h(px(22.))
            .px(px(8.))
            .rounded(theme::radius_row())
            .cursor_pointer()
            .text_size(theme::font_small())
            .text_color(theme::text_soft())
            .hover(|s| s.bg(theme::raised()).text_color(theme::text()))
            .child(ui::glyph(assets::ICON_PLAY, px(11.), theme::green_text()))
            .child(SharedString::from(script.name.clone()))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .on_click(move |_, window, cx| on_run(ix, window, cx))
    };
    div()
        .h(px(32.))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .pl(px(12.))
        .border_b_1()
        .border_color(theme::border())
        .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(runner.program()))
        .child(
            div()
                .id("script-buttons")
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .gap(px(2.))
                .pr(px(10.))
                .overflow_x_scroll()
                .track_scroll(&doc.scroll)
                .children(doc.list.iter().enumerate().map(button)),
        )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tandom_core::scripts::{Runner, Script};

    use super::{tip, ManifestScripts};

    fn script(name: &str, about: &str) -> Script {
        Script { name: name.into(), about: about.into() }
    }

    #[test]
    fn the_tip_is_the_command_and_the_first_line_of_what_it_does() {
        assert_eq!(tip(Runner::Npm, &script("dev", "vite")), "npm run dev  ·  vite");
        assert_eq!(tip(Runner::Composer, &script("dev", "php artisan serve\nnpm run dev")), "composer run-script dev  ·  php artisan serve…");
        assert_eq!(tip(Runner::Pnpm, &script("noop", " ")), "pnpm run noop");
        let long = tip(Runner::Npm, &script("x", &"é".repeat(400)));
        assert!(long.ends_with('…') && long.chars().count() < 170, "{long}");
    }

    #[test]
    fn the_runner_follows_the_text_and_half_typed_text_keeps_the_scripts() {
        let mut doc = ManifestScripts::of(Path::new("/nowhere/at/all/package.json")).unwrap();
        assert!(doc.is_empty());
        doc.set_text(r#"{"scripts": {"dev": "vite", "build": "vite build"}}"#);
        assert_eq!(doc.command(1).as_deref(), Some("npm run build"));
        doc.set_text(r#"{"packageManager": "pnpm@9.0.0", "scripts": {"dev": "vite""#);
        assert_eq!(doc.command(0).as_deref(), Some("npm run dev"));
        doc.set_text(r#"{"packageManager": "pnpm@9.0.0", "scripts": {"dev": "vite"}}"#);
        assert_eq!(doc.command(0).as_deref(), Some("pnpm run dev"));
        assert_eq!(doc.command(1), None);
        assert!(ManifestScripts::of(Path::new("/x/tsconfig.json")).is_none());
        let composer = ManifestScripts::of(Path::new("/x/composer.json")).unwrap();
        assert_eq!(composer.runner, Runner::Composer);
    }
}
