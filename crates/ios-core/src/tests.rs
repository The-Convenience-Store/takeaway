use std::ptr::{null, null_mut};

use super::library::*;
use super::*;

/// What a recording is saved as in this build, and its media type.
pub const SAVED: (&str, &str) = if cfg!(feature = "mp3") {
    ("mp3", "audio/mpeg")
} else {
    ("aac", "audio/aac")
};

const NOW: &str = "2026-12-23T10:00:00Z";

pub fn c(text: &str) -> CString {
    CString::new(text).unwrap()
}

fn take(reply: *mut c_char) -> String {
    assert!(!reply.is_null());
    let text = unsafe { CStr::from_ptr(reply) }
        .to_str()
        .unwrap()
        .to_owned();
    unsafe { takeaway_string_free(reply) };
    text
}

pub fn parsed(reply: *mut c_char) -> Value {
    serde_json::from_str(&take(reply)).unwrap()
}

pub fn open(container: &Path) -> *mut TakeawayCore {
    let folder = |name| c(container.join(name).to_str().unwrap());
    let mut error = null_mut();
    let core = unsafe {
        takeaway_open(
            folder("Library/Application Support").as_ptr(),
            folder("Documents").as_ptr(),
            &mut error,
        )
    };
    assert!(!core.is_null(), "{}", take(error));
    core
}

fn add_note(core: &TakeawayCore, id: &str, title: &str, locked: bool) {
    let body = r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Ship it"}]},{"type":"taskList","content":[{"type":"taskItem","attrs":{"taskId":"TASK","status":"todo","checked":false},"content":[{"type":"paragraph","content":[{"type":"text","text":"Call Riya"}]}]}]}]}"#
        .replace("TASK", &format!("{id}-task"));
    core.runtime.block_on(async {
        let mut conn = core.db.pool().acquire().await.unwrap();
        takeaway_db_app::insert_session(&mut conn, id, title, "", "", "", NOW)
            .await
            .unwrap();
        takeaway_db_app::insert_empty_session_note(&mut conn, id, &body, NOW)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO action_items (id, source_type, source_id, text)
             VALUES (?, 'session_raw_note', ?, 'Call Riya')",
        )
        .bind(format!("{id}-task"))
        .bind(id)
        .execute(&mut *conn)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO transcripts (id, session_id, words_json)
             VALUES (?, ?, '[{\"text\":\"Hello\",\"start_ms\":0,\"end_ms\":100,\"channel\":0}]')",
        )
        .bind(id)
        .bind(id)
        .execute(&mut *conn)
        .await
        .unwrap();
        if locked {
            sqlx::query("UPDATE sessions SET locked = 1 WHERE id = ?")
                .bind(id)
                .execute(&mut *conn)
                .await
                .unwrap();
        }
    });
}

#[test]
fn a_note_and_its_tick_survive_closing_and_a_locked_note_stays_hidden() {
    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    add_note(unsafe { &*core }, "open", "Café visit", false);
    add_note(unsafe { &*core }, "locked", "Private", true);
    for (item, changed) in [("open-task", true), ("locked-task", false)] {
        let reply = unsafe { takeaway_set_action_item_done(core, c(item).as_ptr(), true) };
        assert_eq!(parsed(reply), json!({ "ok": changed }));
    }
    unsafe { takeaway_close(core) };

    let database = "Library/Application Support/takeaway/app.db";
    assert!(container.path().join(database).is_file());

    let core = open(container.path());
    let list = parsed(unsafe { takeaway_list_notes(core, 50, 0) });
    assert_eq!(list["ok"].as_array().unwrap().len(), 1);
    assert_eq!(list["ok"][0]["title"], "Café visit");

    let note = parsed(unsafe { takeaway_read_note(core, c("open").as_ptr()) });
    let memo = note["ok"]["memo"].as_str().unwrap();
    assert!(
        memo.starts_with("Ship it") && memo.contains("[x] Call Riya"),
        "{memo}"
    );
    assert_eq!(note["ok"]["action_items"][0]["id"], "open-task");
    assert_eq!(note["ok"]["action_items"][0]["done"], true);
    let line = &note["ok"]["transcript"][0];
    assert_eq!(
        (&line["text"], &line["start_ms"]),
        (&json!("Hello"), &json!(0))
    );
    assert!(line["speaker"].is_string());
    for hidden in ["locked", "missing"] {
        let note = parsed(unsafe { takeaway_read_note(core, c(hidden).as_ptr()) });
        assert_eq!(note, json!({ "ok": null }));
    }
    unsafe { takeaway_close(core) };
}

