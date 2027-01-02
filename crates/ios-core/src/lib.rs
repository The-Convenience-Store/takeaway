//! The C functions the phone apps call, declared in `include/takeaway_core.h`.
//!
//! Nothing licensed GPL may be linked here: `.github/scripts/portable_crates.py` checks it.

use std::ffi::{CStr, CString, OsStr, c_char};
use std::fmt::Display;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use takeaway_db_app::ListSessions;
use takeaway_db_core::{APP_DB_MAX_CONNECTIONS, Db, DbStorage};
use takeaway_storage::{AppContainer, StorageRuntime};
use tokio::runtime::Runtime;

mod account;
mod import;
mod library;
mod notes;
mod recorder;
mod upload_calls;
pub mod uploads;

use account::{Account, Request, Token};
use recorder::{Action, Event, Recording};

pub struct TakeawayCore {
    runtime: Runtime,
    db: Arc<Db>,
    sessions: PathBuf,
    recording: Mutex<Option<Recording>>,
    /// None until the app hands over what the Keychain holds.
    account: Mutex<Option<Account>>,
}

impl TakeawayCore {
    fn open(application_support: &Path, documents: &Path) -> Result<Self, String> {
        let container = AppContainer::new(application_support, documents).map_err(text)?;
        let database = container.global_base().map_err(text)?.join("app.db");
        let sessions = container.vault_base().map_err(text)?.join("sessions");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(text)?;
        let db = runtime.block_on(async {
            let db =
                takeaway_db_core::open_app_db(DbStorage::Local(&database), APP_DB_MAX_CONNECTIONS)
                    .await
                    .map_err(text)?;
            takeaway_db_app::prepare_schema(&db).await.map_err(text)?;
            Ok::<_, String>(db)
        })?;
        Ok(Self {
            runtime,
            db: Arc::new(db),
            sessions,
            recording: Mutex::new(None),
            account: Mutex::new(None),
        })
    }

    fn list_notes(&self, limit: u32, offset: u32) -> Result<Value, String> {
        let notes = self
            .runtime
            .block_on(takeaway_db_app::list_sessions(
                self.db.pool(),
                ListSessions {
                    query: None,
                    series_id: None,
                    folder_path: None,
                    open_locked: None,
                    limit,
                    offset,
                },
            ))
            .map_err(text)?;
        serde_json::to_value(notes).map_err(text)
    }

    fn read_note(&self, id: &str) -> Result<Value, String> {
        let pool = self.db.pool();
        self.runtime.block_on(async {
            match takeaway_agent_access::readable(pool, id, "[]").await {
                Err(takeaway_agent_access::Error::NotFound(_)) => return Ok(Value::Null),
                readable => readable.map_err(text)?,
            }
            let export = takeaway_agent_access::get_meeting_export(pool, id.into())
                .await
                .map_err(text)?;
            let action_items = takeaway_db_app::list_note_action_items(pool, id)
                .await
                .map_err(text)?;
            let memo = library::memo_document(pool, id).await?.0;
            let transcript = export.transcript_lines();
            let clean_copy = export.clean_copy();
            let templates = takeaway_db_app::list_templates(pool).await.map_err(text)?;
            let template_title = |id: &str| {
                let template = templates.iter().find(|template| template.id == id)?;
                Some(template.title.as_str())
            };
            let note = export.meeting;
            let name = |id: &str| {
                note.participants
                    .iter()
                    .find(|person| !id.is_empty() && person.human_id == id)
                    .map(|person| person.display_name.as_str())
                    .unwrap_or_default()
            };
            Ok(json!({
                "id": note.id,
                "title": note.title,
                "created_at": note.created_at,
                "started_at": note.started_at,
                "ended_at": note.ended_at,
                "cut_off": recorder::cut_off(&self.sessions.join(id)),
                "memo": note.note.as_ref().map(|memo| memo.markdown.as_str()).unwrap_or_default(),
                "memo_text": takeaway_tiptap::document_text(&memo),
                "summaries": note.summaries.iter().map(|summary| json!({
                    "id": summary.id,
                    "title": summary.title,
                    "template_id": (!summary.template_id.is_empty()).then_some(&summary.template_id),
                    "template_title": template_title(&summary.template_id),
                    "markdown": summary.markdown,
                })).collect::<Vec<_>>(),
                "action_items": action_items.iter().map(|item| json!({
                    "id": item.id,
                    "text": item.text,
                    "done": matches!(item.status.as_str(), "done" | "completed"),
                    "due_at": item.due_at,
                    "assignee": name(&item.assignee_human_id),
                })).collect::<Vec<_>>(),
                "transcript": transcript.iter().map(|line| json!({
                    "speaker": line.speaker.as_ref().map(|(name, _)| name),
                    "start_ms": line.speaker.as_ref().map(|(_, start_ms)| start_ms),
                    "text": line.text,
                })).collect::<Vec<_>>(),
                "clean_copy": clean_copy.iter().map(|(speaker, text)| json!({
                    "speaker": speaker,
                    "text": text,
                })).collect::<Vec<_>>(),
            }))
        })
    }

