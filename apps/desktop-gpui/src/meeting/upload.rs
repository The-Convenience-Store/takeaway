//! Audio and transcript file flows. Uploaded or dropped audio
//! is imported into the session folder and batch-transcribed with the configured provider,
//! replacing the session's transcript; subtitle files import as a transcript; a recording can be
//! re-transcribed, shown in its folder or deleted.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use desktop_runtime::{
    CancellationToken, Result, RuntimeHandle, ServiceError, SessionId, TranscriptionErrorKind,
};
use futures::{
    StreamExt,
    channel::mpsc,
    future::{BoxFuture, LocalBoxFuture},
};
use gpui::{
    App, AppContext, Bounds, Context, Entity, EventEmitter, ExternalPaths, Global, IntoElement,
    SharedString, Window, canvas, div, point, prelude::*, px, size, svg,
};
use serde_json::{Value, json};
use speech_interface::batch::Response;
use takeaway_listener2_core::{BatchEvent, BatchParams, BatchRuntime, run_batch};
use takeaway_transcript::{
    BatchRefinementOutcome, BatchRefinementRequest, BatchRefinementSource,
    BatchTranscriptPromotion, StoredLiveTranscriptDelta, StoredSpeakerHint, StoredTranscriptWord,
};

use super::config::{self, ProviderServices, normalize_keywords};
use super::model::{Retention, failure};
use super::playback::Command;
use super::retention::{Activities, session_directory};
use super::{MeetingServices, store::statement};
use crate::application::toasts;
use crate::platform::dialogs::{DialogAdapter, FileFilter, NativePicker, Picker};
use crate::ui::theme::{MEDIUM, Theme, radius};

pub const AUDIO_EXTENSIONS: [&str; 9] = [
    "wav", "mp3", "ogg", "opus", "mp4", "m4a", "flac", "webm", "aac",
];
const TRANSCRIPT_EXTENSIONS: [&str; 2] = ["vtt", "srt"];
const EMPTY_TRANSCRIPT: &str = "No speech was detected in the audio.";
const INCOMPLETE_TRANSCRIPT: &str = "The new transcription returned much less text. Your saved transcript and recording were kept. Try transcribing again.";
const NO_PROVIDER: &str = "Transcription isn't set up yet. Choose a service in Settings.";
/// Ends the line shown when a provider refused its key; such errors offer transcription settings.
const KEY_REJECTED: &str = "didn't accept your API key.";
const MISSING_RECORDING: &str = "Recording not found. It may have been deleted.";
/// Why a note says it could not be transcribed while the speech service is down or busy.
pub(crate) const SERVICE_BUSY: &str =
    "The speech service is busy. Your recording is safe on this Mac.";

/// What Retranscribe sends.
#[derive(Debug, PartialEq, Eq)]
enum Source {
    /// The whole recording, as a new, billed transcript.
    Audio,
    /// Only its chunks are left: sent as recovery sends them; billed when the person asked past
    /// the free re-run limit, otherwise a retry that reuses what came back.
    Chunks {
        billed: bool,
    },
    Missing,
}

/// `paid`: past the free re-run limit, chunks kept. A waiting note sends only what's missing.
fn source(audio: bool, paid: bool, waiting: bool) -> Source {
    match (audio, paid, waiting) {
        (_, false, true) => Source::Chunks { billed: false },
        (true, _, _) => Source::Audio,
        (false, true, _) => Source::Chunks { billed: true },
        (false, false, false) => Source::Missing,
    }
}
const SYNTHETIC_TEXT_WORD_SECONDS: f64 = 0.4;
/// The mixed-capture channel profile, the channel of imported subtitle cues.
const MIXED_CAPTURE: f64 = 2.;

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub fn is_audio(path: &Path) -> bool {
    AUDIO_EXTENSIONS.contains(&extension(path).as_str())
}

/// A drag of exactly one audio file (QuickTime audio included).
pub fn single_audio(paths: &ExternalPaths) -> Option<PathBuf> {
    match paths.paths() {
        [path] if is_audio(path) || extension(path) == "qta" => Some(path.clone()),
        _ => None,
    }
}

fn is_transcript(path: &Path) -> bool {
    TRANSCRIPT_EXTENSIONS.contains(&extension(path).as_str())
}

pub type Progress = Arc<dyn Fn(f64) + Send + Sync>;

/// Receives the "Using a batch transcription provider" description when the selected
/// provider cannot transcribe the file and the fallback runs instead.
pub type Warn = Arc<dyn Fn(String) + Send + Sync>;

pub struct Transcription {
    pub response: Response,
    pub provider: String,
    pub model: String,
}

/// Batch transcription of one session's audio file; a fake replaces the provider in tests.
pub type Transcriber = Arc<
    dyn Fn(
            SessionId,
            PathBuf,
            Progress,
            Warn,
            CancellationToken,
        ) -> BoxFuture<'static, Result<Transcription>>
        + Send
        + Sync,
>;

/// Overrides the configured provider (tests use a fake transcriber).
pub struct TranscriberGlobal(pub Transcriber);
impl Global for TranscriberGlobal {}

/// The file picker and folder reveal, behind an adapter so tests never open OS dialogs.
pub trait Files {
    fn pick(
        &self,
        request: Picker,
        cx: &mut App,
    ) -> LocalBoxFuture<'static, Result<Option<PathBuf>>>;
    fn open_folder(&self, path: &Path, cx: &mut App);
}

struct SystemFiles;

impl Files for SystemFiles {
    fn pick(
        &self,
        request: Picker,
        cx: &mut App,
    ) -> LocalBoxFuture<'static, Result<Option<PathBuf>>> {
        NativePicker.pick(request, cx)
    }

    fn open_folder(&self, path: &Path, cx: &mut App) {
        cx.open_with_system(path);
    }
}

pub struct FilesGlobal(pub Rc<dyn Files>);
impl Global for FilesGlobal {}

fn files(cx: &App) -> Rc<dyn Files> {
    cx.try_global::<FilesGlobal>()
        .map(|files| files.0.clone())
        .unwrap_or_else(|| Rc::new(SystemFiles))
}

/// The selected provider, falling back to hosted transcription or the on-device model; session title, participants and dictionary terms are the keywords.
pub fn provider_transcriber(services: ProviderServices) -> Transcriber {
    Arc::new(
        move |session: SessionId,
              path: PathBuf,
              progress: Progress,
              warn: Warn,
              cancellation: CancellationToken|
              -> BoxFuture<'static, Result<Transcription>> {
            let services = services.clone();
            Box::pin(async move {
                let (params, provider, model) =
                    upload_params(&services, &session, &path, &warn).await?;
                let batch = Arc::new(Batch {
                    cancellation: cancellation.clone(),
                    progress,
                });
                // Each hosted segment asks for its own token, as the first one only lives minutes.
                let fresh = super::hosted::fresh_tokens(services.clone()).await;
                let run =
                    takeaway_listener2_core::FRESH_TOKEN.scope(fresh, run_batch(batch, params));
                let output = tokio::select! {
                    _ = cancellation.cancelled() => return Err(ServiceError::Cancelled),
                    result = run => result.map_err(super::hosted::transcription_failure)?,
                };
                Ok(Transcription {
                    response: output.response,
                    provider,
                    model,
                })
            })
        },
    )
}

/// What one upload or Re-transcribe sends. A note that recorded a pause or a sleep asks hosted
/// transcription to leave that silence out.
pub(super) async fn upload_params(
    services: &ProviderServices,
    session: &SessionId,
    path: &Path,
    warn: &Warn,
) -> Result<(BatchParams, String, String)> {
    let request = crate::dictation::transcribe::Request {
        preferences: config::preferences(&services.runtime).await?,
    };
    let target = crate::dictation::transcribe::target(services, &request).await?;
    if let Some(replaced) = &target.replaced {
        warn(replaced.clone());
    }
    let (_, participants, mut keywords) = services.session_hints(session.clone()).await?;
    keywords.extend(request.keywords());
    normalize_keywords(&mut keywords);
    let speakers = participants.iter().collect::<HashSet<_>>().len() as u32;
    let provider = target.provider.to_string();
    let model = target.model.clone();
    let params = BatchParams {
        session_id: session.0.to_string(),
        provider: target.provider,
        file_path: path
            .to_str()
            .ok_or_else(|| failure("Audio path is not valid UTF-8."))?
            .into(),
        model: Some(target.model),
        base_url: target.base_url,
        api_key: target.api_key,
        languages: request.languages(),
        keywords,
        num_speakers: (speakers > 1).then_some(speakers),
        min_speakers: None,
        max_speakers: None,
        known_speakers: Vec::new(),
        trim_pauses: services.has_recording_gaps(session.clone()).await,
    };
    Ok((params, provider, model))
}

struct Batch {
    cancellation: CancellationToken,
    progress: Progress,
}

impl BatchRuntime for Batch {
    fn emit(&self, event: BatchEvent) {
        if let BatchEvent::BatchResponseStreamed { event, .. } = event {
            (self.progress)(event.percentage());
        }
    }
    fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }
}

struct ImportProgress(Progress);

impl takeaway_fs_sync_core::runtime::AudioImportRuntime for ImportProgress {
    fn emit(&self, event: takeaway_fs_sync_core::runtime::AudioImportEvent) {
        if let takeaway_fs_sync_core::runtime::AudioImportEvent::Progress { percentage, .. } = event
        {
            (self.0)(percentage);
        }
    }
}

/// Imports the audio, then catalogs it.
pub async fn import_audio(
    runtime: &RuntimeHandle,
    directory: PathBuf,
    session: SessionId,
    source: PathBuf,
    progress: Progress,
) -> Result<PathBuf> {
    let id = session.0.to_string();
    let target = directory.clone();
    let path = tokio::task::spawn_blocking(move || {
        let imported = takeaway_fs_sync_core::audio::import_to_session(
            &ImportProgress(progress),
            &id,
            &target,
            &source,
        )
        .map_err(failure)?;
        // A newly imported recording is governed by current retention, not a leftover
        // zero-retention live-capture marker from an earlier interrupted recording.
        match std::fs::remove_file(target.join(".delete-audio-on-stop")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(failure(error)),
        }
        Ok(imported)
    })
    .await
    .map_err(failure)??;
    // Imported audio is kept when cataloguing fails.
    let _ = catalog_session_audio(runtime, directory, session).await;
    Ok(path)
}

fn audio_file_metadata(
    path: &Path,
) -> std::io::Result<takeaway_fs_sync_core::audio::AudioFileMetadata> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    use std::io::Read;

    let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "audio_filename_missing",
        ));
    };
    let content_type = match filename {
        "audio.mp3" => "audio/mpeg",
        "audio.wav" => "audio/wav",
        "audio.ogg" => "audio/ogg",
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "unsupported_audio_filename",
            ));
        }
    };
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut size_bytes = 0_u64;
    loop {
        let bytes_read = file.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
        size_bytes = size_bytes
            .checked_add(bytes_read as u64)
            .ok_or_else(|| std::io::Error::other("audio_file_too_large"))?;
    }
    let sha256 = hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut output, byte| {
            write!(&mut output, "{byte:02x}").unwrap();
            output
        });
    Ok(takeaway_fs_sync_core::audio::AudioFileMetadata {
        filename: filename.to_string(),
        content_type: content_type.to_string(),
        size_bytes,
        sha256,
    })
}

