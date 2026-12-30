//! The page itself: the model in use, the plan's other routes and the provider cards.

use gpui::{Context, Div, FontWeight, Render, SharedString, Window, div, prelude::*, px};

use super::{ProviderView, ReloadRestore, catalog, controls, focus_border, pill, provider_logo};
use crate::{
    i18n::LocalizedText,
    meeting::config::ProviderKind,
    product::provider_catalog::ProviderInfo,
    ui::{
        a11y::Accessible,
        theme::{Theme, radius, theme},
    },
};

struct ViewState {
    provider: String,
    provider_info: Option<&'static ProviderInfo>,
    provider_name: Option<SharedString>,
    cards: Vec<&'static ProviderInfo>,
    empty: bool,
    hosted: bool,
    hosted_info_open: bool,
    hosted_info_label: LocalizedText,
    hosted_info_focused: bool,
    on_device_focused: bool,
    own_keys_focused: bool,
    hide_keys_focused: bool,
    retry_focused: bool,
}

impl ProviderView {
    fn view_state(&self, window: &Window, cx: &Context<Self>) -> ViewState {
        let provider = self.provider();
        let provider_info = catalog(self.kind).iter().find(|info| info.id == provider);
        let provider_name = provider_info
            .map(|info| SharedString::from(info.name))
            .or_else(|| (!provider.is_empty()).then(|| provider.clone().into()));
        let query = self.search.read(cx).buffer.text.trim().to_lowercase();
        let cards = catalog(self.kind)
            .iter()
            .filter(|info| !info.built_in)
            .filter(|info| {
                query.is_empty()
                    || info.name.to_lowercase().contains(&query)
                    || info.id.contains(&query)
            })
            .collect::<Vec<_>>();
        let empty = cards.is_empty();
        let hosted = provider == "takeaway";
        let hosted_info_open = hosted && self.hosted_info_open;
        let hosted_info_label = crate::i18n::t_resolved("More about Takeaway", cx);
        let hosted_info_focused = self.hosted_info_focus.is_focused(window);
        let on_device_focused = self.on_device_focus.is_focused(window);
        let own_keys_focused = self.own_keys_focus.is_focused(window);
        let hide_keys_focused = self.hide_keys_focus.is_focused(window);
        let retry_focused = self.retry_focus.is_focused(window);
        ViewState {
            provider,
            provider_info,
            provider_name,
            cards,
            empty,
            hosted,
            hosted_info_open,
            hosted_info_label,
            hosted_info_focused,
            on_device_focused,
            own_keys_focused,
            hide_keys_focused,
            retry_focused,
        }
    }

    fn model_section(
        &self,
        state: &ViewState,
        colors: Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .debug_selector(|| "providers-model".into())
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(heading(crate::i18n::t("Model being used", cx)))
                    .when(state.hosted, |row| {
                        row.child(
                            div()
                                .id("providers-plan-info")
                                .a11y_button(state.hosted_info_label.text)
                                .a11y_language(state.hosted_info_label.locale)
                                .aria_expanded(state.hosted_info_open)
                                .flex_none()
                                .cursor_pointer()
                                .rounded(radius::SM)
                                .border_1()
                                .border_color(focus_border(state.hosted_info_focused, &colors))
                                .p(px(2.))
                                .opacity(if state.hosted_info_open { 1. } else { 0.7 })
                                .hover(|style| style.opacity(1.))
                                .a11y_keyboard_activate(
                                    &self.hosted_info_focus,
                                    cx,
                                    |this, _, cx| {
                                        this.toggle_hosted_info(cx);
                                    },
                                )
                                .child(controls::icon(
                                    "InfoIcon.svg",
                                    14.,
                                    colors.muted_foreground,
                                )),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .relative()
                            .flex_grow(2.)
                            .flex_basis(px(0.))
                            .min_w_0()
                            .child(
                                pill(&colors)
                                    .id("provider-select")
                                    .role(gpui::Role::ComboBox)
                                    .aria_label("Provider")
                                    .aria_expanded(self.menu)
                                    .justify_between()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.menu = !this.menu;
                                        if this.menu {
                                            this.refresh_on_device(cx);
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .when_some(state.provider_info, |view, info| {
                                                view.child(provider_logo(info, 14., &colors))
                                            })
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .when(state.provider_name.is_none(), |view| {
                                                        view.text_color(colors.muted_foreground)
                                                    })
                                                    .child(
                                                        state.provider_name.clone().unwrap_or_else(
                                                            || {
                                                                crate::i18n::t(
                                                                    "Select a provider",
                                                                    cx,
                                                                )
                                                                .into()
                                                            },
                                                        ),
                                                    ),
                                            ),
                                    )
                                    .child(controls::icon(
                                        "ArrowDown01Icon.svg",
                                        16.,
                                        colors.foreground.opacity(0.5),
                                    )),
                            )
                            .child(controls::dropdown(
                                "provider-select-menu",
                                self.menu.then(|| self.provider_menu(&colors, cx)),
                                false,
                                |this: &mut Self| this.menu = false,
                                window,
                                cx,
                            )),
                    )
                    .child(div().text_color(colors.muted_foreground).child("/"))
                    .child(self.model_select(&state.provider, &colors, window, cx)),
            )
            .when(
                self.kind == ProviderKind::Llm
                    && !state.provider.is_empty()
                    && !matches!(state.provider.as_str(), "takeaway" | "apple_foundation"),
                |view| view.child(self.reasoning_effort(&colors, window, cx)),
            )
            .when(state.hosted_info_open, |view| {
                view.child(controls::description(
                    "Included with your Takeaway plan. Nothing to set up.",
                    &colors,
                ))
            })
            .when(
                self.kind == ProviderKind::Stt
                    && matches!(state.provider.as_str(), "soniqo" | "apple_speech"),
                |view| {
                    view.child(controls::description(
                        "Download or remove on-device transcription models in Manage local models.",
                        &colors,
                    ))
                },
            )
    }

