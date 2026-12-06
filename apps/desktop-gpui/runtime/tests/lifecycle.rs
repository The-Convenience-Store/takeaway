use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use desktop_runtime::{
    CancellationToken, DocumentWatch, Profile, RequestGate, RuntimeHandle, RuntimeState,
    SaveDocument, ServiceError, ShutdownPhase, Startup, StartupStatus,
};
use serde_json::json;
use tokio::sync::oneshot;

async fn open(profile: &Profile) -> RuntimeHandle {
    let (runtime, ready) = RuntimeHandle::start(profile.clone()).unwrap();
    ready.receive().await.unwrap();
    runtime
}

#[tokio::test]
async fn startup_lease_prevents_concurrent_migrations_and_releases_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let profile = Profile {
        database: dir.path().join("library.sqlite"),
    };
    let first = open(&profile).await;
    let (second, ready) = RuntimeHandle::start(profile.clone()).unwrap();
    assert!(ready.receive().await.is_err());
    assert!(second.shutdown().await.is_err());
    first.shutdown().await.unwrap();
    open(&profile).await.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_schema_from_a_newer_app_is_rejected_before_bootstrap() {
    let dir = tempfile::tempdir().unwrap();
    let profile = Profile {
        database: dir.path().join("library.sqlite"),
    };
    let runtime = open(&profile).await;
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "UPDATE _takeaway_schema_compat SET min_supported_version = 99999999999999 WHERE id = 0".into(),
                    vec![],
                )
                .await
                .map_err(|e| ServiceError::Failed(e.to_string().into()))?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    runtime.shutdown().await.unwrap();
    let (blocked, ready) = RuntimeHandle::start(profile).unwrap();
    let error = ready.receive().await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("created by a newer version of Takeaway"),
        "{error}"
    );
    assert!(blocked.shutdown().await.is_err());
}

/// A channel opens the `app.db` an earlier run left in its data folder.
#[tokio::test]
async fn channel_data_opens_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("app.db");
    {
        let db = takeaway_db_core::open_app_db(takeaway_db_core::DbStorage::Local(&database), 1)
            .await
            .unwrap();
        takeaway_db_app::prepare_schema(&db).await.unwrap();
        db.pool().close().await;
    }
    let (runtime, ready) = RuntimeHandle::start_with(
        Profile { database },
        Startup::channel(
            dir.path().to_path_buf(),
            "ai.theconveniencestore.takeaway.stable",
        ),
    )
    .unwrap();
    ready.receive().await.unwrap();
    let vault = runtime
        .submit(|services| async move { Ok(services.vault.as_ref().clone()) })
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert_eq!(vault, dir.path());
    runtime
        .create_note("Kept".into())
        .unwrap()
        .receive()
        .await
        .unwrap();
    runtime.shutdown().await.unwrap();
}

/// An update relaunch starts this app while the running app still holds its locks.
/// Staging shares its database with no other channel, yet it holds its own lock too.
#[tokio::test]
async fn channel_data_waits_for_the_running_app_to_exit() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("app.db");
    let held = std::fs::File::create(
        dir.path()
            .join("ai.theconveniencestore.takeaway.staging.running.lock"),
    )
    .unwrap();
    held.try_lock().unwrap();

    let (runtime, ready) = RuntimeHandle::start_with(
        Profile { database },
        Startup {
            lock_wait: Duration::from_secs(30),
            ..Startup::channel(
                dir.path().to_path_buf(),
                "ai.theconveniencestore.takeaway.staging",
            )
        },
    )
    .unwrap();
    let mut status = runtime.startup();
    tokio::time::timeout(
        Duration::from_secs(10),
        status.wait_for(|status| *status == StartupStatus::WaitingForLock),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(*runtime.state().borrow(), RuntimeState::Starting));

    drop(held);
    ready.receive().await.unwrap();
    runtime.shutdown().await.unwrap();
}

/// Quitting while another process still holds the profile ends the wait at once, without
/// opening the database.
#[tokio::test]
async fn quitting_while_waiting_for_the_running_app_stops_without_opening() {
    let dir = tempfile::tempdir().unwrap();
    let held = std::fs::File::create(dir.path().join("launch.lock")).unwrap();
    held.try_lock().unwrap();

    let (runtime, ready) = RuntimeHandle::start_with(
        Profile {
            database: dir.path().join("app.db"),
        },
        Startup::channel(
            dir.path().to_path_buf(),
            "ai.theconveniencestore.takeaway.stable",
        ),
    )
    .unwrap();
    let mut status = runtime.startup();
    tokio::time::timeout(
        Duration::from_secs(10),
        status.wait_for(|status| *status == StartupStatus::WaitingForLock),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), runtime.shutdown())
        .await
        .expect("shutdown does not wait for the lock")
        .unwrap();
    assert!(ready.receive().await.is_err());
    drop(held);
    assert!(!dir.path().join("app.db").exists());
}

