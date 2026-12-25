use std::future::{Future, pending};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::{Router, extract::State, http::StatusCode};
use speech_client::{AdapterKind, BatchSttAdapter};
use speech_interface::batch::Response;
use tokio::sync::Notify;

use crate::batch::TARGET_SAMPLE_RATE;

use super::super::{BatchParams, BatchRunOutput};
use super::*;

#[derive(Clone, Default)]
struct HangingHttpAdapter;

impl BatchSttAdapter for HangingHttpAdapter {
    fn provider_name(&self) -> &'static str {
        "hanging-http"
    }

    fn is_supported_languages(
        &self,
        _languages: &[takeaway_language::Language],
        _model: Option<&str>,
    ) -> bool {
        true
    }

    fn transcribe_file<'a, P: AsRef<Path> + Send + 'a>(
        &'a self,
        client: &'a reqwest_middleware::ClientWithMiddleware,
        api_base: &'a str,
        _api_key: &'a str,
        _params: &'a speech_interface::ListenParams,
        _file_path: P,
    ) -> Pin<
        Box<dyn Future<Output = std::result::Result<Response, speech_client::Error>> + Send + 'a>,
    > {
        Box::pin(async move {
            client.post(api_base).body("audio").send().await?;
            panic!("hanging provider unexpectedly responded");
        })
    }
}

static SEGMENT_UPLOADS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[derive(Clone, Default)]
struct RecordingAdapter;

impl BatchSttAdapter for RecordingAdapter {
    fn provider_name(&self) -> &'static str {
        "recording"
    }

    fn is_supported_languages(
        &self,
        _languages: &[takeaway_language::Language],
        _model: Option<&str>,
    ) -> bool {
        true
    }

    fn transcribe_file<'a, P: AsRef<Path> + Send + 'a>(
        &'a self,
        _client: &'a reqwest_middleware::ClientWithMiddleware,
        _api_base: &'a str,
        _api_key: &'a str,
        _params: &'a speech_interface::ListenParams,
        file_path: P,
    ) -> Pin<
        Box<dyn Future<Output = std::result::Result<Response, speech_client::Error>> + Send + 'a>,
    > {
        let path = file_path.as_ref().to_path_buf();
        Box::pin(async move {
            let mut uploads = SEGMENT_UPLOADS.lock().unwrap();
            let index = uploads.len();
            uploads.push(path.to_string_lossy().into_owned());

            Ok(Response {
                metadata: serde_json::json!({ "provider": "recording" }),
                results: speech_interface::batch::Results {
                    channels: vec![speech_interface::batch::Channel {
                        alternatives: vec![speech_interface::batch::Alternatives {
                            transcript: format!("segment {index}"),
                            confidence: 1.0,
                            words: vec![speech_interface::batch::Word {
                                word: format!("segment{index}"),
                                start: 0.25,
                                end: 0.75,
                                confidence: 1.0,
                                channel: 0,
                                speaker: None,
                                punctuated_word: None,
                            }],
                        }],
                    }],
                },
            })
        })
    }
}

static RATE_LIMITED_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const RATE_LIMITED_FAILURES: usize = 2;

#[derive(Clone, Default)]
struct RateLimitedAdapter<const HOSTED_SERVICE: bool = false>;

impl<const HOSTED_SERVICE: bool> BatchSttAdapter for RateLimitedAdapter<HOSTED_SERVICE> {
    const HOSTED: bool = HOSTED_SERVICE;

    fn provider_name(&self) -> &'static str {
        "rate-limited"
    }

    fn is_supported_languages(
        &self,
        _languages: &[takeaway_language::Language],
        _model: Option<&str>,
    ) -> bool {
        true
    }

    fn transcribe_file<'a, P: AsRef<Path> + Send + 'a>(
        &'a self,
        _client: &'a reqwest_middleware::ClientWithMiddleware,
        _api_base: &'a str,
        _api_key: &'a str,
        _params: &'a speech_interface::ListenParams,
        _file_path: P,
    ) -> Pin<
        Box<dyn Future<Output = std::result::Result<Response, speech_client::Error>> + Send + 'a>,
    > {
        Box::pin(async move {
            let call = RATE_LIMITED_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if call < RATE_LIMITED_FAILURES {
                return Err(speech_client::Error::UnexpectedStatus {
                    status: reqwest_middleware::reqwest::StatusCode::TOO_MANY_REQUESTS,
                    body: r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"7s"}]}}"#.to_string(),
                });
            }

            Ok(Response {
                metadata: serde_json::json!({ "provider": "rate-limited" }),
                results: speech_interface::batch::Results {
                    channels: vec![speech_interface::batch::Channel {
                        alternatives: vec![speech_interface::batch::Alternatives {
                            transcript: "recovered".to_string(),
                            confidence: 1.0,
                            words: vec![],
                        }],
                    }],
                },
            })
        })
    }
}

#[derive(Clone)]
struct HangingProviderState {
    request_started: Arc<Notify>,
    request_cancelled: Arc<Notify>,
}

struct NotifyOnDrop(Arc<Notify>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

async fn hanging_provider(State(state): State<HangingProviderState>) -> StatusCode {
    let _cancelled = NotifyOnDrop(state.request_cancelled.clone());
    state.request_started.notify_one();
    pending::<()>().await;
    StatusCode::OK
}

fn write_test_wav(path: &Path) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    writer.write_sample(0.0f32).unwrap();
    writer.finalize().unwrap();
}

pub(super) fn write_test_wav_samples(path: &Path, samples: usize) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for _ in 0..samples {
        writer.write_sample(0.0f32).unwrap();
    }
    writer.finalize().unwrap();
}

#[test]
fn direct_timeout_scales_with_audio_duration_and_is_bounded() {
    assert_eq!(
        direct_batch_timeout_for_audio(None),
        DIRECT_BATCH_TIMEOUT_FLOOR
    );
    assert_eq!(
        direct_batch_timeout_for_audio(Some(Duration::from_secs(60 * 60))),
        Duration::from_secs(2 * 60 * 60 + 5 * 60)
    );
    assert_eq!(
        direct_batch_timeout_for_audio(Some(Duration::from_secs(24 * 60 * 60))),
        DIRECT_BATCH_TIMEOUT_CEILING
    );
}

#[test]
fn the_app_waits_past_the_hosted_apis_least_wait_and_an_upload() {
    assert!(DIRECT_BATCH_TIMEOUT_FLOOR > Duration::from_secs(15 * 60));
}

#[test]
fn a_piece_keeps_its_chunk_key_across_retries_and_another_piece_gets_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let (first, again, other) = (
        dir.path().join("a.mp3"),
        dir.path().join("b.mp3"),
        dir.path().join("c.mp3"),
    );
    std::fs::write(&first, b"the same audio").unwrap();
    std::fs::write(&again, b"the same audio").unwrap();
    std::fs::write(&other, b"other audio").unwrap();
    let key = |path: &Path| super::hosted::chunk_key("rec 1/../é", path.to_str().unwrap()).unwrap();
    assert_eq!(key(&first), key(&again));
    assert_ne!(key(&first), key(&other));
    assert!(key(&first).starts_with("chunk_rec1.._"));
    // The digest the server checks: SHA-256 of "the same audio", first 32 hex (128 bits).
    assert!(
        key(&first).ends_with(concat!("_ef8f5c4d11553afc", "3dcf044e114335ed")),
        "{}",
        key(&first)
    );
    let long = super::hosted::chunk_key(&"x".repeat(500), first.to_str().unwrap()).unwrap();
    assert!(long.len() <= 102);
    assert!(
        long.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
    );
    assert!(super::hosted::chunk_key("rec", "/no/such/file").is_none());
}

#[test]
fn only_mp3_and_wav_go_to_the_hosted_api_as_they_are() {
    use super::hosted::takes_as_is as hosted_takes_as_is;
    assert!(hosted_takes_as_is("/rec/audio.mp3"));
    assert!(hosted_takes_as_is("/rec/staged.WAV"));
    for path in ["/rec/audio.ogg", "/rec/audio.m4a", "/rec/audio"] {
        assert!(!hosted_takes_as_is(path), "{path}");
    }
}

