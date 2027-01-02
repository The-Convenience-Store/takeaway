//! While the library takes long to open, the main window says why
//! (waiting for the running app to exit, or migrating), and a database from a newer app
//! shows "Takeaway needs an update".

use std::time::Duration;

use desktop_runtime::{RuntimeHandle, RuntimeState, StartupStatus};
use futures::{FutureExt, future::select};
use gpui::{
    App, ClipboardItem, Div, FocusHandle, Global, KeyDownEvent, MouseButton, SharedString, Window,
    div, prelude::*, px,
};

use crate::{
    meeting::{MeetingServices, recording_probe},
    platform::package,
    ui::{
        a11y::Accessible,
        theme::{MEDIUM, Theme, radius, theme},
    },
};

/// How long the library may take to open before the window says why.
const DELAY: Duration = Duration::from_millis(400);
const NEEDS_UPDATE: &str = "Your data was updated by a newer version of Takeaway, such as Takeaway Nightly, and this version cannot open it yet. Your existing data was left unchanged. Install the latest version of Takeaway, or keep using the newer app until this version catches up.";
const SUPPORT_URL: &str = "https://github.com/The-Convenience-Store/takeaway/issues";

#[derive(Clone)]
struct RefusalFocus {
    gate: FocusHandle,
    support: FocusHandle,
    copy_details: FocusHandle,
    quit: FocusHandle,
}

impl RefusalFocus {
    fn new(cx: &App) -> Self {
        Self {
            gate: cx.focus_handle().tab_stop(false).tab_index(0),
            support: cx.focus_handle().tab_stop(true).tab_index(1),
            copy_details: cx.focus_handle().tab_stop(true).tab_index(2),
            quit: cx.focus_handle().tab_stop(true).tab_index(3),
        }
    }

    fn contains_window_focus(&self, window: &Window) -> bool {
        [&self.gate, &self.support, &self.copy_details, &self.quit]
            .into_iter()
            .any(|handle| handle.is_focused(window))
    }
}

#[derive(Clone)]
pub struct StartupGate {
    notice: Option<Notice>,
    copied: bool,
    focus: RefusalFocus,
}

impl Global for StartupGate {}

#[derive(Clone, Debug, PartialEq)]
enum Notice {
    Loading(SharedString),
    NeedsUpdate(SharedString),
}

struct Refusal {
    title: &'static str,
    detail: SharedString,
    copy_text: String,
}

/// Follows the runtime's startup; observe [`StartupGate`] to redraw.
pub fn install(runtime: &RuntimeHandle, cx: &mut App) {
    cx.set_global(StartupGate {
        notice: None,
        copied: false,
        focus: RefusalFocus::new(cx),
    });
    let mut state = runtime.state();
    let mut status = runtime.startup();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(DELAY).await;
        loop {
            let (notice, starting) = {
                let state = state.borrow_and_update();
                (
                    notice(&state, &status.borrow_and_update()),
                    matches!(*state, RuntimeState::Starting),
                )
            };
            cx.update(|cx| {
                let (copied, focus) = cx
                    .try_global::<StartupGate>()
                    .map(|gate| (gate.notice == notice && gate.copied, gate.focus.clone()))
                    .unwrap_or_else(|| (false, RefusalFocus::new(cx)));
                cx.set_global(StartupGate {
                    notice,
                    copied,
                    focus,
                });
            });
            if !starting {
                return;
            }
            let (changed, _) = select(state.changed().boxed(), status.changed().boxed())
                .await
                .factor_first();
            if changed.is_err() {
                return;
            }
        }
    })
    .detach();
}

#[cfg(test)]
pub(super) fn refuse(cx: &mut App) {
    cx.set_global(StartupGate {
        notice: Some(Notice::NeedsUpdate("newer database".into())),
        copied: false,
        focus: RefusalFocus::new(cx),
    });
}

fn mark_copied(cx: &mut App) {
    if let Some(gate) = cx.try_global::<StartupGate>().cloned() {
        cx.set_global(StartupGate {
            copied: true,
            ..gate
        });
    }
}

fn notice(state: &RuntimeState, status: &StartupStatus) -> Option<Notice> {
    let detail = match (state, status) {
        (RuntimeState::Closed(Err(error)), _)
            if error
                .to_string()
                .contains("created by a newer version of Takeaway") =>
        {
            return Some(Notice::NeedsUpdate(error.to_string().into()));
        }
        (RuntimeState::Starting, StartupStatus::Opening) => {
            "Checking your local database. This is taking longer than expected.".into()
        }
        (RuntimeState::Starting, StartupStatus::WaitingForLock) => {
            "Another Takeaway process is preparing your data, possibly finishing an update. The app will open automatically when it is ready.".into()
        }
        (RuntimeState::Starting, StartupStatus::Migrating { current, total }) => format!(
            "Migrating your local database ({current} of {total}). This may take a few minutes."
        )
        .into(),
        _ => return None,
    };
    Some(Notice::Loading(detail))
}

