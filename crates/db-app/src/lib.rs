#![forbid(unsafe_code)]

mod action_item_ops;
mod attachment_ops;
mod calendar_ignore_ops;
mod calendar_ops;
mod calendar_sync_ops;
mod calendar_types;
mod capture_lifecycle_ops;
mod capture_usage_ops;
mod chat_purge;
mod coming_events;
mod contact_ops;
mod document_ops;
mod event_note;
mod event_ops;
mod event_types;
mod folder_catalog_ops;
mod managed_settings;
#[cfg(feature = "meeting-notice")]
mod meeting_notice_ops;
mod session_audio_ops;
mod session_content_ops;
mod session_hold;
mod session_lifecycle_ops;
mod session_move_ops;
mod session_ops;
mod session_participant_ops;
mod session_purge;
mod session_transcript_ops;
mod session_types;
mod template_ops;
mod template_types;
mod transcript_batch_ops;
mod transcript_live_ops;
mod voiceprint_ops;
mod voiceprint_types;
mod webhook_ops;
mod webhook_types;

pub use action_item_ops::*;
pub use attachment_ops::*;
pub use calendar_ignore_ops::*;
pub use calendar_ops::*;
pub use calendar_sync_ops::*;
pub use calendar_types::*;
pub use capture_lifecycle_ops::*;
pub use capture_usage_ops::*;
pub use coming_events::*;
pub use contact_ops::*;
pub use document_ops::*;
pub use event_note::*;
pub use event_ops::*;
pub use event_types::*;
pub use folder_catalog_ops::*;
pub use managed_settings::*;
#[cfg(feature = "meeting-notice")]
pub use meeting_notice_ops::*;
pub use session_audio_ops::*;
pub use session_content_ops::*;
pub use session_hold::*;
pub use session_lifecycle_ops::*;
pub use session_move_ops::*;
pub use session_ops::*;
pub use session_participant_ops::*;
pub use session_purge::*;
pub use session_transcript_ops::*;
pub use session_types::*;
pub use template_ops::*;
pub use template_types::*;
pub use transcript_batch_ops::*;
pub use transcript_live_ops::*;
pub use voiceprint_ops::*;
pub use voiceprint_types::*;
pub use webhook_ops::*;
pub use webhook_types::*;

// Older builds keep running against databases that carry newer migrations, so
// every new migration must be downgrade-safe by default: additive only, new
// columns nullable or with a DEFAULT, no renames or drops of anything older
// builds read or write. If a migration cannot be downgrade-safe, put a
// "-- breaking" line in the leading comment block of its .sql file; older
// builds will then refuse to open the database with an explicit
// "update Takeaway" dialog instead of misbehaving on it.
pub const APP_MIGRATION_STEPS: &[takeaway_db_migrate::MigrationStep] = &[
    takeaway_db_migrate::MigrationStep {
        id: "20261206000000_schema",
        sql: include_str!("../migrations/20261206000000_schema.sql"),
    },
    takeaway_db_migrate::MigrationStep {
        id: "20261206000100_default_templates",
        sql: include_str!("../migrations/20261206000100_default_templates.sql"),
    },
    takeaway_db_migrate::MigrationStep {
        id: "20261212000000_recording_import_source",
        sql: include_str!("../migrations/20261212000000_recording_import_source.sql"),
    },
    takeaway_db_migrate::MigrationStep {
        id: "20261212000100_sentence_case_templates",
        sql: include_str!("../migrations/20261212000100_sentence_case_templates.sql"),
    },
    takeaway_db_migrate::MigrationStep {
        id: "20261224000000_permanent_deletes",
        sql: include_str!("../migrations/20261224000000_permanent_deletes.sql"),
    },
    takeaway_db_migrate::MigrationStep {
        id: "20261224000100_event_tracking_index",
        sql: include_str!("../migrations/20261224000100_event_tracking_index.sql"),
    },
];

pub fn schema() -> takeaway_db_migrate::DbSchema {
    takeaway_db_migrate::DbSchema {
        steps: APP_MIGRATION_STEPS,
    }
}

#[derive(Debug)]
pub enum AppSchemaError {
    Migrate(takeaway_db_migrate::MigrateError),
    Sqlx(sqlx::Error),
}

impl std::fmt::Display for AppSchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Migrate(error) => write!(f, "{error}"),
            Self::Sqlx(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for AppSchemaError {}

impl From<takeaway_db_migrate::MigrateError> for AppSchemaError {
    fn from(error: takeaway_db_migrate::MigrateError) -> Self {
        Self::Migrate(error)
    }
}

impl From<sqlx::Error> for AppSchemaError {
    fn from(error: sqlx::Error) -> Self {
        Self::Sqlx(error)
    }
}

pub async fn prepare_schema(db: &takeaway_db_core::Db) -> Result<(), AppSchemaError> {
    prepare_schema_with_progress(db, |_| {}).await
}

pub async fn prepare_schema_with_progress(
    db: &takeaway_db_core::Db,
    on_migration_progress: impl FnMut(takeaway_db_migrate::MigrationProgress) + Send,
) -> Result<(), AppSchemaError> {
    takeaway_db_migrate::migrate_with_progress(db, schema(), on_migration_progress).await?;
    apply_managed_settings(db.pool()).await?;
    Ok(())
}

#[cfg(test)]
mod schema_tests;
