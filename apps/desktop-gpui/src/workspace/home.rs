//! Home: the meetings coming up in the next few days, and every meeting so far.

use chrono::{DateTime, Datelike, NaiveDate, TimeDelta, Utc};
use chrono_tz::Tz;
use gpui::{AnyElement, App, Context, FontWeight, Hsla, SharedString, Window, div, prelude::*, px};
use std::sync::Arc;

use super::{
    shell::WorkspaceView,
    timeline::{Precision, TimelineEvent, local_time, timestamp},
};
use crate::ui::a11y::Accessible;
use crate::ui::theme::{SERIF, SERIF_WEIGHT, Theme, radius, theme};

/// How many days with meetings "Coming up" lists.
const DAYS: usize = 5;
/// "Start now" shows this long before a meeting and while it runs.
const LEAD: TimeDelta = TimeDelta::minutes(10);
/// A Coming up row's height.
const ROW_HEIGHT: f32 = 56.;
/// The Home column's width, shared by Coming up and the list.
pub(super) const COLUMN_WIDTH: f32 = 640.;

#[derive(Debug, PartialEq)]
pub struct Day<'a> {
    pub date: NaiveDate,
    pub events: Vec<&'a TimelineEvent>,
}

/// A meeting row's Tab stop. `on_row` notes where the key is; "Start now" counts as its row.
fn row_stop(
    id: &SharedString,
    index: usize,
    on_row: &mut Option<usize>,
    window: &mut Window,
    cx: &mut App,
) -> gpui::FocusHandle {
    let focus = crate::ui::a11y::tab_stop(id.clone(), window, cx);
    if focus.contains_focused(window, cx) {
        *on_row = Some(index);
    }
    focus
}

/// The scroll of Home's "Coming up" card, moved to the row the Tab key is on.
fn follow_stop(on_row: Option<usize>, window: &mut Window, cx: &mut App) -> gpui::ScrollHandle {
    let state = window.use_keyed_state("home-coming-up-follow", cx, |_, _| {
        (gpui::ScrollHandle::default(), None)
    });
    state.update(cx, |(scroll, last), _| {
        // Only when the stop moves, so the wheel still scrolls the card.
        if on_row != *last {
            *last = on_row;
            if let Some(row) = on_row {
                scroll.scroll_to_item(row);
            }
        }
        scroll.clone()
    })
}

/// Timed events that haven't ended, grouped by local day, for the first few days that have any.
pub fn coming_up(
    events: &[TimelineEvent],
    now: DateTime<Utc>,
    timezone: Option<Tz>,
) -> Vec<Day<'_>> {
    let mut upcoming: Vec<&TimelineEvent> = events
        .iter()
        .filter(|event| !event.all_day && event.end.unwrap_or(event.start) > now)
        .collect();
    upcoming.sort_by_key(|event| event.start);
    let mut days: Vec<Day> = Vec::new();
    for event in upcoming {
        let date = local_time(event.start, timezone).date_naive();
        if let Some(day) = days.last_mut().filter(|day| day.date == date) {
            day.events.push(event);
        } else if days.len() == DAYS {
            break;
        } else {
            days.push(Day {
                date,
                events: vec![event],
            });
        }
    }
    days
}

pub fn startable(event: &TimelineEvent, now: DateTime<Utc>) -> bool {
    event.start - now <= LEAD && event.end.unwrap_or(event.start + LEAD) > now
}

/// Who was there, by first name: "Maya", "Maya & Jordan", "Maya, Jordan & 2 others", or "Me"
/// for a note without a meeting. `None` when a meeting's attendees are unknown.
pub(super) fn attendees(participants: &str, has_event: bool, locale: &str) -> Option<String> {
    let names: Vec<&str> = participants
        .split('\u{1f}')
        .filter_map(|name| name.split('@').next()?.split_whitespace().next())
        .collect();
    let tf = |msgid, args: &[(&str, &str)]| crate::i18n::tf_for(locale, msgid, args);
    Some(match names.as_slice() {
        [] if has_event => return None,
        [] => crate::i18n::t_for(locale, "Me").into_owned(),
        [one] => (*one).to_owned(),
        [first, second] => tf(
            "{first} & {second}",
            &[("first", first), ("second", second)],
        ),
        [first, second, _] => tf(
            "{first}, {second} & 1 other",
            &[("first", first), ("second", second)],
        ),
        [first, second, rest @ ..] => tf(
            "{first}, {second} & {count} others",
            &[
                ("first", first),
                ("second", second),
                ("count", &rest.len().to_string()),
            ],
        ),
    })
}

