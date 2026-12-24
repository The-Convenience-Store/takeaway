use super::*;

struct NoShortcuts;

impl Shortcuts for NoShortcuts {
    fn configure(&mut self, _: Option<&str>, _: bool) -> Result<ConfigureOutcome> {
        Ok(ConfigureOutcome::Ready {
            assigned: None,
            cancel_assigned: None,
        })
    }

    fn set_active(&mut self, _: bool) -> Result<()> {
        Ok(())
    }
}

fn run(runtime: &RuntimeHandle, sql: &'static str) {
    let reply = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(sql.into(), Vec::new())
                .await
                .map_err(|error| ServiceError::Failed(error.to_string().into()))
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
}

#[gpui::test]
fn a_failed_settings_read_does_not_stop_later_preference_changes(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
        database: directory.path().join("library.sqlite"),
    })
    .unwrap();
    futures::executor::block_on(ready.receive()).unwrap();
    save_setting(&runtime, "dictation_enabled", serde_json::json!(false));
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let services = Arc::new(Services {
        recorder: Arc::new(Recorder::new(tokio.handle().clone())),
        releasing: Arc::new(tokio::sync::watch::channel(0).0),
        runtime: tokio,
        audio: Arc::new(takeaway_audio_mock::MockAudio::new(1)),
        insertion: Arc::new(NoInsertion),
        authorize_microphone: Arc::new(|| Ok(())),
        transcribe: default_transcribe(),
    });
    let status = cx.update(DictationStatus::install);
    let dictation = cx.new(|cx| {
        Dictation::new(
            runtime.clone(),
            services,
            Box::new(NoShortcuts),
            None,
            None,
            status,
            cx,
        )
    });
    settle_until(cx, "preferences never loaded", |cx| {
        dictation.read_with(cx, |dictation, _| dictation.preferences.is_some())
    });

    // Break the settings query once. A second watch tells us when the error has happened.
    let probe = futures::executor::block_on(async {
        settings::watch(&runtime).unwrap().receive().await.unwrap()
    });
    let probe = std::cell::RefCell::new(probe);
    run(&runtime, "ALTER TABLE managed_app_settings RENAME TO gone");
    // The row has to change: rewriting the same bytes writes nothing, so nothing is announced.
    run(
        &runtime,
        "UPDATE app_settings SET value_json = value_json || ' '",
    );
    settle_until(cx, "the settings read never failed", |_| {
        probe.borrow_mut().errors.try_recv().is_ok()
    });
    cx.run_until_parked();
    run(&runtime, "ALTER TABLE gone RENAME TO managed_app_settings");

    run(
        &runtime,
        "UPDATE app_settings SET value_json = '\"Control+Alt+J\"' WHERE id = 'dictation_shortcut'",
    );
    run(
        &runtime,
        "INSERT OR IGNORE INTO app_settings (id, value_json) VALUES ('dictation_shortcut', '\"Control+Alt+J\"')",
    );
    settle_until(cx, "a later preference change never arrived", |cx| {
        dictation.read_with(cx, |dictation, _| {
            dictation.text("dictation_shortcut") == "Control+Alt+J"
        })
    });
    drop(probe);
    futures::executor::block_on(runtime.shutdown()).unwrap();
}
