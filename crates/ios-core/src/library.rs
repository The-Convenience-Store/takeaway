//! Lists across all notes, from the same queries the Mac and its agents use.

use std::ffi::c_char;
use std::path::Path;

use serde_json::{Value, json};
use sqlx::SqlitePool;
use takeaway_agent_access::{ListFoldersInput, MAX_LIST_LIMIT};
use takeaway_db_app::{
    COMING_EVENTS_SQL, DocumentBase, ListSessions, SaveDocumentError, SessionDocumentRow,
    TemplateOrderKey, template_order,
};
use takeaway_db_execute::DbExecutor;

use super::notes::DONE_KEY;
use super::uploads::{IMPORTED_KEY, OWNER_KEY};
use super::{TakeawayCore, borrowed, reply, text};

/// My notes as a document, and the row it is stored in, if it was ever saved.
pub async fn memo_document(
    pool: &SqlitePool,
    note_id: &str,
) -> Result<(Value, Option<SessionDocumentRow>), String> {
    let row = takeaway_db_app::get_session_note(pool, note_id)
        .await
        .map_err(text)?;
    let document = match &row {
        Some(row) if row.body_format == "markdown" => {
            takeaway_tiptap::md_to_tiptap_json(&row.body)?
        }
        Some(row) if !row.body.is_empty() => serde_json::from_str(&row.body).map_err(text)?,
        _ => json!({ "type": "doc" }),
    };
    Ok((document, row))
}

impl TakeawayCore {
    fn list_action_items(&self) -> Result<Value, String> {
        let items = self
            .runtime
            .block_on(takeaway_db_app::list_action_items(self.db.pool()))
            .map_err(text)?;
        Ok(items
            .into_iter()
            .map(|item| {
                json!({
                    "id": item.id,
                    "text": item.text,
                    "done": matches!(item.status.as_str(), "done" | "completed"),
                    "due_at": item.due_at,
                    "assignee": item.assignee_name,
                    "note_id": item.session_id,
                    "note_title": item.session_title,
                    "note_at": item.session_at,
                })
            })
            .collect())
    }

    fn list_folders(&self) -> Result<Value, String> {
        let mut folders = Vec::new();
        loop {
            let page = self
                .runtime
                .block_on(takeaway_agent_access::list_folders(
                    self.db.pool(),
                    ListFoldersInput {
                        limit: Some(MAX_LIST_LIMIT),
                        offset: Some(folders.len() as u32),
                        ..Default::default()
                    },
                ))
                .map_err(text)?;
            let last = page.folders.len() < MAX_LIST_LIMIT as usize;
            folders.extend(page.folders);
            if last {
                return serde_json::to_value(folders).map_err(text);
            }
        }
    }

    fn list_folder_notes(&self, folder: &str, limit: u32, offset: u32) -> Result<Value, String> {
        let notes = self
            .runtime
            .block_on(takeaway_db_app::list_sessions(
                self.db.pool(),
                ListSessions {
                    query: None,
                    series_id: None,
                    folder_path: Some(folder),
                    open_locked: None,
                    limit,
                    offset,
                },
            ))
            .map_err(text)?;
        serde_json::to_value(notes).map_err(text)
    }

    fn search_notes(&self, words: &str, limit: u32) -> Result<Value, String> {
        let notes = self
            .runtime
            .block_on(takeaway_db_app::search_sessions(
                self.db.pool(),
                words,
                limit,
            ))
            .map_err(text)?;
        serde_json::to_value(notes).map_err(text)
    }

    fn list_templates(&self) -> Result<Value, String> {
        let mut templates = self
            .runtime
            .block_on(takeaway_db_app::list_templates(self.db.pool()))
            .map_err(text)?;
        templates.sort_by(|a, b| {
            let [a, b] = [a, b].map(|template| TemplateOrderKey {
                title: &template.title,
                pinned: template.pinned,
                pin_order: template.pin_order,
            });
            template_order(a, b, false)
        });
        Ok(templates
            .into_iter()
            .map(|template| json!({ "id": template.id, "title": template.title }))
            .collect())
    }

    /// False when nobody may see the note: it is locked or gone.
    async fn is_readable(&self, note_id: &str) -> Result<bool, String> {
        match takeaway_agent_access::readable(self.db.pool(), note_id, "[]").await {
            Ok(()) => Ok(true),
            Err(takeaway_agent_access::Error::NotFound(_)) => Ok(false),
            Err(error) => Err(text(error)),
        }
    }

