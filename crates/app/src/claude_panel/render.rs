//! Drawing the panel: the header, session tabs, conversation, input and its pickers and
//! popovers. The items of a conversation are drawn in `transcript.rs`.

use crate::access::{self, Explained as _};
use crate::collapse::PanelHover;
use super::session::Permit;
use super::*;

/// How wide the conversation and input get in agentic (wide) mode: narrower than the content
/// area so lines stay readable, like a regular chat app rather than a stretched sidebar.
pub(super) fn wide_column() -> Pixels { px(744.) }

/// Centres `content` in a column up to [`wide_column()`] wide, for agentic mode. `grow` makes the
/// wrapper take the remaining height (the conversation); otherwise it sizes to its content (the
/// input), and only gives way when that does not fit (a long question above the input).
pub(super) fn centered_column(content: impl IntoElement, grow: bool) -> AnyElement {
    let row = h_flex().w_full().justify_center();
    let row = if grow { row.flex_1().min_h_0().h_full() } else { row.min_h_0().items_stretch() };
    let column = v_flex().w_full().max_w(wide_column()).child(content);
    let column = if grow { column.h_full() } else { column.min_h_0() };
    row.child(column).into_any_element()
}

impl Render for ClaudePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = hex(self.ctx.accent);
        self.keep_ticking(cx);
        if self.active >= self.sessions.len() {
            self.active = self.sessions.len().saturating_sub(1);
        }
        let empty = self.sessions.get(self.active).is_some_and(|session| session.items.is_empty() && !session.running);
        let input = self.render_input(accent, window, cx);
        let (conversation, input) = if self.wide && empty {
            // Agentic mode with nothing said yet: the input sits in the middle, between the
            // welcome and the starters, as a chat app's new conversation.
            (centered_column(self.render_empty(Some(input), cx), true), None)
        } else {
            let conversation = self.render_conversation(window, cx);
            if self.wide {
                (centered_column(conversation, true), Some(centered_column(input, false)))
            } else {
                (conversation, Some(input))
            }
        };
        PanelHover::new(HOVER, window, cx)
            .track(v_flex().id("claude-panel"))
            .size_full()
            .min_w_0()
            // Its own background, so it must round like the island it sits in (the island's
            // `overflow_hidden` clips to a rectangle, not to the rounded corners).
            .bg(theme::panel())
            .rounded(theme::radius_panel())
            .overflow_hidden()
            .text_color(theme::text())
            .text_size(theme::font_size())
            .font_family(cx.theme().font_family.clone())
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.attach_paths(paths.paths().to_vec(), cx);
            }))
            .relative()
            .when(self.ctx.chat, |panel| {
                panel.capture_action(cx.listener(|this, _: &input::Escape, window, cx| {
                    if this.close_popovers(window, cx) {
                        cx.stop_propagation();
                    }
                }))
            })
            // a new session needs no title: the list next to it says what is shown
            .children(match () {
                _ if self.ctx.chat => Some(self.render_chat_header(window, cx).into_any_element()),
                _ if !self.wide => Some(self.render_tabs(accent, window, cx).into_any_element()),
                _ if empty && self.beside.sessions => None,
                _ => Some(self.render_title(window, cx).into_any_element()),
            })
            .child(conversation)
            .children(input)
            .children(self.render_text_menu(cx))
    }
}

/// A button without a surface of its own: the hover colour eases in. `open` holds it lit while
/// its popover is open.
pub(super) fn ghost(id: &'static str, height: Pixels, open: bool) -> ui::Fade {
    let hover = theme::hover();
    let (rest, hover, pressed) = if open {
        (theme::raised(), theme::raised(), theme::raised())
    } else {
        (motion::clear(hover), hover, hex(PRESSED))
    };
    let button = h_flex().id(id).flex_none().h(height).px(px(7.)).gap(px(6.)).rounded(px(6.)).cursor_pointer();
    ui::fade_on(button, id, rest, hover).pressed(pressed)
}

/// A row or small button on a raised surface (a popover, a chip): hovers to `CONTROL_BG`.
pub(super) fn on_raised(element: Stateful<Div>, key: &str) -> ui::Fade {
    let hover = hex(CONTROL_BG);
    ui::fade_on(element, SharedString::from(key.to_string()), motion::clear(hover), hover).pressed(hex(CONTROL_PRESSED))
}

/// The surface of one of the panel's popovers, fading and rising in.
pub(super) fn popover_surface(name: &'static str, opened: u64, content: impl IntoElement, cx: &App) -> AnyElement {
    let surface = v_flex()
        .p(px(6.))
        .rounded(px(8.))
        .bg(theme::raised())
        .border_1()
        .border_color(theme::border_popover())
        .text_size(theme::font_size())
        .child(content);
    motion::enter_popover(surface, (name, opened as usize), popover_rise(), cx)
}

/// The panel's [`PanelHover`].
const HOVER: &str = "claude-panel-hover";

