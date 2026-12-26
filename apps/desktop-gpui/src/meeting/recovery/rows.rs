//! The recovery passes, each holding its note's lease, which a new recording may take over.

use super::*;

/// Transcribes what each interrupted capture left behind, holding that note's activity lease so
/// a recording or upload can't start in it meanwhile. A note already busy is left for later.
pub async fn recover_startup_rows(
    runtime: &RuntimeHandle,
    vault: PathBuf,
    activities: Activities,
    resolver: RecoveryResolver,
    rows: Vec<serde_json::Value>,
) -> Result<Vec<InterruptedCapture>> {
    let mut reports = Vec::new();
    for row in rows {
        let session = row["id"]
            .as_str()
            .and_then(|id| id.strip_prefix("capture_lifecycle_pending:"))
            .map(|id| SessionId(id.into()));
        let lease = match session.map(|session| activities.acquire_for_recovery(session)) {
            Some(Ok(lease)) => Some(lease),
            Some(Err(ServiceError::Busy)) => continue,
            Some(Err(error)) => return Err(error),
            None => None,
        };
        let stop = lease.as_ref().map(|(_, stop)| stop.clone());
        if let Some(report) = recover_marker_row(
            runtime,
            &vault,
            &activities,
            &resolver,
            row,
            stop.unwrap_or_default(),
        )
        .await?
        {
            // Sent as each settles: quitting mid-pass must not lose it.
            send_completed(runtime, &report);
            let refused = report.result.as_ref().is_err_and(is_refusal);
            if report.result.as_ref().is_err_and(is_busy) {
                *activities
                    .busy_note
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some(report.session.clone());
            }
            reports.push(report);
            if refused {
                break;
            }
        }
    }
    Ok(reports)
}

/// Resumes interrupted-capture recovery for one session after it becomes accessible (for example
/// once a locked note is revealed). Returns `Ok(None)` if no marker exists, the note is still
/// locked/orphaned, or another capture/upload/recovery activity already holds the session.
pub async fn recover_session(
    runtime: &RuntimeHandle,
    vault: PathBuf,
    activities: Activities,
    resolver: RecoveryResolver,
    session: SessionId,
) -> Result<Option<InterruptedCapture>> {
    let (_lease, stop) = match activities.acquire_for_recovery(session.clone()) {
        Ok(lease) => lease,
        Err(ServiceError::Busy) => return Ok(None),
        Err(error) => return Err(error),
    };
    let key = format!("capture_lifecycle_pending:{}", session.0);
    let rows = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "SELECT a.id, a.value_json, COALESCE(s.title, '') AS title \
                     FROM app_settings a \
                     LEFT JOIN sessions s ON s.id = substr(a.id, 27) \
                     WHERE a.id = ? \
                     LIMIT 1"
                        .into(),
                    vec![json!(key)],
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    let report = recover_marker_row(runtime, &vault, &activities, &resolver, row, stop).await?;
    if let Some(report) = &report {
        send_completed(runtime, report);
    }
    Ok(report)
}

fn send_completed(runtime: &RuntimeHandle, report: &InterruptedCapture) {
    if report.result.is_ok() {
        crate::product::local::webhooks::dispatch(
            runtime,
            crate::product::local::webhooks::Trigger::MeetingCompleted,
            report.session.clone(),
        );
    }
}

/// Each note's pieces of audio still on disk.
pub(super) async fn pieces_left(
    vault: &Path,
    rows: &[serde_json::Value],
) -> Result<std::collections::HashMap<SessionId, usize>> {
    let directories: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            row["id"]
                .as_str()?
                .strip_prefix("capture_lifecycle_pending:")
        })
        .filter_map(|id| {
            let session = SessionId(id.into());
            let directory = crate::meeting::retention::session_directory(vault, &session).ok()?;
            Some((session, directory.join("audio-recovery")))
        })
        .collect();
    tokio::task::spawn_blocking(move || {
        directories
            .into_iter()
            .map(|(session, directory)| {
                let left = std::fs::read_dir(directory).map_or(0, |entries| {
                    entries
                        .flatten()
                        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                        .count()
                });
                (session, left)
            })
            .collect()
    })
    .await
    .map_err(failure)
}

/// The note that was refused as busy goes last this time.
pub(super) fn busy_note_last(activities: &Activities, rows: &mut [serde_json::Value]) {
    let busy = activities
        .busy_note
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .take();
    if let Some(busy) = busy
        && let Some(at) = rows.iter().position(|row| {
            row["id"]
                .as_str()
                .is_some_and(|id| id.ends_with(busy.0.as_ref()))
        })
    {
        rows.rotate_left(at + 1);
    }
}