#[test]
fn stereo_goes_to_the_hosted_api_as_mono_and_mono_mp3_or_wav_as_it_is() {
    use super::hosted::reencodes as hosted_reencodes;
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, channels: u16| {
        let path = dir.path().join(name);
        let spec = hound::WavSpec {
            channels,
            sample_rate: TARGET_SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..TARGET_SAMPLE_RATE * u32::from(channels) {
            writer.write_sample(0i16).unwrap();
        }
        writer.finalize().unwrap();
        path.to_str().unwrap().to_owned()
    };
    assert!(hosted_reencodes(&write("stereo.wav", 2)));
    assert!(!hosted_reencodes(&write("mono.wav", 1)));
    assert!(hosted_reencodes("/rec/audio.ogg"));
}

#[test]
fn segments_only_when_a_provider_limit_is_exceeded() {
    let source = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_test_wav_samples(source.path(), TARGET_SAMPLE_RATE as usize);
    let path = source.path().to_str().unwrap();
    let size = std::fs::metadata(source.path()).unwrap().len();
    let limit = |max_bytes, max_duration| {
        Some(speech_client::BatchUploadLimit {
            max_bytes,
            max_duration,
        })
    };

    assert_eq!(segment_plan(path, None, None), None);
    assert_eq!(
        segment_plan(path, None, limit(size, Duration::from_secs(60))),
        None
    );
    assert_eq!(
        segment_plan(path, None, limit(size - 1, Duration::from_secs(60))),
        Some(Duration::from_secs(60))
    );
    assert_eq!(
        segment_plan(
            path,
            Some(Duration::from_secs(61)),
            limit(size, Duration::from_secs(60))
        ),
        Some(Duration::from_secs(60))
    );
}

#[test]
fn a_long_takeaway_recording_is_split_instead_of_refused() {
    let source = tempfile::Builder::new().suffix(".mp3").tempfile().unwrap();
    write_test_wav_samples(source.path(), TARGET_SAMPLE_RATE as usize);
    let path = source.path().to_str().unwrap();
    let limit = AdapterKind::Takeaway.batch_upload_limit(None);
    assert_eq!(
        segment_plan(path, Some(Duration::from_secs(30 * 60)), limit),
        None
    );
    assert_eq!(
        segment_plan(path, Some(Duration::from_secs(2 * 60 * 60)), limit),
        Some(Duration::from_secs(60 * 60))
    );
}

#[test]
fn openai_diarize_splits_below_the_shared_openai_duration_cap() {
    let source = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_test_wav_samples(source.path(), TARGET_SAMPLE_RATE as usize);
    let path = source.path().to_str().unwrap();
    let size = std::fs::metadata(source.path()).unwrap().len();
    let diarize = speech_client::AdapterKind::OpenAI
        .batch_upload_limit(Some("gpt-4o-transcribe-diarize"))
        .unwrap();
    let transcribe = speech_client::AdapterKind::OpenAI
        .batch_upload_limit(Some("gpt-4o-transcribe"))
        .unwrap();
    let meeting = Some(Duration::from_secs_f64(1500.012));

    assert!(
        size < transcribe.max_bytes,
        "fixture must be size-eligible so duration is the trigger"
    );
    assert_eq!(
        segment_plan(path, Some(Duration::from_secs(1450)), Some(transcribe)),
        None
    );
    assert_eq!(
        segment_plan(path, Some(Duration::from_secs(1450)), Some(diarize)),
        Some(diarize.max_duration)
    );
    assert_eq!(
        segment_plan(path, meeting, Some(diarize)),
        Some(diarize.max_duration)
    );
    assert!(diarize.max_duration < Duration::from_secs(1400));
}

#[test]
fn merges_segment_transcripts_onto_a_single_timeline() {
    let segment = |transcript: &str, start: f64| Response {
        metadata: serde_json::json!({ "provider": "openrouter" }),
        results: speech_interface::batch::Results {
            channels: vec![speech_interface::batch::Channel {
                alternatives: vec![speech_interface::batch::Alternatives {
                    transcript: transcript.to_string(),
                    confidence: 1.0,
                    words: vec![speech_interface::batch::Word {
                        word: transcript.to_string(),
                        start,
                        end: start + 0.5,
                        confidence: 1.0,
                        channel: 0,
                        speaker: None,
                        punctuated_word: None,
                    }],
                }],
            }],
        },
    };

    let merged = merge_segment_responses(
        vec![segment("first", 1.0), segment("second", 2.0)],
        Duration::from_secs(600),
    );

    let alternative = &merged.results.channels[0].alternatives[0];
    assert_eq!(alternative.transcript, "first second");
    assert_eq!(alternative.words[0].start, 1.0);
    assert_eq!(alternative.words[1].start, 602.0);
    assert_eq!(alternative.words[1].end, 602.5);
    assert_eq!(merged.metadata["provider"], "openrouter");
}

#[test]
fn keeps_diarized_segment_speakers_distinct() {
    let segment = |label: &str, speaker: usize, start: f64| Response {
        metadata: serde_json::json!({
            "speaker_labels": [label],
            "speaker_segments": [{
                "speaker": label,
                "start": start,
                "end": start + 0.5,
            }],
        }),
        results: speech_interface::batch::Results {
            channels: vec![speech_interface::batch::Channel {
                alternatives: vec![speech_interface::batch::Alternatives {
                    transcript: label.to_string(),
                    confidence: 1.0,
                    words: vec![speech_interface::batch::Word {
                        word: label.to_string(),
                        start,
                        end: start + 0.5,
                        confidence: 1.0,
                        channel: 0,
                        speaker: Some(speaker),
                        punctuated_word: None,
                    }],
                }],
            }],
        },
    };

    let merged = merge_segment_responses(
        vec![segment("speaker_a", 0, 1.0), segment("speaker_b", 0, 2.0)],
        Duration::from_secs(600),
    );

    let alternative = &merged.results.channels[0].alternatives[0];
    assert_eq!(alternative.words[0].speaker, Some(0));
    assert_eq!(alternative.words[1].speaker, Some(1));
    assert_eq!(
        merged.metadata["speaker_labels"],
        serde_json::json!(["speaker_a", "speaker_b"])
    );
    assert_eq!(merged.metadata["speaker_segments"][0]["start"], 1.0);
    assert_eq!(merged.metadata["speaker_segments"][1]["start"], 602.0);
}

#[tokio::test]
async fn oversized_audio_is_uploaded_one_segment_at_a_time() {
    SEGMENT_UPLOADS.lock().unwrap().clear();
    let source = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_test_wav_samples(source.path(), TARGET_SAMPLE_RATE as usize * 3);
    let size = std::fs::metadata(source.path()).unwrap().len();

    let params = BatchParams {
        session_id: "segment-test".to_string(),
        provider: super::super::BatchProvider::OpenRouter,
        file_path: source.path().to_string_lossy().into_owned(),
        model: None,
        base_url: "https://openrouter.ai/api/v1".to_string(),
        api_key: "test".to_string(),
        languages: vec![takeaway_language::ISO639::En.into()],
        keywords: vec![],
        num_speakers: None,
        min_speakers: None,
        max_speakers: None,
        known_speakers: vec![],
        trim_pauses: false,
    };

    let output = run_direct_batch::<RecordingAdapter>(
        "recording",
        params,
        speech_interface::ListenParams::default(),
        Some(speech_client::BatchUploadLimit {
            max_bytes: size - 1,
            max_duration: Duration::from_secs(1),
        }),
    )
    .await
    .unwrap();

    let uploads = SEGMENT_UPLOADS.lock().unwrap().clone();
    assert_eq!(uploads.len(), 3, "3s of audio in 1s segments");
    for upload in &uploads {
        assert!(upload.ends_with(".mp3"), "segment was not re-encoded");
        assert!(!std::path::Path::new(upload).exists(), "segment leaked");
    }

    let alternative = &output.response.results.channels[0].alternatives[0];
    assert_eq!(alternative.transcript, "segment 0 segment 1 segment 2");
    assert_eq!(alternative.words[0].start, 0.25);
    assert_eq!(alternative.words[2].start, 2.25);
    assert!(source.path().exists());
}

#[tokio::test]
async fn direct_provider_timeout_cancels_non_responding_request() {
    let request_started = Arc::new(Notify::new());
    let request_cancelled = Arc::new(Notify::new());
    let state = HangingProviderState {
        request_started: request_started.clone(),
        request_cancelled: request_cancelled.clone(),
    };
    let app = Router::new().fallback(hanging_provider).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let audio = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_test_wav(audio.path());
    let params = BatchParams {
        session_id: "timeout-test".to_string(),
        provider: super::super::BatchProvider::OpenAI,
        file_path: audio.path().to_string_lossy().into_owned(),
        model: Some("whisper-1".to_string()),
        base_url: format!("http://{address}/v1"),
        api_key: "test".to_string(),
        languages: vec![takeaway_language::ISO639::En.into()],
        keywords: vec![],
        num_speakers: None,
        min_speakers: None,
        max_speakers: None,
        known_speakers: vec![],
        trim_pauses: false,
    };
    let request = tokio::spawn(run_direct_batch_with_timeout::<HangingHttpAdapter>(
        "hanging-http",
        params,
        speech_interface::ListenParams {
            model: Some("whisper-1".to_string()),
            channels: 1,
            sample_rate: TARGET_SAMPLE_RATE,
            languages: vec![takeaway_language::ISO639::En.into()],
            ..Default::default()
        },
        Duration::from_secs(5),
    ));

    tokio::time::timeout(Duration::from_secs(6), request_started.notified())
        .await
        .expect("provider did not receive the request");
    let error = request
        .await
        .expect("batch task panicked")
        .expect_err("non-responding provider should time out");

    match error {
        crate::Error::BatchFailed(failure) => {
            assert_eq!(failure.code(), crate::BatchErrorCode::TimedOut);
            assert!(matches!(
                failure,
                crate::BatchFailure::DirectRequestTimedOut { .. }
            ));
        }
        other => panic!("unexpected timeout error: {other:?}"),
    }
    tokio::time::timeout(Duration::from_secs(2), request_cancelled.notified())
        .await
        .expect("provider request was not cancelled");

    server.abort();
}

#[tokio::test(start_paused = true)]
async fn rate_limited_direct_request_is_retried_until_it_succeeds() {
    let audio = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_test_wav(audio.path());
    let params = || BatchParams {
        session_id: "rate-limit-test".to_string(),
        provider: super::super::BatchProvider::GoogleGenerativeAi,
        file_path: audio.path().to_string_lossy().into_owned(),
        model: None,
        base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
        api_key: "test".to_string(),
        languages: vec![takeaway_language::ISO639::En.into()],
        keywords: vec![],
        num_speakers: None,
        min_speakers: None,
        max_speakers: None,
        known_speakers: vec![],
        trim_pauses: false,
    };
    let waited = Duration::from_secs(7 * RATE_LIMITED_FAILURES as u64);
    // One after the other in one test: they share the call counter.
    let retried = |ran: (crate::Result<BatchRunOutput>, Duration)| {
        let (output, took) = ran;
        assert_eq!(
            output.unwrap().response.results.channels[0].alternatives[0].transcript,
            "recovered"
        );
        assert_eq!(
            RATE_LIMITED_CALLS.load(std::sync::atomic::Ordering::SeqCst),
            RATE_LIMITED_FAILURES + 1
        );
        assert_eq!(
            took, waited,
            "waits the server's retryDelay before each retry"
        );
    };
    // An own key, and a person's file on the hosted service, wait inside the upload.
    retried(rate_limited_run::<false>(params()).await);
    retried(rate_limited_run::<true>(params()).await);
    // A recorded meeting's piece goes straight back to the retry loop.
    let (output, took) = super::super::MEETING_PIECE
        .scope((), rate_limited_run::<true>(params()))
        .await;
    assert!(output.is_err());
    assert_eq!(
        RATE_LIMITED_CALLS.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(took, Duration::ZERO);
}

async fn rate_limited_run<const HOSTED: bool>(
    params: BatchParams,
) -> (crate::Result<BatchRunOutput>, Duration) {
    RATE_LIMITED_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
    let started = tokio::time::Instant::now();
    let output = run_direct_batch_with_timeout::<RateLimitedAdapter<HOSTED>>(
        "rate-limited",
        params,
        speech_interface::ListenParams::default(),
        DIRECT_BATCH_TIMEOUT_FLOOR,
    )
    .await;
    (output, started.elapsed())
}

#[test]
fn rate_limit_retry_delay_backs_off_and_honors_server_hint() {
    let rate_limited = |body: &str| speech_client::Error::UnexpectedStatus {
        status: reqwest_middleware::reqwest::StatusCode::TOO_MANY_REQUESTS,
        body: body.to_string(),
    };

    assert_eq!(
        rate_limit_retry_delay(&rate_limited("slow down"), 0),
        Some(RATE_LIMIT_BASE_DELAY)
    );
    assert_eq!(
        rate_limit_retry_delay(&rate_limited("slow down"), 1),
        Some(RATE_LIMIT_BASE_DELAY * 2)
    );
    assert_eq!(
        rate_limit_retry_delay(&rate_limited("slow down"), 2),
        Some(RATE_LIMIT_BASE_DELAY * 4)
    );
    assert_eq!(
        rate_limit_retry_delay(&rate_limited("slow down"), 10),
        Some(RATE_LIMIT_MAX_DELAY)
    );
    assert_eq!(
        rate_limit_retry_delay(
            &rate_limited(r#"{"error":{"details":[{"retryDelay":"42.5s"}]}}"#),
            0
        ),
        Some(Duration::from_secs_f64(42.5))
    );
    assert_eq!(
        rate_limit_retry_delay(
            &rate_limited(r#"{"error":{"details":[{"retryDelay":"600s"}]}}"#),
            0
        ),
        Some(RATE_LIMIT_MAX_DELAY)
    );
    assert_eq!(
        rate_limit_retry_delay(
            &speech_client::Error::provider_failure_with_status(
                reqwest_middleware::reqwest::StatusCode::TOO_MANY_REQUESTS,
                "quota",
                true,
            ),
            0
        ),
        Some(RATE_LIMIT_BASE_DELAY)
    );
    assert_eq!(
        rate_limit_retry_delay(
            &speech_client::Error::UnexpectedStatus {
                status: reqwest_middleware::reqwest::StatusCode::BAD_REQUEST,
                body: "rate limit".to_string(),
            },
            0
        ),
        None
    );
    assert_eq!(
        rate_limit_retry_delay(&speech_client::Error::AudioProcessing("429".into()), 0),
        None
    );
}

#[test]
fn parakeet_batch_reads_bounded_contiguous_chunks_from_disk() {
    let file = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    let total_samples = SONIQO_PARAKEET_MAX_CHUNK_SAMPLES * 2 + TARGET_SAMPLE_RATE as usize;
    write_test_wav_samples(file.path(), total_samples);
    let chunks =
        FixedSoniqoFileChunkIterator::new(file, SONIQO_PARAKEET_MAX_CHUNK_SAMPLES).unwrap();
    let mut previous_end = 0usize;
    let mut chunk_count = 0usize;

    for chunk in chunks {
        let chunk = chunk.unwrap();
        assert_eq!(chunk.sample_start, previous_end);
        assert!(chunk.samples.len() <= SONIQO_PARAKEET_MAX_CHUNK_SAMPLES);
        previous_end = chunk.sample_end;
        chunk_count += 1;
    }

    assert_eq!(chunk_count, 3);
    assert_eq!(previous_end, total_samples);
}

#[test]
fn soniqo_chunk_strategy_preserves_each_model_input_contract() {
    for model in [
        takeaway_transcribe_soniqo::SoniqoModel::ParakeetStreaming,
        takeaway_transcribe_soniqo::SoniqoModel::ParakeetBatch,
    ] {
        assert_eq!(
            soniqo_chunk_strategy(model),
            SoniqoChunkStrategy::Fixed {
                max_samples: SONIQO_PARAKEET_MAX_CHUNK_SAMPLES,
            }
        );
    }

    assert_eq!(
        soniqo_chunk_strategy(takeaway_transcribe_soniqo::SoniqoModel::Omnilingual),
        SoniqoChunkStrategy::SpeechAware
    );
}

#[test]
fn channel_spooling_stops_cooperatively_when_cancelled() {
    let source_file = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_test_wav_samples(source_file.path(), TARGET_SAMPLE_RATE as usize);
    let source = takeaway_audio_utils::source_from_path(source_file.path()).unwrap();
    let cancellation_checks = std::cell::Cell::new(0usize);

    let error = resample_audio_to_channel_files_until("source.wav", source, || {
        let current = cancellation_checks.get();
        cancellation_checks.set(current + 1);
        current > 0
    })
    .expect_err("resampling should stop after cancellation");

    assert!(error.contains(LOCAL_BATCH_CANCELLED));
    assert!(cancellation_checks.get() >= 2);
}

#[test]
fn long_exact_speaker_diarization_is_omitted_from_the_plan() {
    assert!(ensure_soniqo_diarization_within_limit(SONIQO_DIARIZATION_MAX_SAMPLES).is_ok());
    let error =
        ensure_soniqo_diarization_within_limit(SONIQO_DIARIZATION_MAX_SAMPLES + 1).unwrap_err();

    assert!(error.contains("10 minutes"));
    assert!(error.contains("without an exact speaker count"));

    let maximum_channel = [SONIQO_DIARIZATION_MAX_SAMPLES];
    assert!(soniqo_diarization_plan_within_limit(
        &maximum_channel,
        Some(2)
    ));
    let long_channel = [SONIQO_DIARIZATION_MAX_SAMPLES + 1];
    assert!(soniqo_diarization_plan_within_limit(&long_channel, None));
    assert!(!soniqo_diarization_plan_within_limit(
        &long_channel,
        Some(2)
    ));
    let long_stereo = [
        SONIQO_DIARIZATION_MAX_SAMPLES + 1,
        SONIQO_DIARIZATION_MAX_SAMPLES + 1,
    ];
    assert!(soniqo_diarization_plan_within_limit(&long_stereo, Some(2)));
    assert!(!soniqo_diarization_plan_within_limit(&long_stereo, Some(3)));
}

#[test]
fn channel_spooling_preserves_channel_order_without_retaining_audio() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&source_path, spec).unwrap();
    for sample in [0.1, 0.9, 0.2, 0.8] {
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();
    let source = takeaway_audio_utils::source_from_path(&source_path).unwrap();

    let channels = resample_audio_to_channel_files(source_path.to_str().unwrap(), source).unwrap();

    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0].sample_count, 2);
    assert_eq!(channels[0].file.path().parent(), Some(directory.path()));
    let read = channels
        .iter()
        .map(|channel| {
            hound::WavReader::open(channel.file.path())
                .unwrap()
                .samples::<f32>()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(read, vec![vec![0.1, 0.2], vec![0.9, 0.8]]);
}

#[test]
fn channel_spooling_discards_effectively_identical_duplicate_channel() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&source_path, spec).unwrap();
    for sample in [0.1, 0.1001, 0.2, 0.2001] {
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();
    let source = takeaway_audio_utils::source_from_path(&source_path).unwrap();

    let channels = resample_audio_to_channel_files(source_path.to_str().unwrap(), source).unwrap();

    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0].sample_count, 2);
}

