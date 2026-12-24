use sqlx::{Row, Sqlite, Transaction};

use super::session_purge::{CAPTURE_USAGE_SESSION_PREDICATE, capture_stop_session_predicate};

/// Local preservation also includes IDs retained by child/history rows after a
/// parent disappears. Keyset pagination never requires a live session row.
pub async fn list_local_hold_sessions(
    tx: &mut Transaction<'_, Sqlite>,
    after: &str,
    limit: u32,
) -> Result<Vec<String>, sqlx::Error> {
    let tables = local_hold_tables(tx).await?;
    let mut sources = vec!["SELECT id FROM sessions".to_string()];
    for table in &tables {
        let name = quote_hold_identifier(&table.name);
        for column in ["session_id", "source_session_id"] {
            if table.columns.iter().any(|value| value == column) {
                let column = quote_hold_identifier(column);
                sources.push(format!("SELECT {column} AS id FROM {name}"));
            }
        }
    }
    sources.push("SELECT substr(id,length('capture_lifecycle_pending:')+1) AS id FROM app_settings WHERE id GLOB 'capture_lifecycle_pending:*'".into());
    sources.push("SELECT substr(id,length('capture_audio_saved:')+1) AS id FROM app_settings WHERE id GLOB 'capture_audio_saved:*'".into());
    sources.push("SELECT substr(id,length('session_audio_retention_exempt:')+1) AS id FROM app_settings WHERE id GLOB 'session_audio_retention_exempt:*'".into());
    for prefix in ["capture_stop:", "capture_incomplete:"] {
        sources.push(format!(
            "SELECT substr(rest,1,length(rtrim(rest,replace(rest,':','')))-1) AS id
             FROM (SELECT substr(id,{}) AS rest FROM app_settings WHERE id GLOB '{prefix}*')",
            prefix.len() + 1
        ));
    }
    sources.push("SELECT json_extract(value_json,'$.sessionId') AS id FROM app_settings WHERE CASE WHEN json_valid(value_json) THEN id='capture_usage:'||json_extract(value_json,'$.sessionId')||':'||json_extract(value_json,'$.transcriptId') ELSE 0 END".into());
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        // A locked meeting is left out whichever row names it.
        "SELECT DISTINCT id FROM ({}) WHERE id<>'' AND id>? AND id NOT IN (SELECT id FROM sessions WHERE locked<>0) ORDER BY id COLLATE BINARY LIMIT ?",
        sources.join(" UNION ")
    )))
    .bind(after)
    .bind(limit.clamp(1, 200))
    .fetch_all(&mut **tx)
    .await
}

pub struct LocalHoldTable {
    pub name: String,
    pub columns: Vec<String>,
    pub predicate: String,
    pub key: String,
}

pub fn quote_hold_identifier(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

/// Enumerate meeting-owned data, including revisions and live partials. No
/// global settings, account sessions, provider tokens or unrelated meetings.
/// Names come from SQLite; identifiers are quoted, and values remain bound.
pub async fn local_hold_tables(
    tx: &mut Transaction<'_, Sqlite>,
) -> Result<Vec<LocalHoldTable>, sqlx::Error> {
    let definitions = sqlx::query(
        "SELECT name,sql FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    ).fetch_all(&mut **tx).await?;
    let mut tables = Vec::new();
    for definition in definitions {
        let name: String = definition.get("name");
        let ddl: String = definition.get("sql");
        let quoted = quote_hold_identifier(&name);
        let info = sqlx::query(sqlx::AssertSqlSafe(format!("PRAGMA table_info({quoted})")))
            .fetch_all(&mut **tx)
            .await?;
        let columns: Vec<String> = info.iter().map(|row| row.get("name")).collect();
        let key = if ddl.to_ascii_uppercase().contains("WITHOUT ROWID") {
            let mut primary: Vec<_> = info
                .iter()
                .filter_map(|row| {
                    let order: i64 = row.get("pk");
                    (order > 0)
                        .then(|| (order, quote_hold_identifier(&row.get::<String, _>("name"))))
                })
                .collect();
            primary.sort_by_key(|(order, _)| *order);
            format!(
                "json_array({})",
                primary
                    .into_iter()
                    .map(|(_, name)| name)
                    .collect::<Vec<_>>()
                    .join(",")
            )
        } else {
            "CAST(_rowid_ AS TEXT)".into()
        };
        let has = |column: &str| columns.iter().any(|value| value == column);
        let mut related = Vec::new();
        if has("session_id") {
            related.push("session_id=?1");
        }
        if has("source_session_id") {
            related.push("source_session_id=?1");
        }
        if has("transcript_id") {
            related.push("transcript_id IN (SELECT id FROM transcripts WHERE session_id=?1)");
        }
        if has("document_id") {
            related.push("document_id IN (SELECT id FROM session_documents WHERE session_id=?1)");
        }
        let predicate = if name == "sessions" {
            "id=?1".into()
        } else if name == "app_settings" {
            format!(
                "({CAPTURE_USAGE_SESSION_PREDICATE}) OR ({})
                 OR id IN ('capture_lifecycle_pending:'||?1,'capture_audio_saved:'||?1,
                           'auto_enhance_pending:'||?1,'session_audio_retention_exempt:'||?1,
                           'partial_notes:'||?1,
                           'capture_incomplete:'||?1||':audio-recovery',
                           'capture_incomplete:'||?1||':audio-cleanup')
                 OR id IN (SELECT 'capture_incomplete:'||?1||':'||id FROM transcripts WHERE session_id=?1)
                 OR ((id GLOB 'capture_stop:*' OR id GLOB 'capture_incomplete:*')
                     AND substr(id,instr(id,':')+1,length(?1)+1)=?1||':'
                     AND instr(substr(id,instr(id,':')+length(?1)+2),':')=0)",
                capture_stop_session_predicate()
            )
        } else if !related.is_empty() {
            related.join(" OR ")
        } else if name == "events" {
            "id IN (SELECT event_id FROM sessions WHERE id=?1)".into()
        } else if name == "entity_mentions" {
            "((source_type='session' AND source_id=?1) OR (target_type='session' AND target_id=?1))"
                .into()
        } else {
            continue;
        };
        tables.push(LocalHoldTable {
            name,
            columns,
            predicate,
            key,
        });
    }
    tables.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(tables)
}
