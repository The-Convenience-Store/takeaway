//! The upload queue against a stand-in for the hosted API that answers and bills as it does.

use std::collections::{HashMap, HashSet};
use std::ptr::null;
use std::sync::{Arc, Mutex};

use axum::extract::{Path as Param, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};

use super::account::tests as sign_in;
use super::library::takeaway_delete_note;
use super::tests::{SAVED, c, only_piece, open, parsed};
use super::uploads::{Next, Upload};
use super::*;

#[derive(Default)]
struct Hosted {
    /// The state of each piece it has: false while it runs.
    pieces: HashMap<String, bool>,
    /// Each body that arrived, by name.
    uploads: Vec<String>,
    /// Each run.
    billed: Vec<String>,
    /// Answers every request with this instead.
    down: Option<u16>,
    /// Pieces it has given away already, and transcribes again only as new work.
    spent: HashSet<String>,
    /// Takes this many bodies in without the phone hearing back.
    lose_answers: usize,
    /// Heard after "hello", so that there is enough to write notes from.
    more: bool,
}

type Shared = Arc<Mutex<Hosted>>;

async fn submit(
    State(hosted): State<Shared>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> (StatusCode, String) {
    use sha2::Digest;
    let mut hosted = hosted.lock().unwrap();
    let name = headers["x-takeaway-chunk"].to_str().unwrap().to_owned();
    if let Some(down) = hosted.down {
        return (StatusCode::from_u16(down).unwrap(), String::new());
    }
    let digest: String = sha2::Sha256::digest(&body)[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert!(name.starts_with("chunk_") && name.ends_with(&format!("_{digest}")));
    // How the format this build saves begins: an MP3 frame, or an ADTS one.
    if cfg!(feature = "mp3") {
        assert_eq!((body[0], body[1] & 0xe6), (0xff, 0xe2), "not MP3");
    } else {
        assert_eq!(body[..2], [0xff, 0xf1], "not AAC");
    }
    hosted.uploads.push(name.clone());
    let again = headers.contains_key("x-takeaway-retranscribe");
    if hosted.spent.contains(&name) && !again {
        return (StatusCode::GONE, String::new());
    }
    if hosted.pieces.insert(name.clone(), false).is_none() {
        hosted.billed.push(name.clone());
    }
    if hosted.lose_answers > 0 {
        hosted.lose_answers -= 1;
        return (StatusCode::IM_A_TEAPOT, String::new());
    }
    (StatusCode::ACCEPTED, json!({ "id": name }).to_string())
}

async fn view(State(hosted): State<Shared>, Param(name): Param<String>) -> (StatusCode, String) {
    let mut hosted = hosted.lock().unwrap();
    if let Some(down) = hosted.down {
        return (StatusCode::from_u16(down).unwrap(), String::new());
    }
    match hosted.pieces.insert(name.clone(), true) {
        None => {
            hosted.pieces.remove(&name);
            (StatusCode::NOT_FOUND, "Not found".into())
        }
        Some(false) => (StatusCode::ACCEPTED, String::new()),
        Some(true) => {
            let word = |word: &str, start: f64| json!({ "word": word, "start": start, "end": start + 0.5, "speaker": 0 });
            let mut words = vec![word("again", 0.0), word("hello", 3.0)];
            if hosted.more {
                words.extend((0..30).map(|at| word("pricing", 3.5 + f64::from(at) / 10.)));
            }
            let answer = json!({
                "metadata": {},
                "results": { "channels": [{ "alternatives": [{
                    "transcript": "", "confidence": 1.0,
                    "words": words,
                }]}]},
            });
            (StatusCode::OK, answer.to_string())
        }
    }
}

struct Phone {
    container: tempfile::TempDir,
    core: *mut TakeawayCore,
    hosted: Shared,
    runtime: Runtime,
    address: String,
}

impl Phone {
    fn new() -> Self {
        let container = tempfile::tempdir().unwrap();
        let runtime = Runtime::new().unwrap();
        let hosted = Shared::default();
        let app = axum::Router::new()
            .route("/stt/jobs", post(submit))
            .route("/stt/jobs/{name}", get(view))
            .with_state(hosted.clone());
        let address = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            format!("http://{address}/stt/jobs")
        });
        let phone = Self {
            core: open(container.path()),
            container,
            hosted,
            runtime,
            address,
        };
        phone.sign_in("usr_1");
        phone
    }

    fn sign_in(&self, id: &str) {
        let mut account = sign_in::account(None);
        sign_in::sign_in(&mut account, id, now_ms() / 1000);
        *self.core().account.lock().unwrap() = Some(account);
    }

    fn core(&self) -> &TakeawayCore {
        unsafe { &*self.core }
    }

    fn relaunch(&mut self) {
        let account = self.core().account.lock().unwrap().take();
        unsafe { takeaway_close(self.core) };
        self.core = open(self.container.path());
        *self.core().account.lock().unwrap() = account;
    }

    fn record(&self, seconds: usize) -> String {
        let id =
            parsed(unsafe { takeaway_recording_start(self.core, c("Standup").as_ptr(), null()) });
        for second in 0..seconds {
            // Each second its own pitch, so no two pieces are the same.
            let tone: Vec<f32> = (0..16_000)
                .map(|i| (i as f32 * (200 + second) as f32 / 2_546.).sin() * 0.3)
                .collect();
            assert!(unsafe {
                takeaway_recording_write(
                    self.core,
                    tone.as_ptr(),
                    tone.len(),
                    16_000,
                    takeaway_clock_ms(),
                )
            });
        }
        id["ok"].as_str().unwrap().to_owned()
    }

    fn stop(&self) {
        parsed(unsafe { takeaway_recording_stop(self.core) });
    }

    fn pending(&self) -> Vec<Upload> {
        self.core().pending_uploads(&HashSet::new()).unwrap()
    }

    /// Makes one request as the app will. None is no answer at all.
    fn request(&self, upload: &Upload) -> Option<(u16, Vec<u8>)> {
        self.runtime.block_on(async {
            let http = reqwest::Client::new();
            let mut request = match &upload.file {
                Some(file) if file.extension().is_none_or(|end| end != SAVED.0) => {
                    panic!("not a {} piece: {}", SAVED.0, file.display())
                }
                Some(file) => http
                    .post(&self.address)
                    .header("x-takeaway-chunk", &upload.name)
                    .body(std::fs::read(file).unwrap()),
                None => http.get(format!("{}/{}", self.address, upload.name)),
            };
            if upload.retranscribe {
                request = request.header("x-takeaway-retranscribe", "1");
            }
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            (status != 418).then_some((status, response.bytes().await.unwrap().to_vec()))
        })
    }

    fn turn(&self) -> Vec<Next> {
        self.pending()
            .iter()
            .map(|upload| {
                let (status, body) = self.request(upload).unwrap_or_default();
                self.core().answered(upload, status, &body).unwrap()
            })
            .collect()
    }

    fn waiting(&self) -> usize {
        self.count("note_id")
    }

    /// The waiting recordings that `key` holds for.
    fn count(&self, key: &str) -> usize {
        let waiting = parsed(unsafe { takeaway_waiting_recordings(self.core) });
        let waiting = waiting["ok"].as_array().unwrap();
        waiting.iter().filter(|one| one[key] != false).count()
    }

    fn transcripts(&self, note: &str) -> Vec<Vec<(u64, String)>> {
        let core = self.core();
        let rows: Vec<String> = core.runtime.block_on(async {
            sqlx::query_scalar("SELECT words_json FROM transcripts WHERE session_id = ?")
                .bind(note)
                .fetch_all(core.db.pool())
                .await
                .unwrap()
        });
        rows.iter()
            .map(|words| {
                let words: Vec<Value> = serde_json::from_str(words).unwrap();
                words
                    .iter()
                    .map(|word| {
                        (
                            word["start_ms"].as_u64().unwrap(),
                            word["text"].as_str().unwrap().trim().to_owned(),
                        )
                    })
                    .collect()
            })
            .collect()
    }

    fn has_sound(&self, note: &str) -> bool {
        let sessions = self.container.path().join("Documents/sessions");
        sessions
            .join(note)
            .join(format!("audio.{}", SAVED.0))
            .exists()
    }
}

