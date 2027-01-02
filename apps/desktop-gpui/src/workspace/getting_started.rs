//! The getting started card at the top of Home: four steps that tick themselves.

use chrono::Utc;
use gpui::{AnyElement, Context, FontWeight, Role, SharedString, Window, div, prelude::*, px};

use super::{
    home::{coming_up, startable},
    navigation::Route,
    shell::WorkspaceView,
    timeline::{Precision, local_time, timestamp},
};
use crate::product::controls::icon;
use crate::product::local::getting_started::{self, Card, Shared};
use crate::ui::a11y::Accessible;
use crate::ui::theme::{radius, theme};

/// What a step's button does.
#[derive(Clone)]
enum Act {
    Connect,
    Record,
    Share(desktop_runtime::SessionId),
    Start(std::sync::Arc<str>),
}

struct Step {
    done: bool,
    /// Can only be done later: a dashed circle.
    later: bool,
    title: SharedString,
    detail: Option<SharedString>,
    /// Follows the detail and is never cut: the detail gives way instead.
    reminder: Option<SharedString>,
    button: Option<(&'static str, &'static str, Act)>,
}

impl Step {
    /// The detail and the reminder, as one line of words.
    fn said(&self) -> Option<String> {
        let detail = self.detail.as_ref()?;
        Some(match &self.reminder {
            Some(reminder) => format!("{detail} {reminder}"),
            None => detail.to_string(),
        })
    }
}

/// The step whose button stands out: a meeting that starts now, else the first one open.
fn main_step(steps: &[Step]) -> Option<usize> {
    steps
        .iter()
        .position(|step| matches!(step.button, Some((_, _, Act::Start(_)))))
        .or_else(|| steps.iter().position(|step| step.button.is_some()))
}

fn done(title: SharedString) -> Step {
    Step {
        done: true,
        later: false,
        title,
        detail: None,
        reminder: None,
        button: None,
    }
}

