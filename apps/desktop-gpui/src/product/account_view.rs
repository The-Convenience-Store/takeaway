//! The account-backed settings pages: Account and Billing.

use std::sync::Arc;

use chrono::{Local, TimeZone};
use desktop_runtime::CancellationToken;
use gpui::{
    AnyElement, Context, Div, FocusHandle, FontWeight, SharedString, Stateful, Window, div,
    prelude::*, px,
};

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
    /// The Billing plan-management explanation is secondary; it opens on the info button.
    pub plan_info_open: bool,
}

impl AccountUi {
    /// Claims the single in-flight action slot; returns false while one is already running.
    /// Sign-out pending starts only once the slot is claimed, so a rejected confirm cannot
    /// leave the dialog stuck.
    fn begin_action(&mut self, action: &Action) -> bool {
        if self.busy {
            return false;
        }
        self.busy = true;
        if *action == Action::SignOut {
            self.signing_out = true;
        }
        true
    }
}

/// Focus handles for the keyboard-operable Account and Billing controls.
pub(super) struct AccountFocus {
    pub(super) sign_in: FocusHandle,
    pub(super) plan_info: FocusHandle,
    pub(super) checkout: FocusHandle,
    pub(super) manage: FocusHandle,
    pub(super) team: FocusHandle,
    pub(super) check_again: FocusHandle,
    pub(super) refresh: FocusHandle,
    pub(super) sign_out: FocusHandle,
    pub(super) cancel_sign_out: FocusHandle,
    pub(super) confirm_sign_out: FocusHandle,
}

impl AccountFocus {
    pub(super) fn new(cx: &gpui::App) -> Self {
        let handle = |index| cx.focus_handle().tab_stop(true).tab_index(index);
        Self {
            sign_in: handle(0),
            plan_info: handle(1),
            checkout: handle(2),
            manage: handle(3),
            team: handle(4),
            check_again: handle(2),
            refresh: handle(5),
            sign_out: handle(0),
            cancel_sign_out: handle(0),
            confirm_sign_out: handle(1),
        }
    }
}

fn focus_border(focused: bool, colors: &Theme) -> gpui::Hsla {
    if focused {
        colors.ring
    } else {
        colors.background.opacity(0.)
    }
}

/// The plan name as the account reports it, with a capital.
fn plan_label(plan: &str, cx: &gpui::App) -> String {
    let mut letters = plan.chars();
    match letters.next() {
        Some(first) if plan != "none" => first.to_uppercase().chain(letters).collect(),
        _ => crate::i18n::t("No plan", cx).into(),
    }
}

/// The trial's one limit, "4 h 56 min of 5 h free", or that its hours are gone. `None` off a
/// trial or while its limit is unknown.
pub fn trial_hours_line(claims: &account::Claims, locale: &str) -> Option<String> {
    if !claims.trial() {
        return None;
    }
    let key = account::TRANSCRIPTION;
    let left = *claims.remaining.get(key)?;
    if left <= 0. {
        return Some(crate::i18n::t_for(locale, "Free hours used up").into_owned());
    }
    let total = claims.limits.get(key).filter(|total| **total > 0.)?;
    Some(crate::i18n::tf_for(
        locale,
        "{left} of {total} free",
        &[
            ("left", &amount(key, left)),
            ("total", &amount(key, *total)),
        ],
    ))
}

/// The trial's end date under its hours. Hours gone means its hosted use is over, so there is
/// no end date to suggest more is coming.
fn trial_ends_line(claims: &account::Claims, locale: &str, now: i64) -> Option<String> {
    let end = claims
        .period_end
        .filter(|_| claims.trial_days_left(now).is_some())?;
    claims
        .has(account::TRANSCRIPTION)
        .then(|| crate::product::trial::ends_line_for(locale, end, now))
}

/// The line under the plan's name.
fn plan_status(
    claims: &account::Claims,
    label: Option<&String>,
    notice: Option<account::PlanNotice>,
    now: i64,
    colors: &Theme,
    cx: &gpui::App,
) -> Option<AnyElement> {
    let standing_now = claims.standing(now);
    let standing = standing_now.map(|standing| match standing {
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
        account::Standing::Canceled => crate::i18n::t("Your plan is canceled.", cx).to_owned(),
        account::Standing::Ended => crate::i18n::t("Your plan has ended.", cx).to_owned(),
    });
    let locale = crate::i18n::current_locale(cx);
    let trial_end = claims
        .period_end
        .filter(|_| claims.trial_days_left(now).is_some());
    if notice == Some(account::PlanNotice::Updating) {
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(crate::chat::spinner(
                    "billing-updating-spinner",
                    12.,
                    colors.primary,
                ))
                .child(crate::i18n::t("Updating your plan…", cx).to_owned())
                .into_any_element(),
        )
    } else if notice == Some(account::PlanNotice::Unchanged) {
        Some(
            div()
                .child(
                    crate::i18n::t(
                        "Your plan hasn’t changed yet. If you paid, it can take a few minutes.",
                        cx,
                    )
                    .to_owned(),
                )
                .into_any_element(),
        )
    } else if trial_end.is_some() {
        Some(
            div()
                .children(trial_hours_line(claims, locale).map(|line| {
                    div()
                        .text_color(colors.foreground)
                        .font_weight(crate::ui::theme::MEDIUM)
                        .child(line)
                }))
                .when_some(trial_ends_line(claims, locale, now), |view, ends| {
                    view.child(div().child(ends))
                })
                .into_any_element(),
        )
    } else if let Some(line) = standing {
        Some(div().child(line).into_any_element())
    } else if trial_refused(claims) {
        Some(
            div()
                .child(crate::i18n::t(
                    "A free trial isn't available for this account",
                    cx,
                ))
                .into_any_element(),
        )
    } else if trial_ended(claims) {
        Some(
            div()
                .child(crate::i18n::t("Your trial has ended", cx))
                .into_any_element(),
        )
    } else {
        // The plan name heads the card, so the status line adds the next date instead
        // of repeating it.
        label
            .as_ref()
            .filter(|_| claims.plan != account::NO_PLAN)
            .map(|_| {
                let status_line = claims
                    .period_end
                    .filter(|_| claims.status == "active")
                    .map(|end| {
                        let formatted = date(end);
                        crate::i18n::tf(
                            "Renews {formattedPeriodEnd}",
                            &[("formattedPeriodEnd", &formatted)],
                            cx,
                        )
                    })
                    .unwrap_or_else(|| crate::i18n::t("Active", cx).to_owned());
                div().child(status_line).into_any_element()
            })
    }
}

