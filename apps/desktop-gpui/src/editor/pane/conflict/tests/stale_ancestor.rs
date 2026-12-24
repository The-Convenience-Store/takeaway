use super::*;

#[gpui::test]
fn merge_external_rejects_stale_ancestor_when_journal_base_advances(cx: &mut TestAppContext) {
    let three_paragraphs = |a: &str, b: &str, c: &str| {
        json!({"type": "doc", "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": a}]},
            {"type": "paragraph", "content": [{"type": "text", "text": b}]},
            {"type": "paragraph", "content": [{"type": "text", "text": c}]}
        ]})
        .to_string()
    };

    cx.executor().allow_parking();
    cx.update(crate::ui::theme::UiFonts::init);
    let directory = tempfile::tempdir().unwrap();
    let (runtime, ready) = RuntimeHandle::start(Profile {
        database: directory.path().join("library.sqlite"),
    })
    .unwrap();
    block_on(ready.receive()).unwrap();
    execute(
        &runtime,
        "INSERT INTO sessions (id, title) VALUES ('s', 'Note')",
        vec![],
    );
    execute(
        &runtime,
        "INSERT INTO session_documents (id, session_id, kind, body_format, body, updated_at)
         VALUES ('s', 's', 'note', 'prosemirror_json', ?, '2026-01-01T00:00:01.000Z')",
        vec![json!(three_paragraphs("Alpha", "Beta", "Gamma"))],
    );
    let session = SessionId("s".into());
    let initial = block_on(
        runtime
            .open_session(session.clone(), CancellationToken::new())
            .unwrap()
            .receive(),
    )
    .unwrap()
    .note
    .unwrap();
    let context = LaneContext {
        runtime: runtime.clone(),
    };
    let window = cx.add_window(|window, cx| {
        let init = EditorInit {
            session_id: session.clone(),
            document: initial.clone(),
            return_focus: cx.focus_handle(),
        };
        EditorPane::new(context, init, window, cx)
    });
    let editor = window.update(cx, |_, _, cx| cx.entity()).unwrap();
    wait(cx, "load", |cx| {
        editor.read_with(cx, |editor, _| editor.model.is_some())
    });
    cx.run_until_parked();

    // Keep queued revision 2 from auto-committing if debounce elapses before retry; allows
    // both revision 1 ([Alpha 1, Beta, Gamma]) and the true merge ([Alpha, Beta remote, Gamma 2]).
    execute(
        &runtime,
        "CREATE TRIGGER block_unmerged_rev2 BEFORE UPDATE ON session_documents
         WHEN NEW.body LIKE '%Alpha 1%' AND NEW.body LIKE '%Gamma 2%'
         BEGIN
           SELECT RAISE(ABORT, 'block unmerged rev2');
         END",
        vec![],
    );

    // Hold revision 1 in-flight on the runtime worker so journal.base is still [Alpha, Beta, Gamma].
    let (release, resume) = futures::channel::oneshot::channel::<()>();
    let gate = runtime
        .submit(move |_| async move {
            let _ = resume.await;
            Ok(())
        })
        .unwrap();
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let before = model.revision;
        let result = Document::parse(three_paragraphs("Alpha 1", "Beta", "Gamma").into())
            .and_then(|document| model.replace_all(document));
        editor.edited(before, result, cx);
    });
    let first_flush = editor.update(cx, |editor, _| editor.flush());
    let spin_start = Instant::now();
    while !editor.read_with(cx, |editor, _| editor.journal.as_ref().unwrap().is_saving()) {
        assert!(
            spin_start.elapsed() < Duration::from_secs(60),
            "save worker did not enter Saving"
        );
        std::thread::yield_now();
    }

    // Queue revision 2 ([Alpha 1, Beta, Gamma 2]) and attach a remote revision that reverts
    // block 1 to Alpha while editing block 2 to Beta remote.
    let remote_body = three_paragraphs("Alpha", "Beta remote", "Gamma");
    let synthetic_remote = DocumentSnapshot {
        id: initial.id.clone(),
        session_id: session,
        body_format: "prosemirror_json".into(),
        body: remote_body.clone().into(),
        updated_at: "2099-01-01T00:00:00.000Z".into(),
        observed_seq: None,
    };
    editor.update(cx, |editor, cx| {
        let model = editor.model.as_mut().unwrap();
        let before = model.revision;
        let result = Document::parse(three_paragraphs("Alpha 1", "Beta", "Gamma 2").into())
            .and_then(|document| model.replace_all(document));
        editor.edited(before, result, cx);
        editor.remote_revision(synthetic_remote, cx);
        assert!(editor.shows_merge_external());
        // Starts merge capturing ancestor [Alpha, Beta, Gamma] before rev 1 commits.
        editor.merge_external(cx);
        // Hold the queued rev 2 save until the stale merge has been rejected and retried.
        editor.journal.as_ref().unwrap().hold_saves(true);
    });

    // Advance journal.base to [Alpha 1, Beta, Gamma] BEFORE apply_merge runs on the UI thread.
    release.send(()).unwrap();
    block_on(gate.receive()).unwrap();
    block_on(first_flush).unwrap().unwrap();
    editor.read_with(cx, |editor, _| {
        let journal = editor.journal.as_ref().unwrap();
        assert!(journal.base().body.contains("Alpha 1"));
        assert!(!journal.is_saving());
    });

    // Pumping the UI must reject the stale merge (StaleBase) and retain both drafts for retry.
    wait(cx, "stale merge rejected", |cx| {
        editor.read_with(cx, |editor, _| editor.message.contains("base changed"))
    });
    editor.read_with(cx, |editor, _| {
        let body = editor.document_body().unwrap();
        assert!(
            body.contains("Alpha 1") && body.contains("Gamma 2"),
            "{body}"
        );
        assert!(
            !body.contains("Beta remote"),
            "stale merge must not overwrite local draft: {body}"
        );
        assert!(editor.shows_merge_external());
        assert!(editor.is_dirty());
    });

    // Persist the remote revert in SQLite, let watch deliver it, and retry merge_external:
    // with the unchanged journal base [Alpha 1, Beta, Gamma], the retry succeeds and keeps
    // the remote revert to Alpha ([Alpha, Beta remote, Gamma 2]).
    execute(
        &runtime,
        "UPDATE session_documents
         SET body = ?, updated_at = '2099-01-01T00:00:01.000Z'
         WHERE id = 's'",
        vec![json!(remote_body)],
    );
    wait(cx, "watch delivers live remote revert", |cx| {
        editor.read_with(cx, |editor, _| {
            editor
                .current_external()
                .is_some_and(|ext| ext.snapshot.observed_seq.is_some())
        })
    });
    editor.update(cx, |editor, cx| editor.merge_external(cx));
    wait(cx, "retried merge applied", |cx| {
        editor.read_with(cx, |editor, _| editor.message.contains("merged"))
    });
    editor.update(cx, |editor, _| {
        editor.journal.as_ref().unwrap().hold_saves(false);
    });
    wait(cx, "retried merge succeeds and saves", |cx| {
        editor.read_with(cx, |editor, _| !editor.is_dirty() && !editor.has_external())
    });
    let stored = execute(
        &runtime,
        "SELECT body FROM session_documents WHERE id = 's'",
        vec![],
    )[0]["body"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        stored.contains("Alpha")
            && !stored.contains("Alpha 1")
            && stored.contains("Beta remote")
            && stored.contains("Gamma 2"),
        "retried merge against current base must preserve remote revert: {stored}"
    );

    drop(editor);
    cx.update(|cx| {
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap()
    });
    block_on(runtime.shutdown()).unwrap();
}
