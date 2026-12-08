//! Runs recordings that the CLI and the MCP `import_recording` tool queue in
//! `local_recording_import_jobs`. The heartbeat tells those tools the app is open and where
//! its vault is; each job then goes through the same path as a file dropped on a note.

use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc, time::Duration};

use desktop_runtime::{RuntimeHandle, ServiceError, SessionId};
use gpui::App;
use serde_json::{Value, json};

use crate::meeting::upload::{Job, UploadEvent, Uploads};
use crate::workspace::{SummaryEvent, SummaryJobs};

/// The import tools treat a heartbeat older than 15 seconds as a closed app.
const TICK: Duration = Duration::from_secs(5);

type Running = Rc<RefCell<HashMap<SessionId, PathBuf>>>;

pub fn start(runtime: RuntimeHandle, cx: &mut App) {
    let running: Running = Rc::default();
    // A job the last run left mid-way starts again from its staged copy.
    write(
        &runtime,
        "UPDATE local_recording_import_jobs SET processing_status = 'queued' WHERE processing_status = 'processing'",
        vec![],
    );

    let uploads = Uploads::global(cx);
    cx.subscribe(&uploads, {
        let (runtime, running) = (runtime.clone(), running.clone());
        move |_, event, _| {
            if let UploadEvent::Transcribed(session) = event
                && let Some(staged) = running.borrow_mut().remove(session)
            {
                finish(&runtime, session, staged, "done", None);
            }
        }
    })
    .detach();

    let summaries = SummaryJobs::global(cx);
    cx.subscribe(&summaries, {
        let runtime = runtime.clone();
        move |_, event, _| {
            if let SummaryEvent::AutoFinished { session, status } = event {
                write(
                    &runtime,
                    "UPDATE local_recording_import_jobs SET summary_status = ?, updated_at = unixepoch() WHERE meeting_id = ? AND processing_status = 'done'",
                    vec![json!(status), json!(session)],
                );
            }
        }
    })
    .detach();

    cx.spawn(async move |cx| {
        loop {
            let vault = cx.update(|cx| {
                cx.try_global::<crate::meeting::MeetingServices>()
                    .map(|services| services.vault.to_string_lossy().into_owned())
            });
            if let Some(vault) = vault {
                for job in claim(&runtime, vault).await {
                    let session = SessionId(
                        job["meeting_id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned()
                            .into(),
                    );
                    let staged = PathBuf::from(job["file_path"].as_str().unwrap_or_default());
                    running.borrow_mut().insert(session.clone(), staged.clone());
                    let runtime = runtime.clone();
                    cx.update(|cx| {
                        uploads.update(cx, |uploads, cx| {
                            uploads.drop_audio(&runtime, session, staged, cx)
                        })
                    });
                }
            }
            // A failed run leaves its error on the upload job instead of an event.
            let failed: Vec<(SessionId, String)> = cx.update(|cx| {
                let uploads = uploads.read(cx);
                running
                    .borrow()
                    .keys()
                    .filter_map(|session| match uploads.job(session) {
                        Some(Job::Failed(message)) => Some((session.clone(), message.to_string())),
                        _ => None,
                    })
                    .collect()
            });
            for (session, message) in failed {
                if let Some(staged) = running.borrow_mut().remove(&session) {
                    finish(&runtime, &session, staged, "failed", Some(message));
                }
            }
            cx.background_executor().timer(TICK).await;
        }
    })
    .detach();
}

/// Beats the heartbeat and takes every queued job.
async fn claim(runtime: &RuntimeHandle, vault: String) -> Vec<Value> {
    let reply = runtime.submit(move |services| async move {
        services
            .executor
            .execute(
                "INSERT INTO local_recording_import_worker (id, vault_path, updated_at) VALUES ('desktop', ?, unixepoch())
                 ON CONFLICT(id) DO UPDATE SET vault_path = excluded.vault_path, updated_at = excluded.updated_at"
                    .into(),
                vec![json!(vault)],
            )
            .await
            .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
        services
            .executor
            .execute(
                "UPDATE local_recording_import_jobs SET processing_status = 'processing', worker_id = 'desktop', updated_at = unixepoch()
                 WHERE processing_status = 'queued' RETURNING meeting_id, file_path"
                    .into(),
                vec![],
            )
            .await
            .map_err(|error| ServiceError::Failed(error.to_string().into()))
    });
    match reply {
        Ok(reply) => reply.receive().await.unwrap_or_else(|error| {
            tracing::warn!(%error, "recording import queue unavailable");
            Vec::new()
        }),
        Err(_) => Vec::new(),
    }
}

/// Records the outcome and drops the staged copy, which the meeting no longer needs.
fn finish(
    runtime: &RuntimeHandle,
    session: &SessionId,
    staged: PathBuf,
    status: &'static str,
    error: Option<String>,
) {
    write(
        runtime,
        "UPDATE local_recording_import_jobs SET processing_status = ?, error = ?, file_path = '', updated_at = unixepoch() WHERE meeting_id = ?",
        vec![json!(status), json!(error), json!(session)],
    );
    if let Err(error) = std::fs::remove_file(&staged)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "staged recording not removed");
    }
}

fn write(runtime: &RuntimeHandle, sql: &'static str, params: Vec<Value>) {
    let _ = runtime.submit(move |services| async move {
        services
            .executor
            .execute(sql.into(), params)
            .await
            .map_err(|error| ServiceError::Failed(error.to_string().into()))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_runtime::Profile;

    async fn rows(runtime: &RuntimeHandle, sql: &'static str) -> Vec<Value> {
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(|error| ServiceError::Failed(error.to_string().into()))
            })
            .unwrap()
            .receive()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn queued_imports_are_claimed_once_and_finished_with_their_staged_copy() {
        let directory =
            std::env::temp_dir().join(format!("takeaway-import-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.join("db.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let staged = directory.join("staged.wav");
        std::fs::write(&staged, b"audio").unwrap();
        let path = staged.to_string_lossy().into_owned();
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "INSERT INTO local_recording_import_jobs (id, meeting_id, file_path) VALUES ('job', 'meeting', ?)".into(),
                        vec![json!(path)],
                    )
                    .await
                    .map_err(|error| ServiceError::Failed(error.to_string().into()))
            })
            .unwrap()
            .receive()
            .await
            .unwrap();

        let claimed = claim(&runtime, "/vault".into()).await;
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0]["meeting_id"], "meeting");
        assert!(claim(&runtime, "/vault".into()).await.is_empty());
        // The import tools only accept a job while this heartbeat is fresh.
        let worker = rows(
            &runtime,
            "SELECT vault_path, updated_at > unixepoch() - 15 AS fresh FROM local_recording_import_worker",
        )
        .await;
        assert_eq!(worker[0]["vault_path"], "/vault");
        assert_eq!(worker[0]["fresh"], 1);

        finish(
            &runtime,
            &SessionId("meeting".into()),
            staged.clone(),
            "done",
            None,
        );
        let job = rows(
            &runtime,
            "SELECT processing_status, file_path FROM local_recording_import_jobs",
        )
        .await;
        assert_eq!(job[0]["processing_status"], "done");
        assert_eq!(job[0]["file_path"], "");
        assert!(!staged.exists());
        // The database may still be closing its files; the folder is temporary either way.
        let _ = std::fs::remove_dir_all(directory);
    }
}