/// While the card talks about a checkout, the round refresh button gives way to it.
fn shows_refresh(notice: Option<account::PlanNotice>) -> bool {
    notice.is_none()
}

/// Billing's buttons as (checkout, billing portal). A team seat is bought by the team, and only
/// a subscription has a portal to manage. A canceled plan still running is renewed in the
/// portal, since a fresh checkout would start a second subscription.
fn billing_buttons(claims: &account::Claims, now: i64) -> (bool, bool) {
    (
        claims.team_id.is_none() && !claims.renews_in_portal(now),
        claims.paid(),
    )
}

/// Billing's checkout button: a running paid plan changes plan, while a new one is chosen.
fn checkout_label(claims: &account::Claims, opening: bool) -> &'static str {
    if opening {
        "Opening plans…"
    } else if claims.paid() && matches!(claims.status.as_str(), "active" | "past_due") {
        "Change plan"
    } else {
        "Choose a plan"
    }
}

/// Whether the billing portal leads the plan's actions: when payment failed, or when a plan
/// still running is canceled and the portal is the only way to resume it.
fn manage_leads(manage: bool, checkout: bool, standing: Option<account::Standing>) -> bool {
    manage && (!checkout || standing == Some(account::Standing::PastDue))
}

/// Whether a plan-less account's trial has ended, as the sidebar also reports it.
fn trial_ended(claims: &account::Claims) -> bool {
    claims.plan == account::NO_PLAN
        && claims.trial_available == Some(false)
        && claims.no_trial().is_none()
}

/// Whether a signed-in account was refused a hosted trial, as opposed to having used one up.
fn trial_refused(claims: &account::Claims) -> bool {
    claims.no_trial().is_some()
}

/// The section note under "Your plan", derived from who manages the plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlanNote {
    Team,
    EndingOrCanceled,
    ActivePaid,
}

impl PlanNote {
    fn localized(self, cx: &gpui::App) -> crate::i18n::LocalizedText {
        crate::i18n::t_resolved(
            match self {
                Self::Team => "Your team manages seats and billing.",
                Self::EndingOrCanceled => "Resume your plan in the billing portal.",
                Self::ActivePaid => "Manage or cancel your subscription in the billing portal.",
            },
            cx,
        )
    }
}

fn plan_note(claims: &account::Claims, now: i64) -> Option<PlanNote> {
    if claims.team_id.is_some() {
        return Some(PlanNote::Team);
    }
    match claims.standing(now) {
        Some(account::Standing::Ending(_) | account::Standing::Canceled) => {
            Some(PlanNote::EndingOrCanceled)
        }
        // The card's past-due status already says to update the payment method.
        Some(account::Standing::PastDue | account::Standing::Ended) => None,
        None if claims.paid() => Some(PlanNote::ActivePaid),
        None => None,
    }
}

/// Whether Billing shows the Usage box. A trial's hours already lead its plan card, and a
/// plan-less account has no allowance to read.
fn show_usage(claims: Option<&account::Claims>) -> bool {
    !claims.is_some_and(|claims| {
        claims.trial() || claims.plan == account::NO_PLAN || claims.plan.is_empty()
    })
}

/// An allowance amount for display. Keys ending in `_seconds` read as time.
fn amount(key: &str, value: f64) -> String {
    if !key.ends_with("_seconds") {
        return format!("{}", value.round() as i64);
    }
    let minutes = if value > 0. {
        ((value / 60.).round() as i64).max(1)
    } else {
        0
    };
    if minutes >= 60 {
        if minutes % 60 == 0 {
            format!("{} h", minutes / 60)
        } else {
            format!("{} h {} min", minutes / 60, minutes % 60)
        }
    } else {
        format!("{minutes} min")
    }
}

/// The limit a usage bar can show: only when the hours left fit inside it.
fn bar_limit(limit: Option<f64>, left: f64) -> Option<f64> {
    limit.filter(|limit| *limit > 0. && left <= *limit)
}

