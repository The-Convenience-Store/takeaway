//! Takes a purged meeting out of the other chats that used it: each turn that was written from
//! the meeting goes, a search hit that nothing read is dropped, and the rest of the chat stays.

use serde_json::Value;
use sqlx::{Sqlite, Transaction};

/// What a list or date search says about a meeting without handing over any of its text.
const BARE_HIT: [&str; 8] = [
    "id",
    "meeting_id",
    "session_id",
    "title",
    "created_at",
    "date",
    "score",
    "started_at",
];

#[derive(sqlx::FromRow, Clone)]
struct Message {
    id: String,
    role: String,
    content: String,
    parts_json: String,
    metadata_json: String,
}

pub(crate) async fn purge_from_chats(
    tx: &mut Transaction<'_, Sqlite>,
    meeting: &str,
) -> Result<(), sqlx::Error> {
    if meeting.is_empty() {
        return Ok(());
    }
    let groups: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT chat_group_id FROM chat_messages WHERE chat_group_id <> ?1 AND instr(metadata_json || parts_json, ?1) > 0",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await?;
    for group in groups {
        let messages: Vec<Message> = sqlx::query_as(
            "SELECT id, role, content, parts_json, metadata_json FROM chat_messages WHERE chat_group_id = ? ORDER BY created_at, rowid",
        )
        .bind(&group)
        .fetch_all(&mut **tx)
        .await?;
        let mut first_question = None;
        let mut lost_a_turn = false;
        // Set from a turn written from the meeting until one with a note of its own.
        // shortcut: a later turn about another note that quotes the answer stays; its words
        // can't be told apart from that note's.
        let mut follows_it = false;
        // A turn is a question and everything answered to it.
        for turn in messages.chunk_by(|_, next| next.role != "user") {
            let mut kept = turn.to_vec();
            follows_it &= !has_own_note(turn);
            if !follows_it
                && kept
                    .iter_mut()
                    .all(|message| drop_hits(message, turn, meeting))
            {
                for message in &kept {
                    sqlx::query("UPDATE chat_messages SET parts_json = ? WHERE id = ?")
                        .bind(&message.parts_json)
                        .bind(&message.id)
                        .execute(&mut **tx)
                        .await?;
                }
                first_question = first_question.or_else(|| {
                    turn.iter()
                        .find(|m| m.role == "user")
                        .map(|m| m.content.clone())
                });
            } else {
                lost_a_turn = true;
                follows_it = true;
                for message in turn {
                    sqlx::query("DELETE FROM chat_messages WHERE id = ?")
                        .bind(&message.id)
                        .execute(&mut **tx)
                        .await?;
                }
            }
        }
        if lost_a_turn {
            // The chat's title may have come from a question that is gone.
            sqlx::query("UPDATE chat_groups SET title = substr(?, 1, 80) WHERE id = ?")
                .bind(first_question.clone().unwrap_or_default())
                .bind(&group)
                .execute(&mut **tx)
                .await?;
            sqlx::query("DELETE FROM chat_groups WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM chat_messages WHERE chat_group_id = ?1)")
                .bind(&group)
                .execute(&mut **tx)
                .await?;
        }
    }
    Ok(())
}

/// The note open or attached when it was asked, or one a tool was pointed at.
fn has_own_note(turn: &[Message]) -> bool {
    turn.iter().any(|message| {
        ["\"contextSession\"", "\"sessionId\""]
            .iter()
            .any(|key| message.metadata_json.contains(key))
            || ["\"meeting_id\"", "\"session_id\""]
                .iter()
                .any(|key| message.parts_json.contains(key))
    })
}

/// Removes the meeting's bare search hits from `message`. False when it names the meeting in any
/// other way, so the whole turn was written from it.
fn drop_hits(message: &mut Message, turn: &[Message], meeting: &str) -> bool {
    if message.metadata_json.contains(meeting) {
        return false;
    }
    if !message.parts_json.contains(meeting) {
        return true;
    }
    let Ok(mut parts) = serde_json::from_str::<Value>(&message.parts_json) else {
        return false;
    };
    for part in parts.as_array_mut().into_iter().flatten() {
        if let Some(output) = part.get_mut("output") {
            prune(output, turn, meeting);
        }
    }
    message.parts_json = parts.to_string();
    !message.parts_json.contains(meeting)
}

