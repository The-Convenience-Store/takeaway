use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use desktop_runtime::{CancellationToken, Result, RuntimeHandle, ServiceError, SessionId};
use futures::future::BoxFuture;
use serde_json::json;
use takeaway_listener_core::actors::recorder::{
    DELETE_ON_STOP, RecoveryAudioChunk, Speech, acknowledge_recovery_chunk,
    delete_transcribed_capture_audio_with, list_recovery_chunks_after,
    recover_interrupted_captures_protected, trim_silence, write_gap_audio,
};
use takeaway_listener2_core::{BatchEvent, BatchParams, BatchRuntime, run_batch};

use super::model::{Interval, MAX_TEXT, MAX_WORDS, Word, failure};
use super::retention::{Activities, session_directory};
use super::store::TranscriptStore;
use super::store::{statement, string};

pub type RecoveryResolver =
    Arc<dyn Fn(SessionId, PathBuf) -> BoxFuture<'static, Result<BatchParams>> + Send + Sync>;

struct PendingDeletionState {
    holds: BTreeMap<String, usize>,
    epoch: u64,
}

static PENDING_DELETIONS: std::sync::Mutex<PendingDeletionState> =
    std::sync::Mutex::new(PendingDeletionState {
        holds: BTreeMap::new(),
        epoch: 0,
    });

/// Guards a note whose deletion can still be undone so concurrent startup recovery defers
/// orphan cleanup until Undo restores the note or deletion finalizes.
pub(crate) struct PendingDeletionHold(String);

impl PendingDeletionHold {
    pub(crate) fn acquire(session: &SessionId) -> Self {
        let mut state = PENDING_DELETIONS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.epoch = state.epoch.wrapping_add(1);
        *state.holds.entry(session.0.to_string()).or_insert(0) += 1;
        Self(session.0.to_string())
    }
}

impl Drop for PendingDeletionHold {
    fn drop(&mut self) {
        let mut state = PENDING_DELETIONS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.epoch = state.epoch.wrapping_add(1);
        if let Some(count) = state.holds.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                state.holds.remove(&self.0);
            }
        }
    }
}

fn pending_deletion_epoch(session: &SessionId) -> Option<u64> {
    let state = PENDING_DELETIONS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    (!state.holds.contains_key(session.0.as_ref())).then_some(state.epoch)
}

pub(crate) fn is_pending_deletion(session: &SessionId) -> bool {
    pending_deletion_epoch(session).is_none()
}

pub struct InterruptedCapture {
    pub session: SessionId,
    pub transcript: Arc<str>,
    pub title: Arc<str>,
    /// Whether the capture keeps its recording; discarding a "Don't save" capture deletes it.
    pub retained: bool,
    pub result: Result<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryTargetState {
    Present,
    MissingTranscript,
    LockedSession,
    DeletedSession,
    DeletedTranscript,
    ForeignTranscript,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InheritedTargetsState {
    HasLive,
    HasConflict,
    NoneLive,
    LockedSession,
    DeletedSession,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OrphanRevalidation {
    Orphaned(&'static str),
    Deferred,
    NotOrphaned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OrphanCleanupOutcome {
    Cleaned(&'static str),
    Deferred,
    Aborted,
}

pub(super) const PRE_START_TOLERANCE_MS: i64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetReady {
    Ready,
    Deleted,
}

#[derive(Clone)]
pub(crate) struct CaptureTarget {
    pub(super) transcript: Arc<str>,
    pub(super) started: i64,
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) memo: String,
    pub(super) created_at: Option<String>,
    pub(super) owner_user_id: String,
    /// The signed-in account that recorded it; empty for older audio and when signed out.
    pub(super) account_id: String,
    pub(super) retained: bool,
    /// True when the recorder stamped this attempt's chunks with `started` verbatim, so
    /// approximate timestamp heuristics must never assign unrelated chunks to it.
    pub(super) exact_chunk_stamp: bool,
    pub(super) allow_pre_start: bool,
}

impl CaptureTarget {
    pub(super) fn earliest_chunk_ms(&self) -> i64 {
        if self.allow_pre_start {
            self.started.saturating_sub(PRE_START_TOLERANCE_MS)
        } else {
            self.started
        }
    }
}

struct ParsedMarker {
    session: SessionId,
    primary: CaptureTarget,
    inherited: Vec<CaptureTarget>,
    retained: bool,
    preserve_existing_archive: bool,
    earliest: i64,
}

impl ParsedMarker {
    fn preserves_archive(&self) -> bool {
        self.retained
            || self.preserve_existing_archive
            || self.inherited.iter().any(|target| target.retained)
    }
}

pub(super) fn target_marker(target: &CaptureTarget) -> serde_json::Value {
    let mut marker = json!({
        "transcriptId": target.transcript.as_ref(),
        "startedAt": target.started,
        "createdAt": target.created_at.as_deref().unwrap_or_default(),
        "ownerUserId": target.owner_user_id.as_str(),
        "memo": target.memo.as_str(),
        "retainAudio": target.retained,
        "provider": target.provider.as_str(),
        "model": target.model.as_str(),
    });
    if target.exact_chunk_stamp {
        marker["exactChunkStamp"] = json!(true);
    }
    if !target.account_id.is_empty() {
        marker["accountId"] = json!(target.account_id);
    }
    marker
}

fn finite_i64(value: f64) -> Option<i64> {
    const MIN: f64 = i64::MIN as f64;
    const MAX_EXCLUSIVE: f64 = 9_223_372_036_854_775_808.0;
    let trunc = value.trunc();
    (value.is_finite() && (MIN..MAX_EXCLUSIVE).contains(&trunc)).then_some(trunc as i64)
}

fn marker_version(marker: &serde_json::Value) -> Option<i64> {
    marker["version"].as_i64().or_else(|| {
        marker["version"]
            .as_f64()
            .filter(|value| value.is_finite() && value.fract() == 0.0)
            .and_then(finite_i64)
    })
}

fn marker_timestamp(value: &serde_json::Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().and_then(finite_i64))
}

pub(super) fn parse_target(value: &serde_json::Value) -> Option<CaptureTarget> {
    let raw_transcript = value["transcriptId"].as_str().filter(|id| !id.is_empty())?;
    let started = marker_timestamp(&value["startedAt"])?;
    Some(CaptureTarget {
        transcript: raw_transcript.to_owned().into(),
        started,
        provider: value["provider"].as_str().unwrap_or("").to_owned(),
        model: value["model"].as_str().unwrap_or("").to_owned(),
        memo: value["memo"].as_str().unwrap_or("").to_owned(),
        created_at: value["createdAt"]
            .as_str()
            .filter(|created| !created.is_empty())
            .map(str::to_owned),
        owner_user_id: value["ownerUserId"].as_str().unwrap_or("").to_owned(),
        account_id: value["accountId"].as_str().unwrap_or("").to_owned(),
        retained: value["retainAudio"].as_bool().unwrap_or(true),
        exact_chunk_stamp: value["exactChunkStamp"].as_bool().unwrap_or(false),
        allow_pre_start: value["preStartWindow"].as_bool().unwrap_or(false),
    })
}

pub(super) fn parse_inherited_target(value: &serde_json::Value) -> Option<CaptureTarget> {
    let mut target = parse_target(value)?;
    target.allow_pre_start = !target.exact_chunk_stamp;
    Some(target)
}

fn parse_marker_row(row: &serde_json::Value) -> Result<ParsedMarker> {
    let marker: serde_json::Value =
        serde_json::from_str(string(row, "value_json")?).map_err(failure)?;
    let raw_session = string(&marker, "sessionId")?;
    let raw_transcript = string(&marker, "transcriptId")?;
    if raw_session.is_empty() || raw_transcript.is_empty() {
        return Err(failure(
            "Invalid interrupted capture marker; original marker preserved.",
        ));
    }
    let session = SessionId(raw_session.to_owned().into());
    if string(row, "id")? != format!("capture_lifecycle_pending:{}", session.0)
        || marker_version(&marker) != Some(1)
    {
        return Err(failure(
            "Invalid interrupted capture marker; original marker preserved.",
        ));
    }
    let _started = marker_timestamp(&marker["startedAt"])
        .ok_or_else(|| failure("Invalid startedAt; original record preserved."))?;
    let primary = parse_target(&marker)
        .ok_or_else(|| failure("Invalid interrupted capture marker; original marker preserved."))?;
    let retained = marker["retainAudio"].as_bool().unwrap_or(true);
    let preserve_existing_archive = marker["preserveExistingArchive"].as_bool().unwrap_or(false);
    let inherited_array = marker["inheritedCaptures"].as_array();
    let inherited: Vec<CaptureTarget> = inherited_array
        .into_iter()
        .flatten()
        .filter_map(parse_inherited_target)
        .filter(|capture| capture.transcript != primary.transcript)
        .collect();
    // Markers can inherit earlier captures, whose chunks belong to their own
    // transcripts; anything older is left over from finished captures.
    let earliest = inherited
        .iter()
        .map(CaptureTarget::earliest_chunk_ms)
        .fold(primary.earliest_chunk_ms(), i64::min);
    Ok(ParsedMarker {
        session,
        primary,
        inherited,
        retained,
        preserve_existing_archive,
        earliest,
    })
}

async fn check_transcript(
    runtime: &RuntimeHandle,
    session: &SessionId,
    transcript: &Arc<str>,
) -> Result<RecoveryTargetState> {
    let session = session.clone();
    let transcript = transcript.clone();
    runtime
        .submit(move |services| async move {
            let session_rows = services
                .executor
                .execute(
                    "SELECT deleted_at, (locked = 0 OR id IN (SELECT value FROM json_each(?))) AS accessible FROM sessions WHERE id = ?".into(),
                    vec![super::access::param(), json!(session)],
                )
                .await
                .map_err(failure)?;
            let Some(session_row) = session_rows.first() else {
                return Ok(RecoveryTargetState::DeletedSession);
            };
            if !session_row["deleted_at"].is_null() {
                return Ok(RecoveryTargetState::DeletedSession);
            }
            if session_row["accessible"].as_i64().unwrap_or(0) == 0 {
                return Ok(RecoveryTargetState::LockedSession);
            }
            let rows = services
                .executor
                .execute(
                    "SELECT session_id, deleted_at FROM transcripts WHERE id = ?".into(),
                    vec![json!(transcript)],
                )
                .await
                .map_err(failure)?;
            match rows.first() {
                Some(row) => {
                    if row["session_id"].as_str() != Some(session.0.as_ref()) {
                        return Ok(RecoveryTargetState::ForeignTranscript);
                    }
                    if !row["deleted_at"].is_null() {
                        return Ok(RecoveryTargetState::DeletedTranscript);
                    }
                    Ok(RecoveryTargetState::Present)
                }
                None => Ok(RecoveryTargetState::MissingTranscript),
            }
        })?
        .receive()
        .await
}

async fn check_inherited_targets(
    runtime: &RuntimeHandle,
    session: &SessionId,
    inherited: &[CaptureTarget],
) -> Result<InheritedTargetsState> {
    let mut has_conflict = false;
    for target in inherited {
        match check_transcript(runtime, session, &target.transcript).await? {
            RecoveryTargetState::Present | RecoveryTargetState::MissingTranscript => {
                return Ok(InheritedTargetsState::HasLive);
            }
            RecoveryTargetState::ForeignTranscript => {
                has_conflict = true;
            }
            RecoveryTargetState::DeletedTranscript => {}
            RecoveryTargetState::LockedSession => {
                return Ok(InheritedTargetsState::LockedSession);
            }
            RecoveryTargetState::DeletedSession => {
                return Ok(InheritedTargetsState::DeletedSession);
            }
        }
    }
    Ok(if has_conflict {
        InheritedTargetsState::HasConflict
    } else {
        InheritedTargetsState::NoneLive
    })
}

async fn check_orphan_state(
    runtime: &RuntimeHandle,
    session: &SessionId,
    transcript: &Arc<str>,
    inherited: &[CaptureTarget],
) -> Result<OrphanRevalidation> {
    match check_transcript(runtime, session, transcript).await? {
        RecoveryTargetState::DeletedSession => Ok(OrphanRevalidation::Orphaned("deleted note")),
        RecoveryTargetState::DeletedTranscript => {
            match check_inherited_targets(runtime, session, inherited).await? {
                InheritedTargetsState::DeletedSession => {
                    Ok(OrphanRevalidation::Orphaned("deleted note"))
                }
                InheritedTargetsState::NoneLive => {
                    Ok(OrphanRevalidation::Orphaned("deleted transcript"))
                }
                InheritedTargetsState::HasLive
                | InheritedTargetsState::HasConflict
                | InheritedTargetsState::LockedSession => Ok(OrphanRevalidation::NotOrphaned),
            }
        }
        RecoveryTargetState::Present
        | RecoveryTargetState::MissingTranscript
        | RecoveryTargetState::LockedSession
        | RecoveryTargetState::ForeignTranscript => Ok(OrphanRevalidation::NotOrphaned),
    }
}

async fn revalidate_orphaned(
    runtime: &RuntimeHandle,
    session: &SessionId,
    transcript: &Arc<str>,
    inherited: &[CaptureTarget],
) -> Result<OrphanRevalidation> {
    for _ in 0..4 {
        let Some(epoch_before) = pending_deletion_epoch(session) else {
            return Ok(OrphanRevalidation::Deferred);
        };
        let state = check_orphan_state(runtime, session, transcript, inherited).await?;
        let Some(epoch_after) = pending_deletion_epoch(session) else {
            return Ok(OrphanRevalidation::Deferred);
        };
        if epoch_after != epoch_before {
            continue;
        }
        return Ok(state);
    }
    Ok(OrphanRevalidation::Deferred)
}

pub(super) async fn ensure_transcript_ready(
    runtime: &RuntimeHandle,
    store: &TranscriptStore,
    session: &SessionId,
    target: &CaptureTarget,
) -> Result<()> {
    match ensure_recovery_transcript_ready(runtime, store, session, target).await? {
        TargetReady::Ready => Ok(()),
        TargetReady::Deleted => Err(ServiceError::Conflict),
    }
}

async fn ensure_recovery_transcript_ready(
    runtime: &RuntimeHandle,
    store: &TranscriptStore,
    session: &SessionId,
    target: &CaptureTarget,
) -> Result<TargetReady> {
    match check_transcript(runtime, session, &target.transcript).await? {
        RecoveryTargetState::Present => {}
        RecoveryTargetState::MissingTranscript => {
            let session = session.clone();
            let transcript = target.transcript.clone();
            let provider = target.provider.clone();
            let model = target.model.clone();
            let started = target.started;
            let memo = target.memo.clone();
            let created_at = target.created_at.clone();
            runtime
                .submit(move |services| async move {
                    services
                        .executor
                        .execute_transaction(vec![statement(
                            "INSERT INTO transcripts (id, session_id, owner_user_id, source, provider, model, started_at_ms, memo, created_at) \
                             SELECT ?, id, owner_user_id, 'live_capture', ?, ?, ?, ?, COALESCE(?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) \
                             FROM sessions WHERE id = ? AND deleted_at IS NULL AND (locked = 0 OR id IN (SELECT value FROM json_each(?))) \
                             AND NOT EXISTS (SELECT 1 FROM transcripts WHERE id = ?)",
                            vec![
                                json!(transcript),
                                json!(provider),
                                json!(model),
                                json!(started),
                                json!(memo),
                                json!(created_at),
                                json!(session),
                                super::access::param(),
                                json!(transcript),
                            ],
                            Some(1),
                        )])
                        .await
                        .map_err(|error| match error {
                            takeaway_db_execute::Error::UnexpectedRowsAffected { .. } => {
                                ServiceError::Conflict
                            }
                            error => failure(error),
                        })?;
                    Ok(())
                })?
                .receive()
                .await?;
        }
        RecoveryTargetState::DeletedTranscript => return Ok(TargetReady::Deleted),
        RecoveryTargetState::LockedSession
        | RecoveryTargetState::DeletedSession
        | RecoveryTargetState::ForeignTranscript => {
            return Err(ServiceError::Conflict);
        }
    }
    store.fold(target.transcript.clone())?.receive().await?;
    Ok(TargetReady::Ready)
}

fn resolve_started_at_target<'a>(
    capture_started: i64,
    primary: &'a CaptureTarget,
    inherited: &'a [CaptureTarget],
) -> Option<&'a CaptureTarget> {
    // Prefer an exact start-time match first: current recorders stamp recovery chunks with the
    // marker's exact `startedAt`, keeping attempt ownership intact across wall-clock skew.
    if capture_started == primary.started {
        return Some(primary);
    }
    if let Some(target) = inherited
        .iter()
        .find(|capture| capture.started == capture_started)
    {
        return Some(target);
    }
    // Only approximate targets (recorded without an exact `capture_started_at_ms` stamp) participate
    // in approximate timestamp matching: pick the latest approximate attempt that started at or before
    // the chunk, falling back to the earliest target whose 5-second pre-start window covers
    // the chunk (including an inherited approximate target promoted to primary by `discard`).
    inherited
        .iter()
        .chain(std::iter::once(primary))
        .filter(|capture| !capture.exact_chunk_stamp && capture_started >= capture.started)
        .max_by_key(|capture| capture.started)
        .or_else(|| {
            inherited
                .iter()
                .chain(std::iter::once(primary))
                .filter(|capture| {
                    capture.allow_pre_start && capture_started >= capture.earliest_chunk_ms()
                })
                .min_by_key(|capture| capture.started)
        })
}

pub(super) fn resolve_chunk_target<'a>(
    chunk: &RecoveryAudioChunk,
    primary: &'a CaptureTarget,
    inherited: &'a [CaptureTarget],
) -> Option<&'a CaptureTarget> {
    resolve_started_at_target(chunk.capture_started_at as i64, primary, inherited)
}

