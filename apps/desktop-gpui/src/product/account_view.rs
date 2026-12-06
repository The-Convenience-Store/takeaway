//! The account-backed settings pages: Account and Billing.

use std::sync::Arc;

use chrono::{Local, TimeZone};
use desktop_runtime::CancellationToken;
use gpui::{AnyElement, Context, Div, FontWeight, SharedString, Stateful, div, prelude::*, px};

use super::{
    ProductPane,
    account::{self, Account},
    controls,
    services::{Action, Mutation, Operation, Outcome, Request, Surface},
};
use crate::ui::a11y::Accessible;
use crate::ui::theme::{Theme, radius};

/// Page-local state, reset when the settings pane is rebuilt.
#[derive(Default)]
pub struct AccountUi {
    pub signing_in: bool,
    pub confirm_sign_out: bool,
    pub signing_out: bool,
    pub busy: bool,
    pub error: Option<String>,
}

/// The plan name as the account reports it, with a capital.
fn plan_label(plan: &str, cx: &gpui::App) -> String {
    let mut letters = plan.chars();
    match letters.next() {
        Some(first) if plan != "none" => first.to_uppercase().chain(letters).collect(),
        _ => crate::i18n::t("No plan", cx).into(),
    }
}

/// An allowance amount for display. Keys ending in `_seconds` read as time.
fn amount(key: &str, value: f64) -> String {
    if !key.ends_with("_seconds") {
        return format!("{}", value.round() as i64);
    }
    let minutes = (value / 60.).round() as i64;
    if minutes >= 60 {
        format!("{} h {} min", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min")
    }
}

/// The row title for an allowance key the account reports.
fn usage_label(key: &str, cx: &gpui::App) -> String {
    if key == "transcribe_seconds" {
        return crate::i18n::t("Transcription", cx).into();
    }
    let words = key
        .strip_suffix("_seconds")
        .unwrap_or(key)
        .replace('_', " ");
    let mut letters = words.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

fn date(seconds: i64) -> String {
    Local
        .timestamp_opt(seconds, 0)
        .single()
        .map(|date| date.format("%b %-d, %Y").to_string())
        .unwrap_or_default()
}

fn days_left(days: i64, cx: &gpui::App) -> String {
    if days == 1 {
        crate::i18n::t("1 day left", cx).into()
    } else {
        let count = days.to_string();
        crate::i18n::tf("{remaining} days left", &[("remaining", &count)], cx)
    }
}

fn text_sm(colors: &Theme, muted: bool) -> Div {
    div()
        .text_sm()
        .line_height(px(20.))
        .when(muted, |view| view.text_color(colors.muted_foreground))
}

fn heading(text: crate::i18n::LocalizedText) -> Stateful<Div> {
    div()
        .id(text.text)
        .a11y_heading(text.text, 3)
        .a11y_language(text.locale)
        .text_sm()
        .line_height(px(20.))
        .font_weight(crate::ui::theme::MEDIUM)
        .child(text.text)
}

/// A pill button, or its smaller chip form.
fn pill(
    id: impl Into<SharedString>,
    label: crate::i18n::LocalizedText,
    primary: bool,
    chip: bool,
    colors: &Theme,
) -> Stateful<Div> {
    let hover = if primary {
        colors.primary.opacity(0.9)
    } else {
        colors.muted
    };
    let foreground = colors.foreground;
    div()
        .id(id.into())
        .flex_shrink_0()
        .rounded(radius::ROUND)
        .when(chip, |view| {
            view.px_2()
                .py(px(2.))
                .text_size(px(10.))
                .line_height(px(15.))
        })
        .when(!chip, |view| {
            view.px_3().py(px(6.)).text_xs().line_height(px(16.))
        })
        .font_weight(crate::ui::theme::MEDIUM)
        .cursor_pointer()
        .when(primary, |view| {
            view.bg(colors.primary)
                .text_color(colors.primary_foreground)
                .hover(move |style| style.bg(hover))
        })
        .when(!primary, |view| {
            view.bg(colors.muted)
                .text_color(colors.muted_foreground)
                .hover(move |style| style.text_color(foreground))
        })
        .a11y_button(label.text)
        .a11y_language(label.locale)
        .child(label.text)
}

/// The destructive button, 36px tall.
fn destructive_button(
    id: &'static str,
    label: crate::i18n::LocalizedText,
    enabled: bool,
    colors: &Theme,
) -> Stateful<Div> {
    let hover = colors.destructive.opacity(0.9);
    div()
        .id(id)
        .h(px(36.))
        .px_4()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(radius::CONTROL)
        .bg(colors.destructive)
        .text_color(colors.destructive_foreground)
        .text_sm()
        .font_weight(crate::ui::theme::MEDIUM)
        .a11y_button(label.text)
        .a11y_disabled_language(!enabled, label.locale)
        .child(label.text)
        .when(!enabled, |view| view.opacity(0.5))
        .when(enabled, |view| {
            view.cursor_pointer().hover(move |style| style.bg(hover))
        })
}

/// A title and description with the action on the right.
fn container(
    title: crate::i18n::LocalizedText,
    description: Option<AnyElement>,
    action: Option<AnyElement>,
) -> Div {
    div()
        .min_w_0()
        .flex()
        .items_start()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(heading(title))
                .when_some(description, |view, description| view.child(description)),
        )
        .when_some(action, |view, action| {
            view.child(div().flex_shrink_0().child(action))
        })
}

fn page(title: crate::i18n::LocalizedText) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_8()
        .child(controls::page_title(title.text).a11y_language(title.locale))
}

