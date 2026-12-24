//! Keeps a note's page clear of the Ask box that floats over it.

use gpui::{App, Entity, IntoElement, Window, div, prelude::*, px};

use crate::chat::{ChatView, reserved_width};

/// The box's 12px offset and 40px height, and 12px of air above it.
const ASK_BOX_ROOM: f32 = 64.;

/// `page` stopping above the box while it floats, so every tab's last line, the line under the
/// note and the caret clear it. Docked in the right panel, the box covers nothing.
pub fn above_ask_box(
    chat: &Entity<ChatView>,
    page: impl IntoElement,
    window: &Window,
    cx: &App,
) -> gpui::Div {
    let floats = reserved_width(chat, window, cx) == 0.;
    div()
        .size_full()
        .flex()
        .flex_col()
        .when(floats, |room| room.pb(px(ASK_BOX_ROOM)))
        .child(div().flex_1().min_h_0().child(page))
}

#[cfg(test)]
mod tests {
    use desktop_runtime::{Profile, RuntimeHandle, SessionId};
    use gpui::{Context, Render, TestAppContext, WeakEntity, size};

    use super::*;
    use crate::workspace::navigation::Route;

    /// A page far taller than the window, as long notes are.
    struct LongNote(Entity<ChatView>);

    impl Render for LongNote {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let notes = div()
                .id("long-notes")
                .debug_selector(|| "notes-viewport".into())
                .size_full()
                .overflow_y_scroll()
                .child(div().h(px(4000.)));
            above_ask_box(&self.0, notes, window, cx)
        }
    }

    #[gpui::test]
    fn a_long_note_ends_above_the_ask_box_even_in_a_small_window(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(crate::ui::theme::UiFonts::init);
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("room.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let chat = cx.new(|cx| ChatView::new(runtime.clone(), WeakEntity::new_invalid(), cx));
        chat.update(cx, |chat, cx| {
            chat.set_route(Route::Session(SessionId("s".into())), cx)
        });
        let (_view, cx) = cx.add_window_view(|_, _| LongNote(chat.clone()));
        for height in [800., 320.] {
            cx.simulate_resize(size(px(520.), px(height)));
            cx.run_until_parked();
            let notes = cx.debug_bounds("notes-viewport").unwrap();
            // The box's top is 52px above the window's bottom.
            assert!(notes.bottom() <= px(height - 52.), "{notes:?} at {height}");
        }
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }
}
