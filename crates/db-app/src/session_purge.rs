use sqlx::{Row, Sqlite, Transaction};

use crate::session_audio_ops::session_audio_retention_exempt_setting_id;

pub(crate) const CAPTURE_USAGE_SESSION_PREDICATE: &str = "CASE WHEN json_valid(value_json) THEN
       json_extract(value_json,'$.sessionId')=?1
       AND id='capture_usage:'||?1||':'||json_extract(value_json,'$.transcriptId')
     ELSE 0 END";

pub(crate) fn capture_stop_session_predicate() -> String {
    format!(
        "id IN (SELECT 'capture_stop:'||?1||':'||id FROM transcripts WHERE session_id=?1
          UNION SELECT 'capture_stop:'||?1||':'||json_extract(value_json,'$.transcriptId')
          FROM app_settings WHERE ({CAPTURE_USAGE_SESSION_PREDICATE}))"
    )
}

/// Physical local deletion after the caller has locked the database and
/// verified the exported snapshot.
pub async fn purge_local_session(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
) -> Result<(), sqlx::Error> {
    // Resolve exact owners while transcript rows still exist. Prefix matching
    // would include another session whose ID contains this ID plus a colon.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM app_settings WHERE ({})",
        capture_stop_session_predicate()
    )))
    .bind(id)
    .execute(&mut **tx)
    .await?;
    // Live partials are keyed by transcript, not session. Removing only the
    // final transcript would leave the original words in this journal.
    sqlx::query("DELETE FROM transcript_live_state WHERE transcript_id IN (SELECT id FROM transcripts WHERE session_id=?)")
        .bind(id).execute(&mut **tx).await?;
    // Rows tied to the meeting by a key other than `session_id`. A meeting's chat group shares
    // the meeting's id.
    for statement in [
        "DELETE FROM voiceprint_exemplars WHERE source_session_id=?",
        "DELETE FROM voiceprint_candidates WHERE source_session_id=?",
        "DELETE FROM chat_messages WHERE chat_group_id=?",
        "DELETE FROM chat_groups WHERE id=?",
        "DELETE FROM local_recording_import_jobs WHERE meeting_id=?",
    ] {
        sqlx::query(statement).bind(id).execute(&mut **tx).await?;
    }
    // Only names enumerated by SQLite and quoted as identifiers are used.
    // This includes document history, proposals and local attachment jobs.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_all(&mut **tx)
    .await?;
    for table in tables {
        let quoted = format!("\"{}\"", table.replace('"', "\"\""));
        let columns = sqlx::query(sqlx::AssertSqlSafe(format!("PRAGMA table_info({quoted})")))
            .fetch_all(&mut **tx)
            .await?;
        if columns
            .iter()
            .any(|r| r.get::<String, _>("name") == "session_id")
        {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {quoted} WHERE session_id=?"
            )))
            .bind(id)
            .execute(&mut **tx)
            .await?;
        }
    }
    sqlx::query("DELETE FROM entity_mentions WHERE (source_type='session' AND source_id=?) OR (target_type='session' AND target_id=?)").bind(id).bind(id).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM app_settings WHERE id IN (?, ?)")
        .bind(format!("auto_enhance_pending:{id}"))
        .bind(session_audio_retention_exempt_setting_id(id))
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE id=?")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