// Service jobs hold their own database sender, so dropping the last handle has to request
// shutdown itself, or the runtime keeps running and its profile stays locked.
#[tokio::test]
async fn dropping_the_last_handle_releases_the_profile_while_a_service_waits() {
    let dir = tempfile::tempdir().unwrap();
    let profile = Profile {
        database: dir.path().join("library.sqlite"),
    };
    let runtime = open(&profile).await;
    let (started, ready) = oneshot::channel();
    let service = runtime
        .service(move |services| async move {
            let _ = started.send(());
            services.shutdown_requested.cancelled().await;
            Ok(())
        })
        .unwrap();
    ready.await.unwrap();
    drop(runtime);
    tokio::time::timeout(Duration::from_secs(5), service.receive())
        .await
        .expect("the waiting service ends")
        .unwrap();
    let reopened = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (runtime, ready) = RuntimeHandle::start(profile.clone()).unwrap();
            if ready.receive().await.is_ok() {
                return runtime;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the profile is released");
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn service_jobs_do_not_block_database_and_finish_before_flush() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = open(&Profile {
        database: dir.path().join("library.sqlite"),
    })
    .await;
    let (started, ready) = oneshot::channel();
    let service = runtime
        .service(move |services| async move {
            let _ = started.send(());
            services.shutdown_requested.cancelled().await;
            services
                .executor
                .execute(
                    "INSERT INTO sessions (id,title,kind) VALUES ('tail','Tail','note')".into(),
                    vec![],
                )
                .await
                .map_err(|e| ServiceError::Failed(e.to_string().into()))?;
            Ok(())
        })
        .unwrap();
    ready.await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        runtime.create_note("Independent".into()).unwrap().receive(),
    )
    .await
    .unwrap()
    .unwrap();
    let check = runtime
        .submit(|services| async move { Ok(services.executor) })
        .unwrap()
        .receive()
        .await
        .unwrap();
    runtime
        .register_flush(Box::new(move || {
            Box::pin(async move {
                let rows = check
                    .execute("SELECT id FROM sessions WHERE id='tail'".into(), vec![])
                    .await
                    .map_err(|e| ServiceError::Failed(e.to_string().into()))?;
                assert_eq!(rows.len(), 1);
                Ok(())
            })
        }))
        .unwrap()
        .receive()
        .await
        .unwrap();
    runtime.shutdown().await.unwrap();
    service.receive().await.unwrap();
}

#[tokio::test]
async fn dropping_shutdown_waiter_does_not_interrupt_drain_and_all_waiters_agree() {
    let dir = tempfile::tempdir().unwrap();
    let profile = Profile {
        database: dir.path().join("library.sqlite"),
    };
    let runtime = open(&profile).await;
    let (started, ready) = oneshot::channel();
    let (release, held) = oneshot::channel();
    runtime
        .submit(move |_| async move {
            let _ = started.send(());
            let _ = held.await;
            Ok(())
        })
        .unwrap();
    ready.await.unwrap();
    drop(runtime.create_note("Must persist".into()).unwrap());
    let mut waiting = Box::pin(runtime.shutdown());
    assert!(futures::poll!(&mut waiting).is_pending());
    drop(waiting);
    assert!(matches!(
        runtime.create_note("Too late".into()),
        Err(ServiceError::Closed)
    ));
    release.send(()).unwrap();
    let (a, b) = tokio::join!(runtime.shutdown(), runtime.shutdown());
    a.unwrap();
    b.unwrap();
    assert!(matches!(
        *runtime.state().borrow(),
        RuntimeState::Closed(Ok(()))
    ));
    let runtime = open(&profile).await;
    let library = runtime
        .library(Default::default(), CancellationToken::new())
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert_eq!(library.items.len(), 1);
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn phase_failures_drain_all_participants_and_panics_do_not_kill_queue() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = open(&Profile {
        database: dir.path().join("library.sqlite"),
    })
    .await;
    let failed = runtime
        .submit::<(), _, _>(|_| async {
            panic!("operation panic");
        })
        .unwrap()
        .receive()
        .await;
    assert!(failed.is_err());
    runtime
        .create_note("After panic".into())
        .unwrap()
        .receive()
        .await
        .unwrap();
    let order = Arc::new(Mutex::new(Vec::new()));
    for phase in [
        ShutdownPhase::StopServices,
        ShutdownPhase::ApplicationState,
        ShutdownPhase::PendingDeletions,
    ] {
        let order = order.clone();
        runtime
            .register_shutdown(
                phase,
                Box::new(move || {
                    Box::pin(async move {
                        order.lock().unwrap().push(phase);
                        if phase == ShutdownPhase::ApplicationState {
                            return Err(ServiceError::Conflict);
                        }
                        Ok(())
                    })
                }),
            )
            .unwrap()
            .receive()
            .await
            .unwrap();
    }
    assert!(runtime.shutdown().await.is_err());
    assert!(runtime.shutdown().await.is_err());
    assert_eq!(
        *order.lock().unwrap(),
        vec![
            ShutdownPhase::PendingDeletions,
            ShutdownPhase::ApplicationState,
            ShutdownPhase::StopServices,
        ]
    );
    assert_eq!(runtime.metrics().queued, 0);
    assert_eq!(runtime.metrics().failures, 1);
}