fn protected_archive_sessions_from_rows(rows: &[serde_json::Value]) -> HashSet<String> {
    let mut protected = HashSet::new();
    for row in rows {
        match parse_marker_row(row) {
            Ok(parsed)
                if parsed.preserves_archive()
                    || row["primary_transcript_unowned"].as_i64().unwrap_or(0) != 0 =>
            {
                protected.insert(parsed.session.0.to_string());
            }
            Ok(_) => {}
            Err(_) => {
                // Keep unreadable pending markers protected until the user resolves them.
                if let Some(session_id) = row["id"]
                    .as_str()
                    .and_then(|id| id.strip_prefix("capture_lifecycle_pending:"))
                    .filter(|id| !id.is_empty())
                {
                    protected.insert(session_id.to_owned());
                }
            }
        }
    }
    protected
}

pub(super) async fn protected_archive_sessions(runtime: &RuntimeHandle) -> Result<HashSet<String>> {
    let rows = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "SELECT a.id, a.value_json, \
                            CASE \
                                WHEN json_valid(a.value_json) AND json_extract(a.value_json, '$.transcriptId') IS NOT NULL \
                                THEN EXISTS ( \
                                    SELECT 1 FROM transcripts t \
                                    WHERE t.id = json_extract(a.value_json, '$.transcriptId') \
                                      AND (t.deleted_at IS NOT NULL OR t.session_id != substr(a.id, 27)) \
                                ) \
                                ELSE 0 \
                            END AS primary_transcript_unowned \
                     FROM app_settings a \
                     WHERE a.id GLOB 'capture_lifecycle_pending:*' \
                     ORDER BY a.id \
                     LIMIT 1001"
                        .into(),
                    Vec::new(),
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    if rows.len() > 1000 {
        return Err(failure(
            "Too many interrupted captures; recovery requires bounded pages.",
        ));
    }
    Ok(protected_archive_sessions_from_rows(&rows))
}

pub async fn recover_startup(
    runtime: &RuntimeHandle,
    vault: PathBuf,
    activities: Activities,
    resolver: RecoveryResolver,
) -> Result<Vec<InterruptedCapture>> {
    let rows = inspect_startup(runtime, &vault, &activities).await?;
    recover_startup_rows(runtime, vault, activities, resolver, rows).await
}

/// The fast part of startup recovery: reads the pending capture markers and settles the
/// filesystem before RootActor's own startup janitor can run. Returns the markers to recover.
pub async fn inspect_startup(
    runtime: &RuntimeHandle,
    vault: &Path,
    activities: &Activities,
) -> Result<Vec<serde_json::Value>> {
    let _startup = activities.startup()?;
    let rows = pending_marker_rows(runtime).await?;
    // Pass durably retained (and unreadable) pending marker session IDs into the filesystem
    // janitor so a stale `.delete-audio-on-stop` marker cannot unlink a retained archive even
    // when an unrelated unreadable sibling folder blocks directory lookup.
    let protected_sessions = protected_archive_sessions_from_rows(&rows);
    let sessions = vault.join("sessions");
    tokio::task::spawn_blocking(move || {
        recover_interrupted_captures_protected(&sessions, &protected_sessions).map_err(failure)
    })
    .await
    .map_err(failure)??;
    Ok(rows)
}

/// Every capture whose audio still waits to be transcribed, at most a thousand.
async fn pending_marker_rows(runtime: &RuntimeHandle) -> Result<Vec<serde_json::Value>> {
    let rows = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "SELECT a.id, a.value_json, COALESCE(s.title, '') AS title, \
                            CASE \
                                WHEN json_valid(a.value_json) AND json_extract(a.value_json, '$.transcriptId') IS NOT NULL \
                                THEN EXISTS ( \
                                    SELECT 1 FROM transcripts t \
                                    WHERE t.id = json_extract(a.value_json, '$.transcriptId') \
                                      AND (t.deleted_at IS NOT NULL OR t.session_id != substr(a.id, 27)) \
                                ) \
                                ELSE 0 \
                            END AS primary_transcript_unowned \
                     FROM app_settings a \
                     LEFT JOIN sessions s ON s.id = substr(a.id, 27) \
                     WHERE a.id GLOB 'capture_lifecycle_pending:*' \
                     ORDER BY a.id \
                     LIMIT 1001"
                        .into(),
                    Vec::new(),
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    if rows.len() > 1000 {
        return Err(failure(
            "Too many interrupted captures; recovery requires bounded pages.",
        ));
    }
    Ok(rows)
}

/// What recovery left waiting after one pass while the app runs.
pub struct RetryPass {
    pub reports: Vec<InterruptedCapture>,
    /// Notes whose audio still waits to be transcribed.
    pub waiting: HashSet<SessionId>,
    /// Of those, the ones this pass transcribed some of.
    pub progressed: HashSet<SessionId>,
}