#[test]
fn action_items_and_folders_leave_out_what_a_locked_note_would_reveal() {
    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    for (id, folder, locked) in [
        ("open", "Work/Launch", false),
        ("locked", "Private", true),
        ("loose", "", false),
    ] {
        add_note(unsafe { &*core }, id, id, locked);
        unsafe { &*core }
            .runtime
            .block_on(
                sqlx::query("UPDATE sessions SET folder_path = ? WHERE id = ?")
                    .bind(folder)
                    .bind(id)
                    .execute(unsafe { &*core }.db.pool()),
            )
            .unwrap();
    }
    let all = |reply: *mut c_char, key: &str| {
        let mut found: Vec<_> = parsed(reply)["ok"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row[key].as_str().unwrap().to_owned())
            .collect();
        found.sort();
        found
    };
    let items = |key| all(unsafe { takeaway_list_action_items(core) }, key);
    assert_eq!(items("id"), ["loose-task", "open-task"]);
    assert_eq!(items("note_title"), ["loose", "open"]);
    let folders = unsafe { takeaway_list_folders(core) };
    assert_eq!(all(folders, "path"), ["Work", "Work/Launch"]);
    for (folder, notes) in [("Work", vec!["open"]), ("Private", vec![])] {
        let reply = unsafe { takeaway_list_folder_notes(core, c(folder).as_ptr(), 50, 0) };
        assert_eq!(all(reply, "id"), notes);
    }
    unsafe { takeaway_close(core) };
}

#[test]
fn my_notes_save_as_typed_keep_their_tasks_and_refuse_a_stale_or_locked_save() {
    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    add_note(unsafe { &*core }, "open", "Visit", false);
    add_note(unsafe { &*core }, "locked", "Private", true);
    let save = |id: &str, text: &str, base: &str| {
        parsed(unsafe {
            takeaway_save_memo(core, c(id).as_ptr(), c(text).as_ptr(), c(base).as_ptr())
        })
    };
    let read = |id: &str| parsed(unsafe { takeaway_read_note(core, c(id).as_ptr()) })["ok"].clone();
    let first = "Ship it\nCall Riya";
    assert_eq!(read("open")["memo_text"], first);
    let second = "Ship it today\n\nCall Riya\n  and Sam\n\n";
    assert_eq!(save("open", second, first), json!({ "ok": true }));
    let note = read("open");
    assert_eq!(note["memo_text"], second);
    assert_eq!(note["action_items"][0]["id"], "open-task");
    // The text just saved is the next base, and the one before it is stale.
    assert_eq!(save("open", first, first), json!({ "ok": false }));
    assert_eq!(save("open", "Ship it", second), json!({ "ok": true }));
    assert_eq!(read("open")["action_items"], json!([]));
    for hidden in ["locked", "missing"] {
        assert_eq!(save(hidden, "x", first), json!({ "ok": false }));
    }

    // A note nobody has typed in yet.
    let id = parsed(unsafe { takeaway_recording_start(core, c("New").as_ptr(), null()) });
    let id = id["ok"].as_str().unwrap();
    assert_eq!(read(id)["memo_text"], "");
    assert_eq!(save(id, "Typed", ""), json!({ "ok": true }));
    assert_eq!(read(id)["memo_text"], "Typed");
    unsafe { takeaway_close(core) };
}