impl ClaudePanel {
    /// Hides the panel. As in PhpStorm, the button only shows while the pointer is over the
    /// panel; it keeps its place when hidden, so nothing moves when it appears. Agentic (wide)
    /// mode has none: there is nothing to show in the conversation's place.
    fn render_hide(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hide_button = ghost("claude-hide", theme::tab_height(), false)
            .w(theme::tab_height())
            .px_0()
            .justify_center()
            .child(ui::glyph(assets::ICON_PANEL_RIGHT_CLOSE, theme::tool_icon(), theme::muted()))
            .aria_label("Hide the conversation")
            .explain("Hide")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(ClaudePanelEvent::Hide)));
        PanelHover::new(HOVER, window, cx).reveal(hide_button, window, cx)
    }

    /// "New session in this tab", at the right end of the tabs or the title.
    fn render_new_session(&self, cx: &mut Context<Self>) -> impl IntoElement {
        ghost("claude-new-session", theme::tab_height(), false)
            .w(theme::tab_height())
            .px_0()
            .justify_center()
            .child(ui::glyph(assets::ICON_PLUS, theme::tool_icon(), theme::muted()))
            .explain("New session in this tab")
            .on_click(cx.listener(|this, _, window, cx| this.new_session(window, cx)))
    }

    /// Agentic mode: the shown session's state and title. The sessions themselves are listed in
    /// the panel on its left (`shell/sessions.rs`), so there are no tabs.
    fn render_title(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // with the list of sessions next to it, that has the earlier ones
        let history = (!self.beside.sessions).then(|| self.render_history_button(Anchor::TopRight, window, cx));
        let session = self.sessions.get(self.active);
        let key = session.map(|session| session.key);
        let view = cx.entity();
        let more = ui::MenuTrigger(ui::tool_button("claude-more", assets::ICON_MORE).opens_popover().explain("More")).dropdown_menu_with_anchor(
            Anchor::TopRight,
            move |menu, window, _| {
                let menu = menu.min_w(px(200.)).item(
                    PopupMenuItem::new("New session in this tab")
                        .on_click(window.listener_for(&view, |this: &mut ClaudePanel, _, window, cx| this.new_session(window, cx))),
                );
                menu.item(PopupMenuItem::new("Close session").on_click(window.listener_for(&view, move |this: &mut ClaudePanel, _, window, cx| {
                    if let Some(key) = key {
                        this.request_close(key, window, cx);
                    }
                })))
            },
        );
        h_flex()
            .h(theme::tab_bar_height())
            .flex_none()
            .w_full()
            .min_w_0()
            .pl(px(14.))
            .pr(px(6.))
            .gap(px(2.))
            .border_b_1()
            .border_color(theme::border())
            .children(session.map(|session| {
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(9.))
                    .child(ui::status(status_of(session), px(13.)))
                    .child(
                        div()
                            .id(("claude-title", session.key as usize))
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tab_title(&session.info))
                            .explain_full(full_title(&session.info)),
                    )
            }))
            .children(history)
            .child(more)
    }

    pub(super) fn render_tabs(&mut self, accent: Hsla, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let history = self.render_history_button(Anchor::TopRight, window, cx);
        let hide = self.render_hide(window, cx);
        let active = self.active;
        // which provider a tab talks to is only worth saying when the ticket has both
        let mixed = self.sessions.iter().any(|session| session.info.provider != self.sessions[0].info.provider);
        let mut tabs = Vec::with_capacity(self.sessions.len());
        for (ix, session) in self.sessions.iter().enumerate() {
            let key = session.key;
            let selected = ix == active;
            let group = SharedString::from(format!("claude-tab-{key}"));
            let rest = motion::clear(theme::panel());
            let tab = h_flex()
                .id(SharedString::from(format!("claude-tab-{key}")))
                .group(group.clone())
                .relative()
                .flex_none()
                .h_full()
                .max_w(session_tab_max())
                .px(px(10.))
                .gap(px(7.))
                .overflow_hidden()
                .cursor_pointer()
                .when(selected, |tab| tab.font_weight(FontWeight::MEDIUM))
                .when(!selected, |tab| tab.text_color(theme::muted()).hover(|tab| tab.text_color(theme::text())));
            let close = h_flex()
                .id(("claude-tab-close", key as usize))
                .flex_none()
                .size(px(16.))
                .mx(px(-3.))
                .justify_center()
                .rounded(px(4.))
                // over the end of another tab's name while the pointer is on it
                .when(!selected, |close| {
                    close.absolute().right(px(8.)).bg(theme::panel()).invisible().group_hover(group.clone(), |style| style.visible())
                });
            let close = on_raised(close, &format!("claude-tab-close-{key}"))
                .aria_label("Close session")
                .child(ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted()))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.request_close(key, window, cx);
                }));
            // Working, or how the last turn ended until the tab is seen; an empty ring otherwise.
            let name = session.info.provider.name();
            let state = status_of(session);
            let state_tip = match state {
                ui::Status::Working => Some(format!("{name} is working")),
                ui::Status::NeedsYou => Some(format!("{name} needs you")),
                ui::Status::Done => Some(format!("{name} finished")),
                ui::Status::Failed => Some(format!("{name} stopped with an error")),
                ui::Status::Idle => None,
            };
            #[cfg(target_os = "macos")]
            let (state_tip, shape) = match self.hears(key) {
                true => (Some("The microphone is on".to_string()), h_flex().size(px(12.)).justify_center().child(dictate::red_dot()).into_any_element()),
                false => (state_tip, ui::status(state, px(12.)).into_any_element()),
            };
            #[cfg(not(target_os = "macos"))]
            let shape = ui::status(state, px(12.));
            let mark = div()
                .id(("claude-tab-mark", key as usize))
                .flex_none()
                .child(shape)
                .when_some(state_tip.clone(), |mark, text| mark.explain(text));
            tabs.push(
                ui::fade_on(tab, group.clone(), rest, rest)
                    .tab(full_title(&session.info), selected)
                    .aria_description(state_tip.unwrap_or_default())
                    .child(mark)
                    .when(mixed, |tab| tab.child(provider_mark(session.info.provider, px(11.))))
                    .child(
                        div()
                            .id(("claude-tab-title", key as usize))
                            .min_w_0()
                            .truncate()
                            .child(tab_title(&session.info))
                            .explain_full(full_title(&session.info)),
                    )
                    .child(close)
                    .on_click(cx.listener(move |this, _, window, cx| this.select(ix, window, cx)))
                    .into_any_element(),
            );
        }

        // The active tab is scrolled into view once each time another session is shown (or its
        // tab got wider). `scroll_to_item` waits until the strip has laid the tab out, so it
        // also works for a tab that is new in this frame; the user can scroll it away after.
        let handle = self.tabs_scroll.clone();
        let active_key = self.sessions.get(active).map(|session| session.key);
        if self.tabs_scrolled_to != active_key {
            handle.scroll_to_item(active);
            self.tabs_scrolled_to = active_key;
        }

        // The underline of the active tab is drawn over the tab strip, so that it can slide from
        // one tab to the next. Where the tabs are is known from the last frame; the check below
        // asks for one more frame when that has changed (a new tab, a new title, scrolling).
        let strip = handle.bounds();
        let used = handle.bounds_for_item(active);
        let scrolled = handle.offset().x;
        let underline = used.map(|tab| {
            // The tab's bounds are those of the layout, without the scroll offset: eased as they
            // are, the underline keeps up with scrolling.
            let left = motion::ease_length("claude-tab-underline", "x", tab.left() - strip.left(), window, cx);
            let width = motion::ease_length("claude-tab-underline", "w", tab.size.width, window, cx);
            div()
                .absolute()
                .left(left + scrolled + px(8.))
                .top(strip.size.height - px(2.))
                .w(width - px(16.))
                .h(px(2.))
                .rounded(px(1.))
                .bg(accent)
        });
        let check = {
            let handle = handle.clone();
            canvas(
                move |_, window, _| {
                    let moved = match (handle.bounds_for_item(active), used) {
                        (Some(now), Some(used)) => {
                            (now.left() - used.left()).abs() > px(0.5)
                                || (now.size.width - used.size.width).abs() > px(0.5)
                                || (now.bottom() - used.bottom()).abs() > px(0.5)
                        }
                        (None, None) => false,
                        _ => true,
                    };
                    // `scroll_to_item` is applied while the strip is laid out, after this render
                    if moved || (handle.offset().x - scrolled).abs() > px(0.5) {
                        window.request_animation_frame();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0()
        };

        // More tabs than fit: a fade and a chevron at the side(s) with hidden tabs. The wheel
        // (vertical too) and the trackpad scroll the strip as well.
        let max = handle.max_offset().x;
        let more_left = scrolled < px(-0.5);
        let more_right = max > px(0.5) && scrolled > -max + px(0.5);
        let edge = |left: bool, cx: &mut Context<Self>| {
            let id = if left { "claude-tabs-left" } else { "claude-tabs-right" };
            let panel = theme::panel();
            let (from, to) = if left { (panel, panel.opacity(0.)) } else { (panel.opacity(0.), panel) };
            let button = ui::press(id, h_flex())
                .flex_none()
                .h(px(20.))
                .w(px(18.))
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .bg(panel)
                .text_color(theme::text_soft())
                .child(Icon::new(if left { IconName::ChevronLeft } else { IconName::ChevronRight }).xsmall())
                .explain(if left { "Earlier tabs" } else { "More tabs" })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.scroll_tabs_by(if left { tab_scroll_step() } else { -tab_scroll_step() }, cx)
                }));
            h_flex()
                .absolute()
                .top_0()
                .bottom_0()
                .when(left, |edge| edge.left_0().justify_start())
                .when(!left, |edge| edge.right_0().justify_end())
                .w(px(40.))
                .bg(linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.)))
                .child(button)
        };
        let left_edge = more_left.then(|| edge(true, cx));
        let right_edge = more_right.then(|| edge(false, cx));

        h_flex()
            .h(theme::tab_bar_height())
            .flex_none()
            .w_full()
            .min_w_0()
            .px(px(6.))
            .gap(px(2.))
            .border_b_1()
            .border_color(theme::border())
            .overflow_hidden()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .id("claude-tabs")
                            .role(Role::TabList)
                            .aria_label("Sessions")
                            .size_full()
                            .gap(px(2.))
                            .overflow_x_scroll()
                            .track_scroll(&self.tabs_scroll)
                            .on_scroll({
                                let handle = self.tabs_scroll.clone();
                                let view = cx.entity_id();
                                move |event: &ScrollEvent, window, cx| {
                                    let delta = event.delta.pixel_delta(window.line_height());
                                    let fix = logic::tab_strip_scroll_fix(delta.x.into(), delta.y.into());
                                    if fix != 0. {
                                        // clamped by the strip when it is laid out
                                        let offset = handle.offset();
                                        handle.set_offset(point(offset.x + theme::raw_px(fix), offset.y));
                                        cx.notify(view);
                                    }
                                }
                            })
                            .children(tabs)
                            .test_support(),
                    )
                    .children(underline)
                    .children(left_edge)
                    .children(right_edge)
                    .child(check),
            )
            .child(hide)
            .child(self.render_new_session(cx))
            .child(
                ghost("claude-new-tab", theme::tab_height(), false)
                    .w(theme::tab_height())
                    .px_0()
                    .justify_center()
                    .child(ui::glyph(assets::ICON_SPLIT, theme::tool_icon(), theme::muted()))
                    .explain("New tab")
                    .on_click(cx.listener(|this, _, window, cx| this.new_tab(window, cx))),
            )
            .child(history)
    }

    /// Ends the turn that runs in session `key`.
    fn render_stop(&self, key: u64, cx: &mut Context<Self>) -> AnyElement {
        let stop = h_flex()
            .id("claude-stop")
            .flex_none()
            .h(control_size())
            .px_3()
            .gap(px(6.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(theme::font_size())
            .text_color(theme::text())
            .font_weight(FontWeight::MEDIUM);
        ui::fade_on(stop, "claude-stop", hex(CONTROL_BG), hex(CONTROL_PRESSED))
            .pressed(theme::border_popover())
            .child(div().size(px(8.)).rounded(px(2.)).bg(theme::red_text()))
            .child("Stop")
            .on_click(cx.listener(move |this, _, _, cx| this.stop(key, cx)))
            .into_any_element()
    }

    /// An invisible element that keeps [`ClaudePanel::composer_width`] up to date: the row under
    /// the input is measured after layout, and the panel renders again when that changed what
    /// the pickers can show.
    pub(super) fn measure_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.composer_width.clone();
        let view = cx.entity_id();
        canvas(
            move |bounds, _, cx| {
                let tier = |w: Pixels| (w == px(0.) || w >= composer_roomy(), w < composer_metered(), w < composer_narrow());
                let before = width.replace(bounds.size.width);
                if tier(before) != tier(bounds.size.width) {
                    // after this frame: a notify while drawing is lost
                    cx.defer(move |cx| cx.notify(view));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// Scrolls the session tabs sideways by `by` (positive shows tabs further left).
    pub(super) fn scroll_tabs_by(&mut self, by: Pixels, cx: &mut Context<Self>) {
        let handle = &self.tabs_scroll;
        let max = handle.max_offset().x;
        let x = (handle.offset().x + by).clamp(-max, px(0.));
        handle.set_offset(point(x, handle.offset().y));
        cx.notify();
    }

    /// A session with nothing said yet: who answers and what it can reach, then a few prompts to
    /// start from and the latest earlier session of this ticket to resume. `input`, in agentic
    /// mode, goes between the two.
    pub(super) fn render_empty(&mut self, input: Option<AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        if !self.history_loaded && !self.history_loading {
            self.read_history(cx);
        }
        let Some(session) = self.sessions.get(self.active) else {
            return div().flex_1().into_any_element();
        };
        let key = session.key;
        let provider = session.info.provider;
        let name = provider.name();
        let repos = logic::repo_list(&self.ctx.repo_names);
        // The picker in the input says what it may do on its own; Full access is said here too.
        let warning = api::is_full_access(&self.mode_of(&session.info))
            .then(|| div().text_size(theme::font_small()).text_color(theme::red_text()).child("Full access: it edits files and runs commands without asking."));
        let wide = input.is_some();
        let worktree = &self.ctx.ticket_name;
        let hero = if self.ctx.chat {
            v_flex().mx(px(12.)).gap(px(6.)).child(
                div().text_size(px(if wide { 24. } else { 15. })).line_height(px(30.)).font_weight(FontWeight::SEMIBOLD).child(format!("What do you want to ask {name}?")),
            )
        } else if wide {
            v_flex().mx(px(12.)).gap(px(6.)).child(
                div().text_size(px(24.)).line_height(px(30.)).font_weight(FontWeight::SEMIBOLD).child(format!("What should {name} do in {worktree}?")),
            )
        } else {
            v_flex()
                .px(px(10.))
                .gap(px(2.))
                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(access::text("claude-empty-title", format!("Ask about {worktree}"))))
                .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(access::text("claude-empty-about", format!("{name} can read and edit {repos}."))))
        };
        let hero = hero.children(warning);

        let explain: SharedString = if self.ctx.repo_names.len() > 1 {
            format!("Explain how {repos} fit together: how they talk to each other and where the main parts live.").into()
        } else {
            "Explain how this code is organised and where the main parts live.".into()
        };
        let mut starter_rows: Vec<AnyElement> = Vec::new();
        let row = |id: SharedString, icon: &'static str, label: SharedString, hint: Option<String>| {
            ui::press(id, h_flex())
                .aria_label(label.clone())
                .aria_description(hint.clone().unwrap_or_default())
                .map(|row| if wide { row.h(px(40.)).px(px(12.)).gap(px(12.)).rounded(px(8.)) } else { row.h(px(34.)).px(px(10.)).gap(px(11.)).rounded(px(7.)) })
                .cursor_pointer()
                .hover(|row| row.bg(theme::hover()))
                .child(ui::glyph(icon, px(if wide { 15. } else { 14. }), theme::muted()))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .children(hint.map(|hint| div().flex_none().text_size(theme::font_small()).text_color(theme::muted()).child(hint)))
        };
        let prompts: [(&'static str, &'static str, SharedString); 3] = [
            (
                assets::ICON_SEARCH,
                "Review the changes on this branch",
                "Review the changes on this worktree's branch in every repo and point out anything risky.".into(),
            ),
            (assets::ICON_CHECK, "Run the tests and fix what fails", "Run the tests of every repo in this worktree and fix what fails.".into()),
            (assets::ICON_FOLDER, "Explain how the code fits together", explain),
        ];
        // Outside git there is no branch to review. The ids stay put so tests keep finding them.
        for (ix, (icon, label, prompt)) in prompts.into_iter().enumerate().filter(|(ix, _)| !self.ctx.chat && (self.has_git || *ix != 0)) {
            let where_ = (wide && ix == 0).then(|| self.ctx.repo_names.join(", "));
            starter_rows.push(
                row(SharedString::from(format!("claude-starter-{ix}")), icon, label.into(), where_)
                    .on_click(cx.listener(move |this, _, window, cx| this.use_starter(key, prompt.clone(), window, cx)))
                    .into_any_element(),
            );
        }
        let latest = self
            .history
            .iter()
            // (the title of a chat lists them)
            .filter(|_| !self.ctx.chat)
            .find(|past| !self.sessions.iter().any(|open| open.info.id.as_deref() == Some(past.id.as_str())))
            .cloned();
        if let Some(past) = latest {
            let label = format!("Resume \u{201c}{}\u{201d}", past.title);
            let hint = logic::ago(now_unix(), past.modified_unix);
            starter_rows.push(
                row("claude-starter-resume".into(), assets::ICON_HISTORY, label.into(), Some(hint))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_past(past.clone(), window, cx)))
                    .into_any_element(),
            );
        }
        // in line with the input, which keeps its own side margins
        let starters = v_flex().when(wide && !starter_rows.is_empty(), |list| {
            list.mx(px(12.)).child(
                div().px(px(12.)).pb(px(4.)).text_size(theme::font_tiny()).font_weight(FontWeight::SEMIBOLD).text_color(theme::muted()).child("Start with"),
            )
        });
        let starters = starters.children(starter_rows);

        v_flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .map(|page| if wide { page.pb(px(60.)) } else { page.px(px(6.)).pb(px(4.)) })
            // In a low panel this scrolls. The margins place it (in the middle, or right above
            // the input), not `justify_*`: that would push the top out over the tabs.
            .id("claude-empty")
            .overflow_y_scroll()
            .child(
                v_flex()
                    .flex_none()
                    .mt_auto()
                    .when(wide, |column| column.mb_auto().max_w(px(704.)))
                    .w_full()
                    .gap(if wide { px(20.) } else { px(6.) })
                    .child(hero)
                    .children(input)
                    .child(starters),
            )
            .into_any_element()
    }

    /// A starter of an empty session was clicked: its prompt goes into the input, to edit or send.
    pub(super) fn use_starter(&mut self, key: u64, prompt: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let end = prompt.len();
        session.input.update(cx, |input, cx| {
            input.set_value(prompt, window, cx);
            input.focus(window, cx);
            input.set_selected_range(end..end, cx);
        });
        cx.notify();
    }

    pub(super) fn render_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let Some(session) = self.sessions.get_mut(self.active) else {
            return div().flex_1().into_any_element();
        };
        let key = session.key;
        let name = session.info.provider.name();
        if session.items.is_empty() && !session.running {
            return self.render_empty(None, cx);
        }
        session.sync_list();
        // the card above the input says it when it waits for the user
        let running = (session.running && !session.waits_for_user()).then(|| {
            let label =
                if session.stop_requested { "Stopping…".to_string() } else { format!("{name} is working") };
            // how long it has run and what it cost so far
            let took = session.turn_started.map(|at| logic::clock(at.elapsed()));
            let tokens = logic::tokens_line(session.turn_tokens.0, session.turn_tokens.1);
            let stats = [took, tokens].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            (label, stats)
        });
        // with the changes next to it, that panel lists them
        let card_rows = if self.beside.changes { Vec::new() } else { Self::agent_card_rows(session) };
        let card_room = (!card_rows.is_empty()).then(|| agents::card_height(&card_rows, self.agents_folded));
        let messages = session.items.len();
        let list_state = session.list.clone();
        let panel = cx.entity().downgrade();
        let row_mono = mono.clone();
        let (top, gap) = if self.wide { (px(24.), px(14.)) } else { (px(14.), px(12.)) };
        // Only the rows on screen are built, each when the list lays it out: a long conversation
        // costs no more to draw than a short one (a streamed answer redraws it many times a second).
        let rows = list(list_state.clone(), move |ix, window, cx| {
            // the gaps between the rows and the padding around them, as a column with a gap would
            let row = div().w_full().flex().flex_col().px(px(12.)).pt(if ix == 0 { top } else { gap });
            if ix == messages {
                // the end: the running line, then room for the end to scroll out from under the card
                if running.is_none() && card_room.is_none() {
                    return div().w_full().pb_3().into_any_element();
                }
                let line = running.as_ref().map(|(label, stats)| {
                    h_flex()
                        .gap_2()
                        .text_color(theme::muted())
                        .text_size(theme::font_small())
                        .child(ui::status(ui::Status::Working, px(13.)))
                        .child(label.clone())
                        .when(!stats.is_empty(), |line| line.child(div().font_family(row_mono.clone()).text_size(theme::font_tiny()).child(stats.clone())))
                });
                return row
                    .pb_3()
                    .gap(px(10.))
                    .children(line)
                    .when_some(card_room, |row, room| row.child(div().flex_none().h(room)))
                    .into_any_element();
            }
            let Some(this) = panel.upgrade() else {
                return div().into_any_element();
            };
            let element = this.update(cx, |this, cx| {
                let wide = this.wide;
                let blocked = this.undo_blocked();
                let weak = cx.entity().downgrade();
                let Session { items, entered, .. } = this.session_mut(key)?;
                Some(render_item(key, ix, items.get(ix)?, &row_mono, &weak, wide, blocked, entered, window, cx))
            });
            row.children(element).into_any_element()
        });
        let chat = div()
            .id(("claude-chat", key as usize))
            .size_full()
            // (a right-click on an answer opens the menu with that answer, and goes no further)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| this.open_chat_menu(event.position, None, None, window, cx)),
            )
            .child(rows.size_full());
        let card = self.render_agents_card(key, card_rows, &mono, window, cx);
        div().flex_1().min_h_0().relative().child(chat).vertical_scrollbar(&list_state).children(card).into_any_element()
    }

    /// The card of the shown session's pending permission, if a tool call is waiting for the
    /// user to allow or deny it. Like the questions card it sits above the input, prominent and
    /// clear, rather than as buttons lost in the tool table. Only the first waiting call is
    /// asked; the next takes its place once this one is answered.
    pub(super) fn render_permission(&mut self, accent: Hsla, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.sessions.get(self.active)?;
        let key = session.key;
        let provider = session.info.provider;
        let mono = cx.theme().mono_font_family.clone();
        // the calls of this session still waiting on the user, in the order they were asked
        let mut waiting = session
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Tools(group) => Some(group.rows.iter()),
                _ => None,
            })
            .flatten()
            .filter(|row| row.pending_permission.is_some());
        let row = waiting.next()?;
        let more = waiting.count();
        let request_id = row.pending_permission.as_ref()?.request_id.clone();
        let always = row.pending_permission.as_ref()?.always.clone();
        let detail = SharedString::from(row.line.detail.clone());
        let is_file = row.line.is_file;
        let file_name = last_part(&row.line.detail).to_string();
        let place = row.pending_permission.as_ref().and_then(|pending| logic::place_of(&row.name, &pending.input));
        let title = logic::permission_title(provider.name(), &row.name, &row.line, place.as_deref());

        // -- what it wants to do, and how many calls wait when more than one
        let header = h_flex()
            .gap(px(9.))
            .min_w_0()
            .child(ui::status(ui::Status::NeedsYou, px(15.)))
            .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(title))
            .when(more > 0, |head| {
                head.child(div().flex_none().text_size(theme::font_small()).text_color(theme::muted()).child(format!("1 of {}", more + 1)))
            });

        // -- the command or file itself
        let action = (!detail.is_empty()).then(|| {
            h_flex()
                .gap_2()
                .px(px(12.))
                .py(px(10.))
                .rounded(px(7.))
                .bg(theme::input_bg())
                .when(is_file, |line| line.child(ui::file_icon(file_icons::for_file(&file_name))))
                .child(div().flex_1().min_w_0().line_clamp(6).text_ellipsis().font_family(mono).child(detail))
        });

        // what "Always allow" covers, as the agent's own rules say it; in sight when that is not just this command
        let covers = always.join("\n");
        let more_than_this = (!always.is_empty() && always != [rules::Rule { tool: row.name.clone(), content: Some(row.line.detail.clone()) }.to_string()])
            .then(|| div().text_size(theme::font_small()).text_color(theme::muted()).line_clamp(4).child(format!("Always allow is for {}", always.join(", "))));
        let always_request = request_id.clone();
        let always = (!always.is_empty()).then(|| {
            ui::button(SharedString::from(format!("claude-perm-always-{key}")), "Always allow", ui::ButtonKind::Secondary, false)
                .explain(format!("In this workspace, from now on:\n{covers}\nRemove it in Settings, Permissions"))
                .on_click(cx.listener(move |this, _, window, cx| this.respond_permission(key, always_request.clone(), Permit::Always, window, cx)))
        });
        let deny_request = request_id.clone();
        let deny = ui::button(SharedString::from(format!("claude-perm-deny-{key}")), "Deny", ui::ButtonKind::Secondary, false)
            .on_click(cx.listener(move |this, _, window, cx| this.respond_permission(key, deny_request.clone(), Permit::Deny, window, cx)));
        let allow = ui::button(SharedString::from(format!("claude-perm-allow-{key}")), "Allow", ui::ButtonKind::Primary(accent), false)
            .on_click(cx.listener(move |this, _, window, cx| this.respond_permission(key, request_id.clone(), Permit::Once, window, cx)));

        let card = v_flex()
            .flex_none()
            .mx(self.side())
            .mb_2()
            .p(px(14.))
            .gap(px(12.))
            .rounded(px(10.))
            .border_1()
            .border_color(theme::amber_text().opacity(0.45))
            .bg(theme::raised())
            .child(header)
            .children(action)
            .children(more_than_this)
            .child(h_flex().gap(px(8.)).child(div().flex_1()).child(deny).children(always).child(allow));
        Some(motion::enter(card, SharedString::from(format!("claude-perm-card-{key}")), item_rise(), cx))
    }

    /// The room left and right of the input and the cards above it.
    pub(super) fn side(&self) -> Pixels {
        px(if self.wide { 12. } else { 10. })
    }

    pub(super) fn render_input(&mut self, accent: Hsla, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let questions = self.render_questions(accent, window, cx);
        let permission = self.render_permission(accent, cx);
        let Some(session) = self.sessions.get(self.active) else {
            return div().into_any_element();
        };
        let key = session.key;
        let blank = session.items.is_empty() && !session.running;
        let focused = session.input.read(cx).focus_handle(cx).is_focused(window);
        let placeholder = input_placeholder(session.info.provider, !blank, session.running, self.ctx.chat);
        #[cfg(target_os = "macos")]
        let placeholder = self.dictation_placeholder(key, placeholder, !blank && !session.running, cx);
        if session.placeholder != placeholder {
            session.input.update(cx, |input, cx| input.set_placeholder(placeholder.clone(), window, cx));
            self.sessions[self.active].placeholder = placeholder;
        }
        let session = &self.sessions[self.active];
        // pictures first, as pictures; files and folders below them by name
        let mut pictures = Vec::new();
        let mut chips = Vec::new();
        for (ix, pending) in session.attachments.iter().enumerate() {
            let remove = h_flex()
                .id(("claude-chip-remove", ix))
                .flex_none()
                .size(px(16.))
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .text_color(theme::muted())
                .hover(|style| style.text_color(theme::text()));
            let remove = on_raised(remove, &format!("claude-chip-remove-{key}-{ix}"))
                .child(Icon::new(IconName::Close).xsmall())
                .on_click(cx.listener(move |this, _, _, cx| this.remove_attachment(key, ix, cx)));
            let (attachment, is_dir) = (pending.attachment.clone(), pending.is_dir);
            let what = if pending.thumbnail.is_some() { "Show" } else { "Open" };
            // a click on the picture or name shows it (or opens the file); the ✕ removes it
            let open = ui::press(("claude-chip-open", ix), h_flex())
                .min_w_0()
                .gap(px(6.))
                .when(!is_dir, |open| open.cursor_pointer())
                .explain(format!("{what} {}", pending.name))
                .on_click(cx.listener(move |this, _, window, cx| this.open_attachment(attachment.clone(), is_dir, window, cx)));
            // keyed by name: removing one does not replay the others
            let name = SharedString::from(format!("claude-chip-{key}-{}", pending.name));
            if let Some(image) = &pending.thumbnail {
                let picture = open.child(
                    img(image.clone())
                        .size(px(60.))
                        .rounded(theme::radius())
                        .border_1()
                        .border_color(theme::border_popover())
                        .object_fit(ObjectFit::Cover)
                        .flex_none(),
                );
                let corner = div()
                    .absolute()
                    .top(px(-6.))
                    .right(px(-6.))
                    .rounded_full()
                    .bg(theme::raised())
                    .border_1()
                    .border_color(theme::border_popover())
                    .child(remove);
                pictures.push(motion::enter(div().relative().flex_none().child(picture).child(corner), name, item_rise(), cx));
            } else {
                let icon = match is_dir {
                    true => Icon::new(IconName::Folder).small().text_color(theme::muted()).into_any_element(),
                    false => ui::file_icon(file_icons::for_file(&pending.name)).into_any_element(),
                };
                let chip = h_flex()
                    .h(px(26.))
                    .max_w(px(260.))
                    .pl(px(8.))
                    .pr(px(5.))
                    .gap(px(6.))
                    .rounded(theme::radius())
                    .bg(theme::raised())
                    .child(open.child(icon).child(div().min_w_0().truncate().child(pending.name.clone())))
                    .child(remove);
                chips.push(motion::enter(chip, name, item_rise(), cx));
            }
        }

        let pictures_shown = !pictures.is_empty();
        // How much the pickers say depends on how wide this row was in the last frame. The model
        // is the only one that gives way ("Opus 5…"): the permissions always say what they are.
        let width = self.composer_width.get();
        let roomy = width == px(0.) || width >= composer_roomy();
        let narrow = !roomy && width < composer_narrow();

        // -- model
        let provider = session.info.provider;
        let current = session.info.model.clone();
        let resolved = session.info.resolved_model.clone();
        let effort = session.info.effort.clone();
        let label = logic::picker_label(provider, &self.models(provider), current.as_deref(), resolved.as_deref());
        let cli_version = self.claude_cli_version.clone();
        // the chosen model may be one the Claude Code here is too old for: say so where the
        // model is named, not only in the picker's greyed-out row
        let too_old = (provider == Provider::Claude)
            .then(|| current.as_deref().and_then(|id| api::cli_too_old_for(id, cli_version.as_deref())))
            .flatten();
        let model_tip = match &too_old {
            Some(needed) => format!(
                "{}: {}\nNeeds Claude Code {needed}; this computer has {}. Run \"claude update\".",
                provider.name(),
                label.hint,
                cli_version.as_deref().unwrap_or("an older one")
            ),
            None => format!("{}: {}\n{}", provider.name(), label.hint, logic::effort_hint(provider, effort.as_deref())),
        };
        // a session that has begun stays with its provider: another one opens a new session
        let begun = session.info.id.is_some() || session.running || !session.items.is_empty();

        // the provider: its mark (and name, when there is room)
        let provider_tip = if begun {
            format!("{} session. Another provider opens a new session", provider.cli_name())
        } else {
            format!("{} session. Choose another provider to switch it", provider.cli_name())
        };
        let provider_button = ghost("claude-provider", control_size(), self.provider_open)
            .opens_popover()
            .aria_label(format!("Agent: {}", provider.name()))
            .aria_expanded(self.provider_open)
            .child(provider_mark(provider, px(13.)))
            .when(roomy, |button| button.child(picker_text(provider.name())))
            .child(ui::glyph(assets::ICON_CHEVRON_DOWN, px(9.), theme::muted()))
            .when(!self.provider_open, |button| button.explain(provider_tip));
        let provider_rows = self.provider_open.then(|| {
            let rows = Provider::ALL.into_iter().enumerate().map(|(ix, choice)| {
                // one that can not start is dimmed and says why; the button beside it sets it up
                let (ready, step) = self.agent_ready(choice);
                let why = match ready {
                    Readiness::Ready => None,
                    Readiness::NotSignedIn => Some("Not signed in"),
                    Readiness::NoKey => Some("No API key"),
                    Readiness::NotInstalled => Some("Not installed"),
                };
                let set_up = step.map(|step| {
                    let (button, tip) = match &step {
                        SetupStep::Run(command) => (if ready == Readiness::NotSignedIn { "Sign in" } else { "Install" }, format!("Runs in a terminal tab: {command}")),
                        SetupStep::Open { button, url, .. } => (*button, format!("Opens {url}")),
                    };
                    ui::small_button(("claude-provider-setup", ix), button)
                        .aria_label(format!("{button}: {}", choice.cli_name()))
                        .explain(tip)
                        .text_size(theme::font_small())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // not also a click on the row, which picks the agent
                            cx.stop_propagation();
                            this.set_up_agent(choice, &step, cx);
                        }))
                });
                let id = ("claude-provider-choice", ix);
                let usable = ready.usable();
                // dimmed per part: the button in the row is not
                let line = if usable { ui::menu_row(id, choice == provider) } else { ui::menu_row_disabled(id).opacity(1.) };
                let dim = if usable { 1. } else { 0.45 };
                line.aria_label(why.map_or(choice.cli_name().to_string(), |why| format!("{}, {why}", choice.cli_name())))
                    .child(div().flex_none().opacity(dim).child(provider_mark(choice, px(14.))))
                    .child(div().flex_1().opacity(dim).font_weight(FontWeight::MEDIUM).child(choice.cli_name()))
                    .children(why.map(ui::menu_hint))
                    .children(set_up)
                    .when(choice == provider, |line| line.child(ui::glyph(assets::ICON_CHECK, px(13.), theme::text())))
                    .when(usable, |line| {
                        line.on_click(cx.listener(move |this, _, window, cx| {
                            this.provider_open = false;
                            this.choose(key, choice, Pick::Defaults, window, cx);
                            cx.notify();
                        }))
                    })
            });
            let title = if begun { "Another one opens a new session" } else { "Agent" };
            let about = "Each agent is a program of its own on this computer, with its own account.";
            let missing = self.agents_ready.iter().any(|(_, ready, _)| *ready != Readiness::Ready);
            let checking = self.agents_checking;
            let content = v_flex().w(px(310.)).child(ui::menu_title(title)).children(rows).when(missing, |menu| {
                menu.child(ui::menu_separator()).child(div().px(px(10.)).pb(px(4.)).text_size(theme::font_small()).text_color(theme::muted()).child(about)).child(
                    h_flex().px(px(10.)).pt(px(2.)).pb(px(6.)).child(
                        if checking {
                            ui::busy_small_button("claude-provider-check", "Checking…")
                        } else {
                            ui::small_button("claude-provider-check", "Check again").on_click(cx.listener(|this, _, _, cx| this.check_agents_again(cx)))
                        }
                        .explain("Looks for agents and keys added since")
                        .text_size(theme::font_small()),
                    ),
                )
            });
            popover_surface("claude-provider-surface", self.opened, content, cx)
        });
        let provider_menu = picker_popover(Picker::Provider, Anchor::BottomLeft, self.provider_open, provider_button.into_any_element(), provider_rows, cx);

        // the model of that provider
        let said = [Some(label.main.to_string()), label.detail.as_ref().map(|detail| detail.to_string())].into_iter().flatten().collect::<Vec<_>>().join(" ");
        let model_button = shrinking(ghost("claude-model", control_size(), self.model_open))
            .opens_popover()
            .aria_label(format!("Model: {said}"))
            .aria_expanded(self.model_open)
            .child(picker_text(label.main).when(too_old.is_some(), |text| text.text_color(theme::amber_text())))
            .when(roomy, |button| {
                button.children(label.detail.map(|detail| picker_text(detail).text_color(theme::muted())))
            })
            .child(ui::glyph(assets::ICON_CHEVRON_DOWN, px(9.), theme::muted()))
            .when(!self.model_open, |button| button.explain(model_tip));
        let models = self.models(provider);
        // The models of the provider with a line on what each is for, the older versions folded
        // away under them, and the effort as a bar at the bottom.
        let model_menu = self.model_open.then(|| {
            let mut rows: Vec<AnyElement> = Vec::new();
            let mut row = |label: String, hint: String, id: Option<String>, chosen: bool, usable: bool, cx: &mut Context<Self>| {
                let row_id = SharedString::from(format!("claude-model-choice-{}", id.as_deref().unwrap_or("default")));
                let line = if usable { ui::menu_row(row_id, chosen) } else { ui::menu_row_disabled(row_id) };
                rows.push(
                    line.h_auto()
                        .aria_label(label.clone())
                        .aria_description(hint.clone())
                        .min_h(ui::menu_row_height())
                        .py(px(6.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_weight(FontWeight::MEDIUM).child(label))
                                .when(!hint.is_empty(), |text| text.child(div().text_size(theme::font_small()).text_color(theme::muted()).child(hint))),
                        )
                        .when(chosen, |line| line.child(ui::glyph(assets::ICON_CHECK, px(13.), theme::text())))
                        .when(usable, |line| {
                            line.on_click(cx.listener(move |this, _, window, cx| {
                                this.model_open = false;
                                this.choose(key, provider, Pick::Model(id.clone()), window, cx);
                                cx.notify();
                            }))
                        })
                        .into_any_element(),
                );
            };
            let mut older = Vec::new();
            match provider {
                Provider::Claude => {
                    let effective = Some(current.clone().unwrap_or_else(api::default_claude_model));
                    // A CLI too old for a model refuses it halfway through the turn; the row says
                    // so beforehand and can not be picked.
                    let needed = |id: &Option<String>| id.as_deref().and_then(|id| api::cli_too_old_for(id, cli_version.as_deref()));
                    for family in api::claude_model_families() {
                        for version in family.models {
                            let needed = needed(&version.id);
                            let hint = match &needed {
                                Some(needed) => format!("Needs Claude Code {needed}"),
                                None => logic::model_hint(&family.label).to_string(),
                            };
                            let chosen = version.id == effective;
                            row(format!("{} {}", family.label, version.label), hint, version.id, chosen, needed.is_none(), cx);
                        }
                        older.extend(family.older.into_iter().map(|version| (format!("{} {}", family.label, version.label), version.id)));
                    }
                    if self.older_models {
                        for (label, id) in older.iter().cloned() {
                            let needed = needed(&id);
                            let hint = needed.as_ref().map(|needed| format!("Needs Claude Code {needed}")).unwrap_or_default();
                            let chosen = id == effective;
                            row(label, hint, id, chosen, needed.is_none(), cx);
                        }
                    }
                }
                // the others: a flat list, the Default row named once the CLI reports it
                _ => {
                    for choice in models {
                        let known = choice.id.is_none().then(|| resolved.as_deref().map(logic::friendly_model)).flatten();
                        let chosen = choice.id == current;
                        row(choice.label, known.unwrap_or_default(), choice.id, chosen, true, cx);
                    }
                }
            }
            let unfold = (!older.is_empty() && !self.older_models).then(|| {
                ui::menu_row("claude-model-older", false)
                    .text_color(theme::text_soft())
                    .child(ui::glyph(assets::ICON_CHEVRON_RIGHT, theme::chevron_size(), theme::muted()))
                    .child("Older models")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.older_models = true;
                        cx.notify();
                    }))
            });
            // the levels as parts of one bar, filled up to the current one
            let levels: Vec<_> = api::efforts_for(provider).into_iter().filter(|choice| choice.id.is_some()).collect();
            let has_efforts = !levels.is_empty();
            let at = levels.iter().position(|choice| choice.id == effort);
            let ends = [levels.first(), levels.last()].map(|level| level.map(|level| level.label.clone()).unwrap_or_default());
            let bar = levels.into_iter().enumerate().map(|(ix, choice)| {
                let filled = at.is_some_and(|at| ix <= at);
                let label = choice.label.clone();
                ui::press(("claude-effort", ix), h_flex())
                    .role(Role::RadioButton)
                    .aria_label(format!("Effort: {label}"))
                    .aria_toggled((Some(ix) == at).into())
                    .flex_1()
                    .h(px(18.))
                    .cursor_pointer()
                    .explain(label)
                    .child(div().w_full().h(px(5.)).rounded_full().bg(if filled { theme::text() } else { theme::border_input() }))
                    .on_click(cx.listener(move |this, _, window, cx| this.choose(key, provider, Pick::Effort(choice.id.clone()), window, cx)))
            });
            let effort_block = v_flex()
                .px(px(10.))
                .pt(px(2.))
                .pb(px(4.))
                .gap(px(4.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(div().flex_1().font_weight(FontWeight::MEDIUM).child("Effort"))
                        .when(effort.is_some(), |line| {
                            line.child(
                                ui::clickable("claude-effort-default")
                                    .text_size(theme::font_small())
                                    .text_color(theme::muted())
                                    .hover(|s| s.text_color(theme::text()))
                                    .child("Use default")
                                    .on_click(cx.listener(move |this, _, window, cx| this.choose(key, provider, Pick::Effort(None), window, cx))),
                            )
                        })
                        .child(div().text_size(theme::font_small()).text_color(theme::text_soft()).child(logic::effort_label(effort.as_deref()))),
                )
                .child(h_flex().gap(px(3.)).children(bar))
                .child(h_flex().justify_between().text_size(theme::font_tiny()).text_color(theme::muted()).children(ends));
            let content = v_flex()
                .w(px(256.))
                .child(ui::menu_title("Model"))
                .child(v_flex().id("claude-models").max_h(px(420.)).overflow_y_scroll().children(rows).children(unfold))
                .when(has_efforts, |menu| menu.child(ui::menu_separator()).child(effort_block));
            popover_surface("claude-model-surface", self.opened, content, cx)
        });
        let model = picker_popover(Picker::Model, Anchor::BottomLeft, self.model_open, model_button.into_any_element(), model_menu, cx);

        // -- permissions
        let mode = self.mode_of(&session.info).to_string();
        let full_access = api::is_full_access(&mode);
        let mode_tip = if full_access {
            format!("Full access: {}. Click to change", logic::permission_hint(&mode).to_lowercase())
        } else {
            format!("Permissions for this session: {}", logic::permission_label(&mode))
        };
        let permission_button = ghost("claude-permissions", control_size(), self.permission_open)
            .opens_popover()
            .aria_label(format!("Permissions: {}", logic::permission_label(&mode)))
            .aria_expanded(self.permission_open)
            .when(full_access, |button| button.text_color(theme::red_text()))
            .child(ui::glyph(assets::ICON_SHIELD, px(12.), if full_access { theme::red_text() } else { theme::muted() }))
            .child(div().flex_none().whitespace_nowrap().child(logic::permission_short(&mode)))
            .when(!narrow, |button| button.child(ui::glyph(assets::ICON_CHEVRON_DOWN, px(9.), theme::muted())))
            .when(!self.permission_open, |button| button.explain(mode_tip))
            .into_any_element();
        let permission_menu = self.permission_open.then(|| {
            let default_mode = self.settings.permission_mode_for(provider).to_string();
            let mut rows = Vec::new();
            for (ix, choice) in api::permission_modes_for(provider).into_iter().enumerate() {
                let warn = api::is_full_access(choice.id);
                let label = if choice.id == default_mode {
                    format!("{} (default)", choice.label)
                } else {
                    choice.label.to_string()
                };
                rows.push(
                    ui::menu_row(SharedString::from(format!("claude-permissions-choice-{ix}")), choice.id == mode)
                        .aria_label(label.clone())
                        .aria_description(choice.hint)
                        .h_auto()
                        .py(px(6.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_weight(FontWeight::MEDIUM).when(warn, |text| text.text_color(theme::red_text())).child(label))
                                .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(choice.hint)),
                        )
                        .when(choice.id == mode, |line| line.child(ui::glyph(assets::ICON_CHECK, px(13.), theme::text())))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.permission_open = false;
                            this.set_session_permission_mode(key, choice.id.to_string(), cx);
                        }))
                        .into_any_element(),
                );
            }
            let content = v_flex().w(px(276.)).child(ui::menu_title("Permissions for this session")).children(rows);
            popover_surface("claude-permissions-surface", self.opened, content, cx)
        });
        let permissions = picker_popover(
            Picker::Permissions,
            Anchor::BottomLeft,
            self.permission_open,
            permission_button,
            permission_menu,
            cx,
        );

        // -- how full the context is
        // (Queue and Stop need the room of the bar)
        let usage = self.render_usage(session, roomy || (!session.running && width >= composer_metered()), cx);

        let limit = self.render_limit(session, cx);
        let queue = self.render_queue(session, accent, cx);
        // with the changes next to the conversation, that panel has the tasks
        let todos = if self.beside.changes { None } else { self.render_todos(session, cx) };
        // while a turn runs, Enter (or this) puts the prompt in the queue
        let has_draft =
            !session.input.read(cx).value().trim().is_empty() || !session.attachments.is_empty();
        let queue_button = (session.running && has_draft).then(|| {
            ghost("claude-queue", control_size(), false)
                .child("Queue")
                .explain(format!("Send when {} finishes (Enter)", provider.name()))
                .on_click(cx.listener(move |this, _, window, cx| this.send(key, window, cx)))
        });
        let action = if session.running {
            self.render_stop(key, cx)
        } else {
            // One button for both states, so it eases between them: dim and inert with nothing
            // to send, the accent once there is text or a file.
            let send = h_flex()
                .id("claude-send")
                .size(px(28.))
                .flex_none()
                .justify_center()
                .rounded(px(7.))
                .when(has_draft, |send| send.cursor_pointer());
            let lit = |by: f32| Hsla { l: (accent.l + by).clamp(0., 1.), ..accent };
            let (rest, hover, pressed) = if has_draft {
                (accent, lit(0.06), lit(-0.05))
            } else {
                (hex(CONTROL_BG), hex(CONTROL_BG), hex(CONTROL_BG))
            };
            let fg = motion::ease_colour("claude-send", "fg", if has_draft { theme::on_accent() } else { theme::text_soft() }, window, cx);
            // on hover the arrow lifts a little, as if about to go
            let up = has_draft && self.send_hover;
            let lift = motion::ease_length("claude-send", "lift", px(if up { 2. } else { 0. }), window, cx);
            let hover_view = cx.entity().downgrade();
            ui::fade_on(send, "claude-send", rest, hover).pressed(pressed)
                .aria_label("Send")
                .unusable(!has_draft)
                .on_hover_change(move |hovered, _, cx| {
                    let _ = hover_view.update(cx, |this, cx| {
                        this.send_hover = hovered;
                        cx.notify();
                    });
                })
                .text_color(fg)
                .child(div().relative().top(-lift).child(Icon::new(IconName::ArrowUp).small()))
                .when(has_draft, |send| send.explain("Send (Enter)"))
                .on_click(cx.listener(move |this, _, window, cx| this.send(key, window, cx)))
                .into_any_element()
        };
        let attach = ghost("claude-attach", control_size(), false)
            .w(control_size())
            .px_0()
            .justify_center()
            .child(ui::glyph(assets::ICON_PAPERCLIP, px(14.), theme::muted()))
            .explain("Attach files or images")
            .on_click(cx.listener(|this, _, _, cx| this.pick_files(cx)));
        let paste_view = cx.entity().downgrade();
        let (menu_view, menu_input) = (paste_view.clone(), session.input.clone());

        #[cfg(target_os = "macos")]
        let (dictate, said, talking) = {
            // an agent that works can be stopped while the user talks
            let stop = session.running.then(|| self.render_stop(key, cx));
            (Some(self.render_dictate_button(cx)), self.render_dictation(key, accent, cx), self.render_dictation_bar(key, stop, cx))
        };
        #[cfg(not(target_os = "macos"))]
        let (dictate, said, talking): (Option<AnyElement>, Option<AnyElement>, Option<AnyElement>) = (None, None, None);
        // the border and its glow: red while the microphone is on, whatever has the keyboard
        #[cfg(target_os = "macos")]
        let lit = if self.hears(key) { Some(theme::red()) } else { focused.then_some(accent) };
        #[cfg(not(target_os = "macos"))]
        let lit = focused.then_some(accent);

        let completion = self.render_completion(key, cx);
        // The popup of `@` files and `/` commands sees the input's keys first; a key it has no
        // use for goes on to the input.
        let to_popup = |pressed: CompletionKey| {
            move |this: &mut ClaudePanel, window: &mut Window, cx: &mut Context<ClaudePanel>| {
                if this.completion_key(pressed, window, cx) {
                    cx.stop_propagation();
                }
            }
        };
        let (down, enter, tab, escape) =
            (to_popup(CompletionKey::Down), to_popup(CompletionKey::Enter), to_popup(CompletionKey::Tab), to_popup(CompletionKey::Escape));

        let card = v_flex()
            .flex_none()
            .relative()
            .children(completion)
            .capture_action(cx.listener(move |this, _: &input::MoveDown, window, cx| down(this, window, cx)))
            .capture_action(cx.listener(move |this, action: &input::Enter, window, cx| {
                if !action.shift && !action.secondary {
                    enter(this, window, cx)
                }
            }))
            .capture_action(cx.listener(move |this, _: &input::IndentInline, window, cx| tab(this, window, cx)))
            .capture_action(cx.listener(move |this, _: &input::Escape, window, cx| {
                #[cfg(target_os = "macos")]
                if this.drop_dictation(window, cx) {
                    return cx.stop_propagation();
                }
                escape(this, window, cx)
            }))
            // The cursor leaves the word: draw again, so that the popup goes.
            .capture_action(cx.listener(|this, _: &input::MoveLeft, _, cx| this.completion_moved(cx)))
            .capture_action(cx.listener(|this, _: &input::MoveRight, _, cx| this.completion_moved(cx)))
            .capture_action(cx.listener(|this, _: &input::MoveHome, _, cx| this.completion_moved(cx)))
            .capture_action(cx.listener(|this, _: &input::MoveEnd, _, cx| this.completion_moved(cx)))
            // Up in an empty input edits the last queued prompt, as in the CLI
            .capture_action(cx.listener(move |this, _: &input::MoveUp, window, cx| {
                if this.completion_key(CompletionKey::Up, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                let Some(session) = this.session_mut(key) else {
                    return;
                };
                let empty = session.input.read(cx).value().is_empty() && session.attachments.is_empty();
                let last = session.queue.last().filter(|queued| !queued.editing).map(|queued| queued.id);
                if let (true, Some(id)) = (empty, last) {
                    cx.stop_propagation();
                    this.edit_queued(key, id, window, cx);
                }
            }))
            .mx(self.side())
            .mb(px(match (self.wide, blank) {
                (true, true) => 0.,
                (true, false) => 16.,
                _ => 10.,
            }))
            .border_1()
            .border_color(lit.unwrap_or(theme::border_input()))
            .when_some(lit, |card, lit| {
                card.shadow(vec![BoxShadow { color: lit.opacity(0.16), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(3.), inset: false }])
            })
            .rounded(px(10.))
            .bg(theme::input_bg())
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(accent))
            .when_some(self.notice.clone(), |input, notice| {
                input.child(div().px(px(10.)).pt_2().text_size(theme::font_small()).text_color(theme::amber_text()).child(notice))
            })
            .children(self.render_place(blank, cx))
            .when(pictures_shown, |card| {
                card.child(h_flex().flex_wrap().gap(px(12.)).px(px(12.)).pt(px(14.)).children(pictures))
            })
            .when(!chips.is_empty(), |card| {
                card.child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .px(px(12.))
                        .pt(px(if pictures_shown { 10. } else { 14. }))
                        .text_size(theme::font_small())
                        .text_color(theme::text_soft())
                        .children(chips),
                )
            })
            .child(
                // a new session in agentic mode has room for three lines
                div().pt(px(4.)).px(px(1.)).when(self.wide && blank, |field| field.min_h(px(76.))).child(Textarea::new(&session.input).aria_label("Prompt").text_size(theme::font_size())
                    .appearance(false)
                    .bordered(false)
                    .on_paste(move |item, _, cx| paste_view.update(cx, |this, cx| this.paste(item, cx)).unwrap_or(false))
                    // Draw the menu ourselves, as the editor's; an empty native menu is not shown.
                    .context_menu(move |menu, window, cx| {
                        let at = window.mouse_position();
                        let input = menu_input.clone();
                        menu_view.update(cx, |this, cx| this.open_input_menu(input, at, cx)).ok();
                        menu
                    })),
            )
            .children(said)
            .child(talking.unwrap_or_else(|| {
                h_flex()
                    .relative()
                    .min_w_0()
                    .pt(px(6.))
                    .pl(px(6.))
                    .pr(px(7.))
                    .pb(px(7.))
                    .text_size(theme::font_small())
                    .text_color(theme::text_soft())
                    .child(attach)
                    .child(provider_menu)
                    .child(model)
                    .child(permissions)
                    .child(div().flex_1().min_w(px(4.)))
                    .children(usage)
                    .children(queue_button)
                    .children(dictate)
                    .child(action)
                    .child(self.measure_composer(cx))
                    .into_any_element()
            }));
        match (todos, limit, queue, questions, permission) {
            (None, None, None, None, None) => card.into_any_element(),
            // only the questions card gives way when the panel is too low for all of these
            (todos, limit, queue, questions, permission) => v_flex()
                .min_h_0()
                .children(todos)
                .children(limit)
                .children(queue)
                .children(questions)
                .children(permission)
                .child(card)
                .into_any_element(),
        }
    }

    /// On top of the input of a new session in agentic mode: where it will work.
    fn render_place(&self, blank: bool, cx: &App) -> Option<impl IntoElement> {
        if !self.wide || !blank || self.beside.branches.is_empty() {
            return None;
        }
        let mono = cx.theme().mono_font_family.clone();
        let repos = self.beside.branches.iter().map(|(repo, branch)| {
            h_flex()
                .min_w_0()
                .gap(px(6.))
                .child(div().flex_none().text_color(theme::text_soft()).child(repo.clone()))
                .child(div().min_w_0().truncate().font_family(mono.clone()).text_size(theme::font_tiny()).text_color(theme::muted()).child(branch.clone()))
        });
        Some(
            h_flex()
                .id("claude-place")
                .h(px(34.))
                .px(px(12.))
                .gap(px(14.))
                .overflow_hidden()
                .border_b_1()
                .border_color(theme::border())
                .bg(theme::panel())
                .rounded_t(px(9.))
                .text_size(theme::font_small())
                .child(
                    h_flex()
                        .flex_none()
                        .gap(px(6.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(ui::glyph(assets::ICON_BRANCH, px(13.), theme::muted()))
                        .child(self.ctx.ticket_name.clone()),
                )
                .children(repos),
        )
    }

    /// The last turn failed on a usage limit: when that starts over, and a button to go on by
    /// itself then.
    fn render_limit(&self, session: &Session, cx: &mut Context<Self>) -> Option<AnyElement> {
        let limit = session.limit.as_ref().filter(|_| !session.running)?;
        let key = session.key;
        let at = logic::reset_clock(now_unix(), limit.resets_at);
        let (text, button) = match (limit.over, limit.go_on) {
            (true, _) => (format!("{} has reset", limit.label), "Continue".to_string()),
            (false, true) => (format!("Continues when the {} resets at {at}", limit.label.to_lowercase()), "Cancel".to_string()),
            (false, false) => (format!("{} reached", limit.label), format!("Continue at {at}")),
        };
        let button = ui::small_button("claude-limit-continue", button).on_click(cx.listener(move |this, _, window, cx| {
            let Some(limit) = this.session_mut(key).and_then(|session| session.limit.as_mut()) else {
                return;
            };
            if limit.over {
                this.continue_after_limit(key, window, cx);
            } else {
                limit.go_on = !limit.go_on;
            }
            cx.notify();
        }));
        Some(
            h_flex()
                .id("claude-limit")
                .flex_none()
                .mx(self.side())
                .mb_2()
                .gap(px(8.))
                .min_h(px(34.))
                .pl(px(12.))
                .pr(px(6.))
                .py(px(4.))
                .rounded(px(8.))
                .bg(theme::raised())
                .text_size(theme::font_small())
                .child(div().flex_1().min_w_0().truncate().child(text))
                .child(button)
                .into_any_element(),
        )
    }

    /// The prompts waiting for the running turn, above the input: each can be edited in place,
    /// sent now (stopping the turn) or removed.
    pub(super) fn render_queue(&self, session: &Session, accent: Hsla, cx: &mut Context<Self>) -> Option<AnyElement> {
        if session.queue.is_empty() {
            return None;
        }
        let key = session.key;
        let name = session.info.provider.name();
        let waiting = session.queue.first().is_some_and(|queued| queued.editing) && !session.running;
        // only when it is not simply "after this turn"
        let title = match () {
            _ if session.running => None,
            _ if session.queue_paused && session.turn == 0 => Some("On hold since Tandom was closed. Send now to go on"),
            _ if session.queue_paused && session.limit.as_ref().is_some_and(|limit| limit.go_on) => Some("Sent once the usage limit has reset"),
            _ if session.queue_paused && session.limit.is_some() => Some("On hold: the usage limit was reached"),
            _ if session.queue_paused => Some("On hold: the last turn was stopped or failed. Send now to go on"),
            _ if waiting => Some("Sent once you are done editing"),
            _ => None,
        };
        let text_button = |id: String, label: &'static str| {
            let button = h_flex()
                .id(SharedString::from(id.clone()))
                .flex_none()
                .h(px(20.))
                .px(px(6.))
                .rounded(px(4.))
                .cursor_pointer()
                .text_color(theme::text_soft())
                .hover(|style| style.text_color(theme::text()));
            on_raised(button, &id).child(label)
        };
        let mut rows = Vec::with_capacity(session.queue.len());
        for (place, queued) in session.queue.iter().enumerate() {
            let id = queued.id;
            let files = (!queued.attachments.is_empty()).then(|| {
                let names: Vec<&str> = queued.attachments.iter().map(|pending| pending.name.as_ref()).collect();
                div()
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .truncate()
                    .child(format!("+ {}", names.join(", ")))
            });
            let row = if queued.editing {
                let save = text_button(format!("claude-queued-save-{id}"), "Save")
                    .explain("Save the edit (Enter)")
                    .on_click(cx.listener(move |this, _, window, cx| this.save_queued(key, id, window, cx)));
                let cancel = text_button(format!("claude-queued-cancel-{id}"), "Cancel")
                    .explain("Drop the edit (Escape)")
                    .on_click(cx.listener(move |this, _, window, cx| this.cancel_queued_edit(key, id, window, cx)));
                v_flex()
                    .id(SharedString::from(format!("claude-queued-{id}")))
                    .gap(px(2.))
                    .px(px(4.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(accent)
                    .bg(theme::input_bg())
                    .capture_action(cx.listener(move |this, _: &input::Escape, window, cx| {
                        cx.stop_propagation();
                        this.cancel_queued_edit(key, id, window, cx);
                    }))
                    .child(Textarea::new(&queued.input).aria_label("Prompt in the queue").appearance(false).bordered(false))
                    .children(files)
                    .child(h_flex().justify_end().gap(px(2.)).text_size(theme::font_small()).child(cancel).child(save))
            } else {
                let text = ui::clickable(SharedString::from(format!("claude-queued-text-{id}")))
                    .aria_label(format!("In the queue: {}", queued.text))
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .child(div().truncate().child(queued.text.clone()))
                    .children(files)
                    .explain("Click to edit")
                    .on_click(cx.listener(move |this, _, window, cx| this.edit_queued(key, id, window, cx)));
                // small icon buttons, the colour easing in on hover
                let icon_button = |name: String| {
                    let button = h_flex()
                        .id(SharedString::from(name.clone()))
                        .flex_none()
                        .size(px(24.))
                        .justify_center()
                        .rounded(theme::radius())
                        .cursor_pointer();
                    on_raised(button, &name)
                };
                let edit = icon_button(format!("claude-queued-edit-{id}"))
                    .child(ui::glyph(assets::ICON_PENCIL, px(12.), theme::muted()))
                    .explain("Edit")
                    .on_click(cx.listener(move |this, _, window, cx| this.edit_queued(key, id, window, cx)));
                let now_tip = if session.running {
                    format!("Send now (stops {name} first)")
                } else {
                    "Send now".to_string()
                };
                let now = text_button(format!("claude-queued-now-{id}"), "Send now")
                    .h(px(24.))
                    .px(px(8.))
                    .explain(now_tip)
                    .on_click(cx.listener(move |this, _, window, cx| this.send_queued_now(key, id, window, cx)));
                let remove = icon_button(format!("claude-queued-remove-{id}"))
                    .child(ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted()))
                    .explain("Remove from the queue")
                    .on_click(cx.listener(move |this, _, window, cx| this.remove_queued(key, id, window, cx)));
                h_flex()
                    .id(SharedString::from(format!("claude-queued-{id}")))
                    .gap(px(8.))
                    .min_h(px(34.))
                    .pl(px(12.))
                    .pr(px(6.))
                    .py(px(4.))
                    .rounded(px(8.))
                    .bg(theme::raised())
                    .text_size(theme::font_small())
                    .child(div().flex_none().text_color(theme::muted()).child(if place == 0 { "Next up" } else { "Then" }))
                    .child(text)
                    .child(h_flex().flex_none().gap(px(4.)).child(now).child(edit).child(remove))
            };
            rows.push(motion::enter(row, SharedString::from(format!("claude-queued-{key}-{id}")), item_rise(), cx));
        }
        Some(
            v_flex()
                .flex_none()
                .mx(self.side())
                .mb_2()
                .gap(px(4.))
                .children(title.map(|title| {
                    div()
                        .px(px(2.))
                        .text_size(theme::font_small())
                        .text_color(if session.queue_paused { theme::amber_text() } else { theme::muted() })
                        .child(title)
                }))
                .child(
                    v_flex()
                        .id(SharedString::from(format!("claude-queue-{key}")))
                        .max_h(px(220.))
                        .gap(px(4.))
                        .overflow_y_scroll()
                        .track_scroll(&session.queue_scroll)
                        .children(rows),
                )
                .into_any_element(),
        )
    }
}

impl ClaudePanel {
    /// The button left of Send that shows how full the context is and the most used usage
    /// limit, with a popover that has all of them. `None` while neither is known.
    pub(super) fn render_usage(
        &self,
        session: &Session,
        metered: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Codex does not report it
        let context = session.context.as_ref()?;
        let window = cx.try_global::<ClaudeUsage>().and_then(|usage| logic::context_window(context.model.as_deref(), &usage.windows));
        let fraction = logic::fraction(context.tokens, window);
        let line = context_line(context, window, fraction);
        let text = match fraction {
            Some(f) => logic::percent(f),
            None => logic::compact_tokens(context.tokens),
        };
        let button = ghost("claude-usage", control_size(), self.usage_open)
            .gap(px(6.))
            .when(metered, |button| button.children(fraction.map(|f| meter(f, px(26.)).flex_none())))
            .child(div().flex_none().text_color(level_color(fraction.unwrap_or(0.), theme::muted())).child(text))
            .when(!self.usage_open, |button| button.explain(format!("Context: {line}")))
            .into_any_element();
        let menu = self.usage_open.then(|| {
            let content = v_flex().w(px(260.)).pb_1().child(popover_title("Context")).child(
                v_flex()
                    .px_2()
                    .gap(px(6.))
                    .children(fraction.map(|f| meter(f, relative(1.))))
                    .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(line)),
            );
            popover_surface("claude-usage-surface", self.opened, content, cx)
        });
        Some(picker_popover(Picker::Usage, Anchor::BottomRight, self.usage_open, button, menu, cx).into_any_element())
    }
}