/// Retries every capture still waiting to be transcribed, as startup recovery does, then
/// lists the notes still waiting.
pub async fn retry_pending(
    runtime: &RuntimeHandle,
    vault: PathBuf,
    activities: Activities,
    resolver: RecoveryResolver,
    // Notes whose tries ran out: left alone until the person asks again.
    skip: HashSet<SessionId>,
) -> Result<RetryPass> {
    let mut rows = pending_marker_rows(runtime).await?;
    rows.retain(|row| {
        row["id"]
            .as_str()
            .and_then(|id| id.strip_prefix("capture_lifecycle_pending:"))
            .is_none_or(|id| !skip.contains(&SessionId(id.into())))
    });
    busy_note_last(&activities, &mut rows);
    let before = pieces_left(&vault, &rows).await?;
    let reports = recover_startup_rows(runtime, vault.clone(), activities, resolver, rows).await?;
    let pending = pending_marker_rows(runtime).await?;
    let progressed = pieces_left(&vault, &pending)
        .await?
        .into_iter()
        .filter(|(session, left)| before.get(session).is_some_and(|before| left < before))
        .map(|(session, _)| session)
        .collect();
    let waiting = pending
        .iter()
        .filter_map(|row| {
            row["id"]
                .as_str()?
                .strip_prefix("capture_lifecycle_pending:")
        })
        .map(|id| SessionId(id.into()))
        .collect();
    Ok(RetryPass {
        reports,
        waiting,
        progressed,
    })
}

/// How long to wait before transcription that failed is tried again: 5 s, doubling to 10 min,
/// and never sooner than the service asked.
pub struct Backoff(std::time::Duration);

impl Default for Backoff {
    fn default() -> Self {
        Self(Self::FIRST)
    }
}

impl Backoff {
    const FIRST: std::time::Duration = std::time::Duration::from_secs(5);
    const MAX: std::time::Duration = std::time::Duration::from_secs(600);

    pub fn reset(&mut self) {
        self.0 = Self::FIRST;
    }

    /// The wait after a pass that failed with `error`; each call doubles the next one.
    pub fn after(&mut self, error: Option<&ServiceError>) -> std::time::Duration {
        let wait = self
            .0
            .max(error.map_or(std::time::Duration::ZERO, retry_after));
        self.0 = (self.0 * 2).min(Self::MAX);
        wait
    }
}

/// The service's known waits, by kind: a pause lasts until UTC midnight, and a rate limited or
/// unrouted service gets a minute. shortcut: the batch client drops response
/// headers, so Retry-After itself isn't read; carry it through speech-client if it ever varies.
fn retry_after(error: &ServiceError) -> std::time::Duration {
    use desktop_runtime::TranscriptionErrorKind as Kind;
    match error.transcription_kind() {
        Some(Kind::Paused) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            std::time::Duration::from_secs(86_400 - now % 86_400)
        }
        Some(Kind::RateLimited | Kind::NoRoute) => std::time::Duration::from_secs(60),
        _ => std::time::Duration::ZERO,
    }
}

/// Whether an interrupted capture's note is still there to recover into: the state of its primary
/// transcript, or the report (or nothing, to defer) to give instead.
#[allow(clippy::too_many_arguments)]
async fn resolve_primary(
    runtime: &RuntimeHandle,
    vault: &Path,
    activities: &Activities,
    row: &serde_json::Value,
    session: &SessionId,
    primary: &CaptureTarget,
    inherited: &[CaptureTarget],
    retained: bool,
) -> Result<std::result::Result<RecoveryTargetState, Option<InterruptedCapture>>> {
    let transcript = primary.transcript.clone();
    let mut primary_state = RecoveryTargetState::Present;
    for attempt in 0..2 {
        primary_state = match check_transcript(runtime, session, &primary.transcript).await {
            Ok(state) => state,
            Err(error) => {
                return Ok(Err(Some(InterruptedCapture {
                    session: session.clone(),
                    transcript,
                    title: string(row, "title")?.to_owned().into(),
                    retained,
                    result: Err(error),
                })));
            }
        };
        let is_orphan_candidate = match primary_state {
            RecoveryTargetState::LockedSession => {
                tracing::info!(
                    session_id = %session.0,
                    "deferring interrupted capture recovery for locked note"
                );
                return Ok(Err(None));
            }
            RecoveryTargetState::ForeignTranscript => {
                return Ok(Err(Some(InterruptedCapture {
                    session: session.clone(),
                    transcript,
                    title: string(row, "title")?.to_owned().into(),
                    retained,
                    result: Err(ServiceError::Conflict),
                })));
            }
            RecoveryTargetState::DeletedSession => true,
            RecoveryTargetState::DeletedTranscript => {
                match check_inherited_targets(runtime, session, inherited).await {
                    Ok(InheritedTargetsState::LockedSession) => {
                        tracing::info!(
                            session_id = %session.0,
                            "deferring interrupted capture recovery for locked note"
                        );
                        return Ok(Err(None));
                    }
                    Ok(InheritedTargetsState::DeletedSession | InheritedTargetsState::NoneLive) => {
                        true
                    }
                    Ok(InheritedTargetsState::HasLive) => false,
                    Ok(InheritedTargetsState::HasConflict) => {
                        return Ok(Err(Some(InterruptedCapture {
                            session: session.clone(),
                            transcript,
                            title: string(row, "title")?.to_owned().into(),
                            retained,
                            result: Err(ServiceError::Conflict),
                        })));
                    }
                    Err(error) => {
                        return Ok(Err(Some(InterruptedCapture {
                            session: session.clone(),
                            transcript,
                            title: string(row, "title")?.to_owned().into(),
                            retained,
                            result: Err(error),
                        })));
                    }
                }
            }
            RecoveryTargetState::Present | RecoveryTargetState::MissingTranscript => false,
        };
        if !is_orphan_candidate {
            break;
        }
        let cleanup_result = {
            let _audio_guard = activities.lock_session_audio(session.0.as_ref()).await;
            discard_orphaned(
                runtime,
                vault,
                session.clone(),
                transcript.clone(),
                inherited,
            )
            .await
        };
        match cleanup_result {
            Ok(OrphanCleanupOutcome::Cleaned(reason)) => {
                tracing::info!(
                    session_id = %session.0,
                    transcript_id = %transcript,
                    reason,
                    "discarded orphaned interrupted capture marker"
                );
                return Ok(Err(None));
            }
            Ok(OrphanCleanupOutcome::Deferred) => {
                tracing::info!(
                    session_id = %session.0,
                    "deferring interrupted capture cleanup while note deletion can still be undone"
                );
                return Ok(Err(None));
            }
            Ok(OrphanCleanupOutcome::Aborted) => {
                tracing::info!(
                    session_id = %session.0,
                    "aborted orphaned interrupted capture cleanup after session state changed"
                );
                if attempt == 1 {
                    return Ok(Err(None));
                }
            }
            Err(error) => {
                return Ok(Err(Some(InterruptedCapture {
                    session: session.clone(),
                    transcript,
                    title: string(row, "title")?.to_owned().into(),
                    retained,
                    result: Err(error),
                })));
            }
        }
    }
    Ok(Ok(primary_state))
}

/// Transcribes the capture's recovery chunks into their transcripts, oldest first, giving up a
/// pass after three failures in a row or on an answer every chunk would get.
#[allow(clippy::too_many_arguments)]
async fn transcribe_chunks(
    runtime: &RuntimeHandle,
    resolver: &RecoveryResolver,
    directory: &Path,
    store: &TranscriptStore,
    session: &SessionId,
    primary: &CaptureTarget,
    inherited: &[CaptureTarget],
    earliest: i64,
    prepared: &mut HashSet<Arc<str>>,
    deleted_targets: &mut HashSet<Arc<str>>,
    stop: &CancellationToken,
    busy_pieces: &std::sync::Mutex<std::collections::HashMap<SessionId, (u64, u64)>>,
) -> Result<()> {
    let recovery = Recovery {
        cancellation: stop.clone(),
        ..Default::default()
    };
    let earliest_ms = earliest.max(0) as u64;
    let mut failed_chunks = HashSet::new();
    let mut deferred_error: Option<ServiceError> = None;
    // shortcut: failures in a row stand in for an account or network error, which fails every
    // chunk; classify provider errors if bad chunks ever cluster.
    let mut failures_in_a_row = 0;
    let from = busy_pieces
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .remove(session);
    let mut cursor: Option<(u64, u64)> = from;
    let mut wrapped = from.is_none();
    let remember = |at: Option<(u64, u64)>, error: &ServiceError| {
        if let Some(at) = at.filter(|_| is_busy(error)) {
            busy_pieces
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(session.clone(), at);
        }
    };
    let each = (runtime, resolver, store, directory, session);
    rows::catch_up(&recovery, each, primary, inherited, earliest_ms).await?;
    'chunks: loop {
        if failures_in_a_row >= 3 {
            break;
        }
        let chunks = Recovery::chunks_after(directory.to_path_buf(), cursor).await?;
        if chunks.is_empty() {
            if wrapped {
                break;
            }
            (cursor, wrapped) = (None, true);
            continue;
        }
        for chunk in chunks {
            if failures_in_a_row >= 3 {
                break 'chunks;
            }
            cursor = Some((chunk.capture_started_at, chunk.start_ms));
            if chunk.capture_started_at < earliest_ms {
                release(directory, chunk.id).await?;
                continue;
            }
            if failed_chunks.contains(&chunk.id) {
                continue;
            }
            match resolve_chunk_target(&chunk, primary, inherited) {
                Some(target) if deleted_targets.contains(&target.transcript) => {
                    release(directory, chunk.id).await?;
                }
                Some(target) if target.transcript == primary.transcript => {
                    if !prepared.contains(&target.transcript) {
                        match ensure_recovery_transcript_ready(runtime, store, session, target)
                            .await?
                        {
                            TargetReady::Ready => {
                                prepared.insert(target.transcript.clone());
                            }
                            TargetReady::Deleted => {
                                deleted_targets.insert(target.transcript.clone());
                                release(directory, chunk.id).await?;
                                continue;
                            }
                        }
                    }
                    let chunk_id = chunk.id.clone();
                    let gap = chunk_interval(&chunk, target.started);
                    // A failed chunk stays for the next run; later chunks still recover.
                    if let Err(error) = recovery
                        .repair(
                            store,
                            session.clone(),
                            target.transcript.clone(),
                            chunk,
                            vec![gap],
                            resolver,
                        )
                        .await
                    {
                        let refused = is_refusal(&error);
                        remember(cursor, &error);
                        deferred_error.get_or_insert(error);
                        if refused {
                            break 'chunks;
                        }
                        failed_chunks.insert(chunk_id);
                        failures_in_a_row += 1;
                    } else {
                        failures_in_a_row = 0;
                    }
                }
                Some(target) => {
                    let chunk_id = chunk.id.clone();
                    let target_transcript = target.transcript.clone();
                    let mut target_deleted = false;
                    let outcome = async {
                        if !prepared.contains(&target.transcript) {
                            match ensure_recovery_transcript_ready(runtime, store, session, target)
                                .await?
                            {
                                TargetReady::Ready => {
                                    prepared.insert(target.transcript.clone());
                                }
                                TargetReady::Deleted => {
                                    target_deleted = true;
                                    return release(directory, chunk.id).await;
                                }
                            }
                        }
                        let gap = chunk_interval(&chunk, target.started);
                        recovery
                            .repair(
                                store,
                                session.clone(),
                                target.transcript.clone(),
                                chunk,
                                vec![gap],
                                resolver,
                            )
                            .await
                    }
                    .await;
                    if target_deleted {
                        deleted_targets.insert(target_transcript);
                    }
                    if let Err(error) = outcome {
                        let refused = is_refusal(&error);
                        remember(cursor, &error);
                        deferred_error.get_or_insert(error);
                        if refused {
                            break 'chunks;
                        }
                        failed_chunks.insert(chunk_id);
                        failures_in_a_row += 1;
                    } else {
                        failures_in_a_row = 0;
                    }
                }
                None => {
                    deferred_error.get_or_insert_with(|| {
                        failure(
                            "Audio from an earlier interrupted recording in this note can't be recovered here.",
                        )
                    });
                    failed_chunks.insert(chunk.id);
                }
            }
        }
    }
    if let Some(error) = deferred_error {
        return Err(error);
    }
    Ok(())
}

