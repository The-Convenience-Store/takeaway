//! The whole Stop path: slow leftovers, a second meeting at once, then the retry that finishes.

use std::{collections::HashSet, path::PathBuf, sync::Mutex, time::Duration};

use super::*;
mod refused_key;
use crate::meeting::capture::{CAPTURE_TEST_LOCK, CaptureService, Phase};

async fn recorded(capture: &CaptureService) {
    tokio::time::timeout(Duration::from_secs(40), async {
        while capture.take_update().amplitude == (0, 0) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("no audio arrived");
}

#[tokio::test]
async fn a_slow_first_meeting_and_an_immediate_second_are_both_complete_and_sent_once() {
    let _lock = CAPTURE_TEST_LOCK.lock().await;
    let fixture = Fixture::new().await;
    let server = provider_fixture().await;
    fixture
        .setting("current_stt_provider", json!("deepgram"))
        .await;
    fixture.setting("current_stt_model", json!("nova-3")).await;
    fixture.setting("spoken_languages", json!("[\"en\"]")).await;
    fixture
        .setting("ai_provider:stt:deepgram", json!({"base_url": server.url}))
        .await;
    let mut notes = Vec::new();
    for title in ["First", "Second"] {
        let note = fixture
            .runtime
            .create_note(title.into())
            .unwrap()
            .receive()
            .await
            .unwrap();
        notes.push(note.summary.id);
    }

    // Everything sent to the transcription service; each entry is paid for.
    let sent = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let (open, gate) = tokio::sync::watch::channel(false);
    let services = fixture.providers(&server.url);
    let start = services.start_resolver();
    let recovery: crate::meeting::recovery::RecoveryResolver = {
        let (inner, sent, first) = (services.recovery_resolver(), sent.clone(), notes[0].clone());
        Arc::new(move |session, path| {
            let (inner, sent, mut gate) = (inner.clone(), sent.clone(), gate.clone());
            let slow = session == first;
            Box::pin(async move {
                if slow {
                    let _ = gate.wait_for(|open| *open).await;
                }
                sent.lock().unwrap().push(path.clone());
                inner(session, path).await
            })
        })
    };
    let capture = {
        let recovery = recovery.clone();
        CaptureService::spawn(
            fixture.runtime.clone(),
            Arc::new(takeaway_audio_mock::MockAudio::new(1)),
            Arc::new(FixtureStorage(fixture.directory.clone())),
            Arc::new(move |session| {
                let (start, recovery) = (start.clone(), recovery.clone());
                Box::pin(async move {
                    let mut config = start(session).await?;
                    config.recovery = Some(recovery);
                    Ok(config)
                })
            }),
        )
        .unwrap()
    };

    capture
        .start(notes[0].clone())
        .unwrap()
        .await
        .unwrap()
        .unwrap();
    recorded(&capture).await;
    // Record is pressed once, at once. The leftovers never answer, so only that press can end
    // the wait.
    let stopping = capture.stop().unwrap();
    let pressed = std::time::Instant::now();
    let starting = capture.start(notes[1].clone()).unwrap();
    tokio::time::timeout(Duration::from_secs(60), starting)
        .await
        .expect("slow leftovers held up the second meeting")
        .unwrap()
        .expect("the second meeting did not start");
    let waited = pressed.elapsed();
    assert!(waited < Duration::from_secs(1), "Record took {waited:?}");
    stopping.await.unwrap().expect("Stop failed");
    recorded(&capture).await;
    capture.stop().unwrap().await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while capture.take_update().phase != Phase::Idle {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the second meeting never finished");

    // The service answers again, and the app's retry finishes what was left.
    open.send(true).unwrap();
    let pass = crate::meeting::recovery::retry_pending(
        &fixture.runtime,
        fixture.directory.clone(),
        Activities::default(),
        recovery.clone(),
        HashSet::new(),
    )
    .await
    .unwrap();
    assert!(pass.waiting.is_empty(), "something is still waiting");

    for (name, note) in ["first", "second"].iter().zip(&notes) {
        let rows = fixture
            .sql(
                "SELECT ended_at_ms, words_json FROM transcripts WHERE session_id = ? AND deleted_at IS NULL",
                vec![json!(note)],
            )
            .await;
        assert_eq!(rows.len(), 1, "{name}: {rows:?}");
        assert!(rows[0]["ended_at_ms"].as_i64().is_some(), "{name}");
        assert!(
            rows[0]["words_json"]
                .as_str()
                .unwrap()
                .contains("recovered"),
            "{name} has no words"
        );
    }
    let sent = sent.lock().unwrap().clone();
    let once: HashSet<_> = sent.iter().collect();
    assert_eq!(sent.len(), once.len(), "audio sent twice: {sent:?}");
    assert_eq!(sent.len(), 2, "{sent:?}");
    drop(capture);
    fixture.close().await;
}