#[test]
fn channel_spooling_rejects_unsupported_channel_count_before_reading_audio() {
    let source_file = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    let writer = hound::WavWriter::create(
        source_file.path(),
        hound::WavSpec {
            channels: (MAX_LOCAL_BATCH_CHANNELS + 1) as u16,
            sample_rate: TARGET_SAMPLE_RATE,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    writer.finalize().unwrap();
    let source = takeaway_audio_utils::source_from_path(source_file.path()).unwrap();

    let error = match resample_audio_to_channel_files("source.wav", source) {
        Ok(_) => panic!("unsupported channel count should fail"),
        Err(error) => error,
    };

    assert!(error.contains("at most 8 audio channels"));
    assert!(error.contains("declares 9"));
}

#[test]
fn direct_mic_gate_rejects_only_quiet_chunks() {
    assert!(audio_rms(&[0.0007; 100]) < SONIQO_DIRECT_MIC_MIN_RMS);
    assert!(audio_rms(&[0.0009; 100]) >= SONIQO_DIRECT_MIC_MIN_RMS);
}

#[test]
fn parakeet_batch_window_bounds_force_coreml_shape_3000() {
    let minimum_mel_frames = TARGET_SAMPLE_RATE as usize * 20 / 160 + 1;
    let maximum_mel_frames = SONIQO_PARAKEET_MAX_CHUNK_SAMPLES / 160 + 1;

    assert!(minimum_mel_frames > 2000);
    assert!(maximum_mel_frames <= 3000);
}

#[test]
fn soniqo_language_hint_uses_base_language_code() {
    assert_eq!(soniqo_language_hint(Some("de-DE")).as_deref(), Some("de"));
    assert_eq!(soniqo_language_hint(Some("en_US")).as_deref(), Some("en"));
    assert_eq!(soniqo_language_hint(Some(" fr ")).as_deref(), Some("fr"));
    assert_eq!(soniqo_language_hint(Some("")).as_deref(), None);
    assert_eq!(soniqo_language_hint(None).as_deref(), None);
}

#[test]
fn soniqo_diarization_uses_remote_count_for_system_channel() {
    assert_eq!(soniqo_diarization_speaker_count(Some(3), 2, 0), None);
    assert_eq!(soniqo_diarization_speaker_count(Some(3), 2, 1), Some(2));
}

#[test]
fn soniqo_diarization_uses_total_count_for_mono_audio() {
    assert_eq!(soniqo_diarization_speaker_count(Some(2), 1, 0), Some(2));
    assert_eq!(soniqo_diarization_speaker_count(Some(1), 1, 0), None);
    assert_eq!(soniqo_diarization_speaker_count(None, 1, 0), None);
}

#[test]
fn soniqo_progress_starts_after_chunk_planning() {
    assert_eq!(soniqo_batch_progress(0, 10), SONIQO_PROGRESS_PLANNED);
    assert_eq!(soniqo_batch_progress(0, 0), SONIQO_PROGRESS_PLANNED);
}

#[test]
fn soniqo_progress_caps_before_completion() {
    assert!((soniqo_batch_progress(5, 10) - 0.5).abs() < 1e-9);
    assert_eq!(soniqo_batch_progress(10, 10), SONIQO_PROGRESS_MAX);
    assert_eq!(soniqo_batch_progress(11, 10), SONIQO_PROGRESS_MAX);
}

#[test]
fn collect_soniqo_channel_transcripts_keeps_channel_slots() {
    let transcripts = collect_soniqo_channel_transcripts([
        Ok(takeaway_transcribe_soniqo::FileTranscript::new(
            "hello".to_string(),
            1.0,
        )),
        Err("native chunk failed".to_string()),
    ])
    .unwrap();

    assert_eq!(transcripts.len(), 2);
    assert_eq!(transcripts[0].text, "hello");
    assert_eq!(transcripts[1].text, "");
}

#[test]
fn collect_soniqo_channel_transcripts_preserves_later_channel_index() {
    let transcripts = collect_soniqo_channel_transcripts([
        Err("first failed".to_string()),
        Ok(takeaway_transcribe_soniqo::FileTranscript::new(
            "system audio".to_string(),
            1.0,
        )),
    ])
    .unwrap();

    let response = takeaway_transcribe_soniqo::batch_response_from_channels(
        takeaway_transcribe_soniqo::SoniqoModel::ParakeetBatch,
        transcripts,
    );
    let alternative = &response.results.channels[1].alternatives[0];

    assert_eq!(response.results.channels.len(), 2);
    assert_eq!(response.results.channels[0].alternatives[0].transcript, "");
    assert_eq!(alternative.transcript, "system audio");
    assert_eq!(alternative.words[0].channel, 1);
}

#[test]
fn collect_soniqo_channel_transcripts_errors_when_all_channels_fail() {
    let error = collect_soniqo_channel_transcripts([
        Err("first failed".to_string()),
        Err("second failed".to_string()),
    ])
    .unwrap_err();

    assert_eq!(error, "Soniqo failed to transcribe all 2 audio channel(s).");
}

static CHANNEL_UPLOADS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn take_channel_uploads(key: &str) -> Vec<String> {
    CHANNEL_UPLOADS
        .lock()
        .unwrap()
        .remove(key)
        .unwrap_or_default()
}

/// Answers with the level of the uploaded mono file, so a test can tell which
/// recorded channel each upload carried.
#[derive(Clone, Default)]
struct ChannelLevelAdapter;

impl BatchSttAdapter for ChannelLevelAdapter {
    fn provider_name(&self) -> &'static str {
        "channel-level"
    }

    fn is_supported_languages(
        &self,
        _languages: &[takeaway_language::Language],
        _model: Option<&str>,
    ) -> bool {
        true
    }

    fn transcribe_file<'a, P: AsRef<Path> + Send + 'a>(
        &'a self,
        _client: &'a reqwest_middleware::ClientWithMiddleware,
        _api_base: &'a str,
        api_key: &'a str,
        params: &'a speech_interface::ListenParams,
        file_path: P,
    ) -> Pin<
        Box<dyn Future<Output = std::result::Result<Response, speech_client::Error>> + Send + 'a>,
    > {
        let path = file_path.as_ref().to_path_buf();
        let upload_key = api_key.to_string();
        let channels = params.channels;
        Box::pin(async move {
            let mut reader = hound::WavReader::open(&path).unwrap();
            assert_eq!(reader.spec().channels, 1, "each upload must be mono");
            assert_eq!(channels, 1, "listen params must describe a mono upload");
            let samples: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
            let level = samples.iter().sum::<f32>() / samples.len().max(1) as f32;
            let label = if level > 0.0 { "mic" } else { "system" };
            CHANNEL_UPLOADS
                .lock()
                .unwrap()
                .entry(upload_key)
                .or_default()
                .push(path.to_string_lossy().into_owned());

            Ok(Response {
                metadata: serde_json::json!({ "provider": "channel-level" }),
                results: speech_interface::batch::Results {
                    channels: vec![speech_interface::batch::Channel {
                        alternatives: vec![speech_interface::batch::Alternatives {
                            transcript: label.to_string(),
                            confidence: 1.0,
                            words: vec![speech_interface::batch::Word {
                                word: label.to_string(),
                                start: 0.25,
                                end: 0.75,
                                confidence: 1.0,
                                channel: 0,
                                speaker: None,
                                punctuated_word: None,
                            }],
                        }],
                    }],
                },
            })
        })
    }
}

fn write_stereo_test_wav(path: &Path, samples: usize, mic: f32, system: f32) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for _ in 0..samples {
        writer.write_sample(mic).unwrap();
        writer.write_sample(system).unwrap();
    }
    writer.finalize().unwrap();
}

