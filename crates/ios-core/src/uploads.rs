//! Which recordings still have to be sent for transcription, and what came back. The app sends the
//! requests, since a phone carries on an upload after the app is paused only when the system makes it.
//! Everything known is on disk beside the sound, so a relaunch carries on where it stopped.
//!
//! The hosted API runs and bills a piece once per name, and the name holds the digest of its bytes.
//! A piece handed out once is therefore asked about before it is ever sent again.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use takeaway_db_app::{BatchTranscriptInsert, BatchTranscriptReplace};
use takeaway_recording_store::{
    RecoveryAudioChunk, acknowledge_recovery_chunk, gap_extension, list_recovery_chunks_after,
    write_gap_audio,
};

use crate::{TakeawayCore, text};

/// Whose recording a note is, before the note id. Only that account may send it.
pub const OWNER_KEY: &str = "phone_recorded_by:";
/// Whether a note's sound came in as a file, before the note id. Written with the note.
pub const IMPORTED_KEY: &str = "phone_imported:";

/// One request to make, then to pass to [`TakeawayCore::answered`].
#[derive(Debug)]
pub struct Upload {
    pub note_id: String,
    pub name: String,
    /// Send this file: `POST /stt/jobs?meeting_id=<note_id>` with the name in `x-takeaway-chunk`.
    /// None: it may have arrived already, so only ask: `GET /stt/jobs/<name>`.
    pub file: Option<PathBuf>,
    /// Send it with `x-takeaway-retranscribe: 1`: new work, which only the person may ask for.
    pub retranscribe: bool,
}

/// What to do after an answer.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// Take the next [`TakeawayCore::pending_uploads`].
    GoOn,
    /// Not ready, busy or offline: the same, a little later.
    Wait,
    /// The token was refused: ask for one that isn't it, then go on.
    Renew,
    /// Out of hours: nothing more can go until the person acts.
    Stop,
}

impl Next {
    /// As the C calls say it.
    pub(crate) fn word(&self) -> &'static str {
        match self {
            Next::GoOn => "go_on",
            Next::Wait => "wait",
            Next::Renew => "renew",
            Next::Stop => "stop",
        }
    }
}

struct Piece {
    chunk: RecoveryAudioChunk,
    name: String,
    file: PathBuf,
}

impl Piece {
    fn beside(&self, kind: &str) -> PathBuf {
        beside(&self.file, &self.name, kind)
    }

    fn has(&self, kind: &str) -> bool {
        self.beside(kind).exists()
    }
}

/// `answer` is a piece's transcript, `sent` says it was handed out, `refused` why it can't be taken.
/// They go by name: a silent stretch can sound the same twice, and is then sent once.
fn beside(piece: &Path, name: &str, kind: &str) -> PathBuf {
    piece.with_file_name(format!("{name}.{kind}"))
}

impl TakeawayCore {
    /// The requests to make now, oldest first. `in_flight` are the names of those still under way,
    /// also from before a relaunch. Saves the transcript of every recording that is complete.
    pub fn pending_uploads(&self, in_flight: &HashSet<String>) -> Result<Vec<Upload>, String> {
        let Some(account) = self.account_id(true) else {
            return Ok(Vec::new());
        };
        let mut waiting = self.finished_recordings()?;
        waiting.reverse();
        let mut uploads = Vec::new();
        for one in waiting {
            // A damaged folder must not hold up the other recordings, so it is only logged.
            if let Err(error) = self.pending_for(&one.note_id, &account, in_flight, &mut uploads) {
                tracing::warn!(error, "recording_upload_not_ready");
            }
        }
        Ok(uploads)
    }

