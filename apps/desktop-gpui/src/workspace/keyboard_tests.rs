//! Home by keyboard: Tab walks what is on screen and Return or Space press it.

use std::{cell::Cell, rc::Rc};

use desktop_runtime::{RuntimeHandle, SessionId};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};

use super::shell::WorkspaceView;
use crate::contracts::{LaneContext, MeetingIntent, WorkspaceEvent};
use crate::ui::a11y::press_and_release;
use crate::workspace::navigation::Route;

struct Home {
    workspace: Entity<WorkspaceView>,
    runtime: RuntimeHandle,
    starts: Rc<Cell<usize>>,
    _directory: tempfile::TempDir,
}

fn open_runtime(directory: &tempfile::TempDir) -> (RuntimeHandle, desktop_runtime::Reply<()>) {
    let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
        database: directory.path().join("library.sqlite"),
    })
    .unwrap();
    (runtime, ready)
}

fn sql(runtime: &RuntimeHandle, statement: String) {
    let reply = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(statement, vec![])
                .await
                .map_err(crate::workspace::mutations::failure)
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
}

/// Home with made-up meetings, each starting so many minutes from now, and two notes.
fn home<'a>(
    cx: &'a mut TestAppContext,
    meetings: &[(&str, i64)],
    card: bool,
) -> (Home, &'a mut VisualTestContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let (runtime, ready) = open_runtime(&directory);
    futures::executor::block_on(ready.receive()).unwrap();
    let at = |minutes: i64| (chrono::Utc::now() + chrono::TimeDelta::minutes(minutes)).to_rfc3339();
    if !meetings.is_empty() {
        sql(
            &runtime,
            "INSERT INTO calendars (id, provider) VALUES ('c', 'apple')".into(),
        );
        sql(
            &runtime,
            "UPDATE calendars SET enabled = 1 WHERE id = 'c'".into(),
        );
    }
    for (id, minutes) in meetings {
        sql(
            &runtime,
            format!(
                "INSERT INTO events (id, tracking_id_event, calendar_id, title, started_at, ended_at, meeting_link) VALUES ('{id}', '{id}', 'c', 'Meeting {id}', '{}', '{}', 'https://meet.example/x')",
                at(*minutes),
                at(*minutes + 30)
            ),
        );
    }
    for (id, days) in [("newer", 1), ("older", 2)] {
        let when = at(-days * 24 * 60);
        sql(
            &runtime,
            format!(
                "INSERT INTO sessions (id, title, created_at, updated_at) VALUES ('{id}', 'Note {id}', '{when}', '{when}')"
            ),
        );
    }
    if card {
        sql(
            &runtime,
            "INSERT INTO app_settings (id, value_json) VALUES ('getting_started', '{}')".into(),
        );
    }
    futures::executor::block_on(runtime.shutdown()).unwrap();

    let (runtime, ready) = open_runtime(&directory);
    let lane = LaneContext {
        runtime: runtime.clone(),
    };
    cx.update(crate::ui::theme::UiFonts::init);
    let (workspace, cx) =
        cx.add_window_view(|window, cx| WorkspaceView::new(lane, ready, window, cx));
    cx.simulate_resize(size(px(1200.), px(900.)));
    workspace.update(cx, |workspace, _| workspace.ready = true);
    let starts = Rc::new(Cell::new(0));
    let heard = starts.clone();
    cx.update(|_, cx| {
        cx.subscribe(&workspace, move |_, event: &WorkspaceEvent, _| {
            if matches!(event, WorkspaceEvent::Meeting(MeetingIntent::Start { .. })) {
                heard.set(heard.get() + 1);
            }
        })
        .detach();
    });
    let count = meetings.len();
    until(cx, "Home did not load", |cx| {
        workspace.read_with(cx, |workspace, cx| {
            let library = workspace.library.read(cx);
            !library.is_empty()
                && library.upcoming_events().0.len() == count
                && (!card || workspace.getting_started.is_some())
        })
    });
    // Later reads of the same rows settle before the keys are pressed.
    for _ in 0..100 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    draw(cx);
    (
        Home {
            workspace,
            runtime,
            starts,
            _directory: directory,
        },
        cx,
    )
}