    fn hosted_note(&self, state: &ViewState, colors: Theme, cx: &mut Context<Self>) -> Div {
        div()
            .debug_selector(|| "providers-hosted-note".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(
                div()
                    .id("providers-on-device")
                    .a11y_button(crate::i18n::t("Use on-device", cx))
                    .text_sm()
                    .text_color(colors.primary)
                    .cursor_pointer()
                    .rounded(radius::SM)
                    .border_1()
                    .border_color(focus_border(state.on_device_focused, &colors))
                    .px_1()
                    .py(px(2.))
                    .a11y_keyboard_activate(&self.on_device_focus, cx, |this, _, cx| {
                        this.open_on_device_choices(cx);
                    })
                    .child(crate::i18n::t("Use on-device", cx)),
            )
            .child(
                div()
                    .id("providers-own-keys")
                    .a11y_button(crate::i18n::t("Use your own key", cx))
                    .text_sm()
                    .text_color(colors.primary)
                    .cursor_pointer()
                    .rounded(radius::SM)
                    .border_1()
                    .border_color(focus_border(state.own_keys_focused, &colors))
                    .px_1()
                    .py(px(2.))
                    .a11y_keyboard_activate(&self.own_keys_focus, cx, |this, _, cx| {
                        this.show_own_key_setup(cx);
                    })
                    .child(crate::i18n::t("Use your own key", cx)),
            )
    }

    fn keys_section(&self, state: &ViewState, colors: Theme, cx: &mut Context<Self>) -> Div {
        div()
            .debug_selector(|| "providers-keys".into())
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_3()
                            .child(heading(crate::i18n::t("Configure providers", cx)))
                            // Opened from "Use your own key": the way back.
                            .when(state.provider == "takeaway", |row| {
                                row.child(
                                    div()
                                        .id("providers-own-keys-hide")
                                        .a11y_button(crate::i18n::t("Hide", cx))
                                        .text_sm()
                                        .text_color(colors.muted_foreground)
                                        .cursor_pointer()
                                        .rounded(radius::SM)
                                        .border_1()
                                        .border_color(focus_border(
                                            state.hide_keys_focused,
                                            &colors,
                                        ))
                                        .px_1()
                                        .py(px(2.))
                                        .hover(|style| style.text_color(colors.foreground))
                                        .a11y_keyboard_activate(
                                            &self.hide_keys_focus,
                                            cx,
                                            |this, _, cx| {
                                                this.own_keys = false;
                                                cx.notify();
                                            },
                                        )
                                        .child(crate::i18n::t("Hide", cx)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(px(224.))
                            .h(px(32.))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded(radius::CONTROL)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.accent.opacity(0.5))
                            .text_sm()
                            .child(controls::icon(
                                "Search01Icon.svg",
                                16.,
                                colors.muted_foreground,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(20.))
                                    .line_height(px(20.))
                                    .child(self.search.clone()),
                            ),
                    ),
            )
            .when(!self.status.is_empty(), |view| {
                let retry = crate::i18n::t_resolved("Retry", cx);
                view.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .id("provider-status")
                                .a11y_status(self.status.clone(), self.load_failed)
                                .text_xs()
                                .line_height(px(16.))
                                .text_color(if self.load_failed {
                                    colors.destructive
                                } else {
                                    colors.muted_foreground
                                })
                                .child(self.status.clone()),
                        )
                        .when(self.load_failed, |row| {
                            row.child(
                                div()
                                    .id("providers-retry")
                                    .a11y_button(retry.text)
                                    .a11y_language(retry.locale)
                                    .h(px(28.))
                                    .px_3()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(radius::CONTROL)
                                    .border_1()
                                    .border_color(if state.retry_focused {
                                        colors.ring
                                    } else {
                                        colors.input
                                    })
                                    .bg(colors.background)
                                    .text_xs()
                                    .font_weight(crate::ui::theme::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors.accent))
                                    .a11y_keyboard_activate(&self.retry_focus, cx, |this, _, cx| {
                                        this.reload(ReloadRestore::All, cx);
                                    })
                                    .child(retry.text),
                            )
                        }),
                )
            })
            .children(
                state
                    .cards
                    .iter()
                    .copied()
                    .map(|info| self.card(info, &colors, cx)),
            )
            .when(state.empty, |view| view.child(empty_state(colors, cx)))
    }
}

fn heading(text: &'static str) -> Div {
    div()
        .text_base()
        .line_height(px(24.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

fn empty_state(colors: Theme, cx: &mut Context<ProviderView>) -> Div {
    div()
        .py_8()
        .text_center()
        .text_sm()
        .text_color(colors.muted_foreground)
        .child(crate::i18n::t("No providers found.", cx))
}

impl Render for ProviderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let state = self.view_state(window, cx);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(self.model_section(&state, colors, window, cx))
            .when(state.provider == "takeaway" && !self.own_keys, |view| {
                view.child(self.hosted_note(&state, colors, cx))
            })
            .when(state.provider != "takeaway" || self.own_keys, |view| {
                view.child(self.keys_section(&state, colors, cx))
            })
    }
}
