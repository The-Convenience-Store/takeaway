//! The Invite window: people you meet with often, picked from the calendar on this Mac,
//! pasted emails, and the referral link. Inviting sends Takeaway's email through the account
//! service; nothing about these people leaves the Mac unless they are invited.

use std::collections::BTreeSet;

use desktop_runtime::{CancellationToken, RuntimeHandle};
use gpui::{
    ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable, Render, SharedString,
    Subscription, Window, div, point, prelude::*, px, svg,
};
use serde_json::Value;

use crate::ui::a11y::Accessible;
use crate::ui::{
    input::{InputEvent, TextInput},
    theme::{SERIF, SERIF_WEIGHT, radius, theme},
};

/// Attendees of the last 90 days' calendar events, most often met first, never the user.
const FREQUENT_PEOPLE: &str = "SELECT lower(trim(json_extract(p.value, '$.email'))) AS email,
        max(trim(coalesce(json_extract(p.value, '$.name'), ''))) AS name, count(*) AS met
    FROM events e, json_each(e.participants_json) p
    WHERE e.deleted_at IS NULL AND json_valid(e.participants_json)
        AND coalesce(json_extract(p.value, '$.is_current_user'), 0) = 0
        AND json_extract(p.value, '$.email') LIKE '%_@_%._%'
        AND json_extract(p.value, '$.email') NOT LIKE '%calendar.google.com'
        AND julianday(e.started_at) > julianday('now', '-90 days')
    GROUP BY 1 ORDER BY met DESC, email LIMIT 12";

#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub name: String,
    pub email: String,
}

pub enum InviteEvent {
    Close,
}

pub struct InviteDialog {
    focus: FocusHandle,
    search: Entity<TextInput>,
    people: Vec<Person>,
    chosen: BTreeSet<String>,
    link: Option<String>,
    /// Friends who joined, and the free months earned, once known.
    earned: Option<(u32, u32, u32)>,
    sending: bool,
    copied: bool,
    status: Option<SharedString>,
    _subscription: Subscription,
}

impl EventEmitter<InviteEvent> for InviteDialog {}

/// The valid emails in pasted text, split on commas, spaces and new lines.
pub fn pasted_emails(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(|part| part.trim().trim_matches(['<', '>']).to_lowercase())
        .filter(|part| {
            let mut halves = part.splitn(2, '@');
            matches!(
                (halves.next(), halves.next()),
                (Some(user), Some(domain)) if !user.is_empty() && domain.contains('.') && !domain.ends_with('.')
            )
        })
        .collect()
}