    fn pending_for(
        &self,
        note: &str,
        account: &str,
        in_flight: &HashSet<String>,
        uploads: &mut Vec<Upload>,
    ) -> Result<(), String> {
        // A deleted note's sound is never sent.
        if !self.note_exists(note)? {
            return Ok(());
        }
        if self.owner(note)?.is_some_and(|owner| owner != account) {
            return Ok(());
        }
        // Made before anyone signed in: it goes with whoever sends it first.
        self.claim(note, account)?;
        let session = self.sessions.join(note);
        for pieces in captures(&session, note)?.into_values() {
            let waiting: Vec<_> = pieces
                .iter()
                .filter(|piece| !piece.has("answer") && !piece.has("refused"))
                .collect();
            if waiting.is_empty() {
                self.save(&session, note, &pieces)?;
            }
            for piece in waiting {
                if in_flight.contains(&piece.name)
                    || uploads.iter().any(|upload| upload.name == piece.name)
                {
                    continue;
                }
                let ask = piece.has("sent");
                if !ask {
                    write(&piece.beside("sent"), b"").map_err(text)?;
                }
                uploads.push(Upload {
                    note_id: note.into(),
                    name: piece.name.clone(),
                    file: (!ask).then(|| piece.file.clone()),
                    retranscribe: piece.has("again"),
                });
            }
        }
        Ok(())
    }

    /// Takes the answer to `upload`. `status` is 0 when none came.
    pub fn answered(&self, upload: &Upload, status: u16, body: &[u8]) -> Result<Next, String> {
        let any = self
            .sessions
            .join(&upload.note_id)
            .join("audio-recovery/piece");
        let sent = beside(&any, &upload.name, "sent");
        if !sent.exists() {
            return Err("this piece is not being sent".into());
        }
        match status {
            200 => {
                // Checked before it is kept: a login page from a hotel's Wi-Fi is also a 200.
                words(body, &upload.name, 0, 0)?;
                write(&beside(&any, &upload.name, "answer"), body).map_err(text)?;
                Ok(Next::GoOn)
            }
            // It never arrived, or it ended with nothing to show.
            404 | 502 if upload.file.is_none() => {
                std::fs::remove_file(sent).map_err(text)?;
                Ok(Next::GoOn)
            }
            401 => Ok(Next::Renew),
            402 | 403 => Ok(Next::Stop),
            // Sending it again can't help. Its sound stays, and the rest goes on without it.
            400 | 410 | 411 | 413 | 415 | 422 => {
                let status = status.to_string();
                write(&beside(&any, &upload.name, "refused"), status.as_bytes()).map_err(text)?;
                Ok(Next::GoOn)
            }
            _ => Ok(Next::Wait),
        }
    }

    /// Whether nothing of a note's sound is still to be sent.
    pub(crate) fn transcribed(&self, note: &str) -> Result<bool, String> {
        Ok(captures(&self.sessions.join(note), note)?
            .values()
            .flatten()
            .all(|piece| piece.has("refused")))
    }