#[test]
fn a_meeting_opens_one_note_and_records_into_it_and_a_locked_one_stays_hidden() {
    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    let run = |sql: &str| {
        let core = unsafe { &*core };
        core.runtime
            .block_on(sqlx::query(sqlx::AssertSqlSafe(sql)).execute(core.db.pool()))
            .unwrap();
    };
    run("INSERT INTO events (id, title, started_at, ended_at, is_all_day, location, meeting_link)
         VALUES ('soon', 'Planning', strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '+1 hour'),
                 strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '+2 hours'), 0, 'Room 1', 'https://meet.example/a'),
                ('over', 'Over', strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-2 hours'),
                 strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-1 hour'), 0, '', 'https://meet.example/b'),
                ('day', 'All day', date('now'), date('now', '+1 day'), 1, '', 'https://meet.example/c')");
    let events = || parsed(unsafe { takeaway_list_events(core) })["ok"].clone();
    let open_note = || parsed(unsafe { takeaway_note_for_event(core, c("soon").as_ptr()) });
    let before = events();
    assert_eq!(before.as_array().unwrap().len(), 1, "{before}");
    assert_eq!(
        (&before[0]["id"], &before[0]["note_id"]),
        (&json!("soon"), &Value::Null)
    );
    assert_eq!(before[0]["location"], "Room 1");
    assert_eq!(before[0]["is_all_day"], false);

    let note = open_note()["ok"].as_str().unwrap().to_owned();
    assert_eq!(open_note()["ok"], note.as_str());
    assert_eq!(events()[0]["note_id"], note.as_str());
    let start = |id: &str| {
        parsed(unsafe { takeaway_recording_start(core, c("").as_ptr(), c(id).as_ptr()) })
    };
    assert_eq!(start(&note)["ok"], note.as_str());
    parsed(unsafe { takeaway_recording_stop(core) });
    let opened = unsafe { &*core };
    let imported: i64 = opened
        .runtime
        .block_on(
            sqlx::query_scalar("SELECT value_json ->> '$' FROM app_settings WHERE id = ?")
                .bind(format!("{}{note}", uploads::IMPORTED_KEY))
                .fetch_one(opened.db.pool()),
        )
        .unwrap();
    assert_eq!(imported, 0, "its notes are told the day");
    let notes = parsed(unsafe { takeaway_list_notes(core, 50, 0) });
    assert_eq!(notes["ok"].as_array().unwrap().len(), 1);

    run(&format!(
        "INSERT INTO app_settings (id, value_json) VALUES ('{}{note}', '\"other\"')",
        uploads::OWNER_KEY
    ));
    unsafe { &*core }.recordable(&note, None).unwrap();
    assert!(unsafe { &*core }.recordable(&note, Some("me")).is_err());

    run("UPDATE sessions SET locked = 1");
    assert_eq!(events()[0]["note_id"], Value::Null);
    assert!(open_note()["error"].is_string());
    assert!(start(&note)["error"].is_string());
    assert!(start("missing")["error"].is_string());
    unsafe { takeaway_close(core) };
}

#[test]
fn search_finds_words_in_every_part_and_templates_come_in_the_macs_order() {
    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    add_note(unsafe { &*core }, "open", "Caf\u{e9} visit", false);
    add_note(unsafe { &*core }, "locked", "Private", true);
    for sql in [
        r#"INSERT INTO session_documents (id, session_id, kind, template_id, body_format, body)
           VALUES ('s', 'open', 'summary', 'b', 'prosemirror_json', '{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Budget agreed"}]}]}')"#,
        "UPDATE transcripts SET words_json = '[{\"text\":\"Um,\",\"start_ms\":0,\"end_ms\":100,\"channel\":0},{\"text\":\"and hello\",\"start_ms\":100,\"end_ms\":200,\"channel\":0}]'",
        "INSERT INTO templates (id, title, pinned, sections_json) VALUES ('a', 'beta', 0, '[]'), ('b', 'Alpha', 0, '[]'), ('c', 'Zulu', 1, '[]')",
    ] {
        let core = unsafe { &*core };
        core.runtime
            .block_on(sqlx::query(sql).execute(core.db.pool()))
            .unwrap();
    }
    let found = |words: &str| {
        let reply = parsed(unsafe { takeaway_search_notes(core, c(words).as_ptr(), 10) });
        reply["ok"].as_array().unwrap().len()
    };
    for words in [
        "VISIT",
        "riya",
        "budget",
        "hello",
        "visit, hello budget",
        "caf\u{e9}",
    ] {
        assert_eq!(found(words), 1, "{words}");
    }
    // Names inside the stored JSON are not words of the note.
    for words in [
        "paragraph",
        "start_ms",
        "private",
        "visit nothing",
        "",
        " - ",
    ] {
        assert_eq!(found(words), 0, "{words}");
    }
    let templates = parsed(unsafe { takeaway_list_templates(core) });
    let ids: Vec<_> = templates["ok"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|one| one["id"].as_str())
        // The ones that come with the app.
        .filter(|id| !id.starts_with("default-"))
        .collect();
    assert_eq!(ids, ["c", "b", "a"]);
    let note = parsed(unsafe { takeaway_read_note(core, c("open").as_ptr()) })["ok"].clone();
    let summary = &note["summaries"][0];
    assert_eq!(
        (&summary["template_id"], &summary["template_title"]),
        (&json!("b"), &json!("Alpha"))
    );
    assert_eq!(note["clean_copy"][0]["text"], "And hello");
    unsafe { takeaway_close(core) };
}