#[test]
fn a_recording_is_sent_and_billed_once_through_no_network_lost_answers_and_relaunches() {
    let mut phone = Phone::new();
    let note = phone.record(70);
    assert!(phone.pending().is_empty(), "still recording");
    phone.stop();

    // No network at all: nothing went, and the pieces are asked about before they go again.
    for upload in phone.pending() {
        assert!(upload.file.is_some());
        assert_eq!(phone.core().answered(&upload, 0, b""), Ok(Next::Wait));
    }
    phone.relaunch();
    assert_eq!(phone.waiting(), 1);
    assert_eq!(phone.turn(), [Next::GoOn, Next::GoOn], "it never got them");

    // Both arrive, but the phone only hears back about one, and is quit.
    phone.hosted.lock().unwrap().lose_answers = 1;
    assert_eq!(phone.turn(), [Next::Wait, Next::Wait]);
    phone.relaunch();
    let asked = phone.pending();
    assert!(asked.iter().all(|upload| upload.file.is_none()));
    let names: HashSet<_> = asked.iter().map(|upload| upload.name.clone()).collect();
    assert!(phone.core().pending_uploads(&names).unwrap().is_empty());

    // The service is down for a while, then one transcript comes back before the phone is quit.
    phone.hosted.lock().unwrap().down = Some(503);
    assert_eq!(phone.turn(), [Next::Wait, Next::Wait]);
    phone.hosted.lock().unwrap().down = None;
    assert_eq!(phone.turn(), [Next::Wait, Next::Wait], "still running");
    let (status, body) = phone.request(&asked[0]).unwrap();
    // A hotel's login page is not a transcript.
    assert!(phone.core().answered(&asked[0], 200, b"<html>").is_err());
    phone.core().answered(&asked[0], status, &body).unwrap();
    phone.relaunch();
    assert_eq!(
        phone.waiting(),
        1,
        "the sound waits for the whole transcript"
    );
    assert!(phone.transcripts(&note).is_empty());

    assert_eq!(phone.turn(), [Next::GoOn]);
    // As when the phone dies with the transcript saved and a piece still there.
    let folder = phone
        .container
        .path()
        .join("Documents/sessions")
        .join(&note);
    let kept = phone.container.path().join("kept");
    copy(&folder.join("audio-recovery"), &kept);
    assert!(phone.pending().is_empty());
    copy(&kept, &folder.join("audio-recovery"));
    phone.relaunch();
    assert!(phone.pending().is_empty());

    assert_eq!(phone.waiting(), 0);
    assert!(phone.has_sound(&note));
    let left = std::fs::read_dir(folder.join("audio-recovery")).unwrap();
    assert_eq!(left.count(), 0);
    let transcripts = phone.transcripts(&note);
    assert_eq!(transcripts.len(), 1);
    // The second piece starts two seconds early, and what was said there is not said twice.
    let heard: Vec<_> = transcripts[0]
        .iter()
        .map(|(_, word)| word.as_str())
        .collect();
    assert_eq!(heard, ["again", "hello", "hello"]);
    assert_eq!(transcripts[0][1].0, 3_000);
    assert!((60_500..=61_500).contains(&transcripts[0][2].0));
    let hosted = phone.hosted.lock().unwrap();
    assert_eq!(hosted.uploads.len(), 2, "{:?}", hosted.uploads);
    assert_eq!(hosted.billed.len(), 2);
}

