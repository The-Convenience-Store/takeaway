//! Action items as a person sees them: tied to the note they were written in, locked notes left out.

use serde_json::{Value, json};
use sqlx::{QueryBuilder, Sqlite, SqlitePool};

use crate::{ActionItemListRow, SessionActionItemRow};

/// An item mirrored from a memo or a summary has no `session_id` of its own; its note is found
/// through its source.
const FROM_READABLE_NOTES: &str = "
    FROM action_items AS item
    LEFT JOIN session_documents AS summary
      ON item.source_type = 'enhanced_note' AND summary.id = item.source_id
     AND summary.deleted_at IS NULL
    JOIN sessions AS session
      ON session.id = COALESCE(
           CASE item.source_type
             WHEN 'session_raw_note' THEN item.source_id
             WHEN 'enhanced_note' THEN summary.session_id
           END,
           NULLIF(item.session_id, ''), NULLIF(item.source_id, ''))
     AND session.deleted_at IS NULL AND session.locked = 0
    WHERE item.deleted_at IS NULL
";

/// Every action item, open ones first, in the order the Mac's Action items page shows them.
pub async fn list_action_items(pool: &SqlitePool) -> Result<Vec<ActionItemListRow>, sqlx::Error> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT item.id, item.text, item.status, item.due_at,
                COALESCE((SELECT name FROM humans
                          WHERE id = item.assignee_human_id AND deleted_at IS NULL), '')
                  AS assignee_name,
                session.id AS session_id, session.title AS session_title,
                COALESCE(NULLIF(session.started_at, ''), session.created_at) AS session_at",
    );
    query.push(FROM_READABLE_NOTES);
    query.push(
        " ORDER BY item.status IN ('done', 'completed'), item.updated_at DESC, item.id LIMIT 500",
    );
    query.build_query_as().fetch_all(pool).await
}

pub async fn list_note_action_items(
    pool: &SqlitePool,
    session_id: &str,
) -> Result<Vec<SessionActionItemRow>, sqlx::Error> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT item.id, session.id AS session_id, item.source_type, item.source_id,
                item.source_order, item.assignee_human_id, item.status, item.text, item.body_json,
                item.due_at, item.completed_at, item.created_by, item.updated_by,
                item.metadata_json, item.created_at, item.updated_at",
    );
    query.push(FROM_READABLE_NOTES);
    query.push(" AND session.id = ");
    query.push_bind(session_id);
    query.push(" ORDER BY item.source_type, item.source_id, item.source_order, item.id");
    query.build_query_as().fetch_all(pool).await
}

