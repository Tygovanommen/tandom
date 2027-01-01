//! Settings → Helpers: the user's own Claude Code subagents (`tandom_core::helpers`), each with when it is
//! asked and a switch for the open workspace, examples to start from, and a form to make or change one.

use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::Writer;
use tandom_core::helpers::{self, Draft, Example, Helper, HelperSettings, When};

use crate::settings_dialog::{hint, picker, setting_row, titled};
use crate::theme::px;
use crate::{assets, theme, ui};

pub enum HelpersPageEvent {
    /// When a helper is asked, or where it is on, changed: save it.
    Changed(HelperSettings),
}

/// What a helper can think with; `None`: the model of the conversation.
const MODELS: [(Option<&str>, &str); 4] = [(None, "As the conversation"), (Some("opus"), "Opus"), (Some("sonnet"), "Sonnet"), (Some("haiku"), "Haiku")];

/// The form, while a helper is made or changed.
struct Form {
    /// The one that is changed; `None` makes a new one.
    helper: Option<Helper>,
    model: Option<String>,
    look_only: bool,
    when: When,
    /// Claude is writing it.
    writing: bool,
    /// Why it could not.
    unwritten: Option<SharedString>,
    /// Delete was clicked once.
    deleting: bool,
}

pub struct HelpersPage {
    settings: HelperSettings,
    /// The open workspace: its key in the settings, and its name.
    workspace: Option<(String, String)>,
    /// `None` until they are read.
    helpers: Option<Vec<Helper>>,
    form: Option<Form>,
    error: Option<SharedString>,
    name: Entity<InputState>,
    wish: Entity<InputState>,
    description: Entity<InputState>,
    instructions: Entity<TextareaState>,
    /// The writing that runs; gone when the form closes.
    _writing: Task<()>,
}

impl EventEmitter<HelpersPageEvent> for HelpersPage {}

fn id(what: &str, name: &str) -> SharedString {
    format!("helper-{what}-{name}").into()
}

/// "All helpers": back from a form to the list.
pub(crate) fn back_link(id: &'static str, label: &'static str) -> ui::Fade {
    ui::fade_row(id, theme::raised())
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
        .child(label)
}

/// A field of a form, with its name above it and a line about it below.
pub(crate) fn form_field(label: &'static str, about: &'static str, input: impl IntoElement) -> Div {
    div().flex().flex_col().gap(px(6.)).child(ui::field_label(label)).child(input).when(!about.is_empty(), |field| field.child(hint(about, theme::muted())))
}

pub(crate) fn form_input(state: &Entity<InputState>, id: &'static str, label: &'static str) -> Input {
    Input::new(state).bg(theme::input_bg()).id(id).aria_label(label).h(px(30.)).text_size(theme::font_size())
}

pub(crate) fn form_area(state: &Entity<TextareaState>) -> Textarea {
    Textarea::new(state).aria_label("Instructions").bg(theme::input_bg()).text_size(theme::font_size())
}

fn when_picker(element: SharedString, name: &str, now: When, page: Entity<HelpersPage>, pick: impl Fn(&mut HelpersPage, When, &mut Context<HelpersPage>) + Clone + 'static) -> impl IntoElement {
    picker(element, &format!("When to ask {name}"), now.label().to_string()).dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
        When::ALL.into_iter().fold(menu, |menu, when| {
            let pick = pick.clone();
            menu.item(PopupMenuItem::new(when.label()).checked(when == now).on_click(window.listener_for(&page, move |this, _, _, cx| pick(this, when, cx))))
        })
    })
}

impl HelpersPage {
    pub fn new(settings: HelperSettings, workspace: Option<(String, String)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field = |placeholder: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let (name, wish) = (field("copy-editor"), field("Checks that all texts are short and friendly, in Dutch and English"));
        let description = field("Checks texts for length and tone. Use it when texts changed.");
        let instructions = cx.new(|cx| TextareaState::new(window, cx).placeholder("What it does step by step, what it must not do, and what it reports.").auto_grow(8, 18));
        HelpersPage { settings, workspace, helpers: None, form: None, error: None, name, wish, description, instructions, _writing: Task::ready(()) }
    }

