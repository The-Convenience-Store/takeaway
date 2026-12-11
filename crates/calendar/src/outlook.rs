//! Microsoft Graph calendar JSON to the shared calendar types. The app does the HTTP.

use serde_json::Value;
use takeaway_calendar_interface::{
    AttendanceResponseCounts, AttendanceRosterStatus, AttendeeRole, AttendeeStatus, CalendarEvent,
    CalendarListItem, CalendarProviderType, EventAttendance, EventAttendee, EventPerson,
    EventStatus, SelfAttendanceStatus,
};

use crate::convert::{AttendanceResponse, SeenAttendees, resolve_meeting_link};

pub const API: &str = "https://graph.microsoft.com/v1.0";

/// One page of `GET /me/calendars`.
pub fn calendars_from_json(page: &Value) -> Vec<CalendarListItem> {
    items(page)
        .filter_map(|item| {
            Some(CalendarListItem {
                provider: CalendarProviderType::Outlook,
                id: text(item, "id")?,
                title: text(item, "name").unwrap_or_default(),
                source: Some("Outlook".to_string()),
                color: text(item, "hexColor"),
                is_primary: Some(flag(item, "isDefaultCalendar")),
                can_edit: Some(flag(item, "canEdit")),
                raw: item.to_string(),
            })
        })
        .collect()
}

/// One page of `GET /me/calendars/{id}/calendarView`, asked for in UTC.
pub fn events_from_json(calendar_id: &str, page: &Value) -> Vec<CalendarEvent> {
    items(page)
        .filter_map(|item| event_from_json(calendar_id, item))
        .collect()
}

