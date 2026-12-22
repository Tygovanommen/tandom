//! Settings → Extensions: the catalog of add-ons for the browser tabs (`tandom_core::extensions`),
//! as a list to search with an Install button per row, the installed ones on a tab of their own,
//! and a page per extension with what it does and how to turn it off or remove it.

#![cfg(target_os = "macos")]

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{FocusableExt as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::extensions::{Extension, Installed, CATALOG};

use crate::theme::px;
use crate::{assets, extensions, theme, ui};

pub struct ExtensionsPage {
    installed_only: bool,
    search: Entity<InputState>,
    /// The extension whose own page is shown, instead of the list.
    open: Option<&'static Extension>,
    _search: Subscription,
}

fn small(text: impl Into<SharedString>) -> Div {
    div().text_size(theme::font_small()).text_color(theme::muted()).child(text.into())
}

fn id(what: &str, extension: &Extension) -> SharedString {
    format!("extension-{what}-{}", extension.id).into()
}

impl ExtensionsPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search extensions"));
        let changed = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                cx.notify();
            }
        });
        ExtensionsPage { installed_only: false, search, open: None, _search: changed }
    }

    /// Install, Update or the on/off switch, whichever applies.
    fn control(&self, extension: &'static Extension, installed: Option<&Installed>, cx: &mut Context<Self>) -> AnyElement {
        let accent = theme::active_accent(cx).color();
        if !extensions::supported() {
            return small("Needs macOS 15.4").flex_none().into_any_element();
        }
        if extensions::busy(extension, cx) {
            let label = if installed.is_some() { "Updating…" } else { "Installing…" };
            return ui::busy_button(id("install", extension), label, ui::ButtonKind::Secondary).into_any_element();
        }
        let install = |label: &'static str, kind| {
            ui::button(id("install", extension), label, kind, false).on_click(move |_, _, cx| {
                // not a click on the row under it too
                cx.stop_propagation();
                extensions::install(extension, cx);
            })
        };
        let Some(installed) = installed else {
            return install("Install", ui::ButtonKind::Primary(accent)).into_any_element();
        };
        let on = installed.enabled;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .when(installed.version != extension.version, |row| row.child(install("Update", ui::ButtonKind::Secondary)))
            .child(ui::toggle(id("on", extension), on, accent).on_click(move |_, _, cx| {
                cx.stop_propagation();
                extensions::set_enabled(extension, !on, cx);
            }))
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> Div {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let all: Vec<(&'static Extension, Option<Installed>)> = CATALOG.iter().map(|extension| (extension, extension.installed())).collect();
        let count = all.iter().filter(|(_, installed)| installed.is_some()).count();
        let tab = |tab_id: &'static str, label: String, installed_only: bool, cx: &mut Context<Self>| {
            let selected = self.installed_only == installed_only;
            ui::fade(tab_id, if selected { theme::raised() } else { theme::raised().opacity(0.) }, theme::raised())
                .flex()
                .flex_none()
                .items_center()
                .h(px(26.))
                .px(px(10.))
                .rounded(theme::radius())
                .cursor_pointer()
                .text_color(if selected { theme::text() } else { theme::muted() })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.installed_only = installed_only;
                    cx.notify();
                }))
        };
        let installed_label = if count > 0 { format!("Installed ({count})") } else { "Installed".to_string() };
        let bar = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(tab("extensions-marketplace", "Marketplace".into(), false, cx))
            .child(tab("extensions-installed", installed_label, true, cx))
            .child(div().flex_1())
            .child(
                div().w(px(220.)).child(
                    Input::new(&self.search)
                        .id("extensions-search")
                        .small()
                        .text_size(theme::font_size())
                        .focus_ring(false)
                        .prefix(ui::glyph(assets::ICON_SEARCH, px(12.), theme::muted())),
                ),
            );
        let rows: Vec<AnyElement> = all
            .iter()
            .filter(|(extension, installed)| (!self.installed_only || installed.is_some()) && extension.matches(&query))
            .map(|(extension, installed)| self.render_row(extension, installed.as_ref(), cx))
            .collect();
        let empty = match (rows.is_empty(), query.is_empty()) {
            (false, _) => None,
            (true, false) => Some("No extension matches that."),
            (true, true) => Some("Nothing installed yet. The Marketplace tab has what you can add."),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(bar)
            .children(empty.map(|text| small(text).py(px(28.)).text_center()))
            .children(rows)
    }

    fn render_row(&self, extension: &'static Extension, installed: Option<&Installed>, cx: &mut Context<Self>) -> AnyElement {
        let off = installed.is_some_and(|installed| !installed.enabled);
        ui::fade(id("row", extension), theme::hover(), theme::raised())
            .flex()
            .items_center()
            .gap(px(14.))
            .p(px(14.))
            .rounded(theme::radius_panel())
            .border_1()
            .border_color(theme::border())
            .cursor_pointer()
            .child(img(extension.icon).size(px(40.)).flex_none().when(off, |icon| icon.opacity(0.4)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(extension.name))
                            .child(small(extension.vendor)),
                    )
                    .child(small(extension.summary))
                    .children(extensions::error(extension, cx).map(ui::error_text)),
            )
            .child(self.control(extension, installed, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open = Some(extension);
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_extension(&self, extension: &'static Extension, cx: &mut Context<Self>) -> Div {
        let installed = extension.installed();
        let version = installed.as_ref().map_or(extension.version, |installed| &installed.version);
        let facts = match &installed {
            Some(installed) if !installed.enabled => format!("{} · {version} · Turned off", extension.vendor),
            Some(_) => format!("{} · {version} · Installed", extension.vendor),
            None => format!("{} · {version} · {} MB", extension.vendor, extension.megabytes),
        };
        let link = |name: &str, label: &'static str, url: &'static str| ui::button(id(name, extension), label, ui::ButtonKind::Secondary, false).on_click(move |_, _, cx| cx.open_url(url));
        let paragraphs = |texts: &'static [&'static str]| texts.iter().map(|text| div().child(*text));
        let removable = installed.is_some() && !extensions::busy(extension, cx);
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(
                div().flex().child(
                    ui::fade_row("extensions-back", theme::raised())
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(26.))
                        .px(px(8.))
                        .ml(px(-8.))
                        .rounded(theme::radius())
                        .cursor_pointer()
                        .text_color(theme::muted())
                        .child(ui::glyph(assets::ICON_ARROW_LEFT, px(13.), theme::muted()))
                        .child("All extensions")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open = None;
                            cx.notify();
                        })),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(img(extension.icon).size(px(56.)).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(17.)).line_height(px(22.)).font_weight(FontWeight::SEMIBOLD).child(extension.name))
                            .child(small(facts)),
                    )
                    .child(self.control(extension, installed.as_ref(), cx)),
            )
            .children(extensions::error(extension, cx).map(ui::error_text))
            .child(div().flex().flex_col().gap(px(8.)).children(paragraphs(extension.about)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(14.))
                    .rounded(theme::radius_panel())
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::hover())
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Good to know"))
                    .children(paragraphs(extension.good_to_know).map(|text| text.text_size(theme::font_small()).text_color(theme::text_soft()))),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(link("website", "Website", extension.website))
                    .child(link("source", "Source code", extension.source))
                    .child(div().flex_1())
                    .when(removable, |row| {
                        row.child(ui::button(id("remove", extension), "Remove", ui::ButtonKind::Danger, false).on_click(move |_, _, cx| extensions::remove(extension, cx)))
                    }),
            )
    }
}

impl Render for ExtensionsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.open {
            Some(extension) => self.render_extension(extension, cx),
            None => self.render_list(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::AssetSource as _;
    use tandom_core::extensions::CATALOG;

    use crate::assets;

    #[test]
    fn every_extension_has_its_icon() {
        for extension in CATALOG {
            assert!(assets::AppAssets.load(extension.icon).unwrap().is_some(), "{}", extension.icon);
        }
    }
}
