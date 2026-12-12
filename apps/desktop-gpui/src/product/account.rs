//! The signed-in Takeaway account and what its plan has left, as one app-wide value every
//! hosted surface reads.

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::{App, Global};

/// The allowance key for hosted transcription time.
pub const TRANSCRIPTION: &str = "transcribe_seconds";
/// The allowance key for hosted summaries and chat.
pub const LANGUAGE: &str = "ai_tokens";
/// The subscription status the account service reports during a trial.
const TRIALING: &str = "trialing";
/// The plan the account service reports for an account without one.
pub const NO_PLAN: &str = "none";

/// Shown when the plan's hours or AI use ran out. Views offer "Choose a plan" next to it.
pub const PLAN_LIMIT: &str =
    "You've used everything your plan includes. Choose a plan to keep going.";
/// Shown when a plan with a daily cap used today's share.
pub const DAILY_LIMIT: &str = "You've used today's hours. They come back tomorrow.";
/// The daily cap on notes and Ask anything, which every plan has.
pub const DAILY_AI_LIMIT: &str =
    "You've reached today's limit for notes and questions. It resets tomorrow.";

/// Shown when the account service pauses hosted transcription for the rest of the day.
pub const PAUSED: &str = "Hosted transcription is paused for today. It's back tomorrow.";
/// Shown when the hosted service is briefly unavailable or busy.
pub const UNAVAILABLE: &str = "Takeaway is busy right now. Try again shortly.";

/// Turns the hosted API's `limit_reached` refusal, or its 503 pause, into a sentence a person
/// can act on.
pub fn limit_message(error: &str) -> Option<&'static str> {
    if [PLAN_LIMIT, DAILY_LIMIT, DAILY_AI_LIMIT, PAUSED, UNAVAILABLE].contains(&error) {
        return None;
    }
    if error.contains("paused until tomorrow") {
        return Some(PAUSED);
    }
    if error.contains("503") && (error.contains("unavailable") || error.contains("busy")) {
        return Some(UNAVAILABLE);
    }
    // Unquoted: the batch path hands over the error's Debug form, where quotes are escaped.
    error.contains("limit_reached").then(|| {
        if error.contains("daily_limit") && error.contains("ai_tokens") {
            DAILY_AI_LIMIT
        } else if error.contains("daily_limit") {
            DAILY_LIMIT
        } else {
            PLAN_LIMIT
        }
    })
}

/// Opens checkout in the browser. The account refreshes on its own while payment finishes.
pub fn open_checkout(cx: &App) {
    if let Some(account) = cx
        .try_global::<crate::application_services::PlatformAccount>()
        .cloned()
    {
        let open = account.billing(true);
        cx.background_executor()
            .spawn(async move {
                if let Err(error) = open.await {
                    tracing::warn!(%error, "checkout did not open");
                }
            })
            .detach();
    }
}

/// What an account without a plan is offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    Trial,
    Checkout,
}

/// The status line a plan in trouble shows, next to the plan name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// The card was declined. The plan keeps working while it retries.
    PastDue,
    /// Canceled: it works until this time, the period end.
    Ending(i64),
}

/// The plan as the account service reports it. The name is for display only: what the
/// account can use is whatever `remaining` still holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Claims {
    pub plan: String,
    /// The subscription status, as reported.
    pub status: String,
    /// The period's allowance by key, and what is left of it.
    pub limits: std::collections::BTreeMap<String, f64>,
    pub remaining: std::collections::BTreeMap<String, f64>,
    pub period_end: Option<i64>,
    /// Whether the service would start a trial. `None` when an older service doesn't say.
    pub trial_available: Option<bool>,
}

impl Claims {
    /// Whether anything is left of one allowance.
    pub fn has(&self, capability: &str) -> bool {
        self.remaining
            .get(capability)
            .is_some_and(|left| *left > 0.)
    }

    /// Whether anything is left of any allowance.
    pub fn has_any(&self) -> bool {
        self.remaining.values().any(|left| *left > 0.)
    }

    pub fn trial(&self) -> bool {
        self.status == TRIALING
    }

    /// Whole days left of a running trial, rounded up.
    pub fn trial_days_left(&self, now: i64) -> Option<i64> {
        let left = self.period_end.filter(|_| self.trial())? - now;
        (left > 0).then_some((left + 86_399) / 86_400)
    }

    /// The trial while the service says it's there, checkout once it says it's used.
    pub fn offer(&self) -> Option<Offer> {
        if self.plan != NO_PLAN {
            return None;
        }
        self.trial_available.map(|available| {
            if available {
                Offer::Trial
            } else {
                Offer::Checkout
            }
        })
    }

    pub fn standing(&self) -> Option<Standing> {
        match self.status.as_str() {
            "past_due" => Some(Standing::PastDue),
            "canceled" => self.period_end.map(Standing::Ending),
            _ => None,
        }
    }

    /// An active plan with something left of every allowance.
    #[cfg(test)]
    pub fn stocked() -> Self {
        Self {
            status: "active".into(),
            remaining: [
                (TRANSCRIPTION.to_owned(), 3600.),
                (LANGUAGE.to_owned(), 1000.),
            ]
            .into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub id: Arc<str>,
    pub email: Option<Arc<str>>,
    pub created_at: Option<Arc<str>>,
}

/// The account as the app last saw it. `claims` is `None` while the plan is loading.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Account {
    pub user: Option<User>,
    pub claims: Option<Claims>,
}

impl Global for Account {}

impl Account {
    pub fn signed_in(&self) -> bool {
        self.user.is_some()
    }

    /// Whether the signed-in account has anything left of `capability`.
    pub fn has(&self, capability: &str) -> bool {
        self.signed_in()
            && self
                .claims
                .as_ref()
                .is_some_and(|claims| claims.has(capability))
    }

