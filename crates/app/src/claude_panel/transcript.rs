//! The items of a conversation: messages, notes and runs of tool calls ([`render_item`],
//! [`tool_group_header`]).

use crate::access::{self, Explained as _};
use crate::mermaid::with_diagrams;
use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_item(
    key: u64,
    ix: usize,
    item: &Item,
    mono: &SharedString,
    panel: &WeakEntity<ClaudePanel>,
    wide: bool,
    // something works in the files now: they can not be put back
    blocked: bool,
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
                ui::clickable(item_id("-toggle"))
                    .text_size(theme::font_small())
                    .text_color(theme::text_soft())
                    .cursor_pointer()
                    .hover(|row| row.text_color(theme::text()))
                    .child(if *expanded { "Show less" } else { "Show more" })
                    .on_click(move |_, _, cx| {
                        panel.update(cx, |this, cx| this.toggle_user(key, ix, cx)).ok();
                    })
            });
            // Copies the whole prompt, also when it is folded; shows while the mouse is on the row.
            let copy = (!text.is_empty()).then(|| {
                let feedback = window.use_keyed_state(item_id("-copied"), cx, |_, _| ui::CopyFeedback::default());
                let (copied, _) = feedback.read(cx).state();
                let text = text.to_string();
                let (icon, colour) = if copied { (assets::ICON_CHECK, theme::green_text()) } else { (assets::ICON_COPY, theme::text_soft()) };
                ui::press(item_id("-copy"), h_flex())
                    .flex_none()
                    .justify_center()
                    .size(px(24.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::hover()))
                    .when(!copied, |button| button.invisible().group_hover("claude-prompt", |button| button.visible()))
                    .explain(if copied { "Copied" } else { "Copy prompt" })
                    .child(ui::glyph(icon, px(13.), colour))
                    .on_click(move |_, _, cx| ui::CopyFeedback::copy(&feedback, text.clone(), cx))
            });
            let bubble = v_flex()
            .max_w(relative(0.84))
            .min_w_0()
            .px(px(12.))
            .py(px(8.))
            .gap_1()
            .rounded(px(10.))
            .rounded_br(px(3.))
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
                            ui::press(SharedString::from(format!("claude-sent-attachment-{key}-{ix}-{n}")), h_flex())
                                .gap(px(5.))
                                .px(px(3.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .when(!is_dir, |chip| chip.cursor_pointer().hover(|chip| chip.bg(theme::hover())))
                                .explain(format!("{what} {}", pending.name))
                                .child(picture)
                                .child(pending.name.clone())
                                .on_click(move |_, window, cx| {
                                    let attachment = attachment.clone();
                                    panel.update(cx, |this, cx| this.open_attachment(attachment, is_dir, window, cx)).ok();
                                })
                        })),
                )
            });
            h_flex()
                .group("claude-prompt")
                .w_full()
                .justify_end()
                .items_end()
                .gap(px(4.))
                .children(copy)
                .child(bubble)
                .into_any_element()
        }
        Item::Assistant(block) => {
            let panel = panel.clone();
            let (menu_panel, menu_block) = (panel.clone(), block.clone());
            let link_block = block.clone();
            let copied_key = item_id("-block-copied");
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
                .child(with_diagrams(TextView::new(block), item_id("-diagram")).style(ui::block_style()).selectable(true).stream_fade(!motion::reduced(cx)).code_block_actions(
                    // the language and Copy, in the top right of each code block
                    move |code, window, cx| {
                        let start = code.span.map_or(0, |span| span.start);
                        let lang = code.lang().filter(|lang| !lang.is_empty());
                        h_flex()
                            .gap(px(2.))
                            .children(lang.map(|lang| div().px(px(4.)).text_size(theme::font_tiny()).text_color(theme::muted()).child(lang)))
                            .child(ui::copy_block_button(
                                ui::eid("claude-block-copy", start),
                                format!("{copied_key}:{start}"),
                                code.code().to_string(),
                                window,
                                cx,
                            ))
                    },
                ).on_link_click(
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
            let header = folds.then(|| tool_group_header(key, ix, group, mono, panel, window, cx));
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
            // A row the user opened shows its details right below it. They are as tall as their
            // text, so the rows then take the height they need instead of a counted one.
            let first = if live { tail } else { 0 };
            let detailed = open && rows.iter().skip(first).any(|row| row.details_open && row.has_details());
            let fold_key = format!("claude-group-{key}-{ix}");
            let height = motion::ease_fold(&fold_key, "height", tool_row_height() * shown as f32, window, cx);
            let offset = motion::ease_fold(&fold_key, "offset", tool_row_height() * hidden as f32, window, cx);
            // Only the call that runs now is lit (a subagent's own call, not the Agent call
            // waiting on it); the light moves along with it.
            let lit_row = rows.iter().rposition(|row| row.ok.is_none() && row.pending_permission.is_none() && row.asking.is_none());
            let mut lines = Vec::new();
            // rows are drawn while open or still folding shut
            if open || height > px(0.5) {
                for (row_ix, row) in rows.iter().enumerate().skip(if detailed { first } else { 0 }) {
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
                        ToolKind::Edit => theme::text(),
                        ToolKind::Create => theme::green_text(),
                        ToolKind::Other => theme::text_soft(),
                    };
                    // The ask is answered in the card above the input (see `render_permission`);
                    // the row only says it waits, so the eye can still find which call it is.
                    let said = |text: &'static str, colour: Hsla| Some(div().flex_none().text_color(colour).child(text).into_any_element());
                    let trailing = if row.pending_permission.is_some() {
                        said("Waiting for you", theme::amber_text())
                    } else if row.declined {
                        said(if row.name == "AskUserQuestion" { "skipped" } else { "declined" }, theme::amber_text())
                    } else if row.denied {
                        said("denied", theme::amber_text())
                    } else if failed {
                        // the one-line reason is a tooltip; the row opens to the full output
                        match row.fail_reason.clone() {
                            Some(reason) => Some(
                                div()
                                    .id(SharedString::from(format!("claude-tool-failed-{key}-{ix}-{row_ix}")))
                                    .flex_none()
                                    .text_color(theme::red_text())
                                    .child("failed")
                                    .explain(reason)
                                    .into_any_element(),
                            ),
                            None => said("failed", theme::red_text()),
                        }
                    } else {
                        None
                    };
                    let counts = row.line.lines.filter(|_| row.ok == Some(true)).map(|(added, removed)| line_counts(added, removed, mono));
                    let repo = (!row.line.repo.is_empty())
                        .then(|| div().flex_none().text_color(theme::muted()).child(SharedString::from(row.line.repo.clone())));
                    let lead: AnyElement = match row.ok {
                        _ if row.pending_permission.is_some() || row.asking.is_some() => ui::status(ui::Status::NeedsYou, px(12.)).into_any_element(),
                        None => ui::status(ui::Status::Working, px(12.)).into_any_element(),
                        Some(false) => ui::status(ui::Status::Failed, px(12.)).into_any_element(),
                        Some(true) => ui::glyph(assets::ICON_CHECK, px(11.), theme::muted()).into_any_element(),
                    };
                    let lead = div().flex().flex_none().justify_center().w(px(12.)).child(lead);
                    let icon: Option<AnyElement> = match row.name.as_str() {
                        _ if row.line.is_file => Some(ui::file_icon(file_icons::for_file(last_part(&row.line.detail))).into_any_element()),
                        "Agent" | "Task" => Some(ui::glyph(assets::ICON_SPARKLES, px(14.), theme::muted()).into_any_element()),
                        "Bash" => Some(ui::glyph(assets::ICON_TERMINAL, px(14.), theme::muted()).into_any_element()),
                        "Grep" | "Glob" | "WebSearch" => Some(ui::glyph(assets::ICON_SEARCH, px(14.), theme::muted()).into_any_element()),
                        _ => None,
                    };
                    // A file or picture opens with a click on its row, so its details open with
                    // the chevron; any other row opens them wherever it is clicked.
                    let opens_file = !failed && (row.line.image().is_some() || row.line.file().is_some());
                    let details_tip = if row.details_open { "Hide the details" } else { "Show the details" };
                    let toggle_details = {
                        let panel = panel.clone();
                        move |cx: &mut App| {
                            panel.update(cx, |this, cx| this.toggle_tool_details(key, ix, row_ix, cx)).ok();
                        }
                    };
                    let chevron = row.has_details().then(|| {
                        let toggle = toggle_details.clone();
                        ui::clickable(SharedString::from(format!("claude-tool-chevron-{key}-{ix}-{row_ix}")))
                            .aria_expanded(row.details_open)
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(18.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|el| el.bg(theme::border_input()))
                            .explain(details_tip)
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .xsmall()
                                    .flex_none()
                                    .text_color(if failed { theme::red_text() } else { theme::muted() })
                                    .rotate(radians(if row.details_open { std::f32::consts::FRAC_PI_2 } else { 0. })),
                            )
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                toggle(cx);
                            })
                    });
                    let state = match row.ok {
                        _ if row.pending_permission.is_some() || row.asking.is_some() => "waiting for you",
                        _ if row.declined => "declined",
                        _ if row.denied => "denied",
                        None => "running",
                        Some(false) => "failed",
                        Some(true) => "",
                    };
                    let said = [row.line.verb.as_str(), row.line.detail.as_str(), state].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
                    let line = ui::press(SharedString::from(format!("claude-tool-{key}-{ix}-{row_ix}")), h_flex())
                        .aria_label(said)
                        .when(!opens_file && !row.has_details(), |line| line.role(Role::Label))
                        .gap_2()
                        .px(px(10.))
                        .h(tool_row_height())
                        .rounded(px(6.))
                        // the call that runs now is lit, so the eye finds it in a long list
                        .bg(lit)
                        .child(lead)
                        .child(
                            div()
                                .flex_none()
                                // the usual ones line up; a tool with a longer name takes its room
                                .min_w(px(42.))
                                .max_w(px(150.))
                                .truncate()
                                .text_color(verb_colour)
                                .child(SharedString::from(row.line.verb.clone())),
                        )
                        .children(icon)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .when(failed, |el| el.text_color(theme::muted()))
                                .child(SharedString::from(row.line.detail.clone())),
                        )
                        .children(counts)
                        .children(trailing)
                        .children(repo)
                        .children(chevron)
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
                                .explain(format!("Open {}", path.display()))
                                .on_click(move |_, _, cx| {
                                    let path = path.clone();
                                    panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::OpenFile { path, line: None })).ok();
                                })
                        })
                        // Any other call: a click shows or hides what it was given and gave back.
                        .when(row.has_details() && !opens_file, |el| {
                            el.cursor_pointer()
                                .hover(|el| el.bg(theme::hover()))
                                .explain(details_tip)
                                .on_click(move |_, _, cx| toggle_details(cx))
                        });
                    let line = if animate {
                        motion::enter(line, SharedString::from(format!("claude-tool-in-{key}-{ix}-{row_ix}")), item_rise(), cx)
                    } else {
                        line.into_any_element()
                    };
                    if detailed && row.details_open && row.has_details() {
                        v_flex().flex_none().child(line).child(tool_details(key, ix, row_ix, row, mono)).into_any_element()
                    } else {
                        line
                    }
                });
            let lines: Vec<AnyElement> = lines.collect();
            return v_flex()
                .border_1()
                .border_color(theme::border())
                .rounded(px(8.))
                .p(px(3.))
                .text_size(theme::font_small())
                .children(header)
                .child(if detailed {
                    v_flex().flex_none().children(lines)
                } else {
                    div()
                        .relative()
                        .flex_none()
                        .h(height)
                        .overflow_hidden()
                        .when(!lines.is_empty(), |window| {
                            window.child(v_flex().absolute().left_0().right_0().top(-offset).children(lines))
                        })
                })
                .into_any_element();
        }
        Item::Changes { files, open, undo, notes } => {
            // The Commit view's rows: the name coloured by how it changed, its folder small and
            // muted, the repo and the change on the right. A click shows the file's diff.
            let rows = files.iter().enumerate().map(|(row_ix, file)| {
                let (dir, name) = match file.detail.rsplit_once('/') {
                    Some((dir, name)) => (dir.to_string(), name.to_string()),
                    None => (String::new(), file.detail.clone()),
                };
                let colour = match file.change {
                    logic::Change::Modified => theme::blue_text(),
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
                ui::press(SharedString::from(format!("claude-change-{key}-{ix}-{row_ix}")), h_flex())
                    .aria_label(format!("{}, {side}, {} added, {} removed", file.detail, file.added, file.removed))
                    .h(px(CHANGE_ROW))
                    .px(px(6.))
                    .gap(px(6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|row| row.bg(theme::hover()))
                    .child(ui::file_icon(file_icons::for_file(&name)))
                    .child(div().flex_none().max_w(relative(0.6)).truncate().text_color(colour).child(name))
                    .child(div().flex_1().min_w_0().truncate().text_size(theme::font_tiny()).text_color(theme::muted()).child(dir))
                    .child(line_counts(file.added, file.removed, mono))
                    .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(side))
                    .explain(format!("Show the changes of {}", file.detail))
                    .on_click(move |_, _, cx| {
                        let path = path.clone();
                        panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::ShowChange(path))).ok();
                    })
            });
            // Folded to its header until clicked open; the list slides open and shut.
            let open = *open;
            let fold_key = format!("claude-changes-{key}-{ix}");
            let turn = motion::ease_fold(&fold_key, "chevron", if open { 1f32 } else { 0. }, window, cx);
            let full = CHANGE_ROW * files.len() as f32 + 8.;
            let height = motion::ease_fold(&fold_key, "height", px(if open { full } else { 0. }), window, cx);
            let title = match undo {
                Some(undo) if !wide => logic::short_changes_title(files, !matches!(undo.state, undo::UndoState::Done | undo::UndoState::Busy)),
                _ => logic::changes_title(files),
            };
            let toggle = panel.clone();
            v_flex()
                .border_1()
                .border_color(theme::border())
                .rounded(px(10.))
                .overflow_hidden()
                .child(
                    ui::press(SharedString::from(format!("claude-changes-{key}-{ix}")), h_flex())
                        .aria_label(title.clone())
                        .aria_expanded(open)
                        .h(px(if wide { 46. } else { 42. }))
                        .pl(px(if wide { 14. } else { 12. }))
                        .pr(px(if wide { 10. } else { 8. }))
                        .gap(px(if wide { 10. } else { 9. }))
                        .cursor_pointer()
                        .when(open || height > px(0.5), |header| header.border_b_1().border_color(theme::border()))
                        .child(ui::status(ui::Status::Done, px(if wide { 15. } else { 14. })))
                        .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(title))
                        .child({
                            let (added, removed) = logic::line_totals(files);
                            line_counts(added, removed, mono)
                        })
                        .child(ui::glyph(assets::ICON_CHEVRON_RIGHT, px(10.), theme::muted()).with_transformation(Transformation::rotate(radians(turn * std::f32::consts::FRAC_PI_2))))
                        .child(div().flex_1())
                        .children(undo.as_ref().map(|undo| render_undo(key, ix, undo, wide, blocked, panel)))
                        .children(files.first().map(|first| {
                            let (path, panel) = (first.path.clone(), panel.clone());
                            ui::button(SharedString::from(format!("claude-review-{key}-{ix}")), if wide { "Review diff" } else { "Review" }, ui::ButtonKind::Secondary, false)
                                .h(px(if wide { 28. } else { 26. }))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let path = path.clone();
                                    panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::ShowChange(path))).ok();
                                })
                        }))
                        .explain("Show or hide the changed files")
                        .on_click(move |_, _, cx| {
                            toggle.update(cx, |this, cx| this.toggle_changes(key, ix, cx)).ok();
                        }),
                )
                .children(notes.iter().enumerate().map(|(row, note)| {
                    div()
                        .px(px(if wide { 14. } else { 12. }))
                        .py(px(5.))
                        .text_size(theme::font_small())
                        .text_color(theme::muted())
                        .child(access::text(item_id(&format!("-note-{row}")), note.clone()))
                }))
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
            let mut line = format!("Took {}", logic::clock(*took));
            if let Some(tokens) = logic::tokens_line(*input, *output) {
                line.push_str(" · ");
                line.push_str(&tokens);
            }
            div().text_size(theme::font_small()).text_color(theme::muted()).child(access::text(item_id("-said"), line)).into_any_element()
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
            .child(div().flex_1().min_w_0().child(access::text(item_id("-said"), message.clone())))
            .into_any_element(),
        Item::Note(text) => {
            div().text_size(theme::font_small()).text_color(theme::muted()).child(access::text(item_id("-said"), text.clone())).into_any_element()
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

/// Undo in the Changes card; for a turn that was undone, that word and Redo.
fn render_undo(key: u64, ix: usize, undo: &undo::TurnChanges, wide: bool, blocked: bool, panel: &WeakEntity<ClaudePanel>) -> Div {
    let turn = undo.turn;
    let button = |label: &'static str, about: &'static str| {
        ui::button(SharedString::from(format!("claude-undo-{key}-{ix}")), label, ui::ButtonKind::Secondary, blocked)
            .h(px(if wide { 28. } else { 26. }))
            .explain(if blocked { "Wait until nothing works in these files any more" } else { about })
    };
    let undone = || div().text_size(theme::font_small()).text_color(theme::muted()).child("Undone");
    let row = h_flex().flex_none().gap(px(8.));
    let panel = panel.clone();
    match &undo.state {
        undo::UndoState::Busy => row.child(ui::status(ui::Status::Working, px(12.))),
        undo::UndoState::UndoneWith(_) => row.child(undone()),
        undo::UndoState::Done => row.child(button("Undo", "Put the files back to how they were before the prompt").on_click(move |_, window, cx| {
            cx.stop_propagation();
            if !blocked {
                panel.update(cx, |this, cx| this.ask_undo(key, turn, window, cx)).ok();
            }
        })),
        undo::UndoState::Undone { .. } => row.child(undone()).child(button("Redo", "Bring the changes of this turn back").on_click(move |_, _, cx| {
            cx.stop_propagation();
            if !blocked {
                panel.update(cx, |this, cx| this.redo(key, turn, cx)).ok();
            }
        })),
    }
}

/// The height of a file row in the Changes card.
const CHANGE_ROW: f32 = 26.;

/// "+12 −3": the lines a file (or the whole turn) gained in green and lost in red, as the
/// Commit view counts them. A count of nothing is left out; with both nothing, it is empty.
pub(crate) fn line_counts(added: u32, removed: u32, mono: &SharedString) -> Div {
    h_flex()
        .flex_none()
        .font_family(mono.clone())
        .text_size(theme::font_tiny())
        .gap(px(6.))
        .when(added > 0, |counts| counts.child(div().text_color(theme::green_text()).child(format!("+{added}"))))
        .when(removed > 0, |counts| counts.child(div().text_color(theme::red_text()).child(format!("\u{2212}{removed}"))))
}

/// A small title with selectable text below it, that wraps, and scrolls (with `scroll`, when
/// given) when it is higher than `most`.
pub(super) fn detail_part(id: SharedString, title: &'static str, text: SharedString, most: Pixels, scroll: Option<&ScrollHandle>, mono: &SharedString) -> Div {
    let text = SelectableText::new(SharedString::from(format!("{id}-text")), text);
    v_flex()
        .flex_none()
        .py(px(8.))
        .gap(px(4.))
        .child(div().flex_none().px(px(10.)).text_size(theme::font_tiny()).text_color(theme::muted()).child(title))
        .child(
            v_flex()
                .id(id)
                .flex_none()
                .max_h(most)
                .overflow_y_scroll()
                .when_some(scroll, |part, scroll| part.track_scroll(scroll))
                .px(px(10.))
                .child(div().flex_none().w_full().font_family(mono.clone()).text_color(theme::text_soft()).child(text)),
        )
}

/// What the call of `row` was given and what it gave back, each under its own small title, below
/// the row: selectable text that wraps, and scrolls when it is long.
fn tool_details(key: u64, ix: usize, row_ix: usize, row: &ToolRow, mono: &SharedString) -> AnyElement {
    let given = match row.name.as_str() {
        "Bash" => "Command",
        "Agent" | "Task" => "Prompt",
        "Edit" | "MultiEdit" => "Change",
        "Write" => "Content",
        _ => "Input",
    };
    let result = match row.name.as_str() {
        _ if row.ok == Some(false) => "Error",
        "Agent" | "Task" => "Result",
        _ => "Output",
    };
    let part = |title: &'static str, text: &String| {
        detail_part(format!("claude-tool-{title}-{key}-{ix}-{row_ix}").into(), title, text.clone().into(), px(240.), None, mono)
            .border_t_1()
            .border_color(theme::border())
    };
    let silent = match row.ok {
        None => Some("Still running: the output shows once it is done."),
        Some(_) if row.output.is_none() => Some("No output."),
        Some(_) => None,
    };
    v_flex()
        .flex_none()
        .bg(theme::raised())
        .children(row.detail.as_ref().map(|text| part(given, text)))
        .children(row.output.as_ref().map(|text| part(result, text)))
        .children(silent.map(|text| {
            div().px(px(10.)).py(px(8.)).border_t_1().border_color(theme::border()).text_color(theme::muted()).child(text)
        }))
        .into_any_element()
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
    if running && !open {
        status = status.child(ui::status(if asking { ui::Status::NeedsYou } else { ui::Status::Working }, px(12.)));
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
        status = status.child(div().flex_none().text_color(theme::text_soft()).child(format!("{count} steps")));
        if failed > 0 {
            status = status.child(div().flex_none().text_color(theme::red_text()).child(format!("{failed} failed")));
        }
    }
    // what it cost is in the line under the answer
    let took = group.elapsed();
    let stats = if took.is_zero() { String::new() } else { logic::clock(took) };
    let panel = panel.clone();
    let said = if asking {
        "Waiting for you".to_string()
    } else if running {
        format!("Running, {count} steps so far")
    } else if failed > 0 {
        format!("{count} steps, {failed} failed")
    } else {
        format!("{count} steps")
    };
    ui::press(SharedString::from(format!("claude-group-{key}-{ix}")), h_flex())
        .aria_label(said)
        .aria_expanded(open)
        .gap_2()
        .px(px(10.))
        .h(px(28.))
        .cursor_pointer()
        .rounded(px(6.))
        .hover(|el| el.bg(theme::hover()))
        .child(
            ui::glyph(assets::ICON_CHEVRON_RIGHT, px(10.), theme::muted())
                .with_transformation(Transformation::rotate(radians(turn * std::f32::consts::FRAC_PI_2))),
        )
        .child(status)
        .when(!stats.is_empty(), |el| {
            el.child(div().flex_none().font_family(mono.clone()).text_size(theme::font_tiny()).text_color(theme::muted()).child(stats))
        })
        .on_click(move |_, _, cx| {
            panel.update(cx, |this, cx| this.toggle_tool_group(key, ix, cx)).ok();
        })
        .into_any_element()
}