    /// The person asks for a note's refused pieces to be tried again.
    pub fn retry_refused(&self, note: &str) -> Result<(), String> {
        for piece in captures(&self.sessions.join(note), note)?
            .into_values()
            .flatten()
        {
            let Ok(status) = std::fs::read(piece.beside("refused")) else {
                continue;
            };
            // 410: transcribed once already, and only new work gets it again.
            if status == b"410" {
                write(&piece.beside("again"), b"").map_err(text)?;
            }
            // `refused` goes last: until then, a quit leaves it to be asked for again.
            for kind in ["sent", "refused"] {
                match std::fs::remove_file(piece.beside(kind)) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        return Err(text(error));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Whether some of a note's sound was refused, and can be tried again.
    pub(crate) fn refused(&self, note: &str) -> bool {
        std::fs::read_dir(self.sessions.join(note).join("audio-recovery")).is_ok_and(|files| {
            files
                .flatten()
                .any(|file| file.path().extension().is_some_and(|end| end == "refused"))
        })
    }

    /// The account that recorded a note, if one was known.
    pub(crate) fn owner(&self, note: &str) -> Result<Option<String>, String> {
        self.runtime
            .block_on(
                sqlx::query_scalar("SELECT value_json ->> '$' FROM app_settings WHERE id = ?")
                    .bind(format!("{OWNER_KEY}{note}"))
                    .fetch_optional(self.db.pool()),
            )
            .map_err(text)
    }

    pub(crate) fn claim(&self, note: &str, account: &str) -> Result<(), String> {
        self.runtime
            .block_on(
                sqlx::query("INSERT OR IGNORE INTO app_settings (id, value_json) VALUES (?, ?)")
                    .bind(format!("{OWNER_KEY}{note}"))
                    .bind(Value::from(account).to_string())
                    .execute(self.db.pool()),
            )
            .map(|_| ())
            .map_err(text)
    }

    fn note_exists(&self, id: &str) -> Result<bool, String> {
        self.runtime
            .block_on(
                sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ? AND deleted_at IS NULL)",
                )
                .bind(id)
                .fetch_one(self.db.pool()),
            )
            .map_err(text)
    }

    /// Saves one recording's transcript, then lets go of the pieces it came from. The whole
    /// recording beside them stays.
    fn save(&self, session: &Path, note: &str, pieces: &[Piece]) -> Result<(), String> {
        let answered = || pieces.iter().filter(|piece| piece.has("answer"));
        let Some(first) = answered().next() else {
            return Ok(());
        };
        let started_at = first.chunk.capture_started_at;
        let (mut heard, mut speakers) = (Vec::new(), Vec::new());
        for piece in answered() {
            let answer = std::fs::read(piece.beside("answer")).map_err(text)?;
            // The same ids every time, so a quit before letting go never adds the words twice.
            let piece_id = format!("{note}:{}", piece.chunk.id);
            let (words, hints) = words(
                &answer,
                &piece_id,
                piece.chunk.audio_start_ms,
                piece.chunk.start_ms,
            )?;
            heard.extend(words);
            speakers.extend(hints);
        }
        // The same name every time, so a quit between saving and letting go never saves it twice.
        let id = format!("{note}:{started_at}");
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
            let saved: Option<(String, String)> = sqlx::query_as(
                "SELECT words_json, speaker_hints_json FROM transcripts WHERE id = ?",
            )
            .bind(&id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(text)?;
            if let Some((words, hints)) = saved {
                // A piece that was refused at first joins the words around it.
                sqlx::query(
                    "UPDATE transcripts SET words_json = ?, speaker_hints_json = ?, updated_at = ?
                     WHERE id = ?",
                )
                .bind(joined(&words, heard)?)
                .bind(joined(&hints, speakers)?)
                .bind(now)
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(text)?;
            } else if !heard.is_empty() {
                let imported: Option<i64> =
                    sqlx::query_scalar("SELECT value_json ->> '$' FROM app_settings WHERE id = ?")
                        .bind(format!("{IMPORTED_KEY}{note}"))
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(text)?;
                let insert = BatchTranscriptInsert {
                    id,
                    session_id: note.into(),
                    owner_user_id: String::new(),
                    // Not known is not the microphone: a wrong day is worse than none.
                    source: if imported == Some(0) {
                        "live_capture"
                    } else {
                        "batch_transcription"
                    },
                    created_at: now,
                    started_at_ms: started_at as f64,
                    memo: String::new(),
                    provider: "takeaway".into(),
                    model: String::new(),
                    words_json: Value::from(heard).to_string(),
                    speaker_hints_json: Value::from(speakers).to_string(),
                };
                let beside_others = BatchTranscriptReplace {
                    replace_session: false,
                    replace_transcript_id: None,
                };
                if !takeaway_db_app::insert_batch_transcript(&mut tx, &insert, &beside_others)
                    .await
                    .map_err(text)?
                {
                    return Err("the note is gone".to_owned());
                }
            }
            tx.commit().await.map_err(text)
        })?;
        let done: Vec<_> = answered().collect();
        for piece in &done {
            acknowledge_recovery_chunk(session, &piece.chunk.id).map_err(text)?;
        }
        // Only once every piece is gone: until then, an answer keeps its piece from being sent.
        for piece in done {
            for file in [
                piece.beside("answer"),
                piece.beside("sent"),
                piece.beside("again"),
                piece.file.clone(),
            ] {
                let _ = std::fs::remove_file(file);
            }
        }
        Ok(())
    }
}

