//! Nothing heard during a pause is kept, however the helper behaves.

use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::{FutureExt, stream};
use takeaway_audio::meeting::*;
use takeaway_audio::{
    AudioProvider, CaptureConfig, CaptureEvent, CaptureFrame, CaptureStream, Error,
};

use super::*;

/// A helper that may refuse to pause, and so to resume, as one that never paused does.
#[derive(Default)]
struct Control {
    refuses: bool,
}

impl MeetingCaptureControl for Control {
    fn pause(&self) -> futures_util::future::BoxFuture<'static, Result<(), Error>> {
        answer(self.refuses)
    }
    fn resume(&self) -> futures_util::future::BoxFuture<'static, Result<(), Error>> {
        answer(self.refuses)
    }
    fn stop(&self) -> futures_util::future::BoxFuture<'static, Result<(), Error>> {
        answer(false)
    }
    fn release_staging(&self) -> Result<(), Error> {
        Ok(())
    }
}

fn answer(refuses: bool) -> futures_util::future::BoxFuture<'static, Result<(), Error>> {
    async move {
        match refuses {
            true => Err(Error::MeetingCaptureFailed("refused".into())),
            false => Ok(()),
        }
    }
    .boxed()
}

/// Every open records one chunk of sound.
#[derive(Default)]
struct Helpers {
    refuses: AtomicBool,
}

impl MeetingCaptureEngine for Helpers {
    fn availability(&self) -> EngineAvailability {
        EngineAvailability::Available {
            selects_microphone: false,
        }
    }

    fn calls_in_progress(&self) -> Result<Vec<CallApp>, Error> {
        Ok(vec![])
    }

    fn open(&self, request: MeetingCaptureRequest) -> Result<MeetingCapture, Error> {
        let audio = CaptureFrame {
            raw_mic: Arc::from(vec![0.5; request.config.chunk_size]),
            raw_speaker: Arc::from(vec![0.5; request.config.chunk_size]),
            aec_mic: None,
        };
        Ok(MeetingCapture {
            stream: CaptureStream::with_events(stream::iter([Ok(CaptureEvent::Frame(audio))])),
            scope: CaptureScope::System,
            provenance: CaptureProvenance {
                engine: CaptureEngine::Helper,
                source_sample_rate: NATIVE_SAMPLE_RATE,
                mic: MicProcessing::VoiceProcessed,
            },
            events: Box::pin(stream::empty()),
            control: Arc::new(Control {
                refuses: self.refuses.load(Ordering::SeqCst),
            }),
        })
    }
}

struct Audio(Arc<Helpers>);

impl AudioProvider for Audio {
    fn open_capture(&self, _: CaptureConfig) -> Result<CaptureStream, Error> {
        panic!("in-process")
    }
    fn open_speaker_capture(&self, _: u32, _: usize) -> Result<CaptureStream, Error> {
        panic!("in-process")
    }
    fn open_mic_capture(
        &self,
        _: Option<String>,
        _: u32,
        _: usize,
    ) -> Result<CaptureStream, Error> {
        panic!("in-process")
    }
    fn default_device_name(&self) -> String {
        "Built-in".into()
    }
    fn list_mic_devices(&self) -> Vec<String> {
        vec![]
    }
    fn play_silence(&self) -> std::sync::mpsc::Sender<()> {
        std::sync::mpsc::channel().0
    }
    fn play_bytes(&self, _: &'static [u8]) -> std::sync::mpsc::Sender<()> {
        std::sync::mpsc::channel().0
    }
    fn probe_mic(&self, _: Option<String>) -> Result<(), Error> {
        Ok(())
    }
    fn probe_speaker(&self) -> Result<(), Error> {
        Ok(())
    }
    fn meeting_engine(&self) -> Option<Arc<dyn MeetingCaptureEngine>> {
        Some(self.0.clone())
    }
}

fn open(router: &MeetingAudioRouter) -> CaptureStream {
    router
        .open_capture(CaptureConfig {
            sample_rate: 16_000,
            chunk_size: 1_600,
            mic_device: None,
            enable_aec: false,
        })
        .unwrap()
}

async fn kept(mut stream: CaptureStream) -> bool {
    match stream.next_event().await.unwrap().unwrap() {
        CaptureEvent::Frame(_) => true,
        CaptureEvent::Gap(gap) => {
            assert!(
                gap.raw_mic
                    .iter()
                    .chain(gap.raw_speaker.iter())
                    .all(|s| *s == 0.0)
            );
            false
        }
        _ => panic!("a helper sends only sound"),
    }
}

async fn a_helper_restarted_during_a_pause(refuses: bool) {
    let dir = tempfile::tempdir().unwrap();
    let runtime = MeetingRuntime::new(dir.path().join("meeting-capture"));
    let helpers = Arc::new(Helpers::default());
    let router = MeetingAudioRouter::new(Arc::new(Audio(helpers.clone())), runtime.clone());
    let capture = runtime
        .begin("acct", "session", LifecycleOwner::App)
        .unwrap();
    assert!(kept(open(&router)).await);

    runtime.set_paused(&capture, true).unwrap();
    helpers.refuses.store(refuses, Ordering::SeqCst);
    assert!(!kept(open(&router)).await);
    let resumed = open(&router);
    tokio::task::yield_now().await; // The pause sent to the new helper is answered.
    router.resume(&capture).await.unwrap();
    assert!(!runtime.active().unwrap().paused);
    assert!(kept(resumed).await);
}

#[tokio::test]
async fn keeps_nothing_until_the_resume() {
    a_helper_restarted_during_a_pause(false).await;
}

#[tokio::test]
async fn keeps_nothing_when_it_refuses_the_pause_and_can_still_resume() {
    a_helper_restarted_during_a_pause(true).await;
}