/// "22.6k of 1M tokens (2%)", or "22.6k tokens" while the model's window is not known.
pub(super) fn context_line(context: &ContextFill, window: Option<u64>, fraction: Option<f64>) -> String {
    match (window, fraction) {
        (Some(window), Some(fraction)) => format!(
            "{} of {} tokens ({})",
            logic::compact_tokens(context.tokens),
            logic::compact_tokens(window),
            logic::percent(fraction)
        ),
        _ => format!("{} tokens", logic::compact_tokens(context.tokens)),
    }
}

/// A thin bar filled to `fraction`: grey, amber when it gets full, red when it is nearly full.
/// Not in the accent colour, which may itself be amber.
pub(crate) fn meter(fraction: f64, width: impl Into<Length>) -> Div {
    bar(fraction, width, level_color(fraction, theme::text_soft()))
}

fn bar(fraction: f64, width: impl Into<Length>, fill: Hsla) -> Div {
    div()
        .w(width.into())
        .h(px(4.))
        .rounded_full()
        .bg(hex(CONTROL_BG))
        .overflow_hidden()
        .child(div().h_full().rounded_full().bg(fill).w(relative(fraction.clamp(0., 1.) as f32)))
}

/// `normal`, or amber / red once a fraction gets worrying.
pub(super) fn level_color(fraction: f64, normal: Hsla) -> Hsla {
    match logic::level(fraction) {
        logic::Level::Normal => normal,
        logic::Level::Warning => theme::amber_text(),
        logic::Level::Critical => theme::red_text(),
    }
}