#[tokio::test]
async fn watch_drop_and_shutdown_are_delivery_barriers_and_document_watch_is_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = open(&Profile {
        database: dir.path().join("library.sqlite"),
    })
    .await;
    let session = runtime
        .create_note("Watch".into())
        .unwrap()
        .receive()
        .await
        .unwrap();
    let mut watch = runtime
        .watch_document(session.summary.id.clone())
        .unwrap()
        .receive()
        .await
        .unwrap();
    watch.snapshots.borrow_and_update();
    let before = watch.snapshots.borrow().sequence;
    runtime
        .rename_session(desktop_runtime::RenameSession {
            base: session.summary,
            title: "Metadata".into(),
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), watch.snapshots.changed())
            .await
            .is_err()
    );
    assert_eq!(watch.snapshots.borrow().sequence, before);
    runtime
        .save_document(desktop_runtime::SaveDocument {
            base: session.note.unwrap(),
            body: json!({"type":"doc","content":[]}).to_string().into(),
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), watch.snapshots.changed())
        .await
        .unwrap()
        .unwrap();
    let mut receiver = watch.snapshots.clone();
    drop(watch);
    while receiver.changed().await.is_ok() {}
    let held = runtime.watch_library().unwrap().receive().await.unwrap();
    runtime.shutdown().await.unwrap();
    assert!(held.snapshots.has_changed().is_err());
    held.unsubscribe().await.unwrap();
}

