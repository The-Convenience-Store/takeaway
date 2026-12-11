use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use ractor::{ActorRef, rpc::CallResult};

use crate::{
    ListenerRuntime, SessionDataEvent,
    actors::{ChannelMode, RecMsg, RecorderEnqueueResult, SAMPLE_RATE},
};
use takeaway_vad_masking::VadMask;

use super::SourceFrame;

const AUDIO_AMPLITUDE_THROTTLE: Duration = Duration::from_millis(100);
const RECORDER_DISPATCH_CAPACITY: usize = 32;
const RECORDER_RPC_TIMEOUT: Duration = Duration::from_millis(100);
const RECORDER_BACKPRESSURE_TIMEOUT: Duration = Duration::from_secs(2);
const RECORDER_BACKPRESSURE_RETRY_DELAY: Duration = Duration::from_millis(25);
const DROPOUT_WINDOW_SAMPLES: usize = SAMPLE_RATE as usize * 5;
const DROPOUT_RATIO_THRESHOLD: f32 = 0.15;

#[derive(Clone)]
struct BufferedAudio {
    mic: Arc<[f32]>,
    spk: Arc<[f32]>,
    mode: ChannelMode,
}

impl BufferedAudio {
    fn new(mic: Arc<[f32]>, spk: Arc<[f32]>, mode: ChannelMode) -> Self {
        Self { mic, spk, mode }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DispatchFrameResult {
    Complete,
}

pub(in crate::actors) struct Pipeline {
    vad_mask: VadMask,
    amplitude: AmplitudeEmitter,
    dropouts: DropoutMonitor,
    recorder_dispatcher: RecorderDispatcher,
}

impl Pipeline {
    pub(super) fn new(runtime: Arc<dyn ListenerRuntime>, session_id: String) -> Self {
        Self {
            amplitude: AmplitudeEmitter::new(runtime.clone(), session_id.clone()),
            dropouts: DropoutMonitor::new(runtime, session_id),
            recorder_dispatcher: RecorderDispatcher::new(),
            vad_mask: VadMask::default(),
        }
    }

    pub(super) fn reset(&mut self) {
        self.amplitude.reset();
        self.dropouts.reset();
        self.recorder_dispatcher = RecorderDispatcher::new();
        self.vad_mask = VadMask::default();
    }

    pub(super) async fn dispatch_frame(
        &mut self,
        frame: SourceFrame,
        mode: ChannelMode,
        recorder: Option<&ActorRef<RecMsg>>,
    ) -> Result<DispatchFrameResult, String> {
        self.dispatch(frame, mode, recorder).await
    }

    pub(super) async fn flush_recorder(&mut self) {
        self.recorder_dispatcher.tx.take();
        if let Some(task) = self.recorder_dispatcher.task.take() {
            let _ = task.await;
        }
    }

    async fn dispatch(
        &mut self,
        frame: SourceFrame,
        mode: ChannelMode,
        recorder: Option<&ActorRef<RecMsg>>,
    ) -> Result<DispatchFrameResult, String> {
        if mode != ChannelMode::SpeakerOnly {
            self.dropouts.observe(&frame.capture.raw_mic);
        }

        let (mut processed_mic, processed_spk) = Self::select_tracks(frame, mode);
        self.vad_mask.process(&mut processed_mic);
        let processed_mic = Arc::<[f32]>::from(processed_mic);
        let item = BufferedAudio::new(processed_mic, processed_spk, mode);

        self.amplitude.observe_mic(&item.mic);
        self.amplitude.observe_spk(&item.spk);
        if let Some(actor) = recorder {
            self.recorder_dispatcher.try_send(actor.clone(), item);
        }
        Ok(DispatchFrameResult::Complete)
    }

    async fn write_to_recorder(
        actor: &ActorRef<RecMsg>,
        item: &BufferedAudio,
    ) -> Result<RecorderEnqueueResult, String> {
        let result = match item.mode {
            ChannelMode::MicOnly => {
                let audio = Arc::clone(&item.mic);
                actor
                    .call(
                        move |reply| RecMsg::AudioSingle(audio, reply),
                        Some(RECORDER_RPC_TIMEOUT),
                    )
                    .await
            }
            ChannelMode::SpeakerOnly => {
                let audio = Arc::clone(&item.spk);
                actor
                    .call(
                        move |reply| RecMsg::AudioSingle(audio, reply),
                        Some(RECORDER_RPC_TIMEOUT),
                    )
                    .await
            }
            ChannelMode::MicAndSpeaker => {
                let mic = Arc::clone(&item.mic);
                let spk = Arc::clone(&item.spk);
                actor
                    .call(
                        move |reply| RecMsg::AudioDual(mic, spk, reply),
                        Some(RECORDER_RPC_TIMEOUT),
                    )
                    .await
            }
        };

        match result {
            Ok(CallResult::Success(result)) => Ok(result),
            Ok(CallResult::SenderError) => {
                Err("recorder stopped before acknowledging audio".into())
            }
            Ok(CallResult::Timeout) => Err("recorder enqueue acknowledgement timed out".into()),
            Err(error) => Err(format!("failed to send audio to recorder: {error}")),
        }
    }

    fn select_tracks(frame: SourceFrame, mode: ChannelMode) -> (Vec<f32>, Arc<[f32]>) {
        let raw_speaker = Arc::clone(&frame.capture.raw_speaker);

        let mic_source = match mode {
            ChannelMode::SpeakerOnly => Arc::<[f32]>::from(vec![0.0; raw_speaker.len()]),
            ChannelMode::MicOnly | ChannelMode::MicAndSpeaker => frame.capture.preferred_mic(),
        };

        let mic = if frame.mic_muted {
            vec![0.0; mic_source.len()]
        } else {
            mic_source.to_vec()
        };

        (mic, raw_speaker)
    }
}

struct RecorderDispatcher {
    tx: Option<tokio::sync::mpsc::Sender<(ActorRef<RecMsg>, BufferedAudio)>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl RecorderDispatcher {
    fn new() -> Self {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(ActorRef<RecMsg>, BufferedAudio)>(
            RECORDER_DISPATCH_CAPACITY,
        );
        let task = tokio::spawn(async move {
            let mut failed_actor = None;
            while let Some((actor, item)) = rx.recv().await {
                if failed_actor == Some(actor.get_id()) {
                    continue;
                }
                let started_at = Instant::now();
                loop {
                    match Pipeline::write_to_recorder(&actor, &item).await {
                        Ok(RecorderEnqueueResult::Accepted) => break,
                        Ok(RecorderEnqueueResult::Backpressured)
                            if started_at.elapsed() < RECORDER_BACKPRESSURE_TIMEOUT =>
                        {
                            tokio::time::sleep(RECORDER_BACKPRESSURE_RETRY_DELAY).await;
                        }
                        _ => {
                            // A timeout may already have accepted this frame; only
                            // an explicit rejection can be retried without duplication.
                            failed_actor = Some(actor.get_id());
                            actor.stop(Some("audio_storage_backpressure".into()));
                            break;
                        }
                    }
                }
            }
        });
        Self {
            tx: Some(tx),
            task: Some(task),
        }
    }

    fn try_send(&self, actor: ActorRef<RecMsg>, item: BufferedAudio) {
        if self
            .tx
            .as_ref()
            .is_none_or(|tx| tx.try_send((actor.clone(), item)).is_err())
        {
            actor.stop(Some("audio_storage_backpressure".into()));
        }
    }
}

impl Drop for RecorderDispatcher {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

// Real microphones never produce exact zeros; a run of them means the device or its driver stopped
// delivering audio. Bluetooth headsets in call mode do this between words. Reported once per
// stream so the UI can warn without being spammed.
//
// Dual capture pads the mic with zeros while the speaker stream leads it, which is routine until
// the mic delivers its first samples. Counting starts at the first non-zero sample so a slow mic
// start is not mistaken for gating; padding after that means the mic stalled, which is a dropout.
struct DropoutMonitor {
    runtime: Arc<dyn ListenerRuntime>,
    session_id: String,
    mic_started: bool,
    zero_samples: usize,
    total_samples: usize,
    reported: bool,
}

impl DropoutMonitor {
    fn new(runtime: Arc<dyn ListenerRuntime>, session_id: String) -> Self {
        Self {
            runtime,
            session_id,
            mic_started: false,
            zero_samples: 0,
            total_samples: 0,
            reported: false,
        }
    }

    fn reset(&mut self) {
        self.mic_started = false;
        self.zero_samples = 0;
        self.total_samples = 0;
        self.reported = false;
    }

    fn observe(&mut self, raw_mic: &[f32]) {
        if self.reported {
            return;
        }

        let zero_samples = raw_mic.iter().filter(|sample| **sample == 0.0).count();
        if !self.mic_started {
            if zero_samples == raw_mic.len() {
                return;
            }
            self.mic_started = true;
        }

        self.zero_samples += zero_samples;
        self.total_samples += raw_mic.len();
        if self.total_samples < DROPOUT_WINDOW_SAMPLES {
            return;
        }

        let ratio = self.zero_samples as f32 / self.total_samples as f32;
        self.zero_samples = 0;
        self.total_samples = 0;
        if ratio < DROPOUT_RATIO_THRESHOLD {
            return;
        }

        tracing::warn!(ratio, "mic_dropouts_detected");
        self.runtime.emit_data(SessionDataEvent::MicDropouts {
            session_id: self.session_id.clone(),
            ratio,
        });
        self.reported = true;
    }
}

struct AmplitudeEmitter {
    runtime: Arc<dyn ListenerRuntime>,
    session_id: String,
    mic_smoothed: f32,
    spk_smoothed: f32,
    last_emit: Instant,
}

impl AmplitudeEmitter {
    const SMOOTHING_ALPHA: f32 = 0.7;
    const MIN_DB: f32 = -60.0;
    const MAX_DB: f32 = 0.0;

    fn new(runtime: Arc<dyn ListenerRuntime>, session_id: String) -> Self {
        Self {
            runtime,
            session_id,
            mic_smoothed: 0.0,
            spk_smoothed: 0.0,
            last_emit: Instant::now() - AUDIO_AMPLITUDE_THROTTLE,
        }
    }

    fn reset(&mut self) {
        self.mic_smoothed = 0.0;
        self.spk_smoothed = 0.0;
        self.last_emit = Instant::now() - AUDIO_AMPLITUDE_THROTTLE;
    }

    fn observe_mic(&mut self, data: &[f32]) {
        let amplitude = Self::amplitude_from_chunk(data);
        self.mic_smoothed =
            (1.0 - Self::SMOOTHING_ALPHA) * self.mic_smoothed + Self::SMOOTHING_ALPHA * amplitude;
        self.emit_if_ready();
    }

    fn observe_spk(&mut self, data: &[f32]) {
        let amplitude = Self::amplitude_from_chunk(data);
        self.spk_smoothed =
            (1.0 - Self::SMOOTHING_ALPHA) * self.spk_smoothed + Self::SMOOTHING_ALPHA * amplitude;
        self.emit_if_ready();
    }

    fn emit_if_ready(&mut self) {
        if self.last_emit.elapsed() < AUDIO_AMPLITUDE_THROTTLE {
            return;
        }

        let mic_level = (self.mic_smoothed * 1000.0) as u16;
        let spk_level = (self.spk_smoothed * 1000.0) as u16;

        self.runtime.emit_data(SessionDataEvent::AudioAmplitude {
            session_id: self.session_id.clone(),
            mic: mic_level,
            speaker: spk_level,
        });

        self.last_emit = Instant::now();
    }

    fn amplitude_from_chunk(chunk: &[f32]) -> f32 {
        if chunk.is_empty() {
            return 0.0;
        }

        let sum_squares: f32 = chunk.iter().filter(|x| x.is_finite()).map(|&x| x * x).sum();
        let count = chunk.iter().filter(|x| x.is_finite()).count();
        if count == 0 {
            return 0.0;
        }
        let rms = (sum_squares / count as f32).sqrt();

        let db = if rms > 0.0 {
            20.0 * rms.log10()
        } else {
            Self::MIN_DB
        };

        ((db - Self::MIN_DB) / (Self::MAX_DB - Self::MIN_DB)).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use ractor::{Actor, ActorProcessingErr, ActorRef};

    use takeaway_audio::CaptureFrame;

    use super::*;
    use crate::{
        ListenerRuntime, SessionDataEvent, SessionErrorEvent, SessionLifecycleEvent,
        SessionProgressEvent,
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
        fn emit_lifecycle(&self, _event: SessionLifecycleEvent) {}

        fn emit_progress(&self, _event: SessionProgressEvent) {}

        fn emit_error(&self, _event: SessionErrorEvent) {}

        fn emit_data(&self, _event: SessionDataEvent) {}
    }

    #[derive(Default)]
    struct DropoutRuntime(std::sync::Mutex<Vec<f32>>);

    impl takeaway_storage::StorageRuntime for DropoutRuntime {
        fn global_base(&self) -> Result<PathBuf, takeaway_storage::Error> {
            Ok(std::env::temp_dir())
        }

        fn vault_base(&self) -> Result<PathBuf, takeaway_storage::Error> {
            Ok(std::env::temp_dir())
        }
    }

    impl ListenerRuntime for DropoutRuntime {
        fn emit_lifecycle(&self, _event: SessionLifecycleEvent) {}

        fn emit_progress(&self, _event: SessionProgressEvent) {}

        fn emit_error(&self, _event: SessionErrorEvent) {}

        fn emit_data(&self, event: SessionDataEvent) {
            if let SessionDataEvent::MicDropouts { ratio, .. } = event {
                self.0.lock().unwrap().push(ratio);
            }
        }
    }

    enum ProbeEvent {
        RecorderSingle,
        RecorderDual,
    }

    struct RecorderProbe(tokio::sync::mpsc::UnboundedSender<ProbeEvent>);

    struct BackpressuredRecorderProbe;

    #[ractor::async_trait]
    impl Actor for RecorderProbe {
        type Msg = RecMsg;
        type State = ();
        type Arguments = ();

        async fn pre_start(
            &self,
            _myself: ActorRef<Self::Msg>,
            _args: Self::Arguments,
        ) -> Result<Self::State, ActorProcessingErr> {
            Ok(())
        }

        async fn handle(
            &self,
            _myself: ActorRef<Self::Msg>,
            message: Self::Msg,
            _state: &mut Self::State,
        ) -> Result<(), ActorProcessingErr> {
            match message {
                RecMsg::AudioSingle(samples, reply) => {
                    let _ = samples.len();
                    let _ = self.0.send(ProbeEvent::RecorderSingle);
                    let _ = reply.send(RecorderEnqueueResult::Accepted);
                }
                RecMsg::AudioDual(mic, spk, reply) => {
                    let _ = (mic.len(), spk.len());
                    let _ = self.0.send(ProbeEvent::RecorderDual);
                    let _ = reply.send(RecorderEnqueueResult::Accepted);
                }
                RecMsg::WriterFailed(_) => {}
            }
            Ok(())
        }
    }

    #[ractor::async_trait]
    impl Actor for BackpressuredRecorderProbe {
        type Msg = RecMsg;
        type State = ();
        type Arguments = ();

        async fn pre_start(
            &self,
            _myself: ActorRef<Self::Msg>,
            _args: Self::Arguments,
        ) -> Result<Self::State, ActorProcessingErr> {
            Ok(())
        }

        async fn handle(
            &self,
            _myself: ActorRef<Self::Msg>,
            message: Self::Msg,
            _state: &mut Self::State,
        ) -> Result<(), ActorProcessingErr> {
            match message {
                RecMsg::AudioSingle(_, reply) | RecMsg::AudioDual(_, _, reply) => {
                    let _ = reply.send(RecorderEnqueueResult::Backpressured);
                }
                RecMsg::WriterFailed(_) => {}
            }
            Ok(())
        }
    }

    struct TransientRecorderProbe(tokio::sync::mpsc::UnboundedSender<Vec<f32>>);

    #[ractor::async_trait]
    impl Actor for TransientRecorderProbe {
        type Msg = RecMsg;
        type State = usize;
        type Arguments = ();
        async fn pre_start(
            &self,
            _: ActorRef<Self::Msg>,
            _: (),
        ) -> Result<usize, ActorProcessingErr> {
            Ok(0)
        }
        async fn handle(
            &self,
            _: ActorRef<Self::Msg>,
            message: RecMsg,
            attempts: &mut usize,
        ) -> Result<(), ActorProcessingErr> {
            if let RecMsg::AudioSingle(samples, reply) = message {
                *attempts += 1;
                if *attempts <= 2 {
                    let _ = reply.send(RecorderEnqueueResult::Backpressured);
                } else {
                    let _ = self.0.send(samples.to_vec());
                    let _ = reply.send(RecorderEnqueueResult::Accepted);
                }
            }
            Ok(())
        }
    }

    struct StalledRecorderProbe(tokio::sync::mpsc::UnboundedSender<Vec<f32>>, Duration);

    #[ractor::async_trait]
    impl Actor for StalledRecorderProbe {
        type Msg = RecMsg;
        type State = Instant;
        type Arguments = ();
        async fn pre_start(
            &self,
            _: ActorRef<Self::Msg>,
            _: (),
        ) -> Result<Instant, ActorProcessingErr> {
            Ok(Instant::now())
        }
        async fn handle(
            &self,
            _: ActorRef<Self::Msg>,
            message: RecMsg,
            started_at: &mut Instant,
        ) -> Result<(), ActorProcessingErr> {
            if let RecMsg::AudioSingle(samples, reply) = message {
                if started_at.elapsed() < self.1 {
                    let _ = reply.send(RecorderEnqueueResult::Backpressured);
                } else {
                    let _ = self.0.send(samples.to_vec());
                    let _ = reply.send(RecorderEnqueueResult::Accepted);
                }
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn transient_recorder_backpressure_preserves_frame_order_without_duplicates() {
        let mut pipeline = test_pipeline();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (recorder, task) = Actor::spawn(None, TransientRecorderProbe(tx), ())
            .await
            .unwrap();
        for value in [1.0, 2.0, 3.0] {
            pipeline
                .dispatch_frame(
                    source_frame_with_speaker_value(value),
                    ChannelMode::SpeakerOnly,
                    Some(&recorder),
                )
                .await
                .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(1), pipeline.flush_recorder())
            .await
            .unwrap();
        for value in [1.0, 2.0, 3.0] {
            assert_eq!(rx.try_recv().unwrap(), vec![value; 4]);
        }
        assert!(rx.try_recv().is_err());
        assert!(!task.is_finished());
        task.abort();
    }

    fn test_pipeline() -> Pipeline {
        Pipeline::new(Arc::new(TestRuntime), "session".to_string())
    }

    fn capture_frame() -> CaptureFrame {
        CaptureFrame {
            raw_mic: Arc::from([0.25_f32, -0.25, 0.5, -0.5]),
            raw_speaker: Arc::from([0.75_f32, -0.75, 1.0, -1.0]),
            aec_mic: Some(Arc::from([0.1_f32, -0.1, 0.2, -0.2])),
        }
    }

    fn source_frame(mic_muted: bool) -> SourceFrame {
        SourceFrame {
            captured: true,
            capture: capture_frame(),
            mic_muted,
        }
    }

    fn source_frame_with_speaker_value(value: f32) -> SourceFrame {
        SourceFrame {
            captured: true,
            capture: CaptureFrame {
                raw_mic: Arc::from([0.0_f32; 4]),
                raw_speaker: Arc::from([value; 4]),
                aec_mic: None,
            },
            mic_muted: false,
        }
    }

    #[tokio::test]
    async fn recorder_receives_audio_from_explicit_sink() {
        let mut pipeline = test_pipeline();

        let (probe_tx, mut probe_rx) = tokio::sync::mpsc::unbounded_channel();
        let (recorder_ref, handle) = Actor::spawn(None, RecorderProbe(probe_tx), ())
            .await
            .unwrap();

        pipeline
            .dispatch_frame(
                source_frame(false),
                ChannelMode::MicAndSpeaker,
                Some(&recorder_ref),
            )
            .await
            .unwrap();

        let event = tokio::time::timeout(std::time::Duration::from_secs(1), probe_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, ProbeEvent::RecorderDual));

        handle.abort();
    }

    #[tokio::test]
    async fn recorder_backpressure_does_not_block_capture() {
        let mut pipeline = test_pipeline();
        let (recorder, recorder_task) = Actor::spawn(None, BackpressuredRecorderProbe, ())
            .await
            .unwrap();
        for _ in 0..10 {
            assert_eq!(
                pipeline
                    .dispatch_frame(
                        source_frame(false),
                        ChannelMode::MicAndSpeaker,
                        Some(&recorder)
                    )
                    .await
                    .unwrap(),
                DispatchFrameResult::Complete
            );
        }
        tokio::time::timeout(RECORDER_BACKPRESSURE_TIMEOUT * 2, recorder_task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn recorder_survives_a_writer_stall_shorter_than_the_backpressure_timeout() {
        let mut pipeline = test_pipeline();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stall = RECORDER_BACKPRESSURE_TIMEOUT / 2;
        let (recorder, task) = Actor::spawn(None, StalledRecorderProbe(tx, stall), ())
            .await
            .unwrap();
        for value in [1.0, 2.0, 3.0] {
            pipeline
                .dispatch_frame(
                    source_frame_with_speaker_value(value),
                    ChannelMode::SpeakerOnly,
                    Some(&recorder),
                )
                .await
                .unwrap();
        }
        tokio::time::timeout(RECORDER_BACKPRESSURE_TIMEOUT, pipeline.flush_recorder())
            .await
            .unwrap();
        for value in [1.0, 2.0, 3.0] {
            assert_eq!(rx.try_recv().unwrap(), vec![value; 4]);
        }
        assert!(rx.try_recv().is_err());
        assert!(!task.is_finished());
        task.abort();
    }

    #[test]
    fn select_tracks_picks_mic_by_availability_mute_and_mode() {
        for (mic_muted, aec_mic, mode, expected_mic, label) in [
            (
                false,
                true,
                ChannelMode::MicAndSpeaker,
                vec![0.1, -0.1, 0.2, -0.2],
                "prefers aec mic",
            ),
            (
                false,
                false,
                ChannelMode::MicAndSpeaker,
                vec![0.25, -0.25, 0.5, -0.5],
                "falls back to raw mic",
            ),
            (
                true,
                true,
                ChannelMode::MicAndSpeaker,
                vec![0.0, 0.0, 0.0, 0.0],
                "zeroes muted mic",
            ),
            (
                false,
                true,
                ChannelMode::SpeakerOnly,
                vec![0.0, 0.0, 0.0, 0.0],
                "zeroes mic for speaker only",
            ),
        ] {
            let mut frame = source_frame(mic_muted);
            if !aec_mic {
                frame.capture.aec_mic = None;
            }

            let (mic, speaker) = Pipeline::select_tracks(frame, mode);
            assert_eq!(mic, expected_mic, "case: {label}");
            assert_eq!(&*speaker, &[0.75, -0.75, 1.0, -1.0], "case: {label}");
        }
    }

    fn feed_window(monitor: &mut DropoutMonitor, zero_ratio: f32) {
        let chunk = 1_600;
        let zeros = (chunk as f32 * zero_ratio) as usize;
        let mut frame = vec![0.01_f32; chunk];
        frame[..zeros].fill(0.0);
        for _ in 0..DROPOUT_WINDOW_SAMPLES.div_ceil(chunk) {
            monitor.observe(&frame);
        }
    }

    #[test]
    fn dropout_monitor_reports_gated_mic_once_until_reset() {
        let runtime = Arc::new(DropoutRuntime::default());
        let mut monitor = DropoutMonitor::new(runtime.clone(), "session".to_string());

        feed_window(&mut monitor, 0.3);
        feed_window(&mut monitor, 0.3);

        let reported = runtime.0.lock().unwrap().clone();
        assert_eq!(reported.len(), 1);
        assert!((reported[0] - 0.3).abs() < 0.01, "ratio {}", reported[0]);

        monitor.reset();
        feed_window(&mut monitor, 0.5);

        assert_eq!(runtime.0.lock().unwrap().len(), 2);
    }

    #[test]
    fn dropout_monitor_ignores_healthy_or_not_yet_started_mic() {
        let runtime = Arc::new(DropoutRuntime::default());
        let mut monitor = DropoutMonitor::new(runtime.clone(), "session".to_string());

        feed_window(&mut monitor, 0.1);
        feed_window(&mut monitor, 0.0);

        assert!(runtime.0.lock().unwrap().is_empty());

        let runtime = Arc::new(DropoutRuntime::default());
        let mut monitor = DropoutMonitor::new(runtime.clone(), "session".to_string());

        for _ in 0..20 {
            monitor.observe(&[0.0; 1_600]);
        }
        feed_window(&mut monitor, 0.0);

        assert!(runtime.0.lock().unwrap().is_empty());
    }
}
