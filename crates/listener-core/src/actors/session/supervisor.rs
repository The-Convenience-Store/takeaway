mod children;
#[cfg(test)]
mod reliability_tests;

use ractor::concurrency::Duration;
use ractor::{Actor, ActorCell, ActorProcessingErr, ActorRef, SupervisionEvent};
use tracing::Instrument;

use crate::actors::session::types::{
    SessionConfigUpdate, SessionContext, session_span, session_supervisor_name,
};

use self::children::ChildKind;

const RECORDER_RETRY_DELAY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionLifecycle {
    Running,
    Stopping,
}

struct ScheduledTimer(
    ractor::concurrency::JoinHandle<Result<(), ractor::MessagingErr<SessionMsg>>>,
);

impl Drop for ScheduledTimer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub struct SessionState {
    ctx: SessionContext,
    source_cell: Option<ActorCell>,
    recorder_cell: Option<ActorCell>,
    source_restarts: takeaway_supervisor::RestartTracker,
    recorder_restarts: takeaway_supervisor::RestartTracker,
    recorder_retry: Option<ScheduledTimer>,
    lifecycle: SessionLifecycle,
}

impl SessionState {
    fn is_stopping(&self) -> bool {
        self.lifecycle == SessionLifecycle::Stopping
    }

    fn begin_shutdown(&mut self) {
        self.lifecycle = SessionLifecycle::Stopping;
        self.recorder_retry = None;
    }

    fn schedule_recorder_retry(&mut self, myself: &ActorRef<SessionMsg>) {
        if self.is_stopping() {
            return;
        }
        let timer = myself.send_after(RECORDER_RETRY_DELAY, || SessionMsg::RetryRecorder);
        self.recorder_retry = Some(ScheduledTimer(timer));
    }
}

pub struct SessionActor;

pub enum SessionMsg {
    Shutdown,
    RetryRecorder,
    SourceHealthy,
    UpdateConfig(SessionConfigUpdate),
}

#[ractor::async_trait]
impl Actor for SessionActor {
    type Msg = SessionMsg;
    type State = SessionState;
    type Arguments = SessionContext;

