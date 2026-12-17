//! App settings, opened with the gear at the bottom of the rail: the projects folder, the
//! editor font size, notifications and reduced motion. Every change is applied and saved at
//! once by the shell (`SettingsEvent`).

use std::path::PathBuf;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ws_core::api::UiSettings;

use crate::{theme, ui};

pub enum SettingsEvent {
    /// A setting changed: apply and save it.
    Ui(UiSettings),
    /// Another projects folder was chosen (it exists): save it and look for workspaces there.
    ProjectsDir(PathBuf),
}

pub struct SettingsDialog {
    settings: UiSettings,
    projects_dir: PathBuf,
    /// How many workspaces the current projects folder has.
    workspace_count: usize,
    dir_input: Entity<InputState>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsDialog {}

/// `~/x` and `~` mean the home folder, as in a terminal.
pub fn expand_home(text: &str, home: Option<PathBuf>) -> PathBuf {
    let text = text.trim();
    match (text.strip_prefix('~'), home) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) if rest.starts_with('/') || rest.starts_with('\\') => home.join(&rest[1..]),
        _ => PathBuf::from(text),
    }
}

impl SettingsDialog {
    pub fn new(settings: UiSettings, projects_dir: PathBuf, workspace_count: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dir_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Folder that holds your workspaces");
            input.set_value(projects_dir.to_string_lossy().into_owned(), window, cx);
            input
        });
        let subscriptions = vec![cx.subscribe_in(&dir_input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.apply_dir(window, cx),
            _ => {}
        })];
        SettingsDialog { settings, projects_dir, workspace_count, dir_input, error: None, _subscriptions: subscriptions }
    }

    /// The shell found the workspaces of a new projects folder.
    pub fn set_workspace_count(&mut self, projects_dir: PathBuf, count: usize, cx: &mut Context<Self>) {
        self.projects_dir = projects_dir;
        self.workspace_count = count;
        cx.notify();
    }

    fn typed_dir(&self, cx: &App) -> PathBuf {
        expand_home(self.dir_input.read(cx).value().as_ref(), std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from))
    }

    fn apply_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.typed_dir(cx);
        if dir.as_os_str().is_empty() || dir == self.projects_dir {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let check = dir.clone();
            let exists = cx.background_spawn(async move { check.is_dir() }).await;
            this.update(cx, |this, cx| {
                if exists {
                    this.error = None;
                    this.projects_dir = dir.clone();
                    cx.emit(SettingsEvent::ProjectsDir(dir));
                } else {
                    this.error = Some(format!("{} is not a folder.", dir.display()).into());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The system's folder picker; what it returns goes into the field and is applied.
    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the projects folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = picked.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(Ok(Some(paths))) => {
                    if let Some(dir) = paths.into_iter().next() {
                        this.dir_input.update(cx, |input, cx| input.set_value(dir.to_string_lossy().into_owned(), window, cx));
                        this.apply_dir(window, cx);
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    this.error = Some(format!("The folder picker could not be opened ({error}). Type the path instead.").into());
                    cx.notify();
                }
                Err(_) => {}
            })
            .ok();
        })
        .detach();
    }

    fn change(&mut self, edit: impl FnOnce(&mut UiSettings), cx: &mut Context<Self>) {
        edit(&mut self.settings);
        cx.emit(SettingsEvent::Ui(self.settings.clone()));
        cx.notify();
    }

    fn label(text: &'static str, hint: impl Into<SharedString>) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(text)
            .child(div().text_size(theme::FONT_SMALL).text_color(theme::muted()).child(hint.into()))
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let size = self.settings.font_size();
        let dir_changed = {
            let typed = self.typed_dir(cx);
            !typed.as_os_str().is_empty() && typed != self.projects_dir
        };
        let step = |id: &'static str, label: &'static str, delta: f32, enabled: bool, cx: &mut Context<Self>| {
            ui::small_button(id, label)
                .w(px(28.))
                .px(px(0.))
                .when(!enabled, |b| b.opacity(0.4))
                .when(enabled, |b| {
                    b.on_click(cx.listener(move |this, _, _, cx| {
                        let next = (this.settings.font_size() + delta).clamp(UiSettings::MIN_FONT_SIZE, UiSettings::MAX_FONT_SIZE);
                        this.change(|s| s.editor_font_size = next, cx);
                    }))
                })
        };
        let switch = |id: &'static str, on: bool, title: &'static str, hint: &'static str, edit: fn(&mut UiSettings), cx: &mut Context<Self>| {
            ui::toggle(id, on, accent)
                .child(Self::label(title, hint))
                .on_click(cx.listener(move |this, _, _, cx| this.change(edit, cx)))
        };
        let found = match self.workspace_count {
            0 => "No workspaces found there (a workspace is a folder with a .workspace.json).".to_string(),
            1 => "1 workspace found.".to_string(),
            n => format!("{n} workspaces found."),
        };

        let content = div()
            .flex()
            .flex_col()
            .pt(px(6.))
            .gap(px(16.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child("Projects folder")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_1().min_w_0().child(Input::new(&self.dir_input).id("settings-dir")))
                            .child(
                                ui::button("settings-browse", "Choose…", ui::ButtonKind::Secondary, false)
                                    .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))),
                            )
                            .child(
                                ui::button("settings-apply-dir", "Use", ui::ButtonKind::Primary(accent), !dir_changed)
                                    .when(dir_changed, |b| b.on_click(cx.listener(|this, _, window, cx| this.apply_dir(window, cx)))),
                            ),
                    )
                    .child(match &self.error {
                        Some(error) => div().text_size(theme::FONT_SMALL).text_color(theme::red_text()).child(error.clone()),
                        None => div().text_size(theme::FONT_SMALL).text_color(theme::muted()).child(found),
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(Self::label("Editor font size", "Applies to every open file at once."))
                    .child(step("settings-font-minus", "−", -1., size > UiSettings::MIN_FONT_SIZE, cx))
                    .child(div().id("settings-font-size").test_support().w(px(44.)).text_center().child(format!("{size:.0} px")))
                    .child(step("settings-font-plus", "+", 1., size < UiSettings::MAX_FONT_SIZE, cx)),
            )
            .child(switch(
                "settings-notify-in-app",
                self.settings.notify_in_app,
                "Notifications in the window",
                "A card at the top right when Claude finishes or needs you in another ticket.",
                |s| s.notify_in_app = !s.notify_in_app,
                cx,
            ))
            .child(switch(
                "settings-notify-native",
                self.settings.notify_native,
                "Desktop notifications",
                "A notification at the bottom right of the screen while the window is not in front.",
                |s| s.notify_native = !s.notify_native,
                cx,
            ))
            .child(switch(
                "settings-reduce-motion",
                self.settings.reduce_motion,
                "Reduce motion",
                "No fades and slides: menus, cards and colours change at once.",
                |s| s.reduce_motion = !s.reduce_motion,
                cx,
            ))
            .child(switch(
                "settings-check-updates",
                self.settings.check_updates,
                "Check for updates",
                "Looks for a new version of Tandom on GitHub at start and every few hours.",
                |s| s.check_updates = !s.check_updates,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(theme::FONT_SMALL)
                            .text_color(theme::muted())
                            .child(format!("Tandom {}", ws_core::update::CURRENT)),
                    )
                    .child(
                        ui::button("settings-check-now", "Check for updates…", ui::ButtonKind::Secondary, false)
                            .on_click(|_, _, cx| crate::updater::check_now(cx)),
                    )
                    .child(
                        ui::button("settings-close", "Close", ui::ButtonKind::Secondary, false)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            );
        ui::fade_in("settings-dialog", content)
    }
}

#[cfg(test)]
mod tests {
    use super::expand_home;
    use std::path::PathBuf;

    #[test]
    fn tilde_means_home() {
        let home = || Some(PathBuf::from("/home/u"));
        assert_eq!(expand_home("~", home()), PathBuf::from("/home/u"));
        assert_eq!(expand_home(" ~/Projects ", home()), PathBuf::from("/home/u/Projects"));
        assert_eq!(expand_home("/abs/path", home()), PathBuf::from("/abs/path"));
        assert_eq!(expand_home("~other/x", home()), PathBuf::from("~other/x"));
        assert_eq!(expand_home("~/x", None), PathBuf::from("~/x"));
    }
}
