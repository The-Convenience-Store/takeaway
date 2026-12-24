//! Fault injection on the hosted path: a socket that goes quiet mid-upload, connections that drop
//! while a job is checked, and a provider that answers 5xx for a stretch. Each asserts how long
//! recovery takes and that the piece keeps one name throughout, so the hosted API, which holds and
//! bills by name, charges it once.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::{BatchParams, BatchProvider};

/// What the fake hosted API does with one request.
enum Act {
    /// Read part of the upload, then never read or answer again: a half-open socket.
    Stall,
    /// Drop the connection without an answer.
    Drop,
    /// Answer with this status and JSON body.
    Reply(u16, &'static str),
}

const DONE: &str = r#"{"metadata":{},"results":{"channels":[]}}"#;

/// Every request seen: method and piece name.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

/// A minimal HTTP server whose answer to each request comes from `act(request number, method)`.
async fn serve(act: impl Fn(usize, &str) -> Act + Send + Sync + 'static) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let act = Arc::new(act);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let (act, log) = (act.clone(), log.clone());
            tokio::spawn(async move {
                let mut data = Vec::new();
                let headers_end = loop {
                    let mut buffer = [0; 8192];
                    let Ok(count) = socket.read(&mut buffer).await else {
                        return;
                    };
                    if count == 0 {
                        return;
                    }
                    data.extend_from_slice(&buffer[..count]);
                    if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        break end + 4;
                    }
                };
                let head = String::from_utf8_lossy(&data[..headers_end]).to_string();
                let method = head.split(' ').next().unwrap_or_default().to_owned();
                let header = |name: &str| {
                    head.lines().find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case(name)
                            .then(|| value.trim().to_owned())
                    })
                };
                let length: usize = header("content-length")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
                let number = {
                    let mut log = log.lock().unwrap();
                    log.push((
                        method.clone(),
                        header("x-takeaway-chunk").unwrap_or_default(),
                    ));
                    log.len() - 1
                };
                match act(number, &method) {
                    Act::Stall => std::future::pending::<()>().await,
                    Act::Drop => {}
                    Act::Reply(status, body) => {
                        while data.len() < headers_end + length {
                            let mut buffer = [0; 65536];
                            let Ok(count) = socket.read(&mut buffer).await else {
                                return;
                            };
                            if count == 0 {
                                return;
                            }
                            data.extend_from_slice(&buffer[..count]);
                        }
                        let response = format!(
                            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = socket.write_all(response.as_bytes()).await;
                    }
                }
            });
        }
    });
    (format!("http://{address}/stt"), seen)
}

fn params(base_url: String, audio: &std::path::Path) -> BatchParams {
    BatchParams {
        trim_pauses: false,
        session_id: "fault-test".into(),
        provider: BatchProvider::Takeaway,
        file_path: audio.to_string_lossy().into_owned(),
        model: None,
        base_url,
        api_key: "token".into(),
        languages: vec![],
        keywords: vec![],
        num_speakers: None,
        min_speakers: None,
        max_speakers: None,
        known_speakers: vec![],
    }
}

fn audio(dir: &std::path::Path) -> std::path::PathBuf {
    audio_of(dir, 1)
}

/// `seconds` of 16 kHz audio: 100 s is about 3 MB, past what a socket buffers.
fn audio_of(dir: &std::path::Path, seconds: usize) -> std::path::PathBuf {
    let path = dir.join("audio.wav");
    super::tests::write_test_wav_samples(
        &path,
        crate::batch::TARGET_SAMPLE_RATE as usize * seconds,
    );
    path
}

/// The name every upload must carry: the piece's, which the hosted API holds and bills by.
fn named(names: &[String]) {
    assert!(!names.is_empty());
    for name in names {
        assert!(name.starts_with("chunk_fault-test_"), "{names:?}");
        assert_eq!(*name, names[0], "one piece, one name, one charge");
    }
}

async fn attempt(base: &str, audio: &std::path::Path, timeout: Duration) -> crate::Result<()> {
    super::direct::run_direct_batch_with_timeout::<speech_client::TakeawayAdapter>(
        "takeaway",
        params(base.to_owned(), audio),
        speech_interface::ListenParams::default(),
        timeout,
    )
    .await
    .map(|_| ())
}

/// The names of the uploads seen, and how many were let in as jobs.
fn uploads(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(method, _)| method == "POST")
        .map(|(_, name)| name.clone())
        .collect()
}