fn prune(value: &mut Value, turn: &[Message], meeting: &str) {
    match value {
        Value::Array(items) => {
            items.retain(|item| !unread_hit(item, turn, meeting));
            items.iter_mut().for_each(|item| prune(item, turn, meeting));
        }
        Value::Object(object) => object
            .values_mut()
            .for_each(|item| prune(item, turn, meeting)),
        _ => {}
    }
}

fn unread_hit(item: &Value, turn: &[Message], meeting: &str) -> bool {
    let Some(hit) = item.as_object() else {
        return false;
    };
    let is_it = ["id", "meeting_id", "session_id"]
        .iter()
        .any(|key| hit.get(*key).and_then(Value::as_str) == Some(meeting));
    let bare = hit.iter().all(|(key, value)| {
        BARE_HIT.contains(&key.as_str()) || value.is_null() || value.as_str() == Some("")
    });
    // An answer that names it by title was written from the hit.
    let named = hit
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.trim().is_empty())
        .is_some_and(|title| {
            turn.iter()
                .any(|message| message.role != "user" && message.content.contains(title))
        });
    is_it && bare && !named
}

#[cfg(test)]
mod tests {
    use super::*;
    use takeaway_db_core::Db;

    #[tokio::test]
    async fn only_the_turns_written_from_the_meeting_leave_a_chat() {
        let db = Db::connect_memory_plain().await.unwrap();
        crate::prepare_schema(&db).await.unwrap();
        let pool = db.pool();
        sqlx::query("INSERT INTO chat_groups (id, title) VALUES ('general', 'About Zebra plans'), ('emptied', 'Zebra')")
            .execute(pool)
            .await
            .unwrap();
        for (id, group, role, content, parts, metadata) in [
            // Read by a tool, then answered.
            ("q1", "general", "user", "About Zebra plans", "[]", "{}"),
            (
                "a1",
                "general",
                "assistant",
                "ZEBRA-SECRET",
                r#"[{"type":"tool-get_meeting","input":{"meeting_id":"gone"},"output":{"id":"gone","summary":"ZEBRA-NOTE"}}]"#,
                "{}",
            ),
            // A follow-up with no note of its own, repeating the answer.
            ("q1b", "general", "user", "Say that again", "[]", "{}"),
            (
                "a1b",
                "general",
                "assistant",
                "ZEBRA-SECRET again",
                "[]",
                "{}",
            ),
            // Open beside the question.
            (
                "q2",
                "general",
                "user",
                "What now?",
                "[]",
                r#"{"contextSession":"gone"}"#,
            ),
            ("a2", "general", "assistant", "ZEBRA-ANSWER", "[]", "{}"),
            // The other note's turn, with a search that only listed the purged one.
            (
                "q3",
                "general",
                "user",
                "Otter status?",
                "[]",
                r#"{"contextSession":"kept"}"#,
            ),
            (
                "a3",
                "general",
                "assistant",
                "Otter is fine.",
                r#"[{"type":"tool-search_meetings","output":{"results":[{"id":"gone","title":"Zebra","excerpt":""},{"id":"kept","title":"Otter","excerpt":""}]}}]"#,
                "{}",
            ),
            (
                "q4",
                "emptied",
                "user",
                "Zebra?",
                "[]",
                r#"{"contextRefs":[{"kind":"session","sessionId":"gone"}]}"#,
            ),
        ] {
            sqlx::query("INSERT INTO chat_messages (id, chat_group_id, role, content, parts_json, metadata_json) VALUES (?, ?, ?, ?, ?, ?)")
                .bind(id).bind(group).bind(role).bind(content).bind(parts).bind(metadata)
                .execute(pool)
                .await
                .unwrap();
        }
        let mut tx = pool.begin().await.unwrap();
        purge_from_chats(&mut tx, "gone").await.unwrap();
        tx.commit().await.unwrap();

        let left: Vec<String> = sqlx::query_scalar("SELECT id FROM chat_messages ORDER BY id")
            .fetch_all(pool)
            .await
            .unwrap();
        assert_eq!(left, ["a3", "q3"]);
        let titles: Vec<String> = sqlx::query_scalar("SELECT title FROM chat_groups")
            .fetch_all(pool)
            .await
            .unwrap();
        assert_eq!(titles, ["Otter status?"]);
        let parts: String =
            sqlx::query_scalar("SELECT parts_json FROM chat_messages WHERE id = 'a3'")
                .fetch_one(pool)
                .await
                .unwrap();
        assert!(!parts.contains("gone") && parts.contains("Otter"));
    }
}