impl WorkspaceView {
    /// Reads the card again; called when the library, the calendar or the route changes.
    pub(super) fn load_getting_started(&mut self, cx: &mut Context<Self>) {
        // Kept in one field: a later read, or Hide, drops one that is out of date.
        let runtime = self.runtime.clone();
        self.getting_started_load = Some(cx.spawn(async move |this, cx| {
            let Ok(card) = getting_started::load(&runtime).await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.getting_started != card {
                    this.getting_started = card;
                    cx.notify();
                }
            });
        }));
    }

    fn hide_getting_started(&mut self, cx: &mut Context<Self>) {
        self.getting_started = None;
        self.getting_started_load = None;
        cx.notify();
        let runtime = self.runtime.clone();
        cx.spawn(async move |_, _| {
            if let Err(error) = getting_started::hide(&runtime).await {
                tracing::warn!(%error, "the card was not hidden for good");
            }
        })
        .detach();
    }

    /// The meeting step 4 names, whose Coming up row then has no second "Start now".
    pub(super) fn getting_started_meeting(&self, cx: &gpui::App) -> Option<std::sync::Arc<str>> {
        let card = self.getting_started.as_ref()?;
        if card.met || !card.calendar {
            return None;
        }
        let (events, _, timezone) = self.library.read(cx).upcoming_events();
        coming_up(&events, Utc::now(), timezone)
            .first()
            .and_then(|day| day.events.first())
            .map(|event| event.id.clone())
    }

    fn next_meeting_step(&self, card: &Card, cx: &Context<Self>) -> Step {
        let t = |words| SharedString::from(crate::i18n::t_resolved(words, cx).text);
        if card.met {
            return done(t("First meeting recorded"));
        }
        let mut step = Step {
            done: false,
            later: true,
            title: t("Your next meeting"),
            detail: None,
            reminder: None,
            button: None,
        };
        if !card.calendar {
            step.detail = Some(t("Connect your calendar to see your next meeting here."));
            return step;
        }
        let (events, use_24_hour_time, timezone) = self.library.read(cx).upcoming_events();
        let now = Utc::now();
        let days = coming_up(&events, now, timezone);
        let Some(event) = days.first().and_then(|day| day.events.first()) else {
            return step;
        };
        let today = local_time(now, timezone).date_naive();
        let start = local_time(event.start, timezone);
        let day = match (start.date_naive() - today).num_days() {
            ..=0 => t("Today"),
            1 => t("Tomorrow"),
            _ => start.format("%a %-d %b").to_string().into(),
        };
        let time = timestamp(
            start,
            Precision::Time,
            local_time(now, timezone)
                .format("%Y")
                .to_string()
                .parse()
                .unwrap_or(0),
            use_24_hour_time,
        );
        step.title = format!("{day}, {time}").into();
        let name = if event.title.trim().is_empty() {
            t("Busy")
        } else {
            event.title.to_string().into()
        };
        step.later = start.date_naive() > today;
        if startable(event, now) {
            step.button = Some((
                "getting-started-start",
                "Start now",
                Act::Start(event.id.clone()),
            ));
        }
        if card.reminds && event.start > now && !startable(event, now) {
            step.detail = Some(format!("{name}.").into());
            step.reminder = Some(t("Takeaway reminds you 2 minutes before."));
        } else {
            step.detail = Some(name);
        }
        step
    }

    fn getting_started_steps(&self, card: &Card, cx: &Context<Self>) -> [Step; 4] {
        let t = |words| SharedString::from(crate::i18n::t_resolved(words, cx).text);
        let open = |title: &'static str| Step {
            done: false,
            later: false,
            title: t(title),
            detail: None,
            reminder: None,
            button: None,
        };
        let calendar = if card.calendar {
            done(t("Calendar connected"))
        } else {
            Step {
                button: Some(("getting-started-connect", "Connect", Act::Connect)),
                ..open("Connect your calendar")
            }
        };
        let record = if card.recorded {
            done(t("First recording made"))
        } else {
            // Only promise notes when something will write them.
            let hosted = crate::product::account::current(cx)
                .claims
                .is_some_and(|claims| claims.has("transcription"));
            Step {
                detail: Some(t(if hosted || card.own_model {
                    "Say anything. Your notes are ready right after."
                } else {
                    "Say anything, then press Stop."
                })),
                button: Some(("getting-started-record", "Record", Act::Record)),
                ..open("Record one minute")
            }
        };
        let share = match card.shared {
            Some(Shared::Sent) => done(t("First notes shared")),
            Some(Shared::Ready) => done(t("First notes ready to send")),
            None => Step {
                button: card
                    .share_note
                    .clone()
                    .map(|id| ("getting-started-share", "Share", Act::Share(id))),
                ..open("Share your first notes")
            },
        };
        [calendar, record, share, self.next_meeting_step(card, cx)]
    }

    fn getting_started_act(&mut self, act: Act, cx: &mut Context<Self>) {
        match act {
            Act::Connect => self.open_route(Route::Calendar, false, cx),
            Act::Record => self.create(true, cx),
            // Asked only when the note will open, so the menu can't turn up later.
            Act::Share(id) if self.can_navigate(cx) => {
                self.note
                    .update(cx, |note, _| note.share_when_open(Some(id.clone())));
                self.open_session(id, cx);
            }
            Act::Share(_) => {}
            Act::Start(id) => self.open_event(id, true, cx),
        }
    }

    pub(super) fn getting_started_card(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let card = self.getting_started.as_ref()?;
        let colors = theme(window);
        let title = crate::i18n::t_resolved("Getting started", cx);
        let count = SharedString::from(crate::i18n::tf(
            "{done} of {total}",
            &[("done", &card.done().to_string()), ("total", "4")],
            cx,
        ));
        let hide = crate::i18n::t_resolved("Hide", cx);
        let done_word = crate::i18n::t_resolved("Done", cx);
        let todo_word = crate::i18n::t_resolved("Not done", cx);
        let steps = self.getting_started_steps(card, cx);
        let primary = main_step(&steps);
        let mut rows = Vec::new();
        for (index, step) in steps.into_iter().enumerate() {
            let state = if step.done {
                done_word.text
            } else {
                todo_word.text
            };
            let spoken = match step.said() {
                Some(detail) => format!("{}. {detail} {state}", step.title),
                None => format!("{}. {state}", step.title),
            };
            let circle = div()
                .size(px(18.))
                .flex_none()
                .rounded(radius::ROUND)
                .flex()
                .items_center()
                .justify_center()
                .map(|circle| {
                    if step.done {
                        circle.bg(colors.primary).child(icon(
                            "product/CheckIcon.svg",
                            11.,
                            colors.primary_foreground,
                        ))
                    } else {
                        circle
                            .border_1()
                            .border_color(colors.muted_foreground)
                            .when(step.later, |circle| circle.border_dashed())
                    }
                });
            let button = step.button.map(|(id, label, act)| {
                Self::home_button(
                    id,
                    crate::i18n::t_resolved(label, cx).text,
                    primary == Some(index),
                    move |this, _, cx| this.getting_started_act(act.clone(), cx),
                    window,
                    cx,
                )
            });
            rows.push(
                div()
                    .id(("getting-started-step", index))
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(spoken))
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_h(px(48.))
                    .py_1p5()
                    .when(index > 0, |row| {
                        row.border_t_1().border_color(colors.border)
                    })
                    .child(circle)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .line_clamp(2)
                                    .text_sm()
                                    .line_height(px(20.))
                                    .when(!step.done, |title| title.font_weight(FontWeight::MEDIUM))
                                    .when(step.done, |title| {
                                        title.text_color(colors.muted_foreground)
                                    })
                                    .child(step.title),
                            )
                            .children(step.detail.map(|detail| {
                                let line = div()
                                    .text_xs()
                                    .line_height(px(16.))
                                    .text_color(colors.muted_foreground);
                                match step.reminder {
                                    // One line for the name, so the sentence after it is whole.
                                    Some(reminder) => line
                                        .flex()
                                        .flex_wrap()
                                        .gap_x_1()
                                        .child(div().max_w_full().truncate().child(detail))
                                        .child(reminder),
                                    None => line.line_clamp(2).text_ellipsis().child(detail),
                                }
                            })),
                    )
                    .children(button),
            );
        }
        let foreground = colors.foreground;
        Some(
            div()
                .id("home-getting-started")
                .w_full()
                .flex_none()
                .px_4()
                .pt_3()
                .pb_1()
                .rounded(radius::LG)
                .border_1()
                .border_color(colors.border)
                .bg(colors.card)
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("home-getting-started-title")
                                .a11y_heading(title.text, 2)
                                .a11y_language(title.locale)
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(title.text),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(count),
                        )
                        .child(
                            div()
                                .id("getting-started-hide")
                                .a11y_button(hide.text)
                                .a11y_language(hide.locale)
                                // A bigger area to click than the word.
                                .px_2()
                                .py_1p5()
                                .mr(px(-8.))
                                .my(px(-6.))
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .cursor_pointer()
                                .rounded(radius::SM)
                                .hover(move |style| style.text_color(foreground))
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.hide_getting_started(cx)),
                                )
                                .keyboard_stop("getting-started-hide", false, window, cx)
                                .child(hide.text),
                        ),
                )
                .child(
                    div()
                        .id("home-getting-started-steps")
                        .role(Role::List)
                        .aria_label(title.text)
                        .flex()
                        .flex_col()
                        .children(rows),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::LaneContext;
    use crate::product::local::getting_started::Card;
    use crate::workspace::shell::Navigate;
    use desktop_runtime::{RuntimeHandle, SessionId};

    /// Each step's title, detail and button.
    fn steps(
        cx: &mut gpui::TestAppContext,
        card: Card,
    ) -> Vec<(String, Option<String>, Option<&'static str>)> {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("card.sqlite"),
        })
        .unwrap();
        let lane = LaneContext {
            runtime: runtime.clone(),
        };
        let cx = cx.add_empty_window();
        let workspace =
            cx.update(|window, cx| cx.new(|cx| WorkspaceView::new(lane, ready, window, cx)));
        let found = workspace.update(cx, |workspace, cx| {
            workspace
                .getting_started_steps(&card, cx)
                .into_iter()
                .map(|step| {
                    (
                        step.title.to_string(),
                        step.said(),
                        step.button.map(|button| button.1),
                    )
                })
                .collect()
        });
        futures::executor::block_on(runtime.shutdown()).unwrap();
        found
    }

    #[gpui::test]
    fn a_new_person_is_asked_to_connect_then_record(cx: &mut gpui::TestAppContext) {
        let found = steps(cx, Card::default());
        assert_eq!(found[0].2, Some("Connect"));
        assert_eq!(found[1].2, Some("Record"));
        // Nothing writes notes without time or an own model, so none are promised.
        assert_eq!(
            found[1].1.as_deref(),
            Some("Say anything, then press Stop.")
        );
        assert_eq!(found[2].2, None, "no notes to share yet");
        assert_eq!(found[3].0, "Your next meeting");
        assert_eq!(found[3].2, None);
    }

    #[test]
    fn a_meeting_that_starts_now_has_the_main_button() {
        let step = |act: Option<Act>| Step {
            done: act.is_none(),
            later: false,
            title: "".into(),
            detail: None,
            reminder: None,
            button: act.map(|act| ("id", "label", act)),
        };
        let start = || Act::Start("e".into());
        let all = [step(None), step(Some(Act::Record)), step(Some(start()))];
        assert_eq!(main_step(&all), Some(2));
        assert_eq!(main_step(&all[..2]), Some(1));
        assert_eq!(main_step(&all[..1]), None);
    }

    #[gpui::test]
    fn leaving_or_hiding_drops_what_was_still_on_its_way(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let start = || {
            RuntimeHandle::start(desktop_runtime::Profile {
                database: directory.path().join("card.sqlite"),
            })
            .unwrap()
        };
        // Opened once to write the row: the library answers Busy until it is ready.
        let (runtime, ready) = start();
        futures::executor::block_on(ready.receive()).unwrap();
        futures::executor::block_on(
            runtime
                .submit(|services| async move {
                    services
                        .executor
                        .execute(
                            "INSERT INTO app_settings (id, value_json) VALUES ('getting_started', '{}')"
                                .into(),
                            vec![],
                        )
                        .await
                        .map_err(crate::workspace::mutations::failure)
                })
                .unwrap()
                .receive(),
        )
        .unwrap();
        futures::executor::block_on(runtime.shutdown()).unwrap();
        let (runtime, ready) = start();
        let lane = LaneContext {
            runtime: runtime.clone(),
        };
        let cx = cx.add_empty_window();
        let workspace =
            cx.update(|window, cx| cx.new(|cx| WorkspaceView::new(lane, ready, window, cx)));
        // Share, then Home before the note has loaded.
        workspace.update(cx, |workspace, cx| {
            workspace.ready = true;
            workspace.getting_started_act(Act::Share(SessionId("s".into())), cx);
            assert!(workspace.note.read(cx).share_asked());
            workspace.open_route(Route::Empty, false, cx);
            assert!(!workspace.note.read(cx).share_asked());
        });
        // Share, then Back before the note has loaded.
        workspace.update(cx, |workspace, cx| {
            // Back needs somewhere to go: Home is not in history.
            workspace.open_route(Route::Templates, false, cx);
            workspace.open_route(Route::Calendar, false, cx);
            workspace.getting_started_act(Act::Share(SessionId("s".into())), cx);
            assert!(workspace.note.read(cx).share_asked());
            workspace.navigate(Navigate::History(false), cx);
            assert_eq!(workspace.current_route(), Route::Templates);
            assert!(!workspace.note.read(cx).share_asked());
            workspace.open_route(Route::Empty, false, cx);
        });
        // Polled: on a busy Mac the library can take seconds to open.
        let until = |cx: &mut gpui::VisualTestContext,
                     what: &str,
                     done: &dyn Fn(&WorkspaceView) -> bool| {
            for _ in 0..4_000 {
                cx.run_until_parked();
                if workspace.update(cx, |workspace, _| done(workspace)) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("{what} within 20 seconds");
        };
        let recorded = |workspace: &WorkspaceView| {
            workspace
                .getting_started
                .as_ref()
                .is_some_and(|card| card.recorded)
        };
        // Stop pressed with Home already open: the tick shows where the person is.
        until(cx, "no card was read", &|workspace| {
            workspace.getting_started.is_some()
        });
        // The library's first reads load the card again; let them finish first.
        for _ in 0..100 {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        workspace.update(cx, |workspace, _| assert!(!recorded(workspace)));
        let session = SessionId("s".into());
        futures::executor::block_on(crate::product::local::getting_started::mark_recorded(
            &runtime, &session, "", true,
        ))
        .unwrap();
        workspace.update(cx, |workspace, cx| {
            workspace.set_recording(session.clone(), true, cx);
            workspace.set_recording(session.clone(), false, cx);
        });
        until(cx, "the tick did not show", &recorded);
        // A read on its way when Hide is pressed doesn't bring the card back.
        workspace.update(cx, |workspace, cx| {
            workspace.load_getting_started(cx);
            workspace.hide_getting_started(cx);
        });
        // A fixed wait: nothing may come back.
        for _ in 0..100 {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        workspace.update(cx, |workspace, _| {
            assert_eq!(workspace.getting_started, None)
        });
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    #[gpui::test]
    fn done_steps_have_no_button_and_say_only_what_is_known(cx: &mut gpui::TestAppContext) {
        let found = steps(
            cx,
            Card {
                calendar: true,
                recorded: true,
                shared: Some(Shared::Ready),
                share_note: Some(SessionId("n".into())),
                own_model: true,
                ..Card::default()
            },
        );
        assert_eq!(found[0].0, "Calendar connected");
        assert_eq!(found[2].0, "First notes ready to send");
        assert!(found[..3].iter().all(|step| step.2.is_none()), "{found:?}");
    }
}
