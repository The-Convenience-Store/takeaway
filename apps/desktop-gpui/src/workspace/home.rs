//! Home: the meetings coming up today and tomorrow, so the first screen says what to do next.

use chrono::{DateTime, Datelike, TimeDelta, Timelike, Utc};
use chrono_tz::Tz;
use gpui::{AnyElement, Context, FontWeight, SharedString, Window, div, prelude::*, px};

use super::{
    navigation::Route,
    shell::{Navigate, WorkspaceView},
    timeline::{Precision, TimelineEvent, local_time, timestamp},
};
use crate::ui::a11y::Accessible;
use crate::ui::theme::{SERIF, SERIF_WEIGHT, radius, theme};

/// How many upcoming meetings Home lists.
const LIMIT: usize = 5;
/// "Start now" shows this long before a meeting and while it runs.
const LEAD: TimeDelta = TimeDelta::minutes(10);

#[derive(Debug, PartialEq)]
pub struct Day<'a> {
    pub today: bool,
    pub events: Vec<&'a TimelineEvent>,
}

/// Timed events today and tomorrow that haven't ended, grouped by local day.
pub fn up_next(events: &[TimelineEvent], now: DateTime<Utc>, timezone: Option<Tz>) -> Vec<Day<'_>> {
    let today = local_time(now, timezone).date_naive();
    let mut days: Vec<Day> = Vec::new();
    for event in events
        .iter()
        .filter(|event| !event.all_day && event.end.unwrap_or(event.start) > now)
        .take(LIMIT)
    {
        let day = local_time(event.start, timezone).date_naive();
        let is_today = day <= today;
        if day.num_days_from_ce() - today.num_days_from_ce() > 1 {
            break;
        }
        match days.last_mut() {
            Some(last) if last.today == is_today => last.events.push(event),
            _ => days.push(Day {
                today: is_today,
                events: vec![event],
            }),
        }
    }
    days
}

pub fn startable(event: &TimelineEvent, now: DateTime<Utc>) -> bool {
    event.start - now <= LEAD && event.end.unwrap_or(event.start + LEAD) > now
}

impl WorkspaceView {
    pub(super) fn up_next(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = theme(window);
        let (events, use_24_hour_time, timezone) = self.library.read(cx).upcoming_events();
        let now = Utc::now();
        let days = up_next(&events, now, timezone);
        let year = local_time(now, timezone).year();
        let time = |at| {
            timestamp(
                local_time(at, timezone),
                Precision::Time,
                year,
                use_24_hour_time,
            )
        };
        let local_now = local_time(now, timezone);
        let greeting = match local_now.hour() {
            5..=11 => "Good morning",
            12..=16 => "Good afternoon",
            _ => "Good evening",
        };
        let heading = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_family(SERIF)
                    .font_weight(SERIF_WEIGHT)
                    .text_size(px(30.))
                    .line_height(px(36.))
                    .child(crate::i18n::t_resolved(greeting, cx).text),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(colors.muted_foreground)
                    .child(local_now.format("%A, %B %-d").to_string()),
            )
            .child(
                div()
                    .mt_4()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.muted_foreground)
                    .child(crate::i18n::t_resolved("Up next", cx).text),
            );
        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded(radius::LG)
            .border_1()
            .border_color(colors.border)
            .bg(colors.background);
        if days.is_empty() {
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div().text_sm().text_color(colors.muted_foreground).child(
                            crate::i18n::t_resolved(
                                "Meetings from your calendar show up here.",
                                cx,
                            )
                            .text,
                        ),
                    )
                    .child(Self::home_button(
                        "home-open-calendar",
                        crate::i18n::t_resolved("Open calendar", cx).text,
                        false,
                        |this, cx| this.navigate(Navigate::Open(Route::Calendar, true), cx),
                        window,
                        cx,
                    )),
            );
        }
        for (index, day) in days.iter().enumerate() {
            let label = if day.today { "Today" } else { "Tomorrow" };
            let mut rows = div().flex().flex_col().gap_1();
            for event in &day.events {
                let id = event.id.clone();
                let title: SharedString = if event.title.trim().is_empty() {
                    crate::i18n::t_shared("Busy", cx)
                } else {
                    event.title.to_string().into()
                };
                let when = match event.end {
                    Some(end) => format!("{} – {}", time(event.start), time(end)),
                    None => time(event.start),
                };
                let live = event.start <= now;
                let open = id.clone();
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!("home-event-{id}")))
                        .a11y_button(title.clone())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .px_2()
                        .py_1p5()
                        .rounded(radius::CONTROL)
                        .cursor_pointer()
                        .hover(|style| style.bg(colors.accent))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_event(open.clone(), false, cx)
                        }))
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .min_w_0()
                                .child(div().w(px(3.)).rounded(radius::ROUND).bg(colors.primary))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .truncate()
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(if live {
                                                    colors.primary
                                                } else {
                                                    colors.muted_foreground
                                                })
                                                .child(if live {
                                                    format!(
                                                        "{} · {when}",
                                                        crate::i18n::t_resolved("Now", cx).text
                                                    )
                                                } else {
                                                    when
                                                }),
                                        ),
                                ),
                        )
                        .when(startable(event, now), |row| {
                            row.child(Self::home_button(
                                SharedString::from(format!("home-start-{}", event.id)),
                                crate::i18n::t_resolved("Start now", cx).text,
                                true,
                                move |this, cx| this.open_event(id.clone(), true, cx),
                                window,
                                cx,
                            ))
                        }),
                );
            }
            card = card
                .when(index > 0, |card| {
                    card.child(div().h(px(1.)).bg(colors.border))
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .px_2()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.muted_foreground)
                                .child(crate::i18n::t_resolved(label, cx).text),
                        )
                        .child(rows),
                );
        }
        div()
            .w(px(520.))
            .max_w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading)
            .child(card)
            .into_any_element()
    }

    fn home_button(
        id: impl Into<gpui::ElementId>,
        label: impl Into<SharedString>,
        primary: bool,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let colors = theme(window);
        let label = label.into();
        div()
            .id(id)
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
                    .hover(|style| style.bg(colors.accent))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                action(this, cx)
            }))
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
    fn up_next_groups_today_and_tomorrow_and_drops_ended_and_later_meetings() {
        let now = DateTime::parse_from_rfc3339("2026-12-10T10:00:00Z")
            .unwrap()
            .to_utc();
        let hour = TimeDelta::hours(1);
        let events = [
            event("ended", now - hour * 2, 30),
            event("now", now - TimeDelta::minutes(5), 30),
            event("later-today", now + hour * 3, 30),
            event("tomorrow", now + hour * 24, 30),
            event("in-two-days", now + hour * 48, 30),
        ];
        let days = up_next(&events, now, Some(chrono_tz::UTC));
        let ids: Vec<Vec<&str>> = days
            .iter()
            .map(|day| day.events.iter().map(|event| &*event.id).collect())
            .collect();
        assert_eq!(ids, [vec!["now", "later-today"], vec!["tomorrow"]]);
        assert!(days[0].today && !days[1].today);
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
}