/// Once every chunk is transcribed: drops or keeps the recording as the capture asked, closes
/// its transcripts and clears its marker.
#[allow(clippy::too_many_arguments)]
async fn settle_recovered(
    runtime: &RuntimeHandle,
    vault: &Path,
    activities: &Activities,
    directory: &Path,
    session: &SessionId,
    primary: &CaptureTarget,
    inherited: &[CaptureTarget],
    retained: bool,
    retain_archive: bool,
    prepared: &HashSet<Arc<str>>,
    deleted_targets: &mut HashSet<Arc<str>>,
) -> Result<()> {
    // Drop unreadable partials belonging to already-deleted targets before deciding whether
    // live recovery audio is still unresolved or ready for "Don't save" audio deletion.
    let mut unresolved = unreadable_partial(
        runtime,
        session,
        directory.to_path_buf(),
        primary.clone(),
        inherited.to_vec(),
        prepared,
        deleted_targets,
    )
    .await?;
    let primary_deleted = deleted_targets.contains(&primary.transcript);
    if !unresolved {
        if primary_deleted {
            // When the primary capture's transcript was deleted/replaced, ownership of the
            // current primary recording is unknown (for example a replacement upload), so
            // preserve it and only clean up recovery-owned artifacts.
            let _audio_guard = activities.lock_session_audio(session.0.as_ref()).await;
            cleanup_recovery_artifacts(directory.to_path_buf(), false).await?;
        } else if !retain_archive {
            // "Don't save" audio goes only once every chunk is transcribed.
            // Record the pending unlink before removing local audio.
            let _audio_guard = activities.lock_session_audio(session.0.as_ref()).await;
            let target_sha = super::upload::resolve_session_audio_eviction_sha(
                runtime,
                directory.to_path_buf(),
                session.clone(),
            )
            .await?;
            if let Some(ref sha) = target_sha {
                super::upload::begin_session_audio_unlink(runtime, session.clone(), sha.clone())
                    .await?;
            }
            let deleted = delete_transcribed(directory.to_path_buf(), target_sha.clone()).await?;
            if deleted && let Some(sha) = target_sha {
                super::upload::finish_session_audio_unlink(runtime, session.clone(), sha).await?;
            }
            unresolved = !deleted;
        }
    }
    if unresolved {
        return Err(failure(
            "Unreadable audio from the interrupted recording is kept until you discard it.",
        ));
    }
    if !primary_deleted {
        if retain_archive {
            let _ = remove_delete_on_stop(directory.to_path_buf()).await?;
        }
        let settles_retained_archive = retained
            || inherited
                .iter()
                .any(|target| target.retained && !deleted_targets.contains(&target.transcript));
        if settles_retained_archive {
            let audio_dir = directory.to_path_buf();
            let vault_for_audio = vault.to_path_buf();
            let session_for_audio = session.clone();
            let validated_audio = match tokio::task::spawn_blocking(move || {
                let Some(raw_path) = takeaway_fs_sync_core::audio::path(&audio_dir) else {
                    return Ok(None);
                };
                super::retention::validate_session_audio_path(
                    &vault_for_audio,
                    &session_for_audio,
                    &raw_path,
                )
                .map(Some)
            })
            .await
            .map_err(failure)?
            {
                Ok(validated) => validated,
                Err(validation_error) => {
                    tracing::warn!(
                        session_id = %session.0,
                        %validation_error,
                        "ignoring invalid or symlinked recovered audio path"
                    );
                    None
                }
            };
            if let Some(validated_path) = validated_audio
                && let Err(catalog_error) = super::upload::catalog_session_audio_file(
                    runtime,
                    validated_path,
                    session.clone(),
                )
                .await
            {
                tracing::warn!(
                    session_id = %session.0,
                    %catalog_error,
                    "failed to catalog recovered audio"
                );
            }
            // Settle any existing `processing` primary audio catalog row even when the local
            // recording is absent or ignored, so completed transcript recovery never leaves a
            // previously cataloged row stuck in `processing`.
            super::upload::mark_session_audio_transcription_complete(runtime, session.clone())
                .await?;
        }
    }
    let extra_transcripts: Vec<Arc<str>> = prepared
        .iter()
        .cloned()
        .chain(inherited.iter().map(|target| target.transcript.clone()))
        .filter(|id| id != &primary.transcript)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !extra_transcripts.is_empty() {
        let session = session.clone();
        runtime
            .submit(move |services| async move {
                let statements = extra_transcripts
                    .into_iter()
                    .map(|transcript| {
                        statement(
                            "UPDATE transcripts SET ended_at_ms = COALESCE(ended_at_ms, CAST(unixepoch('now') * 1000 AS INTEGER)) WHERE id = ? AND session_id = ? AND deleted_at IS NULL",
                            vec![json!(transcript), json!(session)],
                            None,
                        )
                    })
                    .collect();
                services
                    .executor
                    .execute_transaction(statements)
                    .await
                    .map_err(failure)?;
                Ok(())
            })?
            .receive()
            .await?;
    }
    finalize_marker(
        runtime,
        session.clone(),
        primary.transcript.clone(),
        FinalizeMarkerOptions {
            extra_closed_transcript: None,
            primary_transcript: if primary_deleted {
                PrimaryTranscriptClose::Skip
            } else if prepared.contains(&primary.transcript) {
                PrimaryTranscriptClose::RequirePresent
            } else {
                PrimaryTranscriptClose::CloseIfPresent
            },
            discard_processing_audio: false,
            require_marker: true,
        },
    )
    .await
}

async fn recover_marker_row(
    runtime: &RuntimeHandle,
    vault: &Path,
    activities: &Activities,
    resolver: &RecoveryResolver,
    row: serde_json::Value,
    stop: CancellationToken,
) -> Result<Option<InterruptedCapture>> {
    let parsed = match parse_marker_row(&row) {
        Ok(parsed) => parsed,
        Err(error) => {
            tracing::warn!(
                id = row["id"].as_str().unwrap_or(""),
                %error,
                "skipping invalid interrupted capture marker; original record preserved"
            );
            return Ok(None);
        }
    };
    let retain_archive = parsed.preserves_archive();
    let ParsedMarker {
        session,
        primary,
        inherited,
        retained,
        earliest,
        ..
    } = parsed;
    let transcript = primary.transcript.clone();
    let primary_state = match resolve_primary(
        runtime, vault, activities, &row, &session, &primary, &inherited, retained,
    )
    .await?
    {
        Ok(state) => state,
        Err(report) => return Ok(report),
    };
    let result = async {
        let directory = session_directory(vault, &session)?;
        let store = TranscriptStore(runtime.clone());
        let mut prepared = HashSet::new();
        let mut deleted_targets = HashSet::new();
        match primary_state {
            RecoveryTargetState::Present => {
                store.fold(primary.transcript.clone())?.receive().await?;
                prepared.insert(primary.transcript.clone());
            }
            RecoveryTargetState::DeletedTranscript => {
                deleted_targets.insert(primary.transcript.clone());
            }
            _ => {}
        }
        transcribe_chunks(
            runtime,
            resolver,
            &directory,
            &store,
            &session,
            &primary,
            &inherited,
            earliest,
            &mut prepared,
            &mut deleted_targets,
            &stop,
            &activities.busy_pieces,
        )
        .await?;
        settle_recovered(
            runtime,
            vault,
            activities,
            &directory,
            &session,
            &primary,
            &inherited,
            retained,
            retain_archive,
            &prepared,
            &mut deleted_targets,
        )
        .await
    }
    .await;
    if stop.is_cancelled() && result.is_err() {
        return Ok(None);
    }
    Ok(Some(InterruptedCapture {
        session,
        transcript,
        title: string(&row, "title")?.to_owned().into(),
        retained,
        result,
    }))
}

/// Cleans up an orphaned recovery marker whose note or transcript was deleted/replaced.
/// Callers must hold the per-session audio lock. Revalidates the pending-deletion hold epoch and
/// SQLite deletion state under that lock so a concurrent Undo restore is never wiped.
/// Because the marker does not record a primary recording version, current primary recordings
/// (such as a newer uploaded audio file) are preserved; only recovery-owned artifacts and the
/// stale marker row are removed.
async fn discard_orphaned(
    runtime: &RuntimeHandle,
    vault: &Path,
    session: SessionId,
    transcript: Arc<str>,
    inherited: &[CaptureTarget],
) -> Result<OrphanCleanupOutcome> {
    let reason = match revalidate_orphaned(runtime, &session, &transcript, inherited).await? {
        OrphanRevalidation::Orphaned(reason) => reason,
        OrphanRevalidation::Deferred => return Ok(OrphanCleanupOutcome::Deferred),
        OrphanRevalidation::NotOrphaned => return Ok(OrphanCleanupOutcome::Aborted),
    };
    discard_recovery_artifacts_and_marker(runtime, vault, session, transcript, false).await?;
    Ok(OrphanCleanupOutcome::Cleaned(reason))
}

/// Removes only recovery-owned artifacts and the matching pending marker row without touching
/// primary recordings of unknown ownership or transcripts owned by another note.
async fn discard_recovery_artifacts_and_marker(
    runtime: &RuntimeHandle,
    vault: &Path,
    session: SessionId,
    transcript: Arc<str>,
    require_marker: bool,
) -> Result<()> {
    let directory = session_directory(vault, &session)?;
    cleanup_recovery_artifacts(directory, true).await?;
    finalize_marker(
        runtime,
        session,
        transcript,
        FinalizeMarkerOptions {
            extra_closed_transcript: None,
            primary_transcript: PrimaryTranscriptClose::Skip,
            discard_processing_audio: false,
            require_marker,
        },
    )
    .await
}

async fn cleanup_recovery_artifacts(directory: PathBuf, remove_recovery_dir: bool) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        if std::fs::symlink_metadata(&directory)
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return Err(failure("Refusing audio cleanup through a symlink."));
        }
        let recovery_dir = directory.join(RECOVERY_DIR);
        if remove_recovery_dir {
            match std::fs::remove_dir_all(&recovery_dir) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                result => result.map_err(failure)?,
            }
        } else {
            match std::fs::remove_dir(&recovery_dir) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(error) => return Err(failure(error)),
            }
        }
        match std::fs::remove_file(directory.join(DELETE_ON_STOP)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result.map_err(failure),
        }
    })
    .await
    .map_err(failure)?
}

