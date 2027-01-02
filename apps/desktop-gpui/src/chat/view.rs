mod body;

use std::time::Duration;

use chrono::Utc;
use desktop_runtime::SessionId;
use gpui::{
    Animation, AnimationExt, AnyElement, App, Context, Div, Entity, FontWeight, Hsla, KeyDownEvent,
    MouseButton, Render, SharedString, Stateful, Svg, Transformation, Window, anchored, canvas,
    deferred, div, percentage, point, prelude::*, px, svg,
};
use serde_json::Value;

use super::{
    ChatView, Entry, markdown, state,
    store::Display,
    voice::{self, VoicePhase},
};
use crate::ui::a11y::Accessible;
use crate::{
    chat::state::{ChatEvent, ChatMode},
    ui::theme::{Theme, monospace_font, radius, theme},
    workspace::navigation::Route,
};

/// Lowercased words separated by single spaces, for exact quote matching.
fn normalized_words(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_alphanumeric() {
                ch.to_lowercase().next().unwrap_or(ch)
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Quoted phrases of at least three words in an answer.
fn quoted_needles(text: &str) -> Vec<String> {
    let mut needles = Vec::new();
    for quote in ['"', '“', '«'] {
        let close = match quote {
            '"' => '"',
            '“' => '”',
            _ => '»',
        };
        let mut rest = text;
        while let Some(start) = rest.find(quote) {
            let after = &rest[start + quote.len_utf8()..];
            let Some(end) = after.find(close) else {
                break;
            };
            let normalized = normalized_words(&after[..end]);
            if normalized.split_whitespace().count() >= 3 {
                needles.push(normalized);
            }
            rest = &after[end + close.len_utf8()..];
        }
    }
    needles
}

const FLOATING_MAX_WIDTH: f32 = 650.;
const CTA_MAX_WIDTH: f32 = 640.;
const RIGHT_PANEL_MIN_WIDTH: f32 = 320.;
const REVEAL: Duration = Duration::from_millis(70);

pub(super) fn icon(path: &'static str, size: f32, color: Hsla) -> Svg {
    svg()
        .path(path)
        .size(px(size))
        .flex_none()
        .text_color(color)
}

pub fn spinner(id: impl Into<gpui::ElementId>, size: f32, color: Hsla) -> impl IntoElement {
    icon("chat/LoaderCircleIcon.svg", size, color).with_animation(
        id,
        Animation::new(Duration::from_secs(1)).repeat(),
        |icon, delta| icon.with_transformation(Transformation::rotate(percentage(delta))),
    )
}

/// The right panel's share of the window: 30% by default, 20–50%, at least 320px.
pub fn reserved_width(chat: &Entity<ChatView>, window: &Window, cx: &App) -> f32 {
    let chat = chat.read(cx);
    if chat.mode != ChatMode::RightPanelOpen {
        return 0.;
    }
    let total = f32::from(window.viewport_size().width);
    (total * chat.right_fraction).max(RIGHT_PANEL_MIN_WIDTH)
}

struct ResizeChat;

pub fn right_panel(chat: &Entity<ChatView>, window: &Window, cx: &App) -> Option<AnyElement> {
    let width = reserved_width(chat, window, cx);
    if width == 0. {
        return None;
    }
    let colors = theme(window);
    let resize = chat.clone();
    Some(
        div()
            .id("chat-right-panel")
            .relative()
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .bg(colors.card)
            .border_x_1()
            .pt(crate::zoom::below_window_buttons(cx))
            .border_color(colors.border)
            .overflow_hidden()
            .on_drag_move(move |event: &gpui::DragMoveEvent<ResizeChat>, window, cx| {
                let total = f32::from(window.viewport_size().width);
                if total > 0. {
                    let fraction = (total - f32::from(event.event.position.x)) / total;
                    resize.update(cx, |chat, cx| {
                        chat.right_fraction = fraction.clamp(0.2, 0.5);
                        cx.notify();
                    });
                }
            })
            .child(chat.clone())
            .child(
                div()
                    .id("chat-right-panel-resize")
                    .absolute()
                    .left_0()
                    .top_0()
                    .w(px(4.))
                    .h_full()
                    .cursor_col_resize()
                    .on_drag(ResizeChat, |_, _, _, cx| cx.new(|_| gpui::Empty)),
            )
            .into_any_element(),
    )
}

/// The floating button or floating chat drawn over the main surface.
pub fn overlay(
    chat: &Entity<ChatView>,
    route: &Route,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let colors = theme(window);
    let mode = chat.read(cx).mode;
    // The empty tab's control sits 6px higher than on note pages.
    let lift = if matches!(route, Route::Empty) {
        px(6.)
    } else {
        px(0.)
    };
    match mode {
        ChatMode::FloatingClosed if state::shows_cta(route) => {
            let open = chat.clone();
            let cta = if matches!(route, Route::Task(_)) {
                crate::i18n::t_resolved("Work on this task", cx)
            } else {
                crate::i18n::t_resolved("Ask anything", cx)
            };
            Some(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .items_center()
                    .px_4()
                    .pb(px(12.) + lift)
                    .child(
                        div()
                            .id("chat-cta")
                            .a11y_button(cta.text)
                            .a11y_language(cta.locale)
                            .w_full()
                            .max_w(px(CTA_MAX_WIDTH))
                            .h(px(40.))
                            .flex()
                            .items_center()
                            .px_4()
                            .rounded(radius::CONTROL)
                            .border_1()
                            .border_color(colors.app_floating_border)
                            .bg(colors.app_floating_chrome)
                            .shadow_md()
                            .cursor_text()
                            .text_sm()
                            .line_height(px(20.))
                            .text_color(colors.muted_foreground)
                            .on_click(move |_, window, cx| {
                                open.update(cx, |chat, cx| chat.event(ChatEvent::Open, window, cx))
                            })
                            .child(div().flex_1().min_w_0().truncate().child(cta.text))
                            .when(matches!(route, Route::Empty), |bar| {
                                bar.child(suggestion_chip(chat, &colors, cx))
                            }),
                    )
                    .into_any_element(),
            )
        }
        ChatMode::FloatingOpen => {
            let close = chat.clone();
            let state = chat.read(cx);
            let measured = state.panel_height.clone();
            let height = measured.get();
            // The panel grows upward from its composer; closing is instant.
            let reveal = state
                .revealed_at
                .filter(|at| height > 0. && at.elapsed() < REVEAL)
                .map(|_| state.reveals);
            let panel = div()
                .id("chat-floating-panel")
                .occlude()
                .w_full()
                .max_w(px(FLOATING_MAX_WIDTH))
                .when(reveal.is_none(), |view| view.max_h_full())
                .when(reveal.is_some(), |view| view.h(px(height)).flex_shrink_0())
                .flex()
                .flex_col()
                .min_h_0()
                .overflow_hidden()
                .rounded(radius::XL)
                .border_1()
                .border_color(colors.app_floating_border)
                .border_t_1()
                .bg(colors.app_floating_chrome)
                .shadow_md()
                .child(chat.clone())
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), _, _| measured.set(f32::from(bounds.size.height)),
                    )
                    .absolute()
                    .inset_0(),
                );
            let panel = match reveal {
                Some(generation) => {
                    const START: f32 = 45.;
                    div()
                        .w_full()
                        .max_w(px(FLOATING_MAX_WIDTH))
                        .flex()
                        .flex_col()
                        .justify_end()
                        .overflow_hidden()
                        .child(panel)
                        .with_animation(
                            ("chat-reveal", generation),
                            Animation::new(REVEAL),
                            move |view, delta| view.h(px(START + (height - START) * delta)),
                        )
                        .into_any_element()
                }
                None => panel.into_any_element(),
            };
            Some(
                div()
                    .id("chat-floating-frame")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .items_center()
                    .px(px(11.))
                    .pt(px(46.))
                    .pb(px(7.) + lift)
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        close.update(cx, |chat, cx| {
                            if chat.draft_empty(cx) {
                                chat.event(ChatEvent::Close, window, cx);
                            }
                        })
                    })
                    .child(panel)
                    .into_any_element(),
            )
        }
        _ => None,
    }
}

