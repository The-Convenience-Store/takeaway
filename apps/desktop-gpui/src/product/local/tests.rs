use std::fs;

use desktop_runtime::{CancellationToken, LibraryQuery, Profile, RuntimeHandle, ServiceError};
use serde_json::{Value, json};

use super::{
    data,
    export::{self, ExportOptions, Format},
    storage::PreparedMove,
};

async fn runtime(root: &std::path::Path) -> RuntimeHandle {
    let (runtime, ready) = RuntimeHandle::start(Profile {
        database: root.join("library.sqlite"),
    })
    .unwrap();
    ready.receive().await.unwrap();
    runtime
}

#[tokio::test]
async fn generated_imports_and_onboarding_use_the_session_note_id() {
    let root = tempfile::tempdir().unwrap();
    let runtime = runtime(root.path()).await;
    let welcome = data::complete_onboarding(&runtime).await.unwrap();
    let mut ids = vec![welcome];
    for (extension, content) in [
        ("md", "# Hello 日本語 🚀"),
        ("txt", "Hello 日本語 🚀"),
        ("srt", "1\n00:00:01,000 --> 00:00:02,500\nHello\n\n"),
        ("vtt", "WEBVTT\n\n00:00:01.000 --> 00:00:02.500\nHello\n\n"),
        (
            "json",
            r#"{"notes":"Hello","summary":"Keep summary separate"}"#,
        ),
        ("csv", "title,notes\nImported,Hello\n"),
    ] {
        ids.extend(
            data::import_meetings(
                &runtime,
                data::parse(extension, "Cross-client import", content).unwrap(),
                CancellationToken::new(),
            )
            .await
            .unwrap(),
        );
    }
    for id in ids {
        let saved = data::snapshot(&runtime, id.clone()).await.unwrap();
        let note = saved
            .documents
            .iter()
            .find(|doc| doc["kind"] == "note")
            .unwrap();
        assert_eq!(note["id"], id.0.as_ref());
        assert_eq!(note["session_id"], id.0.as_ref());
        assert_eq!(note["body_format"], "prosemirror_json");
        for summary in saved
            .documents
            .iter()
            .filter(|doc| doc["kind"] == "summary")
        {
            assert_ne!(summary["id"], id.0.as_ref());
        }
    }
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn imports_join_the_library_with_their_own_dates() {
    let root = tempfile::tempdir().unwrap();
    let runtime = runtime(root.path()).await;
    let content = json!({
        "title": "Standup", "notes": "Agenda", "start_time": "2026-01-05T10:00:00+01:00",
        "end_time": 1767607200, "transcript": [{"text": "Hello"}], "attendees": [{"name": "Ada"}],
    });
    let ids = data::import_meetings(
        &runtime,
        data::parse("json", "Standup", &content.to_string()).unwrap(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let imported = data::snapshot(&runtime, ids[0].clone()).await.unwrap();
    assert_eq!(imported.session["created_at"], "2026-01-05T09:00:00.000Z");
    assert_eq!(imported.session["started_at"], "2026-01-05T09:00:00.000Z");
    assert_eq!(imported.session["ended_at"], "2026-01-05T10:00:00.000Z");
    let rows = [&imported.session]
        .into_iter()
        .chain(&imported.documents)
        .chain(&imported.transcripts)
        .chain(&imported.participants)
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 4);
    for row in rows {
        if let Some(owner) = row.get("owner_user_id") {
            assert_eq!(owner, takeaway_db_app::DEFAULT_USER_ID, "{row}");
        }
    }
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn canonical_import_preserves_existing_document_ids() {
    let root = tempfile::tempdir().unwrap();
    let runtime = runtime(root.path()).await;
    let mut meeting = data::parse("md", "Imported archive", "Exact note")
        .unwrap()
        .remove(0);
    meeting.documents[0]["id"] = json!("archived-note-id");
    meeting.documents.push(json!({
        "id": "archived-summary-id",
        "session_id": meeting.session["id"],
        "kind": "summary",
        "body_format": "prosemirror_json",
        "body": r#"{"type":"doc","content":[{"type":"paragraph"}]}"#,
    }));
    let parsed = data::parse("json", "Archive", &serde_json::to_string(&meeting).unwrap()).unwrap();
    let ids = data::import_meetings(&runtime, parsed, CancellationToken::new())
        .await
        .unwrap();
    let imported = data::snapshot(&runtime, ids[0].clone()).await.unwrap();
    for original in meeting.documents {
        let restored = imported
            .documents
            .iter()
            .find(|doc| doc["id"] == original["id"])
            .unwrap();
        assert_eq!(restored["session_id"], original["session_id"]);
        assert_eq!(restored["body"], original["body"]);
    }
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn onboarding_is_durable_and_reuses_the_welcome_session() {
    let root = tempfile::tempdir().unwrap();
    let runtime = runtime(root.path()).await;
    let first = data::complete_onboarding(&runtime).await.unwrap();
    let second = data::complete_onboarding(&runtime).await.unwrap();
    assert_eq!(first, second);
    let meeting = data::snapshot(&runtime, first.clone()).await.unwrap();
    assert!(
        meeting.documents[0]["body"]
            .as_str()
            .unwrap()
            .contains("Join &amp; record")
            || meeting.documents[0]["body"]
                .as_str()
                .unwrap()
                .contains("Join & record")
    );
    assert_eq!(
        data::setting_value(&runtime, "onboarding_needed".into())
            .await
            .unwrap(),
        Some(json!(false))
    );
    runtime.shutdown().await.unwrap();
    let reopened = self::runtime(root.path()).await;
    assert_eq!(data::complete_onboarding(&reopened).await.unwrap(), first);
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn imports_are_atomic_conflict_preserving_and_keep_opaque_documents() {
    let root = tempfile::tempdir().unwrap();
    let runtime = runtime(root.path()).await;
    let mut meeting = data::parse("md", "日本語 😀", "# Hello").unwrap().remove(0);
    let opaque = r#" { "type":"doc", "extra":{"keep":true}, "content":[{"type":"futureNode","attrs":{"value":"😀"}}] } "#;
    meeting.documents[0]["body"] = json!(opaque);
    let ids = data::import_meetings(&runtime, vec![meeting.clone()], CancellationToken::new())
        .await
        .unwrap();
    let restored = data::snapshot(&runtime, ids[0].clone()).await.unwrap();
    assert_eq!(restored.documents[0]["body"], opaque);
    assert!(matches!(
        data::import_meetings(&runtime, vec![meeting], CancellationToken::new()).await,
        Err(ServiceError::Conflict)
    ));
    let mut other = data::parse("md", "New", "not committed").unwrap().remove(0);
    let duplicate = other.clone();
    assert!(
        data::import_meetings(
            &runtime,
            vec![other.clone(), duplicate],
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    other.session["future_column"] = json!("must not be dropped");
    assert!(
        data::import_meetings(&runtime, vec![other], CancellationToken::new())
            .await
            .is_err()
    );
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        data::import_files(&runtime, vec![root.path().join("missing.md")], cancelled).await,
        Err(ServiceError::Cancelled)
    ));
    assert_eq!(
        runtime
            .library(LibraryQuery::default(), CancellationToken::new())
            .unwrap()
            .receive()
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    let path = root.path().join("opaque.json");
    export::export(
        &restored,
        &ExportOptions {
            format: Format::Canonical,
            ..Default::default()
        },
        &path,
    )
    .unwrap();
    let exported: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(exported["documents"][0]["body"], opaque);
    assert!(
        export::content(
            &restored,
            &ExportOptions {
                memo: true,
                ..Default::default()
            }
        )
        .is_err()
    );
    runtime.shutdown().await.unwrap();
}

#[test]
fn transcript_only_imports_provide_editable_empty_memos() {
    for (extension, content) in [
        ("srt", "1\n00:00:01,000 --> 00:00:02,500\nAda: Hello\n\n"),
        ("vtt", "WEBVTT\n\n00:00:01.000 --> 00:00:02.500\nHello\n\n"),
        ("txt", "Hello"),
        ("json", r#"{"transcript":"Hello"}"#),
        ("md", ""),
    ] {
        let meeting = data::parse(extension, "Imported", content)
            .unwrap()
            .remove(0);
        let body = meeting.documents[0]["body"].as_str().unwrap();
        let document = crate::editor::document::Document::parse(body.into()).unwrap();
        let mut editor = crate::editor::model::EditorModel::new(document);
        editor.replace(editor.selection.range(), "Memo 😀").unwrap();
        let saved = editor.document.serialize_for_save().unwrap();
        assert!(saved.contains("Memo 😀"));
        crate::editor::document::Document::parse(saved).unwrap();
    }
}

#[test]
fn source_formats_preserve_unicode_speakers_timing_and_original_fields() {
    for extension in ["srt", "vtt"] {
        let text = if extension == "srt" {
            "1\n00:00:01,000 --> 00:00:02,500\nAda: こんにちは 😀\n\n"
        } else {
            "WEBVTT\n\n00:00:01.000 --> 00:00:02.500\n<v Ada>こんにちは 😀</v>\n\n"
        };
        let meeting = data::parse(extension, "Captions", text).unwrap().remove(0);
        let words: Value =
            serde_json::from_str(meeting.transcripts[0]["words_json"].as_str().unwrap()).unwrap();
        assert_eq!(words[0]["start_ms"], 1000);
        assert_eq!(words[0]["end_ms"], 2500);
        assert_eq!(words[0]["speaker"], "Ada");
        let output = export::content(
            &meeting,
            &ExportOptions {
                transcript: true,
                ..Default::default()
            },
        )
        .unwrap();
        let items = output.transcript.unwrap().items;
        assert_eq!(items[0].speaker.as_deref(), Some("Ada"));
        assert!(items[0].text.contains("こんにちは 😀"));
    }
    let meeting = data::parse(
        "csv",
        "CSV",
        "title,notes,custom\n\"日本語 😀\",\"memo, with comma\",preserve\n",
    )
    .unwrap()
    .remove(0);
    let original: Value =
        serde_json::from_str(meeting.session["metadata_json"].as_str().unwrap()).unwrap();
    assert_eq!(original["import_original"]["custom"], "preserve");
    assert_eq!(meeting.title(), "日本語 😀");
}

#[test]
fn all_export_formats_write_real_output() {
    let root = tempfile::tempdir().unwrap();
    let meeting = data::parse(
        "md",
        "Unicode 😀",
        "# Heading\n\n**Memo** and 日本語.\n\n- One\n- Two",
    )
    .unwrap()
    .remove(0);
    for format in [
        Format::Text,
        Format::Markdown,
        Format::Org,
        Format::Pdf,
        Format::Canonical,
    ] {
        let path = root.path().join(format!("export.{}", format.extension()));
        export::export(
            &meeting,
            &ExportOptions {
                format,
                memo: true,
                ..Default::default()
            },
            &path,
        )
        .unwrap();
        let bytes = fs::read(path).unwrap();
        assert!(!bytes.is_empty());
        if format == Format::Pdf {
            assert!(bytes.starts_with(b"%PDF"));
        } else {
            assert!(String::from_utf8(bytes).unwrap().contains("日本語"));
        }
    }
}

#[test]
fn storage_move_checks_containment_tampering_and_rolls_back_pointer() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::create_dir_all(source.join("empty")).unwrap();
    fs::write(source.join("database"), b"sqlite fixture").unwrap();
    let cancel = CancellationToken::new();
    assert!(PreparedMove::prepare(&source, &source.join("child"), &cancel).is_err());
    let prepared = PreparedMove::prepare(&source, &target, &cancel).unwrap();
    fs::write(source.join("database"), b"changed after prepare").unwrap();
    assert!(matches!(
        prepared.commit(&root.path().join("pointer.json"), &cancel),
        Err(ServiceError::Conflict)
    ));
    prepared.abort().unwrap();
    let prepared = PreparedMove::prepare(&source, &target, &cancel).unwrap();
    let pointer = root.path().join("pointer.json");
    fs::write(&pointer, "\"old\"").unwrap();
    let committed = prepared.commit(&pointer, &cancel).unwrap();
    assert_eq!(
        fs::read(target.join("database")).unwrap(),
        b"changed after prepare"
    );
    assert!(source.join("database").exists());
    assert!(target.join("empty").is_dir());
    committed.rollback().unwrap();
    assert_eq!(fs::read_to_string(&pointer).unwrap(), "\"old\"");
    assert!(PreparedMove::prepare(&source, &target, &cancel).is_err());
    cancel.cancel();
    assert!(matches!(
        PreparedMove::prepare(&source, &root.path().join("cancelled"), &cancel),
        Err(ServiceError::Cancelled)
    ));
}

#[tokio::test]
async fn transcript_exports_name_own_mic_from_self_contact_and_fall_back_to_you_when_blank_or_cleared()
 {
    use crate::workspace::contacts::ops::{self, Kind, Write};

    let root = tempfile::tempdir().unwrap();
    let runtime = runtime(root.path()).await;
    runtime
        .submit(|services| async move {
            for sql in [
                "INSERT INTO sessions (id, title) VALUES ('s', 'Export Sync')",
                "INSERT INTO humans (id, name) VALUES ('h-me', 'Jane Doe'), ('h-blank', '   ')",
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t', 's', 0, 1000, '[{"id":"w1","text":"My update.","start_ms":0,"end_ms":200,"channel":0},{"id":"w2","text":"Remote reply.","start_ms":300,"end_ms":500,"channel":1}]')"#,
            ] {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(super::failure)?;
            }
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();

    let export_speakers = |format: Format, name: &str| {
        let runtime = runtime.clone();
        let path = root.path().join(name);
        async move {
            let meeting = data::snapshot(&runtime, desktop_runtime::SessionId("s".into()))
                .await
                .unwrap();
            let options = ExportOptions {
                format,
                transcript: true,
                ..Default::default()
            };
            let content = export::content(&meeting, &options).unwrap();
            export::export(&meeting, &options, &path).unwrap();
            let text = fs::read_to_string(&path).unwrap();
            let speakers = content
                .transcript
                .unwrap()
                .items
                .into_iter()
                .map(|item| item.speaker.unwrap_or_default())
                .collect::<Vec<_>>();
            (speakers, text, meeting.self_human_id)
        }
    };

    // Unset defaults to "You" for DirectMic and "Speaker 1" for remote.
    let (speakers, md, self_id) = export_speakers(Format::Markdown, "unset.md").await;
    assert_eq!(speakers, ["You", "Speaker 1"]);
    assert!(md.contains("You") && md.contains("My update."), "{md}");
    assert_eq!(self_id, None);

    // Selecting "This is me" names DirectMic in Markdown, Text, and Canonical JSON exports.
    ops::submit(&runtime, Write::SetSelfHuman(Some("h-me".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let (speakers, md, self_id) = export_speakers(Format::Markdown, "named.md").await;
    assert_eq!(speakers, ["Jane Doe", "Speaker 1"]);
    assert!(md.contains("Jane Doe") && md.contains("My update."), "{md}");
    assert_eq!(self_id.as_deref(), Some("h-me"));

    let (_, txt, _) = export_speakers(Format::Text, "named.txt").await;
    assert!(
        txt.contains("Jane Doe") && txt.contains("My update."),
        "{txt}"
    );

    // Blank/whitespace name falls back to "You".
    ops::submit(&runtime, Write::SetSelfHuman(Some("h-blank".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let (speakers, md, _) = export_speakers(Format::Markdown, "blank.md").await;
    assert_eq!(speakers, ["You", "Speaker 1"]);
    assert!(md.contains("You: My update."), "{md}");

    // Canonical JSON preserves `self_human_id` and the self contact row, and importing into a
    // destination profile with a different "This is me" contact preserves the original mic speaker
    // on both rendering and re-export without overwriting the destination's global setting.
    ops::submit(&runtime, Write::SetSelfHuman(Some("h-me".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let (_, canonical_json, _) = export_speakers(Format::Canonical, "named.json").await;
    let canonical: Value = serde_json::from_str(&canonical_json).unwrap();
    assert_eq!(canonical["self_human_id"], "h-me");
    assert!(
        canonical["humans"]
            .as_array()
            .unwrap()
            .iter()
            .any(|human| human["id"] == "h-me" && human["name"] == "Jane Doe")
    );

    let dest_dir = tempfile::tempdir().unwrap();
    let dest_runtime = self::runtime(dest_dir.path()).await;
    dest_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO humans (id, name) VALUES ('h-bob', 'Bob Smith')".into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&dest_runtime, Write::SetSelfHuman(Some("h-bob".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();

    let imported_ids = data::import_files(
        &dest_runtime,
        vec![root.path().join("named.json")],
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(imported_ids, vec![desktop_runtime::SessionId("s".into())]);

    // Destination profile's global "This is me" remains Bob.
    let dest_global_self = dest_runtime
        .submit(
            |services| async move { crate::meeting::speaker::load_self_identity(&services).await },
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert_eq!(dest_global_self.human_id.as_deref(), Some("h-bob"));

    // Re-exporting and rendering the imported meeting preserve Jane (not Bob).
    let reexported_snap = data::snapshot(&dest_runtime, desktop_runtime::SessionId("s".into()))
        .await
        .unwrap();
    assert_eq!(reexported_snap.self_human_id.as_deref(), Some("h-me"));
    let reexported_md_path = dest_dir.path().join("reexported.md");
    export::export(
        &reexported_snap,
        &ExportOptions {
            format: Format::Markdown,
            transcript: true,
            ..Default::default()
        },
        &reexported_md_path,
    )
    .unwrap();
    let reexported_md = fs::read_to_string(&reexported_md_path).unwrap();
    assert!(
        reexported_md.contains("Jane Doe") && !reexported_md.contains("Bob Smith"),
        "{reexported_md}"
    );
    let loaded = crate::meeting::store::TranscriptStore(dest_runtime.clone())
        .load(
            desktop_runtime::SessionId("s".into()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    let loaded_speakers: Vec<&str> = loaded
        .segments
        .iter()
        .map(|segment| segment.speaker_label.as_str())
        .collect();
    assert_eq!(loaded_speakers, ["Jane Doe", "Speaker 1"]);
    dest_runtime.shutdown().await.unwrap();

    // Deleting the "This is me" contact clears the setting and keeps exports labeled "You".
    ops::submit(&runtime, Write::Delete(Kind::Human, "h-me".into()))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let (speakers, md, self_id) = export_speakers(Format::Markdown, "deleted.md").await;
    assert_eq!(speakers, ["You", "Speaker 1"]);
    assert!(md.contains("You: My update."), "{md}");
    assert_eq!(self_id, None);

    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn resuming_listening_on_canonical_import_uses_local_self_without_overwriting_imported_mic_speaker()
 {
    use crate::meeting::store::{SpeakerAssignment, SpeakerScope, TranscriptStore};
    use crate::workspace::contacts::ops::{self, Write};

    // Source profile (Jane) exports a meeting with unassigned DirectMic words.
    let jane_dir = tempfile::tempdir().unwrap();
    let jane_runtime = runtime(jane_dir.path()).await;
    jane_runtime
        .submit(|services| async move {
            for sql in [
                "INSERT INTO sessions (id, title) VALUES ('s', 'Imported Resume')",
                "INSERT INTO humans (id, name) VALUES ('h-jane', 'Jane Doe')",
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t-jane', 's', 0, 1000, '[{"id":"w1","text":"Jane update.","start_ms":0,"end_ms":200,"channel":0},{"id":"w2","text":"Remote question.","start_ms":300,"end_ms":500,"channel":1}]')"#,
            ] {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(super::failure)?;
            }
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&jane_runtime, Write::SetSelfHuman(Some("h-jane".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let jane_snap = data::snapshot(&jane_runtime, desktop_runtime::SessionId("s".into()))
        .await
        .unwrap();
    let export_path = jane_dir.path().join("jane.json");
    export::export(
        &jane_snap,
        &ExportOptions {
            format: Format::Canonical,
            transcript: true,
            ..Default::default()
        },
        &export_path,
    )
    .unwrap();
    jane_runtime.shutdown().await.unwrap();

    // Destination profile (Bob) imports Jane's export and resumes listening with a new transcript.
    let bob_dir = tempfile::tempdir().unwrap();
    let bob_runtime = runtime(bob_dir.path()).await;
    bob_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO humans (id, name) VALUES ('h-bob', 'Bob Smith'), ('h-charlie', 'Charlie')"
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&bob_runtime, Write::SetSelfHuman(Some("h-bob".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    data::import_files(&bob_runtime, vec![export_path], CancellationToken::new())
        .await
        .unwrap();

    // Resuming listening inserts a fresh live_capture transcript without a per-transcript override.
    bob_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    r#"INSERT INTO transcripts (id, session_id, source, started_at_ms, ended_at_ms, words_json)
                       VALUES ('t-bob', 's', 'live_capture', 2000, 3000, '[{"id":"w3","text":"Bob follow-up.","start_ms":0,"end_ms":200,"channel":0},{"id":"w4","text":"Remote follow-up.","start_ms":300,"end_ms":500,"channel":1}]')"#
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();

    let store = TranscriptStore(bob_runtime.clone());
    let loaded = store
        .load(
            desktop_runtime::SessionId("s".into()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert_eq!(loaded.self_identity.human_id.as_deref(), Some("h-bob"));
    let loaded_speakers: Vec<&str> = loaded
        .segments
        .iter()
        .map(|segment| segment.speaker_label.as_str())
        .collect();
    assert_eq!(
        loaded_speakers,
        ["Jane Doe", "Speaker 1", "Bob Smith", "Speaker 1"]
    );

    // Export renders Jane's imported turn as Jane and Bob's resumed turn as Bob.
    let bob_snap = data::snapshot(&bob_runtime, desktop_runtime::SessionId("s".into()))
        .await
        .unwrap();
    assert_eq!(bob_snap.self_human_id.as_deref(), Some("h-bob"));
    let bob_md_path = bob_dir.path().join("resumed.md");
    export::export(
        &bob_snap,
        &ExportOptions {
            format: Format::Markdown,
            transcript: true,
            ..Default::default()
        },
        &bob_md_path,
    )
    .unwrap();
    let bob_md = fs::read_to_string(&bob_md_path).unwrap();
    assert!(bob_md.contains("Jane Doe: Jane update."), "{bob_md}");
    assert!(bob_md.contains("Bob Smith: Bob follow-up."), "{bob_md}");

    // Re-exporting canonical JSON and importing into a third profile preserves both speakers.
    let bob_json_path = bob_dir.path().join("bob.json");
    export::export(
        &bob_snap,
        &ExportOptions {
            format: Format::Canonical,
            transcript: true,
            ..Default::default()
        },
        &bob_json_path,
    )
    .unwrap();
    let third_dir = tempfile::tempdir().unwrap();
    let third_runtime = runtime(third_dir.path()).await;
    data::import_files(
        &third_runtime,
        vec![bob_json_path],
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let third_loaded = TranscriptStore(third_runtime.clone())
        .load(
            desktop_runtime::SessionId("s".into()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    let third_speakers: Vec<&str> = third_loaded
        .segments
        .iter()
        .map(|segment| segment.speaker_label.as_str())
        .collect();
    assert_eq!(
        third_speakers,
        ["Jane Doe", "Speaker 1", "Bob Smith", "Speaker 1"]
    );
    third_runtime.shutdown().await.unwrap();

    // Clearing Bob's "This is me" switches Bob's resumed mic turn to "You" while keeping Jane.
    ops::submit(&bob_runtime, Write::SetSelfHuman(None))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let unnamed_loaded = store
        .load(
            desktop_runtime::SessionId("s".into()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    let unnamed_speakers: Vec<&str> = unnamed_loaded
        .segments
        .iter()
        .map(|segment| segment.speaker_label.as_str())
        .collect();
    assert_eq!(
        unnamed_speakers,
        ["Jane Doe", "Speaker 1", "You", "Speaker 1"]
    );

    // Apply-to-all speaker assignment on Bob's resumed turn does not overwrite Jane's imported turn.
    ops::submit(&bob_runtime, Write::SetSelfHuman(Some("h-bob".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    store
        .assign_participants(
            desktop_runtime::SessionId("s".into()),
            vec![SpeakerAssignment {
                transcript_id: "t-bob".into(),
                anchor: "w3".into(),
                human_id: "h-charlie".into(),
                scope: SpeakerScope::AllUnnumbered {
                    key: takeaway_transcript::SegmentKey {
                        channel: takeaway_transcript::ChannelProfile::DirectMic,
                        speaker_index: None,
                        speaker_human_id: None,
                    },
                    speaker_label: "Bob Smith".into(),
                },
            }],
            None,
            None,
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    let reassigned = store
        .load(
            desktop_runtime::SessionId("s".into()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    let reassigned_speakers: Vec<&str> = reassigned
        .segments
        .iter()
        .map(|segment| segment.speaker_label.as_str())
        .collect();
    assert_eq!(
        reassigned_speakers,
        ["Jane Doe", "Speaker 1", "Charlie", "Speaker 1"]
    );

    bob_runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn merging_imported_mic_contact_preserves_attribution_in_transcript_and_export_without_speaker_context()
 {
    use crate::meeting::store::TranscriptStore;
    use crate::workspace::contacts::ops::{self, Write};

    // Export a meeting with Jane as self and no speaker_context intervals.
    let jane_dir = tempfile::tempdir().unwrap();
    let jane_runtime = runtime(jane_dir.path()).await;
    jane_runtime
        .submit(|services| async move {
            for sql in [
                "INSERT INTO sessions (id, title) VALUES ('s', 'Merge Test')",
                "INSERT INTO humans (id, name) VALUES ('h-jane', 'Jane Doe')",
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t-jane', 's', 0, 1000, '[{"id":"w1","text":"My update.","start_ms":0,"end_ms":200,"channel":0},{"id":"w2","text":"Remote reply.","start_ms":300,"end_ms":500,"channel":1}]')"#,
            ] {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(super::failure)?;
            }
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&jane_runtime, Write::SetSelfHuman(Some("h-jane".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let jane_snap = data::snapshot(&jane_runtime, desktop_runtime::SessionId("s".into()))
        .await
        .unwrap();
    let export_path = jane_dir.path().join("jane.json");
    export::export(
        &jane_snap,
        &ExportOptions {
            format: Format::Canonical,
            transcript: true,
            ..Default::default()
        },
        &export_path,
    )
    .unwrap();
    jane_runtime.shutdown().await.unwrap();

    // Import into Bob's profile and merge Jane's imported contact into an existing local contact.
    let bob_dir = tempfile::tempdir().unwrap();
    let bob_runtime = runtime(bob_dir.path()).await;
    bob_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO humans (id, name) VALUES ('h-bob', 'Bob Smith'), ('h-jane-local', 'Jane Local')"
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&bob_runtime, Write::SetSelfHuman(Some("h-bob".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    data::import_files(&bob_runtime, vec![export_path], CancellationToken::new())
        .await
        .unwrap();

    ops::submit(
        &bob_runtime,
        Write::Merge {
            selected: "h-jane-local".into(),
            duplicate: "h-jane".into(),
        },
    )
    .unwrap()
    .receive()
    .await
    .unwrap();

    let loaded = TranscriptStore(bob_runtime.clone())
        .load(
            desktop_runtime::SessionId("s".into()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    let loaded_speakers: Vec<&str> = loaded
        .segments
        .iter()
        .map(|segment| segment.speaker_label.as_str())
        .collect();
    assert_eq!(loaded_speakers, ["Jane Local", "Speaker 1"]);

    let merged_snap = data::snapshot(&bob_runtime, desktop_runtime::SessionId("s".into()))
        .await
        .unwrap();
    assert_eq!(merged_snap.self_human_id.as_deref(), Some("h-jane-local"));
    assert!(
        merged_snap
            .humans
            .iter()
            .any(|human| human["id"] == "h-jane-local" && human["name"] == "Jane Local")
    );
    let md_path = bob_dir.path().join("merged.md");
    export::export(
        &merged_snap,
        &ExportOptions {
            format: Format::Markdown,
            transcript: true,
            ..Default::default()
        },
        &md_path,
    )
    .unwrap();
    let md = fs::read_to_string(&md_path).unwrap();
    assert!(
        md.contains("Jane Local: My update.")
            && !md.contains("Jane Doe")
            && !md.contains("Bob Smith")
            && !md.contains("You:"),
        "{md}"
    );

    bob_runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn reimporting_resumed_unnamed_mic_keeps_it_anonymous_for_named_recipient() {
    use crate::meeting::store::TranscriptStore;
    use crate::workspace::contacts::ops::{self, Write};

    // Jane exports a meeting where her mic is attributed to Jane Doe.
    let jane_dir = tempfile::tempdir().unwrap();
    let jane_runtime = runtime(jane_dir.path()).await;
    jane_runtime
        .submit(|services| async move {
            for sql in [
                "INSERT INTO sessions (id, title) VALUES ('s', 'Re-export Test')",
                "INSERT INTO humans (id, name) VALUES ('h-jane', 'Jane Doe')",
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t-jane', 's', 0, 1000, '[{"id":"w1","text":"Jane speaking.","start_ms":0,"end_ms":200,"channel":0}]')"#,
            ] {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(super::failure)?;
            }
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&jane_runtime, Write::SetSelfHuman(Some("h-jane".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let jane_snap = data::snapshot(&jane_runtime, desktop_runtime::SessionId("s".into()))
        .await
        .unwrap();
    let jane_export = jane_dir.path().join("jane.json");
    export::export(
        &jane_snap,
        &ExportOptions {
            format: Format::Canonical,
            transcript: true,
            ..Default::default()
        },
        &jane_export,
    )
    .unwrap();
    jane_runtime.shutdown().await.unwrap();

    // Bob (with no "This is me" contact configured) imports Jane's meeting, resumes recording,
    // and exports the combined session.
    let bob_dir = tempfile::tempdir().unwrap();
    let bob_runtime = runtime(bob_dir.path()).await;
    data::import_files(&bob_runtime, vec![jane_export], CancellationToken::new())
        .await
        .unwrap();
    bob_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                       VALUES ('t-bob', 's', 5000, 6000, '[{"id":"w2","text":"Unnamed follow-up.","start_ms":0,"end_ms":200,"channel":0}]')"#
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    let bob_snap = data::snapshot(&bob_runtime, desktop_runtime::SessionId("s".into()))
        .await
        .unwrap();
    let bob_export = bob_dir.path().join("bob.json");
    export::export(
        &bob_snap,
        &ExportOptions {
            format: Format::Canonical,
            transcript: true,
            ..Default::default()
        },
        &bob_export,
    )
    .unwrap();
    bob_runtime.shutdown().await.unwrap();

    // Alice (with "This is me" = Alice) imports Bob's export. Bob's unnamed mic speech must stay
    // "You" instead of inheriting Alice, while a new recording resumed by Alice uses "Alice".
    let alice_dir = tempfile::tempdir().unwrap();
    let alice_runtime = runtime(alice_dir.path()).await;
    alice_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO humans (id, name) VALUES ('h-alice', 'Alice Chen')".into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&alice_runtime, Write::SetSelfHuman(Some("h-alice".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    data::import_files(&alice_runtime, vec![bob_export], CancellationToken::new())
        .await
        .unwrap();

    let imported = TranscriptStore(alice_runtime.clone())
        .load(
            desktop_runtime::SessionId("s".into()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    let imported_speakers: Vec<&str> = imported
        .segments
        .iter()
        .map(|segment| segment.speaker_label.as_str())
        .collect();
    assert_eq!(imported_speakers, ["Jane Doe", "You"]);

    // Alice resumes recording and exports again; Markdown & canonical exports must keep Jane,
    // anonymous "You", and Alice distinct.
    alice_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                       VALUES ('t-alice', 's', 10000, 11000, '[{"id":"w3","text":"Alice closing.","start_ms":0,"end_ms":200,"channel":0}]')"#
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();

    let alice_snap = data::snapshot(&alice_runtime, desktop_runtime::SessionId("s".into()))
        .await
        .unwrap();
    let md_path = alice_dir.path().join("alice.md");
    export::export(
        &alice_snap,
        &ExportOptions {
            format: Format::Markdown,
            transcript: true,
            ..Default::default()
        },
        &md_path,
    )
    .unwrap();
    let md = fs::read_to_string(&md_path).unwrap();
    assert!(
        md.contains("Jane Doe: Jane speaking.")
            && md.contains("You: Unnamed follow-up.")
            && md.contains("Alice Chen: Alice closing."),
        "{md}"
    );
    let alice_export = alice_dir.path().join("alice.json");
    export::export(
        &alice_snap,
        &ExportOptions {
            format: Format::Canonical,
            transcript: true,
            ..Default::default()
        },
        &alice_export,
    )
    .unwrap();
    alice_runtime.shutdown().await.unwrap();

    // Carol importing Alice's export must also preserve Jane, unnamed "You", and Alice.
    let carol_dir = tempfile::tempdir().unwrap();
    let carol_runtime = runtime(carol_dir.path()).await;
    carol_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO humans (id, name) VALUES ('h-carol', 'Carol Ng')".into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&carol_runtime, Write::SetSelfHuman(Some("h-carol".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    data::import_files(&carol_runtime, vec![alice_export], CancellationToken::new())
        .await
        .unwrap();
    let carol_loaded = TranscriptStore(carol_runtime.clone())
        .load(
            desktop_runtime::SessionId("s".into()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    let carol_speakers: Vec<&str> = carol_loaded
        .segments
        .iter()
        .map(|segment| segment.speaker_label.as_str())
        .collect();
    assert_eq!(carol_speakers, ["Jane Doe", "You", "Alice Chen"]);
    carol_runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn importing_solo_meetings_after_editing_self_contact_does_not_conflict_or_overwrite() {
    use crate::meeting::store::TranscriptStore;
    use crate::workspace::contacts::ops::{self, Write};

    let jane_dir = tempfile::tempdir().unwrap();
    let jane_runtime = runtime(jane_dir.path()).await;
    jane_runtime
        .submit(|services| async move {
            for sql in [
                "INSERT INTO sessions (id, title) VALUES ('s1', 'Solo 1'), ('s2', 'Solo 2')",
                "INSERT INTO humans (id, name, updated_at) VALUES ('h-jane', 'Jane', '2026-12-01T00:00:00.000Z')",
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t1', 's1', 0, 1000, '[{"id":"w1","text":"First solo.","start_ms":0,"end_ms":200,"channel":0}]')"#,
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t2', 's2', 0, 1000, '[{"id":"w2","text":"Second solo.","start_ms":0,"end_ms":200,"channel":0}]')"#,
            ] {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(super::failure)?;
            }
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&jane_runtime, Write::SetSelfHuman(Some("h-jane".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let snap1 = data::snapshot(&jane_runtime, desktop_runtime::SessionId("s1".into()))
        .await
        .unwrap();

    // Edit Jane's contact between exports so the two snapshots carry different human rows.
    jane_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "UPDATE humans SET name = 'Jane Doe', updated_at = '2026-12-02T00:00:00.000Z' WHERE id = 'h-jane'"
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    let snap2 = data::snapshot(&jane_runtime, desktop_runtime::SessionId("s2".into()))
        .await
        .unwrap();
    jane_runtime.shutdown().await.unwrap();

    // Batch import into a fresh database must succeed without Conflict and keep attribution.
    let batch_dir = tempfile::tempdir().unwrap();
    let batch_runtime = runtime(batch_dir.path()).await;
    data::import_meetings(
        &batch_runtime,
        vec![snap1.clone(), snap2.clone()],
        CancellationToken::new(),
    )
    .await
    .unwrap();
    for session_id in ["s1", "s2"] {
        let loaded = TranscriptStore(batch_runtime.clone())
            .load(
                desktop_runtime::SessionId(session_id.into()),
                CancellationToken::new(),
            )
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(loaded.segments[0].speaker_label, "Jane Doe");
    }
    batch_runtime.shutdown().await.unwrap();

    // Sequential import into a database that already has a locally edited contact row must also
    // succeed without overwriting the destination contact.
    let seq_dir = tempfile::tempdir().unwrap();
    let seq_runtime = runtime(seq_dir.path()).await;
    seq_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO humans (id, name, email, updated_at) VALUES ('h-jane', 'Jane Local', 'local@example.com', '2026-12-03T00:00:00.000Z')"
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    data::import_meetings(&seq_runtime, vec![snap1], CancellationToken::new())
        .await
        .unwrap();
    data::import_meetings(&seq_runtime, vec![snap2], CancellationToken::new())
        .await
        .unwrap();
    let rows = seq_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "SELECT name, email FROM humans WHERE id = 'h-jane'".into(),
                    vec![],
                )
                .await
                .map_err(super::failure)
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert_eq!(rows[0]["name"].as_str(), Some("Jane Local"));
    assert_eq!(rows[0]["email"].as_str(), Some("local@example.com"));
    for session_id in ["s1", "s2"] {
        let loaded = TranscriptStore(seq_runtime.clone())
            .load(
                desktop_runtime::SessionId(session_id.into()),
                CancellationToken::new(),
            )
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(loaded.segments[0].speaker_label, "Jane Local");
    }
    seq_runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn snapshot_omits_self_contact_when_note_has_no_transcript() {
    use crate::workspace::contacts::ops::{self, Write};

    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(dir.path()).await;
    runtime
        .submit(|services| async move {
            for sql in [
                "INSERT INTO sessions (id, title) VALUES ('s-note', 'Memo Only')",
                "INSERT INTO session_documents (id, session_id, body) VALUES ('d1', 's-note', '{\"type\":\"doc\",\"content\":[{\"type\":\"paragraph\"}]}')",
                "INSERT INTO humans (id, name, email, phone, memo) VALUES ('h-me', 'Jane Doe', 'private@example.com', '555-0100', 'private notes')",
            ] {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(super::failure)?;
            }
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&runtime, Write::SetSelfHuman(Some("h-me".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();

    let snap = data::snapshot(&runtime, desktop_runtime::SessionId("s-note".into()))
        .await
        .unwrap();
    assert_eq!(snap.self_human_id, None);
    assert!(snap.humans.is_empty());
    let serialized = serde_json::to_string(&snap).unwrap();
    assert!(!serialized.contains("private@example.com"));
    assert!(!serialized.contains("self_human_id"));
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn snapshot_strips_session_self_human_id_while_import_keeps_the_metadata_fallback() {
    use crate::meeting::store::TranscriptStore;

    let src_dir = tempfile::tempdir().unwrap();
    let src_runtime = runtime(src_dir.path()).await;
    src_runtime
        .submit(|services| async move {
            for sql in [
                r#"INSERT INTO sessions (id, title, metadata_json) VALUES ('s-stale', 'Stale Meta', '{"self_human_id":"h-stale","custom":"keep"}')"#,
                "INSERT INTO humans (id, name) VALUES ('h-stale', 'Stale Owner')",
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t1', 's-stale', 0, 1000, '[{"id":"w1","text":"My line.","start_ms":0,"end_ms":200,"channel":0}]')"#,
            ] {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(super::failure)?;
            }
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();

    // With "This is me" unset, snapshot strips session.metadata_json.self_human_id while
    // preserving other metadata fields.
    let snap = data::snapshot(&src_runtime, desktop_runtime::SessionId("s-stale".into()))
        .await
        .unwrap();
    assert_eq!(snap.self_human_id, None);
    let exported_meta: Value =
        serde_json::from_str(snap.session["metadata_json"].as_str().unwrap()).unwrap();
    assert!(exported_meta.get("self_human_id").is_none());
    assert_eq!(exported_meta["custom"], "keep");
    src_runtime.shutdown().await.unwrap();

    // Reimporting the snapshot into a DB that knows h-stale must keep the transcript anonymous
    // ("You") instead of restoring h-stale from stale session metadata.
    let dest_dir = tempfile::tempdir().unwrap();
    let dest_runtime = runtime(dest_dir.path()).await;
    dest_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO humans (id, name) VALUES ('h-stale', 'Stale Owner'), ('h-meta', 'Metadata Owner')"
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    data::import_meetings(&dest_runtime, vec![snap.clone()], CancellationToken::new())
        .await
        .unwrap();
    let loaded = TranscriptStore(dest_runtime.clone())
        .load(
            desktop_runtime::SessionId("s-stale".into()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert_eq!(loaded.segments[0].speaker_label, "You");

    // Export files that only store self_human_id in session.metadata_json must
    // still be honored on import and stripped from the stored session metadata.
    let mut metadata_only = snap;
    metadata_only.session["id"] = json!("s-meta");
    metadata_only.session["metadata_json"] = json!(r#"{"self_human_id":"h-meta","custom":"old"}"#);
    metadata_only.transcripts[0]["id"] = json!("t-meta");
    metadata_only.transcripts[0]["session_id"] = json!("s-meta");
    metadata_only.self_human_id = None;
    data::import_meetings(&dest_runtime, vec![metadata_only], CancellationToken::new())
        .await
        .unwrap();
    let metadata_loaded = TranscriptStore(dest_runtime.clone())
        .load(
            desktop_runtime::SessionId("s-meta".into()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert_eq!(metadata_loaded.segments[0].speaker_label, "Metadata Owner");
    let stored_meta = dest_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "SELECT metadata_json FROM sessions WHERE id = 's-meta'".into(),
                    vec![],
                )
                .await
                .map_err(super::failure)
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    let parsed_meta: Value =
        serde_json::from_str(stored_meta[0]["metadata_json"].as_str().unwrap()).unwrap();
    assert!(parsed_meta.get("self_human_id").is_none());
    assert_eq!(parsed_meta["custom"], "old");
    dest_runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn importing_meeting_rejects_soft_deleted_existing_speaker_contact_with_conflict() {
    use crate::workspace::contacts::ops::{self, Write};

    let src_dir = tempfile::tempdir().unwrap();
    let src_runtime = runtime(src_dir.path()).await;
    src_runtime
        .submit(|services| async move {
            for sql in [
                "INSERT INTO sessions (id, title) VALUES ('s-del', 'Solo Note')",
                "INSERT INTO humans (id, name) VALUES ('h-jane', 'Jane Doe')",
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t-del', 's-del', 0, 1000, '[{"id":"w1","text":"Solo line.","start_ms":0,"end_ms":200,"channel":0}]')"#,
            ] {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(super::failure)?;
            }
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&src_runtime, Write::SetSelfHuman(Some("h-jane".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let snap = data::snapshot(&src_runtime, desktop_runtime::SessionId("s-del".into()))
        .await
        .unwrap();
    src_runtime.shutdown().await.unwrap();

    // Destination already has a soft-deleted row for h-jane: speaker-only import must fail with
    // Conflict instead of silently reusing the tombstoned contact.
    let dest_dir = tempfile::tempdir().unwrap();
    let dest_runtime = runtime(dest_dir.path()).await;
    dest_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO humans (id, name, deleted_at) VALUES ('h-jane', 'Deleted Jane', '2026-12-01T00:00:00.000Z')"
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();

    let err = data::import_meetings(&dest_runtime, vec![snap], CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(err, ServiceError::Conflict), "{err:?}");

    let rows = dest_runtime
        .submit(|services| async move {
            let sessions = services
                .executor
                .execute("SELECT id FROM sessions WHERE id = 's-del'".into(), vec![])
                .await
                .map_err(super::failure)?;
            let humans = services
                .executor
                .execute(
                    "SELECT deleted_at FROM humans WHERE id = 'h-jane'".into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok((sessions, humans))
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert!(rows.0.is_empty());
    assert!(rows.1[0]["deleted_at"].as_str().is_some());
    dest_runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn speaker_only_import_allows_later_participant_upgrade_unless_locally_edited() {
    use crate::meeting::store::TranscriptStore;
    use crate::workspace::contacts::ops::{self, Write};

    let src_dir = tempfile::tempdir().unwrap();
    let src_runtime = runtime(src_dir.path()).await;
    src_runtime
        .submit(|services| async move {
            for sql in [
                "INSERT INTO sessions (id, title) VALUES ('s-solo', 'Solo'), ('s-part', 'With Jane'), ('s-part-2', 'Later Jane')",
                "INSERT INTO humans (id, name, updated_at) VALUES ('h-jane', 'Jane', '2026-12-01T00:00:00.000Z')",
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t-solo', 's-solo', 0, 1000, '[{"id":"w1","text":"Solo update.","start_ms":0,"end_ms":200,"channel":0}]')"#,
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t-part', 's-part', 0, 1000, '[{"id":"w2","text":"Participant update.","start_ms":0,"end_ms":200,"channel":0}]')"#,
                "INSERT INTO session_participants (id, session_id, human_id, display_name) VALUES ('p1', 's-part', 'h-jane', 'Jane Doe'), ('p2', 's-part-2', 'h-jane', 'Jane Third')",
            ] {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(super::failure)?;
            }
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&src_runtime, Write::SetSelfHuman(Some("h-jane".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let solo_snap = data::snapshot(&src_runtime, desktop_runtime::SessionId("s-solo".into()))
        .await
        .unwrap();

    // Rename Jane and export a participant note.
    src_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "UPDATE humans SET name = 'Jane Doe', email = 'jane@example.com', updated_at = '2026-12-02T00:00:00.000Z' WHERE id = 'h-jane'"
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    let participant_snap =
        data::snapshot(&src_runtime, desktop_runtime::SessionId("s-part".into()))
            .await
            .unwrap();

    // Rename Jane a third time and export another participant note.
    src_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "UPDATE humans SET name = 'Jane Third', updated_at = '2026-12-03T00:00:00.000Z' WHERE id = 'h-jane'"
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    let second_participant_snap =
        data::snapshot(&src_runtime, desktop_runtime::SessionId("s-part-2".into()))
            .await
            .unwrap();
    src_runtime.shutdown().await.unwrap();

    // 1) Importing a solo note then a separate participant note upgrades the untouched
    // speaker-only contact in place, clears the internal tracking entry, and blocks subsequent
    // conflicting participant imports.
    let upgrade_dir = tempfile::tempdir().unwrap();
    let upgrade_runtime = runtime(upgrade_dir.path()).await;
    data::import_meetings(
        &upgrade_runtime,
        vec![solo_snap.clone()],
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let exported_after_solo = data::snapshot(
        &upgrade_runtime,
        desktop_runtime::SessionId("s-solo".into()),
    )
    .await
    .unwrap();
    assert!(
        !serde_json::to_string(&exported_after_solo)
            .unwrap()
            .contains("speaker_only_imported_humans")
    );

    data::import_meetings(
        &upgrade_runtime,
        vec![participant_snap.clone()],
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let upgraded_human = upgrade_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "SELECT name, email FROM humans WHERE id = 'h-jane'".into(),
                    vec![],
                )
                .await
                .map_err(super::failure)
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert_eq!(upgraded_human[0]["name"].as_str(), Some("Jane Doe"));
    assert_eq!(
        upgraded_human[0]["email"].as_str(),
        Some("jane@example.com")
    );
    assert_eq!(
        data::setting_value(&upgrade_runtime, "speaker_only_imported_humans".into())
            .await
            .unwrap(),
        None
    );
    for session_id in ["s-solo", "s-part"] {
        let loaded = TranscriptStore(upgrade_runtime.clone())
            .load(
                desktop_runtime::SessionId(session_id.into()),
                CancellationToken::new(),
            )
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(loaded.segments[0].speaker_label, "Jane Doe");
    }

    // Once upgraded to a full participant contact, a later conflicting participant import must
    // still raise ServiceError::Conflict.
    let third_err = data::import_meetings(
        &upgrade_runtime,
        vec![second_participant_snap],
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(matches!(third_err, ServiceError::Conflict), "{third_err:?}");
    upgrade_runtime.shutdown().await.unwrap();

    // 2) If the user locally edits the speaker-only imported contact before importing the
    // participant note, preserve ServiceError::Conflict and keep the local edit intact.
    let edited_dir = tempfile::tempdir().unwrap();
    let edited_runtime = runtime(edited_dir.path()).await;
    data::import_meetings(&edited_runtime, vec![solo_snap], CancellationToken::new())
        .await
        .unwrap();
    edited_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "UPDATE humans SET name = 'Jane Local Edit' WHERE id = 'h-jane'".into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    let conflict = data::import_meetings(
        &edited_runtime,
        vec![participant_snap],
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(matches!(conflict, ServiceError::Conflict), "{conflict:?}");
    let kept = edited_runtime
        .submit(|services| async move {
            services
                .executor
                .execute("SELECT name FROM humans WHERE id = 'h-jane'".into(), vec![])
                .await
                .map_err(super::failure)
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert_eq!(kept[0]["name"].as_str(), Some("Jane Local Edit"));
    edited_runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn older_participant_import_preserves_newer_speaker_only_contact_details() {
    use crate::workspace::contacts::ops::{self, Write};

    let src_dir = tempfile::tempdir().unwrap();
    let src_runtime = runtime(src_dir.path()).await;
    src_runtime
        .submit(|services| async move {
            for sql in [
                "INSERT INTO sessions (id, title) VALUES ('s-part-old', 'Earlier Participant'), ('s-solo-1', 'Newer Solo 1'), ('s-solo-2', 'Newer Solo 2'), ('s-part-new', 'Later Participant')",
                "INSERT INTO humans (id, name, phone, updated_at) VALUES ('h-jane', 'Jane', '', '2026-12-01T00:00:00.000Z')",
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t-part-old', 's-part-old', 0, 1000, '[{"id":"w1","text":"Old participant line.","start_ms":0,"end_ms":200,"channel":0}]')"#,
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t-solo-1', 's-solo-1', 0, 1000, '[{"id":"w2","text":"Newer solo 1.","start_ms":0,"end_ms":200,"channel":0}]')"#,
                r#"INSERT INTO transcripts (id, session_id, started_at_ms, ended_at_ms, words_json)
                   VALUES ('t-solo-2', 's-solo-2', 0, 1000, '[{"id":"w3","text":"Newer solo 2.","start_ms":0,"end_ms":200,"channel":0}]')"#,
                "INSERT INTO session_participants (id, session_id, human_id, display_name) VALUES ('p-old', 's-part-old', 'h-jane', 'Jane'), ('p-new', 's-part-new', 'h-jane', 'Jane Third')",
            ] {
                services
                    .executor
                    .execute(sql.into(), vec![])
                    .await
                    .map_err(super::failure)?;
            }
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    ops::submit(&src_runtime, Write::SetSelfHuman(Some("h-jane".into())))
        .unwrap()
        .receive()
        .await
        .unwrap();
    let older_participant_snap = data::snapshot(
        &src_runtime,
        desktop_runtime::SessionId("s-part-old".into()),
    )
    .await
    .unwrap();

    // Jane adds her phone number before exporting solo recordings.
    src_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "UPDATE humans SET name = 'Jane Doe', phone = '555-0100', updated_at = '2026-12-02T00:00:00.000Z' WHERE id = 'h-jane'"
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    let newer_solo_1 = data::snapshot(&src_runtime, desktop_runtime::SessionId("s-solo-1".into()))
        .await
        .unwrap();
    let newer_solo_2 = data::snapshot(&src_runtime, desktop_runtime::SessionId("s-solo-2".into()))
        .await
        .unwrap();

    src_runtime
        .submit(|services| async move {
            services
                .executor
                .execute(
                    "UPDATE humans SET name = 'Jane Third', phone = '555-0199', updated_at = '2026-12-03T00:00:00.000Z' WHERE id = 'h-jane'"
                        .into(),
                    vec![],
                )
                .await
                .map_err(super::failure)?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    let later_participant_snap = data::snapshot(
        &src_runtime,
        desktop_runtime::SessionId("s-part-new".into()),
    )
    .await
    .unwrap();
    src_runtime.shutdown().await.unwrap();

    let read_jane = |rt: &RuntimeHandle| {
        let rt = rt.clone();
        async move {
            let rows = rt
                .submit(|services| async move {
                    services
                        .executor
                        .execute(
                            "SELECT name, phone, updated_at FROM humans WHERE id = 'h-jane'".into(),
                            vec![],
                        )
                        .await
                        .map_err(super::failure)
                })
                .unwrap()
                .receive()
                .await
                .unwrap();
            (
                rows[0]["name"].as_str().unwrap().to_owned(),
                rows[0]["phone"].as_str().unwrap().to_owned(),
                rows[0]["updated_at"].as_str().unwrap().to_owned(),
            )
        }
    };

    // 1) Cross-import reverse order: importing an older participant export after a newer
    // speaker-only export must keep Jane's newer contact details and untrack the contact.
    let cross_dir = tempfile::tempdir().unwrap();
    let cross_runtime = runtime(cross_dir.path()).await;
    data::import_meetings(
        &cross_runtime,
        vec![newer_solo_1.clone()],
        CancellationToken::new(),
    )
    .await
    .unwrap();
    data::import_meetings(
        &cross_runtime,
        vec![older_participant_snap.clone()],
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        read_jane(&cross_runtime).await,
        (
            "Jane Doe".into(),
            "555-0100".into(),
            "2026-12-02T00:00:00.000Z".into()
        )
    );
    assert_eq!(
        data::setting_value(&cross_runtime, "speaker_only_imported_humans".into())
            .await
            .unwrap(),
        None
    );
    let later_err = data::import_meetings(
        &cross_runtime,
        vec![later_participant_snap],
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(matches!(later_err, ServiceError::Conflict), "{later_err:?}");
    cross_runtime.shutdown().await.unwrap();

    // 2) Batched tracked-existing upgrade path: DB already has tracked newer speaker-only row,
    // and the follow-up batch carries another speaker-only note before the older participant note.
    let tracked_batch_dir = tempfile::tempdir().unwrap();
    let tracked_batch_runtime = runtime(tracked_batch_dir.path()).await;
    data::import_meetings(
        &tracked_batch_runtime,
        vec![newer_solo_1.clone()],
        CancellationToken::new(),
    )
    .await
    .unwrap();
    data::import_meetings(
        &tracked_batch_runtime,
        vec![newer_solo_2, older_participant_snap.clone()],
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        read_jane(&tracked_batch_runtime).await,
        (
            "Jane Doe".into(),
            "555-0100".into(),
            "2026-12-02T00:00:00.000Z".into()
        )
    );
    assert_eq!(
        data::setting_value(
            &tracked_batch_runtime,
            "speaker_only_imported_humans".into()
        )
        .await
        .unwrap(),
        None
    );
    tracked_batch_runtime.shutdown().await.unwrap();

    // 3) Batched fresh-insert path: importing newer solo then older participant in one batch
    // must keep Jane's newer phone number.
    let fresh_batch_dir = tempfile::tempdir().unwrap();
    let fresh_batch_runtime = runtime(fresh_batch_dir.path()).await;
    data::import_meetings(
        &fresh_batch_runtime,
        vec![newer_solo_1.clone(), older_participant_snap.clone()],
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        read_jane(&fresh_batch_runtime).await,
        (
            "Jane Doe".into(),
            "555-0100".into(),
            "2026-12-02T00:00:00.000Z".into()
        )
    );
    assert_eq!(
        data::setting_value(&fresh_batch_runtime, "speaker_only_imported_humans".into())
            .await
            .unwrap(),
        None
    );
    fresh_batch_runtime.shutdown().await.unwrap();

    // 4) Revision comparison parses RFC 3339 offsets instead of raw string order and rejects
    // equal or missing timestamps when fields differ.
    let tz_dir = tempfile::tempdir().unwrap();
    let tz_runtime = runtime(tz_dir.path()).await;
    data::import_meetings(&tz_runtime, vec![newer_solo_1], CancellationToken::new())
        .await
        .unwrap();

    let mut equal_instant = older_participant_snap.clone();
    equal_instant.humans[0]["updated_at"] = json!("2026-12-02T09:00:00+09:00");
    let eq_err = data::import_meetings(&tz_runtime, vec![equal_instant], CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(eq_err, ServiceError::Conflict), "{eq_err:?}");

    let mut missing_ts = older_participant_snap.clone();
    missing_ts.humans[0]["updated_at"] = json!("");
    let missing_err =
        data::import_meetings(&tz_runtime, vec![missing_ts], CancellationToken::new())
            .await
            .unwrap_err();
    assert!(
        matches!(missing_err, ServiceError::Conflict),
        "{missing_err:?}"
    );

    // 2026-12-02T08:00:00+09:00 == 2026-12-01T23:00:00Z (older than 2026-12-02T00:00:00Z even
    // though its string sorts after it).
    let mut older_offset = older_participant_snap;
    older_offset.humans[0]["updated_at"] = json!("2026-12-02T08:00:00+09:00");
    data::import_meetings(&tz_runtime, vec![older_offset], CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        read_jane(&tz_runtime).await,
        (
            "Jane Doe".into(),
            "555-0100".into(),
            "2026-12-02T00:00:00.000Z".into()
        )
    );
    tz_runtime.shutdown().await.unwrap();
}