async fn pending_marker(
    runtime: &RuntimeHandle,
    session: &SessionId,
) -> Result<Option<ParsedMarker>> {
    let session = session.clone();
    runtime
        .submit(move |services| async move {
            let rows = services
                .executor
                .execute(
                    "SELECT id, value_json FROM app_settings WHERE id = ?".into(),
                    vec![json!(format!("capture_lifecycle_pending:{}", session.0))],
                )
                .await
                .map_err(failure)?;
            let Some(row) = rows.first() else {
                return Ok(None);
            };
            Ok(parse_marker_row(row).ok())
        })?
        .receive()
        .await
}

fn recovery_marker(
    session: &SessionId,
    target: &CaptureTarget,
    inherited: &[CaptureTarget],
    retained: bool,
    preserve_existing_archive: bool,
) -> serde_json::Value {
    let mut marker = json!({
        "version": 1,
        "chunkedAudio": true,
        "retainAudio": retained,
        "phase": "capturing",
        "sessionId": session,
        "transcriptId": target.transcript.as_ref(),
        "startedAt": target.started,
        "createdAt": target.created_at.as_deref().unwrap_or_default(),
        "audioOffsetMs": 0,
        "preserveExistingTranscript": true,
        "ownerUserId": target.owner_user_id.as_str(),
        "memo": target.memo.as_str(),
        "provider": target.provider.as_str(),
        "model": target.model.as_str(),
    });
    if preserve_existing_archive {
        marker["preserveExistingArchive"] = json!(true);
    }
    if !target.account_id.is_empty() {
        marker["accountId"] = json!(target.account_id);
    }
    if target.exact_chunk_stamp {
        marker["exactChunkStamp"] = json!(true);
    }
    if target.allow_pre_start {
        marker["preStartWindow"] = json!(true);
    }
    if !inherited.is_empty() {
        marker["inheritedCaptures"] =
            json!(inherited.iter().map(target_marker).collect::<Vec<_>>());
    }
    marker
}

fn discard_processing_audio_statement(
    session: &SessionId,
) -> takeaway_db_execute::TransactionStatement {
    // Move a cataloged retained recording out of `processing` without implying complete
    // transcription so age-based retention can expire it after recovery is discarded.
    statement(
        "UPDATE session_attachments \
         SET metadata_json = json_set( \
             CASE WHEN json_valid(metadata_json) THEN metadata_json ELSE '{}' END, \
             '$.transcript_status', \
             'discarded' \
         ), \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         WHERE id = ? \
           AND session_id = ? \
           AND source_type = 'session_audio' \
           AND source_id = 'primary' \
           AND deleted_at IS NULL \
           AND json_valid(metadata_json) \
           AND json_extract(metadata_json, '$.transcript_status') = 'processing'",
        vec![
            json!(format!("session-audio:{}", session.0)),
            json!(session),
        ],
        None,
    )
}

async fn replace_marker(
    runtime: &RuntimeHandle,
    session: &SessionId,
    marker: serde_json::Value,
    discarded_transcript: Option<&Arc<str>>,
    discard_processing_audio: bool,
) -> Result<()> {
    let session = session.clone();
    let value_json = marker.to_string();
    let discarded_transcript = discarded_transcript.cloned();
    runtime
        .submit(move |services| async move {
            let mut statements = vec![statement(
                "INSERT INTO app_settings (id, value_json, updated_at) VALUES (?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ON CONFLICT(id) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
                vec![json!(format!("capture_lifecycle_pending:{}", session.0)), json!(value_json)],
                Some(1),
            )];
            if let Some(transcript) = discarded_transcript {
                // The discarded attempt keeps its saved transcript; close it so later recovery
                // does not leave it unfinished.
                statements.push(statement(
                    "UPDATE transcripts SET ended_at_ms = COALESCE(ended_at_ms, CAST(unixepoch('now') * 1000 AS INTEGER)) WHERE id = ? AND session_id = ? AND deleted_at IS NULL",
                    vec![json!(transcript), json!(&session.0)],
                    None,
                ));
            }
            if discard_processing_audio {
                statements.push(discard_processing_audio_statement(&session));
            }
            services.executor.execute_transaction(statements).await.map_err(failure)?;
            Ok(())
        })?
        .receive()
        .await
}

/// Parses a recovery chunk (`.mp3` or `.gap`, 4 numeric fields) or partial (`.part`, 3 numeric fields)
/// filename into `(capture_started_at, is_partial)`.
pub(super) fn parse_chunk_name(name: &str) -> Option<(u64, bool)> {
    let (stem, expected_parts, is_part) = if let Some(stem) = name
        .strip_suffix(".mp3")
        .or_else(|| name.strip_suffix(".gap"))
    {
        (stem, 4, false)
    } else {
        (name.strip_suffix(".part")?, 3, true)
    };
    let mut parts = stem.split('-');
    let capture_started_at = parts.next()?.parse::<u64>().ok()?;
    let mut count = 1;
    for part in parts {
        part.parse::<u64>().ok()?;
        count += 1;
    }
    (count == expected_parts).then_some((capture_started_at, is_part))
}

async fn discard_target_chunks(
    directory: &Path,
    primary: &CaptureTarget,
    inherited: &[CaptureTarget],
    target_transcript: &Arc<str>,
    remove_stop_marker: bool,
) -> Result<()> {
    let recovery_dir = directory.join(RECOVERY_DIR);
    let stop_marker = directory.join(DELETE_ON_STOP);
    let primary = primary.clone();
    let inherited = inherited.to_vec();
    let target_transcript = target_transcript.clone();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        // Scan the whole directory, not the recorder's bounded 128-chunk page: chunks owned by
        // preserved attempts can fill that page and hide the discarded attempt's later chunks.
        let mut paths = Vec::new();
        match std::fs::read_dir(&recovery_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    if !entry.file_type()?.is_file() {
                        continue;
                    }
                    let path = entry.path();
                    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                        continue;
                    };
                    let Some((capture_started_at, _)) = parse_chunk_name(name) else {
                        continue;
                    };
                    let chunk = RecoveryAudioChunk {
                        id: name.to_owned(),
                        path: path.to_string_lossy().into_owned(),
                        capture_started_at,
                        start_ms: 0,
                        end_ms: 0,
                        audio_start_ms: 0,
                    };
                    if resolve_chunk_target(&chunk, &primary, &inherited)
                        .is_some_and(|target| target.transcript == target_transcript)
                    {
                        paths.push(path);
                    }
                }
            }
        }
        for path in paths {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        if remove_stop_marker {
            // A retained or promoted capture owns the shared archive now, so a discarded
            // "Don't save" attempt must not make a later cleanup delete it.
            match std::fs::remove_file(stop_marker) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    })
    .await
    .map_err(failure)?
    .map_err(failure)
}

async fn has_any_recovery_audio(directory: &Path) -> Result<bool> {
    let recovery_dir = directory.join(RECOVERY_DIR);
    tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
        let entries = match std::fs::read_dir(&recovery_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
            Ok(entries) => entries,
        };
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some((_, is_part)) = parse_chunk_name(&name) else {
                continue;
            };
            if !is_part || entry.metadata()?.len() > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    })
    .await
    .map_err(failure)?
    .map_err(failure)
}

async fn transcript_is_ended(
    runtime: &RuntimeHandle,
    session: &SessionId,
    transcript: &Arc<str>,
) -> Result<bool> {
    let session = session.clone();
    let transcript = transcript.clone();
    runtime
        .submit(move |services| async move {
            let rows = services
                .executor
                .execute(
                    "SELECT ended_at_ms FROM transcripts WHERE id = ? AND session_id = ? AND deleted_at IS NULL".into(),
                    vec![json!(transcript), json!(session)],
                )
                .await
                .map_err(failure)?;
            Ok(rows
                .first()
                .is_some_and(|row| !row["ended_at_ms"].is_null()))
        })?
        .receive()
        .await
}

async fn discard_all_session_recovery_files(
    runtime: &RuntimeHandle,
    session: &SessionId,
    directory: PathBuf,
    keep_archive: bool,
) -> Result<()> {
    let target_sha = if !keep_archive {
        let sha = super::upload::resolve_session_audio_eviction_sha(
            runtime,
            directory.clone(),
            session.clone(),
        )
        .await?;
        if let Some(ref sha) = sha {
            super::upload::begin_session_audio_unlink(runtime, session.clone(), sha.clone())
                .await?;
        }
        sha
    } else {
        None
    };
    let unlink_sha = target_sha.clone();
    tokio::task::spawn_blocking(move || {
        if !keep_archive {
            return super::retention::unlink_session_audio_version(
                &directory,
                unlink_sha.as_deref(),
            )
            .map(|_| ());
        }
        // A retained capture keeps its recording; only its recovery chunks, partials, and any
        // stale stop marker go.
        match std::fs::remove_dir_all(directory.join(RECOVERY_DIR)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(failure(error)),
            Ok(()) => {}
        }
        match std::fs::remove_file(directory.join(DELETE_ON_STOP)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result.map_err(failure),
        }
    })
    .await
    .map_err(failure)??;
    if let Some(sha) = target_sha {
        super::upload::finish_session_audio_unlink(runtime, session.clone(), sha).await?;
    }
    Ok(())
}

/// Returns true when any recovery chunk or nonempty partial belonging to an inherited capture
/// remains on disk, scanning the entire recovery directory without the 128-entry page limit.
pub(super) async fn has_inherited_recovery_audio(
    directory: &Path,
    earliest: u64,
    primary: &CaptureTarget,
    inherited: &[CaptureTarget],
) -> Result<bool> {
    let recovery_dir = directory.join(RECOVERY_DIR);
    let primary = primary.clone();
    let inherited = inherited.to_vec();
    tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
        let entries = match std::fs::read_dir(&recovery_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
            Ok(entries) => entries,
        };
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some((capture_started_at, is_part)) = parse_chunk_name(name) else {
                continue;
            };
            if is_part && entry.metadata()?.len() == 0 {
                continue;
            }
            if capture_started_at < earliest {
                continue;
            }
            let chunk = RecoveryAudioChunk {
                id: name.to_owned(),
                path: path.to_string_lossy().into_owned(),
                capture_started_at,
                start_ms: 0,
                end_ms: 0,
                audio_start_ms: 0,
            };
            if resolve_chunk_target(&chunk, &primary, &inherited)
                .is_some_and(|target| target.transcript.as_ref() != primary.transcript.as_ref())
            {
                return Ok(true);
            }
        }
        Ok(false)
    })
    .await
    .map_err(failure)?
    .map_err(failure)
}

