//! Settings → Permissions: what Claude may do without asking, per workspace (`tandom_core::rules`). Most rules
//! come from "Always allow" on a question in the conversation; one can be typed here too.

use std::collections::BTreeMap;
use std::path::Path;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use tandom_core::rules;

use crate::helpers_page::form_input;
use crate::settings_dialog::{hint, titled};
use crate::theme::px;
use crate::{assets, theme, ui};

pub enum PermissionsPageEvent {
    /// A rule was added or removed: save them.
    Changed(BTreeMap<String, Vec<String>>),
}

pub struct PermissionsPage {
    /// Per workspace, by its key in the settings.
    allowed: BTreeMap<String, Vec<String>>,
    /// The open workspace: its key, and its name.
    workspace: Option<(String, String)>,
    rule: Entity<InputState>,
    error: Option<SharedString>,
    _typed: Subscription,
}

impl EventEmitter<PermissionsPageEvent> for PermissionsPage {}

impl PermissionsPage {
    pub fn new(allowed: BTreeMap<String, Vec<String>>, workspace: Option<(String, String)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let rule = cx.new(|cx| InputState::new(window, cx).placeholder("php artisan test:*"));
        let typed = cx.subscribe_in(&rule, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.add(window, cx),
            InputEvent::Change if this.error.take().is_some() => cx.notify(),
            _ => {}
        });
        PermissionsPage { allowed, workspace, rule, error: None, _typed: typed }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.rule.read(cx).value().to_string();
        let Some((key, _)) = self.workspace.clone().filter(|_| !text.trim().is_empty()) else {
            return;
        };
        match rules::typed(&text) {
            Ok(rule) => {
                let kept = self.allowed.entry(key).or_default();
                if !kept.contains(&rule) {
                    kept.push(rule);
                }
                self.rule.update(cx, |input, cx| input.set_value("", window, cx));
                cx.emit(PermissionsPageEvent::Changed(self.allowed.clone()));
            }
            Err(error) => self.error = Some(error.into()),
        }
        cx.notify();
    }

    fn remove(&mut self, key: &str, rule: &str, cx: &mut Context<Self>) {
        if let Some(kept) = self.allowed.get_mut(key) {
            kept.retain(|kept| kept != rule);
        }
        self.allowed.retain(|_, kept| !kept.is_empty());
        cx.emit(PermissionsPageEvent::Changed(self.allowed.clone()));
        cx.notify();
    }

    fn rows(&self, place: usize, key: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let kept = self.allowed.get(key).map(Vec::as_slice).unwrap_or_default();
        kept.iter()
            .enumerate()
            .map(|(ix, rule)| {
                let (key, gone) = (key.to_string(), rule.clone());
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .min_h(px(44.))
                    .px(px(14.))
                    .py(px(6.))
                    .child(div().flex_1().min_w_0().font_family(theme::MONO_FONT).line_clamp(3).child(rule.clone()))
                    .child(
                        ui::icon_button(SharedString::from(format!("permission-remove-{place}-{ix}")), assets::ICON_TRASH, false)
                            .aria_label(format!("Remove {rule}"))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove(&key, &gone, cx))),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// The page, drawn by Settings.
    pub fn view(&mut self, cx: &mut Context<Self>) -> Vec<Div> {
        let mut parts = Vec::new();
        match &self.workspace {
            Some((key, name)) => {
                let rows = self.rows(0, key, cx);
                let about = if rows.is_empty() {
                    "Nothing yet. Click Always allow when Claude asks whether it may do something, or add a rule here."
                } else {
                    "Changes here count for new sessions."
                };
                let add = div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(form_input(&self.rule, "permission-rule", "Rule")))
                    .child(ui::button("permission-add", "Allow", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, window, cx| this.add(window, cx))));
                parts.push(
                    titled(format!("Always allowed in {name}"), rows)
                        .child(hint(about, theme::muted()))
                        .child(add)
                        .children(self.error.clone().map(ui::error_text))
                        .child(hint("End a command with :* to allow it with anything after it. WebFetch(domain:example.com) allows a website.", theme::muted())),
                );
            }
            None => parts.push(div().child(hint("Open a workspace to allow something there.", theme::muted()))),
        }
        let open = self.workspace.as_ref().map(|(key, _)| key.as_str());
        for (ix, key) in self.allowed.keys().filter(|key| Some(key.as_str()) != open).enumerate() {
            let name = Path::new(key).file_name().map_or_else(|| key.clone(), |name| name.to_string_lossy().into_owned());
            parts.push(titled(name, self.rows(ix + 1, key, cx)));
        }
        parts
    }
}
