use super::*;
use crate::{
    application::retry::Waiting,
    workspace::open_note::{TabMenu, theme},
};

const READY: ModelState = ModelState {
    configured: true,
    hosted: false,
    local: false,
};

const NO_PLAN: ModelState = ModelState {
    hosted: true,
    ..READY
};

type Opened<'a> = (
    tempfile::TempDir,
    RuntimeHandle,
    SessionId,
    gpui::Entity<NoteView>,
    &'a mut gpui::VisualTestContext,
);

fn open_note(cx: &mut gpui::TestAppContext) -> Opened<'_> {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
        database: directory.path().join("library.sqlite"),
    })
    .unwrap();
    futures::executor::block_on(ready.receive()).unwrap();
    let created = runtime.create_note("Standup".into()).unwrap().receive();
    let session = futures::executor::block_on(created).unwrap().summary.id;
    cx.update(crate::ui::theme::UiFonts::init);
    let (note, cx) = cx.add_window_view(|window, cx| NoteView::new(runtime.clone(), window, cx));
    note.update(cx, |note, cx| note.open(session.clone(), cx));
    for _ in 0..12_000 {
        cx.run_until_parked();
        if note.read_with(cx, |note, _| note.session_id().is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    (directory, runtime, session, note, cx)
}

fn waits(session: &SessionId, offline: bool, sign_in: bool) -> Waiting {
    let mut waiting = Waiting::default();
    waiting.sessions = [session.clone()].into();
    (waiting.offline, waiting.sign_in) = (offline, sign_in);
    waiting
}

/// Whether the note shows a screen in place of its notes, and offers Regenerate.
fn offers(
    note: &gpui::Entity<NoteView>,
    cx: &mut gpui::VisualTestContext,
    waiting: Waiting,
    model: ModelState,
) -> (bool, bool) {
    note.update_in(cx, |note, window, cx| {
        cx.set_global(waiting);
        note.model = Some(model);
        let colors = theme(window);
        let screen = note.summary_state(None, false, "", colors, cx).is_some();
        let regenerate = note
            .tab_menu_items(&TabMenu::Summary("d".into()), cx)
            .into_iter()
            .any(|(label, disabled, _)| label == "Regenerate" && !disabled);
        (screen, regenerate)
    })
}

/// Without a plan a waiting note still says how to turn notes on. Only offline or signed out
/// does the line under the note say what to do instead.
#[gpui::test]
fn a_note_waiting_without_a_plan_still_offers_setup(cx: &mut gpui::TestAppContext) {
    let (_directory, runtime, session, note, cx) = open_note(cx);
    let waiting = waits(&session, false, false);
    assert_eq!(offers(&note, cx, waiting.clone(), NO_PLAN), (true, true));
    // Set up, there is nothing to offer until the recording is transcribed.
    assert_eq!(offers(&note, cx, waiting, READY), (false, true));
    let signed_out = waits(&session, false, true);
    assert_eq!(offers(&note, cx, signed_out, NO_PLAN), (false, true));
    futures::executor::block_on(runtime.shutdown()).unwrap();
}

/// Offline, a waiting note offers nothing that can't run: not Generate, the plan screen (an
/// account that can't load looks like no plan) or Regenerate. All of it returns with the network.
#[gpui::test]
fn a_note_waiting_offline_offers_no_generate_until_the_network_returns(
    cx: &mut gpui::TestAppContext,
) {
    let (_directory, runtime, session, note, cx) = open_note(cx);
    let offline = || waits(&session, true, false);
    assert_eq!(offers(&note, cx, offline(), READY), (false, false));
    assert_eq!(offers(&note, cx, offline(), NO_PLAN), (false, false));
    let on_device = ModelState {
        local: true,
        ..READY
    };
    assert_eq!(offers(&note, cx, offline(), on_device), (false, true));
    assert_eq!(offers(&note, cx, Waiting::default(), READY), (true, true));

    // Nor does a picker left open when the connection drops: not Regenerate, not a template.
    let mut regenerates = |waiting: Waiting| {
        note.update_in(cx, |note, window, cx| {
            cx.set_global(waiting);
            note.details.has_transcript = true;
            note.open_picker(window, cx);
            note.regenerate(cx);
            let regenerated = SummaryJobs::global(cx).read(cx).has_job(&session);
            note.choose_template(None, cx);
            (
                regenerated,
                SummaryJobs::global(cx).read(cx).has_job(&session),
            )
        })
    };
    assert_eq!(regenerates(offline()), (false, false));
    assert_eq!(regenerates(Waiting::default()), (true, true));

    // Nor does Retry on the run that just failed, which stays to press once back online.
    let started = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = started.clone();
    let _started = cx.update(|_, cx| {
        let jobs = SummaryJobs::global(cx);
        cx.subscribe(&jobs, move |_, event, _| {
            if matches!(event, SummaryEvent::Started(_)) {
                seen.set(true);
            }
        })
    });
    let mut retries = |waiting: Waiting| {
        started.set(false);
        let failed_run = note.update_in(cx, |note, _, cx| {
            cx.set_global(waiting);
            note.retry_failed(cx);
            SummaryJobs::global(cx).read(cx).has_job(&session)
        });
        (failed_run, started.get())
    };
    assert_eq!(retries(offline()), (true, false));
    assert_eq!(retries(Waiting::default()), (true, true));
    futures::executor::block_on(runtime.shutdown()).unwrap();
}
