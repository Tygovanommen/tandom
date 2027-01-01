//! Settings → Skills: the user's own Claude Code skills (`tandom_core::skills`), each with a switch for the
//! open workspace, examples to start from, and a form to make or change one. The sister of `helpers_page.rs`.

use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, Writer};
use tandom_core::helpers::Off;
use tandom_core::skills::{self, SkillDraft, SkillEntry, SkillExample};

use crate::helpers_page::{back_link, form_area, form_field, form_input};
use crate::settings_dialog::{hint, setting_row, titled};
use crate::theme::px;
use crate::{assets, theme, ui};

pub enum SkillsPageEvent {
    /// Where a skill is off changed: save it.
    Changed(Off),
}

/// The form, while a skill is made or changed.
struct Form {
    /// The one that is changed; `None` makes a new one.
    skill: Option<SkillEntry>,
    only_called: bool,
    /// Claude is writing it.
    writing: bool,
    /// Why it could not.
    unwritten: Option<SharedString>,
    /// Delete was clicked once.
    deleting: bool,
}

pub struct SkillsPage {
    off: Off,
    /// The open workspace: its key in the settings, and its name.
    workspace: Option<(String, String)>,
    /// `None` until they are read.
    skills: Option<Vec<SkillEntry>>,
    form: Option<Form>,
    error: Option<SharedString>,
    name: Entity<InputState>,
    wish: Entity<InputState>,
    description: Entity<InputState>,
    instructions: Entity<TextareaState>,
    /// The writing that runs; gone when the form closes.
    _writing: Task<()>,
}

impl EventEmitter<SkillsPageEvent> for SkillsPage {}

fn id(what: &str, name: &str) -> SharedString {
    format!("skill-{what}-{name}").into()
}

impl SkillsPage {
    pub fn new(off: Off, workspace: Option<(String, String)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field = |placeholder: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let (name, wish) = (field("new-endpoint"), field("How we add an API endpoint: route, request, resource and a test"));
        let description = field("Use when an API endpoint is added or changed.");
        let instructions = cx.new(|cx| TextareaState::new(window, cx).placeholder("The steps, what to watch for, and what the result looks like.").auto_grow(8, 18));
        SkillsPage { off, workspace, skills: None, form: None, error: None, name, wish, description, instructions, _writing: Task::ready(()) }
    }

