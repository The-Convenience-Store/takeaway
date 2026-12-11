use super::*;

#[tokio::test]
async fn migrations_apply_cleanly() {
    let db = test_db().await;

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();

    assert_eq!(
        tables,
        vec![
            "_sqlx_migrations",
            "_takeaway_schema_compat",
            "action_items",
            "app_settings",
            "attachment_local_state",
            "calendars",
            "chat_groups",
            "chat_messages",
            "daily_notes",
            "entity_mentions",
            "events",
            "folder_attachments",
            "folders",
            "humans",
            "local_meeting_notice_claims",
            "local_meeting_purges",
            "local_recording_import_jobs",
            "local_recording_import_worker",
            "managed_app_settings",
            "migration_import_items",
            "migration_import_runs",
            "migration_import_targets",
            "organizations",
            "search_index_dirty",
            "search_index_state",
            "session_attachments",
            "session_disclosure_attempts",
            "session_disclosure_deliveries",
            "session_document_versions",
            "session_documents",
            "session_participant_consent",
            "session_participants",
            "session_proposals",
            "session_tags",
            "sessions",
            "tags",
            "templates",
            "transcript_live_deltas",
            "transcript_live_state",
            "transcripts",
            "voiceprint_candidates",
            "voiceprint_exemplars",
            "webhook_endpoints",
        ]
    );

    let templates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM templates")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(templates, 17);

    // Opening the same database again applies nothing and changes nothing.
    prepare_schema(&db).await.unwrap();
    let applied: Vec<i64> = sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY 1")
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(
        applied,
        vec![20261206000000, 20261206000100, 20261212000000]
    );
}
