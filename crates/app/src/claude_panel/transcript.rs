//! The items of a conversation: messages, notes and runs of tool calls ([`render_item`],
//! [`tool_group_header`]).

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_item(
    key: u64,
    ix: usize,
    item: &Item,
    mono: &SharedString,
    accent: Hsla,
    panel: &WeakEntity<ClaudePanel>,
    entered: &mut Entered,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let item_id = |part: &str| SharedString::from(format!("claude-item-{key}-{ix}{part}"));
    let element = match item {
        Item::User { text, attachments, expanded } => {
            // A long prompt folds to a preview with a "Show more" toggle, so a big paste does not
            // bury the rest of the talk; the full text is one click away.
            let long = logic::prompt_is_long(text);
            let shown: SharedString =
                if long && !*expanded { logic::prompt_preview(text).into() } else { text.clone() };
            let toggle = long.then(|| {
                let panel = panel.clone();
                div()
                    .id(item_id("-toggle"))
                    .text_size(theme::font_small())
                    .text_color(theme::text_soft())
                    .cursor_pointer()
                    .hover(|row| row.text_color(theme::text()))
                    .child(if *expanded { "Show less" } else { "Show more" })
                    .on_click(move |_, _, cx| {
                        panel.update(cx, |this, cx| this.toggle_user(key, ix, cx)).ok();
                    })
            });
            v_flex()
            .max_w(relative(0.86))
            .self_end()
            .px(px(10.))
            .py(px(7.))
            .gap_1()
            .rounded(px(8.))
            .bg(theme::raised())
            // selectable with the mouse and copyable, like the answers
            .when(!text.is_empty(), |bubble| bubble.child(SelectableText::new(item_id("-text"), shown.clone())))
            .children(toggle)
            .when(!attachments.is_empty(), |bubble| {
                bubble.child(
                    h_flex()
                        .flex_wrap()
                        .gap_x_2()
                        .gap_y_1()
                        .text_size(theme::font_small())
                        .text_color(theme::text_soft())
                        .font_family(mono.clone())
                        .children(attachments.iter().enumerate().map(|(n, pending)| {
                            // a picture shows small; a click opens it (or the file in the editor)
                            let picture = match &pending.thumbnail {
                                Some(image) => img(image.clone()).size(px(32.)).rounded(px(4.)).object_fit(ObjectFit::Cover).flex_none().into_any_element(),
                                None => ui::file_icon(file_icons::for_file(&pending.name)).into_any_element(),
                            };
                            let (panel, attachment, is_dir) = (panel.clone(), pending.attachment.clone(), pending.is_dir);
                            let what = if pending.thumbnail.is_some() { "Show" } else { "Open" };
                            h_flex()
                                .id(SharedString::from(format!("claude-sent-attachment-{key}-{ix}-{n}")))
                                .gap(px(5.))
                                .px(px(3.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .when(!is_dir, |chip| chip.cursor_pointer().hover(|chip| chip.bg(theme::hover())))
                                .tooltip(tip(format!("{what} {}", pending.name)))
                                .child(picture)
                                .child(pending.name.clone())
                                .on_click(move |_, window, cx| {
                                    let attachment = attachment.clone();
                                    panel.update(cx, |this, cx| this.open_attachment(attachment, is_dir, window, cx)).ok();
                                })
                                .test_support()
                        })),
                )
            })
            .into_any_element()
        }
        Item::Assistant(block) => {
            let panel = panel.clone();
            let (menu_panel, menu_block) = (panel.clone(), block.clone());
            let link_block = block.clone();
            // The menu of an answer opens when the right button comes up, not when it goes down
            // as elsewhere: a link learns it was right-clicked then (and the menu, once open,
            // would cover it).
            div()
                .w_full()
                .min_w_0()
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Right, move |event, window, cx| {
                    cx.stop_propagation();
                    let block = Some(menu_block.clone());
                    menu_panel.update(cx, |this, cx| this.open_chat_menu(event.position, block, None, window, cx)).ok();
                })
                .child(TextView::new(block).selectable(true).stream_fade(!motion::reduced(cx)).on_link_click(
                    move |url, event, window, cx| {
                        // a right-click: the menu, with the link's rows when it is a web address
                        if let ClickEvent::Mouse(click) = event {
                            if click.up.button == MouseButton::Right {
                                let web = url.starts_with("http://") || url.starts_with("https://");
                                let (block, link) = (Some(link_block.clone()), web.then(|| url.to_string()));
                                panel.update(cx, |this, cx| this.open_chat_menu(click.up.position, block, link, window, cx)).ok();
                                return;
                            }
                        }
                        // as the text view does without a handler: left or middle click, or the keyboard
                        let opens = match event {
                            ClickEvent::Mouse(click) => {
                                matches!(click.up.button, MouseButton::Left | MouseButton::Middle)
                            }
                            _ => true,
                        };
                        if !opens {
                            return;
                        }
                        let web = url.starts_with("http://") || url.starts_with("https://");
                        if web {
                            let url = url.to_string();
                            panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::OpenLink(url))).ok();
                            return;
                        }
                        // a link to a file of the ticket (`src/a.rs`, `src/a.rs:12`, `file:///..`)
                        let file = panel.read_with(cx, |this, _| logic::link_file(url, &this.roots())).ok().flatten();
                        match file {
                            Some((path, line)) => {
                                panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::OpenFile { path, line })).ok();
                            }
                            None => crate::ui::open_external(url, window, cx),
                        }
                    },
                ))
                .into_any_element()
        }
        Item::Tools(group) => {
            let rows = &group.rows;
            // one call shows as it is; a run of them folds behind a header
            let folds = rows.len() > 1;
            let open = !folds || group.is_open();
            let header = folds.then(|| tool_group_header(key, ix, group, mono, accent, panel, window, cx));
            // While a run goes on open by itself (a call waits for Allow or Deny, not opened by a
            // click) only its latest calls show: a long run, as a subagent's, then keeps its
            // height instead of pushing the conversation down with every call. Folded, the rows
            // stay at that tail, so a run that folds once it is answered only shrinks.
            let tail = rows.len().saturating_sub(LIVE_TOOL_ROWS);
            let live = folds && group.running() && group.open.is_none();
            let (shown, hidden) = match () {
                _ if !open => (0, tail),
                _ if live => (rows.len() - tail, tail),
                _ => (rows.len(), 0),
            };
            let fold_key = format!("claude-group-{key}-{ix}");
            let height = motion::ease_fold(&fold_key, "height", tool_row_height() * shown as f32, window, cx);
            let offset = motion::ease_fold(&fold_key, "offset", tool_row_height() * hidden as f32, window, cx);
            // Only the call that runs now is lit (a subagent's own call, not the Agent call
            // waiting on it); the light moves along with it.
            let lit_row = rows.iter().rposition(|row| row.ok.is_none() && row.pending_permission.is_none() && row.asking.is_none());
            let mut lines = Vec::new();
            // rows are drawn while open or still folding shut
            if open || height > px(0.5) {
                for (row_ix, row) in rows.iter().enumerate() {
                    let lit = if lit_row == Some(row_ix) { theme::hover() } else { motion::clear(theme::hover()) };
                    let lit = motion::ease_colour(&format!("claude-tool-{key}-{ix}-{row_ix}"), "lit", lit, window, cx);
                    lines.push((row_ix, row, lit, entered.animate(ix, Some(row_ix))));
                }
            }
            let lines = lines.into_iter().map(|(row_ix, row, lit, animate)| {
                    let failed = row.ok == Some(false);
                    let verb_colour = match row.line.kind {
                        _ if row.pending_permission.is_some() || row.asking.is_some() || row.declined => theme::amber_text(),
                        _ if row.denied => theme::amber_text(),
                        _ if failed => theme::red_text(),
                        ToolKind::Edit => theme::amber_text(),
                        ToolKind::Create => theme::green_text(),
                        ToolKind::Other => theme::text_soft(),
                    };
                    // The ask is answered in the card above the input (see `render_permission`);
                    // the row only says it waits, so the eye can still find which call it is.
                    let trailing = if row.pending_permission.is_some() {
                        Some(div().flex_none().text_color(theme::amber_text()).child("Waiting for you").into_any_element())
                    } else if row.declined {
                        let said = if row.name == "AskUserQuestion" { "skipped" } else { "declined" };
                        Some(div().flex_none().text_color(theme::amber_text()).child(said).into_any_element())
                    } else if row.denied {
                        Some(div().flex_none().text_color(theme::amber_text()).child("denied").into_any_element())
                    } else if failed {
                        // the one-line reason stays as a tooltip; a chevron shows the row opens to
                        // its full output (the command's errors) when the CLI gave any
                        let label = match row.fail_reason.clone() {
                            Some(reason) => div()
                                .id(SharedString::from(format!("claude-tool-failed-{key}-{ix}-{row_ix}")))
                                .flex_none()
                                .text_color(theme::red_text())
                                .child("failed")
                                .tooltip(tip(reason))
                                .into_any_element(),
                            None => div().flex_none().text_color(theme::red_text()).child("failed").into_any_element(),
                        };
                        Some(
                            h_flex()
                                .flex_none()
                                .gap(px(4.))
                                .child(label)
                                .when(row.fail_output.is_some(), |el| {
                                    el.child(
                                        Icon::new(IconName::ChevronRight)
                                            .xsmall()
                                            .flex_none()
                                            .text_color(theme::red_text())
                                            .rotate(radians(if row.output_open { std::f32::consts::FRAC_PI_2 } else { 0. })),
                                    )
                                })
                                .into_any_element(),
                        )
                    } else if row.ok.is_none() {
                        Some(motion::pulse_dot(px(6.), accent).into_any_element())
                    } else if !row.line.repo.is_empty() {
                        Some(
                            div()
                                .flex_none()
                                .text_color(theme::muted())
                                .child(SharedString::from(row.line.repo.clone()))
                                .into_any_element(),
                        )
                    } else {
                        None
                    };
                    let line = h_flex()
                        .id(SharedString::from(format!("claude-tool-{key}-{ix}-{row_ix}")))
                        .gap_2()
                        .px(px(10.))
                        .h(tool_row_height())
                        .when(row_ix > 0 || folds, |el| el.border_t_1().border_color(theme::border()))
                        // the call that runs now is lit, so the eye finds it in a long list
                        .bg(lit)
                        .child(
                            div()
                                .flex_none()
                                .w(px(46.))
                                .truncate()
                                .text_color(verb_colour)
                                .child(SharedString::from(row.line.verb.clone())),
                        )
                        .when(row.line.is_file, |el| {
                            el.child(ui::file_icon(file_icons::for_file(last_part(&row.line.detail))))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .when(failed, |el| el.text_color(theme::muted()))
                                .child(SharedString::from(row.line.detail.clone())),
                        )
                        .children(trailing)
                        // A picture Claude read or made: a click shows it.
                        .when_some(row.line.image().filter(|_| !failed).map(Path::to_path_buf), |el, path| {
                            let panel = panel.clone();
                            el.cursor_pointer()
                                .hover(|el| el.bg(theme::hover()))
                                .on_click(move |_, window, cx| {
                                    let path = path.clone();
                                    panel.update(cx, |this, cx| this.show_image(path, window, cx)).ok();
                                })
                        })
                        // Any other file it read or changed: a click opens it in the editor.
                        .when_some(row.line.file().filter(|_| !failed).map(Path::to_path_buf), |el, path| {
                            let panel = panel.clone();
                            el.cursor_pointer()
                                .hover(|el| el.bg(theme::hover()))
                                .tooltip(tip(format!("Open {}", path.display())))
                                .on_click(move |_, _, cx| {
                                    let path = path.clone();
                                    panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::OpenFile { path, line: None })).ok();
                                })
                        })
                        // A failed call opens to its full output (what the command printed): a
                        // click shows or hides it below the row.
                        .when(failed && row.fail_output.is_some(), |el| {
                            let panel = panel.clone();
                            el.cursor_pointer()
                                .hover(|el| el.bg(theme::hover()))
                                .tooltip(tip(if row.output_open { "Hide the output" } else { "Show what went wrong" }))
                                .on_click(move |_, _, cx| {
                                    panel.update(cx, |this, cx| this.toggle_tool_output(key, ix, row_ix, cx)).ok();
                                })
                        });
                    if animate {
                        motion::enter(line, SharedString::from(format!("claude-tool-in-{key}-{ix}-{row_ix}")), item_rise(), cx)
                    } else {
                        line.into_any_element()
                    }
                });
            let lines: Vec<AnyElement> = lines.collect();
            // The full output of any failed call the user opened, under the rows, so what the
            // command printed can be read and copied. Only while the rows are in view.
            let outputs: Vec<AnyElement> = if open {
                rows.iter()
                    .enumerate()
                    .filter_map(|(row_ix, row)| {
                        let output = (row.ok == Some(false) && row.output_open)
                            .then(|| row.fail_output.clone())
                            .flatten()?;
                        Some(
                            div()
                                .id(SharedString::from(format!("claude-tool-output-{key}-{ix}-{row_ix}")))
                                .border_t_1()
                                .border_color(theme::border())
                                .bg(theme::raised())
                                .max_h(px(260.))
                                .overflow_y_scroll()
                                .p(px(10.))
                                .font_family(mono.clone())
                                .text_color(theme::text_soft())
                                .child(SelectableText::new(
                                    SharedString::from(format!("claude-tool-output-text-{key}-{ix}-{row_ix}")),
                                    output,
                                ))
                                .into_any_element(),
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };
            return v_flex()
                .border_1()
                .border_color(theme::border())
                .rounded(px(6.))
                // the lit row of the running call keeps to the rounded corners
                .overflow_hidden()
                .text_size(theme::font_small())
                .children(header)
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .h(height)
                        .overflow_hidden()
                        .when(!lines.is_empty(), |window| {
                            window.child(v_flex().absolute().left_0().right_0().top(-offset).children(lines))
                        }),
                )
                .children(outputs)
                .into_any_element();
        }
        Item::Changes { files, open } => {
            // The Commit view's rows: the name coloured by how it changed, its folder small and
            // muted, the repo and the change on the right. A click shows the file's diff.
            let rows = files.iter().enumerate().map(|(row_ix, file)| {
                let (dir, name) = match file.detail.rsplit_once('/') {
                    Some((dir, name)) => (dir.to_string(), name.to_string()),
                    None => (String::new(), file.detail.clone()),
                };
                let colour = match file.change {
                    logic::Change::Modified => theme::amber_text(),
                    logic::Change::New => theme::green_text(),
                    logic::Change::Deleted => theme::red_text(),
                };
                let side = if file.repo.is_empty() {
                    file.change.word().to_string()
                } else {
                    format!("{} · {}", file.repo, file.change.word())
                };
                let path = file.path.clone();
                let panel = panel.clone();
                h_flex()
                    .id(SharedString::from(format!("claude-change-{key}-{ix}-{row_ix}")))
                    .h(px(CHANGE_ROW))
                    .px(px(6.))
                    .gap(px(6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|row| row.bg(theme::hover()))
                    .child(ui::file_icon(file_icons::for_file(&name)))
                    .child(div().flex_none().max_w(relative(0.6)).truncate().text_color(colour).child(name))
                    .child(div().flex_1().min_w_0().truncate().text_size(theme::font_tiny()).text_color(theme::muted()).child(dir))
                    .child(line_counts(file.added, file.removed).text_size(theme::font_tiny()))
                    .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(side))
                    .tooltip(tip(format!("Show the changes of {}", file.detail)))
                    .on_click(move |_, _, cx| {
                        let path = path.clone();
                        panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::ShowChange(path))).ok();
                    })
                    .test_support()
            });
            // Folded to its header until clicked open; the list slides open and shut.
            let open = *open;
            let fold_key = format!("claude-changes-{key}-{ix}");
            let turn = motion::ease_fold(&fold_key, "chevron", if open { 1f32 } else { 0. }, window, cx);
            let full = CHANGE_ROW * files.len() as f32 + 8.;
            let height = motion::ease_fold(&fold_key, "height", px(if open { full } else { 0. }), window, cx);
            let toggle = panel.clone();
            v_flex()
                .border_1()
                .border_color(theme::border())
                .rounded(px(6.))
                .overflow_hidden()
                .child(
                    h_flex()
                        .id(SharedString::from(format!("claude-changes-{key}-{ix}")))
                        .h(px(34.))
                        .pl(px(10.))
                        .pr(px(10.))
                        .gap_2()
                        .cursor_pointer()
                        .hover(|row| row.bg(theme::hover()))
                        .when(open || height > px(0.5), |header| header.border_b_1().border_color(theme::border()))
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .xsmall()
                                .rotate(radians(turn * std::f32::consts::FRAC_PI_2))
                                .flex_none()
                                .text_color(theme::muted()),
                        )
                        .child(ui::glyph(assets::ICON_CHECK, px(14.), theme::green_text()))
                        .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(logic::changes_title(files)))
                        .child({
                            let (added, removed) = logic::line_totals(files);
                            line_counts(added, removed).font_weight(FontWeight::SEMIBOLD)
                        })
                        .tooltip(tip("Show or hide the changed files"))
                        .on_click(move |_, _, cx| {
                            toggle.update(cx, |this, cx| this.toggle_changes(key, ix, cx)).ok();
                        })
                        .test_support(),
                )
                .when(open || height > px(0.5), |card| {
                    card.child(
                        div()
                            .h(height)
                            .overflow_hidden()
                            .child(v_flex().p(px(4.)).text_size(theme::font_small()).children(rows)),
                    )
                })
                .into_any_element()
        }
        Item::Summary { took, input, output } => {
            let mut line = format!("This reply took {}", logic::clock(*took));
            if let Some(tokens) = logic::tokens_line(*input, *output) {
                line.push_str(" · ");
                line.push_str(&tokens);
            }
            h_flex()
                .w_full()
                .justify_center()
                .child(
                    div()
                        .px(px(10.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(theme::border())
                        .text_size(theme::font_small())
                        .text_color(theme::muted())
                        .child(line),
                )
                .into_any_element()
        }
        Item::Error(message) => h_flex()
            .items_start()
            .gap_2()
            .px(px(10.))
            .py(px(7.))
            .rounded(px(6.))
            .border_1()
            .border_color(hex(ERROR_BORDER))
            .bg(hex(ERROR_BG))
            .text_color(theme::red_text())
            .child(Icon::new(IconName::CircleX).small().flex_none().mt(px(1.)))
            .child(div().flex_1().min_w_0().child(message.clone()))
            .into_any_element(),
        Item::Note(text) => {
            div().text_size(theme::font_small()).text_color(theme::muted()).child(text.clone()).into_any_element()
        }
    };
    // Each message fades in once, when it first appears (see `Entered`). The rows of
    // a tool list do that themselves (above), so that a call added to a list comes in on its own.
    let column = div().w_full().flex().flex_col().child(element);
    if entered.animate(ix, None) {
        motion::enter(column, item_id(""), item_rise(), cx)
    } else {
        column.into_any_element()
    }
}