#[test]
fn only_downmixing_providers_upload_channels_separately() {
    use speech_client::AdapterKind;

    for kind in [AdapterKind::Groq, AdapterKind::Together] {
        assert!(uploads_channels_separately(kind, 2), "{kind} should split");
        assert!(
            !uploads_channels_separately(kind, 1),
            "{kind} mono must not split"
        );
    }
    for kind in [
        // May diarize itself, so its labels must keep the hosted post-pass.
        AdapterKind::OpenRouter,
        // May answer with text but no word timings to diarize.
        AdapterKind::SiliconFlow,
        AdapterKind::Zai,
    ] {
        assert!(
            !uploads_channels_separately(kind, 2),
            "{kind} keeps the mixed upload"
        );
    }
}

/// 10 s stereo: a silent mic, and remote speech only in a short burst. The
/// mean channel difference stays under the local collapse threshold.
fn write_sparse_remote_speech_wav(path: &Path) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    let total = TARGET_SAMPLE_RATE as usize * 10;
    let burst = TARGET_SAMPLE_RATE as usize / 5;
    for index in 0..total {
        let remote = if index < burst {
            if index % 2 == 0 { 0.02 } else { -0.02 }
        } else {
            0.0
        };
        writer.write_sample(0.0f32).unwrap();
        writer.write_sample(remote).unwrap();
    }
    writer.finalize().unwrap();
}