#[tokio::test]
async fn a_socket_that_goes_quiet_mid_upload_fails_within_its_timeout_and_the_retry_finishes() {
    let (base, seen) = serve(|number, method| match (number, method) {
        (0, _) => Act::Stall,
        (_, "POST") => Act::Reply(202, r#"{"id":"chunk_x"}"#),
        _ => Act::Reply(200, DONE),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    // Megabytes, so the upload is still being written when the socket goes quiet.
    let audio = audio_of(dir.path(), 100);
    let timeout = Duration::from_secs(2);
    let started = Instant::now();
    // An outer limit, so a missing inner timeout fails here instead of hanging the test run.
    let first = tokio::time::timeout(timeout * 3, attempt(&base, &audio, timeout))
        .await
        .expect("the try ends by its own timeout");
    assert!(
        matches!(
            first,
            Err(crate::Error::BatchFailed(
                crate::BatchFailure::DirectRequestTimedOut { .. }
            ))
        ),
        "{first:?}"
    );
    // Bound: the try's own timeout, plus a little.
    assert!(
        started.elapsed() < timeout + Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    tokio::time::timeout(
        Duration::from_secs(30),
        attempt(&base, &audio, Duration::from_secs(30)),
    )
    .await
    .unwrap()
    .unwrap();
    let names = uploads(&seen);
    assert_eq!(names.len(), 2);
    named(&names);
}

#[tokio::test]
async fn checks_whose_connection_drops_carry_on_and_the_run_finishes() {
    // A network change or wake mid-pass: checks lose their connection twice, get an answer,
    // then lose it three times more. Five in all, never five in a row: the run carries on.
    let (base, seen) = serve(|number, method| match (number, method) {
        (_, "POST") => Act::Reply(202, r#"{"id":"chunk_x"}"#),
        (1 | 2 | 4 | 5 | 6, _) => Act::Drop,
        (3, _) => Act::Reply(202, r#"{"id":"chunk_x"}"#),
        _ => Act::Reply(200, DONE),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let audio = audio(dir.path());
    let started = Instant::now();
    attempt(&base, &audio, Duration::from_secs(30))
        .await
        .unwrap();
    // Bound: the checks' backoff (0.25 + 0.5 + 1 + 2 + 3 + 3 s) with room for a loaded machine.
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
    let names = uploads(&seen);
    assert_eq!(names.len(), 1, "one upload, one job, one charge");
    named(&names);
}

#[tokio::test]
async fn a_provider_5xx_storm_ends_each_try_as_busy_and_the_piece_finishes_once_it_passes() {
    // Ten tries answered 502 (the provider down), standing for minutes of outage.
    let (base, seen) = serve(|number, method| match (number, method) {
        (0..=9, "POST") => Act::Reply(502, r#"{"kind":"provider_down"}"#),
        (_, "POST") => Act::Reply(202, r#"{"id":"chunk_x"}"#),
        _ => Act::Reply(200, DONE),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let audio = audio(dir.path());
    let mut busy = 0;
    loop {
        match attempt(&base, &audio, Duration::from_secs(30)).await {
            Ok(()) => break,
            Err(error) => {
                // Busy, never a failed try: the app waits it out (application::retry, BUSY_FOR).
                assert_eq!(
                    error.transcription_kind(),
                    speech_client::TranscriptionErrorKind::ProviderDown
                );
                busy += 1;
                assert!(busy <= 10, "the run must finish once the storm passes");
            }
        }
    }
    assert_eq!(busy, 10);
    let names = uploads(&seen);
    assert_eq!(names.len(), 11);
    named(&names);
}

#[tokio::test]
async fn a_connection_reset_mid_upload_reads_as_offline_so_retrying_never_gives_up() {
    // The server drops the socket with the body still arriving, as a cut network does.
    let (base, seen) = serve(|_, _| Act::Drop).await;
    let dir = tempfile::tempdir().unwrap();
    let audio = audio_of(dir.path(), 100);
    let error = tokio::time::timeout(
        Duration::from_secs(30),
        attempt(&base, &audio, Duration::from_secs(20)),
    )
    .await
    .expect("the try ends on its own")
    .unwrap_err();
    assert_eq!(uploads(&seen).len(), 1);
    assert_eq!(
        error.transcription_kind(),
        speech_client::TranscriptionErrorKind::Offline,
        "{error:?}"
    );

    // An own key is billed per send, so the same drop there stays a counted failure.
    let error = super::direct::run_direct_batch_with_timeout::<speech_client::DeepgramAdapter>(
        "deepgram",
        params(base, &audio),
        speech_interface::ListenParams::default(),
        Duration::from_secs(20),
    )
    .await
    .map(|_| ())
    .unwrap_err();
    assert_eq!(
        error.transcription_kind(),
        speech_client::TranscriptionErrorKind::Other,
        "{error:?}"
    );
}