    /// The page is shown: reads the helpers again, as their files can change outside Tandom.
    pub fn shown(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let helpers = cx.background_spawn(async move { helpers::list(&helpers::dir()) }).await;
            this.update(cx, |this, cx| {
                this.helpers = Some(helpers);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn change(&mut self, edit: impl FnOnce(&mut HelperSettings), cx: &mut Context<Self>) {
        edit(&mut self.settings);
        cx.emit(HelpersPageEvent::Changed(self.settings.clone()));
        cx.notify();
    }

    fn open_form(&mut self, helper: Option<Helper>, window: &mut Window, cx: &mut Context<Self>) {
        let draft = helper.as_ref().map(|helper| helper.draft.clone()).unwrap_or_default();
        self.fill(&draft, window, cx);
        for input in [&self.name, &self.wish] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        let when = helper.as_ref().map(|helper| self.settings.when(&helper.name)).unwrap_or_default();
        self.form = Some(Form { helper, model: draft.model, look_only: draft.look_only, when, writing: false, unwritten: None, deleting: false });
        self.error = None;
        cx.notify();
    }

    fn close_form(&mut self, cx: &mut Context<Self>) {
        self.form = None;
        self.error = None;
        self._writing = Task::ready(());
        cx.notify();
    }

    fn fill(&self, draft: &Draft, window: &mut Window, cx: &mut Context<Self>) {
        self.description.update(cx, |input, cx| input.set_value(draft.description.clone(), window, cx));
        self.instructions.update(cx, |input, cx| input.set_value(draft.instructions.clone(), window, cx));
    }

    /// Does `work` on the files off the UI thread, then `done` with what it gave, and reads them again.
    fn with_files<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { work() }).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(value) => {
                        done(this, value, cx);
                        this.shown(cx);
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn add_example(&mut self, example: &'static Example, cx: &mut Context<Self>) {
        self.with_files(move || helpers::create(&helpers::dir(), example.name, &example.draft()), |_, _, _| {}, cx);
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.form else {
            return;
        };
        let draft = Draft {
            description: self.description.read(cx).value().trim().to_string(),
            instructions: self.instructions.read(cx).value().to_string(),
            model: form.model.clone(),
            look_only: form.look_only,
        };
        let (helper, when) = (form.helper.clone(), form.when);
        let name = self.name.read(cx).value().to_string();
        self.with_files(
            move || match helper {
                Some(helper) => helpers::save(&helper, &draft).map(|()| helper.name),
                None => helpers::create(&helpers::dir(), &name, &draft),
            },
            move |this, name, cx| {
                this.close_form(cx);
                if this.settings.when(&name) != when {
                    this.change(|s| _ = s.when.insert(name, when), cx);
                }
            },
            cx,
        );
    }

    fn delete(&mut self, helper: Helper, cx: &mut Context<Self>) {
        let name = helper.name.clone();
        self.with_files(
            move || helpers::delete(&helper.file),
            move |this, (), cx| {
                this.close_form(cx);
                this.change(|s| s.forget(&name), cx);
            },
            cx,
        );
    }

    /// Lets Claude fill in the form from the wish.
    fn write(&mut self, claude: Writer, window: &mut Window, cx: &mut Context<Self>) {
        let wish = self.wish.read(cx).value().trim().to_string();
        let Some(form) = self.form.as_mut().filter(|form| !form.writing && !wish.is_empty()) else {
            return;
        };
        form.writing = true;
        form.unwritten = None;
        cx.notify();
        self._writing = cx.spawn_in(window, async move |this, cx| {
            let written = cx.background_spawn(async move { helpers::write_from(&wish, &claude) }).await;
            this.update_in(cx, |this, window, cx| {
                let Some(form) = &mut this.form else {
                    return;
                };
                form.writing = false;
                match written {
                    Ok((name, draft)) => {
                        form.look_only = draft.look_only;
                        this.fill(&draft, window, cx);
                        this.name.update(cx, |input, cx| input.set_value(name, window, cx));
                    }
                    Err(error) => form.unwritten = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        });
    }

    /// The page. Settings draws it, as it knows which Claude writes: `claude`.
    pub fn view(&mut self, claude: Writer, cx: &mut Context<Self>) -> Vec<Div> {
        let error = self.error.clone().map(|error| div().child(ui::error_text(error)));
        let mut parts = match &self.form {
            Some(form) => vec![self.render_form(form, claude, cx)],
            None => self.render_list(cx),
        };
        parts.extend(error);
        parts
    }

    fn render_list(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let Some(helpers) = &self.helpers else {
            return vec![div().child(ui::loading("Reading your helpers…"))];
        };
        let rows = helpers.iter().map(|helper| self.render_row(helper, cx)).collect();
        let about = match &self.workspace {
            _ if helpers.is_empty() => "None yet. Make your own, or start with an example below.".to_string(),
            Some((_, name)) => format!("The switch turns a helper on or off for {name} only. Changes count for new sessions."),
            None => "Open a workspace to turn helpers on or off there. Changes count for new sessions.".to_string(),
        };
        let add = ui::button_with_icon("helper-new", assets::ICON_PLUS, "New helper", ui::ButtonKind::Secondary)
            .on_click(cx.listener(|this, _, window, cx| this.open_form(None, window, cx)));
        let examples: Vec<AnyElement> = helpers::EXAMPLES
            .iter()
            .filter(|example| !helpers.iter().any(|helper| helper.name == example.name))
            .map(|example| {
                let add = ui::button(id("add", example.name), "Add", ui::ButtonKind::Secondary, false)
                    .aria_label(format!("Add {}", example.name))
                    .on_click(cx.listener(move |this, _, _, cx| this.add_example(example, cx)));
                setting_row(example.name, example.about, add)
            })
            .collect();
        let mut parts = vec![titled("Your helpers", rows).child(hint(about, theme::muted())).child(div().flex().child(add))];
        if !examples.is_empty() {
            parts.push(titled("Examples", examples));
        }
        parts
    }

    fn render_row(&self, helper: &Helper, cx: &mut Context<Self>) -> AnyElement {
        let name = helper.name.clone();
        let on = self.workspace.as_ref().is_none_or(|(key, _)| self.settings.off.is_on(&name, key));
        let when = when_picker(id("when", &name), &name, self.settings.when(&name), cx.entity(), {
            let name = name.clone();
            move |this, when, cx| this.change(|s| _ = s.when.insert(name.clone(), when), cx)
        });
        let switch = self.workspace.clone().map(|(key, workspace)| {
            let name = name.clone();
            ui::toggle(id("on", &name), on).aria_label(format!("Use {name} in {workspace}")).on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.change(|s| s.off.set_on(&name, &key, !on), cx);
            }))
        });
        let open = helper.clone();
        ui::fade_row(id("row", &name), theme::hover())
            .aria_label(format!("Change {name}"))
            .flex()
            .items_center()
            .gap(px(12.))
            .min_h(px(56.))
            .px(px(14.))
            .py(px(8.))
            .rounded(theme::radius_panel())
            .cursor_pointer()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(!on, |text| text.opacity(0.5))
                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name.clone()))
                    .child(hint(helper.draft.description.clone(), theme::muted()).truncate()),
            )
            // a click on the choice is not one on the row
            .child(div().id(id("when-place", &name)).flex_none().on_click(|_, _, cx| cx.stop_propagation()).child(when))
            .children(switch)
            .on_click(cx.listener(move |this, _, window, cx| this.open_form(Some(open.clone()), window, cx)))
            .into_any_element()
    }

