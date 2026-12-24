//! Long meetings against a service that is busy, limits uploads or always refuses one piece.

use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;
use crate::application::retry::{Tries, next_wait};

/// Twelve hours, a minute to a piece.
const PIECES: usize = 720;

#[derive(Default)]
struct Service {
    /// Answers busy before anything else.
    busy_first: usize,
    /// The piece this loud is always answered busy.
    never: Option<i16>,
    /// Seconds on the test's own clock, moved on by each wait the app takes.
    clock: Arc<AtomicU64>,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    posts: usize,
    never_asked: usize,
    minute: (u64, usize),
    /// How often each piece was answered with its words, which is when it's billed.
    billed: HashMap<String, usize>,
}

impl wiremock::Respond for Service {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let refuse = |status: u16, kind: &str| {
            ResponseTemplate::new(status).set_body_json(json!({"kind": kind, "message": "busy"}))
        };
        let mut state = self.state.lock().unwrap();
        state.posts += 1;
        // The first sample of a piece, after the WAV header, is how loud it is.
        let loud = i16::from_le_bytes([request.body[44], request.body[45]]);
        if self.never == Some(loud) {
            state.never_asked += 1;
            return refuse(503, "provider_down");
        }
        if state.posts <= self.busy_first {
            return refuse(503, "provider_down");
        }
        let minute = self.clock.load(Ordering::SeqCst) / 60;
        if state.minute.0 != minute {
            state.minute = (minute, 0);
        }
        if state.minute.1 == 10 {
            return refuse(429, "rate_limited");
        }
        state.minute.1 += 1;
        let name = request.headers["x-takeaway-chunk"].to_str().unwrap();
        *state.billed.entry(name.to_owned()).or_default() += 1;
        ResponseTemplate::new(200).set_body_json(json!({
            "metadata": {"duration": 1},
            "results": {"channels": [{"alternatives": [{
                "transcript": "piece", "confidence": 1.0,
                "words": [{"word": "piece", "start": 0.0, "end": 0.5, "confidence": 1.0}],
            }]}]},
        }))
    }
}

/// A second of sound, different for every piece so each has its own name.
fn piece(path: &std::path::Path, index: usize) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    let loud = 8_000 + index as i16 * 20;
    for sample in 0..16_000 {
        writer
            .write_sample(if sample / 40 % 2 == 0 { loud } else { -loud })
            .unwrap();
    }
    writer.finalize().unwrap();
}

