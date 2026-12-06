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

    pub fn paused(&self) -> bool {
        self.status == "paused"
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