/// Catalogs the session audio:
/// hashes the retained recording in `directory` and catalogs `session-audio:{session_id}` as
/// locally present with `transcript_status = 'processing'` inside one `BEGIN IMMEDIATE` transaction.
pub(crate) async fn catalog_session_audio(
    runtime: &RuntimeHandle,
    directory: PathBuf,
    session: SessionId,
) -> Result<()> {
    let metadata =
        tokio::task::spawn_blocking(move || takeaway_fs_sync_core::audio::metadata(&directory))
            .await
            .map_err(failure)?
            .map_err(failure)?
            .ok_or_else(|| failure("audio_path_not_found"))?;
    catalog_session_audio_metadata(runtime, metadata, session).await
}

/// Catalogs a specific validated finalized recording file path as `session-audio:{session_id}`.
pub(crate) async fn catalog_session_audio_file(
    runtime: &RuntimeHandle,
    audio_path: PathBuf,
    session: SessionId,
) -> Result<()> {
    let metadata = tokio::task::spawn_blocking(move || audio_file_metadata(&audio_path))
        .await
        .map_err(failure)?
        .map_err(failure)?;
    catalog_session_audio_metadata(runtime, metadata, session).await
}

async fn catalog_session_audio_metadata(
    runtime: &RuntimeHandle,
    metadata: takeaway_fs_sync_core::audio::AudioFileMetadata,
    session: SessionId,
) -> Result<()> {
    runtime
        .submit(move |services| async move {
            let session = session.0.to_string();
            let attachment = format!("session-audio:{session}");
            let size = i64::try_from(metadata.size_bytes).map_err(failure)?;
            let mut transaction = services
                .db
                .pool()
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(failure)?;
            let updated = takeaway_db_app::update_session_audio_attachment(
                &mut transaction,
                &metadata.filename,
                &metadata.content_type,
                size,
                &metadata.sha256,
                &attachment,
                &session,
            )
            .await
            .map_err(failure)?;
            let inserted = takeaway_db_app::insert_session_audio_attachment(
                &mut transaction,
                &attachment,
                &metadata.filename,
                &metadata.content_type,
                size,
                &metadata.sha256,
                &session,
            )
            .await
            .map_err(failure)?;
            if updated + inserted != 1 {
                let _ = transaction.rollback().await;
                return Err(failure("audio session is unavailable"));
            }
            let local_state = takeaway_db_app::upsert_attachment_local_state_by_id(
                &mut transaction,
                &attachment,
                &session,
            )
            .await
            .map_err(failure)?;
            if local_state != 1 {
                let _ = transaction.rollback().await;
                return Err(failure("audio local state row count mismatch"));
            }
            transaction.commit().await.map_err(failure)
        })?
        .receive()
        .await
}

/// Marks the catalogued `session_audio` row's
/// `metadata_json.transcript_status` as `'complete'` once live or batch transcription finishes.
pub(crate) async fn mark_session_audio_transcription_complete(
    runtime: &RuntimeHandle,
    session: SessionId,
) -> Result<()> {
    runtime
        .submit(move |services| async move {
            let mut transaction = services
                .db
                .pool()
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(failure)?;
            takeaway_db_app::mark_session_audio_transcription_complete(
                &mut transaction,
                &session.0,
            )
            .await
            .map_err(failure)?;
            transaction.commit().await.map_err(failure)
        })?
        .receive()
        .await
}