/// Ticks or unticks an item, in the note it came from as well, so the next save of that note does
/// not undo it. `false` when nothing changed: the item is gone, its note is locked, or the note no
/// longer holds it.
pub async fn set_action_item_done(
    pool: &SqlitePool,
    item_id: &str,
    done: bool,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut query = QueryBuilder::<Sqlite>::new("SELECT item.source_type, item.source_id");
    query.push(FROM_READABLE_NOTES);
    query.push(" AND item.id = ");
    query.push_bind(item_id);
    let Some((source_type, source_id)) = query
        .build_query_as::<(String, String)>()
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(false);
    };

    let document = match source_type.as_str() {
        "session_raw_note" => Some(
            "SELECT id, body FROM session_documents
             WHERE session_id = ? AND kind = 'note' AND deleted_at IS NULL
             ORDER BY id = session_id DESC, created_at, id LIMIT 1",
        ),
        "enhanced_note" => {
            Some("SELECT id, body FROM session_documents WHERE id = ? AND deleted_at IS NULL")
        }
        _ => None,
    };
    if let Some(sql) = document {
        let stored = sqlx::query_as::<_, (String, String)>(sql)
            .bind(&source_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some((document_id, mut body)) = stored.and_then(|(id, body)| {
            let body = serde_json::from_str::<Value>(&body).ok()?;
            (body["type"] == "doc").then_some((id, body))
        }) else {
            return Ok(false);
        };
        if !tick_task(&mut body, item_id, done) {
            return Ok(false);
        }
        sqlx::query(
            "UPDATE session_documents
             SET body = ?, body_format = 'prosemirror_json',
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?",
        )
        .bind(body.to_string())
        .bind(document_id)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query(
        "UPDATE action_items
         SET status = ?1,
             completed_at = CASE WHEN ?1 = 'done'
               THEN COALESCE(completed_at, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) END,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?2",
    )
    .bind(status(done))
    .bind(item_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

fn status(done: bool) -> &'static str {
    if done { "done" } else { "todo" }
}

fn tick_task(node: &mut Value, id: &str, done: bool) -> bool {
    if node["type"] == "taskItem" && node["attrs"]["taskId"] == id {
        node["attrs"]["status"] = json!(status(done));
        node["attrs"]["checked"] = json!(done);
        return true;
    }
    // Not `node["content"]`: indexing adds `"content": null` to every text node on the way.
    node.get_mut("content")
        .and_then(Value::as_array_mut)
        .is_some_and(|children| children.iter_mut().any(|child| tick_task(child, id, done)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(checked: bool) -> String {
        let status = status(checked);
        json!({"type": "doc", "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "Kept"}]},
            {"type": "taskList", "content": [
                {"type": "taskItem", "attrs": {"taskId": "other", "status": "todo", "checked": false}},
                {"type": "taskItem", "attrs": {"taskId": "task", "status": status, "checked": checked}},
            ]},
        ]})
        .to_string()
    }

    async fn library() -> takeaway_db_core::Db {
        let db = takeaway_db_core::Db::connect_memory_plain().await.unwrap();
        crate::prepare_schema(&db).await.unwrap();
        for (table, id, session, kind, source_type) in [
            ("memo", "memo", "memo", "note", "session_raw_note"),
            ("sum", "summary", "sum", "summary", "enhanced_note"),
        ] {
            sqlx::query("INSERT INTO sessions (id) VALUES (?)")
                .bind(session)
                .execute(db.pool())
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO session_documents (id, session_id, kind, body_format, body, updated_at)
                 VALUES (?, ?, ?, 'prosemirror_json', ?, 'old')",
            )
            .bind(id)
            .bind(session)
            .bind(kind)
            .bind(note(false).replace("\"task\"", &format!("\"{table}-task\"")))
            .execute(db.pool())
            .await
            .unwrap();
            // As the editor mirrors them: no session id.
            sqlx::query(
                "INSERT INTO action_items (id, source_type, source_id, text) VALUES (?, ?, ?, 'Ship')",
            )
            .bind(format!("{table}-task"))
            .bind(source_type)
            .bind(id)
            .execute(db.pool())
            .await
            .unwrap();
        }
        db
    }

    async fn stored(db: &takeaway_db_core::Db, document: &str) -> (String, String) {
        sqlx::query_as("SELECT body, updated_at FROM session_documents WHERE id = ?")
            .bind(document)
            .fetch_one(db.pool())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_tick_changes_the_item_and_the_note_it_came_from() {
        let db = library().await;
        for (session, document, item) in [
            ("memo", "memo", "memo-task"),
            ("sum", "summary", "sum-task"),
        ] {
            for done in [true, false] {
                assert!(set_action_item_done(db.pool(), item, done).await.unwrap());
                let (body, updated_at) = stored(&db, document).await;
                let expected = note(done).replace("\"task\"", &format!("\"{item}\""));
                assert_eq!(
                    serde_json::from_str::<Value>(&body).unwrap(),
                    serde_json::from_str::<Value>(&expected).unwrap()
                );
                assert_ne!(updated_at, "old");
                let items = list_note_action_items(db.pool(), session).await.unwrap();
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].status, status(done));
                assert_eq!(items[0].completed_at.is_some(), done);
            }
        }
    }

    #[tokio::test]
    async fn the_list_of_all_items_has_open_ones_first_and_nothing_from_a_locked_note() {
        let db = library().await;
        let list = async || {
            let items = list_action_items(db.pool()).await.unwrap();
            items
                .into_iter()
                .map(|item| (item.id, item.session_id, item.status))
                .collect::<Vec<_>>()
        };
        let row = |id: &str, session: &str, status: &str| {
            (id.to_owned(), session.to_owned(), status.to_owned())
        };
        assert!(
            set_action_item_done(db.pool(), "memo-task", true)
                .await
                .unwrap()
        );
        assert_eq!(
            list().await,
            [
                row("sum-task", "sum", "todo"),
                row("memo-task", "memo", "done")
            ]
        );
        sqlx::query("UPDATE sessions SET locked = 1 WHERE id = 'sum'")
            .execute(db.pool())
            .await
            .unwrap();
        assert_eq!(list().await, [row("memo-task", "memo", "done")]);
    }

    #[tokio::test]
    async fn a_tick_that_cannot_reach_the_note_changes_nothing() {
        let db = library().await;
        let before = stored(&db, "memo").await;
        sqlx::query("UPDATE sessions SET locked = 1 WHERE id = 'memo'")
            .execute(db.pool())
            .await
            .unwrap();
        // The summary was rewritten without the task.
        sqlx::query(
            "UPDATE session_documents SET body = '{\"type\":\"doc\"}' WHERE id = 'summary'",
        )
        .execute(db.pool())
        .await
        .unwrap();
        for item in ["memo-task", "sum-task", "missing"] {
            assert!(!set_action_item_done(db.pool(), item, true).await.unwrap());
        }
        assert!(
            list_note_action_items(db.pool(), "memo")
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(stored(&db, "memo").await, before);
        let done: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM action_items WHERE status = 'done'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(done, 0);
    }
}
