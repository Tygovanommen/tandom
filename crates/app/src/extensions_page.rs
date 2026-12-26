//! Settings → Extensions on macOS: the catalog of add-ons for the browser tabs (`tandom_core::extensions`)
//! with Jira, whose row and page are in `jira_page.rs`,
//! the installed ones above the ones to add, with an Install button per row, and a page per extension with what it does and how to turn it off or remove it.

#![cfg(target_os = "macos")]

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::FocusableExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::extensions::{Extension, Installed, CATALOG};

use crate::access;
use crate::theme::px;
use crate::{assets, extensions, theme, ui};

pub struct ExtensionsPage {
    search: Entity<InputState>,
    /// The extension whose own page is shown, instead of the list.
    open: Option<&'static Extension>,
    _search: Subscription,
}

fn small(text: impl Into<SharedString>) -> Div {
    div().text_size(theme::font_small()).text_color(theme::muted()).child(access::prose(text))
}

fn id(what: &str, extension: &Extension) -> SharedString {
    format!("extension-{what}-{}", extension.id).into()
}

/// "Good to know", for all of them.
const UPDATES: &[&str] = &["It updates itself. Tandom tries a new version out first and keeps the one you have when the new one doesn't work here."];

impl ExtensionsPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search extensions"));
        let changed = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                cx.notify();
            }
        });
        ExtensionsPage { search, open: None, _search: changed }
    }

    /// Install, Update or the on/off switch, whichever applies.
    fn control(&self, extension: &'static Extension, installed: Option<&Installed>, cx: &mut Context<Self>) -> AnyElement {
        if !extensions::supported() {
            return small("Needs macOS 15.4").flex_none().into_any_element();
        }
        if extensions::busy(extension, cx) {
            let label = if installed.is_some() { "Updating…" } else { "Installing…" };
            return ui::busy_button(id("install", extension), label, ui::ButtonKind::Secondary).into_any_element();
        }
        let Some(installed) = installed else {
            return ui::button(id("install", extension), "Install", ui::ButtonKind::Secondary, false)
                .on_click(move |_, _, cx| {
                    // not a click on the row under it too
                    cx.stop_propagation();
                    extensions::install(extension, cx);
                })
                .into_any_element();
        };
        let on = installed.enabled;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .when(installed.update.is_some(), |row| {
                row.child(ui::button(id("update", extension), "Update", ui::ButtonKind::Secondary, false).on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    extensions::update(extension, cx);
                }))
            })
            .child(ui::toggle(id("on", extension), on).aria_label(format!("Use {}", extension.name)).on_click(move |_, _, cx| {
                cx.stop_propagation();
                extensions::set_enabled(extension, !on, cx);
            }))
            .into_any_element()
    }

    /// The page. Settings draws it, as Jira's row is among the others: `jira` is that row.
    pub fn view(&mut self, jira: AnyElement, jira_installed: bool, cx: &mut Context<Self>) -> Div {
        match self.open {
            Some(extension) => self.render_extension(extension, cx),
            None => self.render_list(jira, jira_installed, cx),
        }
    }

    fn render_list(&self, jira: AnyElement, jira_installed: bool, cx: &mut Context<Self>) -> Div {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let all: Vec<(&'static Extension, Option<Installed>)> = CATALOG.iter().map(|extension| (extension, extension.installed())).collect();
        // a handful needs no search
        let search = (CATALOG.len() > 6).then(|| {
            Input::new(&self.search)
                .bg(theme::input_bg())
                .id("extensions-search").aria_label("Search extensions")
                .text_size(theme::font_size())
                .focus_ring(false)
                .prefix(ui::glyph(assets::ICON_SEARCH, px(12.), theme::muted()))
        });
        let mut jira = "jira atlassian issues".contains(&query).then_some(jira);
        let mut part = |title: &'static str, wanted: bool, cx: &mut Context<Self>| {
            let first = if wanted == jira_installed { jira.take() } else { None };
            let others = all
                .iter()
                .filter(|(extension, installed)| installed.is_some() == wanted && extension.matches(&query))
                .map(|(extension, installed)| self.render_row(extension, installed.as_ref(), cx));
            let rows: Vec<AnyElement> = first.into_iter().chain(others).collect();
            (!rows.is_empty()).then(|| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::text_soft()).child(title))
                    .child(ui::rows_box(rows))
            })
        };
        let parts: Vec<Div> = [part("Installed", true, cx), part("Available", false, cx)].into_iter().flatten().collect();
        let nothing = parts.is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(24.))
            .children(search)
            .when(nothing, |list| list.child(small("No extension matches that.").py(px(28.)).text_center()))
            .children(parts)
    }

    fn render_row(&self, extension: &'static Extension, installed: Option<&Installed>, cx: &mut Context<Self>) -> AnyElement {
        let off = installed.is_some_and(|installed| !installed.enabled);
        ui::fade_row(id("row", extension), theme::hover())
            .aria_label(extension.name)
            .aria_description(extension.vendor)
            .flex()
            .items_center()
            .gap(px(12.))
            .min_h(px(56.))
            .px(px(14.))
            .py(px(8.))
            .rounded(theme::radius_panel())
            .cursor_pointer()
            .child(img(extension.icon).size(px(30.)).flex_none().when(off, |icon| icon.opacity(0.4)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().font_weight(FontWeight::MEDIUM).child(extension.name))
                    .child(small(extension.vendor))
                    .children(extensions::error(extension, cx).map(ui::error_text)),
            )
            .when(installed.is_some() && !extensions::busy(extension, cx), |row| {
                row.child(ui::ghost_button(id("remove", extension), "Remove").on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    extensions::remove(extension, cx);
                }))
            })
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
            Some(Installed { update: Some(update), .. }) => format!("{} · {version} · {update} is used from the next start", extension.vendor),
            Some(_) => format!("{} · {version} · Installed", extension.vendor),
            None => format!("{} · {version} · {} MB", extension.vendor, extension.megabytes),
        };
        let link = |name: &str, label: &'static str, url: &'static str| ui::button(id(name, extension), label, ui::ButtonKind::Secondary, false).on_click(move |_, _, cx| cx.open_url(url));
        let paragraphs = |texts: &'static [&'static str]| texts.iter().map(|text| div().child(access::prose(*text)));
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
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Good to know"))
                    .children(paragraphs(extension.good_to_know).chain(paragraphs(UPDATES)).map(|text| text.text_size(theme::font_small()).text_color(theme::text_soft()))),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(link("website", "Website", extension.website))
                    .children(extension.source.map(|source| link("source", "Source code", source)))
                    .child(div().flex_1())
                    .when(removable, |row| {
                        row.child(ui::button(id("remove", extension), "Remove", ui::ButtonKind::Danger, false).on_click(move |_, _, cx| extensions::remove(extension, cx)))
                    }),
            )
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