/// Resolves the specific primary audio version (`sha256`) targeted for eviction,
/// preferring the on-disk recording's hash so an empty or stale sweep never overwrites an earlier
/// eviction marker with a newer replacement catalog hash.
pub(crate) async fn resolve_session_audio_eviction_sha(
    runtime: &RuntimeHandle,
    directory: PathBuf,
    session: SessionId,
) -> Result<Option<String>> {
    let primary_files = tokio::task::spawn_blocking(move || {
        if std::fs::symlink_metadata(&directory)
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return Ok(Vec::new());
        }
        takeaway_fs_sync_core::audio::primary_files_metadata(&directory).map_err(failure)
    })
    .await
    .map_err(failure)??;
    let state = runtime
        .submit(move |services| async move {
            takeaway_db_app::get_session_audio_eviction_state(services.db.pool(), &session.0)
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    if !primary_files.is_empty() {
        if let Some(ref state) = state
            && !state.catalog_sha256.is_empty()
            && primary_files
                .iter()
                .any(|meta| meta.sha256 == state.catalog_sha256)
        {
            return Ok(Some(state.catalog_sha256.clone()));
        }
        return Ok(Some(primary_files[0].sha256.clone()));
    }
    Ok(state.and_then(|state| {
        if state.pending_unlink {
            Some(state.absent_sha256)
        } else if state.local_present || state.deleted {
            Some(state.catalog_sha256)
        } else {
            None
        }
    }))
}

/// Records the pending unlink of `expected_sha256` before removing local audio files.
pub(crate) async fn begin_session_audio_unlink(
    runtime: &RuntimeHandle,
    session: SessionId,
    expected_sha256: String,
) -> Result<()> {
    runtime
        .submit(move |services| async move {
            takeaway_db_app::begin_session_audio_unlink(
                services.db.pool(),
                &session.0,
                &expected_sha256,
            )
            .await
            .map_err(failure)?;
            Ok(())
        })?
        .receive()
        .await
}

/// Clears `pending_unlink` once local audio files have been removed or confirmed missing.
pub(crate) async fn finish_session_audio_unlink(
    runtime: &RuntimeHandle,
    session: SessionId,
    expected_sha256: String,
) -> Result<()> {
    runtime
        .submit(move |services| async move {
            takeaway_db_app::finish_session_audio_unlink(
                services.db.pool(),
                &session.0,
                &expected_sha256,
            )
            .await
            .map_err(failure)?;
            Ok(())
        })?
        .receive()
        .await
}

async fn read_source_metadata(
    source: PathBuf,
) -> Option<takeaway_fs_sync_core::audio::AudioSourceMetadata> {
    tokio::task::spawn_blocking(move || takeaway_fs_sync_core::audio::source_metadata(&source).ok())
        .await
        .ok()
        .flatten()
}

/// Sets the note date from the audio (picked files: created or modified time less the
/// duration; dropped files: modified time). Notes linked to a calendar event keep their date.
async fn date_note(
    runtime: &RuntimeHandle,
    session: SessionId,
    metadata: Option<takeaway_fs_sync_core::audio::AudioSourceMetadata>,
    normalized: Option<PathBuf>,
    dropped: bool,
) {
    let Some(metadata) = metadata else {
        return;
    };
    let date = tokio::task::spawn_blocking(move || {
        let anchor = if dropped {
            metadata.modified_at
        } else {
            metadata.created_at.or(metadata.modified_at)
        }?;
        let anchor = chrono::DateTime::parse_from_rfc3339(&anchor).ok()?;
        let duration = if dropped {
            0
        } else {
            // Prefer the decoded/normalized MP3's duration over container metadata so chained
            // Ogg links and WebM/video files whose container timeline differs from the audio
            // track date the note by the actual imported audio length.
            normalized
                .as_deref()
                .and_then(|path| takeaway_fs_sync_core::audio::source_metadata(path).ok())
                .and_then(|meta| meta.duration_ms)
                .or(metadata.duration_ms)
                .unwrap_or(0)
        };
        let date = anchor - chrono::Duration::milliseconds(i64::try_from(duration).ok()?);
        Some(
            date.with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        )
    })
    .await
    .ok()
    .flatten();
    let Some(date) = date else {
        return;
    };
    if let Ok(reply) = runtime.submit(move |services| async move {
        services.executor.execute(
            "UPDATE sessions SET created_at = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ? AND deleted_at IS NULL AND (locked = 0 OR id IN (SELECT value FROM json_each(?))) AND trim(event_json) = ''".into(),
            vec![json!(date), json!(session), super::access::param()],
        ).await.map_err(failure)?;
        Ok(())
    }) {
        let _ = reply.receive().await;
    }
}

/// Batch transcription with `promotion: whole_session`: the new words replace every
/// transcript in the session unless they would drop most of the saved text.
pub async fn transcribe(
    runtime: &RuntimeHandle,
    session: SessionId,
    audio: PathBuf,
    transcriber: Transcriber,
    progress: Progress,
    warn: Warn,
    cancellation: CancellationToken,
) -> Result<()> {
    let started_at = chrono::Utc::now();
    let output =
        match transcriber(session.clone(), audio, progress, warn, cancellation.clone()).await {
            Ok(output) => output,
            Err(error) => {
                if !matches!(error, ServiceError::Cancelled) {
                    crate::telemetry::track(
                        "transcription_failed",
                        &[
                            ("mode", json!("batch")),
                            ("failure_stage", json!("provider")),
                            ("error_code", json!("unknown")),
                        ],
                    );
                    crate::telemetry::capture_operational_error(
                        "transcription",
                        Some("provider"),
                        &error.to_string(),
                        None,
                        None,
                    );
                }
                return Err(error);
            }
        };
    if cancellation.is_cancelled() {
        return Err(ServiceError::Cancelled);
    }
    let provider_for_event = output.provider.clone();
    let (mut words, mut hints) = stored_words(&output.response, &output.provider);
    if output.response.results.channels.len() == 1 {
        mark_shared_track(&mut words, &mut hints);
    }
    if words.is_empty() {
        crate::telemetry::track(
            "transcription_failed",
            &[
                ("mode", json!("batch")),
                ("failure_stage", json!("persist")),
                ("provider", json!(provider_for_event)),
            ],
        );
        return Err(failure(EMPTY_TRANSCRIPT));
    }
    let saved = match runtime
        .submit(move |services| async move {
            save_whole_session(
                services.db.pool(),
                session,
                started_at,
                output.provider,
                output.model,
                words,
                hints,
            )
            .await
        })?
        .receive()
        .await
    {
        Ok(saved) => saved,
        Err(error) => {
            if !matches!(error, ServiceError::Cancelled) {
                crate::telemetry::track(
                    "transcription_failed",
                    &[
                        ("mode", json!("batch")),
                        ("failure_stage", json!("persist")),
                        ("provider", json!(provider_for_event)),
                    ],
                );
                crate::telemetry::capture_operational_error(
                    "transcription",
                    Some("persist"),
                    &error.to_string(),
                    Some(&provider_for_event),
                    None,
                );
            }
            return Err(error);
        }
    };
    if !saved {
        crate::telemetry::track(
            "transcription_failed",
            &[
                ("mode", json!("batch")),
                ("failure_stage", json!("persist")),
                ("provider", json!(provider_for_event)),
            ],
        );
        return Err(failure(INCOMPLETE_TRANSCRIPT));
    }
    crate::telemetry::track(
        "transcription_completed",
        &[
            ("mode", json!("batch")),
            ("provider", json!(provider_for_event)),
        ],
    );
    Ok(())
}

/// Saves a batch transcript as a whole-session promotion; false
/// when refinement refuses a truncated replacement.
async fn save_whole_session(
    pool: &sqlx::SqlitePool,
    session: SessionId,
    started_at: chrono::DateTime<chrono::Utc>,
    provider: String,
    model: String,
    words: Vec<StoredTranscriptWord>,
    hints: Vec<StoredSpeakerHint>,
) -> Result<bool> {
    let session = session.0.to_string();
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await.map_err(failure)?;
    let previous = takeaway_db_app::load_session_batch_transcripts(&mut transaction, &session)
        .await
        .map_err(failure)?
        .into_iter()
        .map(|row| {
            let (words, hints) = takeaway_transcript::normalize_stored_transcript(
                &row.id,
                serde_json::from_str(&row.words_json).unwrap_or_default(),
                takeaway_transcript::parse_stored_speaker_hints(&row.speaker_hints_json),
            );
            let deltas: Vec<StoredLiveTranscriptDelta> = row
                .pending_delta_jsons
                .iter()
                .filter_map(|delta| serde_json::from_str(delta).ok())
                .collect();
            let (mut words, mut speaker_hints) =
                takeaway_transcript::materialize_live_transcript(words, hints, &deltas);
            takeaway_transcript::normalize_batch_channels(
                &row.source,
                &row.provider,
                &mut words,
                &mut speaker_hints,
            );
            BatchRefinementSource {
                id: row.id,
                started_at: row.started_at_ms as f64,
                words,
                speaker_hints,
            }
        })
        .collect();
    let refined = takeaway_transcript::refine_batch_transcript(BatchRefinementRequest {
        words,
        hints,
        promotion: BatchTranscriptPromotion::WholeSession,
        previous_transcripts: previous,
    });
    let BatchRefinementOutcome::Ready {
        words,
        speaker_hints,
        replace_session,
        replace_transcript_id,
        started_at: refined_started_at,
    } = refined
    else {
        transaction.rollback().await.map_err(failure)?;
        return Ok(false);
    };
    if !words.is_empty() {
        let insert = takeaway_db_app::BatchTranscriptInsert {
            id: uuid::Uuid::new_v4().to_string(),
            session_id: session.clone(),
            owner_user_id: String::new(),
            created_at: started_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            started_at_ms: refined_started_at.unwrap_or(started_at.timestamp_millis() as f64),
            memo: String::new(),
            provider,
            model,
            words_json: takeaway_transcript::serialize_batch_transcript_words(&words)
                .map_err(failure)?,
            speaker_hints_json: takeaway_transcript::serialize_batch_transcript_hints(
                &speaker_hints,
            )
            .map_err(failure)?,
        };
        takeaway_db_app::insert_batch_transcript(
            &mut transaction,
            &insert,
            &takeaway_db_app::BatchTranscriptReplace {
                replace_session,
                replace_transcript_id,
            },
        )
        .await
        .map_err(failure)?;
    }
    if replace_session {
        takeaway_db_app::clear_incomplete_capture_markers(&mut transaction, &session)
            .await
            .map_err(failure)?;
    }
    takeaway_db_app::mark_session_audio_transcription_complete(&mut transaction, &session)
        .await
        .map_err(failure)?;
    transaction.commit().await.map_err(failure)?;
    Ok(true)
}

/// The timing source of a batch response, with its per-channel override.
fn timing_source(response: &Response, channel: usize) -> Option<String> {
    let metadata = &response.metadata;
    metadata["timing_sources_by_channel"][channel]
        .as_str()
        .or_else(|| metadata["timing"]["source"].as_str())
        .or_else(|| metadata["timing_source"].as_str())
        .filter(|source| {
            matches!(
                *source,
                "provider_word" | "provider_segment_interpolated" | "synthetic_text"
            )
        })
        .map(Into::into)
}

/// One audio track with more than one voice is a shared room or an imported file, not your
/// microphone alone: move it to the mixed channel so each diarized speaker keeps a label
/// instead of everyone reading as "You".
fn mark_shared_track(words: &mut [StoredTranscriptWord], hints: &mut [StoredSpeakerHint]) {
    let speaker = |hint: &StoredSpeakerHint| {
        let value = match &hint.value {
            Value::String(text) => serde_json::from_str::<Value>(text).ok()?,
            value => value.clone(),
        };
        (hint.hint_type == "provider_speaker_index")
            .then(|| value.get("speaker_index").and_then(Value::as_i64))
            .flatten()
    };
    let speakers: std::collections::BTreeSet<i64> = hints.iter().filter_map(speaker).collect();
    // Words already split into mic (0) and system audio (1) are not one mixed track.
    if speakers.len() < 2 || words.iter().any(|word| word.channel == Some(1.0)) {
        return;
    }
    for word in words.iter_mut() {
        if word.channel.unwrap_or(0.0) == 0.0 {
            word.channel = Some(2.0);
        }
    }
    for hint in hints.iter_mut().filter(|hint| speaker(hint).is_some()) {
        let as_text = hint.value.is_string();
        let mut value = match &hint.value {
            Value::String(text) => serde_json::from_str::<Value>(text).unwrap_or_default(),
            value => value.clone(),
        };
        if value.get("channel").and_then(Value::as_i64) == Some(0) {
            value["channel"] = json!(2);
        }
        hint.value = if as_text {
            Value::String(value.to_string())
        } else {
            value
        };
    }
}

/// Transforms a batch response: each channel's first alternative, provider words spaced as in the
/// transcript (or evenly timed tokens when a provider returns only text), and a
/// `provider_speaker_index` hint per diarized word.
fn stored_words(
    response: &Response,
    provider: &str,
) -> (Vec<StoredTranscriptWord>, Vec<StoredSpeakerHint>) {
    let mut words = Vec::new();
    let mut hints = Vec::new();
    for (index, channel) in response.results.channels.iter().enumerate() {
        let Some(alternative) = channel.alternatives.first() else {
            continue;
        };
        let transcript = alternative.transcript.as_str();
        let entries: Vec<(String, f64, f64, i32, Option<usize>)> = if alternative.words.is_empty() {
            let tokens: Vec<&str> = transcript.split_whitespace().collect();
            tokens
                .iter()
                .enumerate()
                .map(|(position, token)| {
                    let start = position as f64 * SYNTHETIC_TEXT_WORD_SECONDS;
                    (
                        (*token).to_owned(),
                        start,
                        start + SYNTHETIC_TEXT_WORD_SECONDS,
                        index as i32,
                        None,
                    )
                })
                .collect()
        } else {
            alternative
                .words
                .iter()
                .map(|word| {
                    (
                        word.punctuated_word
                            .clone()
                            .unwrap_or_else(|| word.word.clone()),
                        word.start,
                        word.end,
                        word.channel,
                        word.speaker,
                    )
                })
                .collect()
        };
        let source = timing_source(response, index).unwrap_or_else(|| {
            if alternative.words.is_empty() {
                "synthetic_text".into()
            } else {
                "provider_word".into()
            }
        });
        let texts = spaced(
            entries.iter().map(|entry| entry.0.as_str()).collect(),
            transcript,
        );
        for ((_, start, end, channel, speaker), text) in entries.into_iter().zip(texts) {
            let id = uuid::Uuid::new_v4().to_string();
            if let Some(speaker) = speaker {
                hints.push(StoredSpeakerHint {
                    id: uuid::Uuid::new_v4().to_string(),
                    word_id: Some(id.clone()),
                    hint_type: "provider_speaker_index".into(),
                    value: json!(
                        json!({"provider": provider, "channel": channel, "speaker_index": speaker})
                            .to_string()
                    ),
                });
            }
            words.push(StoredTranscriptWord {
                id,
                text: Some(text),
                start_ms: Some((start * 1000.).round()),
                end_ms: Some((end * 1000.).round()),
                channel: Some(f64::from(channel)),
                speaker: None,
                metadata: Some(json!(json!({"timing": {"source": source}}).to_string())),
            });
        }
    }
    (words, hints)
}

/// Each word keeps the whitespace before it in the transcript.
fn spaced(words: Vec<&str>, transcript: &str) -> Vec<String> {
    let mut position = 0;
    words
        .into_iter()
        .enumerate()
        .map(|(index, word)| {
            let trimmed = word.trim();
            if trimmed.is_empty() {
                return word.to_owned();
            }
            let Some(found) = transcript[position..].find(trimmed).map(|at| at + position) else {
                return word.to_owned();
            };
            let prefix = if index == 0 {
                " "
            } else {
                &transcript[position..found]
            };
            position = found + trimmed.len();
            format!("{prefix}{trimmed}")
        })
        .collect()
}

/// Subtitle upload: each cue becomes a word on the mixed channel of a new
/// `subtitle_import` transcript. Returns the cue count; an empty file adds nothing.
pub async fn import_subtitle(
    runtime: &RuntimeHandle,
    session: SessionId,
    path: PathBuf,
) -> Result<usize> {
    let subtitle = tokio::task::spawn_blocking(move || {
        takeaway_listener2_core::parse_subtitle_from_path(&path).map_err(failure)
    })
    .await
    .map_err(failure)??;
    let subtitle = serde_json::to_value(&subtitle).map_err(failure)?;
    let tokens = subtitle["tokens"].as_array().cloned().unwrap_or_default();
    if tokens.is_empty() {
        return Ok(0);
    }
    let transcript = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    let created_at = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let words: Vec<Value> = tokens
        .iter()
        .map(|token| {
            json!({
                "id": uuid::Uuid::new_v4().to_string(),
                "transcript_id": transcript,
                "text": token["text"],
                "start_ms": token["start_time"],
                "end_ms": token["end_time"],
                "channel": MIXED_CAPTURE as i64,
                "user_id": "",
                "created_at": created_at,
            })
        })
        .collect();
    let count = words.len();
    let words = serde_json::to_string(&words).map_err(failure)?;
    runtime
        .submit(move |services| async move {
            services.executor.execute_transaction(vec![statement(
                "INSERT INTO transcripts (id, owner_user_id, session_id, source, provider, model, language, started_at_ms, ended_at_ms, audio_attachment_id, memo, words_json, speaker_hints_json, metadata_json, created_at, updated_at, deleted_at)
                 SELECT ?, session.owner_user_id, session.id, 'subtitle_import', '', '', '', ?, NULL, '', '', ?, '[]', '{}', ?, ?, NULL
                 FROM sessions AS session WHERE session.id = ? AND session.deleted_at IS NULL AND (session.locked = 0 OR session.id IN (SELECT value FROM json_each(?)))",
                vec![json!(transcript), json!(now.timestamp_millis()), json!(words), json!(created_at), json!(created_at), json!(session), super::access::param()],
                Some(1),
            )]).await.map_err(failure)?;
            Ok(count)
        })?
        .receive()
        .await
}

/// Deletes the session audio: tombstones the catalogued audio, removes every local recording
/// format and capture artifact, and clears `pending_unlink` only after session-wide cleanup
/// succeeds. Callers must hold the per-session audio lock so nothing else writes into `directory`
/// during deletion.
pub async fn delete_audio(
    runtime: &RuntimeHandle,
    directory: PathBuf,
    session: SessionId,
) -> Result<()> {
    let id = session.0.to_string();
    let fence_sha = runtime
        .submit(move |services| async move {
            let mut transaction = services
                .db
                .pool()
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(failure)?;
            takeaway_db_app::tombstone_session_audio_attachment(
                &mut transaction,
                &format!("session-audio:{id}"),
                &id,
            )
            .await
            .map_err(failure)?;
            transaction.commit().await.map_err(failure)?;
            takeaway_db_app::get_session_audio_eviction_state(services.db.pool(), &id)
                .await
                .map(|state| state.map(|state| state.catalog_sha256))
                .map_err(failure)
        })?
        .receive()
        .await?;
    if let Some(ref sha) = fence_sha {
        begin_session_audio_unlink(runtime, session.clone(), sha.clone()).await?;
    }
    tokio::task::spawn_blocking(move || {
        super::retention::unlink_all_session_audio(&directory).map(|_| ())
    })
    .await
    .map_err(failure)??;
    if let Some(sha) = fence_sha {
        finish_session_audio_unlink(runtime, session, sha).await?;
    }
    Ok(())
}

/// Records the pending unlink, removes local audio files without
/// tombstoning `session_attachments`, and clears `pending_unlink` only after unlink succeeds.
async fn delete_local_audio(
    runtime: &RuntimeHandle,
    directory: PathBuf,
    session: SessionId,
    target_sha: Option<String>,
) -> Result<()> {
    if let Some(ref sha) = target_sha {
        begin_session_audio_unlink(runtime, session.clone(), sha.clone()).await?;
    }
    let unlink_sha = target_sha.clone();
    tokio::task::spawn_blocking(move || {
        super::retention::unlink_session_audio_version(&directory, unlink_sha.as_deref())
            .map(|_| ())
    })
    .await
    .map_err(failure)??;
    if let Some(sha) = target_sha {
        finish_session_audio_unlink(runtime, session, sha).await?;
    }
    Ok(())
}

/// Deletes processed audio for retention: with "Don't save audio", the transcribed
/// recording is deleted locally once processing completes.
async fn apply_retention(
    runtime: &RuntimeHandle,
    directory: PathBuf,
    session: SessionId,
) -> Result<bool> {
    let preferences = config::preferences(runtime).await?;
    if !matches!(
        Retention::from_setting(preferences.value("audio_retention")),
        Ok(Retention::Never)
    ) {
        return Ok(false);
    }
    let session_for_check = session.clone();
    let processed = runtime
        .submit(move |services| async move {
            takeaway_db_app::session_audio_is_processed(services.db.pool(), &session_for_check.0)
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    if !processed {
        return Ok(false);
    }
    let target_sha =
        resolve_session_audio_eviction_sha(runtime, directory.clone(), session.clone()).await?;
    if let Some(ref sha) = target_sha
        && !sha.is_empty()
    {
        let session_for_exempt = session.clone();
        let exempt_sha = runtime
            .submit(move |services| async move {
                takeaway_db_app::get_session_audio_retention_exempt_sha(
                    services.db.pool(),
                    &session_for_exempt.0,
                )
                .await
                .map_err(failure)
            })?
            .receive()
            .await?;
        if exempt_sha.as_deref() == Some(sha.as_str()) {
            return Ok(false);
        }
    }
    delete_local_audio(runtime, directory, session, target_sha).await?;
    Ok(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Importing,
    Transcribing,
}

/// A session's batch state .
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    Running { phase: Phase, percentage: f64 },
    Failed(SharedString),
}

pub enum UploadEvent {
    /// The session's saved recording appeared or went away.
    AudioChanged(SessionId),
    /// A transcript landed from an upload, re-transcription or import; a note view claims
    /// its summary with [`Uploads::claim_summary`].
    Transcribed(SessionId),
}

enum Update {
    Phase(Phase),
    Progress(f64),
    AudioChanged,
    Warning(String),
}

struct Run {
    id: u64,
    cancellation: CancellationToken,
    /// A failed re-transcription kicks the retry loop; a failed upload only shows in the
    /// transcript.
    retranscribe: bool,
}

/// Every session's upload, transcription and deletion state, shared by the note's transcript,
/// header and menus.
#[derive(Default)]
pub struct Uploads {
    jobs: HashMap<SessionId, Job>,
    runs: HashMap<SessionId, Run>,
    deleting: HashSet<SessionId>,
    /// Summaries to generate after a transcript landed, by whether only an empty summary is
    /// replaced.
    summaries: HashMap<SessionId, bool>,
    next_run: u64,
}

struct UploadsGlobal(Entity<Uploads>);
impl Global for UploadsGlobal {}

impl EventEmitter<UploadEvent> for Uploads {}

/// What a run needs from the started meeting services.
struct Host {
    runtime: RuntimeHandle,
    directory: PathBuf,
    activities: Activities,
    transcriber: Transcriber,
}

impl Host {
    fn new(runtime: &RuntimeHandle, session: &SessionId, cx: &App) -> Result<Self> {
        let services = cx
            .try_global::<MeetingServices>()
            .ok_or_else(|| failure("Meetings are still starting. Try again in a moment."))?;
        let transcriber = match cx.try_global::<TranscriberGlobal>() {
            Some(global) => global.0.clone(),
            None => provider_transcriber(
                cx.try_global::<ProviderServices>()
                    .ok_or_else(|| failure(NO_PROVIDER))?
                    .clone(),
            ),
        };
        Ok(Self {
            runtime: runtime.clone(),
            directory: session_directory(&services.vault, session)?,
            activities: services.capture.activities.clone(),
            transcriber,
        })
    }
}

impl Uploads {
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(global) = cx.try_global::<UploadsGlobal>() {
            return global.0.clone();
        }
        let uploads = cx.new(|_| Self::default());
        cx.set_global(UploadsGlobal(uploads.clone()));
        uploads
    }

    pub fn job(&self, session: &SessionId) -> Option<&Job> {
        self.jobs.get(session)
    }

    /// Whether a batch is running for the session.
    pub fn running(&self, session: &SessionId) -> bool {
        matches!(self.jobs.get(session), Some(Job::Running { .. }))
    }

    pub fn deleting(&self, session: &SessionId) -> bool {
        self.deleting.contains(session)
    }

    /// Takes the session's pending summary once; `Some(true)` keeps a summary with content.
    pub fn claim_summary(&mut self, session: &SessionId) -> Option<bool> {
        self.summaries.remove(session)
    }

    /// A waiting transcription succeeded: notes are written if the meeting has none yet,
    /// however late its words arrived.
    pub fn retried(&mut self, session: &SessionId, cx: &mut Context<Self>) {
        self.transcribed(session.clone(), true, cx);
    }

    /// Requests automatic summary generation once live capture has persisted its transcript.
    pub fn capture_transcribed(&mut self, session: SessionId, cx: &mut Context<Self>) {
        self.transcribed(session, true, cx);
    }

    fn transcribed(&mut self, session: SessionId, if_empty: bool, cx: &mut Context<Self>) {
        self.summaries.insert(session.clone(), if_empty);
        cx.emit(UploadEvent::Transcribed(session));
    }

    /// Stops the transcription: the transcript returns to what it showed before.
    pub fn stop(&mut self, session: &SessionId, cx: &mut Context<Self>) {
        if let Some(run) = self.runs.remove(session) {
            run.cancellation.cancel();
            self.jobs.remove(session);
            cx.notify();
        }
    }

    pub fn clear_failed(&mut self, session: &SessionId, cx: &mut Context<Self>) {
        if matches!(self.jobs.get(session), Some(Job::Failed(_))) {
            self.jobs.remove(session);
            cx.notify();
        }
    }

    pub fn upload_audio(
        &mut self,
        runtime: &RuntimeHandle,
        session: SessionId,
        cx: &mut Context<Self>,
    ) {
        self.pick(runtime, session, true, cx);
    }

    pub fn upload_transcript(
        &mut self,
        runtime: &RuntimeHandle,
        session: SessionId,
        cx: &mut Context<Self>,
    ) {
        self.pick(runtime, session, false, cx);
    }

    fn pick(
        &mut self,
        runtime: &RuntimeHandle,
        session: SessionId,
        audio: bool,
        cx: &mut Context<Self>,
    ) {
        let (label, extensions, prompt) = if audio {
            ("Audio", &AUDIO_EXTENSIONS[..], "Upload audio")
        } else {
            (
                "Transcript",
                &TRANSCRIPT_EXTENSIONS[..],
                "Upload transcript",
            )
        };
        let request = Picker {
            directory: false,
            initial_directory: std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join("Downloads")),
            filters: vec![FileFilter {
                label: label.into(),
                extensions: extensions
                    .iter()
                    .map(|extension| (*extension).into())
                    .collect(),
            }],
            prompt: prompt.into(),
        };
        let picked = files(cx).pick(request, cx);
        let runtime = runtime.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Some(path)) = picked.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if audio {
                    this.import(&runtime, session, path, false, cx);
                } else {
                    this.import_transcript(&runtime, session, path, cx);
                }
            });
        })
        .detach();
    }

    /// Processes a file dropped on the note.
    pub fn drop_audio(
        &mut self,
        runtime: &RuntimeHandle,
        session: SessionId,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.import(runtime, session, path, true, cx);
    }

    fn import(
        &mut self,
        runtime: &RuntimeHandle,
        session: SessionId,
        source: PathBuf,
        dropped: bool,
        cx: &mut Context<Self>,
    ) {
        if !is_audio(&source) && !(dropped && extension(&source) == "qta") {
            return;
        }
        self.start(
            runtime,
            session,
            Phase::Importing,
            false,
            cx,
            move |host, session, updates, cancellation| {
                Box::pin(async move {
                    let _lease = host.activities.acquire(session.clone())?;
                    let source_metadata = read_source_metadata(source.clone()).await;
                    let progress = updates.clone();
                    let audio = import_audio(
                        &host.runtime,
                        host.directory.clone(),
                        session.clone(),
                        source,
                        Arc::new(move |percentage| {
                            let _ = progress.unbounded_send(Update::Progress(percentage));
                        }),
                    )
                    .await?;
                    date_note(
                        &host.runtime,
                        session.clone(),
                        source_metadata,
                        Some(audio.clone()),
                        dropped,
                    )
                    .await;
                    let _ = updates.unbounded_send(Update::AudioChanged);
                    crate::telemetry::track("file_uploaded", &[("file_type", json!("audio"))]);
                    let _ = updates.unbounded_send(Update::Phase(Phase::Transcribing));
                    transcribe_and_retain(&host, session, audio, updates, cancellation).await
                })
            },
        );
    }

    /// Regenerates the transcript.
    pub fn retranscribe(
        &mut self,
        runtime: &RuntimeHandle,
        session: SessionId,
        cx: &mut Context<Self>,
    ) {
        // Past the free re-run limit: a real, billed Retranscribe. Any other note that gave up
        // gets a plain retry, which reuses what came back and bills nothing new.
        // A note whose paid run already started (and failed, or still runs: `start` refuses a
        // second while one runs) is asked for again as a paid run, never a free retry.
        let paid = crate::application::retry::take_paid_only(&session, cx)
            || crate::application::retry::paid_run(&session, cx);
        if !paid && crate::application::retry::retry_if_gave_up(&session, cx) {
            return;
        }
        let Some(services) = cx.try_global::<MeetingServices>() else {
            crate::application::retry::end_paid_run(&session, cx);
            return;
        };
        let Ok(audio) = services.capture.audio_path(session.clone()) else {
            crate::application::retry::end_paid_run(&session, cx);
            return;
        };
        let vault = services.vault.clone();
        let runtime = runtime.clone();
        cx.spawn(async move |this, cx| {
            let audio = audio.await.ok().and_then(Result::ok);
            let _ = this.update(cx, |this, cx| {
                // Only the recording's chunks are left: transcribe those, as recovery does.
                let waiting = crate::application::retry::Waiting::of(&session, cx).is_some();
                if let Source::Chunks { billed } = source(audio.is_some(), paid, waiting)
                    && let Some(providers) =
                        cx.try_global::<super::config::ProviderServices>().cloned()
                {
                    let resolver = providers.recovery_resolver();
                    this.start(
                        &runtime,
                        session,
                        Phase::Transcribing,
                        true,
                        cx,
                        move |host, session, _, _| {
                            Box::pin(async move {
                                // A billed run says so, as the full-audio path does.
                                let recovered = takeaway_listener2_core::RETRANSCRIBE
                                    .scope(
                                        billed,
                                        super::recovery::recover_session(
                                            &host.runtime,
                                            vault,
                                            host.activities.clone(),
                                            resolver,
                                            session,
                                        ),
                                    )
                                    .await?;
                                recovered.map_or(Ok(()), |capture| capture.result)
                            })
                        },
                    );
                    return;
                }
                let Some(audio) = audio else {
                    crate::application::retry::end_paid_run(&session, cx);
                    toasts::show(
                        toasts::Toast::error(MISSING_RECORDING)
                            .id(format!("transcript-regenerate-audio-missing-{}", session.0)),
                        cx,
                    );
                    return;
                };
                this.start(
                    &runtime,
                    session,
                    Phase::Transcribing,
                    true,
                    cx,
                    move |host, session, updates, cancellation| {
                        Box::pin(async move {
                            let _lease = host.activities.acquire(session.clone())?;
                            // The person asked for a new transcript: the hosted API bills it as new work.
                            takeaway_listener2_core::RETRANSCRIBE
                                .scope(
                                    true,
                                    transcribe_and_retain(
                                        &host,
                                        session,
                                        audio,
                                        updates,
                                        cancellation,
                                    ),
                                )
                                .await
                        })
                    },
                );
            });
        })
        .detach();
    }

    fn start(
        &mut self,
        runtime: &RuntimeHandle,
        session: SessionId,
        phase: Phase,
        retranscribe: bool,
        cx: &mut Context<Self>,
        work: impl FnOnce(
            Host,
            SessionId,
            mpsc::UnboundedSender<Update>,
            CancellationToken,
        ) -> BoxFuture<'static, Result<()>>
        + Send
        + 'static,
    ) {
        if self.running(&session) || self.deleting(&session) {
            return;
        }
        let host = match Host::new(runtime, &session, cx) {
            Ok(host) => host,
            Err(error) => {
                self.jobs
                    .insert(session, Job::Failed(message(&error).into()));
                cx.notify();
                return;
            }
        };
        self.next_run += 1;
        let id = self.next_run;
        let cancellation = CancellationToken::new();
        self.runs.insert(
            session.clone(),
            Run {
                id,
                cancellation: cancellation.clone(),
                retranscribe,
            },
        );
        self.jobs.insert(
            session.clone(),
            Job::Running {
                phase,
                percentage: 0.,
            },
        );
        cx.notify();
        let (updates, mut received) = mpsc::unbounded();
        let job_session = session.clone();
        let reply = runtime.service(move |_| work(host, job_session, updates, cancellation));
        cx.spawn(async move |this, cx| {
            while let Some(update) = received.next().await {
                let _ = this.update(cx, |this, cx| this.apply(&session, id, update, cx));
            }
            let result = match reply {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| this.finish(&session, id, result, cx));
        })
        .detach();
    }

    fn current(&self, session: &SessionId, id: u64) -> bool {
        self.runs.get(session).is_some_and(|run| run.id == id)
    }

    fn apply(&mut self, session: &SessionId, id: u64, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::AudioChanged => {
                cx.emit(UploadEvent::AudioChanged(session.clone()));
                return;
            }
            Update::Warning(description) => {
                toasts::show(
                    toasts::Toast::warning("Using a batch transcription provider")
                        .description(description),
                    cx,
                );
                return;
            }
            _ => {}
        }
        if !self.current(session, id) {
            return;
        }
        if let Some(Job::Running { phase, percentage }) = self.jobs.get_mut(session) {
            match update {
                Update::Phase(next) => {
                    *phase = next;
                    *percentage = 0.;
                }
                Update::Progress(next) => *percentage = next.clamp(0., 1.),
                Update::AudioChanged | Update::Warning(_) => {}
            }
            cx.notify();
        }
    }

    fn finish(&mut self, session: &SessionId, id: u64, result: Result<()>, cx: &mut Context<Self>) {
        cx.emit(UploadEvent::AudioChanged(session.clone()));
        if !self.current(session, id) {
            return;
        }
        let retranscribe = self
            .runs
            .remove(session)
            .is_some_and(|run| run.retranscribe);
        if retranscribe {
            crate::application::retry::kick("retranscribe_finished", cx);
        }
        match result {
            Ok(()) => {
                self.jobs.remove(session);
                self.transcribed(session.clone(), true, cx);
            }
            Err(ServiceError::Cancelled) => {
                self.jobs.remove(session);
                // A stopped paid run won't finish: hand the note back to the retry loop.
                crate::application::retry::end_paid_run(session, cx);
            }
            Err(error) => {
                let message = message(&error);
                if retranscribe {
                    toasts::show(
                        toasts::Toast::error("Re-transcription failed")
                            .id(format!("transcript-regenerate-failed-{}", session.0))
                            .description(message.clone()),
                        cx,
                    );
                }
                self.jobs
                    .insert(session.clone(), Job::Failed(message.into()));
            }
        }
        cx.notify();
    }

    fn import_transcript(
        &mut self,
        runtime: &RuntimeHandle,
        session: SessionId,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if !is_transcript(&path) {
            return;
        }
        let reply = {
            let runtime_copy = runtime.clone();
            let session = session.clone();
            runtime.service(
                move |_| async move { import_subtitle(&runtime_copy, session, path).await },
            )
        };
        cx.spawn(async move |this, cx| {
            let Ok(reply) = reply else {
                return;
            };
            if let Ok(cues) = reply.receive().await
                && cues > 0
            {
                crate::telemetry::track(
                    "file_uploaded",
                    &[
                        ("file_type", json!("transcript")),
                        ("token_count", json!(cues)),
                    ],
                );
                let _ = this.update(cx, |this, cx| this.transcribed(session, false, cx));
            }
        })
        .detach();
    }

    /// Deletes the recording from the audio player: stops playback, then deletes once the session's
    /// audio is idle.
    pub fn delete_recording(
        &mut self,
        runtime: &RuntimeHandle,
        session: SessionId,
        cx: &mut Context<Self>,
    ) {
        if self.deleting(&session) || self.running(&session) {
            return;
        }
        let Ok(host) = Host::new(runtime, &session, cx) else {
            return;
        };
        if let Some(services) = cx.try_global::<MeetingServices>() {
            let playing = services.playback.snapshot().path;
            if playing.as_ref().and_then(|path| path.parent()) == Some(host.directory.as_path()) {
                let _ = services.playback.send(Command::Stop);
            }
        }
        self.deleting.insert(session.clone());
        cx.notify();
        let id = session.clone();
        let reply = runtime.service(move |_| async move {
            let _lease = host.activities.acquire(id.clone())?;
            let _audio_guard = host.activities.lock_session_audio(id.0.as_ref()).await;
            delete_audio(&host.runtime, host.directory, id).await
        });
        cx.spawn(async move |this, cx| {
            if let Ok(reply) = reply {
                let _ = reply.receive().await;
            }
            let _ = this.update(cx, |this, cx| {
                this.deleting.remove(&session);
                cx.emit(UploadEvent::AudioChanged(session));
                cx.notify();
            });
        })
        .detach();
    }

    /// "Show audio in Finder": opens the session's audio folder.
    pub fn show_audio(&mut self, session: SessionId, cx: &mut Context<Self>) {
        let Some(services) = cx.try_global::<MeetingServices>() else {
            return;
        };
        let Ok(audio) = services.capture.audio_path(session) else {
            return;
        };
        cx.spawn(async move |_, cx| {
            let Some(folder) = audio
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|path| path.parent().map(Path::to_path_buf))
            else {
                return;
            };
            cx.update(|cx| files(cx).open_folder(&folder, cx));
        })
        .detach();
    }
}

