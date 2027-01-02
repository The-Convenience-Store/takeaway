//! The signed-in Takeaway account and what its plan has left, as one app-wide value every
//! hosted surface reads.

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use desktop_runtime::ServiceError;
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
/// Today's pool for every free trial is spent. Paid plans never see it. Views offer on-device.
pub const TRIAL_PAUSED: &str =
    "Hosted is busy today. Your notes still work on this Mac. We'll be back tomorrow.";
/// Shown when the hosted service is briefly unavailable or busy.
pub const UNAVAILABLE: &str = "Takeaway is busy right now. Try again shortly.";
/// Shown when a request to sign-in got no answer.
pub(crate) const NO_SIGN_IN: &str = "Takeaway couldn't reach sign-in. Check your connection.";
/// Shown when a request to Takeaway's server got no answer.
const NO_SERVER: &str = "Takeaway couldn't reach its server. Check your connection.";
/// The verified hosted-audio data flow, shared by onboarding, recording status and Settings.
pub const HOSTED_AUDIO_COPY: &str = "Your audio goes to our servers and the speech and AI providers we use, and is deleted once it's transcribed.";

/// Turns the hosted API's `limit_reached` refusal, or its 503 pause, into a sentence a person
/// can act on.
pub fn limit_message(error: &str) -> Option<String> {
    if [PLAN_LIMIT, TRIAL_PAUSED, UNAVAILABLE].contains(&error) {
        return None;
    }
    if error.contains("trial_paused") {
        return Some(TRIAL_PAUSED.into());
    }
    // The two shared pools, all trials and the whole app, reopen at the next UTC midnight.
    // There is no per-person daily ceiling (contract v0.31), so no pause is ever this person's.
    let until = || {
        let midnight = (chrono::Utc::now().date_naive() + chrono::Days::new(1))
            .and_time(chrono::NaiveTime::MIN)
            .and_utc();
        let local = midnight.with_timezone(&chrono::Local);
        let whole_hour = chrono::Timelike::minute(&local) == 0;
        local
            .format(if whole_hour { "%-I %p" } else { "%-I:%M %p" })
            .to_string()
    };
    if error.contains("app_paused") {
        return Some(format!(
            "Takeaway is paused for everyone until {}. It isn't anything you did.",
            until()
        ));
    }
    if error.contains("503") && (error.contains("unavailable") || error.contains("busy")) {
        return Some(UNAVAILABLE.into());
    }
    // Unquoted: the batch path hands over the error's Debug form, where quotes are escaped.
    // Platform has no daily limits, so a stray daily_limit reads as the plan one.
    error.contains("limit_reached").then(|| PLAN_LIMIT.into())
}

/// A request to sign-in that got no answer.
pub(crate) fn no_sign_in(_: reqwest::Error) -> ServiceError {
    unreached(NO_SIGN_IN, routed())
}

/// A request to Takeaway's server that got no answer.
pub(crate) fn no_server(_: reqwest::Error) -> ServiceError {
    unreached(NO_SERVER, routed())
}

/// `Offline` only when this Mac has no network, whatever the request failed on.
fn unreached(message: &'static str, routed: bool) -> ServiceError {
    let kind = if routed {
        ServiceError::Failed
    } else {
        ServiceError::Offline
    };
    kind(message.into())
}

