//! The trial dialogs: trial started, a payment reminder as the end comes close, and trial
//! ended. Each shows once per account, kept in `app_settings`.

use std::collections::BTreeSet;

use desktop_runtime::{RuntimeHandle, ServiceError};
use gpui::{Context, FontWeight, Render, SharedString, Window, div, prelude::*, px};
use serde_json::json;

use crate::ui::theme::{Theme, radius, theme};

use super::account::{self, Account};
use crate::ui::a11y::Accessible;

const SEEN_KEY: &str = "gpui_trial_dialogs_seen";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    Started { days: i64 },
    Reminder { days: i64 },
    Ended,
}

/// Signed in with the plan loaded.
fn personal(account: &Account) -> bool {
    account.user.is_some() && account.claims.is_some()
}

/// The dialog to show now and the key that marks it seen.
pub fn next(account: &Account, now: i64, seen: &BTreeSet<String>) -> Option<(Dialog, String)> {
    if !personal(account) {
        return None;
    }
    let user = &account.user.as_ref()?.id;
    let claims = account.claims.as_ref()?;
    let unseen = |key: String| (!seen.contains(&key)).then_some(key);
    if let Some(days) = claims.trial_days_left(now) {
        if let Some(key) = unseen(format!("trial_started_seen:{user}")) {
            return Some((Dialog::Started { days }, key));
        }
        let threshold = if days <= 3 {
            3
        } else if days <= 7 {
            7
        } else {
            return None;
        };
        let end = claims.period_end.unwrap_or_default() * 1000;
        let key = unseen(format!(
            "trial_payment_reminder_seen:{user}:{end}:{threshold}"
        ))?;
        return Some((Dialog::Reminder { days }, key));
    }
    if claims.trial() && !claims.has_any() {
        let key = unseen(format!("trial_ended_seen:{user}"))?;
        return Some((Dialog::Ended, key));
    }
    None
}

pub struct TrialDialogs {
    runtime: RuntimeHandle,
    seen: Option<BTreeSet<String>>,
    open: Option<Dialog>,
    _account: gpui::Subscription,
}

impl TrialDialogs {
    pub fn new(runtime: RuntimeHandle, cx: &mut Context<Self>) -> Self {
        let account = cx.observe_global::<Account>(|this, cx| this.evaluate(cx));
        let this = Self {
            runtime: runtime.clone(),
            seen: None,
            open: None,
            _account: account,
        };
        cx.spawn(async move |this, cx| {
            // Before the runtime is ready, reads fail as busy and every dialog would show again.
            if !crate::runtime_bridge::ready(&runtime).await {
                return;
            }
            let stored = super::local::data::setting_value(&runtime, SEEN_KEY.into()).await;
            let seen = stored
                .ok()
                .flatten()
                .and_then(|value| serde_json::from_value::<BTreeSet<String>>(value).ok())
                .unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.seen = Some(seen);
                this.evaluate(cx);
            });
        })
        .detach();
        this
    }

    fn evaluate(&mut self, cx: &mut Context<Self>) {
        let Some(seen) = &mut self.seen else {
            return;
        };
        if let Some(open) = &self.open {
            // A trial dialog closes once the account leaves its trial, e.g. after buying.
            let account = account::current(cx);
            let in_trial = account
                .claims
                .as_ref()
                .is_some_and(|claims| claims.trial_days_left(account::now()).is_some());
            if matches!(open, Dialog::Started { .. } | Dialog::Reminder { .. }) && !in_trial {
                self.open = None;
                cx.notify();
            }
            return;
        }
        let Some((dialog, key)) = next(&account::current(cx), account::now(), seen) else {
            return;
        };
        seen.insert(key);
        let stored = json!(seen).to_string();
        match &dialog {
            Dialog::Reminder { days } => {
                crate::telemetry::track(
                    "trial_payment_reminder_shown",
                    &[
                        ("days_remaining", json!(days)),
                        ("reminder_threshold", json!(if *days <= 3 { 3 } else { 7 })),
                    ],
                );
            }
            Dialog::Ended => {
                crate::telemetry::track(
                    "paywall_viewed",
                    &[
                        ("entry_point", json!("trial_ended_dialog")),
                        ("feature", json!("hosted_plan")),
                    ],
                );
            }
            Dialog::Started { .. } => {}
        }
        self.open = Some(dialog);
        let write = self.runtime.submit(move |services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO app_settings (id, value_json, updated_at) VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ON CONFLICT(id) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at".into(),
                    vec![json!(SEEN_KEY), json!(stored)],
                )
                .await
                .map(|_| ())
                .map_err(|error| ServiceError::Failed(error.to_string().into()))
        });
        cx.background_executor()
            .spawn(async move {
                if let Ok(reply) = write
                    && let Err(error) = reply.receive().await
                {
                    tracing::warn!(%error, "trial dialog state was not saved");
                }
            })
            .detach();
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.open = None;
        cx.notify();
        self.evaluate(cx);
    }

    /// Opens checkout or the billing portal in the browser.
    fn open_billing(&mut self, checkout: bool, cx: &mut Context<Self>) {
        if let Some(account) = cx
            .try_global::<crate::application_services::PlatformAccount>()
            .cloned()
        {
            let open = account.billing(checkout);
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = open.await {
                        tracing::warn!(%error, "billing page did not open");
                    }
                })
                .detach();
        }
        self.close(cx);
    }
}