/// The height of a file row in the Changes card.
const CHANGE_ROW: f32 = 26.;

/// "+12 −3": the lines a file (or the whole turn) gained in green and lost in red, as the
/// Commit view counts them. A count of nothing is left out; with both nothing, it is empty.
fn line_counts(added: u32, removed: u32) -> Div {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .when(added > 0, |counts| counts.child(div().text_color(theme::green_text()).child(format!("+{added}"))))
        .when(removed > 0, |counts| counts.child(div().text_color(theme::red_text()).child(format!("\u{2212}{removed}"))))
}

/// The header of a run of tool calls: a chevron, what runs now (or how many calls ran and how
/// many failed), and on the right how long the run took and the tokens it cost. A click folds
/// it open or closed.
#[allow(clippy::too_many_arguments)]
pub(super) fn tool_group_header(
    key: u64,
    ix: usize,
    group: &ToolGroup,
    mono: &SharedString,
    accent: Hsla,
    panel: &WeakEntity<ClaudePanel>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let open = group.is_open();
    let turn = motion::ease_fold(&format!("claude-group-{key}-{ix}"), "chevron", if open { 1f32 } else { 0. }, window, cx);
    let running = group.running();
    let count = group.rows.len();
    let failed = group.rows.iter().filter(|row| row.ok == Some(false)).count();
    let asking = group.rows.iter().any(|row| row.pending_permission.is_some() || row.asking.is_some());
    let mut status = h_flex().flex_1().min_w_0().gap_2();
    if running {
        status = status.child(motion::pulse_dot(px(6.), if asking { theme::amber_text() } else { accent }));
        let label = if asking { "Waiting for you" } else { "Running" };
        status = status.child(
            div().flex_none().text_color(if asking { theme::amber_text() } else { theme::text_soft() }).child(label),
        );
        // The call that asks, else the first that still runs: the Agent call while its
        // subagent works, so the header holds still and its rows show the subagent's calls.
        let current = group
            .rows
            .iter()
            .find(|row| row.pending_permission.is_some() || row.asking.is_some())
            .or_else(|| group.rows.iter().find(|row| row.ok.is_none()));
        if let Some(row) = current {
            status = status
                .child(div().flex_none().text_color(theme::muted()).child(SharedString::from(row.line.verb.clone())))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono.clone())
                        .text_color(theme::muted())
                        .child(SharedString::from(row.line.detail.clone())),
                );
        }
    } else {
        status = status.child(div().flex_none().text_color(theme::text_soft()).child(format!("{count} tool calls")));
        if failed > 0 {
            status = status.child(div().flex_none().text_color(theme::red_text()).child(format!("{failed} failed")));
        }
    }
    let took = group.elapsed();
    let stats = [
        (!took.is_zero()).then(|| logic::clock(took)),
        logic::tokens_line(group.input, group.output),
        running.then(|| format!("{count} calls")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let panel = panel.clone();
    h_flex()
        .id(SharedString::from(format!("claude-group-{key}-{ix}")))
        .gap_2()
        .px(px(10.))
        .h(px(28.))
        .cursor_pointer()
        .rounded(px(6.))
        .hover(|el| el.bg(theme::hover()))
        .child(
            Icon::new(IconName::ChevronRight)
                .xsmall()
                .rotate(radians(turn * std::f32::consts::FRAC_PI_2))
                .flex_none()
                .text_color(theme::muted()),
        )
        .child(status)
        .when(!stats.is_empty(), |el| {
            el.child(div().flex_none().font_family(mono.clone()).text_color(theme::muted()).child(stats))
        })
        .on_click(move |_, _, cx| {
            panel.update(cx, |this, cx| this.toggle_tool_group(key, ix, cx)).ok();
        })
        .into_any_element()
}