/// The audio drop target around the memo and summary: dragging one audio file over the
/// note shows the drop overlay; dropping it uploads and transcribes it.
pub fn audio_drop_target(
    content: gpui::AnyElement,
    colors: Theme,
    runtime: RuntimeHandle,
    session: SessionId,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let active = window.use_keyed_state("audio-drop-target", cx, |_, _| false);
    let over = *active.read(cx) && cx.has_active_drag();
    let hover = active.clone();
    // A column like the note body it wraps: the summary editor fills it with `flex_1`, which
    // collapses to nothing in a block container.
    div()
        .id("audio-drop-target")
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .on_drag_move::<ExternalPaths>(move |event, _, cx| {
            let inside = event.bounds.contains(&event.event.position)
                && single_audio(event.drag(cx)).is_some();
            hover.update(cx, |value, cx| {
                if *value != inside {
                    *value = inside;
                    cx.notify();
                }
            });
        })
        .can_drop(|value, _, _| {
            value
                .downcast_ref::<ExternalPaths>()
                .and_then(single_audio)
                .is_some()
        })
        .on_drop(move |paths: &ExternalPaths, _, cx| {
            active.update(cx, |value, cx| {
                *value = false;
                cx.notify();
            });
            if let Some(path) = single_audio(paths) {
                let uploads = Uploads::global(cx);
                uploads.update(cx, |uploads, cx| {
                    uploads.drop_audio(&runtime, session.clone(), path, cx)
                });
            }
        })
        .child(content)
        .when(over, |view| view.child(drop_overlay(colors)))
}