fn event_from_json(calendar_id: &str, item: &Value) -> Option<CalendarEvent> {
    let is_all_day = flag(item, "isAllDay");
    let start = item.get("start")?;
    let started_at = time(start, is_all_day)?;
    let ended_at = time(item.get("end").unwrap_or(start), is_all_day)?;

    let location = item
        .pointer("/location/displayName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let body = item.pointer("/body/content").and_then(Value::as_str);
    let provider_link = item
        .pointer("/onlineMeeting/joinUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| text(item, "onlineMeetingUrl"));
    let meeting_link = resolve_meeting_link(provider_link, location.as_deref(), body);

    let is_organizer = flag(item, "isOrganizer");
    let organizer = item
        .pointer("/organizer/emailAddress")
        .map(|organizer| EventPerson {
            name: text(organizer, "name"),
            email: text(organizer, "address"),
            is_current_user: is_organizer,
        });
    let organizer_email = organizer.as_ref().and_then(|o| o.email.clone());
    let attendee_items: Vec<&Value> = item
        .get("attendees")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|attendee| attendee["type"] != "resource")
        .collect();
    let attendees = attendee_items
        .iter()
        .map(|attendee| {
            let email = attendee
                .pointer("/emailAddress/address")
                .and_then(Value::as_str)
                .map(str::to_string);
            EventAttendee {
                name: attendee
                    .pointer("/emailAddress/name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                is_current_user: false,
                status: attendee_status(attendee.pointer("/status/response")),
                role: if email.is_some() && email == organizer_email {
                    AttendeeRole::Chair
                } else if attendee["type"] == "optional" {
                    AttendeeRole::Optional
                } else {
                    AttendeeRole::Required
                },
                email,
            }
        })
        .collect();
    let attendance = Some(attendance(
        item,
        is_organizer,
        organizer_email.as_deref(),
        &attendee_items,
    ));
    let recurring_event_id = text(item, "seriesMasterId");

    Some(CalendarEvent {
        provider: CalendarProviderType::Outlook,
        id: text(item, "id")?,
        alias_ids: Vec::new(),
        calendar_id: calendar_id.to_string(),
        external_id: text(item, "iCalUId").unwrap_or_default(),
        title: text(item, "subject").unwrap_or_default(),
        description: text(item, "bodyPreview"),
        location,
        url: text(item, "webLink"),
        meeting_link,
        started_at,
        ended_at,
        timezone: text(start, "timeZone"),
        is_all_day,
        status: if flag(item, "isCancelled") {
            EventStatus::Cancelled
        } else {
            EventStatus::Confirmed
        },
        organizer,
        attendees,
        attendance,
        has_recurrence_rules: recurring_event_id.is_some()
            || matches!(item["type"].as_str(), Some("occurrence" | "exception")),
        recurring_event_id,
        raw: item.to_string(),
    })
}

// Same rules as Google: the external organizer counts as accepted once, resources are left out,
// duplicates count once.
fn attendance(
    item: &Value,
    is_organizer: bool,
    organizer_email: Option<&str>,
    attendees: &[&Value],
) -> EventAttendance {
    let self_status = if is_organizer {
        SelfAttendanceStatus::Organizer
    } else {
        match item
            .pointer("/responseStatus/response")
            .and_then(Value::as_str)
        {
            Some("accepted" | "organizer") => SelfAttendanceStatus::Accepted,
            Some("tentativelyAccepted") => SelfAttendanceStatus::Tentative,
            Some("declined") => SelfAttendanceStatus::Declined,
            Some("notResponded") => SelfAttendanceStatus::Pending,
            _ => SelfAttendanceStatus::Unknown,
        }
    };

    let mut others = AttendanceResponseCounts::default();
    let mut seen = SeenAttendees::default();
    if !is_organizer && organizer_email.is_some() {
        seen.insert(None, organizer_email);
        AttendanceResponse::Accepted.add_to(&mut others);
    }
    for attendee in attendees {
        let email = attendee
            .pointer("/emailAddress/address")
            .and_then(Value::as_str);
        if !seen.insert(None, email) {
            continue;
        }
        let response = match attendee_status(attendee.pointer("/status/response")) {
            AttendeeStatus::Accepted => AttendanceResponse::Accepted,
            AttendeeStatus::Tentative => AttendanceResponse::Tentative,
            AttendeeStatus::Pending => AttendanceResponse::Pending,
            AttendeeStatus::Declined => AttendanceResponse::Declined,
        };
        response.add_to(&mut others);
    }

    EventAttendance {
        self_status,
        // Graph doesn't mark which attendee is the person, so their own answer may be counted
        // among the others; the roster can't back an everyone-else-declined check.
        roster_status: AttendanceRosterStatus::Unknown,
        others,
    }
}

fn attendee_status(response: Option<&Value>) -> AttendeeStatus {
    match response.and_then(Value::as_str) {
        Some("accepted" | "organizer") => AttendeeStatus::Accepted,
        Some("tentativelyAccepted") => AttendeeStatus::Tentative,
        Some("declined") => AttendeeStatus::Declined,
        _ => AttendeeStatus::Pending,
    }
}

/// Graph's `{dateTime, timeZone}` with no offset. The app asks for UTC, so it is read as UTC.
/// All-day events become midnight UTC of their date, like Google's.
fn time(value: &Value, is_all_day: bool) -> Option<String> {
    let date_time =
        chrono::NaiveDateTime::parse_from_str(value["dateTime"].as_str()?, "%Y-%m-%dT%H:%M:%S%.f")
            .ok()?;
    let date_time = if is_all_day {
        date_time.date().and_time(chrono::NaiveTime::MIN)
    } else {
        date_time
    };
    Some(date_time.and_utc().to_rfc3339())
}

fn items(page: &Value) -> impl Iterator<Item = &Value> {
    page.get("value")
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
        let mut events = events_from_json("AAMkAD-cal", &json!({ "value": [item] }));
        assert_eq!(events.len(), 1);
        events.remove(0)
    }

    #[test]
    fn timed_online_meeting_with_attendees() {
        let event = one(json!({
            "@odata.etag": "W/\"abc\"",
            "id": "AAMkAD-evt1",
            "iCalUId": "040000008200E00074C5B7101A82E008",
            "subject": "Planning",
            "bodyPreview": "Agenda for the week",
            "body": { "contentType": "html", "content": "<html><body>Agenda</body></html>" },
            "start": { "dateTime": "2026-12-10T18:00:00.0000000", "timeZone": "UTC" },
            "end": { "dateTime": "2026-12-10T19:00:00.0000000", "timeZone": "UTC" },
            "location": { "displayName": "Room 4" },
            "isAllDay": false,
            "isCancelled": false,
            "isOrganizer": false,
            "isOnlineMeeting": true,
            "onlineMeetingProvider": "teamsForBusiness",
            "onlineMeeting": { "joinUrl": "https://teams.microsoft.com/l/meetup-join/abc" },
            "onlineMeetingUrl": null,
            "type": "singleInstance",
            "seriesMasterId": null,
            "webLink": "https://outlook.office365.com/owa/?itemid=abc",
            "responseStatus": { "response": "tentativelyAccepted", "time": "2026-12-09T10:00:00Z" },
            "organizer": { "emailAddress": { "name": "Host", "address": "host@example.com" } },
            "attendees": [
                { "type": "required", "status": { "response": "none" },
                  "emailAddress": { "name": "Host", "address": "host@example.com" } },
                { "type": "required", "status": { "response": "accepted" },
                  "emailAddress": { "name": "Ana", "address": "ana@example.com" } },
                { "type": "optional", "status": { "response": "declined" },
                  "emailAddress": { "name": "Bo", "address": "bo@example.com" } },
                { "type": "resource", "status": { "response": "accepted" },
                  "emailAddress": { "name": "Room 4", "address": "room4@example.com" } }
            ]
        }));

        assert_eq!(event.provider, CalendarProviderType::Outlook);
        assert_eq!(event.id, "AAMkAD-evt1");
        assert_eq!(event.calendar_id, "AAMkAD-cal");
        assert_eq!(event.external_id, "040000008200E00074C5B7101A82E008");
        assert_eq!(event.title, "Planning");
        assert_eq!(event.description.as_deref(), Some("Agenda for the week"));
        assert_eq!(event.location.as_deref(), Some("Room 4"));
        assert_eq!(
            event.meeting_link.as_deref(),
            Some("https://teams.microsoft.com/l/meetup-join/abc")
        );
        assert_eq!(event.started_at, "2026-12-10T18:00:00+00:00");
        assert_eq!(event.ended_at, "2026-12-10T19:00:00+00:00");
        assert!(!event.is_all_day && !event.has_recurrence_rules);
        assert_eq!(event.status, EventStatus::Confirmed);
        assert!(!event.organizer.unwrap().is_current_user);

        assert_eq!(event.attendees.len(), 3);
        let roles: Vec<_> = event.attendees.iter().map(|a| a.role).collect();
        assert_eq!(
            roles,
            [
                AttendeeRole::Chair,
                AttendeeRole::Required,
                AttendeeRole::Optional
            ]
        );
        assert_eq!(event.attendees[1].email.as_deref(), Some("ana@example.com"));
        assert_eq!(event.attendees[1].name.as_deref(), Some("Ana"));
        assert_eq!(event.attendees[2].status, AttendeeStatus::Declined);

        let attendance = event.attendance.unwrap();
        assert_eq!(attendance.self_status, SelfAttendanceStatus::Tentative);
        assert_eq!(attendance.roster_status, AttendanceRosterStatus::Unknown);
        assert_eq!(
            attendance.others,
            AttendanceResponseCounts {
                accepted: 2,
                tentative: 0,
                pending: 0,
                declined: 1,
                unknown: 0,
            }
        );
    }

    #[test]
    fn all_day_event_starts_at_midnight_utc() {
        let event = one(json!({
            "id": "evt2",
            "subject": "Offsite",
            "isAllDay": true,
            "isOrganizer": true,
            "start": { "dateTime": "2026-12-11T00:00:00.0000000", "timeZone": "UTC" },
            "end": { "dateTime": "2026-12-12T00:00:00.0000000", "timeZone": "UTC" },
            "organizer": { "emailAddress": { "name": "Me", "address": "me@example.com" } }
        }));

        assert!(event.is_all_day);
        assert_eq!(event.started_at, "2026-12-11T00:00:00+00:00");
        assert_eq!(event.ended_at, "2026-12-12T00:00:00+00:00");
        assert!(event.organizer.unwrap().is_current_user);
        assert_eq!(
            event.attendance.unwrap().self_status,
            SelfAttendanceStatus::Organizer
        );
    }

    #[test]
    fn cancelled_occurrence_keeps_its_series_and_the_legacy_link() {
        let event = one(json!({
            "id": "evt3",
            "subject": "Weekly",
            "isCancelled": true,
            "type": "occurrence",
            "seriesMasterId": "series1",
            "onlineMeetingUrl": "https://teams.live.com/meet/9876",
            "start": { "dateTime": "2026-12-12T17:00:00.0000000", "timeZone": "UTC" },
            "end": { "dateTime": "2026-12-12T17:30:00.0000000", "timeZone": "UTC" }
        }));

        assert_eq!(event.status, EventStatus::Cancelled);
        assert_eq!(event.recurring_event_id.as_deref(), Some("series1"));
        assert!(event.has_recurrence_rules);
        assert_eq!(
            event.meeting_link.as_deref(),
            Some("https://teams.live.com/meet/9876")
        );
    }

    #[test]
    fn meeting_link_falls_back_to_the_body() {
        let event = one(json!({
            "id": "evt4",
            "body": { "contentType": "html",
                      "content": "<p>Join <a href=\"https://zoom.us/j/12345678901\">here</a></p>" },
            "start": { "dateTime": "2026-12-10T10:00:00.0000000", "timeZone": "UTC" },
            "end": { "dateTime": "2026-12-10T10:30:00.0000000", "timeZone": "UTC" }
        }));

        assert_eq!(
            event.meeting_link.as_deref(),
            Some("https://zoom.us/j/12345678901")
        );
    }

    #[test]
    fn calendar_list_maps_graph_fields() {
        let calendars = calendars_from_json(&json!({
            "@odata.context": "https://graph.microsoft.com/v1.0/$metadata#me/calendars",
            "value": [
                { "id": "AAMkAD-cal", "name": "Calendar", "color": "auto", "hexColor": "#4f81bd",
                  "isDefaultCalendar": true, "canEdit": true,
                  "owner": { "name": "Me", "address": "me@example.com" } },
                { "id": "AAMkAD-hol", "name": "Holidays", "color": "auto", "hexColor": "",
                  "isDefaultCalendar": false, "canEdit": false }
            ]
        }));

        assert_eq!(calendars.len(), 2);
        assert_eq!(calendars[0].title, "Calendar");
        assert_eq!(calendars[0].source.as_deref(), Some("Outlook"));
        assert_eq!(calendars[0].color.as_deref(), Some("#4f81bd"));
        assert_eq!(calendars[0].is_primary, Some(true));
        assert_eq!(calendars[0].can_edit, Some(true));
        assert_eq!(calendars[1].color, None);
        assert_eq!(calendars[1].is_primary, Some(false));
        assert_eq!(
            serde_json::to_value(calendars[0].provider).unwrap(),
            "outlook"
        );
    }
}
