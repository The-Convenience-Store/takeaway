//! Transcribes recordings whose audio still waits while the app runs: on a backoff timer, and
//! straight away after sign-in, a plan refresh or a recording that ends.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use desktop_runtime::{RuntimeHandle, SessionId};
use futures::{StreamExt, channel::mpsc, future::Either};
use gpui::{App, Global};

use desktop_runtime::TranscriptionErrorKind;

use crate::meeting::{
    MeetingServices,
    config::ProviderServices,
    recovery::{self, Backoff},
};

/// Notes whose recording waits to be transcribed, whether signing in would let it go on, and
/// whether the last try could not reach the network.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Waiting {
    pub sessions: HashSet<SessionId>,
    /// Notes that failed `MAX_TRIES` times in a row, or for good, with the last error, left
    /// alone until the person retries.
    pub gave_up: HashMap<SessionId, Arc<str>>,
    /// Of those, the notes the service refused for good as sent (the free re-run limit): only a
    /// real, paid Retranscribe gets past it, never a plain retry.
    pub paid_only: HashSet<SessionId>,
    pub sign_in: bool,
    pub offline: bool,
    /// The last pass failed, and whether that was for want of hours.
    pub(super) failing: bool,
    pub(super) out_of_hours: bool,
}

impl Global for Waiting {}

impl Waiting {
    /// `routed` is whether this Mac has a route out: with one, a server that didn't answer is a
    /// failure like any other, not the person's network.
    pub(crate) fn after(
        sessions: HashSet<SessionId>,
        error: Option<&desktop_runtime::ServiceError>,
        routed: bool,
    ) -> Self {
        Self {
            sessions,
            gave_up: HashMap::new(),
            paid_only: HashSet::new(),
            sign_in: error.is_some_and(needs_sign_in),
            offline: !routed && error.is_some_and(offline),
            failing: error.is_some(),
            out_of_hours: error.is_some_and(recovery::is_out_of_hours),
        }
    }

    /// The error a note that ran out of tries stopped on, for the transcript pane to show.
    pub(crate) fn gave_up_on(&self, session: &SessionId) -> Option<Arc<str>> {
        self.gave_up.get(session).cloned()
    }

    /// Hands a note its tries back, ahead of the pass the kick starts.
    fn retry(&mut self, session: &SessionId) -> bool {
        self.gave_up.remove(session).is_some()
    }

    /// Something holds `session`'s words back: the waiting line says what.
    pub(crate) fn blocked(session: &SessionId, cx: &App) -> bool {
        let held = Self::of(session, cx)
            .is_some_and(|waiting| waiting.sign_in || waiting.offline || waiting.failing);
        held || gave_up(session, cx).is_some()
    }

    /// Whether `session` waits for the network or for sign-in, when no plan can be read.
    pub(crate) fn offline_or_signed_out(session: &SessionId, cx: &App) -> bool {
        Self::of(session, cx).is_some_and(|waiting| waiting.sign_in || waiting.offline)
    }

    /// `Some` while `session` waits to be transcribed.
    pub(crate) fn of<'a>(session: &SessionId, cx: &'a App) -> Option<&'a Self> {
        cx.try_global::<Self>()
            .filter(|waiting| waiting.sessions.contains(session))
    }

    /// What a waiting note says about why.
    pub(crate) fn note(&self) -> &'static str {
        if self.sign_in {
            "Waiting to transcribe. Sign in to start."
        } else if self.offline {
            "Waiting to transcribe. You're offline, so it starts when you're back online."
        } else {
            "Waiting to transcribe"
        }
    }
}

/// Whether signing in would let the recording go on: the service said so, or the app knew first.
fn needs_sign_in(error: &desktop_runtime::ServiceError) -> bool {
    // The account's typed answer, never the words of some other error.
    matches!(error, desktop_runtime::ServiceError::SignedOut(_))
        || error.transcription_kind() == Some(TranscriptionErrorKind::SignedOut)
}

/// Whether a failed pass could not reach the network at all. A transcription failure and the
/// account say so by type; anything else by its transport's words.
fn offline(error: &desktop_runtime::ServiceError) -> bool {
    match error.transcription_kind() {
        Some(kind) => kind == TranscriptionErrorKind::Offline,
        None => {
            matches!(error, desktop_runtime::ServiceError::Offline(_))
                || offline_text(&error.to_string())
        }
    }
}

fn offline_text(error: &str) -> bool {
    const MARKERS: &[&str] = &[
        "error sending request",
        "dns error",
        "failed to lookup address",
        "connection refused",
        "network is unreachable",
        "not connected to the internet",
    ];
    let error = error.to_lowercase();
    MARKERS.iter().any(|marker| error.contains(marker))
}