#[test]
fn a_refused_or_unpaid_piece_keeps_its_sound_and_is_not_sent_in_a_loop() {
    let phone = Phone::new();
    let note = phone.record(5);
    phone.stop();
    for (status, next) in [(402, Next::Stop), (401, Next::Renew), (413, Next::GoOn)] {
        phone.hosted.lock().unwrap().down = Some(status);
        assert_eq!(phone.turn(), [next]);
    }
    phone.hosted.lock().unwrap().down = None;
    assert!(phone.pending().is_empty());
    assert_eq!(phone.waiting(), 1);
    assert!(phone.has_sound(&note));
    assert!(phone.transcripts(&note).is_empty());

    // A deleted note's sound never leaves the phone.
    let deleted = phone.record(5);
    phone.stop();
    let core = phone.core();
    core.runtime.block_on(async {
        sqlx::query("UPDATE sessions SET deleted_at = '2026-12-23T10:00:00Z' WHERE id = ?")
            .bind(&deleted)
            .execute(core.db.pool())
            .await
            .unwrap();
    });
    assert!(phone.pending().is_empty());
    assert!(phone.hosted.lock().unwrap().uploads.is_empty());
}

#[test]
fn a_piece_only_the_whole_recording_holds_is_sent_from_there() {
    let phone = Phone::new();
    let note = phone.record(5);
    phone.stop();
    let folder = phone
        .container
        .path()
        .join("Documents/sessions")
        .join(&note);
    let piece = only_piece(phone.container.path(), &note);
    let whole = std::fs::metadata(folder.join(format!("audio.{}", SAVED.0)))
        .unwrap()
        .len();
    std::fs::write(piece.with_extension("gap"), format!("0 {whole}")).unwrap();
    std::fs::remove_file(piece).unwrap();

    assert_eq!(phone.turn(), [Next::Wait]);
    assert_eq!(phone.turn(), [Next::Wait]);
    assert_eq!(phone.turn(), [Next::GoOn]);
    assert!(phone.pending().is_empty());
    assert_eq!(phone.transcripts(&note).len(), 1);
    let left = std::fs::read_dir(folder.join("audio-recovery")).unwrap();
    assert_eq!(left.count(), 0);
}