    fn set_done(&self, item_id: &str, done: bool) -> Result<Value, String> {
        self.runtime
            .block_on(takeaway_db_app::set_action_item_done(
                self.db.pool(),
                item_id,
                done,
            ))
            .map(Value::Bool)
            .map_err(text)
    }

    fn recording(&self) -> MutexGuard<'_, Option<Recording>> {
        self.recording
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn with_account(
        &self,
        action: impl FnOnce(&mut Account) -> Result<Value, String>,
    ) -> Result<Value, String> {
        self.account
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .ok_or_else(|| "sign-in is not set up".into())
            .and_then(action)
    }

    /// Whose recordings these are. `signed_in` leaves out one whose session has ended.
    fn account_id(&self, signed_in: bool) -> Option<String> {
        let account = self.account.lock().unwrap_or_else(PoisonError::into_inner);
        account
            .as_ref()
            .filter(|account| !signed_in || account.signed_in())
            .and_then(|account| account.id())
            .map(Into::into)
    }

    fn start_recording(&self, title: &str, note_id: Option<&str>) -> Result<Value, String> {
        let account = self.account_id(false);
        let mut recording = self.recording();
        if recording.is_some() {
            return Err("already recording".into());
        }
        let id = match note_id {
            Some(id) => {
                let id = self.recordable(id, account.as_deref())?;
                // An imported file's note stays one. Best effort: it only costs the notes their day.
                let marked = self.runtime.block_on(
                    sqlx::query(
                        "INSERT OR IGNORE INTO app_settings (id, value_json) VALUES (?, ?)",
                    )
                    .bind(format!("{}{id}", uploads::IMPORTED_KEY))
                    .bind("false")
                    .execute(self.db.pool()),
                );
                if let Err(error) = marked {
                    tracing::warn!(?error, "recorded_here_not_marked");
                }
                id
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                // Saved before the first sound, so a recovered recording always has a note.
                self.new_note(&id, title, account, false)?;
                id
            }
        };
        *recording = Some(Recording::new(
            &self.sessions,
            id.clone(),
            now_ms(),
            recorder::clock_ms(),
        ));
        Ok(id.into())
    }

    /// An existing note, if `account` may add sound to it.
    fn recordable(&self, id: &str, account: Option<&str>) -> Result<String, String> {
        self.runtime
            .block_on(takeaway_agent_access::readable(self.db.pool(), id, "[]"))
            .map_err(text)?;
        if let Some(account) = account {
            // The sound already in it waits for whoever recorded it, and so would this.
            self.claim(id, account)?;
            if self.owner(id)?.as_deref() != Some(account) {
                return Err("another account recorded into this note".into());
            }
        }
        Ok(id.into())
    }

    fn new_note(
        &self,
        id: &str,
        title: &str,
        account: Option<String>,
        imported: bool,
    ) -> Result<(), String> {
        self.runtime.block_on(async {
            let mut tx = self
                .db
                .pool()
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(text)?;
            let now: String = sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')")
                .fetch_one(&mut *tx)
                .await
                .map_err(text)?;
            takeaway_db_app::insert_session(&mut tx, id, title, "", "", "", &now)
                .await
                .map_err(text)?;
            takeaway_db_app::insert_empty_session_note(&mut tx, id, "", &now)
                .await
                .map_err(text)?;
            takeaway_db_app::upsert_session_owner_human(&mut tx, id, &now)
                .await
                .map_err(text)?;
            let participant = uuid::Uuid::new_v4().to_string();
            takeaway_db_app::insert_owner_session_participant(&mut tx, &participant, id, &now)
                .await
                .map_err(text)?;
            sqlx::query("INSERT INTO app_settings (id, value_json) VALUES (?, ?)")
                .bind(format!("{}{id}", uploads::IMPORTED_KEY))
                .bind(Value::from(imported).to_string())
                .execute(&mut *tx)
                .await
                .map_err(text)?;
            if let Some(account) = account {
                sqlx::query("INSERT INTO app_settings (id, value_json) VALUES (?, ?)")
                    .bind(format!("{}{id}", uploads::OWNER_KEY))
                    .bind(Value::from(account).to_string())
                    .execute(&mut *tx)
                    .await
                    .map_err(text)?;
            }
            tx.commit().await.map_err(text)
        })
    }