/// Gives up on an interrupted capture whose recovery can't succeed: its unrecovered chunks go
/// (all audio for "Don't save"), and the marker is finalized so the note can record again.
pub async fn discard(
    runtime: &RuntimeHandle,
    vault: &Path,
    session: SessionId,
    transcript: Arc<str>,
    retained: bool,
    activities: Activities,
) -> Result<()> {
    let _activity = match activities.acquire(session.clone()) {
        Ok(activity) => activity,
        Err(ServiceError::Busy) => {
            return Err(failure(
                "This note is recording; stop it before discarding the interrupted audio.",
            ));
        }
        Err(error) => return Err(error),
    };
    let _audio_guard = activities.lock_session_audio(session.0.as_ref()).await;
    let Some(marker) = pending_marker(runtime, &session).await? else {
        return Err(failure(
            "This recording's recovery state changed; its audio was left untouched.",
        ));
    };
    // A newer retry demotes an earlier pending attempt into `inheritedCaptures`, so match the
    // requested transcript across both primary and inherited targets and reject stale actions
    // that match neither.
    if marker.session.0.as_ref() != session.0.as_ref() {
        return Err(failure(
            "This recording's recovery state changed; its audio was left untouched.",
        ));
    }
    let directory = session_directory(vault, &session)?;
    if marker.primary.transcript.as_ref() == transcript.as_ref() {
        if marker.retained != retained {
            return Err(failure(
                "This recording's recovery state changed; its audio was left untouched.",
            ));
        }
        let target_state = check_transcript(runtime, &session, &transcript).await?;
        let primary_unowned = matches!(
            target_state,
            RecoveryTargetState::DeletedTranscript | RecoveryTargetState::ForeignTranscript
        );
        if marker.inherited.is_empty() {
            if target_state == RecoveryTargetState::DeletedSession || primary_unowned {
                return discard_recovery_artifacts_and_marker(
                    runtime, vault, session, transcript, true,
                )
                .await;
            }
            let keep_archive = retained || marker.preserve_existing_archive;
            discard_all_session_recovery_files(runtime, &session, directory, keep_archive).await?;
            // Only a discarded retained attempt may mark a `processing` primary attachment
            // `discarded`; `preserve_existing_archive` alone can protect an untranscribed upload.
            return finalize_marker(
                runtime,
                session,
                transcript,
                FinalizeMarkerOptions {
                    extra_closed_transcript: None,
                    primary_transcript: PrimaryTranscriptClose::CloseIfPresent,
                    discard_processing_audio: retained,
                    require_marker: true,
                },
            )
            .await;
        }
        if target_state == RecoveryTargetState::DeletedSession {
            return discard_recovery_artifacts_and_marker(
                runtime, vault, session, transcript, true,
            )
            .await;
        }
        if primary_unowned
            && matches!(
                check_inherited_targets(runtime, &session, &marker.inherited).await?,
                InheritedTargetsState::DeletedSession | InheritedTargetsState::NoneLive
            )
        {
            return discard_recovery_artifacts_and_marker(
                runtime, vault, session, transcript, true,
            )
            .await;
        }
        let mut remaining = marker.inherited.clone();
        // Sort oldest first before popping so we always promote the newest remaining target,
        // even if the stored marker was not sorted chronologically.
        remaining.sort_by_key(|target| target.started);
        let promoted = remaining.pop().expect("inherited is non-empty here");
        let remaining_retained =
            promoted.retained || remaining.iter().any(|target| target.retained);
        // The shared archive holds every pending attempt's audio, so keep it whenever any of them
        // — the discarded, promoted, or still-inherited attempts — was retained, or when the
        // primary transcript was deleted/replaced or owned by another note so ownership of the
        // current recording is unknown.
        let keep_archive =
            primary_unowned || retained || marker.preserve_existing_archive || remaining_retained;
        discard_target_chunks(
            &directory,
            &marker.primary,
            &marker.inherited,
            &marker.primary.transcript,
            keep_archive,
        )
        .await?;
        let preserve_archive = primary_unowned
            || marker.preserve_existing_archive
            || (keep_archive && !promoted.retained);
        let replacement = recovery_marker(
            &session,
            &promoted,
            &remaining,
            promoted.retained,
            preserve_archive,
        );
        return replace_marker(
            runtime,
            &session,
            replacement,
            (!primary_unowned).then_some(&marker.primary.transcript),
            !primary_unowned && retained && !remaining_retained,
        )
        .await;
    }

    let Some(index) = marker
        .inherited
        .iter()
        .position(|target| target.transcript.as_ref() == transcript.as_ref())
    else {
        return Err(failure(
            "This recording's recovery state changed; its audio was left untouched.",
        ));
    };
    if marker.inherited[index].retained != retained {
        return Err(failure(
            "This recording's recovery state changed; its audio was left untouched.",
        ));
    }
    let target_state = check_transcript(runtime, &session, &transcript).await?;
    if target_state == RecoveryTargetState::DeletedSession {
        return discard_recovery_artifacts_and_marker(
            runtime,
            vault,
            session,
            marker.primary.transcript,
            true,
        )
        .await;
    }
    let target_unowned = matches!(
        target_state,
        RecoveryTargetState::DeletedTranscript | RecoveryTargetState::ForeignTranscript
    );
    let mut remaining = marker.inherited.clone();
    remaining.remove(index);
    let remaining_retained = marker.retained || remaining.iter().any(|target| target.retained);
    let keep_archive =
        target_unowned || retained || marker.preserve_existing_archive || remaining_retained;
    discard_target_chunks(
        &directory,
        &marker.primary,
        &marker.inherited,
        &transcript,
        keep_archive,
    )
    .await?;
    // If the discarded inherited attempt was the last unresolved audio and the primary retry
    // already finished cleanly, finalize the pending marker now rather than leaving an empty one.
    if remaining.is_empty()
        && transcript_is_ended(runtime, &session, &marker.primary.transcript).await?
        && !has_any_recovery_audio(&directory).await?
    {
        discard_all_session_recovery_files(runtime, &session, directory, keep_archive).await?;
        return finalize_marker(
            runtime,
            session,
            marker.primary.transcript,
            FinalizeMarkerOptions {
                extra_closed_transcript: (!target_unowned).then_some(transcript),
                primary_transcript: PrimaryTranscriptClose::CloseIfPresent,
                discard_processing_audio: (!target_unowned && retained) || marker.retained,
                require_marker: true,
            },
        )
        .await;
    }
    let preserve_archive =
        target_unowned || marker.preserve_existing_archive || (keep_archive && !marker.retained);
    let replacement = recovery_marker(
        &session,
        &marker.primary,
        &remaining,
        marker.retained,
        preserve_archive,
    );
    replace_marker(
        runtime,
        &session,
        replacement,
        (!target_unowned).then_some(&transcript),
        !target_unowned && retained && !remaining_retained,
    )
    .await
}

/// The recorder's chunk directory, where it leaves a partial chunk it can't decode in place.
const RECOVERY_DIR: &str = "audio-recovery";

/// Whether a nonempty partial chunk the recorder couldn't decode is still waiting; recovery
/// can't transcribe it, so it isn't finished. Partial chunks belonging to already-deleted
/// transcripts are dropped so they do not block mixed recovery.
async fn unreadable_partial(
    runtime: &RuntimeHandle,
    session: &SessionId,
    directory: PathBuf,
    primary: CaptureTarget,
    inherited: Vec<CaptureTarget>,
    prepared: &HashSet<Arc<str>>,
    deleted_targets: &mut HashSet<Arc<str>>,
) -> Result<bool> {
    let partials = tokio::task::spawn_blocking(
        move || -> std::io::Result<Vec<(PathBuf, Option<Arc<str>>)>> {
            let entries = match std::fs::read_dir(directory.join(RECOVERY_DIR)) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Vec::new());
                }
                entries => entries?,
            };
            let mut unreadable = Vec::new();
            for entry in entries {
                let entry = entry?;
                let path = entry.path();
                let metadata = entry.metadata()?;
                if path
                    .extension()
                    .is_some_and(|extension| extension == "part")
                    && metadata.is_file()
                    && metadata.len() > 0
                    && takeaway_audio_utils::source_from_path(&path).is_err()
                {
                    let target = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .and_then(parse_chunk_name)
                        .and_then(|(started, _)| i64::try_from(started).ok())
                        .and_then(|started| {
                            resolve_started_at_target(started, &primary, &inherited)
                        })
                        .map(|target| target.transcript.clone());
                    unreadable.push((path, target));
                }
            }
            Ok(unreadable)
        },
    )
    .await
    .map_err(failure)?
    .map_err(failure)?;

    let mut to_remove = Vec::new();
    let mut unresolved = false;
    for (path, target) in partials {
        let deleted = match target {
            Some(transcript) if deleted_targets.contains(&transcript) => true,
            Some(transcript) if prepared.contains(&transcript) => false,
            Some(transcript) => match check_transcript(runtime, session, &transcript).await? {
                RecoveryTargetState::DeletedTranscript => {
                    deleted_targets.insert(transcript);
                    true
                }
                RecoveryTargetState::Present | RecoveryTargetState::MissingTranscript => false,
                RecoveryTargetState::LockedSession
                | RecoveryTargetState::DeletedSession
                | RecoveryTargetState::ForeignTranscript => {
                    return Err(ServiceError::Conflict);
                }
            },
            None => false,
        };
        if deleted {
            to_remove.push(path);
        } else {
            unresolved = true;
        }
    }
    if !to_remove.is_empty() {
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            for path in to_remove {
                match std::fs::remove_file(&path) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    result => result?,
                }
            }
            Ok(())
        })
        .await
        .map_err(failure)?
        .map_err(failure)?;
    }
    Ok(unresolved)
}

pub async fn release(directory: &Path, chunk: String) -> Result<()> {
    let directory = directory.to_path_buf();
    tokio::task::spawn_blocking(move || acknowledge_recovery_chunk(&directory, &chunk))
        .await
        .map_err(failure)?
        .map_err(failure)
}

/// Deletes "Don't save" audio once no chunk awaits transcription; false while one still does.
pub async fn delete_transcribed(
    directory: PathBuf,
    expected_sha256: Option<String>,
) -> Result<bool> {
    tokio::task::spawn_blocking(move || {
        delete_transcribed_capture_audio_with(&directory, |dir| {
            takeaway_fs_sync_core::audio::delete_version(dir, expected_sha256.as_deref())
                .map(|_| ())
        })
    })
    .await
    .map_err(failure)?
    .map_err(failure)
}

/// Removes the recorder's `.delete-audio-on-stop` marker so startup cleanup leaves the shared
/// archive alone. Returns true when the marker was present.
pub async fn remove_delete_on_stop(directory: PathBuf) -> Result<bool> {
    tokio::task::spawn_blocking(move || {
        let marker = directory.join(DELETE_ON_STOP);
        match std::fs::remove_file(&marker) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    })
    .await
    .map_err(failure)?
    .map_err(failure)
}

pub async fn acknowledge_finalization(
    runtime: &RuntimeHandle,
    session: SessionId,
    transcript: Arc<str>,
) -> Result<()> {
    finalize_marker(
        runtime,
        session,
        transcript,
        FinalizeMarkerOptions {
            extra_closed_transcript: None,
            primary_transcript: PrimaryTranscriptClose::RequirePresent,
            discard_processing_audio: false,
            require_marker: true,
        },
    )
    .await
}

#[derive(Clone, Copy)]
enum PrimaryTranscriptClose {
    Skip,
    CloseIfPresent,
    RequirePresent,
}

struct FinalizeMarkerOptions {
    extra_closed_transcript: Option<Arc<str>>,
    primary_transcript: PrimaryTranscriptClose,
    discard_processing_audio: bool,
    require_marker: bool,
}