    /// The page is shown: reads the skills again, as their files can change outside Tandom.
    pub fn shown(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let skills = cx.background_spawn(async move { api::list_skills(&api::claude_skills_dir()) }).await;
            this.update(cx, |this, cx| {
                this.skills = Some(skills);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn change(&mut self, edit: impl FnOnce(&mut Off), cx: &mut Context<Self>) {
        edit(&mut self.off);
        cx.emit(SkillsPageEvent::Changed(self.off.clone()));
        cx.notify();
    }

    fn open_form(&mut self, skill: Option<SkillEntry>, window: &mut Window, cx: &mut Context<Self>) {
        let draft = skill.as_ref().map(SkillEntry::draft).unwrap_or_default();
        self.fill(&draft, window, cx);
        for input in [&self.name, &self.wish] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.form = Some(Form { skill, only_called: draft.only_called, writing: false, unwritten: None, deleting: false });
        self.error = None;
        cx.notify();
    }

    fn close_form(&mut self, cx: &mut Context<Self>) {
        self.form = None;
        self.error = None;
        self._writing = Task::ready(());
        cx.notify();
    }

    fn fill(&self, draft: &SkillDraft, window: &mut Window, cx: &mut Context<Self>) {
        self.description.update(cx, |input, cx| input.set_value(draft.description.clone(), window, cx));
        self.instructions.update(cx, |input, cx| input.set_value(draft.instructions.clone(), window, cx));
    }

    /// Does `work` on the files off the UI thread, then `done` with what it gave, and reads them again.
    fn with_files<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
        done: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { work() }).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(_) => {
                        done(this, cx);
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

    fn add_example(&mut self, example: &'static SkillExample, cx: &mut Context<Self>) {
        self.with_files(move || skills::create_skill(&api::claude_skills_dir(), example.name, &example.draft()), |_, _| {}, cx);
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.form else {
            return;
        };
        let draft = SkillDraft {
            description: self.description.read(cx).value().trim().to_string(),
            instructions: self.instructions.read(cx).value().to_string(),
            only_called: form.only_called,
        };
        let skill = form.skill.clone();
        let name = self.name.read(cx).value().to_string();
        self.with_files(
            move || match skill {
                Some(skill) => skills::save_skill(&skill, &draft),
                None => skills::create_skill(&api::claude_skills_dir(), &name, &draft).map(|_| ()),
            },
            |this, cx| this.close_form(cx),
            cx,
        );
    }

    fn delete(&mut self, skill: SkillEntry, cx: &mut Context<Self>) {
        let name = skill.name.clone();
        self.with_files(
            move || api::delete_skill(&skill.dir),
            move |this, cx| {
                this.close_form(cx);
                this.change(|off| off.forget(&name), cx);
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
            let written = cx.background_spawn(async move { skills::write_skill_from(&wish, &claude) }).await;
            this.update_in(cx, |this, window, cx| {
                let Some(form) = &mut this.form else {
                    return;
                };
                form.writing = false;
                match written {
                    Ok((name, draft)) => {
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
        let Some(skills) = &self.skills else {
            return vec![div().child(ui::loading("Reading your skills…"))];
        };
        let rows = skills.iter().map(|skill| self.render_row(skill, cx)).collect();
        let about = match &self.workspace {
            _ if skills.is_empty() => "None yet. Make your own, or start with an example below.".to_string(),
            Some((_, name)) => format!("The switch turns a skill on or off for {name} only. Changes count for new sessions."),
            None => "Open a workspace to turn skills on or off there. Changes count for new sessions.".to_string(),
        };
        let add = ui::button_with_icon("skill-new", assets::ICON_PLUS, "New skill", ui::ButtonKind::Secondary)
            .on_click(cx.listener(|this, _, window, cx| this.open_form(None, window, cx)));
        let examples: Vec<AnyElement> = skills::SKILL_EXAMPLES
            .iter()
            .filter(|example| !skills.iter().any(|skill| skill.name == example.name))
            .map(|example| {
                let add = ui::button(id("add", example.name), "Add", ui::ButtonKind::Secondary, false)
                    .aria_label(format!("Add {}", example.name))
                    .on_click(cx.listener(move |this, _, _, cx| this.add_example(example, cx)));
                setting_row(example.name, example.about, add)
            })
            .collect();
        let mut parts = vec![titled("Your skills", rows).child(hint(about, theme::muted())).child(div().flex().child(add))];
        if !examples.is_empty() {
            parts.push(titled("Examples", examples));
        }
        parts
    }

    fn render_row(&self, skill: &SkillEntry, cx: &mut Context<Self>) -> AnyElement {
        let name = skill.name.clone();
        let on = self.workspace.as_ref().is_none_or(|(key, _)| self.off.is_on(&name, key));
        let switch = self.workspace.clone().map(|(key, workspace)| {
            let name = name.clone();
            ui::toggle(id("on", &name), on).aria_label(format!("Use {name} in {workspace}")).on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.change(|off| off.set_on(&name, &key, !on), cx);
            }))
        });
        let open = skill.clone();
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
                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(format!("/{name}")))
                    .child(hint(skill.description.clone(), theme::muted()).truncate()),
            )
            .when(skill.only_called, |row| row.child(hint("Only when I call it", theme::muted()).flex_none()))
            .children(switch)
            .on_click(cx.listener(move |this, _, window, cx| this.open_form(Some(open.clone()), window, cx)))
            .into_any_element()
    }

    fn render_form(&self, form: &Form, claude: Writer, cx: &mut Context<Self>) -> Div {
        let only_called = ui::toggle("skill-only-called", form.only_called).aria_label("Only when I call it").on_click(cx.listener(|this, _, _, cx| {
            if let Some(form) = &mut this.form {
                form.only_called = !form.only_called;
            }
            cx.notify();
        }));
        let mut choices = vec![setting_row("Only when I call it", "With / in your message. Off, Claude also uses it when it fits.", only_called)];
        if let Some(skill) = &form.skill {
            let about = match skill.others {
                0 => "Its text is in SKILL.md.".to_string(),
                1 => "Has 1 more file or folder beside SKILL.md.".to_string(),
                more => format!("Has {more} more files and folders beside SKILL.md."),
            };
            let dir = skill.dir.clone();
            let show = ui::button("skill-show", if cfg!(target_os = "macos") { "Show in Finder" } else { "Show in folder" }, ui::ButtonKind::Secondary, false)
                .on_click(move |_, _, cx| cx.reveal_path(&dir));
            choices.push(setting_row("Folder", about, show));
        }
        let title = form.skill.as_ref().map_or_else(|| "New skill".to_string(), |skill| format!("/{}", skill.name));
        let delete = form.skill.clone().map(|skill| {
            let sure = form.deleting;
            let label = match (sure, skill.others) {
                (false, _) => "Delete",
                (true, 0) => "Delete for good",
                (true, _) => "Delete its whole folder",
            };
            ui::button("skill-delete", label, if sure { ui::ButtonKind::Danger } else { ui::ButtonKind::Secondary }, false).on_click(cx.listener(move |this, _, _, cx| {
                if sure {
                    this.delete(skill.clone(), cx);
                } else if let Some(form) = &mut this.form {
                    form.deleting = true;
                    cx.notify();
                }
            }))
        });
        let accent = theme::active_accent(cx).color();
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(div().flex().child(back_link("skills-back", "All skills").on_click(cx.listener(|this, _, _, cx| this.close_form(cx)))))
            .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(title))
            .when(form.skill.is_none(), |page| {
                let write = ui::job_button("skill-write", if form.writing { "Writing…" } else { "Write it" }, ui::ButtonKind::Secondary, false, form.writing)
                    .on_click(cx.listener(move |this, _, window, cx| this.write(claude.clone(), window, cx)));
                let wish = div().flex().items_center().gap(px(8.)).child(div().flex_1().min_w_0().child(form_input(&self.wish, "skill-wish", "Describe it"))).child(write);
                page.child(form_field("Describe it, and let Claude write it", "Or fill in the rest yourself.", wish).children(form.unwritten.clone().map(ui::error_text)))
                    .child(form_field("Name", "You call it with / and this name.", form_input(&self.name, "skill-name", "Name")))
            })
            .child(form_field("When to use it", "Claude reads this to choose a skill.", form_input(&self.description, "skill-description", "When to use it")))
            .child(form_field("Instructions", "", form_area(&self.instructions)))
            .child(ui::rows_box(choices))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(ui::button("skill-save", if form.skill.is_some() { "Save" } else { "Make skill" }, ui::ButtonKind::Primary(accent), false).on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .child(ui::button("skill-cancel", "Cancel", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, _, cx| this.close_form(cx))))
                    .child(div().flex_1())
                    .children(delete),
            )
    }
}
