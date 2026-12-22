//! Drawing the panel: the header, session tabs, conversation, input and its pickers and
//! popovers. The items of a conversation are drawn in `transcript.rs`.

use super::*;

/// How wide the conversation and input get in agentic (wide) mode: narrower than the content
/// area so lines stay readable, like a regular chat app rather than a stretched sidebar.
pub(super) fn wide_column() -> Pixels { px(760.) }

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
            let conversation = self.render_conversation(accent, window, cx);
            if self.wide {
                (centered_column(conversation, true), Some(centered_column(input, false)))
            } else {
                (conversation, Some(input))
            }
        };
        v_flex()
            .id("claude-panel")
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.hovered != *hovered {
                    this.hovered = *hovered;
                    cx.notify();
                }
            }))
            .size_full()
            .min_w_0()
            // Its own background, so it must round like the island it sits in (the island's
            // `overflow_hidden` clips to a rectangle, not to the rounded corners). In wide mode
            // there is no island: the panel fills the content area and blends into it instead.
            .when(self.wide, |panel| panel.bg(theme::ground()))
            .when(!self.wide, |panel| panel.bg(theme::panel()).rounded(theme::radius_panel()).overflow_hidden())
            .text_color(theme::text())
            .text_size(theme::font_size())
            .font_family(cx.theme().font_family.clone())
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.attach_paths(paths.paths().to_vec(), cx);
            }))
            .relative()
            .child(self.render_header(window, cx))
            .child(self.render_tabs(accent, window, cx))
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
    let button = h_flex().id(id).flex_none().h(height).px_2().gap(px(5.)).rounded(px(6.)).cursor_pointer();
    ui::fade_on(button, id, rest, hover).pressed(pressed)
}

/// A row or small button on a raised surface (a popover, a chip): hovers to `CONTROL_BG`.
pub(super) fn on_raised(element: Stateful<Div>, key: &str) -> ui::Fade {
    let hover = hex(CONTROL_BG);
    ui::fade_on(element, SharedString::from(key.to_string()), motion::clear(hover), hover).pressed(hex(CONTROL_PRESSED))
}

pub(super) fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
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

