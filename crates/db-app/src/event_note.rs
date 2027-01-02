//! A calendar event's note: the one it already has, or a new one.

use std::collections::HashSet;

use serde_json::{Value, json};
use takeaway_db_execute::{DbExecutor, TransactionStatement};

pub const SERIES_FOLDER_RULES_ID: &str = "auto_add_series_folders";

#[derive(Debug, thiserror::Error)]
pub enum EventNoteError {
    #[error("the event is gone")]
    Conflict,
    #[error("Invalid event participants")]
    Participants,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Database(#[from] takeaway_db_execute::Error),
}

/// A stored folder path as it is shown and compared; empty when it is not a valid one.
pub fn folder_label(path: &str) -> String {
    let normalized = takeaway_fs_format::normalize_folder_path(path.trim()).unwrap_or_default();
    if normalized.encode_utf16().count() > 200
        || normalized
            .split('/')
            .any(|segment| segment.encode_utf16().count() > 80)
    {
        String::new()
    } else {
        normalized
    }
}

/// Valid `{series_id, folder_path}` entries with normalized paths, in stored order.
pub fn parse_series_folder_rules(value: Option<&str>) -> Vec<(String, String)> {
    let Some(Ok(Value::Array(entries))) = value.map(serde_json::from_str::<Value>) else {
        return vec![];
    };
    entries
        .iter()
        .filter_map(|entry| {
            let series = entry["series_id"].as_str().filter(|id| !id.is_empty())?;
            Some((
                series.to_owned(),
                Some(folder_label(entry["folder_path"].as_str()?))
                    .filter(|path| !path.is_empty())?,
            ))
        })
        .collect()
}

fn statement(sql: String, params: Vec<Value>) -> TransactionStatement {
    TransactionStatement {
        sql,
        params,
        expected_rows_affected: None,
    }
}

async fn resolve_event_session(
    executor: &DbExecutor,
    event_id: &str,
    tracking: &str,
    provider: &str,
    calendar_id: &str,
    calendar_tracking_id: &str,
) -> Result<Option<String>, EventNoteError> {
    let rows = executor
        .execute(
            "SELECT id FROM (
                SELECT s.id, 0 AS priority, s.created_at FROM sessions s
                WHERE s.deleted_at IS NULL AND s.event_id = ?1
                UNION ALL
                SELECT s.id, 1 AS priority, s.created_at FROM sessions s
                LEFT JOIN events linked_event ON linked_event.id = s.event_id
                LEFT JOIN calendars linked_cal ON linked_cal.id = COALESCE(
                    NULLIF(linked_event.calendar_id, ''),
                    CASE WHEN json_valid(s.event_json)
                        THEN NULLIF(json_extract(s.event_json, '$.calendar_id'), '')
                    END,
                    ''
                )
                WHERE s.deleted_at IS NULL
                    AND s.external_event_id <> ''
                    AND ?2 <> ''
                    AND s.external_event_id = ?2
                    AND s.external_provider = ?3
                    AND (
                        (?4 <> '' AND COALESCE(
                            NULLIF(linked_event.calendar_id, ''),
                            CASE WHEN json_valid(s.event_json)
                                THEN NULLIF(json_extract(s.event_json, '$.calendar_id'), '')
                            END,
                            ''
                        ) = ?4)
                        OR (
                            ?5 <> ''
                            AND COALESCE(
                                CASE WHEN json_valid(s.event_json)
                                    THEN NULLIF(json_extract(s.event_json, '$.tracking_id_calendar'), '')
                                END,
                                CASE WHEN linked_cal.provider = ?3
                                    THEN NULLIF(linked_cal.tracking_id_calendar, '')
                                END,
                                ''
                            ) = ?5
                        )
                    )
            ) ORDER BY priority, created_at, id LIMIT 1"
                .into(),
            vec![
                json!(event_id),
                json!(tracking),
                json!(provider),
                json!(calendar_id),
                json!(calendar_tracking_id),
            ],
        )
        .await?;
    Ok(rows
        .first()
        .and_then(|row| row["id"].as_str())
        .map(str::to_owned))
}