async fn finalize_marker(
    runtime: &RuntimeHandle,
    session: SessionId,
    transcript: Arc<str>,
    options: FinalizeMarkerOptions,
) -> Result<()> {
    runtime.submit(move |services| async move {
        let mut statements = Vec::new();
        if !matches!(options.primary_transcript, PrimaryTranscriptClose::Skip) {
            let expected = matches!(
                options.primary_transcript,
                PrimaryTranscriptClose::RequirePresent
            )
            .then_some(1);
            statements.push(statement(
                "UPDATE transcripts SET ended_at_ms = COALESCE(ended_at_ms, CAST(unixepoch('now') * 1000 AS INTEGER)) WHERE id = ? AND session_id = ? AND deleted_at IS NULL",
                vec![json!(transcript), json!(session)],
                expected,
            ));
        }
        statements.push(statement(
            "DELETE FROM app_settings WHERE id = ? AND json_valid(value_json) AND json_extract(value_json, '$.transcriptId') = ?",
            vec![json!(format!("capture_lifecycle_pending:{}", session.0)), json!(transcript)],
            options.require_marker.then_some(1),
        ));
        if let Some(extra) = options.extra_closed_transcript {
            statements.push(statement(
                "UPDATE transcripts SET ended_at_ms = COALESCE(ended_at_ms, CAST(unixepoch('now') * 1000 AS INTEGER)) WHERE id = ? AND session_id = ? AND deleted_at IS NULL",
                vec![json!(extra), json!(session)],
                None,
            ));
        }
        if options.discard_processing_audio {
            statements.push(discard_processing_audio_statement(&session));
        }
        services.executor.execute_transaction(statements).await.map_err(failure)?;
        Ok(())
    })?.receive().await
}

pub fn chunk_interval(chunk: &RecoveryAudioChunk, started_at: i64) -> Interval {
    let offset = chunk.capture_started_at as i64 - started_at;
    Interval {
        start: chunk.start_ms as i64 + offset,
        end: chunk.end_ms as i64 + offset,
    }
}

struct BatchAdapter(CancellationToken);