#[test]
fn a_refused_piece_tried_again_joins_the_words_around_it() {
    let phone = Phone::new();
    let note = phone.record(70);
    phone.stop();
    let pending = phone.pending();
    let [first, second] = &pending[..] else {
        panic!("{pending:?}");
    };
    // One was transcribed before, on a phone that lost the answer.
    phone
        .hosted
        .lock()
        .unwrap()
        .spent
        .insert(first.name.clone());
    for upload in [first, second] {
        let (status, body) = phone.request(upload).unwrap();
        phone.core().answered(upload, status, &body).unwrap();
    }
    phone.turn();
    phone.turn();
    assert!(phone.pending().is_empty());
    assert_eq!(phone.transcripts(&note)[0].len(), 1);
    assert_eq!(phone.waiting(), 1, "the refused sound is kept");
    assert_eq!(phone.count("refused"), 1);

    phone.core().retry_refused(&note).unwrap();
    assert!(phone.pending()[0].retranscribe);
    // That one was handed out, so it is asked about first, then sent, asked about and answered.
    for _ in 0..4 {
        phone.turn();
    }
    assert!(phone.pending().is_empty());
    assert_eq!(phone.waiting(), 0);
    let transcripts = phone.transcripts(&note);
    assert_eq!(transcripts.len(), 1);
    let starts: Vec<_> = transcripts[0].iter().map(|(start, _)| *start).collect();
    assert_eq!(starts.len(), 3);
    assert!(starts.is_sorted(), "{starts:?}");
}

