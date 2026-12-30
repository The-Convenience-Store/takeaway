use super::*;
use crate::application::retry::{Tries, Waiting};
use desktop_runtime::{ServiceError, TranscriptionErrorKind as Kind};
use std::sync::atomic::{AtomicUsize, Ordering};

fn refused() -> ServiceError {
    ServiceError::Transcription {
        kind: Kind::KeyRefused,
        message: "Authentication failed. Please check your API key in settings.".into(),
    }
}

#[tokio::test]
async fn a_refused_own_key_stops_the_pass_and_waits_longer_each_time() {
    let fixture = Fixture::new().await;
    let directory =
        crate::meeting::retention::session_directory(&fixture.directory, &fixture.session).unwrap();
    let chunks = directory.join("audio-recovery");
    std::fs::create_dir_all(&chunks).unwrap();
    for start in (0..6).map(|minute| minute * 1_000) {
        silent_chunk(&chunks.join(format!("1000-{start}-{}-{start}.mp3", start + 1_000)));
    }
    let marker = json!({"version":1, "sessionId":fixture.session, "transcriptId":fixture.transcript, "retainAudio":true, "startedAt":1000});
    fixture
        .setting(
            &format!("capture_lifecycle_pending:{}", fixture.session.0),
            marker,
        )
        .await;
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = attempts.clone();
    let resolver: crate::meeting::recovery::RecoveryResolver = Arc::new(move |_, _| {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(refused()) })
    });
    let activities = Activities::default();
    let markers = crate::meeting::recovery::inspect_startup(
        &fixture.runtime,
        &fixture.directory,
        &activities,
    )
    .await
    .unwrap();
    let reports = crate::meeting::recovery::recover_startup_rows(
        &fixture.runtime,
        fixture.directory.clone(),
        activities,
        resolver,
        markers,
    )
    .await
    .unwrap();
    assert!(reports[0].result.is_err());
    // One of the six, then nothing until the next pass.
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    // Five such passes, and the note stops and says why.
    let mut tries = Tries::default();
    let session = reports[0].session.clone();
    for _ in 0..5 {
        assert!(tries.gave_up().is_empty());
        tries.record(&reports);
    }
    let said = tries.gave_up().remove(&session).unwrap();
    assert!(crate::meeting::upload::needs_settings(&said), "{said}");
    let waiting = Waiting::after([session].into(), Some(&refused()), false);
    assert_eq!(waiting.note(), "Waiting to transcribe");

    // A refusal, so a call's pass is not held to its usual 10 s and the wait keeps growing.
    assert!(crate::meeting::recovery::is_refusal(&refused()));
    let mut backoff = Default::default();
    let waits: Vec<_> = (0..5)
        .map(|_| crate::application::retry::next_wait(&mut backoff, Some(&refused())))
        .collect();
    assert!(waits[4] > std::time::Duration::from_secs(10), "{waits:?}");
    fixture.close().await;
}
