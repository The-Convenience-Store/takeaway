use super::*;

/// A records, signs out, B signs in: nothing is sent or billed to B. A returns and it goes.
#[tokio::test]
async fn waiting_audio_is_sent_only_under_the_account_that_recorded_it() {
    let fixture = Fixture::new().await;
    fixture
        .setting("current_stt_provider", json!("takeaway"))
        .await;
    fixture.setting("current_stt_model", json!("cloud")).await;
    let marker = json!({
        "version": 1, "sessionId": fixture.session, "transcriptId": "t", "startedAt": 5,
        "accountId": "account-a",
    });
    fixture
        .setting(
            &format!("capture_lifecycle_pending:{}", fixture.session.0),
            marker,
        )
        .await;
    let signed_in = |user: &'static str| -> crate::meeting::config::CloudResolver {
        Arc::new(move || {
            Box::pin(async move {
                Ok(crate::meeting::config::CloudAccess {
                    access_token: "fixture".into(),
                    user_id: user.into(),
                    speech: true,
                    language: true,
                })
            })
        })
    };
    let mut services = fixture.providers("https://takeaway.theconveniencestore.ai");
    let chunk = PathBuf::from("5-0-1000-0.mp3");

    services.cloud = signed_in("account-b");
    let refused = services.batch(fixture.session.clone(), chunk.clone()).await;
    assert!(matches!(refused, Err(desktop_runtime::ServiceError::Busy)));

    services.cloud = signed_in("account-a");
    let session = &fixture.session;
    assert!(services.batch(session.clone(), chunk.clone()).await.is_ok());

    // A self-run server's ids change when it is reset, so nothing waits on them there.
    services.cloud = signed_in("account-b");
    services.api_url = "https://takeaway.example.com".into();
    assert!(services.batch(session.clone(), chunk.clone()).await.is_ok());

    // Recorded with no account: whoever signs in may send it.
    services.api_url = "https://takeaway.theconveniencestore.ai".into();
    fixture
        .sql(
            "UPDATE app_settings SET value_json = json_set(value_json, '$.accountId', 'local') WHERE id = ?",
            vec![json!(format!("capture_lifecycle_pending:{}", session.0))],
        )
        .await;
    assert!(services.batch(session.clone(), chunk).await.is_ok());
}

#[tokio::test]
async fn an_upload_asks_to_leave_paused_time_out_only_when_the_note_recorded_a_pause() {
    let fixture = Fixture::new().await;
    let server = provider_fixture().await;
    fixture
        .setting("current_stt_provider", json!("deepgram"))
        .await;
    fixture.setting("current_stt_model", json!("nova-3")).await;
    fixture
        .setting("ai_provider:stt:deepgram", json!({"base_url": server.url}))
        .await;
    let services = fixture.providers(&server.url);
    let path = fixture.directory.join("upload.wav");
    let warn: crate::meeting::upload::Warn = Arc::new(|_| {});
    let trims = |services: &crate::meeting::config::ProviderServices| {
        let session = fixture.session.clone();
        let path = path.clone();
        let warn = warn.clone();
        let services = services.clone();
        async move {
            crate::meeting::upload::upload_params(&services, &session, &path, &warn)
                .await
                .unwrap()
                .0
                .trim_pauses
        }
    };

    assert!(!trims(&services).await, "no gaps recorded");
    // The app can die while paused, before any gap is saved.
    crate::meeting::automation::record_pause_start(
        &fixture.runtime,
        fixture.session.clone(),
        chrono::Utc::now(),
    )
    .unwrap()
    .receive()
    .await
    .unwrap();
    assert!(trims(&services).await, "a pause that never ended");
    for key in ["pause_gaps", "sleep_gaps"] {
        fixture
            .sql(
                "UPDATE sessions SET metadata_json = ? WHERE id = ?",
                vec![
                    json!(
                        json!({key: [{"from":"2026-12-16T18:50:00Z","to":"2026-12-16T18:53:00Z"}]})
                            .to_string()
                    ),
                    json!(fixture.session),
                ],
            )
            .await;
        assert!(trims(&services).await, "{key} recorded");
        // Recovery and Re-transcribe from saved pieces build their upload here instead.
        let recovery = services.recovery_resolver()(fixture.session.clone(), path.clone());
        assert!(recovery.await.unwrap().trim_pauses, "{key} on recovery");
    }
    fixture.close().await;
}