/// What the shape of a session says: working, waiting for an answer, or how its last turn ended
/// until it was seen.
pub(super) fn status_of(session: &Session) -> ui::Status {
    match session.mark {
        _ if session.waits_for_user() => ui::Status::NeedsYou,
        _ if session.running => ui::Status::Working,
        Some(Mark::Done) => ui::Status::Done,
        Some(Mark::Attention) => ui::Status::NeedsYou,
        Some(Mark::Error) => ui::Status::Failed,
        None => ui::Status::Idle,
    }
}

/// `normal`, or orange / red once a usage limit is nearly used up.
fn limit_color(used: f64, normal: Hsla) -> Hsla {
    match logic::limit_level(used) {
        logic::Level::Normal => normal,
        logic::Level::Warning => theme::limit_orange(),
        logic::Level::Critical => theme::limit_red(),
    }
}

/// The two circles of the usage limits: the 5 hours around the week (or month). A circle shows
/// the fullest one, as a model can have a limit of its own.
pub(crate) fn limit_rings(limits: &[RateWindow], size: Pixels) -> ui::Rings {
    let part = |ring: usize| {
        let used = limits.iter().filter(|w| logic::limit_ring(&w.kind) == Some(ring)).filter_map(|w| w.utilization).reduce(f64::max).unwrap_or(0.);
        (used, limit_color(used, theme::text()))
    };
    ui::rings("limit-rings", [part(0), part(1)], size)
}