impl ClaudePanel {
    /// The provider's name, and the hide button on the right. As in PhpStorm, that button only
    /// shows while the pointer is over the panel; it keeps its place when hidden, so nothing
    /// moves when it appears (History lives in the tab strip for the same reason). Agentic
    /// (wide) mode has no hide button: the conversation is all there is to show.
    pub(super) fn render_header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reveal = crate::collapse::reveal("claude-hide-reveal", self.hovered, window, cx);
        let hide_button = ghost("claude-hide", theme::tab_height(), false)
            .w(theme::tab_height())
            .px_0()
            .justify_center()
            .child(ui::glyph(assets::ICON_PANEL_RIGHT_CLOSE, theme::icon_size(), theme::muted()))
            .tooltip(tip("Hide"))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(ClaudePanelEvent::Hide)));
        let hide_button = crate::collapse::revealed(hide_button, reveal);
        h_flex()
            .h(px(36.))
            .flex_none()
            .gap_1()
            .pl_3()
            .pr(px(6.))
            .child(
                h_flex()
                    .flex_1()
                    .gap(px(6.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(provider_mark(self.active_provider(), px(14.)))
                    .child(self.active_provider().name()),
            )
            .when(!self.wide, |header| header.child(hide_button))
    }

    /// The clock right of "+" in the tab strip: earlier sessions in this ticket, in a popover.
    pub(super) fn render_history_button(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let button = ghost("claude-history", theme::tab_height(), self.history_open)
            .w(theme::tab_height())
            .px_0()
            .justify_center()
            .child(ui::glyph(assets::ICON_HISTORY, theme::icon_size(), theme::text_soft()))
            .when(!self.history_open, |button| button.tooltip(tip("History")))
            .into_any_element();
        let history = self.history_open.then(|| {
            let content = self.render_history(cx);
            popover_surface("claude-history-surface", self.opened, content, cx)
        });
        Popover::new("claude-history-popover")
            .anchor(Anchor::TopRight)
            .appearance(false)
            .open(self.history_open)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| this.open_history(*open, cx)))
            .trigger(ui::MenuTrigger(button))
            .children(history)
    }

    pub(super) fn render_history(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_unix();
        let mut rows = Vec::with_capacity(self.history.len());
        for (ix, past) in self.history.iter().enumerate() {
            let open = self.sessions.iter().any(|s| s.info.id.as_deref() == Some(past.id.as_str()));
            let chosen = past.clone();
            let row =
                h_flex().id(("claude-history-row", ix)).h(px(30.)).px_2().gap_3().rounded(px(5.)).cursor_pointer();
            rows.push(
                on_raised(row, &format!("claude-history-row-{ix}"))
                    .child(div().flex_1().min_w_0().truncate().child(SharedString::from(past.title.clone())))
                    .child(provider_mark(past.provider, px(12.)))
                    .child(div().flex_none().text_size(theme::font_small()).text_color(theme::muted()).child(if open {
                        "open".to_string()
                    } else {
                        logic::ago(now, past.modified_unix)
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_past(chosen.clone(), window, cx)))
                    .into_any_element(),
            );
        }
        let empty = if !self.history_loaded {
            Some("Looking for earlier sessions…")
        } else if self.history.is_empty() {
            Some("No earlier sessions of Claude Code or Codex in this worktree.")
        } else {
            None
        };
        v_flex()
            .w(px(360.))
            .child(popover_title("Earlier sessions in this worktree"))
            .when_some(empty, |list, text| list.child(div().px_2().py_1().text_color(theme::muted()).child(text)))
            .child(v_flex().id("claude-history-list").max_h(px(320.)).overflow_y_scroll().children(rows))
    }

    pub(super) fn render_tabs(&mut self, accent: Hsla, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let history = self.render_history_button(cx);
        let active = self.active;
        // which provider a tab talks to is only worth saying when the ticket has both
        let mixed = self.sessions.iter().any(|session| session.info.provider != self.sessions[0].info.provider);
        let mut tabs = Vec::with_capacity(self.sessions.len());
        for (ix, session) in self.sessions.iter().enumerate() {
            let key = session.key;
            let selected = ix == active;
            let group = SharedString::from(format!("claude-tab-{key}"));
            let raised = theme::raised();
            let (rest, hover, pressed) =
                if selected { (raised, raised, raised) } else { (motion::clear(theme::hover()), theme::hover(), hex(PRESSED)) };
            let tab = h_flex()
                .id(SharedString::from(format!("claude-tab-{key}")))
                .group(group.clone())
                .flex_none()
                .h(theme::tab_height())
                .max_w(session_tab_max())
                .pl(px(10.))
                .pr(px(4.))
                .gap(px(4.))
                .rounded(px(6.))
                .overflow_hidden()
                .cursor_pointer()
                .when(!selected, |tab| tab.text_color(theme::text_soft()));
            let close = h_flex()
                .id(("claude-tab-close", key as usize))
                .flex_none()
                .size(px(16.))
                .justify_center()
                .rounded(px(4.))
                .text_color(theme::muted())
                .hover(|style| style.text_color(theme::text()))
                .when(!selected, |close| close.invisible().group_hover(group.clone(), |style| style.visible()));
            let close = on_raised(close, &format!("claude-tab-close-{key}"))
                .child(Icon::new(IconName::Close).xsmall())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.request_close(key, window, cx);
                }));
            // The status dot, as on PhpStorm's tool window tabs: blue and pulsing while Claude
            // works, then green (done), amber (needs you) or red (error) until the tab is seen.
            let dot = div().flex_none().size(px(7.)).rounded_full();
            let dot = if session.running {
                Some(motion::pulse_dot(px(7.), hex(STATUS_RUNNING)).into_any_element())
            } else {
                session.mark.map(|mark| {
                    let name = session.info.provider.name();
                    let (colour, tip_text) = match mark {
                        Mark::Done => (theme::GREEN, format!("{name} finished")),
                        Mark::Attention => (theme::AMBER, format!("{name} needs you")),
                        Mark::Error => (theme::RED, format!("{name} stopped with an error")),
                    };
                    dot.id(("claude-tab-mark", key as usize)).bg(hex(colour)).tooltip(tip(tip_text)).into_any_element()
                })
            };
            tabs.push(
                ui::fade_on(tab, group.clone(), rest, hover).pressed(pressed)
                    .children(dot)
                    .when(mixed, |tab| tab.child(provider_mark(session.info.provider, px(11.))))
                    .child(div().min_w_0().truncate().child(tab_title(&session.info)))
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
                .left(left + scrolled)
                .top(tab.bottom() - strip.top() - px(2.))
                .w(width)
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
            let button = h_flex()
                .id(id)
                .flex_none()
                .h(px(20.))
                .w(px(18.))
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .bg(panel)
                .text_color(theme::text_soft())
                .child(Icon::new(if left { IconName::ChevronLeft } else { IconName::ChevronRight }).xsmall())
                .tooltip(tip(if left { "Earlier tabs" } else { "More tabs" }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.scroll_tabs_by(if left { tab_scroll_step() } else { -tab_scroll_step() }, cx)
                }))
                .test_support();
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
            .h(px(34.))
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
            .child(
                ghost("claude-new-session", theme::tab_height(), false)
                    .w(theme::tab_height())
                    .px_0()
                    .justify_center()
                    .text_color(theme::text_soft())
                    .child(Icon::new(IconName::Plus).small())
                    .tooltip(tip("New session in this tab"))
                    .on_click(cx.listener(|this, _, window, cx| this.new_session(window, cx))),
            )
            .child(
                ghost("claude-new-tab", theme::tab_height(), false)
                    .w(theme::tab_height())
                    .px_0()
                    .justify_center()
                    .child(ui::glyph(assets::ICON_SPLIT, theme::icon_size(), theme::text_soft()))
                    .tooltip(tip("New tab"))
                    .on_click(cx.listener(|this, _, window, cx| this.new_tab(window, cx))),
            )
            .child(history)
    }

    /// An invisible element that keeps [`ClaudePanel::composer_width`] up to date: the row under
    /// the input is measured after layout, and the panel renders again when that changed what
    /// the pickers can show.
    pub(super) fn measure_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.composer_width.clone();
        let view = cx.entity_id();
        canvas(
            move |bounds, _, cx| {
                let tier = |w: Pixels| (w == px(0.) || w >= composer_roomy(), w < composer_narrow());
                let before = width.replace(bounds.size.width);
                if tier(before) != tier(bounds.size.width) {
                    cx.notify(view);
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
        let Some(session) = self.sessions.get(self.active) else {
            return div().flex_1().into_any_element();
        };
        let key = session.key;
        let provider = session.info.provider;
        let name = provider.name();
        if !self.history_loaded && !self.history_loading {
            self.history_loading = true;
            let cwd = self.ctx.ticket_dir.clone();
            cx.spawn(async move |this, cx| {
                let found = cx.background_spawn(async move { api::list_past_sessions(&cwd) }).await;
                this.update(cx, |this, cx| {
                    this.history = found;
                    this.history_loaded = true;
                    this.history_loading = false;
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let repos = logic::repo_list(&self.ctx.repo_names);
        // What it may do on its own right now, so nobody is surprised by edits it makes
        // without asking (the default) or by Full access.
        let mode = self.mode_of(&session.info);
        let permission = api::permission_modes_for(provider).into_iter().find(|choice| choice.id == mode).map(|choice| {
            let full = api::is_full_access(&mode);
            div()
                .mt(px(2.))
                .text_size(theme::font_small())
                .text_color(if full { theme::red_text() } else { theme::muted() })
                .child(format!("Permissions: {}. {}. Change it with the shield under the input.", choice.label, choice.hint))
        });
        let hero = v_flex()
            .items_center()
            .gap(px(6.))
            .text_center()
            .child(provider_mark(provider, px(22.)))
            .child(div().mt(px(4.)).font_weight(FontWeight::SEMIBOLD).child(format!("Ask {name} about this worktree")))
            .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(format!(
                "It works in this worktree and can read and edit {repos}. Switch between Claude and Codex with the button under the input."
            )))
            .children(permission);

        let explain: SharedString = if self.ctx.repo_names.len() > 1 {
            format!("Explain how {repos} fit together: how they talk to each other and where the main parts live.").into()
        } else {
            "Explain how this code is organised and where the main parts live.".into()
        };
        let mut starters: Vec<AnyElement> = Vec::new();
        let row = |id: SharedString, icon: &'static str, label: SharedString, hint: Option<String>| {
            h_flex()
                .id(id)
                .h(px(28.))
                .px(px(8.))
                .gap(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|row| row.bg(theme::hover()))
                .child(ui::glyph(icon, px(14.), theme::muted()))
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
        for (ix, (icon, label, prompt)) in prompts.into_iter().enumerate().filter(|(ix, _)| self.has_git || *ix != 0) {
            starters.push(
                row(SharedString::from(format!("claude-starter-{ix}")), icon, label.into(), None)
                    .on_click(cx.listener(move |this, _, window, cx| this.use_starter(key, prompt.clone(), window, cx)))
                    .test_support()
                    .into_any_element(),
            );
        }
        let latest = self
            .history
            .iter()
            .find(|past| !self.sessions.iter().any(|open| open.info.id.as_deref() == Some(past.id.as_str())))
            .cloned();
        if let Some(past) = latest {
            let label = format!("Resume \u{201c}{}\u{201d}", past.title);
            let hint = logic::ago(now_unix(), past.modified_unix);
            starters.push(
                row("claude-starter-resume".into(), assets::ICON_HISTORY, label.into(), Some(hint))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_past(past.clone(), window, cx)))
                    .test_support()
                    .into_any_element(),
            );
        }
        let starters = v_flex()
            .gap(px(4.))
            // in line with the input above it, which keeps its own side margins
            .when(input.is_some(), |starters| starters.mx_2())
            .child(div().text_size(theme::font_small()).text_color(theme::muted()).child("Start with"))
            .child(v_flex().p(px(4.)).border_1().border_color(theme::border()).rounded(px(6.)).children(starters));

        v_flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .px_4()
            // In a low panel this scrolls. The margins centre it, not `justify_center`: that
            // would push the top out over the tabs.
            .id("claude-empty")
            .overflow_y_scroll()
            .child(v_flex().flex_none().my_auto().w_full().max_w(px(560.)).gap(px(18.)).child(hero).children(input).child(starters))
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

    pub(super) fn render_conversation(&mut self, accent: Hsla, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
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
        let running = session.running.then(|| {
            let label =
                if session.stop_requested { "Stopping…".to_string() } else { format!("{name} is working…") };
            // how long it has run and what it cost so far
            let took = session.turn_started.map(|at| logic::clock(at.elapsed()));
            let tokens = logic::tokens_line(session.turn_tokens.0, session.turn_tokens.1);
            let stats = [took, tokens].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            (label, stats)
        });
        let card_rows = Self::agent_card_rows(session);
        let card_room = (!card_rows.is_empty()).then(|| agents::card_height(card_rows.len(), self.agents_folded));
        let messages = session.items.len();
        let list_state = session.list.clone();
        let panel = cx.entity().downgrade();
        let row_mono = mono.clone();
        // Only the rows on screen are built, each when the list lays it out: a long conversation
        // costs no more to draw than a short one (a streamed answer redraws it many times a second).
        let rows = list(list_state.clone(), move |ix, window, cx| {
            // the gaps between the rows and the padding around them, as a column with a gap would
            let row = div().w_full().flex().flex_col().pl_3().pr(px(16.)).map(|row| if ix == 0 { row.pt_3() } else { row.pt(px(10.)) });
            if ix == messages {
                // the end: the running line, then room for the end to scroll out from under the card
                if running.is_none() && card_room.is_none() {
                    return div().w_full().pb_3().into_any_element();
                }
                let line = running.as_ref().map(|(label, stats)| {
                    let dots = (0..3).map(|_| motion::pulse_dot(px(5.), accent));
                    h_flex()
                        .gap_2()
                        .text_color(theme::muted())
                        .text_size(theme::font_small())
                        .child(h_flex().gap(px(3.)).children(dots.collect::<Vec<_>>()))
                        .child(label.clone())
                        .when(!stats.is_empty(), |line| line.child(div().text_color(theme::muted()).font_family(row_mono.clone()).child(stats.clone())))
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
                let weak = cx.entity().downgrade();
                let Session { items, entered, .. } = this.session_mut(key)?;
                Some(render_item(key, ix, items.get(ix)?, &row_mono, accent, &weak, entered, window, cx))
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
        let card = self.render_agents_card(key, card_rows, accent, &mono, cx);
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
        let verb = SharedString::from(row.line.verb.clone());
        let detail = SharedString::from(row.line.detail.clone());
        let is_file = row.line.is_file;
        let file_name = last_part(&row.line.detail).to_string();

        // -- the header: who asks, and how many calls wait when more than one
        let header = h_flex()
            .gap_2()
            .min_w_0()
            .child(motion::pulse_dot(px(6.), theme::amber_text()))
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{} needs your permission", provider.name())),
            )
            .child(div().flex_1())
            .when(more > 0, |head| {
                head.child(
                    div()
                        .flex_none()
                        .text_size(theme::font_small())
                        .text_color(theme::muted())
                        .child(format!("1 of {}", more + 1)),
                )
            });

        // -- what it wants to do: the tool's verb and its target, as the row shows them
        let action = h_flex()
            .gap_2()
            .px(px(8.))
            .py(px(7.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme::border())
            .bg(theme::input_bg())
            .text_size(theme::font_small())
            .child(div().flex_none().text_color(theme::amber_text()).font_weight(FontWeight::MEDIUM).child(verb))
            .when(is_file, |line| line.child(ui::file_icon(file_icons::for_file(&file_name))))
            .child(div().flex_1().min_w_0().truncate().font_family(mono).child(detail));

        // -- Deny (quiet) and Allow (accent), as the questions card's Skip and Send
        let deny_id = format!("claude-perm-deny-{key}");
        let deny_request = request_id.clone();
        let deny = on_raised(
            h_flex().id(SharedString::from(deny_id.clone())).h(control_size()).px_3().rounded(px(5.)).cursor_pointer(),
            &deny_id,
        )
        .text_color(theme::muted())
        .child("Deny")
        .on_click(cx.listener(move |this, _, _, cx| this.respond_permission(key, deny_request.clone(), false, cx)));

        let allow_id = format!("claude-perm-allow-{key}");
        let lit = |by: f32| Hsla { l: (accent.l + by).clamp(0., 1.), ..accent };
        let allow = crate::ui::fade_on(
            h_flex().id(SharedString::from(allow_id.clone())).h(control_size()).px_3().rounded(px(5.)).cursor_pointer(),
            allow_id.clone(),
            accent,
            lit(0.06),
        )
        .pressed(lit(-0.05))
        .text_color(theme::on_accent())
        .font_weight(FontWeight::SEMIBOLD)
        .child("Allow")
        .on_click(cx.listener(move |this, _, _, cx| this.respond_permission(key, request_id.clone(), true, cx)));

        let card = v_flex()
            .flex_none()
            .mx_2()
            .mb_2()
            .p(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme::amber_text().opacity(0.55))
            .bg(theme::raised())
            .child(header)
            .child(action)
            .child(h_flex().gap(px(6.)).text_size(theme::font_small()).child(div().flex_1()).child(deny).child(allow));
        Some(motion::enter(card, SharedString::from(format!("claude-perm-card-{key}")), item_rise(), cx))
    }

    pub(super) fn render_input(&mut self, accent: Hsla, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let questions = self.render_questions(accent, window, cx);
        let permission = self.render_permission(accent, cx);
        let Some(session) = self.sessions.get(self.active) else {
            return div().into_any_element();
        };
        let key = session.key;
        let mut chips = Vec::with_capacity(session.attachments.len());
        for (ix, pending) in session.attachments.iter().enumerate() {
            let picture = match &pending.thumbnail {
                Some(image) => img(image.clone())
                    .size(px(18.))
                    .rounded(px(3.))
                    .object_fit(ObjectFit::Cover)
                    .flex_none()
                    .into_any_element(),
                None if pending.is_dir => {
                    Icon::new(IconName::Folder).small().text_color(theme::muted()).into_any_element()
                }
                None => ui::file_icon(file_icons::for_file(&pending.name)).into_any_element(),
            };
            let remove = h_flex()
                .id(("claude-chip-remove", ix))
                .flex_none()
                .size(px(16.))
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .text_color(theme::muted())
                .hover(|style| style.text_color(theme::text()));
            let remove = on_raised(remove, &format!("claude-chip-remove-{key}-{ix}"))
                .child(Icon::new(IconName::Close).xsmall())
                .on_click(cx.listener(move |this, _, _, cx| this.remove_attachment(key, ix, cx)));
            let (attachment, is_dir) = (pending.attachment.clone(), pending.is_dir);
            let what = if pending.thumbnail.is_some() { "Show" } else { "Open" };
            // a click on the picture or name shows it (or opens the file); the ✕ removes it
            let open = h_flex()
                .id(("claude-chip-open", ix))
                .min_w_0()
                .gap(px(6.))
                .when(!is_dir, |open| open.cursor_pointer())
                .tooltip(tip(format!("{what} {}", pending.name)))
                .child(picture)
                .child(div().min_w_0().truncate().child(pending.name.clone()))
                .on_click(cx.listener(move |this, _, window, cx| this.open_attachment(attachment.clone(), is_dir, window, cx)));
            let chip = h_flex()
                .h(control_size())
                .max_w(px(220.))
                .pl(if pending.thumbnail.is_some() { px(3.) } else { px(6.) })
                .pr(px(4.))
                .gap(px(6.))
                .rounded(px(5.))
                .bg(theme::raised())
                .child(open)
                .child(remove);
            // keyed by name: removing one chip does not replay the others
            chips.push(motion::enter(
                chip,
                SharedString::from(format!("claude-chip-{key}-{}", pending.name)),
                item_rise(),
                cx,
            ));
        }

        // How much the pickers say depends on how wide this row was in the last frame.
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
        let view = cx.entity();

        // the provider: its mark (and name, when there is room)
        let provider_tip = if begun {
            format!("{} session. Another provider opens a new session", provider.cli_name())
        } else {
            format!("{} session. Choose another provider to switch it", provider.cli_name())
        };
        let provider_button = shrinking(ghost("claude-provider", control_size(), self.provider_open))
            .child(provider_mark(provider, px(13.)))
            .when(roomy, |button| button.child(picker_text(provider.name())))
            .child(Icon::new(IconName::ChevronDown).xsmall().flex_none())
            .when(!self.provider_open, |button| button.tooltip(tip(provider_tip)));
        let provider_menu = ui::MenuTrigger(provider_button)
            .dropdown_menu_with_anchor(Anchor::BottomLeft, {
                let view = view.clone();
                move |menu, window, _| {
                    let menu = menu.min_w(px(180.)).check_side(Side::Right);
                    let menu = if begun { menu.label("Another one opens a new session") } else { menu };
                    Provider::ALL.into_iter().fold(menu, |menu, choice| {
                        let icon =
                            Icon::empty().path(provider_mark_path(choice)).text_color(provider_mark_colour(choice));
                        menu.item(
                            PopupMenuItem::new(choice.cli_name()).icon(icon).checked(choice == provider).on_click(
                                window.listener_for(&view, move |this: &mut ClaudePanel, _, window, cx| {
                                    this.choose(key, choice, Pick::Defaults, window, cx)
                                }),
                            ),
                        )
                    })
                }
            })
            .on_open_change({
                let view = view.downgrade();
                move |open: &bool, _, cx| {
                    let open = *open;
                    view.update(cx, |this, cx| {
                        this.provider_open = open;
                        cx.notify();
                    })
                    .ok();
                }
            });

        // the model of that provider
        let model_button = shrinking(ghost("claude-model", control_size(), self.model_open))
            .child(picker_text(label.main).when(too_old.is_some(), |text| text.text_color(theme::amber_text())))
            .when(roomy, |button| {
                button.children(label.detail.map(|detail| picker_text(detail).text_color(theme::muted())))
            })
            .child(Icon::new(IconName::ChevronDown).xsmall().flex_none())
            .when(!self.model_open, |button| button.tooltip(tip(model_tip)));
        let models = self.models(provider);
        // Like PhpStorm's picker, each model reads as one row with its full name and the Claude
        // mark, grouped under a family heading, the current one ticked; the effort sits at the
        // bottom as a nested dropdown of its own.
        let model = ui::MenuTrigger(model_button)
            .dropdown_menu_with_anchor(Anchor::BottomLeft, {
                let view = view.clone();
                move |menu, window, cx| {
                    let pick = |pick: Pick| {
                        window.listener_for(&view, move |this: &mut ClaudePanel, _, window, cx| {
                            this.choose(key, provider, pick.clone(), window, cx)
                        })
                    };
                    let menu = menu.min_w(px(200.));
                    let menu = match provider {
                        // Claude: a concrete version under each family heading, named in full and
                        // marked, the latest ticked when the session names none
                        Provider::Claude => {
                            let effective = match current.clone() {
                                Some(id) => Some(id),
                                None => Some(api::LATEST_CLAUDE_MODEL.to_string()),
                            };
                            api::claude_model_families().into_iter().enumerate().fold(menu, |menu, (i, family)| {
                                let name = family.label.clone();
                                let menu =
                                    if i == 0 { menu.label(name.clone()) } else { menu.separator().label(name.clone()) };
                                family.models.into_iter().fold(menu, |menu, version| {
                                    let mark = Icon::empty()
                                        .path(provider_mark_path(Provider::Claude))
                                        .text_color(provider_mark_colour(Provider::Claude));
                                    // A CLI too old for a model refuses it halfway through the
                                    // turn; the row says so beforehand and can not be picked.
                                    let needed = version
                                        .id
                                        .as_deref()
                                        .and_then(|id| api::cli_too_old_for(id, cli_version.as_deref()));
                                    let label = match &needed {
                                        Some(needed) => format!("{name} {} · needs Claude Code {needed}", version.label),
                                        None => format!("{name} {}", version.label),
                                    };
                                    menu.item(
                                        PopupMenuItem::new(label)
                                            .icon(mark)
                                            .disabled(needed.is_some())
                                            .checked(version.id == effective)
                                            .on_click(pick(Pick::Model(version.id.clone()))),
                                    )
                                })
                            })
                        }
                        // Codex: its own flat list, the Default row named once the CLI reports it
                        Provider::Codex => models.iter().fold(menu.label("Model"), |menu, choice| {
                            let known =
                                choice.id.is_none().then(|| resolved.as_deref().map(logic::friendly_model)).flatten();
                            let text = match known {
                                Some(known) => format!("{} ({known})", choice.label),
                                None => choice.label.clone(),
                            };
                            menu.item(
                                PopupMenuItem::new(text)
                                    .checked(choice.id == current)
                                    .on_click(pick(Pick::Model(choice.id.clone()))),
                            )
                        }),
                    };
                    // the effort as a nested dropdown at the bottom: the row names the current
                    // level, its submenu holds the choices, each marked with its battery
                    let sub_view = view.clone();
                    let sub_effort = effort.clone();
                    menu.separator().submenu_with_icon(
                        Some(Icon::new(effort_icon(effort.as_deref()))),
                        format!("Effort: {}", logic::effort_label(effort.as_deref())),
                        window,
                        cx,
                        move |submenu, window, _| {
                            let epick = |id: Option<String>| {
                                window.listener_for(&sub_view, move |this: &mut ClaudePanel, _, window, cx| {
                                    this.choose(key, provider, Pick::Effort(id.clone()), window, cx)
                                })
                            };
                            api::efforts_for(provider).into_iter().fold(submenu, |submenu, choice| {
                                submenu.item(
                                    PopupMenuItem::new(choice.label)
                                        .icon(Icon::new(effort_icon(choice.id.as_deref())))
                                        .checked(choice.id == sub_effort)
                                        .on_click(epick(choice.id.clone())),
                                )
                            })
                        },
                    )
                }
            })
            .on_open_change({
                let view = view.downgrade();
                move |open: &bool, _, cx| {
                    let open = *open;
                    view.update(cx, |this, cx| {
                        this.model_open = open;
                        if open {
                            this.refresh_models(cx);
                        }
                        cx.notify();
                    })
                    .ok();
                }
            });

        // -- permissions
        let mode = self.mode_of(&session.info).to_string();
        let full_access = api::is_full_access(&mode);
        let mode_tip = if full_access {
            format!("Full access: {}. Click to change", logic::permission_hint(&mode).to_lowercase())
        } else {
            format!("Permissions for this session: {}", logic::permission_label(&mode))
        };
        let shield = if full_access { self.shield_warning.clone() } else { self.shield.clone() };
        let permission_button = shrinking(ghost("claude-permissions", control_size(), self.permission_open))
            .when(full_access, |button| button.text_color(theme::red_text()))
            .child(img(shield).size(px(13.)).flex_none())
            .when(!narrow, |button| {
                button
                    .child(picker_text(logic::permission_short(&mode)))
                    .child(Icon::new(IconName::ChevronDown).xsmall().flex_none())
            })
            .when(!self.permission_open, |button| button.tooltip(tip(mode_tip)))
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
                    choice_row(format!("claude-permissions-choice-{ix}"), choice.id == mode)
                        .h_auto()
                        .py(px(5.))
                        .items_start()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().when(warn, |text| text.text_color(theme::red_text())).child(label))
                                .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(choice.hint)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.permission_open = false;
                            this.set_session_permission_mode(key, choice.id.to_string(), cx);
                        }))
                        .into_any_element(),
                );
            }
            let content = v_flex().w(px(260.)).child(popover_title("Permissions for this session")).children(rows);
            popover_surface("claude-permissions-surface", self.opened, content, cx)
        });
        let permissions = picker_popover(
            Picker::Permissions,
            Anchor::BottomRight,
            self.permission_open,
            permission_button,
            permission_menu,
            cx,
        );

        // -- context and usage limits
        let usage = self.render_usage(session, roomy, narrow, cx);

        let queue = self.render_queue(session, accent, cx);
        let todos = self.render_todos(session, accent, cx);
        // while a turn runs, Enter (or this) puts the prompt in the queue
        let has_draft =
            !session.input.read(cx).value().trim().is_empty() || !session.attachments.is_empty();
        let queue_button = (session.running && has_draft).then(|| {
            ghost("claude-queue", control_size(), false)
                .child("Queue")
                .tooltip(tip(format!("Send when {} finishes (Enter)", provider.name())))
                .on_click(cx.listener(move |this, _, window, cx| this.send(key, window, cx)))
        });
        let action = if session.running {
            let stop = h_flex()
                .id("claude-stop")
                .h(control_size())
                .px_3()
                .gap(px(6.))
                .rounded(px(5.))
                .cursor_pointer()
                .text_color(theme::text())
                .font_weight(FontWeight::SEMIBOLD);
            ui::fade_on(stop, "claude-stop", hex(CONTROL_BG), hex(CONTROL_PRESSED)).pressed(theme::border_popover())
            .child(div().size(px(8.)).rounded(px(2.)).bg(theme::red_text()))
            .child("Stop")
            .on_click(cx.listener(move |this, _, _, cx| this.stop(key, cx)))
            .into_any_element()
        } else {
            // One button for both states, so it eases between them: dim and inert with nothing
            // to send, the accent once there is text or a file.
            let send = h_flex()
                .id("claude-send")
                .size(control_size())
                .flex_none()
                .justify_center()
                .rounded(px(5.))
                .when(has_draft, |send| send.cursor_pointer());
            let lit = |by: f32| Hsla { l: (accent.l + by).clamp(0., 1.), ..accent };
            let (rest, hover, pressed) = if has_draft {
                (accent, lit(0.06), lit(-0.05))
            } else {
                (hex(CONTROL_BG), hex(CONTROL_BG), hex(CONTROL_BG))
            };
            let fg = motion::ease_colour("claude-send", "fg", if has_draft { theme::on_accent() } else { theme::muted() }, window, cx);
            // on hover the arrow lifts a little, as if about to go
            let up = has_draft && self.send_hover;
            let lift = motion::ease_length("claude-send", "lift", px(if up { 2. } else { 0. }), window, cx);
            let hover_view = cx.entity().downgrade();
            ui::fade_on(send, "claude-send", rest, hover).pressed(pressed)
                .on_hover_change(move |hovered, _, cx| {
                    let _ = hover_view.update(cx, |this, cx| {
                        this.send_hover = hovered;
                        cx.notify();
                    });
                })
                .text_color(fg)
                .child(div().relative().top(-lift).child(Icon::new(IconName::ArrowUp).small()))
                .when(has_draft, |send| send.tooltip(tip("Send (Enter)")))
                .on_click(cx.listener(move |this, _, window, cx| this.send(key, window, cx)))
                .into_any_element()
        };
        let attach = ghost("claude-attach", control_size(), false)
            .w(control_size())
            .px_0()
            .justify_center()
            .child(img(self.paperclip.clone()).size(px(13.)).flex_none())
            .tooltip(tip("Attach files or images"))
            .on_click(cx.listener(|this, _, _, cx| this.pick_files(cx)));
        let paste_view = cx.entity().downgrade();
        let (menu_view, menu_input) = (paste_view.clone(), session.input.clone());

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
            .capture_action(cx.listener(move |this, _: &input::Escape, window, cx| escape(this, window, cx)))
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
            .mx_2()
            .mb_2()
            .border_1()
            // While a turn runs the border takes the workspace accent (and breathes, below).
            .border_color(if session.running { accent } else { theme::border_input() })
            .rounded(px(8.))
            .bg(theme::input_bg())
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(accent))
            .when_some(self.notice.clone(), |input, notice| {
                input.child(div().px(px(10.)).pt_2().text_size(theme::font_small()).text_color(theme::amber_text()).child(notice))
            })
            // Attach sits above the input, left of the files it attached
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .px(px(6.))
                    .pt(px(6.))
                    .text_size(theme::font_small())
                    .text_color(theme::text_soft())
                    .child(attach)
                    .children(chips),
            )
            .child(
                Textarea::new(&session.input)
                    .appearance(false)
                    .bordered(false)
                    .on_paste(move |item, _, cx| paste_view.update(cx, |this, cx| this.paste(item, cx)).unwrap_or(false))
                    // Draw the menu ourselves, as the editor's; an empty native menu is not shown.
                    .context_menu(move |menu, window, cx| {
                        let at = window.mouse_position();
                        let input = menu_input.clone();
                        menu_view.update(cx, |this, cx| this.open_input_menu(input, at, cx)).ok();
                        menu
                    }),
            )
            .child(
                h_flex()
                    .relative()
                    .min_w_0()
                    .gap(px(2.))
                    .px(px(6.))
                    .py(px(6.))
                    .text_size(theme::font_small())
                    .text_color(theme::text_soft())
                    .child(provider_menu)
                    .child(model)
                    .child(permissions)
                    .child(div().flex_1().min_w(px(4.)))
                    .children(usage)
                    .children(queue_button)
                    .child(action)
                    .child(self.measure_composer(cx)),
            );
        // Every step of this animation renders the whole panel again: the wave is slow enough to
        // look the same in few steps, and it rests while the turn waits for the user.
        let waits_for_user = permission.is_some() || questions.is_some();
        let card = if session.running && !waits_for_user && !motion::reduced(cx) {
            card.with_animation(
                ("claude-composer-ring", key as usize),
                Animation::new(RING_TIME).repeat().with_max_fps(12.),
                move |card, t| {
                    let wave = 0.5 - 0.5 * (t * std::f32::consts::TAU).cos();
                    card.border_color(accent.opacity(0.4 + 0.6 * wave))
                },
            )
            .into_any_element()
        } else {
            card.into_any_element()
        };
        match (todos, queue, questions, permission) {
            (None, None, None, None) => card,
            // only the questions card gives way when the panel is too low for all of these
            (todos, queue, questions, permission) => v_flex()
                .min_h_0()
                .children(todos)
                .children(queue)
                .children(questions)
                .children(permission)
                .child(card)
                .into_any_element(),
        }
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
        let title = if session.running {
            format!("Queued, sent when {name} finishes")
        } else if session.queue_paused {
            "On hold: the last turn was stopped or failed. Send now to go on".to_string()
        } else if waiting {
            "Queued, sent once you are done editing".to_string()
        } else {
            "Queued".to_string()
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
        for queued in &session.queue {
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
                    .tooltip(tip("Save the edit (Enter)"))
                    .on_click(cx.listener(move |this, _, window, cx| this.save_queued(key, id, window, cx)));
                let cancel = text_button(format!("claude-queued-cancel-{id}"), "Cancel")
                    .tooltip(tip("Drop the edit (Escape)"))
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
                    .child(Textarea::new(&queued.input).appearance(false).bordered(false))
                    .children(files)
                    .child(h_flex().justify_end().gap(px(2.)).text_size(theme::font_small()).child(cancel).child(save))
            } else {
                let text = div()
                    .id(SharedString::from(format!("claude-queued-text-{id}")))
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .child(div().line_clamp(2).text_ellipsis().child(queued.text.clone()))
                    .children(files)
                    .tooltip(tip("Click to edit"))
                    .on_click(cx.listener(move |this, _, window, cx| this.edit_queued(key, id, window, cx)));
                // small icon buttons, the colour easing in on hover
                let icon_button = |name: String| {
                    let button = h_flex()
                        .id(SharedString::from(name.clone()))
                        .flex_none()
                        .size(px(20.))
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_color(theme::muted())
                        .hover(|style| style.text_color(theme::text()));
                    on_raised(button, &name)
                };
                let edit = icon_button(format!("claude-queued-edit-{id}"))
                    .child(ui::glyph(assets::ICON_PENCIL, px(12.), theme::muted()))
                    .tooltip(tip("Edit"))
                    .on_click(cx.listener(move |this, _, window, cx| this.edit_queued(key, id, window, cx)));
                let now_tip = if session.running {
                    format!("Send now (stops {name} first)")
                } else {
                    "Send now".to_string()
                };
                let now = icon_button(format!("claude-queued-now-{id}"))
                    .child(ui::glyph(assets::ICON_ARROW_UP, px(12.), theme::muted()))
                    .tooltip(tip(now_tip))
                    .on_click(cx.listener(move |this, _, window, cx| this.send_queued_now(key, id, window, cx)));
                let remove = icon_button(format!("claude-queued-remove-{id}"))
                    .child(Icon::new(IconName::Close).xsmall())
                    .tooltip(tip("Remove from the queue"))
                    .on_click(cx.listener(move |this, _, window, cx| this.remove_queued(key, id, window, cx)));
                h_flex()
                    .id(SharedString::from(format!("claude-queued-{id}")))
                    .items_start()
                    .gap(px(6.))
                    .pl(px(8.))
                    .pr(px(4.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .bg(theme::raised())
                    .child(text)
                    .child(h_flex().flex_none().gap(px(2.)).child(edit).child(now).child(remove))
            };
            rows.push(motion::enter(row, SharedString::from(format!("claude-queued-{key}-{id}")), item_rise(), cx));
        }
        Some(
            v_flex()
                .flex_none()
                .mx_2()
                .mb(px(6.))
                .gap(px(4.))
                .child(
                    div()
                        .px(px(2.))
                        .text_size(theme::font_small())
                        .text_color(if session.queue_paused && !session.running { theme::amber_text() } else { theme::muted() })
                        .child(title),
                )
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
        roomy: bool,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // these are Claude's numbers; Codex reports neither
        if session.info.provider != Provider::Claude {
            return None;
        }
        let (limits, limits_at, windows) = match cx.try_global::<ClaudeUsage>() {
            Some(usage) => (usage.limits.clone(), usage.limits_at, usage.windows.clone()),
            None => (Vec::new(), 0, Vec::new()),
        };
        let context = session.context.clone();
        if context.is_none() && limits.is_empty() {
            return None;
        }
        let context_window = context.as_ref().and_then(|c| logic::context_window(c.model.as_deref(), &windows));
        let context_fraction = context.as_ref().and_then(|c| logic::fraction(c.tokens, context_window));
        // the limit closest to running out
        let worst = limits
            .iter()
            .filter_map(|w| w.utilization.map(|u| (w, u)))
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let now = now_unix();

        // -- the button
        let mut button = shrinking(ghost("claude-usage", control_size(), self.usage_open)).gap(px(5.));
        if let Some(context) = &context {
            let text = match context_fraction {
                Some(f) => logic::percent(f),
                None => logic::compact_tokens(context.tokens),
            };
            button = button.children(context_fraction.map(|f| meter(f, px(22.)).flex_none())).child(
                picker_text(text)
                    .when_some(context_fraction, |text, f| text.text_color(level_color(f, theme::text_soft()))),
            );
        }
        if let Some((window, used)) = worst {
            // without room the limit only shows once it is close
            let show = roomy || context.is_none() || (!narrow && logic::level(used) != logic::Level::Normal);
            if show {
                button = button
                    .when(context.is_some(), |button| button.child(div().text_color(theme::muted()).child("·")))
                    .child(
                        picker_text(format!("{} {}", logic::limit_short(&window.kind), logic::percent(used)))
                            .text_color(level_color(used, theme::muted())),
                    );
            }
        }
        let mut tip_lines = Vec::new();
        if let Some(context) = &context {
            tip_lines.push(context_line(context, context_window, context_fraction));
        }
        for window in &limits {
            if let Some(used) = window.utilization {
                tip_lines.push(format!("{}: {} used", logic::limit_label(&window.kind), logic::percent(used)));
            }
        }
        let button = button
            .when(!self.usage_open, |button| button.tooltip(tip(tip_lines.join("\n"))))
            .into_any_element();

        // -- the popover
        let menu = self.usage_open.then(|| {
            let mut content = v_flex().w(px(260.)).pb_1();
            if let Some(context) = &context {
                content = content.child(popover_title("Context")).child(
                    v_flex().px_2().gap(px(6.)).children(context_fraction.map(|f| meter(f, relative(1.)))).child(
                        div().text_size(theme::font_small()).text_color(theme::muted()).child(context_line(
                            context,
                            context_window,
                            context_fraction,
                        )),
                    ),
                );
            }
            if !limits.is_empty() {
                if context.is_some() {
                    content = content.child(div().mx_2().my(px(8.)).h(px(1.)).bg(theme::border_popover()));
                }
                content = content.child(popover_title("Usage limits"));
                for window in &limits {
                    let used = window.utilization;
                    let detail = window.resets_at.map(|at| logic::resets_in(now, at));
                    content = content.child(
                        v_flex()
                            .px_2()
                            .pb(px(8.))
                            .gap(px(4.))
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(div().child(logic::limit_label(&window.kind)))
                                    .children(used.map(|u| {
                                        div().text_color(level_color(u, theme::text_soft())).child(logic::percent(u))
                                    })),
                            )
                            .children(used.map(|u| meter(u, relative(1.))))
                            .children(detail.map(|d| div().text_size(theme::font_small()).text_color(theme::muted()).child(d))),
                    );
                }
                content = content.child(
                    div()
                        .px_2()
                        .text_size(theme::font_small())
                        .text_color(theme::muted())
                        .child(format!("Updated {}", logic::ago(now, limits_at))),
                );
            }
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
pub(super) fn meter(fraction: f64, width: impl Into<Length>) -> Div {
    let fill = level_color(fraction, theme::text_soft());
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
    };
    Popover::new(id)
        .anchor(anchor)
        .appearance(false)
        .open(open)
        // the button may get narrower than its text when the panel is narrow
        .trigger_style(StyleRefinement::default().min_w_0().flex_shrink(1.))
        .on_open_change(cx.listener(move |this, open: &bool, _, cx| this.open_picker(picker, *open, cx)))
        .trigger(ui::MenuTrigger(button))
        .children(menu)
}

/// Claude's orange, for its mark.
pub(super) const CLAUDE_MARK: u32 = 0xd97757;

/// The asset path of a provider's mark.
pub(crate) fn provider_mark_path(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => assets::ICON_CLAUDE,
        Provider::Codex => assets::ICON_OPENAI,
    }
}

/// The colour a provider's mark is drawn in.
pub(crate) fn provider_mark_colour(provider: Provider) -> Hsla {
    match provider {
        Provider::Claude => hex(CLAUDE_MARK),
        Provider::Codex => theme::text(),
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

/// One choice in a picker's popover: a check mark when it is the current one, then whatever
/// the caller adds.
pub(super) fn choice_row(id: String, chosen: bool) -> ui::Fade {
    let row = h_flex()
        .id(SharedString::from(id.clone()))
        .h(px(28.))
        .pl(px(6.))
        .pr_3()
        .gap(px(6.))
        .rounded(px(5.))
        .cursor_pointer();
    on_raised(row, &id).child(
        h_flex()
            .flex_none()
            .size(px(16.))
            .justify_center()
            .when(chosen, |mark| mark.child(Icon::new(IconName::Check).xsmall())),
    )
}

/// The icon of an effort level: a battery that fills up with the level.
pub(super) fn effort_icon(effort: Option<&str>) -> IconName {
    match effort {
        Some("low") => IconName::BatteryLow,
        Some("medium") => IconName::BatteryMedium,
        Some("high") | Some("xhigh") => IconName::BatteryFull,
        Some("max") => IconName::BatteryCharging,
        _ => IconName::Battery,
    }
}

pub(super) fn popover_title(text: &'static str) -> impl IntoElement {
    div().px_2().pt_1().pb(px(6.)).text_size(theme::font_small()).text_color(theme::text_soft()).child(text)
}

/// The last part of a path as the tool row shows it ("routes/api.php" gives "api.php").
pub(super) fn last_part(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