fn section(
    title: crate::i18n::LocalizedText,
    description: Option<crate::i18n::LocalizedText>,
    colors: &Theme,
) -> Div {
    div()
        .mb_2()
        .flex()
        .flex_col()
        .gap_1()
        .child(controls::section_title(title.text).a11y_language(title.locale))
        .when_some(description, |view, description| {
            view.child(
                text_sm(colors, true)
                    .id(description.text)
                    .a11y_text(description.text)
                    .a11y_language(description.locale)
                    .child(description.text),
            )
        })
}

impl ProductPane {
    fn request(&self) -> Request {
        Request {
            scope: self.scope.clone(),
            generation: 0,
            cancel: CancellationToken::new(),
        }
    }

    /// Runs an account mutation through the account service.
    pub(super) fn account_action(
        &mut self,
        surface: Surface,
        action: Action,
        fields: Vec<(&'static str, String)>,
        cx: &mut Context<Self>,
    ) {
        let services = self.services.clone();
        let request = self.request();
        let mutation = Mutation {
            operation: Operation {
                id: format!("{action:?}").into(),
                label: "".into(),
                action: action.clone(),
                target_id: None,
                disabled_reason: None,
                confirmation: None,
            },
            fields: fields
                .into_iter()
                .map(|(key, value)| (Arc::from(key), Arc::from(value)))
                .collect(),
        };
        if action == Action::SignIn {
            crate::telemetry::track(
                "auth_started",
                &[
                    ("entry_point", serde_json::json!("desktop_sign_in")),
                    ("method", serde_json::json!("browser_handoff")),
                ],
            );
        }
        self.account_ui.busy = true;
        self.account_ui.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = services.perform(surface, request, mutation).await;
            let _ = this.update(cx, |this, cx| {
                this.account_ui.busy = false;
                match result {
                    Ok(Outcome::IdentityChanged(scope)) => {
                        if action == Action::SignOut {
                            crate::telemetry::track("user_signed_out", &[]);
                            let mut set = serde_json::Map::new();
                            set.insert("is_signed_up".into(), serde_json::json!(false));
                            crate::telemetry::set_properties(set, serde_json::Map::new());
                        }
                        this.account_ui = Default::default();
                        this.set_scope(scope.clone(), cx);
                        cx.emit(scope);
                    }
                    Ok(_) => {
                        if action == Action::SignIn {
                            this.account_ui.signing_in = true;
                        }
                    }
                    Err(error) => {
                        if action == Action::SignIn
                            && !matches!(error, desktop_runtime::ServiceError::Cancelled)
                        {
                            crate::telemetry::track(
                                "auth_failed",
                                &[
                                    ("entry_point", serde_json::json!("desktop_sign_in")),
                                    ("method", serde_json::json!("browser_handoff")),
                                    ("failure_stage", serde_json::json!("open_browser")),
                                ],
                            );
                        }
                        this.account_ui.signing_out = false;
                        this.account_ui.error = Some(if action == Action::SignOut {
                            crate::i18n::t("Takeaway couldn't sign you out. Try again.", cx).into()
                        } else {
                            error.to_string()
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn profile_card(&mut self, account: &Account, cx: &mut Context<Self>) -> AnyElement {
        let key = super::profile::key(account);
        if self
            .profile
            .as_ref()
            .is_none_or(|(current, _)| *current != key)
        {
            if let Some((_, card)) = &self.profile {
                card.update(cx, |card, cx| card.flush(cx));
            }
            let user = account
                .user
                .as_ref()
                .map(|user| (user.id.clone(), user.email.clone()));
            let runtime = self.context.runtime.clone();
            let card = cx.new(|cx| super::profile::ProfileCard::new(runtime, user, cx));
            self.profile = Some((key, card));
        }
        self.profile
            .as_ref()
            .map(|(_, card)| card.clone().into_any_element())
            .unwrap_or_else(|| div().into_any_element())
    }

    fn error_notice(&self, colors: &Theme) -> Option<Div> {
        self.account_ui.error.as_ref().map(|error| {
            div()
                .text_sm()
                .text_color(colors.destructive)
                .child(error.clone())
        })
    }

    /// Pages whose content depends on the Takeaway account.
    pub(super) fn account_page(&mut self, colors: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let account = account::current(cx);
        Some(match self.active.id {
            "account" => self.account(&account, colors, cx),
            "billing" => self.billing(&account, colors, cx),
            "imports" => {
                if self.imports.is_none() {
                    let runtime = self.context.runtime.clone();
                    self.imports = Some(
                        cx.new(|cx| super::local::imports_view::ImportsView::new(runtime, cx)),
                    );
                }
                div().children(self.imports.clone())
            }
            "insights" => {
                let user = account
                    .user
                    .as_ref()
                    .map_or("00000000-0000-0000-0000-000000000000".into(), |user| {
                        user.id.to_string()
                    });
                if self.insights.as_ref().is_none_or(|(id, _)| *id != user) {
                    let runtime = self.context.runtime.clone();
                    let id = user.clone();
                    let view = cx.new(|cx| super::insights::InsightsView::new(runtime, id, cx));
                    self.insights = Some((user, view));
                }
                div().children(self.insights.as_ref().map(|(_, view)| view.clone()))
            }
            _ => return None,
        })
    }

    fn account(&mut self, account: &Account, colors: &Theme, cx: &mut Context<Self>) -> Div {
        let profile = self.profile_card(account, cx);
        let error = self.error_notice(colors);
        let Some(user) = account.user.clone() else {
            if self.account_ui.signing_in {
                let reopen = crate::i18n::t_resolved("Reopen sign-in page", cx);
                return page(crate::i18n::t_resolved("Account", cx))
                    .child(
                        div().flex().flex_col().child(container(
                            crate::i18n::t_resolved("Finish sign-in", cx),
                            None,
                            Some(
                                crate::i18n::locale_scope(
                                    "locale:reopen-sign-in",
                                    reopen.locale,
                                    controls::outline_button(
                                        "reopen-sign-in",
                                        reopen.text,
                                        !self.account_ui.busy,
                                        colors,
                                        Some(Box::new(cx.listener(|this, _, _, cx| {
                                            this.account_action(
                                                Surface::Account,
                                                Action::SignIn,
                                                vec![],
                                                cx,
                                            )
                                        }))),
                                    ),
                                )
                                .into_any_element(),
                            ),
                        )),
                    )
                    .children(error);
            }
            let hover = colors.primary.opacity(0.9);
            let get_started = crate::i18n::t_resolved("Get started", cx);
            return page(crate::i18n::t_resolved("Account", cx))
                .child(
                    div()
                        .pb_4()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap_4()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(heading(crate::i18n::t_resolved("Sign in to Takeaway", cx)))
                                .child(text_sm(colors, true).child(crate::i18n::t(
                                    "Sign in for cloud transcription and AI models.",
                                    cx,
                                ))),
                        )
                        .child(
                            div()
                                .id("account-get-started")
                                .a11y_button(get_started.text)
                                .a11y_language(get_started.locale)
                                .h(px(40.))
                                .px_6()
                                .flex()
                                .items_center()
                                .rounded(radius::CONTROL)
                                .border_2()
                                .border_color(colors.primary)
                                .bg(colors.primary)
                                .text_color(colors.primary_foreground)
                                .text_sm()
                                .font_weight(crate::ui::theme::MEDIUM)
                                .cursor_pointer()
                                .hover(move |style| style.bg(hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.account_action(
                                        Surface::Account,
                                        Action::SignIn,
                                        vec![],
                                        cx,
                                    )
                                }))
                                .child(get_started.text),
                        )
                        .children(error),
                )
                .child(profile);
        };
        let sign_out_label = crate::i18n::t_resolved(
            if self.account_ui.signing_out {
                "Signing out..."
            } else {
                "Sign out"
            },
            cx,
        );
        page(crate::i18n::t_resolved("Account", cx))
            .child(container(
                crate::i18n::t_resolved("Your account", cx),
                Some(match user.email.clone() {
                    Some(email) => text_sm(colors, true)
                        .child(email.to_string())
                        .into_any_element(),
                    None => text_sm(colors, true)
                        .child(crate::i18n::t("Signed in", cx))
                        .into_any_element(),
                }),
                Some(
                    destructive_button(
                        "account-sign-out",
                        sign_out_label,
                        !self.account_ui.signing_out,
                        colors,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.account_ui.confirm_sign_out = true;
                        cx.notify();
                    }))
                    .into_any_element(),
                ),
            ))
            .children(error)
            .child(profile)
    }

    /// The sign-out confirmation, drawn over the whole pane.
    pub(super) fn sign_out_dialog(&self, colors: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if !self.account_ui.confirm_sign_out {
            return None;
        }
        let pending = self.account_ui.signing_out;
        let cancel_hover = colors.background.opacity(0.8);
        let confirm_hover = colors.destructive.opacity(0.9);
        let title = crate::i18n::t_resolved("Sign out of Takeaway?", cx);
        let description = crate::i18n::t(
            "You'll need to sign in again to use cloud transcription and AI models.",
            cx,
        );
        let cancel_label = crate::i18n::t_resolved("Cancel", cx);
        let confirm_label = crate::i18n::t_resolved(
            if pending {
                "Signing out..."
            } else {
                "Sign out"
            },
            cx,
        );
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(colors.scrim.opacity(0.4))
                .occlude()
                .child(
                    div()
                        .id("sign-out-dialog")
                        .a11y_dialog_language(title.text, title.locale)
                        .aria_description(description)
                        .w(px(320.))
                        .p_5()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .rounded(radius::XL)
                        .border_1()
                        .border_color(colors.border.opacity(0.45))
                        .bg(colors.card)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_2()
                                .text_center()
                                .text_size(px(13.))
                                .child(
                                    div()
                                        .line_height(px(20.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(title.text),
                                )
                                .child(div().line_height(px(17.7)).child(description)),
                        )
                        .child(
                            div()
                                .grid()
                                .grid_cols(2)
                                .gap_2()
                                .child(
                                    div()
                                        .id("sign-out-cancel")
                                        .a11y_button(cancel_label.text)
                                        .a11y_language(cancel_label.locale)
                                        .h(px(32.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(radius::CONTROL)
                                        .border_1()
                                        .border_color(colors.border.opacity(0.7))
                                        .bg(colors.background.opacity(0.5))
                                        .text_xs()
                                        .font_weight(crate::ui::theme::MEDIUM)
                                        .when(pending, |view| view.opacity(0.5))
                                        .when(!pending, |view| {
                                            view.cursor_pointer()
                                                .hover(move |style| style.bg(cancel_hover))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.account_ui.confirm_sign_out = false;
                                                    cx.notify();
                                                }))
                                        })
                                        .child(cancel_label.text),
                                )
                                .child(
                                    div()
                                        .id("sign-out-confirm")
                                        .a11y_button(confirm_label.text)
                                        .a11y_language(confirm_label.locale)
                                        .h(px(32.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(radius::CONTROL)
                                        .bg(colors.destructive)
                                        .text_color(colors.destructive_foreground)
                                        .text_xs()
                                        .font_weight(crate::ui::theme::MEDIUM)
                                        .when(pending, |view| view.opacity(0.5))
                                        .when(!pending, |view| {
                                            view.cursor_pointer()
                                                .hover(move |style| style.bg(confirm_hover))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.account_ui.signing_out = true;
                                                    this.account_action(
                                                        Surface::Account,
                                                        Action::SignOut,
                                                        vec![],
                                                        cx,
                                                    );
                                                }))
                                        })
                                        .child(confirm_label.text),
                                ),
                        ),
                ),
        )
    }

    fn billing(&mut self, account: &Account, colors: &Theme, cx: &mut Context<Self>) -> Div {
        if !account.signed_in() {
            return page(crate::i18n::t_resolved("Billing", cx)).child(container(
                crate::i18n::t_resolved("Takeaway works fully with your own keys", cx),
                None,
                Some(
                    controls::outline_button(
                        "billing-sign-in",
                        crate::i18n::t("Sign in to Takeaway", cx),
                        true,
                        colors,
                        Some(Box::new(cx.listener(|this, _, _, cx| {
                            this.select_page(super::navigation::page("account"), cx)
                        }))),
                    )
                    .into_any_element(),
                ),
            ));
        }
        page(crate::i18n::t_resolved("Billing", cx))
            .child(self.plan_card(account, colors, cx))
            .when_some(self.plan_usage(account, colors, cx), |view, usage| {
                view.child(usage)
            })
            .children(self.error_notice(colors))
    }

    /// The plan the account reports, its state, and the way to the hosted billing page.
    fn plan_card(&mut self, account: &Account, colors: &Theme, cx: &mut Context<Self>) -> Div {
        let claims = account.claims.clone().unwrap_or_default();
        let busy = self.account_ui.busy;
        let label = account
            .claims
            .as_ref()
            .map(|claims| plan_label(&claims.plan, cx));
        let standing = claims.standing().map(|standing| match standing {
            account::Standing::PastDue => crate::i18n::t(
                "Your payment didn't go through. Update your card to keep your plan.",
                cx,
            )
            .to_owned(),
            account::Standing::Ending(end) => crate::i18n::tf(
                "Your plan ends {formattedPeriodEnd}.",
                &[("formattedPeriodEnd", &date(end))],
                cx,
            ),
        });
        let status: Option<AnyElement> = if let Some(days) = claims.trial_days_left(account::now())
        {
            let mut parts = vec![days_left(days, cx)];
            if let Some(end) = claims.period_end {
                let formatted = date(end);
                parts.push(crate::i18n::tf(
                    "ends {formattedTrialEnd}",
                    &[("formattedTrialEnd", &formatted)],
                    cx,
                ));
            }
            Some(div().child(parts.join(" · ")).into_any_element())
        } else if let Some(line) = standing {
            Some(div().child(line).into_any_element())
        } else {
            label
                .as_ref()
                .filter(|_| claims.plan != account::NO_PLAN)
                .map(|label| {
                    let renewal =
                        claims
                            .period_end
                            .filter(|_| claims.status == "active")
                            .map(|end| {
                                let formatted = date(end);
                                format!(
                                    " · {}",
                                    crate::i18n::tf(
                                        "renews {formattedPeriodEnd}",
                                        &[("formattedPeriodEnd", &formatted)],
                                        cx,
                                    )
                                )
                            });
                    let plan_line = crate::i18n::tf(
                        "You're on the <0>{planLabel}</0> plan",
                        &[("planLabel", label)],
                        cx,
                    );
                    div()
                        .flex()
                        .flex_wrap()
                        .children(crate::i18n::rich_segments(&plan_line).into_iter().map(
                            |segment| match segment {
                                crate::i18n::RichSegment::Text(text) => div().child(text),
                                crate::i18n::RichSegment::Tagged { text, .. } => {
                                    div().font_weight(FontWeight::SEMIBOLD).child(text)
                                }
                            },
                        ))
                        .when_some(renewal, |view, renewal| view.child(renewal))
                        .into_any_element()
                })
        };
        div()
            .child(section(
                crate::i18n::t_resolved("Your plan", cx),
                Some(crate::i18n::t_resolved(
                    "Manage or cancel your subscription in the billing portal.",
                    cx,
                )),
                colors,
            ))
            .child(
                div()
                    .px_4()
                    .py_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .rounded(radius::LG)
                    .border_1()
                    .border_color(colors.border.opacity(0.6))
                    .child(match label {
                        // The plan is still loading.
                        None => div()
                            .w(px(160.))
                            .h(px(20.))
                            .rounded(radius::SM)
                            .bg(colors.muted),
                        Some(label) => div()
                            .min_w_0()
                            .child(
                                div()
                                    .text_base()
                                    .line_height(px(24.))
                                    .font_weight(crate::ui::theme::MEDIUM)
                                    .child(label),
                            )
                            .child(text_sm(colors, true).mt_1().children(status)),
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(claims.offer(), |row, offer| {
                                let (id, label, action) = match offer {
                                    // Refreshing a plan-less account starts its trial.
                                    account::Offer::Trial => (
                                        "billing-trial",
                                        crate::i18n::t_resolved("Start a trial", cx),
                                        Action::RefreshAccount,
                                    ),
                                    account::Offer::Checkout => (
                                        "billing-checkout",
                                        crate::i18n::t_resolved("Choose a plan", cx),
                                        Action::Checkout,
                                    ),
                                };
                                row.child(
                                    pill(id, label, true, false, colors)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.account_action(
                                                Surface::Account,
                                                action.clone(),
                                                vec![],
                                                cx,
                                            )
                                        }))
                                        .when(busy, |view| view.opacity(0.5)),
                                )
                            })
                            .child(
                                pill(
                                    "billing-manage",
                                    crate::i18n::t_resolved("Manage billing", cx),
                                    false,
                                    false,
                                    colors,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.account_action(
                                        Surface::Account,
                                        Action::BillingPortal,
                                        vec![],
                                        cx,
                                    )
                                }))
                                .when(busy, |view| view.opacity(0.5)),
                            )
                            .child(
                                div()
                                    .id("billing-refresh")
                                    .cursor_pointer()
                                    .when(busy, |view| view.opacity(0.5))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.account_action(
                                            Surface::Account,
                                            Action::RefreshAccount,
                                            vec![],
                                            cx,
                                        )
                                    }))
                                    .child(controls::icon(
                                        "product/RefreshIcon.svg",
                                        12.,
                                        colors.muted_foreground,
                                    )),
                            ),
                    ),
            )
    }

    /// What is left of each allowance the account reports for this period.
    fn plan_usage(&self, account: &Account, colors: &Theme, cx: &gpui::App) -> Option<Div> {
        let claims = account.claims.as_ref()?;
        if claims.remaining.is_empty() {
            return None;
        }
        let count = claims.remaining.len();
        let rows =
            claims
                .remaining
                .iter()
                .enumerate()
                .map(|(index, (key, left))| {
                    let limit = claims.limits.get(key).copied().filter(|limit| *limit > 0.);
                    let left_text = amount(key, *left);
                    div()
                        .px_4()
                        .py_3()
                        .when(index + 1 < count, |view| {
                            view.border_b_1().border_color(colors.border.opacity(0.6))
                        })
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .justify_between()
                                .gap_4()
                                .child(text_sm(colors, false).child(usage_label(key, cx)))
                                .child(text_sm(colors, false).flex_shrink_0().child(
                                    crate::i18n::tf("{amount} left", &[("amount", &left_text)], cx),
                                )),
                        )
                        .when_some(limit, |view, limit| {
                            let total = amount(key, limit);
                            view.child(
                                div()
                                    .mt(px(2.))
                                    .text_xs()
                                    .line_height(px(16.))
                                    .text_color(colors.muted_foreground)
                                    .child(crate::i18n::tf("of {total}", &[("total", &total)], cx)),
                            )
                            .child(
                                div()
                                    .mt_2()
                                    .h(px(6.))
                                    .w_full()
                                    .rounded(radius::CONTROL)
                                    .overflow_hidden()
                                    .bg(colors.muted)
                                    .child(
                                        div()
                                            .h_full()
                                            .w(gpui::relative(
                                                (1. - *left / limit).clamp(0., 1.) as f32
                                            ))
                                            .rounded(radius::CONTROL)
                                            .bg(colors.primary),
                                    ),
                            )
                        })
                });
        Some(
            div()
                .child(section(crate::i18n::t_resolved("Usage", cx), None, colors))
                .child(
                    div()
                        .rounded(radius::LG)
                        .overflow_hidden()
                        .border_1()
                        .border_color(colors.border.opacity(0.6))
                        .children(rows),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::amount;

    #[test]
    fn allowance_amounts_read_as_time_or_counts() {
        assert_eq!(amount("transcribe_seconds", 7200.), "2 h 0 min");
        assert_eq!(amount("transcribe_seconds", 1500.), "25 min");
        assert_eq!(amount("summaries", 12.4), "12");
    }
}
