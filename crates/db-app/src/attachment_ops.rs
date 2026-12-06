use sqlx::SqliteConnection;

use crate::session_audio_ops::{
    clear_session_audio_retention_exempt, clear_session_audio_retention_exempt_if_sha_differs,
};

/// Canonical SQL predicate matching a `session_audio` row whose current version
/// has been locally evicted (or has an unfinished local unlink) by audio retention.
///
/// Expects table aliases `attachment` (`session_attachments`) and `local`
/// (`attachment_local_state`).
pub const RETENTION_EVICTED_AUDIO_SQL: &str = "(
  attachment.source_type = 'session_audio'
  AND (
    COALESCE(local.availability, '') = 'absent'
    OR COALESCE(local.pending_unlink, 0) <> 0
  )
  AND COALESCE(local.absent_sha256, '') <> ''
  AND COALESCE(local.absent_sha256, '') = attachment.sha256
)";

/// Canonical SQL predicate matching an attachment whose local copy is present on disk
/// and not pending unlink.
///
/// Expects table alias `local` (`attachment_local_state`).
pub const ATTACHMENT_LOCAL_PRESENT_SQL: &str = "(
  COALESCE(local.availability, 'absent') = 'present'
  AND COALESCE(local.pending_unlink, 0) = 0
)";

pub async fn upsert_attachment_local_state_by_id(
    conn: &mut SqliteConnection,
    attachment_id: &str,
    session_id: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO attachment_local_state (
          attachment_id,
          session_id,
          relative_path,
          availability,
          absent_sha256,
          pending_unlink,
          updated_at
        )
        SELECT
          attachment.id,
          attachment.session_id,
          attachment.relative_path,
          'present',
          '',
          0,
          strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
        FROM session_attachments AS attachment
        WHERE attachment.id = ?
          AND attachment.session_id = ?
          AND attachment.deleted_at IS NULL
        ON CONFLICT(attachment_id) DO UPDATE SET
          session_id = excluded.session_id,
          relative_path = excluded.relative_path,
          availability = excluded.availability,
          absent_sha256 = '',
          pending_unlink = 0,
          updated_at = excluded.updated_at",
    )
    .bind(attachment_id)
    .bind(session_id)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected())
}

#[allow(clippy::too_many_arguments)]
pub async fn update_session_audio_attachment(
    conn: &mut SqliteConnection,
    filename: &str,
    content_type: &str,
    size_bytes: i64,
    sha256: &str,
    attachment_id: &str,
    session_id: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE session_attachments
        SET
          filename = ?,
          relative_path = ?,
          content_type = ?,
          size_bytes = ?,
          sha256 = ?,
          source_type = 'session_audio',
          source_id = 'primary',
          metadata_json = json_set(
            CASE
              WHEN json_valid(metadata_json) THEN metadata_json
              ELSE '{}'
            END,
            '$.transcript_status',
            'processing'
          ),
          updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
          deleted_at = NULL
        WHERE id = ?
          AND session_id = ?
          AND EXISTS (
            SELECT 1
            FROM sessions AS session
            WHERE session.id = ?
              AND session.deleted_at IS NULL
          )",
    )
    .bind(filename)
    .bind(filename)
    .bind(content_type)
    .bind(size_bytes)
    .bind(sha256)
    .bind(attachment_id)
    .bind(session_id)
    .bind(session_id)
    .execute(&mut *conn)
    .await?;
    if result.rows_affected() > 0 {
        clear_session_audio_retention_exempt_if_sha_differs(conn, session_id, sha256).await?;
    }
    Ok(result.rows_affected())
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_session_audio_attachment(
    conn: &mut SqliteConnection,
    attachment_id: &str,
    filename: &str,
    content_type: &str,
    size_bytes: i64,
    sha256: &str,
    session_id: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO session_attachments (
          id,
          session_id,
          filename,
          relative_path,
          content_type,
          size_bytes,
          sha256,
          source_type,
          source_id,
          metadata_json
        )
        SELECT
          ?,
          session.id,
          ?,
          ?,
          ?,
          ?,
          ?,
          'session_audio',
          'primary',
          json_object('transcript_status', 'processing')
        FROM sessions AS session
        WHERE session.id = ?
          AND session.deleted_at IS NULL
          AND NOT EXISTS (
            SELECT 1
            FROM session_attachments AS attachment
            WHERE attachment.id = ?
          )",
    )
    .bind(attachment_id)
    .bind(filename)
    .bind(filename)
    .bind(content_type)
    .bind(size_bytes)
    .bind(sha256)
    .bind(session_id)
    .bind(attachment_id)
    .execute(&mut *conn)
    .await?;
    if result.rows_affected() > 0 {
        clear_session_audio_retention_exempt_if_sha_differs(conn, session_id, sha256).await?;
    }
    Ok(result.rows_affected())
}

pub async fn tombstone_session_audio_attachment(
    conn: &mut SqliteConnection,
    attachment_id: &str,
    session_id: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE session_attachments
        SET
          updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
          deleted_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
        WHERE id = ?
          AND session_id = ?
          AND deleted_at IS NULL",
    )
    .bind(attachment_id)
    .bind(session_id)
    .execute(&mut *conn)
    .await?;
    clear_session_audio_retention_exempt(conn, session_id).await?;
    Ok(result.rows_affected())
}
