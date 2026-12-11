use std::sync::Arc;

use ractor::{Actor, ActorProcessingErr, ActorRef, ActorStatus};
use tokio::sync::oneshot;
use tokio::time::{Duration, timeout};

use super::children;
use super::tests::{SessionStopProbe, test_ctx, test_state};
use crate::actors::RecMsg;

struct FinalizationGate;

#[ractor::async_trait]
impl Actor for FinalizationGate {
    type Msg = ();
    type State = (Option<oneshot::Sender<()>>, Option<oneshot::Receiver<()>>);
    type Arguments = Self::State;

    async fn pre_start(
        &self,
        _myself: ActorRef<()>,
        args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        Ok(args)
    }

    async fn post_stop(
        &self,
        _myself: ActorRef<()>,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        let _ = state.0.take().unwrap().send(());
        let _ = state.1.take().unwrap().await;
        Ok(())
    }
}

async fn record_audio(recorder: &ractor::ActorCell) {
    let recorder: ActorRef<RecMsg> = recorder.clone().into();
    let audio = Arc::from(vec![0.1_f32; crate::actors::SAMPLE_RATE as usize]);
    assert_eq!(
        ractor::call_t!(recorder, RecMsg::AudioSingle, 1000, audio).unwrap(),
        crate::actors::RecorderEnqueueResult::Accepted,
    );
}

#[tokio::test]
async fn next_recorder_runs_while_previous_source_finalizes() {
    let _writer_slots = crate::actors::recorder::reserve_test_writer_slots(2).await;
    let vault = tempfile::tempdir().unwrap();
    let (supervisor, supervisor_task) = Actor::spawn(None, SessionStopProbe, ()).await.unwrap();
    let mut previous_ctx = test_ctx();
    previous_ctx.app_dir = vault.path().to_path_buf();
    previous_ctx.params.session_id = uuid::Uuid::new_v4().to_string();
    let recorder = children::spawn_recorder(supervisor.get_cell(), &previous_ctx)
        .await
        .unwrap();
    record_audio(&recorder).await;
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let (source, source_task) =
        Actor::spawn(None, FinalizationGate, (Some(entered_tx), Some(release_rx)))
            .await
            .unwrap();
    let mut previous = test_state(previous_ctx);
    previous.recorder_cell = Some(recorder.clone());
    previous.source_cell = Some(source.get_cell());
    let shutdown =
        tokio::spawn(
            async move { children::shutdown_children(&mut previous, "session_stop").await },
        );
    timeout(Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recorder.get_status(), ActorStatus::Running);

    let mut next_ctx = test_ctx();
    next_ctx.app_dir = vault.path().to_path_buf();
    next_ctx.params.session_id = uuid::Uuid::new_v4().to_string();
    let (next_supervisor, next_supervisor_task) =
        Actor::spawn(None, SessionStopProbe, ()).await.unwrap();
    let next_recorder = children::spawn_recorder(next_supervisor.get_cell(), &next_ctx)
        .await
        .expect("previous finalization must not reserve the next meeting's recorder");
    record_audio(&next_recorder).await;
    release_tx.send(()).unwrap();
    timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap();
    source_task.await.unwrap();
    assert_eq!(next_recorder.get_status(), ActorStatus::Running);
    record_audio(&next_recorder).await;
    next_recorder
        .stop_and_wait(None, Some(Duration::from_secs(5)))
        .await
        .unwrap();
    assert!(
        vault
            .path()
            .join(&next_ctx.params.session_id)
            .join("audio.mp3")
            .metadata()
            .unwrap()
            .len()
            > 0
    );
    supervisor.stop(None);
    next_supervisor.stop(None);
    supervisor_task.await.unwrap();
    next_supervisor_task.await.unwrap();
}