impl InviteDialog {
    pub fn new(runtime: RuntimeHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = crate::i18n::t("Search people or paste emails", cx);
        let search = cx.new(|cx| {
            TextInput::new(placeholder, cx)
                .inline()
                .label("Search people or paste emails")
        });
        let subscription = cx.subscribe(&search, |this, _, event, cx| {
            if let InputEvent::Changed = event {
                this.status = None;
                cx.notify();
            }
        });
        search.read(cx).focus_handle(cx).focus(window, cx);
        // The people come from this Mac's calendar copy.
        if let Ok(reply) = runtime.read(CancellationToken::new(), |services| async move {
            services
                .executor
                .execute(FREQUENT_PEOPLE.into(), vec![])
                .await
                .map_err(|error| desktop_runtime::ServiceError::Failed(error.to_string().into()))
        }) {
            cx.spawn(async move |this, cx| {
                if let Ok(rows) = reply.receive().await {
                    let text = |row: &Value, key: &str| {
                        row[key].as_str().unwrap_or_default().trim().to_owned()
                    };
                    let people = rows
                        .iter()
                        .map(|row| Person {
                            name: text(row, "name"),
                            email: text(row, "email"),
                        })
                        .filter(|person| !person.email.is_empty())
                        .collect();
                    let _ = this.update(cx, |this, cx| {
                        this.people = people;
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        if let Some(account) = cx
            .try_global::<crate::application_services::PlatformAccount>()
            .cloned()
        {
            let referral = account.referral();
            cx.spawn(async move |this, cx| {
                if let Ok(referral) = referral.await {
                    let _ = this.update(cx, |this, cx| {
                        this.earned =
                            Some((referral.joined, referral.months_earned, referral.months_cap));
                        this.link = Some(referral.link);
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        Self {
            focus: cx.focus_handle(),
            search,
            people: Vec::new(),
            chosen: BTreeSet::new(),
            link: None,
            earned: None,
            sending: false,
            copied: false,
            status: None,
            _subscription: subscription,
        }
    }

    /// Everyone ticked plus any emails typed or pasted.
    fn recipients(&self, cx: &Context<Self>) -> Vec<String> {
        let mut all: BTreeSet<String> = self.chosen.clone();
        all.extend(pasted_emails(&self.search.read(cx).buffer.text));
        all.into_iter().collect()
    }

    fn toggle(&mut self, email: String, cx: &mut Context<Self>) {
        if !self.chosen.remove(&email) {
            self.chosen.insert(email);
        }
        self.status = None;
        cx.notify();
    }

    fn copy_link(&mut self, cx: &mut Context<Self>) {
        if let Some(link) = &self.link {
            cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
            self.copied = true;
            cx.notify();
        }
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let emails = self.recipients(cx);
        if emails.is_empty() || self.sending {
            return;
        }
        let Some(account) = cx
            .try_global::<crate::application_services::PlatformAccount>()
            .cloned()
        else {
            return;
        };
        self.sending = true;
        cx.notify();
        let invite = account.invite(emails);
        cx.spawn(async move |this, cx| {
            let result = invite.await;
            let _ = this.update(cx, |this, cx| {
                this.sending = false;
                this.status = Some(match result {
                    Ok(result) if result.sent == 0 => {
                        crate::i18n::t_shared("Not sent. Try other addresses.", cx)
                    }
                    Ok(result) => {
                        this.chosen.clear();
                        this.search
                            .update(cx, |input, cx| input.set_text(String::new(), cx));
                        if result.sent == 1 {
                            crate::i18n::t_shared("Invite sent.", cx)
                        } else {
                            crate::i18n::tf(
                                "{count} invites sent.",
                                &[("count", &result.sent.to_string())],
                                cx,
                            )
                            .into()
                        }
                    }
                    Err(_) => crate::i18n::t_shared("Invites didn't go out. Try again.", cx),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn person_row(
        &self,
        index: usize,
        person: &Person,
        colors: crate::ui::theme::Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let checked = self.chosen.contains(&person.email);
        let shown = if person.name.is_empty() {
            person.email.clone()
        } else {
            person.name.clone()
        };
        let initial = shown
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default();
        let email = person.email.clone();
        div()
            .id(("invite-person", index))
            .a11y_checkbox(SharedString::from(shown.clone()), checked)
            .flex()
            .items_center()
            .gap_3()
            .px_2()
            .py(px(6.))
            .rounded(radius::CONTROL)
            .cursor_pointer()
            .hover(|style| style.bg(colors.accent))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(email.clone(), cx)))
            .child(
                div()
                    .size(px(32.))
                    .flex_none()
                    .rounded(radius::ROUND)
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(avatar_color(&person.email, &colors))
                    .text_color(colors.primary_foreground)
                    .font_family(SERIF)
                    .text_size(px(15.))
                    .child(initial),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_sm().truncate().child(shown))
                    .when(!person.name.is_empty(), |column| {
                        column.child(
                            div()
                                .text_xs()
                                .truncate()
                                .text_color(colors.muted_foreground)
                                .child(person.email.clone()),
                        )
                    }),
            )
            .child(
                div()
                    .size(px(16.))
                    .flex_none()
                    .rounded(radius::SM)
                    .border_1()
                    .border_color(if checked {
                        colors.primary
                    } else {
                        colors.input
                    })
                    .when(checked, |box_| {
                        box_.bg(colors.primary)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                svg()
                                    .path("product/CheckIcon.svg")
                                    .size(px(11.))
                                    .text_color(colors.primary_foreground),
                            )
                    }),
            )
            .into_any_element()
    }
}

/// A steady colour per person, from the brand's accent family.
fn avatar_color(email: &str, colors: &crate::ui::theme::Theme) -> gpui::Hsla {
    let hash = email.bytes().fold(0u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(byte as u32)
    });
    let hue = (hash % 360) as f32 / 360.;
    gpui::hsla(
        hue,
        0.42,
        if colors.background.l < 0.5 {
            0.42
        } else {
            0.48
        },
        1.,
    )
}

impl Render for InviteDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let query = self.search.read(cx).buffer.text.trim().to_lowercase();
        let pasted = pasted_emails(&query);
        let shown: Vec<(usize, Person)> = self
            .people
            .iter()
            .cloned()
            .enumerate()
            .filter(|(_, person)| {
                query.is_empty()
                    || !pasted.is_empty()
                    || person.email.contains(&query)
                    || person.name.to_lowercase().contains(&query)
            })
            .collect();
        let rows: Vec<_> = shown
            .iter()
            .map(|(index, person)| self.person_row(*index, person, colors, cx))
            .collect();
        let count = self.recipients(cx).len();
        let invite_label = if count > 1 {
            crate::i18n::tf("Invite {count}", &[("count", &count.to_string())], cx)
        } else {
            crate::i18n::t("Invite", cx).to_owned()
        };
        let title = crate::i18n::t_resolved("Invite friends to Takeaway", cx);
        let bullet = |icon: &'static str, text: &'static str| {
            div()
                .w_full()
                .flex()
                .items_start()
                .gap_2()
                .text_sm()
                .text_color(colors.muted_foreground)
                .child(
                    svg()
                        .path(icon)
                        .size(px(14.))
                        .flex_none()
                        .text_color(colors.muted_foreground),
                )
                // Long lines wrap inside the panel instead of running past its edge.
                .child(div().flex_1().min_w_0().child(crate::i18n::t(text, cx)))
        };
        let left = div()
            .w(px(400.))
            .flex_none()
            .px_8()
            .py_8()
            // Flush with the card, so no thin frame crowds the border.
            .rounded_l(px(16.))
            .bg(colors.muted.opacity(0.5))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_5()
            .child(
                // The ring-and-dot mark, larger, as the window's picture.
                div()
                    .size(px(76.))
                    .rounded(radius::ROUND)
                    .border(px(7.))
                    .border_color(colors.primary)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .size(px(22.))
                            .rounded(radius::ROUND)
                            .bg(colors.primary),
                    ),
            )
            .child(
                div()
                    .font_family(SERIF)
                    .font_weight(SERIF_WEIGHT)
                    .text_size(px(24.))
                    .line_height(px(32.))
                    .text_center()
                    .child(crate::i18n::t("Share Takeaway, get a month free", cx)),
            )
            .child(
                div()
                    .flex()
                    .w_full()
                    .flex_col()
                    .gap_2()
                    .child(bullet(
                        "product/CheckIcon.svg",
                        "Friends get a 30-day trial, not 14",
                    ))
                    .child(bullet(
                        "product/CheckIcon.svg",
                        "You get a free month when they pay",
                    ))
                    .child(bullet(
                        "product/CheckIcon.svg",
                        "Up to 12 free months a year",
                    )),
            )
            // Progress shows once there is some; nobody is greeted with a zero.
            .when_some(
                self.earned.filter(|(joined, _, _)| *joined > 0),
                |column, (joined, months, cap)| {
                    column.child(div().text_xs().text_color(colors.muted_foreground).child(
                        crate::i18n::tf(
                            "{joined} joined · {months} of {cap} free months earned",
                            &[
                                ("joined", &joined.to_string()),
                                ("months", &months.to_string()),
                                ("cap", &cap.to_string()),
                            ],
                            cx,
                        ),
                    ))
                },
            );
        let right = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_base()
                    .font_weight(crate::ui::theme::MEDIUM)
                    .child(title.text),
            )
            .child(
                div()
                    .h(px(36.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(radius::CONTROL)
                    .border_1()
                    .border_color(colors.input)
                    .child(
                        svg()
                            .path("editor/Search01Icon.svg")
                            .size(px(14.))
                            .text_color(colors.muted_foreground),
                    )
                    .child(div().flex_1().child(self.search.clone())),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(crate::ui::theme::MEDIUM)
                    .text_color(colors.muted_foreground)
                    .child(crate::i18n::t("People you meet with often", cx)),
            )
            .child(
                div()
                    .id("invite-people")
                    .h(px(232.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows)
                    .when(shown.is_empty(), |list| {
                        list.child(
                            div()
                                .py_4()
                                .text_sm()
                                .text_color(colors.muted_foreground)
                                .child(if pasted.is_empty() {
                                    crate::i18n::t("Type or paste an email to invite someone.", cx)
                                } else {
                                    crate::i18n::t("Press Invite to send it.", cx)
                                }),
                        )
                    }),
            )
            .when_some(self.status.clone(), |column, status| {
                column.child(
                    div()
                        .id("invite-status")
                        .a11y_status(status.clone(), false)
                        .text_sm()
                        .text_color(colors.muted_foreground)
                        .child(status),
                )
            })
            .child(
                div()
                    .mt_auto()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("invite-copy-link")
                            .a11y_button(crate::i18n::t("Copy link", cx))
                            .h(px(32.))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded(radius::CONTROL)
                            .border_1()
                            .border_color(colors.input)
                            .text_sm()
                            .when(self.link.is_none(), |button| button.opacity(0.5))
                            .when(self.link.is_some(), |button| {
                                button
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors.accent))
                                    .on_click(cx.listener(|this, _, _, cx| this.copy_link(cx)))
                            })
                            .child(
                                svg()
                                    .path("product/CopyIcon.svg")
                                    .size(px(14.))
                                    .text_color(colors.foreground),
                            )
                            .child(if self.copied {
                                crate::i18n::t("Copied", cx)
                            } else {
                                crate::i18n::t("Copy link", cx)
                            }),
                    )
                    .child(
                        div()
                            .id("invite-send")
                            .a11y_button(SharedString::from(invite_label.clone()))
                            .h(px(32.))
                            .px_4()
                            .flex()
                            .items_center()
                            .rounded(radius::CONTROL)
                            .bg(colors.primary)
                            .text_color(colors.primary_foreground)
                            .text_sm()
                            .font_weight(crate::ui::theme::MEDIUM)
                            .when(count == 0 || self.sending, |button| button.opacity(0.5))
                            .when(count > 0 && !self.sending, |button| {
                                button
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| this.send(cx)))
                            })
                            .child(invite_label),
                    ),
            );
        let card = div()
            .id("invite-card")
            .w(px(860.))
            .h(px(440.))
            .flex()
            .gap_8()
            .rounded(px(16.))
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .shadow_lg()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(left)
            .child(div().flex_1().min_w_0().py_8().pr_8().flex().child(right))
            .child(
                div()
                    .id("invite-close")
                    .a11y_button(crate::i18n::t("Close", cx))
                    .absolute()
                    .top_3()
                    .right_3()
                    .cursor_pointer()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(InviteEvent::Close)))
                    .child(
                        svg()
                            .path("product/XIcon.svg")
                            .size(px(14.))
                            .text_color(colors.muted_foreground),
                    ),
            );
        gpui::deferred(
            gpui::anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("invite-overlay")
                    .a11y_dialog(title.text)
                    .track_focus(&self.focus)
                    .w(window.viewport_size().width)
                    .h(window.viewport_size().height)
                    .occlude()
                    .bg(colors.scrim.opacity(0.2))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.emit(InviteEvent::Close)),
                    )
                    .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            cx.emit(InviteEvent::Close);
                            cx.stop_propagation();
                        }
                    }))
                    .child(card.relative()),
            ),
        )
        .with_priority(2)
    }
}

#[cfg(test)]
mod tests {
    use super::pasted_emails;

    #[test]
    fn pasted_emails_keeps_only_real_addresses() {
        assert_eq!(
            pasted_emails("Ana <ana@example.com>, bo@example.org; nope, @example.org, c@d"),
            vec!["ana@example.com", "bo@example.org"]
        );
        assert!(pasted_emails("").is_empty());
    }
}
