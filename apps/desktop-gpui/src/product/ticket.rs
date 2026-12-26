//! Settings › Ticket: the Apple Reminders switch. The GitHub repository filter stays hidden.

use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, Focusable, SharedString, Subscription,
    Transformation, Window, div, percentage, prelude::*, px,
};
use serde_json::Value;

use super::{
    controls::{self, icon},
    preferences_view::PreferencesView,
};
use crate::ui::{
    a11y::Accessible,
    input::{InputEvent, TextInput},
    theme::{MEDIUM, Theme, radius, theme},
};

const REPOSITORY: &str = "todo_github_repository";

// Nothing reads the repository yet: the section returns with the feature that does.
const GITHUB_SHOWN: bool = false;

pub fn is_repository(value: &str) -> bool {
    let valid = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    };
    matches!(value.split_once('/'), Some((owner, repo)) if valid(owner) && valid(repo))
}

pub struct Ticket {
    open: [bool; 2],
    adding: bool,
    input: Entity<TextInput>,
    suggestions: Vec<String>,
    show_suggestions: bool,
    search: u64,
}

impl Ticket {
    pub fn new(cx: &mut Context<PreferencesView>) -> (Self, Subscription) {
        let placeholder = crate::i18n::t("Search or type owner/repo", cx);
        let input = cx.new(|cx| TextInput::new(placeholder, cx).inline());
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            match event {
                InputEvent::Submitted => {
                    let value = input.read(cx).buffer.text.trim().to_owned();
                    if is_repository(&value) {
                        this.select_repository(value, cx);
                    }
                }
                _ => this.search_repositories(cx),
            }
            cx.notify();
        });
        let ticket = Self {
            open: [false; 2],
            adding: false,
            input,
            suggestions: Vec::new(),
            show_suggestions: false,
            search: 0,
        };
        (ticket, subscription)
    }

    pub(super) fn refresh_locale(&self, cx: &mut App) {
        let placeholder = crate::i18n::t("Search or type owner/repo", cx);
        self.input
            .update(cx, |input, _| input.set_placeholder(placeholder));
    }
}

impl PreferencesView {
    fn select_repository(&mut self, repository: String, cx: &mut Context<Self>) {
        self.set(REPOSITORY, Value::String(repository), cx);
        self.close_repository_input(cx);
    }

    fn close_repository_input(&mut self, cx: &mut Context<Self>) {
        self.ticket.adding = false;
        self.ticket.show_suggestions = false;
        self.ticket.suggestions.clear();
        self.ticket.search += 1;
        self.ticket
            .input
            .update(cx, |input, cx| input.set_text(String::new(), cx));
        cx.notify();
    }