/// Home's one suggestion inside the Ask bar; it sends its prompt the way the chat's own
/// suggestions do.
fn suggestion_chip(chat: &Entity<ChatView>, colors: &Theme, cx: &App) -> Stateful<Div> {
    let label = crate::i18n::t_resolved("List action items", cx);
    let prompt = crate::i18n::t(
        "What are my outstanding action items across my meetings?",
        cx,
    );
    let chat = chat.clone();
    div()
        .id("chat-cta-suggestion")
        .a11y_button(label.text)
        .a11y_language(label.locale)
        .flex_none()
        .h(px(26.))
        .px_2p5()
        .flex()
        .items_center()
        .gap_1()
        .rounded(radius::CONTROL)
        .border_1()
        .border_color(colors.border)
        .bg(colors.background)
        .text_xs()
        .text_color(colors.foreground)
        .cursor_pointer()
        .hover(|style| style.bg(colors.accent))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            chat.update(cx, |chat, cx| {
                chat.event(ChatEvent::Open, window, cx);
                chat.send_suggestion(prompt.to_owned(), cx);
            })
        })
        .child(icon(
            "chat/ListChecksIcon.svg",
            12.,
            colors.muted_foreground,
        ))
        .child(label.text)
}

impl ChatView {
    /// The background behind messages: the floating panel's, or the card in the right panel.
    pub(super) fn surface(&self, window: &Window) -> Hsla {
        let colors = theme(window);
        if self.mode == ChatMode::RightPanelOpen {
            colors.card
        } else {
            colors.app_floating_chrome
        }
    }

