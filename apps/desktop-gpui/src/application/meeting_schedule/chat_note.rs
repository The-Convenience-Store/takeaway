//! Posting the recording note in the meeting chat, or saying at once that it can't be posted.

use super::*;
use crate::meeting::automation::{self, notify};

pub(super) const ONLY_SLACK: &str = "chat notes can only be posted in Slack huddles";

const SLACK: [&str; 2] = ["com.tinyspeck.slackmacgap", "com.slack.Slack"];
/// Call apps that have a chat Takeaway can't post in.
const OTHER_CALL_APPS: [&str; 8] = [
    "us.zoom.xos",
    "com.microsoft.teams2",
    "com.microsoft.teams",
    "com.cisco.webex",
    "com.cisco.webexmeetingsapp",
    "Cisco-Systems.Spark",
    "com.hnc.Discord",
    "com.discordapp.Discord",
];

/// The ids of the apps on the microphone, noting whether one is Slack.
pub(super) fn mic_ids(
    apps: Vec<crate::meeting::schedule::apps::MicApp>,
    slack: &mut bool,
) -> Vec<String> {
    let mut ids: Vec<String> = apps
        .into_iter()
        .map(|app| app.id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect();
    ids.dedup();
    *slack = in_slack(&ids);
    ids
}

pub(super) fn in_slack(ids: &[String]) -> bool {
    ids.iter().any(|id| SLACK.contains(&id.as_str()))
}

/// Known at the start: a call app is on the microphone and none of them is Slack. In person, or
/// in a browser, this is false and the usual attempts decide.
pub(super) fn cannot_post(ids: &[String]) -> bool {
    !in_slack(ids) && ids.iter().any(|id| OTHER_CALL_APPS.contains(&id.as_str()))
}

/// A Mac notification, or the same words in the app when it is in front or notifications are off.
fn tell(session: &SessionId, cx: &mut gpui::App) {
    if !automation::chat_note_blocked(session, cx) {
        let toast = crate::application::toasts::Toast::warning(notify::CHAT_NOTE_TITLE)
            .description(notify::CHAT_NOTE_BODY)
            .id("meeting-chat-note")
            .sticky();
        crate::application::toasts::show(toast, cx);
    }
}

/// The warnings are for telling the others, so they end with the recording.
pub(super) fn clear(cx: &mut gpui::App) {
    crate::application::toasts::dismiss("meeting-chat-note", cx);
    crate::application::toasts::dismiss("meeting-disclosure-send-failed", cx);
}

impl ApplicationView {
    /// Up to 30 attempts a second apart while
    /// the session keeps listening, each attempt recorded once and coordinated through
    /// `local_meeting_notice_claims` so the browser extension and native sender never double-post.
    pub(super) fn post_disclosure(
        &mut self,
        session: SessionId,
        apps: Arc<dyn MeetingApps>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let runtime = self.runtime.clone();
        let notices = self.schedule.notices.clone();
        let authority = self
            .services
            .as_ref()
            .map(|services| services.capture.meeting_runtime().clone());
        let capture = self
            .services
            .as_ref()
            .and_then(|services| services.capture.active_capture())
            .filter(|capture| capture.session_id == session.0.as_ref());
        let this_listening = cx.weak_entity();
        let listening_session = session.clone();
        let this_sent = cx.weak_entity();
        let sent_session = session.clone();
        let this_failed = cx.weak_entity();
        let told_session = session.clone();
        spawn_post_disclosure(
            runtime,
            notices,
            authority,
            capture,
            session,
            apps,
            move |cx| {
                this_listening
                    .update(cx, |this, _| this.listening(&listening_session))
                    .unwrap_or(false)
            },
            move |cx| {
                let _ = this_sent.update(cx, |this, _| {
                    this.schedule.disclosed.push_back(sent_session.clone());
                    while this.schedule.disclosed.len() > MAX_DISCLOSED {
                        this.schedule.disclosed.pop_front();
                    }
                });
            },
            move |cx, cannot| {
                let _ = this_failed.update(cx, |this, cx| {
                    if !cannot {
                        let failed = capture::DISCLOSURE_FAILED;
                        return warn("meeting-disclosure-send-failed", failed, cx);
                    }
                    // Said once for this recording.
                    this.schedule.disclosed.push_back(told_session.clone());
                    tell(&told_session, cx);
                });
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn the_chat_warnings_end_with_the_recording(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::application::toasts::install(cx);
            warn("meeting-disclosure-send-failed", "Not posted", cx);
            let toast = crate::application::toasts::Toast::warning(notify::CHAT_NOTE_TITLE);
            crate::application::toasts::show(toast.id("meeting-chat-note").sticky(), cx);
            warn("something-else", "Stays", cx);
            clear(cx);
            assert_eq!(crate::application::toasts::active(cx).len(), 1);
        });
    }

    #[test]
    fn only_a_slack_huddle_can_be_posted_in() {
        let ids = |list: &[&str]| list.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        assert!(cannot_post(&ids(&["us.zoom.xos"])));
        assert!(cannot_post(&ids(&[
            "com.google.Chrome",
            "com.microsoft.teams2"
        ])));
        assert!(!cannot_post(&ids(&[
            "us.zoom.xos",
            "com.tinyspeck.slackmacgap"
        ])));
        // In person, or a call in a browser.
        assert!(!cannot_post(&ids(&[])));
        assert!(!cannot_post(&ids(&["com.google.Chrome"])));
    }
}