    /// Debounced by 300 ms.
    fn search_repositories(&mut self, cx: &mut Context<Self>) {
        self.ticket.search += 1;
        self.ticket.show_suggestions = true;
        let generation = self.ticket.search;
        let query = self.ticket.input.read(cx).buffer.text.trim().to_owned();
        if query.chars().count() < 2 {
            self.ticket.suggestions.clear();
            return;
        }
        let github = crate::workspace::task::github(&self.runtime, cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            if this
                .update(cx, |this, _| this.ticket.search != generation)
                .unwrap_or(true)
            {
                return;
            }
            let found = crate::workspace::task::search_repositories(github, query).await;
            let _ = this.update(cx, |this, cx| {
                if this.ticket.search == generation {
                    this.ticket.suggestions = found;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn ticket(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = theme(window);
        let mut providers = Vec::new();
        if GITHUB_SHOWN {
            providers.push((
                "GitHub",
                // Drawn as a mask in the text colour, so the mark reads in Paper and Night.
                gpui::svg()
                    .path("product/brands/github-icon.svg")
                    .size(px(20.))
                    .text_color(colors.foreground)
                    .into_any_element(),
                self.github(&colors, cx).into_any_element(),
            ));
        }
        if cfg!(target_os = "macos") {
            providers.push((
                "Apple Reminders",
                icon("product/CheckmarkCircle02Icon.svg", 20., colors.foreground)
                    .into_any_element(),
                self.apple_reminders(&colors, cx).into_any_element(),
            ));
        }
        let count = providers.len();
        let accent = colors.accent;
        let title = crate::i18n::t_resolved("Ticket", cx);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(controls::page_title(title.text).a11y_language(title.locale))
            .child(div().children(providers.into_iter().enumerate().map(
                |(index, (name, logo, content))| {
                    let open = self.ticket.open[index];
                    let group = SharedString::from(format!("ticket-provider-{index}"));
                    div()
                        .when(index + 1 < count, |item| {
                            item.border_b_1().border_color(colors.border)
                        })
                        .child(
                            div()
                                .id(group.clone())
                                .group(group.clone())
                                .mx(px(-12.))
                                .px_3()
                                .flex()
                                .items_center()
                                .gap_1()
                                .rounded(radius::CONTROL)
                                .cursor_pointer()
                                .hover(move |style| style.bg(accent))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.ticket.open[index] = !this.ticket.open[index];
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .py_3()
                                        .text_sm()
                                        .line_height(px(20.))
                                        .font_weight(MEDIUM)
                                        .child(logo)
                                        .child(name),
                                )
                                .child(
                                    icon(
                                        "product/ArrowDown01Icon.svg",
                                        16.,
                                        colors.muted_foreground,
                                    )
                                    .opacity(0.)
                                    .group_hover(group, |style| style.opacity(1.))
                                    .when(open, |caret| {
                                        caret.with_transformation(Transformation::rotate(
                                            percentage(0.5),
                                        ))
                                    }),
                                ),
                        )
                        .when(open, |item| {
                            item.child(
                                div()
                                    .pb_3()
                                    .text_sm()
                                    .flex()
                                    .flex_col()
                                    .gap_3()
                                    .child(content),
                            )
                        })
                },
            )))
            .into_any_element()
    }

    fn github(&self, colors: &Theme, cx: &mut Context<Self>) -> Div {
        let muted = colors.muted_foreground;
        let foreground = colors.foreground;
        let repository = self.text(REPOSITORY).trim().to_owned();
        let has_repository = !repository.is_empty();
        let small_button = |id: &'static str, path: &'static str| {
            div().id(id).cursor_pointer().child(icon(path, 14., muted))
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_xs()
                    .line_height(px(16.))
                    .text_color(muted)
                    .child(crate::i18n::t(
                        "Only public repositories are supported.",
                        cx,
                    )),
            )
            .when(has_repository && !self.ticket.adding, |view| {
                let url = format!("https://github.com/{repository}");
                view.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_sm().text_color(muted).child(repository.clone()))
                        .child(
                            small_button("ticket-repository-open", "product/ExternalLinkIcon.svg")
                                .on_click(move |_: &ClickEvent, _, cx| cx.open_url(&url)),
                        )
                        .child(
                            small_button("ticket-repository-remove", "product/XIcon.svg").on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.set(REPOSITORY, Value::String(String::new()), cx)
                                }),
                            ),
                        ),
                )
            })
            .child(if self.ticket.adding {
                self.repository_input(colors, cx).into_any_element()
            } else {
                div()
                    .id("ticket-repository-add")
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .line_height(px(16.))
                    .text_color(muted)
                    .cursor_pointer()
                    .hover(move |style| style.text_color(foreground))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.ticket.adding = true;
                        this.ticket
                            .input
                            .update(cx, |input, cx| input.focus_handle(cx).focus(window, cx));
                        cx.notify();
                    }))
                    .child(icon("product/PlusIcon.svg", 12., muted))
                    .child(crate::i18n::t(
                        if has_repository {
                            "Replace repository"
                        } else {
                            "Add repository"
                        },
                        cx,
                    ))
                    .into_any_element()
            })
    }

    fn apple_reminders(&self, colors: &Theme, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_xs()
                    .line_height(px(16.))
                    .text_color(colors.muted_foreground)
                    .child(crate::i18n::t(
                        "Each action item gets a Send to Reminders button. Reminders go to your default list.",
                        cx,
                    )),
            )
            .child(self.switch_row(
                crate::workspace::reminders::SETTING,
                crate::i18n::t_resolved("Send action items to Reminders", cx),
                None,
                true,
                colors,
                cx,
            ))
    }

    fn repository_input(&self, colors: &Theme, cx: &mut Context<Self>) -> Div {
        let value = self.ticket.input.read(cx).buffer.text.trim().to_owned();
        let valid = is_repository(&value);
        let muted = colors.muted_foreground;
        let foreground = colors.foreground;
        let accent = colors.accent;
        // A non-modal `Popover` that leaves focus in the input: a press outside or Escape in
        // the input closes it.
        let open = self.ticket.show_suggestions && !self.ticket.suggestions.is_empty();
        let suggestions = open.then(|| {
            div().absolute().top_full().left_0().child(
                gpui::deferred(
                    gpui::anchored().snap_to_window_with_margin(px(8.)).child(
                        div()
                            .id("ticket-suggestions")
                            .mt_1()
                            .w(px(288.))
                            .p_1()
                            .rounded(radius::LG)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.popover)
                            .occlude()
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.ticket.show_suggestions = false;
                                cx.notify();
                            }))
                            .children(self.ticket.suggestions.iter().enumerate().map(
                                |(index, repo)| {
                                    let repo = repo.clone();
                                    div()
                                        .id(SharedString::from(format!(
                                            "ticket-suggestion-{index}"
                                        )))
                                        .px_3()
                                        .py(px(6.))
                                        .rounded(radius::CONTROL)
                                        .text_sm()
                                        .text_color(muted)
                                        .cursor_pointer()
                                        .hover(move |style| style.bg(accent))
                                        .child(repo.clone())
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.select_repository(repo.clone(), cx)
                                            },
                                        ))
                                },
                            )),
                    ),
                )
                .with_priority(1),
            )
        });
        let text_button = |id: &'static str, label: &'static str, enabled: bool| {
            div()
                .id(id)
                .text_xs()
                .underline()
                .text_color(muted)
                .when(!enabled, |button| button.opacity(0.4))
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .hover(move |style| style.text_color(foreground))
                })
                .child(label)
        };
        div()
            .relative()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .h(px(36.))
                    .px_3()
                    .flex()
                    .items_center()
                    .rounded(radius::CONTROL)
                    .border_1()
                    .border_color(colors.input)
                    .text_sm()
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if open && event.keystroke.key == "escape" {
                            this.ticket.show_suggestions = false;
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .child(div().flex_1().h(px(20.)).child(self.ticket.input.clone()))
                    .children(suggestions),
            )
            .child(
                text_button("ticket-repository-submit", crate::i18n::t("Add", cx), valid).when(
                    valid,
                    |button| {
                        button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.select_repository(value.clone(), cx)
                        }))
                    },
                ),
            )
            .child(
                text_button(
                    "ticket-repository-cancel",
                    crate::i18n::t("Cancel", cx),
                    true,
                )
                .on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.close_repository_input(cx)),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::is_repository;

    #[test]
    fn repository_filter_accepts_only_owner_and_repo() {
        assert!(is_repository("zed-industries/zed.dev"));
        for invalid in ["zed", "a/b/c", "/zed", "owner/", "own er/repo"] {
            assert!(!is_repository(invalid), "{invalid}");
        }
    }
}
