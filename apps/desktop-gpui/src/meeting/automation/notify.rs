//! Notification payloads, the Notifications settings policy, the five-minute event reminders and
//! where a notification's buttons lead.

use std::{collections::HashMap, path::Path, time::Duration};

use chrono::{DateTime, Utc};
use desktop_runtime::SessionId;
use serde_json::Value;
use takeaway_notification_interface::{
    Notification, NotificationAction, NotificationActionMenu, NotificationContext,
    NotificationFooter, NotificationSource,
};

use super::{
    apps::{self, MicApp, NearbyEvent},
    detect::Policy,
};
use crate::{
    platform::{notifications::Action, sounds::COMPLETION_SOUNDS},
    product::settings::{self, Snapshot},
};

const REMINDER_WINDOW: chrono::TimeDelta = chrono::TimeDelta::minutes(2);
const REMINDER_TTL: chrono::TimeDelta = chrono::TimeDelta::minutes(10);
const BRIEF: Duration = Duration::from_secs(15);

/// Reads the Notifications and Meetings settings, falling back to the schema defaults until
/// the first snapshot arrives.
#[derive(Clone, Copy)]
pub struct Prefs<'a>(pub Option<&'a Snapshot>);

impl Prefs<'_> {
    fn value(&self, key: &str) -> Option<Value> {
        self.0
            .and_then(|snapshot| snapshot.get(key))
            .map(|setting| setting.value.clone())
            .or_else(|| {
                settings::definition(key)
                    .ok()
                    .map(|def| def.default.clone())
            })
    }

    pub fn flag(&self, key: &str) -> bool {
        self.value(key).and_then(|value| value.as_bool()) == Some(true)
    }

    fn list(&self, key: &str) -> Vec<String> {
        self.value(key)
            .and_then(|value| value.as_str().map(super::detect::parse_ids))
            .unwrap_or_default()
    }

    /// The kind is on and notifications are not disabled.
    pub fn allows(&self, key: &str) -> bool {
        !self.flag("notification_disabled") && self.flag(key)
    }

    pub fn detection(&self) -> Policy {
        let threshold = self
            .value("mic_active_threshold")
            .and_then(|value| value.as_f64())
            .filter(|seconds| seconds.is_finite() && *seconds > 0.)
            .map_or(Policy::default().threshold, Duration::from_secs_f64);
        Policy {
            enabled: self.flag("notification_detect"),
            respect_dnd: self.flag("respect_dnd"),
            ignored: self.list("ignored_platforms").into_iter().collect(),
            included: self.list("included_platforms").into_iter().collect(),
            threshold,
        }
    }

    pub fn ignored_apps(&self) -> Vec<String> {
        self.list("ignored_platforms")
    }

    /// The completion sound to play, if any.
    pub fn completion_sound(&self) -> Option<&'static str> {
        if self.flag("notification_disabled") || !self.flag("notification_completion_sound") {
            return None;
        }
        let name = self
            .value("notification_completion_sound_name")
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default();
        Some(
            COMPLETION_SOUNDS
                .into_iter()
                .find(|sound| *sound == name)
                .unwrap_or("ready"),
        )
    }

    /// Whether to ask for attention: bounce on, and the app shown in the Dock.
    pub fn bounce(&self) -> bool {
        if self.flag("notification_disabled") || !self.flag("show_app_in_dock") {
            return false;
        }
        self.flag("notification_bounce")
    }
}

pub fn mic_detected(
    key: String,
    apps: &[MicApp],
    nearby: Option<&NearbyEvent>,
    resources: Option<&Path>,
) -> Notification {
    let ignorable = apps::ignorable(apps);
    let platform = apps::browser_platform(apps, nearby);
    let shown: Vec<MicApp> = ignorable
        .iter()
        .map(|app| apps::display_app(app, platform))
        .collect();
    let footer = (!shown.is_empty()).then(|| NotificationFooter {
        text: apps::ignore_footer_text(&shown),
        action_label: if shown.len() == 1 {
            "Ignore it"
        } else {
            "Ignore them"
        }
        .into(),
        icon: apps::footer_icon(resources, &ignorable, platform),
    });
    let mut notification = Notification::builder()
        .key(key)
        .title(apps::detected_title(nearby))
        .message("")
        .timeout(BRIEF)
        .source(NotificationSource::MicDetected {
            app_names: apps
                .iter()
                .map(|app| apps::display_name(&apps::display_app(app, platform)))
                .collect(),
            app_ids: ignorable.iter().map(|app| app.id.clone()).collect(),
            event_ids: nearby
                .map(|event| vec![event.id.clone()])
                .unwrap_or_default(),
        })
        .action_label("Yes")
        .build();
    notification.footer = footer;
    if let Some(icon) = apps::detected_icon(resources, apps, platform) {
        notification.icon = Some(icon);
    }
    notification
}

