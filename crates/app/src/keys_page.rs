//! Settings → Keyboard shortcuts: every command of `keys.rs` with its keys, a search field that finds them
//! by name or by key, and a way to press other ones. A key that is in use, or that text fields need, is asked
//! about before it moves.

use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::keys::{self, Command, Overrides, COMMANDS};
use crate::settings_dialog::{hint, titled};
use crate::theme::px;
use crate::{assets, theme, ui};

/// Within this time two taps of Shift are double Shift, and a key that is still held down after it was
/// recorded does nothing.
const PAUSE: Duration = Duration::from_secs(1);

pub enum KeysPageEvent {
    /// The user's keys changed: use and save them.
    Changed(Overrides),
}

/// A row that is being changed.
struct Editing {
    id: &'static str,
    step: Step,
}

enum Step {
    /// The next key press is the new shortcut. `error`: why the last one is not.
    Press { error: Option<SharedString> },
    /// These keys mean something already: `text` says what, the button `yes` goes on.
    Confirm { keys: Vec<String>, text: SharedString, yes: &'static str },
}

pub struct KeysPage {
    overrides: Overrides,
    search: Entity<InputState>,
    /// What is typed in the search field of the whole dialog, in lower case.
    outer: String,
    editing: Option<Editing>,
    /// The modifier that was tapped, for a double tap.
    tapped: Option<(String, Instant)>,
    /// The key just recorded, while its repeats may still come in.
    recorded: Option<(Keystroke, Instant)>,
    /// Has the keyboard while keys are recorded, so that no text field or web page gets them.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<KeysPageEvent> for KeysPage {}

impl KeysPage {
    pub fn new(overrides: Overrides, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a command or a key"));
        let page = cx.weak_entity();
        // Before any binding, so that a key that is in use can be pressed as well.
        let keys = cx.intercept_keystrokes(move |event, _, cx| {
            if page.update(cx, |page, cx| page.pressed(&event.keystroke, cx)).unwrap_or(false) {
                cx.stop_propagation();
            }
        });
        let typed = cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.stop(cx);
                cx.notify();
            }
        });
        KeysPage {
            overrides,
            search,
            outer: String::new(),
            editing: None,
            tapped: None,
            recorded: None,
            focus: cx.focus_handle(),
            _subscriptions: vec![keys, typed],
        }
    }

    /// The search text of the dialog: the page shows what it finds.
    pub fn set_outer(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.outer != query {
            self.outer = query.to_string();
            cx.notify();
        }
    }

    /// Ends recording, for when the page is left.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.tapped = None;
        if self.editing.take().is_some() {
            cx.notify();
        }
    }

    fn record(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.tapped = None;
        self.editing = Some(Editing { id, step: Step::Press { error: None } });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// A key press anywhere in the app; gives whether it was for this page.
    fn pressed(&mut self, stroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        if let Some((recorded, at)) = &mut self.recorded {
            if recorded == stroke && at.elapsed() < PAUSE {
                *at = Instant::now();
                return true;
            }
            self.recorded = None;
        }
        let Some(Editing { id, step: Step::Press { .. } }) = self.editing else {
            return false;
        };
        let keys = if stroke.is_modifier_key() {
            let twice = self.tapped.take().is_some_and(|(key, at)| key == stroke.key && at.elapsed() < PAUSE);
            if !twice {
                self.tapped = Some((stroke.key.clone(), Instant::now()));
                return true;
            }
            format!("{0} {0}", stroke.key)
        } else {
            self.tapped = None;
            if stroke.key == "escape" && !stroke.modifiers.modified() {
                self.stop(cx);
                return true;
            }
            keys::written(stroke)
        };
        self.recorded = Some((stroke.clone(), Instant::now()));
        self.propose(id, keys, cx);
        true
    }

    /// Uses `keys` for command `id`, or says why not, or asks.
    fn propose(&mut self, id: &'static str, keys: String, cx: &mut Context<Self>) {
        let Some(command) = COMMANDS.iter().find(|command| command.id == id) else { return };
        cx.notify();
        if let Err(error) = keys::check(command.scope, &keys) {
            let error = format!("{}: {error}", keys::shown(&keys)).into();
            self.editing = Some(Editing { id, step: Step::Press { error: Some(error) } });
            return;
        }
        let list = vec![keys.clone()];
        let clashes = keys::clashes(&self.overrides, id, &list);
        let mut text: Vec<String> = clashes.iter().map(|other| format!("{} is already “{}”.", keys::shown(&keys), other.name)).collect();
        text.extend(keys::warning(id, &keys, cx));
        if text.is_empty() {
            self.apply(id, list, cx);
        } else {
            let yes = if clashes.is_empty() { "Use anyway" } else { "Move it here" };
            self.editing = Some(Editing { id, step: Step::Confirm { keys: list, text: text.join(" ").into(), yes } });
        }
    }

    fn apply(&mut self, id: &str, list: Vec<String>, cx: &mut Context<Self>) {
        self.stop(cx);
        keys::assign(&mut self.overrides, id, list);
        cx.emit(KeysPageEvent::Changed(self.overrides.clone()));
        cx.notify();
    }

    /// The defaults of `id` again; asks when another command has one of them now.
    fn reset(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let list = keys::defaults(id);
        let clashes = keys::clashes(&self.overrides, id, &list);
        if clashes.is_empty() {
            self.apply(id, list, cx);
            return;
        }
        let names = clashes.iter().map(|other| format!("“{}”", other.name)).collect::<Vec<_>>().join(" and ");
        let text = format!("{} is now {names}.", list.iter().map(|key| keys::shown(key)).collect::<Vec<_>>().join(", ")).into();
        self.editing = Some(Editing { id, step: Step::Confirm { keys: list, text, yes: "Take it back" } });
        cx.notify();
    }

    fn reset_all(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
        self.overrides.clear();
        cx.emit(KeysPageEvent::Changed(self.overrides.clone()));
        cx.notify();
    }

    fn chip(text: impl Into<SharedString>) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(24.))
            .px(px(8.))
            .rounded(theme::radius_row())
            .bg(theme::input_bg())
            .border_1()
            .border_color(theme::border_input())
            .child(text.into())
    }

    fn render_row(&self, command: &'static Command, own: &[String], cx: &mut Context<Self>) -> AnyElement {
        let id = command.id;
        let element = |what: &str| SharedString::from(format!("keys-{what}-{id}"));
        let step = self.editing.as_ref().filter(|editing| editing.id == id).map(|editing| &editing.step);
        let changed = keys::defaults(id) != own;
        let mut under: Vec<Div> = Vec::new();
        let control = div().flex().flex_none().items_center().gap(px(6.));
        let control = match step {
            Some(Step::Press { error }) => {
                under.extend(error.clone().map(ui::error_text));
                control
                    .child(Self::chip("Press the keys…").id(element("press")).test_support().track_focus(&self.focus).border_color(theme::active_accent(cx).color()))
                    .when(!own.is_empty(), |row| {
                        row.child(ui::small_button(element("remove"), "No shortcut").on_click(cx.listener(move |this, _, _, cx| this.apply(id, Vec::new(), cx))))
                    })
                    .child(ui::small_button(element("cancel"), "Cancel").on_click(cx.listener(|this, _, _, cx| this.stop(cx))))
            }
            Some(Step::Confirm { keys, text, yes }) => {
                under.push(hint(text.clone(), theme::text_soft()));
                let keys = keys.clone();
                control
                    .child(ui::small_button(element("cancel"), "Cancel").on_click(cx.listener(|this, _, _, cx| this.stop(cx))))
                    .child(ui::small_button(element("confirm"), *yes).on_click(cx.listener(move |this, _, _, cx| this.apply(id, keys.clone(), cx))))
            }
            None => {
                if changed {
                    under.extend(keys::notes(&self.overrides, id, own).into_iter().map(|note| hint(note, theme::muted())));
                }
                control
                    .when(own.is_empty(), |row| row.child(div().text_color(theme::muted()).child("None")))
                    .children(own.iter().map(|key| Self::chip(keys::shown(key))))
                    .when(changed, |row| {
                        row.child(
                            ui::small_button(element("reset"), "Reset")
                                .aria_label(format!("Reset the shortcut of {}", command.name))
                                .on_click(cx.listener(move |this, _, _, cx| this.reset(id, cx))),
                        )
                    })
                    .child(
                        ui::small_button(element("change"), "Change")
                            .aria_label(format!("Change the shortcut of {}", command.name))
                            .on_click(cx.listener(move |this, _, window, cx| this.record(id, window, cx))),
                    )
            }
        };
        row(command.name, under, control)
    }
}