    fn recording_status(&self) -> Value {
        self.recording().as_ref().map_or(Value::Null, |recording| {
            json!({
                "note_id": recording.note_id,
                "started_at": recording.started_at(),
                "interrupted": recording.is_interrupted(),
                "problem": recording.problem(),
            })
        })
    }

    fn stop_recording(&self) -> Result<Value, String> {
        // Held until the last piece is on disk, so nobody takes the recording for a finished one.
        let mut current = self.recording();
        let Some(recording) = current.take() else {
            return Ok(Value::Null);
        };
        let id = recording.note_id.clone();
        recording.finish().map(|()| id.into())
    }

    /// Those that wait to be transcribed, newest first, without the one being made.
    fn finished_recordings(&self) -> Result<Vec<recorder::Waiting>, String> {
        // Held throughout, so no recording can start while half-written pieces are renamed.
        let recording = self.recording();
        if recording.is_none() {
            recorder::recover(&self.sessions);
        }
        let mut waiting = recorder::waiting(&self.sessions).map_err(text)?;
        waiting.retain(|one| {
            recording
                .as_ref()
                .is_none_or(|recording| recording.note_id != one.note_id)
        });
        Ok(waiting)
    }

    fn waiting_recordings(&self) -> Result<Value, String> {
        let waiting = self.finished_recordings()?;
        let account = self.account_id(false);
        let mut waiting_for = Vec::new();
        for one in waiting {
            let owner = self.owner(&one.note_id)?;
            waiting_for.push((one, owner.is_some() && owner != account));
        }
        self.runtime.block_on(async {
            let mut shown = Vec::new();
            for (one, other_account) in waiting_for {
                match takeaway_agent_access::readable(self.db.pool(), &one.note_id, "[]").await {
                    Ok(_) => shown.push(json!({
                        "note_id": one.note_id,
                        "started_at": one.started_at,
                        "saved_ms": one.saved_ms,
                        "cut_off": one.cut_off,
                        "refused": self.refused(&one.note_id),
                        "other_account": other_account,
                    })),
                    Err(takeaway_agent_access::Error::NotFound(_)) => {}
                    Err(error) => return Err(text(error)),
                }
            }
            Ok(shown.into())
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_millis() as u64)
}

fn text(error: impl Display) -> String {
    error.to_string()
}

fn c_string(text: String) -> *mut c_char {
    CString::new(text.replace('\0', ""))
        .unwrap_or_default()
        .into_raw()
}

fn reply(result: Result<Value, String>) -> *mut c_char {
    c_string(match result {
        Ok(value) => json!({ "ok": value }).to_string(),
        Err(error) => json!({ "error": error }).to_string(),
    })
}

/// # Safety
/// `value` is null or a NUL-terminated string that outlives the result.
unsafe fn borrowed<'a>(value: *const c_char) -> Result<&'a CStr, String> {
    if value.is_null() {
        return Err("a required argument is missing".into());
    }
    Ok(unsafe { CStr::from_ptr(value) })
}

/// # Safety
/// The paths are null or NUL-terminated; `error` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_open(
    application_support: *const c_char,
    documents: *const c_char,
    error: *mut *mut c_char,
) -> *mut TakeawayCore {
    let path = |value| {
        unsafe { borrowed(value) }.map(|value| Path::new(OsStr::from_bytes(value.to_bytes())))
    };
    let opened = path(application_support)
        .and_then(|support| Ok((support, path(documents)?)))
        .and_then(|(support, documents)| TakeawayCore::open(support, documents));
    match opened {
        Ok(core) => Box::into_raw(Box::new(core)),
        Err(reason) => {
            if !error.is_null() {
                unsafe { error.write(c_string(reason)) };
            }
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_list_notes(
    core: *const TakeawayCore,
    limit: u32,
    offset: u32,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| core.list_notes(limit, offset)),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `note_id` is null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_read_note(
    core: *const TakeawayCore,
    note_id: *const c_char,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let id = unsafe { borrowed(note_id) }?.to_str().map_err(text)?;
                core.read_note(id)
            }),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `item_id` is null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_set_action_item_done(
    core: *const TakeawayCore,
    item_id: *const c_char,
    done: bool,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let id = unsafe { borrowed(item_id) }?.to_str().map_err(text)?;
                core.set_done(id, done)
            }),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `title` and `note_id` are null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_recording_start(
    core: *const TakeawayCore,
    title: *const c_char,
    note_id: *const c_char,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let title = unsafe { borrowed(title) }?.to_str().map_err(text)?;
                let note_id = if note_id.is_null() {
                    None
                } else {
                    Some(unsafe { borrowed(note_id) }?.to_str().map_err(text)?)
                };
                core.start_recording(title, note_id)
            }),
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn takeaway_clock_ms() -> u64 {
    recorder::clock_ms()
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `samples` is null or points to
/// `count` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_recording_write(
    core: *const TakeawayCore,
    samples: *const f32,
    count: usize,
    sample_rate: u32,
    heard_at: u64,
) -> bool {
    let Some(core) = (unsafe { core.as_ref() }) else {
        return false;
    };
    if samples.is_null() {
        return false;
    }
    let samples = unsafe { std::slice::from_raw_parts(samples, count) };
    // A buffer that arrives after stop belongs to nothing.
    core.recording()
        .as_mut()
        .is_none_or(|recording| recording.write(samples, sample_rate, heard_at).is_ok())
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_recording_event(core: *const TakeawayCore, event: i32) -> i32 {
    let action = unsafe { core.as_ref() }
        .zip(Event::from_code(event))
        .and_then(|(core, event)| Some(core.recording().as_mut()?.on_event(event)));
    action.unwrap_or(Action::Nothing) as i32
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_recording_status(core: *const TakeawayCore) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .map(TakeawayCore::recording_status),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_recording_stop(core: *const TakeawayCore) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(TakeawayCore::stop_recording),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_waiting_recordings(core: *const TakeawayCore) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(TakeawayCore::waiting_recordings),
    )
}

fn request(request: Request) -> Value {
    json!({ "id": request.id, "url": request.url, "form": request.form })
}

/// # Safety
/// `value` is null or a NUL-terminated string that outlives the result.
unsafe fn optional<'a>(value: *const c_char) -> Result<Option<&'a str>, String> {
    if value.is_null() {
        return Ok(None);
    }
    unsafe { borrowed(value) }?.to_str().map(Some).map_err(text)
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; the strings are null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_account_open(
    core: *const TakeawayCore,
    issuer: *const c_char,
    client_id: *const c_char,
    redirect: *const c_char,
    saved: *const c_char,
) -> *mut c_char {
    let required = |value| unsafe { borrowed(value) }?.to_str().map_err(text);
    reply((|| -> Result<Value, String> {
        let core = unsafe { core.as_ref() }.ok_or("the core is not open")?;
        let account = Account::new(
            required(issuer)?,
            required(client_id)?,
            required(redirect)?,
            unsafe { optional(saved) }?,
        )?;
        let signed_in = account.signed_in();
        *core.account.lock().unwrap_or_else(PoisonError::into_inner) = Some(account);
        Ok(signed_in.into())
    })())
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `provider` is null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_sign_in(
    core: *const TakeawayCore,
    provider: *const c_char,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let provider = unsafe { optional(provider) }?;
                core.with_account(|account| account.sign_in(provider).map(Value::from))
            }),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `address` is null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_sign_in_came_back(
    core: *const TakeawayCore,
    address: *const c_char,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let address = unsafe { borrowed(address) }?.to_str().map_err(text)?;
                core.with_account(|account| account.came_back(address).map(request))
            }),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `refused` is null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_token(
    core: *const TakeawayCore,
    refused: *const c_char,
) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                let refused = unsafe { optional(refused) }?;
                core.with_account(|account| {
                    Ok(match account.token(refused, now_ms() / 1000)? {
                        Token::Ready(token) => json!({ "token": token }),
                        Token::Refresh(refresh) => json!({ "request": request(refresh) }),
                        Token::Wait => json!({}),
                        Token::SignedOut => json!({ "signed_out": true }),
                    })
                })
            }),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `body` is null or readable for
