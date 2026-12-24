//! Runs recordings that the CLI and the MCP `import_recording` tool queue in
//! `local_recording_import_jobs`. The heartbeat tells those tools the app is open and where
//! its vault is; each job then goes through the same path as a file dropped on a note, once the
//! person approves the file: an agent could otherwise send any audio on the Mac for transcription.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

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
    let asked: Rc<RefCell<HashSet<String>>> = Rc::default();
    restore_jobs(&runtime);
    crate::workspace::leftovers::sweep(&runtime);

    reset_stale_summary_status(&runtime);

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
        move |_, event, _| match event {
            SummaryEvent::Started(session) => summary_status(&runtime, session, "running"),
            // However the summary was started: by itself or by the person pressing Generate.
            SummaryEvent::AutoFinished { session, status } => {
                summary_status(&runtime, session, status)
            }
            SummaryEvent::AutoStarted(_) | SummaryEvent::Completed { .. } => {}
        }
    })
    .detach();

    cx.spawn(async move |cx| {
        loop {
            let vault = cx.update(|cx| {
                cx.try_global::<crate::meeting::MeetingServices>()
                    .map(|services| services.vault.to_string_lossy().into_owned())
            });
            for job in awaiting(&runtime).await {
                let id = job["id"].as_str().unwrap_or_default().to_owned();
                if asked.borrow_mut().insert(id.clone()) {
                    let runtime = runtime.clone();
                    cx.update(|cx| ask(runtime, id, &job, cx));
                }
            }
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

async fn awaiting(runtime: &RuntimeHandle) -> Vec<Value> {
    let reply = runtime.submit(|services| async move {
        services
            .executor
            .execute(
                "SELECT id, meeting_id, file_path, source_path FROM local_recording_import_jobs WHERE processing_status = 'awaiting_approval'"
                    .into(),
                vec![],
            )
            .await
            .map_err(|error| ServiceError::Failed(error.to_string().into()))
    });
    match reply {
        Ok(reply) => reply.receive().await.unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Asks the person to approve an agent's import. Dismissing it declines: the job fails, its
/// staged copy goes, and its empty meeting is deleted.
fn ask(runtime: RuntimeHandle, id: String, job: &Value, cx: &mut App) {
    let source = job["source_path"].as_str().unwrap_or_default();
    let name = Path::new(source)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let session = job["meeting_id"].as_str().unwrap_or_default().to_owned();
    let staged = PathBuf::from(job["file_path"].as_str().unwrap_or_default());
    let approve = (runtime.clone(), id.clone());
    crate::application::toasts::show(
        crate::application::toasts::Toast::info(crate::i18n::tf(
            "An agent wants to import {file}",
            &[("file", name.as_str())],
            cx,
        ))
        .id(format!("recording-import:{id}"))
        .description(source.to_owned())
        .sticky()
        .dismissible(true)
        .action(crate::i18n::t("Import", cx), move |_, _| {
            write(
                &approve.0,
                "UPDATE local_recording_import_jobs SET processing_status = 'queued', updated_at = unixepoch() WHERE id = ? AND processing_status = 'awaiting_approval'",
                vec![json!(approve.1)],
            );
        })
        .on_dismiss(move |_, _| decline(&runtime, &id, &session, &staged)),
        cx,
    );
}

/// A job the last run left mid-way starts again from its staged copy, once: a file that ends the
/// app must not end it at every start.
fn restore_jobs(runtime: &RuntimeHandle) {
    write(
        runtime,
        "UPDATE local_recording_import_jobs SET processing_status = CASE WHEN error = 'interrupted' THEN 'failed' ELSE 'queued' END, file_path = CASE WHEN error = 'interrupted' THEN '' ELSE file_path END, error = CASE WHEN error = 'interrupted' THEN 'Takeaway closed twice while importing this recording.' ELSE 'interrupted' END WHERE processing_status = 'processing'",
        vec![],
    );
}

fn decline(runtime: &RuntimeHandle, id: &str, session: &str, staged: &Path) {
    let (id, session, staged) = (id.to_owned(), session.to_owned(), staged.to_owned());
    let _ = runtime.submit(move |services| async move {
        let declined = services
            .executor
            .execute(
                "UPDATE local_recording_import_jobs SET processing_status = 'failed', error = 'Declined in Takeaway', file_path = '', updated_at = unixepoch() WHERE id = ? AND processing_status = 'awaiting_approval' RETURNING id".into(),
                vec![json!(id)],
            )
            .await
            .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
        if declined.is_empty() {
            return Ok(());
        }
        services
            .executor
            .execute(
                "UPDATE sessions SET deleted_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ? AND deleted_at IS NULL".into(),
                vec![json!(session)],
            )
            .await
            .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
        if let Err(error) = std::fs::remove_file(&staged)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "declined recording not removed");
        }
        Ok(())
    });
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
    if status == "done" {
        // Notes are written only when the person asks (or an automatic summary starts), so a
        // finished transcript with no summary yet is "not_started", never "pending" for ever.
        summary_status(runtime, session, "not_started");
    }
    if let Err(error) = std::fs::remove_file(&staged)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "staged recording not removed");
    }
}

/// At startup nothing is writing a summary, so a finished transcript never says "running" (the
/// app closed mid-summary), and rows from before `not_started` existed no longer say "pending".
fn reset_stale_summary_status(runtime: &RuntimeHandle) {
    write(
        runtime,
        "UPDATE local_recording_import_jobs SET summary_status = 'not_started', updated_at = unixepoch() WHERE processing_status = 'done' AND summary_status IN ('running', 'pending')",
        vec![],
    );
}

/// Moves a finished-transcript job's summary status on. `not_started` and `running` never
/// overwrite a later status, whichever event arrives first.
fn summary_status(runtime: &RuntimeHandle, session: &SessionId, status: &'static str) {
    let sql = if matches!(status, "not_started" | "running") {
        "UPDATE local_recording_import_jobs SET summary_status = ?, updated_at = unixepoch() WHERE meeting_id = ? AND processing_status = 'done' AND summary_status IN ('pending', 'not_started')"
    } else {
        "UPDATE local_recording_import_jobs SET summary_status = ?, updated_at = unixepoch() WHERE meeting_id = ? AND processing_status = 'done'"
    };
    write(runtime, sql, vec![json!(status), json!(session)]);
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

    #[tokio::test]
    async fn an_agent_import_waits_for_approval_and_a_decline_removes_it() {
        let directory =
            std::env::temp_dir().join(format!("takeaway-import-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.join("db.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let note = runtime
            .create_note("Voice memo".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let session = note.summary.id.0.to_string();
        let staged = directory.join("staged.wav");
        std::fs::write(&staged, b"audio").unwrap();
        let (path, meeting) = (staged.to_string_lossy().into_owned(), session.clone());
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "INSERT INTO local_recording_import_jobs (id, meeting_id, file_path, source_path, processing_status) VALUES ('job', ?, ?, '/Users/me/memo.m4a', 'awaiting_approval')".into(),
                        vec![json!(meeting), json!(path)],
                    )
                    .await
                    .map_err(|error| ServiceError::Failed(error.to_string().into()))
            })
            .unwrap()
            .receive()
            .await
            .unwrap();

        assert!(claim(&runtime, "/vault".into()).await.is_empty());
        let waiting = awaiting(&runtime).await;
        assert_eq!(waiting[0]["source_path"], "/Users/me/memo.m4a");

        decline(&runtime, "job", &session, &staged);
        let job = rows(
            &runtime,
            "SELECT j.processing_status, j.file_path, s.deleted_at IS NOT NULL AS deleted FROM local_recording_import_jobs j JOIN sessions s ON s.id = j.meeting_id",
        )
        .await;
        assert_eq!(job[0]["processing_status"], "failed");
        assert_eq!(job[0]["file_path"], "");
        assert_eq!(job[0]["deleted"], 1);
        assert!(!staged.exists());
        assert!(claim(&runtime, "/vault".into()).await.is_empty());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn the_summary_status_moves_from_not_started_to_the_real_outcome() {
        let directory =
            std::env::temp_dir().join(format!("takeaway-import-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.join("db.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "INSERT INTO local_recording_import_jobs (id, meeting_id, file_path) VALUES ('job', 'meeting', '')".into(),
                        vec![],
                    )
                    .await
                    .map_err(|error| ServiceError::Failed(error.to_string().into()))
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        let session = SessionId("meeting".into());
        let status = || {
            rows(
                &runtime,
                "SELECT summary_status FROM local_recording_import_jobs",
            )
        };

        // Before the transcript is done nothing moves it.
        summary_status(&runtime, &session, "done");
        assert_eq!(status().await[0]["summary_status"], "pending");

        // A finished transcript with no notes yet is not "pending" for ever.
        finish(&runtime, &session, directory.join("none.wav"), "done", None);
        assert_eq!(status().await[0]["summary_status"], "not_started");

        // The person presses Generate, or it runs by itself, and it ends: whichever way, it shows.
        summary_status(&runtime, &session, "running");
        assert_eq!(status().await[0]["summary_status"], "running");
        summary_status(&runtime, &session, "done");
        assert_eq!(status().await[0]["summary_status"], "done");
        // A late "not started" or "running" never overwrites how it ended.
        summary_status(&runtime, &session, "not_started");
        summary_status(&runtime, &session, "running");
        assert_eq!(status().await[0]["summary_status"], "done");
    }

    #[tokio::test]
    async fn a_job_that_ends_the_app_twice_is_not_tried_again() {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("db.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let claim = "UPDATE local_recording_import_jobs SET processing_status = 'processing'";
        write(
            &runtime,
            "INSERT INTO local_recording_import_jobs (id, meeting_id, file_path) VALUES ('a', 'ma', '/staged.wav')",
            vec![],
        );
        let state = "SELECT processing_status, file_path FROM local_recording_import_jobs";
        write(&runtime, claim, vec![]);
        restore_jobs(&runtime);
        assert_eq!(
            rows(&runtime, state).await[0]["processing_status"],
            "queued"
        );
        write(&runtime, claim, vec![]);
        restore_jobs(&runtime);
        let job = rows(&runtime, state).await;
        assert_eq!(job[0]["processing_status"], "failed");
        assert_eq!(job[0]["file_path"], "");
    }

    #[tokio::test]
    async fn startup_resets_a_stale_running_or_pending_summary_status() {
        let directory =
            std::env::temp_dir().join(format!("takeaway-import-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.join("db.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "INSERT INTO local_recording_import_jobs (id, meeting_id, file_path, processing_status, summary_status) VALUES
                            ('a', 'ma', '', 'done', 'running'),
                            ('b', 'mb', '', 'done', 'pending'),
                            ('c', 'mc', '', 'done', 'done'),
                            ('d', 'md', '', 'done', 'failed'),
                            ('e', 'me', '', 'queued', 'pending')"
                            .into(),
                        vec![],
                    )
                    .await
                    .map_err(|error| ServiceError::Failed(error.to_string().into()))
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        reset_stale_summary_status(&runtime);
        let rows = rows(
            &runtime,
            "SELECT id, summary_status FROM local_recording_import_jobs ORDER BY id",
        )
        .await;
        let status = |index: usize| rows[index]["summary_status"].as_str().unwrap().to_owned();
        assert_eq!(status(0), "not_started");
        assert_eq!(status(1), "not_started");
        assert_eq!(status(2), "done");
        assert_eq!(status(3), "failed");
        // A job still waiting for its transcript has no summary to speak of yet.
        assert_eq!(status(4), "pending");
    }
}