/// The usage limits, one under the other: which circle it is, how much is used and left, and
/// when it starts over.
pub(crate) fn limit_rows(limits: &[RateWindow]) -> Vec<Div> {
    let now = now_unix();
    let row = |(ix, window): (usize, &RateWindow)| {
        let used = window.utilization;
        let (on, off) = ((1., theme::text()), (0., theme::muted()));
        let circle = logic::limit_ring(&window.kind).map(|ring| if ring == 0 { [on, off] } else { [off, on] });
        let left = match window.status.as_deref() {
            Some("rejected") => Some("Limit reached".to_string()),
            _ => used.map(|u| format!("{} left", logic::percent_left(u))),
        };
        v_flex()
            .px(px(8.))
            .py(px(8.))
            .gap(px(6.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .children(circle.map(|parts| ui::rings(ui::eid("limit-mark", ix), parts, px(14.))))
                    .child(div().flex_1().min_w_0().truncate().child(logic::limit_label(&window.kind)))
                    .children(used.map(|u| {
                        let color = limit_color(u, theme::text());
                        div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(color).child(format!("{} used", logic::percent(u)))
                    })),
            )
            .children(used.map(|u| bar(u, relative(1.), limit_color(u, theme::text_soft()))))
            .child(
                h_flex()
                    .justify_between()
                    .gap(px(8.))
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .children(left)
                    .children(window.resets_at.map(|at| logic::resets_line(now, at))),
            )
    };
    limits.iter().enumerate().map(row).collect()
}

/// A picker under the input as a popover above its button.
pub(super) fn picker_popover(
    picker: Picker,
    anchor: Anchor,
    open: bool,
    button: AnyElement,
    menu: Option<AnyElement>,
    cx: &mut Context<ClaudePanel>,
) -> Popover {
    let id = match picker {
        Picker::Permissions => "claude-permissions-popover",
        Picker::Usage => "claude-usage-popover",
        Picker::Model => "claude-model-popover",
        Picker::Provider => "claude-provider-popover",
    };
    // the name of a model may be cut, what the others say may not
    let place = match picker {
        Picker::Model => StyleRefinement::default().flex_shrink(1.).min_w_0(),
        _ => StyleRefinement::default().flex_none(),
    };
    Popover::new(id)
        .anchor(anchor)
        .appearance(false)
        .open(open)
        .trigger_style(place)
        .on_open_change(cx.listener(move |this, open: &bool, _, cx| this.open_picker(picker, *open, cx)))
        .trigger(ui::MenuTrigger(button))
        .children(menu)
}

/// Claude's orange, for its mark.
pub(crate) const CLAUDE_MARK: u32 = 0xd97757;

/// The asset path of a provider's mark.
pub(crate) fn provider_mark_path(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => assets::ICON_CLAUDE,
        Provider::Codex => assets::ICON_OPENAI,
        Provider::Copilot => assets::ICON_COPILOT,
        Provider::DeepSeek => assets::ICON_DEEPSEEK,
        Provider::Kimi => assets::ICON_KIMI,
        Provider::Antigravity => assets::ICON_ANTIGRAVITY,
    }
}

/// The colour a provider's mark is drawn in.
pub(crate) fn provider_mark_colour(provider: Provider) -> Hsla {
    match provider {
        Provider::Claude => hex(CLAUDE_MARK),
        _ => theme::text(),
    }
}

/// A provider's mark (Claude's, OpenAI's) at `size`.
pub(crate) fn provider_mark(provider: Provider, size: Pixels) -> Svg {
    ui::glyph(provider_mark_path(provider), size, provider_mark_colour(provider))
}

/// A picker button that may shrink: its texts truncate.
pub(super) fn shrinking<E: Styled>(button: E) -> E {
    button.flex_shrink(1.).min_w_0().overflow_hidden()
}

/// A text on a picker button; cut with "…" when the button is too narrow.
pub(super) fn picker_text(text: impl Into<SharedString>) -> Div {
    div().min_w_0().truncate().child(text.into())
}

pub(super) fn popover_title(text: &'static str) -> impl IntoElement {
    div().px_2().pt_1().pb(px(6.)).text_size(theme::font_small()).text_color(theme::text_soft()).child(text)
}

/// The last part of a path as the tool row shows it ("routes/api.php" gives "api.php").
pub(super) fn last_part(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
