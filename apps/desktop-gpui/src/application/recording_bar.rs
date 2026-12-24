//! The floating recording bar, as the app drives it.

use gpui::Context;

use super::ApplicationView;
use crate::workspace::navigation::Route;

impl ApplicationView {
    /// Stop on the bar also brings Takeaway forward on that meeting's note.
    fn follow_bar_stop(&mut self, cx: &mut Context<Self>) {
        let (app, window) = (cx.weak_entity(), self.window);
        self.meeting_host.set_on_bar_stop(move |session, cx| {
            let app = app.clone();
            // Deferred: the bar is still handling its own click.
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    app.update(cx, |app, cx| {
                        app.show_main(window, cx);
                        app.leave_product(Route::Session(session), cx);
                    })
                });
            });
        });
    }

    pub(super) fn sync_floating_bar(&mut self, cx: &mut Context<Self>) {
        let active_session = self
            .meeting_host
            .live()
            .read(cx)
            .current()
            .filter(|live| live.mode == crate::meeting::live::SessionMode::Active)
            .map(|live| &live.session);
        if active_session != self.floating_pinned_session.as_ref() {
            self.floating_pinned_session = None;
        }
        let enabled = self.notifications.floating_bar_enabled()
            && (!self.main_window_active
                || (active_session.is_some()
                    && active_session == self.floating_pinned_session.as_ref()));
        self.follow_bar_stop(cx);
        if let Err(error) = self
            .meeting_host
            .sync_floating(enabled, self.services.as_ref(), cx)
        {
            self.status(&error.to_string(), cx);
        }
    }
}
