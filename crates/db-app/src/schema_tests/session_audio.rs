use super::*;

async fn insert_sessions(db: &Db) {
    sqlx::raw_sql(
        r#"INSERT INTO sessions (id, created_at) VALUES
             ('idle', '2026-01-01T00:00:00.000Z'),
             ('processing', '2026-01-01T00:00:00.000Z'),
             ('capturing', '2026-01-01T00:00:00.000Z'),
             ('no-words', 'not a date');

           INSERT INTO transcripts (id, session_id, words_json) VALUES
             ('t-idle', 'idle', '[{"text":"hi"}]'),
             ('t-processing', 'processing', '[{"text":"hi"}]'),
             ('t-no-words', 'no-words', '[]');

           INSERT INTO session_attachments (
             id, session_id, source_type, source_id, metadata_json, deleted_at
           ) VALUES
             ('session-audio:processing', 'processing', 'session_audio', 'primary',
              '{"transcript_status":"processing"}', NULL),
             ('session-audio:idle', 'idle', 'session_audio', 'primary', '{}',
              '2026-01-02T00:00:00.000Z');

           INSERT INTO app_settings (id, value_json)
           VALUES ('capture_lifecycle_pending:capturing', '{}');"#,
    )
    .execute(db.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn session_audio_retention_skips_sessions_still_owned_by_capture_or_transcription() {
    let db = test_db().await;
    let pool = db.pool();
    insert_sessions(&db).await;

    assert_eq!(
        list_session_audio_retention_candidates(pool).await.unwrap(),
        vec![
            SessionAudioRetentionCandidate {
                session_id: "idle".into(),
                created_at_ms: Some(1_767_225_600_000),
                has_words: true,
            },
            SessionAudioRetentionCandidate {
                session_id: "no-words".into(),
                created_at_ms: None,
                has_words: false,
            },
        ]
    );
    assert!(
        get_session_audio_retention_candidate(pool, "idle")
            .await
            .unwrap()
            .is_some()
    );
    for claimed in ["processing", "capturing"] {
        assert_eq!(
            get_session_audio_retention_candidate(pool, claimed)
                .await
                .unwrap(),
            None
        );
    }
    assert!(session_audio_is_processed(pool, "idle").await.unwrap());
    assert!(
        !session_audio_is_processed(pool, "processing")
            .await
            .unwrap()
    );
    assert!(!session_audio_is_processed(pool, "no-words").await.unwrap());
}

#[tokio::test]
async fn logically_deleted_session_audio_is_listed_until_marked_absent() {
    let db = test_db().await;
    let pool = db.pool();
    insert_sessions(&db).await;

    assert_eq!(
        list_logically_deleted_session_audio(pool).await.unwrap(),
        vec!["idle".to_string()]
    );
    assert!(
        session_audio_is_logically_deleted(pool, "idle")
            .await
            .unwrap()
    );
    assert!(
        !session_audio_is_logically_deleted(pool, "processing")
            .await
            .unwrap()
    );

    mark_session_audio_absent(pool, "idle", "").await.unwrap();

    assert!(
        list_logically_deleted_session_audio(pool)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !session_audio_is_logically_deleted(pool, "idle")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn mark_session_audio_absent_skips_unrecorded_notes_and_records_version() {
    let db = test_db().await;
    let pool = db.pool();
    let sha = "a".repeat(64);
    sqlx::query("INSERT INTO sessions (id) VALUES ('text-only'), ('recorded')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_attachments (
           id, session_id, filename, relative_path, content_type,
           size_bytes, sha256, source_type, source_id
         ) VALUES (
           'session-audio:recorded', 'recorded', 'audio.mp3', 'audio.mp3', 'audio/mpeg',
           128, ?, 'session_audio', 'primary'
         )",
    )
    .bind(&sha)
    .execute(pool)
    .await
    .unwrap();
    // Notes with no cataloged recording must not receive an `absent` marker.
    mark_session_audio_absent(pool, "text-only", &sha)
        .await
        .unwrap();
    let text_only_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM attachment_local_state WHERE session_id = 'text-only'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(text_only_rows, 0);

    // Recorded note records the evicted sha256.
    mark_session_audio_absent(pool, "recorded", &sha)
        .await
        .unwrap();
    let (availability, absent_sha, pending_unlink): (String, String, i64) = sqlx::query_as(
        "SELECT availability, absent_sha256, pending_unlink FROM attachment_local_state
         WHERE attachment_id = 'session-audio:recorded'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(availability, "absent");
    assert_eq!(absent_sha, sha);
    assert_eq!(pending_unlink, 0);
}

#[tokio::test]
async fn begin_session_audio_unlink_keeps_failed_unlink_retryable_and_scopes_to_evicted_version() {
    let db = test_db().await;
    let pool = db.pool();
    let sha_a = "a".repeat(64);
    let sha_b = "b".repeat(64);
    sqlx::query("INSERT INTO sessions (id) VALUES ('s1')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_attachments (
           id, session_id, filename, relative_path, content_type,
           size_bytes, sha256, source_type, source_id, deleted_at
         ) VALUES (
           'session-audio:s1', 's1', 'audio.mp3', 'audio.mp3', 'audio/mpeg',
           128, ?, 'session_audio', 'primary',
           '2026-07-18T00:00:00.000Z'
         )",
    )
    .bind(&sha_a)
    .execute(pool)
    .await
    .unwrap();
    // Pre-unlink fence marks absent + pending_unlink = 1 while keeping the session
    // selectable for retry until unlink succeeds.
    assert!(
        begin_session_audio_unlink(pool, "s1", &sha_a)
            .await
            .unwrap()
    );
    assert_eq!(
        list_logically_deleted_session_audio(pool).await.unwrap(),
        vec!["s1".to_string()]
    );
    assert!(
        session_audio_is_logically_deleted(pool, "s1")
            .await
            .unwrap()
    );
    // Completing unlink clears pending_unlink and removes it from future tombstone sweeps.
    assert!(
        finish_session_audio_unlink(pool, "s1", &sha_a)
            .await
            .unwrap()
    );
    assert!(
        list_logically_deleted_session_audio(pool)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !session_audio_is_logically_deleted(pool, "s1")
            .await
            .unwrap()
    );

    // Newer version B replaces the recording under the same attachment id.
    sqlx::query(
        "UPDATE session_attachments
         SET sha256 = ?, deleted_at = NULL
         WHERE id = 'session-audio:s1'",
    )
    .bind(&sha_b)
    .execute(pool)
    .await
    .unwrap();
    // Evicting version A (or an empty sweep with empty expected_sha256) must NEVER overwrite
    // version A's absence marker with version B's hash.
    mark_session_audio_absent(pool, "s1", &sha_a).await.unwrap();
    mark_session_audio_absent(pool, "s1", "").await.unwrap();
    let (absent_sha, pending_unlink): (String, i64) = sqlx::query_as(
        "SELECT absent_sha256, pending_unlink FROM attachment_local_state
         WHERE attachment_id = 'session-audio:s1'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(absent_sha, sha_a);
    assert_eq!(pending_unlink, 0);
}

#[tokio::test]
async fn session_audio_retention_exemption_lifecycle_respects_sha_replacement_and_tombstone() {
    let db = test_db().await;
    let pool = db.pool();
    let sha_a = "a".repeat(64);
    let sha_b = "b".repeat(64);
    sqlx::query(
        "INSERT INTO sessions (id, created_at)
         VALUES ('s1', '2020-01-01T00:00:00.000Z')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO session_attachments (
           id, session_id, filename, relative_path, content_type,
           size_bytes, sha256, source_type, source_id
         ) VALUES
           ('session-audio:s1', 's1', 'audio.mp3', 'audio.mp3', 'audio/mpeg',
            256, ?, 'session_audio', 'primary'),
           ('note-upload:s1', 's1', 'audio.mp3', 'attachments/audio.mp3', 'audio/mpeg',
            256, ?, 'note_upload', 'audio.mp3')",
    )
    .bind(&sha_a)
    .bind(&sha_a)
    .execute(pool)
    .await
    .unwrap();

    // Setting the exemption scopes it to (s1, sha_a) and excludes s1 from retention candidates.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    assert_eq!(
        set_session_audio_retention_exempt(&mut tx, "s1", &sha_a)
            .await
            .unwrap(),
        1
    );
    tx.commit().await.unwrap();
    assert_eq!(
        get_session_audio_retention_exempt_sha(pool, "s1")
            .await
            .unwrap(),
        Some(sha_a.clone())
    );
    assert_eq!(
        get_session_audio_retention_candidate(pool, "s1")
            .await
            .unwrap(),
        None
    );

    // Re-cataloging the same sha256 keeps the exemption intact.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    assert_eq!(
        update_session_audio_attachment(
            &mut tx,
            "audio.mp3",
            "audio/mpeg",
            256,
            &sha_a,
            "session-audio:s1",
            "s1",
        )
        .await
        .unwrap(),
        1
    );
    tx.commit().await.unwrap();
    assert_eq!(
        get_session_audio_retention_exempt_sha(pool, "s1")
            .await
            .unwrap(),
        Some(sha_a.clone())
    );

    // Replacing audio with a different sha256 clears the exemption.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    set_session_audio_retention_exempt(&mut tx, "s1", &sha_a)
        .await
        .unwrap();
    assert_eq!(
        update_session_audio_attachment(
            &mut tx,
            "audio.mp3",
            "audio/mpeg",
            512,
            &sha_b,
            "session-audio:s1",
            "s1",
        )
        .await
        .unwrap(),
        1
    );
    tx.commit().await.unwrap();
    assert_eq!(
        get_session_audio_retention_exempt_sha(pool, "s1")
            .await
            .unwrap(),
        None
    );

    // Explicitly tombstoning audio clears the exemption.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    set_session_audio_retention_exempt(&mut tx, "s1", &sha_b)
        .await
        .unwrap();
    assert_eq!(
        tombstone_session_audio_attachment(&mut tx, "session-audio:s1", "s1")
            .await
            .unwrap(),
        1
    );
    tx.commit().await.unwrap();
    assert_eq!(
        get_session_audio_retention_exempt_sha(pool, "s1")
            .await
            .unwrap(),
        None
    );
}