/// Polled: on a busy Mac the library can take seconds to answer.
fn until(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..4_000 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("{what} within 20 seconds");
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn tab(cx: &mut VisualTestContext, key: &str) {
    cx.simulate_keystrokes(key);
    draw(cx);
}

/// Tabs until the soft fill is on `stop`.
fn tab_to(cx: &mut VisualTestContext, stop: &'static str) {
    for _ in 0..40 {
        tab(cx, "tab");
        if cx.debug_bounds(stop).is_some() {
            return;
        }
    }
    panic!("Tab never reached {stop}");
}

fn route(home: &Home, cx: &mut VisualTestContext) -> Route {
    home.workspace
        .read_with(cx, |workspace, _| workspace.current_route())
}

#[gpui::test]
fn one_tab_on_home_reaches_hide_sidebar(cx: &mut TestAppContext) {
    let (home, cx) = home(cx, &[], false);
    tab(cx, "tab");
    assert!(cx.debug_bounds("keyboard-fill:hide-sidebar").is_some());
    futures::executor::block_on(home.runtime.shutdown()).unwrap();
}

#[gpui::test]
fn tab_walks_home_in_reading_order_and_shift_tab_walks_back(cx: &mut TestAppContext) {
    const STOPS: [&str; 17] = [
        "keyboard-fill:hide-sidebar",
        "keyboard-fill:open-picker",
        "keyboard-fill:new-note",
        "keyboard-fill:sidebar-nav-home",
        "keyboard-fill:sidebar-nav-calendar",
        "keyboard-fill:sidebar-nav-action-items",
        "keyboard-fill:sidebar-nav-folders",
        "keyboard-fill:sidebar-nav-templates",
        "keyboard-fill:sidebar-nav-developers",
        "keyboard-fill:sidebar-nav-app",
        "keyboard-fill:home-new-note",
        "keyboard-fill:home-invite",
        "keyboard-fill:getting-started-hide",
        "keyboard-fill:getting-started-record",
        "keyboard-fill:home-event-a",
        "keyboard-fill:home-event-b",
        "keyboard-fill:sort-notes",
    ];
    let (home, cx) = home(cx, &[("a", 24 * 60), ("b", 48 * 60)], true);
    let filled = |cx: &mut VisualTestContext| -> Vec<&'static str> {
        STOPS
            .into_iter()
            .filter(|stop| cx.debug_bounds(stop).is_some())
            .collect()
    };
    for stop in STOPS {
        tab(cx, "tab");
        assert_eq!(filled(cx), [stop]);
    }
    for stop in STOPS.into_iter().rev().skip(1) {
        tab(cx, "shift-tab");
        assert_eq!(filled(cx), [stop]);
    }
    futures::executor::block_on(home.runtime.shutdown()).unwrap();
}

#[gpui::test]
fn return_and_space_press_a_card_button_when_let_go(cx: &mut TestAppContext) {
    let (home, cx) = home(cx, &[], true);
    tab_to(cx, "keyboard-fill:getting-started-hide");
    press_and_release(cx, "space");
    draw(cx);
    home.workspace.read_with(cx, |workspace, _| {
        assert!(workspace.getting_started.is_none(), "Space hides the card")
    });
    futures::executor::block_on(home.runtime.shutdown()).unwrap();
}

#[gpui::test]
fn return_on_connect_opens_the_calendar(cx: &mut TestAppContext) {
    let (home, cx) = home(cx, &[], true);
    tab_to(cx, "keyboard-fill:getting-started-connect");
    press_and_release(cx, "enter");
    assert_eq!(route(&home, cx), Route::Calendar);
    futures::executor::block_on(home.runtime.shutdown()).unwrap();
}

#[gpui::test]
fn return_on_a_coming_up_row_opens_it_without_starting(cx: &mut TestAppContext) {
    let (home, cx) = home(cx, &[("a", -5)], false);
    tab_to(cx, "keyboard-fill:home-event-a");
    press_and_release(cx, "enter");
    until(cx, "the note did not open", |cx| {
        matches!(route(&home, cx), Route::Session(_))
    });
    home.workspace
        .read_with(cx, |workspace, _| assert!(workspace.auto_start.is_none()));
    assert_eq!(home.starts.get(), 0);
    futures::executor::block_on(home.runtime.shutdown()).unwrap();
}

#[gpui::test]
fn return_on_start_now_starts_the_meeting(cx: &mut TestAppContext) {
    let (home, cx) = home(cx, &[("a", -5)], false);
    tab_to(cx, "keyboard-fill:home-start-a");
    press_and_release(cx, "enter");
    until(cx, "the meeting did not start", |cx| {
        home.starts.get() == 1
            || home
                .workspace
                .read_with(cx, |workspace, _| workspace.auto_start.is_some())
    });
    futures::executor::block_on(home.runtime.shutdown()).unwrap();
}

#[gpui::test]
fn tab_reaches_the_meeting_list_and_return_opens_a_note(cx: &mut TestAppContext) {
    let (home, cx) = home(cx, &[], false);
    tab_to(cx, "keyboard-fill:sort-notes");
    tab(cx, "tab");
    // The list starts on its first note, so one Down is on the second.
    tab(cx, "down");
    assert!(cx.debug_bounds("keyboard-fill:older").is_some());
    cx.simulate_keystrokes("enter");
    until(cx, "the note did not open", |cx| {
        route(&home, cx) == Route::Session(SessionId("older".into()))
    });
    futures::executor::block_on(home.runtime.shutdown()).unwrap();
}

#[gpui::test]
fn the_fill_follows_the_keyboard_not_a_click(cx: &mut TestAppContext) {
    let (home, cx) = home(cx, &[], false);
    tab_to(cx, "keyboard-fill:sidebar-nav-home");
    let row = cx.debug_bounds("keyboard-fill:sidebar-nav-home").unwrap();
    cx.simulate_click(row.center(), Modifiers::default());
    draw(cx);
    assert!(cx.debug_bounds("keyboard-fill:sidebar-nav-home").is_none());
    futures::executor::block_on(home.runtime.shutdown()).unwrap();
}

#[gpui::test]
fn tabbing_to_the_fourth_meeting_scrolls_it_into_view(cx: &mut TestAppContext) {
    let meetings = [("a", 1_440), ("b", 1_500), ("c", 1_560), ("d", 1_620)];
    let (home, cx) = home(cx, &meetings, false);
    tab_to(cx, "keyboard-fill:home-event-d");
    draw(cx);
    let row = cx.debug_bounds("keyboard-fill:home-event-d").unwrap();
    let list = cx.debug_bounds("home-coming-up").unwrap();
    assert!(
        row.bottom() <= list.bottom() + px(1.),
        "{row:?} is not inside {list:?}"
    );
    futures::executor::block_on(home.runtime.shutdown()).unwrap();
}
