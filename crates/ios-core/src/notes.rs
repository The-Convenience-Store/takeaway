//! Written notes for recordings made on this phone. The app sends the request, as it does uploads;
//! the prompts and the document are the Mac's (`takeaway_agent_access::notes`).

use std::ffi::c_char;

use serde_json::{Value, json};
use takeaway_agent_access::notes;

use crate::uploads::{Next, OWNER_KEY};
use crate::{TakeawayCore, borrowed, reply, text};

/// Set once a note needs no request again: written, too short, or refused.
pub(crate) const DONE_KEY: &str = "phone_notes:";

impl TakeawayCore {
    /// The requests to make now: transcribed recordings of this account that have no notes yet.
    pub(crate) fn pending_notes(&self) -> Result<Value, String> {
        let Some(account) = self.account_id(true) else {
            return Ok(json!([]));
        };
        let ids: Vec<String> = self
            .runtime
            .block_on(
                sqlx::query_scalar(
                    "SELECT s.id FROM sessions s
                     JOIN app_settings o ON o.id = ?1 || s.id AND o.value_json ->> '$' = ?3
                     WHERE s.deleted_at IS NULL AND s.locked = 0
                       AND EXISTS (SELECT 1 FROM transcripts t WHERE t.session_id = s.id AND t.deleted_at IS NULL)
                       AND NOT EXISTS (SELECT 1 FROM app_settings d WHERE d.id = ?2 || s.id)
                     ORDER BY s.created_at",
                )
                .bind(OWNER_KEY)
                .bind(DONE_KEY)
                .bind(&account)
                .fetch_all(self.db.pool()),
            )
            .map_err(text)?;
        let mut pending = Vec::new();
        for id in ids {
            if !self.transcribed(&id)? {
                continue;
            }
            let export = self
                .runtime
                .block_on(takeaway_agent_access::get_meeting_export(
                    self.db.pool(),
                    id.clone(),
                ))
                .map_err(text)?;
            if export
                .meeting
                .summaries
                .iter()
                .any(|one| !one.markdown.trim().is_empty())
            {
                self.done(&id, "written")?;
                continue;
            }
            match notes::request(&export)? {
                Some(body) => pending.push(json!({ "note_id": id, "body": body })),
                None => self.done(&id, "short")?,
            }
        }
        Ok(pending.into())
    }

    /// Takes the answer. `status` is 0 when none came.
    pub(crate) fn notes_answered(
        &self,
        note: &str,
        status: u16,
        body: &[u8],
    ) -> Result<Next, String> {
        match status {
            200 => {
                let Some(markdown) = notes::reply_text(body) else {
                    return Ok(Next::Wait);
                };
                self.write_notes(note, &markdown)?;
                Ok(Next::GoOn)
            }
            401 => Ok(Next::Renew),
            402 | 403 => Ok(Next::Stop),
            400 | 413 | 422 => {
                self.done(note, "refused")?;
                Ok(Next::GoOn)
            }
            _ => Ok(Next::Wait),
        }
    }

    fn write_notes(&self, note: &str, markdown: &str) -> Result<(), String> {
        let document = notes::summary_document(markdown)?;
        let body = document.to_string();
        let id = uuid::Uuid::new_v4().to_string();
        let executor = self.executor();
        self.runtime.block_on(async {
            sqlx::query(
                "INSERT INTO session_documents (id, session_id, kind, template_id, title, body_format, body)
                 SELECT ?, id, 'summary', '', 'Summary', 'prosemirror_json', ? FROM sessions
                 WHERE id = ? AND deleted_at IS NULL AND locked = 0",
            )
            .bind(&id)
            .bind(&body)
            .bind(note)
            .execute(self.db.pool())
            .await
            .map_err(text)?;
            if let Some(heading) = notes::first_heading(&document) {
                sqlx::query(
                    "UPDATE sessions SET title = ? WHERE id = ? AND TRIM(COALESCE(title, '')) IN ('', 'Untitled note')",
                )
                .bind(heading)
                .bind(note)
                .execute(self.db.pool())
                .await
                .map_err(text)?;
            }
            // The notes stay saved whatever the Action items mirror does, as on the Mac.
            if let Err(error) =
                takeaway_db_app::mirror_document_tasks(&executor, &id, note, &body).await
            {
                tracing::warn!(%error, "notes_tasks_not_mirrored");
            }
            Ok::<_, String>(())
        })?;
        self.done(note, "written")
    }

    fn done(&self, note: &str, why: &str) -> Result<(), String> {
        self.runtime
            .block_on(
                sqlx::query("INSERT OR IGNORE INTO app_settings (id, value_json) VALUES (?, ?)")
                    .bind(format!("{DONE_KEY}{note}"))
                    .bind(Value::from(why).to_string())
                    .execute(self.db.pool()),
            )
            .map(|_| ())
            .map_err(text)
    }
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_pending_notes(core: *const TakeawayCore) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(TakeawayCore::pending_notes),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `note_id` is null or
/// NUL-terminated; `body` is null or readable for `length` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_notes_answered(
    core: *const TakeawayCore,
    note_id: *const c_char,
    status: u16,
    body: *const u8,
    length: usize,
) -> *mut c_char {
    let body: &[u8] = if body.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(body, length) }
    };
    reply((|| -> Result<Value, String> {
        let core = unsafe { core.as_ref() }.ok_or("the core is not open")?;
        let note = unsafe { borrowed(note_id) }?.to_str().map_err(text)?;
        Ok(core.notes_answered(note, status, body)?.word().into())
    })())
}
