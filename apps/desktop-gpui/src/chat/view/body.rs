//! The chat's scrolling message area: the messages, the reply in progress and the scroll controls.

use gpui::{AnyElement, Context, Div, SharedString, Stateful, Window, div, prelude::*, px};

use super::{icon, spinner};
use crate::{
    chat::{ChatView, Phase, markdown, state::ChatMode, store::Display},
    ui::{
        a11y::Accessible,
        theme::{Theme, monospace_font, radius, theme},
    },
};

/// Where the message list is scrolled to, read once per frame.
struct ScrollMetrics {
    max_height: f32,
    show_recent: bool,
    scrolled: bool,
    more_below: bool,
}

impl ChatView {
    pub(super) fn body(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = theme(window);
        let right = self.mode == ChatMode::RightPanelOpen;
        let style = markdown::Style {
            colors,
            mono: monospace_font(cx),
            chat: cx.weak_entity(),
            menu: self.markdown.menu.clone(),
            copied: self.markdown.copied.clone(),
            selection: Some(self.markdown.selection.render()),
            streaming: false,
            locale: crate::i18n::current_locale(cx),
        };
        let last_assistant = self.entries.iter().rposition(|entry| !entry.message.user);
        let busy = self.busy();
        let mut content = div()
            .flex()
            .flex_col()
            // A shrinkable child would be squeezed to the viewport and never scroll.
            .when(right, |view| {
                view.min_h_full().flex_shrink_0().px_3().py_5()
            })
            .when(!right, |view| view.px_5().py_3())
            .when(right, |view| view.child(div().flex_1()));
        content =
            content.children(self.message_list(&style, &colors, last_assistant, busy, window, cx));
        // An error is not shown on its own: a chat without messages keeps its empty state.
        if !self.entries.is_empty() || busy {
            content = content
                .children(self.streaming_block(&style, &colors, window, cx))
                .children(self.error_block(&colors, cx));
        }
        content = content.child(div().id("chat-scroll-anchor").h(px(1.)).flex_shrink_0());
        let scroll = self.scroll_metrics(window);
        self.body_surface(content, right, scroll, &colors, cx)
    }

    /// The saved messages under their first timestamp, or the empty state before there are any.
    fn message_list(
        &self,
        style: &markdown::Style,
        colors: &Theme,
        last_assistant: Option<usize>,
        busy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if self.entries.is_empty() && !busy {
            return self.empty_state(window, cx).into_iter().collect();
        }
        self.entries
            .first()
            .and_then(|entry| self.timestamp(entry.message.created_at, true, colors, cx))
            .map(|stamp| {
                div()
                    .pt_2()
                    .pb_4()
                    .flex()
                    .justify_center()
                    .child(stamp)
                    .into_any_element()
            })
            .into_iter()
            .chain(self.entries.iter().enumerate().map(|(index, entry)| {
                self.message(
                    entry,
                    Some(index) == last_assistant && !busy,
                    style,
                    colors,
                    window,
                    cx,
                )
            }))
            .collect()
    }