fn button(
    id: &'static str,
    label: crate::i18n::LocalizedText,
    primary: bool,
    colors: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let base = div()
        .id(id)
        .a11y_button(label.text)
        .a11y_language(label.locale)
        .h(px(32.))
        .px_4()
        .flex()
        .items_center()
        .justify_center()
        .rounded(radius::CONTROL)
        .text_xs()
        .font_weight(crate::ui::theme::MEDIUM)
        .cursor_pointer()
        .child(label.text);
    if primary {
        let hover = colors.primary_hover;
        base.bg(colors.primary)
            .text_color(colors.primary_foreground)
            .hover(move |style| style.bg(hover))
    } else {
        let hover = colors.background.opacity(0.8);
        base.border_1()
            .border_color(colors.border.opacity(0.7))
            .bg(colors.background.opacity(0.5))
            .hover(move |style| style.bg(hover))
    }
}

/// The trial dialog's icon: the brand mark on a quiet tile, dimmed once the trial ended.
fn icon(started: bool, colors: &Theme) -> impl IntoElement {
    div()
        .size(px(56.))
        .rounded(radius::XL)
        .flex()
        .items_center()
        .justify_center()
        .bg(colors.muted)
        .border_1()
        .border_color(colors.border)
        .child(
            gpui::svg()
                .path("product/TakeawayMark.svg")
                .size(px(28.))
                .text_color(if started {
                    colors.primary
                } else {
                    colors.muted_foreground
                }),
        )
}

