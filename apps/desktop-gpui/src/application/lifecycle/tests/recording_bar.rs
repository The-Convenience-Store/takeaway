use super::*;
use crate::meeting::live::{LiveMeeting, SessionMode};
use crate::workspace::navigation::Route;

#[gpui::test]
fn floating_bar_hides_while_main_window_is_active_and_reopens_on_deactivate(
    cx: &mut gpui::TestAppContext,
) {
    let fixture = open_app_with_detached_note(cx);
    let activate = |window: gpui::AnyWindowHandle, cx: &mut gpui::TestAppContext| {
        let _ = cx.update(|cx| cx.update_window(window, |_, win, _| win.activate_window()));
        cx.run_until_parked();
    };

    activate(fixture.main_window, cx);
    cx.read(|cx| assert!(fixture.app_entity.read(cx).main_window_active));

    cx.update(|cx| {
        let live = fixture.app_entity.read(cx).meeting_host.live().clone();
        live.update(cx, |state, cx| {
            state.set(
                Some(crate::meeting::live::LiveMeeting::new(
                    fixture.session_id.clone(),
                    crate::meeting::live::SessionMode::Active,
                )),
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.read(|cx| assert!(!fixture.app_entity.read(cx).meeting_host.floating_open()));

    activate(fixture.detached_window, cx);
    cx.read(|cx| {
        let app = fixture.app_entity.read(cx);
        assert!(!app.main_window_active);
        assert!(app.meeting_host.floating_open());
    });

    let (open_bounds, expected_display_id) = cx.update(|cx| {
        let bounds = fixture
            .app_entity
            .update(cx, |app, cx| app.meeting_host.floating_bounds(cx))
            .expect("floating bounds while open");
        let display_id = fixture
            .app_entity
            .update(cx, |app, cx| app.meeting_host.floating_display_id(cx));
        (bounds, display_id)
    });

    activate(fixture.main_window, cx);
    cx.read(|cx| {
        let app = fixture.app_entity.read(cx);
        assert!(app.main_window_active);
        assert!(!app.meeting_host.floating_open());
    });

    activate(fixture.detached_window, cx);
    cx.update(|cx| {
        let (main_active, open) = {
            let app = fixture.app_entity.read(cx);
            (app.main_window_active, app.meeting_host.floating_open())
        };
        assert!(!main_active);
        assert!(open);
        let bounds = fixture
            .app_entity
            .update(cx, |app, cx| app.meeting_host.floating_bounds(cx));
        let display_id = fixture
            .app_entity
            .update(cx, |app, cx| app.meeting_host.floating_display_id(cx));
        assert_eq!(bounds, Some(open_bounds));
        assert_eq!(display_id, expected_display_id);
    });

    activate(fixture.main_window, cx);
    cx.update(|cx| {
        let session = fixture.session_id.clone();
        fixture.app_entity.update(cx, |app, _| {
            app.meeting_host.save_floating_for_test(
                session,
                Some(gpui::DisplayId::new(u64::MAX)),
                gpui::point(gpui::px(9999.), gpui::px(9999.)),
            );
        });
    });

    activate(fixture.detached_window, cx);
    cx.update(|cx| {
        let bounds = fixture
            .app_entity
            .update(cx, |app, cx| app.meeting_host.floating_bounds(cx))
            .expect("reopened on default display");
        assert_ne!(bounds.origin, gpui::point(gpui::px(9999.), gpui::px(9999.)));
    });

    activate(fixture.main_window, cx);
    cx.read(|cx| {
        let app = fixture.app_entity.read(cx);
        assert!(app.main_window_active);
        assert!(!app.meeting_host.floating_open());
    });

    cx.update(|cx| {
        let workspace = fixture.app_entity.read(cx).workspace.clone();
        workspace.update(cx, |_, cx| {
            cx.emit(crate::workspace::WorkspaceAction::OpenFloatingPanel);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| assert!(fixture.app_entity.read(cx).meeting_host.floating_open()));

    activate(fixture.main_window, cx);
    cx.read(|cx| {
        let app = fixture.app_entity.read(cx);
        assert!(app.main_window_active);
        assert!(!app.meeting_host.floating_open());
    });

    let _ = cx.update(|cx| {
        let _ = cx.update_window(fixture.detached_window, |_, win, _| win.remove_window());
        cx.update_window(fixture.main_window, |_, win, _| win.remove_window())
    });
    let _ = futures::executor::block_on(fixture.runtime.shutdown());
}

#[gpui::test]
fn stop_on_the_floating_bar_brings_the_meeting_note_forward(cx: &mut gpui::TestAppContext) {
    let fixture = open_app_with_detached_note(cx);
    let session = fixture.session_id.clone();
    cx.update(|cx| {
        let app = fixture.app_entity.read(cx);
        let (live, workspace) = (app.meeting_host.live().clone(), app.workspace.clone());
        workspace.update(cx, |view, cx| view.open_route(Route::Empty, false, cx));
        live.update(cx, |state, cx| {
            let meeting = LiveMeeting::new(session.clone(), SessionMode::Active);
            state.set(Some(meeting), cx);
        });
        let _ = cx.update_window(fixture.detached_window, |_, window, _| {
            window.activate_window()
        });
    });
    cx.run_until_parked();

    cx.update(|cx| {
        fixture
            .app_entity
            .update(cx, |app, cx| app.meeting_host.press_floating_stop(cx))
    });
    // The note loads on the runtime's own threads before the route moves to it.
    let route = |cx: &gpui::App| {
        fixture
            .app_entity
            .read(cx)
            .workspace
            .read(cx)
            .current_route()
    };
    super::wait_until(cx, |cx| cx.read(route) == Route::Session(session.clone()));

    cx.read(|cx| {
        assert!(fixture.app_entity.read(cx).main_window_active);
        assert_eq!(route(cx), Route::Session(session.clone()));
    });
}