    fn render_form(&self, form: &Form, claude: Writer, cx: &mut Context<Self>) -> Div {
        let page = cx.entity();
        let model_now = form.model.clone();
        let label = MODELS.iter().find(|(id, _)| *id == form.model.as_deref()).map_or_else(|| form.model.clone().unwrap_or_default(), |(_, label)| label.to_string());
        let model = picker("helper-model", "Model", label).dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
            MODELS.into_iter().fold(menu, |menu, (id, label)| {
                menu.item(PopupMenuItem::new(label).checked(model_now.as_deref() == id).on_click(window.listener_for(&page, move |this: &mut HelpersPage, _, _, cx| {
                    if let Some(form) = &mut this.form {
                        form.model = id.map(String::from);
                    }
                    cx.notify();
                })))
            })
        });
        let when = when_picker("helper-when".into(), "it", form.when, cx.entity(), |this, when, cx| {
            if let Some(form) = &mut this.form {
                form.when = when;
            }
            cx.notify();
        });
        let look_only = ui::toggle("helper-look-only", form.look_only).aria_label("Only look").on_click(cx.listener(|this, _, _, cx| {
            if let Some(form) = &mut this.form {
                form.look_only = !form.look_only;
            }
            cx.notify();
        }));
        let own_tools = form.helper.as_ref().is_some_and(|helper| helper.own_tools);
        let mut choices = vec![
            setting_row("When to ask it", "You can always call it with @ in your message.", when),
            setting_row("Model", "A smaller one is faster and uses less of your limit.", model),
        ];
        choices.push(if own_tools {
            setting_row("Only look", "Its file lists the tools it gets.", div())
        } else {
            setting_row("Only look", "It gets no tools to edit files. It can still run commands, as far as the session may.", look_only)
        });
        let title = form.helper.as_ref().map_or_else(|| "New helper".to_string(), |helper| helper.name.clone());
        let delete = form.helper.clone().map(|helper| {
            let sure = form.deleting;
            ui::button("helper-delete", if sure { "Delete for good" } else { "Delete" }, if sure { ui::ButtonKind::Danger } else { ui::ButtonKind::Secondary }, false).on_click(cx.listener(
                move |this, _, _, cx| {
                    if sure {
                        this.delete(helper.clone(), cx);
                    } else if let Some(form) = &mut this.form {
                        form.deleting = true;
                        cx.notify();
                    }
                },
            ))
        });
        let back = back_link("helpers-back", "All helpers").on_click(cx.listener(|this, _, _, cx| this.close_form(cx)));
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(div().flex().child(back))
            .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(title))
            .when(form.helper.is_none(), |page| {
                let write = ui::job_button("helper-write", if form.writing { "Writing…" } else { "Write it" }, ui::ButtonKind::Secondary, false, form.writing)
                    .on_click(cx.listener(move |this, _, window, cx| this.write(claude.clone(), window, cx)));
                let wish = div().flex().items_center().gap(px(8.)).child(div().flex_1().min_w_0().child(form_input(&self.wish, "helper-wish", "Describe it"))).child(write);
                page.child(form_field("Describe it, and let Claude write it", "Or fill in the rest yourself.", wish).children(form.unwritten.clone().map(ui::error_text)))
                    .child(form_field("Name", "", form_input(&self.name, "helper-name", "Name")))
            })
            .child(form_field("What it is for", "The agent reads this to choose a helper.", form_input(&self.description, "helper-description", "What it is for")))
            .child(form_field("Instructions", "", form_area(&self.instructions)))
            .child(ui::rows_box(choices))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(ui::button("helper-save", if form.helper.is_some() { "Save" } else { "Make helper" }, ui::ButtonKind::Primary(theme::active_accent(cx).color()), false).on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .child(ui::button("helper-cancel", "Cancel", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, _, cx| this.close_form(cx))))
                    .child(div().flex_1())
                    .children(delete),
            )
    }
}