#[test]
fn bad_arguments_return_an_error() {
    let mut error = null_mut();
    let relative = c("Library");
    assert!(unsafe { takeaway_open(relative.as_ptr(), relative.as_ptr(), &mut error) }.is_null());
    assert_eq!(take(error), "path must be absolute");
    assert!(unsafe { takeaway_open(null(), null(), null_mut()) }.is_null());
    assert!(parsed(unsafe { takeaway_list_notes(null(), 1, 0) })["error"].is_string());
    unsafe {
        takeaway_close(null_mut());
        takeaway_string_free(null_mut());
    }
}

pub fn only_piece(container: &Path, note: &str) -> PathBuf {
    let folder = container
        .join("Documents/sessions")
        .join(note)
        .join("audio-recovery");
    let mut pieces = std::fs::read_dir(folder).unwrap();
    let piece = pieces.next().unwrap().unwrap().path();
    assert!(pieces.next().is_none());
    piece
}

/// Leaves what a forced quit does: a piece still under its unfinished name, cut mid-frame.
fn force_quit(container: &Path, note: &str) {
    let piece = only_piece(container, note);
    let name = piece.file_name().unwrap().to_str().unwrap();
    let parts: Vec<_> = name.rsplit_once('.').unwrap().0.split('-').collect();
    let unfinished = piece.with_file_name(format!("{}-{}-{}.part", parts[0], parts[1], parts[3]));
    let bytes = std::fs::read(&piece).unwrap();
    // Every MP3 frame here is the same length, so a byte count is a cut mid-sound.
    if cfg!(feature = "mp3") {
        std::fs::remove_file(&piece).unwrap();
        std::fs::write(unfinished, &bytes[..bytes.len() * 3 / 4 + 7]).unwrap();
        return;
    }
    // By frame, not by byte: quiet frames are much shorter than loud ones.
    let mut frames = vec![0];
    while let Some(frame) = bytes[frames[frames.len() - 1]..].get(..7) {
        assert_eq!(frame[..2], [0xff, 0xf1], "not an ADTS frame");
        let length = usize::from(frame[3] & 3) << 11
            | usize::from(frame[4]) << 3
            | usize::from(frame[5]) >> 5;
        frames.push(frames[frames.len() - 1] + length);
    }
    let cut = frames.len() * 3 / 4;
    std::fs::remove_file(&piece).unwrap();
    std::fs::write(unfinished, &bytes[..(frames[cut] + frames[cut + 1]) / 2]).unwrap();
}

/// A finished recording of three seconds; its note's id.
fn record_tone(core: *mut TakeawayCore) -> String {
    let tone: Vec<f32> = (0..48_000).map(|at| (at as f32 / 8.).sin() / 4.).collect();
    let id = parsed(unsafe { takeaway_recording_start(core, c("Standup").as_ptr(), null()) });
    let id = id["ok"].as_str().unwrap().to_string();
    for buffer in tone.chunks(4_096) {
        assert!(unsafe {
            takeaway_recording_write(
                core,
                buffer.as_ptr(),
                buffer.len(),
                16_000,
                takeaway_clock_ms(),
            )
        });
    }
    parsed(unsafe { takeaway_recording_stop(core) });
    id
}

/// `cut_off` as the waiting list and the note give it.
fn waiting_and_note(core: *mut TakeawayCore, id: &str) -> (Value, Value) {
    let waiting = parsed(unsafe { takeaway_waiting_recordings(core) });
    let note = parsed(unsafe { takeaway_read_note(core, c(id).as_ptr()) });
    (
        waiting["ok"][0]["cut_off"].clone(),
        note["ok"]["cut_off"].clone(),
    )
}