/// Sends a meeting of `pieces` through the retry loop's own steps, its waits added to a clock
/// instead of slept, until it's done or `passes` run out.
async fn transcribe(
    pieces: usize,
    service: Service,
    passes: usize,
) -> (Fixture, Arc<Mutex<State>>, HashSet<SessionId>, Tries) {
    let fixture = Fixture::new().await;
    let server = MockServer::start().await;
    let (clock, state) = (service.clock.clone(), service.state.clone());
    Mock::given(method("POST"))
        .respond_with(service)
        .mount(&server)
        .await;
    fixture
        .setting("current_stt_provider", json!("takeaway"))
        .await;
    fixture.setting("current_stt_model", json!("cloud")).await;
    fixture.setting("spoken_languages", json!("[\"en\"]")).await;
    let chunks = audio(&fixture);
    std::fs::create_dir_all(&chunks).unwrap();
    let started: i64 = 1_764_149_200_000;
    for index in 0..pieces {
        let start = index * 1_000;
        // The last number is where the piece's words are placed.
        let name = format!("{started}-{start}-{}-{start}.mp3", start + 1_000);
        piece(&chunks.join(name), index);
    }
    // As a real capture has it: the transcript starts when the recording did.
    fixture
        .sql(
            "UPDATE transcripts SET started_at_ms = ? WHERE id = ?",
            vec![json!(started), json!(fixture.transcript)],
        )
        .await;
    fixture
        .setting(
            &format!("capture_lifecycle_pending:{}", fixture.session.0),
            json!({
                "version": 1,
                "sessionId": fixture.session,
                "transcriptId": fixture.transcript,
                "retainAudio": true,
                "startedAt": started,
            }),
        )
        .await;
    let services = fixture.providers(&server.uri());
    let activities = Activities::default();
    let mut backoff = super::super::recovery::Backoff::default();
    let mut tries = Tries::default();
    let mut waiting = HashSet::new();
    // Every wait belongs on the clock above, so a real one is a fault: fail, never hang.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
    for _ in 0..passes {
        let pass = super::super::recovery::retry_pending(
            &fixture.runtime,
            fixture.directory.clone(),
            activities.clone(),
            services.recovery_resolver(),
            HashSet::new(),
        );
        let pass = tokio::time::timeout_at(deadline, pass)
            .await
            .expect("a real wait inside a pass")
            .unwrap();
        if !pass.progressed.is_empty() {
            backoff.reset();
            tries.progressed(&pass.progressed);
        }
        tries.record(&pass.reports);
        waiting = pass.waiting;
        if waiting.is_empty() {
            break;
        }
        let error = pass
            .reports
            .iter()
            .find_map(|report| report.result.as_ref().err());
        let wait = next_wait(&mut backoff, error);
        assert!(wait <= Duration::from_secs(60), "waits {wait:?}");
        clock.fetch_add(wait.as_secs(), Ordering::SeqCst);
    }
    (fixture, state, waiting, tries)
}

fn audio(fixture: &Fixture) -> std::path::PathBuf {
    super::super::retention::session_directory(&fixture.directory, &fixture.session)
        .unwrap()
        .join("audio-recovery")
}

async fn saved_words(fixture: &Fixture) -> usize {
    let saved = fixture
        .sql(
            "SELECT words_json FROM transcripts WHERE id = ?",
            vec![json!(fixture.transcript)],
        )
        .await;
    serde_json::from_str::<Vec<serde_json::Value>>(saved[0]["words_json"].as_str().unwrap())
        .unwrap()
        .len()
}

#[tokio::test]
async fn a_twelve_hour_meeting_finishes_through_a_busy_and_limited_service() {
    let _lock = super::super::capture::CAPTURE_TEST_LOCK.lock().await;
    let service = Service {
        busy_first: 5,
        ..Default::default()
    };
    let (fixture, state, waiting, tries) = transcribe(PIECES, service, 200).await;
    assert!(waiting.is_empty() && tries.gave_up().is_empty());
    {
        let state = state.lock().unwrap();
        assert_eq!(state.billed.len(), PIECES);
        assert!(state.billed.values().all(|times| *times == 1));
        // Past the billed ones only the refusals, one for each wait.
        assert!(state.posts <= PIECES + 5 + 270, "{} posts", state.posts);
    }
    assert_eq!(saved_words(&fixture).await, PIECES);
    assert_eq!(std::fs::read_dir(audio(&fixture)).unwrap().count(), 0);
    fixture.close().await;
}

#[tokio::test]
async fn a_piece_that_is_always_busy_holds_nothing_else_back() {
    let _lock = super::super::capture::CAPTURE_TEST_LOCK.lock().await;
    let service = Service {
        // The seventh piece.
        never: Some(8_000 + 6 * 20),
        ..Default::default()
    };
    let (fixture, state, waiting, tries) = transcribe(30, service, 12).await;
    assert!(waiting.contains(&fixture.session) && tries.gave_up().is_empty());
    {
        let state = state.lock().unwrap();
        assert_eq!(state.billed.len(), 29);
        assert!(state.never_asked >= 8, "{}", state.never_asked);
    }
    assert_eq!(saved_words(&fixture).await, 29);
    assert_eq!(std::fs::read_dir(audio(&fixture)).unwrap().count(), 1);
    fixture.close().await;
}