/// Whether this Mac has a route out. Connecting a UDP socket asks the routing table: nothing is
/// sent. shortcut: a VPN, or Wi-Fi with no internet behind it, reads as online; use a path monitor
/// if the app gains one.
pub(crate) fn routed() -> bool {
    // Documentation addresses (RFC 5737, RFC 3849): routed like any other, and nobody's.
    [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")]
        .iter()
        .any(|(local, remote)| {
            std::net::UdpSocket::bind(local)
                .and_then(|socket| socket.connect(remote))
                .is_ok()
        })
}

/// Opens checkout in the browser. The account refreshes on its own while payment finishes.
pub fn open_checkout(cx: &mut App) {
    open_checkout_then(cx, |_, _| {});
}

/// Opens checkout like [`open_checkout`], handing a failure to `on_error` for a page that shows it.
/// A canceled plan still running opens the billing portal instead, from every entry point.
pub fn open_checkout_then(cx: &mut App, on_error: impl FnOnce(String, &mut App) + 'static) {
    #[cfg(test)]
    CHECKOUT_ASKS.with(|asks| asks.set(asks.get() + 1));
    if let Some(account) = cx
        .try_global::<crate::application_services::PlatformAccount>()
        .cloned()
    {
        let checkout = !current(cx)
            .claims
            .is_some_and(|claims| claims.renews_in_portal(now()));
        let open = account.billing(checkout);
        set_plan_notice(None, cx);
        let executor = cx.background_executor().clone();
        track_opening(
            async move {
                open.await?;
                let watch = watch_checkout(account, executor.clone());
                executor
                    .spawn(async move {
                        watch.await;
                    })
                    .detach();
                Ok::<_, desktop_runtime::ServiceError>(())
            },
            cx,
            on_error,
        );
    }
}

// How often a page asked for checkout, before the guard against a second open.
#[cfg(test)]
thread_local! {
    pub(crate) static CHECKOUT_ASKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What the plan cards say after coming back from a billing page with the plan unchanged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PlanNotice {
    Updating,
    Unchanged,
}

struct Returned(Option<PlanNotice>);
impl gpui::Global for Returned {}

/// Nothing once the plan has changed.
pub fn plan_notice(cx: &App) -> Option<PlanNotice> {
    let account = cx.try_global::<crate::application_services::PlatformAccount>()?;
    let notice = cx.try_global::<Returned>()?.0;
    notice.filter(|_| account.awaiting_plan())
}

fn set_plan_notice(notice: Option<PlanNotice>, cx: &mut App) {
    cx.set_global(Returned(notice));
    cx.refresh_windows();
}

/// Only the first return from checkout says it's updating. Once "hasn't changed yet" shows,
/// later returns check quietly and keep the buttons; the portal is always quiet.
fn notice_on_return(shown: Option<PlanNotice>, checkout: bool) -> Option<PlanNotice> {
    checkout.then(|| shown.unwrap_or(PlanNotice::Updating))
}

/// The person asked, so it says it's updating again.
pub fn check_plan_again(cx: &mut App) {
    set_plan_notice(None, cx);
    watch_plan_on_return(cx);
}

/// Coming back from checkout or the billing portal with the plan unchanged watches it again:
/// the payment can reach the account after the person is already here.
pub fn watch_plan_on_return(cx: &mut App) {
    // Checkout is still opening, so nobody is back from it yet. A watch started here would be
    // replaced by the opening's own and never clear the message.
    if opening_plans(cx) {
        return;
    }
    let Some(account) = cx
        .try_global::<crate::application_services::PlatformAccount>()
        .filter(|account| account.awaiting_plan())
        .cloned()
    else {
        return;
    };
    let shown = cx.try_global::<Returned>().and_then(|returned| returned.0);
    let checkout = account
        .from_checkout
        .load(std::sync::atomic::Ordering::Relaxed);
    // The watch already running will answer.
    if checkout && shown == Some(PlanNotice::Updating) {
        return;
    }
    set_plan_notice(notice_on_return(shown, checkout), cx);
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        if watch_checkout(account.clone(), executor).await {
            let unchanged = checkout && account.awaiting_plan();
            cx.update(|cx| set_plan_notice(unchanged.then_some(PlanNotice::Unchanged), cx));
        }
    })
    .detach();
}

/// How often, and for how long, the plan is read again once a billing page opens, and on the
/// way back from it.
const PLAN_POLL: std::time::Duration = std::time::Duration::from_secs(3);
const PLAN_WATCH: std::time::Duration = std::time::Duration::from_secs(120);

async fn watch_checkout(
    account: crate::application_services::PlatformAccount,
    executor: gpui::BackgroundExecutor,
) -> bool {
    let plan = |account: &crate::application_services::PlatformAccount| {
        account
            .platform
            .account()
            .claims
            .map(|claims| (claims.plan, claims.status))
    };
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    // One watch at a time: the newest starts the two minutes again and the older one stops.
    static NEWEST: AtomicU64 = AtomicU64::new(0);
    let mine = NEWEST.fetch_add(1, Relaxed) + 1;
    let before = plan(&account);
    watch_plan(
        before,
        || {
            let timer = executor.timer(PLAN_POLL);
            async move {
                timer.await;
                NEWEST.load(Relaxed) == mine
            }
        },
        || {
            let refresh = account.refresh();
            let account = account.clone();
            async move { refresh.await.ok().map(|()| plan(&account)) }
        },
    )
    .await;
    NEWEST.load(Relaxed) == mine
}

