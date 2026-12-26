//! The slash, mention and spelling popups the open note draws over its text.

use gpui::{AnyElement, Context, MouseButton, Pixels, Point, div, prelude::*, px};

use super::EditorPane;
use crate::{
    editor::menu::MentionTarget,
    ui::{a11y::Accessible, theme::Theme},
};

impl EditorPane {
    pub(super) fn slash_menu(
        &mut self,
        position: Point<Pixels>,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.slash.as_ref()?;
        let items = menu.items();
        if items.is_empty() {
            return None;
        }
        Some(
            div()
                .id("slash-menu")
                .a11y_group(gpui::Role::ListBox, "Commands")
                .absolute()
                .left(position.x)
                .top(position.y)
                .w(px(224.))
                .max_h(px(256.))
                .overflow_y_scroll()
                .p_1()
                .rounded(crate::ui::theme::radius::LG)
                .border_1()
                .border_color(colors.border)
                .bg(colors.popover)
                .text_color(colors.popover_foreground)
                .when(!items.is_empty(), |view| {
                    view.child(
                        div()
                            .px_2()
                            .pb(px(2.))
                            .text_size(px(10.))
                            .line_height(px(15.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors.muted_foreground)
                            .child("COMMANDS"),
                    )
                })
                .children(
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(index, (command, label))| {
                            div()
                                .id(("slash-option", index))
                                .a11y_option(label, index == menu.selected)
                                .a11y_press(cx, move |this, _, cx| {
                                    if let Some(menu) = &mut this.slash {
                                        menu.selected = index;
                                    }
                                    this.slash_commit(cx);
                                })
                                .h(px(32.))
                                .px_3()
                                .rounded(crate::ui::theme::radius::CONTROL)
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .cursor_pointer()
                                .when(index == menu.selected, |view| view.bg(colors.muted))
                                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                    if let Some(menu) = &mut this.slash
                                        && menu.selected != index
                                    {
                                        menu.selected = index;
                                        cx.notify();
                                    }
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        if let Some(menu) = &mut this.slash {
                                            menu.selected = index;
                                        }
                                        this.slash_commit(cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(
                                    gpui::svg()
                                        .path(command.icon())
                                        .size(px(16.))
                                        .flex_shrink_0()
                                        .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .text_sm()
                                        .line_height(px(16.))
                                        .child(label),
                                )
                        }),
                )
                .into_any_element(),
        )
    }

    pub(super) fn mention_popup(
        &mut self,
        position: Point<Pixels>,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.mention
            .as_ref()
            .filter(|menu| !menu.results.candidates.is_empty() || menu.results.error.is_some())
            .map(|menu| {
                div()
                    .id("mention-menu")
                    .a11y_group(gpui::Role::ListBox, "Mentions")
                    .absolute()
                    .left(position.x)
                    .top(position.y)
                    .max_w(px(280.))
                    .min_w(px(160.))
                    .p_1()
                    .rounded(crate::ui::theme::radius::LG)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.popover)
                    .text_color(colors.popover_foreground)
                    .children(menu.results.candidates.iter().enumerate().map(
                        |(index, candidate)| {
                            let icon = match candidate.target {
                                MentionTarget::Human(_) => "editor/UserIcon.svg",
                                MentionTarget::Session(_) => "editor/NoteIcon.svg",
                                MentionTarget::Organization(_) => "editor/Building03Icon.svg",
                            };
                            div()
                                .id(("mention-option", index))
                                .a11y_option(candidate.label.clone(), index == menu.selected)
                                .a11y_press(cx, move |this, _, cx| {
                                    if let Some(menu) = &mut this.mention {
                                        menu.selected = index;
                                    }
                                    this.commit_mention(cx);
                                })
                                .h(px(32.))
                                .px_3()
                                .rounded(crate::ui::theme::radius::CONTROL)
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .cursor_pointer()
                                .when(index == menu.selected, |view| view.bg(colors.muted))
                                .hover(|view| view.bg(colors.muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        if let Some(menu) = &mut this.mention {
                                            menu.selected = index;
                                        }
                                        this.commit_mention(cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(
                                    gpui::svg()
                                        .path(icon)
                                        .size(px(16.))
                                        .flex_shrink_0()
                                        .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .line_height(px(16.))
                                        .child(candidate.label.clone()),
                                )
                        },
                    ))
                    .children(menu.results.error.clone().map(|error| {
                        div()
                            .id("mention-error")
                            .a11y_status(error.clone(), false)
                            .px_2()
                            .py_1()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child(error)
                    }))
                    .into_any_element()
            })
    }

    pub(super) fn spell_popup(
        &mut self,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.spell_menu.as_ref().map(|menu| {
            let suggestion_count = menu.suggestions.len();
            let ignore_ix = suggestion_count;
            let learn_ix = suggestion_count + 1;
            div()
                .id("spell-menu")
                .a11y_group(gpui::Role::Menu, "Spelling")
                .absolute()
                .left(menu.position.x)
                .top(menu.position.y)
                .min_w(px(180.))
                .max_w(px(240.))
                .p_1()
                .rounded(crate::ui::theme::radius::LG)
                .border_1()
                .border_color(colors.border)
                .bg(colors.popover)
                .text_color(colors.popover_foreground)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .when(menu.suggestions.is_empty(), |view| {
                    view.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child("No suggestions"),
                    )
                })
                .children(
                    menu.suggestions
                        .iter()
                        .enumerate()
                        .map(|(index, suggestion)| {
                            let choice = suggestion.clone();
                            let press_choice = suggestion.clone();
                            div()
                                .id(("spell-suggestion", index))
                                .a11y_menu_item(suggestion.clone())
                                .a11y_press(cx, move |this, window, cx| {
                                    this.apply_spell_suggestion(&press_choice, window, cx);
                                })
                                .h(px(28.))
                                .px_3()
                                .rounded(crate::ui::theme::radius::CONTROL)
                                .flex()
                                .items_center()
                                .text_sm()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .cursor_pointer()
                                .when(index == menu.selected, |view| view.bg(colors.muted))
                                .hover(|view| view.bg(colors.muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        this.apply_spell_suggestion(&choice, window, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(suggestion.clone())
                        }),
                )
                .child(div().my_1().h(px(1.)).bg(colors.border))
                .child(
                    div()
                        .id("spell-ignore")
                        .a11y_menu_item("Ignore spelling")
                        .a11y_press(cx, |this, window, cx| this.ignore_spelling(window, cx))
                        .h(px(28.))
                        .px_3()
                        .rounded(crate::ui::theme::radius::CONTROL)
                        .flex()
                        .items_center()
                        .text_sm()
                        .cursor_pointer()
                        .when(menu.selected == ignore_ix, |view| view.bg(colors.muted))
                        .hover(|view| view.bg(colors.muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.ignore_spelling(window, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child("Ignore spelling"),
                )
                .child(
                    div()
                        .id("spell-learn")
                        .a11y_menu_item("Add to dictionary")
                        .a11y_press(cx, |this, window, cx| this.learn_spelling(window, cx))
                        .h(px(28.))
                        .px_3()
                        .rounded(crate::ui::theme::radius::CONTROL)
                        .flex()
                        .items_center()
                        .text_sm()
                        .cursor_pointer()
                        .when(menu.selected == learn_ix, |view| view.bg(colors.muted))
                        .hover(|view| view.bg(colors.muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.learn_spelling(window, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child("Add to dictionary"),
                )
                .into_any_element()
        })
    }
}