impl BatchRuntime for BatchAdapter {
    fn emit(&self, _: BatchEvent) {}
    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

#[derive(Clone)]
pub struct Recovery {
    pub cancellation: CancellationToken,
    generation: Arc<AtomicU64>,
    serial: Arc<tokio::sync::RwLock<()>>,
}

impl Default for Recovery {
    fn default() -> Self {
        Self {
            cancellation: CancellationToken::new(),
            generation: Arc::new(AtomicU64::new(0)),
            serial: Default::default(),
        }
    }
}

impl Recovery {
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
    pub fn incident(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub async fn stop(&self) {
        self.cancellation.cancel();
        let _guard = self.serial.write().await;
    }

    /// The oldest page of recovery chunks strictly after `after` (a `(capture_started_at,
    /// start_ms)` cursor). Advancing the cursor past examined entries keeps a full page of failed
    /// chunks from blocking later ones.
    pub async fn chunks_after(
        directory: PathBuf,
        after: Option<(u64, u64)>,
    ) -> Result<Vec<RecoveryAudioChunk>> {
        tokio::task::spawn_blocking(move || list_recovery_chunks_after(&directory, after))
            .await
            .map_err(failure)?
            .map_err(failure)
    }

    pub async fn repair(
        &self,
        store: &TranscriptStore,
        session: SessionId,
        transcript: Arc<str>,
        chunk: RecoveryAudioChunk,
        gaps: Vec<Interval>,
        resolver: &RecoveryResolver,
    ) -> Result<()> {
        let _guard = self.serial.read().await;
        let generation = self.generation.load(Ordering::Acquire);
        self.check(generation)?;
        let snapshot = store.snapshot(transcript.clone())?.receive().await?;
        let offset =
            chunk.capture_started_at as i64 - snapshot.started_at + chunk.audio_start_ms as i64;
        let before = snapshot.words;
        let source = PathBuf::from(&chunk.path);
        // A gap stands for audio only the main recording holds; transcribe a copy of that stretch.
        // Copies, and the speech-only copy below, stay inside the recovery folder so deleting the
        // audio deletes them too.
        // Credentials first: offline or signed out, the chunk is not decoded for nothing.
        let mut params = tokio::select! {
            _ = self.cancellation.cancelled() => return Err(ServiceError::Cancelled),
            result = resolver(session.clone(), source.clone()) => result?,
        };
        if params.session_id != session.0.as_ref() || Path::new(&params.file_path) != source {
            return Err(ServiceError::Conflict);
        }
        let gap = chunk.id.ends_with(".gap");
        let expected_ms = chunk.end_ms.saturating_sub(chunk.audio_start_ms);
        let staged = source.clone();
        let (copy, path, speech) = tokio::task::spawn_blocking(
            move || -> std::io::Result<(tempfile::TempDir, PathBuf, Speech)> {
                let directory = staged
                    .parent()
                    .ok_or_else(|| std::io::Error::other("Invalid recovery chunk"))?;
                let copy = tempfile::Builder::new()
                    .prefix(".upload-")
                    .tempdir_in(directory)?;
                let mut path = staged.clone();
                if gap {
                    path = copy.path().join("audio.mp3");
                    write_gap_audio(&staged, &path)?;
                }
                let trimmed = copy.path().join("speech.mp3");
                // Unreadable audio is sent whole: the provider may still hear words in it.
                let speech = trim_silence(&path, &trimmed, expected_ms).unwrap_or_else(|error| {
                    tracing::warn!(%error, "speech detection failed; sending the whole chunk");
                    Speech::Unchanged
                });
                if matches!(speech, Speech::Trimmed(_)) {
                    path = trimmed;
                }
                // What trimming saves in billed seconds, measured rather than guessed (O11).
                let removed = match &speech {
                    Speech::Silent => expected_ms as f64 / 1000.,
                    Speech::Trimmed(map) => map.removed_seconds(),
                    Speech::Unchanged => 0.,
                };
                tracing::info!(
                    chunk_seconds = expected_ms as f64 / 1000.,
                    removed_seconds = removed,
                    "speech trimming"
                );
                Ok((copy, path, speech))
            },
        )
        .await
        .map_err(failure)?
        .map_err(failure)?;
        let output = if matches!(speech, Speech::Silent) {
            None
        } else {
            params.file_path = path
                .to_str()
                .ok_or_else(|| failure("Audio path is not valid UTF-8."))?
                .into();
            // Each hosted segment asks the resolver again, for a token that is still fresh.
            let fresh: takeaway_listener2_core::TokenSource = {
                let (resolver, session, source) =
                    (resolver.clone(), session.clone(), source.clone());
                Arc::new(move |refused: Option<String>| {
                    let (resolver, session, source) =
                        (resolver.clone(), session.clone(), source.clone());
                    super::hosted::refuse(refused);
                    Box::pin(async move {
                        super::hosted::renewal(resolver(session, source).await.map(|params| {
                            super::hosted::takeaway_token(&params.provider, params.api_key)
                        }))
                    })
                })
            };
            let run = takeaway_listener2_core::FRESH_TOKEN.scope(
                fresh,
                run_batch(Arc::new(BatchAdapter(self.cancellation.clone())), params),
            );
            let run = takeaway_listener2_core::MEETING_PIECE.scope((), run);
            Some(tokio::select! {
                _ = self.cancellation.cancelled() => return Err(ServiceError::Cancelled),
                result = run => result.map_err(super::hosted::transcription_failure)?,
            })
        };
        // From here the words are paid for: an audio incident meanwhile (a headset dropping out)
        // never throws them away, or the chunk would be sent, and billed, again. Only a stop does.
        self.stopped()?;
        let mut words = Vec::new();
        let mut hints = Vec::new();
        let mut text_bytes = 0;
        let channels = output.map(|output| output.response.results.channels);
        for channel in channels.into_iter().flatten() {
            let Some(alternative) = channel.alternatives.into_iter().next() else {
                continue;
            };
            for word in alternative.words {
                if !word.start.is_finite()
                    || !word.end.is_finite()
                    || word.start < 0.
                    || word.end < word.start
                {
                    return Err(failure("Provider returned invalid recovery timestamps."));
                }
                let text = format!("{} ", word.punctuated_word.unwrap_or(word.word));
                text_bytes += text.len();
                if words.len() >= MAX_WORDS || text_bytes > MAX_TEXT {
                    return Err(failure(
                        "Recovery transcript exceeds safe bounds; chunk retained.",
                    ));
                }
                let id = uuid::Uuid::new_v4().to_string();
                if let Some(speaker) = word.speaker {
                    hints.push(json!({
                        "id": format!("{id}:provider_speaker_index"), "word_id": id,
                        "type": "provider_speaker_index",
                        "value": json!({"channel": word.channel, "speaker_index": speaker}).to_string(),
                    }));
                }
                let (start, end) = match &speech {
                    Speech::Trimmed(map) => (
                        map.original_seconds(word.start),
                        map.original_seconds(word.end),
                    ),
                    _ => (word.start, word.end),
                };
                words.push(Word {
                    id,
                    text,
                    start_ms: (start * 1000.) as i64 + offset,
                    end_ms: (end * 1000.) as i64 + offset,
                    channel: word.channel,
                    extra: BTreeMap::new(),
                });
            }
        }
        // No words, from a successful call or a chunk nobody spoke in, means silence: the chunk is
        // done, not failed.
        self.stopped()?;
        store
            .repair(transcript, before, words, hints, gaps)?
            .receive()
            .await?;
        self.stopped()?;
        drop(copy);
        let directory = source
            .parent()
            .and_then(|path| path.parent())
            .ok_or_else(|| failure("Invalid recovery chunk path."))?;
        release(directory, chunk.id).await
    }

    fn stopped(&self) -> Result<()> {
        if self.cancellation.is_cancelled() {
            Err(ServiceError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn check(&self, generation: u64) -> Result<()> {
        if self.cancellation.is_cancelled() || self.generation.load(Ordering::Acquire) != generation
        {
            Err(ServiceError::Cancelled)
        } else {
            Ok(())
        }
    }
}

mod owner;
pub(super) use owner::{keeps_account_ids, recorded_by, stamp_account};
mod rows;
pub(crate) use rows::{at_once, is_busy, is_out_of_hours, is_refusal, send};
use rows::{busy_note_last, pieces_left};
pub use rows::{recover_session, recover_startup_rows};

#[cfg(test)]
mod tests {
    use super::*;

    /// A transcription service that answers one word, and bumps the recording's incident counter
    /// while it does, as a headset dropping out mid-upload would.
    struct Glitching(Recovery);

    impl wiremock::Respond for Glitching {
        fn respond(&self, _: &wiremock::Request) -> wiremock::ResponseTemplate {
            self.0.incident();
            wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "metadata": {},
                "results": { "channels": [{ "alternatives": [{
                    "transcript": "recovered",
                    "confidence": 1.0,
                    "words": [{
                        "word": "recovered", "start": 0.0, "end": 0.2,
                        "confidence": 1.0, "speaker": 0
                    }]
                }] }] }
            }))
        }
    }

    /// A note with one transcript and one second of speech-like recovery audio.
    async fn one_chunk(dir: &Path) -> (TranscriptStore, SessionId, Arc<str>, RecoveryAudioChunk) {
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: dir.join("db.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let session = runtime
            .create_note("Meeting".into())
            .unwrap()
            .receive()
            .await
            .unwrap()
            .summary
            .id;
        let transcript: Arc<str> = "transcript-switch".into();
        let (row, owner) = (transcript.clone(), session.clone());
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "INSERT INTO transcripts (id, session_id, started_at_ms) VALUES (?, ?, 1000)"
                            .into(),
                        vec![json!(row), json!(owner)],
                    )
                    .await
                    .map_err(failure)?;
                Ok(())
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        let session_dir = dir.join("session");
        std::fs::create_dir_all(session_dir.join("audio-recovery")).unwrap();
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let path = session_dir.join("audio-recovery").join("1000-0-1000-0.mp3");
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..16_000 {
            let t = i as f32 / 16_000.0;
            writer
                .write_sample((8000.0 * (t * 220.0 * std::f32::consts::TAU).sin()) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
        let chunk = list_recovery_chunks_after(&session_dir, None)
            .unwrap()
            .remove(0);
        (TranscriptStore(runtime), session, transcript, chunk)
    }

    fn params(
        session: SessionId,
        path: PathBuf,
        provider: takeaway_listener2_core::BatchProvider,
        base_url: String,
        api_key: String,
    ) -> BatchParams {
        BatchParams {
            trim_pauses: false,
            session_id: session.0.to_string(),
            provider,
            file_path: path.to_string_lossy().into_owned(),
            model: Some("nova-3".into()),
            base_url,
            api_key,
            languages: Vec::new(),
            keywords: Vec::new(),
            num_speakers: None,
            min_speakers: None,
            max_speakers: None,
            known_speakers: Vec::new(),
        }
    }

    /// Every Authorization header a server was sent.
    async fn auths(server: &wiremock::MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter_map(|r| {
                r.headers
                    .get("authorization")?
                    .to_str()
                    .ok()
                    .map(str::to_owned)
            })
            .collect()
    }

    #[tokio::test]
    async fn a_switch_to_an_own_key_mid_hosted_run_never_sends_that_key_to_takeaway() {
        use wiremock::matchers::{method, path, path_regex};
        let dir = tempfile::tempdir().unwrap();
        let (store, session, transcript, chunk) = one_chunk(dir.path()).await;
        let hosted = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("POST"))
            .and(path("/stt/jobs"))
            .respond_with(
                wiremock::ResponseTemplate::new(202).set_body_json(json!({ "id": "chunk_x" })),
            )
            .mount(&hosted)
            .await;
        // The account's token runs out mid-job.
        wiremock::Mock::given(method("GET"))
            .and(path_regex("^/stt/jobs/.+"))
            .respond_with(wiremock::ResponseTemplate::new(401).set_body_string("sign in again"))
            .mount(&hosted)
            .await;
        // The person switches to their own provider while it runs.
        let asked = Arc::new(AtomicU64::new(0));
        let base = format!("{}/stt", hosted.uri());
        let resolver: RecoveryResolver = Arc::new(move |session, path| {
            let (base, n) = (base.clone(), asked.fetch_add(1, Ordering::SeqCst));
            Box::pin(async move {
                Ok(if n == 0 {
                    params(
                        session,
                        path,
                        takeaway_listener2_core::BatchProvider::Takeaway,
                        base,
                        "account-token".into(),
                    )
                } else {
                    params(
                        session,
                        path,
                        takeaway_listener2_core::BatchProvider::Deepgram,
                        "https://api.deepgram.example/v1".into(),
                        "sk-own-key".into(),
                    )
                })
            })
        });
        let result = Recovery::default()
            .repair(
                &store,
                session,
                transcript,
                chunk,
                vec![Interval {
                    start: 0,
                    end: 1000,
                }],
                &resolver,
            )
            .await;
        assert!(
            result.is_err(),
            "the hosted run ends; its retry starts with the new settings"
        );
        let sent = auths(&hosted).await;
        assert!(!sent.is_empty());
        assert!(
            sent.iter().all(|auth| !auth.contains("sk-own-key")),
            "{sent:?}"
        );
    }

    #[tokio::test]
    async fn a_switch_to_hosted_mid_own_key_run_never_sends_the_account_token_to_the_provider() {
        use wiremock::matchers::method;
        let dir = tempfile::tempdir().unwrap();
        let (store, session, transcript, chunk) = one_chunk(dir.path()).await;
        let provider = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "metadata": {},
                "results": { "channels": [{ "alternatives": [{
                    "transcript": "own", "confidence": 1.0,
                    "words": [{ "word": "own", "start": 0.0, "end": 0.2, "confidence": 1.0 }]
                }] }] }
            })))
            .mount(&provider)
            .await;
        let asked = Arc::new(AtomicU64::new(0));
        let base = format!("{}/v1", provider.uri());
        let resolver: RecoveryResolver = Arc::new(move |session, path| {
            let (base, n) = (base.clone(), asked.fetch_add(1, Ordering::SeqCst));
            Box::pin(async move {
                Ok(if n == 0 {
                    params(
                        session,
                        path,
                        takeaway_listener2_core::BatchProvider::Deepgram,
                        base,
                        "sk-own-key".into(),
                    )
                } else {
                    params(
                        session,
                        path,
                        takeaway_listener2_core::BatchProvider::Takeaway,
                        "https://takeaway.example/stt".into(),
                        "account-token".into(),
                    )
                })
            })
        });
        Recovery::default()
            .repair(
                &store,
                session,
                transcript,
                chunk,
                vec![Interval {
                    start: 0,
                    end: 1000,
                }],
                &resolver,
            )
            .await
            .unwrap();
        let sent = auths(&provider).await;
        assert!(!sent.is_empty());
        assert!(
            sent.iter().all(|auth| !auth.contains("account-token")),
            "{sent:?}"
        );
    }

    #[tokio::test]
    async fn a_hosted_chunk_whose_token_runs_out_mid_job_asks_the_resolver_again() {
        use wiremock::matchers::{header, method, path, path_regex};
        let dir = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: dir.path().join("db.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let session = runtime
            .create_note("Meeting".into())
            .unwrap()
            .receive()
            .await
            .unwrap()
            .summary
            .id;
        let transcript: Arc<str> = "transcript-token".into();
        let (row, owner) = (transcript.clone(), session.clone());
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "INSERT INTO transcripts (id, session_id, started_at_ms) VALUES (?, ?, 1000)"
                            .into(),
                        vec![json!(row), json!(owner)],
                    )
                    .await
                    .map_err(failure)?;
                Ok(())
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        let store = TranscriptStore(runtime.clone());

        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("POST"))
            .and(path("/stt/jobs"))
            .respond_with(
                wiremock::ResponseTemplate::new(202).set_body_json(json!({ "id": "chunk_x" })),
            )
            .mount(&server)
            .await;
        // The job is checked with the token it went in with, which has run out by then.
        wiremock::Mock::given(method("GET"))
            .and(path_regex("^/stt/jobs/.+"))
            .and(header("authorization", "Bearer token-1"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "metadata": {},
                "results": { "channels": [{ "alternatives": [{
                    "transcript": "recovered", "confidence": 1.0,
                    "words": [{ "word": "recovered", "start": 0.0, "end": 0.2,
                        "confidence": 1.0, "speaker": 0 }]
                }] }] }
            })))
            .mount(&server)
            .await;
        wiremock::Mock::given(method("GET"))
            .and(path_regex("^/stt/jobs/.+"))
            .respond_with(wiremock::ResponseTemplate::new(401).set_body_string("sign in again"))
            .mount(&server)
            .await;

        let session_dir = dir.path().join("session");
        std::fs::create_dir_all(session_dir.join("audio-recovery")).unwrap();
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let path = session_dir.join("audio-recovery").join("1000-0-1000-0.mp3");
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..16_000 {
            let t = i as f32 / 16_000.0;
            let sample = 8000.0 * (t * 220.0 * std::f32::consts::TAU).sin();
            writer.write_sample(sample as i16).unwrap();
        }
        writer.finalize().unwrap();
        let chunk = list_recovery_chunks_after(&session_dir, None)
            .unwrap()
            .remove(0);

        // Each ask of the resolver hands out the next token, as the account's would.
        let issued = Arc::new(AtomicU64::new(0));
        let base_url = format!("{}/stt", server.uri());
        let resolver: RecoveryResolver = Arc::new(move |session, path| {
            let (base_url, n) = (base_url.clone(), issued.fetch_add(1, Ordering::SeqCst));
            Box::pin(async move {
                Ok(BatchParams {
                    session_id: session.0.to_string(),
                    provider: takeaway_listener2_core::BatchProvider::Takeaway,
                    file_path: path.to_string_lossy().into_owned(),
                    model: None,
                    base_url,
                    api_key: format!("token-{n}"),
                    languages: Vec::new(),
                    keywords: Vec::new(),
                    num_speakers: None,
                    min_speakers: None,
                    max_speakers: None,
                    known_speakers: Vec::new(),
                    trim_pauses: false,
                })
            })
        });
        Recovery::default()
            .repair(
                &store,
                session,
                transcript.clone(),
                chunk,
                vec![Interval {
                    start: 0,
                    end: 1000,
                }],
                &resolver,
            )
            .await
            .unwrap();
        let words = store
            .snapshot(transcript)
            .unwrap()
            .receive()
            .await
            .unwrap()
            .words;
        assert_eq!(words.len(), 1, "transcribed, never 'Sign in'");
    }

    #[tokio::test]
    async fn a_mic_glitch_after_the_words_came_back_keeps_them_and_sends_the_chunk_once() {
        let dir = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: dir.path().join("db.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let session = runtime
            .create_note("Meeting".into())
            .unwrap()
            .receive()
            .await
            .unwrap()
            .summary
            .id;
        let transcript: Arc<str> = "transcript-glitch".into();
        let (row, owner) = (transcript.clone(), session.clone());
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "INSERT INTO transcripts (id, session_id, started_at_ms) VALUES (?, ?, 1000)"
                            .into(),
                        vec![json!(row), json!(owner)],
                    )
                    .await
                    .map_err(failure)?;
                Ok(())
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        let store = TranscriptStore(runtime.clone());

        let recovery = Recovery::default();
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(Glitching(recovery.clone()))
            .mount(&server)
            .await;

        // One second of speech-like tone, so it isn't trimmed away as silence.
        let session_dir = dir.path().join("session");
        std::fs::create_dir_all(session_dir.join("audio-recovery")).unwrap();
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let path = session_dir.join("audio-recovery").join("1000-0-1000-0.mp3");
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..16_000 {
            let t = i as f32 / 16_000.0;
            let sample = 8000.0 * (t * 220.0 * std::f32::consts::TAU).sin();
            writer.write_sample(sample as i16).unwrap();
        }
        writer.finalize().unwrap();
        let chunk = list_recovery_chunks_after(&session_dir, None)
            .unwrap()
            .remove(0);

        let base_url = format!("{}/v1", server.uri());
        let resolver: RecoveryResolver = Arc::new(move |session, path| {
            let base_url = base_url.clone();
            Box::pin(async move {
                Ok(BatchParams {
                    session_id: session.0.to_string(),
                    provider: takeaway_listener2_core::BatchProvider::Deepgram,
                    file_path: path.to_string_lossy().into_owned(),
                    model: Some("nova-3".into()),
                    base_url,
                    api_key: "fixture-key".into(),
                    languages: Vec::new(),
                    keywords: Vec::new(),
                    num_speakers: None,
                    min_speakers: None,
                    max_speakers: None,
                    known_speakers: Vec::new(),
                    trim_pauses: false,
                })
            })
        });
        recovery
            .repair(
                &store,
                session,
                transcript.clone(),
                chunk,
                vec![Interval {
                    start: 0,
                    end: 1000,
                }],
                &resolver,
            )
            .await
            .unwrap();
        let words = store
            .snapshot(transcript)
            .unwrap()
            .receive()
            .await
            .unwrap()
            .words;
        assert_eq!(words.len(), 1, "the paid-for words are kept");
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "sent once"
        );
        assert!(
            !path.exists(),
            "the chunk is done, never queued to send again"
        );
    }
}