#[test]
fn a_recording_is_only_ever_sent_by_the_account_that_made_it() {
    let phone = Phone::new();
    let first = phone.record(5);
    phone.stop();

    // The session ends. What is recorded until they are back is still theirs.
    let saved = {
        let mut account = phone.core().account.lock().unwrap();
        let account = account.as_mut().unwrap();
        let Token::Refresh(request) = account.token(None, now_ms() / 1000 + 600).unwrap() else {
            panic!("not renewed");
        };
        account.answered(request.id, 400, b"", 0).unwrap().unwrap()
    };
    *phone.core().account.lock().unwrap() = Some(sign_in::account(Some(&saved)));
    let second = phone.record(5);
    phone.stop();
    assert!(phone.pending().is_empty());
    phone.sign_in("usr_2");
    assert!(phone.pending().is_empty());
    assert_eq!(phone.count("other_account"), 2);
    phone.sign_in("usr_1");
    let sent: HashSet<_> = phone.pending().into_iter().map(|one| one.note_id).collect();
    assert_eq!(sent, HashSet::from([first, second]));

    // Made with nobody signed in: the first to send it keeps it.
    *phone.core().account.lock().unwrap() = None;
    let nobodys = phone.record(5);
    phone.stop();
    let sees = |id| {
        phone.sign_in(id);
        phone.pending().iter().any(|one| one.note_id == nobodys)
    };
    assert!(sees("usr_2"));
    assert!(!sees("usr_1"));
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
}

#[test]
fn the_app_sends_and_answers_through_the_c_calls() {
    use super::upload_calls::{takeaway_pending_uploads, takeaway_upload_answered};
    let phone = Phone::new();
    let note = phone.record(3);
    phone.stop();
    let pending = |in_flight: &str| {
        parsed(unsafe { takeaway_pending_uploads(phone.core, c(in_flight).as_ptr()) })["ok"].clone()
    };
    let first = pending("[]");
    let name = c(first[0]["name"].as_str().unwrap());
    assert!(first[0]["file"].as_str().unwrap().ends_with(SAVED.0));
    assert_eq!(first[0]["content_type"], SAVED.1);
    let under_way = json!([first[0]["name"]]).to_string();
    assert_eq!(pending(&under_way), json!([]));
    let next = parsed(unsafe {
        takeaway_upload_answered(
            phone.core,
            c(&note).as_ptr(),
            name.as_ptr(),
            true,
            401,
            null(),
            0,
        )
    });
    assert_eq!(next["ok"], "renew");
    assert!(pending("[]")[0]["file"].is_null(), "asked, not sent again");
}

#[test]
fn a_transcribed_recording_gets_its_notes_a_title_and_action_items_once() {
    let phone = Phone::new();
    let note = phone.record(3);
    phone.stop();
    let core = phone.core();
    // Untitled, as the phone records: a name someone gave is never replaced.
    phone
        .runtime
        .block_on(sqlx::query("UPDATE sessions SET title = ''").execute(core.db.pool()))
        .unwrap();
    assert_eq!(
        core.pending_notes().unwrap(),
        json!([]),
        "nothing to write from"
    );
    let words =
        "We agreed the price list goes to every customer on Friday after Sam checks it. ".repeat(4);
    phone
        .runtime
        .block_on(
            sqlx::query(
                "INSERT INTO transcripts (id, session_id, words_json, memo, started_at_ms)
                 VALUES ('t1', ?, ?, '', 0)",
            )
            .bind(&note)
            .bind(
                json!(
                    words
                        .split_whitespace()
                        .enumerate()
                        .map(|(i, word)| json!({
                            "id": format!("w{i}"), "text": format!("{word} "),
                            "start_ms": i * 100, "end_ms": i * 100 + 90, "channel": 0,
                        }))
                        .collect::<Vec<_>>()
                )
                .to_string(),
            )
            .execute(core.db.pool()),
        )
        .unwrap();
    assert_eq!(
        core.pending_notes().unwrap(),
        json!([]),
        "its sound is still to be sent"
    );
    for piece in phone.pending() {
        std::fs::remove_file(piece.file.unwrap()).unwrap();
    }
    let pending = core.pending_notes().unwrap();
    assert!(pending[0]["body"].as_str().unwrap().contains("price list"));

    let cut = r##"data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"# Price list\n\n- [ ] Sam: check it"}}"##;
    assert_eq!(
        core.notes_answered(&note, 200, cut.as_bytes()).unwrap(),
        Next::Wait
    );
    let whole = format!("{cut}\n\ndata: {{\"type\":\"message_stop\"}}\n");
    assert_eq!(
        core.notes_answered(&note, 200, whole.as_bytes()).unwrap(),
        Next::GoOn
    );
    assert_eq!(core.pending_notes().unwrap(), json!([]), "asked once");
    let read = parsed(unsafe { crate::takeaway_read_note(phone.core, c(&note).as_ptr()) });
    assert_eq!(read["ok"]["title"], "Price list");
    assert_eq!(read["ok"]["action_items"][0]["text"], "Sam: check it");
}