#[test]
fn a_recording_stopped_as_usual_is_not_cut_off() {
    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    let id = record_tone(core);
    assert_eq!(waiting_and_note(core, &id), (json!(false), json!(false)));
    unsafe { takeaway_close(core) };
}

#[test]
fn the_cut_off_answer_outlives_the_sound() {
    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    let id = record_tone(core);
    force_quit(container.path(), &id);
    assert_eq!(waiting_and_note(core, &id), (json!(true), json!(true)));
    // The piece goes, as it does when its transcript is in.
    std::fs::remove_file(only_piece(container.path(), &id)).unwrap();
    assert_eq!(waiting_and_note(core, &id), (Value::Null, json!(true)));
    unsafe { takeaway_close(core) };
}

#[test]
fn a_mark_that_cannot_be_written_never_costs_the_sound() {
    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    let id = record_tone(core);
    force_quit(container.path(), &id);
    let folder = container.path().join("Documents/sessions").join(&id);
    std::fs::create_dir(folder.join("cut-off")).unwrap();
    assert_eq!(waiting_and_note(core, &id), (json!(false), json!(false)));
    let piece = only_piece(container.path(), &id);
    assert_eq!(piece.extension().unwrap(), SAVED.0);
    unsafe { takeaway_close(core) };
}

#[test]
fn a_recording_cut_off_by_a_forced_quit_is_found_at_the_next_launch() {
    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    let mut ids = Vec::new();
    for title in ["Standup", "Private"] {
        let id = parsed(unsafe { takeaway_recording_start(core, c(title).as_ptr(), null()) });
        ids.push(id["ok"].as_str().unwrap().to_owned());
        let again = parsed(unsafe { takeaway_recording_start(core, c("x").as_ptr(), null()) });
        assert_eq!(again["error"], "already recording");
        let second = vec![0.1_f32; 16_000];
        for _ in 0..4 {
            assert!(unsafe {
                takeaway_recording_write(
                    core,
                    second.as_ptr(),
                    second.len(),
                    16_000,
                    takeaway_clock_ms(),
                )
            });
        }
        assert_eq!(unsafe { takeaway_recording_event(core, 0) }, 1);
        let status = parsed(unsafe { takeaway_recording_status(core) });
        assert_eq!(status["ok"]["interrupted"], true);
        assert_eq!(status["ok"]["problem"], Value::Null);
        let stopped = parsed(unsafe { takeaway_recording_stop(core) });
        assert_eq!(stopped["ok"], ids[ids.len() - 1].as_str());
    }
    unsafe { &*core }.runtime.block_on(async {
        sqlx::query("UPDATE sessions SET locked = 1 WHERE id = ?")
            .bind(&ids[1])
            .execute(unsafe { &*core }.db.pool())
            .await
            .unwrap();
    });
    unsafe { takeaway_close(core) };

    force_quit(container.path(), &ids[0]);

    let core = open(container.path());
    let waiting = parsed(unsafe { takeaway_waiting_recordings(core) });
    let waiting = waiting["ok"].as_array().unwrap();
    assert_eq!(waiting.len(), 1, "a locked note stays hidden: {waiting:?}");
    assert_eq!(waiting[0]["note_id"], ids[0].as_str());
    let saved = waiting[0]["saved_ms"].as_u64().unwrap();
    assert!((2_500..=3_500).contains(&saved), "{saved}");
    let note = parsed(unsafe { takeaway_read_note(core, c(&ids[0]).as_ptr()) });
    assert_eq!(note["ok"]["title"], "Standup");
    unsafe { takeaway_close(core) };
}