#[tokio::test]
async fn document_watch_deduplicates_unrelated_writes_and_stamps_monotonic_observed_seq() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = open(&Profile {
        database: dir.path().join("library.sqlite"),
    })
    .await;
    let first = runtime
        .create_note("First".into())
        .unwrap()
        .receive()
        .await
        .unwrap();
    let other = runtime
        .create_note("Other".into())
        .unwrap()
        .receive()
        .await
        .unwrap();
    let doc_a = first.note.unwrap();
    let doc_other = other.note.unwrap();

    let mut watch = DocumentWatch(
        runtime
            .watch_document_by_id(doc_a.id.clone())
            .unwrap()
            .receive()
            .await
            .unwrap(),
    );
    let initial = watch
        .snapshot_and_update()
        .unwrap()
        .into_snapshot()
        .unwrap();
    let initial_seq = initial.observed_seq.expect("watch must stamp observed_seq");
    assert!(initial_seq > doc_a.observed_seq.unwrap());
    let before_watch_seq = watch.0.snapshots.borrow().sequence;

    // Editing another document in `session_documents` must be deduplicated without waking or
    // advancing `sequence` / `observed_seq`, verified after the refresh deterministically completes.
    let before_refreshes = watch.refresh_count();
    runtime
        .save_document(SaveDocument {
            base: doc_other,
            body: json!({"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"other"}]}]})
                .to_string()
                .into(),
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        watch.wait_for_refresh_after(before_refreshes),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!watch.0.snapshots.has_changed().unwrap());
    assert_eq!(watch.0.snapshots.borrow().sequence, before_watch_seq);
    assert_eq!(watch.0.snapshots.borrow().observed_seq, Some(initial_seq));

    // Coalesced A -> B -> A before a watch refresh runs: the watch reads identical rows [A]
    // compared to cached [A], yet must still publish a newer observed_seq (> saved_b) because
    // this watched document had a newer runtime observation since the last publish.
    let (gate_entered_tx, gate_entered_rx) = oneshot::channel::<()>();
    let (gate_release_tx, gate_release_rx) = oneshot::channel::<()>();
    let gate = runtime
        .submit(move |_| async move {
            let _ = gate_entered_tx.send(());
            let _ = gate_release_rx.await;
            Ok(())
        })
        .unwrap();
    gate_entered_rx.await.unwrap();
    let save_b_reply = runtime
        .save_document(SaveDocument {
            base: doc_a.clone(),
            body: json!({"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Coalesced B"}]}]})
                .to_string()
                .into(),
        })
        .unwrap();
    let coalesced_revert_body = doc_a.body.clone();
    let coalesced_revert_updated_at = doc_a.updated_at.clone();
    let coalesced_revert_id = doc_a.id.clone();
    let revert_a_reply = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "UPDATE session_documents SET body = ?, updated_at = ? WHERE id = ?".into(),
                    vec![
                        json!(coalesced_revert_body),
                        json!(coalesced_revert_updated_at),
                        json!(coalesced_revert_id),
                    ],
                )
                .await
                .map(|_| ())
                .map_err(|e| ServiceError::Failed(e.to_string().into()))
        })
        .unwrap();
    gate_release_tx.send(()).unwrap();
    gate.receive().await.unwrap();
    let coalesced_b = save_b_reply.receive().await.unwrap();
    revert_a_reply.receive().await.unwrap();
    assert!(coalesced_b.observed_seq.unwrap() > initial_seq);

    tokio::time::timeout(Duration::from_secs(5), watch.0.snapshots.changed())
        .await
        .unwrap()
        .unwrap();
    let watched_coalesced_a = watch
        .snapshot_and_update()
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert!(watched_coalesced_a.same_revision_content(&doc_a));
    assert!(watched_coalesced_a.observed_seq.unwrap() > coalesced_b.observed_seq.unwrap());

    // Updating the watched document produces strictly increasing observed_seq across save,
    // watch, load, revert, tombstone absence, and restore.
    let saved_b = runtime
        .save_document(SaveDocument {
            base: watched_coalesced_a.clone(),
            body: json!({"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"B"}]}]})
                .to_string()
                .into(),
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    assert!(saved_b.observed_seq.unwrap() > watched_coalesced_a.observed_seq.unwrap());

    tokio::time::timeout(Duration::from_secs(5), watch.0.snapshots.changed())
        .await
        .unwrap()
        .unwrap();
    let watched_b = watch
        .snapshot_and_update()
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert!(watched_b.body.contains("\"B\""));
    assert!(watched_b.observed_seq.unwrap() > saved_b.observed_seq.unwrap());

    let loaded_b = runtime
        .load_document(doc_a.id.clone(), None, CancellationToken::new())
        .unwrap()
        .receive()
        .await
        .unwrap()
        .unwrap();
    assert!(loaded_b.observed_seq.unwrap() > watched_b.observed_seq.unwrap());

    let revert_body = doc_a.body.clone();
    let revert_updated_at = doc_a.updated_at.clone();
    let revert_id = doc_a.id.clone();
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "UPDATE session_documents SET body = ?, updated_at = ? WHERE id = ?".into(),
                    vec![
                        json!(revert_body),
                        json!(revert_updated_at),
                        json!(revert_id),
                    ],
                )
                .await
                .map(|_| ())
                .map_err(|e| ServiceError::Failed(e.to_string().into()))
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), watch.0.snapshots.changed())
        .await
        .unwrap()
        .unwrap();
    let watched_reverted_a = watch
        .snapshot_and_update()
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert!(watched_reverted_a.same_revision_content(&doc_a));
    assert!(watched_reverted_a.observed_seq.unwrap() > loaded_b.observed_seq.unwrap());

    let delete_id = doc_a.id.clone();
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "UPDATE session_documents SET deleted_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?".into(),
                    vec![json!(delete_id)],
                )
                .await
                .map(|_| ())
                .map_err(|e| ServiceError::Failed(e.to_string().into()))
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), watch.0.snapshots.changed())
        .await
        .unwrap()
        .unwrap();
    let absent_event = watch.snapshot_and_update().unwrap();
    let absent_seq = match absent_event {
        desktop_runtime::DocumentWatchEvent::Absent { observed_seq } => {
            observed_seq.expect("absent watch event must preserve observed_seq")
        }
        other => panic!("expected Absent watch event, got {other:?}"),
    };
    assert!(absent_seq > watched_reverted_a.observed_seq.unwrap());

    let restore_id = doc_a.id.clone();
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "UPDATE session_documents SET deleted_at = NULL WHERE id = ?".into(),
                    vec![json!(restore_id)],
                )
                .await
                .map(|_| ())
                .map_err(|e| ServiceError::Failed(e.to_string().into()))
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), watch.0.snapshots.changed())
        .await
        .unwrap()
        .unwrap();
    let restored = watch
        .snapshot_and_update()
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert!(restored.same_revision_content(&doc_a));
    assert!(restored.observed_seq.unwrap() > absent_seq);

    watch.unsubscribe().await.unwrap();
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn same_resource_generations_cancel_old_requests_and_reject_old_results() {
    let mut gate = RequestGate::default();
    let (old, cancel) = gate.begin();
    let (current, next) = gate.begin();
    assert!(cancel.is_cancelled());
    assert!(!gate.is_current(old));
    assert!(gate.is_current(current));
    drop(gate);
    assert!(next.is_cancelled());
}