/// Whether a 2px dot centered at (x, y) sits inside a `width` by `height` frame whose corners
/// have the large-card radius (less the 1px border).
fn inside_rounded_corners(x: f32, y: f32, width: f32, height: f32) -> bool {
    let radius = f32::from(radius::XL) - 1.;
    let nearest_x = x.clamp(radius, (width - radius).max(radius));
    let nearest_y = y.clamp(radius, (height - radius).max(radius));
    (x - nearest_x).hypot(y - nearest_y) <= radius - 1.5
}

/// The overlay's dashed frame over an 18px dot grid, and its centered card.
fn drop_overlay(colors: Theme) -> impl IntoElement {
    let formats = AUDIO_EXTENSIONS.map(str::to_uppercase);
    let (last, rest) = formats.split_last().unwrap_or((&formats[0], &[]));
    div()
        .absolute()
        // An even margin all round, and the large-card radius like the cards around it.
        .top(px(16.))
        .right(px(16.))
        .bottom(px(16.))
        .left(px(16.))
        .rounded(radius::XL)
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .border_1()
        .border_dashed()
        .border_color(colors.border)
        .bg(colors.background)
        .text_color(colors.muted_foreground)
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let step = 18.;
                    let (width, height) =
                        (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    // `radial-gradient(circle at center, ...)` tiles from the element's center.
                    let offset = |extent: f32| (extent / 2.) % step - step / 2.;
                    let mut y = offset(height) + step / 2.;
                    while y < height {
                        let mut x = offset(width) + step / 2.;
                        while x < width {
                            // The frame clips to a rectangle, not to its rounded corners, so a
                            // dot inside a corner's square but outside its arc is left out.
                            if !inside_rounded_corners(x, y, width, height) {
                                x += step;
                                continue;
                            }
                            window.paint_quad(radius::pill_fill(
                                Bounds::new(
                                    bounds.origin + point(px(x - 1.), px(y - 1.)),
                                    size(px(2.), px(2.)),
                                ),
                                colors.muted_foreground.opacity(0.34),
                            ));
                            x += step;
                        }
                        y += step;
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .relative()
                .flex()
                .items_center()
                .gap_3()
                .rounded(radius::XL)
                .border_1()
                .border_color(colors.border)
                .bg(colors.card.opacity(0.95))
                .px_4()
                .py_3()
                .text_color(colors.foreground)
                .child(
                    svg()
                        .path("meeting/AudioWaveformIcon.svg")
                        .size_5()
                        .flex_shrink_0()
                        .text_color(colors.muted_foreground),
                )
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(MEDIUM)
                                .child("Drop to upload and transcribe audio"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(format!("{}, or {last} audio", rest.join(", "))),
                        ),
                ),
        )
}

