//! Home: the setup notice when one is due, the meetings coming up in the next few days, and
//! every meeting so far.

use std::rc::Rc;

use chrono::{DateTime, Datelike, NaiveDate, TimeDelta, Utc};
use chrono_tz::Tz;
use gpui::{AnyElement, App, Context, FontWeight, Hsla, SharedString, Window, div, prelude::*, px};

use super::{
    shell::WorkspaceView,
    timeline::{Precision, TimelineEvent, local_time, timestamp},
};
use crate::ui::a11y::Accessible;
use crate::ui::theme::{SERIF, SERIF_WEIGHT, radius, theme};

/// How many days with meetings "Coming up" lists.
const DAYS: usize = 5;
/// "Start now" shows this long before a meeting and while it runs.
const LEAD: TimeDelta = TimeDelta::minutes(10);
/// A Coming up row's height.
const ROW_HEIGHT: f32 = 56.;
/// The Home column's width, shared by the notice, Coming up and the list.
pub(super) const COLUMN_WIDTH: f32 = 640.;

pub type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

/// A setup notice the application shows inline at the top of Home instead of as a toast.
#[derive(Clone)]
pub struct InlineNotice {
    pub message: SharedString,
    pub locale: &'static str,
    pub detail: Option<SharedString>,
    pub action: crate::i18n::LocalizedText,
    pub act: Handler,
    pub dismiss: Handler,
}

#[derive(Clone, Default)]
pub struct SetupNotice(pub Option<InlineNotice>);
impl gpui::Global for SetupNotice {}

#[derive(Debug, PartialEq)]
pub struct Day<'a> {
    pub date: NaiveDate,
    pub events: Vec<&'a TimelineEvent>,
}

/// Timed events that haven't ended, grouped by local day, for the first few days that have any.
pub fn coming_up(
    events: &[TimelineEvent],
    now: DateTime<Utc>,
    timezone: Option<Tz>,
) -> Vec<Day<'_>> {
    let mut days: Vec<Day> = Vec::new();
    for event in events
        .iter()
        .filter(|event| !event.all_day && event.end.unwrap_or(event.start) > now)
    {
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
    /// Home: New note and Invite top right, then one column of the setup notice, Coming up
    /// and the meetings list, which scrolls on its own above the Ask bar.
    pub(super) fn home(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = theme(window);
        let pill = |id: &'static str, icon: &'static str, label: crate::i18n::LocalizedText| {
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
                .child(
                    gpui::svg()
                        .path(icon)
                        .size(px(14.))
                        .text_color(colors.foreground),
                )
                .child(label.text)
        };
        let meetings = crate::i18n::t_resolved("Meetings", cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(px(44.))
                    .px_4()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        pill(
                            "home-new-note",
                            "workspace/PlusIcon.svg",
                            crate::i18n::t_resolved("New note", cx),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.create(false, cx))),
                    )
                    // Invite sits top right on Home, where sharing is expected.
                    .child(
                        pill(
                            "home-invite",
                            "product/UserAdd01Icon.svg",
                            crate::i18n::t_resolved("Invite", cx),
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
                    .child(
                        div()
                            .w_full()
                            .max_w(px(COLUMN_WIDTH))
                            .h_full()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .children(self.setup_notice(window, cx))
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
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The inline setup notice, when the application has one for Home.
    pub(super) fn setup_notice(&self, window: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        let notice = cx.try_global::<SetupNotice>()?.0.clone()?;
        let colors = theme(window);
        let dismiss = crate::i18n::t_resolved("Dismiss", cx);
        let (act, close) = (notice.act.clone(), notice.dismiss.clone());
        Some(
            div()
                .id("home-setup-notice")
                .a11y_status_language(notice.message.clone(), false, notice.locale)
                .w_full()
                .flex()
                .items_center()
                .gap_4()
                .px_4()
                .py_3()
                .rounded(radius::LG)
                .border_1()
                .border_color(colors.border)
                .bg(colors.muted)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_sm()
                                .line_height(px(20.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(notice.message),
                        )
                        .when_some(notice.detail, |view, detail| {
                            view.child(
                                div()
                                    .text_xs()
                                    .line_height(px(16.))
                                    .text_color(colors.muted_foreground)
                                    .child(detail),
                            )
                        }),
                )
                .child(
                    Self::home_button(
                        "home-setup-notice-action",
                        notice.action.text,
                        true,
                        move |_, window, cx| act(window, cx),
                        window,
                        cx,
                    )
                    .a11y_language(notice.action.locale),
                )
                .child(
                    Self::home_button(
                        "home-setup-notice-dismiss",
                        dismiss.text,
                        false,
                        move |_, window, cx| close(window, cx),
                        window,
                        cx,
                    )
                    .a11y_language(dismiss.locale),
                )
                .into_any_element(),
        )
    }

    /// "Coming up": a title and one card of the next few days' meetings; nothing when there
    /// are none.
    pub(super) fn coming_up(
        &mut self,
        window: &Window,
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
        let mut rows = Vec::new();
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
                rows.push(
                    div()
                        .id(SharedString::from(format!("home-event-{id}")))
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
                        .cursor_pointer()
                        .hover(|style| style.bg(colors.accent))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_event(open.clone(), false, cx)
                        }))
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
                        .when(startable(event, now), |row| {
                            row.child(Self::home_button(
                                SharedString::from(format!("home-start-{}", event.id)),
                                crate::i18n::t_resolved("Start now", cx).text,
                                true,
                                move |this, _, cx| this.open_event(id.clone(), true, cx),
                                window,
                                cx,
                            ))
                        }),
                );
            }
        }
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
                    div()
                        .id("home-coming-up")
                        .w_full()
                        // A busy week scrolls inside the card, so the meetings below stay in view:
                        // three rows (hairlines included) and the card's border.
                        .max_h(px(3. * ROW_HEIGHT + 2.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .rounded(radius::LG)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    fn home_button(
        id: impl Into<gpui::ElementId>,
        label: impl Into<SharedString>,
        primary: bool,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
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
                    .bg(colors.background)
                    .hover(|style| style.bg(colors.accent))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                action(this, window, cx)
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
