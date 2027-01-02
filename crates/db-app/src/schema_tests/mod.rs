use super::*;
use takeaway_db_core::Db;

async fn test_db() -> Db {
    let db = Db::open(takeaway_db_core::DbOpenOptions {
        storage: takeaway_db_core::DbStorage::Memory,
        journal_mode_wal: true,
        foreign_keys: true,
        max_connections: Some(1),
    })
    .await
    .unwrap();
    prepare_schema(&db).await.unwrap();
    db
}

async fn test_db_without_default_templates() -> Db {
    let db = Db::connect_memory_plain().await.unwrap();
    takeaway_db_migrate::migrate(
        &db,
        takeaway_db_migrate::DbSchema {
            steps: &APP_MIGRATION_STEPS[..1],
        },
    )
    .await
    .unwrap();
    db
}

mod capture_lifecycle;
mod consent;
mod entities;
#[cfg(feature = "meeting-notice")]
mod meeting_notice;
mod migrations;
mod search_index;
mod session_audio;
mod transcript_live_deltas;
mod voiceprints;