/// Failed passes in a row before a note's error is shown and it stops being retried on its own.
/// Five spans about 2.5 minutes of backoff (5 s doubling), past a passing outage, while a note
/// that fails for good stops costing an upload every 10 minutes.
const MAX_TRIES: u32 = 5;

/// Offline passes fail before any audio is read, so polling this often is cheap and clears the
/// offline note soon after the network returns. shortcut: polls instead of a reachability signal;
/// listen to one if the app ever gains it.
const OFFLINE_POLL: std::time::Duration = std::time::Duration::from_secs(10);

/// The longest wait while the service answers busy, so a note resumes soon after it recovers.
const BUSY_POLL: std::time::Duration = std::time::Duration::from_secs(60);

/// The wait before the next pass: the backoff's, but never longer than a poll while offline
/// (waking from sleep kicks it sooner) or busy.
pub(crate) fn next_wait(
    backoff: &mut Backoff,
    error: Option<&desktop_runtime::ServiceError>,
) -> std::time::Duration {
    let wait = backoff.after(error);
    if error.is_some_and(offline) {
        wait.min(OFFLINE_POLL)
    } else if error.is_some_and(recovery::is_busy) {
        wait.min(BUSY_POLL)
    } else {
        wait
    }
}

/// A note's run of failed passes: how many, and the last error.
#[derive(Default)]
struct Failing {
    tries: u32,
    error: Arc<str>,
    /// Refused as sent (bad_request): a plain retry gets the same answer.
    paid_only: bool,
}

/// Each waiting note's failed passes in a row. Offline passes don't count: nothing was sent.
/// Nor do refusals that pass by themselves or wait on the person (`recovery::is_refusal`): busy,
/// signed out, out of hours or paused. Those notes keep waiting, however long it takes. A refused
/// own key is the exception.
#[derive(Default)]
pub(crate) struct Tries(HashMap<SessionId, Failing>);

impl Tries {
    /// A note that got further starts over: its tries, and the hour a busy service is given.
    pub(crate) fn progressed(&mut self, sessions: &HashSet<SessionId>) {
        self.0.retain(|session, _| !sessions.contains(session));
    }

    pub(crate) fn record(&mut self, reports: &[recovery::InterruptedCapture]) {
        for report in reports {
            match &report.result {
                Ok(()) => {
                    self.0.remove(&report.session);
                }
                // Busy (the app or its Keychain not ready yet) sent nothing: not a failed try.
                // A refused own key is the one refusal that counts: saving a new one kicks.
                Err(error)
                    if !offline(error)
                        && (!recovery::is_refusal(error)
                            || error.transcription_kind()
                                == Some(TranscriptionErrorKind::KeyRefused))
                        && !matches!(error, desktop_runtime::ServiceError::Busy) =>
                {
                    let failing = self.0.entry(report.session.clone()).or_default();
                    failing.error = crate::meeting::upload::message(error).into();
                    // Only the re-run limit: any other refusal never starts a billed run.
                    failing.paid_only =
                        error.transcription_kind() == Some(TranscriptionErrorKind::RerunLimit);
                    match error.transcription_kind() {
                        // A format, length or request the service refuses won't change by trying
                        // again, so the note says why on the first pass.
                        Some(
                            TranscriptionErrorKind::RejectedFormat
                            | TranscriptionErrorKind::TooLong
                            | TranscriptionErrorKind::BadRequest
                            | TranscriptionErrorKind::RerunLimit,
                        ) => failing.tries = MAX_TRIES,
                        _ => failing.tries += 1,
                    }
                }
                Err(_) => {}
            }
        }
    }

    /// The notes whose last refusal only a paid Retranscribe gets past.
    fn paid_only(&self) -> HashSet<SessionId> {
        self.0
            .iter()
            .filter(|(_, failing)| failing.paid_only)
            .map(|(session, _)| session.clone())
            .collect()
    }

    /// The notes that ran out of tries, with their last error.
    pub(crate) fn gave_up(&self) -> HashMap<SessionId, Arc<str>> {
        self.0
            .iter()
            .filter(|(_, failing)| failing.tries >= MAX_TRIES)
            .map(|(session, failing)| (session.clone(), failing.error.clone()))
            .collect()
    }
}

/// Notes whose paid Retranscribe the person started. The retry loop leaves them to that run:
/// never a free retry racing it (which the Worker refuses, showing the old limit again), and the
/// note shows the run's own outcome. A note leaves once its recording no longer waits.
#[derive(Clone, Default)]
pub(crate) struct PaidRuns(pub HashSet<SessionId>);

impl Global for PaidRuns {}

