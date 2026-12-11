//! Chat tool rendering: the Activity
//! disclosure with flat search and generic rows, and the memo/summary edit cards.

use std::sync::Arc;

use gpui::{
    AnyElement, Context, Div, SharedString, Transformation, Window, div, percentage, prelude::*, px,
};
use serde_json::Value;

use super::{
    ChatView, markdown,
    store::{Display, ToolPart},
    view::{icon, spinner},
};
use crate::ui::a11y::Accessible;
use crate::{
    meeting::ai_view::AiViewServices,
    ui::theme::{MEDIUM, Theme, radius},
    workspace::{edit_review, navigation::Route},
};

/// A tool's display title, for tools without their own line.
fn tool_title(name: &str) -> String {
    let mut text = name.replace('_', " ");
    if let Some(first) = text.get(..1) {
        text.replace_range(..1, &first.to_uppercase());
    }
    text
}

/// One plain line for a finished or running step, with no parameters.
fn step_line(tool: &ToolPart) -> String {
    let (input, output) = (&tool.input, &tool.output);
    fn text(value: &Value) -> Option<&str> {
        value.as_str().filter(|text| !text.trim().is_empty())
    }
    let meeting = text(&output["title"]);
    let folder = text(&input["folder_path"]);
    let running = tool.running();
    let line = match (tool.name.as_str(), running) {
        ("get_meeting", true) => "Reading a meeting".to_owned(),
        ("get_meeting", false) => {
            meeting.map_or("Read a meeting".to_owned(), |title| format!("Read {title}"))
        }
        ("get_meeting_transcript", true) => "Reading a transcript".to_owned(),
        ("get_meeting_transcript", false) => "Read a transcript".to_owned(),
        ("get_recurring_meeting_history", true) => "Looking at earlier meetings".to_owned(),
        ("get_recurring_meeting_history", false) => "Looked at earlier meetings".to_owned(),
        ("search_meeting_content", _) => match text(&input["query"]) {
            Some(query) if running => format!("Searching your notes for “{query}”"),
            Some(query) => format!("Searched your notes for “{query}”"),
            None if running => "Searching your notes".to_owned(),
            None => "Searched your notes".to_owned(),
        },
        ("find_related_meetings", true) => "Finding related meetings".to_owned(),
        ("find_related_meetings", false) => "Found related meetings".to_owned(),
        ("list_folders", true) => "Looking at your folders".to_owned(),
        ("list_folders", false) => "Looked at your folders".to_owned(),
        ("read_folder_material", true) => "Reading folder files".to_owned(),
        ("read_folder_material", false) => "Read folder files".to_owned(),
        ("create_folder", _) => match folder {
            Some(folder) if running => format!("Creating the folder {folder}"),
            Some(folder) => format!("Created the folder {folder}"),
            None if running => "Creating a folder".to_owned(),
            None => "Created a folder".to_owned(),
        },
        ("move_meetings_to_folder", true) => "Moving meetings".to_owned(),
        ("move_meetings_to_folder", false) => folder
            .map_or("Moved meetings".to_owned(), |folder| {
                format!("Moved meetings to {folder}")
            }),
        ("move_meeting_contents", true) => "Moving meeting notes".to_owned(),
        ("move_meeting_contents", false) => "Moved meeting notes".to_owned(),
        ("search_contacts", true) => "Searching your contacts".to_owned(),
        ("search_contacts", false) => "Searched your contacts".to_owned(),
        ("search_calendar_events", true) => "Searching your calendar".to_owned(),
        ("search_calendar_events", false) => "Searched your calendar".to_owned(),
        ("apply_session_correction", true) => "Correcting the note".to_owned(),
        ("apply_session_correction", false) => "Corrected the note".to_owned(),
        (name, _) => tool_title(name),
    };
    if running { format!("{line}…") } else { line }
}

/// "Nov 1", with the year only when it isn't this year.
fn local_time(value: &Value) -> Option<String> {
    let at = match value {
        Value::Number(ms) => chrono::DateTime::from_timestamp_millis(ms.as_f64()? as i64)?,
        Value::String(text) => chrono::DateTime::parse_from_rfc3339(text)
            .ok()?
            .with_timezone(&chrono::Utc),
        _ => return None,
    };
    use chrono::Datelike;
    (at.timestamp_millis() != 0).then(|| {
        let at = at.with_timezone(&chrono::Local);
        let format = if at.year() == chrono::Local::now().year() {
            "%b %-d"
        } else {
            "%b %-d, %Y"
        };
        at.format(format).to_string()
    })
}

