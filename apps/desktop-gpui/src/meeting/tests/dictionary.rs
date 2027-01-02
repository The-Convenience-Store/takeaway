use super::*;

struct Quiet;

impl takeaway_listener2_core::BatchRuntime for Quiet {
    fn emit(&self, _: takeaway_listener2_core::BatchEvent) {}
}

/// Answers every request with an empty transcript and keeps the request lines.
async fn hosted() -> (NetworkFixture, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = lines.clone();
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut buffer = [0; 8192];
            let body_at = loop {
                let read = stream.read(&mut buffer).await.unwrap();
                request.extend_from_slice(&buffer[..read]);
                if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&request[..body_at]).to_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .map_or(0, |value| value.parse::<usize>().unwrap());
            while request.len() < body_at + length {
                let read = stream.read(&mut buffer).await.unwrap();
                request.extend_from_slice(&buffer[..read]);
            }
            seen.lock()
                .unwrap()
                .push(head.lines().next().unwrap().to_owned());
            let body = r#"{"metadata":{},"results":{"channels":[]}}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    (NetworkFixture { url, task }, lines)
}

#[tokio::test]
async fn dictionary_words_go_with_every_hosted_piece_even_with_a_long_invite_list() {
    let fixture = Fixture::new().await;
    let (server, lines) = hosted().await;
    fixture
        .setting("current_stt_provider", json!("takeaway"))
        .await;
    fixture.setting("current_stt_model", json!("cloud")).await;
    fixture
        .setting("personalization_dictionary_terms", json!(["Quillwort"]))
        .await;
    for n in 0..60 {
        fixture
            .sql(
                "INSERT INTO session_participants (id, session_id, display_name) VALUES (?, ?, ?)",
                vec![
                    json!(format!("p{n}")),
                    json!(fixture.session),
                    json!(format!("Guest {n}")),
                ],
            )
            .await;
    }
    let services = fixture.providers(&server.url);

    for name in ["one.wav", "two.wav"] {
        let path = fixture.directory.join(name);
        silent_chunk(&path);
        let params = services.batch(fixture.session.clone(), path).await.unwrap();
        takeaway_listener2_core::run_batch(Arc::new(Quiet), params)
            .await
            .unwrap();
    }

    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 2, "{lines:?}");
    for line in lines.iter() {
        assert!(line.contains("keyword=quillwort"), "{line}");
    }

    // The upload and Re-transcribe path builds its own list.
    let warn: crate::meeting::upload::Warn = Arc::new(|_| {});
    let path = fixture.directory.join("one.wav");
    let (upload, ..) =
        crate::meeting::upload::upload_params(&services, &fixture.session, &path, &warn)
            .await
            .unwrap();
    assert!(upload.keywords.contains(&"Quillwort".to_owned()));
}

#[tokio::test]
async fn upload_uses_guest_hints_for_min_speakers_without_an_exact_count() {
    let fixture = Fixture::new().await;
    fixture
        .setting("current_stt_provider", json!("takeaway"))
        .await;
    fixture.setting("current_stt_model", json!("cloud")).await;
    fixture
        .sql(
            "INSERT INTO humans (id, name) VALUES ('h-one', 'Farida'), ('h-two', 'Arjun')",
            vec![],
        )
        .await;
    let services = fixture.providers("http://127.0.0.1");
    let warn: crate::meeting::upload::Warn = Arc::new(|_| {});
    let path = fixture.directory.join("meeting.wav");
    fixture
        .sql(
            "INSERT INTO session_participants (id, session_id, human_id, display_name) VALUES ('p1', ?, 'h-one', 'Farida')",
            vec![json!(fixture.session)],
        )
        .await;
    let (one, ..) =
        crate::meeting::upload::upload_params(&services, &fixture.session, &path, &warn)
            .await
            .unwrap();
    assert_eq!(one.num_speakers, None);
    assert_eq!(one.min_speakers, None);
    assert_eq!(one.max_speakers, None);
    fixture
        .sql(
            "INSERT INTO session_participants (id, session_id, human_id, display_name) VALUES ('p2', ?, 'h-two', 'Arjun')",
            vec![json!(fixture.session)],
        )
        .await;
    let (two, ..) =
        crate::meeting::upload::upload_params(&services, &fixture.session, &path, &warn)
            .await
            .unwrap();
    assert_eq!(two.num_speakers, None);
    assert_eq!(two.min_speakers, Some(2));
    assert_eq!(two.max_speakers, None);
    fixture.close().await;
}