impl Render for TrialDialogs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(dialog) = self.open.clone() else {
            return div().into_any_element();
        };
        let colors = theme(window);
        let (started, (title, title_locale), description) = match &dialog {
            Dialog::Started { days } => {
                let heading = crate::i18n::t_resolved("Your trial just started", cx);
                let days_str = days.to_string();
                let desc = crate::i18n::tf(
                    "Your {days}-day trial starts now. Add a payment method before it ends to keep your plan.",
                    &[("days", &days_str)],
                    cx,
                );
                (true, (heading.text.to_owned(), heading.locale), desc)
            }
            Dialog::Reminder { days } => {
                let title = if *days == 1 {
                    let heading = crate::i18n::t_resolved("Your trial ends in 1 day", cx);
                    (heading.text.to_owned(), heading.locale)
                } else {
                    let days_str = days.to_string();
                    crate::i18n::tf_resolved(
                        "Your trial ends in {daysRemaining} days",
                        &[("daysRemaining", &days_str)],
                        cx,
                    )
                };
                let desc = crate::i18n::t(
                    "Add a payment method before it ends to keep your plan without an interruption.",
                    cx,
                )
                .to_owned();
                (true, title, desc)
            }
            Dialog::Ended => {
                let heading = crate::i18n::t_resolved("Your trial has ended", cx);
                let desc = crate::i18n::t(
                    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                        "Your notes and recordings are safe. Free local transcription still works. Choose a plan anytime to keep hosted transcription and summaries."
                    } else {
                        "Your notes and recordings are safe. Choose a plan anytime to keep hosted transcription and summaries, or configure your own transcription provider."
                    },
                    cx,
                )
                .to_owned();
                (false, (heading.text.to_owned(), heading.locale), desc)
            }
        };
        let footer = match dialog {
            Dialog::Started { .. } => div().child(
                button(
                    "trial-got-it",
                    crate::i18n::t_resolved("Got it", cx),
                    true,
                    &colors,
                )
                .w_full()
                .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            ),
            Dialog::Reminder { days } => {
                let threshold = if days <= 3 { 3 } else { 7 };
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_2()
                    .child(
                        button(
                            "trial-not-now",
                            crate::i18n::t_resolved("Not now", cx),
                            false,
                            &colors,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .child(
                        button(
                            "trial-add-payment",
                            crate::i18n::t_resolved("Add payment method", cx),
                            true,
                            &colors,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            crate::telemetry::track(
                                "trial_payment_method_clicked",
                                &[
                                    ("days_remaining", json!(days)),
                                    ("reminder_threshold", json!(threshold)),
                                ],
                            );
                            this.open_billing(false, cx)
                        })),
                    )
            }
            Dialog::Ended => div()
                .grid()
                .grid_cols(2)
                .gap_2()
                .child(
                    button(
                        "trial-later",
                        crate::i18n::t_resolved("Maybe later", cx),
                        false,
                        &colors,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                )
                .child(
                    button(
                        "trial-upgrade",
                        crate::i18n::t_resolved("Choose a plan", cx),
                        true,
                        &colors,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        crate::telemetry::track(
                            "upgrade_clicked",
                            &[("source", json!("trial_ended"))],
                        );
                        this.open_billing(true, cx)
                    })),
                ),
        };
        let size = window.viewport_size();
        gpui::deferred(
            gpui::anchored()
                .position(gpui::point(px(0.), px(0.)))
                .child(
                    div()
                        .id("trial-dialog-backdrop")
                        // Deferred layers don't inherit the window's font.
                        .font_family(crate::ui::theme::system_font(cx))
                        .w(size.width)
                        .h(size.height)
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(gpui::black().opacity(0.4))
                        .occlude()
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                        .child(
                            div()
                                .id("trial-dialog")
                                .a11y_dialog_language(title.clone(), title_locale)
                                .aria_description(description.clone())
                                .w(px(320.))
                                .p_5()
                                .flex()
                                .flex_col()
                                .gap_4()
                                .rounded(radius::XL)
                                .border_1()
                                .border_color(colors.border.opacity(0.45))
                                .bg(colors.card)
                                .text_color(colors.foreground)
                                .on_click(|_, _, cx| cx.stop_propagation())
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap_2()
                                        .text_center()
                                        .text_size(px(13.))
                                        .child(icon(started, &colors))
                                        .child(
                                            div()
                                                .line_height(px(20.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(SharedString::from(title)),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .line_height(px(17.7))
                                                .child(SharedString::from(description)),
                                        ),
                                )
                                .child(footer),
                        ),
                ),
        )
        .with_priority(2)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::account::{Claims, User};

    fn account(claims: Claims) -> Account {
        Account {
            user: Some(User {
                id: "user".into(),
                email: None,
                created_at: None,
            }),
            claims: Some(claims),
        }
    }

    #[test]
    fn trial_dialogs_show_once_in_order() {
        let now = 1_000_000;
        let trialing = |days: i64| Claims {
            status: "trialing".into(),
            period_end: Some(now + days * 86_400 - 60),
            ..Claims::default()
        };
        let mut seen = BTreeSet::new();
        let (dialog, key) = next(&account(trialing(14)), now, &seen).unwrap();
        assert_eq!(dialog, Dialog::Started { days: 14 });
        seen.insert(key);
        assert_eq!(next(&account(trialing(14)), now, &seen), None);
        let (dialog, key) = next(&account(trialing(5)), now, &seen).unwrap();
        assert_eq!(dialog, Dialog::Reminder { days: 5 });
        seen.insert(key);
        assert_eq!(next(&account(trialing(5)), now, &seen), None);
        assert!(matches!(
            next(&account(trialing(2)), now, &seen),
            Some((Dialog::Reminder { days: 2 }, _))
        ));
        let ended = Claims {
            status: "trialing".into(),
            period_end: Some(now - 60),
            ..Claims::default()
        };
        assert!(matches!(
            next(&account(ended), now, &seen),
            Some((Dialog::Ended, _))
        ));
    }

    /// Created before the runtime was ready, the dialogs read their seen state as busy and showed
    /// an already seen dialog again: in a channel run the runtime waits for the channel's locks.
    #[gpui::test]
    fn a_seen_dialog_stays_seen_when_created_before_the_runtime_is_ready(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::time::Duration;

        use desktop_runtime::{Profile, Startup};
        use futures::executor::block_on;

        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let profile = || Profile {
            database: directory.path().join("app.db"),
        };
        let (previous, ready) = RuntimeHandle::start(profile()).unwrap();
        block_on(ready.receive()).unwrap();
        let seen = json!(["trial_started_seen:user"]).to_string();
        let saved = previous
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "INSERT INTO app_settings (id, value_json) VALUES (?1, ?2)".into(),
                        vec![json!(SEEN_KEY), json!(seen)],
                    )
                    .await
                    .map(|_| ())
                    .map_err(|error| ServiceError::Failed(error.to_string().into()))
            })
            .unwrap();
        block_on(saved.receive()).unwrap();
        // The previous process still holds the profile, so this runtime is starting.
        let startup = Startup {
            lock_wait: Duration::from_secs(30),
            ..Startup::default()
        };
        let (runtime, ready) = RuntimeHandle::start_with(profile(), startup).unwrap();
        let trialing = Claims {
            status: "trialing".into(),
            // Five days left: the 7-day reminder is due, the started dialog was seen.
            period_end: Some(account::now() + 5 * 86_400),
            ..Claims::default()
        };
        cx.update(|cx| cx.set_global(account(trialing)));
        let dialogs = cx.new(|cx| TrialDialogs::new(runtime.clone(), cx));
        cx.run_until_parked();

        block_on(previous.shutdown()).unwrap();
        block_on(ready.receive()).unwrap();
        for _ in 0..2000 {
            cx.run_until_parked();
            if dialogs.read_with(cx, |dialogs, _| dialogs.open.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            dialogs.read_with(cx, |dialogs, _| dialogs.open.clone()),
            Some(Dialog::Reminder { days: 5 })
        );
        drop(dialogs);
        block_on(runtime.shutdown()).unwrap();
    }
}