/// Refreshes every [`PLAN_POLL`] until the plan differs from `before`, [`PLAN_WATCH`] ends or
/// `wait` says the watch is no longer wanted.
/// `refresh` yields the plan after a good refresh. With no plan `before`, the first good read
/// becomes it. Returns how many refreshes ran.
async fn watch_plan<
    P: PartialEq,
    W: std::future::Future<Output = bool>,
    R: std::future::Future<Output = Option<Option<P>>>,
>(
    mut before: Option<P>,
    mut wait: impl FnMut() -> W,
    mut refresh: impl FnMut() -> R,
) -> u32 {
    let polls = (PLAN_WATCH.as_secs() / PLAN_POLL.as_secs()) as u32;
    for poll in 1..=polls {
        if !wait().await {
            return poll - 1;
        }
        let Some(plan) = refresh().await else {
            continue;
        };
        if before.is_none() {
            before = plan;
        } else if plan != before {
            return poll;
        }
    }
    polls
}

/// Set by an upgrade click until the browser opens, the open fails, or it times out.
struct OpeningPlans(bool);

impl Global for OpeningPlans {}

/// Whether an upgrade click is still waiting for the browser.
pub fn opening_plans(cx: &App) -> bool {
    cx.try_global::<OpeningPlans>()
        .is_some_and(|opening| opening.0)
}

/// What an upgrade button says, "Opening plans…" while its click waits for the browser.
pub fn choose_plan_label(cx: &App) -> &'static str {
    if opening_plans(cx) {
        "Opening plans…"
    } else {
        "Choose a plan"
    }
}

const OPENING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Shows upgrade buttons opening until `open` finishes or times out.
pub fn track_opening<E: std::fmt::Display + Send + 'static>(
    open: impl std::future::Future<Output = Result<(), E>> + Send + 'static,
    cx: &mut App,
    on_error: impl FnOnce(String, &mut App) + 'static,
) {
    // A second click while the first is opening would open checkout twice.
    if opening_plans(cx) {
        return;
    }
    cx.set_global(OpeningPlans(true));
    cx.refresh_windows();
    let open = cx
        .background_executor()
        .spawn(async move { open.await.map_err(|error| error.to_string()) });
    let timeout = cx.background_executor().timer(OPENING_TIMEOUT);
    cx.spawn(async move |cx| {
        let mut late = None;
        let failed = match futures::future::select(open, timeout).await {
            futures::future::Either::Left((Err(error), _)) => {
                tracing::warn!(%error, "checkout did not open");
                Some(error)
            }
            futures::future::Either::Left((Ok(()), _)) => None,
            // The browser may still open; only the spinner gives up.
            futures::future::Either::Right((_, open)) => {
                late = Some(open);
                None
            }
        };
        cx.update(|cx| {
            cx.set_global(OpeningPlans(false));
            cx.refresh_windows();
            if let Some(error) = failed {
                on_error(error, cx);
            }
        });
        // A late checkout replaces the watch of a return made meanwhile, so its message goes too.
        if let Some(open) = late
            && open.await.is_ok()
        {
            cx.update(|cx| set_plan_notice(None, cx));
        }
    })
    .detach();
}