/// The Mac's own decoder, player calls and hosted upload, given a piece from the phone's recorder.
#[test]
fn a_cut_off_piece_from_the_phone_plays_and_transcribes_through_the_mac_code() {
    use takeaway_audio_utils::Source;

    struct Silent;
    impl takeaway_listener2_core::BatchRuntime for Silent {
        fn emit(&self, _: takeaway_listener2_core::BatchEvent) {}
    }
    let loudness = |samples: &[f32]| {
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32).sqrt()
    };

    let speech =
        takeaway_audio_utils::source_from_path(takeaway_data::english_1::AUDIO_PART6_48000HZ_PATH)
            .unwrap();
    assert_eq!(u16::from(speech.channels()), 1);
    let rate = u32::from(speech.sample_rate());
    let speech: Vec<f32> = speech.take(rate as usize * 20).collect();

    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    let id = parsed(unsafe { takeaway_recording_start(core, c("Standup").as_ptr(), null()) });
    let id = id["ok"].as_str().unwrap();
    for buffer in speech.chunks(4_096) {
        assert!(unsafe {
            takeaway_recording_write(
                core,
                buffer.as_ptr(),
                buffer.len(),
                rate,
                takeaway_clock_ms(),
            )
        });
    }
    parsed(unsafe { takeaway_recording_stop(core) });
    force_quit(container.path(), id);
    assert_eq!(waiting_and_note(core, id), (json!(true), json!(true)));
    unsafe { takeaway_close(core) };
    let piece = only_piece(container.path(), id);
    assert_eq!(piece.extension().unwrap(), SAVED.0);

    let mut playing = takeaway_audio_utils::source_from_path(&piece).unwrap();
    let played: Vec<f32> = playing.by_ref().collect();
    let expected = speech.len() as f64 / f64::from(rate) * 0.75;
    let length = played.len() as f64 / 16_000.;
    assert!((length - expected).abs() < 1.5, "{length}s of {expected}s");
    let kept = &speech[..(rate as f64 * expected) as usize];
    let ratio = loudness(&played) / loudness(kept);
    assert!((0.8..1.25).contains(&ratio), "{ratio}");
    let mut playing = takeaway_audio_utils::source_from_path(&piece).unwrap();
    for seconds in [5, 1] {
        playing
            .try_seek(std::time::Duration::from_secs(seconds))
            .unwrap();
        let rest = playing.by_ref().count() as f64 / 16_000.;
        assert!((rest + seconds as f64 - length).abs() < 0.2, "{rest}s left");
    }

    let sent = std::sync::Arc::new(Mutex::new(Vec::new()));
    let runtime = Runtime::new().unwrap();
    let transcribed = runtime.block_on(async {
        let sent = sent.clone();
        let app = axum::Router::new().fallback(move |body: axum::body::Bytes| async move {
            sent.lock().unwrap().push(body);
            axum::Json(json!({
                "metadata": {},
                "results": { "channels": [{ "alternatives": [{
                    "transcript": "hello", "confidence": 1.0, "words": [],
                }]}]}
            }))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let params = serde_json::from_value(json!({
            "session_id": id,
            "provider": "takeaway",
            "file_path": piece,
            "base_url": format!("http://{address}/stt"),
            "api_key": "test",
        }))
        .unwrap();
        takeaway_listener2_core::run_batch(std::sync::Arc::new(Silent), params)
            .await
            .unwrap()
    });
    let heard = &transcribed.response.results.channels[0].alternatives[0];
    assert_eq!(heard.transcript, "hello");
    // The hosted API takes MP3 and WAV alone, so the Mac sends it as MP3 with nothing missing.
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0][0], sent[0][1] & 0xe6), (0xff, 0xe2), "not an MP3");
    let upload = container.path().join("sent.mp3");
    std::fs::write(&upload, &sent[0]).unwrap();
    let upload = takeaway_audio_utils::source_from_path(&upload).unwrap();
    let seconds = upload.count() as f64 / 16_000.;
    assert!((seconds - length).abs() < 0.3, "{seconds}s sent");
}