/// The searched text, if any.
fn search_query(input: &Value) -> Option<String> {
    input["query"]
        .as_str()
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .map(str::to_owned)
}

fn search_results(output: &Value, untitled: &str) -> Vec<(String, String, String, Value)> {
    output["results"]
        .as_array()
        .or_else(|| output["meetings"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|result| {
            let id = result["id"].as_str()?.to_owned();
            let started = result["started_at"]
                .as_str()
                .filter(|at| !at.is_empty())
                .map(|at| Value::String(at.into()));
            Some((
                id,
                result["title"].as_str().unwrap_or(untitled).to_owned(),
                result["excerpt"].as_str().unwrap_or_default().to_owned(),
                started.unwrap_or_else(|| result["created_at"].clone()),
            ))
        })
        .collect()
}

fn unknown_error_text(cx: &gpui::App) -> String {
    let resolved = crate::i18n::t_resolved("unknown error", cx);
    if resolved.locale == crate::i18n::SOURCE_LOCALE {
        "Unknown error".to_owned()
    } else {
        resolved.text.to_owned()
    }
}

fn search_tool(name: &str) -> bool {
    matches!(
        name,
        "list_meetings" | "search_meetings" | "search_sessions"
    )
}

impl ChatView {
    /// The "Activity" disclosure: reasoning and every tool but the edit cards.
    pub(super) fn activity(
        &self,
        id: &str,
        parts: &[Display],
        streaming: bool,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let parts = parts
            .iter()
            .filter(|part| match part {
                Display::Reasoning(text) => !text.trim().is_empty(),
                Display::Tool(tool) => !tool.edit(),
                Display::Text(_) => false,
            })
            .collect::<Vec<_>>();
        if parts.is_empty() {
            return None;
        }
        let open = self.expanded.contains(id);
        let running = streaming
            || parts
                .iter()
                .any(|part| matches!(part, Display::Tool(tool) if tool.running()));
        let toggle = id.to_owned();
        let muted = colors.muted_foreground;
        let activity_label = crate::i18n::t_resolved("Activity", cx);
        Some(
            div()
                .my_2()
                .px_2()
                .py_1()
                .rounded(radius::LG)
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .id(SharedString::from(format!("chat-activity-{id}")))
                        .a11y_button(activity_label.text)
                        .a11y_language(activity_label.locale)
                        .aria_expanded(open)
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .text_xs()
                        .line_height(px(16.))
                        .text_color(muted)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_activity(&toggle, cx)),
                        )
                        .child(if running {
                            spinner("chat-activity-spinner", 12., muted).into_any_element()
                        } else {
                            icon("chat/BrainIcon.svg", 12., muted).into_any_element()
                        })
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .when(open, |view| view.font_weight(MEDIUM))
                                .child(activity_label.text),
                        )
                        .child(
                            icon("chat/ArrowRight01Icon.svg", 12., muted).when(open, |icon| {
                                icon.with_transformation(Transformation::rotate(percentage(0.25)))
                            }),
                        ),
                )
                .when(open, |view| {
                    let last = parts.len() - 1;
                    view.child(
                        div()
                            .mt_1()
                            .px_1()
                            .pt_2()
                            .border_t_1()
                            .border_color(colors.border)
                            .flex()
                            .flex_col()
                            .children(parts.into_iter().enumerate().map(|(index, part)| {
                                let row = match part {
                                    Display::Reasoning(text) => div()
                                        .flex()
                                        .items_start()
                                        .gap_2()
                                        .child(if streaming && index == last {
                                            spinner("chat-reasoning-spinner", 12., muted)
                                                .into_any_element()
                                        } else {
                                            icon("chat/BrainIcon.svg", 12., muted)
                                                .mt(px(2.))
                                                .into_any_element()
                                        })
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .text_xs()
                                                .line_height(px(16.))
                                                .text_color(muted)
                                                .child(SharedString::from(text.clone())),
                                        ),
                                    Display::Tool(tool) if search_tool(&tool.name) => {
                                        self.search_row(tool, colors, window, cx)
                                    }
                                    Display::Tool(tool) => self.generic_row(tool, colors),
                                    Display::Text(_) => div(),
                                };
                                // Rows collapse into a 6px gap.
                                row.when(index > 0, |row| row.mt(px(6.)))
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    /// A flat `Disclosure` row: icon (or spinner while running) and the title.
    fn flat_title(
        &self,
        id: &str,
        path: &'static str,
        title: String,
        running: bool,
        colors: &Theme,
    ) -> Div {
        let muted = colors.muted_foreground;
        div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .line_height(px(16.))
            .text_color(muted)
            .child(if running {
                spinner(
                    SharedString::from(format!("chat-tool-spinner-{id}")),
                    12.,
                    muted,
                )
                .into_any_element()
            } else {
                icon(path, 12., muted).into_any_element()
            })
            .child(div().min_w_0().flex_1().truncate().child(title))
    }

    /// A generic tool row inside the activity list: one plain line.
    fn generic_row(&self, tool: &ToolPart, colors: &Theme) -> Div {
        if tool.failed() {
            // The tool's own error is for the log, not the activity list.
            tracing::warn!(tool = %tool.name, error = ?tool.error, "chat tool failed");
        }
        let title = if tool.failed() {
            "A step didn't work this time".to_owned()
        } else {
            step_line(tool)
        };
        div().child(self.flat_title(
            &tool.id,
            "chat/Wrench01Icon.svg",
            title,
            tool.running(),
            colors,
        ))
    }

    /// The meeting search row: the searched text, details and a result carousel.
    fn search_row(
        &self,
        tool: &ToolPart,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let query = search_query(&tool.input);
        let title = match (tool.state.as_str(), &query) {
            ("output-available", Some(query)) => format!("Searched your meetings for “{query}”"),
            ("output-available", None) => "Looked through your meetings".to_owned(),
            ("output-error", _) => "The search didn't work this time".to_owned(),
            (_, Some(query)) => format!("Searching your meetings for “{query}”…"),
            (_, None) => "Searching your meetings…".to_owned(),
        };
        let muted = colors.muted_foreground;
        let body = (tool.state == "output-available").then(|| {
            let results = search_results(&tool.output, crate::i18n::t("Untitled", cx));
            if results.is_empty() {
                div()
                    .py_2()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .line_height(px(16.))
                    .text_color(muted)
                    .child("No results found")
            } else {
                self.carousel(&tool.id, results, colors, window, cx)
            }
        });
        div()
            .child(self.flat_title(
                &tool.id,
                "chat/Search01Icon.svg",
                title,
                tool.running(),
                colors,
            ))
            .children(body.map(|body| div().mt_1().pl_5().child(body)))
    }

    /// The results carousel: one card per view below `sm`, two from `sm`, three from `lg`.
    fn carousel(
        &self,
        id: &str,
        results: Vec<(String, String, String, Value)>,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let width = f32::from(window.viewport_size().width);
        let per_view = if width >= 1024. {
            3
        } else if width >= 640. {
            2
        } else {
            1
        };
        let max_start = results.len().saturating_sub(per_view);
        let start = self.carousels.get(id).copied().unwrap_or(0).min(max_start);
        let muted = colors.muted_foreground;
        let arrow = |path: &'static str, left: bool, target: usize| {
            let key = id.to_owned();
            div()
                .id(SharedString::from(format!(
                    "chat-carousel-{}-{id}",
                    if left { "previous" } else { "next" }
                )))
                .a11y_button(if left {
                    "Previous results"
                } else {
                    "Next results"
                })
                .absolute()
                .top_0()
                .bottom_0()
                .when(left, |view| view.left(px(-16.)))
                .when(!left, |view| view.right(px(-16.)))
                .flex()
                .items_center()
                .child(
                    div()
                        .size_6()
                        .rounded(radius::CONTROL)
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_color(colors.input)
                        .bg(colors.muted)
                        .cursor_pointer()
                        .hover(|style| style.bg(colors.accent))
                        .child(icon(path, 16., colors.foreground)),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.carousels.insert(key.clone(), target);
                    cx.notify();
                }))
        };
        div()
            .relative()
            .mx(px(-4.))
            .child(
                div()
                    .overflow_hidden()
                    .child(div().flex().ml(px(-8.)).children(
                        results.into_iter().skip(start).take(per_view).map(
                            |(session, title, excerpt, created)| {
                                let date = local_time(&created);
                                let open = session.clone();
                                div()
                                    .flex_basis(gpui::relative(1. / per_view as f32))
                                    .flex_shrink_0()
                                    .min_w_0()
                                    .pl_1()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "chat-search-result-{session}"
                                            )))
                                            .a11y_button(match &date {
                                                Some(date) => format!("{title}, {date}"),
                                                None => title.to_string(),
                                            })
                                            .aria_description(excerpt.to_string())
                                            .h_full()
                                            .rounded(radius::LG)
                                            .border_1()
                                            .border_color(colors.border)
                                            .bg(colors.muted)
                                            .px_2()
                                            .py(px(2.))
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                crate::telemetry::track(
                                                    "search_result_opened",
                                                    &[
                                                        (
                                                            "entry_point",
                                                            serde_json::json!("chat_search"),
                                                        ),
                                                        (
                                                            "result_type",
                                                            serde_json::json!("session"),
                                                        ),
                                                    ],
                                                );
                                                let route =
                                                    Route::Session(desktop_runtime::SessionId(
                                                        open.as_str().into(),
                                                    ));
                                                this.open_route(route, cx);
                                            }))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .text_xs()
                                                    .line_height(px(16.))
                                                    .child(
                                                        div().truncate().font_weight(MEDIUM).child(
                                                            if title.is_empty() {
                                                                crate::i18n::t("Untitled", cx)
                                                                    .to_owned()
                                                            } else {
                                                                title
                                                            },
                                                        ),
                                                    )
                                                    .children(date.map(|date| {
                                                        div()
                                                            .text_size(px(11.))
                                                            .line_height(px(16.5))
                                                            .text_color(muted)
                                                            .child(date)
                                                    }))
                                                    // No placeholder when a meeting has no excerpt yet.
                                                    .when(!excerpt.is_empty(), |card| {
                                                        card.child(
                                                            div()
                                                                .text_color(muted)
                                                                .line_clamp(3)
                                                                .child(excerpt),
                                                        )
                                                    }),
                                            ),
                                    )
                            },
                        ),
                    )),
            )
            .when(start > 0, |view| {
                view.child(arrow("chat/ArrowLeft02Icon.svg", true, start - 1))
            })
            .when(start < max_start, |view| {
                view.child(arrow("chat/ArrowRight02Icon.svg", false, start + 1))
            })
    }

    /// The memo or summary edit card with its review actions.
    pub(super) fn edit_card(
        &self,
        tool: &ToolPart,
        style: &markdown::Style,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let memo = tool.name == "edit_memo";
        let status = tool.output["status"].as_str().filter(|_| tool.done());
        let (running, failed) = (tool.running(), tool.failed());
        let label = match (memo, running, failed, status) {
            (true, true, ..) => "Edit memo — review tab opened",
            (false, true, ..) => "Edit summary — review tab opened",
            (true, _, true, _) => "Memo edit failed",
            (false, _, true, _) => "Summary edit failed",
            (true, _, _, Some("applied")) => "Memo updated",
            (false, _, _, Some("applied")) => "Summary updated",
            (true, _, _, Some("declined")) => "Memo edit declined",
            (false, _, _, Some("declined")) => "Summary edit declined",
            (true, ..) => "Edit memo",
            (false, ..) => "Edit summary",
        };
        let icon_color = if failed {
            colors.alert_foreground
        } else if status == Some("applied") {
            colors.success
        } else {
            colors.muted_foreground
        };
        let content = tool.input["content"].as_str().unwrap_or_default();
        let pending = cx
            .try_global::<AiViewServices>()
            .is_some_and(|services| services.approvals.is_pending(&tool.id));
        let footer_error = |text: String| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .border_t_1()
                .border_color(colors.alert_border)
                .bg(colors.alert)
                .px(px(14.))
                .py(px(10.))
                .child(icon(
                    "chat/CancelCircleIcon.svg",
                    16.,
                    colors.alert_foreground,
                ))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(19.5))
                        .text_color(colors.alert_foreground)
                        .child(text),
                )
        };
        let error = (status == Some("error")).then(|| {
            tool.output["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| unknown_error_text(cx))
        });
        let candidates = tool.output["candidates"]
            .as_array()
            .filter(|candidates| !memo && !candidates.is_empty())
            .cloned();
        let preview_style = markdown::Style {
            colors: Theme {
                foreground: colors.muted_foreground,
                ..*colors
            },
            ..style.clone()
        };
        let id: Arc<str> = tool.id.as_str().into();
        div()
            .my(px(10.))
            .overflow_hidden()
            .rounded(radius::LG)
            .border_1()
            .border_color(if failed {
                colors.alert_border
            } else {
                colors.border.opacity(0.8)
            })
            // GPUI paints a shadow under the whole box; the chat's surface keeps it outside.
            .bg(self.surface(window))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(14.))
                    .py_2()
                    .text_size(px(13.))
                    .line_height(px(19.5))
                    .map(|header| {
                        if failed {
                            header.bg(colors.alert).text_color(colors.alert_foreground)
                        } else {
                            header
                                .bg(colors.muted.opacity(0.8))
                                .text_color(colors.muted_foreground)
                        }
                    })
                    .child(if running {
                        spinner(
                            SharedString::from(format!("chat-edit-spinner-{}", tool.id)),
                            16.,
                            colors.muted_foreground,
                        )
                        .into_any_element()
                    } else {
                        icon("chat/PencilIcon.svg", 16., icon_color).into_any_element()
                    })
                    .child(div().font_weight(MEDIUM).child(label)),
            )
            .when(!content.is_empty(), |card| {
                let blocks = markdown::parse(content);
                card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .px(px(14.))
                        .py(px(10.))
                        .child(
                            div()
                                .overflow_hidden()
                                .rounded(radius::MD)
                                .border_1()
                                .border_color(colors.border.opacity(0.8))
                                .bg(colors.card)
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "chat-edit-preview-{}",
                                            tool.id
                                        )))
                                        .max_h(px(256.))
                                        .overflow_y_scroll()
                                        .px_3()
                                        .py(px(10.))
                                        .text_color(colors.muted_foreground)
                                        .child(markdown::render_preview(
                                            &blocks,
                                            &preview_style,
                                            &format!("chat-edit-md-{}", tool.id),
                                        )),
                                ),
                        ),
                )
            })
            .when(failed, |card| {
                card.child(footer_error(
                    tool.error.clone().unwrap_or_else(|| unknown_error_text(cx)),
                ))
            })
            .when_some(error, |card, error| {
                card.child(footer_error(error))
                    .when_some(candidates, |card, candidates| {
                        card.child(
                            div().px(px(14.)).pb(px(10.)).child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .rounded(radius::MD)
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.muted)
                                    .p_2()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(colors.muted_foreground)
                                    .children(candidates.iter().map(|candidate| {
                                        format!(
                                            "{} ({})",
                                            candidate["title"].as_str().unwrap_or_default(),
                                            candidate["enhancedNoteId"]
                                                .as_str()
                                                .unwrap_or_default()
                                        )
                                    })),
                            ),
                        )
                    })
            })
            .when(pending, |card| {
                let (decline, apply) = (id.clone(), id.clone());
                card.child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .border_t_1()
                        .border_color(colors.border.opacity(0.8))
                        .px(px(14.))
                        .py(px(10.))
                        .child(
                            edit_review::button(
                                format!("chat-edit-decline-{id}"),
                                crate::i18n::t("Decline", cx),
                                false,
                                true,
                                colors,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.review_edit(decline.clone(), false, cx),
                            )),
                        )
                        .child(
                            edit_review::button(
                                format!("chat-edit-apply-{id}"),
                                if memo {
                                    crate::i18n::t("Apply to memo", cx)
                                } else {
                                    crate::i18n::t("Apply to summary", cx)
                                },
                                true,
                                true,
                                colors,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.review_edit(apply.clone(), true, cx),
                            )),
                        ),
                )
            })
            .into_any_element()
    }

    /// The card's Decline / Apply. A failure leaves the edit pending.
    fn review_edit(&mut self, id: Arc<str>, approved: bool, cx: &mut Context<Self>) {
        edit_review::decide(
            self.runtime.clone(),
            self.workspace.clone(),
            id,
            approved,
            cx,
        )
        .detach();
        cx.notify();
    }
}