/// Opens the page that adds a work or school email, which grows a small trial. The plan is read
/// again when the person comes back.
pub fn grow_trial(cx: &App) {
    if let Some(account) = cx
        .try_global::<crate::application_services::PlatformAccount>()
        .cloned()
    {
        let open = account.grow_trial();
        cx.background_executor()
            .spawn(async move {
                if let Err(error) = open.await {
                    tracing::warn!(%error, "work email page did not open");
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
    /// Canceled with no period end reported, and still working.
    Canceled,
    /// Canceled and past its period end, or with none reported and no longer working. Platform
    /// keeps naming the old plan after a cancel, so this never reads as that plan being active.
    Ended,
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
    /// Set when the plan is a seat on a team's plan.
    pub team_id: Option<String>,
    /// Which trial the email earned. `None` on plans, trials that ran out and older services.
    pub tier: Option<TrialTier>,
}

/// The trial Platform sorted the email into: `full`, `small` (with `growUrl`) or `none` (with
/// `why`, `disposable` or `used`). Strings, so a new tier never breaks reading the plan.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct TrialTier {
    #[serde(default)]
    pub tier: String,
    #[serde(default, rename = "growUrl")]
    pub grow_url: Option<String>,
    #[serde(default)]
    pub why: Option<String>,
}

/// Why an account has no hosted trial.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoTrial {
    Disposable,
    Used,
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

    /// A five-hour trial a work or school email can grow.
    pub fn small_trial(&self) -> bool {
        self.tier.as_ref().is_some_and(|tier| tier.tier == "small")
    }

    /// Why Platform refused a hosted trial at start, if it did.
    pub fn no_trial(&self) -> Option<NoTrial> {
        let tier = self.tier.as_ref().filter(|tier| tier.tier == "none")?;
        Some(if tier.why.as_deref() == Some("disposable") {
            NoTrial::Disposable
        } else {
            NoTrial::Used
        })
    }

    /// The trial is over: its time or hours ran out. A small trial is over once its hours are,
    /// though its AI is left.
    pub fn trial_used_up(&self) -> bool {
        if self.trial() {
            return !self.has_any() || (self.small_trial() && !self.has(TRANSCRIPTION));
        }
        self.plan == NO_PLAN && self.trial_available == Some(false) && self.tier.is_none()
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

    /// A plan this person pays for, so the billing portal has a subscription to show. A team's
    /// billing lives on its team page.
    pub fn paid(&self) -> bool {
        self.plan != NO_PLAN
            && self.team_id.is_none()
            && matches!(self.status.as_str(), "active" | "past_due" | "canceled")
    }

    /// A canceled plan still running is renewed in the billing portal, since a fresh checkout
    /// would start a second subscription.
    pub fn renews_in_portal(&self, now: i64) -> bool {
        matches!(
            self.standing(now),
            Some(Standing::Ending(_) | Standing::Canceled)
        )
    }

    pub fn standing(&self, now: i64) -> Option<Standing> {
        match self.status.as_str() {
            "past_due" => Some(Standing::PastDue),
            "canceled" => Some(match self.period_end {
                Some(end) if end > now => Standing::Ending(end),
                None if self.has(TRANSCRIPTION) => Standing::Canceled,
                _ => Standing::Ended,
            }),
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
    /// A sign-in is kept on this device. Set even while `user` can't load because the server
    /// is out of reach; only signing out or a refused sign-in clears it.
    pub stored_sign_in: bool,
}

impl Global for Account {}

/// Set in staging and stable builds that sign in through the platform: the app needs an
/// account before it opens, whatever AI it uses.
pub struct Required;

impl Global for Required {}

/// The builds people download. A build from source, with no channel, runs signed out.
pub fn official(channel: Option<takeaway_desktop_identity::Channel>) -> bool {
    use takeaway_desktop_identity::Channel;
    matches!(channel, Some(Channel::Staging | Channel::Stable))
}

pub fn required(cx: &App) -> bool {
    cx.has_global::<Required>()
}

/// The app shows only the sign-in step: an official build with no sign-in kept. A kept sign-in
/// the server can't be reached to check still opens the app.
pub fn gated(cx: &App) -> bool {
    required(cx) && !current(cx).stored_sign_in
}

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

/// A real sign-out, which starts a new anonymous usage id. Launch begins with no user, and
/// resetting there would make every launch a new install.
fn signed_out(previous: Option<&Account>, next: &Account) -> bool {
    next.user.is_none() && previous.is_some_and(|previous| previous.user.is_some())
}

/// Replaces the app-wide account; views observing `Account` re-render.
pub fn set(account: Account, cx: &mut App) {
    let previous = cx.try_global::<Account>();
    if previous != Some(&account) {
        if account.user.is_some() {
            let claims = account.claims.clone().unwrap_or_default();
            crate::telemetry::set_plan(&claims.plan, claims.period_end.filter(|_| claims.trial()));
        } else if signed_out(previous, &account) {
            crate::telemetry::clear_plan();
        }
        cx.set_global(account);
    }
}

/// How often a plan on screen is read again, so a change made elsewhere (the billing portal,
/// another Mac) shows without a click.
pub const PLAN_ON_SCREEN_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Every `PLAN_ON_SCREEN_EVERY`, re-reads the plan if `shown` says Billing or the plan card is on
/// screen; otherwise reads nothing. Runs until the task is dropped (the window loses focus).
/// shortcut: polls; listen for Platform's planChanged instead once the app has a push channel.
pub fn poll_plan_while_shown(
    cx: &mut App,
    shown: impl Fn(&mut App) -> bool + 'static,
    reread: impl Fn(&mut App) + 'static,
) -> gpui::Task<()> {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(PLAN_ON_SCREEN_EVERY).await;
            cx.update(|cx| {
                if shown(cx) {
                    reread(cx);
                }
            });
        }
    })
}

#[cfg(test)]
mod tests {
    #[gpui::test]
    fn a_plan_on_screen_is_read_every_30_s_and_not_once_it_is_gone(cx: &mut gpui::TestAppContext) {
        use std::{cell::Cell, rc::Rc};
        let shown = Rc::new(Cell::new(true));
        let reads = Rc::new(Cell::new(0));
        let task = cx.update(|cx| {
            let (shown, reads) = (shown.clone(), reads.clone());
            super::poll_plan_while_shown(
                cx,
                move |_| shown.get(),
                move |_| reads.set(reads.get() + 1),
            )
        });
        let every = super::PLAN_ON_SCREEN_EVERY;
        cx.executor().advance_clock(every / 2);
        assert_eq!(reads.get(), 0, "nothing before the first 30 s");
        cx.executor().advance_clock(every / 2);
        assert_eq!(reads.get(), 1, "a change made elsewhere shows within 30 s");
        cx.executor().advance_clock(every * 2);
        assert_eq!(reads.get(), 3);
        // Billing closed and no card: nothing is read.
        shown.set(false);
        cx.executor().advance_clock(every * 10);
        assert_eq!(reads.get(), 3, "no polling once the plan is off screen");
        // Billing opened again in the same focused window: reads resume.
        shown.set(true);
        cx.executor().advance_clock(every);
        assert_eq!(reads.get(), 4);
        // The window loses focus and the task goes: nothing more.
        drop(task);
        cx.executor().advance_clock(every * 10);
        assert_eq!(reads.get(), 4);
    }

    #[test]
    fn the_checkout_watch_stops_once_the_plan_changes_or_time_runs_out() {
        use futures::{executor::block_on, future::ready};
        let watch = |changes_at: u32| {
            let mut refreshes = 0;
            block_on(super::watch_plan(
                Some("none"),
                || ready(true),
                || {
                    refreshes += 1;
                    // A failed refresh in the middle keeps watching.
                    ready(match refreshes {
                        2 => None,
                        n if n >= changes_at => Some(Some("light")),
                        _ => Some(Some("none")),
                    })
                },
            ))
        };
        assert_eq!(watch(3), 3);
        // 3 s apart for 2 minutes, then it stops.
        assert_eq!(watch(u32::MAX), 40);
    }

    #[test]
    fn a_watch_that_a_newer_one_replaced_reads_nothing_more() {
        use futures::{executor::block_on, future::ready};
        let (mut waits, mut refreshes) = (0, 0);
        let polls = block_on(super::watch_plan(
            Some("none"),
            || {
                waits += 1;
                ready(waits < 3)
            },
            || {
                refreshes += 1;
                ready(Some(Some("none")))
            },
        ));
        assert_eq!((polls, refreshes), (2, 2));
    }

    #[test]
    fn only_the_first_return_from_checkout_says_it_is_updating() {
        use super::{PlanNotice::*, notice_on_return};
        assert_eq!(notice_on_return(None, true), Some(Updating));
        assert_eq!(notice_on_return(Some(Unchanged), true), Some(Unchanged));
        assert_eq!(notice_on_return(Some(Unchanged), false), None);
    }

    #[test]
    fn with_no_plan_at_checkout_the_first_read_is_the_baseline() {
        use futures::{executor::block_on, future::ready};
        let mut refreshes = 0;
        let polls = block_on(super::watch_plan(
            None,
            || ready(true),
            || {
                refreshes += 1;
                ready(Some(Some(if refreshes >= 4 { "light" } else { "trial" })))
            },
        ));
        assert_eq!(polls, 4);
    }

    #[test]
    fn a_limit_refusal_reads_as_a_sentence() {
        use super::{PLAN_LIMIT, limit_message};
        let body = r#"unexpected response status 402 Payment Required: {"error":"limit_reached","reason":"limit","plan":"light"}"#;
        assert_eq!(limit_message(body).as_deref(), Some(PLAN_LIMIT));
        // No plan has a daily limit, so a stray one never says "today" or "daily".
        let daily = limit_message(&body.replace("\"limit\",", "\"daily_limit\",")).unwrap();
        assert_eq!(daily, PLAN_LIMIT);
        assert!(!daily.contains("today") && !daily.contains("daily"));
        assert_eq!(limit_message("timed out"), None);
        assert_eq!(limit_message(PLAN_LIMIT), None);
        assert_eq!(
            limit_message(&format!("{body:?}")).as_deref(),
            Some(PLAN_LIMIT)
        );
        let chat = r#"Provider returned HTTP 402. {"error":"limit_reached","reason":"no_plan"}"#;
        assert_eq!(limit_message(chat).as_deref(), Some(PLAN_LIMIT));
    }

    #[test]
    fn a_hosted_pause_or_outage_reads_as_a_sentence() {
        use super::{TRIAL_PAUSED, UNAVAILABLE, limit_message};
        // Contract v0.31 has no per-person daily pause, so its old wording gets no sentence.
        assert_eq!(
            limit_message(
                r#"UnexpectedStatus { status: 503, body: "hosted transcription is paused until tomorrow, or use your own key" }"#
            ),
            None
        );
        let everyone = r#"Provider returned HTTP 503. {"error":"app_paused","resetsAt":"2026-12-14T00:00:00.000Z"}"#;
        let shown = limit_message(everyone).unwrap();
        assert!(
            shown.starts_with("Takeaway is paused for everyone until "),
            "{shown}"
        );
        assert!(shown.ends_with(". It isn't anything you did."), "{shown}");
        assert_eq!(
            limit_message(&format!(
                "UnexpectedStatus {{ status: 503, body: {:?} }}",
                everyone
            )),
            Some(shown)
        );
        let trials = r#"Provider returned HTTP 503. {"error":"trial_paused","resetsAt":"2026-12-14T00:00:00.000Z"}"#;
        assert_eq!(limit_message(trials).as_deref(), Some(TRIAL_PAUSED));
        assert_eq!(
            limit_message(&format!(
                "UnexpectedStatus {{ status: 503, body: {:?} }}",
                trials
            ))
            .as_deref(),
            Some(TRIAL_PAUSED)
        );
        assert_eq!(limit_message(TRIAL_PAUSED), None);
        assert!(!TRIAL_PAUSED.contains(':') && !TRIAL_PAUSED.contains('$'));
        let down =
            r#"UnexpectedStatus { status: 503, body: "transcription is unavailable, try again" }"#;
        assert_eq!(limit_message(down).as_deref(), Some(UNAVAILABLE));
        assert_eq!(
            limit_message(
                "unexpected response status 503 Service Unavailable: the model is busy, try again shortly"
            )
            .as_deref(),
            Some(UNAVAILABLE)
        );
    }

    use super::*;

    #[test]
    fn only_a_real_sign_out_starts_a_new_usage_id() {
        let signed_in = Account {
            user: Some(User {
                id: "u".into(),
                email: None,
                created_at: None,
            }),
            ..Default::default()
        };
        let signed_out_now = Account::default();
        assert!(
            !signed_out(None, &signed_out_now),
            "launch starts with no user"
        );
        assert!(!signed_out(Some(&signed_out_now), &signed_out_now));
        assert!(
            !signed_out(Some(&signed_out_now), &signed_in),
            "signing in keeps the id"
        );
        assert!(signed_out(Some(&signed_in), &signed_out_now));
    }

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

    #[gpui::test]
    fn the_plans_spinner_clears_when_the_browser_opens_fails_or_stalls(
        cx: &mut gpui::TestAppContext,
    ) {
        let opening = |cx: &mut gpui::TestAppContext| cx.update(|cx| opening_plans(cx));
        for result in [Ok(()), Err("offline")] {
            let reported = std::rc::Rc::new(std::cell::RefCell::new(None));
            let report = reported.clone();
            cx.update(|cx| {
                track_opening(async move { result }, cx, move |error, _| {
                    *report.borrow_mut() = Some(error)
                })
            });
            assert!(opening(cx));
            cx.run_until_parked();
            assert!(!opening(cx));
            // Billing shows the failure instead of quietly going back to Choose a plan.
            assert_eq!(reported.borrow().as_deref(), result.err());
        }
        cx.update(|cx| {
            track_opening(
                futures::future::pending::<Result<(), &str>>(),
                cx,
                |_, _| panic!("a stalled open is not a failure"),
            )
        });
        cx.run_until_parked();
        assert!(opening(cx));
        cx.executor().advance_clock(OPENING_TIMEOUT);
        cx.run_until_parked();
        assert!(!opening(cx));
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
    fn the_trial_tier_says_small_refused_or_used_up() {
        let tier = |tier: &str, why: Option<&str>| TrialTier {
            tier: tier.into(),
            grow_url: None,
            why: why.map(Into::into),
        };
        let trialing = |tier: Option<TrialTier>, hours: f64, ai: f64| Claims {
            plan: "trial".into(),
            status: "trialing".into(),
            remaining: [(TRANSCRIPTION.to_owned(), hours), (LANGUAGE.to_owned(), ai)].into(),
            tier,
            ..Claims::default()
        };
        let small = trialing(Some(tier("small", None)), 600., 1000.);
        assert!(small.small_trial() && !small.trial_used_up());
        // A small trial's hours are gone though its AI is left.
        assert!(trialing(Some(tier("small", None)), 0., 1000.).trial_used_up());
        assert!(!trialing(Some(tier("full", None)), 0., 1000.).trial_used_up());
        assert!(trialing(None, 0., 0.).trial_used_up());
        let refused = |why| Claims {
            plan: NO_PLAN.into(),
            status: "none".into(),
            trial_available: Some(false),
            tier: Some(tier("none", why)),
            ..Claims::default()
        };
        assert_eq!(
            refused(Some("disposable")).no_trial(),
            Some(NoTrial::Disposable)
        );
        assert_eq!(refused(Some("used")).no_trial(), Some(NoTrial::Used));
        assert!(!refused(Some("used")).trial_used_up());
        // Ran out: Platform drops the tier.
        let ran_out = Claims {
            tier: None,
            ..refused(None)
        };
        assert!(ran_out.trial_used_up() && ran_out.no_trial().is_none());
        assert!(!Claims::stocked().trial_used_up());
    }

    #[test]
    fn only_past_due_and_canceled_plans_get_a_status_line() {
        let status = |status: &str| Claims {
            status: status.into(),
            period_end: Some(NOW),
            ..Claims::default()
        };
        assert_eq!(status("past_due").standing(NOW), Some(Standing::PastDue));
        assert_eq!(
            status("canceled").standing(NOW - 1),
            Some(Standing::Ending(NOW))
        );
        // Past its period end, or with none and its features gone, a canceled plan has ended.
        assert_eq!(status("canceled").standing(NOW), Some(Standing::Ended));
        let no_end = Claims {
            period_end: None,
            ..status("canceled")
        };
        assert_eq!(no_end.standing(NOW), Some(Standing::Ended));
        // With no end reported but still transcribing, it's only canceled.
        let still_on = Claims {
            remaining: [(super::TRANSCRIPTION.to_owned(), 3_600.)].into(),
            ..no_end
        };
        assert_eq!(still_on.standing(NOW), Some(Standing::Canceled));
        for quiet in ["active", "trialing", "none"] {
            assert_eq!(status(quiet).standing(NOW), None);
        }
    }

    #[test]
    fn only_a_plan_paid_for_alone_has_a_billing_portal() {
        let plan = |plan: &str, status: &str, team_id: Option<&str>| Claims {
            plan: plan.into(),
            status: status.into(),
            team_id: team_id.map(Into::into),
            ..Claims::default()
        };
        assert!(plan("light", "active", None).paid());
        assert!(plan("medium", "past_due", None).paid());
        assert!(!plan("trial", "trialing", None).paid());
        assert!(!plan(NO_PLAN, "none", None).paid());
        assert!(!plan("teams", "active", Some("team-1")).paid());
    }

    #[test]
    fn only_downloaded_builds_need_an_account() {
        use takeaway_desktop_identity::Channel;
        assert!(official(Some(Channel::Staging)) && official(Some(Channel::Stable)));
        assert!(!official(Some(Channel::Dev)) && !official(Some(Channel::Nightly)));
        assert!(!official(None));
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
            stored_sign_in: true,
        };
        assert!(account.has(LANGUAGE) && account.has_any());
        account.user = None;
        assert!(!account.has(LANGUAGE) && !account.has_any());
        assert!(!Account::default().has_any());
    }

    #[test]
    fn a_request_is_offline_only_when_the_mac_has_no_route() {
        assert!(matches!(
            unreached(NO_SERVER, false),
            ServiceError::Offline(_)
        ));
        assert!(matches!(
            unreached(NO_SERVER, true),
            ServiceError::Failed(_)
        ));
    }
}