fn build_event_json(
    event: &Value,
    tracking: &str,
    calendar_id: &str,
    calendar_tracking_id: &str,
) -> Value {
    json!({
        "tracking_id": tracking,
        "calendar_id": calendar_id,
        "tracking_id_calendar": calendar_tracking_id,
        "title": event["title"],
        "started_at": event["started_at"],
        "ended_at": event["ended_at"],
        "is_all_day": event["is_all_day"] == 1,
        "has_recurrence_rules": event["has_recurrence_rules"] == 1,
        "location": event["location"],
        "meeting_link": event["meeting_link"],
        "description": event["description"],
        "recurrence_series_id": event["recurrence_series_id"]
    })
}

#[allow(clippy::too_many_arguments)]
fn event_session_insert_statement(
    id: &str,
    event_json: &Value,
    event_id: &str,
    tracking: &str,
    provider: &str,
    viewer: Option<&str>,
    calendar_id: &str,
    calendar_tracking_id: &str,
) -> TransactionStatement {
    let params = vec![
        json!(id),
        json!(event_json.to_string()),
        json!(event_id),
        json!(tracking),
        json!(provider),
        json!(viewer),
        json!(calendar_id),
        json!(calendar_tracking_id),
    ];
    statement(
            "INSERT INTO sessions(id,owner_user_id,title,started_at,ended_at,event_id,external_event_id,external_provider,series_id,event_json)
                SELECT ?1,COALESCE(NULLIF(?6,''),'00000000-0000-0000-0000-000000000000'),
                    title,started_at,ended_at,id,tracking_id_event,provider,recurrence_series_id,?2
                FROM events WHERE id=?3 AND deleted_at IS NULL
                    AND NOT EXISTS(SELECT 1 FROM sessions WHERE deleted_at IS NULL AND event_id=?3)
                    AND (?4='' OR NOT EXISTS(
                        SELECT 1 FROM sessions s
                        LEFT JOIN events linked_event ON linked_event.id = s.event_id
                        LEFT JOIN calendars linked_cal ON linked_cal.id = COALESCE(
                            NULLIF(linked_event.calendar_id, ''),
                            CASE WHEN json_valid(s.event_json)
                                THEN NULLIF(json_extract(s.event_json, '$.calendar_id'), '')
                            END,
                            ''
                        )
                        WHERE s.deleted_at IS NULL
                            AND s.external_event_id <> ''
                            AND s.external_event_id = ?4
                            AND s.external_provider = ?5
                            AND (
                                (?7 <> '' AND COALESCE(
                                    NULLIF(linked_event.calendar_id, ''),
                                    CASE WHEN json_valid(s.event_json)
                                        THEN NULLIF(json_extract(s.event_json, '$.calendar_id'), '')
                                    END,
                                    ''
                                ) = ?7)
                                OR (
                                    ?8 <> ''
                                    AND COALESCE(
                                        CASE WHEN json_valid(s.event_json)
                                            THEN NULLIF(json_extract(s.event_json, '$.tracking_id_calendar'), '')
                                        END,
                                        CASE WHEN linked_cal.provider = ?5
                                            THEN NULLIF(linked_cal.tracking_id_calendar, '')
                                        END,
                                        ''
                                    ) = ?8
                                )
                            )
                    ))"
            .into(),
        params,
    )
}

