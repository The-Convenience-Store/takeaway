use sqlx::SqliteConnection;

pub const USAGE_METADATA_LIMIT: usize = 20_000;

#[derive(sqlx::FromRow)]
pub struct UsageSettingRow {
    pub id: String,
    pub value_json: String,
}

/// Only capture clocks and their measurement ledger; never notes, transcripts,
/// attendee fields, provider configuration or lifecycle markers' raw memo.
pub async fn list_usage_setting_rows(
    conn: &mut SqliteConnection,
) -> Result<Vec<UsageSettingRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT substr(id,1,1100) AS id, substr(value_json,1,2049) AS value_json FROM app_settings
         WHERE id GLOB 'capture_usage:*' OR id GLOB 'capture_stop:*'
         ORDER BY id LIMIT ?",
    )
    .bind((USAGE_METADATA_LIMIT + 1) as i64)
    .fetch_all(&mut *conn)
    .await
}

pub async fn count_usage_pending_sessions(
    conn: &mut SqliteConnection,
    until_ms: i64,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM (
          SELECT substr(id,length('capture_lifecycle_pending:')+1) AS session_id
          FROM app_settings
          WHERE id GLOB 'capture_lifecycle_pending:*'
            AND CASE WHEN json_valid(value_json) THEN
              CASE WHEN json_type(value_json,'$.startedAt') IN ('integer','real') THEN
                COALESCE(json_extract(value_json,'$.startedAt') < ?,1)
                ELSE 1 END
              ELSE 1 END
          UNION
          SELECT substr(id,length('capture_audio_saved:')+1) AS session_id
          FROM app_settings WHERE id GLOB 'capture_audio_saved:*'
        )",
    )
    .bind(until_ms)
    .fetch_one(&mut *conn)
    .await
}

/// Sessions with a capture in the window that has no `capture_usage` record.
/// Malformed usage records are reported separately as invalid metadata.
pub async fn list_unmeasured_session_candidates(
    conn: &mut SqliteConnection,
    from_ms: i64,
    until_ms: i64,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT DISTINCT substr(t.session_id,1,501) AS session_id FROM transcripts t
         WHERE t.source IN ('live_capture','batch_transcription')
           AND t.started_at_ms >= ? AND t.started_at_ms < ?
           AND NOT EXISTS (
             SELECT 1 FROM app_settings u
             WHERE u.id='capture_usage:'||t.session_id||':'||t.id
           )
         ORDER BY session_id LIMIT ?",
    )
    .bind(from_ms)
    .bind(until_ms)
    .bind((USAGE_METADATA_LIMIT + 1) as i64)
    .fetch_all(&mut *conn)
    .await
}

/// Records one finished capture's clocks for the managed usage report. Bind the
/// transcript id. Writes nothing unless an administrator's managed settings
/// disable intelligence, so ordinary installs keep no usage ledger.
pub const RECORD_CAPTURE_USAGE_SQL: &str = "INSERT INTO app_settings (id, value_json)
     SELECT key, value FROM (
       SELECT 'capture_usage:'||t.session_id||':'||t.id AS key,
              json_object('version',1,'sessionId',t.session_id,'transcriptId',t.id,
                          'startedAtMs',t.started_at_ms,'stoppedAtMs',t.ended_at_ms) AS value
       FROM transcripts t WHERE t.id = ?1 AND t.ended_at_ms > t.started_at_ms
       UNION ALL
       SELECT 'capture_stop:'||t.session_id||':'||t.id, CAST(t.ended_at_ms AS TEXT)
       FROM transcripts t WHERE t.id = ?1 AND t.ended_at_ms > 0
     )
     WHERE EXISTS (SELECT 1 FROM managed_app_settings
                   WHERE id = 'intelligence_disabled' AND value_json = 'true')
     ON CONFLICT(id) DO UPDATE SET value_json = excluded.value_json";

#[cfg(test)]
mod tests {
    use super::*;

    async fn ledger(managed: bool) -> Vec<(String, String)> {
        let db = takeaway_db_core::Db::connect_memory_plain().await.unwrap();
        crate::prepare_schema(&db).await.unwrap();
        sqlx::query("INSERT INTO sessions(id,title) VALUES('m','')")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO transcripts(id,session_id,source,started_at_ms,ended_at_ms,words_json) VALUES('t','m','live_capture',1000,61000,'[]')")
            .execute(db.pool())
            .await
            .unwrap();
        if managed {
            sqlx::query("INSERT INTO managed_app_settings(id,value_json) VALUES('intelligence_disabled','true')")
                .execute(db.pool())
                .await
                .unwrap();
        }
        sqlx::query(RECORD_CAPTURE_USAGE_SQL)
            .bind("t")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query_as(
            "SELECT id, value_json FROM app_settings WHERE id GLOB 'capture_*' ORDER BY id",
        )
        .fetch_all(db.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn managed_installs_record_capture_clocks_and_others_record_nothing() {
        assert!(ledger(false).await.is_empty());
        let rows = ledger(true).await;
        assert_eq!(rows[0], ("capture_stop:m:t".into(), "61000".into()));
        assert_eq!(rows[1].0, "capture_usage:m:t");
        let usage: serde_json::Value = serde_json::from_str(&rows[1].1).unwrap();
        assert_eq!(
            usage,
            serde_json::json!({"version":1,"sessionId":"m","transcriptId":"t","startedAtMs":1000,"stoppedAtMs":61000})
        );
    }
}