/// Time used for the usage line. Nothing used reads "0 h", not "0 min".
fn used_amount(key: &str, used: f64) -> String {
    if used <= 0. && key.ends_with("_seconds") {
        "0 h".to_owned()
    } else {
        amount(key, used)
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
    focused: bool,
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
        // Chips are pills; buttons keep the Mac control's slight rounding.
        .rounded(if chip { radius::ROUND } else { radius::CONTROL })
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
        .border_1()
        .border_color(if focused {
            colors.ring
        } else if primary {
            colors.primary
        } else {
            colors.input
        })
        .when(primary, |view| {
            view.bg(colors.primary)
                .text_color(colors.primary_foreground)
                .hover(move |style| style.bg(hover))
        })
        // Secondary is outlined; a filled grey with grey text read as disabled.
        .when(!primary, |view| {
            view.bg(colors.background)
                .text_color(foreground)
                .hover(move |style| style.bg(hover))
        })
        .a11y_button(label.text)
        .a11y_language(label.locale)
        .child(label.text)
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

fn plan_section(
    detail: Option<crate::i18n::LocalizedText>,
    info_open: bool,
    info_focus: &FocusHandle,
    window: &Window,
    colors: &Theme,
    cx: &mut Context<ProductPane>,
) -> Div {
    let title = crate::i18n::t_resolved("Your plan", cx);
    let info_label = crate::i18n::t_resolved("More about your plan", cx);
    let has_detail = detail.is_some();
    let open = info_open && has_detail;
    let info_focused = info_focus.is_focused(window);
    div()
        .mb_2()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(controls::section_title(title.text).a11y_language(title.locale))
                .when(has_detail, |row| {
                    row.child(
                        div()
                            .id("billing-plan-info")
                            .a11y_button(info_label.text)
                            .a11y_language(info_label.locale)
                            .aria_expanded(open)
                            .flex_none()
                            .cursor_pointer()
                            .rounded(radius::SM)
                            .border_1()
                            .border_color(focus_border(info_focused, colors))
                            .p(px(2.))
                            .opacity(if open { 1. } else { 0.7 })
                            .hover(|style| style.opacity(1.))
                            .a11y_keyboard_activate(info_focus, cx, |this, _, cx| {
                                this.account_ui.plan_info_open = !this.account_ui.plan_info_open;
                                cx.notify();
                            })
                            .child(controls::icon("InfoIcon.svg", 14., colors.muted_foreground)),
                    )
                }),
        )
        .when_some(detail.filter(|_| open), |column, detail| {
            column.child(
                text_sm(colors, true)
                    .id("billing-plan-info-detail")
                    .a11y_text(detail.text)
                    .a11y_language(detail.locale)
                    .child(detail.text),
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
        if !self.account_ui.begin_action(&action) {
            return;
        }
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
            div().child(
                div()
                    .id("account-error")
                    .a11y_status(error.clone(), true)
                    .text_sm()
                    .text_color(colors.destructive)
                    .child(error.clone()),
            )
        })
    }

    /// Pages whose content depends on the Takeaway account.
    pub(super) fn account_page(
        &mut self,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let account = account::current(cx);
        Some(match self.active.id {
            "account" => self.account(&account, colors, window, cx),
            "billing" => self.billing(&account, colors, window, cx),
            "imports" => {
                if self.imports.is_none() {
                    let runtime = self.context.runtime.clone();
                    let view =
                        cx.new(|cx| super::local::imports_view::ImportsView::new(runtime, cx));
                    self.imports_subscription = Some(
                        cx.subscribe(&view, |_, _, event: &crate::contracts::ProductEvent, cx| {
                            cx.emit(event.clone())
                        }),
                    );
                    self.imports = Some(view);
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

    fn account(
        &mut self,
        account: &Account,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
            let sign_in = crate::i18n::t_resolved("Sign in", cx);
            let sign_in_focused = self.account_focus.sign_in.is_focused(window);
            let busy = self.account_ui.busy;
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
                                    "Sign in to transcribe meetings and write notes.",
                                    cx,
                                ))),
                        )
                        .child(
                            div()
                                .id("account-sign-in")
                                .a11y_button(sign_in.text)
                                .a11y_language(sign_in.locale)
                                .a11y_disabled(busy)
                                .h(px(40.))
                                .px_6()
                                .flex()
                                .items_center()
                                .gap_2()
                                .rounded(radius::CONTROL)
                                .border_2()
                                .border_color(if sign_in_focused {
                                    colors.ring
                                } else {
                                    colors.primary
                                })
                                .bg(colors.primary)
                                .text_color(colors.primary_foreground)
                                .text_sm()
                                .font_weight(crate::ui::theme::MEDIUM)
                                .when(busy, |view| {
                                    view.opacity(0.6)
                                        .cursor_default()
                                        .child(crate::chat::spinner(
                                            "account-sign-in-spinner",
                                            14.,
                                            colors.primary_foreground,
                                        ))
                                })
                                .when(!busy, |view| {
                                    view.cursor_pointer()
                                        .hover(move |style| style.bg(hover))
                                        .a11y_keyboard_activate(
                                            &self.account_focus.sign_in,
                                            cx,
                                            |this, _, cx| {
                                                this.account_action(
                                                    Surface::Account,
                                                    Action::SignIn,
                                                    vec![],
                                                    cx,
                                                )
                                            },
                                        )
                                })
                                .child(sign_in.text),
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
        let signing_out = self.account_ui.signing_out;
        let sign_out_disabled = signing_out || self.account_ui.busy;
        let sign_out_focused = self.account_focus.sign_out.is_focused(window);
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
                    div()
                        .id("account-sign-out")
                        .a11y_button(sign_out_label.text)
                        .a11y_language(sign_out_label.locale)
                        .a11y_disabled(sign_out_disabled)
                        .h(px(36.))
                        .px_4()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .rounded(radius::CONTROL)
                        .border_1()
                        .border_color(if sign_out_focused {
                            colors.ring
                        } else {
                            colors.input
                        })
                        .bg(colors.background)
                        .text_sm()
                        .font_weight(crate::ui::theme::MEDIUM)
                        .when(sign_out_disabled, |view| view.opacity(0.5).cursor_default())
                        .when(!sign_out_disabled, |view| {
                            view.cursor_pointer()
                                .hover(|style| style.bg(colors.accent))
                                .a11y_keyboard_activate(
                                    &self.account_focus.sign_out,
                                    cx,
                                    |this, _, cx| {
                                        this.account_ui.confirm_sign_out = true;
                                        cx.notify();
                                    },
                                )
                        })
                        .child(sign_out_label.text)
                        .into_any_element(),
                ),
            ))
            // Another email on this account. Today it grows a small trial.
            .when(
                account.claims.as_ref().is_some_and(account::Claims::small_trial),
                |page| {
                    page.child(container(
                        crate::i18n::t_resolved("Add a work or school email", cx),
                        Some(
                            text_sm(colors, true)
                                .child(crate::i18n::t(
                                    "We'll send a link. Your trial grows once you tap it.",
                                    cx,
                                ))
                                .into_any_element(),
                        ),
                        Some(
                            controls::outline_button(
                                "account-add-work-email",
                                crate::i18n::t("Add work or school email", cx),
                                true,
                                colors,
                                Some(Box::new(|_, _, cx| account::grow_trial(cx))),
                            )
                            .into_any_element(),
                        ),
                    ))
                },
            )
            .when_some(
                cx.try_global::<crate::application_services::PlatformAccount>()
                    .and_then(|account| account.platform.delete_account_url().ok()),
                |page, url| {
                    page.child(container(
                        crate::i18n::t_resolved("Delete account", cx),
                        Some(
                            text_sm(colors, true)
                                .child(crate::i18n::t(
                                    "Your browser opens to delete your account and end your plan. Your notes on this Mac stay.",
                                    cx,
                                ))
                                .into_any_element(),
                        ),
                        Some(
                            controls::outline_button(
                                "account-delete",
                                crate::i18n::t_resolved("Delete account", cx).text,
                                true,
                                colors,
                                Some(Box::new(move |_, _, cx: &mut gpui::App| {
                                    delete_account(url.as_str(), cx)
                                })),
                            )
                            .into_any_element(),
                        ),
                    ))
                },
            )
            .children(error)
            .child(profile)
    }

    /// The sign-out confirmation, drawn over the whole pane.
    pub(super) fn sign_out_dialog(
        &self,
        colors: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.account_ui.confirm_sign_out {
            return None;
        }
        let pending = self.account_ui.signing_out;
        let cancel_focus = self.account_focus.cancel_sign_out.clone();
        let confirm_focus = self.account_focus.confirm_sign_out.clone();
        if !cancel_focus.is_focused(window) && !confirm_focus.is_focused(window) {
            cancel_focus.focus(window, cx);
        }
        let cancel_focused = cancel_focus.is_focused(window);
        let confirm_focused = confirm_focus.is_focused(window);
        let cancel_hover = colors.background.opacity(0.8);
        let confirm_hover = colors.destructive.opacity(0.9);
        let title = crate::i18n::t_resolved("Sign out of Takeaway?", cx);
        let description = crate::i18n::t(
            if crate::product::account::required(cx) {
                "You'll need to sign in again to use Takeaway. Your notes stay on this Mac."
            } else {
                "You'll need to sign in again to get transcripts and notes."
            },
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
                        .border_color(colors.border)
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
                                        .a11y_disabled(pending)
                                        .h(px(32.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(radius::CONTROL)
                                        .border_1()
                                        .border_color(if cancel_focused {
                                            colors.ring
                                        } else {
                                            colors.border
                                        })
                                        .bg(colors.background.opacity(0.5))
                                        .text_xs()
                                        .font_weight(crate::ui::theme::MEDIUM)
                                        .when(pending, |view| view.opacity(0.5))
                                        .when(!pending, |view| {
                                            view.cursor_pointer()
                                                .hover(move |style| style.bg(cancel_hover))
                                                .a11y_keyboard_activate(
                                                    &cancel_focus,
                                                    cx,
                                                    move |this, window, cx| {
                                                        this.account_ui.confirm_sign_out = false;
                                                        this.account_focus
                                                            .sign_out
                                                            .focus(window, cx);
                                                        cx.notify();
                                                    },
                                                )
                                        })
                                        .child(cancel_label.text),
                                )
                                .child(
                                    div()
                                        .id("sign-out-confirm")
                                        .a11y_button(confirm_label.text)
                                        .a11y_language(confirm_label.locale)
                                        .a11y_disabled(pending)
                                        .h(px(32.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(radius::CONTROL)
                                        .border_1()
                                        .border_color(if confirm_focused {
                                            colors.ring
                                        } else {
                                            colors.destructive
                                        })
                                        .bg(colors.destructive)
                                        .text_color(colors.destructive_foreground)
                                        .text_xs()
                                        .font_weight(crate::ui::theme::MEDIUM)
                                        .when(pending, |view| view.opacity(0.5))
                                        .when(!pending, |view| {
                                            view.cursor_pointer()
                                                .hover(move |style| style.bg(confirm_hover))
                                                .a11y_keyboard_activate(
                                                    &confirm_focus,
                                                    cx,
                                                    |this, _, cx| {
                                                        this.account_action(
                                                            Surface::Account,
                                                            Action::SignOut,
                                                            vec![],
                                                            cx,
                                                        );
                                                    },
                                                )
                                        })
                                        .child(confirm_label.text),
                                ),
                        ),
                ),
        )
    }

    fn billing(
        &mut self,
        account: &Account,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if !account.signed_in() {
            return page(crate::i18n::t_resolved("Billing", cx)).child(container(
                crate::i18n::t_resolved("Sign in to see your plan", cx),
                None,
                Some(
                    controls::outline_button(
                        "billing-sign-in",
                        crate::i18n::t("Sign in", cx),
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
            .child(self.plan_card(account, colors, window, cx))
            .when_some(
                self.plan_usage(account, colors, cx)
                    .filter(|_| show_usage(account.claims.as_ref())),
                |view, usage| view.child(usage),
            )
            .children(self.error_notice(colors))
    }

    /// The plan the account reports, its state, and the way to the hosted billing page.
    fn plan_card(
        &mut self,
        account: &Account,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let claims = account.claims.clone().unwrap_or_default();
        let busy = self.account_ui.busy;
        let now = account::now();
        let standing_now = claims.standing(now);
        let (checkout, manage) = billing_buttons(&claims, now);
        let notice = account::plan_notice(cx);
        let updating = notice == Some(account::PlanNotice::Updating);
        let unchanged = notice == Some(account::PlanNotice::Unchanged);
        // Nothing to offer until the plan has loaded, or while it's being updated.
        let checkout = checkout && account.claims.is_some() && !updating;
        let manage_primary = notice.is_none() && manage_leads(manage, checkout, standing_now);
        let label = account
            .claims
            .as_ref()
            .map(|claims| plan_label(&claims.plan, cx));
        let status = plan_status(&claims, label.as_ref(), notice, now, colors, cx);
        div()
            .child(plan_section(
                plan_note(&claims, now).map(|note| note.localized(cx)),
                self.account_ui.plan_info_open,
                &self.account_focus.plan_info,
                window,
                colors,
                cx,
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
                    .border_color(colors.border)
                    .bg(colors.card)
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
                            .when(unchanged, |row| {
                                row.child(
                                    pill(
                                        "billing-check-again",
                                        crate::i18n::t_resolved("Check again", cx),
                                        true,
                                        false,
                                        self.account_focus.check_again.is_focused(window),
                                        colors,
                                    )
                                    .a11y_keyboard_activate(
                                        &self.account_focus.check_again,
                                        cx,
                                        |_, _, cx| account::check_plan_again(cx),
                                    ),
                                )
                            })
                            .when(checkout, |row| {
                                let opening = account::opening_plans(cx);
                                let disabled = busy || opening;
                                row.child(
                                    pill(
                                        "billing-checkout",
                                        crate::i18n::t_resolved(checkout_label(&claims, opening), cx),
                                        !manage_primary && !unchanged,
                                        false,
                                        self.account_focus.checkout.is_focused(window),
                                        colors,
                                    )
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    // Reversed so the spinner leads the label, as in the sidebar.
                                    .when(opening, |view| {
                                        view.flex_row_reverse().child(crate::chat::spinner(
                                            "billing-checkout-spinner",
                                            12.,
                                            colors.primary_foreground,
                                        ))
                                    })
                                    .a11y_disabled(disabled)
                                    .when(disabled, |view| {
                                        view.opacity(0.5).cursor_default()
                                    })
                                    // Shares the upgrade flow so every surface shows it opening.
                                    .when(!disabled, |view| {
                                        view.a11y_keyboard_activate(
                                            &self.account_focus.checkout,
                                            cx,
                                            |this, _, cx| {
                                                this.account_ui.error = None;
                                                cx.notify();
                                                let pane = cx.weak_entity();
                                                account::open_checkout_then(cx, move |error, cx| {
                                                    let _ = pane.update(cx, |this, cx| {
                                                        this.account_ui.error = Some(error);
                                                        cx.notify();
                                                    });
                                                });
                                            },
                                        )
                                    }),
                                )
                            })
                            .when(manage, |row| {
                                row.child(
                                    pill(
                                        "billing-manage",
                                        crate::i18n::t_resolved("Manage billing", cx),
                                        manage_primary,
                                        false,
                                        self.account_focus.manage.is_focused(window),
                                        colors,
                                    )
                                    .a11y_disabled(busy)
                                    .when(busy, |view| view.opacity(0.5).cursor_default())
                                    .when(!busy, |view| {
                                        view.a11y_keyboard_activate(
                                            &self.account_focus.manage,
                                            cx,
                                            |this, _, cx| {
                                                this.account_action(
                                                    Surface::Account,
                                                    Action::BillingPortal,
                                                    vec![],
                                                    cx,
                                                )
                                            },
                                        )
                                    }),
                                )
                            })
                            .when(claims.team_id.is_some(), |row| {
                                row.child(
                                    pill(
                                        "billing-team",
                                        crate::i18n::t_resolved("Manage team", cx),
                                        !checkout,
                                        false,
                                        self.account_focus.team.is_focused(window),
                                        colors,
                                    )
                                    .a11y_keyboard_activate(
                                        &self.account_focus.team,
                                        cx,
                                        |_, _, cx| {
                                            if let Some(url) = cx
                                                .try_global::<crate::application_services::PlatformAccount>(
                                                )
                                                .and_then(|account| account.platform.team_url().ok())
                                            {
                                                cx.open_url(url.as_str());
                                            }
                                        },
                                    ),
                                )
                            })
                            .children(shows_refresh(notice).then(|| {
                                let refresh = crate::i18n::t_resolved("Refresh plan", cx);
                                let tip_colors = *colors;
                                let refresh_hover = colors.muted;
                                let refresh_focused =
                                    self.account_focus.refresh.is_focused(window);
                                div()
                                    .id("billing-refresh")
                                    .a11y_button(refresh.text)
                                    .a11y_language(refresh.locale)
                                    .size(px(28.))
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .rounded(radius::CONTROL)
                                    .border_1()
                                    .border_color(if refresh_focused {
                                        colors.ring
                                    } else {
                                        colors.input
                                    })
                                    .bg(colors.background)
                                    .a11y_disabled(busy)
                                    .when(busy, |view| {
                                        view.opacity(0.5).cursor_default()
                                    })
                                    .when(!busy, |view| {
                                        view.cursor_pointer()
                                            .hover(move |style| style.bg(refresh_hover))
                                            .tooltip(move |_, cx| {
                                                cx.new(|_| RefreshTip {
                                                    text: refresh.text.into(),
                                                    colors: tip_colors,
                                                })
                                                .into()
                                            })
                                            .a11y_keyboard_activate(
                                                &self.account_focus.refresh,
                                                cx,
                                                |this, _, cx| {
                                                    this.account_action(
                                                        Surface::Account,
                                                        Action::RefreshAccount,
                                                        vec![],
                                                        cx,
                                                    )
                                                },
                                            )
                                    })
                                    .child(controls::icon(
                                        "product/RefreshIcon.svg",
                                        14.,
                                        colors.foreground,
                                    ))
                            })),
                    ),
        )
    }

    /// What is left of each allowance the account reports for this period.
    fn plan_usage(&self, account: &Account, colors: &Theme, cx: &gpui::App) -> Option<Div> {
        let claims = account.claims.as_ref()?;
        // People buy hours. AI tokens are how we meter costs, not something to read.
        let shown: Vec<_> = claims
            .remaining
            .iter()
            .filter(|(key, _)| key.ends_with("_seconds"))
            .collect();
        if shown.is_empty() {
            return None;
        }
        let count = shown.len();
        let rows = shown.into_iter().enumerate().map(|(index, (key, left))| {
            // More left than the limit (a top-up or a rollover) reads as plain hours left.
            let limit = bar_limit(claims.limits.get(key).copied(), *left);
            // Time used, so the bar starts empty and fills as the person records.
            let used = limit.map(|limit| (limit - left).clamp(0., limit));
            let used_text = used.map(|used| used_amount(key, used));
            let left_text = amount(key, *left);
            let bar_description = used_text.as_ref().zip(limit).map(|(used, limit)| {
                format!("{used} used of {}, {left_text} left", amount(key, limit))
            });
            let filled = used.is_some_and(|used| used > 0.);
            let fraction = used
                .zip(limit)
                .map(|(used, limit)| (used / limit).clamp(0., 1.) as f32);
            div()
                .px_5()
                .py_4()
                .when(index + 1 < count, |view| {
                    view.border_b_1().border_color(colors.border)
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_end()
                        .justify_between()
                        .gap_x_4()
                        .gap_y_1()
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            text_sm(colors, false)
                                                .font_weight(crate::ui::theme::MEDIUM)
                                                .child(usage_label(key, cx)),
                                        )
                                        .when(key == account::TRANSCRIPTION, |view| {
                                            view.child(crate::product::controls::info(
                                                "info-usage-transcription",
                                                crate::i18n::t_shared(
                                                    "The hours of recordings your plan can turn into text each month.",
                                                    cx,
                                                ),
                                                colors,
                                            ))
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_end()
                                .gap_1()
                                .child(
                                    div()
                                        .text_lg()
                                        .line_height(px(24.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .font_features(crate::ui::theme::tabular_figures())
                                        .child(match &used_text {
                                            Some(used) => crate::i18n::tf(
                                                "{amount} used",
                                                &[("amount", used)],
                                                cx,
                                            ),
                                            None => crate::i18n::tf(
                                                "{amount} left",
                                                &[("amount", &left_text)],
                                                cx,
                                            ),
                                        }),
                                )
                                .when_some(limit, |view, limit| {
                                    let total = amount(key, limit);
                                    view.child(
                                        div()
                                            .text_xs()
                                            .line_height(px(20.))
                                            .text_color(colors.muted_foreground)
                                            .child(crate::i18n::tf(
                                                "of {total}",
                                                &[("total", &total)],
                                                cx,
                                            )),
                                    )
                                }),
                        ),
                )
                .when_some(fraction, |view, fraction| {
                    view.child(
                        div()
                            .id(SharedString::from(format!("usage-bar:{key}")))
                            .role(gpui::Role::ProgressIndicator)
                            .aria_label(usage_label(key, cx))
                            .when_some(bar_description.clone(), |bar, description| {
                                bar.aria_value(description)
                            })
                            .mt_3()
                            .h(px(8.))
                            .w_full()
                            .rounded(radius::ROUND)
                            .overflow_hidden()
                            .bg(colors.border)
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(fraction))
                                    .when(filled, |view| view.min_w(px(8.)))
                                    .rounded(radius::ROUND)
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
                        .border_color(colors.border)
                        .bg(colors.card)
                        .children(rows),
                ),
        )
    }
}

struct RefreshTip {
    text: SharedString,
    colors: Theme,
}

impl gpui::Render for RefreshTip {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        div()
            .max_w(px(280.))
            .px_3()
            .py_2()
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(self.colors.border)
            .bg(self.colors.popover)
            .shadow_md()
            .text_xs()
            .line_height(px(16.))
            .text_color(self.colors.popover_foreground)
            .child(self.text.clone())
    }
}

/// Delete account: usage after this starts under a new anonymous id, even if the deletion
/// finishes in the browser while the app is still signed in.
fn delete_account(url: &str, cx: &mut gpui::App) {
    crate::telemetry::clear_plan();
    cx.open_url(url);
}

#[cfg(test)]
mod tests {
    use super::{bar_limit, used_amount};
    use crate::product::account;

    #[test]
    fn check_again_replaces_the_refresh_button() {
        use crate::product::account::PlanNotice::*;
        assert!(!super::shows_refresh(Some(Unchanged)));
        assert!(!super::shows_refresh(Some(Updating)));
        assert!(super::shows_refresh(None));
    }

    #[test]
    fn usage_reads_as_time_used_and_never_says_zero_used_for_more_than_the_limit() {
        let key = account::TRANSCRIPTION;
        assert_eq!(used_amount(key, 0.), "0 h");
        assert_eq!(used_amount(key, 21_600.), "6 h");
        assert_eq!(used_amount(key, 54_000.), "15 h");
        // A full allowance, a spent one and an unknown limit.
        assert_eq!(bar_limit(Some(54_000.), 54_000.), Some(54_000.));
        assert_eq!(bar_limit(Some(54_000.), 0.), Some(54_000.));
        assert_eq!(bar_limit(None, 100.), None);
        // More left than the limit shows plain hours left with no bar.
        assert_eq!(bar_limit(Some(54_000.), 90_000.), None);
    }

    use super::amount;

    /// Nothing holds the second-open guard here, as when the first checkout is back before the
    /// key goes up, so a second ask would be a second checkout.
    #[gpui::test]
    fn one_return_or_space_on_billing_asks_for_one_checkout(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = desktop_runtime::RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        cx.update(crate::ui::theme::UiFonts::init);
        cx.update(|cx| {
            account::set(
                account::Account {
                    user: Some(account::User {
                        id: "user".into(),
                        email: None,
                        created_at: None,
                    }),
                    claims: Some(account::Claims::default()),
                    stored_sign_in: true,
                },
                cx,
            )
        });
        let context = crate::contracts::LaneContext {
            runtime: runtime.clone(),
        };
        let (pane, cx) = cx.add_window_view(|window, cx| {
            crate::product::ProductPane::new(
                context,
                crate::contracts::ProductRoute::Billing,
                window,
                cx,
            )
        });
        cx.run_until_parked();
        let button = pane.read_with(cx, |pane, _| pane.account_focus.checkout.clone());
        cx.update(|window, cx| button.focus(window, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let asks = || account::CHECKOUT_ASKS.with(|asks| asks.get());
        for key in ["enter", "space"] {
            let before = asks();
            cx.simulate_keystrokes(key);
            assert_eq!(asks(), before, "{key} held down asks for nothing");
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
            assert_eq!(asks(), before + 1, "{key} asks once");
        }
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    #[gpui::test]
    fn delete_account_starts_a_new_usage_id(cx: &mut gpui::TestAppContext) {
        let calls = || crate::telemetry::CLEAR_PLAN_CALLS.with(|calls| calls.get());
        let before = calls();
        cx.update(|cx| super::delete_account("https://example.com/delete", cx));
        assert_eq!(calls(), before + 1);
    }

    #[test]
    fn allowance_amounts_read_as_time_or_counts() {
        assert_eq!(amount("transcribe_seconds", 7200.), "2 h");
        assert_eq!(amount("transcribe_seconds", 9000.), "2 h 30 min");
        assert_eq!(amount("transcribe_seconds", 1500.), "25 min");
        assert_eq!(amount("transcribe_seconds", 10.), "1 min");
        assert_eq!(amount("transcribe_seconds", 0.), "0 min");
        assert_eq!(amount("summaries", 12.4), "12");
    }

    #[test]
    fn account_actions_do_not_overlap() {
        use super::Action;
        let mut ui = super::AccountUi::default();
        assert!(ui.begin_action(&Action::RefreshAccount));
        assert!(
            !ui.begin_action(&Action::SignOut),
            "a second action is refused while busy"
        );
        assert!(
            !ui.signing_out,
            "a rejected sign-out confirm must not leave the dialog pending"
        );
        ui.busy = false;
        assert!(
            ui.begin_action(&Action::SignOut),
            "the slot frees after the action finishes"
        );
        assert!(ui.signing_out);
    }

    #[test]
    fn sign_out_is_disabled_while_another_account_action_runs() {
        let mut ui = super::AccountUi::default();
        assert!(ui.begin_action(&super::Action::RefreshAccount));
        assert!(ui.busy);
        assert!(!ui.signing_out);
        assert!(!ui.begin_action(&super::Action::SignOut));
        assert!(!ui.signing_out);
    }

    #[test]
    fn billing_shows_one_trial_limit_and_the_right_buttons() {
        use super::{account::Claims, billing_buttons, trial_hours_line};
        let hours = |left: f64, total: f64| Claims {
            remaining: [(super::account::TRANSCRIPTION.to_owned(), left)].into(),
            limits: [(super::account::TRANSCRIPTION.to_owned(), total)].into(),
            ..Claims::default()
        };
        let trial = Claims {
            plan: "trial".into(),
            status: "trialing".into(),
            period_end: Some(1_000_000),
            ..hours(17_760., 18_000.)
        };
        assert_eq!(
            trial_hours_line(&trial, "en").as_deref(),
            Some("4 h 56 min of 5 h free")
        );
        assert!(super::trial_ends_line(&trial, "en", 0).is_some());
        let spent = Claims {
            remaining: [(super::account::TRANSCRIPTION.to_owned(), 0.)].into(),
            ..trial.clone()
        };
        assert_eq!(
            trial_hours_line(&spent, "en").as_deref(),
            Some("Free hours used up")
        );
        assert_eq!(super::trial_ends_line(&spent, "en", 0), None);
        assert_eq!(billing_buttons(&trial, 0), (true, false));
        assert!(!super::show_usage(Some(&trial)));
        // The limit is unknown until the service reports it.
        let unknown = Claims {
            limits: Default::default(),
            ..trial.clone()
        };
        assert_eq!(trial_hours_line(&unknown, "en"), None);
        // A partial allowance payload is unknown, not exhausted.
        let missing_remaining = Claims {
            remaining: Default::default(),
            ..trial.clone()
        };
        assert_eq!(trial_hours_line(&missing_remaining, "en"), None);
        // An explicit zero is exhausted even without a limit.
        let spent_without_limit = Claims {
            limits: Default::default(),
            ..spent.clone()
        };
        assert_eq!(
            trial_hours_line(&spent_without_limit, "en").as_deref(),
            Some("Free hours used up")
        );
        let paid = Claims {
            plan: "light".into(),
            status: "active".into(),
            ..hours(32_400., 54_000.)
        };
        assert_eq!(trial_hours_line(&paid, "en"), None);
        assert_eq!(billing_buttons(&paid, 0), (true, true));
        // A canceled plan still running renews in the portal, never through a second checkout.
        let ending = Claims {
            status: "canceled".into(),
            period_end: Some(100),
            ..paid.clone()
        };
        assert_eq!(billing_buttons(&ending, 0), (false, true));
        let canceled = Claims {
            period_end: None,
            ..ending.clone()
        };
        assert_eq!(billing_buttons(&canceled, 0), (false, true));
        // Once it has ended, a new plan is the way back.
        assert_eq!(billing_buttons(&ending, 100), (true, true));
        assert!(super::show_usage(Some(&paid)));
        let free = Claims {
            plan: super::account::NO_PLAN.into(),
            trial_available: Some(false),
            ..Claims::default()
        };
        assert_eq!(billing_buttons(&free, 0), (true, false));
        assert!(super::trial_ended(&free));
        assert!(!super::show_usage(Some(&free)));
        let refused = Claims {
            tier: Some(super::account::TrialTier {
                tier: "none".into(),
                grow_url: None,
                why: Some("used".into()),
            }),
            ..free.clone()
        };
        assert!(!super::trial_ended(&refused));
        let seat = Claims {
            plan: "teams".into(),
            status: "active".into(),
            team_id: Some("team".into()),
            ..Claims::default()
        };
        assert_eq!(billing_buttons(&seat, 0), (false, false));
    }

    #[test]
    fn billing_explains_how_each_plan_is_managed_and_refused_trials() {
        use super::account::{Claims, TrialTier};
        use super::{PlanNote, plan_note, trial_refused};
        let now = 1_000_000;
        let active = Claims {
            plan: "light".into(),
            status: "active".into(),
            remaining: [(super::account::TRANSCRIPTION.to_owned(), 3600.)].into(),
            ..Claims::default()
        };
        assert_eq!(plan_note(&active, now), Some(PlanNote::ActivePaid));
        let past_due = Claims {
            status: "past_due".into(),
            ..active.clone()
        };
        assert_eq!(plan_note(&past_due, now), None);
        let ending = Claims {
            status: "canceled".into(),
            period_end: Some(now + 86_400),
            ..active.clone()
        };
        assert_eq!(plan_note(&ending, now), Some(PlanNote::EndingOrCanceled));
        let canceled = Claims {
            period_end: None,
            ..ending.clone()
        };
        assert_eq!(plan_note(&canceled, now), Some(PlanNote::EndingOrCanceled));
        let ended = Claims {
            period_end: Some(now - 1),
            ..ending
        };
        assert_eq!(plan_note(&ended, now), None);
        let teams = Claims {
            plan: "teams".into(),
            team_id: Some("team".into()),
            ..active.clone()
        };
        assert_eq!(plan_note(&teams, now), Some(PlanNote::Team));
        let trial = Claims {
            plan: "trial".into(),
            status: "trialing".into(),
            ..Claims::default()
        };
        assert_eq!(plan_note(&trial, now), None);

        let no_plan = Claims {
            plan: super::account::NO_PLAN.into(),
            trial_available: Some(false),
            ..Claims::default()
        };
        assert!(!trial_refused(&no_plan));
        for why in ["disposable", "used"] {
            let refused = Claims {
                tier: Some(TrialTier {
                    tier: "none".into(),
                    grow_url: None,
                    why: Some(why.into()),
                }),
                ..no_plan.clone()
            };
            assert!(trial_refused(&refused));
            assert_eq!(plan_note(&refused, now), None);
        }
    }

    #[test]
    fn billing_actions_read_plainly_for_each_standing() {
        use super::account::{Claims, Standing};
        use super::{checkout_label, manage_leads};
        let active = Claims {
            plan: "light".into(),
            status: "active".into(),
            ..Claims::default()
        };
        assert_eq!(checkout_label(&active, false), "Change plan");
        assert_eq!(checkout_label(&active, true), "Opening plans…");
        assert!(!manage_leads(true, true, None));
        let past_due = Claims {
            status: "past_due".into(),
            ..active.clone()
        };
        assert_eq!(checkout_label(&past_due, false), "Change plan");
        assert!(manage_leads(true, true, Some(Standing::PastDue)));
        assert!(!manage_leads(true, true, Some(Standing::Ended)));
        let ending = Claims {
            status: "canceled".into(),
            period_end: Some(100),
            ..active
        };
        assert_eq!(checkout_label(&ending, false), "Choose a plan");
        let ended = Claims {
            period_end: None,
            ..ending.clone()
        };
        assert_eq!(checkout_label(&ended, false), "Choose a plan");
        assert!(manage_leads(true, false, Some(Standing::Ending(100))));
        assert!(!manage_leads(false, true, Some(Standing::Ended)));
        let trial = Claims {
            plan: "trial".into(),
            status: "trialing".into(),
            ..Claims::default()
        };
        assert_eq!(checkout_label(&trial, false), "Choose a plan");
    }
}
