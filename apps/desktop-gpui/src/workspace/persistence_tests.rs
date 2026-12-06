use std::{sync::Arc, time::Duration};

use chrono::NaiveDate;
use desktop_runtime::{CancellationToken, Profile, RuntimeHandle, ServiceError, SessionId};
use futures::executor::block_on;
use serde_json::{Value, json};

use super::{
    automations::{self, Step, Workflow},
    calendar::{Clock, by_day, load_calendar, month_days},
    folders,
    navigation::Route,
    notes::{self, NoteCommand},
    picker::{NOTES_QUERY, load_recent, save_recent},
    pins, templates, undo_delete,
};

#[test]
fn pins_use_cas_and_malformed_storage_cannot_become_empty_success() {
    block_on(async {
        let (_directory, runtime) = start().await;
        let (base, routes) = pins::load(&runtime).unwrap().receive().await.unwrap();
        assert!(routes.is_empty());
        let routes: Arc<[Route]> = vec![Route::Contacts, Route::Calendar].into();
        pins::save(&runtime, base.clone(), routes.clone())
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert!(matches!(
            pins::save(&runtime, base, Arc::from([]))
                .unwrap()
                .receive()
                .await,
            Err(ServiceError::Conflict)
        ));
        let (_, restored) = pins::load(&runtime).unwrap().receive().await.unwrap();
        assert_eq!(restored.as_slice(), routes.as_ref());
        execute(
            &runtime,
            "UPDATE app_settings SET value_json = '{broken' WHERE id = 'gpui_pinned_tabs'",
            vec![],
        )
        .await;
        assert!(pins::load(&runtime).unwrap().receive().await.is_err());
        let raw = execute(
            &runtime,
            "SELECT value_json FROM app_settings WHERE id = 'gpui_pinned_tabs'",
            vec![],
        )
        .await;
        assert_eq!(raw[0]["value_json"], "{broken");
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn picker_lists_local_notes_newest_first_and_skips_deleted_notes() {
    block_on(async {
        let (_directory, runtime) = start().await;
        execute(&runtime,"INSERT INTO sessions(id,title,created_at) VALUES ('local','Local','2024-01-01'),('older','Older','2023-01-01T00:00:00Z')",vec![]).await;
        let ids = |rows: Vec<Value>| {
            rows.iter()
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(execute(&runtime, NOTES_QUERY, vec![]).await),
            ["local", "older"]
        );
        execute(
            &runtime,
            "UPDATE sessions SET deleted_at='deleted' WHERE id='local'",
            vec![],
        )
        .await;
        assert_eq!(ids(execute(&runtime, NOTES_QUERY, vec![]).await), ["older"]);
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn recently_opened_notes_persist_and_malformed_storage_reads_as_empty() {
    block_on(async {
        let (_directory, runtime) = start().await;
        let load = || async {
            load_recent(&runtime, CancellationToken::new())
                .unwrap()
                .receive()
                .await
                .unwrap()
        };
        assert!(load().await.is_empty());
        let recent = vec![SessionId("b".into()), SessionId("a".into())];
        save_recent(&runtime, recent.clone())
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(load().await, recent);
        execute(
            &runtime,
            "UPDATE app_settings SET value_json='{oops' WHERE id='gpui_recent_sessions'",
            vec![],
        )
        .await;
        assert!(load().await.is_empty());
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn malformed_workflow_storage_is_an_error_and_remains_unchanged() {
    block_on(async {
        let (_directory, runtime) = start().await;
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES ('automation_workflows','{invalid')",
            vec![],
        )
        .await;
        let workflow = Workflow::empty(None, None, "Untitled automation");
        assert!(
            automations::save(&runtime, workflow)
                .unwrap()
                .receive()
                .await
                .is_err()
        );
        let rows = execute(
            &runtime,
            "SELECT value_json FROM app_settings WHERE id='automation_workflows'",
            vec![],
        )
        .await;
        assert_eq!(rows[0]["value_json"], "{invalid");
        runtime.shutdown().await.unwrap();
    });
}

async fn execute(runtime: &RuntimeHandle, sql: &str, params: Vec<Value>) -> Vec<Value> {
    let sql = sql.to_owned();
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(sql, params)
                .await
                .map_err(|error| ServiceError::Failed(error.to_string().into()))
        })
        .unwrap()
        .receive()
        .await
        .unwrap()
}

async fn start() -> (tempfile::TempDir, RuntimeHandle) {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, ready) = RuntimeHandle::start(Profile {
        database: directory.path().join("workspace.sqlite"),
    })
    .unwrap();
    ready.receive().await.unwrap();
    (directory, runtime)
}

#[test]
fn timeline_events_skip_ignored_declined_and_noted_events() {
    block_on(async {
        let (_directory, runtime) = start().await;
        execute(
            &runtime,
            "INSERT INTO calendars(id,name,enabled) VALUES ('work','Work',1)",
            vec![],
        )
        .await;
        for (id, tracking, offset, attendance) in [
            ("upcoming", "a", "+1 hours", None),
            ("ignored", "b", "+1 hours", None),
            (
                "declined",
                "c",
                "+1 hours",
                Some(r#"{"self_status":"declined"}"#),
            ),
            ("noted", "d", "+1 hours", None),
            ("next-week", "f", "+7 days", None),
        ] {
            execute(
                &runtime,
                "INSERT INTO events(id,title,calendar_id,tracking_id_event,started_at,ended_at,attendance_json)
                VALUES (?1,?1,'work',?2,strftime('%Y-%m-%dT%H:%M:%SZ','now',?3),
                    strftime('%Y-%m-%dT%H:%M:%SZ','now',?3,'+1 hours'),?4)",
                vec![json!(id), json!(tracking), json!(offset), json!(attendance)],
            )
            .await;
        }
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,event_json) VALUES ('note','Noted',?)",
            vec![json!(r#"{"tracking_id":"d"}"#)],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES ('ignored_events',?)",
            vec![json!(r#"[{"tracking_id":"b"},"plain"]"#)],
        )
        .await;
        let window = super::timeline::load_events(&runtime, CancellationToken::new())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let ids = window
            .events
            .iter()
            .map(|event| event.id.as_ref())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["upcoming"]);
        assert!(
            window.later,
            "next week's event leaves more for the calendar"
        );
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn note_folder_resolution_follows_moved_and_locked_notes_and_rejects_deleted_notes() {
    block_on(async {
        let (directory, runtime) = start().await;
        let session = runtime
            .create_note("Folder reveal".into())
            .unwrap()
            .receive()
            .await
            .unwrap()
            .summary
            .id;
        let path = directory
            .path()
            .join("vault/sessions/Research")
            .join(session.0.as_ref());
        std::fs::create_dir_all(&path).unwrap();
        assert_eq!(
            notes::directory(&runtime, session.clone())
                .unwrap()
                .receive()
                .await
                .unwrap()
                .canonicalize()
                .unwrap(),
            // Compare the same file despite macOS symlinks or Windows extended-length paths.
            path.canonicalize().unwrap()
        );
        execute(
            &runtime,
            "UPDATE sessions SET locked=1 WHERE id=?",
            vec![json!(session)],
        )
        .await;
        // Locked notes authenticate in the UI before they are shown in Finder.
        assert!(
            notes::directory(&runtime, session.clone())
                .unwrap()
                .receive()
                .await
                .is_ok()
        );
        execute(
            &runtime,
            "UPDATE sessions SET locked=0,deleted_at='deleted' WHERE id=?",
            vec![json!(session)],
        )
        .await;
        assert!(
            notes::directory(&runtime, session)
                .unwrap()
                .receive()
                .await
                .is_err()
        );
        assert!(path.is_dir());
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn note_folder_resolution_rejects_missing_directories_and_regular_files() {
    block_on(async {
        let (directory, runtime) = start().await;
        let session = runtime
            .create_note("Missing folder".into())
            .unwrap()
            .receive()
            .await
            .unwrap()
            .summary
            .id;
        let path = directory
            .path()
            .join("vault/sessions")
            .join(session.0.as_ref());
        let error = notes::directory(&runtime, session.clone())
            .unwrap()
            .receive()
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Note folder is unavailable"));
        assert!(!path.exists());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not a directory").unwrap();
        let error = notes::directory(&runtime, session)
            .unwrap()
            .receive()
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not a directory"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "not a directory");
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn folder_material_commands_copy_checksum_and_soft_delete_the_catalog_entry() {
    block_on(async {
        let (directory, runtime) = start().await;
        folders::create(&runtime, "Research".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let path = directory.path().join("syllabus.txt");
        std::fs::write(&path, "日本 syllabus").unwrap();
        super::folders::material_command(
            &runtime,
            "Research".into(),
            super::folders::MaterialCommand::Import(path),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        let materials = super::folders::materials(&runtime, "Research".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(materials.len(), 1);
        let rows = execute(&runtime, "SELECT * FROM folder_attachments", vec![]).await;
        assert_eq!(rows[0]["sha256"].as_str().unwrap().len(), 64);
        assert_eq!(rows[0]["relative_path"], "materials/syllabus.txt");
        assert_eq!(
            std::fs::read_to_string(
                directory
                    .path()
                    .join("vault/sessions/Research/materials/syllabus.txt")
            )
            .unwrap(),
            "日本 syllabus"
        );
        super::folders::material_command(
            &runtime,
            "Research".into(),
            super::folders::MaterialCommand::Remove(materials[0].id.clone()),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert!(
            super::folders::materials(&runtime, "Research".into())
                .unwrap()
                .receive()
                .await
                .unwrap()
                .is_empty()
        );
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn pre_meeting_brief_automation_writes_empty_memo_from_past_notes_and_skips_nonempty_memos() {
    use crate::meeting::ai::{AiServices, ProviderAdapter, ProviderEvent, Request};
    use futures::StreamExt as _;

    struct BriefFakeProvider;
    impl ProviderAdapter for BriefFakeProvider {
        fn stream(
            &self,
            _request: Request,
        ) -> futures::future::BoxFuture<
            'static,
            desktop_runtime::Result<
                futures::stream::BoxStream<'static, desktop_runtime::Result<ProviderEvent>>,
            >,
        > {
            let reply = r#"{"opener":"Review security timeline","bullets":["SOC2 report requested","Pilot closes Friday","Confirm legal owner"]}"#;
            Box::pin(async move {
                Ok(futures::stream::iter(vec![Ok(ProviderEvent::Text(reply.to_owned()))]).boxed())
            })
        }
    }

    block_on(async {
        let (_directory, runtime) = start().await;
        let empty_session = runtime
            .create_note("Acme Discovery".into())
            .unwrap()
            .receive()
            .await
            .unwrap()
            .summary
            .id;
        execute(
            &runtime,
            "INSERT INTO humans(id,name) VALUES ('h1','Ada Lovelace')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES
                ('sp1',?,'h1','Ada Lovelace','ada@acme.example.com','auto')",
            vec![json!(empty_session.0)],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,started_at,created_at) VALUES ('sess-past','Past Sync','2026-10-01T10:00:00Z','2026-10-01T10:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('doc-past','sess-past','summary','markdown','SOC2 report requested')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES
                ('sp-past','sess-past','h1','Ada Lovelace','ada@acme.example.com','auto')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES
                ('automation_pre_meeting_brief_enabled','true'),
                ('automation_pre_meeting_brief_config',?)",
            vec![json!(json!(r#"{"leadMinutes":15}"#).to_string())],
        )
        .await;

        let schedule = super::automation_runner::brief_automation_schedule(&runtime)
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(schedule.max_lead_minutes, Some(15));

        let ai = Arc::new(
            AiServices::new(
                runtime.clone(),
                Arc::new(|_| {
                    let adapter: Arc<dyn ProviderAdapter> = Arc::new(BriefFakeProvider);
                    Box::pin(async move { Ok(adapter) })
                }),
                Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
                Arc::new(|_| false),
            )
            .unwrap(),
        );

        let wrote = super::automation_runner::run_pre_meeting_briefs(
            &runtime,
            ai.clone(),
            empty_session.clone(),
            10,
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(wrote, super::automation_runner::PreMeetingBriefRun::Written);

        let opened = runtime
            .open_session(empty_session.clone(), CancellationToken::new())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let saved_note = opened.note.unwrap();
        assert_eq!(saved_note.body_format.as_ref(), "prosemirror_json");
        assert!(saved_note.body.contains("Review security timeline"));

        // Re-running for the same session is deduplicated.
        let rerun = super::automation_runner::run_pre_meeting_briefs(
            &runtime,
            ai.clone(),
            empty_session,
            10,
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            rerun,
            super::automation_runner::PreMeetingBriefRun::DoneNoOp
        );

        // Existing user memos — plain text, attachment-only TipTap docs, and non-blank Markdown
        // memos like "123" — are never overwritten.
        for (idx, (title, format, body)) in [
            (
                "Existing Agenda",
                "prosemirror_json",
                r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"My manual agenda"}]}]}"#,
            ),
            (
                "Attachment Only",
                "prosemirror_json",
                r#"{"type":"doc","content":[{"type":"attachment","attrs":{"id":"att-1","name":"deck.pdf"}}]}"#,
            ),
            ("Numeric Markdown", "markdown", "123"),
        ]
        .into_iter()
        .enumerate()
        {
            let non_empty = runtime
                .create_note(title.into())
                .unwrap()
                .receive()
                .await
                .unwrap();
            let note_doc = non_empty.note.unwrap();
            let sid = non_empty.summary.id;
            execute(
                &runtime,
                "UPDATE session_documents SET body_format = ?, body = ? WHERE id = ?",
                vec![json!(format), json!(body), json!(note_doc.id.0)],
            )
            .await;
            execute(
                &runtime,
                "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES
                    (?,?,'h1','Ada Lovelace','ada@acme.example.com','auto')",
                vec![json!(format!("sp-ne-{idx}")), json!(sid.0)],
            )
            .await;
            let outcome = super::automation_runner::run_pre_meeting_briefs(
                &runtime,
                ai.clone(),
                sid.clone(),
                10,
            )
            .unwrap()
            .receive()
            .await
            .unwrap();
            assert_eq!(
                outcome,
                super::automation_runner::PreMeetingBriefRun::DoneNoOp,
                "{title}"
            );
            let reopened = runtime
                .open_session(sid, CancellationToken::new())
                .unwrap()
                .receive()
                .await
                .unwrap();
            assert_eq!(reopened.note.unwrap().body.as_ref(), body, "{title}");
        }
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn scheduled_brief_pipeline_respects_no_orphan_notes_start_deadline_and_longest_lead() {
    use crate::meeting::{
        ai::{AiServices, ProviderAdapter, ProviderEvent, Request},
        schedule::brief_schedule::{BriefMeeting, BriefScheduler, UPCOMING_BRIEF_SQL},
    };
    use futures::StreamExt as _;

    struct BriefFakeProvider;
    impl ProviderAdapter for BriefFakeProvider {
        fn stream(
            &self,
            _request: Request,
        ) -> futures::future::BoxFuture<
            'static,
            desktop_runtime::Result<
                futures::stream::BoxStream<'static, desktop_runtime::Result<ProviderEvent>>,
            >,
        > {
            let reply = r#"{"opener":"Walk through renewal scope","bullets":["Renewal is in procurement","Confirm pricing tier"]}"#;
            Box::pin(async move {
                Ok(futures::stream::iter(vec![Ok(ProviderEvent::Text(reply.to_owned()))]).boxed())
            })
        }
    }

    block_on(async {
        let (_directory, runtime) = start().await;

        super::automations::starter_command(
            &runtime,
            super::automations::StarterId::PreMeetingBrief,
            super::automations::StarterCommand::SetEnabled(true),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        super::automations::starter_command(
            &runtime,
            super::automations::StarterId::PreMeetingBrief,
            super::automations::StarterCommand::SetBriefLead(30),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();

        let saved_config = execute(
            &runtime,
            "SELECT value_json FROM app_settings WHERE id='automation_pre_meeting_brief_config'",
            vec![],
        )
        .await;
        let parsed: serde_json::Value = serde_json::from_str(
            serde_json::from_str::<String>(saved_config[0]["value_json"].as_str().unwrap())
                .unwrap()
                .as_str(),
        )
        .unwrap();
        assert_eq!(parsed["leadMinutes"], 30);

        // An overlapping workflow with a shorter lead.
        let workflows = json!([{
            "id": "wf-short-brief",
            "name": "Short lead brief",
            "enabled": true,
            "trigger": "before_meeting",
            "steps": [{
                "id": "step-short-brief",
                "type": "pre_meeting_brief",
                "leadMinutes": 15
            }]
        }]);
        execute(
            &runtime,
            "INSERT OR REPLACE INTO app_settings(id, value_json) VALUES ('automation_workflows', ?)",
            vec![json!(json!(workflows.to_string()).to_string())],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO humans(id,name,email) VALUES ('h-ada','Ada Lovelace','ada@acme.example.com')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,started_at,created_at) VALUES ('sess-past','Past Sync','2026-10-01T10:00:00Z','2026-10-01T10:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('doc-past','sess-past','summary','markdown','Renewal is in procurement')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES ('sp-past','sess-past','h-ada','Ada Lovelace','ada@acme.example.com','auto')",
            vec![],
        )
        .await;

        let schedule = super::automation_runner::brief_automation_schedule(&runtime)
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(schedule.max_lead_minutes, Some(30));

        let now = chrono::Utc::now();
        let start_25m = (now + chrono::Duration::minutes(25))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_25m = (now + chrono::Duration::minutes(55))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let started_past =
            (now - chrono::Duration::minutes(5)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_past = (now + chrono::Duration::minutes(25))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

        execute(
            &runtime,
            "INSERT INTO events(id,title,started_at,ended_at,is_all_day,participants_json) VALUES
                ('ev-empty','No Context Sync',?,?,0,?),
                ('ev-context','Acme Renewal',?,?,0,?),
                ('ev-started','Already Started',?,?,0,?)",
            vec![
                json!(start_25m),
                json!(end_25m),
                json!(r#"[{"name":"Nobody Known","email":"nobody@nowhere.example.com"}]"#),
                json!(start_25m),
                json!(end_25m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(started_past),
                json!(end_past),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
            ],
        )
        .await;

        let rows = execute(&runtime, UPCOMING_BRIEF_SQL, vec![]).await;
        let meetings: Vec<BriefMeeting> = rows.iter().map(BriefMeeting::from_row).collect();
        let mut scheduler = BriefScheduler::default();
        scheduler.replace(meetings);
        let due = scheduler.select_due(now.timestamp_millis(), schedule.max_lead_minutes.unwrap());
        let due_ids: Vec<&str> = due.iter().map(|m| m.id.as_ref()).collect();
        assert_eq!(due_ids, ["ev-context", "ev-empty"]);

        let ai = Arc::new(
            AiServices::new(
                runtime.clone(),
                Arc::new(|_| {
                    let adapter: Arc<dyn ProviderAdapter> = Arc::new(BriefFakeProvider);
                    Box::pin(async move { Ok(adapter) })
                }),
                Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
                Arc::new(|_| false),
            )
            .unwrap(),
        );

        // 1. Event with no past notes creates zero orphan notes.
        let empty_outcome = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai.clone(),
            "ev-empty".into(),
            None,
            25,
            due.iter()
                .find(|m| m.id.as_ref() == "ev-empty")
                .and_then(|m| m.start_ms()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            empty_outcome,
            super::automation_runner::PreMeetingBriefRun::DoneNoOp
        );
        let orphan_sessions = execute(
            &runtime,
            "SELECT id FROM sessions WHERE event_id = 'ev-empty'",
            vec![],
        )
        .await;
        assert!(orphan_sessions.is_empty(), "must not create orphan note");

        // 2. Event whose start deadline has already passed is skipped without creating a note.
        let expired_outcome = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai.clone(),
            "ev-started".into(),
            None,
            0,
            Some((now - chrono::Duration::minutes(5)).timestamp_millis()),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            expired_outcome,
            super::automation_runner::PreMeetingBriefRun::DoneNoOp
        );
        let expired_sessions = execute(
            &runtime,
            "SELECT id FROM sessions WHERE event_id = 'ev-started'",
            vec![],
        )
        .await;
        assert!(expired_sessions.is_empty());

        // 3. At 25 minutes the 30-minute starter is due while the 15-minute workflow is not; the
        // session is materialized and the brief persisted.
        let context_meeting = due.iter().find(|m| m.id.as_ref() == "ev-context").unwrap();
        let written = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai,
            context_meeting.id.clone(),
            None,
            25,
            context_meeting.start_ms(),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            written,
            super::automation_runner::PreMeetingBriefRun::Written
        );

        let created = execute(
            &runtime,
            "SELECT s.id, d.body FROM sessions s JOIN session_documents d ON d.session_id = s.id
             WHERE s.event_id = 'ev-context' AND d.kind = 'note'",
            vec![],
        )
        .await;
        assert_eq!(created.len(), 1);
        assert!(
            created[0]["body"]
                .as_str()
                .unwrap()
                .contains("Walk through renewal scope")
        );

        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn scheduled_brief_isolates_shared_provider_event_ids_across_calendars_and_prefers_direct_link() {
    use crate::meeting::ai::{AiServices, ProviderAdapter, ProviderEvent, Request};
    use futures::StreamExt as _;

    struct BriefFakeProvider;
    impl ProviderAdapter for BriefFakeProvider {
        fn stream(
            &self,
            _request: Request,
        ) -> futures::future::BoxFuture<
            'static,
            desktop_runtime::Result<
                futures::stream::BoxStream<'static, desktop_runtime::Result<ProviderEvent>>,
            >,
        > {
            let reply = r#"{"opener":"Prepared calendar-scoped brief","bullets":["Point one"]}"#;
            Box::pin(async move {
                Ok(futures::stream::iter(vec![Ok(ProviderEvent::Text(reply.to_owned()))]).boxed())
            })
        }
    }

    block_on(async {
        let (_directory, runtime) = start().await;
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES
                ('automation_pre_meeting_brief_enabled','true'),
                ('automation_pre_meeting_brief_config',?)",
            vec![json!(json!(r#"{"leadMinutes":30}"#).to_string())],
        )
        .await;

        let now = chrono::Utc::now();
        let start_10m = (now + chrono::Duration::minutes(10))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_10m = (now + chrono::Duration::minutes(40))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let start_ms = Some(
            chrono::DateTime::parse_from_rfc3339(&start_10m)
                .unwrap()
                .timestamp_millis(),
        );

        // Past meeting note with Ada so both upcoming meetings have local brief context.
        execute(
            &runtime,
            "INSERT INTO humans(id,name,email) VALUES ('h-ada','Ada Lovelace','ada@acme.example.com')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,started_at,created_at) VALUES ('sess-past','Past Sync','2026-10-01T10:00:00Z','2026-10-01T10:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('doc-past','sess-past','summary','markdown','Agreed on Q4 roadmap')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES ('sp-past','sess-past','h-ada','Ada Lovelace','ada@acme.example.com','auto')",
            vec![],
        )
        .await;

        // Two distinct calendars whose events share the exact same raw provider event ID.
        execute(
            &runtime,
            "INSERT INTO calendars(id,tracking_id_calendar,name,provider,enabled) VALUES
                ('cal-work','work@example.com','Work','apple',1),
                ('cal-personal','personal@example.com','Personal','apple',1)",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO events(id,tracking_id_event,calendar_id,title,started_at,ended_at,is_all_day,provider,participants_json) VALUES
                ('ev-work','shared-raw-id','cal-work','Work Sync',?,?,0,'apple',?),
                ('ev-personal','shared-raw-id','cal-personal','Personal Sync',?,?,0,'apple',?),
                ('ev-direct','direct-raw-id','cal-work','Direct Priority Sync',?,?,0,'apple',?)",
            vec![
                json!(start_10m),
                json!(end_10m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(start_10m),
                json!(end_10m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(start_10m),
                json!(end_10m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
            ],
        )
        .await;

        // `ev-work` already has a non-empty note; `ev-personal` has no note yet.
        let work_body = r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Work manual agenda"}]}]}"#;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,event_id,external_event_id,external_provider,event_json,created_at) VALUES
                ('sess-work','Work Sync','ev-work','shared-raw-id','apple','{\"calendar_id\":\"cal-work\",\"tracking_id_calendar\":\"work@example.com\"}','2026-11-01T09:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('sess-work','sess-work','note','prosemirror_json',?)",
            vec![json!(work_body)],
        )
        .await;

        // `ev-direct` has BOTH an older calendar-scoped fallback session AND a newer direct-linked
        // empty session. Direct `event_id` link must win over the older fallback.
        let fallback_body = r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Older fallback agenda"}]}]}"#;
        let empty_body = r#"{"type":"doc","content":[{"type":"paragraph"}]}"#;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,event_id,external_event_id,external_provider,event_json,created_at) VALUES
                ('sess-fallback','Direct Priority Sync','','direct-raw-id','apple','{\"calendar_id\":\"cal-work\",\"tracking_id_calendar\":\"work@example.com\"}','2026-11-01T08:00:00Z'),
                ('sess-direct','Direct Priority Sync','ev-direct','direct-raw-id','apple','{\"calendar_id\":\"cal-work\",\"tracking_id_calendar\":\"work@example.com\"}','2026-11-02T08:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES
                ('sess-fallback','sess-fallback','note','prosemirror_json',?),
                ('sess-direct','sess-direct','note','prosemirror_json',?)",
            vec![json!(fallback_body), json!(empty_body)],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES
                ('sp-direct','sess-direct','h-ada','Ada Lovelace','ada@acme.example.com','auto')",
            vec![],
        )
        .await;

        let ai = Arc::new(
            AiServices::new(
                runtime.clone(),
                Arc::new(|_| {
                    let adapter: Arc<dyn ProviderAdapter> = Arc::new(BriefFakeProvider);
                    Box::pin(async move { Ok(adapter) })
                }),
                Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
                Arc::new(|_| false),
            )
            .unwrap(),
        );

        // 1. Personal calendar event with shared raw provider ID creates its own brief note rather
        // than matching `cal-work`'s `sess-work`.
        let personal_outcome = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai.clone(),
            "ev-personal".into(),
            None,
            10,
            start_ms,
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            personal_outcome,
            super::automation_runner::PreMeetingBriefRun::Written
        );
        let personal_sessions = execute(
            &runtime,
            "SELECT s.id, d.body FROM sessions s JOIN session_documents d ON d.session_id = s.id
             WHERE s.event_id = 'ev-personal' AND d.kind = 'note'",
            vec![],
        )
        .await;
        assert_eq!(personal_sessions.len(), 1);
        assert_ne!(personal_sessions[0]["id"], "sess-work");
        assert!(
            personal_sessions[0]["body"]
                .as_str()
                .unwrap()
                .contains("Prepared calendar-scoped brief")
        );
        let work_doc = execute(
            &runtime,
            "SELECT body FROM session_documents WHERE id = 'sess-work'",
            vec![],
        )
        .await;
        assert_eq!(work_doc[0]["body"], work_body);

        // 2. Direct `event_id` link beats an older calendar-scoped fallback session.
        let direct_outcome = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai,
            "ev-direct".into(),
            None,
            10,
            start_ms,
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            direct_outcome,
            super::automation_runner::PreMeetingBriefRun::Written
        );
        let direct_doc = execute(
            &runtime,
            "SELECT body FROM session_documents WHERE id = 'sess-direct'",
            vec![],
        )
        .await;
        assert!(
            direct_doc[0]["body"]
                .as_str()
                .unwrap()
                .contains("Prepared calendar-scoped brief")
        );
        let fallback_doc = execute(
            &runtime,
            "SELECT body FROM session_documents WHERE id = 'sess-fallback'",
            vec![],
        )
        .await;
        assert_eq!(fallback_doc[0]["body"], fallback_body);

        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn multi_step_brief_workflow_uses_max_lead_and_runs_once_per_meeting() {
    use crate::meeting::ai::{AiServices, ProviderAdapter, ProviderEvent, Request};
    use futures::StreamExt as _;

    struct BriefFakeProvider;
    impl ProviderAdapter for BriefFakeProvider {
        fn stream(
            &self,
            _request: Request,
        ) -> futures::future::BoxFuture<
            'static,
            desktop_runtime::Result<
                futures::stream::BoxStream<'static, desktop_runtime::Result<ProviderEvent>>,
            >,
        > {
            let reply =
                r#"{"opener":"Review enterprise pipeline","bullets":["Enterprise deal in Legal"]}"#;
            Box::pin(async move {
                Ok(futures::stream::iter(vec![Ok(ProviderEvent::Text(reply.to_owned()))]).boxed())
            })
        }
    }

    block_on(async {
        let (_directory, runtime) = start().await;
        // One workflow with a 5-minute step followed by a 30-minute step.
        let workflows = json!([{
            "id": "wf-multi-brief",
            "name": "Multi-step Brief",
            "enabled": true,
            "trigger": "before_meeting",
            "steps": [
                {
                    "id": "step-notes",
                    "type": "pre_meeting_brief",
                    "leadMinutes": 5
                },
                {
                    "id": "step-early",
                    "type": "pre_meeting_brief",
                    "leadMinutes": 30
                }
            ]
        }]);
        execute(
            &runtime,
            "INSERT OR REPLACE INTO app_settings(id, value_json) VALUES ('automation_workflows', ?)",
            vec![json!(json!(workflows.to_string()).to_string())],
        )
        .await;

        let schedule = super::automation_runner::brief_automation_schedule(&runtime)
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(schedule.max_lead_minutes, Some(30));

        let now = chrono::Utc::now();
        let start_20m = (now + chrono::Duration::minutes(20))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_20m = (now + chrono::Duration::minutes(50))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let start_ms = Some(
            chrono::DateTime::parse_from_rfc3339(&start_20m)
                .unwrap()
                .timestamp_millis(),
        );
        execute(
            &runtime,
            "INSERT INTO events(id,title,started_at,ended_at,is_all_day,participants_json) VALUES
                ('ev-multi','Acme Enterprise Review',?,?,0,?)",
            vec![
                json!(start_20m),
                json!(end_20m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
            ],
        )
        .await;

        let ai = Arc::new(
            AiServices::new(
                runtime.clone(),
                Arc::new(|_| {
                    let adapter: Arc<dyn ProviderAdapter> = Arc::new(BriefFakeProvider);
                    Box::pin(async move { Ok(adapter) })
                }),
                Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
                Arc::new(|_| false),
            )
            .unwrap(),
        );
        execute(
            &runtime,
            "INSERT INTO humans(id,name,email) VALUES ('h-ada','Ada Lovelace','ada@acme.example.com')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,started_at,created_at) VALUES ('sess-past','Past Sync','2026-10-01T10:00:00Z','2026-10-01T10:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('doc-past','sess-past','summary','markdown','Enterprise deal in Legal')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES ('sp-past','sess-past','h-ada','Ada Lovelace','ada@acme.example.com','auto')",
            vec![],
        )
        .await;

        // At 20 minutes before start (outside step 1's 5m window, inside step 2's 30m window),
        // execution must honor step 2's lead time.
        let written = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai.clone(),
            "ev-multi".into(),
            None,
            20,
            start_ms,
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            written,
            super::automation_runner::PreMeetingBriefRun::Written
        );

        // Workflow-level deduplication records the session once and blocks a second run.
        let stored_rows = execute(
            &runtime,
            "SELECT value_json FROM app_settings WHERE id='automation_workflows'",
            vec![],
        )
        .await;
        let stored: Value = serde_json::from_str(
            serde_json::from_str::<String>(stored_rows[0]["value_json"].as_str().unwrap())
                .unwrap()
                .as_str(),
        )
        .unwrap();
        let processed = stored[0]["processedSessionIds"].as_array().unwrap();
        assert_eq!(processed.len(), 1);

        let rerun = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai,
            "ev-multi".into(),
            None,
            19,
            start_ms,
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            rerun,
            super::automation_runner::PreMeetingBriefRun::DoneNoOp
        );

        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn scheduled_brief_revalidates_current_event_start_before_writing() {
    use crate::meeting::ai::{AiServices, ProviderAdapter, ProviderEvent, Request};
    use futures::StreamExt as _;

    struct ReschedulingProvider {
        runtime: RuntimeHandle,
        reschedule: Option<(&'static str, String)>,
    }
    impl ProviderAdapter for ReschedulingProvider {
        fn stream(
            &self,
            _request: Request,
        ) -> futures::future::BoxFuture<
            'static,
            desktop_runtime::Result<
                futures::stream::BoxStream<'static, desktop_runtime::Result<ProviderEvent>>,
            >,
        > {
            let runtime = self.runtime.clone();
            let reschedule = self.reschedule.clone();
            let reply = r#"{"opener":"Prepared fresh brief","bullets":["Key point"]}"#;
            Box::pin(async move {
                if let Some((event_id, started_at)) = reschedule {
                    execute(
                        &runtime,
                        "UPDATE events SET started_at = ? WHERE id = ?",
                        vec![json!(started_at), json!(event_id)],
                    )
                    .await;
                }
                Ok(futures::stream::iter(vec![Ok(ProviderEvent::Text(reply.to_owned()))]).boxed())
            })
        }
    }

    block_on(async {
        let (_directory, runtime) = start().await;
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES
                ('automation_pre_meeting_brief_enabled','true'),
                ('automation_pre_meeting_brief_config',?)",
            vec![json!(json!(r#"{"leadMinutes":30}"#).to_string())],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO humans(id,name,email) VALUES ('h-ada','Ada Lovelace','ada@acme.example.com')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,started_at,created_at) VALUES ('sess-past','Past Sync','2026-10-01T10:00:00Z','2026-10-01T10:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('doc-past','sess-past','summary','markdown','Agreed on Q4 plan')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES ('sp-past','sess-past','h-ada','Ada Lovelace','ada@acme.example.com','auto')",
            vec![],
        )
        .await;

        let now = chrono::Utc::now();
        let start_15m = (now + chrono::Duration::minutes(15))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_15m = (now + chrono::Duration::minutes(45))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let start_15m_ms = chrono::DateTime::parse_from_rfc3339(&start_15m)
            .unwrap()
            .timestamp_millis();
        let started_past =
            (now - chrono::Duration::minutes(2)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let start_25m = (now + chrono::Duration::minutes(25))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let start_25m_ms = chrono::DateTime::parse_from_rfc3339(&start_25m)
            .unwrap()
            .timestamp_millis();

        execute(
            &runtime,
            "INSERT INTO events(id,title,started_at,ended_at,is_all_day,participants_json) VALUES
                ('ev-moved-past','Moved Earlier',?,?,0,?),
                ('ev-moved-later','Moved Later',?,?,0,?),
                ('ev-linked-moved','Linked Moved Earlier',?,?,0,?),
                ('ev-unchanged','Unchanged Meeting',?,?,0,?)",
            vec![
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
            ],
        )
        .await;

        // Pre-link an empty note for `ev-linked-moved` to exercise the linked-session path.
        let empty_doc = r#"{"type":"doc","content":[{"type":"paragraph"}]}"#;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,event_id) VALUES ('sess-linked-moved','Linked Moved Earlier','ev-linked-moved')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('sess-linked-moved','sess-linked-moved','note','prosemirror_json',?)",
            vec![json!(empty_doc)],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES ('sp-lm','sess-linked-moved','h-ada','Ada Lovelace','ada@acme.example.com','auto')",
            vec![],
        )
        .await;

        let make_ai = |rt: &RuntimeHandle, reschedule: Option<(&'static str, String)>| {
            let provider_rt = rt.clone();
            Arc::new(
                AiServices::new(
                    rt.clone(),
                    Arc::new(move |_| {
                        let adapter: Arc<dyn ProviderAdapter> = Arc::new(ReschedulingProvider {
                            runtime: provider_rt.clone(),
                            reschedule: reschedule.clone(),
                        });
                        Box::pin(async move { Ok(adapter) })
                    }),
                    Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
                    Arc::new(|_| false),
                )
                .unwrap(),
            )
        };

        // 1. Event moved earlier during generation so it has already started -> discarded, no note created.
        let ai_past = make_ai(&runtime, Some(("ev-moved-past", started_past.clone())));
        let moved_past_outcome = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai_past,
            "ev-moved-past".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            moved_past_outcome,
            super::automation_runner::PreMeetingBriefRun::DoneNoOp
        );
        assert!(
            execute(
                &runtime,
                "SELECT id FROM sessions WHERE event_id = 'ev-moved-past'",
                vec![],
            )
            .await
            .is_empty()
        );

        // 2. Event moved later during generation -> stale brief discarded as RetryLater (not
        // permanently skipped), no note created, and running for the updated start time succeeds.
        let ai_later = make_ai(&runtime, Some(("ev-moved-later", start_25m)));
        let moved_later_outcome = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai_later,
            "ev-moved-later".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            moved_later_outcome,
            super::automation_runner::PreMeetingBriefRun::RetryLater
        );
        assert!(
            execute(
                &runtime,
                "SELECT id FROM sessions WHERE event_id = 'ev-moved-later'",
                vec![],
            )
            .await
            .is_empty()
        );

        let ai_noop = make_ai(&runtime, None);
        let rescheduled_run = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai_noop.clone(),
            "ev-moved-later".into(),
            None,
            25,
            Some(start_25m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            rescheduled_run,
            super::automation_runner::PreMeetingBriefRun::Written
        );

        // 3. Linked-session path: event moved earlier during generation -> memo stays empty.
        let ai_linked = make_ai(&runtime, Some(("ev-linked-moved", started_past)));
        let linked_outcome = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai_linked,
            "ev-linked-moved".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            linked_outcome,
            super::automation_runner::PreMeetingBriefRun::DoneNoOp
        );
        let linked_doc = execute(
            &runtime,
            "SELECT body FROM session_documents WHERE id = 'sess-linked-moved'",
            vec![],
        )
        .await;
        assert_eq!(linked_doc[0]["body"], empty_doc);

        // 4. Unchanged future event still accepts the brief.
        let unchanged_outcome = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai_noop,
            "ev-unchanged".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            unchanged_outcome,
            super::automation_runner::PreMeetingBriefRun::Written
        );

        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn unusable_ai_brief_reply_returns_retryable_error_while_missing_sources_skips() {
    use crate::meeting::ai::{AiServices, ProviderAdapter, ProviderEvent, Request};
    use futures::StreamExt as _;

    struct StaticBriefProvider(&'static str);
    impl ProviderAdapter for StaticBriefProvider {
        fn stream(
            &self,
            _request: Request,
        ) -> futures::future::BoxFuture<
            'static,
            desktop_runtime::Result<
                futures::stream::BoxStream<'static, desktop_runtime::Result<ProviderEvent>>,
            >,
        > {
            let reply = self.0.to_owned();
            Box::pin(async move {
                Ok(futures::stream::iter(vec![Ok(ProviderEvent::Text(reply))]).boxed())
            })
        }
    }

    block_on(async {
        let (_directory, runtime) = start().await;
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES
                ('automation_pre_meeting_brief_enabled','true'),
                ('automation_pre_meeting_brief_config',?)",
            vec![json!(json!(r#"{"leadMinutes":30}"#).to_string())],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO humans(id,name,email) VALUES ('h-ada','Ada Lovelace','ada@acme.example.com')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,started_at,created_at) VALUES ('sess-past','Past Sync','2026-10-01T10:00:00Z','2026-10-01T10:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('doc-past','sess-past','summary','markdown','Agreed on Q4 plan')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES ('sp-past','sess-past','h-ada','Ada Lovelace','ada@acme.example.com','auto')",
            vec![],
        )
        .await;

        let now = chrono::Utc::now();
        let start_15m = (now + chrono::Duration::minutes(15))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_15m = (now + chrono::Duration::minutes(45))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let start_15m_ms = chrono::DateTime::parse_from_rfc3339(&start_15m)
            .unwrap()
            .timestamp_millis();

        execute(
            &runtime,
            "INSERT INTO events(id,title,started_at,ended_at,is_all_day,participants_json) VALUES
                ('ev-bad-ai','Has Context',?,?,0,?),
                ('ev-linked-bad-ai','Linked Has Context',?,?,0,?),
                ('ev-no-context','No Context',?,?,0,?)",
            vec![
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Nobody Known","email":"nobody@nowhere.example.com"}]"#),
            ],
        )
        .await;
        let empty_doc = r#"{"type":"doc","content":[{"type":"paragraph"}]}"#;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,event_id) VALUES ('sess-linked-bad','Linked Has Context','ev-linked-bad-ai')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('sess-linked-bad','sess-linked-bad','note','prosemirror_json',?)",
            vec![json!(empty_doc)],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES ('sp-lb','sess-linked-bad','h-ada','Ada Lovelace','ada@acme.example.com','auto')",
            vec![],
        )
        .await;

        let bad_ai = Arc::new(
            AiServices::new(
                runtime.clone(),
                Arc::new(|_| {
                    let adapter: Arc<dyn ProviderAdapter> =
                        Arc::new(StaticBriefProvider("Unable to generate a brief."));
                    Box::pin(async move { Ok(adapter) })
                }),
                Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
                Arc::new(|_| false),
            )
            .unwrap(),
        );
        let good_ai = Arc::new(
            AiServices::new(
                runtime.clone(),
                Arc::new(|_| {
                    let adapter: Arc<dyn ProviderAdapter> = Arc::new(StaticBriefProvider(
                        r#"{"opener":"Recovered brief","bullets":["Point one"]}"#,
                    ));
                    Box::pin(async move { Ok(adapter) })
                }),
                Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
                Arc::new(|_| false),
            )
            .unwrap(),
        );

        // 1. Event path: unusable AI reply returns Err (retryable) without creating a note.
        assert!(
            super::automation_runner::run_pre_meeting_briefs_for_event(
                &runtime,
                bad_ai.clone(),
                "ev-bad-ai".into(),
                None,
                15,
                Some(start_15m_ms),
                CancellationToken::new(),
            )
            .unwrap()
            .receive()
            .await
            .is_err()
        );
        assert!(
            execute(
                &runtime,
                "SELECT id FROM sessions WHERE event_id = 'ev-bad-ai'",
                vec![],
            )
            .await
            .is_empty()
        );

        // 2. Linked-session path: unusable AI reply returns Err without marking processed, so a
        // subsequent retry with a good AI reply succeeds.
        assert!(
            super::automation_runner::run_pre_meeting_briefs_for_event(
                &runtime,
                bad_ai.clone(),
                "ev-linked-bad-ai".into(),
                None,
                15,
                Some(start_15m_ms),
                CancellationToken::new(),
            )
            .unwrap()
            .receive()
            .await
            .is_err()
        );
        let recovered = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            good_ai,
            "ev-linked-bad-ai".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            recovered,
            super::automation_runner::PreMeetingBriefRun::Written
        );

        // 3. Missing sources still returns DoneNoOp (SkippedNoContext), not an error.
        let skipped = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            bad_ai,
            "ev-no-context".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            skipped,
            super::automation_runner::PreMeetingBriefRun::DoneNoOp
        );

        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn canceled_or_declined_event_during_brief_generation_leaves_zero_orphan_sessions_or_notes() {
    use crate::meeting::ai::{AiServices, ProviderAdapter, ProviderEvent, Request};
    use futures::StreamExt as _;

    struct MutatingEventProvider {
        runtime: RuntimeHandle,
        sql: Option<(String, Vec<Value>)>,
    }
    impl ProviderAdapter for MutatingEventProvider {
        fn stream(
            &self,
            _request: Request,
        ) -> futures::future::BoxFuture<
            'static,
            desktop_runtime::Result<
                futures::stream::BoxStream<'static, desktop_runtime::Result<ProviderEvent>>,
            >,
        > {
            let runtime = self.runtime.clone();
            let sql = self.sql.clone();
            let reply = r#"{"opener":"Atomic brief","bullets":["Point one"]}"#;
            Box::pin(async move {
                if let Some((query, params)) = sql {
                    execute(&runtime, &query, params).await;
                }
                Ok(futures::stream::iter(vec![Ok(ProviderEvent::Text(reply.to_owned()))]).boxed())
            })
        }
    }

    block_on(async {
        let (_directory, runtime) = start().await;
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES
                ('automation_pre_meeting_brief_enabled','true'),
                ('automation_pre_meeting_brief_config',?)",
            vec![json!(json!(r#"{"leadMinutes":30}"#).to_string())],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO humans(id,name,email) VALUES ('h-ada','Ada Lovelace','ada@acme.example.com')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,started_at,created_at) VALUES ('sess-past','Past Sync','2026-10-01T10:00:00Z','2026-10-01T10:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('doc-past','sess-past','summary','markdown','Agreed on Q4 plan')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES ('sp-past','sess-past','h-ada','Ada Lovelace','ada@acme.example.com','auto')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO folders(id,path) VALUES ('f-sales','Sales')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES (?,?)",
            vec![
                json!(super::calendar_rules::RULES_ID),
                json!(json!([{"series_id": "series-sales", "folder_path": "Sales"}]).to_string()),
            ],
        )
        .await;

        let now = chrono::Utc::now();
        let start_15m = (now + chrono::Duration::minutes(15))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_15m = (now + chrono::Duration::minutes(45))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let start_40m = (now + chrono::Duration::minutes(40))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let start_15m_ms = chrono::DateTime::parse_from_rfc3339(&start_15m)
            .unwrap()
            .timestamp_millis();

        execute(
            &runtime,
            "INSERT INTO events(id,title,started_at,ended_at,is_all_day,recurrence_series_id,participants_json) VALUES
                ('ev-canceled','Canceled Sync',?,?,0,'',?),
                ('ev-declined','Declined Sync',?,?,0,'',?),
                ('ev-rescheduled','Moved Sync',?,?,0,'',?),
                ('ev-atomic-ok','Sales Weekly',?,?,0,'series-sales',?)",
            vec![
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada Lovelace","email":"ada@acme.example.com"}]"#),
            ],
        )
        .await;

        let make_ai = |rt: &RuntimeHandle, sql: Option<(String, Vec<Value>)>| {
            let provider_rt = rt.clone();
            Arc::new(
                AiServices::new(
                    rt.clone(),
                    Arc::new(move |_| {
                        let adapter: Arc<dyn ProviderAdapter> = Arc::new(MutatingEventProvider {
                            runtime: provider_rt.clone(),
                            sql: sql.clone(),
                        });
                        Box::pin(async move { Ok(adapter) })
                    }),
                    Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
                    Arc::new(|_| false),
                )
                .unwrap(),
            )
        };

        // 1. Event soft-deleted during generation commits ZERO sessions or documents.
        let ai_canceled = make_ai(
            &runtime,
            Some((
                "UPDATE events SET deleted_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = 'ev-canceled'".into(),
                vec![],
            )),
        );
        let canceled = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai_canceled,
            "ev-canceled".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            canceled,
            super::automation_runner::PreMeetingBriefRun::DoneNoOp
        );
        assert_eq!(
            execute(
                &runtime,
                "SELECT id FROM sessions WHERE id <> 'sess-past'",
                vec![]
            )
            .await
            .len(),
            0
        );
        assert_eq!(
            execute(
                &runtime,
                "SELECT id FROM session_documents WHERE id <> 'doc-past'",
                vec![],
            )
            .await
            .len(),
            0
        );

        // 2. Event marked declined during generation commits ZERO sessions or documents.
        let ai_declined = make_ai(
            &runtime,
            Some((
                "UPDATE events SET attendance_json = ? WHERE id = 'ev-declined'".into(),
                vec![json!(json!({"self_status": "declined"}).to_string())],
            )),
        );
        let declined = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai_declined,
            "ev-declined".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            declined,
            super::automation_runner::PreMeetingBriefRun::DoneNoOp
        );
        assert_eq!(
            execute(
                &runtime,
                "SELECT id FROM sessions WHERE id <> 'sess-past'",
                vec![]
            )
            .await
            .len(),
            0
        );

        // 3. Event rescheduled during generation returns RetryLater and commits ZERO sessions or documents.
        let ai_rescheduled = make_ai(
            &runtime,
            Some((
                "UPDATE events SET started_at = ? WHERE id = 'ev-rescheduled'".into(),
                vec![json!(start_40m)],
            )),
        );
        let rescheduled = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai_rescheduled,
            "ev-rescheduled".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            rescheduled,
            super::automation_runner::PreMeetingBriefRun::RetryLater
        );
        assert_eq!(
            execute(
                &runtime,
                "SELECT id FROM sessions WHERE id <> 'sess-past'",
                vec![]
            )
            .await
            .len(),
            0
        );

        // 4. Valid event atomically creates the session with brief body, series folder, and participants.
        let ai_ok = make_ai(&runtime, None);
        let written = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai_ok,
            "ev-atomic-ok".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            written,
            super::automation_runner::PreMeetingBriefRun::Written
        );
        let created = execute(
            &runtime,
            "SELECT s.id, s.folder_path, d.body
             FROM sessions s JOIN session_documents d ON d.session_id = s.id
             WHERE s.event_id = 'ev-atomic-ok' AND d.kind = 'note'",
            vec![],
        )
        .await;
        assert_eq!(created.len(), 1);
        assert_eq!(created[0]["folder_path"], "Sales");
        assert!(
            created[0]["body"]
                .as_str()
                .unwrap()
                .contains("Atomic brief")
        );
        let participants = execute(
            &runtime,
            "SELECT email FROM session_participants WHERE session_id = ?",
            vec![created[0]["id"].clone()],
        )
        .await;
        assert_eq!(participants.len(), 1);
        assert_eq!(participants[0]["email"], "ada@acme.example.com");

        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn recreated_calendar_event_uses_current_attendees_and_keeps_the_resolved_note() {
    use futures::StreamExt;
    use std::sync::{Arc, Mutex};

    use crate::meeting::ai::{AiServices, Part, ProviderAdapter, ProviderEvent, Request};

    struct PromptCapturingAi {
        prompts: Arc<Mutex<Vec<String>>>,
    }
    impl ProviderAdapter for PromptCapturingAi {
        fn stream(
            &self,
            request: Request,
        ) -> futures::future::BoxFuture<
            'static,
            desktop_runtime::Result<
                futures::stream::BoxStream<'static, desktop_runtime::Result<ProviderEvent>>,
            >,
        > {
            let combined = request
                .messages
                .into_iter()
                .flat_map(|message| message.parts)
                .filter_map(|part| match part {
                    Part::Text { text } => Some(text),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            self.prompts.lock().unwrap().push(combined);
            let reply =
                r#"{"opener":"Prepared brief for Grace","bullets":["Enterprise expansion"]}"#;
            Box::pin(async move {
                Ok(futures::stream::iter(vec![Ok(ProviderEvent::Text(reply.to_owned()))]).boxed())
            })
        }
    }

    block_on(async {
        let (_directory, runtime) = start().await;
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES
                ('automation_pre_meeting_brief_enabled','true'),
                ('automation_pre_meeting_brief_config',?)",
            vec![json!(json!(r#"{"leadMinutes":30}"#).to_string())],
        )
        .await;

        let now = chrono::Utc::now();
        let start_15m = (now + chrono::Duration::minutes(15))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_15m = (now + chrono::Duration::minutes(45))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let start_15m_ms = chrono::DateTime::parse_from_rfc3339(&start_15m)
            .unwrap()
            .timestamp_millis();

        // The calendar was read again: the old local calendar and event are soft-deleted, and a new
        // local calendar and event carry the same stable calendar and event IDs with a new attendee.
        execute(
            &runtime,
            "INSERT INTO calendars(id,tracking_id_calendar,name,provider,enabled,deleted_at) VALUES
                ('cal-old','primary@acme.example.com','Work','apple',1,'2026-12-01T00:00:00Z'),
                ('cal-new','primary@acme.example.com','Work','apple',1,NULL)",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO events(id,calendar_id,tracking_id_event,provider,title,started_at,ended_at,is_all_day,participants_json,deleted_at) VALUES
                ('ev-old','cal-old','g-evt-123','apple','Account Review',?,?,0,?,'2026-12-01T00:00:00Z'),
                ('ev-recreated','cal-new','g-evt-123','apple','Account Review (Updated)',?,?,0,?,NULL)",
            vec![
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Stale Attendee","email":"stale@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Grace Hopper","email":"grace@acme.example.com"}]"#),
            ],
        )
        .await;
        let stale_event_json = json!({
            "tracking_id": "g-evt-123",
            "calendar_id": "cal-old",
            "tracking_id_calendar": "primary@acme.example.com",
            "title": "Account Review",
            "started_at": start_15m,
            "ended_at": end_15m,
            "is_all_day": false,
        })
        .to_string();
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,started_at,ended_at,event_id,external_event_id,external_provider,event_json) VALUES
                ('sess-reconnect','Account Review',?,?,'ev-old','g-evt-123','apple',?)",
            vec![json!(start_15m), json!(end_15m), json!(stale_event_json)],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO humans(id,name,email) VALUES ('h-stale','Stale Attendee','stale@acme.example.com')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES
                ('sp-stale','sess-reconnect','h-stale','Stale Attendee','stale@acme.example.com','auto')",
            vec![],
        )
        .await;

        // An earlier note with the same person on the resolved note gives the brief its source.
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,started_at,created_at) VALUES ('sess-past','Past Sync','2026-10-01T10:00:00Z','2026-10-01T10:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES ('doc-past','sess-past','summary','markdown','Compiler Expansion is at proposal')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO session_participants(id,session_id,human_id,display_name,email,source) VALUES
                ('sp-past','sess-past','h-stale','Stale Attendee','stale@acme.example.com','auto')",
            vec![],
        )
        .await;

        let prompts = Arc::new(Mutex::new(Vec::new()));
        let prompts_hook = prompts.clone();
        let ai = Arc::new(
            AiServices::new(
                runtime.clone(),
                Arc::new(move |_| {
                    let adapter: Arc<dyn ProviderAdapter> = Arc::new(PromptCapturingAi {
                        prompts: prompts_hook.clone(),
                    });
                    Box::pin(async move { Ok(adapter) })
                }),
                Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
                Arc::new(|_| false),
            )
            .unwrap(),
        );

        let outcome = super::automation_runner::run_pre_meeting_briefs_for_event(
            &runtime,
            ai,
            "ev-recreated".into(),
            None,
            15,
            Some(start_15m_ms),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            outcome,
            super::automation_runner::PreMeetingBriefRun::Written
        );

        let captured = prompts.lock().unwrap().clone();
        assert_eq!(captured.len(), 1);
        assert!(
            captured[0].contains("Grace Hopper"),
            "prompt should name the recreated event's attendee: {}",
            captured[0]
        );
        assert!(
            !captured[0].contains("stale@acme.example.com"),
            "prompt should not use stale attendee from deleted event: {}",
            captured[0]
        );

        // Brief must be persisted into the existing resolved session without creating an orphan.
        let sessions = execute(
            &runtime,
            "SELECT id FROM sessions WHERE id <> 'sess-past'",
            vec![],
        )
        .await;
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], "sess-reconnect");
        let docs = execute(
            &runtime,
            "SELECT body FROM session_documents WHERE session_id = 'sess-reconnect' AND kind = 'note'",
            vec![],
        )
        .await;
        assert_eq!(docs.len(), 1);
        assert!(
            docs[0]["body"]
                .as_str()
                .unwrap()
                .contains("Prepared brief for Grace")
        );

        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn cancelled_brief_commit_or_save_while_queued_writes_zero_sessions_or_notes() {
    block_on(async {
        let (_directory, runtime) = start().await;
        let now = chrono::Utc::now();
        let start_15m = (now + chrono::Duration::minutes(15))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_15m = (now + chrono::Duration::minutes(45))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let start_15m_ms = chrono::DateTime::parse_from_rfc3339(&start_15m)
            .unwrap()
            .timestamp_millis();

        execute(
            &runtime,
            "INSERT INTO events(id,title,started_at,ended_at,is_all_day,participants_json) VALUES
                ('ev-cancel-queued','Queued Cancel',?,?,0,?),
                ('ev-cancel-pretx','PreTx Cancel',?,?,0,?),
                ('ev-cancel-existing','Existing Cancel',?,?,0,?)",
            vec![
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada","email":"ada@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada","email":"ada@acme.example.com"}]"#),
                json!(start_15m),
                json!(end_15m),
                json!(r#"[{"name":"Ada","email":"ada@acme.example.com"}]"#),
            ],
        )
        .await;

        let brief_body = r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Cancelled brief"}]}]}"#;

        // 1. Cancel `commit_scheduled_brief_for_event` while queued behind an active DB job.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let blocker = runtime
            .submit(move |_| async move {
                let _ = entered_tx.send(());
                let _ = release_rx.await;
                Ok(())
            })
            .unwrap();
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let cancel_queued = CancellationToken::new();
        let queued_commit = super::calendar::commit_scheduled_brief_for_event(
            &runtime,
            "ev-cancel-queued".into(),
            None,
            Some(start_15m_ms),
            brief_body.to_owned(),
            cancel_queued.clone(),
        )
        .unwrap();
        cancel_queued.cancel();
        release_tx.send(()).unwrap();
        blocker.receive().await.unwrap();
        assert!(matches!(
            queued_commit.receive().await,
            Err(ServiceError::Cancelled)
        ));
        assert!(
            execute(&runtime, "SELECT id FROM sessions", vec![])
                .await
                .is_empty()
        );
        assert!(
            execute(&runtime, "SELECT id FROM session_documents", vec![])
                .await
                .is_empty()
        );

        // 2. Cancel `commit_scheduled_brief_for_event` after event/folder reads, right before the write transaction.
        let (paused_rx, resume_tx, _guard) =
            super::calendar::pause_before_brief_commit_for_test("ev-cancel-pretx".into());
        let cancel_pretx = CancellationToken::new();
        let pretx_commit = super::calendar::commit_scheduled_brief_for_event(
            &runtime,
            "ev-cancel-pretx".into(),
            None,
            Some(start_15m_ms),
            brief_body.to_owned(),
            cancel_pretx.clone(),
        )
        .unwrap();
        paused_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        cancel_pretx.cancel();
        resume_tx.send(()).unwrap();
        assert!(matches!(
            pretx_commit.receive().await,
            Err(ServiceError::Cancelled)
        ));
        assert!(
            execute(&runtime, "SELECT id FROM sessions", vec![])
                .await
                .is_empty()
        );

        // 3. Cancel `save_brief_if_empty` while queued behind an active DB job on an existing empty note.
        let existing = super::calendar::open_event(&runtime, "ev-cancel-existing".into(), None)
            .unwrap()
            .receive()
            .await
            .unwrap();
        let open = runtime
            .open_session(existing.clone(), CancellationToken::new())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let base = open.note.unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let blocker = runtime
            .submit(move |_| async move {
                let _ = entered_tx.send(());
                let _ = release_rx.await;
                Ok(())
            })
            .unwrap();
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let cancel_save = CancellationToken::new();
        let save_handle = {
            let runtime = runtime.clone();
            let session = existing.clone();
            let cancel = cancel_save.clone();
            let body = brief_body.to_owned();
            std::thread::spawn(move || {
                block_on(super::open_note::brief::save_brief_if_empty(
                    &runtime,
                    session,
                    Some("ev-cancel-existing"),
                    base,
                    body,
                    Some(start_15m_ms),
                    &cancel,
                ))
            })
        };
        // Give the spawned thread a moment to submit onto the blocked DB queue before cancelling.
        std::thread::sleep(Duration::from_millis(50));
        cancel_save.cancel();
        release_tx.send(()).unwrap();
        blocker.receive().await.unwrap();
        assert!(matches!(
            save_handle.join().unwrap(),
            Err(ServiceError::Cancelled)
        ));
        let docs = execute(
            &runtime,
            "SELECT body FROM session_documents WHERE session_id = ? AND kind = 'note'",
            vec![json!(existing.0)],
        )
        .await;
        assert_eq!(docs.len(), 1);
        assert!(super::open_note::brief::is_empty_memo_body(
            docs[0]["body"].as_str().unwrap(),
            "prosemirror_json",
        ));

        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn scheduled_brief_sql_deadline_guard_aborts_write_after_meeting_start() {
    block_on(async {
        let (_directory, runtime) = start().await;
        let now = chrono::Utc::now();
        let future_start = (now + chrono::Duration::minutes(15))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let future_end = (now + chrono::Duration::minutes(45))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let future_start_ms = chrono::DateTime::parse_from_rfc3339(&future_start)
            .unwrap()
            .timestamp_millis();

        execute(
            &runtime,
            "INSERT INTO events(id,title,started_at,ended_at,is_all_day,participants_json) VALUES
                ('ev-deadline-new','Deadline New',?,?,0,?),
                ('ev-deadline-existing','Deadline Existing',?,?,0,?),
                ('ev-deadline-future','Deadline Future',?,?,0,?)",
            vec![
                json!(future_start),
                json!(future_end),
                json!(r#"[{"name":"Ada","email":"ada@acme.example.com"}]"#),
                json!(future_start),
                json!(future_end),
                json!(r#"[{"name":"Ada","email":"ada@acme.example.com"}]"#),
                json!(future_start),
                json!(future_end),
                json!(r#"[{"name":"Ada","email":"ada@acme.example.com"}]"#),
            ],
        )
        .await;

        let brief_body = r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Timely brief"}]}]}"#;

        // 1. New-session path: set a 1.5s deadline right before commit, pause AFTER pre-transaction
        // checks pass, let real wall clock pass `started_at`, then resume — SQLite's live clock
        // guard must reject the write atomically.
        let soon_start = (chrono::Utc::now() + chrono::Duration::milliseconds(1500))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let soon_start_ms = chrono::DateTime::parse_from_rfc3339(&soon_start)
            .unwrap()
            .timestamp_millis();
        execute(
            &runtime,
            "UPDATE events SET started_at = ? WHERE id = 'ev-deadline-new'",
            vec![json!(soon_start)],
        )
        .await;
        let (paused_rx, resume_tx, _commit_guard) =
            super::calendar::pause_before_brief_commit_for_test("ev-deadline-new".into());
        let commit = super::calendar::commit_scheduled_brief_for_event(
            &runtime,
            "ev-deadline-new".into(),
            None,
            Some(soon_start_ms),
            brief_body.to_owned(),
            CancellationToken::new(),
        )
        .unwrap();
        paused_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        while chrono::Utc::now().timestamp_millis() <= soon_start_ms + 30 {
            std::thread::sleep(Duration::from_millis(10));
        }
        resume_tx.send(()).unwrap();
        assert_eq!(
            commit.receive().await.unwrap(),
            super::calendar::AtomicBriefCommit::SkippedExpired
        );
        assert!(
            execute(
                &runtime,
                "SELECT id FROM sessions WHERE event_id = 'ev-deadline-new'",
                vec![]
            )
            .await
            .is_empty()
        );

        // 2. Existing-session path (`save_brief_if_empty`): open the session first, then set a
        // fresh 1.5s deadline immediately before `save_brief_if_empty`, pause right before the
        // guarded SQL write, let wall clock pass, then resume.
        let existing = super::calendar::open_event(&runtime, "ev-deadline-existing".into(), None)
            .unwrap()
            .receive()
            .await
            .unwrap();
        let open = runtime
            .open_session(existing.clone(), CancellationToken::new())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let base = open.note.unwrap();

        let existing_soon = (chrono::Utc::now() + chrono::Duration::milliseconds(1500))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let existing_soon_ms = chrono::DateTime::parse_from_rfc3339(&existing_soon)
            .unwrap()
            .timestamp_millis();
        execute(
            &runtime,
            "UPDATE events SET started_at = ? WHERE id = 'ev-deadline-existing'",
            vec![json!(existing_soon)],
        )
        .await;

        let (save_paused_rx, save_resume_tx, _save_guard) =
            super::open_note::brief::pause_before_brief_save_for_test(existing.clone());
        let save_handle = {
            let runtime = runtime.clone();
            let session = existing.clone();
            let body = brief_body.to_owned();
            std::thread::spawn(move || {
                block_on(super::open_note::brief::save_brief_if_empty(
                    &runtime,
                    session,
                    Some("ev-deadline-existing"),
                    base,
                    body,
                    Some(existing_soon_ms),
                    &CancellationToken::new(),
                ))
            })
        };
        save_paused_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        while chrono::Utc::now().timestamp_millis() <= existing_soon_ms + 30 {
            std::thread::sleep(Duration::from_millis(10));
        }
        save_resume_tx.send(()).unwrap();
        assert_eq!(
            save_handle.join().unwrap().unwrap(),
            super::open_note::brief::BriefOutcome::SkippedExpired
        );
        let docs = execute(
            &runtime,
            "SELECT body FROM session_documents WHERE session_id = ? AND kind = 'note'",
            vec![json!(existing.0)],
        )
        .await;
        assert_eq!(docs.len(), 1);
        assert!(super::open_note::brief::is_empty_memo_body(
            docs[0]["body"].as_str().unwrap(),
            "prosemirror_json",
        ));

        // 3. Unchanged future event still commits cleanly.
        let committed = super::calendar::commit_scheduled_brief_for_event(
            &runtime,
            "ev-deadline-future".into(),
            None,
            Some(future_start_ms),
            brief_body.to_owned(),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        let super::calendar::AtomicBriefCommit::Written(created_session) = committed else {
            panic!("expected Written for future event, got {committed:?}");
        };
        let future_docs = execute(
            &runtime,
            "SELECT body FROM session_documents WHERE session_id = ? AND kind = 'note'",
            vec![json!(created_session.0)],
        )
        .await;
        assert_eq!(future_docs.len(), 1);
        assert!(
            future_docs[0]["body"]
                .as_str()
                .unwrap()
                .contains("Timely brief")
        );

        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn selecting_a_template_for_a_note_keeps_its_memo() {
    block_on(async {
        let (_directory, runtime) = start().await;
        let template = templates::create(&runtime)
            .unwrap()
            .receive()
            .await
            .unwrap();
        execute(
            &runtime,
            "INSERT INTO sessions(id,title) VALUES ('imported','Imported')",
            vec![],
        )
        .await;
        execute(&runtime,"INSERT INTO session_documents(id,session_id,body) VALUES ('imported-document','imported','original')",vec![]).await;
        super::notes::select_template(
            &runtime,
            desktop_runtime::SessionId("imported".into()),
            template.clone(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        let memo = execute(
            &runtime,
            "SELECT template_id,body FROM session_documents WHERE id='imported-document'",
            vec![],
        )
        .await;
        assert_eq!(memo[0]["template_id"], template.as_ref());
        assert_eq!(memo[0]["body"], "original");
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn folders_and_note_commands_move_nested_paths_and_soft_delete_related_rows() {
    block_on(async {
        let (directory, runtime) = start().await;
        folders::create(&runtime, "Clients/日本".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        execute(&runtime,"INSERT INTO sessions(id,title,folder_path) VALUES ('one','One','Clients/日本'),('two','Two','Clients/日本/sub')",vec![]).await;
        execute(
            &runtime,
            "INSERT INTO folders(id,path) VALUES ('nested','Clients/日本/sub')",
            vec![],
        )
        .await;
        folders::rename(&runtime, "Clients/日本".into(), "Projects/日本".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let rows = execute(
            &runtime,
            "SELECT folder_path FROM sessions ORDER BY id",
            vec![],
        )
        .await;
        assert_eq!(rows[0]["folder_path"], "Projects/日本");
        assert_eq!(rows[1]["folder_path"], "Projects/日本/sub");
        assert!(
            directory
                .path()
                .join("vault/sessions/Projects/日本")
                .exists()
        );
        notes::dispatch(
            &runtime,
            NoteCommand::Move {
                ids: vec![SessionId("one".into())].into(),
                folder: "".into(),
            },
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert_eq!(
            execute(
                &runtime,
                "SELECT folder_path FROM sessions WHERE id='one'",
                vec![]
            )
            .await[0]["folder_path"],
            ""
        );
        execute(&runtime,"INSERT INTO session_documents(id,session_id,body) VALUES ('two','two','{\"type\":\"doc\",\"content\":[]}')",vec![]).await;
        undo_delete::soft_delete(
            &runtime,
            SessionId("two".into()),
            "2026-11-17T00:00:00.000Z".into(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        assert!(
            !execute(
                &runtime,
                "SELECT deleted_at FROM session_documents WHERE id='two'",
                vec![]
            )
            .await[0]["deleted_at"]
                .is_null()
        );
        folders::delete(&runtime, "Projects/日本".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert!(
            execute(
                &runtime,
                "SELECT id FROM folders WHERE path LIKE 'Projects/日本%' AND deleted_at IS NULL",
                vec![]
            )
            .await
            .is_empty()
        );
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn undoing_a_delete_restores_only_its_tombstoned_rows_and_keeps_the_event_hidden() {
    block_on(async {
        let (_directory, runtime) = start().await;
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,event_json) VALUES ('note','Standup','{\"tracking_id\":\"evt-1\"}')",
            vec![],
        )
        .await;
        execute(&runtime, "INSERT INTO session_documents(id,session_id,body,deleted_at) VALUES ('live','note','{}',NULL),('earlier','note','{}','2020-01-01T00:00:00.000Z')", vec![]).await;
        let id = || SessionId("note".into());
        let tombstone: Arc<str> = "2026-11-17T00:00:00.000Z".into();
        let delete = || undo_delete::soft_delete(&runtime, id(), tombstone.clone());
        assert_eq!(
            delete().unwrap().receive().await.unwrap().as_deref(),
            Some("Standup")
        );
        assert_eq!(delete().unwrap().receive().await.unwrap(), None);
        let ignored = execute(
            &runtime,
            "SELECT value_json FROM app_settings WHERE id='ignored_events'",
            vec![],
        )
        .await;
        assert!(ignored[0]["value_json"].as_str().unwrap().contains("evt-1"));
        assert!(
            undo_delete::restore(&runtime, id(), "2026-11-16T00:00:00.000Z".into())
                .unwrap()
                .receive()
                .await
                .is_err()
        );
        undo_delete::restore(&runtime, id(), tombstone.clone())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let rows = execute(
            &runtime,
            "SELECT id, deleted_at FROM session_documents ORDER BY id",
            vec![],
        )
        .await;
        assert_eq!(rows[0]["deleted_at"], "2020-01-01T00:00:00.000Z");
        assert!(rows[1]["deleted_at"].is_null());
        assert_eq!(
            execute(&runtime, "SELECT deleted_at FROM sessions", vec![]).await[0]["deleted_at"],
            Value::Null
        );
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn folder_route_creates_renames_updates_and_deletes_paths_with_their_series_rules() {
    block_on(async {
        let (directory, runtime) = start().await;
        for _ in 0..2 {
            let path = folders::create(&runtime, " Clients ".into())
                .unwrap()
                .receive()
                .await
                .unwrap();
            assert_eq!(path.as_ref(), "Clients");
        }
        assert!(directory.path().join("vault/sessions/Clients").exists());
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,folder_path) VALUES ('note','Kept','Clients/Sub')",
            vec![],
        )
        .await;
        let rows = execute(&runtime, folders::LIBRARY_SQL, vec![]).await;
        assert_eq!(
            folders::decode_library(&rows).paths.as_slice(),
            [Arc::<str>::from("Clients"), Arc::from("Clients/Sub")]
        );
        // Recurring meetings filed into a renamed folder (or below it) follow it; deleting the
        // folder drops their rules so a new folder of the old name does not inherit them.
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES ('auto_add_series_folders',?)",
            vec![json!(
                json!([
                    {"series_id": "sub", "folder_path": "Clients/Sub"},
                    {"series_id": "deep", "folder_path": "Clients/Sub/Deep"},
                    {"series_id": "sibling", "folder_path": "Clients/Subway"},
                    {"series_id": "other", "folder_path": "Other"},
                ])
                .to_string()
            )],
        )
        .await;
        let series_rules = || async {
            let rows = execute(&runtime, super::calendar_rules::QUERY, vec![]).await;
            let mut rules = super::calendar_rules::SeriesRules::from_rows(&rows)
                .folders
                .into_iter()
                .map(|(series, folder)| (series.to_string(), folder.to_string()))
                .collect::<Vec<_>>();
            rules.sort();
            rules
        };
        // A path only notes reference gains catalog rows when renamed.
        let renamed = folders::rename(&runtime, "Clients/Sub".into(), "Clients/Renamed".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(renamed.as_ref(), "Clients/Renamed");
        assert_eq!(
            execute(
                &runtime,
                "SELECT folder_path FROM sessions WHERE id='note'",
                vec![]
            )
            .await[0]["folder_path"],
            "Clients/Renamed"
        );
        let pair = |series: &str, folder: &str| (series.to_owned(), folder.to_owned());
        assert_eq!(
            series_rules().await,
            [
                pair("deep", "Clients/Renamed/Deep"),
                pair("other", "Other"),
                pair("sibling", "Clients/Subway"),
                pair("sub", "Clients/Renamed"),
            ]
        );
        folders::create(&runtime, "Other".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert!(
            folders::rename(&runtime, "Other".into(), "Clients".into())
                .unwrap()
                .receive()
                .await
                .is_err()
        );
        let icon = super::resource_list::Glyph::Emoji("📁".into());
        for update in [
            folders::Update::Instructions("Weekly client calls".into()),
            folders::Update::Icon(icon.clone()),
        ] {
            folders::update(&runtime, "Clients".into(), update)
                .unwrap()
                .receive()
                .await
                .unwrap();
        }
        let row = &execute(
            &runtime,
            "SELECT instructions,icon_json FROM folders WHERE path='Clients' AND deleted_at IS NULL",
            vec![],
        )
        .await[0];
        assert_eq!(row["instructions"], "Weekly client calls");
        assert_eq!(
            super::resource_list::Glyph::folder(row["icon_json"].as_str().unwrap()),
            icon
        );
        folders::delete(&runtime, "Clients".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert!(
            execute(
                &runtime,
                "SELECT id FROM folders WHERE path LIKE 'Clients%' AND deleted_at IS NULL",
                vec![]
            )
            .await
            .is_empty()
        );
        let note = &execute(
            &runtime,
            "SELECT folder_path,deleted_at FROM sessions WHERE id='note'",
            vec![],
        )
        .await[0];
        assert_eq!(note["folder_path"], "");
        assert!(note["deleted_at"].is_null());
        assert_eq!(series_rules().await, [pair("other", "Other")]);
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn folder_rename_and_delete_match_paths_literally() {
    block_on(async {
        let (_directory, runtime) = start().await;
        let long_relative = ["a", "b", "c"]
            .into_iter()
            .map(|c| c.repeat(64))
            .collect::<Vec<_>>()
            .join("/");
        let long_path = format!("Q1_2026/{long_relative}");

        // Rename Q1_2026 -> Archive: must rewrite exact, '/' and '\' descendants, and leave
        // look-alikes (`_`/`%` wildcards, case variants, siblings) untouched.
        execute(
            &runtime,
            "INSERT INTO folders (id, path) VALUES
               ('own', 'Q1_2026'), ('child', 'Q1_2026/Notes'), ('backslash', 'Q1_2026\\Win'),
               ('lookalike', 'Q1-2026/Notes'), ('cased', 'q1_2026/Notes'), ('percent', 'Q1%2026/Notes')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO sessions (id, title, folder_path) VALUES
               ('own', 'Own', 'Q1_2026'), ('child', 'Child', 'Q1_2026/Notes'),
               ('backslash', 'Win', 'Q1_2026\\Win'), ('long', 'Long', ?),
               ('lookalike', 'Lookalike', 'Q1-2026/Notes'), ('cased', 'Cased', 'q1_2026/Notes'),
               ('percent', 'Percent', 'Q1%2026/Notes'), ('sibling', 'Sibling', 'Q1_2026_extra/Notes')",
            vec![json!(long_path)],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO folder_attachments (id, folder_path) VALUES
               ('child', 'Q1_2026/Notes'), ('backslash', 'Q1_2026\\Win'),
               ('lookalike', 'Q1-2026/Notes'), ('cased', 'q1_2026/Notes')",
            vec![],
        )
        .await;

        // Session-only target collision is detected, while look-alike names do not collide.
        execute(
            &runtime,
            "INSERT INTO sessions (id, title, folder_path) VALUES ('taken', 'Taken', 'Busy_Target/Sub')",
            vec![],
        )
        .await;
        assert!(
            folders::rename(&runtime, "Q1_2026".into(), "Busy_Target".into())
                .unwrap()
                .receive()
                .await
                .is_err()
        );
        // Clean up the temporary collision fixture before renaming.
        execute(&runtime, "DELETE FROM sessions WHERE id = 'taken'", vec![]).await;

        folders::rename(&runtime, "Q1_2026".into(), "Archive".into())
            .unwrap()
            .receive()
            .await
            .unwrap();

        let pairs = |rows: Vec<Value>, col: &str| {
            rows.into_iter()
                .map(|row| {
                    (
                        row["id"].as_str().unwrap().to_owned(),
                        row[col].as_str().unwrap().to_owned(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            pairs(
                execute(
                    &runtime,
                    "SELECT id, folder_path FROM sessions ORDER BY id",
                    vec![],
                )
                .await,
                "folder_path"
            ),
            vec![
                ("backslash".into(), "Archive/Win".into()),
                ("cased".into(), "q1_2026/Notes".into()),
                ("child".into(), "Archive/Notes".into()),
                ("long".into(), format!("Archive/{long_relative}")),
                ("lookalike".into(), "Q1-2026/Notes".into()),
                ("own".into(), "Archive".into()),
                ("percent".into(), "Q1%2026/Notes".into()),
                ("sibling".into(), "Q1_2026_extra/Notes".into()),
            ]
        );
        assert_eq!(
            pairs(
                execute(
                    &runtime,
                    "SELECT id, folder_path FROM folder_attachments WHERE deleted_at IS NULL ORDER BY id",
                    vec![],
                )
                .await,
                "folder_path"
            ),
            vec![
                ("backslash".into(), "Archive/Win".into()),
                ("cased".into(), "q1_2026/Notes".into()),
                ("child".into(), "Archive/Notes".into()),
                ("lookalike".into(), "Q1-2026/Notes".into()),
            ]
        );

        // Delete Archive (including a backslash child and an overlong renamed path).
        execute(
            &runtime,
            "INSERT INTO sessions (id, title, folder_path) VALUES ('win2', 'Win2', 'Archive\\Sub')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO folder_attachments (id, folder_path) VALUES ('win2', 'Archive\\Sub')",
            vec![],
        )
        .await;
        folders::delete(&runtime, "Archive".into())
            .unwrap()
            .receive()
            .await
            .unwrap();

        assert_eq!(
            pairs(
                execute(
                    &runtime,
                    "SELECT id, path FROM folders WHERE deleted_at IS NULL ORDER BY id",
                    vec![],
                )
                .await,
                "path"
            ),
            vec![
                ("cased".into(), "q1_2026/Notes".into()),
                ("lookalike".into(), "Q1-2026/Notes".into()),
                ("percent".into(), "Q1%2026/Notes".into()),
            ]
        );
        assert_eq!(
            pairs(
                execute(
                    &runtime,
                    "SELECT id, folder_path FROM sessions ORDER BY id",
                    vec![],
                )
                .await,
                "folder_path"
            ),
            vec![
                ("backslash".into(), "".into()),
                ("cased".into(), "q1_2026/Notes".into()),
                ("child".into(), "".into()),
                ("long".into(), "".into()),
                ("lookalike".into(), "Q1-2026/Notes".into()),
                ("own".into(), "".into()),
                ("percent".into(), "Q1%2026/Notes".into()),
                ("sibling".into(), "Q1_2026_extra/Notes".into()),
                ("win2".into(), "".into()),
            ]
        );
        assert_eq!(
            pairs(
                execute(
                    &runtime,
                    "SELECT id, folder_path FROM folder_attachments WHERE deleted_at IS NULL ORDER BY id",
                    vec![],
                )
                .await,
                "folder_path"
            ),
            vec![
                ("cased".into(), "q1_2026/Notes".into()),
                ("lookalike".into(), "Q1-2026/Notes".into()),
            ]
        );
        runtime.shutdown().await.unwrap();
    });
}

/// A rename whose series-rules read failed returned after the files moved but before the
/// rollback, so the folder sat at the new path while the catalog kept the old one.
#[test]
fn a_folder_rename_that_fails_before_its_transaction_leaves_the_files_in_place() {
    block_on(async {
        let (directory, runtime) = start().await;
        folders::create(&runtime, "Clients".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        execute(
            &runtime,
            "ALTER TABLE app_settings RENAME TO app_settings_hidden",
            vec![],
        )
        .await;
        assert!(
            folders::rename(&runtime, "Clients".into(), "Renamed".into())
                .unwrap()
                .receive()
                .await
                .is_err()
        );
        assert!(directory.path().join("vault/sessions/Clients").exists());
        assert!(!directory.path().join("vault/sessions/Renamed").exists());
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn template_route_writes_keep_stored_json_and_settings_consistent() {
    block_on(async {
        let (_directory, runtime) = start().await;
        let id = templates::create(&runtime)
            .unwrap()
            .receive()
            .await
            .unwrap();
        let library = |rows: Vec<Value>| templates::decode_library(&rows);
        let stored = library(execute(&runtime, templates::LIBRARY_SQL, vec![]).await);
        let created = stored
            .templates
            .iter()
            .find(|template| template.id == id)
            .unwrap();
        assert_eq!(created.title.as_ref(), "New Template");
        assert_eq!(
            created.icon,
            super::resource_list::Glyph::template_default()
        );
        templates::save(
            &runtime,
            id.clone(),
            templates::Changes {
                title: Some("Standup".into()),
                targets: Some(vec!["Engineering".into()]),
                sections: Some(vec![templates::Section {
                    title: "Blockers".into(),
                    description: "{{ notes }}".into(),
                }]),
                ..Default::default()
            },
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        let row = &execute(
            &runtime,
            "SELECT title,description,targets_json,sections_json FROM templates WHERE id=?",
            vec![json!(id)],
        )
        .await[0];
        assert_eq!(row["title"], "Standup");
        assert_eq!(row["description"], "");
        assert_eq!(row["targets_json"], r#"["Engineering"]"#);
        assert_eq!(
            row["sections_json"],
            r#"[{"title":"Blockers","description":"{{ notes }}"}]"#
        );
        // Duplicates copy stored JSON verbatim, even when it cannot be decoded.
        execute(
            &runtime,
            "UPDATE templates SET sections_json='{kept' WHERE id=?",
            vec![json!(id)],
        )
        .await;
        let copy = templates::duplicate(&runtime, id.clone())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let row = &execute(
            &runtime,
            "SELECT title,pinned,sections_json FROM templates WHERE id=?",
            vec![json!(copy)],
        )
        .await[0];
        assert_eq!(row["title"], "Standup (Copy)");
        assert_eq!(row["sections_json"], "{kept");
        let updated = |runtime: &RuntimeHandle, id: Arc<str>| {
            let runtime = runtime.clone();
            async move {
                execute(
                    &runtime,
                    "SELECT pinned,pin_order,updated_at FROM templates WHERE id=?",
                    vec![json!(id)],
                )
                .await[0]
                    .clone()
            }
        };
        let before = updated(&runtime, copy.clone()).await;
        for target in [id.clone(), copy.clone()] {
            templates::toggle_favorite(&runtime, target)
                .unwrap()
                .receive()
                .await
                .unwrap();
        }
        let after = updated(&runtime, copy.clone()).await;
        assert_eq!(after["pinned"], 1);
        assert_eq!(after["pin_order"], 2);
        assert_eq!(after["updated_at"], before["updated_at"]);
        templates::toggle_favorite(&runtime, copy.clone())
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(updated(&runtime, copy.clone()).await["pin_order"], 0);
        templates::set_default(&runtime, copy.clone())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let stored = library(execute(&runtime, templates::LIBRARY_SQL, vec![]).await);
        assert_eq!(stored.default_id, copy);
        templates::delete(&runtime, copy.clone())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let stored = library(execute(&runtime, templates::LIBRARY_SQL, vec![]).await);
        assert!(stored.default_id.is_empty());
        assert!(stored.templates.iter().all(|template| template.id != copy));
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn event_command_reuses_a_note_for_the_same_event() {
    block_on(async {
        let (_directory, runtime) = start().await;
        execute(&runtime,"INSERT INTO events(id,title,started_at,ended_at,participants_json) VALUES ('event','Planning','2026-09-21T10:00:00Z','2026-09-21T11:00:00Z','[{\"email\":\"person@example.com\",\"name\":\"Person\"},{\"email\":\"PERSON@example.com\"}]')",vec![]).await;
        let first = super::calendar::open_event(&runtime, "event".into(), Some("owner".into()))
            .unwrap()
            .receive()
            .await
            .unwrap();
        let again = super::calendar::open_event(&runtime, "event".into(), Some("owner".into()))
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert_eq!(first, again);
        assert_eq!(
            execute(
                &runtime,
                "SELECT owner_user_id FROM sessions WHERE id=?",
                vec![json!(first.0)]
            )
            .await[0]["owner_user_id"],
            "owner"
        );
        assert_eq!(
            execute(
                &runtime,
                "SELECT id FROM session_participants WHERE session_id=?",
                vec![json!(first.0)]
            )
            .await
            .len(),
            1
        );
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn enabled_starters_run_on_their_trigger_and_record_the_last_run() {
    block_on(async {
        let (directory, runtime) = start().await;
        let session = runtime
            .create_note("Weekly sync".into())
            .unwrap()
            .receive()
            .await
            .unwrap()
            .summary
            .id;
        let exports = directory.path().join("exports");
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES ('automation_markdown_export_enabled','true'),('automation_markdown_export_directory',?)",
            vec![json!(json!(exports.to_string_lossy()).to_string())],
        )
        .await;
        let run = |trigger| {
            super::automation_runner::run_starters(&runtime, trigger, session.clone())
                .unwrap()
                .receive()
        };
        // No starter runs on the summary trigger.
        assert!(
            run(super::automation_runner::Trigger::NoteEnhanced)
                .await
                .unwrap()
                .is_empty()
        );
        for _ in 0..2 {
            let messages = run(super::automation_runner::Trigger::MeetingCompleted)
                .await
                .unwrap();
            assert!(messages[0].ends_with(".md"), "{messages:?}");
        }
        let settings = automations::Settings::decode(
            &execute(&runtime, automations::SETTINGS_SQL, vec![]).await,
        );
        let last = settings
            .starter_last_run(automations::StarterId::MarkdownExport)
            .unwrap();
        assert!(last.success);
        assert_eq!(std::fs::read_dir(&exports).unwrap().count(), 1);
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn workflow_crud_executes_real_markdown_export_and_blocks_duplicate_delivery() {
    block_on(async {
        let (directory, runtime) = start().await;
        let session = runtime
            .create_note("Résumé / 日本".into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        let mut workflow = Workflow::empty(None, None, "Export");
        workflow.steps = vec![Step::Markdown {
            id: "step".into(),
            directory: directory.path().join("exports").to_string_lossy().into(),
            options: None,
        }];
        workflow.enabled = true;
        let id = workflow.id.clone();
        automations::save(&runtime, workflow)
            .unwrap()
            .receive()
            .await
            .unwrap();
        let path = super::automation_runner::run(&runtime, id.clone(), session.summary.id.clone())
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert!(
            std::fs::read_to_string(path)
                .unwrap()
                .contains("Résumé / 日本")
        );
        assert!(
            super::automation_runner::run(&runtime, id.clone(), session.summary.id)
                .unwrap()
                .receive()
                .await
                .is_err()
        );
        let stored = execute(
            &runtime,
            "SELECT value_json FROM app_settings WHERE id='automation_workflows'",
            vec![],
        )
        .await;
        let settings = automations::Settings::decode(&[json!({
            "id": automations::WORKFLOWS,
            "value_json": stored[0]["value_json"],
        })]);
        let run = settings.workflow(&id).unwrap().last_run.clone().unwrap();
        assert!(run.success);
        automations::delete(&runtime, Some(id.clone()), None)
            .unwrap()
            .receive()
            .await
            .unwrap();
        let stored = execute(
            &runtime,
            "SELECT value_json FROM app_settings WHERE id='automation_workflows'",
            vec![],
        )
        .await;
        assert_eq!(
            super::mutations::decode_json_text(stored[0]["value_json"].as_str().unwrap()).unwrap(),
            json!([])
        );
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn calendar_lists_events_and_unlinked_notes_on_their_start_day() {
    block_on(async {
        let (_directory, runtime) = start().await;
        execute(
            &runtime,
            "INSERT INTO calendars(id,name,enabled,color) VALUES ('work','Work',1,'#4f46e5')",
            vec![],
        )
        .await;
        for (id, tracking, start, end, all_day) in [
            ("all-day", "all", "2024-02-28", "2024-03-01", 1),
            ("ignored", "ignored", "2024-02-29", "2024-03-01", 1),
            (
                "meeting",
                "timed",
                "2024-02-29T12:00:00Z",
                "2024-02-29T13:00:00Z",
                0,
            ),
            ("outside", "far", "2024-05-01T12:00:00Z", "", 0),
        ] {
            execute(&runtime,"INSERT INTO events(id,title,calendar_id,tracking_id_event,started_at,ended_at,is_all_day) VALUES (?,?,'work',?,?,?,?)",
                vec![json!(id),json!(id),json!(tracking),json!(start),json!(end),json!(all_day)]).await;
        }
        execute(
            &runtime,
            "INSERT INTO sessions(id,title,event_id,created_at) VALUES
                ('linked','Meeting','meeting','2024-02-29T12:00:00Z'),
                ('note','Standalone','','2024-02-29T15:00:00Z'),
                ('untitled','','','2024-02-29T15:00:00Z')",
            vec![],
        )
        .await;
        execute(
            &runtime,
            "INSERT INTO app_settings(id,value_json) VALUES ('ignored_events',?)",
            vec![json!(
                "[{\"tracking_id\":\"ignored\",\"last_seen\":\"2024-02-29\"}]"
            )],
        )
        .await;
        let days = month_days(NaiveDate::from_ymd_opt(2024, 2, 1).unwrap(), 1);
        let page = load_calendar(
            &runtime,
            days[0],
            *days.last().unwrap(),
            CancellationToken::new(),
        )
        .unwrap()
        .receive()
        .await
        .unwrap();
        let clock = Clock {
            use_24_hour_time: false,
            timezone: Some(chrono_tz::UTC),
        };
        let by_day = by_day(&page.items, &clock);
        let leap = by_day[&NaiveDate::from_ymd_opt(2024, 2, 29).unwrap()]
            .iter()
            .map(|item| (item.id.as_ref(), item.note, item.session.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            leap,
            [
                ("meeting", false, Some(SessionId("linked".into()))),
                ("note", true, Some(SessionId("note".into()))),
            ]
        );
        assert_eq!(
            by_day[&NaiveDate::from_ymd_opt(2024, 2, 28).unwrap()][0]
                .id
                .as_ref(),
            "all-day"
        );
        assert!(!page.items.iter().any(|item| item.id.as_ref() == "outside"));
        assert!(!by_day.contains_key(&NaiveDate::from_ymd_opt(2024, 3, 1).unwrap()));
        runtime.shutdown().await.unwrap();
    });
}

#[test]
fn deleting_an_event_or_its_series_hides_it_from_the_timeline() {
    use takeaway_db_app::IgnoredCalendarItemKind;
    block_on(async {
        let (_directory, runtime) = start().await;
        for (id, tracking, series, offset) in [
            ("once", "t-once", "", "+1 hours"),
            ("weekly", "t-weekly", "s-weekly", "+2 hours"),
            ("weekly-next", "t-weekly-next", "s-weekly", "+3 hours"),
        ] {
            execute(
                &runtime,
                "INSERT INTO events(id,title,calendar_id,tracking_id_event,recurrence_series_id,started_at,ended_at)
                VALUES (?1,?1,'work',?2,?3,strftime('%Y-%m-%dT%H:%M:%SZ','now',?4),
                    strftime('%Y-%m-%dT%H:%M:%SZ','now',?4,'+1 hours'))",
                vec![json!(id), json!(tracking), json!(series), json!(offset)],
            )
            .await;
        }
        let events = || async {
            super::timeline::load_events(&runtime, CancellationToken::new())
                .unwrap()
                .receive()
                .await
                .unwrap()
                .events
        };
        let first = events().await;
        assert_eq!(
            (first[0].tracking.as_ref(), first[1].series.as_ref()),
            ("t-once", "s-weekly")
        );
        let ignore = |kind, id: &str| super::timeline::ignore(&runtime, kind, id.into());
        ignore(IgnoredCalendarItemKind::Events, "t-once")
            .unwrap()
            .receive()
            .await
            .unwrap();
        let ids = events()
            .await
            .iter()
            .map(|event| event.id.to_string())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["weekly", "weekly-next"]);
        ignore(IgnoredCalendarItemKind::Series, "s-weekly")
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert!(events().await.is_empty());
        runtime.shutdown().await.unwrap();
    });
}