fn refusal_for(notice: &Notice) -> Option<Refusal> {
    let version = format!(
        "{} ({})",
        package::VERSION,
        package::tray_channel(package::channel())
    );
    let os = format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH);
    match notice {
        Notice::Loading(_) => None,
        Notice::NeedsUpdate(error) => Some(Refusal {
            title: "Takeaway needs an update",
            detail: NEEDS_UPDATE.into(),
            copy_text: format!(
                "Issue: Database requires a newer version of Takeaway\nVersion: {version}\nOS: {os}\nError: {error}"
            ),
        }),
    }
}

/// Startup refused the library and the window says why. The app exits then, so closing the
/// window quits: a hidden process would answer the next launch without checking again.
pub fn refused(cx: &App) -> bool {
    cx.try_global::<StartupGate>()
        .and_then(|gate| gate.notice.as_ref())
        .is_some_and(|notice| !matches!(notice, Notice::Loading(_)))
}

fn support_link(
    id: &'static str,
    label: &'static str,
    text: &'static str,
    url: &'static str,
    focus: &FocusHandle,
    window: &Window,
    colors: &Theme,
) -> gpui::Stateful<Div> {
    let click_focus = focus.clone();
    div()
        .id(id)
        .track_focus(focus)
        .a11y_link(label)
        .px_1()
        .rounded(radius::SM)
        .border_1()
        .border_color(if focus.is_focused(window) {
            colors.ring
        } else {
            colors.background
        })
        .underline()
        .cursor_pointer()
        .text_color(colors.foreground)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            click_focus.focus(window, cx);
            cx.stop_propagation();
        })
        .on_click(move |_, _, cx| cx.open_url(url))
        .child(text)
}

pub fn is_active(cx: &App) -> bool {
    cx.try_global::<StartupGate>()
        .is_some_and(|gate| gate.notice.is_some())
}

pub fn gate(window: &mut Window, cx: &mut App) -> Option<Div> {
    let gate = cx.try_global::<StartupGate>()?;
    let notice = gate.notice.as_ref()?;
    let colors = theme(window);
    let refusal = refusal_for(notice);
    let detail: SharedString = match (&refusal, notice) {
        (Some(refusal), _) => refusal.detail.clone(),
        (None, Notice::Loading(detail)) => detail.clone(),
        (None, _) => unreachable!(),
    };
    let copied = gate.copied;
    let focus = gate.focus.clone();
    if refusal.is_some() && !focus.contains_window_focus(window) {
        window.focus(&focus.gate, cx);
    }
    Some(
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .bg(colors.background)
            .text_color(colors.foreground)
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .child(
                div()
                    .id("startup-gate")
                    .when_some(refusal.as_ref().map(|r| r.title), |view, title| {
                        view.a11y_group(gpui::Role::Region, title)
                            .track_focus(&focus.gate)
                    })
                    .capture_key_down(|event: &KeyDownEvent, window, cx| {
                        let stroke = &event.keystroke;
                        if stroke.key == "tab"
                            && !stroke.modifiers.control
                            && !stroke.modifiers.alt
                            && !stroke.modifiers.platform
                            && !stroke.modifiers.function
                        {
                            if stroke.modifiers.shift {
                                window.focus_prev(cx);
                            } else {
                                window.focus_next(cx);
                            }
                            cx.stop_propagation();
                        }
                    })
                    .max_w(px(460.))
                    .px_6()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .text_center()
                    .when_some(refusal.as_ref().map(|r| r.title), |view, title| {
                        view.child(
                            div()
                                .id("startup-title")
                                .a11y_heading(title, 1)
                                .text_size(px(16.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                    })
                    .child(
                        div()
                            .id("startup-detail")
                            .a11y_text(detail.clone())
                            .text_sm()
                            .line_height(px(20.))
                            .text_color(colors.muted_foreground)
                            .child(detail),
                    )
                    .when_some(refusal, |view, refusal| {
                        let copy_text = refusal.copy_text;
                        let copy_focus = focus.copy_details.clone();
                        let quit_focus = focus.quit.clone();
                        let copy_label = if copied {
                            "Copied details"
                        } else {
                            "Copy details"
                        };
                        view.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_center()
                                .gap_x_3()
                                .gap_y_1()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(support_link(
                                    "startup-support",
                                    "Report this on GitHub",
                                    "Report this on GitHub",
                                    SUPPORT_URL,
                                    &focus.support,
                                    window,
                                    &colors,
                                )),
                        )
                        .child(
                            div()
                                .mt_2()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .child(
                                    div()
                                        .id("startup-copy-details")
                                        .track_focus(&focus.copy_details)
                                        .a11y_button(copy_label)
                                        .h(px(36.))
                                        .px_4()
                                        .rounded(radius::CONTROL)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .border_1()
                                        .border_color(if focus.copy_details.is_focused(window) {
                                            colors.ring
                                        } else {
                                            colors.border
                                        })
                                        .bg(colors.secondary)
                                        .text_color(colors.secondary_foreground)
                                        .text_sm()
                                        .font_weight(MEDIUM)
                                        .cursor_pointer()
                                        .hover(|style| style.bg(colors.accent))
                                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                            copy_focus.focus(window, cx);
                                            cx.stop_propagation();
                                        })
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_text.clone(),
                                            ));
                                            mark_copied(cx);
                                        })
                                        .child(copy_label),
                                )
                                .child({
                                    let quit = crate::i18n::t_resolved("Quit", cx);
                                    div()
                                        .id("startup-quit")
                                        .track_focus(&focus.quit)
                                        .a11y_button(quit.text)
                                        .a11y_language(quit.locale)
                                        .h(px(36.))
                                        .px_4()
                                        .rounded(radius::CONTROL)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .border_1()
                                        .border_color(if focus.quit.is_focused(window) {
                                            colors.ring
                                        } else {
                                            colors.primary
                                        })
                                        .bg(colors.primary)
                                        .text_color(colors.primary_foreground)
                                        .text_sm()
                                        .font_weight(MEDIUM)
                                        .cursor_pointer()
                                        .hover(|style| style.bg(colors.primary.opacity(0.9)))
                                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                            quit_focus.focus(window, cx);
                                            cx.stop_propagation();
                                        })
                                        .on_click(|_, _, cx| {
                                            // A refused library has no runtime to drain.
                                            crate::platform::terminate::drained();
                                            cx.quit()
                                        })
                                        .child(quit.text)
                                }),
                        )
                        .when(copied, |view| {
                            view.child(
                                div()
                                    .id("startup-copy-status")
                                    .a11y_status("Details copied to clipboard", false)
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child("Details copied to clipboard"),
                            )
                        })
                    }),
            ),
    )
}