/// A paid run that won't carry on (stopped, or never started): the note goes back to the retry
/// loop, which shows its limit and lets Retranscribe ask again, instead of a blank note.
pub(crate) fn end_paid_run(session: &SessionId, cx: &mut App) {
    if let Some(mut runs) = cx.try_global::<PaidRuns>().cloned()
        && runs.0.remove(session)
    {
        cx.set_global(runs);
        cx.refresh_windows();
    }
}

/// Whether the person already started a paid Retranscribe for this note.
pub(crate) fn paid_run(session: &SessionId, cx: &App) -> bool {
    cx.try_global::<PaidRuns>()
        .is_some_and(|runs| runs.0.contains(session))
}

impl PaidRuns {
    /// Keeps only the runs whose recording still waits; one that no longer does is done with.
    fn keep_waiting(&mut self, waiting: &HashSet<SessionId>) {
        self.0.retain(|session| waiting.contains(session));
    }
}

impl Tries {
    /// Forgets notes a paid run now owns, so a pass rebuilds no limit error for them.
    fn leave_to(&mut self, paid: &HashSet<SessionId>) {
        self.0.retain(|session, _| !paid.contains(session));
    }
}

type Standing = Option<(Option<Arc<str>>, Option<(String, String)>, bool)>;

/// The account is published on every reload, changed or not: only a new sign-in, plan or
/// refilled allowance is worth another try.
pub(super) fn standing_changed(
    last: &mut Standing,
    account: &crate::product::account::Account,
) -> bool {
    let standing = account.signed_in().then(|| {
        (
            account.user.as_ref().map(|user| user.id.clone()),
            account
                .claims
                .as_ref()
                .map(|claims| (claims.plan.clone(), claims.status.clone())),
            account.has(crate::product::account::TRANSCRIPTION),
        )
    });
    let changed = standing.is_some() && standing != *last;
    *last = standing;
    changed
}

struct Retry(mpsc::UnboundedSender<()>);

impl Global for Retry {}

/// A fresh retry kick channel for tests that press a visible Retry through the UI.
/// A recording queued behind Stop can start before Idle is ever seen.
pub(super) fn kick_if_replaced(was: &Option<SessionId>, now: &Option<SessionId>, cx: &mut App) {
    if was.is_some() && was != now {
        kick("recording_replaced", cx);
    }
}

impl crate::application::ApplicationView {
    /// Offers to discard what startup couldn't recover.
    pub(super) fn recovered_at_startup(
        &mut self,
        capture: crate::meeting::recovery::InterruptedCapture,
        vault: std::path::PathBuf,
        cx: &mut gpui::Context<Self>,
    ) {
        // A note finished here never reaches the retry loop, so it asks for its notes here.
        land_notes(self.runtime.clone(), &capture, cx);
        if matches!(capture.result, Err(desktop_runtime::ServiceError::Busy)) {
            // Waits for its account or a free runtime; the retry loop has it.
        } else if capture.result.is_err() {
            self.offer_discard(capture, vault, cx);
        }
    }

    /// A session the server ended is not the person signing out: a recording goes on.
    pub(super) fn session_refused(&self) -> bool {
        // Only while that recording runs: afterwards the runtime forgets the old id.
        self.meeting_live()
            && self
                .native
                .as_ref()
                .and_then(|native| native.account.as_ref())
                .is_some_and(|account| account.platform.session_refused())
    }
}

/// Notes for a transcript that only lands now, or for the part that did before the hours ran
/// out.
pub(crate) fn land_notes(
    runtime: desktop_runtime::RuntimeHandle,
    report: &crate::meeting::recovery::InterruptedCapture,
    cx: &mut App,
) {
    let complete = match &report.result {
        Ok(()) => true,
        Err(error) if crate::meeting::recovery::is_out_of_hours(error) => false,
        Err(_) => return,
    };
    if complete {
        super::toasts::dismiss(&super::recovery_toast_id(&report.session), cx);
    }
    crate::workspace::SummaryJobs::global(cx).update(cx, |jobs, cx| {
        jobs.transcript_landed(runtime, report.session.clone(), complete, cx)
    });
}

#[cfg(test)]
pub(crate) fn kick_channel_for_test(cx: &mut App) -> mpsc::UnboundedReceiver<()> {
    let (sender, receiver) = mpsc::unbounded();
    cx.set_global(Retry(sender));
    receiver
}

/// What a note's waiting line offers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Offer {
    SignIn,
    TryAgain,
}