#[test]
fn hosted_split_keeps_sparse_remote_channel() {
    let source = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_sparse_remote_speech_wav(source.path());
    let path = source.path().to_str().unwrap();

    let local = resample_audio_to_channel_files_with(
        path,
        takeaway_audio_utils::source_from_path(path).unwrap(),
        || false,
        ChannelCollapse::MeanDifference,
    )
    .unwrap();
    assert_eq!(local.len(), 1, "local heuristic collapses this recording");

    let hosted = resample_audio_to_channel_files_with(
        path,
        takeaway_audio_utils::source_from_path(path).unwrap(),
        || false,
        ChannelCollapse::Identical,
    )
    .unwrap();
    assert_eq!(hosted.len(), 2, "remote speech must not be dropped");
}

#[test]
fn hosted_split_keeps_distinct_speech_under_shared_audio() {
    // Both channels carry the same loud audio (speaker bleed into the mic);
    // only channel 1 adds a short quiet burst of its own.
    let source = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(source.path(), spec).unwrap();
    let total = TARGET_SAMPLE_RATE as usize * 10;
    let burst = TARGET_SAMPLE_RATE as usize / 5;
    for index in 0..total {
        let shared = if index % 2 == 0 { 0.5 } else { -0.5 };
        let extra = if index < burst { 0.005 } else { 0.0 };
        writer.write_sample(shared).unwrap();
        writer.write_sample(shared + extra).unwrap();
    }
    writer.finalize().unwrap();
    let path = source.path().to_str().unwrap();

    let files = resample_audio_to_channel_files_with(
        path,
        takeaway_audio_utils::source_from_path(path).unwrap(),
        || false,
        ChannelCollapse::Identical,
    )
    .unwrap();
    assert_eq!(files.len(), 2, "distinct remote speech must not be dropped");
}

#[test]
fn hosted_split_collapses_duplicated_channels() {
    let source = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_stereo_test_wav(source.path(), TARGET_SAMPLE_RATE as usize, 0.25, 0.25);
    let path = source.path().to_str().unwrap();

    let files = resample_audio_to_channel_files_with(
        path,
        takeaway_audio_utils::source_from_path(path).unwrap(),
        || false,
        ChannelCollapse::Identical,
    )
    .unwrap();
    assert_eq!(
        files.len(),
        1,
        "a mono capture stored as stereo uploads once"
    );
}