pub fn summary_ready(session: &SessionId, title: &str, nonce: &str) -> Notification {
    summary_ready_for_locale(session, title, nonce, crate::i18n::active_locale())
}

pub fn summary_ready_for_locale(
    session: &SessionId,
    title: &str,
    nonce: &str,
    locale: &str,
) -> Notification {
    let title = title.trim();
    Notification::builder()
        .key(format!("summary-ready:{}:{nonce}", session.0))
        .title(crate::i18n::t_static(locale, "Your notes are ready"))
        .message(if title.is_empty() {
            crate::i18n::t_static(locale, "Ready to read in Takeaway.").to_owned()
        } else {
            crate::i18n::tf_for(locale, "\"{title}\" is ready to read.", &[("title", title)])
        })
        .timeout(BRIEF)
        .source(NotificationSource::Session {
            session_id: session.0.to_string(),
        })
        .action_label(crate::i18n::t_static(locale, "Open Takeaway"))
        .build()
}

#[derive(Clone, Debug, Default)]
pub struct ReminderEvent {
    pub id: String,
    pub title: String,
    pub start: DateTime<Utc>,
    pub end: Option<DateTime<Utc>>,
    pub meeting_link: String,
    /// The calendar's colour, `#rrggbb` when the provider gave one.
    pub color: String,
}

/// "8:30 – 10:00 PM", "11:30 AM – 12:30 PM" or "20:30 – 22:00", in local time.
fn time_range(start: DateTime<Utc>, end: Option<DateTime<Utc>>, clock_24: bool) -> String {
    let start = start.with_timezone(&chrono::Local);
    let end = end
        .map(|end| end.with_timezone(&chrono::Local))
        .filter(|end| *end > start);
    if clock_24 {
        let start = start.format("%H:%M").to_string();
        return match end {
            Some(end) => format!("{start} – {}", end.format("%H:%M")),
            None => start,
        };
    }
    match end {
        Some(end) if start.format("%p").to_string() == end.format("%p").to_string() => {
            format!("{} – {}", start.format("%-I:%M"), end.format("%-I:%M %p"))
        }
        Some(end) => format!(
            "{} – {}",
            start.format("%-I:%M %p"),
            end.format("%-I:%M %p")
        ),
        None => start.format("%-I:%M %p").to_string(),
    }
}

/// Events already reminded about, so each start is announced once.
#[derive(Default)]
pub struct Reminders {
    notified: HashMap<String, DateTime<Utc>>,
}

impl Reminders {
    pub fn due(
        &mut self,
        events: &[ReminderEvent],
        now: DateTime<Utc>,
        clock_24: bool,
        icons: Option<&Path>,
    ) -> Vec<Notification> {
        self.due_for_locale(events, now, clock_24, icons, crate::i18n::active_locale())
    }