async fn event_session_follow_up_statements(
    executor: &DbExecutor,
    session_id: &str,
    event: &Value,
    participants: &[Value],
    apply_series_folder: bool,
) -> Result<Vec<TransactionStatement>, EventNoteError> {
    let mut statements = Vec::new();
    let series = event["recurrence_series_id"].as_str().unwrap_or("");
    if apply_series_folder && !series.is_empty() {
        let rules = executor
            .execute(
                "SELECT value_json FROM app_settings WHERE id = ?".into(),
                vec![json!(SERIES_FOLDER_RULES_ID)],
            )
            .await?;
        let rules =
            parse_series_folder_rules(rules.first().and_then(|row| row["value_json"].as_str()));
        // The last rule of a series wins.
        if let Some((_, folder)) = rules.iter().rev().find(|(id, _)| id == series) {
            statements.push(statement(
                "UPDATE sessions SET folder_path=?1, updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=?2 AND EXISTS(SELECT 1 FROM folders WHERE path=?1 AND deleted_at IS NULL)".into(),
                vec![json!(folder), json!(session_id)],
            ));
        }
    }
    let mut emails = HashSet::new();
    for person in participants {
        if person["is_current_user"] == true {
            continue;
        }
        let email = person["email"].as_str().unwrap_or("").trim().to_lowercase();
        if email.is_empty() || !emails.insert(email.clone()) {
            continue;
        }
        let human = uuid::Uuid::new_v4().to_string();
        let name = person["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .unwrap_or(&email);
        statements.push(statement(
            "INSERT INTO humans(id,owner_user_id,name,email) SELECT ?1,owner_user_id,?2,?3 FROM sessions WHERE id=?4 AND NOT EXISTS(SELECT 1 FROM humans WHERE lower(email)=?3 AND deleted_at IS NULL)".into(),
            vec![json!(human), json!(name), json!(email), json!(session_id)],
        ));
        statements.push(statement(
            "INSERT INTO session_participants(id,owner_user_id,session_id,human_id,display_name,email,source)
                SELECT ?1,s.owner_user_id,s.id,h.id,?2,?3,'auto' FROM sessions s JOIN humans h ON lower(h.email)=?3 AND h.deleted_at IS NULL
                WHERE s.id=?4 AND h.id IS NOT s.owner_user_id
                AND NOT EXISTS(SELECT 1 FROM humans owner WHERE owner.id=s.owner_user_id AND lower(owner.email)=?3 AND owner.deleted_at IS NULL)
                AND NOT EXISTS(SELECT 1 FROM session_participants p WHERE p.session_id=s.id AND p.deleted_at IS NULL AND (p.human_id=h.id OR lower(p.email)=?3))
                ORDER BY h.id LIMIT 1".into(),
            vec![
                json!(uuid::Uuid::new_v4().to_string()),
                json!(name),
                json!(email),
                json!(session_id),
            ],
        ));
    }
    Ok(statements)
}

async fn load_event(executor: &DbExecutor, event_id: &str) -> Result<Value, EventNoteError> {
    let rows = executor
            .execute(
                "SELECT e.*, COALESCE(c.tracking_id_calendar, '') AS calendar_tracking_id FROM events e LEFT JOIN calendars c ON c.id = e.calendar_id WHERE e.id=? AND e.deleted_at IS NULL".into(),
                vec![json!(event_id)],
            )
            .await?;
    rows.into_iter().next().ok_or(EventNoteError::Conflict)
}

/// The note an event already has. It can be locked.
pub async fn find_event_note(
    executor: &DbExecutor,
    event_id: &str,
) -> Result<Option<String>, EventNoteError> {
    let event = load_event(executor, event_id).await?;
    let field = |key: &str| event[key].as_str().unwrap_or("");
    resolve_event_session(
        executor,
        event_id,
        field("tracking_id_event"),
        field("provider"),
        field("calendar_id"),
        field("calendar_tracking_id"),
    )
    .await
}

/// Finds the event's note, or makes it with the people invited; `on_create` runs only for a new
/// one. The note can be locked: a caller that has not unlocked it must not show it.
pub async fn open_event_note(
    executor: &DbExecutor,
    event_id: &str,
    viewer: Option<&str>,
    on_create: impl FnOnce(),
) -> Result<String, EventNoteError> {
    let event = load_event(executor, event_id).await?;
    let event = &event;
    let participants: Value =
        serde_json::from_str(event["participants_json"].as_str().unwrap_or("[]"))?;
    let participants = participants
        .as_array()
        .ok_or(EventNoteError::Participants)?;
    let id = uuid::Uuid::new_v4().to_string();
    let tracking = event["tracking_id_event"].as_str().unwrap_or("");
    let provider = event["provider"].as_str().unwrap_or("");
    let calendar_id = event["calendar_id"].as_str().unwrap_or("");
    let calendar_tracking_id = event["calendar_tracking_id"].as_str().unwrap_or("");
    let event_json = build_event_json(event, tracking, calendar_id, calendar_tracking_id);
    executor.execute_transaction(
            vec![
                event_session_insert_statement(
                    &id,
                    &event_json,
                    event_id,
                    tracking,
                    provider,
                    viewer,
                    calendar_id,
                    calendar_tracking_id,
                ),
                statement("INSERT INTO session_documents(id,session_id,kind,body_format,body,created_by,updated_by) SELECT id,id,'note','prosemirror_json','{\"type\":\"doc\",\"content\":[{\"type\":\"paragraph\"}]}',owner_user_id,owner_user_id FROM sessions WHERE id=?".into(), vec![json!(id)]),
            ],
        )
        .await?;
    let created = id;
    let id = resolve_event_session(
        executor,
        event_id,
        tracking,
        provider,
        calendar_id,
        calendar_tracking_id,
    )
    .await?
    .ok_or(EventNoteError::Conflict)?;
    // A new note of a recurring meeting goes into the series' auto-add folder, if it exists.
    if id == created {
        on_create();
    }
    let statements =
        event_session_follow_up_statements(executor, &id, event, participants, id == created)
            .await?;
    executor.execute_transaction(statements).await?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[tokio::test]
    async fn an_event_has_one_note_and_each_person_once() {
        let db = takeaway_db_core::Db::connect_memory_plain().await.unwrap();
        crate::prepare_schema(&db).await.unwrap();
        let executor = DbExecutor::new(Arc::new(db));
        let run = |sql: &str| executor.execute(sql.into(), vec![]);
        for sql in [
            r#"INSERT INTO events(id,title,started_at,ended_at,recurrence_series_id,participants_json) VALUES ('event','Planning','2026-09-21T10:00:00Z','2026-09-21T11:00:00Z','series','[{"email":"me@example.com","is_current_user":true},{"email":"person@example.com","name":"Person"},{"email":"PERSON@example.com"}]')"#,
            "INSERT INTO folders(id,path) VALUES ('f','Weekly')",
            r#"INSERT INTO app_settings(id,value_json) VALUES ('auto_add_series_folders','[{"series_id":"series","folder_path":"Old"},{"series_id":"series","folder_path":" Weekly/ "}]')"#,
        ] {
            run(sql).await.unwrap();
        }
        let mut created = 0;
        let first = open_event_note(&executor, "event", None, || created += 1)
            .await
            .unwrap();
        let again = open_event_note(&executor, "event", None, || created += 1)
            .await
            .unwrap();
        assert_eq!((&first, created), (&again, 1));
        assert_eq!(
            run("SELECT folder_path FROM sessions").await.unwrap(),
            [json!({"folder_path": "Weekly"})]
        );
        let people = "SELECT email FROM humans WHERE email <> ''";
        let invited = "SELECT email FROM session_participants";
        for sql in [people, invited] {
            assert_eq!(
                run(sql).await.unwrap(),
                [json!({"email": "person@example.com"})]
            );
        }

        // A deleted note stays deleted: the event gets a new one.
        run("UPDATE sessions SET deleted_at = '2026-09-22T00:00:00Z'")
            .await
            .unwrap();
        let new = open_event_note(&executor, "event", None, || created += 1)
            .await
            .unwrap();
        assert_ne!(new, first);
        assert_eq!(created, 2);
        assert_eq!(
            run("SELECT id FROM sessions WHERE deleted_at IS NULL")
                .await
                .unwrap(),
            [json!({"id": new})]
        );
        assert_eq!(run(people).await.unwrap().len(), 1);
        let gone = open_event_note(&executor, "gone", None, || ()).await;
        assert!(matches!(gone, Err(EventNoteError::Conflict)));
    }
}