    async fn pre_start(
        &self,
        myself: ActorRef<Self::Msg>,
        ctx: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        let session_id = ctx.params.session_id.clone();
        let span = session_span(&session_id);

        async {
            let (recorder_cell, recorder_retry) =
                match children::spawn_recorder(myself.get_cell(), &ctx).await {
                    Ok(cell) => (Some(cell), None),
                    Err(error) => {
                        emit_storage_error(&ctx, &error.to_string());
                        let timer =
                            myself.send_after(RECORDER_RETRY_DELAY, || SessionMsg::RetryRecorder);
                        (None, Some(ScheduledTimer(timer)))
                    }
                };
            let source_ref =
                children::spawn_source(myself.get_cell(), &ctx, recorder_cell.as_ref().cloned())
                    .await
                    .map_err(|e| -> ActorProcessingErr { Box::new(e) })?;

            Ok(SessionState {
                ctx,
                source_cell: Some(source_ref.get_cell()),
                recorder_cell,
                source_restarts: takeaway_supervisor::RestartTracker::new(),
                recorder_restarts: takeaway_supervisor::RestartTracker::new(),
                recorder_retry,
                lifecycle: SessionLifecycle::Running,
            })
        }
        .instrument(span)
        .await
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            SessionMsg::SourceHealthy => state.source_restarts.reset(),
            SessionMsg::Shutdown => {
                state.begin_shutdown();
                children::shutdown_children(state, "session_stop").await;
                myself.stop(None);
            }
            SessionMsg::RetryRecorder => {
                state.recorder_retry = None;
                if !state.is_stopping() && state.recorder_cell.is_none() {
                    state
                        .recorder_restarts
                        .maybe_reset(&children::RECORDER_RESTART_BUDGET);
                    if !children::try_restart_recorder(myself.get_cell(), state).await {
                        state.schedule_recorder_retry(&myself);
                    }
                }
            }
            SessionMsg::UpdateConfig(update) => update_config(state, update),
        }
        Ok(())
    }

    async fn handle_supervisor_evt(
        &self,
        myself: ActorRef<Self::Msg>,
        message: SupervisionEvent,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        let span = session_span(&state.ctx.params.session_id);
        async {
            state
                .recorder_restarts
                .maybe_reset(&children::RECORDER_RESTART_BUDGET);

            if state.is_stopping() {
                return Ok(());
            }

            match message {
                SupervisionEvent::ActorStarted(_) | SupervisionEvent::ProcessGroupChanged(_) => {}

                SupervisionEvent::ActorTerminated(cell, _, reason) => {
                    match children::identify_child(state, &cell) {
                        Some(ChildKind::Source) => {
                            tracing::info!(?reason, "source_terminated_attempting_restart");
                            state.source_cell = None;
                            let is_device_change = reason.as_deref() == Some("device_change");
                            if !children::try_restart_source(
                                myself.get_cell(),
                                state,
                                !is_device_change,
                            )
                            .await
                            {
                                tracing::error!("source_restart_limit_exceeded_meltdown");
                                meltdown(myself, state).await;
                            }
                        }
                        Some(ChildKind::Recorder) => {
                            tracing::info!(?reason, "recorder_terminated_attempting_restart");
                            state.recorder_cell = None;
                            children::sync_source_recorder(state).await;
                            emit_storage_error(
                                &state.ctx,
                                reason.as_deref().unwrap_or("Audio saving stopped"),
                            );
                            state.schedule_recorder_retry(&myself);
                        }
                        None => {
                            tracing::warn!("unknown_child_terminated");
                        }
                    }
                }
                SupervisionEvent::ActorFailed(cell, error) => {
                    match children::identify_child(state, &cell) {
                        Some(ChildKind::Source) => {
                            tracing::warn!(?error, "source_failed_attempting_restart");
                            state.source_cell = None;
                            if !children::try_restart_source(myself.get_cell(), state, true).await {
                                tracing::error!("source_restart_limit_exceeded_meltdown");
                                meltdown(myself, state).await;
                            }
                        }
                        Some(ChildKind::Recorder) => {
                            tracing::warn!(?error, "recorder_failed_attempting_restart");
                            state.recorder_cell = None;
                            children::sync_source_recorder(state).await;
                            emit_storage_error(&state.ctx, &error.to_string());
                            state.schedule_recorder_retry(&myself);
                        }
                        None => {
                            tracing::warn!("unknown_child_failed");
                        }
                    }
                }
            }

            Ok(())
        }
        .instrument(span)
        .await
    }
    async fn post_stop(
        &self,
        _myself: ActorRef<Self::Msg>,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        state.begin_shutdown();
        children::shutdown_children(state, "session_stop").await;
        if state.ctx.params.retain_audio == Some(false)
            && !state.ctx.params.preserve_existing_archive
        {
            let dir = crate::actors::recorder::find_session_dir(
                &state.ctx.app_dir,
                &state.ctx.params.session_id,
            );
            if let Err(error) = tokio::task::spawn_blocking(move || {
                crate::actors::recorder::delete_transcribed_capture_audio(&dir).map(|_| ())
            })
            .await?
            {
                let error = format!("audio_deletion_failed: {error}");
                state
                    .ctx
                    .runtime
                    .emit_error(crate::SessionErrorEvent::AudioError {
                        session_id: state.ctx.params.session_id.clone(),
                        error: error.clone(),
                        device: None,
                        is_fatal: false,
                    });
                return Err(std::io::Error::other(error).into());
            }
        }
        Ok(())
    }
}

fn emit_storage_error(ctx: &SessionContext, error: &str) {
    ctx.runtime
        .emit_error(crate::SessionErrorEvent::AudioError {
            session_id: ctx.params.session_id.clone(),
            error: format!("audio_storage_unavailable: {error}"),
            device: None,
            is_fatal: false,
        });
}