#[test]
fn a_deleted_meeting_takes_its_sound_and_is_never_sent() {
    let phone = Phone::new();
    phone.sign_in("usr_1");
    let note = phone.record(5);
    let delete = |id: &str| parsed(unsafe { takeaway_delete_note(phone.core, c(id).as_ptr()) });
    assert!(delete(&note)["error"].is_string(), "still recording");
    phone.stop();
    let folder = phone
        .container
        .path()
        .join("Documents/sessions")
        .join(&note);
    assert!(folder.exists());
    assert_eq!(delete("..")["ok"], false);
    assert_eq!(delete(&note)["ok"], true);
    assert!(!folder.exists());
    assert!(phone.pending().is_empty());
    let core = phone.core();
    let left: i64 = core
        .runtime
        .block_on(
            sqlx::query_scalar("SELECT COUNT(*) FROM app_settings WHERE id LIKE '%' || ?")
                .bind(&note)
                .fetch_one(core.db.pool()),
        )
        .unwrap();
    assert_eq!(left, 0, "nothing about it stays behind");
    assert_eq!(delete(&note)["ok"], false);
}

#[test]
fn a_piece_that_cannot_be_read_still_has_the_builds_type() {
    assert_eq!(
        super::upload_calls::content_type(std::path::Path::new("no such piece")),
        SAVED.1
    );
}

/// Sends and asks until nothing is left, then the one request for written notes.
fn notes_asked_for(phone: &Phone) -> String {
    phone.hosted.lock().unwrap().more = true;
    for _ in 0..20 {
        if phone.turn().is_empty() {
            break;
        }
    }
    let pending = phone.core().pending_notes().unwrap();
    pending[0]["body"]
        .as_str()
        .expect("notes to write")
        .to_owned()
}

#[test]
fn the_notes_of_a_recording_made_here_are_told_its_day() {
    let phone = Phone::new();
    phone.record(5);
    phone.stop();
    let waiting = parsed(unsafe { takeaway_waiting_recordings(phone.core) });
    let started = waiting["ok"][0]["started_at"].as_i64().unwrap();
    let day = takeaway_agent_access::recorded_on(started).unwrap();
    let body = notes_asked_for(&phone);
    assert!(body.contains(&format!("Recorded: {day}")), "{body}");
}

#[test]
fn the_notes_of_an_imported_file_are_told_no_day() {
    let phone = Phone::new();
    let path = c(takeaway_data::english_1::AUDIO_PATH);
    let title = c("Planning");
    parsed(unsafe {
        super::import::takeaway_import_audio(phone.core, path.as_ptr(), title.as_ptr())
    });
    let body = notes_asked_for(&phone);
    assert!(!body.contains("Recorded: "), "{body}");
}
