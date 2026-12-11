//! Google Calendar API v3 JSON to the shared calendar types. The app does the HTTP.

use serde_json::Value;
use takeaway_calendar_interface::{
    AttendanceResponseCounts, AttendanceRosterStatus, AttendeeRole, AttendeeStatus, CalendarEvent,
    CalendarListItem, CalendarProviderType, EventAttendance, EventAttendee, EventPerson,
    EventStatus, SelfAttendanceStatus,
};

use crate::convert::{AttendanceResponse, SeenAttendees, resolve_meeting_link};

pub const API: &str = "https://www.googleapis.com/calendar/v3";

/// One page of `GET /users/me/calendarList`.
pub fn calendars_from_json(page: &Value) -> Vec<CalendarListItem> {
    items(page)
        .filter_map(|item| {
            let access = text(item, "accessRole");
            // Free/busy calendars carry no event details to read.
            if access.as_deref() == Some("freeBusyReader") {
                return None;
            }
            Some(CalendarListItem {
                provider: CalendarProviderType::Google,
                id: text(item, "id")?,
                title: text(item, "summaryOverride")
                    .or_else(|| text(item, "summary"))
                    .unwrap_or_default(),
                source: Some("Google".to_string()),
                color: text(item, "backgroundColor"),
                is_primary: Some(flag(item, "primary")),
                can_edit: Some(matches!(access.as_deref(), Some("owner" | "writer"))),
                raw: item.to_string(),
            })
        })
        .collect()
}

/// One page of `GET /calendars/{id}/events?singleEvents=true`.
pub fn events_from_json(calendar_id: &str, page: &Value) -> Vec<CalendarEvent> {
    items(page)
        .filter_map(|item| event_from_json(calendar_id, item))
        .collect()
}

fn event_from_json(calendar_id: &str, item: &Value) -> Option<CalendarEvent> {
    // A cancelled instance of a recurring event only carries originalStartTime.
    let start = item
        .get("start")
        .or_else(|| item.get("originalStartTime"))?;
    let end = item.get("end").unwrap_or(start);
    let (started_at, is_all_day) = time(start)?;
    let (ended_at, _) = time(end)?;

    let description = text(item, "description");
    let location = text(item, "location");
    let provider_link = text(item, "hangoutLink").or_else(|| {
        item.pointer("/conferenceData/entryPoints")?
            .as_array()?
            .iter()
            .find(|entry| entry["entryPointType"] == "video")
            .and_then(|entry| text(entry, "uri"))
    });
    let meeting_link =
        resolve_meeting_link(provider_link, location.as_deref(), description.as_deref());

    let organizer = item.get("organizer").map(|organizer| EventPerson {
        name: text(organizer, "displayName"),
        email: text(organizer, "email"),
        is_current_user: flag(organizer, "self"),
    });
    let attendee_items: Vec<&Value> = item
        .get("attendees")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|attendee| !flag(attendee, "resource"))
        .collect();
    let attendees = attendee_items
        .iter()
        .map(|attendee| EventAttendee {
            name: text(attendee, "displayName"),
            email: text(attendee, "email"),
            is_current_user: flag(attendee, "self"),
            status: attendee_status(attendee),
            role: if flag(attendee, "organizer") {
                AttendeeRole::Chair
            } else if flag(attendee, "optional") {
                AttendeeRole::Optional
            } else {
                AttendeeRole::Required
            },
        })
        .collect();
    let attendance = Some(attendance(item, &attendee_items));
    let recurring_event_id = text(item, "recurringEventId");

    Some(CalendarEvent {
        provider: CalendarProviderType::Google,
        id: text(item, "id")?,
        alias_ids: Vec::new(),
        calendar_id: calendar_id.to_string(),
        external_id: text(item, "iCalUID").unwrap_or_default(),
        title: text(item, "summary").unwrap_or_default(),
        description,
        location,
        url: text(item, "htmlLink"),
        meeting_link,
        started_at,
        ended_at,
        timezone: text(start, "timeZone"),
        is_all_day,
        status: match item["status"].as_str() {
            Some("tentative") => EventStatus::Tentative,
            Some("cancelled") => EventStatus::Cancelled,
            _ => EventStatus::Confirmed,
        },
        organizer,
        attendees,
        attendance,
        has_recurrence_rules: recurring_event_id.is_some(),
        recurring_event_id,
        raw: item.to_string(),
    })
}