    fn toolbar_button(
        &self,
        id: &'static str,
        path: &'static str,
        size: f32,
        colors: &Theme,
        listener: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let label = crate::i18n::t_resolved(
            match id {
                "chat-new" => "New chat",
                "chat-float" => "Float chat",
                "chat-close" => "Close chat",
                _ => "Open in right panel",
            },
            cx,
        );
        div()
            .id(id)
            .a11y_button(label.text)
            .a11y_language(label.locale)
            .group(id)
            .size(px(size))
            .rounded(radius::CONTROL)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(colors.muted.opacity(0.8)))
            .active(|style| style.bg(colors.muted))
            .on_click(cx.listener(move |this, _, window, cx| listener(this, window, cx)))
            .child(
                icon(path, 16., colors.muted_foreground)
                    .group_hover(id, |style| style.text_color(colors.foreground)),
            )
    }

    fn toolbar(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let colors = theme(window);
        let right = self.mode == ChatMode::RightPanelOpen;
        let button = if right { 28. } else { 32. };
        let actions = if right {
            vec![
                self.toolbar_button(
                    "chat-new",
                    "chat/PlusIcon.svg",
                    button,
                    &colors,
                    |this, _, cx| this.new_chat(cx),
                    cx,
                ),
                self.toolbar_button(
                    "chat-float",
                    "chat/PictureInPictureIcon.svg",
                    button,
                    &colors,
                    |this, window, cx| this.event(ChatEvent::Open, window, cx),
                    cx,
                ),
                self.toolbar_button(
                    "chat-close",
                    "chat/XIcon.svg",
                    button,
                    &colors,
                    |this, window, cx| this.event(ChatEvent::Close, window, cx),
                    cx,
                ),
            ]
        } else {
            vec![
                self.toolbar_button(
                    "chat-new",
                    "chat/PlusIcon.svg",
                    button,
                    &colors,
                    |this, _, cx| this.new_chat(cx),
                    cx,
                ),
                self.toolbar_button(
                    "chat-right",
                    "workspace/SidebarLeftIcon.svg",
                    button,
                    &colors,
                    |this, window, cx| this.event(ChatEvent::OpenRightPanel, window, cx),
                    cx,
                ),
            ]
        };
        let open = self.history_open;
        let history_label = crate::i18n::t_resolved("Chat history", cx);
        let trigger = div()
            .id("chat-history")
            .a11y_button(history_label.text)
            .a11y_language(history_label.locale)
            .aria_expanded(open)
            .group("chat-history")
            .relative()
            .h(px(button))
            .ml(px(-8.))
            .px_3()
            .rounded(radius::CONTROL)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .when(open, |view| view.bg(colors.muted.opacity(0.8)))
            .hover(|style| style.bg(colors.muted.opacity(0.8)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_history(cx)))
            .child(icon("chat/HistoryIcon.svg", 16., colors.muted_foreground))
            .child(icon(
                if open {
                    "ArrowUp01Icon.svg"
                } else {
                    "ArrowDown01Icon.svg"
                },
                14.,
                colors.muted_foreground,
            ))
            .when(open, |view| {
                view.child(self.history_menu(right, window, cx))
            });
        div()
            .flex()
            .flex_shrink_0()
            .when(right, |view| view.h(px(36.)).items_start().pt(px(9.)))
            .when(!right, |view| view.h(px(44.)).items_center())
            // A hairline once there's a thread, so answers scroll cleanly under the header.
            .when(!self.entries.is_empty(), |view| {
                view.border_b_1().border_color(colors.border)
            })
            .child(
                div()
                    .flex()
                    .size_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .when(right, |view| view.pl_3().pr_1())
                    .when(!right, |view| view.px_3())
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .child(trigger),
                    )
                    .child(div().flex().flex_none().items_center().children(actions)),
            )
    }

    fn history_menu(&self, right: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = theme(window);
        let now = Utc::now();
        let items = self.groups.iter().map(|group| {
            let active = self.group.as_ref() == Some(&group.id);
            let id = group.id.clone();
            div()
                .id(SharedString::from(format!("chat-group-{}", group.id)))
                .a11y_menu_check(group.title.to_string(), active)
                .w_full()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(10.))
                .py(px(6.))
                .rounded(radius::MD)
                .cursor_pointer()
                .when(active, |view| {
                    view.bg(colors.muted).hover(|s| s.bg(colors.accent))
                })
                .when(!active, |view| {
                    view.hover(|s| s.bg(colors.accent))
                        .active(|s| s.bg(colors.muted))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.select_group(id.clone(), cx)))
                .child(icon(
                    "chat/MessageCircleIcon.svg",
                    14.,
                    colors.muted_foreground,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_sm()
                                .line_height(px(20.))
                                .font_weight(crate::ui::theme::MEDIUM)
                                .text_color(if active {
                                    colors.foreground
                                } else {
                                    colors.muted_foreground
                                })
                                .child(SharedString::from(group.title.clone())),
                        )
                        .child(
                            div()
                                .mt(px(2.))
                                .text_size(px(11.))
                                .line_height(px(16.))
                                .text_color(colors.muted_foreground)
                                .child(
                                    group
                                        .created_at
                                        .map(|at| state::distance_to_now(at, now))
                                        .unwrap_or_default(),
                                ),
                        ),
                )
        });
        let panel = div()
            .id("chat-history-menu")
            .a11y_group(gpui::Role::Menu, "Recent chats")
            .occlude()
            .w(px(288.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.history_open = false;
                cx.notify();
            }))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .p(px(6.))
                    .rounded(radius::LG)
                    .border_1()
                    .border_color(colors.app_floating_border)
                    .bg(colors.app_floating_panel)
                    .text_color(colors.popover_foreground)
                    .child(
                        div()
                            .px_2()
                            .py(px(6.))
                            .text_size(px(10.))
                            .line_height(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.muted_foreground)
                            .child("RECENT CHATS"),
                    )
                    .when(self.groups.is_empty(), |view| {
                        view.child(
                            div()
                                .px_3()
                                .py_6()
                                .flex()
                                .flex_col()
                                .items_center()
                                .child(
                                    icon(
                                        "chat/MessageCircleIcon.svg",
                                        24.,
                                        colors.muted_foreground.opacity(0.7),
                                    )
                                    .mb(px(6.)),
                                )
                                .child({
                                    let empty_label =
                                        crate::i18n::t_resolved("No recent chats", cx);
                                    div()
                                        .id("chat-history-empty")
                                        .a11y_text(empty_label.text)
                                        .a11y_language(empty_label.locale)
                                        .text_xs()
                                        .line_height(px(16.))
                                        .text_color(colors.muted_foreground)
                                        .child(empty_label.text)
                                }),
                        )
                    })
                    .when(!self.groups.is_empty(), |view| {
                        view.child(div().flex().flex_col().gap(px(2.)).children(items))
                    }),
            );
        let placement = if right {
            div().absolute().left_0().top_full().mt_1()
        } else {
            div().absolute().left_full().top_0().ml_1()
        };
        placement
            .child(deferred(
                anchored().snap_to_window_with_margin(px(8.)).child(panel),
            ))
            .into_any_element()
    }

    fn timestamp(
        &self,
        at: Option<chrono::DateTime<Utc>>,
        with_day: bool,
        colors: &Theme,
        cx: &App,
    ) -> Option<Div> {
        let locale = crate::i18n::current_locale(cx);
        at.map(|at| {
            div()
                .text_xs()
                .line_height(px(16.))
                .text_color(colors.muted_foreground)
                .child(state::local_timestamp_for_locale(at, with_day, locale))
        })
    }

    /// A reply's visible parts in order: its text segments and the edit cards between them.
    fn visible_parts(
        &self,
        entry: &Entry,
        style: &markdown::Style,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut segment = 0;
        let mut parts = Vec::new();
        for part in &entry.message.parts {
            match part {
                Display::Text(_) => {
                    if let Some(blocks) = entry.blocks.get(segment) {
                        let key = if segment == 0 {
                            format!("chat-md-{}", entry.message.id)
                        } else {
                            format!("chat-md-{}-{segment}", entry.message.id)
                        };
                        parts.push(markdown::render(blocks, style, &key));
                    }
                    segment += 1;
                }
                Display::Tool(tool) if tool.edit() && !entry.message.user => {
                    parts.push(self.edit_card(tool, style, colors, window, cx));
                }
                _ => {}
            }
        }
        parts
    }

    /// Verified transcript sources explicitly cited by `[cite:<source_id>]`, or exact quotes
    /// the answer takes from its own note's saved transcript while that note is still open.
    /// Uncited tool results and paraphrases never create a source card.
    fn message_sources(
        &self,
        entry: &Entry,
        colors: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if entry.message.user {
            return None;
        }
        let mut available: Vec<Value> = Vec::new();
        for part in &entry.message.parts {
            let Display::Tool(tool) = part else {
                continue;
            };
            if !tool.done() {
                continue;
            }
            let Some(list) = tool.output.get("sources").and_then(Value::as_array) else {
                continue;
            };
            for source in list {
                let Some(source_id) = source["source_id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                else {
                    continue;
                };
                let Some(session) = source["meeting_id"].as_str() else {
                    continue;
                };
                let Some(text) = source["text"]
                    .as_str()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                else {
                    continue;
                };
                let start_ms = source["start_ms"].as_i64().unwrap_or(0);
                let duplicate = available.iter().any(|known| {
                    known["source_id"].as_str() == Some(source_id)
                        || (known["meeting_id"].as_str() == Some(session)
                            && known["start_ms"].as_i64().unwrap_or(0) == start_ms
                            && known["text"].as_str().map(str::trim) == Some(text))
                });
                if !duplicate {
                    available.push(source.clone());
                }
            }
        }
        // Only source objects explicitly referenced by a verifiable [cite:<source_id>]
        // marker in the answer qualify. Retrieved-but-unreferenced segments never appear.
        let mut sources: Vec<Value> = Vec::new();
        for id in super::store::source_marker_ids(&entry.message.raw_text()) {
            let Some(source) = available
                .iter()
                .find(|source| source["source_id"].as_str().map(str::trim) == Some(id.as_str()))
            else {
                continue;
            };
            if !sources
                .iter()
                .any(|known| known["source_id"].as_str() == source["source_id"].as_str())
            {
                sources.push(source.clone());
                if sources.len() >= 6 {
                    break;
                }
            }
        }
        let has_explicit_citations = !sources.is_empty();
        if !has_explicit_citations
            && self.context.is_some()
            && entry.message.context_session == self.context
            && self.context_sources_for == self.context
            && !self.context_sources.is_empty()
        {
            let needles = quoted_needles(&entry.message.text());
            if !needles.is_empty() {
                for source in &self.context_sources {
                    let hay = normalized_words(&source.text);
                    if needles.iter().any(|needle| hay.contains(needle.as_str())) {
                        sources.push(serde_json::json!({
                            "meeting_id": source.session_id,
                            "meeting_title": source.meeting_title,
                            "speaker": source.speaker,
                            "start_ms": source.start_ms,
                            "end_ms": source.end_ms,
                            "text": source.text,
                        }));
                        if sources.len() >= 6 {
                            break;
                        }
                    }
                }
            }
        }
        if sources.is_empty() {
            return None;
        }
        let heading = crate::i18n::t_resolved("Sources", cx);
        let muted = colors.muted_foreground;
        Some(
            div()
                .mt_2()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .line_height(px(16.))
                        .font_weight(crate::ui::theme::MEDIUM)
                        .text_color(muted)
                        .child(heading.text),
                )
                .children(sources.into_iter().enumerate().map(|(index, source)| {
                    let session_id = source["meeting_id"].as_str().unwrap_or_default().to_owned();
                    let title = source["meeting_title"]
                        .as_str()
                        .filter(|title| !title.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| crate::i18n::t("Meeting", cx).to_owned());
                    let speaker = source["speaker"]
                        .as_str()
                        .filter(|speaker| !speaker.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| crate::i18n::t("Speaker", cx).to_owned());
                    let text = source["text"]
                        .as_str()
                        .unwrap_or_default()
                        .trim()
                        .to_owned();
                    let start_ms = source["start_ms"].as_i64().unwrap_or(0).max(0);
                    let seconds = start_ms / 1000;
                    let stamp = if seconds >= 3600 {
                        format!(
                            "{}:{:02}:{:02}",
                            seconds / 3600,
                            (seconds % 3600) / 60,
                            seconds % 60
                        )
                    } else {
                        format!("{}:{:02}", seconds / 60, seconds % 60)
                    };
                    let label = format!("{title}, {speaker}, {stamp}");
                    div()
                        .id(SharedString::from(format!(
                            "chat-source-{}-{index}",
                            entry.message.id
                        )))
                        .a11y_button(label.clone())
                        .aria_description(text.clone())
                        .w_full()
                        .max_w(px(560.))
                        .rounded(radius::SM)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.muted.opacity(0.45))
                        .px_2()
                        .py_1()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .cursor_pointer()
                        .hover(|style| style.bg(colors.accent))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_source(SessionId(session_id.clone().into()), start_ms, cx)
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .line_height(px(16.))
                                .text_color(muted)
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .font_weight(crate::ui::theme::MEDIUM)
                                        .text_color(colors.foreground)
                                        .child(SharedString::from(title)),
                                )
                                .child(SharedString::from(format!("{speaker} · {stamp}"))),
                        )
                        .child(
                            div()
                                .text_xs()
                                .line_height(px(16.))
                                .text_color(muted)
                                .line_clamp(2)
                                .child(SharedString::from(text)),
                        )
                }))
                .into_any_element(),
        )
    }

    fn message(
        &self,
        entry: &Entry,
        last_assistant: bool,
        style: &markdown::Style,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let message = &entry.message;
        let user = message.user;
        let group = SharedString::from(format!("chat-message-{}", message.id));
        let copied = self.copied.as_deref() == Some(message.id.as_str());
        let (id, text) = (message.id.clone(), message.text());
        let body = self.visible_parts(entry, style, colors, window, cx);
        let sources = self.message_sources(entry, colors, cx);
        let speaker_label = if user {
            crate::i18n::t_resolved("You", cx)
        } else {
            crate::i18n::LocalizedText::english("Takeaway AI")
        };
        let copy_message_label = crate::i18n::t_resolved("Copy message", cx);
        let regenerate_message_label = crate::i18n::t_resolved("Regenerate message", cx);
        div()
            .id(SharedString::from(format!("chat-message-{}", message.id)))
            .role(gpui::Role::ListItem)
            .aria_label(speaker_label.text)
            .a11y_language(speaker_label.locale)
            .aria_description(text.clone())
            .flex()
            .py_2()
            .when(user, |view| view.justify_end())
            .child(
                div()
                    .group(group.clone())
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .when(user, |view| view.max_w(gpui::relative(0.85)).items_end())
                    .when(!user, |view| view.w_full())
                    .child(
                        div()
                            .min_w_0()
                            .max_w_full()
                            .text_sm()
                            .line_height(px(20.))
                            .when(user, |view| {
                                view.bg(colors.primary.opacity(0.12))
                                    .rounded(radius::XL)
                                    .px_3()
                                    .py_1()
                                    .text_color(colors.foreground)
                            })
                            .when(!user, |view| view.w_full().text_color(colors.foreground))
                            .when(!user, |view| {
                                view.children(self.activity(
                                    &message.id,
                                    &message.parts,
                                    false,
                                    colors,
                                    window,
                                    cx,
                                ))
                            })
                            .children(body)
                            .children(sources),
                    )
                    .child(
                        div()
                            .mt_1()
                            .min_h(px(24.))
                            .flex()
                            .items_center()
                            .gap_1()
                            .opacity(0.)
                            .group_hover(group, |style| style.opacity(1.))
                            .when(!user, |view| {
                                view.child(
                                    div()
                                        .id(SharedString::from(format!("chat-copy-{}", message.id)))
                                        .a11y_button(copy_message_label.text)
                                        .a11y_language(copy_message_label.locale)
                                        .p_1()
                                        .rounded(radius::CONTROL)
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.copy(id.clone(), text.clone(), cx)
                                        }))
                                        .child(if copied {
                                            icon("chat/CheckIcon.svg", 14., colors.success)
                                        } else {
                                            icon("chat/CopyIcon.svg", 14., colors.muted_foreground)
                                        }),
                                )
                                .when(last_assistant, |view| {
                                    view.child(
                                        div()
                                            .id("chat-regenerate")
                                            .a11y_button(regenerate_message_label.text)
                                            .a11y_language(regenerate_message_label.locale)
                                            .p_1()
                                            .rounded(radius::CONTROL)
                                            .cursor_pointer()
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.regenerate(cx)),
                                            )
                                            .child(icon(
                                                "chat/RotateCcwIcon.svg",
                                                14.,
                                                colors.muted_foreground,
                                            )),
                                    )
                                })
                            })
                            .children(self.timestamp(message.created_at, false, colors, cx)),
                    ),
            )
            .into_any_element()
    }

    fn empty_state(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = theme(window);
        match self.model_ready(cx)? {
            false => Some(
                div()
                    .flex()
                    .flex_col()
                    .py_2()
                    .pb_1()
                    .child(
                        div()
                            .mb_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("chat-setup-title")
                                    .a11y_heading("Takeaway AI", 2)
                                    .text_sm()
                                    .line_height(px(20.))
                                    .font_weight(crate::ui::theme::MEDIUM)
                                    .text_color(colors.foreground)
                                    .child("Takeaway AI"),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(radius::CONTROL)
                                    .border_1()
                                    .border_color(colors.primary.opacity(0.3))
                                    .bg(colors.primary.opacity(0.12))
                                    .text_color(colors.primary)
                                    .text_size(px(10.))
                                    .line_height(px(15.))
                                    .font_weight(crate::ui::theme::MEDIUM)
                                    .child(crate::i18n::t("Beta", cx)),
                            ),
                    )
                    .child({
                        let description = if crate::product::account::current(cx).signed_in() {
                            crate::i18n::t_resolved(
                                "Takeaway AI needs setup before it can help. Open AI settings to finish.",
                                cx,
                            )
                        } else {
                            crate::i18n::t_resolved(
                                "Hi, I'm Takeaway AI. Sign in to start your free trial and I'll be ready to help.",
                                cx,
                            )
                        };
                        div()
                            .id("chat-setup-description")
                            .a11y_text(description.text)
                            .a11y_language(description.locale)
                            .mb_2()
                            .text_sm()
                            .line_height(px(20.))
                            .text_color(colors.muted_foreground)
                            .child(description.text)
                    })
                    .child({
                        let signed_in = crate::product::account::current(cx).signed_in();
                        let label = crate::i18n::t_resolved(
                            if signed_in {
                                "Open AI settings"
                            } else {
                                "Sign in"
                            },
                            cx,
                        );
                        div()
                            .id(if signed_in {
                                "chat-open-ai-settings"
                            } else {
                                "chat-sign-in"
                            })
                            .a11y_button(label.text)
                            .a11y_language(label.locale)
                            .a11y_disabled_language(!signed_in && self.signing_in, label.locale)
                            .flex()
                            .flex_none()
                            .self_start()
                            .items_center()
                            .gap(px(6.))
                            .px_3()
                            .py(px(6.))
                            .rounded(radius::CONTROL)
                            .border_1()
                            .border_color(colors.primary)
                            .bg(colors.primary)
                            .text_color(colors.primary_foreground)
                            .text_xs()
                            .line_height(px(16.))
                            .font_weight(crate::ui::theme::MEDIUM)
                            .when(!signed_in && self.signing_in, |view| {
                                view.opacity(0.7)
                            })
                            .when(!(!signed_in && self.signing_in), |view| {
                                view.cursor_pointer()
                                    .hover(|style| style.bg(colors.primary.opacity(0.9)))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if signed_in {
                                    this.open_settings(cx)
                                } else {
                                    this.sign_in(cx)
                                }
                            }))
                            .child(icon("chat/SparkleIcon.svg", 12., colors.primary_foreground))
                            .child(label.text)
                    })
                    .when_some(self.sign_in_error.clone(), |view, error| {
                        view.child(
                            div()
                                .id("chat-sign-in-error")
                                .a11y_status(error.clone(), true)
                                .mt_2()
                                .text_xs()
                                .line_height(px(16.))
                                .text_color(colors.destructive)
                                .child(error),
                        )
                    })
                    .into_any_element(),
            ),
            true => {
                // Whether there is context: the current note or a mention in the draft.
                let context = self.context.is_some()
                    || !self.dropped.is_empty()
                    || !self.composer.read(cx).context_refs().is_empty();
                // The transcript trails a recording, so prompts about it wait until it ends.
                let suggestions: Vec<(&'static str, &'static str, &'static str)> = if self
                    .live_meeting(cx)
                {
                    Vec::new()
                } else {
                    let mut suggestions = Vec::new();
                    if self.summary_shown(cx) {
                        suggestions.extend([
                            (
                                "Make the summary shorter",
                                "chat/ArrowShrinkIcon.svg",
                                "Make the current summary noticeably shorter than it is now. Keep every decision, owner, deadline, and open question; cut repetition and secondary detail.",
                            ),
                            (
                                "Make the summary longer",
                                "chat/ArrowExpandIcon.svg",
                                "Make the current summary more detailed than it is now. Add supporting context, rationale, and examples from the transcript without inventing anything.",
                            ),
                        ]);
                    }
                    suggestions.extend([
                        (
                            "List action items",
                            "chat/ListChecksIcon.svg",
                            if context {
                                "What are my action items from this meeting?"
                            } else {
                                "What are my outstanding action items across my meetings?"
                            },
                        ),
                        (
                            "Draft follow-up email",
                            "chat/Mail01Icon.svg",
                            if context {
                                "Draft a follow-up email to the participants"
                            } else {
                                "Draft a follow-up email for my most recent meeting."
                            },
                        ),
                        (
                            "Find key decisions",
                            "Search01Icon.svg",
                            if context {
                                "What were the key decisions that have been made?"
                            } else {
                                "What key decisions were made in my recent meetings?"
                            },
                        ),
                    ]);
                    suggestions
                };
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .pb_1()
                        .children(suggestions.into_iter().map(|(label, path, prompt)| {
                            let display_label = crate::i18n::t_resolved(label, cx);
                            let translated_prompt = crate::i18n::t(prompt, cx);
                            div()
                                .id(label)
                                .a11y_button(display_label.text)
                                .a11y_language(display_label.locale)
                                .group(label)
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .py_2()
                                .px_3()
                                .rounded(radius::CONTROL)
                                .cursor_pointer()
                                .text_sm()
                                .line_height(px(20.))
                                .text_color(colors.muted_foreground)
                                .hover(|style| style.bg(colors.muted.opacity(0.55)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let refs = this.pending_refs(cx);
                                    this.submit(translated_prompt.to_owned(), refs, cx)
                                }))
                                .child(
                                    div().size(px(24.)).flex().items_center().justify_center().child(
                                        icon(path, 16., colors.muted_foreground.opacity(0.75))
                                            .group_hover(label, |style| {
                                                style.text_color(colors.foreground)
                                            }),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(display_label.text),
                                )
                        }))
                        .into_any_element(),
                )
            }
        }
    }

    fn queue_list(&self, colors: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if self.queue.is_empty() {
            return None;
        }
        Some(
            div().flex_shrink_0().px_3().pb(px(6.)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(self.queue.iter().map(|queued| {
                        let (id, text) = (queued.id, &queued.text);
                        div()
                            .id(SharedString::from(format!("chat-queued-{id}")))
                            .a11y_text(text.clone())
                            .group("chat-queued")
                            .min_h(px(28.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .rounded(radius::CONTROL)
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(colors.muted_foreground)
                            .hover(|style| style.bg(colors.muted.opacity(0.55)))
                            .child(icon(
                                "chat/ArrowTurnForwardIcon.svg",
                                14.,
                                colors.muted_foreground,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(SharedString::from(text.clone())),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("chat-queued-remove-{id}")))
                                    .a11y_button(format!("Remove queued message: {text}"))
                                    .size(px(24.))
                                    .rounded(radius::CONTROL)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .opacity(0.65)
                                    .cursor_pointer()
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.remove_queued(id, cx)
                                        }),
                                    )
                                    .child(icon(
                                        "chat/TrashIcon.svg",
                                        14.,
                                        colors.muted_foreground,
                                    )),
                            )
                    })),
            ),
        )
    }

    fn composer_surface(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let colors = theme(window);
        let right = self.mode == ChatMode::RightPanelOpen;
        let has_content = !self.draft_empty(cx);
        let busy = self.busy();
        let show_send = right || busy || has_content;
        let mic_label = crate::i18n::t_resolved("Start voice input", cx);
        let mic = div()
            .id("chat-voice")
            .size(px(28.))
            .rounded(radius::CONTROL)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(colors.muted))
            .a11y_button(mic_label.text)
            .a11y_language(mic_label.locale)
            .on_click(cx.listener(|this, _, _, cx| this.start_voice(cx)))
            .child(icon("chat/Mic01Icon.svg", 17., colors.muted_foreground));
        let send_label = crate::i18n::t_resolved("Send message", cx);
        let send = crate::i18n::locale_scope(
            "chat-send-locale",
            send_label.locale,
            div()
                .id("chat-send")
                .a11y_button(send_label.text)
                .a11y_disabled(!has_content)
                .size(px(28.))
                .rounded(radius::CONTROL)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .border_1()
                .when(!has_content, |view| view.border_color(colors.border))
                .when(has_content, |view| {
                    view.bg(colors.primary)
                        .border_color(colors.primary)
                        .cursor_pointer()
                        .hover(|style| style.bg(colors.primary.opacity(0.9)))
                        .active(|style| style.bg(colors.primary.opacity(0.8)))
                })
                .on_click(cx.listener(|this, _, _, cx| this.submit_draft(cx)))
                .child(icon(
                    "chat/ArrowUp02Icon.svg",
                    15.,
                    if has_content {
                        colors.primary_foreground
                    } else {
                        colors.muted_foreground.opacity(0.6)
                    },
                )),
        )
        .into_any_element();
        let stop_label = crate::i18n::t_resolved("Stop response", cx);
        let stop = div()
            .id("chat-stop")
            .a11y_button(stop_label.text)
            .a11y_language(stop_label.locale)
            .size(px(28.))
            .rounded(radius::CONTROL)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(colors.accent))
            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
            .child(icon("chat/SquareIcon.svg", 14., colors.foreground));
        let voice = self.voice != VoicePhase::Idle;
        let actions = if voice {
            self.voice_status(stop, send, show_send && !busy, &colors, cx)
        } else {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .when(!busy, |view| view.child(mic))
                .when(busy, |view| view.child(stop))
                .when(!busy && show_send, |view| view.child(send))
        };
        let indicator = self.sent.position().map(|(position, total)| {
            let position = position.to_string();
            let total = total.to_string();
            div()
                .pb_1()
                .when(right, |view| view.px_2())
                .when(!right, |view| view.px_4())
                .text_size(px(11.))
                .line_height(px(11.))
                .text_color(colors.muted_foreground.opacity(0.8))
                .child(crate::i18n::tf(
                    "History {0}/{1}",
                    &[("0", &position), ("1", &total)],
                    cx,
                ))
        });
        // The floating draft keeps clear of the controls drawn over its right edge.
        let max_height = if right {
            f32::from(window.viewport_size().height) * 0.4
        } else {
            144.
        };
        let padding = if right || voice {
            0.
        } else if has_content && !busy {
            74.
        } else {
            42.
        };
        self.composer.update(cx, |composer, _| {
            composer.max_height = max_height;
            composer.padding_right = padding;
            composer.paragraph_gap = if right { 4. } else { 0. };
        });
        let surface = if right {
            div()
                .flex()
                .flex_col()
                .rounded(radius::LG)
                .border_1()
                .border_color(colors.border)
                .bg(colors.card)
                .text_color(colors.card_foreground)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .px_2()
                        .pt_3()
                        .pb_2()
                        .child(
                            div()
                                .mb_1()
                                .min_h_0()
                                .text_sm()
                                .line_height(px(20.))
                                .child(self.composer.clone()),
                        )
                        .child(div().flex().justify_end().child(actions)),
                )
        } else {
            div()
                .flex()
                .when(voice, |view| view.items_stretch().py_2())
                .when(!voice, |view| view.items_center().py(px(3.)))
                .min_h(px(40.))
                .max_h(px(160.))
                .overflow_hidden()
                .rounded(radius::LG)
                .pl_4()
                .pr(px(6.))
                .border_1()
                .border_color(colors.border)
                .bg(colors.card)
                .text_color(colors.card_foreground)
                .child(
                    div()
                        .relative()
                        .flex()
                        .when(voice, |view| view.flex_col().items_stretch())
                        .when(!voice, |view| view.items_center())
                        .w_full()
                        .min_w_0()
                        .min_h(px(30.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .min_h(px(20.))
                                .text_sm()
                                .line_height(px(20.))
                                .child(self.composer.clone()),
                        )
                        .child(if voice {
                            actions.mt_2()
                        } else {
                            div().absolute().right_0().bottom(px(2.)).child(actions)
                        }),
                )
        };
        div()
            .relative()
            .min_w_0()
            .flex_shrink_0()
            .when(right, |view| view.px_2().pb_3())
            .when(!right, |view| view.px_1().pb_1())
            .children(indicator)
            .child(surface)
    }

    /// The voice status row: the live waveform and elapsed time (or the starting and
    /// transcribing spinner), the stop-recording button, then stop-response or send.
    fn voice_status(
        &self,
        stop: Stateful<Div>,
        send: AnyElement,
        show_send: bool,
        colors: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let recording = match self.voice {
            VoicePhase::Recording(started) => Some(started),
            _ => None,
        };
        let busy = self.busy();
        let bars = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(3.))
            .overflow_hidden()
            .map(|view| match recording {
                Some(_) => view.children((0..voice::WAVEFORM.len()).map(|index| {
                    div()
                        .w(px(1.))
                        .rounded(radius::CONTROL)
                        .flex_shrink_0()
                        .bg(colors.muted_foreground.opacity(0.55))
                        .h(px(voice::bar_height(index, 0.)))
                        .with_animation(
                            ("chat-voice-bar", index),
                            Animation::new(Duration::from_millis(700)).repeat(),
                            move |bar, delta| bar.h(px(voice::bar_height(index, delta))),
                        )
                })),
                None => view.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .line_height(px(16.))
                        .text_color(colors.muted_foreground)
                        .child(spinner(
                            "chat-voice-processing",
                            14.,
                            colors.muted_foreground,
                        ))
                        .child(if self.voice == VoicePhase::Starting {
                            crate::i18n::t("Starting…", cx)
                        } else {
                            crate::i18n::t("Transcribing…", cx)
                        }),
                ),
            });
        let voice_stop_label = crate::i18n::t_resolved(
            if recording.is_some() {
                "Stop listening"
            } else if self.voice == VoicePhase::Starting {
                "Starting voice input"
            } else {
                "Transcribing voice input"
            },
            cx,
        );
        let stop_voice = crate::i18n::locale_scope(
            "chat-voice-stop-locale",
            voice_stop_label.locale,
            div()
                .id("chat-voice-stop")
                .a11y_button(voice_stop_label.text)
                .a11y_disabled(recording.is_none())
                .size(px(28.))
                .rounded(radius::CONTROL)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .bg(colors.muted)
                .text_color(colors.foreground)
                .when(recording.is_none(), |view| view.opacity(0.6))
                .when(recording.is_some(), |view| {
                    view.cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.stop_voice(cx)))
                })
                .child(match recording {
                    Some(_) => {
                        icon("chat/SquareIcon.svg", 12., colors.foreground).into_any_element()
                    }
                    None => spinner("chat-voice-stop-spinner", 14., colors.foreground)
                        .into_any_element(),
                }),
        );
        div()
            .flex()
            .w_full()
            .min_h(px(28.))
            .items_center()
            .gap_2()
            .child(bars)
            .children(recording.map(|started| {
                div()
                    .text_xs()
                    .line_height(px(16.))
                    .text_color(colors.muted_foreground)
                    .child(VoicePhase::elapsed(started))
            }))
            .child(stop_voice)
            .when(busy, |view| view.child(stop))
            .when(!busy && show_send, |view| view.child(send))
    }

    /// A compact app toast, bottom right of the window.
    fn toast_card(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (tone, message, _) = self.toast?;
        let colors = theme(window);
        let viewport = window.viewport_size();
        let tint: Hsla = match tone {
            voice::Tone::Warning => colors.warning,
            voice::Tone::Error => colors.destructive,
        };
        Some(
            deferred(
                anchored()
                    .position(point(viewport.width - px(16.), viewport.height - px(16.)))
                    .anchor(gpui::Anchor::BottomRight)
                    .child(
                        div()
                            .id("chat-toast")
                            .a11y_status(message, true)
                            .occlude()
                            .w(px(320.).min(viewport.width - px(32.)))
                            .min_h(px(44.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(10.))
                            .py(px(6.))
                            .overflow_hidden()
                            .rounded(radius::XL)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.popover)
                            .text_color(colors.popover_foreground)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toast = None;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .size(px(32.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon("chat/AlertCircleIcon.svg", 16., tint)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13.))
                                    .line_height(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(message),
                            ),
                    ),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }

    /// The fullscreen table: the whole window, its controls and a close button.
    fn fullscreen_table(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, header, rows) = self.markdown.fullscreen.as_ref()?;
        let colors = theme(window);
        let style = markdown::Style {
            colors,
            mono: monospace_font(cx),
            chat: cx.weak_entity(),
            menu: self.markdown.menu.clone(),
            copied: self.markdown.copied.clone(),
            selection: Some(self.markdown.fullscreen_selection.render()),
            streaming: false,
            locale: crate::i18n::current_locale(cx),
        };
        let viewport = window.viewport_size();
        Some(
            deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("chat-table-fullscreen")
                        .a11y_dialog("Table")
                        .occlude()
                        .w(viewport.width)
                        .h(viewport.height)
                        .flex()
                        .flex_col()
                        .bg(colors.background)
                        .text_color(colors.foreground)
                        .text_sm()
                        .line_height(px(20.))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                                this.markdown.menu = None;
                                if this.markdown.fullscreen_selection.press(
                                    event.position,
                                    event.click_count,
                                    event.modifiers.shift,
                                    window,
                                ) {
                                    this.focus.focus(window, cx);
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .on_mouse_move(cx.listener(
                            |this, event: &gpui::MouseMoveEvent, window, cx| {
                                if event.pressed_button != Some(MouseButton::Left) {
                                    if this.markdown.fullscreen_selection.finish_drag() {
                                        cx.notify();
                                    }
                                } else if this
                                    .markdown
                                    .fullscreen_selection
                                    .drag(event.position, window)
                                {
                                    cx.notify();
                                }
                            },
                        ))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                                let dragged = this.markdown.fullscreen_selection.finish_drag();
                                if !dragged
                                    && let Some(url) = this
                                        .markdown
                                        .fullscreen_selection
                                        .take_clicked_link(event.position, window)
                                    && markdown::opens_externally(&url)
                                {
                                    this.markdown.fullscreen_selection.schedule_activation(
                                        cx,
                                        move |_, cx| {
                                            cx.open_url(&url);
                                        },
                                    );
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.markdown.fullscreen_selection.finish_drag();
                                this.markdown.fullscreen_selection.clear_pending_click();
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap_1()
                                .p_4()
                                .child(markdown::table_controls(id, header, rows, &style))
                                .child({
                                    let close_label = crate::i18n::t_resolved("Close", cx);
                                    div()
                                        .id("chat-table-fullscreen-close")
                                        .a11y_button(close_label.text)
                                        .a11y_language(close_label.locale)
                                        .group("chat-table-fullscreen-close")
                                        .p_1()
                                        .rounded(radius::CONTROL)
                                        .cursor_pointer()
                                        .hover(|style| style.bg(colors.muted))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.markdown.close_fullscreen();
                                            cx.notify();
                                        }))
                                        .child(
                                            icon("chat/XIcon.svg", 20., colors.muted_foreground)
                                                .group_hover(
                                                    "chat-table-fullscreen-close",
                                                    |style| style.text_color(colors.foreground),
                                                ),
                                        )
                                }),
                        )
                        .child(
                            div()
                                .id("chat-table-fullscreen-body")
                                .flex_1()
                                .w_full()
                                .min_w_0()
                                .min_h_0()
                                .overflow_scroll()
                                .px_4()
                                .pb_4()
                                .child(
                                    markdown::table(header, rows, &style, id, radius::LG)
                                        .w_full()
                                        .min_w(px(markdown::table_min_width(header, rows) + 2.))
                                        .rounded(radius::LG)
                                        .border_1()
                                        .border_color(colors.border),
                                ),
                        )
                        .child(self.markdown.fullscreen_selection.paint_boundary()),
                ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let right = self.mode == ChatMode::RightPanelOpen;
        // Text elements register again as they paint this frame.
        self.markdown.selection.prepare_render();
        if self.markdown.fullscreen.is_some() {
            self.markdown.fullscreen_selection.prepare_render();
        } else {
            self.markdown.fullscreen_selection.reset();
        }
        if self.focus_composer && self.model_ready(cx) == Some(true) {
            self.focus_composer = false;
            gpui::Focusable::focus_handle(self.composer.read(cx), cx).focus(window, cx);
        }
        let chat_label = crate::i18n::t_resolved("Chat", cx);
        div()
            .id("chat")
            .a11y_group(gpui::Role::Complementary, chat_label.text)
            .a11y_language(chat_label.locale)
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_hidden()
            .when(right, |view| view.size_full())
            .when(!right, |view| view.max_h_full())
            .text_color(colors.card_foreground)
            .on_drop(
                cx.listener(|this, drag: &crate::editor::drop::SessionDrag, _, cx| {
                    this.add_dropped_session(drag.id.clone(), cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    if this.markdown.press(
                        event.position,
                        event.click_count,
                        event.modifiers.shift,
                        window,
                    ) {
                        this.focus.focus(window, cx);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, window, cx| {
                    if event.pressed_button != Some(MouseButton::Left) {
                        if this.markdown.finish_drag() {
                            cx.notify();
                        }
                    } else if this.markdown.drag(event.position, window) {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    let dragged = this.markdown.finish_drag();
                    if !dragged
                        && let Some(url) = this
                            .markdown
                            .selection
                            .take_clicked_link(event.position, window)
                        && markdown::opens_externally(&url)
                    {
                        this.markdown
                            .selection
                            .schedule_activation(cx, move |_, cx| {
                                cx.open_url(&url);
                            });
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.markdown.finish_drag();
                    this.markdown.selection.clear_pending_click();
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                let key = event.keystroke.key.as_str();
                if modifiers.secondary(cx) && !modifiers.alt && !modifiers.shift {
                    if key == "c" {
                        if let Some(text) = this.markdown.selected_text() {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                            cx.stop_propagation();
                        }
                        return;
                    }
                    if key == "a" && this.focus.is_focused(window) {
                        if this.markdown.active_selection_mut().select_all() {
                            cx.stop_propagation();
                            cx.notify();
                        }
                        return;
                    }
                }
                if key != "escape" || modifiers.secondary(cx) || modifiers.alt || modifiers.shift {
                    return;
                }
                if this.markdown.fullscreen.is_some() {
                    if this.markdown.fullscreen_selection.clear() {
                        cx.notify();
                    } else {
                        this.markdown.close_fullscreen();
                        cx.notify();
                    }
                } else if this.markdown.selection.clear() {
                    cx.notify();
                } else {
                    this.event(ChatEvent::Close, window, cx);
                }
                cx.stop_propagation();
            }))
            .child(self.toolbar(window, cx))
            .child(self.body(window, cx))
            .child(self.markdown.selection.paint_boundary())
            .when(self.model_ready(cx) == Some(true), |view| {
                view.children(self.queue_list(&colors, cx))
                    .child(self.composer_surface(window, cx))
            })
            .children(self.fullscreen_table(window, cx))
            .children(self.toast_card(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use desktop_runtime::{Profile, RuntimeHandle, ServiceError};
    use gpui::{TestAppContext, WeakEntity};

    use super::*;

    fn wait(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..12_000 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("chat did not settle");
    }

    #[gpui::test]
    fn quote_fallback_ignores_answers_from_another_note(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(crate::ui::theme::UiFonts::init);
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let setup = runtime
            .submit(|services| async move {
                for sql in [
                    "INSERT INTO sessions (id, title) VALUES ('a', 'Alpha'), ('b', 'Beta')",
                    r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                    VALUES ('ta', 'a', 0, 2000, '[{"id":"a1","text":"We ship the beta on Friday.","start_ms":0,"end_ms":2000,"channel":0}]'),
                           ('tb', 'b', 0, 2000, '[{"id":"b1","text":"We ship the beta on Friday.","start_ms":0,"end_ms":2000,"channel":0}]')"#,
                    "INSERT INTO chat_groups (id, title) VALUES ('g', 'Earlier chat')",
                    r#"INSERT INTO chat_messages (id, chat_group_id, role, content, metadata_json, parts_json)
                    VALUES ('u1', 'g', 'user', 'What did we decide?', '{"contextSession":"a"}', '[{"type":"text","text":"What did we decide?"}]'),
                           ('a1', 'g', 'assistant', '', '{}', '[{"type":"text","text":"We decided \"we ship the beta on friday\"."}]')"#,
                ] {
                    services
                        .executor
                        .execute(sql.into(), vec![])
                        .await
                        .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
                }
                Ok(())
            })
            .unwrap();
        futures::executor::block_on(setup.receive()).unwrap();

        let chat = cx.new(|cx| ChatView::new(runtime.clone(), WeakEntity::new_invalid(), cx));
        chat.update(cx, |chat, cx| {
            chat.set_route(Route::Session(SessionId("b".into())), cx)
        });
        wait(cx, |cx| {
            chat.read_with(cx, |chat, _| !chat.context_sources.is_empty())
        });
        assert!(chat.read_with(cx, |chat, _| {
            chat.context_sources_for == Some(SessionId("b".into()))
        }));

        chat.update(cx, |chat, cx| chat.select_group("g".into(), cx));
        wait(cx, |cx| {
            chat.read_with(cx, |chat, _| chat.entries.len() == 2)
        });
        let has_sources = chat.update(cx, |chat, cx| {
            let entry = chat
                .entries
                .iter()
                .find(|entry| !entry.message.user)
                .expect("assistant reply");
            chat.message_sources(entry, &Theme::light(), cx).is_some()
        });
        assert!(
            !has_sources,
            "quote fallback must not use another open note's transcript for this answer"
        );

        chat.update(cx, |chat, cx| {
            chat.set_route(Route::Session(SessionId("a".into())), cx)
        });
        wait(cx, |cx| {
            chat.read_with(cx, |chat, _| {
                chat.context_sources_for == Some(SessionId("a".into()))
                    && !chat.context_sources.is_empty()
            })
        });
        let has_sources = chat.update(cx, |chat, cx| {
            let entry = chat
                .entries
                .iter()
                .find(|entry| !entry.message.user)
                .expect("assistant reply");
            chat.message_sources(entry, &Theme::light(), cx).is_some()
        });
        assert!(
            has_sources,
            "quote fallback still attaches an answer to the note it was generated in"
        );
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }
}