async fn transcribe_and_retain(
    host: &Host,
    session: SessionId,
    audio: PathBuf,
    updates: mpsc::UnboundedSender<Update>,
    cancellation: CancellationToken,
) -> Result<()> {
    let (progress, warnings) = (updates.clone(), updates.clone());
    transcribe(
        &host.runtime,
        session.clone(),
        audio,
        host.transcriber.clone(),
        Arc::new(move |percentage| {
            let _ = progress.unbounded_send(Update::Progress(percentage));
        }),
        Arc::new(move |description| {
            let _ = warnings.unbounded_send(Update::Warning(description));
        }),
        cancellation,
    )
    .await?;
    // A failed retention deletion is logged; the transcript is already saved.
    let _audio_guard = host.activities.lock_session_audio(session.0.as_ref()).await;
    if apply_retention(&host.runtime, host.directory.clone(), session)
        .await
        .unwrap_or(false)
    {
        let _ = updates.unbounded_send(Update::AudioChanged);
    }
    Ok(())
}

pub(crate) fn message(error: &ServiceError) -> String {
    if matches!(
        error.transcription_kind(),
        Some(TranscriptionErrorKind::ProviderDown | TranscriptionErrorKind::RateLimited)
    ) {
        return SERVICE_BUSY.to_owned();
    }
    let text = match error {
        ServiceError::Failed(message) => message.to_string(),
        error => error.to_string(),
    };
    if let Some(limit) = crate::product::account::limit_message(&text) {
        return limit;
    }
    let lower = text.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if has(&[
        "api key",
        "401",
        "403",
        "unauthorized",
        "forbidden",
        "authenticat",
    ]) {
        tracing::warn!(error = %text, "transcription provider refused the key");
        let provider = crate::product::provider_catalog::STT
            .iter()
            .find(|provider| !provider.built_in && lower.contains(&provider.name.to_lowercase()))
            .map_or("Your transcription service", |provider| provider.name);
        return format!("{provider} {KEY_REJECTED}");
    }
    // A provider's raw status line means nothing to a person.
    if text.contains("unexpected response status") || text.contains("UnexpectedStatus") {
        tracing::warn!(error = %text, "transcription failed");
        return "Transcription didn't work this time. Try again in a moment.".to_owned();
    }
    text
}

/// Whether a failed transcription is fixed in transcription settings.
pub fn needs_settings(message: &str) -> bool {
    message == NO_PROVIDER || message.ends_with(KEY_REJECTED)
}

#[cfg(test)]
mod tests {
    #[test]
    fn retranscribe_past_the_rerun_limit_sends_the_chunks_billed() {
        use super::{Source, source};
        // Review 12-20: an interrupted capture has only chunks, and once it gives up it leaves
        // the waiting notes. Past the limit it must still go, billed, not "Recording not found".
        assert_eq!(source(false, true, false), Source::Chunks { billed: true });
        // A waiting note's chunks are a retry that reuses what came back.
        assert_eq!(source(false, false, true), Source::Chunks { billed: false });
        assert_eq!(source(true, false, true), Source::Chunks { billed: false });
        assert_eq!(source(true, true, false), Source::Audio);
        assert_eq!(source(false, false, false), Source::Missing);
    }

    #[test]
    fn a_refused_key_names_the_provider_without_codes() {
        let shown = super::message(&super::failure("Deepgram rejected the API key (401)."));
        assert_eq!(shown, "Deepgram didn't accept your API key.");
        assert!(super::needs_settings(&shown));
        assert!(!super::needs_settings(super::EMPTY_TRANSCRIPT));
    }

    #[test]
    fn a_busy_speech_service_says_the_recording_is_safe() {
        for kind in [
            TranscriptionErrorKind::ProviderDown,
            TranscriptionErrorKind::RateLimited,
        ] {
            let error = ServiceError::Transcription {
                kind,
                message: "busy, try again shortly".into(),
            };
            assert_eq!(super::message(&error), super::SERVICE_BUSY);
        }
        assert_eq!(
            super::SERVICE_BUSY,
            "The speech service is busy. Your recording is safe on this Mac."
        );
    }

    #[test]
    fn an_app_wide_pause_says_it_is_not_their_doing() {
        let body = r#"{"error":"app_paused","resetsAt":"2026-12-14T00:00:00.000Z"}"#;
        let shown = super::message(&super::failure(format!(
            "UnexpectedStatus {{ status: 503, body: {body:?} }}"
        )));
        assert!(
            shown.starts_with("Takeaway is paused for everyone until "),
            "{shown}"
        );
        assert!(shown.ends_with("It isn't anything you did."), "{shown}");
    }

    #[test]
    fn one_track_with_two_voices_is_not_all_you() {
        let word = |id: &str| StoredTranscriptWord {
            id: id.into(),
            text: Some("hi".into()),
            start_ms: None,
            end_ms: None,
            channel: Some(0.0),
            speaker: None,
            metadata: None,
        };
        let hint = |id: &str, speaker: i64| StoredSpeakerHint {
            id: id.into(),
            word_id: Some(id.into()),
            hint_type: "provider_speaker_index".into(),
            value: Value::String(
                json!({"provider": "takeaway", "channel": 0, "speaker_index": speaker}).to_string(),
            ),
        };
        let mut words = vec![word("a"), word("b")];
        let mut hints = vec![hint("a", 0), hint("b", 1)];
        mark_shared_track(&mut words, &mut hints);
        assert!(words.iter().all(|word| word.channel == Some(2.0)));
        assert!(hints[1].value.as_str().unwrap().contains("\"channel\":2"));

        // One voice on one track stays yours.
        let mut words = vec![word("a"), word("b")];
        let mut hints = vec![hint("a", 0), hint("b", 0)];
        mark_shared_track(&mut words, &mut hints);
        assert!(words.iter().all(|word| word.channel == Some(0.0)));
    }

    #[test]
    fn attributed_hosted_words_keep_you_and_name_the_guest() {
        let word = |text: &str, start: f64, channel: i32, speaker: usize| Word {
            word: text.to_lowercase(),
            start,
            end: start + 0.4,
            confidence: 1.,
            channel,
            speaker: Some(speaker),
            punctuated_word: Some(text.into()),
        };
        // A hosted 1:1 after loudness attribution: one transcript channel, two voices.
        let response = Response {
            metadata: json!({}),
            results: Results {
                channels: vec![Channel {
                    alternatives: vec![Alternatives {
                        transcript: "Hello Hi back".into(),
                        confidence: 1.,
                        words: vec![
                            word("Hello", 0.0, 0, 0),
                            word("Hi", 1.0, 1, 1),
                            word("back", 1.5, 1, 1),
                        ],
                    }],
                }],
            },
        };
        let (mut words, mut hints) = stored_words(&response, "takeaway");
        mark_shared_track(&mut words, &mut hints);
        let input =
            takeaway_transcript::render_input_from_stored(Some(1_765_000_000_000), &words, &hints)
                .unwrap();
        let person = |id: &str, name: &str| takeaway_transcript::RenderTranscriptHuman {
            human_id: id.into(),
            name: name.into(),
        };
        let segments = crate::meeting::speaker::render_transcript_segments(
            takeaway_transcript::RenderTranscriptRequest {
                speaker_context: takeaway_transcript::SpeakerContext::calendar_call(vec![
                    person("h-me", "Jane"),
                    person("h-guest", "Priya"),
                ]),
                preview: None,
                transcripts: vec![input],
                participant_human_ids: vec![],
                self_human_id: Some("h-me".into()),
                humans: vec![person("h-me", "Jane")],
            },
            true,
        );
        let labels: Vec<_> = segments.iter().map(|s| s.speaker_label.as_str()).collect();
        assert_eq!(labels, ["Jane", "Priya"]);
    }

    use super::*;
    use desktop_runtime::Profile;
    use speech_interface::batch::{Alternatives, Channel, Results, Word};

    struct Fixture {
        runtime: RuntimeHandle,
        session: SessionId,
        directory: PathBuf,
    }

    impl Fixture {
        async fn new() -> Self {
            let directory =
                std::env::temp_dir().join(format!("takeaway-upload-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&directory).unwrap();
            let (runtime, ready) = RuntimeHandle::start(Profile {
                database: directory.join("db.sqlite"),
            })
            .unwrap();
            ready.receive().await.unwrap();
            let session = runtime
                .create_note("Upload fixture".into())
                .unwrap()
                .receive()
                .await
                .unwrap()
                .summary
                .id;
            Self {
                runtime,
                session,
                directory,
            }
        }

        async fn rows(&self, sql: &str) -> Vec<Value> {
            let session = self.session.clone();
            let sql = sql.to_owned();
            self.runtime
                .submit(move |services| async move {
                    services
                        .executor
                        .execute(sql, vec![json!(session)])
                        .await
                        .map_err(failure)
                })
                .unwrap()
                .receive()
                .await
                .unwrap()
        }

        fn audio_directory(&self) -> PathBuf {
            self.directory
                .join("vault")
                .join("sessions")
                .join(self.session.0.as_ref())
        }

        fn wav(&self) -> PathBuf {
            let path = self.directory.join("meeting.wav");
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::create(&path, spec).unwrap();
            for sample in 0..16_000 {
                writer
                    .write_sample(((sample % 100) as i16 - 50) * 100)
                    .unwrap();
            }
            writer.finalize().unwrap();
            path
        }
    }

    fn fake(text: &[&str]) -> Transcriber {
        let words: Vec<Word> = text
            .iter()
            .enumerate()
            .map(|(index, text)| Word {
                word: text.to_lowercase(),
                start: index as f64 * 0.5,
                end: index as f64 * 0.5 + 0.4,
                confidence: 1.,
                channel: 0,
                speaker: Some(index % 2),
                punctuated_word: Some((*text).into()),
            })
            .collect();
        let transcript = text.join(" ");
        Arc::new(
            move |_: SessionId,
                  _: PathBuf,
                  progress: Progress,
                  _: Warn,
                  _: CancellationToken|
                  -> BoxFuture<'static, Result<Transcription>> {
                let response = Response {
                    metadata: json!({}),
                    results: Results {
                        channels: vec![Channel {
                            alternatives: vec![Alternatives {
                                transcript: transcript.clone(),
                                confidence: 1.,
                                words: words.clone(),
                            }],
                        }],
                    },
                };
                progress(0.5);
                Box::pin(async move {
                    Ok(Transcription {
                        response,
                        provider: "deepgram".into(),
                        model: "nova-3".into(),
                    })
                })
            },
        )
    }

    fn quiet() -> Progress {
        Arc::new(|_| {})
    }