/// An answer every chunk would get, such as signed out, out of hours, paused or busy. Sending
/// more chunks in the same pass only spends uploads.
pub(crate) fn is_refusal(error: &ServiceError) -> bool {
    use desktop_runtime::TranscriptionErrorKind as Kind;
    match error.transcription_kind() {
        Some(kind) => {
            matches!(
                kind,
                Kind::SignedOut | Kind::KeyRefused | Kind::OutOfHours | Kind::Paused
            ) || is_busy(error)
        }
        // The app's own answers before any request: no session (typed), or no plan.
        None => {
            matches!(error, ServiceError::SignedOut(_))
                || error.to_string() == crate::product::account::PLAN_LIMIT
        }
    }
}

/// The plan's hours are used up, as the service or the app's own plan check says it.
pub(crate) fn is_out_of_hours(error: &ServiceError) -> bool {
    error.transcription_kind() == Some(desktop_runtime::TranscriptionErrorKind::OutOfHours)
        || error.to_string() == crate::product::account::PLAN_LIMIT
}

/// The service can't take it just now; nothing is wrong with the audio or the account.
pub(crate) fn is_busy(error: &ServiceError) -> bool {
    use desktop_runtime::TranscriptionErrorKind as Kind;
    matches!(
        error.transcription_kind(),
        Some(Kind::ProviderDown | Kind::RateLimited | Kind::NoRoute)
    )
}

/// How many pieces go up at once: two, as Platform allows, once a backlog has built up. Until one
/// gets through they go alone, so a refusal costs one upload.
pub(crate) fn at_once(waiting: usize, answered: bool) -> usize {
    if answered && waiting >= 4 { 2 } else { 1 }
}

/// Sends these pieces of one transcript side by side: where each ends, and how it went.
pub(crate) async fn send(
    recovery: &Recovery,
    store: &TranscriptStore,
    session: &SessionId,
    target: &CaptureTarget,
    resolver: &RecoveryResolver,
    pieces: Vec<RecoveryAudioChunk>,
) -> Vec<(u64, Result<()>)> {
    futures::future::join_all(pieces.into_iter().map(|chunk| {
        let gap = chunk_interval(&chunk, target.started);
        async move {
            let end = gap.end.max(0) as u64;
            let sent = recovery
                .repair(
                    store,
                    session.clone(),
                    target.transcript.clone(),
                    chunk,
                    vec![gap],
                    resolver,
                )
                .await;
            (end, sent)
        }
    }))
    .await
}

/// A backlog after a break goes up two at a time, once a first piece alone got through. The first
/// failure leaves the rest to the pass that follows, which keeps count and knows what stops it.
/// A refusal that isn't just a busy service is returned: that pass sends nothing more.
pub(super) async fn catch_up(
    recovery: &Recovery,
    (runtime, resolver, store, directory, session): (
        &RuntimeHandle,
        &RecoveryResolver,
        &TranscriptStore,
        &Path,
        &SessionId,
    ),
    primary: &CaptureTarget,
    inherited: &[CaptureTarget],
    earliest_ms: u64,
) -> Result<()> {
    let mut cursor = None;
    let mut answered = false;
    loop {
        let Ok(chunks) = Recovery::chunks_after(directory.to_path_buf(), cursor).await else {
            return Ok(());
        };
        let Some(last) = chunks.last() else {
            return Ok(());
        };
        cursor = Some((last.capture_started_at, last.start_ms));
        let mut own: Vec<_> = chunks
            .into_iter()
            .filter(|chunk| {
                chunk.capture_started_at >= earliest_ms
                    && resolve_chunk_target(chunk, primary, inherited)
                        .is_some_and(|target| target.transcript == primary.transcript)
            })
            .collect();
        if at_once(own.len(), true) < 2
            || !matches!(
                ensure_recovery_transcript_ready(runtime, store, session, primary).await,
                Ok(TargetReady::Ready)
            )
        {
            continue;
        }
        while own.len() >= 2 {
            let next = own.drain(..if answered { 2 } else { 1 }).collect();
            for (_, result) in send(recovery, store, session, primary, resolver, next).await {
                if let Err(error) = result {
                    return if is_refusal(&error) && !is_busy(&error) {
                        Err(error)
                    } else {
                        Ok(())
                    };
                }
            }
            answered = true;
        }
    }
}