/// `saved` with what is new in `more`, in the order it was said.
fn joined(saved: &str, more: Vec<Value>) -> Result<String, String> {
    let mut all: Vec<Value> = serde_json::from_str(saved).map_err(text)?;
    let known: HashSet<String> = all
        .iter()
        .filter_map(|one| one["id"].as_str().map(Into::into))
        .collect();
    all.extend(
        more.into_iter()
            .filter(|one| !one["id"].as_str().is_some_and(|id| known.contains(id))),
    );
    all.sort_by_key(|one| one["start_ms"].as_i64());
    Ok(Value::from(all).to_string())
}

/// A note's pieces by the recording they belong to, in order.
fn captures(session: &Path, note: &str) -> Result<BTreeMap<u64, Vec<Piece>>, String> {
    let mut captures = BTreeMap::<u64, Vec<Piece>>::new();
    let mut after = None;
    loop {
        let page = list_recovery_chunks_after(session, after).map_err(text)?;
        let Some(last) = page.last() else {
            return Ok(captures);
        };
        after = Some((last.capture_started_at, last.start_ms));
        for chunk in page {
            let mut file = PathBuf::from(&chunk.path);
            if chunk.id.ends_with(".gap") {
                // Its sound is only in the whole recording. Whole or not at all, as an upload may be
                // reading it.
                file = file.with_file_name(format!("{}.{}", chunk.id, gap_extension(&file)));
                if !file.exists() {
                    let temporary = file.with_extension("tmp");
                    write_gap_audio(Path::new(&chunk.path), &temporary)
                        .and_then(|()| std::fs::rename(&temporary, &file))
                        .map_err(text)?;
                }
            }
            // shortcut: every waiting piece is read on every call, a megabyte for each three
            // minutes; keep the names beside the pieces if a long backlog is slow on a phone.
            let name = name(note, &file).map_err(text)?;
            captures
                .entry(chunk.capture_started_at)
                .or_default()
                .push(Piece { chunk, name, file });
        }
    }
}

/// The hosted API's name for a piece: the note, then the first 32 hex of the SHA-256 of its bytes.
fn name(note: &str, file: &Path) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(file)?.read_to_end(&mut bytes)?;
    let digest: String = Sha256::digest(&bytes)[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(format!("chunk_{note}_{digest}"))
}

/// Whole or not at all, and on the disk before anything relies on it.
fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(temporary, path)
}

/// An answer's words and who said them, as transcripts keep them. The piece's sound starts
/// `offset_ms` into the recording; what is said before `from_ms` is in the piece before it too.
fn words(
    answer: &[u8],
    piece_id: &str,
    offset_ms: u64,
    from_ms: u64,
) -> Result<(Vec<Value>, Vec<Value>), String> {
    let invalid = || "the transcript can't be read".to_owned();
    let answer: Value = serde_json::from_slice(answer).map_err(|_| invalid())?;
    let channels = answer["results"]["channels"]
        .as_array()
        .ok_or_else(invalid)?;
    let (mut words, mut speakers) = (Vec::new(), Vec::new());
    for word in channels
        .iter()
        .filter_map(|channel| channel["alternatives"][0]["words"].as_array())
        .flatten()
    {
        let ms = |key: &str| {
            word[key]
                .as_f64()
                .filter(|seconds| *seconds >= 0.)
                .map(|seconds| (seconds * 1000.) as u64 + offset_ms)
                .ok_or_else(invalid)
        };
        let said = word["punctuated_word"]
            .as_str()
            .or(word["word"].as_str())
            .ok_or_else(invalid)?;
        let (start, end) = (ms("start")?, ms("end")?);
        if start.midpoint(end) < from_ms {
            continue;
        }
        let id = format!("{piece_id}:{}", words.len());
        let channel = word["channel"].as_i64().unwrap_or(0);
        if let Some(speaker) = word["speaker"].as_u64() {
            speakers.push(json!({
                "id": format!("{id}:provider_speaker_index"),
                "word_id": id,
                "type": "provider_speaker_index",
                "value": json!({ "channel": channel, "speaker_index": speaker }).to_string(),
            }));
        }
        words.push(json!({
            "id": id,
            "text": format!("{said} "),
            "start_ms": start,
            "end_ms": end,
            "channel": channel,
        }));
    }
    Ok((words, speakers))
}