#[tokio::test]
async fn summary_context_drops_empty_or_blank_guest_job_titles() {
    let fixture = Fixture::new().await;
    fixture
        .sql(
            "INSERT INTO humans (id, name, job_title) VALUES ('h-empty', 'Arjun', ''), ('h-blank', 'Farida', '   ')",
            vec![],
        )
        .await;
    fixture
        .sql(
            "INSERT INTO session_participants (id, session_id, human_id, display_name) VALUES ('p1', ?, 'h-empty', 'Arjun'), ('p2', ?, 'h-blank', 'Farida')",
            vec![json!(fixture.session), json!(fixture.session)],
        )
        .await;
    let (_, context) = crate::meeting::context::load_summary(
        &fixture.runtime,
        fixture.session.clone(),
        None,
        None,
        false,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        context
            .user
            .participants
            .iter()
            .map(|participant| participant.job_title.as_deref())
            .collect::<Vec<_>>(),
        vec![None, None]
    );
    let prompt = takeaway_template_app::render(takeaway_template_app::Template::EnhanceUser(
        Box::new(context.user),
    ))
    .unwrap();
    assert!(prompt.contains("- Arjun"), "{prompt}");
    assert!(prompt.contains("Farida"), "{prompt}");
    assert!(!prompt.contains("Arjun ("), "{prompt}");
    assert!(!prompt.contains("Farida ("), "{prompt}");
    fixture.close().await;
}

#[tokio::test]
async fn summary_context_records_a_live_capture_day_and_no_import_day() {
    const STARTED_MS: i64 = 1_766_000_000_000;
    let expected = chrono::DateTime::from_timestamp_millis(STARTED_MS)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%A, %-d %B %Y")
        .to_string();
    let fixture = Fixture::new().await;
    fixture
        .sql(
            "UPDATE transcripts SET source = 'live_capture', started_at_ms = ? WHERE id = ?",
            vec![json!(STARTED_MS), json!(fixture.transcript)],
        )
        .await;
    let (_, context) = crate::meeting::context::load_summary(
        &fixture.runtime,
        fixture.session.clone(),
        None,
        None,
        false,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        context.user.session.recorded_on.as_deref(),
        Some(expected.as_str())
    );
    fixture
        .sql(
            "INSERT INTO transcripts (id, session_id, source, started_at_ms) VALUES ('batch-1', ?, 'batch_transcription', ?)",
            vec![json!(fixture.session), json!(STARTED_MS + 1)],
        )
        .await;
    let (_, context) = crate::meeting::context::load_summary(
        &fixture.runtime,
        fixture.session.clone(),
        None,
        None,
        false,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(context.user.session.recorded_on, None);
    fixture.close().await;

    let event_fixture = Fixture::new().await;
    event_fixture
        .sql(
            "UPDATE transcripts SET source = 'live_capture', started_at_ms = ? WHERE id = ?",
            vec![json!(STARTED_MS), json!(event_fixture.transcript)],
        )
        .await;
    event_fixture
        .sql(
            r#"UPDATE sessions SET event_json = '{"title":"Made-up call"}' WHERE id = ?"#,
            vec![json!(event_fixture.session)],
        )
        .await;
    let (_, context) = crate::meeting::context::load_summary(
        &event_fixture.runtime,
        event_fixture.session.clone(),
        None,
        None,
        false,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        context.user.session.recorded_on.as_deref(),
        Some(expected.as_str())
    );
    event_fixture.close().await;
}