    #[tokio::test]
    async fn uploaded_audio_is_imported_catalogued_and_its_transcript_replaces_the_session() {
        let fixture = Fixture::new().await;
        let session = fixture.session.clone();
        let words = json!([{"id": "old", "text": " Old words here", "start_ms": 0, "end_ms": 400, "channel": 0}]).to_string();
        fixture.runtime.submit(move |services| async move {
            services.executor.execute("INSERT INTO transcripts (id, session_id, started_at_ms, words_json) VALUES ('old', ?, 0, ?)".into(), vec![json!(session), json!(words)]).await.map_err(failure)?;
            Ok(())
        }).unwrap().receive().await.unwrap();

        let audio = import_audio(
            &fixture.runtime,
            fixture.audio_directory(),
            fixture.session.clone(),
            fixture.wav(),
            quiet(),
        )
        .await
        .unwrap();
        assert_eq!(audio, fixture.audio_directory().join("audio.mp3"));
        assert!(audio.is_file());
        let attachments = fixture.rows("SELECT id FROM session_attachments WHERE session_id = ? AND source_type = 'session_audio' AND deleted_at IS NULL").await;
        assert_eq!(attachments.len(), 1);

        transcribe(
            &fixture.runtime,
            fixture.session.clone(),
            audio,
            fake(&["Hello", "there.", "Goodbye", "now."]),
            quiet(),
            Arc::new(|_| {}),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let transcripts = fixture.rows("SELECT id, provider, words_json, speaker_hints_json FROM transcripts WHERE session_id = ? AND deleted_at IS NULL").await;
        assert_eq!(
            transcripts.len(),
            1,
            "the new transcript replaces the session's old one"
        );
        assert_eq!(transcripts[0]["provider"], "deepgram");
        let words: Vec<Value> =
            serde_json::from_str(transcripts[0]["words_json"].as_str().unwrap()).unwrap();
        let text: String = words
            .iter()
            .map(|word| word["text"].as_str().unwrap())
            .collect();
        assert_eq!(text, " Hello there. Goodbye now.");
        assert_eq!(words[1]["start_ms"], 500);
        let hints: Vec<Value> =
            serde_json::from_str(transcripts[0]["speaker_hints_json"].as_str().unwrap()).unwrap();
        assert_eq!(hints.len(), 4);
        assert_eq!(hints[1]["type"], "provider_speaker_index");

        let silent: Transcriber = Arc::new(
            |_: SessionId,
             _: PathBuf,
             _: Progress,
             _: Warn,
             _: CancellationToken|
             -> BoxFuture<'static, Result<Transcription>> {
                Box::pin(async {
                    Ok(Transcription {
                        response: Response {
                            metadata: json!({}),
                            results: Results { channels: vec![] },
                        },
                        provider: "deepgram".into(),
                        model: "nova-3".into(),
                    })
                })
            },
        );
        let error = transcribe(
            &fixture.runtime,
            fixture.session.clone(),
            fixture.wav(),
            silent,
            quiet(),
            Arc::new(|_| {}),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(message(&error), EMPTY_TRANSCRIPT);
        assert_eq!(
            fixture
                .rows("SELECT id FROM transcripts WHERE session_id = ? AND deleted_at IS NULL")
                .await
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn deleting_a_recording_removes_the_files_and_marks_the_audio_absent() {
        let fixture = Fixture::new().await;
        let directory = fixture.audio_directory();
        import_audio(
            &fixture.runtime,
            directory.clone(),
            fixture.session.clone(),
            fixture.wav(),
            quiet(),
        )
        .await
        .unwrap();
        delete_audio(&fixture.runtime, directory.clone(), fixture.session.clone())
            .await
            .unwrap();
        assert!(!directory.join("audio.mp3").exists());
        let rows = fixture.rows("SELECT a.deleted_at IS NOT NULL AS deleted, l.availability FROM session_attachments a JOIN attachment_local_state l ON l.attachment_id = a.id WHERE a.session_id = ?").await;
        assert_eq!(rows[0]["deleted"], 1);
        assert_eq!(rows[0]["availability"], "absent");
    }

    #[tokio::test]
    async fn retention_exemption_keeps_the_recording_until_it_is_cleared() {
        let fixture = Fixture::new().await;
        let directory = fixture.audio_directory();
        import_audio(
            &fixture.runtime,
            directory.clone(),
            fixture.session.clone(),
            fixture.wav(),
            quiet(),
        )
        .await
        .unwrap();

        let session_id = fixture.session.0.to_string();
        let attachment_id = format!("session-audio:{session_id}");
        let words =
            json!([{"id": "w1", "text": "hello", "start_ms": 0, "end_ms": 400, "channel": 0}])
                .to_string();
        let s_id = session_id.clone();
        let att_id = attachment_id.clone();
        fixture
            .runtime
            .submit(move |services| async move {
                sqlx::query(
                    "INSERT INTO app_settings (id, value_json) VALUES ('audio_retention', '\"none\"')",
                )
                .execute(services.db.pool())
                .await
                .map_err(failure)?;
                sqlx::query(
                    "INSERT INTO transcripts (id, session_id, started_at_ms, words_json)
                     VALUES ('t1', ?, 0, ?)",
                )
                .bind(&s_id)
                .bind(&words)
                .execute(services.db.pool())
                .await
                .map_err(failure)?;
                sqlx::query(
                    "UPDATE session_attachments
                     SET metadata_json = '{\"transcript_status\":\"complete\"}'
                     WHERE id = ?",
                )
                .bind(&att_id)
                .execute(services.db.pool())
                .await
                .map_err(failure)?;
                Ok(())
            })
            .unwrap()
            .receive()
            .await
            .unwrap();

        // A durable retention exemption scoped to the current recording SHA-256 blocks
        // `apply_retention` until cleared.
        {
            let s_id = session_id.clone();
            let att_id = attachment_id.clone();
            fixture
                .runtime
                .submit(move |services| async move {
                    let sha: String =
                        sqlx::query_scalar("SELECT sha256 FROM session_attachments WHERE id = ?")
                            .bind(&att_id)
                            .fetch_one(services.db.pool())
                            .await
                            .map_err(failure)?;
                    let mut tx = services
                        .db
                        .pool()
                        .begin_with("BEGIN IMMEDIATE")
                        .await
                        .map_err(failure)?;
                    takeaway_db_app::set_session_audio_retention_exempt(&mut tx, &s_id, &sha)
                        .await
                        .map_err(failure)?;
                    tx.commit().await.map_err(failure)
                })
                .unwrap()
                .receive()
                .await
                .unwrap();
        }
        assert!(
            !apply_retention(&fixture.runtime, directory.clone(), fixture.session.clone())
                .await
                .unwrap()
        );
        assert!(directory.join("audio.mp3").exists());
        {
            let s_id = session_id.clone();
            fixture
                .runtime
                .submit(move |services| async move {
                    let mut tx = services
                        .db
                        .pool()
                        .begin_with("BEGIN IMMEDIATE")
                        .await
                        .map_err(failure)?;
                    takeaway_db_app::clear_session_audio_retention_exempt(&mut tx, &s_id)
                        .await
                        .map_err(failure)?;
                    tx.commit().await.map_err(failure)
                })
                .unwrap()
                .receive()
                .await
                .unwrap();
        }

        assert!(
            apply_retention(&fixture.runtime, directory.clone(), fixture.session.clone())
                .await
                .unwrap()
        );
        assert!(!directory.join("audio.mp3").exists());
    }

    #[tokio::test]
    async fn uploaded_subtitles_become_a_transcript_of_their_cues() {
        let fixture = Fixture::new().await;
        let path = fixture.directory.join("meeting.vtt");
        std::fs::write(&path, "WEBVTT\n\n00:00:01.000 --> 00:00:02.500\nHello there.\n\n00:00:03.000 --> 00:00:04.000\nGoodbye.\n").unwrap();
        assert_eq!(
            import_subtitle(&fixture.runtime, fixture.session.clone(), path)
                .await
                .unwrap(),
            2
        );
        let rows = fixture.rows("SELECT source, words_json FROM transcripts WHERE session_id = ? AND deleted_at IS NULL").await;
        assert_eq!(rows[0]["source"], "subtitle_import");
        let words: Vec<Value> =
            serde_json::from_str(rows[0]["words_json"].as_str().unwrap()).unwrap();
        assert_eq!(
            (
                words[0]["text"].as_str(),
                words[0]["start_ms"].as_i64(),
                words[0]["end_ms"].as_i64()
            ),
            (Some("Hello there."), Some(1000), Some(2500))
        );
        assert_eq!(words[1]["channel"], 2);
    }

    #[tokio::test]
    async fn picked_opus_import_subtracts_duration_while_dropped_and_calendar_guards_hold() {
        let fixture = Fixture::new().await;
        let opus_fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/audio-norm/tests/data/opus-120ms-packets.ogg");
        let opus_path = fixture.directory.join("voice-note.opus");
        std::fs::copy(&opus_fixture, &opus_path).unwrap();

        let metadata = read_source_metadata(opus_path).await.unwrap();
        let duration_ms = metadata
            .duration_ms
            .expect("Opus source_metadata should report duration");
        assert!(
            (2_900..=3_100).contains(&duration_ms),
            "expected ~3000ms duration, got {duration_ms}ms"
        );
        let picked_anchor = chrono::DateTime::parse_from_rfc3339(
            metadata
                .created_at
                .as_deref()
                .or(metadata.modified_at.as_deref())
                .unwrap(),
        )
        .unwrap();
        let expected_picked = (picked_anchor
            - chrono::Duration::milliseconds(i64::try_from(duration_ms).unwrap()))
        .with_timezone(&chrono::Utc)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

        date_note(
            &fixture.runtime,
            fixture.session.clone(),
            Some(metadata.clone()),
            None,
            false,
        )
        .await;
        let rows = fixture
            .rows("SELECT created_at FROM sessions WHERE id = ?")
            .await;
        assert_eq!(
            rows[0]["created_at"].as_str(),
            Some(expected_picked.as_str())
        );

        let dropped_anchor =
            chrono::DateTime::parse_from_rfc3339(metadata.modified_at.as_deref().unwrap())
                .unwrap()
                .with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        date_note(
            &fixture.runtime,
            fixture.session.clone(),
            Some(metadata.clone()),
            None,
            true,
        )
        .await;
        let rows = fixture
            .rows("SELECT created_at FROM sessions WHERE id = ?")
            .await;
        assert_eq!(
            rows[0]["created_at"].as_str(),
            Some(dropped_anchor.as_str())
        );

        let calendar_date = "2026-01-01T00:00:00.000Z";
        let session = fixture.session.clone();
        fixture
            .runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "UPDATE sessions SET created_at = ?, event_json = '{\"id\":\"ev-1\"}' WHERE id = ?".into(),
                        vec![json!(calendar_date), json!(session)],
                    )
                    .await
                    .map_err(failure)?;
                Ok(())
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        date_note(
            &fixture.runtime,
            fixture.session.clone(),
            Some(metadata),
            None,
            false,
        )
        .await;
        let rows = fixture
            .rows("SELECT created_at FROM sessions WHERE id = ?")
            .await;
        assert_eq!(rows[0]["created_at"].as_str(), Some(calendar_date));
    }

    #[tokio::test]
    async fn picked_chained_opus_and_webm_use_decoded_audio_duration_for_note_date() {
        fn ogg_crc(page: &[u8]) -> u32 {
            let mut crc = 0u32;
            for &byte in page {
                crc ^= u32::from(byte) << 24;
                for _ in 0..8 {
                    if crc & 0x8000_0000 != 0 {
                        crc = (crc << 1) ^ 0x04c1_1db7;
                    } else {
                        crc <<= 1;
                    }
                }
            }
            crc
        }

        fn rewrite_ogg_serial(bytes: &[u8], new_serial: u32) -> Vec<u8> {
            let mut out = bytes.to_vec();
            let mut offset = 0usize;
            while offset + 27 <= out.len() {
                assert_eq!(&out[offset..offset + 4], b"OggS");
                let segment_count = usize::from(out[offset + 26]);
                let header_len = 27 + segment_count;
                let body_len: usize = out[offset + 27..offset + header_len]
                    .iter()
                    .map(|&seg| usize::from(seg))
                    .sum();
                let page_end = offset + header_len + body_len;
                out[offset + 14..offset + 18].copy_from_slice(&new_serial.to_le_bytes());
                out[offset + 22..offset + 26].fill(0);
                let crc = ogg_crc(&out[offset..page_end]);
                out[offset + 22..offset + 26].copy_from_slice(&crc.to_le_bytes());
                offset = page_end;
            }
            assert_eq!(offset, out.len());
            out
        }

        // 1. Chained Ogg Opus: two 3s links (~6s total decoded audio).
        let chained_fixture = Fixture::new().await;
        let link_1 = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../crates/audio-norm/tests/data/opus-120ms-packets.ogg"),
        )
        .unwrap();
        let link_2 = rewrite_ogg_serial(&link_1, 0x1234_5678);
        let chained_path = chained_fixture.directory.join("chained.opus");
        let mut combined = Vec::with_capacity(link_1.len() + link_2.len());
        combined.extend_from_slice(&link_1);
        combined.extend_from_slice(&link_2);
        std::fs::write(&chained_path, combined).unwrap();

        let chained_meta = read_source_metadata(chained_path.clone()).await.unwrap();
        assert_eq!(
            chained_meta.duration_ms, None,
            "chained Ogg source_metadata should not report first-link-only duration"
        );
        let chained_audio = import_audio(
            &chained_fixture.runtime,
            chained_fixture.audio_directory(),
            chained_fixture.session.clone(),
            chained_path,
            quiet(),
        )
        .await
        .unwrap();
        let chained_anchor = chrono::DateTime::parse_from_rfc3339(
            chained_meta
                .created_at
                .as_deref()
                .or(chained_meta.modified_at.as_deref())
                .unwrap(),
        )
        .unwrap();
        date_note(
            &chained_fixture.runtime,
            chained_fixture.session.clone(),
            Some(chained_meta),
            Some(chained_audio),
            false,
        )
        .await;
        let rows = chained_fixture
            .rows("SELECT created_at FROM sessions WHERE id = ?")
            .await;
        let stored_chained =
            chrono::DateTime::parse_from_rfc3339(rows[0]["created_at"].as_str().unwrap()).unwrap();
        let chained_delta_ms = (chained_anchor - stored_chained).num_milliseconds();
        assert!(
            (5_500..=6_500).contains(&chained_delta_ms),
            "expected ~6000ms full chained Opus duration subtracted, got {chained_delta_ms}ms"
        );

        // 2. WebM Opus with container Info.Duration (60s) exceeding the Opus audio track (~0.5s).
        let webm_fixture = Fixture::new().await;
        let mut webm_bytes = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../crates/audio-norm/tests/data/opus-5.1.webm"),
        )
        .unwrap();
        let duration_pos = webm_bytes
            .windows(3)
            .position(|window| window == [0x44, 0x89, 0x88])
            .expect("WebM fixture should contain an 8-byte Info.Duration element");
        webm_bytes[duration_pos + 3..duration_pos + 11]
            .copy_from_slice(&60_000.0_f64.to_be_bytes());
        let webm_path = webm_fixture.directory.join("longer-video.webm");
        std::fs::write(&webm_path, webm_bytes).unwrap();

        let mut webm_meta = read_source_metadata(webm_path.clone()).await.unwrap();
        assert_eq!(
            webm_meta.duration_ms, None,
            "WebM source_metadata should not trust container Info.Duration"
        );
        let webm_audio = import_audio(
            &webm_fixture.runtime,
            webm_fixture.audio_directory(),
            webm_fixture.session.clone(),
            webm_path,
            quiet(),
        )
        .await
        .unwrap();
        let webm_anchor = chrono::DateTime::parse_from_rfc3339(
            webm_meta
                .created_at
                .as_deref()
                .or(webm_meta.modified_at.as_deref())
                .unwrap(),
        )
        .unwrap();
        // Even if pre-decode metadata carries a longer container duration, date_note must
        // prefer the normalized MP3's decoded audio duration.
        webm_meta.duration_ms = Some(60_000);
        date_note(
            &webm_fixture.runtime,
            webm_fixture.session.clone(),
            Some(webm_meta),
            Some(webm_audio),
            false,
        )
        .await;
        let rows = webm_fixture
            .rows("SELECT created_at FROM sessions WHERE id = ?")
            .await;
        let stored_webm =
            chrono::DateTime::parse_from_rfc3339(rows[0]["created_at"].as_str().unwrap()).unwrap();
        let webm_delta_ms = (webm_anchor - stored_webm).num_milliseconds();
        assert!(
            (200..=1_500).contains(&webm_delta_ms),
            "expected ~500ms decoded WebM audio duration subtracted (not 60000ms), got {webm_delta_ms}ms"
        );
    }