    pub fn due_for_locale(
        &mut self,
        events: &[ReminderEvent],
        now: DateTime<Utc>,
        clock_24: bool,
        icons: Option<&Path>,
        locale: &str,
    ) -> Vec<Notification> {
        self.notified.retain(|_, at| now - *at <= REMINDER_TTL);
        let mut due = Vec::new();
        for event in events {
            let until = event.start - now;
            let key = format!("event-{}-{}", event.id, event.start.timestamp_millis());
            if until <= chrono::TimeDelta::zero() {
                self.notified.remove(&key);
                continue;
            }
            if until > REMINDER_WINDOW || self.notified.contains_key(&key) {
                continue;
            }
            self.notified.insert(key.clone(), now);
            let link = !event.meeting_link.trim().is_empty();
            let platform = apps::link_platform(&event.meeting_link, icons);
            // The live countdown is drawn in front of this by the notification itself.
            let mut builder = Notification::builder()
                .key(key)
                .title(if event.title.is_empty() {
                    crate::i18n::t_static(locale, "Up next")
                } else {
                    event.title.as_str()
                })
                .message(time_range(event.start, event.end, clock_24))
                .source(NotificationSource::CalendarEvent {
                    event_id: event.id.clone(),
                })
                .start_time(event.start.timestamp())
                .action_label(match &platform {
                    Some((name, _)) => {
                        crate::i18n::tf_for(locale, "Join {app} & record", &[("app", name)])
                    }
                    None if link => crate::i18n::t_static(locale, "Join & record").to_owned(),
                    None => crate::i18n::t_static(locale, "Start recording").to_owned(),
                })
                .action(NotificationAction::JoinAndRecord);
            if let Some((_, icon)) = platform {
                builder = builder.icon(icon);
            }
            if !event.color.trim().is_empty() {
                builder = builder.accent_color(event.color.trim());
            }
            let mut notification = builder.build();
            notification.action_menu = link.then(|| NotificationActionMenu {
                label: crate::i18n::t_static(locale, "Open meeting").into(),
                action: NotificationAction::OpenMeeting,
            });
            due.push(notification);
        }
        due
    }
}

/// What a notification button does in the app.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Nothing,
    OpenSession(SessionId),
    /// The event's note (or a new note), listening when `listen` holds or, unless set, once
    /// the event has started.
    Listen {
        event: Option<String>,
        triggers: Vec<String>,
        listen: Option<bool>,
    },
    JoinAndRecord(String),
    OpenMeeting(String),
    Ignore(Vec<String>),
}