/// A list time with its AM or PM smaller and muted: "4:52" then a small "PM".
pub(super) fn time_text(text: &str, muted: Hsla) -> gpui::Div {
    let (main, meridiem) = match text.rsplit_once(' ') {
        Some((main, meridiem @ ("AM" | "PM"))) => (main, Some(meridiem)),
        _ => (text, None),
    };
    div()
        .flex()
        .flex_none()
        .items_baseline()
        .gap(px(2.))
        .font_features(crate::ui::theme::tabular_figures())
        .child(SharedString::from(main.to_owned()))
        .when_some(meridiem, |view, meridiem| {
            view.child(
                div()
                    .text_size(px(10.))
                    .text_color(muted)
                    .child(SharedString::from(meridiem.to_owned())),
            )
        })
}

impl WorkspaceView {
    pub(super) fn show_first_use(&self, cx: &App) -> bool {
        let library = self.library.read(cx);
        if !library.has_loaded() || !library.is_empty() {
            return false;
        }
        let (events, _, timezone) = library.upcoming_events();
        coming_up(&events, Utc::now(), timezone).is_empty()
    }

    /// Home: New note and Invite top right, then one column of Coming up and
    /// the meetings list, which scrolls on its own above the Ask bar.
    pub(super) fn home(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = theme(window);
        let pill = |id: &'static str,
                    icon: &'static str,
                    label: crate::i18n::LocalizedText,
                    window: &mut Window,
                    cx: &mut Context<Self>| {
            div()
                .id(id)
                .a11y_button(label.text)
                .a11y_language(label.locale)
                .h(px(28.))
                .px_3()
                .flex()
                .items_center()
                .gap_1p5()
                .rounded(radius::CONTROL)
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .text_sm()
                .cursor_pointer()
                .hover(|style| style.bg(colors.accent))
                .keyboard_stop(id, false, window, cx)
                .child(
                    gpui::svg()
                        .path(icon)
                        .size(px(14.))
                        .text_color(colors.foreground),
                )
                .child(label.text)
        };
        let meetings = crate::i18n::t_resolved("Meetings", cx);
        // The card has its own condition: setup's welcome note means the library is never empty.
        let body = if self.getting_started.is_none() && self.show_first_use(cx) {
            self.first_use_home(&colors, window, cx)
        } else {
            div()
                .w_full()
                .max_w(px(COLUMN_WIDTH))
                .h_full()
                .flex()
                .flex_col()
                .gap_6()
                .children(self.getting_started_card(window, cx))
                .children(self.coming_up(window, cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        // A new library has no list yet, so no heading either.
                        .when(!self.library.read(cx).is_empty(), |list| {
                            list.child(
                                div()
                                    .flex_none()
                                    .pl_3()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .id("home-meetings-title")
                                            .a11y_heading(meetings.text, 2)
                                            .a11y_language(meetings.locale)
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(meetings.text),
                                    )
                                    .child(self.sort_button(window, cx)),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(self.library.clone()),
                        ),
                )
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                crate::zoom::top_bar(div(), cx)
                    .flex_none()
                    .pl_4()
                    .pr(
                        if crate::chat::reserved_width(&self.chat, window, cx) > 0. {
                            px(16.)
                        } else {
                            crate::zoom::top_bar_end(px(16.), cx)
                        },
                    )
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(crate::zoom::drag_space())
                    .child(
                        pill(
                            "home-new-note",
                            "workspace/PlusIcon.svg",
                            crate::i18n::t_resolved("New note", cx),
                            window,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.create(false, cx))),
                    )
                    // Invite sits top right on Home, where sharing is expected.
                    .child(
                        pill(
                            "home-invite",
                            "product/UserAdd01Icon.svg",
                            crate::i18n::t_resolved("Invite", cx),
                            window,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.open_invite(window, cx))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px_8()
                    // The Ask bar floats at the bottom; the list ends above it.
                    .pb(px(64.))
                    .flex()
                    .justify_center()
                    .child(body),
            )
            .into_any_element()
    }

    /// A compact welcome when there are no notes and no meetings to show yet. It teaches the
    /// first action and keeps the hosted path front and centre.
    fn first_use_home(
        &self,
        colors: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let welcome = crate::i18n::t_resolved("Welcome to Takeaway", cx);
        let hosted = crate::i18n::t_resolved("Hosted transcription and notes", cx);
        let description = crate::i18n::t_resolved(
            "Press Start a recording when your next meeting begins. Takeaway writes the transcript, clean copy and summary for you.",
            cx,
        );
        let start = crate::i18n::t_resolved("Start a recording", cx);
        let hint = crate::i18n::t_resolved("Or start with a blank page using New note above.", cx);
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .pb(px(24.))
            .child(
                div()
                    .w_full()
                    .max_w(px(430.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .text_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .px_2()
                            .py_1()
                            .rounded(radius::ROUND)
                            .border_1()
                            .border_color(colors.primary.opacity(0.25))
                            .bg(colors.primary.opacity(0.08))
                            .text_color(colors.primary)
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(
                                gpui::svg()
                                    .path("product/SparkleIcon.svg")
                                    .size(px(12.))
                                    .text_color(colors.primary),
                            )
                            .child(hosted.text),
                    )
                    .child(
                        div()
                            .id("home-first-use-title")
                            .a11y_heading(welcome.text, 1)
                            .a11y_language(welcome.locale)
                            .font_family(SERIF)
                            .font_weight(SERIF_WEIGHT)
                            .text_size(px(30.))
                            .line_height(px(36.))
                            .text_color(colors.foreground)
                            .child(welcome.text),
                    )
                    .child(
                        div()
                            .id("home-first-use-description")
                            .a11y_text(description.text)
                            .a11y_language(description.locale)
                            .max_w(px(380.))
                            .text_sm()
                            .line_height(px(20.))
                            .text_color(colors.muted_foreground)
                            .child(description.text),
                    )
                    .child(
                        div()
                            .id("home-start-recording")
                            .a11y_button(start.text)
                            .a11y_language(start.locale)
                            .mt_1()
                            .h(px(36.))
                            .px_4()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded(radius::CONTROL)
                            .bg(colors.primary)
                            .text_color(colors.primary_foreground)
                            .text_sm()
                            .line_height(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            .hover(|style| style.bg(colors.primary.opacity(0.9)))
                            .on_click(cx.listener(|this, _, _, cx| this.create(true, cx)))
                            .keyboard_stop("home-start-recording", true, window, cx)
                            .child(
                                gpui::svg()
                                    .path("product/AudioWaveformIcon.svg")
                                    .size(px(14.))
                                    .text_color(colors.primary_foreground),
                            )
                            .child(start.text),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(colors.muted_foreground)
                            .child(hint.text),
                    ),
            )
            .into_any_element()
    }

    /// "Coming up": a title and one card of the next few days' meetings; nothing when there
    /// are none.
    pub(super) fn coming_up(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let colors = theme(window);
        let (events, use_24_hour_time, timezone) = self.library.read(cx).upcoming_events();
        let now = Utc::now();
        let days = coming_up(&events, now, timezone);
        if days.is_empty() {
            return None;
        }
        let year = local_time(now, timezone).year();
        let time = |at| {
            time_text(
                &timestamp(
                    local_time(at, timezone),
                    Precision::Time,
                    year,
                    use_24_hour_time,
                ),
                colors.muted_foreground,
            )
        };
        let title = crate::i18n::t_resolved("Coming up", cx);
        let in_card = self.getting_started_meeting(cx);
        // The first and last rows round to the card's inner corners, so a hover or the Tab
        // key's fill never paints a square corner over the rounded border.
        let inner = radius::LG - px(1.);
        let total: usize = days.iter().map(|day| day.events.len()).sum();
        let mut rows = Vec::new();
        let mut on_row = None;
        for day in &days {
            for (index, event) in day.events.iter().enumerate() {
                let id = event.id.clone();
                let title: SharedString = if event.title.trim().is_empty() {
                    crate::i18n::t_shared("Busy", cx)
                } else {
                    event.title.to_string().into()
                };
                let live = event.start <= now;
                let open = id.clone();
                let date = (index == 0).then(|| local_time(event.start, timezone));
                let row_id = SharedString::from(format!("home-event-{id}"));
                let focus = row_stop(&row_id, rows.len(), &mut on_row, window, cx);
                rows.push(
                    div()
                        .id(row_id.clone())
                        .a11y_button(title.clone())
                        .flex()
                        .items_center()
                        .gap_3()
                        .flex_none()
                        .h(px(ROW_HEIGHT))
                        .px_4()
                        .when(!rows.is_empty(), |row| {
                            row.border_t_1().border_color(colors.border)
                        })
                        .when(rows.is_empty(), |row| row.rounded_t(inner))
                        .when(rows.len() + 1 == total, |row| row.rounded_b(inner))
                        .cursor_pointer()
                        .hover(|style| style.bg(colors.accent))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_event(open.clone(), false, cx)
                        }))
                        .track_focus(&focus)
                        .keyboard_filled(row_id, &focus, false, window)
                        // The day shows once, on its first meeting.
                        .child(
                            div()
                                .w(px(64.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_2()
                                .when_some(date, |block, date| {
                                    block
                                        .child(
                                            div()
                                                .text_size(px(22.))
                                                .line_height(px(26.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .font_features(crate::ui::theme::tabular_figures())
                                                .child(date.format("%-d").to_string()),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .text_size(px(11.))
                                                .line_height(px(13.))
                                                .child(date.format("%b").to_string())
                                                .child(
                                                    div()
                                                        .text_color(colors.muted_foreground)
                                                        .child(date.format("%a").to_string()),
                                                ),
                                        )
                                }),
                        )
                        .child(
                            div()
                                .w(px(3.))
                                .h(px(34.))
                                .flex_none()
                                .rounded(radius::ROUND)
                                .bg(colors.primary),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_sm()
                                        .line_height(px(20.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_baseline()
                                        .gap_1()
                                        .text_xs()
                                        .line_height(px(16.))
                                        .text_color(if live {
                                            colors.primary
                                        } else {
                                            colors.muted_foreground
                                        })
                                        .when(live, |view| {
                                            view.child(crate::i18n::t_resolved("Now", cx).text)
                                                .child("·")
                                        })
                                        .child(time(event.start))
                                        .when_some(event.end, |view, end| {
                                            view.child("–").child(time(end))
                                        }),
                                ),
                        )
                        .children(
                            (startable(event, now) && in_card.as_ref() != Some(&event.id))
                                .then(|| Self::start_now_button(id, window, cx)),
                        ),
                );
            }
        }
        let scroll = follow_stop(on_row, window, cx);
        Some(
            div()
                .w_full()
                .flex_none()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .id("home-coming-up-title")
                        .a11y_heading(title.text, 1)
                        .a11y_language(title.locale)
                        .font_family(SERIF)
                        .font_weight(SERIF_WEIGHT)
                        .text_size(px(30.))
                        .line_height(px(36.))
                        .child(title.text),
                )
                .child(
                    // The card draws the rounded border and background. Careful: overflow_hidden clips
                    // children to the card's rectangle, not to its rounded corners, so a child that
                    // paints into a corner needs the same radius. The inner list scrolls.
                    div()
                        .w_full()
                        .rounded(radius::LG)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .overflow_hidden()
                        .child(
                            div()
                                .id("home-coming-up")
                                .w_full()
                                // A busy week scrolls inside the card, so the meetings below
                                // stay in view: three rows, hairlines included.
                                .max_h(px(3. * ROW_HEIGHT))
                                .overflow_y_scroll()
                                .track_scroll(&scroll)
                                .debug_selector(|| "home-coming-up".into())
                                .flex()
                                .flex_col()
                                .children(rows),
                        ),
                )
                .into_any_element(),
        )
    }

    fn start_now_button(id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        Self::home_button(
            SharedString::from(format!("home-start-{id}")),
            crate::i18n::t_resolved("Start now", cx).text,
            true,
            move |this, _, cx| this.open_event(id.clone(), true, cx),
            window,
            cx,
        )
        .into_any_element()
    }

    pub(super) fn home_button(
        id: impl Into<gpui::ElementId>,
        label: impl Into<SharedString>,
        primary: bool,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let colors = theme(window);
        let label = label.into();
        let id = id.into();
        div()
            .id(id.clone())
            .a11y_button(label.clone())
            .flex_none()
            .px_3()
            .py_1()
            .rounded(radius::CONTROL)
            .text_sm()
            .cursor_pointer()
            .when(primary, |button| {
                button
                    .bg(colors.primary)
                    .text_color(colors.primary_foreground)
                    .hover(|style| style.opacity(0.9))
            })
            .when(!primary, |button| {
                button
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .hover(|style| style.bg(colors.accent))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                action(this, window, cx)
            }))
            .keyboard_stop(id, primary, window, cx)
            .child(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, start: DateTime<Utc>, minutes: i64) -> TimelineEvent {
        TimelineEvent {
            id: id.into(),
            title: id.into(),
            start,
            end: Some(start + TimeDelta::minutes(minutes)),
            all_day: false,
            tracking: "".into(),
            series: "".into(),
        }
    }

    #[test]
    fn coming_up_groups_the_first_five_days_with_meetings_and_drops_ended_ones() {
        let now = DateTime::parse_from_rfc3339("2026-12-10T10:00:00Z")
            .unwrap()
            .to_utc();
        let day = TimeDelta::days(1);
        let hour = TimeDelta::hours(1);
        let events = [
            event("ended", now - hour * 2, 30),
            event("now", now - TimeDelta::minutes(5), 30),
            event("later-today", now + hour * 3, 30),
            event("tomorrow", now + day, 30),
            // No meetings the day after tomorrow; that day is skipped, not shown empty.
            event("in-three-days", now + day * 3, 30),
            event("in-four-days", now + day * 4, 30),
            event("in-six-days", now + day * 6, 30),
            event("in-six-days-again", now + day * 6 + hour, 30),
            event("in-seven-days", now + day * 7, 30),
        ];
        let days = coming_up(&events, now, Some(chrono_tz::UTC));
        let ids: Vec<Vec<&str>> = days
            .iter()
            .map(|day| day.events.iter().map(|event| &*event.id).collect())
            .collect();
        assert_eq!(
            ids,
            [
                vec!["now", "later-today"],
                vec!["tomorrow"],
                vec!["in-three-days"],
                vec!["in-four-days"],
                vec!["in-six-days", "in-six-days-again"],
            ]
        );
    }

    #[test]
    fn coming_up_orders_mixed_offsets_by_real_time() {
        let at = |text: &str| DateTime::parse_from_rfc3339(text).unwrap().to_utc();
        let now = at("2026-12-13T09:00:00Z");
        // Text order, as the database returns them: the Pacific event is really 14 Dec 04:00 UTC.
        let events = [
            event("pacific", at("2026-12-13T20:00:00-08:00"), 30),
            event("utc", at("2026-12-13T21:00:00+00:00"), 30),
            event("next-day", at("2026-12-14T09:00:00+00:00"), 30),
        ];
        let days = coming_up(&events, now, Some(chrono_tz::UTC));
        let ids: Vec<Vec<&str>> = days
            .iter()
            .map(|day| day.events.iter().map(|event| &*event.id).collect())
            .collect();
        assert_eq!(ids, [vec!["utc"], vec!["pacific", "next-day"]]);
    }

    #[test]
    fn coming_up_puts_tomorrow_on_the_india_day_not_the_utc_day() {
        let at = |text: &str| DateTime::parse_from_rfc3339(text).unwrap().to_utc();
        // 15 Dec 23:00 IST; 00:30 IST on the 16th is still the 15th in UTC.
        let now = at("2026-12-15T17:30:00Z");
        let events = [
            event("late-tonight", at("2026-12-15T18:00:00Z"), 30),
            event("past-midnight", at("2026-12-15T19:00:00Z"), 30),
            event("tomorrow-morning", at("2026-12-16T04:30:00Z"), 30),
        ];
        let days = coming_up(&events, now, Some(chrono_tz::Asia::Kolkata));
        let days: Vec<(NaiveDate, Vec<&str>)> = days
            .iter()
            .map(|day| {
                (
                    day.date,
                    day.events.iter().map(|event| &*event.id).collect(),
                )
            })
            .collect();
        let date = |day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
        assert_eq!(
            days,
            [
                (date(15), vec!["late-tonight"]),
                (date(16), vec!["past-midnight", "tomorrow-morning"]),
            ]
        );
    }

    #[test]
    fn start_now_shows_shortly_before_and_during_a_meeting_only() {
        let now = DateTime::parse_from_rfc3339("2026-12-10T10:00:00Z")
            .unwrap()
            .to_utc();
        assert!(startable(
            &event("soon", now + TimeDelta::minutes(8), 30),
            now
        ));
        assert!(startable(
            &event("running", now - TimeDelta::minutes(20), 30),
            now
        ));
        assert!(!startable(
            &event("later", now + TimeDelta::minutes(30), 30),
            now
        ));
    }

    #[test]
    fn attendees_name_up_to_two_people_then_count_the_rest() {
        let people = |names: &[&str]| names.join("\u{1f}");
        assert_eq!(
            attendees(&people(&["Jason Wu", "Mark Lee", "Ana", "Bo"]), true, "en").as_deref(),
            Some("Jason, Mark & 2 others")
        );
        assert_eq!(
            attendees(&people(&["Jason Wu", "Mark", "Ana"]), true, "en").as_deref(),
            Some("Jason, Mark & 1 other")
        );
        assert_eq!(
            attendees(&people(&["Jason", "mark@example.com"]), true, "en").as_deref(),
            Some("Jason & mark")
        );
        assert_eq!(attendees("Jason Wu", true, "en").as_deref(), Some("Jason"));
        assert_eq!(attendees("", false, "en").as_deref(), Some("Me"));
        assert_eq!(attendees("", true, "en"), None);
    }
}