    /// The reply so far, or "Thinking..." until its first part arrives.
    fn streaming_block(
        &self,
        style: &markdown::Style,
        colors: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let busy = self.busy();
        let streaming = busy
            && !(self.stream_text.trim().is_empty()
                && self.stream_reasoning.trim().is_empty()
                && self.stream_tools.is_empty());
        if streaming {
            Some(
                div()
                    .flex()
                    .py_2()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_sm()
                            .line_height(px(20.))
                            .text_color(colors.foreground)
                            .children(
                                self.activity(
                                    "streaming",
                                    &std::iter::once(Display::Reasoning(
                                        self.stream_reasoning.clone(),
                                    ))
                                    .chain(self.stream_tools.iter().cloned().map(Display::Tool))
                                    .collect::<Vec<_>>(),
                                    // A waiting edit means the model is idle until the review.
                                    !self
                                        .stream_tools
                                        .iter()
                                        .any(|tool| tool.edit() && tool.running()),
                                    colors,
                                    window,
                                    cx,
                                ),
                            )
                            .children(
                                self.stream_tools
                                    .iter()
                                    .filter(|tool| tool.edit())
                                    .map(|tool| self.edit_card(tool, style, colors, window, cx))
                                    .collect::<Vec<_>>(),
                            )
                            .child(markdown::render(
                                &self.stream_blocks,
                                &markdown::Style {
                                    streaming: true,
                                    ..style.clone()
                                },
                                "chat-md-stream",
                            )),
                    )
                    .into_any_element(),
            )
        } else if busy {
            let thinking = crate::i18n::t_resolved("Thinking...", cx);
            Some(
                div()
                    .flex()
                    .py_2()
                    .child(crate::i18n::locale_scope(
                        "chat-thinking-locale",
                        thinking.locale,
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .line_height(px(20.))
                            .text_color(colors.foreground)
                            .child(spinner("chat-thinking", 16., colors.foreground))
                            .child(thinking.text)
                            .id("chat-thinking-status")
                            .a11y_status(thinking.text, false),
                    ))
                    .into_any_element(),
            )
        } else {
            None
        }
    }

    /// Why the last reply failed, with Retry and any way to fix it.
    fn error_block(&self, colors: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Phase::Failed(error) = &self.phase else {
            return None;
        };
        let retry_label = crate::i18n::t_resolved("Retry", cx);
        Some(
            div()
                .flex()
                .py_2()
                .child(
                    div()
                        .id("chat-error")
                        .a11y_status(error.clone(), true)
                        .group("chat-error")
                        .relative()
                        .max_w_full()
                        .rounded(radius::LG)
                        .border_1()
                        .border_color(colors.alert_border)
                        .bg(colors.alert)
                        .px_3()
                        .py_1()
                        .text_sm()
                        .line_height(px(20.))
                        .text_color(colors.alert_foreground)
                        .child(SharedString::from(error.clone()))
                        .when(error.as_str() == crate::chat::KEY_ERROR, |pill| {
                            let open = crate::i18n::t_resolved("Open AI settings", cx);
                            pill.child(
                                div()
                                    .id("chat-error-settings")
                                    .a11y_button(open.text)
                                    .a11y_language(open.locale)
                                    .mt_1()
                                    .underline()
                                    .font_weight(crate::ui::theme::MEDIUM)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx)))
                                    .child(open.text),
                            )
                        })
                        .when(
                            error.as_str() == crate::product::account::PLAN_LIMIT,
                            |pill| {
                                let plan = crate::i18n::t_resolved(
                                    crate::product::account::choose_plan_label(cx),
                                    cx,
                                );
                                pill.child(
                                    div()
                                        .id("chat-error-plan")
                                        .a11y_button(plan.text)
                                        .a11y_language(plan.locale)
                                        .mt_1()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .font_weight(crate::ui::theme::MEDIUM)
                                        .map(|plan| {
                                            if crate::product::account::opening_plans(cx) {
                                                plan.child(spinner(
                                                    "chat-error-plan-spinner",
                                                    12.,
                                                    colors.alert_foreground,
                                                ))
                                            } else {
                                                plan.underline().cursor_pointer().on_click(
                                                    |_, _, cx| {
                                                        crate::product::account::open_checkout(cx)
                                                    },
                                                )
                                            }
                                        })
                                        .child(plan.text),
                                )
                            },
                        )
                        .when(
                            error.as_str() == crate::product::account::TRIAL_PAUSED,
                            |pill| {
                                let local = crate::i18n::t_resolved("Use on-device", cx);
                                pill.child(
                                    div()
                                        .id("chat-error-on-device")
                                        .a11y_button(local.text)
                                        .a11y_language(local.locale)
                                        .mt_1()
                                        .underline()
                                        .font_weight(crate::ui::theme::MEDIUM)
                                        .cursor_pointer()
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.open_settings(cx)),
                                        )
                                        .child(local.text),
                                )
                            },
                        )
                        .child(
                            div()
                                .id("chat-retry")
                                .a11y_button(retry_label.text)
                                .a11y_language(retry_label.locale)
                                .absolute()
                                .top(px(-4.))
                                .right(px(-4.))
                                .p_1()
                                .rounded(radius::CONTROL)
                                .bg(colors.alert_border.opacity(0.6))
                                .hover(|style| style.bg(colors.alert_border))
                                .cursor_pointer()
                                .opacity(0.)
                                .group_hover("chat-error", |style| style.opacity(1.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.phase = Phase::Ready;
                                    this.regenerate(cx);
                                }))
                                .child(icon(
                                    "chat/RotateCcwIcon.svg",
                                    12.,
                                    colors.alert_foreground,
                                )),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Follows the newest message first, then reads the position this frame draws with.
    fn scroll_metrics(&self, window: &Window) -> ScrollMetrics {
        self.scroll.sync_render(true);
        // 60% keeps the floating panel under the page headline at normal window sizes.
        let max_height = (f32::from(window.viewport_size().height) * 0.6).min(560.);
        let show_recent =
            !self.entries.is_empty() && !self.scroll.is_pinned() && !self.scroll.is_at_bottom();
        let scrolled = self.scroll.handle().offset().y < px(0.);
        let more_below = self.scroll.distance_from_bottom() > px(0.5);
        ScrollMetrics {
            max_height,
            show_recent,
            scrolled,
            more_below,
        }
    }

    /// The scroll area around `content`, its edge fades and "Go to recent".
    fn body_surface(
        &self,
        content: Div,
        right: bool,
        scroll: ScrollMetrics,
        colors: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let surface = if right {
            colors.card
        } else {
            colors.app_floating_chrome
        };
        div()
            .id("chat-body")
            .relative()
            .flex()
            .flex_col()
            .min_h_0()
            .when(right, |view| view.flex_1())
            .child(
                div()
                    .id("chat-scroll")
                    .a11y_group(gpui::Role::List, "Messages")
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(self.scroll.handle())
                    .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, window, cx| {
                        if this.scroll.on_scroll(event, window) {
                            cx.notify();
                        }
                    }))
                    .when(right, |view| view.flex_1())
                    .when(!right, |view| view.max_h(px(scroll.max_height)))
                    .child(content),
            )
            // Messages fade out under the header and above the composer rather than being cut.
            .when(scroll.scrolled, |view| {
                view.child(crate::ui::scroll::edge_fade(true, surface))
            })
            .when(scroll.more_below, |view| {
                view.child(crate::ui::scroll::edge_fade(false, surface))
            })
            .when(scroll.show_recent, |view| {
                let recent_label = crate::i18n::t_resolved("Go to recent", cx);
                view.child(
                    div()
                        .absolute()
                        .bottom_3()
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .id("chat-go-to-recent")
                                .a11y_button(recent_label.text)
                                .a11y_language(recent_label.locale)
                                .h(px(32.))
                                .px_3()
                                .rounded(radius::CONTROL)
                                .flex()
                                .items_center()
                                .gap_1()
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.accent)
                                .text_color(colors.accent_foreground)
                                .cursor_pointer()
                                .text_xs()
                                .line_height(px(16.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.scroll.scroll_to_bottom();
                                    cx.notify();
                                }))
                                .child(icon("ArrowDown01Icon.svg", 12., colors.accent_foreground))
                                .child(recent_label.text),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use desktop_runtime::{Profile, RuntimeHandle};
    use gpui::{Role, WeakEntity, size};

    use super::*;
    use crate::chat::{Entry, store::ChatMessage};

    #[test]
    fn the_error_the_reply_in_progress_and_go_to_recent_are_drawn() {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let view_runtime = runtime.clone();
        let window = crate::ui::a11y::TestA11yWindow::open(
            size(px(360.), px(240.)),
            |_| {},
            move |_, cx| {
                let mut chat = ChatView::new(view_runtime, WeakEntity::new_invalid(), cx);
                chat.mode = ChatMode::RightPanelOpen;
                // Taller than the window, so there is somewhere to scroll back from.
                chat.entries = (0..16)
                    .map(|index| {
                        Entry::new(ChatMessage {
                            id: format!("m-{index}"),
                            user: index % 2 == 0,
                            parts: vec![Display::Text(format!("Message {index}"))],
                            created_at: None,
                            refs: Vec::new(),
                            context_session: None,
                        })
                    })
                    .collect();
                chat.phase = Phase::Failed("The model is unavailable.".into());
                chat
            },
        );
        let tree = window.draw_tree();
        tree.find(Role::Alert, "The model is unavailable.");
        tree.find(Role::Button, "Retry");
        assert!(tree.try_find(Role::Status, "Thinking...").is_none());
        assert!(tree.try_find(Role::Button, "Go to recent").is_none());

        window.update_view(|chat, _, cx| chat.preview_reply("", "", None, cx));
        let tree = window.draw_tree();
        tree.find(Role::Status, "Thinking...");
        assert!(tree.try_find(Role::Button, "Retry").is_none());
        let scrollable = || window.update_view(|chat, _, _| chat.scroll.handle().max_offset().y);
        let with_thinking = scrollable();

        // Streamed text has no node of its own in the tree, so the room it takes is the sign.
        window.update_view(|chat, _, cx| chat.preview_reply("", "One\n\nTwo\n\nThree", None, cx));
        let tree = window.draw_tree();
        assert!(tree.try_find(Role::Status, "Thinking...").is_none());
        assert!(scrollable() > with_thinking);

        window.update_view(|chat, _, cx| {
            chat.phase = Phase::Ready;
            chat.clear_stream();
            chat.scroll.scroll_to_top();
            cx.notify();
        });
        window.draw_tree().find(Role::Button, "Go to recent");
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }
}