#[test]
fn merges_channel_responses_onto_their_recorded_channels() {
    let response = |text: &str, speaker: Option<usize>, channel: i32| Response {
        metadata: serde_json::json!({ "provider": "groq" }),
        results: speech_interface::batch::Results {
            channels: vec![speech_interface::batch::Channel {
                alternatives: vec![speech_interface::batch::Alternatives {
                    transcript: text.to_string(),
                    confidence: 0.9,
                    words: vec![
                        speech_interface::batch::Word {
                            word: format!("{text}-late"),
                            start: 2.0,
                            end: 2.5,
                            confidence: 1.0,
                            channel,
                            speaker,
                            punctuated_word: None,
                        },
                        speech_interface::batch::Word {
                            word: format!("{text}-early"),
                            start: 1.0,
                            end: 1.5,
                            confidence: 1.0,
                            channel,
                            speaker,
                            punctuated_word: None,
                        },
                    ],
                }],
            }],
        },
    };

    let merged = merge_channel_responses(vec![
        response("mic", None, 0),
        // A diarizing provider reports the mixed-capture channel.
        response("system", Some(1), 2),
    ]);

    assert_eq!(merged.results.channels.len(), 2);
    assert_eq!(merged.metadata["provider"], "groq");
    assert_eq!(merged.metadata[CHANNEL_SPLIT_METADATA_KEY], true);
    for (index, expected) in ["mic", "system"].into_iter().enumerate() {
        let alternative = &merged.results.channels[index].alternatives[0];
        assert_eq!(alternative.transcript, expected);
        assert_eq!(alternative.words[0].word, format!("{expected}-early"));
        assert!(
            alternative
                .words
                .iter()
                .all(|word| word.channel == index as i32)
        );
    }
    assert_eq!(
        merged.results.channels[1].alternatives[0].words[0].speaker,
        Some(1)
    );
}

#[tokio::test]
async fn stereo_recording_is_uploaded_one_channel_at_a_time() {
    let upload_key = "stereo-recording-one-channel-at-a-time";
    let _ = take_channel_uploads(upload_key);
    let source = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_stereo_test_wav(source.path(), TARGET_SAMPLE_RATE as usize, 0.25, -0.5);

    let params = BatchParams {
        session_id: "channel-split-test".to_string(),
        provider: super::super::BatchProvider::Groq,
        file_path: source.path().to_string_lossy().into_owned(),
        model: None,
        base_url: "https://api.groq.com/openai/v1".to_string(),
        api_key: upload_key.to_string(),
        languages: vec![takeaway_language::ISO639::En.into()],
        keywords: vec![],
        num_speakers: None,
        min_speakers: None,
        max_speakers: None,
        known_speakers: vec![],
        trim_pauses: false,
    };
    let listen_params = speech_interface::ListenParams {
        channels: 2,
        ..Default::default()
    };

    let output = run_channel_split_batch::<ChannelLevelAdapter>(
        Arc::new(super::super::test_fixtures::NeverCancelled),
        "channel-level",
        params,
        listen_params,
        None,
    )
    .await
    .unwrap();

    let uploads = take_channel_uploads(upload_key);
    assert_eq!(uploads.len(), 2, "one upload per recorded channel");
    for upload in &uploads {
        assert!(!Path::new(upload).exists(), "channel file leaked");
    }

    let channels = &output.response.results.channels;
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0].alternatives[0].transcript, "mic");
    assert_eq!(channels[1].alternatives[0].transcript, "system");
    assert_eq!(channels[1].alternatives[0].words[0].channel, 1);
    assert!(source.path().exists());
}

#[tokio::test]
async fn channel_split_stops_before_uploading_when_cancelled() {
    struct AlwaysCancelled;
    impl crate::BatchRuntime for AlwaysCancelled {
        fn emit(&self, _event: crate::BatchEvent) {}
        fn is_cancelled(&self) -> bool {
            true
        }
    }

    let upload_key = "channel-split-cancel-before-upload";
    let _ = take_channel_uploads(upload_key);
    let source = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_stereo_test_wav(source.path(), TARGET_SAMPLE_RATE as usize, 0.25, -0.5);

    let params = BatchParams {
        session_id: "channel-split-cancel-test".to_string(),
        provider: super::super::BatchProvider::Groq,
        file_path: source.path().to_string_lossy().into_owned(),
        model: None,
        base_url: "https://api.groq.com/openai/v1".to_string(),
        api_key: upload_key.to_string(),
        languages: vec![takeaway_language::ISO639::En.into()],
        keywords: vec![],
        num_speakers: None,
        min_speakers: None,
        max_speakers: None,
        known_speakers: vec![],
        trim_pauses: false,
    };
    let listen_params = speech_interface::ListenParams {
        channels: 2,
        ..Default::default()
    };

    let err = run_channel_split_batch::<ChannelLevelAdapter>(
        Arc::new(AlwaysCancelled),
        "channel-level",
        params,
        listen_params,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains(LOCAL_BATCH_CANCELLED),
        "expected cancellation error, got {err}"
    );
    assert!(
        take_channel_uploads(upload_key).is_empty(),
        "cancelled channel split must not upload any channel"
    );
}