#[tokio::test]
async fn oversize_watch_terminates_only_its_subscription_and_preserves_visible_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = open(&Profile {
        database: dir.path().join("library.sqlite"),
    })
    .await;
    let bad = runtime.watch_query(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x < 1001) SELECT x FROM n".into(), vec![],
    ).unwrap().receive().await;
    assert!(bad.is_err());
    let mut watch = runtime
        .watch_query("SELECT title FROM sessions".into(), vec![])
        .unwrap()
        .receive()
        .await
        .unwrap();
    watch.snapshots.borrow_and_update();
    let title = "x".repeat(desktop_runtime::MAX_DOCUMENT_BYTES);
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO sessions(id,title) VALUES('oversized',?)".into(),
                    vec![json!(title)],
                )
                .await
                .map_err(|e| ServiceError::Failed(e.to_string().into()))?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), watch.snapshots.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        watch.terminal_error(),
        Some(ServiceError::Unsupported(_))
    ));
    assert!(watch.snapshots.borrow().rows.is_empty());
    runtime
        .submit(|services| async move {
            services
                .executor
                .execute("UPDATE sessions SET title='small'".into(), vec![])
                .await
                .map_err(|e| ServiceError::Failed(e.to_string().into()))?;
            Ok(())
        })
        .unwrap()
        .receive()
        .await
        .unwrap();
    let recovered = runtime.watch_library().unwrap().receive().await.unwrap();
    assert_eq!(recovered.snapshots.borrow().rows.len(), 1);
    recovered.unsubscribe().await.unwrap();
    watch.unsubscribe().await.unwrap();
    runtime.shutdown().await.unwrap();
    assert!(runtime.metrics().snapshot_count > 0);
    assert!(runtime.metrics().snapshot_bytes > 0);
}

#[tokio::test]
async fn service_backpressure_is_independent_and_accepted_jobs_drain_after_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = open(&Profile {
        database: dir.path().join("library.sqlite"),
    })
    .await;
    let mut replies = Vec::new();
    for _ in 0..4 {
        let (started, ready) = oneshot::channel();
        replies.push(
            runtime
                .service(move |services| async move {
                    let _ = started.send(());
                    services.shutdown_requested.cancelled().await;
                    Ok(())
                })
                .unwrap(),
        );
        ready.await.unwrap();
    }
    for _ in 0..desktop_runtime::SERVICE_CAPACITY {
        replies.push(runtime.service(|_| async { Ok(()) }).unwrap());
    }
    assert!(matches!(
        runtime.service(|_| async { Ok(()) }),
        Err(ServiceError::Busy)
    ));
    runtime
        .create_note("Database still writable".into())
        .unwrap()
        .receive()
        .await
        .unwrap();
    runtime.shutdown().await.unwrap();
    for reply in replies {
        reply.receive().await.unwrap();
    }
    assert_eq!(runtime.metrics().queued, 0);
    assert!(runtime.metrics().busy >= 1);
}
