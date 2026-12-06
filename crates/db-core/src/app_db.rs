//! How the desktop app opens `app.db`.

use crate::{Db, DbOpenError, DbOpenOptions, DbStorage};

/// The desktop app's pool size.
pub const APP_DB_MAX_CONNECTIONS: u32 = 4;

/// Opens the app database without preparing its schema.
pub async fn open_app_db(storage: DbStorage<'_>, max_connections: u32) -> Result<Db, DbOpenError> {
    Db::open(DbOpenOptions {
        storage,
        journal_mode_wal: true,
        foreign_keys: true,
        max_connections: Some(max_connections),
    })
    .await
}