#[tokio::test]
async fn channel_split_drop_aborts_in_flight_split_and_cleans_up_temp_files() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct GateFirstSplitBlock {
        calls: Arc<AtomicUsize>,
        entered_split: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        release_after_drop: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        finished: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    impl crate::BatchRuntime for GateFirstSplitBlock {
        fn emit(&self, _event: crate::BatchEvent) {}
        fn is_cancelled(&self) -> bool {
            let call_num = self.calls.fetch_add(1, Ordering::AcqRel) + 1;
            // Call 1: pre-open check, Call 2: pre-resample check, Call 3: first resampled block.
            if call_num == 3 {
                if let Some(tx) = self.entered_split.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release_after_drop.lock().unwrap().take() {
                    let _ = rx.recv();
                }
            }
            false
        }
    }

    impl Drop for GateFirstSplitBlock {
        fn drop(&mut self) {
            if let Some(tx) = self.finished.lock().unwrap().take() {
                let _ = tx.send(());
            }
        }
    }

    let upload_key = "channel-split-drop-in-flight";
    let _ = take_channel_uploads(upload_key);
    let temp_dir = tempfile::tempdir().unwrap();
    let source_path = temp_dir.path().join("stereo.wav");
    write_stereo_test_wav(&source_path, TARGET_SAMPLE_RATE as usize, 0.25, -0.5);

    let calls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let runtime = Arc::new(GateFirstSplitBlock {
        calls: calls.clone(),
        entered_split: Mutex::new(Some(entered_tx)),
        release_after_drop: Mutex::new(Some(release_rx)),
        finished: Mutex::new(Some(finished_tx)),
    });

    let params = BatchParams {
        session_id: "channel-split-drop-test".to_string(),
        provider: super::super::BatchProvider::Groq,
        file_path: source_path.to_string_lossy().into_owned(),
        model: None,
        base_url: "https://api.groq.com/openai/v1".to_string(),
        api_key: upload_key.to_string(),
        languages: vec![takeaway_language::ISO639::En.into()],
        keywords: vec![],
        num_speakers: None,
        min_speakers: None,
        max_speakers: None,
        known_speakers: vec![],
        trim_pauses: false,
    };
    let listen_params = speech_interface::ListenParams {
        channels: 2,
        ..Default::default()
    };

    let mut fut = Box::pin(run_channel_split_batch::<ChannelLevelAdapter>(
        runtime,
        "channel-level",
        params,
        listen_params,
        None,
    ));

    tokio::select! {
        biased;
        result = &mut fut => panic!("channel split completed before drop: {result:?}"),
        _ = entered_rx => {}
    }

    // Dropping the future must flip CancelOnDrop so the blocking split stops on this block.
    drop(fut);
    release_tx.send(()).unwrap();

    tokio::time::timeout(Duration::from_secs(5), finished_rx)
        .await
        .expect("blocking split task should exit promptly after drop")
        .unwrap();

    assert_eq!(
        calls.load(Ordering::Acquire),
        3,
        "CancelOnDrop must abort on the first in-flight block instead of finishing all blocks"
    );
    assert!(
        take_channel_uploads(upload_key).is_empty(),
        "dropped channel split must not upload any channel"
    );
    let remaining: Vec<std::path::PathBuf> = std::fs::read_dir(temp_dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(
        remaining,
        vec![source_path],
        "aborted split must clean up temporary channel files"
    );
}

#[derive(Clone, Default)]
struct NamingProxy {
    names: Arc<std::sync::Mutex<Vec<String>>>,
}

/// Plays the hosted API: notes each piece's name, never answers the first, answers the rest.
async fn naming_proxy(
    State(state): State<NamingProxy>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let first = {
        let mut names = state.names.lock().unwrap();
        let name = headers
            .get("x-takeaway-chunk")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        names.push(name.to_owned());
        names.len() == 1
    };
    if first {
        pending::<()>().await;
    }
    axum::Json(serde_json::json!({ "metadata": {}, "results": { "channels": [] } })).into_response()
}

#[tokio::test]
async fn a_hosted_piece_retried_after_a_timeout_carries_the_same_name() {
    let state = NamingProxy::default();
    let app = Router::new()
        .fallback(naming_proxy)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let audio = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_test_wav(audio.path());
    let params = BatchParams {
        session_id: "timeout-test".to_string(),
        provider: super::super::BatchProvider::Takeaway,
        file_path: audio.path().to_string_lossy().into_owned(),
        model: None,
        base_url: format!("http://{address}/stt"),
        api_key: "test".to_string(),
        languages: vec![],
        keywords: vec![],
        num_speakers: None,
        min_speakers: None,
        max_speakers: None,
        known_speakers: vec![],
        trim_pauses: false,
    };
    let attempt = || {
        run_direct_batch_with_timeout::<speech_client::TakeawayAdapter>(
            "takeaway",
            params.clone(),
            speech_interface::ListenParams::default(),
            Duration::from_secs(1),
        )
    };
    assert!(attempt().await.is_err(), "the first try times out");
    attempt().await.unwrap();
    let names = state.names.lock().unwrap().clone();
    assert_eq!(names.len(), 2);
    assert!(names[0].starts_with("chunk_timeout-test_"), "{names:?}");
    assert_eq!(names[0], names[1]);
    server.abort();
}

#[test]
fn only_the_takeaway_adapter_is_hosted_by_its_type() {
    use speech_client::{BatchSttAdapter, DeepgramAdapter, TakeawayAdapter};
    let dir = tempfile::tempdir().unwrap();
    let stereo = dir.path().join("stereo.ogg");
    std::fs::write(&stereo, b"not read").unwrap();
    let limit = speech_client::AdapterKind::Takeaway.batch_upload_limit(None);
    let path = stereo.to_str().unwrap();
    const _: () = assert!(TakeawayAdapter::HOSTED && !DeepgramAdapter::HOSTED);
    assert!(super::hosted::segments::<TakeawayAdapter>(path, limit).is_some());
    assert!(super::hosted::segments::<DeepgramAdapter>(path, limit).is_none());
}

#[derive(Clone, Default)]
struct KeepingProxy {
    /// Each request's piece name and whether it asked to retranscribe.
    seen: Arc<std::sync::Mutex<Vec<(String, bool)>>>,
    /// Requests to answer with a 502, by their order.
    fail: Arc<std::sync::Mutex<Vec<usize>>>,
}

async fn keeping_proxy(
    State(state): State<KeepingProxy>,
    headers: axum::http::HeaderMap,
    // Read whole, as a server does, so the client never writes into a closed socket.
    _body: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let index = {
        let mut seen = state.seen.lock().unwrap();
        seen.push((
            header("x-takeaway-chunk").unwrap_or_default(),
            header("x-takeaway-retranscribe").as_deref() == Some("1"),
        ));
        seen.len() - 1
    };
    if state.fail.lock().unwrap().contains(&index) {
        return (StatusCode::BAD_GATEWAY, r#"{"kind":"provider_down"}"#).into_response();
    }
    axum::Json(serde_json::json!({ "metadata": {}, "results": { "channels": [] } })).into_response()
}

async fn serve_keeping_proxy(state: KeepingProxy) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new().fallback(keeping_proxy).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}/stt"), server)
}

fn hosted_params(base_url: String, file_path: &Path) -> BatchParams {
    BatchParams {
        session_id: "keep-test".to_string(),
        provider: super::super::BatchProvider::Takeaway,
        file_path: file_path.to_string_lossy().into_owned(),
        model: None,
        base_url,
        api_key: "test".to_string(),
        languages: vec![],
        keywords: vec![],
        num_speakers: None,
        min_speakers: None,
        max_speakers: None,
        known_speakers: vec![],
        trim_pauses: false,
    }
}

/// Three seconds of a rising tone, so no two one-second segments are the same bytes (identical
/// audio shares a name).
fn rising_tone(audio: &Path) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(audio, spec).unwrap();
    for i in 0..TARGET_SAMPLE_RATE * 3 {
        let pitch = 200.0 + i as f32 / 100.0;
        let t = i as f32 / TARGET_SAMPLE_RATE as f32;
        writer
            .write_sample((8000.0 * (t * pitch * std::f32::consts::TAU).sin()) as i16)
            .unwrap();
    }
    writer.finalize().unwrap();
}