// Same rules as the Apple converter: the external organizer counts as accepted once,
// the current user and resources are left out, duplicates count once.
fn attendance(item: &Value, attendees: &[&Value]) -> EventAttendance {
    let organizer = item.get("organizer");
    let external_organizer = organizer.filter(|organizer| !flag(organizer, "self"));

    let self_status = if organizer.is_some_and(|organizer| flag(organizer, "self")) {
        SelfAttendanceStatus::Organizer
    } else if let Some(me) = attendees.iter().find(|attendee| flag(attendee, "self")) {
        match attendee_status(me) {
            AttendeeStatus::Accepted => SelfAttendanceStatus::Accepted,
            AttendeeStatus::Tentative => SelfAttendanceStatus::Tentative,
            AttendeeStatus::Pending => SelfAttendanceStatus::Pending,
            AttendeeStatus::Declined => SelfAttendanceStatus::Declined,
        }
    } else {
        SelfAttendanceStatus::Unknown
    };

    let mut others = AttendanceResponseCounts::default();
    let mut seen = SeenAttendees::default();
    if let Some(organizer) = external_organizer {
        seen.insert(organizer["id"].as_str(), organizer["email"].as_str());
        AttendanceResponse::Accepted.add_to(&mut others);
    }
    for attendee in attendees {
        let is_organizer = flag(attendee, "organizer");
        if flag(attendee, "self")
            || (is_organizer && external_organizer.is_some())
            || !seen.insert(attendee["id"].as_str(), attendee["email"].as_str())
        {
            continue;
        }
        let response = if is_organizer {
            AttendanceResponse::Accepted
        } else {
            match attendee_status(attendee) {
                AttendeeStatus::Accepted => AttendanceResponse::Accepted,
                AttendeeStatus::Tentative => AttendanceResponse::Tentative,
                AttendeeStatus::Pending => AttendanceResponse::Pending,
                AttendeeStatus::Declined => AttendanceResponse::Declined,
            }
        };
        response.add_to(&mut others);
    }

    EventAttendance {
        self_status,
        // Google drops the guest list past its limit and says so with attendeesOmitted.
        roster_status: if flag(item, "attendeesOmitted") {
            AttendanceRosterStatus::Incomplete
        } else {
            AttendanceRosterStatus::Complete
        },
        others,
    }
}

fn attendee_status(attendee: &Value) -> AttendeeStatus {
    match attendee["responseStatus"].as_str() {
        Some("accepted") => AttendeeStatus::Accepted,
        Some("tentative") => AttendeeStatus::Tentative,
        Some("declined") => AttendeeStatus::Declined,
        _ => AttendeeStatus::Pending,
    }
}

/// `{dateTime}` as given, or `{date}` as midnight UTC with the all-day flag.
fn time(value: &Value) -> Option<(String, bool)> {
    if let Some(date_time) = text(value, "dateTime") {
        return Some((date_time, false));
    }
    let date = chrono::NaiveDate::parse_from_str(value["date"].as_str()?, "%Y-%m-%d").ok()?;
    Some((
        date.and_time(chrono::NaiveTime::MIN).and_utc().to_rfc3339(),
        true,
    ))
}

