//! A live recording through the things that happen to a laptop mid-meeting.

use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use desktop_runtime::{Profile, RuntimeHandle, SessionId};
use futures::executor::block_on;

use super::*;
use crate::meeting::{
    MeetingServices,
    capture::{CAPTURE_TEST_LOCK, CaptureConfig, CaptureService, Phase, StartResolver},
    model::Retention,
    playback::Playback,
};

struct Vault(PathBuf);
impl takeaway_storage::StorageRuntime for Vault {
    fn global_base(&self) -> std::result::Result<PathBuf, takeaway_storage::Error> {
        Ok(self.0.clone())
    }
    fn vault_base(&self) -> std::result::Result<PathBuf, takeaway_storage::Error> {
        Ok(self.0.clone())
    }
}

fn wait_for(message: &str, done: impl Fn() -> bool) {
    for _ in 0..6_000 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{message}");
}

#[gpui::test]
fn sleep_wake_and_a_double_stop_keep_one_saved_recording(cx: &mut gpui::TestAppContext) {
    let _lock = CAPTURE_TEST_LOCK.blocking_lock();
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let (runtime, ready) = RuntimeHandle::start(Profile {
        database: directory.path().join("db.sqlite"),
    })
    .unwrap();
    block_on(ready.receive()).unwrap();
    let session: SessionId = block_on(runtime.create_note("Weekly".into()).unwrap().receive())
        .unwrap()
        .summary
        .id;
    let start: StartResolver = Arc::new(|session| {
        Box::pin(async move {
            Ok(CaptureConfig {
                params: takeaway_listener_core::actors::SessionParams {
                    session_id: session.0.to_string(),
                    retain_audio: Some(true),
                    languages: Vec::new(),
                    onboarding: false,
                    model: "fixture".into(),
                    base_url: "http://127.0.0.1:1".into(),
                    api_key: String::new(),
                    keywords: Vec::new(),
                    mic_device: None,
                    participant_human_ids: Vec::new(),
                    self_human_id: None,
                    speaker_assignments: Vec::new(),
                    capture_started_at_ms: None,
                    preserve_existing_archive: false,
                },
                provider: "fixture".into(),
                retention: Retention::Forever,
                memo: String::new(),
                recovery: None,
            })
        })
    });
    let capture = CaptureService::spawn(
        runtime.clone(),
        Arc::new(takeaway_audio_mock::MockAudio::new(1)),
        Arc::new(Vault(directory.path().to_path_buf())),
        start,
    )
    .unwrap();
    let services = MeetingServices {
        capture: capture.clone(),
        playback: Playback::spawn().unwrap(),
        vault: directory.path().to_path_buf(),
    };
    let cx = cx.add_empty_window();
    let reminders = directory.path().join("reminders.json");
    let automation = cx.update(|window, cx| {
        cx.set_global(services);
        cx.new(|cx| MeetingAutomation::new(runtime.clone(), reminders, window, cx))
    });
    let stops = Rc::new(Cell::new(0));
    let _subscription = cx.update(|_, cx| {
        let stops = stops.clone();
        cx.subscribe(&automation, move |_, request: &Request, _| {
            if matches!(request, Request::Stop) {
                stops.set(stops.get() + 1);
            }
        })
    });

    block_on(capture.start(session.clone()).unwrap())
        .unwrap()
        .unwrap();
    wait_for("no audio arrived", || {
        capture.take_update().amplitude != (0, 0)
    });

    automation.update(cx, |automation, cx| {
        automation.signal(Signal::Sleep(true), cx)
    });
    cx.run_until_parked();
    assert_eq!(stops.get(), 1, "sleep did not ask to stop the recording");

    // The host stops for the request while the person presses Stop as well.
    let first = capture.stop().unwrap();
    let second = capture.stop().unwrap();
    block_on(first).unwrap().unwrap();
    block_on(second).unwrap().expect("a second Stop failed");
    wait_for("Stop never finished", || {
        matches!(capture.take_update().phase, Phase::Idle | Phase::Failed)
    });

    automation.update(cx, |automation, cx| {
        automation.signal(Signal::Sleep(false), cx)
    });
    automation.read_with(cx, |automation, _| {
        assert_eq!(
            automation.paused_by_sleep.as_ref().map(|(id, _)| id),
            Some(&session),
            "waking forgot which note sleep paused"
        );
    });

    let sessions = directory.path().join("sessions");
    let saved = std::fs::read_dir(sessions.join(session.0.as_ref()))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("audio."))
        .count();
    assert_eq!(saved, 1, "expected exactly one saved recording");
    block_on(runtime.shutdown()).unwrap();
}