/// `length` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_account_answer(
    core: *const TakeawayCore,
    id: u64,
    status: u16,
    body: *const u8,
    length: usize,
) -> *mut c_char {
    let body: &[u8] = if body.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(body, length) }
    };
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                core.with_account(|account| {
                    let save = account.answered(id, status, body, now_ms() / 1000)?;
                    Ok(json!({ "save": save }))
                })
            }),
    )
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_sign_out(core: *const TakeawayCore) -> *mut c_char {
    reply(
        unsafe { core.as_ref() }
            .ok_or_else(|| "the core is not open".into())
            .and_then(|core| {
                core.with_account(|account| {
                    Ok(json!({ "request": account.sign_out()?.map(request) }))
                })
            }),
    )
}

/// # Safety
/// `string` is null or came from this library and is not freed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_string_free(string: *mut c_char) {
    if !string.is_null() {
        drop(unsafe { CString::from_raw(string) });
    }
}

/// # Safety
/// `core` is null or came from `takeaway_open`, and no other call is using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_close(core: *mut TakeawayCore) {
    if !core.is_null() {
        let core = unsafe { Box::from_raw(core) };
        if let Err(error) = core.stop_recording() {
            tracing::warn!(error, "recording_not_saved_at_close");
        }
        core.runtime.block_on(core.db.pool().close());
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod upload_tests;