fn items(page: &Value) -> impl Iterator<Item = &Value> {
    page.get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn one(item: Value) -> CalendarEvent {
        let mut events = events_from_json("cal@example.com", &json!({ "items": [item] }));
        assert_eq!(events.len(), 1);
        events.remove(0)
    }

    #[test]
    fn timed_event_with_hangout_link_and_self_declined() {
        let event = one(json!({
            "id": "evt1",
            "iCalUID": "evt1@example.com",
            "status": "confirmed",
            "htmlLink": "https://www.google.com/calendar/event?eid=abc",
            "summary": "Planning",
            "location": "https://zoom.us/j/12345678901",
            "hangoutLink": "https://meet.google.com/abc-defg-hij",
            "start": { "dateTime": "2026-12-10T10:00:00-08:00", "timeZone": "America/Los_Angeles" },
            "end": { "dateTime": "2026-12-10T11:00:00-08:00", "timeZone": "America/Los_Angeles" },
            "organizer": { "email": "host@example.com", "displayName": "Host" },
            "attendees": [
                { "email": "host@example.com", "organizer": true, "responseStatus": "accepted" },
                { "email": "me@example.com", "self": true, "responseStatus": "declined" },
                { "email": "maybe@example.com", "optional": true, "responseStatus": "tentative" },
                { "email": "new@example.com", "responseStatus": "needsAction" },
                { "email": "room@resource.example.com", "resource": true, "responseStatus": "accepted" }
            ]
        }));

        assert_eq!(event.provider, CalendarProviderType::Google);
        assert_eq!(event.external_id, "evt1@example.com");
        assert_eq!(
            event.meeting_link.as_deref(),
            Some("https://meet.google.com/abc-defg-hij")
        );
        assert_eq!(event.started_at, "2026-12-10T10:00:00-08:00");
        assert_eq!(event.timezone.as_deref(), Some("America/Los_Angeles"));
        assert!(!event.is_all_day && !event.has_recurrence_rules);
        assert_eq!(event.status, EventStatus::Confirmed);
        assert!(!event.organizer.unwrap().is_current_user);

        let roles: Vec<_> = event.attendees.iter().map(|a| a.role).collect();
        assert_eq!(
            roles,
            [
                AttendeeRole::Chair,
                AttendeeRole::Required,
                AttendeeRole::Optional,
                AttendeeRole::Required
            ]
        );
        assert_eq!(event.attendees[1].status, AttendeeStatus::Declined);
        assert_eq!(event.attendees[3].status, AttendeeStatus::Pending);

        let attendance = event.attendance.unwrap();
        assert_eq!(attendance.self_status, SelfAttendanceStatus::Declined);
        assert_eq!(attendance.roster_status, AttendanceRosterStatus::Complete);
        assert_eq!(
            attendance.others,
            AttendanceResponseCounts {
                accepted: 1,
                tentative: 1,
                pending: 1,
                declined: 0,
                unknown: 0,
            }
        );
    }

    #[test]
    fn all_day_event_starts_at_midnight_utc() {
        let event = one(json!({
            "id": "evt2",
            "summary": "Offsite",
            "start": { "date": "2026-12-11" },
            "end": { "date": "2026-12-12" },
            "organizer": { "email": "me@example.com", "self": true }
        }));

        assert!(event.is_all_day);
        assert_eq!(event.started_at, "2026-12-11T00:00:00+00:00");
        assert_eq!(event.ended_at, "2026-12-12T00:00:00+00:00");
        assert_eq!(
            event.attendance.unwrap().self_status,
            SelfAttendanceStatus::Organizer
        );
    }

    #[test]
    fn cancelled_recurring_instance_keeps_series_and_original_start() {
        let event = one(json!({
            "id": "series1_20261212T170000Z",
            "status": "cancelled",
            "recurringEventId": "series1",
            "originalStartTime": { "dateTime": "2026-12-12T17:00:00Z" }
        }));

        assert_eq!(event.status, EventStatus::Cancelled);
        assert_eq!(event.recurring_event_id.as_deref(), Some("series1"));
        assert!(event.has_recurrence_rules);
        assert_eq!(event.started_at, "2026-12-12T17:00:00Z");
        assert_eq!(event.title, "");
    }

    #[test]
    fn conference_data_video_entry_is_the_meeting_link() {
        let event = one(json!({
            "id": "evt3",
            "start": { "dateTime": "2026-12-10T10:00:00Z" },
            "end": { "dateTime": "2026-12-10T10:30:00Z" },
            "conferenceData": { "entryPoints": [
                { "entryPointType": "phone", "uri": "tel:+1-555-0100" },
                { "entryPointType": "video", "uri": "https://us02web.zoom.us/j/123456789" }
            ] }
        }));

        assert_eq!(
            event.meeting_link.as_deref(),
            Some("https://us02web.zoom.us/j/123456789")
        );

        let phishing = one(json!({
            "id": "evt4",
            "start": { "dateTime": "2026-12-10T10:00:00Z" },
            "end": { "dateTime": "2026-12-10T10:30:00Z" },
            "conferenceData": { "entryPoints": [
                { "entryPointType": "video", "uri": "https://meet-google.example/login" }
            ] }
        }));
        assert_eq!(phishing.meeting_link, None);
    }

    #[test]
    fn calendar_list_maps_and_skips_free_busy() {
        let calendars = calendars_from_json(&json!({ "items": [
            { "id": "me@example.com", "summary": "Me", "summaryOverride": "Work",
              "backgroundColor": "#9fe1e7", "primary": true, "accessRole": "owner" },
            { "id": "team@example.com", "summary": "Team", "accessRole": "reader" },
            { "id": "busy@example.com", "summary": "Busy", "accessRole": "freeBusyReader" }
        ] }));

        assert_eq!(calendars.len(), 2);
        assert_eq!(calendars[0].title, "Work");
        assert_eq!(calendars[0].source.as_deref(), Some("Google"));
        assert_eq!(calendars[0].color.as_deref(), Some("#9fe1e7"));
        assert_eq!(calendars[0].is_primary, Some(true));
        assert_eq!(calendars[0].can_edit, Some(true));
        assert_eq!(calendars[1].title, "Team");
        assert_eq!(calendars[1].can_edit, Some(false));
        assert_eq!(
            serde_json::to_value(calendars[0].provider).unwrap(),
            "google"
        );
    }
}
