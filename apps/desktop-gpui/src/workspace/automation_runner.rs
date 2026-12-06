use std::{
    collections::HashSet,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use desktop_runtime::{
    CancellationToken, Reply, Result, RuntimeHandle, ServiceError, Services, SessionId,
};
use serde_json::{Value, json};
use takeaway_agent_access::MeetingExport;

use super::{
    automations::{already_processed, workflow_configured},
    mutations::{NOW, decode_json_text, failure, statement, transaction},
    open_note::brief::BriefOutcome,
};

fn active_runs() -> &'static Mutex<HashSet<String>> {
    static RUNS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    RUNS.get_or_init(Mutex::default)
}

struct RunGuard(String);

impl RunGuard {
    fn acquire(workflow: &str, session: &SessionId) -> Result<Self> {
        let key = format!("{workflow}:{}", session.0);
        if !active_runs()
            .lock()
            .map_err(|_| failure("Automation execution state is unavailable"))?
            .insert(key.clone())
        {
            return Err(failure("This automation is already running for the note"));
        }
        Ok(Self(key))
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        if let Ok(mut runs) = active_runs().lock() {
            runs.remove(&self.0);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    BeforeMeeting,
    NoteEnhanced,
    MeetingCompleted,
}

pub fn matching_workflows(
    runtime: &RuntimeHandle,
    trigger: Trigger,
    session: SessionId,
) -> Result<Reply<Vec<Arc<str>>>> {
    runtime.read(
        desktop_runtime::CancellationToken::new(),
        move |services| async move {
            let rows = services
                .executor
                .execute(
                    "SELECT value_json FROM app_settings WHERE id='automation_workflows'".into(),
                    vec![],
                )
                .await
                .map_err(failure)?;
            let Some(raw) = rows.first().and_then(|row| row["value_json"].as_str()) else {
                return Ok(Vec::new());
            };
            let workflows = decode_json_text(raw)?;
            let trigger = match trigger {
                Trigger::BeforeMeeting => "before_meeting",
                Trigger::NoteEnhanced => "note_enhanced",
                Trigger::MeetingCompleted => "meeting_completed",
            };
            let workflows = workflows
                .as_array()
                .ok_or_else(|| failure("Invalid automation workflow storage"))?;
            if workflows.len() > 100 {
                return Err(failure("Automation dispatch exceeds 100 workflows"));
            }
            Ok(workflows
                .iter()
                .filter(|workflow| {
                    workflow["enabled"] == true
                        && workflow["trigger"] == trigger
                        && workflow_configured(workflow)
                        && !already_processed(workflow, &session.0)
                })
                .filter_map(|workflow| workflow["id"].as_str().map(Arc::from))
                .collect())
        },
    )
}

/// Runs one workflow for the note. Orchestration and file writes run on the service executor
/// and every read or write is its own short database job, so a slow export never holds up
/// note opens and saves. Quitting starts no further step; the run still records.
pub fn run(
    runtime: &RuntimeHandle,
    workflow_id: Arc<str>,
    session: SessionId,
) -> Result<Reply<String>> {
    runtime.service(move |database| async move {
        let _guard = RunGuard::acquire(&workflow_id, &session)?;
        let (workflow, export) = {
            let (workflow_id, session) = (workflow_id.clone(), session.clone());
            database
                .submit(move |services| async move {
                    let rows = services
                        .executor
                        .execute(
                            "SELECT value_json FROM app_settings WHERE id='automation_workflows'"
                                .into(),
                            vec![],
                        )
                        .await
                        .map_err(failure)?;
                    let raw = rows
                        .first()
                        .and_then(|row| row["value_json"].as_str())
                        .ok_or_else(|| failure("Automation was removed"))?;
                    let workflows = decode_json_text(raw)?;
                    let workflow = workflows
                        .as_array()
                        .and_then(|rows| rows.iter().find(|row| row["id"] == workflow_id.as_ref()))
                        .ok_or_else(|| failure("Automation was removed"))?
                        .clone();
                    if workflow["enabled"] != true {
                        return Err(failure("Enable this automation before running it"));
                    }
                    if !workflow_configured(&workflow) {
                        return Err(failure("Configure each automation step first"));
                    }
                    if already_processed(&workflow, &session.0) {
                        return Err(failure(
                            "This automation already processed the note; automatic replay is blocked",
                        ));
                    }
                    let export = takeaway_agent_access::get_meeting_export(
                        services.db.pool(),
                        session.0.to_string(),
                    )
                    .await
                    .map_err(failure)?;
                    Ok((workflow, export))
                })?
                .receive()
                .await?
        };
        let steps = workflow["steps"]
            .as_array()
            .ok_or_else(|| failure("Invalid steps"))?;
        if steps.len() > 32 {
            return Err(failure("Automation exceeds 32 steps"));
        }
        let record = |status: &'static str, detail: String, reserve: bool| {
            record_run(
                &database,
                workflow_id.clone(),
                session.clone(),
                status,
                detail,
                reserve,
            )
        };
        let mut results = Vec::new();
        let quitting = || database.shutdown_requested.is_cancelled();
        if quitting() {
            return Err(failure("Takeaway is quitting; run the automation again later"));
        }
        record(
            "running",
            "Dispatch started; verify destinations before retrying an interrupted run".into(),
            true,
        )
        .await?;
        for (index, step) in steps.iter().enumerate() {
            let result = if quitting() {
                Err(failure("Takeaway quit before this step"))
            } else {
                execute_step(step, &export)
            };
            match result {
                Ok(detail) => results.push(detail),
                Err(error) => {
                    let detail = format!(
                        "Step {}: {}. Completed: {}. Verify destinations before allowing a retry.",
                        index + 1,
                        error,
                        results.join(" · ")
                    );
                    record("error", detail.clone(), false).await?;
                    return Err(failure(detail));
                }
            }
        }
        record("success", results.join(" · "), false).await?;
        Ok(results.join(" · "))
    })
}

/// Stores the workflow's last run, reserving the note against replay when `reserve` is set.
fn record_run(
    runtime: &Services,
    id: Arc<str>,
    session: SessionId,
    status: &'static str,
    detail: String,
    reserve: bool,
) -> impl Future<Output = Result<()>> + 'static {
    let reply = runtime.submit(move |services| async move {
        let rows = services
            .executor
            .execute(
                "SELECT value_json FROM app_settings WHERE id='automation_workflows'".into(),
                vec![],
            )
            .await
            .map_err(failure)?;
        let raw = rows
            .first()
            .and_then(|row| row["value_json"].as_str())
            .ok_or(ServiceError::Conflict)?;
        let mut workflows = decode_json_text(raw)?;
        let workflow = workflows
            .as_array_mut()
            .and_then(|rows| rows.iter_mut().find(|row| row["id"] == id.as_ref()))
            .ok_or(ServiceError::Conflict)?;
        let date = services
            .executor
            .execute(format!("SELECT {NOW} AS value"), vec![])
            .await
            .map_err(failure)?;
        if reserve && already_processed(workflow, &session.0) {
            return Err(ServiceError::Conflict);
        }
        workflow["lastRun"] =
            json!({"at":date[0]["value"],"status":status,"detail":detail,"sessionId":session.0});
        if reserve {
            let mut ids = workflow["processedSessionIds"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            ids.retain(|id| id.as_str() != Some(&session.0));
            ids.push(json!(session.0));
            if ids.len() > 50 {
                ids.drain(..ids.len() - 50);
            }
            workflow["processedSessionIds"] = json!(ids);
        }
        let encoded = serde_json::to_string(&workflows).map_err(failure)?;
        let encoded = if serde_json::from_str::<Value>(raw).is_ok_and(|value| value.is_string()) {
            json!(encoded).to_string()
        } else {
            encoded
        };
        transaction(&services.executor,vec![statement(format!("UPDATE app_settings SET value_json=?,updated_at={NOW} WHERE id='automation_workflows' AND value_json=?"),vec![json!(encoded),json!(raw)],Some(1))]).await
    });
    async move { reply?.receive().await }
}

pub fn allow_retry(
    runtime: &RuntimeHandle,
    workflow_id: Arc<str>,
    session: SessionId,
) -> Result<Reply<()>> {
    runtime.submit(move |services| async move {
        let _guard=RunGuard::acquire(&workflow_id,&session)?;
        let rows=services.executor.execute("SELECT value_json FROM app_settings WHERE id='automation_workflows'".into(),vec![]).await.map_err(failure)?;
        let raw=rows.first().and_then(|row| row["value_json"].as_str()).ok_or(ServiceError::Conflict)?;
        let mut workflows=decode_json_text(raw)?;
        let workflow=workflows.as_array_mut().and_then(|rows| rows.iter_mut().find(|row| row["id"]==workflow_id.as_ref())).ok_or(ServiceError::Conflict)?;
        if let Some(ids)=workflow["processedSessionIds"].as_array_mut() {ids.retain(|id| id.as_str()!=Some(&session.0));}
        let encoded=serde_json::to_string(&workflows).map_err(failure)?;
        let encoded=if serde_json::from_str::<Value>(raw).is_ok_and(|value| value.is_string()) {json!(encoded).to_string()} else {encoded};
        transaction(&services.executor,vec![statement(format!("UPDATE app_settings SET value_json=?,updated_at={NOW} WHERE id='automation_workflows' AND value_json=?"),vec![json!(encoded),json!(raw)],Some(1))]).await
    })
}

/// Runs one step of a workflow or starter.
fn execute_step(step: &Value, export: &MeetingExport) -> Result<String> {
    match step["type"].as_str().unwrap_or("") {
        "markdown_export" => write_export(step, export),
        "pre_meeting_brief" => Err(failure(
            "Pre-meeting brief steps run before a meeting starts",
        )),
        _ => Err(failure("Unknown automation step")),
    }
}

/// The starter automations: one settings-backed step each, run before workflows.
/// Markdown re-exports after every meeting.
struct StarterRun {
    trigger: Trigger,
    kind: &'static str,
    enabled: &'static str,
    target: &'static str,
    last_run: &'static str,
}

const STARTERS: [StarterRun; 1] = [StarterRun {
    trigger: Trigger::MeetingCompleted,
    kind: "markdown_export",
    enabled: "automation_markdown_export_enabled",
    target: "automation_markdown_export_directory",
    last_run: "automation_markdown_export_last_run",
}];

pub fn run_starters(
    runtime: &RuntimeHandle,
    trigger: Trigger,
    session: SessionId,
) -> Result<Reply<Vec<String>>> {
    // Like `run`, file writes stay off the database queue.
    runtime.service(move |database| async move {
        let rows = database
            .submit(|services| async move {
                services
                    .executor
                    .execute(
                        "SELECT id, value_json FROM app_settings WHERE id LIKE 'automation\\_%' ESCAPE '\\'"
                            .into(),
                        vec![],
                    )
                    .await
                    .map_err(failure)
            })?
            .receive()
            .await?;
        let setting = |key: &str| starter_setting(&rows, key);
        let mut export = None;
        let mut messages = Vec::new();
        for StarterRun {
            trigger: when,
            kind,
            enabled,
            target,
            last_run,
        } in STARTERS
        {
            // Quitting starts no further export.
            if database.shutdown_requested.is_cancelled() {
                break;
            }
            if when != trigger || setting(enabled) != true {
                continue;
            }
            let step = match setting(target) {
                Value::String(directory) if !directory.trim().is_empty() => {
                    json!({"type": kind, "directory": directory.trim()})
                }
                _ => continue,
            };
            let _guard = RunGuard::acquire(kind, &session)?;
            if export.is_none() {
                let session = session.clone();
                export = Some(
                    database
                        .submit(move |services| async move {
                            takeaway_agent_access::get_meeting_export(
                                services.db.pool(),
                                session.0.to_string(),
                            )
                            .await
                            .map_err(failure)
                        })?
                        .receive()
                        .await?,
                );
            }
            let result = execute_step(&step, export.as_ref().unwrap());
            let (status, detail) = match &result {
                Ok(detail) => ("success", detail.clone()),
                Err(error) => ("error", error.to_string()),
            };
            record_starter_last_run(&database, last_run, status, detail.clone()).await?;
            messages.push(detail);
        }
        Ok(messages)
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BriefAutomationSchedule {
    pub max_lead_minutes: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreMeetingBriefRun {
    /// A brief was generated and persisted into the note.
    Written,
    /// No brief is needed for this meeting (already processed, note has content, no context,
    /// or the meeting already started). The scheduler can mark the event done permanently.
    DoneNoOp,
    /// Not due yet or cancelled; the scheduler should re-check later.
    RetryLater,
}

pub fn brief_automation_schedule(
    runtime: &RuntimeHandle,
) -> Result<Reply<BriefAutomationSchedule>> {
    runtime.read(
        desktop_runtime::CancellationToken::new(),
        move |services| async move {
            let rows = services
                .executor
                .execute(
                    "SELECT id, value_json FROM app_settings WHERE id IN (
                        'automation_pre_meeting_brief_enabled',
                        'automation_pre_meeting_brief_config',
                        'automation_workflows'
                    )"
                    .into(),
                    vec![],
                )
                .await
                .map_err(failure)?;
            let configs = collect_active_brief_configs(&rows, None);
            let max_lead_minutes = configs.iter().map(|config| config.lead_minutes).max();
            Ok(BriefAutomationSchedule { max_lead_minutes })
        },
    )
}

struct BriefConfigEntry {
    workflow_id: Option<Arc<str>>,
    lead_minutes: u32,
}

fn collect_active_brief_configs(
    rows: &[Value],
    existing_session: Option<&SessionId>,
) -> Vec<BriefConfigEntry> {
    let setting = |key: &str| starter_setting(rows, key);
    let mut configs = Vec::new();
    if setting("automation_pre_meeting_brief_enabled") == true
        && existing_session.is_none_or(|session| {
            !delivered(&setting("automation_pre_meeting_brief_processed"), session)
        })
    {
        let lead_minutes = super::automations::parse_brief_config(
            setting("automation_pre_meeting_brief_config")
                .as_str()
                .unwrap_or_default(),
        );
        configs.push(BriefConfigEntry {
            workflow_id: None,
            lead_minutes,
        });
    }
    if let Some(raw) = setting("automation_workflows").as_str()
        && let Ok(workflows) = serde_json::from_str::<Value>(raw)
    {
        for workflow in workflows.as_array().into_iter().flatten() {
            if workflow["enabled"] != true
                || workflow["trigger"] != "before_meeting"
                || !workflow_configured(workflow)
                || existing_session.is_some_and(|session| already_processed(workflow, &session.0))
            {
                continue;
            }
            let Some(id) = workflow["id"].as_str().map(Arc::<str>::from) else {
                continue;
            };
            let mut max_lead: Option<u32> = None;
            for step in workflow["steps"].as_array().into_iter().flatten() {
                if step["type"] == "pre_meeting_brief" {
                    let lead_minutes = step["leadMinutes"]
                        .as_u64()
                        .and_then(|m| u32::try_from(m).ok())
                        .filter(|m| (1..=120).contains(m))
                        .unwrap_or(super::automations::DEFAULT_BRIEF_LEAD_MINUTES);
                    max_lead = Some(max_lead.map_or(lead_minutes, |best| best.max(lead_minutes)));
                }
            }
            if let Some(lead_minutes) = max_lead {
                configs.push(BriefConfigEntry {
                    workflow_id: Some(id),
                    lead_minutes,
                });
            }
        }
    }
    configs
}

async fn record_brief_outcome(
    database: &Services,
    configs: &[BriefConfigEntry],
    session: Option<&SessionId>,
    status: &'static str,
    detail: &str,
    reserve: bool,
) {
    // Record each active configuration independently so one stale/conflicting record write
    // never blocks recording the remaining configurations.
    for config in configs {
        match &config.workflow_id {
            None => {
                if reserve
                    && let Some(session) = session
                    && let Err(error) = reserve_starter(
                        database,
                        "automation_pre_meeting_brief_processed",
                        session.clone(),
                    )
                    .await
                {
                    tracing::warn!(%error, "failed to reserve pre-meeting brief starter");
                }
                if let Err(error) = record_starter_last_run(
                    database,
                    "automation_pre_meeting_brief_last_run",
                    status,
                    detail.to_owned(),
                )
                .await
                {
                    tracing::warn!(%error, "failed to record pre-meeting brief starter status");
                }
            }
            Some(workflow_id) => {
                if let Some(session) = session
                    && let Err(error) = record_run(
                        database,
                        workflow_id.clone(),
                        session.clone(),
                        status,
                        detail.to_owned(),
                        reserve,
                    )
                    .await
                {
                    tracing::warn!(
                        %error,
                        workflow_id = %workflow_id,
                        "failed to record pre-meeting brief workflow run"
                    );
                }
            }
        }
    }
}

fn combine_cancellation(
    caller: &CancellationToken,
    shutdown: &CancellationToken,
) -> (CancellationToken, Option<tokio::task::JoinHandle<()>>) {
    let combined = CancellationToken::new();
    if caller.is_cancelled() || shutdown.is_cancelled() {
        combined.cancel();
        return (combined, None);
    }
    let caller = caller.clone();
    let shutdown = shutdown.clone();
    let target = combined.clone();
    let forwarder = tokio::spawn(async move {
        tokio::select! {
            _ = caller.cancelled() => target.cancel(),
            _ = shutdown.cancelled() => target.cancel(),
            _ = target.cancelled() => {}
        }
    });
    (combined, Some(forwarder))
}

/// Runs pre-meeting brief automations for an existing session.
pub fn run_pre_meeting_briefs(
    runtime: &RuntimeHandle,
    ai: Arc<crate::meeting::ai::AiServices>,
    session: SessionId,
    minutes_until_start: i64,
) -> Result<Reply<PreMeetingBriefRun>> {
    run_pre_meeting_briefs_with_options(
        runtime,
        ai,
        session,
        minutes_until_start,
        None,
        CancellationToken::new(),
    )
}

pub fn run_pre_meeting_briefs_with_options(
    runtime: &RuntimeHandle,
    ai: Arc<crate::meeting::ai::AiServices>,
    session: SessionId,
    minutes_until_start: i64,
    start_ms: Option<i64>,
    cancel: CancellationToken,
) -> Result<Reply<PreMeetingBriefRun>> {
    let handle = runtime.clone();
    runtime.service(move |database| async move {
        let rows = database
            .submit(|services| async move {
                services
                    .executor
                    .execute(
                        "SELECT id, value_json FROM app_settings WHERE id LIKE 'automation\\_%' ESCAPE '\\'"
                            .into(),
                        vec![],
                    )
                    .await
                    .map_err(failure)
            })?
            .receive()
            .await?;
        let active = collect_active_brief_configs(&rows, Some(&session));
        if active.is_empty() {
            return Ok(PreMeetingBriefRun::DoneNoOp);
        }
        if !active
            .iter()
            .any(|config| minutes_until_start <= i64::from(config.lead_minutes))
        {
            return Ok(PreMeetingBriefRun::RetryLater);
        }

        let _guard = RunGuard::acquire("pre_meeting_brief", &session)?;
        let (combined_cancel, forwarder) =
            combine_cancellation(&cancel, &database.shutdown_requested);
        let outcome = super::open_note::brief::prepare_brief_for_session(
            &handle,
            &ai,
            session.clone(),
            start_ms,
            combined_cancel,
        )
        .await;
        if let Some(forwarder) = forwarder {
            forwarder.abort();
        }
        match outcome {
            Ok(BriefOutcome::Written) => {
                record_brief_outcome(
                    &database,
                    &active,
                    Some(&session),
                    "success",
                    "Prepared pre-meeting brief",
                    true,
                )
                .await;
                Ok(PreMeetingBriefRun::Written)
            }
            Ok(BriefOutcome::SkippedNonEmpty) => {
                record_brief_outcome(
                    &database,
                    &active,
                    Some(&session),
                    "success",
                    "Skipped: note already has content",
                    true,
                )
                .await;
                Ok(PreMeetingBriefRun::DoneNoOp)
            }
            Ok(BriefOutcome::SkippedNoContext | BriefOutcome::SkippedExpired) => {
                Ok(PreMeetingBriefRun::DoneNoOp)
            }
            Ok(BriefOutcome::SkippedRescheduled) | Err(ServiceError::Cancelled) => Ok(PreMeetingBriefRun::RetryLater),
            Err(error) => {
                record_brief_outcome(
                    &database,
                    &active,
                    Some(&session),
                    "error",
                    &error.to_string(),
                    false,
                )
                .await;
                Err(error)
            }
        }
    })
}

/// Runs pre-meeting brief automations for a scheduled calendar event without creating an
/// orphan empty note when no usable context exists.
pub fn run_pre_meeting_briefs_for_event(
    runtime: &RuntimeHandle,
    ai: Arc<crate::meeting::ai::AiServices>,
    event_id: Arc<str>,
    viewer: Option<Arc<str>>,
    minutes_until_start: i64,
    start_ms: Option<i64>,
    cancel: CancellationToken,
) -> Result<Reply<PreMeetingBriefRun>> {
    let handle = runtime.clone();
    runtime.service(move |database| async move {
        let existing_session = {
            let event_id = event_id.clone();
            database
                .submit(move |services| async move {
                    super::calendar::find_event_session(&services.executor, &event_id).await
                })?
                .receive()
                .await?
        };
        let rows = database
            .submit(|services| async move {
                services
                    .executor
                    .execute(
                        "SELECT id, value_json FROM app_settings WHERE id LIKE 'automation\\_%' ESCAPE '\\'"
                            .into(),
                        vec![],
                    )
                    .await
                    .map_err(failure)
            })?
            .receive()
            .await?;
        let active = collect_active_brief_configs(&rows, existing_session.as_ref());
        if active.is_empty() {
            return Ok(PreMeetingBriefRun::DoneNoOp);
        }
        if !active
            .iter()
            .any(|config| minutes_until_start <= i64::from(config.lead_minutes))
        {
            return Ok(PreMeetingBriefRun::RetryLater);
        }

        let guard_session = existing_session
            .clone()
            .unwrap_or_else(|| SessionId(format!("event:{event_id}").into()));
        let _guard = RunGuard::acquire("pre_meeting_brief", &guard_session)?;
        let (combined_cancel, forwarder) =
            combine_cancellation(&cancel, &database.shutdown_requested);
        let outcome = super::open_note::brief::prepare_brief_for_event(
            &handle,
            &ai,
            event_id,
            viewer,
            start_ms,
            combined_cancel,
        )
        .await;
        if let Some(forwarder) = forwarder {
            forwarder.abort();
        }
        match outcome {
            Ok((BriefOutcome::Written, session)) => {
                record_brief_outcome(
                    &database,
                    &active,
                    session.as_ref(),
                    "success",
                    "Prepared pre-meeting brief",
                    true,
                )
                .await;
                Ok(PreMeetingBriefRun::Written)
            }
            Ok((BriefOutcome::SkippedNonEmpty, session)) => {
                record_brief_outcome(
                    &database,
                    &active,
                    session.as_ref(),
                    "success",
                    "Skipped: note already has content",
                    true,
                )
                .await;
                Ok(PreMeetingBriefRun::DoneNoOp)
            }
            Ok((BriefOutcome::SkippedNoContext | BriefOutcome::SkippedExpired, _)) => {
                Ok(PreMeetingBriefRun::DoneNoOp)
            }
            Ok((BriefOutcome::SkippedRescheduled, _)) | Err(ServiceError::Cancelled) => Ok(PreMeetingBriefRun::RetryLater),
            Err(error) => {
                record_brief_outcome(
                    &database,
                    &active,
                    existing_session.as_ref(),
                    "error",
                    &error.to_string(),
                    false,
                )
                .await;
                Err(error)
            }
        }
    })
}

async fn record_starter_last_run(
    database: &Services,
    last_run_key: &'static str,
    status: &str,
    detail: String,
) -> Result<()> {
    let record = json!({
        "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "status": status,
        "detail": detail,
    });
    database
        .submit(move |services| async move {
            super::automations::set_settings(
                &services.executor,
                vec![(last_run_key, json!(record.to_string()))],
            )
            .await
        })?
        .receive()
        .await
}

/// A starter setting; booleans and strings, with lists as JSON strings.
fn starter_setting(rows: &[Value], key: &str) -> Value {
    rows.iter()
        .find(|row| row["id"] == key)
        .and_then(|row| serde_json::from_str(row["value_json"].as_str()?).ok())
        .unwrap_or(Value::Null)
}

fn nested(setting: Value) -> Value {
    setting
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .unwrap_or(Value::Null)
}

fn delivered(processed: &Value, session: &SessionId) -> bool {
    nested(processed.clone())
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(&session.0)))
}

/// Adds the note to a starter's delivered list, re-read in the same job so concurrent runs for
/// other notes keep their entries.
async fn reserve_starter(runtime: &Services, key: &'static str, session: SessionId) -> Result<()> {
    runtime
        .submit(move |services| async move {
            let rows = services
                .executor
                .execute(
                    "SELECT id, value_json FROM app_settings WHERE id=?".into(),
                    vec![json!(key)],
                )
                .await
                .map_err(failure)?;
            let processed = starter_setting(&rows, key);
            if delivered(&processed, &session) {
                return Err(failure("This automation already ran for the note"));
            }
            let mut seen = nested(processed).as_array().cloned().unwrap_or_default();
            seen.push(json!(session.0));
            if seen.len() > 50 {
                seen.drain(..seen.len() - 50);
            }
            super::automations::set_settings(
                &services.executor,
                vec![(key, json!(Value::Array(seen).to_string()))],
            )
            .await
        })?
        .receive()
        .await
}

fn write_export(step: &Value, export: &MeetingExport) -> Result<String> {
    let directory = step["directory"]
        .as_str()
        .filter(|directory| !directory.trim().is_empty())
        .ok_or_else(|| failure("Choose an export directory"))?;
    let options = &step["options"];
    let include = |key| options[key].as_bool().unwrap_or(true);
    let mut filtered = export.clone();
    if !include("include_memo") {
        filtered.meeting.note = None;
    }
    if !include("include_summary") {
        filtered.meeting.summaries.clear();
    }
    if !include("include_transcript") {
        filtered.transcripts.clear();
    }
    if !include("include_action_items") {
        filtered.meeting.action_items.clear();
    }
    if filtered.meeting.note.is_none()
        && filtered.meeting.summaries.is_empty()
        && filtered.transcripts.is_empty()
        && filtered.meeting.action_items.is_empty()
    {
        return Err(failure("No selected content to export"));
    }
    let date = export
        .meeting
        .started_at
        .get(..10)
        .filter(|date| !date.is_empty())
        .unwrap_or_else(|| export.meeting.created_at.get(..10).unwrap_or(""));
    let title = if export.meeting.title.trim().is_empty() {
        "Untitled meeting"
    } else {
        export.meeting.title.trim()
    };
    let custom = options["filename"].as_str().unwrap_or("").trim();
    let stem = if custom.is_empty() {
        format!("{date} {title}")
    } else {
        custom
            .split("{title}")
            .map(|part| part.replace("{date}", date))
            .collect::<Vec<_>>()
            .join(title)
    };
    let stem = if stem.to_lowercase().ends_with(".md") {
        &stem[..stem.len() - 3]
    } else {
        &stem
    };
    let mut safe = stem
        .chars()
        .map(|ch| {
            if ch.is_control() || "<>:\"/\\|?*".contains(ch) {
                '_'
            } else {
                ch
            }
        })
        .collect::<String>();
    while safe.len() > 180 {
        safe.pop();
    }
    safe = safe.trim_matches([' ', '.']).to_owned();
    if safe.is_empty() {
        safe = "Untitled meeting".into();
    }
    let reserved = safe.split('.').next().unwrap_or("").to_ascii_uppercase();
    if matches!(reserved.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (reserved.len() == 4
            && (reserved.starts_with("COM") || reserved.starts_with("LPT"))
            && matches!(reserved.as_bytes()[3], b'1'..=b'9'))
    {
        safe.insert(0, '_');
    }
    if include("include_id_suffix") {
        safe.push_str(&format!(
            " [{}]",
            export.meeting.id.chars().take(8).collect::<String>()
        ));
    }
    let directory = PathBuf::from(directory);
    std::fs::create_dir_all(&directory).map_err(failure)?;
    let path = directory.join(format!("{safe}.md"));
    let exists = match std::fs::read_to_string(&path) {
        Ok(content) => {
            let marker = format!("- ID: `{}`", export.meeting.id);
            let mut lines = content.lines();
            if lines.find(|line| line.starts_with("- ID: `")) != Some(marker.as_str())
                || !lines
                    .next()
                    .is_some_and(|line| line.starts_with("- Date: "))
            {
                return Err(failure("Export filename belongs to another file"));
            }
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(failure(error)),
    };
    let mut temporary = tempfile::Builder::new()
        .prefix(".takeaway-export-")
        .tempfile_in(&directory)
        .map_err(failure)?;
    temporary
        .write_all(format!("{}\n", filtered.to_markdown()).as_bytes())
        .map_err(failure)?;
    temporary.as_file().sync_all().map_err(failure)?;
    if exists {
        temporary
            .as_file()
            .set_permissions(std::fs::metadata(&path).map_err(failure)?.permissions())
            .map_err(failure)?;
        temporary.persist(&path).map_err(failure)?;
    } else {
        temporary.persist_noclobber(&path).map_err(failure)?;
    }
    Ok(path.to_string_lossy().into_owned())
}