    #[test]
    fn text_only_responses_get_evenly_timed_synthetic_words() {
        let response = Response {
            metadata: json!({}),
            results: Results {
                channels: vec![Channel {
                    alternatives: vec![Alternatives {
                        transcript: "Just text".into(),
                        confidence: 1.,
                        words: vec![],
                    }],
                }],
            },
        };
        let (words, hints) = stored_words(&response, "openai");
        assert!(hints.is_empty());
        assert_eq!(words[1].text.as_deref(), Some(" text"));
        assert_eq!(
            (words[1].start_ms, words[1].end_ms),
            (Some(400.), Some(800.))
        );
        assert!(
            words[0]
                .metadata
                .as_ref()
                .unwrap()
                .as_str()
                .unwrap()
                .contains("synthetic_text")
        );
        assert!(
            is_audio(Path::new("call.M4A"))
                && is_audio(Path::new("voice-note.opus"))
                && !is_audio(Path::new("notes.txt"))
        );
    }

    #[gpui::test]
    fn a_stopped_paid_run_goes_back_and_a_failed_one_shows_its_own_error(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::application::retry::{PaidRuns, paid_run};
        let (stopped, failed) = (SessionId("stopped".into()), SessionId("failed".into()));
        let run = |id| Run {
            id,
            cancellation: CancellationToken::new(),
            retranscribe: true,
        };
        cx.update(|cx| cx.set_global(PaidRuns([stopped.clone(), failed.clone()].into())));
        let uploads = cx.new(|_| {
            let mut uploads = Uploads::default();
            uploads.runs.insert(stopped.clone(), run(1));
            uploads.runs.insert(failed.clone(), run(2));
            uploads
        });
        uploads.update(cx, |uploads, cx| {
            uploads.finish(&stopped, 1, Err(ServiceError::Cancelled), cx);
            uploads.finish(&failed, 2, Err(failure("No hours left.")), cx);
        });
        cx.update(|cx| {
            // Stopped: back to the retry loop, not a blank note.
            assert!(!paid_run(&stopped, cx));
            // Failed: its own error shows, and the next press is a paid run again.
            assert!(paid_run(&failed, cx));
        });
        uploads.read_with(cx, |uploads, _| {
            assert_eq!(uploads.job(&stopped), None);
            assert!(matches!(uploads.job(&failed), Some(Job::Failed(_))));
        });
    }

    #[gpui::test]
    fn failed_retranscription_with_existing_words_shows_error_toast(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            toasts::install(cx);
        });
        let session = SessionId("retranscribe".into());
        let uploads = cx.new(|_| {
            let mut uploads = Uploads::default();
            uploads.runs.insert(
                session.clone(),
                Run {
                    id: 1,
                    cancellation: CancellationToken::new(),
                    retranscribe: true,
                },
            );
            uploads
        });
        uploads.update(cx, |uploads, cx| {
            uploads.finish(
                &session,
                1,
                Err(failure("The provider is unavailable.")),
                cx,
            );
        });
        uploads.read_with(cx, |uploads, _| match uploads.job(&session) {
            Some(Job::Failed(error)) => assert_eq!(error.as_ref(), "The provider is unavailable."),
            _ => panic!("the failed re-transcription job is kept"),
        });
        cx.update(|cx| {
            let shown = toasts::active(cx);
            assert!(
                shown.iter().any(|(tone, message, description)| {
                    *tone == toasts::Tone::Error
                        && message.as_ref() == "Re-transcription failed"
                        && description.as_deref() == Some("The provider is unavailable.")
                }),
                "a failed re-transcription keeps its error toast even when the note already has words: {shown:?}"
            );
        });
    }

    #[gpui::test]
    fn clear_failed_removes_only_failed_jobs(cx: &mut gpui::TestAppContext) {
        let failed = SessionId("failed".into());
        let running = SessionId("running".into());
        let running_job = Job::Running {
            phase: Phase::Transcribing,
            percentage: 0.5,
        };
        let uploads = cx.new(|_| {
            let mut uploads = Uploads::default();
            uploads
                .jobs
                .insert(failed.clone(), Job::Failed("provider error".into()));
            uploads.jobs.insert(running.clone(), running_job.clone());
            uploads
        });
        uploads.update(cx, |uploads, cx| {
            uploads.clear_failed(&failed, cx);
            uploads.clear_failed(&running, cx);
        });
        uploads.read_with(cx, |uploads, _| {
            assert_eq!(uploads.job(&failed), None);
            assert_eq!(uploads.job(&running), Some(&running_job));
        });
    }

    #[gpui::test]
    fn capture_transcribed_announces_an_if_empty_summary_request(cx: &mut gpui::TestAppContext) {
        let uploads = cx.update(Uploads::global);
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = events.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&uploads, move |_, event, _| {
                if let UploadEvent::Transcribed(session) = event {
                    recorded.lock().unwrap().push(session.clone());
                }
            })
        });
        let session = SessionId("live-session".into());
        cx.update(|cx| {
            uploads.update(cx, |uploads, cx| {
                uploads.capture_transcribed(session.clone(), cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(*events.lock().unwrap(), vec![session.clone()]);
        assert_eq!(
            cx.update(|cx| uploads.update(cx, |uploads, _| uploads.claim_summary(&session))),
            Some(true)
        );
        assert_eq!(
            cx.update(|cx| uploads.update(cx, |uploads, _| uploads.claim_summary(&session))),
            None
        );
    }

    #[test]
    fn drop_zone_dots_stay_inside_the_rounded_corners() {
        // Dead centre and along an edge are in; a dot in the corner's square but off its arc is out.
        assert!(inside_rounded_corners(200., 100., 400., 300.));
        assert!(inside_rounded_corners(200., 5., 400., 300.));
        assert!(!inside_rounded_corners(1., 1., 400., 300.));
        assert!(!inside_rounded_corners(399., 299., 400., 300.));
        assert!(inside_rounded_corners(12., 12., 400., 300.));
    }
}