pub async fn spawn_session_supervisor(
    ctx: SessionContext,
) -> Result<(ActorCell, tokio::task::JoinHandle<()>), ActorProcessingErr> {
    let supervisor_name = session_supervisor_name(&ctx.params.session_id);
    let (actor_ref, handle) = Actor::spawn(Some(supervisor_name), SessionActor, ctx).await?;
    Ok((actor_ref.get_cell(), handle))
}

pub(crate) async fn spawn_linked_session_supervisor(
    ctx: SessionContext,
    supervisor: ActorCell,
) -> Result<(ActorCell, tokio::task::JoinHandle<()>), ActorProcessingErr> {
    let supervisor_name = session_supervisor_name(&ctx.params.session_id);
    let (actor_ref, handle) =
        Actor::spawn_linked(Some(supervisor_name), SessionActor, ctx, supervisor).await?;
    Ok((actor_ref.get_cell(), handle))
}

fn update_config(state: &mut SessionState, update: SessionConfigUpdate) {
    if update.session_id != state.ctx.params.session_id {
        return;
    }

    state.ctx.params.languages = update.languages;
    state.ctx.params.participant_human_ids = update.participant_human_ids;
    state.ctx.params.self_human_id = update.self_human_id;
    state.ctx.params.speaker_assignments = update.speaker_assignments;
}