/// A command on the left with lines under it, its keys on the right.
fn row(name: &'static str, under: Vec<Div>, control: Div) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .min_h(px(42.))
        .px(px(14.))
        .py(px(7.))
        .child(div().flex_1().min_w_0().flex().flex_col().gap(px(2.)).child(name).children(under))
        .child(control)
        .into_any_element()
}

/// Whether the (lower-case) search text finds a command: by its name, its group or a key, as shown
/// ("⌘k") or as typed out ("cmd k", "cmd+k").
fn finds(query: &str, name: &str, group: &str, own: &[String]) -> bool {
    let has = |text: &str| text.to_lowercase().contains(query);
    let spelled = query.replace([' ', '+'], "-");
    has(name) || has(group) || own.iter().any(|key| has(&keys::shown(key)) || (spelled.len() > 1 && key.contains(&spelled)))
}

/// Whether the search field of the dialog finds this page by one of its commands.
pub fn matches(query: &str) -> bool {
    COMMANDS.iter().any(|command| command.name.to_lowercase().contains(query))
}

impl Render for KeysPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let own = self.search.read(cx).value().trim().to_lowercase();
        let query = if own.is_empty() && matches(&self.outer) { self.outer.clone() } else { own };
        let all = keys::effective(&self.overrides);
        let mut cards: Vec<(&'static str, Vec<AnyElement>)> = Vec::new();
        for (command, keys) in COMMANDS.iter().zip(&all) {
            let open = self.editing.as_ref().is_some_and(|editing| editing.id == command.id);
            if !open && !query.is_empty() && !finds(&query, command.name, command.group, keys) {
                continue;
            }
            let row = self.render_row(command, keys, cx);
            match cards.last_mut() {
                Some((group, rows)) if *group == command.group => rows.push(row),
                _ => cards.push((command.group, vec![row])),
            }
        }
        let fixed: Vec<AnyElement> = keys::FIXED
            .iter()
            .filter(|(key, name)| query.is_empty() || finds(&query, name, "", &[key.to_string()]))
            .map(|(key, name)| row(name, Vec::new(), div().flex_none().child(Self::chip(keys::shown(key)))))
            .collect();
        if !fixed.is_empty() {
            cards.push(("Can not be changed", fixed));
        }
        let nothing = cards.is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search)
                                .prefix(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted()))
                                .h(px(30.))
                                .text_size(theme::font_size())
                                .bg(theme::input_bg())
                                .id("keys-search")
                                .aria_label("Find a command or a key"),
                        ),
                    )
                    .when(!self.overrides.is_empty(), |row| {
                        row.child(ui::button("keys-reset-all", "Reset all", ui::ButtonKind::Secondary, false).on_click(cx.listener(|_, _, window, cx| {
                            let page = cx.weak_entity();
                            ui::confirm("Reset all shortcuts?", "Every command gets its default keys again.", "keys-reset-all-cancel")
                                .action("keys-reset-all-confirm", "Reset all", ui::ButtonKind::Danger, move |_, cx| {
                                    page.update(cx, |page, cx| page.reset_all(cx)).ok();
                                })
                                .open(window, cx);
                        })))
                    }),
            )
            .children(cards.into_iter().map(|(group, rows)| titled(group, rows)))
            .when(nothing, |page| page.child(div().text_color(theme::muted()).child("No command or key like that.")))
    }
}

#[cfg(test)]
mod tests {
    use super::{finds, matches};
    use crate::keys;

    #[test]
    fn commands_are_found_by_name_and_key() {
        let own = vec!["cmd-shift-k".to_string()];
        for query in ["push", "git", "cmd shift k", "cmd+shift+k"] {
            assert!(finds(query, "Push", "Git", &own), "{query}");
        }
        assert!(finds(&keys::shown("cmd-shift-k").to_lowercase(), "Push", "Git", &own));
        assert!(!finds("save", "Push", "Git", &own));
        assert!(matches("developer") && !matches("bitbucket"));
    }
}
