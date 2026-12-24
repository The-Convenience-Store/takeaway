//! Removes a deleted note's rows for good.

use super::*;

pub(super) async fn purge(pool: &sqlx::SqlitePool, id: &str) -> Result<()> {
    use sqlx::Connection as _;
    let mut connection = pool.acquire().await.map_err(failure)?;
    sqlx::query("PRAGMA secure_delete=ON")
        .execute(&mut *connection)
        .await
        .map_err(failure)?;
    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(failure)?;
    let deleted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ? AND deleted_at IS NOT NULL)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(failure)?;
    if deleted {
        takeaway_db_app::purge_local_session(&mut tx, id)
            .await
            .map_err(failure)?;
    }
    tx.commit().await.map_err(failure)?;
    // The write-ahead log still holds the pages as they were; best effort if a reader is busy.
    let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&mut *connection)
        .await;
    Ok(())
}