/// Whether the main window comes forward first, and what follows. Keys owned elsewhere still arrive here;
/// their sources are `None`, so they only bring the window forward.
pub fn respond(action: Action, context: &NotificationContext) -> (bool, Step) {
    let source = context.source.as_ref();
    let event_of = |index: usize| match source {
        Some(NotificationSource::CalendarEvent { event_id }) if index == 0 => {
            Some(event_id.clone())
        }
        Some(NotificationSource::MicDetected { event_ids, .. }) => event_ids.get(index).cloned(),
        _ => None,
    };
    let triggers = match source {
        Some(NotificationSource::MicDetected { app_ids, .. }) => app_ids.clone(),
        _ => Vec::new(),
    };
    match (action, context.action) {
        (Action::Accept | Action::Option(_), Some(chosen)) => {
            let step = match source {
                Some(NotificationSource::CalendarEvent { event_id }) => match chosen {
                    NotificationAction::JoinAndRecord => Step::JoinAndRecord(event_id.clone()),
                    NotificationAction::OpenMeeting => Step::OpenMeeting(event_id.clone()),
                },
                _ => Step::Nothing,
            };
            (false, step)
        }
        (Action::Confirm, _) | (Action::Accept, None) => {
            let step = match source {
                Some(NotificationSource::Session { session_id }) => {
                    Step::OpenSession(SessionId(session_id.as_str().into()))
                }
                Some(
                    NotificationSource::CalendarEvent { .. }
                    | NotificationSource::MicDetected { .. },
                ) => Step::Listen {
                    event: event_of(0),
                    listen: (!triggers.is_empty()).then_some(true),
                    triggers,
                },
                None => Step::Nothing,
            };
            (true, step)
        }
        (Action::Option(index), None) => (
            true,
            Step::Listen {
                event: event_of(index),
                triggers,
                listen: Some(true),
            },
        ),
        (Action::Footer, _) => (
            false,
            if triggers.is_empty() {
                Step::Nothing
            } else {
                Step::Ignore(triggers)
            },
        ),
        (Action::Dismiss | Action::Timeout, _) => (false, Step::Nothing),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::settings::{Revision, Setting};

    fn snapshot(values: &[(&str, Value, &'static str)]) -> Snapshot {
        values
            .iter()
            .map(|(key, value, source)| {
                (
                    (*key).to_owned(),
                    Setting {
                        value: value.clone(),
                        revision: Revision::default(),
                        source,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn disabling_all_notifications_silences_every_kind_and_bounce_needs_the_dock() {
        use serde_json::json;
        let disabled = snapshot(&[("notification_disabled", json!(true), "Device")]);
        let prefs = Prefs(Some(&disabled));
        assert!(!prefs.allows("notification_summary_complete"));
        assert_eq!(prefs.completion_sound(), None);
        assert!(!prefs.bounce());
        let defaults = Prefs(None);
        assert!(defaults.allows("notification_summary_complete"));
        assert_eq!(defaults.completion_sound(), Some("ready"));
        assert!(defaults.bounce());
        let off = snapshot(&[
            ("notification_bounce", json!(false), "Device"),
            ("show_app_in_dock", json!(true), "Default"),
        ]);
        assert!(!Prefs(Some(&off)).bounce());
        let hidden = snapshot(&[("show_app_in_dock", json!(false), "Device")]);
        assert!(!Prefs(Some(&hidden)).bounce());
    }

    #[test]
    fn event_reminders_fire_once_inside_two_minutes_and_rearm_for_a_moved_start() {
        let now = Utc::now();
        let event = ReminderEvent {
            id: "event-1".into(),
            title: String::new(),
            start: now + chrono::TimeDelta::seconds(61),
            end: Some(now + chrono::TimeDelta::minutes(31)),
            meeting_link: "https://meet.google.com/abc".into(),
            color: "#9fe1e7".into(),
        };
        let far = ReminderEvent {
            id: "event-2".into(),
            start: now + chrono::TimeDelta::minutes(3),
            ..event.clone()
        };
        let mut reminders = Reminders::default();
        let due = reminders.due_for_locale(&[event.clone(), far], now, true, None, "en");
        assert_eq!(due.len(), 1);
        let local =
            |at: DateTime<Utc>| at.with_timezone(&chrono::Local).format("%H:%M").to_string();
        assert_eq!(
            due[0].message,
            format!("{} – {}", local(event.start), local(event.end.unwrap()))
        );
        assert_eq!(
            due[0].action_label.as_deref(),
            Some("Join Google Meet & record")
        );
        assert_eq!(due[0].accent_color.as_deref(), Some("#9fe1e7"));
        assert_eq!(due[0].action, Some(NotificationAction::JoinAndRecord));
        assert!(due[0].action_menu.is_some());
        assert!(
            reminders
                .due(std::slice::from_ref(&event), now, false, None)
                .is_empty()
        );
        let moved = ReminderEvent {
            start: event.start + chrono::TimeDelta::seconds(30),
            ..event
        };
        assert_eq!(reminders.due(&[moved], now, false, None).len(), 1);
    }

    #[test]
    fn notification_buttons_route_to_their_actions() {
        let context = |key: &str, source, action| NotificationContext {
            key: key.into(),
            source,
            action,
        };
        let mic = Some(NotificationSource::MicDetected {
            app_names: vec!["Zoom".into()],
            app_ids: vec!["us.zoom.xos".into()],
            event_ids: vec!["event-1".into()],
        });
        assert_eq!(
            respond(Action::Confirm, &context("k", mic.clone(), None)),
            (
                true,
                Step::Listen {
                    event: Some("event-1".into()),
                    triggers: vec!["us.zoom.xos".into()],
                    listen: Some(true),
                }
            )
        );
        assert_eq!(
            respond(Action::Footer, &context("k", mic, None)),
            (false, Step::Ignore(vec!["us.zoom.xos".into()]))
        );
        let calendar = Some(NotificationSource::CalendarEvent {
            event_id: "event-1".into(),
        });
        assert_eq!(
            respond(Action::Confirm, &context("k", calendar.clone(), None)),
            (
                true,
                Step::Listen {
                    event: Some("event-1".into()),
                    triggers: Vec::new(),
                    listen: None,
                }
            )
        );
        assert_eq!(
            respond(
                Action::Option(0),
                &context("k", calendar, Some(NotificationAction::OpenMeeting))
            ),
            (false, Step::OpenMeeting("event-1".into()))
        );
        assert_eq!(
            respond(Action::Timeout, &context("auto-stop-ended:s", None, None)),
            (false, Step::Nothing)
        );
    }

    #[test]
    fn notifications_format_placeholders_and_localize_actions() {
        let summary = summary_ready_for_locale(&SessionId("s1".into()), "Weekly Sync", "n1", "en");
        assert_eq!(summary.message, "\"Weekly Sync\" is ready to read.");
    }
}