/// Shares the meeting services, then asks for a search index merge.
pub(super) fn publish_meetings(services: &MeetingServices, runtime: &RuntimeHandle, cx: &mut App) {
    cx.set_global(services.clone());
    if let Err(error) = runtime.compact_search(recording_probe(cx)) {
        tracing::warn!(%error, "could not ask for the search index merge");
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use desktop_runtime::{Profile, RuntimeHandle};
    use futures::executor::block_on;

    use super::{super::ProfileStorage, publish_meetings};
    use crate::meeting::{MeetingServices, capture::CaptureService, playback::Playback};

    #[gpui::test]
    fn start_asks_for_the_search_index_merge(cx: &mut gpui::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("test.sqlite");
        let (runtime, ready) = RuntimeHandle::start(Profile { database }).unwrap();
        block_on(ready.receive()).unwrap();
        for sql in [
            "INSERT INTO sessions (id,title) VALUES ('a','first'),('b','second')",
            "UPDATE sessions SET deleted_at='2026-01-01T00:00:00Z' WHERE id='a'",
        ] {
            let write = runtime.submit(move |services| async move {
                let done = services.executor.execute(sql.into(), vec![]).await;
                done.map_err(crate::product::local::failure)?;
                Ok(())
            });
            block_on(write.unwrap().receive()).unwrap();
            block_on(runtime.sync_search().unwrap().receive()).unwrap();
        }
        let meta = root.path().join("vault/search_index/meta.json");
        let removed = || {
            let meta: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&meta).unwrap()).unwrap();
            let segments = meta["segments"].as_array().unwrap();
            segments.iter().any(|segment| !segment["deletes"].is_null())
        };
        assert!(removed());

        let vault = root.path().join("vault");
        let services = MeetingServices {
            capture: CaptureService::spawn(
                runtime.clone(),
                Arc::new(takeaway_audio_mock::MockAudio::new(1)),
                Arc::new(ProfileStorage {
                    root: vault.clone(),
                    vault: vault.clone(),
                }),
                Arc::new(|_| Box::pin(std::future::pending())),
            )
            .unwrap(),
            playback: Playback::spawn().unwrap(),
            vault,
        };
        cx.update(|cx| publish_meetings(&services, &runtime, cx));

        for _ in 0..300 {
            if !removed() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!removed(), "the start did not ask for a merge");
        block_on(runtime.shutdown()).unwrap();
    }
}