async fn meltdown(myself: ActorRef<SessionMsg>, state: &mut SessionState) {
    state.begin_shutdown();
    children::shutdown_children(state, "meltdown").await;
    myself.stop(Some("restart_limit_exceeded".to_string()));
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Instant, SystemTime};

    use ractor::ActorStatus;
    use takeaway_audio::{AudioProvider, CaptureConfig, CaptureStream};
    use takeaway_supervisor::RestartTracker;

    use super::*;
    use crate::{
        ListenerRuntime, SessionDataEvent, SessionErrorEvent, SessionProgressEvent,
        actors::SessionParams,
    };

    struct TestRuntime;

    impl takeaway_storage::StorageRuntime for TestRuntime {
        fn global_base(&self) -> Result<PathBuf, takeaway_storage::Error> {
            Ok(std::env::temp_dir())
        }

        fn vault_base(&self) -> Result<PathBuf, takeaway_storage::Error> {
            Ok(std::env::temp_dir())
        }
    }

    impl ListenerRuntime for TestRuntime {
        fn emit_lifecycle(&self, _event: crate::SessionLifecycleEvent) {}

        fn emit_progress(&self, _event: SessionProgressEvent) {}

        fn emit_error(&self, _event: SessionErrorEvent) {}

        fn emit_data(&self, _event: SessionDataEvent) {}
    }

    impl AudioProvider for TestRuntime {
        fn open_capture(
            &self,
            _config: CaptureConfig,
        ) -> Result<CaptureStream, takeaway_audio::Error> {
            Ok(CaptureStream::new(futures_util::stream::pending()))
        }
        fn open_speaker_capture(
            &self,
            _sample_rate: u32,
            _chunk_size: usize,
        ) -> Result<CaptureStream, takeaway_audio::Error> {
            unimplemented!()
        }
        fn open_mic_capture(
            &self,
            _device: Option<String>,
            _sample_rate: u32,
            _chunk_size: usize,
        ) -> Result<CaptureStream, takeaway_audio::Error> {
            unimplemented!()
        }
        fn default_device_name(&self) -> String {
            "test".to_string()
        }
        fn list_mic_devices(&self) -> Vec<String> {
            vec![]
        }
        fn play_silence(&self) -> std::sync::mpsc::Sender<()> {
            let (tx, _rx) = std::sync::mpsc::channel();
            tx
        }
        fn play_bytes(&self, _bytes: &'static [u8]) -> std::sync::mpsc::Sender<()> {
            let (tx, _rx) = std::sync::mpsc::channel();
            tx
        }
        fn probe_mic(&self, _device: Option<String>) -> Result<(), takeaway_audio::Error> {
            Ok(())
        }
        fn probe_speaker(&self) -> Result<(), takeaway_audio::Error> {
            Ok(())
        }
    }

    struct StopProbe {
        label: &'static str,
        tx: tokio::sync::mpsc::UnboundedSender<&'static str>,
    }

    #[ractor::async_trait]
    impl Actor for StopProbe {
        type Msg = ();
        type State = ();
        type Arguments = ();

        async fn pre_start(
            &self,
            _myself: ActorRef<Self::Msg>,
            _args: Self::Arguments,
        ) -> Result<Self::State, ActorProcessingErr> {
            Ok(())
        }

        async fn post_stop(
            &self,
            _myself: ActorRef<Self::Msg>,
            _state: &mut Self::State,
        ) -> Result<(), ActorProcessingErr> {
            let _ = self.tx.send(self.label);
            Ok(())
        }
    }

    pub(super) struct SessionStopProbe;

    #[ractor::async_trait]
    impl Actor for SessionStopProbe {
        type Msg = SessionMsg;
        type State = ();
        type Arguments = ();

        async fn pre_start(
            &self,
            _myself: ActorRef<Self::Msg>,
            _args: Self::Arguments,
        ) -> Result<Self::State, ActorProcessingErr> {
            Ok(())
        }
    }

    pub(super) fn test_ctx() -> SessionContext {
        SessionContext {
            runtime: Arc::new(TestRuntime),
            audio: Arc::new(TestRuntime),
            capture_id: None,
            requested_transcription_mode: crate::TranscriptionMode::Batch,
            params: SessionParams {
                retain_audio: None,
                session_id: "session".to_string(),
                languages: vec![],
                onboarding: false,
                transcription_mode: crate::TranscriptionMode::Batch,
                model: "test-model".to_string(),
                base_url: "http://localhost:1234".to_string(),
                api_key: "test-key".to_string(),
                keywords: vec![],
                mic_device: None,
                participant_human_ids: vec![],
                self_human_id: None,
                speaker_assignments: vec![],
                capture_started_at_ms: None,
                preserve_existing_archive: false,
            },
            app_dir: std::env::temp_dir(),
            started_at_instant: Instant::now(),
            started_at_system: SystemTime::now(),
        }
    }

    pub(super) fn test_state(ctx: SessionContext) -> SessionState {
        SessionState {
            ctx,
            source_cell: None,
            recorder_cell: None,
            source_restarts: RestartTracker::new(),
            recorder_restarts: RestartTracker::new(),
            recorder_retry: None,
            lifecycle: SessionLifecycle::Running,
        }
    }

    #[tokio::test]
    async fn recorder_failure_keeps_the_session_running() {
        let (supervisor, supervisor_task) = Actor::spawn(None, SessionStopProbe, ()).await.unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (recorder, recorder_task) = Actor::spawn(
            None,
            StopProbe {
                label: "recorder",
                tx,
            },
            (),
        )
        .await
        .unwrap();
        let mut state = test_state(test_ctx());
        state.recorder_cell = Some(recorder.get_cell());
        SessionActor
            .handle_supervisor_evt(
                supervisor.clone(),
                SupervisionEvent::ActorFailed(
                    recorder.get_cell(),
                    std::io::Error::other("No space left on device").into(),
                ),
                &mut state,
            )
            .await
            .unwrap();
        assert!(!state.is_stopping());
        assert!(state.recorder_cell.is_none());
        supervisor_task.abort();
        recorder_task.abort();
    }

    #[tokio::test]
    async fn shutdown_children_waits_in_source_recorder_order() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (source_ref, _) = Actor::spawn(
            None,
            StopProbe {
                label: "source",
                tx: tx.clone(),
            },
            (),
        )
        .await
        .unwrap();
        let (recorder_ref, _) = Actor::spawn(
            None,
            StopProbe {
                label: "recorder",
                tx,
            },
            (),
        )
        .await
        .unwrap();

        let mut state = test_state(test_ctx());
        state.source_cell = Some(source_ref.get_cell());
        state.recorder_cell = Some(recorder_ref.get_cell());

        children::shutdown_children(&mut state, "test_shutdown").await;

        let first = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let second = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();

        assert_eq!([first, second], ["source", "recorder"]);
        assert_eq!(source_ref.get_status(), ActorStatus::Stopped);
        assert_eq!(recorder_ref.get_status(), ActorStatus::Stopped);
    }
}