/// The line under a note whose recording isn't all transcribed. With words already on screen
/// nothing else would say so, a stopped one included.
pub(crate) fn banner(
    session: &SessionId,
    has_words: bool,
    cx: &App,
) -> Option<(Option<Offer>, &'static str)> {
    if has_words && gave_up(session, cx).is_some() {
        return Some((
            Some(Offer::TryAgain),
            "We couldn't finish this transcript. Your audio is safe on this Mac.",
        ));
    }
    let waiting = Waiting::of(session, cx)?;
    let note = if !has_words || waiting.sign_in || waiting.offline {
        waiting.note()
    } else if waiting.out_of_hours {
        "The rest is waiting for more hours. It starts again on its own."
    } else if waiting.failing {
        "The rest is waiting. It starts again on its own."
    } else {
        "Still transcribing the rest of this meeting."
    };
    Some((waiting.sign_in.then_some(Offer::SignIn), note))
}

/// The error a note stopped on after running out of tries, or None while it still retries.
// The transcript pane's failed screen shows it; its Retry revives the note.
pub(crate) fn gave_up(session: &SessionId, cx: &App) -> Option<Arc<str>> {
    cx.try_global::<Waiting>()
        .and_then(|waiting| waiting.gave_up_on(session))
}

/// Whether the note stopped at the paid re-run limit, so Retry must ask for the paid run instead
/// of starting a free retry.
pub(crate) fn is_paid_only(session: &SessionId, cx: &App) -> bool {
    cx.try_global::<Waiting>()
        .is_some_and(|waiting| waiting.paid_only.contains(session))
}

/// The person asked to transcribe a note that ran out of tries: clear its error at once and try
/// every waiting note again. A plain retry: segments that already came back are reused, never
/// sent or billed again (Retranscribe is for a note that already has its transcript).
// Retranscribe calls this through `retry_if_gave_up`; the failed screen's Retry calls it directly.
pub fn retry_now(session: &SessionId, cx: &mut App) {
    if let Some(mut waiting) = cx.try_global::<Waiting>().cloned()
        && waiting.retry(session)
    {
        cx.set_global(waiting);
        cx.refresh_windows();
    }
    kick("asked_to_retry", cx);
}

/// Retranscribe on a note that ran out of tries hands it its tries back instead of finding
/// nothing to do: it left `Waiting`, so the usual chunk path doesn't see it. True if it did.
pub(crate) fn retry_if_gave_up(session: &SessionId, cx: &mut App) -> bool {
    let stopped = cx
        .try_global::<Waiting>()
        .is_some_and(|waiting| waiting.gave_up.contains_key(session));
    if stopped {
        retry_now(session, cx);
    }
    stopped
}

/// The person pressed Retranscribe on a note past the free re-run limit: a plain retry is refused
/// for a day, so its error clears and Retranscribe runs for real, billed, as the note's message
/// says (O34). True when it was such a note.
pub(crate) fn take_paid_only(session: &SessionId, cx: &mut App) -> bool {
    let Some(mut waiting) = cx.try_global::<Waiting>().cloned() else {
        return false;
    };
    if !waiting.paid_only.remove(session) {
        return false;
    }
    waiting.gave_up.remove(session);
    cx.set_global(waiting);
    let mut runs = cx.try_global::<PaidRuns>().cloned().unwrap_or_default();
    runs.0.insert(session.clone());
    cx.set_global(runs);
    cx.refresh_windows();
    true
}

/// Tries again now, gives every note its tries back, and starts the backoff over. Retry and
/// Retranscribe come through here, so a note that ran out of tries is never stuck for good.
pub(crate) fn kick(cause: &'static str, cx: &App) {
    tracing::info!(cause, "transcription_retry_kicked");
    if let Some(retry) = cx.try_global::<Retry>() {
        let _ = retry.0.unbounded_send(());
    }
}

