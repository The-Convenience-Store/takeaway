//! Removes what an earlier delete left behind: material files, copied tasks and staged imports.

use std::path::Path;

use desktop_runtime::{Result, RuntimeHandle};
use serde_json::json;
use takeaway_db_execute::DbExecutor;

use super::{folders::filesystem, mutations::failure};

/// Deleted materials lose their file and row, and a deleted folder its instructions.
pub(super) async fn materials(executor: &DbExecutor, vault: &Path) -> Result<()> {
    let rows = executor
        .execute(
            "SELECT id,folder_path,source_id FROM folder_attachments WHERE deleted_at IS NOT NULL"
                .into(),
            vec![],
        )
        .await
        .map_err(failure)?;
    for row in &rows {
        let text = |key: &str| row[key].as_str().unwrap_or_default().to_owned();
        // A file that cannot be removed keeps its row, so the next start tries again.
        if let Err(error) =
            filesystem(vault).folder_attachment_remove(&text("folder_path"), &text("source_id"))
        {
            tracing::warn!(%error, "deleted material not removed");
            continue;
        }
        executor
            .execute(
                "DELETE FROM folder_attachments WHERE id=?".into(),
                vec![json!(text("id"))],
            )
            .await
            .map_err(failure)?;
    }
    executor
        .execute(
            "UPDATE folders SET instructions='' WHERE deleted_at IS NOT NULL".into(),
            vec![],
        )
        .await
        .map_err(failure)?;
    Ok(())
}

/// Run at startup, for what deletes before this version left.
pub(crate) fn sweep(runtime: &RuntimeHandle) {
    let _ = runtime.submit(|services| async move {
        // A copied task whose note or summary has been purged.
        services
            .executor
            .execute(
                "DELETE FROM action_items WHERE (source_type='session_raw_note' AND source_id NOT IN (SELECT id FROM sessions)) OR (source_type='enhanced_note' AND source_id NOT IN (SELECT id FROM session_documents))".into(),
                vec![],
            )
            .await
            .map_err(failure)?;
        materials(&services.executor, &services.vault).await?;
        takeaway_agent_access::cleanup_recording_imports(
            services.db.pool(),
            &services.vault.to_string_lossy(),
        )
        .await
        .map_err(failure)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_runtime::{Profile, ServiceError};

    #[test]
    fn a_deleted_material_and_an_orphaned_task_are_gone() {
        futures::executor::block_on(async {
            let directory = tempfile::tempdir().unwrap();
            let (runtime, ready) = RuntimeHandle::start(Profile {
                database: directory.path().join("db.sqlite"),
            })
            .unwrap();
            ready.receive().await.unwrap();
            let file = runtime
                .submit(|services| async move {
                    let saved = filesystem(&services.vault)
                        .folder_attachment_save("Work", b"SECRET", "a.txt")
                        .map_err(failure)?;
                    for sql in [
                        format!("INSERT INTO folder_attachments (id, folder_path, source_id, deleted_at) VALUES ('m', 'Work', '{}', 'now')", saved.attachment_id),
                        "INSERT INTO action_items (id, source_type, source_id, text) VALUES ('t', 'session_raw_note', 'purged', 'SECRET')".into(),
                    ] {
                        services.executor.execute(sql, vec![]).await.map_err(failure)?;
                    }
                    Ok(services.vault.join("sessions/Work/materials").join(saved.attachment_id))
                })
                .unwrap()
                .receive()
                .await
                .unwrap();
            assert!(file.exists());
            sweep(&runtime);
            let left = runtime
                .submit(|services| async move {
                    services
                        .executor
                        .execute("SELECT id FROM folder_attachments UNION ALL SELECT id FROM action_items".into(), vec![])
                        .await
                        .map_err(|error| ServiceError::Failed(error.to_string().into()))
                })
                .unwrap()
                .receive()
                .await
                .unwrap();
            assert!(!file.exists() && left.is_empty());
            runtime.shutdown().await.unwrap();
        });
    }
}