    /// Whether the signed-in account has any hosted allowance left.
    pub fn has_any(&self) -> bool {
        self.signed_in() && self.claims.as_ref().is_some_and(Claims::has_any)
    }
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}

pub fn current(cx: &App) -> Account {
    cx.try_global::<Account>().cloned().unwrap_or_default()
}

/// Whether the account can use the hosted service for `capability` right now.
pub fn has(capability: &str, cx: &App) -> bool {
    cx.try_global::<Account>()
        .is_some_and(|account| account.has(capability))
}

/// Whether the account can use any part of the hosted service right now.
pub fn has_any(cx: &App) -> bool {
    cx.try_global::<Account>().is_some_and(Account::has_any)
}

/// Replaces the app-wide account; views observing `Account` re-render.
pub fn set(account: Account, cx: &mut App) {
    if cx.try_global::<Account>() != Some(&account) {
        if let Some(user) = &account.user {
            let claims = account.claims.clone().unwrap_or_default();
            crate::telemetry::identify(
                &user.id,
                &claims.plan,
                claims.period_end.filter(|_| claims.trial()),
                user.created_at.as_deref(),
            );
        } else {
            crate::telemetry::clear_identity();
        }
        cx.set_global(account);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_limit_refusal_reads_as_a_sentence() {
        use super::{DAILY_AI_LIMIT, DAILY_LIMIT, PLAN_LIMIT, limit_message};
        let body = r#"unexpected response status 402 Payment Required: {"error":"limit_reached","reason":"limit","plan":"light"}"#;
        assert_eq!(limit_message(body), Some(PLAN_LIMIT));
        assert_eq!(
            limit_message(&body.replace("\"limit\",", "\"daily_limit\",")),
            Some(DAILY_LIMIT)
        );
        assert_eq!(
            limit_message(&body.replace("\"limit\",", "\"daily_limit\",\"ranOut\":\"ai_tokens\",")),
            Some(DAILY_AI_LIMIT)
        );
        assert_eq!(limit_message("timed out"), None);
        assert_eq!(limit_message(PLAN_LIMIT), None);
        assert_eq!(limit_message(&format!("{body:?}")), Some(PLAN_LIMIT));
    }

    #[test]
    fn a_hosted_pause_or_outage_reads_as_a_sentence() {
        use super::{PAUSED, UNAVAILABLE, limit_message};
        let paused = r#"UnexpectedStatus { status: 503, body: "hosted transcription is paused until tomorrow, or use your own key" }"#;
        assert_eq!(limit_message(paused), Some(PAUSED));
        let down =
            r#"UnexpectedStatus { status: 503, body: "transcription is unavailable, try again" }"#;
        assert_eq!(limit_message(down), Some(UNAVAILABLE));
        assert_eq!(
            limit_message(
                "unexpected response status 503 Service Unavailable: the model is busy, try again shortly"
            ),
            Some(UNAVAILABLE)
        );
        assert_eq!(limit_message(PAUSED), None);
    }

    use super::*;

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    fn left(key: &str, amount: f64) -> Claims {
        Claims {
            remaining: [(key.to_owned(), amount)].into(),
            ..Claims::default()
        }
    }

    #[test]
    fn access_follows_what_is_left_of_each_allowance() {
        let claims = left(TRANSCRIPTION, 60.);
        assert!(claims.has(TRANSCRIPTION) && claims.has_any());
        assert!(!claims.has(LANGUAGE));
        let spent = left(TRANSCRIPTION, 0.);
        assert!(!spent.has(TRANSCRIPTION) && !spent.has_any());
    }

    #[test]
    fn a_trial_counts_whole_days_until_the_period_ends() {
        let trial = |end: i64| Claims {
            status: "trialing".into(),
            period_end: Some(end),
            ..Claims::default()
        };
        assert_eq!(trial(NOW + 5 * DAY - 60).trial_days_left(NOW), Some(5));
        assert_eq!(trial(NOW - 1).trial_days_left(NOW), None);
        let active = Claims {
            status: "active".into(),
            period_end: Some(NOW + DAY),
            ..Claims::default()
        };
        assert_eq!(active.trial_days_left(NOW), None);
    }

    #[test]
    fn the_trial_is_offered_only_while_the_service_says_so() {
        let none = |trial_available| Claims {
            plan: NO_PLAN.into(),
            status: "none".into(),
            trial_available,
            ..Claims::default()
        };
        assert_eq!(none(Some(true)).offer(), Some(Offer::Trial));
        assert_eq!(none(Some(false)).offer(), Some(Offer::Checkout));
        assert_eq!(none(None).offer(), None);
        let on_a_plan = Claims {
            plan: "trial".into(),
            trial_available: Some(true),
            ..Claims::default()
        };
        assert_eq!(on_a_plan.offer(), None);
    }

    #[test]
    fn only_past_due_and_canceled_plans_get_a_status_line() {
        let status = |status: &str| Claims {
            status: status.into(),
            period_end: Some(NOW),
            ..Claims::default()
        };
        assert_eq!(status("past_due").standing(), Some(Standing::PastDue));
        assert_eq!(status("canceled").standing(), Some(Standing::Ending(NOW)));
        for quiet in ["active", "trialing", "none"] {
            assert_eq!(status(quiet).standing(), None);
        }
    }

    #[test]
    fn signed_out_or_loading_accounts_have_no_hosted_access() {
        let mut account = Account {
            user: Some(User {
                id: "u".into(),
                email: None,
                created_at: None,
            }),
            claims: Some(left(LANGUAGE, 1.)),
        };
        assert!(account.has(LANGUAGE) && account.has_any());
        account.user = None;
        assert!(!account.has(LANGUAGE) && !account.has_any());
        assert!(!Account::default().has_any());
    }
}
