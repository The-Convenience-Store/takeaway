//! The folder chat tools, on the workspace's folder catalog and vault.

use std::collections::{BTreeSet, HashSet};
use std::sync::{Mutex, PoisonError};

use desktop_runtime::{CancellationToken, Result, RuntimeHandle, ServiceError};
use serde_json::{Value, json};
use takeaway_fs_sync_core::normalize_folder_path;

use super::folders::{decode_library, filesystem, move_notes};
use crate::meeting::model::failure;

const INVALID_PATH: &str = "Use a relative folder path without empty, . or .. segments";
const READABLE: &str = "(locked = 0 OR id IN (SELECT value FROM json_each(?)))";

/// Folders chat created this run. A hidden folder chat "creates" joins them, so from then on it
/// answers exactly as a new empty folder would.
static CREATED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// The folders chat may know about, so a hidden folder reads exactly like a missing one.
async fn chat_paths(runtime: &RuntimeHandle) -> Result<Vec<String>> {
    let created = serde_json::to_string(&*CREATED.lock().unwrap_or_else(PoisonError::into_inner))
        .unwrap_or_else(|_| "[]".into());
    let params = vec![crate::meeting::access::param(), json!(created)];
    let rows = runtime
        .read(CancellationToken::new(), move |services| async move {
            services
                .executor
                .execute(CHAT_LIBRARY_SQL.into(), params)
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    Ok(decode_library(&rows)
        .paths
        .iter()
        .map(|path| path.to_string())
        .collect())
}

/// The folder library as chat sees it: a folder holding only locked notes not revealed this
/// session (`?1`) is left out, so the model never learns it exists, unless chat created it (`?2`).
pub(crate) const CHAT_LIBRARY_SQL: &str = "WITH hidden AS (SELECT folder_path FROM sessions
        WHERE deleted_at IS NULL AND folder_path != '' AND locked != 0 AND id NOT IN (SELECT value FROM json_each(?1))),
    shown AS (SELECT folder_path FROM sessions
        WHERE deleted_at IS NULL AND folder_path != '' AND (locked = 0 OR id IN (SELECT value FROM json_each(?1)))
        UNION ALL SELECT folder_path FROM folder_attachments WHERE deleted_at IS NULL AND folder_path != '')
    SELECT path AS folder_path, icon_json FROM folders AS f WHERE deleted_at IS NULL AND path != ''
        AND (f.path IN (SELECT value FROM json_each(?2)) OR NOT (EXISTS (SELECT 1 FROM hidden AS h WHERE h.folder_path = f.path OR substr(h.folder_path, 1, length(f.path) + 1) = f.path || '/' OR substr(f.path, 1, length(h.folder_path) + 1) = h.folder_path || '/')
            AND NOT EXISTS (SELECT 1 FROM shown AS s WHERE s.folder_path = f.path OR substr(s.folder_path, 1, length(f.path) + 1) = f.path || '/')))
    UNION ALL SELECT DISTINCT folder_path, NULL FROM shown
    LIMIT 5000";

pub async fn list(
    runtime: &RuntimeHandle,
    query: String,
    limit: u32,
    offset: u32,
) -> Result<Value> {
    let needle = query.trim().to_lowercase();
    let paths = chat_paths(runtime)
        .await?
        .into_iter()
        .filter(|path| path.to_lowercase().contains(&needle))
        .collect::<Vec<_>>();
    let folders = paths
        .iter()
        .skip(offset as usize)
        .take(limit.clamp(1, 200) as usize)
        .cloned()
        .collect::<Vec<_>>();
    let end = offset as usize + folders.len();
    Ok(json!({
        "folders": folders,
        "total": paths.len(),
        "next_offset": (end < paths.len()).then_some(end),
    }))
}

pub async fn create(runtime: &RuntimeHandle, path: String) -> Result<Value> {
    let normalized = normalize_folder_path(&path).map_err(|_| failure(INVALID_PATH))?;
    if normalized.is_empty() {
        return Err(failure("A named folder is required"));
    }
    // On a hidden folder this is a no-op, and the answer matches a new folder's.
    let created = super::folders::create(runtime, normalized.into())?
        .receive()
        .await?;
    CREATED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(created.to_string());
    Ok(json!({"status": "ok", "folder_path": created}))
}

/// Once `confirm(first meeting, titles)` approves, moves each meeting on its own, reporting
/// moved, unchanged and failed meetings. A locked note counts as missing unless revealed.
pub async fn move_meetings<Confirm, Decision>(
    runtime: &RuntimeHandle,
    ids: Vec<String>,
    path: String,
    cancellation: CancellationToken,
    confirm: Confirm,
) -> Result<Value>
where
    Confirm: FnOnce(String, Vec<String>) -> Decision,
    Decision: std::future::Future<Output = Result<bool>>,
{
    if ids.is_empty() || ids.len() > 200 {
        return Err(failure("Provide between 1 and 200 meeting ids"));
    }
    let path = normalize_folder_path(&path).map_err(|_| failure(INVALID_PATH))?;
    if !path.is_empty() && !chat_paths(runtime).await?.contains(&path) {
        return Ok(json!({
            "status": "error",
            "message": "Destination folder does not exist. Use list_folders or create_folder first.",
            "results": [],
        }));
    }
    let mut seen = HashSet::new();
    let ids = ids
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect::<Vec<_>>();
    let open = crate::meeting::access::param();
    let open = open.as_str().unwrap_or("[]").to_owned();
    let (wanted, visible_open) = (json!(ids).to_string(), open.clone());
    let visible = runtime
        .read(cancellation.clone(), move |services| async move {
            services
                .executor
                .execute(
                    format!("SELECT id, title FROM sessions WHERE id IN (SELECT value FROM json_each(?)) AND deleted_at IS NULL AND {READABLE}"),
                    vec![json!(wanted), json!(visible_open)],
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    if let Some(first) = visible.first().and_then(|row| row["id"].as_str()) {
        let titles = visible
            .iter()
            .map(|row| match row["title"].as_str().map(str::trim) {
                Some(title) if !title.is_empty() => title.to_owned(),
                _ => "Untitled".to_owned(),
            })
            .collect();
        if !confirm(first.to_owned(), titles).await? {
            return Ok(crate::meeting::correction::declined(
                json!({"folder_path": path}),
            ));
        }
    }
    let mut results = Vec::new();
    for id in ids {
        if cancellation.is_cancelled() {
            return Err(ServiceError::Cancelled);
        }
        // Read again: a note relocked while the question was open must not move.
        let open = crate::meeting::access::param()
            .as_str()
            .unwrap_or("[]")
            .to_owned();
        let (meeting_id, destination) = (id.clone(), path.clone());
        let outcome = runtime
            .submit(move |services| async move {
                let rows = services
                    .executor
                    .execute(
                        format!("SELECT title, folder_path FROM sessions WHERE id = ? AND deleted_at IS NULL AND {READABLE}"),
                        vec![json!(meeting_id), json!(open)],
                    )
                    .await
                    .map_err(failure)?;
                let Some(row) = rows.first().cloned() else {
                    return Ok(None);
                };
                let previous = row["folder_path"].as_str().unwrap_or_default();
                let unchanged = normalize_folder_path(previous).ok().as_deref() == Some(&destination);
                if !unchanged {
                    move_notes(
                        &services.executor,
                        &services.vault,
                        &[json!(meeting_id)],
                        &destination,
                    )
                    .await?;
                }
                Ok(Some((row, unchanged)))
            })?
            .receive()
            .await;
        results.push(match outcome {
            Ok(Some((row, unchanged))) => json!({
                "meeting_id": id,
                "title": row["title"],
                "previous_folder_path": row["folder_path"],
                "status": if unchanged { "unchanged" } else { "moved" },
            }),
            Ok(None) => json!({"meeting_id": id, "status": "error", "message": "Meeting not found or deleted"}),
            Err(error) => json!({"meeting_id": id, "status": "error", "message": error.to_string()}),
        });
    }
    let count = |status: &str| {
        results
            .iter()
            .filter(|result| result["status"] == status)
            .count()
    };
    let failed = count("error");
    // The model's copy keeps only the failures.
    Ok(json!({
        "status": if failed == 0 { "ok" } else if failed == results.len() { "error" } else { "partial" },
        "folder_path": path,
        "moved": count("moved"),
        "unchanged": count("unchanged"),
        "failed": failed,
        "results": results.iter().filter(|result| result["status"] == "error").collect::<Vec<_>>(),
    }))
}

const DEFAULT_READ_CHARS: u32 = 16_000;
const MAX_READ_CHARS: u32 = 30_000;

fn readable_text(content_type: &str, filename: &str) -> bool {
    let extension = filename
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_lowercase())
        .unwrap_or_default();
    content_type.starts_with("text/")
        || matches!(
            content_type,
            "application/json" | "application/xml" | "application/javascript"
        )
        || matches!(
            extension.as_str(),
            "txt"
                | "md"
                | "markdown"
                | "csv"
                | "json"
                | "xml"
                | "html"
                | "css"
                | "js"
                | "ts"
                | "tsx"
        )
}

/// Reads a material from the mentioned folders. PDFs are reported as unreadable: the app
/// has no PDF text extraction yet.
pub async fn read_material(
    runtime: &RuntimeHandle,
    folders: &[String],
    material_id: String,
    max_chars: Option<u32>,
) -> Result<Value> {
    if folders.is_empty() {
        return Ok(json!({"status": "error", "message": "No folder is selected"}));
    }
    let folders = folders.to_vec();
    let id = material_id.clone();
    let found = runtime
        .read(CancellationToken::new(), move |services| async move {
            for folder in &folders {
                let rows = services
                    .executor
                    .execute(
                        "SELECT id, filename, relative_path, content_type, size_bytes FROM folder_attachments WHERE folder_path = ? AND id = ? AND deleted_at IS NULL LIMIT 1".into(),
                        vec![json!(folder), json!(id)],
                    )
                    .await
                    .map_err(failure)?;
                if let Some(row) = rows.into_iter().next() {
                    let disk = row["relative_path"]
                        .as_str()
                        .and_then(|path| path.rsplit('/').next())
                        .unwrap_or_default()
                        .to_owned();
                    let bytes = filesystem(&services.vault)
                        .folder_attachment_read(folder, &disk)
                        .map_err(|error| error.to_string());
                    return Ok(Some((row, bytes)));
                }
            }
            Ok(None)
        })?
        .receive()
        .await?;
    let Some((row, bytes)) = found else {
        return Ok(json!({
            "status": "error",
            "message": format!("Could not find folder material {material_id}"),
            "materialId": material_id,
        }));
    };
    let filename = row["filename"].as_str().unwrap_or_default();
    let content_type = row["content_type"].as_str().unwrap_or_default();
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(message) => {
            return Ok(
                json!({"status": "error", "message": message, "materialId": row["id"], "filename": filename}),
            );
        }
    };
    let base = json!({
        "status": "ok",
        "materialId": row["id"],
        "filename": filename,
        "contentType": content_type,
        "sizeBytes": row["size_bytes"],
    });
    let with = |mut base: Value, fields: Value| {
        if let (Some(base), Some(fields)) = (base.as_object_mut(), fields.as_object()) {
            base.extend(fields.clone());
        }
        base
    };
    let pdf = content_type == "application/pdf" || filename.to_lowercase().ends_with(".pdf");
    if pdf {
        return Ok(with(
            base,
            json!({
                "readable": false,
                "message": "Could not extract text from this PDF. Use the filename and folder notes.",
            }),
        ));
    }
    if !readable_text(content_type, filename) {
        return Ok(with(
            base,
            json!({
                "readable": false,
                "message": "This file is binary. Text extraction is not available yet; use the filename and folder notes.",
            }),
        ));
    }
    let limit = max_chars
        .unwrap_or(DEFAULT_READ_CHARS)
        .clamp(1_000, MAX_READ_CHARS) as usize;
    let text = String::from_utf8_lossy(&bytes);
    let truncated = text.chars().count() > limit;
    let text = if truncated {
        format!(
            "{}\n\n[Content truncated]",
            text.chars().take(limit).collect::<String>().trim_end()
        )
    } else {
        text.into_owned()
    };
    Ok(with(
        base,
        json!({"readable": true, "truncated": truncated, "contextText": text}),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[tokio::test]
    async fn moves_wait_for_approval_and_skip_locked_notes() {
        let dir = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: dir.path().join("folders.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let mut ids = Vec::new();
        for title in ["Open", "Private"] {
            let note = runtime
                .create_note(title.into())
                .unwrap()
                .receive()
                .await
                .unwrap();
            ids.push(note.summary.id.0.to_string());
        }
        let locked = ids[1].clone();
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "UPDATE sessions SET locked = 1 WHERE id = ?".into(),
                        vec![json!(locked)],
                    )
                    .await
                    .map_err(failure)
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        create(&runtime, "Projects".into()).await.unwrap();
        let folder_of = |id: String| {
            let runtime = runtime.clone();
            async move {
                runtime
                    .read(CancellationToken::new(), move |services| async move {
                        services
                            .executor
                            .execute(
                                "SELECT folder_path FROM sessions WHERE id = ?".into(),
                                vec![json!(id)],
                            )
                            .await
                            .map_err(failure)
                    })
                    .unwrap()
                    .receive()
                    .await
                    .unwrap()[0]["folder_path"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            }
        };

        let declined = move_meetings(
            &runtime,
            ids.clone(),
            "Projects".into(),
            CancellationToken::new(),
            |_, _| async { Ok(false) },
        )
        .await
        .unwrap();
        assert_eq!(declined["status"], "declined");
        assert_eq!(folder_of(ids[0].clone()).await, "");

        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let moved = move_meetings(
            &runtime,
            ids.clone(),
            "Projects".into(),
            CancellationToken::new(),
            move |_, titles| {
                *seen.lock().unwrap() = titles;
                async { Ok(true) }
            },
        )
        .await
        .unwrap();
        assert_eq!(*asked.lock().unwrap(), ["Open"]);
        assert_eq!(moved["moved"], 1);
        assert_eq!(moved["failed"], 1);
        assert!(!moved.to_string().contains("Private"), "{moved}");
        assert_eq!(folder_of(ids[0].clone()).await, "Projects");
        assert_eq!(folder_of(ids[1].clone()).await, "");
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_note_relocked_while_the_question_is_open_is_not_moved() {
        let dir = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: dir.path().join("relock.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let note = runtime
            .create_note("Vault note".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let id = note.summary.id.0.to_string();
        let locked = id.clone();
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "UPDATE sessions SET locked = 1 WHERE id = ?".into(),
                        vec![json!(locked)],
                    )
                    .await
                    .map_err(failure)
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        create(&runtime, "Projects".into()).await.unwrap();
        crate::meeting::access::open(&id);
        let relock = id.clone();
        let moved = move_meetings(
            &runtime,
            vec![id.clone()],
            "Projects".into(),
            CancellationToken::new(),
            move |_, _| {
                crate::meeting::access::close(&relock);
                async { Ok(true) }
            },
        )
        .await
        .unwrap();
        assert_eq!(moved["moved"], 0, "{moved}");
        assert_eq!(moved["failed"], 1, "{moved}");
        let rows = runtime
            .read(CancellationToken::new(), move |services| async move {
                services
                    .executor
                    .execute(
                        "SELECT folder_path FROM sessions WHERE id = ?".into(),
                        vec![json!(id)],
                    )
                    .await
                    .map_err(failure)
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(rows[0]["folder_path"], "");
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_hidden_folder_answers_exactly_like_one_that_never_existed() {
        let dir = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: dir.path().join("folders.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let sql = |sql: &'static str, params: Vec<Value>| {
            let runtime = runtime.clone();
            async move {
                runtime
                    .submit(move |services| async move {
                        services
                            .executor
                            .execute(sql.into(), params)
                            .await
                            .map_err(failure)
                    })
                    .unwrap()
                    .receive()
                    .await
                    .unwrap()
            }
        };
        let mut ids = Vec::new();
        for title in ["Private", "Open one", "Open two"] {
            let note = runtime
                .create_note(title.into())
                .unwrap()
                .receive()
                .await
                .unwrap();
            ids.push(note.summary.id.0.to_string());
        }
        // "Vault" holds only a locked note; "Atlas" never existed.
        sql(
            "UPDATE sessions SET locked = 1, folder_path = 'Vault' WHERE id = ?",
            vec![json!(ids[0])],
        )
        .await;
        sql(
            "INSERT INTO folders (id, path) VALUES ('vault', 'Vault'), ('vault-sub', 'Vault/Sub'), ('vault-sub-deep', 'Vault/Sub/Deep')",
            vec![],
        )
        .await;

        let mut answers = Vec::new();
        for (name, note) in [("Vault", &ids[1]), ("Atlas", &ids[2])] {
            let move_in = || {
                move_meetings(
                    &runtime,
                    vec![note.clone()],
                    name.into(),
                    CancellationToken::new(),
                    |_, _| async { Ok(true) },
                )
            };
            let seen = [
                move_in().await.unwrap(),
                list(&runtime, name.into(), 100, 0).await.unwrap(),
                create(&runtime, name.into()).await.unwrap(),
                list(&runtime, name.into(), 100, 0).await.unwrap(),
                move_in().await.unwrap(),
            ]
            .iter()
            .map(|answer| answer.to_string().replace(name, "<folder>"))
            .collect::<Vec<_>>();
            answers.push(seen);
        }
        assert_eq!(answers[0], answers[1]);
        assert!(answers[0][0].contains("does not exist"), "{:?}", answers[0]);
        assert!(answers[0][4].contains(r#""moved":1"#), "{:?}", answers[0]);
        // The notes really go into the existing folder, next to the locked note.
        let rows = sql(
            "SELECT folder_path FROM sessions WHERE id IN (?, ?) ORDER BY folder_path",
            vec![json!(ids[0]), json!(ids[1])],
        )
        .await;
        assert_eq!(rows[0]["folder_path"], "Vault");
        assert_eq!(rows[1]["folder_path"], "Vault");
        let catalog = sql(
            "SELECT COUNT(*) AS n FROM folders WHERE path = 'Vault'",
            vec![],
        )
        .await;
        assert_eq!(catalog[0]["n"], 1);
        runtime.shutdown().await.unwrap();
    }
}