#[test]
fn a_name_saved_on_the_mac_shows_on_the_phone() {
    let container = tempfile::tempdir().unwrap();
    let core = open(container.path());
    add_note(unsafe { &*core }, "open", "Call", false);
    unsafe { &*core }.runtime.block_on(async {
        let pool = unsafe { &*core }.db.pool();
        sqlx::query("INSERT INTO humans (id, name) VALUES ('human-1', 'Alice')")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("UPDATE transcripts SET words_json = ?, speaker_hints_json = ?")
            .bind(r#"[{"id":"w1","text":"Hi","start_ms":0,"end_ms":100,"channel":1}]"#)
            .bind(r#"[{"type":"user_speaker_assignment","word_id":"w1","value":{"human_id":"human-1","scope":"speaker","channel":1,"speaker_index":null}}]"#)
            .execute(pool)
            .await
            .unwrap();
    });
    let note = parsed(unsafe { takeaway_read_note(core, c("open").as_ptr()) });
    assert_eq!(note["ok"]["transcript"][0]["speaker"], "Alice");
    unsafe { takeaway_close(core) };
}

#[test]
fn a_shared_file_becomes_a_recording_and_a_file_that_is_no_sound_leaves_nothing() {
    let root = tempfile::tempdir().unwrap();
    let core = open(root.path());
    let share = |path: &str| {
        let (path, title) = (c(path), c("Planning with Sam"));
        parsed(unsafe { super::import::takeaway_import_audio(core, path.as_ptr(), title.as_ptr()) })
    };
    // What Voice Memos shares, and the two others the share sheet names.
    for audio in [
        takeaway_data::english_1::AUDIO_M4A_PATH,
        takeaway_data::english_1::AUDIO_MP3_PATH,
        takeaway_data::english_1::AUDIO_PATH,
    ] {
        let id = share(audio)["ok"].as_str().unwrap().to_owned();
        let waiting = parsed(unsafe { takeaway_waiting_recordings(core) });
        let one = waiting["ok"].as_array().unwrap().iter();
        let one = one
            .clone()
            .find(|one| one["note_id"] == id.as_str())
            .unwrap();
        let length = takeaway_audio_utils::source_from_path(audio)
            .unwrap()
            .count() as u64;
        let format = takeaway_audio_utils::audio_file_metadata(audio).unwrap();
        let per_second = u64::from(format.sample_rate) * u64::from(format.channels);
        let saved = one["saved_ms"].as_u64().unwrap();
        assert!(
            saved.abs_diff(length * 1000 / per_second) < 200,
            "{audio}: {saved}"
        );
    }
    let other = root.path().join("Budget.numbers");
    std::fs::write(&other, "not sound").unwrap();
    let none = |reply: Value| reply["ok"].is_null() && reply["error"].is_null();
    assert!(none(share(other.to_str().unwrap())));
    // Cut off half way, its header still gives the full length.
    let whole = std::fs::read(takeaway_data::english_1::AUDIO_PATH).unwrap();
    let cut = root.path().join("Cut off.wav");
    std::fs::write(&cut, &whole[..whole.len() / 2]).unwrap();
    assert!(none(share(cut.to_str().unwrap())));
    // One that isn't there may be later, so it is an error.
    assert!(share("/nowhere.wav")["error"].is_string());
    let sessions = std::fs::read_dir(unsafe { &*core }.sessions.as_path()).unwrap();
    assert_eq!(sessions.count(), 3);
    assert_eq!(
        parsed(unsafe { takeaway_list_notes(core, 10, 0) })["ok"]
            .as_array()
            .map(Vec::len),
        Some(3)
    );
    unsafe { takeaway_close(core) };
}

/// Made with `ffmpeg -c:a libmp3lame -q:a 7 -write_xing 0`: variable bit rate and no stated length,
/// so the decoder guesses 8 seconds as far less for one and far more for the other.
#[test]
fn an_mp3_that_only_guesses_its_length_is_saved_in_full() {
    let root = tempfile::tempdir().unwrap();
    let core = open(root.path());
    let title = c("Voice note");
    for name in ["quiet-then-loud", "loud-then-quiet"] {
        let path = c(&format!(
            "{}/src/testdata/{name}.mp3",
            env!("CARGO_MANIFEST_DIR")
        ));
        let reply = parsed(unsafe {
            super::import::takeaway_import_audio(core, path.as_ptr(), title.as_ptr())
        });
        let id = reply["ok"].as_str().expect(name).to_owned();
        let waiting = parsed(unsafe { takeaway_waiting_recordings(core) });
        let one = waiting["ok"].as_array().unwrap().iter();
        let one = one
            .clone()
            .find(|one| one["note_id"] == id.as_str())
            .unwrap();
        let saved = one["saved_ms"].as_u64().unwrap();
        assert!(saved.abs_diff(8_000) < 300, "{name}: {saved}");
    }
    unsafe { takeaway_close(core) };
}