#[tokio::test]
async fn a_retranscribe_that_fails_part_way_bills_its_finished_segments_once() {
    // The retry after the failed Retranscribe: another Retranscribe, then a plain retry.
    for again in [true, false] {
        let state = KeepingProxy::default();
        let (base, server) = serve_keeping_proxy(state.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("audio.wav");
        rising_tone(&audio);
        let run = |retranscribe: bool| {
            let run = super::direct::run_segmented_batch::<speech_client::TakeawayAdapter>(
                "takeaway",
                hosted_params(base.clone(), &audio),
                speech_interface::ListenParams::default(),
                Duration::from_secs(1),
                Duration::from_secs(30),
            );
            async move {
                match retranscribe {
                    true => super::super::RETRANSCRIBE.scope(true, run).await,
                    false => run.await,
                }
            }
        };
        // A plain run stops at segment 2, leaving segment 1's old transcript kept.
        state.fail.lock().unwrap().push(1);
        assert!(run(false).await.is_err());
        // The Retranscribe sends all three as new work, and segment 3 fails once.
        state.fail.lock().unwrap().push(4);
        assert!(run(true).await.is_err());
        run(again).await.unwrap();
        let seen = state.seen.lock().unwrap().clone();
        let names: Vec<&str> = seen.iter().map(|(name, _)| name.as_str()).collect();
        let fresh: Vec<bool> = seen.iter().map(|(_, fresh)| *fresh).collect();
        assert_eq!(names.len(), 6, "{seen:?}");
        assert_eq!(fresh[..5], [false, false, true, true, true], "{seen:?}");
        assert_eq!((names[2], names[3]), (names[0], names[1]));
        // Only segment 3 goes again; segments 1 and 2 were billed once by the Retranscribe.
        assert_eq!((names[5], fresh[5]), (names[4], again), "{seen:?}");
        assert!(!dir.path().join("audio.wav.kept").exists());
        server.abort();
    }
}

#[tokio::test]
async fn a_retried_hosted_recording_never_sends_a_segment_that_already_came_back() {
    let state = KeepingProxy::default();
    // The second segment fails the first time round.
    state.fail.lock().unwrap().push(1);
    let (base, server) = serve_keeping_proxy(state.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    rising_tone(&audio);
    let run = || {
        super::direct::run_segmented_batch::<speech_client::TakeawayAdapter>(
            "takeaway",
            hosted_params(base.clone(), &audio),
            speech_interface::ListenParams::default(),
            Duration::from_secs(1),
            Duration::from_secs(30),
        )
    };
    let first = run().await;
    assert!(first.is_err(), "{:?}", state.seen.lock().unwrap());
    run().await.unwrap();
    let names: Vec<String> = state
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|(n, _)| n.clone())
        .collect();
    // First pass: segment 1, segment 2 (failed). Retry: segment 2, segment 3 only.
    assert_eq!(names.len(), 4, "{names:?}");
    assert_eq!(names[1], names[2]);
    assert_eq!(names.iter().filter(|name| **name == names[0]).count(), 1);
    assert!(!dir.path().join("audio.wav.kept").exists());
    server.abort();
}

#[tokio::test]
async fn a_signed_out_hosted_answer_says_sign_in_and_keeps_its_kind() {
    let app = Router::new()
        .fallback(|_body: axum::body::Bytes| async { (StatusCode::UNAUTHORIZED, "sign in again") });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    write_test_wav_samples(&audio, TARGET_SAMPLE_RATE as usize);
    let error = run_direct_batch_with_timeout::<speech_client::TakeawayAdapter>(
        "takeaway",
        hosted_params(format!("http://{address}/stt"), &audio),
        speech_interface::ListenParams::default(),
        Duration::from_secs(30),
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.transcription_kind(),
        speech_client::TranscriptionErrorKind::SignedOut
    );
    let words = error.to_string();
    assert!(words.contains("Sign in to continue."), "{words}");
    assert!(!words.contains("API key"), "{words}");
    server.abort();
}

#[tokio::test]
async fn each_hosted_segment_goes_with_a_fresh_token() {
    let tokens = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = tokens.clone();
    let app = Router::new().fallback(
        move |headers: axum::http::HeaderMap, _body: axum::body::Bytes| {
            let seen = seen.clone();
            async move {
                // No device identifier goes to the hosted API: nothing reads one (O27).
                assert!(!headers.contains_key("x-device-fingerprint"));
                seen.lock().unwrap().push(
                    headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned(),
                );
                axum::Json(serde_json::json!({ "metadata": {}, "results": { "channels": [] } }))
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    rising_tone(&audio);
    let issued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let source: super::super::TokenSource = Arc::new(move |_| {
        let n = issued.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move { speech_client::Renewal::Token(format!("fresh-{n}")) })
    });
    super::super::FRESH_TOKEN
        .scope(
            source,
            super::direct::run_segmented_batch::<speech_client::TakeawayAdapter>(
                "takeaway",
                hosted_params(format!("http://{address}/stt"), &audio),
                speech_interface::ListenParams::default(),
                Duration::from_secs(1),
                Duration::from_secs(30),
            ),
        )
        .await
        .unwrap();
    // Three one-second segments, each sent with its own token, never the run's first one.
    let tokens = tokens.lock().unwrap().clone();
    assert_eq!(
        tokens
            .iter()
            .filter(|t| t.starts_with("Bearer fresh-"))
            .count(),
        tokens.len(),
        "{tokens:?}"
    );
    let distinct: std::collections::HashSet<_> = tokens.iter().collect();
    assert_eq!(distinct.len(), 3, "{tokens:?}");
    server.abort();
}

#[tokio::test]
async fn kept_segments_ask_for_no_token() {
    let state = KeepingProxy::default();
    state.fail.lock().unwrap().push(1);
    let (base, server) = serve_keeping_proxy(state.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    rising_tone(&audio);
    let issued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = issued.clone();
    let source: super::super::TokenSource = Arc::new(move |_| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { speech_client::Renewal::Token("fresh".to_owned()) })
    });
    let run = || {
        super::super::FRESH_TOKEN.scope(
            source.clone(),
            super::direct::run_segmented_batch::<speech_client::TakeawayAdapter>(
                "takeaway",
                hosted_params(base.clone(), &audio),
                speech_interface::ListenParams::default(),
                Duration::from_secs(1),
                Duration::from_secs(30),
            ),
        )
    };
    // Segment 2 fails: two segments asked for a token.
    assert!(run().await.is_err());
    assert_eq!(issued.load(std::sync::atomic::Ordering::SeqCst), 2);
    // The retry keeps segment 1, so only segments 2 and 3 ask.
    run().await.unwrap();
    assert_eq!(issued.load(std::sync::atomic::Ordering::SeqCst), 4);
    server.abort();
}

#[tokio::test]
async fn a_retranscribe_asks_the_hosted_api_for_new_work_and_starts_from_no_kept_segments() {
    let state = KeepingProxy::default();
    let (base, server) = serve_keeping_proxy(state.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    write_test_wav_samples(&audio, TARGET_SAMPLE_RATE as usize);
    let plain = run_direct_batch_with_timeout::<speech_client::TakeawayAdapter>(
        "takeaway",
        hosted_params(base.clone(), &audio),
        speech_interface::ListenParams::default(),
        Duration::from_secs(30),
    );
    plain.await.unwrap();
    let again = super::super::RETRANSCRIBE.scope(
        true,
        run_direct_batch_with_timeout::<speech_client::TakeawayAdapter>(
            "takeaway",
            hosted_params(base, &audio),
            speech_interface::ListenParams::default(),
            Duration::from_secs(30),
        ),
    );
    again.await.unwrap();
    let seen = state.seen.lock().unwrap().clone();
    assert_eq!(
        seen.iter().map(|(_, again)| *again).collect::<Vec<_>>(),
        [false, true]
    );
    assert_eq!(seen[0].0, seen[1].0);
    server.abort();
}

/// Two seconds of tone, six seconds of exact silence (a pause), two more seconds of tone.
fn paused_tone(audio: &Path) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(audio, spec).unwrap();
    let rate = TARGET_SAMPLE_RATE;
    for i in 0..rate * 10 {
        let paused = (rate * 2..rate * 8).contains(&i);
        let t = i as f32 / rate as f32;
        let sample = if paused {
            0
        } else {
            (8000.0 * (t * 440.0 * std::f32::consts::TAU).sin()) as i16
        };
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();
}

#[tokio::test]
async fn a_paused_recording_uploads_without_its_paused_minutes_and_keeps_its_clock() {
    use takeaway_audio_utils::Source;
    let bodies = Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let seen = bodies.clone();
    let app = Router::new().fallback(move |body: axum::body::Bytes| {
        let seen = seen.clone();
        async move {
            seen.lock().unwrap().push(body.to_vec());
            // One word half a second into whatever piece it was sent.
            axum::Json(serde_json::json!({
                "metadata": {},
                "results": { "channels": [{ "alternatives": [{
                    "transcript": "word",
                    "confidence": 1.0,
                    "words": [{ "word": "word", "start": 0.5, "end": 1.0, "confidence": 1.0, "channel": 0 }]
                }]}]}
            }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    paused_tone(&audio);
    let mut params = hosted_params(format!("http://{address}/stt"), &audio);
    params.trim_pauses = true;

    let output = super::direct::run_direct_batch::<speech_client::TakeawayAdapter>(
        "takeaway",
        params,
        speech_interface::ListenParams::default(),
        None,
    )
    .await
    .unwrap();

    let uploaded: f64 = bodies
        .lock()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(index, body)| {
            let path = dir.path().join(format!("sent-{index}.mp3"));
            std::fs::write(&path, body).unwrap();
            let source = takeaway_audio_utils::source_from_path(&path).unwrap();
            let rate = f64::from(u32::from(source.sample_rate()));
            let channels = usize::from(u16::from(source.channels())).max(1);
            takeaway_audio_utils::mono_frames(source, channels).count() as f64 / rate
        })
        .sum();
    assert!(
        uploaded < 4.5,
        "paused seconds were uploaded: {uploaded}s of 10s"
    );
    let starts: Vec<f64> = output.response.results.channels[0].alternatives[0]
        .words
        .iter()
        .map(|word| word.start)
        .collect();
    assert_eq!(starts.len(), 2);
    assert!((starts[0] - 0.5).abs() < 1e-3, "{starts:?}");
    assert!(
        (starts[1] - 8.5).abs() < 1e-3,
        "after the pause, on the recording's clock: {starts:?}"
    );
    server.abort();
}

#[tokio::test]
async fn another_services_refused_key_never_reads_as_signed_out() {
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        let app = Router::new().fallback(move || async move { status });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let audio = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
        write_test_wav(audio.path());
        let error = run_direct_batch_with_timeout::<speech_client::DeepgramAdapter>(
            "deepgram",
            hosted_params(format!("http://{address}/v1"), audio.path()),
            speech_interface::ListenParams::default(),
            Duration::from_secs(5),
        )
        .await
        .expect_err("the key was refused");
        assert_eq!(
            error.transcription_kind(),
            speech_client::TranscriptionErrorKind::Other,
            "{status}"
        );
        server.abort();
    }
}