/// Starts retrying. Run it after startup recovery, which settles the same recordings first.
pub(crate) fn start(
    runtime: RuntimeHandle,
    services: MeetingServices,
    providers: ProviderServices,
    cx: &mut App,
) {
    let (sender, mut kicks) = mpsc::unbounded();
    cx.set_global(Retry(sender));
    // Waking from sleep is the app's sign the network may be back.
    if let Some(automation) = crate::meeting::automation::MeetingAutomation::global(cx) {
        cx.subscribe(&automation, |_, observed, cx| {
            if matches!(observed, crate::meeting::automation::Observed::Sleep(false)) {
                kick("woke_from_sleep", cx);
            }
        })
        .detach();
    }
    cx.spawn(async move |cx| {
        let mut backoff = Backoff::default();
        let mut tries = Tries::default();
        loop {
            let paid = cx
                .update(|cx| cx.try_global::<PaidRuns>().map(|runs| runs.0.clone()))
                .unwrap_or_default();
            tries.leave_to(&paid);
            let skip: HashSet<SessionId> = tries
                .gave_up()
                .into_keys()
                .chain(paid.iter().cloned())
                .collect();
            let (work, vault, activities, resolver) = (
                runtime.clone(),
                services.vault.clone(),
                services.capture.activities.clone(),
                providers.recovery_resolver(),
            );
            let pass = match runtime.service(move |_| async move {
                recovery::retry_pending(&work, vault, activities, resolver, skip).await
            }) {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let wait = match pass {
                Ok(pass) => {
                    let error = pass
                        .reports
                        .iter()
                        .find_map(|report| report.result.as_ref().err())
                        .cloned();
                    if !pass.progressed.is_empty() {
                        backoff.reset();
                        tries.progressed(&pass.progressed);
                    }
                    tries.record(&pass.reports);
                    let mut gave_up = tries.gave_up();
                    let mut sessions = pass.waiting;
                    let still_waiting = sessions.clone();
                    sessions.retain(|session| {
                        !services.capture.is_active(session) && !paid.contains(session)
                    });
                    gave_up.retain(|session, _| sessions.contains(session));
                    sessions.retain(|session| !gave_up.contains_key(session));
                    let routed = crate::product::account::routed();
                    let mut waiting = Waiting::after(sessions, error.as_ref(), routed);
                    waiting.paid_only = tries
                        .paid_only()
                        .into_iter()
                        .filter(|session| gave_up.contains_key(session))
                        .collect();
                    waiting.gave_up = gave_up;
                    let idle = waiting.sessions.is_empty();
                    cx.update(|cx| {
                        // A paid run whose recording no longer waits is done with.
                        if let Some(mut runs) = cx.try_global::<PaidRuns>().cloned() {
                            runs.keep_waiting(&still_waiting);
                            cx.set_global(runs);
                        }
                        for report in &pass.reports {
                            land_notes(runtime.clone(), report, cx);
                        }
                        if cx.try_global::<Waiting>() != Some(&waiting) {
                            cx.set_global(waiting);
                            cx.refresh_windows();
                        }
                    });
                    if idle {
                        None
                    } else {
                        Some(next_wait(&mut backoff, error.as_ref()))
                    }
                }
                Err(desktop_runtime::ServiceError::Closed) => break,
                Err(error) => {
                    tracing::warn!(%error, "transcription retry failed");
                    Some(next_wait(&mut backoff, Some(&error)))
                }
            };
            let kicked = match wait {
                Some(wait) => {
                    let timer = cx.background_executor().timer(wait);
                    match futures::future::select(timer, kicks.next()).await {
                        Either::Left(_) => Some(false),
                        Either::Right((kick, _)) => kick.map(|()| true),
                    }
                }
                None => kicks.next().await.map(|()| true),
            };
            match kicked {
                None => break,
                Some(true) => {
                    backoff.reset();
                    tries = Tries::default();
                }
                Some(false) => {}
            }
            while kicks.try_recv().is_ok() {}
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use desktop_runtime::ServiceError;

    use super::*;

    #[test]
    fn offline_keeps_a_timer_so_the_network_coming_back_is_noticed() {
        let offline = ServiceError::Failed("error sending request for url (https://x)".into());
        let mut backoff = Backoff::default();
        let waits: Vec<_> = (0..12)
            .map(|_| next_wait(&mut backoff, Some(&offline)))
            .collect();
        // Never stopping, and never longer than a poll, so the offline note clears soon.
        assert_eq!(*waits.last().unwrap(), OFFLINE_POLL);
        assert_eq!(waits[0], std::time::Duration::from_secs(5));
        let busy = ServiceError::Transcription {
            kind: TranscriptionErrorKind::ProviderDown,
            message: "busy".into(),
        };
        let mut backoff = Backoff::default();
        let waits: Vec<_> = (0..12)
            .map(|_| next_wait(&mut backoff, Some(&busy)))
            .collect();
        assert_eq!(*waits.last().unwrap(), BUSY_POLL);
        assert_eq!(waits[0], std::time::Duration::from_secs(5));
    }

    #[test]
    fn a_timeout_is_not_offline() {
        let error = ServiceError::Failed("operation timed out".into());
        assert!(!Waiting::after(HashSet::new(), Some(&error), false).offline);
    }

    #[test]
    fn busy_signed_out_and_out_of_hours_never_give_up() {
        let mut tries = Tries::default();
        for kind in [
            TranscriptionErrorKind::ProviderDown,
            TranscriptionErrorKind::RateLimited,
            TranscriptionErrorKind::NoRoute,
            TranscriptionErrorKind::SignedOut,
            TranscriptionErrorKind::OutOfHours,
            TranscriptionErrorKind::Paused,
        ] {
            for _ in 0..1000 {
                tries.record(&[report(
                    "s",
                    Err(ServiceError::Transcription {
                        kind,
                        message: "any words".into(),
                    }),
                )]);
            }
        }
        assert!(tries.gave_up().is_empty());
    }

    #[gpui::test]
    fn words_are_blocked_only_by_something_holding_the_pass(cx: &mut gpui::TestAppContext) {
        let session = SessionId("s".into());
        cx.update(|cx| {
            assert!(!Waiting::blocked(&session, cx));
            cx.set_global(Waiting::after([session.clone()].into(), None, false));
            assert!(!Waiting::blocked(&session, cx));
            let failed = ServiceError::Failed("refused".into());
            cx.set_global(Waiting::after(
                [session.clone()].into(),
                Some(&failed),
                false,
            ));
            assert!(Waiting::blocked(&session, cx));
        });
    }

    #[gpui::test]
    fn a_note_with_words_says_why_the_rest_is_missing(cx: &mut gpui::TestAppContext) {
        let session = SessionId("s".into());
        cx.update(|cx| {
            let out = ServiceError::Transcription {
                kind: TranscriptionErrorKind::OutOfHours,
                message: "no hours".into(),
            };
            cx.set_global(Waiting::after([session.clone()].into(), Some(&out), false));
            let line = banner(&session, true, cx).map(|(_, note)| note);
            assert!(line.is_some_and(|note| note.contains("more hours")));
            let mut stopped = Waiting::default();
            stopped.gave_up.insert(session.clone(), "refused".into());
            cx.set_global(stopped);
            assert_eq!(
                banner(&session, true, cx).and_then(|(offer, _)| offer),
                Some(Offer::TryAgain)
            );
            // Without words the failed screen says it.
            assert_eq!(banner(&session, false, cx), None);
        });
    }

    /// Hosted tokens last minutes, so a Mac offline for longer fails at the account first.
    #[test]
    fn only_a_mac_with_no_network_waits_offline_at_the_account() {
        let words = crate::product::account::NO_SIGN_IN;
        let offline = ServiceError::Offline(words.into());
        let down = ServiceError::Failed(words.into());
        assert!(Waiting::after(HashSet::new(), Some(&offline), false).offline);
        // The same words with the Mac online: a failure like any other.
        assert!(!Waiting::after(HashSet::new(), Some(&down), false).offline);
        let (mut waited, mut failed) = (Tries::default(), Tries::default());
        for _ in 0..MAX_TRIES {
            waited.record(&[report("s", Err(offline.clone()))]);
            failed.record(&[report("s", Err(down.clone()))]);
        }
        assert!(waited.gave_up().is_empty());
        assert!(failed.gave_up().contains_key(&SessionId("s".into())));
    }

    /// Every request the transcription server leaves unanswered comes back as `Offline`.
    #[test]
    fn a_server_that_does_not_answer_is_offline_only_without_a_route_out() {
        let unanswered = ServiceError::Transcription {
            kind: TranscriptionErrorKind::Offline,
            message: "no answer".into(),
        };
        let server_down = Waiting::after(HashSet::new(), Some(&unanswered), true);
        assert!(!server_down.offline && server_down.failing);
        assert!(Waiting::after(HashSet::new(), Some(&unanswered), false).offline);
    }

    #[test]
    fn a_connect_error_marks_waiting_offline() {
        let error = ServiceError::Failed(
            "error sending request for url (https://api.example.com/v1/transcriptions)".into(),
        );
        let waiting = Waiting::after(HashSet::new(), Some(&error), false);
        assert!(waiting.offline && !waiting.sign_in);
        assert_eq!(
            waiting.note(),
            "Waiting to transcribe. You're offline, so it starts when you're back online."
        );
    }

    #[gpui::test]
    fn retry_now_clears_the_error_at_once_and_tries_again(cx: &mut gpui::TestAppContext) {
        let session = SessionId("s".into());
        let (sender, mut kicks) = mpsc::unbounded();
        cx.update(|cx| {
            cx.set_global(Retry(sender));
            let mut waiting = Waiting::default();
            waiting
                .gave_up
                .insert(session.clone(), "Transcription failed.".into());
            cx.set_global(waiting);
            retry_now(&session, cx);
            assert_eq!(gave_up(&session, cx), None);
        });
        assert!(kicks.try_recv().is_ok(), "a pass starts now");
    }

    #[gpui::test]
    fn retranscribe_hands_a_note_that_gave_up_its_tries_back(cx: &mut gpui::TestAppContext) {
        let (stopped, other) = (SessionId("s".into()), SessionId("t".into()));
        let (sender, mut kicks) = mpsc::unbounded();
        cx.update(|cx| {
            cx.set_global(Retry(sender));
            let mut waiting = Waiting::default();
            waiting
                .gave_up
                .insert(stopped.clone(), "Transcription failed.".into());
            cx.set_global(waiting);
            assert!(
                !retry_if_gave_up(&other, cx),
                "a note still trying is left alone"
            );
            assert!(retry_if_gave_up(&stopped, cx));
            assert_eq!(gave_up(&stopped, cx), None);
        });
        assert!(kicks.try_recv().is_ok(), "a pass starts now");
    }

    #[gpui::test]
    fn retranscribe_after_the_free_rerun_limit_runs_the_real_retranscribe(
        cx: &mut gpui::TestAppContext,
    ) {
        let stopped = SessionId("s".into());
        let (sender, mut kicks) = mpsc::unbounded();
        cx.update(|cx| {
            cx.set_global(Retry(sender));
            let mut waiting = Waiting::default();
            waiting.gave_up.insert(
                stopped.clone(),
                "This recording can't be transcribed again for free. Retranscribe runs it again."
                    .into(),
            );
            waiting.paid_only.insert(stopped.clone());
            let other = SessionId("t".into());
            waiting
                .gave_up
                .insert(other.clone(), "Transcription failed.".into());
            cx.set_global(waiting);
            // The limit's note: its error clears, and upload::retranscribe runs it for real.
            assert!(take_paid_only(&stopped, cx));
            assert_eq!(gave_up(&stopped, cx), None);
            // The retry loop now leaves it to that run, and a second press asks for it paid.
            assert!(paid_run(&stopped, cx));
            // Stopped, or never started: it goes back to the retry loop.
            end_paid_run(&stopped, cx);
            assert!(!paid_run(&stopped, cx));
            assert!(!take_paid_only(&stopped, cx), "once");
            // Any other note that gave up stays a plain retry, as before.
            assert!(!take_paid_only(&other, cx));
            assert!(retry_if_gave_up(&other, cx));
        });
        assert!(
            kicks.try_recv().is_ok(),
            "the other note's plain retry starts a pass"
        );
        assert!(
            kicks.try_recv().is_err(),
            "and the limit's note started none"
        );
    }

    #[test]
    fn a_note_that_ran_out_of_tries_shows_its_error_until_retried() {
        let session = SessionId("s".into());
        let mut waiting = Waiting::default();
        waiting
            .gave_up
            .insert(session.clone(), "Transcription failed.".into());
        assert_eq!(
            waiting.gave_up_on(&session).as_deref(),
            Some("Transcription failed.")
        );
        assert!(waiting.retry(&session));
        assert_eq!(waiting.gave_up_on(&session), None);
        assert!(!waiting.retry(&session));
    }

    #[test]
    fn the_free_rerun_ceiling_says_why_on_the_first_pass() {
        // The hosted path's error for an answer, typed from its status and body as the wire does.
        let refusal = |status: u16, body: &str, message: &str| {
            crate::meeting::hosted::transcription_failure(takeaway_listener2_core::Error::from(
                takeaway_listener2_core::BatchFailure::Rejected {
                    provider: "takeaway".into(),
                    message: message.into(),
                    kind: speech_client::TranscriptionErrorKind::from_response(status, body),
                },
            ))
        };
        // The Worker's 410 for a fourth free re-run.
        let ceiling = refusal(
            410,
            r#"{"kind":"rerun_limit"}"#,
            "This recording can't be transcribed again for free. Retranscribe runs it again.",
        );
        let mut tries = Tries::default();
        tries.record(&[report("s", Err(ceiling))]);
        assert!(tries.paid_only().contains(&SessionId("s".into())));
        // Once the person starts the paid run, a pass rebuilds no limit error for it.
        let mut owned = Tries::default();
        owned.record(&[report(
            "s",
            Err(refusal(410, r#"{"kind":"rerun_limit"}"#, "limit")),
        )]);
        owned.leave_to(&[SessionId("s".into())].into());
        assert!(owned.gave_up().is_empty());
        assert!(owned.paid_only().is_empty());
        // Any other refusal (a missing body or chunk name) gives up too, but never starts a
        // billed run: Retranscribe on it is a plain retry.
        for (status, body) in [(400, r#"{"kind":"bad_request"}"#), (411, ""), (400, "")] {
            let mut other = Tries::default();
            other.record(&[report("t", Err(refusal(status, body, "refused")))]);
            assert!(other.paid_only().is_empty(), "{status} {body}");
            assert!(other.gave_up().contains_key(&SessionId("t".into())));
        }
        assert_eq!(
            tries.gave_up().get(&SessionId("s".into())).map(|e| &**e),
            Some("This recording can't be transcribed again for free. Retranscribe runs it again.")
        );
    }

    #[test]
    fn a_gave_up_key_problem_is_worded_for_people() {
        let mut tries = Tries::default();
        for _ in 0..MAX_TRIES {
            tries.record(&[report(
                "s",
                Err(ServiceError::Failed(
                    "Deepgram rejected the API key (401).".into(),
                )),
            )]);
        }
        assert_eq!(
            tries.gave_up().get(&SessionId("s".into())).map(|e| &**e),
            Some("Deepgram didn't accept your API key.")
        );
    }

    #[test]
    fn busy_is_never_a_failed_try() {
        // O63: the app or its Keychain not ready yet sends nothing, however often it happens.
        let mut tries = Tries::default();
        for _ in 0..MAX_TRIES * 2 {
            tries.record(&[report("s", Err(ServiceError::Busy))]);
        }
        assert!(tries.gave_up().is_empty());
        // A real failure still counts.
        for _ in 0..MAX_TRIES {
            tries.record(&[report("s", Err(ServiceError::Failed("boom".into())))]);
        }
        assert!(tries.gave_up().contains_key(&SessionId("s".into())));
    }

    #[test]
    fn a_paid_run_clears_once_its_recording_no_longer_waits() {
        let (done, running) = (SessionId("done".into()), SessionId("running".into()));
        let mut runs = PaidRuns([done.clone(), running.clone()].into());
        runs.keep_waiting(&[running.clone()].into());
        assert_eq!(runs.0, [running].into());
    }

    #[test]
    fn a_refused_format_or_length_gives_up_at_once() {
        let mut tries = Tries::default();
        let refused = ServiceError::Transcription {
            kind: TranscriptionErrorKind::RejectedFormat,
            message: "Send MP3 or WAV.".into(),
        };
        tries.record(&[report("s", Err(refused))]);
        assert_eq!(
            tries.gave_up().get(&SessionId("s".into())).map(|e| &**e),
            Some("Send MP3 or WAV.")
        );
    }

    #[test]
    fn a_typed_offline_or_sign_in_failure_marks_waiting_whatever_its_words() {
        let typed = |kind| ServiceError::Transcription {
            kind,
            message: "Something new".into(),
        };
        let offline = Waiting::after(
            HashSet::new(),
            Some(&typed(TranscriptionErrorKind::Offline)),
            false,
        );
        assert!(offline.offline && !offline.sign_in);
        let sign_in = Waiting::after(
            HashSet::new(),
            Some(&typed(TranscriptionErrorKind::SignedOut)),
            false,
        );
        assert!(sign_in.sign_in && !sign_in.offline);
        let mut tries = Tries::default();
        for _ in 0..10 {
            tries.record(&[report("s", Err(typed(TranscriptionErrorKind::Offline)))]);
        }
        assert!(tries.gave_up().is_empty());
    }

    fn report(session: &str, result: desktop_runtime::Result<()>) -> recovery::InterruptedCapture {
        recovery::InterruptedCapture {
            session: SessionId(session.into()),
            transcript: "".into(),
            title: "".into(),
            retained: true,
            result,
        }
    }

    #[test]
    fn a_note_gives_up_after_five_failures_in_a_row_and_not_before() {
        let mut tries = Tries::default();
        let failed = || report("s", Err(ServiceError::Failed("status: 500".into())));
        for _ in 0..MAX_TRIES - 1 {
            tries.record(&[failed()]);
        }
        assert!(tries.gave_up().is_empty());
        tries.record(&[failed()]);
        assert_eq!(
            tries.gave_up().get(&SessionId("s".into())).map(|e| &**e),
            Some("status: 500")
        );
    }

    #[test]
    fn offline_passes_dont_count_and_a_success_starts_over() {
        let mut tries = Tries::default();
        let offline = report(
            "s",
            Err(ServiceError::Failed("error sending request".into())),
        );
        for _ in 0..10 {
            tries.record(std::slice::from_ref(&offline));
        }
        assert!(tries.gave_up().is_empty());
        let failed = || report("s", Err(ServiceError::Failed("status: 500".into())));
        for _ in 0..MAX_TRIES - 1 {
            tries.record(&[failed()]);
        }
        tries.record(&[report("s", Ok(()))]);
        tries.record(&[failed()]);
        assert!(tries.gave_up().is_empty());
    }

    #[test]
    fn a_sign_in_error_is_not_offline() {
        let error = ServiceError::SignedOut("Sign in to transcribe this recording.".into());
        let waiting = Waiting::after(HashSet::new(), Some(&error), false);
        assert!(waiting.sign_in && !waiting.offline);
        assert_eq!(waiting.note(), "Waiting to transcribe. Sign in to start.");
        let plain = Waiting::after(HashSet::new(), None, false);
        assert!(!plain.offline);
        assert_eq!(plain.note(), "Waiting to transcribe");
    }
}
