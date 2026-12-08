use std::sync::Arc;

use chrono::NaiveDate;
use desktop_runtime::{CancellationToken, Profile, RuntimeHandle, ServiceError, SessionId};
use futures::executor::block_on;
use serde_json::{Value, json};

use super::{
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
        let routes: Arc<[Route]> = vec![Route::Templates, Route::Calendar].into();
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