    /// Removes a meeting for good: first its sound and what waits to be sent, then every row.
    /// False when there was no such meeting.
    fn delete_note(&self, id: &str) -> Result<Value, String> {
        if self
            .recording()
            .as_ref()
            .is_some_and(|one| one.note_id == id)
        {
            return Err("stop the recording before deleting it".into());
        }
        self.runtime.block_on(async {
            let found: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ?)")
                    .bind(id)
                    .fetch_one(self.db.pool())
                    .await
                    .map_err(text)?;
            // The folder's name is the id, so an id that is a path must not get this far.
            if !found || Path::new(id).file_name() != Some(id.as_ref()) {
                return Ok(false.into());
            }
            // The folder first: if it can't go, the meeting stays listed to be deleted again.
            match std::fs::remove_dir_all(self.sessions.join(id)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(text(error));
                }
                _ => {}
            }
            let mut tx = self.db.pool().begin().await.map_err(text)?;
            takeaway_db_app::purge_local_session(&mut tx, id)
                .await
                .map_err(text)?;
            sqlx::query("DELETE FROM app_settings WHERE id IN (?, ?, ?)")
                .bind(format!("{OWNER_KEY}{id}"))
                .bind(format!("{IMPORTED_KEY}{id}"))
                .bind(format!("{DONE_KEY}{id}"))
                .execute(&mut *tx)
                .await
                .map_err(text)?;
            tx.commit().await.map_err(text)?;
            Ok(true.into())
        })
    }

    pub(crate) fn executor(&self) -> DbExecutor {
        DbExecutor::new(self.db.clone())
    }

    fn save_memo(&self, note_id: &str, new: &str, base: &str) -> Result<Value, String> {
        self.runtime.block_on(async {
            if !self.is_readable(note_id).await? {
                return Ok(false.into());
            }
            let (document, row) = memo_document(self.db.pool(), note_id).await?;
            if takeaway_tiptap::document_text(&document) != base {
                return Ok(false.into());
            }
            if new == base {
                return Ok(true.into());
            }
            let body = takeaway_tiptap::with_document_text(&document, new, &mut || {
                uuid::Uuid::new_v4().to_string()
            })
            .to_string();
            let stored = match &row {
                Some(row) => DocumentBase {
                    id: &row.id,
                    session_id: note_id,
                    body_format: &row.body_format,
                    body: &row.body,
                    updated_at: &row.updated_at,
                },
                None => DocumentBase {
                    id: note_id,
                    session_id: note_id,
                    body_format: "prosemirror_json",
                    body: "",
                    updated_at: "",
                },
            };
            let executor = self.executor();
            match takeaway_db_app::save_document(&executor, stored, &body, false).await {
                Err(SaveDocumentError::Conflict) => return Ok(false.into()),
                saved => saved.map_err(text)?,
            };
            takeaway_db_app::mirror_document_tasks(&executor, stored.id, note_id, &body)
                .await
                .map_err(text)?;
            Ok(true.into())
        })
    }

    /// The timed meetings of the coming week that have not ended, like the Mac's Coming up.
    fn list_events(&self) -> Result<Value, String> {
        let executor = self.executor();
        self.runtime.block_on(async {
            let mut events = executor
                .execute(
                    format!(
                        "SELECT e.id, coming.title, e.started_at, e.ended_at, e.is_all_day,
                                e.location, e.meeting_link
                         FROM ({COMING_EVENTS_SQL}) AS coming JOIN events AS e ON e.id = coming.id
                         WHERE e.is_all_day = 0
                           AND julianday(COALESCE(NULLIF(e.ended_at, ''), e.started_at))
                               > julianday('now')
                         ORDER BY julianday(e.started_at), e.id"
                    ),
                    vec![],
                )
                .await
                .map_err(text)?;
            for event in &mut events {
                let id = event["id"].as_str().unwrap_or_default();
                let note = takeaway_db_app::find_event_note(&executor, id)
                    .await
                    .map_err(text)?;
                let note = match note {
                    Some(note) if self.is_readable(&note).await? => note.into(),
                    _ => Value::Null,
                };
                event["is_all_day"] = (event["is_all_day"] == 1).into();
                event["note_id"] = note;
            }
            Ok(events.into())
        })
    }

    fn note_for_event(&self, event_id: &str) -> Result<Value, String> {
        self.runtime.block_on(async {
            let note = takeaway_db_app::open_event_note(&self.executor(), event_id, None, || ())
                .await
                .map_err(text)?;
            if !self.is_readable(&note).await? {
                return Err("this meeting's note is locked".into());
            }
            Ok(note.into())
        })
    }
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `note_id` is null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_delete_note(
    core: *const TakeawayCore,
    note_id: *const c_char,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let id = unsafe { borrowed(note_id) }?.to_str().map_err(text)?;
                core.delete_note(id)
            }),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_list_action_items(core: *const TakeawayCore) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(TakeawayCore::list_action_items),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_list_folders(core: *const TakeawayCore) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(TakeawayCore::list_folders),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `folder` is null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_list_folder_notes(
    core: *const TakeawayCore,
    folder: *const c_char,
    limit: u32,
    offset: u32,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let folder = unsafe { borrowed(folder) }?.to_str().map_err(text)?;
                core.list_folder_notes(folder, limit, offset)
            }),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_list_templates(core: *const TakeawayCore) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(TakeawayCore::list_templates),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_list_events(core: *const TakeawayCore) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(TakeawayCore::list_events),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; the strings are null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_note_for_event(
    core: *const TakeawayCore,
    event_id: *const c_char,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let event_id = unsafe { borrowed(event_id) }?.to_str().map_err(text)?;
                core.note_for_event(event_id)
            }),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; the strings are null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_save_memo(
    core: *const TakeawayCore,
    note_id: *const c_char,
    new: *const c_char,
    base: *const c_char,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let note_id = unsafe { borrowed(note_id) }?.to_str().map_err(text)?;
                let new = unsafe { borrowed(new) }?.to_str().map_err(text)?;
                let base = unsafe { borrowed(base) }?.to_str().map_err(text)?;
                core.save_memo(note_id, new, base)
            }),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; the strings are null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_search_notes(
    core: *const TakeawayCore,
    words: *const c_char,
    limit: u32,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let words = unsafe { borrowed(words) }?.to_str().map_err(text)?;
                core.search_notes(words, limit)
            }),
    )
}
